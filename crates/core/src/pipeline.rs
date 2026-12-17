//! The capture thread: everything that has to happen on a steady clock.
//!
//! Capture, conversion, encoding and buffering all run on one thread so there
//! is no cross-thread handoff per frame and no lock contention on the D3D
//! context. Commands arrive over a channel and are handled between frames.

use std::path::PathBuf;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use crossbeam_channel::{bounded, unbounded, Receiver, RecvTimeoutError, Sender, TryRecvError};
use azul_audio::{find_process, now_100ns, AudioSource, AudioTrack};
use azul_capture::{
    targets, CaptureOptions, CaptureTarget, Capturer, Chroma, Converter, D3dDevice,
};
use azul_nvenc::{Encoder, EncoderConfig};

use crate::clip::{self, AudioTrackData, ClipInfo, VideoInfo};
use crate::config::{AudioTrackConfig, CaptureMode, CapturePriority, Config, Game, SUPPORTED_GAMES};
use crate::recording::{AudioTrackInfo, Recording};
use crate::ring::{AudioPacket, AudioRing, PacketRing, StoredPacket};
use crate::voice::Listener;

#[derive(Debug, Clone)]
pub enum Command {
    /// Write the buffered content to disk. When the configuration asks for
    /// footage from after the press, the write is deferred until that has been
    /// captured.
    SaveClip,
    /// Start recording if idle, stop and mux if already running.
    ToggleRecording,
    /// Mute or unmute one audio track by index.
    SetTrackMuted(usize, bool),
    Stop,
}

#[derive(Debug, Clone)]
pub enum Event {
    Started {
        width: u32,
        height: u32,
        fps: f64,
        game: Option<&'static Game>,
    },
    ClipSaved(ClipInfo),
    /// A save is waiting to capture footage from after the press.
    ClipPending {
        seconds_remaining: f64,
    },
    RecordingStarted(PathBuf),
    RecordingStopped(ClipInfo),
    /// Emitted about once a second so a UI can show buffer health without
    /// polling.
    Stats(Stats),
    Failed(String),
    WaitingForGame,
    Stopped,
}

#[derive(Debug, Clone, Default)]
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
    /// Which audio tracks are muted, in configuration order.
    pub muted_tracks: Vec<bool>,
    pub track_names: Vec<String>,
}

/// Handle to a running capture thread.
pub struct Recorder {
    commands: Sender<Command>,
    pub events: Receiver<Event>,
    handle: Option<JoinHandle<()>>,
    voice: Option<Listener>,
}

impl Recorder {
    /// Starts capturing. Returns once the pipeline is running or has failed.
    pub fn start(config: Config) -> Result<Self> {
        let (commands, command_rx) = unbounded();
        let (events, event_rx) = unbounded();
        let (ready, ready_rx) = bounded(1);
        let voice = config
            .general
            .voice_clip
            .then(|| Listener::start(&config, commands.clone()));

        let handle = thread::Builder::new()
            .name("azul-capture".into())
            .spawn(move || {
                if let Err(e) = drive(config, command_rx, events.clone(), ready) {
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
            voice,
        })
    }

    pub fn save_clip(&self) {
        let _ = self.commands.send(Command::SaveClip);
    }

    pub fn toggle_recording(&self) {
        let _ = self.commands.send(Command::ToggleRecording);
    }

    pub fn set_track_muted(&self, index: usize, muted: bool) {
        let _ = self.commands.send(Command::SetTrackMuted(index, muted));
    }

    pub fn stop(&mut self) {
        self.voice = None;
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

fn drive(
    config: Config,
    commands: Receiver<Command>,
    events: Sender<Event>,
    ready: Sender<Result<()>>,
) -> Result<()> {
    let mut pipeline = None;
    if config.capture.mode == CaptureMode::Screen {
        match setup(&config) {
            Ok(p) => pipeline = Some(p),
            Err(e) => {
                let _ = ready.send(Err(anyhow::anyhow!("{e:#}")));
                return Ok(());
            }
        }
    }

    let _ = ready.send(Ok(()));
    let mut setup_failed = false;
    loop {
        if pipeline.is_none() && config.capture.mode == CaptureMode::Game {
            let _ = events.send(Event::WaitingForGame);
            while game_window(config.capture.priority).is_none() {
                match commands.recv_timeout(Duration::from_secs(2)) {
                    Ok(Command::Stop) | Err(RecvTimeoutError::Disconnected) => return Ok(()),
                    _ => {}
                }
            }
        }
        let error = match pipeline.take().map_or_else(|| setup(&config), Ok) {
            Ok(p) => {
                setup_failed = false;
                match run(&config, p, &commands, &events) {
                    Ok(true) => return Ok(()),
                    Ok(false) => continue,
                    Err(e) => Some(e),
                }
            }
            Err(e) if setup_failed => {
                log::warn!("capture restart failed: {e:#}");
                None
            }
            Err(e) => {
                setup_failed = true;
                Some(e)
            }
        };
        if let Some(e) = error {
            log::error!("capture pipeline failed, restarting: {e:#}");
            let _ = events.send(Event::Failed(format!("{e:#}")));
        }
        match commands.recv_timeout(Duration::from_secs(2)) {
            Ok(Command::Stop) | Err(RecvTimeoutError::Disconnected) => return Ok(()),
            _ => {}
        }
    }
}

fn game_window(priority: CapturePriority) -> Option<targets::WindowInfo> {
    let mut found: Vec<_> = targets::windows()
        .into_iter()
        .filter(|w| is_studio(w).is_some())
        .collect();
    found.sort_by_key(|w| is_studio(w) != Some(priority == CapturePriority::Studio));
    found.into_iter().next()
}

fn is_studio(window: &targets::WindowInfo) -> Option<bool> {
    if window.process.eq_ignore_ascii_case("javaw.exe")
        && !window.title.contains("Minecraft")
        && !matches!(window.class.as_str(), "GLFW30" | "LWJGL")
    {
        return None;
    }
    SUPPORTED_GAMES
        .iter()
        .find(|game| window.process.eq_ignore_ascii_case(game.process))
        .map(|game| game.studio)
}

fn run(
    config: &Config,
    mut pipeline: Pipeline,
    commands: &Receiver<Command>,
    events: &Sender<Event>,
) -> Result<bool> {
    let _ = events.send(Event::Started {
        width: pipeline.encoder_config.width,
        height: pipeline.encoder_config.height,
        fps: pipeline.encoder_config.fps(),
        game: pipeline.game,
    });

    let frame_interval = Duration::from_secs_f64(1.0 / pipeline.encoder_config.fps());
    let mut next_tick = Instant::now();
    let mut last_stats = Instant::now();
    let mut bytes_since_stats = 0usize;
    let mut stopped = true;
    let mut failure = None;
    let mut memory_warned = false;

    loop {
        match commands.try_recv() {
            Ok(Command::SaveClip) => {
                if let Some(remaining) = pipeline.request_save(&config) {
                    let _ = events.send(Event::ClipPending {
                        seconds_remaining: remaining,
                    });
                }
            }
            Ok(Command::ToggleRecording) => match pipeline.toggle_recording(&config) {
                Ok(event) => {
                    let _ = events.send(event);
                }
                Err(e) => {
                    log::error!("recording failed: {e:#}");
                    let _ = events.send(Event::Failed(format!("{e:#}")));
                }
            },
            Ok(Command::SetTrackMuted(index, muted)) => {
                if let Some(channel) = pipeline.audio.get_mut(index) {
                    channel.track.set_muted(muted);
                }
            }
            Ok(Command::Stop) => break,
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => break,
        }

        next_tick += frame_interval;
        match pipeline.tick() {
            Ok(bytes) => bytes_since_stats += bytes,
            Err(e) => {
                failure = Some(e);
                break;
            }
        }

        match pipeline.run_due_save(&config) {
            Ok(Some(info)) => {
                log::info!(
                    "saved {} ({:.1}s, {:.1} MB)",
                    info.path.display(),
                    info.duration_secs,
                    info.bytes as f64 / 1_048_576.0
                );
                let _ = events.send(Event::ClipSaved(info));
            }
            Ok(None) => {}
            Err(e) => {
                log::error!("could not save clip: {e:#}");
                let _ = events.send(Event::Failed(format!("{e:#}")));
            }
        }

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
                muted_tracks: pipeline.audio.iter().map(|c| c.track.is_muted()).collect(),
                track_names: pipeline.audio.iter().map(|c| c.track.name.clone()).collect(),
            }));
            bytes_since_stats = 0;
            last_stats = now;
            pipeline.retarget_audio();
            pipeline.join_missing_audio(config);
            let held = pipeline.ring.duration_secs();
            if !memory_warned
                && pipeline.ring.evicted_for_memory() > 0
                && held < config.buffer.clip_secs + config.buffer.after_secs
            {
                memory_warned = true;
                let _ = events.send(Event::Failed(format!(
                    "The {} MB memory ceiling only holds {held:.0}s of footage",
                    config.buffer.memory_limit_mb
                )));
            }
            if matches!(pipeline.target, CaptureTarget::Window(handle) if !targets::windows().iter().any(|w| w.handle == handle)) {
                stopped = false;
                break;
            }
            if let (CaptureMode::Game, CaptureTarget::Window(handle)) = (config.capture.mode, pipeline.target) {
                let wanted = config.capture.priority == CapturePriority::Studio;
                let windows = targets::windows();
                let current = windows
                    .iter()
                    .find(|w| w.handle == handle)
                    .and_then(is_studio);
                if current.is_some_and(|c| c != wanted)
                    && windows.iter().any(|w| is_studio(w) == Some(wanted))
                {
                    stopped = false;
                    break;
                }
            }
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
    if failure.is_none() {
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
    }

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

    failure.map_or(Ok(stopped), Err)
}

/// One audio source plus the ring holding its encoded output.
struct AudioChannel {
    track: AudioTrack,
    ring: AudioRing,
    config: Vec<u8>,
    source: AudioSource,
    bitrate: u32,
    pid: Option<u32>,
}

fn source_pid(source: &AudioSource) -> Option<u32> {
    match source {
        AudioSource::Process { executable, .. } => find_process(executable),
        _ => None,
    }
}

/// Starts every configured audio source.
///
/// A source that cannot start is reported and skipped. A missing microphone, or
/// a game that is not running yet, must not stop the replay buffer, which is
/// the part the user actually depends on.
fn start_audio(config: &Config, game: Option<String>) -> (Vec<AudioChannel>, Vec<AudioTrackConfig>) {
    if !config.audio.enabled {
        return (Vec::new(), Vec::new());
    }

    let tracks: Vec<AudioTrackConfig> = match game {
        Some(executable) => {
            let bitrate = config
                .audio
                .tracks
                .iter()
                .find(|t| !matches!(t.source, AudioSource::Microphone { .. }))
                .map_or(128_000, |t| t.bitrate);
            std::iter::once(AudioTrackConfig {
                name: "Game".into(),
                bitrate,
                source: AudioSource::Process {
                    executable,
                    exclude: false,
                },
            })
            .chain(config.audio.discord.then(|| AudioTrackConfig {
                name: "Discord".into(),
                bitrate,
                source: AudioSource::Process {
                    executable: "Discord.exe".into(),
                    exclude: false,
                },
            }))
            .chain(
                config
                    .audio
                    .tracks
                    .iter()
                    .filter(|t| match t.source {
                        AudioSource::Microphone { .. } => config.audio.microphone,
                        AudioSource::Process { exclude, .. } => !exclude && config.audio.game_music,
                        AudioSource::SystemLoopback => false,
                    })
                    .cloned(),
            )
            .collect()
        }
        None => config
            .audio
            .tracks
            .iter()
            .filter(|t| config.audio.microphone || !matches!(t.source, AudioSource::Microphone { .. }))
            .cloned()
            .collect(),
    };

    let mut channels = Vec::new();
    let mut missing = Vec::new();
    for wanted in tracks {
        match open_channel(config, &wanted) {
            Ok(channel) => channels.push(channel),
            Err(e) => {
                log::warn!("audio track {:?} unavailable: {e:#}", wanted.name);
                missing.push(wanted);
            }
        }
    }
    (channels, missing)
}

fn open_channel(config: &Config, wanted: &AudioTrackConfig) -> Result<AudioChannel> {
    let pid = source_pid(&wanted.source);
    let track = AudioTrack::new(wanted.name.clone(), wanted.source.clone(), wanted.bitrate)?;
    let config_bytes = track.audio_specific_config().unwrap_or_default();
    log::info!(
        "audio track {:?} at {} Hz from {:?}",
        wanted.name,
        track.sample_rate(),
        wanted.source
    );
    Ok(AudioChannel {
        track,
        ring: AudioRing::new(
            config.buffer.effective_length_secs(),
            config.memory_limit_bytes() / 8,
        ),
        config: config_bytes,
        source: wanted.source.clone(),
        bitrate: wanted.bitrate,
        pid,
    })
}

struct Pipeline {
    device: Arc<D3dDevice>,
    capturer: Capturer,
    target: CaptureTarget,
    converter: Converter,
    encoder: Encoder,
    ring: PacketRing,
    audio: Vec<AudioChannel>,
    missing_audio: Vec<AudioTrackConfig>,
    game: Option<&'static Game>,
    name: String,
    recording: Option<Recording>,
    /// Set while waiting for the keyframe that a new recording must start on.
    recording_pending_keyframe: bool,
    /// A save waiting for footage from after the hotkey was pressed: the
    /// moment it was pressed, and the moment the clip should end.
    pending_save: Option<(i64, i64)>,
    last_saved: Option<Instant>,
    encoder_config: EncoderConfig,
    last_surface: Option<usize>,
    frame_index: i64,
    origin_100ns: i64,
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
        self.frame_index = ((wall_100ns - self.origin_100ns)
            * self.encoder_config.fps_numerator as i64
            / 10_000_000)
            .max(self.frame_index + 1);
        let frame_100ns = 10_000_000 * self.encoder_config.fps_denominator as i64
            / self.encoder_config.fps_numerator as i64;
        let mut bytes = 0;
        for packet in self
            .encoder
            .encode(surface, self.frame_index, force_keyframe)?
        {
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
                wall_100ns: wall_100ns - (self.frame_index - packet.pts) * frame_100ns,
            });
        }

        self.poll_audio(now);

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
                            if let Err(e) = recording.push_audio(index, &packet.data, packet.frames)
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
    fn toggle_recording(&mut self, config: &Config) -> Result<Event> {
        if let Some(recording) = self.recording.take() {
            let info = recording.finish()?;
            log::info!(
                "recording saved: {} ({:.1}s, {:.1} MB)",
                info.path.display(),
                info.duration_secs,
                info.bytes as f64 / 1_048_576.0
            );
            return Ok(Event::RecordingStopped(info));
        }

        let path = clip::unique_path(&config.output.directory, &self.name);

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
        log::info!("recording to {}", path.display());

        Ok(Event::RecordingStarted(path))
    }

    fn retarget_audio(&mut self) {
        for (index, channel) in self.audio.iter_mut().enumerate() {
            let pid = source_pid(&channel.source);
            if pid == channel.pid {
                continue;
            }
            let mut track = match AudioTrack::new(
                channel.track.name.clone(),
                channel.source.clone(),
                channel.bitrate,
            ) {
                Ok(track) => track,
                Err(e) => {
                    log::warn!("audio track {:?} could not switch: {e:#}", channel.track.name);
                    continue;
                }
            };
            for packet in channel.track.finish().unwrap_or_default() {
                if let Some(recording) = &mut self.recording {
                    let _ = recording.push_audio(index, &packet.data, packet.frames);
                }
                channel.ring.push(AudioPacket {
                    data: packet.data,
                    wall_100ns: packet.timestamp_100ns,
                    frames: packet.frames,
                });
            }
            track.take_over(&channel.track);
            log::info!("audio track {:?} now follows pid {pid:?}", channel.track.name);
            channel.track = track;
            channel.pid = pid;
        }
    }

    fn join_missing_audio(&mut self, config: &Config) {
        if self.recording.is_some() {
            return;
        }
        let mut still_missing = Vec::new();
        for wanted in std::mem::take(&mut self.missing_audio) {
            match open_channel(config, &wanted) {
                Ok(channel) => self.audio.push(channel),
                Err(_) => still_missing.push(wanted),
            }
        }
        self.missing_audio = still_missing;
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

    /// Schedules a save. Returns how long the clip will wait for footage from
    /// after the press, when it waits at all.
    fn request_save(&mut self, config: &Config) -> Option<f64> {
        let pressed = now_100ns();
        let after = config.buffer.after_secs.max(0.0);
        let deadline = pressed + (after * 10_000_000.0) as i64;

        // A second press while one is pending is not a second clip; it extends
        // nothing and starting another would just duplicate the first.
        if self.pending_save.is_some()
            || self.last_saved.is_some_and(|t| t.elapsed() < Duration::from_secs(2))
        {
            return None;
        }

        self.pending_save = Some((pressed, deadline));
        if after > 0.0 {
            Some(after)
        } else {
            None
        }
    }

    /// Writes the pending clip if its deadline has passed.
    fn run_due_save(&mut self, config: &Config) -> Result<Option<ClipInfo>> {
        let Some((pressed, deadline)) = self.pending_save else {
            return Ok(None);
        };
        // Waiting on the buffer's own clock rather than the wall clock means a
        // stalled pipeline delays the save instead of truncating the clip.
        let newest = self.ring.newest_wall_100ns().unwrap_or(0);
        if newest < deadline {
            return Ok(None);
        }
        self.pending_save = None;
        self.last_saved = Some(Instant::now());

        self.write_clip(config, pressed, deadline).map(Some)
    }

    fn write_clip(
        &mut self,
        config: &Config,
        pressed_100ns: i64,
        end_100ns: i64,
    ) -> Result<ClipInfo> {
        let from = pressed_100ns - (config.buffer.clip_secs * 10_000_000.0) as i64;
        let packets = self.ring.snapshot_range(from, end_100ns);
        if packets.is_empty() {
            bail!("the replay buffer is empty");
        }

        let path = clip::unique_path(&config.output.directory, &self.name);

        // Audio is gathered from the instant the video range starts, so the
        // tracks line up without a separate synchronisation step.
        let clip_end = packets.last().map(|p| p.wall_100ns).unwrap_or(end_100ns);
        let clip_start = packets[0].wall_100ns;
        let audio: Vec<AudioTrackData> = self
            .audio
            .iter()
            .map(|channel| AudioTrackData {
                name: channel.track.name.clone(),
                sample_rate: channel.track.sample_rate(),
                channels: channel.track.channels(),
                audio_specific_config: channel.config.clone(),
                packets: channel
                    .ring
                    .since(clip_start)
                    .into_iter()
                    // Audio past the end of the video range would extend the
                    // track beyond the picture.
                    .filter(|p| p.wall_100ns <= clip_end)
                    .collect(),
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
    if !azul_capture::is_supported() {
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
    let converter = Converter::new(
        &device,
        encoder_config.width,
        encoder_config.height,
        config.color_settings(),
        if encoder_config.full_chroma {
            Chroma::Yuv444
        } else {
            Chroma::Yuv420
        },
        encoder_config.required_input_surfaces(),
    )?;

    let textures: Vec<_> = converter
        .surfaces()
        .iter()
        .map(|s| s.texture.clone())
        .collect();
    let encoder = Encoder::new(&device.device, encoder_config, &textures)?;

    let game = (config.capture.mode == CaptureMode::Game)
        .then(|| game_window(config.capture.priority))
        .flatten()
        .map(|w| w.process);
    let known = game.as_deref().and_then(|process| {
        SUPPORTED_GAMES
            .iter()
            .find(|g| g.process.eq_ignore_ascii_case(process))
    });
    let name = known.map(|g| g.name.to_string()).unwrap_or_else(|| {
        game.as_deref()
            .and_then(|process| std::path::Path::new(process).file_stem())
            .map_or_else(|| "Desktop".to_string(), |stem| stem.to_string_lossy().into_owned())
    });

    let (audio, missing_audio) = start_audio(config, game);
    let ring = PacketRing::new(
        encoder_config.fps_numerator,
        config.buffer.effective_length_secs(),
        config.memory_limit_bytes(),
    );

    Ok(Pipeline {
        device,
        capturer,
        target,
        converter,
        encoder,
        ring,
        audio,
        missing_audio,
        game: known,
        name,
        recording: None,
        recording_pending_keyframe: false,
        pending_save: None,
        last_saved: None,
        encoder_config,
        last_surface: None,
        frame_index: 0,
        origin_100ns: now_100ns(),
        encoded_frames: 0,
        duplicated_frames: 0,
    })
}

/// Works out what to capture: a supported game's window in Game mode,
/// otherwise a named display, then the primary display.
fn resolve_target(config: &Config) -> Result<(CaptureTarget, u32, u32)> {
    if config.capture.mode == CaptureMode::Game {
        let window = game_window(config.capture.priority).context("no supported game is running")?;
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
