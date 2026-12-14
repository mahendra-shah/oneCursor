//! CGEventTap capture: translates macOS events into engine `Input`s and lets the
//! handler decide per event whether the local OS sees it.
//!
//! macOS quirks handled here:
//! - Modifiers arrive as `flagsChanged`, not key down/up; direction comes from
//!   the device-dependent flag bit of that specific key.
//! - Caps Lock reports only lock-state changes, so it becomes a down+up pair.
//! - Media/brightness keys arrive as NX_SYSDEFINED events (decoded via NSEvent).
//! - The system disables a tap that is slow or after secure input; we re-enable.

#![allow(non_upper_case_globals)]

use crate::ffi::*;
use oc_engine::{Input, Point};
use oc_hid::keymap::macos_keycode_to_usage;
use oc_hid::usage::consumer;
use objc2::encode::{Encoding, RefEncode};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{class, msg_send};
use std::ffi::c_void;

pub enum TapMessage {
    Input(Input),
    /// The OS disabled the tap (timeout or user input); it has been re-enabled.
    ReEnabled { by_timeout: bool },
    /// Trackpad gesture or system-gesture event (swipe, pinch, rotate, Mission Control,
    /// force-click pressure). Return true to keep it from the local OS.
    /// `magnify`: pinch amount for a magnify event (NSEvent `magnification`).
    /// `touches`: fingers on the trackpad for a raw gesture event (`None` if the
    /// event carries no touch data).
    /// `info`: diagnostics (NSEvent type, phase, and undocumented gesture fields).
    Gesture { event_type: u32, magnify: Option<f64>, touches: Option<Vec<oc_engine::gesture::Touch>>, info: GestureInfo },
}

/// Raw facts about a gesture event, for working out what a swipe was.
#[derive(Clone, Copy, Debug, Default)]
pub struct GestureInfo {
    pub ns_type: u64,
    pub phase: u64,
    /// CGEvent integer fields 110 (gesture HID type), 123, 132, 134.
    pub ints: [i64; 4],
    /// CGEvent double fields 124, 125, 129, 130.
    pub floats: [f64; 4],
}

const NS_MAGNIFY: u64 = 30;
const NS_GESTURE: u64 = 29;
/// NSTouchPhaseTouching: began | moved | stationary.
const TOUCHING: usize = 1 | 2 | 4;

/// Fingers on the trackpad for a raw gesture event (normalised positions).
unsafe fn touches_of(ns: &objc2::runtime::AnyObject) -> Option<Vec<oc_engine::gesture::Touch>> {
    // AppKit may throw for events it doesn't consider touch events: catch it.
    objc2::exception::catch(std::panic::AssertUnwindSafe(|| unsafe {
        let set: Option<objc2::rc::Retained<objc2::runtime::AnyObject>> =
            msg_send![ns, touchesMatchingPhase: TOUCHING, inView: std::ptr::null::<objc2::runtime::AnyObject>()];
        let set = set?;
        let all: objc2::rc::Retained<objc2_foundation::NSArray<objc2::runtime::AnyObject>> = msg_send![&*set, allObjects];
        Some(
            all.iter()
                .map(|t| {
                    let p: objc2_foundation::NSPoint = msg_send![&*t, normalizedPosition];
                    oc_engine::gesture::Touch { x: p.x, y: p.y }
                })
                .collect::<Vec<_>>(),
        )
    }))
    .ok()
    .flatten()
}

/// Read what a gesture event carries. Main thread (the tap runs on the main run loop).
unsafe fn gesture_info(e: CGEventRef) -> (Option<f64>, Option<Vec<oc_engine::gesture::Touch>>, GestureInfo) {
    unsafe {
        let ns: *mut objc2::runtime::AnyObject = msg_send![class!(NSEvent), eventWithCGEvent: e];
        let mut info = GestureInfo::default();
        for (i, f) in [110u32, 123, 132, 134].into_iter().enumerate() {
            info.ints[i] = CGEventGetIntegerValueField(e, f);
        }
        for (i, f) in [124u32, 125, 129, 130].into_iter().enumerate() {
            info.floats[i] = CGEventGetDoubleValueField(e, f);
        }
        let Some(ns) = ns.as_ref() else { return (None, None, info) };
        info.ns_type = msg_send![ns, type];
        // `magnification` and `phase` throw for other event types.
        let mut magnify = None;
        if info.ns_type == NS_MAGNIFY {
            magnify = Some(msg_send![ns, magnification]);
        }
        if matches!(info.ns_type, 18 | 30 | 31) {
            info.phase = msg_send![ns, phase];
        }
        let touches = if info.ns_type == NS_GESTURE { touches_of(ns) } else { None };
        (magnify, touches, info)
    }
}

type Handler = Box<dyn FnMut(TapMessage) -> bool>;

struct TapState {
    port: CFMachPortRef,
    handler: Handler,
}

pub struct EventTap {
    state: Box<TapState>,
}

#[derive(Debug)]
pub enum TapError {
    /// CGEventTapCreate returned NULL: Accessibility / Input Monitoring not granted.
    PermissionDenied,
}

/// All event types: gesture and dock-control events are undocumented CGEventTypes,
/// so we take everything and decide per type in the callback.
const MASK: u64 = u64::MAX;

/// NSEventType values for gestures (rotate, begin/end gesture, gesture, magnify, swipe,
/// smart magnify, quick look, pressure, direct touch) plus CGS dock-control (Spaces /
/// Mission Control swipes), which shares the 29..=34 range.
fn is_gesture(ty: u32) -> bool {
    matches!(ty, 18 | 19 | 20 | 29..=34 | 37)
}

impl EventTap {
    /// Install an active (filtering) tap. `handler` returns `true` to swallow.
    pub fn install(handler: impl FnMut(TapMessage) -> bool + 'static) -> Result<Self, TapError> {
        let mut state = Box::new(TapState { port: std::ptr::null_mut(), handler: Box::new(handler) });
        let info = (&mut *state) as *mut TapState as *mut c_void;
        unsafe {
            let mut port = CGEventTapCreate(
                kCGHIDEventTap,
                kCGHeadInsertEventTap,
                kCGEventTapOptionDefault,
                MASK,
                tap_callback,
                info,
            );
            if port.is_null() {
                port = CGEventTapCreate(
                    kCGSessionEventTap,
                    kCGHeadInsertEventTap,
                    kCGEventTapOptionDefault,
                    MASK,
                    tap_callback,
                    info,
                );
            }
            if port.is_null() {
                return Err(TapError::PermissionDenied);
            }
            state.port = port;
            let src = CFMachPortCreateRunLoopSource(std::ptr::null(), port, 0);
            CFRunLoopAddSource(CFRunLoopGetMain(), src, kCFRunLoopCommonModes);
            CFRelease(src as CFTypeRef);
            CGEventTapEnable(port, true);
        }
        Ok(Self { state })
    }
}

impl Drop for EventTap {
    fn drop(&mut self) {
        unsafe {
            CGEventTapEnable(self.state.port, false);
            CFRelease(self.state.port as CFTypeRef);
        }
    }
}

unsafe extern "C" fn tap_callback(
    _proxy: CGEventTapProxy,
    ty: u32,
    event: CGEventRef,
    info: *mut c_void,
) -> CGEventRef {
    let state = unsafe { &mut *(info as *mut TapState) };

    if ty == kCGEventTapDisabledByTimeout || ty == kCGEventTapDisabledByUserInput {
        unsafe { CGEventTapEnable(state.port, true) };
        (state.handler)(TapMessage::ReEnabled { by_timeout: ty == kCGEventTapDisabledByTimeout });
        return event;
    }

    if is_gesture(ty) {
        let (magnify, touches, info) = unsafe { gesture_info(event) };
        return if (state.handler)(TapMessage::Gesture { event_type: ty, magnify, touches, info }) { std::ptr::null_mut() } else { event };
    }

    let mut inputs: [Option<Input>; 2] = [None, None];
    unsafe { decode(ty, event, &mut inputs) };

    let mut swallow = false;
    for i in inputs.into_iter().flatten() {
        swallow |= (state.handler)(TapMessage::Input(i));
    }
    if swallow { std::ptr::null_mut() } else { event }
}

unsafe fn decode(ty: u32, e: CGEventRef, out: &mut [Option<Input>; 2]) {
    unsafe {
        match ty {
            kCGEventMouseMoved | kCGEventLeftMouseDragged | kCGEventRightMouseDragged | kCGEventOtherMouseDragged => {
                let p = CGEventGetLocation(e);
                out[0] = Some(Input::Motion {
                    dx: CGEventGetDoubleValueField(e, kCGMouseEventDeltaX),
                    dy: CGEventGetDoubleValueField(e, kCGMouseEventDeltaY),
                    pos: Point::new(p.x, p.y),
                });
            }
            kCGEventLeftMouseDown | kCGEventLeftMouseUp => {
                out[0] = Some(Input::Button { index: 0, down: ty == kCGEventLeftMouseDown });
            }
            kCGEventRightMouseDown | kCGEventRightMouseUp => {
                out[0] = Some(Input::Button { index: 1, down: ty == kCGEventRightMouseDown });
            }
            kCGEventOtherMouseDown | kCGEventOtherMouseUp => {
                let n = CGEventGetIntegerValueField(e, kCGMouseEventButtonNumber).clamp(0, 255) as u8;
                out[0] = Some(Input::Button { index: n, down: ty == kCGEventOtherMouseDown });
            }
            kCGEventKeyDown | kCGEventKeyUp => {
                let code = CGEventGetIntegerValueField(e, kCGKeyboardEventKeycode) as u16;
                if let Some(usage) = macos_keycode_to_usage(code) {
                    out[0] = Some(Input::Key {
                        usage,
                        down: ty == kCGEventKeyDown,
                        repeat: CGEventGetIntegerValueField(e, kCGKeyboardEventAutorepeat) != 0,
                    });
                }
            }
            kCGEventFlagsChanged => {
                let code = CGEventGetIntegerValueField(e, kCGKeyboardEventKeycode) as u16;
                let flags = CGEventGetFlags(e);
                let mask = match code {
                    0x3B => NX_DEVICELCTLKEYMASK,
                    0x38 => NX_DEVICELSHIFTKEYMASK,
                    0x3C => NX_DEVICERSHIFTKEYMASK,
                    0x37 => NX_DEVICELCMDKEYMASK,
                    0x36 => NX_DEVICERCMDKEYMASK,
                    0x3A => NX_DEVICELALTKEYMASK,
                    0x3D => NX_DEVICERALTKEYMASK,
                    0x3E => NX_DEVICERCTLKEYMASK,
                    0x39 => {
                        // Caps Lock: one event per press → tap it on the target.
                        let usage = oc_hid::usage::key::CAPS_LOCK;
                        out[0] = Some(Input::Key { usage, down: true, repeat: false });
                        out[1] = Some(Input::Key { usage, down: false, repeat: false });
                        return;
                    }
                    _ => return, // Fn/Globe and unknown: no HID usage
                };
                if let Some(usage) = macos_keycode_to_usage(code) {
                    out[0] = Some(Input::Key { usage, down: flags & mask != 0, repeat: false });
                }
            }
            kCGEventScrollWheel => {
                let continuous = CGEventGetIntegerValueField(e, kCGScrollWheelEventIsContinuous) != 0;
                let (v, h) = if continuous {
                    // Trackpad / Magic Mouse: pixel deltas → wheel ticks (fractions accumulate in the engine).
                    (
                        CGEventGetDoubleValueField(e, kCGScrollWheelEventPointDeltaAxis1) / 12.0,
                        CGEventGetDoubleValueField(e, kCGScrollWheelEventPointDeltaAxis2) / 12.0,
                    )
                } else {
                    (
                        CGEventGetDoubleValueField(e, kCGScrollWheelEventFixedPtDeltaAxis1),
                        CGEventGetDoubleValueField(e, kCGScrollWheelEventFixedPtDeltaAxis2),
                    )
                };
                // macOS: +axis2 = scroll left; HID AC Pan: + = right.
                out[0] = Some(Input::Scroll { v, h: -h });
            }
            NX_SYSDEFINED => {
                if let Some((usage, down)) = decode_media_key(e) {
                    out[0] = Some(Input::Consumer { usage, down });
                }
            }
            _ => {}
        }
    }
}

#[repr(C)]
struct OpaqueCGEvent {
    _priv: [u8; 0],
}

// SAFETY: matches `CGEventRef` = `struct __CGEvent *`.
unsafe impl RefEncode for OpaqueCGEvent {
    const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("__CGEvent", &[]));
}

/// NX_SYSDEFINED subtype 8 carries media keys in NSEvent.data1:
/// key code in the high 16 bits, state (0xA down / 0xB up) in bits 8..15.
fn decode_media_key(e: CGEventRef) -> Option<(u16, bool)> {
    objc2::rc::autoreleasepool(|_| unsafe {
        let ns: Option<Retained<AnyObject>> =
            msg_send![class!(NSEvent), eventWithCGEvent: e as *mut OpaqueCGEvent];
        let ns = ns?;
        let subtype: i16 = msg_send![&*ns, subtype];
        if subtype != 8 {
            return None;
        }
        let data1: isize = msg_send![&*ns, data1];
        let code = ((data1 as usize & 0xFFFF_0000) >> 16) as u32;
        let state = ((data1 as usize & 0xFF00) >> 8) as u32;
        let down = match state {
            0x0A => true,
            0x0B => false,
            _ => return None,
        };
        let usage = match code {
            0 => consumer::VOLUME_UP,
            1 => consumer::VOLUME_DOWN,
            2 => consumer::BRIGHTNESS_UP,
            3 => consumer::BRIGHTNESS_DOWN,
            7 => consumer::MUTE,
            16 => consumer::PLAY_PAUSE,
            17 | 19 => consumer::SCAN_NEXT,
            18 | 20 => consumer::SCAN_PREVIOUS,
            _ => return None,
        };
        Some((usage, down))
    })
}
