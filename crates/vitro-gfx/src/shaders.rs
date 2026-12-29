//! Embedded pre-compiled DXBC shader bytecode and 16-byte-aligned `#[repr(C)]`
//! constant buffer mirrors matching `shaders/*.hlsl` byte-for-byte.

use bytemuck::{Pod, Zeroable};

// ---------------------------------------------------------------------------
// Pre-compiled SM 5.0 DXBC Bytecode (embedded at build time; 0 ms runtime compile)
// ---------------------------------------------------------------------------

// Phase 0 — Core image quad
pub const IMAGE_QUAD_VS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/image_quad_vs.dxbc"));
pub const IMAGE_QUAD_PS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/image_quad_ps.dxbc"));

// Phase 1 — Dual-Kawase Frosted Glass HUD
pub const GLASS_KAWASE_VS: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/glass_kawase_vs.dxbc"));
pub const GLASS_PANEL_VS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/glass_panel_vs.dxbc"));
pub const GLASS_DOWNSAMPLE_PS: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/glass_downsample_ps.dxbc"));
pub const GLASS_UPSAMPLE_PS: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/glass_upsample_ps.dxbc"));
pub const GLASS_COMPOSITE_PS: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/glass_composite_ps.dxbc"));

// Phase 2 — Lazy Option 2 GPU Inspector & Compute Histogram
pub const IMAGE_QUAD_INSPECTOR_PS: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/image_quad_inspector_ps.dxbc"));
pub const HISTOGRAM_CLEAR_CS: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/histogram_clear_cs.dxbc"));
pub const HISTOGRAM_CS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/histogram_cs.dxbc"));

// ---------------------------------------------------------------------------
// HLSL Constants & Bitmasks
// ---------------------------------------------------------------------------

pub const FILTER_AUTO: u32 = 0;
pub const FILTER_BILINEAR: u32 = 1;
pub const FILTER_CATMULL_ROM: u32 = 2;
pub const FILTER_NEAREST: u32 = 3;

pub const IMAGE_FLAG_INPUT_LINEAR: u32 = 1 << 0;
pub const IMAGE_FLAG_OUTPUT_SCRGB: u32 = 1 << 1;
pub const IMAGE_FLAG_PIXEL_GRID_AUTO: u32 = 1 << 2;
pub const IMAGE_FLAG_PIXEL_GRID_FORCE: u32 = 1 << 3;
pub const IMAGE_FLAG_PREMULTIPLIED_IN: u32 = 1 << 4;

pub const INSPECTOR_FLAG_WRAP_SAMPLER: u32 = 1 << 0;
pub const INSPECTOR_FLAG_TILE_BORDERS: u32 = 1 << 1;
pub const INSPECTOR_FLAG_PIXEL_GRID: u32 = 1 << 2;

pub const GLASS_FLAG_OUTPUT_SCRGB: u32 = 1 << 0;

pub const HIST_FLAG_INPUT_LINEAR: u32 = 1 << 0;
pub const HIST_FLAG_LINEAR_BINS: u32 = 1 << 1;
pub const HIST_FLAG_IGNORE_TRANSPARENT: u32 = 1 << 2;
pub const HIST_FLAG_PREMULTIPLIED_IN: u32 = 1 << 3;

// ---------------------------------------------------------------------------
// Constant Buffer Mirrors (16-byte aligned; verified against DXBC reflection)
// ---------------------------------------------------------------------------

/// `shaders/image_quad.hlsl` — `cbuffer ImageQuadParams : register(b0)` (64 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct ImageQuadParams {
    pub viewport_size: [f32; 2],
    pub image_size: [f32; 2],
    pub pan_px: [f32; 2],
    pub zoom: f32,
    pub tile_scale: f32,
    pub filter_mode: u32,
    pub backdrop_mode: u32,
    pub flags: u32,
    pub checker_size_px: f32,
    pub pixel_grid_zoom: f32,
    pub max_mip: f32,
    pub _pad0: [f32; 2],
}

/// `shaders/image_quad.hlsl` — `cbuffer InspectorParams : register(b1)` (48 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct InspectorParams {
    pub channel_mode: u32,
    pub tonemap_mode: u32,
    pub exposure_ev: f32,
    pub gamma: f32,
    pub mip_level: f32,
    pub inspector_flags: u32,
    pub grid_opacity: f32,
    pub tile_border_alpha: f32,
    pub tile_border_color: [f32; 4],
}

/// `shaders/glass_kawase.hlsl` — `cbuffer KawaseParams : register(b0)` (16 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct KawaseParams {
    pub texel_size: [f32; 2],
    pub offset: f32,
    pub _pad: f32,
}

/// `shaders/glass_kawase.hlsl` — `cbuffer GlassCompositeParams : register(b1)` (128 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct GlassCompositeParams {
    pub viewport_size: [f32; 2],
    pub rect_min_px: [f32; 2],
    pub rect_size_px: [f32; 2],
    pub corner_radius_px: f32,
    pub border_width_px: f32,
    pub tint_color: [f32; 4],
    pub rim_top_color: [f32; 4],
    pub rim_bottom_color: [f32; 4],
    pub shadow_color: [f32; 4],
    pub shadow_offset_px: [f32; 2],
    pub shadow_radius_px: f32,
    pub vibrancy: f32,
    pub grain_strength: f32,
    pub opacity: f32,
    pub flags: u32,
    pub _pad: f32,
}

/// `shaders/histogram_cs.hlsl` — `cbuffer HistogramParams : register(b0)` (32 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct HistogramParams {
    pub mip_width: u32,
    pub mip_height: u32,
    pub mip_level: u32,
    pub stride: u32,
    pub exposure_ev: f32,
    pub gamma: f32,
    pub tonemap_mode: u32,
    pub flags: u32,
}

// Compile-time layout guards matching HLSL cbuffer byte sizes exactly.
const _: () = {
    assert!(std::mem::size_of::<ImageQuadParams>() == 64);
    assert!(std::mem::size_of::<InspectorParams>() == 48);
    assert!(std::mem::size_of::<KawaseParams>() == 16);
    assert!(std::mem::size_of::<GlassCompositeParams>() == 128);
    assert!(std::mem::size_of::<HistogramParams>() == 32);
};
