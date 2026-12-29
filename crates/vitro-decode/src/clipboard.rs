//! Windows clipboard image bytes decoder (`Ctrl+V` instant open).
//!
//! Supports both encoded image clipboard formats (`PNG`, `BMP`, `JPEG`, `WebP`, `GIF`, etc.)
//! and raw Windows `CF_DIB` (`BITMAPINFOHEADER`) / `CF_DIBV5` (`BITMAPV5HEADER`) payloads.

use vitro_core::{DecodedImage, ImageSourceFormat};

use crate::bmp_ico;
use crate::sniff::sniff_format;
use crate::{DecodeError, HybridDecoder, ImageDecoder};

/// Decodes raw bytes pasted from the Windows clipboard (`PNG`, `CF_DIB`, `CF_DIBV5`, or any
/// supported image container) into a GPU-ready [`DecodedImage`].
pub fn decode_clipboard_bytes(bytes: &[u8]) -> Result<DecodedImage, DecodeError> {
    let _span = vitro_trace::span("decode", "clipboard_bytes");

    if bytes.is_empty() {
        return Err(DecodeError::CorruptData(
            "clipboard image buffer is empty".into(),
        ));
    }

    // 1. Check standard encoded image signatures first (PNG, JPEG, BMP, WebP, GIF, etc.)
    let sniffed = sniff_format(bytes, None);
    if !matches!(sniffed, ImageSourceFormat::Unknown | ImageSourceFormat::Tga) {
        let mut img = HybridDecoder::new().decode_bytes(bytes, sniffed, false)?;
        img.container = ImageSourceFormat::Clipboard;
        return Ok(img);
    }

    // 2. Check raw Windows CF_DIB / CF_DIBV5 (starts directly with biSize/bV5Size header)
    if looks_like_raw_dib(bytes) {
        return bmp_ico::decode_dib(bytes, ImageSourceFormat::Clipboard);
    }

    // 3. Last-chance decode attempt via full hybrid decoder (e.g. TGA or WIC-supported clipboard blob)
    let mut img = HybridDecoder::new().decode_bytes(bytes, sniffed, false)?;
    img.container = ImageSourceFormat::Clipboard;
    Ok(img)
}

fn looks_like_raw_dib(bytes: &[u8]) -> bool {
    if bytes.len() < 40 {
        return false;
    }
    let header_size = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    // Known Windows/OS2 DIB header sizes: BITMAPCOREHEADER (12), BITMAPINFOHEADER (40),
    // BITMAPV2INFOHEADER (52), BITMAPV3INFOHEADER (56), BITMAPV4HEADER (108), BITMAPV5HEADER (124)
    matches!(header_size, 12 | 40 | 52 | 56 | 108 | 124) && (header_size as usize) <= bytes.len()
}
