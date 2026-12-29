//! Pure-Rust IEEE 754 binary16 (`f16`) encoding, transfer-curve helpers (sRGB/Gamma/PQ/HLG),
//! and lightweight ICC profile header/description inspection.

use vitro_core::{ColorPrimaries, ColorSpaceInfo, TransferFunction};

/// Converts an IEEE 754 `f32` to IEEE 754 binary16 (`f16`) bits (round-to-nearest-even).
///
/// Mirrors [`vitro_core::f16_to_f32`] for direct `DXGI_FORMAT_R16G16B16A16_FLOAT` buffer generation.
#[inline]
pub fn f32_to_f16(value: f32) -> u16 {
    let bits = value.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xFF) as i32;
    let frac = bits & 0x007F_FFFF;

    // NaN or Inf
    if exp == 0xFF {
        if frac != 0 {
            // Preserve quiet NaN
            let payload = ((frac >> 13) as u16).max(1);
            return sign | 0x7E00 | payload;
        }
        return sign | 0x7C00;
    }

    let unbiased = exp - 127;

    // Overflow -> clamp to +/- Inf (max finite f16 is 65504.0, exp = +15)
    if unbiased > 15 {
        return sign | 0x7C00;
    }

    // Normal f16 range: unbiased exponent -14..=15
    if unbiased >= -14 {
        let half_exp = ((unbiased + 15) as u32) << 10;
        let round_bit = frac & 0x1000;
        let sticky = frac & 0x0FFF;
        let lsb = (frac >> 13) & 1;
        let mut mantissa = frac >> 13;
        if round_bit != 0 && (sticky != 0 || lsb != 0) {
            mantissa += 1;
        }
        let combined = half_exp + mantissa;
        return sign | (combined as u16);
    }

    // Subnormal f16 range: unbiased exponent -24..=-15
    if unbiased >= -24 {
        let shift = (-14 - unbiased) as u32;
        let full_mantissa = 0x0080_0000 | frac;
        let total_shift = 13 + shift;
        let half_frac = full_mantissa >> total_shift;
        let remainder = full_mantissa & ((1u32 << total_shift) - 1);
        let half_way = 1u32 << (total_shift - 1);
        let rounded = if remainder > half_way || (remainder == half_way && (half_frac & 1) != 0) {
            half_frac + 1
        } else {
            half_frac
        };
        return sign | (rounded as u16);
    }

    // Underflow to signed zero
    sign
}

/// Converts a single sRGB-encoded `[0, 1]` sample into linear light.
#[inline]
pub fn srgb_to_linear(v: f32) -> f32 {
    let c = v.clamp(0.0, 1.0);
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// Converts a single linear-light `[0, 1]` sample into sRGB-encoded `[0, 1]`.
#[inline]
pub fn linear_to_srgb(v: f32) -> f32 {
    let c = v.clamp(0.0, 1.0);
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

/// Converts SMPTE ST 2084 (PQ) normalized signal `[0, 1]` to scRGB linear light
/// where `1.0` = 80 nits SDR reference white (10,000 nits peak = `125.0`).
#[inline]
pub fn pq_to_scrgb_linear(v: f32) -> f32 {
    const M1: f32 = 2610.0 / 16384.0;
    const M2: f32 = 2523.0 / 4096.0 * 128.0;
    const C1: f32 = 3424.0 / 4096.0;
    const C2: f32 = 2413.0 / 4096.0 * 32.0;
    const C3: f32 = 2392.0 / 4096.0 * 32.0;

    let n = v.clamp(0.0, 1.0);
    let p = n.powf(1.0 / M2);
    let num = (p - C1).max(0.0);
    let den = (C2 - C3 * p).max(1e-6);
    let nits = (num / den).powf(1.0 / M1) * 10_000.0;
    nits / 80.0
}

/// Converts ARIB STD-B67 (HLG) normalized signal `[0, 1]` to scRGB linear light (scaled to ~12.5 peak).
#[inline]
pub fn hlg_to_scrgb_linear(v: f32) -> f32 {
    const A: f32 = 0.178_832_77;
    const B: f32 = 1.0 - 4.0 * A;
    // 0.5 - a * ln(4 * a) per ARIB STD-B67 / Rec. 2100 HLG
    const C: f32 = 0.559_910_7;
    let e = v.clamp(0.0, 1.0);
    let scene = if e <= 0.5 {
        (e * e) / 3.0
    } else {
        (((e - C) / A).exp() + B) / 12.0
    };
    scene * 12.5
}

/// Inspects an embedded ICC profile byte blob (zero C dependencies) to identify its
/// display description and primary color space (`sRGB`, `Display P3`, `Rec. 2020`, `Adobe RGB`).
pub fn parse_icc_color_space(icc: Vec<u8>) -> ColorSpaceInfo {
    let desc = extract_icc_description(&icc);
    let lower = desc.as_deref().unwrap_or("").to_ascii_lowercase();

    let (primaries, transfer, is_hdr, fallback_label) =
        if lower.contains("display p3") || lower.contains("dci-p3") || lower.contains("p3") {
            let is_pq = lower.contains("pq") || lower.contains("2084");
            let is_hlg = lower.contains("hlg");
            let transfer = if is_pq {
                TransferFunction::Pq
            } else if is_hlg {
                TransferFunction::Hlg
            } else {
                TransferFunction::Srgb
            };
            (
                ColorPrimaries::DisplayP3,
                transfer,
                is_pq || is_hlg,
                "Display P3",
            )
        } else if lower.contains("2020") || lower.contains("rec2020") || lower.contains("bt.2020") {
            let is_pq = lower.contains("pq") || lower.contains("2084");
            let is_hlg = lower.contains("hlg");
            let transfer = if is_pq {
                TransferFunction::Pq
            } else if is_hlg {
                TransferFunction::Hlg
            } else {
                TransferFunction::Srgb
            };
            (
                ColorPrimaries::Rec2020,
                transfer,
                is_pq || is_hlg,
                "Rec. 2020",
            )
        } else if lower.contains("adobe rgb") || lower.contains("adobergb") {
            (
                ColorPrimaries::AdobeRgb,
                TransferFunction::Gamma(2.2),
                false,
                "Adobe RGB",
            )
        } else if lower.contains("linear") || lower.contains("scrgb") {
            (
                ColorPrimaries::ScRgbLinear,
                TransferFunction::Linear,
                lower.contains("hdr") || lower.contains("scrgb"),
                "Linear RGB (ICC)",
            )
        } else {
            (
                ColorPrimaries::Srgb,
                TransferFunction::Srgb,
                false,
                "sRGB (ICC)",
            )
        };

    let description = desc
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| fallback_label.to_string());

    ColorSpaceInfo {
        primaries,
        transfer,
        is_hdr,
        icc_profile: Some(icc),
        description,
    }
}

/// Extracts the human-readable `desc` tag from an ICC v2 (`desc`) or ICC v4 (`mluc`) profile.
fn extract_icc_description(icc: &[u8]) -> Option<String> {
    if icc.len() < 132 {
        return None;
    }
    let tag_count = u32::from_be_bytes([icc[128], icc[129], icc[130], icc[131]]) as usize;
    let max_tags = tag_count.min(256);

    for i in 0..max_tags {
        let base = 132 + i * 12;
        if base + 12 > icc.len() {
            break;
        }
        if &icc[base..base + 4] != b"desc" {
            continue;
        }
        let off = u32::from_be_bytes([icc[base + 4], icc[base + 5], icc[base + 6], icc[base + 7]])
            as usize;
        let size =
            u32::from_be_bytes([icc[base + 8], icc[base + 9], icc[base + 10], icc[base + 11]])
                as usize;
        if size < 12 || off.checked_add(size)? > icc.len() {
            return None;
        }
        let tag = &icc[off..off + size];
        match &tag[0..4] {
            // ICC v2 `desc` ASCII string
            b"desc" => {
                let ascii_len = u32::from_be_bytes([tag[8], tag[9], tag[10], tag[11]]) as usize;
                let end = (12 + ascii_len).min(tag.len());
                if end > 12 {
                    let s = String::from_utf8_lossy(&tag[12..end]);
                    return Some(s.trim_matches('\0').trim().to_string());
                }
            }
            // ICC v4 `mluc` UTF-16BE multi-localized Unicode string
            b"mluc" => {
                if tag.len() < 28 {
                    return None;
                }
                let rec_count = u32::from_be_bytes([tag[8], tag[9], tag[10], tag[11]]) as usize;
                if rec_count == 0 {
                    return None;
                }
                let str_len = u32::from_be_bytes([tag[20], tag[21], tag[22], tag[23]]) as usize;
                let str_off = u32::from_be_bytes([tag[24], tag[25], tag[26], tag[27]]) as usize;
                if str_off.checked_add(str_len)? <= tag.len() && str_len >= 2 {
                    let units: Vec<u16> = tag[str_off..str_off + str_len]
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|c| u16::from_be_bytes(*c))
                        .collect();
                    let s = String::from_utf16_lossy(&units);
                    return Some(s.trim_matches('\0').trim().to_string());
                }
            }
            _ => {}
        }
    }
    None
}
