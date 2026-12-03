use std::cell::RefCell;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{ensure, Result};
use slint::{
    ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, Timer, TimerMode,
    VecModel,
};
use unravel_core::trim::{self, Segment};
use unravel_core::{waveform, FrameDecoder};

use super::player::{format_time, Player};
use super::{
    clips, home, with_state, AppWindow, EditorState, LaneItem, PieceItem, Shell, State, ThumbItem,
};

const THUMB_PITCH: f32 = 94.0;
const HANDLE: f32 = 16.0;
const MIN_PIECE: f64 = 1.0;
const SILENCE: f32 = 0.001;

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
    now: Snapshot,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    drag: Option<Drag>,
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

fn pixels(frame: unravel_core::PreviewFrame) -> SharedPixelBuffer<Rgba8Pixel> {
    let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(frame.width, frame.height);
    buffer.make_mut_bytes().copy_from_slice(&frame.rgba);
    buffer
}

fn overwrite(
    source: &Path,
    output: &Path,
    segments: &[Segment],
    keep: &[bool],
) -> Result<unravel_core::ClipInfo> {
    let staging = output.with_extension("tmp");
    std::fs::create_dir_all(output.parent().unwrap())?;
    let modified = std::fs::metadata(source)?.modified()?;
    let info = trim::export(source, &staging, segments, keep)?;
    File::options()
        .write(true)
        .open(&staging)?
        .set_modified(modified)?;
    ensure!(
        home::recycle(source),
        "could not move the original to the Recycle Bin"
    );
    std::fs::rename(&staging, output)?;
    Ok(info)
}

impl Editor {
    fn open(&mut self, path: &Path, duration: f64, frames: usize, height: f32) {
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

        let count = (height / THUMB_PITCH).ceil() as usize;
        self.thumbs.set_vec(vec![ThumbItem::default(); count]);

        {
            let window = self.window.unwrap();
            let g = window.global::<EditorState>();
            g.set_duration(duration as f32);
            g.set_playing(false);
            g.set_has_frame(false);
        }
        self.sync();

        let (thumb_path, generation) = (path.to_path_buf(), self.generation.clone());
        std::thread::Builder::new()
            .name("unravel-timeline".into())
            .spawn(move || {
                let Ok(mut decoder) = FrameDecoder::open_scaled(&thumb_path, 90) else {
                    return;
                };
                for index in 0..count {
                    if generation.load(Ordering::SeqCst) != id {
                        return;
                    }
                    let centre = (index as f32 * THUMB_PITCH + 45.0) / height;
                    let Ok(frame) = decoder.frame_at(centre as f64 * duration) else {
                        continue;
                    };
                    let buffer = pixels(frame);
                    let sent = slint::invoke_from_event_loop(move || {
                        with_editor(|editor| editor.thumb_ready(id, index, buffer))
                    });
                    if sent.is_err() {
                        return;
                    }
                }
            })
            .unwrap();

        let (wave_path, buckets) = (path.to_path_buf(), ((height - 68.0) / 8.0).max(1.0) as usize);
        std::thread::Builder::new()
            .name("unravel-waveform".into())
            .spawn(move || {
                if let Ok(pcm) = waveform::decode(&wave_path) {
                    let peaks = waveform::peaks(&pcm, duration, buckets);
                    let _ = slint::invoke_from_event_loop(move || {
                        with_editor(|editor| editor.peaks_ready(id, peaks, pcm))
                    });
                }
            })
            .unwrap();
    }

    fn thumb_ready(&mut self, id: u64, index: usize, buffer: SharedPixelBuffer<Rgba8Pixel>) {
        if self.generation.load(Ordering::SeqCst) == id {
            self.thumbs.set_row_data(
                index,
                ThumbItem {
                    image: Image::from_rgba8(buffer),
                    ready: true,
                },
            );
        }
    }

    fn peaks_ready(&mut self, id: u64, peaks: Vec<Vec<f32>>, pcm: Vec<Vec<i16>>) {
        if self.generation.load(Ordering::SeqCst) == id && peaks.len() == self.tracks.len() {
            self.peaks = peaks;
            self.player.set_audio(pcm);
            self.sync_lanes();
        }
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
        self.sync_lanes();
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
            let window = self.window.unwrap();
            let g = window.global::<EditorState>();
            g.set_frame(image);
            g.set_has_frame(true);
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
            None => Drag::Scrub,
        });
        self.drag_to(y);
    }

    fn drag_to(&mut self, y: f32) {
        let seconds = |px: f32| (px / self.height) as f64 * self.duration;
        match self.drag {
            Some(Drag::Scrub) => {
                self.player.scrub(seconds(y));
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
    }

    fn delete_lane(&mut self, track: usize) {
        self.record();
        self.now.deleted[track] = true;
        self.sync();
    }

    fn go_home(&mut self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.timer.stop();
        self.player = Player::new();
    }

    fn export(&mut self) {
        self.go_home();
        self.window.unwrap().global::<Shell>().set_view(0);
        let directory = self.state.borrow().config.output.directory.clone();
        let output = directory
            .join(clips::EDITED)
            .join(self.path.file_name().unwrap());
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
        std::thread::Builder::new()
            .name("unravel-export".into())
            .spawn(move || {
                let result = overwrite(&source, &output, &segments, &keep);
                let name = output
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let _ = slint::invoke_from_event_loop(move || {
                    with_state(|state| {
                        match result {
                            Ok(info) => state.toast(
                                "Exported",
                                format!("{name}, {:.0} MB", info.bytes as f64 / 1_048_576.0),
                            ),
                            Err(e) => state.toast("Export failed", format!("{e:#}")),
                        }
                        state.home.forget(&output);
                        state.rescan();
                    })
                });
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
        now: Snapshot::default(),
        undo: Vec::new(),
        redo: Vec::new(),
        drag: None,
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
    g.on_export_clip(|| with_editor(|editor| editor.export()));
    g.on_step(|direction| with_editor(|editor| editor.step(direction)));
    g.on_press(|y, height| with_editor(|editor| editor.press(y, height)));
    g.on_drag(|y| with_editor(|editor| editor.drag_to(y)));
    g.on_release(|| {
        with_editor(|editor| {
            if matches!(editor.drag.take(), Some(Drag::Scrub)) {
                let at = editor.player.position();
                editor.player.seek(at);
            }
        })
    });
    g.on_toggle_mute(|track| with_editor(|editor| editor.toggle_mute(track as usize)));
    g.on_delete_lane(|track| with_editor(|editor| editor.delete_lane(track as usize)));
}

pub fn open(window: &AppWindow, state: &Rc<RefCell<State>>, path: &Path) {
    let (duration, frames) = state
        .borrow()
        .clips
        .iter()
        .find(|clip| clip.path == path)
        .and_then(|clip| clip.details.as_ref())
        .map_or((0.0, 0), |details| (details.duration_secs, details.frames));
    let size = window
        .window()
        .size()
        .to_logical(window.window().scale_factor());
    with_editor(|editor| editor.open(path, duration, frames, size.height - 120.0));
}
