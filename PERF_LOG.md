# Vitro Performance Test Log

Permanent regression-tracking log comparing every **Vitro** release, feature update, and pre-upload build against the original **`v0.1.0`** baseline (`aa200aa`).

> **How to log a new update before uploading/pushing:**
> ```powershell
> .\benches\record_perf_log.ps1 -Label "v0.2.x — short description"
> ```
> Use `-SkipCompetitors` for fast local commit checks, or omit it before any release/PR upload to run the full Cold HW + Cold WARP + Warm Standby IPC + Competitor Race + "For Nerds" deep suite.

---

## Version-over-Version Overview (vs `v0.1.0` Baseline)

| Date | Version / Commit | Binary Size | Warm IPC p50 | Cold WARP p50 | Cold HW p50 | 4K Scroll Peak RAM (WS / Priv) | Status vs `v0.1.0` |
|---|---|---:|---:|---:|---:|---:|---|
<!-- PERF_OVERVIEW_ROWS -->
| 2026-12-31 | `v0.2.0` (`712fd9b-dirty`) — Scroll RAM, Rapid-Click & Warm IPC Fix | `2.65 MB` | `1.48 ms` | `42.75 ms` | `70.32 ms` | `210.1 / 229.5 MB` | **CHECK (Cold WARP p50 (42.75 ms))** |
| 2026-12-29 | `v0.1.0` (`aa200aa`) — Baseline | `2.34 MB` | `1.53 ms` | `33.27 ms` | `86.08 ms` | _N/A (added in v0.2.0)_ | Baseline |

---

## Detailed Benchmark History (Newest First)

<!-- PERF_LOG_ENTRIES -->

### 2026-12-31 — `v0.2.0` (`712fd9b-dirty` on `main`) — Scroll RAM, Rapid-Click & Warm IPC Fix

- **Host:** Microsoft Windows 11 Pro (Build 26300) · Intel(R) Core(TM) i3-10100 CPU @ 3.60GHz · AMD Radeon RX 580 2048SP @ 60 Hz
- **Test Image:** `bench_4k.png` (3840x2160, 0.98 MB) · **Iterations:** `10` cold HW / `10` warm IPC / `5` cold WARP
- **Binary Size:** **`2.65 MB`** (`2782208` bytes; goal `<= 4.0 MB`, gate `<= 4.5 MB`) · **Status:** **CHECK (Cold WARP p50 (42.75 ms))**

#### Delta vs `v0.1.0` Baseline

| Metric | `v0.1.0` Baseline | This Build | Delta vs `v0.1.0` |
|---|---:|---:|---|
| Binary Size | `2.34 MB` | `2.65 MB` | +0.31 MB (+13.2%) [CLOSE] |
| Warm Standby IPC p50 | `1.53 ms` | `1.48 ms` | -0.05 ms (-3.3%) [FASTER] |
| Cold Start (WARP) p50 | `33.27 ms` | `42.75 ms` | +9.48 ms (+28.5%) [WATCH] |
| Cold Start (HW D3D11) p50 | `86.08 ms` | `70.32 ms` | -15.76 ms (-18.3%) [FASTER] |
| Cold Start (HW D3D11) RAM p50 | `70.41 MB` | `72.10 MB` | +1.69 MB (+2.4%) [CLOSE] |

#### Startup Race & Competitor Comparison

| Viewer | Mode | Binary (MB) | First Pixel / Window p50 (ms) | p95 (ms) | Working-Set RAM p50 (MB) | Measurement Method |
|---|---|---:|---:|---:|---:|---|
| **Vitro** | Warm Standby (`--daemon` IPC) | **2.65** | **1.48** | 31.97 | 77.45 *(22.59 idle)* | QPC --trace-json (Warm IPC) |
| **Vitro** | Cold Start (D3D11 WARP) | **2.65** | **42.75** | 44.94 | 87.20 | QPC --trace-json (t4) |
| **Vitro** | Cold Start (HW D3D11) | **2.65** | **70.32** | 75.21 | 72.10 | QPC --trace-json (t4) |
| **Windows Photos** | Cold Start | 147.42 | 378.71 | 444.80 | 106.78 | Win32 First Visible Window |
| **IrfanView** | Cold Start | 2.44 | 78.79 | 90.22 | 45.65 | Win32 First Visible Window |
| **ImageGlass** | Cold Start | 45.63 | 294.74 | 321.76 | 123.57 | Win32 First Visible Window |

<details>
<summary>For Nerds — QPC Phase Breakdown, 4K Scroll RAM Stress &amp; Decode Microbenchmarks (v0.2.0 / 712fd9b-dirty)</summary>

#### Cold-Start QPC Phase Breakdown (`bench_4k.png`)

| Phase | Milestone | HW D3D11 p50 / p95 / Min (ms) | WARP p50 / p95 / Min (ms) |
|---|---|---:|---:|
| `t1` | CreateWindowExW + DWM ready | `6.45 / 7.23 / 5.79` | `6.40 / 7.03 / 6.01` |
| `t2` | D3D11CreateDevice + DirectComposition swapchain | `52.01 / 56.24 / 49.20` | `22.04 / 22.93 / 19.59` |
| `t3` | File mmap + SIMD decode finished | `31.97 / 35.23 / 29.95` | `33.28 / 35.15 / 30.47` |
| `t4` | GPU upload + first Present (**First Pixel**) | `70.32 / 75.21 / 66.89` | `42.75 / 44.94 / 41.85` |
| `t5` | Async Phase 1 HUD + StrCmpLogicalW folder scan | `82.33 / 87.13 / 78.66` | `46.43 / 49.12 / 44.95` |
| `p2` | Lazy Option 2 GPU Inspector cost (unopened) | ``0.00`` *(not triggered)* | ``0.00`` *(not triggered)* |

#### 4K Rapid-Scroll RAM & Rapid-Click Stress Test (30 scrolls across 22 × 4K PNGs = ~730 MB RGBA8)

| Workload | Working Set Avg / Peak / Idle | Private Bytes Avg / Peak / Idle | Notes |
|---|---:|---:|---|
| Mixed-Res 4K (realloc + Trim) | `139.9 / 150.6 / 145.5 MB` | `170.2 / 200 / 199.8 MB` | Final: `p_10.png — Vitro` |
| Same-Res 4K (in-place reuse) | `198.3 / 210.1 / 209.6 MB` | `222.5 / 229.5 / 228.9 MB` | 6/6 rapid clicks+dblclicks PASS |

#### Decode Microbenchmarks (`cargo bench -p vitro-decode --bench decode_bench`)

```text
bench: decode_jpeg_512x512_simd         ...     493000 ns/iter  time: [0.470 ms 0.493 ms 0.547 ms]  (531.7 MP/s)
bench: decode_png_512x512_rgba8         ...    1530600 ns/iter  time: [1.472 ms 1.531 ms 1.700 ms]  (171.3 MP/s)
bench: decode_webp_512x512_lossless     ...    3725700 ns/iter  time: [3.641 ms 3.726 ms 3.985 ms]  (70.4 MP/s)
bench: decode_gif_256x256_3frames       ...    1200300 ns/iter  time: [1.154 ms 1.200 ms 1.783 ms]  (163.8 MP/s)
bench: decode_bmp_512x512_24bpp         ...     709100 ns/iter  time: [0.610 ms 0.709 ms 1.046 ms]  (369.7 MP/s)
bench: decode_tga_512x512_32bpp         ...    2030300 ns/iter  time: [1.856 ms 2.030 ms 3.175 ms]  (129.1 MP/s)
bench: decode_hdr_512x512_rgbe_f16      ...    4567100 ns/iter  time: [3.972 ms 4.567 ms 5.522 ms]  (57.4 MP/s)
bench: decode_exr_256x256_f16           ...    1860900 ns/iter  time: [1.486 ms 1.861 ms 2.516 ms]  (35.2 MP/s)
bench: decode_dds_512x512_bc7_10mips    ...     219300 ns/iter  time: [0.190 ms 0.219 ms 0.396 ms]  (1195.4 MP/s)
bench: probe_bc7_single_block           ...        100 ns/iter  time: [0 ns 100 ns 8600 ns]
```

#### Hard Invariant Checks

- **Pure-Rust build (0 C/C++/CMake/NASM/vcpkg deps):** PASS
- **Zero Phase 2 Inspector cost on PNG (`inspector_triggered == false`):** PASS
- **Binary size gate (`<= 4.0 MB` target / `<= 4.5 MB` hard gate):** 2.65 MB (2782208 bytes)

</details>


### 2026-12-29 — `v0.1.0` (`aa200aa`) — Initial Release Baseline

- **Host:** Windows 11 Pro (Build 26300) · Intel Core i3-10100 @ 3.60 GHz · AMD Radeon RX 580 2048SP @ 60 Hz
- **Test Image:** `bench_4k.png` (`3840×2160`, `0.84 MB`) · **Iterations:** `10` cold HW / `10` warm IPC / `5` cold WARP
- **Binary Size:** **`2.34 MB`** (`2,456,576` bytes) · **Tests:** `82/82` passing

#### Startup Race & Competitor Comparison

| Viewer | Mode | Binary (MB) | First Pixel / Window p50 (ms) | p95 (ms) | Working-Set RAM p50 (MB) | Measurement Method |
|---|---|---:|---:|---:|---:|---|
| **Vitro** | Warm Standby (`--daemon` IPC) | **2.34** | **1.53** | 26.02 | 77.68 *(22.01 idle)* | QPC `--trace-json` (Warm IPC) |
| **Vitro** | Cold Start (D3D11 WARP) | **2.34** | **33.27** | 33.92 | 86.52 | QPC `--trace-json` (`t4`) |
| **Vitro** | Cold Start (HW D3D11) | **2.34** | **86.08** | 106.52 | 70.41 | QPC `--trace-json` (`t4`) |
| **IrfanView** | Cold Start | 2.44 | 66.36 | 68.42 | 55.06 | Win32 First Visible Window |
| **ImageGlass** | Cold Start | 45.63 | 284.92 | 328.99 | 157.51 | Win32 First Visible Window |
| **Windows Photos** | Cold Start | 147.42 | 376.35 | 427.37 | 106.04 | Win32 First Visible Window |

<details>
<summary>For Nerds — QPC Phase Breakdown &amp; Decode Microbenchmarks (v0.1.0 Baseline)</summary>

#### Cold-Start QPC Phase Breakdown (`bench_4k.png`)

| Phase | Milestone | HW D3D11 p50 / p95 / Min (ms) | WARP p50 / p95 / Min (ms) |
|---|---|---:|---:|
| `t0` | Process `main()` entry | `0.00 / 0.00 / 0.00` | `0.00 / 0.00 / 0.00` |
| `t1` | `CreateWindowExW` + DWM Acrylic/Mica ready | `7.98 / 9.97 / 6.32` | `6.47 / 6.97 / 5.53` |
| `t2` | `D3D11CreateDevice` + DirectComposition swapchain ready | `64.61 / 75.78 / 54.49` | `22.96 / 24.16 / 22.24` |
| `t3` | File `mmap` + SIMD decode finished | `23.27 / 29.74 / 21.12` | `23.04 / 24.19 / 21.48` |
| `t4` | GPU texture upload + first `Present()` (**First Pixel**) | `86.08 / 106.52 / 72.63` | `33.27 / 33.92 / 32.11` |
| `t5` | Async Phase 1 HUD + `StrCmpLogicalW` folder scan ready | `95.76 / 120.93 / 84.60` | `36.28 / 37.60 / 34.89` |
| `p2` | Lazy Option 2 GPU Inspector cost (unopened) | `0.00` *(not triggered)* | `0.00` *(not triggered)* |

#### Decode Microbenchmarks (`cargo bench -p vitro-decode --bench decode_bench`)

| Benchmark | Latency | Throughput |
|---|---:|---:|
| `decode_dds_512x512_bc7_10mips` | `0.213 ms` | `1,231.9 MP/s` |
| `decode_jpeg_512x512_simd` | `0.586 ms` | `447.5 MP/s` |
| `decode_bmp_512x512_24bpp` | `0.668 ms` | `392.6 MP/s` |
| `decode_png_512x512_rgba8` | `1.687 ms` | `155.4 MP/s` |
| `decode_gif_256x256_3frames` | `1.405 ms` | `140.0 MP/s` |
| `decode_tga_512x512_32bpp` | `2.123 ms` | `123.5 MP/s` |
| `decode_webp_512x512_lossless` | `3.857 ms` | `68.0 MP/s` |
| `decode_hdr_512x512_rgbe_f16` | `4.789 ms` | `54.7 MP/s` |
| `decode_exr_256x256_f16` | `2.264 ms` | `28.9 MP/s` |
| `probe_pixel_bc7_single_block` | `100 ns/iter` | — |

</details>
