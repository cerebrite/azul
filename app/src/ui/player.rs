//! Playing a clip inside the application.
//!
//! Frames are decoded on the interface thread and paced against a wall clock.
//! Seeking a keyframe and decoding one frame takes a couple of milliseconds, so
//! there is no benefit to a decode thread here, and keeping it inline means the
//! picture is always exactly the frame the timeline says it is.
//!
//! There is no sound. Playing audio in step would mean a render stream, a
//! resampler and a clock to synchronise against, real work that buys nothing
//! for finding the moment to cut, which is what this is for.

use std::path::{Path, PathBuf};
use std::time::Instant;

use eframe::egui;
use rewind_core::preview::FrameDecoder;

pub struct Player {
    path: Option<PathBuf>,
    decoder: Option<FrameDecoder>,
    texture: Option<egui::TextureHandle>,
    /// Timestamp of the frame currently on screen.
    shown_at_secs: f64,
    /// Where the timeline says we are, which playback advances.
    position: f64,
    duration: f64,
    playing: bool,
    /// When the current run of playback started, and from where, so pacing is
    /// against real time rather than accumulated per-frame error.
    started: Option<(Instant, f64)>,
    error: Option<String>,
}

impl Default for Player {
    fn default() -> Self {
        Self {
            path: None,
            decoder: None,
            texture: None,
            shown_at_secs: f64::NEG_INFINITY,
            position: 0.0,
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
        self.shown_at_secs = f64::NEG_INFINITY;
        self.playing = false;
        self.started = None;
        self.texture = None;

        match FrameDecoder::open(path) {
            Ok(decoder) => {
                self.decoder = Some(decoder);
                self.error = None;
            }
            Err(e) => {
                self.decoder = None;
                self.error = Some(format!("{e:#}"));
            }
        }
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
    }

    pub fn pause(&mut self) {
        self.playing = false;
        self.started = None;
    }

    /// Jumps to a position, which stops playback drifting from the timeline.
    pub fn seek(&mut self, seconds: f64) {
        self.position = seconds.clamp(0.0, self.duration.max(0.0));
        // Force the next update to decode, since the frame on screen is now
        // the wrong one.
        self.shown_at_secs = f64::NEG_INFINITY;
        if self.playing {
            self.started = Some((Instant::now(), self.position));
        }
    }

    /// Steps one frame at the given rate, for placing a cut precisely.
    pub fn step(&mut self, frames: f64, fps: f64) {
        self.pause();
        self.seek(self.position + frames / fps.max(1.0));
    }

    /// Advances playback and decodes whatever frame should now be showing.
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

        self.decode_current(ctx);
    }

    fn decode_current(&mut self, ctx: &egui::Context) {
        // Frames last about one frame interval; anything closer than that is
        // already the right picture.
        if (self.position - self.shown_at_secs).abs() < 0.008 {
            return;
        }

        let Some(decoder) = self.decoder.as_mut() else {
            return;
        };

        // Playing forward is a plain decode; anything else is a seek. Decoding
        // sequentially is what keeps playback smooth, since a seek would jump
        // back to a keyframe every frame.
        let ahead = self.position > self.shown_at_secs;
        let close = self.position - self.shown_at_secs < 0.5;
        let frame = if self.playing && ahead && close {
            match decoder.next() {
                Ok(Some(frame)) => Some(frame),
                Ok(None) => {
                    self.playing = false;
                    None
                }
                Err(e) => {
                    self.error = Some(format!("{e:#}"));
                    None
                }
            }
        } else {
            match decoder.frame_at(self.position) {
                Ok(frame) => Some(frame),
                Err(e) => {
                    self.error = Some(format!("{e:#}"));
                    None
                }
            }
        };

        let Some(frame) = frame else {
            return;
        };

        let image = egui::ColorImage::from_rgba_unmultiplied(
            [frame.width as usize, frame.height as usize],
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
        self.shown_at_secs = frame.timestamp_secs;

        // Playback follows the decoder rather than the other way round, so a
        // clip that decodes slower than real time plays slower instead of
        // skipping.
        if self.playing {
            self.position = self.position.min(frame.timestamp_secs + 0.25);
        }
    }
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
