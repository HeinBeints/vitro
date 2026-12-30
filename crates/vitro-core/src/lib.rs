//! `vitro-core`: Pure platform-independent state machine and cross-crate contracts for Vitro.

pub mod camera;
pub mod config;
pub mod gallery;
pub mod hud;
pub mod image;
pub mod inspector;
pub mod messages;
pub mod undo;

// Clean crate-root re-exports for downstream crates (`vitro-decode`, `vitro-win32`, `vitro-gfx`, `vitro-app`).
pub use camera::{CameraTransform, SpringCamera, Viewport, ZoomMode};
pub use config::{
    ConfigError, CullActionMode, CullSlot, Keybindings, PanMode, UiTheme, VitroConfig,
    WindowBackdrop, WindowMode,
};
pub use gallery::{DecodePriority, FolderState};
pub use hud::{AlphaBackdrop, HudState, ToastKind, ToastMessage, UpdateStatus};
pub use image::{
    f16_to_f32, is_supported_extension, AnimationFrame, AnimationFrames, ColorPrimaries,
    ColorSpaceInfo, DecodedImage, ExifSummary, ImageSourceFormat, MipLevel, PixelFormat,
    TransferFunction, SUPPORTED_EXTENSIONS,
};
pub use inspector::{ChannelMode, HistogramData, InspectorState, PixelSample, ToneMapMode};
pub use messages::{ActiveImageMeta, AppCommand, AppEvent, AppState, FilmstripThumb};
pub use undo::{FileAction, UndoCommand, UndoStack};
