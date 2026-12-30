//! Option 2 Dev / Artist GPU Inspector state: channel swizzles, HDR EV/gamma,
//! tone mapping, mipmap scrubbing, 3x3 seamless tiling, >600% pixel grid,
//! live cursor pixel probe, and 256-bin GPU histogram data.

/// Channel isolation modes mapped to `PS_Image.hlsl` integer constants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[repr(u32)]
pub enum ChannelMode {
    #[default]
    Rgb = 0,
    Red = 1,
    Green = 2,
    Blue = 3,
    Alpha = 4,
    Luma = 5,
}

impl ChannelMode {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Rgb => "RGB",
            Self::Red => "R",
            Self::Green => "G",
            Self::Blue => "B",
            Self::Alpha => "A",
            Self::Luma => "Luma",
        }
    }
}

/// HDR / SDR tone-mapping operators matching `PS_Image.hlsl`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[repr(u32)]
pub enum ToneMapMode {
    /// Direct passthrough (ideal for scRGB HDR displays or unmodified SDR).
    #[default]
    Passthrough = 0,
    /// Hard linear clamp to `[0, 1]`.
    Clip = 1,
    /// Classic Reinhard global tone curve `x / (1 + x)`.
    Reinhard = 2,
    /// ACES Filmic studio tone curve.
    Aces = 3,
}

impl ToneMapMode {
    pub const fn next(self) -> Self {
        match self {
            Self::Passthrough => Self::Clip,
            Self::Clip => Self::Reinhard,
            Self::Reinhard => Self::Aces,
            Self::Aces => Self::Passthrough,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Passthrough => "Pass",
            Self::Clip => "Clip",
            Self::Reinhard => "Reinhard",
            Self::Aces => "ACES",
        }
    }
}

/// Live cursor pixel readout in both 8-bit sRGB and full floating-point (HDR > 1.0 capable).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PixelSample {
    pub x: u32,
    pub y: u32,
    pub rgba_u8: [u8; 4],
    pub rgba_f32: [f32; 4],
    pub is_hdr: bool,
}

impl PixelSample {
    /// Formats `#RRGGBBAA` uppercase hex string (used by `Shift+C` eyedropper copy).
    pub fn to_hex_rgba(&self) -> String {
        format!(
            "#{:02X}{:02X}{:02X}{:02X}",
            self.rgba_u8[0], self.rgba_u8[1], self.rgba_u8[2], self.rgba_u8[3]
        )
    }

    /// Formats `#RRGGBB` uppercase hex string.
    pub fn to_hex_rgb(&self) -> String {
        format!(
            "#{:02X}{:02X}{:02X}",
            self.rgba_u8[0], self.rgba_u8[1], self.rgba_u8[2]
        )
    }

    /// Formats normalized or HDR linear float readout (`"1.420, 0.850, 0.120, 1.000"`).
    pub fn to_float_string(&self) -> String {
        format!(
            "{:.3}, {:.3}, {:.3}, {:.3}",
            self.rgba_f32[0], self.rgba_f32[1], self.rgba_f32[2], self.rgba_f32[3]
        )
    }
}

/// 256-bin R/G/B/Luminance histogram produced by `CS_Histogram.hlsl`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistogramData {
    pub r: [u32; 256],
    pub g: [u32; 256],
    pub b: [u32; 256],
    pub luma: [u32; 256],
    pub total_pixels: u32,
    /// Highest bin count across R/G/B/Luma (excluding clipped extremes if desired) for curve normalization.
    pub max_bin: u32,
}

impl Default for HistogramData {
    fn default() -> Self {
        Self {
            r: [0; 256],
            g: [0; 256],
            b: [0; 256],
            luma: [0; 256],
            total_pixels: 0,
            max_bin: 1,
        }
    }
}

impl HistogramData {
    /// Parses the 1024-element `RWStructuredBuffer<uint>` output from `CS_Histogram.hlsl`
    /// laid out sequentially as `[R: 256][G: 256][B: 256][Luma: 256]`.
    pub fn from_gpu_buffer(raw: &[u32]) -> Option<Self> {
        if raw.len() < 1024 {
            return None;
        }
        let mut r = [0u32; 256];
        let mut g = [0u32; 256];
        let mut b = [0u32; 256];
        let mut luma = [0u32; 256];

        r.copy_from_slice(&raw[0..256]);
        g.copy_from_slice(&raw[256..512]);
        b.copy_from_slice(&raw[512..768]);
        luma.copy_from_slice(&raw[768..1024]);

        let total_pixels: u32 = luma.iter().copied().fold(0u32, u32::saturating_add);
        let max_bin = r
            .iter()
            .chain(g.iter())
            .chain(b.iter())
            .chain(luma.iter())
            .copied()
            .max()
            .unwrap_or(1)
            .max(1);

        Some(Self {
            r,
            g,
            b,
            luma,
            total_pixels,
            max_bin,
        })
    }

    /// Returns normalized `[0.0, 1.0]` height for a given channel bin.
    #[inline]
    pub fn normalized(&self, bin_value: u32) -> f32 {
        (bin_value as f32 / self.max_bin.max(1) as f32).clamp(0.0, 1.0)
    }
}

/// Complete state of Vitro's lazy-loaded Option 2 Dev / Artist GPU Inspector.
#[derive(Debug, Clone)]
pub struct InspectorState {
    /// Whether the right-hand frosted glass drawer is open.
    pub open: bool,
    /// Remains `false` throughout Phase 0/1 until the inspector is actually triggered.
    pub initialized: bool,
    /// Drawer slide animation progress (`0.0` hidden .. `1.0` fully visible).
    pub drawer_slide: f32,
    drawer_vel: f32,

    pub channel_mode: ChannelMode,
    pub tone_map: ToneMapMode,
    /// EV exposure compensation in stops (`-8.0` .. `+8.0`).
    pub ev_exposure: f32,
    /// Display gamma adjustment (`0.2` .. `3.0`, neutral `1.0`).
    pub gamma: f32,
    /// Active mip level (`0` = full resolution).
    pub mip_level: u32,
    /// Maximum available mip level (`mip_count - 1`).
    pub max_mip_level: u32,
    /// 3x3 seamless texture tiling preview (`T`).
    pub tiling_3x3: bool,
    /// Subtle hairlines delineating tile boundaries during 3x3 tiling.
    pub show_tile_seams: bool,
    /// `None` = automatic pixel grid at `>= 600%` zoom; `Some(bool)` = explicit override.
    pub force_pixel_grid: Option<bool>,
    /// Live cursor pixel readout.
    pub cursor_probe: Option<PixelSample>,
    /// Most recent 256-bin GPU histogram result.
    pub histogram: Option<HistogramData>,
    /// Vertical scroll offset inside the Inspector drawer when window height is compact.
    pub scroll_offset: f32,
}

impl Default for InspectorState {
    fn default() -> Self {
        Self::new()
    }
}

impl InspectorState {
    pub const MIN_EV: f32 = -8.0;
    pub const MAX_EV: f32 = 8.0;
    pub const MIN_GAMMA: f32 = 0.2;
    pub const MAX_GAMMA: f32 = 3.0;
    /// Zoom factor threshold (`6.0` = `600%`) where the pixel grid activates automatically.
    pub const AUTO_PIXEL_GRID_ZOOM: f32 = 6.0;
    pub const DRAWER_WIDTH_PX: f32 = 300.0;

    pub fn new() -> Self {
        Self {
            open: false,
            initialized: false,
            drawer_slide: 0.0,
            drawer_vel: 0.0,
            channel_mode: ChannelMode::Rgb,
            tone_map: ToneMapMode::Passthrough,
            ev_exposure: 0.0,
            gamma: 1.0,
            mip_level: 0,
            max_mip_level: 0,
            tiling_3x3: false,
            show_tile_seams: true,
            force_pixel_grid: None,
            cursor_probe: None,
            histogram: None,
            scroll_offset: 0.0,
        }
    }

    /// Opens the inspector drawer and marks Phase 2 lazy initialization as requested.
    pub fn open_drawer(&mut self) {
        self.open = true;
        self.initialized = true;
    }

    /// Closes the inspector drawer.
    pub fn close_drawer(&mut self) {
        self.open = false;
    }

    /// Toggles the inspector drawer (`I` / `Tab`).
    pub fn toggle_drawer(&mut self) -> bool {
        if self.open {
            self.close_drawer();
        } else {
            self.open_drawer();
        }
        self.open
    }

    /// Toggles a single channel (`R`, `G`, `B`, `A`, `Luma`); pressing the same channel
    /// again restores normal `RGB`. Automatically activates lazy Phase 2 shaders.
    pub fn toggle_channel(&mut self, mode: ChannelMode) -> ChannelMode {
        self.initialized = true;
        if self.channel_mode == mode {
            self.channel_mode = ChannelMode::Rgb;
        } else {
            self.channel_mode = mode;
        }
        self.channel_mode
    }

    /// Toggles 3x3 seamless tiling (`T`).
    pub fn toggle_tiling(&mut self) -> bool {
        self.initialized = true;
        self.tiling_3x3 = !self.tiling_3x3;
        self.tiling_3x3
    }

    /// Sets EV exposure clamped to `[-8.0, +8.0]`.
    pub fn set_ev(&mut self, ev: f32) {
        self.initialized = true;
        self.ev_exposure = ev.clamp(Self::MIN_EV, Self::MAX_EV);
    }

    pub fn adjust_ev(&mut self, delta: f32) {
        self.set_ev(self.ev_exposure + delta);
    }

    /// Sets gamma clamped to `[0.2, 3.0]`.
    pub fn set_gamma(&mut self, gamma: f32) {
        self.initialized = true;
        self.gamma = gamma.clamp(Self::MIN_GAMMA, Self::MAX_GAMMA);
    }

    pub fn adjust_gamma(&mut self, delta: f32) {
        self.set_gamma(self.gamma + delta);
    }

    /// Steps mip level up or down (`[` / `]`) clamped within `[0, max_mip_level]`.
    pub fn step_mip(&mut self, delta: i32) -> u32 {
        self.initialized = true;
        let next = (self.mip_level as i64 + delta as i64).clamp(0, self.max_mip_level as i64);
        self.mip_level = next as u32;
        self.mip_level
    }

    /// Updates available mip range when a new image loads.
    pub fn configure_for_image(&mut self, mip_count: u32, is_hdr: bool, monitor_is_hdr: bool) {
        self.max_mip_level = mip_count.saturating_sub(1);
        self.mip_level = 0;
        self.cursor_probe = None;
        self.histogram = None;
        // Default HDR files on SDR monitors to ACES Filmic so highlights aren't blown out.
        if is_hdr && !monitor_is_hdr && self.tone_map == ToneMapMode::Passthrough {
            self.tone_map = ToneMapMode::Aces;
        } else if !is_hdr && self.tone_map != ToneMapMode::Passthrough {
            self.tone_map = ToneMapMode::Passthrough;
        }
    }

    pub fn cycle_tone_map(&mut self) -> ToneMapMode {
        self.initialized = true;
        self.tone_map = self.tone_map.next();
        self.tone_map
    }

    /// Resets EV, gamma, channel swizzle, mip level, and tiling back to neutral defaults.
    pub fn reset_adjustments(&mut self) {
        self.channel_mode = ChannelMode::Rgb;
        self.ev_exposure = 0.0;
        self.gamma = 1.0;
        self.mip_level = 0;
        self.tiling_3x3 = false;
        self.force_pixel_grid = None;
    }

    /// Returns `true` when the shader should render crisp nearest-neighbor texels with 1px grid lines.
    #[inline]
    pub fn effective_pixel_grid(&self, current_zoom: f32) -> bool {
        self.force_pixel_grid
            .unwrap_or(current_zoom >= Self::AUTO_PIXEL_GRID_ZOOM)
    }

    /// Returns `true` if any Option 2 GPU inspector shader feature is active (selecting `PSMainInspector`).
    #[inline]
    pub fn needs_inspector_shader(&self, is_hdr_image: bool) -> bool {
        self.channel_mode != ChannelMode::Rgb
            || self.ev_exposure.abs() > 1e-4
            || (self.gamma - 1.0).abs() > 1e-4
            || self.mip_level > 0
            || self.tiling_3x3
            || self.tone_map != ToneMapMode::Passthrough
            || is_hdr_image
    }

    /// Advances the drawer slide spring animation. Returns `true` while still moving.
    pub fn tick(&mut self, dt_sec: f32) -> bool {
        let target = if self.open { 1.0 } else { 0.0 };
        let dt = dt_sec.clamp(0.0, 0.05);
        if (self.drawer_slide - target).abs() < 1e-3 && self.drawer_vel.abs() < 1e-3 {
            self.drawer_slide = target;
            self.drawer_vel = 0.0;
            return false;
        }
        let omega = 22.0_f32;
        let offset = self.drawer_slide - target;
        let exp = (-omega * dt).exp();
        let c2 = self.drawer_vel + omega * offset;
        self.drawer_slide = (target + (offset + c2 * dt) * exp).clamp(0.0, 1.0);
        self.drawer_vel = (c2 - omega * (offset + c2 * dt)) * exp;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_toggle_and_pixel_grid_threshold() {
        let mut insp = InspectorState::new();
        assert!(!insp.initialized);
        assert!(!insp.effective_pixel_grid(5.99));
        assert!(insp.effective_pixel_grid(6.0));

        assert_eq!(insp.toggle_channel(ChannelMode::Red), ChannelMode::Red);
        assert!(insp.initialized);
        assert!(insp.needs_inspector_shader(false));
        assert_eq!(insp.toggle_channel(ChannelMode::Red), ChannelMode::Rgb);
        assert!(!insp.needs_inspector_shader(false));
    }

    #[test]
    fn ev_gamma_and_mip_clamping() {
        let mut insp = InspectorState::new();
        insp.configure_for_image(6, true, false);
        assert_eq!(insp.max_mip_level, 5);
        assert_eq!(insp.tone_map, ToneMapMode::Aces);

        insp.adjust_ev(20.0);
        assert_eq!(insp.ev_exposure, InspectorState::MAX_EV);
        insp.adjust_ev(-40.0);
        assert_eq!(insp.ev_exposure, InspectorState::MIN_EV);

        insp.set_gamma(0.01);
        assert_eq!(insp.gamma, InspectorState::MIN_GAMMA);
        insp.set_gamma(10.0);
        assert_eq!(insp.gamma, InspectorState::MAX_GAMMA);

        assert_eq!(insp.step_mip(10), 5);
        assert_eq!(insp.step_mip(-20), 0);
    }

    #[test]
    fn histogram_from_gpu_buffer_parses_1024_bins() {
        let mut raw = vec![0u32; 1024];
        raw[10] = 50; // R
        raw[256 + 20] = 100; // G
        raw[512 + 30] = 25; // B
        raw[768 + 128] = 200; // Luma

        let hist = HistogramData::from_gpu_buffer(&raw).expect("valid buffer");
        assert_eq!(hist.r[10], 50);
        assert_eq!(hist.g[20], 100);
        assert_eq!(hist.b[30], 25);
        assert_eq!(hist.luma[128], 200);
        assert_eq!(hist.total_pixels, 200);
        assert_eq!(hist.max_bin, 200);
        assert!((hist.normalized(100) - 0.5).abs() < 1e-6);
    }
}
