<div align="center">

# Vitro

**Sub-35ms cold-start (`1.53 ms` warm IPC), glassmorphic Windows image viewer built directly on Win32, Direct3D 11, DirectComposition, and HLSL.**

[![CI](https://github.com/HeinBeints/vitro/actions/workflows/ci.yml/badge.svg)](https://github.com/HeinBeints/vitro/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/HeinBeints/vitro?display_name=tag)](https://github.com/HeinBeints/vitro/releases)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20%2F%20Apache--2.0-blue.svg)](#license)
[![Platform: Windows 10/11](https://img.shields.io/badge/platform-Windows%2010%2F11%20(x64%20%7C%20ARM64)-0078D6.svg)](#installation--cli-usage)
[![Binary Size](https://img.shields.io/badge/binary-2.34%20MB-brightgreen.svg)](#benchmarks----trace-startup-telemetry)
[![Tests](https://img.shields.io/badge/tests-82%2F82%20passing-brightgreen.svg)](#tests-headless-warp-visual-regression--benchmarks)

*Single portable `vitro.exe` (**2.34 MB**) · Zero UI frameworks · 120–240 Hz spring physics · Lazy-loaded GPU Dev/Artist Inspector (`0.00 ms` until invoked)*

</div>

---

<div align="center">
  <img src="docs/assets/vitro_glass_inspector_hero.png" alt="Vitro — Dual-Kawase Frosted Glass HUD, Direct2D Typography, and Lazy GPU Dev/Artist Inspector" width="920" />
  <p><em>Dual-Kawase frosted glass HUD pills (1.25× vibrancy, specular rim, micro-grain) and lazy 300px GPU Inspector drawer with live 256-bin compute histogram &amp; cursor probe.</em></p>
</div>

| Live 4K PNG on Windows 11 Acrylic Canvas | Live BC7 DDS (`9` Mips) with Auto-Opened GPU Inspector |
|---|---|
| ![Live Vitro 4K PNG with Acrylic and Kawase HUD](docs/assets/vitro_live_4k_acrylic.png) | ![Live Vitro BC7 DDS with frosted GPU Inspector drawer](docs/assets/vitro_live_bc7_inspector.png) |

---

## Why Vitro?

Modern image viewers usually force an ugly tradeoff: **bloated WinUI 3 / Electron / WebView2 apps** that take 300–900 ms and 100–200+ MB RAM just to display a PNG, or **fast legacy Win32 tools** that look stuck in 1998 and choke on HDR `.exr` or block-compressed `.dds` textures.

Vitro refuses the tradeoff:

- **First-Pixel-First Startup:** Win32 window + D3D11/DirectComposition initialization runs **in parallel** with memory-mapped SIMD decoding (`zune-jpeg`, `zune-png`) — presenting the first frame before showing the window (zero white flash), with an opt-in Warm Standby `--daemon` Named-Pipe IPC mode delivering **`1.53 ms` p50** warm opens (`33.27 ms` cold WARP / `86.08 ms` cold on AMD RX 580 where GPU driver UMD init dominates while 4K PNG decode finishes in `23.27 ms` in parallel).
- **Native Windows 11 Glassmorphism:** Edge-to-edge frameless **Acrylic / Mica** canvas (`DWMWA_SYSTEMBACKDROP_TYPE` with automatic `RtlGetVersion` Windows 10 fallback) paired with GPU **Dual-Kawase** frosted HUD pills (`1.25×` vibrancy boost, Interleaved Gradient Noise grain, SDF rounded corners, directional 1px top-lit specular rim) locked to **120–240 Hz**.
- **Tiny Single Binary (`2.34 MB`) & 0% Idle Power:** One portable `vitro.exe` (**`2,456,576` bytes**, fat LTO + stripped, pre-compiled DXBC shaders with **zero** runtime `d3dcompiler_47.dll` import). Blocks on `MsgWaitForMultipleObjectsEx` when springs settle (**0% CPU / 0% GPU** idle).
- **Zero-Penalty Pro GPU Inspector:** Press `I` / `Tab` (or open `.dds`, `.exr`, `.hdr`, `.ktx2`, `.tga`) to lazily hydrate a frosted GPU inspector with RGBA/Luma channel swizzles, ≥ 600% automatic nearest-neighbor pixel grid, EV exposure + Gamma + ACES/Reinhard/Clip HDR tone mapping, direct BC1–BC7 mipmap scrubbing, 3×3 seamless tiling, lazy EXIF metadata, single-block ~100 ns BC1–BC7 cursor pixel probing, and a live 256-bin HLSL compute histogram — verified at **`0.00 ms`** cost when unopened.
- **100% Pure-Rust Build:** Compiles cleanly with `cargo build --release` — **0** C/C++/CMake/NASM/LLVM/`fxc.exe`/`rc.exe`/vcpkg dependencies (`cargo tree` audited in CI).

---

## Architecture ("First-Pixel-First")

Vitro enforces a strict **3-Phase Lazy Initialization Pipeline** so nothing non-essential executes before your image is visible on screen:

```mermaid
sequenceDiagram
    autonumber
    participant OS as Windows Explorer / CLI
    participant Main as Main Thread (Win32 + D3D11)
    participant Dec as Decode Worker Pool
    participant FS as Folder & File-Op Worker
    participant Opt2 as Lazy Inspector Subsystem

    Note over Main,Dec: PHASE 0 — First Pixel First (Parallel Critical Path)
    OS->>Main: Launch vitro.exe "photo.png"
    par Parallel Critical Path
        Main->>Main: Hidden CreateWindowExW + DWM Acrylic/Mica + D3D11/DComp SwapChain
    and
        Main->>Dec: Memory-map file + Magic-byte sniff + Pure-Rust SIMD Decode
    end
    Dec-->>Main: Decoded RGBA8 / RGBA16F / BC1–BC7 mip chain
    Main->>Main: Upload ID3D11Texture2D + VSMain/PSMain Quad + Present(0, 0) + DComp::Commit()
    Main->>Main: ShowWindow() — FIRST PIXEL VISIBLE (Zero white flash)

    Note over Main,FS: PHASE 1 — Post-Paint Hydration (Non-Blocking)
    Main->>Main: Load vitro.toml + Lazy-init Direct2D/DirectWrite + Dual-Kawase Glass HUD
    Main->>FS: Single-pass FindFirstFileExW + StrCmpLogicalW natural sort
    FS->>Dec: Generational ring-buffer prefetch (direction-biased [N+1..N+k])

    Note over Main,Opt2: PHASE 2 — On-Demand GPU Inspector (0.00 ms until triggered)
    OS->>Main: Press I / Tab / R / G / A / L / T OR open .dds / .exr / .hdr / .ktx2 / .tga
    Main->>Opt2: Bind precompiled PSMainInspector + CSClear/CSHistogram + lazy kamadak-exif
    Opt2-->>Main: Slide in 300px Frosted Glass Inspector Drawer at 120–240 Hz
```

---

## Benchmarks & `--trace-startup` Telemetry

### Startup Race Comparison (4K PNG — `3840×2160`, `0.84 MB`)

Measured reproducibly via [`benches/startup_race.ps1`](benches/startup_race.ps1) on **Windows 11 Pro (Build 26300) · Intel Core i3-10100 @ 3.60 GHz · AMD Radeon RX 580 2048SP @ 60 Hz** (`10` cold / `10` warm IPC runs + `5` WARP cold runs; release `vitro.exe` = `2,456,576` bytes / **`2.34 MB`**, `82/82` workspace tests passing):

| Viewer | Mode | Binary Size (MB) | First Pixel / Window p50 (ms) | p95 (ms) | Working-Set RAM p50 (MB) | Measurement Method |
|---|---|---:|---:|---:|---:|---|
| **Vitro** | Warm Standby (`--daemon` IPC) | **2.34** | **1.53** | 26.02 | 77.68 *(22.01 idle)* | QPC `--trace-json` (Warm IPC) |
| **Vitro** | Cold Start (D3D11 WARP) | **2.34** | **33.27** | 33.92 | 86.52 | QPC `--trace-json` (`t4`) |
| **Vitro** | Cold Start (HW D3D11, RX 580) | **2.34** | **86.08** | 106.52 | 70.41 | QPC `--trace-json` (`t4`) |
| **IrfanView** | Cold Start | 2.44 | **66.36** | 68.42 | 55.06 | Win32 First Visible Window |
| **ImageGlass** | Cold Start | 45.63 | **284.92** | 328.99 | 157.51 | Win32 First Visible Window |
| **Windows Photos** | Cold Start | 147.42 *(MSIX exe+dll)* | **376.35** | 427.37 | 106.04 | Win32 First Visible Window |

> **Honest Driver Telemetry Note:** On the test AMD Radeon RX 580, cold `D3D11CreateDevice` driver UMD initialization (`t2`) takes `64.61 ms` p50 — Vitro hides the entire `23.27 ms` 4K PNG SIMD decode (`t3`) in parallel behind `t2`. Enabling opt-in Warm Standby (`--daemon`) eliminates driver cold-init completely for **`1.53 ms` p50** opens (`246×` faster than Windows Photos, `186×` faster than ImageGlass, `43×` faster than IrfanView), while cold WARP starts present first pixel in **`33.27 ms` p50**.

### Built-In Microsecond Profiler (`--trace-startup`)

Every build of Vitro ships with a zero-overhead QPC phase profiler (`vitro-trace`) so anyone can reproduce exact timings on their own machine:

```powershell
# Human-readable QPC table + JSON line (exits cleanly right after Phase 1):
.\vitro.exe --trace-startup --trace-exit path\to\image.png

# Pure machine-readable JSON output (used by startup_race.ps1):
.\vitro.exe --trace-json --trace-exit path\to\image.png

# Run the full reproducible competitor benchmark suite on your host:
.\benches\startup_race.ps1 -ColdRuns 10 -WarmRuns 10 -OutputMarkdown benches\results\report.md
```

#### Verified Cold-Start Phase Breakdown (4K `3840×2160` PNG)

| Phase | Milestone | HW D3D11 p50 / p95 / Min (ms) | WARP p50 / p95 / Min (ms) |
|---|---|---:|---:|
| `t0` | Process `main()` entry | `0.00 / 0.00 / 0.00` | `0.00 / 0.00 / 0.00` |
| `t1` | `CreateWindowExW` + DWM Acrylic/Mica ready | `7.98 / 9.97 / 6.32` | `6.47 / 6.97 / 5.53` |
| `t2` | `D3D11CreateDevice` + DirectComposition swapchain ready *(parallel)* | `64.61 / 75.78 / 54.49` | `22.96 / 24.16 / 22.24` |
| `t3` | File `mmap` + SIMD decode finished *(parallel)* | `23.27 / 29.74 / 21.12` | `23.04 / 24.19 / 21.48` |
| `t4` | GPU texture upload + first `Present()` visible (**True First Pixel**) | **`86.08`** `/ 106.52 / 72.63` | **`33.27`** `/ 33.92 / 32.11` |
| `t5` | Async Phase 1 HUD + `StrCmpLogicalW` folder scan ready | `95.76 / 120.93 / 84.60` | `36.28 / 37.60 / 34.89` |
| `p2` | Lazy Option 2 GPU Inspector cost (when unopened) | **`0.00`** *(not triggered)* | **`0.00`** *(not triggered)* |

> **Pro-Format Cold WARP Smoke Traces (auto-opens Inspector):**
> - `256×256` BC7 DDS (`9` mips direct VRAM upload): `t3 = 0.825 ms` · `t4 = 23.184 ms` · `p2 = 18.082 ms`
> - `256×256` Radiance HDR (RGBE → `RGBA16F`): `t3 = 2.346 ms` · `t4 = 22.439 ms` · `p2 = 18.125 ms`

### Decode Microbenchmarks (`cargo bench -p vitro-decode --bench decode_bench`)

Release build (`opt-level = 3`, pure Rust, `512×512` synthetic corpus unless noted):

| Benchmark | Latency | Throughput | Notes |
|---|---:|---:|---|
| `decode_dds_512x512_bc7_10mips` | `0.213 ms` | **1,231.9 MP/s** | Direct BC7 mip-chain VRAM pass-through (no CPU decompression) |
| `decode_jpeg_512x512_simd` | `0.586 ms` | **447.5 MP/s** | Pure-Rust `zune-jpeg` SIMD |
| `decode_bmp_512x512_24bpp` | `0.668 ms` | **392.6 MP/s** | Pure-Rust BMP decoder |
| `decode_png_512x512_rgba8` | `1.687 ms` | **155.4 MP/s** | Pure-Rust `zune-png` SIMD |
| `decode_gif_256x256_3frames` | `1.405 ms` | **140.0 MP/s** | Full disposal-method canvas compositing |
| `decode_tga_512x512_32bpp` | `2.123 ms` | **123.5 MP/s** | Pure-Rust TGA decoder |
| `decode_webp_512x512_lossless` | `3.857 ms` | **68.0 MP/s** | Pure-Rust `image-webp` |
| `decode_hdr_512x512_rgbe_f16` | `4.789 ms` | **54.7 MP/s** | Pure-Rust `zune-hdr` → `RGBA16F` |
| `decode_exr_256x256_f16` | `2.264 ms` | **28.9 MP/s** | Pure-Rust `exr` → `RGBA16F` |
| `probe_pixel_bc7_single_block` | **`100 ns/iter`** | — | Zero-stall 4×4 single-block CPU probe (all BC1–BC7 modes) |

---

## Features & Keyboard Shortcuts

### Core Viewing, Navigation & QoL

| Action | Shortcut | Notes |
|---|---|---|
| Smooth cursor-anchored zoom | `Scroll Wheel` / `+` / `-` / `Ctrl++` / `Ctrl+-` | Critically-damped spring physics at 120–240 Hz |
| Inertial pan | `Left-Click Drag` | Hardware-paced frame timing; 0% idle power when settled |
| Toggle Fit ↔ 1:1 (100%) | `Space` or `Double-Click` | `0` or `Ctrl+0` resets to Fit |
| Previous / Next image in folder | `←` / `→` or `Mouse Back/Fwd` | Explorer `StrCmpLogicalW` natural sort + directional prefetch |
| First / Last image in folder | `Home` / `End` | Generational `AtomicU64` cancellation of stale decodes |
| Pin always-on-top | `P` | Glass window floats cleanly over editors / browsers |
| Fullscreen / Close | `F11` / `Esc` | `Esc` dismisses Inspector first, then closes (or hides in `--daemon` mode) |
| Delete to Recycle Bin / Undo | `Del` / `Ctrl+Z` | Silent `IFileOperation` delete with real `$Recycle.Bin` restore |
| Quick-cull / sort to folder slot | `1`–`5`, `F` (Flag/Pick) | Collision-safe move/copy slots configured in `vitro.toml` + `Ctrl+Z` undo |
| Copy image / Paste from clipboard | `Ctrl+C` / `Ctrl+V` | Copies alpha-preserving `PNG` + `CF_DIBV5`; pastes `PNG`, `CF_DIBV5`, `CF_DIB`, or `CF_HDROP` |
| Copy file path / Copy cursor pixel | `Ctrl+Shift+C` / `Shift+C` | Copies file path or `#RRGGBBAA` / RGBA / HDR float readout with glass toast |
| Play/Pause & step animation | `K`, `,` / `.` | Smooth GIF & animated WebP playback and single-frame stepping |
| Cycle alpha backdrop | `B` *(Inspector closed)* or `Shift+B` | Acrylic glass → Checkerboard → Solid Dark → Solid Light |

### Lazy GPU Dev / Artist Inspector (`0.00 ms` until triggered)

Automatically hydrates when pressing an inspector hotkey or opening `.dds`, `.exr`, `.hdr`, `.ktx2`, or `.tga`:

| Inspector Tool | Shortcut | Implementation |
|---|---|---|
| Toggle Frosted Inspector Drawer | `I` or `Tab` | 300px spring slide-out drawer with lazy EXIF metadata, cursor probe & live GPU histogram |
| Isolate Channel (Red / Green / Blue / Alpha / Luma) | `R`, `G`, `B` *(Inspector open)*, `A`, `L` | Instant HLSL `PSMainInspector` swizzle (zero CPU copy; press active key again for RGB) |
| Automatic Pixel Grid (≥ 600% zoom) | Automatic / Drawer Toggle | Crisp nearest-neighbor sampling + anti-aliased 1px mip-accurate pixel boundaries |
| 3×3 Seamless Tiling Preview | `T` | `D3D11_TEXTURE_ADDRESS_WRAP` 3×3 tiled grid with optional tile-boundary hairlines |
| DDS / KTX2 Mipmap Scrubber | `[` / `]` | Direct hardware `SampleLevel` inspection of native BC1–BC7 mip chains in VRAM |
| HDR Exposure, Gamma & Tone Mapper | `M`, `Shift++`/`-`, `Alt+Arrows`, Drawer Sliders | Live EV (`-8.0`..`+8.0`), Gamma (`0.2`..`3.0`), `Passthrough` / `Clip` / `Reinhard` / `ACES Filmic` + native HDR scRGB output |
| Reset Inspector Controls | `Backspace` | Resets channel mode, EV, gamma, mip level, and tiling |
| Live 256-Bin GPU Histogram | In Drawer | `CSClearHistogram` + `CSHistogram` groupshared compute shader (R, G, B, Rec.709 Luma) rendered as smoothed Direct2D curves |
| Live Cursor Pixel Probe | Hover in Drawer | Exact `(x, y)`, 8-bit RGBA, linear/HDR float, and `#RRGGBBAA` — including `100 ns` single-block 4×4 CPU decoding for BC1–BC7 |

---

## Supported Image Formats

| Tier | Formats | Decoder Backend | Highlights |
|---|---|---|---|
| **Tier 1 (Pure-Rust SIMD)** | JPEG (`jpg`/`jpeg`/`jpe`), PNG (8-bit & 16-bit), GIF (animated), WebP (static & animated), BMP (`1–32bpp`/RLE/bitfields), ICO/CUR | `zune-jpeg`, `zune-png`, `png`, `gif`, `image-webp`, pure-Rust BMP/ICO | Magic-byte sniffing, zero-alloc JPEG EXIF orientation & fast preview, 16-bit PNG → linear `RGBA16F`, full GIF disposal compositing, zero COM init penalty |
| **Tier 2 (Lazy OS Native)** | HEIC/HEIF, AVIF, TIFF, Camera RAW (`DNG`/`CR2`/`CR3`/`NEF`/`ARW`/`ORF`/`RW2`/`RAF`), JPEG XR (`JXR`/`WDP`/`HDP`) | Lazy per-thread Windows Imaging Component (`IWICImagingFactory`) | **0 KB binary cost** + embedded `IWICColorContext` ICC profiles & HDR half-float extraction |
| **Tier 3 (Lazy Pro / GPU)** | `.exr`, `.hdr`, `.tga` (raw & RLE), `.dds` (**BC1–BC7** + uncompressed), `.ktx2` (raw + Zstd/Zlib) | Pure Rust (`exr`, `zune-hdr`, `ddsfile`, `ktx2`, `ruzstd`, `miniz_oxide`) | Direct BC1–BC7 mip-chain VRAM upload without CPU decompression, linear `RGBA16F` HDR, lazy `kamadak-exif` |

---

## Installation & CLI Usage

### Package Managers

```powershell
# Scoop (x64 & ARM64)
scoop install https://raw.githubusercontent.com/HeinBeints/vitro/main/packaging/scoop/vitro.json

# WinGet
winget install Vitro.Vitro
```

### Portable Binary (GitHub Releases)

1. Download `vitro-vX.Y.Z-x86_64-pc-windows-msvc.zip` (or `aarch64-pc-windows-msvc.zip` for Windows on ARM) from [GitHub Releases](https://github.com/HeinBeints/vitro/releases).
2. Verify the SHA-256 hash against `SHA256SUMS.txt`.
3. Extract `vitro.exe` anywhere — no installer or runtime prerequisites needed.

### Zero-Admin Default App Registration (HKCU) & CLI Options

```powershell
# Register Vitro under HKCU and launch Windows 11 Default Apps (no admin/UAC required)
vitro --register --open-settings

# Remove Vitro's HKCU file associations cleanly
vitro --unregister

# Start opt-in Warm Standby background daemon (1.53 ms p50 warm opens via Named Pipe IPC)
vitro --daemon

# Print all CLI flags (--trace-startup, --trace-json, --trace-exit, --warp, etc.)
vitro --help
```

---

## Configuration (`vitro.toml`)

Vitro works out of the box with zero configuration. To customize glass backdrop, Warm Standby IPC, cache limits, or 1-key culling folders, create `%APPDATA%\Vitro\vitro.toml`:

```toml
# Windows 11 DWM glass material: "acrylic" | "mica" | "solid" (alias: "dark")
backdrop = "acrylic"

# Opt-in Warm Standby IPC listener (1.53 ms p50 warm opens)
warm_standby = false
window_mode = "multi"   # "multi" | "reuse"

# Decoded prefetch cache budget in MiB (32..=8192)
cache_mb = 512

# Automatically slide open the Option 2 Inspector for .exr/.hdr/.dds/.ktx2/.tga
auto_open_inspector_for_pro_formats = true

# 1-key quick-cull routing folders (keys 1-5; F triggers flag_slot; supports Ctrl+Z undo)
flag_slot = 1

[cull_slots]
1 = { action = "move", path = "_picks" }
2 = { action = "move", path = "_rejects" }
3 = { action = "copy", path = "_selects" }
```

---

## Building from Source & Testing

### Prerequisites

- Windows 10 (1903+) or Windows 11 (22H2+ recommended for Acrylic/Mica glass)
- Rust stable toolchain (`x86_64-pc-windows-msvc` or `aarch64-pc-windows-msvc`)
- Visual Studio 2022 Build Tools (Desktop C++ MSVC linker — **no CMake, NASM, LLVM, `fxc.exe`, `rc.exe`, or vcpkg required**)

### Build & Run

```powershell
git clone https://github.com/HeinBeints/vitro.git
cd vitro

# Pure-Rust release build (precompiles HLSL shaders to DXBC & embeds Win32 manifest/icon -> 2.34 MB)
cargo build --release --package vitro-app --bin vitro

# Launch an image with live QPC startup telemetry
.\target\release\vitro.exe --trace-startup path\to\photo.png
```

### Tests, Headless WARP Visual Regression & Benchmarks

```powershell
# Format & lint checks (0 warnings)
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings

# Run headless D3D11 WARP visual & compute regression suite (12/12 passing, no GPU required)
$env:VITRO_FORCE_WARP = "1"
cargo test -p vitro-gfx --test warp_visual -- --nocapture

# Run full workspace test suite (82/82 passing across all 6 crates)
cargo test --workspace

# Run pure-Rust SIMD / EXR / DDS decode microbenchmarks
cargo bench -p vitro-decode --bench decode_bench
```

---

## Infrastructure, Architecture & Agent Optimization Guide

This section documents Vitro's exact crate boundaries, compile-time pipelines, hard safety/latency invariants, verification commands, and high-leverage optimization targets so future engineers and AI coding agents can modify or optimize Vitro safely without reading all ~31k lines first.

### 1. Workspace Crate Map & Dependency DAG

```mermaid
flowchart TD
    app["crates/vitro-app\n(vitro.exe binary, CLI, runtime loop, build.rs .res)"]
    win32["crates/vitro-win32\n(Win32 window, DWM, Explorer sort, Recycle Bin, Clipboard, IPC, HKCU)"]
    gfx["crates/vitro-gfx\n(D3D11, DComp, D2D/DWrite, Dual-Kawase HUD, Inspector, build.rs HLSL)"]
    decode["crates/vitro-decode\n(Tier 1 SIMD, Tier 2 lazy WIC, Tier 3 EXR/HDR/DDS/KTX2, DecodePool)"]
    core["crates/vitro-core\n(Pure-Rust state machine, springs, DTOs, vitro.toml, undo)"]
    trace["crates/vitro-trace\n(Zero-dep QPC startup & frame profiler)"]
    shaders["shaders/*.hlsl\n(SM 5.0 DXBC compile inputs)"]
    manifest["packaging/vitro.manifest\n(RT_MANIFEST compile input)"]

    app --> win32
    app --> gfx
    app --> decode
    app --> core
    app --> trace

    win32 --> core
    win32 --> trace
    gfx --> core
    gfx --> trace
    decode --> core
    decode --> trace

    shaders -. "build.rs -> OUT_DIR/*.dxbc" .-> gfx
    manifest -. "build.rs -> pure-Rust .res" .-> app
```

| Path | Ownership & Exact Boundaries |
|---|---|
| `crates/vitro-trace/` | Zero external dependencies (direct `kernel32` QPC FFI). Owns `StartupPhase` (`t0..t5`, `InspectorInit`), `StartupReport::to_json()`/`to_table()`, `TraceRing`, `FrameTimeRing`, `Tracer`, `FrameTimer`. |
| `crates/vitro-core/` | Pure platform-independent state machine (`serde`, `toml`, `thiserror` only — **no Win32 or D3D imports**). Owns `camera.rs` (spring camera), `image.rs` (`PixelFormat`, `DecodedImage`, `SUPPORTED_EXTENSIONS`), `inspector.rs` (`ChannelMode`, `ToneMapMode`, `HistogramData`, `InspectorState`), `hud.rs`, `config.rs` (`VitroConfig`), `undo.rs`, `gallery.rs`, `messages.rs` (`AppCommand`, `AppEvent`, `AppState`). |
| `crates/vitro-decode/` | Owns `reader.rs`, `sniff.rs`, `tier1.rs`, `orient.rs`, `bmp_ico.rs`, `float16.rs`, `tier2_wic.rs`, `tier3.rs`, `exif.rs`, `probe.rs`, `clipboard.rs`, `prefetch.rs` (`DecodePool`), plus `tests/decode_tests.rs` and `benches/decode_bench.rs`. |
| `crates/vitro-win32/` | Owns `window.rs` (frameless DWM/DPI/input/idle wait), `folder.rs` (`FindFirstFileExW` + `StrCmpLogicalW`), `file_ops.rs` (`IFileOperation` Recycle Bin + `$Recycle.Bin` restore + cull undo), `clipboard.rs`, `register.rs` (HKCU only), `ipc.rs` (user-SID Named-Pipe server/client). |
| `crates/vitro-gfx/` | Owns `build.rs` (HLSL → DXBC), `shaders.rs` (DXBC embeds + `#[repr(C)]` cbuffers), `device.rs` (`GpuDevice` + HDR/WARP), `swapchain.rs` (`RenderSurface` + DirectComposition), `image_pass.rs`, `glass_hud.rs` (`GlassHudPass` + `HudLayout` hit-testing), `d2d_overlay.rs`, `inspector_pass.rs`, `histogram.rs`, `renderer.rs` (`D3D11Renderer`), and `tests/warp_visual.rs`. |
| `crates/vitro-app/` | Thin binary glue (`[[bin]] name = "vitro"`): `build.rs` (pure-Rust `.res` manifest + icon), `cli.rs`, `shortcuts.rs`, `input.rs`, `controller.rs`, `hud_interact.rs`, `file_worker.rs`, `runtime.rs`, `main.rs`. |
| `shaders/` | `image_quad.hlsl`, `glass_kawase.hlsl`, `histogram_cs.hlsl` (Shader Model 5.0 `vs_5_0`/`ps_5_0`/`cs_5_0`). |
| `benches/` | `decode_bench.rs` (`harness = false` standalone bench) and `startup_race.ps1` (PS 5.1+/7+ reproducible cold/warm/competitor harness). |
| `packaging/` & `.github/` | `packaging/vitro.manifest`, `packaging/scoop/vitro.json`, `packaging/winget/vitro.yaml`, and CI/CD workflows (`ci.yml`, `release.yml`, `bench.yml`). |

> **Pure-Rust Build Invariant:** Never add crates that pull C/C++ build scripts (`cc`, `cmake`, `nasm-rs`, `vcpkg`, `pkg-config`). `.github/workflows/ci.yml` audits `cargo tree --workspace --prefix none` and fails CI if any appear.

### 2. 3-Phase First-Pixel-First Lifecycle & Hard Invariants

1. **Phase 0 (`t0..t4`, `crates/vitro-app/src/runtime.rs::run_viewer`):**
   - If not `--warp` and not `--trace-exit`, tries `<1 ms` Warm Standby IPC handoff (`try_send_open_request`) before touching Win32 or D3D11.
   - Spawns `vitro-phase0-decode` thread (`HybridDecoder::decode_file(&path, false)`) **in parallel** with hidden `VitroWindow::create(initially_hidden: true)` (`t1`) and `D3D11Renderer::new` (`t2`).
   - Uploads decoded surface (`upload_image`), renders first quad via `VSMain` + `PSMain` ONLY (`Present(0, 0)` + `DComp::Commit()`, marking `t4`), and calls `window.show()` **only after** `t4` → guarantees **zero white flash**.
   - **Hard Invariant:** Never move `vitro.toml` disk reads, Direct2D/DirectWrite creation, Dual-Kawase targets, folder scanning, or EXIF parsing before `t4`.
2. **Phase 1 (`t5`, `hydrate_and_run_loop`):**
   - Loads `%APPDATA%\Vitro\vitro.toml`, initializes `renderer.init_phase1_hud()`, binds dynamic `WM_NCHITTEST` layout callback, spawns `FileWorker` + `DecodePool`, and starts `StrCmpLogicalW` folder enumeration.
3. **Phase 2 (`p2`, strictly `0.00 ms` until triggered):**
   - `ensure_phase2_inspector()` in `crates/vitro-gfx/src/renderer.rs` lazily creates `PSMainInspector`, wrap samplers (`s2`/`s3`), `CSClearHistogram`, `CSHistogram`, the 1024-uint `RWStructuredBuffer`, and readback staging buffer ONLY when the user triggers an Inspector tool or opens `.dds`/`.exr`/`.hdr`/`.ktx2`/`.tga`.
   - Verified by CI (`vitro.exe --warp --trace-json --trace-exit` asserts `inspector_triggered == false`) and `warp_visual.rs` (`is_phase2_ready() == false` on Phase 0).
4. **Warm Standby IPC (`--daemon`, `run_warm_standby_daemon`):**
   - Keeps hidden window + pre-warmed `ID3D11Device` idling at `0%` CPU on `\\.\pipe\vitro-ipc-<sid>`.
   - On `IpcOpenRequest`: checks disk stamp `(path, size, mtime)` to reuse resident VRAM texture, falls back to `decode_pool.get_cached(&req.path)` before synchronous decode, calls `renderer.request_immediate_present()` (one-shot `Present(0, 0)` skipping 60 Hz VSync wait), hydrates Inspector (`request_inspector_hydration()`) for pro formats, and surfaces decode errors via `ToastKind::Error`.
5. **Last-Image Deletion:** Deleting the final image in a folder emits `AppCommand::ClearImage` → `renderer.clear_image()`, dropping `ImagePass::active_image` so VRAM renders a clean glass canvas rather than a stale frame.

### 3. Build-Time Shader & Win32 Resource Pipelines

- **HLSL → DXBC Precompilation (`crates/vitro-gfx/build.rs`):** Dynamically loads Windows' built-in `d3dcompiler_47.dll` at build time via `kernel32` (`D3DCompileFromFile` with `ENABLE_STRICTNESS | OPTIMIZATION_LEVEL3 | WARNINGS_ARE_ERRORS`) and writes all 10 SM 5.0 entry points into `OUT_DIR/*.dxbc` (with `cargo:rerun-if-changed` on `../../shaders/*.hlsl`). `crates/vitro-gfx/src/shaders.rs` embeds them with `include_bytes!()`, guaranteeing **0 ms runtime shader compile cost** and **zero `d3dcompiler_47.dll` runtime import** (enforced in `ci.yml` via `dumpbin /imports`).
- **Rust ↔ HLSL CBuffer Mirror Contract (`crates/vitro-gfx/src/shaders.rs` ↔ `shaders/*.hlsl`):** Every struct is `#[repr(C)]` `bytemuck::Pod` with compile-time byte-size assertions. **Whenever you edit any HLSL cbuffer, you MUST update its Rust mirror, byte-size assertion, and `crates/vitro-gfx/tests/warp_visual.rs`:**

| Rust Struct (`vitro-gfx/src/shaders.rs`) | HLSL File & Slot | Size | Entry Points |
|---|---|---:|---|
| `ImageQuadParams` | `shaders/image_quad.hlsl` (`b0`) | `64 B` | `VSMain`, `PSMain`, `PSMainInspector` |
| `InspectorParams` | `shaders/image_quad.hlsl` (`b1`) | `48 B` | `PSMainInspector` |
| `KawaseParams` | `shaders/glass_kawase.hlsl` (`b0`) | `16 B` | `PSDownsample`, `PSUpsample` |
| `GlassCompositeParams` | `shaders/glass_kawase.hlsl` (`b1`) | `128 B` | `VSPanel`, `PSGlassComposite` |
| `HistogramParams` | `shaders/histogram_cs.hlsl` (`b0`) | `32 B` | `CSHistogram` *(paired with `CSClearHistogram` on `u0`: 1024 uints = 4 × 256 bins)* |

- **Win32 Resource Embedding (`crates/vitro-app/build.rs`):** Pure-Rust `.res` generator (zero `rc.exe` / SDK dependency) compiling `packaging/vitro.manifest` (`RT_MANIFEST`: `PerMonitorV2`, Win10/11 GUID `{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}`, `asInvoker`, `longPathAware`, UTF-8 `activeCodePage`, `SegmentHeap`) and a procedural frosted-glass multi-resolution icon (`32×32` + `64×64` `RT_GROUP_ICON` / `RT_ICON`).

### 4. Hybrid Decoder & Prefetch Pipeline (`crates/vitro-decode/`)

- **Magic-Byte First (`reader.rs`, `sniff.rs`):** Files `>= 16 KiB` use `memmap2`; `sniff_format` inspects header/footer magic bytes (never blindly trusting file extensions).
- **3-Tier Dispatch (`tier1.rs`, `tier2_wic.rs`, `tier3.rs`):**
  - **Tier 1 (Pure-Rust SIMD):** `zune-jpeg` (with zero-alloc APP1 EXIF orientation `1..=8` in `orient.rs` + embedded EXIF fast preview `extract_fast_preview`), `zune-png` (8-bit SIMD) + `png` (16-bit → `Rgba16Float` + `iCCP`/`sRGB`/`gAMA`/`cICP`), `gif` (full disposal compositing), `image-webp` (static + animated), pure-Rust `bmp_ico.rs`.
  - **Tier 2 (Lazy WIC):** Per-worker-thread `CoInitializeEx(COINIT_MULTITHREADED)` + `IWICImagingFactory` with strict COM release ordering on thread drop; handles HEIC/AVIF/TIFF/RAW/JXR + `IWICColorContext` ICC & half-float HDR at **0 KB binary cost**.
  - **Tier 3 (Lazy Pro / GPU):** `exr`, `zune-hdr`, pure-Rust TGA, `ddsfile` (direct BC1–BC7 mip-chain VRAM pass-through), `ktx2` (direct mip pass-through + pure-Rust `ruzstd`/`miniz_oxide` capped at `256 MiB` and `max_possible_mips`), lazy `kamadak-exif` (`exif.rs`), and ~100 ns single-block 4×4 CPU probing (`probe.rs::probe_pixel`) covering all BC1–BC7 modes.
- **Generational Ring-Buffer Prefetcher (`prefetch.rs::DecodePool`):** Worker pool capped at `(num_cpus - 1).clamp(2, 6)` with configurable RAM cap (`cache_mb`, default 512 MiB), `AtomicU64` generation cancellation dropping stale scrubs immediately, and directional prefetch window biasing (`Forward` `[N+1..N+k]`, `Backward` `[N-1..N-k]`, `Stationary` `[N+1, N-1, N+2, N-2]`).

### 5. Safety, Concurrency & Win32 Invariants (Do Not Regress)

| Subsystem | File(s) | Hard Invariant |
|---|---|---|
| **UI Thread Responsiveness** | `crates/vitro-app/src/runtime.rs`, `file_worker.rs` | UI thread must never block on disk I/O, directory enumeration, or Recycle Bin ops; background workers wake UI via `WindowWaker` (`WM_APP_WAKE`). |
| **0% Idle Power** | `runtime.rs`, `crates/vitro-win32/src/window.rs` | Active springs/animations pace on DXGI waitable object; settled state blocks in `MsgWaitForMultipleObjectsEx` (`INFINITE` or exact HUD auto-hide timeout). |
| **Overlapped Named-Pipe IPC** | `crates/vitro-win32/src/ipc.rs` | Every `CancelIoEx` MUST immediately drain via `cancel_and_drain_overlapped` (`GetOverlappedResult(..., true)`) before stack `OVERLAPPED`/buffers drop. `TokenUser` uses `Vec<usize>` alignment + `read_unaligned`. Pipe enforces `PIPE_REJECT_REMOTE_CLIENTS`, `FILE_FLAG_FIRST_PIPE_INSTANCE`, and current-user-SID DACL (`D:(A;;GA;;;{sid})`). |
| **Clipboard Ownership & DIB Safety** | `crates/vitro-win32/src/clipboard.rs` | Once `SetClipboardData` succeeds, Windows owns the `HGLOBAL` (never `GlobalFree`). Untrusted clipboard DIBs enforce checked arithmetic, `MAX_CLIPBOARD_DIB_DIM` (32,768), and `MAX_CLIPBOARD_DIB_PIXELS` (64 MP) before allocation. |
| **Profiler Memory Safety** | `crates/vitro-trace/src/lib.rs` | `TraceRing` is zero-`unsafe` (per-slot `Mutex<Option<SlotData>>` backed by Windows `SRWLOCK` + monotonic `write_cursor`/`min_seq`), guarded by an 8-thread MPMC wraparound + clear stress test. |
| **GPU Texture Upload Bounds** | `crates/vitro-gfx/src/image_pass.rs` | `validate_mip_subresource` validates mip count, per-level dimensions, `pitch >= min_row_pitch`, and `(blocks_y - 1) * pitch + min_row_pitch <= mip.data.len()` before `unsafe CreateTexture2D`. |
| **HKCU Default App Registration** | `crates/vitro-win32/src/register.rs` | Never write to `HKLM` or forge Windows `UserChoice` hashes; touch only `HKCU\Software\Classes\Vitro.Image` and `HKCU\Software\RegisteredApplications\Vitro`. |

### 6. Agent Verification, Profiling & Optimization Playbook

Use **Windows PowerShell 5.1+** syntax (`;` instead of `&&`). If Cargo is installed in user space, prepend `$env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"`.

> **Toolchain Note (Local vs. CI):** GitHub Actions `windows-latest` runners use full MSVC (`ilammy/msvc-dev-cmd` for x64 + ARM64 release cross-compilation in `.github/workflows/release.yml`). On restricted local Windows hosts without admin Visual Studio BuildTools, Cargo can link natively using user-space `lld-link.exe` + extracted MSVC/Win11SDK `.lib`s configured solely in `%USERPROFILE%\.cargo\config.toml` — never commit machine-local `.cargo/config.toml` overrides to the repo.

```powershell
# 1. Format, strict lint & full 82-test workspace verification
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
$env:VITRO_FORCE_WARP = "1"; cargo test --workspace

# 2. Targeted headless D3D11 WARP visual & compute regression tests (12 tests, no GPU needed)
$env:VITRO_FORCE_WARP = "1"; cargo test -p vitro-gfx --test warp_visual -- --nocapture

# 3. Pure-Rust dependency audit (must print nothing)
cargo tree --workspace --prefix none | Select-String -Pattern '^(cc|cmake|nasm-rs|vcpkg|pkg-config) '

# 4. Release build, binary size gate (<= 4.5 MB hard / <= 4.0 MB target) & zero d3dcompiler_47.dll check
cargo build --release --locked --package vitro-app --bin vitro
$exe = Get-Item target\release\vitro.exe; "{0:N2} MB ({1} bytes)" -f ($exe.Length/1MB), $exe.Length
.\target\release\vitro.exe --warp --trace-json --trace-exit path\to\image.png

# 5. Decode microbenchmarks & reproducible cold/warm/competitor startup race
cargo bench -p vitro-decode --bench decode_bench
.\benches\startup_race.ps1 -ColdRuns 10 -WarmRuns 10 -OutputMarkdown benches\results\race.md
```

### 7. High-Leverage Optimization & v0.2 Extension Map

| Target Area | Exact Files & Entry Points | Optimization / Extension Opportunity |
|---|---|---|
| **Cold HW `D3D11CreateDevice` (`t2 = 64.6 ms` on RX 580)** | `crates/vitro-gfx/src/device.rs`, `swapchain.rs`, `crates/vitro-app/src/runtime.rs` | Profile `D3D11CreateDevice` flags, DXGI factory creation (`CreateDXGIFactory2`), and swapchain/DComp commit ordering; consider optional DXGI shader/pipeline warm hints or deferred HDR `IDXGIOutput6` query to Phase 1 when SDR is detected. |
| **Warm Standby IPC p95 Tail (`26.0 ms` vs `1.53 ms` p50)** | `crates/vitro-app/src/runtime.rs` (`ipc_rx` loop), `crates/vitro-win32/src/ipc.rs` | Inspect first-open cold decode vs cached reuse in `ipc_rx`; investigate moving `ScanFolder` or `DComp::Commit()` latency spikes on cache misses and pre-allocating staging upload buffers. |
| **4K PNG & HDR Decode Throughput (`t3 = 23.3 ms`)** | `crates/vitro-decode/src/tier1.rs`, `tier3.rs`, `prefetch.rs` | Benchmark `zune-png` row-filter paths, reuse scratch decode buffers per worker thread in `DecodePool`, and parallelize EXR/HDR `f32 -> f16` conversion across scanlines. |
| **Shader Occupancy & Glass HUD Cost** | `shaders/image_quad.hlsl`, `shaders/glass_kawase.hlsl`, `shaders/histogram_cs.hlsl`, `crates/vitro-gfx/src/glass_hud.rs` | Skip Kawase downsample/upsample passes when `HudLayout::has_visible_glass()` is false (already gated — keep invariant!), reuse 1/4-res blur RTs on static frames, and stride `CSHistogram` (`stride >= 2`) for >8K textures. |
| **Binary Size Headroom (`2.34 MB` vs `4.0 MB` goal)** | Root `Cargo.toml` `[profile.release]` | Use `cargo bloat --release -p vitro-app --bin vitro` before adding new dependencies; keep non-SIMD crates at `opt-level = "z"`. |
| **v0.2: Live File Hot-Reload** | `crates/vitro-win32/src/folder.rs`, `crates/vitro-core/src/messages.rs`, `crates/vitro-app/src/runtime.rs` | Add `ReadDirectoryChangesW` watcher on active directory in `FileWorker`, emit `AppEvent::FileModified`, and reload texture in-place while preserving `SpringCamera` pan/zoom. |
| **v0.2: OneDrive / Cloud Placeholder Safety** | `crates/vitro-win32/src/folder.rs`, `crates/vitro-decode/src/reader.rs` | Check `FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS` / `FILE_ATTRIBUTE_OFFLINE` during folder scan and skip prefetching dehydrated cloud placeholders until explicitly opened. |
| **v0.2: Quick-Crop / Micro-Export & SVG / JXL / A-B Wipe** | `crates/vitro-core/src/messages.rs`, `crates/vitro-decode/src/tier3.rs`, `shaders/image_quad.hlsl`, `crates/vitro-gfx/src/image_pass.rs` | Keep all v0.2 encoders/decoders strictly lazy (Phase 2) and pure Rust so Phase 0 cold start and `<= 4.0 MB` binary size never regress. |

---

## License

Vitro is dual-licensed under either of the following licenses, at your option:

- **MIT License** ([`LICENSE-MIT`](LICENSE-MIT))
- **Apache License, Version 2.0** ([`LICENSE-APACHE`](LICENSE-APACHE))

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in Vitro by you shall be dual licensed as above, without any additional terms or conditions.
