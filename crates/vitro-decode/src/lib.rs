//! Hybrid pure-Rust SIMD + lazy Windows Imaging Component (WIC) + direct BC1–BC7/EXR/KTX2
//! image decoding, lazy EXIF parsing, CPU single-block pixel probing, clipboard DIB decoding,
//! and predictive directional ring-buffer prefetching for Vitro.

pub mod bmp_ico;
pub mod clipboard;
pub mod exif;
pub mod export;
pub mod float16;
pub mod orient;
pub mod prefetch;
pub mod probe;
pub mod reader;
pub mod sniff;
pub mod tier1;
pub mod tier2_wic;
pub mod tier3;

use std::path::{Path, PathBuf};

use thiserror::Error;
use vitro_core::{DecodePriority, DecodedImage, ExifSummary, ImageSourceFormat};

pub use clipboard::decode_clipboard_bytes;
pub use exif::{load_exif_from_bytes, load_exif_from_path};
pub use export::{
    decoded_to_rgba8, export_jpeg, export_png, export_webp, rotate_decoded_cw90,
    transform_decoded_view, ViewTransform,
};
pub use float16::f32_to_f16;
pub use prefetch::{
    compute_prefetch_window, DecodePool, DecodePoolEvent, PrefetchConfig, PrefetchDirection,
    DEFAULT_CACHE_BUDGET_BYTES, DEFAULT_PREFETCH_WINDOW,
};
pub use probe::{probe_pixel, probe_pixel_mip0};
pub use reader::FileBuffer;
pub use sniff::sniff_format;

#[derive(Debug, Error)]
pub enum DecodeError {
    #[error("I/O error reading image: {0}")]
    Io(#[from] std::io::Error),
    #[error("unsupported or unrecognized image format: {0}")]
    UnsupportedFormat(String),
    #[error("corrupt or invalid image data: {0}")]
    CorruptData(String),
    #[error("decode canceled because a newer navigation generation superseded it")]
    Canceled,
    #[error("decoder backend error: {0}")]
    Backend(String),
}

/// Request queued to the background decode worker pool.
#[derive(Debug, Clone)]
pub struct DecodeRequest {
    pub path: PathBuf,
    pub generation: u64,
    pub priority: DecodePriority,
    pub load_exif: bool,
}

/// Trait defining the clean decoding boundary between `vitro-decode` and `vitro-app`.
pub trait ImageDecoder: Send + Sync {
    /// Decodes an image file from disk (preferring memory-mapped zero-copy I/O).
    fn decode_file(&self, path: &Path, load_exif: bool) -> Result<DecodedImage, DecodeError>;

    /// Decodes an in-memory image buffer (e.g., clipboard PNG/DIB bytes or tests).
    fn decode_bytes(
        &self,
        bytes: &[u8],
        hint: ImageSourceFormat,
        load_exif: bool,
    ) -> Result<DecodedImage, DecodeError>;

    /// Lazily parses EXIF metadata without re-decoding image pixels (Phase 2 Inspector).
    fn load_exif(&self, path: &Path) -> Result<Option<ExifSummary>, DecodeError>;
}

/// Vitro's 3-Tier zero-C-toolchain hybrid image decoder:
/// - **Tier 1 (Pure-Rust SIMD):** JPEG, PNG (8/16-bit + color chunks), GIF, WebP, BMP, ICO
/// - **Tier 2 (Lazy Windows WIC):** HEIC, AVIF, TIFF, Camera RAW, JPEG XR (+ ICC color contexts)
/// - **Tier 3 (Lazy Option 2 Pro Textures):** EXR, HDR, TGA, DDS (direct BC1–BC7 mip pass-through), KTX2
#[derive(Debug, Default, Clone, Copy)]
pub struct HybridDecoder;

impl HybridDecoder {
    #[inline]
    pub const fn new() -> Self {
        Self
    }

    fn dispatch_bytes(
        &self,
        bytes: &[u8],
        format: ImageSourceFormat,
        path_for_wic_fallback: Option<&Path>,
        load_exif: bool,
    ) -> Result<DecodedImage, DecodeError> {
        let primary = match format {
            // Tier 1: Pure-Rust SIMD fast path (0 ms COM startup cost)
            ImageSourceFormat::Jpeg => tier1::decode_jpeg(bytes),
            ImageSourceFormat::Png => tier1::decode_png(bytes),
            ImageSourceFormat::Gif => tier1::decode_gif(bytes),
            ImageSourceFormat::WebP => tier1::decode_webp(bytes),
            ImageSourceFormat::Bmp => tier1::decode_bmp(bytes),
            ImageSourceFormat::Ico => tier1::decode_ico(bytes),

            // Tier 3: Lazy Option 2 game-dev & HDR texture decoders
            ImageSourceFormat::Exr => tier3::decode_exr(bytes),
            ImageSourceFormat::Hdr => tier3::decode_hdr(bytes),
            ImageSourceFormat::Tga => tier3::decode_tga(bytes),
            ImageSourceFormat::Dds => tier3::decode_dds(bytes),
            ImageSourceFormat::Ktx2 => tier3::decode_ktx2(bytes),

            // Tier 2: Lazy Windows Imaging Component (WIC) OS codecs
            ImageSourceFormat::Heic
            | ImageSourceFormat::Avif
            | ImageSourceFormat::Tiff
            | ImageSourceFormat::Raw
            | ImageSourceFormat::Jxr => decode_tier2_wic(bytes, format, path_for_wic_fallback),

            ImageSourceFormat::Clipboard => clipboard::decode_clipboard_bytes(bytes),

            ImageSourceFormat::Unknown => {
                // Attempt WIC as final fallback for OS-installed codecs before failing
                decode_tier2_wic(bytes, ImageSourceFormat::Unknown, path_for_wic_fallback).map_err(
                    |_| {
                        DecodeError::UnsupportedFormat(
                            "unrecognized image signature and no matching codec".into(),
                        )
                    },
                )
            }
        };

        // If a Tier 1 decoder fails on an exotic variant (e.g. arithmetic JPEG or rare BMP),
        // gracefully attempt Tier 2 WIC fallback on Windows before surfacing the error.
        let mut decoded = match primary {
            Ok(img) => img,
            Err(primary_err) if should_fallback_to_wic(format) => {
                match decode_tier2_wic(bytes, format, path_for_wic_fallback) {
                    Ok(img) => img,
                    Err(_) => return Err(primary_err),
                }
            }
            Err(err) => return Err(err),
        };

        decoded.file_size_bytes = bytes.len() as u64;
        if load_exif {
            if let Ok(Some(summary)) = exif::load_exif_from_bytes(bytes) {
                decoded.exif = Some(summary);
            }
        }

        Ok(decoded)
    }
}

impl ImageDecoder for HybridDecoder {
    fn decode_file(&self, path: &Path, load_exif: bool) -> Result<DecodedImage, DecodeError> {
        let _span = vitro_trace::span("decode", "hybrid_decode_file");
        let (buf, file_size) = FileBuffer::open(path)?;
        let format = sniff_format(&buf, Some(path));
        let mut img = self.dispatch_bytes(&buf, format, Some(path), load_exif)?;
        img.file_size_bytes = file_size;
        img.source_path = Some(path.to_path_buf());
        Ok(img)
    }

    fn decode_bytes(
        &self,
        bytes: &[u8],
        hint: ImageSourceFormat,
        load_exif: bool,
    ) -> Result<DecodedImage, DecodeError> {
        let _span = vitro_trace::span("decode", "hybrid_decode_bytes");
        if bytes.is_empty() {
            return Err(DecodeError::CorruptData("image buffer is empty".into()));
        }
        let sniffed = sniff_format(bytes, None);
        let format = if sniffed != ImageSourceFormat::Unknown {
            sniffed
        } else {
            hint
        };
        self.dispatch_bytes(bytes, format, None, load_exif)
    }

    fn load_exif(&self, path: &Path) -> Result<Option<ExifSummary>, DecodeError> {
        exif::load_exif_from_path(path)
    }
}

/// Fast-path EXIF embedded JPEG thumbnail extraction for rapid scrubbing over large JPEGs.
///
/// Reads only the leading header bytes (up to 256 KiB) and decodes the embedded thumbnail
/// with `is_preview = true` if present.
pub fn extract_fast_preview(path: &Path) -> Option<DecodedImage> {
    use std::io::Read;

    let mut file = std::fs::File::open(path).ok()?;
    let mut header = vec![0u8; 256 * 1024];
    let n = file.read(&mut header).ok()?;
    header.truncate(n);

    if sniff_format(&header, Some(path)) != ImageSourceFormat::Jpeg {
        return None;
    }

    let thumb_slice = orient::extract_jpeg_exif_thumbnail(&header)?;
    let orientation = orient::parse_jpeg_exif_orientation(&header);

    let mut img = tier1::decode_jpeg(thumb_slice).ok()?;
    // Apply primary image orientation if thumbnail itself lacked an orientation tag
    if orientation > 1 {
        let thumb_orient = orient::parse_jpeg_exif_orientation(thumb_slice);
        if thumb_orient == 1 {
            if let Some(mip0) = img.mips.first_mut() {
                let data = std::mem::take(&mut mip0.data);
                let (nw, nh, rotated) =
                    orient::apply_orientation_rgba8(img.width, img.height, data, orientation);
                img.width = nw;
                img.height = nh;
                mip0.width = nw;
                mip0.height = nh;
                mip0.row_pitch = img.format.row_pitch(nw);
                mip0.data = rotated;
            }
        }
    }
    img.is_preview = true;
    Some(img)
}

fn should_fallback_to_wic(format: ImageSourceFormat) -> bool {
    matches!(
        format,
        ImageSourceFormat::Jpeg
            | ImageSourceFormat::Png
            | ImageSourceFormat::Bmp
            | ImageSourceFormat::Ico
            | ImageSourceFormat::Gif
            | ImageSourceFormat::WebP
    )
}

fn decode_tier2_wic(
    bytes: &[u8],
    format: ImageSourceFormat,
    path: Option<&Path>,
) -> Result<DecodedImage, DecodeError> {
    match tier2_wic::decode_wic_bytes(bytes, format) {
        Ok(img) => Ok(img),
        Err(stream_err) => {
            if let Some(p) = path {
                tier2_wic::decode_wic_file(p, format).map_err(|_| stream_err)
            } else {
                Err(stream_err)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vitro_core::f16_to_f32;

    #[test]
    fn magic_byte_sniffing_detects_all_tiers() {
        assert_eq!(
            sniff_format(b"\x89PNG\r\n\x1a\nxxxx", None),
            ImageSourceFormat::Png
        );
        assert_eq!(
            sniff_format(&[0xFF, 0xD8, 0xFF, 0xE0], None),
            ImageSourceFormat::Jpeg
        );
        assert_eq!(
            sniff_format(b"RIFF1234WEBPVP8 ", None),
            ImageSourceFormat::WebP
        );
        assert_eq!(
            sniff_format(b"GIF89a\x01\x00\x01\x00", None),
            ImageSourceFormat::Gif
        );
        assert_eq!(
            sniff_format(b"DDS \x7c\x00\x00\x00", None),
            ImageSourceFormat::Dds
        );
        assert_eq!(
            sniff_format(&[0x76, 0x2F, 0x31, 0x01], None),
            ImageSourceFormat::Exr
        );
        assert_eq!(
            sniff_format(
                &[0xAB, 0x4B, 0x54, 0x58, 0x20, 0x32, 0x30, 0xBB, 0x0D, 0x0A, 0x1A, 0x0A],
                None
            ),
            ImageSourceFormat::Ktx2
        );
        assert_eq!(sniff_format(b"#?RADIANCE\n", None), ImageSourceFormat::Hdr);
        assert_eq!(
            sniff_format(b"BM\x36\x00\x00\x00", None),
            ImageSourceFormat::Bmp
        );
        assert_eq!(
            sniff_format(b"II\x2A\x00\x08\x00", None),
            ImageSourceFormat::Tiff
        );
        assert_eq!(
            sniff_format(b"\x00\x00\x00\x18ftypavif\x00\x00\x00\x00mif1avif", None),
            ImageSourceFormat::Avif
        );
        assert_eq!(
            sniff_format(b"\x00\x00\x00\x18ftypheic\x00\x00\x00\x00mif1heic", None),
            ImageSourceFormat::Heic
        );
        assert_eq!(
            sniff_format(&[0x49, 0x49, 0xBC, 0x01], None),
            ImageSourceFormat::Jxr
        );
    }

    #[test]
    fn f32_f16_roundtrip_normal_subnormal_and_hdr() {
        for v in [0.0f32, -0.0, 0.25, 0.5, 1.0, 2.0, 3.5, 16.0, 1024.0, -4.25] {
            let bits = f32_to_f16(v);
            let back = f16_to_f32(bits);
            assert!((back - v).abs() <= v.abs() * 1e-3 + 1e-4, "{v} -> {back}");
        }
        assert!(f16_to_f32(f32_to_f16(f32::INFINITY)).is_infinite());
        assert!(f16_to_f32(f32_to_f16(f32::NAN)).is_nan());
    }

    #[test]
    fn orientation_transforms_cover_all_8_exif_cases() {
        // 2x1 image: [Red, Blue]
        let src = vec![255, 0, 0, 255, 0, 0, 255, 255];
        let (w1, h1, p1) = orient::apply_orientation_rgba8(2, 1, src.clone(), 1);
        assert_eq!((w1, h1, p1), (2, 1, src.clone()));

        let (w2, h2, p2) = orient::apply_orientation_rgba8(2, 1, src.clone(), 2);
        assert_eq!((w2, h2), (2, 1));
        assert_eq!(&p2[0..4], &[0, 0, 255, 255]); // flipped horizontally

        let (w6, h6, p6) = orient::apply_orientation_rgba8(2, 1, src.clone(), 6);
        assert_eq!((w6, h6), (1, 2));
        assert_eq!(&p6[0..4], &[255, 0, 0, 255]); // Red at top
        assert_eq!(&p6[4..8], &[0, 0, 255, 255]); // Blue at bottom

        let (w8, h8, p8) = orient::apply_orientation_rgba8(2, 1, src, 8);
        assert_eq!((w8, h8), (1, 2));
        assert_eq!(&p8[0..4], &[0, 0, 255, 255]); // Blue at top (90 CCW)
        assert_eq!(&p8[4..8], &[255, 0, 0, 255]); // Red at bottom
    }
}
