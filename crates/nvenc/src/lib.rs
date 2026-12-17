//! NVENC encoding driven directly from D3D11 textures.
//!
//! The DirectX device type is used rather than the CUDA one, so captured
//! textures go straight into the encoder with no CUDA runtime, no interop
//! registration, and no copy through system memory.

mod config;
mod mft;

pub use config::{Codec, EncoderConfig, Multipass, Preset, RateControl, Tuning, VideoSignal};

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::ffi::c_void;
use std::ptr;

use anyhow::{bail, Context, Result};
use azul_nvenc_sys as sys;
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};

pub const QUALITY_CAP: u32 = 50_000_000;

/// One encoded frame.
#[derive(Debug, Clone)]
pub struct Packet {
    pub data: Vec<u8>,
    /// Presentation timestamp, in the caller's timebase.
    pub pts: i64,
    /// Decode timestamp. Equal to `pts` unless B-frames reorder output.
    pub dts: i64,
    /// Whether the packet begins with an IDR, i.e. whether the stream can be
    /// cut here.
    pub is_keyframe: bool,
}

pub struct Encoder(Backend);

enum Backend {
    Nvenc(Box<Nvenc>),
    Mft(Box<mft::Mft>),
}

impl Encoder {
    pub fn new(
        device: &ID3D11Device,
        config: EncoderConfig,
        input_textures: &[ID3D11Texture2D],
    ) -> Result<Self> {
        Ok(Self(if mft::is_amd(device)? {
            Backend::Mft(Box::new(mft::Mft::new(device, config, input_textures)?))
        } else {
            Backend::Nvenc(Box::new(Nvenc::new(device, config, input_textures)?))
        }))
    }

    /// The SPS/PPS (or VPS/SPS/PPS) bytes, as Annex B. A muxer needs these to
    /// describe the track.
    pub fn sequence_header(&self) -> &[u8] {
        match &self.0 {
            Backend::Nvenc(e) => e.sequence_header(),
            Backend::Mft(e) => e.sequence_header(),
        }
    }

    pub fn config(&self) -> &EncoderConfig {
        match &self.0 {
            Backend::Nvenc(e) => e.config(),
            Backend::Mft(e) => e.config(),
        }
    }

    /// Submits the surface at `surface_index` for encoding.
    ///
    /// Returns whatever packets the encoder was able to emit, which may be none
    /// (when frames are queued for reordering) or several.
    pub fn encode(
        &mut self,
        surface_index: usize,
        pts: i64,
        force_keyframe: bool,
    ) -> Result<Vec<Packet>> {
        match &mut self.0 {
            Backend::Nvenc(e) => e.encode(surface_index, pts, force_keyframe),
            Backend::Mft(e) => e.encode(surface_index, pts, force_keyframe),
        }
    }

    /// Flushes the encoder and returns any remaining packets. The encoder
    /// cannot be used for further frames afterwards.
    pub fn finish(&mut self) -> Result<Vec<Packet>> {
        match &mut self.0 {
            Backend::Nvenc(e) => e.finish(),
            Backend::Mft(e) => e.finish(),
        }
    }
}

/// A registered input surface, paired with the bitstream buffer used for the
/// frame submitted through it.
struct InputSurface {
    registered: sys::NV_ENC_REGISTERED_PTR,
    /// Set while the surface is mapped into the encoder.
    mapped: Option<sys::NV_ENC_INPUT_PTR>,
}

/// A frame that has been submitted but whose bitstream has not been read yet.
struct InFlight {
    surface_index: usize,
    output: sys::NV_ENC_OUTPUT_PTR,
}

struct Nvenc {
    nvenc: sys::NvEnc,
    encoder: sys::EncoderHandle,
    config: EncoderConfig,
    surfaces: Vec<InputSurface>,
    /// Free bitstream buffers, one taken per submitted frame.
    free_outputs: Vec<sys::NV_ENC_OUTPUT_PTR>,
    /// Frames the encoder has accepted but not yet emitted, in submission order.
    in_flight: Vec<InFlight>,
    /// Presentation timestamps of frames still inside the encoder. Output comes
    /// back in decode order, so the smallest outstanding PTS is the DTS of the
    /// next packet — correct both with and without B-frames.
    pending_pts: BinaryHeap<Reverse<i64>>,
    header: Vec<u8>,
}

// SAFETY: the encoder handle is only touched through `&mut self`, and the
// underlying NVENC session is not thread-affine.
unsafe impl Send for Nvenc {}

impl Nvenc {
    /// Opens an encoder session on `device` and registers `input_textures` as
    /// the surfaces frames will be submitted through.
    ///
    /// The textures must be NV12 and must be the surfaces the caller will write
    /// into; registration is done once here so per-frame work is just a map,
    /// submit and unmap.
    pub fn new(
        device: &ID3D11Device,
        config: EncoderConfig,
        input_textures: &[ID3D11Texture2D],
    ) -> Result<Self> {
        if input_textures.is_empty() {
            bail!("at least one input surface is required");
        }
        if !config.width.is_multiple_of(2) || !config.height.is_multiple_of(2) {
            bail!(
                "NV12 requires even dimensions, got {}x{}",
                config.width,
                config.height
            );
        }

        let nvenc = sys::NvEnc::load().context("NVENC is unavailable")?;
        log::info!("NVENC API {}", nvenc.version);

        let encoder = open_session(&nvenc, device)?;

        let mut this = Self {
            nvenc,
            encoder,
            config,
            surfaces: Vec::new(),
            free_outputs: Vec::new(),
            in_flight: Vec::new(),
            pending_pts: BinaryHeap::new(),
            header: Vec::new(),
        };

        this.initialize()?;
        this.register_inputs(input_textures)?;
        this.create_output_buffers(input_textures.len())?;
        this.header = this.fetch_sequence_header()?;

        Ok(this)
    }

    /// The SPS/PPS (or VPS/SPS/PPS) bytes, as Annex B. A muxer needs these to
    /// describe the track.
    pub fn sequence_header(&self) -> &[u8] {
        &self.header
    }

    pub fn config(&self) -> &EncoderConfig {
        &self.config
    }

    /// Submits the surface at `surface_index` for encoding.
    ///
    /// Returns whatever packets the encoder was able to emit, which may be none
    /// (when frames are queued for reordering) or several.
    pub fn encode(
        &mut self,
        surface_index: usize,
        pts: i64,
        force_keyframe: bool,
    ) -> Result<Vec<Packet>> {
        if surface_index >= self.surfaces.len() {
            bail!("surface index {surface_index} is out of range");
        }
        let Some(output) = self.free_outputs.pop() else {
            bail!("no free bitstream buffer; the encoder is backed up");
        };

        let input = self.map_input(surface_index)?;

        let mut flags = 0u32;
        if force_keyframe {
            flags |= sys::_NV_ENC_PIC_FLAGS::NV_ENC_PIC_FLAG_FORCEIDR.0;
        }

        let mut pic = sys::NV_ENC_PIC_PARAMS {
            version: self.nvenc.version.pic_params(),
            inputWidth: self.config.width,
            inputHeight: self.config.height,
            inputPitch: self.config.width,
            inputBuffer: input,
            outputBitstream: output,
            bufferFmt: self.buffer_format(),
            pictureStruct: sys::_NV_ENC_PIC_STRUCT::NV_ENC_PIC_STRUCT_FRAME,
            inputTimeStamp: pts as u64,
            encodePicFlags: flags,
            ..Default::default()
        };

        let encode_picture = self.nvenc.api.nvEncEncodePicture.unwrap();
        // SAFETY: the session is live and every pointer in `pic` refers to a
        // resource registered with this session.
        let status = unsafe { encode_picture(self.encoder, &mut pic) };

        self.pending_pts.push(Reverse(pts));
        self.in_flight.push(InFlight {
            surface_index,
            output,
        });

        match status {
            sys::_NVENCSTATUS::NV_ENC_SUCCESS => self.drain_in_flight(),
            // The encoder is holding frames to reorder them; nothing is ready
            // yet and the surfaces stay mapped until output arrives.
            sys::_NVENCSTATUS::NV_ENC_ERR_NEED_MORE_INPUT => Ok(Vec::new()),
            other => {
                bail!("nvEncEncodePicture failed: {}", self.status_message(other));
            }
        }
    }

    /// Flushes the encoder and returns any remaining packets. The encoder
    /// cannot be used for further frames afterwards.
    pub fn finish(&mut self) -> Result<Vec<Packet>> {
        let mut pic = sys::NV_ENC_PIC_PARAMS {
            version: self.nvenc.version.pic_params(),
            encodePicFlags: sys::_NV_ENC_PIC_FLAGS::NV_ENC_PIC_FLAG_EOS.0,
            ..Default::default()
        };

        let encode_picture = self.nvenc.api.nvEncEncodePicture.unwrap();
        // SAFETY: an EOS submission carries no input buffer by design.
        let status = unsafe { encode_picture(self.encoder, &mut pic) };
        if status != sys::_NVENCSTATUS::NV_ENC_SUCCESS {
            bail!("encoder flush failed: {}", self.status_message(status));
        }

        self.drain_in_flight()
    }

    /// Reads out every frame the encoder has finished, in decode order.
    fn drain_in_flight(&mut self) -> Result<Vec<Packet>> {
        let mut packets = Vec::with_capacity(self.in_flight.len());

        for frame in std::mem::take(&mut self.in_flight) {
            let packet = self.lock_bitstream(frame.output)?;
            self.unmap_input(frame.surface_index)?;
            self.free_outputs.push(frame.output);
            packets.push(packet);
        }

        Ok(packets)
    }

    fn lock_bitstream(&mut self, output: sys::NV_ENC_OUTPUT_PTR) -> Result<Packet> {
        let mut lock = sys::NV_ENC_LOCK_BITSTREAM {
            version: self.nvenc.version.lock_bitstream(),
            outputBitstream: output,
            ..Default::default()
        };
        // Block until the frame is ready rather than spinning.
        lock.set_doNotWait(0);

        let lock_fn = self.nvenc.api.nvEncLockBitstream.unwrap();
        // SAFETY: `output` is a bitstream buffer created by this session.
        let status = unsafe { lock_fn(self.encoder, &mut lock) };
        if status != sys::_NVENCSTATUS::NV_ENC_SUCCESS {
            bail!("nvEncLockBitstream failed: {}", self.status_message(status));
        }

        // SAFETY: NVENC guarantees the pointer is valid for the reported length
        // until the matching unlock.
        let data = unsafe {
            std::slice::from_raw_parts(
                lock.bitstreamBufferPtr as *const u8,
                lock.bitstreamSizeInBytes as usize,
            )
        }
        .to_vec();

        let pts = lock.outputTimeStamp as i64;
        let is_keyframe = matches!(
            lock.pictureType,
            sys::_NV_ENC_PIC_TYPE::NV_ENC_PIC_TYPE_IDR | sys::_NV_ENC_PIC_TYPE::NV_ENC_PIC_TYPE_I
        );

        let unlock = self.nvenc.api.nvEncUnlockBitstream.unwrap();
        // SAFETY: matches the successful lock above.
        let status = unsafe { unlock(self.encoder, output) };
        if status != sys::_NVENCSTATUS::NV_ENC_SUCCESS {
            bail!(
                "nvEncUnlockBitstream failed: {}",
                self.status_message(status)
            );
        }

        // Output arrives in decode order, so the smallest presentation stamp
        // still outstanding belongs to this packet.
        let dts = self.pending_pts.pop().map(|Reverse(v)| v).unwrap_or(pts);

        Ok(Packet {
            data,
            pts,
            dts,
            is_keyframe,
        })
    }

    fn map_input(&mut self, index: usize) -> Result<sys::NV_ENC_INPUT_PTR> {
        if let Some(mapped) = self.surfaces[index].mapped {
            // Already mapped means the previous frame through this surface has
            // not come back out yet, which only happens if the caller reused a
            // surface too early.
            return Ok(mapped);
        }

        let mut map = sys::NV_ENC_MAP_INPUT_RESOURCE {
            version: self.nvenc.version.map_input_resource(),
            registeredResource: self.surfaces[index].registered,
            ..Default::default()
        };

        let map_fn = self.nvenc.api.nvEncMapInputResource.unwrap();
        // SAFETY: the resource was registered with this session.
        let status = unsafe { map_fn(self.encoder, &mut map) };
        if status != sys::_NVENCSTATUS::NV_ENC_SUCCESS {
            bail!(
                "nvEncMapInputResource failed: {}",
                self.status_message(status)
            );
        }

        self.surfaces[index].mapped = Some(map.mappedResource);
        Ok(map.mappedResource)
    }

    fn unmap_input(&mut self, index: usize) -> Result<()> {
        let Some(mapped) = self.surfaces[index].mapped.take() else {
            return Ok(());
        };
        let unmap = self.nvenc.api.nvEncUnmapInputResource.unwrap();
        // SAFETY: `mapped` came from a successful map on this session.
        let status = unsafe { unmap(self.encoder, mapped) };
        if status != sys::_NVENCSTATUS::NV_ENC_SUCCESS {
            bail!(
                "nvEncUnmapInputResource failed: {}",
                self.status_message(status)
            );
        }
        Ok(())
    }

    /// The surface layout the encoder is fed.
    fn buffer_format(&self) -> sys::_NV_ENC_BUFFER_FORMAT {
        if self.config.full_chroma {
            sys::_NV_ENC_BUFFER_FORMAT::NV_ENC_BUFFER_FORMAT_AYUV
        } else {
            sys::_NV_ENC_BUFFER_FORMAT::NV_ENC_BUFFER_FORMAT_NV12
        }
    }

    /// Full chroma needs a profile that can express it. Leaving this at the
    /// preset's default silently produces a subsampled stream no matter what
    /// the input surface holds.
    fn profile_guid(&self) -> sys::GUID {
        match (self.config.codec, self.config.full_chroma) {
            (Codec::H264, true) => sys::NV_ENC_H264_PROFILE_HIGH_444_GUID,
            (Codec::H264, false) => sys::NV_ENC_H264_PROFILE_HIGH_GUID,
            (Codec::Hevc, true) => sys::NV_ENC_HEVC_PROFILE_FREXT_GUID,
            (Codec::Hevc, false) => sys::NV_ENC_HEVC_PROFILE_MAIN_GUID,
        }
    }

    fn initialize(&mut self) -> Result<()> {
        let mut encode_config = self.preset_config()?;
        self.apply_settings(&mut encode_config);

        let mut params = sys::NV_ENC_INITIALIZE_PARAMS {
            version: self.nvenc.version.initialize_params(),
            encodeGUID: self.config.codec.guid(),
            presetGUID: self.config.preset.guid(),
            encodeWidth: self.config.width,
            encodeHeight: self.config.height,
            darWidth: self.config.width,
            darHeight: self.config.height,
            frameRateNum: self.config.fps_numerator,
            frameRateDen: self.config.fps_denominator,
            // Synchronous mode: nvEncEncodePicture returns once the frame is
            // accepted, which keeps the pipeline a straight line. Async mode
            // would add event handles for no benefit at these frame rates.
            enableEncodeAsync: 0,
            // Let NVENC decide picture types, which is what makes GOP length
            // and B-frame settings take effect.
            enablePTD: 1,
            encodeConfig: &mut encode_config,
            maxEncodeWidth: self.config.width,
            maxEncodeHeight: self.config.height,
            tuningInfo: self.config.tuning.to_sys(),
            ..Default::default()
        };

        let initialize = self.nvenc.api.nvEncInitializeEncoder.unwrap();
        // SAFETY: `encode_config` outlives the call, which is all NVENC
        // requires; it copies the configuration internally.
        let status = unsafe { initialize(self.encoder, &mut params) };
        if status != sys::_NVENCSTATUS::NV_ENC_SUCCESS {
            bail!(
                "nvEncInitializeEncoder failed: {}",
                self.status_message(status)
            );
        }
        Ok(())
    }

    /// Starts from NVIDIA's tuned defaults for the chosen preset and tuning,
    /// so that anything not explicitly overridden is a sensible value rather
    /// than a zero.
    fn preset_config(&self) -> Result<sys::NV_ENC_CONFIG> {
        let mut preset = sys::NV_ENC_PRESET_CONFIG {
            version: self.nvenc.version.preset_config(),
            presetCfg: sys::NV_ENC_CONFIG {
                version: self.nvenc.version.config(),
                ..Default::default()
            },
            ..Default::default()
        };

        let get_preset = self.nvenc.api.nvEncGetEncodePresetConfigEx.unwrap();
        // SAFETY: both struct versions are set as the API requires.
        let status = unsafe {
            get_preset(
                self.encoder,
                self.config.codec.guid(),
                self.config.preset.guid(),
                self.config.tuning.to_sys(),
                &mut preset,
            )
        };
        if status != sys::_NVENCSTATUS::NV_ENC_SUCCESS {
            bail!(
                "nvEncGetEncodePresetConfigEx failed: {}",
                self.status_message(status)
            );
        }

        let mut config = preset.presetCfg;
        config.version = self.nvenc.version.config();
        Ok(config)
    }

    fn apply_settings(&self, config: &mut sys::NV_ENC_CONFIG) {
        let c = &self.config;

        // The profile has to be stated explicitly: the preset's default cannot
        // express full chroma, so leaving it alone silently produces a
        // subsampled stream whatever the input surface holds.
        config.profileGUID = self.profile_guid();

        config.gopLength = c.gop_length;
        // frameIntervalP is the distance between P-frames: 1 means no B-frames,
        // and N+1 means N consecutive B-frames.
        config.frameIntervalP = c.b_frames as i32 + 1;

        let rc = &mut config.rcParams;
        match c.rate_control {
            RateControl::ConstantQuality { qp } => {
                rc.rateControlMode = sys::_NV_ENC_PARAMS_RC_MODE::NV_ENC_PARAMS_RC_VBR;
                rc.targetQuality = qp.min(51) as u8;
                rc.averageBitRate = 0;
                rc.maxBitRate = QUALITY_CAP;
            }
            RateControl::Vbr {
                average_bitrate,
                max_bitrate,
            } => {
                rc.rateControlMode = sys::_NV_ENC_PARAMS_RC_MODE::NV_ENC_PARAMS_RC_VBR;
                rc.averageBitRate = average_bitrate;
                rc.maxBitRate = max_bitrate.max(average_bitrate);
            }
            RateControl::Cbr { bitrate } => {
                rc.rateControlMode = sys::_NV_ENC_PARAMS_RC_MODE::NV_ENC_PARAMS_RC_CBR;
                rc.averageBitRate = bitrate;
                rc.maxBitRate = bitrate;
            }
        }

        rc.multiPass = c.multipass.to_sys();
        rc.set_enableAQ(c.adaptive_quantization as u32);
        if c.aq_strength > 0 {
            rc.set_aqStrength(c.aq_strength.min(15));
        }
        if c.lookahead > 0 {
            rc.set_enableLookahead(1);
            rc.lookaheadDepth = c.lookahead.min(32) as u16;
        } else {
            rc.set_enableLookahead(0);
        }

        self.apply_codec_settings(config);
    }

    fn apply_codec_settings(&self, config: &mut sys::NV_ENC_CONFIG) {
        let c = &self.config;
        let full_range = c.video_signal.full_range as u32;
        // Annex E code points: 1 is BT.709, 5/6 are BT.601 (PAL/NTSC).
        let (primaries, matrix, transfer) = if c.video_signal.bt709 {
            (1u32, 1u32, 1u32)
        } else {
            (6, 6, 6)
        };

        match c.codec {
            Codec::H264 => {
                // SAFETY: the union member matches the codec selected for this
                // session, so nothing else in the union is live.
                let h264 = unsafe { &mut config.encodeCodecConfig.h264Config };
                h264.idrPeriod = c.gop_length;
                // 3 selects 4:4:4; 1 is the subsampled default. The profile has
                // to agree, because only High 4:4:4 Predictive can carry it.
                h264.chromaFormatIDC = if c.full_chroma { 3 } else { 1 };
                // Every keyframe carries its own parameter sets, which is what
                // lets the replay buffer be cut at any IDR and still decode.
                h264.set_repeatSPSPPS(1);

                let vui = &mut h264.h264VUIParameters;
                vui.videoSignalTypePresentFlag = 1;
                vui.videoFullRangeFlag = full_range;
                vui.colourDescriptionPresentFlag = 1;
                vui.colourPrimaries = sys::NV_ENC_VUI_COLOR_PRIMARIES(primaries);
                vui.colourMatrix = sys::NV_ENC_VUI_MATRIX_COEFFS(matrix);
                vui.transferCharacteristics = sys::NV_ENC_VUI_TRANSFER_CHARACTERISTIC(transfer);
            }
            Codec::Hevc => {
                // SAFETY: as above, the codec selects which union member is live.
                let hevc = unsafe { &mut config.encodeCodecConfig.hevcConfig };
                hevc.idrPeriod = c.gop_length;
                hevc.set_chromaFormatIDC(if c.full_chroma { 3 } else { 1 });
                hevc.set_repeatSPSPPS(1);

                let vui = &mut hevc.hevcVUIParameters;
                vui.videoSignalTypePresentFlag = 1;
                vui.videoFullRangeFlag = full_range;
                vui.colourDescriptionPresentFlag = 1;
                vui.colourPrimaries = sys::NV_ENC_VUI_COLOR_PRIMARIES(primaries);
                vui.colourMatrix = sys::NV_ENC_VUI_MATRIX_COEFFS(matrix);
                vui.transferCharacteristics = sys::NV_ENC_VUI_TRANSFER_CHARACTERISTIC(transfer);
            }
        }
    }

    fn register_inputs(&mut self, textures: &[ID3D11Texture2D]) -> Result<()> {
        let register = self.nvenc.api.nvEncRegisterResource.unwrap();

        for texture in textures {
            let mut resource = sys::NV_ENC_REGISTER_RESOURCE {
                version: self.nvenc.version.register_resource(),
                resourceType: sys::_NV_ENC_INPUT_RESOURCE_TYPE::NV_ENC_INPUT_RESOURCE_TYPE_DIRECTX,
                width: self.config.width,
                height: self.config.height,
                pitch: 0,
                subResourceIndex: 0,
                resourceToRegister: texture.as_raw(),
                bufferFormat: self.buffer_format(),
                bufferUsage: sys::_NV_ENC_BUFFER_USAGE::NV_ENC_INPUT_IMAGE,
                ..Default::default()
            };

            // SAFETY: the texture outlives the encoder because the caller keeps
            // the converter that owns it alive for the session's lifetime.
            let status = unsafe { register(self.encoder, &mut resource) };
            if status != sys::_NVENCSTATUS::NV_ENC_SUCCESS {
                bail!(
                    "nvEncRegisterResource failed: {}",
                    self.status_message(status)
                );
            }

            self.surfaces.push(InputSurface {
                registered: resource.registeredResource,
                mapped: None,
            });
        }
        Ok(())
    }

    fn create_output_buffers(&mut self, count: usize) -> Result<()> {
        let create = self.nvenc.api.nvEncCreateBitstreamBuffer.unwrap();

        for _ in 0..count {
            let mut buffer = sys::NV_ENC_CREATE_BITSTREAM_BUFFER {
                version: self.nvenc.version.create_bitstream_buffer(),
                ..Default::default()
            };
            // SAFETY: the session is initialised, which this call requires.
            let status = unsafe { create(self.encoder, &mut buffer) };
            if status != sys::_NVENCSTATUS::NV_ENC_SUCCESS {
                bail!(
                    "nvEncCreateBitstreamBuffer failed: {}",
                    self.status_message(status)
                );
            }
            self.free_outputs.push(buffer.bitstreamBuffer);
        }
        Ok(())
    }

    fn fetch_sequence_header(&mut self) -> Result<Vec<u8>> {
        let mut buffer = vec![0u8; 1024];
        let mut written: u32 = 0;

        let mut payload = sys::NV_ENC_SEQUENCE_PARAM_PAYLOAD {
            version: self.nvenc.version.sequence_param_payload(),
            inBufferSize: buffer.len() as u32,
            spsppsBuffer: buffer.as_mut_ptr() as *mut c_void,
            outSPSPPSPayloadSize: &mut written,
            ..Default::default()
        };

        let get_params = self.nvenc.api.nvEncGetSequenceParams.unwrap();
        // SAFETY: the buffer is large enough for any parameter set NVENC emits,
        // and its size is declared in `inBufferSize`.
        let status = unsafe { get_params(self.encoder, &mut payload) };
        if status != sys::_NVENCSTATUS::NV_ENC_SUCCESS {
            bail!(
                "nvEncGetSequenceParams failed: {}",
                self.status_message(status)
            );
        }

        buffer.truncate(written as usize);
        Ok(buffer)
    }

    /// Asks the driver for the human-readable reason behind the last failure,
    /// which is far more useful than the numeric status alone.
    fn status_message(&self, status: sys::_NVENCSTATUS) -> String {
        let Some(get_error) = self.nvenc.api.nvEncGetLastErrorString else {
            return format!("status {}", status.0);
        };
        if self.encoder.is_null() {
            return format!("status {}", status.0);
        }

        // SAFETY: the session is live and the driver returns a static
        // NUL-terminated string.
        let ptr = unsafe { get_error(self.encoder) };
        if ptr.is_null() {
            return format!("status {}", status.0);
        }
        // SAFETY: as above.
        let text = unsafe { std::ffi::CStr::from_ptr(ptr) }.to_string_lossy();
        format!("status {} ({})", status.0, text.trim())
    }
}

impl Drop for Nvenc {
    fn drop(&mut self) {
        // Order matters: unmap before unregistering, and destroy buffers before
        // the session that owns them.
        for index in 0..self.surfaces.len() {
            let _ = self.unmap_input(index);
        }

        if let Some(unregister) = self.nvenc.api.nvEncUnregisterResource {
            for surface in &self.surfaces {
                // SAFETY: each resource was registered with this session and is
                // no longer mapped.
                unsafe { unregister(self.encoder, surface.registered) };
            }
        }

        if let Some(destroy_buffer) = self.nvenc.api.nvEncDestroyBitstreamBuffer {
            for output in self.free_outputs.drain(..) {
                // SAFETY: created by this session and not currently locked.
                unsafe { destroy_buffer(self.encoder, output) };
            }
            for frame in self.in_flight.drain(..) {
                // SAFETY: as above.
                unsafe { destroy_buffer(self.encoder, frame.output) };
            }
        }

        if let Some(destroy) = self.nvenc.api.nvEncDestroyEncoder {
            // SAFETY: every resource owned by the session has been released.
            unsafe { destroy(self.encoder) };
        }
        self.encoder = ptr::null_mut();
    }
}

fn open_session(nvenc: &sys::NvEnc, device: &ID3D11Device) -> Result<sys::EncoderHandle> {
    let mut params = sys::NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS {
        version: nvenc.version.open_session_params(),
        deviceType: sys::_NV_ENC_DEVICE_TYPE::NV_ENC_DEVICE_TYPE_DIRECTX,
        device: device.as_raw(),
        apiVersion: nvenc.version.encoded(),
        ..Default::default()
    };

    let mut encoder: sys::EncoderHandle = ptr::null_mut();
    let open = nvenc.api.nvEncOpenEncodeSessionEx.unwrap();
    // SAFETY: the device outlives the session, which the caller guarantees by
    // holding the D3D device for as long as the encoder.
    let status = unsafe { open(&mut params, &mut encoder) };
    if status != sys::_NVENCSTATUS::NV_ENC_SUCCESS {
        bail!("nvEncOpenEncodeSessionEx failed with status {}", status.0);
    }
    Ok(encoder)
}

#[cfg(test)]
mod tests {
    use super::*;
    use azul_capture::{Chroma, ColorSettings, Converter, D3dDevice};
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_SHADER_RESOURCE, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC,
        D3D11_USAGE_IMMUTABLE,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};

    const WIDTH: u32 = 640;
    const HEIGHT: u32 = 480;

    /// Deterministic noise. Noise is close to incompressible, so the quantiser
    /// is the only thing deciding how large the output gets — which is exactly
    /// what this needs to measure.
    fn noise_frame(seed: u32) -> Vec<u8> {
        let mut state = seed.wrapping_mul(2_654_435_761).wrapping_add(1);
        let mut pixels = Vec::with_capacity((WIDTH * HEIGHT * 4) as usize);
        for _ in 0..(WIDTH * HEIGHT) {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            pixels.push((state & 0xFF) as u8);
            pixels.push(((state >> 8) & 0xFF) as u8);
            pixels.push(((state >> 16) & 0xFF) as u8);
            pixels.push(255);
        }
        pixels
    }

    /// Encodes the same frames with the given config and returns the total
    /// bytes produced.
    fn encode_noise(config: EncoderConfig) -> usize {
        let device = D3dDevice::new().expect("D3D11 device");
        let mut converter = Converter::new(
            &device,
            WIDTH,
            HEIGHT,
            ColorSettings::default(),
            if config.full_chroma {
                Chroma::Yuv444
            } else {
                Chroma::Yuv420
            },
            config.required_input_surfaces(),
        )
        .expect("converter");

        let textures: Vec<_> = converter
            .surfaces()
            .iter()
            .map(|s| s.texture.clone())
            .collect();
        let mut encoder = Encoder::new(&device.device, config, &textures).expect("encoder");

        let mut total = 0usize;
        for frame in 0..20u32 {
            let pixels = noise_frame(frame);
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
            unsafe {
                device
                    .device
                    .CreateTexture2D(&desc, Some(&init), Some(&mut source))
            }
            .expect("source texture");
            let source = source.unwrap();

            let index = converter.convert(&device, &source).expect("convert");
            for packet in encoder.encode(index, frame as i64, false).expect("encode") {
                total += packet.data.len();
            }
        }
        for packet in encoder.finish().expect("finish") {
            total += packet.data.len();
        }

        total
    }

    fn config_with(qp: u32, preset: Preset, tuning: Tuning) -> EncoderConfig {
        EncoderConfig {
            width: WIDTH,
            height: HEIGHT,
            fps_numerator: 30,
            fps_denominator: 1,
            rate_control: RateControl::ConstantQuality { qp },
            preset,
            tuning,
            gop_length: 30,
            ..Default::default()
        }
    }

    /// The quantiser has to actually reach the encoder. A low quantiser keeps
    /// far more detail, so on incompressible input it must produce a much
    /// larger stream; if the two come out the same size, the setting is being
    /// ignored somewhere between the config and NVENC.
    #[test]
    fn a_lower_quantiser_produces_a_larger_stream() {
        let coarse = encode_noise(config_with(32, Preset::P5, Tuning::LowLatency));
        let fine = encode_noise(config_with(12, Preset::P5, Tuning::LowLatency));

        assert!(
            fine > coarse * 2,
            "quantiser had little effect: qp 32 gave {coarse} bytes, qp 12 gave {fine}"
        );
    }

    /// Reads `profile_idc` out of the SPS in an Annex B sequence header.
    ///
    /// The profile is the byte straight after the NAL header, which is itself
    /// the byte after the start code.
    fn sps_profile(header: &[u8]) -> u8 {
        let at = header
            .windows(5)
            .position(|w| w[0] == 0 && w[1] == 0 && w[2] == 0 && w[3] == 1 && (w[4] & 0x1f) == 7)
            .expect("no SPS in the sequence header");
        header[at + 5]
    }

    /// Full chroma has to reach the bitstream, not just the input surface.
    ///
    /// Getting this wrong is silent: the encoder happily accepts a 4:4:4
    /// surface, subsamples it, and writes a file that looks identical to the
    /// 4:2:0 one. The only proof is the stream itself, so this checks the
    /// profile written into the SPS. Profile 244 is High 4:4:4 Predictive; 100
    /// is plain High, which cannot carry it.
    #[test]
    fn full_chroma_reaches_the_bitstream() {
        let mut config = config_with(20, Preset::P5, Tuning::HighQuality);
        config.full_chroma = true;

        let device = D3dDevice::new().expect("D3D11 device");
        let converter = Converter::new(
            &device,
            WIDTH,
            HEIGHT,
            ColorSettings::default(),
            Chroma::Yuv444,
            config.required_input_surfaces(),
        )
        .expect("4:4:4 converter");

        let textures: Vec<_> = converter
            .surfaces()
            .iter()
            .map(|s| s.texture.clone())
            .collect();
        let encoder = Encoder::new(&device.device, config, &textures).expect("4:4:4 encoder");

        let profile_idc = sps_profile(encoder.sequence_header());

        assert_eq!(
            profile_idc, 244,
            "stream says profile {profile_idc}, so it is not 4:4:4"
        );
    }

    /// And the subsampled path must stay on a profile everything can play.
    #[test]
    fn subsampled_output_stays_on_the_high_profile() {
        let config = config_with(20, Preset::P5, Tuning::HighQuality);

        let device = D3dDevice::new().expect("D3D11 device");
        let converter = Converter::new(
            &device,
            WIDTH,
            HEIGHT,
            ColorSettings::default(),
            Chroma::Yuv420,
            config.required_input_surfaces(),
        )
        .expect("converter");
        let textures: Vec<_> = converter
            .surfaces()
            .iter()
            .map(|s| s.texture.clone())
            .collect();
        let encoder = Encoder::new(&device.device, config, &textures).expect("encoder");

        assert_eq!(
            sps_profile(encoder.sequence_header()),
            100,
            "expected the High profile"
        );
    }

    /// Under a constant quantiser the tuning does not change the output at all,
    /// which is worth pinning down because it is easy to assume otherwise.
    ///
    /// Tuning steers rate control — how bits get spread across a stream to hit
    /// a bitrate. A constant quantiser has no bitrate to hit, so with the same
    /// preset and quantiser the encode is identical. Quality here comes from
    /// the quantiser and the preset; the tuning is only carried so that the
    /// bitrate modes behave sensibly.
    #[test]
    fn tuning_does_not_affect_a_constant_quantiser() {
        let low_latency = encode_noise(config_with(12, Preset::P7, Tuning::LowLatency));
        let high_quality = encode_noise(config_with(12, Preset::P7, Tuning::HighQuality));

        assert_eq!(low_latency, high_quality);
    }
}
