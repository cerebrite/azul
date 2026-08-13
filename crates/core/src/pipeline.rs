//! The capture thread: everything that has to happen on a steady clock.
//!
//! Capture, conversion, encoding and buffering all run on one thread so there
//! is no cross-thread handoff per frame and no lock contention on the D3D
//! context. Commands arrive over a channel and are handled between frames.

use std::path::PathBuf;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{bail, Context, Result};
use crossbeam_channel::{bounded, unbounded, Receiver, Sender, TryRecvError};
use rewind_audio::{now_100ns, AudioTrack};
use rewind_capture::{targets, CaptureOptions, CaptureTarget, Capturer, D3dDevice, Nv12Converter};
use rewind_nvenc::{Encoder, EncoderConfig};

use crate::clip::{self, AudioTrackData, ClipInfo, VideoInfo};
use crate::config::Config;
use crate::recording::{AudioTrackInfo, Recording};
use crate::ring::{AudioPacket, AudioRing, PacketRing, StoredPacket};

#[derive(Debug, Clone)]
pub enum Command {
    /// Write the buffered content to disk.
    SaveClip,
    /// Start recording if idle, stop and mux if already running.
    ToggleRecording,
    Stop,
}

#[derive(Debug, Clone)]
pub enum Event {
    Started {
        width: u32,
        height: u32,
        fps: f64,
    },
    ClipSaved(ClipInfo),
    RecordingStarted(PathBuf),
    RecordingStopped(ClipInfo),
    /// Emitted about once a second so a UI can show buffer health without
    /// polling.
    Stats(Stats),
    Failed(String),
    Stopped,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Stats {
    pub buffered_secs: f64,
    pub buffered_bytes: usize,
    pub encoded_frames: u64,
    /// Frames the pipeline had to repeat because nothing on screen changed.
    /// High values are normal on a static desktop, not a problem.
    pub duplicated_frames: u64,
    /// Frames the compositor produced that were superseded before pickup.
    pub dropped_frames: u64,
    pub bitrate_mbps: f64,
    pub audio_tracks: usize,
    pub audio_buffered_bytes: usize,
    /// Seconds elapsed in the manual recording, if one is running.
    pub recording_secs: Option<f64>,
}

/// Handle to a running capture thread.
pub struct Recorder {
    commands: Sender<Command>,
    pub events: Receiver<Event>,
    handle: Option<JoinHandle<()>>,
}

impl Recorder {
    /// Starts capturing. Returns once the pipeline is running or has failed.
    pub fn start(config: Config) -> Result<Self> {
        let (commands, command_rx) = unbounded();
        let (events, event_rx) = unbounded();
        let (ready, ready_rx) = bounded(1);

        let handle = thread::Builder::new()
            .name("rewind-capture".into())
            .spawn(move || {
                if let Err(e) = run(config, command_rx, events.clone(), ready) {
                    log::error!("capture pipeline stopped: {e:#}");
                    let _ = events.send(Event::Failed(format!("{e:#}")));
                }
                let _ = events.send(Event::Stopped);
            })?;

        match ready_rx.recv() {
            Ok(Ok(())) => {}
            Ok(Err(e)) => return Err(e),
            Err(_) => bail!("capture thread stopped before it started"),
        }

        Ok(Self {
            commands,
            events: event_rx,
            handle: Some(handle),
        })
    }

    pub fn save_clip(&self) {
        let _ = self.commands.send(Command::SaveClip);
    }

    pub fn toggle_recording(&self) {
        let _ = self.commands.send(Command::ToggleRecording);
    }

    pub fn stop(&mut self) {
        let _ = self.commands.send(Command::Stop);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.stop();
    }
}

fn run(
    config: Config,
    commands: Receiver<Command>,
    events: Sender<Event>,
    ready: Sender<Result<()>>,
) -> Result<()> {
    let outcome = setup(&config);
    let mut pipeline = match outcome {
        Ok(p) => {
            let _ = ready.send(Ok(()));
            p
        }
        Err(e) => {
            let _ = ready.send(Err(anyhow::anyhow!("{e:#}")));
            return Ok(());
        }
    };

    let _ = events.send(Event::Started {
        width: pipeline.encoder_config.width,
        height: pipeline.encoder_config.height,
        fps: pipeline.encoder_config.fps(),
    });

    let frame_interval = Duration::from_secs_f64(1.0 / pipeline.encoder_config.fps());
    let mut next_tick = Instant::now();
    let mut last_stats = Instant::now();
    let mut bytes_since_stats = 0usize;

    loop {
        match commands.try_recv() {
            Ok(Command::SaveClip) => match pipeline.save_clip(&config) {
                Ok(info) => {
                    log::info!(
                        "saved {} ({:.1}s, {:.1} MB)",
                        info.path.display(),
                        info.duration_secs,
                        info.bytes as f64 / 1_048_576.0
                    );
                    let _ = events.send(Event::ClipSaved(info));
                }
                Err(e) => {
                    log::error!("could not save clip: {e:#}");
                    let _ = events.send(Event::Failed(format!("{e:#}")));
                }
            },
            Ok(Command::ToggleRecording) => match pipeline.toggle_recording(&config) {
                Ok(Some(started)) => {
                    log::info!("recording to {}", started.display());
                    let _ = events.send(Event::RecordingStarted(started));
                }
                Ok(None) => {}
                Err(e) => {
                    log::error!("recording failed: {e:#}");
                    let _ = events.send(Event::Failed(format!("{e:#}")));
                }
            },
            Ok(Command::Stop) => break,
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => break,
        }

        next_tick += frame_interval;
        bytes_since_stats += pipeline.tick()?;

        let now = Instant::now();
        if now.duration_since(last_stats) >= Duration::from_secs(1) {
            let elapsed = now.duration_since(last_stats).as_secs_f64();
            let _ = events.send(Event::Stats(Stats {
                buffered_secs: pipeline.ring.duration_secs(),
                buffered_bytes: pipeline.ring.bytes(),
                encoded_frames: pipeline.encoded_frames,
                duplicated_frames: pipeline.duplicated_frames,
                dropped_frames: pipeline.capturer.dropped_frames(),
                bitrate_mbps: bytes_since_stats as f64 * 8.0 / elapsed / 1_000_000.0,
                audio_tracks: pipeline.audio.len(),
                audio_buffered_bytes: pipeline.audio.iter().map(|c| c.ring.bytes()).sum(),
                recording_secs: pipeline
                    .recording
                    .as_ref()
                    .map(|r| r.duration_secs(now_100ns())),
            }));
            bytes_since_stats = 0;
            last_stats = now;
        }

        // If encoding overran the frame interval, skip the sleep and let the
        // next tick catch up rather than accumulating drift.
        let now = Instant::now();
        if next_tick > now {
            thread::sleep(next_tick - now);
        } else {
            next_tick = now;
        }
    }

    // Flushing releases anything the encoder is still holding; those packets
    // belong in the buffer in case a clip is saved on the way out.
    for packet in pipeline.encoder.finish()? {
        pipeline.ring.push(StoredPacket {
            data: packet.data,
            pts: packet.pts,
            dts: packet.dts,
            is_keyframe: packet.is_keyframe,
            wall_100ns: now_100ns(),
        });
    }
    pipeline.flush_audio();

    // A recording still running at shutdown is finished rather than abandoned.
    if let Some(recording) = pipeline.recording.take() {
        match recording.finish() {
            Ok(info) => {
                log::info!("recording saved to {}", info.path.display());
                let _ = events.send(Event::RecordingStopped(info));
            }
            Err(e) => log::error!("could not finish the recording: {e:#}"),
        }
    }

    Ok(())
}

/// One audio source plus the ring holding its encoded output.
struct AudioChannel {
    track: AudioTrack,
    ring: AudioRing,
    config: Vec<u8>,
}

/// Starts every configured audio source.
///
/// A source that cannot start is reported and skipped. A missing microphone, or
/// a game that is not running yet, must not stop the replay buffer, which is
/// the part the user actually depends on.
fn start_audio(config: &Config) -> Vec<AudioChannel> {
    if !config.audio.enabled {
        return Vec::new();
    }

    let mut channels = Vec::new();
    for wanted in &config.audio.tracks {
        match AudioTrack::new(wanted.name.clone(), wanted.source.clone(), wanted.bitrate) {
            Ok(track) => {
                let config_bytes = track.audio_specific_config().unwrap_or_default();
                log::info!(
                    "audio track {:?} at {} Hz from {:?}",
                    wanted.name,
                    track.sample_rate(),
                    wanted.source
                );
                channels.push(AudioChannel {
                    track,
                    ring: AudioRing::new(
                        config.buffer.length_secs,
                        config.memory_limit_bytes() / 8,
                    ),
                    config: config_bytes,
                });
            }
            Err(e) => log::warn!("audio track {:?} unavailable: {e:#}", wanted.name),
        }
    }
    channels
}

struct Pipeline {
    device: Arc<D3dDevice>,
    capturer: Capturer,
    converter: Nv12Converter,
    encoder: Encoder,
    ring: PacketRing,
    audio: Vec<AudioChannel>,
    recording: Option<Recording>,
    /// Set while waiting for the keyframe that a new recording must start on.
    recording_pending_keyframe: bool,
    encoder_config: EncoderConfig,
    last_surface: Option<usize>,
    frame_index: i64,
    encoded_frames: u64,
    duplicated_frames: u64,
}

impl Pipeline {
    /// Captures, converts and encodes one frame. Returns the bytes produced.
    fn tick(&mut self) -> Result<usize> {
        // A resized window or a resolution change invalidates the frame pool.
        // The encoder is fixed at its initial size, so the converter crops or
        // pads rather than the pipeline restarting mid-buffer.
        self.capturer.reconcile_size()?;

        let mut captured_at = None;
        let surface = match self.capturer.take_frame()? {
            Some(frame) => {
                captured_at = Some(frame.timestamp_100ns);
                Some(self.converter.convert(&self.device, &frame.texture)?)
            }
            None => {
                self.duplicated_frames += 1;
                self.last_surface
            }
        };

        let Some(surface) = surface else {
            // Nothing captured yet. Not an error: the first frame can take a
            // moment to arrive on a static screen.
            return Ok(0);
        };
        self.last_surface = Some(surface);

        // A repeated frame is stamped now rather than reusing the original
        // capture time, so the timeline keeps advancing while the screen is
        // static.
        let now = now_100ns();
        let wall_100ns = captured_at.unwrap_or(now);

        // A recording that has just been asked to start needs an immediate
        // keyframe, otherwise it would begin with up to a full GOP of frames
        // that reference pictures the file does not contain.
        let force_keyframe = self.recording_pending_keyframe;

        let mut bytes = 0;
        for packet in self.encoder.encode(surface, self.frame_index, force_keyframe)? {
            bytes += packet.data.len();

            if let Some(recording) = &mut self.recording {
                if let Err(e) =
                    recording.push_video(&packet.data, packet.pts, packet.dts, packet.is_keyframe)
                {
                    log::error!("could not write to the recording: {e:#}");
                }
                if packet.is_keyframe {
                    self.recording_pending_keyframe = false;
                }
            }

            self.ring.push(StoredPacket {
                data: packet.data,
                pts: packet.pts,
                dts: packet.dts,
                is_keyframe: packet.is_keyframe,
                wall_100ns,
            });
        }

        self.poll_audio(now);

        self.frame_index += 1;
        self.encoded_frames += 1;
        Ok(bytes)
    }

    /// Moves each audio source's output into its ring.
    fn poll_audio(&mut self, now_100ns: i64) {
        for (index, channel) in self.audio.iter_mut().enumerate() {
            match channel.track.poll(now_100ns) {
                Ok(packets) => {
                    for packet in packets {
                        if let Some(recording) = &mut self.recording {
                            if let Err(e) =
                                recording.push_audio(index, &packet.data, packet.frames)
                            {
                                log::error!("could not write audio to the recording: {e:#}");
                            }
                        }
                        channel.ring.push(AudioPacket {
                            data: packet.data,
                            wall_100ns: packet.timestamp_100ns,
                            frames: packet.frames,
                        });
                    }
                }
                Err(e) => log::warn!("audio track {:?} failed: {e:#}", channel.track.name),
            }
        }
    }

    /// Starts a recording, or stops and muxes the one already running.
    ///
    /// Returns the output path when a recording starts. Stopping emits its
    /// result through an event instead, because muxing happens here and the
    /// caller wants the finished file's details.
    fn toggle_recording(&mut self, config: &Config) -> Result<Option<PathBuf>> {
        if let Some(recording) = self.recording.take() {
            let info = recording.finish()?;
            log::info!(
                "recording saved: {} ({:.1}s, {:.1} MB)",
                info.path.display(),
                info.duration_secs,
                info.bytes as f64 / 1_048_576.0
            );
            return Ok(None);
        }

        let name = clip::timestamped_name(&config.output.recording_prefix, SystemTime::now());
        let path = config.output.directory.join(name);

        let audio: Vec<AudioTrackInfo> = self
            .audio
            .iter()
            .map(|channel| AudioTrackInfo {
                name: channel.track.name.clone(),
                sample_rate: channel.track.sample_rate(),
                channels: channel.track.channels(),
                audio_specific_config: channel.config.clone(),
            })
            .collect();

        self.recording = Some(Recording::start(
            &path,
            VideoInfo {
                codec: self.encoder_config.codec,
                width: self.encoder_config.width as u16,
                height: self.encoder_config.height as u16,
                timescale: self.encoder_config.fps_numerator,
            },
            audio,
            now_100ns(),
        )?);
        self.recording_pending_keyframe = true;

        Ok(Some(path))
    }

    fn flush_audio(&mut self) {
        for channel in &mut self.audio {
            if let Ok(packets) = channel.track.finish() {
                for packet in packets {
                    channel.ring.push(AudioPacket {
                        data: packet.data,
                        wall_100ns: packet.timestamp_100ns,
                        frames: packet.frames,
                    });
                }
            }
        }
    }

    fn save_clip(&mut self, config: &Config) -> Result<ClipInfo> {
        let packets = self.ring.snapshot(config.buffer.clip_secs);
        if packets.is_empty() {
            bail!("the replay buffer is empty");
        }

        let name = clip::timestamped_name(&config.output.clip_prefix, SystemTime::now());
        let path: PathBuf = config.output.directory.join(name);

        // Audio is gathered from the instant the video range starts, so the
        // tracks line up without a separate synchronisation step.
        let clip_start = packets[0].wall_100ns;
        let audio: Vec<AudioTrackData> = self
            .audio
            .iter()
            .map(|channel| AudioTrackData {
                name: channel.track.name.clone(),
                sample_rate: channel.track.sample_rate(),
                channels: channel.track.channels(),
                audio_specific_config: channel.config.clone(),
                packets: channel.ring.since(clip_start),
            })
            .collect();

        clip::write_clip(
            &path,
            &packets,
            VideoInfo {
                codec: self.encoder_config.codec,
                width: self.encoder_config.width as u16,
                height: self.encoder_config.height as u16,
                // Timestamps are frame indices, so one tick is one frame.
                timescale: self.encoder_config.fps_numerator,
            },
            &audio,
        )
    }
}

fn setup(config: &Config) -> Result<Pipeline> {
    if !rewind_capture::is_supported() {
        bail!("Windows Graphics Capture is not available on this system");
    }

    let (target, source_width, source_height) = resolve_target(config)?;

    let device = Arc::new(D3dDevice::new()?);
    let capturer = Capturer::new(
        device.clone(),
        target,
        CaptureOptions {
            capture_cursor: config.capture.capture_cursor,
            show_border: config.capture.show_border,
            buffer_count: 2,
        },
    )?;

    let encoder_config = config.encoder_config(source_width, source_height);
    let converter = Nv12Converter::new(
        &device,
        encoder_config.width,
        encoder_config.height,
        config.color_settings(),
        encoder_config.required_input_surfaces(),
    )?;

    let textures: Vec<_> = converter
        .surfaces()
        .iter()
        .map(|s| s.texture.clone())
        .collect();
    let encoder = Encoder::new(&device.device, encoder_config, &textures)?;

    let ring = PacketRing::new(
        encoder_config.fps_numerator,
        config.buffer.length_secs,
        config.memory_limit_bytes(),
    );

    Ok(Pipeline {
        device,
        capturer,
        converter,
        encoder,
        ring,
        audio: start_audio(config),
        recording: None,
        recording_pending_keyframe: false,
        encoder_config,
        last_surface: None,
        frame_index: 0,
        encoded_frames: 0,
        duplicated_frames: 0,
    })
}

/// Works out what to capture, preferring an explicitly named window, then a
/// named display, then the primary display.
fn resolve_target(config: &Config) -> Result<(CaptureTarget, u32, u32)> {
    if !config.capture.window_title.is_empty() {
        let needle = config.capture.window_title.to_lowercase();
        let window = targets::windows()
            .into_iter()
            .find(|w| w.title.to_lowercase().contains(&needle))
            .with_context(|| {
                format!("no visible window matching '{}'", config.capture.window_title)
            })?;
        log::info!("capturing window '{}'", window.title);
        // The window's size is only known once the capture item exists, so the
        // primary display's size is used as an upper bound for setup.
        let monitors = targets::monitors();
        let bounds = monitors
            .first()
            .map(|m| (m.width, m.height))
            .unwrap_or((1920, 1080));
        return Ok((window.target(), bounds.0, bounds.1));
    }

    let monitors = targets::monitors();
    if monitors.is_empty() {
        bail!("no displays found");
    }

    let monitor = if config.capture.monitor.is_empty() {
        monitors
            .iter()
            .find(|m| m.is_primary)
            .unwrap_or(&monitors[0])
    } else {
        monitors
            .iter()
            .find(|m| m.device_name.eq_ignore_ascii_case(&config.capture.monitor))
            .with_context(|| {
                format!(
                    "no display named '{}'; available: {}",
                    config.capture.monitor,
                    monitors
                        .iter()
                        .map(|m| m.device_name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            })?
    };

    log::info!(
        "capturing display {} ({}x{})",
        monitor.device_name,
        monitor.width,
        monitor.height
    );
    Ok((monitor.target(), monitor.width, monitor.height))
}
