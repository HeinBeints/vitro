//! Phase 1 Lazy Dual-Kawase Frosted Glass HUD & Interactive Hit-Testing Layout.
//!
//! Computes DPI-aware rects for the Top Floating Pill, Bottom Floating Pill,
//! Glass Toast Badge, and 300px Right-Side Option 2 Inspector Drawer, and runs
//! the Dual-Kawase blur + SDF composite pass (`shaders/glass_kawase.hlsl`).

use vitro_core::{AppState, ChannelMode, InspectorState, PanMode, ToneMapMode, UiTheme};
use windows::Win32::Graphics::Direct3D::{
    D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST, D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP,
};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11BlendState, ID3D11Buffer, ID3D11Device, ID3D11DeviceContext, ID3D11PixelShader,
    ID3D11RasterizerState, ID3D11RenderTargetView, ID3D11SamplerState, ID3D11ShaderResourceView,
    ID3D11Texture2D, ID3D11VertexShader, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE,
    D3D11_BLEND_DESC, D3D11_BLEND_INV_SRC_ALPHA, D3D11_BLEND_ONE, D3D11_BLEND_OP_ADD,
    D3D11_COLOR_WRITE_ENABLE_ALL, D3D11_COMPARISON_NEVER, D3D11_CULL_NONE, D3D11_FILL_SOLID,
    D3D11_FILTER_MIN_MAG_MIP_LINEAR, D3D11_RASTERIZER_DESC, D3D11_RENDER_TARGET_BLEND_DESC,
    D3D11_SAMPLER_DESC, D3D11_TEXTURE2D_DESC, D3D11_TEXTURE_ADDRESS_CLAMP, D3D11_USAGE_DEFAULT,
    D3D11_VIEWPORT,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};

use crate::device::{create_constant_buffer, update_constant_buffer};
use crate::shaders::{
    GlassCompositeParams, KawaseParams, GLASS_COMPOSITE_PS, GLASS_DOWNSAMPLE_PS,
    GLASS_FLAG_OUTPUT_SCRGB, GLASS_KAWASE_VS, GLASS_PANEL_VS, GLASS_UPSAMPLE_PS,
};
use crate::GfxError;

// ---------------------------------------------------------------------------
// DPI-Aware HUD Geometry & Interactive Hit-Testing Contract
// ---------------------------------------------------------------------------

/// Axis-aligned rectangle in physical screen pixels (`(0, 0)` = top-left of client area).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct RectF {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl RectF {
    #[inline]
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    #[inline]
    pub fn right(self) -> f32 {
        self.x + self.w
    }

    #[inline]
    pub fn bottom(self) -> f32 {
        self.y + self.h
    }

    #[inline]
    pub fn is_valid(self) -> bool {
        self.w > 0.5 && self.h > 0.5
    }

    #[inline]
    pub fn contains(self, px: f32, py: f32) -> bool {
        self.is_valid()
            && px >= self.x
            && px <= self.x + self.w
            && py >= self.y
            && py <= self.y + self.h
    }

    /// Returns horizontal normalized position `0.0..=1.0` within this rect (for sliders).
    #[inline]
    pub fn normalized_x(self, px: f32) -> f32 {
        if self.w <= 1e-4 {
            0.0
        } else {
            ((px - self.x) / self.w).clamp(0.0, 1.0)
        }
    }
}

/// Interactive controls embedded inside the frosted glass chrome, action pill, and Inspector drawer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HudControl {
    // Top Full-Width Universal Glass Title Bar
    TopBarBackground,
    PinButton,
    InspectorButton,
    MinimizeButton,
    MaximizeButton,
    CloseButton,

    // Left-Sided Floating Action Glass Pill (auto-hides on idle)
    ActionPillBackground,
    DeleteButton,
    CopyButton,
    SaveExportButton,
    PrintButton,

    // Top-Right Squarish Settings Pill & Popover
    SettingsButton,
    SettingsPopoverBackground,
    UiScaleSlider,
    ResetUiScale,
    ThemeOption(UiTheme),
    PanModeOption(PanMode),
    WarmStandbyToggle,
    ShowKeybindsButton,
    OpenGitHubButton,
    CheckUpdateButton,

    // Centered Keybinds Cheat Sheet Modal
    KeybindsModalBackground,
    KeybindsCloseButton,

    // Zoom Presets & Exact Percentage Input Popover
    ZoomPopoverBackground,
    ZoomInputBox,
    ZoomPresetFit,
    ZoomPreset(u16),

    // Right-Click Canvas Context Menu
    ContextMenuBackground,
    CtxZoomSlider,
    CtxZoomReset,
    CtxRotateCcw90,
    CtxRotateCw90,
    CtxRotate180,
    CtxFlipH,
    CtxFlipV,
    CtxCopy,
    CtxShowInFolder,
    CtxSetWallpaper,
    CtxDelete,

    // Very Narrow Full-Width Bottom Status Bar
    BottomBarBackground,
    PrevImage,
    NextImage,
    ZoomToggle,
    FitToWindowButton,
    FilmstripToggle,
    BackdropCycle,
    ChannelCycle,
    RegisterDefault,

    // Toggleable Bottom Filmstrip Thumbnail Bar
    FilmstripBackground,
    FilmstripItem(usize),

    // Actionable Toast Undo Button
    ToastUndoButton,

    // Right-Side Frosted Glass Option 2 Inspector Drawer
    InspectorDrawerBackground,
    ResetInspector,
    ChannelPill(ChannelMode),
    EvSlider,
    GammaSlider,
    ToneMapPill(ToneMapMode),
    MipPrev,
    MipNext,
    TilingToggle,
    PixelGridToggle,
}

/// Hit-test result returned by [`HudLayout::hit_test`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HudHit {
    pub control: HudControl,
    pub rect: RectF,
    /// Normalized `[0.0, 1.0]` horizontal coordinate inside `rect` (useful for EV/Gamma sliders).
    pub slider_t: f32,
}

/// A single interactive control region in [`HudLayout`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HudRegion {
    pub control: HudControl,
    pub rect: RectF,
}

/// Complete physical-pixel layout for all frosted glass panels and interactive controls.
#[derive(Debug, Clone, Default)]
pub struct HudLayout {
    pub dpi_scale: f32,
    pub theme: UiTheme,
    /// Full-width narrow universal frosted top title bar (always visible unless fullscreen).
    pub top_pill: Option<RectF>,
    pub top_pill_opacity: f32,
    /// Left-sided floating glass action pill below top bar (auto-hides on idle).
    pub action_pill: Option<RectF>,
    pub action_pill_opacity: f32,
    /// Top-right circular glass settings pill below top bar.
    pub settings_pill: Option<RectF>,
    pub settings_pill_opacity: f32,
    /// Frosted glass Settings popover (UI Scale, Theme, Panning, Warm Standby, Keybinds, Updates).
    pub settings_popover: Option<RectF>,
    pub settings_popover_opacity: f32,
    pub ui_scale_slider_track: RectF,
    /// Centered frosted glass Keybinds Cheat Sheet modal.
    pub keybinds_modal: Option<RectF>,
    pub keybinds_modal_opacity: f32,
    /// Frosted glass Zoom Presets + Exact % Input popover.
    pub zoom_popover: Option<RectF>,
    pub zoom_popover_opacity: f32,
    /// Right-click frosted glass Context Menu (Zoom slider, View transforms, OS actions).
    pub context_menu: Option<RectF>,
    pub context_menu_opacity: f32,
    pub ctx_zoom_slider_track: RectF,
    /// Very narrow full-width frosted bottom status bar (always visible unless fullscreen).
    pub bottom_pill: Option<RectF>,
    pub bottom_pill_opacity: f32,
    /// Toggleable bottom Filmstrip thumbnail strip above the bottom status bar.
    pub filmstrip_bar: Option<RectF>,
    pub filmstrip_opacity: f32,
    pub filmstrip_items: Vec<(usize, RectF)>,
    /// Left & right hover edge arrows on the canvas (when folder has > 1 image and pointer active).
    pub left_arrow: Option<RectF>,
    pub right_arrow: Option<RectF>,
    pub arrow_opacity: f32,
    pub toast_pill: Option<RectF>,
    pub toast_opacity: f32,
    pub inspector_drawer: Option<RectF>,
    pub inspector_opacity: f32,
    pub inspector_scroll_offset: f32,
    pub inspector_max_scroll: f32,

    // Inspector sub-regions for Direct2D rendering
    pub histogram_rect: RectF,
    pub ev_slider_track: RectF,
    pub gamma_slider_track: RectF,
    pub probe_card_rect: RectF,
    pub metadata_rect: RectF,

    // Interactive regions (ordered top-to-bottom / most specific first for hit testing)
    pub controls: Vec<HudRegion>,
}

impl HudLayout {
    /// Computes the safe-area chrome insets `[top, bottom, left, right]` in physical pixels
    /// so `SpringCamera::fit_to_viewport` frames images cleanly between bars without overlap.
    pub fn safe_content_insets(state: &AppState) -> [f32; 4] {
        let base_dpi = (state.dpi.max(96) as f32) / 96.0;
        let vp_h = state.viewport.height.max(1.0);
        let mon_w = state.monitor_width.max(640) as f32;
        let mon_h = state.monitor_height.max(480) as f32;
        let res_boost = if base_dpi < 1.25 {
            (mon_w / 1920.0).max(mon_h / 1080.0).clamp(1.0, 1.35)
        } else {
            1.0
        };
        let user_scale = state.config.ui_scale.clamp(0.75, 1.75);
        let s = (base_dpi * res_boost * user_scale).clamp(0.75, 2.6);

        let show_bars = !state.hud.fullscreen;
        let top_bar_h = if show_bars && vp_h >= 100.0 * s {
            34.0 * s
        } else {
            0.0
        };
        let bottom_bar_h = if show_bars && vp_h >= 120.0 * s {
            28.0 * s
        } else {
            0.0
        };
        let filmstrip_h = if state.hud.filmstrip_open && !state.hud.fullscreen && vp_h >= 240.0 * s
        {
            78.0 * s
        } else {
            0.0
        };
        [top_bar_h, bottom_bar_h + filmstrip_h, 0.0, 0.0]
    }

    /// Computes crisp DPI- + resolution- + user-scale-aware physical pixel rects for all v0.2 glass chrome.
    pub fn compute(state: &AppState) -> Self {
        let base_dpi = (state.dpi.max(96) as f32) / 96.0;
        let vp_w = state.viewport.width.max(1.0);
        let vp_h = state.viewport.height.max(1.0);

        // Resolution comfort boost strictly relative to total monitor resolution (NOT window size),
        // so resizing the window never changes UI scale.
        let mon_w = state.monitor_width.max(640) as f32;
        let mon_h = state.monitor_height.max(480) as f32;
        let res_boost = if base_dpi < 1.25 {
            (mon_w / 1920.0).max(mon_h / 1080.0).clamp(1.0, 1.35)
        } else {
            1.0
        };
        let user_scale = state.config.ui_scale.clamp(0.75, 1.75);
        let s = (base_dpi * res_boost * user_scale).clamp(0.75, 2.6);

        let mut layout = Self {
            dpi_scale: s,
            theme: state.config.theme,
            ..Default::default()
        };

        let margin = 12.0 * s;
        let show_bars = !state.hud.fullscreen;
        let top_bar_h = if show_bars && vp_h >= 100.0 * s {
            34.0 * s
        } else {
            0.0
        };
        let bottom_bar_h = if show_bars && vp_h >= 120.0 * s {
            28.0 * s
        } else {
            0.0
        };

        let drawer_slide = state.inspector.drawer_slide.clamp(0.0, 1.0);
        let drawer_w =
            (InspectorState::DRAWER_WIDTH_PX * s).min((vp_w - 2.0 * margin).max(180.0 * s));

        // 1. Right-side Option 2 Frosted Glass Inspector Drawer (nested cleanly between top & bottom bars)
        let reserved_right = if drawer_slide > 0.01 {
            let x = vp_w - (drawer_w + margin) * drawer_slide;
            let y_top = top_bar_h + margin;
            let h = (vp_h - top_bar_h - bottom_bar_h - 2.0 * margin).max(160.0 * s);
            let drawer = RectF::new(x, y_top, drawer_w, h);
            layout.inspector_drawer = Some(drawer);
            layout.inspector_opacity = (drawer_slide * 1.4).clamp(0.0, 1.0);

            // Compute total scrollable content height (~592 * s) so compact windows scroll smoothly
            let pad = 14.0 * s;
            let total_content_h = 592.0 * s;
            let visible_h = (drawer.h - 2.0 * pad).max(40.0 * s);
            let max_scroll = (total_content_h - visible_h).max(0.0);
            let scroll = state.inspector.scroll_offset.clamp(0.0, max_scroll);
            layout.inspector_scroll_offset = scroll;
            layout.inspector_max_scroll = max_scroll;

            let inner_x = drawer.x + pad;
            let inner_w =
                (drawer.w - 2.0 * pad - if max_scroll > 0.5 { 6.0 * s } else { 0.0 }).max(40.0 * s);
            let mut y = drawer.y + pad - scroll;

            let push_visible = |controls: &mut Vec<HudRegion>, control: HudControl, rect: RectF| {
                if rect.bottom() > drawer.y + 4.0 * s && rect.y < drawer.bottom() - 4.0 * s {
                    controls.push(HudRegion { control, rect });
                }
            };

            // Header row + Reset button
            let reset_w = 52.0 * s;
            let reset_h = 22.0 * s;
            push_visible(
                &mut layout.controls,
                HudControl::ResetInspector,
                RectF::new(inner_x + inner_w - reset_w, y, reset_w, reset_h),
            );
            y += 30.0 * s;

            // Live GPU Histogram card
            let hist_h = 76.0 * s;
            layout.histogram_rect = RectF::new(inner_x, y, inner_w, hist_h);
            y += hist_h + 12.0 * s;

            // Channel Isolation Pills (RGB, R, G, B, A, Luma)
            y += 16.0 * s; // section label space
            let ch_modes = [
                ChannelMode::Rgb,
                ChannelMode::Red,
                ChannelMode::Green,
                ChannelMode::Blue,
                ChannelMode::Alpha,
                ChannelMode::Luma,
            ];
            let gap = 4.0 * s;
            let pill_w = (inner_w - gap * (ch_modes.len() as f32 - 1.0)) / ch_modes.len() as f32;
            let pill_h = 24.0 * s;
            for (i, &mode) in ch_modes.iter().enumerate() {
                push_visible(
                    &mut layout.controls,
                    HudControl::ChannelPill(mode),
                    RectF::new(inner_x + (pill_w + gap) * i as f32, y, pill_w, pill_h),
                );
            }
            y += pill_h + 14.0 * s;

            // EV Exposure Slider (-8.0 .. +8.0)
            y += 18.0 * s; // label + value row
            let slider_h = 20.0 * s;
            let ev_rect = RectF::new(inner_x, y, inner_w, slider_h);
            layout.ev_slider_track = ev_rect;
            push_visible(&mut layout.controls, HudControl::EvSlider, ev_rect);
            y += slider_h + 8.0 * s;

            // Gamma Slider (0.2 .. 3.0)
            y += 18.0 * s;
            let gamma_rect = RectF::new(inner_x, y, inner_w, slider_h);
            layout.gamma_slider_track = gamma_rect;
            push_visible(&mut layout.controls, HudControl::GammaSlider, gamma_rect);
            y += slider_h + 10.0 * s;

            // Tone Map Pills (Pass, Clip, Reinhard, ACES)
            let tm_modes = [
                ToneMapMode::Passthrough,
                ToneMapMode::Clip,
                ToneMapMode::Reinhard,
                ToneMapMode::Aces,
            ];
            let tm_w = (inner_w - gap * (tm_modes.len() as f32 - 1.0)) / tm_modes.len() as f32;
            for (i, &tm) in tm_modes.iter().enumerate() {
                push_visible(
                    &mut layout.controls,
                    HudControl::ToneMapPill(tm),
                    RectF::new(inner_x + (tm_w + gap) * i as f32, y, tm_w, pill_h),
                );
            }
            y += pill_h + 14.0 * s;

            // Texture Tools: Mip Scrubber + 3x3 Tiling + Pixel Grid
            y += 16.0 * s;
            let btn_h = 26.0 * s;
            let step_w = 26.0 * s;
            push_visible(
                &mut layout.controls,
                HudControl::MipPrev,
                RectF::new(inner_x, y, step_w, btn_h),
            );
            push_visible(
                &mut layout.controls,
                HudControl::MipNext,
                RectF::new(inner_x + inner_w - step_w, y, step_w, btn_h),
            );
            y += btn_h + 8.0 * s;

            let half_w = (inner_w - gap) * 0.5;
            push_visible(
                &mut layout.controls,
                HudControl::TilingToggle,
                RectF::new(inner_x, y, half_w, btn_h),
            );
            push_visible(
                &mut layout.controls,
                HudControl::PixelGridToggle,
                RectF::new(inner_x + half_w + gap, y, half_w, btn_h),
            );
            y += btn_h + 14.0 * s;

            // Live Cursor Pixel Probe card (tall enough for Shift+C hint)
            let probe_h = 74.0 * s;
            layout.probe_card_rect = RectF::new(inner_x, y, inner_w, probe_h);
            y += probe_h + 10.0 * s;

            // File & EXIF Metadata area
            let meta_h = (150.0 * s).max(drawer.bottom() - pad - y);
            layout.metadata_rect = RectF::new(inner_x, y, inner_w, meta_h);

            (drawer_w + margin) * drawer_slide
        } else {
            0.0
        };

        let usable_w = (vp_w - reserved_right).max(200.0 * s);
        let hud_opacity = state.hud.opacity.clamp(0.0, 1.0);

        // 2. Top Full-Width Universal Frosted Title Bar (always visible unless fullscreen)
        if top_bar_h > 0.5 {
            let bar = RectF::new(0.0, 0.0, vp_w, top_bar_h);
            layout.top_pill = Some(bar);
            layout.top_pill_opacity = 1.0;

            // Right-aligned window controls: [Pin] | [Min] [Max] [Close]
            let btn_w = 32.0 * s;
            let btn_h = 24.0 * s;
            let btn_y = bar.y + (bar.h - btn_h) * 0.5;
            let btn_gap = 3.0 * s;
            let mut rx = bar.right() - 6.0 * s;

            let buttons = [
                HudControl::CloseButton,
                HudControl::MaximizeButton,
                HudControl::MinimizeButton,
                HudControl::PinButton,
            ];
            for (idx, ctrl) in buttons.into_iter().enumerate() {
                if idx == 3 {
                    rx -= 6.0 * s; // separator between window chrome and Pin toggle
                }
                rx -= btn_w;
                layout.controls.push(HudRegion {
                    control: ctrl,
                    rect: RectF::new(rx, btn_y, btn_w, btn_h),
                });
                rx -= btn_gap;
            }
        }

        // 3. Left-Sided Floating Glass Action Pill (auto-hides on mouse idle)
        if hud_opacity > 0.01 && vp_h >= 120.0 * s {
            let action_buttons = [
                HudControl::DeleteButton,
                HudControl::CopyButton,
                HudControl::SaveExportButton,
                HudControl::PrintButton,
            ];
            let pad_x = 8.0 * s;
            let btn_w = 34.0 * s;
            let btn_h = 28.0 * s;
            let gap = 4.0 * s;
            let pill_h = 40.0 * s;
            let pill_w = pad_x * 2.0
                + (action_buttons.len() as f32) * btn_w
                + ((action_buttons.len() - 1) as f32) * gap;
            let pill_x = margin;
            let pill_y = top_bar_h + 10.0 * s;
            if pill_x + pill_w <= usable_w - margin + 1.0 {
                let pill = RectF::new(pill_x, pill_y, pill_w, pill_h);
                layout.action_pill = Some(pill);
                layout.action_pill_opacity = hud_opacity;

                let btn_y = pill.y + (pill.h - btn_h) * 0.5;
                let mut x = pill.x + pad_x;
                for ctrl in action_buttons {
                    layout.controls.push(HudRegion {
                        control: ctrl,
                        rect: RectF::new(x, btn_y, btn_w, btn_h),
                    });
                    x += btn_w + gap;
                }
            }
        }

        // 3b. Top-Right Circular Settings Pill & Chrome-Animated Settings Popover
        let settings_anim = state.hud.settings_anim.clamp(0.0, 1.0);
        let settings_vis = if state.hud.settings_open || settings_anim > 0.01 {
            1.0
        } else {
            hud_opacity
        };
        if settings_vis > 0.01 && vp_h >= 120.0 * s && usable_w >= 140.0 * s {
            let pill_d = 40.0 * s;
            let pill_x = (usable_w - margin - pill_d).max(margin);
            let pill_y = top_bar_h + 10.0 * s;
            let pill = RectF::new(pill_x, pill_y, pill_d, pill_d);
            layout.settings_pill = Some(pill);
            layout.settings_pill_opacity = settings_vis;
            layout.controls.push(HudRegion {
                control: HudControl::SettingsButton,
                rect: pill,
            });

            if settings_anim > 0.01 {
                // Smooth cubic-out Chrome-style pop-up animation (slight drop-in + fade)
                let ease = 1.0 - (1.0 - settings_anim).powi(3);
                let pop_w = (278.0 * s).min((usable_w - 2.0 * margin).max(200.0 * s));
                let pop_h = 344.0 * s;
                let slide_y = (1.0 - ease) * (-8.0 * s);
                let pop_x = (pill.right() - pop_w).max(margin);
                let pop_y = (pill.bottom() + 8.0 * s + slide_y)
                    .min((vp_h - bottom_bar_h - margin - pop_h).max(top_bar_h + 6.0 * s));
                let pop = RectF::new(pop_x, pop_y, pop_w, pop_h);
                layout.settings_popover = Some(pop);
                layout.settings_popover_opacity = ease;

                if state.hud.settings_open {
                    let pad = 12.0 * s;
                    let inner_x = pop.x + pad;
                    let inner_w = (pop.w - 2.0 * pad).max(40.0 * s);
                    let gap = 5.0 * s;

                    // Header Reset button
                    let reset_w = 54.0 * s;
                    let reset_h = 22.0 * s;
                    layout.controls.push(HudRegion {
                        control: HudControl::ResetUiScale,
                        rect: RectF::new(
                            inner_x + inner_w - reset_w,
                            pop.y + pad - 1.0 * s,
                            reset_w,
                            reset_h,
                        ),
                    });

                    // 1. UI Scale slider
                    let slider_y = pop.y + pad + 44.0 * s;
                    let slider_h = 20.0 * s;
                    let slider_rect = RectF::new(inner_x, slider_y, inner_w, slider_h);
                    layout.ui_scale_slider_track = slider_rect;
                    layout.controls.push(HudRegion {
                        control: HudControl::UiScaleSlider,
                        rect: slider_rect,
                    });

                    // 2. Theme segmented buttons (Discord | Onyx)
                    let theme_y = pop.y + pad + 92.0 * s;
                    let seg_h = 26.0 * s;
                    let half_w = (inner_w - gap) * 0.5;
                    layout.controls.push(HudRegion {
                        control: HudControl::ThemeOption(UiTheme::Discord),
                        rect: RectF::new(inner_x, theme_y, half_w, seg_h),
                    });
                    layout.controls.push(HudRegion {
                        control: HudControl::ThemeOption(UiTheme::Onyx),
                        rect: RectF::new(inner_x + half_w + gap, theme_y, half_w, seg_h),
                    });

                    // 3. Panning segmented buttons (Fluid | Stiff | Free)
                    let pan_y = pop.y + pad + 144.0 * s;
                    let third_w = (inner_w - gap * 2.0) / 3.0;
                    for (idx, mode) in [PanMode::Fluid, PanMode::Stiff, PanMode::Free]
                        .into_iter()
                        .enumerate()
                    {
                        layout.controls.push(HudRegion {
                            control: HudControl::PanModeOption(mode),
                            rect: RectF::new(
                                inner_x + (third_w + gap) * idx as f32,
                                pan_y,
                                third_w,
                                seg_h,
                            ),
                        });
                    }

                    // 4. Warm Standby toggle row
                    let ws_y = pop.y + pad + 184.0 * s;
                    let ws_h = 30.0 * s;
                    layout.controls.push(HudRegion {
                        control: HudControl::WarmStandbyToggle,
                        rect: RectF::new(inner_x, ws_y, inner_w, ws_h),
                    });

                    // 5. Show Keybinds button
                    let kb_y = pop.y + pad + 220.0 * s;
                    let kb_h = 28.0 * s;
                    layout.controls.push(HudRegion {
                        control: HudControl::ShowKeybindsButton,
                        rect: RectF::new(inner_x, kb_y, inner_w, kb_h),
                    });

                    // 6. Footer: clickable Open Source GitHub row + Check/Install Update button
                    let gh_y = pop.y + pad + 262.0 * s;
                    let gh_h = 22.0 * s;
                    layout.controls.push(HudRegion {
                        control: HudControl::OpenGitHubButton,
                        rect: RectF::new(inner_x, gh_y, inner_w, gh_h),
                    });

                    let upd_y = pop.y + pad + 290.0 * s;
                    let upd_h = 28.0 * s;
                    layout.controls.push(HudRegion {
                        control: HudControl::CheckUpdateButton,
                        rect: RectF::new(inner_x, upd_y, inner_w, upd_h),
                    });
                }
            }
        }

        // 4. Very Narrow Full-Width Bottom Status Bar (always visible unless fullscreen)
        let mut bottom_bar_top = vp_h - margin;
        if bottom_bar_h > 0.5 {
            let bar_y = vp_h - bottom_bar_h;
            let bar = RectF::new(0.0, bar_y, vp_w, bottom_bar_h);
            layout.bottom_pill = Some(bar);
            layout.bottom_pill_opacity = 1.0;
            bottom_bar_top = bar.y;

            // Right side controls inside bottom bar: [Backdrop] [Filmstrip] [Inspector] [Fit] [Zoom %]
            let btn_h = 20.0 * s;
            let btn_y = bar.y + (bar.h - btn_h) * 0.5;
            let gap = 5.0 * s;
            let mut rx = bar.right() - 10.0 * s;

            let zoom_w = 54.0 * s;
            rx -= zoom_w;
            layout.controls.push(HudRegion {
                control: HudControl::ZoomToggle,
                rect: RectF::new(rx, btn_y, zoom_w, btn_h),
            });
            rx -= gap;

            let fit_w = 26.0 * s;
            rx -= fit_w;
            layout.controls.push(HudRegion {
                control: HudControl::FitToWindowButton,
                rect: RectF::new(rx, btn_y, fit_w, btn_h),
            });
            rx -= gap;

            let insp_w = 26.0 * s;
            rx -= insp_w;
            layout.controls.push(HudRegion {
                control: HudControl::InspectorButton,
                rect: RectF::new(rx, btn_y, insp_w, btn_h),
            });
            rx -= gap;

            let fs_w = 26.0 * s;
            rx -= fs_w;
            layout.controls.push(HudRegion {
                control: HudControl::FilmstripToggle,
                rect: RectF::new(rx, btn_y, fs_w, btn_h),
            });
            rx -= gap;

            let bg_w = 66.0 * s;
            if rx - bg_w >= bar.x + 220.0 * s {
                rx -= bg_w;
                layout.controls.push(HudRegion {
                    control: HudControl::BackdropCycle,
                    rect: RectF::new(rx, btn_y, bg_w, btn_h),
                });
            }
        }

        // 4b. Toggleable Bottom Filmstrip Thumbnail Strip (above bottom status bar)
        let fs_anim = state.hud.filmstrip_anim.clamp(0.0, 1.0);
        if fs_anim > 0.01 && !state.hud.fullscreen && vp_h >= 220.0 * s && !state.folder.is_empty()
        {
            let ease = 1.0 - (1.0 - fs_anim).powi(3);
            let fs_h = 70.0 * s;
            let slide_y = (1.0 - ease) * (16.0 * s);
            let fs_w = (usable_w - 2.0 * margin).max(160.0 * s);
            let fs_x = margin;
            let fs_y = bottom_bar_top - 8.0 * s - fs_h + slide_y;
            let fs_bar = RectF::new(fs_x, fs_y, fs_w, fs_h);
            layout.filmstrip_bar = Some(fs_bar);
            layout.filmstrip_opacity = ease;
            bottom_bar_top = fs_bar.y;

            let count = state.folder.len();
            let active_idx = state.folder.current_index().unwrap_or(0);
            let thumb_w = 78.0 * s;
            let thumb_h = 52.0 * s;
            let gap = 7.0 * s;
            let step = thumb_w + gap;
            let total_w = (count as f32) * step - gap;
            let inner_pad = 10.0 * s;
            let inner_w = (fs_bar.w - 2.0 * inner_pad).max(thumb_w);
            let thumb_y = fs_bar.y + (fs_bar.h - thumb_h) * 0.5;

            let start_x = if total_w <= inner_w {
                fs_bar.x + (fs_bar.w - total_w) * 0.5
            } else {
                let desired_center = fs_bar.x + fs_bar.w * 0.5;
                let active_center_rel = (active_idx as f32) * step + thumb_w * 0.5;
                let min_start = fs_bar.right() - inner_pad - total_w;
                let max_start = fs_bar.x + inner_pad;
                (desired_center - active_center_rel + state.hud.filmstrip_scroll)
                    .clamp(min_start, max_start)
            };

            let vis_left = fs_bar.x + inner_pad - step;
            let vis_right = fs_bar.right() - inner_pad + step;
            for idx in 0..count {
                let x = start_x + (idx as f32) * step;
                if x + thumb_w < vis_left {
                    continue;
                }
                if x > vis_right {
                    break;
                }
                let r = RectF::new(x, thumb_y, thumb_w, thumb_h);
                layout.filmstrip_items.push((idx, r));
                if state.hud.filmstrip_open {
                    layout.controls.push(HudRegion {
                        control: HudControl::FilmstripItem(idx),
                        rect: r,
                    });
                }
            }
        }

        // 5. Left / Right Hover Edge Arrows on the Canvas (for mouse-only folder browsing)
        if hud_opacity > 0.01
            && state.folder.len() > 1
            && vp_h >= 180.0 * s
            && usable_w >= 260.0 * s
        {
            let arrow_w = 34.0 * s;
            let arrow_h = 46.0 * s;
            let mid_y = top_bar_h + ((vp_h - top_bar_h - bottom_bar_h) - arrow_h) * 0.5;
            let left_r = RectF::new(margin, mid_y, arrow_w, arrow_h);
            let right_r = RectF::new(usable_w - margin - arrow_w, mid_y, arrow_w, arrow_h);
            layout.left_arrow = Some(left_r);
            layout.arrow_opacity = hud_opacity;
            layout.controls.push(HudRegion {
                control: HudControl::PrevImage,
                rect: left_r,
            });
            // Hide the right navigation arrow if the open Settings popover overlaps it
            let right_blocked = layout.settings_popover.is_some_and(|p| {
                right_r.x < p.right()
                    && right_r.right() > p.x
                    && right_r.y < p.bottom()
                    && right_r.bottom() > p.y
            });
            if !right_blocked {
                layout.right_arrow = Some(right_r);
                layout.controls.push(HudRegion {
                    control: HudControl::NextImage,
                    rect: right_r,
                });
            }
        }

        // 6. Right-Click Frosted Context Menu (Zoom slider, View transforms, OS actions)
        let ctx_anim = state.hud.context_menu_anim.clamp(0.0, 1.0);
        if ctx_anim > 0.01 && vp_h >= 200.0 * s {
            let ease = 1.0 - (1.0 - ctx_anim).powi(3);
            let menu_w = (232.0 * s).min((vp_w - 2.0 * margin).max(180.0 * s));
            let menu_h = 316.0 * s;
            let raw_x = state.hud.context_menu_pos[0];
            let raw_y = state.hud.context_menu_pos[1];
            let clamped_x = raw_x.clamp(margin, (vp_w - margin - menu_w).max(margin));
            let clamped_y = raw_y.clamp(
                top_bar_h + 6.0 * s,
                (bottom_bar_top - 6.0 * s - menu_h).max(top_bar_h + 6.0 * s),
            );
            let slide_y = (1.0 - ease) * (-6.0 * s);
            let menu = RectF::new(clamped_x, clamped_y + slide_y, menu_w, menu_h);
            layout.context_menu = Some(menu);
            layout.context_menu_opacity = ease;

            if state.hud.context_menu_open {
                let pad = 10.0 * s;
                let ix = menu.x + pad;
                let iw = (menu.w - 2.0 * pad).max(40.0 * s);
                let gap = 5.0 * s;
                let half_w = (iw - gap) * 0.5;
                let mut y = menu.y + pad;

                layout.controls.push(HudRegion {
                    control: HudControl::CtxZoomReset,
                    rect: RectF::new(ix + iw - 54.0 * s, y, 54.0 * s, 18.0 * s),
                });
                y += 20.0 * s;
                let zoom_track = RectF::new(ix, y, iw, 20.0 * s);
                layout.ctx_zoom_slider_track = zoom_track;
                layout.controls.push(HudRegion {
                    control: HudControl::CtxZoomSlider,
                    rect: zoom_track,
                });
                y += 26.0 * s;

                y += 18.0 * s; // "VIEW" label row
                let btn_h = 26.0 * s;
                layout.controls.push(HudRegion {
                    control: HudControl::CtxRotateCcw90,
                    rect: RectF::new(ix, y, half_w, btn_h),
                });
                layout.controls.push(HudRegion {
                    control: HudControl::CtxRotateCw90,
                    rect: RectF::new(ix + half_w + gap, y, half_w, btn_h),
                });
                y += btn_h + gap;

                layout.controls.push(HudRegion {
                    control: HudControl::CtxRotate180,
                    rect: RectF::new(ix, y, iw, btn_h),
                });
                y += btn_h + gap;

                layout.controls.push(HudRegion {
                    control: HudControl::CtxFlipH,
                    rect: RectF::new(ix, y, half_w, btn_h),
                });
                layout.controls.push(HudRegion {
                    control: HudControl::CtxFlipV,
                    rect: RectF::new(ix + half_w + gap, y, half_w, btn_h),
                });
                y += btn_h + 12.0 * s;

                let row_h = 26.0 * s;
                layout.controls.push(HudRegion {
                    control: HudControl::CtxCopy,
                    rect: RectF::new(ix, y, iw, row_h),
                });
                y += row_h + 3.0 * s;

                layout.controls.push(HudRegion {
                    control: HudControl::CtxShowInFolder,
                    rect: RectF::new(ix, y, iw, row_h),
                });
                y += row_h + 3.0 * s;

                layout.controls.push(HudRegion {
                    control: HudControl::CtxSetWallpaper,
                    rect: RectF::new(ix, y, iw, row_h),
                });
                y += row_h + 10.0 * s;

                layout.controls.push(HudRegion {
                    control: HudControl::CtxDelete,
                    rect: RectF::new(ix, y, iw, row_h),
                });
            }
        }

        // 6b. Centered Keybinds Cheat Sheet Modal (Chrome-style pop-up animation)
        let kb_anim = state.hud.keybinds_anim.clamp(0.0, 1.0);
        if kb_anim > 0.01 && vp_h >= 220.0 * s {
            let ease = 1.0 - (1.0 - kb_anim).powi(3);
            let modal_w = (552.0 * s).min((vp_w - 2.0 * margin).max(260.0 * s));
            let modal_h =
                (368.0 * s).min((vp_h - top_bar_h - bottom_bar_h - 2.0 * margin).max(200.0 * s));
            let slide_y = (1.0 - ease) * (-8.0 * s);
            let modal_x = (vp_w - modal_w) * 0.5;
            let modal_y = top_bar_h + ((vp_h - top_bar_h - bottom_bar_h) - modal_h) * 0.5 + slide_y;
            let modal = RectF::new(modal_x, modal_y, modal_w, modal_h);
            layout.keybinds_modal = Some(modal);
            layout.keybinds_modal_opacity = ease;

            if state.hud.keybinds_open {
                let pad = 14.0 * s;
                let close_s = 24.0 * s;
                layout.controls.push(HudRegion {
                    control: HudControl::KeybindsCloseButton,
                    rect: RectF::new(
                        modal.right() - pad - close_s,
                        modal.y + pad - 2.0 * s,
                        close_s,
                        close_s,
                    ),
                });
            }
        }

        // 6c. Zoom Presets + Exact % Input Popover (Chrome-style pop-up animation)
        let zp_anim = state.hud.zoom_popover_anim.clamp(0.0, 1.0);
        if zp_anim > 0.01 && vp_h >= 160.0 * s {
            let ease = 1.0 - (1.0 - zp_anim).powi(3);
            let pop_w = (188.0 * s).min((vp_w - 2.0 * margin).max(150.0 * s));
            let pop_h = 132.0 * s;
            let slide_y = (1.0 - ease) * (8.0 * s);
            let (raw_x, raw_y) = if let Some([ax, ay]) = state.hud.zoom_popover_anchor {
                (ax - pop_w * 0.5, ay - pop_h - 8.0 * s)
            } else if let Some(zr) = layout.control_rect(HudControl::ZoomToggle) {
                (zr.right() - pop_w, zr.y - pop_h - 8.0 * s)
            } else {
                (vp_w - margin - pop_w, bottom_bar_top - pop_h - 8.0 * s)
            };
            let pop_x = raw_x.clamp(margin, (vp_w - margin - pop_w).max(margin));
            let pop_y = raw_y.clamp(
                top_bar_h + 6.0 * s,
                (vp_h - bottom_bar_h - 6.0 * s - pop_h).max(top_bar_h + 6.0 * s),
            );
            let pop = RectF::new(pop_x, pop_y + slide_y, pop_w, pop_h);
            layout.zoom_popover = Some(pop);
            layout.zoom_popover_opacity = ease;

            if state.hud.zoom_popover_open {
                let pad = 10.0 * s;
                let ix = pop.x + pad;
                let iw = (pop.w - 2.0 * pad).max(40.0 * s);
                let gap = 5.0 * s;
                let input_y = pop.y + pad + 18.0 * s;
                let input_h = 26.0 * s;
                layout.controls.push(HudRegion {
                    control: HudControl::ZoomInputBox,
                    rect: RectF::new(ix, input_y, iw, input_h),
                });

                let grid_y = input_y + input_h + 8.0 * s;
                let btn_h = 24.0 * s;
                let col_w = (iw - gap * 2.0) / 3.0;
                let presets = [
                    HudControl::ZoomPresetFit,
                    HudControl::ZoomPreset(25),
                    HudControl::ZoomPreset(50),
                    HudControl::ZoomPreset(100),
                    HudControl::ZoomPreset(200),
                    HudControl::ZoomPreset(400),
                ];
                for (idx, ctrl) in presets.into_iter().enumerate() {
                    let row = idx / 3;
                    let col = idx % 3;
                    layout.controls.push(HudRegion {
                        control: ctrl,
                        rect: RectF::new(
                            ix + (col_w + gap) * col as f32,
                            grid_y + (btn_h + gap) * row as f32,
                            col_w,
                            btn_h,
                        ),
                    });
                }
            }
        }

        // 7. Compact Squarish Glass Toast Notification Badge (optional countdown ring + Undo button)
        if let Some(toast) = &state.hud.active_toast {
            if toast.opacity > 0.01 {
                let toast_h = if toast.undo_action {
                    32.0 * s
                } else {
                    28.0 * s
                };
                let extra_w = if toast.undo_action {
                    84.0 * s
                } else {
                    24.0 * s
                };
                let est_w = ((toast.text.chars().count() as f32) * 6.0 * s + extra_w)
                    .clamp(78.0 * s, (usable_w - 2.0 * margin).max(78.0 * s));
                let slide_y = (1.0 - toast.opacity) * 6.0 * s;
                let toast_x = ((usable_w - est_w) * 0.5).max(margin);
                let toast_y =
                    (bottom_bar_top - 10.0 * s - toast_h + slide_y).max(top_bar_h + margin);
                let toast_rect = RectF::new(toast_x, toast_y, est_w, toast_h);
                layout.toast_pill = Some(toast_rect);
                layout.toast_opacity = toast.opacity.clamp(0.0, 1.0);

                if toast.undo_action {
                    let btn_w = 48.0 * s;
                    let btn_h = 22.0 * s;
                    let btn_x = toast_rect.right() - btn_w - 6.0 * s;
                    let btn_y = toast_rect.y + (toast_rect.h - btn_h) * 0.5;
                    layout.controls.push(HudRegion {
                        control: HudControl::ToastUndoButton,
                        rect: RectF::new(btn_x, btn_y, btn_w, btn_h),
                    });
                }
            }
        }

        // Append container background hit targets last so specific buttons win hit testing.
        if let Some(r) = layout.zoom_popover {
            if state.hud.zoom_popover_open {
                layout.controls.push(HudRegion {
                    control: HudControl::ZoomPopoverBackground,
                    rect: r,
                });
            }
        }
        if let Some(r) = layout.keybinds_modal {
            if state.hud.keybinds_open {
                layout.controls.push(HudRegion {
                    control: HudControl::KeybindsModalBackground,
                    rect: r,
                });
            }
        }
        if let Some(r) = layout.context_menu {
            if state.hud.context_menu_open {
                layout.controls.push(HudRegion {
                    control: HudControl::ContextMenuBackground,
                    rect: r,
                });
            }
        }
        if let Some(r) = layout.settings_popover {
            if state.hud.settings_open {
                layout.controls.push(HudRegion {
                    control: HudControl::SettingsPopoverBackground,
                    rect: r,
                });
            }
        }
        if let Some(r) = layout.inspector_drawer {
            layout.controls.push(HudRegion {
                control: HudControl::InspectorDrawerBackground,
                rect: r,
            });
        }
        if let Some(r) = layout.action_pill {
            layout.controls.push(HudRegion {
                control: HudControl::ActionPillBackground,
                rect: r,
            });
        }
        if let Some(r) = layout.top_pill {
            layout.controls.push(HudRegion {
                control: HudControl::TopBarBackground,
                rect: r,
            });
        }
        if let Some(r) = layout.bottom_pill {
            layout.controls.push(HudRegion {
                control: HudControl::BottomBarBackground,
                rect: r,
            });
        }
        if let Some(r) = layout.filmstrip_bar {
            if state.hud.filmstrip_open {
                layout.controls.push(HudRegion {
                    control: HudControl::FilmstripBackground,
                    rect: r,
                });
            }
        }

        layout
    }

    /// Returns the topmost interactive HUD control at physical pixel coordinate `(x, y)`.
    pub fn hit_test(&self, x: f32, y: f32) -> Option<HudHit> {
        for region in &self.controls {
            if region.rect.contains(x, y) {
                return Some(HudHit {
                    control: region.control,
                    rect: region.rect,
                    slider_t: region.rect.normalized_x(x),
                });
            }
        }
        None
    }

    /// Returns `true` if `(x, y)` lies over any visible glass HUD pill or the Inspector drawer.
    pub fn is_over_hud(&self, x: f32, y: f32) -> bool {
        self.top_pill.is_some_and(|r| r.contains(x, y))
            || self.action_pill.is_some_and(|r| r.contains(x, y))
            || self.settings_pill.is_some_and(|r| r.contains(x, y))
            || self.settings_popover.is_some_and(|r| r.contains(x, y))
            || self.zoom_popover.is_some_and(|r| r.contains(x, y))
            || self.keybinds_modal.is_some_and(|r| r.contains(x, y))
            || self.context_menu.is_some_and(|r| r.contains(x, y))
            || self.bottom_pill.is_some_and(|r| r.contains(x, y))
            || self.filmstrip_bar.is_some_and(|r| r.contains(x, y))
            || self.toast_pill.is_some_and(|r| r.contains(x, y))
            || self.left_arrow.is_some_and(|r| r.contains(x, y))
            || self.right_arrow.is_some_and(|r| r.contains(x, y))
            || self.inspector_drawer.is_some_and(|r| r.contains(x, y))
    }

    /// Returns `true` if any frosted glass surface needs to be rendered this frame.
    pub fn has_visible_glass(&self) -> bool {
        self.top_pill.is_some()
            || self.action_pill.is_some()
            || self.settings_pill.is_some()
            || self.settings_popover.is_some()
            || self.zoom_popover.is_some()
            || self.keybinds_modal.is_some()
            || self.context_menu.is_some()
            || self.bottom_pill.is_some()
            || self.filmstrip_bar.is_some()
            || self.left_arrow.is_some()
            || self.right_arrow.is_some()
            || self.toast_pill.is_some()
            || self.inspector_drawer.is_some()
    }

    /// Finds the computed rect for a specific interactive control.
    pub fn control_rect(&self, target: HudControl) -> Option<RectF> {
        self.controls
            .iter()
            .find(|r| r.control == target)
            .map(|r| r.rect)
    }
}

// ---------------------------------------------------------------------------
// Dual-Kawase Frosted Glass GPU Pass
// ---------------------------------------------------------------------------

struct OffscreenTarget {
    texture: ID3D11Texture2D,
    rtv: ID3D11RenderTargetView,
    srv: ID3D11ShaderResourceView,
    width: u32,
    height: u32,
}

impl OffscreenTarget {
    fn new(
        device: &ID3D11Device,
        width: u32,
        height: u32,
        format: DXGI_FORMAT,
    ) -> Result<Self, GfxError> {
        let w = width.max(1);
        let h = height.max(1);
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut texture: Option<ID3D11Texture2D> = None;
        let mut rtv: Option<ID3D11RenderTargetView> = None;
        let mut srv: Option<ID3D11ShaderResourceView> = None;
        unsafe {
            device
                .CreateTexture2D(&desc, None, Some(&mut texture))
                .map_err(|e| GfxError::Render(format!("Kawase CreateTexture2D failed: {e}")))?;
            let tex = texture.unwrap();
            device
                .CreateRenderTargetView(&tex, None, Some(&mut rtv))
                .map_err(|e| GfxError::Render(format!("Kawase CreateRTV failed: {e}")))?;
            device
                .CreateShaderResourceView(&tex, None, Some(&mut srv))
                .map_err(|e| GfxError::Render(format!("Kawase CreateSRV failed: {e}")))?;
            Ok(Self {
                texture: tex,
                rtv: rtv.unwrap(),
                srv: srv.unwrap(),
                width: w,
                height: h,
            })
        }
    }
}

/// Phase 1 GPU Dual-Kawase blur pyramid & SDF frosted glass panel compositor.
pub struct GlassHudPass {
    vs_fullscreen: ID3D11VertexShader,
    vs_panel: ID3D11VertexShader,
    ps_downsample: ID3D11PixelShader,
    ps_upsample: ID3D11PixelShader,
    ps_composite: ID3D11PixelShader,
    cb_kawase: ID3D11Buffer,
    cb_glass: ID3D11Buffer,
    sampler_linear_clamp: ID3D11SamplerState,
    rasterizer: ID3D11RasterizerState,
    blend_replace: ID3D11BlendState,
    blend_premul: ID3D11BlendState,

    // Ping-pong blur pyramid (reallocated lazily on viewport size/format change)
    capture_tex: Option<OffscreenTarget>,
    half_tex: Option<OffscreenTarget>,
    quarter_tex: Option<OffscreenTarget>,
    up_half_tex: Option<OffscreenTarget>,
    cached_size: (u32, u32),
    cached_format: DXGI_FORMAT,
}

impl GlassHudPass {
    pub fn new(
        device: &ID3D11Device,
        width: u32,
        height: u32,
        format: DXGI_FORMAT,
    ) -> Result<Self, GfxError> {
        let _span = vitro_trace::span("gfx", "GlassHudPass::new");

        let mut vs_fullscreen: Option<ID3D11VertexShader> = None;
        let mut vs_panel: Option<ID3D11VertexShader> = None;
        let mut ps_downsample: Option<ID3D11PixelShader> = None;
        let mut ps_upsample: Option<ID3D11PixelShader> = None;
        let mut ps_composite: Option<ID3D11PixelShader> = None;

        unsafe {
            device
                .CreateVertexShader(GLASS_KAWASE_VS, None, Some(&mut vs_fullscreen))
                .map_err(|e| GfxError::Shader(format!("CreateVS(glass_kawase) failed: {e}")))?;
            device
                .CreateVertexShader(GLASS_PANEL_VS, None, Some(&mut vs_panel))
                .map_err(|e| GfxError::Shader(format!("CreateVS(glass_panel) failed: {e}")))?;
            device
                .CreatePixelShader(GLASS_DOWNSAMPLE_PS, None, Some(&mut ps_downsample))
                .map_err(|e| GfxError::Shader(format!("CreatePS(PSDownsample) failed: {e}")))?;
            device
                .CreatePixelShader(GLASS_UPSAMPLE_PS, None, Some(&mut ps_upsample))
                .map_err(|e| GfxError::Shader(format!("CreatePS(PSUpsample) failed: {e}")))?;
            device
                .CreatePixelShader(GLASS_COMPOSITE_PS, None, Some(&mut ps_composite))
                .map_err(|e| GfxError::Shader(format!("CreatePS(PSGlassComposite) failed: {e}")))?;
        }

        let cb_kawase = create_constant_buffer::<KawaseParams>(device)?;
        let cb_glass = create_constant_buffer::<GlassCompositeParams>(device)?;

        let samp_desc = D3D11_SAMPLER_DESC {
            Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
            MipLODBias: 0.0,
            MaxAnisotropy: 1,
            ComparisonFunc: D3D11_COMPARISON_NEVER,
            BorderColor: [0.0; 4],
            MinLOD: 0.0,
            MaxLOD: f32::MAX,
        };
        let mut sampler_linear_clamp: Option<ID3D11SamplerState> = None;
        unsafe {
            device
                .CreateSamplerState(&samp_desc, Some(&mut sampler_linear_clamp))
                .map_err(|e| GfxError::DeviceInit(format!("Glass sampler failed: {e}")))?;
        }

        let rast_desc = D3D11_RASTERIZER_DESC {
            FillMode: D3D11_FILL_SOLID,
            CullMode: D3D11_CULL_NONE,
            DepthClipEnable: false.into(),
            ..Default::default()
        };
        let mut rasterizer: Option<ID3D11RasterizerState> = None;
        unsafe {
            device
                .CreateRasterizerState(&rast_desc, Some(&mut rasterizer))
                .map_err(|e| GfxError::DeviceInit(format!("Glass rasterizer failed: {e}")))?;
        }

        let mut replace_desc = D3D11_BLEND_DESC::default();
        replace_desc.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
            BlendEnable: false.into(),
            RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
            ..Default::default()
        };
        let mut blend_replace: Option<ID3D11BlendState> = None;
        unsafe {
            device
                .CreateBlendState(&replace_desc, Some(&mut blend_replace))
                .map_err(|e| GfxError::DeviceInit(format!("Glass replace blend failed: {e}")))?;
        }

        // Premultiplied alpha Porter-Duff SRC_OVER blend state for SDF glass pills + soft shadow.
        let mut premul_desc = D3D11_BLEND_DESC::default();
        premul_desc.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
            BlendEnable: true.into(),
            SrcBlend: D3D11_BLEND_ONE,
            DestBlend: D3D11_BLEND_INV_SRC_ALPHA,
            BlendOp: D3D11_BLEND_OP_ADD,
            SrcBlendAlpha: D3D11_BLEND_ONE,
            DestBlendAlpha: D3D11_BLEND_INV_SRC_ALPHA,
            BlendOpAlpha: D3D11_BLEND_OP_ADD,
            RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
        };
        let mut blend_premul: Option<ID3D11BlendState> = None;
        unsafe {
            device
                .CreateBlendState(&premul_desc, Some(&mut blend_premul))
                .map_err(|e| GfxError::DeviceInit(format!("Glass premul blend failed: {e}")))?;
        }

        let mut pass = Self {
            vs_fullscreen: vs_fullscreen.unwrap(),
            vs_panel: vs_panel.unwrap(),
            ps_downsample: ps_downsample.unwrap(),
            ps_upsample: ps_upsample.unwrap(),
            ps_composite: ps_composite.unwrap(),
            cb_kawase,
            cb_glass,
            sampler_linear_clamp: sampler_linear_clamp.unwrap(),
            rasterizer: rasterizer.unwrap(),
            blend_replace: blend_replace.unwrap(),
            blend_premul: blend_premul.unwrap(),
            capture_tex: None,
            half_tex: None,
            quarter_tex: None,
            up_half_tex: None,
            cached_size: (0, 0),
            cached_format: format,
        };
        pass.ensure_targets(device, width, height, format)?;
        Ok(pass)
    }

    pub fn ensure_targets(
        &mut self,
        device: &ID3D11Device,
        width: u32,
        height: u32,
        format: DXGI_FORMAT,
    ) -> Result<(), GfxError> {
        let w = width.max(1);
        let h = height.max(1);
        if self.cached_size == (w, h) && self.cached_format == format && self.capture_tex.is_some()
        {
            return Ok(());
        }

        let half_w = (w / 2).max(1);
        let half_h = (h / 2).max(1);
        let q_w = (w / 4).max(1);
        let q_h = (h / 4).max(1);

        self.capture_tex = Some(OffscreenTarget::new(device, w, h, format)?);
        self.half_tex = Some(OffscreenTarget::new(device, half_w, half_h, format)?);
        self.quarter_tex = Some(OffscreenTarget::new(device, q_w, q_h, format)?);
        self.up_half_tex = Some(OffscreenTarget::new(device, half_w, half_h, format)?);
        self.cached_size = (w, h);
        self.cached_format = format;
        Ok(())
    }

    /// Captures the rendered image backbuffer, runs 2x Dual-Kawase Downsample + 2x Upsample,
    /// and composites every visible frosted glass panel (top pill, bottom pill, toast, drawer).
    #[allow(clippy::too_many_arguments)]
    pub fn render_panels(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        backbuffer: &ID3D11Texture2D,
        backbuffer_rtv: &ID3D11RenderTargetView,
        width: u32,
        height: u32,
        format: DXGI_FORMAT,
        is_scrgb: bool,
        layout: &HudLayout,
    ) -> Result<(), GfxError> {
        if !layout.has_visible_glass() {
            return Ok(());
        }

        let _span = vitro_trace::span("gfx", "GlassHudPass::render_panels");
        self.ensure_targets(device, width, height, format)?;

        let capture = self.capture_tex.as_ref().unwrap();
        let half = self.half_tex.as_ref().unwrap();
        let quarter = self.quarter_tex.as_ref().unwrap();
        let up_half = self.up_half_tex.as_ref().unwrap();

        // 1. Copy rendered image backbuffer into SRV-readable capture texture (~0.03 ms GPU blit).
        unsafe {
            context.OMSetRenderTargets(None, None);
            context.CopyResource(&capture.texture, backbuffer);
            context.RSSetState(&self.rasterizer);
            context.OMSetBlendState(&self.blend_replace, None, 0xFFFF_FFFF);
            context.IASetInputLayout(None);
            context.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            context.VSSetShader(&self.vs_fullscreen, None);
            context.PSSetSamplers(0, Some(&[Some(self.sampler_linear_clamp.clone())]));
        }

        // 2. Dual-Kawase 2-pass Downsample (full -> 1/2 -> 1/4)
        self.run_kawase_step(context, capture, half, &self.ps_downsample, 1.25)?;
        self.run_kawase_step(context, half, quarter, &self.ps_downsample, 1.75)?;

        // 3. Dual-Kawase 2-pass Tent Upsample (1/4 -> 1/2 -> 1/2 refined)
        self.run_kawase_step(context, quarter, up_half, &self.ps_upsample, 1.75)?;
        self.run_kawase_step(context, up_half, half, &self.ps_upsample, 1.25)?;

        // 4. Composite SDF Frosted Glass Panels onto backbuffer using premultiplied alpha blending.
        let full_vp = D3D11_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: width.max(1) as f32,
            Height: height.max(1) as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };

        unsafe {
            context.OMSetRenderTargets(Some(&[Some(backbuffer_rtv.clone())]), None);
            context.RSSetViewports(Some(&[full_vp]));
            context.OMSetBlendState(&self.blend_premul, None, 0xFFFF_FFFF);
            context.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
            context.VSSetShader(&self.vs_panel, None);
            context.PSSetShader(&self.ps_composite, None);
            context.PSSetShaderResources(0, Some(&[Some(half.srv.clone())]));
        }

        let s = layout.dpi_scale;
        let flags = if is_scrgb { GLASS_FLAG_OUTPUT_SCRGB } else { 0 };
        let vp_size = [width.max(1) as f32, height.max(1) as f32];

        let (bar_tint, pill_tint, popover_tint, rim_top_alpha) = match layout.theme {
            UiTheme::Discord => (
                [0.070, 0.073, 0.082, 0.92], // #121316 Discord top/bottom bar
                [0.105, 0.110, 0.122, 0.92], // #1B1C20 lifted floating pills & arrows
                [0.130, 0.136, 0.152, 0.96], // #212327 Discord popover/card surface
                0.11,
            ),
            UiTheme::Onyx => (
                [0.022, 0.023, 0.028, 0.90],
                [0.024, 0.025, 0.030, 0.90],
                [0.022, 0.023, 0.028, 0.95],
                0.14,
            ),
        };

        // Universal squarish corner radii across all chrome & popovers
        let r_pill = 8.0 * s;
        let r_popover = 10.0 * s;

        let draw_panel = |rect: RectF,
                          radius_px: f32,
                          tint: [f32; 4],
                          opacity: f32,
                          shadow_radius: f32,
                          shadow_alpha: f32,
                          shadow_offset_y: f32|
         -> Result<(), GfxError> {
            let params = GlassCompositeParams {
                viewport_size: vp_size,
                rect_min_px: [rect.x, rect.y],
                rect_size_px: [rect.w, rect.h],
                corner_radius_px: radius_px,
                border_width_px: (1.0 * s).max(1.0),
                tint_color: tint,
                rim_top_color: [1.0, 1.0, 1.0, rim_top_alpha],
                rim_bottom_color: [1.0, 1.0, 1.0, 0.04],
                shadow_color: [0.0, 0.0, 0.0, shadow_alpha],
                shadow_offset_px: [0.0, shadow_offset_y * s],
                shadow_radius_px: shadow_radius,
                vibrancy: 1.06,
                grain_strength: 1.0 / 255.0,
                opacity,
                flags,
                _pad: 0.0,
            };
            update_constant_buffer(context, &self.cb_glass, &params)?;
            unsafe {
                context.VSSetConstantBuffers(1, Some(&[Some(self.cb_glass.clone())]));
                context.PSSetConstantBuffers(1, Some(&[Some(self.cb_glass.clone())]));
                context.Draw(4, 0);
            }
            Ok(())
        };

        if let Some(rect) = layout.top_pill {
            draw_panel(
                rect,
                0.0,
                bar_tint,
                layout.top_pill_opacity,
                18.0 * s,
                0.22,
                2.0,
            )?;
        }
        if let Some(rect) = layout.action_pill {
            draw_panel(
                rect,
                r_pill,
                pill_tint,
                layout.action_pill_opacity,
                16.0 * s,
                0.36,
                4.0,
            )?;
        }
        if let Some(rect) = layout.settings_pill {
            draw_panel(
                rect,
                r_pill,
                pill_tint,
                layout.settings_pill_opacity,
                16.0 * s,
                0.36,
                4.0,
            )?;
        }
        if let Some(rect) = layout.settings_popover {
            draw_panel(
                rect,
                r_popover,
                popover_tint,
                layout.settings_popover_opacity,
                20.0 * s,
                0.42,
                5.0,
            )?;
        }
        if let Some(rect) = layout.bottom_pill {
            draw_panel(
                rect,
                0.0,
                bar_tint,
                layout.bottom_pill_opacity,
                16.0 * s,
                0.20,
                -2.0,
            )?;
        }
        if let Some(rect) = layout.filmstrip_bar {
            draw_panel(
                rect,
                r_pill,
                popover_tint,
                layout.filmstrip_opacity,
                16.0 * s,
                0.36,
                4.0,
            )?;
        }
        if let Some(rect) = layout.left_arrow {
            draw_panel(
                rect,
                r_pill,
                pill_tint,
                layout.arrow_opacity,
                12.0 * s,
                0.32,
                3.0,
            )?;
        }
        if let Some(rect) = layout.right_arrow {
            draw_panel(
                rect,
                r_pill,
                pill_tint,
                layout.arrow_opacity,
                12.0 * s,
                0.32,
                3.0,
            )?;
        }
        if let Some(rect) = layout.toast_pill {
            draw_panel(
                rect,
                r_pill,
                popover_tint,
                layout.toast_opacity,
                14.0 * s,
                0.34,
                3.0,
            )?;
        }
        if let Some(rect) = layout.inspector_drawer {
            draw_panel(
                rect,
                r_popover,
                popover_tint,
                layout.inspector_opacity,
                20.0 * s,
                0.40,
                5.0,
            )?;
        }
        if let Some(rect) = layout.context_menu {
            draw_panel(
                rect,
                r_popover,
                popover_tint,
                layout.context_menu_opacity,
                20.0 * s,
                0.44,
                5.0,
            )?;
        }
        if let Some(rect) = layout.keybinds_modal {
            draw_panel(
                rect,
                r_popover,
                popover_tint,
                layout.keybinds_modal_opacity,
                24.0 * s,
                0.48,
                6.0,
            )?;
        }
        if let Some(rect) = layout.zoom_popover {
            draw_panel(
                rect,
                r_popover,
                popover_tint,
                layout.zoom_popover_opacity,
                20.0 * s,
                0.44,
                5.0,
            )?;
        }

        // Unbind blurred SRV so `half_tex` can be bound as RTV cleanly next frame.
        unsafe {
            context.PSSetShaderResources(0, Some(&[None]));
        }

        Ok(())
    }

    fn run_kawase_step(
        &self,
        context: &ID3D11DeviceContext,
        src: &OffscreenTarget,
        dst: &OffscreenTarget,
        ps: &ID3D11PixelShader,
        offset: f32,
    ) -> Result<(), GfxError> {
        let params = KawaseParams {
            texel_size: [
                1.0 / src.width.max(1) as f32,
                1.0 / src.height.max(1) as f32,
            ],
            offset,
            _pad: 0.0,
        };
        update_constant_buffer(context, &self.cb_kawase, &params)?;

        let vp = D3D11_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: dst.width.max(1) as f32,
            Height: dst.height.max(1) as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };

        unsafe {
            context.PSSetShaderResources(0, Some(&[None]));
            context.OMSetRenderTargets(Some(&[Some(dst.rtv.clone())]), None);
            context.RSSetViewports(Some(&[vp]));
            context.PSSetShader(ps, None);
            context.PSSetConstantBuffers(0, Some(&[Some(self.cb_kawase.clone())]));
            context.PSSetShaderResources(0, Some(&[Some(src.srv.clone())]));
            context.Draw(3, 0);
            context.PSSetShaderResources(0, Some(&[None]));
        }
        Ok(())
    }
}
