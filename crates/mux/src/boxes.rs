//! Minimal ISO base media file format box writer.

/// Accumulates big-endian fields and nested boxes.
#[derive(Default)]
pub struct Writer {
    pub buf: Vec<u8>,
}

impl Writer {
    pub fn new() -> Self {
        Self { buf: Vec::new() }
    }

    pub fn u8(&mut self, v: u8) -> &mut Self {
        self.buf.push(v);
        self
    }

    pub fn u16(&mut self, v: u16) -> &mut Self {
        self.buf.extend_from_slice(&v.to_be_bytes());
        self
    }

    pub fn i16(&mut self, v: i16) -> &mut Self {
        self.buf.extend_from_slice(&v.to_be_bytes());
        self
    }

    pub fn u24(&mut self, v: u32) -> &mut Self {
        self.buf.extend_from_slice(&v.to_be_bytes()[1..]);
        self
    }

    pub fn u32(&mut self, v: u32) -> &mut Self {
        self.buf.extend_from_slice(&v.to_be_bytes());
        self
    }

    pub fn i32(&mut self, v: i32) -> &mut Self {
        self.buf.extend_from_slice(&v.to_be_bytes());
        self
    }

    pub fn u64(&mut self, v: u64) -> &mut Self {
        self.buf.extend_from_slice(&v.to_be_bytes());
        self
    }

    pub fn bytes(&mut self, v: &[u8]) -> &mut Self {
        self.buf.extend_from_slice(v);
        self
    }

    pub fn zeros(&mut self, count: usize) -> &mut Self {
        self.buf.resize(self.buf.len() + count, 0);
        self
    }

    /// A four-character box type.
    pub fn fourcc(&mut self, v: &[u8; 4]) -> &mut Self {
        self.buf.extend_from_slice(v);
        self
    }

    /// Writes a complete box: size, type, then whatever `body` produces.
    pub fn boxed(&mut self, kind: &[u8; 4], body: impl FnOnce(&mut Writer)) -> &mut Self {
        let start = self.buf.len();
        self.u32(0); // size, patched below
        self.fourcc(kind);
        body(self);
        let size = (self.buf.len() - start) as u32;
        self.buf[start..start + 4].copy_from_slice(&size.to_be_bytes());
        self
    }

    /// A full box, i.e. one carrying a version and flags.
    pub fn full_box(
        &mut self,
        kind: &[u8; 4],
        version: u8,
        flags: u32,
        body: impl FnOnce(&mut Writer),
    ) -> &mut Self {
        self.boxed(kind, |w| {
            w.u8(version).u24(flags);
            body(w);
        })
    }

    pub fn into_inner(self) -> Vec<u8> {
        self.buf
    }
}

/// Strips emulation prevention bytes so raw syntax elements can be read.
///
/// Encoders insert a `0x03` after any `0x00 0x00` that would otherwise look
/// like a start code; parsing the profile fields out of an SPS requires undoing
/// that first.
pub fn remove_emulation_prevention(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut zeros = 0;
    for &byte in data {
        if zeros >= 2 && byte == 0x03 {
            zeros = 0;
            continue;
        }
        if byte == 0 {
            zeros += 1;
        } else {
            zeros = 0;
        }
        out.push(byte);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boxes_carry_their_own_size() {
        let mut w = Writer::new();
        w.boxed(b"test", |w| {
            w.u32(0xDEADBEEF);
        });
        let out = w.into_inner();
        assert_eq!(&out[0..4], &12u32.to_be_bytes());
        assert_eq!(&out[4..8], b"test");
        assert_eq!(&out[8..12], &0xDEADBEEFu32.to_be_bytes());
    }

    #[test]
    fn emulation_prevention_bytes_are_removed() {
        let raw = [0x00, 0x00, 0x03, 0x01, 0x00, 0x00, 0x03, 0x02];
        assert_eq!(
            remove_emulation_prevention(&raw),
            vec![0x00, 0x00, 0x01, 0x00, 0x00, 0x02]
        );
    }

    /// A 0x03 that is not preceded by two zeros is real data, not an escape.
    #[test]
    fn genuine_three_bytes_survive() {
        let raw = [0x01, 0x03, 0x00, 0x03];
        assert_eq!(
            remove_emulation_prevention(&raw),
            vec![0x01, 0x03, 0x00, 0x03]
        );
    }
}
