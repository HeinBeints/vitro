//! Opt-in Warm Standby Named-Pipe IPC (`\\.\pipe\vitro-ipc-<sid>`).
//!
//! - Client fast-path connects, grants `AllowSetForegroundWindow(daemon_pid)`, transmits
//!   a compact JSON open request, receives a short ACK, and returns in `<1 ms`.
//! - Server listener runs overlapped I/O (`FILE_FLAG_OVERLAPPED`) with a manual-reset shutdown
//!   event so closing the daemon terminates cleanly with zero hung threads.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

use crossbeam_channel::Sender;
use vitro_core::WindowMode;

use crate::folder::str_to_wide_null;
use crate::window::WindowWaker;
use crate::Win32Error;

#[cfg(windows)]
use windows::core::{PCWSTR, PWSTR};
#[cfg(windows)]
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, LocalFree, ERROR_IO_PENDING, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED,
    GENERIC_READ, GENERIC_WRITE, HANDLE, HLOCAL, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
#[cfg(windows)]
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
#[cfg(windows)]
use windows::Win32::Security::{
    GetTokenInformation, TokenUser, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY,
    TOKEN_USER,
};
#[cfg(windows)]
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FlushFileBuffers, ReadFile, WriteFile, FILE_FLAGS_AND_ATTRIBUTES,
    FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FILE_SHARE_NONE, OPEN_EXISTING,
    PIPE_ACCESS_DUPLEX,
};
#[cfg(windows)]
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeServerProcessId,
    WaitNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
    PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
#[cfg(windows)]
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, GetCurrentProcessId, ResetEvent, SetEvent,
    WaitForMultipleObjects, INFINITE,
};
#[cfg(windows)]
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;

/// Request sent by a fast-path `vitro.exe <path>` client to a Warm Standby daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IpcOpenRequest {
    pub path: PathBuf,
    pub window_mode: WindowMode,
    pub trace_startup: bool,
    pub client_pid: u32,
    pub client_qpc_ticks: i64,
}

impl IpcOpenRequest {
    pub fn new(path: PathBuf, window_mode: WindowMode, trace_startup: bool) -> Self {
        Self {
            path,
            window_mode,
            trace_startup,
            client_pid: current_pid(),
            client_qpc_ticks: vitro_trace::qpc_now(),
        }
    }

    /// Serializes the request as a single compact newline-terminated JSON line.
    pub fn to_wire_json(&self) -> String {
        let mode_str = match self.window_mode {
            WindowMode::Multi => "multi",
            WindowMode::Reuse => "reuse",
        };
        let path_escaped = escape_json_str(&self.path.to_string_lossy());
        format!(
            "{{\"v\":1,\"path\":\"{}\",\"window_mode\":\"{}\",\"trace\":{},\"pid\":{},\"qpc\":{}}}\n",
            path_escaped,
            mode_str,
            if self.trace_startup { "true" } else { "false" },
            self.client_pid,
            self.client_qpc_ticks
        )
    }

    /// Parses a newline-terminated JSON line produced by [`Self::to_wire_json`].
    pub fn from_wire_json(input: &str) -> Result<Self, Win32Error> {
        let trimmed = input.trim();
        if !trimmed.starts_with('{') || !trimmed.ends_with('}') {
            return Err(Win32Error::Ipc(format!(
                "invalid IPC JSON envelope: {trimmed}"
            )));
        }

        let path_str = extract_json_string(trimmed, "path")
            .ok_or_else(|| Win32Error::Ipc("missing 'path' in IPC request".into()))?;
        let window_mode = match extract_json_string(trimmed, "window_mode").as_deref() {
            Some("reuse") => WindowMode::Reuse,
            _ => WindowMode::Multi,
        };
        let trace_startup = extract_json_bool(trimmed, "trace").unwrap_or(false);
        let client_pid = extract_json_i64(trimmed, "pid").unwrap_or(0).max(0) as u32;
        let client_qpc_ticks = extract_json_i64(trimmed, "qpc").unwrap_or(0);

        Ok(Self {
            path: PathBuf::from(path_str),
            window_mode,
            trace_startup,
            client_pid,
            client_qpc_ticks,
        })
    }
}

/// Short acknowledgement returned by the Warm Standby server to the client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IpcResponse {
    pub ok: bool,
    pub server_pid: u32,
}

impl IpcResponse {
    pub fn to_wire_json(&self) -> String {
        format!(
            "{{\"ok\":{},\"pid\":{}}}\n",
            if self.ok { "true" } else { "false" },
            self.server_pid
        )
    }

    pub fn from_wire_json(input: &str) -> Result<Self, Win32Error> {
        let trimmed = input.trim();
        let ok = extract_json_bool(trimmed, "ok")
            .ok_or_else(|| Win32Error::Ipc("missing 'ok' in IPC response".into()))?;
        let server_pid = extract_json_i64(trimmed, "pid").unwrap_or(0).max(0) as u32;
        Ok(Self { ok, server_pid })
    }
}

/// Returns the per-user default Warm Standby pipe name: `\\.\pipe\vitro-ipc-<sid-or-user>`.
pub fn default_pipe_name() -> String {
    let id = current_user_sid_string()
        .or_else(|| std::env::var("USERNAME").ok())
        .unwrap_or_else(|| "default".to_string());
    pipe_name_for_id(&id)
}

/// Builds a sanitized named-pipe path `\\.\pipe\vitro-ipc-<id>` (handy for isolated tests).
pub fn pipe_name_for_id(id: &str) -> String {
    let sanitized: String = id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!(r"\\.\pipe\vitro-ipc-{sanitized}")
}

#[cfg(windows)]
fn current_pid() -> u32 {
    // SAFETY: Always safe to query current process ID.
    unsafe { GetCurrentProcessId() }
}

#[cfg(not(windows))]
fn current_pid() -> u32 {
    std::process::id()
}

/// Retrieves the current user's Windows SID string (e.g., `S-1-5-21-...`) via token query.
#[cfg(windows)]
fn current_user_sid_string() -> Option<String> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).ok()?;

        struct HandleGuard(HANDLE);
        impl Drop for HandleGuard {
            fn drop(&mut self) {
                let _ = unsafe { CloseHandle(self.0) };
            }
        }
        let _token_guard = HandleGuard(token);

        let mut needed = 0u32;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut needed);
        let min_size = std::mem::size_of::<TOKEN_USER>();
        if (needed as usize) < min_size {
            return None;
        }

        // Back the buffer with `usize` words so `TOKEN_USER` pointer alignment is always satisfied.
        let word_count = (needed as usize).div_ceil(std::mem::size_of::<usize>());
        let mut buf = vec![0usize; word_count];
        let buf_bytes = (word_count * std::mem::size_of::<usize>()) as u32;
        GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr().cast()),
            buf_bytes,
            &mut needed,
        )
        .ok()?;
        if (needed as usize) < min_size {
            return None;
        }

        // SAFETY: `buf` is `usize`-aligned and verified to hold at least `size_of::<TOKEN_USER>()`.
        let token_user = std::ptr::read_unaligned(buf.as_ptr().cast::<TOKEN_USER>());
        let mut sid_pwstr = PWSTR::null();
        ConvertSidToStringSidW(token_user.User.Sid, &mut sid_pwstr).ok()?;
        if sid_pwstr.0.is_null() {
            return None;
        }

        let mut len = 0usize;
        while *sid_pwstr.0.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(sid_pwstr.0, len);
        let sid_str = String::from_utf16_lossy(slice);
        let _ = LocalFree(HLOCAL(sid_pwstr.0.cast()));
        Some(sid_str)
    }
}

#[cfg(windows)]
use windows::Win32::System::Threading::OpenProcessToken;

#[cfg(not(windows))]
fn current_user_sid_string() -> Option<String> {
    None
}

// ---------------------------------------------------------------------------
// Fast-Path Client (`<1 ms`)
// ---------------------------------------------------------------------------

/// Attempts to hand off an open request to a running Warm Standby Vitro daemon on `pipe_name`.
///
/// Returns `Ok(Some(response))` if a daemon accepted the request (caller should exit immediately),
/// or `Ok(None)` if no Warm Standby daemon is currently listening.
pub fn try_send_open_request(
    pipe_name: &str,
    request: &IpcOpenRequest,
) -> Result<Option<IpcResponse>, Win32Error> {
    let _span = vitro_trace::span("win32", "ipc_client_send");

    #[cfg(windows)]
    {
        let wide_name = str_to_wide_null(pipe_name);
        let pipe = match connect_client_pipe(&wide_name)? {
            Some(h) => h,
            None => return Ok(None),
        };

        struct PipeHandle(HANDLE);
        impl Drop for PipeHandle {
            fn drop(&mut self) {
                let _ = unsafe { CloseHandle(self.0) };
            }
        }
        let pipe_guard = PipeHandle(pipe);

        // Grant foreground activation immediately using the server PID from the pipe kernel object.
        let mut server_pid = 0u32;
        if unsafe { GetNamedPipeServerProcessId(pipe_guard.0, &mut server_pid) }.is_ok()
            && server_pid != 0
        {
            let _ = unsafe { AllowSetForegroundWindow(server_pid) };
        }

        // Write compact JSON open request.
        let payload = request.to_wire_json();
        let bytes = payload.as_bytes();
        let mut written = 0u32;
        unsafe { WriteFile(pipe_guard.0, Some(bytes), Some(&mut written), None) }
            .map_err(|e| Win32Error::Ipc(format!("WriteFile to IPC pipe failed: {e}")))?;
        let _ = unsafe { FlushFileBuffers(pipe_guard.0) };

        // Read short ACK response.
        let mut resp_buf = [0u8; 256];
        let mut bytes_read = 0u32;
        let response = match unsafe {
            ReadFile(
                pipe_guard.0,
                Some(&mut resp_buf),
                Some(&mut bytes_read),
                None,
            )
        } {
            Ok(()) if bytes_read > 0 => {
                let text = String::from_utf8_lossy(&resp_buf[..bytes_read as usize]);
                let parsed = IpcResponse::from_wire_json(&text)?;
                if parsed.server_pid != 0 && parsed.server_pid != server_pid {
                    let _ = unsafe { AllowSetForegroundWindow(parsed.server_pid) };
                }
                parsed
            }
            _ => IpcResponse {
                ok: true,
                server_pid,
            },
        };

        Ok(Some(response))
    }
    #[cfg(not(windows))]
    {
        let _ = (pipe_name, request);
        Ok(None)
    }
}

#[cfg(windows)]
fn connect_client_pipe(wide_name: &[u16]) -> Result<Option<HANDLE>, Win32Error> {
    for attempt in 0..3 {
        // SAFETY: `wide_name` is a valid NUL-terminated UTF-16 pipe path.
        let res = unsafe {
            CreateFileW(
                PCWSTR::from_raw(wide_name.as_ptr()),
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            )
        };
        match res {
            Ok(h) => return Ok(Some(h)),
            Err(_) => {
                let err = unsafe { GetLastError() };
                if err == ERROR_PIPE_BUSY && attempt < 2 {
                    let _ = unsafe { WaitNamedPipeW(PCWSTR::from_raw(wide_name.as_ptr()), 100) };
                    continue;
                }
                // Pipe does not exist (no Warm Standby daemon running).
                return Ok(None);
            }
        }
    }
    Ok(None)
}

// ---------------------------------------------------------------------------
// Warm Standby Server Listener
// ---------------------------------------------------------------------------

/// Background Named-Pipe listener for Warm Standby mode.
///
/// Delivers incoming [`IpcOpenRequest`]s to `tx` and wakes the UI thread via `WindowWaker`.
/// Dropping [`IpcServer`] cleanly signals shutdown and joins the listener thread.
pub struct IpcServer {
    pipe_name: String,
    shutdown: Arc<AtomicBool>,
    #[cfg(windows)]
    shutdown_event: isize,
    thread: Option<JoinHandle<()>>,
}

impl IpcServer {
    /// Starts listening on `pipe_name` (creating the initial pipe instance synchronously
    /// before returning so immediate client connections never race with startup!).
    pub fn start(
        pipe_name: String,
        tx: Sender<IpcOpenRequest>,
        waker: Option<WindowWaker>,
    ) -> Result<Self, Win32Error> {
        #[cfg(windows)]
        {
            struct OwnedHandle(HANDLE);
            impl OwnedHandle {
                fn raw(&self) -> isize {
                    self.0 .0 as isize
                }
                fn disarm(self) -> isize {
                    let raw = self.raw();
                    std::mem::forget(self);
                    raw
                }
            }
            impl Drop for OwnedHandle {
                fn drop(&mut self) {
                    if !self.0 .0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                        let _ = unsafe { CloseHandle(self.0) };
                    }
                }
            }

            let initial_pipe = OwnedHandle(create_pipe_instance(&pipe_name, true)?);
            // SAFETY: Manual-reset unnamed event initialized unsignaled.
            let shutdown_event = OwnedHandle(
                unsafe { CreateEventW(None, true, false, PCWSTR::null()) }
                    .map_err(|e| Win32Error::Ipc(format!("CreateEventW(shutdown) failed: {e}")))?,
            );

            let shutdown = Arc::new(AtomicBool::new(false));
            let shutdown_bg = Arc::clone(&shutdown);
            let pipe_name_bg = pipe_name.clone();
            let pipe_raw = initial_pipe.raw();
            let shutdown_ev_raw = shutdown_event.raw();

            let thread = std::thread::Builder::new()
                .name("vitro-ipc-server".into())
                .spawn(move || {
                    ipc_server_loop(
                        pipe_name_bg,
                        HANDLE(pipe_raw as *mut std::ffi::c_void),
                        HANDLE(shutdown_ev_raw as *mut std::ffi::c_void),
                        shutdown_bg,
                        tx,
                        waker,
                    );
                })
                .map_err(Win32Error::Io)?;

            // Thread spawned successfully: hand handle ownership to worker loop & `Self`.
            let _ = initial_pipe.disarm();
            let shutdown_ev_owned = shutdown_event.disarm();

            Ok(Self {
                pipe_name,
                shutdown,
                shutdown_event: shutdown_ev_owned,
                thread: Some(thread),
            })
        }
        #[cfg(not(windows))]
        {
            let _ = (tx, waker);
            Ok(Self {
                pipe_name,
                shutdown: Arc::new(AtomicBool::new(false)),
                thread: None,
            })
        }
    }

    pub fn pipe_name(&self) -> &str {
        &self.pipe_name
    }

    /// Signals the background listener thread to exit and waits for clean teardown.
    pub fn shutdown(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        #[cfg(windows)]
        {
            if self.shutdown_event != 0 {
                let ev = HANDLE(self.shutdown_event as *mut std::ffi::c_void);
                let _ = unsafe { SetEvent(ev) };
            }
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        #[cfg(windows)]
        {
            if self.shutdown_event != 0 {
                let ev = HANDLE(self.shutdown_event as *mut std::ffi::c_void);
                let _ = unsafe { CloseHandle(ev) };
                self.shutdown_event = 0;
            }
        }
    }
}

impl Drop for IpcServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(windows)]
struct OwnedSecurityDescriptor(PSECURITY_DESCRIPTOR);

#[cfg(windows)]
impl OwnedSecurityDescriptor {
    /// Builds a DACL restricting pipe access exclusively to the current user's SID.
    fn current_user_only() -> Option<Self> {
        let sid = current_user_sid_string()?;
        let sddl = format!("D:(A;;GA;;;{sid})");
        let sddl_wide = str_to_wide_null(&sddl);
        let mut sd = PSECURITY_DESCRIPTOR::default();
        // SAFETY: `sddl_wide` is NUL-terminated; OS allocates `sd` via `LocalAlloc`.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR::from_raw(sddl_wide.as_ptr()),
                SDDL_REVISION_1,
                &mut sd,
                None,
            )
            .ok()?;
        }
        if sd.0.is_null() {
            return None;
        }
        Some(Self(sd))
    }
}

#[cfg(windows)]
impl Drop for OwnedSecurityDescriptor {
    fn drop(&mut self) {
        if !self.0 .0.is_null() {
            // SAFETY: Allocated by `ConvertStringSecurityDescriptorToSecurityDescriptorW`.
            let _ = unsafe { LocalFree(HLOCAL(self.0 .0)) };
        }
    }
}

#[cfg(windows)]
fn create_pipe_instance(pipe_name: &str, first_instance: bool) -> Result<HANDLE, Win32Error> {
    let wide = str_to_wide_null(pipe_name);
    let sd_guard = OwnedSecurityDescriptor::current_user_only();
    let sa = sd_guard.as_ref().map(|sd| SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd.0 .0,
        bInheritHandle: false.into(),
    });
    let mut open_mode = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
    if first_instance {
        open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
    }

    // SAFETY: Creates a local-only, current-user-DACL overlapped duplex named pipe instance.
    let handle = unsafe {
        CreateNamedPipeW(
            PCWSTR::from_raw(wide.as_ptr()),
            open_mode,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            4096,
            4096,
            0,
            sa.as_ref().map(|s| s as *const SECURITY_ATTRIBUTES),
        )
    };
    if handle == INVALID_HANDLE_VALUE || handle.0.is_null() {
        return Err(Win32Error::Ipc(format!(
            "CreateNamedPipeW('{pipe_name}') failed: {:?}",
            unsafe { GetLastError() }
        )));
    }
    Ok(handle)
}

/// Cancels an in-flight overlapped operation and synchronously waits for the kernel IRP
/// to retire so stack-allocated `OVERLAPPED` and I/O buffers are never freed while referenced.
#[cfg(windows)]
fn cancel_and_drain_overlapped(pipe: HANDLE, overlapped: &mut OVERLAPPED) {
    // SAFETY: `overlapped` was submitted on `pipe` with `ERROR_IO_PENDING`; `bWait = true`
    // guarantees the kernel completes or aborts the IRP before returning.
    unsafe {
        let _ = CancelIoEx(pipe, Some(overlapped));
        let mut transferred = 0u32;
        let _ = GetOverlappedResult(pipe, overlapped, &mut transferred, true);
    }
}

#[cfg(windows)]
fn ipc_server_loop(
    pipe_name: String,
    initial_pipe: HANDLE,
    shutdown_event: HANDLE,
    shutdown: Arc<AtomicBool>,
    tx: Sender<IpcOpenRequest>,
    waker: Option<WindowWaker>,
) {
    let Ok(io_event) = (unsafe { CreateEventW(None, true, false, PCWSTR::null()) }) else {
        let _ = unsafe { CloseHandle(initial_pipe) };
        return;
    };

    let mut pipe = initial_pipe;
    let server_pid = current_pid();

    loop {
        if shutdown.load(Ordering::Acquire) {
            break;
        }

        let _ = unsafe { ResetEvent(io_event) };
        let mut overlapped = OVERLAPPED {
            hEvent: io_event,
            ..Default::default()
        };

        let connected = match unsafe { ConnectNamedPipe(pipe, Some(&mut overlapped)) } {
            Ok(()) => true,
            Err(_) => {
                let err = unsafe { GetLastError() };
                if err == ERROR_PIPE_CONNECTED {
                    true
                } else if err == ERROR_IO_PENDING {
                    let handles = [io_event, shutdown_event];
                    let wait = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
                    if wait == WAIT_OBJECT_0 {
                        let mut transferred = 0u32;
                        unsafe { GetOverlappedResult(pipe, &overlapped, &mut transferred, true) }
                            .is_ok()
                    } else {
                        // Shutdown requested while awaiting client connection: retire kernel IRP before drop.
                        cancel_and_drain_overlapped(pipe, &mut overlapped);
                        break;
                    }
                } else {
                    false
                }
            }
        };

        if connected && !shutdown.load(Ordering::Acquire) {
            handle_connected_client(pipe, io_event, shutdown_event, server_pid, &tx, &waker);
            let _ = unsafe { DisconnectNamedPipe(pipe) };
        }

        if shutdown.load(Ordering::Acquire) {
            break;
        }

        // Reuse the same pipe handle after DisconnectNamedPipe (fast & zero-gap),
        // or recreate if pipe broke.
        if !connected {
            let _ = unsafe { CloseHandle(pipe) };
            match create_pipe_instance(&pipe_name, false) {
                Ok(new_pipe) => pipe = new_pipe,
                Err(_) => break,
            }
        }
    }

    let _ = unsafe { CloseHandle(pipe) };
    let _ = unsafe { CloseHandle(io_event) };
}

#[cfg(windows)]
fn handle_connected_client(
    pipe: HANDLE,
    io_event: HANDLE,
    shutdown_event: HANDLE,
    server_pid: u32,
    tx: &Sender<IpcOpenRequest>,
    waker: &Option<WindowWaker>,
) {
    let mut buf = [0u8; 4096];
    let Some(bytes_read) = read_overlapped(pipe, io_event, shutdown_event, &mut buf) else {
        return;
    };
    if bytes_read == 0 {
        return;
    }

    let text = String::from_utf8_lossy(&buf[..bytes_read]);
    let ok = match IpcOpenRequest::from_wire_json(&text) {
        Ok(req) => {
            let sent = tx.send(req).is_ok();
            if let Some(w) = waker {
                w.wake();
            }
            sent
        }
        Err(_) => false,
    };

    let ack = IpcResponse { ok, server_pid }.to_wire_json();
    let _ = write_overlapped(pipe, io_event, shutdown_event, ack.as_bytes());
    let _ = unsafe { FlushFileBuffers(pipe) };
}

#[cfg(windows)]
fn read_overlapped(
    pipe: HANDLE,
    io_event: HANDLE,
    shutdown_event: HANDLE,
    buf: &mut [u8],
) -> Option<usize> {
    let _ = unsafe { ResetEvent(io_event) };
    let mut overlapped = OVERLAPPED {
        hEvent: io_event,
        ..Default::default()
    };
    let mut read = 0u32;
    match unsafe { ReadFile(pipe, Some(buf), Some(&mut read), Some(&mut overlapped)) } {
        Ok(()) => Some(read as usize),
        Err(_) => {
            if unsafe { GetLastError() } == ERROR_IO_PENDING {
                let handles = [io_event, shutdown_event];
                let wait = unsafe { WaitForMultipleObjects(&handles, false, 1000) };
                if wait == WAIT_OBJECT_0 {
                    let mut transferred = 0u32;
                    if unsafe { GetOverlappedResult(pipe, &overlapped, &mut transferred, true) }
                        .is_ok()
                    {
                        return Some(transferred as usize);
                    }
                } else {
                    cancel_and_drain_overlapped(pipe, &mut overlapped);
                }
            }
            None
        }
    }
}

#[cfg(windows)]
fn write_overlapped(
    pipe: HANDLE,
    io_event: HANDLE,
    shutdown_event: HANDLE,
    data: &[u8],
) -> Option<usize> {
    let _ = unsafe { ResetEvent(io_event) };
    let mut overlapped = OVERLAPPED {
        hEvent: io_event,
        ..Default::default()
    };
    let mut written = 0u32;
    match unsafe { WriteFile(pipe, Some(data), Some(&mut written), Some(&mut overlapped)) } {
        Ok(()) => Some(written as usize),
        Err(_) => {
            if unsafe { GetLastError() } == ERROR_IO_PENDING {
                let handles = [io_event, shutdown_event];
                let wait = unsafe { WaitForMultipleObjects(&handles, false, 1000) };
                if wait == WAIT_OBJECT_0 {
                    let mut transferred = 0u32;
                    if unsafe { GetOverlappedResult(pipe, &overlapped, &mut transferred, true) }
                        .is_ok()
                    {
                        return Some(transferred as usize);
                    }
                } else {
                    cancel_and_drain_overlapped(pipe, &mut overlapped);
                }
            }
            None
        }
    }
}

// ---------------------------------------------------------------------------
// Minimal Zero-Dependency JSON String/Field Helpers
// ---------------------------------------------------------------------------

fn escape_json_str(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    for ch in input.chars() {
        match ch {
            '\\' => out.push_str(r"\\"),
            '"' => out.push_str(r#"\""#),
            '\n' => out.push_str(r"\n"),
            '\r' => out.push_str(r"\r"),
            '\t' => out.push_str(r"\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

fn find_json_value_start<'a>(json: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("\"{key}\":");
    let idx = json.find(&needle)?;
    Some(json[idx + needle.len()..].trim_start())
}

fn extract_json_string(json: &str, key: &str) -> Option<String> {
    let rest = find_json_value_start(json, key)?;
    let mut chars = rest.chars();
    if chars.next()? != '"' {
        return None;
    }
    let mut out = String::new();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                '\\' => out.push('\\'),
                '"' => out.push('"'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                'u' => {
                    let hex: String = chars.by_ref().take(4).collect();
                    if hex.len() == 4 {
                        if let Ok(code) = u32::from_str_radix(&hex, 16) {
                            if let Some(ch) = char::from_u32(code) {
                                out.push(ch);
                            }
                        }
                    }
                }
                other => out.push(other),
            },
            other => out.push(other),
        }
    }
    None
}

fn extract_json_bool(json: &str, key: &str) -> Option<bool> {
    let rest = find_json_value_start(json, key)?;
    if rest.starts_with("true") {
        Some(true)
    } else if rest.starts_with("false") {
        Some(false)
    } else {
        None
    }
}

fn extract_json_i64(json: &str, key: &str) -> Option<i64> {
    let rest = find_json_value_start(json, key)?;
    let end = rest
        .find(|c: char| !(c.is_ascii_digit() || c == '-'))
        .unwrap_or(rest.len());
    rest[..end].parse::<i64>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    #[test]
    fn ipc_wire_json_roundtrip_handles_windows_paths_and_quotes() {
        let req = IpcOpenRequest {
            path: PathBuf::from(r#"C:\Users\Alice\Pictures\my "best" photo\img_01.exr"#),
            window_mode: WindowMode::Reuse,
            trace_startup: true,
            client_pid: 4242,
            client_qpc_ticks: 987_654_321,
        };
        let wire = req.to_wire_json();
        let parsed = IpcOpenRequest::from_wire_json(&wire).expect("parse wire json");
        assert_eq!(parsed, req);
    }

    #[test]
    fn named_pipe_server_and_client_roundtrip() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let pipe = pipe_name_for_id(&format!("test-{}-{nanos}", std::process::id()));

        // No server yet -> client returns Ok(None) cleanly.
        let probe =
            IpcOpenRequest::new(PathBuf::from(r"C:\test\none.png"), WindowMode::Multi, false);
        assert_eq!(try_send_open_request(&pipe, &probe).expect("probe"), None);

        // Start Warm Standby server.
        let (tx, rx) = crossbeam_channel::unbounded();
        let mut server = IpcServer::start(pipe.clone(), tx, None).expect("start IPC server");

        // Send two back-to-back open requests over the named pipe.
        let req1 = IpcOpenRequest::new(
            PathBuf::from(r"C:\Photos\sunset_01.jpg"),
            WindowMode::Multi,
            true,
        );
        let req2 = IpcOpenRequest::new(
            PathBuf::from(r"C:\Photos\texture_bc7.dds"),
            WindowMode::Reuse,
            false,
        );

        let ack1 = try_send_open_request(&pipe, &req1)
            .expect("send req1")
            .expect("daemon accepted req1");
        assert!(ack1.ok);
        assert_eq!(ack1.server_pid, current_pid());

        let ack2 = try_send_open_request(&pipe, &req2)
            .expect("send req2")
            .expect("daemon accepted req2");
        assert!(ack2.ok);

        let got1 = rx.recv_timeout(Duration::from_secs(2)).expect("recv req1");
        let got2 = rx.recv_timeout(Duration::from_secs(2)).expect("recv req2");
        assert_eq!(got1, req1);
        assert_eq!(got2, req2);

        // Clean overlapped shutdown must return promptly.
        server.shutdown();
    }

    #[test]
    fn default_pipe_name_uses_per_user_prefix() {
        let name = default_pipe_name();
        assert!(name.starts_with(r"\\.\pipe\vitro-ipc-"));
        assert!(name.len() > r"\\.\pipe\vitro-ipc-".len());
        #[cfg(windows)]
        {
            assert!(
                current_user_sid_string().is_some(),
                "current_user_sid_string should resolve a valid Windows user SID"
            );
            assert!(
                OwnedSecurityDescriptor::current_user_only().is_some(),
                "current-user SDDL DACL should build cleanly"
            );
        }
    }

    #[test]
    fn first_pipe_instance_rejects_duplicate_and_overlapped_cancel_drains_cleanly() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let pipe = pipe_name_for_id(&format!("first-inst-{}-{nanos}", std::process::id()));

        let (tx1, _rx1) = crossbeam_channel::unbounded();
        let mut server1 = IpcServer::start(pipe.clone(), tx1, None).expect("start server1");

        // Second server on the same pipe name must fail due to FILE_FLAG_FIRST_PIPE_INSTANCE.
        let (tx2, _rx2) = crossbeam_channel::unbounded();
        assert!(
            IpcServer::start(pipe.clone(), tx2, None).is_err(),
            "second IpcServer on active pipe must be rejected"
        );

        // Rapid connect-and-silent-client shutdown exercises `read_overlapped` cancel + IRP drain.
        #[cfg(windows)]
        {
            let wide = str_to_wide_null(&pipe);
            let client = connect_client_pipe(&wide)
                .expect("connect silent client")
                .expect("server pipe should accept");
            // Give server thread a brief moment to enter `read_overlapped` before shutting down.
            std::thread::sleep(Duration::from_millis(20));
            server1.shutdown();
            let _ = unsafe { CloseHandle(client) };
        }
        #[cfg(not(windows))]
        {
            server1.shutdown();
        }

        // Rapid start/shutdown cycles exercise `ConnectNamedPipe` cancel + IRP drain repeatedly.
        for i in 0..4 {
            let p = pipe_name_for_id(&format!("cancel-{i}-{}-{nanos}", std::process::id()));
            let (tx, _rx) = crossbeam_channel::unbounded();
            let mut srv = IpcServer::start(p, tx, None).expect("start cancel test server");
            std::thread::sleep(Duration::from_millis(5));
            srv.shutdown();
        }
    }
}
