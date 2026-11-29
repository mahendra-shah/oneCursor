//! Privacy permission checks (TCC).

use crate::ffi::*;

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
