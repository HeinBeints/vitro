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

    // Generate crisp multi-resolution RGBA frosted-glass Vitro prism icons (32x32 and 64x64).
    let sizes: &[u32] = &[32, 64];
    let mut group_dir = Vec::with_capacity(6 + sizes.len() * 14);
    // GRPICONDIR header: reserved=0, type=1 (icon), count=sizes.len()
    group_dir.extend_from_slice(&0u16.to_le_bytes());
    group_dir.extend_from_slice(&1u16.to_le_bytes());
    group_dir.extend_from_slice(&(sizes.len() as u16).to_le_bytes());

    for (idx, &size) in sizes.iter().enumerate() {
        let icon_id = (idx + 1) as u16;
        let dib = render_vitro_icon_dib(size);
        write_res_entry(&mut res, RT_ICON, icon_id, 0x0409, 0x1010, &dib);

        // GRPICONDIRENTRY (14 bytes)
        let dim_byte = if size >= 256 { 0u8 } else { size as u8 };
        group_dir.push(dim_byte); // bWidth
        group_dir.push(dim_byte); // bHeight
        group_dir.push(0); // bColorCount
        group_dir.push(0); // bReserved
        group_dir.extend_from_slice(&1u16.to_le_bytes()); // wPlanes
        group_dir.extend_from_slice(&32u16.to_le_bytes()); // wBitCount
        group_dir.extend_from_slice(&(dib.len() as u32).to_le_bytes()); // dwBytesInRes
        group_dir.extend_from_slice(&icon_id.to_le_bytes()); // nID
    }

    write_res_entry(&mut res, RT_GROUP_ICON, 1, 0x0409, 0x1030, &group_dir);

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

fn dist_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let pax = px - ax;
    let pay = py - ay;
    let bax = bx - ax;
    let bay = by - ay;
    let denom = (bax * bax + bay * bay).max(1e-6);
    let h = ((pax * bax + pay * bay) / denom).clamp(0.0, 1.0);
    (pax - bax * h).hypot(pay - bay * h)
}
