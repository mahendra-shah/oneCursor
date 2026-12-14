//! macOS backends for oneCursor.
//!
//! Everything here runs on the main thread: CoreBluetooth delegates are delivered
//! on the main queue, and the event tap plus timers are main-run-loop sources.
//! One thread means no locks on the input path and no reordering.
#![cfg(target_os = "macos")]

pub mod classic;
pub mod cursor;
pub mod arrange;
pub mod clipboard;
pub mod feedback;
mod ffi;
pub mod fx;
pub mod login;
pub mod logo;
pub mod notice;
pub(crate) mod paint;
pub mod paired;
pub mod peripheral;
pub mod perms;
pub mod runloop;
pub mod sheet;
pub mod tap;
pub mod ui;
