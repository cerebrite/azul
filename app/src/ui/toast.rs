use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::{ComponentHandle, Timer, TimerMode};

use super::{AppWindow, ToastState};

const HOLD: Duration = Duration::from_millis(2600);

const CHECK: &str = "\u{e184}";
const SCISSORS: &str = "\u{eae0}";
const RECORD: &str = "\u{e3ee}";
const CLOUD: &str = "\u{e1ae}";
const LINK: &str = "\u{e2e2}";
const COPY: &str = "\u{e1ca}";
const MONITOR: &str = "\u{e32e}";
const SAVE: &str = "\u{e248}";
const TIMER: &str = "\u{e492}";
const WARNING: &str = "\u{e4e2}";

type Action = Box<dyn FnOnce()>;

pub struct Toast {
    window: slint::Weak<AppWindow>,
    timer: Rc<Timer>,
    action: Rc<RefCell<Option<Action>>>,
}

fn style(title: &str) -> (&'static str, bool) {
    let glyph = |prefix: &str| title.starts_with(prefix);
    if glyph("Clipped") || glyph("Recording saved") {
        (CHECK, false)
    } else if glyph("Clipping") {
        (SCISSORS, false)
    } else if glyph("Recording started") {
        (RECORD, false)
    } else if glyph("Uploading") {
        (CLOUD, false)
    } else if glyph("Link copied") {
        (LINK, false)
    } else if glyph("Clip copied") {
        (COPY, false)
    } else if glyph("Switched capture") {
        (MONITOR, false)
    } else if glyph("Saved edits") {
        (SAVE, false)
    } else if glyph("Slow down") {
        (TIMER, false)
    } else if glyph("Clip deleted") {
        (CHECK, true)
    } else {
        (WARNING, true)
    }
}

impl Toast {
    pub fn new(window: &AppWindow) -> Self {
        let timer = Rc::new(Timer::default());
        let action: Rc<RefCell<Option<Action>>> = Rc::new(RefCell::new(None));
        let weak = window.as_weak();
        window.global::<ToastState>().on_clicked({
            let (timer, action) = (timer.clone(), action.clone());
            move || {
                if let Some(action) = action.borrow_mut().take() {
                    timer.stop();
                    weak.unwrap().global::<ToastState>().set_shown(false);
                    action();
                }
            }
        });
        Self {
            window: window.as_weak(),
            timer,
            action,
        }
    }

    pub fn show(&self, title: &str, detail: &str) {
        self.present(title, detail, None);
    }

    pub fn show_action(&self, title: &str, detail: &str, action: impl FnOnce() + 'static) {
        self.present(title, detail, Some(Box::new(action)));
    }

    fn present(&self, title: &str, detail: &str, action: Option<Action>) {
        let window = self.window.unwrap();
        let state = window.global::<ToastState>();
        let (glyph, error) = style(title);
        state.set_heading(title.into());
        state.set_detail(detail.into());
        state.set_glyph(glyph.into());
        state.set_error(error);
        state.set_clickable(action.is_some());
        state.set_progress(1.0);
        state.set_shown(true);
        *self.action.borrow_mut() = action;

        let started = Instant::now();
        let weak = self.window.clone();
        let timer = Rc::downgrade(&self.timer);
        self.timer
            .start(TimerMode::Repeated, Duration::from_millis(16), move || {
                let window = weak.unwrap();
                let state = window.global::<ToastState>();
                let elapsed = started.elapsed();
                if elapsed >= HOLD {
                    state.set_shown(false);
                    state.set_progress(0.0);
                    timer.upgrade().unwrap().stop();
                    return;
                }
                state.set_progress(1.0 - elapsed.as_secs_f32() / HOLD.as_secs_f32());
            });
    }
}
