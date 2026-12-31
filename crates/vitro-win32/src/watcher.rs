//! Zero-polling Win32 `ReadDirectoryChangesW` live file hot-reload watcher for Vitro v0.2.
//!
//! Watches the active image's parent directory using overlapped I/O + a manual-reset stop event
//! so the background thread uses **0% CPU** when idle and exits cleanly on drop or target switch.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use crate::folder::str_to_wide_null;
use crate::window::WindowWaker;
use crate::Win32Error;

#[cfg(windows)]
use windows::core::PCWSTR;
#[cfg(windows)]
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
#[cfg(windows)]
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadDirectoryChangesW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED,
    FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE,
    FILE_NOTIFY_CHANGE_SIZE, FILE_NOTIFY_INFORMATION, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, OPEN_EXISTING,
};
#[cfg(windows)]
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForMultipleObjects, INFINITE};
#[cfg(windows)]
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

/// Handle to a running single-file hot-reload watcher thread.
/// Dropping it signals the stop event, cancels and drains overlapped I/O, and joins the thread.
/// Switching to another file in the same directory updates the watched filename in place via
/// [`Self::set_target_file`] with zero thread teardown or UI-thread blocking.
pub struct ActiveFileWatcher {
    watched_dir: PathBuf,
    target: Arc<Mutex<(PathBuf, String)>>,
    stop_flag: Arc<AtomicBool>,
    #[cfg(windows)]
    stop_event: isize,
    handle: Option<JoinHandle<()>>,
}

impl ActiveFileWatcher {
    /// Starts watching `target_file` for on-disk modifications, invoking `on_modified` and waking
    /// the UI thread via `waker` (debounced by 120 ms so editors finish flushing writes).
    pub fn start<F>(
        target_file: PathBuf,
        waker: WindowWaker,
        on_modified: F,
    ) -> Result<Self, Win32Error>
    where
        F: Fn(PathBuf) + Send + 'static,
    {
        let parent = target_file
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .ok_or_else(|| Win32Error::Api("Target file has no parent directory".into()))?
            .to_path_buf();
        let file_name_lower = target_file
            .file_name()
            .map(|n| n.to_string_lossy().to_ascii_lowercase())
            .ok_or_else(|| Win32Error::Api("Target file has no file name".into()))?;

        let target = Arc::new(Mutex::new((target_file, file_name_lower)));
        let target_bg = Arc::clone(&target);
        let parent_bg = parent.clone();

        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_flag_bg = Arc::clone(&stop_flag);

        #[cfg(windows)]
        let stop_event_raw: isize = unsafe {
            let ev = CreateEventW(None, true, false, None)
                .map_err(|e| Win32Error::Api(format!("CreateEventW(watcher stop): {e}")))?;
            ev.0 as isize
        };

        let handle = thread::Builder::new()
            .name("vitro-file-watcher".into())
            .spawn(move || {
                #[cfg(windows)]
                watch_loop_windows(
                    parent_bg,
                    target_bg,
                    stop_flag_bg,
                    HANDLE(stop_event_raw as *mut core::ffi::c_void),
                    waker,
                    on_modified,
                );
                #[cfg(not(windows))]
                {
                    let _ = (parent_bg, target_bg, stop_flag_bg, waker, on_modified);
                }
            })
            .map_err(Win32Error::Io)?;

        Ok(Self {
            watched_dir: parent,
            target,
            stop_flag,
            #[cfg(windows)]
            stop_event: stop_event_raw,
            handle: Some(handle),
        })
    }

    /// Retargets this watcher to `new_file` without restarting the thread if `new_file` lives in
    /// the exact same parent directory. Returns `true` if retargeted in place, or `false` if the
    /// directory changed and a new watcher should be started.
    pub fn set_target_file(&self, new_file: PathBuf) -> bool {
        let Some(parent) = new_file.parent().filter(|p| !p.as_os_str().is_empty()) else {
            return false;
        };
        if parent != self.watched_dir.as_path() {
            return false;
        }
        let Some(name_lower) = new_file
            .file_name()
            .map(|n| n.to_string_lossy().to_ascii_lowercase())
        else {
            return false;
        };
        if let Ok(mut guard) = self.target.lock() {
            *guard = (new_file, name_lower);
        }
        true
    }
}

impl Drop for ActiveFileWatcher {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        #[cfg(windows)]
        unsafe {
            let _ = SetEvent(HANDLE(self.stop_event as *mut core::ffi::c_void));
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        #[cfg(windows)]
        unsafe {
            let _ = CloseHandle(HANDLE(self.stop_event as *mut core::ffi::c_void));
        }
    }
}

#[cfg(windows)]
fn watch_loop_windows<F>(
    dir: PathBuf,
    target: Arc<Mutex<(PathBuf, String)>>,
    stop_flag: Arc<AtomicBool>,
    stop_event: HANDLE,
    waker: WindowWaker,
    on_modified: F,
) where
    F: Fn(PathBuf) + Send + 'static,
{
    let dir_wide = str_to_wide_null(&dir.to_string_lossy());
    let dir_handle = unsafe {
        match CreateFileW(
            PCWSTR::from_raw(dir_wide.as_ptr()),
            FILE_LIST_DIRECTORY.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
            None,
        ) {
            Ok(h) => h,
            Err(_) => return,
        }
    };

    let io_event = match unsafe { CreateEventW(None, true, false, None) } {
        Ok(ev) => ev,
        Err(_) => {
            unsafe {
                let _ = CloseHandle(dir_handle);
            }
            return;
        }
    };

    let mut buffer = vec![0u32; 4096]; // 16 KiB DWORD-aligned buffer for FILE_NOTIFY_INFORMATION
    let filter =
        FILE_NOTIFY_CHANGE_LAST_WRITE | FILE_NOTIFY_CHANGE_SIZE | FILE_NOTIFY_CHANGE_FILE_NAME;

    while !stop_flag.load(Ordering::Acquire) {
        let mut overlapped = OVERLAPPED {
            hEvent: io_event,
            ..Default::default()
        };
        let mut bytes_returned = 0u32;

        let issue_ok = unsafe {
            ReadDirectoryChangesW(
                dir_handle,
                buffer.as_mut_ptr().cast(),
                (buffer.len() * 4) as u32,
                false,
                filter,
                Some(&mut bytes_returned),
                Some(&mut overlapped),
                None,
            )
        };
        if issue_ok.is_err() {
            break;
        }

        let handles = [io_event, stop_event];
        let wait = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
        if wait != WAIT_OBJECT_0 || stop_flag.load(Ordering::Acquire) {
            // Cancel and drain overlapped I/O before stack `OVERLAPPED` and `buffer` drop!
            unsafe {
                let _ = CancelIoEx(dir_handle, Some(&overlapped));
                let mut drained = 0u32;
                let _ = GetOverlappedResult(dir_handle, &overlapped, &mut drained, true);
            }
            break;
        }

        let mut transferred = 0u32;
        let completed =
            unsafe { GetOverlappedResult(dir_handle, &overlapped, &mut transferred, false) };
        if completed.is_err() || transferred == 0 {
            continue;
        }

        let byte_len = (transferred as usize).min(buffer.len() * 4);
        let raw_bytes =
            unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), byte_len) };

        let (cur_path, cur_name_lower) = match target.lock() {
            Ok(guard) => guard.clone(),
            Err(_) => break,
        };

        if buffer_mentions_file(raw_bytes, &cur_name_lower) {
            // Short debounce so Photoshop/Blender/GIMP finishes flushing atomic rename/write.
            thread::sleep(std::time::Duration::from_millis(120));
            if stop_flag.load(Ordering::Acquire) {
                break;
            }
            // Verify user didn't navigate away during the debounce window.
            let still_same = target.lock().map(|g| g.0 == cur_path).unwrap_or(false);
            if still_same {
                on_modified(cur_path);
                waker.wake();
            }
        }
    }

    unsafe {
        let _ = CloseHandle(io_event);
        let _ = CloseHandle(dir_handle);
    }
}

#[cfg(windows)]
fn buffer_mentions_file(bytes: &[u8], target_name_lower: &str) -> bool {
    let mut offset = 0usize;
    let header_size = std::mem::size_of::<FILE_NOTIFY_INFORMATION>();
    while offset + header_size <= bytes.len() {
        // SAFETY: Reading unaligned struct fields from bounded byte slice.
        let info = unsafe {
            std::ptr::read_unaligned(bytes.as_ptr().add(offset).cast::<FILE_NOTIFY_INFORMATION>())
        };
        let name_bytes = info.FileNameLength as usize;
        let name_start = offset + 12; // FileName starts at byte offset 12 in FILE_NOTIFY_INFORMATION
        if name_start + name_bytes <= bytes.len() && name_bytes >= 2 {
            let u16_count = name_bytes / 2;
            let mut wide = Vec::with_capacity(u16_count);
            for i in 0..u16_count {
                let lo = bytes[name_start + i * 2];
                let hi = bytes[name_start + i * 2 + 1];
                wide.push(u16::from_le_bytes([lo, hi]));
            }
            let name = String::from_utf16_lossy(&wide).to_ascii_lowercase();
            if name == target_name_lower {
                return true;
            }
        }
        if info.NextEntryOffset == 0 {
            break;
        }
        offset = offset.saturating_add(info.NextEntryOffset as usize);
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RawWindowHandle;

    #[test]
    fn watcher_retargets_same_directory_in_place_and_rejects_different_dir() {
        let base = std::env::temp_dir().join(format!("vitro_watch_test_{}", std::process::id()));
        let dir_a = base.join("folder_a");
        let dir_b = base.join("folder_b");
        let _ = std::fs::create_dir_all(&dir_a);
        let _ = std::fs::create_dir_all(&dir_b);

        let watcher = ActiveFileWatcher::start(
            dir_a.join("photo_1.png"),
            WindowWaker::new(RawWindowHandle(0)),
            |_| {},
        )
        .expect("start watcher");

        // Same directory -> zero-cost in-place retarget
        assert!(watcher.set_target_file(dir_a.join("photo_2.png")));
        assert!(watcher.set_target_file(dir_a.join("photo_3.png")));
        // Different directory -> caller must restart watcher for new folder
        assert!(!watcher.set_target_file(dir_b.join("photo_1.png")));

        drop(watcher);
        let _ = std::fs::remove_dir_all(&base);
    }
}
