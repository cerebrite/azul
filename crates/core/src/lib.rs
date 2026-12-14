//! Replay buffer, hotkeys, configuration and clip assembly.

pub mod clip;
pub mod compress;
pub mod config;
pub mod hotkey;
pub mod pipeline;
pub mod preview;
pub mod recording;
pub mod ring;
pub mod trim;
pub mod voice;
pub mod waveform;

pub use clip::ClipInfo;
pub use config::Config;
pub use hotkey::{Action, HotkeyManager};
pub use pipeline::{Command, Event, Recorder, Stats};
pub use preview::{FrameDecoder, PreviewFrame};
pub use recording::{remux, Recording};
pub use ring::{AudioPacket, AudioRing, PacketRing, StoredPacket};
pub use trim::{trim, TrimPoints};
