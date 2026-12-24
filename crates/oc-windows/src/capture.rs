//! Global input capture with low-level keyboard and mouse hooks.
//!
//! The hooks run on the thread that installs them (it must pump messages) and must
//! return quickly: Windows silently removes a hook that is slow. The handler gets
//! each event and returns `true` to keep it from this PC.
//!
//! Facts this relies on (checked on hardware, see docs/compat-matrix.md):
//! - The mouse hook's point is *not* clamped to the screen: pushing right at the
//!   right edge of a 1920-wide screen reports x = 1924…1926 while the cursor stays
//!   at 1919. Movement is therefore `point − GetCursorPos()`, which also works while
//!   the cursor is parked (swallowed moves never move it).
//! - Precision-touchpad taps (and the touchpad's scrolling) reach the hook marked as
//!   *injected*: the touchpad driver makes them. So injected input is handled like
//!   any other; only input oneCursor injects itself (tagged with [`OUR_INPUT`]) is
//!   left alone.
//! - AltGr arrives as a fake Left Ctrl (scan code 0x21D) followed by Right Alt. The
//!   fake Ctrl is kept from the engine so AltGr never looks like Ctrl+Alt (which
//!   would trigger the device shortcuts and swallow characters like `@` on German).

use crate::keymap::{scan_code_to_usage, vk_to_consumer};
use oc_engine::Point;
use std::cell::RefCell;
use windows::Win32::Foundation::{LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

pub enum Raw {
    /// The pointer moved: `pt` is where it would go (may be past a screen edge),
    /// `from` where it is now.
    Move { pt: Point, from: Point },
    /// 0 left, 1 right, 2 middle, 3 back, 4 forward.
    Button { index: u8, down: bool },
    /// Wheel notches (fractions from precision touchpads); +v up, +h right.
    Wheel { v: f64, h: f64 },
    Key { usage: u8, down: bool, repeat: bool },
    Consumer { usage: u16, down: bool },
    /// A character from the touch keyboard, voice typing or a text expander (no key
    /// position belongs to it). Return whether to keep it from this PC.
    Char(char),
    /// A key with no HID usage (or AltGr's fake Ctrl). Return whether to keep it
    /// from this PC; its release is treated the same way automatically.
    Other { down: bool, vk: u32, scan: u32, extended: bool },
}

type Handler = Box<dyn FnMut(Raw) -> bool>;

/// `dwExtraInfo` of input oneCursor sends itself (e.g. opening the emoji panel):
/// the hooks never treat it as the user's.
pub const OUR_INPUT: usize = 0x6F6E_6543; // "onEC"

/// Injected events seen so far, by message, so the first of each kind is reported.
static INJECTED_SEEN: std::sync::Mutex<Vec<u32>> = std::sync::Mutex::new(Vec::new());

/// The first injected event of each kind (message, flags, extra info), for the log.
pub fn first_injected(msg: u32, flags: u32, extra: usize) -> Option<String> {
    let mut seen = INJECTED_SEEN.lock().ok()?;
    if seen.contains(&msg) {
        return None;
    }
    seen.push(msg);
    Some(format!("injected input seen: message {msg:#06x}, flags {flags:#x}, extra {extra:#x}"))
}

/// Log lines from the hooks, collected for the caller to write (outside the hook).
pub static NOTES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

struct State {
    handler: Handler,
    held: [bool; 256],
    /// Virtual key of each held usage (to ask Windows whether it is still down).
    held_vk: [u8; 256],
    /// Held keys Windows already reported up at the last check (stale on the second).
    suspect: [bool; 256],
    /// Per virtual key: how the press of a key without usage was handled (1 pass, 2 swallow).
    other: [u8; 256],
    /// Held keys whose press was kept from this PC: Windows never shows them as down.
    swallowed: [bool; 256],
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    static HOOKS: RefCell<Option<(HHOOK, HHOOK)>> = const { RefCell::new(None) };
}

/// Install both hooks on this thread. Replaces any handler installed before.
pub fn install(handler: impl FnMut(Raw) -> bool + 'static) -> windows::core::Result<()> {
    STATE.with(|s| *s.borrow_mut() = Some(State { handler: Box::new(handler), held: [false; 256], held_vk: [0; 256], suspect: [false; 256], other: [0; 256], swallowed: [false; 256] }));
    hook()
}

fn hook() -> windows::core::Result<()> {
    unhook();
    unsafe {
        let module = GetModuleHandleW(None)?;
        let m = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), Some(module.into()), 0)?;
        let k = match SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), Some(module.into()), 0) {
            Ok(k) => k,
            Err(e) => {
                let _ = UnhookWindowsHookEx(m);
                return Err(e);
            }
        };
        HOOKS.with(|h| *h.borrow_mut() = Some((m, k)));
    }
    Ok(())
}

/// Install the hooks again, ahead of any installed since (remote-desktop clients
/// re-hook when they get focus), and in case Windows dropped ours after a timeout.
pub fn rearm() -> windows::core::Result<()> {
    if STATE.with(|s| s.try_borrow().map_or(true, |s| s.is_some())) { hook() } else { Ok(()) }
}

pub fn unhook() {
    if let Some((m, k)) = HOOKS.with(|h| h.borrow_mut().take()) {
        unsafe {
            let _ = UnhookWindowsHookEx(m);
            let _ = UnhookWindowsHookEx(k);
        }
    }
}

/// Set by the app while a device is being controlled: if the handler can't be
/// reached (a hook call nested inside it), input is kept from this PC rather than
/// leaking into it.
pub static REMOTE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn dispatch(f: impl FnOnce(&mut State) -> bool) -> bool {
    STATE.with(|s| match s.try_borrow_mut() {
        Ok(mut g) => g.as_mut().is_some_and(f),
        Err(_) => REMOTE.load(std::sync::atomic::Ordering::Relaxed),
    })
}

fn cursor_now() -> Point {
    let mut p = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut p);
    }
    Point::new(p.x as f64, p.y as f64)
}

unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let d = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        if d.flags & LLMHF_INJECTED != 0
            && let Some(n) = first_injected(wparam.0 as u32, d.flags, d.dwExtraInfo)
            && let Ok(mut v) = NOTES.lock()
        {
            v.push(n);
        }
        // A finger or pen on this PC's own screen points at a place, not a direction:
        // it always works this PC (Windows marks what it makes of them this way).
        let touch_or_pen = d.dwExtraInfo & 0xFFFF_FF00 == 0xFF51_5700;
        if d.dwExtraInfo != OUR_INPUT && !touch_or_pen {
            let hi = (d.mouseData >> 16) as u16;
            let raw = match wparam.0 as u32 {
                WM_MOUSEMOVE => Some(Raw::Move { pt: Point::new(d.pt.x as f64, d.pt.y as f64), from: cursor_now() }),
                WM_LBUTTONDOWN => Some(Raw::Button { index: 0, down: true }),
                WM_LBUTTONUP => Some(Raw::Button { index: 0, down: false }),
                WM_RBUTTONDOWN => Some(Raw::Button { index: 1, down: true }),
                WM_RBUTTONUP => Some(Raw::Button { index: 1, down: false }),
                WM_MBUTTONDOWN => Some(Raw::Button { index: 2, down: true }),
                WM_MBUTTONUP => Some(Raw::Button { index: 2, down: false }),
                WM_XBUTTONDOWN | WM_XBUTTONUP => {
                    Some(Raw::Button { index: if hi == 1 { 3 } else { 4 }, down: wparam.0 as u32 == WM_XBUTTONDOWN })
                }
                WM_MOUSEWHEEL => Some(Raw::Wheel { v: hi as i16 as f64 / 120.0, h: 0.0 }),
                WM_MOUSEHWHEEL => Some(Raw::Wheel { v: 0.0, h: hi as i16 as f64 / 120.0 }),
                _ => None,
            };
            if let Some(raw) = raw
                && dispatch(|s| (s.handler)(raw))
            {
                return LRESULT(1);
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let d = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        if d.dwExtraInfo != OUR_INPUT {
            let down = matches!(wparam.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
            let swallow = dispatch(|s| on_key(s, d, down));
            if swallow {
                return LRESULT(1);
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

fn on_key(s: &mut State, d: &KBDLLHOOKSTRUCT, down: bool) -> bool {
    let vk = d.vkCode;
    if let Some(usage) = vk_to_consumer(vk) {
        return (s.handler)(Raw::Consumer { usage, down });
    }
    let mut extended = d.flags.0 & LLKHF_EXTENDED.0 != 0;
    let fake_ctrl = d.scanCode & 0x200 != 0;
    let mut scan = d.scanCode;
    // VK_PACKET: a character, carried in the scan code field.
    if vk == 0xE7 {
        return match char::from_u32(d.scanCode & 0xFFFF).filter(|_| down) {
            Some(c) => (s.handler)(Raw::Char(c)),
            None => REMOTE.load(std::sync::atomic::Ordering::Relaxed),
        };
    }
    // Macro and mouse-button software often sends only the virtual key.
    if scan == 0 {
        use windows::Win32::UI::Input::KeyboardAndMouse::{MAPVK_VK_TO_VSC_EX, MapVirtualKeyW};
        let sc = unsafe { MapVirtualKeyW(vk, MAPVK_VK_TO_VSC_EX) };
        scan = sc & 0xFF;
        extended = sc & 0xFF00 == 0xE000;
    }
    // Num Lock and Pause share scan code 0x45, and the hook's extended flag is not
    // reliable for Right Shift: modifiers and these two go by virtual key.
    let usage = match vk {
        _ if fake_ctrl => None,
        0x90 => Some(0x53), // Num Lock
        0x13 => Some(0x48), // Pause
        0xA0 => Some(0xE1), // Left Shift
        0xA1 => Some(0xE5), // Right Shift
        0xA2 => Some(0xE0), // Left Ctrl
        0xA3 => Some(0xE4), // Right Ctrl
        0xA4 => Some(0xE2), // Left Alt
        0xA5 => Some(0xE6), // Right Alt (AltGr)
        0x5B => Some(0xE3), // Left Windows
        0x5C => Some(0xE7), // Right Windows
        _ => scan_code_to_usage(scan, extended),
    };
    match usage {
        // Japanese Zenkaku/Hankaku, Eisu and Katakana keys report a press but never a
        // release: a tap, or the device would repeat them for ever.
        Some(usage) if (0xF0..=0xF6).contains(&vk) => {
            if !down {
                return REMOTE.load(std::sync::atomic::Ordering::Relaxed);
            }
            let r = (s.handler)(Raw::Key { usage, down: true, repeat: false });
            (s.handler)(Raw::Key { usage, down: false, repeat: false });
            r
        }
        Some(usage) => {
            let i = usage as usize;
            let repeat = down && s.held[i];
            s.held[i] = down;
            s.held_vk[i] = vk as u8;
            s.suspect[i] = false;
            let kept = (s.handler)(Raw::Key { usage, down, repeat });
            s.swallowed[i] = down && kept;
            kept
        }
        None => {
            let slot = &mut s.other[(vk & 0xFF) as usize];
            if down {
                if *slot == 0 {
                    *slot = if (s.handler)(Raw::Other { down: true, vk, scan: d.scanCode, extended }) { 2 } else { 1 };
                }
                *slot == 2
            } else {
                let swallow = match *slot {
                    0 => (s.handler)(Raw::Other { down: false, vk, scan: d.scanCode, extended }),
                    v => v == 2,
                };
                *slot = 0;
                swallow
            }
        }
    }
}

/// Keys the hook saw go down whose release never arrived: Windows says they are up
/// on two checks in a row. Happens when Ctrl+Alt+Del, a UAC prompt or an elevated
/// window takes the keyboard. They are forgotten here and returned so the caller
/// can release them too. Only meaningful while input reaches this PC (swallowed
/// presses never show as down to Windows).
pub fn stale_keys() -> Vec<u8> {
    use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    STATE.with(|s| {
        let Ok(mut g) = s.try_borrow_mut() else { return Vec::new() };
        let Some(st) = g.as_mut() else { return Vec::new() };
        let mut out = Vec::new();
        for u in 0..256 {
            if !st.held[u] || st.held_vk[u] == 0 || st.swallowed[u] {
                st.suspect[u] = false;
                continue;
            }
            let down = unsafe { GetAsyncKeyState(st.held_vk[u] as i32) } as u16 & 0x8000 != 0;
            if down {
                st.suspect[u] = false;
            } else if st.suspect[u] {
                st.held[u] = false;
                st.suspect[u] = false;
                out.push(u as u8);
            } else {
                st.suspect[u] = true;
            }
        }
        out
    })
}

/// Forget every held key (after a secure screen took the keyboard) and return them,
/// so the caller can release them too.
pub fn forget_held() -> Vec<u8> {
    STATE.with(|s| {
        let Ok(mut g) = s.try_borrow_mut() else { return Vec::new() };
        let Some(st) = g.as_mut() else { return Vec::new() };
        let held = (0..256usize).filter(|u| st.held[*u]).map(|u| u as u8).collect();
        st.held = [false; 256];
        st.suspect = [false; 256];
        st.swallowed = [false; 256];
        st.other = [0; 256];
        held
    })
}
