//! The clip editor: a player, a timeline, and a set of segments.
//!
//! Modelled on LosslessCut. You move the playhead, drop an in-point and an
//! out-point, and that pair becomes a segment. Several segments can exist at
//! once, and export either keeps them or removes them, which is how you cut
//! the middle out of a clip without touching either end.
//!
//! Nothing is re-encoded, so every cut snaps back to the nearest keyframe
//! before it. The timeline draws those keyframes, so it is visible where a cut
//! can actually land rather than being a surprise at export.

use std::path::PathBuf;

use eframe::egui;
use unravel_core::trim::Segment;

use super::clips::ClipEntry;
use super::panel;
use super::player::{self, Player};
use super::theme;

/// What the editor wants the surrounding window to do.
pub enum Outcome {
    None,
    Exported(String),
    Failed(String),
    Reveal,
}

/// Whether the marked segments are the part to keep or the part to lose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Keep,
    Remove,
}

pub struct EditorState {
    path: Option<PathBuf>,
    pub player: Player,
    segments: Vec<Segment>,
    /// An in-point waiting for its out-point.
    pending_start: Option<f64>,
    selected: Option<usize>,
    mode: Mode,
    output_name: String,
    duration: f64,
    fps: f64,
    /// Keyframe times, for drawing where a cut can land.
    keyframes: Vec<f64>,
    audio_names: Vec<String>,
    keep_audio: Vec<bool>,
}

impl Default for EditorState {
    fn default() -> Self {
        Self {
            path: None,
            player: Player::default(),
            segments: Vec::new(),
            pending_start: None,
            selected: None,
            mode: Mode::Keep,
            output_name: String::new(),
            duration: 0.0,
            fps: 60.0,
            keyframes: Vec::new(),
            audio_names: Vec::new(),
            keep_audio: Vec::new(),
        }
    }
}

impl EditorState {
    fn open(&mut self, clip: &ClipEntry) {
        if self.path.as_deref() == Some(clip.path.as_path()) {
            return;
        }

        let duration = clip
            .details
            .as_ref()
            .map(|d| d.duration_secs)
            .unwrap_or(0.0);
        let frames = clip.details.as_ref().map(|d| d.frames).unwrap_or(0);

        self.path = Some(clip.path.clone());
        self.duration = duration;
        self.fps = if duration > 0.0 && frames > 0 {
            frames as f64 / duration
        } else {
            60.0
        };
        self.segments.clear();
        self.pending_start = None;
        self.selected = None;
        self.mode = Mode::Keep;
        self.output_name = clip
            .path
            .file_stem()
            .map(|s| format!("{}_edit", s.to_string_lossy()))
            .unwrap_or_else(|| "edit".into());
        self.keyframes = read_keyframes(&clip.path);
        self.audio_names = unravel_core::trim::audio_tracks(&clip.path).unwrap_or_default();
        self.keep_audio = vec![true; self.audio_names.len()];
        self.player.open(&clip.path, duration);
    }

    /// The ranges that would actually be written, after inversion.
    ///
    /// With nothing marked the whole clip is exported, which is the only
    /// sensible reading of "export" when no cuts have been made.
    fn exported_segments(&self) -> Vec<Segment> {
        if self.segments.is_empty() {
            return if self.duration > 0.0 {
                vec![Segment::new(0.0, self.duration)]
            } else {
                Vec::new()
            };
        }

        match self.mode {
            Mode::Keep => self.segments.clone(),
            Mode::Remove => unravel_core::trim::invert(&self.segments, self.duration),
        }
    }

    fn total_exported(&self) -> f64 {
        self.exported_segments().iter().map(|s| s.duration()).sum()
    }

    /// Marks an in-point, or completes the pending one into a segment.
    fn mark_start(&mut self) {
        self.pending_start = Some(self.player.position());
    }

    fn mark_end(&mut self) {
        let end = self.player.position();
        let start = self.pending_start.take().unwrap_or(0.0);
        if (end - start).abs() < 0.05 {
            return;
        }
        self.segments.push(Segment::new(start, end));
        self.segments.sort_by(|a, b| {
            a.start
                .partial_cmp(&b.start)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        self.selected = Some(self.segments.len().saturating_sub(1));
    }
}

/// Reads the keyframe positions so the timeline can show where cuts land.
fn read_keyframes(path: &std::path::Path) -> Vec<f64> {
    let Ok(mut file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    let Ok(reader) = unravel_mux::Mp4Reader::open(&mut file) else {
        return Vec::new();
    };
    let Some(video) = reader.video_track() else {
        return Vec::new();
    };

    video
        .samples
        .iter()
        .filter(|s| s.is_sync)
        .map(|s| s.dts as f64 / video.timescale.max(1) as f64)
        .collect()
}

pub fn show(ui: &mut egui::Ui, clip: &ClipEntry, state: &mut EditorState) -> Outcome {
    state.open(clip);

    if clip.details.is_none() {
        ui.colored_label(
            theme::INDIGO_300,
            "This file could not be read. It may still be being written.",
        );
        return Outcome::None;
    }

    let mut outcome = Outcome::None;

    state.player.update(ui.ctx());
    keyboard_shortcuts(ui, state);

    // Controls and timeline sit at the bottom, so the picture takes whatever
    // room is left, the way every editor does it.
    egui::TopBottomPanel::bottom("editor_controls")
        .exact_height(210.0)
        .show_inside(ui, |ui| {
            ui.add_space(6.0);
            timeline(ui, state);
            ui.add_space(8.0);
            transport(ui, state);
            ui.add_space(8.0);
            outcome = segment_bar(ui, clip, state);
        });

    video(ui, state);
    outcome
}

fn video(ui: &mut egui::Ui, state: &mut EditorState) {
    let available = ui.available_size();

    if let Some(error) = state.player.error() {
        ui.centered_and_justified(|ui| {
            ui.colored_label(theme::INDIGO_300, format!("Cannot play this clip: {error}"));
        });
        return;
    }

    // Cloned so the borrow of the player ends before the closure below, which
    // needs it mutably to toggle playback.
    let Some(texture) = state.player.texture().cloned() else {
        ui.centered_and_justified(|ui| {
            ui.label("Decoding...");
        });
        return;
    };

    let size = texture.size_vec2();
    let scale = (available.x / size.x).min(available.y / size.y);
    let shown = size * scale;

    let mut clicked = false;
    ui.vertical_centered(|ui| {
        let response = ui.add(
            egui::Image::new(&texture)
                .fit_to_exact_size(shown)
                .sense(egui::Sense::click()),
        );
        clicked = response.clicked();
    });

    // Clicking the picture plays and pauses, as in any player.
    if clicked {
        state.player.toggle_play();
    }
}

/// The timeline: keyframes, segments, and the playhead.
fn timeline(ui: &mut egui::Ui, state: &mut EditorState) {
    let height = 54.0;
    let width = ui.available_width();
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::click_and_drag());

    let painter = ui.painter();
    let duration = state.duration.max(0.001);
    let at = |seconds: f64| rect.min.x + (seconds / duration) as f32 * rect.width();

    painter.rect_filled(rect, egui::CornerRadius::same(theme::R_CONTROL), theme::CARD);

    // Keyframes, drawn faintly: these are the only places a cut can start.
    for &keyframe in &state.keyframes {
        let x = at(keyframe);
        painter.line_segment(
            [
                egui::pos2(x, rect.max.y - 9.0),
                egui::pos2(x, rect.max.y - 3.0),
            ],
            egui::Stroke::new(1.0, theme::BORDER),
        );
    }

    // Segments.
    let exported = state.exported_segments();
    for segment in &exported {
        let band = egui::Rect::from_min_max(
            egui::pos2(at(segment.start), rect.min.y + 4.0),
            egui::pos2(at(segment.end), rect.max.y - 12.0),
        );
        painter.rect_filled(band, egui::CornerRadius::same(4), theme::INDIGO_600);
    }

    // What was marked, when that is the part being removed, so both are visible.
    if state.mode == Mode::Remove {
        for segment in &state.segments {
            let band = egui::Rect::from_min_max(
                egui::pos2(at(segment.start), rect.min.y + 4.0),
                egui::pos2(at(segment.end), rect.max.y - 12.0),
            );
            painter.rect_filled(band, egui::CornerRadius::same(4), theme::BORDER);
        }
    }

    // An in-point still waiting for its out-point.
    if let Some(start) = state.pending_start {
        let x = at(start);
        painter.line_segment(
            [
                egui::pos2(x, rect.min.y + 2.0),
                egui::pos2(x, rect.max.y - 2.0),
            ],
            egui::Stroke::new(2.0, theme::INDIGO_200),
        );
        draw_handle(painter, egui::pos2(x, rect.min.y + 8.0), theme::INDIGO_200, true);
    }

    // Segment handles.
    for segment in &state.segments {
        draw_handle(
            painter,
            egui::pos2(at(segment.start), rect.min.y + 8.0),
            theme::INDIGO_300,
            true,
        );
        draw_handle(
            painter,
            egui::pos2(at(segment.end), rect.min.y + 8.0),
            theme::INDIGO_300,
            false,
        );
    }

    // Playhead.
    let playhead = at(state.player.position());
    painter.line_segment(
        [
            egui::pos2(playhead, rect.min.y),
            egui::pos2(playhead, rect.max.y),
        ],
        egui::Stroke::new(2.0, theme::TEXT),
    );

    // Scrubbing.
    if response.dragged() || response.clicked() {
        if let Some(pointer) = response.interact_pointer_pos() {
            let fraction = ((pointer.x - rect.min.x) / rect.width()).clamp(0.0, 1.0) as f64;
            state.player.seek(fraction * duration);
        }
    }
}

/// The pointing-hand markers LosslessCut uses for cut points.
fn draw_handle(painter: &egui::Painter, at: egui::Pos2, colour: egui::Color32, start: bool) {
    let direction = if start { 1.0 } else { -1.0 };
    painter.add(egui::Shape::convex_polygon(
        vec![
            egui::pos2(at.x, at.y - 7.0),
            egui::pos2(at.x + direction * 9.0, at.y - 7.0),
            egui::pos2(at.x, at.y + 3.0),
        ],
        colour,
        egui::Stroke::NONE,
    ));
}

fn transport(ui: &mut egui::Ui, state: &mut EditorState) {
    ui.horizontal(|ui| {
        ui.add_space(4.0);

        if panel::transport_button(ui, panel::Symbol::Start, "Back to the start").clicked() {
            state.player.seek(0.0);
        }
        if panel::transport_button(
            ui,
            panel::Symbol::PreviousFrame,
            "Previous frame (left arrow)",
        )
        .clicked()
        {
            state.player.step(-1.0, state.fps);
        }

        let play = if state.player.is_playing() {
            panel::Symbol::Pause
        } else {
            panel::Symbol::Play
        };
        if panel::transport_button(ui, play, "Play or pause (space)").clicked() {
            state.player.toggle_play();
        }

        if panel::transport_button(ui, panel::Symbol::NextFrame, "Next frame (right arrow)")
            .clicked()
        {
            state.player.step(1.0, state.fps);
        }
        if panel::transport_button(ui, panel::Symbol::End, "Jump to the end").clicked() {
            state.player.seek(state.duration);
        }

        ui.add_space(10.0);
        ui.label(
            egui::RichText::new(format!(
                "{} / {}",
                player::format_time(state.player.position()),
                player::format_time(state.duration)
            ))
            .monospace(),
        );

        ui.add_space(14.0);
        if panel::transport_button(ui, panel::Symbol::MarkIn, "Mark an in-point here (I)").clicked()
        {
            state.mark_start();
        }
        if panel::transport_button(ui, panel::Symbol::MarkOut, "Close the segment here (O)")
            .clicked()
        {
            state.mark_end();
        }
    });
}

fn segment_bar(ui: &mut egui::Ui, clip: &ClipEntry, state: &mut EditorState) -> Outcome {
    let mut outcome = Outcome::None;

    ui.horizontal(|ui| {
        ui.add_space(4.0);

        // What a mark means: keep what is inside it, or cut it out. Shown as
        // the two shapes the timeline itself draws, in the colours it uses, so
        // the button and its result are recognisably the same thing.
        let keep = state.mode == Mode::Keep;
        if panel::icon_button(
            ui,
            panel::Symbol::Keep,
            "Marks keep what is inside them",
            if keep {
                theme::INDIGO_400
            } else {
                theme::TEXT_DIM
            },
        )
        .clicked()
        {
            state.mode = Mode::Keep;
        }
        if panel::icon_button(
            ui,
            panel::Symbol::Cut,
            "Marks cut out what is inside them",
            if keep {
                theme::TEXT_DIM
            } else {
                theme::INDIGO_400
            },
        )
        .clicked()
        {
            state.mode = Mode::Remove;
        }

        ui.add_space(8.0);

        if panel::icon_button_enabled(
            ui,
            panel::Symbol::ClearAll,
            "Clear every mark",
            theme::TEXT_DIM,
            !state.segments.is_empty(),
        )
        .clicked()
        {
            state.segments.clear();
            state.pending_start = None;
            state.selected = None;
        }

        let selected = state
            .selected
            .is_some_and(|index| index < state.segments.len());
        if panel::icon_button_enabled(
            ui,
            panel::Symbol::Delete,
            "Delete the selected mark",
            theme::TEXT_DIM,
            selected,
        )
        .clicked()
        {
            if let Some(index) = state.selected {
                state.segments.remove(index);
                state.selected = None;
            }
        }

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.add_space(6.0);

            let exported = state.exported_segments();
            let ready = !exported.is_empty() && !state.output_name.trim().is_empty();

            if theme::button(ui, format!("{}  Export", theme::icon::EXPORT), theme::Kind::Primary, ready)
                .on_hover_text("Export the marked pieces to a new clip")
                .clicked()
            {
                let output = clip
                    .path
                    .with_file_name(format!("{}.mp4", state.output_name.trim()));
                if output == clip.path {
                    outcome = Outcome::Failed(
                        "Choose a different name; the source clip would be overwritten.".into(),
                    );
                } else {
                    match unravel_core::trim::export(&clip.path, &output, &exported, &state.keep_audio) {
                        Ok(info) => {
                            outcome = Outcome::Exported(format!(
                                "Exported {}, {:.2}s, {:.1} MB, copied without re-encoding",
                                output
                                    .file_name()
                                    .map(|n| n.to_string_lossy().into_owned())
                                    .unwrap_or_default(),
                                info.duration_secs,
                                info.bytes as f64 / 1_048_576.0
                            ));
                        }
                        Err(e) => outcome = Outcome::Failed(format!("Export failed: {e:#}")),
                    }
                }
            }

            ui.add(
                egui::TextEdit::singleline(&mut state.output_name)
                    .desired_width(170.0)
                    .hint_text("name"),
            );

            if panel::icon_button(
                ui,
                panel::Symbol::Folder,
                "Show this clip in its folder",
                theme::TEXT_DIM,
            )
            .clicked()
            {
                outcome = Outcome::Reveal;
            }
        });
    });

    ui.add_space(2.0);
    ui.horizontal(|ui| {
        ui.add_space(4.0);

        let summary = if state.segments.is_empty() {
            match state.pending_start {
                Some(start) => format!(
                    "In-point at {}, move the playhead and press Set end.",
                    player::format_time(start)
                ),
                None => "Nothing marked: the whole clip exports as it is.".to_string(),
            }
        } else {
            let exported = state.exported_segments();
            format!(
                "{} segment(s) marked - exporting {} piece(s), {:.2}s total",
                state.segments.len(),
                exported.len(),
                state.total_exported()
            )
        };

        ui.label(egui::RichText::new(summary).small().color(theme::TEXT_DIM));

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.add_space(6.0);
            for (name, keep) in state.audio_names.iter().zip(state.keep_audio.iter_mut()).rev() {
                let glyph = if name == "Microphone" {
                    theme::icon::MICROPHONE
                } else if name == "Music" {
                    theme::icon::MUSIC
                } else {
                    theme::icon::SPEAKER
                };
                if theme::chip(ui, glyph, name, *keep)
                    .on_hover_text("Keep or drop this track in the export")
                    .clicked()
                {
                    *keep = !*keep;
                }
            }
        });
    });

    outcome
}

fn keyboard_shortcuts(ui: &mut egui::Ui, state: &mut EditorState) {
    // Not while typing a filename.
    if ui.memory(|m| m.focused().is_some()) {
        return;
    }

    ui.input(|input| {
        if input.key_pressed(egui::Key::Space) {
            state.player.toggle_play();
        }
        if input.key_pressed(egui::Key::I) {
            state.pending_start = Some(state.player.position());
        }
        if input.key_pressed(egui::Key::O) {
            let end = state.player.position();
            let start = state.pending_start.take().unwrap_or(0.0);
            if (end - start).abs() >= 0.05 {
                state.segments.push(Segment::new(start, end));
                state.segments.sort_by(|a, b| {
                    a.start
                        .partial_cmp(&b.start)
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
            }
        }
        if input.key_pressed(egui::Key::ArrowLeft) {
            state.player.step(-1.0, state.fps);
        }
        if input.key_pressed(egui::Key::ArrowRight) {
            state.player.step(1.0, state.fps);
        }
    });
}
