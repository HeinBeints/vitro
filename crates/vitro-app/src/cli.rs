//! Command-line interface parsing for `vitro.exe`.

use std::path::PathBuf;

/// Parsed CLI options for `vitro.exe`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CliArgs {
    /// Optional image file path to open immediately in Phase 0.
    pub image_path: Option<PathBuf>,
    /// Emit QPC startup trace (`t0..t5`) after first present / Phase 1 hydration.
    pub trace_startup: bool,
    /// Emit startup trace as machine-readable JSON (for `benches/startup_race.ps1`).
    pub trace_json: bool,
    /// Exit automatically right after Phase 1 hydration when tracing cold-start benchmarks.
    pub trace_exit: bool,
    /// Run in opt-in Warm Standby background daemon mode (`HWND_MESSAGE` + pre-warmed D3D11 + Named Pipe IPC).
    pub daemon: bool,
    /// Register Vitro under HKCU (`Software\Classes\Vitro.Image` + `RegisteredApplications`) without Admin/UAC.
    pub register: bool,
    /// Remove Vitro's HKCU file-association registration keys.
    pub unregister: bool,
    /// Open Windows Default Apps settings page after `--register`.
    pub open_default_apps_settings: bool,
    /// Force D3D11 WARP software rendering (also honored via `VITRO_FORCE_WARP=1`).
    pub force_warp: bool,
    /// Print CLI help and exit.
    pub show_help: bool,
    /// Print version and exit.
    pub show_version: bool,
}

impl CliArgs {
    /// Parses CLI arguments from an iterator (first item is argv[0]).
    pub fn parse<I, S>(iter: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut args = Self::default();
        let mut positional_only = false;

        for raw in iter.into_iter().skip(1) {
            let arg = raw.as_ref();
            if positional_only {
                if args.image_path.is_none() {
                    args.image_path = Some(PathBuf::from(arg));
                }
                continue;
            }
            match arg {
                "--" => positional_only = true,
                "--trace-startup" => args.trace_startup = true,
                "--trace-json" => {
                    args.trace_startup = true;
                    args.trace_json = true;
                }
                "--trace-exit" => {
                    args.trace_startup = true;
                    args.trace_exit = true;
                }
                "--daemon" => args.daemon = true,
                "--register" => args.register = true,
                "--unregister" => args.unregister = true,
                "--open-settings" => args.open_default_apps_settings = true,
                "--warp" => args.force_warp = true,
                "-h" | "--help" => args.show_help = true,
                "-V" | "--version" => args.show_version = true,
                other if !other.starts_with('-') && args.image_path.is_none() => {
                    args.image_path = Some(PathBuf::from(other));
                }
                _ => {}
            }
        }

        if std::env::var("VITRO_FORCE_WARP")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false)
        {
            args.force_warp = true;
        }

        args
    }

    pub fn usage_text() -> &'static str {
        concat!(
            "Vitro ",
            env!("CARGO_PKG_VERSION"),
            " — Sub-35ms Glassmorphic Image Viewer for Windows\n\n",
            "USAGE:\n",
            "    vitro.exe [OPTIONS] [IMAGE_PATH]\n\n",
            "OPTIONS:\n",
            "    --trace-startup    Print QPC microsecond startup trace (t0..t5)\n",
            "    --trace-json       Print startup trace as JSON (benchmark harness)\n",
            "    --trace-exit       Exit after printing startup trace\n",
            "    --daemon           Start opt-in Warm Standby background daemon (<5ms opens)\n",
            "    --register         Register HKCU file associations (zero admin required)\n",
            "    --open-settings    Launch Windows Default Apps settings with --register\n",
            "    --unregister       Remove Vitro HKCU file associations\n",
            "    --warp             Force D3D11 WARP software renderer\n",
            "    -V, --version      Print version\n",
            "    -h, --help         Print help\n"
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_benchmark_and_registration_flags() {
        let a = CliArgs::parse(["vitro.exe", "--trace-json", "--trace-exit", r"C:\a\b.png"]);
        assert!(a.trace_startup);
        assert!(a.trace_json);
        assert!(a.trace_exit);
        assert_eq!(a.image_path, Some(PathBuf::from(r"C:\a\b.png")));

        let b = CliArgs::parse(["vitro.exe", "--register", "--open-settings"]);
        assert!(b.register);
        assert!(b.open_default_apps_settings);
        assert!(!b.unregister);

        let c = CliArgs::parse(["vitro.exe", "--", "-weird-name.png"]);
        assert_eq!(c.image_path, Some(PathBuf::from("-weird-name.png")));
    }
}
