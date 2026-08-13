//! Converting whatever WASAPI hands back into the interleaved 16-bit stereo
//! the AAC encoder wants.
//!
//! No resampling happens anywhere: the encoder is configured at the device's
//! own rate, so a 44.1 kHz device produces a 44.1 kHz track. MP4 stores a
//! timescale per track, so mixed rates across tracks are not a problem, and
//! avoiding a resampler avoids the quality loss a cheap one would introduce.

/// How samples arrive from the device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SampleFormat {
    F32,
    I16,
    /// 32-bit integer samples, which some professional interfaces report.
    I32,
}

#[derive(Debug, Clone, Copy)]
pub struct StreamFormat {
    pub sample_rate: u32,
    pub channels: u16,
    pub sample_format: SampleFormat,
}

impl StreamFormat {
    pub fn bytes_per_frame(&self) -> usize {
        let width = match self.sample_format {
            SampleFormat::I16 => 2,
            SampleFormat::F32 | SampleFormat::I32 => 4,
        };
        width * self.channels as usize
    }
}

/// Converts one buffer to interleaved 16-bit stereo.
///
/// Channel counts above two are folded down: front left and right carry
/// through, and centre is mixed into both at -3 dB, which is the conventional
/// downmix and keeps dialogue audible.
pub fn to_stereo_i16(input: &[u8], format: StreamFormat, out: &mut Vec<i16>) {
    let channels = format.channels.max(1) as usize;
    let frames = input.len() / format.bytes_per_frame().max(1);
    out.clear();
    out.reserve(frames * 2);

    for frame in 0..frames {
        let base = frame * channels;
        let (left, right) = match channels {
            1 => {
                let mono = read_sample(input, base, format.sample_format);
                (mono, mono)
            }
            2 => (
                read_sample(input, base, format.sample_format),
                read_sample(input, base + 1, format.sample_format),
            ),
            _ => {
                // Channel order for multichannel WAVE is front left, front
                // right, front centre, LFE, then surrounds.
                let fl = read_sample(input, base, format.sample_format);
                let fr = read_sample(input, base + 1, format.sample_format);
                let fc = read_sample(input, base + 2, format.sample_format);
                const CENTRE_GAIN: f32 = std::f32::consts::FRAC_1_SQRT_2;
                (fl + fc * CENTRE_GAIN, fr + fc * CENTRE_GAIN)
            }
        };

        out.push(clamp_to_i16(left));
        out.push(clamp_to_i16(right));
    }
}

fn read_sample(input: &[u8], index: usize, format: SampleFormat) -> f32 {
    match format {
        SampleFormat::F32 => {
            let at = index * 4;
            input
                .get(at..at + 4)
                .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                .unwrap_or(0.0)
        }
        SampleFormat::I16 => {
            let at = index * 2;
            input
                .get(at..at + 2)
                .map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0)
                .unwrap_or(0.0)
        }
        SampleFormat::I32 => {
            let at = index * 4;
            input
                .get(at..at + 4)
                .map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f32 / 2_147_483_648.0)
                .unwrap_or(0.0)
        }
    }
}

/// Downmixing can push a sample past full scale, so clamp rather than wrap.
fn clamp_to_i16(sample: f32) -> i16 {
    (sample.clamp(-1.0, 1.0) * 32767.0) as i16
}

/// The index AAC uses to name a sample rate, or `None` for a rate AAC cannot
/// represent.
pub fn sample_rate_index(rate: u32) -> Option<u8> {
    const RATES: [u32; 13] = [
        96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350,
    ];
    RATES.iter().position(|&r| r == rate).map(|i| i as u8)
}

/// Builds the AudioSpecificConfig for AAC-LC.
///
/// This is synthesised rather than read back from the encoder: for AAC-LC the
/// two bytes are fully determined by the rate and channel count, and deriving
/// them avoids depending on how a particular Media Foundation build lays out
/// its user data blob.
pub fn audio_specific_config(sample_rate: u32, channels: u16) -> Option<Vec<u8>> {
    let rate_index = sample_rate_index(sample_rate)?;
    // Object type 2 is AAC-LC.
    const AAC_LC: u8 = 2;
    let channel_config = channels.min(2) as u8;

    // 5 bits object type, 4 bits rate index, 4 bits channel config, then three
    // zero bits of GASpecificConfig.
    let first = (AAC_LC << 3) | (rate_index >> 1);
    let second = ((rate_index & 1) << 7) | (channel_config << 3);
    Some(vec![first, second])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mono_is_duplicated_to_both_channels() {
        let input = 0.5f32.to_le_bytes();
        let mut out = Vec::new();
        to_stereo_i16(
            &input,
            StreamFormat {
                sample_rate: 48000,
                channels: 1,
                sample_format: SampleFormat::F32,
            },
            &mut out,
        );
        assert_eq!(out.len(), 2);
        assert_eq!(out[0], out[1]);
        assert!((out[0] as i32 - 16383).abs() <= 2, "got {}", out[0]);
    }

    #[test]
    fn stereo_passes_through_unchanged() {
        let mut input = Vec::new();
        input.extend_from_slice(&1.0f32.to_le_bytes());
        input.extend_from_slice(&(-1.0f32).to_le_bytes());
        let mut out = Vec::new();
        to_stereo_i16(
            &input,
            StreamFormat {
                sample_rate: 48000,
                channels: 2,
                sample_format: SampleFormat::F32,
            },
            &mut out,
        );
        assert_eq!(out, vec![32767, -32767]);
    }

    /// Downmixing must never wrap around into the opposite polarity.
    #[test]
    fn downmix_clamps_instead_of_wrapping() {
        let mut input = Vec::new();
        for value in [1.0f32, 1.0, 1.0, 0.0, 0.0, 0.0] {
            input.extend_from_slice(&value.to_le_bytes());
        }
        let mut out = Vec::new();
        to_stereo_i16(
            &input,
            StreamFormat {
                sample_rate: 48000,
                channels: 6,
                sample_format: SampleFormat::F32,
            },
            &mut out,
        );
        assert_eq!(out, vec![32767, 32767]);
    }

    #[test]
    fn integer_input_is_scaled_to_full_range() {
        let input = (-32768i16).to_le_bytes();
        let mut out = Vec::new();
        to_stereo_i16(
            &input,
            StreamFormat {
                sample_rate: 48000,
                channels: 1,
                sample_format: SampleFormat::I16,
            },
            &mut out,
        );
        assert_eq!(out[0], -32767);
    }

    #[test]
    fn audio_specific_config_matches_the_known_encoding() {
        // 48 kHz stereo AAC-LC is the well-known 0x11 0x90.
        assert_eq!(audio_specific_config(48000, 2), Some(vec![0x11, 0x90]));
        // 44.1 kHz stereo is 0x12 0x10.
        assert_eq!(audio_specific_config(44100, 2), Some(vec![0x12, 0x10]));
        // 48 kHz mono.
        assert_eq!(audio_specific_config(48000, 1), Some(vec![0x11, 0x88]));
    }

    #[test]
    fn unsupported_rates_are_rejected() {
        assert_eq!(audio_specific_config(37000, 2), None);
    }
}
