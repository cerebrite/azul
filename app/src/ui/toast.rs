//! The on-screen notification shown when a clip is saved.
//!
//! It lives in its own borderless, always-on-top, click-through window rather
//! than inside the main one, because the main window is usually hidden when a
//! clip is saved — that is the point of a hotkey.
//!
//! This shows over borderless-fullscreen games, which is how most competitive
//! titles run. A game in genuine exclusive fullscreen owns the display outright
//! and nothing short of injecting into it can draw on top; there is no trick
//! available here that would change that.

use std::time::{Duration, Instant};

use eframe::egui;

use super::theme;

/// How long a notification stays up before fading.
const HOLD: Duration = Duration::from_millis(2600);
/// How long the fade itself takes.
const FADE: Duration = Duration::from_millis(450);

const WIDTH: f32 = 340.0;
const HEIGHT: f32 = 86.0;
/// Distance from the top-right corner of the display.
const MARGIN: f32 = 24.0;

#[derive(Debug, Clone)]
pub struct Notice {
    pub title: String,
    pub detail: String,
    pub kind: Kind,
    shown_at: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Saved,
    Recording,
    Pending,
    Problem,
}

impl Kind {
    fn accent(self) -> egui::Color32 {
        match self {
            Kind::Saved => theme::GOOD,
            Kind::Recording => theme::BAD,
            Kind::Pending => theme::WARN,
            Kind::Problem => theme::BAD,
        }
    }
}

#[derive(Default)]
pub struct Toasts {
    current: Option<Notice>,
}

impl Toasts {
    pub fn show(&mut self, kind: Kind, title: impl Into<String>, detail: impl Into<String>) {
        // Only the most recent matters; a queue would mean showing a stale
        // message after something newer has already happened.
        self.current = Some(Notice {
            title: title.into(),
            detail: detail.into(),
            kind,
            shown_at: Instant::now(),
        });
    }

    /// Draws the notification, if one is live.
    pub fn update(&mut self, ctx: &egui::Context) {
        let Some(notice) = self.current.clone() else {
            return;
        };

        let elapsed = notice.shown_at.elapsed();
        if elapsed > HOLD + FADE {
            self.current = None;
            return;
        }

        let opacity = if elapsed <= HOLD {
            1.0
        } else {
            1.0 - (elapsed - HOLD).as_secs_f32() / FADE.as_secs_f32()
        };

        // Keep animating while it is up, whatever the main window is doing.
        ctx.request_repaint_after(Duration::from_millis(16));

        let position = corner_position(ctx);

        ctx.show_viewport_immediate(
            egui::ViewportId::from_hash_of("rewind-toast"),
            egui::ViewportBuilder::default()
                .with_title("rewind")
                .with_inner_size([WIDTH, HEIGHT])
                .with_position(position)
                .with_decorations(false)
                // Deliberately not transparent: the GL configuration eframe
                // picks does not support it on this driver, and asking anyway
                // means the window is never created at all. The card is painted
                // opaque instead, edge to edge.
                .with_always_on_top()
                .with_resizable(false)
                // Never steal focus from the game, and never swallow a click.
                .with_active(false)
                .with_taskbar(false)
                .with_mouse_passthrough(true),
            move |ctx, _class| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ctx, |ui| draw(ui, &notice, opacity));
            },
        );
    }

}

fn draw(ui: &mut egui::Ui, notice: &Notice, opacity: f32) {
    let rect = ui.max_rect();
    let painter = ui.painter();

    let accent = notice.kind.accent();

    // The card fills the window, so the fade is done by mixing towards the
    // background rather than by lowering the window's own opacity.
    let mix = |from: egui::Color32, to: egui::Color32| {
        let blend = |a: u8, b: u8| (a as f32 * opacity + b as f32 * (1.0 - opacity)) as u8;
        egui::Color32::from_rgb(
            blend(from.r(), to.r()),
            blend(from.g(), to.g()),
            blend(from.b(), to.b()),
        )
    };
    let background = egui::Color32::from_rgb(0x14, 0x16, 0x1A);

    painter.rect_filled(rect, egui::CornerRadius::same(10), background);
    painter.rect_stroke(
        rect,
        egui::CornerRadius::same(10),
        egui::Stroke::new(1.0, mix(egui::Color32::from_rgb(0x3A, 0x40, 0x4A), background)),
        egui::StrokeKind::Inside,
    );

    // A coloured spine, which is what makes the kind readable at a glance.
    let spine = egui::Rect::from_min_size(rect.min + egui::vec2(0.0, 10.0), egui::vec2(4.0, rect.height() - 20.0));
    painter.rect_filled(
        spine,
        egui::CornerRadius::same(2),
        mix(accent, background),
    );

    let text_left = rect.min.x + 18.0;

    painter.text(
        egui::pos2(text_left, rect.min.y + 22.0),
        egui::Align2::LEFT_CENTER,
        &notice.title,
        egui::FontId::new(16.0, egui::FontFamily::Proportional),
        mix(egui::Color32::from_rgb(0xEC, 0xEF, 0xF2), background),
    );

    painter.text(
        egui::pos2(text_left, rect.min.y + 46.0),
        egui::Align2::LEFT_CENTER,
        &notice.detail,
        egui::FontId::new(13.0, egui::FontFamily::Proportional),
        mix(egui::Color32::from_rgb(0xA8, 0xB0, 0xBB), background),
    );

    // A thin progress line showing how long is left.
    let remaining = 1.0
        - (notice.shown_at.elapsed().as_secs_f32() / HOLD.as_secs_f32()).clamp(0.0, 1.0);
    let track = egui::Rect::from_min_size(
        egui::pos2(text_left, rect.max.y - 16.0),
        egui::vec2((rect.width() - 36.0) * remaining, 3.0),
    );
    painter.rect_filled(
        track,
        egui::CornerRadius::same(2),
        mix(accent, background),
    );
}

/// Top-right of the display, falling back to a sensible spot if the size of the
/// screen cannot be read.
fn corner_position(ctx: &egui::Context) -> [f32; 2] {
    let screen = ctx.input(|i| {
        i.viewport()
            .monitor_size
            .unwrap_or(egui::vec2(1920.0, 1080.0))
    });
    [screen.x - WIDTH - MARGIN, MARGIN]
}

