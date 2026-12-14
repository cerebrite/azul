use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use azul_audio::{AudioCapture, AudioSource};
use crossbeam_channel::Sender;

use crate::config::Config;
use crate::pipeline::Command;

unsafe extern "C" {
    fn vosk_set_log_level(level: c_int);
    fn vosk_model_new(path: *const c_char) -> *mut c_void;
    fn vosk_model_find_word(model: *mut c_void, word: *const c_char) -> c_int;
    fn vosk_recognizer_new_grm(model: *mut c_void, rate: f32, grammar: *const c_char) -> *mut c_void;
    fn vosk_recognizer_accept_waveform(rec: *mut c_void, data: *const c_char, len: c_int) -> c_int;
    fn vosk_recognizer_result(rec: *mut c_void) -> *const c_char;
    fn vosk_recognizer_free(rec: *mut c_void);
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
    static MODEL: OnceLock<Option<Arc<Model>>> = OnceLock::new();
    MODEL
        .get_or_init(|| {
            let dir = std::env::current_exe().ok()?.parent()?.join("vosk-model-small-en-us-0.15");
            let path = CString::new(dir.to_str()?).ok()?;
            unsafe {
                vosk_set_log_level(-1);
                let raw = vosk_model_new(path.as_ptr());
                (!raw.is_null()).then(|| Arc::new(Model(raw)))
            }
        })
        .clone()
}

pub fn knows(text: &str) -> bool {
    let Some(model) = model() else {
        return false;
    };
    let mut words = text.split_whitespace().peekable();
    words.peek().is_some()
        && words.all(|word| {
            CString::new(word).is_ok_and(|word| unsafe { vosk_model_find_word(model.0, word.as_ptr()) } != -1)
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
    let Some(model) = model() else {
        log::error!("voice clip: the Vosk model is missing");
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
        unsafe { vosk_recognizer_new_grm(model.0, capture.sample_rate as f32, grammar.as_ptr()) };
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
            vosk_recognizer_accept_waveform(recognizer, mono.as_ptr() as *const c_char, (mono.len() * 2) as c_int)
        } != 0;
        if utterance_ended {
            let json = unsafe { CStr::from_ptr(vosk_recognizer_result(recognizer)) }.to_string_lossy();
            let text = json.split("\"text\" : \"").nth(1).and_then(|rest| rest.split('"').next()).unwrap_or("");
            if format!(" {text} ").contains(&padded) {
                let _ = commands.send(Command::SaveClip);
            }
        }
    }
    unsafe { vosk_recognizer_free(recognizer) };
}
