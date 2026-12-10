use std::path::Path;
use std::time::Instant;

use anyhow::{bail, Result};
use unravel_core::preview::{keyframe_times, FrameDecoder};

fn main() -> Result<()> {
    let Some(path) = std::env::args().nth(1) else {
        bail!("usage: scrub_bench <clip.mp4>");
    };
    let path = Path::new(&path);

    let times = keyframe_times(path);
    println!("{} keyframes, first {:?}", times.len(), &times[..times.len().min(4)]);

    let started = Instant::now();
    let mut decoder = FrameDecoder::open_seeking(path, 270)?;
    println!("open {:.1} ms, {:?}", started.elapsed().as_secs_f64() * 1000.0, decoder.dimensions());

    let started = Instant::now();
    let mut worst = 0.0f64;
    let mut off = 0.0f64;
    for &at in &times {
        let t = Instant::now();
        let frame = decoder.keyframe_at(at + 0.001)?;
        off = off.max((frame.timestamp_secs - at).abs());
        worst = worst.max(t.elapsed().as_secs_f64() * 1000.0);
    }
    println!(
        "strip: {:.0} ms total, {:.1} ms worst, {:.3} s max timestamp drift",
        started.elapsed().as_secs_f64() * 1000.0,
        worst,
        off
    );

    let mut decoder = FrameDecoder::open_scaled(path, 400)?;
    let at = times.get(times.len() / 2).copied().unwrap_or(0.0) + 0.5;
    let t = Instant::now();
    decoder.frame_at(at)?;
    println!("exact seek {:.1} ms", t.elapsed().as_secs_f64() * 1000.0);
    Ok(())
}
