//! Shared image, pixel format, mip-chain, animation, color-space, and EXIF DTOs
//! exchanged between `vitro-decode`, `vitro-gfx`, `vitro-win32`, and `vitro-app`.

use std::path::PathBuf;

use crate::inspector::PixelSample;

/// Supported image file extensions (lowercase, without leading dot) for Explorer
/// directory scanning and HKCU default-app registration.
pub const SUPPORTED_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "jpe", "webp", "gif", "bmp", "ico", "tif", "tiff", "heic", "heif",
    "avif", "jxr", "wdp", "hdp", "dng", "cr2", "cr3", "nef", "arw", "orf", "rw2", "raf", "exr",
    "hdr", "dds", "ktx2", "tga",
];

/// GPU-uploadable pixel and block-compressed texture formats.
///
/// Matches Direct3D 11 `DXGI_FORMAT_*` layouts directly so DDS/KTX2 BC1–BC7
/// mip chains and EXR/HDR RGBA16F surfaces upload straight to VRAM without
/// CPU decompression or channel expansion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PixelFormat {
    Rgba8UnormSrgb,
    Rgba8Unorm,
    Bgra8UnormSrgb,
    Rgba16Float,
    Bc1UnormSrgb,
    Bc1Unorm,
    Bc2UnormSrgb,
    Bc2Unorm,
    Bc3UnormSrgb,
    Bc3Unorm,
    Bc4Unorm,
    Bc4Snorm,
    Bc5Unorm,
    Bc5Snorm,
    Bc6hUf16,
    Bc6hSf16,
    Bc7UnormSrgb,
    Bc7Unorm,
}

impl PixelFormat {
    /// Returns `true` if the format is block-compressed (4x4 BC1–BC7).
    pub const fn is_block_compressed(self) -> bool {
        matches!(
            self,
            Self::Bc1UnormSrgb
                | Self::Bc1Unorm
                | Self::Bc2UnormSrgb
                | Self::Bc2Unorm
                | Self::Bc3UnormSrgb
                | Self::Bc3Unorm
                | Self::Bc4Unorm
                | Self::Bc4Snorm
                | Self::Bc5Unorm
                | Self::Bc5Snorm
                | Self::Bc6hUf16
                | Self::Bc6hSf16
                | Self::Bc7UnormSrgb
                | Self::Bc7Unorm
        )
    }

    /// Returns `true` for high-dynamic-range floating-point formats (`RGBA16F`, `BC6H`).
    pub const fn is_hdr(self) -> bool {
        matches!(self, Self::Rgba16Float | Self::Bc6hUf16 | Self::Bc6hSf16)
    }

    /// Returns `true` for sRGB-encoded hardware sampling formats.
    pub const fn is_srgb(self) -> bool {
        matches!(
            self,
            Self::Rgba8UnormSrgb
                | Self::Bgra8UnormSrgb
                | Self::Bc1UnormSrgb
                | Self::Bc2UnormSrgb
                | Self::Bc3UnormSrgb
                | Self::Bc7UnormSrgb
        )
    }

    /// Block dimensions `(bw, bh)` in texels (`(1, 1)` for uncompressed, `(4, 4)` for BCn).
    pub const fn block_dimensions(self) -> (u32, u32) {
        if self.is_block_compressed() {
            (4, 4)
        } else {
            (1, 1)
        }
    }

    /// Bytes per pixel (uncompressed) or per 4x4 block (BC1–BC7).
    pub const fn bytes_per_block(self) -> u32 {
        match self {
            Self::Rgba8UnormSrgb | Self::Rgba8Unorm | Self::Bgra8UnormSrgb => 4,
            Self::Rgba16Float => 8,
            Self::Bc1UnormSrgb | Self::Bc1Unorm | Self::Bc4Unorm | Self::Bc4Snorm => 8,
            Self::Bc2UnormSrgb
            | Self::Bc2Unorm
            | Self::Bc3UnormSrgb
            | Self::Bc3Unorm
            | Self::Bc5Unorm
            | Self::Bc5Snorm
            | Self::Bc6hUf16
            | Self::Bc6hSf16
            | Self::Bc7UnormSrgb
            | Self::Bc7Unorm => 16,
        }
    }

    /// Tightly-packed `SysMemPitch` (bytes per row of pixels or row of 4x4 blocks).
    pub const fn row_pitch(self, width: u32) -> u32 {
        let (bw, _) = self.block_dimensions();
        let blocks_x = width.div_ceil(bw);
        let blocks_x = if blocks_x < 1 { 1 } else { blocks_x };
        blocks_x * self.bytes_per_block()
    }

    /// Expected byte length of a tightly-packed 2D mip surface.
    pub const fn surface_byte_size(self, width: u32, height: u32) -> usize {
        let (_, bh) = self.block_dimensions();
        let blocks_y = height.div_ceil(bh);
        let blocks_y = (if blocks_y < 1 { 1 } else { blocks_y }) as usize;
        (self.row_pitch(width) as usize) * blocks_y
    }

    /// Human-readable format badge shown in the Option 2 Inspector drawer.
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Rgba8UnormSrgb => "RGBA8_SRGB",
            Self::Rgba8Unorm => "RGBA8_UNORM",
            Self::Bgra8UnormSrgb => "BGRA8_SRGB",
            Self::Rgba16Float => "RGBA16F",
            Self::Bc1UnormSrgb => "BC1_SRGB",
            Self::Bc1Unorm => "BC1_UNORM",
            Self::Bc2UnormSrgb => "BC2_SRGB",
            Self::Bc2Unorm => "BC2_UNORM",
            Self::Bc3UnormSrgb => "BC3_SRGB",
            Self::Bc3Unorm => "BC3_UNORM",
            Self::Bc4Unorm => "BC4_UNORM",
            Self::Bc4Snorm => "BC4_SNORM",
            Self::Bc5Unorm => "BC5_UNORM",
            Self::Bc5Snorm => "BC5_SNORM",
            Self::Bc6hUf16 => "BC6H_UF16",
            Self::Bc6hSf16 => "BC6H_SF16",
            Self::Bc7UnormSrgb => "BC7_SRGB",
            Self::Bc7Unorm => "BC7_UNORM",
        }
    }
}

/// Source file container format identified by magic bytes or extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ImageSourceFormat {
    Jpeg,
    Png,
    WebP,
    Gif,
    Bmp,
    Ico,
    Tiff,
    Heic,
    Avif,
    Raw,
    Jxr,
    Exr,
    Hdr,
    Dds,
    Ktx2,
    Tga,
    Clipboard,
    Unknown,
}

impl ImageSourceFormat {
    /// Returns `true` for game-dev / HDR formats that automatically activate
    /// the lazy Option 2 GPU Inspector when opened.
    pub const fn is_inspector_format(self) -> bool {
        matches!(
            self,
            Self::Exr | Self::Hdr | Self::Dds | Self::Ktx2 | Self::Tga
        )
    }

    /// Infers container format from a file extension (case-insensitive, with or without leading `.`).
    pub fn from_extension(ext: &str) -> Self {
        let clean = ext.trim_start_matches('.').to_ascii_lowercase();
        match clean.as_str() {
            "jpg" | "jpeg" | "jpe" => Self::Jpeg,
            "png" => Self::Png,
            "webp" => Self::WebP,
            "gif" => Self::Gif,
            "bmp" => Self::Bmp,
            "ico" => Self::Ico,
            "tif" | "tiff" => Self::Tiff,
            "heic" | "heif" => Self::Heic,
            "avif" => Self::Avif,
            "jxr" | "wdp" | "hdp" => Self::Jxr,
            "dng" | "cr2" | "cr3" | "nef" | "arw" | "orf" | "rw2" | "raf" => Self::Raw,
            "exr" => Self::Exr,
            "hdr" => Self::Hdr,
            "dds" => Self::Dds,
            "ktx2" => Self::Ktx2,
            "tga" => Self::Tga,
            _ => Self::Unknown,
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Jpeg => "JPEG",
            Self::Png => "PNG",
            Self::WebP => "WebP",
            Self::Gif => "GIF",
            Self::Bmp => "BMP",
            Self::Ico => "ICO",
            Self::Tiff => "TIFF",
            Self::Heic => "HEIC",
            Self::Avif => "AVIF",
            Self::Raw => "RAW",
            Self::Jxr => "JPEG XR",
            Self::Exr => "OpenEXR",
            Self::Hdr => "Radiance HDR",
            Self::Dds => "DDS",
            Self::Ktx2 => "KTX2",
            Self::Tga => "TGA",
            Self::Clipboard => "Clipboard",
            Self::Unknown => "Unknown",
        }
    }
}

/// Returns `true` if a file extension is in Vitro's supported image list.
pub fn is_supported_extension(ext: &str) -> bool {
    !matches!(
        ImageSourceFormat::from_extension(ext),
        ImageSourceFormat::Unknown
    )
}

/// A single 2D mip level surface ready for `D3D11_SUBRESOURCE_DATA` upload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MipLevel {
    pub width: u32,
    pub height: u32,
    pub row_pitch: u32,
    pub data: Vec<u8>,
}

/// Color primaries metadata for color management and HDR detection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColorPrimaries {
    #[default]
    Srgb,
    DisplayP3,
    Rec2020,
    AdobeRgb,
    ScRgbLinear,
    Unknown,
}

/// Transfer curve metadata.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum TransferFunction {
    #[default]
    Srgb,
    Linear,
    Pq,
    Hlg,
    Gamma(f32),
}

/// Color-space descriptor extracted from file headers, ICC profiles, or WIC.
#[derive(Debug, Clone, PartialEq)]
pub struct ColorSpaceInfo {
    pub primaries: ColorPrimaries,
    pub transfer: TransferFunction,
    pub is_hdr: bool,
    pub icc_profile: Option<Vec<u8>>,
    pub description: String,
}

impl Default for ColorSpaceInfo {
    fn default() -> Self {
        Self::srgb()
    }
}

impl ColorSpaceInfo {
    pub fn srgb() -> Self {
        Self {
            primaries: ColorPrimaries::Srgb,
            transfer: TransferFunction::Srgb,
            is_hdr: false,
            icc_profile: None,
            description: "sRGB".to_string(),
        }
    }

    pub fn linear_hdr() -> Self {
        Self {
            primaries: ColorPrimaries::ScRgbLinear,
            transfer: TransferFunction::Linear,
            is_hdr: true,
            icc_profile: None,
            description: "scRGB Linear HDR".to_string(),
        }
    }
}

/// Lazily-parsed EXIF camera & image metadata for the Option 2 Inspector drawer.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ExifSummary {
    pub camera_make: Option<String>,
    pub camera_model: Option<String>,
    pub lens_model: Option<String>,
    pub focal_length_mm: Option<f32>,
    pub aperture_f: Option<f32>,
    pub exposure_time: Option<String>,
    pub iso: Option<u32>,
    pub date_taken: Option<String>,
    pub orientation: u16,
    pub software: Option<String>,
    pub color_space_tag: Option<String>,
    pub extra: Vec<(String, String)>,
}

/// A single decoded frame of an animated GIF or WebP image (RGBA8).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnimationFrame {
    pub width: u32,
    pub height: u32,
    pub delay_ms: u32,
    pub rgba8: Vec<u8>,
}

/// Full animation timeline for GIF / animated WebP playback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnimationFrames {
    pub frames: Vec<AnimationFrame>,
    /// `0` indicates infinite looping.
    pub loop_count: u32,
}

impl AnimationFrames {
    #[inline]
    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    #[inline]
    pub fn is_animated(&self) -> bool {
        self.frames.len() > 1
    }
}

/// Complete decoded image payload passed from `vitro-decode` to `vitro-gfx` / `vitro-app`.
#[derive(Debug, Clone)]
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    pub container: ImageSourceFormat,
    /// Mip levels (`mips[0]` is always the base image; DDS/KTX2 may include full mip chains).
    pub mips: Vec<MipLevel>,
    pub color_space: ColorSpaceInfo,
    pub has_alpha: bool,
    pub file_size_bytes: u64,
    pub source_path: Option<PathBuf>,
    /// `true` when this payload is a fast EXIF/WIC thumbnail shown while scrubbing large images.
    pub is_preview: bool,
    pub animation: Option<AnimationFrames>,
    pub exif: Option<ExifSummary>,
}

impl DecodedImage {
    /// Convenience constructor for a single-mip RGBA8 sRGB image.
    pub fn from_rgba8(
        width: u32,
        height: u32,
        data: Vec<u8>,
        container: ImageSourceFormat,
        has_alpha: bool,
    ) -> Self {
        let row_pitch = PixelFormat::Rgba8UnormSrgb.row_pitch(width);
        Self {
            width,
            height,
            format: PixelFormat::Rgba8UnormSrgb,
            container,
            mips: vec![MipLevel {
                width,
                height,
                row_pitch,
                data,
            }],
            color_space: ColorSpaceInfo::srgb(),
            has_alpha,
            file_size_bytes: 0,
            source_path: None,
            is_preview: false,
            animation: None,
            exif: None,
        }
    }

    /// Number of mip levels present (`>= 1`).
    #[inline]
    pub fn mip_count(&self) -> u32 {
        self.mips.len().max(1) as u32
    }

    /// Approximate CPU memory footprint in bytes for cache budgeting.
    pub fn memory_bytes(&self) -> usize {
        let mip_bytes: usize = self.mips.iter().map(|m| m.data.len()).sum();
        let anim_bytes: usize = self
            .animation
            .as_ref()
            .map(|a| a.frames.iter().map(|f| f.rgba8.len()).sum())
            .unwrap_or(0);
        mip_bytes + anim_bytes
    }

    /// Samples a single texel at `(x, y)` from mip 0 for the Option 2 live cursor probe
    /// without stalling the GPU pipeline. Supports uncompressed RGBA8/BGRA8/RGBA16F directly.
    pub fn sample_pixel(&self, x: u32, y: u32) -> Option<PixelSample> {
        let mip0 = self.mips.first()?;
        if x >= mip0.width || y >= mip0.height {
            return None;
        }
        let row_offset = (y as usize) * (mip0.row_pitch as usize);
        match self.format {
            PixelFormat::Rgba8UnormSrgb | PixelFormat::Rgba8Unorm => {
                let idx = row_offset + (x as usize) * 4;
                let slice = mip0.data.get(idx..idx + 4)?;
                let rgba_u8 = [slice[0], slice[1], slice[2], slice[3]];
                let rgba_f32 = [
                    rgba_u8[0] as f32 / 255.0,
                    rgba_u8[1] as f32 / 255.0,
                    rgba_u8[2] as f32 / 255.0,
                    rgba_u8[3] as f32 / 255.0,
                ];
                Some(PixelSample {
                    x,
                    y,
                    rgba_u8,
                    rgba_f32,
                    is_hdr: false,
                })
            }
            PixelFormat::Bgra8UnormSrgb => {
                let idx = row_offset + (x as usize) * 4;
                let slice = mip0.data.get(idx..idx + 4)?;
                let rgba_u8 = [slice[2], slice[1], slice[0], slice[3]];
                let rgba_f32 = [
                    rgba_u8[0] as f32 / 255.0,
                    rgba_u8[1] as f32 / 255.0,
                    rgba_u8[2] as f32 / 255.0,
                    rgba_u8[3] as f32 / 255.0,
                ];
                Some(PixelSample {
                    x,
                    y,
                    rgba_u8,
                    rgba_f32,
                    is_hdr: false,
                })
            }
            PixelFormat::Rgba16Float => {
                let idx = row_offset + (x as usize) * 8;
                let s = mip0.data.get(idx..idx + 8)?;
                let r = f16_to_f32(u16::from_le_bytes([s[0], s[1]]));
                let g = f16_to_f32(u16::from_le_bytes([s[2], s[3]]));
                let b = f16_to_f32(u16::from_le_bytes([s[4], s[5]]));
                let a = f16_to_f32(u16::from_le_bytes([s[6], s[7]]));
                let to_u8 = |v: f32| -> u8 { (v.clamp(0.0, 1.0) * 255.0).round() as u8 };
                Some(PixelSample {
                    x,
                    y,
                    rgba_f32: [r, g, b, a],
                    rgba_u8: [to_u8(r), to_u8(g), to_u8(b), to_u8(a)],
                    is_hdr: true,
                })
            }
            _ => None, // Block-compressed BC1-BC7 formats probed via GPU or dedicated block decoder
        }
    }
}

/// Pure-Rust IEEE 754 binary16 (`f16`) to `f32` decoder.
#[inline]
pub fn f16_to_f32(bits: u16) -> f32 {
    let sign = ((bits & 0x8000) as u32) << 16;
    let exp = ((bits & 0x7C00) >> 10) as u32;
    let frac = (bits & 0x03FF) as u32;

    let f32_bits = if exp == 0 {
        if frac == 0 {
            sign
        } else {
            // Subnormal half-precision float
            let mut m = frac;
            let mut e: i32 = -14;
            while (m & 0x0400) == 0 {
                m <<= 1;
                e -= 1;
            }
            m &= 0x03FF;
            sign | (((e + 127) as u32) << 23) | (m << 13)
        }
    } else if exp == 31 {
        // Inf / NaN
        sign | 0x7F80_0000 | (frac << 13)
    } else {
        sign | ((exp + 112) << 23) | (frac << 13)
    };
    f32::from_bits(f32_bits)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pixel_format_pitch_and_size_for_bc_and_uncompressed() {
        assert_eq!(PixelFormat::Rgba8UnormSrgb.row_pitch(1920), 1920 * 4);
        assert_eq!(PixelFormat::Rgba16Float.row_pitch(100), 800);
        // BC7: 4x4 blocks, 16 bytes/block. 5x5 image -> 2x2 blocks -> row_pitch = 32, size = 64
        assert_eq!(PixelFormat::Bc7UnormSrgb.row_pitch(5), 32);
        assert_eq!(PixelFormat::Bc7UnormSrgb.surface_byte_size(5, 5), 64);
        assert!(PixelFormat::Bc6hUf16.is_hdr());
        assert!(PixelFormat::Bc6hUf16.is_block_compressed());
    }

    #[test]
    fn sample_pixel_rgba8_and_rgba16f_hdr() {
        let img = DecodedImage::from_rgba8(
            2,
            1,
            vec![255, 128, 0, 255, 10, 20, 30, 128],
            ImageSourceFormat::Png,
            true,
        );
        let p = img.sample_pixel(0, 0).expect("valid pixel");
        assert_eq!(p.rgba_u8, [255, 128, 0, 255]);
        assert_eq!(p.to_hex_rgba(), "#FF8000FF");

        // Test f16 decoding: 0x3C00 = 1.0, 0x4000 = 2.0 (HDR > 1.0), 0x3800 = 0.5, 0x0000 = 0.0
        assert!((f16_to_f32(0x3C00) - 1.0).abs() < 1e-6);
        assert!((f16_to_f32(0x4000) - 2.0).abs() < 1e-6);
        assert!((f16_to_f32(0x3800) - 0.5).abs() < 1e-6);
        assert_eq!(f16_to_f32(0x0000), 0.0);

        let mut hdr_bytes = Vec::new();
        for bits in [0x4000u16, 0x3C00, 0x3800, 0x3C00] {
            hdr_bytes.extend_from_slice(&bits.to_le_bytes());
        }
        let hdr = DecodedImage {
            width: 1,
            height: 1,
            format: PixelFormat::Rgba16Float,
            container: ImageSourceFormat::Exr,
            mips: vec![MipLevel {
                width: 1,
                height: 1,
                row_pitch: 8,
                data: hdr_bytes,
            }],
            color_space: ColorSpaceInfo::linear_hdr(),
            has_alpha: true,
            file_size_bytes: 8,
            source_path: None,
            is_preview: false,
            animation: None,
            exif: None,
        };
        let hp = hdr.sample_pixel(0, 0).expect("valid hdr pixel");
        assert!(hp.is_hdr);
        assert!((hp.rgba_f32[0] - 2.0).abs() < 1e-5);
        assert!((hp.rgba_f32[2] - 0.5).abs() < 1e-5);
    }

    #[test]
    fn pro_formats_trigger_inspector_detection() {
        assert!(ImageSourceFormat::from_extension(".DDS").is_inspector_format());
        assert!(ImageSourceFormat::from_extension("exr").is_inspector_format());
        assert!(ImageSourceFormat::from_extension("ktx2").is_inspector_format());
        assert!(!ImageSourceFormat::from_extension("png").is_inspector_format());
        assert!(is_supported_extension("heic"));
        assert!(!is_supported_extension("txt"));
    }
}
