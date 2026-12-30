//! Win32 input translation (`vitro_win32::WindowEvent`) into `AppController` updates and actions.

use vitro_win32::{Modifiers as WinModifiers, VirtualKey};

use crate::shortcuts::{resolve_shortcut, Action, KeyCode, Modifiers};

/// Converts `vitro_win32::Modifiers` into `shortcuts::Modifiers`.
#[inline]
pub fn map_modifiers(m: WinModifiers) -> Modifiers {
    Modifiers {
        ctrl: m.ctrl,
        shift: m.shift,
        alt: m.alt,
    }
}

/// Converts `vitro_win32::VirtualKey` into `shortcuts::KeyCode`.
#[inline]
pub fn map_virtual_key(vk: VirtualKey) -> Option<KeyCode> {
    match vk {
        VirtualKey::Left => Some(KeyCode::Left),
        VirtualKey::Right => Some(KeyCode::Right),
        VirtualKey::Up => Some(KeyCode::Up),
        VirtualKey::Down => Some(KeyCode::Down),
        VirtualKey::Home => Some(KeyCode::Home),
        VirtualKey::End => Some(KeyCode::End),
        VirtualKey::Space => Some(KeyCode::Space),
        VirtualKey::Escape => Some(KeyCode::Escape),
        VirtualKey::Tab => Some(KeyCode::Tab),
        VirtualKey::Delete => Some(KeyCode::Delete),
        VirtualKey::Backspace => Some(KeyCode::Backspace),
        VirtualKey::F1 => Some(KeyCode::F1),
        VirtualKey::F11 => Some(KeyCode::F11),
        VirtualKey::Plus => Some(KeyCode::Char('+')),
        VirtualKey::Minus => Some(KeyCode::Char('-')),
        VirtualKey::LeftBracket => Some(KeyCode::Char('[')),
        VirtualKey::RightBracket => Some(KeyCode::Char(']')),
        VirtualKey::Comma => Some(KeyCode::Char(',')),
        VirtualKey::Period => Some(KeyCode::Char('.')),
        VirtualKey::Slash => Some(KeyCode::Char('/')),
        VirtualKey::Digit(d) if d <= 9 => Some(KeyCode::Char((b'0' + d) as char)),
        VirtualKey::Letter(c) => Some(KeyCode::Char(c.to_ascii_uppercase())),
        _ => None,
    }
}

/// Resolves a Win32 key-down event into a semantic [`Action`].
pub fn action_from_win32_key(
    vk: VirtualKey,
    mods: WinModifiers,
    inspector_context_active: bool,
) -> Option<Action> {
    let key = map_virtual_key(vk)?;
    resolve_shortcut(key, map_modifiers(mods), inspector_context_active)
}

#[cfg(test)]
mod tests {
    use super::*;
    use vitro_core::ChannelMode;

    #[test]
    fn maps_win32_virtual_keys_to_actions() {
        let none = WinModifiers::default();
        let ctrl = WinModifiers { ctrl: true, ..none };
        assert_eq!(
            action_from_win32_key(VirtualKey::Digit(1), none, false),
            Some(Action::CullSlot(1))
        );
        assert_eq!(
            action_from_win32_key(VirtualKey::Letter('z'), ctrl, false),
            Some(Action::Undo)
        );
        assert_eq!(
            action_from_win32_key(VirtualKey::Letter('r'), none, false),
            Some(Action::ToggleChannel(ChannelMode::Red))
        );
        assert_eq!(
            action_from_win32_key(VirtualKey::LeftBracket, none, true),
            Some(Action::PrevMipLevel)
        );
    }
}
