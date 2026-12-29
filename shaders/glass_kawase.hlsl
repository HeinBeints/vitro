// ============================================================================
// Vitro — Dual-Kawase Frosted Glass & SDF Composite Shader (SM 5.0 / D3D11)
// ============================================================================
// Entry points:
//   VSMain           (vs_5_0) — Zero-VB 3-vertex fullscreen triangle
//   VSPanel          (vs_5_0) — Zero-VB 4-vertex tight panel+shadow TRIANGLESTRIP
//   PSDownsample     (ps_5_0) — Dual-Kawase 5-tap downsample pass
//   PSUpsample       (ps_5_0) — Dual-Kawase 8-tap tent upsample pass
//   PSGlassComposite (ps_5_0) — Vibrant frosted glass pill/drawer composite:
//                               1.25x vibrancy saturation boost, dark/light tint,
//                               Interleaved Gradient Noise anti-banding grain,
//                               analytical SDF rounded-rect clipping, directional
//                               1px top-lit specular rim, soft outer shadow.
//
// Pipeline contract:
//   - PSDownsample / PSUpsample: VSMain + Draw(3, 0), Blend Disabled (replace).
//   - PSGlassComposite: VSPanel + Draw(4, 0) (TRIANGLESTRIP) OR VSMain + Draw(3, 0),
//     Premultiplied Alpha Blend (Src=ONE, Dst=INV_SRC_ALPHA, Op=ADD for RGB & A).
//
// Register map:
//   b0 : KawaseParams         (16 bytes,  PSDownsample / PSUpsample)
//   b1 : GlassCompositeParams (128 bytes, VSPanel / PSGlassComposite)
//   t0 : Texture2D<float4> g_backdrop
//   s0 : SamplerState g_sampler_linear_clamp (Linear, Clamp)
// ============================================================================

static const uint GLASS_FLAG_OUTPUT_SCRGB = 1u << 0; // Target RT is linear scRGB R16G16B16A16_FLOAT

// ----------------------------------------------------------------------------
// Constant Buffers (16-byte aligned; mirror directly with Rust #[repr(C)])
// ----------------------------------------------------------------------------

// Rust #[repr(C)] struct KawaseParams { ... } // 16 bytes
cbuffer KawaseParams : register(b0)
{
    float2 u_texel_size;        // offset  0: 1.0 / source_texture_size (w, h)
    float  u_offset;            // offset  8: Kernel spread multiplier (typically 1.0 .. 2.5)
    float  _pad_kawase;         // offset 12: Padding to 16 bytes
};

// Rust #[repr(C)] struct GlassCompositeParams { ... } // 128 bytes
cbuffer GlassCompositeParams : register(b1)
{
    float2 u_viewport_size;     // offset   0: Full viewport size in physical px (w, h)
    float2 u_rect_min_px;       // offset   8: Glass panel top-left in physical px (x, y)

    float2 u_rect_size_px;      // offset  16: Glass panel dimensions in physical px (w, h)
    float  u_corner_radius_px;  // offset  24: Rounded rectangle radius in physical px
    float  u_border_width_px;   // offset  28: Specular rim thickness in px (default 1.0 * dpi)

    float4 u_tint_color;        // offset  32: Straight RGBA glass tint (dark: (0.071,0.071,0.086,0.56))
    float4 u_rim_top_color;     // offset  48: Straight RGBA top specular rim (default (1,1,1,0.24))
    float4 u_rim_bottom_color;  // offset  64: Straight RGBA bottom ambient rim (default (1,1,1,0.05))
    float4 u_shadow_color;      // offset  80: Straight RGBA outer shadow (default (0,0,0,0.34))

    float2 u_shadow_offset_px;  // offset  96: Outer shadow offset in physical px (e.g. (0, 4*dpi))
    float  u_shadow_radius_px;  // offset 104: Outer shadow spread radius in px (e.g. 16*dpi)
    float  u_vibrancy;          // offset 108: Backdrop saturation boost (default 1.25)

    float  u_grain_strength;    // offset 112: Anti-banding frost grain amplitude (default 1.25/255)
    float  u_opacity;           // offset 116: Master fade opacity for HUD spring animation (0..1)
    uint   u_flags;             // offset 120: GLASS_FLAG_* bitmask
    float  _pad_glass;          // offset 124: Padding to 128 bytes
};

// ----------------------------------------------------------------------------
// Resources & Samplers
// ----------------------------------------------------------------------------
Texture2D<float4> g_backdrop             : register(t0);
SamplerState      g_sampler_linear_clamp : register(s0);

struct VSOut
{
    float4 pos : SV_Position;
    float2 uv  : TEXCOORD0;
};

// ----------------------------------------------------------------------------
// Vertex Shaders
// ----------------------------------------------------------------------------

// Zero-VB fullscreen triangle (CW winding in D3D11 NDC: Draw(3, 0))
VSOut VSMain(uint vertex_id : SV_VertexID)
{
    float2 uv = float2((vertex_id == 1u) ? 2.0 : 0.0, (vertex_id == 2u) ? 2.0 : 0.0);

    VSOut o;
    o.pos = float4(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0);
    o.uv  = uv;
    return o;
}

// Zero-VB tight bounding quad covering [panel + shadow margin] (TRIANGLESTRIP: Draw(4, 0))
VSOut VSPanel(uint vertex_id : SV_VertexID)
{
    float2 corner  = float2((vertex_id & 1u) ? 1.0 : 0.0, (vertex_id & 2u) ? 1.0 : 0.0);
    float2 vp_safe = max(u_viewport_size, float2(1.0, 1.0));

    // Expand strictly enough so outer shadow reaches exact 0.0 before quad edge
    float  pad_r   = 2.0 * max(u_shadow_radius_px, 0.0) + 2.0;
    float2 min_px  = u_rect_min_px + min(u_shadow_offset_px, float2(0.0, 0.0)) - pad_r;
    float2 max_px  = u_rect_min_px + u_rect_size_px + max(u_shadow_offset_px, float2(0.0, 0.0)) + pad_r;

    float2 pos_px  = lerp(min_px, max_px, corner);
    float2 uv      = pos_px / vp_safe;

    VSOut o;
    o.pos = float4(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0);
    o.uv  = uv;
    return o;
}

// ----------------------------------------------------------------------------
// Dual-Kawase Blur Passes (Bjorge SIGGRAPH 2015)
// ----------------------------------------------------------------------------

// 5-tap Dual-Kawase Downsample (weights: 4 center + 4x1 diagonal = 8)
float4 PSDownsample(VSOut input) : SV_Target
{
    float2 o = u_texel_size * max(u_offset, 0.0);

    float4 sum = g_backdrop.SampleLevel(g_sampler_linear_clamp, input.uv, 0.0) * 4.0;
    sum += g_backdrop.SampleLevel(g_sampler_linear_clamp, input.uv + float2(-o.x, -o.y), 0.0);
    sum += g_backdrop.SampleLevel(g_sampler_linear_clamp, input.uv + float2( o.x, -o.y), 0.0);
    sum += g_backdrop.SampleLevel(g_sampler_linear_clamp, input.uv + float2(-o.x,  o.y), 0.0);
    sum += g_backdrop.SampleLevel(g_sampler_linear_clamp, input.uv + float2( o.x,  o.y), 0.0);

    return sum * (1.0 / 8.0);
}

// 8-tap Dual-Kawase Tent Upsample (weights: 4x1 axial + 4x2 diagonal = 12)
float4 PSUpsample(VSOut input) : SV_Target
{
    float2 o = 0.5 * u_texel_size * max(u_offset, 0.0);

    float4 sum = float4(0.0, 0.0, 0.0, 0.0);
    sum += g_backdrop.SampleLevel(g_sampler_linear_clamp, input.uv + float2(-o.x * 2.0,  0.0),       0.0);
    sum += g_backdrop.SampleLevel(g_sampler_linear_clamp, input.uv + float2(-o.x,        o.y),       0.0) * 2.0;
    sum += g_backdrop.SampleLevel(g_sampler_linear_clamp, input.uv + float2( 0.0,        o.y * 2.0), 0.0);
    sum += g_backdrop.SampleLevel(g_sampler_linear_clamp, input.uv + float2( o.x,        o.y),       0.0) * 2.0;
    sum += g_backdrop.SampleLevel(g_sampler_linear_clamp, input.uv + float2( o.x * 2.0,  0.0),       0.0);
    sum += g_backdrop.SampleLevel(g_sampler_linear_clamp, input.uv + float2( o.x,       -o.y),       0.0) * 2.0;
    sum += g_backdrop.SampleLevel(g_sampler_linear_clamp, input.uv + float2( 0.0,       -o.y * 2.0), 0.0);
    sum += g_backdrop.SampleLevel(g_sampler_linear_clamp, input.uv + float2(-o.x,       -o.y),       0.0) * 2.0;

    return sum * (1.0 / 12.0);
}

// ----------------------------------------------------------------------------
// Analytical Rounded-Rectangle SDF, Normal & Anti-Banding Noise Helpers
// ----------------------------------------------------------------------------
float SdRoundedBox(float2 p, float2 half_size, float radius)
{
    float  r = min(max(radius, 0.0), min(half_size.x, half_size.y));
    float2 q = abs(p) - half_size + r;
    return min(max(q.x, q.y), 0.0) + length(max(q, 0.0)) - r;
}

float2 SdRoundedBoxNormal(float2 p, float2 half_size, float radius)
{
    float  r = min(max(radius, 0.0), min(half_size.x, half_size.y));
    float2 q = abs(p) - half_size + r;
    float2 g = (max(q.x, q.y) > 0.0)
        ? normalize(max(q, 0.0) + float2(1e-6, 1e-6))
        : ((q.x > q.y) ? float2(1.0, 0.0) : float2(0.0, 1.0));
    return g * float2((p.x >= 0.0) ? 1.0 : -1.0, (p.y >= 0.0) ? 1.0 : -1.0);
}

// High-frequency Interleaved Gradient Noise (Jimenez SIGGRAPH 2014) — zero clumping, GPU-consistent
float InterleavedGradientNoise(float2 pixel_pos)
{
    const float3 magic = float3(0.06711056, 0.00583715, 52.9829189);
    return frac(magic.z * frac(dot(pixel_pos, magic.xy)));
}

float3 SRGBToLinearGlass(float3 srgb)
{
    float3 c  = max(srgb, 0.0);
    float3 lo = c / 12.92;
    float3 hi = pow(abs(max((c + 0.055) / 1.055, 0.0)), 2.4);
    return (c <= 0.04045) ? lo : hi;
}

// ----------------------------------------------------------------------------
// Frosted Glass Panel Composite Pixel Shader
// ----------------------------------------------------------------------------
float4 PSGlassComposite(VSOut input) : SV_Target
{
    const float master_opacity = saturate(u_opacity);
    if (master_opacity <= 1e-4)
    {
        return float4(0.0, 0.0, 0.0, 0.0);
    }

    const bool   output_scrgb = (u_flags & GLASS_FLAG_OUTPUT_SCRGB) != 0u;
    const float2 half_size    = max(0.5 * u_rect_size_px, float2(0.5, 0.5));
    const float2 rect_center  = u_rect_min_px + half_size;
    const float2 p            = input.pos.xy - rect_center;

    // 1. Analytical SDF rounded-rectangle coverage (sub-pixel anti-aliased)
    const float d_panel  = SdRoundedBox(p, half_size, u_corner_radius_px);
    const float fill_cov = saturate(0.5 - d_panel);

    // 2. Soft outer ambient shadow (strictly reaches 0.0 at 2 * shadow_radius)
    float shadow_a = 0.0;
    if (u_shadow_radius_px > 1e-3 && u_shadow_color.a > 1e-4)
    {
        float d_shadow = SdRoundedBox(p - u_shadow_offset_px, half_size, u_corner_radius_px);
        float shadow_t = max(d_shadow, 0.0) / u_shadow_radius_px;
        shadow_a       = u_shadow_color.a
                       * exp(-shadow_t * shadow_t * 2.8)
                       * saturate(1.0 - shadow_t * 0.5)
                       * smoothstep(2.0, 0.8, shadow_t);
    }

    // Early out for pixels outside both panel fill and outer shadow
    if (fill_cov <= 1e-4 && shadow_a <= 1e-4)
    {
        return float4(0.0, 0.0, 0.0, 0.0);
    }

    // 3. Sample Dual-Kawase blurred backdrop (premultiplied RGBA)
    float4 blur = g_backdrop.SampleLevel(g_sampler_linear_clamp, saturate(input.uv), 0.0);
    blur.a = saturate(blur.a);

    // 4. Vibrancy saturation boost (1.25x default; homogeneous in premultiplied alpha!)
    const float vibrancy = (u_vibrancy > 0.0) ? u_vibrancy : 1.25;
    float       luma     = dot(blur.rgb, float3(0.2126, 0.7152, 0.0722));
    float3      blur_vib = lerp(luma.xxx, blur.rgb, vibrancy);
    blur_vib = output_scrgb ? max(blur_vib, 0.0) : clamp(blur_vib, 0.0, blur.a);

    // 5. Frosted glass tint (Porter-Duff SRC_OVER premultiplied over blurred backdrop)
    //    Gracefully preserves partial translucency over transparent Win11 Acrylic margins!
    float3 tint_rgb  = output_scrgb ? SRGBToLinearGlass(u_tint_color.rgb) : u_tint_color.rgb;
    float  tint_a    = saturate(u_tint_color.a);
    float3 glass_rgb = tint_rgb * tint_a + blur_vib * (1.0 - tint_a);
    float  glass_a   = tint_a + blur.a * (1.0 - tint_a);

    // 6. High-frequency anti-banding frost micro-grain (zero-mean, scaled by glass alpha)
    if (u_grain_strength > 1e-6)
    {
        float grain = (InterleavedGradientNoise(input.pos.xy) - 0.5) * 2.0 * u_grain_strength;
        glass_rgb  += grain * glass_a;
        glass_rgb   = output_scrgb ? max(glass_rgb, 0.0) : clamp(glass_rgb, 0.0, glass_a);
    }

    // 7. Directional 1px top-lit specular glass rim border (strictly inside panel SDF)
    const float border_w  = max(u_border_width_px, 1.0);
    const float inner_cov = saturate(0.5 - (d_panel + border_w));
    const float rim_mask  = saturate(fill_cov - inner_cov);

    if (rim_mask > 1e-4)
    {
        float2 normal   = SdRoundedBoxNormal(p, half_size, u_corner_radius_px);
        // Outward normal.y == -1 along top edge -> top_lit == 1.0; bottom edge -> 0.0
        float  top_lit  = saturate(0.5 - 0.5 * normal.y);
        float  spec_t   = pow(abs(top_lit), 1.4);

        float3 rim_top  = output_scrgb ? SRGBToLinearGlass(u_rim_top_color.rgb)    : u_rim_top_color.rgb;
        float3 rim_bot  = output_scrgb ? SRGBToLinearGlass(u_rim_bottom_color.rgb) : u_rim_bottom_color.rgb;
        float3 rim_rgb  = lerp(rim_bot, rim_top, top_lit);
        float  rim_a    = saturate(lerp(u_rim_bottom_color.a, u_rim_top_color.a, spec_t)) * rim_mask;

        // Composite specular rim SRC_OVER glass body (premultiplied)
        glass_rgb = rim_rgb * rim_a + glass_rgb * (1.0 - rim_a);
        glass_a   = rim_a + glass_a * (1.0 - rim_a);
    }

    // 8. Composite glass panel cleanly OVER outer shadow (mask shadow under semi-transparent glass)
    float3 shadow_rgb = output_scrgb ? SRGBToLinearGlass(u_shadow_color.rgb) : u_shadow_color.rgb;
    float4 panel_pm   = float4(glass_rgb, glass_a) * fill_cov;
    float4 shadow_pm  = float4(shadow_rgb * shadow_a, shadow_a);

    float4 final_pm = panel_pm + shadow_pm * (1.0 - fill_cov);
    return final_pm * master_opacity;
}
