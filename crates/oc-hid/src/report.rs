//! Report structs and their wire encoding (payload only, no report ID byte).

use crate::usage::key;

/// Report IDs used in the report map. Must match `descriptor.rs`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ReportId {
    Keyboard = 1,
    Mouse = 2,
    Consumer = 3,
    Absolute = 4,
}

pub const KEYBOARD_LEN: usize = 8;
pub const MOUSE_LEN: usize = 7;
pub const MOUSE_COMPACT_LEN: usize = 4;
pub const CONSUMER_LEN: usize = 2;
pub const ABSOLUTE_LEN: usize = 5;

/// Full-scale value of the absolute pointer axes.
pub const ABS_MAX: u16 = 32767;

/// Boot-compatible 6-key-rollover keyboard input report.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeyboardReport {
    pub modifiers: u8,
    pub keys: [u8; 6],
}

impl KeyboardReport {
    pub const EMPTY: Self = Self { modifiers: 0, keys: [0; 6] };

    pub fn to_bytes(&self) -> [u8; KEYBOARD_LEN] {
        let k = self.keys;
        [self.modifiers, 0, k[0], k[1], k[2], k[3], k[4], k[5]]
    }

    pub fn is_empty(&self) -> bool {
        self.modifiers == 0 && self.keys.iter().all(|&k| k == 0)
    }

    /// Build a report from held usages, modifiers folded into the bitmask.
    /// Non-modifier keys beyond six are dropped (the caller keeps press order).
    pub fn from_held(held: impl IntoIterator<Item = u8>) -> Self {
        let mut r = Self::EMPTY;
        let mut n = 0;
        for u in held {
            if key::is_modifier(u) {
                r.modifiers |= key::modifier_bit(u);
            } else if u != 0 && n < 6 && !r.keys[..n].contains(&u) {
                r.keys[n] = u;
                n += 1;
            }
        }
        r
    }
}

/// Relative mouse: 5 buttons, 16-bit X/Y, vertical wheel, horizontal pan.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MouseReport {
    pub buttons: u8,
    pub x: i16,
    pub y: i16,
    pub wheel: i8,
    pub pan: i8,
}

impl MouseReport {
    pub fn to_bytes(&self) -> [u8; MOUSE_LEN] {
        let x = self.x.to_le_bytes();
        let y = self.y.to_le_bytes();
        [self.buttons & 0x1F, x[0], x[1], y[0], y[1], self.wheel as u8, self.pan as u8]
    }

    /// 4-byte compact form (3 buttons, 8-bit X/Y/wheel). Axes saturate to ±127;
    /// the scheduler already splits larger motion across reports.
    pub fn to_compact_bytes(&self) -> [u8; MOUSE_COMPACT_LEN] {
        let c = |v: i16| v.clamp(-127, 127) as i8 as u8;
        [self.buttons & 0x07, c(self.x), c(self.y), self.wheel.max(-127) as u8]
    }
}

/// Consumer control: one 16-bit usage (0 = released).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ConsumerReport {
    pub usage: u16,
}

impl ConsumerReport {
    pub fn to_bytes(&self) -> [u8; CONSUMER_LEN] {
        self.usage.to_le_bytes()
    }
}

/// Absolute pointer: X/Y in 0..=ABS_MAX across the target screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AbsoluteReport {
    pub buttons: u8,
    pub x: u16,
    pub y: u16,
}

impl AbsoluteReport {
    pub fn to_bytes(&self) -> [u8; ABSOLUTE_LEN] {
        let x = self.x.min(ABS_MAX).to_le_bytes();
        let y = self.y.min(ABS_MAX).to_le_bytes();
        [self.buttons & 0x07, x[0], x[1], y[0], y[1]]
    }
}

/// Any report the transport can send.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Report {
    Keyboard(KeyboardReport),
    Mouse(MouseReport),
    Consumer(ConsumerReport),
    Absolute(AbsoluteReport),
}

impl Report {
    pub fn id(&self) -> ReportId {
        match self {
            Report::Keyboard(_) => ReportId::Keyboard,
            Report::Mouse(_) => ReportId::Mouse,
            Report::Consumer(_) => ReportId::Consumer,
            Report::Absolute(_) => ReportId::Absolute,
        }
    }

    /// Encode for a given topology (the relative mouse is compact in the iOS layout).
    pub fn encode_for<'a>(&self, topology: crate::descriptor::Topology, buf: &'a mut [u8; 8]) -> &'a [u8] {
        if let (Report::Mouse(r), true) = (self, topology.compact_mouse()) {
            buf[..MOUSE_COMPACT_LEN].copy_from_slice(&r.to_compact_bytes());
            return &buf[..MOUSE_COMPACT_LEN];
        }
        self.encode(buf)
    }

    /// Encode into `buf`, returning the used slice.
    pub fn encode<'a>(&self, buf: &'a mut [u8; 8]) -> &'a [u8] {
        match self {
            Report::Keyboard(r) => {
                buf[..KEYBOARD_LEN].copy_from_slice(&r.to_bytes());
                &buf[..KEYBOARD_LEN]
            }
            Report::Mouse(r) => {
                buf[..MOUSE_LEN].copy_from_slice(&r.to_bytes());
                &buf[..MOUSE_LEN]
            }
            Report::Consumer(r) => {
                buf[..CONSUMER_LEN].copy_from_slice(&r.to_bytes());
                &buf[..CONSUMER_LEN]
            }
            Report::Absolute(r) => {
                buf[..ABSOLUTE_LEN].copy_from_slice(&r.to_bytes());
                &buf[..ABSOLUTE_LEN]
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyboard_golden_bytes() {
        let r = KeyboardReport::from_held([key::LEFT_SHIFT, key::A, 0x05]);
        assert_eq!(r.to_bytes(), [0x02, 0x00, 0x04, 0x05, 0, 0, 0, 0]);
        assert_eq!(KeyboardReport::EMPTY.to_bytes(), [0; 8]);
    }

    #[test]
    fn keyboard_drops_seventh_key_and_duplicates() {
        let r = KeyboardReport::from_held([4, 5, 6, 7, 8, 9, 10, 4]);
        assert_eq!(r.keys, [4, 5, 6, 7, 8, 9]);
        let d = KeyboardReport::from_held([4, 4]);
        assert_eq!(d.keys, [4, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn mouse_golden_bytes() {
        let r = MouseReport { buttons: 0b101, x: -2, y: 300, wheel: -1, pan: 1 };
        assert_eq!(r.to_bytes(), [0x05, 0xFE, 0xFF, 0x2C, 0x01, 0xFF, 0x01]);
    }

    #[test]
    fn compact_mouse_golden_bytes() {
        let r = MouseReport { buttons: 0b1_1101, x: -300, y: 5, wheel: -128, pan: 9 };
        assert_eq!(r.to_compact_bytes(), [0b101, 0x81, 0x05, 0x81]);
        let mut buf = [0u8; 8];
        let b = Report::Mouse(r).encode_for(crate::descriptor::Topology::CompositeAbsolute, &mut buf);
        assert_eq!(b.len(), MOUSE_COMPACT_LEN);
        let b = Report::Mouse(r).encode_for(crate::descriptor::Topology::Composite, &mut buf);
        assert_eq!(b.len(), MOUSE_LEN);
    }

    #[test]
    fn absolute_golden_bytes_and_clamp() {
        let r = AbsoluteReport { buttons: 0xFF, x: 16384, y: 40000 };
        assert_eq!(r.to_bytes(), [0x07, 0x00, 0x40, 0xFF, 0x7F]);
    }

    #[test]
    fn consumer_golden_bytes() {
        let r = ConsumerReport { usage: 0x0224 };
        assert_eq!(r.to_bytes(), [0x24, 0x02]);
    }

    #[test]
    fn hid_information_and_report_maps_are_valid() {
        use crate::descriptor::{Topology, HID_INFORMATION, MAX_REPORT_MAP, PNP_ID};
        // bcdHID 1.11, country 0, RemoteWake (0x01) + NormallyConnectable (0x02).
        assert_eq!(HID_INFORMATION, [0x11, 0x01, 0x00, 0x03]);
        assert_eq!(PNP_ID.len(), 7);
        for topo in [Topology::Composite, Topology::CompositeAbsolute, Topology::KeyboardOnly] {
            let mut buf = [0u8; MAX_REPORT_MAP];
            let len = topo.write_report_map(&mut buf);
            assert!(len > 10 && len <= MAX_REPORT_MAP);
        }
        assert!(Topology::CompositeAbsolute.has_absolute());
        assert!(!Topology::Composite.has_absolute());
        assert!(!Topology::KeyboardOnly.has_mouse());
    }
}
