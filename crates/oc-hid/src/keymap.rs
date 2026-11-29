//! Physical key-position tables → HID Keyboard page (0x07) usages.
//!
//! We map *positions*, never characters: the target's own keyboard-layout
//! setting decides what each key produces. This is what makes AZERTY, QWERTZ,
//! Dvorak etc. work without per-layout tables.

/// macOS virtual keycodes (`kVK_*`, which are positional) → HID usage.
/// Returns `None` for keys with no HID equivalent (Fn) or media keys, which
/// arrive as system-defined events instead.
pub fn macos_keycode_to_usage(code: u16) -> Option<u8> {
    let u = match code {
        0x00 => 0x04, // A
        0x01 => 0x16, // S
        0x02 => 0x07, // D
        0x03 => 0x09, // F
        0x04 => 0x0B, // H
        0x05 => 0x0A, // G
        0x06 => 0x1D, // Z
        0x07 => 0x1B, // X
        0x08 => 0x06, // C
        0x09 => 0x19, // V
        0x0A => 0x64, // ISO section (Non-US \ |)
        0x0B => 0x05, // B
        0x0C => 0x14, // Q
        0x0D => 0x1A, // W
        0x0E => 0x08, // E
        0x0F => 0x15, // R
        0x10 => 0x1C, // Y
        0x11 => 0x17, // T
        0x12 => 0x1E, // 1
        0x13 => 0x1F, // 2
        0x14 => 0x20, // 3
        0x15 => 0x21, // 4
        0x16 => 0x23, // 6
        0x17 => 0x22, // 5
        0x18 => 0x2E, // =
        0x19 => 0x26, // 9
        0x1A => 0x24, // 7
        0x1B => 0x2D, // -
        0x1C => 0x25, // 8
        0x1D => 0x27, // 0
        0x1E => 0x30, // ]
        0x1F => 0x12, // O
        0x20 => 0x18, // U
        0x21 => 0x2F, // [
        0x22 => 0x0C, // I
        0x23 => 0x13, // P
        0x24 => 0x28, // Return
        0x25 => 0x0F, // L
        0x26 => 0x0D, // J
        0x27 => 0x34, // '
        0x28 => 0x0E, // K
        0x29 => 0x33, // ;
        0x2A => 0x31, // backslash
        0x2B => 0x36, // ,
        0x2C => 0x38, // /
        0x2D => 0x11, // N
        0x2E => 0x10, // M
        0x2F => 0x37, // .
        0x30 => 0x2B, // Tab
        0x31 => 0x2C, // Space
        0x32 => 0x35, // `
        0x33 => 0x2A, // Delete (Backspace)
        0x35 => 0x29, // Escape
        0x36 => 0xE7, // Right Command
        0x37 => 0xE3, // Left Command
        0x38 => 0xE1, // Left Shift
        0x39 => 0x39, // Caps Lock
        0x3A => 0xE2, // Left Option
        0x3B => 0xE0, // Left Control
        0x3C => 0xE5, // Right Shift
        0x3D => 0xE6, // Right Option
        0x3E => 0xE4, // Right Control
        0x40 => 0x6C, // F17
        0x41 => 0x63, // Keypad .
        0x43 => 0x55, // Keypad *
        0x45 => 0x57, // Keypad +
        0x47 => 0x53, // Keypad Clear → Num Lock
        0x4B => 0x54, // Keypad /
        0x4C => 0x58, // Keypad Enter
        0x4E => 0x56, // Keypad -
        0x4F => 0x6D, // F18
        0x50 => 0x6E, // F19
        0x51 => 0x67, // Keypad =
        0x52 => 0x62, // Keypad 0
        0x53 => 0x59, // Keypad 1
        0x54 => 0x5A, // Keypad 2
        0x55 => 0x5B, // Keypad 3
        0x56 => 0x5C, // Keypad 4
        0x57 => 0x5D, // Keypad 5
        0x58 => 0x5E, // Keypad 6
        0x59 => 0x5F, // Keypad 7
        0x5A => 0x6F, // F20
        0x5B => 0x60, // Keypad 8
        0x5C => 0x61, // Keypad 9
        0x5D => 0x89, // JIS Yen (International3)
        0x5E => 0x87, // JIS Underscore (International1)
        0x5F => 0x85, // JIS Keypad comma
        0x60 => 0x3E, // F5
        0x61 => 0x3F, // F6
        0x62 => 0x40, // F7
        0x63 => 0x3C, // F3
        0x64 => 0x41, // F8
        0x65 => 0x42, // F9
        0x66 => 0x91, // JIS Eisu (LANG2)
        0x67 => 0x44, // F11
        0x68 => 0x90, // JIS Kana (LANG1)
        0x69 => 0x68, // F13
        0x6A => 0x6B, // F16
        0x6B => 0x69, // F14
        0x6D => 0x43, // F10
        0x6E => 0x65, // Context menu (Application)
        0x6F => 0x45, // F12
        0x71 => 0x6A, // F15
        0x72 => 0x49, // Help → Insert
        0x73 => 0x4A, // Home
        0x74 => 0x4B, // Page Up
        0x75 => 0x4C, // Forward Delete
        0x76 => 0x3D, // F4
        0x77 => 0x4D, // End
        0x78 => 0x3B, // F2
        0x79 => 0x4E, // Page Down
        0x7A => 0x3A, // F1
        0x7B => 0x50, // Left Arrow
        0x7C => 0x4F, // Right Arrow
        0x7D => 0x51, // Down Arrow
        0x7E => 0x52, // Up Arrow
        _ => return None,
    };
    Some(u)
}

/// US-layout ASCII → (usage, needs_shift). Used only for scripted demo/paste
/// text where the *target* layout is assumed to be US.
pub fn us_ascii_to_usage(c: char) -> Option<(u8, bool)> {
    let r = match c {
        'a'..='z' => (0x04 + (c as u8 - b'a'), false),
        'A'..='Z' => (0x04 + (c as u8 - b'A'), true),
        '1'..='9' => (0x1E + (c as u8 - b'1'), false),
        '0' => (0x27, false),
        '\n' => (0x28, false),
        '\t' => (0x2B, false),
        ' ' => (0x2C, false),
        '-' => (0x2D, false),
        '_' => (0x2D, true),
        '=' => (0x2E, false),
        '+' => (0x2E, true),
        '[' => (0x2F, false),
        '{' => (0x2F, true),
        ']' => (0x30, false),
        '}' => (0x30, true),
        '\\' => (0x31, false),
        '|' => (0x31, true),
        ';' => (0x33, false),
        ':' => (0x33, true),
        '\'' => (0x34, false),
        '"' => (0x34, true),
        '`' => (0x35, false),
        '~' => (0x35, true),
        ',' => (0x36, false),
        '<' => (0x36, true),
        '.' => (0x37, false),
        '>' => (0x37, true),
        '/' => (0x38, false),
        '?' => (0x38, true),
        '!' => (0x1E, true),
        '@' => (0x1F, true),
        '#' => (0x20, true),
        '$' => (0x21, true),
        '%' => (0x22, true),
        '^' => (0x23, true),
        '&' => (0x24, true),
        '*' => (0x25, true),
        '(' => (0x26, true),
        ')' => (0x27, true),
        _ => return None,
    };
    Some(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_map_positionally() {
        assert_eq!(macos_keycode_to_usage(0x00), Some(0x04)); // A
        assert_eq!(macos_keycode_to_usage(0x06), Some(0x1D)); // Z (Y on QWERTZ targets)
        assert_eq!(macos_keycode_to_usage(0x3F), None); // Fn has no HID usage
    }

    #[test]
    fn mapping_is_injective() {
        let mut seen = [false; 256];
        for code in 0u16..0x80 {
            if let Some(u) = macos_keycode_to_usage(code) {
                assert!(!seen[u as usize], "usage {u:#x} mapped twice");
                seen[u as usize] = true;
            }
        }
    }

    #[test]
    fn ascii_hello() {
        let got: [(u8, bool); 5] = [
            us_ascii_to_usage('h').unwrap(),
            us_ascii_to_usage('e').unwrap(),
            us_ascii_to_usage('l').unwrap(),
            us_ascii_to_usage('l').unwrap(),
            us_ascii_to_usage('o').unwrap(),
        ];
        assert_eq!(got, [(0x0B, false), (0x08, false), (0x0F, false), (0x0F, false), (0x12, false)]);
        assert_eq!(us_ascii_to_usage('!'), Some((0x1E, true)));
    }
}
