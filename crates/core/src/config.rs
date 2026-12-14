//! User settings, stored as TOML next to the executable's data directory.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use azul_audio::AudioSource;
use azul_capture::{ColorMatrix, ColorRange, ColorSettings};
use azul_nvenc::{Codec, EncoderConfig, Multipass, Preset, RateControl, Tuning, VideoSignal};
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};

use crate::hotkey::{key_from_name, Binding, Modifiers};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub general: GeneralConfig,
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
    pub game_music: bool,
    /// Each entry becomes its own track in the MP4, so sources can be muted
    /// and balanced separately in an editor instead of being mixed down at
    /// capture time.
    pub tracks: Vec<AudioTrackConfig>,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            game_music: false,
            tracks: vec![
                AudioTrackConfig {
                    name: "Desktop".into(),
                    bitrate: 128_000,
                    source: AudioSource::Process {
                        executable: "Spotify.exe".into(),
                        exclude: true,
                    },
                },
                AudioTrackConfig {
                    name: "Microphone".into(),
                    bitrate: 128_000,
                    source: AudioSource::Microphone { device: String::new() },
                },
                AudioTrackConfig {
                    name: "Music".into(),
                    bitrate: 128_000,
                    source: AudioSource::Process {
                        executable: "Spotify.exe".into(),
                        exclude: false,
                    },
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
    pub mode: CaptureMode,
    /// Display device name such as `\\.\DISPLAY1`, or empty for the primary.
    pub monitor: String,
    #[serde(skip_serializing)]
    window_title: IgnoredAny,
    pub capture_cursor: bool,
    /// The yellow capture border. Windows ignores the request on builds that
    /// do not support hiding it.
    pub show_border: bool,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            mode: CaptureMode::Screen,
            monitor: String::new(),
            window_title: IgnoredAny,
            capture_cursor: true,
            show_border: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GeneralConfig {
    pub launch_on_startup: bool,
    pub start_minimized: bool,
    pub discord_rpc: bool,
    pub voice_clip: bool,
    pub wake_word: String,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            launch_on_startup: false,
            start_minimized: true,
            discord_rpc: true,
            voice_clip: false,
            wake_word: "azul".into(),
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
    /// Keep colour at full resolution rather than subsampling it.
    ///
    /// This is the real ceiling on sharpness. Everything else only decides how
    /// much of the remaining detail survives; this decides how much detail
    /// reaches the encoder at all.
    pub full_chroma: bool,
}

impl Default for VideoConfig {
    fn default() -> Self {
        Self {
            codec: Codec::H264,
            fps: 60,
            height: 1080,
            preset: Preset::P5,
            tuning: Tuning::LowLatency,
            rate_control: RateControl::Vbr {
                average_bitrate: 12_000_000,
                max_bitrate: 24_000_000,
            },
            multipass: Multipass::Disabled,
            keyframe_interval_secs: 0.5,
            b_frames: 0,
            lookahead: 0,
            adaptive_quantization: true,
            aq_strength: 0,
            color_matrix: ColorMatrixSetting::Bt709,
            color_range: ColorRangeSetting::Limited,
            full_chroma: false,
        }
    }
}

/// A named quality level, standing in for the several encoder settings that
/// actually decide how a clip looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quality {
    Smaller,
    Balanced,
    High,
    /// Visually indistinguishable from the source for gameplay. Large files:
    /// expect several times the bitrate of Balanced.
    CrystalClear,
}

impl Quality {
    pub const ALL: [Quality; 4] = [
        Quality::Smaller,
        Quality::Balanced,
        Quality::High,
        Quality::CrystalClear,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Quality::Smaller => "Smaller files",
            Quality::Balanced => "Balanced",
            Quality::High => "High",
            Quality::CrystalClear => "Crystal clear",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Quality::Smaller => "Noticeably compressed in busy scenes, but easy to upload.",
            Quality::Balanced => "Good for most gameplay, around 15-25 Mb/s at 1080p60.",
            Quality::High => "Very close to the source. Around 35-50 Mb/s at 1080p60.",
            Quality::CrystalClear => {
                "As close to the source as this codec gets while staying playable everywhere. \
                 Very large files."
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CaptureMode {
    Screen,
    Game,
}

#[derive(Debug)]
pub struct Game {
    pub process: &'static str,
    pub name: &'static str,
    pub art: &'static str,
}

pub const SUPPORTED_GAMES: &[Game] = &[
    Game {
        process: "RobloxPlayerBeta.exe",
        name: "Roblox",
        art: "roblox",
    },
    Game {
        process: "DeadByDaylight-Win64-Shipping.exe",
        name: "Dead by Daylight",
        art: "deadbydaylight",
    },
    Game {
        process: "RobloxStudioBeta.exe",
        name: "Roblox Studio",
        art: "robloxstudio",
    },
    Game {
        process: "Cyberpunk2077.exe",
        name: "Cyberpunk 2077",
        art: "cyberpunk2077",
    },
];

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
    /// How much of the past a saved clip contains.
    pub clip_secs: f64,
    /// How much is captured *after* the hotkey is pressed. The save waits this
    /// long before writing, so a clip can include the reaction to whatever
    /// prompted it.
    pub after_secs: f64,
    /// How far back the buffer keeps footage, which is the furthest a clip
    /// could ever reach. Zero means "work it out from the clip length", which
    /// is what most people want — there is no reason to hold two minutes in
    /// memory to save thirty seconds.
    pub length_secs: f64,
    /// Hard ceiling on buffer memory. Reached before the length target only
    /// when the bitrate is very high.
    pub memory_limit_mb: usize,
}

impl Default for BufferConfig {
    fn default() -> Self {
        Self {
            clip_secs: 30.0,
            after_secs: 0.0,
            length_secs: 0.0,
            memory_limit_mb: 4096,
        }
    }
}

impl BufferConfig {
    /// How much footage to actually keep.
    ///
    /// A little headroom past the clip length covers the keyframe snap and the
    /// gap between the hotkey firing and the save running.
    pub fn effective_length_secs(&self) -> f64 {
        let needed = self.clip_secs + self.after_secs + 10.0;
        if self.length_secs <= 0.0 {
            needed
        } else {
            self.length_secs.max(needed)
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OutputConfig {
    pub directory: PathBuf,
    #[serde(skip_serializing)]
    clip_prefix: IgnoredAny,
    #[serde(skip_serializing)]
    recording_prefix: IgnoredAny,
    pub upload_domain: String,
    pub toast_corner: ToastCorner,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ToastCorner {
    TopLeft,
    #[default]
    TopRight,
    BottomLeft,
    BottomRight,
}

impl Default for OutputConfig {
    fn default() -> Self {
        Self {
            directory: default_video_directory(),
            clip_prefix: IgnoredAny,
            recording_prefix: IgnoredAny,
            upload_domain: "clips.getazul.cc".to_string(),
            toast_corner: ToastCorner::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HotkeyConfig {
    pub save_clip: HotkeyBinding,
    pub toggle_recording: HotkeyBinding,
    /// Brings the window to the front from wherever you are.
    pub open_window: HotkeyBinding,
}

impl Default for HotkeyConfig {
    fn default() -> Self {
        let base = |key: &str| HotkeyBinding {
            ctrl: true,
            alt: false,
            shift: true,
            win: false,
            key: key.into(),
        };
        Self {
            save_clip: base("F9"),
            toggle_recording: base("F10"),
            open_window: base("F1"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
        let staging = path.with_extension("toml.tmp");
        std::fs::write(&staging, text)
            .with_context(|| format!("could not write {}", staging.display()))?;
        std::fs::rename(&staging, path)
            .with_context(|| format!("could not replace {}", path.display()))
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
            full_chroma: self.video.full_chroma,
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

    /// Applies a named quality level.
    ///
    /// Quality is not one number. The quantiser sets how much detail survives,
    /// but the preset and especially the tuning decide how hard the encoder is
    /// allowed to work to keep it — a low quantiser under a low-latency tuning
    /// still throws away detail, because that tuning exists to bound latency
    /// rather than to look good.
    pub fn apply_quality(&mut self, quality: Quality) {
        let (qp, preset, tuning, full_chroma) = match quality {
            Quality::Smaller => (25, Preset::P4, Tuning::LowLatency, false),
            Quality::Balanced => (21, Preset::P5, Tuning::LowLatency, false),
            Quality::High => (16, Preset::P6, Tuning::HighQuality, false),
            // Deliberately not full chroma, despite that being the one thing
            // that would sharpen text further. Windows cannot decode 4:4:4
            // H.264 at all: neither NVDEC nor the system decoder supports the
            // profile, so such a clip cannot be played, scrubbed or trimmed in
            // this application, and most editors reject it too. It stays an
            // explicit opt-in rather than something a quality preset turns on
            // behind your back.
            Quality::CrystalClear => (10, Preset::P7, Tuning::HighQuality, false),
        };

        self.video.rate_control = RateControl::ConstantQuality { qp };
        self.video.preset = preset;
        self.video.tuning = tuning;
        self.video.full_chroma = full_chroma;
        self.video.adaptive_quantization = true;
    }

    /// Which named level the current settings correspond to, if any.
    pub fn quality(&self) -> Option<Quality> {
        let qp = match self.video.rate_control {
            RateControl::ConstantQuality { qp } => qp,
            _ => return None,
        };

        [
            Quality::Smaller,
            Quality::Balanced,
            Quality::High,
            Quality::CrystalClear,
        ]
        .into_iter()
        .find(|&quality| {
            let mut probe = self.clone();
            probe.apply_quality(quality);
            matches!(
                probe.video.rate_control,
                RateControl::ConstantQuality { qp: probe_qp } if probe_qp == qp
            ) && probe.video.preset == self.video.preset
                && probe.video.tuning == self.video.tuning
                && probe.video.full_chroma == self.video.full_chroma
        })
    }
}

/// The user's Videos folder, falling back to the working directory.
fn default_video_directory() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .map(|home| PathBuf::from(home).join("Videos").join("azul"))
        .unwrap_or_else(|| PathBuf::from("clips"))
}

/// Where the configuration lives.
pub fn default_config_path() -> PathBuf {
    std::env::var_os("APPDATA")
        .map(|dir| PathBuf::from(dir).join("azul").join("config.toml"))
        .unwrap_or_else(|| PathBuf::from("azul.toml"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_survive_a_round_trip() {
        let text = toml::to_string_pretty(&Config::default()).unwrap();
        let parsed: Config = toml::from_str(&text).unwrap();
        assert_eq!(parsed.video.fps, 60);
        assert_eq!(parsed.buffer.clip_secs, 30.0);
        assert_eq!(parsed.hotkeys.save_clip.key, "F9");
    }

    /// An automatic buffer must cover the clip plus whatever is captured after
    /// the press, or a clip would come out short.
    #[test]
    fn the_automatic_buffer_covers_the_clip() {
        let mut config = Config::default();
        config.buffer.clip_secs = 30.0;
        config.buffer.after_secs = 10.0;
        config.buffer.length_secs = 0.0;
        assert!(config.buffer.effective_length_secs() >= 40.0);

        // An explicit length that is too small is raised rather than obeyed.
        config.buffer.length_secs = 15.0;
        assert!(config.buffer.effective_length_secs() >= 40.0);

        // A generous explicit length is kept.
        config.buffer.length_secs = 300.0;
        assert_eq!(config.buffer.effective_length_secs(), 300.0);
    }

    /// The named levels must be distinguishable, and must move more than the
    /// quantiser: a low quantiser under a low-latency tuning still looks soft.
    #[test]
    fn quality_levels_round_trip_and_change_the_tuning() {
        for quality in Quality::ALL {
            let mut config = Config::default();
            config.apply_quality(quality);
            assert_eq!(
                config.quality(),
                Some(quality),
                "{quality:?} did not round trip"
            );
        }

        let mut crystal = Config::default();
        crystal.apply_quality(Quality::CrystalClear);
        let mut balanced = Config::default();
        balanced.apply_quality(Quality::Balanced);

        assert_ne!(crystal.video.tuning, balanced.video.tuning);
        assert_ne!(crystal.video.preset, balanced.video.preset);
        assert_eq!(crystal.video.tuning, Tuning::HighQuality);
    }

    #[test]
    fn old_output_sections_still_load() {
        let text = "[capture]
window_title = \"\"

[output]
clip_prefix = \"clip\"
recording_prefix = \"recording\"
";
        let parsed: Config = toml::from_str(text).unwrap();
        assert_eq!(parsed.output.upload_domain, "clips.getazul.cc");
        let saved = toml::to_string_pretty(&parsed).unwrap();
        assert!(!saved.contains("prefix") && !saved.contains("window_title"));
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
