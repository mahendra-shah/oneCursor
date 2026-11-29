//! Main run loop helpers: repeating timers, run/stop, signal flag.

use crate::ffi::*;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};

pub struct Timer {
    raw: CFRunLoopTimerRef,
    _callback: Box<Box<dyn FnMut()>>,
}

unsafe extern "C" fn timer_trampoline(_t: CFRunLoopTimerRef, info: *mut c_void) {
    let cb = unsafe { &mut *(info as *mut Box<dyn FnMut()>) };
    cb();
}

impl Timer {
    /// Repeating timer on the main run loop (common modes). Starts running immediately
    /// unless `start_paused`.
    pub fn new(interval_s: f64, start_paused: bool, callback: impl FnMut() + 'static) -> Self {
        let mut boxed: Box<Box<dyn FnMut()>> = Box::new(Box::new(callback));
        let mut ctx = CFRunLoopTimerContext {
            version: 0,
            info: (&mut *boxed) as *mut Box<dyn FnMut()> as *mut c_void,
            retain: std::ptr::null(),
            release: std::ptr::null(),
            copy_description: std::ptr::null(),
        };
        unsafe {
            let now = CFAbsoluteTimeGetCurrent();
            let first = if start_paused { now + 1.0e9 } else { now + interval_s };
            let raw = CFRunLoopTimerCreate(
                std::ptr::null(),
                first,
                interval_s,
                0,
                0,
                timer_trampoline,
                &mut ctx,
            );
            CFRunLoopAddTimer(CFRunLoopGetMain(), raw, kCFRunLoopCommonModes);
            Self { raw, _callback: boxed }
        }
    }

    pub fn pause(&self) {
        unsafe { CFRunLoopTimerSetNextFireDate(self.raw, CFAbsoluteTimeGetCurrent() + 1.0e9) }
    }

    pub fn resume(&self) {
        unsafe { CFRunLoopTimerSetNextFireDate(self.raw, CFAbsoluteTimeGetCurrent()) }
    }

    /// Fire once `secs` from now (the next fire replaces any earlier schedule).
    pub fn fire_in(&self, secs: f64) {
        unsafe { CFRunLoopTimerSetNextFireDate(self.raw, CFAbsoluteTimeGetCurrent() + secs.max(0.0)) }
    }

    /// Copyable handle so the timer's own callback can pause it. Valid while the
    /// `Timer` is alive (the callback cannot outlive it).
    pub fn handle(&self) -> TimerHandle {
        TimerHandle(self.raw)
    }
}

#[derive(Clone, Copy)]
pub struct TimerHandle(CFRunLoopTimerRef);

impl TimerHandle {
    pub fn pause(self) {
        unsafe { CFRunLoopTimerSetNextFireDate(self.0, CFAbsoluteTimeGetCurrent() + 1.0e9) }
    }

    pub fn resume(self) {
        unsafe { CFRunLoopTimerSetNextFireDate(self.0, CFAbsoluteTimeGetCurrent()) }
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        unsafe {
            CFRunLoopTimerInvalidate(self.raw);
            CFRelease(self.raw as CFTypeRef);
        }
    }
}

pub fn run() {
    unsafe { CFRunLoopRun() }
}

pub fn stop() {
    unsafe { CFRunLoopStop(CFRunLoopGetMain()) }
}

static TERMINATE: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_sig: i32) {
    TERMINATE.store(true, Ordering::SeqCst);
}

/// Route SIGINT/SIGTERM to a flag the app polls, so shutdown can release keys first.
pub fn install_signal_flag() {
    unsafe {
        let h = on_signal as extern "C" fn(i32) as usize;
        signal(2, h);
        signal(15, h);
    }
}

pub fn terminate_requested() -> bool {
    TERMINATE.load(Ordering::SeqCst)
}

struct Once(Option<Box<dyn FnOnce()>>);

unsafe extern "C" fn once_trampoline(t: CFRunLoopTimerRef, info: *mut c_void) {
    let mut once = unsafe { Box::from_raw(info as *mut Once) };
    if let Some(f) = once.0.take() {
        f();
    }
    unsafe { CFRelease(t as CFTypeRef) };
}

/// Run `f` once on the main run loop after `delay_s` seconds. Used to step outside
/// the current callback (e.g. show a modal alert without holding app state).
pub fn after(delay_s: f64, f: impl FnOnce() + 'static) {
    let info = Box::into_raw(Box::new(Once(Some(Box::new(f))))) as *mut c_void;
    let mut ctx = CFRunLoopTimerContext {
        version: 0,
        info,
        retain: std::ptr::null(),
        release: std::ptr::null(),
        copy_description: std::ptr::null(),
    };
    unsafe {
        let t = CFRunLoopTimerCreate(
            std::ptr::null(),
            CFAbsoluteTimeGetCurrent() + delay_s,
            0.0,
            0,
            0,
            once_trampoline,
            &mut ctx,
        );
        CFRunLoopAddTimer(CFRunLoopGetMain(), t, kCFRunLoopCommonModes);
    }
}

/// Run `f` in its own autorelease pool, so temporary AppKit objects it creates are
/// freed when it returns rather than at the end of the run-loop pass.
pub fn pool<R>(f: impl FnOnce() -> R) -> R {
    objc2::rc::autoreleasepool(|_| f())
}
