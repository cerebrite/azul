//! GPU capture pipeline: Windows Graphics Capture into D3D11 textures, ready
//! to hand straight to a hardware encoder without ever touching system memory.

pub mod d3d;
pub mod targets;
pub mod wgc;

pub use d3d::D3dDevice;
pub use wgc::{CaptureOptions, CaptureTarget, CapturedFrame, Capturer, is_supported};
