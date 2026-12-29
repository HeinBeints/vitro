//! Zero-allocation JPEG EXIF orientation scanner, fast embedded thumbnail extractor,
//! and RGBA8 orientation transforms.
//!
//! Keeps Phase 0 JPEG decode completely free of `kamadak-exif` overhead while still
//! honoring EXIF Orientation tags (`1..=8`) and enabling instant thumbnail previews.

/// Fast zero-allocation scan for EXIF orientation (`0x0112`, values `1..=8`) inside a JPEG.
///
/// Returns `1` (normal orientation) when absent or malformed.
pub fn parse_jpeg_exif_orientation(bytes: &[u8]) -> u16 {
    let Some(tiff) = find_jpeg_exif_tiff_slice(bytes) else {
        return 1;
    };
    parse_tiff_orientation(tiff).unwrap_or(1)
}

/// Extracts an embedded JPEG thumbnail slice from a JPEG's EXIF APP1 IFD1 if present.
///
/// Used as an ultra-fast (<0.5 ms) preview fallback during rapid scrubbing over huge JPEGs.
pub fn extract_jpeg_exif_thumbnail(bytes: &[u8]) -> Option<&[u8]> {
    let tiff = find_jpeg_exif_tiff_slice(bytes)?;
    let (little_endian, ifd0_off) = parse_tiff_header(tiff)?;
    let ifd1_off = find_next_ifd_offset(tiff, ifd0_off, little_endian)?;
    if ifd1_off == 0 || ifd1_off + 2 > tiff.len() {
        return None;
    }

    let count = read_u16(tiff, ifd1_off, little_endian)? as usize;
    let mut thumb_offset: Option<usize> = None;
    let mut thumb_len: Option<usize> = None;

    for i in 0..count {
        let entry = ifd1_off + 2 + i * 12;
        if entry + 12 > tiff.len() {
            break;
        }
        let tag = read_u16(tiff, entry, little_endian)?;
        let field_type = read_u16(tiff, entry + 2, little_endian)?;
        let val_count = read_u32(tiff, entry + 4, little_endian)?;
        if val_count != 1 {
            continue;
        }
        let val = match field_type {
            3 => read_u16(tiff, entry + 8, little_endian)? as usize,
            4 => read_u32(tiff, entry + 8, little_endian)? as usize,
            _ => continue,
        };
        match tag {
            0x0201 => thumb_offset = Some(val), // JPEGInterchangeFormat
            0x0202 => thumb_len = Some(val),    // JPEGInterchangeFormatLength
            _ => {}
        }
    }

    let off = thumb_offset?;
    let len = thumb_len?;
    if len < 64 || off.checked_add(len)? > tiff.len() {
        return None;
    }
    let slice = &tiff[off..off + len];
    if slice.len() >= 3 && slice[0] == 0xFF && slice[1] == 0xD8 && slice[2] == 0xFF {
        Some(slice)
    } else {
        None
    }
}

/// Applies EXIF orientation (`1..=8`) to a tightly-packed `RGBA8` buffer.
///
/// Orientation `1` (or invalid values) returns the input buffer untouched with zero allocation.
pub fn apply_orientation_rgba8(
    width: u32,
    height: u32,
    pixels: Vec<u8>,
    orientation: u16,
) -> (u32, u32, Vec<u8>) {
    if orientation <= 1 || orientation > 8 || width == 0 || height == 0 {
        return (width, height, pixels);
    }

    let w = width as usize;
    let h = height as usize;
    let expected = w.saturating_mul(h).saturating_mul(4);
    if pixels.len() < expected {
        return (width, height, pixels);
    }

    let (out_w, out_h) = match orientation {
        5..=8 => (h, w),
        _ => (w, h),
    };
    let mut out = vec![0u8; out_w * out_h * 4];

    for y in 0..h {
        let src_row = y * w;
        for x in 0..w {
            let (dx, dy) = match orientation {
                2 => (w - 1 - x, y),         // Flip horizontal
                3 => (w - 1 - x, h - 1 - y), // Rotate 180
                4 => (x, h - 1 - y),         // Flip vertical
                5 => (y, x),                 // Transpose
                6 => (h - 1 - y, x),         // Rotate 90 CW
                7 => (h - 1 - y, w - 1 - x), // Transverse
                8 => (y, w - 1 - x),         // Rotate 270 CW (90 CCW)
                _ => (x, y),
            };
            let src_idx = (src_row + x) * 4;
            let dst_idx = (dy * out_w + dx) * 4;
            out[dst_idx..dst_idx + 4].copy_from_slice(&pixels[src_idx..src_idx + 4]);
        }
    }

    (out_w as u32, out_h as u32, out)
}

fn find_jpeg_exif_tiff_slice(bytes: &[u8]) -> Option<&[u8]> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return None;
    }
    let mut pos = 2usize;
    let limit = bytes.len().min(256 * 1024);

    while pos + 4 <= limit {
        // Skip fill bytes
        while pos < limit && bytes[pos] != 0xFF {
            pos += 1;
        }
        while pos < limit && bytes[pos] == 0xFF {
            pos += 1;
        }
        if pos >= limit {
            break;
        }
        let marker = bytes[pos];
        pos += 1;

        // Start of Scan (0xDA) or EOI (0xD9) means headers are over
        if marker == 0xDA || marker == 0xD9 {
            break;
        }
        // Standalone markers (RST0..RST7, TEM) have no length
        if matches!(marker, 0x01 | 0xD0..=0xD8) {
            continue;
        }
        if pos + 2 > bytes.len() {
            break;
        }
        let seg_len = u16::from_be_bytes([bytes[pos], bytes[pos + 1]]) as usize;
        if seg_len < 2 || pos + seg_len > bytes.len() {
            break;
        }
        let payload = &bytes[pos + 2..pos + seg_len];
        if marker == 0xE1 && payload.len() >= 14 && &payload[0..6] == b"Exif\0\0" {
            return Some(&payload[6..]);
        }
        pos += seg_len;
    }

    None
}

fn parse_tiff_header(tiff: &[u8]) -> Option<(bool, usize)> {
    if tiff.len() < 8 {
        return None;
    }
    let little_endian = match &tiff[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let magic = read_u16(tiff, 2, little_endian)?;
    if magic != 42 {
        return None;
    }
    let ifd0_off = read_u32(tiff, 4, little_endian)? as usize;
    if ifd0_off + 2 > tiff.len() {
        return None;
    }
    Some((little_endian, ifd0_off))
}

fn parse_tiff_orientation(tiff: &[u8]) -> Option<u16> {
    let (little_endian, ifd0_off) = parse_tiff_header(tiff)?;
    let count = read_u16(tiff, ifd0_off, little_endian)? as usize;
    for i in 0..count {
        let entry = ifd0_off + 2 + i * 12;
        if entry + 12 > tiff.len() {
            break;
        }
        let tag = read_u16(tiff, entry, little_endian)?;
        if tag == 0x0112 {
            let orient = read_u16(tiff, entry + 8, little_endian)?;
            if (1..=8).contains(&orient) {
                return Some(orient);
            }
            return Some(1);
        }
    }
    None
}

fn find_next_ifd_offset(tiff: &[u8], ifd_off: usize, little_endian: bool) -> Option<usize> {
    let count = read_u16(tiff, ifd_off, little_endian)? as usize;
    let next_ptr = ifd_off + 2 + count * 12;
    read_u32(tiff, next_ptr, little_endian).map(|v| v as usize)
}

#[inline]
fn read_u16(buf: &[u8], off: usize, little_endian: bool) -> Option<u16> {
    let s = buf.get(off..off + 2)?;
    Some(if little_endian {
        u16::from_le_bytes([s[0], s[1]])
    } else {
        u16::from_be_bytes([s[0], s[1]])
    })
}

#[inline]
fn read_u32(buf: &[u8], off: usize, little_endian: bool) -> Option<u32> {
    let s = buf.get(off..off + 4)?;
    Some(if little_endian {
        u32::from_le_bytes([s[0], s[1], s[2], s[3]])
    } else {
        u32::from_be_bytes([s[0], s[1], s[2], s[3]])
    })
}
