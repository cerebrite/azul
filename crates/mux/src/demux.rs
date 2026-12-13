//! Minimal MP4 reader.
//!
//! Only enough to locate samples: the box tree down to each track's sample
//! tables, and the codec configuration needed to describe the track again.
//! That is all trimming requires, because a trim that snaps to keyframes is a
//! copy rather than a re-encode — the sample bytes are handed straight back to
//! the writer.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};

use anyhow::{bail, Context, Result};

use crate::annexb::ParameterSets;
use crate::mp4::VideoCodec;

/// One sample as stored in the file.
#[derive(Debug, Clone, Copy)]
pub struct SampleRef {
    pub offset: u64,
    pub size: u32,
    /// Decode timestamp in the track's timescale.
    pub dts: u64,
    pub duration: u32,
    pub composition_offset: i32,
    pub is_sync: bool,
}

#[derive(Debug, Clone)]
pub enum TrackKind {
    Video {
        codec: VideoCodec,
        width: u16,
        height: u16,
        parameter_sets: ParameterSets,
    },
    Audio {
        sample_rate: u32,
        channels: u16,
        audio_specific_config: Vec<u8>,
    },
}

#[derive(Debug, Clone)]
pub struct Track {
    pub id: u32,
    pub name: String,
    pub timescale: u32,
    pub kind: TrackKind,
    pub samples: Vec<SampleRef>,
}

impl Track {
    pub fn duration_seconds(&self) -> f64 {
        let ticks: u64 = self.samples.iter().map(|s| s.duration as u64).sum();
        ticks as f64 / self.timescale.max(1) as f64
    }

    pub fn is_video(&self) -> bool {
        matches!(self.kind, TrackKind::Video { .. })
    }
}

pub struct Mp4Reader {
    pub tracks: Vec<Track>,
}

impl Mp4Reader {
    /// Parses the structure of an MP4. Sample bytes are not read.
    pub fn open<R: Read + Seek>(source: &mut R) -> Result<Self> {
        let end = source.seek(SeekFrom::End(0))?;
        source.seek(SeekFrom::Start(0))?;

        let moov = find_box(source, 0, end, b"moov")?
            .context("this file has no moov box; it is not a readable MP4")?;

        let mut tracks = Vec::new();
        let mut cursor = moov.content_start;
        while cursor < moov.content_end {
            let header = read_box_header(source, cursor)?;
            if &header.kind == b"trak" {
                if let Some(track) = parse_track(source, header.content_start, header.content_end)?
                {
                    tracks.push(track);
                }
            }
            if header.end <= cursor {
                break;
            }
            cursor = header.end;
        }

        if tracks.is_empty() {
            bail!("this MP4 has no readable tracks");
        }

        Ok(Self { tracks })
    }

    pub fn video_track(&self) -> Option<&Track> {
        self.tracks.iter().find(|t| t.is_video())
    }

    /// Longest track, in seconds.
    pub fn duration_seconds(&self) -> f64 {
        self.tracks
            .iter()
            .map(|t| t.duration_seconds())
            .fold(0.0, f64::max)
    }
}

struct BoxHeader {
    kind: [u8; 4],
    content_start: u64,
    content_end: u64,
    end: u64,
}

fn read_box_header<R: Read + Seek>(source: &mut R, at: u64) -> Result<BoxHeader> {
    source.seek(SeekFrom::Start(at))?;
    let mut header = [0u8; 8];
    source.read_exact(&mut header)?;

    let mut size = u32::from_be_bytes(header[0..4].try_into().unwrap()) as u64;
    let kind: [u8; 4] = header[4..8].try_into().unwrap();
    let mut content_start = at + 8;

    // A size of 1 means the real, 64-bit size follows the type.
    if size == 1 {
        let mut large = [0u8; 8];
        source.read_exact(&mut large)?;
        size = u64::from_be_bytes(large);
        content_start += 8;
    }
    if size < 8 {
        bail!("malformed box with size {size} at offset {at}");
    }

    let end = at.checked_add(size).context("box size overflows")?;

    Ok(BoxHeader {
        kind,
        content_start,
        content_end: end,
        end,
    })
}

fn check_table(header: &BoxHeader, skip: u64, count: usize, width: usize) -> Result<()> {
    let room = header
        .content_end
        .saturating_sub(header.content_start + skip);
    if count as u64 * width as u64 > room {
        bail!("table larger than its box");
    }
    Ok(())
}

fn find_box<R: Read + Seek>(
    source: &mut R,
    from: u64,
    to: u64,
    kind: &[u8; 4],
) -> Result<Option<BoxHeader>> {
    let mut cursor = from;
    while cursor + 8 <= to {
        let header = read_box_header(source, cursor)?;
        if &header.kind == kind {
            return Ok(Some(header));
        }
        if header.end <= cursor {
            break;
        }
        cursor = header.end;
    }
    Ok(None)
}

fn parse_track<R: Read + Seek>(source: &mut R, from: u64, to: u64) -> Result<Option<Track>> {
    let id = match find_box(source, from, to, b"tkhd")? {
        Some(tkhd) => read_track_id(source, &tkhd)?,
        None => 0,
    };

    let Some(mdia) = find_box(source, from, to, b"mdia")? else {
        return Ok(None);
    };

    let timescale = match find_box(source, mdia.content_start, mdia.content_end, b"mdhd")? {
        Some(mdhd) => read_mdhd_timescale(source, &mdhd)?,
        None => return Ok(None),
    };

    let name = match find_box(source, mdia.content_start, mdia.content_end, b"hdlr")? {
        Some(hdlr) => read_handler_name(source, &hdlr)?,
        None => String::new(),
    };

    let Some(minf) = find_box(source, mdia.content_start, mdia.content_end, b"minf")? else {
        return Ok(None);
    };
    let Some(stbl) = find_box(source, minf.content_start, minf.content_end, b"stbl")? else {
        return Ok(None);
    };

    let Some(kind) = parse_sample_description(source, &stbl)? else {
        // A track this build cannot describe is skipped rather than failing the
        // whole file: a subtitle or timecode track should not stop a trim.
        return Ok(None);
    };

    let samples = build_sample_table(source, &stbl)?;
    if samples.is_empty() {
        return Ok(None);
    }

    Ok(Some(Track {
        id,
        name,
        timescale,
        kind,
        samples,
    }))
}

fn read_track_id<R: Read + Seek>(source: &mut R, tkhd: &BoxHeader) -> Result<u32> {
    source.seek(SeekFrom::Start(tkhd.content_start))?;
    let mut version = [0u8; 4];
    source.read_exact(&mut version)?;

    // Track id follows the creation and modification times, which are 32-bit in
    // version 0 and 64-bit in version 1.
    let skip = if version[0] == 1 { 16 } else { 8 };
    source.seek(SeekFrom::Current(skip))?;

    let mut id = [0u8; 4];
    source.read_exact(&mut id)?;
    Ok(u32::from_be_bytes(id))
}

fn read_mdhd_timescale<R: Read + Seek>(source: &mut R, mdhd: &BoxHeader) -> Result<u32> {
    source.seek(SeekFrom::Start(mdhd.content_start))?;
    let mut version = [0u8; 4];
    source.read_exact(&mut version)?;

    let skip = if version[0] == 1 { 16 } else { 8 };
    source.seek(SeekFrom::Current(skip))?;

    let mut timescale = [0u8; 4];
    source.read_exact(&mut timescale)?;
    Ok(u32::from_be_bytes(timescale))
}

fn read_handler_name<R: Read + Seek>(source: &mut R, hdlr: &BoxHeader) -> Result<String> {
    // Version/flags, pre-defined, handler type, three reserved words, then the
    // name as a NUL-terminated string.
    let name_start = hdlr.content_start + 4 + 4 + 4 + 12;
    if name_start >= hdlr.content_end {
        return Ok(String::new());
    }
    source.seek(SeekFrom::Start(name_start))?;
    let mut bytes = vec![0u8; (hdlr.content_end - name_start) as usize];
    source.read_exact(&mut bytes)?;

    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    Ok(String::from_utf8_lossy(&bytes[..end]).into_owned())
}

fn parse_sample_description<R: Read + Seek>(
    source: &mut R,
    stbl: &BoxHeader,
) -> Result<Option<TrackKind>> {
    let Some(stsd) = find_box(source, stbl.content_start, stbl.content_end, b"stsd")? else {
        return Ok(None);
    };

    // Version/flags then the entry count, after which the entries are boxes.
    let entries_start = stsd.content_start + 8;
    let Some(entry) = read_first_box(source, entries_start, stsd.content_end)? else {
        return Ok(None);
    };

    match &entry.kind {
        b"avc1" | b"avc3" | b"hvc1" | b"hev1" => {
            let codec = if entry.kind[0] == b'a' {
                VideoCodec::Avc
            } else {
                VideoCodec::Hevc
            };

            // Visual sample entries have a fixed 78-byte prologue before any
            // codec configuration box.
            source.seek(SeekFrom::Start(entry.content_start + 24))?;
            let mut dims = [0u8; 4];
            source.read_exact(&mut dims)?;
            let width = u16::from_be_bytes(dims[0..2].try_into().unwrap());
            let height = u16::from_be_bytes(dims[2..4].try_into().unwrap());

            let config_start = entry.content_start + 78;
            let parameter_sets = match codec {
                VideoCodec::Avc => {
                    match find_box(source, config_start, entry.content_end, b"avcC")? {
                        Some(avcc) => read_avcc(source, &avcc)?,
                        None => ParameterSets::default(),
                    }
                }
                VideoCodec::Hevc => {
                    match find_box(source, config_start, entry.content_end, b"hvcC")? {
                        Some(hvcc) => read_hvcc(source, &hvcc)?,
                        None => ParameterSets::default(),
                    }
                }
            };

            Ok(Some(TrackKind::Video {
                codec,
                width,
                height,
                parameter_sets,
            }))
        }
        b"mp4a" => {
            // Audio sample entries put the channel count and rate at a fixed
            // offset, followed by the elementary stream descriptor.
            source.seek(SeekFrom::Start(entry.content_start + 16))?;
            let mut fields = [0u8; 12];
            source.read_exact(&mut fields)?;
            let channels = u16::from_be_bytes(fields[0..2].try_into().unwrap());
            let sample_rate = u32::from_be_bytes(fields[8..12].try_into().unwrap()) >> 16;

            let audio_specific_config =
                match find_box(source, entry.content_start + 28, entry.content_end, b"esds")? {
                    Some(esds) => read_esds_config(source, &esds)?,
                    None => Vec::new(),
                };

            Ok(Some(TrackKind::Audio {
                sample_rate,
                channels,
                audio_specific_config,
            }))
        }
        _ => Ok(None),
    }
}

fn read_first_box<R: Read + Seek>(source: &mut R, from: u64, to: u64) -> Result<Option<BoxHeader>> {
    if from + 8 > to {
        return Ok(None);
    }
    Ok(Some(read_box_header(source, from)?))
}

fn read_avcc<R: Read + Seek>(source: &mut R, avcc: &BoxHeader) -> Result<ParameterSets> {
    source.seek(SeekFrom::Start(avcc.content_start))?;
    let mut bytes = vec![0u8; (avcc.content_end - avcc.content_start) as usize];
    source.read_exact(&mut bytes)?;

    let mut sets = ParameterSets::default();
    // Configuration version, profile, compatibility, level, length size, then
    // the SPS count in the low five bits.
    let mut at = 5;
    if bytes.len() <= at {
        return Ok(sets);
    }

    let sps_count = (bytes[at] & 0x1F) as usize;
    at += 1;
    for _ in 0..sps_count {
        if at + 2 > bytes.len() {
            return Ok(sets);
        }
        let len = u16::from_be_bytes([bytes[at], bytes[at + 1]]) as usize;
        at += 2;
        if at + len > bytes.len() {
            return Ok(sets);
        }
        sets.sps.push(bytes[at..at + len].to_vec());
        at += len;
    }

    if at >= bytes.len() {
        return Ok(sets);
    }
    let pps_count = bytes[at] as usize;
    at += 1;
    for _ in 0..pps_count {
        if at + 2 > bytes.len() {
            return Ok(sets);
        }
        let len = u16::from_be_bytes([bytes[at], bytes[at + 1]]) as usize;
        at += 2;
        if at + len > bytes.len() {
            return Ok(sets);
        }
        sets.pps.push(bytes[at..at + len].to_vec());
        at += len;
    }

    Ok(sets)
}

fn read_hvcc<R: Read + Seek>(source: &mut R, hvcc: &BoxHeader) -> Result<ParameterSets> {
    source.seek(SeekFrom::Start(hvcc.content_start))?;
    let mut bytes = vec![0u8; (hvcc.content_end - hvcc.content_start) as usize];
    source.read_exact(&mut bytes)?;

    let mut sets = ParameterSets::default();
    // The parameter set arrays begin after a fixed 22-byte configuration block.
    let mut at = 22;
    if bytes.len() <= at {
        return Ok(sets);
    }
    let array_count = bytes[at] as usize;
    at += 1;

    for _ in 0..array_count {
        if at + 3 > bytes.len() {
            break;
        }
        let nal_type = bytes[at] & 0x3F;
        let count = u16::from_be_bytes([bytes[at + 1], bytes[at + 2]]) as usize;
        at += 3;

        for _ in 0..count {
            if at + 2 > bytes.len() {
                return Ok(sets);
            }
            let len = u16::from_be_bytes([bytes[at], bytes[at + 1]]) as usize;
            at += 2;
            if at + len > bytes.len() {
                return Ok(sets);
            }
            let unit = bytes[at..at + len].to_vec();
            match nal_type {
                32 => sets.vps.push(unit),
                33 => sets.sps.push(unit),
                34 => sets.pps.push(unit),
                _ => {}
            }
            at += len;
        }
    }

    Ok(sets)
}

/// Digs the AudioSpecificConfig out of the descriptor chain.
fn read_esds_config<R: Read + Seek>(source: &mut R, esds: &BoxHeader) -> Result<Vec<u8>> {
    source.seek(SeekFrom::Start(esds.content_start))?;
    let mut bytes = vec![0u8; (esds.content_end - esds.content_start) as usize];
    source.read_exact(&mut bytes)?;

    // Skip version and flags, then walk descriptors looking for tag 0x05.
    let mut at = 4;
    while at < bytes.len() {
        let tag = bytes[at];
        at += 1;

        // Descriptor lengths use seven bits per byte, with the top bit marking
        // that another byte follows.
        let mut len = 0usize;
        for _ in 0..4 {
            if at >= bytes.len() {
                return Ok(Vec::new());
            }
            let byte = bytes[at];
            at += 1;
            len = (len << 7) | (byte & 0x7F) as usize;
            if byte & 0x80 == 0 {
                break;
            }
        }

        match tag {
            // ES_Descriptor: skip its own fields and keep walking inward.
            0x03 => at += 3,
            // DecoderConfigDescriptor: likewise.
            0x04 => at += 13,
            0x05 => {
                let end = (at + len).min(bytes.len());
                return Ok(bytes[at..end].to_vec());
            }
            _ => at += len,
        }
    }

    Ok(Vec::new())
}

/// Reassembles the sample table from the several boxes it is split across.
fn build_sample_table<R: Read + Seek>(source: &mut R, stbl: &BoxHeader) -> Result<Vec<SampleRef>> {
    let sizes = read_stsz(source, stbl)?;
    if sizes.is_empty() {
        return Ok(Vec::new());
    }

    let chunk_offsets = read_chunk_offsets(source, stbl)?;
    let samples_per_chunk = read_stsc(source, stbl)?;
    let durations = read_stts(source, stbl, sizes.len())?;
    let composition = read_ctts(source, stbl, sizes.len())?;
    let sync = read_stss(source, stbl, sizes.len())?;

    // Walk chunks, laying samples out end to end within each one.
    let mut samples = Vec::with_capacity(sizes.len());
    let mut sample_index = 0usize;
    let mut dts = 0u64;

    for (chunk_index, &chunk_offset) in chunk_offsets.iter().enumerate() {
        let count = samples_in_chunk(&samples_per_chunk, chunk_index);
        let mut offset = chunk_offset;

        for _ in 0..count {
            if sample_index >= sizes.len() {
                break;
            }
            let size = sizes[sample_index];
            samples.push(SampleRef {
                offset,
                size,
                dts,
                duration: durations[sample_index],
                composition_offset: composition[sample_index],
                is_sync: sync[sample_index],
            });
            offset += size as u64;
            dts += durations[sample_index] as u64;
            sample_index += 1;
        }
    }

    Ok(samples)
}

fn read_stsz<R: Read + Seek>(source: &mut R, stbl: &BoxHeader) -> Result<Vec<u32>> {
    let Some(stsz) = find_box(source, stbl.content_start, stbl.content_end, b"stsz")? else {
        return Ok(Vec::new());
    };
    source.seek(SeekFrom::Start(stsz.content_start + 4))?;

    let mut fields = [0u8; 8];
    source.read_exact(&mut fields)?;
    let uniform = u32::from_be_bytes(fields[0..4].try_into().unwrap());
    let count = u32::from_be_bytes(fields[4..8].try_into().unwrap()) as usize;

    // A non-zero uniform size means every sample is that size and no table
    // follows.
    if uniform != 0 {
        let end = source.seek(SeekFrom::End(0))?;
        if (count as u64).saturating_mul(uniform as u64) > end {
            bail!("stsz claims more sample data than the file holds");
        }
        return Ok(vec![uniform; count]);
    }

    check_table(&stsz, 12, count, 4)?;
    let mut raw = vec![0u8; count * 4];
    source.read_exact(&mut raw)?;
    Ok(raw
        .chunks_exact(4)
        .map(|c| u32::from_be_bytes(c.try_into().unwrap()))
        .collect())
}

fn read_chunk_offsets<R: Read + Seek>(source: &mut R, stbl: &BoxHeader) -> Result<Vec<u64>> {
    if let Some(co64) = find_box(source, stbl.content_start, stbl.content_end, b"co64")? {
        source.seek(SeekFrom::Start(co64.content_start + 4))?;
        let mut count_bytes = [0u8; 4];
        source.read_exact(&mut count_bytes)?;
        let count = u32::from_be_bytes(count_bytes) as usize;

        check_table(&co64, 8, count, 8)?;
        let mut raw = vec![0u8; count * 8];
        source.read_exact(&mut raw)?;
        return Ok(raw
            .chunks_exact(8)
            .map(|c| u64::from_be_bytes(c.try_into().unwrap()))
            .collect());
    }

    let Some(stco) = find_box(source, stbl.content_start, stbl.content_end, b"stco")? else {
        return Ok(Vec::new());
    };
    source.seek(SeekFrom::Start(stco.content_start + 4))?;
    let mut count_bytes = [0u8; 4];
    source.read_exact(&mut count_bytes)?;
    let count = u32::from_be_bytes(count_bytes) as usize;

    check_table(&stco, 8, count, 4)?;
    let mut raw = vec![0u8; count * 4];
    source.read_exact(&mut raw)?;
    Ok(raw
        .chunks_exact(4)
        .map(|c| u32::from_be_bytes(c.try_into().unwrap()) as u64)
        .collect())
}

/// `(first_chunk, samples_per_chunk)` entries, as stored.
fn read_stsc<R: Read + Seek>(source: &mut R, stbl: &BoxHeader) -> Result<Vec<(u32, u32)>> {
    let Some(stsc) = find_box(source, stbl.content_start, stbl.content_end, b"stsc")? else {
        return Ok(Vec::new());
    };
    source.seek(SeekFrom::Start(stsc.content_start + 4))?;

    let mut count_bytes = [0u8; 4];
    source.read_exact(&mut count_bytes)?;
    let count = u32::from_be_bytes(count_bytes) as usize;

    check_table(&stsc, 8, count, 12)?;
    let mut raw = vec![0u8; count * 12];
    source.read_exact(&mut raw)?;
    Ok(raw
        .chunks_exact(12)
        .map(|c| {
            (
                u32::from_be_bytes(c[0..4].try_into().unwrap()),
                u32::from_be_bytes(c[4..8].try_into().unwrap()),
            )
        })
        .collect())
}

/// How many samples the chunk at `index` holds, per the run-length stsc table.
fn samples_in_chunk(table: &[(u32, u32)], index: usize) -> u32 {
    let chunk_number = index as u32 + 1;
    let mut result = 1;
    for &(first_chunk, per_chunk) in table {
        if first_chunk <= chunk_number {
            result = per_chunk;
        } else {
            break;
        }
    }
    result
}

fn read_stts<R: Read + Seek>(
    source: &mut R,
    stbl: &BoxHeader,
    sample_count: usize,
) -> Result<Vec<u32>> {
    let mut durations = Vec::with_capacity(sample_count);

    if let Some(stts) = find_box(source, stbl.content_start, stbl.content_end, b"stts")? {
        source.seek(SeekFrom::Start(stts.content_start + 4))?;
        let mut count_bytes = [0u8; 4];
        source.read_exact(&mut count_bytes)?;
        let entries = u32::from_be_bytes(count_bytes) as usize;

        check_table(&stts, 8, entries, 8)?;
        let mut raw = vec![0u8; entries * 8];
        source.read_exact(&mut raw)?;
        for entry in raw.chunks_exact(8) {
            let count = u32::from_be_bytes(entry[0..4].try_into().unwrap());
            let duration = u32::from_be_bytes(entry[4..8].try_into().unwrap());
            durations.resize(
                (durations.len() + count as usize).min(sample_count),
                duration,
            );
        }
    }

    durations.resize(sample_count, durations.last().copied().unwrap_or(1));
    Ok(durations)
}

fn read_ctts<R: Read + Seek>(
    source: &mut R,
    stbl: &BoxHeader,
    sample_count: usize,
) -> Result<Vec<i32>> {
    let mut offsets = Vec::with_capacity(sample_count);

    if let Some(ctts) = find_box(source, stbl.content_start, stbl.content_end, b"ctts")? {
        source.seek(SeekFrom::Start(ctts.content_start + 4))?;
        let mut count_bytes = [0u8; 4];
        source.read_exact(&mut count_bytes)?;
        let entries = u32::from_be_bytes(count_bytes) as usize;

        check_table(&ctts, 8, entries, 8)?;
        let mut raw = vec![0u8; entries * 8];
        source.read_exact(&mut raw)?;
        for entry in raw.chunks_exact(8) {
            let count = u32::from_be_bytes(entry[0..4].try_into().unwrap());
            // Version 1 stores these signed; reading them as signed is correct
            // for version 0 too, where they are never large enough to differ.
            let offset = i32::from_be_bytes(entry[4..8].try_into().unwrap());
            offsets.resize((offsets.len() + count as usize).min(sample_count), offset);
        }
    }

    offsets.resize(sample_count, 0);
    Ok(offsets)
}

fn read_stss<R: Read + Seek>(
    source: &mut R,
    stbl: &BoxHeader,
    sample_count: usize,
) -> Result<Vec<bool>> {
    let Some(stss) = find_box(source, stbl.content_start, stbl.content_end, b"stss")? else {
        // No sync sample table means every sample is a sync sample, which is
        // how audio tracks are stored.
        return Ok(vec![true; sample_count]);
    };

    source.seek(SeekFrom::Start(stss.content_start + 4))?;
    let mut count_bytes = [0u8; 4];
    source.read_exact(&mut count_bytes)?;
    let entries = u32::from_be_bytes(count_bytes) as usize;

    check_table(&stss, 8, entries, 4)?;
    let mut raw = vec![0u8; entries * 4];
    source.read_exact(&mut raw)?;

    let mut sync = vec![false; sample_count];
    let mut lookup = HashMap::with_capacity(entries);
    for entry in raw.chunks_exact(4) {
        let index = u32::from_be_bytes(entry.try_into().unwrap()) as usize;
        lookup.insert(index, ());
    }
    for (index, flag) in sync.iter_mut().enumerate() {
        // Sync sample numbers are one-based.
        *flag = lookup.contains_key(&(index + 1));
    }

    Ok(sync)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mp4::{AudioTrack, Mp4Builder, Sample, VideoTrack};
    use std::io::Cursor;

    fn sets() -> ParameterSets {
        ParameterSets {
            vps: Vec::new(),
            sps: vec![vec![0x67, 0x64, 0x00, 0x28, 0xAC]],
            pps: vec![vec![0x68, 0xEE, 0x3C, 0x80]],
        }
    }

    /// Anything the writer produces must be readable by the reader, which is
    /// what trimming a saved clip depends on.
    #[test]
    fn round_trips_a_written_file() {
        let mut builder = Mp4Builder::new(
            VideoTrack {
                codec: VideoCodec::Avc,
                width: 1920,
                height: 1080,
                timescale: 60,
            },
            sets(),
        )
        .unwrap();
        let video = builder.video_track();
        let audio = builder.add_audio_track(AudioTrack {
            sample_rate: 48000,
            channels: 2,
            audio_specific_config: vec![0x11, 0x90],
            name: "Desktop".into(),
        });

        for i in 0..10u64 {
            builder.push_sample(
                video,
                Sample::inline(vec![(i as u8) + 1; 16], i, 1, 0, i % 5 == 0),
            );
        }
        for i in 0..8u64 {
            builder.push_sample(
                audio,
                Sample::inline(vec![0xAB; 24], i * 1024, 1024, 0, true),
            );
        }

        let mut file = Vec::new();
        builder.write(&mut file).unwrap();

        let mut cursor = Cursor::new(file);
        let reader = Mp4Reader::open(&mut cursor).unwrap();

        assert_eq!(reader.tracks.len(), 2);

        let video_track = reader.video_track().expect("video track");
        assert_eq!(video_track.samples.len(), 10);
        assert_eq!(video_track.timescale, 60);
        match &video_track.kind {
            TrackKind::Video {
                codec,
                width,
                height,
                parameter_sets,
            } => {
                assert_eq!(*codec, VideoCodec::Avc);
                assert_eq!((*width, *height), (1920, 1080));
                assert_eq!(parameter_sets.sps, sets().sps);
                assert_eq!(parameter_sets.pps, sets().pps);
            }
            _ => panic!("expected a video track"),
        }

        // Keyframes were written every fifth sample.
        let keyframes: Vec<usize> = video_track
            .samples
            .iter()
            .enumerate()
            .filter(|(_, s)| s.is_sync)
            .map(|(i, _)| i)
            .collect();
        assert_eq!(keyframes, vec![0, 5]);

        let audio_track = reader
            .tracks
            .iter()
            .find(|t| !t.is_video())
            .expect("audio track");
        assert_eq!(audio_track.samples.len(), 8);
        assert_eq!(audio_track.timescale, 48000);
        assert_eq!(audio_track.name, "Desktop");
        match &audio_track.kind {
            TrackKind::Audio {
                sample_rate,
                channels,
                audio_specific_config,
            } => {
                assert_eq!(*sample_rate, 48000);
                assert_eq!(*channels, 2);
                assert_eq!(audio_specific_config, &vec![0x11, 0x90]);
            }
            _ => panic!("expected an audio track"),
        }
    }

    /// Sample offsets must point at the real bytes, or a trim would copy
    /// garbage.
    #[test]
    fn sample_offsets_locate_the_data() {
        let mut builder = Mp4Builder::new(
            VideoTrack {
                codec: VideoCodec::Avc,
                width: 64,
                height: 64,
                timescale: 30,
            },
            sets(),
        )
        .unwrap();
        let video = builder.video_track();
        for i in 0..4u64 {
            builder.push_sample(
                video,
                Sample::inline(vec![(i as u8) + 0xA0; 8], i, 1, 0, i == 0),
            );
        }

        let mut file = Vec::new();
        builder.write(&mut file).unwrap();

        let mut cursor = Cursor::new(file.clone());
        let reader = Mp4Reader::open(&mut cursor).unwrap();
        let track = reader.video_track().unwrap();

        for (index, sample) in track.samples.iter().enumerate() {
            let start = sample.offset as usize;
            let bytes = &file[start..start + sample.size as usize];
            assert_eq!(
                bytes,
                vec![index as u8 + 0xA0; 8],
                "sample {index} pointed at the wrong bytes"
            );
        }
    }

    #[test]
    fn a_non_mp4_is_rejected() {
        let mut cursor = Cursor::new(b"this is not an mp4 file at all".to_vec());
        assert!(Mp4Reader::open(&mut cursor).is_err());
    }

    #[test]
    fn stsc_run_lengths_expand_correctly() {
        // Chunks 1-2 hold three samples each, chunks 3 onward hold one.
        let table = vec![(1u32, 3u32), (3, 1)];
        assert_eq!(samples_in_chunk(&table, 0), 3);
        assert_eq!(samples_in_chunk(&table, 1), 3);
        assert_eq!(samples_in_chunk(&table, 2), 1);
        assert_eq!(samples_in_chunk(&table, 9), 1);
    }
}
