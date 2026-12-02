use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crossbeam_channel::{bounded, unbounded, Receiver, Sender, TryRecvError};
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use unravel_audio::Playback;
use unravel_core::waveform::RATE;
use unravel_core::preview::{FrameDecoder, PreviewFrame};

const PREVIEW_HEIGHT: u32 = 400;
const QUEUE_DEPTH: usize = 3;

enum Request {
    Seek(f64, u64),
    Scrub(f64, u64),
    Play,
    Pause,
    Close,
}

enum Message {
    Frame(Frame),
    Ended(u64),
    Failed,
}

struct Frame {
    pixels: SharedPixelBuffer<Rgba8Pixel>,
    timestamp: f64,
    generation: u64,
}

pub struct Player {
    decoder: Option<Decoding>,
    held: Option<Frame>,
    position: f64,
    requested: f64,
    generation: u64,
    duration: f64,
    playing: bool,
    started: Option<(Instant, f64)>,
    pcm: Arc<Vec<Vec<i16>>>,
    audible: Arc<Mutex<Vec<bool>>>,
    sound: Option<Playback>,
}

struct Decoding {
    requests: Sender<Request>,
    frames: Receiver<Message>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Decoding {
    fn drop(&mut self) {
        let _ = self.requests.send(Request::Close);
        if let Some(handle) = self.handle.take() {
            while !handle.is_finished() {
                while self.frames.try_recv().is_ok() {}
                std::thread::sleep(Duration::from_millis(1));
            }
            let _ = handle.join();
        }
    }
}

impl Player {
    pub fn new() -> Self {
        Self {
            decoder: None,
            held: None,
            position: 0.0,
            requested: f64::NEG_INFINITY,
            generation: 0,
            duration: 0.0,
            playing: false,
            started: None,
            pcm: Arc::new(Vec::new()),
            audible: Arc::new(Mutex::new(Vec::new())),
            sound: None,
        }
    }

    pub fn set_audio(&mut self, pcm: Vec<Vec<i16>>) {
        self.pcm = Arc::new(pcm);
        self.restart_sound();
    }

    pub fn set_audible(&self, keep: Vec<bool>) {
        *self.audible.lock().unwrap() = keep;
    }

    fn restart_sound(&mut self) {
        self.sound = None;
        if self.playing {
            self.sound = Some(Playback::start(self.pcm.clone(), self.audible.clone(), RATE, self.position));
        }
    }

    pub fn open(&mut self, path: &Path, duration: f64) {
        self.decoder = None;
        self.held = None;
        self.position = 0.0;
        self.duration = duration;
        self.playing = false;
        self.started = None;
        self.decoder = Some(spawn_decoder(path.to_path_buf()));
        self.generation += 1;
        self.request(Request::Seek(0.0, self.generation));
        self.requested = 0.0;
    }

    pub fn position(&self) -> f64 {
        self.position
    }

    pub fn is_playing(&self) -> bool {
        self.playing
    }

    pub fn toggle_play(&mut self) {
        if self.playing {
            self.pause();
        } else {
            self.play();
        }
    }

    pub fn play(&mut self) {
        if self.decoder.is_none() {
            return;
        }
        if self.position >= self.duration - 0.05 {
            self.seek(0.0);
        }
        self.playing = true;
        self.started = Some((Instant::now(), self.position));
        self.restart_sound();
        self.request(Request::Play);
    }

    pub fn pause(&mut self) {
        self.playing = false;
        self.started = None;
        self.sound = None;
        self.request(Request::Pause);
    }

    pub fn seek(&mut self, seconds: f64) {
        self.position = seconds.clamp(0.0, self.duration.max(0.0));
        if self.playing {
            self.started = Some((Instant::now(), self.position));
            self.restart_sound();
        }
        if (self.position - self.requested).abs() >= 0.001 {
            self.requested = self.position;
            self.generation += 1;
            self.held = None;
            self.request(Request::Seek(self.position, self.generation));
        }
    }

    pub fn scrub(&mut self, seconds: f64) {
        self.position = seconds.clamp(0.0, self.duration.max(0.0));
        self.requested = f64::NEG_INFINITY;
        if self.playing {
            self.started = Some((Instant::now(), self.position));
            self.restart_sound();
        }
        self.generation += 1;
        self.held = None;
        self.request(Request::Scrub(self.position, self.generation));
    }

    pub fn step(&mut self, frames: f64, fps: f64) {
        self.pause();
        self.seek(self.position + frames / fps.max(1.0));
    }

    pub fn update(&mut self) -> Option<Image> {
        if self.playing {
            if let Some((started, from)) = self.started {
                self.position = from + started.elapsed().as_secs_f64();
            }
            if self.position >= self.duration {
                self.position = self.duration;
                self.pause();
            }
        }

        let decoding = self.decoder.as_ref()?;
        let mut newest: Option<Frame> = None;
        let mut stopped = false;
        loop {
            let message = match self.held.take() {
                Some(frame) => Message::Frame(frame),
                None => match decoding.frames.try_recv() {
                    Ok(message) => message,
                    Err(_) => break,
                },
            };
            match message {
                Message::Frame(frame) if frame.generation != self.generation => {}
                Message::Ended(generation) if generation != self.generation => {}
                Message::Frame(frame) => {
                    if self.playing && frame.timestamp > self.position + 0.001 {
                        self.held = Some(frame);
                        break;
                    }
                    newest = Some(frame);
                }
                Message::Ended(_) | Message::Failed => {
                    stopped = true;
                    break;
                }
            }
        }
        if stopped {
            self.playing = false;
            self.started = None;
            self.sound = None;
        }

        let frame = newest?;
        if self.playing {
            self.position = self.position.min(frame.timestamp + 0.25);
        }
        Some(Image::from_rgba8(frame.pixels))
    }

    fn request(&self, request: Request) {
        if let Some(decoding) = self.decoder.as_ref() {
            let _ = decoding.requests.send(request);
        }
    }
}

fn spawn_decoder(path: PathBuf) -> Decoding {
    let (requests, request_rx) = unbounded::<Request>();
    let (frames, frame_rx) = bounded::<Message>(QUEUE_DEPTH);

    let handle = std::thread::Builder::new()
        .name("unravel-preview".into())
        .spawn(move || decode_loop(path, request_rx, frames))
        .ok();

    Decoding {
        requests,
        frames: frame_rx,
        handle,
    }
}

fn deliver(frames: &Sender<Message>, message: Message) -> bool {
    let sent = frames.send(message).is_ok();
    super::editor::wake();
    sent
}

fn answer(decoder: &mut FrameDecoder, at: f64, exact: bool, generation: u64) -> Message {
    let frame = if exact {
        decoder.frame_at(at)
    } else {
        decoder.keyframe_at(at)
    };
    match frame {
        Ok(frame) => to_message(frame, generation),
        Err(_) => Message::Failed,
    }
}

fn decode_loop(path: PathBuf, requests: Receiver<Request>, frames: Sender<Message>) {
    let Ok(mut decoder) = FrameDecoder::open_scaled(&path, PREVIEW_HEIGHT) else {
        deliver(&frames, Message::Failed);
        return;
    };

    let mut playing = false;
    let mut generation = 0;

    loop {
        let mut seek_to = None;
        loop {
            match requests.try_recv() {
                Ok(Request::Seek(at, g)) => seek_to = Some((at, true, g)),
                Ok(Request::Scrub(at, g)) => seek_to = Some((at, false, g)),
                Ok(Request::Play) => playing = true,
                Ok(Request::Pause) => playing = false,
                Ok(Request::Close) => return,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }

        if let Some((at, exact, g)) = seek_to {
            generation = g;
            if !deliver(&frames, answer(&mut decoder, at, exact, generation)) {
                return;
            }
            continue;
        }

        if !playing {
            match requests.recv() {
                Ok(Request::Seek(at, g)) => {
                    generation = g;
                    if !deliver(&frames, answer(&mut decoder, at, true, generation)) {
                        return;
                    }
                }
                Ok(Request::Scrub(at, g)) => {
                    generation = g;
                    if !deliver(&frames, answer(&mut decoder, at, false, generation)) {
                        return;
                    }
                }
                Ok(Request::Play) => playing = true,
                Ok(Request::Pause) => {}
                Ok(Request::Close) | Err(_) => return,
            }
            continue;
        }

        if frames.is_full() {
            std::thread::sleep(Duration::from_millis(2));
            continue;
        }

        match decoder.next() {
            Ok(Some(frame)) => {
                if frames.send(to_message(frame, generation)).is_err() {
                    return;
                }
            }
            Ok(None) => {
                playing = false;
                if !deliver(&frames, Message::Ended(generation)) {
                    return;
                }
            }
            Err(_) => {
                playing = false;
                if !deliver(&frames, Message::Failed) {
                    return;
                }
            }
        }
    }
}

fn to_message(frame: PreviewFrame, generation: u64) -> Message {
    let mut pixels = SharedPixelBuffer::<Rgba8Pixel>::new(frame.width, frame.height);
    pixels.make_mut_bytes().copy_from_slice(&frame.rgba);
    Message::Frame(Frame {
        pixels,
        timestamp: frame.timestamp_secs,
        generation,
    })
}

pub fn format_time(seconds: f64) -> String {
    let total = seconds.max(0.0) as u64;
    format!("{}:{:02}", total / 60, total % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_read_as_minutes_and_seconds() {
        assert_eq!(format_time(0.0), "0:00");
        assert_eq!(format_time(75.9), "1:15");
    }

    #[test]
    fn seeking_is_clamped_to_the_clip() {
        let mut player = Player::new();
        player.duration = 10.0;
        player.seek(-5.0);
        assert_eq!(player.position(), 0.0);
        player.seek(99.0);
        assert_eq!(player.position(), 10.0);
    }
}
