//! Native Win32 OS integration layer for Vitro:
//! - Frameless Windows 11 Acrylic/Mica edge-to-edge glass window + Win10 fallback ([`window`])
//! - Explorer `StrCmpLogicalW` natural sort & single-pass `FindFirstFileExW` scanner ([`folder`])
//! - Silent Recycle Bin delete/restore (`IFileOperation`) & 1-key cull/undo ([`file_ops`])
//! - Clipboard `"PNG"` + `CF_DIBV5` / `CF_DIB` / `CF_HDROP` / `CF_UNICODETEXT` ([`clipboard`])
//! - Zero-admin HKCU default-app registration (`--register` / `--unregister`) ([`register`])
//! - Opt-in Warm Standby Named-Pipe IPC (`\\.\pipe\vitro-ipc-<sid>`) ([`ipc`])

pub mod clipboard;
pub mod file_ops;
pub mod folder;
pub mod ipc;
pub mod register;
pub mod shell_actions;
pub mod updater;
pub mod watcher;
pub mod window;

use std::path::{Path, PathBuf};

use thiserror::Error;
use vitro_core::{CullActionMode, FileAction, UndoCommand, WindowBackdrop};

// Clean crate-root re-exports for `vitro-app`.
pub use clipboard::{
    copy_decoded_image, copy_image_rgba8, copy_text, paste_image, read_text, ClipboardContent,
};
pub use file_ops::{
    cull_file, delete_to_recycle_bin, execute_undo, resolve_unique_dest_path,
    restore_from_recycle_bin, Win32FileOps,
};
pub use folder::{
    compare_natural, compare_natural_os, enumerate_sibling_images, scan_folder_for_images,
    sort_paths_natural,
};
pub use ipc::{
    default_pipe_name, pipe_name_for_id, try_send_open_request, IpcOpenRequest, IpcResponse,
    IpcServer,
};
pub use register::{
    build_registration_plan, current_exe_path, open_default_apps_ui, register_current_exe,
    register_exe, unregister_current_exe, unregister_exe, RegStringEntry, RegistrationPlan,
    CAPABILITIES_SUBKEY, DEFAULT_APPS_SETTINGS_URI, PRIMARY_EXTENSIONS, PROG_ID,
    REGISTERED_APP_NAME,
};
pub use shell_actions::{
    copy_file_to_clipboard_hdrop, open_url, pick_save_as_path, print_file, resolve_export_format,
    set_as_desktop_wallpaper, show_in_folder, ExportFormat, SaveDialogSelection,
};
pub use updater::{
    check_for_update, download_and_install_update, is_newer_version, ReleaseUpdate, GITHUB_REPO_URL,
};
pub use watcher::ActiveFileWatcher;
pub use window::{
    detect_windows_version, enable_per_monitor_dpi_v2, post_wake_handle, scale_for_dpi,
    wait_for_events, AppliedBackdrop, CursorShape, HitTestCallback, HitTestRegion,
    LiveResizeCallback, MessageWindow, Modifiers, MouseButton, VirtualKey, VitroWindow,
    WaitOutcome, WindowEvent, WindowWaker,
};

/// Custom Win32 wakeup message posted by background workers to wake `MsgWaitForMultipleObjectsEx`.
pub const WM_APP_WAKE: u32 = 0x8001;

#[derive(Debug, Error)]
pub enum Win32Error {
    #[error("Win32 API call failed: {0}")]
    Api(String),
    #[error("filesystem operation failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("clipboard operation failed: {0}")]
    Clipboard(String),
    #[error("IPC transport error: {0}")]
    Ipc(String),
    #[error("registry error: {0}")]
    Registry(String),
}

/// Opaque, `Send`-safe raw Win32 `HWND` wrapper passed from `vitro-win32` into `vitro-gfx`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RawWindowHandle(pub isize);

/// Initial window creation parameters for Phase 0 zero-flash startup.
#[derive(Debug, Clone)]
pub struct WindowConfig {
    pub title: String,
    pub width: u32,
    pub height: u32,
    pub backdrop: WindowBackdrop,
    /// When `true`, creates the window hidden so Phase 0 can complete its first `Present()`
    /// + `DComp::Commit()` before calling `ShowWindow` (zero white flash).
    pub initially_hidden: bool,
}

impl Default for WindowConfig {
    fn default() -> Self {
        Self {
            title: "Vitro".to_string(),
            width: 1280,
            height: 800,
            backdrop: WindowBackdrop::Solid,
            initially_hidden: true,
        }
    }
}

/// Platform OS version summary detected via `RtlGetVersion`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowsVersion {
    pub major: u32,
    pub minor: u32,
    pub build: u32,
}

impl WindowsVersion {
    /// Returns `true` on Windows 11 (build `>= 22000`).
    pub const fn is_windows_11(self) -> bool {
        self.major > 10 || (self.major == 10 && self.build >= 22000)
    }

    /// Windows 11 21H2+ (build `>= 22000`) supports `DWMWA_WINDOW_CORNER_PREFERENCE`.
    pub const fn supports_rounded_corners(self) -> bool {
        self.is_windows_11()
    }

    /// Windows 11 22H2+ (build `>= 22621`) supports `DWMWA_SYSTEMBACKDROP_TYPE` Acrylic/Mica.
    pub const fn supports_system_backdrop(self) -> bool {
        self.major > 10 || (self.major == 10 && self.build >= 22621)
    }
}

/// High-level file operation trait implemented by `vitro-win32`'s shell/filesystem module.
pub trait PlatformFileOps: Send + Sync {
    fn enumerate_sibling_images(
        &self,
        active_file: &Path,
    ) -> Result<(Vec<PathBuf>, Option<usize>), Win32Error>;
    fn delete_to_recycle_bin(
        &self,
        path: &Path,
        folder_index: usize,
    ) -> Result<FileAction, Win32Error>;
    fn cull_file(
        &self,
        source: &Path,
        dest_dir: &Path,
        mode: CullActionMode,
        slot: u8,
        folder_index: usize,
    ) -> Result<FileAction, Win32Error>;
    fn execute_undo(&self, command: &UndoCommand) -> Result<Option<PathBuf>, Win32Error>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_11_22h2_backdrop_detection() {
        let win10 = WindowsVersion {
            major: 10,
            minor: 0,
            build: 19045,
        };
        let win11_21h2 = WindowsVersion {
            major: 10,
            minor: 0,
            build: 22000,
        };
        let win11_22h2 = WindowsVersion {
            major: 10,
            minor: 0,
            build: 22621,
        };
        assert!(!win10.is_windows_11());
        assert!(!win10.supports_rounded_corners());
        assert!(!win10.supports_system_backdrop());

        assert!(win11_21h2.is_windows_11());
        assert!(win11_21h2.supports_rounded_corners());
        assert!(!win11_21h2.supports_system_backdrop());

        assert!(win11_22h2.is_windows_11());
        assert!(win11_22h2.supports_system_backdrop());
    }
}
