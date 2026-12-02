//! Times sequential decoding, which is what the editor does while playing.
//!
//! `cargo run -p unravel-core --example decode_bench -- clip.mp4 120`

use std::time::Instant;

use anyhow::{bail, Result};
use unravel_core::preview::FrameDecoder;

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let Some(path) = args.next() else {
        bail!("usage: decode_bench <clip.mp4> [frames]");
    };
    let count: usize = args.next().unwrap_or_else(|| "120".into()).parse()?;
    let max_height: u32 = args.next().unwrap_or_else(|| "0".into()).parse()?;

    let mut decoder = FrameDecoder::open_scaled(std::path::Path::new(&path), max_height)?;
    let (width, height) = decoder.dimensions();
    println!("{width}x{height}, decoding {count} frames in sequence");

    // The first frame carries the cost of starting the decoder, which would
    // otherwise be spread across the average and hide it.
    let _ = decoder.next()?;

    let started = Instant::now();
    let mut decoded = 0usize;
    let mut worst = 0.0f64;

    for _ in 0..count {
        let frame_started = Instant::now();
        match decoder.next()? {
            Some(_) => decoded += 1,
            None => break,
        }
        let ms = frame_started.elapsed().as_secs_f64() * 1000.0;
        worst = worst.max(ms);
    }

    let total = started.elapsed().as_secs_f64();
    println!(
        "{decoded} frames in {:.2}s: {:.2} ms/frame average, {worst:.2} ms worst, {:.0} fps",
        total,
        total * 1000.0 / decoded.max(1) as f64,
        decoded as f64 / total,
    );
    println!("one interface frame at 60fps has 16.7 ms for everything");

    Ok(())
}
