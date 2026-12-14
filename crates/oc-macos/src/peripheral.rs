//! CoreBluetooth HID-over-GATT peripheral.
//!
//! Research findings applied (see SPEC.md §1.1, §6.2):
//! - SIG *service* UUIDs are published in expanded 128-bit form; the 16-bit
//!   form is rejected with `CBErrorUUIDNotAllowed`. Characteristics use 16-bit.
//! - Every HID attribute requires encryption, except Protocol Mode (hosts write
//!   it before pairing). Without encryption iOS subscribes but ignores input.
//! - All values are dynamic (served from read requests) so we control them.
//! - A baseline (all-zero) report is sent on every subscribe.
//! - Advertisement = short local name + HID service UUID only (≤31 bytes).

use oc_hid::descriptor::{Topology, HID_INFORMATION, MAX_REPORT_MAP, PNP_ID};
use oc_hid::report::{ABSOLUTE_LEN, CONSUMER_LEN, KEYBOARD_LEN, MOUSE_COMPACT_LEN, MOUSE_LEN};
use oc_hid::{Report, ReportId};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{define_class, msg_send, AllocAnyThread, DefinedClass, MainThreadOnly, Message};
use objc2_core_bluetooth::*;
use objc2_foundation::{
    MainThreadMarker, NSArray, NSData, NSDictionary, NSError, NSObject, NSObjectProtocol, NSString,
};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::panic::AssertUnwindSafe;
use std::rc::Rc;

#[derive(Clone, Debug)]
pub struct PeripheralConfig {
    pub local_name: String,
    pub topology: Topology,
    pub include_device_info: bool,
    pub include_battery: bool,
}

impl Default for PeripheralConfig {
    fn default() -> Self {
        Self {
            local_name: "oneCursor".into(),
            topology: Topology::Composite,
            include_device_info: true,
            include_battery: true,
        }
    }
}

#[derive(Clone, Debug)]
pub enum PeripheralEvent {
    State(&'static str),
    ServiceAdded { name: &'static str, error: Option<String> },
    ServiceBuildFailed { name: &'static str, reason: String },
    AdvertisingStarted { error: Option<String> },
    Subscribed { central: String, characteristic: &'static str, max_update_len: usize },
    Unsubscribed { central: String, characteristic: &'static str },
    Read { characteristic: &'static str, offset: usize },
    /// A host read the report map; it was given this layout (it uses it until it reconnects).
    LayoutServed { central: String, topology: Topology },
    Write { characteristic: &'static str, value: Vec<u8> },
    ReadyToUpdate,
    ClassicReadyToUpdate(String),
    ClassicLog(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendResult {
    Sent,
    /// Transmit queue full; wait for `ReadyToUpdate`.
    Busy,
    /// Nobody subscribed to this report.
    NotSubscribed,
}

type Callback = Rc<dyn Fn(PeripheralEvent)>;
type LayoutResolver = Rc<dyn Fn(&str) -> Option<Topology>>;

/// Layout for hosts the app hasn't identified: plain keyboard + relative mouse +
/// media keys, which every OS understands. (An absolute pointer in the map makes
/// Android treat the device as touch input and ignore mouse movement.)
pub const DEFAULT_LAYOUT: Topology = Topology::Composite;

struct Attr {
    name: &'static str,
    ch: Retained<CBMutableCharacteristic>,
    value: Vec<u8>,
}

pub struct State {
    cfg: PeripheralConfig,
    attrs: Vec<Attr>,
    services: Vec<(&'static str, Retained<CBMutableService>)>,
    pending_services: usize,
    advertising_requested: bool,
    /// 0 = compact advertisement (16-bit HID UUID), 1 = fallback (128-bit UUID, short name).
    adv_attempt: u8,
    subscribers: BTreeMap<&'static str, BTreeSet<String>>,
    centrals: BTreeMap<String, Retained<CBCentral>>,
    /// BLE hosts currently in HID Suspend (`control_point` = 0x00, screen locked).
    suspended: BTreeSet<String>,
    /// Report layout per host, chosen by the app; hosts not listed get `default_layout`.
    layouts: BTreeMap<String, Topology>,
    /// Optional fallback resolver for newly pairing peers before `adopt` populates `layouts`.
    layout_resolver: Option<LayoutResolver>,
    /// Layout each host was actually given (what it decodes our reports with).
    served: BTreeMap<String, Topology>,
    callback: Callback,
}

impl State {
    fn attr_name(&self, ch: &CBCharacteristic) -> Option<&'static str> {
        let p = ch as *const CBCharacteristic as *const u8;
        self.attrs
            .iter()
            .find(|a| (&*a.ch as *const CBMutableCharacteristic as *const u8) == p)
            .map(|a| a.name)
    }

    fn attr_mut(&mut self, name: &str) -> Option<&mut Attr> {
        self.attrs.iter_mut().find(|a| a.name == name)
    }

    fn attr(&self, name: &str) -> Option<&Attr> {
        self.attrs.iter().find(|a| a.name == name)
    }
}

pub struct Ivars {
    state: RefCell<State>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; Delegate does not implement Drop.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[name = "OCHidPeripheralDelegate"]
    #[ivars = Ivars]
    pub struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl CBPeripheralManagerDelegate for Delegate {
        #[unsafe(method(peripheralManagerDidUpdateState:))]
        fn did_update_state(&self, manager: &CBPeripheralManager) {
            let st = unsafe { manager.state() };
            let name = match st {
                CBManagerState::PoweredOn => "poweredOn",
                CBManagerState::PoweredOff => "poweredOff",
                CBManagerState::Unauthorized => "unauthorized (grant Bluetooth in System Settings > Privacy)",
                CBManagerState::Unsupported => "unsupported",
                CBManagerState::Resetting => "resetting",
                _ => "unknown",
            };
            self.emit(PeripheralEvent::State(name));
            if st == CBManagerState::PoweredOn && std::env::var("ONECURSOR_NO_RADIO").is_ok() {
                // Development aid: a copy taking pictures of the window stays off the air,
                // so it never competes with the copy that is running the user's devices.
                self.emit(PeripheralEvent::State("poweredOn"));
                self.emit(PeripheralEvent::ClassicLog("radio off (ONECURSOR_NO_RADIO): not advertising".into()));
            } else if st == CBManagerState::PoweredOn {
                self.publish(manager);
            } else {
                // Bluetooth off/reset (toggle, sleep/wake): CoreBluetooth discards our
                // services and every connection. Forget them so the next power-on
                // republishes from scratch, and report each subscriber as gone.
                self.teardown(manager);
            }
        }

        #[unsafe(method(peripheralManager:didAddService:error:))]
        fn did_add_service(&self, manager: &CBPeripheralManager, service: &CBService, error: Option<&NSError>) {
            let (name, start) = {
                let mut s = self.ivars().state.borrow_mut();
                let p = service as *const CBService as *const u8;
                let name = s
                    .services
                    .iter()
                    .find(|(_, sv)| (&**sv as *const CBMutableService as *const u8) == p)
                    .map(|(n, _)| *n)
                    .unwrap_or("?");
                s.pending_services = s.pending_services.saturating_sub(1);
                let start = s.pending_services == 0 && !s.advertising_requested;
                if start {
                    s.advertising_requested = true;
                }
                (name, start)
            };
            self.emit(PeripheralEvent::ServiceAdded { name, error: error.map(describe) });
            if start {
                self.start_advertising(manager);
            }
        }

        #[unsafe(method(peripheralManagerDidStartAdvertising:error:))]
        fn did_start_advertising(&self, manager: &CBPeripheralManager, error: Option<&NSError>) {
            let retry = error.is_some() && {
                let mut s = self.ivars().state.borrow_mut();
                s.advertising_requested = false;
                let first = s.adv_attempt == 0;
                s.adv_attempt = if first { 1 } else { 0 };
                first
            };
            self.emit(PeripheralEvent::AdvertisingStarted { error: error.map(describe) });
            if retry {
                self.ivars().state.borrow_mut().advertising_requested = true;
                self.start_advertising(manager);
            }
        }

        #[unsafe(method(peripheralManager:central:didSubscribeToCharacteristic:))]
        fn did_subscribe(&self, manager: &CBPeripheralManager, central: &CBCentral, ch: &CBCharacteristic) {
            let id = central_id(central);
            let max = unsafe { central.maximumUpdateValueLength() };
            let target = central.retain();
            let (name, baseline) = {
                let mut s = self.ivars().state.borrow_mut();
                let Some(name) = s.attr_name(ch) else { return };
                s.subscribers.entry(name).or_default().insert(id.clone());
                s.centrals.insert(id.clone(), target.clone());
                s.suspended.remove(&id);
                let baseline = s.attr(name).map(|a| (a.ch.clone(), zero_baseline(name, a.value.len())));
                (name, baseline)
            };
            // Some hosts stall until a first input report arrives: push a clean baseline
            // ONLY to the newly subscribing central (never broadcast held input to others).
            if let Some((c, v)) = baseline {
                let data = NSData::with_bytes(&v);
                let only = NSArray::from_retained_slice(&[target]);
                unsafe { manager.updateValue_forCharacteristic_onSubscribedCentrals(&data, &c, Some(&*only)) };
            }
            self.emit(PeripheralEvent::Subscribed { central: id, characteristic: name, max_update_len: max });
        }

        #[unsafe(method(peripheralManager:central:didUnsubscribeFromCharacteristic:))]
        fn did_unsubscribe(&self, _manager: &CBPeripheralManager, central: &CBCentral, ch: &CBCharacteristic) {
            let id = central_id(central);
            let name = {
                let mut s = self.ivars().state.borrow_mut();
                let Some(name) = s.attr_name(ch) else { return };
                if let Some(set) = s.subscribers.get_mut(name) {
                    set.remove(&id);
                }
                if name == "keyboard_input" {
                    s.suspended.remove(&id);
                }
                name
            };
            self.emit(PeripheralEvent::Unsubscribed { central: id, characteristic: name });
        }

        #[unsafe(method(peripheralManager:didReceiveReadRequest:))]
        fn did_receive_read(&self, manager: &CBPeripheralManager, request: &CBATTRequest) {
            let ch = unsafe { request.characteristic() };
            let offset = unsafe { request.offset() };
            let who = central_id(&*unsafe { request.central() });
            let resolved_fallback = {
                let s = self.ivars().state.borrow();
                if s.attr_name(&ch) == Some("report_map") && !s.layouts.contains_key(&who) {
                    s.layout_resolver.clone()
                } else {
                    None
                }
            }
            .and_then(|f| f(&who));

            let mut served = None;
            let (name, value) = {
                let mut s = self.ivars().state.borrow_mut();
                let name = s.attr_name(&ch);
                let value = if name == Some("report_map") {
                    // Each host gets the layout that suits it: iPhone/iPad the absolute
                    // pointer, everything else plain keyboard + mouse.
                    if let Some(topo) = resolved_fallback {
                        s.layouts.entry(who.clone()).or_insert(topo);
                    }
                    let topo = s.layouts.get(&who).copied().unwrap_or(DEFAULT_LAYOUT);
                    let mut map = [0u8; MAX_REPORT_MAP];
                    let n = topo.write_report_map(&mut map);
                    if offset == 0 {
                        s.served.insert(who.clone(), topo);
                        served = Some(topo);
                    }
                    Some(map[..n].to_vec())
                } else {
                    name.and_then(|n| s.attr(n)).map(|a| a.value.clone())
                };
                (name, value)
            };
            let result = match value {
                None => CBATTError::AttributeNotFound,
                Some(v) if offset > v.len() => CBATTError::InvalidOffset,
                Some(v) => {
                    let data = NSData::with_bytes(&v[offset..]);
                    unsafe { request.setValue(Some(&data)) };
                    CBATTError::Success
                }
            };
            unsafe { manager.respondToRequest_withResult(request, result) };
            if let Some(n) = name {
                self.emit(PeripheralEvent::Read { characteristic: n, offset });
            }
            if let Some(topology) = served {
                self.emit(PeripheralEvent::LayoutServed { central: who, topology });
            }
        }

        #[unsafe(method(peripheralManager:didReceiveWriteRequests:))]
        fn did_receive_writes(&self, manager: &CBPeripheralManager, requests: &NSArray<CBATTRequest>) {
            let mut events = Vec::new();
            for req in requests.to_vec() {
                let ch = unsafe { req.characteristic() };
                let who = central_id(&*unsafe { req.central() });
                let value = unsafe { req.value() }.map(|d| d.to_vec()).unwrap_or_default();
                let mut s = self.ivars().state.borrow_mut();
                if let Some(name) = s.attr_name(&ch) {
                    if name == "control_point" {
                        match value.first().copied() {
                            Some(0) => {
                                s.suspended.insert(who);
                            }
                            Some(1) => {
                                s.suspended.remove(&who);
                            }
                            _ => {}
                        }
                    }
                    if matches!(name, "protocol_mode" | "keyboard_output")
                        && let Some(a) = s.attr_mut(name) {
                            a.value = value.clone();
                        }
                    events.push(PeripheralEvent::Write { characteristic: name, value });
                }
            }
            if let Some(first) = requests.to_vec().first() {
                unsafe { manager.respondToRequest_withResult(first, CBATTError::Success) };
            }
            for e in events {
                self.emit(e);
            }
        }

        #[unsafe(method(peripheralManagerIsReadyToUpdateSubscribers:))]
        fn ready_to_update(&self, _manager: &CBPeripheralManager) {
            self.emit(PeripheralEvent::ReadyToUpdate);
        }
    }
);

fn describe(e: &NSError) -> String {
    format!("{} (code {})", e.localizedDescription(), e.code())
}

fn central_id(c: &CBCentral) -> String {
    unsafe { c.identifier() }.UUIDString().to_string()
}

/// Safe initial notification payload sent when a central subscribes to a characteristic:
/// all-zeroes for HID reports so held keys/clicks never replay, 100% for battery level.
fn zero_baseline(name: &str, len: usize) -> Vec<u8> {
    if name == "battery_level" {
        vec![100]
    } else {
        vec![0u8; len]
    }
}

fn uuid(s: &str) -> Retained<CBUUID> {
    unsafe { CBUUID::UUIDWithString(&NSString::from_str(s)) }
}

/// Expanded 128-bit form of a 16-bit SIG UUID (CoreBluetooth rejects the short form for services).
fn sig128(short: u16) -> String {
    format!("{short:08X}-0000-1000-8000-00805F9B34FB")
}

fn sig16(short: u16) -> String {
    format!("{short:04X}")
}

struct CharSpec {
    name: &'static str,
    uuid: u16,
    props: CBCharacteristicProperties,
    perms: CBAttributePermissions,
    value: Vec<u8>,
    report_ref: Option<[u8; 2]>,
}

impl Delegate {
    fn new(mtm: MainThreadMarker, cfg: PeripheralConfig, callback: Callback) -> Retained<Self> {
        let state = State {
            cfg,
            attrs: Vec::new(),
            services: Vec::new(),
            pending_services: 0,
            advertising_requested: false,
            adv_attempt: 0,
            subscribers: BTreeMap::new(),
            centrals: BTreeMap::new(),
            suspended: BTreeSet::new(),
            layouts: BTreeMap::new(),
            layout_resolver: None,
            served: BTreeMap::new(),
            callback,
        };
        let this = Self::alloc(mtm).set_ivars(Ivars { state: RefCell::new(state) });
        unsafe { msg_send![super(this), init] }
    }

    fn emit(&self, e: PeripheralEvent) {
        let cb = self.ivars().state.borrow().callback.clone();
        cb(e);
    }

    fn build_service(&self, name: &'static str, short: u16, specs: Vec<CharSpec>) -> Option<Retained<CBMutableService>> {
        let mut built = Vec::new();
        for spec in specs {
            let res = objc2::exception::catch(AssertUnwindSafe(|| unsafe {
                let ch = CBMutableCharacteristic::initWithType_properties_value_permissions(
                    CBMutableCharacteristic::alloc(),
                    &uuid(&sig16(spec.uuid)),
                    spec.props,
                    None,
                    spec.perms,
                );
                if let Some(rr) = spec.report_ref {
                    let data = NSData::with_bytes(&rr);
                    let d = CBMutableDescriptor::initWithType_value(
                        CBMutableDescriptor::alloc(),
                        &uuid(&sig16(0x2908)),
                        Some(&*data as &AnyObject),
                    );
                    let arr = NSArray::from_retained_slice(&[Retained::into_super(d)]);
                    ch.setDescriptors(Some(&arr));
                }
                ch
            }));
            match res {
                Ok(ch) => built.push((spec.name, ch, spec.value)),
                Err(ex) => {
                    let reason = ex.map(|e| format!("{e:?}")).unwrap_or_else(|| "unknown exception".into());
                    self.emit(PeripheralEvent::ServiceBuildFailed { name: spec.name, reason });
                    return None;
                }
            }
        }
        let service = unsafe {
            CBMutableService::initWithType_primary(CBMutableService::alloc(), &uuid(&sig128(short)), true)
        };
        let supers: Vec<Retained<CBCharacteristic>> =
            built.iter().map(|(_, c, _)| Retained::into_super(c.clone())).collect();
        unsafe { service.setCharacteristics(Some(&NSArray::from_retained_slice(&supers))) };

        let mut s = self.ivars().state.borrow_mut();
        for (n, ch, value) in built {
            s.attrs.push(Attr { name: n, ch, value });
        }
        s.services.push((name, service.clone()));
        Some(service)
    }

    fn teardown(&self, manager: &CBPeripheralManager) {
        let gone: Vec<(String, &'static str)> = {
            let mut s = self.ivars().state.borrow_mut();
            let gone = s
                .subscribers
                .iter()
                .flat_map(|(ch, set)| set.iter().map(move |c| (c.clone(), *ch)))
                .collect();
            s.subscribers.clear();
            s.centrals.clear();
            s.suspended.clear();
            s.attrs.clear();
            s.services.clear();
            s.served.clear();
            s.pending_services = 0;
            s.advertising_requested = false;
            s.adv_attempt = 0;
            gone
        };
        unsafe { manager.stopAdvertising() };
        unsafe { manager.removeAllServices() };
        for (central, characteristic) in gone {
            self.emit(PeripheralEvent::Unsubscribed { central, characteristic });
        }
    }

    fn publish(&self, manager: &CBPeripheralManager) {
        if !self.ivars().state.borrow().services.is_empty() {
            return; // already published (state can toggle on/off)
        }
        let cfg = self.ivars().state.borrow().cfg.clone();
        use CBAttributePermissions as P;
        use CBCharacteristicProperties as C;
        let enc_r = P::ReadEncryptionRequired;
        let enc_rw = P::ReadEncryptionRequired | P::WriteEncryptionRequired;

        let mut map = [0u8; MAX_REPORT_MAP];
        let n = cfg.topology.write_report_map(&mut map);

        let mut hid = vec![
            CharSpec { name: "hid_information", uuid: 0x2A4A, props: C::Read, perms: enc_r, value: HID_INFORMATION.to_vec(), report_ref: None },
            CharSpec { name: "report_map", uuid: 0x2A4B, props: C::Read, perms: enc_r, value: map[..n].to_vec(), report_ref: None },
            CharSpec { name: "control_point", uuid: 0x2A4C, props: C::WriteWithoutResponse, perms: P::WriteEncryptionRequired, value: vec![0], report_ref: None },
            CharSpec { name: "protocol_mode", uuid: 0x2A4E, props: C::Read | C::WriteWithoutResponse, perms: P::Readable | P::Writeable, value: vec![1], report_ref: None },
            CharSpec { name: "keyboard_input", uuid: 0x2A4D, props: C::Read | C::Notify, perms: enc_rw, value: vec![0; KEYBOARD_LEN], report_ref: Some([ReportId::Keyboard as u8, 1]) },
            CharSpec { name: "keyboard_output", uuid: 0x2A4D, props: C::Read | C::Write | C::WriteWithoutResponse, perms: enc_rw, value: vec![0], report_ref: Some([ReportId::Keyboard as u8, 2]) },
        ];
        if cfg.topology.has_mouse() {
            hid.push(CharSpec { name: "mouse_input", uuid: 0x2A4D, props: C::Read | C::Notify, perms: enc_rw, value: vec![0; if cfg.topology.compact_mouse() { MOUSE_COMPACT_LEN } else { MOUSE_LEN }], report_ref: Some([ReportId::Mouse as u8, 1]) });
        }
        if cfg.topology.has_absolute() {
            hid.push(CharSpec { name: "abs_input", uuid: 0x2A4D, props: C::Read | C::Notify, perms: enc_rw, value: vec![0; ABSOLUTE_LEN], report_ref: Some([ReportId::Absolute as u8, 1]) });
        }
        hid.push(CharSpec { name: "consumer_input", uuid: 0x2A4D, props: C::Read | C::Notify, perms: enc_rw, value: vec![0; CONSUMER_LEN], report_ref: Some([ReportId::Consumer as u8, 1]) });

        let mut to_add = Vec::new();
        if cfg.include_device_info {
            let dis = vec![
                CharSpec { name: "manufacturer", uuid: 0x2A29, props: C::Read, perms: P::Readable, value: b"oneCursor".to_vec(), report_ref: None },
                CharSpec { name: "pnp_id", uuid: 0x2A50, props: C::Read, perms: P::Readable, value: PNP_ID.to_vec(), report_ref: None },
            ];
            if let Some(s) = self.build_service("device_information", 0x180A, dis) {
                to_add.push(s);
            }
        }
        if cfg.include_battery {
            let bas = vec![CharSpec { name: "battery_level", uuid: 0x2A19, props: C::Read | C::Notify, perms: P::Readable, value: vec![100], report_ref: None }];
            if let Some(s) = self.build_service("battery", 0x180F, bas) {
                to_add.push(s);
            }
        }
        match self.build_service("hid", 0x1812, hid) {
            Some(s) => to_add.push(s),
            None => return,
        }

        self.ivars().state.borrow_mut().pending_services = to_add.len();
        for s in to_add {
            unsafe { manager.addService(&s) };
        }
    }

    /// The legacy advertisement holds 31 bytes: flags (3) + service UUID list + name.
    /// A 128-bit UUID costs 18 bytes, which leaves only 8 characters for the name;
    /// anything longer silently pushes data out of the primary packet and iOS stops
    /// offering the device. The 16-bit HID UUID costs 4 bytes. If macOS refuses it,
    /// fall back to the 128-bit form with a name trimmed to fit.
    fn start_advertising(&self, manager: &CBPeripheralManager) {
        if std::env::var_os("ONECURSOR_NO_RADIO").is_some() {
            return;
        }
        let (attempt, full_name) = {
            let s = self.ivars().state.borrow();
            (s.adv_attempt, s.cfg.local_name.clone())
        };
        let (svc, name) = if attempt == 0 {
            (uuid(&sig16(0x1812)), full_name)
        } else {
            (uuid(&sig128(0x1812)), full_name.chars().take(8).collect())
        };
        let name = NSString::from_str(&name);
        let uuids = NSArray::from_retained_slice(&[svc]);
        // Experiment (TVs filter on it): `ONECURSOR_ADV_APPEARANCE=0x03C2` asks bluetoothd
        // to add a GAP Appearance through its private advertisement key.
        let appearance = std::env::var("ONECURSOR_ADV_APPEARANCE")
            .ok()
            .and_then(|v| u16::from_str_radix(v.trim_start_matches("0x"), 16).ok())
            .map(objc2_foundation::NSNumber::new_u16);
        let appearance_key = NSString::from_str("kCBAdvDataAppearance");
        unsafe {
            let mut keys: Vec<&NSString> = vec![CBAdvertisementDataLocalNameKey, CBAdvertisementDataServiceUUIDsKey];
            let mut vals: Vec<&AnyObject> = vec![&name, &uuids];
            if let Some(a) = &appearance {
                keys.push(&appearance_key);
                vals.push(a);
            }
            let dict = NSDictionary::<NSString, AnyObject>::from_slices(&keys, &vals);
            manager.startAdvertising(Some(&dict));
        }

    }
}

/// Owns the CBPeripheralManager and its delegate. Main thread only.
pub struct HidPeripheral {
    delegate: Retained<Delegate>,
    manager: Retained<CBPeripheralManager>,
    has_mouse: bool,
    topology: Topology,
    classic: crate::classic::ClassicHid,
}

impl HidPeripheral {
    pub fn new(mtm: MainThreadMarker, cfg: PeripheralConfig, on_event: impl Fn(PeripheralEvent) + 'static) -> Self {
        let has_mouse = cfg.topology.has_mouse();
        let topology = cfg.topology;
        let callback: Callback = Rc::new(on_event);
        let delegate = Delegate::new(mtm, cfg, callback.clone());
        // Classic Bluetooth HID for hosts (most Android phones) that pair over classic.
        let cb = callback.clone();
        let classic = crate::classic::ClassicHid::new(mtm, move |e| {
            let central = |a: &str| format!("{}{a}", crate::classic::PREFIX);
            cb(match e {
                crate::classic::ClassicEvent::Up(a) => PeripheralEvent::Subscribed { central: central(&a), characteristic: "keyboard_input", max_update_len: 0 },
                crate::classic::ClassicEvent::Down(a) => PeripheralEvent::Unsubscribed { central: central(&a), characteristic: "keyboard_input" },
                crate::classic::ClassicEvent::ReadyToWrite(a) => PeripheralEvent::ClassicReadyToUpdate(central(&a)),
                crate::classic::ClassicEvent::Log(msg) => PeripheralEvent::ClassicLog(msg),
            })
        });
        let manager = unsafe {
            CBPeripheralManager::initWithDelegate_queue(
                CBPeripheralManager::alloc(),
                Some(ProtocolObject::from_ref(&*delegate)),
                None, // main queue
            )
        };
        Self { delegate, manager, has_mouse, topology, classic }
    }

    fn characteristic_for(id: ReportId) -> &'static str {
        match id {
            ReportId::Keyboard => "keyboard_input",
            ReportId::Mouse => "mouse_input",
            ReportId::Consumer => "consumer_input",
            ReportId::Absolute => "abs_input",
        }
    }

    /// Send a report to one device (`peer` = central id), or to every subscriber (`None`).
    pub fn send(&self, report: &Report, peer: Option<&str>) -> SendResult {
        if let Some(addr) = peer.and_then(|p| p.strip_prefix(crate::classic::PREFIX)) {
            return self.classic.send(addr, report);
        }
        let name = Self::characteristic_for(report.id());
        let mut buf = [0u8; 8];
        // Encode the way this host was told to decode (its served layout).
        let topo = peer
            .and_then(|p| self.delegate.ivars().state.borrow().served.get(p).copied())
            .unwrap_or(self.topology);
        let bytes = report.encode_for(topo, &mut buf).to_vec();
        let (ch, central) = {
            let mut s = self.delegate.ivars().state.borrow_mut();
            let subscribed = match peer {
                Some(p) => s.subscribers.get(name).is_some_and(|set| set.contains(p)),
                None => s.subscribers.get(name).is_some_and(|set| !set.is_empty()),
            };
            if !subscribed {
                return SendResult::NotSubscribed;
            }
            let central = peer.and_then(|p| s.centrals.get(p).cloned());
            let Some(a) = s.attr_mut(name) else { return SendResult::NotSubscribed };
            a.value = bytes.clone();
            (a.ch.clone(), central)
        };
        let data = NSData::with_bytes(&bytes);
        let only = central.map(|c| NSArray::from_retained_slice(&[c]));
        let ok = unsafe {
            self.manager.updateValue_forCharacteristic_onSubscribedCentrals(&data, &ch, only.as_deref())
        };
        if ok { SendResult::Sent } else { SendResult::Busy }
    }

    fn subscribed_by(&self, characteristic: &str, peer: Option<&str>) -> bool {
        let s = self.delegate.ivars().state.borrow();
        let Some(set) = s.subscribers.get(characteristic) else { return false };
        match peer {
            Some(p) => set.contains(p),
            None => !set.is_empty(),
        }
    }

    pub fn is_subscribed(&self, characteristic: &str) -> bool {
        self.subscribed_by(characteristic, None)
    }

    /// Ready for input forwarding (any device): keyboard or mouse report subscribed.
    pub fn is_ready(&self) -> bool {
        self.is_subscribed("keyboard_input") || (self.has_mouse && self.is_subscribed("mouse_input"))
    }

    /// Ready for input forwarding to one device.
    /// Make oneCursor's subscriber lists match CoreBluetooth's. macOS doesn't always
    /// announce a subscription (after a re-pair it may consider the old one still
    /// current), so the delegate events alone can miss a device until the next launch.
    /// Returns hosts that appeared and hosts that went, by id.
    pub fn resync(&self) -> (Vec<String>, Vec<String>) {
        let mut s = self.delegate.ivars().state.borrow_mut();
        let before: BTreeSet<String> = s.subscribers.values().flatten().cloned().collect();
        let mut fresh: BTreeMap<&'static str, BTreeSet<String>> = BTreeMap::new();
        let mut centrals = Vec::new();
        for a in &s.attrs {
            let Some(list) = (unsafe { a.ch.subscribedCentrals() }) else { continue };
            for c in list.iter() {
                let id = central_id(&c);
                fresh.entry(a.name).or_default().insert(id.clone());
                centrals.push((id, c.clone()));
            }
        }
        for (id, c) in centrals {
            s.centrals.entry(id).or_insert(c);
        }
        s.subscribers = fresh;
        let after: BTreeSet<String> = s.subscribers.values().flatten().cloned().collect();
        (after.difference(&before).cloned().collect(), before.difference(&after).cloned().collect())
    }

    /// Diagnostics: who oneCursor thinks is subscribed to the keyboard report, next
    /// to who CoreBluetooth says is ("ours" vs "cb"). They should always match.
    pub fn subscription_report(&self) -> String {
        let s = self.delegate.ivars().state.borrow();
        let ours: Vec<String> = s.subscribers.get("keyboard_input").map(|set| set.iter().map(|p| p[..8.min(p.len())].to_string()).collect()).unwrap_or_default();
        let cb: Vec<String> = s
            .attr("keyboard_input")
            .and_then(|a| unsafe { a.ch.subscribedCentrals() })
            .map(|list| list.iter().map(|c| central_id(&c)[..8].to_string()).collect())
            .unwrap_or_default();
        format!("ours [{}] · cb [{}]", ours.join(" "), cb.join(" "))
    }

    /// Which layout to give each host when it next reads the report map.
    pub fn set_layouts(&self, layouts: BTreeMap<String, Topology>) {
        self.delegate.ivars().state.borrow_mut().layouts = layouts;
    }

    /// Fallback resolver invoked when a new peer reads `report_map` before being registered.
    pub fn set_layout_resolver(&self, f: impl Fn(&str) -> Option<Topology> + 'static) {
        self.delegate.ivars().state.borrow_mut().layout_resolver = Some(Rc::new(f));
    }

    /// The layout this host was given at its last connection, if it has read one.
    pub fn served_layout(&self, peer: &str) -> Option<Topology> {
        if peer.starts_with(crate::classic::PREFIX) {
            return Some(Topology::Composite);
        }
        self.delegate.ivars().state.borrow().served.get(peer).copied()
    }

    /// Ensure BLE advertising stays alive when Bluetooth is PoweredOn and GATT services exist.
    pub fn ensure_advertising(&self) {
        if unsafe { self.manager.state() } != CBManagerState::PoweredOn || self.is_advertising() {
            return;
        }
        let should_start = {
            let mut s = self.delegate.ivars().state.borrow_mut();
            if s.services.is_empty() || s.pending_services > 0 || s.advertising_requested {
                false
            } else {
                s.advertising_requested = true;
                true
            }
        };
        if should_start {
            self.delegate.start_advertising(&self.manager);
        }
    }

    /// Non-destructive refresh: keep existing active GATT/Classic connections intact,
    /// ensure GATT & SDP services are published, restart BLE advertising if idle,
    /// resync subscriber lists, and clear expired Classic backoffs.
    pub fn soft_refresh(&self) -> (Vec<String>, Vec<String>) {
        self.classic.refresh_non_destructive();
        if unsafe { self.manager.state() } == CBManagerState::PoweredOn {
            if self.delegate.ivars().state.borrow().services.is_empty() {
                self.delegate.publish(&self.manager);
            }
            self.ensure_advertising();
            return self.resync();
        }
        (Vec::new(), Vec::new())
    }

    /// Destructive soft-reset of BLE GATT/advertising and Classic SDP without killing the process.
    /// Disconnects any active BLE centrals briefly while services republish.
    pub fn soft_reset(&self) {
        self.classic.republish();
        if unsafe { self.manager.state() } == CBManagerState::PoweredOn {
            self.delegate.teardown(&self.manager);
            self.delegate.publish(&self.manager);
        }
    }

    /// True if a connected BLE peer wrote HID Control Point Suspend (`0x00`, screen locked).
    pub fn is_suspended(&self, peer: &str) -> bool {
        self.delegate.ivars().state.borrow().suspended.contains(peer)
    }

    /// Keep classic HID links going (see `classic`); `known` = registered classic peers.
    /// `allow_page` = false holds off paging phones that aren't linked.
    pub fn classic_tick(&self, known: std::collections::BTreeSet<String>, allow_page: bool) {
        self.classic.set_known(known.iter().filter_map(|p| p.strip_prefix(crate::classic::PREFIX)).map(str::to_string).collect());
        self.classic.tick(allow_page);
    }

    /// "Add a device" opened or closed.
    pub fn classic_set_adding(&self, on: bool) {
        self.classic.set_adding(on);
    }

    pub fn classic_published(&self) -> bool {
        self.classic.published()
    }

    pub fn classic_on_powered_on(&self) {
        self.classic.on_powered_on();
    }

    pub fn classic_on_powered_off(&self) {
        self.classic.on_powered_off();
    }

    pub fn classic_connect(&self, peer_or_addr: &str) -> bool {
        self.classic.connect(peer_or_addr)
    }

    pub fn classic_disconnect(&self, peer_or_addr: &str) -> bool {
        self.classic.disconnect(peer_or_addr)
    }

    pub fn classic_status(&self, peer_or_addr: &str) -> crate::classic::ClassicLinkState {
        self.classic.status_of(peer_or_addr)
    }

    pub fn classic_unlinked(&self, known: &std::collections::BTreeSet<String>) -> Vec<crate::classic::ClassicCandidateInfo> {
        self.classic.unlinked_candidates(known)
    }

    pub fn is_ready_for(&self, peer: &str) -> bool {
        if let Some(addr) = peer.strip_prefix(crate::classic::PREFIX) {
            return self.classic.is_ready(addr);
        }
        self.subscribed_by("keyboard_input", Some(peer)) || (self.has_mouse && self.subscribed_by("mouse_input", Some(peer)))
    }

    pub fn topology(&self) -> Topology {
        self.topology
    }

    pub fn has_mouse(&self) -> bool {
        self.has_mouse
    }

    pub fn is_advertising(&self) -> bool {
        unsafe { self.manager.isAdvertising() }
    }

    pub fn authorization() -> &'static str {
        match unsafe { CBManager::authorization_class() } {
            CBManagerAuthorization::AllowedAlways => "allowed",
            CBManagerAuthorization::Denied => "denied",
            CBManagerAuthorization::Restricted => "restricted",
            CBManagerAuthorization::NotDetermined => "not determined (will prompt)",
            _ => "unknown",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn baseline_zeroes_reports_and_keeps_battery_full() {
        assert_eq!(zero_baseline("keyboard_input", 8), vec![0; 8]);
        assert_eq!(zero_baseline("mouse_input", 4), vec![0; 4]);
        assert_eq!(zero_baseline("mouse_input", 7), vec![0; 7]);
        assert_eq!(zero_baseline("abs_input", 5), vec![0; 5]);
        assert_eq!(zero_baseline("consumer_input", 2), vec![0; 2]);
        assert_eq!(zero_baseline("battery_level", 1), vec![100]);
    }

    #[test]
    fn characteristic_routing_covers_all_report_ids() {
        assert_eq!(HidPeripheral::characteristic_for(ReportId::Keyboard), "keyboard_input");
        assert_eq!(HidPeripheral::characteristic_for(ReportId::Mouse), "mouse_input");
        assert_eq!(HidPeripheral::characteristic_for(ReportId::Consumer), "consumer_input");
        assert_eq!(HidPeripheral::characteristic_for(ReportId::Absolute), "abs_input");
    }
}
