//! Smoke test: capture from a source for a few seconds, encode to AAC, and
//! write an ADTS file that any player can open.
//!
//! `cargo run -p unravel-audio --example audio_probe -- system out.aac`
//! `cargo run -p unravel-audio --example audio_probe -- mic out.aac`
//! `cargo run -p unravel-audio --example audio_probe -- proc:chrome.exe out.aac`

use std::fs::File;
use std::io::{BufWriter, Write};
use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use unravel_audio::{format, AacEncoder, AudioCapture, AudioSource};

fn main() -> Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    let mut args = std::env::args().skip(1);
    let which = args.next().unwrap_or_else(|| "system".into());
    let path = args.next().unwrap_or_else(|| "out.aac".into());
    let seconds: u64 = args.next().and_then(|s| s.parse().ok()).unwrap_or(5);

    let source = match which.as_str() {
        "system" => AudioSource::SystemLoopback,
        "mic" => AudioSource::Microphone { device: String::new() },
        other if other.starts_with("proc:") => AudioSource::Process {
            executable: other.trim_start_matches("proc:").to_string(),
            exclude: false,
        },
        other if other.starts_with("excl:") => AudioSource::Process {
            executable: other.trim_start_matches("excl:").to_string(),
            exclude: true,
        },
        other => bail!("unknown source '{other}'; use system, mic, proc:<exe> or excl:<exe>"),
    };

    println!("source: {source:?}");
    let capture = AudioCapture::start(source)?;
    println!("device rate: {} Hz", capture.sample_rate);

    let mut encoder = AacEncoder::new(capture.sample_rate, 2, 128_000)?;
    println!(
        "AudioSpecificConfig: {:02x?}",
        encoder.audio_specific_config()?
    );

    let mut out = BufWriter::new(File::create(&path)?);
    let mut packets = 0usize;
    let mut bytes = 0usize;
    let mut frames = 0usize;
    let mut silent_chunks = 0usize;
    let mut peak = 0i16;

    let deadline = Instant::now() + Duration::from_secs(seconds);
    while Instant::now() < deadline {
        let Ok(chunk) = capture.chunks.recv_timeout(Duration::from_millis(500)) else {
            continue;
        };
        frames += chunk.samples.len() / 2;
        if chunk.silent {
            silent_chunks += 1;
        }
        peak = peak.max(
            chunk
                .samples
                .iter()
                .map(|s| s.saturating_abs())
                .max()
                .unwrap_or(0),
        );
        log::debug!(
            "chunk: {} frames, silent={}",
            chunk.samples.len() / 2,
            chunk.silent
        );

        if std::env::var_os("UNRAVEL_NO_ENCODE").is_some() {
            continue;
        }

        for packet in encoder.encode(&chunk.samples, chunk.wall_100ns)? {
            bytes += packet.data.len();
            packets += 1;
            write_adts(&mut out, &packet.data, capture.sample_rate, 2)?;
        }
    }

    for packet in encoder.finish()? {
        bytes += packet.data.len();
        packets += 1;
        write_adts(&mut out, &packet.data, capture.sample_rate, 2)?;
    }
    out.flush()?;

    println!(
        "captured {frames} frames ({:.2}s of audio)",
        frames as f64 / capture.sample_rate as f64
    );
    println!("{silent_chunks} silent buffers, peak amplitude {peak}");
    println!("{packets} AAC packets, {bytes} bytes -> {path}");

    if packets == 0 {
        bail!("no audio was encoded");
    }
    Ok(())
}

/// Wraps a raw AAC frame in an ADTS header so the output is playable on its
/// own. The MP4 muxer stores raw frames instead, with the configuration in the
/// sample entry.
fn write_adts(out: &mut impl Write, frame: &[u8], sample_rate: u32, channels: u16) -> Result<()> {
    let Some(rate_index) = format::sample_rate_index(sample_rate) else {
        bail!("AAC cannot represent {sample_rate} Hz");
    };
    let length = frame.len() + 7;

    let header = [
        0xFF,
        0xF1, // MPEG-4, no CRC
        // Object type 2 (AAC-LC) minus one, rate index, channel config.
        (1 << 6) | (rate_index << 2) | ((channels as u8 >> 2) & 1),
        ((channels as u8 & 3) << 6) | ((length >> 11) as u8 & 0x03),
        ((length >> 3) & 0xFF) as u8,
        (((length & 7) << 5) as u8) | 0x1F,
        0xFC,
    ];

    out.write_all(&header)?;
    out.write_all(frame)?;
    Ok(())
}
