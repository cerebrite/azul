//! The main panel: a single vertical list of what you can do right now.
//!
//! Modelled on the overlay in NVIDIA's tool, because that shape is right for
//! something opened mid-game, every action is one glance and one click away,
//! with its current state written underneath it, rather than filed behind tabs.

use eframe::egui;

use super::theme;

/// Draws one row: an icon, a title, the current state underneath, and an
/// optional control on the right.
///
/// Returns the response for the row itself so the caller can treat the whole
/// strip as a click target.
pub fn row(
    ui: &mut egui::Ui,
    icon: Icon,
    title: &str,
    subtitle: &str,
    trailing: Trailing,
) -> egui::Response {
    let height = 58.0;
    let width = ui.available_width();
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::click());

    let hovered = response.hovered();
    if hovered {
        ui.painter().rect_filled(
            rect,
            egui::CornerRadius::same(6),
            theme::ROW_HOVER,
        );
    }

    let painter = ui.painter();
    let icon_centre = egui::pos2(rect.min.x + 26.0, rect.center().y);
    draw_icon(painter, icon, icon_centre, theme::TEXT_PRIMARY);

    let text_left = rect.min.x + 54.0;
    painter.text(
        egui::pos2(text_left, rect.center().y - 10.0),
        egui::Align2::LEFT_CENTER,
        title,
        egui::FontId::new(15.0, egui::FontFamily::Proportional),
        theme::TEXT_PRIMARY,
    );
    painter.text(
        egui::pos2(text_left, rect.center().y + 11.0),
        egui::Align2::LEFT_CENTER,
        subtitle,
        egui::FontId::new(12.5, egui::FontFamily::Proportional),
        theme::TEXT_SECONDARY,
    );

    match trailing {
        Trailing::None => {}
        Trailing::Chevron => {
            draw_chevron(painter, egui::pos2(rect.max.x - 22.0, rect.center().y));
        }
        Trailing::State { text, on } => {
            let colour = if on { theme::GOOD } else { theme::TEXT_SECONDARY };
            painter.text(
                egui::pos2(rect.max.x - 20.0, rect.center().y),
                egui::Align2::RIGHT_CENTER,
                text,
                egui::FontId::new(14.0, egui::FontFamily::Proportional),
                colour,
            );
        }
    }

    response
}

pub enum Trailing<'a> {
    None,
    Chevron,
    State { text: &'a str, on: bool },
}

/// A separator between groups of rows.
pub fn divider(ui: &mut egui::Ui) {
    ui.add_space(6.0);
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 1.0), egui::Sense::hover());
    ui.painter().rect_filled(
        egui::Rect::from_min_size(
            egui::pos2(rect.min.x, rect.min.y),
            egui::vec2(rect.width(), 1.0),
        ),
        egui::CornerRadius::ZERO,
        theme::DIVIDER,
    );
    ui.add_space(6.0);
}

/// The icons used down the left of the list.
///
/// Drawn rather than loaded so the binary stays self-contained and the icons
/// scale with the interface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    Gallery,
    Record,
    Replay,
    Microphone,
    Settings,
    Statistics,
    Quit,
}

fn draw_icon(painter: &egui::Painter, icon: Icon, centre: egui::Pos2, colour: egui::Color32) {
    let stroke = egui::Stroke::new(1.6, colour);
    let r = 9.0;

    match icon {
        Icon::Gallery => {
            let rect = egui::Rect::from_center_size(centre, egui::vec2(r * 2.0, r * 1.6));
            painter.rect_stroke(rect, egui::CornerRadius::same(2), stroke, egui::StrokeKind::Inside);
            // A horizon line and a sun, the conventional picture glyph.
            painter.line_segment(
                [
                    egui::pos2(rect.min.x + 2.0, rect.max.y - 4.0),
                    egui::pos2(rect.min.x + 7.0, rect.max.y - 9.0),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(rect.min.x + 7.0, rect.max.y - 9.0),
                    egui::pos2(rect.max.x - 3.0, rect.max.y - 3.0),
                ],
                stroke,
            );
            painter.circle_filled(
                egui::pos2(rect.max.x - 5.0, rect.min.y + 5.0),
                1.8,
                colour,
            );
        }
        Icon::Record => {
            painter.circle_stroke(centre, r, stroke);
            painter.circle_filled(centre, 4.0, colour);
        }
        Icon::Replay => {
            painter.circle_stroke(centre, r, stroke);
            // Two left-pointing triangles, as on a rewind button.
            for offset in [-3.0f32, 1.5] {
                painter.add(egui::Shape::convex_polygon(
                    vec![
                        egui::pos2(centre.x + offset - 3.5, centre.y),
                        egui::pos2(centre.x + offset + 1.5, centre.y - 4.0),
                        egui::pos2(centre.x + offset + 1.5, centre.y + 4.0),
                    ],
                    colour,
                    egui::Stroke::NONE,
                ));
            }
        }
        Icon::Microphone => {
            let body = egui::Rect::from_center_size(
                centre - egui::vec2(0.0, 2.0),
                egui::vec2(7.0, 11.0),
            );
            painter.rect_stroke(body, egui::CornerRadius::same(4), stroke, egui::StrokeKind::Inside);
            painter.line_segment(
                [
                    egui::pos2(centre.x, centre.y + 6.0),
                    egui::pos2(centre.x, centre.y + 9.0),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(centre.x - 4.0, centre.y + 9.0),
                    egui::pos2(centre.x + 4.0, centre.y + 9.0),
                ],
                stroke,
            );
        }
        Icon::Settings => {
            painter.circle_stroke(centre, 4.5, stroke);
            // Four spokes, enough to read as a cog at this size.
            for step in 0..4 {
                let angle = std::f32::consts::FRAC_PI_4 + step as f32 * std::f32::consts::FRAC_PI_2;
                let (sin, cos) = angle.sin_cos();
                painter.line_segment(
                    [
                        egui::pos2(centre.x + cos * 6.0, centre.y + sin * 6.0),
                        egui::pos2(centre.x + cos * 9.5, centre.y + sin * 9.5),
                    ],
                    stroke,
                );
            }
        }
        Icon::Quit => {
            // A power symbol: a broken ring with a stem through the gap.
            painter.circle_stroke(centre + egui::vec2(0.0, 1.0), 7.0, stroke);
            painter.line_segment(
                [
                    egui::pos2(centre.x, centre.y - 8.0),
                    egui::pos2(centre.x, centre.y - 0.5),
                ],
                egui::Stroke::new(2.4, colour),
            );
        }
        Icon::Statistics => {
            for (index, height) in [5.0f32, 9.0, 13.0].into_iter().enumerate() {
                let x = centre.x - 6.0 + index as f32 * 6.0;
                painter.line_segment(
                    [
                        egui::pos2(x, centre.y + 7.0),
                        egui::pos2(x, centre.y + 7.0 - height),
                    ],
                    egui::Stroke::new(2.4, colour),
                );
            }
        }
    }
}

/// A transport button whose symbol is drawn rather than typed.
///
/// The obvious glyphs for these are not in the default font, and a missing
/// glyph renders as a box, so they are drawn instead.
pub fn transport_button(ui: &mut egui::Ui, symbol: Symbol, tooltip: &str) -> egui::Response {
    let size = match symbol {
        Symbol::Play | Symbol::Pause => egui::vec2(54.0, 30.0),
        _ => egui::vec2(38.0, 30.0),
    };
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());

    let fill = if response.is_pointer_button_down_on() {
        theme::CONTROL_ACTIVE
    } else if response.hovered() {
        theme::CONTROL_HOVER
    } else {
        theme::CONTROL
    };
    ui.painter()
        .rect_filled(rect, egui::CornerRadius::same(5), fill);

    draw_symbol(ui.painter(), symbol, rect.center(), theme::TEXT_PRIMARY);

    response.on_hover_text(tooltip)
}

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
}

fn draw_symbol(painter: &egui::Painter, symbol: Symbol, centre: egui::Pos2, colour: egui::Color32) {
    let triangle = |painter: &egui::Painter, at: egui::Pos2, facing_right: bool, size: f32| {
        let direction = if facing_right { 1.0 } else { -1.0 };
        painter.add(egui::Shape::convex_polygon(
            vec![
                egui::pos2(at.x + direction * size, at.y),
                egui::pos2(at.x - direction * size * 0.7, at.y - size),
                egui::pos2(at.x - direction * size * 0.7, at.y + size),
            ],
            colour,
            egui::Stroke::NONE,
        ));
    };
    let bar = |painter: &egui::Painter, x: f32, height: f32| {
        painter.line_segment(
            [
                egui::pos2(x, centre.y - height),
                egui::pos2(x, centre.y + height),
            ],
            egui::Stroke::new(2.4, colour),
        );
    };

    match symbol {
        Symbol::Play => triangle(painter, centre, true, 7.0),
        Symbol::Pause => {
            bar(painter, centre.x - 3.5, 7.0);
            bar(painter, centre.x + 3.5, 7.0);
        }
        Symbol::Start => {
            bar(painter, centre.x - 6.0, 6.0);
            triangle(painter, egui::pos2(centre.x + 2.0, centre.y), false, 6.0);
        }
        Symbol::End => {
            triangle(painter, egui::pos2(centre.x - 2.0, centre.y), true, 6.0);
            bar(painter, centre.x + 6.0, 6.0);
        }
        Symbol::PreviousFrame => triangle(painter, centre, false, 6.0),
        Symbol::NextFrame => triangle(painter, centre, true, 6.0),
        // The cut markers echo the handles on the timeline, so the button and
        // the mark it leaves read as the same thing.
        Symbol::MarkIn => {
            bar(painter, centre.x - 5.0, 7.0);
            triangle(painter, egui::pos2(centre.x + 3.0, centre.y), true, 5.0);
        }
        Symbol::MarkOut => {
            triangle(painter, egui::pos2(centre.x - 3.0, centre.y), false, 5.0);
            bar(painter, centre.x + 5.0, 7.0);
        }
    }
}

fn draw_chevron(painter: &egui::Painter, centre: egui::Pos2) {
    let stroke = egui::Stroke::new(1.8, theme::TEXT_SECONDARY);
    painter.line_segment(
        [
            egui::pos2(centre.x - 3.0, centre.y - 5.0),
            egui::pos2(centre.x + 2.0, centre.y),
        ],
        stroke,
    );
    painter.line_segment(
        [
            egui::pos2(centre.x + 2.0, centre.y),
            egui::pos2(centre.x - 3.0, centre.y + 5.0),
        ],
        stroke,
    );
}

