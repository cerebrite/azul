//! Encodes flat colours through a chosen chroma layout so the result can be
//! decoded and compared against what went in.
//!
//! Reporting 4:4:4 proves the format, not the packing. AYUV puts V, U, Y and A
//! in that byte order, and getting it wrong yields a stream that still says
//! 4:4:4 while the colours are scrambled. This writes a stream a decoder can
//! check.
//!
//! `cargo run -p unravel-nvenc --example chroma_check -- 444 out.h264`

use std::fs::File;
use std::io::{BufWriter, Write};

use anyhow::{bail, Result};
use unravel_capture::{Chroma, ColorSettings, Converter, D3dDevice};
use unravel_nvenc::{Encoder, EncoderConfig, Preset, RateControl, Tuning};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_SHADER_RESOURCE, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC, D3D11_USAGE_IMMUTABLE,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};

const WIDTH: u32 = 640;
const HEIGHT: u32 = 480;

/// The colours written, in order, one per frame. Saturated primaries are the
/// harshest test of chroma handling.
const COLOURS: [(u8, u8, u8); 4] = [
    (255, 0, 0),     // red
    (0, 255, 0),     // green
    (0, 0, 255),     // blue
    (255, 255, 255), // white
];

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let mode = args.next().unwrap_or_else(|| "444".into());
    let path = args.next().unwrap_or_else(|| "chroma.h264".into());

    let chroma = match mode.as_str() {
        "444" => Chroma::Yuv444,
        "420" => Chroma::Yuv420,
        other => bail!("unknown mode '{other}', use 444 or 420"),
    };

    let config = EncoderConfig {
        width: WIDTH,
        height: HEIGHT,
        fps_numerator: 30,
        fps_denominator: 1,
        // The lowest quantiser available, so what comes back differs from what
        // went in only through the chroma handling under test.
        rate_control: RateControl::ConstantQuality { qp: 1 },
        preset: Preset::P7,
        tuning: Tuning::HighQuality,
        gop_length: 1,
        full_chroma: chroma == Chroma::Yuv444,
        ..Default::default()
    };

    let device = D3dDevice::new()?;
    let mut converter = Converter::new(
        &device,
        WIDTH,
        HEIGHT,
        ColorSettings::default(),
        chroma,
        config.required_input_surfaces(),
    )?;

    let textures: Vec<_> = converter
        .surfaces()
        .iter()
        .map(|s| s.texture.clone())
        .collect();
    let mut encoder = Encoder::new(&device.device, config, &textures)?;

    let mut out = BufWriter::new(File::create(&path)?);
    let mut written = 0usize;
    let mut bytes = 0usize;
    println!("writing {} frames as {mode} to {path}", COLOURS.len());

    for (index, (r, g, b)) in COLOURS.iter().enumerate() {
        // BGRA, which is what capture hands over.
        let pixel = [*b, *g, *r, 255u8];
        let pixels: Vec<u8> = pixel
            .iter()
            .copied()
            .cycle()
            .take((WIDTH * HEIGHT * 4) as usize)
            .collect();

        let desc = D3D11_TEXTURE2D_DESC {
            Width: WIDTH,
            Height: HEIGHT,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_IMMUTABLE,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let init = D3D11_SUBRESOURCE_DATA {
            pSysMem: pixels.as_ptr() as *const std::ffi::c_void,
            SysMemPitch: WIDTH * 4,
            SysMemSlicePitch: 0,
        };
        let mut source = None;
        // SAFETY: the descriptor matches the data supplied alongside it.
        unsafe {
            device
                .device
                .CreateTexture2D(&desc, Some(&init), Some(&mut source))
        }?;
        let source = source.unwrap();

        let surface = converter.convert(&device, &source)?;
        let packets = encoder.encode(surface, index as i64, true)?;
        written += packets.len();
        for packet in packets {
            bytes += packet.data.len();
            out.write_all(&packet.data)?;
        }
    }

    let tail = encoder.finish()?;
    written += tail.len();
    for packet in tail {
        bytes += packet.data.len();
        out.write_all(&packet.data)?;
    }
    out.flush()?;
    println!("wrote {written} packets, {bytes} bytes");

    println!("expected colours, in order:");
    for (r, g, b) in COLOURS {
        println!("  rgb({r}, {g}, {b})");
    }

    Ok(())
}
