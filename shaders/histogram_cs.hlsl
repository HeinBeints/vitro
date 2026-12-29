// ============================================================================
// Vitro — Lazy Option 2 GPU 256-Bin RGB + Luma Histogram Compute Shader (SM 5.0)
// ============================================================================
// Entry points:
//   CSClearHistogram (cs_5_0) — [numthreads(256, 1, 1)], Dispatch(4, 1, 1)
//                               Zeros all 1024 uint bins cleanly (avoids D3D11
//                               ClearUnorderedAccessViewUint StructuredBuffer limit).
//   CSHistogram      (cs_5_0) — [numthreads(16, 16, 1)],
//                               Dispatch(ceil(sample_w / 16), ceil(sample_h / 16), 1)
//                               where sample_w = ceil(u_mip_width / stride).
//
// Output buffer layout (RWStructuredBuffer<uint>, 1024 elements = 4096 bytes):
//   [  0 .. 255] : Red channel histogram
//   [256 .. 511] : Green channel histogram
//   [512 .. 767] : Blue channel histogram
//   [768 ..1023] : Rec.709 Luminance histogram
//
// Register map:
//   b0 : HistogramParams            (32 bytes)
//   t0 : Texture2D<float4> g_source (CSHistogram only)
//   u0 : RWStructuredBuffer<uint> g_histogram
// ============================================================================

// Tone-mapping modes (matching image_quad.hlsl InspectorParams)
static const uint HIST_TONEMAP_PASSTHROUGH = 0u;
static const uint HIST_TONEMAP_CLIP        = 1u;
static const uint HIST_TONEMAP_REINHARD    = 2u;
static const uint HIST_TONEMAP_ACES        = 3u;

// Histogram flags (u_flags)
static const uint HIST_FLAG_INPUT_LINEAR       = 1u << 0; // Input texture is linear (EXR/HDR/BC6H/_SRGB)
static const uint HIST_FLAG_LINEAR_BINS        = 1u << 1; // Skip sRGB perceptual encoding before binning
static const uint HIST_FLAG_IGNORE_TRANSPARENT = 1u << 2; // Exclude pixels with alpha <= 1e-4
static const uint HIST_FLAG_PREMULTIPLIED_IN   = 1u << 3; // Input texture is premultiplied alpha

// ----------------------------------------------------------------------------
// Constant Buffer (16-byte aligned; mirror directly with Rust #[repr(C)])
// ----------------------------------------------------------------------------

// Rust #[repr(C)] struct HistogramParams { ... } // 32 bytes
cbuffer HistogramParams : register(b0)
{
    uint  u_mip_width;      // offset  0: Inspected mip width in texels
    uint  u_mip_height;     // offset  4: Inspected mip height in texels
    uint  u_mip_level;      // offset  8: Mip level index for Texture2D.Load
    uint  u_stride;         // offset 12: Pixel stride (>= 1; use 2 or 4 for ultra-high-MP images)

    float u_exposure_ev;    // offset 16: EV exposure stops (-8.0 .. +8.0, default 0.0)
    float u_gamma;          // offset 20: Display gamma (0.2 .. 3.0, default 1.0)
    uint  u_tonemap_mode;   // offset 24: HIST_TONEMAP_*
    uint  u_flags;          // offset 28: HIST_FLAG_* bitmask
};

// ----------------------------------------------------------------------------
// Resources
// ----------------------------------------------------------------------------
Texture2D<float4>        g_source    : register(t0);
RWStructuredBuffer<uint> g_histogram : register(u0);

groupshared uint gs_bins[4][256];

// ----------------------------------------------------------------------------
// Color & Sanitization Helpers
// ----------------------------------------------------------------------------
// Bit-exact IEEE-754 NaN / +-Inf guard (immune to fast-math optimization & X3577 warning)
float SanitizeChannel(float v)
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

float3 SanitizeRGB(float3 rgb)
{
    return float3(
        SanitizeChannel(rgb.r),
        SanitizeChannel(rgb.g),
        SanitizeChannel(rgb.b));
}

float3 SRGBToLinearHist(float3 srgb)
{
    float3 c  = max(srgb, 0.0);
    float3 lo = c / 12.92;
    float3 hi = pow(abs(max((c + 0.055) / 1.055, 0.0)), 2.4);
    return (c <= 0.04045) ? lo : hi;
}

float3 LinearToSRGBHist(float3 lin)
{
    float3 c  = max(lin, 0.0);
    float3 lo = c * 12.92;
    float3 hi = 1.055 * pow(abs(max(c, 0.0)), 1.0 / 2.4) - 0.055;
    return (c <= 0.0031308) ? lo : hi;
}

float3 ToneMapReinhardHist(float3 x)
{
    float3 c = max(x, 0.0);
    return c / (1.0 + c);
}

float3 ToneMapACESHist(float3 x)
{
    float3 c = max(x, 0.0);
    const float a = 2.51;
    const float b = 0.03;
    const float k = 2.43;
    const float d = 0.59;
    const float e = 0.14;
    return saturate((c * (a * c + b)) / (c * (k * c + d) + e));
}

uint FloatToBin256(float v)
{
    return min((uint)(saturate(v) * 255.0 + 0.5), 255u);
}

// ----------------------------------------------------------------------------
// Clear Entry Point — Zeros all 4 x 256 bins (Dispatch(4, 1, 1))
// ----------------------------------------------------------------------------
[numthreads(256, 1, 1)]
void CSClearHistogram(uint3 dispatch_id : SV_DispatchThreadID)
{
    if (dispatch_id.x < 1024u)
    {
        g_histogram[dispatch_id.x] = 0u;
    }
}

// ----------------------------------------------------------------------------
// Main Histogram Compute Shader — Groupshared Reduction + Sparse Global Atomics
// ----------------------------------------------------------------------------
[numthreads(16, 16, 1)]
void CSHistogram(
    uint3 dispatch_id : SV_DispatchThreadID,
    uint  group_index : SV_GroupIndex)
{
    // 1. Clear threadgroup-local histogram (256 threads == 256 bins)
    gs_bins[0][group_index] = 0u;
    gs_bins[1][group_index] = 0u;
    gs_bins[2][group_index] = 0u;
    gs_bins[3][group_index] = 0u;

    GroupMemoryBarrierWithGroupSync();

    // 2. Sample & bin texel into fast groupshared memory
    const uint  stride       = max(u_stride, 1u);
    const uint2 sample_coord = dispatch_id.xy * stride;

    if (sample_coord.x < u_mip_width && sample_coord.y < u_mip_height)
    {
        float4 texel = g_source.Load(int3(sample_coord.x, sample_coord.y, (int)u_mip_level));

        const bool ignore_transparent = (u_flags & HIST_FLAG_IGNORE_TRANSPARENT) != 0u;
        const bool premultiplied_in   = (u_flags & HIST_FLAG_PREMULTIPLIED_IN)   != 0u;

        if (!ignore_transparent || texel.a > 1e-4)
        {
            float3 rgb = SanitizeRGB(texel.rgb);
            if (premultiplied_in && texel.a > 1e-4)
            {
                rgb /= texel.a;
            }

            const bool  input_linear = (u_flags & HIST_FLAG_INPUT_LINEAR) != 0u;
            const bool  linear_bins  = (u_flags & HIST_FLAG_LINEAR_BINS)  != 0u;
            const float gamma        = max(u_gamma, 0.05);
            const bool  ev_active    = abs(u_exposure_ev) > 1e-4;
            const bool  gamma_active = abs(gamma - 1.0) > 1e-4;
            const bool  tm_active    = (u_tonemap_mode != HIST_TONEMAP_PASSTHROUGH);

            if (input_linear || ev_active || gamma_active || tm_active || linear_bins)
            {
                float3 lin = input_linear ? rgb : SRGBToLinearHist(rgb);

                // Respect EV exposure for both HDR floats and adjusted SDR images
                if (ev_active)
                {
                    lin *= exp2(u_exposure_ev);
                }

                // Apply HDR tone mapping so histogram matches viewport appearance
                if (u_tonemap_mode == HIST_TONEMAP_CLIP)
                {
                    lin = saturate(lin);
                }
                else if (u_tonemap_mode == HIST_TONEMAP_REINHARD)
                {
                    lin = ToneMapReinhardHist(lin);
                }
                else if (u_tonemap_mode == HIST_TONEMAP_ACES)
                {
                    lin = ToneMapACESHist(lin);
                }
                else
                {
                    // Passthrough clamps display range [0, 1] for 256-bin histogram readout
                    lin = saturate(lin);
                }

                if (gamma_active)
                {
                    lin = pow(abs(max(lin, 0.0)), 1.0 / gamma);
                }

                rgb = linear_bins ? saturate(lin) : LinearToSRGBHist(saturate(lin));
            }
            else
            {
                rgb = saturate(rgb);
            }

            const float luma  = dot(rgb, float3(0.2126, 0.7152, 0.0722));
            const uint  r_bin = FloatToBin256(rgb.r);
            const uint  g_bin = FloatToBin256(rgb.g);
            const uint  b_bin = FloatToBin256(rgb.b);
            const uint  l_bin = FloatToBin256(luma);

            InterlockedAdd(gs_bins[0][r_bin], 1u);
            InterlockedAdd(gs_bins[1][g_bin], 1u);
            InterlockedAdd(gs_bins[2][b_bin], 1u);
            InterlockedAdd(gs_bins[3][l_bin], 1u);
        }
    }

    GroupMemoryBarrierWithGroupSync();

    // 3. Single global atomic add per non-zero bin per threadgroup
    [unroll]
    for (uint ch = 0u; ch < 4u; ++ch)
    {
        uint count = gs_bins[ch][group_index];
        if (count > 0u)
        {
            InterlockedAdd(g_histogram[ch * 256u + group_index], count);
        }
    }
}
