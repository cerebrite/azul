use slint::winit_030::winit;
use slint::winit_030::WinitWindowAccessor;
use winit::platform::windows::{IconExtWindows, WindowExtWindows};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DWM_WINDOW_CORNER_PREFERENCE,
};
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetSystemMetrics, SetForegroundWindow, SM_CXSCREEN, SM_CYSCREEN,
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

pub fn centre(window: &slint::Window, side: i32) {
    let (width, height) = screen_size();
    let side = side * unsafe { GetDpiForSystem() } as i32 / 96;
    window.set_position(slint::PhysicalPosition::new((width - side) / 2, (height - side) / 2));
}

pub fn skip_taskbar(window: &slint::Window) {
    window.with_winit_window(|window| window.set_skip_taskbar(true));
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
