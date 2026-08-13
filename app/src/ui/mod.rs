//! The window.
//!
//! The capture pipeline runs on its own thread and communicates over channels,
//! so nothing the interface does can stall recording. Even if the window is
//! busy laying out a long clip list, frames keep being captured.

mod clips;
mod settings;
mod theme;
mod trim;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::Result;
use eframe::egui;
use rewind_core::hotkey::Action;
use rewind_core::{Config, Event, HotkeyManager, Recorder, Stats};

use clips::ClipEntry;
use trim::TrimState;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Status,
    Clips,
    Settings,
}

pub struct RewindApp {
    config: Config,
    config_path: PathBuf,
    /// `None` when capture failed to start; the interface stays usable so the
    /// settings can be corrected without restarting.
    recorder: Option<Recorder>,
    hotkeys: Option<HotkeyManager>,

    tab: Tab,
    stats: Stats,
    capture_size: Option<(u32, u32, f64)>,
    recording: bool,

    clips: Vec<ClipEntry>,
    selected_clip: Option<usize>,
    last_scan: Instant,
    trim: TrimState,

    settings_draft: Config,
    settings_dirty: bool,
    show_advanced: bool,
    settings_cache: settings::SettingsCache,
    /// Set once the style has been installed, which cannot happen before the
    /// first frame gives us a context.
    themed: bool,

    status_message: Option<(String, bool)>,
    status_shown_at: Instant,
}

impl RewindApp {
    pub fn new(config: Config, config_path: PathBuf) -> Self {
        let (recorder, hotkeys, status) = start_capture(config.clone());

        Self {
            settings_draft: config.clone(),
            clips: clips::scan(&config.output.directory, &[]),
            config,
            config_path,
            recorder,
            hotkeys,
            tab: Tab::Status,
            stats: Stats::default(),
            capture_size: None,
            recording: false,
            selected_clip: None,
            last_scan: Instant::now(),
            trim: TrimState::default(),
            settings_dirty: false,
            show_advanced: false,
            settings_cache: settings::SettingsCache::default(),
            themed: false,
            status_message: status.map(|s| (s, true)),
            status_shown_at: Instant::now(),
        }
    }

    fn note(&mut self, message: impl Into<String>, is_error: bool) {
        self.status_message = Some((message.into(), is_error));
        self.status_shown_at = Instant::now();
    }

    /// Drains everything the pipeline and hotkey threads have sent.
    fn pump_events(&mut self) {
        let mut messages: Vec<(String, bool)> = Vec::new();
        let mut rescan = false;

        if let Some(hotkeys) = &self.hotkeys {
            while let Ok(action) = hotkeys.events.try_recv() {
                match action {
                    Action::SaveClip => {
                        if let Some(recorder) = &self.recorder {
                            recorder.save_clip();
                        }
                    }
                    Action::ToggleRecording => {
                        if let Some(recorder) = &self.recorder {
                            recorder.toggle_recording();
                        }
                    }
                }
            }
        }

        if let Some(recorder) = &self.recorder {
            while let Ok(event) = recorder.events.try_recv() {
                match event {
                    Event::Started { width, height, fps } => {
                        self.capture_size = Some((width, height, fps));
                    }
                    Event::Stats(stats) => self.stats = stats,
                    Event::ClipSaved(info) => {
                        messages.push((
                            format!(
                                "Saved {} ({:.1}s)",
                                info.path
                                    .file_name()
                                    .map(|n| n.to_string_lossy().into_owned())
                                    .unwrap_or_default(),
                                info.duration_secs
                            ),
                            false,
                        ));
                        rescan = true;
                    }
                    Event::RecordingStarted(_) => {
                        self.recording = true;
                        messages.push(("Recording started".into(), false));
                    }
                    Event::RecordingStopped(info) => {
                        self.recording = false;
                        messages.push((
                            format!("Recording saved ({:.1}s)", info.duration_secs),
                            false,
                        ));
                        rescan = true;
                    }
                    Event::Failed(message) => messages.push((message, true)),
                    Event::Stopped => {}
                }
            }
        }

        // The pipeline reports a recording's elapsed time, which is also how the
        // interface learns a recording ended without an event reaching it.
        self.recording = self.stats.recording_secs.is_some() || self.recording;
        if self.stats.recording_secs.is_none() {
            self.recording = false;
        }

        for (message, is_error) in messages {
            self.note(message, is_error);
        }
        if rescan {
            self.refresh_clips();
        }
    }

    fn refresh_clips(&mut self) {
        let previously = self
            .selected_clip
            .and_then(|i| self.clips.get(i))
            .map(|c| c.path.clone());

        // The previous listing is handed back so unchanged files keep the
        // details already parsed for them.
        let previous = std::mem::take(&mut self.clips);
        self.clips = clips::scan(&self.config.output.directory, &previous);
        self.last_scan = Instant::now();

        // Keep whatever was selected pointed at the same file, since the list is
        // sorted by time and a new clip shifts every index.
        self.selected_clip = previously.and_then(|path| {
            self.clips.iter().position(|c| c.path == path)
        });
    }
}

impl eframe::App for RewindApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if !self.themed {
            theme::apply(ctx);
            self.themed = true;
        }

        self.pump_events();

        // Only the Status tab shows anything that changes on its own, and its
        // numbers arrive about once a second. Everywhere else egui repaints on
        // input alone, so an idle window costs nothing at all.
        if self.tab == Tab::Status {
            ctx.request_repaint_after(Duration::from_millis(900));
        }

        // Rescanning is cheap now that unchanged files keep their details, but
        // there is still no reason to do it while looking at another tab.
        if self.tab == Tab::Clips && self.last_scan.elapsed() > Duration::from_secs(10) {
            self.refresh_clips();
        }

        egui::TopBottomPanel::top("tabs").show(ctx, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.heading("rewind");
                ui.add_space(16.0);
                ui.selectable_value(&mut self.tab, Tab::Status, "Status");
                ui.selectable_value(&mut self.tab, Tab::Clips, "Clips");
                ui.selectable_value(&mut self.tab, Tab::Settings, "Settings");

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if self.recording {
                        let elapsed = self.stats.recording_secs.unwrap_or(0.0);
                        ui.colored_label(
                            theme::BAD,
                            format!("● REC {}", clips::format_duration(elapsed)),
                        );
                    } else if self.recorder.is_some() {
                        ui.colored_label(theme::GOOD, "● capturing");
                    } else {
                        ui.colored_label(theme::BAD, "● stopped");
                    }
                });
            });
            ui.add_space(4.0);
        });

        egui::TopBottomPanel::bottom("status").show(ctx, |ui| {
            ui.add_space(2.0);
            // A message stays for a few seconds, long enough to read without
            // becoming permanent clutter.
            if let Some((message, is_error)) = self.status_message.clone() {
                if self.status_shown_at.elapsed() < Duration::from_secs(8) {
                    let colour = if is_error { theme::BAD } else { theme::GOOD };
                    ui.colored_label(colour, message);
                } else {
                    self.status_message = None;
                    ui.label("");
                }
            } else {
                ui.label("");
            }
            ui.add_space(2.0);
        });

        egui::CentralPanel::default().show(ctx, |ui| match self.tab {
            Tab::Status => self.status_tab(ui),
            Tab::Clips => self.clips_tab(ui),
            Tab::Settings => self.settings_tab(ui),
        });
    }
}

impl RewindApp {
    fn status_tab(&mut self, ui: &mut egui::Ui) {
        ui.add_space(8.0);

        if self.recorder.is_none() {
            ui.colored_label(
                theme::BAD,
                "Capture is not running. Check the Settings tab, then restart.",
            );
            return;
        }

        egui::Grid::new("capture")
            .num_columns(2)
            .spacing([24.0, 6.0])
            .show(ui, |ui| {
                ui.label("Capturing");
                match self.capture_size {
                    Some((w, h, fps)) => ui.label(format!("{w}×{h} at {fps:.0} fps")),
                    None => ui.label("starting…"),
                };
                ui.end_row();

                ui.label("Buffered");
                ui.label(format!(
                    "{:.0}s  ({:.0} MB video, {:.0} MB audio)",
                    self.stats.buffered_secs,
                    self.stats.buffered_bytes as f64 / 1_048_576.0,
                    self.stats.audio_buffered_bytes as f64 / 1_048_576.0,
                ));
                ui.end_row();

                ui.label("Bitrate");
                ui.label(format!("{:.1} Mb/s", self.stats.bitrate_mbps));
                ui.end_row();

                ui.label("Audio tracks");
                ui.label(self.stats.audio_tracks.to_string());
                ui.end_row();

                ui.label("Frames");
                ui.label(format!(
                    "{} encoded, {} repeated, {} dropped by the compositor",
                    self.stats.encoded_frames, self.stats.duplicated_frames, self.stats.dropped_frames
                ));
                ui.end_row();
            });

        // Repeated frames are the normal result of a static screen, and saying
        // so avoids them reading as a fault.
        theme::hint(
            ui,
            "Repeated frames are expected when nothing on screen changes; the encoder spends \
             almost nothing on them.",
        );

        ui.add_space(16.0);
        ui.horizontal(|ui| {
            let buffer_ready = self.stats.buffered_secs > 0.5;
            if ui
                .add_enabled(
                    buffer_ready,
                    egui::Button::new(format!("Save last {:.0}s", self.config.buffer.clip_secs)),
                )
                .clicked()
            {
                if let Some(recorder) = &self.recorder {
                    recorder.save_clip();
                }
            }

            let label = if self.recording {
                "Stop recording"
            } else {
                "Start recording"
            };
            if ui.button(label).clicked() {
                if let Some(recorder) = &self.recorder {
                    recorder.toggle_recording();
                }
            }
        });

        ui.add_space(12.0);
        ui.separator();
        ui.add_space(8.0);
        ui.label(format!(
            "Hotkeys: {} saves a clip, {} starts and stops recording.",
            describe(&self.config.hotkeys.save_clip),
            describe(&self.config.hotkeys.toggle_recording)
        ));
        ui.label(format!(
            "Clips go to {}",
            self.config.output.directory.display()
        ));
    }

    fn clips_tab(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if ui.button("Refresh").clicked() {
                self.refresh_clips();
            }
            if ui.button("Open folder").clicked() {
                clips::open_externally(&self.config.output.directory);
            }
            ui.label(format!("{} clip(s)", self.clips.len()));
        });
        ui.add_space(6.0);

        if self.clips.is_empty() {
            ui.label("No clips yet. Save one with the hotkey, or start a recording.");
            return;
        }

        egui::SidePanel::left("clip_list")
            .resizable(true)
            .default_width(320.0)
            .show_inside(ui, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    for index in 0..self.clips.len() {
                        let selected = self.selected_clip == Some(index);
                        let clip = &self.clips[index];
                        let label = format!(
                            "{}\n{} · {}",
                            clip.name,
                            clip.duration_text(),
                            clip.size_text()
                        );
                        if ui.selectable_label(selected, label).clicked() {
                            self.selected_clip = Some(index);
                            self.trim = TrimState::for_clip(&self.clips[index]);
                        }
                    }
                });
            });

        let Some(index) = self.selected_clip else {
            ui.centered_and_justified(|ui| {
                ui.label("Select a clip to trim it.");
            });
            return;
        };
        let clip = self.clips[index].clone();

        let outcome = trim::show(ui, &clip, &mut self.trim);
        match outcome {
            trim::Outcome::None => {}
            trim::Outcome::Exported(message) => {
                self.note(message, false);
                self.refresh_clips();
            }
            trim::Outcome::Failed(message) => self.note(message, true),
            trim::Outcome::Play => clips::open_externally(&clip.path),
            trim::Outcome::Reveal => clips::reveal_in_explorer(&clip.path),
        }
    }

    fn settings_tab(&mut self, ui: &mut egui::Ui) {
        let changed = settings::show(
            ui,
            &mut self.settings_draft,
            &mut self.show_advanced,
            &mut self.settings_cache,
        );
        self.settings_dirty |= changed;

        ui.add_space(12.0);
        ui.separator();
        ui.add_space(8.0);

        ui.horizontal(|ui| {
            if ui
                .add_enabled(self.settings_dirty, egui::Button::new("Save settings"))
                .clicked()
            {
                match self.settings_draft.save(&self.config_path) {
                    Ok(()) => {
                        self.config = self.settings_draft.clone();
                        self.settings_dirty = false;
                        self.note(
                            "Settings saved. Restart rewind for capture and encoder changes to take effect.",
                            false,
                        );
                        self.refresh_clips();
                    }
                    Err(e) => self.note(format!("Could not save settings: {e:#}"), true),
                }
            }

            if ui
                .add_enabled(self.settings_dirty, egui::Button::new("Discard changes"))
                .clicked()
            {
                self.settings_draft = self.config.clone();
                self.settings_dirty = false;
            }
        });

        ui.add_space(6.0);
        ui.small(format!("Stored at {}", self.config_path.display()));
    }
}

/// Starts the capture pipeline and hotkeys, returning a message if either
/// failed.
///
/// A failure is reported rather than fatal: the settings that caused it are
/// exactly what the user needs the window open to fix.
fn start_capture(config: Config) -> (Option<Recorder>, Option<HotkeyManager>, Option<String>) {
    let mut bindings = Vec::new();
    match config.hotkeys.save_clip.to_binding() {
        Ok(binding) => bindings.push((binding, Action::SaveClip)),
        Err(e) => log::warn!("save-clip hotkey is unusable: {e:#}"),
    }
    match config.hotkeys.toggle_recording.to_binding() {
        Ok(binding) => bindings.push((binding, Action::ToggleRecording)),
        Err(e) => log::warn!("recording hotkey is unusable: {e:#}"),
    }

    let hotkeys = if bindings.is_empty() {
        None
    } else {
        HotkeyManager::new(bindings)
            .map_err(|e| log::warn!("hotkeys unavailable: {e:#}"))
            .ok()
    };

    match Recorder::start(config) {
        Ok(recorder) => (Some(recorder), hotkeys, None),
        Err(e) => (None, hotkeys, Some(format!("Capture failed: {e:#}"))),
    }
}

fn describe(binding: &rewind_core::config::HotkeyBinding) -> String {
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

/// Opens the window.
pub fn run(config: Config, config_path: PathBuf) -> Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([980.0, 640.0])
            .with_min_inner_size([720.0, 480.0])
            .with_title("rewind"),
        ..Default::default()
    };

    eframe::run_native(
        "rewind",
        options,
        Box::new(move |_cc| Ok(Box::new(RewindApp::new(config, config_path)))),
    )
    .map_err(|e| anyhow::anyhow!("could not open the window: {e}"))
}

impl Drop for RewindApp {
    fn drop(&mut self) {
        // Stopping the recorder finishes any recording still running, so a
        // window closed mid-recording still leaves a playable file.
        if let Some(mut recorder) = self.recorder.take() {
            recorder.stop();
        }
    }
}
