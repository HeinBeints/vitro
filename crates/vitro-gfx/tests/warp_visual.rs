//! Headless Direct3D 11 WARP Visual & Compute Regression Test Suite.
//!
//! Runs automatically on GPU-less CI runners (`windows-latest` with `D3D_DRIVER_TYPE_WARP`),
//! verifying Phase 0 isolation, SDR/HDR rendering, Dual-Kawase glass HUD + Direct2D text,
//! RGBA/Luma channel swizzles, >=600% pixel grid, 3x3 seamless tiling, direct BCn mip-chain
//! VRAM upload & scrubbing, and `CSHistogram` exact bin sums.

#![cfg(windows)]

use std::path::PathBuf;

use vitro_core::{
    AlphaBackdrop, AppState, ChannelMode, ColorSpaceInfo, DecodedImage, ImageSourceFormat,
    MipLevel, PixelFormat, PixelSample, ToastKind, ToneMapMode, Viewport, VitroConfig,
};
use vitro_gfx::{D3D11Renderer, HudControl, VitroRenderer};

fn f32_to_f16(val: f32) -> u16 {
    let bits = val.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xFF) as i32 - 127 + 15;
    let frac = bits & 0x007F_FFFF;

    if exp <= 0 {
        sign
    } else if exp >= 31 {
        sign | 0x7C00
    } else {
        sign | ((exp as u16) << 10) | ((frac >> 13) as u16)
    }
}

fn make_rgba8_unorm(w: u32, h: u32, pixels: Vec<u8>) -> DecodedImage {
    DecodedImage {
        width: w,
        height: h,
        format: PixelFormat::Rgba8Unorm,
        container: ImageSourceFormat::Png,
        mips: vec![MipLevel {
            width: w,
            height: h,
            row_pitch: w * 4,
            data: pixels,
        }],
        color_space: ColorSpaceInfo::srgb(),
        has_alpha: true,
        file_size_bytes: (w * h * 4) as u64,
        source_path: Some(PathBuf::from("fixture_rgba8.png")),
        is_preview: false,
        animation: None,
        exif: None,
    }
}

fn make_rgba16f_solid(w: u32, h: u32, rgba: [f32; 4]) -> DecodedImage {
    let mut data = Vec::with_capacity((w * h * 8) as usize);
    let r = f32_to_f16(rgba[0]).to_le_bytes();
    let g = f32_to_f16(rgba[1]).to_le_bytes();
    let b = f32_to_f16(rgba[2]).to_le_bytes();
    let a = f32_to_f16(rgba[3]).to_le_bytes();
    for _ in 0..(w * h) {
        data.extend_from_slice(&r);
        data.extend_from_slice(&g);
        data.extend_from_slice(&b);
        data.extend_from_slice(&a);
    }
    DecodedImage {
        width: w,
        height: h,
        format: PixelFormat::Rgba16Float,
        container: ImageSourceFormat::Exr,
        mips: vec![MipLevel {
            width: w,
            height: h,
            row_pitch: w * 8,
            data,
        }],
        color_space: ColorSpaceInfo::linear_hdr(),
        has_alpha: true,
        file_size_bytes: (w * h * 8) as u64,
        source_path: Some(PathBuf::from("fixture_hdr.exr")),
        is_preview: false,
        animation: None,
        exif: None,
    }
}

fn pixel_at(buf: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
    let idx = ((y * w + x) * 4) as usize;
    [buf[idx], buf[idx + 1], buf[idx + 2], buf[idx + 3]]
}

#[test]
fn phase0_lazy_isolation_and_sdr_scaling() {
    let mut renderer = D3D11Renderer::new_warp_offscreen(256, 256, false).expect("WARP init");
    assert!(renderer.is_warp());
    assert!(!renderer.is_phase1_ready(), "Phase 0 must NOT init HUD/D2D");
    assert!(
        !renderer.is_phase2_ready(),
        "Phase 0 must NOT init Option 2 Inspector"
    );

    let mut px = Vec::with_capacity(128 * 128 * 4);
    for _ in 0..(128 * 128) {
        px.extend_from_slice(&[200, 100, 50, 255]);
    }
    let img = DecodedImage::from_rgba8(128, 128, px, ImageSourceFormat::Png, false);

    let mut state = AppState::new(VitroConfig::default(), Viewport::new(256.0, 256.0), 96);
    state.on_image_loaded(&img, true);

    renderer.upload_image(&img).expect("upload");
    renderer.render_frame(&state).expect("phase 0 render");

    assert!(
        !renderer.is_phase1_ready(),
        "Phase 1 must remain uninitialized until explicitly hydrated"
    );
    assert!(
        !renderer.is_phase2_ready(),
        "Phase 2 must remain 0ms/uninitialized on standard SDR PNG"
    );

    let frame = renderer.readback_rgba8().expect("readback");
    // Outside 128x128 centered image -> default Discord Dark graphite backdrop (#1E1F22)
    assert_eq!(pixel_at(&frame, 256, 8, 8), [30, 31, 34, 255]);
    // Inside image -> exact sRGB roundtrip
    let center = pixel_at(&frame, 256, 128, 128);
    assert!((center[0] as i32 - 200).abs() <= 2, "center={center:?}");
    assert!((center[1] as i32 - 100).abs() <= 2, "center={center:?}");
    assert!((center[2] as i32 - 50).abs() <= 2, "center={center:?}");
    assert_eq!(center[3], 255);
}

#[test]
fn alpha_backdrop_modes_all_four() {
    let mut renderer = D3D11Renderer::new_warp_offscreen(128, 128, false).expect("WARP init");
    let mut px = Vec::with_capacity(64 * 64 * 4);
    for _ in 0..(64 * 64) {
        px.extend_from_slice(&[255, 0, 0, 128]);
    }
    let img = make_rgba8_unorm(64, 64, px);

    let mut state = AppState::new(VitroConfig::default(), Viewport::new(128.0, 128.0), 96);
    state.on_image_loaded(&img, true);
    renderer.upload_image(&img).expect("upload");

    // 1. Acrylic premultiplied transparent
    state.hud.backdrop = AlphaBackdrop::Acrylic;
    renderer.render_frame(&state).expect("acrylic");
    let f = renderer.readback_rgba8().unwrap();
    let p = pixel_at(&f, 128, 64, 64);
    assert!(
        (p[0] as i32 - 128).abs() <= 2 && p[1] == 0 && (p[3] as i32 - 128).abs() <= 2,
        "p={p:?}"
    );

    // 2. Checkerboard (12px cells at 96 DPI -> cell(36, 36) vs cell(48, 36) alternate)
    state.hud.backdrop = AlphaBackdrop::Checkerboard;
    renderer.render_frame(&state).expect("checker");
    let f = renderer.readback_rgba8().unwrap();
    let c0 = pixel_at(&f, 128, 38, 38);
    let c1 = pixel_at(&f, 128, 50, 38);
    assert_eq!(c0[3], 255);
    assert_eq!(c1[3], 255);
    assert!(
        (c0[1] as i32 - c1[1] as i32).abs() >= 4,
        "checkerboard cells should alternate: c0={c0:?}, c1={c1:?}"
    );

    // 3. Solid Dark vs 4. Solid Light
    state.hud.backdrop = AlphaBackdrop::Dark;
    renderer.render_frame(&state).expect("dark");
    let dark = pixel_at(&renderer.readback_rgba8().unwrap(), 128, 64, 64);

    state.hud.backdrop = AlphaBackdrop::Light;
    renderer.render_frame(&state).expect("light");
    let light = pixel_at(&renderer.readback_rgba8().unwrap(), 128, 64, 64);

    assert_eq!(dark[3], 255);
    assert_eq!(light[3], 255);
    assert!(
        light[1] > dark[1] + 80 && light[2] > dark[2] + 80,
        "light backdrop should brighten green/blue through 50% alpha: dark={dark:?}, light={light:?}"
    );
}

#[test]
fn dual_kawase_glass_hud_and_d2d_overlay() {
    let (w, h) = (720u32, 540u32);
    let mut renderer = D3D11Renderer::new_warp_offscreen(w, h, false).expect("WARP init");
    renderer.init_phase1_hud().expect("Phase 1 HUD init");
    assert!(renderer.is_phase1_ready());

    // Vibrant alternating 4px red/cyan stripes across full viewport to test Dual-Kawase blur clearly.
    let mut px = Vec::with_capacity((w * h * 4) as usize);
    for _y in 0..h {
        for x in 0..w {
            if (x / 4) % 2 == 0 {
                px.extend_from_slice(&[240, 30, 50, 255]);
            } else {
                px.extend_from_slice(&[30, 220, 240, 255]);
            }
        }
    }
    let img = make_rgba8_unorm(w, h, px);

    let mut state = AppState::new(
        VitroConfig::default(),
        Viewport::new(w as f32, h as f32),
        96,
    );
    state.on_image_loaded(&img, true);
    state.hud.visible = true;
    state.hud.opacity = 1.0;
    state.hud.show_toast("Copied #5CE1E6FF", ToastKind::Success);
    if let Some(t) = &mut state.hud.active_toast {
        t.opacity = 1.0;
    }
    state.inspector.open_drawer();
    state.inspector.drawer_slide = 1.0;
    state.inspector.cursor_probe = Some(PixelSample {
        x: 120,
        y: 80,
        rgba_u8: [92, 225, 230, 255],
        rgba_f32: [0.36, 0.88, 0.90, 1.0],
        is_hdr: false,
    });

    renderer.upload_image(&img).expect("upload");
    let hist = renderer.compute_histogram(0.0).expect("histogram");
    state.inspector.histogram = Some(hist);

    renderer.render_frame(&state).expect("render HUD + Drawer");
    let frame = renderer.readback_rgba8().expect("readback");

    // 1. Verify Dual-Kawase blur reduces high-frequency stripe contrast inside Inspector drawer
    //    vs raw unobstructed canvas stripes.
    let stripe_diff = |y: u32, x0: u32, x1: u32| -> f32 {
        let mut sum = 0.0f32;
        let mut count = 0u32;
        for x in x0..x1.saturating_sub(4) {
            let a = pixel_at(&frame, w, x, y);
            let b = pixel_at(&frame, w, x + 4, y);
            sum += (a[0] as f32 - b[0] as f32).abs();
            count += 1;
        }
        sum / count.max(1) as f32
    };
    let raw_contrast = stripe_diff(240, 40, 260);
    let drawer = renderer
        .hud_layout()
        .inspector_drawer
        .expect("drawer layout");
    let glass_contrast = stripe_diff(
        (drawer.y + drawer.h - 24.0) as u32,
        (drawer.x + 20.0) as u32,
        (drawer.right() - 20.0) as u32,
    );
    assert!(
        raw_contrast > 150.0 && glass_contrast < raw_contrast * 0.35,
        "Dual-Kawase glass must smoothly blur background stripes: raw={raw_contrast:.1}, glass={glass_contrast:.1}"
    );

    // 2. Verify directional 1px top-lit specular glass rim on Top Pill is brighter than bottom rim.
    let top_pill = renderer.hud_layout().top_pill.expect("top pill layout");
    let avg_luma = |y: u32| -> f32 {
        let x0 = (top_pill.x + 30.0) as u32;
        let x1 = (top_pill.right() - 30.0) as u32;
        let mut sum = 0.0f32;
        for x in x0..x1 {
            let p = pixel_at(&frame, w, x, y);
            sum += 0.2126 * p[0] as f32 + 0.7152 * p[1] as f32 + 0.0722 * p[2] as f32;
        }
        sum / (x1 - x0).max(1) as f32
    };
    let top_rim_luma = avg_luma(top_pill.y.round() as u32);
    let bot_rim_luma = avg_luma((top_pill.bottom().round() as u32).saturating_sub(1));
    assert!(
        top_rim_luma > bot_rim_luma + 5.0,
        "top specular rim must be brighter than bottom edge: top={top_rim_luma:.1}, bottom={bot_rim_luma:.1}"
    );

    // 3. Verify Direct2D rendered crisp bright typography inside the top pill.
    let mut bright_text_px = 0u32;
    for y in (top_pill.y as u32 + 8)..(top_pill.bottom() as u32 - 8) {
        for x in (top_pill.x as u32 + 12)..(top_pill.x as u32 + 160) {
            let p = pixel_at(&frame, w, x, y);
            if p[0] > 180 && p[1] > 180 && p[2] > 180 {
                bright_text_px += 1;
            }
        }
    }
    assert!(
        bright_text_px > 20,
        "DirectWrite filename text should render crisp bright pixels in top pill (found {bright_text_px})"
    );

    // 4. Verify interactive hit-testing maps key controls cleanly.
    let layout = renderer.hud_layout();
    for ctrl in [
        HudControl::PinButton,
        HudControl::InspectorButton,
        HudControl::ZoomToggle,
        HudControl::ChannelPill(ChannelMode::Red),
        HudControl::EvSlider,
        HudControl::GammaSlider,
        HudControl::ToneMapPill(ToneMapMode::Aces),
    ] {
        let r = layout.control_rect(ctrl).expect("control rect exists");
        let hit = renderer
            .hit_test_hud(r.x + r.w * 0.5, r.y + r.h * 0.5)
            .expect("hit test succeeds");
        assert_eq!(hit.control, ctrl);
    }
}

#[test]
fn inspector_channel_isolation_exact_values() {
    let mut renderer = D3D11Renderer::new_warp_offscreen(64, 64, false).expect("WARP init");
    let mut px = Vec::with_capacity(64 * 64 * 4);
    for _ in 0..(64 * 64) {
        px.extend_from_slice(&[220, 110, 40, 160]);
    }
    let img = make_rgba8_unorm(64, 64, px);

    let mut state = AppState::new(VitroConfig::default(), Viewport::new(64.0, 64.0), 96);
    state.on_image_loaded(&img, true);
    renderer.upload_image(&img).expect("upload");

    let expected_luma = (0.2126_f32 * 220.0 + 0.7152 * 110.0 + 0.0722 * 40.0).round() as i32;
    let cases = [
        (ChannelMode::Red, 220),
        (ChannelMode::Green, 110),
        (ChannelMode::Blue, 40),
        (ChannelMode::Alpha, 160),
        (ChannelMode::Luma, expected_luma),
    ];

    for (mode, expected) in cases {
        state.inspector.channel_mode = mode;
        state.inspector.initialized = true;
        renderer.render_frame(&state).expect("render channel");
        let p = pixel_at(&renderer.readback_rgba8().unwrap(), 64, 32, 32);
        assert_eq!(p[3], 255, "isolated channel {mode:?} must be opaque");
        assert_eq!(
            p[0], p[1],
            "isolated channel {mode:?} must be grayscale: {p:?}"
        );
        assert_eq!(
            p[1], p[2],
            "isolated channel {mode:?} must be grayscale: {p:?}"
        );
        assert!(
            (p[0] as i32 - expected).abs() <= 2,
            "channel {mode:?}: got {}, expected {expected}",
            p[0]
        );
    }
}

#[test]
fn pixel_grid_activates_above_600_percent() {
    let mut renderer = D3D11Renderer::new_warp_offscreen(128, 128, false).expect("WARP init");
    // 16x16 high-contrast checker -> at 800% zoom (8.0x), each texel is 8x8 screen pixels.
    let mut px = Vec::with_capacity(16 * 16 * 4);
    for y in 0..16u32 {
        for x in 0..16u32 {
            let v = if (x + y) % 2 == 0 { 235u8 } else { 25u8 };
            px.extend_from_slice(&[v, v, v, 255]);
        }
    }
    let img = make_rgba8_unorm(16, 16, px);

    let mut state = AppState::new(VitroConfig::default(), Viewport::new(128.0, 128.0), 96);
    state.on_image_loaded(&img, true);
    state.camera.zoom_to_at(8.0, [64.0, 64.0], state.viewport);
    for _ in 0..300 {
        state.camera.tick(1.0 / 240.0, state.viewport);
    }
    assert!((state.camera.zoom() - 8.0).abs() < 0.01);

    renderer.upload_image(&img).expect("upload");
    renderer.render_frame(&state).expect("render 800%");
    let frame = renderer.readback_rgba8().expect("readback");

    // Texel (0,0) spans screen x=[0..8), y=[0..8). Center (4,4) should be exact ~235;
    // boundary pixel (7,4) right on texel edge x=8 should darken visibly due to 1px adaptive grid!
    let bright_center = pixel_at(&frame, 128, 4, 4);
    let bright_edge = pixel_at(&frame, 128, 7, 4);
    let dark_center = pixel_at(&frame, 128, 12, 4);
    let dark_edge = pixel_at(&frame, 128, 8, 4);

    assert!(
        (bright_center[0] as i32 - 235).abs() <= 2,
        "bright_center={bright_center:?}"
    );
    assert!(
        (dark_center[0] as i32 - 25).abs() <= 2,
        "dark_center={dark_center:?}"
    );
    assert!(
        bright_edge[0] + 15 < bright_center[0],
        "1px pixel grid should darken bright texel edge: edge={bright_edge:?}, center={bright_center:?}"
    );
    assert!(
        dark_edge[0] > dark_center[0] + 15,
        "1px adaptive pixel grid should lighten dark texel edge: edge={dark_edge:?}, center={dark_center:?}"
    );
}

#[test]
fn seamless_3x3_tiling_wrap_and_borders() {
    let mut renderer = D3D11Renderer::new_warp_offscreen(192, 192, false).expect("WARP init");
    // 32x32 4-quadrant texture (TL=Red, TR=Green, BL=Blue, BR=Yellow)
    let mut px = Vec::with_capacity(32 * 32 * 4);
    for y in 0..32u32 {
        for x in 0..32u32 {
            let c = match (x >= 16, y >= 16) {
                (false, false) => [240, 20, 20, 255],
                (true, false) => [20, 240, 20, 255],
                (false, true) => [20, 20, 240, 255],
                (true, true) => [240, 240, 20, 255],
            };
            px.extend_from_slice(&c);
        }
    }
    let img = make_rgba8_unorm(32, 32, px);

    let mut state = AppState::new(VitroConfig::default(), Viewport::new(192.0, 192.0), 96);
    state.on_image_loaded(&img, true);
    state.camera.zoom_to_at(2.0, [96.0, 96.0], state.viewport);
    for _ in 0..300 {
        state.camera.tick(1.0 / 240.0, state.viewport);
    }
    state.inspector.tiling_3x3 = true;
    state.inspector.show_tile_seams = true;
    state.inspector.initialized = true;

    renderer.upload_image(&img).expect("upload");
    renderer.render_frame(&state).expect("render 3x3 tiling");
    let frame = renderer.readback_rgba8().expect("readback");

    // Center tile covers [64..128], wrapped left tile covers [0..64], wrapped right tile covers [128..192].
    let center_tl = pixel_at(&frame, 192, 76, 76);
    let left_wrap_tl = pixel_at(&frame, 192, 12, 76);
    let right_wrap_tr = pixel_at(&frame, 192, 180, 76);
    let bot_wrap_bl = pixel_at(&frame, 192, 76, 180);

    assert!(
        center_tl[0] > 220 && center_tl[1] < 40,
        "center_tl={center_tl:?}"
    );
    assert!(
        left_wrap_tl[0] > 220 && left_wrap_tl[1] < 40,
        "left_wrap_tl={left_wrap_tl:?}"
    );
    assert!(
        right_wrap_tr[1] > 220 && right_wrap_tr[0] < 40,
        "right_wrap_tr={right_wrap_tr:?}"
    );
    assert!(
        bot_wrap_bl[2] > 220 && bot_wrap_bl[0] < 40,
        "bot_wrap_bl={bot_wrap_bl:?}"
    );

    // Center-tile hairline border at x = 64 should blend cyan-blue accent on top of red/green seam.
    let seam_px = pixel_at(&frame, 192, 64, 76);
    assert!(
        seam_px[2] > 60,
        "3x3 center-tile boundary hairline should be visible at x=64: seam_px={seam_px:?}"
    );
}

#[test]
fn hdr_float_ev_exposure_and_tonemap_modes() {
    let img = make_rgba16f_solid(32, 32, [4.0, 2.0, 0.5, 1.0]);

    // 1. SDR output surface: verify Clip, Reinhard, ACES, and EV exposure stops
    let mut renderer = D3D11Renderer::new_warp_offscreen(64, 64, false).expect("WARP SDR");
    let mut state = AppState::new(VitroConfig::default(), Viewport::new(64.0, 64.0), 96);
    state.on_image_loaded(&img, true);
    renderer.upload_image(&img).expect("upload HDR");

    state.inspector.tone_map = ToneMapMode::Clip;
    state.inspector.set_ev(0.0);
    renderer.render_frame(&state).expect("clip");
    let clip_p = pixel_at(&renderer.readback_rgba8().unwrap(), 64, 32, 32);
    assert_eq!(clip_p[0], 255);
    assert_eq!(clip_p[1], 255);
    assert!(
        clip_p[2] > 160 && clip_p[2] < 210,
        "linear 0.5 in sRGB ~188, got {clip_p:?}"
    );

    state.inspector.tone_map = ToneMapMode::Reinhard;
    state.inspector.set_ev(-2.0);
    renderer.render_frame(&state).expect("reinhard -2 EV");
    let rein_dark = pixel_at(&renderer.readback_rgba8().unwrap(), 64, 32, 32);

    state.inspector.set_ev(0.0);
    renderer.render_frame(&state).expect("reinhard 0 EV");
    let rein_mid = pixel_at(&renderer.readback_rgba8().unwrap(), 64, 32, 32);

    state.inspector.set_ev(2.0);
    renderer.render_frame(&state).expect("reinhard +2 EV");
    let rein_bright = pixel_at(&renderer.readback_rgba8().unwrap(), 64, 32, 32);

    assert!(
        rein_dark[0] < rein_mid[0] && rein_mid[0] < rein_bright[0],
        "EV exposure must monotonically increase brightness: {rein_dark:?} < {rein_mid:?} < {rein_bright:?}"
    );
    assert!(
        rein_mid[0] > rein_mid[1] && rein_mid[1] > rein_mid[2],
        "Reinhard must preserve highlight order (4.0 > 2.0 > 0.5): {rein_mid:?}"
    );

    state.inspector.tone_map = ToneMapMode::Aces;
    state.inspector.set_ev(0.0);
    renderer.render_frame(&state).expect("aces");
    let aces_p = pixel_at(&renderer.readback_rgba8().unwrap(), 64, 32, 32);
    assert!(
        aces_p[0] > aces_p[1] && aces_p[1] > aces_p[2] && aces_p != rein_mid,
        "ACES filmic curve should differ cleanly from Reinhard: aces={aces_p:?}, rein={rein_mid:?}"
    );

    // 2. HDR scRGB output surface: verify super-white values (> 1.0) pass through intact!
    let mut hdr_renderer = D3D11Renderer::new_warp_offscreen(64, 64, true).expect("WARP scRGB");
    assert!(hdr_renderer.is_scrgb());
    state.monitor_is_hdr = true;
    state.inspector.tone_map = ToneMapMode::Passthrough;
    state.inspector.set_ev(0.0);
    hdr_renderer.upload_image(&img).expect("upload HDR scRGB");
    hdr_renderer.render_frame(&state).expect("render scRGB");
    let hdr_pixels = hdr_renderer.readback_rgba16f().expect("readback 16F");
    let center_hdr = hdr_pixels[32 * 64 + 32];
    assert!(
        (center_hdr[0] - 4.0).abs() < 0.05 && (center_hdr[1] - 2.0).abs() < 0.05,
        "scRGB passthrough must preserve HDR >1.0 linear luminance: {center_hdr:?}"
    );
}

#[test]
fn bc1_and_bc7_direct_vram_mip_chain_upload_and_scrub() {
    let mut renderer = D3D11Renderer::new_warp_offscreen(64, 64, false).expect("WARP init");

    // Helper: solid-color 4x4 BC1 block (RGB565 color0, color1=0, all 16 indices=0 -> exact color0)
    let make_bc1_mip = |w: u32, h: u32, rgb565: u16| -> MipLevel {
        let bx = w.div_ceil(4).max(1);
        let by = h.div_ceil(4).max(1);
        let mut data = Vec::with_capacity((bx * by * 8) as usize);
        let c0 = rgb565.to_le_bytes();
        for _ in 0..(bx * by) {
            data.extend_from_slice(&c0);
            data.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
        }
        MipLevel {
            width: w,
            height: h,
            row_pitch: bx * 8,
            data,
        }
    };

    // 16x16 BC1 with 3 distinct colored mip levels: Mip 0 = Red, Mip 1 = Green, Mip 2 = Blue
    let bc1_dds = DecodedImage {
        width: 16,
        height: 16,
        format: PixelFormat::Bc1Unorm,
        container: ImageSourceFormat::Dds,
        mips: vec![
            make_bc1_mip(16, 16, 0xF800), // Pure Red
            make_bc1_mip(8, 8, 0x07E0),   // Pure Green
            make_bc1_mip(4, 4, 0x001F),   // Pure Blue
        ],
        color_space: ColorSpaceInfo::srgb(),
        has_alpha: false,
        file_size_bytes: 200,
        source_path: Some(PathBuf::from("albedo.dds")),
        is_preview: false,
        animation: None,
        exif: None,
    };

    let mut state = AppState::new(VitroConfig::default(), Viewport::new(64.0, 64.0), 96);
    state.on_image_loaded(&bc1_dds, true);
    state.camera.zoom_to_at(2.0, [32.0, 32.0], state.viewport);
    for _ in 0..300 {
        state.camera.tick(1.0 / 240.0, state.viewport);
    }

    renderer
        .upload_image(&bc1_dds)
        .expect("direct BC1 VRAM upload");

    // Scrub Mip 0 -> Red
    state.inspector.mip_level = 0;
    renderer.render_frame(&state).expect("mip 0");
    let m0 = pixel_at(&renderer.readback_rgba8().unwrap(), 64, 32, 32);
    assert!(
        m0[0] > 230 && m0[1] < 15 && m0[2] < 15,
        "mip 0 should be Red: {m0:?}"
    );

    // Scrub Mip 1 -> Green
    state.inspector.mip_level = 1;
    renderer.render_frame(&state).expect("mip 1");
    let m1 = pixel_at(&renderer.readback_rgba8().unwrap(), 64, 32, 32);
    assert!(
        m1[1] > 230 && m1[0] < 15 && m1[2] < 15,
        "mip 1 should be Green: {m1:?}"
    );

    // Scrub Mip 2 (4x4 texels across 32x32 screen px -> 8px/texel, triggering mip-accurate pixel grid!)
    // Sample interior of Mip 2 texel (2,2) at (36, 36) -> pure Blue, and boundary (32, 32) -> adaptive grid line!
    state.inspector.mip_level = 2;
    renderer.render_frame(&state).expect("mip 2");
    let m2_frame = renderer.readback_rgba8().unwrap();
    let m2_interior = pixel_at(&m2_frame, 64, 36, 36);
    let m2_edge = pixel_at(&m2_frame, 64, 32, 32);
    assert!(
        m2_interior[2] > 240 && m2_interior[0] < 10 && m2_interior[1] < 10,
        "mip 2 texel center should be pure Blue: {m2_interior:?}"
    );
    assert!(
        m2_edge[0] > m2_interior[0] + 15,
        "mip 2 texel boundary at (32,32) should show automatic mip-accurate pixel grid: edge={m2_edge:?}, interior={m2_interior:?}"
    );

    // Also verify direct BC7 multi-mip VRAM upload + draw succeeds cleanly
    let bc7_dds = DecodedImage {
        width: 8,
        height: 8,
        format: PixelFormat::Bc7Unorm,
        container: ImageSourceFormat::Dds,
        mips: vec![
            MipLevel {
                width: 8,
                height: 8,
                row_pitch: 32,
                data: vec![0x40u8; 64], // 2x2 valid BC7 mode-6 blocks
            },
            MipLevel {
                width: 4,
                height: 4,
                row_pitch: 16,
                data: vec![0x40u8; 16], // 1x1 valid BC7 mode-6 block
            },
        ],
        color_space: ColorSpaceInfo::srgb(),
        has_alpha: true,
        file_size_bytes: 80,
        source_path: Some(PathBuf::from("bc7.dds")),
        is_preview: false,
        animation: None,
        exif: None,
    };
    renderer
        .upload_image(&bc7_dds)
        .expect("direct BC7 VRAM upload");
    state.on_image_loaded(&bc7_dds, true);
    renderer.render_frame(&state).expect("render BC7");
}

#[test]
fn compute_shader_histogram_exact_sdr_and_hdr() {
    let mut renderer = D3D11Renderer::new_warp_offscreen(64, 64, false).expect("WARP init");

    // 1. Exact 64x64 SDR RGBA8 quadrant test (4096 pixels total, 1024 per quadrant)
    let mut px = Vec::with_capacity(64 * 64 * 4);
    for y in 0..64u32 {
        for x in 0..64u32 {
            let c = match (x >= 32, y >= 32) {
                (false, false) => [255, 0, 0, 255],   // Red
                (true, false) => [0, 255, 0, 255],    // Green
                (false, true) => [0, 0, 255, 255],    // Blue
                (true, true) => [128, 128, 128, 255], // Mid-gray
            };
            px.extend_from_slice(&c);
        }
    }
    let sdr = make_rgba8_unorm(64, 64, px);
    renderer.upload_image(&sdr).expect("upload SDR");

    let hist = renderer
        .compute_histogram_with_params(0.0, 1.0, ToneMapMode::Passthrough, 0)
        .expect("CSHistogram SDR");

    assert_eq!(hist.total_pixels, 4096);
    assert_eq!(hist.r[255], 1024);
    assert_eq!(hist.r[128], 1024);
    assert_eq!(hist.r[0], 2048);
    assert_eq!(hist.g[255], 1024);
    assert_eq!(hist.g[128], 1024);
    assert_eq!(hist.g[0], 2048);
    assert_eq!(hist.b[255], 1024);
    assert_eq!(hist.b[128], 1024);
    assert_eq!(hist.b[0], 2048);

    // Verify exact Rec.709 Luma bins:
    let luma_r = (0.2126 * 255.0_f32).round() as usize; // 54
    let luma_g = (0.7152 * 255.0_f32).round() as usize; // 182
    let luma_b = (0.0722 * 255.0_f32).round() as usize; // 18
    assert_eq!(hist.luma[luma_r], 1024);
    assert_eq!(hist.luma[luma_g], 1024);
    assert_eq!(hist.luma[luma_b], 1024);
    assert_eq!(hist.luma[128], 1024);

    // 2. HDR float texture respecting EV exposure compensation!
    let hdr = make_rgba16f_solid(32, 32, [0.25, 0.25, 0.25, 1.0]);
    renderer.upload_image(&hdr).expect("upload HDR");

    // At EV = 0.0: linear 0.25 -> sRGB ~0.535 -> bin ~137
    let h_ev0 = renderer
        .compute_histogram_with_params(0.0, 1.0, ToneMapMode::Passthrough, 0)
        .expect("CSHistogram HDR EV 0");
    assert_eq!(h_ev0.total_pixels, 1024);
    let peak_ev0 = h_ev0
        .luma
        .iter()
        .enumerate()
        .max_by_key(|&(_, &c)| c)
        .map(|(i, _)| i)
        .unwrap();
    assert!(
        (130..=142).contains(&peak_ev0),
        "linear 0.25 sRGB bin should be ~137, got {peak_ev0}"
    );

    // At EV = +2.0: linear 0.25 * 2^2 = 1.0 -> sRGB 1.0 -> exact bin 255!
    let h_ev2 = renderer
        .compute_histogram_with_params(2.0, 1.0, ToneMapMode::Passthrough, 0)
        .expect("CSHistogram HDR EV +2");
    assert_eq!(h_ev2.total_pixels, 1024);
    assert_eq!(h_ev2.r[255], 1024);
    assert_eq!(h_ev2.g[255], 1024);
    assert_eq!(h_ev2.b[255], 1024);
    assert_eq!(h_ev2.luma[255], 1024);
}

#[test]
fn glass_hud_showcase_layout_and_visual_check() {
    use vitro_core::ExifSummary;

    let (w, h) = (1280u32, 720u32);
    let mut renderer = D3D11Renderer::new_warp_offscreen(w, h, false).expect("WARP init");
    renderer.init_phase1_hud().expect("Phase 1 HUD init");

    // Rich sunset + teal bokeh gradient photo to showcase Dual-Kawase glass vibrancy & histogram
    let mut px = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        let fy = y as f32 / h as f32;
        for x in 0..w {
            let fx = x as f32 / w as f32;
            let mut r = (0.12 + 0.78 * fx * (1.0 - 0.5 * fy)).clamp(0.0, 1.0);
            let mut g =
                (0.14 + 0.55 * (1.0 - fy) + 0.25 * (fx * std::f32::consts::TAU).sin().abs())
                    .clamp(0.0, 1.0);
            let mut b = (0.28 + 0.65 * (1.0 - fx) * (0.4 + 0.6 * fy)).clamp(0.0, 1.0);

            // Glowing bokeh highlights
            for &(cx, cy, rad, cr, cg, cb) in &[
                (0.28f32, 0.32f32, 0.14f32, 1.0f32, 0.42f32, 0.25f32),
                (0.58, 0.56, 0.18, 0.22, 0.88, 0.96),
                (0.84, 0.28, 0.16, 0.96, 0.78, 0.28),
                (0.82, 0.72, 0.15, 0.76, 0.34, 0.96),
            ] {
                let dx = (fx - cx) * (w as f32 / h as f32);
                let dy = fy - cy;
                let d = (dx * dx + dy * dy).sqrt();
                let glow = ((1.0 - d / rad).clamp(0.0, 1.0)).powf(2.0) * 0.65;
                r = (r + cr * glow).min(1.0);
                g = (g + cg * glow).min(1.0);
                b = (b + cb * glow).min(1.0);
            }
            px.push((r * 255.0) as u8);
            px.push((g * 255.0) as u8);
            px.push((b * 255.0) as u8);
            px.push(255);
        }
    }

    let mut img = DecodedImage::from_rgba8(w, h, px, ImageSourceFormat::Png, false);
    img.file_size_bytes = 4_821_312;
    img.source_path = Some(PathBuf::from("C:\\Photos\\kyoto_twilight_4k.png"));
    img.exif = Some(ExifSummary {
        camera_make: Some("Sony".into()),
        camera_model: Some("ILCE-7M4".into()),
        lens_model: Some("FE 35mm F1.4 GM".into()),
        focal_length_mm: Some(35.0),
        aperture_f: Some(1.4),
        exposure_time: Some("1/250s".into()),
        iso: Some(400),
        ..Default::default()
    });

    let mut state = AppState::new(
        VitroConfig::default(),
        Viewport::new(w as f32, h as f32),
        96,
    );
    state.folder.set_entries(
        (0..42)
            .map(|i| PathBuf::from(format!("photo_{i:02}.png")))
            .collect(),
        Some(2),
    );
    state.on_image_loaded(&img, true);
    state.hud.visible = true;
    state.hud.opacity = 1.0;
    state.hud.pinned_on_top = true;
    state
        .hud
        .show_toast("Copied #5CE1E6FF to clipboard", ToastKind::Success);
    if let Some(t) = &mut state.hud.active_toast {
        t.opacity = 1.0;
    }
    state.inspector.open_drawer();
    state.inspector.drawer_slide = 1.0;
    state.inspector.set_ev(0.35);
    state.inspector.set_gamma(1.0);
    state.inspector.tone_map = ToneMapMode::Aces;
    state.inspector.cursor_probe = Some(PixelSample {
        x: 742,
        y: 403,
        rgba_u8: [92, 225, 230, 255],
        rgba_f32: [0.361, 0.882, 0.902, 1.0],
        is_hdr: false,
    });

    renderer.upload_image(&img).expect("upload");
    let hist = renderer.compute_histogram(0.35).expect("histogram");
    state.inspector.histogram = Some(hist);
    renderer.set_hovered_control(Some(HudControl::ZoomToggle));
    renderer.render_frame(&state).expect("render showcase");

    // Verify none of the major glass chrome/panels overlap each other!
    let layout = renderer.hud_layout();
    let top = layout.top_pill.expect("top title bar");
    let action = layout.action_pill.expect("left action pill");
    let bot = layout.bottom_pill.expect("bottom status bar");
    let toast = layout.toast_pill.expect("toast pill");
    let drawer = layout.inspector_drawer.expect("inspector drawer");
    assert!(
        top.bottom() < drawer.y,
        "top title bar must sit cleanly above open inspector drawer"
    );
    assert!(
        drawer.bottom() < bot.y,
        "bottom status bar must sit cleanly below open inspector drawer"
    );
    assert!(
        action.right() < drawer.x,
        "left action pill must not collide with open inspector drawer"
    );
    assert!(
        toast.bottom() < bot.y,
        "toast must float cleanly above bottom status bar"
    );

    if let Ok(raw_path) = std::env::var("VITRO_SAVE_PREVIEW_RAW") {
        let frame = renderer.readback_rgba8().expect("readback");
        std::fs::write(&raw_path, &frame).expect("write preview raw");
    }
}

#[test]
fn discord_theme_settings_and_keybinds_visual_check() {
    let (w, h) = (1280u32, 720u32);
    let mut renderer = D3D11Renderer::new_warp_offscreen(w, h, false).expect("WARP init");
    renderer.init_phase1_hud().expect("Phase 1 HUD");

    // Centered 640x480 vibrant sample image so Discord Dark canvas margins are visible around it
    let (iw, ih) = (640u32, 480u32);
    let mut px = Vec::with_capacity((iw * ih * 4) as usize);
    for y in 0..ih {
        for x in 0..iw {
            let u = x as f32 / iw as f32;
            let v = y as f32 / ih as f32;
            let r = (36.0 + 185.0 * u * (1.0 - 0.3 * v)) as u8;
            let g = (48.0 + 150.0 * (1.0 - u) * v) as u8;
            let b = (92.0 + 145.0 * (1.0 - v)) as u8;
            px.extend_from_slice(&[r, g, b, 255]);
        }
    }
    let mut img = DecodedImage::from_rgba8(iw, ih, px, ImageSourceFormat::Png, false);
    img.file_size_bytes = 2_450_000;
    img.source_path = Some(PathBuf::from("C:\\Photos\\Triantafyllia.png"));

    let mut state = AppState::new(
        VitroConfig::default(),
        Viewport::new(w as f32, h as f32),
        96,
    );
    state.folder.set_entries(
        (0..7)
            .map(|i| PathBuf::from(format!("img_{i}.png")))
            .collect(),
        Some(3),
    );
    for (i, p) in state.folder.entries().iter().enumerate() {
        let mut tpx = Vec::with_capacity(96 * 64 * 4);
        let base_r = (50 + i * 28) as u8;
        let base_g = (190 - i * 18) as u8;
        let base_b = (110 + i * 16) as u8;
        for _ in 0..(96 * 64) {
            tpx.extend_from_slice(&[base_r, base_g, base_b, 255]);
        }
        state.filmstrip_thumbs.insert(
            p.clone(),
            std::sync::Arc::new(vitro_core::FilmstripThumb {
                width: 96,
                height: 64,
                rgba8: tpx,
            }),
        );
    }
    state.hud.filmstrip_open = true;
    state.hud.filmstrip_anim = 1.0;
    let insets = vitro_gfx::HudLayout::safe_content_insets(&state);
    state
        .camera
        .set_content_insets(insets, state.viewport, true);
    state.on_image_loaded(&img, true);
    state.hud.visible = true;
    state.hud.opacity = 1.0;
    state.hud.settings_open = true;
    state.hud.settings_anim = 1.0;
    state.hud.zoom_popover_open = true;
    state.hud.zoom_popover_anim = 1.0;
    state.hud.zoom_input_text = "137".to_string();
    state
        .hud
        .show_undo_toast("Deleted photo_02.png", ToastKind::Success);
    if let Some(t) = &mut state.hud.active_toast {
        t.opacity = 1.0;
        t.remaining_sec = 3.4;
    }

    renderer.upload_image(&img).expect("upload");
    renderer.set_hovered_control(Some(HudControl::FilmstripItem(2)));
    renderer
        .render_frame(&state)
        .expect("render settings preview");

    let layout = renderer.hud_layout();
    assert!(layout.settings_popover.is_some());
    assert!(layout.zoom_popover.is_some());
    assert!(layout.filmstrip_bar.is_some());
    assert!(layout.control_rect(HudControl::FitToWindowButton).is_some());
    assert!(layout.control_rect(HudControl::FilmstripToggle).is_some());
    assert!(layout.control_rect(HudControl::ToastUndoButton).is_some());
    assert!(layout.left_arrow.is_some());
    assert!(layout.toast_pill.is_some());

    if let Ok(raw_path) = std::env::var("VITRO_SAVE_SETTINGS_PREVIEW_RAW") {
        let frame = renderer.readback_rgba8().expect("readback");
        std::fs::write(&raw_path, &frame).expect("write settings preview raw");
    }

    // Also verify Keybinds modal renders cleanly without panicking
    state.hud.settings_open = false;
    state.hud.settings_anim = 0.0;
    state.hud.keybinds_open = true;
    state.hud.keybinds_anim = 1.0;
    renderer
        .render_frame(&state)
        .expect("render keybinds modal");
    assert!(renderer.hud_layout().keybinds_modal.is_some());
    if let Ok(raw_path) = std::env::var("VITRO_SAVE_KEYBINDS_PREVIEW_RAW") {
        let frame = renderer.readback_rgba8().expect("readback");
        std::fs::write(&raw_path, &frame).expect("write keybinds preview raw");
    }
}

#[test]
fn upload_image_strided_pitch_validation_and_padded_render() {
    let mut renderer = D3D11Renderer::new_warp_offscreen(32, 32, false).expect("WARP init");

    // 1. Invalid tiny stride (row_pitch < min_row_pitch = 16) must be rejected safely
    let mut bad_stride = make_rgba8_unorm(4, 4, vec![255u8; 64]);
    bad_stride.mips[0].row_pitch = 8;
    assert!(renderer.upload_image(&bad_stride).is_err());

    // 2. Padded stride with tightly-packed buffer must be rejected (prevents D3D11 OOB read)
    let mut truncated_padded = make_rgba8_unorm(4, 4, vec![255u8; 64]);
    truncated_padded.mips[0].row_pitch = 256;
    assert!(renderer.upload_image(&truncated_padded).is_err());

    // 3. Valid 256-byte padded stride buffer (row stride = 256, 4 rows -> >= 3*256 + 16 = 784 bytes)
    //    Write distinct green pixels on rows 0..4 and garbage in padding bytes; verify exact render!
    let pitch = 256usize;
    let mut padded_data = vec![0xAAu8; 3 * pitch + 16];
    for row in 0..4usize {
        for col in 0..4usize {
            let off = row * pitch + col * 4;
            padded_data[off] = 20;
            padded_data[off + 1] = 210;
            padded_data[off + 2] = 60;
            padded_data[off + 3] = 255;
        }
    }
    let mut valid_padded = make_rgba8_unorm(4, 4, padded_data);
    valid_padded.mips[0].row_pitch = pitch as u32;

    let mut state = AppState::new(VitroConfig::default(), Viewport::new(32.0, 32.0), 96);
    state.on_image_loaded(&valid_padded, true);
    state.camera.zoom_to_at(4.0, [16.0, 16.0], state.viewport);
    for _ in 0..300 {
        state.camera.tick(1.0 / 240.0, state.viewport);
    }

    renderer
        .upload_image(&valid_padded)
        .expect("valid padded stride upload");
    renderer.render_frame(&state).expect("render padded image");
    let frame = renderer.readback_rgba8().expect("readback");
    let center = pixel_at(&frame, 32, 16, 16);
    assert!(
        (center[0] as i32 - 20).abs() <= 2
            && (center[1] as i32 - 210).abs() <= 2
            && (center[2] as i32 - 60).abs() <= 2
            && center[3] == 255,
        "padded-row upload rendered wrong color: {center:?}"
    );
}

#[test]
fn clear_image_drops_vram_and_renders_blank_canvas() {
    let mut renderer = D3D11Renderer::new_warp_offscreen(64, 64, false).expect("WARP init");
    let img = make_rgba8_unorm(32, 32, [240u8, 240, 240, 255].repeat(32 * 32));

    let mut state = AppState::new(VitroConfig::default(), Viewport::new(64.0, 64.0), 96);
    state.on_image_loaded(&img, true);

    renderer.upload_image(&img).expect("upload");
    assert!(renderer.has_active_image());
    renderer.render_frame(&state).expect("render active");
    let before = pixel_at(&renderer.readback_rgba8().unwrap(), 64, 32, 32);
    assert!(before[0] > 200 && before[3] == 255, "before={before:?}");

    // Clear VRAM image + arm one-shot immediate present (Warm Standby API smoke check)
    renderer.clear_image();
    assert!(!renderer.has_active_image());
    renderer.request_immediate_present();
    renderer.render_frame(&state).expect("render cleared");

    let after = pixel_at(&renderer.readback_rgba8().unwrap(), 64, 32, 32);
    assert_eq!(
        after,
        [30, 31, 34, 255],
        "cleared canvas must render clean Discord Dark graphite backdrop"
    );
}

#[test]
fn upload_image_in_place_reuse_and_reallocation_renders_cleanly() {
    let mut renderer = D3D11Renderer::new_warp_offscreen(64, 64, false).expect("WARP init");
    let mut state = AppState::new(VitroConfig::default(), Viewport::new(64.0, 64.0), 96);

    // 1. Initial 32x32 red upload
    let red = make_rgba8_unorm(32, 32, [220u8, 20, 20, 255].repeat(32 * 32));
    state.on_image_loaded(&red, true);
    renderer.upload_image(&red).expect("upload red");
    renderer.render_frame(&state).expect("render red");
    let px1 = pixel_at(&renderer.readback_rgba8().unwrap(), 64, 32, 32);
    assert!(px1[0] > 200 && px1[1] < 40, "expected red, got {px1:?}");

    // 2. Same-dimensions 32x32 green upload -> reuses ID3D11Texture2D in-place via UpdateSubresource
    let green = make_rgba8_unorm(32, 32, [20u8, 220, 30, 255].repeat(32 * 32));
    state.on_image_loaded(&green, true);
    renderer
        .upload_image(&green)
        .expect("upload green in-place");
    renderer.render_frame(&state).expect("render green");
    let px2 = pixel_at(&renderer.readback_rgba8().unwrap(), 64, 32, 32);
    assert!(
        px2[1] > 200 && px2[0] < 40,
        "expected green after in-place reuse, got {px2:?}"
    );

    // 3. Different-dimensions 16x16 blue upload -> reallocates texture + calls IDXGIDevice3::Trim
    let blue = make_rgba8_unorm(16, 16, [25u8, 40, 230, 255].repeat(16 * 16));
    state.on_image_loaded(&blue, true);
    renderer
        .upload_image(&blue)
        .expect("upload blue reallocated");
    renderer.trim_gpu_memory();
    renderer.render_frame(&state).expect("render blue");
    let px3 = pixel_at(&renderer.readback_rgba8().unwrap(), 64, 32, 32);
    assert!(
        px3[2] > 200 && px3[1] < 60,
        "expected blue after reallocation, got {px3:?}"
    );
}
