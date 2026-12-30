//! HUD visibility, alpha backdrop modes, toast notifications, and animation playback state.

use serde::{Deserialize, Serialize};

/// Canvas transparency backdrop behind images with alpha channels (`B` key cycles).
///
/// Numeric discriminants match `PS_Image.hlsl`'s `backdrop_mode` cbuffer field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[repr(u32)]
pub enum AlphaBackdrop {
    /// Premultiplied transparent canvas revealing Windows 11 Acrylic/Mica glass behind the image.
    #[default]
    Acrylic = 0,
    /// Screen-space crisp transparency checkerboard.
    Checkerboard = 1,
    /// Solid dark matte backdrop (`#121216`).
    Dark = 2,
    /// Solid light matte backdrop (`#ECEEF2`).
    Light = 3,
}

impl AlphaBackdrop {
    /// Cycles through backdrop modes (`B` shortcut).
    pub const fn next(self) -> Self {
        match self {
            Self::Acrylic => Self::Checkerboard,
            Self::Checkerboard => Self::Dark,
            Self::Dark => Self::Light,
            Self::Light => Self::Acrylic,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Acrylic => "Acrylic Glass",
            Self::Checkerboard => "Checkerboard",
            Self::Dark => "Dark",
            Self::Light => "Light",
        }
    }
}

/// Visual severity/accent for floating glass toast badges.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    Info,
    Success,
    Warning,
    Error,
}

/// Transient frosted glass toast notification (e.g., `"Copied #FF8000FF"`, `"Moved to _picks"`).
#[derive(Debug, Clone, PartialEq)]
pub struct ToastMessage {
    pub text: String,
    pub kind: ToastKind,
    pub remaining_sec: f32,
    pub total_sec: f32,
    /// Smooth fade-in/fade-out opacity (`0.0..=1.0`).
    pub opacity: f32,
    /// When `true`, renders a circular countdown ring and a clickable `Undo` button inside the toast.
    pub undo_action: bool,
}

impl ToastMessage {
    pub const DEFAULT_DURATION_SEC: f32 = 1.8;
    pub const UNDO_DURATION_SEC: f32 = 5.0;

    pub fn new(text: impl Into<String>, kind: ToastKind, duration_sec: f32) -> Self {
        let total = duration_sec.max(0.25);
        Self {
            text: text.into(),
            kind,
            remaining_sec: total,
            total_sec: total,
            opacity: 0.0,
            undo_action: false,
        }
    }

    pub fn with_undo(text: impl Into<String>, kind: ToastKind) -> Self {
        let mut msg = Self::new(text, kind, Self::UNDO_DURATION_SEC);
        msg.undo_action = true;
        msg
    }

    /// Advances toast lifetime and returns `true` while still visible.
    pub fn tick(&mut self, dt_sec: f32) -> bool {
        let dt = dt_sec.clamp(0.0, 0.05);
        self.remaining_sec = (self.remaining_sec - dt).max(0.0);
        let elapsed = self.total_sec - self.remaining_sec;
        let fade_in = (elapsed / 0.12).clamp(0.0, 1.0);
        let fade_out = (self.remaining_sec / 0.25).clamp(0.0, 1.0);
        self.opacity = fade_in.min(fade_out);
        self.remaining_sec > 0.0
    }
}

/// Live status of Vitro's background GitHub Releases update checker & self-updater.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum UpdateStatus {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Available {
        version: String,
        download_url: String,
    },
    Downloading {
        version: String,
    },
    Installing {
        version: String,
    },
    Failed(String),
}

/// Floating glass HUD pills, window chrome flags, toast badge, and animated playback controls.
#[derive(Debug, Clone)]
pub struct HudState {
    /// Whether floating top/bottom glass pills are currently shown.
    pub visible: bool,
    /// Animated HUD opacity (`0.0` hidden .. `1.0` visible).
    pub opacity: f32,
    /// Seconds elapsed since last pointer motion or interaction.
    pub idle_timer_sec: f32,
    /// Auto-hide timeout in seconds (from `vitro.toml`).
    pub auto_hide_delay_sec: f32,
    /// Cursor is hovering over a HUD pill (suppresses auto-hide).
    pub pointer_over_hud: bool,
    /// Always-on-top window pin (`P` shortcut).
    pub pinned_on_top: bool,
    /// Borderless fullscreen toggle (`F11`).
    pub fullscreen: bool,
    /// Whether the top-right Settings popover is currently open.
    pub settings_open: bool,
    /// Smooth Chrome-style popup animation progress (`0.0` closed .. `1.0` open).
    pub settings_anim: f32,
    /// Transient preview value while dragging the UI Scale slider (committed on mouse release).
    pub ui_scale_preview: Option<f32>,
    /// Whether the Keybinds Cheat Sheet modal is currently open.
    pub keybinds_open: bool,
    /// Smooth Chrome-style popup animation progress for Keybinds modal (`0.0` .. `1.0`).
    pub keybinds_anim: f32,
    /// Whether the bottom Filmstrip thumbnail bar is currently open.
    pub filmstrip_open: bool,
    /// Smooth slide/fade animation progress for Filmstrip (`0.0` .. `1.0`).
    pub filmstrip_anim: f32,
    /// Horizontal manual scroll offset inside the Filmstrip bar (in physical pixels).
    pub filmstrip_scroll: f32,
    /// Whether the Zoom Presets + Exact % input popover is currently open.
    pub zoom_popover_open: bool,
    /// Smooth Chrome-style popup animation progress for Zoom popover (`0.0` .. `1.0`).
    pub zoom_popover_anim: f32,
    /// Anchor position `(x, y)` for the Zoom popover (`None` = anchored above bottom-right Zoom badge).
    pub zoom_popover_anchor: Option<[f32; 2]>,
    /// Live editable text buffer for exact zoom percentage input (digits only, e.g. `"137"`).
    pub zoom_input_text: String,
    /// Seconds the cursor has stayed continuously over the current hovered HUD control (for delayed tooltips).
    pub hover_dwell_sec: f32,
    /// Live GitHub Releases update checker status.
    pub update_status: UpdateStatus,
    /// Whether the right-click context menu is currently open.
    pub context_menu_open: bool,
    /// Anchor position `(x, y)` in physical pixels where the user right-clicked.
    pub context_menu_pos: [f32; 2],
    /// Smooth Chrome-style popup animation progress (`0.0` closed .. `1.0` open).
    pub context_menu_anim: f32,
    /// Active alpha transparency backdrop (`B`).
    pub backdrop: AlphaBackdrop,
    /// Currently visible floating glass toast, if any.
    pub active_toast: Option<ToastMessage>,
    /// Animated GIF/WebP playback pause flag (`K`).
    pub playback_paused: bool,
    /// Current animated frame index.
    pub current_anim_frame: usize,
    /// Accumulated milliseconds toward the next animation frame.
    pub anim_elapsed_ms: f32,
}

impl Default for HudState {
    fn default() -> Self {
        Self::new(AlphaBackdrop::Acrylic, 2.0)
    }
}

impl HudState {
    pub fn new(backdrop: AlphaBackdrop, auto_hide_delay_sec: f32) -> Self {
        Self {
            visible: true,
            opacity: 1.0,
            idle_timer_sec: 0.0,
            auto_hide_delay_sec: auto_hide_delay_sec.max(0.25),
            pointer_over_hud: false,
            pinned_on_top: false,
            fullscreen: false,
            settings_open: false,
            settings_anim: 0.0,
            ui_scale_preview: None,
            keybinds_open: false,
            keybinds_anim: 0.0,
            filmstrip_open: false,
            filmstrip_anim: 0.0,
            filmstrip_scroll: 0.0,
            zoom_popover_open: false,
            zoom_popover_anim: 0.0,
            zoom_popover_anchor: None,
            zoom_input_text: String::new(),
            hover_dwell_sec: 0.0,
            update_status: UpdateStatus::Idle,
            context_menu_open: false,
            context_menu_pos: [0.0, 0.0],
            context_menu_anim: 0.0,
            backdrop,
            active_toast: None,
            playback_paused: false,
            current_anim_frame: 0,
            anim_elapsed_ms: 0.0,
        }
    }

    /// Wakes the floating HUD on mouse move or keyboard feedback.
    pub fn on_pointer_activity(&mut self) {
        self.visible = true;
        self.idle_timer_sec = 0.0;
    }

    /// Displays a transient floating glass toast badge.
    pub fn show_toast(&mut self, text: impl Into<String>, kind: ToastKind) {
        self.active_toast = Some(ToastMessage::new(
            text,
            kind,
            ToastMessage::DEFAULT_DURATION_SEC,
        ));
    }

    /// Displays an extended toast with a circular countdown ring and clickable `Undo` button.
    pub fn show_undo_toast(&mut self, text: impl Into<String>, kind: ToastKind) {
        self.active_toast = Some(ToastMessage::with_undo(text, kind));
    }

    /// Cycles the alpha backdrop and displays a confirmation toast.
    pub fn cycle_backdrop(&mut self) -> AlphaBackdrop {
        self.backdrop = self.backdrop.next();
        self.show_toast(
            format!("Backdrop: {}", self.backdrop.label()),
            ToastKind::Info,
        );
        self.backdrop
    }

    /// Resets animation timeline when switching images.
    pub fn reset_animation(&mut self) {
        self.playback_paused = false;
        self.current_anim_frame = 0;
        self.anim_elapsed_ms = 0.0;
    }

    /// Advances HUD fade, auto-hide timer, and active toast.
    /// Returns `true` if any visual HUD element is actively animating.
    pub fn tick(&mut self, dt_sec: f32) -> bool {
        let dt = dt_sec.clamp(0.0, 0.05);
        let mut animating = false;

        // Auto-hide countdown when pointer is idle outside HUD pills.
        if self.visible && !self.pointer_over_hud {
            self.idle_timer_sec += dt;
            if self.idle_timer_sec >= self.auto_hide_delay_sec {
                self.visible = false;
            }
        }

        // Smooth exponential opacity transition (~150ms).
        let target_opacity = if self.visible { 1.0 } else { 0.0 };
        let diff = target_opacity - self.opacity;
        if diff.abs() > 0.005 {
            let rate = if self.visible { 18.0 } else { 9.0 };
            self.opacity = (self.opacity + diff * (1.0 - (-rate * dt).exp())).clamp(0.0, 1.0);
            animating = true;
        } else {
            self.opacity = target_opacity;
        }

        // Smooth Chrome-style popup animation for Settings popover (~130ms open / ~90ms close).
        let target_settings = if self.settings_open { 1.0 } else { 0.0 };
        let s_diff = target_settings - self.settings_anim;
        if s_diff.abs() > 0.005 {
            let rate = if self.settings_open { 24.0 } else { 30.0 };
            self.settings_anim =
                (self.settings_anim + s_diff * (1.0 - (-rate * dt).exp())).clamp(0.0, 1.0);
            animating = true;
        } else {
            self.settings_anim = target_settings;
        }

        // Smooth Chrome-style popup animation for Keybinds Cheat Sheet modal.
        let target_kb = if self.keybinds_open { 1.0 } else { 0.0 };
        let kb_diff = target_kb - self.keybinds_anim;
        if kb_diff.abs() > 0.005 {
            let rate = if self.keybinds_open { 24.0 } else { 30.0 };
            self.keybinds_anim =
                (self.keybinds_anim + kb_diff * (1.0 - (-rate * dt).exp())).clamp(0.0, 1.0);
            animating = true;
        } else {
            self.keybinds_anim = target_kb;
        }

        // Smooth slide/fade animation for Bottom Filmstrip.
        let target_fs = if self.filmstrip_open { 1.0 } else { 0.0 };
        let fs_diff = target_fs - self.filmstrip_anim;
        if fs_diff.abs() > 0.005 {
            let rate = if self.filmstrip_open { 22.0 } else { 26.0 };
            self.filmstrip_anim =
                (self.filmstrip_anim + fs_diff * (1.0 - (-rate * dt).exp())).clamp(0.0, 1.0);
            animating = true;
        } else {
            self.filmstrip_anim = target_fs;
        }

        // Smooth Chrome-style popup animation for Zoom Presets popover.
        let target_zp = if self.zoom_popover_open { 1.0 } else { 0.0 };
        let zp_diff = target_zp - self.zoom_popover_anim;
        if zp_diff.abs() > 0.005 {
            let rate = if self.zoom_popover_open { 26.0 } else { 32.0 };
            self.zoom_popover_anim =
                (self.zoom_popover_anim + zp_diff * (1.0 - (-rate * dt).exp())).clamp(0.0, 1.0);
            animating = true;
        } else {
            self.zoom_popover_anim = target_zp;
        }

        // Advance tooltip dwell timer smoothly while hovering a HUD control (stops once tooltip is visible).
        if self.pointer_over_hud && self.hover_dwell_sec < 0.45 {
            self.hover_dwell_sec = (self.hover_dwell_sec + dt).min(0.45);
            animating = true;
        }

        // Smooth Chrome-style popup animation for Right-Click Context Menu.
        let target_ctx = if self.context_menu_open { 1.0 } else { 0.0 };
        let c_diff = target_ctx - self.context_menu_anim;
        if c_diff.abs() > 0.005 {
            let rate = if self.context_menu_open { 26.0 } else { 32.0 };
            self.context_menu_anim =
                (self.context_menu_anim + c_diff * (1.0 - (-rate * dt).exp())).clamp(0.0, 1.0);
            animating = true;
        } else {
            self.context_menu_anim = target_ctx;
        }

        // Keep ticking while auto-hide countdown is pending (low-cost check can also use OS timer,
        // so only mark high-rate frame animation active during actual opacity/toast transitions).
        if let Some(toast) = &mut self.active_toast {
            if toast.tick(dt) {
                animating = true;
            } else {
                self.active_toast = None;
                animating = true; // one final frame to clear toast
            }
        }

        animating
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backdrop_cycles_through_all_four_modes() {
        let mut b = AlphaBackdrop::Acrylic;
        b = b.next();
        assert_eq!(b, AlphaBackdrop::Checkerboard);
        b = b.next();
        assert_eq!(b, AlphaBackdrop::Dark);
        b = b.next();
        assert_eq!(b, AlphaBackdrop::Light);
        b = b.next();
        assert_eq!(b, AlphaBackdrop::Acrylic);
    }

    #[test]
    fn toast_fades_in_out_and_clears() {
        let mut hud = HudState::new(AlphaBackdrop::Acrylic, 1.0);
        hud.show_toast("Copied #112233FF", ToastKind::Success);
        assert!(hud.active_toast.is_some());

        for _ in 0..100 {
            hud.tick(0.02);
        }
        assert!(hud.active_toast.is_none());
        assert!(!hud.visible);
        assert_eq!(hud.opacity, 0.0);
    }
}
