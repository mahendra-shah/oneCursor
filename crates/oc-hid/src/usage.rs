//! HID usage constants (USB HID Usage Tables 1.4).

/// Keyboard/Keypad page (0x07) usages used directly by the engine.
pub mod key {
    pub const A: u8 = 0x04;
    pub const V: u8 = 0x19;
    pub const W: u8 = 0x1A;
    pub const ENTER: u8 = 0x28;
    pub const ESCAPE: u8 = 0x29;
    pub const BACKSPACE: u8 = 0x2A;
    pub const TAB: u8 = 0x2B;
    pub const SPACE: u8 = 0x2C;
    pub const CAPS_LOCK: u8 = 0x39;

    pub const LEFT_CTRL: u8 = 0xE0;
    pub const LEFT_SHIFT: u8 = 0xE1;
    pub const LEFT_ALT: u8 = 0xE2;
    pub const LEFT_GUI: u8 = 0xE3;
    pub const RIGHT_CTRL: u8 = 0xE4;
    pub const RIGHT_SHIFT: u8 = 0xE5;
    pub const RIGHT_ALT: u8 = 0xE6;
    pub const RIGHT_GUI: u8 = 0xE7;

    /// Modifier usages occupy 0xE0..=0xE7 and map to bits 0..=7 of the modifier byte.
    #[inline]
    pub const fn is_modifier(usage: u8) -> bool {
        usage >= LEFT_CTRL && usage <= RIGHT_GUI
    }

    /// Bit in the keyboard report's modifier byte for a modifier usage.
    #[inline]
    pub const fn modifier_bit(usage: u8) -> u8 {
        1 << (usage - LEFT_CTRL)
    }
}

/// Consumer page (0x0C) usages.
pub mod consumer {
    pub const BRIGHTNESS_UP: u16 = 0x006F;
    pub const BRIGHTNESS_DOWN: u16 = 0x0070;
    pub const SCAN_NEXT: u16 = 0x00B5;
    pub const SCAN_PREVIOUS: u16 = 0x00B6;
    pub const PLAY_PAUSE: u16 = 0x00CD;
    pub const MUTE: u16 = 0x00E2;
    pub const VOLUME_UP: u16 = 0x00E9;
    pub const VOLUME_DOWN: u16 = 0x00EA;
    pub const AC_HOME: u16 = 0x0223;
    pub const AC_BACK: u16 = 0x0224;
}
