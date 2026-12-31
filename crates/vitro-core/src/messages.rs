//! Cross-crate command/event message contracts connecting `vitro-win32`,
//! `vitro-decode`, `vitro-gfx`, and `vitro-app`, plus unified `AppState`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use crate::camera::{SpringCamera, Viewport};
use crate::config::{CullActionMode, PanMode, UiTheme, VitroConfig};
use crate::gallery::{DecodePriority, FolderState};
use crate::hud::{HudState, UpdateStatus};
use crate::image::{DecodedImage, ExifSummary, ImageSourceFormat, PixelFormat};
use crate::inspector::{HistogramData, InspectorState};
use crate::undo::{FileAction, UndoCommand, UndoStack};

/// Lightweight RGBA8 thumbnail cached for the bottom Filmstrip bar.
#[derive(Debug, Clone)]
pub struct FilmstripThumb {
    pub width: u32,
    pub height: u32,
    pub rgba8: Vec<u8>,
}

/// Commands emitted by the UI / core state machine to background workers and Win32/GFX subsystems.
#[derive(Debug, Clone)]
pub enum AppCommand {
    /// Request decoding an image file on the decode worker pool.
    DecodeFile {
        path: PathBuf,
        generation: u64,
        priority: DecodePriority,
        load_exif: bool,
    },
    /// Decode raw image bytes (e.g. from clipboard PNG/DIB paste).
    DecodeBytes {
        bytes: Vec<u8>,
        source_name: String,
        generation: u64,
    },
    /// Inform the decode pool to drop in-flight work older than `min_generation`.
    CancelStaleDecodes { min_generation: u64 },
    /// Enumerate sibling images in `active_file`'s directory using Explorer natural sort.
    ScanFolder { active_file: PathBuf },
    /// Lazily parse EXIF metadata once Phase 2 Inspector is triggered.
    LoadExif { path: PathBuf, generation: u64 },
    /// Trigger GPU compute histogram (`CS_Histogram.hlsl`) for the active texture.
    ComputeHistogram { generation: u64 },
    /// Silently send file to Windows Recycle Bin (`IFileOperation`).
    DeleteToRecycleBin { path: PathBuf, folder_index: usize },
    /// Move or copy file into a 1-key quick-cull destination folder.
    CullFile {
        source: PathBuf,
        dest_dir: PathBuf,
        mode: CullActionMode,
        slot: u8,
        folder_index: usize,
    },
    /// Execute a popped undo operation on the file-op worker thread.
    ExecuteUndo { command: UndoCommand },
    /// Copy current decoded image to Windows clipboard (`CF_DIBV5` + `PNG`).
    CopyImageToClipboard,
    /// Copy plain UTF-16 text (file path or `#RRGGBBAA` pixel probe) to clipboard.
    CopyTextToClipboard { text: String, toast: String },
    /// Read image from Windows clipboard (`Ctrl+V`).
    PasteImageFromClipboard,
    /// Rotate the active uncompressed image 90° clockwise in memory (view-only, does not modify disk).
    RotateActiveImageCw90,
    /// Rotate the active uncompressed image 90° counter-clockwise in memory (view-only).
    RotateActiveImageCcw90,
    /// Rotate the active uncompressed image 180° in memory (view-only).
    RotateActiveImage180,
    /// Flip the active uncompressed image horizontally in memory (view-only).
    FlipActiveImageHorizontal,
    /// Flip the active uncompressed image vertically in memory (view-only).
    FlipActiveImageVertical,
    /// Open Windows File Explorer with the active image file selected.
    ShowInFolder,
    /// Set the active image file as the Windows desktop wallpaper.
    SetAsDesktopWallpaper,
    /// Toggle Warm Standby IPC listener live and persist to `vitro.toml`.
    SetWarmStandby(bool),
    /// Switch UI theme (`Discord` | `Onyx`) live and persist to `vitro.toml`.
    SetUiTheme(UiTheme),
    /// Switch camera panning mode (`Fluid` | `Stiff` | `Free`) live and persist to `vitro.toml`.
    SetPanMode(PanMode),
    /// Open the Vitro GitHub repository page in the user's default browser.
    OpenGitHubRepo,
    /// Check GitHub Releases in the background for a newer Vitro version.
    CheckForUpdates { silent: bool },
    /// Download and install the available release update, then restart Vitro.
    InstallUpdate {
        version: String,
        download_url: String,
    },
    /// Request background RGBA8 thumbnails for visible filmstrip items.
    RequestThumbnails { paths: Vec<PathBuf> },
    /// Launch Windows Print Pictures wizard for the active image file.
    PrintActiveFile,
    /// Copy the active image file as `CF_HDROP` for instant pasting/sharing into any app.
    ShareActiveFile,
    /// Open native Windows Save As dialog (copy original or export PNG/JPEG/WebP).
    SaveOrExportActiveImage,
    /// Start watching the active image's parent directory for live hot-reload edits.
    WatchFile { path: PathBuf },
    /// Toggle Win32 `HWND_TOPMOST`.
    SetAlwaysOnTop(bool),
    /// Toggle borderless fullscreen mode.
    SetFullscreen(bool),
    /// Clear the active GPU texture from VRAM (e.g. when the last image in a folder is deleted).
    ClearImage,
    /// Request immediate repaint on the UI render thread.
    RequestRedraw,
    /// Close the active viewer window cleanly.
    CloseWindow,
}

/// Asynchronous events delivered back to `vitro-app` from `vitro-decode`, `vitro-win32`, and `vitro-gfx`.
#[derive(Debug, Clone)]
pub enum AppEvent {
    /// Image decode completed on worker pool (zero-copy shared across cache & controller).
    ImageDecoded {
        generation: u64,
        image: Arc<DecodedImage>,
    },
    /// Decode failed for a given generation.
    DecodeFailed {
        generation: u64,
        path: Option<PathBuf>,
        error: String,
    },
    /// Explorer-sorted sibling folder listing ready (Phase 1).
    FolderScanned {
        entries: Vec<PathBuf>,
        active_index: Option<usize>,
    },
    /// Lazy EXIF metadata parsed for active image.
    ExifLoaded { generation: u64, exif: ExifSummary },
    /// GPU `CS_Histogram.hlsl` 256-bin results ready.
    HistogramComputed {
        generation: u64,
        histogram: Box<HistogramData>,
    },
    /// Recycle Bin delete or 1-key cull completed; record on undo stack.
    FileOpCompleted { action: FileAction, message: String },
    /// `Ctrl+Z` undo succeeded.
    UndoCompleted {
        restored_path: Option<PathBuf>,
        folder_index: Option<usize>,
        message: String,
    },
    /// Filesystem or clipboard operation failed.
    FileOpFailed { message: String },
    /// Image pasted from Windows clipboard (`Ctrl+V`) decoded to RGBA8.
    ClipboardImageReady {
        width: u32,
        height: u32,
        rgba8: Vec<u8>,
    },
    /// Warm-standby named-pipe IPC request to open a file path.
    IpcOpenFile { path: PathBuf },
    /// Active image file was modified on disk (live hot-reload; preserves camera pan/zoom).
    FileModified { path: PathBuf },
    /// Output monitor HDR capability changed (`WM_DISPLAYCHANGE` / startup).
    DisplayHdrChanged {
        is_hdr: bool,
        max_luminance_nits: f32,
    },
    /// Window client surface resized or DPI changed.
    WindowResized { width: u32, height: u32, dpi: u32 },
    /// Background GitHub Releases update check or download progressed.
    UpdateStatusChanged { status: UpdateStatus, silent: bool },
    /// Background filmstrip thumbnail finished decoding & downsampling.
    ThumbnailReady {
        path: PathBuf,
        thumb: Arc<FilmstripThumb>,
    },
}

/// Lightweight summary of the currently displayed image retained in `AppState`.
#[derive(Debug, Clone)]
pub struct ActiveImageMeta {
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    pub container: ImageSourceFormat,
    pub mip_count: u32,
    pub is_hdr: bool,
    pub has_alpha: bool,
    pub file_size_bytes: u64,
    pub source_path: Option<PathBuf>,
    pub color_space_description: String,
    pub is_animated: bool,
    pub frame_count: usize,
    pub exif: Option<ExifSummary>,
}

impl ActiveImageMeta {
    pub fn from_decoded(img: &DecodedImage) -> Self {
        let frame_count = img.animation.as_ref().map(|a| a.frame_count()).unwrap_or(1);
        Self {
            width: img.width,
            height: img.height,
            format: img.format,
            container: img.container,
            mip_count: img.mip_count(),
            is_hdr: img.format.is_hdr() || img.color_space.is_hdr,
            has_alpha: img.has_alpha,
            file_size_bytes: img.file_size_bytes,
            source_path: img.source_path.clone(),
            color_space_description: img.color_space.description.clone(),
            is_animated: frame_count > 1,
            frame_count,
            exif: img.exif.clone(),
        }
    }
}

/// Top-level pure-Rust viewer state coordinating camera, inspector, HUD, gallery, undo, and config.
#[derive(Debug, Clone)]
pub struct AppState {
    pub config: VitroConfig,
    pub viewport: Viewport,
    pub dpi: u32,
    /// Total physical pixel resolution of the monitor hosting this window (for monitor-relative UI scaling).
    pub monitor_width: u32,
    pub monitor_height: u32,
    pub monitor_is_hdr: bool,
    pub camera: SpringCamera,
    pub inspector: InspectorState,
    pub hud: HudState,
    pub folder: FolderState,
    pub undo: UndoStack,
    pub active_image: Option<ActiveImageMeta>,
    /// Cached small RGBA8 thumbnails keyed by file path for the toggleable bottom Filmstrip.
    pub filmstrip_thumbs: HashMap<PathBuf, Arc<FilmstripThumb>>,
}

impl AppState {
    pub fn new(config: VitroConfig, viewport: Viewport, dpi: u32) -> Self {
        let hud = HudState::new(config.default_alpha_backdrop, config.hud_auto_hide_sec);
        let mut camera = SpringCamera::default();
        camera.set_pan_mode(config.pan_mode, viewport);
        Self {
            config,
            viewport,
            dpi: dpi.max(96),
            monitor_width: 1920,
            monitor_height: 1080,
            monitor_is_hdr: false,
            camera,
            inspector: InspectorState::new(),
            hud,
            folder: FolderState::new(),
            undo: UndoStack::default(),
            active_image: None,
            filmstrip_thumbs: HashMap::new(),
        }
    }

    /// Applies a newly decoded image to state (snapping fit camera cleanly, resetting animation,
    /// and auto-opening the lazy Option 2 Inspector for `.dds`/`.exr`/`.hdr`/`.ktx2`/`.tga` if configured).
    pub fn on_image_loaded(&mut self, img: &DecodedImage, snap_camera: bool) {
        let meta = ActiveImageMeta::from_decoded(img);
        self.camera
            .set_image_size(img.width, img.height, self.viewport, snap_camera);
        self.inspector
            .configure_for_image(meta.mip_count, meta.is_hdr, self.monitor_is_hdr);
        if self.config.auto_open_inspector_for_pro_formats && meta.container.is_inspector_format() {
            self.inspector.open_drawer();
        }
        self.hud.reset_animation();
        self.active_image = Some(meta);
    }

    /// Advances all smooth springs and HUD transitions by `dt_sec`.
    /// Returns `true` if another frame should be rendered, or `false` when the app can sleep
    /// at **0% CPU / 0% GPU**.
    pub fn tick(&mut self, dt_sec: f32) -> bool {
        let cam_active = self.camera.tick(dt_sec, self.viewport);
        let insp_active = self.inspector.tick(dt_sec);
        let hud_active = self.hud.tick(dt_sec);
        let anim_playing = self
            .active_image
            .as_ref()
            .is_some_and(|m| m.is_animated && !self.hud.playback_paused);

        cam_active || insp_active || hud_active || anim_playing
    }
}
