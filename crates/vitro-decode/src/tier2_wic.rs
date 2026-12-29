//! Tier 2 Lazy Windows Imaging Component (WIC) fallback decoder (0 KB codec binary cost).
//!
//! Lazily initializes COM (`COINIT_MULTITHREADED`) and `IWICImagingFactory` per worker
//! thread ONLY when a Tier 2 format (HEIC, AVIF, TIFF, Camera RAW, JPEG XR) or fallback
//! decode is invoked — incurring **0 ms** on Phase 0 for Tier 1/3 formats.

use std::path::Path;

use vitro_core::{DecodedImage, ImageSourceFormat};

use crate::DecodeError;

#[cfg(windows)]
mod win_wic {
    use std::cell::RefCell;
    use std::path::Path;

    use vitro_core::{
        ColorPrimaries, ColorSpaceInfo, DecodedImage, ImageSourceFormat, MipLevel, PixelFormat,
        TransferFunction,
    };
    use windows::core::{Interface, GUID, HSTRING};
    use windows::Win32::Foundation::{GENERIC_READ, RPC_E_CHANGED_MODE};
    use windows::Win32::Graphics::Imaging::{
        CLSID_WICImagingFactory, GUID_WICPixelFormat128bppPRGBAFloat,
        GUID_WICPixelFormat128bppRGBAFloat, GUID_WICPixelFormat128bppRGBFloat,
        GUID_WICPixelFormat32bppRGBA, GUID_WICPixelFormat48bppRGBHalf,
        GUID_WICPixelFormat64bppPRGBAHalf, GUID_WICPixelFormat64bppRGBAHalf,
        GUID_WICPixelFormat64bppRGBHalf, IWICBitmapDecoder, IWICBitmapFrameDecode,
        IWICColorContext, IWICImagingFactory, WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom,
        WICColorContextExifColorSpace, WICColorContextProfile, WICDecodeMetadataCacheOnDemand,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
        COINIT_MULTITHREADED,
    };

    use crate::float16::parse_icc_color_space;
    use crate::DecodeError;

    struct ThreadWicState {
        factory: Option<IWICImagingFactory>,
        owns_com: bool,
    }

    impl Drop for ThreadWicState {
        fn drop(&mut self) {
            // Release COM interface strictly BEFORE CoUninitialize!
            self.factory.take();
            if self.owns_com {
                // SAFETY: Paired strictly with a successful `CoInitializeEx` on this thread.
                unsafe {
                    CoUninitialize();
                }
            }
        }
    }

    thread_local! {
        static THREAD_WIC: RefCell<Option<ThreadWicState>> = const { RefCell::new(None) };
    }

    fn with_wic_factory<T>(
        f: impl FnOnce(&IWICImagingFactory) -> Result<T, DecodeError>,
    ) -> Result<T, DecodeError> {
        THREAD_WIC.with(|cell| {
            let mut slot = cell.borrow_mut();
            if slot.is_none() {
                let state = init_thread_wic()?;
                *slot = Some(state);
            }
            let state = slot.as_ref().expect("WIC factory initialized");
            let factory = state.factory.as_ref().expect("WIC factory active");
            f(factory)
        })
    }

    fn init_thread_wic() -> Result<ThreadWicState, DecodeError> {
        let _span = vitro_trace::span("decode", "wic_lazy_com_init");
        // SAFETY: Standard per-thread COM MTA initialization; gracefully tolerates STA threads.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let owns_com = if hr.is_ok() {
            true
        } else if hr == RPC_E_CHANGED_MODE {
            false
        } else {
            return Err(DecodeError::Backend(format!(
                "CoInitializeEx failed: 0x{:08X}",
                hr.0 as u32
            )));
        };

        // SAFETY: Creating standard in-proc Windows Imaging Component factory.
        let factory: IWICImagingFactory =
            unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
                .map_err(|e| {
                    if owns_com {
                        unsafe { CoUninitialize() };
                    }
                    DecodeError::Backend(format!("CoCreateInstance(WICImagingFactory) failed: {e}"))
                })?;

        Ok(ThreadWicState {
            factory: Some(factory),
            owns_com,
        })
    }

    /// Decodes an image buffer through Windows Imaging Component (WIC).
    pub fn decode_bytes(
        bytes: &[u8],
        container: ImageSourceFormat,
    ) -> Result<DecodedImage, DecodeError> {
        let _span = vitro_trace::span("decode", "tier2_wic_bytes");
        with_wic_factory(|factory| unsafe {
            let stream = factory
                .CreateStream()
                .map_err(|e| DecodeError::Backend(format!("WIC CreateStream failed: {e}")))?;
            stream.InitializeFromMemory(bytes).map_err(|e| {
                DecodeError::Backend(format!("WIC InitializeFromMemory failed: {e}"))
            })?;

            let decoder = factory
                .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
                .map_err(|e| {
                    DecodeError::UnsupportedFormat(format!(
                        "WIC could not decode {} stream (missing OS codec or invalid data): {e}",
                        container.display_name()
                    ))
                })?;

            decode_wic_frame(factory, &decoder, container)
        })
    }

    /// Decodes an image file directly via WIC filename decoder (helpful for some OS RAW codecs).
    pub fn decode_file(
        path: &Path,
        container: ImageSourceFormat,
    ) -> Result<DecodedImage, DecodeError> {
        let _span = vitro_trace::span("decode", "tier2_wic_file");
        with_wic_factory(|factory| unsafe {
            let hpath = HSTRING::from(path.as_os_str());
            let decoder = factory
                .CreateDecoderFromFilename(
                    &hpath,
                    None,
                    GENERIC_READ,
                    WICDecodeMetadataCacheOnDemand,
                )
                .map_err(|e| {
                    DecodeError::UnsupportedFormat(format!(
                        "WIC could not decode {} file: {e}",
                        container.display_name()
                    ))
                })?;

            decode_wic_frame(factory, &decoder, container)
        })
    }

    unsafe fn decode_wic_frame(
        factory: &IWICImagingFactory,
        decoder: &IWICBitmapDecoder,
        container: ImageSourceFormat,
    ) -> Result<DecodedImage, DecodeError> {
        let frame = decoder
            .GetFrame(0)
            .map_err(|e| DecodeError::CorruptData(format!("WIC GetFrame(0) failed: {e}")))?;

        let mut width = 0u32;
        let mut height = 0u32;
        frame
            .GetSize(&mut width, &mut height)
            .map_err(|e| DecodeError::CorruptData(format!("WIC GetSize failed: {e}")))?;
        if width == 0 || height == 0 {
            return Err(DecodeError::CorruptData(
                "WIC frame has zero dimensions".into(),
            ));
        }

        let native_fmt = frame
            .GetPixelFormat()
            .unwrap_or(GUID_WICPixelFormat32bppRGBA);
        let is_hdr_native = is_wic_hdr_format(&native_fmt);

        let color_space = extract_wic_color_space(factory, &frame, is_hdr_native);

        let converter = factory
            .CreateFormatConverter()
            .map_err(|e| DecodeError::Backend(format!("WIC CreateFormatConverter failed: {e}")))?;

        let (target_guid, pixel_format) = if is_hdr_native {
            (GUID_WICPixelFormat64bppRGBAHalf, PixelFormat::Rgba16Float)
        } else {
            (GUID_WICPixelFormat32bppRGBA, PixelFormat::Rgba8UnormSrgb)
        };

        converter
            .Initialize(
                &frame,
                &target_guid,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .map_err(|e| {
                DecodeError::Backend(format!("WIC FormatConverter::Initialize failed: {e}"))
            })?;

        let row_pitch = pixel_format.row_pitch(width);
        let byte_len = pixel_format.surface_byte_size(width, height);
        let mut pixels = vec![0u8; byte_len];

        converter
            .CopyPixels(std::ptr::null(), row_pitch, &mut pixels)
            .map_err(|e| DecodeError::Backend(format!("WIC CopyPixels failed: {e}")))?;

        let has_alpha = if pixel_format == PixelFormat::Rgba8UnormSrgb {
            pixels.as_chunks::<4>().0.iter().any(|px| px[3] < 255)
        } else {
            true
        };

        Ok(DecodedImage {
            width,
            height,
            format: pixel_format,
            container,
            mips: vec![MipLevel {
                width,
                height,
                row_pitch,
                data: pixels,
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

    fn is_wic_hdr_format(guid: &GUID) -> bool {
        *guid == GUID_WICPixelFormat64bppRGBAHalf
            || *guid == GUID_WICPixelFormat64bppPRGBAHalf
            || *guid == GUID_WICPixelFormat64bppRGBHalf
            || *guid == GUID_WICPixelFormat48bppRGBHalf
            || *guid == GUID_WICPixelFormat128bppRGBAFloat
            || *guid == GUID_WICPixelFormat128bppPRGBAFloat
            || *guid == GUID_WICPixelFormat128bppRGBFloat
    }

    /// Queries embedded `IWICColorContext` profiles (ICC or EXIF color space tag) from a WIC frame.
    unsafe fn extract_wic_color_space(
        factory: &IWICImagingFactory,
        frame: &IWICBitmapFrameDecode,
        is_hdr_native: bool,
    ) -> ColorSpaceInfo {
        let mut count = 0u32;
        let hr_count = (Interface::vtable(frame).GetColorContexts)(
            frame.as_raw(),
            0,
            std::ptr::null_mut(),
            &mut count,
        );
        if hr_count.is_err() || count == 0 {
            return if is_hdr_native {
                ColorSpaceInfo::linear_hdr()
            } else {
                ColorSpaceInfo::srgb()
            };
        }

        let capped = (count as usize).min(8);
        let mut contexts: Vec<Option<IWICColorContext>> = Vec::with_capacity(capped);
        for _ in 0..capped {
            match factory.CreateColorContext() {
                Ok(ctx) => contexts.push(Some(ctx)),
                Err(_) => break,
            }
        }
        if contexts.is_empty() {
            return if is_hdr_native {
                ColorSpaceInfo::linear_hdr()
            } else {
                ColorSpaceInfo::srgb()
            };
        }

        let mut actual = 0u32;
        if frame.GetColorContexts(&mut contexts, &mut actual).is_err() {
            return if is_hdr_native {
                ColorSpaceInfo::linear_hdr()
            } else {
                ColorSpaceInfo::srgb()
            };
        }

        for ctx_opt in contexts.iter().take(actual as usize) {
            let Some(ctx) = ctx_opt.as_ref() else {
                continue;
            };
            let Ok(ctx_type) = ctx.GetType() else {
                continue;
            };
            if ctx_type == WICColorContextProfile {
                let mut byte_count = 0u32;
                let hr_bytes = (Interface::vtable(ctx).GetProfileBytes)(
                    ctx.as_raw(),
                    0,
                    std::ptr::null_mut(),
                    &mut byte_count,
                );
                if hr_bytes.is_ok() && byte_count > 0 && byte_count <= 8 * 1024 * 1024 {
                    let mut icc = vec![0u8; byte_count as usize];
                    let mut written = 0u32;
                    if ctx.GetProfileBytes(&mut icc, &mut written).is_ok() {
                        icc.truncate(written as usize);
                        let mut info = parse_icc_color_space(icc);
                        if is_hdr_native {
                            info.is_hdr = true;
                        }
                        return info;
                    }
                }
            } else if ctx_type == WICColorContextExifColorSpace {
                if let Ok(cs_id) = ctx.GetExifColorSpace() {
                    if cs_id == 2 {
                        return ColorSpaceInfo {
                            primaries: ColorPrimaries::AdobeRgb,
                            transfer: TransferFunction::Gamma(2.2),
                            is_hdr: is_hdr_native,
                            icc_profile: None,
                            description: "Adobe RGB (WIC)".into(),
                        };
                    }
                }
            }
        }

        if is_hdr_native {
            ColorSpaceInfo::linear_hdr()
        } else {
            ColorSpaceInfo::srgb()
        }
    }
}

/// Decodes image bytes using lazy Windows Imaging Component (WIC).
pub fn decode_wic_bytes(
    bytes: &[u8],
    container: ImageSourceFormat,
) -> Result<DecodedImage, DecodeError> {
    #[cfg(windows)]
    {
        win_wic::decode_bytes(bytes, container)
    }
    #[cfg(not(windows))]
    {
        let _ = bytes;
        Err(DecodeError::UnsupportedFormat(format!(
            "WIC fallback for {} is only available on Windows",
            container.display_name()
        )))
    }
}

/// Decodes an image file via lazy Windows Imaging Component (WIC).
pub fn decode_wic_file(
    path: &Path,
    container: ImageSourceFormat,
) -> Result<DecodedImage, DecodeError> {
    #[cfg(windows)]
    {
        win_wic::decode_file(path, container)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Err(DecodeError::UnsupportedFormat(format!(
            "WIC fallback for {} is only available on Windows",
            container.display_name()
        )))
    }
}
