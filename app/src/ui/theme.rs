use std::sync::Arc;

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, RichText, Stroke,
    TextStyle,
};

pub const INDIGO_50: Color32 = Color32::from_rgb(0xF4, 0xF7, 0xFF);
pub const INDIGO_100: Color32 = Color32::from_rgb(0xE4, 0xEB, 0xFE);
pub const INDIGO_200: Color32 = Color32::from_rgb(0xC9, 0xD6, 0xFE);
pub const INDIGO_300: Color32 = Color32::from_rgb(0xA5, 0xBB, 0xFF);
pub const INDIGO_400: Color32 = Color32::from_rgb(0x7E, 0x9A, 0xFF);
pub const INDIGO_500: Color32 = Color32::from_rgb(0x5B, 0x78, 0xFA);
pub const INDIGO_600: Color32 = Color32::from_rgb(0x3A, 0x4F, 0xD1);
pub const INDIGO_700: Color32 = Color32::from_rgb(0x32, 0x45, 0xAC);
pub const INDIGO_800: Color32 = Color32::from_rgb(0x20, 0x2E, 0x84);
pub const INDIGO_900: Color32 = Color32::from_rgb(0x10, 0x17, 0x5F);

pub const BG: Color32 = Color32::from_rgb(0x0D, 0x0E, 0x12);
pub const BAR: Color32 = Color32::from_rgb(0x11, 0x12, 0x18);
pub const CARD: Color32 = Color32::from_rgb(0x18, 0x1A, 0x22);
pub const BORDER: Color32 = Color32::from_rgb(0x27, 0x2A, 0x35);
pub const CONTROL: Color32 = BORDER;
pub const CONTROL_HOVER: Color32 = INDIGO_900;
pub const TEXT: Color32 = INDIGO_50;
pub const TEXT_DIM: Color32 = Color32::from_rgb(0x91, 0x96, 0xAA);
pub const PRIMARY: Color32 = INDIGO_600;
pub const PRIMARY_HOVER: Color32 = INDIGO_500;

pub const R_SMALL: u8 = 6;
pub const R_CONTROL: u8 = 8;
pub const R_CARD: u8 = 12;

pub fn icons() -> FontFamily {
    FontFamily::Name("icons".into())
}

pub fn icons_fill() -> FontFamily {
    FontFamily::Name("icons-fill".into())
}

pub fn semibold() -> FontFamily {
    FontFamily::Name("semibold".into())
}

pub mod icon {
    pub const X: &str = "\u{e4f6}";
    pub const RECORD: &str = "\u{e3ee}";
    pub const STOP: &str = "\u{e46c}";
    pub const PLAY: &str = "\u{e3d0}";
    pub const PAUSE: &str = "\u{e39e}";
    pub const SKIP_BACK: &str = "\u{e5a4}";
    pub const SKIP_FORWARD: &str = "\u{e5a6}";
    pub const CARET_LEFT: &str = "\u{e138}";
    pub const CARET_RIGHT: &str = "\u{e13a}";
    pub const SCISSORS: &str = "\u{eae0}";
    pub const TRASH: &str = "\u{e4a6}";
    pub const FOLDER_OPEN: &str = "\u{e256}";
    pub const EXPORT: &str = "\u{eaf0}";
    pub const DOWNLOAD: &str = "\u{e20c}";
    pub const MICROPHONE: &str = "\u{e326}";
    pub const MICROPHONE_SLASH: &str = "\u{e328}";
    pub const SPEAKER: &str = "\u{e44a}";
    pub const SPEAKER_SLASH: &str = "\u{e45a}";
    pub const MUSIC: &str = "\u{e340}";
    pub const FILM: &str = "\u{e792}";
    pub const CHECK: &str = "\u{e182}";
    pub const ERASER: &str = "\u{e21e}";
    pub const ARROW_LEFT: &str = "\u{e058}";
    pub const REFRESH: &str = "\u{e094}";
    pub const GAME: &str = "\u{e26e}";
}

fn fonts() -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    let mut add = |name: &str, data: FontData| {
        fonts.font_data.insert(name.into(), Arc::new(data));
    };
    let regular = std::fs::read(r"C:\Windows\Fonts\segoeui.ttf").ok();
    let bold = std::fs::read(r"C:\Windows\Fonts\seguisb.ttf").ok();
    let has_regular = regular.is_some();
    let has_bold = bold.is_some();
    if let Some(bytes) = regular {
        add("segoe", FontData::from_owned(bytes));
    }
    if let Some(bytes) = bold {
        add("segoe-semibold", FontData::from_owned(bytes));
    }
    add(
        "phosphor",
        FontData::from_static(include_bytes!("../../assets/Phosphor.ttf")),
    );
    add(
        "phosphor-fill",
        FontData::from_static(include_bytes!("../../assets/Phosphor-Fill.ttf")),
    );

    let proportional = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let mut body = proportional.clone();
    if has_regular {
        body.insert(0, "segoe".into());
    }
    body.push("phosphor".into());
    let mut strong = body.clone();
    if has_bold {
        strong.insert(0, "segoe-semibold".into());
    }

    fonts.families.insert(FontFamily::Proportional, body);
    fonts.families.insert(semibold(), strong);
    fonts.families.insert(icons(), vec!["phosphor".into()]);
    fonts.families.insert(icons_fill(), vec!["phosphor-fill".into()]);
    fonts
}

pub fn apply(ctx: &egui::Context) {
    ctx.set_fonts(fonts());

    let mut style = (*ctx.style()).clone();
    style.text_styles = [
        (TextStyle::Heading, FontId::new(20.0, semibold())),
        (TextStyle::Body, FontId::new(14.0, FontFamily::Proportional)),
        (TextStyle::Button, FontId::new(14.0, FontFamily::Proportional)),
        (TextStyle::Small, FontId::new(12.5, FontFamily::Proportional)),
        (TextStyle::Monospace, FontId::new(13.0, FontFamily::Monospace)),
    ]
    .into();

    style.spacing.item_spacing = egui::vec2(10.0, 10.0);
    style.spacing.button_padding = egui::vec2(12.0, 7.0);
    style.spacing.slider_width = 220.0;
    style.spacing.interact_size.y = 28.0;
    style.spacing.combo_width = 260.0;

    let v = &mut style.visuals;
    v.dark_mode = true;
    v.panel_fill = BG;
    v.window_fill = CARD;
    v.extreme_bg_color = BG;
    v.faint_bg_color = CARD;
    v.code_bg_color = CONTROL;
    v.override_text_color = Some(TEXT);
    v.hyperlink_color = INDIGO_400;
    v.selection.bg_fill = PRIMARY;
    v.selection.stroke = Stroke::new(1.0, TEXT);
    v.slider_trailing_fill = true;
    v.window_stroke = Stroke::new(1.0, BORDER);
    v.window_corner_radius = CornerRadius::same(R_CARD);
    v.menu_corner_radius = CornerRadius::same(R_CONTROL);
    v.window_shadow = egui::Shadow::NONE;
    v.popup_shadow = egui::Shadow::NONE;
    v.text_cursor.stroke = Stroke::new(2.0, INDIGO_400);

    let r = CornerRadius::same(R_SMALL);
    let w = &mut v.widgets;
    w.noninteractive.bg_fill = CARD;
    w.noninteractive.weak_bg_fill = CARD;
    w.noninteractive.bg_stroke = Stroke::new(1.0, BORDER);
    w.noninteractive.fg_stroke = Stroke::new(1.0, TEXT_DIM);
    w.noninteractive.corner_radius = r;

    w.inactive.bg_fill = CONTROL;
    w.inactive.weak_bg_fill = CONTROL;
    w.inactive.bg_stroke = Stroke::NONE;
    w.inactive.fg_stroke = Stroke::new(1.5, TEXT);
    w.inactive.corner_radius = r;

    w.hovered.bg_fill = CONTROL_HOVER;
    w.hovered.weak_bg_fill = CONTROL_HOVER;
    w.hovered.bg_stroke = Stroke::new(1.0, INDIGO_500);
    w.hovered.fg_stroke = Stroke::new(1.5, TEXT);
    w.hovered.corner_radius = r;
    w.hovered.expansion = 0.0;

    w.active.bg_fill = INDIGO_700;
    w.active.weak_bg_fill = INDIGO_700;
    w.active.bg_stroke = Stroke::new(1.0, INDIGO_400);
    w.active.fg_stroke = Stroke::new(1.5, TEXT);
    w.active.corner_radius = r;
    w.active.expansion = 0.0;

    w.open.bg_fill = CONTROL_HOVER;
    w.open.weak_bg_fill = CONTROL_HOVER;
    w.open.bg_stroke = Stroke::new(1.0, INDIGO_500);
    w.open.fg_stroke = Stroke::new(1.5, TEXT);
    w.open.corner_radius = r;

    ctx.set_style(style);
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Primary,
    Secondary,
    Ghost,
}

pub fn button(ui: &mut egui::Ui, text: impl Into<String>, kind: Kind, enabled: bool) -> egui::Response {
    let galley = egui::WidgetText::from(RichText::new(text.into()).font(FontId::new(14.0, semibold())))
        .into_galley(ui, Some(egui::TextWrapMode::Extend), f32::INFINITY, TextStyle::Button);
    let size = egui::vec2(galley.size().x + 32.0, 36.0);
    let sense = if enabled { egui::Sense::click() } else { egui::Sense::hover() };
    let (rect, response) = ui.allocate_exact_size(size, sense);

    let hovered = enabled && response.hovered();
    let (fill, text_colour) = match kind {
        Kind::Primary => (if hovered { PRIMARY_HOVER } else { PRIMARY }, TEXT),
        Kind::Secondary => (if hovered { CONTROL_HOVER } else { CONTROL }, TEXT),
        Kind::Ghost => (if hovered { CONTROL } else { Color32::TRANSPARENT }, if hovered { TEXT } else { TEXT_DIM }),
    };
    let (fill, text_colour) = if enabled {
        (fill, text_colour)
    } else {
        (if kind == Kind::Ghost { Color32::TRANSPARENT } else { CARD }, TEXT_DIM)
    };

    let offset = if enabled && response.is_pointer_button_down_on() { 1.0 } else { 0.0 };
    let rect = rect.translate(egui::vec2(0.0, offset));
    ui.painter().rect_filled(rect, CornerRadius::same(R_CONTROL), fill);
    ui.painter().galley(rect.center() - galley.size() / 2.0, galley, text_colour);

    if enabled {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    }
}

pub fn icon_button(ui: &mut egui::Ui, glyph: &str, tooltip: &str, colour: Color32, enabled: bool) -> egui::Response {
    let sense = if enabled { egui::Sense::click() } else { egui::Sense::hover() };
    let (rect, response) = ui.allocate_exact_size(egui::vec2(34.0, 34.0), sense);
    if enabled && response.hovered() {
        ui.painter().rect_filled(rect, CornerRadius::same(R_CONTROL), CONTROL_HOVER);
    }
    let colour = if enabled { colour } else { TEXT_DIM };
    ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, glyph, FontId::new(18.0, icons()), colour);
    response.on_hover_text(tooltip)
}

pub fn chip(ui: &mut egui::Ui, glyph: &str, label: &str, on: bool) -> egui::Response {
    let galley = egui::WidgetText::from(RichText::new(label).size(13.0))
        .into_galley(ui, Some(egui::TextWrapMode::Extend), f32::INFINITY, TextStyle::Body);
    let size = egui::vec2(galley.size().x + 50.0, 34.0);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    let hovered = response.hovered();
    let (fill, stroke, colour) = if on {
        (INDIGO_900, if hovered { INDIGO_400 } else { INDIGO_800 }, INDIGO_200)
    } else {
        (BAR, if hovered { INDIGO_500 } else { BORDER }, TEXT_DIM)
    };
    ui.painter().rect(rect, CornerRadius::same(255), fill, Stroke::new(1.0, stroke), egui::StrokeKind::Inside);
    ui.painter().text(
        egui::pos2(rect.min.x + 22.0, rect.center().y),
        egui::Align2::CENTER_CENTER,
        glyph,
        FontId::new(16.0, icons()),
        colour,
    );
    ui.painter().galley(
        egui::pos2(rect.min.x + 36.0, rect.center().y - galley.size().y / 2.0),
        galley,
        colour,
    );
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub fn toggle(ui: &mut egui::Ui, on: &mut bool) -> egui::Response {
    let size = egui::vec2(40.0, 22.0);
    let (rect, mut response) = ui.allocate_exact_size(size, egui::Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    let t = ui.ctx().animate_bool_responsive(response.id, *on);
    let fill = egui::Color32::from_rgb(
        lerp(BORDER.r(), PRIMARY.r(), t),
        lerp(BORDER.g(), PRIMARY.g(), t),
        lerp(BORDER.b(), PRIMARY.b(), t),
    );
    ui.painter().rect_filled(rect, CornerRadius::same(255), fill);
    let x = egui::lerp((rect.left() + 11.0)..=(rect.right() - 11.0), t);
    ui.painter().circle_filled(egui::pos2(x, rect.center().y), 8.0, TEXT);
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn lerp(a: u8, b: u8, t: f32) -> u8 {
    (a as f32 + (b as f32 - a as f32) * t) as u8
}

pub fn card<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    egui::Frame::new()
        .fill(CARD)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(R_CARD))
        .inner_margin(egui::Margin::same(20))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

pub fn title(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text).font(FontId::new(size, semibold())).color(TEXT)
}

pub fn hint(ui: &mut egui::Ui, text: impl Into<String>) {
    ui.label(RichText::new(text).size(12.5).color(TEXT_DIM));
}

pub fn warning(ui: &mut egui::Ui, text: impl Into<String>) {
    egui::Frame::new()
        .fill(INDIGO_900)
        .stroke(Stroke::new(1.0, INDIGO_800))
        .corner_radius(CornerRadius::same(R_CONTROL))
        .inner_margin(egui::Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(12.5).color(INDIGO_100));
        });
}

pub fn section(ui: &mut egui::Ui, text: &str) {
    ui.label(title(text, 16.0));
    ui.add_space(2.0);
}
