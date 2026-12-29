//! Windows Explorer natural sorting (`StrCmpLogicalW`) and fast single-pass
//! directory scanning (`FindFirstFileExW` with `FindExInfoBasic` and
//! `FIND_FIRST_EX_LARGE_FETCH`).

use std::cmp::Ordering;
use std::ffi::OsStr;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use vitro_core::is_supported_extension;

use crate::Win32Error;

#[cfg(windows)]
use windows::core::PCWSTR;
#[cfg(windows)]
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_FILES};
#[cfg(windows)]
use windows::Win32::Storage::FileSystem::{
    FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW,
    FILE_ATTRIBUTE_DIRECTORY, FIND_FIRST_EX_LARGE_FETCH, WIN32_FIND_DATAW,
};
#[cfg(windows)]
use windows::Win32::UI::Shell::StrCmpLogicalW;

/// Encodes an [`OsStr`] into a NUL-terminated UTF-16 buffer for Win32 wide APIs.
#[inline]
pub(crate) fn to_wide_null(s: &OsStr) -> Vec<u16> {
    let mut wide: Vec<u16> = s.encode_wide().collect();
    wide.push(0);
    wide
}

/// Encodes a `&str` into a NUL-terminated UTF-16 buffer.
#[inline]
pub(crate) fn str_to_wide_null(s: &str) -> Vec<u16> {
    let mut wide: Vec<u16> = s.encode_utf16().collect();
    wide.push(0);
    wide
}

/// Compares two strings using Windows Explorer's exact numeric natural sort
/// (`StrCmpLogicalW`: `"img2.png"` sorts before `"img10.png"`).
pub fn compare_natural(a: &str, b: &str) -> Ordering {
    compare_natural_os(OsStr::new(a), OsStr::new(b))
}

/// Compares two [`OsStr`] names using Windows Explorer's exact `StrCmpLogicalW`.
pub fn compare_natural_os(a: &OsStr, b: &OsStr) -> Ordering {
    let a_wide = to_wide_null(a);
    let b_wide = to_wide_null(b);
    compare_wide_natural(&a_wide, &b_wide)
}

#[cfg(windows)]
#[inline]
fn compare_wide_natural(a_null_terminated: &[u16], b_null_terminated: &[u16]) -> Ordering {
    // SAFETY: Both slices are guaranteed NUL-terminated UTF-16 buffers.
    let cmp = unsafe {
        StrCmpLogicalW(
            PCWSTR::from_raw(a_null_terminated.as_ptr()),
            PCWSTR::from_raw(b_null_terminated.as_ptr()),
        )
    };
    cmp.cmp(&0)
}

#[cfg(not(windows))]
fn compare_wide_natural(a_null_terminated: &[u16], b_null_terminated: &[u16]) -> Ordering {
    a_null_terminated.cmp(b_null_terminated)
}

/// Sorts a slice of file paths in-place using Windows Explorer natural filename order
/// (`StrCmpLogicalW`), pre-encoding filenames once to avoid O(N log N) allocations.
pub fn sort_paths_natural(paths: &mut [PathBuf]) {
    let mut keyed: Vec<(PathBuf, Vec<u16>)> = paths
        .iter()
        .map(|p| {
            let key = p
                .file_name()
                .map(to_wide_null)
                .unwrap_or_else(|| to_wide_null(p.as_os_str()));
            (p.clone(), key)
        })
        .collect();

    keyed.sort_by(|a, b| compare_wide_natural(&a.1, &b.1));

    for (dst, (src, _)) in paths.iter_mut().zip(keyed) {
        *dst = src;
    }
}

/// Single-pass directory scan using `FindFirstFileExW(FindExInfoBasic, FIND_FIRST_EX_LARGE_FETCH)`
/// that filters supported Vitro image extensions and returns entries sorted in Windows Explorer
/// natural order (`StrCmpLogicalW`).
pub fn scan_folder_for_images(dir: &Path) -> Result<Vec<PathBuf>, Win32Error> {
    let _span = vitro_trace::span("win32", "scan_folder_for_images");

    #[cfg(windows)]
    {
        scan_folder_win32(dir)
    }
    #[cfg(not(windows))]
    {
        let mut entries = Vec::new();
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.is_file() {
                if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
                    if is_supported_extension(ext) {
                        entries.push(path);
                    }
                }
            }
        }
        sort_paths_natural(&mut entries);
        Ok(entries)
    }
}

#[cfg(windows)]
fn scan_folder_win32(dir: &Path) -> Result<Vec<PathBuf>, Win32Error> {
    let pattern = dir.join("*");
    let pattern_wide = to_wide_null(pattern.as_os_str());
    let mut find_data = WIN32_FIND_DATAW::default();

    // SAFETY: `pattern_wide` is NUL-terminated; `find_data` is valid mutable storage.
    let handle = match unsafe {
        FindFirstFileExW(
            PCWSTR::from_raw(pattern_wide.as_ptr()),
            FindExInfoBasic,
            (&mut find_data as *mut WIN32_FIND_DATAW).cast(),
            FindExSearchNameMatch,
            None,
            FIND_FIRST_EX_LARGE_FETCH,
        )
    } {
        Ok(h) => h,
        Err(err) => {
            let code = err.code().0 as u32 & 0xFFFF;
            if code == ERROR_FILE_NOT_FOUND.0 || code == ERROR_NO_MORE_FILES.0 {
                return Ok(Vec::new());
            }
            return Err(Win32Error::Api(format!(
                "FindFirstFileExW failed for '{}': {err}",
                dir.display()
            )));
        }
    };

    struct FindHandleGuard(windows::Win32::Foundation::HANDLE);
    impl Drop for FindHandleGuard {
        fn drop(&mut self) {
            // SAFETY: Handle came directly from a successful `FindFirstFileExW`.
            let _ = unsafe { FindClose(self.0) };
        }
    }
    let _guard = FindHandleGuard(handle);

    let mut entries: Vec<(PathBuf, Vec<u16>)> = Vec::with_capacity(64);

    loop {
        let is_dir = (find_data.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
        if !is_dir {
            let name_len = find_data
                .cFileName
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(find_data.cFileName.len());
            let name_slice = &find_data.cFileName[..name_len];

            if has_supported_image_extension_utf16(name_slice) {
                let mut wide_key = Vec::with_capacity(name_len + 1);
                wide_key.extend_from_slice(name_slice);
                wide_key.push(0);

                let file_name = std::ffi::OsString::from_wide(name_slice);
                entries.push((dir.join(file_name), wide_key));
            }
        }

        // SAFETY: `handle` is open and `find_data` is valid.
        if unsafe { FindNextFileW(handle, &mut find_data) }.is_err() {
            break;
        }
    }

    entries.sort_by(|a, b| compare_wide_natural(&a.1, &b.1));
    Ok(entries.into_iter().map(|(p, _)| p).collect())
}

/// Fast zero-allocation ASCII extension check on a UTF-16 filename slice.
#[inline]
fn has_supported_image_extension_utf16(name: &[u16]) -> bool {
    let dot_pos = match name.iter().rposition(|&c| c == b'.' as u16) {
        Some(pos) if pos + 1 < name.len() => pos,
        _ => return false,
    };
    let ext_u16 = &name[dot_pos + 1..];
    if ext_u16.len() > 8 {
        return false;
    }
    let mut buf = [0u8; 8];
    for (i, &ch) in ext_u16.iter().enumerate() {
        if ch > 0x7F {
            return false;
        }
        buf[i] = ch as u8;
    }
    let ext_str = match std::str::from_utf8(&buf[..ext_u16.len()]) {
        Ok(s) => s,
        Err(_) => return false,
    };
    is_supported_extension(ext_str)
}

/// Scans `active_file`'s parent directory in a single fast pass, returning the
/// Explorer-sorted sibling image list and the index of `active_file` (case-insensitive match).
pub fn enumerate_sibling_images(
    active_file: &Path,
) -> Result<(Vec<PathBuf>, Option<usize>), Win32Error> {
    let dir = match active_file.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let entries = scan_folder_for_images(dir)?;
    let target_name = active_file.file_name().map(to_wide_null);

    let active_index = target_name.and_then(|target_wide| {
        entries.iter().position(|entry| {
            entry
                .file_name()
                .map(|n| {
                    let n_wide = to_wide_null(n);
                    // Exact case-insensitive filename check using ASCII/Unicode fold
                    wide_eq_ignore_ascii_and_logical(&n_wide, &target_wide)
                })
                .unwrap_or(false)
        })
    });

    Ok((entries, active_index))
}

#[inline]
fn wide_eq_ignore_ascii_and_logical(a: &[u16], b: &[u16]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    // Check direct case-insensitive equality first; on Windows filenames are case-insensitive.
    let same_len_ci = a.iter().zip(b.iter()).all(|(&ca, &cb)| {
        let la = if (b'A' as u16..=b'Z' as u16).contains(&ca) {
            ca + 32
        } else {
            ca
        };
        let lb = if (b'A' as u16..=b'Z' as u16).contains(&cb) {
            cb + 32
        } else {
            cb
        };
        la == lb
    });
    if same_len_ci {
        return true;
    }
    compare_wide_natural(a, b) == Ordering::Equal
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("vitro_win32_{tag}_{}_{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn explorer_natural_sort_matches_windows_order() {
        let mut names = vec![
            PathBuf::from("img10.png"),
            PathBuf::from("img2.png"),
            PathBuf::from("img1.png"),
            PathBuf::from("img20.png"),
            PathBuf::from("IMG3.PNG"),
            PathBuf::from("a100.jpg"),
            PathBuf::from("a9.jpg"),
        ];
        sort_paths_natural(&mut names);
        let ordered: Vec<&str> = names.iter().map(|p| p.to_str().unwrap()).collect();
        assert_eq!(
            ordered,
            vec![
                "a9.jpg",
                "a100.jpg",
                "img1.png",
                "img2.png",
                "IMG3.PNG",
                "img10.png",
                "img20.png",
            ]
        );
    }

    #[test]
    fn fast_folder_scan_filters_non_images_and_finds_active_index() {
        let dir = make_temp_dir("folder_scan");
        std::fs::create_dir_all(dir.join("subdir.png")).unwrap(); // directory named *.png must be skipped!
        for file in [
            "frame10.png",
            "frame2.png",
            "frame1.jpg",
            "notes.txt",
            "README.md",
            "texture.dds",
            "render.exr",
            "archive.zip",
        ] {
            std::fs::write(dir.join(file), b"test").unwrap();
        }

        let active = dir.join("FRAME2.PNG"); // different case to verify case-insensitive match
        let (entries, active_idx) = enumerate_sibling_images(&active).expect("scan siblings");

        let names: Vec<String> = entries
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            vec![
                "frame1.jpg",
                "frame2.png",
                "frame10.png",
                "render.exr",
                "texture.dds",
            ]
        );
        assert_eq!(active_idx, Some(1));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
