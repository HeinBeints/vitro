//! Vitro (`vitro.exe`) — Sub-35ms, glassmorphic Windows image viewer.
//!
//! Orchestrates the 3-Phase First-Pixel-First startup pipeline across:
//! - `vitro-trace`: Zero-overhead QPC microsecond startup & frame-time profiler
//! - `vitro-core`: Pure platform-independent spring camera, state machine, config, undo
//! - `vitro-decode`: Hybrid pure-Rust SIMD + lazy WIC + direct BC1–BC7/EXR/KTX2 decoder + prefetcher
//! - `vitro-win32`: Frameless Win11 Acrylic/Mica window, DPI V2, Explorer sort, clipboard, Recycle Bin, HKCU register, Warm Standby IPC
//! - `vitro-gfx`: Direct3D 11 + DirectComposition + Direct2D/DirectWrite frosted glass HUD + lazy Option 2 GPU Inspector

// Keep console attached when launched from terminal (`--trace-startup` / `--help` / benchmarks)
// while remaining clean for Explorer double-click launches.
mod cli;
mod controller;
mod file_worker;
mod hud_interact;
mod input;
mod runtime;
mod shortcuts;

use cli::CliArgs;
use vitro_trace::{mark_phase, StartupPhase};
use vitro_win32::{register_current_exe, unregister_current_exe};

fn main() {
    mark_phase(StartupPhase::T0MainEntry);
    let args = CliArgs::parse(std::env::args());

    if args.show_help {
        print!("{}", CliArgs::usage_text());
        return;
    }
    if args.show_version {
        println!("vitro {}", env!("CARGO_PKG_VERSION"));
        return;
    }

    if args.register {
        match register_current_exe(args.open_default_apps_settings) {
            Ok(plan) => {
                println!(
                    "Registered Vitro under HKCU for {} ({} registry entries).",
                    plan.exe_path.display(),
                    plan.entries.len()
                );
            }
            Err(e) => {
                eprintln!("Failed to register Vitro: {e}");
                std::process::exit(1);
            }
        }
        return;
    }

    if args.unregister {
        match unregister_current_exe() {
            Ok(()) => println!("Removed Vitro HKCU file associations."),
            Err(e) => {
                eprintln!("Failed to unregister Vitro: {e}");
                std::process::exit(1);
            }
        }
        return;
    }

    let result = if args.daemon {
        runtime::run_warm_standby_daemon(args)
    } else {
        runtime::run_viewer(args)
    };

    if let Err(err) = result {
        eprintln!("Vitro error: {err}");
        std::process::exit(1);
    }
}
