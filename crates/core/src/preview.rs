//! Decoding single frames for the trim editor's preview.
//!
//! Media Foundation's source reader is used rather than our own demuxer plus a
//! decoder: it handles seeking and hardware decode for us, and a preview only
//! needs one frame at a time, so the extra control would buy nothing.

use std::fs::File;
use std::path::Path;

use anyhow::{bail, Context, Result};
use unravel_mux::demux::TrackKind;
use unravel_mux::{Mp4Reader, VideoCodec};
use windows::core::{Interface, PCWSTR};
use windows::Win32::Media::MediaFoundation::{
    IMF2DBuffer, IMFAttributes, IMFMediaType, IMFSourceReader, MFCreateAttributes,
    MFCreateMediaType, MFCreateSourceReaderFromURL, MFMediaType_Video, MFStartup,
    MFVideoFormat_RGB32, MFSTARTUP_LITE, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE,
    MF_MT_SUBTYPE, MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS,
    MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_LOW_LATENCY,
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
    /// True when the decoder hands back rows bottom-up.
    ///
    /// Uncompressed RGB in Media Foundation is traditionally stored upside down,
    /// but not always: it depends on which transform ends up in the pipeline.
    /// The media type says which through the sign of its stride, and guessing
    /// instead of asking is what puts the picture on its head.
    bottom_up: bool,
}

/// The size to decode a preview at: the source halved as many times as it can
/// be while staying at least `max_height` tall. `None` means decode as-is.
///
/// Only halvings, never an arbitrary target. Halving is the one case the
/// scaler has a fast path for, and measurement is emphatic about it: asking a
/// 1080p clip for 540 is a third faster than not scaling at all, while asking
/// the same clip for 720 is a third *slower* than not scaling at all, because
/// an awkward ratio drops it onto a general resampler that costs more than it
/// saves.
fn preview_size((width, height): (u32, u32), max_height: u32) -> Option<(u32, u32)> {
    let mut size = (width, height);
    while size.1 / 2 >= max_height.max(1) && size.0 > 2 && size.1 > 2 {
        size = (size.0 / 2, size.1 / 2);
    }
    // Even, since a subsampled intermediate format cannot express an odd size.
    let size = (size.0 & !1, size.1 & !1);
    (size != (width, height)).then_some(size)
}

/// The frame size the file itself holds, before any conversion.
fn native_frame_size(reader: &IMFSourceReader) -> Option<(u32, u32)> {
    // SAFETY: the reader is live; the first video stream and its first type
    // are the documented selectors.
    let native =
        unsafe { reader.GetNativeMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, 0) }
            .ok()?;
    // SAFETY: frame size is packed as two 32-bit halves of one 64-bit value.
    let packed = unsafe { native.GetUINT64(&MF_MT_FRAME_SIZE) }.ok()?;
    let (width, height) = ((packed >> 32) as u32, (packed & 0xFFFF_FFFF) as u32);
    (width > 0 && height > 0).then_some((width, height))
}

/// Whether the file at `path` stores colour at full resolution.
///
/// Returns `None` when the question cannot be answered, which covers anything
/// that is not a readable MP4. A file we cannot parse is not a file we can
/// claim is 4:4:4, so callers should treat that as "no" and let the decoder
/// speak for itself.
fn is_full_chroma(path: &Path) -> Option<bool> {
    let mut file = File::open(path).ok()?;
    let reader = Mp4Reader::open(&mut file).ok()?;
    match &reader.video_track()?.kind {
        TrackKind::Video {
            codec: VideoCodec::Avc,
            parameter_sets,
            ..
        } => Some(parameter_sets.is_full_chroma_avc()),
        _ => Some(false),
    }
}

impl FrameDecoder {
    /// Opens a clip at its own resolution.
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_scaled(path, 0)
    }

    /// Opens a clip, asking the decoder for frames no taller than
    /// `max_height`. Zero keeps the source size.
    ///
    /// A preview is drawn a few hundred pixels tall, so decoding, converting
    /// and uploading a full 1080p frame for it is several times the work for a
    /// picture nobody can see the detail of. The reader's own video processor
    /// does the scaling, which is both faster than doing it here and free of an
    /// extra copy.
    pub fn open_scaled(path: &Path, max_height: u32) -> Result<Self> {
        Self::open_with(path, max_height, false)
    }

    pub fn open_seeking(path: &Path, max_height: u32) -> Result<Self> {
        Self::open_with(path, max_height, true)
    }

    fn open_with(path: &Path, max_height: u32, low_latency: bool) -> Result<Self> {
        // Checked before anything else, because Media Foundation's own failure
        // for such a file is a bare E_FAIL several calls later, which tells
        // nobody anything. The file itself says plainly what the trouble is.
        if is_full_chroma(path).unwrap_or(false) {
            bail!(
                "this clip was recorded with full colour resolution (4:4:4), which Windows \
                 cannot decode, so it cannot be played or trimmed here. It plays in VLC or mpv. \
                 Turn off full colour resolution in settings to record clips this app can open."
            );
        }

        crate::preview::init_media_foundation()?;

        let wide: Vec<u16> = path.as_os_str().encode_wide_nul().collect::<Vec<u16>>();

        // Advanced video processing lets the reader convert to RGB32 for us,
        // whatever the decoder natively produces.
        let mut attributes: Option<IMFAttributes> = None;
        // SAFETY: a fresh attribute store with room for two entries.
        unsafe { MFCreateAttributes(&mut attributes, 3) }
            .context("could not create source reader attributes")?;
        let attributes = attributes.context("attribute store was not created")?;
        // SAFETY: both attributes are valid for a source reader.
        unsafe {
            attributes.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)?;
            attributes.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
            attributes.SetUINT32(&MF_LOW_LATENCY, low_latency as u32)?;
        }

        // SAFETY: `wide` is NUL-terminated and outlives the call.
        let reader = unsafe { MFCreateSourceReaderFromURL(PCWSTR(wide.as_ptr()), &attributes) }
            .with_context(|| format!("could not open {} for preview", path.display()))?;

        // The size to ask for, worked out from what the file actually holds so
        // the shape is kept.
        let scaled = if max_height > 0 {
            native_frame_size(&reader).and_then(|size| preview_size(size, max_height))
        } else {
            None
        };

        // Asking for RGB32 output makes the reader insert whatever conversion
        // is needed, so the frame arrives ready to upload.
        // SAFETY: a fresh media type described below.
        let output = unsafe { MFCreateMediaType() }.context("could not create a media type")?;
        // SAFETY: both attributes are valid for a video media type.
        unsafe {
            output.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            output.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
        }
        if let Some((width, height)) = scaled {
            // SAFETY: frame size is one 64-bit attribute holding both halves.
            unsafe {
                output.SetUINT64(&MF_MT_FRAME_SIZE, ((width as u64) << 32) | height as u64)?;
            }
        }

        // SAFETY: the reader is live and the stream index is the documented
        // "first video stream" selector.
        let set = unsafe {
            reader.SetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, None, &output)
        };

        // Not every decoder will scale on the way out. Falling back to the
        // source size costs speed, not correctness, so it is worth trying for
        // rather than refusing to open the clip.
        if set.is_err() && scaled.is_some() {
            // SAFETY: clearing the size leaves an otherwise identical type.
            unsafe { output.DeleteItem(&MF_MT_FRAME_SIZE) }
                .context("could not drop the requested preview size")?;
            // SAFETY: as above, with the reader still live.
            unsafe {
                reader.SetCurrentMediaType(
                    MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                    None,
                    &output,
                )
            }
            .context("this file's video cannot be converted for preview")?;
        } else {
            set.context("this file's video cannot be converted for preview")?;
        }

        // SAFETY: the reader is live and configured.
        let current: IMFMediaType =
            unsafe { reader.GetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32) }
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

        // A negative stride means each row sits above the one before it in
        // memory, so the buffer has to be read bottom to top. When the
        // attribute is absent, uncompressed RGB defaults to bottom-up.
        // SAFETY: the attribute is read as a 32-bit value, which is how a
        // stride is stored; it is simply absent on some types.
        let bottom_up = match unsafe { current.GetUINT32(&MF_MT_DEFAULT_STRIDE) } {
            Ok(stride) => (stride as i32) < 0,
            Err(_) => true,
        };

        Ok(Self {
            reader,
            width,
            height,
            bottom_up,
        })
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Whether this file's frames arrive bottom-up.
    pub fn is_bottom_up(&self) -> bool {
        self.bottom_up
    }

    /// Decodes the next frame in sequence.
    ///
    /// Playback uses this rather than seeking per frame: a seek costs a jump
    /// back to the previous keyframe and a decode forward from there, which is
    /// far more work than simply continuing.
    ///
    /// Returns `None` at the end of the clip.
    // Named `next` deliberately: it reads correctly at every call site, and
    // this cannot be an actual iterator because decoding a frame can fail.
    #[allow(clippy::should_implement_trait)]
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

    pub fn keyframe_at(&mut self, seconds: f64) -> Result<PreviewFrame> {
        self.seek(seconds)?;
        self.read_next()?
            .context("no frame could be decoded at that position")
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

            // The two-dimensional view reports the real signed pitch, which is
            // the only trustworthy answer about orientation. The media type's
            // stride attribute can disagree with what the decoder actually
            // produces, and following that is what put the picture upside down.
            match buffer.cast::<IMF2DBuffer>() {
                Ok(flat) => {
                    let mut scanline0 = std::ptr::null_mut();
                    let mut pitch = 0i32;
                    flat.Lock2D(&mut scanline0, &mut pitch)?;
                    let converted = rows_to_rgba(scanline0, pitch, self.width, self.height);
                    flat.Unlock2D()?;
                    converted
                }
                Err(_) => {
                    // Older buffers only offer the flat view, where the media
                    // type is all there is to go on.
                    let mut data = std::ptr::null_mut();
                    let mut length = 0u32;
                    buffer.Lock(&mut data, None, Some(&mut length))?;
                    let bytes = std::slice::from_raw_parts(data, length as usize);
                    let converted = bgra_to_rgba(bytes, self.width, self.height, self.bottom_up);
                    buffer.Unlock()?;
                    converted
                }
            }
        };

        Ok(Some(PreviewFrame {
            width: self.width,
            height: self.height,
            rgba,
            timestamp_secs: timestamp as f64 / 10_000_000.0,
        }))
    }
}

/// Reads rows using the buffer's own signed pitch, which always yields a
/// top-down image.
///
/// `scanline0` points at the first row of the picture whichever way the buffer
/// is stored; a negative pitch simply means the next row lies earlier in
/// memory. Walking by the signed pitch therefore needs no orientation flag and
/// cannot be got the wrong way round.
///
/// # Safety
/// `scanline0` must point at `height` rows of `width` BGRA pixels, spaced
/// `pitch` bytes apart.
unsafe fn rows_to_rgba(scanline0: *const u8, pitch: i32, width: u32, height: u32) -> Vec<u8> {
    let width = width as usize;
    let height = height as usize;
    let out_stride = width * 4;
    let mut out = vec![0u8; out_stride * height];

    for row in 0..height {
        // SAFETY: the caller guarantees `height` rows exist at this spacing.
        let src_row = unsafe {
            std::slice::from_raw_parts(scanline0.offset(row as isize * pitch as isize), out_stride)
        };
        let dst_row = &mut out[row * out_stride..(row + 1) * out_stride];
        for (dst, src) in dst_row.chunks_exact_mut(4).zip(src_row.chunks_exact(4)) {
            dst[0] = src[2];
            dst[1] = src[1];
            dst[2] = src[0];
            dst[3] = 255;
        }
    }

    out
}

/// RGB32 from Media Foundation is BGRA in memory, and may be stored bottom-up.
/// Both are fixed here so the caller gets something it can upload directly.
fn bgra_to_rgba(source: &[u8], width: u32, height: u32, bottom_up: bool) -> Vec<u8> {
    let width = width as usize;
    let height = height as usize;
    let stride = width * 4;
    let mut out = vec![0u8; stride * height];

    for row in 0..height {
        let source_row = if bottom_up { height - 1 - row } else { row };
        let from = source_row * stride;
        let to = row * stride;
        if from + stride > source.len() {
            continue;
        }

        // Swapping the red and blue channels of four bytes at a time, rather
        // than indexing per component, keeps the bounds checks out of the inner
        // loop; this runs for every pixel of every previewed frame.
        let src_row = &source[from..from + stride];
        let dst_row = &mut out[to..to + stride];
        for (dst, src) in dst_row.chunks_exact_mut(4).zip(src_row.chunks_exact(4)) {
            dst[0] = src[2];
            dst[1] = src[1];
            dst[2] = src[0];
            dst[3] = 255;
        }
    }

    out
}

pub fn keyframe_times(path: &Path) -> Vec<f64> {
    let Some(reader) = File::open(path).ok().and_then(|mut file| Mp4Reader::open(&mut file).ok()) else {
        return Vec::new();
    };
    let Some(track) = reader.video_track() else {
        return Vec::new();
    };
    let start = track.samples.first().map_or(0, |s| s.dts as i64 + s.composition_offset as i64);
    let scale = track.timescale.max(1) as f64;
    track
        .samples
        .iter()
        .filter(|s| s.is_sync)
        .map(|s| (s.dts as i64 + s.composition_offset as i64 - start).max(0) as f64 / scale)
        .collect()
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

    #[test]
    fn a_preview_is_halved_while_it_stays_big_enough() {
        // 1080 halves to 540, which still covers a 400-tall preview. Halving
        // again would land under it.
        assert_eq!(preview_size((1920, 1080), 400), Some((960, 540)));
        // Room to halve twice.
        assert_eq!(preview_size((1920, 1080), 260), Some((480, 270)));
    }

    #[test]
    fn a_preview_no_larger_than_asked_for_is_left_alone() {
        // Halving would put it under the size the preview is drawn at, so the
        // source is already the right answer.
        assert_eq!(preview_size((1920, 1080), 700), None);
        assert_eq!(preview_size((640, 360), 540), None);
    }

    /// Two rows of one pixel: the first row is blue, the second is red.
    const TWO_ROWS: [u8; 8] = [
        255, 0, 0, 255, // row 0: BGRA blue
        0, 0, 255, 255, // row 1: BGRA red
    ];

    /// A bottom-up buffer has to be turned over, and the channels swapped.
    #[test]
    fn a_bottom_up_buffer_is_turned_over() {
        let out = bgra_to_rgba(&TWO_ROWS, 1, 2, true);

        // Source row 1 becomes output row 0.
        assert_eq!(&out[0..4], &[255, 0, 0, 255], "top row should be red");
        assert_eq!(&out[4..8], &[0, 0, 255, 255], "bottom row should be blue");
    }

    /// A top-down buffer must be left alone. Flipping it regardless is what put
    /// the picture upside down.
    #[test]
    fn a_top_down_buffer_keeps_its_order() {
        let out = bgra_to_rgba(&TWO_ROWS, 1, 2, false);

        assert_eq!(&out[0..4], &[0, 0, 255, 255], "top row should be blue");
        assert_eq!(&out[4..8], &[255, 0, 0, 255], "bottom row should be red");
    }
}
