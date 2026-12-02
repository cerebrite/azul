//! Manual recording.
//!
//! A recording can run for hours, so packets are never accumulated in memory.
//! They are appended to a staging file as they are produced, and muxed into an
//! MP4 when the recording stops by streaming the sample data back out.
//!
//! The staging file is also what makes a recording survive a crash: it is a
//! flat append-only log, so whatever reached the disk is still recoverable with
//! [`remux`] even if the process never got to stop cleanly.

use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use unravel_mux::mp4::{SampleData, VideoTrack};
use unravel_mux::{annexb, Mp4Builder, ParameterSets, Sample, VideoCodec};
use unravel_nvenc::Codec;

use crate::clip::{ClipInfo, VideoInfo};

/// Identifies the format, and the version so a future change is detected
/// rather than misread.
const MAGIC: &[u8; 8] = b"UNRAVELR1";

/// Track index used for the video stream; audio tracks follow.
const VIDEO_TRACK: u8 = 0;

/// Describes one audio track in the staging header.
#[derive(Debug, Clone)]
pub struct AudioTrackInfo {
    pub name: String,
    pub sample_rate: u32,
    pub channels: u16,
    pub audio_specific_config: Vec<u8>,
}

/// An in-progress recording.
pub struct Recording {
    staging_path: PathBuf,
    output_path: PathBuf,
    writer: BufWriter<File>,
    video: VideoInfo,
    audio: Vec<AudioTrackInfo>,
    video_packets: u64,
    bytes: u64,
    started_100ns: i64,
}

impl Recording {
    /// Opens a recording. `output_path` is where the MP4 lands on stop; the
    /// staging file sits beside it.
    pub fn start(
        output_path: &Path,
        video: VideoInfo,
        audio: Vec<AudioTrackInfo>,
        started_100ns: i64,
    ) -> Result<Self> {
        if let Some(parent) = output_path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("could not create {}", parent.display()))?;
        }

        let staging_path = output_path.with_extension("unravelpart");
        let file = File::create(&staging_path)
            .with_context(|| format!("could not create {}", staging_path.display()))?;
        let mut writer = BufWriter::new(file);

        write_header(&mut writer, &video, &audio)?;

        Ok(Self {
            staging_path,
            output_path: output_path.to_path_buf(),
            writer,
            video,
            audio,
            video_packets: 0,
            bytes: 0,
            started_100ns,
        })
    }

    pub fn output_path(&self) -> &Path {
        &self.output_path
    }

    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    pub fn duration_secs(&self, now_100ns: i64) -> f64 {
        (now_100ns - self.started_100ns).max(0) as f64 / 10_000_000.0
    }

    /// Appends an encoded video packet.
    pub fn push_video(&mut self, data: &[u8], pts: i64, dts: i64, is_keyframe: bool) -> Result<()> {
        // Nothing is written until the first keyframe: a recording that opens
        // mid-group cannot be decoded from the start.
        if self.video_packets == 0 && !is_keyframe {
            return Ok(());
        }
        write_record(&mut self.writer, VIDEO_TRACK, is_keyframe, pts, dts, data)?;
        self.video_packets += 1;
        self.bytes += data.len() as u64;
        Ok(())
    }

    /// Appends an encoded audio packet for the track at `index`.
    pub fn push_audio(&mut self, index: usize, data: &[u8], frames: u32) -> Result<()> {
        // Audio before the first video keyframe has nothing to align to.
        if self.video_packets == 0 {
            return Ok(());
        }
        let track = index as u8 + 1;
        write_record(&mut self.writer, track, true, frames as i64, 0, data)?;
        self.bytes += data.len() as u64;
        Ok(())
    }

    /// Finishes the recording and muxes the staging file into an MP4.
    pub fn finish(mut self) -> Result<ClipInfo> {
        self.writer
            .flush()
            .context("could not flush the recording")?;
        drop(self.writer);

        if self.video_packets == 0 {
            let _ = std::fs::remove_file(&self.staging_path);
            bail!("the recording captured no video");
        }

        let info = remux(&self.staging_path, &self.output_path)?;
        // Only remove the staging file once the MP4 is safely written.
        let _ = std::fs::remove_file(&self.staging_path);
        Ok(info)
    }

    /// Number of audio tracks the recording was opened with.
    pub fn audio_track_count(&self) -> usize {
        self.audio.len()
    }

    pub fn video_info(&self) -> VideoInfo {
        self.video
    }
}

fn write_header(out: &mut impl Write, video: &VideoInfo, audio: &[AudioTrackInfo]) -> Result<()> {
    out.write_all(MAGIC)?;
    out.write_all(&[match video.codec {
        Codec::H264 => 0u8,
        Codec::Hevc => 1,
    }])?;
    out.write_all(&video.width.to_le_bytes())?;
    out.write_all(&video.height.to_le_bytes())?;
    out.write_all(&video.timescale.to_le_bytes())?;

    out.write_all(&[audio.len() as u8])?;
    for track in audio {
        let name = track.name.as_bytes();
        out.write_all(&(name.len() as u16).to_le_bytes())?;
        out.write_all(name)?;
        out.write_all(&track.sample_rate.to_le_bytes())?;
        out.write_all(&track.channels.to_le_bytes())?;
        out.write_all(&(track.audio_specific_config.len() as u16).to_le_bytes())?;
        out.write_all(&track.audio_specific_config)?;
    }
    Ok(())
}

fn write_record(
    out: &mut impl Write,
    track: u8,
    is_sync: bool,
    pts: i64,
    dts: i64,
    data: &[u8],
) -> Result<()> {
    out.write_all(&[track, is_sync as u8])?;
    out.write_all(&pts.to_le_bytes())?;
    out.write_all(&dts.to_le_bytes())?;
    out.write_all(&(data.len() as u32).to_le_bytes())?;
    out.write_all(data)?;
    Ok(())
}

/// One record's position and metadata, gathered without reading its bytes.
struct RecordIndex {
    track: u8,
    is_sync: bool,
    pts: i64,
    dts: i64,
    offset: u64,
    len: u32,
}

/// Converts a staging file into an MP4.
///
/// Public so a recording interrupted by a crash can be recovered afterwards.
/// A truncated final record is expected in that case and is simply dropped.
pub fn remux(staging_path: &Path, output_path: &Path) -> Result<ClipInfo> {
    let file = File::open(staging_path)
        .with_context(|| format!("could not open {}", staging_path.display()))?;
    let mut reader = BufReader::new(file);

    let (video, audio) = read_header(&mut reader)?;
    let records = read_index(&mut reader)?;

    let codec = match video.codec {
        Codec::H264 => VideoCodec::Avc,
        Codec::Hevc => VideoCodec::Hevc,
    };

    // Video sample bytes have to be rewritten from Annex B into length-prefixed
    // form, so those cannot be streamed from the staging file and are converted
    // here. Audio is stored exactly as it will be muxed, so it stays staged.
    let mut sets = ParameterSets::default();
    let mut video_samples: Vec<(usize, Vec<u8>)> = Vec::new();
    let mut buffer = Vec::new();

    for (index, record) in records.iter().enumerate() {
        if record.track != VIDEO_TRACK {
            continue;
        }
        reader.seek(SeekFrom::Start(record.offset))?;
        buffer.resize(record.len as usize, 0);
        reader.read_exact(&mut buffer)?;
        video_samples.push((
            index,
            annexb::to_length_prefixed(codec.to_annexb(), &buffer, &mut sets),
        ));
    }

    if video_samples.is_empty() {
        bail!("the recording contains no video");
    }
    if !sets.is_complete() {
        bail!("the recording contains no parameter sets");
    }

    let mut builder = Mp4Builder::new(
        VideoTrack {
            codec,
            width: video.width,
            height: video.height,
            timescale: video.timescale,
        },
        sets,
    )?;
    let video_track = builder.video_track();

    let origin = records[video_samples[0].0].dts;
    let video_dts: Vec<i64> = video_samples
        .iter()
        .map(|(index, _)| records[*index].dts - origin)
        .collect();

    for (position, (index, data)) in video_samples.into_iter().enumerate() {
        let record = &records[index];
        // The gap to the next frame is this frame's duration; the last frame
        // inherits the one before it.
        let duration = video_dts
            .get(position + 1)
            .map(|next| (next - video_dts[position]).max(1) as u32)
            .unwrap_or_else(|| {
                video_dts
                    .get(position.wrapping_sub(1))
                    .map(|prev| (video_dts[position] - prev).max(1) as u32)
                    .unwrap_or(1)
            });

        builder.push_sample(
            video_track,
            Sample::inline(
                data,
                video_dts[position].max(0) as u64,
                duration,
                (record.pts - record.dts) as i32,
                record.is_sync,
            ),
        );
    }

    for (track_index, track) in audio.iter().enumerate() {
        let staged: Vec<&RecordIndex> = records
            .iter()
            .filter(|r| r.track == track_index as u8 + 1)
            .collect();
        if staged.is_empty() || track.audio_specific_config.is_empty() {
            continue;
        }

        let id = builder.add_audio_track(unravel_mux::AudioTrack {
            sample_rate: track.sample_rate,
            channels: track.channels,
            audio_specific_config: track.audio_specific_config.clone(),
            name: track.name.clone(),
        });

        // Audio started with the first video keyframe, so it begins at zero and
        // runs continuously: the capture layer fills gaps with silence.
        let mut dts = 0u64;
        for record in staged {
            // `pts` carries the frame count for audio records.
            let frames = record.pts.max(0) as u32;
            builder.push_sample(
                id,
                Sample {
                    data: SampleData::Staged {
                        offset: record.offset,
                        len: record.len,
                    },
                    dts,
                    duration: frames,
                    composition_offset: 0,
                    is_sync: true,
                },
            );
            dts += frames as u64;
        }
    }

    let duration_secs = builder.duration_seconds();
    let frames = builder.sample_count(video_track);

    if let Some(parent) = output_path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("could not create {}", parent.display()))?;
    }
    let out_file = File::create(output_path)
        .with_context(|| format!("could not create {}", output_path.display()))?;
    let mut out = BufWriter::new(out_file);

    let mut staging = File::open(staging_path)?;
    let bytes = builder
        .write_staged(&mut out, Some(&mut staging))
        .with_context(|| format!("failed writing {}", output_path.display()))?;

    Ok(ClipInfo {
        path: output_path.to_path_buf(),
        bytes,
        duration_secs,
        frames,
    })
}

fn read_header(reader: &mut (impl Read + Seek)) -> Result<(VideoInfo, Vec<AudioTrackInfo>)> {
    let mut magic = [0u8; 8];
    reader
        .read_exact(&mut magic)
        .context("the staging file is empty or truncated")?;
    if &magic != MAGIC {
        bail!("not a unravel staging file");
    }

    let codec = match read_u8(reader)? {
        0 => Codec::H264,
        1 => Codec::Hevc,
        other => bail!("unknown codec tag {other} in the staging file"),
    };
    let width = read_u16(reader)?;
    let height = read_u16(reader)?;
    let timescale = read_u32(reader)?;

    let track_count = read_u8(reader)?;
    let mut audio = Vec::with_capacity(track_count as usize);
    for _ in 0..track_count {
        let name_len = read_u16(reader)? as usize;
        let mut name = vec![0u8; name_len];
        reader.read_exact(&mut name)?;
        let sample_rate = read_u32(reader)?;
        let channels = read_u16(reader)?;
        let config_len = read_u16(reader)? as usize;
        let mut audio_specific_config = vec![0u8; config_len];
        reader.read_exact(&mut audio_specific_config)?;

        audio.push(AudioTrackInfo {
            name: String::from_utf8_lossy(&name).into_owned(),
            sample_rate,
            channels,
            audio_specific_config,
        });
    }

    Ok((
        VideoInfo {
            codec,
            width,
            height,
            timescale,
        },
        audio,
    ))
}

/// Walks the records, noting where each one is without reading its payload.
fn read_index(reader: &mut (impl Read + Seek)) -> Result<Vec<RecordIndex>> {
    let mut records = Vec::new();

    loop {
        let mut header = [0u8; 22];
        match reader.read_exact(&mut header) {
            Ok(()) => {}
            // A short read at the end means the process died mid-write. What
            // came before is still perfectly good.
            Err(_) => break,
        }

        let len = u32::from_le_bytes(header[18..22].try_into().unwrap());
        let offset = reader.stream_position()?;

        // Skipping past the payload also detects a truncated final record: the
        // seek succeeds but the next header read will not.
        if reader.seek(SeekFrom::Current(len as i64)).is_err() {
            break;
        }

        records.push(RecordIndex {
            track: header[0],
            is_sync: header[1] != 0,
            pts: i64::from_le_bytes(header[2..10].try_into().unwrap()),
            dts: i64::from_le_bytes(header[10..18].try_into().unwrap()),
            offset,
            len,
        });
    }

    // Drop any trailing record whose payload never made it to disk.
    let end = reader.seek(SeekFrom::End(0))?;
    records.retain(|r| r.offset + r.len as u64 <= end);

    Ok(records)
}

fn read_u8(reader: &mut impl Read) -> Result<u8> {
    let mut b = [0u8; 1];
    reader.read_exact(&mut b)?;
    Ok(b[0])
}

fn read_u16(reader: &mut impl Read) -> Result<u16> {
    let mut b = [0u8; 2];
    reader.read_exact(&mut b)?;
    Ok(u16::from_le_bytes(b))
}

fn read_u32(reader: &mut impl Read) -> Result<u32> {
    let mut b = [0u8; 4];
    reader.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn video_info() -> VideoInfo {
        VideoInfo {
            codec: Codec::H264,
            width: 1920,
            height: 1080,
            timescale: 60,
        }
    }

    fn audio_info() -> Vec<AudioTrackInfo> {
        vec![AudioTrackInfo {
            name: "Desktop".into(),
            sample_rate: 48000,
            channels: 2,
            audio_specific_config: vec![0x11, 0x90],
        }]
    }

    #[test]
    fn header_round_trips() {
        let mut buffer = Vec::new();
        write_header(&mut buffer, &video_info(), &audio_info()).unwrap();

        let (video, audio) = read_header(&mut Cursor::new(buffer)).unwrap();
        assert_eq!(video.width, 1920);
        assert_eq!(video.height, 1080);
        assert_eq!(video.timescale, 60);
        assert_eq!(audio.len(), 1);
        assert_eq!(audio[0].name, "Desktop");
        assert_eq!(audio[0].sample_rate, 48000);
        assert_eq!(audio[0].audio_specific_config, vec![0x11, 0x90]);
    }

    #[test]
    fn records_are_indexed_without_reading_payloads() {
        let mut buffer = Vec::new();
        write_header(&mut buffer, &video_info(), &audio_info()).unwrap();
        write_record(&mut buffer, 0, true, 0, 0, &[1, 2, 3, 4]).unwrap();
        write_record(&mut buffer, 1, true, 1024, 0, &[5, 6]).unwrap();

        let mut cursor = Cursor::new(buffer);
        read_header(&mut cursor).unwrap();
        let records = read_index(&mut cursor).unwrap();

        assert_eq!(records.len(), 2);
        assert_eq!(records[0].track, 0);
        assert_eq!(records[0].len, 4);
        assert_eq!(records[1].track, 1);
        assert_eq!(records[1].pts, 1024);
    }

    /// A recording cut short by a crash must still yield everything that
    /// reached the disk.
    #[test]
    fn a_truncated_final_record_is_dropped() {
        let mut buffer = Vec::new();
        write_header(&mut buffer, &video_info(), &audio_info()).unwrap();
        write_record(&mut buffer, 0, true, 0, 0, &[1, 2, 3, 4]).unwrap();
        write_record(&mut buffer, 0, false, 1, 1, &[9; 100]).unwrap();
        // Chop the second payload in half, as a crash mid-write would.
        buffer.truncate(buffer.len() - 60);

        let mut cursor = Cursor::new(buffer);
        read_header(&mut cursor).unwrap();
        let records = read_index(&mut cursor).unwrap();

        assert_eq!(records.len(), 1, "the truncated record should be dropped");
        assert_eq!(records[0].len, 4);
    }

    #[test]
    fn a_foreign_file_is_rejected() {
        let mut cursor = Cursor::new(b"NOTAUNRAVELFILE".to_vec());
        assert!(read_header(&mut cursor).is_err());
    }

    /// Audio arriving before the first keyframe has nothing to align against.
    #[test]
    fn nothing_is_written_before_the_first_keyframe() {
        let dir = std::env::temp_dir().join("unravel_recording_test");
        std::fs::create_dir_all(&dir).unwrap();
        let output = dir.join("test.mp4");

        let mut recording = Recording::start(&output, video_info(), audio_info(), 0).unwrap();
        recording
            .push_video(&[0, 0, 0, 1, 0x41], 0, 0, false)
            .unwrap();
        recording.push_audio(0, &[1, 2, 3], 1024).unwrap();

        assert_eq!(recording.video_packets, 0);
        assert_eq!(recording.bytes, 0);

        let staging = recording.staging_path.clone();
        drop(recording);
        let _ = std::fs::remove_file(staging);
    }
}
