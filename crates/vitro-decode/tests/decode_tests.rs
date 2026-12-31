//! Comprehensive unit & integration tests for `vitro-decode`:
//! - Synthetic PNG (8-bit RGBA, 16-bit linear, ICC/sRGB/gAMA/cICP chunks)
//! - Synthetic JPEG (valid baseline decode + EXIF orientation=6 rotation + lazy EXIF parsing)
//! - Synthetic multi-frame GIF (Keep, Background, Previous disposal compositing + delays)
//! - Synthetic WebP (static VP8L alpha + animated multi-frame WebP delays)
//! - Synthetic BMP (24-bit & 32-bit), ICO (PNG & DIB+AND mask), and clipboard CF_DIB / CF_DIBV5
//! - Synthetic TGA (uncompressed 32-bit & RLE 24-bit)
//! - Synthetic Radiance HDR & OpenEXR (RGBA16F linear HDR > 1.0 probing)
//! - Synthetic BC7 DDS with mipmaps (direct pass-through + single-block CPU pixel probing)
//! - Synthetic BC1/BC3/BC4/BC5/BC6H block probing + KTX2 (uncompressed, BC7, Zlib supercompressed)
//! - Magic-byte sniffing overriding misleading file extensions
//! - Predictive directional ring-buffer prefetcher, cache budget eviction & generation cancellation
//! - Tier 2 lazy Windows WIC decode (synthetic TIFF on Windows)

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use vitro_core::{
    ColorPrimaries, DecodedImage, ExifSummary, ImageSourceFormat, MipLevel, PixelFormat,
    TransferFunction,
};
use vitro_decode::{
    compute_prefetch_window, decode_clipboard_bytes, f32_to_f16, load_exif_from_bytes, probe_pixel,
    sniff_format, DecodeError, DecodePool, DecodePoolEvent, HybridDecoder, ImageDecoder,
    PrefetchConfig, PrefetchDirection,
};

// ===========================================================================
// Fixture Generators (100% Pure Rust, Deterministic, In-Memory)
// ===========================================================================

fn make_png_rgba8(w: u32, h: u32, pixels: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, w, h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().expect("png header");
        writer.write_image_data(pixels).expect("png data");
    }
    out
}

fn make_png_rgba16_with_chunks(
    w: u32,
    h: u32,
    pixels_be: &[u8],
    extra_chunks: &[(&[u8; 4], &[u8])],
) -> Vec<u8> {
    let mut base = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut base, w, h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Sixteen);
        let mut writer = enc.write_header().expect("png16 header");
        writer.write_image_data(pixels_be).expect("png16 data");
    }
    // Insert extra chunks immediately after IHDR (byte 8..33)
    let mut out = Vec::with_capacity(base.len() + 256);
    out.extend_from_slice(&base[..33]);
    for (tag, payload) in extra_chunks {
        out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        out.extend_from_slice(*tag);
        out.extend_from_slice(payload);
        let crc = crc32_png(tag, payload);
        out.extend_from_slice(&crc.to_be_bytes());
    }
    out.extend_from_slice(&base[33..]);
    out
}

fn crc32_png(tag: &[u8; 4], data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in tag.iter().chain(data.iter()) {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if (crc & 1) != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// Builds a valid baseline 16x8 solid-or-2-block JPEG in pure Rust, optionally injecting
/// an EXIF APP1 segment with Orientation + Camera Make/Model + ISO + FNumber + ExposureTime!
fn make_minimal_jpeg_with_exif(orientation: Option<u16>, include_camera_tags: bool) -> Vec<u8> {
    // 2 horizontal 8x8 MCUs (16x8 YCbCr 4:4:4):
    // Left 8x8 block (x=0..8): bright red (Y=+90, Cb=-40, Cr=+110)
    // Right 8x8 block (x=8..16): bright blue (Y=-90, Cb=+110, Cr=-30)
    let mut out = Vec::new();
    // SOI
    out.extend_from_slice(&[0xFF, 0xD8]);

    // Optional EXIF APP1 segment
    if orientation.is_some() || include_camera_tags {
        let exif_payload = build_exif_app1_payload(orientation.unwrap_or(1), include_camera_tags);
        let seg_len = (exif_payload.len() + 2) as u16;
        out.extend_from_slice(&[0xFF, 0xE1]);
        out.extend_from_slice(&seg_len.to_be_bytes());
        out.extend_from_slice(&exif_payload);
    }

    // DQT (table 0, all 1s for exact lossless DC coefficients)
    out.extend_from_slice(&[0xFF, 0xDB, 0x00, 0x43, 0x00]);
    out.extend_from_slice(&[1u8; 64]);

    // SOF0: 8-bit precision, height=8, width=16, 3 components (Y, Cb, Cr) 1x1 sampling
    out.extend_from_slice(&[
        0xFF, 0xC0, 0x00, 0x11, 0x08, 0x00, 0x08, 0x00, 0x10, 0x03, 0x01, 0x11,
        0x00, // Y:  1x1, Q0
        0x02, 0x11, 0x00, // Cb: 1x1, Q0
        0x03, 0x11, 0x00, // Cr: 1x1, Q0
    ]);

    // DHT: DC table 0 covering categories 0..=11
    // Code lengths: 1 code of len 2 (cat 0), 1 code of len 3 (cat 1), ..., 10 codes of len 4 (cats 2..11)
    let mut dc_bits = [0u8; 16];
    dc_bits[3] = 12; // 12 symbols of length 4 (0000..1011)
    let dc_vals: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
    out.extend_from_slice(&[0xFF, 0xC4, 0x00, (19 + dc_vals.len()) as u8, 0x00]);
    out.extend_from_slice(&dc_bits);
    out.extend_from_slice(&dc_vals);

    // DHT: AC table 0 with single symbol 0x00 (EOB) of length 1 (bit 0)
    let mut ac_bits = [0u8; 16];
    ac_bits[0] = 1;
    out.extend_from_slice(&[0xFF, 0xC4, 0x00, 20, 0x10]);
    out.extend_from_slice(&ac_bits);
    out.push(0x00);

    // SOS
    out.extend_from_slice(&[
        0xFF, 0xDA, 0x00, 0x0C, 0x03, 0x01, 0x00, 0x02, 0x00, 0x03, 0x00, 0x00, 0x3F, 0x00,
    ]);

    // Bitstream for 2 MCUs (each MCU: Y, Cb, Cr DC diff + AC EOB):
    // In 8x8 DCT, DC value = 8 * (level - 128).
    // MCU 0 (Left, Red):  Y=76 -> level_delta=-52 -> DC=-416; Cb=84 -> -44 -> -352; Cr=255 -> +127 -> +1016
    // MCU 1 (Right, Blue): Y=29 -> -99 -> DC=-792 (diff=-376); Cb=255 -> +127 -> +1016 (diff=+1368); Cr=107 -> -21 -> -168 (diff=-1184)
    let mut bw = JpegBitWriter::default();
    let dc_diffs = [
        // MCU 0 (Red)
        -416i32, -352, 960, // MCU 1 (Blue, deltas from MCU 0)
        -376, 1312, -1128,
    ];
    for &diff in &dc_diffs {
        let (cat, bits) = encode_jpeg_vli(diff);
        // DC Huffman code: 4-bit value equal to `cat`
        bw.write_bits(cat as u32, 4);
        if cat > 0 {
            bw.write_bits(bits, cat);
        }
        // AC EOB: 1-bit code `0`
        bw.write_bits(0, 1);
    }
    out.extend_from_slice(&bw.finish());

    // EOI
    out.extend_from_slice(&[0xFF, 0xD9]);
    out
}

#[derive(Default)]
struct JpegBitWriter {
    bytes: Vec<u8>,
    acc: u32,
    bits: u8,
}

impl JpegBitWriter {
    fn write_bits(&mut self, val: u32, count: u8) {
        self.acc = (self.acc << count) | (val & ((1u32 << count) - 1));
        self.bits += count;
        while self.bits >= 8 {
            self.bits -= 8;
            let byte = ((self.acc >> self.bits) & 0xFF) as u8;
            self.bytes.push(byte);
            if byte == 0xFF {
                self.bytes.push(0x00); // JPEG byte stuffing
            }
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.bits > 0 {
            let pad = 8 - self.bits;
            self.write_bits((1u32 << pad) - 1, pad);
        }
        self.bytes
    }
}

fn encode_jpeg_vli(val: i32) -> (u8, u32) {
    if val == 0 {
        return (0, 0);
    }
    let abs = val.unsigned_abs();
    let cat = (32 - abs.leading_zeros()) as u8;
    let bits = if val > 0 {
        abs
    } else {
        ((1u32 << cat) - 1) - abs
    };
    (cat, bits)
}

fn build_exif_app1_payload(orientation: u16, include_camera_tags: bool) -> Vec<u8> {
    let mut tiff = Vec::new();
    // Little-endian TIFF header ("II", 42, IFD0 offset = 8)
    tiff.extend_from_slice(b"II");
    tiff.extend_from_slice(&42u16.to_le_bytes());
    tiff.extend_from_slice(&8u32.to_le_bytes());

    if !include_camera_tags {
        // IFD0 with 1 entry: Orientation (0x0112)
        tiff.extend_from_slice(&1u16.to_le_bytes());
        tiff.extend_from_slice(&0x0112u16.to_le_bytes());
        tiff.extend_from_slice(&3u16.to_le_bytes()); // SHORT
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&orientation.to_le_bytes());
        tiff.extend_from_slice(&0u16.to_le_bytes());
        tiff.extend_from_slice(&0u32.to_le_bytes()); // next IFD = 0
    } else {
        // IFD0: Make (0x010F), Model (0x0110), Orientation (0x0112), ExifIFDPointer (0x8769)
        let make = b"VitroCam\0";
        let model = b"VC-X100\0";
        let date = b"2026:12:27 12:34:56\0";

        let ifd0_size = 2 + 4 * 12 + 4;
        let data_base = 8 + ifd0_size;
        let make_off = data_base;
        let model_off = make_off + make.len();
        let exif_ifd_off = model_off + model.len();

        // Exif SubIFD: ExposureTime (0x829A), FNumber (0x829D), ISO (0x8827), DateTimeOriginal (0x9003)
        let exif_ifd_size = 2 + 4 * 12 + 4;
        let exp_off = exif_ifd_off + exif_ifd_size;
        let fnum_off = exp_off + 8;
        let date_off = fnum_off + 8;

        // Write IFD0
        tiff.extend_from_slice(&4u16.to_le_bytes());
        write_ifd_entry(&mut tiff, 0x010F, 2, make.len() as u32, make_off as u32);
        write_ifd_entry(&mut tiff, 0x0110, 2, model.len() as u32, model_off as u32);
        write_ifd_entry(&mut tiff, 0x0112, 3, 1, orientation as u32);
        write_ifd_entry(&mut tiff, 0x8769, 4, 1, exif_ifd_off as u32);
        tiff.extend_from_slice(&0u32.to_le_bytes());

        // Strings
        tiff.extend_from_slice(make);
        tiff.extend_from_slice(model);

        // Exif SubIFD
        tiff.extend_from_slice(&4u16.to_le_bytes());
        write_ifd_entry(&mut tiff, 0x829A, 5, 1, exp_off as u32); // 1/250 s
        write_ifd_entry(&mut tiff, 0x829D, 5, 1, fnum_off as u32); // f/2.8
        write_ifd_entry(&mut tiff, 0x8827, 3, 1, 800); // ISO 800
        write_ifd_entry(&mut tiff, 0x9003, 2, date.len() as u32, date_off as u32);
        tiff.extend_from_slice(&0u32.to_le_bytes());

        // Rationals + DateTimeOriginal
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&250u32.to_le_bytes());
        tiff.extend_from_slice(&28u32.to_le_bytes());
        tiff.extend_from_slice(&10u32.to_le_bytes());
        tiff.extend_from_slice(date);
    }

    let mut payload = Vec::with_capacity(6 + tiff.len());
    payload.extend_from_slice(b"Exif\0\0");
    payload.extend_from_slice(&tiff);
    payload
}

fn write_ifd_entry(out: &mut Vec<u8>, tag: u16, typ: u16, count: u32, val_or_off: u32) {
    out.extend_from_slice(&tag.to_le_bytes());
    out.extend_from_slice(&typ.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&val_or_off.to_le_bytes());
}

fn make_bc7_mode6_solid(r: u8, g: u8, b: u8, a: u8) -> [u8; 16] {
    let mut val: u128 = 0;
    let mut pos = 0u32;
    let mut push = |bits: u32, n: u32| {
        val |= ((bits as u128) & ((1u128 << n) - 1)) << pos;
        pos += n;
    };
    push(1 << 6, 7); // Mode 6
    let r7 = (r >> 1) as u32;
    let g7 = (g >> 1) as u32;
    let b7 = (b >> 1) as u32;
    let a7 = (a >> 1) as u32;
    let p = (r & 1) as u32;
    push(r7, 7);
    push(r7, 7);
    push(g7, 7);
    push(g7, 7);
    push(b7, 7);
    push(b7, 7);
    push(a7, 7);
    push(a7, 7);
    push(p, 1);
    push(p, 1);
    val.to_le_bytes()
}

/// Builds a minimal valid KTX2 file (optional Zlib supercompression) for testing direct mip pass-through.
fn make_ktx2_file(
    width: u32,
    height: u32,
    vk_format: u32,
    supercomp: u32,
    levels_raw: &[Vec<u8>],
) -> Vec<u8> {
    let level_count = levels_raw.len() as u32;
    let header_len = 80usize;
    let level_index_len = (level_count as usize) * 24;
    let dfd_offset = (header_len + level_index_len) as u32;
    let dfd_len = 4u32; // Minimal valid KTX2 DFD header (dfdTotalSize = 4)
    let data_start = (dfd_offset + dfd_len) as usize;

    // Prepare possibly supercompressed payloads
    let mut payloads: Vec<(Vec<u8>, u64)> = Vec::new();
    for raw in levels_raw {
        let compressed = if supercomp == 3 {
            miniz_oxide::deflate::compress_to_vec_zlib(raw, 6)
        } else {
            raw.clone()
        };
        payloads.push((compressed, raw.len() as u64));
    }

    // KTX2 stores mip levels smallest-first in the file body, while level index is largest-first!
    let mut offsets = vec![0u64; payloads.len()];
    let mut body = Vec::new();
    for i in (0..payloads.len()).rev() {
        while !(data_start + body.len()).is_multiple_of(16) {
            body.push(0);
        }
        offsets[i] = (data_start + body.len()) as u64;
        body.extend_from_slice(&payloads[i].0);
    }

    let mut out = Vec::with_capacity(data_start + body.len());
    // 12-byte identifier
    out.extend_from_slice(&[
        0xAB, 0x4B, 0x54, 0x58, 0x20, 0x32, 0x30, 0xBB, 0x0D, 0x0A, 0x1A, 0x0A,
    ]);
    out.extend_from_slice(&vk_format.to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes()); // typeSize
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // pixelDepth
    out.extend_from_slice(&0u32.to_le_bytes()); // layerCount
    out.extend_from_slice(&1u32.to_le_bytes()); // faceCount
    out.extend_from_slice(&level_count.to_le_bytes());
    out.extend_from_slice(&supercomp.to_le_bytes());
    // dfdOffset, dfdLength, kvdOffset=0, kvdLength=0, sgdOffset=0 (u64), sgdLength=0 (u64)
    out.extend_from_slice(&dfd_offset.to_le_bytes());
    out.extend_from_slice(&dfd_len.to_le_bytes());
    out.extend_from_slice(&[0u8; 24]);
    assert_eq!(out.len(), 80);

    // Level index entries (largest to smallest)
    for i in 0..payloads.len() {
        out.extend_from_slice(&offsets[i].to_le_bytes());
        out.extend_from_slice(&(payloads[i].0.len() as u64).to_le_bytes());
        out.extend_from_slice(&payloads[i].1.to_le_bytes());
    }
    // Minimal 4-byte DFD
    out.extend_from_slice(&dfd_len.to_le_bytes());
    out.extend_from_slice(&body);
    out
}

/// Builds a minimal valid uncompressed 2x2 RGB TIFF (for Tier 2 Windows WIC testing).
#[cfg(windows)]
fn make_minimal_tiff_2x2() -> Vec<u8> {
    let mut out = Vec::new();
    // Little-endian TIFF header ("II", 42, IFD0 at offset 8)
    out.extend_from_slice(b"II");
    out.extend_from_slice(&42u16.to_le_bytes());
    out.extend_from_slice(&8u32.to_le_bytes());

    let num_entries = 9u16;
    let ifd_end = 8 + 2 + (num_entries as u32) * 12 + 4;
    let bps_off = ifd_end; // 6 bytes for [8, 8, 8]
    let pixel_off = bps_off + 6; // 12 bytes for 2x2 RGB

    out.extend_from_slice(&num_entries.to_le_bytes());
    write_ifd_entry(&mut out, 256, 4, 1, 2); // ImageWidth = 2
    write_ifd_entry(&mut out, 257, 4, 1, 2); // ImageLength = 2
    write_ifd_entry(&mut out, 258, 3, 3, bps_off); // BitsPerSample = [8, 8, 8]
    write_ifd_entry(&mut out, 259, 3, 1, 1); // Compression = None
    write_ifd_entry(&mut out, 262, 3, 1, 2); // PhotometricInterpretation = RGB
    write_ifd_entry(&mut out, 273, 4, 1, pixel_off); // StripOffsets
    write_ifd_entry(&mut out, 277, 3, 1, 3); // SamplesPerPixel = 3
    write_ifd_entry(&mut out, 278, 4, 1, 2); // RowsPerStrip = 2
    write_ifd_entry(&mut out, 279, 4, 1, 12); // StripByteCounts = 12
    out.extend_from_slice(&0u32.to_le_bytes()); // Next IFD = 0

    // BitsPerSample values
    out.extend_from_slice(&8u16.to_le_bytes());
    out.extend_from_slice(&8u16.to_le_bytes());
    out.extend_from_slice(&8u16.to_le_bytes());

    // 2x2 RGB pixels: Red, Green, Blue, White
    out.extend_from_slice(&[255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255]);
    out
}

// ===========================================================================
// Tier 1 Tests: PNG, JPEG + Orientation + Lazy EXIF, GIF, WebP, BMP/ICO
// ===========================================================================

#[test]
fn png_8bit_and_16bit_with_color_chunks_and_misleading_extension() {
    let dec = HybridDecoder::new();

    // 8-bit RGBA with transparency
    let rgba = [
        255, 0, 0, 255, 0, 255, 0, 128, 0, 0, 255, 64, 255, 255, 0, 0,
    ];
    let png8 = make_png_rgba8(2, 2, &rgba);
    let img8 = dec
        .decode_bytes(&png8, ImageSourceFormat::Jpeg, false)
        .expect("8-bit PNG decode");
    assert_eq!(img8.container, ImageSourceFormat::Png);
    assert_eq!(img8.format, PixelFormat::Rgba8UnormSrgb);
    assert_eq!((img8.width, img8.height), (2, 2));
    assert!(img8.has_alpha);
    assert!(img8.exif.is_none());
    let p = probe_pixel(&img8, 1, 0, 0).expect("probe (1,0)");
    assert_eq!(p.rgba_u8, [0, 255, 0, 128]);
    assert_eq!(p.to_hex_rgba(), "#00FF0080");

    // Verify magic-byte sniffing overrides misleading `.jpg` file extension on disk!
    let tmp = std::env::temp_dir().join("vitro_test_png_named_as_jpg.jpg");
    std::fs::write(&tmp, &png8).expect("write temp file");
    let from_disk = dec.decode_file(&tmp, false).expect("decode misnamed PNG");
    let _ = std::fs::remove_file(&tmp);
    assert_eq!(from_disk.container, ImageSourceFormat::Png);
    assert_eq!(from_disk.file_size_bytes, png8.len() as u64);

    // 16-bit PNG with linear gAMA=1.0 chunk -> Rgba16Float preserving precision
    let mut px16 = Vec::new();
    for v in [65535u16, 32768, 0, 65535] {
        px16.extend_from_slice(&v.to_be_bytes());
    }
    let gama_payload = 100_000u32.to_be_bytes(); // gAMA = 1.0 (linear)
    let png16 = make_png_rgba16_with_chunks(1, 1, &px16, &[(b"gAMA", &gama_payload)]);
    let img16 = dec
        .decode_bytes(&png16, ImageSourceFormat::Unknown, false)
        .expect("16-bit PNG decode");
    assert_eq!(img16.format, PixelFormat::Rgba16Float);
    assert_eq!(img16.color_space.transfer, TransferFunction::Linear);
    let p16 = probe_pixel(&img16, 0, 0, 0).expect("probe 16-bit");
    assert!((p16.rgba_f32[0] - 1.0).abs() < 0.01);
    assert!((p16.rgba_f32[1] - 0.5).abs() < 0.01);
    assert!((p16.rgba_f32[2] - 0.0).abs() < 0.01);

    // 16-bit HDR PQ PNG via `cICP` chunk (BT.2020 = 9, PQ = 16, Identity = 0, Full = 1)
    let cicp_payload = [9u8, 16, 0, 1];
    let png_hdr = make_png_rgba16_with_chunks(1, 1, &px16, &[(b"cICP", &cicp_payload)]);
    let img_hdr = dec
        .decode_bytes(&png_hdr, ImageSourceFormat::Png, false)
        .expect("HDR cICP PNG decode");
    assert!(img_hdr.color_space.is_hdr);
    assert_eq!(img_hdr.color_space.primaries, ColorPrimaries::Rec2020);
    assert_eq!(img_hdr.color_space.transfer, TransferFunction::Pq);
}

#[test]
fn jpeg_decode_exif_orientation_rotation_and_lazy_exif() {
    let dec = HybridDecoder::new();

    // Orientation 1: 16x8 image (left half red, right half blue)
    let jpg_normal = make_minimal_jpeg_with_exif(Some(1), true);
    let img1 = dec
        .decode_bytes(&jpg_normal, ImageSourceFormat::Unknown, false)
        .expect("JPEG normal decode");
    assert_eq!(img1.container, ImageSourceFormat::Jpeg);
    assert_eq!((img1.width, img1.height), (16, 8));
    // Phase 0: `load_exif = false` MUST NOT parse EXIF!
    assert!(img1.exif.is_none());
    let left = probe_pixel(&img1, 2, 4, 0).expect("left");
    let right = probe_pixel(&img1, 13, 4, 0).expect("right");
    assert!(
        left.rgba_u8[0] > 180 && left.rgba_u8[2] < 80,
        "expected red left, got {:?}",
        left.rgba_u8
    );
    assert!(
        right.rgba_u8[2] > 180 && right.rgba_u8[0] < 80,
        "expected blue right, got {:?}",
        right.rgba_u8
    );

    // Orientation 6 (Rotate 90° CW): 16x8 becomes 8x16 (top half red, bottom half blue!)
    let jpg_rot90 = make_minimal_jpeg_with_exif(Some(6), true);
    let img6 = dec
        .decode_bytes(&jpg_rot90, ImageSourceFormat::Unknown, false)
        .expect("JPEG orient=6 decode");
    assert_eq!((img6.width, img6.height), (8, 16));
    let top = probe_pixel(&img6, 4, 2, 0).expect("top");
    let bottom = probe_pixel(&img6, 4, 13, 0).expect("bottom");
    assert!(
        top.rgba_u8[0] > 180 && top.rgba_u8[2] < 80,
        "expected red top after 90° CW, got {:?}",
        top.rgba_u8
    );
    assert!(
        bottom.rgba_u8[2] > 180 && bottom.rgba_u8[0] < 80,
        "expected blue bottom after 90° CW, got {:?}",
        bottom.rgba_u8
    );

    // Lazy Phase 2 EXIF parsing via `kamadak-exif`
    let exif = load_exif_from_bytes(&jpg_rot90)
        .expect("lazy exif ok")
        .expect("exif present");
    assert_eq!(exif.camera_make.as_deref(), Some("VitroCam"));
    assert_eq!(exif.camera_model.as_deref(), Some("VC-X100"));
    assert_eq!(exif.orientation, 6);
    assert_eq!(exif.iso, Some(800));
    assert_eq!(exif.exposure_time.as_deref(), Some("1/250 s"));
    assert!((exif.aperture_f.unwrap() - 2.8).abs() < 0.05);
    assert_eq!(exif.date_taken.as_deref(), Some("2026:12:27 12:34:56"));
}

#[test]
fn gif_multiframe_disposal_compositing_and_delays() {
    let dec = HybridDecoder::new();
    let palette = [
        255, 0, 0, // 0: Red
        0, 255, 0, // 1: Green
        0, 0, 255, // 2: Blue
        0, 0, 0, // 3: Transparent index
    ];
    let mut gif_bytes = Vec::new();
    {
        let mut enc = gif::Encoder::new(&mut gif_bytes, 4, 4, &palette).expect("gif enc");
        enc.set_repeat(gif::Repeat::Infinite).expect("repeat");

        // Frame 0: Full 4x4 Red, Keep, delay = 5 (50ms)
        let f0 = gif::Frame {
            width: 4,
            height: 4,
            delay: 5,
            dispose: gif::DisposalMethod::Keep,
            buffer: std::borrow::Cow::Owned(vec![0u8; 16]),
            ..Default::default()
        };
        enc.write_frame(&f0).expect("f0");

        // Frame 1: 2x2 Green at (2, 2), Disposal=Background, delay = 10 (100ms)
        let f1 = gif::Frame {
            left: 2,
            top: 2,
            width: 2,
            height: 2,
            delay: 10,
            dispose: gif::DisposalMethod::Background,
            buffer: std::borrow::Cow::Owned(vec![1u8; 4]),
            ..Default::default()
        };
        enc.write_frame(&f1).expect("f1");

        // Frame 2: 1x1 Blue at (0, 0), delay = 15 (150ms) — (2,2) should have been cleared to transparent by f1's Background disposal!
        let f2 = gif::Frame {
            left: 0,
            top: 0,
            width: 1,
            height: 1,
            delay: 15,
            dispose: gif::DisposalMethod::Keep,
            buffer: std::borrow::Cow::Owned(vec![2u8; 1]),
            ..Default::default()
        };
        enc.write_frame(&f2).expect("f2");
    }

    let img = dec
        .decode_bytes(&gif_bytes, ImageSourceFormat::Unknown, false)
        .expect("GIF decode");
    assert_eq!(img.container, ImageSourceFormat::Gif);
    let anim = img.animation.as_ref().expect("animated GIF");
    assert_eq!(anim.frame_count(), 3);
    assert_eq!(anim.loop_count, 0);
    assert_eq!(anim.frames[0].delay_ms, 50);
    assert_eq!(anim.frames[1].delay_ms, 100);
    assert_eq!(anim.frames[2].delay_ms, 150);

    // Frame 1: (0,0) kept Red from Frame 0, (2,2) is Green
    let f1 = &anim.frames[1].rgba8;
    assert_eq!(&f1[0..4], &[255, 0, 0, 255]);
    let idx_2_2 = (2 * 4 + 2) * 4;
    assert_eq!(&f1[idx_2_2..idx_2_2 + 4], &[0, 255, 0, 255]);

    // Frame 2: (0,0) is Blue, (1,0) still Red, (2,2) cleared to transparent [0,0,0,0]!
    let f2 = &anim.frames[2].rgba8;
    assert_eq!(&f2[0..4], &[0, 0, 255, 255]);
    assert_eq!(&f2[4..8], &[255, 0, 0, 255]);
    assert_eq!(&f2[idx_2_2..idx_2_2 + 4], &[0, 0, 0, 0]);
}

#[test]
fn webp_static_and_animated_decode() {
    let dec = HybridDecoder::new();

    // Static lossless WebP with alpha
    let rgba = [
        200, 100, 50, 255, 10, 20, 30, 128, 5, 250, 100, 255, 0, 0, 0, 0,
    ];
    let mut static_webp = Vec::new();
    image_webp::WebPEncoder::new(&mut static_webp)
        .encode(&rgba, 2, 2, image_webp::ColorType::Rgba8)
        .expect("webp encode");

    let img = dec
        .decode_bytes(&static_webp, ImageSourceFormat::Unknown, false)
        .expect("static WebP decode");
    assert_eq!(img.container, ImageSourceFormat::WebP);
    assert_eq!((img.width, img.height), (2, 2));
    assert!(img.has_alpha);
    assert!(img.animation.is_none());
    assert_eq!(
        probe_pixel(&img, 0, 0, 0).unwrap().rgba_u8,
        [200, 100, 50, 255]
    );
    assert_eq!(
        probe_pixel(&img, 1, 0, 0).unwrap().rgba_u8,
        [10, 20, 30, 128]
    );

    // Animated WebP: wrap 2 VP8L chunks inside RIFF WEBP + VP8X + ANIM + ANMF
    let mut frame1_webp = Vec::new();
    image_webp::WebPEncoder::new(&mut frame1_webp)
        .encode(
            &[
                255, 0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255,
            ],
            2,
            2,
            image_webp::ColorType::Rgba8,
        )
        .expect("f1 webp");
    let mut frame2_webp = Vec::new();
    image_webp::WebPEncoder::new(&mut frame2_webp)
        .encode(
            &[
                0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255, 255,
            ],
            2,
            2,
            image_webp::ColorType::Rgba8,
        )
        .expect("f2 webp");

    let vp8l_1 = &frame1_webp[12..]; // starts with "VP8L" chunk
    let vp8l_2 = &frame2_webp[12..];
    let anim_webp = build_animated_webp(2, 2, &[(vp8l_1, 60), (vp8l_2, 120)]);

    let anim_img = dec
        .decode_bytes(&anim_webp, ImageSourceFormat::Unknown, false)
        .expect("animated WebP decode");
    let anim = anim_img.animation.as_ref().expect("animated frames");
    assert_eq!(anim.frame_count(), 2);
    assert_eq!(anim.frames[0].delay_ms, 60);
    assert_eq!(anim.frames[1].delay_ms, 120);
    assert_eq!(&anim.frames[0].rgba8[0..4], &[255, 0, 0, 255]);
    assert_eq!(&anim.frames[1].rgba8[0..4], &[0, 0, 255, 255]);
}

fn build_animated_webp(w: u32, h: u32, frames: &[(&[u8], u32)]) -> Vec<u8> {
    let mut chunks = Vec::new();
    // VP8X (10 bytes): flags = Animation (0x02) | Alpha (0x10)
    chunks.extend_from_slice(b"VP8X");
    chunks.extend_from_slice(&10u32.to_le_bytes());
    chunks.extend_from_slice(&[0x12, 0, 0, 0]);
    let w_m1 = (w - 1).to_le_bytes();
    let h_m1 = (h - 1).to_le_bytes();
    chunks.extend_from_slice(&w_m1[0..3]);
    chunks.extend_from_slice(&h_m1[0..3]);

    // ANIM (6 bytes): bgra=0, loop_count=0 (infinite)
    chunks.extend_from_slice(b"ANIM");
    chunks.extend_from_slice(&6u32.to_le_bytes());
    chunks.extend_from_slice(&[0, 0, 0, 0, 0, 0]);

    for &(vp8l_chunk, delay_ms) in frames {
        let mut anmf = Vec::with_capacity(16 + vp8l_chunk.len());
        anmf.extend_from_slice(&[0, 0, 0, 0, 0, 0]); // x=0, y=0
        anmf.extend_from_slice(&w_m1[0..3]);
        anmf.extend_from_slice(&h_m1[0..3]);
        let d = delay_ms.to_le_bytes();
        anmf.extend_from_slice(&d[0..3]);
        anmf.push(0x02); // do not blend
        anmf.extend_from_slice(vp8l_chunk);

        chunks.extend_from_slice(b"ANMF");
        chunks.extend_from_slice(&(anmf.len() as u32).to_le_bytes());
        chunks.extend_from_slice(&anmf);
        if anmf.len() % 2 == 1 {
            chunks.push(0);
        }
    }

    let mut riff = Vec::with_capacity(12 + chunks.len());
    riff.extend_from_slice(b"RIFF");
    riff.extend_from_slice(&((4 + chunks.len()) as u32).to_le_bytes());
    riff.extend_from_slice(b"WEBP");
    riff.extend_from_slice(&chunks);
    riff
}

#[test]
fn bmp_ico_and_clipboard_dib_decoding() {
    let dec = HybridDecoder::new();

    // Raw CF_DIB (40-byte BITMAPINFOHEADER, 2x2 top-down 32-bit BGRA with real alpha)
    let mut dib = Vec::new();
    dib.extend_from_slice(&40u32.to_le_bytes()); // biSize
    dib.extend_from_slice(&2i32.to_le_bytes()); // width = 2
    dib.extend_from_slice(&(-2i32).to_le_bytes()); // top-down height = -2
    dib.extend_from_slice(&1u16.to_le_bytes()); // planes
    dib.extend_from_slice(&32u16.to_le_bytes()); // bpp = 32
    dib.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    dib.extend_from_slice(&16u32.to_le_bytes()); // sizeImage
    dib.extend_from_slice(&[0u8; 16]);
    // BGRA pixels
    dib.extend_from_slice(&[
        10, 20, 200, 255, 50, 100, 150, 128, 0, 255, 0, 255, 255, 0, 0, 64,
    ]);

    let clip_img = decode_clipboard_bytes(&dib).expect("CF_DIB clipboard decode");
    assert_eq!(clip_img.container, ImageSourceFormat::Clipboard);
    assert_eq!((clip_img.width, clip_img.height), (2, 2));
    assert!(clip_img.has_alpha);
    assert_eq!(
        probe_pixel(&clip_img, 0, 0, 0).unwrap().rgba_u8,
        [200, 20, 10, 255]
    );
    assert_eq!(
        probe_pixel(&clip_img, 1, 0, 0).unwrap().rgba_u8,
        [150, 100, 50, 128]
    );

    // Clipboard PNG bytes
    let png_bytes = make_png_rgba8(1, 1, &[42, 84, 126, 255]);
    let clip_png = decode_clipboard_bytes(&png_bytes).expect("clipboard PNG decode");
    assert_eq!(clip_png.container, ImageSourceFormat::Clipboard);
    assert_eq!(
        probe_pixel(&clip_png, 0, 0, 0).unwrap().rgba_u8,
        [42, 84, 126, 255]
    );

    // ICO containing embedded PNG
    let mut ico = Vec::new();
    ico.extend_from_slice(&[0, 0, 1, 0, 1, 0]); // ICONDIR (1 image)
    ico.extend_from_slice(&[1, 1, 0, 0, 1, 0, 32, 0]); // 1x1 32bpp
    ico.extend_from_slice(&(png_bytes.len() as u32).to_le_bytes());
    ico.extend_from_slice(&22u32.to_le_bytes()); // offset 6 + 16
    ico.extend_from_slice(&png_bytes);

    let ico_img = dec
        .decode_bytes(&ico, ImageSourceFormat::Unknown, false)
        .expect("ICO decode");
    assert_eq!(ico_img.container, ImageSourceFormat::Ico);
    assert_eq!(
        probe_pixel(&ico_img, 0, 0, 0).unwrap().rgba_u8,
        [42, 84, 126, 255]
    );
}

// ===========================================================================
// Tier 3 Tests: TGA, Radiance HDR, OpenEXR, DDS (BC7 + mips), KTX2
// ===========================================================================

#[test]
fn tga_uncompressed_and_rle_decode() {
    let dec = HybridDecoder::new();

    // Uncompressed 2x1 32-bit TGA (top-down, alpha=8 bits) + TGA 2.0 footer
    let mut tga = vec![
        0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 0, 1, 0, 32, 0x28,
        // BGRA pixels: (250, 100, 20, 255) and (10, 20, 30, 128)
        20, 100, 250, 255, 30, 20, 10, 128,
    ];
    tga.extend_from_slice(&[0u8; 8]);
    tga.extend_from_slice(b"TRUEVISION-XFILE.\0");

    assert_eq!(sniff_format(&tga, None), ImageSourceFormat::Tga);
    let img = dec
        .decode_bytes(&tga, ImageSourceFormat::Unknown, false)
        .expect("TGA uncompressed decode");
    assert_eq!(img.container, ImageSourceFormat::Tga);
    assert!(img.has_alpha);
    assert_eq!(
        probe_pixel(&img, 0, 0, 0).unwrap().rgba_u8,
        [250, 100, 20, 255]
    );
    assert_eq!(
        probe_pixel(&img, 1, 0, 0).unwrap().rgba_u8,
        [10, 20, 30, 128]
    );

    // RLE 24-bit 4x1 top-down TGA (run of 3 red + literal 1 blue)
    let tga_rle = vec![
        0, 0, 10, 0, 0, 0, 0, 0, 0, 0, 0, 0, 4, 0, 1, 0, 24, 0x20, 0x82, 0, 0,
        255, // RLE count=3 of BGR(0,0,255) = Red
        0x00, 255, 0, 0, // Literal count=1 of BGR(255,0,0) = Blue
    ];
    let img_rle = dec
        .decode_bytes(&tga_rle, ImageSourceFormat::Tga, false)
        .expect("TGA RLE decode");
    assert_eq!((img_rle.width, img_rle.height), (4, 1));
    assert_eq!(
        probe_pixel(&img_rle, 0, 0, 0).unwrap().rgba_u8,
        [255, 0, 0, 255]
    );
    assert_eq!(
        probe_pixel(&img_rle, 2, 0, 0).unwrap().rgba_u8,
        [255, 0, 0, 255]
    );
    assert_eq!(
        probe_pixel(&img_rle, 3, 0, 0).unwrap().rgba_u8,
        [0, 0, 255, 255]
    );
}

#[test]
fn hdr_and_exr_decode_to_rgba16f_linear_hdr() {
    let dec = HybridDecoder::new();

    // Synthetic Radiance RGBE .hdr with HDR > 1.0 brightness:
    // RGBE (128, 64, 32, 131) -> mantissa/256 * 2^(131-128) = (0.5, 0.25, 0.125) * 8 = (4.0, 2.0, 1.0)!
    let mut hdr_bytes = b"#?RADIANCE\nFORMAT=32-bit_rle_rgbe\n\n-Y 1 +X 2\n".to_vec();
    hdr_bytes.extend_from_slice(&[128, 64, 32, 131, 64, 64, 64, 128]);

    let hdr_img = dec
        .decode_bytes(&hdr_bytes, ImageSourceFormat::Unknown, false)
        .expect("HDR decode");
    assert_eq!(hdr_img.container, ImageSourceFormat::Hdr);
    assert_eq!(hdr_img.format, PixelFormat::Rgba16Float);
    assert!(hdr_img.color_space.is_hdr);
    let hp = probe_pixel(&hdr_img, 0, 0, 0).expect("HDR probe");
    assert!(hp.is_hdr);
    assert!(
        (hp.rgba_f32[0] - 4.0).abs() < 0.15,
        "expected ~4.0 HDR R, got {}",
        hp.rgba_f32[0]
    );
    assert!(
        (hp.rgba_f32[1] - 2.0).abs() < 0.10,
        "expected ~2.0 HDR G, got {}",
        hp.rgba_f32[1]
    );
    assert!(
        (hp.rgba_f32[2] - 1.0).abs() < 0.08,
        "expected ~1.0 HDR B, got {}",
        hp.rgba_f32[2]
    );

    // Synthetic OpenEXR .exr with HDR > 1.0 + partial alpha
    let mut exr_bytes = Vec::new();
    {
        use exr::prelude::*;
        let image = Image::from_channels(
            (2usize, 2usize),
            SpecificChannels::rgba(|pos: Vec2<usize>| {
                if pos.x() == 0 && pos.y() == 0 {
                    (3.5f32, 1.25f32, 0.25f32, 0.75f32)
                } else {
                    (0.1f32, 0.2f32, 0.3f32, 1.0f32)
                }
            }),
        );
        image
            .write()
            .to_buffered(Cursor::new(&mut exr_bytes))
            .expect("EXR write");
    }

    let exr_img = dec
        .decode_bytes(&exr_bytes, ImageSourceFormat::Unknown, false)
        .expect("EXR decode");
    assert_eq!(exr_img.container, ImageSourceFormat::Exr);
    assert_eq!(exr_img.format, PixelFormat::Rgba16Float);
    assert!(exr_img.has_alpha);
    assert!(exr_img.color_space.is_hdr);
    let ep = probe_pixel(&exr_img, 0, 0, 0).expect("EXR probe");
    assert!(ep.is_hdr);
    assert!((ep.rgba_f32[0] - 3.5).abs() < 0.02);
    assert!((ep.rgba_f32[1] - 1.25).abs() < 0.02);
    assert!((ep.rgba_f32[2] - 0.25).abs() < 0.02);
    assert!((ep.rgba_f32[3] - 0.75).abs() < 0.02);
}

#[test]
fn dds_bc7_direct_mip_chain_passthrough_and_single_block_probe() {
    let dec = HybridDecoder::new();

    // 16x16 BC7_UNorm_sRGB DDS with 3 mip levels: 16x16 (256B), 8x8 (64B), 4x4 (16B)
    let mut dds = ddsfile::Dds::new_dxgi(ddsfile::NewDxgiParams {
        height: 16,
        width: 16,
        depth: None,
        format: ddsfile::DxgiFormat::BC7_UNorm_sRGB,
        mipmap_levels: Some(3),
        array_layers: None,
        caps2: None,
        is_cubemap: false,
        resource_dimension: ddsfile::D3D10ResourceDimension::Texture2D,
        alpha_mode: ddsfile::AlphaMode::Straight,
    })
    .expect("create BC7 DDS");

    let mip0_block = make_bc7_mode6_solid(240, 80, 40, 255);
    let mip1_block = make_bc7_mode6_solid(40, 200, 120, 255);
    let mip2_block = make_bc7_mode6_solid(60, 100, 240, 255);

    let buf = dds.get_mut_data(0).expect("dds data");
    assert_eq!(buf.len(), 256 + 64 + 16);
    for blk in buf[0..256].as_chunks_mut::<16>().0 {
        blk.copy_from_slice(&mip0_block);
    }
    for blk in buf[256..320].as_chunks_mut::<16>().0 {
        blk.copy_from_slice(&mip1_block);
    }
    buf[320..336].copy_from_slice(&mip2_block);

    let mut dds_bytes = Vec::new();
    dds.write(&mut dds_bytes).expect("write DDS");

    let img = dec
        .decode_bytes(&dds_bytes, ImageSourceFormat::Unknown, false)
        .expect("BC7 DDS decode");

    // Verify ZERO CPU decompression: format remains Bc7UnormSrgb with all 3 mips intact!
    assert_eq!(img.container, ImageSourceFormat::Dds);
    assert_eq!(img.format, PixelFormat::Bc7UnormSrgb);
    assert!(img.format.is_block_compressed());
    assert_eq!(img.mip_count(), 3);
    assert_eq!(
        (
            img.mips[0].width,
            img.mips[0].height,
            img.mips[0].data.len()
        ),
        (16, 16, 256)
    );
    assert_eq!(
        (
            img.mips[1].width,
            img.mips[1].height,
            img.mips[1].data.len()
        ),
        (8, 8, 64)
    );
    assert_eq!(
        (
            img.mips[2].width,
            img.mips[2].height,
            img.mips[2].data.len()
        ),
        (4, 4, 16)
    );

    // Verify CPU single-block BC7 pixel probe across all 3 mip levels!
    let p0 = probe_pixel(&img, 7, 11, 0).expect("BC7 mip 0 probe");
    let p1 = probe_pixel(&img, 5, 3, 1).expect("BC7 mip 1 probe");
    let p2 = probe_pixel(&img, 2, 2, 2).expect("BC7 mip 2 probe");

    assert!(
        (p0.rgba_u8[0] as i16 - 240).abs() <= 2,
        "mip0 got {:?}",
        p0.rgba_u8
    );
    assert!((p0.rgba_u8[1] as i16 - 80).abs() <= 2);
    assert!((p0.rgba_u8[2] as i16 - 40).abs() <= 2);

    assert!(
        (p1.rgba_u8[0] as i16 - 40).abs() <= 2,
        "mip1 got {:?}",
        p1.rgba_u8
    );
    assert!((p1.rgba_u8[1] as i16 - 200).abs() <= 2);
    assert!((p1.rgba_u8[2] as i16 - 120).abs() <= 2);

    assert!(
        (p2.rgba_u8[0] as i16 - 60).abs() <= 2,
        "mip2 got {:?}",
        p2.rgba_u8
    );
    assert!((p2.rgba_u8[1] as i16 - 100).abs() <= 2);
    assert!((p2.rgba_u8[2] as i16 - 240).abs() <= 2);
    assert!(probe_pixel(&img, 0, 0, 3).is_none());
}

#[test]
fn bc1_bc3_bc4_bc5_bc6h_single_block_probe_and_ktx2_zlib() {
    // BC1 solid red block: c0 = RGB565(31,0,0) = 0xF800, c1 = 0x0000, all indices = 0
    let bc1_block = [0x00, 0xF8, 0x00, 0x00, 0, 0, 0, 0];
    let bc1_img = DecodedImage {
        width: 4,
        height: 4,
        format: PixelFormat::Bc1Unorm,
        container: ImageSourceFormat::Dds,
        mips: vec![MipLevel {
            width: 4,
            height: 4,
            row_pitch: 8,
            data: bc1_block.to_vec(),
        }],
        color_space: Default::default(),
        has_alpha: false,
        file_size_bytes: 8,
        source_path: None,
        is_preview: false,
        animation: None,
        exif: None,
    };
    assert_eq!(
        probe_pixel(&bc1_img, 2, 3, 0).unwrap().rgba_u8,
        [255, 0, 0, 255]
    );

    // BC3 with alpha=128 (a0=128, a1=0, all indices=0) + BC1 green (0x07E0)
    let bc3_block = [
        128, 0, 0, 0, 0, 0, 0, 0, // alpha
        0xE0, 0x07, 0x00, 0x00, 0, 0, 0, 0, // color = pure green
    ];
    let bc3_img = DecodedImage {
        format: PixelFormat::Bc3Unorm,
        mips: vec![MipLevel {
            width: 4,
            height: 4,
            row_pitch: 16,
            data: bc3_block.to_vec(),
        }],
        ..bc1_img.clone()
    };
    assert_eq!(
        probe_pixel(&bc3_img, 1, 1, 0).unwrap().rgba_u8,
        [0, 255, 0, 128]
    );

    // BC5 normal-map RG channels (R=200, G=100)
    let bc5_block = [200, 0, 0, 0, 0, 0, 0, 0, 100, 0, 0, 0, 0, 0, 0, 0];
    let bc5_img = DecodedImage {
        format: PixelFormat::Bc5Unorm,
        mips: vec![MipLevel {
            width: 4,
            height: 4,
            row_pitch: 16,
            data: bc5_block.to_vec(),
        }],
        ..bc1_img.clone()
    };
    assert_eq!(
        probe_pixel(&bc5_img, 3, 2, 0).unwrap().rgba_u8,
        [200, 100, 0, 255]
    );

    // BC6H_UF16 Mode 10 (1-subset, 10-bit endpoints, untransformed):
    // Mode 10 header bits 0..5 = 0b00011; R0=0x200 (10-bit), G0=0x100, B0=0x000, indices=0
    let mut bc6h_val: u128 = 0b00011;
    bc6h_val |= 0x200u128 << 5; // R0
    bc6h_val |= 0x100u128 << 15; // G0
    bc6h_val |= 0x200u128 << 35; // R1
    bc6h_val |= 0x100u128 << 45; // G1
    let bc6h_img = DecodedImage {
        format: PixelFormat::Bc6hUf16,
        mips: vec![MipLevel {
            width: 4,
            height: 4,
            row_pitch: 16,
            data: bc6h_val.to_le_bytes().to_vec(),
        }],
        ..bc1_img.clone()
    };
    let p_hdr = probe_pixel(&bc6h_img, 1, 2, 0).expect("BC6H probe");
    assert!(p_hdr.is_hdr);
    assert!(p_hdr.rgba_f32[0] > p_hdr.rgba_f32[1] && p_hdr.rgba_f32[1] > 0.0);

    // KTX2 with Zlib supercompression (supercomp = 3) and 2 mip levels of BC7_SRGB_BLOCK (VkFormat = 146)
    let m0 = make_bc7_mode6_solid(220, 40, 180, 255).repeat(4); // 8x8 -> 4 blocks = 64B
    let m1 = make_bc7_mode6_solid(20, 220, 180, 255).to_vec(); // 4x4 -> 1 block = 16B
    let ktx2_bytes = make_ktx2_file(8, 8, 146, 3, &[m0, m1]);

    let dec = HybridDecoder::new();
    let ktx2_img = dec
        .decode_bytes(&ktx2_bytes, ImageSourceFormat::Unknown, false)
        .expect("KTX2 Zlib BC7 decode");
    assert_eq!(ktx2_img.container, ImageSourceFormat::Ktx2);
    assert_eq!(ktx2_img.format, PixelFormat::Bc7UnormSrgb);
    assert_eq!(ktx2_img.mip_count(), 2);
    let kp0 = probe_pixel(&ktx2_img, 1, 1, 0).expect("KTX2 mip 0 probe");
    let kp1 = probe_pixel(&ktx2_img, 0, 0, 1).expect("KTX2 mip 1 probe");
    assert!((kp0.rgba_u8[0] as i16 - 220).abs() <= 2);
    assert!((kp1.rgba_u8[1] as i16 - 220).abs() <= 2);

    // Quick roundtrip sanity for f32_to_f16
    assert_eq!(f32_to_f16(1.0), 0x3C00);
    assert_eq!(f32_to_f16(2.0), 0x4000);
    assert_eq!(f32_to_f16(-0.5), 0xB800);
}

#[cfg(windows)]
#[test]
fn tier2_wic_decodes_synthetic_tiff_on_windows() {
    let tiff = make_minimal_tiff_2x2();
    assert_eq!(sniff_format(&tiff, None), ImageSourceFormat::Tiff);
    let dec = HybridDecoder::new();
    let img = dec
        .decode_bytes(&tiff, ImageSourceFormat::Unknown, false)
        .expect("WIC TIFF decode");
    assert_eq!(img.container, ImageSourceFormat::Tiff);
    assert_eq!((img.width, img.height), (2, 2));
    assert_eq!(
        probe_pixel(&img, 0, 0, 0).unwrap().rgba_u8,
        [255, 0, 0, 255]
    );
    assert_eq!(
        probe_pixel(&img, 1, 0, 0).unwrap().rgba_u8,
        [0, 255, 0, 255]
    );
    assert_eq!(
        probe_pixel(&img, 0, 1, 0).unwrap().rgba_u8,
        [0, 0, 255, 255]
    );
    assert_eq!(
        probe_pixel(&img, 1, 1, 0).unwrap().rgba_u8,
        [255, 255, 255, 255]
    );
}

// ===========================================================================
// Predictive Directional Prefetcher, Cache Budget & Generation Cancellation
// ===========================================================================

#[test]
fn directional_prefetch_window_biasing() {
    let entries: Vec<PathBuf> = (0..10)
        .map(|i| PathBuf::from(format!("img_{i}.png")))
        .collect();

    let stationary = compute_prefetch_window(&entries, 4, PrefetchDirection::Stationary, 4);
    assert_eq!(
        stationary,
        vec![
            PathBuf::from("img_5.png"),
            PathBuf::from("img_3.png"),
            PathBuf::from("img_6.png"),
            PathBuf::from("img_2.png"),
        ]
    );

    let forward = compute_prefetch_window(&entries, 4, PrefetchDirection::Forward, 3);
    assert_eq!(
        forward,
        vec![
            PathBuf::from("img_5.png"),
            PathBuf::from("img_6.png"),
            PathBuf::from("img_7.png"),
        ]
    );

    let backward = compute_prefetch_window(&entries, 4, PrefetchDirection::Backward, 3);
    assert_eq!(
        backward,
        vec![
            PathBuf::from("img_3.png"),
            PathBuf::from("img_2.png"),
            PathBuf::from("img_1.png"),
        ]
    );
}

struct SlowMockDecoder {
    delay: Duration,
    decode_calls: Arc<AtomicUsize>,
}

impl ImageDecoder for SlowMockDecoder {
    fn decode_file(&self, path: &Path, _load_exif: bool) -> Result<DecodedImage, DecodeError> {
        self.decode_calls.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(self.delay);
        let mut img =
            DecodedImage::from_rgba8(2, 2, vec![128u8; 16], ImageSourceFormat::Png, false);
        img.source_path = Some(path.to_path_buf());
        Ok(img)
    }

    fn decode_bytes(
        &self,
        _bytes: &[u8],
        _hint: ImageSourceFormat,
        _load_exif: bool,
    ) -> Result<DecodedImage, DecodeError> {
        Ok(DecodedImage::from_rgba8(
            2,
            2,
            vec![128u8; 16],
            ImageSourceFormat::Png,
            false,
        ))
    }

    fn load_exif(&self, _path: &Path) -> Result<Option<ExifSummary>, DecodeError> {
        Ok(Some(ExifSummary {
            camera_model: Some("MockCam".into()),
            orientation: 1,
            ..Default::default()
        }))
    }
}

#[test]
fn prefetcher_generation_cancellation_and_wakeup_callback() {
    let wakeups = Arc::new(AtomicUsize::new(0));
    let wakeups_cb = Arc::clone(&wakeups);
    let decode_calls = Arc::new(AtomicUsize::new(0));

    let pool = DecodePool::with_decoder(
        Arc::new(SlowMockDecoder {
            delay: Duration::from_millis(35),
            decode_calls: Arc::clone(&decode_calls),
        }),
        PrefetchConfig {
            max_memory_bytes: 64 * 1024 * 1024,
            worker_threads: Some(2),
            prefetch_window: 3,
            preview_file_size_threshold: 0,
            wakeup: Some(Arc::new(move || {
                wakeups_cb.fetch_add(1, Ordering::SeqCst);
            })),
        },
    );

    assert_eq!(pool.worker_count(), 2);

    // Rapid scrubbing: generations 1..=5 queued back-to-back within microseconds!
    for g in 1..=5u64 {
        pool.request_decode(PathBuf::from(format!("scrub_{g}.png")), g, false);
    }

    // Wait for active generation 5 to arrive
    let evt = pool
        .receiver()
        .recv_timeout(Duration::from_secs(2))
        .expect("should receive active generation");

    match evt {
        DecodePoolEvent::ImageDecoded { generation, image } => {
            assert_eq!(generation, 5, "stale generations 1..4 must be canceled");
            assert_eq!(image.source_path, Some(PathBuf::from("scrub_5.png")));
        }
        other => panic!("unexpected event: {other:?}"),
    }

    // Ensure no stale generation leaks afterwards
    std::thread::sleep(Duration::from_millis(80));
    while let Ok(extra) = pool.receiver().try_recv() {
        if let DecodePoolEvent::ImageDecoded { generation, .. } = extra {
            assert_eq!(generation, 5, "stale generation leaked after cancellation");
        }
    }

    assert!(wakeups.load(Ordering::SeqCst) >= 1);

    // Second request for already-cached `scrub_5.png` should hit cache instantaneously
    let calls_before = decode_calls.load(Ordering::SeqCst);
    pool.request_decode(PathBuf::from("scrub_5.png"), 6, false);
    let hit = pool
        .receiver()
        .recv_timeout(Duration::from_millis(200))
        .expect("cache hit");
    match hit {
        DecodePoolEvent::ImageDecoded { generation, .. } => assert_eq!(generation, 6),
        other => panic!("expected cache hit ImageDecoded, got {other:?}"),
    }
    assert_eq!(
        decode_calls.load(Ordering::SeqCst),
        calls_before,
        "cache hit must not invoke decoder again"
    );

    // Lazy EXIF load via pool
    pool.request_exif(PathBuf::from("scrub_5.png"), 6);
    let exif_evt = pool
        .receiver()
        .recv_timeout(Duration::from_secs(1))
        .expect("exif event");
    match exif_evt {
        DecodePoolEvent::ExifLoaded { generation, exif } => {
            assert_eq!(generation, 6);
            assert_eq!(exif.camera_model.as_deref(), Some("MockCam"));
        }
        other => panic!("expected ExifLoaded, got {other:?}"),
    }
}

#[test]
fn prefetcher_real_disk_files_and_default_worker_cap() {
    let dir = std::env::temp_dir().join(format!("vitro_prefetch_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);

    let mut files = Vec::new();
    for i in 0..5u8 {
        let p = dir.join(format!("frame_{i}.png"));
        let png = make_png_rgba8(4, 4, &[i * 50, 100, 200, 255].repeat(16));
        std::fs::write(&p, &png).expect("write test png");
        files.push(p);
    }

    let pool = DecodePool::new(PrefetchConfig::default());
    assert!((2..=6).contains(&pool.worker_count()));

    // First navigate to index 1 -> stationary prefetch [2, 0, 3]
    pool.request_decode(files[1].clone(), 1, false);
    let dir0 = pool.prefetch_around(&files, 1, 1);
    assert_eq!(dir0, PrefetchDirection::Stationary);

    // Wait for frame 1 + prefetched neighbors
    let mut got_active = false;
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while std::time::Instant::now() < deadline {
        if let Ok(DecodePoolEvent::ImageDecoded { generation: 1, .. }) =
            pool.receiver().recv_timeout(Duration::from_millis(100))
        {
            got_active = true;
        }
        if got_active && pool.get_cached(&files[2]).is_some() && pool.cache_stats().0 >= 3 {
            break;
        }
    }
    assert!(got_active, "active image decoded");
    assert!(
        pool.get_cached(&files[2]).is_some(),
        "neighbor N+1 should be prefetched"
    );

    // Step forward twice (1 -> 2 -> 3) -> directional bias flips to Forward!
    let _ = pool.prefetch_around(&files, 2, 2);
    let dir_fwd = pool.prefetch_around(&files, 3, 3);
    assert_eq!(dir_fwd, PrefetchDirection::Forward);

    drop(pool);
    let _ = std::fs::remove_dir_all(&dir);
}

struct BigMockDecoder {
    bytes_per_image: usize,
}

impl ImageDecoder for BigMockDecoder {
    fn decode_file(&self, path: &Path, _load_exif: bool) -> Result<DecodedImage, DecodeError> {
        let side = ((self.bytes_per_image / 4) as f64).sqrt().ceil() as u32;
        let mut img = DecodedImage::from_rgba8(
            side,
            side,
            vec![42u8; (side as usize) * (side as usize) * 4],
            ImageSourceFormat::Png,
            false,
        );
        img.source_path = Some(path.to_path_buf());
        Ok(img)
    }

    fn decode_bytes(
        &self,
        _bytes: &[u8],
        _hint: ImageSourceFormat,
        _load_exif: bool,
    ) -> Result<DecodedImage, DecodeError> {
        Err(DecodeError::UnsupportedFormat("mock".into()))
    }

    fn load_exif(&self, _path: &Path) -> Result<Option<ExifSummary>, DecodeError> {
        Ok(None)
    }
}

#[test]
fn prefetcher_enforces_cache_memory_budget_eviction() {
    // 2 MiB budget, ~1 MiB per image -> cache must evict older entries to stay <= 2 MiB
    let pool = DecodePool::with_decoder(
        Arc::new(BigMockDecoder {
            bytes_per_image: 1024 * 1024,
        }),
        PrefetchConfig {
            max_memory_bytes: 2 * 1024 * 1024,
            worker_threads: Some(2),
            prefetch_window: 2,
            preview_file_size_threshold: 0,
            wakeup: None,
        },
    );

    for g in 1..=5u64 {
        pool.request_decode(PathBuf::from(format!("big_{g}.png")), g, false);
        let ev = pool
            .receiver()
            .recv_timeout(Duration::from_secs(2))
            .expect("big decode");
        assert!(matches!(ev, DecodePoolEvent::ImageDecoded { generation, .. } if generation == g));
    }

    let (count, bytes) = pool.cache_stats();
    assert!(
        count <= 2,
        "expected <= 2 cached images under 2 MiB budget, got {count}"
    );
    assert!(
        bytes <= 2 * 1024 * 1024,
        "cached memory {bytes} exceeded 2 MiB budget"
    );
    assert!(
        pool.get_cached(Path::new("big_5.png")).is_some(),
        "most recent active image must remain resident"
    );
}

#[test]
fn ktx2_rejects_oversized_zstd_length_and_caps_excessive_mip_levels() {
    let dec = HybridDecoder::new();

    // 1. Malformed KTX2 claiming 35 mip levels for a 4x4 image (would overflow `width >> 32` without cap!)
    let mut levels = Vec::new();
    let bc7_block = make_bc7_mode6_solid(100, 150, 200, 255).to_vec();
    for _ in 0..35 {
        levels.push(bc7_block.clone());
    }
    let malformed_mips = make_ktx2_file(4, 4, 146, 0, &levels);
    let img = dec
        .decode_bytes(&malformed_mips, ImageSourceFormat::Ktx2, false)
        .expect("excessive KTX2 mip levels must be capped safely without shift panic");
    // 4x4 image has max_possible_mips = ilog2(4) + 1 = 3 (4x4, 2x2, 1x1)
    assert_eq!(img.mip_count(), 3);
    assert_eq!((img.mips[0].width, img.mips[0].height), (4, 4));
    assert_eq!((img.mips[2].width, img.mips[2].height), (1, 1));

    // 2. Malformed Zstd KTX2 (supercomp = 2) claiming > 256 MiB uncompressed_byte_length -> rejected cleanly!
    let mut zstd_bomb = make_ktx2_file(4, 4, 146, 2, std::slice::from_ref(&bc7_block));
    // Level 0 index entry starts at byte 80: offset (8B), byteLength (8B), uncompressedByteLength (8B at 96..104)
    let huge_len: u64 = 512 * 1024 * 1024;
    zstd_bomb[96..104].copy_from_slice(&huge_len.to_le_bytes());

    let err = dec
        .decode_bytes(&zstd_bomb, ImageSourceFormat::Ktx2, false)
        .expect_err("oversized KTX2 Zstd uncompressed_byte_length must be rejected");
    assert!(
        err.to_string().contains("256 MiB"),
        "expected 256 MiB limit error, got: {err}"
    );
}

#[test]
fn prefetcher_immediate_worker_cache_hit_still_triggers_exif() {
    let decode_calls = Arc::new(AtomicUsize::new(0));
    let pool = DecodePool::with_decoder(
        Arc::new(SlowMockDecoder {
            delay: Duration::from_millis(60),
            decode_calls: Arc::clone(&decode_calls),
        }),
        PrefetchConfig {
            max_memory_bytes: 32 * 1024 * 1024,
            worker_threads: Some(2),
            prefetch_window: 2,
            preview_file_size_threshold: 0,
            wakeup: None,
        },
    );

    let target = PathBuf::from("race_exif_target.jpg");

    // 1. Start a prefetch (load_exif = false) on worker 0 (takes ~60ms)
    pool.schedule_prefetch_targets(Some(target.clone()), vec![target.clone()], 1);
    std::thread::sleep(Duration::from_millis(10));

    // 2. While worker 0 is decoding prefetch (not cached yet!), queue an Immediate request
    //    with `load_exif = true` -> passes caller cache check, waits behind/races into worker,
    //    or hits worker cache right after prefetch completes!
    //    Also test direct caller-side cache hit with `load_exif = true` below.
    let mut got_decoded_g2 = false;
    let mut got_exif_g2 = false;

    // Wait until prefetch populates cache without EXIF
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while std::time::Instant::now() < deadline && pool.get_cached(&target).is_none() {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(pool.get_cached(&target).is_some(), "prefetch cached target");
    assert!(pool.get_cached(&target).unwrap().exif.is_none());

    // Request Immediate with `load_exif = true` on cached target -> must emit BOTH ImageDecoded and ExifLoaded
    pool.request_decode(target.clone(), 2, true);
    let deadline2 = std::time::Instant::now() + Duration::from_secs(2);
    while std::time::Instant::now() < deadline2 && !(got_decoded_g2 && got_exif_g2) {
        if let Ok(ev) = pool.receiver().recv_timeout(Duration::from_millis(100)) {
            match ev {
                DecodePoolEvent::ImageDecoded { generation: 2, .. } => got_decoded_g2 = true,
                DecodePoolEvent::ExifLoaded {
                    generation: 2,
                    exif,
                } => {
                    assert_eq!(exif.camera_model.as_deref(), Some("MockCam"));
                    got_exif_g2 = true;
                }
                _ => {}
            }
        }
    }
    assert!(got_decoded_g2, "expected ImageDecoded for gen 2");
    assert!(
        got_exif_g2,
        "expected ExifLoaded on cache hit when load_exif=true"
    );

    // 3. Also test worker-thread cache-hit race directly: use a 1-worker pool, enqueue prefetch
    //    then immediately enqueue Immediate(load_exif=true) for the SAME path before worker 0
    //    finishes prefetch, so Immediate enters `handle_decode_file` and hits `already_cached`!
    let pool1 = DecodePool::with_decoder(
        Arc::new(SlowMockDecoder {
            delay: Duration::from_millis(40),
            decode_calls: Arc::new(AtomicUsize::new(0)),
        }),
        PrefetchConfig {
            max_memory_bytes: 32 * 1024 * 1024,
            worker_threads: Some(1),
            prefetch_window: 1,
            preview_file_size_threshold: 0,
            wakeup: None,
        },
    );
    let race_path = PathBuf::from("worker_cache_hit_exif.jpg");
    pool1.schedule_prefetch_targets(Some(race_path.clone()), vec![race_path.clone()], 1);
    // Give the single worker 10ms to pick up the prefetch job (it will sleep 40ms then populate cache)
    std::thread::sleep(Duration::from_millis(10));
    // Now queue Immediate(load_exif=true): caller cache check misses (still decoding!), so job goes
    // into `immediate` queue and runs right AFTER prefetch finishes — hitting `already_cached` inside worker!
    pool1.request_decode(race_path, 2, true);

    let mut worker_hit_img = false;
    let mut worker_hit_exif = false;
    let deadline3 = std::time::Instant::now() + Duration::from_secs(2);
    while std::time::Instant::now() < deadline3 && !(worker_hit_img && worker_hit_exif) {
        if let Ok(ev) = pool1.receiver().recv_timeout(Duration::from_millis(100)) {
            match ev {
                DecodePoolEvent::ImageDecoded { generation: 2, .. } => worker_hit_img = true,
                DecodePoolEvent::ExifLoaded {
                    generation: 2,
                    exif,
                } => {
                    assert_eq!(exif.camera_model.as_deref(), Some("MockCam"));
                    worker_hit_exif = true;
                }
                _ => {}
            }
        }
    }
    assert!(worker_hit_img, "expected worker cache-hit ImageDecoded");
    assert!(
        worker_hit_exif,
        "expected worker cache-hit ExifLoaded when load_exif=true"
    );
}

struct ConcurrencyTrackingDecoder {
    delay: Duration,
    bytes_per_image: usize,
    active: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
    calls: Arc<AtomicUsize>,
}

impl ImageDecoder for ConcurrencyTrackingDecoder {
    fn decode_file(&self, path: &Path, _load_exif: bool) -> Result<DecodedImage, DecodeError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let now = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(now, Ordering::SeqCst);
        std::thread::sleep(self.delay);
        self.active.fetch_sub(1, Ordering::SeqCst);

        let side = ((self.bytes_per_image / 4) as f64).sqrt().ceil().max(1.0) as u32;
        let mut img = DecodedImage::from_rgba8(
            side,
            side,
            vec![77u8; (side as usize) * (side as usize) * 4],
            ImageSourceFormat::Png,
            false,
        );
        img.source_path = Some(path.to_path_buf());
        Ok(img)
    }

    fn decode_bytes(
        &self,
        _bytes: &[u8],
        _hint: ImageSourceFormat,
        _load_exif: bool,
    ) -> Result<DecodedImage, DecodeError> {
        Err(DecodeError::UnsupportedFormat("mock".into()))
    }

    fn load_exif(&self, _path: &Path) -> Result<Option<ExifSummary>, DecodeError> {
        Ok(None)
    }
}

#[test]
fn rapid_scrubbing_bounds_concurrency_evicts_out_of_window_and_coalesces_inflight() {
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let calls = Arc::new(AtomicUsize::new(0));

    // 4 worker threads, 4 MiB per image, 16 MiB budget -> rapid scrubbing across 20 files
    let pool = DecodePool::with_decoder(
        Arc::new(ConcurrencyTrackingDecoder {
            delay: Duration::from_millis(25),
            bytes_per_image: 4 * 1024 * 1024,
            active: Arc::clone(&active),
            peak: Arc::clone(&peak),
            calls: Arc::clone(&calls),
        }),
        PrefetchConfig {
            max_memory_bytes: 16 * 1024 * 1024,
            worker_threads: Some(4),
            prefetch_window: 2,
            preview_file_size_threshold: 0,
            wakeup: None,
        },
    );

    let files: Vec<PathBuf> = (0..25)
        .map(|i| PathBuf::from(format!("scrub_ram_{i}.png")))
        .collect();

    // 1. Rapid forward scrub across 20 photos (far exceeding cache budget if unpruned!)
    for idx in 0..20usize {
        let gen = (idx + 1) as u64;
        pool.request_decode(files[idx].clone(), gen, false);
        let targets = vec![files[idx + 1].clone(), files[idx + 2].clone()];
        pool.schedule_prefetch_targets(Some(files[idx].clone()), targets, gen);
        std::thread::sleep(Duration::from_millis(4));
    }

    // Wait for final generation (20) to complete and verify Arc zero-copy sharing with cache.
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    let mut final_img = None;
    while std::time::Instant::now() < deadline {
        if let Ok(DecodePoolEvent::ImageDecoded {
            generation: 20,
            image,
        }) = pool.receiver().recv_timeout(Duration::from_millis(100))
        {
            final_img = Some(image);
            break;
        }
    }
    let final_img = final_img.expect("final scrubbed generation 20 must arrive");
    let cached = pool
        .get_cached(&files[19])
        .expect("final active image must be cached");
    assert!(
        Arc::ptr_eq(&final_img, &cached),
        "ImageDecoded must share the exact Arc allocation with DecodePool cache (zero-copy)"
    );

    // Concurrency must stay strictly bounded (<= 2 concurrent decodes, never saturating all 4 workers!)
    assert!(
        peak.load(Ordering::SeqCst) <= 2,
        "peak concurrent decodes {} exceeded bound of 2",
        peak.load(Ordering::SeqCst)
    );

    // Out-of-window photos (0..18) must already be pruned immediately!
    let (count, bytes) = pool.cache_stats();
    assert!(
        count <= 3,
        "sliding window pruning failed: expected <= 3 cached entries, got {count}"
    );
    assert!(
        bytes <= 16 * 1024 * 1024,
        "cached memory {bytes} exceeded 16 MiB budget"
    );
    assert!(
        pool.get_cached(&files[0]).is_none() && pool.get_cached(&files[10]).is_none(),
        "stale out-of-window photos must be evicted"
    );

    // 2. Coalesce in-flight Prefetch + Immediate for the exact same file (zero duplicate decode!)
    let coalesce_calls = Arc::new(AtomicUsize::new(0));
    let pool2 = DecodePool::with_decoder(
        Arc::new(ConcurrencyTrackingDecoder {
            delay: Duration::from_millis(60),
            bytes_per_image: 64 * 1024,
            active: Arc::new(AtomicUsize::new(0)),
            peak: Arc::new(AtomicUsize::new(0)),
            calls: Arc::clone(&coalesce_calls),
        }),
        PrefetchConfig {
            max_memory_bytes: 8 * 1024 * 1024,
            worker_threads: Some(2),
            prefetch_window: 1,
            preview_file_size_threshold: 0,
            wakeup: None,
        },
    );
    let target = PathBuf::from("coalesce_me.png");
    pool2.schedule_prefetch_targets(Some(target.clone()), vec![target.clone()], 1);
    std::thread::sleep(Duration::from_millis(12));
    pool2.request_decode(target.clone(), 2, false);

    let ev = pool2
        .receiver()
        .recv_timeout(Duration::from_secs(2))
        .expect("coalesced decode must emit ImageDecoded");
    assert!(matches!(
        ev,
        DecodePoolEvent::ImageDecoded { generation: 2, .. }
    ));
    std::thread::sleep(Duration::from_millis(30));
    assert_eq!(
        coalesce_calls.load(Ordering::SeqCst),
        1,
        "in-flight Prefetch + Immediate for the same path must only decode once"
    );

    // 3. Single image larger than entire cache budget must NOT be pinned in cache
    let pool3 = DecodePool::with_decoder(
        Arc::new(BigMockDecoder {
            bytes_per_image: 5 * 1024 * 1024,
        }),
        PrefetchConfig {
            max_memory_bytes: 2 * 1024 * 1024,
            worker_threads: Some(1),
            prefetch_window: 1,
            preview_file_size_threshold: 0,
            wakeup: None,
        },
    );
    pool3.request_decode(PathBuf::from("huge_5mb.png"), 1, false);
    let huge_ev = pool3
        .receiver()
        .recv_timeout(Duration::from_secs(2))
        .expect("huge image still decodes for display");
    assert!(matches!(
        huge_ev,
        DecodePoolEvent::ImageDecoded { generation: 1, .. }
    ));
    assert_eq!(
        pool3.cache_stats(),
        (0, 0),
        "oversized single image exceeding cache budget must not remain pinned in cache"
    );
}
