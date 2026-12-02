//! Audio capture and AAC encoding.

pub mod aac;
pub mod format;
pub mod playback;
pub mod track;
pub mod wasapi;

pub use aac::{AacEncoder, AacPacket};
pub use playback::Playback;
pub use format::{audio_specific_config, SampleFormat, StreamFormat};
pub use track::{now_100ns, AudioTrack};
pub use wasapi::{find_process, microphones, AudioCapture, AudioSource, PcmChunk};
