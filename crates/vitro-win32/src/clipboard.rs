//! Windows clipboard integration for Vitro:
//! - `Ctrl+C`: Copies decoded image simultaneously as registered `"PNG"` (preserving full alpha)
//!   and `CF_DIBV5` (universal Windows paste compatibility).
//! - `Ctrl+V`: Reads `"PNG"`, `CF_DIBV5`, `CF_DIB`, or `CF_HDROP` file paths from clipboard.
//! - `Ctrl+Shift+C` / `Shift+C`: Copies UTF-16 Unicode text (`CF_UNICODETEXT`).

use std::ffi::OsString;
use std::io::Cursor;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::time::Duration;

use vitro_core::{f16_to_f32, DecodedImage, PixelFormat};

use crate::folder::str_to_wide_null;
use crate::Win32Error;

#[cfg(windows)]
use windows::core::PCWSTR;
#[cfg(windows)]
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
#[cfg(windows)]
use windows::Win32::Graphics::Gdi::{
    BITMAPINFOHEADER, BITMAPV5HEADER, BI_BITFIELDS, BI_RGB, LCS_GM_IMAGES,
};
#[cfg(windows)]
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
#[cfg(windows)]
use windows::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
};
#[cfg(windows)]
use windows::Win32::System::Ole::{CF_DIB, CF_DIBV5, CF_HDROP, CF_UNICODETEXT};
#[cfg(windows)]
use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};

/// Content retrieved from the Windows clipboard via [`paste_image`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardContent {
    /// Decoded RGBA8 image pixels (top-down, tightly packed 4 bytes/pixel).
    Image {
        width: u32,
        height: u32,
        rgba8: Vec<u8>,
    },
    /// File paths copied in Windows Explorer (`CF_HDROP`).
    Files(Vec<PathBuf>),
}

#[cfg(windows)]
struct ClipboardGuard;

#[cfg(windows)]
impl ClipboardGuard {
    /// Opens the system clipboard with brief retries to ride out transient locks
    /// held by Clipboard History or other processes.
    fn open(owner: Option<HWND>) -> Result<Self, Win32Error> {
        let mut last_err = None;
        for attempt in 0..12 {
            // SAFETY: Standard Win32 clipboard lock acquisition.
            match unsafe { OpenClipboard(owner.unwrap_or_default()) } {
                Ok(()) => return Ok(Self),
                Err(e) => {
                    last_err = Some(e);
                    if attempt < 11 {
                        std::thread::sleep(Duration::from_millis(8));
                    }
                }
            }
        }
        Err(Win32Error::Clipboard(format!(
            "OpenClipboard failed after retries: {:?}",
            last_err
        )))
    }
}

#[cfg(windows)]
impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        // SAFETY: Matches a successful `OpenClipboard` on the current thread.
        let _ = unsafe { CloseClipboard() };
    }
}

#[cfg(windows)]
fn register_png_format() -> Result<u32, Win32Error> {
    let wide = str_to_wide_null("PNG");
    // SAFETY: `wide` is NUL-terminated.
    let fmt = unsafe { RegisterClipboardFormatW(PCWSTR::from_raw(wide.as_ptr())) };
    if fmt == 0 {
        Err(Win32Error::Clipboard(
            "RegisterClipboardFormatW(\"PNG\") returned 0".into(),
        ))
    } else {
        Ok(fmt)
    }
}

#[cfg(windows)]
fn set_clipboard_bytes(format: u32, bytes: &[u8]) -> Result<(), Win32Error> {
    if bytes.is_empty() {
        return Err(Win32Error::Clipboard(
            "cannot place zero-length buffer on clipboard".into(),
        ));
    }

    // SAFETY: Allocates movable global memory, copies `bytes`, unlocks, and hands ownership to OS.
    unsafe {
        let hmem: HGLOBAL = GlobalAlloc(GMEM_MOVEABLE, bytes.len())
            .map_err(|e| Win32Error::Clipboard(format!("GlobalAlloc failed: {e}")))?;

        let ptr = GlobalLock(hmem);
        if ptr.is_null() {
            let _ = GlobalFree(hmem);
            return Err(Win32Error::Clipboard("GlobalLock returned null".into()));
        }

        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast::<u8>(), bytes.len());
        let _ = GlobalUnlock(hmem);

        if let Err(e) = SetClipboardData(format, HANDLE(hmem.0)) {
            let _ = GlobalFree(hmem);
            return Err(Win32Error::Clipboard(format!(
                "SetClipboardData(format={format}) failed: {e}"
            )));
        }
    }

    Ok(())
}

#[cfg(windows)]
fn get_clipboard_bytes(format: u32) -> Result<Option<Vec<u8>>, Win32Error> {
    // SAFETY: Clipboard is already open by caller's `ClipboardGuard`.
    unsafe {
        if IsClipboardFormatAvailable(format).is_err() {
            return Ok(None);
        }
        let handle = match GetClipboardData(format) {
            Ok(h) if !h.0.is_null() => h,
            _ => return Ok(None),
        };
        let hmem = HGLOBAL(handle.0);
        let size = GlobalSize(hmem);
        if size == 0 {
            return Ok(None);
        }
        let ptr = GlobalLock(hmem);
        if ptr.is_null() {
            return Err(Win32Error::Clipboard(
                "GlobalLock failed reading clipboard data".into(),
            ));
        }
        let slice = std::slice::from_raw_parts(ptr.cast::<u8>(), size);
        let copy = slice.to_vec();
        let _ = GlobalUnlock(hmem);
        Ok(Some(copy))
    }
}

/// Copies UTF-16 Unicode text (`CF_UNICODETEXT`) to the Windows clipboard
/// (used for `Ctrl+Shift+C` file path and `Shift+C` `#RRGGBBAA` pixel readout).
pub fn copy_text(text: &str) -> Result<(), Win32Error> {
    let _span = vitro_trace::span("win32", "clipboard_copy_text");

    #[cfg(windows)]
    {
        let wide = str_to_wide_null(text);
        let bytes =
            unsafe { std::slice::from_raw_parts(wide.as_ptr().cast::<u8>(), wide.len() * 2) };

        let _guard = ClipboardGuard::open(None)?;
        // SAFETY: Clipboard is open on this thread.
        unsafe { EmptyClipboard() }
            .map_err(|e| Win32Error::Clipboard(format!("EmptyClipboard failed: {e}")))?;

        set_clipboard_bytes(u32::from(CF_UNICODETEXT.0), bytes)?;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = text;
        Err(Win32Error::Clipboard(
            "Windows clipboard unavailable".into(),
        ))
    }
}

/// Reads UTF-16 Unicode text (`CF_UNICODETEXT`) from the Windows clipboard, if available.
pub fn read_text() -> Result<Option<String>, Win32Error> {
    #[cfg(windows)]
    {
        let _guard = ClipboardGuard::open(None)?;
        let Some(bytes) = get_clipboard_bytes(u32::from(CF_UNICODETEXT.0))? else {
            return Ok(None);
        };
        let mut units = Vec::with_capacity(bytes.len() / 2);
        for &[lo, hi] in bytes.as_chunks::<2>().0 {
            let u = u16::from_le_bytes([lo, hi]);
            if u == 0 {
                break;
            }
            units.push(u);
        }
        Ok(Some(String::from_utf16_lossy(&units)))
    }
    #[cfg(not(windows))]
    {
        Ok(None)
    }
}

/// Copies an uncompressed RGBA8 image to the Windows clipboard in both registered `"PNG"`
/// format (preserving transparency) and `CF_DIBV5` (universal Windows paste support).
pub fn copy_image_rgba8(width: u32, height: u32, rgba8: &[u8]) -> Result<(), Win32Error> {
    let _span = vitro_trace::span("win32", "clipboard_copy_image");
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| Win32Error::Clipboard("image dimensions overflow".into()))?;
    if width == 0 || height == 0 || rgba8.len() < expected {
        return Err(Win32Error::Clipboard(format!(
            "invalid RGBA8 buffer for {width}x{height} (got {} bytes, expected >= {expected})",
            rgba8.len()
        )));
    }

    let rgba = &rgba8[..expected];
    let png_bytes = encode_png_rgba8(width, height, rgba)?;
    let dibv5_bytes = encode_dibv5_from_rgba8(width, height, rgba);

    #[cfg(windows)]
    {
        let png_fmt = register_png_format()?;
        let _guard = ClipboardGuard::open(None)?;
        // SAFETY: Clipboard is open on this thread.
        unsafe { EmptyClipboard() }
            .map_err(|e| Win32Error::Clipboard(format!("EmptyClipboard failed: {e}")))?;

        // Put PNG first (modern apps prefer alpha-preserving PNG), then CF_DIBV5 (universal).
        set_clipboard_bytes(png_fmt, &png_bytes)?;
        set_clipboard_bytes(u32::from(CF_DIBV5.0), &dibv5_bytes)?;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (png_bytes, dibv5_bytes);
        Err(Win32Error::Clipboard(
            "Windows clipboard unavailable".into(),
        ))
    }
}

/// Converts a [`DecodedImage`]'s base mip level into RGBA8 and copies it to the clipboard.
pub fn copy_decoded_image(image: &DecodedImage) -> Result<(), Win32Error> {
    let mip0 = image
        .mips
        .first()
        .ok_or_else(|| Win32Error::Clipboard("decoded image contains no mip levels".into()))?;
    let w = mip0.width;
    let h = mip0.height;
    let pitch = mip0.row_pitch as usize;

    let mut rgba8 = Vec::with_capacity((w as usize) * (h as usize) * 4);
    match image.format {
        PixelFormat::Rgba8UnormSrgb | PixelFormat::Rgba8Unorm => {
            for y in 0..h as usize {
                let row_start = y * pitch;
                let row_end = row_start + (w as usize) * 4;
                let row = mip0
                    .data
                    .get(row_start..row_end)
                    .ok_or_else(|| Win32Error::Clipboard("truncated RGBA8 image buffer".into()))?;
                rgba8.extend_from_slice(row);
            }
        }
        PixelFormat::Bgra8UnormSrgb => {
            for y in 0..h as usize {
                let row_start = y * pitch;
                let row_end = row_start + (w as usize) * 4;
                let row = mip0
                    .data
                    .get(row_start..row_end)
                    .ok_or_else(|| Win32Error::Clipboard("truncated BGRA8 image buffer".into()))?;
                for &px in row.as_chunks::<4>().0 {
                    rgba8.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
                }
            }
        }
        PixelFormat::Rgba16Float => {
            let linear_to_srgb_u8 = |v: f32| -> u8 {
                let c = v.clamp(0.0, 1.0);
                let srgb = if c <= 0.003_130_8 {
                    c * 12.92
                } else {
                    1.055 * c.powf(1.0 / 2.4) - 0.055
                };
                (srgb.clamp(0.0, 1.0) * 255.0).round() as u8
            };
            for y in 0..h as usize {
                let row_start = y * pitch;
                let row_end = row_start + (w as usize) * 8;
                let row = mip0.data.get(row_start..row_end).ok_or_else(|| {
                    Win32Error::Clipboard("truncated RGBA16F image buffer".into())
                })?;
                for &px in row.as_chunks::<8>().0 {
                    let r = f16_to_f32(u16::from_le_bytes([px[0], px[1]]));
                    let g = f16_to_f32(u16::from_le_bytes([px[2], px[3]]));
                    let b = f16_to_f32(u16::from_le_bytes([px[4], px[5]]));
                    let a = f16_to_f32(u16::from_le_bytes([px[6], px[7]]));
                    rgba8.push(linear_to_srgb_u8(r));
                    rgba8.push(linear_to_srgb_u8(g));
                    rgba8.push(linear_to_srgb_u8(b));
                    rgba8.push((a.clamp(0.0, 1.0) * 255.0).round() as u8);
                }
            }
        }
        other => {
            return Err(Win32Error::Clipboard(format!(
                "direct clipboard copy for block-compressed format {} requires GPU readback",
                other.display_name()
            )));
        }
    }

    copy_image_rgba8(w, h, &rgba8)
}

/// Reads an image or Explorer file list from the Windows clipboard (`Ctrl+V`).
/// Priority: registered `"PNG"` → `CF_DIBV5` → `CF_DIB` → `CF_HDROP`.
pub fn paste_image() -> Result<Option<ClipboardContent>, Win32Error> {
    let _span = vitro_trace::span("win32", "clipboard_paste_image");

    #[cfg(windows)]
    {
        let png_fmt = register_png_format()?;
        let _guard = ClipboardGuard::open(None)?;

        if let Some(png_bytes) = get_clipboard_bytes(png_fmt)? {
            if let Ok((width, height, rgba8)) = decode_png_rgba8(&png_bytes) {
                return Ok(Some(ClipboardContent::Image {
                    width,
                    height,
                    rgba8,
                }));
            }
        }

        if let Some(dibv5_bytes) = get_clipboard_bytes(u32::from(CF_DIBV5.0))? {
            if let Ok((width, height, rgba8)) = decode_dib_to_rgba8(&dibv5_bytes) {
                return Ok(Some(ClipboardContent::Image {
                    width,
                    height,
                    rgba8,
                }));
            }
        }

        if let Some(dib_bytes) = get_clipboard_bytes(u32::from(CF_DIB.0))? {
            if let Ok((width, height, rgba8)) = decode_dib_to_rgba8(&dib_bytes) {
                return Ok(Some(ClipboardContent::Image {
                    width,
                    height,
                    rgba8,
                }));
            }
        }

        // SAFETY: Clipboard is open on this thread.
        unsafe {
            if IsClipboardFormatAvailable(u32::from(CF_HDROP.0)).is_ok() {
                if let Ok(handle) = GetClipboardData(u32::from(CF_HDROP.0)) {
                    if !handle.0.is_null() {
                        let files = read_hdrop_paths(HDROP(handle.0));
                        if !files.is_empty() {
                            return Ok(Some(ClipboardContent::Files(files)));
                        }
                    }
                }
            }
        }

        Ok(None)
    }
    #[cfg(not(windows))]
    {
        Ok(None)
    }
}

#[cfg(windows)]
pub(crate) fn read_hdrop_paths(hdrop: HDROP) -> Vec<PathBuf> {
    // SAFETY: Caller passes a valid `HDROP` from `WM_DROPFILES` or `CF_HDROP`.
    unsafe {
        let count = DragQueryFileW(hdrop, u32::MAX, None);
        let mut paths = Vec::with_capacity(count as usize);
        for i in 0..count {
            let len = DragQueryFileW(hdrop, i, None);
            if len == 0 {
                continue;
            }
            let mut buf = vec![0u16; (len as usize) + 1];
            let written = DragQueryFileW(hdrop, i, Some(&mut buf));
            if written > 0 {
                paths.push(PathBuf::from(OsString::from_wide(&buf[..written as usize])));
            }
        }
        paths
    }
}

// ---------------------------------------------------------------------------
// PNG & DIB/DIBV5 encoding / decoding helpers
// ---------------------------------------------------------------------------

pub(crate) fn encode_png_rgba8(
    width: u32,
    height: u32,
    rgba8: &[u8],
) -> Result<Vec<u8>, Win32Error> {
    let mut out = Vec::with_capacity(rgba8.len() / 2 + 128);
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder
            .write_header()
            .map_err(|e| Win32Error::Clipboard(format!("PNG header encode failed: {e}")))?;
        writer
            .write_image_data(rgba8)
            .map_err(|e| Win32Error::Clipboard(format!("PNG pixel encode failed: {e}")))?;
    }
    Ok(out)
}

pub(crate) fn decode_png_rgba8(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), Win32Error> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder
        .read_info()
        .map_err(|e| Win32Error::Clipboard(format!("PNG decode failed: {e}")))?;

    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader
        .next_frame(&mut buf)
        .map_err(|e| Win32Error::Clipboard(format!("PNG frame decode failed: {e}")))?;
    let raw = &buf[..info.buffer_size()];

    let rgba8 = match info.color_type {
        png::ColorType::Rgba => raw.to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for &px in raw.as_chunks::<3>().0 {
                out.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for &px in raw.as_chunks::<2>().0 {
                out.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
            }
            out
        }
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for &g in raw {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        other => {
            return Err(Win32Error::Clipboard(format!(
                "unsupported clipboard PNG color type: {other:?}"
            )));
        }
    };

    Ok((info.width, info.height, rgba8))
}

/// Encodes tightly-packed RGBA8 into a standard bottom-up 32-bit `BITMAPV5HEADER` (`CF_DIBV5`)
/// payload with explicit BGRA bitfield masks and `LCS_sRGB`.
#[cfg(windows)]
pub(crate) fn encode_dibv5_from_rgba8(width: u32, height: u32, rgba8: &[u8]) -> Vec<u8> {
    let header_size = std::mem::size_of::<BITMAPV5HEADER>();
    let pixel_bytes = (width as usize) * (height as usize) * 4;

    const LCS_SRGB: u32 = 0x7352_4742; // 'sRGB' FourCC
    let header = BITMAPV5HEADER {
        bV5Size: header_size as u32,
        bV5Width: width as i32,
        bV5Height: height as i32, // bottom-up for universal Win32 compatibility
        bV5Planes: 1,
        bV5BitCount: 32,
        bV5Compression: BI_BITFIELDS,
        bV5SizeImage: pixel_bytes as u32,
        bV5XPelsPerMeter: 0,
        bV5YPelsPerMeter: 0,
        bV5ClrUsed: 0,
        bV5ClrImportant: 0,
        bV5RedMask: 0x00FF_0000,
        bV5GreenMask: 0x0000_FF00,
        bV5BlueMask: 0x0000_00FF,
        bV5AlphaMask: 0xFF00_0000,
        bV5CSType: LCS_SRGB,
        bV5Intent: LCS_GM_IMAGES as u32,
        ..Default::default()
    };

    let mut out = Vec::with_capacity(header_size + pixel_bytes);
    // SAFETY: `BITMAPV5HEADER` is a plain Win32 C repr struct with no uninit references.
    let header_bytes = unsafe {
        std::slice::from_raw_parts((&header as *const BITMAPV5HEADER).cast::<u8>(), header_size)
    };
    out.extend_from_slice(header_bytes);

    let row_bytes = (width as usize) * 4;
    for y in (0..height as usize).rev() {
        let row = &rgba8[y * row_bytes..(y + 1) * row_bytes];
        for &px in row.as_chunks::<4>().0 {
            out.push(px[2]); // B
            out.push(px[1]); // G
            out.push(px[0]); // R
            out.push(px[3]); // A
        }
    }

    out
}

#[cfg(not(windows))]
pub(crate) fn encode_dibv5_from_rgba8(_width: u32, _height: u32, _rgba8: &[u8]) -> Vec<u8> {
    Vec::new()
}

/// Maximum single dimension accepted from untrusted clipboard DIB headers.
#[cfg(windows)]
const MAX_CLIPBOARD_DIB_DIM: u32 = 32_768;
/// Maximum total pixel count accepted from untrusted clipboard DIB headers (64 MP -> 256 MiB RGBA8).
#[cfg(windows)]
const MAX_CLIPBOARD_DIB_PIXELS: usize = 64 * 1024 * 1024;

/// Decodes a `CF_DIB` (`BITMAPINFOHEADER`) or `CF_DIBV5` (`BITMAPV5HEADER`) payload into
/// top-down tightly-packed RGBA8 pixels.
#[cfg(windows)]
pub(crate) fn decode_dib_to_rgba8(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), Win32Error> {
    let min_hdr = std::mem::size_of::<BITMAPINFOHEADER>();
    if bytes.len() < min_hdr {
        return Err(Win32Error::Clipboard(
            "DIB buffer smaller than BITMAPINFOHEADER".into(),
        ));
    }

    // SAFETY: Length verified above; reading unaligned avoids alignment UB.
    let hdr = unsafe { std::ptr::read_unaligned(bytes.as_ptr().cast::<BITMAPINFOHEADER>()) };
    let header_size = hdr.biSize as usize;
    if header_size < min_hdr || header_size > bytes.len() {
        return Err(Win32Error::Clipboard(format!(
            "invalid DIB header size: {header_size}"
        )));
    }
    if hdr.biWidth <= 0 || hdr.biHeight == 0 {
        return Err(Win32Error::Clipboard(
            "DIB has non-positive dimensions".into(),
        ));
    }

    let width = hdr.biWidth as u32;
    let height = hdr.biHeight.unsigned_abs();
    if width > MAX_CLIPBOARD_DIB_DIM || height > MAX_CLIPBOARD_DIB_DIM {
        return Err(Win32Error::Clipboard(format!(
            "DIB dimensions {width}x{height} exceed safety cap ({MAX_CLIPBOARD_DIB_DIM})"
        )));
    }
    let pixel_count = (width as usize)
        .checked_mul(height as usize)
        .filter(|&px| px <= MAX_CLIPBOARD_DIB_PIXELS)
        .ok_or_else(|| {
            Win32Error::Clipboard(format!(
                "DIB pixel count for {width}x{height} exceeds safety cap"
            ))
        })?;
    let out_bytes = pixel_count
        .checked_mul(4)
        .ok_or_else(|| Win32Error::Clipboard("DIB output buffer size overflow".into()))?;

    let top_down = hdr.biHeight < 0;
    let bpp = hdr.biBitCount;
    let compression = hdr.biCompression;

    // Default BGRA bit masks.
    let mut r_mask: u32 = 0x00FF_0000;
    let mut g_mask: u32 = 0x0000_FF00;
    let mut b_mask: u32 = 0x0000_00FF;
    let mut a_mask: u32 = 0xFF00_0000;
    let color_table_bytes = (hdr.biClrUsed as usize)
        .checked_mul(4)
        .ok_or_else(|| Win32Error::Clipboard("DIB color table size overflow".into()))?;
    let mut pixel_offset = header_size
        .checked_add(color_table_bytes)
        .ok_or_else(|| Win32Error::Clipboard("DIB pixel offset overflow".into()))?;

    if header_size >= std::mem::size_of::<BITMAPV5HEADER>() {
        // SAFETY: `header_size >= size_of::<BITMAPV5HEADER>()` and `<= bytes.len()`.
        let v5 = unsafe { std::ptr::read_unaligned(bytes.as_ptr().cast::<BITMAPV5HEADER>()) };
        if compression == BI_BITFIELDS.0 {
            r_mask = v5.bV5RedMask;
            g_mask = v5.bV5GreenMask;
            b_mask = v5.bV5BlueMask;
            a_mask = v5.bV5AlphaMask;
        }
    } else if header_size == min_hdr && compression == BI_BITFIELDS.0 {
        // 40-byte BITMAPINFOHEADER stores 3 DWORD masks directly after the header.
        let masks_end = header_size
            .checked_add(12)
            .ok_or_else(|| Win32Error::Clipboard("DIB bitfields header overflow".into()))?;
        if bytes.len() < masks_end {
            return Err(Win32Error::Clipboard("truncated BI_BITFIELDS masks".into()));
        }
        r_mask = u32::from_le_bytes(bytes[header_size..header_size + 4].try_into().unwrap());
        g_mask = u32::from_le_bytes(bytes[header_size + 4..header_size + 8].try_into().unwrap());
        b_mask = u32::from_le_bytes(bytes[header_size + 8..header_size + 12].try_into().unwrap());
        a_mask = !(r_mask | g_mask | b_mask);
        pixel_offset = pixel_offset
            .checked_add(12)
            .ok_or_else(|| Win32Error::Clipboard("DIB pixel offset overflow".into()))?;
    }

    if compression != BI_RGB.0 && compression != BI_BITFIELDS.0 {
        return Err(Win32Error::Clipboard(format!(
            "unsupported DIB compression: {compression}"
        )));
    }

    let pixels = bytes
        .get(pixel_offset..)
        .ok_or_else(|| Win32Error::Clipboard("DIB pixel offset out of range".into()))?;

    // Validate source byte length with checked arithmetic BEFORE allocating the output buffer.
    let src_stride = match bpp {
        32 => (width as usize)
            .checked_mul(4)
            .ok_or_else(|| Win32Error::Clipboard("32-bit DIB stride overflow".into()))?,
        24 => (width as usize)
            .checked_mul(3)
            .and_then(|v| v.checked_add(3))
            .map(|v| v & !3)
            .ok_or_else(|| Win32Error::Clipboard("24-bit DIB stride overflow".into()))?,
        other => {
            return Err(Win32Error::Clipboard(format!(
                "unsupported DIB bit depth: {other} bpp"
            )));
        }
    };
    let needed = src_stride
        .checked_mul(height as usize)
        .ok_or_else(|| Win32Error::Clipboard("DIB pixel buffer size overflow".into()))?;
    if pixels.len() < needed {
        return Err(Win32Error::Clipboard(format!(
            "truncated {bpp}-bit DIB pixels (got {} bytes, need {needed})",
            pixels.len()
        )));
    }

    let mut rgba8 = vec![0u8; out_bytes];

    match bpp {
        32 => {
            let stride = src_stride;
            let mut any_nonzero_alpha = false;
            for dst_y in 0..height as usize {
                let src_y = if top_down {
                    dst_y
                } else {
                    (height as usize) - 1 - dst_y
                };
                let src_row = &pixels[src_y * stride..(src_y + 1) * stride];
                let dst_row = &mut rgba8[dst_y * stride..(dst_y + 1) * stride];

                if compression == BI_RGB.0
                    || (r_mask == 0x00FF_0000 && g_mask == 0x0000_FF00 && b_mask == 0x0000_00FF)
                {
                    for (src_px, dst_px) in src_row
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .zip(dst_row.as_chunks_mut::<4>().0.iter_mut())
                    {
                        dst_px[0] = src_px[2];
                        dst_px[1] = src_px[1];
                        dst_px[2] = src_px[0];
                        let a = if a_mask == 0 { 255 } else { src_px[3] };
                        if a != 0 {
                            any_nonzero_alpha = true;
                        }
                        dst_px[3] = a;
                    }
                } else {
                    for (src_px, dst_px) in src_row
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .zip(dst_row.as_chunks_mut::<4>().0.iter_mut())
                    {
                        let word = u32::from_le_bytes(*src_px);
                        dst_px[0] = extract_mask_u8(word, r_mask);
                        dst_px[1] = extract_mask_u8(word, g_mask);
                        dst_px[2] = extract_mask_u8(word, b_mask);
                        let a = if a_mask == 0 {
                            255
                        } else {
                            extract_mask_u8(word, a_mask)
                        };
                        if a != 0 {
                            any_nonzero_alpha = true;
                        }
                        dst_px[3] = a;
                    }
                }
            }

            // Classic GDI 32-bit `BI_RGB` bitmaps leave the unused alpha byte as 0 for opaque images.
            if compression == BI_RGB.0 && !any_nonzero_alpha {
                for px in rgba8.as_chunks_mut::<4>().0 {
                    px[3] = 255;
                }
            }
        }
        24 => {
            for dst_y in 0..height as usize {
                let src_y = if top_down {
                    dst_y
                } else {
                    (height as usize) - 1 - dst_y
                };
                let src_row =
                    &pixels[src_y * src_stride..src_y * src_stride + (width as usize) * 3];
                let dst_row =
                    &mut rgba8[dst_y * (width as usize) * 4..(dst_y + 1) * (width as usize) * 4];
                for (src_px, dst_px) in src_row
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .zip(dst_row.as_chunks_mut::<4>().0.iter_mut())
                {
                    dst_px[0] = src_px[2];
                    dst_px[1] = src_px[1];
                    dst_px[2] = src_px[0];
                    dst_px[3] = 255;
                }
            }
        }
        _ => unreachable!("bit depth validated above"),
    }

    Ok((width, height, rgba8))
}

#[inline]
fn extract_mask_u8(word: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let max_val = mask >> shift;
    let raw = (word & mask) >> shift;
    if max_val == 255 {
        raw as u8
    } else if max_val == 0 {
        0
    } else {
        ((raw as u64 * 255) / (max_val as u64)) as u8
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Serialize OS clipboard tests so parallel test threads never race on the global Windows clipboard.
    static CLIPBOARD_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn dibv5_and_png_codec_preserve_exact_rgba_and_alpha() {
        let w = 2u32;
        let h = 2u32;
        let rgba = vec![
            255, 0, 0, 255, // top-left: opaque red
            0, 255, 0, 128, // top-right: semi-transparent green
            0, 0, 255, 64, // bottom-left: translucent blue
            200, 150, 100, 0, // bottom-right: fully transparent
        ];

        let png = encode_png_rgba8(w, h, &rgba).expect("encode PNG");
        let (pw, ph, p_rgba) = decode_png_rgba8(&png).expect("decode PNG");
        assert_eq!((pw, ph), (w, h));
        assert_eq!(p_rgba, rgba);

        let dib = encode_dibv5_from_rgba8(w, h, &rgba);
        let (dw, dh, d_rgba) = decode_dib_to_rgba8(&dib).expect("decode DIBV5");
        assert_eq!((dw, dh), (w, h));
        assert_eq!(d_rgba, rgba);
    }

    #[test]
    fn decode_24bit_padded_dib_and_32bit_opaque_bi_rgb_screenshot() {
        // 1. Odd width (3x2) 24-bit bottom-up BGR DIB with 4-byte row padding (9 bytes -> 12 stride)
        let hdr24 = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: 3,
            biHeight: 2, // bottom-up
            biPlanes: 1,
            biBitCount: 24,
            biCompression: BI_RGB.0,
            ..Default::default()
        };
        let mut dib24 = Vec::new();
        let hdr_bytes = unsafe {
            std::slice::from_raw_parts(
                (&hdr24 as *const BITMAPINFOHEADER).cast::<u8>(),
                std::mem::size_of::<BITMAPINFOHEADER>(),
            )
        };
        dib24.extend_from_slice(hdr_bytes);
        // Bottom row (y=1): 3 BGR pixels + 3 padding bytes
        dib24.extend_from_slice(&[10, 20, 30, 40, 50, 60, 70, 80, 90, 0, 0, 0]);
        // Top row (y=0): 3 BGR pixels + 3 padding bytes
        dib24.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 0, 0, 0]);

        let (w, h, rgba) = decode_dib_to_rgba8(&dib24).expect("decode 24-bit DIB");
        assert_eq!((w, h), (3, 2));
        // Top-left pixel (y=0, x=0): BGR(1,2,3) -> RGBA(3,2,1,255)
        assert_eq!(&rgba[0..4], &[3, 2, 1, 255]);
        // Bottom-right pixel (y=1, x=2): BGR(70,80,90) -> RGBA(90,80,70,255)
        assert_eq!(&rgba[20..24], &[90, 80, 70, 255]);

        // 2. 32-bit BI_RGB screenshot where GDI leaves all alpha bytes as 0 -> restored to 255!
        let hdr32 = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: 1,
            biHeight: -1, // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        };
        let mut dib32 = Vec::new();
        let hdr32_bytes = unsafe {
            std::slice::from_raw_parts(
                (&hdr32 as *const BITMAPINFOHEADER).cast::<u8>(),
                std::mem::size_of::<BITMAPINFOHEADER>(),
            )
        };
        dib32.extend_from_slice(hdr32_bytes);
        dib32.extend_from_slice(&[50, 100, 200, 0]); // BGRA with zero alpha

        let (w32, h32, rgba32) = decode_dib_to_rgba8(&dib32).expect("decode 32-bit BI_RGB");
        assert_eq!((w32, h32), (1, 1));
        assert_eq!(rgba32, vec![200, 100, 50, 255]);
    }

    #[test]
    fn untrusted_dib_headers_rejected_without_allocation_or_overflow() {
        let make_header_bytes = |hdr: &BITMAPINFOHEADER| -> Vec<u8> {
            unsafe {
                std::slice::from_raw_parts(
                    (hdr as *const BITMAPINFOHEADER).cast::<u8>(),
                    std::mem::size_of::<BITMAPINFOHEADER>(),
                )
            }
            .to_vec()
        };

        // 1. Dimensions exceeding MAX_CLIPBOARD_DIB_DIM (32,768)
        let huge_dim = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: 100_000,
            biHeight: 100_000,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        };
        assert!(decode_dib_to_rgba8(&make_header_bytes(&huge_dim)).is_err());

        // 2. Total pixel count exceeding MAX_CLIPBOARD_DIB_PIXELS (16384x16384 = 256 MP)
        let huge_pixels = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: 16_384,
            biHeight: 16_384,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        };
        assert!(decode_dib_to_rgba8(&make_header_bytes(&huge_pixels)).is_err());

        // 3. i32::MIN height must not overflow abs() or panic
        let min_height = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: 4,
            biHeight: i32::MIN,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        };
        assert!(decode_dib_to_rgba8(&make_header_bytes(&min_height)).is_err());

        // 4. Huge biClrUsed must not overflow pixel_offset
        let huge_palette = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: 2,
            biHeight: 2,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            biClrUsed: u32::MAX,
            ..Default::default()
        };
        assert!(decode_dib_to_rgba8(&make_header_bytes(&huge_palette)).is_err());

        // 5. Valid dimensions (4096x4096) with truncated payload rejected BEFORE allocating 64 MiB
        let truncated = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: 4096,
            biHeight: 4096,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        };
        assert!(decode_dib_to_rgba8(&make_header_bytes(&truncated)).is_err());
    }

    #[test]
    fn clipboard_text_and_image_roundtrip() {
        let _lock = CLIPBOARD_TEST_LOCK.lock().unwrap();

        // 1. UTF-16 text roundtrip (including Unicode & hex pixel format)
        let sample_text = "#FF3B5CFF — C:\\Photos\\日本語\\shot.png";
        copy_text(sample_text).expect("copy text");
        let got_text = read_text().expect("read text");
        assert_eq!(got_text.as_deref(), Some(sample_text));

        // 2. Image roundtrip (both PNG and CF_DIBV5 set simultaneously)
        let w = 4u32;
        let h = 2u32;
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                rgba.extend_from_slice(&[
                    (x * 60) as u8,
                    (y * 120 + 30) as u8,
                    200,
                    if x == 0 { 96 } else { 255 },
                ]);
            }
        }
        copy_image_rgba8(w, h, &rgba).expect("copy image");

        // Verify CF_DIBV5 is ALSO present alongside PNG!
        {
            let _guard = ClipboardGuard::open(None).expect("open clipboard");
            let dib_bytes = get_clipboard_bytes(u32::from(CF_DIBV5.0))
                .expect("query DIBV5")
                .expect("CF_DIBV5 must be populated");
            let (dw, dh, d_rgba) = decode_dib_to_rgba8(&dib_bytes).expect("decode DIBV5");
            assert_eq!((dw, dh), (w, h));
            assert_eq!(d_rgba, rgba);
        }

        let pasted = paste_image().expect("paste image");
        assert_eq!(
            pasted,
            Some(ClipboardContent::Image {
                width: w,
                height: h,
                rgba8: rgba,
            })
        );
    }
}
