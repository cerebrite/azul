mod clips;
mod cloud;
mod discord;
mod editor;
mod home;
mod keybind;
mod loader;
mod player;
mod settings;
mod startup;
mod toast;
mod tray;
mod vosk;
mod window;

slint::include_modules!();

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use anyhow::Result;
use crossbeam_channel::Receiver;
use slint::{ComponentHandle, PhysicalPosition, PhysicalSize, RenderingState, Timer, TimerMode};
use slint::winit_030::winit::event::WindowEvent;
use slint::winit_030::{EventResult, WinitWindowAccessor};
use azul_core::hotkey::Action;
use azul_core::{Config, Event, HotkeyManager, Recorder, Stats};

use clips::ClipEntry;
use tray::{Tray, TrayCommand};

thread_local! {
    static STATE: RefCell<Option<Rc<RefCell<State>>>> = const { RefCell::new(None) };
}

fn with_state(f: impl FnOnce(&mut State)) {
    let state = STATE.with(|state| state.borrow().clone().unwrap());
    f(&mut state.borrow_mut());
}

fn forward<T: Send + 'static>(source: Receiver<T>, handle: fn(&mut State, T)) {
    std::thread::Builder::new()
        .name("azul-forward".into())
        .spawn(move || {
            while let Ok(item) = source.recv() {
                let sent = slint::invoke_from_event_loop(move || {
                    with_state(|state| handle(state, item))
                });
                if sent.is_err() {
                    break;
                }
            }
        })
        .unwrap();
}

pub struct State {
    pub window: slint::Weak<AppWindow>,
    pub config: Config,
    pub config_path: PathBuf,
    pub recorder: Option<Recorder>,
    pub hotkeys: Option<HotkeyManager>,
    pub stats: Stats,
    pub clips: Vec<ClipEntry>,
    pub home: home::Home,
    pub toast: toast::Toast,
    pub pending: bool,
    pub presence: discord::Presence,
    pub tray: Option<Tray>,
    shown: bool,
}

impl State {
    pub fn toast(&self, title: impl AsRef<str>, detail: impl AsRef<str>) {
        self.toast.show(title.as_ref(), detail.as_ref());
    }

    pub fn toast_action(
        &self,
        title: impl AsRef<str>,
        detail: impl AsRef<str>,
        action: impl FnOnce() + 'static,
    ) {
        self.toast
            .show_action(title.as_ref(), detail.as_ref(), action);
    }

    pub fn rescan(&mut self) {
        self.clips = clips::library(&self.config.output.directory, &self.clips);
        self.home.refresh(&self.clips);
    }

    pub fn rebind_hotkeys(&mut self) {
        self.hotkeys = None;

        let wanted = [
            (&self.config.hotkeys.save_clip, Action::SaveClip),
            (&self.config.hotkeys.toggle_recording, Action::ToggleRecording),
            (&self.config.hotkeys.open_window, Action::OpenWindow),
        ];
        let mut bindings = Vec::new();
        let mut failed = Vec::new();
        for (binding, action) in wanted {
            match binding.to_binding() {
                Ok(binding) => bindings.push((binding, action)),
                Err(e) => {
                    log::warn!("hotkey is unusable: {e:#}");
                    failed.push(keybind::describe(binding));
                }
            }
        }

        if !bindings.is_empty() {
            match HotkeyManager::new(bindings) {
                Ok(manager) => {
                    for action in &manager.failed {
                        if let Some((binding, _)) = wanted.iter().find(|(_, a)| a == action) {
                            failed.push(keybind::describe(binding));
                        }
                    }
                    forward(manager.events.clone(), State::on_hotkey);
                    self.hotkeys = Some(manager);
                }
                Err(e) => return self.toast("Hotkeys unavailable", format!("{e:#}")),
            }
        }
        if !failed.is_empty() {
            self.toast("Hotkeys unavailable", failed.join(", "));
        }
    }

    pub fn apply_settings(&mut self) {
        if std::mem::take(&mut self.pending) {
            self.restart_recorder();
        }
    }

    pub fn restart_recorder(&mut self) {
        if let Some(mut recorder) = self.recorder.take() {
            recorder.stop();
        }
        match Recorder::start(self.config.clone()) {
            Ok(recorder) => {
                forward(recorder.events.clone(), State::on_event);
                self.recorder = Some(recorder);
            }
            Err(e) => self.toast("Capture failed", format!("{e:#}")),
        }
    }

    pub fn show_window(&mut self) {
        let window = self.window.unwrap();
        let first = !self.shown;
        window.show().unwrap();
        window.window().set_minimized(false);
        if first {
            self.shown = true;
            window::prepare_main(window.window());
        }
        window::foreground(window.window());
        self.rescan();
        self.toast.flush();
    }

    pub fn hide_window(&self) {
        self.window.unwrap().hide().unwrap();
    }

    pub fn save_clip(&self) {
        if let Some(recorder) = &self.recorder {
            recorder.save_clip();
        }
    }

    pub fn toggle_recording(&self) {
        if let Some(recorder) = &self.recorder {
            recorder.toggle_recording();
        }
    }

    pub fn quit(&mut self) -> ! {
        if let Some(mut recorder) = self.recorder.take() {
            let (done, stopped) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                recorder.stop();
                let _ = done.send(());
            });
            let _ = stopped.recv_timeout(std::time::Duration::from_secs(3));
        }
        unsafe {
            let _ = windows::Win32::System::Threading::TerminateProcess(
                windows::Win32::System::Threading::GetCurrentProcess(),
                0,
            );
        }
        unreachable!()
    }

    fn toggle_window(&mut self) {
        let window = self.window.unwrap();
        if window.window().is_visible() && window::is_foreground(window.window()) {
            self.hide_window();
        } else {
            self.show_window();
        }
    }

    fn on_hotkey(&mut self, action: Action) {
        match action {
            Action::SaveClip => self.save_clip(),
            Action::ToggleRecording => self.toggle_recording(),
            Action::OpenWindow => self.toggle_window(),
        }
    }

    fn on_tray(&mut self, command: TrayCommand) {
        match command {
            TrayCommand::Show => self.show_window(),
            TrayCommand::SaveClip => self.save_clip(),
            TrayCommand::ToggleRecording => self.toggle_recording(),
            TrayCommand::Quit => self.quit(),
        }
    }

    fn on_event(&mut self, event: Event) {
        let window = self.window.unwrap();
        let shell = window.global::<Shell>();
        match event {
            Event::Stats(stats) => {
                shell.set_recording(stats.recording_secs.is_some());
                self.stats = stats;
            }
            Event::ClipSaved(info) => {
                self.toast(
                    format!("Clipped the last {:.0} seconds", info.duration_secs),
                    summary(&info.path, info.duration_secs, info.bytes),
                );
                self.rescan();
            }
            Event::RecordingStarted(_) => {
                shell.set_recording(true);
                self.toast(
                    "Recording started",
                    format!(
                        "{} to stop",
                        keybind::describe(&self.config.hotkeys.toggle_recording)
                    ),
                );
            }
            Event::RecordingStopped(info) => {
                shell.set_recording(false);
                self.toast(
                    "Recording saved",
                    summary(&info.path, info.duration_secs, info.bytes),
                );
                self.rescan();
            }
            Event::ClipPending { seconds_remaining } => self.toast(
                "Clipping",
                format!("Capturing {seconds_remaining:.0}s more"),
            ),
            Event::Failed(message) => self.toast("Something went wrong", message),
            Event::Started { game, .. } => self.presence.show(game),
            Event::WaitingForGame | Event::Stopped => self.presence.show(None),
        }
    }

    fn setup(&mut self, startup_error: Option<(&str, String)>) {
        if let Some(recorder) = &self.recorder {
            forward(recorder.events.clone(), State::on_event);
        }
        let (sender, receiver) = crossbeam_channel::unbounded();
        std::thread::Builder::new()
            .name("azul-show".into())
            .spawn(move || unsafe {
                use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject, INFINITE};
                let event = CreateEventW(None, false, false, windows::core::w!("Local\\azul-show")).unwrap();
                while WaitForSingleObject(event, INFINITE).0 == 0 && sender.send(()).is_ok() {}
            })
            .unwrap();
        forward(receiver, |state, ()| state.show_window());
        self.tray = Tray::new()
            .map_err(|e| log::warn!("tray icon unavailable: {e:#}"))
            .ok();
        self.rebind_hotkeys();
        self.rescan();
        if let Some((title, message)) = startup_error {
            self.toast(title, message);
        }
        if self.config.general.voice_clip && !azul_core::voice::installed() {
            settings::download(&self.window.unwrap());
        }
    }
}

fn defer_apply() {
    let _ = slint::invoke_from_event_loop(|| with_state(State::apply_settings));
}

fn bind(window: &AppWindow, state: &Rc<RefCell<State>>) {
    let shell = window.global::<Shell>();
    let weak = window.as_weak();

    shell.on_save_clip({
        let state = state.clone();
        move || state.borrow().save_clip()
    });
    shell.on_toggle_recording({
        let state = state.clone();
        move || state.borrow().toggle_recording()
    });
    shell.on_open_folder({
        let state = state.clone();
        move || clips::open_externally(&state.borrow().config.output.directory)
    });
    shell.on_minimize_window({
        let weak = weak.clone();
        move || weak.unwrap().window().set_minimized(true)
    });
    shell.on_hide_window({
        let weak = weak.clone();
        move || weak.unwrap().hide().unwrap()
    });
    shell.on_apply_settings(|| defer_apply());
    window.window().on_winit_window_event(|_, event| {
        if matches!(event, WindowEvent::Focused(false)) {
            defer_apply();
        }
        EventResult::Propagate
    });
    shell.on_drag_window(move || window::drag(weak.unwrap().window()));
}

fn summary(path: &std::path::Path, seconds: f64, bytes: u64) -> String {
    let game = path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.split('_').next())
        .unwrap_or_default();
    format!("{:.0} MB | {seconds:.0}s | {game}", bytes as f64 / 1_048_576.0)
}

const DRAW: f32 = 1.5;
const HOLD: Duration = Duration::from_millis(150);
const PRELOADED: usize = 8;

fn build(config: Config, config_path: PathBuf) -> AppWindow {
    let window = AppWindow::new().unwrap();
    window
        .global::<ToastState>()
        .set_corner(config.output.toast_corner as i32);
    let (screen_width, screen_height) = window::screen_size();
    let (width, height) = (screen_width * 63 / 100, screen_height / 2);
    window
        .window()
        .set_size(PhysicalSize::new(width as u32, height as u32));
    window.window().set_position(PhysicalPosition::new(
        (screen_width - width) / 2,
        (screen_height - height) / 2,
    ));

    let rpc = config.general.discord_rpc;
    let state = Rc::new(RefCell::new(State {
        window: window.as_weak(),
        config,
        config_path,
        recorder: None,
        hotkeys: None,
        stats: Stats::default(),
        clips: Vec::new(),
        home: home::Home::new(),
        toast: toast::Toast::new(&window),
        pending: false,
        presence: discord::Presence::start(rpc),
        tray: None,
        shown: false,
    }));
    STATE.with(|slot| *slot.borrow_mut() = Some(state.clone()));

    bind(&window, &state);
    home::bind(&window, state.clone());
    settings::bind(&window, state.clone());
    editor::bind(&window, state.clone());
    window
}

pub fn run(
    config: Config,
    config_path: PathBuf,
    config_error: Option<String>,
    minimized: bool,
) -> Result<()> {
    let painted = Rc::new(std::cell::Cell::new(minimized));
    let splash = if minimized {
        None
    } else {
        let splash = Loader::new()?;
        window::centre(splash.window(), 320);
        splash.show()?;
        splash.window().set_rendering_notifier({
            let painted = painted.clone();
            move |state, _| {
                if matches!(state, RenderingState::AfterRendering) {
                    painted.set(true);
                }
            }
        })?;
        Some(splash)
    };

    let (done, ready) = crossbeam_channel::bounded(1);
    let (recorder_config, directory) = (config.clone(), config.output.directory.clone());
    std::thread::spawn(move || {
        let loaded = std::thread::scope(|scope| {
            let recorder = scope.spawn(move || Recorder::start(recorder_config));
            let clips = clips::library(&directory, &[]);
            let thumbs: Vec<_> = clips
                .iter()
                .take(PRELOADED)
                .filter_map(|clip| Some((clip.path.clone(), home::decode(&clip.path)?)))
                .collect();
            (recorder.join().unwrap(), clips, thumbs)
        });
        let _ = done.send(loaded);
    });

    let mut startup = Some((config, config_path));
    let mut startup_error = config_error.map(|message| ("Settings could not load", message));
    let (mut app, mut begun, mut drawn, mut loaded) = (None, None, None, false);
    let timer = Rc::new(Timer::default());
    let handle = Rc::downgrade(&timer);
    timer.start(TimerMode::Repeated, Duration::from_millis(16), move || {
        if !painted.get() {
            return;
        }
        if let Some(splash) = &splash {
            let elapsed = begun.get_or_insert_with(Instant::now).elapsed();
            let progress = (elapsed.as_secs_f32() / DRAW).min(1.0);
            splash.set_drawn(loader::partial(loader::ease(progress)).into());
            if progress >= 1.0 {
                drawn.get_or_insert_with(Instant::now);
            }
        }
        let Some(window) = &app else {
            if let Some(splash) = &splash {
                window::skip_taskbar(splash.window());
            }
            let (config, config_path) = startup.take().unwrap();
            app = Some(build(config, config_path));
            return;
        };
        if !loaded {
            let Ok((recorder, clips, thumbs)) = ready.try_recv() else {
                return;
            };
            let (recorder, failure) = match recorder {
                Ok(recorder) => (Some(recorder), None),
                Err(e) => (None, Some(("Capture failed", format!("{e:#}")))),
            };
            let startup_error = startup_error.take().or(failure);
            with_state(|state| {
                state.recorder = recorder;
                state.clips = clips;
                for (path, pixels) in thumbs {
                    state.home.thumb_ready(path, Some(pixels));
                }
                state.setup(startup_error);
            });
            loaded = true;
        }
        if let Some(splash) = &splash {
            if !drawn.is_some_and(|at: Instant| at.elapsed() >= HOLD) {
                return;
            }
            splash.hide().unwrap();
            window.show().unwrap();
            window::prepare_main(window.window());
            with_state(|state| {
                state.shown = true;
                state.toast.flush();
            });
        }
        handle.upgrade().unwrap().stop();
    });
    slint::run_event_loop_until_quit()?;
    Ok(())
}

impl Drop for State {
    fn drop(&mut self) {
        if let Some(mut recorder) = self.recorder.take() {
            recorder.stop();
        }
    }
}
