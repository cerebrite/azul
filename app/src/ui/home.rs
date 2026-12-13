use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crossbeam_channel::Sender;
use slint::{ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};
use azul_core::FrameDecoder;
use windows::core::PCWSTR;
use windows::Win32::UI::Shell::{
    SHFileOperationW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FO_DELETE,
    SHFILEOPSTRUCTW,
};

use super::clips::{self, ClipEntry};
use super::cloud;
use super::{editor, with_state, AppWindow, ClipItem, HomeState, Shell, State};

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

pub struct Home {
    pub clips: Rc<VecModel<ClipItem>>,
    cache: HashMap<PathBuf, Image>,
    pending: HashSet<PathBuf>,
    queue: Sender<PathBuf>,
}

impl Home {
    pub fn new() -> Self {
        let (queue, jobs) = crossbeam_channel::unbounded::<PathBuf>();
        std::thread::Builder::new()
            .name("azul-thumbs".into())
            .spawn(move || {
                while let Ok(path) = jobs.recv() {
                    let pixels = decode(&path);
                    let sent = slint::invoke_from_event_loop(move || {
                        with_state(|state| state.home.thumb_ready(path, pixels))
                    });
                    if sent.is_err() {
                        break;
                    }
                }
            })
            .unwrap();
        Self {
            clips: Rc::new(VecModel::default()),
            cache: HashMap::new(),
            pending: HashSet::new(),
            queue,
        }
    }

    pub fn refresh(&mut self, clips: &[ClipEntry]) {
        let present: HashSet<&PathBuf> = clips.iter().map(|clip| &clip.path).collect();
        self.cache.retain(|path, _| present.contains(path));

        let posted = cloud::posted();
        let mut items = Vec::new();
        for clip in clips {
            let stem = clip.name.strip_suffix(".mp4").unwrap_or(&clip.name);
            let (_, date) = parse(stem);
            let thumb = self.cache.get(&clip.path);
            if thumb.is_none() && self.pending.insert(clip.path.clone()) {
                self.queue.send(clip.path.clone()).unwrap();
            }
            items.push(ClipItem {
                path: clip.path.to_string_lossy().as_ref().into(),
                date: date.into(),
                duration: clip.duration_text().into(),
                thumb: thumb.cloned().unwrap_or_default(),
                has_thumb: thumb.is_some(),
                posted: posted.iter().any(|(name, _)| *name == clip.name),
            });
        }
        self.clips.set_vec(items);
    }

    pub fn forget(&mut self, path: &Path) {
        self.cache.remove(path);
    }

    pub fn thumb_ready(&mut self, path: PathBuf, pixels: Option<SharedPixelBuffer<Rgba8Pixel>>) {
        self.pending.remove(&path);
        let Some(pixels) = pixels else {
            return;
        };
        let image = Image::from_rgba8(pixels);
        let key = path.to_string_lossy();
        for row in 0..self.clips.row_count() {
            let mut item = self.clips.row_data(row).unwrap();
            if item.path == key.as_ref() {
                item.thumb = image.clone();
                item.has_thumb = true;
                self.clips.set_row_data(row, item);
            }
        }
        self.cache.insert(path, image);
    }
}

pub fn bind(window: &AppWindow, state: Rc<RefCell<State>>) {
    let home = window.global::<HomeState>();
    home.set_clips(ModelRc::from(state.borrow().home.clips.clone()));
    let weak = window.as_weak();
    let deleting = state.clone();
    let copying = state.clone();
    let removing = state.clone();
    home.on_remove_clip(move |path| {
        let domain = editor::domain(&removing.borrow().config);
        std::thread::Builder::new()
            .name("azul-remove".into())
            .spawn(move || {
                let result = cloud::remove(Path::new(path.as_str()), &domain);
                let _ = slint::invoke_from_event_loop(move || {
                    with_state(|state| {
                        match result {
                            Ok(()) => state.toast("Removed from cloud", file_name(&path)),
                            Err(e) => state.toast("Remove failed", e.to_string()),
                        }
                        state.rescan();
                    })
                });
            })
            .unwrap();
    });
    home.on_delete_clip(move |path| {
        recycle(Path::new(path.as_str()));
        let mut state = deleting.borrow_mut();
        state.toast("Clip deleted", file_name(&path));
        state.rescan();
    });
    home.on_copy_clip(move |path| {
        clips::copy_to_clipboard(Path::new(path.as_str()));
        copying.borrow().toast("Clip copied", file_name(&path));
    });
    home.on_reveal_clip(|path| clips::reveal_in_explorer(Path::new(path.as_str())));
    home.on_open_clip(move |path| {
        let window = weak.unwrap();
        editor::open(&window, &state, Path::new(path.as_str()));
        window.global::<Shell>().set_view(2);
    });
}

fn file_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

pub fn recycle(path: &Path) -> bool {
    let from: Vec<u16> = path.as_os_str().encode_wide().chain([0, 0]).collect();
    let mut operation = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: PCWSTR(from.as_ptr()),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI).0 as u16,
        ..Default::default()
    };
    unsafe { SHFileOperationW(&mut operation) == 0 }
}

pub fn decode(path: &Path) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
    let mut decoder = FrameDecoder::open_scaled(path, 162).ok()?;
    let frame = decoder
        .frame_at(1.0)
        .or_else(|_| decoder.frame_at(0.0))
        .ok()?;
    let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(frame.width, frame.height);
    buffer.make_mut_bytes().copy_from_slice(&frame.rgba);
    buffer
        .make_mut_slice()
        .iter_mut()
        .for_each(|pixel| pixel.a = 255);
    Some(buffer)
}

fn is_stamp(text: &str) -> bool {
    text.len() == 19
        && text.bytes().enumerate().all(|(i, byte)| match i {
            4 | 7 | 13 | 16 => byte == b'-',
            10 => byte == b'_',
            _ => byte.is_ascii_digit(),
        })
}

pub fn parse(stem: &str) -> (String, String) {
    let found = stem
        .char_indices()
        .find(|&(i, c)| c == '_' && stem.get(i + 1..i + 20).is_some_and(is_stamp));
    let Some((start, _)) = found else {
        return (stem.to_string(), String::new());
    };
    let stamp = &stem[start + 1..start + 20];
    let month: usize = stamp[5..7].parse().unwrap();
    let day: u32 = stamp[8..10].parse().unwrap();
    let date = format!(
        "{} {}, {}:{}",
        MONTHS[month.clamp(1, 12) - 1],
        day,
        &stamp[11..13],
        &stamp[14..16]
    );
    (stem[..start].to_string(), date)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_dates_come_from_the_file_name() {
        assert_eq!(
            parse("RobloxPlayerBeta_2026-12-02_21-48-05"),
            ("RobloxPlayerBeta".to_string(), "Dec 2, 21:48".to_string())
        );
        assert_eq!(
            parse("Desktop_2026-01-15_09-05-00_edit2"),
            ("Desktop".to_string(), "Jan 15, 09:05".to_string())
        );
        assert_eq!(parse("holiday"), ("holiday".to_string(), String::new()));
    }
}
