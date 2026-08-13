//! User settings, stored as TOML next to the executable's data directory.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use rewind_audio::AudioSource;
use rewind_capture::{ColorMatrix, ColorRange, ColorSettings};
use rewind_nvenc::{Codec, EncoderConfig, Multipass, Preset, RateControl, Tuning, VideoSignal};
use serde::{Deserialize, Serialize};

use crate::hotkey::{key_from_name, Binding, Modifiers};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub capture: CaptureConfig,
    pub video: VideoConfig,
    pub audio: AudioConfig,
    pub buffer: BufferConfig,
    pub output: OutputConfig,
    pub hotkeys: HotkeyConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AudioConfig {
    pub enabled: bool,
    /// Each entry becomes its own track in the MP4, so sources can be muted
    /// and balanced separately in an editor instead of being mixed down at
    /// capture time.
    pub tracks: Vec<AudioTrackConfig>,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            tracks: vec![
                AudioTrackConfig {
                    name: "Desktop".into(),
                    bitrate: 128_000,
                    source: AudioSource::SystemLoopback,
                },
                AudioTrackConfig {
                    name: "Microphone".into(),
                    bitrate: 128_000,
                    source: AudioSource::Microphone,
                },
            ],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioTrackConfig {
    /// Shown in the editor's track list.
    pub name: String,
    pub bitrate: u32,
    pub source: AudioSource,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CaptureConfig {
    /// Display device name such as `\\.\DISPLAY1`, or empty for the primary.
    pub monitor: String,
    /// Capture this window's process instead of a display, matched on the
    /// window title. Takes precedence over `monitor` when set.
    pub window_title: String,
    pub capture_cursor: bool,
    /// The yellow capture border. Windows ignores the request on builds that
    /// do not support hiding it.
    pub show_border: bool,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            monitor: String::new(),
            window_title: String::new(),
            capture_cursor: true,
            show_border: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct VideoConfig {
    pub codec: Codec,
    pub fps: u32,
    /// Downscale to this height, or 0 to keep the source resolution. Width
    /// follows the source aspect ratio.
    pub height: u32,
    pub preset: Preset,
    pub tuning: Tuning,
    pub rate_control: RateControl,
    pub multipass: Multipass,
    /// Seconds between keyframes. This is the granularity at which a clip can
    /// start, so shorter means tighter cuts at a small bitrate cost.
    pub keyframe_interval_secs: f32,
    pub b_frames: u32,
    pub lookahead: u32,
    pub adaptive_quantization: bool,
    /// 1-15, or 0 to let the encoder decide.
    pub aq_strength: u32,
    pub color_matrix: ColorMatrixSetting,
    pub color_range: ColorRangeSetting,
}

impl Default for VideoConfig {
    fn default() -> Self {
        Self {
            codec: Codec::H264,
            fps: 60,
            height: 0,
            preset: Preset::P5,
            tuning: Tuning::LowLatency,
            rate_control: RateControl::default(),
            multipass: Multipass::Disabled,
            keyframe_interval_secs: 1.0,
            b_frames: 0,
            lookahead: 0,
            adaptive_quantization: true,
            aq_strength: 0,
            color_matrix: ColorMatrixSetting::Bt709,
            color_range: ColorRangeSetting::Limited,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ColorMatrixSetting {
    Bt709,
    Bt601,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ColorRangeSetting {
    Limited,
    Full,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BufferConfig {
    /// How far back the replay buffer reaches.
    pub length_secs: f64,
    /// How much of that is saved when the hotkey fires. Defaults to the whole
    /// buffer.
    pub clip_secs: f64,
    /// Hard ceiling on buffer memory. Reached before the length target only
    /// when the bitrate is very high.
    pub memory_limit_mb: usize,
}

impl Default for BufferConfig {
    fn default() -> Self {
        Self {
            length_secs: 120.0,
            clip_secs: 30.0,
            memory_limit_mb: 512,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OutputConfig {
    pub directory: PathBuf,
    pub clip_prefix: String,
    pub recording_prefix: String,
}

impl Default for OutputConfig {
    fn default() -> Self {
        Self {
            directory: default_video_directory(),
            clip_prefix: "clip".into(),
            recording_prefix: "recording".into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HotkeyConfig {
    pub save_clip: HotkeyBinding,
    pub toggle_recording: HotkeyBinding,
}

impl Default for HotkeyConfig {
    fn default() -> Self {
        Self {
            save_clip: HotkeyBinding {
                ctrl: true,
                alt: false,
                shift: true,
                win: false,
                key: "F9".into(),
            },
            toggle_recording: HotkeyBinding {
                ctrl: true,
                alt: false,
                shift: true,
                win: false,
                key: "F10".into(),
            },
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HotkeyBinding {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
    /// A key name such as `F9`, `A`, `5` or `Insert`.
    pub key: String,
}

impl Default for HotkeyBinding {
    fn default() -> Self {
        Self {
            ctrl: true,
            alt: false,
            shift: true,
            win: false,
            key: "F9".into(),
        }
    }
}

impl HotkeyBinding {
    pub fn to_binding(&self) -> Result<Binding> {
        let key = key_from_name(&self.key)
            .with_context(|| format!("'{}' is not a key this build recognises", self.key))?;
        Ok(Binding {
            modifiers: Modifiers {
                ctrl: self.ctrl,
                alt: self.alt,
                shift: self.shift,
                win: self.win,
            },
            key,
        })
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            capture: CaptureConfig::default(),
            video: VideoConfig::default(),
            audio: AudioConfig::default(),
            buffer: BufferConfig::default(),
            output: OutputConfig::default(),
            hotkeys: HotkeyConfig::default(),
        }
    }
}

impl Config {
    /// Loads the config, writing a commented default file if none exists.
    pub fn load_or_create(path: &Path) -> Result<Self> {
        if !path.exists() {
            let config = Config::default();
            config.save(path)?;
            log::info!("wrote default configuration to {}", path.display());
            return Ok(config);
        }

        let text = std::fs::read_to_string(path)
            .with_context(|| format!("could not read {}", path.display()))?;
        toml::from_str(&text).with_context(|| format!("could not parse {}", path.display()))
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("could not create {}", parent.display()))?;
        }
        let text = toml::to_string_pretty(self).context("could not serialise the configuration")?;
        std::fs::write(path, text).with_context(|| format!("could not write {}", path.display()))
    }

    pub fn color_settings(&self) -> ColorSettings {
        ColorSettings {
            matrix: match self.video.color_matrix {
                ColorMatrixSetting::Bt709 => ColorMatrix::Bt709,
                ColorMatrixSetting::Bt601 => ColorMatrix::Bt601,
            },
            range: match self.video.color_range {
                ColorRangeSetting::Limited => ColorRange::Limited,
                ColorRangeSetting::Full => ColorRange::Full,
            },
        }
    }

    /// Builds the encoder configuration for a capture of `source_width` by
    /// `source_height`.
    pub fn encoder_config(&self, source_width: u32, source_height: u32) -> EncoderConfig {
        let (width, height) = self.scaled_dimensions(source_width, source_height);
        let fps = self.video.fps.max(1);

        EncoderConfig {
            codec: self.video.codec,
            width,
            height,
            fps_numerator: fps,
            fps_denominator: 1,
            preset: self.video.preset,
            tuning: self.video.tuning,
            rate_control: self.video.rate_control,
            multipass: self.video.multipass,
            gop_length: ((self.video.keyframe_interval_secs.max(0.1)) * fps as f32) as u32,
            b_frames: self.video.b_frames,
            lookahead: self.video.lookahead,
            adaptive_quantization: self.video.adaptive_quantization,
            aq_strength: self.video.aq_strength,
            video_signal: VideoSignal {
                full_range: self.video.color_range == ColorRangeSetting::Full,
                bt709: self.video.color_matrix == ColorMatrixSetting::Bt709,
            },
        }
    }

    /// Output dimensions, preserving aspect ratio and rounded to the even
    /// values NV12 requires.
    fn scaled_dimensions(&self, width: u32, height: u32) -> (u32, u32) {
        if self.video.height == 0 || self.video.height >= height {
            return (width.next_multiple_of(2), height.next_multiple_of(2));
        }
        let target = self.video.height;
        let scaled_width = (width as f64 * target as f64 / height as f64).round() as u32;
        (scaled_width.next_multiple_of(2), target.next_multiple_of(2))
    }

    pub fn memory_limit_bytes(&self) -> usize {
        self.buffer.memory_limit_mb.saturating_mul(1024 * 1024)
    }
}

/// The user's Videos folder, falling back to the working directory.
fn default_video_directory() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .map(|home| PathBuf::from(home).join("Videos").join("Rewind"))
        .unwrap_or_else(|| PathBuf::from("clips"))
}

/// Where the configuration lives.
pub fn default_config_path() -> PathBuf {
    std::env::var_os("APPDATA")
        .map(|dir| PathBuf::from(dir).join("Rewind").join("config.toml"))
        .unwrap_or_else(|| PathBuf::from("rewind.toml"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_survive_a_round_trip() {
        let text = toml::to_string_pretty(&Config::default()).unwrap();
        let parsed: Config = toml::from_str(&text).unwrap();
        assert_eq!(parsed.video.fps, 60);
        assert_eq!(parsed.buffer.length_secs, 120.0);
        assert_eq!(parsed.hotkeys.save_clip.key, "F9");
    }

    #[test]
    fn scaling_preserves_aspect_ratio_and_evenness() {
        let mut config = Config::default();
        config.video.height = 1080;
        assert_eq!(config.scaled_dimensions(2560, 1440), (1920, 1080));

        // An odd result must still be rounded up to an even width.
        config.video.height = 720;
        let (w, h) = config.scaled_dimensions(1366, 768);
        assert_eq!(h, 720);
        assert_eq!(w % 2, 0);
    }

    #[test]
    fn upscaling_is_not_attempted() {
        let mut config = Config::default();
        config.video.height = 2160;
        assert_eq!(config.scaled_dimensions(1920, 1080), (1920, 1080));
    }

    #[test]
    fn keyframe_interval_becomes_a_gop_length_in_frames() {
        let mut config = Config::default();
        config.video.fps = 60;
        config.video.keyframe_interval_secs = 2.0;
        assert_eq!(config.encoder_config(1920, 1080).gop_length, 120);
    }

    #[test]
    fn unknown_keys_are_rejected_rather_than_silently_ignored() {
        let text = "[video]\nfps = 60\nnonsense = true\n";
        assert!(toml::from_str::<Config>(text).is_err());
    }
}
