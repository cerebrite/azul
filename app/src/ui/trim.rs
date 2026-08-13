//! The trim editor.
//!
//! Frames are decoded on demand as the scrubber moves. Decoding is done on the
//! interface thread, which is fine because seeking a keyframe and decoding one
//! frame is a couple of milliseconds, and it keeps the preview exactly in step
//! with the slider rather than trailing it.

use std::path::{Path, PathBuf};

use eframe::egui;
use rewind_core::preview::FrameDecoder;

use super::clips::{format_duration, ClipEntry};

/// What the editor wants the surrounding window to do.
pub enum Outcome {
    None,
    Exported(String),
    Failed(String),
    Play,
    Reveal,
}

#[derive(Default)]
pub struct TrimState {
    path: Option<PathBuf>,
    duration: f64,
    pub start: f64,
    pub end: f64,
    /// Where the scrubber is, which is what the preview shows.
    playhead: f64,
    decoder: Option<FrameDecoder>,
    texture: Option<egui::TextureHandle>,
    /// The playhead the current texture was decoded for, so a redraw does not
    /// decode the same frame again.
    texture_at: Option<f64>,
    decode_error: Option<String>,
    output_name: String,
    /// Where the cut would land, cached against the in/out points it was
    /// computed for. Working this out reopens and reparses the file, so doing
    /// it every repaint would read the whole sample table sixty times a second.
    snap: Option<(f64, f64, rewind_core::TrimPoints)>,
}

impl TrimState {
    pub fn for_clip(clip: &ClipEntry) -> Self {
        let duration = clip
            .details
            .as_ref()
            .map(|d| d.duration_secs)
            .unwrap_or(0.0);

        let stem = clip
            .path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "clip".into());

        Self {
            path: Some(clip.path.clone()),
            duration,
            start: 0.0,
            end: duration,
            playhead: 0.0,
            decoder: FrameDecoder::open(&clip.path).ok(),
            texture: None,
            texture_at: None,
            decode_error: None,
            output_name: format!("{stem}_trimmed"),
            snap: None,
        }
    }

    /// Where a cut at the current in/out points would land, recomputed only
    /// when those points actually move.
    fn snap_points(&mut self, path: &Path) -> Option<rewind_core::TrimPoints> {
        if let Some((start, end, points)) = &self.snap {
            if (*start - self.start).abs() < f64::EPSILON
                && (*end - self.end).abs() < f64::EPSILON
            {
                return Some(*points);
            }
        }

        let points = rewind_core::trim::preview(path, self.start, self.end).ok()?;
        self.snap = Some((self.start, self.end, points));
        Some(points)
    }

    fn matches(&self, path: &Path) -> bool {
        self.path.as_deref() == Some(path)
    }

    /// Decodes the frame under the playhead if the texture is stale.
    fn refresh_preview(&mut self, ctx: &egui::Context) {
        let needs_decode = match self.texture_at {
            // A sixtieth of a second is finer than any frame this will show, so
            // anything closer is already the right frame.
            Some(at) => (at - self.playhead).abs() > 1.0 / 60.0,
            None => true,
        };
        if !needs_decode {
            return;
        }

        let Some(decoder) = self.decoder.as_mut() else {
            return;
        };

        match decoder.frame_at(self.playhead) {
            Ok(frame) => {
                let image = egui::ColorImage::from_rgba_unmultiplied(
                    [frame.width as usize, frame.height as usize],
                    &frame.rgba,
                );
                self.texture = Some(ctx.load_texture(
                    "trim-preview",
                    image,
                    egui::TextureOptions::LINEAR,
                ));
                self.texture_at = Some(self.playhead);
                self.decode_error = None;
            }
            Err(e) => {
                self.decode_error = Some(format!("{e:#}"));
                self.texture_at = Some(self.playhead);
            }
        }
    }
}

pub fn show(ui: &mut egui::Ui, clip: &ClipEntry, state: &mut TrimState) -> Outcome {
    // Selecting a different clip in the list replaces the editor's subject.
    if !state.matches(&clip.path) {
        *state = TrimState::for_clip(clip);
    }

    let mut outcome = Outcome::None;

    ui.add_space(6.0);
    ui.heading(&clip.name);
    if let Some(details) = &clip.details {
        ui.small(format!(
            "{}×{} · {} frames · {} · {}",
            details.width,
            details.height,
            details.frames,
            clip.size_text(),
            if details.audio_tracks.is_empty() {
                "no audio".to_string()
            } else {
                details.audio_tracks.join(", ")
            }
        ));
    } else {
        ui.colored_label(
            egui::Color32::from_rgb(220, 160, 80),
            "This file could not be read. It may still be being written.",
        );
        return outcome;
    }

    ui.add_space(8.0);
    state.refresh_preview(ui.ctx());

    // Preview.
    let available = ui.available_size();
    let preview_height = (available.y * 0.5).clamp(180.0, 420.0);
    if let Some(texture) = &state.texture {
        let size = texture.size_vec2();
        let scale = (available.x / size.x).min(preview_height / size.y);
        ui.vertical_centered(|ui| {
            ui.add(egui::Image::new(texture).fit_to_exact_size(size * scale));
        });
    } else if let Some(error) = &state.decode_error {
        ui.colored_label(
            egui::Color32::from_rgb(220, 160, 80),
            format!("Preview unavailable: {error}"),
        );
    } else {
        ui.vertical_centered(|ui| {
            ui.add_space(preview_height / 2.0);
            ui.label("Decoding…");
            ui.add_space(preview_height / 2.0);
        });
    }

    ui.add_space(8.0);

    // Scrubber.
    ui.horizontal(|ui| {
        ui.label("Position");
        let response = ui.add(
            egui::Slider::new(&mut state.playhead, 0.0..=state.duration)
                .show_value(false)
                .clamping(egui::SliderClamping::Always),
        );
        if response.changed() {
            state.texture_at = state.texture_at.filter(|_| false);
        }
        ui.label(format_duration(state.playhead));
    });

    ui.add_space(4.0);

    // In and out points.
    let mut start = state.start;
    let mut end = state.end;

    ui.horizontal(|ui| {
        ui.label("Start   ");
        ui.add(
            egui::Slider::new(&mut start, 0.0..=state.duration)
                .show_value(false)
                .clamping(egui::SliderClamping::Always),
        );
        ui.label(format_duration(start));
        if ui.small_button("set to playhead").clicked() {
            start = state.playhead;
        }
    });

    ui.horizontal(|ui| {
        ui.label("End     ");
        ui.add(
            egui::Slider::new(&mut end, 0.0..=state.duration)
                .show_value(false)
                .clamping(egui::SliderClamping::Always),
        );
        ui.label(format_duration(end));
        if ui.small_button("set to playhead").clicked() {
            end = state.playhead;
        }
    });

    // Keep the two handles from crossing over each other.
    if start > end {
        if (start - state.start).abs() > f64::EPSILON {
            end = start;
        } else {
            start = end;
        }
    }
    state.start = start;
    state.end = end;

    ui.add_space(6.0);

    // Where the cut will actually land, which is not always what was asked for.
    let points = state.snap_points(&clip.path);
    match &points {
        Some(points) if points.lead_in_secs() > 0.001 => {
            ui.colored_label(
                egui::Color32::from_rgb(200, 170, 90),
                format!(
                    "Starts at {} — {:.2}s earlier than asked. Video can only begin at a keyframe; shorten the keyframe interval in Settings for tighter cuts.",
                    format_duration(points.actual_start_secs),
                    points.lead_in_secs()
                ),
            );
        }
        Some(points) => {
            ui.label(format!(
                "Selection: {} ({:.2}s)",
                format_duration(points.duration_secs()),
                points.duration_secs()
            ));
        }
        None => {}
    }

    ui.add_space(10.0);

    ui.horizontal(|ui| {
        ui.label("Save as");
        ui.add(egui::TextEdit::singleline(&mut state.output_name).desired_width(240.0));
        ui.label(".mp4");
    });

    ui.add_space(8.0);

    ui.horizontal(|ui| {
        let valid = state.end > state.start && !state.output_name.trim().is_empty();
        if ui
            .add_enabled(valid, egui::Button::new("Export trimmed clip"))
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
                match rewind_core::trim::trim(&clip.path, &output, state.start, state.end) {
                    Ok(info) => {
                        outcome = Outcome::Exported(format!(
                            "Exported {} ({:.2}s, {:.1} MB) — copied without re-encoding",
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

        if ui.button("Play").clicked() {
            outcome = Outcome::Play;
        }
        if ui.button("Show in folder").clicked() {
            outcome = Outcome::Reveal;
        }
    });

    ui.add_space(6.0);
    ui.small("Trimming copies the existing frames, so there is no quality loss and no encoding time.");

    outcome
}
