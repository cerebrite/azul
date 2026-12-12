use std::fs::File;
use std::io::BufWriter;
use std::path::Path;

use anyhow::{bail, Context, Result};
use azul_capture::{Chroma, ColorSettings, Converter, D3dDevice};
use azul_mux::mp4::VideoTrack;
use azul_mux::{annexb, Mp4Builder, ParameterSets, Sample, VideoCodec};
use azul_nvenc::{Encoder, EncoderConfig, Preset, RateControl};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Texture2D, D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};

use crate::clip::ClipInfo;
use crate::FrameDecoder;

const TIMESCALE: u32 = 90_000;
const MAX_HEIGHT: u32 = 720;

pub fn compress(source: &Path, output: &Path, fps: f64) -> Result<ClipInfo> {
    let mut decoder = FrameDecoder::open(source)?;
    let (source_width, source_height) = decoder.dimensions();
    let height = source_height.min(MAX_HEIGHT);
    let width = source_width * height / source_height;

    let device = D3dDevice::new()?;
    let fps = fps.round().max(1.0) as u32;
    let config = EncoderConfig {
        width: width.next_multiple_of(2),
        height: height.next_multiple_of(2),
        fps_numerator: fps,
        fps_denominator: 1,
        preset: Preset::P1,
        rate_control: RateControl::Vbr {
            average_bitrate: 7_500_000,
            max_bitrate: 8_000_000,
        },
        gop_length: fps * 2,
        ..EncoderConfig::default()
    };
    let mut converter = Converter::new(
        &device,
        config.width,
        config.height,
        ColorSettings::default(),
        Chroma::Yuv420,
        config.required_input_surfaces(),
    )?;
    let textures: Vec<_> = converter.surfaces().iter().map(|s| s.texture.clone()).collect();
    let mut encoder = Encoder::new(&device.device, config, &textures)?;

    let desc = D3D11_TEXTURE2D_DESC {
        Width: source_width,
        Height: source_height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        ..Default::default()
    };
    let mut frame_texture: Option<ID3D11Texture2D> = None;
    unsafe { device.device.CreateTexture2D(&desc, None, Some(&mut frame_texture)) }?;
    let frame_texture = frame_texture.context("no frame texture")?;

    let mut packets = Vec::new();
    while let Some(mut frame) = decoder.next()? {
        for pixel in frame.rgba.chunks_exact_mut(4) {
            pixel.swap(0, 2);
        }
        device.with_context(|context| unsafe {
            context.UpdateSubresource(
                &frame_texture,
                0,
                None,
                frame.rgba.as_ptr().cast(),
                source_width * 4,
                0,
            )
        });
        let surface = converter.convert(&device, &frame_texture)?;
        let pts = (frame.timestamp_secs * TIMESCALE as f64).round() as i64;
        packets.extend(encoder.encode(surface, pts, false)?);
    }
    packets.extend(encoder.finish()?);
    if packets.is_empty() {
        bail!("no frames could be decoded");
    }

    let mut sets = ParameterSets::default();
    let samples: Vec<Vec<u8>> = packets
        .iter()
        .map(|p| annexb::to_length_prefixed(VideoCodec::Avc.to_annexb(), &p.data, &mut sets))
        .collect();
    let mut builder = Mp4Builder::new(
        VideoTrack {
            codec: VideoCodec::Avc,
            width: config.width as u16,
            height: config.height as u16,
            timescale: TIMESCALE,
        },
        sets,
    )?;
    let video = builder.video_track();
    let origin = packets[0].dts;
    let frame_ticks = TIMESCALE / fps;
    for (index, (packet, data)) in packets.iter().zip(samples).enumerate() {
        let duration = packets
            .get(index + 1)
            .map_or(frame_ticks, |next| (next.dts - packet.dts) as u32);
        builder.push_sample(
            video,
            Sample::inline(
                data,
                (packet.dts - origin) as u64,
                duration,
                (packet.pts - packet.dts) as i32,
                packet.is_keyframe,
            ),
        );
    }
    crate::trim::push_mixed_audio(&mut builder, source, 128_000)?;

    let duration_secs = builder.duration_seconds();
    let frames = builder.sample_count(video);
    let mut out = BufWriter::new(
        File::create(output).with_context(|| format!("could not create {}", output.display()))?,
    );
    let bytes = builder.write(&mut out)?;
    Ok(ClipInfo {
        path: output.to_path_buf(),
        bytes,
        duration_secs,
        frames,
    })
}
