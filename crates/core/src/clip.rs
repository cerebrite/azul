//! Turning buffered packets into a file on disk.

use std::fs::File;
use std::io::BufWriter;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use rewind_mux::{
    annexb, mp4::VideoTrack, Mp4Builder, ParameterSets, Sample, VideoCodec,
};
use rewind_nvenc::Codec;

use crate::ring::StoredPacket;

/// What the encoder produced, as the muxer needs to describe it.
#[derive(Debug, Clone, Copy)]
pub struct VideoInfo {
    pub codec: Codec,
    pub width: u16,
    pub height: u16,
    /// Ticks per second of the packet timestamps.
    pub timescale: u32,
}

#[derive(Debug, Clone)]
pub struct ClipInfo {
    pub path: PathBuf,
    pub bytes: u64,
    pub duration_secs: f64,
    pub frames: usize,
}

/// Writes buffered packets out as an MP4.
///
/// The first packet must be a keyframe; the ring buffer guarantees this, and it
/// is checked here because a clip that starts mid-group plays back as garbage.
pub fn write_clip(path: &Path, packets: &[StoredPacket], video: VideoInfo) -> Result<ClipInfo> {
    if packets.is_empty() {
        bail!("nothing buffered to save");
    }
    if !packets[0].is_keyframe {
        bail!("the buffered range does not begin at a keyframe");
    }

    let codec = match video.codec {
        Codec::H264 => VideoCodec::Avc,
        Codec::Hevc => VideoCodec::Hevc,
    };

    // The parameter sets are collected from the packets themselves. The encoder
    // is configured to repeat them at every keyframe precisely so that any
    // buffered range is self-describing.
    let mut sets = ParameterSets::default();
    let samples: Vec<Vec<u8>> = packets
        .iter()
        .map(|p| annexb::to_length_prefixed(codec.to_annexb(), &p.data, &mut sets))
        .collect();

    if !sets.is_complete() {
        bail!("no parameter sets found in the buffered packets");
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
    let track = builder.video_track();

    // Timestamps are rebased so the clip starts at zero rather than wherever
    // the buffer happened to be.
    let origin = packets[0].dts;
    let durations = sample_durations(packets);

    for (index, packet) in packets.iter().enumerate() {
        builder.push_sample(
            track,
            Sample {
                data: samples[index].clone(),
                dts: (packet.dts - origin).max(0) as u64,
                duration: durations[index],
                composition_offset: (packet.pts - packet.dts) as i32,
                is_sync: packet.is_keyframe,
            },
        );
    }

    let duration_secs = builder.duration_seconds();
    let frames = builder.sample_count(track);

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("could not create {}", parent.display()))?;
    }
    let file = File::create(path).with_context(|| format!("could not create {}", path.display()))?;
    let mut out = BufWriter::new(file);
    let bytes = builder
        .write(&mut out)
        .with_context(|| format!("failed writing {}", path.display()))?;

    Ok(ClipInfo {
        path: path.to_path_buf(),
        bytes,
        duration_secs,
        frames,
    })
}

/// Per-sample durations, taken from the gap to the next packet.
///
/// The final sample has no successor, so it inherits the previous duration.
/// Guessing is unavoidable here and a one-frame error at the very end is
/// invisible.
fn sample_durations(packets: &[StoredPacket]) -> Vec<u32> {
    let mut durations = Vec::with_capacity(packets.len());

    for window in packets.windows(2) {
        durations.push((window[1].dts - window[0].dts).max(0) as u32);
    }
    let last = durations.last().copied().unwrap_or(1);
    durations.push(last.max(1));

    durations
}

/// A filename that sorts chronologically and never collides within a second.
pub fn timestamped_name(prefix: &str, when: std::time::SystemTime) -> String {
    let secs = when
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    let (year, month, day, hour, minute, second) = civil_from_unix(secs as i64);
    format!("{prefix}_{year:04}-{month:02}-{day:02}_{hour:02}-{minute:02}-{second:02}.mp4")
}

/// Converts Unix seconds to a UTC calendar date, using Howard Hinnant's
/// days-from-civil algorithm run in reverse. Avoids pulling in a date library
/// for what is only ever used to name files.
fn civil_from_unix(secs: i64) -> (i64, u32, u32, u32, u32, u32) {
    let days = secs.div_euclid(86_400);
    let time = secs.rem_euclid(86_400);

    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };

    (
        year,
        m as u32,
        d as u32,
        (time / 3600) as u32,
        ((time % 3600) / 60) as u32,
        (time % 60) as u32,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_come_from_the_gap_to_the_next_packet() {
        let packets: Vec<StoredPacket> = [0i64, 10, 20, 35]
            .iter()
            .map(|&dts| StoredPacket {
                data: Vec::new(),
                pts: dts,
                dts,
                is_keyframe: dts == 0,
            })
            .collect();

        assert_eq!(sample_durations(&packets), vec![10, 10, 15, 15]);
    }

    #[test]
    fn a_single_packet_still_gets_a_duration() {
        let packets = vec![StoredPacket {
            data: Vec::new(),
            pts: 0,
            dts: 0,
            is_keyframe: true,
        }];
        assert_eq!(sample_durations(&packets), vec![1]);
    }

    #[test]
    fn refuses_a_range_that_does_not_start_at_a_keyframe() {
        let packets = vec![StoredPacket {
            data: vec![0, 0, 0, 1, 0x41],
            pts: 0,
            dts: 0,
            is_keyframe: false,
        }];
        let result = write_clip(
            Path::new("unused.mp4"),
            &packets,
            VideoInfo {
                codec: Codec::H264,
                width: 16,
                height: 16,
                timescale: 60,
            },
        );
        assert!(result.is_err());
    }

    #[test]
    fn names_sort_chronologically() {
        use std::time::{Duration, UNIX_EPOCH};
        // 2026-08-13T13:45:30Z
        let when = UNIX_EPOCH + Duration::from_secs(1_786_628_730);
        assert_eq!(
            timestamped_name("clip", when),
            "clip_2026-08-13_13-45-30.mp4"
        );
    }
}
