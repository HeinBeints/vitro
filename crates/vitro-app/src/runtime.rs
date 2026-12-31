//! 3-Phase First-Pixel-First runtime loop and Warm Standby daemon orchestration.
//!
//! - **Phase 0**: Parallel Win32/DWM hidden window + D3D11/DirectComposition swapchain alongside
//!   background mmap + SIMD decode → GPU upload → first `Present()` + `DComp::Commit()` → `ShowWindow` (zero white flash).
//! - **Phase 1**: Non-blocking post-paint hydration (`vitro.toml`, Direct2D/DirectWrite + Dual-Kawase
//!   frosted glass HUD, `DecodePool` ring-buffer prefetcher, `FileWorker` Explorer natural folder scan).
//! - **Phase 2**: Lazy on-demand Option 2 GPU Inspector (`0 ms` cost until triggered).

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::thread;
use std::time::SystemTime;

use crossbeam_channel::{bounded, unbounded, Receiver, Sender};
use vitro_core::{
    AppCommand, AppEvent, DecodePriority, DecodedImage, ImageSourceFormat, ToastKind, UpdateStatus,
    Viewport, VitroConfig, WindowBackdrop, WindowMode,
};
use vitro_decode::{
    export_jpeg, export_png, export_webp, transform_decoded_view, DecodePool, DecodePoolEvent,
    HybridDecoder, ImageDecoder, PrefetchConfig, ViewTransform,
};
use vitro_gfx::{D3D11Renderer, HudLayout, RendererBackend, RendererConfig, VitroRenderer};
use vitro_trace::{mark_phase, record_frame_us, startup_report, FrameTimer, StartupPhase};
use vitro_win32::{
    check_for_update, copy_decoded_image, copy_file_to_clipboard_hdrop, copy_text,
    default_pipe_name, download_and_install_update, enable_per_monitor_dpi_v2, open_url,
    paste_image, pick_save_as_path, print_file, register_current_exe, set_as_desktop_wallpaper,
    show_in_folder, try_send_open_request, ActiveFileWatcher, ClipboardContent, ExportFormat,
    IpcOpenRequest, IpcServer, MouseButton, VitroWindow, WaitOutcome, WindowConfig, WindowEvent,
    WindowWaker, GITHUB_REPO_URL,
};

use crate::cli::CliArgs;
use crate::controller::AppController;
use crate::file_worker::{FileWorker, FileWorkerTask};
use crate::hud_interact::{
    apply_slider_value, cursor_for_hud_control, handle_hud_click, hit_test_region_for_layout,
    ActiveSlider, HudWindowEffect,
};
use crate::input::action_from_win32_key;
use crate::shortcuts::Action;
use crate::thumb_worker::ThumbWorker;

/// Runs Vitro in standard single-launch mode (or hands off `<1 ms` to a Warm Standby daemon if active).
pub fn run_viewer(args: CliArgs) -> Result<(), String> {
    // Only hand off via Warm Standby IPC when the user explicitly configured single-window Reuse mode.
    // Default `WindowMode::Multi` allows opening multiple independent Vitro instances side-by-side.
    if !args.force_warp && !args.trace_exit {
        let wants_reuse = VitroConfig::default_path()
            .and_then(|p| VitroConfig::load_or_default(&p).ok())
            .is_some_and(|c| c.warm_standby && c.window_mode == WindowMode::Reuse);
        if wants_reuse {
            if let Some(ref path) = args.image_path {
                let req = IpcOpenRequest::new(path.clone(), WindowMode::Reuse, args.trace_startup);
                if let Ok(Some(_ack)) = try_send_open_request(&default_pipe_name(), &req) {
                    return Ok(());
                }
            }
        }
    }

    enable_per_monitor_dpi_v2();

    // -----------------------------------------------------------------------
    // PHASE 0: Parallel Critical Path (Win32 + D3D11/DComp || File mmap + SIMD Decode)
    // -----------------------------------------------------------------------
    let phase0_decode_rx: Option<Receiver<Result<DecodedImage, String>>> =
        args.image_path.clone().map(|path| {
            let (tx, rx) = bounded(1);
            let _ = thread::Builder::new()
                .name("vitro-phase0-decode".into())
                .spawn(move || {
                    let res = HybridDecoder::new()
                        .decode_file(&path, false)
                        .map_err(|e| e.to_string());
                    mark_phase(StartupPhase::T3DecodeReady);
                    let _ = tx.send(res);
                });
            rx
        });

    let initial_title = args
        .image_path
        .as_deref()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .map(|n| format!("{n} — Vitro"))
        .unwrap_or_else(|| "Vitro".to_string());

    let window = VitroWindow::create(WindowConfig {
        title: initial_title,
        width: 1280,
        height: 800,
        backdrop: WindowBackdrop::Acrylic,
        initially_hidden: true,
    })
    .map_err(|e| format!("failed to create Win32 window: {e}"))?;
    mark_phase(StartupPhase::T1WindowReady);

    let (init_w, init_h) = window.client_size();
    let init_dpi = window.dpi();

    let backend = if args.force_warp {
        RendererBackend::WarpOffscreen
    } else {
        RendererBackend::Hardware
    };

    let mut renderer = D3D11Renderer::new(RendererConfig {
        hwnd: if args.force_warp {
            0
        } else {
            window.raw_handle().0
        },
        width: init_w.max(1),
        height: init_h.max(1),
        dpi: init_dpi,
        backend,
        prefer_hdr_scrgb: true,
    })
    .map_err(|e| format!("failed to initialize D3D11 renderer: {e}"))?;

    let mut controller = AppController::new(
        VitroConfig::default(),
        Viewport::new(init_w.max(1) as f32, init_h.max(1) as f32),
        init_dpi,
    );
    let (mon_w, mon_h) = window.monitor_resolution();
    controller.state.monitor_width = mon_w;
    controller.state.monitor_height = mon_h;
    controller.state.monitor_is_hdr = renderer.display_caps().is_hdr;
    let init_insets = HudLayout::safe_content_insets(&controller.state);
    controller
        .state
        .camera
        .set_content_insets(init_insets, controller.state.viewport, true);

    if let Some(ref path) = args.image_path {
        let _ = controller.open_initial_file(path.clone());
    }

    // Wait for parallel Phase 0 decode (often already finished during D3D11CreateDevice!)
    if let Some(rx) = phase0_decode_rx {
        match rx.recv() {
            Ok(Ok(img)) => {
                controller.state.on_image_loaded(&img, true);
                renderer
                    .upload_image(&img)
                    .map_err(|e| format!("Phase 0 texture upload failed: {e}"))?;
                controller.current_image = Some(Arc::new(img));
            }
            Ok(Err(err)) => {
                controller
                    .state
                    .hud
                    .show_toast(format!("Load failed: {err}"), ToastKind::Error);
            }
            Err(_) => {}
        }
    }

    // Phase 0 First Present (`t4`) BEFORE `ShowWindow` -> ZERO WHITE FLASH!
    renderer
        .render_frame(&controller.state)
        .map_err(|e| format!("Phase 0 first present failed: {e}"))?;

    if !args.trace_exit {
        window.show();
    }

    // -----------------------------------------------------------------------
    // PHASE 1: Post-Paint Hydration (Config, D2D/Glass HUD, Prefetcher, Folder Scan)
    // -----------------------------------------------------------------------
    hydrate_and_run_loop(window, renderer, controller, args, None)
}

/// Runs Vitro in opt-in Warm Standby background daemon mode (`vitro.exe --daemon`).
///
/// Keeps a pre-warmed hidden Win32 window + D3D11 device idling at 0% CPU and listens on
/// `\\.\pipe\vitro-ipc-<sid>` for `<5 ms` warm opens.
pub fn run_warm_standby_daemon(args: CliArgs) -> Result<(), String> {
    enable_per_monitor_dpi_v2();
    let cfg = VitroConfig::default_path()
        .and_then(|p| VitroConfig::load_or_default(&p).ok())
        .unwrap_or_default();

    let window = VitroWindow::create(WindowConfig {
        title: "Vitro".to_string(),
        width: 1280,
        height: 800,
        backdrop: cfg.backdrop,
        initially_hidden: true,
    })
    .map_err(|e| format!("failed to create Warm Standby window: {e}"))?;

    let (init_w, init_h) = window.client_size();
    let init_dpi = window.dpi();

    let backend = if args.force_warp {
        RendererBackend::WarpOffscreen
    } else {
        RendererBackend::Hardware
    };

    let renderer = D3D11Renderer::new(RendererConfig {
        hwnd: if args.force_warp {
            0
        } else {
            window.raw_handle().0
        },
        width: init_w.max(1),
        height: init_h.max(1),
        dpi: init_dpi,
        backend,
        prefer_hdr_scrgb: true,
    })
    .map_err(|e| format!("failed to initialize Warm Standby D3D11 device: {e}"))?;

    let mut controller = AppController::new(
        cfg,
        Viewport::new(init_w.max(1) as f32, init_h.max(1) as f32),
        init_dpi,
    );
    controller.state.monitor_is_hdr = renderer.display_caps().is_hdr;

    let (ipc_tx, ipc_rx) = unbounded::<IpcOpenRequest>();
    let pipe_name = default_pipe_name();
    let _ipc_server = IpcServer::start(pipe_name, ipc_tx, Some(window.waker()))
        .map_err(|e| format!("failed to start Warm Standby IPC server: {e}"))?;

    hydrate_and_run_loop(window, renderer, controller, args, Some(ipc_rx))
}

fn hydrate_and_run_loop(
    mut window: VitroWindow,
    mut renderer: D3D11Renderer,
    mut controller: AppController,
    args: CliArgs,
    daemon_ipc_rx: Option<Receiver<IpcOpenRequest>>,
) -> Result<(), String> {
    let is_daemon = daemon_ipc_rx.is_some();

    // Query total physical monitor resolution so UI scale depends on monitor res (not window size).
    let (mon_w, mon_h) = window.monitor_resolution();
    controller.state.monitor_width = mon_w;
    controller.state.monitor_height = mon_h;

    // Load user `vitro.toml` preferences post-paint (Phase 1)
    if let Some(cfg) =
        VitroConfig::default_path().and_then(|p| VitroConfig::load_or_default(&p).ok())
    {
        if cfg.backdrop != WindowBackdrop::Acrylic {
            let _ = window.set_backdrop(cfg.backdrop);
        }
        controller.state.hud.backdrop = cfg.default_alpha_backdrop;
        controller.state.hud.auto_hide_delay_sec = cfg.hud_auto_hide_sec;
        let saved_pan_mode = cfg.pan_mode;
        controller.state.config = cfg;
        controller
            .state
            .camera
            .set_pan_mode(saved_pan_mode, controller.state.viewport);
        let safe_insets = HudLayout::safe_content_insets(&controller.state);
        controller
            .state
            .camera
            .set_content_insets(safe_insets, controller.state.viewport, true);
    }

    // Hydrate Phase 1 Frosted Glass HUD & Direct2D/DirectWrite overlay
    let _ = renderer.init_phase1_hud();

    // Wire dynamic `WM_NCHITTEST` callback sharing the latest DPI-aware `HudLayout`
    let shared_layout = Rc::new(RefCell::new(HudLayout::compute(&controller.state)));
    {
        let layout_ref = Rc::clone(&shared_layout);
        window.set_hit_test_callback(Box::new(move |x, y| {
            let layout = layout_ref.borrow();
            hit_test_region_for_layout(&layout, x, y)
        }));
    }

    let waker = window.waker();
    let (event_tx, event_rx) = unbounded::<AppEvent>();

    // Spawn dedicated background Folder & File-Op Worker + lazy Filmstrip Thumbnail Worker
    let file_worker = FileWorker::spawn(event_tx.clone(), waker)
        .map_err(|e| format!("failed to spawn file worker: {e}"))?;
    let mut thumb_worker = ThumbWorker::spawn(event_tx.clone(), waker);

    // Spawn multi-threaded Decode Pool with directional ring-buffer prefetcher
    let cache_bytes = controller.state.config.cache_mb.saturating_mul(1024 * 1024);
    let wake_fn = Arc::new(move || waker.wake());
    let decode_pool = DecodePool::new(PrefetchConfig {
        max_memory_bytes: cache_bytes,
        wakeup: Some(wake_fn),
        ..Default::default()
    });

    // Optional Warm Standby IPC listener if enabled via `vitro.toml` (`warm_standby = true`)
    let mut owned_ipc_server = None;
    let mut ipc_rx: Option<Receiver<IpcOpenRequest>> = if let Some(rx) = daemon_ipc_rx {
        Some(rx)
    } else if controller.state.config.warm_standby && !args.trace_exit {
        let (tx, rx) = unbounded::<IpcOpenRequest>();
        if let Ok(srv) = IpcServer::start(default_pipe_name(), tx, Some(waker)) {
            owned_ipc_server = Some(srv);
            Some(rx)
        } else {
            None
        }
    } else {
        None
    };

    let mut active_watcher: Option<(PathBuf, ActiveFileWatcher)> = None;

    // Kick off Phase 1 Explorer-sorted folder scan + hot-reload watcher for the active file
    if let Some(active_path) = controller.state.folder.current_path().map(PathBuf::from) {
        file_worker.send(FileWorkerTask::ScanFolder {
            active_file: active_path.clone(),
        });
        start_or_update_watcher(&mut active_watcher, active_path, &event_tx, waker);
    }

    // If a pro texture format (.dds/.exr/.hdr/.ktx2/.tga) auto-opened the Inspector,
    // lazily compute its GPU histogram and EXIF now in Phase 1/2.
    if controller.state.inspector.open {
        let mut init_insp_cmds = Vec::new();
        let gen = controller.state.folder.generation();
        if let Some(path) = controller.state.folder.current_path().map(PathBuf::from) {
            init_insp_cmds.push(AppCommand::LoadExif {
                path,
                generation: gen,
            });
        }
        if controller.current_image.is_some() {
            init_insp_cmds.push(AppCommand::ComputeHistogram { generation: gen });
        }
        let _ = execute_commands(
            init_insp_cmds,
            &window,
            &mut renderer,
            &mut controller,
            &decode_pool,
            &file_worker,
            &event_tx,
            &mut active_watcher,
            &mut owned_ipc_server,
            &mut ipc_rx,
            waker,
        );
    }

    mark_phase(StartupPhase::T5Phase1Ready);

    if args.trace_startup {
        emit_startup_trace(args.trace_json);
        if args.trace_exit {
            drop(owned_ipc_server);
            return Ok(());
        }
    }

    // Render one Phase 1 frame so frosted glass HUD pills appear smoothly post-paint
    if !is_daemon {
        let _ = renderer.render_frame(&controller.state);
        *shared_layout.borrow_mut() = renderer.hud_layout().clone();

        // Automatic silent background update check (never blocks startup or UI)
        if controller.state.config.auto_check_updates {
            let tx = event_tx.clone();
            let wake = waker;
            let _ = thread::Builder::new()
                .name("vitro-auto-update".into())
                .spawn(move || {
                    if let Ok(Some(upd)) = check_for_update(env!("CARGO_PKG_VERSION")) {
                        let _ = tx.send(AppEvent::UpdateStatusChanged {
                            status: UpdateStatus::Available {
                                version: upd.version,
                                download_url: upd.download_url,
                            },
                            silent: true,
                        });
                        wake.wake();
                    }
                });
        }
    }

    // -----------------------------------------------------------------------
    // Main Event-Driven Loop (120–240 Hz active / 0% CPU & GPU when idle)
    // -----------------------------------------------------------------------
    let mut frame_timer = FrameTimer::start();
    let mut win_events = Vec::with_capacity(32);
    let mut dragging_canvas = false;
    let mut active_slider: Option<ActiveSlider> = None;
    let mut last_hovered: Option<vitro_gfx::HudControl> = None;
    let mut last_drag_pos = [0.0f32; 2];
    let mut needs_redraw = !is_daemon;
    let mut needs_gpu_trim = false;
    let mut window_visible = !is_daemon;
    let mut warm_vram_stamp: Option<(PathBuf, u64, Option<SystemTime>)> = controller
        .current_image
        .as_ref()
        .and_then(|img| img.source_path.as_deref())
        .and_then(file_disk_stamp);
    let mut running = true;

    while running {
        // 1. Drain Win32 window messages with synchronous live-resize rendering so dragging
        // any window edge/corner continuously redraws with zero freeze or lag.
        let live_ok = window.poll_events_with_resize(&mut win_events, &mut |w, h, dpi| {
            let (mw, mh) = window.monitor_resolution();
            controller.state.monitor_width = mw;
            controller.state.monitor_height = mh;
            let _ = renderer.resize(w, h, dpi);
            let _ = controller.handle_event(AppEvent::WindowResized {
                width: w,
                height: h,
                dpi,
            });
            if window_visible && renderer.render_frame(&controller.state).is_ok() {
                *shared_layout.borrow_mut() = renderer.hud_layout().clone();
            }
        });
        if !live_ok && !is_daemon {
            running = false;
        }
        let mut batch_cmds = Vec::new();
        for win_ev in win_events.drain(..) {
            let mut cmds = Vec::new();
            match win_ev {
                WindowEvent::CloseRequested => {
                    window.hide();
                    if is_daemon {
                        window_visible = false;
                        dragging_canvas = false;
                        active_slider = None;
                    } else {
                        running = false;
                    }
                }
                WindowEvent::Destroyed => {
                    running = false;
                }
                WindowEvent::Resized {
                    width,
                    height,
                    dpi,
                    minimized,
                } => {
                    if !minimized && width > 0 && height > 0 {
                        let _ = renderer.resize(width, height, dpi);
                        cmds.extend(controller.handle_event(AppEvent::WindowResized {
                            width,
                            height,
                            dpi,
                        }));
                        needs_redraw = true;
                    }
                }
                WindowEvent::DpiChanged { dpi, width, height } => {
                    if width > 0 && height > 0 {
                        let _ = renderer.resize(width, height, dpi);
                        cmds.extend(controller.handle_event(AppEvent::WindowResized {
                            width,
                            height,
                            dpi,
                        }));
                        needs_redraw = true;
                    }
                }
                WindowEvent::DisplayChanged => {
                    let (mw, mh) = window.monitor_resolution();
                    controller.state.monitor_width = mw;
                    controller.state.monitor_height = mh;
                    let caps = renderer.refresh_display_caps();
                    cmds.extend(controller.handle_event(AppEvent::DisplayHdrChanged {
                        is_hdr: caps.is_hdr,
                        max_luminance_nits: caps.max_luminance_nits,
                    }));
                }
                WindowEvent::MouseMove { x, y, .. } => {
                    window.set_cursor_hidden(false);
                    if let Some(slider) = active_slider {
                        let track = match slider {
                            ActiveSlider::Ev => renderer.hud_layout().ev_slider_track,
                            ActiveSlider::Gamma => renderer.hud_layout().gamma_slider_track,
                            ActiveSlider::UiScale => renderer.hud_layout().ui_scale_slider_track,
                            ActiveSlider::ContextZoom => {
                                renderer.hud_layout().ctx_zoom_slider_track
                            }
                        };
                        let t = track.normalized_x(x);
                        cmds.extend(apply_slider_value(&mut controller, slider, t));
                        needs_redraw = true;
                    } else if dragging_canvas {
                        let dx = x - last_drag_pos[0];
                        let dy = y - last_drag_pos[1];
                        last_drag_pos = [x, y];
                        let (dt, _) = frame_timer.tick();
                        controller
                            .state
                            .camera
                            .drag_by(dx, dy, dt, controller.state.viewport);
                        needs_redraw = true;
                    } else {
                        let was_hidden =
                            !controller.state.hud.visible || controller.state.hud.opacity < 0.99;
                        let hit = renderer.hit_test_hud(x, y);
                        let hovered = hit.map(|h| h.control);
                        let hover_changed = hovered != last_hovered;
                        if hover_changed {
                            last_hovered = hovered;
                            controller.state.hud.hover_dwell_sec = 0.0;
                        }
                        renderer.set_hovered_control(hovered);
                        controller.state.hud.pointer_over_hud = hovered.is_some();
                        window.set_cursor(cursor_for_hud_control(hovered, false));
                        if controller.state.inspector.open {
                            controller.update_cursor_probe([x, y]);
                            needs_redraw = true;
                        } else {
                            controller.last_cursor_px = [x, y];
                            controller.state.hud.on_pointer_activity();
                            if hover_changed || was_hidden {
                                needs_redraw = true;
                            }
                        }
                    }
                }
                WindowEvent::MouseLeave => {
                    last_hovered = None;
                    controller.state.hud.hover_dwell_sec = 0.0;
                    renderer.set_hovered_control(None);
                    controller.state.hud.pointer_over_hud = false;
                    controller.state.inspector.cursor_probe = None;
                    needs_redraw = true;
                }
                WindowEvent::CaptureLost => {
                    if dragging_canvas {
                        dragging_canvas = false;
                        controller.state.camera.end_drag(controller.state.viewport);
                        window.set_cursor(vitro_win32::CursorShape::Arrow);
                    }
                    if let Some(committed) = controller.state.hud.ui_scale_preview.take() {
                        controller.state.config.ui_scale = committed;
                        let _ = controller.state.config.save_to_default_path();
                        needs_redraw = true;
                    }
                    active_slider = None;
                }
                WindowEvent::MouseButton {
                    button,
                    pressed,
                    x,
                    y,
                    ..
                } => match button {
                    MouseButton::Left => {
                        if pressed {
                            controller.state.hud.on_pointer_activity();
                            if let Some(hit) = renderer.hit_test_hud(x, y) {
                                let (hud_cmds, slider_cap, effect) =
                                    handle_hud_click(&mut controller, hit);
                                cmds.extend(hud_cmds);
                                active_slider = slider_cap;
                                match effect {
                                    HudWindowEffect::None => {}
                                    HudWindowEffect::Minimize => window.minimize(),
                                    HudWindowEffect::ToggleMaximize => window.toggle_maximize(),
                                    HudWindowEffect::Close => {
                                        window.hide();
                                        if is_daemon {
                                            window_visible = false;
                                        } else {
                                            running = false;
                                        }
                                    }
                                    HudWindowEffect::StartSystemMove => window.start_system_move(),
                                    HudWindowEffect::RegisterDefaultApp => {
                                        match register_current_exe(true) {
                                            Ok(_) => controller.state.hud.show_toast(
                                                "Registered Vitro (Default Apps opened)",
                                                ToastKind::Success,
                                            ),
                                            Err(e) => controller.state.hud.show_toast(
                                                format!("Register failed: {e}"),
                                                ToastKind::Error,
                                            ),
                                        }
                                        needs_redraw = true;
                                    }
                                }
                            } else {
                                if controller.state.hud.settings_open {
                                    controller.state.hud.settings_open = false;
                                }
                                if controller.state.hud.keybinds_open {
                                    controller.state.hud.keybinds_open = false;
                                }
                                if controller.state.hud.zoom_popover_open {
                                    controller.state.hud.zoom_popover_open = false;
                                }
                                if controller.state.hud.context_menu_open {
                                    controller.state.hud.context_menu_open = false;
                                }
                                dragging_canvas = true;
                                last_drag_pos = [x, y];
                                controller.state.camera.begin_drag();
                                window.set_cursor(vitro_win32::CursorShape::Move);
                                needs_redraw = true;
                            }
                        } else {
                            if dragging_canvas {
                                dragging_canvas = false;
                                controller.state.camera.end_drag(controller.state.viewport);
                                window.set_cursor(vitro_win32::CursorShape::Arrow);
                                needs_redraw = true;
                            }
                            if let Some(committed) = controller.state.hud.ui_scale_preview.take() {
                                controller.state.config.ui_scale = committed;
                                let _ = controller.state.config.save_to_default_path();
                                needs_redraw = true;
                            }
                            active_slider = None;
                        }
                    }
                    MouseButton::Right if pressed => {
                        controller.state.hud.settings_open = false;
                        controller.state.hud.zoom_popover_open = false;
                        controller.state.hud.context_menu_pos = [x, y];
                        controller.state.hud.context_menu_open = true;
                        controller.state.hud.on_pointer_activity();
                        needs_redraw = true;
                    }
                    MouseButton::Back if pressed => {
                        controller.state.hud.on_pointer_activity();
                        cmds.extend(controller.dispatch_action(Action::PrevImage));
                    }
                    MouseButton::Forward if pressed => {
                        controller.state.hud.on_pointer_activity();
                        cmds.extend(controller.dispatch_action(Action::NextImage));
                    }
                    _ => {}
                },
                WindowEvent::MouseDoubleClick {
                    button: MouseButton::Left,
                    x,
                    y,
                    ..
                } => {
                    controller.state.hud.on_pointer_activity();
                    if let Some(hit) = renderer.hit_test_hud(x, y) {
                        if hit.control == vitro_gfx::HudControl::TopBarBackground {
                            window.toggle_maximize();
                        } else {
                            // Treat fast double-clicks on HUD controls (e.g. Prev/Next arrows)
                            // as a normal click so rapid clicking never drops every second press!
                            let (hud_cmds, slider_cap, effect) =
                                handle_hud_click(&mut controller, hit);
                            cmds.extend(hud_cmds);
                            active_slider = slider_cap;
                            match effect {
                                HudWindowEffect::None => {}
                                HudWindowEffect::Minimize => window.minimize(),
                                HudWindowEffect::ToggleMaximize => window.toggle_maximize(),
                                HudWindowEffect::Close => {
                                    window.hide();
                                    if is_daemon {
                                        window_visible = false;
                                    } else {
                                        running = false;
                                    }
                                }
                                HudWindowEffect::StartSystemMove => window.start_system_move(),
                                HudWindowEffect::RegisterDefaultApp => {
                                    match register_current_exe(true) {
                                        Ok(_) => controller.state.hud.show_toast(
                                            "Registered Vitro (Default Apps opened)",
                                            ToastKind::Success,
                                        ),
                                        Err(e) => controller.state.hud.show_toast(
                                            format!("Register failed: {e}"),
                                            ToastKind::Error,
                                        ),
                                    }
                                    needs_redraw = true;
                                }
                            }
                        }
                    } else {
                        controller.last_cursor_px = [x, y];
                        cmds.extend(controller.dispatch_action(Action::ToggleFitActual));
                    }
                }
                WindowEvent::MouseWheel {
                    delta,
                    horizontal,
                    x,
                    y,
                    ..
                } => {
                    if delta.abs() > 1e-4 {
                        let layout = renderer.hud_layout();
                        let over_inspector =
                            layout.inspector_drawer.is_some_and(|r| r.contains(x, y));
                        let over_filmstrip = layout.filmstrip_bar.is_some_and(|r| r.contains(x, y));

                        if over_inspector && layout.inspector_max_scroll > 0.5 {
                            let step = 48.0 * layout.dpi_scale;
                            let next = (controller.state.inspector.scroll_offset - delta * step)
                                .clamp(0.0, layout.inspector_max_scroll);
                            controller.state.inspector.scroll_offset = next;
                            needs_redraw = true;
                        } else if over_filmstrip {
                            let step = 96.0 * layout.dpi_scale;
                            controller.state.hud.filmstrip_scroll += delta * step;
                            needs_redraw = true;
                        } else if !horizontal {
                            let factor = 1.18_f32.powf(delta);
                            controller.state.camera.zoom_by_at(
                                factor,
                                [x, y],
                                controller.state.viewport,
                            );
                            controller.last_cursor_px = [x, y];
                            needs_redraw = true;
                        }
                    }
                }
                WindowEvent::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } => {
                    if controller.state.hud.zoom_popover_open && !modifiers.ctrl && !modifiers.alt {
                        match key {
                            vitro_win32::VirtualKey::Digit(d) if d <= 9 => {
                                if controller.state.hud.zoom_input_text.len() < 4 {
                                    controller
                                        .state
                                        .hud
                                        .zoom_input_text
                                        .push((b'0' + d) as char);
                                    needs_redraw = true;
                                }
                                continue;
                            }
                            vitro_win32::VirtualKey::Backspace => {
                                controller.state.hud.zoom_input_text.pop();
                                needs_redraw = true;
                                continue;
                            }
                            vitro_win32::VirtualKey::Enter => {
                                if let Ok(pct) = controller.state.hud.zoom_input_text.parse::<f32>()
                                {
                                    let z = (pct.clamp(2.0, 6400.0)) / 100.0;
                                    let center = controller.state.viewport.center();
                                    controller.state.camera.zoom_to_at(
                                        z,
                                        center,
                                        controller.state.viewport,
                                    );
                                }
                                controller.state.hud.zoom_popover_open = false;
                                needs_redraw = true;
                                continue;
                            }
                            vitro_win32::VirtualKey::Escape => {
                                controller.state.hud.zoom_popover_open = false;
                                needs_redraw = true;
                                continue;
                            }
                            _ => {}
                        }
                    }
                    let insp_ctx = controller.inspector_context_active();
                    if let Some(action) = action_from_win32_key(key, modifiers, insp_ctx) {
                        cmds.extend(controller.dispatch_action(action));
                    }
                }
                WindowEvent::FilesDropped(paths) => {
                    if let Some(first) = paths.into_iter().next() {
                        cmds.extend(controller.handle_event(AppEvent::IpcOpenFile { path: first }));
                    }
                }
                WindowEvent::PaintRequested => {
                    needs_redraw = true;
                }
                _ => {}
            }

            batch_cmds.extend(cmds);
        }
        if !batch_cmds.is_empty() {
            let outcome = execute_commands(
                batch_cmds,
                &window,
                &mut renderer,
                &mut controller,
                &decode_pool,
                &file_worker,
                &event_tx,
                &mut active_watcher,
                &mut owned_ipc_server,
                &mut ipc_rx,
                waker,
            );
            if outcome.redraw_requested {
                needs_redraw = true;
            }
            if outcome.close_requested {
                if is_daemon {
                    window.hide();
                    window_visible = false;
                } else {
                    running = false;
                }
            }
        }

        // 2. Drain background decode pool events (coalescing superseded ImageDecoded payloads
        //    so we never perform redundant GPU texture uploads during rapid scrubbing!)
        let mut latest_decoded: Option<(u64, Arc<DecodedImage>)> = None;
        let mut other_decode_events: Vec<AppEvent> = Vec::new();
        let active_gen = controller.state.folder.generation();
        while let Some(ev) = decode_pool.try_recv() {
            match ev {
                DecodePoolEvent::ImageDecoded { generation, image } => {
                    if generation >= active_gen {
                        let replace = match &latest_decoded {
                            None => true,
                            Some((prev_g, prev_img)) => {
                                generation > *prev_g
                                    || (generation == *prev_g
                                        && (prev_img.is_preview || !image.is_preview))
                            }
                        };
                        if replace {
                            latest_decoded = Some((generation, image));
                        }
                    }
                }
                DecodePoolEvent::DecodeFailed {
                    generation,
                    path,
                    error,
                } => other_decode_events.push(AppEvent::DecodeFailed {
                    generation,
                    path,
                    error,
                }),
                DecodePoolEvent::ExifLoaded { generation, exif } => {
                    other_decode_events.push(AppEvent::ExifLoaded { generation, exif });
                }
                DecodePoolEvent::PrefetchCached { .. } => {}
            }
        }
        if let Some((generation, image)) = latest_decoded {
            if let Err(e) = renderer.upload_image(&image) {
                warm_vram_stamp = None;
                controller
                    .state
                    .hud
                    .show_toast(format!("GPU upload failed: {e}"), ToastKind::Error);
            } else {
                needs_gpu_trim = true;
                warm_vram_stamp = image.source_path.as_deref().and_then(file_disk_stamp);
                if let Some(ref p) = image.source_path {
                    if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                        window.set_title(&format!("{name} — Vitro"));
                    }
                }
            }
            other_decode_events.insert(0, AppEvent::ImageDecoded { generation, image });
        }
        for app_ev in other_decode_events {
            let cmds = controller.handle_event(app_ev);
            let outcome = execute_commands(
                cmds,
                &window,
                &mut renderer,
                &mut controller,
                &decode_pool,
                &file_worker,
                &event_tx,
                &mut active_watcher,
                &mut owned_ipc_server,
                &mut ipc_rx,
                waker,
            );
            if outcome.close_requested {
                running = false;
            }
            needs_redraw = true;
        }

        // 3. Drain FileWorker & internal AppEvents
        while let Ok(app_ev) = event_rx.try_recv() {
            let cmds = controller.handle_event(app_ev);
            let outcome = execute_commands(
                cmds,
                &window,
                &mut renderer,
                &mut controller,
                &decode_pool,
                &file_worker,
                &event_tx,
                &mut active_watcher,
                &mut owned_ipc_server,
                &mut ipc_rx,
                waker,
            );
            if outcome.close_requested {
                running = false;
            }
            needs_redraw = true;
        }

        // 4. Drain Warm Standby IPC open requests (<5 ms warm open!)
        let mut pending_ipc = Vec::new();
        if let Some(ref rx) = ipc_rx {
            while let Ok(req) = rx.try_recv() {
                pending_ipc.push(req);
            }
        }
        for req in pending_ipc {
            if req.trace_startup {
                vitro_trace::global().reset();
                if req.client_qpc_ticks > 0 {
                    vitro_trace::global()
                        .mark_phase_at(StartupPhase::T0MainEntry, req.client_qpc_ticks);
                } else {
                    mark_phase(StartupPhase::T0MainEntry);
                }
                mark_phase(StartupPhase::T1WindowReady);
                mark_phase(StartupPhase::T2GpuReady);
            }

            let gen = controller.state.folder.set_single_active(req.path.clone());
            decode_pool.cancel_stale(gen);

            if !window_visible {
                // Avoid stalling up to 16.7 ms on 60 Hz VSync when revealing Warm Standby.
                renderer.request_immediate_present();
            }

            let req_stamp = file_disk_stamp(&req.path);
            let vram_hit = req_stamp.is_some()
                && warm_vram_stamp == req_stamp
                && renderer.has_active_image()
                && controller
                    .current_image
                    .as_ref()
                    .and_then(|img| img.source_path.as_deref())
                    == Some(req.path.as_path());

            let mut load_succeeded = false;
            if vram_hit {
                // Already decoded & resident in VRAM and unchanged on disk (0.0 ms decode/upload!)
                mark_phase(StartupPhase::T3DecodeReady);
                controller
                    .state
                    .camera
                    .fit_to_viewport(controller.state.viewport, true);
                controller.state.hud.on_pointer_activity();
                if controller.state.config.auto_open_inspector_for_pro_formats
                    && controller
                        .state
                        .active_image
                        .as_ref()
                        .is_some_and(|m| m.container.is_inspector_format())
                {
                    controller.state.inspector.open_drawer();
                }
                load_succeeded = true;
            } else {
                // Check DecodePool ring-buffer cache first before hitting disk synchronously (zero-copy!).
                let decoded_result: Result<Arc<DecodedImage>, String> =
                    if let Some(cached) = decode_pool.get_cached(&req.path) {
                        Ok(cached)
                    } else {
                        HybridDecoder::new()
                            .decode_file(&req.path, false)
                            .map(Arc::new)
                            .map_err(|e| e.to_string())
                    };

                match decoded_result {
                    Ok(img) => {
                        mark_phase(StartupPhase::T3DecodeReady);
                        if let Some(name) = req.path.file_name().and_then(|n| n.to_str()) {
                            window.set_title(&format!("{name} — Vitro"));
                        }
                        controller.state.on_image_loaded(&img, true);
                        match renderer.upload_image(&img) {
                            Ok(()) => {
                                warm_vram_stamp = req_stamp;
                                controller.current_image = Some(img);
                                load_succeeded = true;
                            }
                            Err(e) => {
                                warm_vram_stamp = None;
                                controller.state.hud.show_toast(
                                    format!("GPU upload failed: {e}"),
                                    ToastKind::Error,
                                );
                            }
                        }
                    }
                    Err(err) => {
                        mark_phase(StartupPhase::T3DecodeReady);
                        let name = req
                            .path
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("image");
                        controller
                            .state
                            .hud
                            .show_toast(format!("Failed to load {name}: {err}"), ToastKind::Error);
                    }
                }
            }

            // Present BEFORE showing the window so reveal has zero white flash & hits Present(0,0).
            let _ = renderer.render_frame(&controller.state);
            *shared_layout.borrow_mut() = renderer.hud_layout().clone();
            mark_phase(StartupPhase::T4FirstPresent);

            if !window_visible {
                window.show();
                window_visible = true;
            }

            // Hydrate lazy Option 2 Inspector (EXIF + GPU Histogram) when auto-opened on pro formats.
            if load_succeeded && controller.state.inspector.open {
                let insp_cmds = controller.request_inspector_hydration();
                let _ = execute_commands(
                    insp_cmds,
                    &window,
                    &mut renderer,
                    &mut controller,
                    &decode_pool,
                    &file_worker,
                    &event_tx,
                    &mut active_watcher,
                    &mut owned_ipc_server,
                    &mut ipc_rx,
                    waker,
                );
            }

            start_or_update_watcher(&mut active_watcher, req.path.clone(), &event_tx, waker);
            file_worker.send(FileWorkerTask::ScanFolder {
                active_file: req.path,
            });
            if req.trace_startup {
                mark_phase(StartupPhase::T5Phase1Ready);
                emit_startup_trace(args.trace_json);
            }
            needs_redraw = true;
        }
        if !renderer.has_active_image() {
            warm_vram_stamp = None;
        }

        if !running {
            break;
        }

        // 5. Advance springs, HUD fade/toasts, and animated GIF/WebP frames
        let (dt_sec, frame_us) = frame_timer.tick();
        let animating = if window_visible {
            let mut active = controller.state.tick(dt_sec);
            if advance_animation_playback(&mut controller, &mut renderer, dt_sec) {
                needs_redraw = true;
                active = true;
            }
            active
        } else {
            false
        };

        // Auto-hide mouse cursor in fullscreen once HUD fades out on idle
        let hide_cursor = controller.state.hud.fullscreen
            && !controller.state.hud.visible
            && !controller.state.hud.settings_open
            && !controller.state.hud.context_menu_open
            && !controller.state.hud.keybinds_open
            && !controller.state.hud.zoom_popover_open;
        window.set_cursor_hidden(hide_cursor);

        // Keep camera safe-area insets synced with top/bottom chrome & filmstrip
        let safe_insets = HudLayout::safe_content_insets(&controller.state);
        controller
            .state
            .camera
            .set_content_insets(safe_insets, controller.state.viewport, false);

        // 6. Render frame if dirty or animating
        if window_visible && (needs_redraw || animating) {
            if let Err(e) = renderer.render_frame(&controller.state) {
                controller
                    .state
                    .hud
                    .show_toast(format!("Render error: {e}"), ToastKind::Error);
            } else {
                let latest_layout = renderer.hud_layout().clone();
                if controller.state.hud.filmstrip_open && !latest_layout.filmstrip_items.is_empty()
                {
                    let entries = controller.state.folder.entries();
                    let missing: Vec<PathBuf> = latest_layout
                        .filmstrip_items
                        .iter()
                        .filter_map(|&(idx, _)| entries.get(idx))
                        .filter(|p| !controller.state.filmstrip_thumbs.contains_key(*p))
                        .cloned()
                        .collect();
                    if !missing.is_empty() {
                        thumb_worker.prune_requested(&controller.state.filmstrip_thumbs);
                        thumb_worker.request(missing);
                    }
                }
                *shared_layout.borrow_mut() = latest_layout;
                record_frame_us(frame_us);
            }
            needs_redraw = false;
        }

        // 7. Pace active animations via DXGI waitable object OR sleep at 0% CPU when idle!
        if !window_visible {
            if needs_gpu_trim {
                renderer.trim_gpu_memory();
                needs_gpu_trim = false;
            }
            let _ = vitro_win32::wait_for_events(&[], None);
            let _ = frame_timer.tick();
        } else if animating {
            let dxgi_wait = renderer.frame_latency_waitable_handle();
            if dxgi_wait != 0 {
                let _ = vitro_win32::wait_for_events(&[dxgi_wait], Some(16));
            } else {
                let _ = vitro_win32::wait_for_events(&[], Some(4));
            }
        } else {
            if needs_gpu_trim {
                renderer.trim_gpu_memory();
                needs_gpu_trim = false;
            }
            // Compute optional auto-hide timeout so HUD still fades cleanly without spinning!
            let timeout_ms =
                if controller.state.hud.visible && !controller.state.hud.pointer_over_hud {
                    let rem = (controller.state.hud.auto_hide_delay_sec
                        - controller.state.hud.idle_timer_sec)
                        .max(0.05);
                    Some((rem * 1000.0).ceil() as u32)
                } else {
                    None
                };
            if let Ok(WaitOutcome::Timeout) = vitro_win32::wait_for_events(&[], timeout_ms) {
                // Trigger auto-hide fade cleanly
                controller.state.hud.idle_timer_sec = controller.state.hud.auto_hide_delay_sec;
                needs_redraw = true;
            }
            // Reset frame timer after idle sleep so next interaction has clean small `dt`.
            let _ = frame_timer.tick();
        }
    }

    // Hide window BEFORE tearing down DirectComposition / DXGI swapchain to eliminate any exit flash.
    window.hide();
    drop(owned_ipc_server);
    Ok(())
}

#[derive(Debug, Clone, Copy, Default)]
struct CommandOutcome {
    close_requested: bool,
    redraw_requested: bool,
}

/// Executes emitted [`AppCommand`]s across `vitro-win32`, `vitro-decode`, `vitro-gfx`, and `FileWorker`.
/// Coalesces navigation bursts so rapid arrow presses/clicks only dispatch the final generation.
#[allow(clippy::too_many_arguments)]
fn execute_commands(
    commands: Vec<AppCommand>,
    window: &VitroWindow,
    renderer: &mut D3D11Renderer,
    controller: &mut AppController,
    decode_pool: &DecodePool,
    file_worker: &FileWorker,
    event_tx: &Sender<AppEvent>,
    active_watcher: &mut Option<(PathBuf, ActiveFileWatcher)>,
    owned_ipc_server: &mut Option<IpcServer>,
    ipc_rx: &mut Option<Receiver<IpcOpenRequest>>,
    waker: WindowWaker,
) -> CommandOutcome {
    let mut outcome = CommandOutcome::default();
    let mut max_cancel_gen: Option<u64> = None;
    let mut latest_immediate: Option<(PathBuf, u64, bool)> = None;
    let mut prefetch_targets: Vec<PathBuf> = Vec::new();
    let mut prefetch_gen: u64 = 0;

    for cmd in commands {
        match cmd {
            AppCommand::DecodeFile {
                path,
                generation,
                priority,
                load_exif,
            } => match priority {
                DecodePriority::Immediate => {
                    let take = latest_immediate
                        .as_ref()
                        .is_none_or(|(_, g, _)| generation >= *g);
                    if take {
                        latest_immediate = Some((path, generation, load_exif));
                    }
                }
                DecodePriority::Prefetch => {
                    if generation > prefetch_gen {
                        prefetch_gen = generation;
                        prefetch_targets.clear();
                        prefetch_targets.push(path);
                    } else if generation == prefetch_gen {
                        prefetch_targets.push(path);
                    }
                }
            },
            AppCommand::DecodeBytes {
                bytes, generation, ..
            } => {
                decode_pool.request_decode_bytes(
                    bytes,
                    ImageSourceFormat::Clipboard,
                    generation,
                    true,
                );
            }
            AppCommand::CancelStaleDecodes { min_generation } => {
                max_cancel_gen =
                    Some(max_cancel_gen.map_or(min_generation, |g| g.max(min_generation)));
            }
            AppCommand::ScanFolder { active_file } => {
                file_worker.send(FileWorkerTask::ScanFolder { active_file });
            }
            AppCommand::LoadExif { path, generation } => {
                decode_pool.request_exif(path, generation);
            }
            AppCommand::ComputeHistogram { generation } => {
                if controller.current_image.is_some() {
                    let insp = &controller.state.inspector;
                    if let Ok(hist) = renderer.compute_histogram_with_params(
                        insp.ev_exposure,
                        insp.gamma,
                        insp.tone_map,
                        insp.mip_level,
                    ) {
                        let _ = event_tx.send(AppEvent::HistogramComputed {
                            generation,
                            histogram: Box::new(hist),
                        });
                    }
                }
            }
            AppCommand::DeleteToRecycleBin { path, folder_index } => {
                file_worker.send(FileWorkerTask::DeleteToRecycleBin { path, folder_index });
            }
            AppCommand::CullFile {
                source,
                dest_dir,
                mode,
                slot,
                folder_index,
            } => {
                file_worker.send(FileWorkerTask::CullFile {
                    source,
                    dest_dir,
                    mode,
                    slot,
                    folder_index,
                });
            }
            AppCommand::ExecuteUndo { command } => {
                file_worker.send(FileWorkerTask::ExecuteUndo { command });
            }
            AppCommand::CopyImageToClipboard => {
                if let Some(ref img) = controller.current_image {
                    match copy_decoded_image(img) {
                        Ok(()) => controller
                            .state
                            .hud
                            .show_toast("Copied image to clipboard", ToastKind::Success),
                        Err(e) => controller
                            .state
                            .hud
                            .show_toast(format!("Copy image failed: {e}"), ToastKind::Error),
                    }
                }
            }
            AppCommand::CopyTextToClipboard { text, toast } => match copy_text(&text) {
                Ok(()) => controller.state.hud.show_toast(toast, ToastKind::Success),
                Err(e) => controller
                    .state
                    .hud
                    .show_toast(format!("Copy failed: {e}"), ToastKind::Error),
            },
            AppCommand::PasteImageFromClipboard => match paste_image() {
                Ok(Some(ClipboardContent::Image {
                    width,
                    height,
                    rgba8,
                })) => {
                    let img = DecodedImage::from_rgba8(
                        width,
                        height,
                        rgba8.clone(),
                        ImageSourceFormat::Clipboard,
                        true,
                    );
                    if renderer.upload_image(&img).is_ok() {
                        let _ = event_tx.send(AppEvent::ClipboardImageReady {
                            width,
                            height,
                            rgba8,
                        });
                    }
                }
                Ok(Some(ClipboardContent::Files(files))) => {
                    if let Some(first) = files.into_iter().next() {
                        let _ = event_tx.send(AppEvent::IpcOpenFile { path: first });
                    }
                }
                Ok(None) => {
                    controller
                        .state
                        .hud
                        .show_toast("No image in clipboard", ToastKind::Info);
                }
                Err(e) => {
                    controller
                        .state
                        .hud
                        .show_toast(format!("Paste failed: {e}"), ToastKind::Error);
                }
            },
            AppCommand::RotateActiveImageCw90 => {
                apply_view_transform(
                    controller,
                    renderer,
                    ViewTransform::RotateCw90,
                    "Rotated 90° CW",
                );
            }
            AppCommand::RotateActiveImageCcw90 => {
                apply_view_transform(
                    controller,
                    renderer,
                    ViewTransform::RotateCcw90,
                    "Rotated 90° CCW",
                );
            }
            AppCommand::RotateActiveImage180 => {
                apply_view_transform(
                    controller,
                    renderer,
                    ViewTransform::Rotate180,
                    "Rotated 180°",
                );
            }
            AppCommand::FlipActiveImageHorizontal => {
                apply_view_transform(
                    controller,
                    renderer,
                    ViewTransform::FlipHorizontal,
                    "Flipped Horizontal",
                );
            }
            AppCommand::FlipActiveImageVertical => {
                apply_view_transform(
                    controller,
                    renderer,
                    ViewTransform::FlipVertical,
                    "Flipped Vertical",
                );
            }
            AppCommand::ShowInFolder => {
                if let Some(path) = controller
                    .state
                    .active_image
                    .as_ref()
                    .and_then(|m| m.source_path.as_deref())
                {
                    if let Err(e) = show_in_folder(path) {
                        controller
                            .state
                            .hud
                            .show_toast(format!("Show in folder failed: {e}"), ToastKind::Error);
                    }
                } else {
                    controller
                        .state
                        .hud
                        .show_toast("Image is not saved on disk", ToastKind::Warning);
                }
            }
            AppCommand::SetAsDesktopWallpaper => {
                if let Some(path) = controller
                    .state
                    .active_image
                    .as_ref()
                    .and_then(|m| m.source_path.as_deref())
                {
                    match set_as_desktop_wallpaper(path) {
                        Ok(()) => controller
                            .state
                            .hud
                            .show_toast("Set as desktop wallpaper", ToastKind::Success),
                        Err(e) => controller
                            .state
                            .hud
                            .show_toast(format!("Wallpaper failed: {e}"), ToastKind::Error),
                    }
                } else {
                    controller
                        .state
                        .hud
                        .show_toast("Save image first to set wallpaper", ToastKind::Warning);
                }
            }
            AppCommand::SetWarmStandby(enabled) => {
                if enabled {
                    if owned_ipc_server.is_none() {
                        let (tx, rx) = unbounded::<IpcOpenRequest>();
                        match IpcServer::start(default_pipe_name(), tx, Some(waker)) {
                            Ok(srv) => {
                                *owned_ipc_server = Some(srv);
                                *ipc_rx = Some(rx);
                                controller
                                    .state
                                    .hud
                                    .show_toast("Warm Standby enabled", ToastKind::Success);
                            }
                            Err(e) => {
                                controller.state.hud.show_toast(
                                    format!("Warm Standby failed: {e}"),
                                    ToastKind::Error,
                                );
                            }
                        }
                    } else {
                        controller
                            .state
                            .hud
                            .show_toast("Warm Standby enabled", ToastKind::Info);
                    }
                } else {
                    *owned_ipc_server = None;
                    *ipc_rx = None;
                    controller
                        .state
                        .hud
                        .show_toast("Warm Standby disabled", ToastKind::Info);
                }
            }
            AppCommand::SetUiTheme(_)
            | AppCommand::SetPanMode(_)
            | AppCommand::RequestThumbnails { .. } => {}
            AppCommand::OpenGitHubRepo => {
                if let Err(e) = open_url(window.raw_handle().0, GITHUB_REPO_URL) {
                    controller
                        .state
                        .hud
                        .show_toast(format!("Failed to open browser: {e}"), ToastKind::Error);
                }
            }
            AppCommand::CheckForUpdates { silent } => {
                controller.state.hud.update_status = UpdateStatus::Checking;
                let tx = event_tx.clone();
                let wake = waker;
                let _ = thread::Builder::new()
                    .name("vitro-update-check".into())
                    .spawn(move || {
                        let status = match check_for_update(env!("CARGO_PKG_VERSION")) {
                            Ok(Some(upd)) => UpdateStatus::Available {
                                version: upd.version,
                                download_url: upd.download_url,
                            },
                            Ok(None) => UpdateStatus::UpToDate,
                            Err(e) => UpdateStatus::Failed(e.to_string()),
                        };
                        let _ = tx.send(AppEvent::UpdateStatusChanged { status, silent });
                        wake.wake();
                    });
            }
            AppCommand::InstallUpdate {
                version,
                download_url,
            } => {
                controller.state.hud.update_status = UpdateStatus::Downloading {
                    version: version.clone(),
                };
                controller
                    .state
                    .hud
                    .show_toast(format!("Downloading v{version}…"), ToastKind::Info);
                let tx = event_tx.clone();
                let wake = waker;
                let _ = thread::Builder::new()
                    .name("vitro-update-install".into())
                    .spawn(move || {
                        let status = match download_and_install_update(&version, &download_url) {
                            Ok(()) => UpdateStatus::Installing { version },
                            Err(e) => UpdateStatus::Failed(e.to_string()),
                        };
                        let _ = tx.send(AppEvent::UpdateStatusChanged {
                            status,
                            silent: false,
                        });
                        wake.wake();
                    });
            }
            AppCommand::PrintActiveFile => {
                if let Some(path) = controller
                    .state
                    .active_image
                    .as_ref()
                    .and_then(|m| m.source_path.as_deref())
                {
                    match print_file(window.raw_handle().0, path) {
                        Ok(()) => controller
                            .state
                            .hud
                            .show_toast("Opened Windows Print dialog", ToastKind::Info),
                        Err(e) => controller
                            .state
                            .hud
                            .show_toast(format!("Print failed: {e}"), ToastKind::Error),
                    }
                } else {
                    controller
                        .state
                        .hud
                        .show_toast("Save image first to print", ToastKind::Warning);
                }
            }
            AppCommand::ShareActiveFile => {
                if let Some(path) = controller
                    .state
                    .active_image
                    .as_ref()
                    .and_then(|m| m.source_path.as_deref())
                {
                    match copy_file_to_clipboard_hdrop(path) {
                        Ok(()) => controller.state.hud.show_toast(
                            "Ready to share — file copied (Ctrl+V into any app)",
                            ToastKind::Success,
                        ),
                        Err(e) => controller
                            .state
                            .hud
                            .show_toast(format!("Share failed: {e}"), ToastKind::Error),
                    }
                } else if let Some(ref img) = controller.current_image {
                    match copy_decoded_image(img) {
                        Ok(()) => controller.state.hud.show_toast(
                            "Image copied — Ctrl+V into any app to share",
                            ToastKind::Success,
                        ),
                        Err(e) => controller
                            .state
                            .hud
                            .show_toast(format!("Share failed: {e}"), ToastKind::Error),
                    }
                }
            }
            AppCommand::SaveOrExportActiveImage => {
                if let Some(ref img) = controller.current_image {
                    let src_path = img.source_path.as_deref();
                    match pick_save_as_path(window.raw_handle().0, src_path) {
                        Ok(Some(sel)) => {
                            let res: Result<(), String> = match sel.format {
                                ExportFormat::Original => {
                                    if let Some(src) = src_path {
                                        if src == sel.path.as_path() {
                                            Ok(())
                                        } else {
                                            std::fs::copy(src, &sel.path)
                                                .map(|_| ())
                                                .map_err(|e| e.to_string())
                                        }
                                    } else {
                                        export_png(img, &sel.path).map_err(|e| e.to_string())
                                    }
                                }
                                ExportFormat::Png => {
                                    export_png(img, &sel.path).map_err(|e| e.to_string())
                                }
                                ExportFormat::Jpeg => {
                                    export_jpeg(img, &sel.path).map_err(|e| e.to_string())
                                }
                                ExportFormat::Webp => {
                                    export_webp(img, &sel.path).map_err(|e| e.to_string())
                                }
                            };
                            match res {
                                Ok(()) => {
                                    let name = sel
                                        .path
                                        .file_name()
                                        .and_then(|n| n.to_str())
                                        .unwrap_or("image");
                                    controller
                                        .state
                                        .hud
                                        .show_toast(format!("Saved {name}"), ToastKind::Success);
                                }
                                Err(e) => controller
                                    .state
                                    .hud
                                    .show_toast(format!("Save failed: {e}"), ToastKind::Error),
                            }
                        }
                        Ok(None) => {}
                        Err(e) => controller
                            .state
                            .hud
                            .show_toast(format!("Save dialog failed: {e}"), ToastKind::Error),
                    }
                }
            }
            AppCommand::WatchFile { path } => {
                start_or_update_watcher(active_watcher, path, event_tx, waker);
            }
            AppCommand::SetAlwaysOnTop(pinned) => {
                window.set_always_on_top(pinned);
            }
            AppCommand::SetFullscreen(fs) => {
                window.set_fullscreen(fs);
            }
            AppCommand::ClearImage => {
                renderer.clear_image();
                outcome.redraw_requested = true;
            }
            AppCommand::RequestRedraw => {
                outcome.redraw_requested = true;
            }
            AppCommand::CloseWindow => {
                outcome.close_requested = true;
            }
        }
    }

    if let Some(min_gen) = max_cancel_gen {
        decode_pool.cancel_stale(min_gen);
    }
    if let Some((path, generation, load_exif)) = latest_immediate {
        decode_pool.request_decode(path, generation, load_exif);
    }
    if !prefetch_targets.is_empty() {
        let active = controller.state.folder.current_path().map(PathBuf::from);
        decode_pool.schedule_prefetch_targets(active, prefetch_targets, prefetch_gen);
    }

    outcome
}

/// Advances animated GIF/WebP playback timer and uploads the next frame to the GPU when due.
fn advance_animation_playback(
    controller: &mut AppController,
    renderer: &mut D3D11Renderer,
    dt_sec: f32,
) -> bool {
    let Some(img) = &controller.current_image else {
        return false;
    };
    let Some(anim) = &img.animation else {
        return false;
    };
    if !anim.is_animated() {
        return false;
    }

    let count = anim.frame_count();
    let idx = controller.state.hud.current_anim_frame % count;

    if controller.state.hud.playback_paused {
        // Upload paused frame if stepped via ',' / '.'
        if controller.state.hud.anim_elapsed_ms == 0.0 {
            let f = &anim.frames[idx];
            let _ = renderer.update_animation_frame(f.width, f.height, &f.rgba8);
            controller.state.hud.anim_elapsed_ms = 0.001;
            return true;
        }
        return false;
    }

    let delay_ms = anim.frames[idx].delay_ms.max(16) as f32;
    controller.state.hud.anim_elapsed_ms += dt_sec * 1000.0;
    if controller.state.hud.anim_elapsed_ms >= delay_ms {
        controller.state.hud.anim_elapsed_ms -= delay_ms;
        let next_idx = (idx + 1) % count;
        controller.state.hud.current_anim_frame = next_idx;
        let f = &anim.frames[next_idx];
        let _ = renderer.update_animation_frame(f.width, f.height, &f.rgba8);
        return true;
    }
    false
}

fn apply_view_transform(
    controller: &mut AppController,
    renderer: &mut D3D11Renderer,
    transform: ViewTransform,
    toast_label: &str,
) {
    if let Some(ref img) = controller.current_image {
        match transform_decoded_view(img, transform) {
            Ok(transformed) => {
                if let Err(e) = renderer.upload_image(&transformed) {
                    controller
                        .state
                        .hud
                        .show_toast(format!("GPU upload failed: {e}"), ToastKind::Error);
                } else {
                    let meta = vitro_core::ActiveImageMeta::from_decoded(&transformed);
                    controller.state.camera.set_image_size(
                        transformed.width,
                        transformed.height,
                        controller.state.viewport,
                        false,
                    );
                    controller.state.active_image = Some(meta);
                    controller.current_image = Some(Arc::new(transformed));
                    controller
                        .state
                        .hud
                        .show_toast(toast_label, ToastKind::Info);
                }
            }
            Err(e) => {
                controller
                    .state
                    .hud
                    .show_toast(format!("{e}"), ToastKind::Warning);
            }
        }
    }
}

fn start_or_update_watcher(
    active_watcher: &mut Option<(PathBuf, ActiveFileWatcher)>,
    path: PathBuf,
    event_tx: &Sender<AppEvent>,
    waker: WindowWaker,
) {
    if let Some((watched, watcher)) = active_watcher.as_mut() {
        if watched == &path {
            return;
        }
        // Zero-cost in-place retarget when scrolling between photos in the same folder:
        // avoids blocking the UI thread on thread join or spawning a new watcher thread!
        if watcher.set_target_file(path.clone()) {
            *watched = path;
            return;
        }
    }
    *active_watcher = None;
    let tx = event_tx.clone();
    if let Ok(watcher) = ActiveFileWatcher::start(path.clone(), waker, move |modified_path| {
        let _ = tx.send(AppEvent::FileModified {
            path: modified_path,
        });
    }) {
        *active_watcher = Some((path, watcher));
    }
}

fn file_disk_stamp(path: &Path) -> Option<(PathBuf, u64, Option<SystemTime>)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((path.to_path_buf(), meta.len(), meta.modified().ok()))
}

fn emit_startup_trace(as_json: bool) {
    use std::io::Write as _;
    let report = startup_report();
    let mut out = std::io::stdout().lock();
    if as_json {
        let _ = writeln!(out, "{}", report.to_json());
    } else {
        let _ = write!(out, "{}", report.to_table());
        let _ = writeln!(out, "{}", report.to_json());
    }
    let _ = out.flush();
}
