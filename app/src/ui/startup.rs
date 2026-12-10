use azul_core::config::GeneralConfig;
use windows::core::{w, PCWSTR};
use windows::Win32::System::Registry::{
    RegDeleteKeyValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ,
};

const RUN: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const NAME: PCWSTR = w!("azul");

pub fn apply(general: &GeneralConfig) {
    unsafe {
        if !general.launch_on_startup {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, NAME);
            return;
        }
        let exe = std::env::current_exe().unwrap_or_default();
        let mut command = format!("\"{}\"", exe.display());
        if general.start_minimized {
            command.push_str(" --minimized");
        }
        let data: Vec<u16> = command.encode_utf16().chain(Some(0)).collect();
        let _ = RegSetKeyValueW(
            HKEY_CURRENT_USER,
            RUN,
            NAME,
            REG_SZ.0,
            Some(data.as_ptr().cast()),
            (data.len() * 2) as u32,
        );
    }
}
