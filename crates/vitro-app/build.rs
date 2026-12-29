//! Pure-Rust Windows resource compiler (`vitro_resources.res`) for Vitro.
//!
//! Embeds `../../packaging/vitro.manifest` (`RT_MANIFEST`, ID 1) and a crisp
//! procedural glass-prism application icon (`RT_GROUP_ICON` / `RT_ICON`, ID 1)
//! directly into a standard Win32 `.res` binary accepted natively by both
//! Microsoft `link.exe` and LLVM `lld-link.exe` — zero `rc.exe` or C/C++ build
//! tools required.

use std::env;
use std::fs;
use std::path::PathBuf;

const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
const RT_MANIFEST: u16 = 24;

fn main() {
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "windows" {
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let manifest_path = manifest_dir
        .join("..")
        .join("..")
        .join("packaging")
        .join("vitro.manifest");

    println!("cargo:rerun-if-changed={}", manifest_path.display());
    println!("cargo:rerun-if-changed=build.rs");

    let manifest_bytes = fs::read(&manifest_path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", manifest_path.display()));

    let mut res = Vec::with_capacity(64 * 1024);
    // Standard 32-byte Win32 .res header stub (identifies 32-bit resource file format).
    write_res_entry(&mut res, 0, 0, 0, 0, &[]);

    // Embed PerMonitorV2 DPI + Win10/11 compatibility manifest (RT_MANIFEST = 24, ID = 1).
    write_res_entry(&mut res, RT_MANIFEST, 1, 0x0409, 0x0030, &manifest_bytes);

    // Icon Group 1 (index 0): Vitro application icon (16, 32, 64)
    let app_sizes: &[u32] = &[16, 32, 64];
    let mut next_icon_id = 1u16;
    write_icon_group(
        &mut res,
        1,
        app_sizes,
        &mut next_icon_id,
        render_vitro_icon_dib,
    );

    // Icon Group 2 (index 1): Branded Windows-style image document icon with Vitro badge (16, 32, 48, 64)
    let doc_sizes: &[u32] = &[16, 32, 48, 64];
    write_icon_group(
        &mut res,
        2,
        doc_sizes,
        &mut next_icon_id,
        render_vitro_document_icon_dib,
    );

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let res_path = out_dir.join("vitro_resources.res");
    fs::write(&res_path, &res).expect("write vitro_resources.res");

    // Pass directly to linker for binary target (`vitro.exe`).
    println!("cargo:rustc-link-arg-bins={}", res_path.display());
}

/// Appends one Win32 `.res` resource entry (32-byte ordinal header + 4-byte padded data).
fn write_res_entry(
    buf: &mut Vec<u8>,
    res_type: u16,
    res_id: u16,
    lang_id: u16,
    mem_flags: u16,
    data: &[u8],
) {
    let data_size = data.len() as u32;
    let header_size: u32 = 32;
    buf.extend_from_slice(&data_size.to_le_bytes());
    buf.extend_from_slice(&header_size.to_le_bytes());
    // TYPE (ordinal: 0xFFFF followed by u16)
    buf.extend_from_slice(&0xFFFFu16.to_le_bytes());
    buf.extend_from_slice(&res_type.to_le_bytes());
    // NAME (ordinal: 0xFFFF followed by u16)
    buf.extend_from_slice(&0xFFFFu16.to_le_bytes());
    buf.extend_from_slice(&res_id.to_le_bytes());
    // DataVersion (4), MemoryFlags (2), LanguageId (2), Version (4), Characteristics (4)
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.extend_from_slice(&mem_flags.to_le_bytes());
    buf.extend_from_slice(&lang_id.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.extend_from_slice(data);
    while !buf.len().is_multiple_of(4) {
        buf.push(0);
    }
}

/// Renders a frosted dark-glass rounded tile with an iridescent cyan/violet V-prism
/// into a 32-bit BGRA Win32 ICON DIB (`BITMAPINFOHEADER` + bottom-up BGRA + AND mask).
fn render_vitro_icon_dib(size: u32) -> Vec<u8> {
    let s = size as usize;
    let mask_row_bytes = (s.div_ceil(32)) * 4;
    let pixel_bytes = s * s * 4;
    let mask_bytes = mask_row_bytes * s;
    let mut out = Vec::with_capacity(40 + pixel_bytes + mask_bytes);

    // BITMAPINFOHEADER (40 bytes); biHeight is 2 * height per Win32 ICO DIB spec.
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(size as i32).to_le_bytes());
    out.extend_from_slice(&((size * 2) as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    out.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    out.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    out.extend_from_slice(&((pixel_bytes + mask_bytes) as u32).to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());

    let fsize = size as f32;
    let half = fsize * 0.5;
    let radius = fsize * 0.22;
    let box_half = fsize * 0.44 - radius;

    // Bottom-up BGRA scanlines
    for row in (0..size).rev() {
        let py = row as f32 + 0.5;
        let ny = (py - half) / half; // -1..1
        for col in 0..size {
            let px = col as f32 + 0.5;
            let nx = (px - half) / half; // -1..1

            // Rounded-square SDF in pixel space
            let qx = (px - half).abs() - box_half;
            let qy = (py - half).abs() - box_half;
            let outside = (qx.max(0.0).hypot(qy.max(0.0))) + qx.max(qy).min(0.0) - radius;

            let alpha_cov = (0.5 - outside).clamp(0.0, 1.0);
            if alpha_cov <= 0.001 {
                out.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }

            // Deep frosted obsidian-glass base gradient
            let grad = (1.0 - (ny + 1.0) * 0.5).clamp(0.0, 1.0);
            let mut r = 18.0 + grad * 22.0;
            let mut g = 22.0 + grad * 26.0;
            let mut b = 34.0 + grad * 38.0;

            // Subtle directional top-lit specular glass rim (1.5px border)
            let rim = (1.0 - (outside + 1.2).abs() / 1.4).clamp(0.0, 1.0);
            let top_light = (0.35 + 0.65 * grad).clamp(0.0, 1.0);
            r += rim * 175.0 * top_light;
            g += rim * 205.0 * top_light;
            b += rim * 255.0 * top_light;

            // Crisp luminous 'V' glass prism glyph
            let d_left = dist_segment(nx, ny, -0.44, -0.36, 0.0, 0.44);
            let d_right = dist_segment(nx, ny, 0.44, -0.36, 0.0, 0.44);
            let d_v = d_left.min(d_right);
            let stroke = 0.125;
            let aa = 2.2 / fsize;
            let v_cov = ((stroke - d_v) / aa + 0.5).clamp(0.0, 1.0);
            if v_cov > 0.0 {
                // Cyan -> luminous ice-violet gradient across the V arms
                let t = ((nx + 0.5) * 0.65 + (ny + 0.4) * 0.35).clamp(0.0, 1.0);
                let vr = 82.0 + t * 125.0;
                let vg = 224.0 - t * 64.0;
                let vb = 255.0;
                r = r * (1.0 - v_cov) + vr * v_cov;
                g = g * (1.0 - v_cov) + vg * v_cov;
                b = b * (1.0 - v_cov) + vb * v_cov;
            }

            let a = (alpha_cov * 255.0).round().clamp(0.0, 255.0) as u8;
            out.push(b.round().clamp(0.0, 255.0) as u8);
            out.push(g.round().clamp(0.0, 255.0) as u8);
            out.push(r.round().clamp(0.0, 255.0) as u8);
            out.push(a);
        }
    }

    // All-zero AND mask (alpha channel controls transparency on 32-bit icons).
    out.resize(out.len() + mask_bytes, 0);
    out
}

fn write_icon_group(
    res: &mut Vec<u8>,
    group_id: u16,
    sizes: &[u32],
    next_icon_id: &mut u16,
    render_fn: fn(u32) -> Vec<u8>,
) {
    let mut group_dir = Vec::with_capacity(6 + sizes.len() * 14);
    group_dir.extend_from_slice(&0u16.to_le_bytes());
    group_dir.extend_from_slice(&1u16.to_le_bytes());
    group_dir.extend_from_slice(&(sizes.len() as u16).to_le_bytes());

    for &size in sizes {
        let icon_id = *next_icon_id;
        *next_icon_id += 1;
        let dib = render_fn(size);
        write_res_entry(res, RT_ICON, icon_id, 0x0409, 0x1010, &dib);

        let dim_byte = if size >= 256 { 0u8 } else { size as u8 };
        group_dir.push(dim_byte);
        group_dir.push(dim_byte);
        group_dir.push(0);
        group_dir.push(0);
        group_dir.extend_from_slice(&1u16.to_le_bytes());
        group_dir.extend_from_slice(&32u16.to_le_bytes());
        group_dir.extend_from_slice(&(dib.len() as u32).to_le_bytes());
        group_dir.extend_from_slice(&icon_id.to_le_bytes());
    }

    write_res_entry(res, RT_GROUP_ICON, group_id, 0x0409, 0x1030, &group_dir);
}

/// Renders a Windows 11-style image document icon: clean light rounded photo frame with a
/// scenic sky/sun/mountains preview inside, branded with a dark-glass Vitro V-prism badge
/// in the bottom-right corner.
fn render_vitro_document_icon_dib(size: u32) -> Vec<u8> {
    let s = size as usize;
    let mask_row_bytes = (s.div_ceil(32)) * 4;
    let pixel_bytes = s * s * 4;
    let mask_bytes = mask_row_bytes * s;
    let mut out = Vec::with_capacity(40 + pixel_bytes + mask_bytes);

    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(size as i32).to_le_bytes());
    out.extend_from_slice(&((size * 2) as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&((pixel_bytes + mask_bytes) as u32).to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());

    let fsize = size as f32;
    let aa = (1.25 / fsize).max(0.015);

    for row in (0..size).rev() {
        let py = (row as f32 + 0.5) / fsize; // 0 (top) .. 1 (bottom)
        for col in 0..size {
            let px = (col as f32 + 0.5) / fsize; // 0 (left) .. 1 (right)

            // 1. Main white rounded photo-card sheet (slightly left-top shifted to leave room for corner badge)
            let card_d = sd_rounded_box(px - 0.45, py - 0.47, 0.37, 0.40, 0.09);
            let card_cov = (0.5 - card_d / aa).clamp(0.0, 1.0);

            let mut r = 0.0f32;
            let mut g = 0.0f32;
            let mut b = 0.0f32;
            let mut a = 0.0f32;

            if card_cov > 0.001 {
                // Soft cool-white paper card base
                let mut cr = 242.0 - py * 14.0;
                let mut cg = 246.0 - py * 12.0;
                let mut cb = 252.0 - py * 8.0;

                // Subtle cool border on card edge
                let border = (1.0 - (card_d + aa * 1.1).abs() / (aa * 1.3)).clamp(0.0, 1.0);
                cr = cr * (1.0 - border * 0.25) + 140.0 * (border * 0.25);
                cg = cg * (1.0 - border * 0.25) + 152.0 * (border * 0.25);
                cb = cb * (1.0 - border * 0.25) + 172.0 * (border * 0.25);

                // 2. Inner scenic photo window (Windows Photos-style landscape)
                let pic_d = sd_rounded_box(px - 0.45, py - 0.45, 0.29, 0.28, 0.05);
                let pic_cov = (0.5 - pic_d / aa).clamp(0.0, 1.0);
                if pic_cov > 0.001 {
                    let sky_t = ((py - 0.17) / 0.56).clamp(0.0, 1.0);
                    // Crisp azure-to-periwinkle sky gradient
                    let mut pr = 64.0 + sky_t * 60.0;
                    let mut pg = 158.0 + sky_t * 58.0;
                    let mut pb = 242.0 + sky_t * 10.0;

                    // Warm sun disc in upper-left of photo
                    let sun_d = (px - 0.30).hypot(py - 0.31) - 0.068;
                    let sun_cov = (0.5 - sun_d / aa).clamp(0.0, 1.0);
                    if sun_cov > 0.0 {
                        pr = pr * (1.0 - sun_cov) + 255.0 * sun_cov;
                        pg = pg * (1.0 - sun_cov) + 224.0 * sun_cov;
                        pb = pb * (1.0 - sun_cov) + 120.0 * sun_cov;
                    }

                    // Back mountain peak (right-center, deep teal-indigo)
                    let m2_y = 0.45 + (px - 0.56).abs() * 0.85;
                    let m2_cov = ((py - m2_y) / aa + 0.5).clamp(0.0, 1.0);
                    if m2_cov > 0.0 {
                        pr = pr * (1.0 - m2_cov) + 46.0 * m2_cov;
                        pg = pg * (1.0 - m2_cov) + 92.0 * m2_cov;
                        pb = pb * (1.0 - m2_cov) + 148.0 * m2_cov;
                    }

                    // Front mountain peak (left-center, rich slate-blue)
                    let m1_y = 0.49 + (px - 0.36).abs() * 0.92;
                    let m1_cov = ((py - m1_y) / aa + 0.5).clamp(0.0, 1.0);
                    if m1_cov > 0.0 {
                        pr = pr * (1.0 - m1_cov) + 28.0 * m1_cov;
                        pg = pg * (1.0 - m1_cov) + 56.0 * m1_cov;
                        pb = pb * (1.0 - m1_cov) + 104.0 * m1_cov;
                    }

                    cr = cr * (1.0 - pic_cov) + pr * pic_cov;
                    cg = cg * (1.0 - pic_cov) + pg * pic_cov;
                    cb = cb * (1.0 - pic_cov) + pb * pic_cov;
                }

                r = cr;
                g = cg;
                b = cb;
                a = card_cov;
            }

            // 3. Bottom-right Vitro V-prism badge (clean dark obsidian rounded tile + glowing V)
            let bx = 0.72;
            let by = 0.72;
            let b_half = 0.22;
            let badge_d = sd_rounded_box(px - bx, py - by, b_half, b_half, 0.07);
            let badge_cov = (0.5 - badge_d / aa).clamp(0.0, 1.0);
            if badge_cov > 0.001 {
                let lnx = (px - bx) / b_half;
                let lny = (py - by) / b_half;
                let grad = (1.0 - (lny + 1.0) * 0.5).clamp(0.0, 1.0);
                let mut br = 18.0 + grad * 20.0;
                let mut bg = 22.0 + grad * 24.0;
                let mut bb = 36.0 + grad * 36.0;

                // Subtle cyan-white glass rim on badge
                let rim = (1.0 - (badge_d + aa * 1.1).abs() / (aa * 1.4)).clamp(0.0, 1.0);
                br += rim * 145.0;
                bg += rim * 185.0;
                bb += rim * 235.0;

                // Luminous V glyph inside badge
                let d_v = dist_segment(lnx, lny, -0.45, -0.38, 0.0, 0.44)
                    .min(dist_segment(lnx, lny, 0.45, -0.38, 0.0, 0.44));
                let v_cov = ((0.16 - d_v) / (aa / b_half * 1.4) + 0.5).clamp(0.0, 1.0);
                if v_cov > 0.0 {
                    let t = ((lnx + 0.5) * 0.65 + (lny + 0.4) * 0.35).clamp(0.0, 1.0);
                    let vr = 82.0 + t * 125.0;
                    let vg = 228.0 - t * 60.0;
                    let vb = 255.0;
                    br = br * (1.0 - v_cov) + vr * v_cov;
                    bg = bg * (1.0 - v_cov) + vg * v_cov;
                    bb = bb * (1.0 - v_cov) + vb * v_cov;
                }

                // Composite badge over card
                let out_a = badge_cov + a * (1.0 - badge_cov);
                if out_a > 1e-4 {
                    r = (br * badge_cov + r * a * (1.0 - badge_cov)) / out_a;
                    g = (bg * badge_cov + g * a * (1.0 - badge_cov)) / out_a;
                    b = (bb * badge_cov + b * a * (1.0 - badge_cov)) / out_a;
                    a = out_a;
                }
            }

            out.push(b.round().clamp(0.0, 255.0) as u8);
            out.push(g.round().clamp(0.0, 255.0) as u8);
            out.push(r.round().clamp(0.0, 255.0) as u8);
            out.push((a * 255.0).round().clamp(0.0, 255.0) as u8);
        }
    }

    out.resize(out.len() + mask_bytes, 0);
    out
}

fn sd_rounded_box(px: f32, py: f32, hx: f32, hy: f32, r: f32) -> f32 {
    let qx = px.abs() - (hx - r);
    let qy = py.abs() - (hy - r);
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
}

fn dist_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let pax = px - ax;
    let pay = py - ay;
    let bax = bx - ax;
    let bay = by - ay;
    let denom = (bax * bax + bay * bay).max(1e-6);
    let h = ((pax * bax + pay * bay) / denom).clamp(0.0, 1.0);
    (pax - bax * h).hypot(pay - bay * h)
}
