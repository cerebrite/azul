//! Audio capture and AAC encoding.

pub mod aac;
pub mod format;
pub mod wasapi;

pub use aac::AacEncoder;
pub use format::{audio_specific_config, SampleFormat, StreamFormat};
pub use wasapi::{find_process, AudioCapture, AudioSource, PcmChunk};
