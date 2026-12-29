//! Tier 3 Lazy Option 2 Game-Dev & HDR texture decoders:
//! - `.exr` (`exr` → `Rgba16Float` linear HDR)
//! - `.hdr` (`zune-hdr` → `Rgba16Float` linear HDR)
//! - `.tga` (pure-Rust TGA 1.0/2.0 decoder)
//! - `.dds` (`ddsfile` → direct BC1–BC7 block-compressed mip-chain pass-through + uncompressed)
//! - `.ktx2` (`ktx2` → direct compressed/uncompressed mip-chain pass-through + Zstd/Zlib supercompression)

use std::io::{Cursor, Read};

use ddsfile::{D3DFormat, Dds, DxgiFormat};
use vitro_core::{
    ColorPrimaries, ColorSpaceInfo, DecodedImage, ImageSourceFormat, MipLevel, PixelFormat,
    TransferFunction,
};
use zune_core::bytestream::ZCursor;

use crate::float16::f32_to_f16;
use crate::DecodeError;

// ---------------------------------------------------------------------------
// OpenEXR (.exr) -> RGBA16F Linear HDR
// ---------------------------------------------------------------------------

/// Decodes an OpenEXR image directly into a tightly-packed `Rgba16Float` linear HDR buffer.
pub fn decode_exr(bytes: &[u8]) -> Result<DecodedImage, DecodeError> {
    let _span = vitro_trace::span("decode", "tier3_exr");

    use exr::prelude::*;

    let image = read()
        .no_deep_data()
        .largest_resolution_level()
        .rgba_channels(
            |resolution, _channels| {
                let w = resolution.width();
                let h = resolution.height();
                (w, h, vec![0u8; w * h * 8], false)
            },
            |(w, _h, buf, has_alpha), pos, (r, g, b, a): (f32, f32, f32, f32)| {
                let idx = (pos.y() * *w + pos.x()) * 8;
                if a < 0.999 {
                    *has_alpha = true;
                }
                buf[idx..idx + 2].copy_from_slice(&f32_to_f16(r).to_le_bytes());
                buf[idx + 2..idx + 4].copy_from_slice(&f32_to_f16(g).to_le_bytes());
                buf[idx + 4..idx + 6].copy_from_slice(&f32_to_f16(b).to_le_bytes());
                buf[idx + 6..idx + 8].copy_from_slice(&f32_to_f16(a).to_le_bytes());
            },
        )
        .first_valid_layer()
        .all_attributes()
        .from_buffered(Cursor::new(bytes))
        .map_err(|e| DecodeError::CorruptData(format!("OpenEXR decode error: {e}")))?;

    let (w, h, data, has_alpha) = image.layer_data.channel_data.pixels;
    if w == 0 || h == 0 {
        return Err(DecodeError::CorruptData(
            "OpenEXR has zero dimensions".into(),
        ));
    }

    let width = w as u32;
    let height = h as u32;
    let row_pitch = PixelFormat::Rgba16Float.row_pitch(width);

    Ok(DecodedImage {
        width,
        height,
        format: PixelFormat::Rgba16Float,
        container: ImageSourceFormat::Exr,
        mips: vec![MipLevel {
            width,
            height,
            row_pitch,
            data,
        }],
        color_space: ColorSpaceInfo {
            primaries: ColorPrimaries::ScRgbLinear,
            transfer: TransferFunction::Linear,
            is_hdr: true,
            icc_profile: None,
            description: "OpenEXR Linear HDR (16F)".into(),
        },
        has_alpha,
        file_size_bytes: 0,
        source_path: None,
        is_preview: false,
        animation: None,
        exif: None,
    })
}

// ---------------------------------------------------------------------------
// Radiance HDR (.hdr / RGBE) -> RGBA16F Linear HDR
// ---------------------------------------------------------------------------

/// Decodes a Radiance RGBE `.hdr` image into `Rgba16Float` linear float buffer.
pub fn decode_hdr(bytes: &[u8]) -> Result<DecodedImage, DecodeError> {
    let _span = vitro_trace::span("decode", "tier3_hdr");

    let mut decoder = zune_hdr::HdrDecoder::new(ZCursor::new(bytes));
    decoder
        .decode_headers()
        .map_err(|e| DecodeError::CorruptData(format!("Radiance HDR header error: {e:?}")))?;

    let (w, h) = decoder
        .dimensions()
        .ok_or_else(|| DecodeError::CorruptData("Radiance HDR missing dimensions".into()))?;
    if w == 0 || h == 0 {
        return Err(DecodeError::CorruptData(
            "Radiance HDR has zero dimensions".into(),
        ));
    }

    let rgb_f32 = decoder
        .decode()
        .map_err(|e| DecodeError::CorruptData(format!("Radiance HDR decode error: {e:?}")))?;

    let pixel_count = w * h;
    let mut data = Vec::with_capacity(pixel_count * 8);
    let one_f16 = f32_to_f16(1.0).to_le_bytes();

    if rgb_f32.len() >= pixel_count * 4 {
        for px in rgb_f32.as_chunks::<4>().0.iter().take(pixel_count) {
            data.extend_from_slice(&f32_to_f16(px[0]).to_le_bytes());
            data.extend_from_slice(&f32_to_f16(px[1]).to_le_bytes());
            data.extend_from_slice(&f32_to_f16(px[2]).to_le_bytes());
            data.extend_from_slice(&f32_to_f16(px[3]).to_le_bytes());
        }
    } else if rgb_f32.len() >= pixel_count * 3 {
        for px in rgb_f32.as_chunks::<3>().0.iter().take(pixel_count) {
            data.extend_from_slice(&f32_to_f16(px[0]).to_le_bytes());
            data.extend_from_slice(&f32_to_f16(px[1]).to_le_bytes());
            data.extend_from_slice(&f32_to_f16(px[2]).to_le_bytes());
            data.extend_from_slice(&one_f16);
        }
    } else {
        return Err(DecodeError::CorruptData(
            "Radiance HDR decoded buffer shorter than image dimensions".into(),
        ));
    }

    let width = w as u32;
    let height = h as u32;
    let row_pitch = PixelFormat::Rgba16Float.row_pitch(width);

    Ok(DecodedImage {
        width,
        height,
        format: PixelFormat::Rgba16Float,
        container: ImageSourceFormat::Hdr,
        mips: vec![MipLevel {
            width,
            height,
            row_pitch,
            data,
        }],
        color_space: ColorSpaceInfo {
            primaries: ColorPrimaries::ScRgbLinear,
            transfer: TransferFunction::Linear,
            is_hdr: true,
            icc_profile: None,
            description: "Radiance RGBE Linear HDR".into(),
        },
        has_alpha: false,
        file_size_bytes: 0,
        source_path: None,
        is_preview: false,
        animation: None,
        exif: None,
    })
}

// ---------------------------------------------------------------------------
// Truevision TGA (.tga) — Pure-Rust Full Spec Decoder
// ---------------------------------------------------------------------------

/// Decodes Truevision TGA (uncompressed & RLE: color-mapped, true-color 15/16/24/32-bit, grayscale).
pub fn decode_tga(bytes: &[u8]) -> Result<DecodedImage, DecodeError> {
    let _span = vitro_trace::span("decode", "tier3_tga");

    if bytes.len() < 18 {
        return Err(DecodeError::CorruptData("TGA header too short".into()));
    }

    let id_len = bytes[0] as usize;
    let color_map_type = bytes[1];
    let image_type = bytes[2];
    let color_map_first = u16::from_le_bytes([bytes[3], bytes[4]]) as usize;
    let color_map_len = u16::from_le_bytes([bytes[5], bytes[6]]) as usize;
    let color_map_depth = bytes[7];
    let width = u16::from_le_bytes([bytes[12], bytes[13]]) as usize;
    let height = u16::from_le_bytes([bytes[14], bytes[15]]) as usize;
    let pixel_depth = bytes[16];
    let descriptor = bytes[17];

    if width == 0 || height == 0 {
        return Err(DecodeError::CorruptData("TGA has zero dimensions".into()));
    }

    let alpha_bits = descriptor & 0x0F;
    let right_to_left = (descriptor & 0x10) != 0;
    let top_to_bottom = (descriptor & 0x20) != 0;

    let is_rle = matches!(image_type, 9..=11);
    let base_type = match image_type {
        1 | 9 => 1u8,  // Color-mapped
        2 | 10 => 2u8, // True-color
        3 | 11 => 3u8, // Grayscale
        other => {
            return Err(DecodeError::UnsupportedFormat(format!(
                "unsupported TGA image type: {other}"
            )));
        }
    };

    let bytes_per_pixel = match pixel_depth {
        8 => 1usize,
        15 | 16 => 2usize,
        24 => 3usize,
        32 => 4usize,
        other => {
            return Err(DecodeError::UnsupportedFormat(format!(
                "unsupported TGA bit depth: {other}"
            )));
        }
    };

    let mut pos = 18usize.saturating_add(id_len);
    if pos > bytes.len() {
        return Err(DecodeError::CorruptData("TGA ID field truncated".into()));
    }

    // Parse optional color map
    let mut palette: Vec<[u8; 4]> = Vec::new();
    if color_map_type == 1 {
        let cmap_bpp = match color_map_depth {
            15 | 16 => 2usize,
            24 => 3usize,
            32 => 4usize,
            other => {
                return Err(DecodeError::UnsupportedFormat(format!(
                    "unsupported TGA color-map depth: {other}"
                )));
            }
        };
        let cmap_bytes = color_map_len.saturating_mul(cmap_bpp);
        if pos + cmap_bytes > bytes.len() {
            return Err(DecodeError::CorruptData("TGA color map truncated".into()));
        }
        palette.reserve(color_map_len);
        for i in 0..color_map_len {
            let entry = &bytes[pos + i * cmap_bpp..pos + (i + 1) * cmap_bpp];
            palette.push(decode_tga_color_entry(
                entry,
                color_map_depth,
                alpha_bits > 0,
            ));
        }
        pos += cmap_bytes;
    } else if color_map_type != 0 {
        return Err(DecodeError::CorruptData(format!(
            "invalid TGA color map type: {color_map_type}"
        )));
    }

    let pixel_count = width * height;
    let mut raw_pixels = Vec::with_capacity(pixel_count * bytes_per_pixel);

    if !is_rle {
        let needed = pixel_count * bytes_per_pixel;
        if pos + needed > bytes.len() {
            return Err(DecodeError::CorruptData("TGA pixel data truncated".into()));
        }
        raw_pixels.extend_from_slice(&bytes[pos..pos + needed]);
    } else {
        while raw_pixels.len() < pixel_count * bytes_per_pixel {
            if pos >= bytes.len() {
                return Err(DecodeError::CorruptData("TGA RLE stream truncated".into()));
            }
            let packet = bytes[pos];
            pos += 1;
            let count = ((packet & 0x7F) as usize) + 1;
            if (packet & 0x80) != 0 {
                // Run-length packet
                if pos + bytes_per_pixel > bytes.len() {
                    return Err(DecodeError::CorruptData("TGA RLE run truncated".into()));
                }
                let sample = &bytes[pos..pos + bytes_per_pixel];
                pos += bytes_per_pixel;
                for _ in 0..count {
                    if raw_pixels.len() >= pixel_count * bytes_per_pixel {
                        break;
                    }
                    raw_pixels.extend_from_slice(sample);
                }
            } else {
                // Raw packet
                let run_bytes = count * bytes_per_pixel;
                if pos + run_bytes > bytes.len() {
                    return Err(DecodeError::CorruptData("TGA RLE literal truncated".into()));
                }
                let remaining = pixel_count * bytes_per_pixel - raw_pixels.len();
                let take = run_bytes.min(remaining);
                raw_pixels.extend_from_slice(&bytes[pos..pos + take]);
                pos += run_bytes;
            }
        }
    }

    let mut rgba = vec![0u8; pixel_count * 4];
    let mut any_nonzero_alpha = false;
    let mut any_non255_alpha = false;

    for y in 0..height {
        let dst_y = if top_to_bottom { y } else { height - 1 - y };
        for x in 0..width {
            let dst_x = if right_to_left { width - 1 - x } else { x };
            let src_off = (y * width + x) * bytes_per_pixel;
            let sample = &raw_pixels[src_off..src_off + bytes_per_pixel];

            let px = match base_type {
                1 => {
                    let idx = match bytes_per_pixel {
                        1 => sample[0] as usize,
                        2 => u16::from_le_bytes([sample[0], sample[1]]) as usize,
                        _ => 0,
                    };
                    let mapped = idx.saturating_sub(color_map_first);
                    palette.get(mapped).copied().unwrap_or([0, 0, 0, 255])
                }
                2 => {
                    decode_tga_color_entry(sample, pixel_depth, alpha_bits > 0 || pixel_depth == 32)
                }
                3 => match bytes_per_pixel {
                    1 => [sample[0], sample[0], sample[0], 255],
                    2 => [sample[0], sample[0], sample[0], sample[1]],
                    _ => [0, 0, 0, 255],
                },
                _ => [0, 0, 0, 255],
            };

            if px[3] != 0 {
                any_nonzero_alpha = true;
            }
            if px[3] != 255 {
                any_non255_alpha = true;
            }

            let dst_off = (dst_y * width + dst_x) * 4;
            rgba[dst_off..dst_off + 4].copy_from_slice(&px);
        }
    }

    // Handle 32-bit TGA files authored with alpha_bits == 0 and zeroed alpha bytes
    let has_alpha = if pixel_depth == 32 && alpha_bits == 0 && !any_nonzero_alpha {
        for px in rgba.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        false
    } else {
        any_non255_alpha
    };

    Ok(DecodedImage::from_rgba8(
        width as u32,
        height as u32,
        rgba,
        ImageSourceFormat::Tga,
        has_alpha,
    ))
}

#[inline]
fn decode_tga_color_entry(sample: &[u8], depth: u8, use_alpha: bool) -> [u8; 4] {
    match depth {
        15 | 16 => {
            let v = u16::from_le_bytes([sample[0], sample[1]]);
            let r5 = ((v >> 10) & 0x1F) as u8;
            let g5 = ((v >> 5) & 0x1F) as u8;
            let b5 = (v & 0x1F) as u8;
            let r = (r5 << 3) | (r5 >> 2);
            let g = (g5 << 3) | (g5 >> 2);
            let b = (b5 << 3) | (b5 >> 2);
            let a = if depth == 16 && use_alpha {
                if (v & 0x8000) != 0 {
                    255
                } else {
                    0
                }
            } else {
                255
            };
            [r, g, b, a]
        }
        24 => [sample[2], sample[1], sample[0], 255],
        32 => [sample[2], sample[1], sample[0], sample[3]],
        _ => [0, 0, 0, 255],
    }
}

// ---------------------------------------------------------------------------
// DirectDraw Surface (.dds) — Direct BC1-BC7 Mip-Chain Pass-Through + Uncompressed
// ---------------------------------------------------------------------------

enum DdsLayout {
    Direct(PixelFormat),
    Bgra8UnormToRgba8,
    Bgrx8ToRgba8,
    Rgba32FToRgba16F,
    R8ToRgba8,
}

/// Decodes a `.dds` texture with ZERO CPU decompression for BC1–BC7 block-compressed
/// formats and preserves the full mipmap chain for direct D3D11 VRAM upload.
pub fn decode_dds(bytes: &[u8]) -> Result<DecodedImage, DecodeError> {
    let _span = vitro_trace::span("decode", "tier3_dds");

    let dds = Dds::read(&mut Cursor::new(bytes))
        .map_err(|e| DecodeError::CorruptData(format!("DDS parse error: {e}")))?;

    let width = dds.get_width();
    let height = dds.get_height();
    if width == 0 || height == 0 {
        return Err(DecodeError::CorruptData("DDS has zero dimensions".into()));
    }

    let layout = resolve_dds_layout(&dds)?;
    let output_format = match layout {
        DdsLayout::Direct(fmt) => fmt,
        DdsLayout::Bgra8UnormToRgba8 | DdsLayout::Bgrx8ToRgba8 | DdsLayout::R8ToRgba8 => {
            PixelFormat::Rgba8Unorm
        }
        DdsLayout::Rgba32FToRgba16F => PixelFormat::Rgba16Float,
    };

    let raw_layer0 = dds
        .get_data(0)
        .map_err(|e| DecodeError::CorruptData(format!("DDS layer 0 error: {e}")))?;

    let declared_mips = dds.get_num_mipmap_levels().max(1);
    let max_possible_mips = (width.max(height).ilog2() + 1).max(1);
    let mip_count = declared_mips.min(max_possible_mips);

    let mut mips = Vec::with_capacity(mip_count as usize);
    let mut offset = 0usize;

    for level in 0..mip_count {
        let mw = (width >> level).max(1);
        let mh = (height >> level).max(1);

        let src_bytes = match layout {
            DdsLayout::Direct(fmt) => fmt.surface_byte_size(mw, mh),
            DdsLayout::Bgra8UnormToRgba8 | DdsLayout::Bgrx8ToRgba8 => {
                (mw as usize) * (mh as usize) * 4
            }
            DdsLayout::Rgba32FToRgba16F => (mw as usize) * (mh as usize) * 16,
            DdsLayout::R8ToRgba8 => (mw as usize) * (mh as usize),
        };

        if offset + src_bytes > raw_layer0.len() {
            if level == 0 {
                return Err(DecodeError::CorruptData(format!(
                    "DDS mip 0 truncated: needed {src_bytes} bytes, got {}",
                    raw_layer0.len().saturating_sub(offset)
                )));
            }
            // Stop cleanly if trailing tiny mips are absent
            break;
        }

        let slice = &raw_layer0[offset..offset + src_bytes];
        offset += src_bytes;

        let mip_data = match layout {
            DdsLayout::Direct(_) => slice.to_vec(),
            DdsLayout::Bgra8UnormToRgba8 => {
                let mut out = slice.to_vec();
                for px in out.as_chunks_mut::<4>().0 {
                    px.swap(0, 2);
                }
                out
            }
            DdsLayout::Bgrx8ToRgba8 => {
                let mut out = Vec::with_capacity(slice.len());
                for px in slice.as_chunks::<4>().0 {
                    out.extend_from_slice(&[px[2], px[1], px[0], 255]);
                }
                out
            }
            DdsLayout::Rgba32FToRgba16F => convert_rgba32f_to_rgba16f(slice),
            DdsLayout::R8ToRgba8 => {
                let mut out = Vec::with_capacity(slice.len() * 4);
                for &r in slice {
                    out.extend_from_slice(&[r, r, r, 255]);
                }
                out
            }
        };

        mips.push(MipLevel {
            width: mw,
            height: mh,
            row_pitch: output_format.row_pitch(mw),
            data: mip_data,
        });
    }

    let color_space = texture_color_space(output_format, "DDS");
    let has_alpha = format_has_alpha(output_format, &mips[0].data);

    Ok(DecodedImage {
        width,
        height,
        format: output_format,
        container: ImageSourceFormat::Dds,
        mips,
        color_space,
        has_alpha,
        file_size_bytes: 0,
        source_path: None,
        is_preview: false,
        animation: None,
        exif: None,
    })
}

fn resolve_dds_layout(dds: &Dds) -> Result<DdsLayout, DecodeError> {
    if let Some(dxgi) = dds.get_dxgi_format() {
        return match dxgi {
            DxgiFormat::BC1_UNorm | DxgiFormat::BC1_Typeless => {
                Ok(DdsLayout::Direct(PixelFormat::Bc1Unorm))
            }
            DxgiFormat::BC1_UNorm_sRGB => Ok(DdsLayout::Direct(PixelFormat::Bc1UnormSrgb)),
            DxgiFormat::BC2_UNorm | DxgiFormat::BC2_Typeless => {
                Ok(DdsLayout::Direct(PixelFormat::Bc2Unorm))
            }
            DxgiFormat::BC2_UNorm_sRGB => Ok(DdsLayout::Direct(PixelFormat::Bc2UnormSrgb)),
            DxgiFormat::BC3_UNorm | DxgiFormat::BC3_Typeless => {
                Ok(DdsLayout::Direct(PixelFormat::Bc3Unorm))
            }
            DxgiFormat::BC3_UNorm_sRGB => Ok(DdsLayout::Direct(PixelFormat::Bc3UnormSrgb)),
            DxgiFormat::BC4_UNorm | DxgiFormat::BC4_Typeless => {
                Ok(DdsLayout::Direct(PixelFormat::Bc4Unorm))
            }
            DxgiFormat::BC4_SNorm => Ok(DdsLayout::Direct(PixelFormat::Bc4Snorm)),
            DxgiFormat::BC5_UNorm | DxgiFormat::BC5_Typeless => {
                Ok(DdsLayout::Direct(PixelFormat::Bc5Unorm))
            }
            DxgiFormat::BC5_SNorm => Ok(DdsLayout::Direct(PixelFormat::Bc5Snorm)),
            DxgiFormat::BC6H_UF16 | DxgiFormat::BC6H_Typeless => {
                Ok(DdsLayout::Direct(PixelFormat::Bc6hUf16))
            }
            DxgiFormat::BC6H_SF16 => Ok(DdsLayout::Direct(PixelFormat::Bc6hSf16)),
            DxgiFormat::BC7_UNorm | DxgiFormat::BC7_Typeless => {
                Ok(DdsLayout::Direct(PixelFormat::Bc7Unorm))
            }
            DxgiFormat::BC7_UNorm_sRGB => Ok(DdsLayout::Direct(PixelFormat::Bc7UnormSrgb)),
            DxgiFormat::R8G8B8A8_UNorm_sRGB => Ok(DdsLayout::Direct(PixelFormat::Rgba8UnormSrgb)),
            DxgiFormat::R8G8B8A8_UNorm | DxgiFormat::R8G8B8A8_Typeless => {
                Ok(DdsLayout::Direct(PixelFormat::Rgba8Unorm))
            }
            DxgiFormat::B8G8R8A8_UNorm_sRGB => Ok(DdsLayout::Direct(PixelFormat::Bgra8UnormSrgb)),
            DxgiFormat::B8G8R8A8_UNorm | DxgiFormat::B8G8R8A8_Typeless => {
                Ok(DdsLayout::Bgra8UnormToRgba8)
            }
            DxgiFormat::B8G8R8X8_UNorm
            | DxgiFormat::B8G8R8X8_UNorm_sRGB
            | DxgiFormat::B8G8R8X8_Typeless => Ok(DdsLayout::Bgrx8ToRgba8),
            DxgiFormat::R16G16B16A16_Float => Ok(DdsLayout::Direct(PixelFormat::Rgba16Float)),
            DxgiFormat::R32G32B32A32_Float => Ok(DdsLayout::Rgba32FToRgba16F),
            DxgiFormat::R8_UNorm | DxgiFormat::A8_UNorm => Ok(DdsLayout::R8ToRgba8),
            other => Err(DecodeError::UnsupportedFormat(format!(
                "unsupported DDS DXGI format: {other:?}"
            ))),
        };
    }

    if let Some(d3d) = dds.get_d3d_format() {
        return match d3d {
            D3DFormat::DXT1 => Ok(DdsLayout::Direct(PixelFormat::Bc1Unorm)),
            D3DFormat::DXT2 | D3DFormat::DXT3 => Ok(DdsLayout::Direct(PixelFormat::Bc2Unorm)),
            D3DFormat::DXT4 | D3DFormat::DXT5 => Ok(DdsLayout::Direct(PixelFormat::Bc3Unorm)),
            D3DFormat::A8B8G8R8 => Ok(DdsLayout::Direct(PixelFormat::Rgba8Unorm)),
            D3DFormat::A8R8G8B8 => Ok(DdsLayout::Bgra8UnormToRgba8),
            D3DFormat::X8R8G8B8 | D3DFormat::X8B8G8R8 => Ok(DdsLayout::Bgrx8ToRgba8),
            D3DFormat::A16B16G16R16F => Ok(DdsLayout::Direct(PixelFormat::Rgba16Float)),
            D3DFormat::A32B32G32R32F => Ok(DdsLayout::Rgba32FToRgba16F),
            D3DFormat::L8 => Ok(DdsLayout::R8ToRgba8),
            other => Err(DecodeError::UnsupportedFormat(format!(
                "unsupported legacy DDS D3DFormat: {other:?}"
            ))),
        };
    }

    // Check legacy FourCC directly for ATI1/ATI2/BC4/BC5
    if let Some(fourcc) = dds.header.spf.fourcc.as_ref() {
        let code = fourcc.0.to_le_bytes();
        return match &code {
            b"ATI1" | b"BC4U" => Ok(DdsLayout::Direct(PixelFormat::Bc4Unorm)),
            b"BC4S" => Ok(DdsLayout::Direct(PixelFormat::Bc4Snorm)),
            b"ATI2" | b"BC5U" => Ok(DdsLayout::Direct(PixelFormat::Bc5Unorm)),
            b"BC5S" => Ok(DdsLayout::Direct(PixelFormat::Bc5Snorm)),
            _ => Err(DecodeError::UnsupportedFormat(format!(
                "unsupported DDS FourCC: {:?}",
                String::from_utf8_lossy(&code)
            ))),
        };
    }

    Err(DecodeError::UnsupportedFormat(
        "DDS file has unrecognized pixel format".into(),
    ))
}

// ---------------------------------------------------------------------------
// Khronos Texture 2 (.ktx2) — Direct Mip-Chain Pass-Through + Zstd/Zlib Supercompression
// ---------------------------------------------------------------------------

enum Ktx2Layout {
    Direct(PixelFormat),
    Bgra8UnormToRgba8,
    Rgba32FToRgba16F,
}

/// Decodes a `.ktx2` container with direct BC1–BC7 / RGBA mip-chain pass-through and
/// pure-Rust Zstandard (`ruzstd`) / Zlib (`miniz_oxide`) supercompression support.
pub fn decode_ktx2(bytes: &[u8]) -> Result<DecodedImage, DecodeError> {
    let _span = vitro_trace::span("decode", "tier3_ktx2");

    let reader = ktx2::Reader::new(bytes)
        .map_err(|e| DecodeError::CorruptData(format!("KTX2 parse error: {e:?}")))?;
    let header = reader.header();

    let width = header.pixel_width;
    let height = header.pixel_height.max(1);
    if width == 0 {
        return Err(DecodeError::CorruptData("KTX2 has zero width".into()));
    }

    let vk_format = header.format.ok_or_else(|| {
        DecodeError::UnsupportedFormat(
            "KTX2 uses BasisU/UASTC (VK_FORMAT_UNDEFINED) which requires transcoding".into(),
        )
    })?;
    let layout = resolve_ktx2_layout(vk_format)?;
    let output_format = match layout {
        Ktx2Layout::Direct(fmt) => fmt,
        Ktx2Layout::Bgra8UnormToRgba8 => PixelFormat::Rgba8Unorm,
        Ktx2Layout::Rgba32FToRgba16F => PixelFormat::Rgba16Float,
    };

    const MAX_KTX2_LEVEL_BYTES: usize = 256 * 1024 * 1024;

    let supercomp = header.supercompression_scheme;
    let max_possible_mips = (width.max(height).ilog2() + 1).max(1) as usize;
    let capped_levels = (header.level_count.max(1) as usize).min(max_possible_mips);
    let mut mips = Vec::with_capacity(capped_levels);

    for (level_idx, level) in reader.levels().take(max_possible_mips).enumerate() {
        let mw = (width >> level_idx).max(1);
        let mh = (height >> level_idx).max(1);

        let decompressed: Vec<u8> = match supercomp {
            None => level.data.to_vec(),
            Some(ktx2::SupercompressionScheme::Zstandard) => {
                if level.uncompressed_byte_length > MAX_KTX2_LEVEL_BYTES as u64 {
                    return Err(DecodeError::CorruptData(format!(
                        "KTX2 Zstd mip {level_idx} uncompressed length ({} bytes) exceeds 256 MiB limit",
                        level.uncompressed_byte_length
                    )));
                }
                let decoder = ruzstd::StreamingDecoder::new(Cursor::new(level.data))
                    .map_err(|e| DecodeError::CorruptData(format!("KTX2 Zstd init error: {e}")))?;
                let reserve = (level.uncompressed_byte_length as usize).min(16 * 1024 * 1024);
                let mut out = Vec::with_capacity(reserve);
                decoder
                    .take((MAX_KTX2_LEVEL_BYTES + 1) as u64)
                    .read_to_end(&mut out)
                    .map_err(|e| {
                        DecodeError::CorruptData(format!("KTX2 Zstd decompress error: {e}"))
                    })?;
                if out.len() > MAX_KTX2_LEVEL_BYTES {
                    return Err(DecodeError::CorruptData(format!(
                        "KTX2 Zstd mip {level_idx} decompressed payload exceeds 256 MiB limit"
                    )));
                }
                out
            }
            Some(ktx2::SupercompressionScheme::ZLIB) => {
                miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(
                    level.data,
                    MAX_KTX2_LEVEL_BYTES,
                )
                .map_err(|e| {
                    DecodeError::CorruptData(format!("KTX2 Zlib decompress error: {e:?}"))
                })?
            }
            Some(other) => {
                return Err(DecodeError::UnsupportedFormat(format!(
                    "unsupported KTX2 supercompression scheme: {other:?}"
                )));
            }
        };

        // Take only face 0 / layer 0 slice if cubemap or array texture
        let needed_src = match layout {
            Ktx2Layout::Direct(fmt) => fmt.surface_byte_size(mw, mh),
            Ktx2Layout::Bgra8UnormToRgba8 => (mw as usize) * (mh as usize) * 4,
            Ktx2Layout::Rgba32FToRgba16F => (mw as usize) * (mh as usize) * 16,
        };
        if decompressed.len() < needed_src {
            return Err(DecodeError::CorruptData(format!(
                "KTX2 mip {level_idx} truncated: needed {needed_src} bytes, got {}",
                decompressed.len()
            )));
        }
        let face0 = &decompressed[..needed_src];

        let mip_data = match layout {
            Ktx2Layout::Direct(_) => face0.to_vec(),
            Ktx2Layout::Bgra8UnormToRgba8 => {
                let mut out = face0.to_vec();
                for px in out.as_chunks_mut::<4>().0 {
                    px.swap(0, 2);
                }
                out
            }
            Ktx2Layout::Rgba32FToRgba16F => convert_rgba32f_to_rgba16f(face0),
        };

        mips.push(MipLevel {
            width: mw,
            height: mh,
            row_pitch: output_format.row_pitch(mw),
            data: mip_data,
        });
    }

    if mips.is_empty() {
        return Err(DecodeError::CorruptData(
            "KTX2 contains no mip levels".into(),
        ));
    }

    let color_space = texture_color_space(output_format, "KTX2");
    let has_alpha = format_has_alpha(output_format, &mips[0].data);

    Ok(DecodedImage {
        width,
        height,
        format: output_format,
        container: ImageSourceFormat::Ktx2,
        mips,
        color_space,
        has_alpha,
        file_size_bytes: 0,
        source_path: None,
        is_preview: false,
        animation: None,
        exif: None,
    })
}

fn resolve_ktx2_layout(fmt: ktx2::Format) -> Result<Ktx2Layout, DecodeError> {
    use ktx2::Format as F;
    match fmt {
        F::BC1_RGB_UNORM_BLOCK | F::BC1_RGBA_UNORM_BLOCK => {
            Ok(Ktx2Layout::Direct(PixelFormat::Bc1Unorm))
        }
        F::BC1_RGB_SRGB_BLOCK | F::BC1_RGBA_SRGB_BLOCK => {
            Ok(Ktx2Layout::Direct(PixelFormat::Bc1UnormSrgb))
        }
        F::BC2_UNORM_BLOCK => Ok(Ktx2Layout::Direct(PixelFormat::Bc2Unorm)),
        F::BC2_SRGB_BLOCK => Ok(Ktx2Layout::Direct(PixelFormat::Bc2UnormSrgb)),
        F::BC3_UNORM_BLOCK => Ok(Ktx2Layout::Direct(PixelFormat::Bc3Unorm)),
        F::BC3_SRGB_BLOCK => Ok(Ktx2Layout::Direct(PixelFormat::Bc3UnormSrgb)),
        F::BC4_UNORM_BLOCK => Ok(Ktx2Layout::Direct(PixelFormat::Bc4Unorm)),
        F::BC4_SNORM_BLOCK => Ok(Ktx2Layout::Direct(PixelFormat::Bc4Snorm)),
        F::BC5_UNORM_BLOCK => Ok(Ktx2Layout::Direct(PixelFormat::Bc5Unorm)),
        F::BC5_SNORM_BLOCK => Ok(Ktx2Layout::Direct(PixelFormat::Bc5Snorm)),
        F::BC6H_UFLOAT_BLOCK => Ok(Ktx2Layout::Direct(PixelFormat::Bc6hUf16)),
        F::BC6H_SFLOAT_BLOCK => Ok(Ktx2Layout::Direct(PixelFormat::Bc6hSf16)),
        F::BC7_UNORM_BLOCK => Ok(Ktx2Layout::Direct(PixelFormat::Bc7Unorm)),
        F::BC7_SRGB_BLOCK => Ok(Ktx2Layout::Direct(PixelFormat::Bc7UnormSrgb)),
        F::R8G8B8A8_SRGB => Ok(Ktx2Layout::Direct(PixelFormat::Rgba8UnormSrgb)),
        F::R8G8B8A8_UNORM => Ok(Ktx2Layout::Direct(PixelFormat::Rgba8Unorm)),
        F::B8G8R8A8_SRGB => Ok(Ktx2Layout::Direct(PixelFormat::Bgra8UnormSrgb)),
        F::B8G8R8A8_UNORM => Ok(Ktx2Layout::Bgra8UnormToRgba8),
        F::R16G16B16A16_SFLOAT => Ok(Ktx2Layout::Direct(PixelFormat::Rgba16Float)),
        F::R32G32B32A32_SFLOAT => Ok(Ktx2Layout::Rgba32FToRgba16F),
        other => Err(DecodeError::UnsupportedFormat(format!(
            "unsupported KTX2 Vulkan format: {other:?}"
        ))),
    }
}

// ---------------------------------------------------------------------------
// Shared Texture Helpers
// ---------------------------------------------------------------------------

fn convert_rgba32f_to_rgba16f(src: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(src.len() / 2);
    for ch in src.as_chunks::<4>().0 {
        let f = f32::from_le_bytes(*ch);
        out.extend_from_slice(&f32_to_f16(f).to_le_bytes());
    }
    out
}

fn texture_color_space(format: PixelFormat, container_name: &str) -> ColorSpaceInfo {
    if format.is_hdr() {
        ColorSpaceInfo {
            primaries: ColorPrimaries::ScRgbLinear,
            transfer: TransferFunction::Linear,
            is_hdr: true,
            icc_profile: None,
            description: format!("{container_name} {} Linear HDR", format.display_name()),
        }
    } else if format.is_srgb() {
        ColorSpaceInfo {
            primaries: ColorPrimaries::Srgb,
            transfer: TransferFunction::Srgb,
            is_hdr: false,
            icc_profile: None,
            description: format!("{container_name} {} (sRGB)", format.display_name()),
        }
    } else {
        ColorSpaceInfo {
            primaries: ColorPrimaries::Srgb,
            transfer: TransferFunction::Linear,
            is_hdr: false,
            icc_profile: None,
            description: format!("{container_name} {} (Linear)", format.display_name()),
        }
    }
}

fn format_has_alpha(format: PixelFormat, mip0_data: &[u8]) -> bool {
    match format {
        PixelFormat::Rgba8UnormSrgb | PixelFormat::Rgba8Unorm | PixelFormat::Bgra8UnormSrgb => {
            mip0_data.as_chunks::<4>().0.iter().any(|px| px[3] < 255)
        }
        PixelFormat::Rgba16Float => true,
        PixelFormat::Bc1Unorm
        | PixelFormat::Bc1UnormSrgb
        | PixelFormat::Bc2Unorm
        | PixelFormat::Bc2UnormSrgb
        | PixelFormat::Bc3Unorm
        | PixelFormat::Bc3UnormSrgb
        | PixelFormat::Bc7Unorm
        | PixelFormat::Bc7UnormSrgb => true,
        PixelFormat::Bc4Unorm
        | PixelFormat::Bc4Snorm
        | PixelFormat::Bc5Unorm
        | PixelFormat::Bc5Snorm
        | PixelFormat::Bc6hUf16
        | PixelFormat::Bc6hSf16 => false,
    }
}
