//! Keyboard shortcut translation into high-level viewer [`Action`]s.

use vitro_core::ChannelMode;

/// Modifier key bitmask for platform-independent shortcut resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Modifiers {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
}

/// Platform-independent logical key identifier (mapped from Win32 `VK_*` codes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyCode {
    Char(char), // Uppercase ASCII letter or symbol ('A'..'Z', '0'..'9', '+', '-', '[', ']', ',', '.')
    Space,
    Escape,
    Tab,
    Delete,
    Backspace,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    F1,
    F11,
}

/// High-level semantic viewer actions triggered by keyboard, mouse, or HUD buttons.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Action {
    // Camera & zoom
    ZoomIn,
    ZoomOut,
    FitToViewport,
    ToggleFitActual,

    // Folder navigation
    PrevImage,
    NextImage,
    FirstImage,
    LastImage,

    // Window & HUD
    TogglePin,
    ToggleFullscreen,
    ToggleSettings,
    ToggleKeybinds,
    ToggleFilmstrip,
    AdjustUiScale(f32),
    ResetUiScale,
    CyclePanMode,
    CycleBackdrop,
    DismissOrClose,

    // Safe file ops & culling
    DeleteToRecycleBin,
    Undo,
    CullSlot(u8),
    FlagPick,

    // Clipboard & eyedropper
    CopyImage,
    PasteImage,
    CopyFilePath,
    CopyCursorPixel,

    // v0.2 Quick Actions (View Transforms, Print, Save/Export)
    RotateCw90,
    RotateCcw90,
    FlipHorizontal,
    FlipVertical,
    PrintImage,
    SaveOrExportImage,

    // Animated GIF/WebP playback
    TogglePlayPause,
    PrevAnimFrame,
    NextAnimFrame,

    // Lazy Option 2 GPU Inspector
    ToggleInspector,
    ToggleChannel(ChannelMode),
    ToggleTiling3x3,
    PrevMipLevel,
    NextMipLevel,
    CycleToneMap,
    AdjustEv(f32),
    AdjustGamma(f32),
    ResetInspector,
}

/// Resolves a key press + modifiers into a semantic [`Action`].
///
/// Note on `B`: when the Option 2 Inspector drawer is open (or a channel swizzle is active),
/// plain `B` toggles Blue channel isolation (and `Shift+B` cycles the alpha backdrop).
/// When the Inspector is closed, plain `B` cycles the alpha backdrop (`Acrylic -> Checkerboard -> Dark -> Light`).
pub fn resolve_shortcut(
    key: KeyCode,
    mods: Modifiers,
    inspector_open_or_swizzled: bool,
) -> Option<Action> {
    if mods.ctrl && mods.shift && !mods.alt {
        return match key {
            KeyCode::Char('C') => Some(Action::CopyFilePath),
            KeyCode::Char('+') => Some(Action::AdjustUiScale(0.1)),
            KeyCode::Char('-') => Some(Action::AdjustUiScale(-0.1)),
            KeyCode::Char('0') => Some(Action::ResetUiScale),
            KeyCode::Char('R') => Some(Action::RotateCcw90),
            _ => None,
        };
    }

    if mods.ctrl && !mods.shift && !mods.alt {
        return match key {
            KeyCode::Char('C') => Some(Action::CopyImage),
            KeyCode::Char('V') => Some(Action::PasteImage),
            KeyCode::Char('Z') => Some(Action::Undo),
            KeyCode::Char('S') => Some(Action::SaveOrExportImage),
            KeyCode::Char('P') => Some(Action::PrintImage),
            KeyCode::Char('R') => Some(Action::RotateCw90),
            KeyCode::Char(',') => Some(Action::ToggleSettings),
            KeyCode::Char('0') => Some(Action::FitToViewport),
            KeyCode::Char('+') => Some(Action::ZoomIn),
            KeyCode::Char('-') => Some(Action::ZoomOut),
            _ => None,
        };
    }

    if mods.shift && !mods.ctrl && !mods.alt {
        return match key {
            KeyCode::Char('C') => Some(Action::CopyCursorPixel),
            KeyCode::Char('B') => Some(Action::CycleBackdrop),
            KeyCode::Char('H') => Some(Action::FlipHorizontal),
            KeyCode::Char('V') => Some(Action::FlipVertical),
            KeyCode::Char('/') => Some(Action::ToggleKeybinds),
            KeyCode::Char('+') => Some(Action::AdjustEv(0.25)),
            KeyCode::Char('-') => Some(Action::AdjustEv(-0.25)),
            _ => None,
        };
    }

    if mods.alt && !mods.ctrl && !mods.shift {
        return match key {
            KeyCode::Up => Some(Action::AdjustEv(0.25)),
            KeyCode::Down => Some(Action::AdjustEv(-0.25)),
            KeyCode::Right => Some(Action::AdjustGamma(0.1)),
            KeyCode::Left => Some(Action::AdjustGamma(-0.1)),
            _ => None,
        };
    }

    if mods.ctrl || mods.shift || mods.alt {
        return None;
    }

    match key {
        KeyCode::Char('+') => Some(Action::ZoomIn),
        KeyCode::Char('-') => Some(Action::ZoomOut),
        KeyCode::Char('0') => Some(Action::FitToViewport),
        KeyCode::Space => Some(Action::ToggleFitActual),
        KeyCode::Left => Some(Action::PrevImage),
        KeyCode::Right => Some(Action::NextImage),
        KeyCode::Home => Some(Action::FirstImage),
        KeyCode::End => Some(Action::LastImage),
        KeyCode::Char('P') => Some(Action::TogglePin),
        KeyCode::Char('H') => Some(Action::ToggleFilmstrip),
        KeyCode::Char('W') => Some(Action::CyclePanMode),
        KeyCode::F1 => Some(Action::ToggleKeybinds),
        KeyCode::F11 => Some(Action::ToggleFullscreen),
        KeyCode::Escape => Some(Action::DismissOrClose),
        KeyCode::Delete => Some(Action::DeleteToRecycleBin),
        KeyCode::Char('1') => Some(Action::CullSlot(1)),
        KeyCode::Char('2') => Some(Action::CullSlot(2)),
        KeyCode::Char('3') => Some(Action::CullSlot(3)),
        KeyCode::Char('4') => Some(Action::CullSlot(4)),
        KeyCode::Char('5') => Some(Action::CullSlot(5)),
        KeyCode::Char('F') => Some(Action::FlagPick),
        KeyCode::Char('K') => Some(Action::TogglePlayPause),
        KeyCode::Char(',') => Some(Action::PrevAnimFrame),
        KeyCode::Char('.') => Some(Action::NextAnimFrame),
        KeyCode::Char('I') | KeyCode::Tab => Some(Action::ToggleInspector),
        KeyCode::Char('R') => Some(Action::ToggleChannel(ChannelMode::Red)),
        KeyCode::Char('G') => Some(Action::ToggleChannel(ChannelMode::Green)),
        KeyCode::Char('B') => {
            if inspector_open_or_swizzled {
                Some(Action::ToggleChannel(ChannelMode::Blue))
            } else {
                Some(Action::CycleBackdrop)
            }
        }
        KeyCode::Char('A') => Some(Action::ToggleChannel(ChannelMode::Alpha)),
        KeyCode::Char('L') => Some(Action::ToggleChannel(ChannelMode::Luma)),
        KeyCode::Char('T') => Some(Action::ToggleTiling3x3),
        KeyCode::Char('[') => Some(Action::PrevMipLevel),
        KeyCode::Char(']') => Some(Action::NextMipLevel),
        KeyCode::Char('M') => Some(Action::CycleToneMap),
        KeyCode::Backspace => Some(Action::ResetInspector),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_core_clipboard_and_inspector_shortcuts() {
        let none = Modifiers::default();
        let ctrl = Modifiers { ctrl: true, ..none };
        let shift = Modifiers {
            shift: true,
            ..none
        };
        let ctrl_shift = Modifiers {
            ctrl: true,
            shift: true,
            alt: false,
        };

        assert_eq!(
            resolve_shortcut(KeyCode::Char('C'), ctrl, false),
            Some(Action::CopyImage)
        );
        assert_eq!(
            resolve_shortcut(KeyCode::Char('V'), ctrl, false),
            Some(Action::PasteImage)
        );
        assert_eq!(
            resolve_shortcut(KeyCode::Char('C'), ctrl_shift, false),
            Some(Action::CopyFilePath)
        );
        assert_eq!(
            resolve_shortcut(KeyCode::Char('C'), shift, false),
            Some(Action::CopyCursorPixel)
        );
        assert_eq!(
            resolve_shortcut(KeyCode::Char('Z'), ctrl, false),
            Some(Action::Undo)
        );

        // B cycles backdrop when inspector is closed, isolates Blue when inspector is open
        assert_eq!(
            resolve_shortcut(KeyCode::Char('B'), none, false),
            Some(Action::CycleBackdrop)
        );
        assert_eq!(
            resolve_shortcut(KeyCode::Char('B'), none, true),
            Some(Action::ToggleChannel(ChannelMode::Blue))
        );
        assert_eq!(
            resolve_shortcut(KeyCode::Char('B'), shift, true),
            Some(Action::CycleBackdrop)
        );
    }
}
