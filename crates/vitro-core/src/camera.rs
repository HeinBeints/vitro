//! 120–240 Hz critically-damped spring camera with cursor-anchored zoom,
//! configurable Fluid / Stiff / Free pan modes, Fit / 1:1 toggle, and viewport bounds clamping.

use crate::config::PanMode;

/// Viewport dimensions in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Viewport {
    pub width: f32,
    pub height: f32,
}

impl Viewport {
    pub const fn new(width: f32, height: f32) -> Self {
        Self { width, height }
    }

    #[inline]
    pub fn center(self) -> [f32; 2] {
        [self.width * 0.5, self.height * 0.5]
    }

    #[inline]
    pub fn is_valid(self) -> bool {
        self.width > 0.0 && self.height > 0.0
    }
}

/// Logical zoom presentation mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZoomMode {
    /// Automatically fits the full image inside the viewport (never upscales small images past 1:1 unless requested).
    Fit,
    /// Exact 1:1 physical pixel mapping (`zoom = 1.0`).
    ActualSize,
    /// Free user-controlled zoom level.
    Free,
}

/// Computed image quad transform in screen pixel coordinates for the renderer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CameraTransform {
    /// Center of the rendered image in screen pixels (`(0,0)` = top-left of viewport).
    pub center_x: f32,
    pub center_y: f32,
    /// Rendered image width & height in screen pixels (`image_size * zoom`).
    pub width: f32,
    pub height: f32,
    /// Current scale factor (`1.0` = 100% / 1:1 physical pixels).
    pub zoom: f32,
}

impl CameraTransform {
    /// Top-left corner of the image quad in screen pixels.
    #[inline]
    pub fn top_left(self) -> [f32; 2] {
        [
            self.center_x - self.width * 0.5,
            self.center_y - self.height * 0.5,
        ]
    }

    /// Bottom-right corner of the image quad in screen pixels.
    #[inline]
    pub fn bottom_right(self) -> [f32; 2] {
        [
            self.center_x + self.width * 0.5,
            self.center_y + self.height * 0.5,
        ]
    }
}

/// Critically-damped spring camera for Vitro's image canvas.
///
/// Uses an exact analytical critically-damped harmonic oscillator in log-zoom space
/// (`ln(zoom)`) and screen-pixel pan offset space so zooming feels perceptually uniform,
/// remains unconditionally stable at 60–360 Hz, and settles cleanly to zero velocity
/// so the render loop can sleep at 0% CPU/GPU when idle.
#[derive(Debug, Clone)]
pub struct SpringCamera {
    /// Source image dimensions in pixels.
    image_width: f32,
    image_height: f32,

    /// Current and target `ln(zoom)` for perceptually smooth exponential zooming.
    log_zoom: f32,
    target_log_zoom: f32,
    log_zoom_vel: f32,

    /// Current and target pan offset in screen pixels relative to viewport center.
    pan_x: f32,
    pan_y: f32,
    target_pan_x: f32,
    target_pan_y: f32,
    pan_vel_x: f32,
    pan_vel_y: f32,

    /// Active drag state for inertial pan tracking.
    dragging: bool,
    drag_vel_x: f32,
    drag_vel_y: f32,

    /// Zoom limits (`min_zoom` .. `max_zoom`).
    min_zoom: f32,
    max_zoom: f32,

    /// Angular natural frequency (`rad/s`) of the critically-damped spring.
    /// Higher values feel snappier (~22–28 rad/s feels crisp at 120–240 Hz).
    omega: f32,

    mode: ZoomMode,
    pan_mode: PanMode,
    /// Chrome safe-area insets `[top, bottom, left, right]` in physical pixels
    /// so Fit-to-Window never renders images behind top/bottom bars or filmstrip.
    content_insets: [f32; 4],
}

impl Default for SpringCamera {
    fn default() -> Self {
        Self::new(1.0, 1.0)
    }
}

impl SpringCamera {
    pub const DEFAULT_MIN_ZOOM: f32 = 0.02;
    pub const DEFAULT_MAX_ZOOM: f32 = 64.0;
    pub const DEFAULT_OMEGA: f32 = 24.0;
    const ZOOM_EPS: f32 = 1e-4;
    const PAN_EPS: f32 = 0.05;
    const VEL_EPS: f32 = 0.05;

    pub fn new(image_width: f32, image_height: f32) -> Self {
        Self {
            image_width: image_width.max(1.0),
            image_height: image_height.max(1.0),
            log_zoom: 0.0,
            target_log_zoom: 0.0,
            log_zoom_vel: 0.0,
            pan_x: 0.0,
            pan_y: 0.0,
            target_pan_x: 0.0,
            target_pan_y: 0.0,
            pan_vel_x: 0.0,
            pan_vel_y: 0.0,
            dragging: false,
            drag_vel_x: 0.0,
            drag_vel_y: 0.0,
            min_zoom: Self::DEFAULT_MIN_ZOOM,
            max_zoom: Self::DEFAULT_MAX_ZOOM,
            omega: Self::DEFAULT_OMEGA,
            mode: ZoomMode::Fit,
            pan_mode: PanMode::Fluid,
            content_insets: [0.0; 4],
        }
    }

    /// Updates safe-area chrome insets `[top, bottom, left, right]` in physical pixels.
    /// If currently in `ZoomMode::Fit`, smoothly re-fits to the new safe area.
    pub fn set_content_insets(&mut self, insets: [f32; 4], viewport: Viewport, snap: bool) {
        let changed = (0..4).any(|i| (self.content_insets[i] - insets[i]).abs() > 0.5);
        if !changed {
            return;
        }
        self.content_insets = insets;
        if self.mode == ZoomMode::Fit {
            self.fit_to_viewport(viewport, snap);
        } else {
            self.clamp_target_pan(viewport);
        }
    }

    #[inline]
    pub fn content_insets(&self) -> [f32; 4] {
        self.content_insets
    }

    #[inline]
    fn safe_size_and_offset(&self, viewport: Viewport) -> (f32, f32, f32, f32) {
        let [top, bottom, left, right] = self.content_insets;
        let safe_w = (viewport.width - left - right).max(1.0);
        let safe_h = (viewport.height - top - bottom).max(1.0);
        let off_x = (left - right) * 0.5;
        let off_y = (top - bottom) * 0.5;
        (safe_w, safe_h, off_x, off_y)
    }

    #[inline]
    pub fn pan_mode(&self) -> PanMode {
        self.pan_mode
    }

    /// Updates camera panning physics behavior (`Fluid`, `Stiff`, or `Free`) and re-clamps bounds.
    pub fn set_pan_mode(&mut self, pan_mode: PanMode, viewport: Viewport) {
        self.pan_mode = pan_mode;
        self.clamp_target_pan(viewport);
        if pan_mode == PanMode::Stiff {
            self.log_zoom = self.target_log_zoom;
            self.log_zoom_vel = 0.0;
            self.pan_x = self.target_pan_x;
            self.pan_y = self.target_pan_y;
            self.pan_vel_x = 0.0;
            self.pan_vel_y = 0.0;
        }
    }

    /// Sets image dimensions and optionally snaps immediately to `Fit` (used on Phase 0 open).
    pub fn set_image_size(&mut self, width: u32, height: u32, viewport: Viewport, snap: bool) {
        self.image_width = (width.max(1)) as f32;
        self.image_height = (height.max(1)) as f32;
        self.fit_to_viewport(viewport, snap);
    }

    /// Returns the source image dimensions `(width, height)`.
    #[inline]
    pub fn image_size(&self) -> (f32, f32) {
        (self.image_width, self.image_height)
    }

    /// Current effective zoom (`1.0` = 100%).
    #[inline]
    pub fn zoom(&self) -> f32 {
        self.log_zoom.exp()
    }

    /// Target zoom (`1.0` = 100%).
    #[inline]
    pub fn target_zoom(&self) -> f32 {
        self.target_log_zoom.exp()
    }

    /// Current zoom percentage (e.g. `100.0` for 1:1, `600.0` for pixel-grid threshold).
    #[inline]
    pub fn zoom_percent(&self) -> f32 {
        self.zoom() * 100.0
    }

    /// Current pan offset `(pan_x, pan_y)` in screen pixels from viewport center.
    #[inline]
    pub fn pan(&self) -> (f32, f32) {
        (self.pan_x, self.pan_y)
    }

    #[inline]
    pub fn mode(&self) -> ZoomMode {
        self.mode
    }

    /// Computes the exact fit zoom scale for the visible safe area of the viewport.
    /// Small images fit at 1:1 (`<= 1.0`) unless larger than the safe area.
    pub fn compute_fit_zoom(&self, viewport: Viewport) -> f32 {
        if !viewport.is_valid() {
            return 1.0;
        }
        let (safe_w, safe_h, _, _) = self.safe_size_and_offset(viewport);
        let sx = safe_w / self.image_width;
        let sy = safe_h / self.image_height;
        sx.min(sy).min(1.0).clamp(self.min_zoom, self.max_zoom)
    }

    /// Fits the image centered in the visible safe area of the viewport (never behind chrome bars).
    pub fn fit_to_viewport(&mut self, viewport: Viewport, snap: bool) {
        let fit = self.compute_fit_zoom(viewport);
        let (_, _, off_x, off_y) = self.safe_size_and_offset(viewport);
        self.target_log_zoom = fit.ln();
        self.target_pan_x = off_x;
        self.target_pan_y = off_y;
        self.mode = ZoomMode::Fit;

        if snap || self.pan_mode == PanMode::Stiff {
            self.log_zoom = self.target_log_zoom;
            self.log_zoom_vel = 0.0;
            self.pan_x = off_x;
            self.pan_y = off_y;
            self.pan_vel_x = 0.0;
            self.pan_vel_y = 0.0;
        }
    }

    /// Recomputes fit scale when the window resizes if currently in [`ZoomMode::Fit`],
    /// otherwise re-clamps pan bounds smoothly.
    pub fn on_viewport_resize(&mut self, viewport: Viewport, snap: bool) {
        if self.mode == ZoomMode::Fit {
            self.fit_to_viewport(viewport, snap);
        } else {
            self.clamp_target_pan(viewport);
        }
    }

    /// Toggles between `Fit` and `1:1` (`Space` shortcut), anchored at the given cursor position
    /// (or viewport center if `None`).
    pub fn toggle_fit_actual(&mut self, viewport: Viewport, anchor_screen: Option<[f32; 2]>) {
        let fit = self.compute_fit_zoom(viewport);
        let currently_near_actual =
            self.mode == ZoomMode::ActualSize || (self.target_zoom() - 1.0).abs() < 0.02;

        if currently_near_actual && (fit - 1.0).abs() > 0.02 {
            self.fit_to_viewport(viewport, false);
        } else {
            let anchor = anchor_screen.unwrap_or_else(|| viewport.center());
            self.zoom_to_at(1.0, anchor, viewport);
            self.mode = ZoomMode::ActualSize;
        }
    }

    /// Multiplies target zoom by `factor` (e.g. `1.18` on wheel up, `1.0 / 1.18` on wheel down)
    /// while keeping the image point under `cursor_screen` pinned at the exact same screen pixel.
    pub fn zoom_by_at(&mut self, factor: f32, cursor_screen: [f32; 2], viewport: Viewport) {
        if !factor.is_finite() || factor <= 0.0 {
            return;
        }
        let next_zoom = (self.target_zoom() * factor).clamp(self.min_zoom, self.max_zoom);
        self.zoom_to_at(next_zoom, cursor_screen, viewport);
    }

    /// Sets target zoom to `new_zoom` anchored at `cursor_screen`.
    pub fn zoom_to_at(&mut self, new_zoom: f32, cursor_screen: [f32; 2], viewport: Viewport) {
        let clamped_zoom = new_zoom.clamp(self.min_zoom, self.max_zoom);
        let old_target_zoom = self.target_zoom();
        if (clamped_zoom - old_target_zoom).abs() < 1e-6 {
            return;
        }

        let center = viewport.center();
        // Cursor vector relative to the target image center.
        let rel_x = cursor_screen[0] - (center[0] + self.target_pan_x);
        let rel_y = cursor_screen[1] - (center[1] + self.target_pan_y);

        let ratio = clamped_zoom / old_target_zoom;
        // Adjust target pan so the world pixel under cursor stays fixed.
        self.target_pan_x += rel_x * (1.0 - ratio);
        self.target_pan_y += rel_y * (1.0 - ratio);
        self.target_log_zoom = clamped_zoom.ln();
        self.mode = ZoomMode::Free;

        self.clamp_target_pan(viewport);
        if self.pan_mode == PanMode::Stiff {
            self.log_zoom = self.target_log_zoom;
            self.log_zoom_vel = 0.0;
            self.pan_x = self.target_pan_x;
            self.pan_y = self.target_pan_y;
            self.pan_vel_x = 0.0;
            self.pan_vel_y = 0.0;
        }
    }

    /// Begins an interactive mouse drag pan.
    pub fn begin_drag(&mut self) {
        self.dragging = true;
        self.drag_vel_x = 0.0;
        self.drag_vel_y = 0.0;
        self.pan_vel_x = 0.0;
        self.pan_vel_y = 0.0;
        // Align target to current so drag feels 1:1 with zero rubber-band lag.
        self.target_pan_x = self.pan_x;
        self.target_pan_y = self.pan_y;
    }

    /// Updates drag offset by `(dx, dy)` screen pixels over `dt_sec`.
    pub fn drag_by(&mut self, dx: f32, dy: f32, dt_sec: f32, viewport: Viewport) {
        let (_, _, off_x, off_y) = self.safe_size_and_offset(viewport);
        let (max_x, max_y) = self.pan_bounds(self.zoom(), viewport);
        if self.pan_mode == PanMode::Stiff {
            // Windows Photos-style: linear 1:1 tracking, impossible moves are strictly blocked.
            if max_x <= 0.5 && max_y <= 0.5 {
                self.pan_x = off_x;
                self.pan_y = off_y;
                self.target_pan_x = off_x;
                self.target_pan_y = off_y;
                return;
            }
            self.pan_x = (self.pan_x + dx).clamp(off_x - max_x, off_x + max_x);
            self.pan_y = (self.pan_y + dy).clamp(off_y - max_y, off_y + max_y);
            self.target_pan_x = self.pan_x;
            self.target_pan_y = self.pan_y;
            self.drag_vel_x = 0.0;
            self.drag_vel_y = 0.0;
            self.pan_vel_x = 0.0;
            self.pan_vel_y = 0.0;
            self.mode = ZoomMode::Free;
            return;
        }

        self.pan_x += dx;
        self.pan_y += dy;
        self.target_pan_x = self.pan_x;
        self.target_pan_y = self.pan_y;
        self.mode = ZoomMode::Free;

        let dt = dt_sec.clamp(1.0 / 480.0, 0.05);
        let inst_vx = dx / dt;
        let inst_vy = dy / dt;
        // Exponential moving average for smooth flick inertia release.
        let alpha = 0.35;
        self.drag_vel_x = self.drag_vel_x * (1.0 - alpha) + inst_vx * alpha;
        self.drag_vel_y = self.drag_vel_y * (1.0 - alpha) + inst_vy * alpha;

        // Softly clamp target while allowing slight rubber-band feel during drag.
        let slack = if self.pan_mode == PanMode::Free {
            48.0
        } else {
            80.0
        };
        self.pan_x = self
            .pan_x
            .clamp(off_x - max_x - slack, off_x + max_x + slack);
        self.pan_y = self
            .pan_y
            .clamp(off_y - max_y - slack, off_y + max_y + slack);
        self.target_pan_x = self.pan_x;
        self.target_pan_y = self.pan_y;
    }

    /// Ends mouse drag, injecting inertial flick momentum and clamping target inside viewport bounds.
    pub fn end_drag(&mut self, viewport: Viewport) {
        if !self.dragging {
            return;
        }
        self.dragging = false;

        if self.pan_mode == PanMode::Stiff {
            self.drag_vel_x = 0.0;
            self.drag_vel_y = 0.0;
            self.pan_vel_x = 0.0;
            self.pan_vel_y = 0.0;
            self.clamp_target_pan(viewport);
            self.pan_x = self.target_pan_x;
            self.pan_y = self.target_pan_y;
            return;
        }

        // Project inertial glide target based on release velocity (`tau = 0.14s`).
        let inertia_tau = 0.14;
        self.pan_vel_x = self.drag_vel_x.clamp(-6000.0, 6000.0);
        self.pan_vel_y = self.drag_vel_y.clamp(-6000.0, 6000.0);
        self.target_pan_x = self.pan_x + self.pan_vel_x * inertia_tau;
        self.target_pan_y = self.pan_y + self.pan_vel_y * inertia_tau;
        self.drag_vel_x = 0.0;
        self.drag_vel_y = 0.0;

        self.clamp_target_pan(viewport);
    }

    /// Applies an immediate pan delta (e.g., touchpad pan or keyboard arrow nudge when zoomed).
    pub fn pan_by(&mut self, dx: f32, dy: f32, viewport: Viewport) {
        self.target_pan_x += dx;
        self.target_pan_y += dy;
        self.mode = ZoomMode::Free;
        self.clamp_target_pan(viewport);
        if self.pan_mode == PanMode::Stiff {
            self.pan_x = self.target_pan_x;
            self.pan_y = self.target_pan_y;
            self.pan_vel_x = 0.0;
            self.pan_vel_y = 0.0;
        }
    }

    /// Maximum allowed pan distance `(max_x, max_y)` around the safe-area center.
    /// - `Fluid` / `Stiff`: centers the image (`0.0`) when smaller than the safe area along an axis.
    /// - `Free`: allows panning freely even when zoomed out, keeping at least a visible margin on screen.
    pub fn pan_bounds(&self, zoom: f32, viewport: Viewport) -> (f32, f32) {
        if !viewport.is_valid() {
            return (0.0, 0.0);
        }
        let (safe_w, safe_h, _, _) = self.safe_size_and_offset(viewport);
        let img_w = self.image_width * zoom;
        let img_h = self.image_height * zoom;
        if self.pan_mode == PanMode::Free {
            // Keep at least min(img * 0.25, 96px) of the image inside the safe area so it's never lost.
            let keep_x = (img_w * 0.25).min(96.0);
            let keep_y = (img_h * 0.25).min(96.0);
            let max_x = ((safe_w + img_w) * 0.5 - keep_x).max(0.0);
            let max_y = ((safe_h + img_h) * 0.5 - keep_y).max(0.0);
            return (max_x, max_y);
        }
        let max_x = ((img_w - safe_w) * 0.5).max(0.0);
        let max_y = ((img_h - safe_h) * 0.5).max(0.0);
        (max_x, max_y)
    }

    /// Clamps target pan within valid safe-area bounds for `target_zoom()`.
    pub fn clamp_target_pan(&mut self, viewport: Viewport) {
        let (_, _, off_x, off_y) = self.safe_size_and_offset(viewport);
        let (max_x, max_y) = self.pan_bounds(self.target_zoom(), viewport);
        self.target_pan_x = self.target_pan_x.clamp(off_x - max_x, off_x + max_x);
        self.target_pan_y = self.target_pan_y.clamp(off_y - max_y, off_y + max_y);
    }

    /// Advances the critically-damped springs by `dt_sec`.
    /// Returns `true` if the camera is still animating (caller should schedule next frame),
    /// or `false` once settled (caller can idle at 0% CPU/GPU).
    pub fn tick(&mut self, dt_sec: f32, viewport: Viewport) -> bool {
        if self.dragging {
            return true;
        }
        let dt = dt_sec.clamp(0.0, 0.05);
        if dt <= 0.0 {
            return !self.is_settled();
        }

        // Exact analytical critically-damped harmonic oscillator step.
        step_critically_damped(
            &mut self.log_zoom,
            &mut self.log_zoom_vel,
            self.target_log_zoom,
            self.omega,
            dt,
        );
        step_critically_damped(
            &mut self.pan_x,
            &mut self.pan_vel_x,
            self.target_pan_x,
            self.omega,
            dt,
        );
        step_critically_damped(
            &mut self.pan_y,
            &mut self.pan_vel_y,
            self.target_pan_y,
            self.omega,
            dt,
        );

        if self.is_settled() {
            self.log_zoom = self.target_log_zoom;
            self.log_zoom_vel = 0.0;
            self.pan_x = self.target_pan_x;
            self.pan_y = self.target_pan_y;
            self.pan_vel_x = 0.0;
            self.pan_vel_y = 0.0;
            // Ensure final resting state respects exact bounds.
            self.clamp_target_pan(viewport);
            self.pan_x = self.target_pan_x;
            self.pan_y = self.target_pan_y;
            false
        } else {
            true
        }
    }

    /// Returns `true` when both zoom and pan springs have converged to rest.
    #[inline]
    pub fn is_settled(&self) -> bool {
        !self.dragging
            && (self.log_zoom - self.target_log_zoom).abs() < Self::ZOOM_EPS
            && self.log_zoom_vel.abs() < Self::ZOOM_EPS
            && (self.pan_x - self.target_pan_x).abs() < Self::PAN_EPS
            && (self.pan_y - self.target_pan_y).abs() < Self::PAN_EPS
            && self.pan_vel_x.abs() < Self::VEL_EPS
            && self.pan_vel_y.abs() < Self::VEL_EPS
    }

    /// Computes the current screen-space quad transform for D3D11 rendering.
    pub fn transform(&self, viewport: Viewport) -> CameraTransform {
        let zoom = self.zoom();
        let center = viewport.center();
        CameraTransform {
            center_x: center[0] + self.pan_x,
            center_y: center[1] + self.pan_y,
            width: self.image_width * zoom,
            height: self.image_height * zoom,
            zoom,
        }
    }

    /// Maps a screen pixel position `(sx, sy)` into source image pixel coordinates `(ix, iy)`.
    pub fn screen_to_image(&self, screen_xy: [f32; 2], viewport: Viewport) -> [f32; 2] {
        let tf = self.transform(viewport);
        let tl = tf.top_left();
        [
            (screen_xy[0] - tl[0]) / tf.zoom,
            (screen_xy[1] - tl[1]) / tf.zoom,
        ]
    }

    /// Maps a source image pixel coordinate `(ix, iy)` into screen pixel coordinates `(sx, sy)`.
    pub fn image_to_screen(&self, image_xy: [f32; 2], viewport: Viewport) -> [f32; 2] {
        let tf = self.transform(viewport);
        let tl = tf.top_left();
        [tl[0] + image_xy[0] * tf.zoom, tl[1] + image_xy[1] * tf.zoom]
    }
}

/// Exact analytical step for a 1D critically-damped spring:
/// `x'' + 2*omega*x' + omega^2*(x - target) = 0`.
#[inline]
fn step_critically_damped(x: &mut f32, v: &mut f32, target: f32, omega: f32, dt: f32) {
    let offset = *x - target;
    let exp = (-omega * dt).exp();
    let c1 = offset;
    let c2 = *v + omega * offset;
    let new_offset = (c1 + c2 * dt) * exp;
    let new_vel = (c2 - omega * (c1 + c2 * dt)) * exp;
    *x = target + new_offset;
    *v = new_vel;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_and_actual_size_toggle_converges_cleanly() {
        let vp = Viewport::new(1920.0, 1080.0);
        let mut cam = SpringCamera::new(3840.0, 2160.0);
        cam.fit_to_viewport(vp, true);

        assert!((cam.zoom() - 0.5).abs() < 1e-4);
        assert!(cam.is_settled());

        // Space -> toggle to 1:1
        cam.toggle_fit_actual(vp, None);
        assert_eq!(cam.mode(), ZoomMode::ActualSize);
        assert!((cam.target_zoom() - 1.0).abs() < 1e-4);

        // Simulate 240 Hz ticks for 1 second -> must settle cleanly
        let mut active = true;
        for _ in 0..240 {
            active = cam.tick(1.0 / 240.0, vp);
        }
        assert!(!active);
        assert!(cam.is_settled());
        assert!((cam.zoom() - 1.0).abs() < 1e-3);

        // Space again -> back to Fit
        cam.toggle_fit_actual(vp, None);
        assert_eq!(cam.mode(), ZoomMode::Fit);
        assert!((cam.target_zoom() - 0.5).abs() < 1e-4);
    }

    #[test]
    fn cursor_anchored_zoom_pins_world_pixel() {
        let vp = Viewport::new(1000.0, 1000.0);
        let mut cam = SpringCamera::new(2000.0, 2000.0);
        cam.fit_to_viewport(vp, true);

        let cursor = [750.0, 300.0];
        let before_img = cam.screen_to_image(cursor, vp);

        cam.zoom_by_at(4.0, cursor, vp);
        for _ in 0..300 {
            cam.tick(1.0 / 240.0, vp);
        }
        assert!(cam.is_settled());

        let after_img = cam.screen_to_image(cursor, vp);
        assert!(
            (before_img[0] - after_img[0]).abs() < 0.25
                && (before_img[1] - after_img[1]).abs() < 0.25,
            "cursor world pixel drifted: before={before_img:?}, after={after_img:?}"
        );
    }

    #[test]
    fn inertial_pan_clamps_to_viewport_bounds() {
        let vp = Viewport::new(1000.0, 800.0);
        let mut cam = SpringCamera::new(2000.0, 1600.0);
        cam.zoom_to_at(1.0, vp.center(), vp);
        for _ in 0..240 {
            cam.tick(1.0 / 240.0, vp);
        }

        cam.begin_drag();
        for _ in 0..10 {
            cam.drag_by(120.0, -90.0, 1.0 / 120.0, vp);
        }
        cam.end_drag(vp);

        for _ in 0..360 {
            cam.tick(1.0 / 240.0, vp);
        }
        assert!(cam.is_settled());

        let (max_x, max_y) = cam.pan_bounds(1.0, vp);
        let (px, py) = cam.pan();
        assert!(px.abs() <= max_x + 0.1, "px={px} exceeded max_x={max_x}");
        assert!(py.abs() <= max_y + 0.1, "py={py} exceeded max_y={max_y}");
    }
}
