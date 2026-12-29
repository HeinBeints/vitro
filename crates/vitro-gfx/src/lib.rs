//! Direct3D 11 + DirectComposition + Direct2D/DirectWrite rendering engine,
//! Dual-Kawase frosted glass HUD, and lazy Phase 2 GPU Inspector compute/pixel passes.

use thiserror::Error;
use vitro_core::{AppState, DecodedImage, HistogramData};

pub mod shaders;

#[cfg(windows)]
pub mod d2d_overlay;
#[cfg(windows)]
pub mod device;
#[cfg(windows)]
pub mod glass_hud;
#[cfg(windows)]
pub mod histogram;
#[cfg(windows)]
pub mod image_pass;
#[cfg(windows)]
pub mod inspector_pass;
#[cfg(windows)]
pub mod renderer;
#[cfg(windows)]
pub mod swapchain;

#[cfg(windows)]
pub use glass_hud::{HudControl, HudHit, HudLayout, HudRegion, RectF};
#[cfg(windows)]
pub use renderer::D3D11Renderer;

#[derive(Debug, Error)]
pub enum GfxError {
    #[error("D3D11 / DXGI initialization failed: {0}")]
    DeviceInit(String),
    #[error("DirectComposition setup failed: {0}")]
    DirectComposition(String),
    #[error("shader compilation or load failed: {0}")]
    Shader(String),
    #[error("texture upload failed: {0}")]
    TextureUpload(String),
    #[error("device lost (DXGI_ERROR_DEVICE_REMOVED / RESET)")]
    DeviceLost,
    #[error("rendering error: {0}")]
    Render(String),
}

/// GPU adapter selection for runtime and headless CI WARP visual regression tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RendererBackend {
    /// Hardware D3D11 adapter with automatic WARP fallback if no hardware GPU exists.
    Hardware,
    /// Headless software D3D11 WARP renderer (`D3D_DRIVER_TYPE_WARP`) for deterministic CI tests.
    WarpOffscreen,
}

/// Output display color capabilities queried from `IDXGIOutput6::GetDesc1()`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DisplayColorCaps {
    pub is_hdr: bool,
    pub max_luminance_nits: f32,
    pub min_luminance_nits: f32,
}

impl Default for DisplayColorCaps {
    fn default() -> Self {
        Self {
            is_hdr: false,
            max_luminance_nits: 80.0,
            min_luminance_nits: 0.0,
        }
    }
}

/// Configuration passed when creating the Phase 0 D3D11 + DirectComposition renderer.
#[derive(Debug, Clone, Copy)]
pub struct RendererConfig {
    pub hwnd: isize,
    pub width: u32,
    pub height: u32,
    pub dpi: u32,
    pub backend: RendererBackend,
    pub prefer_hdr_scrgb: bool,
}

/// Renderer contract enforcing Vitro's 3-Phase lazy GPU initialization pipeline:
/// - Phase 0 (`init`): D3D11 device + DComp swapchain + core `image_quad` shader only.
/// - Phase 1 (`init_phase1_hud`): Direct2D/DirectWrite + Dual-Kawase glass HUD passes.
/// - Phase 2 (`ensure_phase2_inspector`): `PSMainInspector` + `CSHistogram` (0ms until invoked).
pub trait VitroRenderer {
    /// Hydrates Phase 1 frosted glass HUD and Direct2D/DirectWrite text overlay after first pixel.
    fn init_phase1_hud(&mut self) -> Result<(), GfxError>;

    /// Lazily initializes Phase 2 Inspector shaders and compute buffers (`0 ms` until first call).
    fn ensure_phase2_inspector(&mut self) -> Result<(), GfxError>;

    /// Uploads a decoded RGBA8 / RGBA16F / BC1–BC7 mip chain straight to an `ID3D11Texture2D`.
    fn upload_image(&mut self, image: &DecodedImage) -> Result<(), GfxError>;

    /// Drops the currently uploaded VRAM image so subsequent frames render a blank glass canvas
    /// (e.g., when the last image in a folder is deleted).
    fn clear_image(&mut self);

    /// Arms a one-shot `Present(0, 0)` + `DComp::Commit()` on the next rendered frame so Warm
    /// Standby IPC window reveals do not stall waiting on VSync.
    fn request_immediate_present(&mut self);

    /// Resizes the swapchain and dependent render targets cleanly.
    fn resize(&mut self, width: u32, height: u32, dpi: u32) -> Result<(), GfxError>;

    /// Renders a single frame (Phase 0 image quad + Phase 1 glass HUD + Phase 2 inspector drawer).
    fn render_frame(&mut self, state: &AppState) -> Result<(), GfxError>;

    /// Dispatches `CS_Histogram.hlsl` on the active texture and returns 256-bin R/G/B/Luma counts.
    fn compute_histogram(&mut self, ev_exposure: f32) -> Result<HistogramData, GfxError>;

    /// Returns the `IDXGISwapChain2::GetFrameLatencyWaitableObject()` OS handle (`0` if unavailable).
    fn frame_latency_waitable_handle(&self) -> isize;

    /// Returns detected output monitor HDR capabilities.
    fn display_caps(&self) -> DisplayColorCaps;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_display_caps_are_sdr() {
        let caps = DisplayColorCaps::default();
        assert!(!caps.is_hdr);
        assert_eq!(caps.max_luminance_nits, 80.0);
    }

    #[test]
    fn embedded_dxbc_bytecodes_are_non_empty() {
        assert!(shaders::IMAGE_QUAD_VS.len() > 64);
        assert!(shaders::IMAGE_QUAD_PS.len() > 64);
        assert!(shaders::IMAGE_QUAD_INSPECTOR_PS.len() > 64);
        assert!(shaders::GLASS_KAWASE_VS.len() > 64);
        assert!(shaders::GLASS_PANEL_VS.len() > 64);
        assert!(shaders::GLASS_DOWNSAMPLE_PS.len() > 64);
        assert!(shaders::GLASS_UPSAMPLE_PS.len() > 64);
        assert!(shaders::GLASS_COMPOSITE_PS.len() > 64);
        assert!(shaders::HISTOGRAM_CLEAR_CS.len() > 64);
        assert!(shaders::HISTOGRAM_CS.len() > 64);
    }
}
