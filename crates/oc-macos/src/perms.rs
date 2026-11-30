//! Privacy permission checks (TCC).

use crate::ffi::*;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{class, msg_send};
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString};

#[derive(Debug, Clone, Copy)]
pub struct Permissions {
    /// Accessibility: required for an event tap that can swallow events.
    pub accessibility: bool,
    /// Input Monitoring: required to observe keyboard events.
    pub input_monitoring: bool,
}

pub fn check() -> Permissions {
    unsafe {
        Permissions {
            accessibility: AXIsProcessTrusted() != 0 || CGPreflightPostEventAccess(),
            input_monitoring: CGPreflightListenEventAccess(),
        }
    }
}

/// Ask macOS to show the permission prompts (no-op if already granted).
pub fn request() {
    unsafe {
        if !CGPreflightListenEventAccess() {
            CGRequestListenEventAccess();
        }
        if !CGPreflightPostEventAccess() {
            CGRequestPostEventAccess();
        }
    }
}

/// Secure Event Input (password fields, some terminals) hides keystrokes from
/// event taps — keys would silently go to the local app.
pub fn secure_input_enabled() -> bool {
    unsafe { IsSecureEventInputEnabled() != 0 }
}

/// The app holding secure input on, if macOS says: (name, bundle id). Read from
/// the I/O registry's console users (the session dictionary from CoreGraphics
/// reports whichever process touched secure input last, not the holder).
pub fn secure_input_owner() -> Option<(String, String)> {
    let users = unsafe {
        let root = IORegistryGetRootEntry(0);
        let key = NSString::from_str("IOConsoleUsers");
        let v = IORegistryEntryCreateCFProperty(root, &*key as *const NSString as CFStringRef, std::ptr::null(), 0);
        IOObjectRelease(root);
        v
    };
    if users.is_null() {
        return None;
    }
    // SAFETY: a +1 CFArray of CFDictionaries, toll-free bridged; Retained releases it.
    let users: Retained<NSArray<NSDictionary<NSString, AnyObject>>> = unsafe { Retained::from_raw(users as *mut _)? };
    let key = NSString::from_str("kCGSSessionSecureInputPID");
    let on_console = NSString::from_str("kCGSSessionOnConsoleKey");
    let pid = users
        .iter()
        .filter(|u| u.objectForKey(&on_console).and_then(|v| v.downcast::<NSNumber>().ok()).is_some_and(|v| v.boolValue()))
        .find_map(|u| u.objectForKey(&key).and_then(|v| v.downcast::<NSNumber>().ok()).map(|n| n.intValue()))?;
    if pid <= 0 {
        return None;
    }
    let app: Option<Retained<AnyObject>> = unsafe { msg_send![class!(NSRunningApplication), runningApplicationWithProcessIdentifier: pid] };
    let app = app?;
    let name: Option<Retained<NSString>> = unsafe { msg_send![&*app, localizedName] };
    let bundle: Option<Retained<NSString>> = unsafe { msg_send![&*app, bundleIdentifier] };
    Some((name?.to_string(), bundle.map(|b| b.to_string()).unwrap_or_default()))
}
