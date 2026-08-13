//! Decoding single frames for the trim editor's preview.
//!
//! Media Foundation's source reader is used rather than our own demuxer plus a
//! decoder: it handles seeking and hardware decode for us, and a preview only
//! needs one frame at a time, so the extra control would buy nothing.

use std::path::Path;

use anyhow::{bail, Context, Result};
use windows::core::PCWSTR;
use windows::Win32::Media::MediaFoundation::{
    IMFAttributes, IMFMediaType, IMFSourceReader, MFCreateAttributes, MFCreateMediaType,
    MFCreateSourceReaderFromURL, MFMediaType_Video, MFStartup, MFVideoFormat_RGB32,
    MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE,
    MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING,
    MF_SOURCE_READER_FIRST_VIDEO_STREAM, MFSTARTUP_LITE,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;

/// A decoded frame, as tightly packed RGBA ready for a texture upload.
pub struct PreviewFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    /// Where this frame actually landed, which may differ from the requested
    /// time because seeking lands on a keyframe.
    pub timestamp_secs: f64,
}

/// Decodes frames from one file, keeping the reader open between seeks so
/// scrubbing does not pay to reopen the file each time.
pub struct FrameDecoder {
    reader: IMFSourceReader,
    width: u32,
    height: u32,
}

impl FrameDecoder {
    pub fn open(path: &Path) -> Result<Self> {
        crate::preview::init_media_foundation()?;

        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide_nul()
            .collect::<Vec<u16>>();

        // Advanced video processing lets the reader convert to RGB32 for us,
        // whatever the decoder natively produces.
        let mut attributes: Option<IMFAttributes> = None;
        // SAFETY: a fresh attribute store with room for two entries.
        unsafe { MFCreateAttributes(&mut attributes, 2) }
            .context("could not create source reader attributes")?;
        let attributes = attributes.context("attribute store was not created")?;
        // SAFETY: both attributes are valid for a source reader.
        unsafe {
            attributes.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)?;
            attributes.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
        }

        // SAFETY: `wide` is NUL-terminated and outlives the call.
        let reader = unsafe {
            MFCreateSourceReaderFromURL(PCWSTR(wide.as_ptr()), &attributes)
        }
        .with_context(|| format!("could not open {} for preview", path.display()))?;

        // Asking for RGB32 output makes the reader insert whatever conversion
        // is needed, so the frame arrives ready to upload.
        // SAFETY: a fresh media type described below.
        let output = unsafe { MFCreateMediaType() }.context("could not create a media type")?;
        // SAFETY: both attributes are valid for a video media type.
        unsafe {
            output.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            output.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
        }
        // SAFETY: the reader is live and the stream index is the documented
        // "first video stream" selector.
        unsafe {
            reader.SetCurrentMediaType(
                MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                None,
                &output,
            )
        }
        .context("this file's video cannot be converted for preview")?;

        // SAFETY: the reader is live and configured.
        let current: IMFMediaType = unsafe {
            reader.GetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32)
        }
        .context("could not read the preview format")?;
        // SAFETY: frame size is packed as two 32-bit values in one 64-bit
        // attribute, which is how Media Foundation stores it.
        let packed = unsafe { current.GetUINT64(&MF_MT_FRAME_SIZE) }
            .context("the preview format has no frame size")?;
        let width = (packed >> 32) as u32;
        let height = (packed & 0xFFFF_FFFF) as u32;

        if width == 0 || height == 0 {
            bail!("the preview format reported a zero frame size");
        }

        Ok(Self {
            reader,
            width,
            height,
        })
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Decodes the next frame in sequence.
    ///
    /// Playback uses this rather than seeking per frame: a seek costs a jump
    /// back to the previous keyframe and a decode forward from there, which is
    /// far more work than simply continuing.
    ///
    /// Returns `None` at the end of the clip.
    pub fn next(&mut self) -> Result<Option<PreviewFrame>> {
        self.read_next()
    }

    /// Decodes the frame at or after `seconds`.
    pub fn frame_at(&mut self, seconds: f64) -> Result<PreviewFrame> {
        self.seek(seconds)?;

        // Seeking lands on a keyframe, so decode forward until the frame that
        // actually covers the requested time.
        let target_100ns = (seconds.max(0.0) * 10_000_000.0) as i64;
        let mut last: Option<PreviewFrame> = None;

        for _ in 0..600 {
            let Some(frame) = self.read_next()? else {
                break;
            };
            let reached = (frame.timestamp_secs * 10_000_000.0) as i64 >= target_100ns;
            last = Some(frame);
            if reached {
                break;
            }
        }

        last.context("no frame could be decoded at that position")
    }

    fn seek(&mut self, seconds: f64) -> Result<()> {
        let position = (seconds.max(0.0) * 10_000_000.0) as i64;

        // The reader takes the position as a PROPVARIANT holding a 64-bit
        // integer. Built by hand and never cleared, since it owns nothing.
        let mut variant = std::mem::ManuallyDrop::new(PROPVARIANT::default());
        // SAFETY: the union member written matches the VT_I8 tag.
        unsafe {
            let inner = &mut *variant.Anonymous.Anonymous;
            inner.vt = windows::Win32::System::Variant::VT_I8;
            inner.Anonymous.hVal = position;
        }

        // SAFETY: the reader is live and the variant is valid for the call.
        unsafe {
            self.reader
                .SetCurrentPosition(&windows::core::GUID::zeroed(), &*variant)
        }
        .context("could not seek for preview")?;
        Ok(())
    }

    fn read_next(&mut self) -> Result<Option<PreviewFrame>> {
        let mut stream_flags = 0u32;
        let mut timestamp = 0i64;
        let mut sample = None;

        // SAFETY: all out parameters are valid for the call's duration.
        unsafe {
            self.reader.ReadSample(
                MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                0,
                None,
                Some(&mut stream_flags),
                Some(&mut timestamp),
                Some(&mut sample),
            )
        }
        .context("could not read a preview frame")?;

        // Bit 1 is MF_SOURCE_READERF_ENDOFSTREAM.
        if stream_flags & 0x2 != 0 {
            return Ok(None);
        }
        let Some(sample) = sample else {
            return Ok(None);
        };

        // SAFETY: the sample is live; the buffer stays valid until Unlock.
        let rgba = unsafe {
            let buffer = sample.ConvertToContiguousBuffer()?;
            let mut data = std::ptr::null_mut();
            let mut length = 0u32;
            buffer.Lock(&mut data, None, Some(&mut length))?;
            let bytes = std::slice::from_raw_parts(data, length as usize);
            let converted = bgra_to_rgba(bytes, self.width, self.height);
            buffer.Unlock()?;
            converted
        };

        Ok(Some(PreviewFrame {
            width: self.width,
            height: self.height,
            rgba,
            timestamp_secs: timestamp as f64 / 10_000_000.0,
        }))
    }
}

/// RGB32 from Media Foundation is BGRA in memory, and the rows arrive
/// bottom-up. Both are fixed here so the caller gets something it can upload
/// directly.
fn bgra_to_rgba(source: &[u8], width: u32, height: u32) -> Vec<u8> {
    let width = width as usize;
    let height = height as usize;
    let stride = width * 4;
    let mut out = vec![0u8; stride * height];

    for row in 0..height {
        let flipped = height - 1 - row;
        let from = flipped * stride;
        let to = row * stride;
        if from + stride > source.len() {
            continue;
        }
        for x in 0..width {
            let s = from + x * 4;
            let d = to + x * 4;
            out[d] = source[s + 2];
            out[d + 1] = source[s + 1];
            out[d + 2] = source[s];
            out[d + 3] = 255;
        }
    }

    out
}

fn init_media_foundation() -> Result<()> {
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

    // Both are reference counted and safe to call repeatedly; the apartment is
    // deliberately never left, for the same reason as the audio encoder.
    // SAFETY: no arguments beyond the threading model.
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    // SAFETY: MFSTARTUP_LITE skips the sockets layer we do not use.
    unsafe { MFStartup(0x0002_0070, MFSTARTUP_LITE) }
        .context("could not start Media Foundation for preview")?;
    Ok(())
}

/// Widening that appends the NUL terminator Win32 string APIs expect.
trait EncodeWideNul {
    fn encode_wide_nul(&self) -> std::vec::IntoIter<u16>;
}

impl EncodeWideNul for std::ffi::OsStr {
    fn encode_wide_nul(&self) -> std::vec::IntoIter<u16> {
        use std::os::windows::ffi::OsStrExt;
        let mut wide: Vec<u16> = self.encode_wide().collect();
        wide.push(0);
        wide.into_iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The converter must flip rows and swap channels, or the preview appears
    /// upside down with red and blue exchanged.
    #[test]
    fn bgra_becomes_rgba_the_right_way_up() {
        // Two rows of one pixel: the first row is blue, the second is red.
        let source = vec![
            255, 0, 0, 255, // row 0: BGRA blue
            0, 0, 255, 255, // row 1: BGRA red
        ];
        let out = bgra_to_rgba(&source, 1, 2);

        // Bottom-up means source row 1 becomes output row 0.
        assert_eq!(&out[0..4], &[255, 0, 0, 255], "top row should be red");
        assert_eq!(&out[4..8], &[0, 0, 255, 255], "bottom row should be blue");
    }
}
