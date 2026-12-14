use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use azul_audio::{AudioCapture, AudioSource};
use crossbeam_channel::Sender;
use parking_lot::Mutex;
use windows::core::{PCSTR, PCWSTR};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW, SetDllDirectoryW};

use crate::config::Config;
use crate::pipeline::Command;

struct Api {
    set_log_level: unsafe extern "C" fn(c_int),
    model_new: unsafe extern "C" fn(*const c_char) -> *mut c_void,
    model_find_word: unsafe extern "C" fn(*mut c_void, *const c_char) -> c_int,
    recognizer_new_grm: unsafe extern "C" fn(*mut c_void, f32, *const c_char) -> *mut c_void,
    recognizer_accept_waveform: unsafe extern "C" fn(*mut c_void, *const c_char, c_int) -> c_int,
    recognizer_result: unsafe extern "C" fn(*mut c_void) -> *const c_char,
    recognizer_free: unsafe extern "C" fn(*mut c_void),
}

macro_rules! symbol {
    ($lib:expr, $name:literal) => {
        std::mem::transmute(GetProcAddress($lib, PCSTR(concat!($name, "\0").as_ptr()))?)
    };
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

pub const MODEL_NAME: &str = "vosk-model-small-en-us-0.15";

pub fn dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_default().join("azul").join("vosk")
}

pub fn installed() -> bool {
    dir().join("libvosk.dll").exists() && dir().join(MODEL_NAME).exists()
}

fn api() -> Option<&'static Api> {
    static API: OnceLock<Api> = OnceLock::new();
    if API.get().is_none() {
        let folder = dir();
        let search = wide(&folder);
        let dll = wide(&folder.join("libvosk.dll"));
        let loaded = unsafe {
            SetDllDirectoryW(PCWSTR(search.as_ptr())).ok()?;
            let lib = LoadLibraryW(PCWSTR(dll.as_ptr())).ok()?;
            Api {
                set_log_level: symbol!(lib, "vosk_set_log_level"),
                model_new: symbol!(lib, "vosk_model_new"),
                model_find_word: symbol!(lib, "vosk_model_find_word"),
                recognizer_new_grm: symbol!(lib, "vosk_recognizer_new_grm"),
                recognizer_accept_waveform: symbol!(lib, "vosk_recognizer_accept_waveform"),
                recognizer_result: symbol!(lib, "vosk_recognizer_result"),
                recognizer_free: symbol!(lib, "vosk_recognizer_free"),
            }
        };
        let _ = API.set(loaded);
    }
    API.get()
}

const DECOYS: [&str; 10] = [
    "clip that",
    "a clip that",
    "as a clip that",
    "also click that",
    "flip that",
    "also flip that",
    "hold on flip that",
    "bro clip that",
    "i saw you clip that",
    "i will clip that later",
];

pub struct Model(*mut c_void);

unsafe impl Send for Model {}
unsafe impl Sync for Model {}

pub fn model() -> Option<Arc<Model>> {
    static MODEL: Mutex<Option<Arc<Model>>> = Mutex::new(None);
    let mut slot = MODEL.lock();
    if slot.is_none() {
        let api = api()?;
        let path = CString::new(dir().join(MODEL_NAME).to_str()?).ok()?;
        unsafe {
            (api.set_log_level)(-1);
            let raw = (api.model_new)(path.as_ptr());
            *slot = (!raw.is_null()).then(|| Arc::new(Model(raw)));
        }
    }
    slot.clone()
}

pub fn knows(text: &str) -> bool {
    let (Some(api), Some(model)) = (api(), model()) else {
        return false;
    };
    let mut words = text.split_whitespace().peekable();
    words.peek().is_some()
        && words.all(|word| {
            CString::new(word).is_ok_and(|word| unsafe { (api.model_find_word)(model.0, word.as_ptr()) } != -1)
        })
}

pub struct Listener {
    running: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl Listener {
    pub fn start(config: &Config, commands: Sender<Command>) -> Self {
        let wake = config.general.wake_word.to_lowercase();
        let device = config
            .audio
            .tracks
            .iter()
            .find_map(|track| match &track.source {
                AudioSource::Microphone { device } => Some(device.clone()),
                _ => None,
            })
            .unwrap_or_default();
        let running = Arc::new(AtomicBool::new(true));
        let flag = running.clone();
        let handle = thread::Builder::new()
            .name("azul-voice".into())
            .spawn(move || listen(wake, device, commands, flag))
            .ok();
        Self { running, handle }
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Release);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn listen(wake: String, device: String, commands: Sender<Command>, running: Arc<AtomicBool>) {
    let (Some(api), Some(model)) = (api(), model()) else {
        log::error!("voice clip: Vosk is not installed");
        return;
    };
    let capture = match AudioCapture::start(AudioSource::Microphone { device }) {
        Ok(capture) => capture,
        Err(e) => return log::error!("voice clip: no microphone: {e:#}"),
    };
    let trigger = format!("{wake} clip that");
    let phrases: Vec<String> = std::iter::once(trigger.clone())
        .chain(DECOYS.iter().filter(|decoy| **decoy != trigger).map(|decoy| decoy.to_string()))
        .chain(["[unk]".to_string()])
        .map(|phrase| format!("\"{phrase}\""))
        .collect();
    let grammar = CString::new(format!("[{}]", phrases.join(","))).unwrap();
    let recognizer =
        unsafe { (api.recognizer_new_grm)(model.0, capture.sample_rate as f32, grammar.as_ptr()) };
    let padded = format!(" {trigger} ");
    while running.load(Ordering::Acquire) {
        let Ok(chunk) = capture.chunks.recv_timeout(Duration::from_millis(200)) else {
            continue;
        };
        let mono: Vec<i16> = chunk
            .samples
            .chunks_exact(2)
            .map(|pair| ((pair[0] as i32 + pair[1] as i32) / 2) as i16)
            .collect();
        let utterance_ended = unsafe {
            (api.recognizer_accept_waveform)(recognizer, mono.as_ptr() as *const c_char, (mono.len() * 2) as c_int)
        } != 0;
        if utterance_ended {
            let json = unsafe { CStr::from_ptr((api.recognizer_result)(recognizer)) }.to_string_lossy();
            let text = json.split("\"text\" : \"").nth(1).and_then(|rest| rest.split('"').next()).unwrap_or("");
            if format!(" {text} ").contains(&padded) {
                let _ = commands.send(Command::SaveClip);
            }
        }
    }
    unsafe { (api.recognizer_free)(recognizer) };
}
