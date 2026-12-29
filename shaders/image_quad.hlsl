// ============================================================================
// Vitro — Primary Image Quad & Option 2 GPU Inspector Shader (SM 5.0 / D3D11)
// ============================================================================
// Entry points:
//   VSMain          (vs_5_0) — Zero-VB 4-vertex TRIANGLESTRIP positioned quad
//   PSMain          (ps_5_0) — Phase 0 fast-path image display (tiny footprint)
//   PSMainInspector (ps_5_0) — Phase 2 lazy Option 2 GPU Dev/Artist Inspector
//
// Pipeline contract:
//   - Topology: D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP, Draw(4, 0), no VB/IL.
//   - Output:   Premultiplied RGBA suitable for DirectComposition
//               (DXGI_ALPHA_MODE_PREMULTIPLIED) on B8G8R8A8_UNORM (sRGB display)
//               or R16G16B16A16_FLOAT (linear scRGB when IMAGE_FLAG_OUTPUT_SCRGB).
//
// Register map:
//   b0 : ImageQuadParams  (64 bytes, VS + PSMain + PSMainInspector)
//   b1 : InspectorParams  (48 bytes, PSMainInspector only)
//   t0 : Texture2D<float4> g_image
//   s0 : SamplerState g_sampler_linear_clamp  (Linear, Clamp)
//   s1 : SamplerState g_sampler_point_clamp   (Point,  Clamp)
//   s2 : SamplerState g_sampler_linear_wrap   (Linear, Wrap — PSMainInspector)
//   s3 : SamplerState g_sampler_point_wrap    (Point,  Wrap — PSMainInspector)
// ============================================================================

// Filter modes (u_filter_mode)
static const uint FILTER_AUTO        = 0u;
static const uint FILTER_BILINEAR    = 1u;
static const uint FILTER_CATMULL_ROM = 2u;
static const uint FILTER_NEAREST     = 3u;

// Alpha backdrop modes (u_backdrop_mode)
static const uint BACKDROP_TRANSPARENT  = 0u; // Premultiplied over Win11 Acrylic/Mica
static const uint BACKDROP_CHECKERBOARD = 1u; // Crisp screen-space dark checkerboard
static const uint BACKDROP_SOLID_DARK   = 2u; // Solid matte dark (#121216)
static const uint BACKDROP_SOLID_LIGHT  = 3u; // Solid matte light (#EBEBF0)

// Image flags (u_flags)
static const uint IMAGE_FLAG_INPUT_LINEAR     = 1u << 0; // SRV returns linear RGB (HDR/EXR/BC6H/_SRGB)
static const uint IMAGE_FLAG_OUTPUT_SCRGB     = 1u << 1; // RT is linear scRGB R16G16B16A16_FLOAT
static const uint IMAGE_FLAG_PIXEL_GRID_AUTO  = 1u << 2; // Auto nearest + 1px grid at >= u_pixel_grid_zoom
static const uint IMAGE_FLAG_PIXEL_GRID_FORCE = 1u << 3; // Force 1px pixel grid (fades below 3.5x)
static const uint IMAGE_FLAG_PREMULTIPLIED_IN = 1u << 4; // Input texture is already premultiplied alpha

// Inspector channel isolation modes (u_channel_mode)
static const uint CHANNEL_RGB  = 0u;
static const uint CHANNEL_R    = 1u;
static const uint CHANNEL_G    = 2u;
static const uint CHANNEL_B    = 3u;
static const uint CHANNEL_A    = 4u;
static const uint CHANNEL_LUMA = 5u;

// Inspector HDR tone-mapping modes (u_tonemap_mode)
static const uint TONEMAP_PASSTHROUGH = 0u; // Passthrough / scRGB (no rolloff compression)
static const uint TONEMAP_CLIP        = 1u; // Hard [0, 1] clamp before sRGB encode
static const uint TONEMAP_REINHARD    = 2u; // Simple Reinhard: x / (1 + x)
static const uint TONEMAP_ACES        = 3u; // Narkowicz ACES Filmic approximation

// Inspector flags (u_inspector_flags)
static const uint INSPECTOR_FLAG_WRAP_SAMPLER = 1u << 0; // Use WRAP samplers (s2/s3) for 3x3 tiling
static const uint INSPECTOR_FLAG_TILE_BORDERS = 1u << 1; // Draw subtle center-tile boundary hairlines
static const uint INSPECTOR_FLAG_PIXEL_GRID   = 1u << 2; // Force pixel grid (alias for inspector UI)

// ----------------------------------------------------------------------------
// Constant Buffers (16-byte aligned; mirror directly with Rust #[repr(C)])
// ----------------------------------------------------------------------------

// Rust #[repr(C)] struct ImageQuadParams { ... } // 64 bytes
cbuffer ImageQuadParams : register(b0)
{
    float2 u_viewport_size;     // offset  0: Render target dimensions in physical px (w, h)
    float2 u_image_size;        // offset  8: Mip-0 texture dimensions in texels (w, h)

    float2 u_pan_px;            // offset 16: Image center offset from viewport center in px
    float  u_zoom;              // offset 24: Screen px per mip-0 texel (1.0 = 100%, 6.0 = 600%)
    float  u_tile_scale;        // offset 28: UV span multiplier (1.0 normal, 3.0 for 3x3 tiling)

    uint   u_filter_mode;       // offset 32: FILTER_*
    uint   u_backdrop_mode;     // offset 36: BACKDROP_*
    uint   u_flags;             // offset 40: IMAGE_FLAG_* bitmask
    float  u_checker_size_px;   // offset 44: Checkerboard cell size in physical px (default 12.0 * dpi)

    float  u_pixel_grid_zoom;   // offset 48: Auto pixel-grid zoom threshold (default 6.0)
    float  u_max_mip;           // offset 52: Texture (mip_levels - 1), 0.0 for single-mip
    float2 _pad0;               // offset 56: Padding to 64 bytes
};

// Rust #[repr(C)] struct InspectorParams { ... } // 48 bytes
cbuffer InspectorParams : register(b1)
{
    uint   u_channel_mode;      // offset  0: CHANNEL_*
    uint   u_tonemap_mode;      // offset  4: TONEMAP_*
    float  u_exposure_ev;       // offset  8: EV exposure stops (-8.0 .. +8.0, default 0.0)
    float  u_gamma;             // offset 12: Display gamma (0.2 .. 3.0, default 1.0)

    float  u_mip_level;         // offset 16: Explicit mip LOD (>= 0.0) or < 0.0 for auto
    uint   u_inspector_flags;   // offset 20: INSPECTOR_FLAG_* bitmask
    float  u_grid_opacity;      // offset 24: Pixel-grid line opacity (default 0.30)
    float  u_tile_border_alpha; // offset 28: 3x3 center-tile hairline alpha (default 0.55)

    float4 u_tile_border_color; // offset 32: RGB color of 3x3 tile border hairline (w unused)
};

// ----------------------------------------------------------------------------
// Resources & Samplers
// ----------------------------------------------------------------------------
Texture2D<float4> g_image                : register(t0);
SamplerState      g_sampler_linear_clamp : register(s0);
SamplerState      g_sampler_point_clamp  : register(s1);
SamplerState      g_sampler_linear_wrap  : register(s2);
SamplerState      g_sampler_point_wrap   : register(s3);

struct VSOut
{
    float4 pos : SV_Position;
    float2 uv  : TEXCOORD0;
};

// ----------------------------------------------------------------------------
// Vertex Shader — Zero-Vertex-Buffer Positioned Image Quad (TRIANGLESTRIP)
// ----------------------------------------------------------------------------
VSOut VSMain(uint vertex_id : SV_VertexID)
{
    // Strip corners: 0=(0,0) TL, 1=(1,0) TR, 2=(0,1) BL, 3=(1,1) BR (CW winding)
    float2 corner = float2((vertex_id & 1u) ? 1.0 : 0.0, (vertex_id & 2u) ? 1.0 : 0.0);
    float  tile_scale = max(u_tile_scale, 1.0);
    float2 centered   = corner - 0.5;

    float2 vp_safe   = max(u_viewport_size, float2(1.0, 1.0));
    float2 center_px = 0.5 * vp_safe + u_pan_px;
    float2 quad_px   = u_image_size * max(u_zoom, 1e-5) * tile_scale;
    float2 pos_px    = center_px + centered * quad_px;

    float2 ndc;
    ndc.x = (pos_px.x / vp_safe.x) * 2.0 - 1.0;
    ndc.y = 1.0 - (pos_px.y / vp_safe.y) * 2.0;

    VSOut o;
    o.pos = float4(ndc, 0.0, 1.0);
    // Center tile stays locked to [0, 1]; 3x3 tiling expands UV smoothly to [-1, 2]
    o.uv  = 0.5 + centered * tile_scale;
    return o;
}

// ----------------------------------------------------------------------------
// Color Space & Tone-Mapping Helpers
// ----------------------------------------------------------------------------
float SanitizeHDRChannel(float v)
{
    uint  bits = asuint(v);
    float res  = max(v, 0.0);
    if ((bits & 0x7F800000u) == 0x7F800000u)
    {
        bool is_nan = (bits & 0x007FFFFFu) != 0u;
        bool is_neg = (bits & 0x80000000u) != 0u;
        res = (is_nan || is_neg) ? 0.0 : 65504.0;
    }
    return res;
}

float3 SanitizeHDR(float3 rgb)
{
    return float3(
        SanitizeHDRChannel(rgb.r),
        SanitizeHDRChannel(rgb.g),
        SanitizeHDRChannel(rgb.b));
}

float3 SRGBToLinear(float3 srgb)
{
    float3 c  = max(srgb, 0.0);
    float3 lo = c / 12.92;
    float3 hi = pow(abs(max((c + 0.055) / 1.055, 0.0)), 2.4);
    return (c <= 0.04045) ? lo : hi;
}

float3 LinearToSRGB(float3 lin)
{
    float3 c  = max(lin, 0.0);
    float3 lo = c * 12.92;
    float3 hi = 1.055 * pow(abs(max(c, 0.0)), 1.0 / 2.4) - 0.055;
    return (c <= 0.0031308) ? lo : hi;
}

float Rec709Luma(float3 rgb)
{
    return dot(rgb, float3(0.2126, 0.7152, 0.0722));
}

float3 ToneMapReinhard(float3 x)
{
    float3 c = max(x, 0.0);
    return c / (1.0 + c);
}

float3 ToneMapACES(float3 x)
{
    float3 c = max(x, 0.0);
    const float a = 2.51;
    const float b = 0.03;
    const float k = 2.43;
    const float d = 0.59;
    const float e = 0.14;
    return saturate((c * (a * c + b)) / (c * (k * c + d) + e));
}

// ----------------------------------------------------------------------------
// Sampling Helpers (Clamp & Optional Wrap)
// ----------------------------------------------------------------------------
float4 SampleLinearClamp(float2 uv, float lod)
{
    return g_image.SampleLevel(g_sampler_linear_clamp, uv, lod);
}

float4 SamplePointClamp(float2 uv, float lod)
{
    return g_image.SampleLevel(g_sampler_point_clamp, uv, lod);
}

float4 SampleLinearWrap(float2 uv, float lod)
{
    return g_image.SampleLevel(g_sampler_linear_wrap, uv, lod);
}

float4 SamplePointWrap(float2 uv, float lod)
{
    return g_image.SampleLevel(g_sampler_point_wrap, uv, lod);
}

// Exact 4x4 Catmull-Rom bicubic using 9 hardware bilinear taps (TheRealMJP method)
float4 SampleCatmullRomClamp(float2 uv, float2 tex_size, float lod)
{
    float2 inv_size   = 1.0 / max(tex_size, float2(1.0, 1.0));
    float2 sample_pos = uv * tex_size;
    float2 tex_pos1   = floor(sample_pos - 0.5) + 0.5;
    float2 f          = sample_pos - tex_pos1;

    float2 w0  = f * (-0.5 + f * (1.0 - 0.5 * f));
    float2 w1  = 1.0 + f * f * (-2.5 + 1.5 * f);
    float2 w2  = f * (0.5 + f * (2.0 - 1.5 * f));
    float2 w3  = f * f * (-0.5 + 0.5 * f);

    float2 w12      = w1 + w2;
    float2 offset12 = w2 / max(w12, float2(1e-5, 1e-5));

    float2 t0  = (tex_pos1 - 1.0) * inv_size;
    float2 t12 = (tex_pos1 + offset12) * inv_size;
    float2 t3  = (tex_pos1 + 2.0) * inv_size;

    float4 result = float4(0.0, 0.0, 0.0, 0.0);
    result += SampleLinearClamp(float2(t0.x,  t0.y),  lod) * (w0.x  * w0.y);
    result += SampleLinearClamp(float2(t12.x, t0.y),  lod) * (w12.x * w0.y);
    result += SampleLinearClamp(float2(t3.x,  t0.y),  lod) * (w3.x  * w0.y);

    result += SampleLinearClamp(float2(t0.x,  t12.y), lod) * (w0.x  * w12.y);
    result += SampleLinearClamp(float2(t12.x, t12.y), lod) * (w12.x * w12.y);
    result += SampleLinearClamp(float2(t3.x,  t12.y), lod) * (w3.x  * w12.y);

    result += SampleLinearClamp(float2(t0.x,  t3.y),  lod) * (w0.x  * w3.y);
    result += SampleLinearClamp(float2(t12.x, t3.y),  lod) * (w12.x * w3.y);
    result += SampleLinearClamp(float2(t3.x,  t3.y),  lod) * (w3.x  * w3.y);

    result.rgb = max(result.rgb, 0.0);
    result.a   = saturate(result.a);
    return result;
}

float4 SampleCatmullRomWrap(float2 uv, float2 tex_size, float lod)
{
    float2 inv_size   = 1.0 / max(tex_size, float2(1.0, 1.0));
    float2 sample_pos = uv * tex_size;
    float2 tex_pos1   = floor(sample_pos - 0.5) + 0.5;
    float2 f          = sample_pos - tex_pos1;

    float2 w0  = f * (-0.5 + f * (1.0 - 0.5 * f));
    float2 w1  = 1.0 + f * f * (-2.5 + 1.5 * f);
    float2 w2  = f * (0.5 + f * (2.0 - 1.5 * f));
    float2 w3  = f * f * (-0.5 + 0.5 * f);

    float2 w12      = w1 + w2;
    float2 offset12 = w2 / max(w12, float2(1e-5, 1e-5));

    float2 t0  = (tex_pos1 - 1.0) * inv_size;
    float2 t12 = (tex_pos1 + offset12) * inv_size;
    float2 t3  = (tex_pos1 + 2.0) * inv_size;

    float4 result = float4(0.0, 0.0, 0.0, 0.0);
    result += SampleLinearWrap(float2(t0.x,  t0.y),  lod) * (w0.x  * w0.y);
    result += SampleLinearWrap(float2(t12.x, t0.y),  lod) * (w12.x * w0.y);
    result += SampleLinearWrap(float2(t3.x,  t0.y),  lod) * (w3.x  * w0.y);

    result += SampleLinearWrap(float2(t0.x,  t12.y), lod) * (w0.x  * w12.y);
    result += SampleLinearWrap(float2(t12.x, t12.y), lod) * (w12.x * w12.y);
    result += SampleLinearWrap(float2(t3.x,  t12.y), lod) * (w3.x  * w12.y);

    result += SampleLinearWrap(float2(t0.x,  t3.y),  lod) * (w0.x  * w3.y);
    result += SampleLinearWrap(float2(t12.x, t3.y),  lod) * (w12.x * w3.y);
    result += SampleLinearWrap(float2(t3.x,  t3.y),  lod) * (w3.x  * w3.y);

    result.rgb = max(result.rgb, 0.0);
    result.a   = saturate(result.a);
    return result;
}

// 4x4 weighted supersample downscaler for crisp alias-free minification of single-mip images
float4 SampleDownscale4x4Clamp(float2 uv, float2 screen_px_per_texel, float2 tex_size, float lod)
{
    float2 uv_footprint = 1.0 / max(screen_px_per_texel * tex_size, float2(1.0, 1.0));
    static const float offs[4] = { -0.375, -0.125, 0.125, 0.375 };
    static const float wts[4]  = {  0.18,   0.32,  0.32,  0.18  };

    float4 acc = float4(0.0, 0.0, 0.0, 0.0);
    [unroll]
    for (int y = 0; y < 4; ++y)
    {
        [unroll]
        for (int x = 0; x < 4; ++x)
        {
            float2 tap_uv = uv + float2(offs[x], offs[y]) * uv_footprint;
            acc += SampleLinearClamp(tap_uv, lod) * (wts[x] * wts[y]);
        }
    }
    return acc;
}

float4 SampleDownscale4x4Wrap(float2 uv, float2 screen_px_per_texel, float2 tex_size, float lod)
{
    float2 uv_footprint = 1.0 / max(screen_px_per_texel * tex_size, float2(1.0, 1.0));
    static const float offs[4] = { -0.375, -0.125, 0.125, 0.375 };
    static const float wts[4]  = {  0.18,   0.32,  0.32,  0.18  };

    float4 acc = float4(0.0, 0.0, 0.0, 0.0);
    [unroll]
    for (int y = 0; y < 4; ++y)
    {
        [unroll]
        for (int x = 0; x < 4; ++x)
        {
            float2 tap_uv = uv + float2(offs[x], offs[y]) * uv_footprint;
            acc += SampleLinearWrap(tap_uv, lod) * (wts[x] * wts[y]);
        }
    }
    return acc;
}

// ----------------------------------------------------------------------------
// Anti-Aliased 1px Pixel Grid & Alpha Backdrop Compositing
// ----------------------------------------------------------------------------
float3 ApplyPixelGrid(
    float3 rgb,
    float2 uv,
    float2 mip_size,
    float2 screen_px_per_texel,
    float  grid_fade,
    float  grid_opacity,
    bool   is_output_scrgb)
{
    float3 res = rgb;
    if (grid_fade > 1e-4)
    {
        float2 texel_coord = uv * mip_size;
        float2 dist_texels = abs(frac(texel_coord + 0.5) - 0.5);
        float2 dist_px     = dist_texels * screen_px_per_texel;

        float2 line_xy   = 1.0 - smoothstep(0.0, 1.0, dist_px);
        float  grid_mask = max(line_xy.x, line_xy.y);

        // Adaptive contrast so the 1px grid remains legible on both dark & bright texels
        float  luma       = Rec709Luma(is_output_scrgb ? LinearToSRGB(saturate(rgb)) : saturate(rgb));
        float3 grid_srgb  = lerp(float3(0.84, 0.87, 0.92), float3(0.10, 0.11, 0.14), smoothstep(0.35, 0.65, luma));
        float3 grid_color = is_output_scrgb ? SRGBToLinear(grid_srgb) : grid_srgb;

        res = lerp(rgb, grid_color, grid_mask * grid_fade * grid_opacity);
    }
    return res;
}

float4 CompositeBackdrop(
    float3 rgb,
    float  alpha,
    float2 pos_px,
    uint   backdrop_mode,
    bool   premultiplied_in,
    bool   is_output_scrgb)
{
    float  a = saturate(alpha);
    float4 res;

    if (backdrop_mode == BACKDROP_TRANSPARENT)
    {
        res = premultiplied_in ? float4(rgb, a) : float4(rgb * a, a);
    }
    else
    {
        float3 bg_srgb;
        if (backdrop_mode == BACKDROP_CHECKERBOARD)
        {
            float cell_px = max(u_checker_size_px, 2.0);
            uint2 cell    = uint2(floor(pos_px / cell_px));
            bool  odd     = (((cell.x ^ cell.y) & 1u) != 0u);
            bg_srgb       = odd ? float3(0.220, 0.220, 0.251) : float3(0.157, 0.157, 0.180);
        }
        else if (backdrop_mode == BACKDROP_SOLID_DARK)
        {
            bg_srgb = float3(0.071, 0.071, 0.086); // #121216
        }
        else
        {
            bg_srgb = float3(0.922, 0.922, 0.941); // #EBEBF0
        }

        float3 bg      = is_output_scrgb ? SRGBToLinear(bg_srgb) : bg_srgb;
        float3 out_rgb = premultiplied_in ? (rgb + bg * (1.0 - a)) : lerp(bg, rgb, a);
        res = float4(out_rgb, 1.0);
    }

    return res;
}

// ----------------------------------------------------------------------------
// Phase 0 Pixel Shader — Tiny, Zero-Inspector-Overhead Fast Path
// ----------------------------------------------------------------------------
float4 PSMain(VSOut input) : SV_Target
{
    const bool input_linear     = (u_flags & IMAGE_FLAG_INPUT_LINEAR)     != 0u;
    const bool output_scrgb     = (u_flags & IMAGE_FLAG_OUTPUT_SCRGB)     != 0u;
    const bool auto_grid        = (u_flags & IMAGE_FLAG_PIXEL_GRID_AUTO)  != 0u;
    const bool force_grid       = (u_flags & IMAGE_FLAG_PIXEL_GRID_FORCE) != 0u;
    const bool premultiplied_in = (u_flags & IMAGE_FLAG_PREMULTIPLIED_IN) != 0u;

    const float grid_threshold = (u_pixel_grid_zoom > 0.0) ? u_pixel_grid_zoom : 6.0;
    const float auto_lod       = (u_max_mip > 0.0)
        ? clamp(log2(max(1.0 / max(u_zoom, 1e-5), 1.0)), 0.0, u_max_mip)
        : 0.0;

    const float  mip_scale           = exp2(floor(auto_lod));
    const float2 mip_size            = max(floor(u_image_size / mip_scale), float2(1.0, 1.0));
    const float2 screen_px_per_texel = (u_image_size * max(u_zoom, 1e-5)) / mip_size;
    const float  min_eff_zoom        = min(screen_px_per_texel.x, screen_px_per_texel.y);

    // Select sampling filter
    float4 texel;
    if (u_filter_mode == FILTER_NEAREST || (u_filter_mode == FILTER_AUTO && auto_grid && min_eff_zoom >= grid_threshold))
    {
        texel = SamplePointClamp(input.uv, auto_lod);
    }
    else if (u_filter_mode == FILTER_BILINEAR)
    {
        texel = SampleLinearClamp(input.uv, auto_lod);
    }
    else if (u_filter_mode == FILTER_AUTO && u_max_mip < 0.5 && min_eff_zoom < 0.5)
    {
        texel = SampleDownscale4x4Clamp(input.uv, screen_px_per_texel, mip_size, 0.0);
    }
    else
    {
        texel = SampleCatmullRomClamp(input.uv, mip_size, auto_lod);
    }

    // Minimal display color-space matching
    float3 rgb = texel.rgb;
    if (input_linear && !output_scrgb)
    {
        rgb = LinearToSRGB(saturate(rgb));
    }
    else if (!input_linear && output_scrgb)
    {
        rgb = SRGBToLinear(rgb);
    }

    // Composite alpha backdrop first so the pixel grid renders cleanly over checker/solid
    float4 out_col = CompositeBackdrop(rgb, texel.a, input.pos.xy, u_backdrop_mode, premultiplied_in, output_scrgb);

    // Automatic or forced anti-aliased 1px pixel grid
    float grid_fade = 0.0;
    if (force_grid)
    {
        grid_fade = smoothstep(2.5, 3.5, min_eff_zoom);
    }
    else if (auto_grid)
    {
        grid_fade = smoothstep(grid_threshold - 0.5, grid_threshold, min_eff_zoom);
    }

    if (grid_fade > 1e-4)
    {
        // On transparent pixels, keep premultiplied invariant (grid appears where alpha > 0,
        // or subtly marks empty texel boundaries at grid alpha)
        if (u_backdrop_mode == BACKDROP_TRANSPARENT && out_col.a < 1.0)
        {
            float3 straight = (out_col.a > 1e-4) ? (out_col.rgb / out_col.a) : float3(0.0, 0.0, 0.0);
            float3 gridded  = ApplyPixelGrid(straight, input.uv, mip_size, screen_px_per_texel, grid_fade, 0.28, output_scrgb);
            out_col.rgb = gridded * out_col.a;
        }
        else
        {
            out_col.rgb = ApplyPixelGrid(out_col.rgb, input.uv, mip_size, screen_px_per_texel, grid_fade, 0.28, output_scrgb);
        }
    }

    return out_col;
}

// ----------------------------------------------------------------------------
// Phase 2 Pixel Shader — Lazy Option 2 GPU Dev / Artist Inspector
// ----------------------------------------------------------------------------
float4 PSMainInspector(VSOut input) : SV_Target
{
    const bool input_linear     = (u_flags & IMAGE_FLAG_INPUT_LINEAR)     != 0u;
    const bool output_scrgb     = (u_flags & IMAGE_FLAG_OUTPUT_SCRGB)     != 0u;
    const bool auto_grid        = (u_flags & IMAGE_FLAG_PIXEL_GRID_AUTO)  != 0u;
    const bool premultiplied_in = (u_flags & IMAGE_FLAG_PREMULTIPLIED_IN) != 0u;

    const bool use_wrap         = (u_inspector_flags & INSPECTOR_FLAG_WRAP_SAMPLER) != 0u;
    const bool show_tile_border = (u_inspector_flags & INSPECTOR_FLAG_TILE_BORDERS) != 0u;
    const bool force_grid       = ((u_flags & IMAGE_FLAG_PIXEL_GRID_FORCE) != 0u)
                               || ((u_inspector_flags & INSPECTOR_FLAG_PIXEL_GRID) != 0u);

    const float grid_threshold = (u_pixel_grid_zoom > 0.0) ? u_pixel_grid_zoom : 6.0;
    const float grid_opacity   = (u_grid_opacity > 0.0) ? saturate(u_grid_opacity) : 0.30;

    // Resolve mipmap LOD (explicit override for DDS/KTX2 scrubbing, or automatic)
    const bool  explicit_mip = (u_mip_level >= 0.0);
    const float mip_lod      = explicit_mip
        ? clamp(u_mip_level, 0.0, max(u_max_mip, 0.0))
        : ((u_max_mip > 0.0) ? clamp(log2(max(1.0 / max(u_zoom, 1e-5), 1.0)), 0.0, u_max_mip) : 0.0);

    const float  mip_scale           = exp2(floor(mip_lod));
    const float2 mip_size            = max(floor(u_image_size / mip_scale), float2(1.0, 1.0));
    const float2 screen_px_per_texel = (u_image_size * max(u_zoom, 1e-5)) / mip_size;
    const float  min_eff_zoom        = min(screen_px_per_texel.x, screen_px_per_texel.y);

    // Choose filter (explicit mip scrubbing or >= 600% eff_zoom snaps crisply to nearest)
    const bool use_nearest = (u_filter_mode == FILTER_NEAREST)
                          || (u_filter_mode == FILTER_AUTO && auto_grid && min_eff_zoom >= grid_threshold);
    const bool use_down4x4 = (u_filter_mode == FILTER_AUTO && !explicit_mip && u_max_mip < 0.5 && min_eff_zoom < 0.5);

    float4 texel;
    if (use_wrap)
    {
        if (use_nearest)
        {
            texel = SamplePointWrap(input.uv, mip_lod);
        }
        else if (u_filter_mode == FILTER_BILINEAR)
        {
            texel = SampleLinearWrap(input.uv, mip_lod);
        }
        else if (use_down4x4)
        {
            texel = SampleDownscale4x4Wrap(input.uv, screen_px_per_texel, mip_size, mip_lod);
        }
        else
        {
            texel = SampleCatmullRomWrap(input.uv, mip_size, mip_lod);
        }
    }
    else
    {
        if (use_nearest)
        {
            texel = SamplePointClamp(input.uv, mip_lod);
        }
        else if (u_filter_mode == FILTER_BILINEAR)
        {
            texel = SampleLinearClamp(input.uv, mip_lod);
        }
        else if (use_down4x4)
        {
            texel = SampleDownscale4x4Clamp(input.uv, screen_px_per_texel, mip_size, mip_lod);
        }
        else
        {
            texel = SampleCatmullRomClamp(input.uv, mip_size, mip_lod);
        }
    }

    // Raw alpha is preserved untouched by exposure/tone-mapping
    const float raw_alpha = saturate(texel.a);

    // Unpremultiply if needed before EV exposure / tone mapping
    float3 rgb = texel.rgb;
    bool   is_premul_working = premultiplied_in;
    if (premultiplied_in && raw_alpha > 1e-4)
    {
        rgb /= raw_alpha;
        is_premul_working = false;
    }

    // Determine whether linear photometrics (EV / ToneMap / Gamma / HDR) are active
    const float gamma         = max(u_gamma, 0.05);
    const bool  ev_active     = abs(u_exposure_ev) > 1e-4;
    const bool  gamma_active  = abs(gamma - 1.0) > 1e-4;
    const bool  tm_active     = (u_tonemap_mode != TONEMAP_PASSTHROUGH);
    const bool  need_linear   = input_linear || output_scrgb || ev_active || gamma_active || tm_active;

    if (need_linear)
    {
        float3 lin = input_linear ? SanitizeHDR(rgb) : SRGBToLinear(rgb);

        // EV Exposure: exp2(ev) in linear light
        if (ev_active)
        {
            lin *= exp2(u_exposure_ev);
        }

        // HDR Tone Mapping
        if (u_tonemap_mode == TONEMAP_CLIP)
        {
            lin = saturate(lin);
        }
        else if (u_tonemap_mode == TONEMAP_REINHARD)
        {
            lin = ToneMapReinhard(lin);
        }
        else if (u_tonemap_mode == TONEMAP_ACES)
        {
            lin = ToneMapACES(lin);
        }

        // Display Gamma: pow(x, 1.0 / gamma)
        if (gamma_active)
        {
            lin = pow(abs(max(lin, 0.0)), 1.0 / gamma);
        }

        rgb = output_scrgb ? lin : LinearToSRGB(saturate(lin));
    }

    // Channel Isolation (R, G, B, A, Luma display as opaque grayscale)
    float4 out_col;
    if (u_channel_mode == CHANNEL_RGB)
    {
        out_col = CompositeBackdrop(rgb, raw_alpha, input.pos.xy, u_backdrop_mode, is_premul_working, output_scrgb);
    }
    else
    {
        float val;
        if (u_channel_mode == CHANNEL_R)
        {
            val = rgb.r;
        }
        else if (u_channel_mode == CHANNEL_G)
        {
            val = rgb.g;
        }
        else if (u_channel_mode == CHANNEL_B)
        {
            val = rgb.b;
        }
        else if (u_channel_mode == CHANNEL_A)
        {
            val = output_scrgb ? SRGBToLinear(raw_alpha.xxx).x : raw_alpha;
        }
        else // CHANNEL_LUMA
        {
            val = Rec709Luma(rgb);
        }
        out_col = float4(val, val, val, 1.0);
    }

    // Anti-aliased 1px pixel grid (auto >= 600% effective zoom, or forced)
    float grid_fade = 0.0;
    if (force_grid)
    {
        grid_fade = smoothstep(2.5, 3.5, min_eff_zoom);
    }
    else if (auto_grid)
    {
        grid_fade = smoothstep(grid_threshold - 0.5, grid_threshold, min_eff_zoom);
    }

    if (grid_fade > 1e-4)
    {
        if (u_channel_mode == CHANNEL_RGB && u_backdrop_mode == BACKDROP_TRANSPARENT && out_col.a < 1.0)
        {
            float3 straight = (out_col.a > 1e-4) ? (out_col.rgb / out_col.a) : float3(0.0, 0.0, 0.0);
            float3 gridded  = ApplyPixelGrid(straight, input.uv, mip_size, screen_px_per_texel, grid_fade, grid_opacity, output_scrgb);
            out_col.rgb = gridded * out_col.a;
        }
        else
        {
            out_col.rgb = ApplyPixelGrid(out_col.rgb, input.uv, mip_size, screen_px_per_texel, grid_fade, grid_opacity, output_scrgb);
        }
    }

    // 3x3 Seamless Tiling subtle center-tile boundary hairlines at uv == 0.0 and uv == 1.0
    if (show_tile_border && u_tile_scale > 1.01)
    {
        float2 tile_px    = u_image_size * max(u_zoom, 1e-5);
        float2 dist_edge0 = abs(input.uv) * tile_px;
        float2 dist_edge1 = abs(input.uv - 1.0) * tile_px;
        float2 dist_min   = min(dist_edge0, dist_edge1);

        // Restrict hairline strokes cleanly to the center [0, 1] tile perimeter
        float in_x = step(-1.0 / max(tile_px.x, 1.0), input.uv.x) * step(input.uv.x, 1.0 + 1.0 / max(tile_px.x, 1.0));
        float in_y = step(-1.0 / max(tile_px.y, 1.0), input.uv.y) * step(input.uv.y, 1.0 + 1.0 / max(tile_px.y, 1.0));

        float line_x = (1.0 - smoothstep(0.0, 1.15, dist_min.x)) * in_y;
        float line_y = (1.0 - smoothstep(0.0, 1.15, dist_min.y)) * in_x;
        float border_mask = max(line_x, line_y);

        float  border_a     = border_mask * ((u_tile_border_alpha > 0.0) ? saturate(u_tile_border_alpha) : 0.55);
        float3 border_srgb  = (dot(u_tile_border_color.rgb, float3(1.0, 1.0, 1.0)) > 1e-4)
            ? u_tile_border_color.rgb
            : float3(0.45, 0.80, 1.00);
        float3 border_rgb   = output_scrgb ? SRGBToLinear(border_srgb) : border_srgb;

        // Porter-Duff SRC_OVER premultiplied hairline on top of image output
        out_col.rgb = border_rgb * border_a + out_col.rgb * (1.0 - border_a);
        out_col.a   = border_a + out_col.a * (1.0 - border_a);
    }

    return out_col;
}
