//! The window.
//!
//! The capture pipeline runs on its own thread and communicates over channels,
//! so nothing the interface does can stall recording. Even if the window is
//! busy laying out a long clip list, frames keep being captured.

mod clips;
mod editor;
mod keybind;
mod panel;
mod player;
mod settings;
mod theme;
mod thumbs;
mod toast;
mod tray;
mod window;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::Result;
use eframe::egui;
use unravel_core::hotkey::Action;
use unravel_core::{Config, Event, HotkeyManager, Recorder, Stats};

use clips::ClipEntry;
use editor::EditorState;
use tray::{Tray, TrayCommand};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum View {
    /// The list of everything you can do, which is what opens.
    Home,
    Gallery,
    Editor,
    Settings,
    Statistics,
}

impl View {
    fn title(self) -> &'static str {
        match self {
            View::Home => "unravel",
            View::Gallery => "Gallery",
            View::Editor => "Edit clip",
            View::Settings => "Settings",
            View::Statistics => "Statistics",
        }
    }

    /// The editor needs a real window: a strip down the side of the screen is
    /// the wrong shape for a video and a timeline. Everything else is the
    /// overlay.
    fn is_overlay(self) -> bool {
        self != View::Editor
    }
}

pub struct UnravelApp {
    config: Config,
    config_path: PathBuf,
    /// `None` when capture failed to start; the interface stays usable so the
    /// settings can be corrected without restarting.
    recorder: Option<Recorder>,
    hotkeys: Option<HotkeyManager>,

    view: View,
    stats: Stats,
    capture_size: Option<(u32, u32, f64)>,
    recording: bool,
    waiting_for_game: bool,

    clips: Vec<ClipEntry>,
    selected_clip: Option<usize>,
    last_scan: Instant,
    editor: EditorState,
    /// How far the overlay has slid in, 0 to 1.
    slide: f32,
    /// Whether the overlay is meant to be out. The slide chases this rather
    /// than chasing the window's own position.
    overlay_shown: bool,
    /// Set while the window is configured as an overlay, so the style is only
    /// changed when it actually needs to change.
    is_overlay: bool,
    /// Set once the window has been put out of the way, so that parking it
    /// happens on the way in rather than on every frame it spends parked.
    parked: bool,
    /// The last horizontal position handed to the windowing layer, so it is
    /// only told when the answer changes.
    last_x: Option<f32>,
    /// Tracked because a window with no frame of its own has nothing else to
    /// remember whether it is maximised.
    maximised: bool,
    /// Set by `UNRAVEL_FRAME_LOG`, read once rather than per frame.
    frame_log_enabled: bool,
    frames_drawn: u32,
    frame_log: Instant,

    settings_draft: Config,
    settings_dirty: bool,
    show_advanced: bool,
    settings_cache: settings::SettingsCache,
    key_capture: keybind::Capture,
    thumbnails: thumbs::Thumbnails,
    toasts: toast::Toasts,
    tray: Option<Tray>,
    /// Set when Quit is chosen, so the close is not turned back into a hide.
    quitting: bool,
    /// Seconds a save is still waiting to capture, for the pending indicator.
    pending_clip_secs: Option<f64>,
    pending_since: Instant,
    /// Set by the global hotkey, acted on once a context is available.
    open_requested: bool,
    /// Set by the overlay hotkey, which opens or closes depending on the
    /// current state.
    toggle_requested: bool,
    /// This process's own window, looked up once it exists.
    hwnd: Option<windows::Win32::Foundation::HWND>,
    /// Set once the style has been installed, which cannot happen before the
    /// first frame gives us a context.
    themed: bool,

    status_message: Option<(String, bool)>,
    status_shown_at: Instant,
}

impl UnravelApp {
    pub fn new(ctx: egui::Context, config: Config, config_path: PathBuf) -> Self {
        let (recorder, hotkeys, status) = start_capture(config.clone());

        // Hotkeys and pipeline events are only read when a frame is drawn, so
        // the loop is nudged whenever one arrives. That alone is not enough
        // when the window is away, see `window` for why it is parked rather
        // than hidden, but it keeps the response immediate rather than waiting
        // for the next timed repaint.
        if let Some(hotkeys) = &hotkeys {
            wake_on(ctx.clone(), hotkeys.events.clone(), "unravel-hotkey-wake");
        }
        if let Some(recorder) = &recorder {
            wake_on(ctx.clone(), recorder.events.clone(), "unravel-event-wake");
        }

        Self {
            settings_draft: config.clone(),
            clips: clips::scan(&config.output.directory, &[]),
            config,
            config_path,
            recorder,
            hotkeys,
            view: View::Home,
            stats: Stats::default(),
            capture_size: None,
            recording: false,
            waiting_for_game: false,
            selected_clip: None,
            last_scan: Instant::now(),
            editor: EditorState::default(),
            slide: 0.0,
            // The overlay is out when the application starts, so there is
            // something to see on a first run.
            overlay_shown: true,
            is_overlay: false,
            parked: false,
            last_x: None,
            maximised: false,
            frame_log_enabled: std::env::var_os("UNRAVEL_FRAME_LOG").is_some(),
            frames_drawn: 0,
            frame_log: Instant::now(),
            settings_dirty: false,
            show_advanced: false,
            settings_cache: settings::SettingsCache::default(),
            key_capture: keybind::Capture::default(),
            thumbnails: thumbs::Thumbnails::default(),
            toasts: toast::Toasts::default(),
            tray: Tray::new(ctx)
                .map_err(|e| log::warn!("tray icon unavailable: {e:#}"))
                .ok(),
            quitting: false,
            pending_clip_secs: None,
            pending_since: Instant::now(),
            open_requested: false,
            toggle_requested: false,
            hwnd: None,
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
                    // The key that opens the overlay closes it again, which is
                    // what every overlay does and what a hand already on the
                    // key expects.
                    Action::OpenWindow => self.toggle_requested = true,
                }
            }
        }

        if let Some(recorder) = &self.recorder {
            while let Ok(event) = recorder.events.try_recv() {
                match event {
                    Event::Started { width, height, fps } => {
                        self.capture_size = Some((width, height, fps));
                        self.waiting_for_game = false;
                    }
                    Event::WaitingForGame => {
                        self.waiting_for_game = true;
                    }
                    Event::Stats(stats) => self.stats = stats,
                    Event::ClipSaved(info) => {
                        let name = info
                            .path
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        // The on-screen notice is the only feedback there is
                        // when the window is hidden, which is the usual case.
                        self.toasts.show(
                            toast::Kind::Saved,
                            format!("Clipped the last {:.0} seconds", info.duration_secs),
                            format!("{name} - {:.0} MB", info.bytes as f64 / 1_048_576.0),
                        );
                        messages
                            .push((format!("Saved {name} ({:.1}s)", info.duration_secs), false));
                        rescan = true;
                    }
                    Event::RecordingStarted(_) => {
                        self.recording = true;
                        self.toasts.show(
                            toast::Kind::Recording,
                            "Recording started",
                            format!(
                                "{} to stop",
                                keybind::describe(&self.config.hotkeys.toggle_recording)
                            ),
                        );
                        messages.push(("Recording started".into(), false));
                    }
                    Event::RecordingStopped(info) => {
                        self.recording = false;
                        self.toasts.show(
                            toast::Kind::Saved,
                            format!("Recording saved - {:.0}s", info.duration_secs),
                            format!("{:.0} MB", info.bytes as f64 / 1_048_576.0),
                        );
                        messages.push((
                            format!("Recording saved ({:.1}s)", info.duration_secs),
                            false,
                        ));
                        rescan = true;
                    }
                    Event::ClipPending { seconds_remaining } => {
                        self.pending_clip_secs = Some(seconds_remaining);
                        self.pending_since = Instant::now();
                        self.toasts.show(
                            toast::Kind::Pending,
                            "Clipping...",
                            format!("Capturing {seconds_remaining:.0}s more, then saving"),
                        );
                        messages
                            .push((format!("Clip will save in {seconds_remaining:.0}s"), false));
                    }
                    Event::Failed(message) => {
                        self.toasts.show(
                            toast::Kind::Problem,
                            "Something went wrong",
                            message.clone(),
                        );
                        messages.push((message, true));
                    }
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
            self.pending_clip_secs = None;
            self.refresh_clips();
        }
    }

    /// Handles the notification area, and reports whether to quit.
    fn pump_tray(&mut self, _ctx: &egui::Context) -> bool {
        let Some(tray) = &self.tray else {
            return false;
        };

        for command in tray.poll() {
            match command {
                TrayCommand::Show => self.open_requested = true,
                TrayCommand::SaveClip => {
                    if let Some(recorder) = &self.recorder {
                        recorder.save_clip();
                    }
                }
                TrayCommand::ToggleRecording => {
                    if let Some(recorder) = &self.recorder {
                        recorder.toggle_recording();
                    }
                }
                TrayCommand::Quit => return true,
            }
        }

        false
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
        self.selected_clip =
            previously.and_then(|path| self.clips.iter().position(|c| c.path == path));

        // Drop thumbnails for clips that are gone, so a long session of saving
        // and deleting does not accumulate textures.
        let paths: Vec<PathBuf> = self.clips.iter().map(|c| c.path.clone()).collect();
        self.thumbnails.retain_existing(&paths);
    }
}

impl eframe::App for UnravelApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Off unless asked for. An interface that redraws when nothing has
        // changed is the most expensive thing this application can do, and it
        // is invisible without a count.
        if self.frame_log_enabled {
            self.frames_drawn += 1;
            if self.frame_log.elapsed() >= Duration::from_secs(1) {
                let causes: Vec<String> = ctx
                    .repaint_causes()
                    .iter()
                    .map(|c| format!("{}:{}", c.file, c.line))
                    .collect();
                log::info!(
                    "interface drew {} frames in the last second, repaint asked for by {:?}",
                    self.frames_drawn,
                    causes
                );
                self.frames_drawn = 0;
                self.frame_log = Instant::now();
            }
        }

        if !self.themed {
            theme::apply(ctx);
            self.themed = true;
        }

        // The handle is found once the window exists, and kept for the life of
        // the application.
        if self.hwnd.is_none() {
            self.hwnd = window::find_main_window();
            match self.hwnd {
                Some(hwnd) => log::info!("window handle {:?}", hwnd.0),
                None => log::warn!("could not find this process's window"),
            }
        }

        self.pump_events();

        if self.pump_tray(ctx) {
            self.quit();
        }

        if std::mem::take(&mut self.open_requested) {
            self.show_window(ctx);
        }

        if std::mem::take(&mut self.toggle_requested) {
            // Out and settled means the key should put it away; anything else
            // means bring it out. Comparing against the settled position rather
            // than a flag stops a rapid double press leaving it half slid.
            if self.overlay_shown && self.slide > 0.5 {
                self.dismiss();
            } else {
                self.show_window(ctx);
            }
        }

        // Closing parks the window rather than quitting: a replay buffer is
        // only useful while it is running, and the tray menu is where quitting
        // lives.
        if ctx.input(|i| i.viewport().close_requested()) && !self.quitting && self.tray.is_some() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.dismiss();
        }

        // Pressing Escape puts the overlay away, which is what every overlay
        // does and what a hand already on the keyboard expects.
        if self.view.is_overlay()
            && self.slide > 0.0
            && ctx.input(|i| i.key_pressed(egui::Key::Escape))
            && self.key_capture.active.is_none()
        {
            self.dismiss();
        }

        self.layout_window(ctx);

        // A pending save has a countdown to run down, and the hotkey capture
        // needs frames to read the keypress on.
        if self.pending_clip_secs.is_some() || self.key_capture.active.is_some() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }

        // The home list shows live figures, and a pending save counts down.
        // Elsewhere egui repaints on input alone, so an idle window is free.
        // Not while parked: those figures are behind a window nobody can see,
        // and this application spends most of its life in that state, with a
        // game in front of it wanting every cycle.
        if !self.parked && (self.view == View::Home || self.view == View::Statistics) {
            ctx.request_repaint_after(Duration::from_millis(900));
        }

        if self.view != View::Settings && self.last_scan.elapsed() > Duration::from_secs(10) {
            self.refresh_clips();
        }

        self.thumbnails.begin_frame();
        self.toasts.update(ctx);

        // Set inside the header and acted on after it, since the window cannot
        // be moved about while the panel that asked for it is still drawing.
        let mut put_away = false;

        let home = self.view == View::Home;
        let header = egui::TopBottomPanel::top("header")
            .exact_height(if home { 64.0 } else { 52.0 })
            .frame(egui::Frame::NONE.fill(if home { theme::SURFACE } else { theme::HEADER }))
            .show(ctx, |ui| {
                if home {
                    self.home_header(ui, &mut put_away);
                    return;
                }
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    ui.add_space(16.0);

                    // Anything but home gets a way back, in place of tabs.
                    if self.view != View::Home && ui.button("Back").clicked() {
                        self.view = View::Home;
                    }

                    ui.label(
                        egui::RichText::new(self.view.title())
                            .size(17.0)
                            .strong()
                            .color(theme::TEXT_PRIMARY),
                    );

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.add_space(14.0);
                        // The window has no frame of its own, so it carries its
                        // own close and minimise where they are expected.
                        if !self.view.is_overlay() {
                            if let Some(WindowAction::PutAway) = window_buttons(ui) {
                                put_away = true;
                            }
                            ui.add_space(10.0);
                        }
                        self.status_label(ui);
                    });
                });
            });

        // With no title bar of its own, the header has to do that job: drag it
        // to move the window, double-click it to maximise, exactly as the bar
        // it replaces would. The overlay is excluded, since it is pinned to the
        // edge of the screen and moving it would only fight the slide.
        if put_away {
            self.view = View::Home;
            self.dismiss();
        }
        if !self.view.is_overlay() {
            let bar = header.response.interact(egui::Sense::click_and_drag());
            if bar.is_pointer_button_down_on() {
                ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
            }
            if bar.double_clicked() {
                self.maximised = !self.maximised;
                ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(self.maximised));
            }
        }

        egui::TopBottomPanel::bottom("status")
            .exact_height(30.0)
            .show(ctx, |ui| {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.add_space(12.0);
                    // A message stays a few seconds, long enough to read without
                    // becoming permanent clutter.
                    if let Some((message, is_error)) = self.status_message.clone() {
                        if self.status_shown_at.elapsed() < Duration::from_secs(8) {
                            let colour = if is_error {
                                theme::BAD
                            } else {
                                theme::TEXT_SECONDARY
                            };
                            ui.colored_label(colour, message);
                        } else {
                            self.status_message = None;
                        }
                    }
                });
            });

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.add_space(6.0);
            match self.view {
                View::Home => {
                    if self.recorder.is_none() {
                        ui.add_space(10.0);
                        ui.colored_label(
                            theme::BAD,
                            "Capture is not running. Check Settings, then restart unravel.",
                        );
                    }
                    self.home_view(ui);
                }
                View::Gallery => self.gallery_view(ui),
                View::Editor => self.editor_view(ui),
                View::Settings => self.settings_view(ui),
                View::Statistics => self.statistics_view(ui),
            }
        });
    }
}

impl UnravelApp {
    fn home_view(&mut self, ui: &mut egui::Ui) {
        ui.add_space(72.0);
        egui::Frame::NONE
            .inner_margin(egui::Margin::symmetric(40, 0))
            .show(ui, |ui| self.thumbnail_strip(ui));
    }

    fn home_header(&mut self, ui: &mut egui::Ui, put_away: &mut bool) {
        let bar = ui.max_rect();
        let tracks: Vec<(usize, bool)> = self
            .stats
            .muted_tracks
            .iter()
            .copied()
            .enumerate()
            .collect();
        let width = (8 + tracks.len()) as f32 * 44.0 + 2.0 * 12.0 + 16.0;
        let piece = egui::Rect::from_min_size(
            egui::pos2(bar.center().x - width / 2.0, bar.min.y),
            egui::vec2(width, bar.height()),
        );
        let line = egui::Stroke::new(1.0, theme::DIVIDER);
        let painter = ui.painter();
        painter.rect_filled(piece, egui::CornerRadius::ZERO, theme::HEADER);
        painter.line_segment([piece.left_top(), piece.left_bottom()], line);
        painter.line_segment([piece.left_bottom(), piece.right_bottom()], line);
        painter.line_segment([piece.right_bottom(), piece.right_top()], line);

        ui.scope_builder(
            egui::UiBuilder::new()
                .max_rect(piece.shrink2(egui::vec2(8.0, 0.0)))
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
            |ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                let dim = theme::TEXT_SECONDARY;

                let record_colour = if self.recording { theme::BAD } else { dim };
                let record_tip = format!(
                    "Record ({})",
                    keybind::describe(&self.config.hotkeys.toggle_recording)
                );
                if panel::tab_icon(ui, panel::Icon::Record, &record_tip, record_colour).clicked() {
                    if let Some(recorder) = &self.recorder {
                        recorder.toggle_recording();
                    }
                }

                let replay_colour = if self.stats.buffer_paused {
                    dim
                } else {
                    theme::GOOD
                };
                let replay_tip = if self.stats.buffer_paused {
                    "Instant replay is off"
                } else {
                    "Instant replay is on"
                };
                if panel::tab_icon(ui, panel::Icon::Replay, replay_tip, replay_colour).clicked() {
                    if let Some(recorder) = &self.recorder {
                        recorder.set_buffer_paused(!self.stats.buffer_paused);
                    }
                }

                let ready = self.stats.buffered_secs > 0.5 && !self.stats.buffer_paused;
                let save_tip = match self.pending_clip_secs {
                    Some(total) => {
                        let left = (total - self.pending_since.elapsed().as_secs_f64()).max(0.0);
                        format!("Capturing {left:.0}s more")
                    }
                    None if ready => format!(
                        "Save a clip ({}), {:.0}s buffered",
                        keybind::describe(&self.config.hotkeys.save_clip),
                        self.stats.buffered_secs
                    ),
                    None => "Nothing buffered yet".to_string(),
                };
                let save_colour = if ready { theme::TEXT_PRIMARY } else { dim };
                if panel::tab_symbol(ui, panel::Symbol::Export, &save_tip, save_colour).clicked()
                    && ready
                {
                    if let Some(recorder) = &self.recorder {
                        recorder.save_clip();
                    }
                }

                panel::tab_divider(ui);

                for (index, muted) in tracks {
                    let name = self
                        .stats
                        .track_names
                        .get(index)
                        .cloned()
                        .unwrap_or_else(|| format!("Track {}", index + 1));
                    let icon = if name == "Microphone" {
                        panel::Icon::Microphone
                    } else {
                        panel::Icon::Speaker
                    };
                    let tip = format!("{name}: {}", if muted { "muted" } else { "on" });
                    let colour = if muted { dim } else { theme::TEXT_PRIMARY };
                    if panel::tab_icon(ui, icon, &tip, colour).clicked() {
                        if let Some(recorder) = &self.recorder {
                            recorder.set_track_muted(index, !muted);
                        }
                    }
                }

                panel::tab_divider(ui);

                if panel::tab_icon(ui, panel::Icon::Gallery, "Recordings", dim).clicked() {
                    self.view = View::Gallery;
                }
                if panel::tab_symbol(ui, panel::Symbol::Cut, "Clip editor", dim).clicked() {
                    if !self.clips.is_empty() {
                        self.selected_clip.get_or_insert(0);
                    }
                    self.view = View::Editor;
                }
                if panel::tab_icon(ui, panel::Icon::Statistics, "Statistics", dim).clicked() {
                    self.view = View::Statistics;
                }
                if panel::tab_icon(ui, panel::Icon::Settings, "Settings", dim).clicked() {
                    self.view = View::Settings;
                }
                if panel::tab_icon(ui, panel::Icon::Quit, "Quit unravel", dim).clicked() {
                    self.quit();
                }
            },
        );

        ui.scope_builder(
            egui::UiBuilder::new()
                .max_rect(bar.shrink2(egui::vec2(16.0, 0.0)))
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
            |ui| self.status_label(ui),
        );
        ui.scope_builder(
            egui::UiBuilder::new()
                .max_rect(bar.shrink2(egui::vec2(16.0, 0.0)))
                .layout(egui::Layout::right_to_left(egui::Align::Center)),
            |ui| {
                if let Some(WindowAction::PutAway) = window_buttons(ui) {
                    *put_away = true;
                }
            },
        );
    }

    fn status_label(&self, ui: &mut egui::Ui) {
        if self.recording {
            let elapsed = self.stats.recording_secs.unwrap_or(0.0);
            ui.colored_label(
                theme::BAD,
                format!("REC {}", clips::format_duration(elapsed)),
            );
        } else if self.waiting_for_game {
            ui.colored_label(theme::WARN, "Waiting for a game");
        } else if self.stats.buffer_paused {
            ui.colored_label(theme::WARN, "paused");
        } else if self.recorder.is_some() {
            ui.colored_label(theme::GOOD, "capturing");
        } else {
            ui.colored_label(theme::BAD, "stopped");
        }
    }

    /// Recent clips, four across, scrolling sideways past that.
    fn thumbnail_strip(&mut self, ui: &mut egui::Ui) {
        if self.clips.is_empty() {
            ui.label(
                egui::RichText::new(
                    "No clips yet, press the hotkey during something worth keeping.",
                )
                .color(theme::TEXT_SECONDARY),
            );
            return;
        }

        let gap = 20.0;
        let width = (ui.available_width() - 3.0 * gap) / 4.0;
        let size = egui::vec2(width, width * 9.0 / 16.0);
        egui::ScrollArea::horizontal()
            .id_salt("thumbnails")
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.x = gap;
                ui.horizontal(|ui| {
                    for index in 0..self.clips.len() {
                        self.thumbnail(ui, index, size);
                    }
                });
            });
    }

    fn thumbnail(&mut self, ui: &mut egui::Ui, index: usize, size: egui::Vec2) {
        let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());

        let path = self.clips[index].path.clone();
        let texture = self.thumbnails.get(ui.ctx(), &path);

        let painter = ui.painter();
        match texture {
            Some(texture) => {
                painter.image(
                    texture.id(),
                    rect,
                    egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                    egui::Color32::WHITE,
                );
            }
            None => {
                painter.rect_filled(rect, egui::CornerRadius::ZERO, theme::ROW_HOVER);
            }
        }

        painter.rect_stroke(
            rect,
            egui::CornerRadius::ZERO,
            egui::Stroke::new(
                if response.hovered() { 2.0 } else { 1.0 },
                if response.hovered() {
                    theme::ACCENT
                } else {
                    theme::DIVIDER
                },
            ),
            egui::StrokeKind::Inside,
        );

        // Duration in the corner, the way a video thumbnail always shows it.
        let duration = self.clips[index].duration_text();
        let label_pos = egui::pos2(rect.min.x + 5.0, rect.min.y + 5.0);
        let galley = painter.layout_no_wrap(
            duration,
            egui::FontId::new(11.0, egui::FontFamily::Proportional),
            egui::Color32::WHITE,
        );
        painter.rect_filled(
            egui::Rect::from_min_size(label_pos, galley.size() + egui::vec2(8.0, 4.0)),
            egui::CornerRadius::ZERO,
            egui::Color32::from_rgba_unmultiplied(0, 0, 0, 190),
        );
        painter.galley(
            label_pos + egui::vec2(4.0, 2.0),
            galley,
            egui::Color32::WHITE,
        );

        if response.clicked() {
            self.selected_clip = Some(index);
            self.view = View::Editor;
        }

    }

    /// Shuts everything down and ends the process.
    ///
    /// Asking the window to close is not enough: with the window parked
    /// off-screen the close never becomes an exit, and the application carries
    /// on with no way to reach it. Everything that owns something is dropped in
    /// order first, so a recording still running is finished and written rather
    /// than abandoned, and only then does the process end.
    fn quit(&mut self) -> ! {
        self.quitting = true;

        if let Some(mut recorder) = self.recorder.take() {
            recorder.stop();
        }
        self.hotkeys = None;
        self.tray = None;

        std::process::exit(0);
    }

    /// Registers the hotkeys again after they have been changed.
    ///
    /// The old registration has to go first: Windows refuses a combination that
    /// is already claimed, and the previous manager still holds the old one.
    fn rebind_hotkeys(&mut self, ctx: &egui::Context) {
        self.hotkeys = None;

        let mut bindings = Vec::new();
        let mut unusable = Vec::new();
        for (binding, action, label) in [
            (
                &self.config.hotkeys.save_clip,
                Action::SaveClip,
                "save clip",
            ),
            (
                &self.config.hotkeys.toggle_recording,
                Action::ToggleRecording,
                "recording",
            ),
            (
                &self.config.hotkeys.open_window,
                Action::OpenWindow,
                "open window",
            ),
        ] {
            match binding.to_binding() {
                Ok(binding) => bindings.push((binding, action)),
                Err(_) => unusable.push(label),
            }
        }

        match HotkeyManager::new(bindings) {
            Ok(manager) => {
                wake_on(ctx.clone(), manager.events.clone(), "unravel-hotkey-wake");
                self.hotkeys = Some(manager);
                if unusable.is_empty() {
                    self.note("Hotkeys updated.", false);
                } else {
                    self.note(
                        format!(
                            "Hotkeys updated, but {} is not usable.",
                            unusable.join(" and ")
                        ),
                        true,
                    );
                }
            }
            Err(e) => self.note(
                format!("Could not register the hotkeys: {e:#}. They are now inactive."),
                true,
            ),
        }
    }

    /// Puts the overlay away, without quitting.
    fn dismiss(&mut self) {
        self.view = View::Home;
        self.editor.player.pause();
        self.overlay_shown = false;
    }

    /// Keeps the window in the right shape and place for the current view, and
    /// runs the slide.
    fn layout_window(&mut self, ctx: &egui::Context) {
        let Some(hwnd) = self.hwnd else {
            return;
        };

        let wants_overlay = self.view.is_overlay();
        if wants_overlay != self.is_overlay {
            let screen = window::screen_size();
            if wants_overlay {
                ctx.send_viewport_cmd(egui::ViewportCommand::Decorations(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::Resizable(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                    egui::WindowLevel::AlwaysOnTop,
                ));
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(
                    window::OVERLAY_SIZE.0 as f32,
                    window::OVERLAY_SIZE.1 as f32,
                )));
            } else {
                // The editor gets an ordinary window: a strip down the side is
                // the wrong shape for a video and a timeline, and an editor
                // that covers everything else would be a nuisance.
                const EDITOR: (f32, f32) = (1180.0, 760.0);
                // Still no frame from the system. A bar with the executable's
                // name in it, above a header that already says what the view
                // is, is the seam this design is trying not to have. Dragging
                // and the window buttons live in that header instead.
                ctx.send_viewport_cmd(egui::ViewportCommand::Decorations(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::Resizable(true));
                ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                    egui::WindowLevel::Normal,
                ));
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(
                    EDITOR.0, EDITOR.1,
                )));
                ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(egui::pos2(
                    (screen.0 as f32 - EDITOR.0) / 2.0,
                    (screen.1 as f32 - EDITOR.1) / 2.0,
                )));
            }
            self.is_overlay = wants_overlay;
        }

        if !wants_overlay {
            return;
        }

        // Ease towards the target, which reads as a slide rather than a jump.
        // The target comes from what was asked for, not from where the window
        // currently is: asking the window would make the two chase each other.
        let target = if self.overlay_shown { 1.0 } else { 0.0 };
        if (self.slide - target).abs() > 0.001 {
            self.slide += (target - self.slide) * 0.35;
            if (self.slide - target).abs() < 0.01 {
                self.slide = target;
            }
            ctx.request_repaint();
        }

        // Only the position moves; the size was set when the window was built
        // and never changes, which keeps the windowing layer from undoing it.
        let screen = window::screen_size();

        if self.slide > 0.0 {
            let shown_x = ((screen.0 - window::OVERLAY_SIZE.0) / 2) as f32;
            let hidden_y = screen.1 as f32;
            let shown_y = ((screen.1 - window::OVERLAY_SIZE.1) / 2) as f32;
            let y = hidden_y - (hidden_y - shown_y) * self.slide;
            // Only when it actually moves. A viewport command makes egui run
            // another pass to apply it, so sending one unconditionally is a
            // loop that feeds itself: the window sat still while the interface
            // redrew fifteen hundred times a second to keep telling it to stay
            // where it already was. Rounded, because sub-pixel differences the
            // window cannot express would keep it running forever.
            if self.last_x != Some(y.round()) {
                ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(egui::pos2(
                    shown_x, y,
                )));
                self.last_x = Some(y.round());
            }
        } else if !self.parked {
            // Fully out of the way, so park it: off-screen and off the taskbar,
            // but still a live window, which is what keeps hotkeys and
            // notifications working.
            //
            // Done once on the way in, not every frame. Each viewport command
            // asks the interface for another frame to apply it on, so issuing
            // them from a parked window is a loop that feeds itself: it held a
            // core busy doing nothing but re-hiding an already hidden window.
            // Waking the window clears this, and anything that needs attention
            // while parked asks for a repaint itself.
            window::hide(hwnd);
            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(egui::pos2(
                -32000.0, -32000.0,
            )));
            self.parked = true;
            // Forgotten so that coming back out sends the position again
            // rather than assuming the parked one still holds.
            self.last_x = None;
        }
    }

    fn gallery_view(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if panel::icon_button(
                ui,
                panel::Symbol::Refresh,
                "Look for new clips",
                theme::TEXT_SECONDARY,
            )
            .clicked()
            {
                self.refresh_clips();
            }
            if panel::icon_button(
                ui,
                panel::Symbol::Folder,
                "Open the clips folder",
                theme::TEXT_SECONDARY,
            )
            .clicked()
            {
                clips::open_externally(&self.config.output.directory);
            }
            ui.label(format!("{} clips", self.clips.len()));
        });
        ui.add_space(6.0);

        if self.clips.is_empty() {
            ui.label("No clips yet. Save one with the hotkey, or start a recording.");
            return;
        }

        // A vertical list of thumbnails, which fits the overlay's width and
        // makes clips recognisable without reading filenames.
        egui::ScrollArea::vertical().show(ui, |ui| {
            for index in 0..self.clips.len() {
                if self.clip_card(ui, index) {
                    self.selected_clip = Some(index);
                    self.view = View::Editor;
                }
            }
        });
    }

    /// One entry in the gallery. Returns true when it was clicked.
    fn clip_card(&mut self, ui: &mut egui::Ui, index: usize) -> bool {
        let height = 84.0;
        let (rect, response) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), height),
            egui::Sense::click(),
        );

        if response.hovered() {
            ui.painter()
                .rect_filled(rect, egui::CornerRadius::ZERO, theme::ROW_HOVER);
        }

        let thumb = egui::Rect::from_min_size(
            rect.min + egui::vec2(6.0, 6.0),
            egui::vec2(124.0, height - 12.0),
        );
        let path = self.clips[index].path.clone();
        match self.thumbnails.get(ui.ctx(), &path) {
            Some(texture) => ui.painter().image(
                texture.id(),
                thumb,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            ),
            None => {
                ui.painter()
                    .rect_filled(thumb, egui::CornerRadius::ZERO, theme::TIMELINE_BG)
            }
        };

        let clip = &self.clips[index];
        let text_left = thumb.max.x + 12.0;
        ui.painter().text(
            egui::pos2(text_left, rect.center().y - 11.0),
            egui::Align2::LEFT_CENTER,
            &clip.name,
            egui::FontId::new(13.5, egui::FontFamily::Proportional),
            theme::TEXT_PRIMARY,
        );
        ui.painter().text(
            egui::pos2(text_left, rect.center().y + 10.0),
            egui::Align2::LEFT_CENTER,
            format!("{} - {}", clip.duration_text(), clip.size_text()),
            egui::FontId::new(12.0, egui::FontFamily::Proportional),
            theme::TEXT_SECONDARY,
        );

        response.clicked()
    }

    fn editor_view(&mut self, ui: &mut egui::Ui) {
        let Some(index) = self.selected_clip else {
            ui.centered_and_justified(|ui| {
                ui.label("Select a clip from the gallery.");
            });
            return;
        };
        let clip = self.clips[index].clone();

        let outcome = editor::show(ui, &clip, &mut self.editor);
        match outcome {
            editor::Outcome::None => {}
            editor::Outcome::Exported(message) => {
                self.note(message.clone(), false);
                self.toasts
                    .show(toast::Kind::Saved, "Clip exported", message);
                self.refresh_clips();
            }
            editor::Outcome::Failed(message) => self.note(message, true),
            editor::Outcome::Reveal => clips::reveal_in_explorer(&clip.path),
        }
    }

    fn statistics_view(&mut self, ui: &mut egui::Ui) {
        egui::Grid::new("capture")
            .num_columns(2)
            .spacing([28.0, 8.0])
            .show(ui, |ui| {
                ui.label("Capturing");
                match self.capture_size {
                    Some((w, h, fps)) => ui.label(format!("{w}x{h} at {fps:.0} fps")),
                    None => ui.label("starting..."),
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
                    self.stats.encoded_frames,
                    self.stats.duplicated_frames,
                    self.stats.dropped_frames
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

        ui.add_space(12.0);
        ui.separator();
        ui.add_space(8.0);
        ui.label(format!(
            "{} saves a clip - {} records - {} opens this window",
            keybind::describe(&self.config.hotkeys.save_clip),
            keybind::describe(&self.config.hotkeys.toggle_recording),
            keybind::describe(&self.config.hotkeys.open_window)
        ));
        ui.label(format!(
            "Clips go to {}",
            self.config.output.directory.display()
        ));
    }

    fn settings_view(&mut self, ui: &mut egui::Ui) {
        egui::TopBottomPanel::bottom("settings_actions")
            .exact_height(46.0)
            .show_inside(ui, |ui| {
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(self.settings_dirty, egui::Button::new("Save settings"))
                        .clicked()
                    {
                        match self.settings_draft.save(&self.config_path) {
                            Ok(()) => {
                                let hotkeys_changed =
                                    self.settings_draft.hotkeys != self.config.hotkeys;
                                self.config = self.settings_draft.clone();
                                self.settings_dirty = false;

                                // Hotkeys are registered with the system, so a
                                // new binding does nothing until the old one is
                                // handed back and the new one claimed.
                                if hotkeys_changed {
                                    self.rebind_hotkeys(ui.ctx());
                                } else {
                                    self.note(
                                        "Settings saved. Restart unravel for capture and encoder \
                                         changes to take effect.",
                                        false,
                                    );
                                }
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
            });

        let changed = settings::show(
            ui,
            &mut self.settings_draft,
            &mut self.show_advanced,
            &mut self.settings_cache,
            &mut self.key_capture,
        );
        self.settings_dirty |= changed;
    }
}

/// Starts the capture pipeline and hotkeys, returning a message if either
/// failed.
///
/// Close and minimise, drawn where a title bar would have put them.
///
/// Right to left, so close sits furthest out, which is where every Windows
/// application puts it. Drawn as glyphs rather than text so they read at a
/// glance, and kept to the two that matter: maximising is on the header's
/// double-click, as it is on a real title bar.
fn window_buttons(ui: &mut egui::Ui) -> Option<WindowAction> {
    // Drawn, not typed. A character the font does not carry comes out as an
    // empty box, which is what a typed cross did here.
    panel::plain_icon_button(ui, panel::Symbol::Close, "Put away, capture keeps running")
        .clicked()
        .then_some(WindowAction::PutAway)
}

/// There is deliberately no minimise: this window is kept off the taskbar, so
/// minimising would put it somewhere with nothing to click to bring it back.
/// Putting it away and the hotkey are the two ways in and out.
enum WindowAction {
    /// Out of the way but still capturing, which is what closing means here.
    /// Quitting is on the tray icon, where it cannot be hit by accident.
    PutAway,
}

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
    match config.hotkeys.open_window.to_binding() {
        Ok(binding) => bindings.push((binding, Action::OpenWindow)),
        Err(e) => log::warn!("open-window hotkey is unusable: {e:#}"),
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

/// Wakes the interface whenever something arrives on `source`.
///
/// The receiver is only peeked at, never consumed: the next frame does the
/// actual reading. Blocking here is what makes it work with no window on
/// screen, since a hidden window is never asked to redraw on its own.
fn wake_on<T: Send + 'static>(
    ctx: egui::Context,
    source: crossbeam_channel::Receiver<T>,
    name: &str,
) {
    let spawned = std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            // `Select::ready` blocks until a message is waiting but does not
            // take it, which is what leaves the message for the next frame.
            let mut select = crossbeam_channel::Select::new();
            select.recv(&source);

            loop {
                select.ready();

                // A closed channel reports ready forever with nothing in it,
                // which would spin. That only happens on shutdown.
                if source.is_empty() {
                    break;
                }

                ctx.request_repaint();
                // The woken frame drains the channel; pausing briefly avoids
                // spinning in the gap between the wake and that frame.
                std::thread::sleep(Duration::from_millis(15));
            }
        });

    if let Err(e) = spawned {
        log::warn!("could not start the {name} thread: {e}");
    }
}

impl UnravelApp {
    /// Brings the window back from wherever it was: parked, minimised, or
    /// simply behind whatever is being played.
    fn show_window(&mut self, ctx: &egui::Context) {
        self.overlay_shown = true;
        self.parked = false;
        if let Some(hwnd) = self.hwnd.or_else(window::find_main_window) {
            self.hwnd = Some(hwnd);
            window::restore(hwnd);
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        ctx.request_repaint();
    }
}

/// Opens the window.
pub fn run(config: Config, config_path: PathBuf) -> Result<()> {
    // The overlay is built as an overlay from the start rather than converted
    // into one afterwards. Asking the windowing layer for the shape up front is
    // the only way it sticks: set later, it gets undone on the next resize.
    let (screen_width, screen_height) = window::screen_size();

    let options = eframe::NativeOptions {
        // Geometry is decided here and by the slide, so a remembered one would
        // only fight it.
        persist_window: false,
        viewport: egui::ViewportBuilder::default()
            // A tall, narrow panel down the right-hand edge, like the overlay
            // it is modelled on.
            .with_inner_size([window::OVERLAY_SIZE.0 as f32, window::OVERLAY_SIZE.1 as f32])
            .with_position([
                ((screen_width - window::OVERLAY_SIZE.0) / 2) as f32,
                ((screen_height - window::OVERLAY_SIZE.1) / 2) as f32,
            ])
            .with_decorations(false)
            .with_always_on_top()
            .with_resizable(false)
            .with_taskbar(false)
            .with_title("unravel"),
        ..Default::default()
    };

    eframe::run_native(
        "unravel",
        options,
        Box::new(move |cc| {
            Ok(Box::new(UnravelApp::new(
                cc.egui_ctx.clone(),
                config,
                config_path,
            )))
        }),
    )
    .map_err(|e| anyhow::anyhow!("could not open the window: {e}"))
}

impl Drop for UnravelApp {
    fn drop(&mut self) {
        // Stopping the recorder finishes any recording still running, so a
        // window closed mid-recording still leaves a playable file.
        if let Some(mut recorder) = self.recorder.take() {
            recorder.stop();
        }
    }
}
