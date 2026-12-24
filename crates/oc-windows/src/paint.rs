//! The Instrument palette (design/instrument.html), shared by the window parts.
//!
//! Everything is drawn with these dark colours; the drawing layer (`gfx`) turns each
//! into its light or high-contrast counterpart with [`themed`], so the window parts
//! never need to know which theme is on.

use std::sync::atomic::{AtomicU8, Ordering};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Theme {
    Dark,
    Light,
    /// The user's Windows contrast theme: its own colours, whatever they are.
    Contrast,
}

static THEME: AtomicU8 = AtomicU8::new(0);

pub fn set_theme(t: Theme) {
    THEME.store(t as u8, Ordering::Relaxed);
}

pub fn theme() -> Theme {
    match THEME.load(Ordering::Relaxed) {
        1 => Theme::Light,
        2 => Theme::Contrast,
        _ => Theme::Dark,
    }
}

/// Light counterparts of the neutral greys (value of the dark one, light one).
const LIGHT_GREYS: [(u8, u8); 35] = [
    (0x11, 0xee), (0x12, 0xf2), (0x15, 0xf7), (0x16, 0xff), (0x17, 0xfc), (0x1a, 0xff), (0x1b, 0xfb), (0x1c, 0xf0), (0x1e, 0xdc),
    (0x1f, 0xec), (0x21, 0xf6), (0x22, 0xe8), (0x23, 0xdd), (0x24, 0xe2), (0x26, 0xdc), (0x2a, 0xd2), (0x2b, 0xe4), (0x2c, 0xd2),
    (0x33, 0xc8), (0x34, 0xb8), (0x3a, 0xbe), (0x3d, 0xae), (0x44, 0xa0), (0x55, 0x84), (0x5e, 0x90), (0x70, 0x80), (0x8a, 0x54), (0x8c, 0x56),
    (0x9a, 0x4e), (0xa4, 0x56), (0xb8, 0x48), (0xd9, 0xff), (0xe6, 0x18), (0xe8, 0x5a), (0xff, 0xff),
];

thread_local! {
    static AS_IS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Draw with exactly the colours given (a choice of colours must show them).
pub fn as_is(f: impl FnOnce()) {
    AS_IS.with(|r| r.set(true));
    f();
    AS_IS.with(|r| r.set(false));
}

/// Text on an amber button: dark in both themes.
pub const ON_AMBER: u32 = 0x131313;

/// Colour `c` in the current theme. `ink`: text, lines and outlines (they must stand
/// out from the surface) rather than filled shapes. `a`: its opacity.
pub fn themed(c: u32, ink: bool, a: f32) -> u32 {
    if AS_IS.with(|r| r.get()) {
        return c;
    }
    match theme() {
        Theme::Dark => c,
        Theme::Light => light(c, ink, a),
        Theme::Contrast => contrast(c, ink),
    }
}

fn light(c: u32, ink: bool, a: f32) -> u32 {
    match c {
        ON_AMBER | 0x11141b => c,
        // A white veil lightens a dark surface; on a light one it must darken.
        0xffffff if a < 0.2 => 0x000000,
        AMBER if ink => 0x7f4a00,
        0x57c785 => 0x116030,
        0xff6a4d => 0xa3240e,
        0x4fc3b4 => 0x0f7f71,
        0xff7a59 => 0xc8431f,
        0x7aa7ff => 0x2a63d4,
        0xc08cff => 0x7d3fd1,
        0xb4cf4f => 0x5f7a00,
        0xff8fc7 => 0xc22f82,
        0x5cc8f2 => 0x0b7cab,
        0xd3a878 => 0x8f5f27,
        0x9fb0c8 => 0x51657f,
        0x2e2614 => 0xffeec4,
        0x3a3a3f => 0x8b8b92,
        0x55555c => 0x75757c,
        _ => {
            let (r, g, b) = (c >> 16 & 0xff, c >> 8 & 0xff, c & 0xff);
            if r != g || g != b {
                return c;
            }
            let v = LIGHT_GREYS.iter().min_by_key(|(d, _)| (*d as i32 - r as i32).abs()).map_or(255 - r, |(_, l)| *l as u32);
            v << 16 | v << 8 | v
        }
    }
}

fn contrast(c: u32, ink: bool) -> u32 {
    use windows::Win32::Graphics::Gdi::{COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_WINDOW, COLOR_WINDOWTEXT, GetSysColor};
    let sys = |i| {
        let v = unsafe { GetSysColor(i) };
        (v & 0xff) << 16 | v & 0xff00 | v >> 16 & 0xff
    };
    match c {
        ON_AMBER => sys(COLOR_HIGHLIGHTTEXT),
        AMBER | 0xe09a00 => sys(COLOR_HIGHLIGHT),
        0x2e2614 => sys(COLOR_WINDOW),
        _ if ink => sys(COLOR_WINDOWTEXT),
        // A switch that is off: its outline and knob show it.
        0x3a3a3f => sys(COLOR_WINDOW),
        _ => {
            // Dark fills are surfaces; light ones (knobs, badges, dots) are marks.
            let top = (c >> 16 & 0xff).max(c >> 8 & 0xff).max(c & 0xff);
            if top < 0x30 { sys(COLOR_WINDOW) } else { sys(COLOR_WINDOWTEXT) }
        }
    }
}

pub const AMBER: u32 = 0xffb000;
pub const TEXT: u32 = 0xe6e6e6;
/// Secondary text: 7:1 or better on every surface in the window.
pub const MUTED: u32 = 0xa4a4a4;
/// Notes and body copy under a heading: 8:1 or better.
pub const TEXT2: u32 = 0xb8b8b8;
pub const FAINT: u32 = 0x5e5e5e;
pub const LINE: u32 = 0x242424;
pub const OK: u32 = 0x57c785;
pub const BAD: u32 = 0xff6a4d;
/// Never amber (that means "in use") nor the green and red of connected and trouble.
pub const DEVICE_COLORS: [u32; 10] = [0x4fc3b4, 0xff7a59, 0x7aa7ff, 0xe8e8e8, 0xc08cff, 0xb4cf4f, 0xff8fc7, 0x5cc8f2, 0xd3a878, 0x9fb0c8];

pub const WIN: u32 = 0x151515;
pub const SIDE: u32 = 0x111111;
pub const SIDE_LINE: u32 = 0x242424;
pub const NAV_ON: u32 = 0x232323;
pub const PANEL: u32 = 0x1a1a1a;
pub const PANEL_LINE: u32 = 0x262626;
pub const CTL: u32 = 0x212121;
/// Outline of anything that can be used: 3:1 or better against what is around it.
pub const CTL_LINE: u32 = 0x707070;
pub const STAGE: u32 = 0x111111;
pub const GRID: u32 = 0x1b1b1b;
pub const SWITCH_OFF: u32 = 0x2c2c2c;

#[cfg(test)]
mod tests {
    use super::*;

    fn lum(c: u32) -> f64 {
        let f = |v: u32| {
            let v = v as f64 / 255.0;
            if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * f(c >> 16 & 0xff) + 0.7152 * f(c >> 8 & 0xff) + 0.0722 * f(c & 0xff)
    }
    fn ratio(a: u32, b: u32) -> f64 {
        let (x, y) = (lum(a).max(lum(b)), lum(a).min(lum(b)));
        (x + 0.05) / (y + 0.05)
    }

    #[test]
    fn text_is_readable_on_every_surface_in_both_themes() {
        for bg in [WIN, SIDE, PANEL, CTL, NAV_ON, STAGE] {
            for fg in [TEXT, TEXT2, MUTED, AMBER, OK, BAD] {
                assert!(ratio(fg, bg) >= 4.5, "dark {fg:06x} on {bg:06x}: {:.2}", ratio(fg, bg));
                let (f, b) = (light(fg, true, 1.0), light(bg, false, 1.0));
                assert!(ratio(f, b) >= 4.5, "light {f:06x} on {b:06x} (from {fg:06x} on {bg:06x}): {:.2}", ratio(f, b));
            }
        }
        assert!(ratio(ON_AMBER, AMBER) >= 7.0);
        for bg in [PANEL, CTL, WIN] {
            assert!(ratio(CTL_LINE, bg) >= 3.0, "{:.2}", ratio(CTL_LINE, bg));
            let (f, b) = (light(CTL_LINE, true, 1.0), light(bg, false, 1.0));
            assert!(ratio(f, b) >= 3.0, "light {f:06x} on {b:06x}: {:.2}", ratio(f, b));
        }
    }

    #[test]
    fn device_colours_stay_apart_from_the_light_canvas() {
        for c in DEVICE_COLORS {
            let l = light(c, true, 1.0);
            assert!(ratio(l, light(STAGE, false, 1.0)) >= 3.0, "{c:06x} -> {l:06x}");
        }
    }
}
