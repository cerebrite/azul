//! End-to-end check: capture the primary display, convert to NV12 on the GPU,
//! encode with NVENC, and write an Annex B elementary stream.
//!
//! `cargo run -p unravel-nvenc --example record_raw -- 5 out.h264`

use std::fs::File;
use std::io::{BufWriter, Write};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use unravel_capture::{
    targets, CaptureOptions, Capturer, Chroma, ColorSettings, Converter, D3dDevice,
};
use unravel_nvenc::{Encoder, EncoderConfig};

fn main() -> Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    let mut args = std::env::args().skip(1);
    let seconds: u64 = args.next().unwrap_or_else(|| "5".into()).parse()?;
    let path = args.next().unwrap_or_else(|| "out.h264".into());

    let Some(monitor) = targets::monitors().into_iter().find(|m| m.is_primary) else {
        bail!("no primary display");
    };

    let device = Arc::new(D3dDevice::new()?);
    let capturer = Capturer::new(device.clone(), monitor.target(), CaptureOptions::default())?;

    let config = EncoderConfig {
        width: monitor.width.next_multiple_of(2),
        height: monitor.height.next_multiple_of(2),
        fps_numerator: 60,
        fps_denominator: 1,
        ..Default::default()
    };

    let color = ColorSettings::default();
    let mut converter = Converter::new(
        &device,
        config.width,
        config.height,
        color,
        Chroma::Yuv420,
        config.required_input_surfaces(),
    )?;

    let textures: Vec<_> = converter
        .surfaces()
        .iter()
        .map(|s| s.texture.clone())
        .collect();
    let mut encoder = Encoder::new(&device.device, config, &textures)?;

    println!(
        "recording {}x{} @ {} fps for {seconds}s -> {path}",
        config.width,
        config.height,
        config.fps()
    );
    println!("sequence header: {} bytes", encoder.sequence_header().len());

    let mut out = BufWriter::new(File::create(&path)?);
    let mut bytes = 0usize;
    let mut encoded = 0i64;
    let mut keyframes = 0u32;
    let mut duplicated = 0u32;

    // Fixed-rate pacing. When nothing on screen changed, the previous surface is
    // resubmitted so the output stays constant frame rate; the encoder spends
    // almost nothing on an identical frame.
    let frame_interval = Duration::from_secs_f64(1.0 / config.fps());
    let start = Instant::now();
    let deadline = start + Duration::from_secs(seconds);
    let mut next_tick = start;
    let mut last_surface: Option<usize> = None;

    while Instant::now() < deadline {
        next_tick += frame_interval;

        capturer.reconcile_size()?;

        let surface = match capturer.take_frame()? {
            Some(frame) => Some(converter.convert(&device, &frame.texture)?),
            None => {
                duplicated += 1;
                last_surface
            }
        };

        let Some(surface) = surface else {
            // Nothing has been captured yet; wait for the first frame.
            std::thread::sleep(frame_interval);
            continue;
        };
        last_surface = Some(surface);

        for packet in encoder.encode(surface, encoded, false)? {
            bytes += packet.data.len();
            keyframes += packet.is_keyframe as u32;
            out.write_all(&packet.data)?;
        }
        encoded += 1;

        let now = Instant::now();
        if next_tick > now {
            std::thread::sleep(next_tick - now);
        }
    }

    for packet in encoder.finish()? {
        bytes += packet.data.len();
        keyframes += packet.is_keyframe as u32;
        out.write_all(&packet.data)?;
    }
    out.flush()?;

    let elapsed = start.elapsed().as_secs_f64();
    println!(
        "encoded {encoded} frames in {elapsed:.1}s ({:.1} fps), {duplicated} duplicated, {keyframes} keyframes",
        encoded as f64 / elapsed
    );
    println!(
        "{} bytes ({:.2} Mb/s), {} frames dropped by capture",
        bytes,
        (bytes as f64 * 8.0) / elapsed / 1_000_000.0,
        capturer.dropped_frames()
    );

    Ok(())
}
