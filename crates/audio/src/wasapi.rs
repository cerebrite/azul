//! WASAPI capture.
//!
//! Three kinds of source, all producing the same interleaved stereo output:
//! the whole render device, a single process tree, or a capture device such as
//! a microphone. Per-process capture is what makes separate game and chat
//! tracks possible without routing tricks or virtual cables.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use crossbeam_channel::{bounded, Receiver, Sender};
use serde::{Deserialize, Serialize};
use windows::core::{implement, Interface, PCWSTR};
use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::{
    eCapture, eConsole, eRender, ActivateAudioInterfaceAsync,
    IActivateAudioInterfaceAsyncOperation, IActivateAudioInterfaceCompletionHandler,
    IActivateAudioInterfaceCompletionHandler_Impl, IAudioCaptureClient, IAudioClient, IMMDevice,
    IMMDeviceEnumerator, MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK, AUDIOCLIENT_ACTIVATION_PARAMS,
    AUDIOCLIENT_ACTIVATION_PARAMS_0, AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
    AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS, PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
    PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
    WAVEFORMATEX, WAVEFORMATEXTENSIBLE, DEVICE_STATE_ACTIVE,
};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::System::Com::STGM_READ;
use windows::Win32::Media::KernelStreaming::WAVE_FORMAT_EXTENSIBLE;

/// The two waveform subtypes that matter, declared here because the `windows`
/// crate splits them across modules. Both are the format tag promoted into the
/// standard KSDATAFORMAT GUID space.
const SUBTYPE_PCM: windows::core::GUID =
    windows::core::GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
const SUBTYPE_IEEE_FLOAT: windows::core::GUID =
    windows::core::GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_MULTITHREADED,
};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};
use windows::Win32::System::Variant::VT_BLOB;

use crate::format::{self, SampleFormat, StreamFormat};

/// Where a track's audio comes from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AudioSource {
    /// Everything playing on the default output device.
    SystemLoopback,
    /// Only what one process and its children play. The process is matched on
    /// executable name, so it can be configured before the game is running.
    Process {
        /// Executable name, such as `game.exe`. Matched case-insensitively.
        executable: String,
        /// Capture everything *except* this process, which is how a "desktop
        /// minus game" track is built.
        #[serde(default)]
        exclude: bool,
    },
    /// A recording device, by endpoint ID. Empty means the Windows default.
    Microphone {
        #[serde(default)]
        device: String,
    },
}

/// A block of captured audio.
pub struct PcmChunk {
    /// Interleaved stereo, 16-bit.
    pub samples: Vec<i16>,
    /// QPC timestamp of the first frame, in 100ns units.
    pub wall_100ns: i64,
    /// True when the device reported silence, which it does instead of sending
    /// zeroes. The samples are zeroed for us, but knowing it was padding is
    /// useful for diagnostics.
    pub silent: bool,
}

/// A running capture.
pub struct AudioCapture {
    pub chunks: Receiver<PcmChunk>,
    pub sample_rate: u32,
    running: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl AudioCapture {
    /// Starts capturing `source`.
    pub fn start(source: AudioSource) -> Result<Self> {
        // The format is discovered on the capture thread, which is also where
        // COM is initialised, so the rate comes back over a channel.
        let (format_tx, format_rx) = bounded(1);
        let (chunks_tx, chunks) = bounded(64);
        let running = Arc::new(AtomicBool::new(true));
        let thread_running = running.clone();

        let handle = thread::Builder::new()
            .name("unravel-audio".into())
            .spawn(move || {
                if let Err(e) = capture_thread(source, chunks_tx, format_tx.clone(), thread_running)
                {
                    log::error!("audio capture stopped: {e:#}");
                    let _ = format_tx.try_send(Err(format!("{e:#}")));
                }
            })?;

        let sample_rate = match format_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(rate)) => rate,
            Ok(Err(e)) => bail!("{e}"),
            Err(_) => bail!("audio device did not start within five seconds"),
        };

        Ok(Self {
            chunks,
            sample_rate,
            running,
            handle: Some(handle),
        })
    }
}

impl Drop for AudioCapture {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Release);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn capture_thread(
    source: AudioSource,
    chunks: Sender<PcmChunk>,
    format_tx: Sender<std::result::Result<u32, String>>,
    running: Arc<AtomicBool>,
) -> Result<()> {
    // SAFETY: paired with CoUninitialize when the thread ends.
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
        .ok()
        .context("could not initialise COM on the audio thread")?;
    let _com = ComGuard;

    let (client, format) = open_client(&source)?;
    let _ = format_tx.try_send(Ok(format.sample_rate));

    // SAFETY: an auto-reset event with no name; the client signals it whenever
    // a buffer is ready.
    let event = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }
        .context("could not create the audio buffer event")?;
    // SAFETY: the client is initialised and the handle is valid.
    unsafe { client.SetEventHandle(event) }.context("could not attach the audio event")?;

    let capture: IAudioCaptureClient =
        unsafe { client.GetService() }.context("could not obtain the WASAPI capture interface")?;

    // SAFETY: the client is fully configured.
    unsafe { client.Start() }.context("could not start the audio client")?;

    let mut stereo = Vec::new();
    while running.load(Ordering::Acquire) {
        // A timeout rather than an infinite wait so shutdown is prompt even if
        // the device stops producing, which happens when a process-loopback
        // target exits.
        // SAFETY: `event` is a live event handle.
        if unsafe { WaitForSingleObject(event, 200) } != WAIT_OBJECT_0 {
            continue;
        }

        loop {
            // SAFETY: the capture client is live.
            match unsafe { capture.GetNextPacketSize() } {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }

            let mut data = std::ptr::null_mut();
            let mut frames = 0u32;
            let mut flags = 0u32;
            let mut position = 0u64;
            let mut qpc = 0u64;

            // SAFETY: all out parameters are valid; the buffer stays valid
            // until ReleaseBuffer.
            let acquired = unsafe {
                capture.GetBuffer(
                    &mut data,
                    &mut frames,
                    &mut flags,
                    Some(&mut position),
                    Some(&mut qpc),
                )
            };
            if acquired.is_err() {
                break;
            }

            let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
            if frames > 0 {
                let byte_len = frames as usize * format.bytes_per_frame();
                if silent {
                    // The device signals silence instead of writing zeroes, so
                    // the buffer contents are undefined and must not be read.
                    stereo.clear();
                    stereo.resize(frames as usize * 2, 0);
                } else {
                    // SAFETY: WASAPI guarantees `frames` frames of the
                    // negotiated format are readable at `data`.
                    let bytes = unsafe { std::slice::from_raw_parts(data, byte_len) };
                    format::to_stereo_i16(bytes, format, &mut stereo);
                }

                let chunk = PcmChunk {
                    samples: std::mem::take(&mut stereo),
                    wall_100ns: qpc as i64,
                    silent,
                };
                // A full channel means the consumer has stalled. Dropping the
                // oldest audio is better than blocking the device thread, which
                // would cause a glitch in every application on the system.
                if chunks.try_send(chunk).is_err() {
                    log::warn!("audio consumer is behind; dropping a buffer");
                }
            }

            // SAFETY: matches the successful GetBuffer above.
            let _ = unsafe { capture.ReleaseBuffer(frames) };
        }
    }

    // SAFETY: the client was started above.
    let _ = unsafe { client.Stop() };
    Ok(())
}

/// Opens and initialises the audio client for `source`.
fn open_client(source: &AudioSource) -> Result<(IAudioClient, StreamFormat)> {
    match source {
        AudioSource::SystemLoopback => {
            let device = default_device(true)?;
            // SAFETY: `device` is a live endpoint.
            let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }
                .context("could not activate the output device")?;
            let format = initialise_shared(&client, true)?;
            Ok((client, format))
        }
        AudioSource::Microphone { device } => {
            let device = microphone(device)?;
            // SAFETY: `device` is a live endpoint.
            let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }
                .context("could not activate the recording device")?;
            let format = initialise_shared(&client, false)?;
            Ok((client, format))
        }
        AudioSource::Process {
            executable,
            exclude,
        } => {
            let pid = find_process(executable).unwrap_or_else(std::process::id);
            let client = activate_process_loopback(pid, *exclude)?;
            let format = initialise_process_loopback(&client)?;
            Ok((client, format))
        }
    }
}

/// Shared-mode initialisation against the device's own mix format.
///
/// The mix format is used as-is rather than negotiated: shared mode does not
/// allow anything else, and matching it means no resampling is needed.
fn initialise_shared(client: &IAudioClient, loopback: bool) -> Result<StreamFormat> {
    // SAFETY: the pointer is owned by us and freed below.
    let mix = unsafe { client.GetMixFormat() }.context("could not read the device mix format")?;
    let format = describe_format(mix)?;

    let mut flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK;
    if loopback {
        flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;
    }

    // A 200 ms buffer is enough that a scheduling hiccup does not lose audio,
    // and small enough that shutdown is not noticeably delayed.
    const BUFFER_100NS: i64 = 2_000_000;
    // SAFETY: `mix` is the device's own format, which shared mode always
    // accepts.
    let result =
        unsafe { client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, BUFFER_100NS, 0, mix, None) };
    // SAFETY: `mix` came from GetMixFormat, which allocates with CoTaskMemAlloc.
    unsafe { CoTaskMemFree(Some(mix as *const _)) };
    result.context("could not initialise the audio client")?;

    Ok(format)
}

/// The virtual process-loopback device has no mix format to query, so the
/// format is stated rather than discovered.
fn initialise_process_loopback(client: &IAudioClient) -> Result<StreamFormat> {
    let format = StreamFormat {
        sample_rate: 48000,
        channels: 2,
        sample_format: SampleFormat::F32,
    };

    let wave = WAVEFORMATEX {
        wFormatTag: 3, // IEEE float
        nChannels: 2,
        nSamplesPerSec: 48000,
        nAvgBytesPerSec: 48000 * 8,
        nBlockAlign: 8,
        wBitsPerSample: 32,
        cbSize: 0,
    };

    const BUFFER_100NS: i64 = 2_000_000;
    // SAFETY: process loopback requires both the loopback and event flags, and
    // an explicit format, which is what is passed here.
    unsafe {
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
            BUFFER_100NS,
            0,
            &wave,
            None,
        )
    }
    .context("could not initialise process loopback capture")?;

    Ok(format)
}

/// Reads the sample format out of a `WAVEFORMATEX`, following the extensible
/// form's subtype when present.
fn describe_format(wave: *const WAVEFORMATEX) -> Result<StreamFormat> {
    // SAFETY: the caller passes a pointer from GetMixFormat, which is valid.
    let base = unsafe { &*wave };

    let sample_format = if base.wFormatTag == WAVE_FORMAT_EXTENSIBLE as u16 {
        // WAVEFORMATEXTENSIBLE is packed, so the GUID is copied out rather
        // than referenced in place.
        // SAFETY: the extensible tag guarantees the larger struct is present.
        let subformat = unsafe {
            std::ptr::addr_of!((*(wave as *const WAVEFORMATEXTENSIBLE)).SubFormat).read_unaligned()
        };
        if subformat == SUBTYPE_IEEE_FLOAT {
            SampleFormat::F32
        } else if subformat == SUBTYPE_PCM {
            match base.wBitsPerSample {
                16 => SampleFormat::I16,
                32 => SampleFormat::I32,
                bits => bail!("unsupported PCM sample width: {bits} bits"),
            }
        } else {
            bail!("the device uses an audio format this build cannot read");
        }
    } else {
        match (base.wFormatTag, base.wBitsPerSample) {
            (3, _) => SampleFormat::F32,
            (1, 16) => SampleFormat::I16,
            (1, 32) => SampleFormat::I32,
            (tag, bits) => bail!("unsupported audio format tag {tag} at {bits} bits"),
        }
    };

    Ok(StreamFormat {
        sample_rate: base.nSamplesPerSec,
        channels: base.nChannels,
        sample_format,
    })
}

fn default_device(render: bool) -> Result<IMMDevice> {
    // SAFETY: the enumerator is a standard in-process COM server.
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
            .context("could not create the audio device enumerator")?;

    let flow = if render { eRender } else { eCapture };
    // SAFETY: `enumerator` is live.
    unsafe { enumerator.GetDefaultAudioEndpoint(flow, eConsole) }.with_context(|| {
        if render {
            "no default output device"
        } else {
            "no default recording device"
        }
    })
}

fn microphone(id: &str) -> Result<IMMDevice> {
    if id.is_empty() {
        return default_device(false);
    }
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
            .context("could not create the audio device enumerator")?;
    let wide: Vec<u16> = id.encode_utf16().chain([0]).collect();
    unsafe { enumerator.GetDevice(PCWSTR(wide.as_ptr())) }.or_else(|_| default_device(false))
}

pub fn microphones() -> Vec<(String, String)> {
    std::thread::spawn(|| unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let list = (|| -> Result<Vec<(String, String)>> {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let devices = enumerator.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE)?;
            let mut found = Vec::new();
            for i in 0..devices.GetCount()? {
                let device = devices.Item(i)?;
                let raw = device.GetId()?;
                let id = raw.to_string()?;
                CoTaskMemFree(Some(raw.0 as *const _));
                let name = device
                    .OpenPropertyStore(STGM_READ)?
                    .GetValue(&PKEY_Device_FriendlyName)?
                    .to_string();
                found.push((id, name));
            }
            Ok(found)
        })()
        .unwrap_or_default();
        CoUninitialize();
        list
    })
    .join()
    .unwrap_or_default()
}

/// Completion handler for `ActivateAudioInterfaceAsync`, which has no
/// synchronous form.
#[implement(IActivateAudioInterfaceCompletionHandler)]
struct ActivationHandler {
    done: HANDLE,
}

impl IActivateAudioInterfaceCompletionHandler_Impl for ActivationHandler_Impl {
    fn ActivateCompleted(
        &self,
        _operation: windows_core::Ref<IActivateAudioInterfaceAsyncOperation>,
    ) -> windows_core::Result<()> {
        // The result is collected by the waiting thread; this only has to wake
        // it up.
        // SAFETY: `done` is an event handle owned by this struct.
        unsafe {
            let _ = SetEvent(self.done);
        }
        Ok(())
    }
}

/// Activates an audio client bound to one process tree.
fn activate_process_loopback(pid: u32, exclude: bool) -> Result<IAudioClient> {
    let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: pid,
                ProcessLoopbackMode: if exclude {
                    PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE
                } else {
                    PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE
                },
            },
        },
    };

    // The parameters travel as a blob inside a PROPVARIANT. The variant points
    // at `params` rather than owning a copy, so it must never be cleared:
    // PropVariantClear would hand a stack address to the COM allocator and
    // corrupt the heap. ManuallyDrop is what keeps that from running.
    let mut activation = std::mem::ManuallyDrop::new(PROPVARIANT::default());
    // SAFETY: the union member written below matches the VT_BLOB tag, and
    // `params` outlives the activation call.
    unsafe {
        let inner = &mut *activation.Anonymous.Anonymous;
        inner.vt = VT_BLOB;
        inner.Anonymous.blob.cbSize = size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32;
        inner.Anonymous.blob.pBlobData = &mut params as *mut _ as *mut u8;
    }

    // SAFETY: an auto-reset event used only by the handler below.
    let done = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }
        .context("could not create the activation event")?;
    let handler: IActivateAudioInterfaceCompletionHandler = ActivationHandler { done }.into();

    // SAFETY: every argument outlives the call, and the handler keeps the event
    // alive until it fires.
    let operation: IActivateAudioInterfaceAsyncOperation = unsafe {
        ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&*activation as *const PROPVARIANT),
            &handler,
        )
    }
    .context("per-process audio capture is not available on this version of Windows")?;

    // SAFETY: the handler signals this event when activation finishes.
    if unsafe { WaitForSingleObject(done, 5000) } != WAIT_OBJECT_0 {
        bail!("timed out activating per-process audio capture");
    }

    let mut result = windows::core::HRESULT(0);
    let mut interface: Option<windows::core::IUnknown> = None;
    // SAFETY: both out parameters are valid.
    unsafe { operation.GetActivateResult(&mut result, &mut interface) }
        .context("could not read the activation result")?;
    result
        .ok()
        .context("the system refused per-process audio capture")?;

    interface
        .context("activation produced no audio client")?
        .cast()
        .context("activation produced something other than an audio client")
}

/// Finds a running process by executable name.
pub fn find_process(executable: &str) -> Option<u32> {
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };

    // SAFETY: a process snapshot with no owning process id.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }.ok()?;

    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };

    let wanted = executable.to_ascii_lowercase();
    let mut matches: Vec<(u32, u32)> = Vec::new();
    // SAFETY: `entry.dwSize` is set as the API requires.
    let mut ok = unsafe { Process32FirstW(snapshot, &mut entry) }.is_ok();
    while ok {
        let end = entry
            .szExeFile
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(entry.szExeFile.len());
        let name = String::from_utf16_lossy(&entry.szExeFile[..end]);
        if name.to_ascii_lowercase() == wanted {
            matches.push((entry.th32ProcessID, entry.th32ParentProcessID));
        }
        // SAFETY: `snapshot` is still live.
        ok = unsafe { Process32NextW(snapshot, &mut entry) }.is_ok();
    }

    matches
        .iter()
        .find(|(_, parent)| !matches.iter().any(|(pid, _)| pid == parent))
        .map(|(pid, _)| *pid)
}

/// Balances `CoInitializeEx` for the lifetime of the capture thread.
struct ComGuard;

impl Drop for ComGuard {
    fn drop(&mut self) {
        // SAFETY: paired with the CoInitializeEx at the top of the thread.
        unsafe { CoUninitialize() };
    }
}
