//! The clip library: what is on disk, and what each file contains.

use std::fs::File;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use unravel_mux::demux::TrackKind;
use unravel_mux::Mp4Reader;
use windows::Win32::System::Threading::CREATE_NO_WINDOW;

/// Subfolder of the clips folder that holds edited clips.
pub const EDITED: &str = "Edited";

/// A clip on disk, described well enough to list without opening it again.
#[derive(Debug, Clone)]
pub struct ClipEntry {
    pub path: PathBuf,
    pub name: String,
    pub bytes: u64,
    pub modified: SystemTime,
    /// Populated by reading the file's structure. `None` when it could not be
    /// parsed, which is how an in-progress or corrupt file shows up.
    pub details: Option<ClipDetails>,
}

#[derive(Debug, Clone)]
pub struct ClipDetails {
    pub duration_secs: f64,
    /// Kept even though only the editor's frame-rate estimate reads it: these
    /// are what the gallery would show if it ever listed more than duration.
    #[allow(dead_code)]
    pub width: u16,
    #[allow(dead_code)]
    pub height: u16,
    pub frames: usize,
    #[allow(dead_code)]
    pub audio_tracks: Vec<String>,
}

impl ClipEntry {
    pub fn size_text(&self) -> String {
        let mb = self.bytes as f64 / 1_048_576.0;
        if mb >= 1024.0 {
            format!("{:.2} GB", mb / 1024.0)
        } else {
            format!("{mb:.1} MB")
        }
    }

    pub fn duration_text(&self) -> String {
        match &self.details {
            Some(details) => format_duration(details.duration_secs),
            None => "--".into(),
        }
    }
}

pub fn format_duration(seconds: f64) -> String {
    let total = seconds.max(0.0).round() as u64;
    let minutes = total / 60;
    let secs = total % 60;
    if minutes >= 60 {
        format!("{}:{:02}:{:02}", minutes / 60, minutes % 60, secs)
    } else {
        format!("{minutes}:{secs:02}")
    }
}

/// Lists saved and edited clips together, newest first.
pub fn library(directory: &Path, previous: &[ClipEntry]) -> Vec<ClipEntry> {
    let mut clips = scan(directory, previous);
    clips.extend(scan(&directory.join(EDITED), previous));
    clips.sort_by_key(|clip| std::cmp::Reverse(clip.modified));
    clips
}

/// Lists the clips in `directory`, newest first.
///
/// Reading a clip's details means parsing its sample tables, which is far too
/// expensive to redo for every file on every rescan. `previous` is the last
/// listing: any file whose size and timestamp are unchanged keeps the details
/// already read for it, so a rescan of a settled folder costs one directory
/// listing.
///
/// Files that cannot be parsed are still listed, without details: a recording
/// still being written should appear rather than silently vanish.
pub fn scan(directory: &Path, previous: &[ClipEntry]) -> Vec<ClipEntry> {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Vec::new();
    };

    let mut clips: Vec<ClipEntry> = entries
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            entry
                .path()
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("mp4"))
        })
        .map(|entry| {
            let path = entry.path();
            let metadata = entry.metadata().ok();
            let bytes = metadata.as_ref().map(|m| m.len()).unwrap_or(0);
            let modified = metadata
                .and_then(|m| m.modified().ok())
                .unwrap_or(SystemTime::UNIX_EPOCH);

            let cached = previous
                .iter()
                .find(|c| c.path == path && c.bytes == bytes && c.modified == modified)
                .and_then(|c| c.details.clone());

            ClipEntry {
                name: path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                bytes,
                modified,
                details: cached.or_else(|| read_details(&path)),
                path,
            }
        })
        .collect();

    clips.sort_by_key(|clip| std::cmp::Reverse(clip.modified));
    clips
}

fn read_details(path: &Path) -> Option<ClipDetails> {
    let mut file = File::open(path).ok()?;
    let reader = Mp4Reader::open(&mut file).ok()?;
    let video = reader.video_track()?;

    let (width, height) = match &video.kind {
        TrackKind::Video { width, height, .. } => (*width, *height),
        _ => (0, 0),
    };

    let audio_tracks = reader
        .tracks
        .iter()
        .filter(|t| !t.is_video())
        .map(|t| {
            if t.name.is_empty() {
                "Audio".to_string()
            } else {
                t.name.clone()
            }
        })
        .collect();

    Some(ClipDetails {
        duration_secs: reader.duration_seconds(),
        width,
        height,
        frames: video.samples.len(),
        audio_tracks,
    })
}

/// Opens the containing folder with the file selected.
pub fn reveal_in_explorer(path: &Path) {
    let _ = std::process::Command::new("explorer")
        .arg("/select,")
        .arg(path)
        .spawn();
}

/// Puts the file itself on the clipboard, so pasting attaches the clip.
pub fn copy_to_clipboard(path: &Path) {
    let _ = std::process::Command::new("powershell")
        .args(["-NoProfile", "-Command", "Set-Clipboard -LiteralPath $env:UNRAVEL_CLIP"])
        .env("UNRAVEL_CLIP", path)
        .creation_flags(CREATE_NO_WINDOW.0)
        .spawn();
}

/// Hands the clip to whatever the system uses to play MP4s.
pub fn open_externally(path: &Path) {
    let _ = std::process::Command::new("explorer").arg(path).spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_are_formatted_as_clock_time() {
        assert_eq!(format_duration(0.0), "0:00");
        assert_eq!(format_duration(9.4), "0:09");
        assert_eq!(format_duration(75.0), "1:15");
        assert_eq!(format_duration(3725.0), "1:02:05");
    }

    #[test]
    fn scanning_a_missing_directory_yields_nothing() {
        assert!(scan(Path::new("this-directory-does-not-exist"), &[]).is_empty());
    }

    /// An unchanged file must reuse the details already read for it, or every
    /// rescan would reparse the whole folder.
    #[test]
    fn unchanged_files_reuse_cached_details() {
        let dir = std::env::temp_dir().join("unravel_scan_cache_test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("fake.mp4");
        // Not a real MP4, so parsing it always fails; if the cache is consulted
        // the planted details survive, and if it is not they are lost.
        std::fs::write(&path, b"not really an mp4").unwrap();

        let first = scan(&dir, &[]);
        let entry = first.iter().find(|c| c.path == path).unwrap();
        assert!(entry.details.is_none(), "a bogus file should not parse");

        let planted = vec![ClipEntry {
            details: Some(ClipDetails {
                duration_secs: 12.0,
                width: 1920,
                height: 1080,
                frames: 720,
                audio_tracks: vec!["Desktop".into()],
            }),
            ..entry.clone()
        }];

        let second = scan(&dir, &planted);
        let reused = second.iter().find(|c| c.path == path).unwrap();
        assert_eq!(
            reused.details.as_ref().map(|d| d.duration_secs),
            Some(12.0),
            "details should have been reused rather than reparsed"
        );

        let _ = std::fs::remove_file(path);
    }
}
