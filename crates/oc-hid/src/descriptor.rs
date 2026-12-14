//! HID report descriptor blocks. The transport concatenates the blocks a target
//! profile needs into the Report Map (0x2A4B).
//!
//! Each block is a top-level Application collection with its own report ID, so
//! blocks can be combined freely (composite) or published alone (keyboard-only).

/// Report ID 1: keyboard. Input = 8 bytes (modifiers, reserved, 6 keys),
/// Output = 1 byte (LEDs: Num, Caps, Scroll, Compose, Kana).
pub const KEYBOARD: &[u8] = &[
    0x05, 0x01, //       Usage Page (Generic Desktop)
    0x09, 0x06, //       Usage (Keyboard)
    0xA1, 0x01, //       Collection (Application)
    0x85, 0x01, //         Report ID (1)
    0x05, 0x07, //         Usage Page (Keyboard/Keypad)
    0x19, 0xE0, //         Usage Minimum (Left Control)
    0x29, 0xE7, //         Usage Maximum (Right GUI)
    0x15, 0x00, //         Logical Minimum (0)
    0x25, 0x01, //         Logical Maximum (1)
    0x75, 0x01, //         Report Size (1)
    0x95, 0x08, //         Report Count (8)
    0x81, 0x02, //         Input (Data, Variable, Absolute)    ; modifier bits
    0x95, 0x01, //         Report Count (1)
    0x75, 0x08, //         Report Size (8)
    0x81, 0x01, //         Input (Constant)                    ; reserved byte
    0x05, 0x08, //         Usage Page (LEDs)
    0x19, 0x01, //         Usage Minimum (Num Lock)
    0x29, 0x05, //         Usage Maximum (Kana)
    0x95, 0x05, //         Report Count (5)
    0x75, 0x01, //         Report Size (1)
    0x91, 0x02, //         Output (Data, Variable, Absolute)   ; LED bits
    0x95, 0x01, //         Report Count (1)
    0x75, 0x03, //         Report Size (3)
    0x91, 0x01, //         Output (Constant)                   ; LED padding
    0x05, 0x07, //         Usage Page (Keyboard/Keypad)
    0x19, 0x00, //         Usage Minimum (0)
    0x29, 0xE7, //         Usage Maximum (0xE7)
    0x15, 0x00, //         Logical Minimum (0)
    0x26, 0xE7, 0x00, //   Logical Maximum (231)  ; 2-byte form: 0xE7 as 1 byte would be negative
    0x95, 0x06, //         Report Count (6)
    0x75, 0x08, //         Report Size (8)
    0x81, 0x00, //         Input (Data, Array, Absolute)       ; 6 key slots
    0xC0, //             End Collection
];

/// Report ID 2: relative mouse. Input = 7 bytes
/// (buttons[5] + pad[3], X i16, Y i16, Wheel i8, AC Pan i8).
pub const MOUSE: &[u8] = &[
    0x05, 0x01, //       Usage Page (Generic Desktop)
    0x09, 0x02, //       Usage (Mouse)
    0xA1, 0x01, //       Collection (Application)
    0x85, 0x02, //         Report ID (2)
    0x09, 0x01, //         Usage (Pointer)
    0xA1, 0x00, //         Collection (Physical)
    0x05, 0x09, //           Usage Page (Button)
    0x19, 0x01, //           Usage Minimum (1)
    0x29, 0x05, //           Usage Maximum (5)
    0x15, 0x00, //           Logical Minimum (0)
    0x25, 0x01, //           Logical Maximum (1)
    0x95, 0x05, //           Report Count (5)
    0x75, 0x01, //           Report Size (1)
    0x81, 0x02, //           Input (Data, Variable, Absolute)  ; buttons
    0x95, 0x01, //           Report Count (1)
    0x75, 0x03, //           Report Size (3)
    0x81, 0x01, //           Input (Constant)                  ; padding
    0x05, 0x01, //           Usage Page (Generic Desktop)
    0x09, 0x30, //           Usage (X)
    0x09, 0x31, //           Usage (Y)
    0x16, 0x01, 0x80, //     Logical Minimum (-32767)
    0x26, 0xFF, 0x7F, //     Logical Maximum (32767)
    0x75, 0x10, //           Report Size (16)
    0x95, 0x02, //           Report Count (2)
    0x81, 0x06, //           Input (Data, Variable, Relative)  ; X, Y
    0x09, 0x38, //           Usage (Wheel)
    0x15, 0x81, //           Logical Minimum (-127)
    0x25, 0x7F, //           Logical Maximum (127)
    0x75, 0x08, //           Report Size (8)
    0x95, 0x01, //           Report Count (1)
    0x81, 0x06, //           Input (Data, Variable, Relative)  ; wheel
    0x05, 0x0C, //           Usage Page (Consumer)
    0x0A, 0x38, 0x02, //     Usage (AC Pan)
    0x15, 0x81, //           Logical Minimum (-127)
    0x25, 0x7F, //           Logical Maximum (127)
    0x75, 0x08, //           Report Size (8)
    0x95, 0x01, //           Report Count (1)
    0x81, 0x06, //           Input (Data, Variable, Relative)  ; horizontal pan
    0xC0, //               End Collection
    0xC0, //             End Collection
];

/// Report ID 4: absolute pointer. Input = 5 bytes (buttons[3] + pad[5], X u16, Y u16),
/// X/Y in 0..=32767 spanning the whole target screen. iOS maps this straight to the
/// screen (so the remote cursor position is known exactly) but ignores its buttons,
/// so clicks still go through the relative mouse (ID 2).
pub const ABS_POINTER: &[u8] = &[
    0x05, 0x01, //       Usage Page (Generic Desktop)
    0x09, 0x02, //       Usage (Mouse)
    0xA1, 0x01, //       Collection (Application)
    0x85, 0x04, //         Report ID (4)
    0x09, 0x01, //         Usage (Pointer)
    0xA1, 0x00, //         Collection (Physical)
    0x05, 0x09, //           Usage Page (Button)
    0x19, 0x01, //           Usage Minimum (1)
    0x29, 0x03, //           Usage Maximum (3)
    0x15, 0x00, //           Logical Minimum (0)
    0x25, 0x01, //           Logical Maximum (1)
    0x95, 0x03, //           Report Count (3)
    0x75, 0x01, //           Report Size (1)
    0x81, 0x02, //           Input (Data, Variable, Absolute)  ; buttons
    0x95, 0x01, //           Report Count (1)
    0x75, 0x05, //           Report Size (5)
    0x81, 0x01, //           Input (Constant)                  ; padding
    0x05, 0x01, //           Usage Page (Generic Desktop)
    0x09, 0x30, //           Usage (X)
    0x09, 0x31, //           Usage (Y)
    0x15, 0x00, //           Logical Minimum (0)
    0x26, 0xFF, 0x7F, //     Logical Maximum (32767)
    0x75, 0x10, //           Report Size (16)
    0x95, 0x02, //           Report Count (2)
    0x81, 0x02, //           Input (Data, Variable, Absolute)  ; X, Y
    0xC0, //               End Collection
    0xC0, //             End Collection
];

/// Report ID 2, compact form used next to the absolute pointer on iOS: the classic
/// 4-byte mouse (3 buttons, 8-bit X/Y/wheel). This mirrors the layout that two
/// independent Mac→iPhone projects verified; iOS honours clicks from it.
pub const MOUSE_COMPACT: &[u8] = &[
    0x05, 0x01, //       Usage Page (Generic Desktop)
    0x09, 0x02, //       Usage (Mouse)
    0xA1, 0x01, //       Collection (Application)
    0x85, 0x02, //         Report ID (2)
    0x09, 0x01, //         Usage (Pointer)
    0xA1, 0x00, //         Collection (Physical)
    0x05, 0x09, //           Usage Page (Button)
    0x19, 0x01, //           Usage Minimum (1)
    0x29, 0x03, //           Usage Maximum (3)
    0x15, 0x00, //           Logical Minimum (0)
    0x25, 0x01, //           Logical Maximum (1)
    0x95, 0x03, //           Report Count (3)
    0x75, 0x01, //           Report Size (1)
    0x81, 0x02, //           Input (Data, Variable, Absolute)  ; buttons
    0x95, 0x01, //           Report Count (1)
    0x75, 0x05, //           Report Size (5)
    0x81, 0x01, //           Input (Constant)                  ; padding
    0x05, 0x01, //           Usage Page (Generic Desktop)
    0x09, 0x30, //           Usage (X)
    0x09, 0x31, //           Usage (Y)
    0x09, 0x38, //           Usage (Wheel)
    0x15, 0x81, //           Logical Minimum (-127)
    0x25, 0x7F, //           Logical Maximum (127)
    0x75, 0x08, //           Report Size (8)
    0x95, 0x03, //           Report Count (3)
    0x81, 0x06, //           Input (Data, Variable, Relative)  ; X, Y, wheel
    0xC0, //               End Collection
    0xC0, //             End Collection
];

/// Report ID 3: consumer control. Input = 2 bytes (one 16-bit usage).
pub const CONSUMER: &[u8] = &[
    0x05, 0x0C, //       Usage Page (Consumer)
    0x09, 0x01, //       Usage (Consumer Control)
    0xA1, 0x01, //       Collection (Application)
    0x85, 0x03, //         Report ID (3)
    0x15, 0x00, //         Logical Minimum (0)
    0x26, 0xFF, 0x03, //   Logical Maximum (0x3FF)
    0x19, 0x00, //         Usage Minimum (0)
    0x2A, 0xFF, 0x03, //   Usage Maximum (0x3FF)
    0x75, 0x10, //         Report Size (16)
    0x95, 0x01, //         Report Count (1)
    0x81, 0x00, //         Input (Data, Array, Absolute)
    0xC0, //             End Collection
];

/// Which report blocks to publish. Spike variable: iPhone reportedly treats a
/// composite keyboard+pointer differently from a pure keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Topology {
    /// Keyboard + relative mouse + consumer in one report map.
    Composite,
    /// iOS/iPadOS layout: keyboard, absolute pointer, compact relative mouse, consumer.
    /// Collection order matters on iOS (absolute before relative); clicks go through
    /// the relative mouse, position through the absolute pointer.
    CompositeAbsolute,
    /// Keyboard + consumer only (no pointer).
    KeyboardOnly,
}

impl Topology {
    pub fn blocks(self) -> &'static [&'static [u8]] {
        match self {
            Topology::Composite => &[KEYBOARD, MOUSE, CONSUMER],
            Topology::CompositeAbsolute => &[KEYBOARD, ABS_POINTER, MOUSE_COMPACT, CONSUMER],
            Topology::KeyboardOnly => &[KEYBOARD, CONSUMER],
        }
    }

    pub fn has_mouse(self) -> bool {
        matches!(self, Topology::Composite | Topology::CompositeAbsolute)
    }

    pub fn has_absolute(self) -> bool {
        matches!(self, Topology::CompositeAbsolute)
    }

    /// The relative mouse uses the 4-byte compact report (8-bit axes, 3 buttons).
    pub fn compact_mouse(self) -> bool {
        matches!(self, Topology::CompositeAbsolute)
    }

    /// Largest relative delta one mouse report can carry in this topology.
    pub fn relative_max(self) -> i32 {
        if self.compact_mouse() { 127 } else { 32767 }
    }

    /// Write the concatenated report map into `out`; returns bytes written.
    pub fn write_report_map(self, out: &mut [u8]) -> usize {
        let mut n = 0;
        for b in self.blocks() {
            out[n..n + b.len()].copy_from_slice(b);
            n += b.len();
        }
        n
    }
}

/// HID Information (0x2A4A): bcdHID 1.11, country 0, flags = RemoteWake | NormallyConnectable.
pub const HID_INFORMATION: [u8; 4] = [0x11, 0x01, 0x00, 0x03];

/// PnP ID (0x2A50): vendor ID source 0x02 (USB-IF), VID 0x1209 (pid.codes, open
/// source), PID 0x0001 (pid.codes test PID), version 0x0001.
pub const PNP_ID: [u8; 7] = [0x02, 0x09, 0x12, 0x01, 0x00, 0x01, 0x00];

/// Largest report map we produce, for fixed buffers.
pub const MAX_REPORT_MAP: usize = 256;
