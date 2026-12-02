use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use slint::{ComponentHandle, PhysicalPosition, Timer, TimerMode};

use super::{window, ToastWindow};

const HOLD: Duration = Duration::from_millis(2600);
const FADE: Duration = Duration::from_millis(450);
const WIDTH: f32 = 340.0;
const MARGIN: f32 = 24.0;

pub struct Toast {
    window: ToastWindow,
    timer: Rc<Timer>,
}

impl Toast {
    pub fn new() -> Self {
        let window = ToastWindow::new().unwrap();
        window.window().set_position(PhysicalPosition::new(-32000, -32000));
        window.show().unwrap();
        Self {
            window,
            timer: Rc::new(Timer::default()),
        }
    }

    pub fn setup(&self) {
        window::prepare_toast(self.window.window());
        let scale = self.window.window().scale_factor();
        let (screen_width, _) = window::screen_size();
        self.window.window().set_position(PhysicalPosition::new(
            screen_width - ((WIDTH + MARGIN) * scale) as i32,
            (MARGIN * scale) as i32,
        ));
    }

    pub fn show(&self, title: &str, detail: &str) {
        self.window.set_heading(title.into());
        self.window.set_detail(detail.into());
        self.window.set_progress(1.0);
        window::set_alpha(window::hwnd(self.window.window()).unwrap(), 255);

        let started = Instant::now();
        let weak = self.window.as_weak();
        let timer: Weak<Timer> = Rc::downgrade(&self.timer);
        self.timer
            .start(TimerMode::Repeated, Duration::from_millis(16), move || {
                let window = weak.unwrap();
                let hwnd = window::hwnd(window.window()).unwrap();
                let elapsed = started.elapsed();
                if elapsed >= HOLD + FADE {
                    window::set_alpha(hwnd, 0);
                    timer.upgrade().unwrap().stop();
                    return;
                }
                window.set_progress(1.0 - (elapsed.as_secs_f32() / HOLD.as_secs_f32()).min(1.0));
                let opacity = if elapsed <= HOLD {
                    1.0
                } else {
                    1.0 - (elapsed - HOLD).as_secs_f32() / FADE.as_secs_f32()
                };
                window::set_alpha(hwnd, (opacity * 255.0) as u8);
            });
    }
}
