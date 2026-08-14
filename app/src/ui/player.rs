//! Playing a clip inside the application.
//!
//! Decoding runs on its own thread. It was inline once, on the grounds that a
//! frame costs a couple of milliseconds and the picture is then always exactly
//! what the timeline says. Measurement disagreed: a 1080p frame costs about
//! five milliseconds and occasionally thirteen, against the sixteen a frame of
//! interface has for everything, so every decode was stealing most of the
//! budget and the editor felt like treacle. The thread hands frames over as
//! they come and the interface never waits for one.
//!
//! Frames are also decoded smaller than the file. A preview is drawn a few
//! hundred pixels tall, so decoding it at full size is work spent on detail
//! nobody can see. See `preview_size` for why only halvings are asked for.
//!
//! There is no sound. Playing audio in step would mean a render stream, a
//! resampler and a clock to synchronise against, real work that buys nothing
//! for finding the moment to cut, which is what this is for.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crossbeam_channel::{bounded, Receiver, Sender, TryRecvError};
use eframe::egui;
use rewind_core::preview::FrameDecoder;

/// How tall a preview frame needs to be. The picture is drawn at roughly this
/// size, and the decoder halves the source until it would fall below it.
const PREVIEW_HEIGHT: u32 = 400;

/// How many decoded frames may be waiting. Enough to ride out a slow one,
/// small enough that a seek does not have to throw much away.
const QUEUE_DEPTH: usize = 3;

/// What the interface asks the decoding thread to do.
enum Request {
    /// Decode the frame at this position and send it, whatever is playing.
    Seek(f64),
    Play,
    Pause,
    Close,
}

/// What comes back.
enum Message {
    Frame(Frame),
    /// The clip ran out.
    Ended,
    Failed(String),
}

struct Frame {
    rgba: Vec<u8>,
    width: usize,
    height: usize,
    timestamp: f64,
}

pub struct Player {
    path: Option<PathBuf>,
    /// Dropped to stop the thread, so a closed player leaves nothing running.
    decoder: Option<Decoding>,
    texture: Option<egui::TextureHandle>,
    /// Timestamp of the frame currently on screen.
    shown_at_secs: f64,
    /// Where the timeline says we are, which playback advances.
    position: f64,
    /// The position last asked for, so scrubbing does not ask twice for the
    /// same frame.
    requested: f64,
    duration: f64,
    playing: bool,
    /// When the current run of playback started, and from where, so pacing is
    /// against real time rather than accumulated per-frame error.
    started: Option<(Instant, f64)>,
    error: Option<String>,
}

/// A running decoding thread and the two channels to it.
struct Decoding {
    requests: Sender<Request>,
    frames: Receiver<Message>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Decoding {
    fn drop(&mut self) {
        let _ = self.requests.send(Request::Close);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Default for Player {
    fn default() -> Self {
        Self {
            path: None,
            decoder: None,
            texture: None,
            shown_at_secs: f64::NEG_INFINITY,
            position: 0.0,
            requested: f64::NEG_INFINITY,
            duration: 0.0,
            playing: false,
            started: None,
            error: None,
        }
    }
}

impl Player {
    /// Points the player at a clip, if it is not already on it.
    pub fn open(&mut self, path: &Path, duration: f64) {
        if self.path.as_deref() == Some(path) {
            self.duration = duration;
            return;
        }

        self.path = Some(path.to_path_buf());
        self.duration = duration;
        self.position = 0.0;
        self.requested = f64::NEG_INFINITY;
        self.shown_at_secs = f64::NEG_INFINITY;
        self.playing = false;
        self.started = None;
        self.texture = None;
        self.error = None;
        // Dropping the old one stops its thread before another starts.
        self.decoder = None;

        self.decoder = Some(spawn_decoder(path.to_path_buf()));
        // Something to look at before anything is played.
        self.request(Request::Seek(0.0));
        self.requested = 0.0;
    }

    pub fn position(&self) -> f64 {
        self.position
    }

    pub fn is_playing(&self) -> bool {
        self.playing
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn texture(&self) -> Option<&egui::TextureHandle> {
        self.texture.as_ref()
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
        // Starting from the very end would sit there doing nothing.
        if self.position >= self.duration - 0.05 {
            self.seek(0.0);
        }
        self.playing = true;
        self.started = Some((Instant::now(), self.position));
        self.request(Request::Play);
    }

    pub fn pause(&mut self) {
        self.playing = false;
        self.started = None;
        self.request(Request::Pause);
    }

    /// Jumps to a position, which stops playback drifting from the timeline.
    pub fn seek(&mut self, seconds: f64) {
        self.position = seconds.clamp(0.0, self.duration.max(0.0));
        if self.playing {
            self.started = Some((Instant::now(), self.position));
        }
        self.ask_for_current_frame();
    }

    /// Steps one frame at the given rate, for placing a cut precisely.
    pub fn step(&mut self, frames: f64, fps: f64) {
        self.pause();
        self.seek(self.position + frames / fps.max(1.0));
    }

    /// Advances playback and shows whatever the decoder has ready.
    ///
    /// Call once per frame of the interface.
    pub fn update(&mut self, ctx: &egui::Context) {
        if self.decoder.is_none() {
            return;
        }

        if self.playing {
            if let Some((started, from)) = self.started {
                self.position = from + started.elapsed().as_secs_f64();
            }
            if self.position >= self.duration {
                self.position = self.duration;
                self.pause();
            }
            // Playback needs frames as fast as the clip does.
            ctx.request_repaint();
        }

        self.take_ready_frames(ctx);
    }

    /// Collects whatever the thread has sent and shows the one that belongs on
    /// screen now, discarding any that playback has already gone past.
    fn take_ready_frames(&mut self, ctx: &egui::Context) {
        let Some(decoding) = self.decoder.as_ref() else {
            return;
        };

        let mut newest: Option<Frame> = None;
        let mut ended = false;
        let mut failure = None;

        loop {
            match decoding.frames.try_recv() {
                Ok(Message::Frame(frame)) => {
                    // While playing, a frame from the future waits its turn:
                    // showing it now would run ahead of the clock. Paused,
                    // whatever arrived is the answer, since it was asked for.
                    if self.playing && frame.timestamp > self.position + 0.001 {
                        // Nothing else in the queue can be closer, and it is
                        // needed shortly, so it is worth another look soon.
                        ctx.request_repaint_after(Duration::from_millis(4));
                        break;
                    }
                    newest = Some(frame);
                }
                Ok(Message::Ended) => {
                    ended = true;
                    break;
                }
                Ok(Message::Failed(e)) => {
                    failure = Some(e);
                    break;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => break,
            }
        }

        if let Some(e) = failure {
            self.error = Some(e);
            self.playing = false;
            self.started = None;
            return;
        }
        if ended {
            self.playing = false;
            self.started = None;
        }

        let Some(frame) = newest else {
            return;
        };

        let image = egui::ColorImage::from_rgba_unmultiplied(
            [frame.width, frame.height],
            &frame.rgba,
        );
        match &mut self.texture {
            // Reusing the texture avoids reallocating one per frame.
            Some(texture) => texture.set(image, egui::TextureOptions::LINEAR),
            None => {
                self.texture = Some(ctx.load_texture(
                    "player",
                    image,
                    egui::TextureOptions::LINEAR,
                ))
            }
        }
        self.shown_at_secs = frame.timestamp;

        // Playback follows the decoder rather than the other way round, so a
        // clip that decodes slower than real time plays slower instead of
        // skipping.
        if self.playing {
            self.position = self.position.min(frame.timestamp + 0.25);
        }
    }

    /// Asks for the frame at the current position, unless that has already
    /// been asked for. Scrubbing calls this many times a second.
    fn ask_for_current_frame(&mut self) {
        if (self.position - self.requested).abs() < 0.001 {
            return;
        }
        self.requested = self.position;
        self.request(Request::Seek(self.position));
    }

    fn request(&self, request: Request) {
        if let Some(decoding) = self.decoder.as_ref() {
            let _ = decoding.requests.send(request);
        }
    }
}

/// Starts a thread that owns the decoder and answers requests from it.
fn spawn_decoder(path: PathBuf) -> Decoding {
    let (requests, request_rx) = bounded::<Request>(32);
    let (frames, frame_rx) = bounded::<Message>(QUEUE_DEPTH);

    let handle = std::thread::Builder::new()
        .name("rewind-preview".into())
        .spawn(move || decode_loop(path, request_rx, frames))
        .ok();

    Decoding {
        requests,
        frames: frame_rx,
        handle,
    }
}

fn decode_loop(path: PathBuf, requests: Receiver<Request>, frames: Sender<Message>) {
    let mut decoder = match FrameDecoder::open_scaled(&path, PREVIEW_HEIGHT) {
        Ok(decoder) => decoder,
        Err(e) => {
            let _ = frames.send(Message::Failed(format!("{e:#}")));
            return;
        }
    };

    let mut playing = false;

    loop {
        // Everything waiting is taken at once, so a scrub that queued twenty
        // positions decodes the last one rather than all twenty.
        let mut seek_to = None;
        loop {
            match requests.try_recv() {
                Ok(Request::Seek(at)) => seek_to = Some(at),
                Ok(Request::Play) => playing = true,
                Ok(Request::Pause) => playing = false,
                Ok(Request::Close) => return,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }

        if let Some(at) = seek_to {
            // Frames already queued are from before the jump. They are left
            // for the interface to discard, which it does anyway by keeping
            // only the newest thing it was sent.
            match decoder.frame_at(at) {
                Ok(frame) => {
                    if frames.send(to_message(frame)).is_err() {
                        return;
                    }
                }
                Err(e) => {
                    if frames.send(Message::Failed(format!("{e:#}"))).is_err() {
                        return;
                    }
                }
            }
            continue;
        }

        if !playing {
            // Nothing to do until asked, and blocking here is what keeps a
            // paused editor off the processor entirely.
            match requests.recv() {
                Ok(Request::Seek(at)) => {
                    match decoder.frame_at(at) {
                        Ok(frame) => {
                            if frames.send(to_message(frame)).is_err() {
                                return;
                            }
                        }
                        Err(e) => {
                            if frames.send(Message::Failed(format!("{e:#}"))).is_err() {
                                return;
                            }
                        }
                    }
                }
                Ok(Request::Play) => playing = true,
                Ok(Request::Pause) => {}
                Ok(Request::Close) | Err(_) => return,
            }
            continue;
        }

        // Reading ahead is what makes playback smooth, but only a few frames:
        // waiting on a full queue would leave a seek sitting unanswered.
        if frames.is_full() {
            std::thread::sleep(Duration::from_millis(2));
            continue;
        }

        match decoder.next() {
            Ok(Some(frame)) => {
                if frames.send(to_message(frame)).is_err() {
                    return;
                }
            }
            Ok(None) => {
                playing = false;
                if frames.send(Message::Ended).is_err() {
                    return;
                }
            }
            Err(e) => {
                playing = false;
                if frames.send(Message::Failed(format!("{e:#}"))).is_err() {
                    return;
                }
            }
        }
    }
}

fn to_message(frame: rewind_core::preview::PreviewFrame) -> Message {
    Message::Frame(Frame {
        width: frame.width as usize,
        height: frame.height as usize,
        timestamp: frame.timestamp_secs,
        rgba: frame.rgba,
    })
}

/// A timestamp as an editor would show it.
pub fn format_time(seconds: f64) -> String {
    let seconds = seconds.max(0.0);
    let minutes = (seconds / 60.0).floor() as u64;
    let whole = seconds - minutes as f64 * 60.0;
    format!("{minutes}:{whole:06.3}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_read_like_an_editor() {
        assert_eq!(format_time(0.0), "0:00.000");
        assert_eq!(format_time(9.5), "0:09.500");
        assert_eq!(format_time(75.25), "1:15.250");
    }

    #[test]
    fn seeking_is_clamped_to_the_clip() {
        let mut player = Player {
            duration: 10.0,
            ..Default::default()
        };
        player.seek(-5.0);
        assert_eq!(player.position(), 0.0);
        player.seek(99.0);
        assert_eq!(player.position(), 10.0);
    }
}
