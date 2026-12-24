//! Bluetooth LE HID-over-GATT peripheral on the in-box Windows stack (WinRT
//! `GattServiceProvider`).
//!
//! Facts applied (measured on hardware by this project's spikes and by
//! windows-ble-hid, see docs/compat-matrix.md):
//! - Windows advertises the HID service under this PC's Bluetooth name; Appearance
//!   and the advertised name can't be set. It provides its own Device Information
//!   service, so none is published here.
//! - Advertising reliably starts only when connectable *and* discoverable, and
//!   reports `Aborted` once just before `Started`: that is normal.
//! - The provider lives as long as this process. Recreating it can leave Android
//!   needing a manual "Connect", so oneCursor stays resident in the tray.
//! - Bonded subscriptions stay listed after a device's link drops, so readiness is
//!   taken from the device's connection status, not only from the subscriber list.
//! - `NotifyValue…Async` completes when the report is queued, not sent; the report
//!   scheduler already paces motion to a 30 ms grid, and at most two notifications
//!   per device are outstanding. The core thread never waits on Bluetooth.
//! - The report map is served per device (`ReadRequested`), so an iPhone/iPad gets
//!   the absolute-pointer layout while Android and computers get the plain one, as
//!   on the Mac.

use oc_hid::descriptor::{HID_INFORMATION, MAX_REPORT_MAP, Topology};
use oc_hid::report::{ABSOLUTE_LEN, CONSUMER_LEN, KEYBOARD_LEN, MOUSE_LEN};
use oc_hid::{Report, ReportId};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};
use windows::Devices::Bluetooth::GenericAttributeProfile::*;
use windows::Devices::Bluetooth::{BluetoothAdapter, BluetoothConnectionStatus, BluetoothLEDevice};
use windows::Devices::Radios::{Radio, RadioState};
use windows::Foundation::TypedEventHandler;
use windows_future::{AsyncOperationCompletedHandler, AsyncStatus, IAsyncOperation};
use windows::Security::Cryptography::CryptographicBuffer;
use windows::Storage::Streams::{DataReader, IBuffer};
use windows::core::{GUID, HSTRING, IInspectable, Ref};

/// Layout for devices not identified as iPhone/iPad: keyboard + relative mouse +
/// media keys, which every OS understands.
pub const DEFAULT_LAYOUT: Topology = Topology::Composite;

const fn sig(short: u16) -> GUID {
    GUID::from_u128(((short as u128) << 96) | 0x0000_1000_8000_0080_5f9b_34fb)
}

#[derive(Clone, Debug)]
pub enum PeripheralEvent {
    /// The Bluetooth radio turned on or off.
    Radio(bool),
    /// The adapter was found, changed or removed.
    Adapter(AdapterInfo),
    /// Services published (or failed: `error`).
    Published { error: Option<String> },
    Advertising(String),
    Subscribed { peer: String, characteristic: &'static str },
    Unsubscribed { peer: String, characteristic: &'static str },
    /// The device's link came up or went down.
    Connection { peer: String, connected: bool },
    Name { peer: String, name: String },
    /// A device read the report map and was given this layout.
    LayoutServed { peer: String, topology: Topology },
    Write { peer: String, characteristic: &'static str, value: Vec<u8> },
    /// A notification finished: more can be sent.
    ReadyToUpdate,
    /// A report didn't reach the device: what it holds down may be out of date.
    Undelivered { peer: String },
    Log(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendResult {
    Sent,
    /// Two notifications already outstanding for that device; retry on `ReadyToUpdate`.
    Busy,
    NotSubscribed,
}

type Emit = Box<dyn Fn(PeripheralEvent) + Send + Sync>;
/// Layout for a device not set up yet, from the name Windows has for it.
type Resolver = Box<dyn Fn(&str) -> Option<Topology> + Send + Sync>;

/// Report characteristics a device subscribes to.
const NOTIFY: [&str; 4] = ["keyboard_input", "mouse_input", "abs_input", "consumer_input"];
const MAX_IN_FLIGHT: usize = 2;
/// A notification Windows hasn't answered for this long never will be.
const LOST_AFTER: Duration = Duration::from_secs(2);

/// Work for the Bluetooth thread. Everything that can block happens there.
enum Job {
    /// Look at the adapter and the service now (Refresh, a USB device came or went).
    Check,
    /// The PC woke up.
    Resumed,
    Unpair(String),
    Stop,
}

/// Whether devices can find this PC.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Air {
    Starting,
    Up,
    /// Published, but Windows doesn't advertise it at the moment.
    Quiet,
    Failed(String),
}

struct Gatt {
    hid: GattServiceProvider,
    battery: Option<GattServiceProvider>,
    chars: BTreeMap<&'static str, GattLocalCharacteristic>,
}

struct Watched {
    dev: BluetoothLEDevice,
    connected: bool,
}

#[derive(Default)]
struct State {
    gatt: Option<Gatt>,
    subscribers: BTreeMap<&'static str, BTreeMap<String, GattSubscribedClient>>,
    layouts: BTreeMap<String, Topology>,
    /// For a device being added whose name says nothing: the layout for the kind the
    /// user said they are adding.
    expected: Option<Topology>,
    served: BTreeMap<String, Topology>,
    suspended: BTreeSet<String>,
    devices: BTreeMap<String, Watched>,
    watching: BTreeSet<String>,
    in_flight: BTreeMap<String, (usize, Instant)>,
    adapter: AdapterInfo,
    advertising: bool,
    /// Why the last publish failed.
    failed: Option<String>,
    radio_on: bool,
    radio: Option<Radio>,
}

struct Inner {
    state: Mutex<State>,
    emit: Emit,
    resolver: Resolver,
    jobs: Mutex<Option<Sender<Job>>>,
}

impl Inner {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Adapter facts for the doctor and the General page.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AdapterInfo {
    pub present: bool,
    pub low_energy: bool,
    pub peripheral_role: bool,
    pub secure_connections: bool,
    pub address: String,
}

pub fn adapter_info() -> AdapterInfo {
    let Ok(a) = BluetoothAdapter::GetDefaultAsync().and_then(|op| op.get()) else { return AdapterInfo::default() };
    AdapterInfo {
        present: true,
        low_energy: a.IsLowEnergySupported().unwrap_or(false),
        peripheral_role: a.IsPeripheralRoleSupported().unwrap_or(false),
        secure_connections: a.AreLowEnergySecureConnectionsSupported().unwrap_or(false),
        address: a
            .BluetoothAddress()
            .map(|v| (0..6).rev().map(|i| format!("{:02X}", (v >> (i * 8)) & 0xFF)).collect::<Vec<_>>().join(":"))
            .unwrap_or_default(),
    }
}

#[derive(Clone)]
pub struct Peripheral {
    inner: Arc<Inner>,
}

fn peer_of(session: windows::core::Result<GattSession>) -> String {
    session.and_then(|s| s.DeviceId()).and_then(|d| d.Id()).map(|h| h.to_string()).unwrap_or_default()
}

fn buffer(bytes: &[u8]) -> windows::core::Result<IBuffer> {
    CryptographicBuffer::CreateFromByteArray(bytes)
}

fn read_buffer(b: &IBuffer) -> Vec<u8> {
    let Ok(n) = b.Length() else { return Vec::new() };
    let mut v = vec![0u8; n as usize];
    if let Ok(r) = DataReader::FromBuffer(b) {
        let _ = r.ReadBytes(&mut v);
    }
    v
}

impl Peripheral {
    /// The Bluetooth side, not yet on the air: [`Self::go`] starts the thread that watches
    /// the adapter and its radio, publishes the services and keeps them up. Events go to
    /// `emit` from any thread.
    /// `layouts`: the devices already set up; `resolver`: the layout for others, by name.
    pub fn start(
        emit: impl Fn(PeripheralEvent) + Send + Sync + 'static,
        layouts: BTreeMap<String, Topology>,
        resolver: impl Fn(&str) -> Option<Topology> + Send + Sync + 'static,
    ) -> Self {
        let state = State { layouts, ..Default::default() };
        let p = Peripheral { inner: Arc::new(Inner { state: Mutex::new(state), emit: Box::new(emit), resolver: Box::new(resolver), jobs: Mutex::new(None) }) };
        // Development aid: a copy taking pictures of the window stays off the air, so
        // it never competes with the copy running the user's devices.
        if crate::system::dry() || crate::system::dev_env("ONECURSOR_NO_RADIO").is_some() {
            p.emit(PeripheralEvent::Log("radio off (ONECURSOR_NO_RADIO): not publishing".into()));
        }
        p
    }

    /// Go on the air (once): start the Bluetooth thread.
    pub fn go(&self) {
        if crate::system::dry() || crate::system::dev_env("ONECURSOR_NO_RADIO").is_some() || self.inner.jobs.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
            return;
        }
        let p = self;
        let (tx, rx) = channel();
        let w = p.weak();
        let spawned = std::thread::Builder::new().name("oneCursor Bluetooth".into()).spawn(move || {
            unsafe {
                let _ = windows::Win32::System::WinRT::RoInitialize(windows::Win32::System::WinRT::RO_INIT_MULTITHREADED);
            }
            Self::work(&w, &rx);
        });
        match spawned {
            Ok(_) => *p.inner.jobs.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx),
            Err(e) => p.emit(PeripheralEvent::Published { error: Some(e.to_string()) }),
        }
    }

    fn job(&self, j: Job) {
        if let Some(tx) = self.inner.jobs.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            let _ = tx.send(j);
        }
    }

    /// The Bluetooth thread.
    fn work(w: &Weak<Inner>, rx: &Receiver<Job>) {
        const EVERY: Duration = Duration::from_secs(5);
        let mut wait = Duration::ZERO;
        // Publishing failed `fails` times in a row: next try at `retry_at`.
        let (mut fails, mut retry_at) = (0u32, Instant::now());
        // Restarts of advertising that didn't hold.
        let mut restarts = 0u32;
        let mut resumed: Option<Instant> = None;
        let mut looked = Instant::now();
        let mut first = true;
        loop {
            let job = match rx.recv_timeout(wait) {
                Ok(j) => Some(j),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            };
            wait = EVERY;
            let Some(p) = Self::from_weak(w) else { return };
            let asked = matches!(job, Some(Job::Check | Job::Resumed));
            match job {
                Some(Job::Stop) => return,
                Some(Job::Resumed) => resumed = Some(Instant::now() + Duration::from_secs(10)),
                Some(Job::Unpair(peer)) => p.unpair(&peer),
                Some(Job::Check) | None => {}
            }
            let (up, on) = {
                let s = p.inner.lock();
                (s.gatt.is_some(), s.radio_on)
            };
            if first || asked || !up || !on || looked.elapsed() > Duration::from_secs(30) {
                looked = Instant::now();
                p.look_at_adapter(first);
                first = false;
            }
            if asked {
                fails = 0;
                retry_at = Instant::now();
            }
            let (up, on, linked, known) = {
                let s = p.inner.lock();
                let linked = s.devices.values().any(|d| d.connected);
                (s.gatt.is_some(), s.radio_on && s.adapter.present, linked, !s.layouts.is_empty())
            };
            // After sleep Windows can keep listing the service while no device gets
            // through any more. If none came back by itself, publish afresh.
            let stuck_after_sleep = resumed.is_some_and(|t| Instant::now() >= t);
            if stuck_after_sleep || linked {
                resumed = None;
            }
            if up && on && !linked && ((stuck_after_sleep && known) || restarts >= 3) {
                p.emit(PeripheralEvent::Log(format!("publishing afresh ({})", if restarts >= 3 { "advertising keeps stopping" } else { "no device came back after sleep" })));
                restarts = 0;
                p.teardown();
            }
            if on && p.inner.lock().gatt.is_none() && Instant::now() >= retry_at {
                if p.publish() {
                    fails = 0;
                } else {
                    fails += 1;
                    retry_at = Instant::now() + Duration::from_secs(match fails { 1 => 5, 2 => 15, 3 | 4 => 60, _ => 300 });
                }
            } else if on && up {
                restarts = if p.keep_advertising() { 0 } else { restarts + 1 };
            }
            // Devices Windows wouldn't open the first time.
            let unwatched: Vec<String> = {
                let s = p.inner.lock();
                s.subscribers.values().flat_map(|m| m.keys()).filter(|k| !s.watching.contains(*k)).cloned().collect::<BTreeSet<_>>().into_iter().collect()
            };
            for peer in unwatched {
                p.watch(&peer);
            }
        }
    }

    /// Read the adapter's facts and follow its radio; drop the services when it is gone.
    fn look_at_adapter(&self, first: bool) {
        let info = adapter_info();
        let changed = self.inner.lock().adapter != info;
        if changed || first {
            let was = std::mem::replace(&mut self.inner.lock().adapter, info.clone());
            self.emit(PeripheralEvent::Adapter(info.clone()));
            if !info.present || was.address != info.address {
                self.inner.lock().radio = None;
                if self.is_published() {
                    self.teardown();
                }
            }
        }
        if !info.present {
            let was = std::mem::replace(&mut self.inner.lock().radio_on, false);
            if was || first {
                self.emit(PeripheralEvent::Radio(false));
            }
            return;
        }
        let radio = self.inner.lock().radio.clone();
        match radio {
            None => self.watch_radio(),
            Some(r) => {
                if let Ok(s) = r.State() {
                    self.on_radio(s == RadioState::On);
                }
            }
        }
    }

    fn unpair(&self, peer: &str) {
        let r = (|| -> windows::core::Result<windows::Devices::Enumeration::DeviceUnpairingResultStatus> {
            BluetoothLEDevice::FromIdAsync(&HSTRING::from(peer))?.get()?.DeviceInformation()?.Pairing()?.UnpairAsync()?.get()?.Status()
        })();
        {
            let mut s = self.inner.lock();
            s.devices.remove(peer);
            s.watching.remove(peer);
            s.served.remove(peer);
        }
        self.emit(PeripheralEvent::Log(format!("{} removed from Windows' Bluetooth devices: {}", masked(peer), r.map_or_else(|e| e.to_string(), |s| format!("{s:?}")))));
    }

    fn emit(&self, e: PeripheralEvent) {
        (self.inner.emit)(e);
    }

    fn weak(&self) -> Weak<Inner> {
        Arc::downgrade(&self.inner)
    }

    fn from_weak(w: &Weak<Inner>) -> Option<Peripheral> {
        w.upgrade().map(|inner| Peripheral { inner })
    }

    fn watch_radio(&self) {
        let radio = (|| -> windows::core::Result<Radio> { BluetoothAdapter::GetDefaultAsync()?.get()?.GetRadioAsync()?.get() })();
        match radio {
            Ok(r) => {
                let on = r.State().map(|s| s == RadioState::On).unwrap_or(true);
                let w = self.weak();
                let _ = r.StateChanged(&TypedEventHandler::<Radio, IInspectable>::new(move |r: Ref<Radio>, _| {
                    let on = r.as_ref().and_then(|r| r.State().ok()).map(|s| s == RadioState::On).unwrap_or(false);
                    if let Some(p) = Self::from_weak(&w) {
                        p.on_radio(on);
                    }
                    Ok(())
                }));
                let mut s = self.inner.lock();
                s.radio_on = on;
                s.radio = Some(r);
                drop(s);
                self.emit(PeripheralEvent::Radio(on));
            }
            Err(e) => {
                // No radio object (rare drivers): assume on and let publishing report errors.
                self.inner.lock().radio_on = true;
                self.emit(PeripheralEvent::Log(format!("Bluetooth radio state unavailable ({e}); assuming on")));
                self.emit(PeripheralEvent::Radio(true));
            }
        }
    }

    fn on_radio(&self, on: bool) {
        let was = std::mem::replace(&mut self.inner.lock().radio_on, on);
        if was == on {
            return;
        }
        self.emit(PeripheralEvent::Radio(on));
        if on {
            // Bluetooth back on (toggle, airplane mode, resume): publish afresh.
            self.job(Job::Check);
        } else {
            self.teardown();
        }
    }

    /// Publish the HID and battery services and start advertising. Blocks while
    /// Windows creates them: Bluetooth thread only. True when they are up.
    fn publish(&self) -> bool {
        let role = self.inner.lock().adapter.peripheral_role;
        let r = if role { self.build().map_err(|e| e.to_string()) } else { Err("this Bluetooth adapter can't act as a keyboard (no LE peripheral role)".into()) };
        let (error, news) = {
            let mut s = self.inner.lock();
            let error = match r {
                // Switched off while Windows was creating the services: they are dead.
                Ok(g) if !s.radio_on => {
                    stop(&g);
                    return false;
                }
                Ok(g) => {
                    s.gatt = Some(g);
                    None
                }
                Err(e) => Some(e),
            };
            let news = error.is_none() || s.failed != error;
            s.failed = error.clone();
            (error, news)
        };
        let ok = error.is_none();
        if news {
            self.emit(PeripheralEvent::Published { error });
        }
        ok
    }

    fn build(&self) -> windows::core::Result<Gatt> {
        let created = GattServiceProvider::CreateAsync(sig(0x1812))?.get()?;
        if created.Error()? != windows::Devices::Bluetooth::BluetoothError::Success {
            return Err(windows::core::Error::new(windows::core::HRESULT(0x8000_4005u32 as i32), format!("creating the HID service failed ({:?})", created.Error()?)));
        }
        let hid = created.ServiceProvider()?;
        let svc = hid.Service()?;
        let enc = GattProtectionLevel::EncryptionRequired;
        let plain = GattProtectionLevel::Plain;
        use GattCharacteristicProperties as P;
        let mut chars = BTreeMap::new();

        let add = |uuid: u16, props: GattCharacteristicProperties, read: GattProtectionLevel, write: GattProtectionLevel, value: Option<&[u8]>| -> windows::core::Result<GattLocalCharacteristic> {
            let prm = GattLocalCharacteristicParameters::new()?;
            prm.SetCharacteristicProperties(props)?;
            prm.SetReadProtectionLevel(read)?;
            prm.SetWriteProtectionLevel(write)?;
            if let Some(v) = value {
                prm.SetStaticValue(&buffer(v)?)?;
            }
            let r = svc.CreateCharacteristicAsync(sig(uuid), &prm)?.get()?;
            if r.Error()? != windows::Devices::Bluetooth::BluetoothError::Success {
                return Err(windows::core::Error::new(windows::core::HRESULT(0x8000_4005u32 as i32), format!("characteristic {uuid:04X} refused ({:?})", r.Error()?)));
            }
            r.Characteristic()
        };
        let report = |props: GattCharacteristicProperties, len: usize, id: ReportId, kind: u8| -> windows::core::Result<GattLocalCharacteristic> {
            let ch = add(0x2A4D, props, enc, enc, Some(&vec![0u8; len]))?;
            let prm = GattLocalDescriptorParameters::new()?;
            prm.SetReadProtectionLevel(plain)?;
            prm.SetStaticValue(&buffer(&[id as u8, kind])?)?;
            let r = ch.CreateDescriptorAsync(sig(0x2908), &prm)?.get()?;
            if r.Error()? != windows::Devices::Bluetooth::BluetoothError::Success {
                return Err(windows::core::Error::new(windows::core::HRESULT(0x8000_4005u32 as i32), "report reference refused"));
            }
            Ok(ch)
        };

        chars.insert("hid_information", add(0x2A4A, P::Read, enc, enc, Some(&HID_INFORMATION))?);
        // No static value: each device's read is answered with its own layout.
        let map = add(0x2A4B, P::Read, enc, enc, None)?;
        let w = self.weak();
        map.ReadRequested(&TypedEventHandler::<GattLocalCharacteristic, GattReadRequestedEventArgs>::new(
            move |_, args: Ref<GattReadRequestedEventArgs>| {
                if let (Some(a), Some(p)) = (args.as_ref(), Self::from_weak(&w)) {
                    p.serve_report_map(a)?;
                }
                Ok(())
            },
        ))?;
        chars.insert("report_map", map);
        chars.insert("control_point", add(0x2A4C, P::WriteWithoutResponse, enc, enc, Some(&[0]))?);
        chars.insert("protocol_mode", add(0x2A4E, P::Read | P::WriteWithoutResponse, plain, plain, Some(&[1]))?);
        chars.insert("keyboard_input", report(P::Read | P::Notify, KEYBOARD_LEN, ReportId::Keyboard, 1)?);
        chars.insert("keyboard_output", report(P::Read | P::Write | P::WriteWithoutResponse, 1, ReportId::Keyboard, 2)?);
        chars.insert("abs_input", report(P::Read | P::Notify, ABSOLUTE_LEN, ReportId::Absolute, 1)?);
        chars.insert("mouse_input", report(P::Read | P::Notify, MOUSE_LEN, ReportId::Mouse, 1)?);
        chars.insert("consumer_input", report(P::Read | P::Notify, CONSUMER_LEN, ReportId::Consumer, 1)?);

        for name in ["control_point", "protocol_mode", "keyboard_output"] {
            let w = self.weak();
            chars[name].WriteRequested(&TypedEventHandler::<GattLocalCharacteristic, GattWriteRequestedEventArgs>::new(
                move |_, args: Ref<GattWriteRequestedEventArgs>| {
                    if let (Some(a), Some(p)) = (args.as_ref(), Self::from_weak(&w)) {
                        p.on_write(name, a)?;
                    }
                    Ok(())
                },
            ))?;
        }
        for name in NOTIFY {
            let w = self.weak();
            chars[name].SubscribedClientsChanged(&TypedEventHandler::<GattLocalCharacteristic, IInspectable>::new(
                move |ch: Ref<GattLocalCharacteristic>, _| {
                    if let (Some(ch), Some(p)) = (ch.as_ref(), Self::from_weak(&w)) {
                        p.on_subscribers(name, ch);
                    }
                    Ok(())
                },
            ))?;
        }

        let w = self.weak();
        hid.AdvertisementStatusChanged(&TypedEventHandler::<GattServiceProvider, GattServiceProviderAdvertisementStatusChangedEventArgs>::new(
            move |_, a: Ref<GattServiceProviderAdvertisementStatusChangedEventArgs>| {
                if let (Some(a), Some(p)) = (a.as_ref(), Self::from_weak(&w)) {
                    let st = a.Status()?;
                    p.inner.lock().advertising = is_started(st);
                    p.emit(PeripheralEvent::Advertising(status_word(st, a.Error().ok())));
                }
                Ok(())
            },
        ))?;
        let battery = self.battery().map_err(|e| self.emit(PeripheralEvent::Log(format!("battery service not published: {e}")))).ok();
        let prm = GattServiceProviderAdvertisingParameters::new()?;
        prm.SetIsConnectable(true)?;
        prm.SetIsDiscoverable(true)?;
        hid.StartAdvertisingWithParameters(&prm)?;
        if let Some(b) = &battery {
            let _ = b.StartAdvertisingWithParameters(&prm);
        }
        Ok(Gatt { hid, battery, chars })
    }

    fn battery(&self) -> windows::core::Result<GattServiceProvider> {
        let created = GattServiceProvider::CreateAsync(sig(0x180F))?.get()?;
        let p = created.ServiceProvider()?;
        let prm = GattLocalCharacteristicParameters::new()?;
        prm.SetCharacteristicProperties(GattCharacteristicProperties::Read | GattCharacteristicProperties::Notify)?;
        prm.SetReadProtectionLevel(GattProtectionLevel::Plain)?;
        prm.SetStaticValue(&buffer(&[100])?)?;
        p.Service()?.CreateCharacteristicAsync(sig(0x2A19), &prm)?.get()?;
        Ok(p)
    }

    fn layout_for(&self, peer: &str) -> Topology {
        let (known, expected) = {
            let s = self.inner.lock();
            (s.layouts.get(peer).copied(), s.expected)
        };
        known.or_else(|| self.name_of(peer).and_then(|n| (self.inner.resolver)(&n))).or(expected).unwrap_or(DEFAULT_LAYOUT)
    }

    fn serve_report_map(&self, a: &GattReadRequestedEventArgs) -> windows::core::Result<()> {
        let deferral = a.GetDeferral()?;
        let answered = (|| -> windows::core::Result<Option<(String, Topology)>> {
            let peer = peer_of(a.Session());
            // Look the device up first: its name is what tells a first-time iPhone apart.
            self.watch(&peer);
            let req = a.GetRequestAsync()?.get()?;
            let offset = req.Offset()? as usize;
            let topo = self.layout_for(&peer);
            let mut map = [0u8; MAX_REPORT_MAP];
            let n = topo.write_report_map(&mut map);
            let from = offset.min(n);
            req.RespondWithValue(&buffer(&map[from..n])?)?;
            Ok((offset == 0 && !peer.is_empty()).then_some((peer, topo)))
        })();
        // Whatever happened: a request left open holds up every later one.
        let _ = deferral.Complete();
        if let Some((peer, topology)) = answered? {
            self.inner.lock().served.insert(peer.clone(), topology);
            self.emit(PeripheralEvent::LayoutServed { peer, topology });
        }
        Ok(())
    }

    fn on_write(&self, name: &'static str, a: &GattWriteRequestedEventArgs) -> windows::core::Result<()> {
        let deferral = a.GetDeferral()?;
        let peer = peer_of(a.Session());
        let read = (|| -> windows::core::Result<Vec<u8>> {
            let req = a.GetRequestAsync()?.get()?;
            let value = read_buffer(&req.Value()?);
            if req.Option()? == GattWriteOption::WriteWithResponse {
                req.Respond()?;
            }
            Ok(value)
        })();
        let _ = deferral.Complete();
        let value = read?;
        if name == "control_point" {
            let mut s = self.inner.lock();
            match value.first() {
                Some(0) => {
                    s.suspended.insert(peer.clone());
                }
                Some(1) => {
                    s.suspended.remove(&peer);
                }
                _ => {}
            }
        }
        self.emit(PeripheralEvent::Write { peer, characteristic: name, value });
        Ok(())
    }

    fn on_subscribers(&self, name: &'static str, ch: &GattLocalCharacteristic) {
        let mut now: BTreeMap<String, GattSubscribedClient> = BTreeMap::new();
        if let Ok(list) = ch.SubscribedClients() {
            for c in list {
                let peer = peer_of(c.Session());
                if !peer.is_empty() {
                    now.insert(peer, c);
                }
            }
        }
        let (came, went) = {
            let mut s = self.inner.lock();
            let before = s.subscribers.remove(name).unwrap_or_default();
            let came: Vec<(String, GattSubscribedClient)> = now.iter().filter(|(p, _)| !before.contains_key(*p)).map(|(p, c)| (p.clone(), c.clone())).collect();
            let went: Vec<String> = before.keys().filter(|p| !now.contains_key(*p)).cloned().collect();
            s.subscribers.insert(name, now);
            (came, went)
        };
        for (peer, client) in came {
            // Some hosts wait for a first report: a clean all-zero baseline, to this device only.
            let len = match name {
                "keyboard_input" => KEYBOARD_LEN,
                "abs_input" => ABSOLUTE_LEN,
                "consumer_input" => CONSUMER_LEN,
                _ => if self.inner.lock().served.get(&peer) == Some(&Topology::CompositeAbsolute) { 4 } else { MOUSE_LEN },
            };
            if let Ok(b) = buffer(&vec![0u8; len]) {
                let _ = ch.NotifyValueForSubscribedClientAsync(&b, &client);
            }
            self.watch(&peer);
            self.emit(PeripheralEvent::Subscribed { peer, characteristic: name });
        }
        for peer in went {
            self.emit(PeripheralEvent::Unsubscribed { peer, characteristic: name });
        }
    }

    /// Track a device's link and name (once per device).
    fn watch(&self, peer: &str) {
        if peer.is_empty() || !self.inner.lock().watching.insert(peer.to_string()) {
            return;
        }
        let dev = match BluetoothLEDevice::FromIdAsync(&HSTRING::from(peer)).and_then(|op| op.get()) {
            Ok(d) => d,
            Err(e) => {
                // Tried again by the Bluetooth thread.
                self.inner.lock().watching.remove(peer);
                self.emit(PeripheralEvent::Log(format!("can't watch {} yet: {e}", masked(peer))));
                return;
            }
        };
        let connected = dev.ConnectionStatus().map(|s| s == BluetoothConnectionStatus::Connected).unwrap_or(true);
        let w = self.weak();
        let id = peer.to_string();
        let _ = dev.ConnectionStatusChanged(&TypedEventHandler::<BluetoothLEDevice, IInspectable>::new(move |d: Ref<BluetoothLEDevice>, _| {
            let up = d.as_ref().and_then(|d| d.ConnectionStatus().ok()) == Some(BluetoothConnectionStatus::Connected);
            if let Some(p) = Self::from_weak(&w) {
                p.on_connection(&id, up);
            }
            Ok(())
        }));
        let w = self.weak();
        let id = peer.to_string();
        let _ = dev.NameChanged(&TypedEventHandler::<BluetoothLEDevice, IInspectable>::new(move |d: Ref<BluetoothLEDevice>, _| {
            let name = d.as_ref().and_then(|d| d.Name().ok()).map(|n| n.to_string()).unwrap_or_default();
            if let Some(p) = Self::from_weak(&w).filter(|_| !name.is_empty()) {
                p.emit(PeripheralEvent::Name { peer: id.clone(), name });
            }
            Ok(())
        }));
        let name = dev.Name().map(|n| n.to_string()).unwrap_or_default();
        self.inner.lock().devices.insert(peer.to_string(), Watched { dev: dev.clone(), connected });
        // It may have changed between the first look and the entry above.
        let connected = dev.ConnectionStatus().map_or(connected, |s| s == BluetoothConnectionStatus::Connected);
        if let Some(w) = self.inner.lock().devices.get_mut(peer) {
            w.connected = connected;
        }
        if !name.is_empty() {
            self.emit(PeripheralEvent::Name { peer: peer.to_string(), name });
        }
        self.emit(PeripheralEvent::Connection { peer: peer.to_string(), connected });
    }

    fn on_connection(&self, peer: &str, up: bool) {
        {
            let mut s = self.inner.lock();
            let Some(w) = s.devices.get_mut(peer) else { return };
            if w.connected == up {
                return;
            }
            w.connected = up;
            if !up {
                s.in_flight.remove(peer);
                s.suspended.remove(peer);
            }
        }
        self.emit(PeripheralEvent::Connection { peer: peer.to_string(), connected: up });
    }

    fn teardown(&self) {
        let (gone, g) = {
            let mut s = self.inner.lock();
            let gone: Vec<(String, &'static str)> = s.subscribers.iter().flat_map(|(n, m)| m.keys().map(move |p| (p.clone(), *n))).collect();
            s.subscribers.clear();
            s.served.clear();
            s.in_flight.clear();
            s.suspended.clear();
            // Windows' objects for the devices go stale with the services.
            s.devices.clear();
            s.watching.clear();
            s.advertising = false;
            (gone, s.gatt.take())
        };
        if let Some(g) = g {
            stop(&g);
        }
        for (peer, characteristic) in gone {
            self.emit(PeripheralEvent::Unsubscribed { peer, characteristic });
        }
    }

    // ------------------------------------------------------------- core API

    fn characteristic_for(id: ReportId) -> &'static str {
        match id {
            ReportId::Keyboard => "keyboard_input",
            ReportId::Mouse => "mouse_input",
            ReportId::Consumer => "consumer_input",
            ReportId::Absolute => "abs_input",
        }
    }

    /// Queue a report for one device. Never blocks.
    pub fn send(&self, report: &Report, peer: &str) -> SendResult {
        let name = Self::characteristic_for(report.id());
        let (ch, client, bytes) = {
            let mut s = self.inner.lock();
            let Some(client) = s.subscribers.get(name).and_then(|m| m.get(peer)).cloned() else { return SendResult::NotSubscribed };
            if s.devices.get(peer).is_some_and(|w| !w.connected) {
                return SendResult::NotSubscribed;
            }
            let Some(ch) = s.gatt.as_ref().and_then(|g| g.chars.get(name)).cloned() else { return SendResult::NotSubscribed };
            let n = s.in_flight.entry(peer.to_string()).or_insert((0, Instant::now()));
            if n.0 >= MAX_IN_FLIGHT {
                if n.1.elapsed() < LOST_AFTER {
                    return SendResult::Busy;
                }
                n.0 = 0;
            }
            *n = (n.0 + 1, Instant::now());
            let topo = s.served.get(peer).or(s.layouts.get(peer)).copied().unwrap_or(DEFAULT_LAYOUT);
            let mut buf = [0u8; 8];
            (ch, client, report.encode_for(topo, &mut buf).to_vec())
        };
        let started = buffer(&bytes).and_then(|b| ch.NotifyValueForSubscribedClientAsync(&b, &client));
        match started {
            Ok(op) => {
                let w = self.weak();
                let peer = peer.to_string();
                let _ = op.SetCompleted(&AsyncOperationCompletedHandler::new(move |op: Ref<IAsyncOperation<GattClientNotificationResult>>, status: AsyncStatus| {
                    if let Some(p) = Self::from_weak(&w) {
                        if let Some(n) = p.inner.lock().in_flight.get_mut(&peer) {
                            n.0 = n.0.saturating_sub(1);
                        }
                        let failed = status != AsyncStatus::Completed
                            || op.as_ref().and_then(|o| o.GetResults().ok()).and_then(|r| r.Status().ok()) != Some(GattCommunicationStatus::Success);
                        if failed {
                            p.emit(PeripheralEvent::Log(format!("notification to {} not delivered ({status:?})", masked(&peer))));
                            p.emit(PeripheralEvent::Undelivered { peer: peer.clone() });
                        }
                        p.emit(PeripheralEvent::ReadyToUpdate);
                    }
                    Ok(())
                }));
                SendResult::Sent
            }
            Err(e) => {
                if let Some(n) = self.inner.lock().in_flight.get_mut(peer) {
                    n.0 = n.0.saturating_sub(1);
                }
                self.emit(PeripheralEvent::Log(format!("notify to {} failed: {e}", masked(peer))));
                SendResult::NotSubscribed
            }
        }
    }

    /// Ready for input: linked, and subscribed to the keyboard or mouse report.
    pub fn is_ready_for(&self, peer: &str) -> bool {
        let s = self.inner.lock();
        let sub = |n: &str| s.subscribers.get(n).is_some_and(|m| m.contains_key(peer));
        (sub("keyboard_input") || sub("mouse_input")) && s.devices.get(peer).is_none_or(|w| w.connected)
    }

    pub fn is_suspended(&self, peer: &str) -> bool {
        self.inner.lock().suspended.contains(peer)
    }

    /// Which layout each device gets when it next reads the report map.
    pub fn set_layouts(&self, layouts: BTreeMap<String, Topology>) {
        self.inner.lock().layouts = layouts;
    }

    /// While a device is being added: the layout for the kind the user chose, used when
    /// its name doesn't tell.
    pub fn set_expected(&self, t: Option<Topology>) {
        self.inner.lock().expected = t;
    }

    pub fn served_layout(&self, peer: &str) -> Option<Topology> {
        self.inner.lock().served.get(peer).copied()
    }

    /// The name Windows has for a device it has seen.
    pub fn name_of(&self, peer: &str) -> Option<String> {
        let s = self.inner.lock();
        s.devices.get(peer).and_then(|w| w.dev.Name().ok()).map(|n| n.to_string()).filter(|n| !n.is_empty())
    }

    pub fn radio_on(&self) -> bool {
        self.inner.lock().radio_on
    }

    pub fn is_published(&self) -> bool {
        self.inner.lock().gatt.is_some()
    }

    /// Can devices find this PC right now?
    pub fn air(&self) -> Air {
        let s = self.inner.lock();
        match (&s.gatt, &s.failed) {
            (Some(_), _) if s.advertising || s.devices.values().any(|d| d.connected) => Air::Up,
            (Some(_), _) => Air::Quiet,
            (None, Some(e)) => Air::Failed(e.clone()),
            (None, None) => Air::Starting,
        }
    }

    /// Look at the adapter, the services and advertising now, and repair what isn't up.
    pub fn check(&self) {
        self.job(Job::Check);
    }

    /// The PC woke up: if no known device comes back, publish afresh.
    pub fn resumed(&self) {
        self.job(Job::Resumed);
    }

    /// Remove a device from Windows' own list of Bluetooth devices.
    pub fn unpair_device(&self, peer: &str) {
        self.job(Job::Unpair(peer.to_string()));
    }

    /// Devices ready for input, known or not.
    pub fn ready_peers(&self) -> Vec<String> {
        let peers: BTreeSet<String> = self.inner.lock().subscribers.values().flat_map(|m| m.keys().cloned()).collect();
        peers.into_iter().filter(|p| self.is_ready_for(p)).collect()
    }

    /// Restart advertising if Windows stopped it (sleep, radio hiccup). False when it
    /// had to be restarted.
    fn keep_advertising(&self) -> bool {
        let Some(hid) = self.inner.lock().gatt.as_ref().map(|g| g.hid.clone()) else { return true };
        let st = hid.AdvertisementStatus();
        self.inner.lock().advertising = st.as_ref().is_ok_and(|s| is_started(*s));
        if !matches!(st, Ok(GattServiceProviderAdvertisementStatus::Stopped | GattServiceProviderAdvertisementStatus::Aborted)) {
            return true;
        }
        if let Ok(prm) = GattServiceProviderAdvertisingParameters::new() {
            let _ = prm.SetIsConnectable(true);
            let _ = prm.SetIsDiscoverable(true);
            let _ = hid.StartAdvertisingWithParameters(&prm);
        }
        false
    }

    /// Who is subscribed and linked, for the log.
    pub fn report(&self) -> String {
        let s = self.inner.lock();
        let subs: BTreeSet<&String> = s.subscribers.values().flat_map(|m| m.keys()).collect();
        subs.iter()
            .map(|p| format!("{}{}", masked(p), if s.devices.get(*p).is_some_and(|w| !w.connected) { " (link down)" } else { "" }))
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Stop advertising and release the services (quit).
    pub fn shutdown(&self) {
        self.job(Job::Stop);
        self.teardown();
    }
}

fn stop(g: &Gatt) {
    let _ = g.hid.StopAdvertising();
    if let Some(b) = &g.battery {
        let _ = b.StopAdvertising();
    }
}

fn is_started(s: GattServiceProviderAdvertisementStatus) -> bool {
    matches!(s, GattServiceProviderAdvertisementStatus::Started | GattServiceProviderAdvertisementStatus::StartedWithoutAllAdvertisementData)
}

fn status_word(st: GattServiceProviderAdvertisementStatus, err: Option<windows::Devices::Bluetooth::BluetoothError>) -> String {
    let w = match st {
        GattServiceProviderAdvertisementStatus::Created => "created",
        GattServiceProviderAdvertisementStatus::Stopped => "stopped",
        GattServiceProviderAdvertisementStatus::Started => "started",
        GattServiceProviderAdvertisementStatus::Aborted => "aborted",
        GattServiceProviderAdvertisementStatus::StartedWithoutAllAdvertisementData => "started (partial data)",
        _ => "unknown",
    };
    match err {
        Some(e) if e != windows::Devices::Bluetooth::BluetoothError::Success => format!("{w} ({e:?})"),
        _ => w.to_string(),
    }
}

/// Enough of a device's address to tell it from others in the log, and no more.
pub fn masked(peer: &str) -> String {
    let s = short(peer);
    let n = s.chars().count();
    format!("…{}", s.chars().skip(n.saturating_sub(5)).collect::<String>())
}

/// The device part of a Windows Bluetooth id ("BluetoothLE#BluetoothLE<this PC>-<device>").
pub fn short(peer: &str) -> String {
    peer.rsplit('-').next().unwrap_or(peer).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sig_uuids_expand_to_the_bluetooth_base() {
        assert_eq!(sig(0x1812), GUID::from_u128(0x0000_1812_0000_1000_8000_0080_5f9b_34fb));
        assert_eq!(sig(0x2A4D), GUID::from_u128(0x0000_2a4d_0000_1000_8000_0080_5f9b_34fb));
    }

    #[test]
    fn short_ids_keep_the_device_address() {
        assert_eq!(short("BluetoothLE#BluetoothLE84:14:4d:d3:b3:77-aa:bb:cc:dd:ee:ff"), "aa:bb:cc:dd:ee:ff");
    }

    #[test]
    fn every_report_has_a_characteristic() {
        for (id, n) in [
            (ReportId::Keyboard, "keyboard_input"),
            (ReportId::Mouse, "mouse_input"),
            (ReportId::Consumer, "consumer_input"),
            (ReportId::Absolute, "abs_input"),
        ] {
            assert_eq!(Peripheral::characteristic_for(id), n);
            assert!(NOTIFY.contains(&n));
        }
    }
}
