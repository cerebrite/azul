//! AAC encoding through the Media Foundation encoder that ships with Windows.
//!
//! Using the system encoder keeps the binary free of a bundled codec, and the
//! Media Foundation AAC-LC encoder is present on every supported version of
//! Windows.

use anyhow::{bail, Context, Result};
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED};
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFMediaType, IMFSample, IMFTransform, MFCreateMediaType, MFCreateMemoryBuffer,
    MFCreateSample,
    MFMediaType_Audio, MFStartup, MFTEnumEx, MFAudioFormat_AAC, MFAudioFormat_PCM,
    MFT_CATEGORY_AUDIO_ENCODER, MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT,
    MFT_MESSAGE_COMMAND_DRAIN, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_END_OF_STREAM, MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_DATA_BUFFER,
    MFT_REGISTER_TYPE_INFO, MF_E_TRANSFORM_NEED_MORE_INPUT, MF_MT_AAC_PAYLOAD_TYPE,
    MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_BLOCK_ALIGNMENT,
    MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE,
    MFSTARTUP_LITE,
};

/// One encoded AAC frame.
#[derive(Debug, Clone)]
pub struct AacPacket {
    pub data: Vec<u8>,
    /// Timestamp in 100ns units, carried through from the input.
    pub timestamp_100ns: i64,
    /// Frames of audio this packet represents, always 1024 for AAC-LC.
    pub frames: u32,
}

/// AAC-LC always codes 1024 samples per channel per frame.
pub const FRAMES_PER_PACKET: u32 = 1024;

pub struct AacEncoder {
    transform: IMFTransform,
    sample_rate: u32,
    channels: u16,
    /// Samples not yet forming a whole AAC frame.
    pending: Vec<i16>,
    /// Timestamp of the first sample sitting in `pending`.
    pending_start_100ns: i64,
    /// Set once the first input has been accepted, so the encoder is only
    /// drained when it has something to drain.
    started: bool,
}

impl AacEncoder {
    /// Creates an encoder for interleaved 16-bit input at `sample_rate`.
    ///
    /// `bitrate` is in bits per second; the Media Foundation encoder only
    /// accepts a fixed set of values and the nearest supported one is used.
    pub fn new(sample_rate: u32, channels: u16, bitrate: u32) -> Result<Self> {
        // Media Foundation transforms are COM objects, so the calling thread
        // must be in an apartment before any of this is touched. Skipping it
        // does not fail cleanly — it faults later, once samples start flowing.
        init_com_for_thread();

        // Safe to call repeatedly; Media Foundation reference counts startup.
        // SAFETY: MFSTARTUP_LITE skips the sockets layer we do not use.
        unsafe { MFStartup(crate::aac::MF_VERSION, MFSTARTUP_LITE) }
            .context("could not start Media Foundation")?;

        let channels = channels.clamp(1, 2);
        let transform = create_encoder()?;

        // Output type must be set before input type on this transform.
        let output = create_output_type(sample_rate, channels, bitrate)?;
        // SAFETY: stream 0 is the only output stream of the AAC encoder.
        unsafe { transform.SetOutputType(0, &output, 0) }
            .context("the AAC encoder rejected the requested output format")?;

        let input = create_input_type(sample_rate, channels)?;
        // SAFETY: stream 0 is the only input stream.
        unsafe { transform.SetInputType(0, &input, 0) }
            .context("the AAC encoder rejected 16-bit PCM input")?;

        // SAFETY: the transform is fully configured.
        unsafe {
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        }

        Ok(Self {
            transform,
            sample_rate,
            channels,
            pending: Vec::new(),
            pending_start_100ns: 0,
            started: false,
        })
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn channels(&self) -> u16 {
        self.channels
    }

    /// The AudioSpecificConfig describing this stream, for the MP4 sample entry.
    pub fn audio_specific_config(&self) -> Result<Vec<u8>> {
        crate::format::audio_specific_config(self.sample_rate, self.channels)
            .with_context(|| format!("AAC cannot represent {} Hz", self.sample_rate))
    }

    /// Encodes interleaved 16-bit samples, returning whatever frames complete.
    ///
    /// `timestamp_100ns` is the time of the first sample in `samples`. Input is
    /// buffered until a whole AAC frame is available, so a call may return
    /// nothing.
    pub fn encode(&mut self, samples: &[i16], timestamp_100ns: i64) -> Result<Vec<AacPacket>> {
        if self.pending.is_empty() {
            self.pending_start_100ns = timestamp_100ns;
        }
        self.pending.extend_from_slice(samples);

        let per_packet = FRAMES_PER_PACKET as usize * self.channels as usize;
        let mut packets = Vec::new();

        while self.pending.len() >= per_packet {
            let block: Vec<i16> = self.pending.drain(..per_packet).collect();
            let stamp = self.pending_start_100ns;
            // Advance the running timestamp by exactly one AAC frame so the
            // track stays on the sample clock rather than drifting with however
            // the device happened to chunk its buffers.
            self.pending_start_100ns += self.frame_duration_100ns();

            self.submit(&block, stamp)?;
            packets.extend(self.drain_output()?);
        }

        Ok(packets)
    }

    /// Flushes buffered audio and returns the last packets.
    pub fn finish(&mut self) -> Result<Vec<AacPacket>> {
        if !self.started {
            return Ok(Vec::new());
        }

        // A partial frame is padded with silence rather than dropped, so the
        // track does not end early.
        let per_packet = FRAMES_PER_PACKET as usize * self.channels as usize;
        if !self.pending.is_empty() {
            let mut block = std::mem::take(&mut self.pending);
            block.resize(per_packet, 0);
            let stamp = self.pending_start_100ns;
            self.submit(&block, stamp)?;
        }

        // SAFETY: the transform is streaming, which these messages require.
        unsafe {
            self.transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0)?;
            self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)?;
        }

        self.drain_output()
    }

    fn frame_duration_100ns(&self) -> i64 {
        FRAMES_PER_PACKET as i64 * 10_000_000 / self.sample_rate.max(1) as i64
    }

    fn submit(&mut self, samples: &[i16], timestamp_100ns: i64) -> Result<()> {
        let byte_len = std::mem::size_of_val(samples);

        // SAFETY: a fresh buffer of the requested size.
        let buffer = unsafe { MFCreateMemoryBuffer(byte_len as u32) }
            .context("could not allocate an encoder input buffer")?;

        // SAFETY: the buffer is not locked elsewhere, and the pointer is valid
        // for `byte_len` bytes until Unlock.
        unsafe {
            let mut data = std::ptr::null_mut();
            buffer.Lock(&mut data, None, None)?;
            std::ptr::copy_nonoverlapping(samples.as_ptr() as *const u8, data, byte_len);
            buffer.Unlock()?;
            buffer.SetCurrentLength(byte_len as u32)?;
        }

        // SAFETY: a fresh sample carrying the buffer above.
        let sample: IMFSample =
            unsafe { MFCreateSample() }.context("could not allocate an encoder sample")?;
        // SAFETY: `sample` and `buffer` are both live.
        unsafe {
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(timestamp_100ns)?;
            sample.SetSampleDuration(self.frame_duration_100ns())?;
        }

        // SAFETY: stream 0 with no flags, as the transform requires.
        unsafe { self.transform.ProcessInput(0, &sample, 0) }
            .context("the AAC encoder rejected an input sample")?;
        self.started = true;
        Ok(())
    }

    fn drain_output(&mut self) -> Result<Vec<AacPacket>> {
        let mut packets = Vec::new();

        loop {
            // The Windows AAC encoder does not advertise
            // MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, so the output sample has to
            // be allocated here. Handing it a null sample faults inside the
            // transform rather than returning an error.
            // SAFETY: stream 0 is the only output stream.
            let stream_info = unsafe { self.transform.GetOutputStreamInfo(0) }
                .context("could not query the AAC encoder output size")?;

            // SAFETY: a fresh buffer of the size the transform asked for.
            let buffer = unsafe { MFCreateMemoryBuffer(stream_info.cbSize.max(1)) }
                .context("could not allocate an encoder output buffer")?;
            // SAFETY: a fresh sample carrying that buffer.
            let output_sample: IMFSample =
                unsafe { MFCreateSample() }.context("could not allocate an output sample")?;
            // SAFETY: both objects are live and unowned elsewhere.
            unsafe { output_sample.AddBuffer(&buffer) }?;

            let mut buffers = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: std::mem::ManuallyDrop::new(Some(output_sample.clone())),
                dwStatus: 0,
                pEvents: std::mem::ManuallyDrop::new(None),
            }];
            let mut status = 0u32;

            // SAFETY: the descriptor array is valid and carries a sample the
            // transform can write into.
            let result = unsafe { self.transform.ProcessOutput(0, &mut buffers, &mut status) };

            // The descriptor's sample and event fields are manually managed;
            // dropping them here balances the ManuallyDrop above.
            // SAFETY: both fields were initialised by us and are not used again.
            unsafe {
                std::mem::ManuallyDrop::drop(&mut buffers[0].pSample);
                std::mem::ManuallyDrop::drop(&mut buffers[0].pEvents);
            }

            if let Err(e) = result {
                if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT {
                    break;
                }
                return Err(e).context("the AAC encoder failed to produce output");
            }

            let sample = output_sample;

            // SAFETY: `sample` is a live output sample from the transform.
            let (data, timestamp) = unsafe {
                let buffer = sample.ConvertToContiguousBuffer()?;
                let mut ptr = std::ptr::null_mut();
                let mut length = 0u32;
                buffer.Lock(&mut ptr, None, Some(&mut length))?;
                let data = std::slice::from_raw_parts(ptr, length as usize).to_vec();
                buffer.Unlock()?;
                (data, sample.GetSampleTime().unwrap_or(0))
            };

            if !data.is_empty() {
                packets.push(AacPacket {
                    data,
                    timestamp_100ns: timestamp,
                    frames: FRAMES_PER_PACKET,
                });
            }
        }

        Ok(packets)
    }
}

/// Media Foundation version constant, as `MFStartup` expects it.
const MF_VERSION: u32 = 0x0002_0070;

/// Joins the multithreaded apartment for the calling thread.
///
/// Deliberately never paired with `CoUninitialize`: the encoder's COM objects
/// may outlive any particular scope, and leaving the apartment while they are
/// alive is what causes hard-to-place faults. Leaking one apartment reference
/// for the life of the process is the conventional trade.
fn init_com_for_thread() {
    // SAFETY: no arguments beyond the threading model.
    let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    // RPC_E_CHANGED_MODE means the thread is already in a single-threaded
    // apartment, which Media Foundation also accepts.
    if hr.is_err() && hr != windows::Win32::Foundation::RPC_E_CHANGED_MODE {
        log::warn!("could not join a COM apartment: {hr:?}");
    }
}

fn create_encoder() -> Result<IMFTransform> {
    let output_info = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Audio,
        guidSubtype: MFAudioFormat_AAC,
    };

    // Only synchronous transforms are requested: the asynchronous model would
    // add an event loop for no benefit at audio data rates.
    let mut activates: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;

    // SAFETY: the type descriptor outlives the call, and both out parameters
    // are valid. The returned array is allocated by Media Foundation and freed
    // below.
    unsafe {
        MFTEnumEx(
            MFT_CATEGORY_AUDIO_ENCODER,
            MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER,
            None,
            Some(&output_info),
            &mut activates,
            &mut count,
        )
    }
    .context("could not enumerate audio encoders")?;

    if count == 0 || activates.is_null() {
        bail!("this system has no AAC encoder");
    }

    // SAFETY: Media Foundation returned `count` entries at `activates`.
    let first = unsafe { (*activates).clone() };
    // Release every entry, then the array itself, regardless of which one is used.
    for index in 0..count as usize {
        // SAFETY: each slot holds an interface Media Foundation handed over.
        unsafe { std::ptr::drop_in_place(activates.add(index)) };
    }
    // SAFETY: the array came from MFTEnumEx, which allocates with CoTaskMemAlloc.
    unsafe { CoTaskMemFree(Some(activates as *const _)) };

    let activate = first.context("the encoder list held no usable entry")?;
    // SAFETY: `activate` is a live activation object.
    unsafe { activate.ActivateObject::<IMFTransform>() }
        .context("could not create the AAC encoder")
}

fn create_output_type(sample_rate: u32, channels: u16, bitrate: u32) -> Result<IMFMediaType> {
    // SAFETY: creates an empty media type.
    let media_type = unsafe { MFCreateMediaType() }.context("could not create a media type")?;

    let bytes_per_second = nearest_supported_bitrate(bitrate) / 8;

    // SAFETY: every attribute below is valid for an AAC media type.
    unsafe {
        media_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        media_type.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
        media_type.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        media_type.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, sample_rate)?;
        media_type.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels as u32)?;
        media_type.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, bytes_per_second)?;
        // Payload type 0 is raw AAC, which is what MP4 stores; the alternative
        // would wrap every frame in an ADTS header the muxer would have to strip.
        media_type.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?;
    }

    Ok(media_type)
}

fn create_input_type(sample_rate: u32, channels: u16) -> Result<IMFMediaType> {
    // SAFETY: creates an empty media type.
    let media_type = unsafe { MFCreateMediaType() }.context("could not create a media type")?;

    let block_align = 2 * channels as u32;

    // SAFETY: every attribute below is valid for a PCM media type.
    unsafe {
        media_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        media_type.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
        media_type.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        media_type.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, sample_rate)?;
        media_type.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels as u32)?;
        media_type.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, block_align)?;
        media_type.SetUINT32(
            &MF_MT_AUDIO_AVG_BYTES_PER_SECOND,
            sample_rate * block_align,
        )?;
    }

    Ok(media_type)
}

/// The Media Foundation AAC encoder accepts only a fixed set of bitrates and
/// fails outright on anything else, so the request is snapped to the nearest.
fn nearest_supported_bitrate(requested: u32) -> u32 {
    const SUPPORTED: [u32; 4] = [96_000, 128_000, 160_000, 192_000];
    SUPPORTED
        .iter()
        .copied()
        .min_by_key(|&rate| rate.abs_diff(requested))
        .unwrap_or(128_000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitrates_snap_to_the_supported_set() {
        assert_eq!(nearest_supported_bitrate(128_000), 128_000);
        assert_eq!(nearest_supported_bitrate(130_000), 128_000);
        assert_eq!(nearest_supported_bitrate(1_000_000), 192_000);
        assert_eq!(nearest_supported_bitrate(1_000), 96_000);
    }
}

#[cfg(test)]
mod encoder_tests {
    use super::*;

    /// Encodes a second of tone, which exercises the whole transform path
    /// without involving an audio device.
    #[test]
    fn encodes_synthetic_audio() {
        let rate = 48000u32;
        let mut encoder = match AacEncoder::new(rate, 2, 128_000) {
            Ok(e) => e,
            Err(e) => panic!("could not create the AAC encoder: {e:#}"),
        };

        let mut samples = Vec::new();
        for i in 0..rate {
            let t = i as f32 / rate as f32;
            let value = (t * 440.0 * std::f32::consts::TAU).sin() * 0.5;
            let sample = (value * 32767.0) as i16;
            samples.push(sample);
            samples.push(sample);
        }

        let mut packets = encoder.encode(&samples, 0).expect("encode");
        packets.extend(encoder.finish().expect("finish"));

        // One second at 48 kHz is about 47 AAC frames of 1024 samples.
        assert!(packets.len() >= 40, "only {} packets", packets.len());
        assert!(packets.iter().all(|p| !p.data.is_empty()));
        assert_eq!(encoder.audio_specific_config().unwrap(), vec![0x11, 0x90]);
    }
}
