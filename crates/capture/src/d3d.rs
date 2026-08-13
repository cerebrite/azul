//! D3D11 device creation and the WinRT interop wrapper Windows Graphics
//! Capture requires.

use anyhow::{Context, Result};
use parking_lot::Mutex;
use windows::core::Interface;
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_1};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::System::WinRT::Direct3D11::CreateDirect3D11DeviceFromDXGIDevice;

/// A D3D11 device shared by the capture, conversion and encode paths.
///
/// The immediate context is not free-threaded, and WGC delivers frames on its
/// own thread, so every use of the context goes through a mutex. Contention is
/// negligible: the lock is only held for a handful of GPU command submissions
/// per frame.
pub struct D3dDevice {
    pub device: ID3D11Device,
    context: Mutex<ID3D11DeviceContext>,
    /// The same device projected as a WinRT `IDirect3DDevice`, which is what
    /// `Direct3D11CaptureFramePool` wants.
    pub winrt_device: IDirect3DDevice,
}

// SAFETY: ID3D11Device is documented as thread-safe for resource creation, and
// every context call is serialised behind `context`.
unsafe impl Send for D3dDevice {}
unsafe impl Sync for D3dDevice {}

impl D3dDevice {
    pub fn new() -> Result<Self> {
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;

        // BGRA support is required for WGC's frame pool format.
        let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;

        // SAFETY: out parameters are valid and the feature level list is empty,
        // letting the runtime pick the best available.
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                flags,
                Some(&[D3D_FEATURE_LEVEL_11_1]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        }
        .context("D3D11CreateDevice failed")?;

        let device = device.expect("D3D11CreateDevice returned success with no device");
        let context = context.expect("D3D11CreateDevice returned success with no context");

        // Even with our own mutex, tell the runtime the device is used from
        // several threads; the debug layer otherwise flags legitimate use, and
        // some driver paths need it for internal synchronisation.
        if let Ok(mt) = device.cast::<ID3D11Multithread>() {
            // SAFETY: `mt` is a live interface on our own device.
            let _ = unsafe { mt.SetMultithreadProtected(true) };
        }

        let dxgi: IDXGIDevice = device.cast().context("device is not an IDXGIDevice")?;
        // SAFETY: `dxgi` is a live DXGI device from the device we just created.
        let inspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }
            .context("CreateDirect3D11DeviceFromDXGIDevice failed")?;
        let winrt_device: IDirect3DDevice = inspectable
            .cast()
            .context("interop device is not an IDirect3DDevice")?;

        Ok(Self {
            device,
            context: Mutex::new(context),
            winrt_device,
        })
    }

    /// Runs `f` with exclusive access to the immediate context.
    pub fn with_context<R>(&self, f: impl FnOnce(&ID3D11DeviceContext) -> R) -> R {
        let guard = self.context.lock();
        f(&guard)
    }
}
