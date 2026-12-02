//! Raw FFI bindings to the NVIDIA NVENC API.
//!
//! `nvEncodeAPI64.dll` ships with the display driver, so it is loaded lazily at
//! runtime instead of being linked. That keeps the executable startable on
//! machines with no NVIDIA GPU, where [`NvEnc::load`] simply reports an error.

#[cfg(not(target_arch = "x86_64"))]
compile_error!("unravel-nvenc-sys assumes the x86_64 Windows ABI");

mod bindings {
    #![allow(
        non_upper_case_globals,
        non_camel_case_types,
        non_snake_case,
        unnecessary_transmutes,
        dead_code
    )]
    // Generated code is not ours to tidy, and left unmuted its lints bury
    // every real one in the workspace under a thousand of their own.
    #![allow(clippy::all)]
    include!(concat!(env!("OUT_DIR"), "/nvenc_bindings.rs"));
}

pub use bindings::*;

use std::ffi::c_void;

// NVENCAPI_{MAJOR,MINOR}_VERSION and NVENCAPI_VERSION come from the generated
// bindings, so they track the vendored header automatically.

/// The API version negotiated with the installed driver.
///
/// NVENC stamps this version into every versioned struct, and a driver rejects
/// anything newer than it implements. The vendored header is deliberately kept
/// at or ahead of the newest SDK, so the version actually used is the lower of
/// what we were built against and what the driver reports. NVIDIA keeps struct
/// sizes constant across minor revisions (new fields are carved out of reserved
/// space), so declaring an older minor version against the newer header is safe
/// — the driver simply ignores fields it does not know.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ApiVersion {
    pub major: u32,
    pub minor: u32,
}

impl ApiVersion {
    /// The version this crate's vendored header describes.
    pub const BUILT: Self = Self {
        major: NVENCAPI_MAJOR_VERSION,
        minor: NVENCAPI_MINOR_VERSION,
    };

    /// Decodes the `(major << 4) | minor` value from
    /// `NvEncodeAPIGetMaxSupportedVersion`.
    pub const fn from_driver(encoded: u32) -> Self {
        Self {
            major: encoded >> 4,
            minor: encoded & 0xf,
        }
    }

    /// The value NVENC expects in `apiVersion` fields.
    pub const fn encoded(self) -> u32 {
        self.major | (self.minor << 24)
    }

    /// Mirrors the `NVENCAPI_STRUCT_VERSION` macro, which bindgen cannot
    /// translate because it is function-like.
    pub const fn struct_version(self, ver: u32) -> u32 {
        self.encoded() | (ver << 16) | (0x7 << 28)
    }

    /// Struct versions that additionally carry the "new API" bit (`1u << 31`).
    pub const fn struct_version_ex(self, ver: u32) -> u32 {
        self.struct_version(ver) | (1u32 << 31)
    }

    const fn is_at_least(self, other: Self) -> bool {
        self.major > other.major || (self.major == other.major && self.minor >= other.minor)
    }

    // Versioned struct tags. Each `ver` argument is the literal from the
    // matching `NV_ENC_*_VER` macro in nvEncodeAPI.h.
    pub const fn function_list(self) -> u32 {
        self.struct_version(2)
    }
    pub const fn open_session_params(self) -> u32 {
        self.struct_version(1)
    }
    pub const fn initialize_params(self) -> u32 {
        self.struct_version_ex(7)
    }
    pub const fn config(self) -> u32 {
        self.struct_version_ex(9)
    }
    pub const fn preset_config(self) -> u32 {
        self.struct_version_ex(5)
    }
    pub const fn reconfigure_params(self) -> u32 {
        self.struct_version_ex(2)
    }
    pub const fn pic_params(self) -> u32 {
        self.struct_version_ex(7)
    }
    pub const fn lock_bitstream(self) -> u32 {
        self.struct_version_ex(2)
    }
    pub const fn create_bitstream_buffer(self) -> u32 {
        self.struct_version(1)
    }
    pub const fn register_resource(self) -> u32 {
        self.struct_version(5)
    }
    pub const fn map_input_resource(self) -> u32 {
        self.struct_version(4)
    }
    pub const fn caps_param(self) -> u32 {
        self.struct_version(1)
    }
    pub const fn sequence_param_payload(self) -> u32 {
        self.struct_version(1)
    }
    pub const fn event_params(self) -> u32 {
        self.struct_version(2)
    }
}

impl std::fmt::Display for ApiVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)
    }
}

/// Oldest API this crate is willing to drive. Below this the struct layouts we
/// generated stop matching what the driver expects.
pub const MIN_SUPPORTED_API: ApiVersion = ApiVersion {
    major: 12,
    minor: 0,
};

const fn guid(d1: u32, d2: u16, d3: u16, d4: [u8; 8]) -> GUID {
    GUID {
        Data1: d1,
        Data2: d2,
        Data3: d3,
        Data4: d4,
    }
}

pub const NV_ENC_CODEC_H264_GUID: GUID = guid(
    0x6bc82762,
    0x4e63,
    0x4ca4,
    [0xaa, 0x85, 0x1e, 0x50, 0xf3, 0x21, 0xf6, 0xbf],
);
pub const NV_ENC_CODEC_HEVC_GUID: GUID = guid(
    0x790cdc88,
    0x4522,
    0x4d7b,
    [0x94, 0x25, 0xbd, 0xa9, 0x97, 0x5f, 0x76, 0x03],
);
pub const NV_ENC_CODEC_AV1_GUID: GUID = guid(
    0x0a352289,
    0x0aa7,
    0x4759,
    [0x86, 0x2d, 0x5d, 0x15, 0xcd, 0x16, 0xd2, 0x54],
);

pub const NV_ENC_H264_PROFILE_BASELINE_GUID: GUID = guid(
    0x0727bcaa,
    0x78c4,
    0x4c83,
    [0x8c, 0x2f, 0xef, 0x3d, 0xff, 0x26, 0x7c, 0x6a],
);
pub const NV_ENC_H264_PROFILE_MAIN_GUID: GUID = guid(
    0x60b5c1d4,
    0x67fe,
    0x4790,
    [0x94, 0xd5, 0xc4, 0x72, 0x6d, 0x7b, 0x6e, 0x6d],
);
pub const NV_ENC_H264_PROFILE_HIGH_GUID: GUID = guid(
    0xe7cbc309,
    0x4f7a,
    0x4b89,
    [0xaf, 0x2a, 0xd5, 0x37, 0xc9, 0x2b, 0xe3, 0x10],
);
/// High 4:4:4 Predictive. The only H.264 profile that can carry full chroma.
pub const NV_ENC_H264_PROFILE_HIGH_444_GUID: GUID = guid(
    0x7ac663cb,
    0xa598,
    0x4960,
    [0xb8, 0x44, 0x33, 0x9b, 0x26, 0x1a, 0x7d, 0x52],
);
/// HEVC Format Range Extensions, which is where its 4:4:4 support lives.
pub const NV_ENC_HEVC_PROFILE_FREXT_GUID: GUID = guid(
    0x51ec32b5,
    0x1b4c,
    0x453c,
    [0x9c, 0xbd, 0xb6, 0x16, 0xbd, 0x62, 0x13, 0x41],
);
pub const NV_ENC_HEVC_PROFILE_MAIN_GUID: GUID = guid(
    0xb514c39a,
    0xb55b,
    0x40fa,
    [0x87, 0x8f, 0xf1, 0x25, 0x3b, 0x4d, 0xfd, 0xec],
);
pub const NV_ENC_HEVC_PROFILE_MAIN10_GUID: GUID = guid(
    0xfa4d2b6c,
    0x3a5b,
    0x411a,
    [0x80, 0x18, 0x0a, 0x3f, 0x5e, 0x3c, 0x9b, 0xe5],
);

/// Quality presets. P1 is fastest, P7 is slowest/best. Pair with a tuning info
/// value; for a replay buffer, `LOW_LATENCY` or `ULTRA_LOW_LATENCY` is what
/// keeps the encoder from queueing frames ahead.
pub const NV_ENC_PRESET_P1_GUID: GUID = guid(
    0xfc0a8d3e,
    0x45f8,
    0x4cf8,
    [0x80, 0xc7, 0x29, 0x88, 0x71, 0x59, 0x0e, 0xbf],
);
pub const NV_ENC_PRESET_P2_GUID: GUID = guid(
    0xf581cfb8,
    0x88d6,
    0x4381,
    [0x93, 0xf0, 0xdf, 0x13, 0xf9, 0xc2, 0x7d, 0xab],
);
pub const NV_ENC_PRESET_P3_GUID: GUID = guid(
    0x36850110,
    0x3a07,
    0x441f,
    [0x94, 0xd5, 0x36, 0x70, 0x63, 0x1f, 0x91, 0xf6],
);
pub const NV_ENC_PRESET_P4_GUID: GUID = guid(
    0x90a7b826,
    0xdf06,
    0x4862,
    [0xb9, 0xd2, 0xcd, 0x6d, 0x73, 0xa0, 0x86, 0x81],
);
pub const NV_ENC_PRESET_P5_GUID: GUID = guid(
    0x21c6e6b4,
    0x297a,
    0x4cba,
    [0x99, 0x8f, 0xb6, 0xcb, 0xde, 0x72, 0xad, 0xe3],
);
pub const NV_ENC_PRESET_P6_GUID: GUID = guid(
    0x8e75c279,
    0x6299,
    0x4ab6,
    [0x83, 0x02, 0x0b, 0x21, 0x5a, 0x33, 0x5c, 0xf5],
);
pub const NV_ENC_PRESET_P7_GUID: GUID = guid(
    0x84848c12,
    0x6f71,
    0x4c13,
    [0x93, 0x1b, 0x53, 0xe2, 0x83, 0xf5, 0x79, 0x74],
);

/// Loaded NVENC driver entry points, together with the API version negotiated
/// with that driver.
pub struct NvEnc {
    _lib: NvEncLib,
    pub api: NV_ENCODE_API_FUNCTION_LIST,
    pub version: ApiVersion,
}

#[derive(Debug, thiserror::Error)]
pub enum LoadError {
    #[error("nvEncodeAPI64.dll not found; an NVIDIA driver is required for NVENC")]
    MissingDriver(#[source] libloading::Error),
    #[error("driver supports NVENC API {0}, which is older than the minimum {MIN_SUPPORTED_API}; update the NVIDIA driver")]
    VersionTooOld(ApiVersion),
    #[error("NvEncodeAPICreateInstance failed with status {0}")]
    CreateInstance(u32),
}

impl NvEnc {
    /// Loads the driver's NVENC entry points and negotiates an API version.
    pub fn load() -> Result<Self, LoadError> {
        // SAFETY: the DLL name is fixed and its exported signatures are those
        // generated from the vendored header.
        let lib =
            unsafe { NvEncLib::new("nvEncodeAPI64.dll") }.map_err(LoadError::MissingDriver)?;

        // Ask the driver what it implements and use the lower of that and the
        // header we built against. Sending a newer version than the driver
        // knows makes every subsequent call fail with NV_ENC_ERR_INVALID_VERSION.
        let mut encoded: u32 = 0;
        // SAFETY: `encoded` is a valid out pointer for the call's lifetime.
        let status = unsafe { lib.NvEncodeAPIGetMaxSupportedVersion(&mut encoded) };
        let version = if status == _NVENCSTATUS::NV_ENC_SUCCESS {
            let driver = ApiVersion::from_driver(encoded);
            if !driver.is_at_least(MIN_SUPPORTED_API) {
                return Err(LoadError::VersionTooOld(driver));
            }
            if driver.is_at_least(ApiVersion::BUILT) {
                ApiVersion::BUILT
            } else {
                driver
            }
        } else {
            // Very old drivers predate the query entry point; fall back to the
            // minimum we support rather than refusing outright.
            MIN_SUPPORTED_API
        };

        let mut api = NV_ENCODE_API_FUNCTION_LIST {
            version: version.function_list(),
            ..Default::default()
        };
        // SAFETY: `api.version` is set as the API requires before the call.
        let status = unsafe { lib.NvEncodeAPICreateInstance(&mut api) };
        if status != _NVENCSTATUS::NV_ENC_SUCCESS {
            return Err(LoadError::CreateInstance(status.0));
        }

        Ok(Self {
            _lib: lib,
            api,
            version,
        })
    }
}

/// Convenience alias for the opaque encoder handle the driver hands back.
pub type EncoderHandle = *mut c_void;
