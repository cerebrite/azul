//! Trimming a clip.
//!
//! No re-encoding happens. The sample bytes already on disk are handed back to
//! the writer as staged regions, so trimming an hour-long recording costs a
//! file copy of the kept range and nothing more — no quality loss and no time
//! spent in the encoder.
//!
//! The cost of that choice is where a cut can land: video can only start at a
//! keyframe, so the in-point snaps backwards to one. A shorter keyframe
//! interval tightens it.

use std::fs::File;
use std::io::BufWriter;
use std::path::Path;

use anyhow::{bail, Context, Result};
use rewind_mux::demux::TrackKind;
use rewind_mux::mp4::{SampleData, VideoTrack};
use rewind_mux::{Mp4Builder, Mp4Reader, Sample};

use crate::clip::ClipInfo;

/// Where a trim would actually cut, given the keyframes available.
#[derive(Debug, Clone, Copy)]
pub struct TrimPoints {
    /// What the caller asked for.
    pub requested_start_secs: f64,
    /// Where the cut lands after snapping back to a keyframe.
    pub actual_start_secs: f64,
    pub end_secs: f64,
}

impl TrimPoints {
    /// How much extra footage the keyframe snap includes at the front.
    pub fn lead_in_secs(&self) -> f64 {
        (self.requested_start_secs - self.actual_start_secs).max(0.0)
    }

    pub fn duration_secs(&self) -> f64 {
        (self.end_secs - self.actual_start_secs).max(0.0)
    }
}

/// Reports where a trim would cut without writing anything, so a UI can show
/// the real in-point before the user commits.
pub fn preview(source: &Path, start_secs: f64, end_secs: f64) -> Result<TrimPoints> {
    let mut file = File::open(source)
        .with_context(|| format!("could not open {}", source.display()))?;
    let reader = Mp4Reader::open(&mut file)?;
    let video = reader
        .video_track()
        .context("this file has no video track to trim")?;

    let start_index = keyframe_at_or_before(video, start_secs);
    let actual = video.samples[start_index].dts as f64 / video.timescale.max(1) as f64;

    Ok(TrimPoints {
        requested_start_secs: start_secs,
        actual_start_secs: actual,
        end_secs,
    })
}

/// Writes the range between `start_secs` and `end_secs` to `output`.
///
/// Every audio track in the source is carried across, trimmed to the same
/// range.
pub fn trim(source: &Path, output: &Path, start_secs: f64, end_secs: f64) -> Result<ClipInfo> {
    if end_secs <= start_secs {
        bail!("the end of the trim must come after its start");
    }
    if source == output {
        bail!("refusing to overwrite the source clip; choose a different name");
    }

    let mut file = File::open(source)
        .with_context(|| format!("could not open {}", source.display()))?;
    let reader = Mp4Reader::open(&mut file)?;

    let video = reader
        .video_track()
        .context("this file has no video track to trim")?;

    let (codec, width, height, parameter_sets) = match &video.kind {
        TrackKind::Video {
            codec,
            width,
            height,
            parameter_sets,
        } => (*codec, *width, *height, parameter_sets.clone()),
        _ => bail!("the video track is not a video track"),
    };

    let start_index = keyframe_at_or_before(video, start_secs);
    let end_index = sample_at_or_after(video, end_secs).unwrap_or(video.samples.len());
    if end_index <= start_index {
        bail!("the requested range contains no frames");
    }

    // The kept range is rebased so the output starts at zero.
    let origin = video.samples[start_index].dts;
    let actual_start_secs = origin as f64 / video.timescale.max(1) as f64;
    let actual_end_secs = video
        .samples
        .get(end_index)
        .map(|s| s.dts as f64 / video.timescale.max(1) as f64)
        .unwrap_or(video.duration_seconds());

    let mut builder = Mp4Builder::new(
        VideoTrack {
            codec,
            width,
            height,
            timescale: video.timescale,
        },
        parameter_sets,
    )?;
    let video_id = builder.video_track();

    for sample in &video.samples[start_index..end_index] {
        builder.push_sample(
            video_id,
            Sample {
                data: SampleData::Staged {
                    offset: sample.offset,
                    len: sample.size,
                },
                dts: sample.dts.saturating_sub(origin),
                duration: sample.duration,
                composition_offset: sample.composition_offset,
                is_sync: sample.is_sync,
            },
        );
    }

    for track in &reader.tracks {
        let TrackKind::Audio {
            sample_rate,
            channels,
            audio_specific_config,
        } = &track.kind
        else {
            continue;
        };
        if audio_specific_config.is_empty() {
            log::warn!("audio track {:?} has no configuration; skipping", track.name);
            continue;
        }

        // Audio is cut at its own sample boundaries, using the times the video
        // cut actually landed on.
        let first = track
            .samples
            .iter()
            .position(|s| {
                let end = (s.dts + s.duration as u64) as f64 / track.timescale.max(1) as f64;
                end > actual_start_secs
            })
            .unwrap_or(track.samples.len());
        let last = track
            .samples
            .iter()
            .position(|s| s.dts as f64 / track.timescale.max(1) as f64 >= actual_end_secs)
            .unwrap_or(track.samples.len());

        if last <= first {
            continue;
        }

        let id = builder.add_audio_track(rewind_mux::AudioTrack {
            sample_rate: *sample_rate,
            channels: *channels,
            audio_specific_config: audio_specific_config.clone(),
            name: track.name.clone(),
        });

        let audio_origin = track.samples[first].dts;
        for sample in &track.samples[first..last] {
            builder.push_sample(
                id,
                Sample {
                    data: SampleData::Staged {
                        offset: sample.offset,
                        len: sample.size,
                    },
                    dts: sample.dts.saturating_sub(audio_origin),
                    duration: sample.duration,
                    composition_offset: 0,
                    is_sync: true,
                },
            );
        }
    }

    let duration_secs = builder.duration_seconds();
    let frames = builder.sample_count(video_id);

    if let Some(parent) = output.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("could not create {}", parent.display()))?;
    }
    let out_file = File::create(output)
        .with_context(|| format!("could not create {}", output.display()))?;
    let mut out = BufWriter::new(out_file);

    let mut staging = File::open(source)?;
    let bytes = builder
        .write_staged(&mut out, Some(&mut staging))
        .with_context(|| format!("failed writing {}", output.display()))?;

    Ok(ClipInfo {
        path: output.to_path_buf(),
        bytes,
        duration_secs,
        frames,
    })
}

/// The last keyframe at or before `secs`, which is the earliest point a
/// decoder can be started from.
fn keyframe_at_or_before(track: &rewind_mux::demux::Track, secs: f64) -> usize {
    let target = (secs.max(0.0) * track.timescale.max(1) as f64) as u64;

    track
        .samples
        .iter()
        .enumerate()
        .rev()
        .find(|(_, s)| s.is_sync && s.dts <= target)
        .map(|(i, _)| i)
        // Falling back to the first sample is right even if it is not a sync
        // sample: it is the only place the file can be opened from.
        .unwrap_or(0)
}

fn sample_at_or_after(track: &rewind_mux::demux::Track, secs: f64) -> Option<usize> {
    let target = (secs.max(0.0) * track.timescale.max(1) as f64) as u64;
    track.samples.iter().position(|s| s.dts >= target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rewind_mux::mp4::{AudioTrack, VideoCodec};
    use rewind_mux::ParameterSets;

    fn sets() -> ParameterSets {
        ParameterSets {
            vps: Vec::new(),
            sps: vec![vec![0x67, 0x64, 0x00, 0x28, 0xAC]],
            pps: vec![vec![0x68, 0xEE, 0x3C, 0x80]],
        }
    }

    /// Builds a ten-second, 60 fps clip with a keyframe every second.
    fn write_source(path: &Path) {
        let mut builder = Mp4Builder::new(
            VideoTrack {
                codec: VideoCodec::Avc,
                width: 64,
                height: 64,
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

        for i in 0..600u64 {
            builder.push_sample(
                video,
                Sample::inline(vec![(i % 251) as u8; 12], i, 1, 0, i % 60 == 0),
            );
        }
        // Roughly 47 AAC frames per second of 48 kHz audio.
        for i in 0..469u64 {
            builder.push_sample(
                audio,
                Sample::inline(vec![0x5A; 20], i * 1024, 1024, 0, true),
            );
        }

        let file = File::create(path).unwrap();
        let mut out = BufWriter::new(file);
        builder.write(&mut out).unwrap();
    }

    fn temp_dir() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join("rewind_trim_tests");
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_in_point_snaps_back_to_a_keyframe() {
        let dir = temp_dir();
        let source = dir.join("snap_source.mp4");
        write_source(&source);

        // 3.5s sits mid-group; the nearest keyframe at or before it is 3.0s.
        let points = preview(&source, 3.5, 6.0).unwrap();
        assert!(
            (points.actual_start_secs - 3.0).abs() < 0.01,
            "snapped to {}",
            points.actual_start_secs
        );
        assert!((points.lead_in_secs() - 0.5).abs() < 0.01);

        let _ = std::fs::remove_file(source);
    }

    #[test]
    fn a_trimmed_clip_keeps_the_requested_range() {
        let dir = temp_dir();
        let source = dir.join("range_source.mp4");
        let output = dir.join("range_output.mp4");
        write_source(&source);

        let info = trim(&source, &output, 2.0, 5.0).unwrap();

        // Three seconds at 60 fps, starting exactly on the 2s keyframe.
        assert_eq!(info.frames, 180);
        assert!(
            (info.duration_secs - 3.0).abs() < 0.05,
            "duration was {}",
            info.duration_secs
        );

        let _ = std::fs::remove_file(source);
        let _ = std::fs::remove_file(output);
    }

    /// The output must begin on a keyframe, or it cannot be decoded from the
    /// start.
    #[test]
    fn a_trimmed_clip_opens_on_a_keyframe() {
        let dir = temp_dir();
        let source = dir.join("key_source.mp4");
        let output = dir.join("key_output.mp4");
        write_source(&source);

        trim(&source, &output, 4.5, 7.0).unwrap();

        let mut file = File::open(&output).unwrap();
        let reader = Mp4Reader::open(&mut file).unwrap();
        let video = reader.video_track().unwrap();
        assert!(video.samples[0].is_sync);

        let _ = std::fs::remove_file(source);
        let _ = std::fs::remove_file(output);
    }

    /// Trimming copies bytes rather than re-encoding, so the kept samples must
    /// be identical to the source's.
    #[test]
    fn trimming_copies_the_original_bytes() {
        let dir = temp_dir();
        let source = dir.join("bytes_source.mp4");
        let output = dir.join("bytes_output.mp4");
        write_source(&source);

        trim(&source, &output, 1.0, 2.0).unwrap();

        let source_bytes = std::fs::read(&source).unwrap();
        let output_bytes = std::fs::read(&output).unwrap();

        let mut source_file = File::open(&source).unwrap();
        let source_reader = Mp4Reader::open(&mut source_file).unwrap();
        let source_video = source_reader.video_track().unwrap();

        let mut output_file = File::open(&output).unwrap();
        let output_reader = Mp4Reader::open(&mut output_file).unwrap();
        let output_video = output_reader.video_track().unwrap();

        // The trim began at the 1s keyframe, which is sample 60.
        for (index, sample) in output_video.samples.iter().enumerate() {
            let original = &source_video.samples[60 + index];
            let from_source =
                &source_bytes[original.offset as usize..(original.offset + original.size as u64) as usize];
            let from_output =
                &output_bytes[sample.offset as usize..(sample.offset + sample.size as u64) as usize];
            assert_eq!(from_source, from_output, "sample {index} was altered");
        }

        let _ = std::fs::remove_file(source);
        let _ = std::fs::remove_file(output);
    }

    #[test]
    fn audio_tracks_survive_the_trim() {
        let dir = temp_dir();
        let source = dir.join("audio_source.mp4");
        let output = dir.join("audio_output.mp4");
        write_source(&source);

        trim(&source, &output, 2.0, 5.0).unwrap();

        let mut file = File::open(&output).unwrap();
        let reader = Mp4Reader::open(&mut file).unwrap();
        let audio = reader.tracks.iter().find(|t| !t.is_video()).unwrap();

        assert_eq!(audio.name, "Desktop");
        assert!(
            (audio.duration_seconds() - 3.0).abs() < 0.1,
            "audio ran {:.2}s",
            audio.duration_seconds()
        );

        let _ = std::fs::remove_file(source);
        let _ = std::fs::remove_file(output);
    }

    #[test]
    fn refuses_an_inverted_or_self_overwriting_range() {
        let dir = temp_dir();
        let source = dir.join("guard_source.mp4");
        write_source(&source);

        assert!(trim(&source, &dir.join("out.mp4"), 5.0, 2.0).is_err());
        assert!(trim(&source, &source, 1.0, 2.0).is_err());

        let _ = std::fs::remove_file(source);
    }
}
