//! Runs the real capture pipeline with no user interface, so its cost can be
//! measured on its own.
//!
//! The application as a whole and the pipeline inside it are two very different
//! numbers, and telling them apart is the only way to know which one to work
//! on. Anything this reports is the pipeline; the difference against the
//! application's own figure is the interface.
//!
//! `cargo run -p unravel-core --example headless -- 30`

use std::time::{Duration, Instant};

use anyhow::Result;
use unravel_core::config::Config;
use unravel_core::pipeline::{Event, Recorder};

fn main() -> Result<()> {
    let seconds: u64 = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "30".into())
        .parse()?;

    let config = Config::default();
    println!(
        "running the pipeline for {seconds}s at {}fps, quality {:?} (height {}, 0 means source)",
        config.video.fps,
        config.quality(),
        config.video.height,
    );

    let mut recorder = Recorder::start(config)?;
    let started = Instant::now();
    let mut last = None;

    while started.elapsed() < Duration::from_secs(seconds) {
        match recorder.events.recv_timeout(Duration::from_millis(500)) {
            Ok(Event::Stats(stats)) => last = Some(stats),
            Ok(Event::Failed(e)) => {
                eprintln!("pipeline failed: {e}");
                break;
            }
            Ok(_) => {}
            Err(_) => {}
        }
    }

    recorder.stop();

    if let Some(stats) = last {
        println!(
            "buffered {:.1}s / {:.0} MB, {} frames encoded ({} duplicated, {} dropped), {:.1} Mb/s",
            stats.buffered_secs,
            stats.buffered_bytes as f64 / 1_048_576.0,
            stats.encoded_frames,
            stats.duplicated_frames,
            stats.dropped_frames,
            stats.bitrate_mbps,
        );
    }

    Ok(())
}
