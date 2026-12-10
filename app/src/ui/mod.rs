mod clips;
mod discord;
mod editor;
mod home;
mod keybind;
mod loader;
mod player;
mod settings;
mod toast;
mod tray;
mod window;

slint::include_modules!();

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use anyhow::Result;
use crossbeam_channel::Receiver;
use slint::{ComponentHandle, PhysicalPosition, PhysicalSize};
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
                recorder.set_buffer_paused(!self.window.unwrap().global::<Shell>().get_replay_on());
                forward(recorder.events.clone(), State::on_event);
                self.recorder = Some(recorder);
            }
            Err(e) => self.toast("Capture failed", format!("{e:#}")),
        }
    }

    pub fn show_window(&mut self) {
        let window = self.window.unwrap();
        window.show().unwrap();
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
            recorder.stop();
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
        window::prepare_main(self.window.unwrap().window());
        if let Some(recorder) = &self.recorder {
            forward(recorder.events.clone(), State::on_event);
        }
        self.tray = Tray::new()
            .map_err(|e| log::warn!("tray icon unavailable: {e:#}"))
            .ok();
        self.rebind_hotkeys();
        self.rescan();
        if let Some((title, message)) = startup_error {
            self.toast(title, message);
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
    shell.on_set_replay({
        let state = state.clone();
        move |on| {
            if let Some(recorder) = &state.borrow().recorder {
                recorder.set_buffer_paused(!on);
            }
        }
    });
    shell.on_quit({
        let state = state.clone();
        move || state.borrow_mut().quit()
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

pub fn run(config: Config, config_path: PathBuf, config_error: Option<String>) -> Result<()> {
    let window = AppWindow::new()?;
    window
        .global::<ToastState>()
        .set_corner(config.output.toast_corner as i32);
    let (screen_width, screen_height) = window::screen_size();
    let (width, height) = (screen_width * 55 / 100, screen_height / 2);
    window
        .window()
        .set_size(PhysicalSize::new(width as u32, height as u32));
    window.window().set_position(PhysicalPosition::new(
        (screen_width - width) / 2,
        (screen_height - height) / 2,
    ));

    let (recorder, startup_error) = match Recorder::start(config.clone()) {
        Ok(recorder) => (Some(recorder), None),
        Err(e) => (None, Some(("Capture failed", format!("{e:#}")))),
    };
    let startup_error = config_error
        .map(|message| ("Settings could not load", message))
        .or(startup_error);
    let state = Rc::new(RefCell::new(State {
        window: window.as_weak(),
        config,
        config_path,
        recorder,
        hotkeys: None,
        stats: Stats::default(),
        clips: Vec::new(),
        home: home::Home::new(),
        toast: toast::Toast::new(&window),
        pending: false,
        presence: discord::Presence::start(),
        tray: None,
    }));
    STATE.with(|slot| *slot.borrow_mut() = Some(state.clone()));

    bind(&window, &state);
    home::bind(&window, state.clone());
    settings::bind(&window, state.clone());
    editor::bind(&window, state.clone());

    window.show()?;
    slint::invoke_from_event_loop(move || with_state(|state| state.setup(startup_error)))?;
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
