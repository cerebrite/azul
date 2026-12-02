use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::Result;
use windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioClient, IAudioRenderClient, IMMDeviceEnumerator, MMDeviceEnumerator,
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, WAVEFORMATEX, WAVE_FORMAT_PCM,
};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED};

pub struct Playback {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl Playback {
    pub fn start(tracks: Arc<Vec<Vec<i16>>>, audible: Arc<Mutex<Vec<bool>>>, rate: u32, from: f64) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let handle = std::thread::Builder::new()
            .name("unravel-playback".into())
            .spawn(move || {
                if let Err(e) = render(&tracks, &audible, rate, from, &flag) {
                    log::warn!("audio playback failed: {e:#}");
                }
            })
            .ok();
        Self { stop, handle }
    }
}

impl Drop for Playback {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn render(tracks: &[Vec<i16>], audible: &Mutex<Vec<bool>>, rate: u32, from: f64, stop: &AtomicBool) -> Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: 2,
            nSamplesPerSec: rate,
            nAvgBytesPerSec: rate * 4,
            nBlockAlign: 4,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            1_000_000,
            0,
            &format,
            None,
        )?;
        let size = client.GetBufferSize()?;
        let output: IAudioRenderClient = client.GetService()?;
        client.Start()?;

        let mut at = (from * rate as f64) as usize * 2;
        while !stop.load(Ordering::SeqCst) {
            let free = size - client.GetCurrentPadding()?;
            if free > 0 {
                let out = std::slice::from_raw_parts_mut(output.GetBuffer(free)? as *mut i16, free as usize * 2);
                let keep = audible.lock().unwrap().clone();
                for (i, sample) in out.iter_mut().enumerate() {
                    let mixed: i32 = tracks
                        .iter()
                        .enumerate()
                        .filter(|(t, _)| keep.get(*t).copied().unwrap_or(false))
                        .map(|(_, pcm)| pcm.get(at + i).copied().unwrap_or(0) as i32)
                        .sum();
                    *sample = mixed.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
                }
                at += out.len();
                output.ReleaseBuffer(free, 0)?;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        client.Stop()?;
    }
    Ok(())
}
