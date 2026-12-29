//! Magic-byte container format sniffer with extension fallback.
//!
//! Never relies solely on file extensions so misnamed files (e.g. a WebP saved as `.jpg`
//! or a PNG saved as `.ico`) still route to the right decoder immediately.

use std::path::Path;

use vitro_core::ImageSourceFormat;

/// Magic-byte format sniffer with extension fallback.
///
/// Inspects container signatures first (PNG, JPEG, WebP, GIF, DDS, OpenEXR, KTX2, BMP,
/// ICO/CUR, Radiance HDR, TIFF/RAW, JPEG XR, ISOBMFF HEIC/AVIF/CR3, and TGA 2.0 footers),
/// falling back to the path extension only when magic bytes are inconclusive.
pub fn sniff_format(header: &[u8], path: Option<&Path>) -> ImageSourceFormat {
    // PNG: 89 50 4E 47 0D 0A 1A 0A
    if header.len() >= 8 && &header[0..8] == b"\x89PNG\r\n\x1a\n" {
        return ImageSourceFormat::Png;
    }

    // JPEG: FF D8 FF
    if header.len() >= 3 && header[0] == 0xFF && header[1] == 0xD8 && header[2] == 0xFF {
        return ImageSourceFormat::Jpeg;
    }

    // WebP: RIFF....WEBP
    if header.len() >= 12 && &header[0..4] == b"RIFF" && &header[8..12] == b"WEBP" {
        return ImageSourceFormat::WebP;
    }

    // GIF: GIF87a / GIF89a
    if header.len() >= 6 && (&header[0..6] == b"GIF87a" || &header[0..6] == b"GIF89a") {
        return ImageSourceFormat::Gif;
    }

    // DDS: "DDS "
    if header.len() >= 4 && &header[0..4] == b"DDS " {
        return ImageSourceFormat::Dds;
    }

    // OpenEXR: 76 2F 31 01
    if header.len() >= 4 && header[0..4] == [0x76, 0x2F, 0x31, 0x01] {
        return ImageSourceFormat::Exr;
    }

    // KTX2: AB 4B 54 58 20 32 30 BB 0D 0A 1A 0A
    if header.len() >= 12
        && header[0..12]
            == [
                0xAB, 0x4B, 0x54, 0x58, 0x20, 0x32, 0x30, 0xBB, 0x0D, 0x0A, 0x1A, 0x0A,
            ]
    {
        return ImageSourceFormat::Ktx2;
    }

    // Radiance HDR: "#?RADIANCE", "#?RGBE", or "#?" header containing FORMAT=32-bit_rle_
    if is_radiance_hdr(header) {
        return ImageSourceFormat::Hdr;
    }

    // BMP: "BM"
    if header.len() >= 2 && &header[0..2] == b"BM" {
        return ImageSourceFormat::Bmp;
    }

    // JPEG XR (HD Photo / WDP): 49 49 BC 01 (or BC 00)
    if header.len() >= 4
        && header[0] == 0x49
        && header[1] == 0x49
        && header[2] == 0xBC
        && (header[3] == 0x01 || header[3] == 0x00)
    {
        return ImageSourceFormat::Jxr;
    }

    // Fujifilm RAF RAW
    if header.len() >= 16 && &header[0..16] == b"FUJIFILMCCD-RAW " {
        return ImageSourceFormat::Raw;
    }

    // Olympus ORF RAW: "IIRO" or "IIRS"
    if header.len() >= 4 && (&header[0..4] == b"IIRO" || &header[0..4] == b"IIRS") {
        return ImageSourceFormat::Raw;
    }

    // Canon CR2 RAW (TIFF container with "CR\x02" at offset 8)
    if header.len() >= 11
        && &header[0..4] == b"II\x2A\x00"
        && header[8] == b'C'
        && header[9] == b'R'
        && header[10] == 0x02
    {
        return ImageSourceFormat::Raw;
    }

    // TIFF & TIFF-based RAWs (DNG, NEF, ARW, RW2, etc.)
    if header.len() >= 4
        && (&header[0..4] == b"II\x2A\x00"
            || &header[0..4] == b"MM\x00\x2A"
            || &header[0..4] == b"II\x2B\x00"
            || &header[0..4] == b"MM\x00\x2B"
            || &header[0..4] == b"II\x55\x00")
    {
        if let Some(ext_fmt) = extension_format(path) {
            if ext_fmt == ImageSourceFormat::Raw {
                return ImageSourceFormat::Raw;
            }
        }
        return ImageSourceFormat::Tiff;
    }

    // ISOBMFF containers: HEIC / HEIF / AVIF / Canon CR3 (`....ftyp<brand>`)
    if let Some(iso_fmt) = sniff_isobmff(header) {
        return iso_fmt;
    }

    // Windows ICO (00 00 01 00) / CUR (00 00 02 00) with non-zero count
    if header.len() >= 6
        && header[0] == 0x00
        && header[1] == 0x00
        && (header[2] == 0x01 || header[2] == 0x02)
        && header[3] == 0x00
        && u16::from_le_bytes([header[4], header[5]]) > 0
    {
        // Guard against misidentifying uncompressed color-mapped TGA headers (which also start with 00 00 01 00
        // if id_len=0, color_map_type=0, image_type=1 — invalid for TGA since type 1 requires color_map_type=1).
        if extension_format(path) != Some(ImageSourceFormat::Tga) {
            return ImageSourceFormat::Ico;
        }
    }

    // TGA 2.0 footer signature ("TRUEVISION-XFILE.\0" at end of file)
    if header.len() >= 26 && &header[header.len() - 18..] == b"TRUEVISION-XFILE.\0" {
        return ImageSourceFormat::Tga;
    }

    // Extension fallback (essential for TGA 1.0 which has no magic bytes)
    if let Some(ext_fmt) = extension_format(path) {
        if ext_fmt != ImageSourceFormat::Unknown {
            return ext_fmt;
        }
    }

    // Final structural heuristic for headerless TGA 1.0 when extension is unknown/absent
    if looks_like_tga(header) {
        return ImageSourceFormat::Tga;
    }

    ImageSourceFormat::Unknown
}

fn extension_format(path: Option<&Path>) -> Option<ImageSourceFormat> {
    path.and_then(|p| p.extension())
        .and_then(|e| e.to_str())
        .map(ImageSourceFormat::from_extension)
}

fn is_radiance_hdr(header: &[u8]) -> bool {
    if header.len() >= 10 && &header[0..10] == b"#?RADIANCE" {
        return true;
    }
    if header.len() >= 6 && &header[0..6] == b"#?RGBE" {
        return true;
    }
    if header.len() >= 2 && &header[0..2] == b"#?" {
        let probe_len = header.len().min(512);
        let head = &header[..probe_len];
        return head.windows(18).any(|w| w == b"FORMAT=32-bit_rle_");
    }
    false
}

fn sniff_isobmff(header: &[u8]) -> Option<ImageSourceFormat> {
    if header.len() < 12 || &header[4..8] != b"ftyp" {
        return None;
    }
    let box_size = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
    let scan_end = if box_size >= 12 {
        box_size.min(header.len()).min(128)
    } else {
        header.len().min(64)
    };

    let major = &header[8..12];
    if let Some(fmt) = classify_isobmff_brand(major) {
        return Some(fmt);
    }

    // Check compatible brands starting at offset 16 (4 bytes each)
    let mut off = 16;
    let mut saw_heif_generic = matches!(major, b"mif1" | b"msf1");
    while off + 4 <= scan_end {
        let brand = &header[off..off + 4];
        if let Some(fmt) = classify_isobmff_brand(brand) {
            return Some(fmt);
        }
        if matches!(brand, b"mif1" | b"msf1") {
            saw_heif_generic = true;
        }
        off += 4;
    }

    if saw_heif_generic {
        Some(ImageSourceFormat::Heic)
    } else {
        None
    }
}

fn classify_isobmff_brand(brand: &[u8]) -> Option<ImageSourceFormat> {
    match brand {
        b"avif" | b"avis" | b"MA1B" | b"MA1A" => Some(ImageSourceFormat::Avif),
        b"heic" | b"heix" | b"hevc" | b"hevx" | b"heim" | b"heis" | b"hevm" | b"hevs" => {
            Some(ImageSourceFormat::Heic)
        }
        b"crx " => Some(ImageSourceFormat::Raw),
        _ => None,
    }
}

/// Conservative structural check for TGA 1.0 buffers without a file extension.
fn looks_like_tga(data: &[u8]) -> bool {
    if data.len() < 18 {
        return false;
    }
    let id_len = data[0] as usize;
    let color_map_type = data[1];
    let image_type = data[2];
    let color_map_len = u16::from_le_bytes([data[5], data[6]]) as usize;
    let color_map_depth = data[7];
    let width = u16::from_le_bytes([data[12], data[13]]) as usize;
    let height = u16::from_le_bytes([data[14], data[15]]) as usize;
    let pixel_depth = data[16];

    if width == 0 || height == 0 || color_map_type > 1 {
        return false;
    }
    if !matches!(image_type, 1 | 2 | 3 | 9 | 10 | 11) {
        return false;
    }
    if !matches!(pixel_depth, 8 | 15 | 16 | 24 | 32) {
        return false;
    }
    if matches!(image_type, 1 | 9) && (color_map_type != 1 || color_map_len == 0) {
        return false;
    }
    if color_map_type == 1 && !matches!(color_map_depth, 15 | 16 | 24 | 32) {
        return false;
    }
    let header_and_map = 18
        + id_len
        + if color_map_type == 1 {
            color_map_len * ((color_map_depth as usize).div_ceil(8))
        } else {
            0
        };
    data.len() > header_and_map
}
