//! Smoke test for the preview decoder: pull a few frames out of a clip and
//! report what came back.
//!
//! `cargo run -p unravel-core --example decode_probe -- clip.mp4`

use std::path::PathBuf;

use anyhow::{bail, Result};
use unravel_core::preview::FrameDecoder;

fn main() -> Result<()> {
    let Some(path) = std::env::args().nth(1).map(PathBuf::from) else {
        bail!("usage: decode_probe <clip.mp4>");
    };

    let mut decoder = FrameDecoder::open(&path)?;
    let (width, height) = decoder.dimensions();
    println!("preview size: {width}x{height}");
    println!(
        "buffer orientation: {}",
        if decoder.is_bottom_up() {
            "bottom-up (needs flipping)"
        } else {
            "top-down (must not be flipped)"
        }
    );

    for requested in [0.0, 1.5, 3.0, 6.0] {
        match decoder.frame_at(requested) {
            Ok(frame) => {
                let expected = frame.width as usize * frame.height as usize * 4;
                // A frame of a real screen recording is never uniformly one
                // colour, so a non-trivial spread means real pixels arrived.
                let min = frame.rgba.iter().copied().min().unwrap_or(0);
                let max = frame.rgba.iter().copied().max().unwrap_or(0);
                println!(
                    "requested {requested:.1}s -> got {:.2}s, {} bytes (expected {expected}), pixel range {min}..{max}",
                    frame.timestamp_secs,
                    frame.rgba.len()
                );
                if frame.rgba.len() != expected {
                    bail!("frame buffer was the wrong size");
                }
            }
            Err(e) => println!("requested {requested:.1}s -> {e:#}"),
        }
    }

    Ok(())
}
