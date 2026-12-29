//! Standalone decode microbenchmark harness for Vitro (`cargo bench -p vitro-decode`).
//!
//! Generates deterministic in-memory fixtures (PNG, JPEG, WebP, GIF, TGA, HDR, EXR,
//! BC7 DDS with full mip chain) and measures decode latency (`ns/iter`, `ms`, MP/s).
//! Output format matches `.github/workflows/bench.yml` summary extraction patterns.

use std::io::Cursor;
use std::time::Instant;

use vitro_core::{ImageSourceFormat, PixelFormat};
use vitro_decode::{probe_pixel, HybridDecoder, ImageDecoder};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let filter = args
        .iter()
        .find(|a| !a.starts_with('-'))
        .map(String::as_str);

    let decoder = HybridDecoder::new();

    // Generate deterministic 512x512 fixtures (~0.26 MP each, fast enough for CI + realistic SIMD load)
    let w = 512u32;
    let h = 512u32;
    let rgba = make_gradient_rgba(w, h);

    let png_bytes = make_png(w, h, &rgba);
    let jpeg_bytes = make_baseline_jpeg(w as u16, h as u16);
    let webp_bytes = make_webp_lossless(w, h, &rgba);
    let gif_bytes = make_gif(256, 256);
    let tga_bytes = make_tga_32(w, h, &rgba);
    let bmp_bytes = make_bmp_24(w, h, &rgba);
    let hdr_bytes = make_radiance_hdr(w, h);
    let exr_bytes = make_exr(256, 256);
    let dds_bc7_bytes = make_bc7_dds_with_mips(w, h);

    println!("Vitro Decode Microbenchmarks ({w}x{h} synthetic corpus)");
    println!("==========================================================================");

    let cases: &[(&str, &[u8], ImageSourceFormat, u32, usize)] = &[
        (
            "decode_jpeg_512x512_simd",
            &jpeg_bytes,
            ImageSourceFormat::Jpeg,
            w * h,
            60,
        ),
        (
            "decode_png_512x512_rgba8",
            &png_bytes,
            ImageSourceFormat::Png,
            w * h,
            40,
        ),
        (
            "decode_webp_512x512_lossless",
            &webp_bytes,
            ImageSourceFormat::WebP,
            w * h,
            40,
        ),
        (
            "decode_gif_256x256_3frames",
            &gif_bytes,
            ImageSourceFormat::Gif,
            256 * 256 * 3,
            25,
        ),
        (
            "decode_bmp_512x512_24bpp",
            &bmp_bytes,
            ImageSourceFormat::Bmp,
            w * h,
            80,
        ),
        (
            "decode_tga_512x512_32bpp",
            &tga_bytes,
            ImageSourceFormat::Tga,
            w * h,
            80,
        ),
        (
            "decode_hdr_512x512_rgbe_f16",
            &hdr_bytes,
            ImageSourceFormat::Hdr,
            w * h,
            25,
        ),
        (
            "decode_exr_256x256_f16",
            &exr_bytes,
            ImageSourceFormat::Exr,
            256 * 256,
            20,
        ),
        (
            "decode_dds_512x512_bc7_10mips",
            &dds_bc7_bytes,
            ImageSourceFormat::Dds,
            w * h,
            200,
        ),
    ];

    for &(name, data, hint, pixels, iters) in cases {
        if let Some(f) = filter {
            if !name.contains(f) {
                continue;
            }
        }
        run_bench(name, iters, pixels, || {
            let img = decoder
                .decode_bytes(data, hint, false)
                .expect("benchmark fixture decode failed");
            std::hint::black_box(img.width);
            std::hint::black_box(img.mips.len());
        });
    }

    // Also benchmark zero-stall single-block BC7 pixel probe
    if filter.is_none_or(|f| "probe_bc7_single_block".contains(f)) {
        let bc7_img = decoder
            .decode_bytes(&dds_bc7_bytes, ImageSourceFormat::Dds, false)
            .expect("BC7 decode");
        run_bench("probe_bc7_single_block", 10_000, 1, || {
            let sample = probe_pixel(&bc7_img, 123, 234, 0).expect("probe");
            std::hint::black_box(sample.rgba_u8);
        });
    }
}

fn run_bench<F: FnMut()>(name: &str, iters: usize, pixels: u32, mut f: F) {
    println!("Benchmarking {name}");

    // Warmup
    let warmup = (iters / 10).clamp(2, 10);
    for _ in 0..warmup {
        f();
    }

    let mut samples_ns = Vec::with_capacity(iters);
    for _ in 0..iters {
        let start = Instant::now();
        f();
        samples_ns.push(start.elapsed().as_nanos() as u64);
    }
    samples_ns.sort_unstable();

    let min_ns = samples_ns[0];
    let med_ns = samples_ns[samples_ns.len() / 2];
    let max_ns = samples_ns[samples_ns.len() - 1];
    let mp_per_sec = if med_ns > 0 && pixels > 1 {
        (pixels as f64) / (med_ns as f64 / 1_000.0)
    } else {
        0.0
    };

    if pixels > 1 {
        println!(
            "bench: {name:<32} ... {med_ns:>10} ns/iter  time: [{:.3} ms {:.3} ms {:.3} ms]  ({mp_per_sec:.1} MP/s)",
            min_ns as f64 / 1e6,
            med_ns as f64 / 1e6,
            max_ns as f64 / 1e6,
        );
    } else {
        println!(
            "bench: {name:<32} ... {med_ns:>10} ns/iter  time: [{min_ns} ns {med_ns} ns {max_ns} ns]"
        );
    }
}

fn make_gradient_rgba(w: u32, h: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            out.push(((x * 255) / w.max(1)) as u8);
            out.push(((y * 255) / h.max(1)) as u8);
            out.push(((x ^ y) & 0xFF) as u8);
            out.push(255);
        }
    }
    out
}

fn make_png(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, w, h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().expect("png header");
        writer.write_image_data(rgba).expect("png data");
    }
    out
}

fn make_webp_lossless(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let enc = image_webp::WebPEncoder::new(&mut out);
    enc.encode(rgba, w, h, image_webp::ColorType::Rgba8)
        .expect("webp encode");
    out
}

fn make_gif(w: u16, h: u16) -> Vec<u8> {
    let mut out = Vec::new();
    let palette = [255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 0];
    {
        let mut enc = gif::Encoder::new(&mut out, w, h, &palette).expect("gif enc");
        enc.set_repeat(gif::Repeat::Infinite).expect("gif repeat");
        for idx in 0..3u8 {
            let frame = gif::Frame {
                width: w,
                height: h,
                delay: 5,
                buffer: std::borrow::Cow::Owned(vec![idx; (w as usize) * (h as usize)]),
                ..Default::default()
            };
            enc.write_frame(&frame).expect("gif frame");
        }
    }
    out
}

fn make_bmp_24(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    let row_stride = ((w * 3).div_ceil(4)) * 4;
    let pixel_bytes = row_stride * h;
    let file_size = 54 + pixel_bytes;
    let mut out = Vec::with_capacity(file_size as usize);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&file_size.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&54u32.to_le_bytes());
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(w as i32).to_le_bytes());
    out.extend_from_slice(&(h as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&24u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&pixel_bytes.to_le_bytes());
    out.extend_from_slice(&[0u8; 16]);
    for y in (0..h).rev() {
        for x in 0..w {
            let i = ((y * w + x) * 4) as usize;
            out.push(rgba[i + 2]);
            out.push(rgba[i + 1]);
            out.push(rgba[i]);
        }
        let pad = (row_stride - w * 3) as usize;
        out.extend(std::iter::repeat_n(0u8, pad));
    }
    out
}

fn make_tga_32(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(18 + rgba.len());
    out.extend_from_slice(&[
        0,
        0,
        2,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        (w & 0xFF) as u8,
        ((w >> 8) & 0xFF) as u8,
        (h & 0xFF) as u8,
        ((h >> 8) & 0xFF) as u8,
        32,
        0x28,
    ]);
    for px in rgba.as_chunks::<4>().0 {
        out.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
    }
    out
}

fn make_radiance_hdr(w: u32, h: u32) -> Vec<u8> {
    let mut out = format!("#?RADIANCE\nFORMAT=32-bit_rle_rgbe\n\n-Y {h} +X {w}\n").into_bytes();
    out.reserve((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let r = ((x * 255) / w.max(1)) as u8;
            let g = ((y * 255) / h.max(1)) as u8;
            let b = 128u8;
            let e = 129u8; // 2^1 exposure
            out.extend_from_slice(&[r, g, b, e]);
        }
    }
    out
}

fn make_exr(w: u32, h: u32) -> Vec<u8> {
    use exr::prelude::*;
    let mut out = Vec::new();
    let image = Image::from_channels(
        (w as usize, h as usize),
        SpecificChannels::rgba(|pos: Vec2<usize>| {
            let r = (pos.x() as f32 / w as f32) * 2.0;
            let g = (pos.y() as f32 / h as f32) * 2.0;
            let b = 0.5f32;
            let a = 1.0f32;
            (r, g, b, a)
        }),
    );
    image
        .write()
        .to_buffered(Cursor::new(&mut out))
        .expect("exr encode");
    out
}

fn make_bc7_dds_with_mips(w: u32, h: u32) -> Vec<u8> {
    let mip_count = (w.max(h).ilog2() + 1).max(1);
    let mut dds = ddsfile::Dds::new_dxgi(ddsfile::NewDxgiParams {
        height: h,
        width: w,
        depth: None,
        format: ddsfile::DxgiFormat::BC7_UNorm_sRGB,
        mipmap_levels: Some(mip_count),
        array_layers: None,
        caps2: None,
        is_cubemap: false,
        resource_dimension: ddsfile::D3D10ResourceDimension::Texture2D,
        alpha_mode: ddsfile::AlphaMode::Straight,
    })
    .expect("dds create");

    // Mode 6 BC7 block encoding solid orange-coral RGBA (254, 128, 64, 255)
    let block = encode_bc7_mode6_solid(254, 128, 64, 255);
    let data = dds.get_mut_data(0).expect("dds mip buffer");
    for chunk in data.as_chunks_mut::<16>().0 {
        chunk.copy_from_slice(&block);
    }

    let mut out = Vec::new();
    dds.write(&mut out).expect("dds write");
    let _ = PixelFormat::Bc7UnormSrgb;
    out
}

fn encode_bc7_mode6_solid(r: u8, g: u8, b: u8, a: u8) -> [u8; 16] {
    let mut val: u128 = 0;
    let mut pos = 0u32;
    let mut push = |bits: u32, n: u32| {
        val |= ((bits as u128) & ((1u128 << n) - 1)) << pos;
        pos += n;
    };
    push(1 << 6, 7); // Mode 6
    let r7 = (r >> 1) as u32;
    let g7 = (g >> 1) as u32;
    let b7 = (b >> 1) as u32;
    let a7 = (a >> 1) as u32;
    let p = (a & 1) as u32;
    push(r7, 7);
    push(r7, 7);
    push(g7, 7);
    push(g7, 7);
    push(b7, 7);
    push(b7, 7);
    push(a7, 7);
    push(a7, 7);
    push(p, 1);
    push(p, 1);
    val.to_le_bytes()
}

fn make_baseline_jpeg(w: u16, h: u16) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&[0xFF, 0xD8]);
    // DQT (table 0, all 1s)
    out.extend_from_slice(&[0xFF, 0xDB, 0x00, 0x43, 0x00]);
    out.extend_from_slice(&[1u8; 64]);
    // SOF0: 8-bit, 3 components 4:4:4
    out.extend_from_slice(&[
        0xFF,
        0xC0,
        0x00,
        0x11,
        0x08,
        (h >> 8) as u8,
        (h & 0xFF) as u8,
        (w >> 8) as u8,
        (w & 0xFF) as u8,
        0x03,
        0x01,
        0x11,
        0x00,
        0x02,
        0x11,
        0x00,
        0x03,
        0x11,
        0x00,
    ]);
    // DHT DC table 0: single symbol cat 0 with 1-bit code `0` (leaves all-1s code unused per JPEG spec)
    let mut dc_bits = [0u8; 16];
    dc_bits[0] = 1;
    out.extend_from_slice(&[0xFF, 0xC4, 0x00, 20, 0x00]);
    out.extend_from_slice(&dc_bits);
    out.push(0x00);
    // DHT AC table 0: single EOB symbol 0x00 with 1-bit code `0`
    let mut ac_bits = [0u8; 16];
    ac_bits[0] = 1;
    out.extend_from_slice(&[0xFF, 0xC4, 0x00, 20, 0x10]);
    out.extend_from_slice(&ac_bits);
    out.push(0x00);
    // SOS
    out.extend_from_slice(&[
        0xFF, 0xDA, 0x00, 0x0C, 0x03, 0x01, 0x00, 0x02, 0x00, 0x03, 0x00, 0x00, 0x3F, 0x00,
    ]);

    // Each 4:4:4 MCU = 3 components * (1-bit DC cat 0 + 1-bit AC EOB) = 6 zero bits
    let mcu_count = ((w as usize).div_ceil(8)) * ((h as usize).div_ceil(8));
    let total_bits = mcu_count * 6;
    let total_bytes = total_bits.div_ceil(8);
    out.extend(std::iter::repeat_n(0u8, total_bytes));
    out.extend_from_slice(&[0xFF, 0xD9]);
    out
}
