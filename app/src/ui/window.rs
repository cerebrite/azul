use slint::winit_030::winit;
use slint::winit_030::WinitWindowAccessor;
use winit::platform::windows::{IconExtWindows, WindowExtWindows};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::Foundation::{COLORREF, HWND};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DWM_WINDOW_CORNER_PREFERENCE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetSystemMetrics, GetWindowLongPtrW, SetForegroundWindow,
    SetLayeredWindowAttributes, SetWindowLongPtrW, SetWindowPos, GWL_EXSTYLE, HWND_TOPMOST,
    LWA_ALPHA, SM_CXSCREEN, SM_CYSCREEN, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
};

fn handle(window: &winit::window::Window) -> HWND {
    match window.window_handle().unwrap().as_raw() {
        RawWindowHandle::Win32(handle) => HWND(handle.hwnd.get() as *mut _),
        _ => unreachable!(),
    }
}

pub fn hwnd(window: &slint::Window) -> Option<HWND> {
    window.with_winit_window(handle)
}

pub fn screen_size() -> (i32, i32) {
    unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) }
}

pub fn is_foreground(window: &slint::Window) -> bool {
    hwnd(window).is_some_and(|hwnd| unsafe { GetForegroundWindow() == hwnd })
}

pub fn foreground(window: &slint::Window) {
    if let Some(hwnd) = hwnd(window) {
        unsafe {
            let _ = SetForegroundWindow(hwnd);
        }
    }
}

pub fn drag(window: &slint::Window) {
    window.with_winit_window(|window| window.drag_window());
}

fn round(hwnd: HWND) {
    let preference = DWMWCP_ROUND;
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &preference as *const DWM_WINDOW_CORNER_PREFERENCE as *const _,
            size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        );
    }
}

pub fn prepare_main(window: &slint::Window) {
    window.with_winit_window(|window| {
        let icon = winit::window::Icon::from_resource(1, None).ok();
        window.set_window_icon(icon.clone());
        window.set_taskbar_icon(icon);
        round(handle(window));
    });
}

pub fn prepare_toast(window: &slint::Window) {
    window.with_winit_window(|window| window.set_skip_taskbar(true));
    let hwnd = hwnd(window).unwrap();
    round(hwnd);
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let toast = WS_EX_TRANSPARENT.0
            | WS_EX_LAYERED.0
            | WS_EX_NOACTIVATE.0
            | WS_EX_TOPMOST.0
            | WS_EX_TOOLWINDOW.0;
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style | toast as isize);
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
    set_alpha(hwnd, 0);
}

pub fn set_alpha(hwnd: HWND, alpha: u8) {
    unsafe {
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA);
    }
}
