use std::path::Path;

use anyhow::{Context, Result};
use windows::core::PCWSTR;
use windows::Win32::Media::MediaFoundation::{
    IMFAttributes, MFAudioFormat_PCM, MFCreateAttributes, MFCreateMediaType,
    MFCreateSourceReaderFromURL, MFMediaType_Audio, MFStartup, IMFSourceReader, MFSTARTUP_LITE,
    MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_BLOCK_ALIGNMENT,
    MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE,
    MF_SOURCE_READER_ALL_STREAMS,
};

pub const RATE: u32 = 48_000;

pub fn decode(path: &Path) -> Result<Vec<Vec<i16>>> {
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    unsafe { MFStartup(0x0002_0070, MFSTARTUP_LITE) }.context("could not start Media Foundation")?;

    let wide: Vec<u16> = {
        use std::os::windows::ffi::OsStrExt;
        path.as_os_str().encode_wide().chain(Some(0)).collect()
    };

    let probe = open(&wide)?;
    let mut streams = Vec::new();
    for index in 0u32.. {
        let Ok(native) = (unsafe { probe.GetNativeMediaType(index, 0) }) else {
            break;
        };
        if unsafe { native.GetGUID(&MF_MT_MAJOR_TYPE) }.is_ok_and(|major| major == MFMediaType_Audio) {
            streams.push(index);
        }
    }

    streams.into_iter().rev().map(|index| stream_pcm(&wide, index)).collect()
}

pub fn peaks(tracks: &[Vec<i16>], duration: f64, buckets: usize) -> Vec<Vec<f32>> {
    tracks
        .iter()
        .map(|pcm| {
            let mut peaks = vec![0f32; buckets];
            for (frame, samples) in pcm.chunks_exact(2).enumerate() {
                let at = frame as f64 / RATE as f64;
                let bucket = ((at / duration * buckets as f64) as usize).min(buckets - 1);
                let level = samples.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0) as f32 / 32768.0;
                peaks[bucket] = peaks[bucket].max(level);
            }
            peaks
        })
        .collect()
}

fn open(wide: &[u16]) -> Result<IMFSourceReader> {
    let mut attributes: Option<IMFAttributes> = None;
    unsafe { MFCreateAttributes(&mut attributes, 1) }?;
    unsafe { MFCreateSourceReaderFromURL(PCWSTR(wide.as_ptr()), attributes.as_ref()) }
        .context("could not open the clip for its waveform")
}

fn stream_pcm(wide: &[u16], index: u32) -> Result<Vec<i16>> {
    let reader = open(wide)?;
    unsafe {
        reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
        reader.SetStreamSelection(index, true)?;
        let wanted = MFCreateMediaType()?;
        wanted.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        wanted.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
        wanted.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
        wanted.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE)?;
        wanted.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        wanted.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4)?;
        wanted.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, RATE * 4)?;
        reader.SetCurrentMediaType(index, None, &wanted)?;
    }

    let mut pcm = Vec::new();
    loop {
        let mut flags = 0u32;
        let mut sample = None;
        unsafe { reader.ReadSample(index, 0, None, Some(&mut flags), None, Some(&mut sample)) }?;
        if flags & 0x2 != 0 {
            break;
        }
        let Some(sample) = sample else {
            continue;
        };
        unsafe {
            let buffer = sample.ConvertToContiguousBuffer()?;
            let mut data = std::ptr::null_mut();
            let mut length = 0u32;
            buffer.Lock(&mut data, None, Some(&mut length))?;
            pcm.extend_from_slice(std::slice::from_raw_parts(data as *const i16, length as usize / 2));
            buffer.Unlock()?;
        }
    }
    Ok(pcm)
}
