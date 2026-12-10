//! Encoder settings.
//!
//! Everything a user might reasonably want to change is here rather than
//! hidden behind a "quality" slider, but the defaults are chosen for a replay
//! buffer: low latency, self-contained keyframes, and no frame reordering.

use unravel_nvenc_sys as sys;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Codec {
    #[default]
    H264,
    /// Smaller files at the same quality, but slower to decode and rejected by
    /// some editors and upload targets.
    Hevc,
}

impl Codec {
    pub(crate) fn guid(self) -> sys::GUID {
        match self {
            Codec::H264 => sys::NV_ENC_CODEC_H264_GUID,
            Codec::Hevc => sys::NV_ENC_CODEC_HEVC_GUID,
        }
    }
}

/// Speed/quality trade-off. P1 is fastest, P7 is slowest. On modern silicon the
/// encoder is rarely the bottleneck, so P5-P6 costs little.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Preset {
    P1,
    P2,
    P3,
    P4,
    #[default]
    P5,
    P6,
    P7,
}

impl Preset {
    pub(crate) fn guid(self) -> sys::GUID {
        match self {
            Preset::P1 => sys::NV_ENC_PRESET_P1_GUID,
            Preset::P2 => sys::NV_ENC_PRESET_P2_GUID,
            Preset::P3 => sys::NV_ENC_PRESET_P3_GUID,
            Preset::P4 => sys::NV_ENC_PRESET_P4_GUID,
            Preset::P5 => sys::NV_ENC_PRESET_P5_GUID,
            Preset::P6 => sys::NV_ENC_PRESET_P6_GUID,
            Preset::P7 => sys::NV_ENC_PRESET_P7_GUID,
        }
    }
}

/// What the encoder should optimise for. This changes far more than the preset
/// does: it selects the internal rate-control and reordering behaviour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Tuning {
    /// Best quality per bit, but the encoder may buffer frames.
    HighQuality,
    /// The right choice for a replay buffer: bounded latency, no surprises when
    /// the buffer is cut at an arbitrary point.
    #[default]
    LowLatency,
    UltraLowLatency,
    /// Mathematically lossless. Enormous files; useful only for short clips
    /// destined for further editing.
    Lossless,
}

impl Tuning {
    pub(crate) fn to_sys(self) -> sys::NV_ENC_TUNING_INFO {
        match self {
            Tuning::HighQuality => sys::NV_ENC_TUNING_INFO::NV_ENC_TUNING_INFO_HIGH_QUALITY,
            Tuning::LowLatency => sys::NV_ENC_TUNING_INFO::NV_ENC_TUNING_INFO_LOW_LATENCY,
            Tuning::UltraLowLatency => {
                sys::NV_ENC_TUNING_INFO::NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY
            }
            Tuning::Lossless => sys::NV_ENC_TUNING_INFO::NV_ENC_TUNING_INFO_LOSSLESS,
        }
    }
}

/// How bits are spent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum RateControl {
    /// Fixed quantiser: quality stays constant and file size varies with what
    /// is on screen. The most honest choice for gameplay clips, where a static
    /// menu should not be given the same bitrate as a firefight.
    ConstantQuality { qp: u32 },
    /// Fixed average bitrate with a ceiling.
    Vbr {
        average_bitrate: u32,
        max_bitrate: u32,
    },
    /// Constant bitrate. Wastes bits on simple scenes; mainly useful for
    /// streaming, where the pipe width is fixed.
    Cbr { bitrate: u32 },
}

impl Default for RateControl {
    fn default() -> Self {
        // Visually transparent for gameplay at 1080p-1440p without the file
        // bloat of a high fixed bitrate.
        RateControl::ConstantQuality { qp: 23 }
    }
}

/// Extra analysis passes. Costs encoder time, improves bit allocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Multipass {
    #[default]
    Disabled,
    QuarterResolution,
    FullResolution,
}

impl Multipass {
    pub(crate) fn to_sys(self) -> sys::_NV_ENC_MULTI_PASS {
        match self {
            Multipass::Disabled => sys::_NV_ENC_MULTI_PASS::NV_ENC_MULTI_PASS_DISABLED,
            Multipass::QuarterResolution => {
                sys::_NV_ENC_MULTI_PASS::NV_ENC_TWO_PASS_QUARTER_RESOLUTION
            }
            Multipass::FullResolution => sys::_NV_ENC_MULTI_PASS::NV_ENC_TWO_PASS_FULL_RESOLUTION,
        }
    }
}

/// Colour metadata written into the bitstream so players reproduce what the
/// converter actually encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct VideoSignal {
    pub full_range: bool,
    /// True for BT.709, false for BT.601.
    pub bt709: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct EncoderConfig {
    pub codec: Codec,
    pub width: u32,
    pub height: u32,
    pub fps_numerator: u32,
    pub fps_denominator: u32,
    pub preset: Preset,
    pub tuning: Tuning,
    pub rate_control: RateControl,
    pub multipass: Multipass,
    /// Frames between IDR frames. This is the granularity at which the replay
    /// buffer can be cut, so shorter means tighter clip start times at a small
    /// bitrate cost. Expressed in seconds by the app layer.
    pub gop_length: u32,
    /// Consecutive B-frames. Improves compression but reorders output, which
    /// costs latency and complicates cutting. Zero suits a replay buffer.
    pub b_frames: u32,
    /// Lookahead depth in frames; 0 disables it. Cannot be combined with the
    /// lowest-latency tunings.
    pub lookahead: u32,
    /// Spatial adaptive quantisation: spends bits where the eye notices.
    pub adaptive_quantization: bool,
    /// 1-15, or 0 to let the encoder choose.
    pub aq_strength: u32,
    pub video_signal: VideoSignal,
    /// Whether colour is stored at full resolution.
    ///
    /// This is the ceiling on how sharp a clip can look. 4:2:0 throws away
    /// three quarters of the colour information before the encoder ever sees
    /// it, which no quantiser setting can recover, and it is what makes text
    /// and hard colour edges look soft.
    pub full_chroma: bool,
}

impl Default for EncoderConfig {
    fn default() -> Self {
        Self {
            codec: Codec::H264,
            width: 1920,
            height: 1080,
            fps_numerator: 60,
            fps_denominator: 1,
            preset: Preset::P5,
            tuning: Tuning::LowLatency,
            rate_control: RateControl::default(),
            multipass: Multipass::Disabled,
            // One second between keyframes: the buffer can be cut to within a
            // second of the requested start without re-encoding.
            gop_length: 60,
            b_frames: 0,
            lookahead: 0,
            adaptive_quantization: true,
            aq_strength: 0,
            video_signal: VideoSignal {
                full_range: false,
                bt709: true,
            },
            // Off by default: it multiplies the bitrate and some players and
            // editors refuse 4:4:4 H.264 outright.
            full_chroma: false,
        }
    }
}

impl EncoderConfig {
    /// Frames the encoder can hold at once, which is how many input surfaces
    /// the caller must supply so that none is overwritten while still queued.
    pub fn required_input_surfaces(&self) -> usize {
        (self.b_frames as usize + self.lookahead as usize + 4).max(4)
    }

    pub fn fps(&self) -> f64 {
        self.fps_numerator as f64 / self.fps_denominator.max(1) as f64
    }
}
