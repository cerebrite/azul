//! Smoke test: load the driver's NVENC API and report what the GPU can do.
//!
//! `cargo run -p unravel-nvenc-sys --example probe`

use std::ffi::c_void;
use std::ptr;

use unravel_nvenc_sys as sys;

fn main() {
    let nvenc = match sys::NvEnc::load() {
        Ok(n) => n,
        Err(e) => {
            eprintln!("NVENC unavailable: {e}");
            std::process::exit(1);
        }
    };

    println!(
        "NVENC API: built {}, negotiated {}",
        sys::ApiVersion::BUILT,
        nvenc.version
    );

    // Opening a session needs a device. The probe uses D3D11 the same way the
    // real encoder will, via the DirectX device type (no CUDA dependency).
    let device = match unsafe { create_d3d11_device() } {
        Some(d) => d,
        None => {
            eprintln!("could not create a D3D11 device");
            std::process::exit(1);
        }
    };

    let mut params = sys::NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS {
        version: nvenc.version.open_session_params(),
        deviceType: sys::_NV_ENC_DEVICE_TYPE::NV_ENC_DEVICE_TYPE_DIRECTX,
        device,
        apiVersion: nvenc.version.encoded(),
        ..Default::default()
    };

    let mut encoder: *mut c_void = ptr::null_mut();
    let open = nvenc.api.nvEncOpenEncodeSessionEx.unwrap();
    // SAFETY: params is fully initialised and `encoder` is a valid out pointer.
    let status = unsafe { open(&mut params, &mut encoder) };
    if status != sys::_NVENCSTATUS::NV_ENC_SUCCESS {
        eprintln!("nvEncOpenEncodeSessionEx failed: {}", status.0);
        std::process::exit(1);
    }
    println!("encode session opened");

    // Enumerate codecs the silicon actually supports.
    let get_count = nvenc.api.nvEncGetEncodeGUIDCount.unwrap();
    let get_guids = nvenc.api.nvEncGetEncodeGUIDs.unwrap();
    let mut count: u32 = 0;
    // SAFETY: `encoder` is a live session handle from the call above.
    unsafe { get_count(encoder, &mut count) };
    let mut guids = vec![sys::GUID::default(); count as usize];
    let mut written: u32 = 0;
    // SAFETY: `guids` has room for `count` entries, which is what we pass.
    unsafe { get_guids(encoder, guids.as_mut_ptr(), count, &mut written) };

    for g in guids.iter().take(written as usize) {
        let name = match *g {
            g if guid_eq(&g, &sys::NV_ENC_CODEC_H264_GUID) => "H.264",
            g if guid_eq(&g, &sys::NV_ENC_CODEC_HEVC_GUID) => "HEVC",
            g if guid_eq(&g, &sys::NV_ENC_CODEC_AV1_GUID) => "AV1",
            _ => "unknown",
        };
        println!("  codec: {name}");
    }

    // A couple of caps that decide what settings we can expose in the UI.
    for (label, cap) in [
        ("max width", sys::_NV_ENC_CAPS::NV_ENC_CAPS_WIDTH_MAX),
        ("max height", sys::_NV_ENC_CAPS::NV_ENC_CAPS_HEIGHT_MAX),
        ("B-frames", sys::_NV_ENC_CAPS::NV_ENC_CAPS_NUM_MAX_BFRAMES),
        (
            "lookahead",
            sys::_NV_ENC_CAPS::NV_ENC_CAPS_SUPPORT_LOOKAHEAD,
        ),
        (
            "encoder count",
            sys::_NV_ENC_CAPS::NV_ENC_CAPS_NUM_ENCODER_ENGINES,
        ),
        // 4:4:4 keeps colour at full resolution. It is what decides whether
        // text and thin edges stay sharp, which the quantiser cannot fix.
        (
            "4:4:4 encode",
            sys::_NV_ENC_CAPS::NV_ENC_CAPS_SUPPORT_YUV444_ENCODE,
        ),
    ] {
        let mut cap_param = sys::NV_ENC_CAPS_PARAM {
            version: nvenc.version.caps_param(),
            capsToQuery: cap,
            ..Default::default()
        };
        let mut value: i32 = 0;
        let get_caps = nvenc.api.nvEncGetEncodeCaps.unwrap();
        // SAFETY: live session, initialised caps param, valid out pointer.
        unsafe {
            get_caps(
                encoder,
                sys::NV_ENC_CODEC_H264_GUID,
                &mut cap_param,
                &mut value,
            )
        };
        println!("  {label}: {value}");
    }

    let destroy = nvenc.api.nvEncDestroyEncoder.unwrap();
    // SAFETY: `encoder` is live and not used again after this call.
    unsafe { destroy(encoder) };
    println!("session closed cleanly");
}

fn guid_eq(a: &sys::GUID, b: &sys::GUID) -> bool {
    a.Data1 == b.Data1 && a.Data2 == b.Data2 && a.Data3 == b.Data3 && a.Data4 == b.Data4
}

/// Creates a bare D3D11 device by calling into d3d11.dll directly, so this
/// probe does not need the full `windows` crate.
///
/// # Safety
/// Calls the raw `D3D11CreateDevice` entry point.
unsafe fn create_d3d11_device() -> Option<*mut c_void> {
    type D3D11CreateDeviceFn = unsafe extern "system" fn(
        adapter: *mut c_void,
        driver_type: u32,
        software: *mut c_void,
        flags: u32,
        feature_levels: *const u32,
        num_feature_levels: u32,
        sdk_version: u32,
        device: *mut *mut c_void,
        feature_level: *mut u32,
        context: *mut *mut c_void,
    ) -> i32;

    const D3D_DRIVER_TYPE_HARDWARE: u32 = 1;
    const D3D11_SDK_VERSION: u32 = 7;

    let lib = unsafe { libloading::Library::new("d3d11.dll") }.ok()?;
    let create: libloading::Symbol<D3D11CreateDeviceFn> =
        unsafe { lib.get(b"D3D11CreateDevice\0") }.ok()?;

    let mut device: *mut c_void = ptr::null_mut();
    let mut context: *mut c_void = ptr::null_mut();
    let hr = unsafe {
        create(
            ptr::null_mut(),
            D3D_DRIVER_TYPE_HARDWARE,
            ptr::null_mut(),
            0,
            ptr::null(),
            0,
            D3D11_SDK_VERSION,
            &mut device,
            ptr::null_mut(),
            &mut context,
        )
    };
    if hr < 0 {
        return None;
    }
    // The library must outlive the device, so leak it for the life of the probe.
    std::mem::forget(lib);
    Some(device)
}
