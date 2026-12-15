//! Enumerating things worth recording: displays and top-level windows.

use std::ffi::c_void;

use windows::core::BOOL;
use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT, TRUE};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW,
};

/// `MONITORINFOF_PRIMARY` from WinUser.h; the `windows` crate does not surface it.
const MONITORINFOF_PRIMARY: u32 = 1;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindowLongW, GetWindowTextLengthW, GetWindowTextW,
    GetWindowThreadProcessId, IsWindowVisible, GWL_EXSTYLE, WS_EX_TOOLWINDOW,
};

use crate::wgc::CaptureTarget;

/// A display that can be captured.
#[derive(Debug, Clone)]
pub struct MonitorInfo {
    pub handle: HMONITOR,
    /// Device name such as `\\.\DISPLAY1`.
    pub device_name: String,
    pub width: u32,
    pub height: u32,
    pub is_primary: bool,
}

impl MonitorInfo {
    pub fn target(&self) -> CaptureTarget {
        CaptureTarget::Monitor(self.handle)
    }
}

/// A top-level window that can be captured.
#[derive(Debug, Clone)]
pub struct WindowInfo {
    pub handle: HWND,
    pub title: String,
    pub process: String,
    pub class: String,
}

impl WindowInfo {
    pub fn target(&self) -> CaptureTarget {
        CaptureTarget::Window(self.handle)
    }
}

/// Lists all displays, primary first.
pub fn monitors() -> Vec<MonitorInfo> {
    let mut found: Vec<MonitorInfo> = Vec::new();

    // SAFETY: the callback matches the signature EnumDisplayMonitors expects and
    // `found` outlives the call.
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(monitor_proc),
            LPARAM(&mut found as *mut Vec<MonitorInfo> as isize),
        );
    }

    found.sort_by_key(|m| (!m.is_primary, m.device_name.clone()));
    found
}

unsafe extern "system" fn monitor_proc(
    monitor: HMONITOR,
    _hdc: HDC,
    _rect: *mut RECT,
    data: LPARAM,
) -> BOOL {
    // SAFETY: `data` is the pointer handed to EnumDisplayMonitors above.
    let out = unsafe { &mut *(data.0 as *mut Vec<MonitorInfo>) };

    let mut info = MONITORINFOEXW {
        monitorInfo: MONITORINFO {
            cbSize: size_of::<MONITORINFOEXW>() as u32,
            ..Default::default()
        },
        ..Default::default()
    };
    // SAFETY: `info` is sized as the API requires.
    let ok = unsafe { GetMonitorInfoW(monitor, &mut info as *mut _ as *mut MONITORINFO) };
    if ok.as_bool() {
        let rect = info.monitorInfo.rcMonitor;
        let name_end = info
            .szDevice
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(info.szDevice.len());
        out.push(MonitorInfo {
            handle: monitor,
            device_name: String::from_utf16_lossy(&info.szDevice[..name_end]),
            width: (rect.right - rect.left).max(0) as u32,
            height: (rect.bottom - rect.top).max(0) as u32,
            is_primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
        });
    }
    TRUE
}

/// Lists top-level windows that are plausible capture targets: visible, titled,
/// not tool windows, and not cloaked (which covers suspended UWP apps and
/// windows on other virtual desktops).
pub fn windows() -> Vec<WindowInfo> {
    let mut found: Vec<WindowInfo> = Vec::new();

    // SAFETY: the callback matches EnumWindows' signature and `found` outlives
    // the call.
    unsafe {
        let _ = EnumWindows(
            Some(window_proc),
            LPARAM(&mut found as *mut Vec<WindowInfo> as isize),
        );
    }

    found
}

unsafe extern "system" fn window_proc(hwnd: HWND, data: LPARAM) -> BOOL {
    // SAFETY: `data` is the pointer handed to EnumWindows above.
    let out = unsafe { &mut *(data.0 as *mut Vec<WindowInfo>) };

    // SAFETY: `hwnd` is supplied by the enumerator and is live for this call.
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            return TRUE;
        }
        if GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0 {
            return TRUE;
        }

        let mut cloaked: u32 = 0;
        let _ = DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut c_void,
            size_of::<u32>() as u32,
        );
        if cloaked != 0 {
            return TRUE;
        }

        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return TRUE;
        }
        let mut buf = vec![0u16; len as usize + 1];
        let written = GetWindowTextW(hwnd, &mut buf);
        if written <= 0 {
            return TRUE;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let mut class = [0u16; 256];
        let class_len = GetClassNameW(hwnd, &mut class).max(0) as usize;
        out.push(WindowInfo {
            handle: hwnd,
            title: String::from_utf16_lossy(&buf[..written as usize]),
            process: process_name(pid),
            class: String::from_utf16_lossy(&class[..class_len]),
        });
    }

    TRUE
}

fn process_name(pid: u32) -> String {
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let named = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        );
        let _ = CloseHandle(handle);
        if named.is_err() {
            return String::new();
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        path.rsplit('\\').next().unwrap_or_default().to_string()
    }
}
