//! One audio track: a source, an encoder, and the bookkeeping that keeps the
//! track continuous.
//!
//! Continuity is the whole difficulty. WASAPI loopback delivers nothing at all
//! while the render device is idle, so a game that is briefly silent produces a
//! gap rather than silence. Left alone that shortens the audio track relative to
//! video and everything after the gap plays early. Gaps are therefore detected
//! against the wall clock and filled with real silence.

use anyhow::Result;

use crate::aac::{AacEncoder, AacPacket};
use crate::wasapi::{AudioCapture, AudioSource};

/// Gaps below this are ignored: buffer boundaries never line up exactly and
/// padding every one of them would add more jitter than it removes.
const GAP_TOLERANCE_100NS: i64 = 50_000; // 5 ms

/// Never insert more than this much silence in one go. A larger gap means the
/// device was idle for a long stretch, and filling it in one step would stall
/// the caller.
const MAX_SILENCE_PER_POLL_100NS: i64 = 20_000_000; // 2 s

/// How far behind the clock the track is allowed to run before silence is
/// injected to catch it up. Comfortably more than one device buffer.
const IDLE_THRESHOLD_100NS: i64 = 1_500_000; // 150 ms

pub struct AudioTrack {
    pub name: String,
    capture: AudioCapture,
    encoder: AacEncoder,
    /// Wall-clock time the next sample is expected at. `None` until the first
    /// buffer establishes the origin.
    next_expected_100ns: Option<i64>,
    silence_inserted_100ns: i64,
    muted: bool,
}

impl AudioTrack {
    pub fn new(name: impl Into<String>, source: AudioSource, bitrate: u32) -> Result<Self> {
        let capture = AudioCapture::start(source)?;
        let encoder = AacEncoder::new(capture.sample_rate, 2, bitrate)?;

        Ok(Self {
            name: name.into(),
            capture,
            encoder,
            next_expected_100ns: None,
            silence_inserted_100ns: 0,
            muted: false,
        })
    }

    pub fn take_over(&mut self, old: &AudioTrack) {
        self.next_expected_100ns = old.next_expected_100ns;
        self.muted = old.muted;
    }

    pub fn is_muted(&self) -> bool {
        self.muted
    }

    /// Muting keeps capturing and keeps encoding, writing silence instead of
    /// dropping the track. A track that stopped producing would drift out of
    /// step with video, and would vanish from clips saved while muted.
    pub fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
    }

    pub fn sample_rate(&self) -> u32 {
        self.encoder.sample_rate()
    }

    pub fn channels(&self) -> u16 {
        self.encoder.channels()
    }

    pub fn audio_specific_config(&self) -> Result<Vec<u8>> {
        self.encoder.audio_specific_config()
    }

    /// Total silence this track has had to synthesise, in seconds. A large
    /// value is normal for a source that is genuinely quiet.
    pub fn silence_seconds(&self) -> f64 {
        self.silence_inserted_100ns as f64 / 10_000_000.0
    }

    /// Takes everything the device has produced and encodes it, filling any
    /// gaps, then tops the track up to `now_100ns` if the device has gone
    /// quiet.
    pub fn poll(&mut self, now_100ns: i64) -> Result<Vec<AacPacket>> {
        let mut packets = Vec::new();

        while let Ok(chunk) = self.capture.chunks.try_recv() {
            let frames = chunk.samples.len() / 2;

            if let Some(expected) = self.next_expected_100ns {
                let gap = chunk.wall_100ns - expected;
                if gap > GAP_TOLERANCE_100NS {
                    packets.extend(self.insert_silence(gap.min(MAX_SILENCE_PER_POLL_100NS))?);
                }
            } else {
                // The first buffer defines where this track starts.
                self.next_expected_100ns = Some(chunk.wall_100ns);
            }

            let start = self.next_expected_100ns.unwrap_or(chunk.wall_100ns);
            if self.muted {
                let silence = vec![0i16; chunk.samples.len()];
                packets.extend(self.encoder.encode(&silence, start)?);
            } else {
                packets.extend(self.encoder.encode(&chunk.samples, start)?);
            }
            self.next_expected_100ns = Some(start + self.frames_to_100ns(frames));
        }

        // A device that has stopped producing entirely still needs the track to
        // advance, or it will fall behind video for as long as it stays quiet.
        if let Some(expected) = self.next_expected_100ns {
            let behind = now_100ns - expected;
            if behind > IDLE_THRESHOLD_100NS {
                let fill = (behind - IDLE_THRESHOLD_100NS).min(MAX_SILENCE_PER_POLL_100NS);
                packets.extend(self.insert_silence(fill)?);
            }
        }

        Ok(packets)
    }

    /// Flushes the encoder at the end of a session.
    pub fn finish(&mut self) -> Result<Vec<AacPacket>> {
        self.encoder.finish()
    }

    fn insert_silence(&mut self, duration_100ns: i64) -> Result<Vec<AacPacket>> {
        if duration_100ns <= 0 {
            return Ok(Vec::new());
        }

        let frames = self.duration_to_frames(duration_100ns);
        if frames == 0 {
            return Ok(Vec::new());
        }

        let start = self.next_expected_100ns.unwrap_or(0);
        let silence = vec![0i16; frames * 2];
        let packets = self.encoder.encode(&silence, start)?;

        let actual = self.frames_to_100ns(frames);
        self.next_expected_100ns = Some(start + actual);
        self.silence_inserted_100ns += actual;

        Ok(packets)
    }

    fn frames_to_100ns(&self, frames: usize) -> i64 {
        frames as i64 * 10_000_000 / self.sample_rate().max(1) as i64
    }

    fn duration_to_frames(&self, duration_100ns: i64) -> usize {
        (duration_100ns.max(0) * self.sample_rate().max(1) as i64 / 10_000_000) as usize
    }
}

/// The current value of the performance counter, in the same 100ns units
/// WASAPI and Windows Graphics Capture both report timestamps in. Having one
/// clock behind every stream is what makes aligning them possible.
pub fn now_100ns() -> i64 {
    use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

    let mut counter = 0i64;
    let mut frequency = 0i64;
    // SAFETY: both take a valid out pointer and cannot fail on any supported
    // version of Windows.
    unsafe {
        let _ = QueryPerformanceCounter(&mut counter);
        let _ = QueryPerformanceFrequency(&mut frequency);
    }

    if frequency == 0 {
        return 0;
    }
    // Split the division to keep the multiplication from overflowing on a
    // machine that has been up for a long time.
    let seconds = counter / frequency;
    let remainder = counter % frequency;
    seconds * 10_000_000 + remainder * 10_000_000 / frequency
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The clock must be monotonic and expressed in 100ns units.
    #[test]
    fn performance_clock_advances() {
        let first = now_100ns();
        std::thread::sleep(std::time::Duration::from_millis(20));
        let second = now_100ns();

        assert!(second > first);
        let elapsed = second - first;
        // Twenty milliseconds is 200,000 units; allow generous scheduling slop.
        assert!(
            (100_000..5_000_000).contains(&elapsed),
            "clock advanced by {elapsed} units over 20 ms"
        );
    }
}
