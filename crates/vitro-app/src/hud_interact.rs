//! Interactive HUD button clicks, EV/Gamma slider dragging, cursor shape mapping,
//! and Win32 `WM_NCHITTEST` region resolution connecting `vitro-gfx` and `vitro-win32`.

use vitro_core::{AppCommand, ChannelMode, InspectorState, ToastKind, UpdateStatus};
use vitro_gfx::{HudControl, HudHit, HudLayout};
use vitro_win32::{CursorShape, HitTestRegion};

use crate::controller::AppController;
use crate::shortcuts::Action;

/// Which glass slider is currently captured by a left-button drag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveSlider {
    Ev,
    Gamma,
    UiScale,
    ContextZoom,
}

/// Side effect handled directly by the windowing/OS shell rather than [`AppController`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HudWindowEffect {
    None,
    Minimize,
    ToggleMaximize,
    Close,
    StartSystemMove,
    RegisterDefaultApp,
}

/// Maps a [`HudLayout`] hit at client `(x, y)` into a Win32 `WM_NCHITTEST` region.
///
/// The top glass pill's empty background behaves as a native caption bar so dragging
/// the pill supports Windows 11 Aero Snap and Snap Assist, while individual buttons
/// and the Inspector drawer remain interactive client controls.
pub fn hit_test_region_for_layout(layout: &HudLayout, x: i32, y: i32) -> HitTestRegion {
    match layout.hit_test(x as f32, y as f32) {
        Some(hit) => match hit.control {
            HudControl::TopBarBackground => HitTestRegion::Caption,
            _ => HitTestRegion::Client,
        },
        None => HitTestRegion::Client,
    }
}

/// Selects an appropriate native Win32 cursor shape for the hovered HUD control.
pub fn cursor_for_hud_control(control: Option<HudControl>, dragging_canvas: bool) -> CursorShape {
    if dragging_canvas {
        return CursorShape::Move;
    }
    match control {
        None => CursorShape::Arrow,
        Some(
            HudControl::TopBarBackground
            | HudControl::ActionPillBackground
            | HudControl::SettingsPopoverBackground
            | HudControl::KeybindsModalBackground
            | HudControl::ZoomPopoverBackground
            | HudControl::ZoomInputBox
            | HudControl::ContextMenuBackground
            | HudControl::BottomBarBackground
            | HudControl::FilmstripBackground
            | HudControl::InspectorDrawerBackground,
        ) => CursorShape::Arrow,
        Some(
            HudControl::EvSlider
            | HudControl::GammaSlider
            | HudControl::UiScaleSlider
            | HudControl::CtxZoomSlider,
        ) => CursorShape::ResizeHorizontal,
        Some(_) => CursorShape::Hand,
    }
}

/// Applies normalized slider progress `t in [0.0, 1.0]` to EV (`-8..+8`) or Gamma (`0.2..3.0`).
pub fn apply_slider_value(
    controller: &mut AppController,
    slider: ActiveSlider,
    t: f32,
) -> Vec<AppCommand> {
    let t = t.clamp(0.0, 1.0);
    let mut cmds = Vec::new();
    match slider {
        ActiveSlider::Ev => {
            let ev = InspectorState::MIN_EV + t * (InspectorState::MAX_EV - InspectorState::MIN_EV);
            // Snap gently to exact 0.0 near center detent
            let snapped = if ev.abs() < 0.18 {
                0.0
            } else {
                (ev * 20.0).round() / 20.0
            };
            controller.state.inspector.set_ev(snapped);
            if controller.state.inspector.open {
                cmds.push(AppCommand::ComputeHistogram {
                    generation: controller.state.folder.generation(),
                });
            }
        }
        ActiveSlider::Gamma => {
            let gamma = InspectorState::MIN_GAMMA
                + t * (InspectorState::MAX_GAMMA - InspectorState::MIN_GAMMA);
            let snapped = if (gamma - 1.0).abs() < 0.05 {
                1.0
            } else {
                (gamma * 20.0).round() / 20.0
            };
            controller.state.inspector.set_gamma(snapped);
            if controller.state.inspector.open {
                cmds.push(AppCommand::ComputeHistogram {
                    generation: controller.state.folder.generation(),
                });
            }
        }
        ActiveSlider::UiScale => {
            let raw = 0.75 + t * 1.0; // 0.75..=1.75
            let snapped = if (raw - 1.0).abs() < 0.03 {
                1.0
            } else {
                (raw * 20.0).round() / 20.0
            };
            // Store preview while dragging so the Settings popover doesn't jump under the cursor.
            controller.state.hud.ui_scale_preview = Some(snapped.clamp(0.75, 1.75));
        }
        ActiveSlider::ContextZoom => {
            // Smooth direct target zoom (log scale 10%..800%) — no exponential spring compounding!
            let target_zoom = 0.1_f32 * (8.0_f32 / 0.1_f32).powf(t);
            let center = controller.state.viewport.center();
            controller
                .state
                .camera
                .zoom_to_at(target_zoom, center, controller.state.viewport);
        }
    }
    cmds.push(AppCommand::RequestRedraw);
    cmds
}

/// Handles a left mouse click on a hit-tested [`HudHit`].
/// Returns `(commands, active_slider_capture, window_effect)`.
pub fn handle_hud_click(
    controller: &mut AppController,
    hit: HudHit,
) -> (Vec<AppCommand>, Option<ActiveSlider>, HudWindowEffect) {
    match hit.control {
        HudControl::TopBarBackground => (Vec::new(), None, HudWindowEffect::StartSystemMove),
        HudControl::ActionPillBackground
        | HudControl::SettingsPopoverBackground
        | HudControl::KeybindsModalBackground
        | HudControl::ZoomPopoverBackground
        | HudControl::ZoomInputBox
        | HudControl::ContextMenuBackground
        | HudControl::BottomBarBackground
        | HudControl::FilmstripBackground
        | HudControl::InspectorDrawerBackground => (Vec::new(), None, HudWindowEffect::None),
        HudControl::SettingsButton => {
            controller.state.hud.context_menu_open = false;
            controller.state.hud.keybinds_open = false;
            controller.state.hud.settings_open = !controller.state.hud.settings_open;
            (vec![AppCommand::RequestRedraw], None, HudWindowEffect::None)
        }
        HudControl::UiScaleSlider => {
            let cmds = apply_slider_value(controller, ActiveSlider::UiScale, hit.slider_t);
            (cmds, Some(ActiveSlider::UiScale), HudWindowEffect::None)
        }
        HudControl::ResetUiScale => {
            controller.state.hud.ui_scale_preview = None;
            controller.state.config.ui_scale = 1.0;
            let _ = controller.state.config.save_to_default_path();
            controller
                .state
                .hud
                .show_toast("UI Scale 100%", ToastKind::Info);
            (vec![AppCommand::RequestRedraw], None, HudWindowEffect::None)
        }
        HudControl::ThemeOption(theme) => {
            controller.state.config.theme = theme;
            let _ = controller.state.config.save_to_default_path();
            controller
                .state
                .hud
                .show_toast(format!("Theme: {}", theme.label()), ToastKind::Info);
            (
                vec![AppCommand::SetUiTheme(theme), AppCommand::RequestRedraw],
                None,
                HudWindowEffect::None,
            )
        }
        HudControl::PanModeOption(mode) => {
            controller.state.config.pan_mode = mode;
            controller
                .state
                .camera
                .set_pan_mode(mode, controller.state.viewport);
            let _ = controller.state.config.save_to_default_path();
            controller
                .state
                .hud
                .show_toast(format!("Panning: {}", mode.label()), ToastKind::Info);
            (
                vec![AppCommand::SetPanMode(mode), AppCommand::RequestRedraw],
                None,
                HudWindowEffect::None,
            )
        }
        HudControl::WarmStandbyToggle => {
            let next = !controller.state.config.warm_standby;
            controller.state.config.warm_standby = next;
            let _ = controller.state.config.save_to_default_path();
            (
                vec![AppCommand::SetWarmStandby(next), AppCommand::RequestRedraw],
                None,
                HudWindowEffect::None,
            )
        }
        HudControl::ShowKeybindsButton => {
            controller.state.hud.settings_open = false;
            controller.state.hud.keybinds_open = true;
            (vec![AppCommand::RequestRedraw], None, HudWindowEffect::None)
        }
        HudControl::KeybindsCloseButton => {
            controller.state.hud.keybinds_open = false;
            (vec![AppCommand::RequestRedraw], None, HudWindowEffect::None)
        }
        HudControl::OpenGitHubButton => (
            vec![AppCommand::OpenGitHubRepo],
            None,
            HudWindowEffect::None,
        ),
        HudControl::CheckUpdateButton => {
            let cmd = match &controller.state.hud.update_status {
                UpdateStatus::Available {
                    version,
                    download_url,
                } => AppCommand::InstallUpdate {
                    version: version.clone(),
                    download_url: download_url.clone(),
                },
                UpdateStatus::Checking
                | UpdateStatus::Downloading { .. }
                | UpdateStatus::Installing { .. } => AppCommand::RequestRedraw,
                _ => AppCommand::CheckForUpdates { silent: false },
            };
            (
                vec![cmd, AppCommand::RequestRedraw],
                None,
                HudWindowEffect::None,
            )
        }
        HudControl::CtxZoomSlider => {
            let cmds = apply_slider_value(controller, ActiveSlider::ContextZoom, hit.slider_t);
            (cmds, Some(ActiveSlider::ContextZoom), HudWindowEffect::None)
        }
        HudControl::CtxZoomReset => {
            controller.state.hud.context_menu_open = false;
            controller.state.hud.settings_open = false;
            controller.state.hud.keybinds_open = false;
            controller.state.hud.zoom_popover_anchor =
                Some([hit.rect.x + hit.rect.w * 0.5, hit.rect.y]);
            controller.state.hud.zoom_input_text.clear();
            controller.state.hud.zoom_popover_open = true;
            (vec![AppCommand::RequestRedraw], None, HudWindowEffect::None)
        }
        HudControl::CtxRotateCcw90 => (
            vec![
                AppCommand::RotateActiveImageCcw90,
                AppCommand::RequestRedraw,
            ],
            None,
            HudWindowEffect::None,
        ),
        HudControl::CtxRotateCw90 => (
            vec![AppCommand::RotateActiveImageCw90, AppCommand::RequestRedraw],
            None,
            HudWindowEffect::None,
        ),
        HudControl::CtxRotate180 => (
            vec![AppCommand::RotateActiveImage180, AppCommand::RequestRedraw],
            None,
            HudWindowEffect::None,
        ),
        HudControl::CtxFlipH => (
            vec![
                AppCommand::FlipActiveImageHorizontal,
                AppCommand::RequestRedraw,
            ],
            None,
            HudWindowEffect::None,
        ),
        HudControl::CtxFlipV => (
            vec![
                AppCommand::FlipActiveImageVertical,
                AppCommand::RequestRedraw,
            ],
            None,
            HudWindowEffect::None,
        ),
        HudControl::CtxCopy => {
            controller.state.hud.context_menu_open = false;
            (
                controller.dispatch_action(Action::CopyImage),
                None,
                HudWindowEffect::None,
            )
        }
        HudControl::CtxShowInFolder => {
            controller.state.hud.context_menu_open = false;
            (
                vec![AppCommand::ShowInFolder, AppCommand::RequestRedraw],
                None,
                HudWindowEffect::None,
            )
        }
        HudControl::CtxSetWallpaper => {
            controller.state.hud.context_menu_open = false;
            (
                vec![AppCommand::SetAsDesktopWallpaper, AppCommand::RequestRedraw],
                None,
                HudWindowEffect::None,
            )
        }
        HudControl::CtxDelete => {
            controller.state.hud.context_menu_open = false;
            (
                controller.dispatch_action(Action::DeleteToRecycleBin),
                None,
                HudWindowEffect::None,
            )
        }
        HudControl::DeleteButton => (
            controller.dispatch_action(Action::DeleteToRecycleBin),
            None,
            HudWindowEffect::None,
        ),
        HudControl::CopyButton => (
            controller.dispatch_action(Action::CopyImage),
            None,
            HudWindowEffect::None,
        ),
        HudControl::SaveExportButton => (
            controller.dispatch_action(Action::SaveOrExportImage),
            None,
            HudWindowEffect::None,
        ),
        HudControl::PrintButton => (
            controller.dispatch_action(Action::PrintImage),
            None,
            HudWindowEffect::None,
        ),
        HudControl::PinButton => (
            controller.dispatch_action(Action::TogglePin),
            None,
            HudWindowEffect::None,
        ),
        HudControl::InspectorButton => (
            controller.dispatch_action(Action::ToggleInspector),
            None,
            HudWindowEffect::None,
        ),
        HudControl::MinimizeButton => (Vec::new(), None, HudWindowEffect::Minimize),
        HudControl::MaximizeButton => (Vec::new(), None, HudWindowEffect::ToggleMaximize),
        HudControl::CloseButton => (Vec::new(), None, HudWindowEffect::Close),
        HudControl::PrevImage => (
            controller.dispatch_action(Action::PrevImage),
            None,
            HudWindowEffect::None,
        ),
        HudControl::NextImage => (
            controller.dispatch_action(Action::NextImage),
            None,
            HudWindowEffect::None,
        ),
        HudControl::ZoomToggle => {
            let next = !controller.state.hud.zoom_popover_open;
            controller.state.hud.settings_open = false;
            controller.state.hud.context_menu_open = false;
            controller.state.hud.keybinds_open = false;
            controller.state.hud.zoom_popover_anchor = None;
            controller.state.hud.zoom_input_text.clear();
            controller.state.hud.zoom_popover_open = next;
            (vec![AppCommand::RequestRedraw], None, HudWindowEffect::None)
        }
        HudControl::ZoomPresetFit => {
            controller.state.hud.zoom_popover_open = false;
            (
                controller.dispatch_action(Action::FitToViewport),
                None,
                HudWindowEffect::None,
            )
        }
        HudControl::ZoomPreset(pct) => {
            controller.state.hud.zoom_popover_open = false;
            let z = (pct as f32 / 100.0).clamp(0.02, 64.0);
            let center = controller.state.viewport.center();
            controller
                .state
                .camera
                .zoom_to_at(z, center, controller.state.viewport);
            (vec![AppCommand::RequestRedraw], None, HudWindowEffect::None)
        }
        HudControl::FitToWindowButton => (
            controller.dispatch_action(Action::FitToViewport),
            None,
            HudWindowEffect::None,
        ),
        HudControl::FilmstripToggle => (
            controller.dispatch_action(Action::ToggleFilmstrip),
            None,
            HudWindowEffect::None,
        ),
        HudControl::FilmstripItem(idx) => {
            controller.state.hud.filmstrip_scroll = 0.0;
            (
                controller.jump_to_folder_index(idx),
                None,
                HudWindowEffect::None,
            )
        }
        HudControl::ToastUndoButton => {
            controller.state.hud.active_toast = None;
            (
                controller.dispatch_action(Action::Undo),
                None,
                HudWindowEffect::None,
            )
        }
        HudControl::BackdropCycle => (
            controller.dispatch_action(Action::CycleBackdrop),
            None,
            HudWindowEffect::None,
        ),
        HudControl::ChannelCycle => {
            let next = match controller.state.inspector.channel_mode {
                ChannelMode::Rgb => ChannelMode::Red,
                ChannelMode::Red => ChannelMode::Green,
                ChannelMode::Green => ChannelMode::Blue,
                ChannelMode::Blue => ChannelMode::Alpha,
                ChannelMode::Alpha => ChannelMode::Luma,
                ChannelMode::Luma => ChannelMode::Rgb,
            };
            controller.state.inspector.initialized = true;
            controller.state.inspector.channel_mode = next;
            controller
                .state
                .hud
                .show_toast(format!("Channel: {}", next.label()), ToastKind::Info);
            (vec![AppCommand::RequestRedraw], None, HudWindowEffect::None)
        }
        HudControl::RegisterDefault => (Vec::new(), None, HudWindowEffect::RegisterDefaultApp),
        HudControl::ResetInspector => {
            let mut cmds = controller.dispatch_action(Action::ResetInspector);
            if controller.state.inspector.open {
                cmds.push(AppCommand::ComputeHistogram {
                    generation: controller.state.folder.generation(),
                });
            }
            (cmds, None, HudWindowEffect::None)
        }
        HudControl::ChannelPill(ch) => {
            let cmds = if ch == ChannelMode::Rgb {
                controller.state.inspector.initialized = true;
                controller.state.inspector.channel_mode = ChannelMode::Rgb;
                vec![AppCommand::RequestRedraw]
            } else {
                controller.dispatch_action(Action::ToggleChannel(ch))
            };
            (cmds, None, HudWindowEffect::None)
        }
        HudControl::EvSlider => {
            let cmds = apply_slider_value(controller, ActiveSlider::Ev, hit.slider_t);
            (cmds, Some(ActiveSlider::Ev), HudWindowEffect::None)
        }
        HudControl::GammaSlider => {
            let cmds = apply_slider_value(controller, ActiveSlider::Gamma, hit.slider_t);
            (cmds, Some(ActiveSlider::Gamma), HudWindowEffect::None)
        }
        HudControl::ToneMapPill(tm) => {
            controller.state.inspector.initialized = true;
            controller.state.inspector.tone_map = tm;
            let mut cmds = vec![AppCommand::RequestRedraw];
            if controller.state.inspector.open {
                cmds.push(AppCommand::ComputeHistogram {
                    generation: controller.state.folder.generation(),
                });
            }
            (cmds, None, HudWindowEffect::None)
        }
        HudControl::MipPrev => (
            controller.dispatch_action(Action::PrevMipLevel),
            None,
            HudWindowEffect::None,
        ),
        HudControl::MipNext => (
            controller.dispatch_action(Action::NextMipLevel),
            None,
            HudWindowEffect::None,
        ),
        HudControl::TilingToggle => (
            controller.dispatch_action(Action::ToggleTiling3x3),
            None,
            HudWindowEffect::None,
        ),
        HudControl::PixelGridToggle => {
            let current = controller
                .state
                .inspector
                .effective_pixel_grid(controller.state.camera.zoom());
            controller.state.inspector.initialized = true;
            controller.state.inspector.force_pixel_grid = Some(!current);
            controller.state.hud.show_toast(
                if !current {
                    "Pixel Grid: ON"
                } else {
                    "Pixel Grid: OFF"
                },
                ToastKind::Info,
            );
            (vec![AppCommand::RequestRedraw], None, HudWindowEffect::None)
        }
    }
}
