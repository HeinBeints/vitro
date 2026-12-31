//! Tier 1 Pure-Rust SIMD fast-path decoders: JPEG, PNG (8-bit & 16-bit + color chunks),
//! GIF (full disposal compositing), WebP (static & animated), BMP, and ICO.

use std::io::Cursor;

use vitro_core::{
    AnimationFrame, AnimationFrames, ColorPrimaries, ColorSpaceInfo, DecodedImage,
    ImageSourceFormat, MipLevel, PixelFormat, TransferFunction,
};
use zune_core::bytestream::ZCursor;
use zune_core::colorspace::ColorSpace as ZuneColorSpace;
use zune_core::options::DecoderOptions;
use zune_core::result::DecodingResult;

use crate::bmp_ico;
use crate::float16::{
    f32_to_f16, hlg_to_scrgb_linear, parse_icc_color_space, pq_to_scrgb_linear, srgb_to_linear,
};
use crate::orient::{apply_orientation_rgba8, parse_jpeg_exif_orientation};
use crate::DecodeError;

/// Decodes JPEG using `zune-jpeg` SIMD fast path, honoring EXIF orientation and ICC profiles.
pub fn decode_jpeg(bytes: &[u8]) -> Result<DecodedImage, DecodeError> {
    let _span = vitro_trace::span("decode", "tier1_jpeg");

    let orientation = parse_jpeg_exif_orientation(bytes);
    let options = DecoderOptions::default().jpeg_set_out_colorspace(ZuneColorSpace::RGBA);
    let mut decoder = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(bytes), options);
    decoder
        .decode_headers()
        .map_err(|e| DecodeError::CorruptData(format!("JPEG header error: {e:?}")))?;

    let (w_usize, h_usize) = decoder
        .dimensions()
        .ok_or_else(|| DecodeError::CorruptData("JPEG missing dimensions".into()))?;
    let icc_profile = decoder.icc_profile();

    let raw = decoder
        .decode()
        .map_err(|e| DecodeError::CorruptData(format!("JPEG decode error: {e:?}")))?;

    let out_cs = decoder.output_colorspace().unwrap_or(ZuneColorSpace::RGBA);
    let rgba = convert_zune_u8_to_rgba(raw, out_cs, w_usize, h_usize)?;

    let (width, height, oriented_rgba) =
        apply_orientation_rgba8(w_usize as u32, h_usize as u32, rgba, orientation);

    let color_space = match icc_profile {
        Some(icc) if !icc.is_empty() => parse_icc_color_space(icc),
        _ => ColorSpaceInfo::srgb(),
    };

    let mut img =
        DecodedImage::from_rgba8(width, height, oriented_rgba, ImageSourceFormat::Jpeg, false);
    img.color_space = color_space;
    Ok(img)
}

/// Decodes PNG using `zune-png` SIMD fast path for 8-bit images and `png` crate for
/// 16-bit precision & exotic color types, preserving `iCCP`, `sRGB`, `gAMA`, and `cICP` chunks.
pub fn decode_png(bytes: &[u8]) -> Result<DecodedImage, DecodeError> {
    let _span = vitro_trace::span("decode", "tier1_png");

    let chunk_meta = parse_png_chunk_metadata(bytes);

    // 16-bit PNGs (including HDR PQ/HLG PNGs) use `png` crate without STRIP_16 to retain
    // full tonal precision in `PixelFormat::Rgba16Float` linear light.
    if chunk_meta.bit_depth == 16 {
        return decode_png_16bit(bytes, &chunk_meta);
    }

    // Tier 1 SIMD fast path via `zune-png` for 8-bit / sub-8-bit PNGs
    if let Ok(img) = decode_png_8bit_zune(bytes, &chunk_meta) {
        return Ok(img);
    }

    // Spec-complete pure-Rust fallback via `png` crate
    decode_png_8bit_fallback(bytes, &chunk_meta)
}

fn decode_png_8bit_zune(bytes: &[u8], meta: &PngChunkMeta) -> Result<DecodedImage, DecodeError> {
    let options = DecoderOptions::default().png_set_strip_to_8bit(true);
    let mut decoder = zune_png::PngDecoder::new_with_options(ZCursor::new(bytes), options);
    decoder
        .decode_headers()
        .map_err(|e| DecodeError::CorruptData(format!("PNG header error: {e:?}")))?;

    let (w_usize, h_usize) = decoder
        .dimensions()
        .ok_or_else(|| DecodeError::CorruptData("PNG missing dimensions".into()))?;
    let cs = decoder
        .colorspace()
        .ok_or_else(|| DecodeError::CorruptData("PNG missing colorspace".into()))?;

    let result = decoder
        .decode()
        .map_err(|e| DecodeError::CorruptData(format!("PNG decode error: {e:?}")))?;

    let raw_u8 = match result {
        DecodingResult::U8(v) => v,
        DecodingResult::U16(v) => v.into_iter().map(|s| (s >> 8) as u8).collect(),
        _ => {
            return Err(DecodeError::CorruptData(
                "unexpected PNG pixel buffer type".into(),
            ));
        }
    };

    let rgba = convert_zune_u8_to_rgba(raw_u8, cs, w_usize, h_usize)?;
    let has_alpha = cs.has_alpha() && rgba.as_chunks::<4>().0.iter().any(|px| px[3] < 255);

    let mut img = DecodedImage::from_rgba8(
        w_usize as u32,
        h_usize as u32,
        rgba,
        ImageSourceFormat::Png,
        has_alpha,
    );
    img.color_space = meta.to_color_space_info(false);
    Ok(img)
}

fn decode_png_8bit_fallback(
    bytes: &[u8],
    meta: &PngChunkMeta,
) -> Result<DecodedImage, DecodeError> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder
        .read_info()
        .map_err(|e| DecodeError::CorruptData(format!("PNG fallback header error: {e}")))?;

    let buf_size = reader.output_buffer_size();
    let mut buf = vec![0u8; buf_size];
    let info = reader
        .next_frame(&mut buf)
        .map_err(|e| DecodeError::CorruptData(format!("PNG fallback frame error: {e}")))?;
    buf.truncate(info.buffer_size());

    let w = info.width as usize;
    let h = info.height as usize;
    let rgba = expand_png_u8_to_rgba(&buf, info.color_type, w, h)?;
    let has_alpha = matches!(
        info.color_type,
        png::ColorType::Rgba | png::ColorType::GrayscaleAlpha
    ) && rgba.as_chunks::<4>().0.iter().any(|px| px[3] < 255);

    let mut img = DecodedImage::from_rgba8(
        info.width,
        info.height,
        rgba,
        ImageSourceFormat::Png,
        has_alpha,
    );
    img.color_space = meta.to_color_space_info(false);
    Ok(img)
}

fn decode_png_16bit(bytes: &[u8], meta: &PngChunkMeta) -> Result<DecodedImage, DecodeError> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    // EXPAND expands palette/tRNS/grayscale-alpha cleanly while preserving 16-bit depth!
    decoder.set_transformations(png::Transformations::EXPAND);
    let mut reader = decoder
        .read_info()
        .map_err(|e| DecodeError::CorruptData(format!("16-bit PNG header error: {e}")))?;

    let buf_size = reader.output_buffer_size();
    let mut buf = vec![0u8; buf_size];
    let info = reader
        .next_frame(&mut buf)
        .map_err(|e| DecodeError::CorruptData(format!("16-bit PNG frame error: {e}")))?;
    buf.truncate(info.buffer_size());

    if info.bit_depth != png::BitDepth::Sixteen {
        return decode_png_8bit_fallback(bytes, meta);
    }

    let w = info.width as usize;
    let h = info.height as usize;
    let color_space = meta.to_color_space_info(true);
    let transfer = color_space.transfer;

    let to_linear = |sample_u16: u16| -> f32 {
        let v = sample_u16 as f32 / 65535.0;
        match transfer {
            TransferFunction::Linear => v,
            TransferFunction::Srgb => srgb_to_linear(v),
            TransferFunction::Gamma(g) => v.clamp(0.0, 1.0).powf(g),
            TransferFunction::Pq => pq_to_scrgb_linear(v),
            TransferFunction::Hlg => hlg_to_scrgb_linear(v),
        }
    };

    let mut f16_data = Vec::with_capacity(w * h * 8);
    let mut has_alpha = false;

    let read_be_u16 = |s: &[u8], idx: usize| -> u16 { u16::from_be_bytes([s[idx], s[idx + 1]]) };

    match info.color_type {
        png::ColorType::Rgba => {
            for px in buf.as_chunks::<8>().0.iter().take(w * h) {
                let r = to_linear(read_be_u16(px, 0));
                let g = to_linear(read_be_u16(px, 2));
                let b = to_linear(read_be_u16(px, 4));
                let a_u16 = read_be_u16(px, 6);
                if a_u16 < 65535 {
                    has_alpha = true;
                }
                let a = a_u16 as f32 / 65535.0;
                for c in [r, g, b, a] {
                    f16_data.extend_from_slice(&f32_to_f16(c).to_le_bytes());
                }
            }
        }
        png::ColorType::Rgb => {
            let one_f16 = f32_to_f16(1.0).to_le_bytes();
            for px in buf.as_chunks::<6>().0.iter().take(w * h) {
                let r = to_linear(read_be_u16(px, 0));
                let g = to_linear(read_be_u16(px, 2));
                let b = to_linear(read_be_u16(px, 4));
                f16_data.extend_from_slice(&f32_to_f16(r).to_le_bytes());
                f16_data.extend_from_slice(&f32_to_f16(g).to_le_bytes());
                f16_data.extend_from_slice(&f32_to_f16(b).to_le_bytes());
                f16_data.extend_from_slice(&one_f16);
            }
        }
        png::ColorType::GrayscaleAlpha => {
            for px in buf.as_chunks::<4>().0.iter().take(w * h) {
                let y = to_linear(read_be_u16(px, 0));
                let a_u16 = read_be_u16(px, 2);
                if a_u16 < 65535 {
                    has_alpha = true;
                }
                let a = a_u16 as f32 / 65535.0;
                let y_bytes = f32_to_f16(y).to_le_bytes();
                f16_data.extend_from_slice(&y_bytes);
                f16_data.extend_from_slice(&y_bytes);
                f16_data.extend_from_slice(&y_bytes);
                f16_data.extend_from_slice(&f32_to_f16(a).to_le_bytes());
            }
        }
        png::ColorType::Grayscale => {
            let one_f16 = f32_to_f16(1.0).to_le_bytes();
            for px in buf.as_chunks::<2>().0.iter().take(w * h) {
                let y = to_linear(read_be_u16(px, 0));
                let y_bytes = f32_to_f16(y).to_le_bytes();
                f16_data.extend_from_slice(&y_bytes);
                f16_data.extend_from_slice(&y_bytes);
                f16_data.extend_from_slice(&y_bytes);
                f16_data.extend_from_slice(&one_f16);
            }
        }
        other => {
            return Err(DecodeError::UnsupportedFormat(format!(
                "unsupported 16-bit PNG color type: {other:?}"
            )));
        }
    }

    let row_pitch = PixelFormat::Rgba16Float.row_pitch(info.width);
    Ok(DecodedImage {
        width: info.width,
        height: info.height,
        format: PixelFormat::Rgba16Float,
        container: ImageSourceFormat::Png,
        mips: vec![MipLevel {
            width: info.width,
            height: info.height,
            row_pitch,
            data: f16_data,
        }],
        color_space,
        has_alpha,
        file_size_bytes: 0,
        source_path: None,
        is_preview: false,
        animation: None,
        exif: None,
    })
}

/// Decodes static or animated GIF with full disposal-method compositing and exact frame delays.
pub fn decode_gif(bytes: &[u8]) -> Result<DecodedImage, DecodeError> {
    let _span = vitro_trace::span("decode", "tier1_gif");

    let mut opts = gif::DecodeOptions::new();
    opts.set_color_output(gif::ColorOutput::RGBA);
    let mut decoder = opts
        .read_info(Cursor::new(bytes))
        .map_err(|e| DecodeError::CorruptData(format!("GIF header error: {e}")))?;

    let screen_w = decoder.width() as usize;
    let screen_h = decoder.height() as usize;
    if screen_w == 0 || screen_h == 0 {
        return Err(DecodeError::CorruptData("GIF has zero dimensions".into()));
    }

    let loop_count = match decoder.repeat() {
        gif::Repeat::Infinite => 0,
        gif::Repeat::Finite(n) => u32::from(n),
    };

    let mut canvas = vec![0u8; screen_w * screen_h * 4];
    let mut frames: Vec<AnimationFrame> = Vec::new();
    let mut has_alpha = false;

    while let Some(frame) = decoder
        .read_next_frame()
        .map_err(|e| DecodeError::CorruptData(format!("GIF frame error: {e}")))?
    {
        let prev_snapshot = if frame.dispose == gif::DisposalMethod::Previous {
            Some(canvas.clone())
        } else {
            None
        };

        let left = frame.left as usize;
        let top = frame.top as usize;
        let fw = frame.width as usize;
        let fh = frame.height as usize;

        // Composite frame onto full logical canvas
        for fy in 0..fh {
            let cy = top + fy;
            if cy >= screen_h {
                break;
            }
            for fx in 0..fw {
                let cx = left + fx;
                if cx >= screen_w {
                    break;
                }
                let src_idx = (fy * fw + fx) * 4;
                if src_idx + 4 > frame.buffer.len() {
                    break;
                }
                let a = frame.buffer[src_idx + 3];
                if a != 0 {
                    let dst_idx = (cy * screen_w + cx) * 4;
                    canvas[dst_idx..dst_idx + 4]
                        .copy_from_slice(&frame.buffer[src_idx..src_idx + 4]);
                }
            }
        }

        if !has_alpha && canvas.as_chunks::<4>().0.iter().any(|px| px[3] < 255) {
            has_alpha = true;
        }

        // GIF delay is in centiseconds (1/100 s). Standard convention treats 0 as 100 ms.
        let delay_ms = if frame.delay == 0 {
            100
        } else {
            u32::from(frame.delay) * 10
        };

        frames.push(AnimationFrame {
            width: screen_w as u32,
            height: screen_h as u32,
            delay_ms,
            rgba8: canvas.clone(),
        });

        // Apply disposal method to prepare canvas for the subsequent frame
        match frame.dispose {
            gif::DisposalMethod::Background => {
                for fy in 0..fh {
                    let cy = top + fy;
                    if cy >= screen_h {
                        break;
                    }
                    for fx in 0..fw {
                        let cx = left + fx;
                        if cx >= screen_w {
                            break;
                        }
                        let dst_idx = (cy * screen_w + cx) * 4;
                        canvas[dst_idx..dst_idx + 4].fill(0);
                    }
                }
            }
            gif::DisposalMethod::Previous => {
                if let Some(prev) = prev_snapshot {
                    canvas = prev;
                } else {
                    canvas.fill(0);
                }
            }
            gif::DisposalMethod::Keep | gif::DisposalMethod::Any => {}
        }
    }

    if frames.is_empty() {
        return Err(DecodeError::CorruptData("GIF contains no frames".into()));
    }

    let first_rgba = frames[0].rgba8.clone();
    let mut img = DecodedImage::from_rgba8(
        screen_w as u32,
        screen_h as u32,
        first_rgba,
        ImageSourceFormat::Gif,
        has_alpha,
    );
    if frames.len() > 1 {
        img.animation = Some(AnimationFrames { frames, loop_count });
    }
    Ok(img)
}

/// Decodes static or animated WebP using `image-webp` (VP8, VP8L, alpha, ICC, animation).
pub fn decode_webp(bytes: &[u8]) -> Result<DecodedImage, DecodeError> {
    let _span = vitro_trace::span("decode", "tier1_webp");

    let mut decoder = image_webp::WebPDecoder::new(Cursor::new(bytes))
        .map_err(|e| DecodeError::CorruptData(format!("WebP header error: {e:?}")))?;

    let (width, height) = decoder.dimensions();
    if width == 0 || height == 0 {
        return Err(DecodeError::CorruptData("WebP has zero dimensions".into()));
    }

    let decoder_has_alpha = decoder.has_alpha();
    let bpp = if decoder_has_alpha { 4usize } else { 3usize };
    let buf_size = decoder
        .output_buffer_size()
        .unwrap_or((width as usize) * (height as usize) * bpp);

    let color_space = match decoder.icc_profile() {
        Ok(Some(icc)) if !icc.is_empty() => parse_icc_color_space(icc),
        _ => ColorSpaceInfo::srgb(),
    };

    if decoder.is_animated() && decoder.num_frames() > 1 {
        let num_frames = decoder.num_frames();
        let loop_count = match decoder.loop_count() {
            image_webp::LoopCount::Forever => 0,
            image_webp::LoopCount::Times(n) => u32::from(n.get()),
        };

        let mut frames = Vec::with_capacity(num_frames as usize);
        let mut frame_buf = vec![0u8; buf_size];
        let mut any_transparent = false;

        for _ in 0..num_frames {
            let delay_raw = decoder.read_frame(&mut frame_buf).map_err(|e| {
                DecodeError::CorruptData(format!("WebP animation frame error: {e:?}"))
            })?;
            let rgba8 = if decoder_has_alpha {
                frame_buf.clone()
            } else {
                rgb_to_rgba(&frame_buf, width as usize, height as usize)
            };
            if decoder_has_alpha
                && !any_transparent
                && rgba8.as_chunks::<4>().0.iter().any(|px| px[3] < 255)
            {
                any_transparent = true;
            }
            let delay_ms = if delay_raw == 0 { 100 } else { delay_raw };
            frames.push(AnimationFrame {
                width,
                height,
                delay_ms,
                rgba8,
            });
        }

        let first_rgba = frames[0].rgba8.clone();
        let mut img = DecodedImage::from_rgba8(
            width,
            height,
            first_rgba,
            ImageSourceFormat::WebP,
            any_transparent,
        );
        img.color_space = color_space;
        img.animation = Some(AnimationFrames { frames, loop_count });
        Ok(img)
    } else {
        let mut raw = vec![0u8; buf_size];
        decoder
            .read_image(&mut raw)
            .map_err(|e| DecodeError::CorruptData(format!("WebP decode error: {e:?}")))?;
        let rgba = if decoder_has_alpha {
            raw
        } else {
            rgb_to_rgba(&raw, width as usize, height as usize)
        };
        let has_alpha = decoder_has_alpha && rgba.as_chunks::<4>().0.iter().any(|px| px[3] < 255);
        let mut img =
            DecodedImage::from_rgba8(width, height, rgba, ImageSourceFormat::WebP, has_alpha);
        img.color_space = color_space;
        Ok(img)
    }
}

/// Decodes BMP files via Vitro's pure-Rust BMP/DIB decoder.
pub fn decode_bmp(bytes: &[u8]) -> Result<DecodedImage, DecodeError> {
    let _span = vitro_trace::span("decode", "tier1_bmp");
    bmp_ico::decode_bmp(bytes)
}

/// Decodes ICO/CUR files via Vitro's pure-Rust ICO decoder.
pub fn decode_ico(bytes: &[u8]) -> Result<DecodedImage, DecodeError> {
    let _span = vitro_trace::span("decode", "tier1_ico");
    bmp_ico::decode_ico(bytes)
}

// ---------------------------------------------------------------------------
// PNG Chunk Metadata Scanner (IHDR / iCCP / sRGB / gAMA / cICP)
// ---------------------------------------------------------------------------

#[derive(Default)]
struct PngChunkMeta {
    bit_depth: u8,
    srgb_intent: Option<u8>,
    gamma: Option<f32>,
    icc_profile: Option<Vec<u8>>,
    /// `(primaries, transfer, matrix, full_range)` from PNG `cICP` chunk (HDR10/HLG/P3 PNGs).
    cicp: Option<(u8, u8, u8, u8)>,
}

impl PngChunkMeta {
    fn to_color_space_info(&self, is_16bit: bool) -> ColorSpaceInfo {
        // Priority 1: `cICP` (ISO/IEC 23091-2) takes precedence for modern HDR / wide-gamut PNGs
        if let Some((primaries_id, transfer_id, _, _)) = self.cicp {
            let primaries = match primaries_id {
                1 => ColorPrimaries::Srgb,
                9 => ColorPrimaries::Rec2020,
                11 | 12 => ColorPrimaries::DisplayP3,
                _ => ColorPrimaries::Unknown,
            };
            let (transfer, is_hdr, tf_name) = match transfer_id {
                8 => (TransferFunction::Linear, false, "Linear"),
                13 => (TransferFunction::Srgb, false, "sRGB"),
                16 => (TransferFunction::Pq, true, "PQ HDR"),
                18 => (TransferFunction::Hlg, true, "HLG HDR"),
                _ => (TransferFunction::Srgb, false, "cICP"),
            };
            let prim_name = match primaries {
                ColorPrimaries::Srgb => "BT.709",
                ColorPrimaries::DisplayP3 => "Display P3",
                ColorPrimaries::Rec2020 => "BT.2020",
                _ => "Custom",
            };
            return ColorSpaceInfo {
                primaries,
                transfer,
                is_hdr,
                icc_profile: self.icc_profile.clone(),
                description: format!("{prim_name} {tf_name}"),
            };
        }

        // Priority 2: Embedded `iCCP` profile
        if let Some(ref icc) = self.icc_profile {
            let mut info = parse_icc_color_space(icc.clone());
            if is_16bit && !info.description.contains("16-bit") {
                info.description = format!("{} (16-bit)", info.description);
            }
            return info;
        }

        // Priority 3: `sRGB` chunk
        if self.srgb_intent.is_some() {
            return ColorSpaceInfo {
                primaries: ColorPrimaries::Srgb,
                transfer: TransferFunction::Srgb,
                is_hdr: false,
                icc_profile: None,
                description: if is_16bit {
                    "sRGB (16-bit)".into()
                } else {
                    "sRGB".into()
                },
            };
        }

        // Priority 4: `gAMA` chunk (stored as `gamma * 100_000`; PNG gamma 0.45455 ≈ 1/2.2 sRGB, 1.0 = linear)
        if let Some(file_gamma) = self.gamma {
            if (file_gamma - 1.0).abs() < 0.02 {
                return ColorSpaceInfo {
                    primaries: ColorPrimaries::ScRgbLinear,
                    transfer: TransferFunction::Linear,
                    is_hdr: false,
                    icc_profile: None,
                    description: if is_16bit {
                        "Linear RGB (16-bit gAMA 1.0)".into()
                    } else {
                        "Linear RGB (gAMA 1.0)".into()
                    },
                };
            }
            if (file_gamma - (1.0 / 2.2)).abs() > 0.03 && file_gamma > 0.05 {
                let decode_gamma = (1.0 / file_gamma).clamp(0.2, 5.0);
                return ColorSpaceInfo {
                    primaries: ColorPrimaries::Srgb,
                    transfer: TransferFunction::Gamma(decode_gamma),
                    is_hdr: false,
                    icc_profile: None,
                    description: format!("Gamma {decode_gamma:.2}"),
                };
            }
        }

        let mut info = ColorSpaceInfo::srgb();
        if is_16bit {
            info.description = "sRGB (16-bit)".into();
        }
        info
    }
}

fn parse_png_chunk_metadata(bytes: &[u8]) -> PngChunkMeta {
    let mut meta = PngChunkMeta::default();
    if bytes.len() < 33 || &bytes[0..8] != b"\x89PNG\r\n\x1a\n" {
        return meta;
    }

    let mut pos = 8usize;
    while pos + 12 <= bytes.len() {
        let len = u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
            as usize;
        let chunk_type = &bytes[pos + 4..pos + 8];
        let data_start = pos + 8;
        let Some(data_end) = data_start.checked_add(len) else {
            break;
        };
        if data_end + 4 > bytes.len() {
            break;
        }
        let data = &bytes[data_start..data_end];

        match chunk_type {
            b"IHDR" if data.len() >= 13 => {
                meta.bit_depth = data[8];
            }
            b"sRGB" if !data.is_empty() => {
                meta.srgb_intent = Some(data[0]);
            }
            b"gAMA" if data.len() >= 4 => {
                let raw = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
                if raw > 0 {
                    meta.gamma = Some(raw as f32 / 100_000.0);
                }
            }
            b"cICP" if data.len() >= 4 => {
                meta.cicp = Some((data[0], data[1], data[2], data[3]));
            }
            b"iCCP" => {
                // Format: null-terminated profile name + 1 byte compression method (0=zlib) + zlib stream
                if let Some(nul_pos) = data.iter().position(|&b| b == 0) {
                    if nul_pos + 2 < data.len() && data[nul_pos + 1] == 0 {
                        let compressed = &data[nul_pos + 2..];
                        if let Ok(decompressed) =
                            miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(
                                compressed,
                                4 * 1024 * 1024,
                            )
                        {
                            meta.icc_profile = Some(decompressed);
                        }
                    }
                }
            }
            b"IDAT" | b"IEND" => break,
            _ => {}
        }

        pos = data_end + 4; // skip 4-byte CRC
    }

    meta
}

// ---------------------------------------------------------------------------
// Pixel Format Expansion Helpers
// ---------------------------------------------------------------------------

fn convert_zune_u8_to_rgba(
    raw: Vec<u8>,
    cs: ZuneColorSpace,
    w: usize,
    h: usize,
) -> Result<Vec<u8>, DecodeError> {
    let pixel_count = w.saturating_mul(h);
    match cs {
        ZuneColorSpace::RGBA => {
            if raw.len() < pixel_count * 4 {
                return Err(DecodeError::CorruptData(
                    "truncated RGBA decode output".into(),
                ));
            }
            Ok(raw)
        }
        ZuneColorSpace::RGB => Ok(rgb_to_rgba(&raw, w, h)),
        ZuneColorSpace::Luma => {
            let mut out = Vec::with_capacity(pixel_count * 4);
            for &y in raw.iter().take(pixel_count) {
                out.extend_from_slice(&[y, y, y, 255]);
            }
            Ok(out)
        }
        ZuneColorSpace::LumaA => {
            let mut out = Vec::with_capacity(pixel_count * 4);
            for px in raw.as_chunks::<2>().0.iter().take(pixel_count) {
                out.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
            }
            Ok(out)
        }
        ZuneColorSpace::BGRA => {
            let mut out = raw;
            for px in out.as_chunks_mut::<4>().0.iter_mut().take(pixel_count) {
                px.swap(0, 2);
            }
            Ok(out)
        }
        ZuneColorSpace::BGR => {
            let mut out = Vec::with_capacity(pixel_count * 4);
            for px in raw.as_chunks::<3>().0.iter().take(pixel_count) {
                out.extend_from_slice(&[px[2], px[1], px[0], 255]);
            }
            Ok(out)
        }
        ZuneColorSpace::CMYK | ZuneColorSpace::YCCK => {
            // Adobe JPEG CMYK/YCCK convention: inverted channel values in 0..=255
            let mut out = Vec::with_capacity(pixel_count * 4);
            for px in raw.as_chunks::<4>().0.iter().take(pixel_count) {
                let c = px[0] as u32;
                let m = px[1] as u32;
                let y = px[2] as u32;
                let k = px[3] as u32;
                let r = ((c * k + 127) / 255) as u8;
                let g = ((m * k + 127) / 255) as u8;
                let b = ((y * k + 127) / 255) as u8;
                out.extend_from_slice(&[r, g, b, 255]);
            }
            Ok(out)
        }
        other => Err(DecodeError::UnsupportedFormat(format!(
            "unsupported decoded colorspace: {other:?}"
        ))),
    }
}

fn expand_png_u8_to_rgba(
    raw: &[u8],
    color_type: png::ColorType,
    w: usize,
    h: usize,
) -> Result<Vec<u8>, DecodeError> {
    let pixel_count = w.saturating_mul(h);
    match color_type {
        png::ColorType::Rgba => Ok(raw[..pixel_count * 4].to_vec()),
        png::ColorType::Rgb => Ok(rgb_to_rgba(raw, w, h)),
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity(pixel_count * 4);
            for &y in raw.iter().take(pixel_count) {
                out.extend_from_slice(&[y, y, y, 255]);
            }
            Ok(out)
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity(pixel_count * 4);
            for px in raw.as_chunks::<2>().0.iter().take(pixel_count) {
                out.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
            }
            Ok(out)
        }
        other => Err(DecodeError::UnsupportedFormat(format!(
            "unexpected expanded PNG color type: {other:?}"
        ))),
    }
}

fn rgb_to_rgba(rgb: &[u8], w: usize, h: usize) -> Vec<u8> {
    let pixel_count = w.saturating_mul(h);
    let mut out = Vec::with_capacity(pixel_count * 4);
    for px in rgb.as_chunks::<3>().0.iter().take(pixel_count) {
        out.extend_from_slice(&[px[0], px[1], px[2], 255]);
    }
    out
}
