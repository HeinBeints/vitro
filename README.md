<div align="center">

# Vitro

**Sub-35ms cold-start (`1.53 ms` warm IPC), glassmorphic Windows image viewer built directly on Win32, Direct3D 11, DirectComposition, and HLSL.**

[![CI](https://github.com/vitro-rs/vitro/actions/workflows/ci.yml/badge.svg)](https://github.com/vitro-rs/vitro/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/vitro-rs/vitro?display_name=tag)](https://github.com/vitro-rs/vitro/releases)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20%2F%20Apache--2.0-blue.svg)](#license)
[![Platform: Windows 10/11](https://img.shields.io/badge/platform-Windows%2010%2F11%20(x64%20%7C%20ARM64)-0078D6.svg)](#installation)
[![Binary Size](https://img.shields.io/badge/binary-2.34%20MB-brightgreen.svg)](#benchmarks--trace-startup-telemetry)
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

### Workspace Layout

| Crate / Directory | Responsibility |
|---|---|
| `crates/vitro-app` | Thin `vitro.exe` binary entry point, CLI flags, keyboard/HUD interaction, 3-phase runtime loop, pure-Rust `.res` compiler (`build.rs`) embedding `packaging/vitro.manifest` + procedural multi-res prism icon |
| `crates/vitro-win32` | Frameless Win32 windowing (`WM_NCCALCSIZE`, Per-Monitor DPI V2, Aero Snap), DWM Acrylic/Mica + Win10 fallback, `StrCmpLogicalW` folder scan, Clipboard (`PNG` + `CF_DIBV5`/`CF_DIB`/`CF_HDROP`/`CF_UNICODETEXT`), silent Recycle Bin (`IFileOperation`) + real `$Recycle.Bin` `Ctrl+Z` restore, user-SID DACL Named-Pipe IPC (`\\.\pipe\vitro-ipc-<sid>`), HKCU registration |
| `crates/vitro-gfx` | Direct3D 11 + DirectComposition + Direct2D/DirectWrite renderer, build-time HLSL → DXBC precompilation (`build.rs` via `d3dcompiler_47.dll`, zero runtime import), Dual-Kawase glass HUD, direct BC1–BC7 mip uploads, scRGB HDR output, lazy Option 2 Inspector & `CSHistogram`, headless D3D11 WARP visual regression suite (`tests/warp_visual.rs`) |
| `crates/vitro-decode` | Tier 1 pure-Rust SIMD decoders + lazy Tier 2 WIC fallback + lazy Tier 3 EXR/HDR/DDS/KTX2/TGA decoders + lazy `kamadak-exif` + single-block BC1–BC7 pixel probe + generational directional ring-buffer prefetcher (`DecodePool`) |
| `crates/vitro-core` | Platform-independent state machine: critically-damped 120–240 Hz spring camera, shared image/mip/HDR DTOs, inspector state, `vitro.toml` config, undo/cull stack |
| `crates/vitro-trace` | Zero-dependency QPC microsecond startup (`t0..t5`) & lock-free/per-slot event & frame-time profiler (`StartupReport::to_json()` / `to_table()`) |
| `shaders/` | SM 5.0 HLSL shaders (`image_quad.hlsl`, `glass_kawase.hlsl`, `histogram_cs.hlsl`) — 10 entry points precompiled to DXBC at build time |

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
scoop install https://raw.githubusercontent.com/vitro-rs/vitro/main/packaging/scoop/vitro.json

# WinGet
winget install Vitro.Vitro
```

### Portable Binary (GitHub Releases)

1. Download `vitro-vX.Y.Z-x86_64-pc-windows-msvc.zip` (or `aarch64-pc-windows-msvc.zip` for Windows on ARM) from [GitHub Releases](https://github.com/vitro-rs/vitro/releases).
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
git clone https://github.com/vitro-rs/vitro.git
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

## License

Vitro is dual-licensed under either of the following licenses, at your option:

- **MIT License** ([`LICENSE-MIT`](LICENSE-MIT))
- **Apache License, Version 2.0** ([`LICENSE-APACHE`](LICENSE-APACHE))

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in Vitro by you shall be dual licensed as above, without any additional terms or conditions.
