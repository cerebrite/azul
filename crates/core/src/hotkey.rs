//! Global hotkeys.
//!
//! `RegisterHotKey` delivers to a thread's message queue, so registration and
//! the message loop both live on a dedicated thread. That thread does nothing
//! else, which keeps hotkey response independent of how busy the capture
//! pipeline is.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;

use anyhow::{bail, Result};
use crossbeam_channel::{unbounded, Receiver, Sender};
use serde::{Deserialize, Serialize};
use windows::core::w;
use windows::Win32::Foundation::LPARAM;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL,
    MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, VIRTUAL_KEY, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::Input::{
    GetRawInputData, RegisterRawInputDevices, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER,
    RIDEV_INPUTSINK, RID_INPUT, RIM_TYPEMOUSE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, GetMessageW, PostThreadMessageW,
    HWND_MESSAGE, MSG, RI_MOUSE_BUTTON_3_DOWN, RI_MOUSE_BUTTON_4_DOWN, RI_MOUSE_BUTTON_5_DOWN,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_HOTKEY, WM_INPUT, WM_QUIT,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Modifiers {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
}

impl Modifiers {
    fn to_sys(self) -> HOT_KEY_MODIFIERS {
        let mut m = HOT_KEY_MODIFIERS(0);
        if self.ctrl {
            m |= MOD_CONTROL;
        }
        if self.alt {
            m |= MOD_ALT;
        }
        if self.shift {
            m |= MOD_SHIFT;
        }
        if self.win {
            m |= MOD_WIN;
        }
        // Holding the key down should save one clip, not hundreds.
        m | MOD_NOREPEAT
    }
}

/// One hotkey binding. `key` is a virtual-key code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Binding {
    pub modifiers: Modifiers,
    pub key: u32,
}

/// What a hotkey should do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    SaveClip,
    ToggleRecording,
    /// Bring the window to the front, wherever the user is.
    OpenWindow,
}

const MOUSE3: u32 = 0x04;
const MOUSE4: u32 = 0x05;
const MOUSE5: u32 = 0x06;

// Extra held modifiers are allowed, so a bare side button still works while a game holds Shift.
fn mouse_action(bindings: &[(Binding, Action)], key: u32, held: Modifiers) -> Option<Action> {
    bindings
        .iter()
        .filter(|(b, _)| {
            let m = b.modifiers;
            b.key == key
                && (!m.ctrl || held.ctrl)
                && (!m.alt || held.alt)
                && (!m.shift || held.shift)
                && (!m.win || held.win)
        })
        .max_by_key(|(b, _)| {
            let m = b.modifiers;
            [m.ctrl, m.alt, m.shift, m.win]
                .iter()
                .filter(|on| **on)
                .count()
        })
        .map(|(_, action)| *action)
}

fn is_down(key: VIRTUAL_KEY) -> bool {
    // SAFETY: no pointers, any virtual-key code is valid.
    unsafe { GetAsyncKeyState(key.0 as i32) < 0 }
}

fn raw_mouse_button(lparam: LPARAM) -> Option<u32> {
    let mut input = RAWINPUT::default();
    let mut size = std::mem::size_of::<RAWINPUT>() as u32;
    let read = unsafe {
        GetRawInputData(
            HRAWINPUT(lparam.0 as _),
            RID_INPUT,
            Some(&mut input as *mut RAWINPUT as *mut _),
            &mut size,
            std::mem::size_of::<RAWINPUTHEADER>() as u32,
        )
    };
    if read == u32::MAX || input.header.dwType != RIM_TYPEMOUSE.0 {
        return None;
    }
    let flags = unsafe { input.data.mouse.Anonymous.Anonymous.usButtonFlags } as u32;
    [
        (RI_MOUSE_BUTTON_3_DOWN, MOUSE3),
        (RI_MOUSE_BUTTON_4_DOWN, MOUSE4),
        (RI_MOUSE_BUTTON_5_DOWN, MOUSE5),
    ]
    .into_iter()
    .find(|(bit, _)| flags & bit != 0)
    .map(|(_, key)| key)
}

/// Owns the hotkey thread; dropping it unregisters everything.
pub struct HotkeyManager {
    thread_id: u32,
    running: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
    pub events: Receiver<Action>,
    pub failed: Vec<Action>,
}

impl HotkeyManager {
    /// Registers `bindings` and starts listening.
    ///
    /// Registration can fail when another application already owns a
    /// combination; that binding is reported and skipped rather than taking the
    /// whole application down.
    pub fn new(bindings: Vec<(Binding, Action)>) -> Result<Self> {
        if bindings.is_empty() {
            bail!("no hotkeys to register");
        }

        let (tx, events) = unbounded();
        let (ready_tx, ready_rx) = crossbeam_channel::bounded(1);
        let running = Arc::new(AtomicBool::new(true));
        let thread_running = running.clone();

        let handle = thread::Builder::new()
            .name("azul-hotkeys".into())
            .spawn(move || hotkey_thread(bindings, tx, ready_tx, thread_running))?;

        let (thread_id, failed) = match ready_rx.recv() {
            Ok(Ok(ready)) => ready,
            Ok(Err(e)) => return Err(e),
            Err(_) => bail!("hotkey thread stopped before it was ready"),
        };

        Ok(Self {
            thread_id,
            running,
            handle: Some(handle),
            events,
            failed,
        })
    }
}

impl Drop for HotkeyManager {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Release);
        // GetMessageW blocks, so the loop has to be woken to notice the flag.
        // SAFETY: posting WM_QUIT to a thread id is valid whether or not the
        // thread is still alive.
        unsafe {
            let _ = PostThreadMessageW(
                self.thread_id,
                WM_QUIT,
                windows::Win32::Foundation::WPARAM(0),
                windows::Win32::Foundation::LPARAM(0),
            );
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn hotkey_thread(
    bindings: Vec<(Binding, Action)>,
    events: Sender<Action>,
    ready: Sender<Result<(u32, Vec<Action>)>>,
    running: Arc<AtomicBool>,
) {
    // SAFETY: no arguments, no failure mode.
    let thread_id = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };

    let mut registered: Vec<(i32, Action)> = Vec::new();
    let mut failed = Vec::new();
    let (mouse, keys): (Vec<_>, Vec<_>) = bindings
        .into_iter()
        .partition(|(binding, _)| (MOUSE3..=MOUSE5).contains(&binding.key));
    let sink = if mouse.is_empty() {
        None
    } else {
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                None,
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
        }
        .and_then(|hwnd| {
            let device = RAWINPUTDEVICE {
                usUsagePage: 1,
                usUsage: 2,
                dwFlags: RIDEV_INPUTSINK,
                hwndTarget: hwnd,
            };
            unsafe {
                RegisterRawInputDevices(&[device], std::mem::size_of::<RAWINPUTDEVICE>() as u32)
            }
            .map(|()| hwnd)
        })
        .map_err(|e| {
            log::warn!("mouse hotkeys unavailable: {e}");
            failed.extend(mouse.iter().map(|(_, action)| *action));
        })
        .ok()
    };
    for (index, (binding, action)) in keys.iter().enumerate() {
        let id = index as i32 + 1;
        // SAFETY: a null window handle registers the hotkey against this
        // thread's message queue, which is what the loop below reads.
        let result = unsafe { RegisterHotKey(None, id, binding.modifiers.to_sys(), binding.key) };
        match result {
            Ok(()) => registered.push((id, *action)),
            Err(e) => {
                log::warn!(
                    "hotkey {:?}+{} is already taken by another application: {e}",
                    binding.modifiers,
                    binding.key
                );
                failed.push(*action);
            }
        }
    }

    if registered.is_empty() && sink.is_none() {
        let _ = ready.send(Err(anyhow::anyhow!(
            "every hotkey was already registered by another application"
        )));
        return;
    }
    let _ = ready.send(Ok((thread_id, failed)));

    let mut message = MSG::default();
    // SAFETY: `message` is a valid out pointer; a null window filters to this
    // thread's queue.
    while unsafe { GetMessageW(&mut message, None, 0, 0) }.as_bool() {
        if !running.load(Ordering::Acquire) {
            break;
        }
        if message.message == WM_INPUT {
            if let Some(key) = raw_mouse_button(message.lParam) {
                let held = Modifiers {
                    ctrl: is_down(VK_CONTROL),
                    alt: is_down(VK_MENU),
                    shift: is_down(VK_SHIFT),
                    win: is_down(VK_LWIN) || is_down(VK_RWIN),
                };
                if let Some(action) = mouse_action(&mouse, key, held) {
                    if events.send(action).is_err() {
                        break;
                    }
                }
            }
            unsafe { DispatchMessageW(&message) };
        } else if message.message == WM_HOTKEY {
            let id = message.wParam.0 as i32;
            if let Some((_, action)) = registered.iter().find(|(hid, _)| *hid == id) {
                if events.send(*action).is_err() {
                    break;
                }
            }
        }
    }

    for (id, _) in registered {
        // SAFETY: each id was registered by this thread.
        unsafe {
            let _ = UnregisterHotKey(None, id);
        }
    }
    if let Some(hwnd) = sink {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
}

/// Virtual-key codes for the keys most likely to be bound, so configuration can
/// name them instead of holding magic numbers.
pub fn key_from_name(name: &str) -> Option<u32> {
    let upper = name.trim().to_ascii_uppercase();

    // Function keys.
    if let Some(digits) = upper.strip_prefix('F') {
        if let Ok(n) = digits.parse::<u32>() {
            if (1..=24).contains(&n) {
                return Some(0x70 + n - 1);
            }
        }
    }

    // Letters and digits share their ASCII value as a virtual-key code.
    if upper.len() == 1 {
        let c = upper.chars().next().unwrap();
        if c.is_ascii_uppercase() || c.is_ascii_digit() {
            return Some(c as u32);
        }
    }

    match upper.as_str() {
        "MOUSE3" => Some(MOUSE3),
        "MOUSE4" => Some(MOUSE4),
        "MOUSE5" => Some(MOUSE5),
        "SPACE" => Some(0x20),
        "INSERT" => Some(0x2D),
        "DELETE" => Some(0x2E),
        "HOME" => Some(0x24),
        "END" => Some(0x23),
        "PAGEUP" => Some(0x21),
        "PAGEDOWN" => Some(0x22),
        "PRINTSCREEN" => Some(0x2C),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_key_names() {
        assert_eq!(key_from_name("F9"), Some(0x78));
        assert_eq!(key_from_name("f12"), Some(0x7B));
        assert_eq!(key_from_name("A"), Some(0x41));
        assert_eq!(key_from_name("5"), Some(0x35));
        assert_eq!(key_from_name("Insert"), Some(0x2D));
        assert_eq!(key_from_name("nonsense"), None);
    }

    /// Rebinding depends on this: Windows refuses a combination that is
    /// already claimed, so dropping the old manager has to hand the
    /// registration back. If it did not, changing a hotkey and changing it back
    /// would leave the application with no working hotkeys at all.
    #[test]
    fn dropping_a_manager_frees_its_registration() {
        let binding = Binding {
            modifiers: Modifiers {
                ctrl: true,
                alt: true,
                shift: true,
                win: false,
            },
            // Deliberately obscure, so a real application is unlikely to hold it.
            key: key_from_name("F24").expect("F24 is a known key"),
        };

        let first = HotkeyManager::new(vec![(binding, Action::SaveClip)]);
        let Ok(first) = first else {
            // Something else on this machine owns the combination, which says
            // nothing about the behaviour under test.
            return;
        };
        drop(first);

        let second = HotkeyManager::new(vec![(binding, Action::SaveClip)]);
        assert!(
            second.is_ok(),
            "the combination was still held after the first manager was dropped"
        );
    }

    #[test]
    fn mouse_buttons_pick_the_most_specific_binding() {
        let bare = Binding {
            modifiers: Modifiers::default(),
            key: MOUSE4,
        };
        let ctrl = Binding {
            modifiers: Modifiers {
                ctrl: true,
                ..Default::default()
            },
            key: MOUSE4,
        };
        let bindings = [(bare, Action::SaveClip), (ctrl, Action::ToggleRecording)];
        let shift = Modifiers {
            shift: true,
            ..Default::default()
        };
        assert_eq!(
            mouse_action(&bindings, MOUSE4, shift),
            Some(Action::SaveClip)
        );
        assert_eq!(
            mouse_action(&bindings, MOUSE4, ctrl.modifiers),
            Some(Action::ToggleRecording)
        );
        assert_eq!(mouse_action(&bindings, MOUSE5, shift), None);
    }

    /// Auto-repeat must always be suppressed, or holding the key would fire
    /// continuously and write a clip per repeat.
    #[test]
    fn modifiers_always_suppress_auto_repeat() {
        let m = Modifiers::default().to_sys();
        assert_eq!(m.0 & MOD_NOREPEAT.0, MOD_NOREPEAT.0);
    }
}
