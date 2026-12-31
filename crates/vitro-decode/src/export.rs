//! Pure-Rust / zero-bloat image export & 90° clockwise rotation helpers for Vitro v0.2.
//!
//! - PNG export via `png` crate (already in workspace)
//! - WebP lossless export via `image-webp` (already in workspace)
//! - JPEG export via lazy Windows Imaging Component (`GUID_ContainerFormatJpeg`, 0 KB binary cost)
//! - 90° CW rotation for uncompressed RGBA8/BGRA8/RGBA16F `DecodedImage` buffers

use std::fs::File;
use std::io::BufWriter;
use std::path::Path;

use vitro_core::{DecodedImage, MipLevel, PixelFormat};

use crate::probe::probe_pixel;
use crate::DecodeError;

#[inline]
fn f16_bits_to_f32(bits: u16) -> f32 {
    let sign = ((bits >> 15) & 1) as u32;
    let exp = ((bits >> 10) & 0x1F) as u32;
    let frac = (bits & 0x3FF) as u32;
    let f32_bits = if exp == 0 {
        if frac == 0 {
            sign << 31
        } else {
            let mut m = frac;
            let mut e = 127i32 - 14;
            while (m & 0x400) == 0 {
                m <<= 1;
                e -= 1;
            }
            (sign << 31) | ((e as u32) << 23) | ((m & 0x3FF) << 13)
        }
    } else if exp == 31 {
        (sign << 31) | (0xFF << 23) | (frac << 13)
    } else {
        (sign << 31) | ((exp + 112) << 23) | (frac << 13)
    };
    f32::from_bits(f32_bits)
}

/// View-only geometric transform applied to the in-memory rendered image (never modifies the file on disk).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewTransform {
    RotateCw90,
    RotateCcw90,
    Rotate180,
    FlipHorizontal,
    FlipVertical,
}

/// Applies a view-only rotation or flip to an uncompressed [`DecodedImage`] in memory.
///
/// Returns `Err` for block-compressed BC1–BC7 textures which stay compressed in VRAM.
pub fn transform_decoded_view(
    img: &DecodedImage,
    transform: ViewTransform,
) -> Result<DecodedImage, DecodeError> {
    if img.format.is_block_compressed() {
        return Err(DecodeError::UnsupportedFormat(
            "View transforms are not supported on block-compressed BC1–BC7 textures".into(),
        ));
    }

    let bpp = img.format.bytes_per_block() as usize;
    let mut out_mips = Vec::with_capacity(img.mips.len());

    for mip in &img.mips {
        let w = mip.width as usize;
        let h = mip.height as usize;
        let (out_w, out_h) = match transform {
            ViewTransform::RotateCw90 | ViewTransform::RotateCcw90 => (h, w),
            ViewTransform::Rotate180
            | ViewTransform::FlipHorizontal
            | ViewTransform::FlipVertical => (w, h),
        };
        let out_pitch = out_w * bpp;
        let mut out = vec![0u8; out_pitch * out_h];

        for y in 0..h {
            let src_row_off = y * (mip.row_pitch as usize);
            for x in 0..w {
                let (dst_x, dst_y) = match transform {
                    ViewTransform::RotateCw90 => (h - 1 - y, x),
                    ViewTransform::RotateCcw90 => (y, w - 1 - x),
                    ViewTransform::Rotate180 => (w - 1 - x, h - 1 - y),
                    ViewTransform::FlipHorizontal => (w - 1 - x, y),
                    ViewTransform::FlipVertical => (x, h - 1 - y),
                };
                let src_off = src_row_off + x * bpp;
                let dst_off = dst_y * out_pitch + dst_x * bpp;
                if src_off + bpp <= mip.data.len() && dst_off + bpp <= out.len() {
                    out[dst_off..dst_off + bpp].copy_from_slice(&mip.data[src_off..src_off + bpp]);
                }
            }
        }

        out_mips.push(MipLevel {
            width: out_w as u32,
            height: out_h as u32,
            row_pitch: out_pitch as u32,
            data: out,
        });
    }

    let (out_w, out_h) = match transform {
        ViewTransform::RotateCw90 | ViewTransform::RotateCcw90 => (img.height, img.width),
        ViewTransform::Rotate180 | ViewTransform::FlipHorizontal | ViewTransform::FlipVertical => {
            (img.width, img.height)
        }
    };
    Ok(DecodedImage {
        width: out_w,
        height: out_h,
        format: img.format,
        container: img.container,
        mips: out_mips,
        color_space: img.color_space.clone(),
        has_alpha: img.has_alpha,
        file_size_bytes: img.file_size_bytes,
        source_path: img.source_path.clone(),
        is_preview: img.is_preview,
        animation: None,
        exif: img.exif.clone(),
    })
}

/// Rotates an uncompressed [`DecodedImage`] 90° clockwise in memory.
pub fn rotate_decoded_cw90(img: &DecodedImage) -> Result<DecodedImage, DecodeError> {
    transform_decoded_view(img, ViewTransform::RotateCw90)
}

/// Converts a [`DecodedImage`]'s mip 0 into tightly-packed 8-bit sRGB `RGBA8` pixels for export.
pub fn decoded_to_rgba8(img: &DecodedImage) -> Result<(u32, u32, Vec<u8>), DecodeError> {
    let mip0 = img
        .mips
        .first()
        .ok_or_else(|| DecodeError::Backend("Image has no mip 0 data".into()))?;
    let w = mip0.width as usize;
    let h = mip0.height as usize;
    let mut rgba = vec![0u8; w * h * 4];

    match img.format {
        PixelFormat::Rgba8UnormSrgb | PixelFormat::Rgba8Unorm => {
            let pitch = mip0.row_pitch as usize;
            for y in 0..h {
                let src = &mip0.data[y * pitch..y * pitch + w * 4];
                rgba[y * w * 4..(y + 1) * w * 4].copy_from_slice(src);
            }
        }
        PixelFormat::Bgra8UnormSrgb => {
            let pitch = mip0.row_pitch as usize;
            for y in 0..h {
                for x in 0..w {
                    let s = y * pitch + x * 4;
                    let d = (y * w + x) * 4;
                    rgba[d] = mip0.data[s + 2];
                    rgba[d + 1] = mip0.data[s + 1];
                    rgba[d + 2] = mip0.data[s];
                    rgba[d + 3] = mip0.data[s + 3];
                }
            }
        }
        PixelFormat::Rgba16Float => {
            let pitch = mip0.row_pitch as usize;
            for y in 0..h {
                for x in 0..w {
                    let s = y * pitch + x * 8;
                    let d = (y * w + x) * 4;
                    for c in 0..4 {
                        let bits =
                            u16::from_le_bytes([mip0.data[s + c * 2], mip0.data[s + c * 2 + 1]]);
                        let lin = f16_bits_to_f32(bits).clamp(0.0, 1.0);
                        let v = if c < 3 { linear_to_srgb(lin) } else { lin };
                        rgba[d + c] = (v * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
                    }
                }
            }
        }
        _ => {
            // Block-compressed BC1–BC7: decode via our pure-Rust single-block decoder.
            for y in 0..h {
                for x in 0..w {
                    if let Some(sample) = probe_pixel(img, x as u32, y as u32, 0) {
                        let d = (y * w + x) * 4;
                        rgba[d..d + 4].copy_from_slice(&sample.rgba_u8);
                    }
                }
            }
        }
    }

    Ok((mip0.width, mip0.height, rgba))
}

#[inline]
fn linear_to_srgb(c: f32) -> f32 {
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

/// Exports `img` as a 32-bit RGBA PNG file.
pub fn export_png(img: &DecodedImage, dest: &Path) -> Result<(), DecodeError> {
    let (w, h, rgba) = decoded_to_rgba8(img)?;
    let file = File::create(dest)?;
    let writer = BufWriter::new(file);
    let mut encoder = png::Encoder::new(writer, w, h);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut png_writer = encoder
        .write_header()
        .map_err(|e| DecodeError::Backend(format!("PNG header write failed: {e}")))?;
    png_writer
        .write_image_data(&rgba)
        .map_err(|e| DecodeError::Backend(format!("PNG encode failed: {e}")))?;
    Ok(())
}

/// Exports `img` as a lossless RGBA WebP file (100% pure Rust via `image-webp`).
pub fn export_webp(img: &DecodedImage, dest: &Path) -> Result<(), DecodeError> {
    let (w, h, rgba) = decoded_to_rgba8(img)?;
    let file = File::create(dest)?;
    let writer = BufWriter::new(file);
    let encoder = image_webp::WebPEncoder::new(writer);
    encoder
        .encode(&rgba, w, h, image_webp::ColorType::Rgba8)
        .map_err(|e| DecodeError::Backend(format!("WebP encode failed: {e}")))?;
    Ok(())
}

/// Exports `img` as a JPEG file via Windows native WIC (`GUID_ContainerFormatJpeg`, 0 KB binary cost).
pub fn export_jpeg(img: &DecodedImage, dest: &Path) -> Result<(), DecodeError> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::core::PCWSTR;
        use windows::Win32::Foundation::GENERIC_WRITE;
        use windows::Win32::Graphics::Imaging::{
            CLSID_WICImagingFactory, GUID_ContainerFormatJpeg, GUID_WICPixelFormat24bppBGR,
            IWICImagingFactory, WICBitmapEncoderNoCache,
        };
        use windows::Win32::System::Com::{
            CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
            COINIT_MULTITHREADED,
        };

        let (w, h, rgba) = decoded_to_rgba8(img)?;
        let stride = (w as usize) * 3;
        let mut bgr = vec![0u8; stride * (h as usize)];
        for i in 0..(w as usize * h as usize) {
            // Composite over black background for JPEG (no alpha)
            let a = rgba[i * 4 + 3] as u32;
            bgr[i * 3] = ((rgba[i * 4 + 2] as u32 * a) / 255) as u8;
            bgr[i * 3 + 1] = ((rgba[i * 4 + 1] as u32 * a) / 255) as u8;
            bgr[i * 3 + 2] = ((rgba[i * 4] as u32 * a) / 255) as u8;
        }

        let mut wide: Vec<u16> = dest.as_os_str().encode_wide().collect();
        wide.push(0);

        unsafe {
            let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
            let should_uninit = hr.is_ok();
            struct ComGuard(bool);
            impl Drop for ComGuard {
                fn drop(&mut self) {
                    if self.0 {
                        unsafe { CoUninitialize() };
                    }
                }
            }
            let _guard = ComGuard(should_uninit);

            let factory: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                    .map_err(|e| DecodeError::Backend(format!("WIC factory failed: {e}")))?;
            let stream = factory
                .CreateStream()
                .map_err(|e| DecodeError::Backend(format!("WIC CreateStream: {e}")))?;
            stream
                .InitializeFromFilename(PCWSTR::from_raw(wide.as_ptr()), GENERIC_WRITE.0)
                .map_err(|e| DecodeError::Backend(format!("WIC stream open: {e}")))?;

            let encoder = factory
                .CreateEncoder(&GUID_ContainerFormatJpeg, std::ptr::null())
                .map_err(|e| DecodeError::Backend(format!("WIC JPEG encoder: {e}")))?;
            encoder
                .Initialize(&stream, WICBitmapEncoderNoCache)
                .map_err(|e| DecodeError::Backend(format!("WIC encoder init: {e}")))?;

            let mut frame = None;
            let mut props = None;
            encoder
                .CreateNewFrame(&mut frame, &mut props)
                .map_err(|e| DecodeError::Backend(format!("WIC CreateNewFrame: {e}")))?;
            let frame = frame.unwrap();
            frame
                .Initialize(props.as_ref())
                .map_err(|e| DecodeError::Backend(format!("WIC frame init: {e}")))?;
            frame
                .SetSize(w, h)
                .map_err(|e| DecodeError::Backend(format!("WIC SetSize: {e}")))?;
            let mut fmt = GUID_WICPixelFormat24bppBGR;
            frame
                .SetPixelFormat(&mut fmt)
                .map_err(|e| DecodeError::Backend(format!("WIC SetPixelFormat: {e}")))?;
            frame
                .WritePixels(h, stride as u32, &bgr)
                .map_err(|e| DecodeError::Backend(format!("WIC WritePixels: {e}")))?;
            frame
                .Commit()
                .map_err(|e| DecodeError::Backend(format!("WIC frame commit: {e}")))?;
            encoder
                .Commit()
                .map_err(|e| DecodeError::Backend(format!("WIC encoder commit: {e}")))?;
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (img, dest);
        Err(DecodeError::UnsupportedFormat(
            "JPEG export requires Windows WIC".into(),
        ))
    }
}
