//! Drawing helpers shared by the oneCursor window: the Instrument palette,
//! rectangles, paths and text, all on AppKit's current graphics context.

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{class, msg_send};
use objc2_app_kit::{
    NSBezierPath, NSColor, NSFont, NSFontAttributeName, NSFontWeightMedium, NSFontWeightRegular, NSFontWeightSemibold,
    NSForegroundColorAttributeName, NSKernAttributeName, NSStringDrawing,
};
use objc2_foundation::{NSDictionary, NSNumber, NSPoint, NSRect, NSSize, NSString};

pub fn rgb(hex: u32, a: f64) -> Retained<NSColor> {
    let c = |s: u32| ((hex >> s) & 0xff) as f64 / 255.0;
    NSColor::colorWithSRGBRed_green_blue_alpha(c(16), c(8), c(0), a)
}

// Palette (design/instrument.html).
pub(crate) const AMBER: u32 = 0xffb000;
pub(crate) const TEXT: u32 = 0xe6e6e6;
/// Secondary text: 5.1:1 or better on every surface in the window.
pub(crate) const MUTED: u32 = 0x8c8c8c;
/// Notes and body copy that sits under a heading: 6.1:1 or better.
pub(crate) const TEXT2: u32 = 0x9a9a9a;
pub(crate) const FAINT: u32 = 0x5e5e5e;
pub(crate) const LINE: u32 = 0x242424;
pub(crate) const OK: u32 = 0x57c785;
pub(crate) const DEVICE_COLORS: [u32; 5] = [0xffb000, 0x4fc3b4, 0xe8e8e8, 0xff7a59, 0x7aa7ff];

pub(crate) fn ns(s: &str) -> Retained<NSString> {
    NSString::from_str(s)
}

pub(crate) fn nsrect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
}

pub(crate) fn fill(r: NSRect, c: u32, a: f64) {
    rgb(c, a).setFill();
    NSBezierPath::fillRect(r);
}

pub(crate) fn rounded(r: NSRect, rad: f64) -> Retained<NSBezierPath> {
    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(r, rad, rad)
}

pub(crate) fn stroke_path(p: &NSBezierPath, c: u32, a: f64, w: f64) {
    rgb(c, a).setStroke();
    p.setLineWidth(w);
    p.stroke();
}

pub(crate) fn fill_path(p: &NSBezierPath, c: u32, a: f64) {
    rgb(c, a).setFill();
    p.fill();
}

pub(crate) fn line(x0: f64, y0: f64, x1: f64, y1: f64, c: u32, a: f64, w: f64) {
    let p = NSBezierPath::new();
    p.moveToPoint(NSPoint::new(x0, y0));
    p.lineToPoint(NSPoint::new(x1, y1));
    stroke_path(&p, c, a, w);
}

pub(crate) fn dashed(p: &NSBezierPath, on: f64, off: f64) {
    let pattern = [on, off];
    unsafe { p.setLineDash_count_phase(pattern.as_ptr(), 2, 0.0) };
}

pub(crate) struct Font {
    pub(crate) font: Retained<NSFont>,
    pub(crate) kern: f64,
}

pub(crate) fn mono(size: f64, medium: bool) -> Font {
    let w = unsafe { if medium { NSFontWeightMedium } else { NSFontWeightRegular } };
    Font { font: NSFont::monospacedSystemFontOfSize_weight(size, w), kern: 0.06 * size }
}

pub(crate) fn sans(size: f64, semibold: bool) -> Font {
    let w = unsafe { if semibold { NSFontWeightSemibold } else { NSFontWeightRegular } };
    Font { font: NSFont::systemFontOfSize_weight(size, w), kern: 0.0 }
}

pub(crate) fn attrs(f: &Font, c: u32, a: f64) -> Retained<NSDictionary<NSString, AnyObject>> {
    let color = rgb(c, a);
    let kern = NSNumber::new_f64(f.kern);
    let font: &AnyObject = &f.font;
    let color: &AnyObject = &color;
    let kern: &AnyObject = &kern;
    unsafe { NSDictionary::from_slices(&[NSFontAttributeName, NSForegroundColorAttributeName, NSKernAttributeName], &[font, color, kern]) }
}

pub(crate) fn text_w(s: &str, f: &Font) -> f64 {
    unsafe { ns(s).sizeWithAttributes(Some(&attrs(f, TEXT, 1.0))).width }
}

/// Draw `s` with its top-left at (x, y); trimmed with "…" to `max_w`. Returns the width drawn.
pub(crate) fn text(s: &str, x: f64, y: f64, f: &Font, c: u32, a: f64, max_w: f64) -> f64 {
    let mut s = s.to_string();
    if text_w(&s, f) > max_w {
        while !s.is_empty() && text_w(&format!("{s}…"), f) > max_w {
            s.pop();
        }
        s.push('…');
    }
    let d = attrs(f, c, a);
    let w = unsafe { ns(&s).sizeWithAttributes(Some(&d)).width };
    unsafe { ns(&s).drawAtPoint_withAttributes(NSPoint::new(x, y), Some(&d)) };
    w
}

pub(crate) fn text_centered(s: &str, cx: f64, y: f64, f: &Font, c: u32, a: f64, max_w: f64) {
    let w = text_w(s, f).min(max_w);
    text(s, cx - w / 2.0, y, f, c, a, max_w);
}

/// Text rotated to read bottom-to-top, ending just above (x, y) — for the left ruler.
pub(crate) fn vertical_text(s: &str, x: f64, y: f64, f: &Font) {
    unsafe {
        let _: () = msg_send![class!(NSGraphicsContext), saveGraphicsState];
        let t: Retained<AnyObject> = msg_send![class!(NSAffineTransform), transform];
        let _: () = msg_send![&*t, translateXBy: x, yBy: y];
        let _: () = msg_send![&*t, rotateByDegrees: -90.0f64];
        let _: () = msg_send![&*t, concat];
        ns(s).drawAtPoint_withAttributes(NSPoint::new(0.0, 0.0), Some(&attrs(f, MUTED, 1.0)));
        let _: () = msg_send![class!(NSGraphicsContext), restoreGraphicsState];
    }
}
