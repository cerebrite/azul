use eframe::egui;

use super::theme::{self, icon};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Symbol {
    Play,
    Pause,
    Start,
    End,
    PreviousFrame,
    NextFrame,
    MarkIn,
    MarkOut,
    Keep,
    Cut,
    ClearAll,
    Delete,
    Folder,
}

impl Symbol {
    fn glyph(self) -> &'static str {
        match self {
            Symbol::Play => icon::PLAY,
            Symbol::Pause => icon::PAUSE,
            Symbol::Start => icon::SKIP_BACK,
            Symbol::End => icon::SKIP_FORWARD,
            Symbol::PreviousFrame => icon::CARET_LEFT,
            Symbol::NextFrame => icon::CARET_RIGHT,
            Symbol::MarkIn => "[",
            Symbol::MarkOut => "]",
            Symbol::Keep => icon::CHECK,
            Symbol::Cut => icon::SCISSORS,
            Symbol::ClearAll => icon::ERASER,
            Symbol::Delete => icon::TRASH,
            Symbol::Folder => icon::FOLDER_OPEN,
        }
    }

    fn font(self) -> egui::FontId {
        match self {
            Symbol::MarkIn | Symbol::MarkOut => egui::FontId::new(20.0, theme::semibold()),
            Symbol::Play | Symbol::Pause => egui::FontId::new(20.0, theme::icons_fill()),
            _ => egui::FontId::new(18.0, theme::icons()),
        }
    }
}

pub fn transport_button(ui: &mut egui::Ui, symbol: Symbol, tooltip: &str) -> egui::Response {
    let main = matches!(symbol, Symbol::Play | Symbol::Pause);
    let size = if main {
        egui::vec2(48.0, 40.0)
    } else {
        egui::vec2(40.0, 40.0)
    };
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    let hovered = response.hovered();
    let fill = match (main, hovered) {
        (true, false) => theme::PRIMARY,
        (true, true) => theme::PRIMARY_HOVER,
        (false, false) => theme::CARD,
        (false, true) => theme::CONTROL_HOVER,
    };
    ui.painter()
        .rect_filled(rect, egui::CornerRadius::same(theme::R_CONTROL), fill);
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        symbol.glyph(),
        symbol.font(),
        theme::TEXT,
    );
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(tooltip)
}

pub fn icon_button(
    ui: &mut egui::Ui,
    symbol: Symbol,
    tooltip: &str,
    tint: egui::Color32,
) -> egui::Response {
    icon_button_enabled(ui, symbol, tooltip, tint, true)
}

pub fn icon_button_enabled(
    ui: &mut egui::Ui,
    symbol: Symbol,
    tooltip: &str,
    tint: egui::Color32,
    enabled: bool,
) -> egui::Response {
    theme::icon_button(ui, symbol.glyph(), tooltip, tint, enabled)
}
