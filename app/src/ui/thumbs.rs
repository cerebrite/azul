//! Thumbnails for the clip strip.
//!
//! Each one costs a decode, so they are made once and kept. Only a couple are
//! decoded per frame: doing the whole folder at once would stall the interface
//! the first time it opens, and the strip fills in visibly instead.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use eframe::egui;
use rewind_core::preview::FrameDecoder;

/// How many to decode in a single frame.
const PER_FRAME: usize = 2;

/// Where in the clip to grab the still from. A little way in, because the very
/// first frame of a clip is often a transition or a loading screen.
const SAMPLE_AT_SECS: f64 = 1.0;

#[derive(Default)]
pub struct Thumbnails {
    loaded: HashMap<PathBuf, Option<egui::TextureHandle>>,
    /// Reset each frame so the decode budget is per-frame rather than total.
    budget: usize,
}

impl Thumbnails {
    /// Call once per frame, before any [`get`](Self::get).
    pub fn begin_frame(&mut self) {
        self.budget = PER_FRAME;
    }

    /// The thumbnail for `path`, decoding it if there is budget left.
    ///
    /// Returns `None` while it is still pending, or if the clip could not be
    /// decoded at all — a file still being written, most often.
    pub fn get(&mut self, ctx: &egui::Context, path: &Path) -> Option<egui::TextureHandle> {
        if let Some(entry) = self.loaded.get(path) {
            return entry.clone();
        }
        if self.budget == 0 {
            // Ask for another frame so the rest of the strip fills in.
            ctx.request_repaint();
            return None;
        }
        self.budget -= 1;

        let texture = decode(ctx, path);
        self.loaded.insert(path.to_path_buf(), texture.clone());
        texture
    }

    /// Drops thumbnails for clips that are no longer present, so a long session
    /// of saving and deleting does not accumulate textures.
    pub fn retain_existing(&mut self, paths: &[PathBuf]) {
        self.loaded.retain(|path, _| paths.contains(path));
    }
}

fn decode(ctx: &egui::Context, path: &Path) -> Option<egui::TextureHandle> {
    let mut decoder = FrameDecoder::open(path).ok()?;
    let frame = decoder
        .frame_at(SAMPLE_AT_SECS)
        .or_else(|_| decoder.frame_at(0.0))
        .ok()?;

    // Downscale before upload: a full frame per clip would be tens of megabytes
    // of texture for something drawn at thumbnail size.
    let (width, height) = (frame.width as usize, frame.height as usize);
    let target_width = 252usize;
    let scale = (width / target_width).max(1);
    let (small_width, small_height) = (width / scale, height / scale);

    let mut pixels = Vec::with_capacity(small_width * small_height);
    for y in 0..small_height {
        for x in 0..small_width {
            let source = ((y * scale) * width + x * scale) * 4;
            pixels.push(egui::Color32::from_rgb(
                frame.rgba[source],
                frame.rgba[source + 1],
                frame.rgba[source + 2],
            ));
        }
    }

    let image = egui::ColorImage {
        size: [small_width, small_height],
        pixels,
    };

    Some(ctx.load_texture(
        path.to_string_lossy().to_string(),
        image,
        egui::TextureOptions::LINEAR,
    ))
}
