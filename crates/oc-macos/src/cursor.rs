//! Display geometry and cursor park/hide/restore.

use crate::ffi::*;
use oc_engine::{Point, Rect};

pub fn displays() -> Vec<Rect> {
    let mut ids = [0u32; 16];
    let mut n = 0u32;
    unsafe {
        if CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut n) != 0 {
            return Vec::new();
        }
        ids[..n as usize]
            .iter()
            .map(|&id| {
                let b = CGDisplayBounds(id);
                Rect::new(b.origin.x, b.origin.y, b.size.width, b.size.height)
            })
            .collect()
    }
}

pub fn cursor_position() -> Point {
    unsafe {
        let e = CGEventCreate(std::ptr::null());
        if e.is_null() {
            return Point::default();
        }
        let p = CGEventGetLocation(e);
        CFRelease(e as CFTypeRef);
        Point::new(p.x, p.y)
    }
}

/// Disables the 250 ms local-event suppression that follows a cursor warp.
pub fn disable_warp_suppression() {
    if let Some(f) = optional_symbol(c"CGSetLocalEventsSuppressionInterval") {
        let f: extern "C" fn(f64) -> i32 = unsafe { std::mem::transmute(f) };
        f(0.0);
    }
}

/// Lets a background (LSUIElement) process hide the cursor. Private WindowServer
/// property used by the Synergy family; optional — if it is missing the cursor
/// simply stays visible while parked.
fn enable_background_cursor_hide() -> bool {
    let (Some(conn), Some(set_prop)) = (
        optional_symbol(c"_CGSDefaultConnection"),
        optional_symbol(c"CGSSetConnectionProperty"),
    ) else {
        return false;
    };
    unsafe {
        let conn: extern "C" fn() -> i32 = std::mem::transmute(conn);
        let set_prop: extern "C" fn(i32, i32, CFStringRef, CFTypeRef) -> i32 = std::mem::transmute(set_prop);
        let cid = conn();
        let key = cfstr(c"SetsCursorInBackground");
        let rc = set_prop(cid, cid, key, kCFBooleanTrue);
        CFRelease(key);
        rc == 0
    }
}

pub struct CursorControl {
    parked: bool,
    hidden: bool,
    bg_hide: Option<bool>,
}

impl Default for CursorControl {
    fn default() -> Self {
        Self::new()
    }
}

impl CursorControl {
    pub fn new() -> Self {
        Self { parked: false, hidden: false, bg_hide: None }
    }

    /// Freeze and hide the cursor at `p`; mouse deltas keep flowing to the tap.
    pub fn park(&mut self, p: Point) {
        let bg = *self.bg_hide.get_or_insert_with(enable_background_cursor_hide);
        unsafe {
            CGWarpMouseCursorPosition(CGPoint { x: p.x, y: p.y });
            CGAssociateMouseAndMouseCursorPosition(0);
            if !self.hidden && bg {
                CGDisplayHideCursor(CGMainDisplayID());
                self.hidden = true;
            }
        }
        self.parked = true;
    }

    pub fn restore(&mut self, p: Point) {
        unsafe {
            CGWarpMouseCursorPosition(CGPoint { x: p.x, y: p.y });
            CGAssociateMouseAndMouseCursorPosition(1);
            if self.hidden {
                CGDisplayShowCursor(CGMainDisplayID());
                self.hidden = false;
            }
        }
        self.parked = false;
    }

    pub fn background_hide_supported(&self) -> Option<bool> {
        self.bg_hide
    }
}

impl Drop for CursorControl {
    fn drop(&mut self) {
        if self.parked || self.hidden {
            let p = cursor_position();
            self.restore(p);
        }
    }
}
