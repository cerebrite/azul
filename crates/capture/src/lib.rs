//! GPU capture pipeline: Windows Graphics Capture into D3D11 textures, ready
//! to hand straight to a hardware encoder without ever touching system memory.

pub mod d3d;
pub mod nv12;
pub mod targets;
pub mod wgc;

pub use d3d::D3dDevice;
pub use nv12::{ColorMatrix, ColorRange, ColorSettings, Nv12Converter, Nv12Surface};
pub use wgc::{is_supported, CaptureOptions, CaptureTarget, CapturedFrame, Capturer};
