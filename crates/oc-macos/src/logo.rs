//! The oneCursor mark, drawn in one place and used everywhere: the app icon, the
//! window's sidebar, the menu-bar icon.
//!
//! The idea is the product: a pointer cut by the edge it crosses. A plain pointer,
//! split by a narrow vertical slit — the screen edge — with the part already across
//! in amber. Flat graphite, one accent, precise geometry; nothing else.

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{class, msg_send, AllocAnyThread};
use objc2_app_kit::{NSBezierPath, NSBitmapImageFileType, NSBitmapImageRep, NSGraphicsContext, NSImage, NSLineJoinStyle};
use objc2_foundation::{NSDictionary, NSPoint, NSRect, NSSize, NSString};

use crate::paint::{nsrect, rgb, rounded, AMBER};

/// The classic pointer on a 24-unit grid (y down): tip, foot, notch, tail, wing.
const POINTER: [(f64, f64); 7] =
    [(5.6, 2.6), (5.6, 19.4), (9.5, 15.7), (12.1, 21.4), (14.9, 20.1), (12.3, 14.6), (17.6, 14.6)];
/// The slit (the screen edge) between x = SLIT.0 and SLIT.1.
const SLIT: (f64, f64) = (8.4, 9.7);

fn pointer_path(r: NSRect) -> Retained<NSBezierPath> {
    let k = r.size.width / 24.0;
    let p = NSBezierPath::new();
    for (i, (x, y)) in POINTER.iter().enumerate() {
        let pt = NSPoint::new(r.origin.x + x * k, r.origin.y + y * k);
        if i == 0 { p.moveToPoint(pt) } else { p.lineToPoint(pt) }
    }
    p.closePath();
    p.setLineJoinStyle(NSLineJoinStyle::Round);
    p
}

fn save() {
    let _: () = unsafe { msg_send![class!(NSGraphicsContext), saveGraphicsState] };
}
fn restore() {
    let _: () = unsafe { msg_send![class!(NSGraphicsContext), restoreGraphicsState] };
}

/// How the pointer's two halves are painted.
#[derive(Clone, Copy)]
pub enum Ink {
    /// Light near side, amber far side (the brand colours).
    Brand,
    /// One colour for a menu-bar template image; a hollow half is drawn as an outline.
    Template { hollow_near: bool, hollow_far: bool },
}

/// The pointer in a square `r` (flipped coordinates, y down).
pub fn pointer(r: NSRect, ink: Ink) {
    let k = r.size.width / 24.0;
    let near = nsrect(r.origin.x - k, r.origin.y - k, (SLIT.0 + 1.0) * k, 26.0 * k);
    let far = nsrect(r.origin.x + SLIT.1 * k, r.origin.y - k, (24.0 - SLIT.1 + 1.0) * k, 26.0 * k);
    let (near_c, far_c, hn, hf) = match ink {
        Ink::Brand => (0xefefef, AMBER, false, false),
        Ink::Template { hollow_near, hollow_far } => (0x000000, 0x000000, hollow_near, hollow_far),
    };
    for (clip, c, outline) in [(near, near_c, hn), (far, far_c, hf)] {
        save();
        NSBezierPath::clipRect(clip);
        let col = rgb(c, 1.0);
        let path = pointer_path(r);
        if outline {
            path.setLineWidth(1.7 * k);
            col.setStroke();
            path.stroke();
        } else {
            // Softly rounded corners: stroke in the fill colour with a round join.
            path.setLineWidth(1.1 * k);
            col.setFill();
            col.setStroke();
            path.fill();
            path.stroke();
        }
        restore();
    }
}

/// The app icon artwork in a square `r` (flipped): graphite tile, the screen edge
/// as a hairline, the split pointer. `r` is the full icon canvas; the tile sits on
/// the macOS icon grid inside it.
pub fn icon(r: NSRect) {
    let u = r.size.width / 1024.0;
    let tile = nsrect(r.origin.x + 100.0 * u, r.origin.y + 100.0 * u, 824.0 * u, 824.0 * u);
    let body = rounded(tile, 185.0 * u);
    // A soft drop shadow, as macOS icons have (only where it can be seen).
    if r.size.width >= 64.0 {
        save();
        unsafe {
            let shadow: Retained<AnyObject> = msg_send![class!(NSShadow), new];
            let c = rgb(0x000000, 0.45);
            let _: () = msg_send![&*shadow, setShadowColor: &*c];
            let _: () = msg_send![&*shadow, setShadowBlurRadius: 28.0 * u];
            let _: () = msg_send![&*shadow, setShadowOffset: NSSize::new(0.0, -12.0 * u)];
            let _: () = msg_send![&*shadow, set];
        }
        rgb(0x141414, 1.0).setFill();
        body.fill();
        restore();
    }
    // Graphite, a touch lighter in the upper half.
    let art = nsrect(r.origin.x + 196.0 * u, r.origin.y + 190.0 * u, 620.0 * u, 620.0 * u);
    let k = art.size.width / 24.0;
    save();
    body.addClip();
    rgb(0x171717, 1.0).setFill();
    NSBezierPath::fillRect(tile);
    // The screen edge: a hairline through the slit, top to bottom.
    let seam_x = art.origin.x + (SLIT.0 + SLIT.1) / 2.0 * k;
    let w = (4.0 * u).max(0.75);
    rgb(AMBER, 0.3).setFill();
    NSBezierPath::fillRect(nsrect(seam_x - w / 2.0, tile.origin.y, w, tile.size.height));
    restore();
    // Fine inner rim.
    let inset = (1.5 * u).max(0.5);
    let rim = rounded(
        nsrect(tile.origin.x + inset, tile.origin.y + inset, tile.size.width - 2.0 * inset, tile.size.height - 2.0 * inset),
        185.0 * u - inset,
    );
    rgb(0xffffff, 0.09).setStroke();
    rim.setLineWidth((3.0 * u).max(0.5));
    rim.stroke();
    pointer(art, Ink::Brand);
}

/// Render `draw` into a `px`-pixel square bitmap; the drawing code sees y-down
/// coordinates, like the window's (flipped) views.
fn bitmap(px: usize, draw: impl FnOnce(NSRect)) -> Option<Retained<NSBitmapImageRep>> {
    let rep = unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(),
            std::ptr::null_mut(),
            px as isize,
            px as isize,
            8,
            4,
            true,
            false,
            &NSString::from_str("NSCalibratedRGBColorSpace"),
            0,
            0,
        )
    }?;
    let ctx = NSGraphicsContext::graphicsContextWithBitmapImageRep(&rep)?;
    save();
    NSGraphicsContext::setCurrentContext(Some(&ctx));
    unsafe {
        let t: Retained<AnyObject> = msg_send![class!(NSAffineTransform), transform];
        let _: () = msg_send![&*t, translateXBy: 0.0f64, yBy: px as f64];
        let _: () = msg_send![&*t, scaleXBy: 1.0f64, yBy: -1.0f64];
        let _: () = msg_send![&*t, concat];
    }
    draw(nsrect(0.0, 0.0, px as f64, px as f64));
    ctx.flushGraphics();
    restore();
    Some(rep)
}

/// Write the app icon as a PNG of `px` pixels.
pub fn write_icon_png(px: usize, path: &str) -> bool {
    let Some(rep) = bitmap(px, icon) else { return false };
    let data = unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new()) };
    data.is_some_and(|d| std::fs::write(path, d.to_vec()).is_ok())
}

/// Menu-bar state shown by the icon.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Idle,
    /// The pointer is on a device.
    Controlling,
    Paused,
    /// Crossing refused for now (another app has secure input on): a pause mark.
    Held,
}

/// The menu-bar icon: the split pointer as an 18-pt template image (macOS tints it).
pub fn status_image(state: Status) -> Retained<NSImage> {
    let pt = 18.0;
    let image = NSImage::initWithSize(NSImage::alloc(), NSSize::new(pt, pt));
    for scale in [1usize, 2, 3] {
        let px = 18 * scale;
        let rep = bitmap(px, |r| {
            let s = r.size.width;
            let a = nsrect(r.origin.x - s * 0.06, r.origin.y - s * 0.02, s * 1.04, s * 1.04);
            let (hollow_near, hollow_far) = match state {
                Status::Idle => (false, false),
                // The pointer is over on a device: the near half empties.
                Status::Controlling => (true, false),
                // Nothing crosses: the whole pointer in outline.
                Status::Paused => (true, true),
                Status::Held => (false, false),
            };
            pointer(a, Ink::Template { hollow_near, hollow_far });
            if state == Status::Held {
                // Two short bars beside the pointer's tail (24-unit grid, y down).
                let k = a.size.width / 24.0;
                for x in [17.6, 20.6] {
                    let bar = nsrect(a.origin.x + x * k, a.origin.y + 15.8 * k, 1.9 * k, 6.4 * k);
                    rgb(0x000000, 1.0).setFill();
                    rounded(bar, 0.5 * k).fill();
                }
            }
        });
        if let Some(rep) = rep {
            rep.setSize(NSSize::new(pt, pt));
            image.addRepresentation(&rep);
        }
    }
    image.setTemplate(true);
    image
}

/// Write the menu-bar icon for `state` as a PNG (dark ink on transparent), for checks.
#[doc(hidden)]
pub fn write_status_png(state: Status, path: &str) -> bool {
    let image = status_image(state);
    let Some(rep) = image.representations().iter().last().and_then(|r| r.downcast::<NSBitmapImageRep>().ok()) else { return false };
    let data = unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new()) };
    data.is_some_and(|d| std::fs::write(path, d.to_vec()).is_ok())
}
