//! Annex B bitstream handling.
//!
//! Hardware encoders emit NAL units separated by start codes. MP4 wants each
//! NAL prefixed by its length, with the parameter sets hoisted out of the
//! stream and into the sample description. This module does both in one pass.

/// Parameter sets pulled out of a bitstream, needed to build `avcC`/`hvcC`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParameterSets {
    /// H.265 only.
    pub vps: Vec<Vec<u8>>,
    pub sps: Vec<Vec<u8>>,
    pub pps: Vec<Vec<u8>>,
}

impl ParameterSets {
    pub fn is_complete(&self) -> bool {
        !self.sps.is_empty() && !self.pps.is_empty()
    }

    /// Whether this is H.264 that stores colour at full resolution.
    ///
    /// Worth being able to ask, because such a stream is a dead end on
    /// Windows: neither NVDEC nor the system decoder implements the profile,
    /// so anything relying on them cannot show the picture. Recognising it
    /// from the file is the only way to say so before trying and failing.
    ///
    /// The profile sits one byte past the NAL header, and 244 and 44 are the
    /// two 4:4:4 profiles H.264 defines.
    pub fn is_full_chroma_avc(&self) -> bool {
        self.sps
            .first()
            .and_then(|sps| sps.get(1))
            .is_some_and(|profile| matches!(profile, 244 | 44))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    Avc,
    Hevc,
}

/// Which NAL units are parameter sets, and which carry picture data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NalKind {
    Vps,
    Sps,
    Pps,
    /// Access unit delimiters and filler carry nothing a player needs once the
    /// stream is in MP4, where sample boundaries are explicit.
    Discardable,
    Picture,
}

fn classify(codec: Codec, nal: &[u8]) -> NalKind {
    if nal.is_empty() {
        return NalKind::Discardable;
    }
    match codec {
        Codec::Avc => match nal[0] & 0x1f {
            7 => NalKind::Sps,
            8 => NalKind::Pps,
            // 9 is the access unit delimiter, 12 is filler data.
            9 | 12 => NalKind::Discardable,
            _ => NalKind::Picture,
        },
        Codec::Hevc => match (nal[0] >> 1) & 0x3f {
            32 => NalKind::Vps,
            33 => NalKind::Sps,
            34 => NalKind::Pps,
            // 35 is the access unit delimiter, 38 is filler data.
            35 | 38 => NalKind::Discardable,
            _ => NalKind::Picture,
        },
    }
}

/// Splits an Annex B buffer into NAL units, dropping the start codes.
pub fn split_nal_units(data: &[u8]) -> Vec<&[u8]> {
    let mut units = Vec::new();
    let mut cursor = match find_start_code(data, 0) {
        Some((_, end)) => end,
        None => return units,
    };

    while cursor < data.len() {
        match find_start_code(data, cursor) {
            Some((start, end)) => {
                units.push(trim_trailing_zeros(&data[cursor..start]));
                cursor = end;
            }
            None => {
                units.push(trim_trailing_zeros(&data[cursor..]));
                break;
            }
        }
    }

    units.retain(|u| !u.is_empty());
    units
}

/// Returns `(start_of_code, end_of_code)` for the next start code at or after
/// `from`. Both three- and four-byte forms are accepted, since encoders mix
/// them: four bytes before parameter sets, three elsewhere.
fn find_start_code(data: &[u8], from: usize) -> Option<(usize, usize)> {
    let mut i = from;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 {
            if data[i + 2] == 1 {
                return Some((i, i + 3));
            }
            if i + 4 <= data.len() && data[i + 2] == 0 && data[i + 3] == 1 {
                return Some((i, i + 4));
            }
        }
        i += 1;
    }
    None
}

/// A NAL that precedes a four-byte start code ends with a stray zero that
/// belongs to the next start code, not to this unit.
fn trim_trailing_zeros(nal: &[u8]) -> &[u8] {
    let mut end = nal.len();
    while end > 0 && nal[end - 1] == 0 {
        end -= 1;
    }
    &nal[..end]
}

/// Extracts the parameter sets from an Annex B buffer, typically the encoder's
/// sequence header.
pub fn extract_parameter_sets(codec: Codec, data: &[u8]) -> ParameterSets {
    let mut sets = ParameterSets::default();
    for nal in split_nal_units(data) {
        match classify(codec, nal) {
            NalKind::Vps => sets.vps.push(nal.to_vec()),
            NalKind::Sps => sets.sps.push(nal.to_vec()),
            NalKind::Pps => sets.pps.push(nal.to_vec()),
            _ => {}
        }
    }
    sets
}

/// Converts one Annex B access unit into a length-prefixed MP4 sample.
///
/// Parameter sets are collected into `sets` rather than written into the
/// sample: in MP4 they live in the sample description. They are still worth
/// collecting per-frame because an encoder configured to repeat them may emit a
/// different set after a resolution change.
pub fn to_length_prefixed(codec: Codec, data: &[u8], sets: &mut ParameterSets) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());

    for nal in split_nal_units(data) {
        match classify(codec, nal) {
            NalKind::Vps => push_unique(&mut sets.vps, nal),
            NalKind::Sps => push_unique(&mut sets.sps, nal),
            NalKind::Pps => push_unique(&mut sets.pps, nal),
            NalKind::Discardable => {}
            NalKind::Picture => {
                out.extend_from_slice(&(nal.len() as u32).to_be_bytes());
                out.extend_from_slice(nal);
            }
        }
    }

    out
}

fn push_unique(collection: &mut Vec<Vec<u8>>, nal: &[u8]) {
    if !collection.iter().any(|existing| existing == nal) {
        collection.push(nal.to_vec());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_mixed_length_start_codes() {
        // Four-byte start code, then a three-byte one.
        let data = [0, 0, 0, 1, 0x67, 0xAA, 0, 0, 1, 0x68, 0xBB];
        let units = split_nal_units(&data);
        assert_eq!(units, vec![&[0x67u8, 0xAA][..], &[0x68, 0xBB][..]]);
    }

    #[test]
    fn hoists_parameter_sets_out_of_the_sample() {
        // SPS (type 7), PPS (type 8), AUD (type 9), then an IDR slice (type 5).
        let data = [
            0, 0, 0, 1, 0x67, 0x11, //
            0, 0, 0, 1, 0x68, 0x22, //
            0, 0, 0, 1, 0x09, 0x30, //
            0, 0, 0, 1, 0x65, 0x44, 0x55,
        ];
        let mut sets = ParameterSets::default();
        let sample = to_length_prefixed(Codec::Avc, &data, &mut sets);

        assert_eq!(sets.sps, vec![vec![0x67, 0x11]]);
        assert_eq!(sets.pps, vec![vec![0x68, 0x22]]);
        // Only the slice survives, carrying a four-byte length prefix.
        assert_eq!(sample, vec![0, 0, 0, 3, 0x65, 0x44, 0x55]);
    }

    #[test]
    fn repeated_parameter_sets_are_not_duplicated() {
        let data = [0, 0, 0, 1, 0x67, 0x11, 0, 0, 0, 1, 0x65, 0x44];
        let mut sets = ParameterSets::default();
        to_length_prefixed(Codec::Avc, &data, &mut sets);
        to_length_prefixed(Codec::Avc, &data, &mut sets);
        assert_eq!(sets.sps.len(), 1);
    }

    #[test]
    fn classifies_hevc_by_the_six_bit_type() {
        // HEVC NAL header is two bytes; the type is bits 1..6 of the first.
        let vps = [(32u8 << 1), 0x01];
        let sps = [(33u8 << 1), 0x01];
        assert_eq!(classify(Codec::Hevc, &vps), NalKind::Vps);
        assert_eq!(classify(Codec::Hevc, &sps), NalKind::Sps);
    }
}
