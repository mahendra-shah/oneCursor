//! Park, hide and restore the system cursor.
//!
//! While a device is controlled, the cursor stays where it crossed (pointer moves are
//! swallowed by the hook, so it can't move) and is made invisible by swapping every
//! system cursor shape for a blank one. A background process can't hide the cursor
//! any other way on Windows (`ShowCursor` only affects the calling thread's windows).
//!
//! Swapped shapes survive the process, so a marker file records that they are
//! swapped: `restore_after_crash` puts the user's shapes back at the next launch if
//! oneCursor ever ended while a device was being controlled.

use oc_engine::Point;
use std::path::PathBuf;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateCursor, SPI_SETCURSORS, SYSTEM_CURSOR_ID, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SetCursorPos, SetSystemCursor,
    SystemParametersInfoW,
};

/// Every standard shape (OCR_NORMAL … OCR_HELP, plus pen and pin/person in Windows 10+).
const SHAPES: [u32; 16] = [32512, 32513, 32514, 32515, 32516, 32631, 32640, 32641, 32642, 32643, 32644, 32645, 32646, 32648, 32649, 32650];
const EXTRA: [u32; 3] = [32651, 32671, 32672];

fn marker() -> PathBuf {
    crate::system::data_dir().join("cursor-hidden")
}

pub struct CursorControl {
    parked: bool,
    hidden: bool,
}

impl Default for CursorControl {
    fn default() -> Self {
        Self::new()
    }
}

/// Put the user's cursor shapes back (reloads the scheme from the registry).
fn reload_shapes() {
    unsafe {
        let _ = SystemParametersInfoW(SPI_SETCURSORS, 0, None, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
    }
}

/// Show the user's cursor again no matter what (panic hook, last resort).
pub fn emergency_restore() {
    reload_shapes();
    let _ = std::fs::remove_file(marker());
}

/// If a previous run ended with the cursor hidden, show it again. Call at startup.
pub fn restore_after_crash() -> bool {
    if marker().exists() {
        reload_shapes();
        let _ = std::fs::remove_file(marker());
        return true;
    }
    false
}

impl CursorControl {
    pub fn new() -> Self {
        Self { parked: false, hidden: false }
    }

    pub fn warp(p: Point) {
        unsafe {
            let _ = SetCursorPos(p.x.round() as i32, p.y.round() as i32);
        }
    }

    /// Move the cursor to `p` and hide it.
    pub fn park(&mut self, p: Point) {
        Self::warp(p);
        self.parked = true;
        if self.hidden {
            return;
        }
        let _ = std::fs::write(marker(), b"1");
        // 32×32 monochrome: AND mask all ones, XOR all zeros = fully transparent.
        let and = [0xFFu8; 128];
        let xor = [0u8; 128];
        for id in SHAPES.iter().chain(EXTRA.iter()) {
            unsafe {
                // SetSystemCursor takes ownership of (and destroys) the cursor it gets.
                if let Ok(c) = CreateCursor(None, 0, 0, 32, 32, and.as_ptr() as _, xor.as_ptr() as _) {
                    let _ = SetSystemCursor(c, SYSTEM_CURSOR_ID(*id));
                }
            }
        }
        self.hidden = true;
    }

    /// Show the cursor again at `p`.
    pub fn restore(&mut self, p: Point) {
        Self::warp(p);
        self.parked = false;
        self.show();
    }

    fn show(&mut self) {
        if self.hidden {
            reload_shapes();
            let _ = std::fs::remove_file(marker());
            self.hidden = false;
        }
    }

    pub fn is_parked(&self) -> bool {
        self.parked
    }
}

impl Drop for CursorControl {
    fn drop(&mut self) {
        self.show();
    }
}
