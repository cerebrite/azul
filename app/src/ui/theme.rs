//! Visual style.
//!
//! egui's stock dark theme runs its text and its backgrounds close together,
//! which reads as washed out. Everything here pushes the two apart: text is
//! near-white, secondary text stays legible rather than fading into the panel,
//! and the surfaces step in clear increments so controls look like controls.

use eframe::egui::{self, Color32, CornerRadius, FontFamily, FontId, Stroke, TextStyle};

/// Deepest surface, behind everything.
const BACKDROP: Color32 = Color32::from_rgb(0x14, 0x16, 0x1A);
/// Panels and the central area.
const SURFACE: Color32 = Color32::from_rgb(0x1A, 0x1D, 0x22);
/// Controls at rest.
pub const CONTROL: Color32 = Color32::from_rgb(0x25, 0x29, 0x30);
/// Controls under the pointer.
pub const CONTROL_HOVER: Color32 = Color32::from_rgb(0x31, 0x36, 0x3F);
/// Controls being pressed, and the fill behind a selection.
pub const CONTROL_ACTIVE: Color32 = Color32::from_rgb(0x3C, 0x42, 0x4D);

/// Primary text. Deliberately close to white: this is the single biggest
/// difference between a readable dark interface and a murky one.
const TEXT: Color32 = Color32::from_rgb(0xEC, 0xEF, 0xF2);
/// Secondary text. Still comfortably readable, unlike egui's default weak
/// colour, because it carries the explanations next to each setting.
const TEXT_DIM: Color32 = Color32::from_rgb(0xA8, 0xB0, 0xBB);

const ACCENT: Color32 = Color32::from_rgb(0x4D, 0x9F, 0xF5);
const ACCENT_DIM: Color32 = Color32::from_rgb(0x2E, 0x5C, 0x8F);
/// Fill for a control that is armed and waiting for input.
pub const ACCENT_FILL: Color32 = ACCENT_DIM;

/// Colours the hand-drawn panel rows use directly, since they paint rather than
/// going through widgets.
pub const TEXT_PRIMARY: Color32 = TEXT;
pub const TEXT_SECONDARY: Color32 = TEXT_DIM;
pub const ROW_HOVER: Color32 = Color32::from_rgb(0x24, 0x28, 0x2F);
pub const DIVIDER: Color32 = Color32::from_rgb(0x2C, 0x31, 0x38);
/// Background behind the header strip at the top of the panel.
pub const HEADER: Color32 = Color32::from_rgb(0x22, 0x25, 0x2B);

/// Editor timeline.
pub const TIMELINE_BG: Color32 = Color32::from_rgb(0x11, 0x13, 0x17);
/// Keyframe ticks: faint, because they are guidance rather than content, but
/// visible, because they are the only places a cut can land.
pub const TIMELINE_KEYFRAME: Color32 = Color32::from_rgb(0x4A, 0x53, 0x60);
pub const SEGMENT_KEEP: Color32 = Color32::from_rgb(0x2C, 0x6E, 0x49);
/// The same two colours lifted for use on a dark control, where the timeline's
/// fills are too dim to read as an icon.
pub const SEGMENT_KEEP_ON: Color32 = Color32::from_rgb(0x5F, 0xC9, 0x8E);
pub const SEGMENT_REMOVE_ON: Color32 = Color32::from_rgb(0xE0, 0x77, 0x77);
pub const SEGMENT_REMOVE: Color32 = Color32::from_rgb(0x7A, 0x33, 0x33);
pub const PLAYHEAD: Color32 = Color32::from_rgb(0xF5, 0xC2, 0x4D);

pub const GOOD: Color32 = Color32::from_rgb(0x63, 0xC9, 0x86);
pub const WARN: Color32 = Color32::from_rgb(0xE0, 0xB0, 0x50);
pub const BAD: Color32 = Color32::from_rgb(0xE8, 0x6B, 0x6B);
/// Used for the explanatory line under a setting.
pub const HINT: Color32 = TEXT_DIM;
/// Sits behind [`WARN`] text so a caution reads as a panel, not a stray line.
pub const WARN_BACKDROP: Color32 = Color32::from_rgb(0x2E, 0x26, 0x14);

pub fn apply(ctx: &egui::Context) {
    let mut style = (*ctx.style()).clone();

    style.text_styles = [
        (
            TextStyle::Heading,
            FontId::new(19.0, FontFamily::Proportional),
        ),
        (TextStyle::Body, FontId::new(14.5, FontFamily::Proportional)),
        (
            TextStyle::Button,
            FontId::new(14.5, FontFamily::Proportional),
        ),
        // Hints are only a little smaller than body text; shrinking them
        // further is what makes them unreadable.
        (
            TextStyle::Small,
            FontId::new(12.5, FontFamily::Proportional),
        ),
        (
            TextStyle::Monospace,
            FontId::new(13.5, FontFamily::Monospace),
        ),
    ]
    .into();

    style.spacing.item_spacing = egui::vec2(9.0, 7.0);
    style.spacing.button_padding = egui::vec2(11.0, 6.0);
    style.spacing.slider_width = 190.0;
    style.spacing.indent = 20.0;

    let visuals = &mut style.visuals;
    visuals.dark_mode = true;
    visuals.panel_fill = SURFACE;
    visuals.window_fill = SURFACE;
    visuals.extreme_bg_color = BACKDROP;
    visuals.faint_bg_color = Color32::from_rgb(0x1F, 0x23, 0x29);
    visuals.override_text_color = Some(TEXT);
    visuals.hyperlink_color = ACCENT;
    visuals.selection.bg_fill = ACCENT_DIM;
    visuals.selection.stroke = Stroke::new(1.0, TEXT);
    visuals.window_stroke = Stroke::new(1.0, Color32::from_rgb(0x2C, 0x31, 0x38));

    let rounding = CornerRadius::same(5);

    visuals.widgets.noninteractive.bg_fill = SURFACE;
    visuals.widgets.noninteractive.weak_bg_fill = SURFACE;
    visuals.widgets.noninteractive.bg_stroke =
        Stroke::new(1.0, Color32::from_rgb(0x2C, 0x31, 0x38));
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT_DIM);
    visuals.widgets.noninteractive.corner_radius = rounding;

    visuals.widgets.inactive.bg_fill = CONTROL;
    visuals.widgets.inactive.weak_bg_fill = CONTROL;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, Color32::from_rgb(0x36, 0x3C, 0x45));
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, TEXT);
    visuals.widgets.inactive.corner_radius = rounding;

    visuals.widgets.hovered.bg_fill = CONTROL_HOVER;
    visuals.widgets.hovered.weak_bg_fill = CONTROL_HOVER;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, ACCENT);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.5, TEXT);
    visuals.widgets.hovered.corner_radius = rounding;

    visuals.widgets.active.bg_fill = CONTROL_ACTIVE;
    visuals.widgets.active.weak_bg_fill = CONTROL_ACTIVE;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0, ACCENT);
    visuals.widgets.active.fg_stroke = Stroke::new(1.5, Color32::WHITE);
    visuals.widgets.active.corner_radius = rounding;

    visuals.widgets.open.bg_fill = CONTROL_HOVER;
    visuals.widgets.open.weak_bg_fill = CONTROL_HOVER;
    visuals.widgets.open.fg_stroke = Stroke::new(1.0, TEXT);
    visuals.widgets.open.corner_radius = rounding;

    ctx.set_style(style);
}

/// A line of explanatory text under a control.
///
/// Goes through one helper so the colour is consistent, and so it is never the
/// near-invisible default.
pub fn hint(ui: &mut egui::Ui, text: impl Into<String>) {
    ui.add_space(1.0);
    ui.label(egui::RichText::new(text).small().color(HINT));
    ui.add_space(3.0);
}

/// A hint that carries a real consequence, so it reads as a caution rather
/// than as more explanatory text.
///
/// Separate from [`hint`] purely because the eye needs to catch it. A setting
/// that quietly breaks playback deserves more than grey small print.
pub fn warning(ui: &mut egui::Ui, text: impl Into<String>) {
    ui.add_space(2.0);
    egui::Frame::new()
        .fill(WARN_BACKDROP)
        .stroke(Stroke::new(1.0, WARN))
        .corner_radius(egui::CornerRadius::same(4))
        .inner_margin(egui::Margin::symmetric(8, 6))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text).small().color(WARN));
        });
    ui.add_space(3.0);
}

/// A section heading with breathing room above it.
pub fn section(ui: &mut egui::Ui, title: &str) {
    ui.add_space(6.0);
    ui.label(egui::RichText::new(title).heading().color(TEXT).strong());
    ui.add_space(4.0);
}
