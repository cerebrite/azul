//! azul: a replay buffer and nothing else.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod ui;

use std::path::PathBuf;

use anyhow::{Context, Result};
use crossbeam_channel::select;
use azul_core::config::default_config_path;
use azul_core::hotkey::Action;
use azul_core::{Config, Event, HotkeyManager, Recorder};
use windows::core::w;
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
use windows::Win32::System::Threading::{CreateMutexW, OpenEventW, SetEvent, EVENT_MODIFY_STATE};
use windows::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, ASFW_ANY};

fn main() -> Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .format_timestamp_secs()
        .init();

    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        print_help();
        return Ok(());
    }

    if args.iter().any(|a| a == "--list") {
        list_targets();
        return Ok(());
    }

    if let Some(at) = args.iter().position(|a| a == "--trim") {
        let rest = &args[at + 1..];
        if rest.len() < 4 {
            eprintln!(
                "usage: azul --trim <input.mp4> <output.mp4> <start-seconds> <end-seconds>"
            );
            std::process::exit(2);
        }
        return trim_clip(&rest[0], &rest[1], rest[2].parse()?, rest[3].parse()?);
    }

    if args.iter().any(|a| a == "--recover") {
        let config_path = config_path_from(&args);
        let config = Config::load_or_create(&config_path)?;
        return recover(&config.output.directory);
    }

    // The handle is never closed; Windows releases it when the process ends.
    unsafe {
        CreateMutexW(None, false, w!("Local\\azul"))?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = AllowSetForegroundWindow(ASFW_ANY);
            if let Ok(event) = OpenEventW(EVENT_MODIFY_STATE, false, w!("Local\\azul-show")) {
                let _ = SetEvent(event);
            }
            return Ok(());
        }
    }

    let config_path = config_path_from(&args);
    let minimized = args.iter().any(|a| a == "--minimized");

    let loaded = Config::load_or_create(&config_path)
        .with_context(|| format!("could not load {}", config_path.display()));

    // The window is the default; --headless keeps the original console mode for
    // running it minimised, from a script, or on a machine with no desktop
    // session to spare.
    if !args.iter().any(|a| a == "--headless") {
        return match loaded {
            Ok(config) => ui::run(config, config_path, None, minimized),
            Err(e) => ui::run(Config::default(), config_path, Some(format!("{e:#}")), minimized),
        };
    }
    let config = loaded?;

    let hotkeys = HotkeyManager::new(vec![
        (config.hotkeys.save_clip.to_binding()?, Action::SaveClip),
        (
            config.hotkeys.toggle_recording.to_binding()?,
            Action::ToggleRecording,
        ),
    ])?;

    let clip_secs = config.buffer.clip_secs;
    let buffer_secs = config.buffer.length_secs;
    let output = config.output.directory.clone();
    let save_key = describe(&config.hotkeys.save_clip);
    let record_key = describe(&config.hotkeys.toggle_recording);
    let audio_names: Vec<String> = if config.audio.enabled {
        config.audio.tracks.iter().map(|t| t.name.clone()).collect()
    } else {
        Vec::new()
    };

    let recorder = Recorder::start(config)?;

    println!("config:  {}", config_path.display());
    println!("clips:   {}", output.display());
    println!("buffer:  {buffer_secs:.0}s held, {clip_secs:.0}s saved");
    if audio_names.is_empty() {
        println!("audio:   off");
    } else {
        println!("audio:   {} (one track each)", audio_names.join(", "));
    }
    println!("hotkeys: {save_key} saves a clip, {record_key} starts/stops recording");
    println!("Ctrl+C to quit.\n");

    loop {
        select! {
            recv(hotkeys.events) -> action => match action {
                Ok(Action::SaveClip) => recorder.save_clip(),
                Ok(Action::ToggleRecording) => recorder.toggle_recording(),
                // There is no window to open in headless mode.
                Ok(Action::OpenWindow) => {}
                Err(_) => break,
            },
            recv(recorder.events) -> event => match event {
                Ok(Event::Started { width, height, fps, .. }) => {
                    println!("capturing {width}x{height} @ {fps:.0} fps");
                }
                Ok(Event::ClipSaved(info)) => {
                    println!(
                        "saved {}, {:.1}s, {:.1} MB",
                        info.path.display(),
                        info.duration_secs,
                        info.bytes as f64 / 1_048_576.0
                    );
                }
                Ok(Event::ClipPending { seconds_remaining }) => {
                    println!("clip saves in {seconds_remaining:.0}s...");
                }
                Ok(Event::RecordingStarted(path)) => {
                    println!("recording to {}", path.display());
                }
                Ok(Event::RecordingStopped(info)) => {
                    println!(
                        "recording saved {}, {:.1}s, {:.1} MB",
                        info.path.display(),
                        info.duration_secs,
                        info.bytes as f64 / 1_048_576.0
                    );
                }
                Ok(Event::Stats(stats)) => {
                    log::debug!(
                        "buffered {:.0}s / {:.0} MB video + {:.0} MB across {} audio track(s), {:.1} Mb/s, {} duplicated, {} dropped",
                        stats.buffered_secs,
                        stats.buffered_bytes as f64 / 1_048_576.0,
                        stats.audio_buffered_bytes as f64 / 1_048_576.0,
                        stats.audio_tracks,
                        stats.bitrate_mbps,
                        stats.duplicated_frames,
                        stats.dropped_frames
                    );
                }
                Ok(Event::Failed(message)) => eprintln!("error: {message}"),
                Ok(Event::WaitingForGame) => println!("waiting for a game"),
                Ok(Event::Stopped) | Err(_) => break,
            },
        }
    }

    Ok(())
}

fn describe(binding: &azul_core::config::HotkeyBinding) -> String {
    let mut parts = Vec::new();
    if binding.ctrl {
        parts.push("Ctrl");
    }
    if binding.alt {
        parts.push("Alt");
    }
    if binding.shift {
        parts.push("Shift");
    }
    if binding.win {
        parts.push("Win");
    }
    parts.push(&binding.key);
    parts.join("+")
}

fn trim_clip(input: &str, output: &str, start: f64, end: f64) -> Result<()> {
    let input = PathBuf::from(input);
    let output = PathBuf::from(output);

    // Report where the cut actually lands before doing the work, since video
    // can only start at a keyframe.
    let points = azul_core::trim::preview(&input, start, end)?;
    if points.lead_in_secs() > 0.001 {
        println!(
            "in-point snapped back to {:.2}s ({:.2}s earlier than asked; keyframes are the only place a cut can start)",
            points.actual_start_secs,
            points.lead_in_secs()
        );
    }

    let info = azul_core::trim::trim(&input, &output, start, end)?;
    println!(
        "wrote {}, {:.2}s, {} frames, {:.1} MB",
        info.path.display(),
        info.duration_secs,
        info.frames,
        info.bytes as f64 / 1_048_576.0
    );
    Ok(())
}

fn config_path_from(args: &[String]) -> PathBuf {
    args.iter()
        .position(|a| a == "--config")
        .and_then(|i| args.get(i + 1))
        .map(PathBuf::from)
        .unwrap_or_else(default_config_path)
}

/// Muxes any staging files left behind by a recording that never stopped
/// cleanly. The staging format is an append-only log, so whatever reached the
/// disk before the crash is still a valid recording.
fn recover(directory: &std::path::Path) -> Result<()> {
    let Ok(entries) = std::fs::read_dir(directory) else {
        println!("nothing to recover in {}", directory.display());
        return Ok(());
    };

    let staged: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "azulpart"))
        .collect();

    if staged.is_empty() {
        println!("no interrupted recordings in {}", directory.display());
        return Ok(());
    }

    for path in staged {
        let output = path.with_extension("mp4");
        print!("recovering {} ... ", path.display());
        match azul_core::remux(&path, &output) {
            Ok(info) => {
                println!(
                    "{:.1}s, {:.1} MB -> {}",
                    info.duration_secs,
                    info.bytes as f64 / 1_048_576.0,
                    output.display()
                );
                // The staging file is only removed once the MP4 exists.
                let _ = std::fs::remove_file(&path);
            }
            Err(e) => println!("failed: {e:#}"),
        }
    }

    Ok(())
}

fn list_targets() {
    println!("displays:");
    for monitor in azul_capture::targets::monitors() {
        println!(
            "  {:<16} {}x{}{}",
            monitor.device_name,
            monitor.width,
            monitor.height,
            if monitor.is_primary {
                "  (primary)"
            } else {
                ""
            }
        );
    }

    println!("\nwindows:");
    for window in azul_capture::targets::windows() {
        println!("  {}", window.title);
    }
}

fn print_help() {
    println!(
        "azul, a replay buffer and nothing else

usage:
  azul [--config <path>]   open the window
  azul --minimized         start in the tray with no window
  azul --headless          run the replay buffer with no window
  azul --list              list capturable displays and windows
  azul --recover           mux any recording interrupted by a crash
  azul --trim <in> <out> <start> <end>
                             cut a clip without re-encoding it
  azul --help              show this

The configuration file is written with defaults on first run and documents
every setting through its field names."
    );
}
