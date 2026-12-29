//! Safe Windows file operations & reversible undo executor:
//! - Silent Recycle Bin deletion via COM `IFileOperation` (`FOF_ALLOWUNDO | FOF_SILENT | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOFX_RECYCLEONDELETE`)
//! - Real Recycle Bin restore for `Ctrl+Z` (parsing `$I` metadata via `FOLDERID_RecycleBinFolder` and restoring the most recently deleted matching item)
//! - Fast 1-key quick-cull move/copy with collision-safe naming and exact `Ctrl+Z` reversal

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use vitro_core::{CullActionMode, FileAction, UndoCommand};

use crate::folder::{enumerate_sibling_images, to_wide_null};
use crate::{PlatformFileOps, Win32Error};

#[cfg(windows)]
use windows::core::{PCWSTR, PWSTR};
#[cfg(windows)]
use windows::Win32::Foundation::{RPC_E_CHANGED_MODE, S_FALSE, S_OK};
#[cfg(windows)]
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_APARTMENTTHREADED,
};
#[cfg(windows)]
use windows::Win32::UI::Shell::{
    BHID_EnumItems, FOLDERID_RecycleBinFolder, FileOperation, IEnumShellItems, IFileOperation,
    IShellItem, SHChangeNotify, SHCreateItemFromParsingName, SHGetKnownFolderItem,
    FOFX_ADDUNDORECORD, FOFX_RECYCLEONDELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI,
    FOF_SILENT, KF_FLAG_DEFAULT, SHCNE_UPDATEDIR, SHCNF_PATHW, SIGDN_DESKTOPABSOLUTEPARSING,
};

/// Default concrete [`PlatformFileOps`] implementation backed by Win32 Shell and filesystem APIs.
#[derive(Debug, Default, Clone, Copy)]
pub struct Win32FileOps;

impl PlatformFileOps for Win32FileOps {
    fn enumerate_sibling_images(
        &self,
        active_file: &Path,
    ) -> Result<(Vec<PathBuf>, Option<usize>), Win32Error> {
        enumerate_sibling_images(active_file)
    }

    fn delete_to_recycle_bin(
        &self,
        path: &Path,
        folder_index: usize,
    ) -> Result<FileAction, Win32Error> {
        delete_to_recycle_bin(path, folder_index)
    }

    fn cull_file(
        &self,
        source: &Path,
        dest_dir: &Path,
        mode: CullActionMode,
        slot: u8,
        folder_index: usize,
    ) -> Result<FileAction, Win32Error> {
        cull_file(source, dest_dir, mode, slot, folder_index)
    }

    fn execute_undo(&self, command: &UndoCommand) -> Result<Option<PathBuf>, Win32Error> {
        execute_undo(command)
    }
}

/// Normalizes a path to an absolute standard Windows path without the `\\?\` verbatim prefix
/// (which Windows Shell COM APIs like `SHCreateItemFromParsingName` reject).
pub(crate) fn normalize_shell_path(path: &Path) -> Result<PathBuf, Win32Error> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let canonical = std::fs::canonicalize(&abs).unwrap_or(abs);
    Ok(strip_verbatim_prefix(&canonical))
}

fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

/// RAII STA COM guard. If the current thread is already initialized as MTA
/// (`RPC_E_CHANGED_MODE`), returns `needs_sta_thread = true` so callers can safely
/// dispatch `IFileOperation` on a clean short-lived STA worker thread.
#[cfg(windows)]
struct StaComGuard {
    should_uninit: bool,
}

#[cfg(windows)]
impl StaComGuard {
    fn try_enter() -> Result<Option<Self>, Win32Error> {
        // SAFETY: Standard thread-local COM apartment initialization.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if hr == S_OK || hr == S_FALSE {
            Ok(Some(Self {
                should_uninit: true,
            }))
        } else if hr == RPC_E_CHANGED_MODE {
            Ok(None)
        } else {
            Err(Win32Error::Api(format!(
                "CoInitializeEx(STA) failed: {hr:?}"
            )))
        }
    }
}

#[cfg(windows)]
impl Drop for StaComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            // SAFETY: Matches the successful `CoInitializeEx` on this thread.
            unsafe { CoUninitialize() };
        }
    }
}

/// Executes a closure inside an STA COM apartment, automatically hopping to a tiny
/// dedicated STA thread only if the caller thread was already initialized as MTA.
#[cfg(windows)]
fn run_in_sta<T, F>(f: F) -> Result<T, Win32Error>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, Win32Error> + Send + 'static,
{
    match StaComGuard::try_enter()? {
        Some(_guard) => f(),
        None => std::thread::Builder::new()
            .name("vitro-sta-shell".into())
            .spawn(move || {
                let _guard = StaComGuard::try_enter()?;
                f()
            })
            .map_err(Win32Error::Io)?
            .join()
            .map_err(|_| Win32Error::Api("STA shell worker thread panicked".into()))?,
    }
}

/// Silently sends `path` to the Windows Recycle Bin via COM `IFileOperation`.
pub fn delete_to_recycle_bin(path: &Path, folder_index: usize) -> Result<FileAction, Win32Error> {
    let _span = vitro_trace::span("win32", "delete_to_recycle_bin");
    if !path.exists() {
        return Err(Win32Error::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("file does not exist: {}", path.display()),
        )));
    }

    let normalized = normalize_shell_path(path)?;
    let target_for_com = normalized.clone();

    #[cfg(windows)]
    run_in_sta(move || delete_to_recycle_bin_com(&target_for_com))?;

    Ok(FileAction::RecycleDelete {
        original_path: normalized,
        folder_index,
    })
}

#[cfg(windows)]
fn delete_to_recycle_bin_com(path: &Path) -> Result<(), Win32Error> {
    let wide_path = to_wide_null(path.as_os_str());

    // SAFETY: Running inside initialized STA COM apartment; pointers remain valid for call duration.
    unsafe {
        let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)
            .map_err(|e| Win32Error::Api(format!("CoCreateInstance(FileOperation) failed: {e}")))?;

        let flags = FOF_ALLOWUNDO
            | FOF_SILENT
            | FOF_NOCONFIRMATION
            | FOF_NOERRORUI
            | FOFX_RECYCLEONDELETE
            | FOFX_ADDUNDORECORD;
        op.SetOperationFlags(flags).map_err(|e| {
            Win32Error::Api(format!("IFileOperation::SetOperationFlags failed: {e}"))
        })?;

        let item: IShellItem =
            SHCreateItemFromParsingName(PCWSTR::from_raw(wide_path.as_ptr()), None).map_err(
                |e| {
                    Win32Error::Api(format!(
                        "SHCreateItemFromParsingName('{}') failed: {e}",
                        path.display()
                    ))
                },
            )?;

        op.DeleteItem(&item, None)
            .map_err(|e| Win32Error::Api(format!("IFileOperation::DeleteItem failed: {e}")))?;

        op.PerformOperations().map_err(|e| {
            Win32Error::Api(format!("IFileOperation::PerformOperations failed: {e}"))
        })?;

        if op
            .GetAnyOperationsAborted()
            .map_err(|e| Win32Error::Api(format!("GetAnyOperationsAborted failed: {e}")))?
            .as_bool()
        {
            return Err(Win32Error::Api(
                "Recycle Bin deletion was aborted by the shell".into(),
            ));
        }
    }

    Ok(())
}

/// Parsed metadata from a Windows Recycle Bin `$I*` header file (Vista/7/8 v1 & Win10/11 v2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RecycleBinMetadata {
    pub original_size: i64,
    pub deleted_filetime: u64,
    pub original_path: PathBuf,
}

/// Parses a Windows Recycle Bin `$I` metadata binary blob (supports both version 1 and version 2).
pub(crate) fn parse_recycle_bin_info_bytes(bytes: &[u8]) -> Option<RecycleBinMetadata> {
    if bytes.len() < 28 {
        return None;
    }
    let version = u64::from_le_bytes(bytes[0..8].try_into().ok()?);
    let original_size = i64::from_le_bytes(bytes[8..16].try_into().ok()?);
    let deleted_filetime = u64::from_le_bytes(bytes[16..24].try_into().ok()?);

    let utf16_bytes = match version {
        2 => {
            let char_count = u32::from_le_bytes(bytes[24..28].try_into().ok()?) as usize;
            let byte_len = char_count.checked_mul(2)?;
            bytes.get(28..28 + byte_len)?
        }
        1 => bytes.get(24..bytes.len().min(24 + 260 * 2))?,
        _ => return None,
    };

    let mut units = Vec::with_capacity(utf16_bytes.len() / 2);
    for &[lo, hi] in utf16_bytes.as_chunks::<2>().0 {
        let unit = u16::from_le_bytes([lo, hi]);
        if unit == 0 {
            break;
        }
        units.push(unit);
    }
    if units.is_empty() {
        return None;
    }

    Some(RecycleBinMetadata {
        original_size,
        deleted_filetime,
        original_path: PathBuf::from(OsString::from_wide(&units)),
    })
}

/// Given a recycled data file path like `C:\$Recycle.Bin\<SID>\$RABCDEF.png`, returns
/// the companion metadata file path `C:\$Recycle.Bin\<SID>\$IABCDEF.png`.
fn companion_info_file_path(r_path: &Path) -> Option<PathBuf> {
    let file_name = r_path.file_name()?.to_string_lossy();
    let suffix = file_name
        .strip_prefix("$R")
        .or_else(|| file_name.strip_prefix("$r"))?;
    Some(r_path.with_file_name(format!("$I{suffix}")))
}

/// Case-insensitive Windows path comparison after stripping any verbatim prefix.
fn paths_match_case_insensitive(a: &Path, b: &Path) -> bool {
    let na = strip_verbatim_prefix(a).to_string_lossy().to_lowercase();
    let nb = strip_verbatim_prefix(b).to_string_lossy().to_lowercase();
    na == nb
}

#[cfg(windows)]
fn take_shell_pwstr(pwstr: PWSTR) -> Option<PathBuf> {
    if pwstr.0.is_null() {
        return None;
    }
    // SAFETY: `pwstr` was allocated by Shell with `CoTaskMemAlloc` and is NUL-terminated.
    let result = unsafe {
        let mut len = 0usize;
        while *pwstr.0.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(pwstr.0, len);
        let os = OsString::from_wide(slice);
        CoTaskMemFree(Some(pwstr.0.cast()));
        PathBuf::from(os)
    };
    Some(result)
}

/// Restores the most recently recycled item matching `original_path` back to its
/// original location on disk and removes the corresponding Recycle Bin entry.
pub fn restore_from_recycle_bin(original_path: &Path) -> Result<PathBuf, Win32Error> {
    let _span = vitro_trace::span("win32", "restore_from_recycle_bin");
    let target = strip_verbatim_prefix(original_path);
    let target_for_com = target.clone();

    #[cfg(windows)]
    run_in_sta(move || restore_from_recycle_bin_com(&target_for_com))?;

    Ok(target)
}

#[cfg(windows)]
fn restore_from_recycle_bin_com(original_path: &Path) -> Result<(), Win32Error> {
    // Ensure destination parent folder exists before restoring.
    let parent = original_path.parent().ok_or_else(|| {
        Win32Error::Api(format!(
            "cannot restore path without parent directory: {}",
            original_path.display()
        ))
    })?;
    if !parent.exists() {
        std::fs::create_dir_all(parent)?;
    }
    let orig_name = original_path.file_name().ok_or_else(|| {
        Win32Error::Api(format!(
            "cannot restore path without filename: {}",
            original_path.display()
        ))
    })?;

    // Enumerate `FOLDERID_RecycleBinFolder` and find the most recent matching `$I`/`$R` entry.
    let mut best_match: Option<(u64, IShellItem, PathBuf, PathBuf)> = None;

    // SAFETY: Executed inside STA COM apartment.
    unsafe {
        let bin: IShellItem =
            SHGetKnownFolderItem(&FOLDERID_RecycleBinFolder, KF_FLAG_DEFAULT, None).map_err(
                |e| Win32Error::Api(format!("SHGetKnownFolderItem(RecycleBin) failed: {e}")),
            )?;

        let enum_items: IEnumShellItems = bin
            .BindToHandler(None, &BHID_EnumItems)
            .map_err(|e| Win32Error::Api(format!("BindToHandler(BHID_EnumItems) failed: {e}")))?;

        let mut batch: [Option<IShellItem>; 1] = [None];
        let mut fetched = 0u32;

        while enum_items.Next(&mut batch, Some(&mut fetched)).is_ok() && fetched > 0 {
            if let Some(item) = batch[0].take() {
                if let Ok(pwstr) = item.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING) {
                    if let Some(r_path) = take_shell_pwstr(pwstr) {
                        if let Some(i_path) = companion_info_file_path(&r_path) {
                            if let Ok(bytes) = std::fs::read(&i_path) {
                                if let Some(meta) = parse_recycle_bin_info_bytes(&bytes) {
                                    if paths_match_case_insensitive(
                                        &meta.original_path,
                                        original_path,
                                    ) {
                                        let is_newer = best_match
                                            .as_ref()
                                            .map(|(ts, _, _, _)| meta.deleted_filetime >= *ts)
                                            .unwrap_or(true);
                                        if is_newer {
                                            best_match =
                                                Some((meta.deleted_filetime, item, r_path, i_path));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            fetched = 0;
        }
    }

    let (_, shell_item, r_path, i_path) = best_match.ok_or_else(|| {
        Win32Error::Api(format!(
            "no Recycle Bin entry found matching '{}'",
            original_path.display()
        ))
    })?;

    // Primary restore path: Shell `IFileOperation::MoveItem` directly from Recycle Bin back to original folder.
    let shell_restored = unsafe {
        let parent_wide = to_wide_null(parent.as_os_str());
        let name_wide = to_wide_null(orig_name);
        let op_res = CoCreateInstance::<_, IFileOperation>(&FileOperation, None, CLSCTX_ALL);
        let dest_res = SHCreateItemFromParsingName::<_, _, IShellItem>(
            PCWSTR::from_raw(parent_wide.as_ptr()),
            None,
        );

        match (op_res, dest_res) {
            (Ok(op), Ok(dest_folder)) => {
                let flags = FOF_SILENT | FOF_NOCONFIRMATION | FOF_NOERRORUI;
                let _ = op.SetOperationFlags(flags);
                if op
                    .MoveItem(
                        &shell_item,
                        &dest_folder,
                        PCWSTR::from_raw(name_wide.as_ptr()),
                        None,
                    )
                    .is_ok()
                    && op.PerformOperations().is_ok()
                    && original_path.exists()
                {
                    // Ensure `$I` metadata file is cleaned up if Shell left it behind.
                    if i_path.exists() {
                        let _ = std::fs::remove_file(&i_path);
                    }
                    true
                } else {
                    false
                }
            }
            _ => false,
        }
    };

    if !shell_restored {
        // Direct filesystem fallback: move `$R` data file back and delete companion `$I` metadata.
        move_file_with_fallback(&r_path, original_path)?;
        if i_path.exists() {
            let _ = std::fs::remove_file(&i_path);
        }
        let parent_wide = to_wide_null(parent.as_os_str());
        // SAFETY: Valid NUL-terminated path pointer for directory refresh notification.
        unsafe {
            SHChangeNotify(
                SHCNE_UPDATEDIR,
                SHCNF_PATHW,
                Some(parent_wide.as_ptr().cast()),
                None,
            );
        }
    }

    // Explicitly drop COM references inside the STA apartment before returning.
    drop(shell_item);
    Ok(())
}

/// Generates a collision-free path inside `dest_dir` for `file_name`
/// (`photo.png`, then `photo (1).png`, `photo (2).png`, ...).
pub fn resolve_unique_dest_path(dest_dir: &Path, file_name: &std::ffi::OsStr) -> PathBuf {
    let candidate = dest_dir.join(file_name);
    if !candidate.exists() {
        return candidate;
    }

    let name_path = Path::new(file_name);
    let stem = name_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| file_name.to_string_lossy().into_owned());
    let ext = name_path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();

    for idx in 1..=9999u32 {
        let next = dest_dir.join(format!("{stem} ({idx}){ext}"));
        if !next.exists() {
            return next;
        }
    }

    dest_dir.join(format!(
        "{stem} ({}){ext}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(10000)
    ))
}

/// Moves a file via `std::fs::rename`, falling back to `copy` + `remove_file` across volumes.
fn move_file_with_fallback(src: &Path, dst: &Path) -> Result<(), Win32Error> {
    match std::fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(rename_err) => {
            // Cross-device / cross-volume move fallback.
            if std::fs::copy(src, dst).is_ok() {
                if let Err(rm_err) = std::fs::remove_file(src) {
                    let _ = std::fs::remove_file(dst);
                    return Err(Win32Error::Io(rm_err));
                }
                Ok(())
            } else {
                Err(Win32Error::Io(rename_err))
            }
        }
    }
}

/// Executes a 1-key quick-cull move or copy into `dest_dir`, creating `dest_dir` if needed
/// and resolving filename collisions cleanly.
pub fn cull_file(
    source: &Path,
    dest_dir: &Path,
    mode: CullActionMode,
    slot: u8,
    folder_index: usize,
) -> Result<FileAction, Win32Error> {
    let _span = vitro_trace::span("win32", "cull_file");
    if !source.exists() {
        return Err(Win32Error::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("source file does not exist: {}", source.display()),
        )));
    }

    let file_name = source.file_name().ok_or_else(|| {
        Win32Error::Api(format!("source path has no filename: {}", source.display()))
    })?;

    std::fs::create_dir_all(dest_dir)?;
    let dest_path = resolve_unique_dest_path(dest_dir, file_name);

    match mode {
        CullActionMode::Move => {
            move_file_with_fallback(source, &dest_path)?;
            Ok(FileAction::CullMove {
                source_path: source.to_path_buf(),
                dest_path,
                slot,
                folder_index,
            })
        }
        CullActionMode::Copy => {
            std::fs::copy(source, &dest_path)?;
            Ok(FileAction::CullCopy {
                source_path: source.to_path_buf(),
                dest_path,
                slot,
            })
        }
    }
}

/// Executes a popped [`UndoCommand`] from `vitro-core::UndoStack` (`Ctrl+Z`).
pub fn execute_undo(command: &UndoCommand) -> Result<Option<PathBuf>, Win32Error> {
    let _span = vitro_trace::span("win32", "execute_undo");
    match command {
        UndoCommand::RestoreFromRecycleBin { original_path, .. } => {
            let restored = restore_from_recycle_bin(original_path)?;
            Ok(Some(restored))
        }
        UndoCommand::MoveBack {
            current_path,
            original_path,
            ..
        } => {
            if let Some(parent) = original_path.parent() {
                if !parent.exists() {
                    std::fs::create_dir_all(parent)?;
                }
            }
            move_file_with_fallback(current_path, original_path)?;
            Ok(Some(original_path.clone()))
        }
        UndoCommand::RemoveCopiedFile { copied_path } => {
            if copied_path.exists() {
                std::fs::remove_file(copied_path)?;
            }
            Ok(None)
        }
    }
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
        let dir = std::env::temp_dir().join(format!(
            "vitro_fileops_{tag}_{}_{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn parse_win10_v2_recycle_bin_metadata_header() {
        let orig = r"C:\Users\Test\Pictures\shot_01.png";
        let utf16: Vec<u16> = orig.encode_utf16().chain(std::iter::once(0)).collect();
        let mut buf = Vec::new();
        buf.extend_from_slice(&2u64.to_le_bytes()); // version 2
        buf.extend_from_slice(&12345i64.to_le_bytes()); // file size
        buf.extend_from_slice(&133700000000000000u64.to_le_bytes()); // FILETIME
        buf.extend_from_slice(&(utf16.len() as u32).to_le_bytes());
        for u in utf16 {
            buf.extend_from_slice(&u.to_le_bytes());
        }

        let parsed = parse_recycle_bin_info_bytes(&buf).expect("parse $I v2");
        assert_eq!(parsed.original_size, 12345);
        assert_eq!(parsed.deleted_filetime, 133700000000000000);
        assert_eq!(parsed.original_path, PathBuf::from(orig));
    }

    #[test]
    fn cull_move_and_copy_with_collision_and_full_undo() {
        let dir = make_temp_dir("cull_undo");
        let picks = dir.join("_picks");

        // Pre-seed a colliding filename in `_picks`.
        std::fs::create_dir_all(&picks).unwrap();
        std::fs::write(picks.join("hero.png"), b"existing").unwrap();

        let src = dir.join("hero.png");
        std::fs::write(&src, b"new-hero-bytes").unwrap();

        // 1. Move with collision -> should land at `hero (1).png`.
        let move_action = cull_file(&src, &picks, CullActionMode::Move, 1, 0).expect("cull move");
        let moved_dest = match &move_action {
            FileAction::CullMove { dest_path, .. } => dest_path.clone(),
            other => panic!("unexpected action: {other:?}"),
        };
        assert!(!src.exists());
        assert_eq!(
            moved_dest.file_name().unwrap().to_string_lossy(),
            "hero (1).png"
        );
        assert_eq!(std::fs::read(&moved_dest).unwrap(), b"new-hero-bytes");

        // Undo move -> restored to original path, existing collision untouched!
        let restored = execute_undo(&move_action.to_undo_command()).expect("undo move");
        assert_eq!(restored, Some(src.clone()));
        assert!(src.exists());
        assert!(!moved_dest.exists());
        assert_eq!(std::fs::read(&src).unwrap(), b"new-hero-bytes");
        assert_eq!(std::fs::read(picks.join("hero.png")).unwrap(), b"existing");

        // 2. Copy mode + undo removes copied duplicate while leaving source intact.
        let copy_action = cull_file(&src, &picks, CullActionMode::Copy, 3, 0).expect("cull copy");
        let copied_dest = match &copy_action {
            FileAction::CullCopy { dest_path, .. } => dest_path.clone(),
            other => panic!("unexpected action: {other:?}"),
        };
        assert!(src.exists());
        assert!(copied_dest.exists());

        let undo_copy = execute_undo(&copy_action.to_undo_command()).expect("undo copy");
        assert_eq!(undo_copy, None);
        assert!(src.exists());
        assert!(!copied_dest.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn recycle_bin_delete_and_ctrl_z_restore_roundtrip() {
        let dir = make_temp_dir("recycle_roundtrip");
        let file = dir.join("vitro_recycle_test_image.png");
        let payload = b"Vitro Recycle Bin roundtrip test bytes 1234567890";
        std::fs::write(&file, payload).unwrap();

        let action = delete_to_recycle_bin(&file, 2).expect("silent delete to Recycle Bin");
        assert!(
            !file.exists(),
            "file should be moved to Recycle Bin after delete"
        );

        let restored =
            execute_undo(&action.to_undo_command()).expect("Ctrl+Z restore from Recycle Bin");
        assert!(restored.is_some());
        assert!(file.exists(), "file should be restored to original path");
        assert_eq!(std::fs::read(&file).unwrap(), payload);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
