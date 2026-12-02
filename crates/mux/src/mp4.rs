//! MP4 writer.
//!
//! Produces a plain (non-fragmented) file with `moov` ahead of `mdat`, so a
//! finished clip seeks instantly and uploads start playing before the transfer
//! completes. Samples from all tracks are interleaved by decode time.

use std::io::{Read, Seek, SeekFrom, Write};

use anyhow::{bail, Context, Result};

use crate::annexb::{self, ParameterSets};
use crate::boxes::{remove_emulation_prevention, Writer};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoCodec {
    Avc,
    Hevc,
}

impl VideoCodec {
    fn sample_entry(self) -> &'static [u8; 4] {
        match self {
            VideoCodec::Avc => b"avc1",
            VideoCodec::Hevc => b"hvc1",
        }
    }

    pub fn to_annexb(self) -> annexb::Codec {
        match self {
            VideoCodec::Avc => annexb::Codec::Avc,
            VideoCodec::Hevc => annexb::Codec::Hevc,
        }
    }
}

#[derive(Debug, Clone)]
pub struct VideoTrack {
    pub codec: VideoCodec,
    pub width: u16,
    pub height: u16,
    /// Ticks per second for this track's timestamps.
    pub timescale: u32,
}

#[derive(Debug, Clone)]
pub struct AudioTrack {
    pub sample_rate: u32,
    pub channels: u16,
    /// AAC AudioSpecificConfig, as produced by the audio encoder.
    pub audio_specific_config: Vec<u8>,
    /// Shown by editors in the track list, so each source is identifiable
    /// without guessing which track is the microphone.
    pub name: String,
}

/// Where a sample's bytes live.
///
/// A replay clip is already in memory, but a long recording is staged on disk
/// while it runs. Keeping both shapes lets the same writer serve an hour-long
/// recording without holding it in RAM.
#[derive(Debug, Clone)]
pub enum SampleData {
    Inline(Vec<u8>),
    /// A region of the staging file supplied to [`Mp4Builder::write_staged`].
    Staged {
        offset: u64,
        len: u32,
    },
}

impl SampleData {
    pub fn len(&self) -> usize {
        match self {
            SampleData::Inline(data) => data.len(),
            SampleData::Staged { len, .. } => *len as usize,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// One sample, already in the form MP4 stores.
#[derive(Debug, Clone)]
pub struct Sample {
    pub data: SampleData,
    /// Decode timestamp in the track's timescale.
    pub dts: u64,
    pub duration: u32,
    /// `pts - dts`, non-zero only when B-frames reorder output.
    pub composition_offset: i32,
    pub is_sync: bool,
}

impl Sample {
    /// A sample whose bytes are already in memory.
    pub fn inline(
        data: Vec<u8>,
        dts: u64,
        duration: u32,
        composition_offset: i32,
        is_sync: bool,
    ) -> Self {
        Self {
            data: SampleData::Inline(data),
            dts,
            duration,
            composition_offset,
            is_sync,
        }
    }
}

struct Track {
    handler: [u8; 4],
    timescale: u32,
    samples: Vec<Sample>,
    kind: TrackKind,
    name: String,
}

enum TrackKind {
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

/// Collects samples and writes them out as one MP4.
pub struct Mp4Builder {
    tracks: Vec<Track>,
    video_index: usize,
    creation_time: u64,
}

/// Handle for pushing samples to a specific track.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrackId(usize);

impl Mp4Builder {
    pub fn new(video: VideoTrack, parameter_sets: ParameterSets) -> Result<Self> {
        if !parameter_sets.is_complete() {
            bail!("video parameter sets are incomplete; cannot describe the track");
        }
        if video.codec == VideoCodec::Hevc && parameter_sets.vps.is_empty() {
            bail!("HEVC requires a VPS");
        }

        Ok(Self {
            tracks: vec![Track {
                handler: *b"vide",
                timescale: video.timescale,
                samples: Vec::new(),
                kind: TrackKind::Video {
                    codec: video.codec,
                    width: video.width,
                    height: video.height,
                    parameter_sets,
                },
                name: "Video".to_string(),
            }],
            video_index: 0,
            // Seconds since 1904, the epoch ISO BMFF inherited from QuickTime.
            creation_time: seconds_since_1904(),
        })
    }

    pub fn video_track(&self) -> TrackId {
        TrackId(self.video_index)
    }

    pub fn add_audio_track(&mut self, track: AudioTrack) -> TrackId {
        self.tracks.push(Track {
            handler: *b"soun",
            timescale: track.sample_rate,
            samples: Vec::new(),
            kind: TrackKind::Audio {
                sample_rate: track.sample_rate,
                channels: track.channels,
                audio_specific_config: track.audio_specific_config,
            },
            name: track.name,
        });
        TrackId(self.tracks.len() - 1)
    }

    pub fn push_sample(&mut self, track: TrackId, sample: Sample) {
        self.tracks[track.0].samples.push(sample);
    }

    pub fn sample_count(&self, track: TrackId) -> usize {
        self.tracks[track.0].samples.len()
    }

    /// Longest track duration, in seconds.
    pub fn duration_seconds(&self) -> f64 {
        self.tracks
            .iter()
            .map(|t| track_duration(t) as f64 / t.timescale.max(1) as f64)
            .fold(0.0, f64::max)
    }

    /// Writes the finished file, with every sample already in memory.
    pub fn write(self, out: &mut impl Write) -> Result<u64> {
        self.write_staged(out, None::<&mut std::io::Empty>)
    }

    /// Writes the finished file, copying [`SampleData::Staged`] samples from
    /// `staging`.
    ///
    /// Sample bytes are streamed straight from the staging file into `mdat`, so
    /// the peak memory cost of muxing a long recording is one sample rather
    /// than the whole thing.
    pub fn write_staged<S: Read + Seek>(
        self,
        out: &mut impl Write,
        mut staging: Option<&mut S>,
    ) -> Result<u64> {
        if self.tracks[self.video_index].samples.is_empty() {
            bail!("refusing to write an MP4 with no video samples");
        }

        // Decide the order samples land in mdat before building moov, since the
        // sample tables have to record where each one ends up.
        let order = self.interleave_order();

        let mut relative_offsets: Vec<Vec<u64>> = self
            .tracks
            .iter()
            .map(|t| vec![0; t.samples.len()])
            .collect();
        let mut mdat_size = 0u64;
        for &(track, sample) in &order {
            relative_offsets[track][sample] = mdat_size;
            mdat_size += self.tracks[track].samples[sample].data.len() as u64;
        }

        // 64-bit sizes are only worth the extra header bytes when needed, but
        // the choice must be made now because it shifts every chunk offset.
        let large_mdat = mdat_size + 8 > u32::MAX as u64;
        let mdat_header_len: u64 = if large_mdat { 16 } else { 8 };

        let ftyp = self.build_ftyp();
        // Chunk offsets are written as fixed-width 64-bit values, so building
        // moov twice yields byte-identical sizes and the second pass can use
        // the real offsets.
        let provisional_moov = self.build_moov(&relative_offsets, 0);
        let base = ftyp.len() as u64 + provisional_moov.len() as u64 + mdat_header_len;
        let moov = self.build_moov(&relative_offsets, base);
        debug_assert_eq!(moov.len(), provisional_moov.len());

        out.write_all(&ftyp)?;
        out.write_all(&moov)?;

        if large_mdat {
            out.write_all(&1u32.to_be_bytes())?;
            out.write_all(b"mdat")?;
            out.write_all(&(mdat_size + 16).to_be_bytes())?;
        } else {
            out.write_all(&((mdat_size + 8) as u32).to_be_bytes())?;
            out.write_all(b"mdat")?;
        }

        let mut copy_buffer = Vec::new();
        for &(track, sample) in &order {
            match &self.tracks[track].samples[sample].data {
                SampleData::Inline(data) => out.write_all(data)?,
                SampleData::Staged { offset, len } => {
                    let source = staging
                        .as_deref_mut()
                        .context("a staged sample was written with no staging file")?;
                    source.seek(SeekFrom::Start(*offset))?;
                    copy_buffer.resize(*len as usize, 0);
                    source.read_exact(&mut copy_buffer)?;
                    out.write_all(&copy_buffer)?;
                }
            }
        }
        out.flush().context("failed to flush the MP4")?;

        Ok(base + mdat_size)
    }

    /// Orders samples across tracks by presentation time so a player never has
    /// to seek backwards to keep audio and video together.
    fn interleave_order(&self) -> Vec<(usize, usize)> {
        let mut order: Vec<(usize, usize)> = Vec::new();
        for (track_index, track) in self.tracks.iter().enumerate() {
            for sample_index in 0..track.samples.len() {
                order.push((track_index, sample_index));
            }
        }

        order.sort_by(|&(ta, sa), &(tb, sb)| {
            let a = self.tracks[ta].samples[sa].dts as f64 / self.tracks[ta].timescale as f64;
            let b = self.tracks[tb].samples[sb].dts as f64 / self.tracks[tb].timescale as f64;
            a.partial_cmp(&b)
                .unwrap_or(std::cmp::Ordering::Equal)
                // Video first at equal timestamps: a decoder wants the picture
                // before the audio that accompanies it.
                .then(ta.cmp(&tb))
                .then(sa.cmp(&sb))
        });

        order
    }

    fn build_ftyp(&self) -> Vec<u8> {
        let mut w = Writer::new();
        w.boxed(b"ftyp", |w| {
            w.fourcc(b"isom").u32(512).fourcc(b"isom").fourcc(b"iso2");
            match self.tracks[self.video_index].kind {
                TrackKind::Video {
                    codec: VideoCodec::Hevc,
                    ..
                } => {
                    w.fourcc(b"hvc1");
                }
                _ => {
                    w.fourcc(b"avc1");
                }
            }
            w.fourcc(b"mp41");
        });
        w.into_inner()
    }

    fn build_moov(&self, relative_offsets: &[Vec<u64>], base: u64) -> Vec<u8> {
        // The movie header uses its own timescale; milliseconds keep the
        // arithmetic exact for any frame rate we support.
        const MOVIE_TIMESCALE: u32 = 1000;
        let movie_duration = (self.duration_seconds() * MOVIE_TIMESCALE as f64) as u64;

        let mut w = Writer::new();
        w.boxed(b"moov", |w| {
            w.full_box(b"mvhd", 1, 0, |w| {
                w.u64(self.creation_time)
                    .u64(self.creation_time)
                    .u32(MOVIE_TIMESCALE)
                    .u64(movie_duration)
                    .u32(0x0001_0000) // rate 1.0
                    .u16(0x0100) // volume 1.0
                    .zeros(10)
                    .bytes(&UNITY_MATRIX)
                    .zeros(24)
                    .u32(self.tracks.len() as u32 + 1); // next track id
            });

            for (index, track) in self.tracks.iter().enumerate() {
                self.build_trak(
                    w,
                    index,
                    track,
                    &relative_offsets[index],
                    base,
                    MOVIE_TIMESCALE,
                );
            }
        });
        w.into_inner()
    }

    fn build_trak(
        &self,
        w: &mut Writer,
        index: usize,
        track: &Track,
        offsets: &[u64],
        base: u64,
        movie_timescale: u32,
    ) {
        let track_duration = track_duration(track);
        let scaled_duration =
            (track_duration as f64 / track.timescale as f64 * movie_timescale as f64) as u64;

        w.boxed(b"trak", |w| {
            // Flags 7: enabled, in the movie, in the preview.
            w.full_box(b"tkhd", 1, 7, |w| {
                w.u64(self.creation_time)
                    .u64(self.creation_time)
                    .u32(index as u32 + 1)
                    .u32(0)
                    .u64(scaled_duration)
                    .zeros(8)
                    .i16(0) // layer
                    .i16(0) // alternate group
                    .u16(if track.handler == *b"soun" { 0x0100 } else { 0 })
                    .u16(0)
                    .bytes(&UNITY_MATRIX);

                match &track.kind {
                    TrackKind::Video { width, height, .. } => {
                        // Dimensions here are 16.16 fixed point.
                        w.u32((*width as u32) << 16).u32((*height as u32) << 16);
                    }
                    TrackKind::Audio { .. } => {
                        w.u32(0).u32(0);
                    }
                }
            });

            w.boxed(b"mdia", |w| {
                w.full_box(b"mdhd", 1, 0, |w| {
                    w.u64(self.creation_time)
                        .u64(self.creation_time)
                        .u32(track.timescale)
                        .u64(track_duration)
                        // 0x55C4 is "und", the packed ISO-639-2 undefined code.
                        .u16(0x55C4)
                        .u16(0);
                });

                w.full_box(b"hdlr", 0, 0, |w| {
                    w.u32(0).fourcc(&track.handler).zeros(12);
                    w.bytes(track.name.as_bytes()).u8(0);
                });

                w.boxed(b"minf", |w| {
                    match &track.kind {
                        TrackKind::Video { .. } => {
                            w.full_box(b"vmhd", 0, 1, |w| {
                                w.u16(0).zeros(6);
                            });
                        }
                        TrackKind::Audio { .. } => {
                            w.full_box(b"smhd", 0, 0, |w| {
                                w.i16(0).u16(0);
                            });
                        }
                    }

                    // All media is in this file, which is what the self-
                    // referencing data entry with flag 1 declares.
                    w.boxed(b"dinf", |w| {
                        w.full_box(b"dref", 0, 0, |w| {
                            w.u32(1);
                            w.full_box(b"url ", 0, 1, |_| {});
                        });
                    });

                    w.boxed(b"stbl", |w| {
                        self.build_stsd(w, track);
                        build_stts(w, &track.samples);
                        build_ctts(w, &track.samples);
                        build_stss(w, &track.samples);
                        build_stsc(w, track.samples.len());
                        build_stsz(w, &track.samples);
                        build_co64(w, offsets, base);
                    });
                });
            });
        });
    }

    fn build_stsd(&self, w: &mut Writer, track: &Track) {
        w.full_box(b"stsd", 0, 0, |w| {
            w.u32(1);
            match &track.kind {
                TrackKind::Video {
                    codec,
                    width,
                    height,
                    parameter_sets,
                } => {
                    w.boxed(codec.sample_entry(), |w| {
                        w.zeros(6) // reserved
                            .u16(1) // data reference index
                            .zeros(16)
                            .u16(*width)
                            .u16(*height)
                            .u32(0x0048_0000) // 72 dpi horizontal
                            .u32(0x0048_0000) // 72 dpi vertical
                            .u32(0)
                            .u16(1) // frame count
                            .zeros(32) // compressor name
                            .u16(0x0018) // 24-bit depth
                            .i16(-1); // no colour table

                        match codec {
                            VideoCodec::Avc => build_avcc(w, parameter_sets),
                            VideoCodec::Hevc => build_hvcc(w, parameter_sets),
                        }
                    });
                }
                TrackKind::Audio {
                    sample_rate,
                    channels,
                    audio_specific_config,
                } => {
                    w.boxed(b"mp4a", |w| {
                        w.zeros(6)
                            .u16(1) // data reference index
                            .zeros(8)
                            .u16(*channels)
                            .u16(16) // bits per sample
                            .u32(0)
                            // Sample rate is 16.16 fixed point here, which
                            // cannot express rates above 65535; the real value
                            // lives in mdhd, which players use.
                            .u32((*sample_rate).min(65535) << 16);
                        build_esds(w, audio_specific_config, *sample_rate);
                    });
                }
            }
        });
    }
}

/// The identity transform, as nine 16.16 fixed-point values (the last is 2.30).
/// Every track gets it; rotation and scaling are the editor's business.
const UNITY_MATRIX: [u8; 36] = [
    0x00, 0x01, 0x00, 0x00, 0, 0, 0, 0, 0, 0, 0, 0, //
    0, 0, 0, 0, 0x00, 0x01, 0x00, 0x00, 0, 0, 0, 0, //
    0, 0, 0, 0, 0, 0, 0, 0, 0x40, 0x00, 0x00, 0x00,
];

fn track_duration(track: &Track) -> u64 {
    track.samples.iter().map(|s| s.duration as u64).sum()
}

/// Seconds between the 1904 epoch MP4 uses and the Unix epoch.
const EPOCH_OFFSET: u64 = 2_082_844_800;

fn seconds_since_1904() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() + EPOCH_OFFSET)
        .unwrap_or(EPOCH_OFFSET)
}

/// Time-to-sample, run-length encoded over equal durations.
fn build_stts(w: &mut Writer, samples: &[Sample]) {
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for sample in samples {
        match runs.last_mut() {
            Some((count, duration)) if *duration == sample.duration => *count += 1,
            _ => runs.push((1, sample.duration)),
        }
    }

    w.full_box(b"stts", 0, 0, |w| {
        w.u32(runs.len() as u32);
        for (count, duration) in runs {
            w.u32(count).u32(duration);
        }
    });
}

/// Composition offsets, written only when something actually reorders.
fn build_ctts(w: &mut Writer, samples: &[Sample]) {
    if samples.iter().all(|s| s.composition_offset == 0) {
        return;
    }

    let mut runs: Vec<(u32, i32)> = Vec::new();
    for sample in samples {
        match runs.last_mut() {
            Some((count, offset)) if *offset == sample.composition_offset => *count += 1,
            _ => runs.push((1, sample.composition_offset)),
        }
    }

    // Version 1 allows negative offsets, which is what lets the first frame
    // present at zero without shifting the whole track.
    w.full_box(b"ctts", 1, 0, |w| {
        w.u32(runs.len() as u32);
        for (count, offset) in runs {
            w.u32(count).i32(offset);
        }
    });
}

/// Sync sample table. Omitted entirely when every sample is a keyframe, which
/// is what the format uses to mean "all samples are sync samples".
fn build_stss(w: &mut Writer, samples: &[Sample]) {
    if samples.iter().all(|s| s.is_sync) {
        return;
    }

    let keyframes: Vec<u32> = samples
        .iter()
        .enumerate()
        .filter(|(_, s)| s.is_sync)
        .map(|(i, _)| i as u32 + 1)
        .collect();

    w.full_box(b"stss", 0, 0, |w| {
        w.u32(keyframes.len() as u32);
        for index in keyframes {
            w.u32(index);
        }
    });
}

/// One sample per chunk. Costs eight bytes per sample in the offset table but
/// allows arbitrary interleaving without bookkeeping.
fn build_stsc(w: &mut Writer, sample_count: usize) {
    w.full_box(b"stsc", 0, 0, |w| {
        if sample_count == 0 {
            w.u32(0);
            return;
        }
        w.u32(1).u32(1).u32(1).u32(1);
    });
}

fn build_stsz(w: &mut Writer, samples: &[Sample]) {
    w.full_box(b"stsz", 0, 0, |w| {
        w.u32(0) // varying sizes
            .u32(samples.len() as u32);
        for sample in samples {
            w.u32(sample.data.len() as u32);
        }
    });
}

fn build_co64(w: &mut Writer, offsets: &[u64], base: u64) {
    w.full_box(b"co64", 0, 0, |w| {
        w.u32(offsets.len() as u32);
        for offset in offsets {
            w.u64(base + offset);
        }
    });
}

fn build_avcc(w: &mut Writer, sets: &ParameterSets) {
    // Profile, compatibility and level come straight from the SPS, which is the
    // only place they are authoritative.
    let sps = &sets.sps[0];
    let (profile, compatibility, level) = if sps.len() >= 4 {
        (sps[1], sps[2], sps[3])
    } else {
        (0, 0, 0)
    };

    w.boxed(b"avcC", |w| {
        w.u8(1)
            .u8(profile)
            .u8(compatibility)
            .u8(level)
            // Six reserved bits set, then lengthSizeMinusOne = 3 for the
            // four-byte prefixes written by the Annex B converter.
            .u8(0xFF)
            // Three reserved bits set, then the SPS count.
            .u8(0xE0 | (sets.sps.len() as u8 & 0x1F));
        for sps in &sets.sps {
            w.u16(sps.len() as u16).bytes(sps);
        }
        w.u8(sets.pps.len() as u8);
        for pps in &sets.pps {
            w.u16(pps.len() as u16).bytes(pps);
        }
    });
}

fn build_hvcc(w: &mut Writer, sets: &ParameterSets) {
    // The profile_tier_level structure sits at a fixed position in the SPS:
    // two bytes of NAL header, one byte holding the VPS id and sub-layer
    // fields, then twelve bytes of profile and level information.
    let sps = remove_emulation_prevention(&sets.sps[0]);
    let ptl: Vec<u8> = if sps.len() >= 15 {
        sps[3..15].to_vec()
    } else {
        vec![0; 12]
    };

    let general_profile_space = (ptl[0] >> 6) & 0x03;
    let general_tier_flag = (ptl[0] >> 5) & 0x01;
    let general_profile_idc = ptl[0] & 0x1F;
    let compatibility_flags = u32::from_be_bytes([ptl[1], ptl[2], ptl[3], ptl[4]]);
    let constraint_flags = &ptl[5..11];
    let general_level_idc = ptl[11];

    w.boxed(b"hvcC", |w| {
        w.u8(1)
            .u8((general_profile_space << 6) | (general_tier_flag << 5) | general_profile_idc)
            .u32(compatibility_flags)
            .bytes(constraint_flags)
            .u8(general_level_idc)
            // Reserved bits set, with min spatial segmentation, parallelism,
            // chroma and bit depth left at their defaults. The encoder only
            // ever produces 8-bit 4:2:0 here, which is what these encode.
            .u16(0xF000)
            .u8(0xFC)
            .u8(0xFC | 1) // chroma_format_idc = 1 (4:2:0)
            .u8(0xF8) // bit_depth_luma_minus8 = 0
            .u8(0xF8) // bit_depth_chroma_minus8 = 0
            .u16(0) // average frame rate, unspecified
            // constantFrameRate 0, numTemporalLayers 1, temporalIdNested 0,
            // lengthSizeMinusOne 3.
            .u8((1 << 3) | 3);

        let arrays: [(u8, &Vec<Vec<u8>>); 3] = [(32, &sets.vps), (33, &sets.sps), (34, &sets.pps)];
        let present: Vec<_> = arrays.iter().filter(|(_, v)| !v.is_empty()).collect();
        w.u8(present.len() as u8);

        for (nal_type, units) in present {
            // The top bit marks the array as complete, i.e. no further units of
            // this type appear in the stream.
            w.u8(0x80 | nal_type).u16(units.len() as u16);
            for unit in units.iter() {
                w.u16(unit.len() as u16).bytes(unit);
            }
        }
    });
}

/// Elementary stream descriptor for AAC.
fn build_esds(w: &mut Writer, audio_specific_config: &[u8], sample_rate: u32) {
    // Rough ceiling used for both the max and average bitrate fields; players
    // treat these as advisory.
    let bitrate = sample_rate * 4;

    w.full_box(b"esds", 0, 0, |w| {
        // ES_Descriptor
        w.u8(0x03);
        write_descriptor_length(w, 32 + audio_specific_config.len());
        w.u16(1) // ES id
            .u8(0); // no stream dependency, no URL, no OCR

        // DecoderConfigDescriptor
        w.u8(0x04);
        write_descriptor_length(w, 18 + audio_specific_config.len());
        w.u8(0x40) // MPEG-4 audio
            .u8(0x15) // audio stream
            .u24(0) // buffer size
            .u32(bitrate)
            .u32(bitrate);

        // DecoderSpecificInfo
        w.u8(0x05);
        write_descriptor_length(w, audio_specific_config.len());
        w.bytes(audio_specific_config);

        // SLConfigDescriptor: predefined, MP4 timing.
        w.u8(0x06);
        write_descriptor_length(w, 1);
        w.u8(0x02);
    });
}

/// Descriptor lengths use a variable-length encoding with seven bits per byte.
fn write_descriptor_length(w: &mut Writer, mut length: usize) {
    let mut bytes = [0u8; 4];
    for i in (0..4).rev() {
        bytes[i] = (length & 0x7F) as u8;
        length >>= 7;
    }
    for byte in &bytes[..3] {
        w.u8(byte | 0x80);
    }
    w.u8(bytes[3]);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sets() -> ParameterSets {
        ParameterSets {
            vps: Vec::new(),
            sps: vec![vec![0x67, 0x64, 0x00, 0x28, 0xAC]],
            pps: vec![vec![0x68, 0xEE, 0x3C, 0x80]],
        }
    }

    fn builder() -> Mp4Builder {
        Mp4Builder::new(
            VideoTrack {
                codec: VideoCodec::Avc,
                width: 1920,
                height: 1080,
                timescale: 60,
            },
            sets(),
        )
        .unwrap()
    }

    #[test]
    fn rejects_incomplete_parameter_sets() {
        let result = Mp4Builder::new(
            VideoTrack {
                codec: VideoCodec::Avc,
                width: 16,
                height: 16,
                timescale: 60,
            },
            ParameterSets::default(),
        );
        assert!(result.is_err());
    }

    #[test]
    fn moov_precedes_mdat() {
        let mut b = builder();
        let track = b.video_track();
        b.push_sample(
            track,
            Sample::inline(vec![0, 0, 0, 2, 0x65, 0x88], 0, 1, 0, true),
        );

        let mut out = Vec::new();
        b.write(&mut out).unwrap();

        let moov = find_box(&out, b"moov").expect("moov");
        let mdat = find_box(&out, b"mdat").expect("mdat");
        assert!(moov < mdat, "moov at {moov} should precede mdat at {mdat}");
    }

    /// The two moov passes must agree byte-for-byte, or the chunk offsets
    /// written in the second pass would point at the wrong place.
    #[test]
    fn chunk_offsets_point_at_the_sample_data() {
        let mut b = builder();
        let track = b.video_track();
        for i in 0..3u64 {
            b.push_sample(track, Sample::inline(vec![i as u8; 8], i, 1, 0, i == 0));
        }

        let mut out = Vec::new();
        b.write(&mut out).unwrap();

        let co64 = find_box(&out, b"co64").expect("co64");
        // Skip size, type, version/flags and the entry count.
        let first_offset = u64::from_be_bytes(out[co64 + 16..co64 + 24].try_into().unwrap());
        assert_eq!(
            &out[first_offset as usize..first_offset as usize + 8],
            &[0u8; 8]
        );

        let third_offset = u64::from_be_bytes(out[co64 + 32..co64 + 40].try_into().unwrap());
        assert_eq!(
            &out[third_offset as usize..third_offset as usize + 8],
            &[2u8; 8]
        );
    }

    #[test]
    fn interleaves_audio_and_video_by_time() {
        let mut b = builder();
        let video = b.video_track();
        let audio = b.add_audio_track(AudioTrack {
            sample_rate: 48000,
            channels: 2,
            audio_specific_config: vec![0x11, 0x90],
            name: "Game".into(),
        });

        // One video frame per second, one audio packet every half second.
        for i in 0..2u64 {
            b.push_sample(video, Sample::inline(vec![0xAA; 4], i * 60, 60, 0, true));
        }
        for i in 0..4u64 {
            b.push_sample(
                audio,
                Sample::inline(vec![0xBB; 4], i * 24000, 24000, 0, true),
            );
        }

        let order = b.interleave_order();
        let times: Vec<f64> = order
            .iter()
            .map(|&(t, s)| b.tracks[t].samples[s].dts as f64 / b.tracks[t].timescale as f64)
            .collect();
        assert!(
            times.windows(2).all(|w| w[0] <= w[1]),
            "samples are not ordered by time: {times:?}"
        );
    }

    #[test]
    fn descriptor_lengths_use_seven_bit_groups() {
        let mut w = Writer::new();
        write_descriptor_length(&mut w, 300);
        // 300 = 0b10_0101100 -> 0x82 0xAC in the low two bytes.
        assert_eq!(w.into_inner(), vec![0x80, 0x80, 0x82, 0x2C]);
    }

    /// Finds where a box starts, at any nesting depth, by scanning for its
    /// type and stepping back over the size field.
    fn find_box(data: &[u8], kind: &[u8; 4]) -> Option<usize> {
        data.windows(4)
            .position(|w| w == kind)
            .filter(|&at| at >= 4)
            .map(|at| at - 4)
    }
}
