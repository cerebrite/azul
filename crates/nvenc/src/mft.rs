use std::collections::VecDeque;
use std::mem::ManuallyDrop;

use anyhow::{bail, Context, Result};
use windows::core::{Interface, GUID};
use windows::Win32::Foundation::{LUID, VARIANT_BOOL};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_BIND_RENDER_TARGET,
};
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, DXGI_ADAPTER_DESC};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED};
use windows::Win32::System::Variant::{VARIANT, VT_BOOL, VT_UI4};

use crate::{Codec, EncoderConfig, Packet, RateControl, QUALITY_CAP};

const AMD_VENDOR_ID: u32 = 0x1002;
const MAX_SURFACES: u32 = 32;
const BITS_PER_PIXEL_AT_QP_21: f64 = 0.16;

pub(crate) struct Mft {
    activate: IMFActivate,
    transform: IMFTransform,
    events: IMFMediaEventGenerator,
    codec_api: ICodecAPI,
    context: ID3D11DeviceContext,
    allocator: IMFVideoSampleAllocatorEx,
    textures: Vec<ID3D11Texture2D>,
    config: EncoderConfig,
    pending_pts: VecDeque<i64>,
    need_input: u32,
    submitted: i64,
    header: Vec<u8>,
}

unsafe impl Send for Mft {}

fn adapter(device: &ID3D11Device) -> Result<DXGI_ADAPTER_DESC> {
    let dxgi: IDXGIDevice = device.cast()?;
    Ok(unsafe { dxgi.GetAdapter()?.GetDesc()? })
}

pub(crate) fn is_amd(device: &ID3D11Device) -> Result<bool> {
    Ok(adapter(device)?.VendorId == AMD_VENDOR_ID)
}

fn variant_u32(value: u32) -> VARIANT {
    let mut variant = VARIANT::default();
    unsafe {
        let inner = &mut *variant.Anonymous.Anonymous;
        inner.vt = VT_UI4;
        inner.Anonymous.ulVal = value;
    }
    variant
}

fn variant_true() -> VARIANT {
    let mut variant = VARIANT::default();
    unsafe {
        let inner = &mut *variant.Anonymous.Anonymous;
        inner.vt = VT_BOOL;
        inner.Anonymous.boolVal = VARIANT_BOOL(-1);
    }
    variant
}

fn find_encoder(luid: LUID, subtype: GUID) -> Result<IMFActivate> {
    let output = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: subtype,
    };
    unsafe {
        let mut attributes = None;
        MFCreateAttributes(&mut attributes, 1)?;
        let attributes = attributes.context("no enumeration attributes")?;
        let mut bytes = [0u8; 8];
        bytes[..4].copy_from_slice(&luid.LowPart.to_le_bytes());
        bytes[4..].copy_from_slice(&luid.HighPart.to_le_bytes());
        attributes.SetBlob(&MFT_ENUM_ADAPTER_LUID, &bytes)?;

        let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0;
        MFTEnum2(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            None,
            Some(&output),
            &attributes,
            &mut list,
            &mut count,
        )?;
        if count == 0 {
            bail!("the graphics driver has no hardware encoder for this codec");
        }
        let found: Vec<_> = (0..count as usize)
            .map(|i| std::ptr::read(list.add(i)))
            .collect();
        CoTaskMemFree(Some(list.cast()));
        found
            .into_iter()
            .flatten()
            .next()
            .context("empty encoder entry")
    }
}

fn bitrates(config: &EncoderConfig) -> (eAVEncCommonRateControlMode, u32, u32) {
    match config.rate_control {
        RateControl::ConstantQuality { qp } => {
            let pixels = config.width as f64 * config.height as f64 * config.fps();
            let average = pixels * BITS_PER_PIXEL_AT_QP_21 * 2f64.powf((21.0 - qp as f64) / 6.0);
            let average = (average as u32).clamp(2_000_000, QUALITY_CAP);
            let max = average.saturating_mul(2).min(QUALITY_CAP);
            (eAVEncCommonRateControlMode_PeakConstrainedVBR, average, max)
        }
        RateControl::Vbr {
            average_bitrate,
            max_bitrate,
        } => (
            eAVEncCommonRateControlMode_PeakConstrainedVBR,
            average_bitrate,
            max_bitrate.max(average_bitrate),
        ),
        RateControl::Cbr { bitrate } => (eAVEncCommonRateControlMode_CBR, bitrate, bitrate),
    }
}

fn video_type(config: &EncoderConfig, subtype: GUID) -> Result<IMFMediaType> {
    let pair = |high: u32, low: u32| ((high as u64) << 32) | low as u64;
    let signal = config.video_signal;
    let (primaries, matrix, transfer) = if signal.bt709 {
        (
            MFVideoPrimaries_BT709,
            MFVideoTransferMatrix_BT709,
            MFVideoTransFunc_709,
        )
    } else {
        (
            MFVideoPrimaries_SMPTE170M,
            MFVideoTransferMatrix_BT601,
            MFVideoTransFunc_709,
        )
    };
    let range = if signal.full_range {
        MFNominalRange_0_255
    } else {
        MFNominalRange_16_235
    };
    unsafe {
        let media = MFCreateMediaType()?;
        media.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        media.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
        media.SetUINT64(&MF_MT_FRAME_SIZE, pair(config.width, config.height))?;
        media.SetUINT64(
            &MF_MT_FRAME_RATE,
            pair(config.fps_numerator, config.fps_denominator),
        )?;
        media.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        media.SetUINT32(&MF_MT_VIDEO_PRIMARIES, primaries.0 as u32)?;
        media.SetUINT32(&MF_MT_YUV_MATRIX, matrix.0 as u32)?;
        media.SetUINT32(&MF_MT_TRANSFER_FUNCTION, transfer.0 as u32)?;
        media.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, range.0 as u32)?;
        Ok(media)
    }
}

fn has_parameter_sets(codec: Codec, data: &[u8]) -> bool {
    data.windows(4).any(|w| {
        w[..3] == [0, 0, 1]
            && match codec {
                Codec::H264 => w[3] & 0x1f == 7,
                Codec::Hevc => (w[3] >> 1) & 0x3f == 33,
            }
    })
}

impl Mft {
    pub(crate) fn new(
        device: &ID3D11Device,
        config: EncoderConfig,
        input_textures: &[ID3D11Texture2D],
    ) -> Result<Self> {
        if config.full_chroma {
            bail!("4:4:4 is not available on this encoder; turn off full chroma");
        }
        let subtype = match config.codec {
            Codec::H264 => MFVideoFormat_H264,
            Codec::Hevc => MFVideoFormat_HEVC,
        };
        let luid = adapter(device)?.AdapterLuid;

        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            MFStartup(MF_VERSION, MFSTARTUP_FULL)?;

            let activate = find_encoder(luid, subtype)?;
            let transform: IMFTransform = activate.ActivateObject()?;
            transform
                .GetAttributes()?
                .SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;

            let mut token = 0;
            let mut manager = None;
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager = manager.context("no DXGI device manager")?;
            manager.ResetDevice(device, token)?;
            transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)?;

            let codec_api: ICodecAPI = transform.cast()?;
            let (mode, average, max) = bitrates(&config);
            codec_api.SetValue(
                &CODECAPI_AVEncCommonRateControlMode,
                &variant_u32(mode.0 as u32),
            )?;
            codec_api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &variant_u32(average))?;
            let _ = codec_api.SetValue(&CODECAPI_AVEncCommonMaxBitRate, &variant_u32(max));
            codec_api.SetValue(&CODECAPI_AVEncMPVGOPSize, &variant_u32(config.gop_length))?;
            let _ = codec_api.SetValue(&CODECAPI_AVEncMPVDefaultBPictureCount, &variant_u32(0));
            let _ = codec_api.SetValue(&CODECAPI_AVLowLatencyMode, &variant_true());

            let output = video_type(&config, subtype)?;
            output.SetUINT32(&MF_MT_AVG_BITRATE, average)?;
            let profile = match config.codec {
                Codec::H264 => eAVEncH264VProfile_High.0,
                Codec::Hevc => eAVEncH265VProfile_Main_420_8.0,
            };
            output.SetUINT32(&MF_MT_MPEG2_PROFILE, profile as u32)?;
            transform
                .SetOutputType(0, &output, 0)
                .context("the encoder rejected the output format")?;
            let input = video_type(&config, MFVideoFormat_NV12)?;
            transform
                .SetInputType(0, &input, 0)
                .context("the encoder rejected the input format")?;

            let mut allocator = std::ptr::null_mut();
            MFCreateVideoSampleAllocatorEx(&IMFVideoSampleAllocatorEx::IID, &mut allocator)?;
            let allocator = IMFVideoSampleAllocatorEx::from_raw(allocator);
            allocator.SetDirectXManager(&manager)?;
            let mut attributes = None;
            MFCreateAttributes(&mut attributes, 1)?;
            let attributes = attributes.context("no allocator attributes")?;
            attributes.SetUINT32(&MF_SA_D3D11_BINDFLAGS, D3D11_BIND_RENDER_TARGET.0 as u32)?;
            allocator.InitializeSampleAllocatorEx(4, MAX_SURFACES, &attributes, &input)?;

            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;

            let mut this = Self {
                events: transform.cast()?,
                activate,
                transform,
                codec_api,
                context: device.GetImmediateContext()?,
                allocator,
                textures: input_textures.to_vec(),
                config,
                pending_pts: VecDeque::new(),
                need_input: 0,
                submitted: 0,
                header: Vec::new(),
            };
            this.read_header();
            Ok(this)
        }
    }

    pub(crate) fn sequence_header(&self) -> &[u8] {
        &self.header
    }

    pub(crate) fn config(&self) -> &EncoderConfig {
        &self.config
    }

    pub(crate) fn encode(
        &mut self,
        surface_index: usize,
        pts: i64,
        force_keyframe: bool,
    ) -> Result<Vec<Packet>> {
        let texture = self
            .textures
            .get(surface_index)
            .context("surface index is out of range")?
            .clone();
        let mut packets = Vec::new();
        while self.need_input == 0 {
            if let Some(kind) = self.next_event(true)? {
                self.handle(kind, &mut packets)?;
            }
        }

        if force_keyframe {
            unsafe {
                self.codec_api
                    .SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &variant_u32(1))?;
            }
        }

        let duration =
            10_000_000 * self.config.fps_denominator as i64 / self.config.fps_numerator as i64;
        unsafe {
            let sample = self.allocator.AllocateSample()?;
            let buffer = sample.GetBufferByIndex(0)?;
            let surface: IMFDXGIBuffer = buffer.cast()?;
            let mut copy: Option<ID3D11Texture2D> = None;
            surface.GetResource(&ID3D11Texture2D::IID, &mut copy as *mut _ as *mut _)?;
            self.context.CopySubresourceRegion(
                &copy.context("the encoder surface has no texture")?,
                surface.GetSubresourceIndex()?,
                0,
                0,
                0,
                &texture,
                0,
                None,
            );
            buffer.SetCurrentLength(buffer.cast::<IMF2DBuffer>()?.GetContiguousLength()?)?;
            sample.SetSampleTime(self.submitted * duration)?;
            sample.SetSampleDuration(duration)?;
            self.transform.ProcessInput(0, &sample, 0)?;
        }
        self.submitted += 1;
        self.need_input -= 1;
        self.pending_pts.push_back(pts);

        while let Some(kind) = self.next_event(false)? {
            self.handle(kind, &mut packets)?;
        }
        Ok(packets)
    }

    pub(crate) fn finish(&mut self) -> Result<Vec<Packet>> {
        unsafe {
            self.transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0)?;
            self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)?;
        }
        let mut packets = Vec::new();
        loop {
            match self.next_event(true)? {
                Some(kind) if kind == METransformDrainComplete.0 as u32 => return Ok(packets),
                Some(kind) => self.handle(kind, &mut packets)?,
                None => {}
            }
        }
    }

    fn next_event(&self, block: bool) -> Result<Option<u32>> {
        let flags = if block {
            MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0)
        } else {
            MF_EVENT_FLAG_NO_WAIT
        };
        match unsafe { self.events.GetEvent(flags) } {
            Ok(event) => unsafe {
                event.GetStatus()?.ok()?;
                Ok(Some(event.GetType()?))
            },
            Err(error) if error.code() == MF_E_NO_EVENTS_AVAILABLE => Ok(None),
            Err(error) => Err(error).context("the encoder stopped responding"),
        }
    }

    fn handle(&mut self, kind: u32, packets: &mut Vec<Packet>) -> Result<()> {
        if kind == METransformNeedInput.0 as u32 {
            self.need_input += 1;
        } else if kind == METransformHaveOutput.0 as u32 {
            packets.extend(self.output()?);
        }
        Ok(())
    }

    fn read_header(&mut self) {
        unsafe {
            let Ok(media) = self.transform.GetOutputCurrentType(0) else {
                return;
            };
            let mut data = std::ptr::null_mut();
            let mut size = 0;
            if media
                .GetAllocatedBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut data, &mut size)
                .is_ok()
            {
                self.header = std::slice::from_raw_parts(data, size as usize).to_vec();
                CoTaskMemFree(Some(data.cast()));
            }
        }
    }

    fn output(&mut self) -> Result<Option<Packet>> {
        let mut buffers = [MFT_OUTPUT_DATA_BUFFER::default()];
        let mut status = 0;
        let result = unsafe { self.transform.ProcessOutput(0, &mut buffers, &mut status) };
        let sample = unsafe {
            ManuallyDrop::drop(&mut buffers[0].pEvents);
            ManuallyDrop::take(&mut buffers[0].pSample)
        };
        match result {
            Err(error) if error.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                unsafe {
                    let media = self.transform.GetOutputAvailableType(0, 0)?;
                    self.transform.SetOutputType(0, &media, 0)?;
                }
                self.read_header();
                return Ok(None);
            }
            other => other.context("the encoder failed to produce a frame")?,
        }
        let sample = sample.context("the encoder returned no sample")?;

        let (mut data, is_keyframe) = unsafe {
            let buffer = sample.ConvertToContiguousBuffer()?;
            let mut pointer = std::ptr::null_mut();
            let mut length = 0;
            buffer.Lock(&mut pointer, None, Some(&mut length))?;
            let data = std::slice::from_raw_parts(pointer, length as usize).to_vec();
            buffer.Unlock()?;
            let is_keyframe = sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
            (data, is_keyframe)
        };

        if is_keyframe && !has_parameter_sets(self.config.codec, &data) {
            if self.header.is_empty() {
                self.read_header();
            }
            data.splice(0..0, self.header.iter().copied());
        }

        let pts = self
            .pending_pts
            .pop_front()
            .context("the encoder produced more frames than it was given")?;
        Ok(Some(Packet {
            data,
            pts,
            dts: pts,
            is_keyframe,
        }))
    }
}

impl Drop for Mft {
    fn drop(&mut self) {
        std::thread::sleep(std::time::Duration::from_millis(100));
        unsafe {
            let _ = self.activate.ShutdownObject();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use azul_capture::D3dDevice;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_RENDER_TARGET, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC};

    fn textures(device: &D3dDevice, config: &EncoderConfig) -> Vec<ID3D11Texture2D> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: config.width,
            Height: config.height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            ..Default::default()
        };
        (0..config.required_input_surfaces())
            .map(|_| {
                let mut texture = None;
                unsafe { device.device.CreateTexture2D(&desc, None, Some(&mut texture)) }
                    .expect("texture");
                texture.unwrap()
            })
            .collect()
    }

    #[test]
    fn can_be_dropped_mid_stream_while_media_foundation_stays_up() {
        let device = D3dDevice::new().expect("D3D11 device");
        let config = EncoderConfig {
            width: 1280,
            height: 720,
            ..EncoderConfig::default()
        };
        let textures = textures(&device, &config);
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL) }.expect("Media Foundation");
        for _ in 0..20 {
            let mut encoder = Mft::new(&device.device, config, &textures).expect("encoder");
            encoder.encode(0, 0, false).expect("encode");
        }
    }

    #[test]
    fn encodes_every_frame_with_keyframes_and_headers() {
        let device = D3dDevice::new().expect("D3D11 device");
        for codec in [Codec::H264, Codec::Hevc] {
            let config = EncoderConfig {
                codec,
                width: 1280,
                height: 720,
                ..EncoderConfig::default()
            };
            let textures = textures(&device, &config);

            let mut encoder = Mft::new(&device.device, config, &textures).expect("encoder");
            let mut packets = Vec::new();
            for frame in 0..150 {
                packets.extend(
                    encoder
                        .encode(frame % textures.len(), frame as i64, frame == 90)
                        .expect("encode"),
                );
            }
            packets.extend(encoder.finish().expect("finish"));

            assert_eq!(packets.len(), 150);
            assert!(packets.iter().enumerate().all(|(i, p)| p.pts == i as i64));
            let keyframes: Vec<_> = packets
                .iter()
                .filter(|p| p.is_keyframe)
                .map(|p| p.pts)
                .collect();
            println!("{codec:?} keyframes {keyframes:?}");
            assert!(keyframes.contains(&0) && keyframes.contains(&90));
            assert!(packets
                .iter()
                .filter(|p| p.is_keyframe)
                .all(|p| has_parameter_sets(codec, &p.data)));

            if let Some(folder) = std::env::var_os("MFT_DUMP") {
                let stream: Vec<u8> = packets.iter().flat_map(|p| p.data.clone()).collect();
                let name = format!("{codec:?}.{}", if codec == Codec::H264 { "h264" } else { "hevc" });
                std::fs::write(std::path::Path::new(&folder).join(name), stream).unwrap();
            }
        }
    }
}
