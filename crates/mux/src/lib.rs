//! MP4 muxing, written from scratch so a finished clip needs no external
//! tooling and the binary stays self-contained.

pub mod annexb;
mod boxes;
pub mod mp4;

pub use annexb::{extract_parameter_sets, to_length_prefixed, ParameterSets};
pub use mp4::{AudioTrack, Mp4Builder, Sample, TrackId, VideoCodec, VideoTrack};
