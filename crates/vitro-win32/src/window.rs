//! Frameless edge-to-edge Windows 11 Acrylic/Mica glass window, Per-Monitor DPI V2,
//! `WM_NCCALCSIZE` Aero Snap / maximized work-area handling, `WM_NCHITTEST` resize borders
//! & HUD hit-test delegation, fullscreen `WINDOWPLACEMENT` restoration, always-on-top pin,
//! message-only Warm Standby window (`HWND_MESSAGE`), and zero-CPU `MsgWaitForMultipleObjectsEx`.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::OnceLock;

use vitro_core::WindowBackdrop;

use crate::clipboard::read_hdrop_paths;
use crate::folder::str_to_wide_null;
use crate::{RawWindowHandle, Win32Error, WindowConfig, WindowsVersion, WM_APP_WAKE};

#[cfg(windows)]
use windows::core::{PCSTR, PCWSTR};
#[cfg(windows)]
use windows::Win32::Foundation::{
    BOOL, HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
#[cfg(windows)]
use windows::Win32::Graphics::Dwm::{
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMSBT_MAINWINDOW, DWMSBT_NONE,
    DWMSBT_TRANSIENTWINDOW, DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DWMWCP_ROUND, DWM_SYSTEMBACKDROP_TYPE,
    DWM_WINDOW_CORNER_PREFERENCE,
};
#[cfg(windows)]
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, ScreenToClient, ValidateRect, HBRUSH, MONITORINFO,
    MONITOR_DEFAULTTONEAREST,
};
#[cfg(windows)]
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
#[cfg(windows)]
use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
#[cfg(windows)]
use windows::Win32::System::Threading::INFINITE;
#[cfg(windows)]
use windows::Win32::UI::Controls::{MARGINS, WM_MOUSELEAVE};
#[cfg(windows)]
use windows::Win32::UI::HiDpi::{
    GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
#[cfg(windows)]
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
    VK_CONTROL, VK_F4, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};
#[cfg(windows)]
use windows::Win32::UI::Shell::{DragAcceptFiles, DragFinish, HDROP};
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect,
    GetWindowLongPtrW, GetWindowLongW, GetWindowPlacement, GetWindowRect, IsIconic, IsWindow,
    IsZoomed, LoadCursorW, LoadIconW, LoadImageW, MsgWaitForMultipleObjectsEx, PeekMessageW,
    PostMessageW, RegisterClassExW, SendMessageW, SetCursor, SetForegroundWindow,
    SetWindowLongPtrW, SetWindowLongW, SetWindowPlacement, SetWindowPos, SetWindowTextW,
    ShowWindow, TranslateMessage, CS_DBLCLKS, CS_HREDRAW, CS_VREDRAW, GWLP_USERDATA, GWL_STYLE,
    HCURSOR, HICON, HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCAPTION, HTCLIENT, HTCLOSE, HTLEFT,
    HTMAXBUTTON, HTMINBUTTON, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT, HWND_MESSAGE, HWND_NOTOPMOST,
    HWND_TOP, HWND_TOPMOST, IDC_ARROW, IDC_CROSS, IDC_HAND, IDC_SIZEALL, IDC_SIZEWE, IMAGE_ICON,
    LR_DEFAULTCOLOR, MINMAXINFO, MSG, MWMO_ALERTABLE, MWMO_INPUTAVAILABLE, NCCALCSIZE_PARAMS,
    PM_REMOVE, QS_ALLINPUT, SIZE_MAXIMIZED, SIZE_MINIMIZED, SIZE_RESTORED, SWP_FRAMECHANGED,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER, SW_HIDE, SW_MAXIMIZE,
    SW_MINIMIZE, SW_RESTORE, SW_SHOW, WHEEL_DELTA, WINDOWPLACEMENT, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_ACTIVATE, WM_CAPTURECHANGED, WM_CLOSE, WM_DESTROY, WM_DISPLAYCHANGE, WM_DPICHANGED,
    WM_DROPFILES, WM_ERASEBKGND, WM_GETMINMAXINFO, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDBLCLK,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDBLCLK, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCCALCSIZE, WM_NCCREATE, WM_NCDESTROY, WM_NCHITTEST,
    WM_NCLBUTTONDOWN, WM_PAINT, WM_QUIT, WM_RBUTTONDBLCLK, WM_RBUTTONDOWN, WM_RBUTTONUP,
    WM_SETCURSOR, WM_SIZE, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_XBUTTONDBLCLK, WM_XBUTTONDOWN,
    WM_XBUTTONUP, WNDCLASSEXW, WS_EX_APPWINDOW, WS_EX_NOREDIRECTIONBITMAP, WS_MAXIMIZEBOX,
    WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU, WS_THICKFRAME, WS_VISIBLE, XBUTTON1, XBUTTON2,
};

// ---------------------------------------------------------------------------
// Public Input, Hit-Test, Wait & Backdrop Types
// ---------------------------------------------------------------------------

/// Result reported after applying DWM backdrop attributes (reflects automatic Win10 fallback).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppliedBackdrop {
    Acrylic,
    Mica,
    Solid,
    /// Running on Windows 10 (build < 22621): `DWMWA_SYSTEMBACKDROP_TYPE` skipped cleanly.
    Win10Fallback,
}

/// Standard native cursor shapes for HUD buttons, pan dragging, sliders, and eyedropper probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CursorShape {
    #[default]
    Arrow,
    Hand,
    Move,
    ResizeHorizontal,
    Crosshair,
}

/// Interactive region returned by the host's custom `WM_NCHITTEST` callback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HitTestRegion {
    /// Normal client interaction (canvas pan/zoom, HUD buttons, sliders, inspector drawer).
    Client,
    /// Native draggable titlebar/caption area (enables Windows Aero Snap & Win+Arrow drag).
    Caption,
    /// Optional native minimize button hit-test.
    MinButton,
    /// Optional native maximize button hit-test (enables Win11 Snap Layouts hover!).
    MaxButton,
    /// Optional native close button hit-test.
    CloseButton,
}

/// Callback invoked during `WM_NCHITTEST` with client-space `(x, y)` coordinates in physical pixels.
pub type HitTestCallback = Box<dyn Fn(i32, i32) -> HitTestRegion>;

/// Keyboard modifier state captured on mouse and key events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Modifiers {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub win: bool,
}

/// Mouse button identifier including side Back/Forward (`XBUTTON1`/`XBUTTON2`) buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    Back,
    Forward,
}

/// Clean virtual-key mapping covering all Vitro shortcuts while retaining raw VK fallback.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VirtualKey {
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
    Space,
    Enter,
    Escape,
    Tab,
    Delete,
    Backspace,
    F1,
    F11,
    Plus,
    Minus,
    LeftBracket,
    RightBracket,
    Comma,
    Period,
    Slash,
    Digit(u8),
    Letter(char),
    Other(u16),
}

impl VirtualKey {
    /// Converts a Win32 `VK_*` virtual-key code into [`VirtualKey`].
    pub const fn from_vk(vk: u16) -> Self {
        match vk {
            0x25 => Self::Left,
            0x26 => Self::Up,
            0x27 => Self::Right,
            0x28 => Self::Down,
            0x24 => Self::Home,
            0x23 => Self::End,
            0x21 => Self::PageUp,
            0x22 => Self::PageDown,
            0x20 => Self::Space,
            0x0D => Self::Enter,
            0x1B => Self::Escape,
            0x09 => Self::Tab,
            0x2E => Self::Delete,
            0x08 => Self::Backspace,
            0x70 => Self::F1,
            0x7A => Self::F11,
            0xBB | 0x6B => Self::Plus,
            0xBD | 0x6D => Self::Minus,
            0xDB => Self::LeftBracket,
            0xDD => Self::RightBracket,
            0xBC => Self::Comma,
            0xBE => Self::Period,
            0xBF => Self::Slash,
            0x30..=0x39 => Self::Digit((vk - 0x30) as u8),
            0x60..=0x69 => Self::Digit((vk - 0x60) as u8),
            0x41..=0x5A => Self::Letter((vk as u8) as char),
            other => Self::Other(other),
        }
    }
}

/// Win32 window event dispatched to `vitro-app`.
#[derive(Debug, Clone)]
pub enum WindowEvent {
    Resized {
        width: u32,
        height: u32,
        dpi: u32,
        minimized: bool,
    },
    DpiChanged {
        dpi: u32,
        width: u32,
        height: u32,
    },
    DisplayChanged,
    MouseMove {
        x: f32,
        y: f32,
        modifiers: Modifiers,
    },
    MouseLeave,
    CaptureLost,
    MouseButton {
        button: MouseButton,
        pressed: bool,
        x: f32,
        y: f32,
        modifiers: Modifiers,
    },
    MouseDoubleClick {
        button: MouseButton,
        x: f32,
        y: f32,
        modifiers: Modifiers,
    },
    MouseWheel {
        /// Normalized scroll notches (`+1.0` = one standard notch up / zoom in).
        delta: f32,
        horizontal: bool,
        /// Cursor X in client physical pixels.
        x: f32,
        /// Cursor Y in client physical pixels.
        y: f32,
        modifiers: Modifiers,
    },
    Key {
        key: VirtualKey,
        pressed: bool,
        repeat: bool,
        modifiers: Modifiers,
    },
    FilesDropped(Vec<PathBuf>),
    FocusChanged(bool),
    PaintRequested,
    Wake,
    CloseRequested,
    Destroyed,
}

/// Outcome returned by [`wait_for_events`] (`MsgWaitForMultipleObjectsEx`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitOutcome {
    /// One or more Win32 messages are queued (input, resize, `WM_APP_WAKE`, etc.).
    Message,
    /// Kernel waitable object at `index` in `wait_handles` signaled (e.g., DXGI waitable object).
    HandleSignaled(usize),
    /// The requested timeout elapsed.
    Timeout,
}

/// Thread-safe handle used by background decode, folder, and IPC threads to wake the UI thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WindowWaker {
    handle: RawWindowHandle,
}

impl WindowWaker {
    pub const fn new(handle: RawWindowHandle) -> Self {
        Self { handle }
    }

    pub const fn raw_handle(self) -> RawWindowHandle {
        self.handle
    }

    /// Posts [`WM_APP_WAKE`] to the target window, immediately waking `MsgWaitForMultipleObjectsEx`.
    pub fn wake(&self) {
        post_wake_handle(self.handle);
    }
}

/// Posts [`WM_APP_WAKE`] to a [`RawWindowHandle`] from any thread.
pub fn post_wake_handle(handle: RawWindowHandle) {
    #[cfg(windows)]
    {
        if handle.0 != 0 {
            let hwnd = HWND(handle.0 as *mut c_void);
            // SAFETY: `PostMessageW` is thread-safe for valid or stale handles (returns error if closed).
            let _ = unsafe { PostMessageW(hwnd, WM_APP_WAKE, WPARAM(0), LPARAM(0)) };
        }
    }
    #[cfg(not(windows))]
    {
        let _ = handle;
    }
}

// ---------------------------------------------------------------------------
// OS Version Detection (`RtlGetVersion`) & DPI Awareness
// ---------------------------------------------------------------------------

/// Detects the true Windows version directly via `ntdll!RtlGetVersion` (immune to compat shims).
pub fn detect_windows_version() -> WindowsVersion {
    static CACHED: OnceLock<WindowsVersion> = OnceLock::new();
    *CACHED.get_or_init(query_rtl_get_version)
}

#[cfg(windows)]
fn query_rtl_get_version() -> WindowsVersion {
    type RtlGetVersionFn = unsafe extern "system" fn(*mut OSVERSIONINFOW) -> i32;

    let ntdll_wide = str_to_wide_null("ntdll.dll");
    // SAFETY: `ntdll.dll` is permanently loaded in every Win32 process.
    let module = unsafe { GetModuleHandleW(PCWSTR::from_raw(ntdll_wide.as_ptr())) };
    if let Ok(hmod) = module {
        let proc =
            unsafe { GetProcAddress(hmod, PCSTR::from_raw(c"RtlGetVersion".as_ptr().cast())) };
        if let Some(func) = proc {
            // SAFETY: `RtlGetVersion` matches `RtlGetVersionFn` ABI on all Windows versions.
            let rtl_get_version: RtlGetVersionFn = unsafe { std::mem::transmute(func) };
            let mut info = OSVERSIONINFOW {
                dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32,
                ..Default::default()
            };
            if unsafe { rtl_get_version(&mut info) } == 0 {
                return WindowsVersion {
                    major: info.dwMajorVersion,
                    minor: info.dwMinorVersion,
                    build: info.dwBuildNumber,
                };
            }
        }
    }
    WindowsVersion {
        major: 10,
        minor: 0,
        build: 19041,
    }
}

#[cfg(not(windows))]
fn query_rtl_get_version() -> WindowsVersion {
    WindowsVersion {
        major: 10,
        minor: 0,
        build: 22621,
    }
}

/// Enables Per-Monitor DPI Awareness V2 for the current process (idempotent alongside app manifest).
pub fn enable_per_monitor_dpi_v2() {
    #[cfg(windows)]
    {
        // SAFETY: Safe to call once or repeatedly; Windows returns FALSE if already set by manifest.
        let _ =
            unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    }
}

/// Scales a logical 96-DPI pixel count into physical pixels for `dpi`.
#[inline]
pub fn scale_for_dpi(px_at_96: i32, dpi: u32) -> i32 {
    ((px_at_96 as f32) * (dpi.max(96) as f32) / 96.0).round() as i32
}

// ---------------------------------------------------------------------------
// Event-Driven Idle Blocking (`MsgWaitForMultipleObjectsEx`)
// ---------------------------------------------------------------------------

/// Sleeps the UI thread at **0% CPU** until a Win32 message arrives, one of `wait_handles`
/// (such as a DXGI frame-latency waitable handle) becomes signaled, or `timeout_ms` elapses.
pub fn wait_for_events(
    wait_handles: &[isize],
    timeout_ms: Option<u32>,
) -> Result<WaitOutcome, Win32Error> {
    #[cfg(windows)]
    {
        let timeout = timeout_ms.unwrap_or(INFINITE);
        let handles: Vec<HANDLE> = wait_handles
            .iter()
            .copied()
            .filter(|&h| h != 0)
            .map(|h| HANDLE(h as *mut c_void))
            .collect();

        let count = handles.len() as u32;
        let ptr = if handles.is_empty() {
            None
        } else {
            Some(handles.as_slice())
        };

        // SAFETY: All non-zero handles passed by caller are valid kernel waitable handles.
        let res = unsafe {
            MsgWaitForMultipleObjectsEx(
                ptr,
                timeout,
                QS_ALLINPUT,
                MWMO_INPUTAVAILABLE | MWMO_ALERTABLE,
            )
        }
        .0;

        const WAIT_OBJECT_0_U32: u32 = 0;
        const WAIT_TIMEOUT_U32: u32 = 258;
        const WAIT_FAILED_U32: u32 = 0xFFFF_FFFF;

        if res == WAIT_FAILED_U32 {
            Err(Win32Error::Api(
                "MsgWaitForMultipleObjectsEx returned WAIT_FAILED".into(),
            ))
        } else if res == WAIT_TIMEOUT_U32 {
            Ok(WaitOutcome::Timeout)
        } else if res == WAIT_OBJECT_0_U32 + count {
            Ok(WaitOutcome::Message)
        } else if res < count {
            Ok(WaitOutcome::HandleSignaled(res as usize))
        } else {
            Ok(WaitOutcome::Message)
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (wait_handles, timeout_ms);
        Ok(WaitOutcome::Timeout)
    }
}

// ---------------------------------------------------------------------------
// Main Frameless Glass Window (`VitroWindow`)
// ---------------------------------------------------------------------------

const MAIN_WINDOW_CLASS: &str = "VitroMainWindowClass";
const MESSAGE_WINDOW_CLASS: &str = "VitroMessageWindowClass";

/// Callback invoked synchronously during `WM_SIZE` for seamless live rendering while dragging edges.
pub type LiveResizeCallback = Box<dyn FnMut(u32, u32, u32)>;

struct WindowInner {
    events: RefCell<Vec<WindowEvent>>,
    dpi: Cell<u32>,
    fullscreen: Cell<bool>,
    always_on_top: Cell<bool>,
    backdrop: Cell<WindowBackdrop>,
    tracking_mouse: Cell<bool>,
    cursor_shape: Cell<CursorShape>,
    cursor_hidden: Cell<bool>,
    hit_test: RefCell<Option<HitTestCallback>>,
    live_resize: RefCell<Option<LiveResizeCallback>>,
    #[cfg(windows)]
    saved_placement: Cell<WINDOWPLACEMENT>,
    saved_style: Cell<i32>,
}

impl WindowInner {
    fn new(backdrop: WindowBackdrop) -> Self {
        Self {
            events: RefCell::new(Vec::with_capacity(32)),
            dpi: Cell::new(96),
            fullscreen: Cell::new(false),
            always_on_top: Cell::new(false),
            backdrop: Cell::new(backdrop),
            tracking_mouse: Cell::new(false),
            cursor_shape: Cell::new(CursorShape::Arrow),
            cursor_hidden: Cell::new(false),
            hit_test: RefCell::new(None),
            live_resize: RefCell::new(None),
            #[cfg(windows)]
            saved_placement: Cell::new(WINDOWPLACEMENT {
                length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
                ..Default::default()
            }),
            saved_style: Cell::new(0),
        }
    }

    #[inline]
    fn push_event(&self, ev: WindowEvent) {
        self.events.borrow_mut().push(ev);
    }
}

/// Native Win32 frameless edge-to-edge glass window for Vitro.
pub struct VitroWindow {
    #[cfg(windows)]
    hwnd: HWND,
    inner: *mut WindowInner,
    applied_backdrop: AppliedBackdrop,
    windows_version: WindowsVersion,
}

impl VitroWindow {
    /// Creates the frameless Win32 window.
    ///
    /// When `config.initially_hidden` is `true` (default), `WS_VISIBLE` is omitted so
    /// `vitro-app` can finish Phase 0 `Present()` + `DComp::Commit()` before calling
    /// [`Self::show`] for a guaranteed zero-white-flash startup.
    pub fn create(config: WindowConfig) -> Result<Self, Win32Error> {
        let _span = vitro_trace::span("win32", "create_window");
        enable_per_monitor_dpi_v2();
        let version = detect_windows_version();

        #[cfg(windows)]
        {
            register_main_window_class()?;

            let inner = Box::into_raw(Box::new(WindowInner::new(config.backdrop)));

            let class_wide = str_to_wide_null(MAIN_WINDOW_CLASS);
            let title_wide = str_to_wide_null(&config.title);
            let hinstance: HINSTANCE = unsafe { GetModuleHandleW(PCWSTR::null()) }
                .map(HINSTANCE::from)
                .unwrap_or_default();

            let mut style = WS_POPUP | WS_THICKFRAME | WS_MINIMIZEBOX | WS_MAXIMIZEBOX | WS_SYSMENU;
            if !config.initially_hidden {
                style |= WS_VISIBLE;
            }
            let ex_style = WS_EX_APPWINDOW | WS_EX_NOREDIRECTIONBITMAP;

            // Center window on primary monitor work area by default.
            let (x, y, w, h) = compute_centered_rect(config.width as i32, config.height as i32);

            // SAFETY: `inner` remains valid until `VitroWindow::drop` destroys the window.
            let hwnd = match unsafe {
                CreateWindowExW(
                    ex_style,
                    PCWSTR::from_raw(class_wide.as_ptr()),
                    PCWSTR::from_raw(title_wide.as_ptr()),
                    style,
                    x,
                    y,
                    w,
                    h,
                    None,
                    None,
                    hinstance,
                    Some(inner.cast()),
                )
            } {
                Ok(hwnd) => hwnd,
                Err(e) => {
                    // Clean up heap allocation if window creation failed.
                    unsafe { drop(Box::from_raw(inner)) };
                    return Err(Win32Error::Api(format!("CreateWindowExW failed: {e}")));
                }
            };

            // Query actual monitor DPI for this window.
            let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
            unsafe { (*inner).dpi.set(dpi) };

            // Enable Explorer drag-and-drop (`WM_DROPFILES`).
            unsafe { DragAcceptFiles(hwnd, true) };

            // Apply Windows 11 Acrylic/Mica glass + dark mode + rounded corners (clean Win10 fallback).
            let applied_backdrop = apply_dwm_attributes(hwnd, config.backdrop, version, false);

            // Trigger `WM_NCCALCSIZE` once so the client area spans 100% of the window frame.
            let _ = unsafe {
                SetWindowPos(
                    hwnd,
                    None,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                )
            };

            Ok(Self {
                hwnd,
                inner,
                applied_backdrop,
                windows_version: version,
            })
        }
        #[cfg(not(windows))]
        {
            let _ = config;
            Err(Win32Error::Api("Win32 windowing requires Windows".into()))
        }
    }

    /// Returns the raw `HWND` wrapped as `Send`-safe [`RawWindowHandle`] for `vitro-gfx`.
    #[inline]
    pub fn raw_handle(&self) -> RawWindowHandle {
        #[cfg(windows)]
        {
            RawWindowHandle(self.hwnd.0 as isize)
        }
        #[cfg(not(windows))]
        {
            RawWindowHandle(0)
        }
    }

    /// Returns a `Clone + Send + Sync` waker that posts [`WM_APP_WAKE`] to this window.
    #[inline]
    pub fn waker(&self) -> WindowWaker {
        WindowWaker::new(self.raw_handle())
    }

    /// Returns the detected OS version (`RtlGetVersion`).
    #[inline]
    pub const fn windows_version(&self) -> WindowsVersion {
        self.windows_version
    }

    /// Returns the active DWM backdrop mode (including whether Win10 fallback was used).
    #[inline]
    pub const fn applied_backdrop(&self) -> AppliedBackdrop {
        self.applied_backdrop
    }

    /// Installs a custom `WM_NCHITTEST` callback for glass HUD pills and canvas drag-to-move.
    pub fn set_hit_test_callback(&self, cb: HitTestCallback) {
        // SAFETY: `self.inner` is alive for the entire lifetime of `self`.
        unsafe {
            *(*self.inner).hit_test.borrow_mut() = Some(cb);
        }
    }

    /// Installs a synchronous `WM_SIZE` callback so window resizing continuously redraws live.
    pub fn set_live_resize_callback(&self, cb: LiveResizeCallback) {
        unsafe {
            *(*self.inner).live_resize.borrow_mut() = Some(cb);
        }
    }

    /// Clears the live resize callback before dropping owned state.
    pub fn clear_live_resize_callback(&self) {
        unsafe {
            *(*self.inner).live_resize.borrow_mut() = None;
        }
    }

    /// Returns the total physical pixel resolution `(width, height)` of the monitor hosting this window.
    pub fn monitor_resolution(&self) -> (u32, u32) {
        #[cfg(windows)]
        unsafe {
            let monitor = MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(monitor, &mut info).as_bool() {
                let w = (info.rcMonitor.right - info.rcMonitor.left).max(640) as u32;
                let h = (info.rcMonitor.bottom - info.rcMonitor.top).max(480) as u32;
                return (w, h);
            }
        }
        (1920, 1080)
    }

    /// Reveals the window cleanly (intended to be called ONLY after first `Present()` + `DComp::Commit()`).
    pub fn show(&self) {
        #[cfg(windows)]
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_SHOW);
            let _ = SetForegroundWindow(self.hwnd);
        }
    }

    /// Hides the window without destroying it (used in Warm Standby reuse mode).
    pub fn hide(&self) {
        #[cfg(windows)]
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    /// Minimizes the window to the taskbar.
    pub fn minimize(&self) {
        #[cfg(windows)]
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_MINIMIZE);
        }
    }

    /// Toggles maximized / restored window state.
    pub fn toggle_maximize(&self) {
        #[cfg(windows)]
        unsafe {
            if IsZoomed(self.hwnd).as_bool() {
                let _ = ShowWindow(self.hwnd, SW_RESTORE);
            } else {
                let _ = ShowWindow(self.hwnd, SW_MAXIMIZE);
            }
        }
    }

    /// Returns `true` if the window is currently maximized.
    pub fn is_maximized(&self) -> bool {
        #[cfg(windows)]
        {
            unsafe { IsZoomed(self.hwnd).as_bool() }
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    /// Returns `true` if the window is currently minimized.
    pub fn is_minimized(&self) -> bool {
        #[cfg(windows)]
        {
            unsafe { IsIconic(self.hwnd).as_bool() }
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    /// Sets the active native cursor shape displayed over client regions (HUD buttons, sliders, pan).
    pub fn set_cursor(&self, shape: CursorShape) {
        let inner = unsafe { &*self.inner };
        if inner.cursor_shape.get() != shape {
            inner.cursor_shape.set(shape);
            if !inner.cursor_hidden.get() {
                #[cfg(windows)]
                unsafe {
                    apply_cursor_shape(shape);
                }
            }
        }
    }

    /// Hides or restores the mouse cursor inside client areas (used for fullscreen auto-hide).
    pub fn set_cursor_hidden(&self, hidden: bool) {
        let inner = unsafe { &*self.inner };
        if inner.cursor_hidden.get() == hidden {
            return;
        }
        inner.cursor_hidden.set(hidden);
        #[cfg(windows)]
        unsafe {
            if hidden {
                SetCursor(HCURSOR::default());
            } else {
                apply_cursor_shape(inner.cursor_shape.get());
            }
        }
    }

    /// Initiates a native Windows OS window drag (enabling Aero Snap & multi-monitor snapping)
    /// from a client-area mouse-down event.
    pub fn start_system_move(&self) {
        #[cfg(windows)]
        unsafe {
            let _ = ReleaseCapture();
            let _ = SendMessageW(
                self.hwnd,
                WM_NCLBUTTONDOWN,
                WPARAM(HTCAPTION as usize),
                LPARAM(0),
            );
        }
    }

    /// Updates the OS window title (shown in Alt-Tab and taskbar hover preview).
    pub fn set_title(&self, title: &str) {
        #[cfg(windows)]
        {
            let wide = str_to_wide_null(title);
            let _ = unsafe { SetWindowTextW(self.hwnd, PCWSTR::from_raw(wide.as_ptr())) };
        }
        #[cfg(not(windows))]
        {
            let _ = title;
        }
    }

    /// Updates the Windows 11 DWM backdrop material (`Acrylic`, `Mica`, or `Solid`) at runtime.
    pub fn set_backdrop(&mut self, backdrop: WindowBackdrop) -> AppliedBackdrop {
        unsafe { (*self.inner).backdrop.set(backdrop) };
        #[cfg(windows)]
        {
            let square = self.is_fullscreen() || self.is_maximized();
            self.applied_backdrop =
                apply_dwm_attributes(self.hwnd, backdrop, self.windows_version, square);
        }
        self.applied_backdrop
    }

    /// Pins or unpins the window as always-on-top (`HWND_TOPMOST` / `HWND_NOTOPMOST`).
    pub fn set_always_on_top(&self, pinned: bool) {
        unsafe { (*self.inner).always_on_top.set(pinned) };
        #[cfg(windows)]
        unsafe {
            let insert_after = if pinned { HWND_TOPMOST } else { HWND_NOTOPMOST };
            let _ = SetWindowPos(
                self.hwnd,
                insert_after,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }

    pub fn is_always_on_top(&self) -> bool {
        unsafe { (*self.inner).always_on_top.get() }
    }

    pub fn is_fullscreen(&self) -> bool {
        unsafe { (*self.inner).fullscreen.get() }
    }

    /// Enters or exits borderless fullscreen (`F11`), preserving and restoring exact
    /// [`WINDOWPLACEMENT`] and window style across monitor DPI/taskbar configurations.
    pub fn set_fullscreen(&self, enable: bool) {
        let inner = unsafe { &*self.inner };
        if inner.fullscreen.get() == enable {
            return;
        }

        #[cfg(windows)]
        unsafe {
            if enable {
                let mut placement = WINDOWPLACEMENT {
                    length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
                    ..Default::default()
                };
                if GetWindowPlacement(self.hwnd, &mut placement).is_ok() {
                    inner.saved_placement.set(placement);
                }
                let style = GetWindowLongW(self.hwnd, GWL_STYLE);
                inner.saved_style.set(style);
                inner.fullscreen.set(true);

                // Remove thick resize frame so fullscreen spans the entire monitor edge-to-edge.
                let fs_style = style & !(WS_THICKFRAME.0 as i32);
                SetWindowLongW(self.hwnd, GWL_STYLE, fs_style);

                set_corner_preference(self.hwnd, self.windows_version, true);

                let mi = monitor_info_for_window(self.hwnd);
                let rc = mi.rcMonitor;
                let z_order = if inner.always_on_top.get() {
                    HWND_TOPMOST
                } else {
                    HWND_TOP
                };
                let _ = SetWindowPos(
                    self.hwnd,
                    z_order,
                    rc.left,
                    rc.top,
                    rc.right - rc.left,
                    rc.bottom - rc.top,
                    SWP_NOOWNERZORDER | SWP_FRAMECHANGED,
                );
            } else {
                inner.fullscreen.set(false);
                let saved_style = inner.saved_style.get();
                if saved_style != 0 {
                    SetWindowLongW(self.hwnd, GWL_STYLE, saved_style);
                }
                let placement = inner.saved_placement.get();
                if placement.length == std::mem::size_of::<WINDOWPLACEMENT>() as u32 {
                    let _ = SetWindowPlacement(self.hwnd, &placement);
                }
                let square = IsZoomed(self.hwnd).as_bool();
                set_corner_preference(self.hwnd, self.windows_version, square);

                let z_order = if inner.always_on_top.get() {
                    HWND_TOPMOST
                } else {
                    HWND_NOTOPMOST
                };
                let _ = SetWindowPos(
                    self.hwnd,
                    z_order,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOOWNERZORDER | SWP_FRAMECHANGED,
                );
            }
        }
    }

    /// Returns current physical client area `(width, height)`.
    pub fn client_size(&self) -> (u32, u32) {
        #[cfg(windows)]
        {
            let mut rc = RECT::default();
            if unsafe { GetClientRect(self.hwnd, &mut rc) }.is_ok() {
                return (
                    (rc.right - rc.left).max(0) as u32,
                    (rc.bottom - rc.top).max(0) as u32,
                );
            }
        }
        (0, 0)
    }

    /// Returns the window's current DPI (`96` = 100%, `144` = 150%, `192` = 200%).
    pub fn dpi(&self) -> u32 {
        unsafe { (*self.inner).dpi.get() }
    }

    /// Drains all pending Win32 messages non-blockingly and appends decoded [`WindowEvent`]s to `out`.
    /// Drains all pending Win32 messages into `out` while invoking `on_resize` synchronously
    /// inside `WM_SIZE` so modal window-edge resizing renders continuously and fluidly.
    pub fn poll_events_with_resize(
        &self,
        out: &mut Vec<WindowEvent>,
        on_resize: &mut dyn FnMut(u32, u32, u32),
    ) -> bool {
        // SAFETY: Scoped pointer to `on_resize` is installed ONLY for the duration of this
        // single-threaded synchronous `poll_events` call and cleared unconditionally by `Drop`.
        let cb_static: LiveResizeCallback = unsafe {
            let erased: *mut (dyn FnMut(u32, u32, u32) + '_) = on_resize;
            let static_ptr: *mut (dyn FnMut(u32, u32, u32) + 'static) = std::mem::transmute(erased);
            Box::new(move |w, h, dpi| {
                (*static_ptr)(w, h, dpi);
            })
        };
        self.set_live_resize_callback(cb_static);
        struct ClearGuard<'a>(&'a VitroWindow);
        impl Drop for ClearGuard<'_> {
            fn drop(&mut self) {
                self.0.clear_live_resize_callback();
            }
        }
        let _guard = ClearGuard(self);
        self.poll_events(out)
    }

    /// Returns `false` if `WM_QUIT` was received.
    pub fn poll_events(&self, out: &mut Vec<WindowEvent>) -> bool {
        #[cfg(windows)]
        {
            let mut msg = MSG::default();
            // SAFETY: Standard thread-local Win32 non-blocking message pump.
            while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                if msg.message == WM_QUIT {
                    let mut queued = unsafe { (*self.inner).events.borrow_mut() };
                    out.append(&mut queued);
                    return false;
                }
                unsafe {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }

        let mut queued = unsafe { (*self.inner).events.borrow_mut() };
        out.append(&mut queued);
        true
    }
}

impl Drop for VitroWindow {
    fn drop(&mut self) {
        #[cfg(windows)]
        unsafe {
            if !self.hwnd.0.is_null() && IsWindow(self.hwnd).as_bool() {
                // Hide before DestroyWindow so DirectComposition teardown never flashes a raw frame.
                let _ = ShowWindow(self.hwnd, SW_HIDE);
                let _ = DestroyWindow(self.hwnd);
            }
        }
        if !self.inner.is_null() {
            // SAFETY: `WM_NCDESTROY` cleared `GWLP_USERDATA` before `DestroyWindow` returned,
            // so `self.inner` has exclusive ownership here.
            unsafe {
                drop(Box::from_raw(self.inner));
            }
            self.inner = std::ptr::null_mut();
        }
    }
}

// ---------------------------------------------------------------------------
// Minimal Message-Only Window (`HWND_MESSAGE`) for Warm Standby Daemon
// ---------------------------------------------------------------------------

/// Ultra-lightweight `HWND_MESSAGE` window used by Warm Standby mode (`--daemon`)
/// so the background process can block at 0% CPU in [`wait_for_events`] and wake
/// immediately on [`WM_APP_WAKE`] from [`crate::ipc::IpcServer`].
pub struct MessageWindow {
    #[cfg(windows)]
    hwnd: HWND,
}

impl MessageWindow {
    pub fn create() -> Result<Self, Win32Error> {
        #[cfg(windows)]
        {
            register_message_window_class()?;
            let class_wide = str_to_wide_null(MESSAGE_WINDOW_CLASS);
            let hinstance: HINSTANCE = unsafe { GetModuleHandleW(PCWSTR::null()) }
                .map(HINSTANCE::from)
                .unwrap_or_default();

            let hwnd = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    PCWSTR::from_raw(class_wide.as_ptr()),
                    PCWSTR::null(),
                    WINDOW_STYLE(0),
                    0,
                    0,
                    0,
                    0,
                    HWND_MESSAGE,
                    None,
                    hinstance,
                    None,
                )
            }
            .map_err(|e| Win32Error::Api(format!("CreateWindowExW(HWND_MESSAGE) failed: {e}")))?;

            Ok(Self { hwnd })
        }
        #[cfg(not(windows))]
        {
            Err(Win32Error::Api("HWND_MESSAGE requires Windows".into()))
        }
    }

    #[inline]
    pub fn raw_handle(&self) -> RawWindowHandle {
        #[cfg(windows)]
        {
            RawWindowHandle(self.hwnd.0 as isize)
        }
        #[cfg(not(windows))]
        {
            RawWindowHandle(0)
        }
    }

    #[inline]
    pub fn waker(&self) -> WindowWaker {
        WindowWaker::new(self.raw_handle())
    }

    /// Pumps queued messages on this thread; returns `(keep_running, wake_received)`.
    pub fn poll_wake(&self) -> (bool, bool) {
        let mut woke = false;
        #[cfg(windows)]
        {
            let mut msg = MSG::default();
            while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                if msg.message == WM_QUIT {
                    return (false, woke);
                }
                if msg.message == WM_APP_WAKE {
                    woke = true;
                }
                unsafe {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }
        (true, woke)
    }
}

impl Drop for MessageWindow {
    fn drop(&mut self) {
        #[cfg(windows)]
        unsafe {
            if !self.hwnd.0.is_null() && IsWindow(self.hwnd).as_bool() {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Win32 Class Registration, DWM Helpers & Window Procedure
// ---------------------------------------------------------------------------

#[cfg(windows)]
fn register_main_window_class() -> Result<(), Win32Error> {
    static REGISTERED: OnceLock<Result<(), String>> = OnceLock::new();
    let res = REGISTERED.get_or_init(|| {
        let class_wide = str_to_wide_null(MAIN_WINDOW_CLASS);
        let hinstance: HINSTANCE = unsafe { GetModuleHandleW(PCWSTR::null()) }
            .map(HINSTANCE::from)
            .unwrap_or_default();
        let cursor = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default();
        // Load embedded Vitro app icon (RT_GROUP_ICON ID 1, MAKEINTRESOURCEW(1)) for Alt-Tab & Taskbar.
        let icon_res = PCWSTR(std::ptr::without_provenance::<u16>(1));
        let icon_big = unsafe { LoadIconW(hinstance, icon_res) }.unwrap_or_default();
        let icon_small = unsafe {
            LoadImageW(hinstance, icon_res, IMAGE_ICON, 16, 16, LR_DEFAULTCOLOR)
                .map(|h| HICON(h.0))
                .unwrap_or(icon_big)
        };

        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
            lpfnWndProc: Some(main_wnd_proc),
            hInstance: hinstance,
            hIcon: icon_big,
            hIconSm: icon_small,
            hCursor: cursor,
            hbrBackground: HBRUSH::default(), // Null brush prevents GDI white flash
            lpszClassName: PCWSTR::from_raw(class_wide.as_ptr()),
            ..Default::default()
        };

        let atom = unsafe { RegisterClassExW(&wc) };
        if atom == 0 {
            Err("RegisterClassExW(VitroMainWindowClass) returned 0".into())
        } else {
            Ok(())
        }
    });
    res.clone().map_err(Win32Error::Api)
}

#[cfg(windows)]
unsafe extern "system" fn message_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

#[cfg(windows)]
fn register_message_window_class() -> Result<(), Win32Error> {
    static REGISTERED: OnceLock<Result<(), String>> = OnceLock::new();
    let res = REGISTERED.get_or_init(|| {
        let class_wide = str_to_wide_null(MESSAGE_WINDOW_CLASS);
        let hinstance: HINSTANCE = unsafe { GetModuleHandleW(PCWSTR::null()) }
            .map(HINSTANCE::from)
            .unwrap_or_default();

        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(message_wnd_proc),
            hInstance: hinstance,
            lpszClassName: PCWSTR::from_raw(class_wide.as_ptr()),
            ..Default::default()
        };

        let atom = unsafe { RegisterClassExW(&wc) };
        if atom == 0 {
            Err("RegisterClassExW(VitroMessageWindowClass) returned 0".into())
        } else {
            Ok(())
        }
    });
    res.clone().map_err(Win32Error::Api)
}

#[cfg(windows)]
fn compute_centered_rect(width: i32, height: i32) -> (i32, i32, i32, i32) {
    let w = width.max(320);
    let h = height.max(240);
    let monitor = unsafe { MonitorFromWindow(HWND::default(), MONITOR_DEFAULTTONEAREST) };
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(monitor, &mut mi) }.as_bool() {
        let work = mi.rcWork;
        let work_w = (work.right - work.left).max(320);
        let work_h = (work.bottom - work.top).max(240);
        let clamped_w = w.min(work_w);
        let clamped_h = h.min(work_h);
        let x = work.left + (work_w - clamped_w) / 2;
        let y = work.top + (work_h - clamped_h) / 2;
        return (x, y, clamped_w, clamped_h);
    }
    (120, 80, w, h)
}

#[cfg(windows)]
fn monitor_info_for_window(hwnd: HWND) -> MONITORINFO {
    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let _ = unsafe { GetMonitorInfoW(monitor, &mut mi) };
    mi
}

#[cfg(windows)]
fn set_corner_preference(hwnd: HWND, version: WindowsVersion, square: bool) {
    if !version.supports_rounded_corners() {
        return;
    }
    let pref: DWM_WINDOW_CORNER_PREFERENCE = if square {
        DWMWCP_DONOTROUND
    } else {
        DWMWCP_ROUND
    };
    let _ = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&pref as *const DWM_WINDOW_CORNER_PREFERENCE).cast(),
            std::mem::size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        )
    };
}

#[cfg(windows)]
fn apply_dwm_attributes(
    hwnd: HWND,
    backdrop: WindowBackdrop,
    version: WindowsVersion,
    square_corners: bool,
) -> AppliedBackdrop {
    // Extend DWM glass sheet over the entire client area for premultiplied DirectComposition alpha.
    let margins = MARGINS {
        cxLeftWidth: -1,
        cxRightWidth: -1,
        cyTopHeight: -1,
        cyBottomHeight: -1,
    };
    let _ = unsafe { DwmExtendFrameIntoClientArea(hwnd, &margins) };

    // Immersive dark mode (Windows 10 20H1+ & Windows 11).
    let dark = BOOL(1);
    let _ = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&dark as *const BOOL).cast(),
            std::mem::size_of::<BOOL>() as u32,
        )
    };

    // Windows 11 rounded corners (build >= 22000).
    set_corner_preference(hwnd, version, square_corners);

    // Disable Windows 11's fixed-height accent-colored caption strip (`DWMWA_CAPTION_COLOR = DWMWA_COLOR_NONE`)
    // so resizing or scaling Vitro's custom top bar never exposes a misaligned teal/blue OS titlebar band.
    if version.is_windows_11() {
        const DWMWA_BORDER_COLOR: windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE =
            windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE(34);
        const DWMWA_CAPTION_COLOR: windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE =
            windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE(35);
        const DWMWA_COLOR_NONE: u32 = 0xFFFF_FFFE;
        const DARK_BORDER_BGR: u32 = 0x0026_2422;
        let _ = unsafe {
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_CAPTION_COLOR,
                (&DWMWA_COLOR_NONE as *const u32).cast(),
                std::mem::size_of::<u32>() as u32,
            )
        };
        let _ = unsafe {
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_BORDER_COLOR,
                (&DARK_BORDER_BGR as *const u32).cast(),
                std::mem::size_of::<u32>() as u32,
            )
        };
    }

    // Windows 11 22H2+ native system backdrop (Acrylic / Mica / None).
    if !version.supports_system_backdrop() {
        return AppliedBackdrop::Win10Fallback;
    }

    let (sb_type, applied): (DWM_SYSTEMBACKDROP_TYPE, AppliedBackdrop) = match backdrop {
        WindowBackdrop::Acrylic => (DWMSBT_TRANSIENTWINDOW, AppliedBackdrop::Acrylic),
        WindowBackdrop::Mica => (DWMSBT_MAINWINDOW, AppliedBackdrop::Mica),
        WindowBackdrop::Solid => (DWMSBT_NONE, AppliedBackdrop::Solid),
    };

    let res = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            (&sb_type as *const DWM_SYSTEMBACKDROP_TYPE).cast(),
            std::mem::size_of::<DWM_SYSTEMBACKDROP_TYPE>() as u32,
        )
    };
    if res.is_ok() {
        applied
    } else {
        AppliedBackdrop::Win10Fallback
    }
}

#[cfg(windows)]
#[inline]
fn current_modifiers() -> Modifiers {
    // SAFETY: `GetKeyState` reads synchronous thread keyboard state.
    unsafe {
        Modifiers {
            ctrl: (GetKeyState(i32::from(VK_CONTROL.0)) as u16 & 0x8000) != 0,
            shift: (GetKeyState(i32::from(VK_SHIFT.0)) as u16 & 0x8000) != 0,
            alt: (GetKeyState(i32::from(VK_MENU.0)) as u16 & 0x8000) != 0,
            win: ((GetKeyState(i32::from(VK_LWIN.0)) | GetKeyState(i32::from(VK_RWIN.0))) as u16
                & 0x8000)
                != 0,
        }
    }
}

#[cfg(windows)]
#[inline]
fn lparam_xy(lparam: LPARAM) -> (i32, i32) {
    let x = (lparam.0 & 0xFFFF) as i16 as i32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
    (x, y)
}

#[cfg(windows)]
unsafe fn apply_cursor_shape(shape: CursorShape) {
    let id = match shape {
        CursorShape::Arrow => IDC_ARROW,
        CursorShape::Hand => IDC_HAND,
        CursorShape::Move => IDC_SIZEALL,
        CursorShape::ResizeHorizontal => IDC_SIZEWE,
        CursorShape::Crosshair => IDC_CROSS,
    };
    if let Ok(hcur) = LoadCursorW(None, id) {
        SetCursor(hcur);
    }
}

#[cfg(windows)]
unsafe extern "system" fn main_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lparam.0 as *const windows::Win32::UI::WindowsAndMessaging::CREATESTRUCTW);
        if !cs.lpCreateParams.is_null() {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        }
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const WindowInner;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let inner = &*ptr;

    match msg {
        WM_ERASEBKGND => LRESULT(1),

        WM_NCCALCSIZE => {
            if wparam.0 != 0 {
                let params = &mut *(lparam.0 as *mut NCCALCSIZE_PARAMS);
                if !inner.fullscreen.get() && IsZoomed(hwnd).as_bool() {
                    let mi = monitor_info_for_window(hwnd);
                    if mi.rcWork.right > mi.rcWork.left && mi.rcWork.bottom > mi.rcWork.top {
                        params.rgrc[0] = mi.rcWork;
                    }
                }
            }
            LRESULT(0)
        }

        WM_GETMINMAXINFO => {
            let mmi = &mut *(lparam.0 as *mut MINMAXINFO);
            let dpi = inner.dpi.get();
            mmi.ptMinTrackSize.x = scale_for_dpi(320, dpi);
            mmi.ptMinTrackSize.y = scale_for_dpi(240, dpi);
            if !inner.fullscreen.get() {
                let mi = monitor_info_for_window(hwnd);
                if mi.rcWork.right > mi.rcWork.left && mi.rcWork.bottom > mi.rcWork.top {
                    mmi.ptMaxPosition.x = mi.rcWork.left - mi.rcMonitor.left;
                    mmi.ptMaxPosition.y = mi.rcWork.top - mi.rcMonitor.top;
                    mmi.ptMaxSize.x = mi.rcWork.right - mi.rcWork.left;
                    mmi.ptMaxSize.y = mi.rcWork.bottom - mi.rcWork.top;
                }
            }
            LRESULT(0)
        }

        WM_NCHITTEST => {
            if inner.fullscreen.get() {
                return LRESULT(HTCLIENT as isize);
            }
            let (sx, sy) = lparam_xy(lparam);
            let mut win_rc = RECT::default();
            let maximized = IsZoomed(hwnd).as_bool();
            let dpi = inner.dpi.get();

            if !maximized && GetWindowRect(hwnd, &mut win_rc).is_ok() {
                let border = scale_for_dpi(6, dpi).max(4);
                let left = sx < win_rc.left + border;
                let right = sx >= win_rc.right - border;
                let top = sy < win_rc.top + border;
                let bottom = sy >= win_rc.bottom - border;

                let edge = match (left, right, top, bottom) {
                    (true, _, true, _) => Some(HTTOPLEFT),
                    (_, true, true, _) => Some(HTTOPRIGHT),
                    (true, _, _, true) => Some(HTBOTTOMLEFT),
                    (_, true, _, true) => Some(HTBOTTOMRIGHT),
                    (true, _, _, _) => Some(HTLEFT),
                    (_, true, _, _) => Some(HTRIGHT),
                    (_, _, true, _) => Some(HTTOP),
                    (_, _, _, true) => Some(HTBOTTOM),
                    _ => None,
                };
                if let Some(ht) = edge {
                    return LRESULT(ht as isize);
                }
            }

            let mut client_pt = POINT { x: sx, y: sy };
            let _ = ScreenToClient(hwnd, &mut client_pt);

            let region = if let Ok(cb_ref) = inner.hit_test.try_borrow() {
                if let Some(cb) = cb_ref.as_ref() {
                    cb(client_pt.x, client_pt.y)
                } else if client_pt.y >= 0 && client_pt.y < scale_for_dpi(36, dpi) {
                    HitTestRegion::Caption
                } else {
                    HitTestRegion::Client
                }
            } else {
                HitTestRegion::Client
            };

            let code = match region {
                HitTestRegion::Client => HTCLIENT,
                HitTestRegion::Caption => HTCAPTION,
                HitTestRegion::MinButton => HTMINBUTTON,
                HitTestRegion::MaxButton => HTMAXBUTTON,
                HitTestRegion::CloseButton => HTCLOSE,
            };
            LRESULT(code as isize)
        }

        WM_SIZE => {
            let width = (lparam.0 & 0xFFFF) as u32;
            let height = ((lparam.0 >> 16) & 0xFFFF) as u32;
            let kind = wparam.0 as u32;
            let minimized = kind == SIZE_MINIMIZED;

            if kind == SIZE_MAXIMIZED {
                set_corner_preference(hwnd, detect_windows_version(), true);
            } else if kind == SIZE_RESTORED && !inner.fullscreen.get() {
                set_corner_preference(hwnd, detect_windows_version(), false);
            }

            let dpi = inner.dpi.get();
            if !minimized && width > 0 && height > 0 {
                if let Ok(mut cb_opt) = inner.live_resize.try_borrow_mut() {
                    if let Some(cb) = cb_opt.as_mut() {
                        cb(width, height, dpi);
                    }
                }
            }

            inner.push_event(WindowEvent::Resized {
                width,
                height,
                dpi,
                minimized,
            });
            LRESULT(0)
        }

        WM_DPICHANGED => {
            let new_dpi = ((wparam.0 & 0xFFFF) as u32).max(96);
            inner.dpi.set(new_dpi);
            let suggested = &*(lparam.0 as *const RECT);
            let _ = SetWindowPos(
                hwnd,
                None,
                suggested.left,
                suggested.top,
                suggested.right - suggested.left,
                suggested.bottom - suggested.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            inner.push_event(WindowEvent::DpiChanged {
                dpi: new_dpi,
                width: (rc.right - rc.left).max(0) as u32,
                height: (rc.bottom - rc.top).max(0) as u32,
            });
            LRESULT(0)
        }

        WM_DISPLAYCHANGE => {
            inner.push_event(WindowEvent::DisplayChanged);
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }

        WM_MOUSEMOVE => {
            if !inner.tracking_mouse.get() {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                if TrackMouseEvent(&mut tme).is_ok() {
                    inner.tracking_mouse.set(true);
                }
            }
            let (x, y) = lparam_xy(lparam);
            inner.push_event(WindowEvent::MouseMove {
                x: x as f32,
                y: y as f32,
                modifiers: current_modifiers(),
            });
            LRESULT(0)
        }

        WM_MOUSELEAVE => {
            inner.tracking_mouse.set(false);
            inner.push_event(WindowEvent::MouseLeave);
            LRESULT(0)
        }

        WM_LBUTTONDOWN => {
            SetCapture(hwnd);
            let (x, y) = lparam_xy(lparam);
            inner.push_event(WindowEvent::MouseButton {
                button: MouseButton::Left,
                pressed: true,
                x: x as f32,
                y: y as f32,
                modifiers: current_modifiers(),
            });
            LRESULT(0)
        }

        WM_LBUTTONUP => {
            let _ = ReleaseCapture();
            let (x, y) = lparam_xy(lparam);
            inner.push_event(WindowEvent::MouseButton {
                button: MouseButton::Left,
                pressed: false,
                x: x as f32,
                y: y as f32,
                modifiers: current_modifiers(),
            });
            LRESULT(0)
        }

        WM_CAPTURECHANGED => {
            // Release any active drag cleanly if capture was stolen by another window.
            inner.push_event(WindowEvent::CaptureLost);
            LRESULT(0)
        }

        WM_SETCURSOR => {
            let hit = (lparam.0 & 0xFFFF) as u16 as u32;
            if hit == HTCLIENT {
                if inner.cursor_hidden.get() {
                    SetCursor(HCURSOR::default());
                } else {
                    apply_cursor_shape(inner.cursor_shape.get());
                }
                return LRESULT(1);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }

        WM_RBUTTONDOWN | WM_RBUTTONUP => {
            let (x, y) = lparam_xy(lparam);
            inner.push_event(WindowEvent::MouseButton {
                button: MouseButton::Right,
                pressed: msg == WM_RBUTTONDOWN,
                x: x as f32,
                y: y as f32,
                modifiers: current_modifiers(),
            });
            LRESULT(0)
        }

        WM_MBUTTONDOWN | WM_MBUTTONUP => {
            let (x, y) = lparam_xy(lparam);
            inner.push_event(WindowEvent::MouseButton {
                button: MouseButton::Middle,
                pressed: msg == WM_MBUTTONDOWN,
                x: x as f32,
                y: y as f32,
                modifiers: current_modifiers(),
            });
            LRESULT(0)
        }

        WM_XBUTTONDOWN | WM_XBUTTONDBLCLK | WM_XBUTTONUP => {
            let xbtn = ((wparam.0 >> 16) & 0xFFFF) as u16;
            let button = if xbtn == XBUTTON1 {
                Some(MouseButton::Back)
            } else if xbtn == XBUTTON2 {
                Some(MouseButton::Forward)
            } else {
                None
            };
            if let Some(button) = button {
                let (x, y) = lparam_xy(lparam);
                inner.push_event(WindowEvent::MouseButton {
                    button,
                    pressed: msg == WM_XBUTTONDOWN || msg == WM_XBUTTONDBLCLK,
                    x: x as f32,
                    y: y as f32,
                    modifiers: current_modifiers(),
                });
            }
            LRESULT(1)
        }

        WM_LBUTTONDBLCLK | WM_RBUTTONDBLCLK | WM_MBUTTONDBLCLK => {
            let button = match msg {
                WM_LBUTTONDBLCLK => MouseButton::Left,
                WM_RBUTTONDBLCLK => MouseButton::Right,
                _ => MouseButton::Middle,
            };
            let (x, y) = lparam_xy(lparam);
            inner.push_event(WindowEvent::MouseDoubleClick {
                button,
                x: x as f32,
                y: y as f32,
                modifiers: current_modifiers(),
            });
            LRESULT(0)
        }

        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
            let raw_delta = ((wparam.0 >> 16) & 0xFFFF) as i16;
            let delta = (raw_delta as f32) / (WHEEL_DELTA as f32);
            let (sx, sy) = lparam_xy(lparam);
            let mut pt = POINT { x: sx, y: sy };
            let _ = ScreenToClient(hwnd, &mut pt);
            inner.push_event(WindowEvent::MouseWheel {
                delta,
                horizontal: msg == WM_MOUSEHWHEEL,
                x: pt.x as f32,
                y: pt.y as f32,
                modifiers: current_modifiers(),
            });
            LRESULT(0)
        }

        WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP => {
            let vk = wparam.0 as u16;
            let pressed = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
            let repeat = (lparam.0 & (1 << 30)) != 0;
            let modifiers = current_modifiers();

            // Preserve standard Windows Alt+F4 close behavior.
            if msg == WM_SYSKEYDOWN && vk == VK_F4.0 && modifiers.alt {
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }

            inner.push_event(WindowEvent::Key {
                key: VirtualKey::from_vk(vk),
                pressed,
                repeat,
                modifiers,
            });
            LRESULT(0)
        }

        WM_DROPFILES => {
            let hdrop = HDROP(wparam.0 as *mut c_void);
            let paths = read_hdrop_paths(hdrop);
            DragFinish(hdrop);
            if !paths.is_empty() {
                inner.push_event(WindowEvent::FilesDropped(paths));
            }
            LRESULT(0)
        }

        WM_ACTIVATE => {
            let active = (wparam.0 & 0xFFFF) != 0;
            inner.push_event(WindowEvent::FocusChanged(active));
            LRESULT(0)
        }

        WM_PAINT => {
            let _ = ValidateRect(hwnd, None);
            inner.push_event(WindowEvent::PaintRequested);
            LRESULT(0)
        }

        WM_APP_WAKE => {
            inner.push_event(WindowEvent::Wake);
            LRESULT(0)
        }

        WM_CLOSE => {
            inner.push_event(WindowEvent::CloseRequested);
            LRESULT(0)
        }

        WM_DESTROY => {
            inner.push_event(WindowEvent::Destroyed);
            LRESULT(0)
        }

        WM_NCDESTROY => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }

        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rtl_get_version_detects_real_windows_version() {
        let ver = detect_windows_version();
        assert!(ver.major >= 10, "expected Windows 10+, got {ver:?}");
        assert!(ver.build >= 10240, "unexpected build: {ver:?}");
    }

    #[test]
    fn hidden_frameless_window_creates_wakes_and_cleans_up_cleanly() {
        let win = VitroWindow::create(WindowConfig {
            title: "Vitro Unit Test Window".into(),
            width: 800,
            height: 600,
            backdrop: WindowBackdrop::Acrylic,
            initially_hidden: true,
        })
        .expect("create hidden frameless window");

        assert_ne!(win.raw_handle().0, 0);
        let (w, h) = win.client_size();
        assert!(w > 0 && h > 0, "expected non-zero client size, got {w}x{h}");
        assert!(win.dpi() >= 96);

        // Post wake event and verify MsgWaitForMultipleObjectsEx wakes immediately.
        win.waker().wake();
        let outcome = wait_for_events(&[], Some(500)).expect("wait_for_events");
        assert_eq!(outcome, WaitOutcome::Message);

        let mut events = Vec::new();
        assert!(win.poll_events(&mut events));
        assert!(
            events.iter().any(|e| matches!(e, WindowEvent::Wake)),
            "expected WindowEvent::Wake in {events:?}"
        );

        // Test pin toggle and title update without showing window.
        win.set_always_on_top(true);
        assert!(win.is_always_on_top());
        win.set_always_on_top(false);
        assert!(!win.is_always_on_top());
        win.set_title("Vitro Updated");
    }

    #[test]
    fn message_only_window_for_warm_standby_wakes_cleanly() {
        let msg_win = MessageWindow::create().expect("create HWND_MESSAGE");
        assert_ne!(msg_win.raw_handle().0, 0);

        msg_win.waker().wake();
        let outcome = wait_for_events(&[], Some(500)).expect("wait");
        assert_eq!(outcome, WaitOutcome::Message);

        let (running, woke) = msg_win.poll_wake();
        assert!(running);
        assert!(woke);
    }

    #[test]
    fn wait_for_events_wakes_on_kernel_waitable_handle() {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::{CreateEventW, SetEvent};

        let ev = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.expect("create event");
        unsafe { SetEvent(ev) }.expect("signal event");

        let outcome = wait_for_events(&[ev.0 as isize], Some(500)).expect("wait_for_events");
        let _ = unsafe { CloseHandle(ev) };
        assert_eq!(outcome, WaitOutcome::HandleSignaled(0));
    }

    #[test]
    fn virtual_key_mapping_covers_vitro_shortcuts() {
        assert_eq!(VirtualKey::from_vk(0x25), VirtualKey::Left);
        assert_eq!(VirtualKey::from_vk(0x27), VirtualKey::Right);
        assert_eq!(VirtualKey::from_vk(0x7A), VirtualKey::F11);
        assert_eq!(VirtualKey::from_vk(0x31), VirtualKey::Digit(1));
        assert_eq!(VirtualKey::from_vk(0x49), VirtualKey::Letter('I'));
        assert_eq!(VirtualKey::from_vk(0xDB), VirtualKey::LeftBracket);
        assert_eq!(VirtualKey::from_vk(0xDD), VirtualKey::RightBracket);
    }

    #[test]
    fn rapid_xbutton_and_left_double_clicks_are_never_dropped() {
        let win = VitroWindow::create(WindowConfig {
            title: "Vitro DoubleClick Test".into(),
            width: 640,
            height: 480,
            backdrop: WindowBackdrop::Solid,
            initially_hidden: true,
        })
        .expect("create hidden window");

        let hwnd = HWND(win.raw_handle().0 as *mut c_void);
        unsafe {
            let _ = PostMessageW(
                hwnd,
                WM_XBUTTONDBLCLK,
                WPARAM((XBUTTON2 as usize) << 16),
                LPARAM(0),
            );
            let _ = PostMessageW(
                hwnd,
                WM_XBUTTONDBLCLK,
                WPARAM((XBUTTON1 as usize) << 16),
                LPARAM(0),
            );
            let _ = PostMessageW(hwnd, WM_LBUTTONDBLCLK, WPARAM(0), LPARAM(0));
        }

        let mut events = Vec::new();
        assert!(win.poll_events(&mut events));
        assert!(
            events.iter().any(|e| matches!(
                e,
                WindowEvent::MouseButton {
                    button: MouseButton::Forward,
                    pressed: true,
                    ..
                }
            )),
            "WM_XBUTTONDBLCLK(XBUTTON2) must emit Forward press"
        );
        assert!(
            events.iter().any(|e| matches!(
                e,
                WindowEvent::MouseButton {
                    button: MouseButton::Back,
                    pressed: true,
                    ..
                }
            )),
            "WM_XBUTTONDBLCLK(XBUTTON1) must emit Back press"
        );
        assert!(
            events.iter().any(|e| matches!(
                e,
                WindowEvent::MouseDoubleClick {
                    button: MouseButton::Left,
                    ..
                }
            )),
            "WM_LBUTTONDBLCLK must emit MouseDoubleClick(Left)"
        );
    }
}
