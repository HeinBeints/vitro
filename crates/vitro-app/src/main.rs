#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Vitro (`vitro.exe`) — Sub-35ms, glassmorphic Windows image viewer.
//!
//! Orchestrates the 3-Phase First-Pixel-First startup pipeline across:
//! - `vitro-trace`: Zero-overhead QPC microsecond startup & frame-time profiler
//! - `vitro-core`: Pure platform-independent spring camera, state machine, config, undo
//! - `vitro-decode`: Hybrid pure-Rust SIMD + lazy WIC + direct BC1–BC7/EXR/KTX2 decoder + prefetcher
//! - `vitro-win32`: Frameless Win11 Acrylic/Mica window, DPI V2, Explorer sort, clipboard, Recycle Bin, HKCU register, Warm Standby IPC
//! - `vitro-gfx`: Direct3D 11 + DirectComposition + Direct2D/DirectWrite frosted glass HUD + lazy Option 2 GPU Inspector

mod cli;
mod controller;
mod file_worker;
mod hud_interact;
mod input;
mod runtime;
mod shortcuts;
mod thumb_worker;

use cli::CliArgs;
use vitro_trace::{mark_phase, StartupPhase};
use vitro_win32::{register_current_exe, unregister_current_exe};

/// Attaches to the parent console when launched from an interactive terminal with CLI output flags,
/// while keeping redirected stdout/stderr pipes intact and avoiding any console window on Explorer launches.
#[cfg(windows)]
fn attach_parent_console_if_needed() {
    const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
    const STD_OUTPUT_HANDLE: u32 = (-11i32) as u32;
    const INVALID_HANDLE: isize = -1;

    extern "system" {
        fn GetStdHandle(n_std_handle: u32) -> isize;
        fn AttachConsole(dw_process_id: u32) -> i32;
    }

    // SAFETY: Standard Win32 kernel32 console queries; only attach when stdout is not already redirected.
    unsafe {
        let out = GetStdHandle(STD_OUTPUT_HANDLE);
        if out == 0 || out == INVALID_HANDLE {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

fn main() {
    mark_phase(StartupPhase::T0MainEntry);
    let args = CliArgs::parse(std::env::args());

    #[cfg(windows)]
    if args.show_help
        || args.show_version
        || args.register
        || args.unregister
        || args.trace_startup
        || args.trace_json
    {
        attach_parent_console_if_needed();
    }

    use std::io::Write as _;
    if args.show_help {
        let _ = write!(std::io::stdout(), "{}", CliArgs::usage_text());
        return;
    }
    if args.show_version {
        let _ = writeln!(std::io::stdout(), "vitro {}", env!("CARGO_PKG_VERSION"));
        return;
    }

    if args.register {
        match register_current_exe(args.open_default_apps_settings) {
            Ok(plan) => {
                let _ = writeln!(
                    std::io::stdout(),
                    "Registered Vitro under HKCU for {} ({} registry entries).",
                    plan.exe_path.display(),
                    plan.entries.len()
                );
            }
            Err(e) => {
                let _ = writeln!(std::io::stderr(), "Failed to register Vitro: {e}");
                std::process::exit(1);
            }
        }
        return;
    }

    if args.unregister {
        match unregister_current_exe() {
            Ok(()) => {
                let _ = writeln!(std::io::stdout(), "Removed Vitro HKCU file associations.");
            }
            Err(e) => {
                let _ = writeln!(std::io::stderr(), "Failed to unregister Vitro: {e}");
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
        let _ = writeln!(std::io::stderr(), "Vitro error: {err}");
        std::process::exit(1);
    }
}
