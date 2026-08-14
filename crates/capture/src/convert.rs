//! GPU colour conversion from the captured BGRA surface into a format the
//! hardware encoder accepts.
//!
//! Two chroma layouts are supported. NV12 subsamples colour to a quarter
//! resolution, which is what every player expects and what keeps files small.
//! AYUV keeps a full chroma sample per pixel, which is the only way text, thin
//! lines and hard colour edges survive intact; no quantiser setting can
//! recover what subsampling has already thrown away.

use anyhow::{bail, Context, Result};
use windows::core::PCSTR;
use windows::Win32::Graphics::Direct3D::Fxc::{D3DCompile, D3DCOMPILE_OPTIMIZATION_LEVEL3};
use windows::Win32::Graphics::Direct3D::{ID3DBlob, D3D11_SRV_DIMENSION_TEXTURE2D};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Buffer, ID3D11ComputeShader, ID3D11ShaderResourceView, ID3D11Texture2D,
    ID3D11UnorderedAccessView, D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_RENDER_TARGET,
    D3D11_BIND_SHADER_RESOURCE, D3D11_BIND_UNORDERED_ACCESS, D3D11_BUFFER_DESC,
    D3D11_CPU_ACCESS_WRITE, D3D11_FEATURE_DATA_FORMAT_SUPPORT2, D3D11_FEATURE_FORMAT_SUPPORT2,
    D3D11_FORMAT_SUPPORT2_UAV_TYPED_STORE, D3D11_MAP_WRITE_DISCARD, D3D11_RESOURCE_MISC_SHARED,
    D3D11_SHADER_RESOURCE_VIEW_DESC, D3D11_SHADER_RESOURCE_VIEW_DESC_0, D3D11_TEX2D_SRV,
    D3D11_TEX2D_UAV, D3D11_TEXTURE2D_DESC, D3D11_UAV_DIMENSION_TEXTURE2D,
    D3D11_UNORDERED_ACCESS_VIEW_DESC, D3D11_UNORDERED_ACCESS_VIEW_DESC_0, D3D11_USAGE_DEFAULT,
    D3D11_USAGE_DYNAMIC,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_AYUV, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12,
    DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R8G8_UNORM, DXGI_FORMAT_R8_UNORM, DXGI_SAMPLE_DESC,
};

use crate::d3d::D3dDevice;

/// Which luma coefficients to use. HD content is BT.709; the BT.601 option
/// exists for parity with older tools and for sub-720p capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColorMatrix {
    #[default]
    Bt709,
    Bt601,
}

impl ColorMatrix {
    /// (Kr, Kg, Kb)
    fn coefficients(self) -> (f32, f32, f32) {
        match self {
            ColorMatrix::Bt709 => (0.2126, 0.7152, 0.0722),
            ColorMatrix::Bt601 => (0.299, 0.587, 0.114),
        }
    }
}

/// Whether luma occupies 16-235 (limited, what virtually every player expects)
/// or 0-255 (full).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColorRange {
    #[default]
    Limited,
    Full,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ColorSettings {
    pub matrix: ColorMatrix,
    pub range: ColorRange,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ShaderParams {
    luma_size: [u32; 2],
    source_size: [u32; 2],
    luma_coef: [f32; 4],
    chroma_coef: [f32; 4],
    scale: [f32; 4],
}

impl ShaderParams {
    fn new(color: ColorSettings, luma: (u32, u32), source: (u32, u32)) -> Self {
        let (kr, kg, kb) = color.matrix.coefficients();

        // Limited range packs luma into 16..235 and chroma into 16..240; full
        // range uses the whole byte. Everything is expressed as a 0..1 float
        // because the plane views are UNORM.
        let (luma_scale, luma_offset, chroma_scale) = match color.range {
            ColorRange::Limited => (219.0 / 255.0, 16.0 / 255.0, 224.0 / 255.0),
            ColorRange::Full => (1.0, 0.0, 1.0),
        };

        Self {
            luma_size: [luma.0, luma.1],
            source_size: [source.0, source.1],
            luma_coef: [kr, kg, kb, luma_offset],
            chroma_coef: [
                1.0 / (2.0 * (1.0 - kb)),
                1.0 / (2.0 * (1.0 - kr)),
                chroma_scale,
                128.0 / 255.0,
            ],
            scale: [luma_scale, 0.0, 0.0, 0.0],
        }
    }
}

/// How colour is stored in the surface handed to the encoder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Chroma {
    /// Colour at a quarter resolution. Small files, universal playback, and
    /// visibly soft on text and hard edges.
    #[default]
    Yuv420,
    /// A full colour sample per pixel. Noticeably sharper on anything with fine
    /// detail, at a substantially higher bitrate, and not every player accepts
    /// it.
    Yuv444,
}

/// One destination surface plus the views the shader writes through.
///
/// NV12 needs two, one per plane. AYUV is a single packed plane and needs one.
pub struct Surface {
    pub texture: ID3D11Texture2D,
    /// Held pre-wrapped in the shape the binding call wants, so a frame binds
    /// straight from here. Building this list per frame instead would allocate
    /// and touch a reference count on every one of them.
    uavs: Vec<Option<ID3D11UnorderedAccessView>>,
}

/// How many source views to keep. A capture frame pool rotates through a
/// handful of textures, so this only needs to cover that set with room to
/// spare.
const MAX_CACHED_VIEWS: usize = 8;

/// Converts captured BGRA textures into the layout the encoder takes.
///
/// Output goes to a ring of surfaces rather than a single texture: with
/// B-frames or lookahead enabled the encoder keeps input surfaces referenced
/// for several frames, so overwriting one immediately would corrupt frames
/// still queued inside NVENC.
pub struct Converter {
    shader: ID3D11ComputeShader,
    params_buffer: ID3D11Buffer,
    surfaces: Vec<Surface>,
    next_surface: usize,
    width: u32,
    height: u32,
    color: ColorSettings,
    chroma: Chroma,
    /// Cached views, keyed by the source texture each was created for.
    ///
    /// Capture hands back a small rotating set of pool textures, so this has
    /// to hold several: a single slot would be looking at the wrong texture on
    /// almost every frame and rebuild the view each time, which is the cost it
    /// exists to avoid. A short linear scan over a handful of pointers is
    /// cheaper than any map worth the name.
    cached_srvs: Vec<(ID3D11Texture2D, ID3D11ShaderResourceView)>,
}

// SAFETY: every method takes `&mut self` or goes through the device's context
// mutex, so the contained interfaces are never touched concurrently.
unsafe impl Send for Converter {}

impl Converter {
    /// `width`/`height` are rounded up to even values, since NV12 chroma is
    /// subsampled 2x2 and encoders reject odd dimensions.
    ///
    /// `surface_count` must be at least as large as the number of frames the
    /// encoder can hold at once (B-frames plus lookahead depth, plus headroom).
    pub fn new(
        device: &D3dDevice,
        width: u32,
        height: u32,
        color: ColorSettings,
        chroma: Chroma,
        surface_count: usize,
    ) -> Result<Self> {
        // Even dimensions are required by 4:2:0 and harmless for 4:4:4, so both
        // are rounded the same way rather than branching.
        let width = width.next_multiple_of(2);
        let height = height.next_multiple_of(2);
        let surface_count = surface_count.max(1);

        let format = match chroma {
            Chroma::Yuv420 => DXGI_FORMAT_NV12,
            Chroma::Yuv444 => DXGI_FORMAT_AYUV,
        };
        ensure_uav_support(device, format)?;

        let shader = compile_shader(device, chroma)?;

        let mut surfaces = Vec::with_capacity(surface_count);
        for _ in 0..surface_count {
            let texture = create_texture(device, width, height, format)?;
            let uavs = match chroma {
                // For planar formats D3D11 picks the plane from the view
                // format: R8 addresses luma, R8G8 the interleaved chroma.
                Chroma::Yuv420 => vec![
                    Some(create_plane_uav(device, &texture, DXGI_FORMAT_R8_UNORM)?),
                    Some(create_plane_uav(device, &texture, DXGI_FORMAT_R8G8_UNORM)?),
                ],
                // AYUV is one packed plane, addressed as four bytes per pixel.
                Chroma::Yuv444 => vec![Some(create_plane_uav(
                    device,
                    &texture,
                    DXGI_FORMAT_R8G8B8A8_UNORM,
                )?)],
            };
            surfaces.push(Surface { texture, uavs });
        }

        let params_buffer = create_params_buffer(device)?;

        Ok(Self {
            shader,
            params_buffer,
            surfaces,
            next_surface: 0,
            width,
            height,
            color,
            chroma,
            cached_srvs: Vec::new(),
        })
    }

    pub fn chroma(&self) -> Chroma {
        self.chroma
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Every output surface, in ring order. The encoder registers all of them
    /// up front so that per-frame submission is just a map/unmap.
    pub fn surfaces(&self) -> &[Surface] {
        &self.surfaces
    }

    /// Changes the colour matrix or range for subsequent frames.
    pub fn set_color(&mut self, color: ColorSettings) {
        self.color = color;
    }

    /// Converts `source` into the next NV12 surface in the ring.
    ///
    /// Returns the index of the surface written, which the caller pairs with
    /// the matching registered encoder resource.
    ///
    /// The source may be smaller or larger than the output; the shader clamps
    /// reads, so a mismatch crops rather than reading out of bounds.
    pub fn convert(&mut self, device: &D3dDevice, source: &ID3D11Texture2D) -> Result<usize> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: `source` is a live texture supplied by the caller.
        unsafe { source.GetDesc(&mut desc) };

        if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
            bail!("expected a BGRA8 source texture, got {:?}", desc.Format);
        }

        let srv = self.shader_resource_view(device, source, &desc)?;
        let params = ShaderParams::new(
            self.color,
            (self.width, self.height),
            (desc.Width, desc.Height),
        );

        let index = self.next_surface;
        self.next_surface = (self.next_surface + 1) % self.surfaces.len();
        let surface = &self.surfaces[index];

        device.with_context(|ctx| -> Result<()> {
            // SAFETY: all views and buffers below belong to this device and stay
            // alive for the duration of the call; the context is exclusively
            // ours inside this closure.
            unsafe {
                let mut mapped = Default::default();
                ctx.Map(
                    &self.params_buffer,
                    0,
                    D3D11_MAP_WRITE_DISCARD,
                    0,
                    Some(&mut mapped),
                )
                .context("failed to map conversion constant buffer")?;
                std::ptr::copy_nonoverlapping(
                    &params as *const ShaderParams,
                    mapped.pData as *mut ShaderParams,
                    1,
                );
                ctx.Unmap(&self.params_buffer, 0);

                ctx.CSSetShader(&self.shader, None);
                ctx.CSSetConstantBuffers(0, Some(&[Some(self.params_buffer.clone())]));
                ctx.CSSetShaderResources(0, Some(&[Some(srv.clone())]));

                ctx.CSSetUnorderedAccessViews(
                    0,
                    surface.uavs.len() as u32,
                    Some(surface.uavs.as_ptr()),
                    None,
                );

                // Subsampled output covers a 2x2 block per thread; full chroma
                // covers one pixel per thread.
                let (pixels_x, pixels_y) = match self.chroma {
                    Chroma::Yuv420 => (self.width.div_ceil(2), self.height.div_ceil(2)),
                    Chroma::Yuv444 => (self.width, self.height),
                };
                ctx.Dispatch(pixels_x.div_ceil(8), pixels_y.div_ceil(8), 1);

                // Unbind the views so the encoder can read the texture and the
                // next frame's source can be bound as an SRV.
                // A fixed-size array on the stack: two entries covers both
                // layouts, and only the first `len` of them are read.
                let cleared: [Option<ID3D11UnorderedAccessView>; 2] = [None, None];
                ctx.CSSetUnorderedAccessViews(
                    0,
                    surface.uavs.len() as u32,
                    Some(cleared.as_ptr()),
                    None,
                );
                ctx.CSSetShaderResources(0, Some(&[None]));
            }
            Ok(())
        })?;

        Ok(index)
    }

    fn shader_resource_view(
        &mut self,
        device: &D3dDevice,
        source: &ID3D11Texture2D,
        desc: &D3D11_TEXTURE2D_DESC,
    ) -> Result<ID3D11ShaderResourceView> {
        if let Some((_, srv)) = self.cached_srvs.iter().find(|(t, _)| t == source) {
            return Ok(srv.clone());
        }

        if desc.BindFlags & D3D11_BIND_SHADER_RESOURCE.0 as u32 == 0 {
            bail!("capture texture is not bindable as a shader resource");
        }

        let srv_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            ViewDimension: D3D11_SRV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_SRV {
                    MostDetailedMip: 0,
                    MipLevels: 1,
                },
            },
        };

        let mut srv = None;
        // SAFETY: `source` is a live texture with SHADER_RESOURCE binding, and
        // the descriptor matches its format.
        unsafe {
            device
                .device
                .CreateShaderResourceView(source, Some(&srv_desc), Some(&mut srv))
        }
        .context("failed to create a view of the capture texture")?;
        let srv = srv.expect("CreateShaderResourceView succeeded with no view");

        // Bounded so a capture that somehow keeps producing fresh textures
        // cannot grow this without limit. Dropping the oldest suits a pool
        // that rotates in order.
        if self.cached_srvs.len() >= MAX_CACHED_VIEWS {
            self.cached_srvs.remove(0);
        }
        self.cached_srvs.push((source.clone(), srv.clone()));
        Ok(srv)
    }
}

/// Unordered-access writes are how the shader reaches the surface. The feature
/// is widely available but not guaranteed, so fail with a clear message rather
/// than producing corrupt output.
fn ensure_uav_support(device: &D3dDevice, format: DXGI_FORMAT) -> Result<()> {
    let mut support = D3D11_FEATURE_DATA_FORMAT_SUPPORT2 {
        InFormat: format,
        OutFormatSupport2: 0,
    };
    // SAFETY: the struct matches the feature enum being queried.
    let hr = unsafe {
        device.device.CheckFeatureSupport(
            D3D11_FEATURE_FORMAT_SUPPORT2,
            &mut support as *mut _ as *mut std::ffi::c_void,
            size_of::<D3D11_FEATURE_DATA_FORMAT_SUPPORT2>() as u32,
        )
    };

    // A driver that refuses the query at all is treated as capable; the view
    // creation below will fail loudly if it is not.
    if hr.is_ok() && support.OutFormatSupport2 & D3D11_FORMAT_SUPPORT2_UAV_TYPED_STORE.0 as u32 == 0
    {
        bail!("this GPU cannot write {format:?} surfaces from a compute shader");
    }
    Ok(())
}

fn create_texture(
    device: &D3dDevice,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
) -> Result<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        // RENDER_TARGET is required alongside SHARED for NVENC to register the
        // resource on some driver versions.
        BindFlags: (D3D11_BIND_UNORDERED_ACCESS.0
            | D3D11_BIND_SHADER_RESOURCE.0
            | D3D11_BIND_RENDER_TARGET.0) as u32,
        CPUAccessFlags: 0,
        MiscFlags: D3D11_RESOURCE_MISC_SHARED.0 as u32,
    };

    let mut texture = None;
    // SAFETY: the descriptor is fully initialised and no initial data is given.
    unsafe {
        device
            .device
            .CreateTexture2D(&desc, None, Some(&mut texture))
    }
    .with_context(|| format!("failed to create the {format:?} encoder surface"))?;
    Ok(texture.expect("CreateTexture2D succeeded with no texture"))
}

fn create_plane_uav(
    device: &D3dDevice,
    texture: &ID3D11Texture2D,
    format: DXGI_FORMAT,
) -> Result<ID3D11UnorderedAccessView> {
    // For planar formats D3D11 picks the plane from the view format:
    // R8_UNORM addresses luma, R8G8_UNORM addresses the interleaved chroma.
    // A packed format takes a single view over the whole surface.
    let desc = D3D11_UNORDERED_ACCESS_VIEW_DESC {
        Format: format,
        ViewDimension: D3D11_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D11_UNORDERED_ACCESS_VIEW_DESC_0 {
            Texture2D: D3D11_TEX2D_UAV { MipSlice: 0 },
        },
    };

    let mut uav = None;
    // SAFETY: `texture` is a live NV12 texture created with UNORDERED_ACCESS.
    unsafe {
        device
            .device
            .CreateUnorderedAccessView(texture, Some(&desc), Some(&mut uav))
    }
    .with_context(|| format!("failed to create a {format:?} view of the encoder surface"))?;
    Ok(uav.expect("CreateUnorderedAccessView succeeded with no view"))
}

fn create_params_buffer(device: &D3dDevice) -> Result<ID3D11Buffer> {
    let desc = D3D11_BUFFER_DESC {
        ByteWidth: size_of::<ShaderParams>() as u32,
        Usage: D3D11_USAGE_DYNAMIC,
        BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
        CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
        MiscFlags: 0,
        StructureByteStride: 0,
    };

    let mut buffer = None;
    // SAFETY: the descriptor is fully initialised and no initial data is given.
    unsafe { device.device.CreateBuffer(&desc, None, Some(&mut buffer)) }
        .context("failed to create the conversion constant buffer")?;
    Ok(buffer.expect("CreateBuffer succeeded with no buffer"))
}

fn compile_shader(device: &D3dDevice, chroma: Chroma) -> Result<ID3D11ComputeShader> {
    const NV12: &str = include_str!("../shaders/bgra_to_nv12.hlsl");
    const AYUV: &str = include_str!("../shaders/bgra_to_ayuv.hlsl");
    let source = match chroma {
        Chroma::Yuv420 => NV12,
        Chroma::Yuv444 => AYUV,
    };

    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;

    // Compiling at startup costs a millisecond or two and avoids shipping a
    // build-time dependency on fxc.
    // SAFETY: the source is a NUL-free &str whose pointer and length are passed
    // together, and both out parameters are valid.
    let hr = unsafe {
        D3DCompile(
            source.as_ptr() as *const std::ffi::c_void,
            source.len(),
            PCSTR::null(),
            None,
            None,
            windows::core::s!("main"),
            windows::core::s!("cs_5_0"),
            D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &mut code,
            Some(&mut errors),
        )
    };

    if let Err(e) = hr {
        let message = errors
            .and_then(|blob| {
                // SAFETY: the error blob, when present, holds a NUL-terminated
                // string of the reported length.
                unsafe {
                    let ptr = blob.GetBufferPointer() as *const u8;
                    let len = blob.GetBufferSize();
                    std::str::from_utf8(std::slice::from_raw_parts(ptr, len))
                        .ok()
                        .map(str::to_owned)
                }
            })
            .unwrap_or_else(|| e.to_string());
        bail!("the {chroma:?} conversion shader failed to compile: {message}");
    }

    let code = code.expect("D3DCompile succeeded with no bytecode");
    // SAFETY: the blob holds `GetBufferSize` bytes of valid DXBC.
    let bytecode = unsafe {
        std::slice::from_raw_parts(code.GetBufferPointer() as *const u8, code.GetBufferSize())
    };

    let mut shader = None;
    // SAFETY: `bytecode` is valid compute shader bytecode from D3DCompile.
    unsafe {
        device
            .device
            .CreateComputeShader(bytecode, None, Some(&mut shader))
    }
    .context("failed to create the conversion compute shader")?;
    Ok(shader.expect("CreateComputeShader succeeded with no shader"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_CPU_ACCESS_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SUBRESOURCE_DATA,
        D3D11_USAGE_IMMUTABLE, D3D11_USAGE_STAGING,
    };

    /// One converted 2x2 block, as the bytes that land in the NV12 planes.
    struct Yuv {
        y: u8,
        u: u8,
        v: u8,
    }

    fn convert_solid_color(bgra: [u8; 4], color: ColorSettings) -> Yuv {
        let device = D3dDevice::new().expect("no D3D11 device");
        let mut converter =
            Converter::new(&device, 2, 2, color, Chroma::Yuv420, 1).expect("converter");

        // A 2x2 source of one flat colour: the whole block collapses to a
        // single chroma sample, which is exactly what we want to check.
        let pixels: Vec<u8> = bgra.iter().copied().cycle().take(4 * 4).collect();
        let desc = D3D11_TEXTURE2D_DESC {
            Width: 2,
            Height: 2,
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
            SysMemPitch: 2 * 4,
            SysMemSlicePitch: 0,
        };
        let mut source = None;
        unsafe {
            device
                .device
                .CreateTexture2D(&desc, Some(&init), Some(&mut source))
        }
        .expect("source texture");
        let source = source.unwrap();

        let index = converter.convert(&device, &source).expect("convert");

        // Read the NV12 result back through a staging copy.
        let staging_desc = D3D11_TEXTURE2D_DESC {
            Width: 2,
            Height: 2,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut staging = None;
        unsafe {
            device
                .device
                .CreateTexture2D(&staging_desc, None, Some(&mut staging))
        }
        .expect("staging texture");
        let staging = staging.unwrap();

        let output = converter.surfaces()[index].texture.clone();
        device.with_context(|ctx| unsafe { ctx.CopyResource(&staging, &output) });

        device.with_context(|ctx| unsafe {
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            ctx.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .expect("map staging");
            let base = mapped.pData as *const u8;
            let pitch = mapped.RowPitch as usize;
            // NV12 staging memory is the luma plane followed immediately by the
            // interleaved chroma plane, both at the same row pitch.
            let y = *base;
            let u = *base.add(pitch * 2);
            let v = *base.add(pitch * 2 + 1);
            ctx.Unmap(&staging, 0);
            Yuv { y, u, v }
        })
    }

    /// Values from the BT.709 limited-range definition. A one-step tolerance
    /// covers GPU rounding of the final UNORM store.
    #[test]
    fn bt709_limited_matches_reference_values() {
        let color = ColorSettings {
            matrix: ColorMatrix::Bt709,
            range: ColorRange::Limited,
        };

        for (name, bgra, expected) in [
            ("red", [0u8, 0, 255, 255], (63u8, 102u8, 240u8)),
            ("green", [0, 255, 0, 255], (173, 42, 26)),
            ("blue", [255, 0, 0, 255], (32, 240, 118)),
            ("white", [255, 255, 255, 255], (235, 128, 128)),
            ("black", [0, 0, 0, 255], (16, 128, 128)),
        ] {
            let got = convert_solid_color(bgra, color);
            let (ey, eu, ev) = expected;
            assert!(
                got.y.abs_diff(ey) <= 1 && got.u.abs_diff(eu) <= 1 && got.v.abs_diff(ev) <= 1,
                "{name}: got Y={} U={} V={}, expected Y={ey} U={eu} V={ev}",
                got.y,
                got.u,
                got.v
            );
        }
    }

    /// Full range must put white and black at the ends of the byte, unlike
    /// limited range which clamps them to 235 and 16.
    #[test]
    fn full_range_uses_the_whole_byte() {
        let color = ColorSettings {
            matrix: ColorMatrix::Bt709,
            range: ColorRange::Full,
        };

        let white = convert_solid_color([255, 255, 255, 255], color);
        let black = convert_solid_color([0, 0, 0, 255], color);

        assert!(white.y >= 254, "white luma was {}", white.y);
        assert_eq!(black.y, 0, "black luma was {}", black.y);
    }
}
