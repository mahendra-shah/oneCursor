//! oneCursor HID layer: report descriptors, report packing and key-position tables.
//!
//! `no_std` so the same crate can later run on the bridge-dongle firmware.
//!
//! HID-over-GATT note: report payloads sent in notifications do **not** include the
//! report ID byte. The ID is conveyed by each Report characteristic's Report
//! Reference descriptor (0x2908) instead.
#![no_std]

pub mod check;
pub mod descriptor;
pub mod keymap;
pub mod report;
pub mod usage;

pub use report::{AbsoluteReport, ConsumerReport, KeyboardReport, MouseReport, Report, ReportId};
