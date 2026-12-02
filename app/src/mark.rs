//! The unravel mark, drawn rather than loaded.
//!
//! A filled circle with two left-pointing triangles cut out of it. It is drawn
//! from arithmetic at whatever size is asked for, which is what lets the same
//! shape serve as the notification-area icon at 32 pixels and as the
//! executable's icon at 256 without shipping a folder of images that can drift
//! apart from one another.

/// The blue the mark sits on.
const BACKGROUND: (u8, u8, u8) = (0x2E, 0x6C, 0xB8);
/// The near-white of the arrows.
const FOREGROUND: (u8, u8, u8) = (0xF2, 0xF5, 0xF8);

/// Draws the mark at `size` pixels square, as straight RGBA.
///
/// Every measurement is a fraction of the size rather than a pixel count, so
/// the shape is the same at every scale.
pub fn draw(size: u32) -> Vec<u8> {
    let mut rgba = vec![0u8; (size * size * 4) as usize];

    let centre = (size as f32 - 1.0) / 2.0;
    let radius = centre - size as f32 / 32.0;
    let unit = size as f32 / 32.0;

    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 - centre;
            let dy = y as f32 - centre;
            let distance = (dx * dx + dy * dy).sqrt();
            if distance > radius {
                continue;
            }

            let in_triangle = |offset: f32| {
                let tx = dx - offset * unit;
                // Widens towards the right, so the point is on the left.
                tx > -7.0 * unit && tx < unit && dy.abs() <= (tx + 7.0 * unit) * 0.62
            };
            let marked = in_triangle(3.5) || in_triangle(-3.5);

            let index = ((y * size + x) * 4) as usize;
            let (r, g, b) = if marked { FOREGROUND } else { BACKGROUND };
            // Feather the outer edge so the circle does not look ragged.
            let alpha = ((radius - distance).clamp(0.0, 1.0) * 255.0) as u8;

            rgba[index] = r;
            rgba[index + 1] = g;
            rgba[index + 2] = b;
            rgba[index + 3] = alpha;
        }
    }

    rgba
}

/// Packing the mark into a Windows `.ico`.
///
/// Used by the `write_icon` example rather than by the application, which
/// draws the mark directly. The file it produces is committed, so that
/// building the installer needs nothing beyond the repository.
#[allow(
    dead_code,
    reason = "used by the write_icon example, not by the binary"
)]
pub mod ico {
    use super::draw;

    /// Sizes at or above this are stored as PNG rather than as a bitmap.
    ///
    /// Not a preference: Windows will not read a 256-pixel entry stored as a plain
    /// bitmap, and silently falls back to the next size down, which is how a
    /// large icon ends up looking like a blurry small one.
    const PNG_FROM: u32 = 64;

    /// Packs the mark, at several sizes, into a Windows `.ico`.
    pub fn to_ico(sizes: &[u32]) -> Vec<u8> {
        let images: Vec<(u32, Vec<u8>)> = sizes
            .iter()
            .map(|&size| {
                let data = if size >= PNG_FROM {
                    png(size)
                } else {
                    dib(size)
                };
                (size, data)
            })
            .collect();

        let mut out = Vec::new();
        // ICONDIR: reserved, type 1 (icon), count.
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&(images.len() as u16).to_le_bytes());

        // Directory entries come before any pixels, so offsets start past them.
        let mut offset = 6 + 16 * images.len() as u32;
        for (size, data) in &images {
            // 256 is stored as zero, which is the only size that does not fit.
            let dimension = if *size >= 256 { 0u8 } else { *size as u8 };
            out.push(dimension);
            out.push(dimension);
            out.push(0); // No colour palette.
            out.push(0); // Reserved.
            out.extend_from_slice(&1u16.to_le_bytes()); // Colour planes.
            out.extend_from_slice(&32u16.to_le_bytes()); // Bits per pixel.
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&offset.to_le_bytes());
            offset += data.len() as u32;
        }

        for (_, data) in &images {
            out.extend_from_slice(data);
        }
        out
    }

    /// One icon entry: a BITMAPINFOHEADER, the colour rows bottom-up, then the
    /// legacy transparency mask.
    fn dib(size: u32) -> Vec<u8> {
        let rgba = draw(size);
        let mut out = Vec::new();

        out.extend_from_slice(&40u32.to_le_bytes()); // Header size.
        out.extend_from_slice(&(size as i32).to_le_bytes());
        // Twice the height: the format expects the colour data and the mask
        // stacked, and describes them as one image.
        out.extend_from_slice(&(size as i32 * 2).to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes()); // Planes.
        out.extend_from_slice(&32u16.to_le_bytes()); // Bits per pixel.
        out.extend_from_slice(&0u32.to_le_bytes()); // Uncompressed.
        out.extend_from_slice(&(size * size * 4).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes()); // Pixels per metre, unused.
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes()); // Palette entries.
        out.extend_from_slice(&0u32.to_le_bytes());

        // Bottom-up, and BGRA rather than RGBA.
        for y in (0..size).rev() {
            for x in 0..size {
                let index = ((y * size + x) * 4) as usize;
                out.push(rgba[index + 2]);
                out.push(rgba[index + 1]);
                out.push(rgba[index]);
                out.push(rgba[index + 3]);
            }
        }

        // The mask is ignored when there is an alpha channel, but it has to be
        // there, one bit per pixel with rows padded to four bytes.
        let mask_row = size.div_ceil(32) * 4;
        out.extend(std::iter::repeat_n(0u8, (mask_row * size) as usize));

        out
    }

    /// The mark as a PNG.
    ///
    /// Written by hand rather than through an image crate, because the only thing
    /// needed is one uncompressed image and pulling in an encoder for it would
    /// cost more than the fifty lines below. The deflate stream uses stored
    /// blocks, which are valid and which every decoder reads.
    fn png(size: u32) -> Vec<u8> {
        let rgba = draw(size);

        // Each row is prefixed with its filter type, which is "none" throughout.
        let mut raw = Vec::with_capacity((size * (size * 4 + 1)) as usize);
        for y in 0..size {
            raw.push(0);
            let start = (y * size * 4) as usize;
            raw.extend_from_slice(&rgba[start..start + (size * 4) as usize]);
        }

        let mut out = Vec::new();
        out.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);

        let mut header = Vec::new();
        header.extend_from_slice(&size.to_be_bytes());
        header.extend_from_slice(&size.to_be_bytes());
        header.push(8); // Bits per channel.
        header.push(6); // Colour type: RGBA.
        header.extend_from_slice(&[0, 0, 0]); // Deflate, no filtering, no interlace.
        chunk(&mut out, b"IHDR", &header);

        chunk(&mut out, b"IDAT", &zlib_stored(&raw));
        chunk(&mut out, b"IEND", &[]);
        out
    }

    /// A PNG chunk: length, type, payload, checksum.
    fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(data);

        let mut crc_input = Vec::with_capacity(4 + data.len());
        crc_input.extend_from_slice(kind);
        crc_input.extend_from_slice(data);
        out.extend_from_slice(&crc32(&crc_input).to_be_bytes());
    }

    /// A zlib stream carrying `data` in stored (uncompressed) deflate blocks.
    fn zlib_stored(data: &[u8]) -> Vec<u8> {
        let mut out = vec![0x78, 0x01]; // Deflate, 32K window, fastest.

        // A stored block cannot describe more than 65535 bytes, so long data is
        // split, with only the last block marked final.
        let mut chunks = data.chunks(0xFFFF).peekable();
        while let Some(part) = chunks.next() {
            out.push(u8::from(chunks.peek().is_none()));
            out.extend_from_slice(&(part.len() as u16).to_le_bytes());
            out.extend_from_slice(&(!(part.len() as u16)).to_le_bytes());
            out.extend_from_slice(part);
        }

        out.extend_from_slice(&adler32(data).to_be_bytes());
        out
    }

    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for byte in data {
            crc ^= *byte as u32;
            for _ in 0..8 {
                // The reflected polynomial, which is the one PNG uses.
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    fn adler32(data: &[u8]) -> u32 {
        let (mut a, mut b) = (1u32, 0u32);
        for byte in data {
            a = (a + *byte as u32) % 65521;
            b = (b + a) % 65521;
        }
        (b << 16) | a
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_large_entry_is_a_png_and_a_small_one_is_not() {
            // Windows reads a 256-pixel entry only as a PNG, so this is the
            // difference between a crisp large icon and a blurry upscaled one.
            assert_eq!(
                &png(256)[..8],
                &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]
            );
            assert_eq!(
                u32::from_le_bytes(dib(32)[..4].try_into().unwrap()),
                40,
                "a small entry stays a bitmap, whose header is forty bytes"
            );
        }

        #[test]
        fn the_checksums_match_the_published_examples() {
            // Both are pinned to values from their specifications, since a wrong
            // checksum yields a file that some decoders accept and others reject.
            assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
            assert_eq!(adler32(b"Wikipedia"), 0x11E6_0398);
        }

        #[test]
        fn an_icon_declares_every_size_it_carries() {
            let sizes = [16u32, 32, 256];
            let ico = to_ico(&sizes);

            assert_eq!(u16::from_le_bytes([ico[4], ico[5]]), 3, "three entries");
            // 256 is written as zero, being the one size a byte cannot hold.
            assert_eq!(ico[6], 16);
            assert_eq!(ico[6 + 16], 32);
            assert_eq!(ico[6 + 32], 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mark_is_opaque_in_the_middle_and_clear_in_the_corner() {
        let size = 32;
        let rgba = draw(size);
        let centre = ((size / 2 * size + size / 2) * 4) as usize;
        assert_eq!(rgba[centre + 3], 255, "the middle should be solid");
        assert_eq!(rgba[3], 0, "the corner is outside the circle");
    }
}
