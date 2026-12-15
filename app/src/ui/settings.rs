use std::cell::RefCell;
use std::rc::Rc;

use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use azul_core::config::{CaptureMode, CapturePriority, HotkeyBinding, ToastCorner};
use azul_audio::{microphones, AudioSource};
use azul_core::{voice, Config};
use azul_nvenc::{Codec, Preset, RateControl};

use super::{keybind, startup, vosk, with_state, AppWindow, SettingsCard, SettingsRow, SettingsState, State, ToastState};

const HEIGHTS: [u32; 5] = [0, 2160, 1440, 1080, 720];
const HEIGHT_LABELS: [&str; 5] = ["Source", "2160p", "1440p", "1080p", "720p"];
const FPS: [u32; 5] = [30, 60, 120, 144, 240];
const PRESETS: [Preset; 7] = [
    Preset::P1,
    Preset::P2,
    Preset::P3,
    Preset::P4,
    Preset::P5,
    Preset::P6,
    Preset::P7,
];
const AUDIO_KBPS: [u32; 5] = [96, 128, 160, 192, 256];
const CORNERS: [ToastCorner; 4] = [
    ToastCorner::TopLeft,
    ToastCorner::TopRight,
    ToastCorner::BottomLeft,
    ToastCorner::BottomRight,
];

fn row(kind: i32, label: &str, key: &str) -> SettingsRow {
    SettingsRow {
        kind,
        label: label.into(),
        key: key.into(),
        ..Default::default()
    }
}

fn pick<S: AsRef<str>>(
    label: &str,
    key: &str,
    options: &[S],
    index: Option<usize>,
    fallback: String,
) -> SettingsRow {
    let text = index.map_or(fallback, |i| options[i].as_ref().to_string());
    let options = options
        .iter()
        .map(|option| SharedString::from(option.as_ref()))
        .collect::<Vec<_>>();
    SettingsRow {
        text: text.into(),
        options: ModelRc::new(VecModel::from(options)),
        index: index.map_or(-1, |i| i as i32),
        ..row(0, label, key)
    }
}

fn input(label: &str, key: &str, text: String, unit: &str, wide: bool) -> SettingsRow {
    SettingsRow {
        text: text.into(),
        unit: unit.into(),
        ..row(if wide { 4 } else { 1 }, label, key)
    }
}

fn toggle(label: &str, key: &str, flag: bool) -> SettingsRow {
    SettingsRow {
        flag,
        ..row(2, label, key)
    }
}

fn hotkey(label: &str, key: &str, binding: &HotkeyBinding) -> SettingsRow {
    SettingsRow {
        text: keybind::describe(binding).into(),
        ..row(3, label, key)
    }
}

fn monitors() -> Vec<(String, String)> {
    azul_capture::targets::monitors()
        .into_iter()
        .map(|m| {
            let label = format!("{} ({}x{})", m.device_name, m.width, m.height);
            (m.device_name, label)
        })
        .collect()
}

fn mbps(bits: u32) -> String {
    (bits as f64 / 1_000_000.0).to_string()
}

fn rate_text(config: &Config) -> String {
    match config.video.rate_control {
        RateControl::ConstantQuality { qp } => qp.to_string(),
        RateControl::Vbr {
            average_bitrate, ..
        } => mbps(average_bitrate),
        RateControl::Cbr { bitrate } => mbps(bitrate),
    }
}

fn text_value(config: &Config, key: &str) -> String {
    match key {
        "video.rate" => rate_text(config),
        "buffer.clip" => config.buffer.clip_secs.to_string(),
        "buffer.after" => config.buffer.after_secs.to_string(),
        "buffer.memory" => config.buffer.memory_limit_mb.to_string(),
        "output.directory" => config.output.directory.display().to_string(),
        _ => String::new(),
    }
}

fn set_text(config: &mut Config, key: &str, text: &str) {
    let text = text.trim();
    let number = text.parse::<f64>().ok();
    match (key, number) {
        ("video.rate", Some(v)) => match &mut config.video.rate_control {
            RateControl::ConstantQuality { qp } => *qp = v.round().clamp(1.0, 51.0) as u32,
            RateControl::Vbr {
                average_bitrate,
                max_bitrate,
            } => {
                *average_bitrate = (v.max(1.0) * 1_000_000.0) as u32;
                *max_bitrate = average_bitrate.saturating_mul(2);
            }
            RateControl::Cbr { bitrate } => *bitrate = (v.max(1.0) * 1_000_000.0) as u32,
        },
        ("buffer.clip", Some(v)) => config.buffer.clip_secs = v.round().clamp(1.0, 180.0),
        ("buffer.after", Some(v)) => config.buffer.after_secs = v.round().clamp(0.0, 60.0),
        ("buffer.memory", Some(v)) => config.buffer.memory_limit_mb = v.max(64.0) as usize,
        ("output.directory", _) if !text.is_empty() => config.output.directory = text.into(),
        _ => {}
    }
}

fn set_choice(config: &mut Config, key: &str, i: usize) {
    match key {
        "capture.mode" => {
            config.capture.mode = [CaptureMode::Screen, CaptureMode::Game][i];
        }
        "capture.priority" => {
            config.capture.priority = [CapturePriority::Game, CapturePriority::Studio][i];
        }
        "capture.monitor" => {
            config.capture.monitor = if i == 0 {
                String::new()
            } else {
                monitors()[i - 1].0.clone()
            };
        }
        "output.toast" => config.output.toast_corner = CORNERS[i],
        "video.codec" => config.video.codec = [Codec::H264, Codec::Hevc][i],
        "video.height" => config.video.height = HEIGHTS[i],
        "video.fps" => config.video.fps = FPS[i],
        "video.preset" => config.video.preset = PRESETS[i],
        "video.rc" => {
            let current = rate_index(config);
            if current != i {
                config.video.rate_control = match i {
                    0 => RateControl::ConstantQuality { qp: 23 },
                    1 => RateControl::Vbr {
                        average_bitrate: 12_000_000,
                        max_bitrate: 24_000_000,
                    },
                    _ => RateControl::Cbr {
                        bitrate: 20_000_000,
                    },
                };
            }
        }
        _ => {
            if let Some(track) = key
                .strip_prefix("audio.device.")
                .and_then(|n| n.parse::<usize>().ok())
            {
                if let AudioSource::Microphone { device } = &mut config.audio.tracks[track].source {
                    *device = if i == 0 {
                        String::new()
                    } else {
                        microphones()[i - 1].0.clone()
                    };
                }
            }
            if let Some(track) = key
                .strip_prefix("audio.bitrate.")
                .and_then(|n| n.parse::<usize>().ok())
            {
                config.audio.tracks[track].bitrate = AUDIO_KBPS[i] * 1000;
            }
        }
    }
}

fn set_flag(config: &mut Config, key: &str, on: bool) {
    match key {
        "capture.cursor" => config.capture.capture_cursor = on,
        "capture.border" => config.capture.show_border = on,
        "video.aq" => config.video.adaptive_quantization = on,
        "video.chroma" => config.video.full_chroma = on,
        "audio.enabled" => config.audio.enabled = on,
        "audio.microphone" => config.audio.microphone = on,
        "audio.discord" => config.audio.discord = on,
        "general.startup" => config.general.launch_on_startup = on,
        "general.minimized" => config.general.start_minimized = on,
        "general.discord" => config.general.discord_rpc = on,
        "general.voice" => config.general.voice_clip = on,
        _ => {}
    }
}

fn binding_mut<'a>(config: &'a mut Config, key: &str) -> &'a mut HotkeyBinding {
    match key {
        "hotkey.save" => &mut config.hotkeys.save_clip,
        "hotkey.record" => &mut config.hotkeys.toggle_recording,
        _ => &mut config.hotkeys.open_window,
    }
}

fn rate_index(config: &Config) -> usize {
    match config.video.rate_control {
        RateControl::ConstantQuality { .. } => 0,
        RateControl::Vbr { .. } => 1,
        RateControl::Cbr { .. } => 2,
    }
}

fn audio_rows(config: &Config) -> Vec<SettingsRow> {
    let audio = &config.audio;
    let mut rows = vec![
        toggle("Audio", "audio.enabled", audio.enabled),
        toggle("Capture microphone", "audio.microphone", audio.microphone),
    ];
    if audio.microphone {
        for (i, track) in audio.tracks.iter().enumerate() {
            if let AudioSource::Microphone { device } = &track.source {
                let found = microphones();
                let mut options = vec!["Default".to_string()];
                options.extend(found.iter().map(|(_, name)| name.clone()));
                let index = if device.is_empty() {
                    Some(0)
                } else {
                    found.iter().position(|(id, _)| id == device).map(|i| i + 1)
                };
                rows.push(SettingsRow {
                    kind: 5,
                    ..pick(
                        "Microphone",
                        &format!("audio.device.{i}"),
                        &options,
                        index,
                        "Unplugged".to_string(),
                    )
                });
            }
        }
    }
    if config.capture.mode == CaptureMode::Game {
        rows.push(toggle("Capture Discord audio", "audio.discord", audio.discord));
    }
    for (i, track) in audio.tracks.iter().enumerate() {
        if audio.microphone || !matches!(track.source, AudioSource::Microphone { .. }) {
            rows.push(pick(
                &format!("{} quality", track.name),
                &format!("audio.bitrate.{i}"),
                &AUDIO_KBPS.map(|k| format!("{k} kbps")),
                AUDIO_KBPS.iter().position(|k| k * 1000 == track.bitrate),
                format!("{} kbps", track.bitrate / 1000),
            ));
        }
    }
    rows
}

fn cards(config: &Config, section: i32) -> Vec<Vec<SettingsRow>> {
    match section {
        0 => {
            let general = &config.general;
            let mut rows = vec![
                pick(
                    "Toast position",
                    "output.toast",
                    &["Top left", "Top right", "Bottom left", "Bottom right"],
                    CORNERS.iter().position(|&c| c == config.output.toast_corner),
                    String::new(),
                ),
                toggle("Launch on startup", "general.startup", general.launch_on_startup),
            ];
            if general.launch_on_startup {
                rows.push(toggle("Start minimized", "general.minimized", general.start_minimized));
            }
            rows.push(toggle("Discord RPC", "general.discord", general.discord_rpc));
            rows.push(toggle("Clip with Voice", "general.voice", general.voice_clip));
            if general.voice_clip && voice::installed() {
                rows.push(SettingsRow {
                    text: general.wake_word.clone().into(),
                    ..row(6, "Wake word", "general.wake")
                });
            }
            vec![rows]
        }
        1 => {
            let mut rows = vec![pick(
                "Mode",
                "capture.mode",
                &["Whole screen", "Game"],
                Some((config.capture.mode == CaptureMode::Game) as usize),
                String::new(),
            )];
            if config.capture.mode == CaptureMode::Game {
                rows.push(pick(
                    "Priority",
                    "capture.priority",
                    &["Game", "Studio"],
                    Some((config.capture.priority == CapturePriority::Studio) as usize),
                    String::new(),
                ));
            }
            if config.capture.mode == CaptureMode::Screen {
                let found = monitors();
                let mut options = vec!["Primary display".to_string()];
                options.extend(found.iter().map(|(_, label)| label.clone()));
                let index = if config.capture.monitor.is_empty() {
                    Some(0)
                } else {
                    found
                        .iter()
                        .position(|(name, _)| *name == config.capture.monitor)
                        .map(|i| i + 1)
                };
                rows.push(SettingsRow {
                    kind: 5,
                    ..pick(
                        "Display",
                        "capture.monitor",
                        &options,
                        index,
                        config.capture.monitor.clone(),
                    )
                });
            }
            rows.push(toggle(
                "Include cursor",
                "capture.cursor",
                config.capture.capture_cursor,
            ));
            rows.push(toggle(
                "Capture border",
                "capture.border",
                config.capture.show_border,
            ));
            vec![
                rows,
                audio_rows(config),
                vec![
                    input("Clip length", "buffer.clip", text_value(config, "buffer.clip"), "s", false),
                    input(
                        "After press",
                        "buffer.after",
                        text_value(config, "buffer.after"),
                        "s",
                        false,
                    ),
                    input(
                        "Memory ceiling",
                        "buffer.memory",
                        text_value(config, "buffer.memory"),
                        "MB",
                        false,
                    ),
                ],
                vec![input(
                    "Folder",
                    "output.directory",
                    text_value(config, "output.directory"),
                    "",
                    true,
                )],
            ]
        }
        2 => {
            let video = &config.video;
            let rate_unit = if rate_index(config) == 0 { "" } else { "Mbps" };
            vec![
                vec![
                    pick(
                        "Encoder",
                        "video.codec",
                        &["NVENC H.264", "NVENC H.265"],
                        Some((video.codec == Codec::Hevc) as usize),
                        String::new(),
                    ),
                    pick(
                        "Resolution",
                        "video.height",
                        &HEIGHT_LABELS,
                        HEIGHTS.iter().position(|h| *h == video.height),
                        format!("{}p", video.height),
                    ),
                    pick(
                        "Frame rate",
                        "video.fps",
                        &FPS.map(|f| format!("{f} fps")),
                        FPS.iter().position(|f| *f == video.fps),
                        format!("{} fps", video.fps),
                    ),
                ],
                vec![
                    pick(
                        "Preset",
                        "video.preset",
                        &PRESETS.map(|p| format!("{p:?}")),
                        PRESETS.iter().position(|p| *p == video.preset),
                        String::new(),
                    ),
                    pick(
                        "Rate control",
                        "video.rc",
                        &["Constant quality", "VBR", "CBR"],
                        Some(rate_index(config)),
                        String::new(),
                    ),
                    input(
                        if rate_unit.is_empty() { "QP" } else { "Bitrate" },
                        "video.rate",
                        rate_text(config),
                        rate_unit,
                        false,
                    ),
                    toggle(
                        "Adaptive quantization",
                        "video.aq",
                        video.adaptive_quantization,
                    ),
                    toggle("Full colour (4:4:4)", "video.chroma", video.full_chroma),
                ],
            ]
        }
        _ => vec![vec![
            hotkey("Save clip", "hotkey.save", &config.hotkeys.save_clip),
            hotkey("Record", "hotkey.record", &config.hotkeys.toggle_recording),
            hotkey("Open window", "hotkey.open", &config.hotkeys.open_window),
        ]],
    }
}

fn show(window: &AppWindow, config: &Config, section: i32) {
    let state = window.global::<SettingsState>();
    state.set_section(section);
    let cards = cards(config, section)
        .into_iter()
        .enumerate()
        .map(|(i, rows)| SettingsCard {
            title: if section == 1 { ["", "Audio", "Replay", "Output"][i] } else { "" }.into(),
            rows: ModelRc::new(VecModel::from(rows)),
        })
        .collect::<Vec<_>>();
    state.set_cards(ModelRc::new(VecModel::from(cards)));
}

fn restarts(key: &str) -> bool {
    key == "general.voice"
        || (!key.starts_with("hotkey.") && !key.starts_with("general.") && key != "output.toast")
}

pub(super) fn download(window: &AppWindow) {
    window.global::<SettingsState>().set_voice_progress("0%".into());
    let weak = window.as_weak();
    std::thread::spawn(move || {
        let result = vosk::download(vosk::URL, |percent| {
            let _ = weak.upgrade_in_event_loop(move |window| {
                window.global::<SettingsState>().set_voice_progress(format!("{percent}%").into());
            });
        });
        let _ = slint::invoke_from_event_loop(move || with_state(|state| downloaded(state, result)));
    });
}

fn downloaded(state: &mut State, result: anyhow::Result<()>) {
    let window = state.window.unwrap();
    let settings = window.global::<SettingsState>();
    settings.set_voice_progress(SharedString::new());
    match result {
        Ok(()) => state.pending = true,
        Err(e) => {
            state.config.general.voice_clip = false;
            persist(state);
            state.toast("Voice download failed", e.to_string());
        }
    }
    show(&window, &state.config, settings.get_section());
}

fn persist(state: &State) {
    if let Err(e) = state.config.save(&state.config_path) {
        state.toast("Settings not saved", format!("{e:#}"));
    }
}

pub fn bind(window: &AppWindow, state: Rc<RefCell<State>>) {
    let settings = window.global::<SettingsState>();
    let weak = window.as_weak();

    settings.on_select_section({
        let (state, weak) = (state.clone(), weak.clone());
        move |section| show(&weak.unwrap(), &state.borrow().config, section)
    });
    settings.on_choose({
        let (state, weak) = (state.clone(), weak.clone());
        move |key, index| {
            let mut state = state.borrow_mut();
            set_choice(&mut state.config, &key, index as usize);
            persist(&state);
            if restarts(&key) {
                state.pending = true;
            }
            let window = weak.unwrap();
            window
                .global::<ToastState>()
                .set_corner(state.config.output.toast_corner as i32);
            if key == "capture.mode" {
                let mode = if index == 0 { "Whole screen" } else { "Game" };
                state.toast("Switched capture", format!("Current: {mode}"));
            }
            let section = window.global::<SettingsState>().get_section();
            show(&window, &state.config, section);
        }
    });
    settings.on_toggle({
        let (state, weak) = (state.clone(), weak.clone());
        move |key, on| {
            let mut state = state.borrow_mut();
            set_flag(&mut state.config, &key, on);
            persist(&state);
            if key.starts_with("general.") {
                startup::apply(&state.config.general);
            }
            if key == "general.discord" {
                state.presence.set_enabled(on);
            }
            if restarts(&key) {
                state.pending = true;
            }
            let window = weak.unwrap();
            if key == "general.voice"
                && on
                && !voice::installed()
                && window.global::<SettingsState>().get_voice_progress().is_empty()
            {
                download(&window);
            }
            let section = window.global::<SettingsState>().get_section();
            show(&window, &state.config, section);
        }
    });
    settings.on_commit({
        let state = state.clone();
        move |key, text| {
            let mut state = state.borrow_mut();
            set_text(&mut state.config, &key, &text);
            persist(&state);
            if restarts(&key) {
                state.pending = true;
            }
            text_value(&state.config, &key).into()
        }
    });
    settings.on_browse({
        let state = state.clone();
        move |key| {
            let current = text_value(&state.borrow().config, &key);
            let picked = rfd::FileDialog::new()
                .set_directory(&current)
                .pick_folder();
            let mut state = state.borrow_mut();
            if let Some(path) = picked {
                set_text(&mut state.config, &key, &path.display().to_string());
                persist(&state);
                if restarts(&key) {
                    state.pending = true;
                }
            }
            text_value(&state.config, &key).into()
        }
    });
    settings.on_wake({
        let state = state.clone();
        move |text| {
            let word = text.trim().to_lowercase();
            if !voice::knows(&word) {
                return SharedString::new();
            }
            let mut state = state.borrow_mut();
            state.config.general.wake_word = word.clone();
            persist(&state);
            state.pending = true;
            word.into()
        }
    });
    settings.on_hotkey(move |key, text, ctrl, alt, shift, win| {
        let Some(name) = keybind::key_name(&text) else {
            return SharedString::new();
        };
        let mut state = state.borrow_mut();
        let binding = binding_mut(&mut state.config, &key);
        *binding = HotkeyBinding {
            ctrl,
            alt,
            shift,
            win,
            key: name,
        };
        let described = keybind::describe(binding);
        persist(&state);
        state.rebind_hotkeys();
        described.into()
    });
}
