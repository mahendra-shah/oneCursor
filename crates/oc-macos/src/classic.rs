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
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::peripheral::SendResult;

use block2::RcBlock;
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{class, define_class, extern_protocol, msg_send, DefinedClass, MainThreadOnly, Message};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSData, NSDictionary, NSError, NSNumber, NSObject, NSObjectProtocol,
    NSRunLoop, NSString,
};
use oc_hid::descriptor::{Topology, MAX_REPORT_MAP};
use oc_hid::Report;

#[link(name = "IOBluetooth", kind = "framework")]
unsafe extern "C" {}

pub const PREFIX: &str = "classic:";
/// OpenInterface / bluetoothd L2CAP status `0x1af` (`OI_L2CAP_DISCONNECT_REMOTE_REQUEST`):
/// remote phone accepted L2CAP signaling briefly and immediately rejected PSM 0x11/0x13
/// (typically because the phone does not have this Mac attached as an Input/HID device).
pub const REMOTE_REJECTED_REASON: i32 = 431;
const DIR_INCOMING: u32 = 1;
const NS_STREAM_HAS_BYTES_AVAILABLE: usize = 2;
const NS_STREAM_HAS_SPACE_AVAILABLE: usize = 4;
const NS_STREAM_ERROR_OCCURRED: usize = 8;
const NS_STREAM_END_ENCOUNTERED: usize = 16;
pub const NS_STREAM_STATUS_AT_END: usize = 5;
const NS_STREAM_STATUS_ERROR: usize = 7;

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
    ReadyToWrite(String),
    Log(String),
}

/// Live connection state of a Classic Bluetooth peer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClassicLinkState {
    Ready,
    Connecting,
    OpeningChannels,
    BackingOff { attempts: u32, wait_secs: u64, last_error: Option<i32> },
    Idle,
}

impl ClassicLinkState {
    /// True when the phone itself rejected our HID L2CAP channel (`reason 431` / `0x1af`).
    pub fn is_rejected_hid(self) -> bool {
        matches!(self, Self::BackingOff { last_error: Some(REMOTE_REJECTED_REASON), .. })
    }
}

/// Snapshot of a Classic phone/tablet known to macOS Bluetooth that is not yet linked as HID.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClassicCandidateInfo {
    pub addr: String,
    pub name: String,
    pub kind: ClassicKind,
    pub acl_connected: bool,
    pub status: ClassicLinkState,
    pub rejected_hid: bool,
    pub last_error: Option<i32>,
}

const IN_FLIGHT_TIMEOUT_SECS: f64 = 25.0;
const L2CAP_STALE_SECS: f64 = 10.0;
const MANUAL_DEBOUNCE_SECS: f64 = 5.0;
/// Wait after each failed automatic attempt. Paging a phone that is off or out of
/// range keeps the radio busy for ~15 s, and Bluetooth LE hosts (iPhone, laptops)
/// stall while it does, so retries thin out quickly and settle at one per 10 minutes.
const BACKOFF_SECS: [f64; 4] = [20.0, 60.0, 180.0, 600.0];
/// The keyboard service record stays published this long after the last Android
/// connection attempt (the phone reads it while it sets the link up).
/// Long enough that a phone briefly dropping and coming back (Bluetooth toggled,
/// walked out of range) finds it still up: withdrawing and re-publishing it
/// re-registers the keyboard channels, and macOS refuses a quick re-publish.
const RECORD_GRACE_SECS: f64 = 180.0;

/// Whether the classic keyboard/mouse service record should be published now.
///
/// The record is visible to every device that looks at this Mac over classic
/// Bluetooth. An iPhone (or a PC) that finds it pairs with the Mac as a classic
/// keyboard as well: it opens HID channels that macOS's own HID host refuses, the
/// link drops, and the classic pairing makes macOS derive new LE keys (CTKD), so the
/// device's Bluetooth LE keyboard pairing with oneCursor no longer decrypts ("MIC
/// failure"). Seen with an iPhone on 2026-12-14. So the record is up only while a
/// non-Apple phone or tablet has a Bluetooth link to this Mac (it reads the record
/// while it pairs, and as its keyboard channels open), and briefly after. Not while
/// "Add a device" is open: an iPhone or PC paired from there must not see it either.
/// Paging an offline phone doesn't publish it.
pub(crate) fn record_needed(known_android: usize, adding: bool, links: usize, wanted_until: Option<Instant>, now: Instant) -> bool {
    if links > 0 || wanted_until.is_some_and(|t| now < t) {
        return true;
    }
    // Android phones reconnect by opening the keyboard channels themselves, which
    // only reach oneCursor while the record is up: keep it up while one is known.
    // Not while "Add a device" is open (unless an Android phone is linking): an
    // iPhone paired then would read it and break, as on 2026-12-14.
    known_android > 0 && !adding
}

/// Don't publish again this soon after a refusal (macOS refuses yet registers it
/// anyway, leaving a copy that can't be withdrawn).
const RECORD_RETRY_SECS: f64 = 30.0;
/// After a phone's link comes up, give it this long to open the channels itself
/// before the Mac opens them (Android refuses a Mac-opened channel at times).
const PHONE_FIRST_SECS: f64 = 1.5;
/// A second click on Connect within this time is ignored (the first is still running).
const MANUAL_REPEAT_SECS: f64 = 4.0;

#[derive(Clone, Debug)]
struct BackoffEntry {
    failures: u32,
    failed_at: Instant,
    next_at: Instant,
    last_error: Option<i32>,
}

/// Manages Classic ACL connection state and exponential backoff so offline devices
/// do not trigger continuous 6-second paging storms in `bluetoothd`.
#[derive(Default)]
struct ConnectTracker {
    connecting: BTreeMap<String, Instant>,
    backoff: BTreeMap<String, BackoffEntry>,
    rejected_hid: BTreeSet<String>,
    /// Peers the user explicitly disconnected or forgot; skipped by automatic paging
    /// until `connect()` is clicked manually or the peer initiates a new ACL connection.
    suppressed: BTreeSet<String>,
    last_errors: BTreeMap<String, i32>,
    /// When the user last asked for a connection to each peer.
    manual_at: BTreeMap<String, Instant>,
}

impl ConnectTracker {
    fn expire_in_flight(&mut self, addr: &str, now: Instant) {
        if let Some(started) = self.connecting.get(addr).copied()
            && now.saturating_duration_since(started).as_secs_f64() >= IN_FLIGHT_TIMEOUT_SECS
        {
            self.connecting.remove(addr);
            self.record_failure_at(addr, -1, now);
        }
    }

    fn can_auto_page(&mut self, addr: &str, connected: bool, known: bool, has_link: bool, now: Instant) -> bool {
        if has_link || self.suppressed.contains(addr) {
            return false;
        }
        let active: Vec<String> = self.connecting.keys().cloned().collect();
        for a in active {
            self.expire_in_flight(&a, now);
        }
        if self.connecting.contains_key(addr) || (!connected && !self.connecting.is_empty()) {
            return false;
        }
        if !connected && !known {
            return false;
        }
        if let Some(entry) = self.backoff.get(addr)
            && now < entry.next_at
        {
            return false;
        }
        true
    }

    fn begin_connect_at(&mut self, addr: &str, now: Instant) {
        self.connecting.insert(addr.to_string(), now);
    }

    fn finish_connect_at(&mut self, addr: &str, status: i32, now: Instant) {
        self.connecting.remove(addr);
        if status != 0 {
            self.record_failure_at(addr, status, now);
        }
    }

    fn record_failure_at(&mut self, addr: &str, status: i32, now: Instant) {
        let prev = self.backoff.get(addr).map(|b| b.failures).unwrap_or(0);
        let failures = prev.saturating_add(1);
        let idx = ((failures - 1) as usize).min(BACKOFF_SECS.len() - 1);
        let delay = BACKOFF_SECS[idx];
        self.last_errors.insert(addr.to_string(), status);
        if status == REMOTE_REJECTED_REASON {
            self.rejected_hid.insert(addr.to_string());
        } else if status == 0 {
            self.rejected_hid.remove(addr);
        }
        self.backoff.insert(
            addr.to_string(),
            BackoffEntry {
                failures,
                failed_at: now,
                next_at: now + Duration::from_secs_f64(delay),
                last_error: Some(status),
            },
        );
    }

    /// The phone refused the HID channels within the last few seconds. A phone that
    /// refuses and then re-links at once must not restart the attempt each time.
    fn just_rejected(&self, addr: &str, now: Instant) -> bool {
        self.backoff.get(addr).is_some_and(|b| {
            b.last_error == Some(REMOTE_REJECTED_REASON)
                && now.saturating_duration_since(b.failed_at).as_secs_f64() < MANUAL_REPEAT_SECS
        })
    }

    fn clear_at(&mut self, addr: &str) {
        self.connecting.remove(addr);
        self.backoff.remove(addr);
        self.rejected_hid.remove(addr);
        self.suppressed.remove(addr);
        self.last_errors.remove(addr);
    }

    fn suppress_auto_page(&mut self, addr: &str) {
        self.connecting.remove(addr);
        self.backoff.remove(addr);
        self.suppressed.insert(addr.to_string());
    }

    fn allow_manual_connect_at(&mut self, addr: &str, now: Instant) -> bool {
        // One attempt at a time: a phone that refuses the keyboard/mouse channels
        // answers in milliseconds, and without this every click (or a stuck button)
        // became another attempt, several per second.
        if let Some(last) = self.manual_at.get(addr)
            && now.saturating_duration_since(*last).as_secs_f64() < MANUAL_REPEAT_SECS
        {
            return false;
        }
        self.manual_at.insert(addr.to_string(), now);
        self.expire_in_flight(addr, now);
        if let Some(started) = self.connecting.get(addr)
            && now.saturating_duration_since(*started).as_secs_f64() < MANUAL_DEBOUNCE_SECS
        {
            return false;
        }
        self.backoff.remove(addr);
        self.rejected_hid.remove(addr);
        self.suppressed.remove(addr);
        true
    }

    fn reset_all(&mut self) {
        self.connecting.clear();
        self.backoff.clear();
    }

    fn status_of(&self, addr: &str, link_ready: Option<bool>, now: Instant) -> ClassicLinkState {
        match link_ready {
            Some(true) => ClassicLinkState::Ready,
            Some(false) => ClassicLinkState::OpeningChannels,
            None => {
                if let Some(started) = self.connecting.get(addr)
                    && now.saturating_duration_since(*started).as_secs_f64() < IN_FLIGHT_TIMEOUT_SECS
                {
                    return ClassicLinkState::Connecting;
                }
                match self.backoff.get(addr) {
                    Some(b) if now < b.next_at => ClassicLinkState::BackingOff {
                        attempts: b.failures,
                        wait_secs: b.next_at.saturating_duration_since(now).as_secs().max(1),
                        last_error: b.last_error,
                    },
                    _ => ClassicLinkState::Idle,
                }
            }
        }
    }
}

struct RetainedObjPtr(NonNull<AnyObject>);
// SAFETY: Used solely to transfer a `+1` retained ObjC `CBL2CAPChannel` pointer
// onto the main dispatch queue, where `Retained::from_raw` reclaims ownership once.
unsafe impl Send for RetainedObjPtr {}

impl RetainedObjPtr {
    unsafe fn into_raw_ptr(obj: &AnyObject) -> Self {
        let retained = obj.retain();
        let raw = Retained::into_raw(retained);
        Self(unsafe { NonNull::new_unchecked(raw) })
    }

    unsafe fn reclaim(self) -> Retained<AnyObject> {
        unsafe { Retained::from_raw(self.0.as_ptr()).expect("non-null retained pointer") }
    }
}

#[derive(Clone)]
enum Channel {
    IoBluetooth(Retained<AnyObject>),
    CoreBluetooth {
        ch: Retained<AnyObject>,
        input_stream: Option<Retained<AnyObject>>,
        output_stream: Option<Retained<AnyObject>>,
    },
}

impl Channel {
    fn as_ptr(&self) -> *const AnyObject {
        match self {
            Self::IoBluetooth(ch) | Self::CoreBluetooth { ch, .. } => &**ch as *const AnyObject,
        }
    }

    fn close(&self, peer: Option<&AnyObject>, psm: u16) {
        match self {
            Self::IoBluetooth(ch) => {
                let _: i32 = unsafe { msg_send![&**ch, closeChannel] };
            }
            Self::CoreBluetooth { input_stream, output_stream, .. } => {
                let rl: Retained<NSRunLoop> = unsafe { msg_send![class!(NSRunLoop), mainRunLoop] };
                let mode = NSString::from_str("kCFRunLoopCommonModes");
                for stream in [input_stream, output_stream].into_iter().flatten() {
                    unsafe {
                        let _: () = msg_send![&**stream, setDelegate: std::ptr::null::<AnyObject>()];
                        let _: () = msg_send![&**stream, removeFromRunLoop: &*rl, forMode: &*mode];
                        let _: () = msg_send![&**stream, close];
                    }
                }
                if let Some(p) = peer {
                    let _: () = unsafe { msg_send![p, closeL2CAPChannel: psm] };
                }
            }
        }
    }

    fn output_stream_status(&self) -> Option<usize> {
        match self {
            Self::IoBluetooth(_) => None,
            Self::CoreBluetooth { output_stream: Some(out), .. } => Some(stream_status(out)),
            Self::CoreBluetooth { output_stream: None, .. } => Some(NS_STREAM_STATUS_ERROR),
        }
    }

    fn matches_stream(&self, stream_ptr: *const AnyObject) -> (bool, bool) {
        match self {
            Self::CoreBluetooth { input_stream, output_stream, .. } => {
                let is_in = input_stream.as_ref().is_some_and(|s| std::ptr::eq(&**s, stream_ptr));
                let is_out = output_stream.as_ref().is_some_and(|s| std::ptr::eq(&**s, stream_ptr));
                (is_in || is_out, is_in)
            }
            Self::IoBluetooth(_) => (false, false),
        }
    }

    fn write_cb_stream(out: &AnyObject, bytes: &[u8]) -> Result<(), i32> {
        if stream_status(out) >= NS_STREAM_STATUS_AT_END {
            return Err(-2);
        }
        let space: bool = unsafe { msg_send![out, hasSpaceAvailable] };
        if !space {
            return Err(-1);
        }
        let n: isize = unsafe { msg_send![out, write: bytes.as_ptr(), maxLength: bytes.len()] };
        if n == bytes.len() as isize {
            Ok(())
        } else if n >= 0 {
            Err(-1)
        } else {
            Err(-2)
        }
    }

    fn send_interrupt_frame(&self, frame: &[u8]) -> Result<(), i32> {
        match self {
            Self::IoBluetooth(ch) => {
                let mut buf = frame.to_vec();
                let r: i32 = unsafe {
                    msg_send![
                        &**ch,
                        writeAsync: buf.as_mut_ptr() as *mut c_void,
                        length: buf.len() as u16,
                        refcon: std::ptr::null_mut::<c_void>()
                    ]
                };
                if r == 0 { Ok(()) } else { Err(r) }
            }
            Self::CoreBluetooth { output_stream: Some(out), .. } => Self::write_cb_stream(out, frame),
            Self::CoreBluetooth { output_stream: None, .. } => Err(-3),
        }
    }

    fn send_control_reply(&self, reply: &[u8]) {
        match self {
            Self::IoBluetooth(ch) => {
                let mut buf = reply.to_vec();
                let _: i32 = unsafe {
                    msg_send![&**ch, writeSync: buf.as_mut_ptr() as *mut c_void, length: buf.len() as u16]
                };
            }
            Self::CoreBluetooth { output_stream: Some(out), .. } => {
                let _ = Self::write_cb_stream(out, reply);
            }
            Self::CoreBluetooth { output_stream: None, .. } => {}
        }
    }
}

/// Pure-Rust HIDP Control channel (`PSM 0x11`) request/response helper.
/// Returns `None` for `HID_CONTROL` (`0x1`) or empty packets; otherwise returns the reply frame.
pub(crate) fn hidp_control_reply(packet: &[u8]) -> Option<Vec<u8>> {
    let first = *packet.first()?;
    match first >> 4 {
        0x1 => None,                     // HID_CONTROL: no handshake reply
        0x5 | 0x7 | 0x9 => Some(vec![0x00]), // SET_REPORT / SET_PROTOCOL / SET_IDLE -> SUCCESSFUL
        0x6 => Some(vec![0xA0, 0x01]),   // GET_PROTOCOL -> DATA|OTHER, Report Protocol (0x01)
        0x8 => Some(vec![0xA0, 0x00]),   // GET_IDLE -> DATA|OTHER, idle rate 0
        _ => Some(vec![0x03]),           // HANDSHAKE ERR_INVALID_PARAMETER
    }
}

/// Pure-Rust NSStream event classifier used by `Delegate::stream_handle_event`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum StreamAction {
    Ignore,
    ReadBytes,
    ReadyToWrite,
    DropLink,
}

pub(crate) fn classify_stream_event(event: usize) -> StreamAction {
    if event & (NS_STREAM_ERROR_OCCURRED | NS_STREAM_END_ENCOUNTERED) != 0 {
        StreamAction::DropLink
    } else if event & NS_STREAM_HAS_BYTES_AVAILABLE != 0 {
        StreamAction::ReadBytes
    } else if event & NS_STREAM_HAS_SPACE_AVAILABLE != 0 {
        StreamAction::ReadyToWrite
    } else {
        StreamAction::Ignore
    }
}

/// Validates whether an existing Classic HID link is still backed by a live paired ACL connection
/// and healthy CoreBluetooth L2CAP streams (`streamStatus < 5`).
pub(crate) fn link_is_healthy(
    is_connected: bool,
    is_paired: bool,
    ctrl_out_status: Option<usize>,
    intr_out_status: Option<usize>,
) -> bool {
    if !is_connected || !is_paired {
        return false;
    }
    if ctrl_out_status.is_some_and(|st| st >= NS_STREAM_STATUS_AT_END)
        || intr_out_status.is_some_and(|st| st >= NS_STREAM_STATUS_AT_END)
    {
        return false;
    }
    true
}

fn stream_status(s: &AnyObject) -> usize {
    unsafe { msg_send![s, streamStatus] }
}

/// Encodes one HID report into a Classic HIDP DATA input frame (`0xA1, report_id, ...`).
pub(crate) fn encode_hidp_interrupt_frame(topology: Topology, report: &Report) -> Vec<u8> {
    let mut buf = [0u8; 8];
    let payload = report.encode_for(topology, &mut buf);
    let mut frame = Vec::with_capacity(payload.len() + 2);
    frame.push(0xA1);
    frame.push(report.id() as u8);
    frame.extend_from_slice(payload);
    frame
}

struct Link {
    dev: Retained<AnyObject>,
    peer: Option<Retained<AnyObject>>,
    disconnect_note: Option<Retained<AnyObject>>,
    control: Option<Channel>,
    interrupt: Option<Channel>,
    ready: bool,
    first_tx_logged: bool,
    since: Instant,
    /// The phone opened these channels itself (it opens the interrupt channel too).
    incoming: bool,
}

#[derive(Default)]
struct State {
    /// The published classic keyboard/mouse service record, while one is needed.
    record: Option<Retained<AnyObject>>,
    /// Keep the record published until then (last Android connection attempt + grace).
    wanted_until: Option<Instant>,
    /// "Add a device" is open.
    adding: bool,
    /// No publish attempt before then (after a withdrawal or a refusal).
    record_retry_at: Option<Instant>,
    /// Mac-opened channels to this phone wait until then (the phone goes first).
    open_after: BTreeMap<String, Instant>,
    links: BTreeMap<String, Link>,
    tracker: ConnectTracker,
    /// Addresses the app knows as devices (reconnected to from the Mac).
    known: BTreeSet<String>,
    /// Avoid repeating the same rejection troubleshooting log every retry interval.
    logged_rejections: BTreeSet<String>,
}

pub struct DelegateIvars {
    st: RefCell<State>,
    emit: Box<dyn Fn(ClassicEvent)>,
    alive_ptr: Arc<AtomicUsize>,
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

fn classic_peer_of(dev: &AnyObject) -> Option<Retained<AnyObject>> {
    let key = NSString::from_str("classicPeer");
    unsafe { msg_send![dev, valueForKey: &*key] }
}

extern_protocol!(
    #[allow(non_snake_case)]
    unsafe trait IOBluetoothL2CAPChannelDelegate {
        #[optional]
        #[unsafe(method(l2capChannelOpenComplete:status:))]
        fn l2capChannelOpenComplete_status(&self, ch: &AnyObject, status: i32);

        #[optional]
        #[unsafe(method(l2capChannelData:data:length:))]
        fn l2capChannelData_data_length(&self, ch: &AnyObject, data: *const u8, len: usize);

        #[optional]
        #[unsafe(method(l2capChannelClosed:))]
        fn l2capChannelClosed(&self, ch: &AnyObject);
    }
);

define_class!(
    // SAFETY: NSObject subclass used as IOBluetooth / NSStream delegate on main thread;
    // `alive_ptr` is cleared synchronously in `ClassicHid::drop` on the main thread.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[name = "OCClassicHid"]
    #[ivars = DelegateIvars]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl IOBluetoothL2CAPChannelDelegate for Delegate {}

    impl Delegate {
        /// A classic link just came up (any device): if it's an Android-type host,
        /// open the HID channels right away, before the phone gives up on the link.
        #[unsafe(method(deviceConnected:device:))]
        fn device_connected(&self, _note: &AnyObject, dev: &AnyObject) {
            let addr = addr_of(dev);
            let known = self.ivars().st.borrow().known.contains(&addr);
            if is_candidate_device(dev, known) {
                // An Android phone linked (maybe to pair for the first time): it reads
                // the service record during pairing, before any channel opens.
                self.want_record();
                if self.ivars().st.borrow().tracker.just_rejected(&addr, Instant::now()) {
                    return;
                }
                // Channels already opening (or open) on this link: leave them be. Dropping
                // here raced the phone's answer, and the accepted channel was closed.
                if self.link_in_progress(&addr) && self.is_link_healthy(&addr) {
                    return;
                }
                if self.ivars().st.borrow().links.contains_key(&addr) {
                    self.log(format!("classic {addr}: link came back; restarting its keyboard channels"));
                    self.drop_link(&addr);
                }
                {
                    let mut st = self.ivars().st.borrow_mut();
                    // Peer-initiated connection resets backoff and clears previous rejection notice.
                    st.tracker.clear_at(&addr);
                    st.logged_rejections.remove(&addr);
                    st.open_after.insert(addr.clone(), Instant::now() + Duration::from_secs_f64(PHONE_FIRST_SECS));
                }
                // Listen for the channels the phone opens itself; the Mac opens them
                // from `tick` if the phone hasn't within `PHONE_FIRST_SECS`.
                if let Some(peer) = classic_peer_of(dev) {
                    self.wire_cb_callbacks(&addr, &peer);
                }
            }
        }

        /// ACL disconnected notification registered per device.
        #[unsafe(method(deviceDisconnected:device:))]
        fn device_disconnected(&self, _note: &AnyObject, dev: &AnyObject) {
            let addr = addr_of(dev);
            let name = name_of_dev(dev).unwrap_or_else(|| addr.clone());
            let had_link = self.ivars().st.borrow().links.contains_key(&addr);
            if had_link {
                self.drop_link(&addr);
                (self.ivars().emit)(ClassicEvent::Log(format!(
                    "classic ACL disconnected from {name} ({addr})"
                )));
            }
            self.ivars().st.borrow_mut().tracker.finish_connect_at(&addr, -1, Instant::now());
        }

        /// Incoming L2CAP channel notification (`PSM 0x11` or `0x13`) when the phone connects first.
        #[unsafe(method(incomingChannelOpened:channel:))]
        fn incoming_channel_opened(&self, _note: &AnyObject, ch: &AnyObject) {
            let Some(dev) = device_of(ch) else { return };
            let addr = addr_of(&dev);
            let psm = psm_of(ch);
            if psm != 0x11 && psm != 0x13 {
                return;
            }
            let _: i32 = unsafe { msg_send![ch, setDelegate: self] };
            let handle = Channel::IoBluetooth(ch.retain());
            let name = name_of_dev(&dev).unwrap_or_else(|| addr.clone());
            (self.ivars().emit)(ClassicEvent::Log(format!(
                "classic incoming HID channel {psm:#x} opened by {name} ({addr})"
            )));
            self.attach_open_channel(&addr, &dev, classic_peer_of(&dev), psm, handle);
        }

        /// `openConnection:` target callback.
        #[unsafe(method(connectionComplete:status:))]
        fn connection_complete(&self, dev: &AnyObject, status: i32) {
            let addr = addr_of(dev);
            let now = Instant::now();
            self.ivars().st.borrow_mut().tracker.finish_connect_at(&addr, status, now);
            if status == 0 {
                self.open_channels(dev);
            } else {
                let name = name_of_dev(dev).unwrap_or_else(|| addr.clone());
                let st = self.ivars().st.borrow().tracker.status_of(&addr, None, now);
                if let ClassicLinkState::BackingOff { attempts, wait_secs, .. } = st
                    && attempts <= 3
                {
                    (self.ivars().emit)(ClassicEvent::Log(format!(
                        "classic connect to {name} ({addr}) failed (status {status:#x}) — next auto-retry in {wait_secs}s"
                    )));
                }
            }
        }

        #[unsafe(method(l2capChannelOpenComplete:status:))]
        fn open_complete(&self, ch: &AnyObject, status: i32) {
            let Some(dev) = device_of(ch) else { return };
            let addr = addr_of(&dev);
            let psm = psm_of(ch);
            if status != 0 {
                self.record_channel_failure(&addr, Some(&dev), psm, status);
                return;
            }
            match psm {
                0x11 => {
                    // Control is up; now open interrupt channel via IOBluetooth (legacy fallback path).
                    let mut out: Option<Retained<AnyObject>> = None;
                    let r: i32 = unsafe {
                        msg_send![&*dev, openL2CAPChannelAsync: &mut out, withPSM: 0x13u16, delegate: self]
                    };
                    if r != 0 {
                        self.record_channel_failure(&addr, Some(&dev), 0x13, r);
                    } else if let Some(l) = self.ivars().st.borrow_mut().links.get_mut(&addr)
                        && let Some(c) = out
                    {
                        l.interrupt = Some(Channel::IoBluetooth(c));
                    }
                }
                0x13 => {
                    self.mark_ready(&addr);
                }
                _ => {}
            }
        }

        #[unsafe(method(l2capChannelData:data:length:))]
        fn data(&self, ch: &AnyObject, data: *const u8, len: usize) {
            if psm_of(ch) != 0x11 || data.is_null() || len == 0 {
                return;
            }
            let slice = unsafe { std::slice::from_raw_parts(data, len) };
            let Some(reply) = hidp_control_reply(slice) else { return };
            Channel::IoBluetooth(ch.retain()).send_control_reply(&reply);
        }

        #[unsafe(method(stream:handleEvent:))]
        fn stream_handle_event(&self, stream: &AnyObject, event: usize) {
            match classify_stream_event(event) {
                StreamAction::Ignore => {}
                StreamAction::DropLink => {
                    if let Some((addr, _)) = self.addr_for_stream(stream) {
                        (self.ivars().emit)(ClassicEvent::Log(format!(
                            "classic L2CAP stream closed/errored for {addr} (event {event})"
                        )));
                        self.drop_link(&addr);
                    }
                }
                StreamAction::ReadyToWrite => {
                    if let Some((addr, _)) = self.addr_for_stream(stream) {
                        (self.ivars().emit)(ClassicEvent::ReadyToWrite(addr));
                    }
                }
                StreamAction::ReadBytes => {
                    let mut buf = [0u8; 256];
                    let n: isize = unsafe { msg_send![stream, read: buf.as_mut_ptr(), maxLength: buf.len()] };
                    if n <= 0 {
                        return;
                    }
                    let slice = &buf[..n as usize];
                    let Some((addr, is_in)) = self.addr_for_stream(stream) else { return };
                    if !is_in {
                        return;
                    }
                    (self.ivars().emit)(ClassicEvent::Log(format!(
                        "classic HID control rx from {addr}: {slice:02x?}"
                    )));
                    let Some(reply) = hidp_control_reply(slice) else { return };
                    let reply_target: Option<Channel> = {
                        let st = self.ivars().st.borrow();
                        st.links.get(&addr).and_then(|l| l.control.clone())
                    };
                    if let Some(c) = reply_target {
                        c.send_control_reply(&reply);
                    }
                }
            }
        }

        #[unsafe(method(l2capChannelClosed:))]
        fn closed(&self, ch: &AnyObject) {
            if let Some(dev) = device_of(ch) {
                let addr = addr_of(&dev);
                self.drop_link(&addr);
            }
        }
    }
);

/// A link that is still opening (channels asked for, not all up yet) and not stale.
fn opening(ready: bool, since: Instant, now: Instant) -> bool {
    !ready && now.saturating_duration_since(since).as_secs_f64() <= L2CAP_STALE_SECS
}

impl Delegate {
    fn log(&self, msg: String) {
        (self.ivars().emit)(ClassicEvent::Log(msg));
    }

    /// True if `addr` has a link that is up, or still opening.
    fn link_in_progress(&self, addr: &str) -> bool {
        let now = Instant::now();
        self.ivars().st.borrow().links.get(addr).is_some_and(|l| l.ready || opening(l.ready, l.since, now))
    }

    /// An Android connection is starting: make sure the phone can read the record.
    fn want_record(&self) {
        let missing = {
            let mut st = self.ivars().st.borrow_mut();
            st.wanted_until = Some(Instant::now() + Duration::from_secs_f64(RECORD_GRACE_SECS));
            st.record.is_none()
        };
        if missing {
            self.publish_record();
        }
    }

    fn publish_record(&self) -> bool {
        if std::env::var_os("ONECURSOR_NO_RADIO").is_some() {
            return false;
        }
        let now = Instant::now();
        if self.ivars().st.borrow().record_retry_at.is_some_and(|t| now < t) {
            return false;
        }
        let rec = publish_sdp();
        let ok = rec.is_some();
        {
            let mut st = self.ivars().st.borrow_mut();
            st.record = rec;
            if !ok {
                st.record_retry_at = Some(now + Duration::from_secs_f64(RECORD_RETRY_SECS));
            }
        }
        (self.ivars().emit)(ClassicEvent::Log(if ok {
            "classic keyboard service for Android: on".into()
        } else {
            "classic keyboard service for Android: macOS refused to publish it".into()
        }));
        ok
    }

    fn unpublish_record(&self) {
        let rec = self.ivars().st.borrow_mut().record.take();
        if let Some(rec) = rec {
            let _: i32 = unsafe { msg_send![&*rec, removeServiceRecord] };
            self.ivars().st.borrow_mut().record_retry_at = Some(Instant::now() + Duration::from_secs(3));
            (self.ivars().emit)(ClassicEvent::Log(
                "classic keyboard service for Android: off".into(),
            ));
        }
    }

    /// Publish or withdraw the record to match what is going on right now.
    fn sync_record(&self) {
        let (needed, published) = {
            let st = self.ivars().st.borrow();
            (
                record_needed(st.known.len(), st.adding, st.links.len(), st.wanted_until, Instant::now()),
                st.record.is_some(),
            )
        };
        if needed && !published {
            self.publish_record();
        } else if !needed && published {
            self.unpublish_record();
        }
    }

    fn register_disconnect_note(&self, dev: &AnyObject) -> Option<Retained<AnyObject>> {
        unsafe {
            msg_send![
                dev,
                registerForDisconnectNotification: self,
                selector: objc2::sel!(deviceDisconnected:device:)
            ]
        }
    }

    fn addr_for_stream(&self, stream: &AnyObject) -> Option<(String, bool)> {
        let ptr = stream as *const AnyObject;
        let st = self.ivars().st.borrow();
        st.links.iter().find_map(|(addr, l)| {
            if let Some(c) = &l.control {
                let (matched, is_in) = c.matches_stream(ptr);
                if matched {
                    return Some((addr.clone(), is_in));
                }
            }
            if let Some(c) = &l.interrupt {
                let (matched, is_in) = c.matches_stream(ptr);
                if matched {
                    return Some((addr.clone(), is_in));
                }
            }
            None
        })
    }

    fn is_link_healthy(&self, addr: &str) -> bool {
        let st = self.ivars().st.borrow();
        let Some(l) = st.links.get(addr) else { return false };
        let connected: bool = unsafe { msg_send![&*l.dev, isConnected] };
        let paired: bool = unsafe { msg_send![&*l.dev, isPaired] };
        let ctrl_st = l.control.as_ref().and_then(Channel::output_stream_status);
        let intr_st = l.interrupt.as_ref().and_then(Channel::output_stream_status);
        link_is_healthy(connected, paired, ctrl_st, intr_st)
    }

    fn open_channels(&self, dev: &AnyObject) {
        let addr = addr_of(dev);
        if self.ivars().st.borrow().links.contains_key(&addr) {
            if self.is_link_healthy(&addr) {
                return;
            }
            self.log(format!("classic {addr}: previous link is gone; opening new keyboard channels"));
            self.drop_link(&addr);
        }
        let paired: bool = unsafe { msg_send![dev, isPaired] };
        let connected: bool = unsafe { msg_send![dev, isConnected] };
        if !paired || !connected {
            self.log(format!("classic {addr}: can't open keyboard channels yet (paired {paired}, linked {connected})"));
            return;
        }
        // The phone's HID host reads the service record as the channels open.
        self.want_record();
        // Prefer CoreBluetooth CBClassicPeer L2CAP directly when exposed: macOS 27's
        // IOBluetooth shim returns `No channel` synchronously for outgoing L2CAP and
        // kills the channel before openComplete ever fires.
        if let Some(peer) = classic_peer_of(dev) {
            let disconnect_note = self.register_disconnect_note(dev);
            let link = Link {
                dev: dev.retain(),
                peer: Some(peer.clone()),
                disconnect_note,
                control: None,
                interrupt: None,
                ready: false,
                first_tx_logged: false,
                since: Instant::now(),
                incoming: false,
            };
            self.ivars().st.borrow_mut().links.insert(addr.clone(), link);
            self.wire_cb_callbacks(&addr, &peer);
            let _: () = unsafe { msg_send![&*peer, openL2CAPChannel: 0x11u16] };
            return;
        }

        let mut out: Option<Retained<AnyObject>> = None;
        let r: i32 = unsafe { msg_send![dev, openL2CAPChannelAsync: &mut out, withPSM: 0x11u16, delegate: self] };
        if r == 0 {
            let disconnect_note = self.register_disconnect_note(dev);
            self.ivars().st.borrow_mut().links.insert(
                addr,
                Link {
                    dev: dev.retain(),
                    peer: None,
                    disconnect_note,
                    control: out.map(Channel::IoBluetooth),
                    interrupt: None,
                    ready: false,
                    first_tx_logged: false,
                    since: Instant::now(),
                    incoming: false,
                },
            );
        } else {
            self.record_channel_failure(&addr, Some(dev), 0x11, r);
        }
    }

    fn wire_cb_callbacks(&self, addr: &str, peer: &AnyObject) {
        let alive_conn = self.ivars().alive_ptr.clone();
        let addr_conn = addr.to_string();
        let connect_cb = RcBlock::new(move |ch: *mut AnyObject, err: *mut NSError| {
            let err_code = unsafe { err.as_ref() }.map(|e| e.code() as i32);
            let ch_ptr = unsafe { ch.as_ref() }.map(|c| unsafe { RetainedObjPtr::into_raw_ptr(c) });
            let psm = unsafe { ch.as_ref() }.map(psm_of).unwrap_or(0);
            let addr = addr_conn.clone();
            let alive = alive_conn.clone();
            DispatchQueue::main().exec_async(move || {
                let raw = alive.load(Ordering::SeqCst);
                if raw == 0 || MainThreadMarker::new().is_none() {
                    if let Some(p) = ch_ptr {
                        drop(unsafe { p.reclaim() });
                    }
                    return;
                }
                let delegate = unsafe { &*(raw as *const Delegate) };
                let ch = ch_ptr.map(|p| unsafe { p.reclaim() });
                delegate.on_cb_l2cap_open(&addr, psm, ch, err_code);
            });
        });

        let alive_disc = self.ivars().alive_ptr.clone();
        let addr_disc = addr.to_string();
        let disconnect_cb = RcBlock::new(move |ch: *mut AnyObject, reason: i32| {
            let ch_raw = ch as usize;
            let psm = unsafe { ch.as_ref() }.map(psm_of).unwrap_or(0);
            let addr = addr_disc.clone();
            let alive = alive_disc.clone();
            DispatchQueue::main().exec_async(move || {
                let raw = alive.load(Ordering::SeqCst);
                if raw == 0 || MainThreadMarker::new().is_none() {
                    return;
                }
                let delegate = unsafe { &*(raw as *const Delegate) };
                delegate.on_cb_l2cap_disconnect(&addr, psm, ch_raw as *const AnyObject, reason);
            });
        });

        unsafe {
            let _: () = msg_send![peer, setConnectL2CAPCallback: &*connect_cb];
            let _: () = msg_send![peer, setDisconnectL2CAPCallback: &*disconnect_cb];
        }
    }

    fn on_cb_l2cap_open(&self, addr: &str, psm: u16, ch: Option<Retained<AnyObject>>, err_code: Option<i32>) {
        if let Some(code) = err_code {
            self.record_channel_failure_inner(addr, None, psm, code, Some(psm));
            return;
        }
        let Some(ch) = ch else {
            self.record_channel_failure_inner(addr, None, psm, -3, Some(psm));
            return;
        };
        let rl: Retained<NSRunLoop> = unsafe { msg_send![class!(NSRunLoop), mainRunLoop] };
        let mode = NSString::from_str("kCFRunLoopCommonModes");
        let input_stream: Option<Retained<AnyObject>> = if psm == 0x11 {
            let s: Option<Retained<AnyObject>> = unsafe { msg_send![&*ch, inputStream] };
            if let Some(ref stream) = s {
                unsafe {
                    let _: () = msg_send![&**stream, setDelegate: self];
                    let _: () = msg_send![&**stream, scheduleInRunLoop: &*rl, forMode: &*mode];
                    let _: () = msg_send![&**stream, open];
                }
            }
            s
        } else {
            None
        };
        let output_stream: Option<Retained<AnyObject>> = unsafe { msg_send![&*ch, outputStream] };
        if let Some(ref stream) = output_stream {
            unsafe {
                let _: () = msg_send![&**stream, setDelegate: self];
                let _: () = msg_send![&**stream, scheduleInRunLoop: &*rl, forMode: &*mode];
                let _: () = msg_send![&**stream, open];
            }
        }
        let handle = Channel::CoreBluetooth { ch, input_stream, output_stream };
        if !self.ivars().st.borrow().links.contains_key(addr) {
            // A channel with no link: the phone opened it itself (it reconnects this
            // way), or it answered after its link was reset. Keep it (releasing it
            // closes it) under a fresh link, unless the phone just refused us.
            if self.ivars().st.borrow().tracker.just_rejected(addr, Instant::now()) {
                return;
            }
            let Some(dev) = device(addr) else { return };
            let peer = classic_peer_of(&dev);
            let disconnect_note = self.register_disconnect_note(&dev);
            self.log(format!("classic {addr}: keyboard channel {psm:#x} opened with no link waiting for it; keeping it"));
            self.ivars().st.borrow_mut().links.insert(
                addr.to_string(),
                Link {
                    dev,
                    peer,
                    disconnect_note,
                    control: None,
                    interrupt: None,
                    ready: false,
                    first_tx_logged: false,
                    since: Instant::now(),
                    incoming: true,
                },
            );
        }
        let open_interrupt = {
            let mut st = self.ivars().st.borrow_mut();
            let Some(link) = st.links.get_mut(addr) else {
                drop(handle);
                return;
            };
            match psm {
                0x11 => {
                    link.control = Some(handle);
                    // The phone opens its interrupt channel itself when it started.
                    if link.incoming { None } else { link.peer.clone() }
                }
                0x13 => {
                    link.interrupt = Some(handle);
                    None
                }
                _ => None,
            }
        };
        match psm {
            0x11 => {
                if let Some(peer) = open_interrupt {
                    let _: () = unsafe { msg_send![&*peer, openL2CAPChannel: 0x13u16] };
                }
            }
            0x13 => {
                self.mark_ready(addr);
            }
            _ => {}
        }
    }

    /// Take keyboard channels the phone opened itself (found on the peer). True if
    /// both were there and the link is now up.
    fn adopt_open_channels(&self, addr: &str, peer: &AnyObject) -> bool {
        let ctrl: Option<Retained<AnyObject>> = unsafe { msg_send![peer, channelWithPSM: 0x11u16] };
        let intr: Option<Retained<AnyObject>> = unsafe { msg_send![peer, channelWithPSM: 0x13u16] };
        let (Some(ctrl), Some(intr)) = (ctrl, intr) else { return false };
        self.log(format!("classic {addr}: the phone opened its keyboard channels; taking them"));
        self.on_cb_l2cap_open(addr, 0x11, Some(ctrl), None);
        self.on_cb_l2cap_open(addr, 0x13, Some(intr), None);
        self.ivars().st.borrow().links.get(addr).is_some_and(|l| l.ready)
    }

    fn on_cb_l2cap_disconnect(&self, addr: &str, psm: u16, ch_ptr: *const AnyObject, reason: i32) {
        let matches_active = {
            let st = self.ivars().st.borrow();
            let Some(link) = st.links.get(addr) else { return };
            let ctrl_match = link.control.as_ref().is_some_and(|c| c.as_ptr() == ch_ptr);
            let intr_match = link.interrupt.as_ref().is_some_and(|c| c.as_ptr() == ch_ptr);
            ctrl_match || intr_match || (ch_ptr.is_null() && !link.ready)
        };
        if !matches_active {
            return;
        }
        let was_ready = self.ivars().st.borrow().links.get(addr).is_some_and(|l| l.ready);
        if !was_ready {
            let effective = if reason != 0 { reason } else { REMOTE_REJECTED_REASON };
            self.record_channel_failure_inner(addr, None, psm, effective, Some(psm));
        } else {
            self.drop_link_inner(addr, Some(psm));
        }
    }

    fn attach_open_channel(
        &self,
        addr: &str,
        dev: &AnyObject,
        peer: Option<Retained<AnyObject>>,
        psm: u16,
        handle: Channel,
    ) {
        let became_ready = {
            let has_entry = self.ivars().st.borrow().links.contains_key(addr);
            let disconnect_note = if has_entry { None } else { self.register_disconnect_note(dev) };
            let mut st = self.ivars().st.borrow_mut();
            let link = st.links.entry(addr.to_string()).or_insert_with(|| Link {
                dev: dev.retain(),
                peer,
                disconnect_note,
                control: None,
                interrupt: None,
                ready: false,
                first_tx_logged: false,
                since: Instant::now(),
                incoming: false,
            });
            match psm {
                0x11 => link.control = Some(handle),
                0x13 => link.interrupt = Some(handle),
                _ => return,
            }
            link.control.is_some() && link.interrupt.is_some()
        };
        if became_ready {
            self.mark_ready(addr);
        }
    }

    fn mark_ready(&self, addr: &str) {
        let up = {
            let mut st = self.ivars().st.borrow_mut();
            let up = match st.links.get_mut(addr) {
                Some(l) if l.control.is_some() && l.interrupt.is_some() && !l.ready => {
                    l.ready = true;
                    true
                }
                _ => false,
            };
            // Only a link that really came up resets the retry back-off: clearing it
            // on a half-open link (one channel, then a refusal) retried every 20 s.
            if up {
                st.tracker.clear_at(addr);
                st.logged_rejections.remove(addr);
            }
            up
        };
        if up {
            self.log(format!("classic {addr}: keyboard and mouse channels open"));
            (self.ivars().emit)(ClassicEvent::Up(addr.to_string()));
        }
    }

    fn record_channel_failure(&self, addr: &str, dev_opt: Option<&AnyObject>, psm: u16, status: i32) {
        self.record_channel_failure_inner(addr, dev_opt, psm, status, None);
    }

    fn record_channel_failure_inner(
        &self,
        addr: &str,
        dev_opt: Option<&AnyObject>,
        psm: u16,
        status: i32,
        already_closed_psm: Option<u16>,
    ) {
        let dev_owned = dev_opt
            .map(AnyObject::retain)
            .or_else(|| self.ivars().st.borrow().links.get(addr).map(|l| l.dev.clone()))
            .or_else(|| device(addr));
        let name = dev_owned.as_deref().and_then(name_of_dev).unwrap_or_else(|| addr.to_string());
        self.drop_link_inner(addr, already_closed_psm);
        let should_log_rejection = {
            let mut st = self.ivars().st.borrow_mut();
            st.tracker.record_failure_at(addr, status, Instant::now());
            status == REMOTE_REJECTED_REASON && st.logged_rejections.insert(addr.to_string())
        };
        if should_log_rejection {
            (self.ivars().emit)(ClassicEvent::Log(format!(
                "classic HID to {name} ({addr}) rejected by phone (reason {status}): enable 'Input device' in phone Bluetooth settings or Forget & re-pair while oneCursor is running"
            )));
        } else if status != REMOTE_REJECTED_REASON {
            (self.ivars().emit)(ClassicEvent::Log(format!(
                "classic HID channel {psm:#x} to {name} ({addr}) failed (status {status:#x})"
            )));
        }
    }

    /// Forget a link (closing whatever channel is still open); tell the app if it was up.
    fn drop_link(&self, addr: &str) {
        self.drop_link_inner(addr, None);
    }

    fn drop_link_inner(&self, addr: &str, already_closed_psm: Option<u16>) {
        let link = self.ivars().st.borrow_mut().links.remove(addr);
        let Some(link) = link else { return };
        if let Some(note) = link.disconnect_note {
            let _: () = unsafe { msg_send![&*note, unregister] };
        }
        let peer_ref = link.peer.as_deref();
        if let Some(ch) = link.interrupt
            && already_closed_psm != Some(0x13)
        {
            ch.close(peer_ref, 0x13);
        }
        if let Some(ch) = link.control
            && already_closed_psm != Some(0x11)
        {
            ch.close(peer_ref, 0x11);
        }
        if link.ready {
            (self.ivars().emit)(ClassicEvent::Down(addr.to_string()));
        }
    }
}

/// Classic Bluetooth HID for hosts that don't use Bluetooth LE HID.
pub struct ClassicHid {
    delegate: Retained<Delegate>,
    _connect_note: Option<Retained<AnyObject>>,
    _incoming_ctrl_note: Option<Retained<AnyObject>>,
    _incoming_intr_note: Option<Retained<AnyObject>>,
    alive_ptr: Arc<AtomicUsize>,
}

impl Drop for ClassicHid {
    fn drop(&mut self) {
        let addrs: Vec<String> = self.delegate.ivars().st.borrow().links.keys().cloned().collect();
        for addr in addrs {
            self.delegate.drop_link(&addr);
        }
        self.alive_ptr.store(0, Ordering::SeqCst);
        for note in [
            &self._connect_note,
            &self._incoming_ctrl_note,
            &self._incoming_intr_note,
        ]
        .into_iter()
        .flatten()
        {
            let _: () = unsafe { msg_send![&**note, unregister] };
        }
        let rec = self.delegate.ivars().st.borrow_mut().record.take();
        if let Some(rec) = rec {
            let _: i32 = unsafe { msg_send![&*rec, removeServiceRecord] };
        }
    }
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
        ("0200", uint(0x0100, 2)),
        ("0201", uint(0x0111, 2)),
        ("0202", uint(0xC0, 1)),
        ("0203", uint(0, 1)),
        ("0204", boolean(true)),
        ("0205", boolean(true)),
        ("0206", seq(vec![seq(vec![uint(0x22, 1), descriptor])])),
        ("0207", seq(vec![seq(vec![uint(0x0409, 2), uint(0x0100, 2)])])),
        ("0208", boolean(false)),
        ("0209", boolean(true)),
        ("020A", boolean(true)),
        ("020B", uint(0x0101, 2)),
        ("020C", uint(0x0C80, 2)),
        ("020D", boolean(true)),
        ("020E", boolean(true)),
    ];
    let keys: Vec<Retained<NSString>> = entries.iter().map(|(k, _)| NSString::from_str(k)).collect();
    let key_refs: Vec<&NSString> = keys.iter().map(|k| &**k).collect();
    let val_refs: Vec<&AnyObject> = entries.iter().map(|(_, v)| &**v).collect();
    any(NSDictionary::from_slices(&key_refs, &val_refs))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Candidate {
    addr: String,
    name: String,
    kind: ClassicKind,
    connected: bool,
}

fn name_of_dev(d: &AnyObject) -> Option<String> {
    let name: Option<Retained<NSString>> = unsafe { msg_send![d, name] };
    name.map(|n| n.to_string()).filter(|n| !n.is_empty())
}

fn kind_from_cod(major: u32, minor: u32) -> ClassicKind {
    match (major, minor) {
        (0x02, _) => ClassicKind::Phone,
        (0x01, 0x07) => ClassicKind::Tablet,
        _ => ClassicKind::Computer,
    }
}

fn is_apple_name(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower.contains("iphone") || lower.contains("ipad") || lower.contains("mac")
}

/// A classic HID candidate: phones (0x02), Android tablets (0x01 minor 0x07),
/// or computers/other explicitly registered by the app in `known`.
fn is_candidate_parts(name: &str, major: u32, minor: u32, is_known: bool) -> bool {
    if is_apple_name(name) {
        return false;
    }
    match (major, minor) {
        (0x02, _) | (0x01, 0x07) => true,
        (0x01, _) => is_known,
        _ => false,
    }
}

fn is_candidate_device(d: &AnyObject, is_known: bool) -> bool {
    let name = name_of_dev(d).unwrap_or_default();
    let major: u32 = unsafe { msg_send![d, deviceClassMajor] };
    let minor: u32 = unsafe { msg_send![d, deviceClassMinor] };
    is_candidate_parts(&name, major, minor, is_known)
}

/// Deduplicates `IOBluetoothDevice::pairedDevices()`, keeping the connected
/// or named entry if macOS reports duplicates for an address.
fn dedup_candidates(raw: Vec<Candidate>) -> Vec<Candidate> {
    let mut map: BTreeMap<String, Candidate> = BTreeMap::new();
    for c in raw {
        if c.addr.is_empty() {
            continue;
        }
        match map.get_mut(&c.addr) {
            Some(existing) => {
                existing.connected |= c.connected;
                if existing.name.is_empty() && !c.name.is_empty() {
                    existing.name = c.name;
                }
            }
            None => {
                map.insert(c.addr.clone(), c);
            }
        }
    }
    map.into_values().collect()
}

/// Names of paired devices with a classic link to this Mac right now (any profile).
/// A Windows PC that reconnects "oneCursor" from its side gets only the classic audio
/// link this way, not the keyboard and mouse: the window says so instead of "Offline".
pub fn classic_connected_names() -> Vec<String> {
    let arr: Option<Retained<NSArray<AnyObject>>> = unsafe { msg_send![class!(IOBluetoothDevice), pairedDevices] };
    let Some(arr) = arr else { return Vec::new() };
    arr.iter()
        .filter(|d| unsafe { msg_send![&**d, isConnected] })
        .filter_map(|d| name_of_dev(&d))
        .filter(|n| !n.is_empty())
        .collect()
}

/// Paired devices that can be classic HID hosts for us.
fn candidates(known: &BTreeSet<String>) -> Vec<Candidate> {
    let arr: Option<Retained<NSArray<AnyObject>>> = unsafe { msg_send![class!(IOBluetoothDevice), pairedDevices] };
    let Some(arr) = arr else { return Vec::new() };
    let raw = arr
        .iter()
        .filter_map(|d| {
            let addr = addr_of(&d);
            let name = name_of_dev(&d).unwrap_or_default();
            let major: u32 = unsafe { msg_send![&*d, deviceClassMajor] };
            let minor: u32 = unsafe { msg_send![&*d, deviceClassMinor] };
            if !is_candidate_parts(&name, major, minor, known.contains(&addr)) {
                return None;
            }
            let paired: bool = unsafe { msg_send![&*d, isPaired] };
            if !paired {
                return None;
            }
            let connected: bool = unsafe { msg_send![&*d, isConnected] };
            Some(Candidate { addr, name, kind: kind_from_cod(major, minor), connected })
        })
        .collect();
    dedup_candidates(raw)
}

fn device(addr: &str) -> Option<Retained<AnyObject>> {
    let ns = NSString::from_str(addr);
    unsafe { msg_send![class!(IOBluetoothDevice), deviceWithAddressString: &*ns] }
}

fn publish_sdp() -> Option<Retained<AnyObject>> {
    unsafe { msg_send![class!(IOBluetoothSDPServiceRecord), publishedServiceRecordWithDictionary: &*sdp_record()] }
}

impl ClassicHid {
    pub fn new(mtm: MainThreadMarker, emit: impl Fn(ClassicEvent) + 'static) -> Self {
        let alive_ptr = Arc::new(AtomicUsize::new(0));
        let delegate = Delegate::alloc(mtm).set_ivars(DelegateIvars {
            st: RefCell::new(State::default()),
            emit: Box::new(emit),
            alive_ptr: alive_ptr.clone(),
        });
        let delegate: Retained<Delegate> = unsafe { msg_send![super(delegate), init] };
        alive_ptr.store((&*delegate as *const Delegate) as usize, Ordering::SeqCst);

        // The service record is not published here: see `record_needed`.
        // `ONECURSOR_NO_RADIO` (a copy taking pictures of the window): listen to nothing,
        // so it can never page, adopt or publish beside the copy running the devices.
        let radio_off = std::env::var("ONECURSOR_NO_RADIO").is_ok();
        let connect_note: Option<Retained<AnyObject>> = if radio_off { None } else { unsafe {
            msg_send![
                class!(IOBluetoothDevice),
                registerForConnectNotifications: &*delegate,
                selector: objc2::sel!(deviceConnected:device:)
            ]
        } };
        let incoming_ctrl_note: Option<Retained<AnyObject>> = if radio_off { None } else { unsafe {
            msg_send![
                class!(IOBluetoothL2CAPChannel),
                registerForChannelOpenNotifications: &*delegate,
                selector: objc2::sel!(incomingChannelOpened:channel:),
                withPSM: 0x11u16,
                direction: DIR_INCOMING
            ]
        } };
        let incoming_intr_note: Option<Retained<AnyObject>> = if radio_off { None } else { unsafe {
            msg_send![
                class!(IOBluetoothL2CAPChannel),
                registerForChannelOpenNotifications: &*delegate,
                selector: objc2::sel!(incomingChannelOpened:channel:),
                withPSM: 0x13u16,
                direction: DIR_INCOMING
            ]
        } };
        Self {
            delegate,
            _connect_note: connect_note,
            _incoming_ctrl_note: incoming_ctrl_note,
            _incoming_intr_note: incoming_intr_note,
            alive_ptr,
        }
    }

    /// Whether the classic keyboard service record is published right now.
    pub fn published(&self) -> bool {
        self.delegate.ivars().st.borrow().record.is_some()
    }

    /// "Add a device" opened or closed: the record stays off meanwhile unless an
    /// Android phone is linking (see `record_needed`).
    pub fn set_adding(&self, on: bool) {
        self.delegate.ivars().st.borrow_mut().adding = on;
        self.delegate.sync_record();
    }

    /// Non-destructive refresh: links and retry timers are left alone (resetting the
    /// timers made every window open page every offline phone again).
    pub fn refresh_non_destructive(&self) -> bool {
        self.delegate.sync_record();
        true
    }

    /// Start classic connection tracking afresh (retry timers cleared).
    pub fn republish(&self) -> bool {
        self.delegate.ivars().st.borrow_mut().tracker.reset_all();
        self.delegate.sync_record();
        true
    }

    /// Bluetooth turned back on. Retry state was cleared when it went off, and the
    /// record (if one is needed) is published by the next `tick`.
    pub fn on_powered_on(&self) {
        self.delegate.sync_record();
    }

    /// Called when Bluetooth turns off or resets: drop all active Classic links immediately,
    /// reset connection tracker state, and invalidate cached SDP so the next power-on republishes.
    pub fn on_powered_off(&self) {
        let addrs: Vec<String> = self.delegate.ivars().st.borrow().links.keys().cloned().collect();
        for addr in addrs {
            self.delegate.drop_link(&addr);
        }
        let mut st = self.delegate.ivars().st.borrow_mut();
        st.tracker.reset_all();
        st.logged_rejections.clear();
        // macOS forgets published records when Bluetooth goes off.
        st.record = None;
    }

    /// Addresses the app has registered as devices: reconnect to them from the Mac.
    pub fn set_known(&self, known: BTreeSet<String>) {
        self.delegate.ivars().st.borrow_mut().known = known;
    }

    /// Manually initiate (or retry) a Classic HID connection to `addr`.
    pub fn connect(&self, raw_addr: &str) -> bool {
        let addr = raw_addr.strip_prefix(PREFIX).unwrap_or(raw_addr).to_lowercase();
        if self.is_ready(&addr) {
            return true;
        }
        let now = Instant::now();
        let has_link = self.delegate.ivars().st.borrow().links.contains_key(&addr);
        if has_link {
            if self.delegate.is_link_healthy(&addr) {
                return false;
            }
            self.delegate.drop_link(&addr);
        }
        {
            let mut st = self.delegate.ivars().st.borrow_mut();
            if !st.tracker.allow_manual_connect_at(&addr, now) {
                return false;
            }
            st.logged_rejections.remove(&addr);
        }
        let Some(dev) = device(&addr) else { return false };
        let connected: bool = unsafe { msg_send![&*dev, isConnected] };
        let name = name_of_dev(&dev).unwrap_or_else(|| addr.clone());
        if connected {
            (self.delegate.ivars().emit)(ClassicEvent::Log(format!("classic opening HID channels to {name} ({addr})")));
            self.delegate.open_channels(&dev);
            true
        } else {
            self.delegate.ivars().st.borrow_mut().tracker.begin_connect_at(&addr, now);
            (self.delegate.ivars().emit)(ClassicEvent::Log(format!("classic connecting to {name} ({addr})")));
            let r: i32 = unsafe { msg_send![&*dev, openConnection: &*self.delegate] };
            if r != 0 {
                self.delegate.ivars().st.borrow_mut().tracker.finish_connect_at(&addr, r, now);
                (self.delegate.ivars().emit)(ClassicEvent::Log(format!("classic connect start failed for {addr} ({r:#x})")));
                false
            } else {
                true
            }
        }
    }

    /// Disconnect a Classic HID link cleanly and suppress auto-reconnect until re-initiated.
    pub fn disconnect(&self, raw_addr: &str) -> bool {
        let addr = raw_addr.strip_prefix(PREFIX).unwrap_or(raw_addr).to_lowercase();
        self.delegate.ivars().st.borrow_mut().tracker.suppress_auto_page(&addr);
        self.delegate.drop_link(&addr);
        if let Some(dev) = device(&addr) {
            let _: i32 = unsafe { msg_send![&*dev, closeConnection] };
            true
        } else {
            false
        }
    }

    /// Current connection / backoff status for one Classic peer.
    pub fn status_of(&self, raw_addr: &str) -> ClassicLinkState {
        let addr = raw_addr.strip_prefix(PREFIX).unwrap_or(raw_addr).to_lowercase();
        let st = self.delegate.ivars().st.borrow();
        let link_ready = st.links.get(&addr).map(|l| l.ready);
        st.tracker.status_of(&addr, link_ready, Instant::now())
    }

    /// Classic Android phones/tablets paired in macOS Bluetooth that are NOT yet registered
    /// in `known` (e.g. connected on macOS like Galaxy A04e while HID L2CAP failed/rejected).
    pub fn unlinked_candidates(&self, known: &BTreeSet<String>) -> Vec<ClassicCandidateInfo> {
        let now = Instant::now();
        let st = self.delegate.ivars().st.borrow();
        let raw_known: BTreeSet<String> = known
            .iter()
            .filter_map(|p| p.strip_prefix(PREFIX))
            .map(str::to_lowercase)
            .collect();
        let mut out: Vec<ClassicCandidateInfo> = candidates(&raw_known)
            .into_iter()
            .filter(|c| !raw_known.contains(&c.addr))
            .map(|c| {
                let link_ready = st.links.get(&c.addr).map(|l| l.ready);
                let status = st.tracker.status_of(&c.addr, link_ready, now);
                let rejected_hid = st.tracker.rejected_hid.contains(&c.addr) || status.is_rejected_hid();
                let last_error = st.tracker.last_errors.get(&c.addr).copied();
                ClassicCandidateInfo {
                    addr: c.addr,
                    name: c.name,
                    kind: c.kind,
                    acl_connected: c.connected,
                    status,
                    rejected_hid,
                    last_error,
                }
            })
            .collect();
        out.sort_by(|a, b| {
            b.acl_connected
                .cmp(&a.acl_connected)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                .then_with(|| a.addr.cmp(&b.addr))
        });
        out
    }

    /// Call every few seconds: prune dead/unpaired links, republish SDP if missing,
    /// open HID channels to linked candidates, and page offline known devices with backoff.
    ///
    /// `allow_page` = false skips paging devices that aren't linked (a Bluetooth LE
    /// host is being set up and must not be starved of radio time); channels to
    /// phones that are already linked are still opened.
    pub fn tick(&self, allow_page: bool) {
        if std::env::var_os("ONECURSOR_NO_RADIO").is_some() {
            return;
        }
        self.delegate.sync_record();
        let now = Instant::now();
        // Prune any link whose ACL disconnected, pairing was forgotten, or L2CAP stream died.
        let active_addrs: Vec<String> = self.delegate.ivars().st.borrow().links.keys().cloned().collect();
        for addr in active_addrs {
            if !self.delegate.is_link_healthy(&addr) {
                let name = Self::name_of(&addr).unwrap_or_else(|| addr.clone());
                self.delegate.drop_link(&addr);
                (self.delegate.ivars().emit)(ClassicEvent::Log(format!(
                    "classic disconnected/unpaired link pruned: {name} ({addr})"
                )));
            }
        }
        // A half-open L2CAP attempt the phone never answered blocks every retry: give up on it.
        let stale: Vec<String> = {
            let st = self.delegate.ivars().st.borrow();
            st.links
                .iter()
                .filter(|(_, l)| !l.ready && now.saturating_duration_since(l.since).as_secs_f64() > L2CAP_STALE_SECS)
                .map(|(a, _)| a.clone())
                .collect()
        };
        for a in stale {
            let name = Self::name_of(&a).unwrap_or_else(|| a.clone());
            (self.delegate.ivars().emit)(ClassicEvent::Log(format!(
                "classic {name} ({a}): keyboard channels didn't open within {L2CAP_STALE_SECS:.0} s; will retry"
            )));
            self.delegate.drop_link(&a);
            self.delegate.ivars().st.borrow_mut().tracker.record_failure_at(&a, -2, now);
        }
        let known = self.delegate.ivars().st.borrow().known.clone();
        // Phones with the fewest recent failures first: an offline phone must not keep
        // one that just came back waiting behind its page.
        let mut cands = candidates(&known);
        {
            let st = self.delegate.ivars().st.borrow();
            cands.sort_by_key(|c| (!c.connected, st.tracker.backoff.get(&c.addr).map_or(0, |b| b.failures)));
        }
        for c in cands {
            let addr = c.addr;
            if c.connected {
                // Listen for channels the phone opens itself, and let it go first.
                let wait = {
                    let mut st = self.delegate.ivars().st.borrow_mut();
                    match st.open_after.get(&addr).copied() {
                        Some(t) if now < t => true,
                        Some(_) => {
                            st.open_after.remove(&addr);
                            false
                        }
                        None => false,
                    }
                };
                if !self.delegate.ivars().st.borrow().links.contains_key(&addr)
                    && let Some(dev) = device(&addr)
                    && let Some(peer) = classic_peer_of(&dev)
                {
                    self.delegate.wire_cb_callbacks(&addr, &peer);
                    // Channels the phone opened itself arrive without a callback on
                    // macOS 27; they sit on the peer. Take them if both are there.
                    if self.delegate.adopt_open_channels(&addr, &peer) {
                        continue;
                    }
                }
                if wait {
                    continue;
                }
            } else if !allow_page {
                continue;
            }
            let allowed = {
                let mut st = self.delegate.ivars().st.borrow_mut();
                let has_link = st.links.contains_key(&addr);
                let is_known = st.known.contains(&addr);
                let allowed = st.tracker.can_auto_page(&addr, c.connected, is_known, has_link, now);
                if allowed && !c.connected {
                    st.tracker.begin_connect_at(&addr, now);
                }
                allowed
            };
            if !allowed {
                continue;
            }
            let Some(dev) = device(&addr) else {
                self.delegate.ivars().st.borrow_mut().tracker.clear_at(&addr);
                continue;
            };
            if c.connected {
                self.delegate.open_channels(&dev);
            } else {
                let r: i32 = unsafe { msg_send![&*dev, openConnection: &*self.delegate] };
                if r != 0 {
                    self.delegate.ivars().st.borrow_mut().tracker.finish_connect_at(&addr, r, now);
                }
            }
        }
    }

    pub fn is_ready(&self, addr: &str) -> bool {
        self.delegate.ivars().st.borrow().links.get(addr).is_some_and(|l| l.ready)
    }

    /// Send one report as a HIDP DATA frame on the interrupt channel.
    pub fn send(&self, addr: &str, report: &Report) -> SendResult {
        let ch = match self.delegate.ivars().st.borrow().links.get(addr) {
            Some(l) if l.ready => l.interrupt.clone(),
            _ => None,
        };
        let Some(ch) = ch else { return SendResult::NotSubscribed };
        let frame = encode_hidp_interrupt_frame(Topology::Composite, report);
        match ch.send_interrupt_frame(&frame) {
            Ok(()) => {
                let log_first = {
                    let mut st = self.delegate.ivars().st.borrow_mut();
                    st.links
                        .get_mut(addr)
                        .is_some_and(|l| !std::mem::replace(&mut l.first_tx_logged, true))
                };
                if log_first {
                    (self.delegate.ivars().emit)(ClassicEvent::Log(format!(
                        "classic HID interrupt tx active for {addr} ({} B)",
                        frame.len()
                    )));
                }
                SendResult::Sent
            }
            // -2 = dead/errored NSStream, -3 = missing output stream: drop link immediately.
            Err(-2) | Err(-3) => {
                (self.delegate.ivars().emit)(ClassicEvent::Log(format!(
                    "classic HID interrupt stream closed for {addr} — dropping link"
                )));
                self.delegate.drop_link(addr);
                SendResult::NotSubscribed
            }
            // -1 = stream full (`!hasSpaceAvailable`): only Busy if link & streams are still healthy.
            Err(_) => {
                if self.delegate.is_link_healthy(addr) {
                    SendResult::Busy
                } else {
                    self.delegate.drop_link(addr);
                    SendResult::NotSubscribed
                }
            }
        }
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
        device(addr).and_then(|d| name_of_dev(&d))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracker_blocks_duplicate_in_flight_and_applies_backoff() {
        let t0 = Instant::now();
        let mut tr = ConnectTracker::default();
        let a = "9c-9e-d5-2c-b1-d6";

        assert!(tr.can_auto_page(a, false, true, false, t0));
        tr.begin_connect_at(a, t0);
        // Must not fire again while in-flight.
        assert!(!tr.can_auto_page(a, false, true, false, t0 + Duration::from_secs(6)));
        assert_eq!(tr.status_of(a, None, t0 + Duration::from_secs(6)), ClassicLinkState::Connecting);

        // Failure #1 -> 20 s backoff.
        tr.finish_connect_at(a, 0x149, t0 + Duration::from_secs(15));
        assert!(!tr.can_auto_page(a, false, true, false, t0 + Duration::from_secs(30)));
        assert!(tr.can_auto_page(a, false, true, false, t0 + Duration::from_secs(36)));

        // Failures #2 (60 s), #3 (180 s), #4 (600 s, and every one after).
        tr.finish_connect_at(a, 0x149, t0 + Duration::from_secs(40));
        assert!(!tr.can_auto_page(a, false, true, false, t0 + Duration::from_secs(95)));
        assert!(tr.can_auto_page(a, false, true, false, t0 + Duration::from_secs(101)));

        tr.finish_connect_at(a, 0x149, t0 + Duration::from_secs(110));
        tr.finish_connect_at(a, 0x149, t0 + Duration::from_secs(300));
        assert!(matches!(
            tr.status_of(a, None, t0 + Duration::from_secs(310)),
            ClassicLinkState::BackingOff { attempts: 4, .. }
        ));
        // An unreachable phone is paged once per 10 minutes from then on.
        assert!(!tr.can_auto_page(a, false, true, false, t0 + Duration::from_secs(880)));
        assert!(tr.can_auto_page(a, false, true, false, t0 + Duration::from_secs(901)));

        // Cannot page a second offline peer while one offline connect is in-flight.
        tr.begin_connect_at(a, t0 + Duration::from_secs(901));
        assert!(!tr.can_auto_page("cc-dd", false, true, false, t0 + Duration::from_secs(905)));

        // Manual retry clears backoff (after debounce).
        assert!(tr.allow_manual_connect_at(a, t0 + Duration::from_secs(940)));
        assert!(tr.can_auto_page(a, false, true, false, t0 + Duration::from_secs(940)));
    }

    #[test]
    fn a_link_still_opening_is_not_thrown_away() {
        let t0 = Instant::now();
        // Channels asked for 0.1 s ago: still opening, keep it.
        assert!(opening(false, t0, t0 + Duration::from_millis(100)));
        // Up already: not "opening" (it's ready), kept by the ready check.
        assert!(!opening(true, t0, t0 + Duration::from_millis(100)));
        // Never answered: stale, may be replaced.
        assert!(!opening(false, t0, t0 + Duration::from_secs(11)));
    }

    #[test]
    fn keyboard_record_is_up_only_around_android_activity() {
        let now = Instant::now();
        // No Android phone: an iPhone or PC looking at this Mac must not find it.
        assert!(!record_needed(0, false, 0, None, now));
        assert!(!record_needed(0, false, 0, Some(now - Duration::from_secs(1)), now));
        // A known Android phone: up, so the phone's own reconnects reach oneCursor.
        assert!(record_needed(1, false, 0, None, now));
        // Adding a device (an iPhone may pair): off, unless an Android phone is linking.
        assert!(!record_needed(1, true, 0, None, now));
        assert!(record_needed(1, true, 1, None, now));
        assert!(record_needed(0, true, 0, Some(now + Duration::from_secs(5)), now));
    }

    #[test]
    fn repeated_connect_clicks_make_one_attempt() {
        let t0 = Instant::now();
        let mut tr = ConnectTracker::default();
        let a = "34-f0-43-2a-c9-42";
        assert!(tr.allow_manual_connect_at(a, t0));
        // The phone refuses within milliseconds; clicking again must not retry yet.
        tr.record_failure_at(a, REMOTE_REJECTED_REASON, t0 + Duration::from_millis(40));
        for ms in [200, 400, 1000, 3900] {
            assert!(!tr.allow_manual_connect_at(a, t0 + Duration::from_millis(ms)));
        }
        // A phone that re-links straight after refusing doesn't restart the attempt either.
        assert!(tr.just_rejected(a, t0 + Duration::from_millis(500)));
        assert!(!tr.just_rejected(a, t0 + Duration::from_secs(6)));
        assert!(tr.allow_manual_connect_at(a, t0 + Duration::from_secs(5)));
        // Another phone is not held back by this one.
        assert!(tr.allow_manual_connect_at("9c-9e-d5-2c-b1-d6", t0 + Duration::from_millis(100)));
    }

    #[test]
    fn dedup_candidates_prefers_connected_and_named() {
        let dedup = dedup_candidates(vec![
            Candidate { addr: "aa-bb".into(), name: String::new(), kind: ClassicKind::Phone, connected: false },
            Candidate { addr: "aa-bb".into(), name: "Redmi".into(), kind: ClassicKind::Phone, connected: true },
            Candidate { addr: "cc-dd".into(), name: "Galaxy".into(), kind: ClassicKind::Phone, connected: false },
        ]);
        assert_eq!(dedup, vec![
            Candidate { addr: "aa-bb".into(), name: "Redmi".into(), kind: ClassicKind::Phone, connected: true },
            Candidate { addr: "cc-dd".into(), name: "Galaxy".into(), kind: ClassicKind::Phone, connected: false },
        ]);
    }

    #[test]
    fn candidate_filtering_skips_apple_and_unknown_computers() {
        assert!(is_candidate_parts("Redmi 13C 5G", 0x02, 0x03, false));
        assert!(is_candidate_parts("Galaxy A04e", 0x02, 0x03, false));
        assert!(is_candidate_parts("Galaxy Tab", 0x01, 0x07, false));
        assert!(!is_candidate_parts("NONU", 0x01, 0x03, false));
        assert!(is_candidate_parts("NONU", 0x01, 0x03, true));
        assert!(!is_candidate_parts("mahendra's iPhone", 0x02, 0x03, true));
    }

    #[test]
    fn hidp_control_handshake_responses() {
        use oc_hid::{KeyboardReport, MouseReport, ConsumerReport, ReportId};
        assert_eq!(hidp_control_reply(&[]), None);
        assert_eq!(hidp_control_reply(&[0x10]), None);
        assert_eq!(hidp_control_reply(&[0x15]), None);
        assert_eq!(hidp_control_reply(&[0x51, 0x01]), Some(vec![0x00]));
        assert_eq!(hidp_control_reply(&[0x71]), Some(vec![0x00]));
        assert_eq!(hidp_control_reply(&[0x90, 0x00]), Some(vec![0x00]));
        assert_eq!(hidp_control_reply(&[0x60]), Some(vec![0xA0, 0x01]));
        assert_eq!(hidp_control_reply(&[0x80]), Some(vec![0xA0, 0x00]));
        assert_eq!(hidp_control_reply(&[0xB0]), Some(vec![0x03]));

        let kb = encode_hidp_interrupt_frame(Topology::Composite, &Report::Keyboard(KeyboardReport::EMPTY));
        assert_eq!(&kb[..2], &[0xA1, ReportId::Keyboard as u8]);
        assert_eq!(kb.len(), 10);

        let ms = encode_hidp_interrupt_frame(
            Topology::Composite,
            &Report::Mouse(MouseReport { buttons: 1, x: -4, y: 12, wheel: 0, pan: 0 }),
        );
        assert_eq!(&ms[..2], &[0xA1, ReportId::Mouse as u8]);
        assert_eq!(ms.len(), 9);

        let cs = encode_hidp_interrupt_frame(Topology::Composite, &Report::Consumer(ConsumerReport { usage: 0x00E9 }));
        assert_eq!(&cs[..2], &[0xA1, ReportId::Consumer as u8]);
        assert_eq!(cs.len(), 4);
    }

    #[test]
    fn tracker_tracks_remote_rejection_and_resets_cleanly() {
        let t0 = Instant::now();
        let mut tr = ConnectTracker::default();
        let addr = "34-f0-43-2a-c9-42";

        tr.record_failure_at(addr, REMOTE_REJECTED_REASON, t0);
        assert!(tr.rejected_hid.contains(addr));
        assert_eq!(tr.last_errors.get(addr).copied(), Some(REMOTE_REJECTED_REASON));
        let st = tr.status_of(addr, None, t0 + Duration::from_secs(1));
        assert!(st.is_rejected_hid());

        // A refused phone is not paged again during its back-off.
        assert!(!tr.can_auto_page(addr, true, false, false, t0 + Duration::from_secs(1)));

        // `allow_manual_connect_at` clears both rejection flag and backoff.
        tr.record_failure_at(addr, REMOTE_REJECTED_REASON, t0);
        assert!(tr.allow_manual_connect_at(addr, t0 + Duration::from_secs(2)));
        assert!(!tr.rejected_hid.contains(addr));
    }

    #[test]
    fn kind_from_cod_maps_phones_tablets_and_computers() {
        assert_eq!(kind_from_cod(0x02, 0x03), ClassicKind::Phone);
        assert_eq!(kind_from_cod(0x01, 0x07), ClassicKind::Tablet);
        assert_eq!(kind_from_cod(0x01, 0x03), ClassicKind::Computer);
    }

    #[test]
    fn sdp_dictionary_includes_required_hid_profile_attributes() {
        // Basic smoke check on MainThreadOnly/Foundation container creation for SDP entries:
        // ensures our HID descriptor and attribute keys encode cleanly into NS objects.
        let rec = sdp_record();
        let keys = [
            "0001", "0004", "0005", "0006", "0009", "000D", "0100", "0101", "0102", "0200",
            "0201", "0202", "0203", "0204", "0205", "0206", "0207", "0208", "0209", "020A",
            "020B", "020C", "020D", "020E",
        ];
        for k in keys {
            let ns_key = NSString::from_str(k);
            let val: Option<Retained<AnyObject>> = unsafe { msg_send![&*rec, objectForKey: &*ns_key] };
            assert!(val.is_some(), "missing SDP attribute {k}");
        }
    }

    #[test]
    fn samsung_acl_rejection_and_manual_retry_lifecycle() {
        let t0 = Instant::now();
        let mut tr = ConnectTracker::default();
        let samsung = "34-f0-43-2a-c9-42";

        // Samsung is ACL-connected on macOS but not yet registered as HID:
        assert!(tr.can_auto_page(samsung, true, false, false, t0));
        // Phone rejects PSM 0x11 with `reason 431`:
        tr.record_failure_at(samsung, REMOTE_REJECTED_REASON, t0 + Duration::from_secs(1));
        assert!(tr.status_of(samsung, None, t0 + Duration::from_secs(2)).is_rejected_hid());
        // Should back off and NOT hammer bluetoothd on every 2s tick:
        assert!(!tr.can_auto_page(samsung, true, false, false, t0 + Duration::from_secs(5)));
        // Once user enables "Input device" and clicks Connect in UI:
        assert!(tr.allow_manual_connect_at(samsung, t0 + Duration::from_secs(6)));
        assert!(!tr.status_of(samsung, None, t0 + Duration::from_secs(6)).is_rejected_hid());
        // When both channels come up (`link_ready = Some(true)`), tracker status is Ready:
        tr.clear_at(samsung);
        assert_eq!(tr.status_of(samsung, Some(true), t0 + Duration::from_secs(7)), ClassicLinkState::Ready);
    }

    #[test]
    fn link_health_drops_on_disconnect_unpair_or_dead_stream() {
        assert!(link_is_healthy(true, true, Some(2), Some(2)));
        assert!(link_is_healthy(true, true, None, None));

        // Disconnected ACL or forgotten pairing must drop the link immediately:
        assert!(!link_is_healthy(false, true, Some(2), Some(2)));
        assert!(!link_is_healthy(true, false, Some(2), Some(2)));
        assert!(!link_is_healthy(false, false, None, None));

        // Dead NSStream statuses (5=AtEnd, 6=Closed, 7=Error) must drop even if ACL is up:
        assert!(!link_is_healthy(true, true, Some(5), Some(2)));
        assert!(!link_is_healthy(true, true, Some(2), Some(6)));
        assert!(!link_is_healthy(true, true, Some(2), Some(7)));
    }

    #[test]
    fn stream_event_classification_handles_data_space_error_and_end() {
        assert_eq!(classify_stream_event(1), StreamAction::Ignore);
        assert_eq!(classify_stream_event(NS_STREAM_HAS_BYTES_AVAILABLE), StreamAction::ReadBytes);
        assert_eq!(classify_stream_event(NS_STREAM_HAS_SPACE_AVAILABLE), StreamAction::ReadyToWrite);
        assert_eq!(classify_stream_event(NS_STREAM_ERROR_OCCURRED), StreamAction::DropLink);
        assert_eq!(classify_stream_event(NS_STREAM_END_ENCOUNTERED), StreamAction::DropLink);
        // Combined masks containing Error or End take priority and drop the link.
        assert_eq!(
            classify_stream_event(NS_STREAM_HAS_BYTES_AVAILABLE | NS_STREAM_END_ENCOUNTERED),
            StreamAction::DropLink
        );
        assert_eq!(
            classify_stream_event(NS_STREAM_HAS_SPACE_AVAILABLE | NS_STREAM_ERROR_OCCURRED),
            StreamAction::DropLink
        );
    }

    #[test]
    fn tracker_suppress_auto_page_respects_forget_until_reconnect() {
        let t0 = Instant::now();
        let mut tr = ConnectTracker::default();
        let addr = "34-f0-43-2a-c9-42";

        assert!(tr.can_auto_page(addr, true, true, false, t0));
        tr.suppress_auto_page(addr);
        // Suppressed peer must not auto-page even if ACL is still connected for non-HID profiles:
        assert!(!tr.can_auto_page(addr, true, true, false, t0 + Duration::from_secs(10)));

        // Manual retry or incoming peer ACL (`clear_at`) lifts suppression:
        assert!(tr.allow_manual_connect_at(addr, t0 + Duration::from_secs(11)));
        assert!(tr.can_auto_page(addr, true, true, false, t0 + Duration::from_secs(11)));

        tr.suppress_auto_page(addr);
        assert!(!tr.can_auto_page(addr, false, true, false, t0 + Duration::from_secs(12)));
        tr.clear_at(addr);
        assert!(tr.can_auto_page(addr, false, true, false, t0 + Duration::from_secs(12)));
    }
}
