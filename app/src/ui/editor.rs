use std::cell::RefCell;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{ensure, Result};
use slint::{
    ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, Timer, TimerMode,
    VecModel,
};
use azul_core::trim::{self, Segment};
use azul_core::preview::keyframe_times;
use azul_core::{waveform, Config, FrameDecoder};

use super::player::{format_time, Player};
use super::{
    clips, cloud, home, with_state, AppWindow, EditorState, LaneItem, PieceItem, Shell, State, ThumbItem,
};

const THUMB_PITCH: f32 = 94.0;
const HANDLE: f32 = 16.0;
const MIN_PIECE: f64 = 1.0;
const SILENCE: f32 = 0.001;
const STRIP_HEIGHT: u32 = 270;
const POST_LIMIT: u64 = 30 * 1_048_576;
const POST_SECONDS: f64 = 31.0;
static POSTING: AtomicBool = AtomicBool::new(false);

thread_local! {
    static EDITOR: RefCell<Option<Editor>> = const { RefCell::new(None) };
}

fn with_editor(f: impl FnOnce(&mut Editor)) {
    EDITOR.with(|editor| {
        if let Some(editor) = editor.borrow_mut().as_mut() {
            f(editor);
        }
    });
}

pub fn domain(config: &Config) -> String {
    match config.output.upload_domain.trim() {
        "" => "clips.getazul.cc".to_string(),
        domain => domain.to_string(),
    }
}

pub fn wake() {
    let _ = slint::invoke_from_event_loop(|| with_editor(Editor::tick));
}

#[derive(Clone, Default)]
struct Snapshot {
    pieces: Vec<(f64, f64)>,
    muted: Vec<bool>,
    deleted: Vec<bool>,
}

enum Drag {
    Scrub,
    Handle {
        piece: usize,
        end: bool,
        grab: f32,
        recorded: bool,
    },
}

struct Editor {
    window: slint::Weak<AppWindow>,
    state: Rc<RefCell<State>>,
    path: PathBuf,
    tracks: Vec<String>,
    peaks: Vec<Vec<f32>>,
    player: Player,
    timer: Timer,
    fps: f64,
    duration: f64,
    height: f32,
    video_height: u32,
    now: Snapshot,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    drag: Option<Drag>,
    resume: bool,
    keys: Vec<f64>,
    strip: Vec<Option<Image>>,
    workers: Vec<std::thread::JoinHandle<()>>,
    generation: Arc<AtomicU64>,
    thumbs: Rc<VecModel<ThumbItem>>,
    lanes: Rc<VecModel<LaneItem>>,
    pieces: Rc<VecModel<PieceItem>>,
}

fn kind(name: &str) -> i32 {
    if name.eq_ignore_ascii_case("Microphone") {
        1
    } else if name.eq_ignore_ascii_case("Music") {
        2
    } else {
        0
    }
}

fn pixels(frame: azul_core::PreviewFrame) -> SharedPixelBuffer<Rgba8Pixel> {
    let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(frame.width, frame.height);
    buffer.make_mut_bytes().copy_from_slice(&frame.rgba);
    buffer
}

fn nearest(keys: &[f64], at: f64) -> usize {
    let after = keys.partition_point(|&k| k < at);
    if after > 0 && (after == keys.len() || at - keys[after - 1] < keys[after] - at) {
        after - 1
    } else {
        after
    }
}

fn overwrite(
    source: &Path,
    output: &Path,
    segments: &[Segment],
    keep: &[bool],
) -> Result<azul_core::ClipInfo> {
    let staging = output.with_extension("tmp");
    let mixed = output.with_extension("mix");
    let result = (|| {
        std::fs::create_dir_all(output.parent().unwrap())?;
        let modified = std::fs::metadata(source)?.modified()?;
        let mut info = trim::export(source, &staging, segments, keep)?;
        if keep.iter().filter(|&&k| k).count() > 1 {
            info = trim::mix_audio(&staging, &mixed)?;
            std::fs::rename(&mixed, &staging)?;
        }
        File::options()
            .write(true)
            .open(&staging)?
            .set_modified(modified)?;
        ensure!(
            home::recycle(source),
            "could not move the original to the Recycle Bin"
        );
        Ok(info)
    })();
    let info = result.inspect_err(|_| {
        let _ = std::fs::remove_file(&staging);
        let _ = std::fs::remove_file(&mixed);
    })?;
    std::fs::rename(&staging, output)?;
    Ok(info)
}

struct Meta {
    game: String,
    fps: u32,
    height: u32,
}

fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn upload(
    path: &Path,
    domain: &str,
    bytes: u64,
    meta: &Meta,
    key: &str,
) -> Result<String, ureq::Error> {
    let text = cloud::agent()
        .post(format!("https://{domain}/upload"))
        .header("Content-Length", bytes.to_string())
        .header(cloud::KEY_HEADER, key)
        .header("X-Azul-Game", encode(&meta.game))
        .header("X-Azul-Fps", meta.fps.to_string())
        .header("X-Azul-Height", meta.height.to_string())
        .content_type("video/mp4")
        .send(File::open(path)?)?
        .body_mut()
        .read_to_string()?;
    Ok(text
        .split("\"url\":\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .unwrap_or_default()
        .to_string())
}

fn notify(title: impl Into<String>, detail: impl Into<String>) {
    let (title, detail) = (title.into(), detail.into());
    let _ = slint::invoke_from_event_loop(move || with_state(|state| state.toast(title, detail)));
}

fn copy_link(url: &str) {
    let _ = clipboard_win::set_clipboard_string(url);
    notify("Link copied", url.trim_start_matches("https://"));
}

fn post_file(path: &Path, domain: &str, fps: f64, height: u32) {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let meta = Meta {
        game: home::parse(&stem).0,
        fps: [24, 25, 30, 48, 50, 60, 72, 90, 120, 144, 165, 240]
            .into_iter()
            .find(|&n| (fps - n as f64).abs() <= n as f64 * 0.03)
            .unwrap_or(fps.round() as u32),
        height,
    };
    let Ok(bytes) = std::fs::metadata(path).map(|m| m.len()) else {
        return notify("Upload failed", "Could not read the clip");
    };
    if let Some(url) = cloud::link(path, bytes, domain) {
        return copy_link(&url);
    }
    let size = bytes;
    let duration = File::open(path)
        .ok()
        .and_then(|mut file| azul_mux::Mp4Reader::open(&mut file).ok())
        .map_or(0.0, |reader| reader.duration_seconds());
    if duration > POST_SECONDS {
        return notify("Clip too long", "Trim it to 30 seconds to post");
    }
    let key = match cloud::key() {
        Ok(key) => key,
        Err(e) => return notify("Upload failed", e.to_string()),
    };
    let clip = path.to_path_buf();
    let (mut path, mut bytes, mut meta) = (path.to_path_buf(), bytes, meta);
    if bytes > POST_LIMIT {
        notify("Compressing clip", "Just a second..");
        let small = std::env::temp_dir().join("azul-post.mp4");
        match azul_core::compress::compress(&path, &small, fps) {
            Ok(info) => (path, bytes) = (small, info.bytes),
            Err(e) => return notify("Compress failed", format!("{e:#}")),
        }
        if bytes > POST_LIMIT {
            let _ = std::fs::remove_file(&path);
            return notify("Clip too large", "Trim it shorter to post");
        }
        meta.height = meta.height.min(720);
    }
    notify("Uploading clip", "Just a second..");
    let result = upload(&path, domain, bytes, &meta, &key);
    if path != clip {
        let _ = std::fs::remove_file(&path);
    }
    match result {
        Ok(url) => {
            copy_link(&url);
            if let Err(e) = cloud::record(&clip, &url, size) {
                log::warn!("posted clip not recorded: {e:#}");
            }
            let _ = slint::invoke_from_event_loop(|| with_state(State::rescan));
        }
        Err(ureq::Error::StatusCode(429)) => {
            notify("Slow down!", "You hit rate limit, try again shortly.")
        }
        Err(e) => notify("Upload failed", e.to_string()),
    }
}

impl Editor {
    fn open(&mut self, path: &Path, duration: f64, frames: usize, height: f32, video_height: u32) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        let id = self.generation.load(Ordering::SeqCst);
        self.timer.stop();
        self.player = Player::new();
        self.player.open(path, duration);
        self.path = path.to_path_buf();
        self.duration = duration;
        self.fps = if duration > 0.0 && frames > 0 {
            frames as f64 / duration
        } else {
            60.0
        };
        self.height = height;
        self.video_height = video_height;
        self.tracks = trim::audio_tracks(path).unwrap_or_default();
        self.peaks = vec![Vec::new(); self.tracks.len()];
        self.now = Snapshot {
            pieces: vec![(0.0, duration)],
            muted: vec![false; self.tracks.len()],
            deleted: vec![false; self.tracks.len()],
        };
        self.undo.clear();
        self.redo.clear();
        self.drag = None;
        self.resume = false;
        self.keys = keyframe_times(path);
        self.strip = vec![None; self.keys.len()];

        let count = (height / THUMB_PITCH).ceil() as usize;
        self.thumbs.set_vec(vec![ThumbItem::default(); count]);
        let mut order: Vec<usize> = (0..count)
            .map(|i| self.thumb_key(i))
            .filter(|&k| k < self.keys.len())
            .collect();
        order.dedup();
        let rest: Vec<usize> = (0..self.keys.len()).filter(|k| !order.contains(k)).collect();
        order.extend(rest);

        {
            let window = self.window.unwrap();
            let g = window.global::<EditorState>();
            g.set_duration(duration as f32);
            g.set_playing(false);
            g.set_has_frame(false);
        }
        if let Ok(pcm) = waveform::decode(path) {
            let buckets = ((height - 68.0) / 8.0).max(1.0) as usize;
            let peaks = waveform::peaks(&pcm, duration, buckets);
            if peaks.len() == self.tracks.len() {
                self.peaks = peaks;
                self.player.set_audio(pcm);
            }
        }
        self.sync();
        self.sync_lanes();

        let (strip_path, keys, generation) =
            (path.to_path_buf(), self.keys.clone(), self.generation.clone());
        let strip = std::thread::Builder::new()
            .name("azul-strip".into())
            .spawn(move || {
                let Ok(mut decoder) = FrameDecoder::open_seeking(&strip_path, STRIP_HEIGHT) else {
                    return;
                };
                for key in order {
                    if generation.load(Ordering::SeqCst) != id {
                        return;
                    }
                    let Ok(frame) = decoder.keyframe_at(keys[key] + 0.001) else {
                        continue;
                    };
                    let buffer = pixels(frame);
                    let sent = slint::invoke_from_event_loop(move || {
                        with_editor(|editor| editor.strip_ready(id, key, buffer))
                    });
                    if sent.is_err() {
                        return;
                    }
                }
            })
            .unwrap();

        self.workers = vec![strip];
    }

    fn key_at(&self, seconds: f64) -> usize {
        self.keys
            .partition_point(|&k| k <= seconds + 1e-6)
            .saturating_sub(1)
    }

    fn thumb_key(&self, index: usize) -> usize {
        let centre = (index as f32 * THUMB_PITCH + 45.0) / self.height;
        nearest(&self.keys, centre as f64 * self.duration)
    }

    fn strip_ready(&mut self, id: u64, key: usize, buffer: SharedPixelBuffer<Rgba8Pixel>) {
        if self.generation.load(Ordering::SeqCst) != id {
            return;
        }
        let image = Image::from_rgba8(buffer);
        self.strip[key] = Some(image.clone());
        for index in 0..self.thumbs.row_count() {
            if self.thumb_key(index) == key {
                self.thumbs.set_row_data(
                    index,
                    ThumbItem {
                        image: image.clone(),
                        ready: true,
                    },
                );
            }
        }
    }

    fn show_frame(&self, image: Image) {
        let window = self.window.unwrap();
        let g = window.global::<EditorState>();
        g.set_frame(image);
        g.set_has_frame(true);
    }

    fn sync(&self) {
        let window = self.window.unwrap();
        let g = window.global::<EditorState>();
        let pieces = &self.now.pieces;
        let adjacent = |a: usize, b: usize| (pieces[a].1 - pieces[b].0).abs() < 1e-6;
        self.pieces.set_vec(
            (0..pieces.len())
                .map(|i| PieceItem {
                    start: pieces[i].0 as f32,
                    end: pieces[i].1 as f32,
                    gap_before: i > 0 && adjacent(i - 1, i),
                    gap_after: i + 1 < pieces.len() && adjacent(i, i + 1),
                })
                .collect::<Vec<_>>(),
        );
        g.set_can_undo(!self.undo.is_empty());
        g.set_can_redo(!self.redo.is_empty());
    }

    fn sync_lanes(&self) {
        self.player
            .set_audible((0..self.tracks.len()).map(|i| !self.now.muted[i] && !self.now.deleted[i]).collect());
        self.lanes.set_vec(
            (0..self.tracks.len())
                .filter(|&i| !self.now.deleted[i])
                .filter_map(|i| {
                    let kind = kind(&self.tracks[i]);
                    let top = self.peaks[i].iter().cloned().fold(0.0, f32::max);
                    if kind == 2 && top < SILENCE {
                        return None;
                    }
                    let peaks: Vec<f32> = self.peaks[i].iter().map(|p| p / top.max(SILENCE)).collect();
                    Some(LaneItem {
                        track: i as i32,
                        kind,
                        muted: self.now.muted[i],
                        peaks: ModelRc::new(VecModel::from(peaks)),
                    })
                })
                .collect::<Vec<_>>(),
        );
    }

    fn record(&mut self) {
        self.undo.push(self.now.clone());
        self.redo.clear();
    }

    fn restore(&mut self, from_undo: bool) {
        let (source, target) = if from_undo {
            (&mut self.undo, &mut self.redo)
        } else {
            (&mut self.redo, &mut self.undo)
        };
        if let Some(snapshot) = source.pop() {
            target.push(std::mem::replace(&mut self.now, snapshot));
            self.sync();
            self.sync_lanes();
        }
    }

    fn show_position(&self) {
        let window = self.window.unwrap();
        let g = window.global::<EditorState>();
        let position = self.player.position();
        g.set_position(position as f32);
        g.set_position_text(format_time(position).into());
        g.set_playing(self.player.is_playing());
    }

    fn tick(&mut self) {
        if let Some(image) = self.player.update() {
            self.show_frame(image);
        }
        let at = self.player.position();
        if self.player.is_playing() && !self.now.pieces.iter().any(|&(s, e)| at >= s && at < e) {
            match self.now.pieces.iter().find(|&&(s, _)| s > at) {
                Some(&(start, _)) => self.player.seek(start),
                None => {
                    self.player.pause();
                    self.player.seek(self.now.pieces[0].0);
                }
            }
        }
        self.show_position();
        if !self.player.is_playing() {
            self.timer.stop();
        }
    }

    fn toggle_play(&mut self) {
        self.player.toggle_play();
        self.show_position();
        if self.player.is_playing() {
            self.timer
                .start(TimerMode::Repeated, Duration::from_millis(16), || {
                    with_editor(Editor::tick)
                });
        } else {
            self.timer.stop();
        }
    }

    fn step(&mut self, direction: i32) {
        self.player.step(direction as f64, self.fps);
        self.timer.stop();
        self.show_position();
    }

    fn cut(&mut self) {
        let at = self.player.position();
        let found = self
            .now
            .pieces
            .iter()
            .position(|&(start, end)| at - start >= MIN_PIECE && end - at >= MIN_PIECE);
        if let Some(index) = found {
            self.record();
            let (start, end) = self.now.pieces[index];
            self.now.pieces[index] = (start, at);
            self.now.pieces.insert(index + 1, (at, end));
            self.sync();
        }
    }

    fn press(&mut self, y: f32, height: f32) {
        self.height = height;
        let scale = height / self.duration as f32;
        let nearest = self
            .now
            .pieces
            .iter()
            .enumerate()
            .flat_map(|(i, &(start, end))| {
                [
                    (i, false, start as f32 * scale + HANDLE / 2.0, start as f32 * scale),
                    (i, true, end as f32 * scale - HANDLE / 2.0, end as f32 * scale),
                ]
            })
            .filter(|&(_, _, centre, _)| (y - centre).abs() <= HANDLE / 2.0)
            .min_by(|a, b| (y - a.2).abs().total_cmp(&(y - b.2).abs()));
        self.drag = Some(match nearest {
            Some((piece, end, _, edge)) => Drag::Handle {
                piece,
                end,
                grab: y - edge,
                recorded: false,
            },
            None => {
                if self.player.is_playing() {
                    self.resume = true;
                    self.player.pause();
                    self.timer.stop();
                }
                Drag::Scrub
            }
        });
        self.drag_to(y);
    }

    fn drag_to(&mut self, y: f32) {
        let seconds = |px: f32| (px / self.height) as f64 * self.duration;
        match self.drag {
            Some(Drag::Scrub) => {
                let at = seconds(y).clamp(0.0, self.duration);
                self.player.seek(at);
                if let Some(image) = self.strip.get(self.key_at(at)).cloned().flatten() {
                    self.show_frame(image);
                }
                self.show_position();
            }
            Some(Drag::Handle {
                piece,
                end,
                grab,
                recorded,
            }) => {
                let at = seconds(y - grab);
                let pieces = &self.now.pieces;
                let (start, stop) = pieces[piece];
                let (low, high) = if end {
                    (
                        start + MIN_PIECE,
                        pieces.get(piece + 1).map_or(self.duration, |next| next.0),
                    )
                } else {
                    (
                        piece.checked_sub(1).map_or(0.0, |prev| pieces[prev].1),
                        stop - MIN_PIECE,
                    )
                };
                let at = at.clamp(low, high.max(low));
                if at == if end { stop } else { start } {
                    return;
                }
                if !recorded {
                    self.record();
                    self.drag = Some(Drag::Handle {
                        piece,
                        end,
                        grab,
                        recorded: true,
                    });
                }
                let target = &mut self.now.pieces[piece];
                if end {
                    target.1 = at;
                } else {
                    target.0 = at;
                }
                self.sync();
            }
            None => {}
        }
    }

    fn toggle_mute(&mut self, track: usize) {
        self.record();
        self.now.muted[track] = !self.now.muted[track];
        self.sync();
        self.sync_lanes();
    }

    fn delete_lane(&mut self, track: usize) {
        self.record();
        self.now.deleted[track] = true;
        self.sync();
        self.sync_lanes();
    }

    fn go_home(&mut self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.timer.stop();
        self.player = Player::new();
    }

    fn domain(&self) -> String {
        domain(&self.state.borrow().config)
    }

    fn post(&mut self) {
        if POSTING.swap(true, Ordering::SeqCst) {
            return;
        }
        if !self.undo.is_empty() {
            return self.export(true);
        }
        let (path, domain) = (self.path.clone(), self.domain());
        let (fps, height) = (self.fps, self.video_height);
        std::thread::Builder::new()
            .name("azul-post".into())
            .spawn(move || {
                post_file(&path, &domain, fps, height);
                POSTING.store(false, Ordering::SeqCst);
            })
            .unwrap();
    }

    fn export(&mut self, post: bool) {
        self.go_home();
        self.window.unwrap().global::<Shell>().set_view(0);
        let directory = self.state.borrow().config.output.directory.clone();
        let output = directory
            .join(clips::EDITED)
            .join(self.path.file_name().unwrap());
        let domain = self.domain();
        let (fps, height) = (self.fps, self.video_height);
        let source = self.path.clone();
        let segments: Vec<Segment> = self
            .now
            .pieces
            .iter()
            .map(|&(start, end)| Segment::new(start, end))
            .collect();
        let keep: Vec<bool> = (0..self.tracks.len())
            .map(|i| !self.now.muted[i] && !self.now.deleted[i])
            .collect();
        let workers = std::mem::take(&mut self.workers);
        std::thread::Builder::new()
            .name("azul-export".into())
            .spawn(move || {
                for worker in workers {
                    let _ = worker.join();
                }
                let result = overwrite(&source, &output, &segments, &keep);
                let exported = result.is_ok();
                let target = output.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    with_state(|state| {
                        match result {
                            Ok(_) if post => {}
                            Ok(_) => {
                                let target = output.clone();
                                state.toast_action("Saved edits!", "Click to open folder", move || {
                                    clips::reveal_in_explorer(&target)
                                })
                            }
                            Err(e) => state.toast("Export failed", format!("{e:#}")),
                        }
                        state.home.forget(&output);
                        state.rescan();
                    })
                });
                if post {
                    if exported {
                        post_file(&target, &domain, fps, height);
                    }
                    POSTING.store(false, Ordering::SeqCst);
                }
            })
            .unwrap();
    }
}

pub fn bind(window: &AppWindow, state: Rc<RefCell<State>>) {
    let editor = Editor {
        window: window.as_weak(),
        state,
        path: PathBuf::new(),
        tracks: Vec::new(),
        peaks: Vec::new(),
        player: Player::new(),
        timer: Timer::default(),
        fps: 60.0,
        duration: 0.0,
        height: 0.0,
        video_height: 0,
        now: Snapshot::default(),
        undo: Vec::new(),
        redo: Vec::new(),
        drag: None,
        resume: false,
        keys: Vec::new(),
        strip: Vec::new(),
        workers: Vec::new(),
        generation: Arc::new(AtomicU64::new(0)),
        thumbs: Rc::new(VecModel::default()),
        lanes: Rc::new(VecModel::default()),
        pieces: Rc::new(VecModel::default()),
    };
    let g = window.global::<EditorState>();
    g.set_thumbs(ModelRc::from(editor.thumbs.clone()));
    g.set_lanes(ModelRc::from(editor.lanes.clone()));
    g.set_pieces(ModelRc::from(editor.pieces.clone()));
    EDITOR.with(|slot| *slot.borrow_mut() = Some(editor));

    g.on_go_home(|| with_editor(Editor::go_home));
    g.on_toggle_play(|| with_editor(Editor::toggle_play));
    g.on_cut(|| with_editor(Editor::cut));
    g.on_undo(|| with_editor(|editor| editor.restore(true)));
    g.on_redo(|| with_editor(|editor| editor.restore(false)));
    g.on_post(|| with_editor(Editor::post));
    g.on_export_clip(|| with_editor(|editor| editor.export(false)));
    g.on_step(|direction| with_editor(|editor| editor.step(direction)));
    g.on_press(|y, height| with_editor(|editor| editor.press(y, height)));
    g.on_drag(|y| with_editor(|editor| editor.drag_to(y)));
    g.on_release(|| {
        with_editor(|editor| {
            if matches!(editor.drag.take(), Some(Drag::Scrub)) && std::mem::take(&mut editor.resume) {
                editor.toggle_play();
            }
        })
    });
    g.on_toggle_mute(|track| with_editor(|editor| editor.toggle_mute(track as usize)));
    g.on_delete_lane(|track| with_editor(|editor| editor.delete_lane(track as usize)));
}

pub fn open(window: &AppWindow, state: &Rc<RefCell<State>>, path: &Path) {
    let (duration, frames, video_height) = state
        .borrow()
        .clips
        .iter()
        .find(|clip| clip.path == path)
        .and_then(|clip| clip.details.as_ref())
        .map_or((0.0, 0, 0), |details| {
            (details.duration_secs, details.frames, details.height as u32)
        });
    let size = window
        .window()
        .size()
        .to_logical(window.window().scale_factor());
    with_editor(|editor| editor.open(path, duration, frames, size.height - 120.0, video_height));
}

#[cfg(test)]
mod tests {
    use super::nearest;

    #[test]
    fn thumbnails_pick_the_closest_keyframe() {
        let keys = [0.0, 1.0, 2.0];
        assert_eq!(nearest(&keys, 0.2), 0);
        assert_eq!(nearest(&keys, 0.8), 1);
        assert_eq!(nearest(&keys, 1.4), 1);
        assert_eq!(nearest(&keys, 9.0), 2);
    }
}
