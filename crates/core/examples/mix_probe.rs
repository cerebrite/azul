use std::path::Path;

use anyhow::{bail, Result};
use unravel_core::trim::{audio_tracks, mix_audio};

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let (Some(source), Some(output)) = (args.next(), args.next()) else {
        bail!("usage: mix_probe <clip.mp4> <out.mp4>");
    };
    let info = mix_audio(Path::new(&source), Path::new(&output))?;
    println!("{:.1} s, {} frames, {} bytes, tracks {:?}", info.duration_secs, info.frames, info.bytes, audio_tracks(Path::new(&output))?);
    Ok(())
}
