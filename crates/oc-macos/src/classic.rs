//! Classic Bluetooth keyboard + mouse (HID over L2CAP), for Android.
//!
//! Many Android phones pair with a Mac over *classic* Bluetooth and never use
//! oneCursor's Bluetooth LE HID service. For them oneCursor publishes a classic HID
//! service record and, once such a phone is linked, opens the HID control (PSM 0x11)
//! and interrupt (PSM 0x13) channels **from the Mac**, the way a keyboard reconnects
//! to its host. (Channels the phone opens itself time out in macOS's own HID host.)
//! Reports then travel as HIDP DATA frames: `0xA1, report id, payload`.
//!
//! Hosts appear to the app as peers named `classic:<address>`; the peripheral
//! module routes sends and readiness for those here.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{class, define_class, msg_send, DefinedClass, MainThreadOnly, Message};
use objc2_foundation::{MainThreadMarker, NSArray, NSData, NSDictionary, NSNumber, NSObject, NSObjectProtocol, NSString};
use oc_hid::descriptor::{Topology, MAX_REPORT_MAP};
use oc_hid::Report;

#[link(name = "IOBluetooth", kind = "framework")]
unsafe extern "C" {}

pub const PREFIX: &str = "classic:";

/// A classic host's type, from its Bluetooth class of device.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ClassicKind {
    Phone,
    Tablet,
    Computer,
}

/// What the app hears about classic hosts (by address).
pub enum ClassicEvent {
    Up(String),
    Down(String),
}

struct Link {
    control: Option<Retained<AnyObject>>,
    interrupt: Option<Retained<AnyObject>>,
    ready: bool,
    since: Instant,
}

#[derive(Default)]
struct State {
    links: BTreeMap<String, Link>,
    /// When we last tried each address.
    tried: BTreeMap<String, Instant>,
    /// Addresses the app knows as devices (reconnected to from the Mac).
    known: BTreeSet<String>,
}

pub struct DelegateIvars {
    st: RefCell<State>,
    emit: Box<dyn Fn(ClassicEvent)>,
}

fn addr_of(dev: &AnyObject) -> String {
    let a: Option<Retained<NSString>> = unsafe { msg_send![dev, addressString] };
    a.map(|s| s.to_string().to_lowercase()).unwrap_or_default()
}

fn psm_of(ch: &AnyObject) -> u16 {
    unsafe { msg_send![ch, PSM] }
}

fn device_of(ch: &AnyObject) -> Option<Retained<AnyObject>> {
    unsafe { msg_send![ch, device] }
}

define_class!(
    // SAFETY: NSObject subclass used as IOBluetooth delegate/target; no Drop impl.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[name = "OCClassicHid"]
    #[ivars = DelegateIvars]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    impl Delegate {
        /// A classic link just came up (any device): if it's an Android-type host,
        /// open the HID channels right away, before the phone gives up on the link.
        #[unsafe(method(deviceConnected:device:))]
        fn device_connected(&self, _note: &AnyObject, dev: &AnyObject) {
            if is_candidate(dev) {
                self.open_channels(dev);
            }
        }

        /// `openConnection:` target callback.
        #[unsafe(method(connectionComplete:status:))]
        fn connection_complete(&self, dev: &AnyObject, status: i32) {
            if status == 0 {
                self.open_channels(dev);
            }
        }

        #[unsafe(method(l2capChannelOpenComplete:status:))]
        fn open_complete(&self, ch: &AnyObject, status: i32) {
            let Some(dev) = device_of(ch) else { return };
            let addr = addr_of(&dev);
            if status != 0 {
                self.drop_link(&addr);
                return;
            }
            match psm_of(ch) {
                0x11 => {
                    // Control is up; now the interrupt channel, which carries the reports.
                    let mut out: Option<Retained<AnyObject>> = None;
                    let r: i32 = unsafe { msg_send![&*dev, openL2CAPChannelAsync: &mut out, withPSM: 0x13u16, delegate: self] };
                    if r != 0 {
                        self.drop_link(&addr);
                    } else if let Some(l) = self.ivars().st.borrow_mut().links.get_mut(&addr) {
                        l.interrupt = out;
                    }
                }
                0x13 => {
                    let up = match self.ivars().st.borrow_mut().links.get_mut(&addr) {
                        Some(l) if !l.ready => {
                            l.ready = true;
                            true
                        }
                        _ => false,
                    };
                    if up {
                        (self.ivars().emit)(ClassicEvent::Up(addr));
                    }
                }
                _ => {}
            }
        }

        #[unsafe(method(l2capChannelData:data:length:))]
        fn data(&self, ch: &AnyObject, data: *const u8, len: usize) {
            if psm_of(ch) != 0x11 || data.is_null() || len == 0 {
                return;
            }
            // HIDP control: acknowledge SET_* with a successful handshake, answer the
            // protocol/idle questions, decline anything else; HID_CONTROL needs no reply.
            let h = unsafe { *data };
            let mut reply: Vec<u8> = match h >> 4 {
                0x1 => return,
                0x5 | 0x7 | 0x9 => vec![0x00],
                0x6 => vec![0xA0, 0x01],
                0x8 => vec![0xA0, 0x00],
                _ => vec![0x03],
            };
            let _: i32 = unsafe { msg_send![ch, writeSync: reply.as_mut_ptr() as *mut std::ffi::c_void, length: reply.len() as u16] };
        }

        #[unsafe(method(l2capChannelClosed:))]
        fn closed(&self, ch: &AnyObject) {
            if let Some(dev) = device_of(ch) {
                self.drop_link(&addr_of(&dev));
            }
        }
    }
);

impl Delegate {
    fn open_channels(&self, dev: &AnyObject) {
        let addr = addr_of(dev);
        if self.ivars().st.borrow().links.contains_key(&addr) {
            return;
        }
        let mut out: Option<Retained<AnyObject>> = None;
        let r: i32 = unsafe { msg_send![dev, openL2CAPChannelAsync: &mut out, withPSM: 0x11u16, delegate: self] };
        if r == 0 {
            self.ivars().st.borrow_mut().links.insert(addr, Link { control: out, interrupt: None, ready: false, since: Instant::now() });
        }
    }

    /// Forget a link (closing whatever channel is still open); tell the app if it was up.
    fn drop_link(&self, addr: &str) {
        let link = self.ivars().st.borrow_mut().links.remove(addr);
        let Some(link) = link else { return };
        for ch in [link.interrupt, link.control].into_iter().flatten() {
            let _: i32 = unsafe { msg_send![&*ch, closeChannel] };
        }
        if link.ready {
            (self.ivars().emit)(ClassicEvent::Down(addr.to_string()));
        }
    }
}

/// Classic Bluetooth HID for hosts that don't use Bluetooth LE HID.
pub struct ClassicHid {
    delegate: Retained<Delegate>,
    record: Option<Retained<AnyObject>>,
    _connect_note: Option<Retained<AnyObject>>,
}

fn any<T: Message>(r: Retained<T>) -> Retained<AnyObject> {
    // SAFETY: every Objective-C object is an AnyObject.
    unsafe { Retained::cast_unchecked(r) }
}

fn uuid16(v: u16) -> Retained<AnyObject> {
    any(NSData::with_bytes(&v.to_be_bytes()))
}

fn typed(kind: i64, size: Option<i64>, value: Retained<AnyObject>) -> Retained<AnyObject> {
    let t = NSString::from_str("DataElementType");
    let s = NSString::from_str("DataElementSize");
    let v = NSString::from_str("DataElementValue");
    let kind = any(NSNumber::new_i64(kind));
    match size {
        Some(n) => {
            let n = any(NSNumber::new_i64(n));
            any(NSDictionary::from_slices(&[&*t, &*s, &*v], &[&*kind, &*n, &*value]))
        }
        None => any(NSDictionary::from_slices(&[&*t, &*v], &[&*kind, &*value])),
    }
}

fn uint(v: i64, size: i64) -> Retained<AnyObject> {
    typed(1, Some(size), any(NSNumber::new_i64(v)))
}

fn boolean(b: bool) -> Retained<AnyObject> {
    typed(5, Some(1), any(NSNumber::new_i64(b as i64)))
}

fn seq(items: Vec<Retained<AnyObject>>) -> Retained<AnyObject> {
    any(NSArray::from_retained_slice(&items))
}

fn text(s: &str) -> Retained<AnyObject> {
    any(NSString::from_str(s))
}

/// The SDP record: a combined keyboard/mouse on PSM 0x11/0x13 with our report map.
fn sdp_record() -> Retained<AnyObject> {
    let mut map = [0u8; MAX_REPORT_MAP];
    let n = Topology::Composite.write_report_map(&mut map);
    let descriptor = typed(4, None, any(NSData::with_bytes(&map[..n])));
    let l2cap = |psm: i64| seq(vec![seq(vec![uuid16(0x0100), uint(psm, 2)]), seq(vec![uuid16(0x0011)])]);
    let entries: Vec<(&str, Retained<AnyObject>)> = vec![
        ("0001", seq(vec![uuid16(0x1124)])),
        ("0004", l2cap(0x11)),
        ("0005", seq(vec![uuid16(0x1002)])),
        ("0006", seq(vec![uint(0x656E, 2), uint(0x006A, 2), uint(0x0100, 2)])),
        ("0009", seq(vec![seq(vec![uuid16(0x1124), uint(0x0101, 2)])])),
        ("000D", seq(vec![l2cap(0x13)])),
        ("0100", text("oneCursor")),
        ("0101", text("Keyboard and mouse")),
        ("0102", text("oneCursor")),
        ("0201", uint(0x0111, 2)),
        ("0202", uint(0xC0, 1)),
        ("0203", uint(0, 1)),
        ("0204", boolean(true)),
        ("0205", boolean(true)),
        ("0206", seq(vec![seq(vec![uint(0x22, 1), descriptor])])),
        ("0207", seq(vec![seq(vec![uint(0x0409, 2), uint(0x0100, 2)])])),
        ("0209", boolean(true)),
        ("020A", boolean(true)),
        ("020C", uint(0x0C80, 2)),
        ("020D", boolean(true)),
        ("020E", boolean(true)),
    ];
    let keys: Vec<Retained<NSString>> = entries.iter().map(|(k, _)| NSString::from_str(k)).collect();
    let key_refs: Vec<&NSString> = keys.iter().map(|k| &**k).collect();
    let val_refs: Vec<&AnyObject> = entries.iter().map(|(_, v)| &**v).collect();
    any(NSDictionary::from_slices(&key_refs, &val_refs))
}

/// A phone or tablet that isn't Apple's (iPhone/iPad use Bluetooth LE HID).
fn is_candidate(d: &AnyObject) -> bool {
    let name: Option<Retained<NSString>> = unsafe { msg_send![d, name] };
    let lower = name.map(|n| n.to_string().to_lowercase()).unwrap_or_default();
    let major: u32 = unsafe { msg_send![d, deviceClassMajor] };
    (major == 0x02 || major == 0x01) && !(lower.contains("iphone") || lower.contains("ipad") || lower.contains("mac"))
}

/// Paired devices that can be classic HID hosts for us: phones and tablets that
/// aren't Apple's (iPhone/iPad use Bluetooth LE HID). (address, name, linked now).
fn candidates() -> Vec<(String, String, bool)> {
    let arr: Option<Retained<NSArray<AnyObject>>> = unsafe { msg_send![class!(IOBluetoothDevice), pairedDevices] };
    let Some(arr) = arr else { return Vec::new() };
    arr.iter()
        .filter_map(|d| {
            let name: Option<Retained<NSString>> = unsafe { msg_send![&*d, name] };
            let name = name.map(|n| n.to_string()).unwrap_or_default();
            let major: u32 = unsafe { msg_send![&*d, deviceClassMajor] };
            let lower = name.to_lowercase();
            let apple = lower.contains("iphone") || lower.contains("ipad") || lower.contains("mac");
            let connected: bool = unsafe { msg_send![&*d, isConnected] };
            ((major == 0x02 || major == 0x01) && !apple).then(|| (addr_of(&d), name, connected))
        })
        .collect()
}

fn device(addr: &str) -> Option<Retained<AnyObject>> {
    let ns = NSString::from_str(addr);
    unsafe { msg_send![class!(IOBluetoothDevice), deviceWithAddressString: &*ns] }
}

impl ClassicHid {
    pub fn new(mtm: MainThreadMarker, emit: impl Fn(ClassicEvent) + 'static) -> Self {
        let delegate = Delegate::alloc(mtm).set_ivars(DelegateIvars { st: RefCell::new(State::default()), emit: Box::new(emit) });
        let delegate: Retained<Delegate> = unsafe { msg_send![super(delegate), init] };
        let record: Option<Retained<AnyObject>> =
            unsafe { msg_send![class!(IOBluetoothSDPServiceRecord), publishedServiceRecordWithDictionary: &*sdp_record()] };
        let connect_note: Option<Retained<AnyObject>> = unsafe {
            msg_send![class!(IOBluetoothDevice), registerForConnectNotifications: &*delegate, selector: objc2::sel!(deviceConnected:device:)]
        };
        Self { delegate, record, _connect_note: connect_note }
    }

    /// Whether macOS accepted the HID service record.
    pub fn published(&self) -> bool {
        self.record.is_some()
    }

    /// Addresses the app has registered as devices: reconnect to them from the Mac.
    pub fn set_known(&self, known: BTreeSet<String>) {
        self.delegate.ivars().st.borrow_mut().known = known;
    }

    /// Call every few seconds: open HID channels to linked candidates, and reconnect
    /// to known ones that aren't linked.
    pub fn tick(&self) {
        // A half-open attempt the phone never answered blocks every retry: give up on it.
        let stale: Vec<String> = {
            let st = self.delegate.ivars().st.borrow();
            st.links.iter().filter(|(_, l)| !l.ready && l.since.elapsed().as_secs_f64() > 8.0).map(|(a, _)| a.clone()).collect()
        };
        for a in stale {
            self.delegate.drop_link(&a);
            self.delegate.ivars().st.borrow_mut().tried.remove(&a);
        }
        for (addr, _name, connected) in candidates() {
            let (busy, known, recent) = {
                let st = self.delegate.ivars().st.borrow();
                let recent = st.tried.get(&addr).is_some_and(|t| t.elapsed().as_secs_f64() < 6.0);
                (st.links.contains_key(&addr), st.known.contains(&addr), recent)
            };
            if busy || recent || (!connected && !known) {
                continue;
            }
            self.delegate.ivars().st.borrow_mut().tried.insert(addr.clone(), Instant::now());
            let Some(dev) = device(&addr) else { continue };
            if connected {
                self.delegate.open_channels(&dev);
            } else {
                let _: i32 = unsafe { msg_send![&*dev, openConnection: &*self.delegate] };
            }
        }
    }

    pub fn is_ready(&self, addr: &str) -> bool {
        self.delegate.ivars().st.borrow().links.get(addr).is_some_and(|l| l.ready)
    }

    /// Send one report as a HIDP DATA frame on the interrupt channel.
    pub fn send(&self, addr: &str, report: &Report) -> bool {
        let ch = match self.delegate.ivars().st.borrow().links.get(addr) {
            Some(l) if l.ready => l.interrupt.clone(),
            _ => None,
        };
        let Some(ch) = ch else { return false };
        let mut buf = [0u8; 8];
        let payload = report.encode_for(Topology::Composite, &mut buf);
        let mut frame = Vec::with_capacity(payload.len() + 2);
        frame.push(0xA1);
        frame.push(report.id() as u8);
        frame.extend_from_slice(payload);
        let r: i32 = unsafe {
            msg_send![&*ch, writeAsync: frame.as_mut_ptr() as *mut std::ffi::c_void, length: frame.len() as u16, refcon: std::ptr::null_mut::<std::ffi::c_void>()]
        };
        r == 0
    }

    /// What the host is, from the class it announces: phone (0x02), or computer
    /// (0x01) whose minor class 7 is a tablet. Android tablets announce the latter.
    pub fn kind_of(addr: &str) -> Option<ClassicKind> {
        let d = device(addr)?;
        let major: u32 = unsafe { msg_send![&*d, deviceClassMajor] };
        let minor: u32 = unsafe { msg_send![&*d, deviceClassMinor] };
        match (major, minor) {
            (0x02, _) => Some(ClassicKind::Phone),
            (0x01, 0x07) => Some(ClassicKind::Tablet),
            (0x01, _) => Some(ClassicKind::Computer),
            _ => None,
        }
    }

    /// The device's name in the Mac's Bluetooth list ("Redmi 13C 5G").
    pub fn name_of(addr: &str) -> Option<String> {
        let name: Option<Retained<NSString>> = device(addr).and_then(|d| unsafe { msg_send![&*d, name] });
        name.map(|n| n.to_string()).filter(|n| !n.is_empty())
    }
}
