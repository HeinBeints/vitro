//! Zero-admin per-user HKCU default application registration (`--register` / `--unregister`).
//!
//! Writes strictly under `HKEY_CURRENT_USER` (no UAC elevation, never tampers with Windows'
//! `UserChoice` hash) and optionally opens `ms-settings:defaultapps?registeredAppUser=Vitro`.

use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use vitro_core::SUPPORTED_EXTENSIONS;

use crate::folder::str_to_wide_null;
use crate::Win32Error;

#[cfg(windows)]
use windows::core::PCWSTR;
#[cfg(windows)]
use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
#[cfg(windows)]
use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
#[cfg(windows)]
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW,
    HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ,
};
#[cfg(windows)]
use windows::Win32::UI::Shell::{SHChangeNotify, ShellExecuteW, SHCNE_ASSOCCHANGED, SHCNF_IDLIST};
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

/// ProgID registered in `HKCU\Software\Classes`.
pub const PROG_ID: &str = "Vitro.Image";
/// Registered application name under `HKCU\Software\RegisteredApplications`.
pub const REGISTERED_APP_NAME: &str = "Vitro";
/// Capabilities key path relative to `HKCU`.
pub const CAPABILITIES_SUBKEY: &str = r"Software\Vitro\Capabilities";
/// Windows 11 Settings URI opening directly to Vitro's Default Apps page.
pub const DEFAULT_APPS_SETTINGS_URI: &str = "ms-settings:defaultapps?registeredAppUser=Vitro";

/// Core extensions always explicitly registered (also guaranteed to be covered by `SUPPORTED_EXTENSIONS`).
pub const PRIMARY_EXTENSIONS: &[&str] = &[
    ".png", ".jpg", ".jpeg", ".webp", ".gif", ".bmp", ".ico", ".tif", ".tiff", ".heic", ".avif",
    ".dds", ".exr", ".hdr", ".ktx2", ".tga",
];

/// A single `REG_SZ` registry write operation under `HKCU`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegStringEntry {
    /// Subkey path relative to `HKEY_CURRENT_USER` (e.g. `Software\Classes\Vitro.Image`).
    pub subkey: String,
    /// Value name (`""` means the key's `(Default)` value).
    pub value_name: String,
    /// String value data.
    pub value_data: String,
}

/// Complete, inspectable HKCU registration & cleanup plan for a given `vitro.exe` path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistrationPlan {
    pub exe_path: PathBuf,
    pub exe_name: String,
    pub entries: Vec<RegStringEntry>,
    pub cleanup_trees: Vec<String>,
    pub cleanup_values: Vec<(String, String)>,
}

/// Builds the complete HKCU registry layout for `exe_path` without modifying the system registry.
pub fn build_registration_plan(exe_path: &Path) -> RegistrationPlan {
    let exe_str = exe_path.to_string_lossy().into_owned();
    let exe_name = exe_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "vitro.exe".to_string());
    let exe_dir = exe_path
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();

    let open_command = format!("\"{exe_str}\" \"%1\"");
    let app_icon = format!("\"{exe_str}\",0");
    let doc_icon = format!("\"{exe_str}\",1");

    let classes_progid = format!(r"Software\Classes\{PROG_ID}");
    let classes_app = format!(r"Software\Classes\Applications\{exe_name}");
    let app_paths = format!(r"Software\Microsoft\Windows\CurrentVersion\App Paths\{exe_name}");
    let file_assoc_key = format!(r"{CAPABILITIES_SUBKEY}\FileAssociations");
    let supported_types_key = format!(r"{classes_app}\SupportedTypes");

    let mut entries = vec![
        // 1. ProgID: HKCU\Software\Classes\Vitro.Image (uses branded image document icon at index 1)
        RegStringEntry {
            subkey: classes_progid.clone(),
            value_name: String::new(),
            value_data: "Vitro Image".into(),
        },
        RegStringEntry {
            subkey: format!(r"{classes_progid}\DefaultIcon"),
            value_name: String::new(),
            value_data: doc_icon,
        },
        RegStringEntry {
            subkey: format!(r"{classes_progid}\shell\open\command"),
            value_name: String::new(),
            value_data: open_command.clone(),
        },
        // 2. Applications\<exe_name> (uses Vitro app icon at index 0)
        RegStringEntry {
            subkey: classes_app.clone(),
            value_name: "FriendlyAppName".into(),
            value_data: REGISTERED_APP_NAME.into(),
        },
        RegStringEntry {
            subkey: format!(r"{classes_app}\DefaultIcon"),
            value_name: String::new(),
            value_data: app_icon,
        },
        RegStringEntry {
            subkey: format!(r"{classes_app}\shell\open\command"),
            value_name: String::new(),
            value_data: open_command,
        },
        // 3. App Paths
        RegStringEntry {
            subkey: app_paths.clone(),
            value_name: String::new(),
            value_data: exe_str,
        },
        RegStringEntry {
            subkey: app_paths.clone(),
            value_name: "Path".into(),
            value_data: exe_dir,
        },
        // 4. Capabilities
        RegStringEntry {
            subkey: CAPABILITIES_SUBKEY.into(),
            value_name: "ApplicationName".into(),
            value_data: REGISTERED_APP_NAME.into(),
        },
        RegStringEntry {
            subkey: CAPABILITIES_SUBKEY.into(),
            value_name: "ApplicationDescription".into(),
            value_data:
                "Fast, native Windows 11 glassmorphic image viewer and GPU texture inspector".into(),
        },
        // 5. RegisteredApplications pointer
        RegStringEntry {
            subkey: r"Software\RegisteredApplications".into(),
            value_name: REGISTERED_APP_NAME.into(),
            value_data: CAPABILITIES_SUBKEY.into(),
        },
    ];

    // 6. All supported file associations (deduplicated, dotted lowercase).
    let mut extensions: Vec<String> = PRIMARY_EXTENSIONS
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    for ext in SUPPORTED_EXTENSIONS {
        let dotted = format!(".{}", ext.trim_start_matches('.').to_ascii_lowercase());
        if !extensions.iter().any(|e| e == &dotted) {
            extensions.push(dotted);
        }
    }

    let mut cleanup_values = vec![(
        r"Software\RegisteredApplications".into(),
        REGISTERED_APP_NAME.into(),
    )];

    for ext in extensions {
        entries.push(RegStringEntry {
            subkey: file_assoc_key.clone(),
            value_name: ext.clone(),
            value_data: PROG_ID.into(),
        });
        entries.push(RegStringEntry {
            subkey: supported_types_key.clone(),
            value_name: ext.clone(),
            value_data: String::new(),
        });
        let open_with_progids = format!(r"Software\Classes\{ext}\OpenWithProgids");
        entries.push(RegStringEntry {
            subkey: open_with_progids.clone(),
            value_name: PROG_ID.into(),
            value_data: String::new(),
        });
        cleanup_values.push((open_with_progids, PROG_ID.into()));
    }

    let cleanup_trees = vec![
        r"Software\Vitro".into(),
        classes_progid,
        classes_app,
        app_paths,
    ];

    RegistrationPlan {
        exe_path: exe_path.to_path_buf(),
        exe_name,
        entries,
        cleanup_trees,
        cleanup_values,
    }
}

/// Returns the full path of the currently running executable (`GetModuleFileNameW`).
pub fn current_exe_path() -> Result<PathBuf, Win32Error> {
    #[cfg(windows)]
    {
        let mut buf = vec![0u16; 1024];
        loop {
            // SAFETY: Valid mutable UTF-16 buffer for current process module filename.
            let len = unsafe { GetModuleFileNameW(None, &mut buf) } as usize;
            if len == 0 {
                return Err(Win32Error::Registry("GetModuleFileNameW failed".into()));
            }
            if len < buf.len() {
                return Ok(PathBuf::from(std::ffi::OsString::from_wide(&buf[..len])));
            }
            buf.resize(buf.len() * 2, 0);
        }
    }
    #[cfg(not(windows))]
    {
        std::env::current_exe().map_err(Win32Error::Io)
    }
}

/// Registers Vitro as an available Windows Default App under `HKCU` (zero admin required),
/// notifies Windows Shell (`SHChangeNotify`), and optionally opens Windows 11 Default Apps settings.
pub fn register_current_exe(
    open_default_apps_settings: bool,
) -> Result<RegistrationPlan, Win32Error> {
    let exe = current_exe_path()?;
    register_exe(&exe, open_default_apps_settings)
}

/// Registers the given `exe_path` under `HKCU`.
pub fn register_exe(
    exe_path: &Path,
    open_default_apps_settings: bool,
) -> Result<RegistrationPlan, Win32Error> {
    let _span = vitro_trace::span("win32", "hkcu_register");
    let plan = build_registration_plan(exe_path);

    #[cfg(windows)]
    {
        apply_entries_under_root(HKEY_CURRENT_USER, None, &plan.entries)?;
        notify_shell_associations_changed();
        if open_default_apps_settings {
            open_default_apps_ui()?;
        }
    }

    Ok(plan)
}

/// Cleanly removes every `HKCU` registry key and value written by [`register_exe`].
pub fn unregister_current_exe() -> Result<(), Win32Error> {
    let exe = current_exe_path()?;
    unregister_exe(&exe)
}

/// Removes all `HKCU` registration keys for `exe_path`.
pub fn unregister_exe(exe_path: &Path) -> Result<(), Win32Error> {
    let _span = vitro_trace::span("win32", "hkcu_unregister");
    let plan = build_registration_plan(exe_path);

    #[cfg(windows)]
    {
        for (subkey, val_name) in &plan.cleanup_values {
            delete_reg_value_if_exists(HKEY_CURRENT_USER, subkey, val_name)?;
        }
        for tree in &plan.cleanup_trees {
            delete_reg_tree_if_exists(HKEY_CURRENT_USER, tree)?;
        }
        notify_shell_associations_changed();
    }

    Ok(())
}

/// Opens Windows 11's Default Apps settings screen directly to Vitro.
pub fn open_default_apps_ui() -> Result<(), Win32Error> {
    #[cfg(windows)]
    {
        let verb = str_to_wide_null("open");
        let target = str_to_wide_null(DEFAULT_APPS_SETTINGS_URI);
        // SAFETY: Both pointers are valid NUL-terminated UTF-16 strings.
        let res = unsafe {
            ShellExecuteW(
                None,
                PCWSTR::from_raw(verb.as_ptr()),
                PCWSTR::from_raw(target.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        if (res.0 as isize) <= 32 {
            return Err(Win32Error::Registry(format!(
                "ShellExecuteW('{DEFAULT_APPS_SETTINGS_URI}') failed with code {}",
                res.0 as isize
            )));
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        Ok(())
    }
}

#[cfg(windows)]
fn notify_shell_associations_changed() {
    // SAFETY: Standard Shell file-association refresh broadcast.
    unsafe {
        SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None);
    }
}

#[cfg(windows)]
fn apply_entries_under_root(
    root: HKEY,
    prefix: Option<&str>,
    entries: &[RegStringEntry],
) -> Result<(), Win32Error> {
    for entry in entries {
        let full_subkey = match prefix {
            Some(p) => format!(r"{p}\{}", entry.subkey),
            None => entry.subkey.clone(),
        };
        write_reg_sz(root, &full_subkey, &entry.value_name, &entry.value_data)?;
    }
    Ok(())
}

#[cfg(windows)]
fn write_reg_sz(
    root: HKEY,
    subkey: &str,
    value_name: &str,
    value_data: &str,
) -> Result<(), Win32Error> {
    let subkey_wide = str_to_wide_null(subkey);
    let mut hkey = HKEY::default();

    // SAFETY: Valid NUL-terminated UTF-16 key path and output handle pointer.
    let status = unsafe {
        RegCreateKeyExW(
            root,
            PCWSTR::from_raw(subkey_wide.as_ptr()),
            0,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut hkey,
            None,
        )
    };
    if status.is_err() {
        return Err(Win32Error::Registry(format!(
            "RegCreateKeyExW('{subkey}') failed: {status:?}"
        )));
    }

    struct RegKeyGuard(HKEY);
    impl Drop for RegKeyGuard {
        fn drop(&mut self) {
            // SAFETY: Handle came from `RegCreateKeyExW`.
            let _ = unsafe { RegCloseKey(self.0) };
        }
    }
    let _guard = RegKeyGuard(hkey);

    let name_wide = if value_name.is_empty() {
        None
    } else {
        Some(str_to_wide_null(value_name))
    };
    let data_wide = str_to_wide_null(value_data);
    let data_bytes =
        unsafe { std::slice::from_raw_parts(data_wide.as_ptr().cast::<u8>(), data_wide.len() * 2) };

    // SAFETY: `hkey` is open for `KEY_WRITE`; `data_bytes` holds NUL-terminated UTF-16 `REG_SZ`.
    let set_status = unsafe {
        RegSetValueExW(
            hkey,
            match &name_wide {
                Some(w) => PCWSTR::from_raw(w.as_ptr()),
                None => PCWSTR::null(),
            },
            0,
            REG_SZ,
            Some(data_bytes),
        )
    };
    if set_status.is_err() {
        return Err(Win32Error::Registry(format!(
            "RegSetValueExW('{subkey}\\{value_name}') failed: {set_status:?}"
        )));
    }

    Ok(())
}

#[cfg(windows)]
fn delete_reg_value_if_exists(
    root: HKEY,
    subkey: &str,
    value_name: &str,
) -> Result<(), Win32Error> {
    let subkey_wide = str_to_wide_null(subkey);
    let mut hkey = HKEY::default();
    let status = unsafe {
        RegOpenKeyExW(
            root,
            PCWSTR::from_raw(subkey_wide.as_ptr()),
            0,
            KEY_SET_VALUE,
            &mut hkey,
        )
    };
    if status == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    if status.is_err() {
        return Err(Win32Error::Registry(format!(
            "RegOpenKeyExW('{subkey}') failed: {status:?}"
        )));
    }

    let val_wide = str_to_wide_null(value_name);
    let del_status = unsafe { RegDeleteValueW(hkey, PCWSTR::from_raw(val_wide.as_ptr())) };
    let _ = unsafe { RegCloseKey(hkey) };

    if del_status.is_err() && del_status != ERROR_FILE_NOT_FOUND {
        return Err(Win32Error::Registry(format!(
            "RegDeleteValueW('{subkey}\\{value_name}') failed: {del_status:?}"
        )));
    }
    Ok(())
}

#[cfg(windows)]
fn delete_reg_tree_if_exists(root: HKEY, subkey: &str) -> Result<(), Win32Error> {
    let subkey_wide = str_to_wide_null(subkey);
    // SAFETY: Deletes only the specified HKCU subkey tree.
    let status = unsafe { RegDeleteTreeW(root, PCWSTR::from_raw(subkey_wide.as_ptr())) };
    if status.is_err() && status != ERROR_FILE_NOT_FOUND {
        return Err(Win32Error::Registry(format!(
            "RegDeleteTreeW('{subkey}') failed: {status:?}"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registration_plan_formats_commands_and_covers_all_required_extensions() {
        let exe = PathBuf::from(r"C:\Program Files\Vitro\vitro.exe");
        let plan = build_registration_plan(&exe);

        assert_eq!(plan.exe_name, "vitro.exe");

        // Verify shell open command quoting
        let cmd_entry = plan
            .entries
            .iter()
            .find(|e| e.subkey == r"Software\Classes\Vitro.Image\shell\open\command")
            .expect("ProgID shell open command");
        assert_eq!(
            cmd_entry.value_data,
            r#""C:\Program Files\Vitro\vitro.exe" "%1""#
        );

        // Verify RegisteredApplications pointer
        let reg_app = plan
            .entries
            .iter()
            .find(|e| e.subkey == r"Software\RegisteredApplications" && e.value_name == "Vitro")
            .expect("RegisteredApplications entry");
        assert_eq!(reg_app.value_data, CAPABILITIES_SUBKEY);

        // Verify all 16 primary formats are bound under Capabilities\FileAssociations and OpenWithProgids
        for ext in PRIMARY_EXTENSIONS {
            let found = plan.entries.iter().any(|e| {
                e.subkey == r"Software\Vitro\Capabilities\FileAssociations"
                    && e.value_name == *ext
                    && e.value_data == PROG_ID
            });
            assert!(found, "missing FileAssociations entry for {ext}");

            let open_with_key = format!(r"Software\Classes\{ext}\OpenWithProgids");
            let found_open_with = plan.entries.iter().any(|e| {
                e.subkey == open_with_key && e.value_name == PROG_ID && e.value_data.is_empty()
            });
            assert!(found_open_with, "missing OpenWithProgids entry for {ext}");
            assert!(
                plan.cleanup_values
                    .contains(&(open_with_key, PROG_ID.to_string())),
                "missing OpenWithProgids cleanup entry for {ext}"
            );
        }

        // Verify cleanup list covers all created subtrees without deleting shared parent keys
        assert!(plan.cleanup_trees.contains(&r"Software\Vitro".to_string()));
        assert!(plan
            .cleanup_trees
            .contains(&r"Software\Classes\Vitro.Image".to_string()));
        assert!(!plan
            .cleanup_trees
            .contains(&r"Software\RegisteredApplications".to_string()));
    }

    #[test]
    fn hkcu_isolated_sandbox_write_and_cleanup_roundtrip() {
        let sandbox = format!(r"Software\VitroUnitTest_{}", std::process::id());
        let plan = build_registration_plan(Path::new(r"C:\Apps\vitro.exe"));

        // Write entire registration tree under isolated sandbox key, then cleanly delete it.
        apply_entries_under_root(HKEY_CURRENT_USER, Some(&sandbox), &plan.entries)
            .expect("write sandbox HKCU keys");
        delete_reg_tree_if_exists(HKEY_CURRENT_USER, &sandbox).expect("cleanup sandbox HKCU keys");
        // Second delete must succeed idempotently (ERROR_FILE_NOT_FOUND ignored).
        delete_reg_tree_if_exists(HKEY_CURRENT_USER, &sandbox).expect("idempotent cleanup");
    }
}
