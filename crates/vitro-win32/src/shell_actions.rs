//! Native Win32 shell actions for Vitro v0.2:
//! - Print via Windows Print Pictures wizard (`ShellExecuteW("print")`)
//! - Share via `CF_HDROP` file clipboard handoff (works reliably for portable unpackaged `.exe`)
//! - Native Windows 11 Save As dialog (`IFileSaveDialog`) with Original / PNG / JPEG / WebP filters

use std::path::{Path, PathBuf};

use crate::folder::str_to_wide_null;
use crate::Win32Error;

#[cfg(windows)]
use windows::core::{PCWSTR, PWSTR};
#[cfg(windows)]
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
#[cfg(windows)]
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
#[cfg(windows)]
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
#[cfg(windows)]
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
#[cfg(windows)]
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
#[cfg(windows)]
use windows::Win32::UI::Shell::{
    FileSaveDialog, IFileSaveDialog, ShellExecuteW, DROPFILES, FOS_FORCEFILESYSTEM,
    FOS_OVERWRITEPROMPT, FOS_PATHMUSTEXIST, SIGDN_FILESYSPATH,
};
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::{
    SystemParametersInfoW, SPIF_SENDCHANGE, SPIF_UPDATEINIFILE, SPI_SETDESKWALLPAPER, SW_SHOWNORMAL,
};

/// Selected export format from the native Save As dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    Original,
    Png,
    Jpeg,
    Webp,
}

/// Result of the native Win32 Save As dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveDialogSelection {
    pub path: PathBuf,
    pub format: ExportFormat,
}

/// Opens an `https://` URL in the user's default web browser via `ShellExecuteW`.
pub fn open_url(hwnd: isize, url: &str) -> Result<(), Win32Error> {
    if !url.starts_with("https://") && !url.starts_with("http://") {
        return Err(Win32Error::Api("Refused non-HTTP(S) URL".into()));
    }
    #[cfg(windows)]
    {
        let verb = str_to_wide_null("open");
        let target = str_to_wide_null(url);
        let res = unsafe {
            ShellExecuteW(
                HWND(hwnd as *mut core::ffi::c_void),
                PCWSTR::from_raw(verb.as_ptr()),
                PCWSTR::from_raw(target.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        if (res.0 as isize) <= 32 {
            return Err(Win32Error::Api(format!(
                "ShellExecuteW('open') failed with code {}",
                res.0 as isize
            )));
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (hwnd, url);
        Ok(())
    }
}

/// Launches Windows' native Print Pictures wizard for `path`.
pub fn print_file(hwnd: isize, path: &Path) -> Result<(), Win32Error> {
    #[cfg(windows)]
    {
        let verb = str_to_wide_null("print");
        let target = str_to_wide_null(&path.to_string_lossy());
        // SAFETY: Valid NUL-terminated UTF-16 verb and file path.
        let res = unsafe {
            ShellExecuteW(
                HWND(hwnd as *mut core::ffi::c_void),
                PCWSTR::from_raw(verb.as_ptr()),
                PCWSTR::from_raw(target.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        if (res.0 as isize) <= 32 {
            return Err(Win32Error::Api(format!(
                "ShellExecuteW('print') failed with code {}",
                res.0 as isize
            )));
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (hwnd, path);
        Ok(())
    }
}

/// Copies `path` to the Windows clipboard as a native `CF_HDROP` file drop list so the user
/// can paste the image file directly into Discord, WhatsApp, Teams, Email, or File Explorer.
pub fn copy_file_to_clipboard_hdrop(path: &Path) -> Result<(), Win32Error> {
    #[cfg(windows)]
    {
        const CF_HDROP: u32 = 15;
        let path_str = path.to_string_lossy();
        let mut wide: Vec<u16> = path_str.encode_utf16().collect();
        wide.push(0); // NUL-terminate path
        wide.push(0); // Double-NUL terminate file list

        let header_size = std::mem::size_of::<DROPFILES>();
        let total_bytes = header_size + wide.len() * 2;

        unsafe {
            let hmem: HGLOBAL = GlobalAlloc(GMEM_MOVEABLE, total_bytes)
                .map_err(|e| Win32Error::Clipboard(format!("GlobalAlloc failed: {e}")))?;
            let ptr = GlobalLock(hmem);
            if ptr.is_null() {
                let _ = GlobalFree(hmem);
                return Err(Win32Error::Clipboard("GlobalLock returned null".into()));
            }

            let header = DROPFILES {
                pFiles: header_size as u32,
                pt: Default::default(),
                fNC: false.into(),
                fWide: true.into(),
            };
            std::ptr::copy_nonoverlapping(
                (&header as *const DROPFILES).cast::<u8>(),
                ptr.cast::<u8>(),
                header_size,
            );
            std::ptr::copy_nonoverlapping(
                wide.as_ptr().cast::<u8>(),
                ptr.cast::<u8>().add(header_size),
                wide.len() * 2,
            );
            let _ = GlobalUnlock(hmem);

            if OpenClipboard(HWND::default()).is_err() {
                let _ = GlobalFree(hmem);
                return Err(Win32Error::Clipboard("OpenClipboard failed".into()));
            }
            let _ = EmptyClipboard();
            let set_res = SetClipboardData(CF_HDROP, HANDLE(hmem.0));
            let _ = CloseClipboard();

            if set_res.is_err() {
                // Only free if SetClipboardData did not take ownership.
                let _ = GlobalFree(hmem);
                return Err(Win32Error::Clipboard(
                    "SetClipboardData(CF_HDROP) failed".into(),
                ));
            }
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Ok(())
    }
}

/// Opens a native Windows 11 `IFileSaveDialog` allowing the user to save a copy in the original
/// format or convert/export to PNG, JPEG, or WebP.
pub fn pick_save_as_path(
    hwnd: isize,
    source_path: Option<&Path>,
) -> Result<Option<SaveDialogSelection>, Win32Error> {
    #[cfg(windows)]
    {
        let has_original = source_path.is_some();
        let orig_ext = source_path
            .and_then(|p| p.extension())
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_else(|| "png".to_string());
        let stem = source_path
            .and_then(|p| p.file_stem())
            .and_then(|s| s.to_str())
            .unwrap_or("image");

        unsafe {
            let com_hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let should_uninit = com_hr.is_ok();
            struct ComGuard(bool);
            impl Drop for ComGuard {
                fn drop(&mut self) {
                    if self.0 {
                        unsafe { CoUninitialize() };
                    }
                }
            }
            let _com_guard = ComGuard(should_uninit);

            let dialog: IFileSaveDialog =
                CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER).map_err(|e| {
                    Win32Error::Api(format!("CoCreateInstance(FileSaveDialog): {e}"))
                })?;

            let opts = dialog
                .GetOptions()
                .map_err(|e| Win32Error::Api(format!("GetOptions: {e}")))?;
            let _ = dialog
                .SetOptions(opts | FOS_OVERWRITEPROMPT | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST);

            let orig_label = str_to_wide_null(&format!("Original Format (*.{orig_ext})"));
            let orig_spec = str_to_wide_null(&format!("*.{orig_ext}"));
            let png_label = str_to_wide_null("PNG Image (*.png)");
            let png_spec = str_to_wide_null("*.png");
            let jpg_label = str_to_wide_null("JPEG Image (*.jpg)");
            let jpg_spec = str_to_wide_null("*.jpg;*.jpeg");
            let webp_label = str_to_wide_null("WebP Image (*.webp)");
            let webp_spec = str_to_wide_null("*.webp");

            let mut filters = Vec::with_capacity(4);
            if has_original {
                filters.push(COMDLG_FILTERSPEC {
                    pszName: PCWSTR::from_raw(orig_label.as_ptr()),
                    pszSpec: PCWSTR::from_raw(orig_spec.as_ptr()),
                });
            }
            filters.push(COMDLG_FILTERSPEC {
                pszName: PCWSTR::from_raw(png_label.as_ptr()),
                pszSpec: PCWSTR::from_raw(png_spec.as_ptr()),
            });
            filters.push(COMDLG_FILTERSPEC {
                pszName: PCWSTR::from_raw(jpg_label.as_ptr()),
                pszSpec: PCWSTR::from_raw(jpg_spec.as_ptr()),
            });
            filters.push(COMDLG_FILTERSPEC {
                pszName: PCWSTR::from_raw(webp_label.as_ptr()),
                pszSpec: PCWSTR::from_raw(webp_spec.as_ptr()),
            });

            let _ = dialog.SetFileTypes(&filters);
            let _ = dialog.SetFileTypeIndex(1);

            let default_name = str_to_wide_null(&format!("{stem}_copy.{orig_ext}"));
            let _ = dialog.SetFileName(PCWSTR::from_raw(default_name.as_ptr()));
            let default_ext = str_to_wide_null(&orig_ext);
            let _ = dialog.SetDefaultExtension(PCWSTR::from_raw(default_ext.as_ptr()));

            // Show modal Save As dialog; HRESULT_FROM_WIN32(ERROR_CANCELLED) == 0x800704C7
            if let Err(err) = dialog.Show(HWND(hwnd as *mut core::ffi::c_void)) {
                if err.code().0 as u32 == 0x8007_04C7 {
                    return Ok(None);
                }
                return Err(Win32Error::Api(format!(
                    "FileSaveDialog::Show failed: {err}"
                )));
            }

            let item = dialog
                .GetResult()
                .map_err(|e| Win32Error::Api(format!("GetResult: {e}")))?;
            let raw_path: PWSTR = item
                .GetDisplayName(SIGDN_FILESYSPATH)
                .map_err(|e| Win32Error::Api(format!("GetDisplayName: {e}")))?;
            let path_str = raw_path
                .to_string()
                .map_err(|e| Win32Error::Api(format!("UTF-16 path decode: {e}")))?;
            CoTaskMemFree(Some(raw_path.0.cast()));

            let type_idx = dialog.GetFileTypeIndex().unwrap_or(1);
            let chosen_path = PathBuf::from(path_str);
            let format = resolve_export_format(&chosen_path, type_idx, has_original);

            Ok(Some(SaveDialogSelection {
                path: chosen_path,
                format,
            }))
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (hwnd, source_path);
        Ok(None)
    }
}

/// Resolves the target export format from the chosen file extension and Save As filter index.
pub fn resolve_export_format(
    path: &Path,
    filter_index_1based: u32,
    has_original: bool,
) -> ExportFormat {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());

    let by_filter = if has_original {
        match filter_index_1based {
            1 => ExportFormat::Original,
            2 => ExportFormat::Png,
            3 => ExportFormat::Jpeg,
            4 => ExportFormat::Webp,
            _ => ExportFormat::Original,
        }
    } else {
        match filter_index_1based {
            1 => ExportFormat::Png,
            2 => ExportFormat::Jpeg,
            3 => ExportFormat::Webp,
            _ => ExportFormat::Png,
        }
    };

    if by_filter != ExportFormat::Original {
        return by_filter;
    }

    match ext.as_deref() {
        Some("png") if !has_original => ExportFormat::Png,
        Some("jpg" | "jpeg") if !has_original => ExportFormat::Jpeg,
        Some("webp") if !has_original => ExportFormat::Webp,
        _ => by_filter,
    }
}

/// Opens Windows File Explorer with `path` selected.
pub fn show_in_folder(path: &Path) -> Result<(), Win32Error> {
    #[cfg(windows)]
    {
        let verb = str_to_wide_null("open");
        let exe = str_to_wide_null("explorer.exe");
        let args = str_to_wide_null(&format!("/select,\"{}\"", path.display()));
        let res = unsafe {
            ShellExecuteW(
                HWND::default(),
                PCWSTR::from_raw(verb.as_ptr()),
                PCWSTR::from_raw(exe.as_ptr()),
                PCWSTR::from_raw(args.as_ptr()),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        if (res.0 as isize) <= 32 {
            return Err(Win32Error::Api(format!(
                "Failed to open Explorer for {}",
                path.display()
            )));
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Ok(())
    }
}

/// Sets `path` as the current Windows desktop wallpaper via `SystemParametersInfoW`.
pub fn set_as_desktop_wallpaper(path: &Path) -> Result<(), Win32Error> {
    #[cfg(windows)]
    {
        let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        // Strip extended-length `\\?\` prefix which SystemParametersInfoW dislikes.
        let clean_str = canonical.to_string_lossy();
        let clean_str = clean_str.strip_prefix(r"\\?\").unwrap_or(&clean_str);
        let wide = str_to_wide_null(clean_str);
        unsafe {
            SystemParametersInfoW(
                SPI_SETDESKWALLPAPER,
                0,
                Some(wide.as_ptr().cast_mut().cast()),
                SPIF_UPDATEINIFILE | SPIF_SENDCHANGE,
            )
            .map_err(|e| Win32Error::Api(format!("SPI_SETDESKWALLPAPER failed: {e}")))?;
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Ok(())
    }
}
