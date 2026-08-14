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
    /// Anything the machine is playing, as opposed to a microphone.
    Speaker,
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
            // A capsule on a stand. The body was drawn narrow with a corner
            // radius more than half its width, which rounds a capsule into a
            // blob: at this size it read as the digit zero rather than a
            // microphone.
            let body = egui::Rect::from_center_size(
                centre - egui::vec2(0.0, 3.0),
                egui::vec2(8.0, 12.0),
            );
            painter.rect_filled(body, egui::CornerRadius::same(4), colour);
            // The cradle, drawn as an arc under the capsule.
            let mut cradle = Vec::with_capacity(13);
            for step in 0..=12 {
                let angle = std::f32::consts::PI * (0.12 + step as f32 / 12.0 * 0.76);
                cradle.push(egui::pos2(
                    centre.x + 7.5 * angle.cos(),
                    centre.y - 1.0 + 7.5 * angle.sin(),
                ));
            }
            painter.add(egui::Shape::line(cradle, stroke));
            painter.line_segment(
                [
                    egui::pos2(centre.x, centre.y + 6.5),
                    egui::pos2(centre.x, centre.y + 9.5),
                ],
                stroke,
            );
        }
        Icon::Speaker => {
            // A cone facing right, with two arcs for the sound leaving it.
            painter.add(egui::Shape::convex_polygon(
                vec![
                    egui::pos2(centre.x - 8.0, centre.y - 3.0),
                    egui::pos2(centre.x - 4.5, centre.y - 3.0),
                    egui::pos2(centre.x - 0.5, centre.y - 7.5),
                    egui::pos2(centre.x - 0.5, centre.y + 7.5),
                    egui::pos2(centre.x - 4.5, centre.y + 3.0),
                    egui::pos2(centre.x - 8.0, centre.y + 3.0),
                ],
                colour,
                egui::Stroke::NONE,
            ));
            for (index, radius) in [3.5f32, 6.5].into_iter().enumerate() {
                let mut arc = Vec::with_capacity(11);
                for step in 0..=10 {
                    let angle = -std::f32::consts::FRAC_PI_3
                        + step as f32 / 10.0 * std::f32::consts::FRAC_PI_3 * 2.0;
                    arc.push(egui::pos2(
                        centre.x + 1.5 + radius * angle.cos(),
                        centre.y + radius * angle.sin(),
                    ));
                }
                // The outer arc a little lighter, so they stay distinct.
                let tint = if index == 0 { colour } else { colour.gamma_multiply(0.7) };
                painter.add(egui::Shape::line(arc, egui::Stroke::new(1.6, tint)));
            }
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

/// An icon button: the same drawn symbol, sized for a toolbar rather than a
/// transport bar, and tinted.
///
/// Every icon in this application is drawn, never typed. A glyph that the
/// font happens not to carry renders as an empty box, and there is no way to
/// know which it carries without trying it on the machine it will run on.
/// Shapes always look like what they are.
pub fn icon_button(
    ui: &mut egui::Ui,
    symbol: Symbol,
    tooltip: &str,
    tint: egui::Color32,
) -> egui::Response {
    icon_button_enabled(ui, symbol, tooltip, tint, true)
}

/// As [`icon_button`], but able to be greyed out.
pub fn icon_button_enabled(
    ui: &mut egui::Ui,
    symbol: Symbol,
    tooltip: &str,
    tint: egui::Color32,
    enabled: bool,
) -> egui::Response {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(32.0, 28.0), egui::Sense::click());

    let fill = if !enabled {
        theme::CONTROL
    } else if response.is_pointer_button_down_on() {
        theme::CONTROL_ACTIVE
    } else if response.hovered() {
        theme::CONTROL_HOVER
    } else {
        theme::CONTROL
    };
    ui.painter()
        .rect_filled(rect, egui::CornerRadius::same(5), fill);

    let tint = if enabled {
        tint
    } else {
        // Visibly unavailable rather than simply unresponsive.
        tint.gamma_multiply(0.35)
    };
    draw_symbol(ui.painter(), symbol, rect.center(), tint);

    let response = response.on_hover_text(tooltip);
    if enabled {
        response
    } else {
        // Consumed, so a disabled button cannot be clicked.
        let mut response = response;
        response.flags -= egui::response::Flags::CLICKED;
        response
    }
}

/// A borderless icon button, for a window control that should not look like a
/// piece of the interface it sits in.
pub fn plain_icon_button(ui: &mut egui::Ui, symbol: Symbol, tooltip: &str) -> egui::Response {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(34.0, 28.0), egui::Sense::click());

    if response.hovered() {
        ui.painter()
            .rect_filled(rect, egui::CornerRadius::same(5), theme::CONTROL_HOVER);
    }

    let colour = if response.hovered() {
        theme::TEXT_PRIMARY
    } else {
        theme::TEXT_SECONDARY
    };
    draw_symbol(ui.painter(), symbol, rect.center(), colour);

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
    /// Window close, which here means putting the window away.
    Close,
    /// Marking keeps what is inside the segment.
    Keep,
    /// Marking cuts out what is inside the segment.
    Cut,
    /// Throw away every mark.
    ClearAll,
    /// Throw away the selected mark.
    Delete,
    /// Reveal in the file manager.
    Folder,
    /// Write the result out.
    Export,
    /// Look at the folder again.
    Refresh,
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
        Symbol::Close => {
            let reach = 5.0;
            let stroke = egui::Stroke::new(1.8, colour);
            painter.line_segment(
                [
                    egui::pos2(centre.x - reach, centre.y - reach),
                    egui::pos2(centre.x + reach, centre.y + reach),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(centre.x + reach, centre.y - reach),
                    egui::pos2(centre.x - reach, centre.y + reach),
                ],
                stroke,
            );
        }
        // Keeping and cutting are the same strip of film, differing only in
        // whether the middle survives, which is exactly the choice being made.
        Symbol::Keep => {
            painter.rect_filled(
                egui::Rect::from_center_size(centre, egui::vec2(18.0, 9.0)),
                egui::CornerRadius::same(2),
                colour,
            );
        }
        Symbol::Cut => {
            let end = egui::vec2(5.0, 9.0);
            painter.rect_filled(
                egui::Rect::from_center_size(
                    egui::pos2(centre.x - 6.5, centre.y),
                    end,
                ),
                egui::CornerRadius::same(2),
                colour,
            );
            painter.rect_filled(
                egui::Rect::from_center_size(
                    egui::pos2(centre.x + 6.5, centre.y),
                    end,
                ),
                egui::CornerRadius::same(2),
                colour,
            );
        }
        // A bin: lid, handle, body. Recognisable at this size where anything
        // more detailed turns to mush.
        Symbol::Delete => {
            let stroke = egui::Stroke::new(1.6, colour);
            painter.line_segment(
                [
                    egui::pos2(centre.x - 6.0, centre.y - 4.0),
                    egui::pos2(centre.x + 6.0, centre.y - 4.0),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(centre.x - 2.0, centre.y - 6.5),
                    egui::pos2(centre.x + 2.0, centre.y - 6.5),
                ],
                stroke,
            );
            painter.rect_stroke(
                egui::Rect::from_center_size(
                    egui::pos2(centre.x, centre.y + 2.0),
                    egui::vec2(9.0, 10.0),
                ),
                egui::CornerRadius::same(2),
                stroke,
                egui::StrokeKind::Inside,
            );
        }
        // Marks being swept away: the same strip as Keep, struck through.
        Symbol::ClearAll => {
            painter.rect_stroke(
                egui::Rect::from_center_size(centre, egui::vec2(18.0, 9.0)),
                egui::CornerRadius::same(2),
                egui::Stroke::new(1.5, colour),
                egui::StrokeKind::Inside,
            );
            painter.line_segment(
                [
                    egui::pos2(centre.x - 7.0, centre.y + 6.0),
                    egui::pos2(centre.x + 7.0, centre.y - 6.0),
                ],
                egui::Stroke::new(1.8, colour),
            );
        }
        Symbol::Folder => {
            let stroke = egui::Stroke::new(1.6, colour);
            // A tab along the top edge, then the body under it.
            painter.line_segment(
                [
                    egui::pos2(centre.x - 8.0, centre.y - 5.0),
                    egui::pos2(centre.x - 1.0, centre.y - 5.0),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(centre.x - 1.0, centre.y - 5.0),
                    egui::pos2(centre.x + 1.0, centre.y - 2.5),
                ],
                stroke,
            );
            painter.rect_stroke(
                egui::Rect::from_center_size(
                    egui::pos2(centre.x, centre.y + 1.5),
                    egui::vec2(17.0, 10.0),
                ),
                egui::CornerRadius::same(2),
                stroke,
                egui::StrokeKind::Inside,
            );
        }
        // Something leaving: an arrow out of an open-sided box.
        Symbol::Export => {
            let stroke = egui::Stroke::new(1.7, colour);
            painter.line_segment(
                [
                    egui::pos2(centre.x - 7.0, centre.y + 6.0),
                    egui::pos2(centre.x + 7.0, centre.y + 6.0),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(centre.x, centre.y - 7.0),
                    egui::pos2(centre.x, centre.y + 2.0),
                ],
                stroke,
            );
            painter.add(egui::Shape::convex_polygon(
                vec![
                    egui::pos2(centre.x, centre.y - 8.0),
                    egui::pos2(centre.x - 4.5, centre.y - 2.5),
                    egui::pos2(centre.x + 4.5, centre.y - 2.5),
                ],
                colour,
                egui::Stroke::NONE,
            ));
        }
        // Most of a circle with an arrowhead on the loose end, which is the
        // shape everything else uses for this.
        Symbol::Refresh => {
            let radius = 6.0;
            let stroke = egui::Stroke::new(1.7, colour);
            let mut points = Vec::with_capacity(20);
            for step in 0..=20 {
                // Three quarters of a turn, leaving a gap for the head.
                let angle = std::f32::consts::PI * 0.35
                    + step as f32 / 20.0 * std::f32::consts::PI * 1.55;
                points.push(egui::pos2(
                    centre.x + radius * angle.cos(),
                    centre.y + radius * angle.sin(),
                ));
            }
            painter.add(egui::Shape::line(points, stroke));
            painter.add(egui::Shape::convex_polygon(
                vec![
                    egui::pos2(centre.x + 8.0, centre.y - 1.0),
                    egui::pos2(centre.x + 2.0, centre.y - 2.5),
                    egui::pos2(centre.x + 6.0, centre.y - 7.0),
                ],
                colour,
                egui::Stroke::NONE,
            ));
        }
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

