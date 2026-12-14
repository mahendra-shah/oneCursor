//! Real names for the devices that connect to oneCursor.
//!
//! A phone connecting to oneCursor's keyboard/mouse service is only an anonymous id
//! to the peripheral side of CoreBluetooth. The central side knows the same device by
//! the same id, with its name ("mahendra's iPhone", "Redmi 13C 5G"): ask it.

use objc2::rc::Retained;
use objc2::AllocAnyThread;
use objc2_core_bluetooth::{CBCentralManager, CBManagerState};
use objc2_foundation::{NSArray, NSString, NSUUID};

/// What kind of device a name suggests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Guess {
    Iphone,
    Ipad,
    Android,
    AndroidTablet,
    /// Windows' default names ("LAPTOP-8F2K1", "DESKTOP-…"), MacBooks, Chromebooks.
    Computer,
    Unknown,
}

/// Guess the kind from a device name when obvious.
pub fn guess(name: &str) -> Guess {
    let n = name.to_lowercase();
    if n.contains("iphone") {
        Guess::Iphone
    } else if n.contains("ipad") {
        Guess::Ipad
    } else if ["galaxy tab", "pixel tablet", "redmi pad", "xiaomi pad", "oneplus pad", "lenovo tab"]
        .iter()
        .any(|w| n.contains(w))
    {
        Guess::AndroidTablet
    } else if [
        "redmi", "poco", "xiaomi", "pixel ", "galaxy ", "samsung", "sm-", "moto ", "oneplus",
        "realme", "oppo ", "vivo ", "nothing phone", "android",
    ]
    .iter()
    .any(|w| n.contains(w))
        || n == "pixel"
    {
        Guess::Android
    } else if n.starts_with("laptop-")
        || n.starts_with("desktop-")
        || ["laptop", "macbook", "chromebook", "thinkpad", "surface"].iter().any(|w| n.contains(w))
    {
        Guess::Computer
    } else {
        Guess::Unknown
    }
}

/// Looks names up through a central manager that never scans or connects.
pub struct Names {
    manager: Retained<CBCentralManager>,
}

impl Default for Names {
    fn default() -> Self {
        Self::new()
    }
}

impl Names {
    pub fn new() -> Self {
        let manager = unsafe { CBCentralManager::initWithDelegate_queue(CBCentralManager::alloc(), None, None) };
        Self { manager }
    }

    /// The name macOS knows for the device with this Bluetooth id, once Bluetooth is up.
    pub fn name_of(&self, id: &str) -> Option<String> {
        if unsafe { self.manager.state() } != CBManagerState::PoweredOn {
            return None;
        }
        let uuid = NSUUID::initWithUUIDString(NSUUID::alloc(), &NSString::from_str(id))?;
        let found = unsafe { self.manager.retrievePeripheralsWithIdentifiers(&NSArray::from_retained_slice(&[uuid])) };
        found.firstObject().and_then(|p| unsafe { p.name() }).map(|n| n.to_string()).filter(|n| !n.is_empty())
    }

    /// Every Bluetooth LE device linked to this Mac right now, as (id, name), sorted.
    /// Diagnostics: shows whether a phone reached the Mac at all, whatever it then did.
    pub fn linked(&self) -> Vec<(String, String)> {
        if unsafe { self.manager.state() } != CBManagerState::PoweredOn {
            return Vec::new();
        }
        let services: Vec<Retained<objc2_core_bluetooth::CBUUID>> =
            ["1800", "1801", "180A"].iter().map(|u| unsafe { objc2_core_bluetooth::CBUUID::UUIDWithString(&NSString::from_str(u)) }).collect();
        let found = unsafe { self.manager.retrieveConnectedPeripheralsWithServices(&NSArray::from_retained_slice(&services)) };
        let mut v: Vec<(String, String)> = found
            .iter()
            .map(|p| unsafe { (p.identifier().UUIDString().to_string(), p.name().map(|n| n.to_string()).unwrap_or_default()) })
            .collect();
        v.sort();
        v.dedup();
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_names_are_recognised() {
        assert_eq!(guess("mahendra’s iPhone"), Guess::Iphone);
        assert_eq!(guess("iPhone"), Guess::Iphone);
        assert_eq!(guess("Mahendra's iPad Pro"), Guess::Ipad);
        assert_eq!(guess("Redmi 13C 5G"), Guess::Android);
        assert_eq!(guess("Galaxy A04e"), Guess::Android);
        assert_eq!(guess("Samsung SM-A042F"), Guess::Android);
        assert_eq!(guess("moto a10"), Guess::Android);
        assert_eq!(guess("Galaxy Tab S9"), Guess::AndroidTablet);
        assert_eq!(guess("Pixel 9"), Guess::Android);
        assert_eq!(guess("LAPTOP-8F2K1QX"), Guess::Computer);
        assert_eq!(guess("DESKTOP-4N2B7"), Guess::Computer);
        assert_eq!(guess("Priya's MacBook Air"), Guess::Computer);
        assert_eq!(guess("Living Room Display"), Guess::Unknown);
    }
}
