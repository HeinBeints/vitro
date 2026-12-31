# Vitro Patch Notes

Chronological log (newest first) of every patch, commit, and edit made to **Vitro** (`HeinBeints/vitro`).

> **Mandatory Contribution Rule (see `AGENTS.md`):** Every commit **must** prepend a new entry under the active release section below in the **same commit**, listing the date, author, summary, all edits, and modified/added/removed files.

### Entry Template

```markdown
### YYYY-MM-DD — `<type>(<scope>): <short summary>` (`<author>`)
- **Edits:**
  - Concise description of each feature, fix, refactor, or behavior change.
- **Files:**
  - `path/to/file.rs` — short note on what changed
```

---

## v0.2.0 (Active Development — Merged to `main`)

### 2026-12-31 — `feat(bench): add PERF_LOG.md regression log, record_perf_log.ps1 & restore zero-I/O Phase 0 Warm IPC` (`HeinBeints`)
- **Edits:**
  - Created `PERF_LOG.md` anchored with the `v0.1.0` (`aa200aa`) baseline and a live `v0.2.0` benchmark entry (`70.32 ms` Cold HW, `1.48 ms` Warm IPC, `42.75 ms` Cold WARP, competitor race vs IrfanView/ImageGlass/Windows Photos, plus collapsible "For Nerds" QPC phase breakdown, 4K rapid-scroll RAM/click stress test, decode microbenchmarks, and invariant checks).
  - Created `benches/record_perf_log.ps1` — one-command pre-upload release benchmarker that rebuilds `target\release\vitro.exe`, runs Cold HW + Warm Standby IPC + Cold WARP + installed competitors + "For Nerds" deep benchmarks on a deterministic 4K gradient fixture matching `v0.1.0`, computes deltas vs `v0.1.0`, and prepends results to `PERF_LOG.md`.
  - Restored zero-`vitro.toml`-I/O Phase 0 Warm Standby IPC handoff in `crates/vitro-app/src/runtime.rs` so `--daemon` and Settings -> Warm Standby work immediately (`1.48 ms` p50) while preserving default multi-instance windows when Warm Standby is off.
  - Updated `AGENTS.md` to require running `benches/record_perf_log.ps1` into `PERF_LOG.md` before every release/upload and indexed the new files.
- **Files:**
  - `PERF_LOG.md` *(added)* — persistent version-over-version performance log with `v0.1.0` baseline + live `v0.2.0` results
  - `benches/record_perf_log.ps1` *(added)* — automated pre-upload benchmark & `PERF_LOG.md` logger
  - `crates/vitro-app/src/runtime.rs` — removed Phase 0 `vitro.toml` disk check before Warm Standby IPC handoff
  - `AGENTS.md`, `PATCH_NOTES.md` — documented pre-upload perf-log rule and recorded this commit

### 2026-12-31 — `perf(v0.2.0): slash fast-scroll RAM spikes, fix dropped rapid clicks & remove navigation lag` (`HeinBeints`)
- **Edits:**
  - **Zero-copy `Arc<DecodedImage>` pipeline:** Switched `DecodePoolEvent::ImageDecoded`, `AppEvent::ImageDecoded`, and `AppController::current_image` from owned `Box<DecodedImage>` / deep-cloned pixel buffers to shared `Arc<DecodedImage>`, eliminating 30–100 MB main-thread/worker `memcpy` stalls and halving active image RAM.
  - **Strict sliding-window cache & concurrency caps (`DecodePool`):** Lowered default cache budget from `512 MiB` to `128 MiB` (`sanitize` clamp `16..=2048`), tightened `AppController::prefetch_window` from `5` to `2` (`DEFAULT_PREFETCH_WINDOW = 3`), immediately pruned out-of-window entries (dropping evicted buffers outside the cache mutex), stopped pinning single oversized images exceeding the budget, capped workers to `(num_cpus / 2).clamp(2, 4)` with `MAX_CONCURRENT_IMMEDIATE = 2` and `MAX_CONCURRENT_PREFETCH = 1` (pausing prefetches while any immediate decode is active), and coalesced in-flight `Prefetch` + `Immediate` requests for the same path.
  - **D3D11/WDDM GPU texture reuse & commit trimming:** Reused the existing `ID3D11Texture2D` in-place via `UpdateSubresource` when `(width, height, mip_count, format)` match, and flushed + invoked `IDXGIDevice3::Trim()` on texture reallocation, `clear_image()`, and idle transitions — eliminating ~500 MB of WDDM driver texture-pool Private Bytes bloat during rapid 4K scrolling.
  - **Fixed dropped fast clicks on Prev/Next & mouse side buttons:** Handled `WM_LBUTTONDBLCLK` over HUD controls in `runtime.rs` (running `handle_hud_click` on repeatable buttons like `PrevImage`/`NextImage` and toggling maximize on `TopBarBackground`), handled `WM_XBUTTONDBLCLK` in `window.rs` for rapid mouse Back/Forward clicks, and woke HUD activity on mouse clicks.
  - **Eliminated UI-thread stalls & redundant work during navigation:** Added zero-cost in-place target retargeting (`ActiveFileWatcher::set_target_file`) so scrolling within a folder no longer blocks the UI thread on `JoinHandle::join()` or respawns an OS thread; coalesced navigation command bursts and queued `ImageDecoded` GPU uploads in `runtime.rs`; honored `AppCommand::RequestRedraw` on navigation; displayed `folder.current_path()` immediately in the top bar; skipped redundant `MouseMove` redraws/pixel probes when the Inspector is closed; skipped full-buffer alpha scans on opaque PNGs and removed a wasted `img.clone()` in `transform_decoded_view`.
  - **Optimized Filmstrip thumbnails:** Made `ThumbWorker` lazy-spawn on first open, prioritized EXIF fast-preview decoding (`extract_fast_preview`) over full-resolution decode, added mid-batch preemption on scroll, and replaced the 160-entry blanket clear with synchronized 96-entry distance-based eviction across `AppController`, `ThumbWorker`, and `D2dOverlay`.
  - **Added regression & stress tests:** Verified bounded concurrency, out-of-window eviction, in-flight coalescing, `Arc::ptr_eq` zero-copy sharing, oversized-image non-pinning, same-folder watcher retargeting, `WM_XBUTTONDBLCLK`/`WM_LBUTTONDBLCLK`, immediate navigation redraws, and D3D11 in-place reuse + reallocation.
- **Files:**
  - `crates/vitro-core/src/config.rs` — default `cache_mb = 128`, clamp `16..=2048`
  - `crates/vitro-core/src/messages.rs` — `AppEvent::ImageDecoded` uses `Arc<DecodedImage>`
  - `crates/vitro-decode/src/prefetch.rs` — zero-copy `Arc`, sliding-window eviction outside lock, concurrency caps, in-flight coalescing
  - `crates/vitro-decode/src/tier1.rs` — skip alpha pixel scan on opaque PNG colorspaces
  - `crates/vitro-decode/src/export.rs` — avoid cloning full mip chain in `transform_decoded_view`
  - `crates/vitro-decode/tests/decode_tests.rs` — rapid-scrub RAM/concurrency/coalescing stress test
  - `crates/vitro-win32/src/watcher.rs` — `ActiveFileWatcher::set_target_file` in-place retarget + unit test
  - `crates/vitro-win32/src/window.rs` — handle `WM_XBUTTONDBLCLK` + double-click unit test
  - `crates/vitro-gfx/src/device.rs` — `GpuDevice::trim()` via `IDXGIDevice3::Trim`
  - `crates/vitro-gfx/src/image_pass.rs` — in-place `UpdateSubresource` texture reuse when dimensions/format match
  - `crates/vitro-gfx/src/renderer.rs` — `trim_gpu_memory()` and automatic `Flush` + `Trim` on texture reallocation / `clear_image`
  - `crates/vitro-gfx/src/d2d_overlay.rs` — show `folder.current_path()` immediately in top bar; synced 96-entry thumbnail bitmap pruning
  - `crates/vitro-gfx/tests/warp_visual.rs` — in-place reuse & reallocation visual regression test
  - `crates/vitro-app/src/controller.rs` — `Arc<DecodedImage>`, `prefetch_window = 2`, immediate `RequestRedraw`, distance-based filmstrip eviction + unit test
  - `crates/vitro-app/src/thumb_worker.rs` — lazy spawn, EXIF fast-preview first, mid-batch preemption, synced requested pruning
  - `crates/vitro-app/src/runtime.rs` — double-click HUD click dispatch, navigation burst & GPU upload coalescing, `RequestRedraw` honoring, idle GPU trim, `MouseMove` redraw gating, in-place watcher retargeting
  - `AGENTS.md`, `PATCH_NOTES.md` — updated architecture notes and patch log

### 2026-12-31 — `docs: merge dev/0ilen into main, add PATCH_NOTES.md & enforce per-commit logging` (`HeinBeints`)
- **Edits:**
  - Merged `dev/0ilen` (`aa200aa..c3c11ba`, 7 commits) into `main`.
  - Created `PATCH_NOTES.md` documenting every patch and edit across `v0.1.0` and `v0.2.0`.
  - Updated `AGENTS.md` to enforce per-commit `PATCH_NOTES.md` updates, updated the current `v0.2.0` release binary size (`2.64 MB`), and indexed new `v0.2.0` modules (`PATCH_NOTES.md`, `crates/vitro-win32/src/updater.rs`, `crates/vitro-app/src/thumb_worker.rs`).
- **Files:**
  - `PATCH_NOTES.md` *(added)* — full patch & edit history + entry template
  - `AGENTS.md` — added mandatory patch-notes rule and updated file index & release size note

### 2026-12-30 — `c3c11ba` — `feat(v0.2.0): zero-flash exit, hover tooltips & filmstrip labels, unified Zoom presets + exact % input, fullscreen cursor auto-hide` (`0ilen`)
- **Edits:**
  - Implemented zero-flash window teardown/exit path in Win32 window handling and app runtime.
  - Added hover dwell tracking (`hover_dwell_sec`), interactive HUD hover tooltips, and filename labels on filmstrip thumbnails.
  - Added unified Zoom popover (`zoom_popover_open`, `zoom_popover_anim`, `zoom_popover_anchor`) with clickable zoom presets (`ZoomPreset`) and exact percentage text input (`zoom_input_text`).
  - Added fullscreen cursor auto-hide when the pointer stays idle in fullscreen mode.
  - Extended headless WARP visual regression coverage for new HUD states.
- **Files:**
  - `crates/vitro-app/src/controller.rs` — zoom input and popover state handling
  - `crates/vitro-app/src/hud_interact.rs` — zoom preset clicks, popover interactions, hover dwell tracking
  - `crates/vitro-app/src/runtime.rs` — zero-flash exit lifecycle, zoom input keyboard handling, fullscreen cursor auto-hide
  - `crates/vitro-core/src/hud.rs` — `zoom_popover_open`, `zoom_popover_anim`, `zoom_popover_anchor`, `zoom_input_text`, `hover_dwell_sec`
  - `crates/vitro-gfx/src/d2d_overlay.rs` — hover tooltip rendering, filmstrip labels, zoom popover + exact `%` input rendering
  - `crates/vitro-gfx/src/glass_hud.rs` — `ZoomPreset(u16)` hit target, `zoom_popover` layout and opacity
  - `crates/vitro-gfx/tests/warp_visual.rs` — WARP visual tests for new HUD layout fields
  - `crates/vitro-win32/src/window.rs` — zero-flash close/hide handling and fullscreen cursor visibility control

### 2026-12-30 — `6b21526` — `feat(v0.2.0): fix pan_mode startup sync, safe-area fit & bottom Fit button, toggleable Filmstrip, scrollable Inspector, Undo countdown toast, theme swatches & Shift+C hint` (`0ilen`)
- **Edits:**
  - Fixed `pan_mode` startup synchronization between `vitro.toml` config and `SpringCamera`.
  - Implemented safe-area image fitting (accounting for HUD chrome/filmstrip bounds) and added a bottom `Fit` button.
  - Added a toggleable bottom Filmstrip (`H` shortcut) backed by a new background thumbnail worker (`ThumbWorker` + `FilmstripThumb` cache) with horizontal scrolling and click-to-jump navigation.
  - Made the Phase 2 Inspector drawer vertically scrollable (`scroll_offset`, `inspector_scroll_offset`, `inspector_max_scroll`).
  - Upgraded Delete/Cull undo toast with a live countdown indicator and interactive Undo action (`undo_action`).
  - Added visual color swatches for themes in Settings and a `Shift+C` pixel-copy hint in the Inspector/HUD.
- **Files:**
  - `crates/vitro-app/src/thumb_worker.rs` *(added)* — async background thumbnail generator (`ThumbWorker`, `make_thumbnail`)
  - `crates/vitro-app/src/main.rs` — registered `thumb_worker` module
  - `crates/vitro-app/src/controller.rs` — filmstrip toggle, thumbnail cache updates, pan-mode sync, undo action dispatch
  - `crates/vitro-app/src/hud_interact.rs` — filmstrip item clicks, bottom Fit button, Inspector scroll handling, undo toast button
  - `crates/vitro-app/src/runtime.rs` — `ThumbWorker` lifecycle, safe-area viewport updates, scroll routing
  - `crates/vitro-app/src/shortcuts.rs` — added `H` (`Action::ToggleFilmstrip`)
  - `crates/vitro-core/src/camera.rs` — safe-area fit math and pan-mode synchronization
  - `crates/vitro-core/src/hud.rs` — `undo_action`, `filmstrip_open`, `filmstrip_anim`, `filmstrip_scroll`
  - `crates/vitro-core/src/inspector.rs` — `scroll_offset`
  - `crates/vitro-core/src/lib.rs` — re-exported `FilmstripThumb`
  - `crates/vitro-core/src/messages.rs` — `FilmstripThumb`, `filmstrip_thumbs` state map, filmstrip/safe-area events
  - `crates/vitro-gfx/src/d2d_overlay.rs` — filmstrip thumbnails rendering, scrollable Inspector clipping, undo countdown toast, theme swatches, `Shift+C` hint
  - `crates/vitro-gfx/src/glass_hud.rs` — `FilmstripItem(usize)` hit targets, `filmstrip_bar`, `filmstrip_opacity`, `filmstrip_items`, `inspector_scroll_offset`, `inspector_max_scroll`
  - `crates/vitro-gfx/tests/warp_visual.rs` — updated WARP HUD tests

### 2026-12-30 — `361b341` — `feat(v0.2.0): squarish UI, Discord Dark & Onyx themes, centered nav chevrons, compact toast, Pan modes, Keybinds modal, UI scale fix & WinHTTP auto-updater` (`0ilen`)
- **Edits:**
  - Refined HUD geometry to a crisp squarish aesthetic with centered navigation chevrons and compact notification toasts.
  - Added selectable UI themes (`UiTheme::Discord` default warm graphite and `UiTheme::Onyx` deep monochrome) persisted in `vitro.toml`.
  - Added selectable camera Pan Modes (`PanMode::Fluid`, `PanMode::Stiff`, `PanMode::Free`) persisted in `vitro.toml` and cyclable via `W`.
  - Added interactive Keybinds modal (`F1` / `Shift+?`) listing viewer, editing, culling, and Inspector shortcuts.
  - Fixed UI scaling consistency and added keyboard UI scale controls (`Ctrl+Shift++`, `Ctrl+Shift+-`, `Ctrl+Shift+0`).
  - Added a pure-Rust, zero-external-JSON-crate WinHTTP GitHub Releases update checker and self-updater (`crates/vitro-win32/src/updater.rs`) with `auto_check_updates` config and `UpdateStatus` UI feedback, plus `open_url` shell helper.
- **Files:**
  - `crates/vitro-win32/src/updater.rs` *(added)* — WinHTTP GitHub Releases check, PE validation, temp download, and hidden swap-and-relaunch updater
  - `crates/vitro-win32/Cargo.toml` — enabled WinHTTP Win32 feature
  - `crates/vitro-win32/src/lib.rs` — exported `updater` and `open_url`
  - `crates/vitro-win32/src/shell_actions.rs` — added `open_url`
  - `crates/vitro-win32/src/window.rs` — keyboard/input wiring for new shortcuts
  - `crates/vitro-core/src/config.rs` — `UiTheme`, `PanMode`, `theme`, `pan_mode`, `auto_check_updates`
  - `crates/vitro-core/src/camera.rs` — `Fluid` / `Stiff` / `Free` panning physics and bounds clamping
  - `crates/vitro-core/src/hud.rs` — `UpdateStatus`, `keybinds_open`, `keybinds_anim`, `update_status`
  - `crates/vitro-core/src/lib.rs` — exported `UiTheme`, `PanMode`, `UpdateStatus`
  - `crates/vitro-core/src/messages.rs` — `SetUiTheme`, `SetPanMode`, updater commands/events
  - `crates/vitro-app/src/controller.rs` — theme, pan-mode, keybinds modal, and update-status state machine
  - `crates/vitro-app/src/hud_interact.rs` — Settings theme/pan-mode/updater buttons and Keybinds modal hit-testing
  - `crates/vitro-app/src/input.rs` — mapped `F1` / extra keys
  - `crates/vitro-app/src/runtime.rs` — background update check/install threads and live theme/pan updates
  - `crates/vitro-app/src/shortcuts.rs` — `W` (`CyclePanMode`), `F1`/`Shift+/` (`ToggleKeybinds`), `Ctrl+Shift+ +/-/0` (`AdjustUiScale`/`ResetUiScale`)
  - `crates/vitro-gfx/src/d2d_overlay.rs` — Discord Dark & Onyx palettes, squarish controls, centered nav chevrons, compact toast, Keybinds modal rendering
  - `crates/vitro-gfx/src/glass_hud.rs` — `ThemeOption`, `PanModeOption`, `keybinds_modal` layout & hit targets
  - `crates/vitro-gfx/src/image_pass.rs` — theme-aware canvas clear/backdrop handling
  - `crates/vitro-gfx/tests/warp_visual.rs` — WARP coverage for themes and Keybinds modal

### 2026-12-29 — `ac078ce` — `feat(v0.2.0): live smooth window resize, monitor-relative UI scale, fix Zoom/UI Scale sliders, diffused top/bottom shadows, Alt-Tab icon, multi-instance & squarish hovers` (`0ilen`)
- **Edits:**
  - Implemented live smooth window resize rendering during Win32 `WM_ENTERSIZEMOVE` / `WM_SIZE` modal drag loops.
  - Added monitor-relative UI scaling (`monitor_width`, `monitor_height`) and live UI scale drag preview (`ui_scale_preview`).
  - Fixed Zoom and UI Scale slider drag/scrub behavior.
  - Added diffused top and bottom gradient shadows behind HUD bars for legibility over bright images.
  - Wired embedded icon properly for Alt-Tab / taskbar switcher and enabled smooth multi-instance window behavior.
  - Updated HUD button hover highlights to squarish rounded rectangles.
- **Files:**
  - `crates/vitro-win32/src/window.rs` — live resize paint callback, monitor dimensions query, Alt-Tab `WM_SETICON` handling
  - `crates/vitro-win32/src/lib.rs` — exported monitor size / resize helpers
  - `crates/vitro-core/src/hud.rs` — `ui_scale_preview`
  - `crates/vitro-core/src/messages.rs` — `monitor_width`, `monitor_height`
  - `crates/vitro-app/src/hud_interact.rs` — fixed Zoom & UI Scale slider drag tracking
  - `crates/vitro-app/src/runtime.rs` — live resize callback integration, monitor-relative scale updates, multi-instance flow
  - `crates/vitro-gfx/src/glass_hud.rs` — monitor-relative scaling math and squarish hover geometry
  - `crates/vitro-gfx/src/d2d_overlay.rs` — diffused top/bottom shadows and squarish hover rendering

### 2026-12-29 — `a18f6e0` — `feat(v0.2.0): dark Antigravity monochrome theme, Chrome-animated Settings & Warm Standby toggle, right-click View/Zoom/OS menu, fix DWM caption band` (`0ilen`)
- **Edits:**
  - Introduced dark monochrome theme styling across HUD chrome and image canvas.
  - Added Chrome-style animated Settings popover (`settings_anim`) with an interactive Warm Standby toggle (`SetWarmStandby`).
  - Added custom right-click context menu (`context_menu_open`, `context_menu_pos`, `context_menu_anim`) with View transforms (`RotateCw90`, `RotateCcw90`, `FlipHorizontal`, `FlipVertical`), inline Zoom slider (`ctx_zoom_slider_track`), and OS shell actions (`Show in Explorer`, `Set as Desktop Wallpaper`).
  - Generalized image view transforms in `vitro-decode::export` via `ViewTransform` and `transform_decoded_view`.
  - Fixed the stray DWM caption band artifact on frameless windows in `window.rs`.
- **Files:**
  - `crates/vitro-decode/src/export.rs` — added `ViewTransform` enum and `transform_decoded_view` (90° CW/CCW, horizontal/vertical flip)
  - `crates/vitro-decode/src/lib.rs` — re-exported `ViewTransform` and `transform_decoded_view`
  - `crates/vitro-win32/src/shell_actions.rs` — added `show_in_folder` and `set_as_desktop_wallpaper`
  - `crates/vitro-win32/src/lib.rs` — re-exported new shell actions
  - `crates/vitro-win32/src/window.rs` — fixed DWM non-client caption band / `WM_NCCALCSIZE` handling
  - `crates/vitro-core/src/config.rs` — Warm Standby toggle config updates
  - `crates/vitro-core/src/hud.rs` — `settings_anim`, `context_menu_open`, `context_menu_pos`, `context_menu_anim`
  - `crates/vitro-core/src/messages.rs` — `SetWarmStandby(bool)` and view transform commands
  - `crates/vitro-app/src/controller.rs` — view transform and Warm Standby command handling
  - `crates/vitro-app/src/hud_interact.rs` — right-click context menu, zoom slider, and animated Settings interactions
  - `crates/vitro-app/src/runtime.rs` — context menu wiring, Warm Standby toggle execution, view transform application
  - `crates/vitro-gfx/src/d2d_overlay.rs` — dark monochrome styling, animated Settings drawer, context menu rendering
  - `crates/vitro-gfx/src/glass_hud.rs` — `context_menu` layout/opacity and `ctx_zoom_slider_track`
  - `crates/vitro-gfx/src/image_pass.rs` — dark backdrop canvas pass updates
  - `crates/vitro-gfx/tests/warp_visual.rs` — updated WARP visual tests

### 2026-12-29 — `6c39087` — `feat(v0.2.0): high-res UI scaling, top-right Settings pill, branded image document icon & remove Share button` (`0ilen`)
- **Edits:**
  - Added configurable high-resolution `ui_scale` setting in `vitro.toml` (`VitroConfig::ui_scale`) with a live slider (`ui_scale_slider_track`).
  - Added top-right Settings pill (`settings_pill`) and Settings popover (`settings_popover`, `Ctrl+,` shortcut).
  - Upgraded pure-Rust `.res` icon generator in `crates/vitro-app/build.rs` with multi-size icon groups including a dedicated branded image document icon for file associations in `register.rs`.
  - Removed the Share button from the top action pill to keep chrome minimal.
- **Files:**
  - `crates/vitro-app/build.rs` — added multi-group procedural icon generation (`write_icon_group`) for app + document association icons
  - `crates/vitro-win32/src/register.rs` — pointed HKCU file-association `DefaultIcon` to the new document icon resource
  - `crates/vitro-core/src/config.rs` — added `ui_scale: f32` with validation/clamping
  - `crates/vitro-core/src/hud.rs` — added `settings_open: bool`
  - `crates/vitro-app/src/controller.rs` — Settings toggle and UI scale state updates
  - `crates/vitro-app/src/hud_interact.rs` — Settings pill/popover & UI scale slider interactions; removed Share action
  - `crates/vitro-app/src/runtime.rs` — propagated `ui_scale` to HUD/renderer and persisted changes
  - `crates/vitro-app/src/shortcuts.rs` — added `Ctrl+,` (`Action::ToggleSettings`)
  - `crates/vitro-gfx/src/glass_hud.rs` — `settings_pill`, `settings_popover`, `ui_scale_slider_track`; scaled HUD metrics
  - `crates/vitro-gfx/src/d2d_overlay.rs` — rendered Settings pill/popover and scaled DirectWrite fonts/icons

### 2026-12-29 — `7e293a6` — `feat(v0.2.0): hide console window, Windows-style frosted chrome, action pill, status bar, edge arrows, hot-reload & OpenWithProgids` (`0ilen`)
- **Edits:**
  - Bumped workspace version to `0.2.0` and configured Windows GUI subsystem (`#![windows_subsystem = "windows"]`) with console attachment for CLI/trace flags so launching images never flashes a terminal window.
  - Added Windows-style frosted chrome with a top action pill (`action_pill`), bottom status bar, and left/right edge navigation arrows (`left_arrow`, `right_arrow`).
  - Implemented pure-Rust 90° CW rotation and PNG / WebP / WIC-JPEG image export (`crates/vitro-decode/src/export.rs`).
  - Added native Windows Save As (`IFileSaveDialog`), Print (`ShellExecuteW`), and `CF_HDROP` clipboard copy (`crates/vitro-win32/src/shell_actions.rs`).
  - Added zero-polling overlapped `ReadDirectoryChangesW` live file hot-reload watcher (`crates/vitro-win32/src/watcher.rs`) preserving camera state on external edits.
  - Extended HKCU default-app registration (`register.rs`) with per-extension `OpenWithProgids`.
  - Added `AGENTS.md` contributor & AI agent operational map.
- **Files:**
  - `AGENTS.md` *(added)* — architecture, invariants, cbuffer contracts, and verification commands
  - `crates/vitro-decode/src/export.rs` *(added)* — `rotate_decoded_cw90`, `decoded_to_rgba8`, `export_png`, `export_webp`, `export_jpeg`
  - `crates/vitro-win32/src/shell_actions.rs` *(added)* — `ExportFormat`, `SaveDialogSelection`, `pick_save_as_path`, `resolve_export_format`, `print_file`, `copy_file_to_clipboard_hdrop`
  - `crates/vitro-win32/src/watcher.rs` *(added)* — `ActiveFileWatcher` live hot-reload via overlapped `ReadDirectoryChangesW`
  - `Cargo.toml`, `Cargo.lock` — bumped workspace version to `0.2.0`
  - `crates/vitro-app/build.rs` — build metadata updates
  - `crates/vitro-app/src/main.rs` — GUI subsystem + on-demand console attach for CLI flags
  - `crates/vitro-app/src/controller.rs` — `pending_hot_reload`, rotate/save/print commands
  - `crates/vitro-app/src/hud_interact.rs` — action pill & edge arrow hit-testing
  - `crates/vitro-app/src/runtime.rs` — `ActiveFileWatcher` integration, export/print/rotate execution
  - `crates/vitro-app/src/shortcuts.rs` — `Ctrl+S` (Save/Export), `Ctrl+P` (Print), `Ctrl+R` (Rotate CW)
  - `crates/vitro-core/src/messages.rs` — hot-reload and quick-action commands/events
  - `crates/vitro-decode/src/lib.rs`, `crates/vitro-decode/tests/decode_tests.rs` — exported `export` module and updated tests
  - `crates/vitro-gfx/src/d2d_overlay.rs`, `crates/vitro-gfx/src/glass_hud.rs`, `crates/vitro-gfx/src/device.rs`, `crates/vitro-gfx/tests/warp_visual.rs` — frosted chrome, action pill, status bar, edge arrows, WARP tests
  - `crates/vitro-win32/src/lib.rs`, `crates/vitro-win32/src/register.rs` — exported `shell_actions`/`watcher` and added per-extension `OpenWithProgids`

---

## v0.1.0 (Initial Release)

### 2026-12-29 — `aa200aa` — `docs: document full infrastructure and agent optimization guide` (`HeinBeints`)
- **Edits:**
  - Expanded `README.md` with full architecture, build infrastructure, benchmark harness usage, and performance optimization guide.
  - Updated Scoop (`packaging/scoop/vitro.json`) and WinGet (`packaging/winget/vitro.yaml`) release manifests.
- **Files:**
  - `README.md` — infrastructure and optimization documentation
  - `packaging/scoop/vitro.json` — Scoop manifest updates
  - `packaging/winget/vitro.yaml` — WinGet manifest updates

### 2026-12-29 — `84189ab` — `feat: initial Vitro v0.1.0 release` (`HeinBeints`)
- **Edits:**
  - Initial pure-Rust 6-crate workspace (`vitro-trace`, `vitro-core`, `vitro-decode`, `vitro-win32`, `vitro-gfx`, `vitro-app`) with zero C/C++/CMake/NASM dependencies and zero runtime `d3dcompiler_47.dll` imports.
  - Implemented 3-phase First-Pixel-First startup architecture: hidden Win32 window + D3D11/DirectComposition first quad (`t0..t4`), deferred Phase 1 HUD/Direct2D/Dual-Kawase/folder scan (`t5`), and zero-cost lazy Phase 2 GPU Inspector (`PSMainInspector`, channel swizzle, 3×3 tiling, HDR tone mapping, mip scrub, and 256-bin compute histogram).
  - Implemented 3-tier hybrid decoder: Tier 1 SIMD JPEG/PNG/GIF/WebP/BMP/ICO, Tier 2 lazy COM WIC (HEIC/AVIF/TIFF/RAW/JXR + ICC/HDR), Tier 3 pure-Rust EXR/HDR/TGA/DDS (BC1–BC7 pass-through)/KTX2 + lazy EXIF + ~100ns CPU BC1–BC7 pixel probe + generational `DecodePool` prefetcher.
  - Implemented Win32 shell integration: DWM Acrylic/Mica backdrop, Explorer `StrCmpLogicalW` folder sort, silent `IFileOperation` Recycle Bin delete & `$Recycle.Bin` restore, collision-safe quick-culling with undo, alpha-preserving PNG + `CF_DIBV5` clipboard, User-SID DACL overlapped Named-Pipe Warm Standby IPC, and zero-admin HKCU default-app registration.
  - Added 10 precompiled SM 5.0 HLSL shaders (`image_quad.hlsl`, `glass_kawase.hlsl`, `histogram_cs.hlsl`), pure-Rust `.res` manifest/icon packer, headless WARP visual/compute test suite, decode benchmarks, startup race harness, Scoop/WinGet manifests, and GitHub Actions CI/release/bench workflows.
- **Files:**
  - `.github/workflows/{ci.yml,release.yml,bench.yml}`, `Cargo.toml`, `Cargo.lock`, `README.md`, `LICENSE-MIT`, `LICENSE-APACHE`, `.gitignore`
  - `shaders/{image_quad.hlsl,glass_kawase.hlsl,histogram_cs.hlsl}`
  - `crates/vitro-trace/`, `crates/vitro-core/`, `crates/vitro-decode/`, `crates/vitro-win32/`, `crates/vitro-gfx/`, `crates/vitro-app/`
  - `benches/{decode_bench.rs,startup_race.ps1}`, `packaging/{vitro.manifest,scoop/vitro.json,winget/vitro.yaml}`, `docs/assets/*`
