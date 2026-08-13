//! Windows Graphics Capture front end.
//!
//! Captured frames are never copied. The arrival handler simply parks the most
//! recent `Direct3D11CaptureFrame` and drops whichever one it replaced, so the
//! frame pool recycles the older buffer. Consumers pull the parked frame when
//! they are ready, which means a slow consumer costs dropped frames rather than
//! memory or an ever-growing queue.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use anyhow::{Context, Result};
use parking_lot::Mutex;
use windows::core::{Interface, Result as WinResult};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem,
    GraphicsCaptureSession,
};
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::System::WinRT::Direct3D11::IDirect3DDxgiInterfaceAccess;
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;

use crate::d3d::D3dDevice;

/// What to record.
#[derive(Debug, Clone, Copy)]
pub enum CaptureTarget {
    /// A specific window. Survives the window moving or being partly occluded,
    /// but dies with the window.
    Window(HWND),
    /// A whole display.
    Monitor(HMONITOR),
}

// SAFETY: HWND/HMONITOR are process-wide handles, valid on any thread.
unsafe impl Send for CaptureTarget {}
unsafe impl Sync for CaptureTarget {}

/// Tunables that affect what the capture actually contains.
#[derive(Debug, Clone, Copy)]
pub struct CaptureOptions {
    /// Draw the mouse cursor into the frame.
    pub capture_cursor: bool,
    /// Draw the yellow "this is being captured" border. Windows only permits
    /// turning it off on builds that support it; elsewhere the request is
    /// ignored by the OS.
    pub show_border: bool,
    /// Number of frame pool buffers. Two is enough when a single frame is held
    /// at a time; more only adds latency.
    pub buffer_count: u32,
}

impl Default for CaptureOptions {
    fn default() -> Self {
        Self {
            capture_cursor: true,
            show_border: false,
            buffer_count: 2,
        }
    }
}

/// The parked frame plus the bookkeeping consumers need to tell new frames from
/// repeats.
struct FrameSlot {
    frame: Mutex<Option<Direct3D11CaptureFrame>>,
    /// Incremented on every arrival, so a consumer can detect that the parked
    /// frame is one it has not seen.
    sequence: AtomicU64,
    /// Frames the OS delivered that we never consumed. Not an error — it is the
    /// expected outcome when the display refreshes faster than the capture rate.
    dropped: AtomicU64,
    /// Set when the captured content changes size, so the owner can rebuild the
    /// frame pool.
    size_changed: AtomicBool,
    size: Mutex<SizeInt32>,
}

// SAFETY: WinRT capture objects are agile, and all access goes through the
// mutexes and atomics above.
unsafe impl Send for FrameSlot {}
unsafe impl Sync for FrameSlot {}

/// A running capture.
pub struct Capturer {
    device: Arc<D3dDevice>,
    item: GraphicsCaptureItem,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    slot: Arc<FrameSlot>,
    options: CaptureOptions,
    /// Kept alive so the handler stays registered for the capture's lifetime.
    _closed_token: Option<i64>,
}

/// A frame borrowed from the capturer.
pub struct CapturedFrame {
    pub texture: ID3D11Texture2D,
    /// QPC timestamp from the compositor, in 100ns units.
    pub timestamp_100ns: i64,
    /// Sequence number of the underlying arrival, for repeat detection.
    pub sequence: u64,
    pub width: u32,
    pub height: u32,
}

impl Capturer {
    pub fn new(
        device: Arc<D3dDevice>,
        target: CaptureTarget,
        options: CaptureOptions,
    ) -> Result<Self> {
        let item = create_item(target)?;
        let size = item.Size().context("capture item has no size")?;

        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &device.winrt_device,
            // WGC always composites to BGRA8; asking for anything else just
            // makes the OS convert on our behalf.
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            options.buffer_count as i32,
            size,
        )
        .context("failed to create capture frame pool")?;

        let slot = Arc::new(FrameSlot {
            frame: Mutex::new(None),
            sequence: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            size_changed: AtomicBool::new(false),
            size: Mutex::new(size),
        });

        let handler_slot = slot.clone();
        pool.FrameArrived(&TypedEventHandler::new(
            move |pool: windows_core::Ref<Direct3D11CaptureFramePool>, _| -> WinResult<()> {
                let Some(pool) = pool.as_ref() else {
                    return Ok(());
                };
                let frame = pool.TryGetNextFrame()?;

                if let Ok(content) = frame.ContentSize() {
                    let mut known = handler_slot.size.lock();
                    if *known != content {
                        *known = content;
                        handler_slot.size_changed.store(true, Ordering::Release);
                    }
                }

                // Park the new frame. Dropping the previous one returns its
                // buffer to the pool; that is what makes this bounded.
                let previous = handler_slot.frame.lock().replace(frame);
                if previous.is_some() {
                    handler_slot.dropped.fetch_add(1, Ordering::Relaxed);
                }
                handler_slot.sequence.fetch_add(1, Ordering::Release);
                Ok(())
            },
        ))
        .context("failed to register FrameArrived handler")?;

        let session = pool
            .CreateCaptureSession(&item)
            .context("failed to create capture session")?;

        // Both of these fail on older Windows builds that lack the property.
        // Losing the setting is not worth failing the capture over.
        if let Err(e) = session.SetIsCursorCaptureEnabled(options.capture_cursor) {
            log::debug!("cursor capture toggle unavailable: {e}");
        }
        if let Err(e) = session.SetIsBorderRequired(options.show_border) {
            log::debug!("capture border toggle unavailable: {e}");
        }

        session.StartCapture().context("StartCapture failed")?;

        Ok(Self {
            device,
            item,
            pool,
            session,
            slot,
            options,
            _closed_token: None,
        })
    }

    /// Takes the parked frame, if one has arrived since the last call.
    ///
    /// Returns `None` when nothing new has arrived, which is the normal case for
    /// a static screen: callers that need constant frame rate should re-encode
    /// their previous frame rather than treat this as an error.
    pub fn take_frame(&self) -> Result<Option<CapturedFrame>> {
        let sequence = self.slot.sequence.load(Ordering::Acquire);
        let Some(frame) = self.slot.frame.lock().take() else {
            return Ok(None);
        };

        let surface = frame.Surface().context("frame has no surface")?;
        let access: IDirect3DDxgiInterfaceAccess = surface
            .cast()
            .context("surface does not expose DXGI interop")?;
        // SAFETY: the surface is alive for as long as `frame` is, and we ask for
        // the interface WGC documents it to provide.
        let texture: ID3D11Texture2D =
            unsafe { access.GetInterface() }.context("surface is not an ID3D11Texture2D")?;

        let content = frame.ContentSize().unwrap_or_default();
        let timestamp_100ns = frame
            .SystemRelativeTime()
            .map(|t| t.Duration)
            .unwrap_or_default();

        Ok(Some(CapturedFrame {
            texture,
            timestamp_100ns,
            sequence,
            width: content.Width.max(0) as u32,
            height: content.Height.max(0) as u32,
        }))
    }

    /// Sequence number of the most recent arrival.
    pub fn sequence(&self) -> u64 {
        self.slot.sequence.load(Ordering::Acquire)
    }

    /// Frames delivered by the OS that were superseded before being consumed.
    pub fn dropped_frames(&self) -> u64 {
        self.slot.dropped.load(Ordering::Relaxed)
    }

    /// Rebuilds the frame pool when the captured content changed size, e.g. a
    /// window was resized or the display resolution changed.
    ///
    /// Returns the new size if a rebuild happened.
    pub fn reconcile_size(&self) -> Result<Option<SizeInt32>> {
        if !self.slot.size_changed.swap(false, Ordering::AcqRel) {
            return Ok(None);
        }
        let size = *self.slot.size.lock();
        // Dropping the parked frame first prevents recreating the pool while one
        // of its buffers is still checked out.
        self.slot.frame.lock().take();
        self.pool
            .Recreate(
                &self.device.winrt_device,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                self.options.buffer_count as i32,
                size,
            )
            .context("failed to recreate frame pool")?;
        Ok(Some(size))
    }

    /// Size the capture item reported when the capture started.
    pub fn initial_size(&self) -> Result<SizeInt32> {
        self.item.Size().context("capture item has no size")
    }

    pub fn device(&self) -> &Arc<D3dDevice> {
        &self.device
    }
}

impl Drop for Capturer {
    fn drop(&mut self) {
        // Order matters: stop delivery, release the held frame, then the pool.
        let _ = self.session.Close();
        self.slot.frame.lock().take();
        let _ = self.pool.Close();
    }
}

fn create_item(target: CaptureTarget) -> Result<GraphicsCaptureItem> {
    let interop: IGraphicsCaptureItemInterop =
        windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
            .context("Windows Graphics Capture is unavailable on this system")?;

    // SAFETY: the handles are supplied by the caller and validated by the OS,
    // which returns an error rather than faulting for a stale handle.
    let item = unsafe {
        match target {
            CaptureTarget::Window(hwnd) => interop.CreateForWindow::<GraphicsCaptureItem>(hwnd),
            CaptureTarget::Monitor(hmon) => interop.CreateForMonitor::<GraphicsCaptureItem>(hmon),
        }
    }
    .context("failed to create a capture item for the target")?;

    Ok(item)
}

/// Whether this machine can do Windows Graphics Capture at all.
pub fn is_supported() -> bool {
    GraphicsCaptureSession::IsSupported().unwrap_or(false)
}
