# AGENTS.md — Vitro AI Agent & Contributor Guide

This file is the single-source operational map for AI coding agents and developers collaborating on **Vitro** (`HeinBeints/vitro`). Read this first instead of rescanning the repository.

---

## 1. Project Overview & Hard Targets

**Vitro** is a pure-Rust, sub-35ms cold-start (`1.53 ms` p50 warm IPC), glassmorphic Windows 10/11 image viewer built directly on **Win32 + Direct3D 11 + DirectComposition + Direct2D/DirectWrite + HLSL SM 5.0**.

### Non-Negotiable Release & Runtime Targets
- **Pure-Rust build**: **ZERO** C/C++/CMake/NASM/LLVM/`fxc.exe`/`rc.exe`/vcpkg build dependencies. CI audits `cargo tree --workspace --prefix none` and fails if `cc`, `cmake`, `nasm-rs`, `vcpkg`, or `pkg-config` appear.
- **Zero runtime `d3dcompiler_47.dll` import**: All 10 HLSL shaders are precompiled to DXBC in `crates/vitro-gfx/build.rs` and embedded via `include_bytes!()`. CI verifies imports via `dumpbin /imports`.
- **Release binary size**: `<= 4.0 MB` target, `<= 4.5 MB` hard CI gate (currently `2.65 MB` / `2,782,208` bytes with `lto = "fat"`, `panic = "abort"`, `strip = "symbols"`, and `opt-level = "z"` for `vitro-win32`, `vitro-gfx`, `vitro-app`).
- **Zero white flash & First-Pixel-First**: Window stays hidden until first `Present(0, 0)` + `DComp::Commit()` completes (`t4`).
- **Phase 2 Inspector cost**: Strictly `0.00 ms` until triggered by hotkey (`I`/`Tab`/`R`/`G`/`A`/`L`/`T`) or pro format (`.dds`/`.exr`/`.hdr`/`.ktx2`/`.tga`). Verified in CI (`inspector_triggered == false`) and `warp_visual.rs`.
- **0% idle power**: When springs/animations settle, UI thread blocks in `MsgWaitForMultipleObjectsEx` (`INFINITE` or exact HUD auto-hide timeout).

---

## 2. Two-Developer Collaboration Rules

- **Branching (Strict)**: **Never push directly to `main`.** Each developer works and pushes on their own branch (`dev/0ilen` or `0ilen/<feature>` for `0ilen`; teammate's own branch for `HeinBeints`) so both developers' changes are reviewed and merged cleanly into `main`.
- **Sync first**: Run `git status` and `git pull --rebase origin main` (or merge `origin/main` into your personal branch) before starting new work.
- **Never commit machine-local config**: Do not commit `.cargo/config.toml`, `target/`, `visual-diffs/`, `benches/results/`, or scratch files.
- **Keep this file accurate**: Whenever you add/rename a crate, module, HLSL shader/cbuffer, CLI flag, or invariant, update `AGENTS.md` (and `README.md` if user-facing) in the same PR.
- **Patch Notes (Mandatory on Every Commit)**: Every commit **MUST** update [`PATCH_NOTES.md`](PATCH_NOTES.md) in the same commit. Prepend a new entry under the active release section (newest first) using the template at the top of `PATCH_NOTES.md`, recording the date, commit title, author, a bulleted list of all edits/fixes/features, and every added/modified/removed file. Never leave a commit undocumented in `PATCH_NOTES.md`.
- **Performance Regression Log (Mandatory Before Every Upload / Release)**: Before uploading a release or opening/merging a feature PR, run `.\benches\record_perf_log.ps1 -Label "<version/change>"` so [`PERF_LOG.md`](PERF_LOG.md) records the build's binary size, Warm Standby IPC, Cold WARP, Cold HW D3D11, competitor comparison, and collapsible "For Nerds" deep stats (QPC phases, 4K rapid-scroll RAM/click stress, `decode_bench`) against the `v0.1.0` baseline.

---

## 3. Workspace Crate Map & File Index

```text
vitro-app (binary: vitro.exe)
 ├── vitro-win32  (Win32 window, DWM Acrylic/Mica, Explorer sort, Recycle Bin, Clipboard, IPC, HKCU)
 ├── vitro-gfx    (D3D11, DComp, D2D/DWrite, Dual-Kawase HUD, Lazy Inspector, HLSL build.rs)
 ├── vitro-decode (Tier 1 SIMD, Tier 2 Lazy WIC, Tier 3 EXR/HDR/DDS/KTX2, DecodePool prefetcher)
 ├── vitro-core   (Pure-Rust state machine, springs, DTOs, vitro.toml, undo — ZERO Win32/D3D imports)
 └── vitro-trace  (Zero-dep QPC startup & frame-time profiler)
```

### Exact File Ownership (Open Directly — No Full Scan Needed)

| Crate / Dir | File | Owns |
|---|---|---|
| **Root** | `Cargo.toml` | Workspace members, shared dependency versions, `[profile.release]` size/speed tuning |
| | `README.md` | User docs, benchmarks, shortcuts, architecture & optimization guide |
| | `PATCH_NOTES.md` | Mandatory reverse-chronological log of every commit, patch, and edit (must be updated on every commit) |
| | `PERF_LOG.md` | Persistent release/update performance regression log vs `v0.1.0` baseline (Warm IPC, Cold WARP/HW, competitors, and collapsible "For Nerds" deep stats) |
| | `packaging/vitro.manifest` | `PerMonitorV2`, Win10/11 GUID, `asInvoker`, `longPathAware`, UTF-8, `SegmentHeap` |
| | `packaging/scoop/vitro.json`, `packaging/winget/vitro.yaml` | Scoop & WinGet package manifests |
| **`.github/workflows/`** | `ci.yml`, `release.yml`, `bench.yml` | Format/clippy/pure-Rust audit/WARP tests/size gate; x64+ARM64 releases; benchmarks |
| **`shaders/`** | `image_quad.hlsl` | `VSMain`, `PSMain` (Phase 0), `PSMainInspector` (Phase 2: swizzle, pixel grid, tiling, HDR tone map, mip scrub) |
| | `glass_kawase.hlsl` | `VSMain`, `VSPanel`, `PSDownsample`, `PSUpsample`, `PSGlassComposite` (Dual-Kawase + 1.25x vibrancy + IGN grain + SDF rim) |
| | `histogram_cs.hlsl` | `CSClearHistogram`, `CSHistogram` (256-bin R/G/B/Rec.709 Luma groupshared compute shader) |
| **`crates/vitro-trace/src/`** | `lib.rs` | `StartupPhase` (`t0..t5`, `InspectorInit`), `StartupReport::to_json()`/`to_table()`, `TraceRing` (zero-`unsafe`), `FrameTimeRing`, `Tracer`, `FrameTimer` |
| **`crates/vitro-core/src/`** | `camera.rs` | Critically-damped `SpringCamera` (cursor-anchored zoom, inertial pan, Fit/1:1) |
| | `config.rs` | `%APPDATA%\Vitro\vitro.toml` schema (`VitroConfig`, backdrop, `warm_standby`, `cache_mb`, `cull_slots`) |
| | `gallery.rs` | Folder list navigation state & index tracking |
| | `hud.rs` | HUD visibility, auto-hide timer, toast queue (`ToastKind`) |
| | `image.rs` | `PixelFormat`, `DecodedImage`, `MipLevel`, `SUPPORTED_EXTENSIONS` |
| | `inspector.rs` | `ChannelMode`, `ToneMapMode`, `HistogramData`, `InspectorState` |
| | `messages.rs` | Cross-crate `AppCommand`, `AppEvent`, `AppState` contracts |
| | `undo.rs` | Delete/cull undo stack |
| **`crates/vitro-decode/src/`** | `reader.rs`, `sniff.rs` | `memmap2` (`>= 16 KiB`) + magic-byte format detection (never blindly trust extension) |
| | `tier1.rs`, `orient.rs`, `bmp_ico.rs`, `float16.rs` | Pure-Rust SIMD JPEG (`zune-jpeg` + zero-alloc APP1 EXIF orientation/fast preview), PNG (`zune-png` 8-bit / `png` 16-bit -> `Rgba16Float`), GIF, WebP, BMP/ICO |
| | `tier2_wic.rs` | Lazy per-thread COM `IWICImagingFactory` for HEIC/AVIF/TIFF/RAW/JXR + ICC/HDR (0 KB binary cost) |
| | `tier3.rs`, `exif.rs`, `probe.rs`, `export.rs` | Pure-Rust EXR, HDR, TGA, DDS (BC1–BC7 direct VRAM mip pass-through), KTX2 (raw/Zstd/Zlib capped at 256 MiB), lazy `kamadak-exif`, ~100ns single-block BC1–BC7 CPU pixel probe, 90° CW rotation & PNG/WebP/WIC-JPEG export |
| | `prefetch.rs`, `clipboard.rs` | `DecodePool` generational (`AtomicU64`) sliding-window prefetcher (2–4 workers, bounded concurrency, zero-copy `Arc<DecodedImage>`, in-flight coalescing, 128 MiB default `cache_mb` budget) & clipboard decode helpers |
| | `tests/decode_tests.rs` | Format & prefetcher integration tests |
| **`crates/vitro-win32/src/`** | `window.rs` | Frameless `CreateWindowExW`, DWM Acrylic/Mica (`RtlGetVersion` Win10 fallback), PerMonitorV2 DPI, `WM_NCHITTEST`, `WindowWaker` (`WM_APP_WAKE`), `MsgWaitForMultipleObjectsEx` idle loop |
| | `folder.rs` | Single-pass `FindFirstFileExW` + Explorer `StrCmpLogicalW` natural sort |
| | `file_ops.rs` | Silent `IFileOperation` Recycle Bin delete, real `$Recycle.Bin` restore, collision-safe cull move/copy + undo |
| | `clipboard.rs` | Alpha-preserving `PNG` + `CF_DIBV5` copy; bounded `PNG`/`CF_DIBV5`/`CF_DIB`/`CF_HDROP` paste |
| | `ipc.rs` | User-SID DACL Named-Pipe (`\\.\pipe\vitro-ipc-<sid>`) Warm Standby server/client with overlapped I/O |
| | `register.rs` | Zero-admin HKCU-only default app registration (`--register` / `--unregister`) including per-extension `OpenWithProgids` |
| | `shell_actions.rs`, `watcher.rs`, `updater.rs` | Native `IFileSaveDialog` Save/Export, Print (`ShellExecuteW`), `CF_HDROP` Share, Show in Explorer/Wallpaper/URL, overlapped `ReadDirectoryChangesW` live file hot-reload watcher, and pure-Rust WinHTTP GitHub Releases auto-updater |
| **`crates/vitro-gfx/src/`** | `build.rs` | Loads `d3dcompiler_47.dll` at build time -> compiles all 10 SM 5.0 entry points to `OUT_DIR/*.dxbc` |
| | `shaders.rs` | `include_bytes!()` DXBC embeds + `#[repr(C)]` `bytemuck::Pod` cbuffer structs + size assertions |
| | `device.rs` | `GpuDevice` (`D3D11CreateDevice`, HDR `IDXGIOutput6` detection, `VITRO_FORCE_WARP=1` / `--warp`) |
| | `swapchain.rs` | `RenderSurface` (DXGI flip-model swapchain + DirectComposition visual tree + waitable object) |
| | `image_pass.rs` | Texture upload (`validate_mip_subresource`, in-place `UpdateSubresource` reuse + `IDXGIDevice3::Trim`), Phase 0 `VSMain`/`PSMain` quad, `clear_image()` |
| | `glass_hud.rs`, `d2d_overlay.rs` | Phase 1 Dual-Kawase blur pass, `HudLayout` hit-testing, Direct2D/DirectWrite text & histogram curves |
| | `inspector_pass.rs`, `histogram.rs` | Phase 2 lazy `PSMainInspector`, wrap samplers (`s2`/`s3`), 1024-uint `RWStructuredBuffer` compute histogram + readback |
| | `renderer.rs` | `D3D11Renderer` facade (`new`, `upload_image`, `init_phase1_hud`, `ensure_phase2_inspector`, `request_immediate_present`, `clear_image`) |
| | `tests/warp_visual.rs` | 14 headless D3D11 WARP visual & compute regression tests (no physical GPU required) |
| **`crates/vitro-app/src/`** | `build.rs` | Pure-Rust `.res` compiler embedding `packaging/vitro.manifest` + procedural 32x32 & 64x64 glass-prism icon |
| | `main.rs`, `cli.rs` | Entry point & CLI parsing (`--trace-startup`, `--trace-json`, `--trace-exit`, `--warp`, `--daemon`, `--register`, `--unregister`) |
| | `runtime.rs` | Phase 0 `run_viewer`, Phase 1 `hydrate_and_run_loop`, Warm Standby `run_warm_standby_daemon` |
| | `controller.rs`, `shortcuts.rs`, `input.rs`, `hud_interact.rs` | Event/command dispatch, keyboard/mouse bindings, HUD/Inspector interaction |
| | `file_worker.rs`, `thumb_worker.rs` | Background threads for folder scans, file operations, and async Filmstrip thumbnail generation |
| **`benches/`** | `decode_bench.rs` | Standalone (`harness = false`) decode & BC7 probe microbenchmarks |
| | `startup_race.ps1` | Reproducible cold/warm/WARP/competitor startup benchmark harness |
| | `record_perf_log.ps1` | One-command pre-upload release benchmarker & `PERF_LOG.md` regression logger (includes collapsible "For Nerds" deep suite) |

---

## 4. 3-Phase Lifecycle & Hard Invariants

1. **Phase 0 (`t0..t4`, `crates/vitro-app/src/runtime.rs::run_viewer`)**:
   - Attempts `<1 ms` Warm Standby IPC handoff (`try_send_open_request`) unless `--warp` or `--trace-exit`.
   - Runs `vitro-phase0-decode` (`HybridDecoder::decode_file(&path, false)`) **in parallel** with hidden `VitroWindow::create(initially_hidden: true)` (`t1`) and `D3D11Renderer::new` (`t2`).
   - Uploads texture (`upload_image`), renders first quad via `VSMain` + `PSMain` only, calls `Present(0, 0)` + `DComp::Commit()` (`t4`), then `window.show()`.
   - **DO NOT** move `vitro.toml` reads, D2D/DWrite init, Dual-Kawase targets, folder scanning, or EXIF parsing before `t4`.
2. **Phase 1 (`t5`, `hydrate_and_run_loop`)**:
   - Loads `%APPDATA%\Vitro\vitro.toml`, calls `renderer.init_phase1_hud()`, wires dynamic `WM_NCHITTEST` callback, spawns `FileWorker` + `DecodePool`, and starts `StrCmpLogicalW` folder scan.
3. **Phase 2 (`p2`, lazy `0.00 ms` until triggered)**:
   - `renderer.ensure_phase2_inspector()` creates `PSMainInspector`, wrap samplers, compute histogram shaders/buffers ONLY when triggered.
4. **Last-Image Deletion**:
   - Deleting the final image emits `AppCommand::ClearImage` -> `renderer.clear_image()` so VRAM drops `ImagePass::active_image` and renders a clean glass canvas.

---

## 5. Rust ↔ HLSL CBuffer Mirror Contract

Every cbuffer struct in `crates/vitro-gfx/src/shaders.rs` is `#[repr(C)]` `bytemuck::Pod` with compile-time byte-size assertions. **Any edit to an HLSL cbuffer MUST update `shaders.rs`, its size assertion, and `crates/vitro-gfx/tests/warp_visual.rs`:**

| Rust Struct (`vitro-gfx/src/shaders.rs`) | HLSL File & Register | Byte Size | Entry Points |
|---|---|---:|---|
| `ImageQuadParams` | `shaders/image_quad.hlsl` (`b0`) | `64 B` | `VSMain`, `PSMain`, `PSMainInspector` |
| `InspectorParams` | `shaders/image_quad.hlsl` (`b1`) | `48 B` | `PSMainInspector` |
| `KawaseParams` | `shaders/glass_kawase.hlsl` (`b0`) | `16 B` | `PSDownsample`, `PSUpsample` |
| `GlassCompositeParams` | `shaders/glass_kawase.hlsl` (`b1`) | `128 B` | `VSPanel`, `PSGlassComposite` |
| `HistogramParams` | `shaders/histogram_cs.hlsl` (`b0`) | `32 B` | `CSHistogram` (with `CSClearHistogram` on `u0`: 1024 uints = 4 × 256 bins) |

---

## 6. Safety, Concurrency & Win32 Invariants (Do Not Regress)

- **UI Thread**: Never block on disk I/O, folder enumeration, or Recycle Bin ops. Background workers signal UI via `WindowWaker` (`WM_APP_WAKE`).
- **Overlapped Named-Pipe IPC (`crates/vitro-win32/src/ipc.rs`)**: Every `CancelIoEx` MUST immediately drain via `cancel_and_drain_overlapped` (`GetOverlappedResult(..., true)`) before stack `OVERLAPPED`/buffers drop. `TokenUser` uses `Vec<usize>` alignment + `read_unaligned`. Enforce `PIPE_REJECT_REMOTE_CLIENTS`, `FILE_FLAG_FIRST_PIPE_INSTANCE`, and current-user-SID DACL (`D:(A;;GA;;;{sid})`).
- **Clipboard (`crates/vitro-win32/src/clipboard.rs`)**: Once `SetClipboardData` succeeds, Windows owns the `HGLOBAL` (never `GlobalFree`). Untrusted DIBs enforce checked arithmetic, `MAX_CLIPBOARD_DIB_DIM` (32,768), and `MAX_CLIPBOARD_DIB_PIXELS` (64 MP) before allocation.
- **Profiler (`crates/vitro-trace/src/lib.rs`)**: `TraceRing` is zero-`unsafe` (per-slot `Mutex<Option<SlotData>>` + monotonic `write_cursor`/`min_seq`).
- **GPU Uploads (`crates/vitro-gfx/src/image_pass.rs`)**: `validate_mip_subresource` must validate mip count, dimensions, row pitch, and buffer length before `unsafe CreateTexture2D`.
- **HKCU Registration (`crates/vitro-win32/src/register.rs`)**: Touch only `HKCU\Software\Classes\Vitro.Image` and `HKCU\Software\RegisteredApplications\Vitro`. Never touch `HKLM` or forge `UserChoice` hashes.
- **Pure `vitro-core`**: Never add Win32 or D3D dependencies to `crates/vitro-core`.

---

## 7. Build, Verification & Profiling Commands (Windows PowerShell 5.1+)

Use `;` (not `&&`) in Windows PowerShell 5.1.

### Standard Pre-PR Verification Suite
```powershell
# 1. Format & strict Clippy (0 warnings)
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings

# 2. Pure-Rust dependency audit (must produce zero matches)
cargo tree --workspace --prefix none | Select-String -Pattern '^(cc|cmake|nasm-rs|vcpkg|pkg-config) '

# 3. Headless D3D11 WARP visual & compute regression suite (14 tests, no GPU needed)
$env:VITRO_FORCE_WARP = "1"; cargo test -p vitro-gfx --test warp_visual -- --nocapture

# 4. Full workspace test suite (87 tests)
$env:VITRO_FORCE_WARP = "1"; cargo test --workspace
```

### Release Build, Size Gate & Telemetry Smoke Test
```powershell
cargo build --release --locked --package vitro-app --bin vitro
$exe = Get-Item target\release\vitro.exe; "{0:N2} MB ({1} bytes)" -f ($exe.Length/1MB), $exe.Length
.\target\release\vitro.exe --warp --trace-json --trace-exit path\to\image.png
```

### Microbenchmarks, Startup Race & Pre-Upload Perf Log
```powershell
cargo bench -p vitro-decode --bench decode_bench
.\benches\startup_race.ps1 -ColdRuns 10 -WarmRuns 10 -OutputMarkdown benches\results\race.md
.\benches\record_perf_log.ps1 -Label "v0.2.x — short description"
```

### Toolchain Notes
- **CI (`windows-latest`)**: Uses `stable` MSVC (`x86_64-pc-windows-msvc` and `aarch64-pc-windows-msvc`).
- **Local Windows hosts**:
  - Recommended: `x86_64-pc-windows-msvc` + Visual Studio 2022 Build Tools (Desktop C++ MSVC linker).
  - Restricted hosts without VS Build Tools: user-space `lld-link.exe` + MSVC/Win11 SDK `.lib`s configured only in `%USERPROFILE%\.cargo\config.toml`, or `x86_64-pc-windows-gnullvm` (verify `.res` linking with `crates/vitro-app/build.rs`).
  - Requires `C:\Windows\System32\d3dcompiler_47.dll` at build time (built into Windows 10/11).

---

## 8. High-Leverage Optimization & v0.2 Extension Targets

| Area | Entry Points | Notes |
|---|---|---|
| **Cold HW `D3D11CreateDevice` (`t2`)** | `vitro-gfx/src/device.rs`, `swapchain.rs`, `vitro-app/src/runtime.rs` | Profile `D3D11CreateDevice` flags, `CreateDXGIFactory2`, DComp commit ordering, and deferring HDR `IDXGIOutput6` query to Phase 1 on SDR |
| **Warm IPC p95 tail (`26 ms` vs `1.53 ms` p50)** | `vitro-app/src/runtime.rs` (`ipc_rx`), `vitro-win32/src/ipc.rs` | Profile cache-miss decode, `ScanFolder`, `DComp::Commit()`, and reusable upload staging buffers |
| **4K PNG & HDR Decode (`t3`)** | `vitro-decode/src/tier1.rs`, `tier3.rs`, `prefetch.rs` | Reuse per-worker scratch buffers in `DecodePool`; parallelize EXR/HDR `f32 -> f16` scanlines |
| **Glass HUD & Histogram GPU Cost** | `shaders/*.hlsl`, `vitro-gfx/src/glass_hud.rs` | Keep `HudLayout::has_visible_glass()` gating; reuse 1/4-res blur RTs on static frames; stride `CSHistogram` on >8K |
| **v0.2 Live Hot-Reload** | `vitro-win32/src/folder.rs`, `vitro-core/src/messages.rs`, `vitro-app/src/runtime.rs` | `ReadDirectoryChangesW` in `FileWorker` -> `AppEvent::FileModified` preserving `SpringCamera` state |
| **v0.2 OneDrive Cloud Safety** | `vitro-win32/src/folder.rs`, `vitro-decode/src/reader.rs` | Skip prefetching `FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS` / `FILE_ATTRIBUTE_OFFLINE` placeholders |
| **v0.2 Crop/Export, SVG/JXL, A-B Wipe** | `vitro-core/src/messages.rs`, `vitro-decode/src/tier3.rs`, `shaders/image_quad.hlsl` | Must remain strictly Phase 2 lazy & 100% pure Rust |
