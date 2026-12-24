//! Windows physical keys → HID Keyboard page (0x07) usages.
//!
//! Positions, never characters: the device's own keyboard layout decides what each
//! key types, exactly as on the Mac. A key is identified by its set-1 scan code and
//! the extended (E0) flag from the low-level keyboard hook.

use oc_hid::usage::consumer;

/// Scan code (+ extended flag) → HID usage. `None` for keys with no HID equivalent.
pub fn scan_code_to_usage(scan: u32, extended: bool) -> Option<u8> {
    let scan = scan as u8;
    let u = if extended {
        match scan {
            0x1C => 0x58, // Keypad Enter
            0x1D => 0xE4, // Right Ctrl
            0x35 => 0x54, // Keypad /
            0x37 => 0x46, // Print Screen
            0x38 => 0xE6, // Right Alt
            0x47 => 0x4A, // Home
            0x48 => 0x52, // Up
            0x49 => 0x4B, // Page Up
            0x4B => 0x50, // Left
            0x4D => 0x4F, // Right
            0x4F => 0x4D, // End
            0x50 => 0x51, // Down
            0x51 => 0x4E, // Page Down
            0x52 => 0x49, // Insert
            0x53 => 0x4C, // Delete
            0x5B => 0xE3, // Left Windows
            0x5C => 0xE7, // Right Windows
            0x5D => 0x65, // Menu (Application)
            _ => return None,
        }
    } else {
        match scan {
            0x01 => 0x29,                // Escape
            0x02..=0x0A => scan + 0x1C,  // 1..9
            0x0B => 0x27,                // 0
            0x0C => 0x2D,                // -
            0x0D => 0x2E,                // =
            0x0E => 0x2A,                // Backspace
            0x0F => 0x2B,                // Tab
            0x10 => 0x14,                // Q
            0x11 => 0x1A,                // W
            0x12 => 0x08,                // E
            0x13 => 0x15,                // R
            0x14 => 0x17,                // T
            0x15 => 0x1C,                // Y
            0x16 => 0x18,                // U
            0x17 => 0x0C,                // I
            0x18 => 0x12,                // O
            0x19 => 0x13,                // P
            0x1A => 0x2F,                // [
            0x1B => 0x30,                // ]
            0x1C => 0x28,                // Enter
            0x1D => 0xE0,                // Left Ctrl
            0x1E => 0x04,                // A
            0x1F => 0x16,                // S
            0x20 => 0x07,                // D
            0x21 => 0x09,                // F
            0x22 => 0x0A,                // G
            0x23 => 0x0B,                // H
            0x24 => 0x0D,                // J
            0x25 => 0x0E,                // K
            0x26 => 0x0F,                // L
            0x27 => 0x33,                // ;
            0x28 => 0x34,                // '
            0x29 => 0x35,                // `
            0x2A => 0xE1,                // Left Shift
            0x2B => 0x31,                // backslash
            0x2C => 0x1D,                // Z
            0x2D => 0x1B,                // X
            0x2E => 0x06,                // C
            0x2F => 0x19,                // V
            0x30 => 0x05,                // B
            0x31 => 0x11,                // N
            0x32 => 0x10,                // M
            0x33 => 0x36,                // ,
            0x34 => 0x37,                // .
            0x35 => 0x38,                // /
            0x36 => 0xE5,                // Right Shift
            0x37 => 0x55,                // Keypad *
            0x38 => 0xE2,                // Left Alt
            0x39 => 0x2C,                // Space
            0x3A => 0x39,                // Caps Lock
            0x3B..=0x44 => scan - 1,     // F1..F10
            0x45 => 0x53,                // Num Lock
            0x46 => 0x47,                // Scroll Lock
            0x47 => 0x5F,                // Keypad 7
            0x48 => 0x60,                // Keypad 8
            0x49 => 0x61,                // Keypad 9
            0x4A => 0x56,                // Keypad -
            0x4B => 0x5C,                // Keypad 4
            0x4C => 0x5D,                // Keypad 5
            0x4D => 0x5E,                // Keypad 6
            0x4E => 0x57,                // Keypad +
            0x4F => 0x59,                // Keypad 1
            0x50 => 0x5A,                // Keypad 2
            0x51 => 0x5B,                // Keypad 3
            0x52 => 0x62,                // Keypad 0
            0x53 => 0x63,                // Keypad .
            0x56 => 0x64,                // ISO key beside Left Shift
            0x57 => 0x44,                // F11
            0x58 => 0x45,                // F12
            0x64..=0x6E => scan - 0x64 + 0x68, // F13..F23
            0x71 | 0xF1 => 0x91,         // Hanja (LANG2)
            0x72 | 0xF2 => 0x90,         // Hangul (LANG1)
            0x70 => 0x88,                // Kana (International2)
            0x73 => 0x87,                // Ro (International1)
            0x79 => 0x8A,                // Henkan (International4)
            0x7B => 0x8B,                // Muhenkan (International5)
            0x7D => 0x89,                // Yen (International3)
            _ => return None,
        }
    };
    Some(u)
}

/// Media keys arrive as virtual keys (their scan codes vary by keyboard).
pub fn vk_to_consumer(vk: u32) -> Option<u16> {
    Some(match vk {
        0xAD => consumer::MUTE,
        0xAE => consumer::VOLUME_DOWN,
        0xAF => consumer::VOLUME_UP,
        0xB0 => consumer::SCAN_NEXT,
        0xB1 => consumer::SCAN_PREVIOUS,
        0xB3 => consumer::PLAY_PAUSE,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_and_modifiers_map_by_position() {
        assert_eq!(scan_code_to_usage(0x10, false), Some(0x14)); // Q (A on AZERTY targets)
        assert_eq!(scan_code_to_usage(0x2C, false), Some(0x1D)); // Z (Y on QWERTZ targets)
        assert_eq!(scan_code_to_usage(0x1D, false), Some(0xE0)); // Left Ctrl
        assert_eq!(scan_code_to_usage(0x1D, true), Some(0xE4)); // Right Ctrl
        assert_eq!(scan_code_to_usage(0x38, true), Some(0xE6)); // Right Alt
        assert_eq!(scan_code_to_usage(0x5B, true), Some(0xE3)); // Windows → GUI
    }

    #[test]
    fn keypad_and_navigation_differ_only_by_the_extended_flag() {
        assert_eq!(scan_code_to_usage(0x47, false), Some(0x5F)); // Keypad 7
        assert_eq!(scan_code_to_usage(0x47, true), Some(0x4A)); // Home
        assert_eq!(scan_code_to_usage(0x1C, false), Some(0x28)); // Enter
        assert_eq!(scan_code_to_usage(0x1C, true), Some(0x58)); // Keypad Enter
    }

    #[test]
    fn function_keys_and_digits() {
        assert_eq!(scan_code_to_usage(0x02, false), Some(0x1E)); // 1
        assert_eq!(scan_code_to_usage(0x0B, false), Some(0x27)); // 0
        assert_eq!(scan_code_to_usage(0x3B, false), Some(0x3A)); // F1
        assert_eq!(scan_code_to_usage(0x44, false), Some(0x43)); // F10
        assert_eq!(scan_code_to_usage(0x57, false), Some(0x44)); // F11
        assert_eq!(scan_code_to_usage(0x64, false), Some(0x68)); // F13
    }

    #[test]
    fn mapping_is_injective() {
        let mut seen = [false; 256];
        for ext in [false, true] {
            for s in 0..0x80u32 {
                if let Some(u) = scan_code_to_usage(s, ext) {
                    assert!(!seen[u as usize], "usage {u:#x} mapped twice");
                    seen[u as usize] = true;
                }
            }
        }
    }

    #[test]
    fn media_keys() {
        assert_eq!(vk_to_consumer(0xAF), Some(consumer::VOLUME_UP));
        assert_eq!(vk_to_consumer(0x41), None);
    }
}
