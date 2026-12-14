//! The oneCursor mark, drawn in one place and used everywhere: the app icon, the
//! window's sidebar, the menu-bar icon.
//!
//! "Two screens, one pointer": a computer screen and a phone side by side, the
//! pointer between them, already on its way across. Flat graphite, light outlines,
//! one amber pointer; nothing else.

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{class, msg_send, AllocAnyThread};
use objc2_app_kit::{NSBezierPath, NSBitmapImageFileType, NSBitmapImageRep, NSGraphicsContext, NSImage, NSLineJoinStyle};
use objc2_foundation::{NSDictionary, NSPoint, NSRect, NSSize, NSString};

use crate::paint::{nsrect, rgb, rounded, AMBER};

/// The classic pointer, tip at (0, 0), in its own units (y down).
const POINTER: [(f64, f64); 7] = [(0.0, 0.0), (0.0, 16.8), (3.9, 13.1), (6.5, 18.8), (9.3, 17.5), (6.7, 12.0), (12.0, 12.0)];

/// The pointer with its tip at `tip` (24-unit grid of `r`), `scale` of its own units.
fn pointer_path(r: NSRect, tip: (f64, f64), scale: f64) -> Retained<NSBezierPath> {
    let k = r.size.width / 24.0;
    let p = NSBezierPath::new();
    for (i, (x, y)) in POINTER.iter().enumerate() {
        let pt = NSPoint::new(r.origin.x + (tip.0 + x * scale) * k, r.origin.y + (tip.1 + y * scale) * k);
        if i == 0 { p.moveToPoint(pt) } else { p.lineToPoint(pt) }
    }
    p.closePath();
    p.setLineJoinStyle(NSLineJoinStyle::Round);
    p
}

/// A rounded rectangle on the 24-unit grid of `r`.
fn grid_rect(r: NSRect, x: f64, y: f64, w: f64, h: f64, rad: f64) -> Retained<NSBezierPath> {
    let k = r.size.width / 24.0;
    rounded(nsrect(r.origin.x + x * k, r.origin.y + y * k, w * k, h * k), rad * k)
}

fn save() {
    let _: () = unsafe { msg_send![class!(NSGraphicsContext), saveGraphicsState] };
}
fn restore() {
    let _: () = unsafe { msg_send![class!(NSGraphicsContext), restoreGraphicsState] };
}

/// Cut the next strokes out of what's drawn (a gap around the pointer), or draw normally.
fn knockout(on: bool) {
    unsafe {
        let ctx: Option<Retained<AnyObject>> = msg_send![class!(NSGraphicsContext), currentContext];
        if let Some(ctx) = ctx {
            // NSCompositingOperationClear = 0, NSCompositingOperationSourceOver = 2.
            let op: usize = if on { 0 } else { 2 };
            let _: () = msg_send![&*ctx, setCompositingOperation: op];
        }
    }
}

/// The mark in a square `r` (flipped, 24-unit grid): screen, stand, phone, pointer.
/// `ink`/`accent`: outline and pointer colours. `gap`: the pointer is cut free of the
/// outlines it overlaps (cleared to transparent, so draw the mark on its own layer).
fn mark(r: NSRect, ink: u32, accent: u32, gap: bool) {
    let k = r.size.width / 24.0;
    let col = rgb(ink, 1.0);
    col.setStroke();
    col.setFill();
    let screen = grid_rect(r, 2.0, 5.5, 12.5, 9.0, 1.6);
    screen.setLineWidth(1.5 * k);
    screen.stroke();
    grid_rect(r, 6.0, 16.2, 4.5, 1.4, 0.7).fill();
    let phone = grid_rect(r, 16.6, 7.0, 5.4, 10.5, 1.4);
    phone.setLineWidth(1.5 * k);
    phone.stroke();
    let ptr = pointer_path(r, (12.3, 9.6), 0.62);
    if gap {
        knockout(true);
        ptr.setLineWidth(2.6 * k);
        ptr.stroke();
        ptr.fill();
        knockout(false);
    }
    let a = rgb(accent, 1.0);
    a.setFill();
    a.setStroke();
    ptr.setLineWidth(0.7 * k);
    ptr.fill();
    ptr.stroke();
}

/// The app icon artwork in a square `r` (flipped): a graphite tile on the macOS icon
/// grid with the mark on it. `r` is the full icon canvas.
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
    // Graphite, a touch lighter at the top.
    save();
    body.addClip();
    rgb(0x161616, 1.0).setFill();
    NSBezierPath::fillRect(tile);
    rgb(0x1c1c1c, 1.0).setFill();
    NSBezierPath::fillRect(nsrect(tile.origin.x, tile.origin.y, tile.size.width, tile.size.height * 0.5));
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
    // The pointer's gap is drawn in the tile's colour (it can't clear through the tile).
    let art = nsrect(r.origin.x + 212.0 * u, r.origin.y + 212.0 * u, 600.0 * u, 600.0 * u);
    mark(art, 0xe6e6e6, AMBER, false);
    let k = art.size.width / 24.0;
    let ptr = pointer_path(art, (12.3, 9.6), 0.62);
    // Redraw the pointer over a graphite halo so it reads as in front of the phone.
    save();
    rgb(0x181818, 1.0).setStroke();
    ptr.setLineWidth(2.6 * k);
    ptr.stroke();
    let a = rgb(AMBER, 1.0);
    a.setFill();
    a.setStroke();
    ptr.setLineWidth(0.7 * k);
    ptr.fill();
    ptr.stroke();
    restore();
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

/// The menu-bar icon: the mark as an 18-pt template image (macOS tints it).
/// On a device the phone fills in; paused, the pointer is an outline; held, two
/// pause bars sit under the phone.
pub fn status_image(state: Status) -> Retained<NSImage> {
    let pt = 18.0;
    let image = NSImage::initWithSize(NSImage::alloc(), NSSize::new(pt, pt));
    for scale in [1usize, 2, 3] {
        let px = 18 * scale;
        let rep = bitmap(px, |r| {
            let k = r.size.width / 24.0;
            let ink = rgb(0x000000, 1.0);
            ink.setStroke();
            ink.setFill();
            let screen = grid_rect(r, 1.5, 4.5, 11.0, 8.0, 1.4);
            screen.setLineWidth(1.5 * k);
            screen.stroke();
            let phone = grid_rect(r, 15.6, 6.0, 5.6, 11.0, 1.4);
            phone.setLineWidth(1.5 * k);
            if state == Status::Controlling {
                phone.fill();
            }
            phone.stroke();
            let ptr = pointer_path(r, (10.6, 9.0), 0.6);
            // A clear gap around the pointer, so it stands free of the outlines.
            knockout(true);
            ptr.setLineWidth(2.4 * k);
            ptr.stroke();
            ptr.fill();
            knockout(false);
            ink.setStroke();
            ink.setFill();
            if state == Status::Paused {
                ptr.setLineWidth(1.3 * k);
                ptr.stroke();
            } else {
                ptr.setLineWidth(0.6 * k);
                ptr.fill();
                ptr.stroke();
            }
            if state == Status::Held {
                for x in [17.0, 19.6] {
                    grid_rect(r, x, 19.0, 1.6, 4.0, 0.4).fill();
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
