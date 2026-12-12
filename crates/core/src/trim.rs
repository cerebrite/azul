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
use azul_mux::demux::TrackKind;
use azul_audio::AacEncoder;
use azul_mux::mp4::{AudioTrack, SampleData, VideoTrack};
use azul_mux::{Mp4Builder, Mp4Reader, Sample};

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

/// A range of a clip to keep, in seconds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Segment {
    pub start: f64,
    pub end: f64,
}

impl Segment {
    pub fn new(start: f64, end: f64) -> Self {
        Self {
            start: start.min(end),
            end: start.max(end),
        }
    }

    pub fn duration(&self) -> f64 {
        (self.end - self.start).max(0.0)
    }

    pub fn contains(&self, at: f64) -> bool {
        at >= self.start && at <= self.end
    }
}

/// Turns a set of ranges into everything *except* those ranges.
///
/// This is what makes "cut the middle out" work: mark the part to lose, invert,
/// and what is left is the part to keep.
pub fn invert(segments: &[Segment], duration: f64) -> Vec<Segment> {
    let mut ordered: Vec<Segment> = segments
        .iter()
        .copied()
        .filter(|s| s.duration() > 0.0)
        .collect();
    ordered.sort_by(|a, b| {
        a.start
            .partial_cmp(&b.start)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    // Overlapping ranges would otherwise produce negative gaps.
    let mut merged: Vec<Segment> = Vec::new();
    for segment in ordered {
        match merged.last_mut() {
            Some(last) if segment.start <= last.end => last.end = last.end.max(segment.end),
            _ => merged.push(segment),
        }
    }

    let mut kept = Vec::new();
    let mut cursor = 0.0;
    for segment in merged {
        if segment.start > cursor {
            kept.push(Segment::new(cursor, segment.start));
        }
        cursor = cursor.max(segment.end);
    }
    if cursor < duration {
        kept.push(Segment::new(cursor, duration));
    }

    kept
}

/// Reports where a trim would cut without writing anything, so a UI can show
/// the real in-point before the user commits.
pub fn preview(source: &Path, start_secs: f64, end_secs: f64) -> Result<TrimPoints> {
    let mut file =
        File::open(source).with_context(|| format!("could not open {}", source.display()))?;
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
    // `Segment` normalises a reversed pair, which is right when two markers are
    // dragged past each other but wrong for an explicit call: a caller passing
    // the end first has made a mistake worth reporting.
    if end_secs <= start_secs {
        bail!("the end of the trim must come after its start");
    }
    export(source, output, &[Segment::new(start_secs, end_secs)], &[])
}

pub fn audio_tracks(source: &Path) -> Result<Vec<String>> {
    let mut file =
        File::open(source).with_context(|| format!("could not open {}", source.display()))?;
    let reader = Mp4Reader::open(&mut file)?;
    Ok(reader
        .tracks
        .iter()
        .filter(|t| matches!(t.kind, TrackKind::Audio { .. }))
        .map(|t| t.name.clone())
        .collect())
}

/// Writes several ranges of `source` to `output`, joined end to end.
///
/// Still a copy rather than a re-encode, so the joins land on keyframes: each
/// segment starts at the keyframe at or before its in-point. Timestamps are
/// rewritten so the result plays as one continuous clip.
pub fn export(
    source: &Path,
    output: &Path,
    segments: &[Segment],
    keep: &[bool],
) -> Result<ClipInfo> {
    if segments.is_empty() {
        bail!("nothing selected to export");
    }
    if segments.iter().all(|s| s.duration() <= 0.0) {
        bail!("the selection is empty");
    }
    if source == output {
        bail!("refusing to overwrite the source clip; choose a different name");
    }

    let mut file =
        File::open(source).with_context(|| format!("could not open {}", source.display()))?;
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

    // Work out every kept range up front, so the audio can be cut at the times
    // the video cuts actually landed on rather than the ones asked for.
    let mut ranges: Vec<(usize, usize, f64, f64)> = Vec::new();
    for segment in segments.iter().filter(|s| s.duration() > 0.0) {
        let start_index = keyframe_at_or_before(video, segment.start)
            .max(ranges.last().map_or(0, |r| r.1));
        let end_index = sample_at_or_after(video, segment.end).unwrap_or(video.samples.len());
        if end_index <= start_index {
            continue;
        }

        let actual_start = video.samples[start_index].dts as f64 / video.timescale.max(1) as f64;
        let actual_end = video
            .samples
            .get(end_index)
            .map(|s| s.dts as f64 / video.timescale.max(1) as f64)
            .unwrap_or(video.duration_seconds());

        ranges.push((start_index, end_index, actual_start, actual_end));
    }

    if ranges.is_empty() {
        bail!("the selection contains no frames");
    }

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

    // Timestamps run continuously across the joins, so several ranges play as
    // one clip rather than as pieces separated by gaps.
    let mut written_dts = 0u64;
    for &(start_index, end_index, _, _) in &ranges {
        let origin = video.samples[start_index].dts;
        for sample in &video.samples[start_index..end_index] {
            builder.push_sample(
                video_id,
                Sample {
                    data: SampleData::Staged {
                        offset: sample.offset,
                        len: sample.size,
                    },
                    dts: written_dts + sample.dts.saturating_sub(origin),
                    duration: sample.duration,
                    composition_offset: sample.composition_offset,
                    is_sync: sample.is_sync,
                },
            );
        }

        let span = video.samples[end_index - 1].dts + video.samples[end_index - 1].duration as u64
            - origin;
        written_dts += span;
    }

    let audio = reader
        .tracks
        .iter()
        .filter(|t| matches!(t.kind, TrackKind::Audio { .. }));
    for (index, track) in audio.enumerate() {
        let TrackKind::Audio {
            sample_rate,
            channels,
            audio_specific_config,
        } = &track.kind
        else {
            continue;
        };
        if !keep.get(index).copied().unwrap_or(true) {
            continue;
        }
        if audio_specific_config.is_empty() {
            log::warn!(
                "audio track {:?} has no configuration; skipping",
                track.name
            );
            continue;
        }

        let mut pieces: Vec<(usize, usize)> = Vec::new();
        for &(_, _, actual_start, actual_end) in &ranges {
            let first = track
                .samples
                .iter()
                .position(|s| {
                    let end = (s.dts + s.duration as u64) as f64 / track.timescale.max(1) as f64;
                    end > actual_start
                })
                .unwrap_or(track.samples.len());
            let last = track
                .samples
                .iter()
                .position(|s| s.dts as f64 / track.timescale.max(1) as f64 >= actual_end)
                .unwrap_or(track.samples.len());

            if last > first {
                pieces.push((first, last));
            }
        }

        if pieces.is_empty() {
            continue;
        }

        let id = builder.add_audio_track(azul_mux::AudioTrack {
            sample_rate: *sample_rate,
            channels: *channels,
            audio_specific_config: audio_specific_config.clone(),
            name: track.name.clone(),
        });

        let mut audio_dts = 0u64;
        for (first, last) in pieces {
            for sample in &track.samples[first..last] {
                builder.push_sample(
                    id,
                    Sample {
                        data: SampleData::Staged {
                            offset: sample.offset,
                            len: sample.size,
                        },
                        dts: audio_dts,
                        duration: sample.duration,
                        composition_offset: 0,
                        is_sync: true,
                    },
                );
                audio_dts += sample.duration as u64;
            }
        }
    }

    let duration_secs = builder.duration_seconds();
    let frames = builder.sample_count(video_id);

    if let Some(parent) = output.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("could not create {}", parent.display()))?;
    }
    let out_file =
        File::create(output).with_context(|| format!("could not create {}", output.display()))?;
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

pub(crate) fn push_mixed_audio(builder: &mut Mp4Builder, source: &Path, bitrate: u32) -> Result<()> {
    let tracks = crate::waveform::decode(source)?;
    let mut mixed = vec![0i16; tracks.iter().map(Vec::len).max().unwrap_or(0)];
    for track in &tracks {
        for (out, sample) in mixed.iter_mut().zip(track) {
            *out = out.saturating_add(*sample);
        }
    }
    let mut encoder = AacEncoder::new(crate::waveform::RATE, 2, bitrate)?;
    let audio_id = builder.add_audio_track(AudioTrack {
        sample_rate: crate::waveform::RATE,
        channels: 2,
        audio_specific_config: encoder.audio_specific_config()?,
        name: "Audio".into(),
    });
    let mut packets = encoder.encode(&mixed, 0)?;
    packets.extend(encoder.finish()?);
    let mut dts = 0u64;
    for packet in packets {
        builder.push_sample(audio_id, Sample::inline(packet.data, dts, packet.frames, 0, true));
        dts += packet.frames as u64;
    }
    Ok(())
}

pub fn mix_audio(source: &Path, output: &Path) -> Result<ClipInfo> {
    let mut file =
        File::open(source).with_context(|| format!("could not open {}", source.display()))?;
    let reader = Mp4Reader::open(&mut file)?;
    let video = reader.video_track().context("this file has no video track")?;
    let TrackKind::Video {
        codec,
        width,
        height,
        parameter_sets,
    } = &video.kind
    else {
        bail!("the video track is not a video track");
    };

    let mut builder = Mp4Builder::new(
        VideoTrack {
            codec: *codec,
            width: *width,
            height: *height,
            timescale: video.timescale,
        },
        parameter_sets.clone(),
    )?;
    let video_id = builder.video_track();
    for sample in &video.samples {
        builder.push_sample(
            video_id,
            Sample {
                data: SampleData::Staged {
                    offset: sample.offset,
                    len: sample.size,
                },
                dts: sample.dts,
                duration: sample.duration,
                composition_offset: sample.composition_offset,
                is_sync: sample.is_sync,
            },
        );
    }

    push_mixed_audio(&mut builder, source, 192_000)?;

    let duration_secs = builder.duration_seconds();
    let frames = builder.sample_count(video_id);
    let mut out = BufWriter::new(
        File::create(output).with_context(|| format!("could not create {}", output.display()))?,
    );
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
fn keyframe_at_or_before(track: &azul_mux::demux::Track, secs: f64) -> usize {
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

fn sample_at_or_after(track: &azul_mux::demux::Track, secs: f64) -> Option<usize> {
    let target = (secs.max(0.0) * track.timescale.max(1) as f64) as u64;
    track.samples.iter().position(|s| s.dts >= target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use azul_mux::mp4::{AudioTrack, VideoCodec};
    use azul_mux::ParameterSets;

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
        let dir = std::env::temp_dir().join("azul_trim_tests");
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
            let from_source = &source_bytes
                [original.offset as usize..(original.offset + original.size as u64) as usize];
            let from_output = &output_bytes
                [sample.offset as usize..(sample.offset + sample.size as u64) as usize];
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
    fn dropped_audio_tracks_are_left_out() {
        let dir = temp_dir();
        let source = dir.join("drop_source.mp4");
        let output = dir.join("drop_output.mp4");
        write_source(&source);

        assert_eq!(audio_tracks(&source).unwrap(), vec!["Desktop".to_string()]);
        export(&source, &output, &[Segment::new(1.0, 4.0)], &[false]).unwrap();
        assert!(audio_tracks(&output).unwrap().is_empty());

        let _ = std::fs::remove_file(source);
        let _ = std::fs::remove_file(output);
    }

    /// Inverting is what turns "cut this bit out" into "keep these bits".
    #[test]
    fn inverting_a_middle_range_keeps_the_outside() {
        let kept = invert(&[Segment::new(3.0, 6.0)], 10.0);
        assert_eq!(kept, vec![Segment::new(0.0, 3.0), Segment::new(6.0, 10.0)]);
    }

    #[test]
    fn inverting_merges_overlaps_rather_than_producing_gaps() {
        let kept = invert(&[Segment::new(2.0, 5.0), Segment::new(4.0, 7.0)], 10.0);
        assert_eq!(kept, vec![Segment::new(0.0, 2.0), Segment::new(7.0, 10.0)]);
    }

    #[test]
    fn inverting_everything_leaves_nothing() {
        assert!(invert(&[Segment::new(0.0, 10.0)], 10.0).is_empty());
    }

    /// Two ranges joined must add up, and must still open on a keyframe.
    #[test]
    fn several_segments_are_joined_into_one_clip() {
        let dir = temp_dir();
        let source = dir.join("multi_source.mp4");
        let output = dir.join("multi_output.mp4");
        write_source(&source);

        // Keep 1-2s and 5-7s, dropping the three seconds between them.
        let info = export(
            &source,
            &output,
            &[Segment::new(1.0, 2.0), Segment::new(5.0, 7.0)],
            &[],
        )
        .unwrap();

        // One second plus two seconds at 60 fps.
        assert_eq!(info.frames, 180);
        // The clip runs as long as its longest track, and AAC frames do not
        // divide evenly into three seconds, so the audio sets the length.
        assert!(
            (info.duration_secs - 3.0).abs() < 0.1,
            "joined clip ran {:.2}s",
            info.duration_secs
        );

        let mut file = File::open(&output).unwrap();
        let reader = Mp4Reader::open(&mut file).unwrap();
        let video = reader.video_track().unwrap();
        assert!(video.samples[0].is_sync);

        // The join itself has to be a keyframe too, or the second half cannot
        // be decoded.
        assert!(
            video.samples[60].is_sync,
            "the frame at the join is not a keyframe"
        );

        // Timestamps must run continuously, with no gap where the cut was.
        for pair in video.samples.windows(2) {
            assert!(
                pair[1].dts > pair[0].dts,
                "timestamps went backwards across the join"
            );
        }

        let _ = std::fs::remove_file(source);
        let _ = std::fs::remove_file(output);
    }

    /// Audio has to be joined the same way, or it drifts against the picture
    /// after the first cut.
    #[test]
    fn audio_is_joined_across_segments_without_gaps() {
        let dir = temp_dir();
        let source = dir.join("multi_audio_source.mp4");
        let output = dir.join("multi_audio_output.mp4");
        write_source(&source);

        export(
            &source,
            &output,
            &[Segment::new(1.0, 2.0), Segment::new(5.0, 7.0)],
            &[],
        )
        .unwrap();

        let mut file = File::open(&output).unwrap();
        let reader = Mp4Reader::open(&mut file).unwrap();
        let audio = reader.tracks.iter().find(|t| !t.is_video()).unwrap();

        assert!(
            (audio.duration_seconds() - 3.0).abs() < 0.15,
            "audio ran {:.2}s against three seconds of video",
            audio.duration_seconds()
        );

        for pair in audio.samples.windows(2) {
            assert_eq!(
                pair[1].dts,
                pair[0].dts + pair[0].duration as u64,
                "a gap opened in the audio timeline"
            );
        }

        let _ = std::fs::remove_file(source);
        let _ = std::fs::remove_file(output);
    }

    #[test]
    fn adjacent_pieces_do_not_repeat_footage() {
        let dir = temp_dir();
        let source = dir.join("adjacent_source.mp4");
        let output = dir.join("adjacent_output.mp4");
        write_source(&source);

        let info = export(
            &source,
            &output,
            &[Segment::new(0.0, 3.5), Segment::new(3.5, 6.0)],
            &[],
        )
        .unwrap();
        assert_eq!(info.frames, 360);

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
