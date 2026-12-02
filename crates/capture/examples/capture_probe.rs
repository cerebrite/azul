//! Smoke test: capture the primary display for two seconds and report what the
//! pipeline actually saw.
//!
//! `cargo run -p unravel-capture --example capture_probe`

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use unravel_capture::{targets, CaptureOptions, Capturer, D3dDevice};
use windows::Win32::Graphics::Direct3D11::D3D11_TEXTURE2D_DESC;

fn main() -> Result<()> {
    if !unravel_capture::is_supported() {
        bail!("Windows Graphics Capture is not supported on this system");
    }

    let monitors = targets::monitors();
    println!("displays:");
    for m in &monitors {
        println!(
            "  {} {}x{}{}",
            m.device_name,
            m.width,
            m.height,
            if m.is_primary { " (primary)" } else { "" }
        );
    }
    let Some(primary) = monitors.first() else {
        bail!("no displays found");
    };

    let visible_windows = targets::windows();
    println!("capturable windows: {}", visible_windows.len());
    for w in visible_windows.iter().take(5) {
        println!("  {}", w.title);
    }

    let device = Arc::new(D3dDevice::new()?);
    let capturer = Capturer::new(device, primary.target(), CaptureOptions::default())?;
    println!("\ncapturing {} for 2s...", primary.device_name);

    let start = Instant::now();
    let mut taken = 0u32;
    let mut last_desc: Option<D3D11_TEXTURE2D_DESC> = None;

    // Poll at 240 Hz so the count reflects what the compositor delivers rather
    // than how often this loop happens to look.
    while start.elapsed() < Duration::from_secs(2) {
        if let Some(frame) = capturer.take_frame()? {
            taken += 1;
            if last_desc.is_none() {
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                // SAFETY: the texture is live for as long as `frame` is.
                unsafe { frame.texture.GetDesc(&mut desc) };
                last_desc = Some(desc);
            }
        }
        capturer.reconcile_size()?;
        std::thread::sleep(Duration::from_micros(4166));
    }

    let elapsed = start.elapsed().as_secs_f64();
    println!("frames consumed: {taken} ({:.1}/s)", taken as f64 / elapsed);
    println!(
        "frames superseded before pickup: {}",
        capturer.dropped_frames()
    );
    if let Some(d) = last_desc {
        println!(
            "texture: {}x{} format {:?} usage {:?} bind 0x{:x}",
            d.Width, d.Height, d.Format, d.Usage, d.BindFlags
        );
    } else {
        bail!("no frames arrived; the capture never started");
    }

    Ok(())
}
