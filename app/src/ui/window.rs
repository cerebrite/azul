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
    EnumWindows, GetSystemMetrics, GetWindowLongW, GetWindowRect, GetWindowThreadProcessId,
    IsWindowVisible, SetForegroundWindow, SetWindowLongW, SetWindowPos, ShowWindow, GWL_EXSTYLE,
    HWND_TOP, SM_CXSCREEN, SM_CYSCREEN, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SW_RESTORE,
    SW_SHOW, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
};

/// Far enough outside any plausible desktop that the window cannot be seen,
/// while still being a position Windows accepts.
const PARKED: (i32, i32) = (-32000, -32000);

/// Finds this process's main window by walking the top-level windows.
///
/// The handle is looked up rather than plumbed through from eframe, which does
/// not expose it in a form that outlives a frame.
///
/// "First window of the right process" is not enough: the tray icon and the
/// windowing layer both create their own top-level windows, and one of those
/// comes first. The largest visible one is the real window.
pub fn find_main_window() -> Option<HWND> {
    let mut best = Candidate::default();

    // SAFETY: the callback matches the signature EnumWindows expects, and
    // `best` outlives the call.
    unsafe {
        let _ = EnumWindows(
            Some(enum_proc),
            LPARAM(&mut best as *mut Candidate as isize),
        );
    }

    best.hwnd
}

#[derive(Default)]
struct Candidate {
    hwnd: Option<HWND>,
    area: i64,
}

unsafe extern "system" fn enum_proc(hwnd: HWND, data: LPARAM) -> windows::core::BOOL {
    // SAFETY: `data` is the pointer handed to EnumWindows above.
    let best = unsafe { &mut *(data.0 as *mut Candidate) };

    let mut pid = 0u32;
    // SAFETY: `hwnd` comes from the enumerator and `pid` is a valid out pointer.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    // SAFETY: no arguments.
    if pid != unsafe { GetCurrentProcessId() } {
        return TRUE;
    }

    // SAFETY: `hwnd` is live for the duration of the callback.
    if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
        return TRUE;
    }

    let mut rect = RECT::default();
    // SAFETY: valid out pointer for a live window.
    if unsafe { GetWindowRect(hwnd, &mut rect) }.is_err() {
        return TRUE;
    }

    let area = (rect.right - rect.left) as i64 * (rect.bottom - rect.top) as i64;
    if area > best.area {
        best.area = area;
        best.hwnd = Some(hwnd);
    }

    TRUE
}

/// Size of the overlay window when it is fully out.
pub const OVERLAY_SIZE: (i32, i32) = (1100, 640);

/// Size of the primary display.
pub fn screen_size() -> (i32, i32) {
    // SAFETY: no arguments, and both metrics always exist.
    unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) }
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

/// Brings the window back and puts it in front.
pub fn restore(hwnd: HWND) {
    // SAFETY: `hwnd` is a live top-level window belonging to this process.
    unsafe {
        let _ = ShowWindow(hwnd, SW_RESTORE);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }
}
