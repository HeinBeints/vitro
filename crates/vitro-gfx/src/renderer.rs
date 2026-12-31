//! Unified 3-Phase Lazy Direct3D 11 + DirectComposition + Direct2D Renderer (`D3D11Renderer`).
//!
//! Strictly enforces Vitro's First-Pixel-First startup discipline:
//! - **Phase 0 (`D3D11Renderer::new`)**: Creates ONLY `GpuDevice`, `RenderSurface`, and `ImagePass`.
//!   Zero Direct2D, zero DirectWrite, zero Dual-Kawase targets, zero Inspector shaders!
//! - **Phase 1 (`init_phase1_hud`)**: Lazily hydrates `GlassHudPass` and `D2dOverlay` after first `Present()`.
//! - **Phase 2 (`ensure_phase2_inspector`)**: Lazily creates `InspectorPass` and `GpuHistogram` (0 ms until invoked).

use vitro_core::{AppState, DecodedImage, HistogramData, ToneMapMode};
use vitro_trace::StartupPhase;

use crate::d2d_overlay::D2dOverlay;
use crate::device::GpuDevice;
use crate::glass_hud::{GlassHudPass, HudControl, HudHit, HudLayout};
use crate::histogram::GpuHistogram;
use crate::image_pass::ImagePass;
use crate::inspector_pass::InspectorPass;
use crate::swapchain::RenderSurface;
use crate::{DisplayColorCaps, GfxError, RendererBackend, RendererConfig, VitroRenderer};

struct Phase1Hud {
    glass: GlassHudPass,
    d2d: D2dOverlay,
}

struct Phase2Inspector {
    inspector_pass: InspectorPass,
    histogram: GpuHistogram,
}

/// Production Direct3D 11 + DirectComposition + Direct2D renderer implementing [`VitroRenderer`].
pub struct D3D11Renderer {
    gpu: GpuDevice,
    surface: RenderSurface,
    image_pass: ImagePass,
    display_caps: DisplayColorCaps,
    dpi: u32,

    // Lazy Phase 1 & Phase 2 subsystems (`None` during Phase 0 cold start!)
    phase1: Option<Phase1Hud>,
    phase2: Option<Phase2Inspector>,

    // Most recent HUD layout & hover state for pointer hit-testing
    last_hud_layout: HudLayout,
    hovered_control: Option<HudControl>,
}

impl D3D11Renderer {
    /// **Phase 0**: Initializes D3D11 device + DirectComposition (or offscreen WARP) surface
    /// + core `image_quad` shader ONLY.
    pub fn new(config: RendererConfig) -> Result<Self, GfxError> {
        let _span = vitro_trace::span("gfx", "D3D11Renderer::new");

        let gpu = GpuDevice::new(config.backend)?;
        let display_caps = gpu.query_display_caps();
        let use_hdr_scrgb = config.prefer_hdr_scrgb
            && (display_caps.is_hdr || config.backend == RendererBackend::WarpOffscreen);

        let surface = if config.backend == RendererBackend::WarpOffscreen || config.hwnd == 0 {
            RenderSurface::new_offscreen(&gpu, config.width, config.height, use_hdr_scrgb)?
        } else {
            RenderSurface::new_direct_composition(
                &gpu,
                config.hwnd,
                config.width,
                config.height,
                use_hdr_scrgb,
            )?
        };

        let image_pass = ImagePass::new(&gpu.device)?;
        vitro_trace::mark_phase(StartupPhase::T2GpuReady);

        Ok(Self {
            gpu,
            surface,
            image_pass,
            display_caps,
            dpi: config.dpi.max(96),
            phase1: None,
            phase2: None,
            last_hud_layout: HudLayout::default(),
            hovered_control: None,
        })
    }

    /// Convenience constructor for headless `D3D_DRIVER_TYPE_WARP` visual regression tests.
    pub fn new_warp_offscreen(width: u32, height: u32, hdr_scrgb: bool) -> Result<Self, GfxError> {
        Self::new(RendererConfig {
            hwnd: 0,
            width,
            height,
            dpi: 96,
            backend: RendererBackend::WarpOffscreen,
            prefer_hdr_scrgb: hdr_scrgb,
        })
    }

    /// Returns `true` if running on software D3D11 WARP.
    #[inline]
    pub fn is_warp(&self) -> bool {
        self.gpu.is_warp
    }

    /// Returns `true` if the backbuffer is linear scRGB `R16G16B16A16_FLOAT`.
    #[inline]
    pub fn is_scrgb(&self) -> bool {
        self.surface.is_scrgb()
    }

    /// Returns `true` once Phase 1 HUD (`GlassHudPass` + `D2dOverlay`) has been hydrated.
    #[inline]
    pub fn is_phase1_ready(&self) -> bool {
        self.phase1.is_some()
    }

    /// Returns `true` once Phase 2 Inspector (`PSMainInspector` + `CSHistogram`) has been initialized.
    #[inline]
    pub fn is_phase2_ready(&self) -> bool {
        self.phase2.is_some()
    }

    /// Returns `true` if a GPU image is currently uploaded in VRAM.
    #[inline]
    pub fn has_active_image(&self) -> bool {
        self.image_pass.active_image().is_some()
    }

    /// Overrides the sampling filter (`FILTER_AUTO`, `FILTER_BILINEAR`, `FILTER_CATMULL_ROM`, `FILTER_NEAREST`).
    #[inline]
    pub fn set_filter_mode(&mut self, filter_mode: u32) {
        self.image_pass.set_filter_mode(filter_mode);
    }

    /// Sets the currently hovered HUD control for subtle glass button hover feedback.
    #[inline]
    pub fn set_hovered_control(&mut self, control: Option<HudControl>) {
        self.hovered_control = control;
    }

    /// Returns the most recently computed DPI-aware HUD layout.
    #[inline]
    pub fn hud_layout(&self) -> &HudLayout {
        &self.last_hud_layout
    }

    /// Hit-tests physical pixel `(x, y)` against the latest HUD pills and Inspector drawer controls.
    #[inline]
    pub fn hit_test_hud(&self, x: f32, y: f32) -> Option<HudHit> {
        self.last_hud_layout.hit_test(x, y)
    }

    /// Re-queries output monitor HDR capabilities (call on `WM_DISPLAYCHANGE`).
    pub fn refresh_display_caps(&mut self) -> DisplayColorCaps {
        self.display_caps = self.gpu.query_display_caps();
        self.display_caps
    }

    /// Fast in-place texture upload for animated GIF/WebP playback frames.
    pub fn update_animation_frame(
        &mut self,
        width: u32,
        height: u32,
        rgba8: &[u8],
    ) -> Result<(), GfxError> {
        self.image_pass.update_animation_frame(
            &self.gpu.device,
            &self.gpu.context,
            width,
            height,
            rgba8,
        )
    }

    /// Full-control GPU compute histogram dispatch (`CSClearHistogram` + `CSHistogram`).
    pub fn compute_histogram_with_params(
        &mut self,
        ev_exposure: f32,
        gamma: f32,
        tone_map: ToneMapMode,
        mip_level: u32,
    ) -> Result<HistogramData, GfxError> {
        self.ensure_phase2_inspector()?;
        let gpu_img = self
            .image_pass
            .active_image()
            .ok_or_else(|| GfxError::Render("no active image uploaded for histogram".into()))?;
        let p2 = self.phase2.as_ref().unwrap();
        p2.histogram.compute(
            &self.gpu.context,
            gpu_img,
            ev_exposure,
            gamma,
            tone_map,
            mip_level,
        )
    }

    /// Reads back the offscreen SDR `B8G8R8A8_UNORM` surface as tightly-packed `RGBA8` bytes.
    pub fn readback_rgba8(&self) -> Result<Vec<u8>, GfxError> {
        self.surface.readback_rgba8(&self.gpu.context)
    }

    /// Flushes pending GPU commands and asks DXGI/WDDM (`IDXGIDevice3::Trim`) to release
    /// transient driver-pooled staging/upload buffers back to Windows when idle.
    pub fn trim_gpu_memory(&self) {
        unsafe {
            self.gpu.context.Flush();
        }
        self.gpu.trim();
    }

    /// Reads back the offscreen HDR `R16G16B16A16_FLOAT` surface as linear `[f32; 4]` pixels.
    pub fn readback_rgba16f(&self) -> Result<Vec<[f32; 4]>, GfxError> {
        self.surface.readback_rgba16f(&self.gpu.context)
    }
}

impl VitroRenderer for D3D11Renderer {
    fn init_phase1_hud(&mut self) -> Result<(), GfxError> {
        if self.phase1.is_some() {
            return Ok(());
        }
        let _span = vitro_trace::span("gfx", "D3D11Renderer::init_phase1_hud");

        let glass = GlassHudPass::new(
            &self.gpu.device,
            self.surface.width(),
            self.surface.height(),
            self.surface.format(),
        )?;
        let d2d = D2dOverlay::new(&self.gpu.dxgi_device)?;

        self.phase1 = Some(Phase1Hud { glass, d2d });
        Ok(())
    }

    fn ensure_phase2_inspector(&mut self) -> Result<(), GfxError> {
        if self.phase2.is_some() {
            return Ok(());
        }
        let _span = vitro_trace::span("gfx", "D3D11Renderer::ensure_phase2_inspector");

        let inspector_pass = InspectorPass::new(&self.gpu.device)?;
        let histogram = GpuHistogram::new(&self.gpu.device)?;
        self.phase2 = Some(Phase2Inspector {
            inspector_pass,
            histogram,
        });
        vitro_trace::mark_phase(StartupPhase::InspectorInit);
        Ok(())
    }

    fn upload_image(&mut self, image: &DecodedImage) -> Result<(), GfxError> {
        let reallocated =
            self.image_pass
                .upload_image(&self.gpu.device, &self.gpu.context, image)?;
        if reallocated {
            unsafe {
                self.gpu.context.Flush();
            }
            self.gpu.trim();
        }
        Ok(())
    }

    fn clear_image(&mut self) {
        self.image_pass.clear_image();
        unsafe {
            self.gpu.context.Flush();
        }
        self.gpu.trim();
    }

    fn request_immediate_present(&mut self) {
        self.surface.request_immediate_present();
    }

    fn resize(&mut self, width: u32, height: u32, dpi: u32) -> Result<(), GfxError> {
        self.dpi = dpi.max(96);
        // Critical: release Direct2D backbuffer target before DXGI ResizeBuffers!
        if let Some(p1) = &mut self.phase1 {
            p1.d2d.release_target();
        }
        self.surface
            .resize(&self.gpu.device, &self.gpu.context, width, height)?;
        if let Some(p1) = &mut self.phase1 {
            p1.glass.ensure_targets(
                &self.gpu.device,
                self.surface.width(),
                self.surface.height(),
                self.surface.format(),
            )?;
        }
        Ok(())
    }

    fn render_frame(&mut self, state: &AppState) -> Result<(), GfxError> {
        let _span = vitro_trace::span("gfx", "D3D11Renderer::render_frame");

        // Automatically initialize Phase 2 ONLY when state actively invokes Option 2 shaders.
        let is_hdr_img = self.image_pass.active_image().is_some_and(|img| img.is_hdr);
        if state.inspector.initialized || state.inspector.needs_inspector_shader(is_hdr_img) {
            self.ensure_phase2_inspector()?;
        }

        // 1. Phase 0 / Phase 2 Image Quad Pass
        let insp_pass = self.phase2.as_ref().map(|p2| &p2.inspector_pass);
        self.image_pass.draw(
            &self.gpu.context,
            self.surface.rtv(),
            self.surface.width(),
            self.surface.height(),
            self.surface.is_scrgb(),
            state,
            insp_pass,
        )?;

        // 2. Phase 1 Dual-Kawase Frosted Glass HUD + Direct2D/DirectWrite Overlay (skipped in Phase 0!)
        if let Some(p1) = &mut self.phase1 {
            let layout = HudLayout::compute(state);
            if layout.has_visible_glass() {
                p1.glass.render_panels(
                    &self.gpu.device,
                    &self.gpu.context,
                    self.surface.backbuffer(),
                    self.surface.rtv(),
                    self.surface.width(),
                    self.surface.height(),
                    self.surface.format(),
                    self.surface.is_scrgb(),
                    &layout,
                )?;
                // Unbind D3D11 RTV cleanly before Direct2D draws on the shared DXGI surface.
                unsafe {
                    self.gpu.context.OMSetRenderTargets(None, None);
                }
                let dxgi_surface = self.surface.dxgi_surface()?;
                p1.d2d.render(
                    &dxgi_surface,
                    self.surface.format(),
                    state,
                    &layout,
                    self.hovered_control,
                )?;
            }
            self.last_hud_layout = layout;
        }

        // 3. Present (+ DComp::Commit on first frame -> records t4!)
        self.surface.present(&self.gpu.context)?;
        Ok(())
    }

    fn compute_histogram(&mut self, ev_exposure: f32) -> Result<HistogramData, GfxError> {
        self.compute_histogram_with_params(ev_exposure, 1.0, ToneMapMode::Passthrough, 0)
    }

    fn frame_latency_waitable_handle(&self) -> isize {
        self.surface.waitable_handle()
    }

    fn display_caps(&self) -> DisplayColorCaps {
        self.display_caps
    }
}
