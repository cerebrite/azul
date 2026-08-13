//! Hiding and restoring the window.
//!
//! Genuinely hiding a window stops it being redrawn, and with it everything the
//! interface thread does: reading hotkeys, reading the tray menu, and drawing
//! the on-screen notification. All of those matter most while the window is
//! away, so hiding it that way breaks exactly the wrong things.
//!
//! Instead the window is parked off-screen and taken out of the taskbar and
//! Alt-Tab. It is invisible and unreachable by every route a user has, but it
//! is still a live window, so the loop keeps running and a clip saved by hotkey
//! can still raise its notification.

use windows::Win32::Foundation::{HWND, LPARAM, RECT, TRUE};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowLongW, GetWindowRect, GetWindowThreadProcessId, SetForegroundWindow,
    SetWindowLongW, SetWindowPos, ShowWindow, GWL_EXSTYLE, HWND_TOP, SWP_NOACTIVATE, SWP_NOSIZE,
    SWP_NOZORDER, SW_RESTORE, SW_SHOW, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
};

/// Far enough outside any plausible desktop that the window cannot be seen,
/// while still being a position Windows accepts.
const PARKED: (i32, i32) = (-32000, -32000);

/// Finds this process's main window by walking the top-level windows.
///
/// The handle is looked up rather than plumbed through from eframe, which does
/// not expose it in a form that outlives a frame.
pub fn find_main_window() -> Option<HWND> {
    let mut found: Option<HWND> = None;

    // SAFETY: the callback matches the signature EnumWindows expects, and
    // `found` outlives the call.
    unsafe {
        let _ = EnumWindows(
            Some(enum_proc),
            LPARAM(&mut found as *mut Option<HWND> as isize),
        );
    }

    found
}

unsafe extern "system" fn enum_proc(hwnd: HWND, data: LPARAM) -> windows::core::BOOL {
    // SAFETY: `data` is the pointer handed to EnumWindows above.
    let out = unsafe { &mut *(data.0 as *mut Option<HWND>) };
    if out.is_some() {
        return TRUE;
    }

    let mut pid = 0u32;
    // SAFETY: `hwnd` comes from the enumerator and `pid` is a valid out pointer.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    // SAFETY: no arguments.
    if pid != unsafe { GetCurrentProcessId() } {
        return TRUE;
    }

    // Our own window is the one with a real size; the runtime also creates
    // message-only and helper windows that have none.
    let mut rect = RECT::default();
    // SAFETY: valid out pointer for a live window.
    if unsafe { GetWindowRect(hwnd, &mut rect) }.is_ok() {
        let width = rect.right - rect.left;
        let height = rect.bottom - rect.top;
        if width > 200 && height > 200 {
            *out = Some(hwnd);
        }
    }

    TRUE
}

/// Parks the window off-screen and removes it from the taskbar and Alt-Tab.
pub fn hide(hwnd: HWND) {
    // SAFETY: `hwnd` is a live top-level window belonging to this process.
    unsafe {
        let style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        let hidden = (style & !WS_EX_APPWINDOW.0) | WS_EX_TOOLWINDOW.0;
        SetWindowLongW(hwnd, GWL_EXSTYLE, hidden as i32);

        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOP),
            PARKED.0,
            PARKED.1,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

/// Brings the window back to the middle of the primary display.
pub fn restore(hwnd: HWND) {
    // SAFETY: `hwnd` is a live top-level window belonging to this process.
    unsafe {
        let style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        let shown = (style & !WS_EX_TOOLWINDOW.0) | WS_EX_APPWINDOW.0;
        SetWindowLongW(hwnd, GWL_EXSTYLE, shown as i32);

        let mut rect = RECT::default();
        let (width, height) = if GetWindowRect(hwnd, &mut rect).is_ok() {
            (rect.right - rect.left, rect.bottom - rect.top)
        } else {
            (560, 760)
        };

        // Centring is right whichever display it was parked from.
        let screen_width = windows::Win32::UI::WindowsAndMessaging::GetSystemMetrics(
            windows::Win32::UI::WindowsAndMessaging::SM_CXSCREEN,
        );
        let screen_height = windows::Win32::UI::WindowsAndMessaging::GetSystemMetrics(
            windows::Win32::UI::WindowsAndMessaging::SM_CYSCREEN,
        );

        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOP),
            (screen_width - width) / 2,
            (screen_height - height) / 2,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER,
        );

        let _ = ShowWindow(hwnd, SW_RESTORE);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }
}

/// Whether the window is currently parked.
pub fn is_hidden(hwnd: HWND) -> bool {
    let mut rect = RECT::default();
    // SAFETY: valid out pointer for a live window.
    if unsafe { GetWindowRect(hwnd, &mut rect) }.is_err() {
        return false;
    }
    rect.left <= PARKED.0
}
