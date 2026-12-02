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
use eframe::egui::{self, FontId, RichText};
use unravel_core::hotkey::Action;
use unravel_core::{Config, Event, HotkeyManager, Recorder, Stats};

use clips::ClipEntry;
use editor::EditorState;
use theme::{icon, Kind};
use tray::{Tray, TrayCommand};

const REC_ICON: egui::Color32 = egui::Color32::from_rgb(0xE5, 0x48, 0x4D);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum View {
    Clips,
    Editor,
    Settings,
}

pub struct UnravelApp {
    config: Config,
    config_path: PathBuf,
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

    hwnd: Option<windows::Win32::Foundation::HWND>,
    parked: bool,
    home: Option<(i32, i32)>,

    settings_draft: Config,
    settings_dirty: bool,
    show_advanced: bool,
    settings_cache: settings::SettingsCache,
    key_capture: keybind::Capture,
    thumbnails: thumbs::Thumbnails,
    toasts: toast::Toasts,
    tray: Option<Tray>,
    quitting: bool,
    pending_clip_secs: Option<f64>,
    pending_since: Instant,
    open_requested: bool,
    toggle_requested: bool,

    status_message: Option<(String, bool)>,
    status_shown_at: Instant,
}

impl UnravelApp {
    pub fn new(ctx: egui::Context, config: Config, config_path: PathBuf) -> Self {
        let (recorder, hotkeys, status) = start_capture(config.clone());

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
            view: View::Clips,
            stats: Stats::default(),
            capture_size: None,
            recording: false,
            waiting_for_game: false,
            selected_clip: None,
            last_scan: Instant::now(),
            editor: EditorState::default(),
            hwnd: None,
            parked: false,
            home: None,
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
            status_message: status.map(|s| (s, true)),
            status_shown_at: Instant::now(),
        }
    }

    fn note(&mut self, message: impl Into<String>, is_error: bool) {
        self.status_message = Some((message.into(), is_error));
        self.status_shown_at = Instant::now();
    }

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
                    Event::WaitingForGame => self.waiting_for_game = true,
                    Event::Stats(stats) => self.stats = stats,
                    Event::ClipSaved(info) => {
                        let name = info
                            .path
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        self.toasts.show(
                            toast::Kind::Saved,
                            format!("Clipped the last {:.0} seconds", info.duration_secs),
                            format!("{name}, {:.0} MB", info.bytes as f64 / 1_048_576.0),
                        );
                        messages.push((format!("Saved {name}"), false));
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
                    }
                    Event::RecordingStopped(info) => {
                        self.recording = false;
                        self.toasts.show(
                            toast::Kind::Saved,
                            format!("Recording saved, {:.0}s", info.duration_secs),
                            format!("{:.0} MB", info.bytes as f64 / 1_048_576.0),
                        );
                        messages.push(("Recording saved".into(), false));
                        rescan = true;
                    }
                    Event::ClipPending { seconds_remaining } => {
                        self.pending_clip_secs = Some(seconds_remaining);
                        self.pending_since = Instant::now();
                        self.toasts.show(
                            toast::Kind::Pending,
                            "Clipping",
                            format!("Capturing {seconds_remaining:.0}s more, then saving"),
                        );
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

        self.recording = self.stats.recording_secs.is_some();

        for (message, is_error) in messages {
            self.note(message, is_error);
        }
        if rescan {
            self.pending_clip_secs = None;
            self.refresh_clips();
        }
    }

    fn pump_tray(&mut self) -> bool {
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
        let previous = std::mem::take(&mut self.clips);
        self.clips = clips::scan(&self.config.output.directory, &previous);
        self.last_scan = Instant::now();
        self.selected_clip =
            previously.and_then(|path| self.clips.iter().position(|c| c.path == path));
        let paths: Vec<PathBuf> = self.clips.iter().map(|c| c.path.clone()).collect();
        self.thumbnails.retain_existing(&paths);
    }
}

impl eframe::App for UnravelApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.hwnd.is_none() {
            self.hwnd = window::find_main_window();
        }

        self.pump_events();
        if self.pump_tray() {
            self.quit();
        }

        if std::mem::take(&mut self.open_requested) {
            self.show_window(ctx);
        }
        if std::mem::take(&mut self.toggle_requested) {
            if !self.parked && self.hwnd.is_some_and(window::is_foreground) {
                self.put_away();
            } else {
                self.show_window(ctx);
            }
        }

        if ctx.input(|i| i.viewport().close_requested()) && !self.quitting && self.tray.is_some() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.put_away();
        }

        if self.view != View::Editor
            && !self.parked
            && self.key_capture.active.is_none()
            && ctx.input(|i| i.key_pressed(egui::Key::Escape))
        {
            self.put_away();
        }

        if self.pending_clip_secs.is_some() || self.key_capture.active.is_some() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        if !self.parked && self.view == View::Clips {
            ctx.request_repaint_after(Duration::from_millis(900));
        }
        if self.view != View::Settings && self.last_scan.elapsed() > Duration::from_secs(10) {
            self.refresh_clips();
        }

        self.thumbnails.begin_frame();
        self.toasts.update(ctx);

        let mut close = false;
        egui::TopBottomPanel::top("bar")
            .exact_height(56.0)
            .frame(egui::Frame::NONE.fill(theme::BAR))
            .show(ctx, |ui| self.title_bar(ui, &mut close));
        if close {
            self.put_away();
        }

        egui::CentralPanel::default()
            .frame(
                egui::Frame::NONE
                    .fill(theme::BG)
                    .inner_margin(egui::Margin::symmetric(28, 24)),
            )
            .show(ctx, |ui| match self.view {
                View::Clips => self.clips_view(ui),
                View::Editor => self.editor_view(ui),
                View::Settings => self.settings_view(ui),
            });
    }
}

impl UnravelApp {
    fn title_bar(&mut self, ui: &mut egui::Ui, close: &mut bool) {
        let bar = ui.max_rect();
        let drag = ui.interact(bar, ui.id().with("drag"), egui::Sense::click_and_drag());
        if drag.drag_started_by(egui::PointerButton::Primary) {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }

        ui.scope_builder(
            egui::UiBuilder::new()
                .max_rect(bar.shrink2(egui::vec2(20.0, 0.0)))
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
            |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                ui.label(
                    RichText::new(icon::FILM)
                        .font(FontId::new(22.0, theme::icons_fill()))
                        .color(theme::INDIGO_500),
                );
                ui.label(theme::title("unravel", 17.0));
                ui.add_space(28.0);

                ui.spacing_mut().item_spacing.x = 4.0;
                for (view, label) in [(View::Clips, "Clips"), (View::Settings, "Settings")] {
                    let active = self.view == view || (view == View::Clips && self.view == View::Editor);
                    if tab(ui, label, active).clicked() && self.view != view {
                        self.editor.player.pause();
                        self.view = view;
                    }
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 12.0;
                    if theme::icon_button(
                        ui,
                        icon::X,
                        "Hide, capture keeps running",
                        theme::TEXT_DIM,
                        true,
                    )
                    .clicked()
                    {
                        *close = true;
                    }
                    self.status_pill(ui);
                    if let Some((message, is_error)) = self.status_message.clone() {
                        if self.status_shown_at.elapsed() < Duration::from_secs(8) {
                            let colour = if is_error { theme::INDIGO_300 } else { theme::TEXT_DIM };
                            ui.add(
                                egui::Label::new(RichText::new(message).size(12.5).color(colour))
                                    .truncate(),
                            );
                        } else {
                            self.status_message = None;
                        }
                    }
                });
            },
        );
    }

    fn status_pill(&self, ui: &mut egui::Ui) {
        let (glyph, family, glyph_colour, text) = if self.recording {
            (
                icon::RECORD,
                theme::icons_fill(),
                REC_ICON,
                format!(
                    "Recording {}",
                    clips::format_duration(self.stats.recording_secs.unwrap_or(0.0))
                ),
            )
        } else if self.recorder.is_none() {
            (icon::X, theme::icons(), theme::INDIGO_300, "Capture stopped".to_string())
        } else if self.waiting_for_game {
            (icon::GAME, theme::icons(), theme::INDIGO_300, "Waiting for a game".to_string())
        } else if self.stats.buffer_paused {
            (icon::PAUSE, theme::icons_fill(), theme::TEXT_DIM, "Replay off".to_string())
        } else {
            (icon::RECORD, theme::icons_fill(), theme::INDIGO_400, "Replay on".to_string())
        };

        egui::Frame::new()
            .fill(theme::CARD)
            .stroke(egui::Stroke::new(1.0, theme::BORDER))
            .corner_radius(egui::CornerRadius::same(255))
            .inner_margin(egui::Margin::symmetric(12, 6))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    ui.label(RichText::new(text).size(13.0).color(theme::TEXT));
                    ui.label(RichText::new(glyph).font(FontId::new(14.0, family)).color(glyph_colour));
                });
            });
    }

    fn clips_view(&mut self, ui: &mut egui::Ui) {
        if self.recorder.is_none() {
            theme::warning(ui, "Capture is not running. Check Settings, then restart unravel.");
            ui.add_space(12.0);
        }

        self.replay_card(ui);
        ui.add_space(28.0);

        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), 36.0),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
            ui.label(theme::title("Clips", 18.0));
            ui.label(RichText::new(self.clips.len().to_string()).color(theme::TEXT_DIM));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if theme::icon_button(ui, icon::REFRESH, "Look for new clips", theme::TEXT_DIM, true)
                    .clicked()
                {
                    self.refresh_clips();
                }
                if theme::button(ui, format!("{}  Open folder", icon::FOLDER_OPEN), Kind::Ghost, true)
                    .clicked()
                {
                    clips::open_externally(&self.config.output.directory);
                }
            });
            },
        );
        ui.add_space(12.0);

        if self.clips.is_empty() {
            ui.add_space(48.0);
            ui.vertical_centered(|ui| {
                ui.label(
                    RichText::new(icon::FILM)
                        .font(FontId::new(48.0, theme::icons()))
                        .color(theme::INDIGO_700),
                );
                ui.add_space(4.0);
                ui.label(theme::title("No clips yet", 17.0));
                ui.label(
                    RichText::new(format!(
                        "Press {} in a game to save the last {:.0} seconds.",
                        keybind::describe(&self.config.hotkeys.save_clip),
                        self.config.buffer.clip_secs
                    ))
                    .color(theme::TEXT_DIM),
                );
            });
            return;
        }

        self.clip_grid(ui);
    }

    fn replay_card(&mut self, ui: &mut egui::Ui) {
        theme::card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        ui.label(theme::title("Instant replay", 20.0));
                        ui.add_space(4.0);
                        let mut on = !self.stats.buffer_paused;
                        if theme::toggle(ui, &mut on)
                            .on_hover_text("Turn the replay buffer on or off")
                            .changed()
                        {
                            if let Some(recorder) = &self.recorder {
                                recorder.set_buffer_paused(!on);
                            }
                        }
                    });
                    ui.label(RichText::new(self.capture_line()).color(theme::TEXT_DIM));
                });

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let tracks: Vec<(usize, bool)> =
                        self.stats.muted_tracks.iter().copied().enumerate().collect();
                    for (index, muted) in tracks.into_iter().rev() {
                        let name = self
                            .stats
                            .track_names
                            .get(index)
                            .cloned()
                            .unwrap_or_else(|| format!("Track {}", index + 1));
                        let glyph = match (name.as_str(), muted) {
                            ("Microphone", false) => icon::MICROPHONE,
                            ("Microphone", true) => icon::MICROPHONE_SLASH,
                            ("Music", _) => icon::MUSIC,
                            (_, false) => icon::SPEAKER,
                            (_, true) => icon::SPEAKER_SLASH,
                        };
                        let tip = format!("{name} is {}, click to toggle", if muted { "muted" } else { "on" });
                        if theme::chip(ui, glyph, &name, !muted).on_hover_text(tip).clicked() {
                            if let Some(recorder) = &self.recorder {
                                recorder.set_track_muted(index, !muted);
                            }
                        }
                    }
                });
            });

            ui.add_space(18.0);

            ui.horizontal(|ui| {
                let ready = self.stats.buffered_secs > 0.5 && !self.stats.buffer_paused;
                let save_label = match self.pending_clip_secs {
                    Some(total) => {
                        let left = (total - self.pending_since.elapsed().as_secs_f64()).max(0.0);
                        format!("{}  Saving in {left:.0}s", icon::DOWNLOAD)
                    }
                    None => format!("{}  Save clip", icon::DOWNLOAD),
                };
                if theme::button(ui, save_label, Kind::Primary, ready && self.pending_clip_secs.is_none())
                    .clicked()
                {
                    if let Some(recorder) = &self.recorder {
                        recorder.save_clip();
                    }
                }
                ui.label(
                    RichText::new(keybind::describe(&self.config.hotkeys.save_clip))
                        .size(12.5)
                        .color(theme::TEXT_DIM),
                );

                ui.add_space(20.0);

                let record_label = if self.recording {
                    format!("{}  Stop recording", icon::STOP)
                } else {
                    format!("{}  Record", icon::RECORD)
                };
                if theme::button(ui, record_label, Kind::Secondary, self.recorder.is_some()).clicked() {
                    if let Some(recorder) = &self.recorder {
                        recorder.toggle_recording();
                    }
                }
                ui.label(
                    RichText::new(keybind::describe(&self.config.hotkeys.toggle_recording))
                        .size(12.5)
                        .color(theme::TEXT_DIM),
                );
            });
        });
    }

    fn capture_line(&self) -> String {
        match self.capture_size {
            Some((w, h, fps)) if !self.waiting_for_game => format!(
                "{:.0}s buffered, {w}x{h} at {fps:.0} fps, {:.1} Mb/s",
                self.stats.buffered_secs, self.stats.bitrate_mbps
            ),
            _ if self.waiting_for_game => "Starts when a supported game launches".to_string(),
            _ if self.recorder.is_some() => "Starting capture".to_string(),
            _ => "Not capturing".to_string(),
        }
    }

    fn clip_grid(&mut self, ui: &mut egui::Ui) {
        let columns = 4;
        let gap = 16.0;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let width = (ui.available_width() - gap * (columns as f32 - 1.0)) / columns as f32;
                let thumb = egui::vec2(width, width * 9.0 / 16.0);
                ui.spacing_mut().item_spacing = egui::vec2(gap, gap);
                for row in (0..self.clips.len()).step_by(columns) {
                    ui.horizontal(|ui| {
                        for index in row..(row + columns).min(self.clips.len()) {
                            self.clip_tile(ui, index, thumb);
                        }
                    });
                }
            });
    }

    fn clip_tile(&mut self, ui: &mut egui::Ui, index: usize, thumb: egui::Vec2) {
        let (rect, response) =
            ui.allocate_exact_size(egui::vec2(thumb.x, thumb.y + 48.0), egui::Sense::click());
        let image = egui::Rect::from_min_size(rect.min, thumb);
        let radius = egui::CornerRadius::same(10);
        let path = self.clips[index].path.clone();

        match self.thumbnails.get(ui.ctx(), &path) {
            Some(texture) => egui::Image::new(&texture).corner_radius(radius).paint_at(ui, image),
            None => {
                ui.painter().rect_filled(image, radius, theme::CARD);
            }
        }
        if response.hovered() {
            ui.painter().rect_stroke(
                image,
                radius,
                egui::Stroke::new(2.0, theme::INDIGO_500),
                egui::StrokeKind::Inside,
            );
        }

        let clip = &self.clips[index];
        let painter = ui.painter();
        let badge = painter.layout_no_wrap(
            clip.duration_text(),
            FontId::new(12.0, theme::semibold()),
            theme::TEXT,
        );
        let badge_rect = egui::Rect::from_min_size(
            image.max - badge.size() - egui::vec2(18.0, 14.0),
            badge.size() + egui::vec2(10.0, 4.0),
        );
        painter.rect_filled(badge_rect, egui::CornerRadius::same(theme::R_SMALL), theme::BG);
        painter.galley(badge_rect.min + egui::vec2(5.0, 2.0), badge, theme::TEXT);

        let name_rect = egui::Rect::from_min_size(
            egui::pos2(image.min.x + 2.0, image.max.y + 8.0),
            egui::vec2(thumb.x - 4.0, 20.0),
        );
        let name = clip.name.clone();
        ui.scope_builder(
            egui::UiBuilder::new()
                .max_rect(name_rect)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
            |ui| {
                ui.add(
                    egui::Label::new(RichText::new(name).size(13.5).color(theme::TEXT))
                        .truncate()
                        .selectable(false),
                );
            },
        );
        let clip = &self.clips[index];
        ui.painter().text(
            egui::pos2(image.min.x + 2.0, image.max.y + 38.0),
            egui::Align2::LEFT_CENTER,
            clip.size_text(),
            FontId::new(12.0, egui::FontFamily::Proportional),
            theme::TEXT_DIM,
        );

        if response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            self.selected_clip = Some(index);
            self.view = View::Editor;
        }
    }

    fn editor_view(&mut self, ui: &mut egui::Ui) {
        let Some(index) = self.selected_clip.filter(|&i| i < self.clips.len()) else {
            self.view = View::Clips;
            return;
        };
        let clip = self.clips[index].clone();

        let mut back = false;
        ui.horizontal(|ui| {
            back = theme::button(ui, format!("{}  Clips", icon::ARROW_LEFT), Kind::Ghost, true).clicked();
            ui.add_space(4.0);
            ui.label(theme::title(&clip.name, 16.0));
            ui.label(
                RichText::new(format!("{}, {}", clip.duration_text(), clip.size_text()))
                    .color(theme::TEXT_DIM),
            );
        });
        if back {
            self.editor.player.pause();
            self.view = View::Clips;
            return;
        }
        ui.add_space(12.0);

        match editor::show(ui, &clip, &mut self.editor) {
            editor::Outcome::None => {}
            editor::Outcome::Exported(message) => {
                self.note(message.clone(), false);
                self.toasts.show(toast::Kind::Saved, "Clip exported", message);
                self.refresh_clips();
            }
            editor::Outcome::Failed(message) => self.note(message, true),
            editor::Outcome::Reveal => clips::reveal_in_explorer(&clip.path),
        }
    }

    fn settings_view(&mut self, ui: &mut egui::Ui) {
        egui::TopBottomPanel::bottom("settings_actions")
            .frame(egui::Frame::NONE.inner_margin(egui::Margin { top: 14, ..Default::default() }))
            .show_separator_line(false)
            .exact_height(54.0)
            .show_inside(ui, |ui| {
                ui.horizontal(|ui| {
                    if theme::button(ui, "Save settings", Kind::Primary, self.settings_dirty).clicked() {
                        self.save_settings(ui.ctx());
                    }
                    if theme::button(ui, "Discard", Kind::Secondary, self.settings_dirty).clicked() {
                        self.settings_draft = self.config.clone();
                        self.settings_dirty = false;
                    }
                    if self.settings_dirty {
                        ui.label(RichText::new("Unsaved changes").color(theme::TEXT_DIM));
                    }
                });
            });

        self.settings_dirty |= settings::show(
            ui,
            &mut self.settings_draft,
            &mut self.show_advanced,
            &mut self.settings_cache,
            &mut self.key_capture,
        );
    }

    fn save_settings(&mut self, ctx: &egui::Context) {
        match self.settings_draft.save(&self.config_path) {
            Ok(()) => {
                let hotkeys_changed = self.settings_draft.hotkeys != self.config.hotkeys;
                self.config = self.settings_draft.clone();
                self.settings_dirty = false;
                if hotkeys_changed {
                    self.rebind_hotkeys(ctx);
                } else {
                    self.note("Saved. Restart unravel for capture changes to apply.", false);
                }
                self.refresh_clips();
            }
            Err(e) => self.note(format!("Could not save settings: {e:#}"), true),
        }
    }

    fn quit(&mut self) -> ! {
        self.quitting = true;
        if let Some(mut recorder) = self.recorder.take() {
            recorder.stop();
        }
        self.hotkeys = None;
        self.tray = None;
        std::process::exit(0);
    }

    fn rebind_hotkeys(&mut self, ctx: &egui::Context) {
        self.hotkeys = None;

        let mut bindings = Vec::new();
        let mut unusable = Vec::new();
        for (binding, action, label) in [
            (&self.config.hotkeys.save_clip, Action::SaveClip, "save clip"),
            (&self.config.hotkeys.toggle_recording, Action::ToggleRecording, "recording"),
            (&self.config.hotkeys.open_window, Action::OpenWindow, "open window"),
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
                        format!("Hotkeys updated, but {} is not usable.", unusable.join(" and ")),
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

    fn put_away(&mut self) {
        self.editor.player.pause();
        if !self.parked {
            if let Some(hwnd) = self.hwnd {
                self.home = Some(window::hide(hwnd));
            }
        }
        self.parked = true;
    }

    fn show_window(&mut self, ctx: &egui::Context) {
        self.parked = false;
        if let Some(hwnd) = self.hwnd.or_else(window::find_main_window) {
            self.hwnd = Some(hwnd);
            window::restore(hwnd, self.home.unwrap_or_else(centre));
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        ctx.request_repaint();
    }
}

fn tab(ui: &mut egui::Ui, label: &str, active: bool) -> egui::Response {
    let galley = egui::WidgetText::from(RichText::new(label).font(FontId::new(14.0, theme::semibold())))
        .into_galley(ui, Some(egui::TextWrapMode::Extend), f32::INFINITY, egui::TextStyle::Button);
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(galley.size().x + 28.0, ui.available_height()),
        egui::Sense::click(),
    );
    let colour = if active {
        theme::TEXT
    } else if response.hovered() {
        theme::INDIGO_200
    } else {
        theme::TEXT_DIM
    };
    ui.painter().galley(rect.center() - galley.size() / 2.0, galley, colour);
    if active {
        ui.painter().rect_filled(
            egui::Rect::from_min_max(
                egui::pos2(rect.min.x + 12.0, rect.max.y - 3.0),
                egui::pos2(rect.max.x - 12.0, rect.max.y),
            ),
            egui::CornerRadius::same(2),
            theme::INDIGO_500,
        );
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn centre() -> (i32, i32) {
    let screen = window::screen_size();
    ((screen.0 - window::SIZE.0) / 2, (screen.1 - window::SIZE.1) / 2)
}

fn start_capture(config: Config) -> (Option<Recorder>, Option<HotkeyManager>, Option<String>) {
    let mut bindings = Vec::new();
    for (binding, action) in [
        (&config.hotkeys.save_clip, Action::SaveClip),
        (&config.hotkeys.toggle_recording, Action::ToggleRecording),
        (&config.hotkeys.open_window, Action::OpenWindow),
    ] {
        match binding.to_binding() {
            Ok(binding) => bindings.push((binding, action)),
            Err(e) => log::warn!("hotkey is unusable: {e:#}"),
        }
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

fn wake_on<T: Send + 'static>(
    ctx: egui::Context,
    source: crossbeam_channel::Receiver<T>,
    name: &str,
) {
    let spawned = std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let mut select = crossbeam_channel::Select::new();
            select.recv(&source);
            loop {
                select.ready();
                if source.is_empty() {
                    break;
                }
                ctx.request_repaint();
                std::thread::sleep(Duration::from_millis(15));
            }
        });
    if let Err(e) = spawned {
        log::warn!("could not start the {name} thread: {e}");
    }
}

pub fn run(config: Config, config_path: PathBuf) -> Result<()> {
    let (x, y) = centre();
    let options = eframe::NativeOptions {
        persist_window: false,
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([window::SIZE.0 as f32, window::SIZE.1 as f32])
            .with_position([x as f32, y as f32])
            .with_decorations(false)
            .with_resizable(false)
            .with_taskbar(false)
            .with_title("unravel"),
        ..Default::default()
    };

    eframe::run_native(
        "unravel",
        options,
        Box::new(move |cc| {
            theme::apply(&cc.egui_ctx);
            Ok(Box::new(UnravelApp::new(cc.egui_ctx.clone(), config, config_path)))
        }),
    )
    .map_err(|e| anyhow::anyhow!("could not open the window: {e}"))
}

impl Drop for UnravelApp {
    fn drop(&mut self) {
        if let Some(mut recorder) = self.recorder.take() {
            recorder.stop();
        }
    }
}
