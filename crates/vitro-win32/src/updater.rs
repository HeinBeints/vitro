//! Pure-Rust, zero-dependency GitHub Releases update checker and self-updater powered by WinHTTP.
//!
//! Runs strictly on background threads in Phase 1 / on-demand (never blocks startup or UI).

use std::io::Write;
use std::path::PathBuf;

use crate::Win32Error;

/// Canonical GitHub repository URL for Vitro.
pub const GITHUB_REPO_URL: &str = "https://github.com/HeinBeints/vitro";

/// Discovered newer GitHub Release artifact for the current CPU architecture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseUpdate {
    pub version: String,
    pub download_url: String,
}

/// Checks `https://api.github.com/repos/HeinBeints/vitro/releases/latest` for a newer version.
/// Returns `Ok(Some(ReleaseUpdate))` if a newer version is available, or `Ok(None)` if up to date.
pub fn check_for_update(current_version: &str) -> Result<Option<ReleaseUpdate>, Win32Error> {
    let body = http_get_bytes(
        "https://api.github.com/repos/HeinBeints/vitro/releases/latest",
        2 * 1024 * 1024,
    )?;
    let text = String::from_utf8_lossy(&body);
    parse_latest_release_json(&text, current_version)
}

/// Downloads the standalone `.exe` release asset, validates its PE header, and launches a hidden
/// swap-and-relaunch helper that waits for the current process to exit before replacing `vitro.exe`.
pub fn download_and_install_update(version: &str, download_url: &str) -> Result<(), Win32Error> {
    if !download_url.starts_with("https://github.com/")
        && !download_url.starts_with("https://objects.githubusercontent.com/")
        && !download_url.starts_with("https://release-assets.githubusercontent.com/")
    {
        return Err(Win32Error::Api(
            "Refused untrusted update download URL".into(),
        ));
    }

    // Cap download at 32 MiB (Vitro binaries are <= 4.5 MB).
    let bytes = http_get_bytes(download_url, 32 * 1024 * 1024)?;
    if bytes.len() < 100 * 1024 || &bytes[..2] != b"MZ" {
        return Err(Win32Error::Api(
            "Downloaded update is not a valid Windows executable".into(),
        ));
    }

    let safe_ver: String = version
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == '-')
        .collect();
    let temp_path = std::env::temp_dir().join(format!("vitro-update-{safe_ver}.exe"));
    let mut f = std::fs::File::create(&temp_path)?;
    f.write_all(&bytes)?;
    f.flush()?;
    drop(f);

    let current_exe = std::env::current_exe()?;
    spawn_swap_and_relaunch(&temp_path, &current_exe)?;
    Ok(())
}

#[cfg(windows)]
fn spawn_swap_and_relaunch(
    staged_exe: &std::path::Path,
    target_exe: &std::path::Path,
) -> Result<(), Win32Error> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let pid = std::process::id();
    let staged = staged_exe.to_string_lossy().replace('\'', "''");
    let target = target_exe.to_string_lossy().replace('\'', "''");
    let script = format!(
        "Wait-Process -Id {pid} -Timeout 15 -ErrorAction SilentlyContinue; \
         Start-Sleep -Milliseconds 300; \
         Move-Item -LiteralPath '{staged}' -Destination '{target}' -Force; \
         Start-Process -FilePath '{target}'"
    );

    std::process::Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            &script,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| Win32Error::Api(format!("Failed to spawn update installer: {e}")))?;

    Ok(())
}

#[cfg(not(windows))]
fn spawn_swap_and_relaunch(
    _staged_exe: &std::path::Path,
    _target_exe: &std::path::Path,
) -> Result<(), Win32Error> {
    Ok(())
}

/// Parses GitHub's `/releases/latest` JSON payload with zero external JSON crate dependencies.
pub fn parse_latest_release_json(
    json: &str,
    current_version: &str,
) -> Result<Option<ReleaseUpdate>, Win32Error> {
    let tag = extract_json_string(json, "tag_name")
        .ok_or_else(|| Win32Error::Api("GitHub release response missing tag_name".into()))?;
    let latest_ver = tag.trim_start_matches('v').to_string();

    if !is_newer_version(&latest_ver, current_version) {
        return Ok(None);
    }

    let arch_suffix = if cfg!(target_arch = "aarch64") {
        "aarch64-pc-windows-msvc.exe"
    } else {
        "x86_64-pc-windows-msvc.exe"
    };

    // Find matching standalone .exe asset browser_download_url
    let mut search = json;
    while let Some(idx) = search.find("\"browser_download_url\"") {
        let rest = &search[idx + "\"browser_download_url\"".len()..];
        if let Some(url) = extract_first_quoted_after_colon(rest) {
            if url.ends_with(arch_suffix) {
                return Ok(Some(ReleaseUpdate {
                    version: latest_ver,
                    download_url: url,
                }));
            }
        }
        search = rest;
    }

    // Fallback to release page if no direct binary matches
    Ok(Some(ReleaseUpdate {
        version: latest_ver,
        download_url: format!("{GITHUB_REPO_URL}/releases/tag/{tag}"),
    }))
}

/// Compares `candidate` against `current` using numeric `major.minor.patch` semver ordering.
pub fn is_newer_version(candidate: &str, current: &str) -> bool {
    let parse = |s: &str| -> (u32, u32, u32) {
        let clean = s
            .trim()
            .trim_start_matches('v')
            .split('-')
            .next()
            .unwrap_or("");
        let mut parts = clean.split('.').map(|p| p.parse::<u32>().unwrap_or(0));
        (
            parts.next().unwrap_or(0),
            parts.next().unwrap_or(0),
            parts.next().unwrap_or(0),
        )
    };
    parse(candidate) > parse(current)
}

fn extract_json_string(json: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let idx = json.find(&needle)?;
    extract_first_quoted_after_colon(&json[idx + needle.len()..])
}

fn extract_first_quoted_after_colon(rest: &str) -> Option<String> {
    let colon = rest.find(':')?;
    let after = rest[colon + 1..].trim_start();
    if !after.starts_with('"') {
        return None;
    }
    let mut out = String::new();
    let mut escaped = false;
    for ch in after[1..].chars() {
        if escaped {
            out.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            return Some(out);
        } else {
            out.push(ch);
        }
    }
    None
}

#[cfg(windows)]
fn http_get_bytes(url: &str, max_bytes: usize) -> Result<Vec<u8>, Win32Error> {
    use crate::folder::str_to_wide_null;
    use windows::core::PCWSTR;
    use windows::Win32::Networking::WinHttp::{
        WinHttpCloseHandle, WinHttpConnect, WinHttpCrackUrl, WinHttpOpen, WinHttpOpenRequest,
        WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
        WinHttpSendRequest, ICU_DECODE, URL_COMPONENTS, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
        WINHTTP_FLAG_SECURE, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
    };

    let url_wide = str_to_wide_null(url);
    let mut host_buf = vec![0u16; 256];
    let mut path_buf = vec![0u16; 2048];
    let mut comps = URL_COMPONENTS {
        dwStructSize: std::mem::size_of::<URL_COMPONENTS>() as u32,
        lpszHostName: windows::core::PWSTR(host_buf.as_mut_ptr()),
        dwHostNameLength: host_buf.len() as u32,
        lpszUrlPath: windows::core::PWSTR(path_buf.as_mut_ptr()),
        dwUrlPathLength: path_buf.len() as u32,
        ..Default::default()
    };

    unsafe {
        WinHttpCrackUrl(&url_wide[..url_wide.len() - 1], ICU_DECODE.0, &mut comps)
            .map_err(|e| Win32Error::Api(format!("WinHttpCrackUrl failed: {e}")))?;
    }

    let host_len = comps.dwHostNameLength as usize;
    host_buf.truncate(host_len);
    host_buf.push(0);
    let path_len = comps.dwUrlPathLength as usize;
    path_buf.truncate(path_len);
    path_buf.push(0);

    let agent = str_to_wide_null("Vitro-Updater/0.2");
    let verb = str_to_wide_null("GET");
    let headers = str_to_wide_null("Accept: application/vnd.github+json\r\n");

    struct WinHttpGuard(*mut core::ffi::c_void);
    impl Drop for WinHttpGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                let _ = unsafe { WinHttpCloseHandle(self.0) };
            }
        }
    }

    let session = unsafe {
        WinHttpOpen(
            PCWSTR::from_raw(agent.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        )
    };
    if session.is_null() {
        return Err(Win32Error::Api("WinHttpOpen failed".into()));
    }
    let _session_guard = WinHttpGuard(session);

    let connect =
        unsafe { WinHttpConnect(session, PCWSTR::from_raw(host_buf.as_ptr()), comps.nPort, 0) };
    if connect.is_null() {
        return Err(Win32Error::Api("WinHttpConnect failed".into()));
    }
    let _connect_guard = WinHttpGuard(connect);

    let flags = if comps.nPort == 443 {
        WINHTTP_FLAG_SECURE
    } else {
        Default::default()
    };
    let request = unsafe {
        WinHttpOpenRequest(
            connect,
            PCWSTR::from_raw(verb.as_ptr()),
            PCWSTR::from_raw(path_buf.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            flags,
        )
    };
    if request.is_null() {
        return Err(Win32Error::Api("WinHttpOpenRequest failed".into()));
    }
    let _request_guard = WinHttpGuard(request);

    unsafe {
        WinHttpSendRequest(request, Some(&headers[..headers.len() - 1]), None, 0, 0, 0)
            .map_err(|e| Win32Error::Api(format!("WinHttpSendRequest failed: {e}")))?;

        WinHttpReceiveResponse(request, std::ptr::null_mut())
            .map_err(|e| Win32Error::Api(format!("WinHttpReceiveResponse failed: {e}")))?;

        let mut status_code: u32 = 0;
        let mut status_len = std::mem::size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            request,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&mut status_code as *mut u32).cast()),
            &mut status_len,
            std::ptr::null_mut(),
        )
        .map_err(|e| Win32Error::Api(format!("WinHttpQueryHeaders failed: {e}")))?;

        if !(200..300).contains(&status_code) {
            return Err(Win32Error::Api(format!("HTTP {status_code}")));
        }

        let mut out = Vec::new();
        loop {
            let mut avail: u32 = 0;
            WinHttpQueryDataAvailable(request, &mut avail)
                .map_err(|e| Win32Error::Api(format!("WinHttpQueryDataAvailable failed: {e}")))?;
            if avail == 0 {
                break;
            }
            if out.len().saturating_add(avail as usize) > max_bytes {
                return Err(Win32Error::Api(
                    "Update payload exceeds safety size cap".into(),
                ));
            }
            let start = out.len();
            out.resize(start + avail as usize, 0);
            let mut read: u32 = 0;
            WinHttpReadData(request, out[start..].as_mut_ptr().cast(), avail, &mut read)
                .map_err(|e| Win32Error::Api(format!("WinHttpReadData failed: {e}")))?;
            out.truncate(start + read as usize);
            if read == 0 {
                break;
            }
        }
        Ok(out)
    }
}

#[cfg(not(windows))]
fn http_get_bytes(_url: &str, _max_bytes: usize) -> Result<Vec<u8>, Win32Error> {
    Err(Win32Error::Api("Updater requires Windows".into()))
}

#[allow(dead_code)]
fn _temp_marker() -> PathBuf {
    std::env::temp_dir()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_works() {
        assert!(is_newer_version("0.2.1", "0.2.0"));
        assert!(is_newer_version("v1.0.0", "0.9.9"));
        assert!(!is_newer_version("0.2.0", "0.2.0"));
        assert!(!is_newer_version("v0.1.0", "0.2.0"));
    }

    #[test]
    fn parses_github_release_payload() {
        let sample = r#"{
            "tag_name": "v0.3.0",
            "assets": [
                {"browser_download_url": "https://github.com/HeinBeints/vitro/releases/download/v0.3.0/vitro-v0.3.0-x86_64-pc-windows-msvc.exe"},
                {"browser_download_url": "https://github.com/HeinBeints/vitro/releases/download/v0.3.0/vitro-v0.3.0-aarch64-pc-windows-msvc.exe"}
            ]
        }"#;
        let found = parse_latest_release_json(sample, "0.2.0")
            .expect("parse")
            .expect("newer");
        assert_eq!(found.version, "0.3.0");
        assert!(found.download_url.ends_with(".exe"));

        let same = parse_latest_release_json(sample, "0.3.0").expect("parse");
        assert!(same.is_none());
    }
}
