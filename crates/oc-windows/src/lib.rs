//! Windows backends for oneCursor.
//!
//! Threading (see `apps/onecursor/src/win`): one *core* thread owns the input hooks,
//! the engine and every report scheduler, and never draws; the main thread runs the
//! tray and the window. WinRT Bluetooth callbacks arrive on the thread pool and are
//! handed to the core thread as events. Nothing on the core thread ever waits on
//! Bluetooth, so a slow or vanished device can't stall the system pointer.
#![cfg(target_os = "windows")]

pub mod arrange;
pub mod canvas;
pub mod capture;
pub mod cursor;
pub mod display;
#[cfg(debug_assertions)]
pub mod drive;
pub mod feedback;
pub mod fx;
pub mod gfx;
pub mod keymap;
pub mod names;
pub mod paint;
pub mod peripheral;
pub mod screen;
pub mod sheet;
pub mod snapshot;
pub mod system;
pub mod touchpad;
pub mod tray;
mod uia;
pub mod window;
