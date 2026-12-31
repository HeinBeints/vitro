//! `vitro.toml` user configuration parser and serializer.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::hud::AlphaBackdrop;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("failed to read config file: {0}")]
    Io(#[from] std::io::Error),
    #[error("failed to parse vitro.toml: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("failed to serialize vitro.toml: {0}")]
    Serialize(#[from] toml::ser::Error),
}

/// Windows 11 DWM system backdrop material (`DWMWA_SYSTEMBACKDROP_TYPE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WindowBackdrop {
    /// `DWMSBT_TRANSIENTWINDOW` frosted glass Acrylic.
    #[default]
    Acrylic,
    /// `DWMSBT_MAINWINDOW` subtle wallpaper-tinted Mica.
    Mica,
    /// Solid dark matte fallback (also used automatically on Windows 10).
    #[serde(alias = "dark")]
    Solid,
}

/// How new image opens behave when Warm Standby IPC is enabled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WindowMode {
    /// Spawn an independent glass window per open (great for side-by-side comparison).
    #[default]
    Multi,
    /// Reuse the existing active Vitro window.
    Reuse,
}

/// Visual color theme for Vitro's canvas and frosted glass chrome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UiTheme {
    /// Warm neutral graphite inspired by Discord Dark (default).
    #[default]
    Discord,
    /// Deep near-black high-contrast monochrome theme.
    Onyx,
}

impl UiTheme {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Discord => "Discord",
            Self::Onyx => "Onyx",
        }
    }
}

/// Camera panning and zoom physics behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PanMode {
    /// Critically-damped spring physics with smooth glide and gentle edge bounce.
    #[default]
    Fluid,
    /// Instant linear 1:1 Windows Photos-style panning strictly locked inside image bounds.
    Stiff,
    /// Unrestricted panning even when zoomed out (clamped only so the image never leaves screen).
    Free,
}

impl PanMode {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Fluid => "Fluid",
            Self::Stiff => "Stiff",
            Self::Free => "Free",
        }
    }

    pub const fn next(self) -> Self {
        match self {
            Self::Fluid => Self::Stiff,
            Self::Stiff => Self::Free,
            Self::Free => Self::Fluid,
        }
    }
}

/// Action performed by 1-key culling shortcuts (`1`–`5`, `F`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CullActionMode {
    #[default]
    Move,
    Copy,
}

/// Configuration for one quick-cull slot (`1`..=`5`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CullSlot {
    /// Number key `1..=5`.
    pub key: u8,
    /// Display label used in glass confirmation toasts.
    #[serde(default)]
    pub label: String,
    /// Relative sibling subfolder (e.g. `"_picks"`) or absolute destination directory path.
    #[serde(alias = "path")]
    pub target_dir: String,
    /// Move or copy the active file into `target_dir`.
    #[serde(default, alias = "action")]
    pub mode: CullActionMode,
}

impl CullSlot {
    /// Resolves the target directory relative to the active image's parent folder,
    /// or returns the absolute path directly when configured as absolute.
    pub fn resolve_destination_dir(&self, source_file: &Path) -> PathBuf {
        let configured = Path::new(&self.target_dir);
        if configured.is_absolute() {
            configured.to_path_buf()
        } else {
            source_file
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join(configured)
        }
    }
}

/// User-overridable keyboard shortcuts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Keybindings {
    pub fit: String,
    pub toggle_actual_size: String,
    pub toggle_inspector: String,
    pub cycle_backdrop: String,
    pub toggle_pin: String,
    pub toggle_fullscreen: String,
    pub delete: String,
    pub undo: String,
    pub copy_image: String,
    pub paste_image: String,
    pub copy_path: String,
    pub copy_pixel: String,
    pub channel_r: String,
    pub channel_g: String,
    pub channel_b: String,
    pub channel_a: String,
    pub channel_luma: String,
    pub toggle_tiling: String,
    pub mip_prev: String,
    pub mip_next: String,
    pub flag_pick: String,
    pub play_pause: String,
    pub prev_frame: String,
    pub next_frame: String,
}

impl Default for Keybindings {
    fn default() -> Self {
        Self {
            fit: "0".into(),
            toggle_actual_size: "Space".into(),
            toggle_inspector: "I".into(),
            cycle_backdrop: "B".into(),
            toggle_pin: "P".into(),
            toggle_fullscreen: "F11".into(),
            delete: "Delete".into(),
            undo: "Ctrl+Z".into(),
            copy_image: "Ctrl+C".into(),
            paste_image: "Ctrl+V".into(),
            copy_path: "Ctrl+Shift+C".into(),
            copy_pixel: "Shift+C".into(),
            channel_r: "R".into(),
            channel_g: "G".into(),
            channel_b: "B".into(),
            channel_a: "A".into(),
            channel_luma: "L".into(),
            toggle_tiling: "T".into(),
            mip_prev: "[".into(),
            mip_next: "]".into(),
            flag_pick: "F".into(),
            play_pause: "K".into(),
            prev_frame: ",".into(),
            next_frame: ".".into(),
        }
    }
}

/// Root `vitro.toml` user configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VitroConfig {
    /// Opt-in Warm Standby background daemon (`<5 ms` warm open via named pipe).
    /// Strictly `false` by default for zero background footprint.
    pub warm_standby: bool,
    /// Multi-window vs single-window reuse when Warm Standby is enabled.
    pub window_mode: WindowMode,
    /// Windows 11 DWM glass material (`acrylic` | `mica` | `solid`).
    pub backdrop: WindowBackdrop,
    /// Initial transparency backdrop behind alpha-channel images.
    pub default_alpha_backdrop: AlphaBackdrop,
    /// Maximum decoded prefetch cache budget in MiB (default: 128 MiB).
    pub cache_mb: usize,
    /// Floating HUD auto-hide delay in seconds.
    pub hud_auto_hide_sec: f32,
    /// User UI scale multiplier (`0.75..=1.75`, default `1.0` applied on top of DPI/resolution scaling).
    pub ui_scale: f32,
    /// Visual color theme (`discord` | `onyx`).
    pub theme: UiTheme,
    /// Camera panning physics behavior (`fluid` | `stiff` | `free`).
    pub pan_mode: PanMode,
    /// Automatically check GitHub Releases for newer versions on startup (Phase 1 background).
    pub auto_check_updates: bool,
    /// Automatically slide open the Option 2 Inspector for `.exr`/`.hdr`/`.dds`/`.ktx2`/`.tga`.
    pub auto_open_inspector_for_pro_formats: bool,
    /// Which cull slot key (`1..=5`) the `F` (Flag/Pick) shortcut triggers.
    pub flag_slot: u8,
    /// 1-key quick-cull destination slots (`1`..=`5`).
    /// Accepts both `[[cull_slots]]` array-of-tables and `[cull_slots] 1 = { action = "move", path = "_picks" }` map syntax.
    #[serde(deserialize_with = "deserialize_cull_slots")]
    pub cull_slots: Vec<CullSlot>,
    /// Keyboard shortcut bindings.
    pub keybindings: Keybindings,
}

impl Default for VitroConfig {
    fn default() -> Self {
        Self {
            warm_standby: false,
            window_mode: WindowMode::Multi,
            backdrop: WindowBackdrop::Solid,
            default_alpha_backdrop: AlphaBackdrop::Dark,
            cache_mb: 128,
            hud_auto_hide_sec: 2.0,
            ui_scale: 1.0,
            theme: UiTheme::Discord,
            pan_mode: PanMode::Fluid,
            auto_check_updates: true,
            auto_open_inspector_for_pro_formats: true,
            flag_slot: 1,
            cull_slots: default_cull_slots(),
            keybindings: Keybindings::default(),
        }
    }
}

pub fn default_cull_slots() -> Vec<CullSlot> {
    vec![
        CullSlot {
            key: 1,
            label: "Picks".into(),
            target_dir: "_picks".into(),
            mode: CullActionMode::Move,
        },
        CullSlot {
            key: 2,
            label: "Rejects".into(),
            target_dir: "_rejects".into(),
            mode: CullActionMode::Move,
        },
        CullSlot {
            key: 3,
            label: "Selects".into(),
            target_dir: "_selects".into(),
            mode: CullActionMode::Copy,
        },
        CullSlot {
            key: 4,
            label: "Review".into(),
            target_dir: "_review".into(),
            mode: CullActionMode::Move,
        },
        CullSlot {
            key: 5,
            label: "Archive".into(),
            target_dir: "_archive".into(),
            mode: CullActionMode::Move,
        },
    ]
}

impl VitroConfig {
    /// Parses `vitro.toml` text, filling omitted fields with safe defaults.
    pub fn parse_toml(content: &str) -> Result<Self, ConfigError> {
        let mut cfg: Self = toml::from_str(content)?;
        cfg.sanitize();
        Ok(cfg)
    }

    /// Serializes this config to clean, pretty-printed `vitro.toml` text.
    pub fn to_toml_string(&self) -> Result<String, ConfigError> {
        Ok(toml::to_string_pretty(self)?)
    }

    /// Loads config from `path`, or returns `VitroConfig::default()` if the file does not exist.
    pub fn load_or_default(path: &Path) -> Result<Self, ConfigError> {
        match std::fs::read_to_string(path) {
            Ok(content) => Self::parse_toml(&content),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(ConfigError::Io(e)),
        }
    }

    /// Saves this config to `path`, creating parent directories if needed.
    pub fn save_to_path(&self, path: &Path) -> Result<(), ConfigError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let text = self.to_toml_string()?;
        std::fs::write(path, text)?;
        Ok(())
    }

    /// Saves this config to `%APPDATA%\Vitro\vitro.toml`.
    pub fn save_to_default_path(&self) -> Result<(), ConfigError> {
        if let Some(path) = Self::default_path() {
            self.save_to_path(&path)?;
        }
        Ok(())
    }

    /// Default per-user config location (`%APPDATA%\Vitro\vitro.toml` on Windows).
    pub fn default_path() -> Option<PathBuf> {
        std::env::var_os("APPDATA")
            .or_else(|| std::env::var_os("XDG_CONFIG_HOME"))
            .map(|dir| PathBuf::from(dir).join("Vitro").join("vitro.toml"))
    }

    /// Looks up a configured cull slot by digit key `1..=5`.
    pub fn cull_slot(&self, key: u8) -> Option<&CullSlot> {
        self.cull_slots.iter().find(|s| s.key == key)
    }

    /// Clamps out-of-range numeric preferences to safe operational limits.
    pub fn sanitize(&mut self) {
        self.cache_mb = self.cache_mb.clamp(16, 2048);
        self.hud_auto_hide_sec = self.hud_auto_hide_sec.clamp(0.25, 30.0);
        if !self.ui_scale.is_finite() {
            self.ui_scale = 1.0;
        }
        self.ui_scale = self.ui_scale.clamp(0.75, 1.75);
        self.flag_slot = self.flag_slot.clamp(1, 5);
        for slot in &mut self.cull_slots {
            if slot.label.is_empty() {
                slot.label = slot.target_dir.trim_start_matches('_').to_string();
            }
        }
    }
}

fn deserialize_cull_slots<'de, D>(deserializer: D) -> Result<Vec<CullSlot>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    struct MapSlot {
        #[serde(default)]
        label: String,
        #[serde(alias = "path")]
        target_dir: String,
        #[serde(default, alias = "action")]
        mode: CullActionMode,
    }

    #[derive(Deserialize)]
    #[serde(untagged)]
    enum SlotsInput {
        List(Vec<CullSlot>),
        Map(std::collections::BTreeMap<String, MapSlot>),
    }

    match SlotsInput::deserialize(deserializer)? {
        SlotsInput::List(list) => Ok(list),
        SlotsInput::Map(map) => {
            let mut out = Vec::with_capacity(map.len());
            for (k, v) in map {
                let key = k.parse::<u8>().map_err(|_| {
                    serde::de::Error::custom(format!("cull slot key '{k}' must be a digit 1..=5"))
                })?;
                let label = if v.label.is_empty() {
                    v.target_dir.trim_start_matches('_').to_string()
                } else {
                    v.label
                };
                out.push(CullSlot {
                    key,
                    label,
                    target_dir: v.target_dir,
                    mode: v.mode,
                });
            }
            out.sort_by_key(|s| s.key);
            Ok(out)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_default_config_toml() {
        let cfg = VitroConfig::default();
        let serialized = cfg.to_toml_string().expect("serialize default config");
        let parsed = VitroConfig::parse_toml(&serialized).expect("re-parse config");
        assert_eq!(cfg, parsed);
        assert!(!parsed.warm_standby);
        assert_eq!(parsed.cull_slots.len(), 5);
    }

    #[test]
    fn partial_toml_uses_defaults_and_sanitizes() {
        let input = r#"
warm_standby = true
window_mode = "reuse"
backdrop = "mica"
cache_mb = 4

[[cull_slots]]
key = 1
label = "Hero"
target_dir = "_hero"
mode = "copy"
"#;
        let cfg = VitroConfig::parse_toml(input).expect("parse partial config");
        assert!(cfg.warm_standby);
        assert_eq!(cfg.window_mode, WindowMode::Reuse);
        assert_eq!(cfg.backdrop, WindowBackdrop::Mica);
        assert_eq!(cfg.cache_mb, 16); // clamped from 4
        let slot1 = cfg.cull_slot(1).expect("slot 1");
        assert_eq!(slot1.label, "Hero");
        assert_eq!(slot1.mode, CullActionMode::Copy);
        assert_eq!(cfg.keybindings.toggle_inspector, "I");
    }

    #[test]
    fn parses_readme_map_cull_slots_and_dark_backdrop_alias() {
        let readme_toml = r#"
backdrop = "dark"
warm_standby = false
window_mode = "multi"
cache_mb = 512

[cull_slots]
1 = { action = "move", path = "_picks" }
2 = { action = "copy", path = "_rejects" }
"#;
        let cfg = VitroConfig::parse_toml(readme_toml).expect("parse README vitro.toml");
        assert_eq!(cfg.backdrop, WindowBackdrop::Solid);
        assert_eq!(cfg.cull_slots.len(), 2);
        let s1 = cfg.cull_slot(1).expect("slot 1");
        assert_eq!(s1.target_dir, "_picks");
        assert_eq!(s1.mode, CullActionMode::Move);
        assert_eq!(s1.label, "picks");
        let s2 = cfg.cull_slot(2).expect("slot 2");
        assert_eq!(s2.mode, CullActionMode::Copy);
    }
}
