//! Input straight from evdev.
//!
//! No libinput, no udev: we open `/dev/input/event*` ourselves, keep only
//! devices that report keyboard, remote or gamepad controls, map keys
//! through policy and generate key repeat ourselves at the rate the design
//! system specifies (the kernel's autorepeat events are ignored).

mod evdev;
mod repeat;

pub use evdev::{key_name, EvdevReader};
pub use repeat::Repeater;

use matte_ipc::Action;
use matte_policy::{Keymap, TextMap};

/// One logical input event delivered to the UI. A key can be a remote
/// action, type a character, or both (Space is play/pause and a space);
/// which one counts depends on what's on screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct InputEvent {
    pub action: Option<Action>,
    /// Physical keyboard key, translated with the layout selected by the shell.
    pub keyboard: Option<KeyboardKey>,
    /// What the key types into a text field in the selected layout.
    pub text: Option<char>,
    /// Backspace: erases in a text field (it is also Back elsewhere).
    pub erase: bool,
    /// Enter on a keyboard: confirms text typed into a text field (after
    /// arrow keys it is OK, which presses the focused on-screen key).
    pub submit: bool,
    /// `true` for synthesized repeats while a key is held.
    pub repeat: bool,
    /// The key that gave `action` went up (nothing else is set but
    /// `action`). Only OK's and Home's releases are reported: the shell
    /// tells a press from a hold with them (decisions 0023, 0025).
    pub release: bool,
}

/// The role of one evdev node, even when a physical device has several.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceKind {
    Keyboard,
    Gamepad,
    Remote,
}

/// How an input device is attached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bus {
    Usb,
    Bluetooth,
    /// Built into the box (PS/2, a laptop's keyboard, platform buttons).
    BuiltIn,
    /// Made by software (uinput, a test).
    Virtual,
    Other,
}

impl Bus {
    /// From `struct input_id`'s bustype (linux/input.h).
    pub fn from_bustype(bustype: u16) -> Self {
        match bustype {
            0x03 => Bus::Usb,
            0x05 => Bus::Bluetooth,
            0x06 => Bus::Virtual,
            0x10 | 0x11 | 0x18 | 0x19 | 0x1C => Bus::BuiltIn, // ISA, i8042, I2C, host, SPI
            _ => Bus::Other,
        }
    }
}

/// A remote, keyboard or game controller the shell reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputDevice {
    /// Who it is, the same across ports, reconnections and reboots:
    /// "<bus>:<vendor>:<product>:<name>" (vendor and product in hex), the
    /// key of its settings (its keyboard layout).
    pub key: String,
    /// This reader's number for it while it stays connected: the `device`
    /// of its `KeyboardKey`s.
    pub id: u64,
    pub name: String,
    pub kind: DeviceKind,
    pub bus: Bus,
}

/// A key press with the modifiers held on its keyboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyboardKey {
    /// The `InputDevice::id` of the keyboard it was typed on.
    pub device: u64,
    name: &'static str,
    shift: bool,
    alt_gr: bool,
    ctrl: bool,
    caps_lock: bool,
}

impl InputEvent {
    /// The keyboard the key was typed on (its `InputDevice::id`), if it is
    /// a keyboard key.
    pub fn keyboard_device(&self) -> Option<u64> {
        self.keyboard.map(|k| k.device)
    }

    /// Apply the chosen keyboard layout. Dedicated buttons already carry
    /// an action; the unshifted letter gives the shortcut on other keys.
    pub fn translate_keyboard(&mut self, layout: &TextMap, shortcuts: &Keymap) {
        let Some(key) = self.keyboard.take() else {
            return;
        };
        if key.ctrl && !key.alt_gr {
            return;
        }
        let plain = layout.lookup(key.name, false);
        if self.action.is_none() && !key.alt_gr {
            self.action = plain.and_then(|ch| keyboard_shortcut(ch, shortcuts));
        }
        let caps = key.caps_lock && !key.alt_gr && plain.is_some_and(char::is_lowercase);
        let shifted = layout.lookup(key.name, true);
        if caps && !key.shift && shifted.is_some_and(|ch| ch.is_ascii_digit()) {
            // French accented number keys keep their digit on Shift.
            self.text = plain.and_then(|ch| ch.to_uppercase().next());
        } else {
            let swap_case = caps && shifted.is_some_and(char::is_uppercase);
            self.text = layout.character(key.name, key.shift ^ swap_case, key.alt_gr);
        }
    }
}

/// The same letter shortcuts apply to the device and the desktop window.
pub fn keyboard_shortcut(ch: char, shortcuts: &Keymap) -> Option<Action> {
    shortcuts.lookup(ch.encode_utf8(&mut [0; 4]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn keyboard_layout_translates_text_and_letter_shortcuts() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../policy/keymaps");
        let shortcuts = Keymap::load_from(&dir.join("keyboard.toml")).unwrap();
        let us = TextMap::load_from(&dir.join("text.toml")).unwrap();
        let fr = TextMap::load_from(&dir.join("text-fr.toml")).unwrap();
        let de = TextMap::load_from(&dir.join("text-de.toml")).unwrap();
        let translate = |layout: &TextMap, name, shift, alt_gr, caps_lock| {
            let mut event = InputEvent {
                keyboard: Some(KeyboardKey {
                    device: 0,
                    name,
                    shift,
                    alt_gr,
                    ctrl: false,
                    caps_lock,
                }),
                ..Default::default()
            };
            event.translate_keyboard(layout, &shortcuts);
            (event.text, event.action)
        };
        assert_eq!(
            translate(&us, "KEY_102ND", false, false, false),
            (Some('<'), None)
        );
        assert_eq!(
            translate(&us, "KEY_M", false, false, false),
            (Some('m'), Some(Action::Menu))
        );
        assert_eq!(
            translate(&fr, "KEY_M", false, false, false),
            (Some(','), None)
        );
        assert_eq!(
            translate(&fr, "KEY_SEMICOLON", true, false, false),
            (Some('M'), Some(Action::Menu))
        );
        assert_eq!(
            translate(&fr, "KEY_Q", false, false, true),
            (Some('A'), None)
        );
        assert_eq!(
            translate(&fr, "KEY_2", false, false, false),
            (Some('é'), None)
        );
        assert_eq!(
            translate(&fr, "KEY_2", false, false, true),
            (Some('É'), None)
        );
        assert_eq!(
            translate(&fr, "KEY_2", true, false, true),
            (Some('2'), None)
        );
        assert_eq!(
            translate(&fr, "KEY_2", true, false, false),
            (Some('2'), None)
        );
        assert_eq!(
            translate(&fr, "KEY_0", false, true, false),
            (Some('@'), None)
        );
        assert_eq!(
            translate(&fr, "KEY_0", true, true, false),
            (Some('°'), None)
        );
        assert_eq!(
            translate(&de, "KEY_Y", true, false, true),
            (Some('z'), None)
        );
        assert_eq!(
            translate(&de, "KEY_Q", false, true, false),
            (Some('@'), None)
        );
    }
    #[test]
    fn ctrl_blocks_text_and_shortcuts_and_alt_gr_takes_priority() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../policy/keymaps");
        let fr = TextMap::load_from(&dir.join("text-fr.toml")).unwrap();
        let shortcuts = Keymap::load_from(&dir.join("keyboard.toml")).unwrap();
        let translate = |name, alt_gr| {
            let mut ev = InputEvent {
                keyboard: Some(KeyboardKey {
                    device: 0,
                    name,
                    shift: false,
                    alt_gr,
                    ctrl: true,
                    caps_lock: false,
                }),
                ..Default::default()
            };
            ev.translate_keyboard(&fr, &shortcuts);
            (ev.text, ev.action)
        };
        assert_eq!(translate("KEY_H", false), (None, None));
        assert_eq!(translate("KEY_E", true), (Some('€'), None));
    }
}
