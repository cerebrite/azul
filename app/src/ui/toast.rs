use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::{ComponentHandle, Timer, TimerMode};

use super::{AppWindow, ToastState};

const HOLD: Duration = Duration::from_millis(2600);
const QUEUED: usize = 5;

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

struct Pending {
    title: String,
    detail: String,
    action: Option<Action>,
}

struct Inner {
    window: slint::Weak<AppWindow>,
    timer: Timer,
    started: Cell<Instant>,
    sticky: Cell<bool>,
    action: RefCell<Option<Action>>,
    queue: RefCell<VecDeque<Pending>>,
}

pub struct Toast(Rc<Inner>);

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

fn present(inner: &Rc<Inner>, pending: Pending) {
    let window = inner.window.unwrap();
    let state = window.global::<ToastState>();
    let (glyph, error) = style(&pending.title);
    inner.sticky.set(pending.title.starts_with("Compressing"));
    state.set_heading(pending.title.into());
    state.set_detail(pending.detail.into());
    state.set_glyph(glyph.into());
    state.set_error(error);
    state.set_clickable(pending.action.is_some());
    state.set_progress(1.0);
    state.set_shown(true);
    *inner.action.borrow_mut() = pending.action;
    inner.started.set(Instant::now());
    if inner.timer.running() {
        return;
    }
    let weak = Rc::downgrade(inner);
    inner
        .timer
        .start(TimerMode::Repeated, Duration::from_millis(16), move || {
            let inner = weak.upgrade().unwrap();
            let window = inner.window.unwrap();
            let state = window.global::<ToastState>();
            if inner.sticky.get() {
                inner.timer.stop();
                return;
            }
            let elapsed = inner.started.get().elapsed();
            if elapsed >= HOLD {
                let next = if window.window().is_visible() {
                    inner.queue.borrow_mut().pop_front()
                } else {
                    None
                };
                match next {
                    Some(next) => present(&inner, next),
                    None => {
                        state.set_shown(false);
                        state.set_progress(0.0);
                        inner.timer.stop();
                    }
                }
                return;
            }
            state.set_progress(1.0 - elapsed.as_secs_f32() / HOLD.as_secs_f32());
        });
}

impl Toast {
    pub fn new(window: &AppWindow) -> Self {
        let inner = Rc::new(Inner {
            window: window.as_weak(),
            timer: Timer::default(),
            started: Cell::new(Instant::now()),
            sticky: Cell::new(false),
            action: RefCell::new(None),
            queue: RefCell::new(VecDeque::new()),
        });
        window.global::<ToastState>().on_clicked({
            let weak = Rc::downgrade(&inner);
            move || {
                let inner = weak.upgrade().unwrap();
                let action = inner.action.borrow_mut().take();
                if let Some(action) = action {
                    inner.timer.stop();
                    inner.window.unwrap().global::<ToastState>().set_shown(false);
                    action();
                }
            }
        });
        Self(inner)
    }

    pub fn show(&self, title: &str, detail: &str) {
        self.enqueue(title, detail, None);
    }

    pub fn show_action(&self, title: &str, detail: &str, action: impl FnOnce() + 'static) {
        self.enqueue(title, detail, Some(Box::new(action)));
    }

    pub fn flush(&self) {
        let next = self.0.queue.borrow_mut().pop_front();
        if let Some(next) = next {
            present(&self.0, next);
        }
    }

    fn enqueue(&self, title: &str, detail: &str, action: Option<Action>) {
        let pending = Pending {
            title: title.into(),
            detail: detail.into(),
            action,
        };
        if self.0.window.unwrap().window().is_visible() {
            present(&self.0, pending);
        } else {
            let mut queue = self.0.queue.borrow_mut();
            if queue.len() >= QUEUED {
                queue.pop_front();
            }
            queue.push_back(pending);
        }
    }
}
