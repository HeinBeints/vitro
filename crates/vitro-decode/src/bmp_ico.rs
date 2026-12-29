//! Pure-Rust BMP, Windows DIB (`CF_DIB` / `CF_DIBV5`), and ICO/CUR decoders.
//!
//! Shared between Tier 1 file decoding (`.bmp`, `.ico`) and `Ctrl+V` Windows clipboard paste.

use vitro_core::{DecodedImage, ImageSourceFormat};

use crate::{tier1, DecodeError};

const BI_RGB: u32 = 0;
const BI_RLE8: u32 = 1;
const BI_RLE4: u32 = 2;
const BI_BITFIELDS: u32 = 3;
const BI_ALPHABITFIELDS: u32 = 6;

/// Decodes a standard `.bmp` file (14-byte `BITMAPFILEHEADER` + DIB header + pixel data).
pub fn decode_bmp(bytes: &[u8]) -> Result<DecodedImage, DecodeError> {
    if bytes.len() < 26 || &bytes[0..2] != b"BM" {
        return Err(DecodeError::CorruptData(
            "invalid BMP file signature".into(),
        ));
    }
    let pixel_offset = u32::from_le_bytes([bytes[10], bytes[11], bytes[12], bytes[13]]) as usize;
    let dib_slice = &bytes[14..];
    let rel_pixel_offset = pixel_offset.checked_sub(14);
    decode_dib_internal(dib_slice, rel_pixel_offset, ImageSourceFormat::Bmp, false)
}

/// Decodes a raw Windows Device Independent Bitmap (`CF_DIB` / `CF_DIBV5` without the 14-byte file header).
pub fn decode_dib(
    dib_bytes: &[u8],
    container: ImageSourceFormat,
) -> Result<DecodedImage, DecodeError> {
    decode_dib_internal(dib_bytes, None, container, false)
}

/// Decodes a Windows `.ico` or `.cur` file, selecting the highest-resolution / highest-bpp entry.
pub fn decode_ico(bytes: &[u8]) -> Result<DecodedImage, DecodeError> {
    if bytes.len() < 6 {
        return Err(DecodeError::CorruptData("ICO file too short".into()));
    }
    let reserved = u16::from_le_bytes([bytes[0], bytes[1]]);
    let ico_type = u16::from_le_bytes([bytes[2], bytes[3]]);
    let count = u16::from_le_bytes([bytes[4], bytes[5]]) as usize;
    if reserved != 0 || (ico_type != 1 && ico_type != 2) || count == 0 {
        return Err(DecodeError::CorruptData(
            "invalid ICO directory header".into(),
        ));
    }
    if bytes.len() < 6 + count * 16 {
        return Err(DecodeError::CorruptData("truncated ICO entry table".into()));
    }

    // Pick best entry: maximize pixel area, breaking ties by bits-per-pixel
    let mut best: Option<(u32, u16, usize, usize)> = None;
    for i in 0..count {
        let e = &bytes[6 + i * 16..6 + (i + 1) * 16];
        let w = if e[0] == 0 { 256u32 } else { e[0] as u32 };
        let h = if e[1] == 0 { 256u32 } else { e[1] as u32 };
        let bpp = u16::from_le_bytes([e[6], e[7]]);
        let data_size = u32::from_le_bytes([e[8], e[9], e[10], e[11]]) as usize;
        let data_offset = u32::from_le_bytes([e[12], e[13], e[14], e[15]]) as usize;

        if data_size == 0
            || data_offset
                .checked_add(data_size)
                .is_none_or(|end| end > bytes.len())
        {
            continue;
        }
        let score = (w * h, bpp);
        let replace = match best {
            None => true,
            Some((best_area, best_bpp, _, _)) => score > (best_area, best_bpp),
        };
        if replace {
            best = Some((w * h, bpp, data_offset, data_size));
        }
    }

    let (_, _, offset, size) =
        best.ok_or_else(|| DecodeError::CorruptData("ICO contains no valid image entries".into()))?;
    let entry_bytes = &bytes[offset..offset + size];

    // Vista+ ICO entries can directly embed a PNG payload
    if entry_bytes.len() >= 8 && &entry_bytes[0..8] == b"\x89PNG\r\n\x1a\n" {
        let mut img = tier1::decode_png(entry_bytes)?;
        img.container = ImageSourceFormat::Ico;
        return Ok(img);
    }

    // Legacy ICO entry: DIB header (with doubled height for XOR + AND mask)
    decode_dib_internal(entry_bytes, None, ImageSourceFormat::Ico, true)
}

fn decode_dib_internal(
    dib: &[u8],
    explicit_pixel_offset: Option<usize>,
    container: ImageSourceFormat,
    is_ico_entry: bool,
) -> Result<DecodedImage, DecodeError> {
    if dib.len() < 12 {
        return Err(DecodeError::CorruptData("DIB header too small".into()));
    }

    let header_size = read_u32_le(dib, 0) as usize;
    if header_size > dib.len() {
        return Err(DecodeError::CorruptData(format!(
            "DIB header size ({header_size}) exceeds buffer length ({})",
            dib.len()
        )));
    }

    // Support OS/2 BITMAPCOREHEADER (12 bytes) and Windows BITMAPINFOHEADER+ (>= 40 bytes)
    let (width, raw_height, bpp, compression, colors_used, masks_from_header) = if header_size == 12
    {
        let w = read_u16_le(dib, 4) as i32;
        let h = read_u16_le(dib, 6) as i32;
        let bits = read_u16_le(dib, 10);
        (w, h, bits, BI_RGB, 0u32, None)
    } else if header_size >= 40 {
        let w = read_i32_le(dib, 4);
        let h = read_i32_le(dib, 8);
        let bits = read_u16_le(dib, 14);
        let comp = read_u32_le(dib, 16);
        let used = read_u32_le(dib, 32);
        let masks = if header_size >= 56 {
            Some([
                read_u32_le(dib, 40),
                read_u32_le(dib, 44),
                read_u32_le(dib, 48),
                read_u32_le(dib, 52),
            ])
        } else if header_size >= 52 {
            Some([
                read_u32_le(dib, 40),
                read_u32_le(dib, 44),
                read_u32_le(dib, 48),
                0,
            ])
        } else {
            None
        };
        (w, h, bits, comp, used, masks)
    } else {
        return Err(DecodeError::UnsupportedFormat(format!(
            "unsupported DIB header size: {header_size}"
        )));
    };

    if width <= 0 || raw_height == 0 {
        return Err(DecodeError::CorruptData(
            "invalid BMP/DIB dimensions".into(),
        ));
    }

    let top_down = raw_height < 0;
    let abs_height = raw_height.unsigned_abs();
    let height = if is_ico_entry {
        (abs_height / 2).max(1)
    } else {
        abs_height
    };
    let width_u32 = width as u32;

    if width_u32 > 32768 || height > 32768 {
        return Err(DecodeError::CorruptData(
            "BMP/DIB dimensions exceed 32768px safety limit".into(),
        ));
    }

    // Parse optional trailing bitfield masks (only present after 40-byte header when BI_BITFIELDS)
    let mut cursor = header_size;
    let bitfield_masks = if let Some(m) = masks_from_header {
        if compression == BI_BITFIELDS || compression == BI_ALPHABITFIELDS || header_size >= 108 {
            Some(m)
        } else {
            None
        }
    } else if header_size == 40 && (compression == BI_BITFIELDS || compression == BI_ALPHABITFIELDS)
    {
        let mask_count = if compression == BI_ALPHABITFIELDS {
            4
        } else {
            3
        };
        if cursor + mask_count * 4 > dib.len() {
            return Err(DecodeError::CorruptData("truncated BMP bitfields".into()));
        }
        let r = read_u32_le(dib, cursor);
        let g = read_u32_le(dib, cursor + 4);
        let b = read_u32_le(dib, cursor + 8);
        let a = if mask_count == 4 {
            read_u32_le(dib, cursor + 12)
        } else {
            0
        };
        cursor += mask_count * 4;
        Some([r, g, b, a])
    } else {
        None
    };

    // Parse palette for indexed formats (1, 4, 8 bpp)
    let palette_entry_size = if header_size == 12 { 3usize } else { 4usize };
    let palette_count = if bpp <= 8 {
        if colors_used > 0 {
            (colors_used as usize).min(256)
        } else {
            1usize << (bpp as usize)
        }
    } else {
        colors_used as usize
    };

    let palette_bytes = palette_count.saturating_mul(palette_entry_size);
    let mut palette: Vec<[u8; 4]> = Vec::new();
    if bpp <= 8 {
        if cursor + palette_bytes > dib.len() {
            return Err(DecodeError::CorruptData(
                "truncated BMP color palette".into(),
            ));
        }
        palette.reserve(palette_count);
        for i in 0..palette_count {
            let p = cursor + i * palette_entry_size;
            palette.push([dib[p + 2], dib[p + 1], dib[p], 255]);
        }
    }
    cursor += palette_bytes;

    let pixel_start = explicit_pixel_offset.unwrap_or(cursor);
    if pixel_start > dib.len() {
        return Err(DecodeError::CorruptData(
            "BMP pixel offset outside file bounds".into(),
        ));
    }
    let pixel_data = &dib[pixel_start..];

    let w = width_u32 as usize;
    let h = height as usize;
    let mut rgba = vec![0u8; w * h * 4];
    let mut has_alpha = false;

    match compression {
        BI_RLE8 if bpp == 8 => {
            decode_rle8(pixel_data, w, h, &palette, top_down, &mut rgba)?;
        }
        BI_RLE4 if bpp == 4 => {
            decode_rle4(pixel_data, w, h, &palette, top_down, &mut rgba)?;
        }
        BI_RGB | BI_BITFIELDS | BI_ALPHABITFIELDS => {
            let row_stride = ((w * (bpp as usize)).div_ceil(32)) * 4;
            if pixel_data.len() < row_stride.saturating_mul(h) {
                return Err(DecodeError::CorruptData(
                    "truncated BMP/DIB pixel surface".into(),
                ));
            }

            let mut any_nonzero_alpha = false;
            let mut any_non255_alpha = false;

            for y in 0..h {
                let dst_y = if top_down { y } else { h - 1 - y };
                let src_row = &pixel_data[y * row_stride..(y + 1) * row_stride];
                let dst_row = &mut rgba[dst_y * w * 4..(dst_y + 1) * w * 4];

                match bpp {
                    32 => {
                        if let Some([rm, gm, bm, am]) = bitfield_masks {
                            let use_alpha_mask = am != 0;
                            for x in 0..w {
                                let v = read_u32_le(src_row, x * 4);
                                let r = extract_masked_u8(v, rm);
                                let g = extract_masked_u8(v, gm);
                                let b = extract_masked_u8(v, bm);
                                let a = if use_alpha_mask {
                                    extract_masked_u8(v, am)
                                } else {
                                    255
                                };
                                if a != 0 {
                                    any_nonzero_alpha = true;
                                }
                                if a != 255 {
                                    any_non255_alpha = true;
                                }
                                dst_row[x * 4..x * 4 + 4].copy_from_slice(&[r, g, b, a]);
                            }
                        } else {
                            for x in 0..w {
                                let b = src_row[x * 4];
                                let g = src_row[x * 4 + 1];
                                let r = src_row[x * 4 + 2];
                                let a = src_row[x * 4 + 3];
                                if a != 0 {
                                    any_nonzero_alpha = true;
                                }
                                if a != 255 {
                                    any_non255_alpha = true;
                                }
                                dst_row[x * 4..x * 4 + 4].copy_from_slice(&[r, g, b, a]);
                            }
                        }
                    }
                    24 => {
                        for x in 0..w {
                            let b = src_row[x * 3];
                            let g = src_row[x * 3 + 1];
                            let r = src_row[x * 3 + 2];
                            dst_row[x * 4..x * 4 + 4].copy_from_slice(&[r, g, b, 255]);
                        }
                    }
                    16 => {
                        let [rm, gm, bm, am] =
                            bitfield_masks.unwrap_or([0x7C00, 0x03E0, 0x001F, 0]);
                        for x in 0..w {
                            let v = read_u16_le(src_row, x * 2) as u32;
                            let r = extract_masked_u8(v, rm);
                            let g = extract_masked_u8(v, gm);
                            let b = extract_masked_u8(v, bm);
                            let a = if am != 0 {
                                extract_masked_u8(v, am)
                            } else {
                                255
                            };
                            if a != 0 {
                                any_nonzero_alpha = true;
                            }
                            if a != 255 {
                                any_non255_alpha = true;
                            }
                            dst_row[x * 4..x * 4 + 4].copy_from_slice(&[r, g, b, a]);
                        }
                    }
                    8 => {
                        for x in 0..w {
                            let idx = src_row[x] as usize;
                            let c = palette.get(idx).copied().unwrap_or([0, 0, 0, 255]);
                            dst_row[x * 4..x * 4 + 4].copy_from_slice(&c);
                        }
                    }
                    4 => {
                        for x in 0..w {
                            let byte = src_row[x / 2];
                            let idx = if x % 2 == 0 { byte >> 4 } else { byte & 0x0F } as usize;
                            let c = palette.get(idx).copied().unwrap_or([0, 0, 0, 255]);
                            dst_row[x * 4..x * 4 + 4].copy_from_slice(&c);
                        }
                    }
                    1 => {
                        for x in 0..w {
                            let byte = src_row[x / 8];
                            let bit = (byte >> (7 - (x % 8))) & 1;
                            let c = palette.get(bit as usize).copied().unwrap_or([0, 0, 0, 255]);
                            dst_row[x * 4..x * 4 + 4].copy_from_slice(&c);
                        }
                    }
                    _ => {
                        return Err(DecodeError::UnsupportedFormat(format!(
                            "unsupported BMP bit depth: {bpp}"
                        )));
                    }
                }
            }

            // Windows 32-bit BI_RGB BMPs/CF_DIB screenshots often set alpha byte to 0 everywhere
            // when no alpha channel is actually present. Treat all-zero alpha as opaque 255
            // unless an explicit non-zero alpha mask was declared in BITMAPV4/V5HEADER.
            if bpp == 32 {
                let explicit_alpha_mask = bitfield_masks.is_some_and(|m| m[3] != 0);
                if !any_nonzero_alpha && !explicit_alpha_mask && !is_ico_entry {
                    for px in rgba.as_chunks_mut::<4>().0 {
                        px[3] = 255;
                    }
                    has_alpha = false;
                } else {
                    has_alpha = any_non255_alpha;
                }
            } else if bpp == 16 && bitfield_masks.is_some_and(|m| m[3] != 0) {
                has_alpha = any_non255_alpha;
            }

            // For ICO entries (< 32bpp or 32bpp with all-zero alpha), apply trailing 1-bit AND mask
            if is_ico_entry && (bpp < 32 || !any_nonzero_alpha) {
                let xor_bytes = row_stride * h;
                let and_stride = w.div_ceil(32) * 4;
                if let Some(and_mask) = pixel_data.get(xor_bytes..xor_bytes + and_stride * h) {
                    for y in 0..h {
                        let dst_y = if top_down { y } else { h - 1 - y };
                        let mask_row = &and_mask[y * and_stride..(y + 1) * and_stride];
                        for x in 0..w {
                            let is_transparent = ((mask_row[x / 8] >> (7 - (x % 8))) & 1) != 0;
                            let idx = (dst_y * w + x) * 4;
                            if is_transparent {
                                rgba[idx + 3] = 0;
                                has_alpha = true;
                            } else if bpp == 32 && !any_nonzero_alpha {
                                rgba[idx + 3] = 255;
                            }
                        }
                    }
                }
            }
        }
        other => {
            return Err(DecodeError::UnsupportedFormat(format!(
                "unsupported BMP compression mode: {other}"
            )));
        }
    }

    Ok(DecodedImage::from_rgba8(
        width_u32, height, rgba, container, has_alpha,
    ))
}

fn decode_rle8(
    data: &[u8],
    w: usize,
    h: usize,
    palette: &[[u8; 4]],
    top_down: bool,
    rgba: &mut [u8],
) -> Result<(), DecodeError> {
    let mut i = 0usize;
    let mut x = 0usize;
    let mut y = 0usize;

    while i + 1 < data.len() && y < h {
        let count = data[i];
        let val = data[i + 1];
        i += 2;

        if count > 0 {
            let color = palette.get(val as usize).copied().unwrap_or([0, 0, 0, 255]);
            let dst_y = if top_down { y } else { h - 1 - y };
            for _ in 0..count {
                if x < w {
                    let off = (dst_y * w + x) * 4;
                    rgba[off..off + 4].copy_from_slice(&color);
                    x += 1;
                }
            }
        } else {
            match val {
                0 => {
                    // End of line
                    x = 0;
                    y += 1;
                }
                1 => break, // End of bitmap
                2 => {
                    // Delta
                    if i + 1 >= data.len() {
                        break;
                    }
                    x = x.saturating_add(data[i] as usize);
                    y = y.saturating_add(data[i + 1] as usize);
                    i += 2;
                }
                n => {
                    let run = n as usize;
                    if i + run > data.len() {
                        return Err(DecodeError::CorruptData("truncated BMP RLE8 run".into()));
                    }
                    let dst_y = if top_down { y } else { h - 1 - y };
                    for &idx in &data[i..i + run] {
                        if x < w {
                            let color =
                                palette.get(idx as usize).copied().unwrap_or([0, 0, 0, 255]);
                            let off = (dst_y * w + x) * 4;
                            rgba[off..off + 4].copy_from_slice(&color);
                            x += 1;
                        }
                    }
                    i += run + (run & 1); // Word-aligned
                }
            }
        }
    }
    Ok(())
}

fn decode_rle4(
    data: &[u8],
    w: usize,
    h: usize,
    palette: &[[u8; 4]],
    top_down: bool,
    rgba: &mut [u8],
) -> Result<(), DecodeError> {
    let mut i = 0usize;
    let mut x = 0usize;
    let mut y = 0usize;

    while i + 1 < data.len() && y < h {
        let count = data[i];
        let val = data[i + 1];
        i += 2;

        if count > 0 {
            let c0 = palette
                .get((val >> 4) as usize)
                .copied()
                .unwrap_or([0, 0, 0, 255]);
            let c1 = palette
                .get((val & 0x0F) as usize)
                .copied()
                .unwrap_or([0, 0, 0, 255]);
            let dst_y = if top_down { y } else { h - 1 - y };
            for k in 0..count as usize {
                if x < w {
                    let off = (dst_y * w + x) * 4;
                    rgba[off..off + 4].copy_from_slice(if k % 2 == 0 { &c0 } else { &c1 });
                    x += 1;
                }
            }
        } else {
            match val {
                0 => {
                    x = 0;
                    y += 1;
                }
                1 => break,
                2 => {
                    if i + 1 >= data.len() {
                        break;
                    }
                    x = x.saturating_add(data[i] as usize);
                    y = y.saturating_add(data[i + 1] as usize);
                    i += 2;
                }
                n => {
                    let pixels = n as usize;
                    let byte_count = pixels.div_ceil(2);
                    if i + byte_count > data.len() {
                        return Err(DecodeError::CorruptData("truncated BMP RLE4 run".into()));
                    }
                    let dst_y = if top_down { y } else { h - 1 - y };
                    for k in 0..pixels {
                        if x < w {
                            let b = data[i + k / 2];
                            let idx = if k % 2 == 0 { b >> 4 } else { b & 0x0F } as usize;
                            let c = palette.get(idx).copied().unwrap_or([0, 0, 0, 255]);
                            let off = (dst_y * w + x) * 4;
                            rgba[off..off + 4].copy_from_slice(&c);
                            x += 1;
                        }
                    }
                    i += byte_count + (byte_count & 1);
                }
            }
        }
    }
    Ok(())
}

#[inline]
fn extract_masked_u8(val: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let max_val = mask >> shift;
    if max_val == 0 {
        return 0;
    }
    let raw = (val & mask) >> shift;
    ((raw as u64 * 255 + (max_val as u64 / 2)) / (max_val as u64)) as u8
}

#[inline]
fn read_u16_le(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([buf[off], buf[off + 1]])
}

#[inline]
fn read_u32_le(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

#[inline]
fn read_i32_le(buf: &[u8], off: usize) -> i32 {
    i32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}
