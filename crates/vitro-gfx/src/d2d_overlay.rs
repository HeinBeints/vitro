//! Phase 1 Lazy Direct2D 1.1 & DirectWrite HUD Overlay Renderer.
//!
//! Renders razor-sharp typography (`Segoe UI Variable Text` / `Segoe UI` fallback,
//! `Cascadia Mono` / `Consolas` tabular digits), vector icons, interactive pill
//! highlights, EV/Gamma glass sliders, live GPU RGB+Luma histogram curves,
//! cursor pixel probes, and EXIF metadata directly onto the DXGI backbuffer.

use std::collections::HashMap;
use std::path::PathBuf;

use vitro_core::{
    AppState, ChannelMode, FilmstripThumb, HistogramData, PanMode, ToastKind, ToastMessage,
    ToneMapMode, UiTheme, UpdateStatus, ZoomMode,
};
use windows::core::{w, PCWSTR};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED,
    D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN, D2D1_PIXEL_FORMAT,
    D2D_POINT_2F, D2D_RECT_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap1, ID2D1Device, ID2D1DeviceContext, ID2D1Factory1,
    ID2D1SolidColorBrush, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
    D2D1_BITMAP_OPTIONS_NONE, D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1,
    D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_INTERPOLATION_MODE_LINEAR, D2D1_ROUNDED_RECT,
    D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_MEDIUM,
    DWRITE_FONT_WEIGHT_REGULAR, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_MEASURING_MODE_NATURAL,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING,
    DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM;
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGISurface};

use crate::glass_hud::{HudControl, HudLayout, RectF};
use crate::GfxError;

struct CachedFormats {
    dpi_scale: f32,
    title: IDWriteTextFormat,
    body: IDWriteTextFormat,
    small: IDWriteTextFormat,
    mono: IDWriteTextFormat,
}

/// Phase 1 lazy-initialized Direct2D 1.1 + DirectWrite overlay renderer.
pub struct D2dOverlay {
    factory: ID2D1Factory1,
    _d2d_device: ID2D1Device,
    ctx: ID2D1DeviceContext,
    dwrite: IDWriteFactory,
    ui_font_family: Vec<u16>,
    mono_font_family: Vec<u16>,
    formats: Option<CachedFormats>,
    target_bitmap: Option<ID2D1Bitmap1>,
    brush: ID2D1SolidColorBrush,
    thumb_bitmaps: HashMap<PathBuf, ID2D1Bitmap1>,
}

impl D2dOverlay {
    pub fn new(dxgi_device: &IDXGIDevice) -> Result<Self, GfxError> {
        let _span = vitro_trace::span("gfx", "D2dOverlay::new");

        let factory: ID2D1Factory1 = unsafe {
            D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
                .map_err(|e| GfxError::DeviceInit(format!("D2D1CreateFactory failed: {e}")))?
        };
        let d2d_device = unsafe {
            factory.CreateDevice(dxgi_device).map_err(|e| {
                GfxError::DeviceInit(format!("ID2D1Factory1::CreateDevice failed: {e}"))
            })?
        };
        let ctx = unsafe {
            d2d_device
                .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)
                .map_err(|e| GfxError::DeviceInit(format!("CreateDeviceContext failed: {e}")))?
        };
        unsafe {
            ctx.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            // Grayscale AA is mandatory for crisp text over transparent/Acrylic glass surfaces.
            ctx.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        }

        let dwrite: IDWriteFactory = unsafe {
            DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)
                .map_err(|e| GfxError::DeviceInit(format!("DWriteCreateFactory failed: {e}")))?
        };

        let ui_font_family = select_font_family(&dwrite, &["Segoe UI Variable Text", "Segoe UI"]);
        let mono_font_family = select_font_family(&dwrite, &["Cascadia Mono", "Consolas"]);

        let white = rgba(1.0, 1.0, 1.0, 1.0);
        let brush = unsafe {
            ctx.CreateSolidColorBrush(&white, None)
                .map_err(|e| GfxError::DeviceInit(format!("CreateSolidColorBrush failed: {e}")))?
        };

        Ok(Self {
            factory,
            _d2d_device: d2d_device,
            ctx,
            dwrite,
            ui_font_family,
            mono_font_family,
            formats: None,
            target_bitmap: None,
            brush,
            thumb_bitmaps: HashMap::new(),
        })
    }

    /// Releases the bound DXGI target bitmap — MUST be called before `SwapChain::ResizeBuffers`.
    pub fn release_target(&mut self) {
        unsafe {
            self.ctx.SetTarget(None);
        }
        self.target_bitmap = None;
    }

    fn ensure_target(
        &mut self,
        surface: &IDXGISurface,
        format: DXGI_FORMAT,
    ) -> Result<(), GfxError> {
        if self.target_bitmap.is_some() {
            return Ok(());
        }
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
            ..Default::default()
        };
        let bmp = unsafe {
            self.ctx
                .CreateBitmapFromDxgiSurface(surface, Some(&props))
                .map_err(|e| GfxError::Render(format!("CreateBitmapFromDxgiSurface failed: {e}")))?
        };
        unsafe {
            self.ctx.SetTarget(&bmp);
        }
        self.target_bitmap = Some(bmp);
        Ok(())
    }

    fn ensure_formats(&mut self, dpi_scale: f32) -> Result<(), GfxError> {
        if let Some(fmt) = &self.formats {
            if (fmt.dpi_scale - dpi_scale).abs() < 1e-3 {
                return Ok(());
            }
        }
        let title = create_text_format(
            &self.dwrite,
            &self.ui_font_family,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            13.0 * dpi_scale,
            true,
        )?;
        let body = create_text_format(
            &self.dwrite,
            &self.ui_font_family,
            DWRITE_FONT_WEIGHT_REGULAR,
            11.5 * dpi_scale,
            true,
        )?;
        let small = create_text_format(
            &self.dwrite,
            &self.ui_font_family,
            DWRITE_FONT_WEIGHT_MEDIUM,
            10.5 * dpi_scale,
            false,
        )?;
        let mono = create_text_format(
            &self.dwrite,
            &self.mono_font_family,
            DWRITE_FONT_WEIGHT_REGULAR,
            11.0 * dpi_scale,
            true,
        )?;

        self.formats = Some(CachedFormats {
            dpi_scale,
            title,
            body,
            small,
            mono,
        });
        Ok(())
    }

    /// Renders all crisp typography, icons, active badges, sliders, and GPU histogram curves.
    pub fn render(
        &mut self,
        surface: &IDXGISurface,
        format: DXGI_FORMAT,
        state: &AppState,
        layout: &HudLayout,
        hovered: Option<HudControl>,
    ) -> Result<(), GfxError> {
        if !layout.has_visible_glass() {
            return Ok(());
        }

        let _span = vitro_trace::span("gfx", "D2dOverlay::render");
        self.ensure_target(surface, format)?;
        self.ensure_formats(layout.dpi_scale)?;

        unsafe {
            self.ctx.BeginDraw();
        }

        if let Some(pill) = layout.top_pill {
            self.draw_top_pill(pill, layout.top_pill_opacity, state, layout, hovered);
        }
        if let Some(pill) = layout.action_pill {
            self.draw_action_pill(pill, layout.action_pill_opacity, layout, hovered);
        }
        if let Some(pill) = layout.settings_pill {
            self.draw_settings_pill(pill, layout.settings_pill_opacity, state, layout, hovered);
        }
        if let Some(pop) = layout.settings_popover {
            self.draw_settings_popover(
                pop,
                layout.settings_popover_opacity,
                state,
                layout,
                hovered,
            );
        }
        if let Some(pill) = layout.bottom_pill {
            self.draw_bottom_pill(pill, layout.bottom_pill_opacity, state, layout, hovered);
        }
        if let Some(fs_bar) = layout.filmstrip_bar {
            self.draw_filmstrip(fs_bar, layout.filmstrip_opacity, state, layout, hovered);
        }
        self.draw_edge_arrows(layout, hovered);
        if let (Some(pill), Some(toast)) = (layout.toast_pill, &state.hud.active_toast) {
            self.draw_toast(pill, layout.toast_opacity, toast, layout, hovered);
        }
        if let Some(drawer) = layout.inspector_drawer {
            self.draw_inspector_drawer(drawer, layout.inspector_opacity, state, layout, hovered);
        }
        if let Some(menu) = layout.context_menu {
            self.draw_context_menu(menu, layout.context_menu_opacity, state, layout, hovered);
        }
        if let Some(modal) = layout.keybinds_modal {
            self.draw_keybinds_modal(modal, layout.keybinds_modal_opacity, layout, hovered);
        }
        if let Some(zp) = layout.zoom_popover {
            self.draw_zoom_popover(zp, layout.zoom_popover_opacity, state, layout, hovered);
        }
        self.draw_hover_tooltip(state, layout, hovered);

        unsafe {
            self.ctx
                .EndDraw(None, None)
                .map_err(|e| GfxError::Render(format!("D2D EndDraw failed: {e}")))?;
        }

        Ok(())
    }

    // -----------------------------------------------------------------------
    // Top Full-Width Universal Glass Title Bar
    // -----------------------------------------------------------------------
    fn draw_top_pill(
        &self,
        pill: RectF,
        alpha: f32,
        state: &AppState,
        layout: &HudLayout,
        hovered: Option<HudControl>,
    ) {
        let s = layout.dpi_scale;
        let fmts = self.formats.as_ref().unwrap();

        let filename = state
            .folder
            .current_path()
            .or_else(|| {
                state
                    .active_image
                    .as_ref()
                    .and_then(|m| m.source_path.as_deref())
            })
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Vitro".to_string());

        let center_title = match (state.folder.current_index(), state.folder.len()) {
            (Some(i), n) if n > 1 => format!("{filename}   ·   {} / {}", i + 1, n),
            _ => filename,
        };

        // Left subtle app brand (gives universal Windows title bar balance)
        let brand_w = 64.0 * s;
        self.draw_text(
            "Vitro",
            &fmts.small,
            RectF::new(pill.x + 12.0 * s, pill.y, brand_w, pill.h),
            rgba(0.84, 0.88, 0.96, 0.86 * alpha),
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        );

        // Centered filename + folder count, clamped cleanly between brand and right chrome
        let right_limit = layout
            .control_rect(HudControl::PinButton)
            .map(|r| r.x - 10.0 * s)
            .unwrap_or(pill.right() - 150.0 * s);
        let side_reserve = (pill.right() - right_limit).max(brand_w + 18.0 * s);
        let center_w = (pill.w - 2.0 * side_reserve).max(80.0 * s);
        let center_x = pill.x + (pill.w - center_w) * 0.5;
        self.draw_text(
            &center_title,
            &fmts.title,
            RectF::new(center_x, pill.y, center_w, pill.h),
            rgba(0.96, 0.97, 1.0, 0.96 * alpha),
            DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        );

        // Right-aligned window controls: Pin | Min, Max, Close (preserving existing icon designs)
        let buttons = [
            (HudControl::PinButton, state.hud.pinned_on_top, false),
            (HudControl::MinimizeButton, false, false),
            (HudControl::MaximizeButton, state.hud.fullscreen, false),
            (HudControl::CloseButton, false, true),
        ];

        for (ctrl, active, is_close) in buttons {
            let Some(rect) = layout.control_rect(ctrl) else {
                continue;
            };
            let is_hover = hovered == Some(ctrl);
            if active || is_hover {
                let fill = if is_close && is_hover {
                    rgba(0.86, 0.22, 0.28, 0.80 * alpha)
                } else if active {
                    rgba(1.0, 1.0, 1.0, 0.18 * alpha)
                } else {
                    rgba(1.0, 1.0, 1.0, 0.12 * alpha)
                };
                self.fill_rounded(rect, 7.0 * s, fill);
                if active {
                    self.stroke_rounded(rect, 7.0 * s, rgba(1.0, 1.0, 1.0, 0.36 * alpha), 1.0 * s);
                }
            }

            let icon_col = if active {
                rgba(1.0, 1.0, 1.0, 0.98 * alpha)
            } else {
                rgba(0.86, 0.88, 0.91, 0.90 * alpha)
            };
            self.draw_top_icon(ctrl, rect, icon_col, s);
        }
    }

    fn draw_top_icon(&self, ctrl: HudControl, r: RectF, color: D2D1_COLOR_F, s: f32) {
        let cx = r.x + r.w * 0.5;
        let cy = r.y + r.h * 0.5;
        let stroke = (1.35 * s).max(1.0);
        unsafe {
            self.brush.SetColor(&color);
        }
        match ctrl {
            HudControl::MinimizeButton => {
                self.draw_line(cx - 5.0 * s, cy, cx + 5.0 * s, cy, stroke);
            }
            HudControl::MaximizeButton => {
                let box_r = RectF::new(cx - 4.5 * s, cy - 4.5 * s, 9.0 * s, 9.0 * s);
                self.stroke_rounded(box_r, 1.5 * s, color, stroke);
            }
            HudControl::CloseButton => {
                let d = 4.2 * s;
                self.draw_line(cx - d, cy - d, cx + d, cy + d, stroke);
                self.draw_line(cx + d, cy - d, cx - d, cy + d, stroke);
            }
            HudControl::PinButton => {
                // Minimal pushpin icon
                let head = D2D1_ELLIPSE {
                    point: D2D_POINT_2F {
                        x: cx,
                        y: cy - 2.5 * s,
                    },
                    radiusX: 3.2 * s,
                    radiusY: 3.2 * s,
                };
                unsafe {
                    self.ctx.DrawEllipse(&head, &self.brush, stroke, None);
                }
                self.draw_line(cx, cy + 0.8 * s, cx, cy + 5.5 * s, stroke);
            }
            HudControl::InspectorButton => {
                // Sidebar inspector icon
                let outer = RectF::new(cx - 5.5 * s, cy - 4.5 * s, 11.0 * s, 9.0 * s);
                self.stroke_rounded(outer, 2.0 * s, color, stroke);
                self.draw_line(
                    cx + 1.5 * s,
                    cy - 4.5 * s,
                    cx + 1.5 * s,
                    cy + 4.5 * s,
                    stroke,
                );
            }
            HudControl::FitToWindowButton => {
                // Four crisp corner frame brackets (Fit to Window)
                let hw = 5.0 * s;
                let hh = 4.2 * s;
                let arm = 2.8 * s;
                // Top-left
                self.draw_line(cx - hw, cy - hh, cx - hw + arm, cy - hh, stroke);
                self.draw_line(cx - hw, cy - hh, cx - hw, cy - hh + arm, stroke);
                // Top-right
                self.draw_line(cx + hw, cy - hh, cx + hw - arm, cy - hh, stroke);
                self.draw_line(cx + hw, cy - hh, cx + hw, cy - hh + arm, stroke);
                // Bottom-left
                self.draw_line(cx - hw, cy + hh, cx - hw + arm, cy + hh, stroke);
                self.draw_line(cx - hw, cy + hh, cx - hw, cy + hh - arm, stroke);
                // Bottom-right
                self.draw_line(cx + hw, cy + hh, cx + hw - arm, cy + hh, stroke);
                self.draw_line(cx + hw, cy + hh, cx + hw, cy + hh - arm, stroke);
            }
            HudControl::FilmstripToggle => {
                // Crisp 3-frame horizontal filmstrip icon
                let outer = RectF::new(cx - 5.8 * s, cy - 4.2 * s, 11.6 * s, 8.4 * s);
                self.stroke_rounded(outer, 1.6 * s, color, stroke);
                self.draw_line(
                    cx - 2.0 * s,
                    cy - 4.2 * s,
                    cx - 2.0 * s,
                    cy + 4.2 * s,
                    stroke,
                );
                self.draw_line(
                    cx + 2.0 * s,
                    cy - 4.2 * s,
                    cx + 2.0 * s,
                    cy + 4.2 * s,
                    stroke,
                );
            }
            HudControl::DeleteButton => {
                // Minimal trash can icon
                self.draw_line(
                    cx - 5.0 * s,
                    cy - 3.5 * s,
                    cx + 5.0 * s,
                    cy - 3.5 * s,
                    stroke,
                );
                self.draw_line(
                    cx - 2.0 * s,
                    cy - 5.5 * s,
                    cx + 2.0 * s,
                    cy - 5.5 * s,
                    stroke,
                );
                let body = RectF::new(cx - 3.8 * s, cy - 3.0 * s, 7.6 * s, 8.5 * s);
                self.stroke_rounded(body, 1.2 * s, color, stroke);
                self.draw_line(
                    cx - 1.3 * s,
                    cy - 0.8 * s,
                    cx - 1.3 * s,
                    cy + 3.4 * s,
                    stroke,
                );
                self.draw_line(
                    cx + 1.3 * s,
                    cy - 0.8 * s,
                    cx + 1.3 * s,
                    cy + 3.4 * s,
                    stroke,
                );
            }
            HudControl::CopyButton => {
                // Two overlapping rounded squares
                let back = RectF::new(cx - 4.5 * s, cy - 5.0 * s, 6.5 * s, 7.2 * s);
                let front = RectF::new(cx - 1.5 * s, cy - 2.0 * s, 6.5 * s, 7.2 * s);
                self.stroke_rounded(back, 1.3 * s, color, stroke);
                self.stroke_rounded(front, 1.3 * s, color, stroke);
            }
            HudControl::SaveExportButton => {
                // Downward export arrow into tray
                self.draw_line(cx, cy - 5.2 * s, cx, cy + 1.8 * s, stroke);
                self.draw_line(cx - 3.0 * s, cy - 1.0 * s, cx, cy + 2.0 * s, stroke);
                self.draw_line(cx + 3.0 * s, cy - 1.0 * s, cx, cy + 2.0 * s, stroke);
                self.draw_line(
                    cx - 5.0 * s,
                    cy + 2.2 * s,
                    cx - 5.0 * s,
                    cy + 4.8 * s,
                    stroke,
                );
                self.draw_line(
                    cx - 5.0 * s,
                    cy + 4.8 * s,
                    cx + 5.0 * s,
                    cy + 4.8 * s,
                    stroke,
                );
                self.draw_line(
                    cx + 5.0 * s,
                    cy + 4.8 * s,
                    cx + 5.0 * s,
                    cy + 2.2 * s,
                    stroke,
                );
            }
            HudControl::PrintButton => {
                // Minimal printer silhouette
                let top_paper = RectF::new(cx - 3.2 * s, cy - 5.2 * s, 6.4 * s, 3.0 * s);
                let body = RectF::new(cx - 5.2 * s, cy - 2.2 * s, 10.4 * s, 5.0 * s);
                let bot_paper = RectF::new(cx - 3.2 * s, cy + 1.2 * s, 6.4 * s, 4.0 * s);
                self.stroke_rounded(top_paper, 0.8 * s, color, stroke);
                self.stroke_rounded(body, 1.4 * s, color, stroke);
                self.stroke_rounded(bot_paper, 0.8 * s, color, stroke);
            }
            HudControl::SettingsButton => {
                // Minimal crisp gear icon (center ring + 6 teeth)
                let center_ring = D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: cx, y: cy },
                    radiusX: 2.5 * s,
                    radiusY: 2.5 * s,
                };
                let outer_ring = D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: cx, y: cy },
                    radiusX: 5.0 * s,
                    radiusY: 5.0 * s,
                };
                unsafe {
                    self.ctx
                        .DrawEllipse(&center_ring, &self.brush, stroke, None);
                    self.ctx.DrawEllipse(&outer_ring, &self.brush, stroke, None);
                }
                for i in 0..6 {
                    let ang = (i as f32) * std::f32::consts::FRAC_PI_3;
                    let (sin_a, cos_a) = ang.sin_cos();
                    self.draw_line(
                        cx + cos_a * 4.8 * s,
                        cy + sin_a * 4.8 * s,
                        cx + cos_a * 6.8 * s,
                        cy + sin_a * 6.8 * s,
                        (stroke * 1.15).max(1.2),
                    );
                }
            }
            _ => {}
        }
    }

    // -----------------------------------------------------------------------
    // Left-Sided Floating Glass Action Pill (auto-hides on idle)
    // -----------------------------------------------------------------------
    fn draw_action_pill(
        &self,
        _pill: RectF,
        alpha: f32,
        layout: &HudLayout,
        hovered: Option<HudControl>,
    ) {
        let s = layout.dpi_scale;
        let buttons = [
            (HudControl::DeleteButton, true),
            (HudControl::CopyButton, false),
            (HudControl::SaveExportButton, false),
            (HudControl::PrintButton, false),
        ];

        for (ctrl, is_destructive) in buttons {
            let Some(rect) = layout.control_rect(ctrl) else {
                continue;
            };
            let is_hover = hovered == Some(ctrl);
            if is_hover {
                let fill = if is_destructive {
                    rgba(0.92, 0.28, 0.34, 0.32 * alpha)
                } else {
                    rgba(1.0, 1.0, 1.0, 0.16 * alpha)
                };
                self.fill_rounded(rect, 7.0 * s, fill);
            }
            let icon_col = if is_destructive && is_hover {
                rgba(1.0, 0.72, 0.74, 0.98 * alpha)
            } else {
                rgba(0.94, 0.96, 1.0, 0.92 * alpha)
            };
            self.draw_top_icon(ctrl, rect, icon_col, s);
        }
    }

    // -----------------------------------------------------------------------
    // Top-Right Circular Settings Pill & Frosted Settings Popover
    // -----------------------------------------------------------------------
    fn draw_settings_pill(
        &self,
        pill: RectF,
        alpha: f32,
        state: &AppState,
        layout: &HudLayout,
        hovered: Option<HudControl>,
    ) {
        let s = layout.dpi_scale;
        let active = state.hud.settings_open;
        let is_hover = hovered == Some(HudControl::SettingsButton);
        if active || is_hover {
            let fill = if active {
                rgba(1.0, 1.0, 1.0, 0.16 * alpha)
            } else {
                rgba(1.0, 1.0, 1.0, 0.10 * alpha)
            };
            self.fill_rounded(pill, 8.0 * s, fill);
        }
        let col = if active {
            rgba(1.0, 1.0, 1.0, 0.98 * alpha)
        } else {
            rgba(0.86, 0.88, 0.91, 0.92 * alpha)
        };
        self.draw_top_icon(HudControl::SettingsButton, pill, col, s);
    }

    fn draw_settings_popover(
        &self,
        pop: RectF,
        alpha: f32,
        state: &AppState,
        layout: &HudLayout,
        hovered: Option<HudControl>,
    ) {
        let s = layout.dpi_scale;
        let pad = 12.0 * s;
        let inner_x = pop.x + pad;
        let inner_w = (pop.w - 2.0 * pad).max(40.0 * s);
        let fmts = self.formats.as_ref().unwrap();

        self.draw_text(
            "SETTINGS",
            &fmts.small,
            RectF::new(inner_x, pop.y + pad, inner_w - 54.0 * s, 20.0 * s),
            rgba(0.62, 0.65, 0.70, 0.92 * alpha),
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        );

        if let Some(reset_rect) = layout.control_rect(HudControl::ResetUiScale) {
            let hover = hovered == Some(HudControl::ResetUiScale);
            self.fill_rounded(
                reset_rect,
                7.0 * s,
                rgba(1.0, 1.0, 1.0, if hover { 0.16 } else { 0.08 } * alpha),
            );
            self.draw_text(
                "Reset",
                &fmts.small,
                reset_rect,
                rgba(0.92, 0.94, 0.96, 0.92 * alpha),
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            );
        }

        let display_scale = state.hud.ui_scale_preview.unwrap_or(state.config.ui_scale);
        let scale_pct = (display_scale * 100.0).round() as i32;
        let label_y = pop.y + pad + 24.0 * s;
        self.draw_text(
            "UI Scale",
            &fmts.body,
            RectF::new(inner_x, label_y, inner_w * 0.6, 18.0 * s),
            rgba(0.92, 0.94, 0.96, 0.94 * alpha),
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        );
        self.draw_text(
            &format!("{scale_pct}%"),
            &fmts.mono,
            RectF::new(inner_x + inner_w * 0.5, label_y, inner_w * 0.5, 18.0 * s),
            rgba(0.86, 0.88, 0.92, 0.94 * alpha),
            DWRITE_TEXT_ALIGNMENT_TRAILING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        );

        // Monochrome frosted slider track + white fill + thumb
        let track = layout.ui_scale_slider_track;
        let t = ((display_scale - 0.75) / 1.0).clamp(0.0, 1.0);
        let bar_h = 4.0 * s;
        let bar_y = track.y + (track.h - bar_h) * 0.5;
        self.fill_rounded(
            RectF::new(track.x, bar_y, track.w, bar_h),
            bar_h * 0.5,
            rgba(1.0, 1.0, 1.0, 0.16 * alpha),
        );
        let fill_w = (track.w * t).max(bar_h);
        self.fill_rounded(
            RectF::new(track.x, bar_y, fill_w, bar_h),
            bar_h * 0.5,
            rgba(0.92, 0.94, 0.96, 0.88 * alpha),
        );
        let thumb_x = track.x + track.w * t;
        let thumb_y = track.y + track.h * 0.5;
        let thumb_r = if hovered == Some(HudControl::UiScaleSlider) {
            6.0 * s
        } else {
            5.0 * s
        };
        unsafe {
            self.brush.SetColor(&rgba(0.98, 0.98, 1.0, 0.98 * alpha));
            self.ctx.FillEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F {
                        x: thumb_x,
                        y: thumb_y,
                    },
                    radiusX: thumb_r,
                    radiusY: thumb_r,
                },
                &self.brush,
            );
        }

        // 2. Theme section (Discord | Onyx)
        self.draw_text(
            "THEME",
            &fmts.small,
            RectF::new(inner_x, pop.y + pad + 72.0 * s, inner_w, 16.0 * s),
            rgba(0.62, 0.65, 0.70, 0.90 * alpha),
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        );
        for theme in [UiTheme::Discord, UiTheme::Onyx] {
            let ctrl = HudControl::ThemeOption(theme);
            let Some(rect) = layout.control_rect(ctrl) else {
                continue;
            };
            let active = state.config.theme == theme;
            let hover = hovered == Some(ctrl);
            let bg = if active {
                rgba(1.0, 1.0, 1.0, 0.16 * alpha)
            } else if hover {
                rgba(1.0, 1.0, 1.0, 0.10 * alpha)
            } else {
                rgba(1.0, 1.0, 1.0, 0.04 * alpha)
            };
            self.fill_rounded(rect, 6.0 * s, bg);
            if active {
                self.stroke_rounded(rect, 6.0 * s, rgba(1.0, 1.0, 1.0, 0.28 * alpha), 1.0 * s);
            }
            // Two-color miniature swatch preview (canvas + elevated chrome surface)
            let (c1, c2) = match theme {
                UiTheme::Discord => (
                    rgba(0.118, 0.122, 0.133, alpha), // #1E1F22 canvas
                    rgba(0.180, 0.190, 0.212, alpha), // #2E3036 surface
                ),
                UiTheme::Onyx => (
                    rgba(0.078, 0.082, 0.094, alpha), // #141518 canvas
                    rgba(0.025, 0.027, 0.032, alpha), // #060708 surface
                ),
            };
            let sw = 10.0 * s;
            let sw_y = rect.y + (rect.h - sw) * 0.5;
            let sw1 = RectF::new(rect.x + 8.0 * s, sw_y, sw, sw);
            let sw2 = RectF::new(sw1.right() - 2.5 * s, sw_y, sw, sw);
            self.fill_rounded(sw1, 3.0 * s, c1);
            self.stroke_rounded(sw1, 3.0 * s, rgba(1.0, 1.0, 1.0, 0.26 * alpha), 0.9 * s);
            self.fill_rounded(sw2, 3.0 * s, c2);
            self.stroke_rounded(sw2, 3.0 * s, rgba(1.0, 1.0, 1.0, 0.34 * alpha), 0.9 * s);

            let label_x = sw2.right() + 7.0 * s;
            self.draw_text(
                theme.label(),
                &fmts.small,
                RectF::new(
                    label_x,
                    rect.y,
                    (rect.right() - label_x - 4.0 * s).max(10.0),
                    rect.h,
                ),
                rgba(0.94, 0.95, 0.97, if active { 0.98 } else { 0.80 } * alpha),
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            );
        }

        // 3. Panning behavior section (Fluid | Stiff | Free)
        self.draw_text(
            "PANNING",
            &fmts.small,
            RectF::new(inner_x, pop.y + pad + 124.0 * s, inner_w, 16.0 * s),
            rgba(0.62, 0.65, 0.70, 0.90 * alpha),
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        );
        for mode in [PanMode::Fluid, PanMode::Stiff, PanMode::Free] {
            let ctrl = HudControl::PanModeOption(mode);
            let Some(rect) = layout.control_rect(ctrl) else {
                continue;
            };
            let active = state.config.pan_mode == mode;
            let hover = hovered == Some(ctrl);
            let bg = if active {
                rgba(1.0, 1.0, 1.0, 0.16 * alpha)
            } else if hover {
                rgba(1.0, 1.0, 1.0, 0.10 * alpha)
            } else {
                rgba(1.0, 1.0, 1.0, 0.04 * alpha)
            };
            self.fill_rounded(rect, 6.0 * s, bg);
            if active {
                self.stroke_rounded(rect, 6.0 * s, rgba(1.0, 1.0, 1.0, 0.28 * alpha), 1.0 * s);
            }
            self.draw_text(
                mode.label(),
                &fmts.small,
                rect,
                rgba(0.94, 0.95, 0.97, if active { 0.98 } else { 0.80 } * alpha),
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            );
        }

        // 4. Divider + Warm Standby toggle row
        let div1_y = pop.y + pad + 178.0 * s;
        unsafe {
            self.brush.SetColor(&rgba(1.0, 1.0, 1.0, 0.08 * alpha));
        }
        self.draw_line(inner_x, div1_y, inner_x + inner_w, div1_y, 1.0);

        if let Some(ws_rect) = layout.control_rect(HudControl::WarmStandbyToggle) {
            let hover = hovered == Some(HudControl::WarmStandbyToggle);
            if hover {
                self.fill_rounded(ws_rect, 6.0 * s, rgba(1.0, 1.0, 1.0, 0.10 * alpha));
            }
            self.draw_text(
                "Warm Standby",
                &fmts.body,
                RectF::new(
                    ws_rect.x + 8.0 * s,
                    ws_rect.y,
                    ws_rect.w - 52.0 * s,
                    ws_rect.h,
                ),
                rgba(0.92, 0.94, 0.96, 0.94 * alpha),
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            );

            let sw_w = 34.0 * s;
            let sw_h = 18.0 * s;
            let sw_x = ws_rect.right() - sw_w - 8.0 * s;
            let sw_y = ws_rect.y + (ws_rect.h - sw_h) * 0.5;
            let on = state.config.warm_standby;
            let sw_rect = RectF::new(sw_x, sw_y, sw_w, sw_h);
            self.fill_rounded(
                sw_rect,
                6.0 * s,
                if on {
                    rgba(0.92, 0.94, 0.96, 0.90 * alpha)
                } else {
                    rgba(1.0, 1.0, 1.0, 0.14 * alpha)
                },
            );
            let knob_s = 12.0 * s;
            let knob_x = if on {
                sw_rect.right() - knob_s - 3.0 * s
            } else {
                sw_rect.x + 3.0 * s
            };
            let knob_y = sw_rect.y + (sw_rect.h - knob_s) * 0.5;
            self.fill_rounded(
                RectF::new(knob_x, knob_y, knob_s, knob_s),
                4.0 * s,
                if on {
                    rgba(0.08, 0.09, 0.11, 0.98 * alpha)
                } else {
                    rgba(0.86, 0.88, 0.91, 0.92 * alpha)
                },
            );
        }

        // 5. Show Keybinds button
        if let Some(kb_rect) = layout.control_rect(HudControl::ShowKeybindsButton) {
            let hover = hovered == Some(HudControl::ShowKeybindsButton);
            self.fill_rounded(
                kb_rect,
                6.0 * s,
                rgba(1.0, 1.0, 1.0, if hover { 0.14 } else { 0.06 } * alpha),
            );
            self.draw_text(
                "Show Keybinds",
                &fmts.body,
                RectF::new(
                    kb_rect.x + 8.0 * s,
                    kb_rect.y,
                    kb_rect.w - 48.0 * s,
                    kb_rect.h,
                ),
                rgba(0.92, 0.94, 0.96, 0.94 * alpha),
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            );
            self.draw_text(
                "F1 / ?",
                &fmts.small,
                RectF::new(kb_rect.x, kb_rect.y, kb_rect.w - 8.0 * s, kb_rect.h),
                rgba(0.60, 0.63, 0.68, 0.88 * alpha),
                DWRITE_TEXT_ALIGNMENT_TRAILING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            );
        }

        // 6. Footer divider + Open Source GitHub link + Version + Update Checker button
        let div2_y = pop.y + pad + 256.0 * s;
        unsafe {
            self.brush.SetColor(&rgba(1.0, 1.0, 1.0, 0.08 * alpha));
        }
        self.draw_line(inner_x, div2_y, inner_x + inner_w, div2_y, 1.0);

        if let Some(gh_rect) = layout.control_rect(HudControl::OpenGitHubButton) {
            let hover = hovered == Some(HudControl::OpenGitHubButton);
            if hover {
                self.fill_rounded(gh_rect, 5.0 * s, rgba(1.0, 1.0, 1.0, 0.08 * alpha));
            }
            self.draw_text(
                "Vitro Open Source ↗",
                &fmts.small,
                RectF::new(gh_rect.x + 4.0 * s, gh_rect.y, gh_rect.w * 0.68, gh_rect.h),
                if hover {
                    rgba(0.98, 0.99, 1.0, 0.98 * alpha)
                } else {
                    rgba(0.76, 0.79, 0.84, 0.90 * alpha)
                },
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            );
            self.draw_text(
                concat!("v", env!("CARGO_PKG_VERSION")),
                &fmts.mono,
                RectF::new(gh_rect.x, gh_rect.y, gh_rect.w - 4.0 * s, gh_rect.h),
                rgba(0.60, 0.63, 0.68, 0.88 * alpha),
                DWRITE_TEXT_ALIGNMENT_TRAILING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            );
        }

        if let Some(upd_rect) = layout.control_rect(HudControl::CheckUpdateButton) {
            let hover = hovered == Some(HudControl::CheckUpdateButton);
            let (label, highlight) = match &state.hud.update_status {
                UpdateStatus::Idle => ("Check for Updates".to_string(), false),
                UpdateStatus::Checking => ("Checking…".to_string(), false),
                UpdateStatus::UpToDate => ("Up to date · Check again".to_string(), false),
                UpdateStatus::Available { version, .. } => {
                    (format!("Install Update v{version}"), true)
                }
                UpdateStatus::Downloading { version } => (format!("Downloading v{version}…"), true),
                UpdateStatus::Installing { version } => (format!("Installing v{version}…"), true),
                UpdateStatus::Failed(_) => ("Retry Update Check".to_string(), false),
            };
            let bg = if highlight {
                rgba(1.0, 1.0, 1.0, if hover { 0.24 } else { 0.16 } * alpha)
            } else {
                rgba(1.0, 1.0, 1.0, if hover { 0.14 } else { 0.06 } * alpha)
            };
            self.fill_rounded(upd_rect, 6.0 * s, bg);
            if highlight {
                self.stroke_rounded(
                    upd_rect,
                    6.0 * s,
                    rgba(1.0, 1.0, 1.0, 0.34 * alpha),
                    1.0 * s,
                );
            }
            self.draw_text(
                &label,
                &fmts.small,
                upd_rect,
                rgba(0.95, 0.96, 0.98, 0.95 * alpha),
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            );
        }
    }

    // -----------------------------------------------------------------------
    // Centered Keybinds Cheat Sheet Modal
    // -----------------------------------------------------------------------
    fn draw_keybinds_modal(
        &self,
        modal: RectF,
        alpha: f32,
        layout: &HudLayout,
        hovered: Option<HudControl>,
    ) {
        let s = layout.dpi_scale;
        let pad = 14.0 * s;
        let ix = modal.x + pad;
        let iw = (modal.w - 2.0 * pad).max(100.0 * s);
        let fmts = self.formats.as_ref().unwrap();

        self.draw_text(
            "KEYBOARD SHORTCUTS",
            &fmts.small,
            RectF::new(ix, modal.y + pad, iw - 32.0 * s, 20.0 * s),
            rgba(0.66, 0.69, 0.75, 0.94 * alpha),
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        );

        if let Some(close_r) = layout.control_rect(HudControl::KeybindsCloseButton) {
            if hovered == Some(HudControl::KeybindsCloseButton) {
                self.fill_rounded(close_r, 6.0 * s, rgba(1.0, 1.0, 1.0, 0.14 * alpha));
            }
            self.draw_top_icon(
                HudControl::CloseButton,
                close_r,
                rgba(0.88, 0.90, 0.94, 0.92 * alpha),
                s,
            );
        }

        let div_y = modal.y + pad + 26.0 * s;
        unsafe {
            self.brush.SetColor(&rgba(1.0, 1.0, 1.0, 0.08 * alpha));
        }
        self.draw_line(ix, div_y, ix + iw, div_y, 1.0);

        let col_gap = 18.0 * s;
        let col_w = (iw - col_gap) * 0.5;
        let left_x = ix;
        let right_x = ix + col_w + col_gap;
        let start_y = div_y + 10.0 * s;

        let left_rows: &[(&str, &str)] = &[
            ("NAVIGATION & ZOOM", ""),
            ("Prev / Next Image", "← / →"),
            ("First / Last Image", "Home / End"),
            ("Zoom In / Out", "+ / -  or Wheel"),
            ("Fit to Window", "0"),
            ("Toggle Fit / 1:1", "Space / Dbl-Click"),
            ("Cycle Pan Mode", "W"),
            ("", ""),
            ("VIEW & FILE", ""),
            ("Rotate 90° CW / CCW", "Ctrl+R / Ctrl+Shift+R"),
            ("Flip Horiz / Vert", "Shift+H / Shift+V"),
            ("Copy / Paste Image", "Ctrl+C / Ctrl+V"),
            ("Copy File Path", "Ctrl+Shift+C"),
            ("Save As / Export", "Ctrl+S"),
            ("Print / Delete", "Ctrl+P / Del"),
        ];

        let right_rows: &[(&str, &str)] = &[
            ("WINDOW & UI", ""),
            ("UI Scale +/- / Reset", "Ctrl+Shift+ +/- / 0"),
            ("Toggle Settings", "Ctrl+,"),
            ("Toggle Filmstrip", "H"),
            ("Keybinds Cheat Sheet", "F1  or  ?"),
            ("Always on Top", "P"),
            ("Fullscreen", "F11"),
            ("Cycle Alpha Backdrop", "B"),
            ("Undo File Action", "Ctrl+Z"),
            ("", ""),
            ("GPU INSPECTOR", ""),
            ("Toggle Inspector", "I  or  Tab"),
            ("Copy Pixel HEX", "Shift+C"),
            ("Channels R/G/B/A/L", "R / G / B / A / L"),
            ("3×3 Seamless Tile", "T"),
            ("Mipmap Level", "[ / ]"),
            ("EV / Gamma Adjust", "Alt+↑↓ / Alt+←→"),
        ];

        let row_h = 19.5 * s;
        for (col_x, rows) in [(left_x, left_rows), (right_x, right_rows)] {
            for (idx, &(label, key)) in rows.iter().enumerate() {
                if label.is_empty() {
                    continue;
                }
                let ry = start_y + (idx as f32) * row_h;
                if ry + row_h > modal.bottom() - 8.0 * s {
                    break;
                }
                if key.is_empty() {
                    self.draw_text(
                        label,
                        &fmts.small,
                        RectF::new(col_x, ry, col_w, row_h),
                        rgba(0.60, 0.63, 0.68, 0.90 * alpha),
                        DWRITE_TEXT_ALIGNMENT_LEADING,
                        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                    );
                } else {
                    self.draw_text(
                        label,
                        &fmts.small,
                        RectF::new(col_x, ry, col_w * 0.50, row_h),
                        rgba(0.90, 0.92, 0.95, 0.92 * alpha),
                        DWRITE_TEXT_ALIGNMENT_LEADING,
                        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                    );
                    self.draw_text(
                        key,
                        &fmts.mono,
                        RectF::new(col_x + col_w * 0.44, ry, col_w * 0.56, row_h),
                        rgba(0.76, 0.79, 0.85, 0.92 * alpha),
                        DWRITE_TEXT_ALIGNMENT_TRAILING,
                        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                    );
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // Zoom Presets + Exact Percentage Input Popover
    // -----------------------------------------------------------------------
    fn draw_zoom_popover(
        &self,
        pop: RectF,
        alpha: f32,
        state: &AppState,
        layout: &HudLayout,
        hovered: Option<HudControl>,
    ) {
        let s = layout.dpi_scale;
        let pad = 10.0 * s;
        let ix = pop.x + pad;
        let iw = (pop.w - 2.0 * pad).max(40.0 * s);
        let fmts = self.formats.as_ref().unwrap();

        self.draw_text(
            "ZOOM",
            &fmts.small,
            RectF::new(ix, pop.y + pad - 2.0 * s, iw * 0.5, 16.0 * s),
            rgba(0.62, 0.65, 0.70, 0.92 * alpha),
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        );
        self.draw_text(
            "Type % · Enter",
            &fmts.small,
            RectF::new(ix + iw * 0.35, pop.y + pad - 2.0 * s, iw * 0.65, 16.0 * s),
            rgba(0.56, 0.59, 0.65, 0.85 * alpha),
            DWRITE_TEXT_ALIGNMENT_TRAILING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        );

        if let Some(ir) = layout.control_rect(HudControl::ZoomInputBox) {
            self.fill_rounded(ir, 6.0 * s, rgba(0.0, 0.0, 0.0, 0.34 * alpha));
            self.stroke_rounded(ir, 6.0 * s, rgba(1.0, 1.0, 1.0, 0.38 * alpha), 1.1 * s);
            let display = if state.hud.zoom_input_text.is_empty() {
                format!("{:.0}", state.camera.zoom_percent())
            } else {
                state.hud.zoom_input_text.clone()
            };
            self.draw_text(
                &format!("{display}|"),
                &fmts.mono,
                RectF::new(ir.x + 8.0 * s, ir.y, ir.w - 26.0 * s, ir.h),
                rgba(0.98, 0.99, 1.0, 0.98 * alpha),
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            );
            self.draw_text(
                "%",
                &fmts.mono,
                RectF::new(ir.x, ir.y, ir.w - 8.0 * s, ir.h),
                rgba(0.62, 0.65, 0.70, 0.90 * alpha),
                DWRITE_TEXT_ALIGNMENT_TRAILING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            );
        }

        let cur_pct = state.camera.zoom_percent().round() as u16;
        let is_fit = state.camera.mode() == ZoomMode::Fit;
        let items: [(HudControl, &str, bool); 6] = [
            (HudControl::ZoomPresetFit, "Fit", is_fit),
            (HudControl::ZoomPreset(25), "25%", !is_fit && cur_pct == 25),
            (HudControl::ZoomPreset(50), "50%", !is_fit && cur_pct == 50),
            (
                HudControl::ZoomPreset(100),
                "100%",
                !is_fit && cur_pct == 100,
            ),
            (
                HudControl::ZoomPreset(200),
                "200%",
                !is_fit && cur_pct == 200,
            ),
            (
                HudControl::ZoomPreset(400),
                "400%",
                !is_fit && cur_pct == 400,
            ),
        ];

        for (ctrl, label, active) in items {
            let Some(r) = layout.control_rect(ctrl) else {
                continue;
            };
            let hover = hovered == Some(ctrl);
            let bg = if active {
                rgba(1.0, 1.0, 1.0, 0.18 * alpha)
            } else if hover {
                rgba(1.0, 1.0, 1.0, 0.11 * alpha)
            } else {
                rgba(1.0, 1.0, 1.0, 0.05 * alpha)
            };
            self.fill_rounded(r, 6.0 * s, bg);
            if active {
                self.stroke_rounded(r, 6.0 * s, rgba(1.0, 1.0, 1.0, 0.30 * alpha), 1.0 * s);
            }
            self.draw_text(
                label,
                &fmts.small,
                r,
                rgba(0.95, 0.96, 0.98, if active { 0.98 } else { 0.86 } * alpha),
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            );
        }
    }

    // -----------------------------------------------------------------------
    // Subtle Hover Tooltips (Icon Buttons + Filmstrip Thumbnail Filename)
    // -----------------------------------------------------------------------
    fn draw_hover_tooltip(
        &self,
        state: &AppState,
        layout: &HudLayout,
        hovered: Option<HudControl>,
    ) {
        let Some(ctrl) = hovered else {
            return;
        };
        let Some(anchor) = layout.control_rect(ctrl) else {
            return;
        };

        // Filmstrip thumbnails show filename immediately; icon buttons show after a brief 350ms dwell.
        let (label, prefer_above): (String, bool) = match ctrl {
            HudControl::FilmstripItem(idx) => {
                let Some(name) = state
                    .folder
                    .entries()
                    .get(idx)
                    .and_then(|p| p.file_name())
                    .map(|n| n.to_string_lossy().into_owned())
                else {
                    return;
                };
                (name, true)
            }
            _ => {
                if state.hud.hover_dwell_sec < 0.35 {
                    return;
                }
                let text = match ctrl {
                    HudControl::DeleteButton => ("Delete (Del)", false),
                    HudControl::CopyButton => ("Copy Image (Ctrl+C)", false),
                    HudControl::SaveExportButton => ("Save As / Export (Ctrl+S)", false),
                    HudControl::PrintButton => ("Print (Ctrl+P)", false),
                    HudControl::PinButton => ("Pin on Top (P)", false),
                    HudControl::MinimizeButton => ("Minimize", false),
                    HudControl::MaximizeButton => ("Maximize / Restore", false),
                    HudControl::CloseButton => ("Close", false),
                    HudControl::SettingsButton => ("Settings (Ctrl+,)", false),
                    HudControl::FilmstripToggle => ("Filmstrip (H)", true),
                    HudControl::InspectorButton => ("GPU Inspector (I)", true),
                    HudControl::FitToWindowButton => ("Fit to Window (0)", true),
                    HudControl::ZoomToggle | HudControl::CtxZoomReset => ("Zoom Presets", true),
                    HudControl::BackdropCycle => ("Cycle Backdrop (B)", true),
                    _ => return,
                };
                (text.0.to_string(), text.1)
            }
        };

        let s = layout.dpi_scale;
        let fmts = self.formats.as_ref().unwrap();
        let vp_w = state.viewport.width.max(1.0);
        let vp_h = state.viewport.height.max(1.0);
        let pad_x = 8.0 * s;
        let tip_h = 22.0 * s;
        let tip_w = ((label.chars().count() as f32) * 5.8 * s + pad_x * 2.0)
            .clamp(56.0 * s, (vp_w - 24.0 * s).max(56.0 * s));

        let raw_x = anchor.x + (anchor.w - tip_w) * 0.5;
        let tip_x = raw_x.clamp(8.0 * s, (vp_w - 8.0 * s - tip_w).max(8.0 * s));
        let tip_y = if prefer_above {
            (anchor.y - tip_h - 6.0 * s).max(8.0 * s)
        } else {
            (anchor.bottom() + 6.0 * s).min((vp_h - tip_h - 8.0 * s).max(8.0 * s))
        };
        let tip = RectF::new(tip_x, tip_y, tip_w, tip_h);

        let bg = match layout.theme {
            UiTheme::Discord => rgba(0.08, 0.085, 0.098, 0.96),
            UiTheme::Onyx => rgba(0.03, 0.032, 0.038, 0.96),
        };
        self.fill_rounded(tip, 6.0 * s, bg);
        self.stroke_rounded(tip, 6.0 * s, rgba(1.0, 1.0, 1.0, 0.14), 1.0 * s);
        self.draw_text(
            &label,
            &fmts.small,
            RectF::new(tip.x + 4.0 * s, tip.y, (tip.w - 8.0 * s).max(10.0), tip.h),
            rgba(0.95, 0.96, 0.98, 0.96),
            DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        );
    }

    // -----------------------------------------------------------------------
    // Right-Click Frosted Context Menu (Zoom, View Transforms, OS Actions)
    // -----------------------------------------------------------------------
    fn draw_context_menu(
        &self,
        menu: RectF,
        alpha: f32,
        state: &AppState,
        layout: &HudLayout,
        hovered: Option<HudControl>,
    ) {
        let s = layout.dpi_scale;
        let pad = 10.0 * s;
        let ix = menu.x + pad;
        let iw = (menu.w - 2.0 * pad).max(40.0 * s);
        let fmts = self.formats.as_ref().unwrap();

        // 1. Zoom header + live % reset + log-scale zoom slider
        let mut y = menu.y + pad;
        self.draw_text(
            "ZOOM",
            &fmts.small,
            RectF::new(ix, y, iw - 60.0 * s, 18.0 * s),
            rgba(0.60, 0.63, 0.68, 0.90 * alpha),
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        );
        if let Some(zr) = layout.control_rect(HudControl::CtxZoomReset) {
            if hovered == Some(HudControl::CtxZoomReset) {
                self.fill_rounded(zr, 5.0 * s, rgba(1.0, 1.0, 1.0, 0.12 * alpha));
            }
            let zlabel = format!("{:.0}%", state.camera.zoom_percent());
            self.draw_text(
                &zlabel,
                &fmts.mono,
                zr,
                rgba(0.92, 0.94, 0.96, 0.94 * alpha),
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            );
        }

        let track = layout.ctx_zoom_slider_track;
        let zoom = state.camera.target_zoom().clamp(0.1, 8.0);
        let zt = ((zoom / 0.1).ln() / (8.0f32 / 0.1).ln()).clamp(0.0, 1.0);
        let bar_h = 4.0 * s;
        let bar_y = track.y + (track.h - bar_h) * 0.5;
        self.fill_rounded(
            RectF::new(track.x, bar_y, track.w, bar_h),
            bar_h * 0.5,
            rgba(1.0, 1.0, 1.0, 0.15 * alpha),
        );
        self.fill_rounded(
            RectF::new(track.x, bar_y, (track.w * zt).max(bar_h), bar_h),
            bar_h * 0.5,
            rgba(0.92, 0.94, 0.96, 0.88 * alpha),
        );
        unsafe {
            self.brush.SetColor(&rgba(0.98, 0.98, 1.0, 0.98 * alpha));
            self.ctx.FillEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F {
                        x: track.x + track.w * zt,
                        y: track.y + track.h * 0.5,
                    },
                    radiusX: if hovered == Some(HudControl::CtxZoomSlider) {
                        6.0 * s
                    } else {
                        5.0 * s
                    },
                    radiusY: if hovered == Some(HudControl::CtxZoomSlider) {
                        6.0 * s
                    } else {
                        5.0 * s
                    },
                },
                &self.brush,
            );
        }
        y += 44.0 * s;

        // Divider + VIEW section
        unsafe {
            self.brush.SetColor(&rgba(1.0, 1.0, 1.0, 0.08 * alpha));
        }
        self.draw_line(ix, y, ix + iw, y, 1.0);
        y += 4.0 * s;

        self.draw_text(
            "VIEW",
            &fmts.small,
            RectF::new(ix, y, iw, 16.0 * s),
            rgba(0.60, 0.63, 0.68, 0.90 * alpha),
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        );

        let view_btns = [
            (HudControl::CtxRotateCcw90, "↺  90° CCW"),
            (HudControl::CtxRotateCw90, "↻  90° CW"),
            (HudControl::CtxRotate180, "↻  Rotate 180°"),
            (HudControl::CtxFlipH, "⇄  Flip H"),
            (HudControl::CtxFlipV, "⇅  Flip V"),
        ];
        for (ctrl, label) in view_btns {
            let Some(rect) = layout.control_rect(ctrl) else {
                continue;
            };
            let is_hover = hovered == Some(ctrl);
            self.fill_rounded(
                rect,
                6.0 * s,
                rgba(1.0, 1.0, 1.0, if is_hover { 0.16 } else { 0.06 } * alpha),
            );
            self.draw_text(
                label,
                &fmts.small,
                rect,
                rgba(0.93, 0.95, 0.97, 0.94 * alpha),
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            );
        }

        // Divider above OS actions
        if let Some(copy_r) = layout.control_rect(HudControl::CtxCopy) {
            let div_y = copy_r.y - 6.0 * s;
            unsafe {
                self.brush.SetColor(&rgba(1.0, 1.0, 1.0, 0.08 * alpha));
            }
            self.draw_line(ix, div_y, ix + iw, div_y, 1.0);
        }

        // Divider above Delete
        if let Some(del_r) = layout.control_rect(HudControl::CtxDelete) {
            let div_y = del_r.y - 5.0 * s;
            unsafe {
                self.brush.SetColor(&rgba(1.0, 1.0, 1.0, 0.08 * alpha));
            }
            self.draw_line(ix, div_y, ix + iw, div_y, 1.0);
        }

        let rows = [
            (HudControl::CtxCopy, "Copy", "Ctrl+C", false),
            (HudControl::CtxShowInFolder, "Show in Folder", "", false),
            (
                HudControl::CtxSetWallpaper,
                "Set as Desktop Wallpaper",
                "",
                false,
            ),
            (HudControl::CtxDelete, "Delete", "Del", true),
        ];
        for (ctrl, label, shortcut, is_destructive) in rows {
            let Some(rect) = layout.control_rect(ctrl) else {
                continue;
            };
            let is_hover = hovered == Some(ctrl);
            if is_hover {
                let bg = if is_destructive {
                    rgba(0.88, 0.24, 0.30, 0.30 * alpha)
                } else {
                    rgba(1.0, 1.0, 1.0, 0.12 * alpha)
                };
                self.fill_rounded(rect, 6.0 * s, bg);
            }
            let fg = if is_destructive && is_hover {
                rgba(1.0, 0.72, 0.74, 0.98 * alpha)
            } else {
                rgba(0.93, 0.95, 0.97, 0.94 * alpha)
            };
            self.draw_text(
                label,
                &fmts.body,
                RectF::new(rect.x + 8.0 * s, rect.y, rect.w - 50.0 * s, rect.h),
                fg,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            );
            if !shortcut.is_empty() {
                self.draw_text(
                    shortcut,
                    &fmts.small,
                    RectF::new(rect.x, rect.y, rect.w - 8.0 * s, rect.h),
                    rgba(0.58, 0.61, 0.66, 0.85 * alpha),
                    DWRITE_TEXT_ALIGNMENT_TRAILING,
                    DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                );
            }
        }
    }

    // -----------------------------------------------------------------------
    // Very Narrow Full-Width Bottom Status Bar
    // -----------------------------------------------------------------------
    fn draw_bottom_pill(
        &self,
        pill: RectF,
        alpha: f32,
        state: &AppState,
        layout: &HudLayout,
        hovered: Option<HudControl>,
    ) {
        let s = layout.dpi_scale;
        let fmts = self.formats.as_ref().unwrap();

        // Left side: File type · Dimensions · File Size (+ active channel if swizzled)
        let status_text = if let Some(m) = &state.active_image {
            let size_str = format_file_size(m.file_size_bytes);
            let ch_suffix = if state.inspector.channel_mode != ChannelMode::Rgb {
                format!("   ·   CH: {}", state.inspector.channel_mode.label())
            } else {
                String::new()
            };
            if m.file_size_bytes > 0 {
                format!(
                    "{}   ·   {} × {}   ·   {}{ch_suffix}",
                    m.container.display_name(),
                    m.width,
                    m.height,
                    size_str
                )
            } else {
                format!(
                    "{}   ·   {} × {}{ch_suffix}",
                    m.container.display_name(),
                    m.width,
                    m.height
                )
            }
        } else {
            "Drop an image or press Ctrl+V to open".to_string()
        };

        let left_limit = layout
            .control_rect(HudControl::BackdropCycle)
            .or_else(|| layout.control_rect(HudControl::FilmstripToggle))
            .or_else(|| layout.control_rect(HudControl::InspectorButton))
            .map(|r| r.x - 10.0 * s)
            .unwrap_or(pill.right() - 120.0 * s);
        let text_x = pill.x + 12.0 * s;
        let text_w = (left_limit - text_x).max(40.0 * s);
        self.draw_text(
            &status_text,
            &fmts.small,
            RectF::new(text_x, pill.y, text_w, pill.h),
            rgba(0.84, 0.88, 0.96, 0.90 * alpha),
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        );

        // Right side: Backdrop pill, Inspector toggle icon, Zoom % / Fit toggle
        if let Some(rect) = layout.control_rect(HudControl::BackdropCycle) {
            let is_hover = hovered == Some(HudControl::BackdropCycle);
            if is_hover {
                self.fill_rounded(rect, 5.0 * s, rgba(1.0, 1.0, 1.0, 0.14 * alpha));
            }
            self.draw_text(
                state.hud.backdrop.label(),
                &fmts.small,
                rect,
                rgba(0.84, 0.88, 0.96, 0.88 * alpha),
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            );
        }

        if let Some(rect) = layout.control_rect(HudControl::FilmstripToggle) {
            let active = state.hud.filmstrip_open;
            let is_hover = hovered == Some(HudControl::FilmstripToggle);
            if active || is_hover {
                let fill = if active {
                    rgba(1.0, 1.0, 1.0, 0.18 * alpha)
                } else {
                    rgba(1.0, 1.0, 1.0, 0.12 * alpha)
                };
                self.fill_rounded(rect, 5.0 * s, fill);
            }
            let col = if active {
                rgba(1.0, 1.0, 1.0, 0.98 * alpha)
            } else {
                rgba(0.86, 0.88, 0.91, 0.88 * alpha)
            };
            self.draw_top_icon(HudControl::FilmstripToggle, rect, col, s);
        }

        if let Some(rect) = layout.control_rect(HudControl::InspectorButton) {
            let active = state.inspector.open;
            let is_hover = hovered == Some(HudControl::InspectorButton);
            if active || is_hover {
                let fill = if active {
                    rgba(1.0, 1.0, 1.0, 0.18 * alpha)
                } else {
                    rgba(1.0, 1.0, 1.0, 0.12 * alpha)
                };
                self.fill_rounded(rect, 5.0 * s, fill);
            }
            let col = if active {
                rgba(1.0, 1.0, 1.0, 0.98 * alpha)
            } else {
                rgba(0.86, 0.88, 0.91, 0.88 * alpha)
            };
            self.draw_top_icon(HudControl::InspectorButton, rect, col, s);
        }

        if let Some(rect) = layout.control_rect(HudControl::FitToWindowButton) {
            let active = state.camera.mode() == ZoomMode::Fit;
            let is_hover = hovered == Some(HudControl::FitToWindowButton);
            if active || is_hover {
                let fill = if active {
                    rgba(1.0, 1.0, 1.0, 0.18 * alpha)
                } else {
                    rgba(1.0, 1.0, 1.0, 0.12 * alpha)
                };
                self.fill_rounded(rect, 5.0 * s, fill);
            }
            let col = if active {
                rgba(1.0, 1.0, 1.0, 0.98 * alpha)
            } else {
                rgba(0.86, 0.88, 0.91, 0.88 * alpha)
            };
            self.draw_top_icon(HudControl::FitToWindowButton, rect, col, s);
        }

        if let Some(rect) = layout.control_rect(HudControl::ZoomToggle) {
            let is_hover = hovered == Some(HudControl::ZoomToggle);
            let bg = if is_hover {
                rgba(1.0, 1.0, 1.0, 0.16 * alpha)
            } else {
                rgba(1.0, 1.0, 1.0, 0.06 * alpha)
            };
            self.fill_rounded(rect, 5.0 * s, bg);
            let zoom_label = format!("{:.0}%", state.camera.zoom_percent());
            self.draw_text(
                &zoom_label,
                &fmts.mono,
                rect,
                rgba(0.95, 0.97, 1.0, 0.94 * alpha),
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            );
        }
    }

    // -----------------------------------------------------------------------
    // Left / Right Hover Edge Arrows on Canvas (mathematically centered vector chevrons)
    // -----------------------------------------------------------------------
    fn draw_edge_arrows(&self, layout: &HudLayout, hovered: Option<HudControl>) {
        let alpha = layout.arrow_opacity;
        if alpha <= 0.01 {
            return;
        }
        let s = layout.dpi_scale;
        let stroke = (1.6 * s).max(1.25);
        for (opt_rect, ctrl, is_left) in [
            (layout.left_arrow, HudControl::PrevImage, true),
            (layout.right_arrow, HudControl::NextImage, false),
        ] {
            if let Some(rect) = opt_rect {
                let is_hover = hovered == Some(ctrl);
                if is_hover {
                    self.fill_rounded(rect, 8.0 * s, rgba(1.0, 1.0, 1.0, 0.14 * alpha));
                }
                let col = rgba(0.95, 0.96, 0.98, if is_hover { 1.0 } else { 0.84 } * alpha);
                unsafe {
                    self.brush.SetColor(&col);
                }
                let cx = rect.x + rect.w * 0.5;
                let cy = rect.y + rect.h * 0.5;
                let dx = 3.2 * s;
                let dy = 5.5 * s;
                if is_left {
                    self.draw_line(cx + dx * 0.7, cy - dy, cx - dx, cy, stroke);
                    self.draw_line(cx - dx, cy, cx + dx * 0.7, cy + dy, stroke);
                } else {
                    self.draw_line(cx - dx * 0.7, cy - dy, cx + dx, cy, stroke);
                    self.draw_line(cx + dx, cy, cx - dx * 0.7, cy + dy, stroke);
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // Toggleable Bottom Filmstrip Thumbnail Strip
    // -----------------------------------------------------------------------
    fn get_or_create_thumb_bitmap(
        &mut self,
        path: &PathBuf,
        thumb: &FilmstripThumb,
        live_thumbs: &HashMap<PathBuf, std::sync::Arc<FilmstripThumb>>,
    ) -> Option<ID2D1Bitmap1> {
        if let Some(bmp) = self.thumb_bitmaps.get(path) {
            return Some(bmp.clone());
        }
        if self.thumb_bitmaps.len() >= 96 {
            self.thumb_bitmaps
                .retain(|k, _| live_thumbs.contains_key(k));
            if self.thumb_bitmaps.len() >= 96 {
                self.thumb_bitmaps.clear();
            }
        }
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_R8G8B8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
            ..Default::default()
        };
        let size = D2D_SIZE_U {
            width: thumb.width,
            height: thumb.height,
        };
        let pitch = thumb.width * 4;
        // Premultiply alpha for clean D2D compositing
        let mut premul = thumb.rgba8.clone();
        for px in premul.as_chunks_mut::<4>().0 {
            let a = px[3] as u16;
            if a < 255 {
                px[0] = ((px[0] as u16 * a) / 255) as u8;
                px[1] = ((px[1] as u16 * a) / 255) as u8;
                px[2] = ((px[2] as u16 * a) / 255) as u8;
            }
        }
        let bmp = unsafe {
            self.ctx
                .CreateBitmap(size, Some(premul.as_ptr().cast()), pitch, &props)
                .ok()?
        };
        self.thumb_bitmaps.insert(path.clone(), bmp.clone());
        Some(bmp)
    }

    fn draw_filmstrip(
        &mut self,
        fs_bar: RectF,
        alpha: f32,
        state: &AppState,
        layout: &HudLayout,
        hovered: Option<HudControl>,
    ) {
        if alpha <= 0.01 {
            return;
        }
        let s = layout.dpi_scale;
        let clip_r = D2D_RECT_F {
            left: fs_bar.x + 6.0 * s,
            top: fs_bar.y + 4.0 * s,
            right: fs_bar.right() - 6.0 * s,
            bottom: fs_bar.bottom() - 4.0 * s,
        };
        unsafe {
            self.ctx
                .PushAxisAlignedClip(&clip_r, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        }

        let active_idx = state.folder.current_index();
        let entries = state.folder.entries();
        for &(idx, rect) in &layout.filmstrip_items {
            let is_active = active_idx == Some(idx);
            let is_hover = hovered == Some(HudControl::FilmstripItem(idx));

            // Base slot card
            self.fill_rounded(
                rect,
                5.0 * s,
                rgba(1.0, 1.0, 1.0, if is_active { 0.14 } else { 0.06 } * alpha),
            );

            if let Some(path) = entries.get(idx) {
                if let Some(thumb) = state.filmstrip_thumbs.get(path) {
                    if let Some(bmp) =
                        self.get_or_create_thumb_bitmap(path, thumb, &state.filmstrip_thumbs)
                    {
                        let inset = if is_active { 2.0 * s } else { 1.0 * s };
                        let dst = D2D_RECT_F {
                            left: rect.x + inset,
                            top: rect.y + inset,
                            right: rect.right() - inset,
                            bottom: rect.bottom() - inset,
                        };
                        unsafe {
                            self.ctx.DrawBitmap(
                                &bmp,
                                Some(&dst),
                                if is_active || is_hover {
                                    alpha
                                } else {
                                    0.80 * alpha
                                },
                                D2D1_INTERPOLATION_MODE_LINEAR,
                                None,
                                None,
                            );
                        }
                    }
                }
            }

            if is_active {
                self.stroke_rounded(rect, 5.0 * s, rgba(0.98, 0.99, 1.0, 0.94 * alpha), 1.8 * s);
            } else if is_hover {
                self.stroke_rounded(rect, 5.0 * s, rgba(1.0, 1.0, 1.0, 0.45 * alpha), 1.2 * s);
            }
        }

        unsafe {
            self.ctx.PopAxisAlignedClip();
        }
    }

    // -----------------------------------------------------------------------
    // Compact Squarish Glass Toast Notification (optional circular countdown + Undo button)
    // -----------------------------------------------------------------------
    fn draw_toast(
        &self,
        pill: RectF,
        alpha: f32,
        toast: &ToastMessage,
        layout: &HudLayout,
        hovered: Option<HudControl>,
    ) {
        let s = layout.dpi_scale;
        let fmts = self.formats.as_ref().unwrap();
        let text_col = match toast.kind {
            ToastKind::Error => rgba(1.0, 0.76, 0.78, 0.96 * alpha),
            _ => rgba(0.94, 0.95, 0.97, 0.96 * alpha),
        };

        if toast.undo_action {
            // 1. Small circular countdown progress ring on the left
            let progress = (toast.remaining_sec / toast.total_sec.max(0.01)).clamp(0.0, 1.0);
            let cx = pill.x + 15.0 * s;
            let cy = pill.y + pill.h * 0.5;
            let r = 6.2 * s;
            let stroke = (1.6 * s).max(1.2);
            unsafe {
                self.brush.SetColor(&rgba(1.0, 1.0, 1.0, 0.16 * alpha));
                self.ctx.DrawEllipse(
                    &D2D1_ELLIPSE {
                        point: D2D_POINT_2F { x: cx, y: cy },
                        radiusX: r,
                        radiusY: r,
                    },
                    &self.brush,
                    stroke,
                    None,
                );
            }
            if progress > 0.01 {
                let segments = 24usize;
                let max_angle = progress * std::f32::consts::TAU;
                if let Ok(geom) = unsafe { self.factory.CreatePathGeometry() } {
                    if let Ok(sink) = unsafe { geom.Open() } {
                        let start_angle = -std::f32::consts::FRAC_PI_2;
                        let p0 = D2D_POINT_2F {
                            x: cx + start_angle.cos() * r,
                            y: cy + start_angle.sin() * r,
                        };
                        unsafe {
                            sink.BeginFigure(p0, D2D1_FIGURE_BEGIN_HOLLOW);
                            for i in 1..=segments {
                                let a = start_angle + max_angle * (i as f32 / segments as f32);
                                sink.AddLine(D2D_POINT_2F {
                                    x: cx + a.cos() * r,
                                    y: cy + a.sin() * r,
                                });
                            }
                            sink.EndFigure(D2D1_FIGURE_END_OPEN);
                            let _ = sink.Close();
                            self.brush.SetColor(&rgba(0.95, 0.96, 0.98, 0.92 * alpha));
                            self.ctx.DrawGeometry(&geom, &self.brush, stroke, None);
                        }
                    }
                }
            }

            // 2. Message text
            let btn_rect = layout.control_rect(HudControl::ToastUndoButton);
            let right_edge = btn_rect
                .map(|b| b.x - 6.0 * s)
                .unwrap_or(pill.right() - 10.0 * s);
            let text_x = pill.x + 28.0 * s;
            self.draw_text(
                &toast.text,
                &fmts.small,
                RectF::new(text_x, pill.y, (right_edge - text_x).max(10.0), pill.h),
                text_col,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            );

            // 3. Clickable squarish Undo button
            if let Some(br) = btn_rect {
                let hover = hovered == Some(HudControl::ToastUndoButton);
                self.fill_rounded(
                    br,
                    5.0 * s,
                    rgba(1.0, 1.0, 1.0, if hover { 0.22 } else { 0.12 } * alpha),
                );
                self.stroke_rounded(br, 5.0 * s, rgba(1.0, 1.0, 1.0, 0.24 * alpha), 1.0 * s);
                self.draw_text(
                    "Undo",
                    &fmts.small,
                    br,
                    rgba(0.98, 0.99, 1.0, 0.98 * alpha),
                    DWRITE_TEXT_ALIGNMENT_CENTER,
                    DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                );
            }
        } else {
            let text_rect = RectF::new(
                pill.x + 8.0 * s,
                pill.y,
                (pill.w - 16.0 * s).max(10.0),
                pill.h,
            );
            self.draw_text(
                &toast.text,
                &fmts.small,
                text_rect,
                text_col,
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            );
        }
    }

    // -----------------------------------------------------------------------
    // Phase 2 Option 2 Frosted Glass Inspector Drawer (300px)
    // -----------------------------------------------------------------------
    fn draw_inspector_drawer(
        &self,
        drawer: RectF,
        alpha: f32,
        state: &AppState,
        layout: &HudLayout,
        hovered: Option<HudControl>,
    ) {
        let s = layout.dpi_scale;
        let pad = 14.0 * s;
        let scroll = layout.inspector_scroll_offset;
        let inner_x = drawer.x + pad;
        let inner_w = (drawer.w
            - 2.0 * pad
            - if layout.inspector_max_scroll > 0.5 {
                6.0 * s
            } else {
                0.0
            })
        .max(40.0 * s);
        let fmts = self.formats.as_ref().unwrap();

        let clip_r = D2D_RECT_F {
            left: drawer.x + 2.0 * s,
            top: drawer.y + 4.0 * s,
            right: drawer.right() - 2.0 * s,
            bottom: drawer.bottom() - 4.0 * s,
        };
        unsafe {
            self.ctx
                .PushAxisAlignedClip(&clip_r, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        }

        // Header + Reset pill
        self.draw_text(
            "GPU INSPECTOR",
            &fmts.small,
            RectF::new(
                inner_x,
                drawer.y + pad - scroll,
                inner_w - 60.0 * s,
                22.0 * s,
            ),
            rgba(0.62, 0.65, 0.70, 0.92 * alpha),
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        );
        if let Some(reset_rect) = layout.control_rect(HudControl::ResetInspector) {
            let hover = hovered == Some(HudControl::ResetInspector);
            self.fill_rounded(
                reset_rect,
                6.0 * s,
                rgba(1.0, 1.0, 1.0, if hover { 0.18 } else { 0.08 } * alpha),
            );
            self.draw_text(
                "Reset",
                &fmts.small,
                reset_rect,
                rgba(0.94, 0.96, 1.0, 0.90 * alpha),
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            );
        }

        // 1. Live GPU Histogram card + Direct2D RGB/Luma overlapping curves
        self.draw_histogram_card(
            layout.histogram_rect,
            state.inspector.histogram.as_ref(),
            alpha,
            s,
        );

        // 2. Channels Section
        let ch_label_y = layout.histogram_rect.bottom() + 10.0 * s;
        self.draw_text(
            "CHANNELS",
            &fmts.small,
            RectF::new(inner_x, ch_label_y, inner_w, 16.0 * s),
            rgba(0.72, 0.76, 0.84, 0.78 * alpha),
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        );
        for mode in [
            ChannelMode::Rgb,
            ChannelMode::Red,
            ChannelMode::Green,
            ChannelMode::Blue,
            ChannelMode::Alpha,
            ChannelMode::Luma,
        ] {
            let ctrl = HudControl::ChannelPill(mode);
            let Some(rect) = layout.control_rect(ctrl) else {
                continue;
            };
            let active = state.inspector.channel_mode == mode;
            let hover = hovered == Some(ctrl);
            let active_tint = match mode {
                ChannelMode::Red => rgba(0.96, 0.30, 0.36, 0.38 * alpha),
                ChannelMode::Green => rgba(0.28, 0.86, 0.48, 0.36 * alpha),
                ChannelMode::Blue => rgba(0.32, 0.62, 0.98, 0.40 * alpha),
                _ => rgba(0.42, 0.80, 0.98, 0.32 * alpha),
            };
            let bg = if active {
                active_tint
            } else if hover {
                rgba(1.0, 1.0, 1.0, 0.14 * alpha)
            } else {
                rgba(1.0, 1.0, 1.0, 0.06 * alpha)
            };
            self.fill_rounded(rect, 6.0 * s, bg);
            if active {
                self.stroke_rounded(rect, 6.0 * s, rgba(1.0, 1.0, 1.0, 0.40 * alpha), 1.0 * s);
            }
            self.draw_text(
                mode.label(),
                &fmts.small,
                rect,
                rgba(0.96, 0.98, 1.0, 0.94 * alpha),
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            );
        }

        // 3. EV Exposure & Gamma Glass Sliders
        let ev_t = ((state.inspector.ev_exposure - vitro_core::InspectorState::MIN_EV)
            / (vitro_core::InspectorState::MAX_EV - vitro_core::InspectorState::MIN_EV))
            .clamp(0.0, 1.0);
        self.draw_slider(
            "Exposure (EV)",
            &format!("{:+.2} EV", state.inspector.ev_exposure),
            layout.ev_slider_track,
            ev_t,
            hovered == Some(HudControl::EvSlider),
            alpha,
            s,
        );

        let gamma_t = ((state.inspector.gamma - vitro_core::InspectorState::MIN_GAMMA)
            / (vitro_core::InspectorState::MAX_GAMMA - vitro_core::InspectorState::MIN_GAMMA))
            .clamp(0.0, 1.0);
        self.draw_slider(
            "Gamma",
            &format!("{:.2} γ", state.inspector.gamma),
            layout.gamma_slider_track,
            gamma_t,
            hovered == Some(HudControl::GammaSlider),
            alpha,
            s,
        );

        // 4. Tone Map Pills
        for tm in [
            ToneMapMode::Passthrough,
            ToneMapMode::Clip,
            ToneMapMode::Reinhard,
            ToneMapMode::Aces,
        ] {
            let ctrl = HudControl::ToneMapPill(tm);
            let Some(rect) = layout.control_rect(ctrl) else {
                continue;
            };
            let active = state.inspector.tone_map == tm;
            let hover = hovered == Some(ctrl);
            let bg = if active {
                rgba(0.42, 0.80, 0.98, 0.30 * alpha)
            } else if hover {
                rgba(1.0, 1.0, 1.0, 0.14 * alpha)
            } else {
                rgba(1.0, 1.0, 1.0, 0.06 * alpha)
            };
            self.fill_rounded(rect, 6.0 * s, bg);
            if active {
                self.stroke_rounded(rect, 6.0 * s, rgba(0.48, 0.86, 1.0, 0.55 * alpha), 1.0 * s);
            }
            self.draw_text(
                tm.label(),
                &fmts.small,
                rect,
                rgba(0.95, 0.97, 1.0, 0.92 * alpha),
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            );
        }

        // 5. Texture Tools: Mipmap Scrubber + 3x3 Tiling + Pixel Grid
        if let (Some(prev_r), Some(next_r)) = (
            layout.control_rect(HudControl::MipPrev),
            layout.control_rect(HudControl::MipNext),
        ) {
            self.draw_text(
                "TEXTURE TOOLS",
                &fmts.small,
                RectF::new(inner_x, prev_r.y - 16.0 * s, inner_w, 16.0 * s),
                rgba(0.72, 0.76, 0.84, 0.78 * alpha),
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            );

            let mip_bar = RectF::new(prev_r.x, prev_r.y, next_r.right() - prev_r.x, prev_r.h);
            self.fill_rounded(mip_bar, 6.0 * s, rgba(0.0, 0.0, 0.0, 0.24 * alpha));

            for (ctrl, rect, sym) in [
                (HudControl::MipPrev, prev_r, "‹"),
                (HudControl::MipNext, next_r, "›"),
            ] {
                let hover = hovered == Some(ctrl);
                if hover {
                    self.fill_rounded(rect, 6.0 * s, rgba(1.0, 1.0, 1.0, 0.16 * alpha));
                }
                self.draw_text(
                    sym,
                    &fmts.title,
                    rect,
                    rgba(0.95, 0.97, 1.0, 0.90 * alpha),
                    DWRITE_TEXT_ALIGNMENT_CENTER,
                    DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                );
            }

            let mip_label = format!(
                "Mip {} / {}",
                state.inspector.mip_level, state.inspector.max_mip_level
            );
            let center_r = RectF::new(
                prev_r.right(),
                prev_r.y,
                (next_r.x - prev_r.right()).max(10.0),
                prev_r.h,
            );
            self.draw_text(
                &mip_label,
                &fmts.mono,
                center_r,
                rgba(0.94, 0.96, 1.0, 0.92 * alpha),
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            );
        }

        let grid_active = state.inspector.effective_pixel_grid(state.camera.zoom());
        for (ctrl, label, active) in [
            (
                HudControl::TilingToggle,
                "3×3 Tile (T)",
                state.inspector.tiling_3x3,
            ),
            (HudControl::PixelGridToggle, "Pixel Grid", grid_active),
        ] {
            let Some(rect) = layout.control_rect(ctrl) else {
                continue;
            };
            let hover = hovered == Some(ctrl);
            let bg = if active {
                rgba(0.42, 0.80, 0.98, 0.30 * alpha)
            } else if hover {
                rgba(1.0, 1.0, 1.0, 0.14 * alpha)
            } else {
                rgba(1.0, 1.0, 1.0, 0.06 * alpha)
            };
            self.fill_rounded(rect, 6.0 * s, bg);
            if active {
                self.stroke_rounded(rect, 6.0 * s, rgba(0.48, 0.86, 1.0, 0.55 * alpha), 1.0 * s);
            }
            self.draw_text(
                label,
                &fmts.small,
                rect,
                rgba(0.95, 0.97, 1.0, 0.92 * alpha),
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            );
        }

        // 6. Live Cursor Pixel Probe Card
        self.draw_probe_card(layout.probe_card_rect, state, alpha, s);

        // 7. File & EXIF Metadata Rows
        if layout.metadata_rect.h > 20.0 * s {
            self.draw_metadata_rows(layout.metadata_rect, state, alpha, s);
        }

        unsafe {
            self.ctx.PopAxisAlignedClip();
        }

        // Subtle vertical scrollbar thumb when Inspector content exceeds drawer height
        if layout.inspector_max_scroll > 0.5 {
            let track_top = drawer.y + 10.0 * s;
            let track_h = (drawer.h - 20.0 * s).max(20.0 * s);
            let total_h = track_h + layout.inspector_max_scroll;
            let thumb_h = ((track_h / total_h) * track_h).clamp(24.0 * s, track_h);
            let t = (layout.inspector_scroll_offset / layout.inspector_max_scroll).clamp(0.0, 1.0);
            let thumb_y = track_top + (track_h - thumb_h) * t;
            let thumb_w = 3.5 * s;
            self.fill_rounded(
                RectF::new(drawer.right() - 7.0 * s, thumb_y, thumb_w, thumb_h),
                thumb_w * 0.5,
                rgba(1.0, 1.0, 1.0, 0.28 * alpha),
            );
        }
    }

    fn draw_histogram_card(&self, rect: RectF, hist: Option<&HistogramData>, alpha: f32, s: f32) {
        self.fill_rounded(rect, 8.0 * s, rgba(0.03, 0.035, 0.05, 0.52 * alpha));
        self.stroke_rounded(rect, 8.0 * s, rgba(1.0, 1.0, 1.0, 0.10 * alpha), 1.0 * s);

        let Some(h) = hist else {
            let fmts = self.formats.as_ref().unwrap();
            self.draw_text(
                "Histogram pending…",
                &fmts.small,
                rect,
                rgba(0.68, 0.72, 0.80, 0.65 * alpha),
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            );
            return;
        };

        let inset = 4.0 * s;
        let plot = RectF::new(
            rect.x + inset,
            rect.y + inset,
            (rect.w - 2.0 * inset).max(4.0),
            (rect.h - 2.0 * inset).max(4.0),
        );

        // Lightly smooth interior bins [0..256] (eliminates 8-bit EV quantization comb spikes)
        // and normalize against interior peak [1..254] so clipped black/white needles don't squash midtones.
        let smooth_bins = |raw: &[u32; 256]| -> [f32; 256] {
            let mut tmp = [0.0f32; 256];
            for i in 0..256usize {
                let l = raw[i.saturating_sub(1)] as f32;
                let c = raw[i] as f32;
                let r = raw[(i + 1).min(255)] as f32;
                tmp[i] = 0.25 * l + 0.50 * c + 0.25 * r;
            }
            let mut out = [0.0f32; 256];
            for i in 0..256usize {
                let l = tmp[i.saturating_sub(1)];
                let c = tmp[i];
                let r = tmp[(i + 1).min(255)];
                out[i] = 0.25 * l + 0.50 * c + 0.25 * r;
            }
            out
        };

        let sr = smooth_bins(&h.r);
        let sg = smooth_bins(&h.g);
        let sb = smooth_bins(&h.b);
        let sl = smooth_bins(&h.luma);

        let interior_peak = sr[1..255]
            .iter()
            .chain(sg[1..255].iter())
            .chain(sb[1..255].iter())
            .chain(sl[1..255].iter())
            .copied()
            .fold(0.0f32, f32::max);
        let norm_peak = if interior_peak > 1.0 {
            interior_peak * 1.08
        } else {
            h.max_bin.max(1) as f32
        };

        let channels: [(&[f32; 256], D2D1_COLOR_F, D2D1_COLOR_F); 4] = [
            (
                &sr,
                rgba(0.98, 0.30, 0.38, 0.24 * alpha),
                rgba(0.98, 0.38, 0.44, 0.86 * alpha),
            ),
            (
                &sg,
                rgba(0.28, 0.88, 0.48, 0.22 * alpha),
                rgba(0.34, 0.92, 0.54, 0.84 * alpha),
            ),
            (
                &sb,
                rgba(0.32, 0.62, 1.00, 0.24 * alpha),
                rgba(0.42, 0.72, 1.00, 0.88 * alpha),
            ),
            (
                &sl,
                rgba(1.00, 1.00, 1.00, 0.14 * alpha),
                rgba(1.00, 1.00, 1.00, 0.90 * alpha),
            ),
        ];

        for (bins, fill_col, stroke_col) in channels {
            self.draw_histogram_curve(plot, bins, norm_peak, fill_col, stroke_col, s);
        }
    }

    fn draw_histogram_curve(
        &self,
        plot: RectF,
        bins: &[f32; 256],
        norm_peak: f32,
        fill_col: D2D1_COLOR_F,
        stroke_col: D2D1_COLOR_F,
        s: f32,
    ) {
        let denom = norm_peak.max(1.0);
        let base_y = plot.bottom();

        // Filled curve path
        if let Ok(fill_geom) = unsafe { self.factory.CreatePathGeometry() } {
            if let Ok(sink) = unsafe { fill_geom.Open() } {
                unsafe {
                    sink.BeginFigure(
                        D2D_POINT_2F {
                            x: plot.x,
                            y: base_y,
                        },
                        D2D1_FIGURE_BEGIN_FILLED,
                    );
                    for (i, &v) in bins.iter().enumerate() {
                        let t = i as f32 / 255.0;
                        let norm = (v / denom).clamp(0.0, 1.0).powf(0.82);
                        let px = plot.x + t * plot.w;
                        let py = base_y - norm * plot.h;
                        sink.AddLine(D2D_POINT_2F { x: px, y: py });
                    }
                    sink.AddLine(D2D_POINT_2F {
                        x: plot.right(),
                        y: base_y,
                    });
                    sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                    if sink.Close().is_ok() {
                        self.brush.SetColor(&fill_col);
                        self.ctx.FillGeometry(&fill_geom, &self.brush, None);
                    }
                }
            }
        }

        // Crisp top stroke polyline
        if let Ok(stroke_geom) = unsafe { self.factory.CreatePathGeometry() } {
            if let Ok(sink) = unsafe { stroke_geom.Open() } {
                unsafe {
                    let y0 = base_y - (bins[0] / denom).clamp(0.0, 1.0).powf(0.82) * plot.h;
                    sink.BeginFigure(D2D_POINT_2F { x: plot.x, y: y0 }, D2D1_FIGURE_BEGIN_HOLLOW);
                    for (i, &v) in bins.iter().enumerate().skip(1) {
                        let t = i as f32 / 255.0;
                        let norm = (v / denom).clamp(0.0, 1.0).powf(0.82);
                        sink.AddLine(D2D_POINT_2F {
                            x: plot.x + t * plot.w,
                            y: base_y - norm * plot.h,
                        });
                    }
                    sink.EndFigure(D2D1_FIGURE_END_OPEN);
                    if sink.Close().is_ok() {
                        self.brush.SetColor(&stroke_col);
                        self.ctx
                            .DrawGeometry(&stroke_geom, &self.brush, (1.15 * s).max(1.0), None);
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_slider(
        &self,
        label: &str,
        value_text: &str,
        track_hit: RectF,
        t: f32,
        hovered: bool,
        alpha: f32,
        s: f32,
    ) {
        let fmts = self.formats.as_ref().unwrap();
        let label_r = RectF::new(
            track_hit.x,
            track_hit.y - 18.0 * s,
            track_hit.w * 0.6,
            16.0 * s,
        );
        let val_r = RectF::new(
            track_hit.x + track_hit.w * 0.5,
            track_hit.y - 18.0 * s,
            track_hit.w * 0.5,
            16.0 * s,
        );
        self.draw_text(
            label,
            &fmts.small,
            label_r,
            rgba(0.84, 0.88, 0.94, 0.86 * alpha),
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        );
        self.draw_text(
            value_text,
            &fmts.mono,
            val_r,
            rgba(0.70, 0.92, 1.0, 0.94 * alpha),
            DWRITE_TEXT_ALIGNMENT_TRAILING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        );

        let bar_h = 4.0 * s;
        let cy = track_hit.y + track_hit.h * 0.5;
        let bar = RectF::new(track_hit.x, cy - bar_h * 0.5, track_hit.w, bar_h);
        self.fill_rounded(bar, bar_h * 0.5, rgba(1.0, 1.0, 1.0, 0.16 * alpha));

        let fill_w = (track_hit.w * t.clamp(0.0, 1.0)).max(bar_h);
        let active_bar = RectF::new(bar.x, bar.y, fill_w, bar_h);
        self.fill_rounded(active_bar, bar_h * 0.5, rgba(0.42, 0.82, 1.0, 0.85 * alpha));

        let thumb_x = track_hit.x + track_hit.w * t.clamp(0.0, 1.0);
        let thumb_r = if hovered { 6.5 * s } else { 5.5 * s };
        unsafe {
            self.brush.SetColor(&rgba(0.98, 0.99, 1.0, 0.98 * alpha));
            self.ctx.FillEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: thumb_x, y: cy },
                    radiusX: thumb_r,
                    radiusY: thumb_r,
                },
                &self.brush,
            );
        }
    }

    fn draw_probe_card(&self, rect: RectF, state: &AppState, alpha: f32, s: f32) {
        let fmts = self.formats.as_ref().unwrap();
        self.fill_rounded(rect, 8.0 * s, rgba(0.03, 0.035, 0.05, 0.44 * alpha));
        self.stroke_rounded(rect, 8.0 * s, rgba(1.0, 1.0, 1.0, 0.08 * alpha), 1.0 * s);

        let pad = 8.0 * s;
        if let Some(p) = state.inspector.cursor_probe {
            let swatch_sz = (rect.h - 2.0 * pad).min(38.0 * s);
            let swatch = RectF::new(
                rect.x + pad,
                rect.y + (rect.h - swatch_sz) * 0.5,
                swatch_sz,
                swatch_sz,
            );
            self.fill_rounded(
                swatch,
                6.0 * s,
                rgba(
                    p.rgba_u8[0] as f32 / 255.0,
                    p.rgba_u8[1] as f32 / 255.0,
                    p.rgba_u8[2] as f32 / 255.0,
                    alpha,
                ),
            );
            self.stroke_rounded(swatch, 6.0 * s, rgba(1.0, 1.0, 1.0, 0.30 * alpha), 1.0 * s);

            let tx = swatch.right() + 10.0 * s;
            let tw = (rect.right() - pad - tx).max(10.0);
            let line1 = format!("({}, {})  {}", p.x, p.y, p.to_hex_rgba());
            let line2 = format!(
                "RGBA {}, {}, {}, {}",
                p.rgba_u8[0], p.rgba_u8[1], p.rgba_u8[2], p.rgba_u8[3]
            );
            let line3 = if p.is_hdr {
                format!("HDR {}", p.to_float_string())
            } else {
                format!("FLT {}", p.to_float_string())
            };

            self.draw_text(
                &line1,
                &fmts.mono,
                RectF::new(tx, rect.y + 5.0 * s, tw, 15.0 * s),
                rgba(0.96, 0.98, 1.0, 0.95 * alpha),
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            );
            self.draw_text(
                &line2,
                &fmts.mono,
                RectF::new(tx, rect.y + 21.0 * s, tw, 14.0 * s),
                rgba(0.80, 0.83, 0.88, 0.88 * alpha),
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            );
            self.draw_text(
                &line3,
                &fmts.mono,
                RectF::new(tx, rect.y + 36.0 * s, tw, 14.0 * s),
                rgba(0.72, 0.75, 0.81, 0.84 * alpha),
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            );
            self.draw_text(
                "Shift+C to copy HEX",
                &fmts.small,
                RectF::new(tx, rect.y + 52.0 * s, tw, 14.0 * s),
                rgba(0.58, 0.61, 0.67, 0.88 * alpha),
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            );
        } else {
            self.draw_text(
                "Hover canvas to probe pixel (Shift+C copies HEX)",
                &fmts.small,
                RectF::new(rect.x + pad, rect.y, rect.w - 2.0 * pad, rect.h),
                rgba(0.70, 0.75, 0.84, 0.72 * alpha),
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            );
        }
    }

    fn draw_metadata_rows(&self, rect: RectF, state: &AppState, alpha: f32, s: f32) {
        let Some(meta) = &state.active_image else {
            return;
        };
        let fmts = self.formats.as_ref().unwrap();

        let mut rows: Vec<(&str, String)> = vec![
            (
                "Format",
                format!(
                    "{} ({})",
                    meta.container.display_name(),
                    meta.format.display_name()
                ),
            ),
            ("Size", format!("{} × {} px", meta.width, meta.height)),
            ("File", format_file_size(meta.file_size_bytes)),
            ("Color", meta.color_space_description.clone()),
        ];
        if meta.mip_count > 1 {
            rows.push(("Mips", format!("{} levels", meta.mip_count)));
        }
        if meta.is_animated {
            rows.push(("Frames", format!("{} frames", meta.frame_count)));
        }
        if let Some(exif) = &meta.exif {
            if let Some(model) = &exif.camera_model {
                rows.push(("Camera", model.clone()));
            }
            if let Some(lens) = &exif.lens_model {
                rows.push(("Lens", lens.clone()));
            }
            let mut shot = Vec::new();
            if let Some(fl) = exif.focal_length_mm {
                shot.push(format!("{fl:.0}mm"));
            }
            if let Some(ap) = exif.aperture_f {
                shot.push(format!("f/{ap:.1}"));
            }
            if let Some(exp) = &exif.exposure_time {
                shot.push(exp.clone());
            }
            if let Some(iso) = exif.iso {
                shot.push(format!("ISO {iso}"));
            }
            if !shot.is_empty() {
                rows.push(("Shot", shot.join(" · ")));
            }
        }

        let row_h = 18.0 * s;
        let mut y = rect.y;
        for (k, v) in rows {
            if y + row_h > rect.bottom() {
                break;
            }
            self.draw_text(
                k,
                &fmts.small,
                RectF::new(rect.x, y, 64.0 * s, row_h),
                rgba(0.68, 0.74, 0.84, 0.78 * alpha),
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            );
            self.draw_text(
                &v,
                &fmts.small,
                RectF::new(rect.x + 66.0 * s, y, (rect.w - 66.0 * s).max(10.0), row_h),
                rgba(0.92, 0.95, 1.0, 0.90 * alpha),
                DWRITE_TEXT_ALIGNMENT_TRAILING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            );
            y += row_h;
        }
    }

    // -----------------------------------------------------------------------
    // Low-Level Direct2D Drawing Primitives
    // -----------------------------------------------------------------------
    fn fill_rounded(&self, r: RectF, radius: f32, color: D2D1_COLOR_F) {
        let rr = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: r.x,
                top: r.y,
                right: r.right(),
                bottom: r.bottom(),
            },
            radiusX: radius,
            radiusY: radius,
        };
        unsafe {
            self.brush.SetColor(&color);
            self.ctx.FillRoundedRectangle(&rr, &self.brush);
        }
    }

    fn stroke_rounded(&self, r: RectF, radius: f32, color: D2D1_COLOR_F, width: f32) {
        let rr = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: r.x,
                top: r.y,
                right: r.right(),
                bottom: r.bottom(),
            },
            radiusX: radius,
            radiusY: radius,
        };
        unsafe {
            self.brush.SetColor(&color);
            self.ctx.DrawRoundedRectangle(&rr, &self.brush, width, None);
        }
    }

    fn draw_line(&self, x0: f32, y0: f32, x1: f32, y1: f32, width: f32) {
        unsafe {
            self.ctx.DrawLine(
                D2D_POINT_2F { x: x0, y: y0 },
                D2D_POINT_2F { x: x1, y: y1 },
                &self.brush,
                width,
                None,
            );
        }
    }

    fn draw_text(
        &self,
        text: &str,
        format: &IDWriteTextFormat,
        r: RectF,
        color: D2D1_COLOR_F,
        h_align: windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_ALIGNMENT,
        v_align: windows::Win32::Graphics::DirectWrite::DWRITE_PARAGRAPH_ALIGNMENT,
    ) {
        if !r.is_valid() || text.is_empty() {
            return;
        }
        let wide: Vec<u16> = text.encode_utf16().collect();
        let rect = D2D_RECT_F {
            left: r.x,
            top: r.y,
            right: r.right(),
            bottom: r.bottom(),
        };
        unsafe {
            let _ = format.SetTextAlignment(h_align);
            let _ = format.SetParagraphAlignment(v_align);
            self.brush.SetColor(&color);
            self.ctx.DrawText(
                &wide,
                format,
                &rect,
                &self.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }
}

#[inline]
const fn rgba(r: f32, g: f32, b: f32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r, g, b, a }
}

fn select_font_family(dwrite: &IDWriteFactory, candidates: &[&str]) -> Vec<u16> {
    let mut collection = None;
    let has_collection = unsafe {
        dwrite
            .GetSystemFontCollection(&mut collection, false)
            .is_ok()
    };
    if has_collection {
        if let Some(col) = collection {
            for &name in candidates {
                let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
                let mut index = 0u32;
                let mut exists = windows::Win32::Foundation::BOOL(0);
                if unsafe {
                    col.FindFamilyName(PCWSTR(wide.as_ptr()), &mut index, &mut exists)
                        .is_ok()
                } && exists.as_bool()
                {
                    return wide;
                }
            }
        }
    }
    candidates
        .last()
        .copied()
        .unwrap_or("Segoe UI")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect()
}

fn create_text_format(
    dwrite: &IDWriteFactory,
    family_wide: &[u16],
    weight: windows::Win32::Graphics::DirectWrite::DWRITE_FONT_WEIGHT,
    size_px: f32,
    ellipsis: bool,
) -> Result<IDWriteTextFormat, GfxError> {
    let format = unsafe {
        dwrite
            .CreateTextFormat(
                PCWSTR(family_wide.as_ptr()),
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size_px.max(8.0),
                w!("en-us"),
            )
            .map_err(|e| GfxError::DeviceInit(format!("CreateTextFormat failed: {e}")))?
    };
    unsafe {
        let _ = format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
        let _ = format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR);
        if ellipsis {
            if let Ok(sign) = dwrite.CreateEllipsisTrimmingSign(&format) {
                let trimming = DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    delimiter: 0,
                    delimiterCount: 0,
                };
                let _ = format.SetTrimming(&trimming, Some(&sign));
            }
        }
    }
    Ok(format)
}

fn format_file_size(bytes: u64) -> String {
    if bytes == 0 {
        "—".to_string()
    } else if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}
