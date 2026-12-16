//! The core thread: input hooks, the engine, one report scheduler per device, and
//! everything that reacts to Bluetooth. It mirrors the Mac app's routing (see
//! `mod mac` in main.rs) but runs on its own thread so drawing never delays input.
//!
//! The thread sleeps in `MsgWaitForMultipleObjectsEx` until there is input (hook
//! callbacks), a message (Bluetooth events, window and tray actions), or the
//! high-resolution timer set to the next report the schedulers have due.

use super::{ToCore, ToUi, UiLink};

mod view;
use oc_config::{Accent, Animation, Device, DeviceKind, Edge, SPANS, Settings, TvControl};
use oc_windows::arrange::Page;
use oc_engine::{Command, Config, Engine, Input, Scheduler, TargetId, TargetMode, Verdict};
use oc_hid::descriptor::Topology;
use oc_hid::keymap::us_ascii_to_usage;
use oc_hid::usage::key;
use oc_hid::{KeyboardReport, Report};
use oc_windows::capture::{self, Raw};
use oc_windows::feedback::{Look, Style};
use oc_windows::cursor::CursorControl;
use oc_windows::display::{self, Monitor};
use oc_windows::names::{Guess, guess};
use oc_windows::peripheral::{Peripheral, PeripheralEvent, SendResult, short};
use oc_windows::tray::{MenuEntry, Status};
use oc_windows::system;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::time::Instant;
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WAIT_OBJECT_0, WPARAM};
use windows::Win32::System::RemoteDesktop::{NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification, WTSUnRegisterSessionNotification};
use windows::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CancelWaitableTimer, CreateWaitableTimerExW, INFINITE, SetWaitableTimer, TIMER_ALL_ACCESS,
};
use windows::Win32::UI::WindowsAndMessaging::*;

// ------------------------------------------------------------ action tags
// Same scheme and values as the Mac app, so the window code can follow it.

pub const A_CONTROL: u32 = 1;
pub const A_EDGE: u32 = 2;
pub const A_KIND: u32 = 3;
pub const A_TV: u32 = 4;
pub const A_LANDSCAPE: u32 = 5;
pub const A_SPEED: u32 = 6;
pub const A_SCROLL: u32 = 7;
pub const A_FORGET: u32 = 8;
pub const A_GLOW: u32 = 20;
pub const A_SOUND: u32 = 21;
pub const A_PAUSE: u32 = 23;
pub const A_DOCTOR: u32 = 25;
pub const A_LOG: u32 = 26;
pub const A_QUIT: u32 = 27;
pub const A_LOGIN: u32 = 28;
pub const A_STYLE: u32 = 29;
pub const A_PREVIEW: u32 = 30;
pub const A_ACCENT: u32 = 31;
pub const A_SIZE: u32 = 32;
/// Open the oneCursor window on its General page.
pub const A_SETTINGS: u32 = 33;
/// Which part of its edge a device covers (index into `SPANS`).
pub const A_SPAN: u32 = 34;
/// Beside this PC (0) or beside the n-th attach candidate (n + 1).
pub const A_ATTACH: u32 = 35;
/// Open the oneCursor window on its Arrange page.
pub const A_OPEN: u32 = 36;
/// Select a device in the Arrange inspector.
pub const A_SELECT: u32 = 37;
/// Toggle "show this window at launch".
pub const A_SHOWWIN: u32 = 38;
/// Show a device on the Arrange page (from the Devices page).
pub const A_ARRANGE_DEV: u32 = 40;
/// Show devices that aren't connected in Arrange (header switch and General).
pub const A_SHOW_OFFLINE: u32 = 42;
/// Show this device in Arrange (inspector switch).
pub const A_SHOW_DEV: u32 = 43;
/// A device's name, typed in the inspector.
pub const A_NAME: u32 = 44;
/// "Pair a device" / "Add a device" in the window.
pub const A_PAIR: u32 = 45;
/// A device's symbol, typed in the inspector.
pub const A_SYMBOL: u32 = 46;
/// One of the suggested symbols, clicked (value = 0 for initials, i + 1 for a pick).
pub const A_SYMBOL_PICK: u32 = 47;
/// The Windows emoji panel, typing into the symbol field.
pub const A_EMOJI: u32 = 48;
pub const A_OPEN_BT: u32 = 51;
/// Make sure advertising is up and recheck each device's connection.
pub const A_REFRESH_BT: u32 = 52;
/// Close the "Add a device" panel in Arrange.
pub const A_ADD_DONE: u32 = 54;
pub const A_ADD_KIND: u32 = 55;
pub const A_DEV_COLOUR: u32 = 56;
pub const A_CONNECT_CARDS: u32 = 57;
pub const A_CONNECT_SOUND: u32 = 58;
pub const A_CARD_PREVIEW: u32 = 59;
/// "Add a device…" in the tray.
pub const A_ADD_MENU: u32 = 60;
pub const A_LAYOUT: u32 = 61;
/// Save the desk as a new layout (also the tag of its name prompt).
pub const A_LAYOUT_NEW: u32 = 62;
/// Rename the n-th layout (also the tag of its name prompt).
pub const A_LAYOUT_RENAME: u32 = 63;
pub const A_LAYOUT_DELETE: u32 = 64;
pub const A_LAYOUT_USE: u32 = 65;
/// A layout chosen in the tray.
pub const A_LAYOUT_MENU: u32 = 66;
/// Show or hide an iPhone/iPad's on-screen keyboard (Windows addition).
pub const A_KEYBOARD: u32 = 70;
/// Windows' own 3/4-finger swipes off, so swipes reach devices only (Windows addition).
pub const A_SWIPES: u32 = 71;
/// Open Windows' touchpad settings.
pub const A_TOUCHPAD_SETTINGS: u32 = 72;

pub const SPEEDS: [f64; 6] = [0.5, 0.75, 1.0, 1.25, 1.5, 2.0];
/// Crossing animation sizes (Feedback › Size).
pub const SIZES: [f64; 6] = [0.5, 0.75, 1.0, 1.25, 1.5, 2.0];
pub const EDGES: [Edge; 4] = [Edge::Right, Edge::Left, Edge::Top, Edge::Bottom];

pub fn tag(action: u32, dev: TargetId, val: usize) -> u32 {
    (action << 24) | ((dev & 0xFFFF) << 8) | (val as u32 & 0xFF)
}

pub fn untag(t: u32) -> (u32, TargetId, usize) {
    (t >> 24, (t >> 8) & 0xFFFF, (t & 0xFF) as usize)
}

/// Longest clipboard text typed in one go.
const TYPE_MAX_CHARS: usize = 5000;
const TYPE_HOLD_MS: f64 = 30.0;
const TYPE_GAP_MS: f64 = 15.0;
/// A placeholder device an early experimental Windows build saved; never a real peer.
const OLD_PLACEHOLDER_PEER: &str = "windows-ble-target";

/// Key presses that type `text` on a device with a US layout (same as the Mac).
pub fn typing_script(start: f64, text: &str) -> (VecDeque<(f64, Command)>, usize, usize) {
    let mut v = VecDeque::new();
    let (mut t, mut typed, mut skipped) = (start, 0, 0);
    for c in text.chars().filter(|c| *c != '\r') {
        let Some((u, shift)) = us_ascii_to_usage(c).filter(|_| typed < TYPE_MAX_CHARS) else {
            skipped += 1;
            continue;
        };
        let held: Vec<u8> = if shift { vec![key::LEFT_SHIFT, u] } else { vec![u] };
        v.push_back((t, Command::Keyboard(KeyboardReport::from_held(held))));
        v.push_back((t + TYPE_HOLD_MS, Command::Keyboard(KeyboardReport::EMPTY)));
        t += TYPE_HOLD_MS + TYPE_GAP_MS;
        typed += 1;
    }
    (v, typed, skipped)
}

/// Layout a device should get: absolute pointer for iPhone/iPad, plain otherwise.
fn layout_of(d: &Device) -> Topology {
    if d.is_ios() { Topology::CompositeAbsolute } else { Topology::Composite }
}

/// Work done after the current hook callback or event returns (never inside one).
enum Later {
    TypeClipboard(TargetId),
    Rearm,
    /// Hide the cursor at this point (a device took over).
    Park(oc_engine::Point),
    /// Show the cursor again here (back on this PC).
    Restore(oc_engine::Point),
    /// Send the touchpad's scrolling to the device (`Some(point)`) or stop.
    Sink(Option<oc_engine::Point>),
}

#[derive(Default)]
struct Stats {
    sent: u64,
    busy: u64,
    dropped: u64,
    events: u64,
}

pub struct App {
    t0: Instant,
    periph: Peripheral,
    engine: Engine,
    scheds: BTreeMap<TargetId, Scheduler>,
    route: Option<TargetId>,
    cursor: CursorControl,
    monitors: Vec<Monitor>,
    out: Vec<Command>,
    /// Devices with two notifications outstanding: wait for `ReadyToUpdate`.
    busy: BTreeSet<TargetId>,
    ready: BTreeSet<TargetId>,
    pub settings: Settings,
    settings_path: PathBuf,
    pub log_path: PathBuf,
    interval_ms: f64,
    bt_on: bool,
    advertising: String,
    typing: VecDeque<(f64, Command)>,
    later: Vec<Later>,
    /// Session locked: crossings held until it unlocks.
    locked: bool,
    /// Per remote session: start, CPU seconds at start.
    session: Option<(Instant, f64)>,
    lat_motion: VecDeque<f64>,
    /// Recent pointer movement (time, size), for the crossing speed.
    motion: VecDeque<(f64, f64)>,
    /// Raw touchpad fingers, gestures recognised from them, and the window that
    /// catches the touchpad's scrolling while on a device.
    touchpad: oc_windows::touchpad::Touchpad,
    recognizer: oc_engine::gesture::Recognizer,
    sink: Option<oc_windows::touchpad::Sink>,
    /// Ctrl / Alt held (for Ctrl+Alt+K), and K swallowed for the keyboard toggle.
    mods: u8,
    k_swallowed: bool,
    touch_logged: bool,
    /// Reports due later, per device (media key releases).
    timed: VecDeque<(f64, TargetId, Command)>,
    /// What the edge glow last showed (coalesces updates).
    prox_key: Option<(i32, oc_engine::Side, i32, i32)>,
    lat_key: VecDeque<f64>,
    pending_motion_since: Option<f64>,
    pending_key_since: Option<f64>,
    pub last_latency: Option<String>,
    stats: Stats,
    shutdown_at: Option<f64>,
    last_monitors: f64,
    last_adv: f64,
    last_rearm: f64,
    last_stats: f64,
    last_ui: Option<(Status, String, Vec<MenuEntry>)>,
    /// A secure screen (Ctrl+Alt+Del, UAC, lock) has the input: crossings held.
    secure: bool,
    /// Keys without a HID usage already logged (by virtual key).
    unmapped_logged: BTreeSet<u32>,
    timer: HANDLE,
    /// Testing aid (`ONECURSOR_FAKE_DEVICE`): a device that is always "connected"
    /// (its reports go nowhere), to exercise crossing, parking and returning.
    fake: Option<String>,
    /// The oneCursor window's state (page, selection, …): see `view.rs`.
    view: view::ViewState,
    ui: UiLink,
    events: Receiver<ToCore>,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.try_with(|c| c.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f))).ok().flatten()
}

const WM_CORE_WAKE: u32 = WM_APP + 10;
const WM_CORE_QUIT: u32 = WM_APP + 11;
const TIMER_HOUSEKEEPING: usize = 1;

unsafe extern "system" fn core_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match m {
        WM_CORE_WAKE => {
            with_app(App::drain);
            LRESULT(0)
        }
        WM_CORE_QUIT => {
            with_app(|a| a.begin_shutdown("console closed"));
            LRESULT(0)
        }
        WM_TIMER if w.0 == TIMER_HOUSEKEEPING => {
            with_app(App::housekeeping);
            LRESULT(0)
        }
        WM_WTSSESSION_CHANGE => {
            const LOCK: usize = 7;
            const UNLOCK: usize = 8;
            match w.0 {
                LOCK => with_app(|a| a.set_locked(true)),
                UNLOCK => with_app(|a| a.set_locked(false)),
                _ => None,
            };
            LRESULT(0)
        }
        WM_POWERBROADCAST => {
            const PBT_APMSUSPEND: usize = 4;
            if w.0 == PBT_APMSUSPEND {
                with_app(|a| {
                    log!("going to sleep: releasing everything on the device");
                    a.run_engine(|e, now, out| e.suspend(now, out));
                });
            }
            LRESULT(1)
        }
        WM_INPUT => {
            with_app(|a| a.on_touch(l));
            unsafe { DefWindowProcW(h, m, w, l) }
        }
        oc_windows::touchpad::WM_SINK_WHEEL => {
            // Touchpad scrolling caught under the parked pointer. Ctrl + wheel is the
            // touchpad's pinch, handled from the raw fingers instead.
            const MK_CONTROL: usize = 0x0008;
            if w.0 & MK_CONTROL == 0 {
                let d = ((w.0 >> 16) & 0xFFFF) as u16 as i16 as f64 / 120.0;
                let (v, hz) = if l.0 == 1 { (0.0, d) } else { (d, 0.0) };
                with_app(|a| a.on_raw(Raw::Wheel { v, h: hz }));
            }
            LRESULT(0)
        }
        WM_DISPLAYCHANGE => {
            with_app(|a| a.refresh_monitors());
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(h, m, w, l) },
    }
}

/// Run the core thread until quit. `make_periph` is called on this thread.
/// `login`: started at sign-in (the window stays closed).
pub fn run(events: Receiver<ToCore>, ui: UiLink, core_hwnd_out: std::sync::mpsc::Sender<isize>, settings_path: PathBuf, log_path: PathBuf, login: bool) {
    unsafe {
        let _ = windows::Win32::System::WinRT::RoInitialize(windows::Win32::System::WinRT::RO_INIT_MULTITHREADED);
    }
    let hwnd = match oc_windows::tray::hidden_window("oneCursorCore", Some(core_proc)) {
        Ok(h) => h,
        Err(e) => {
            log!("core window could not be created: {e}");
            ui.send(ToUi::Quit);
            return;
        }
    };
    let _ = core_hwnd_out.send(hwnd.0 as isize);
    unsafe {
        let _ = WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION);
        SetTimer(Some(hwnd), TIMER_HOUSEKEEPING, 1000, None);
    }
    let timer = unsafe {
        CreateWaitableTimerExW(None, None, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0)
            .or_else(|_| CreateWaitableTimerExW(None, None, 0, TIMER_ALL_ACCESS.0))
            .unwrap_or_default()
    };

    if system::restore_touchpad_gestures() {
        log!("touchpad gestures were paused when oneCursor last ended: turned back on");
    }
    let mut settings = Settings::load(&settings_path).unwrap_or_else(|e| {
        log!("settings unreadable ({e}); starting fresh");
        Settings::default()
    });
    if let Some(id) = settings.by_peer(OLD_PLACEHOLDER_PEER).map(|d| d.id) {
        settings.forget(id);
        log!("removed a placeholder device left by an earlier experimental build");
    }

    // Bluetooth events arrive on WinRT threads: hand them to this thread.
    let tx = ui.core_tx.clone();
    let wake = hwnd.0 as isize;
    let periph = Peripheral::start(move |e| {
        let _ = tx.send(ToCore::Bt(e));
        unsafe {
            let _ = PostMessageW(Some(HWND(wake as *mut _)), WM_CORE_WAKE, WPARAM(0), LPARAM(0));
        }
    });
    // First-time iPhones/iPads get the absolute-pointer layout from their name.
    {
        let p = periph.clone();
        periph.set_layout_resolver(move |peer| match p.name_of(peer).map(|n| guess(&n)) {
            Some(Guess::Iphone | Guess::Ipad) => Some(Topology::CompositeAbsolute),
            _ => None,
        });
    }
    periph.set_layouts(settings.devices.iter().map(|d| (d.peer.clone(), layout_of(d))).collect());

    let monitors = display::monitors();
    let mut engine = Engine::new(Config::default());
    engine.set_displays(monitors.iter().map(|m| m.rect).collect());
    let info = oc_windows::peripheral::adapter_info();
    log!(
        "oneCursor {} for Windows — {} device(s); Bluetooth {} (LE peripheral role: {}); {} monitor(s): {}",
        env!("CARGO_PKG_VERSION"),
        settings.devices.len(),
        if info.present { info.address.as_str() } else { "adapter not found" },
        if info.peripheral_role { "yes" } else { "NO" },
        monitors.len(),
        monitors.iter().map(|m| format!("{}×{} at {},{} ({}%)", m.rect.w, m.rect.h, m.rect.x, m.rect.y, (m.scale * 100.0).round())).collect::<Vec<_>>().join(", ")
    );

    let app = App {
        t0: Instant::now(),
        periph,
        engine,
        scheds: BTreeMap::new(),
        route: None,
        cursor: CursorControl::new(),
        monitors,
        out: Vec::with_capacity(16),
        busy: BTreeSet::new(),
        ready: BTreeSet::new(),
        settings,
        settings_path,
        log_path,
        interval_ms: 30.0,
        bt_on: true,
        advertising: String::new(),
        typing: VecDeque::new(),
        later: Vec::new(),
        locked: false,
        session: None,
        lat_motion: VecDeque::new(),
        motion: VecDeque::new(),
        touchpad: Default::default(),
        recognizer: Default::default(),
        sink: oc_windows::touchpad::Sink::new(hwnd),
        mods: 0,
        k_swallowed: false,
        touch_logged: false,
        timed: VecDeque::new(),
        prox_key: None,
        lat_key: VecDeque::new(),
        pending_motion_since: None,
        pending_key_since: None,
        last_latency: None,
        stats: Stats::default(),
        shutdown_at: None,
        last_monitors: 0.0,
        last_adv: 0.0,
        last_rearm: 0.0,
        last_stats: 0.0,
        last_ui: None,
        secure: false,
        unmapped_logged: BTreeSet::new(),
        timer,
        fake: None,
        view: view::ViewState::default(),
        ui,
        events,
    };
    APP.with(|c| *c.borrow_mut() = Some(app));
    if std::env::var_os("ONECURSOR_FAKE_DEVICE").is_some() {
        with_app(|a| {
            let peer = "test-fake-device".to_string();
            let id = a.settings.register(&peer);
            a.settings.set_kind(id, DeviceKind::Android);
            a.fake = Some(peer);
            log!("TEST: fake device #{id} on the right edge, always connected");
        });
    }
    with_app(|a| {
        a.save();
        a.sync_targets();
        a.drain();
        a.view.login = login;
    });
    with_app(|a| {
        a.view.adapter = info;
        // Memory at launch is taken once startup has settled (housekeeping).
        // Launching oneCursor by hand opens its window (not when started at sign-in).
        if !login && a.settings.show_window {
            a.show_window(Some(Page::Arrange));
        }
    });

    if !oc_windows::touchpad::register(hwnd) {
        log!("touchpad raw input unavailable: touchpad gestures won't reach devices");
    }
    if let Err(e) = capture::install(|raw| with_app(|a| a.on_raw(raw)).unwrap_or(false)) {
        log!("input hooks could not be installed: {e}");
    } else {
        log!("input capture on");
    }

    // ------------------------------------------------------------- loop
    loop {
        let handles = [timer];
        let r = unsafe { MsgWaitForMultipleObjectsEx(Some(&handles), INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE) };
        if r == WAIT_OBJECT_0 {
            with_app(App::on_flush_tick);
        }
        let mut msg = MSG::default();
        let mut quit = false;
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            if msg.message == WM_QUIT {
                quit = true;
                break;
            }
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        with_app(App::run_later);
        if quit {
            break;
        }
    }

    capture::unhook();
    system::restore_touchpad_gestures();
    let ui = with_app(|a| {
        log!("stats: sent {} reports, busy {}, dropped {}, input events {}", a.stats.sent, a.stats.busy, a.stats.dropped, a.stats.events);
        a.cursor.restore(display::cursor_position());
        a.periph.shutdown();
        a.ui.clone()
    });
    unsafe {
        let _ = WTSUnRegisterSessionNotification(hwnd);
        let _ = DestroyWindow(hwnd);
    }
    APP.with(|c| c.borrow_mut().take());
    log!("oneCursor stopped");
    if let Some(ui) = ui {
        ui.send(ToUi::Quit);
    }
}

impl App {
    fn now(&self) -> f64 {
        self.t0.elapsed().as_secs_f64() * 1000.0
    }

    fn name_of(&self, id: TargetId) -> String {
        self.settings.by_id(id).map(|d| d.name.clone()).unwrap_or_else(|| format!("device {id}"))
    }

    fn save(&mut self) {
        self.settings.remember_layout();
        if let Err(e) = self.settings.save(&self.settings_path) {
            log!("could not save settings: {e}");
        }
    }

    fn run_engine(&mut self, f: impl FnOnce(&mut Engine, f64, &mut Vec<Command>)) {
        let now = self.now();
        let mut out = std::mem::take(&mut self.out);
        f(&mut self.engine, now, &mut out);
        self.apply(&mut out);
        self.out = out;
    }

    fn refresh_monitors(&mut self) {
        let m = display::monitors();
        if m != self.monitors {
            log!("displays changed: {}", m.iter().map(|m| format!("{}×{} at {},{}", m.rect.w, m.rect.h, m.rect.x, m.rect.y)).collect::<Vec<_>>().join(", "));
            self.monitors = m;
            self.engine.set_displays(self.monitors.iter().map(|m| m.rect).collect());
        }
    }

    fn set_locked(&mut self, on: bool) {
        self.locked = on;
        log!("{}", if on { "session locked: control returns to this PC; crossings held until unlock" } else { "session unlocked: crossings resume" });
        let hold = on || self.secure;
        self.run_engine(|e, now, out| e.set_hold(now, hold, out));
        self.update_ui();
    }

    /// Device targets for the engine. On Windows the wheel is not inverted by any
    /// natural-scrolling setting (unlike macOS), so only the user's own flip applies.
    fn targets(&self) -> Vec<oc_engine::Target> {
        let mut targets = self.settings.targets();
        for t in targets.iter_mut() {
            let Some(d) = self.settings.by_id(t.id) else { continue };
            t.scroll_scale = if d.invert_scroll { -1.0 } else { 1.0 };
            // A device drives the pointer it was actually given: an iPhone that connected
            // while unidentified has the plain layout until it reconnects.
            if matches!(t.mode, TargetMode::Absolute { .. }) && self.periph.served_layout(&d.peer) == Some(Topology::Composite) {
                t.mode = TargetMode::Relative;
            }
        }
        targets
    }

    fn sync_targets(&mut self) {
        self.periph.set_layouts(self.settings.devices.iter().map(|d| (d.peer.clone(), layout_of(d))).collect());
        let targets = self.targets();
        self.run_engine(|e, now, out| e.set_targets(now, targets, out));
        let ids: Vec<TargetId> = self.settings.devices.iter().map(|d| d.id).collect();
        self.scheds.retain(|id, _| ids.contains(id));
        self.ready.retain(|id| ids.contains(id));
        let peers: Vec<String> = self.settings.devices.iter().map(|d| d.peer.clone()).collect();
        for p in peers {
            self.update_link_for(&p);
        }
        self.update_ui();
    }

    // ------------------------------------------------------------ events

    fn drain(&mut self) {
        while let Ok(m) = self.events.try_recv() {
            match m {
                ToCore::Bt(e) => self.on_peripheral(e),
                ToCore::Menu(t) => self.on_menu(t),
                ToCore::Window(e) => self.on_window(e),
            }
        }
    }

    fn run_later(&mut self) {
        let notes: Vec<String> = capture::NOTES.lock().map(|mut v| std::mem::take(&mut *v)).unwrap_or_default();
        for n in notes {
            log!("{n}");
        }
        for l in std::mem::take(&mut self.later) {
            match l {
                Later::TypeClipboard(t) => self.type_clipboard(t),
                Later::Park(p) => self.cursor.park(p),
                Later::Restore(p) => self.cursor.restore(p),
                Later::Sink(at) => {
                    if let Some(s) = &self.sink {
                        match at {
                            Some(p) => s.show_at(p),
                            None => s.hide(),
                        }
                    }
                }
                Later::Rearm => {
                    if let Err(e) = capture::rearm() {
                        log!("input hooks could not be re-armed: {e}");
                    }
                }
            }
        }
    }

    fn on_peripheral(&mut self, ev: PeripheralEvent) {
        match ev {
            PeripheralEvent::ReadyToUpdate => {
                self.busy.clear();
                self.pump();
                self.reschedule();
            }
            PeripheralEvent::Radio(on) => {
                log!("bluetooth: {}", if on { "on" } else { "off" });
                self.bt_on = on;
                if !on {
                    for s in self.scheds.values_mut() {
                        s.clear();
                    }
                }
                self.update_ui();
            }
            PeripheralEvent::Published { error: None } => log!("HID service published (keyboard, mouse, media keys)"),
            PeripheralEvent::Published { error: Some(e) } => log!("HID service FAILED to publish: {e}"),
            PeripheralEvent::Advertising(s) => {
                log!("advertising: {s} (as this PC's Bluetooth name)");
                self.advertising = s;
                self.update_ui();
            }
            PeripheralEvent::Subscribed { peer, characteristic } => {
                log!("host {} subscribed {characteristic}", short(&peer));
                self.adopt(&peer);
                self.update_link_for(&peer);
            }
            PeripheralEvent::Unsubscribed { peer, characteristic } => {
                log!("host {} unsubscribed {characteristic}", short(&peer));
                self.update_link_for(&peer);
            }
            PeripheralEvent::Connection { peer, connected } => {
                log!("host {} link {}", short(&peer), if connected { "up" } else { "down" });
                self.update_link_for(&peer);
            }
            PeripheralEvent::Name { peer, name } => {
                if let Some(id) = self.settings.by_peer(&peer).map(|d| d.id) {
                    self.identify(id, &name);
                }
            }
            PeripheralEvent::LayoutServed { peer, topology } => {
                let who = self.settings.by_peer(&peer).map(|d| d.name.clone()).unwrap_or_else(|| format!("host {}", short(&peer)));
                log!("{who} reads the report layout: given {topology:?}");
                // Its reports are now packed for this layout: start a fresh scheduler.
                if let Some(id) = self.settings.by_peer(&peer).map(|d| d.id) {
                    self.scheds.remove(&id);
                }
                self.sync_targets();
            }
            PeripheralEvent::Write { peer, characteristic: "keyboard_output", value } => {
                let leds = value.first().copied().unwrap_or(0);
                log!("host {} wrote keyboard LEDs = {leds:#04x} (caps lock {})", short(&peer), if leds & 2 != 0 { "ON" } else { "off" });
            }
            PeripheralEvent::Write { peer, characteristic, value } => log!("host {} wrote {characteristic} = {value:02x?}", short(&peer)),
            PeripheralEvent::Log(s) => log!("{s}"),
        }
    }

    /// A device that subscribed: remember it if it's new.
    fn adopt(&mut self, peer: &str) {
        if self.settings.by_peer(peer).is_some() {
            return;
        }
        let id = self.settings.register(peer);
        self.view.adding = false;
        log!("new device {} registered as #{id}; opening the window to set it up", short(peer));
        if let Some(name) = self.periph.name_of(peer) {
            self.identify(id, &name);
        }
        self.save();
        self.sync_targets();
        // Show it in the window, selected, to say what it is and where it sits.
        self.view.new_device = Some(id);
        self.view.selected = Some(id);
        self.show_window(Some(Page::Arrange));
    }

    /// Name a device from Windows' record of it; its kind follows when the name says so.
    fn identify(&mut self, id: TargetId, name: &str) {
        let Some(d) = self.settings.by_id(id) else { return };
        let (peer, kind, had) = (d.peer.clone(), d.kind, d.address.clone());
        let new_kind = match (kind, guess(name)) {
            (DeviceKind::Unknown, Guess::Iphone) => DeviceKind::Iphone,
            (DeviceKind::Unknown, Guess::Ipad) => DeviceKind::Ipad,
            (DeviceKind::Unknown, Guess::Android) => DeviceKind::Android,
            (DeviceKind::Unknown, Guess::AndroidTablet) => DeviceKind::AndroidTablet,
            (DeviceKind::Unknown, Guess::Computer) => DeviceKind::Computer,
            (k, _) => k,
        };
        let address = short(&peer);
        if had.as_deref() == Some(address.as_str()) && new_kind == kind && self.settings.by_id(id).is_some_and(|d| d.name == name) {
            return;
        }
        self.settings.identify(id, name, new_kind, &address);
        log!("#{id} ({address}) is \"{name}\" per Windows; type {}", new_kind.label());
        self.save();
        self.sync_targets();
    }

    fn update_link_for(&mut self, peer: &str) {
        let Some(id) = self.settings.by_peer(peer).map(|d| d.id) else { return };
        let r = self.periph.is_ready_for(peer) || self.fake.as_deref() == Some(peer);
        if r == self.ready.contains(&id) {
            return;
        }
        if r {
            self.ready.insert(id);
        } else {
            self.ready.remove(&id);
            // Next time it may come back with another layout.
            self.scheds.remove(&id);
            self.busy.remove(&id);
        }
        log!("{} {}", self.name_of(id), if r { "connected — ready" } else { "disconnected" });
        self.run_engine(|e, now, out| e.set_link(now, id, r, out));
        self.note_link(id, r);
        if r && self.settings.feedback.connect_sound {
            self.ui.send(ToUi::Sound("Pop"));
        }
        self.update_ui();
    }

    // ------------------------------------------------------------- input

    fn on_raw(&mut self, raw: Raw) -> bool {
        if self.settings.paused || self.shutdown_at.is_some() {
            return false;
        }
        self.stats.events += 1;
        let input = match raw {
            Raw::Move { pt, from } => {
                // Movement in "points" (physical pixels / scale), like the Mac's deltas.
                let scale = display::monitor_at(&self.monitors, from).map_or(1.0, |m| m.scale);
                let (dx, dy) = ((pt.x - from.x) / scale, (pt.y - from.y) / scale);
                if dx == 0.0 && dy == 0.0 {
                    return self.engine.is_remote();
                }
                let pos = display::clamp_to(&self.monitors, pt);
                self.note_motion(dx.abs() + dy.abs());
                self.update_proximity(pos);
                Input::Motion { dx, dy, pos }
            }
            Raw::Button { index, down } => Input::Button { index, down },
            Raw::Wheel { v, h } => Input::Scroll { v, h },
            Raw::Key { usage, down, repeat } => Input::Key { usage, down, repeat },
            Raw::Consumer { usage, down } => Input::Consumer { usage, down },
            Raw::Other { down, vk, scan, extended } => {
                if down && self.unmapped_logged.insert(vk) {
                    log!("key without a HID usage: vk {vk:#04x}, scan {scan:#04x}{} (not sent to devices)", if extended { " extended" } else { "" });
                }
                return self.engine.is_remote();
            }
        };
        if let Input::Key { usage, down, repeat } = input {
            const K: u8 = 0x0E;
            let bit = match usage {
                0xE0 | 0xE4 => 1,
                0xE2 | 0xE6 => 2,
                _ => 0,
            };
            if bit != 0 {
                if down { self.mods |= bit } else { self.mods &= !bit }
            }
            // Ctrl + Alt + K on an iPhone/iPad: show or hide its on-screen keyboard.
            if usage == K {
                if down && !repeat && self.mods == 3 && self.route.is_some_and(|t| self.settings.by_id(t).is_some_and(Device::is_ios)) {
                    self.k_swallowed = true;
                    if let Some(t) = self.route {
                        self.toggle_keyboard(t);
                    }
                    return true;
                }
                if self.k_swallowed {
                    if !down {
                        self.k_swallowed = false;
                    }
                    return true;
                }
            }
        }
        if !self.typing.is_empty() && matches!(input, Input::Key { down: true, repeat: false, .. }) {
            self.stop_typing("a key was pressed", None);
            self.pump();
            self.reschedule();
        }
        let now = self.now();
        let mut out = std::mem::take(&mut self.out);
        let was_remote = self.engine.is_remote();
        let v = self.engine.handle(now, input, &mut out);
        if was_remote && self.engine.is_remote() && v == Verdict::Swallow {
            match input {
                Input::Motion { .. } | Input::Scroll { .. } => {
                    self.pending_motion_since.get_or_insert(now);
                }
                Input::Key { repeat: true, .. } => {}
                _ => {
                    self.pending_key_since.get_or_insert(now);
                }
            }
        }
        if !out.is_empty() {
            self.apply(&mut out);
        }
        self.out = out;
        v == Verdict::Swallow
    }

    fn apply(&mut self, cmds: &mut Vec<Command>) {
        for c in cmds.drain(..) {
            match c {
                Command::EnterRemote { park, via, target } => {
                    capture::REMOTE.store(true, std::sync::atomic::Ordering::Relaxed);
                    self.route = Some(target);
                    self.session = Some((Instant::now(), system::cpu_seconds()));
                    self.lat_motion.clear();
                    self.lat_key.clear();
                    self.pending_motion_since = None;
                    self.pending_key_since = None;
                    // Not inside the hook callback: hiding the cursor takes a file write
                    // and a few dozen system calls.
                    self.later.push(Later::Park(park));
                    self.later.push(Later::Rearm);
                    self.later.push(Later::Sink(Some(park)));
                    self.recognizer = oc_engine::gesture::Recognizer::default();
                    log!("→ {} ({via:?})", self.name_of(target));
                    // The edge glow stops; the crossing plays its exit variant here.
                    self.prox_key = None;
                    self.ui.send(ToUi::Proximity { near: None, rgb: [0.0; 3] });
                    self.cross_feedback(true, park, target);
                    self.update_ui();
                }
                Command::ExitRemote { restore, reason, target } => {
                    capture::REMOTE.store(false, std::sync::atomic::Ordering::Relaxed);
                    self.later.push(Later::Restore(restore));
                    self.later.push(Later::Sink(None));
                    self.route = None;
                    if let Some((t0, cpu0)) = self.session.take() {
                        let secs = t0.elapsed().as_secs_f64();
                        if secs > 1.0 {
                            self.last_latency = Some(self.latency_summary());
                            let cpu = 100.0 * (system::cpu_seconds() - cpu0) / secs;
                            self.view.res.controlling = Some(cpu);
                            if !self.lat_motion.is_empty() {
                                let mut v: Vec<f64> = self.lat_motion.iter().copied().collect();
                                v.sort_by(f64::total_cmp);
                                self.view.res.latency_p50 = Some(v[v.len() / 2]);
                            }
                            log!("session: {secs:.1} s on device, CPU {cpu:.1}% of one core, latency {}", self.latency_summary());
                        }
                    }
                    self.stop_typing("left the device", Some(target));
                    log!("← back from {} ({reason:?})", self.name_of(target));
                    self.cross_feedback(false, restore, target);
                    self.update_ui();
                }
                Command::Held { target, at } => {
                    log!("crossing to {} held (locked or a secure screen is up)", self.name_of(target));
                    if let (Some(side), Some(m)) = (self.settings.by_id(target).map(|d| d.edge.side()), display::monitor_at(&self.monitors, at)) {
                        let look = self.look_for(Some(target));
                        self.ui.send(ToUi::Flash { look, at, display: m.rect, side });
                    }
                }
                Command::SwitchRemote { from, to } => {
                    self.stop_typing("moved to another device", Some(from));
                    self.route = Some(to);
                    log!("→ {} (from {})", self.name_of(to), self.name_of(from));
                    if self.settings.feedback.sound {
                        self.ui.send(ToUi::Sound("Pop"));
                    }
                    self.update_ui();
                }
                Command::TypeClipboard { target } => self.later.push(Later::TypeClipboard(target)),
                hid => {
                    let Some(t) = self.route else { continue };
                    if matches!(hid, Command::Buttons(b) if b != 0) {
                        log!("click → {}: {hid:?}", self.name_of(t));
                    }
                    self.sched(t).push(&hid);
                }
            }
        }
        self.pump();
        self.reschedule();
    }

    fn sched(&mut self, t: TargetId) -> &mut Scheduler {
        if !self.scheds.contains_key(&t) {
            let topo = self
                .settings
                .by_id(t)
                .map(|d| self.periph.served_layout(&d.peer).unwrap_or_else(|| layout_of(d)))
                .unwrap_or(Topology::Composite);
            let mut s = Scheduler::new(self.interval_ms, topo.has_mouse());
            s.rel_max = topo.relative_max();
            s.abs_click_pair = topo.has_absolute();
            self.scheds.insert(t, s);
        }
        self.scheds.get_mut(&t).expect("inserted")
    }

    fn pump(&mut self) {
        let now = self.now();
        for (&tid, sched) in self.scheds.iter_mut() {
            if self.busy.contains(&tid) {
                continue;
            }
            let Some(peer) = self.settings.by_id(tid).map(|d| d.peer.clone()) else {
                sched.clear();
                continue;
            };
            while let Some(r) = sched.poll(now) {
                match self.periph.send(&r, &peer) {
                    SendResult::Sent => {
                        self.stats.sent += 1;
                        let (motion, key) = match r {
                            Report::Mouse(_) | Report::Absolute(_) => (self.pending_motion_since.take(), self.pending_key_since.take()),
                            Report::Keyboard(_) | Report::Consumer(_) => (None, self.pending_key_since.take()),
                        };
                        for (since, buf) in [(motion, &mut self.lat_motion), (key, &mut self.lat_key)] {
                            if let Some(t) = since.filter(|t| now - t < 1000.0) {
                                buf.push_back(now - t);
                                if buf.len() > 2000 {
                                    buf.pop_front();
                                }
                            }
                        }
                    }
                    SendResult::Busy => {
                        sched.requeue_front(r);
                        self.stats.busy += 1;
                        self.busy.insert(tid);
                        break;
                    }
                    SendResult::NotSubscribed => self.stats.dropped += 1,
                }
            }
        }
    }

    /// Sleep until the next report is due (motion slot, click hold, keep-alive, typing).
    fn reschedule(&self) {
        let now = self.now();
        let mut due: Option<f64> = None;
        let mut at = |t: f64| due = Some(due.map_or(t, |d: f64| d.min(t)));
        for (tid, s) in &self.scheds {
            if self.busy.contains(tid) {
                continue;
            }
            if let Some(t) = s.next_due(now) {
                at(t);
            }
        }
        if let Some((t, _)) = self.typing.front() {
            at(*t);
        }
        if let Some((t, _, _)) = self.timed.front() {
            at(*t);
        }
        if self.shutdown_at.is_some() {
            at(now + 20.0);
        }
        unsafe {
            match due {
                Some(t) => {
                    // Relative due time in 100 ns units (negative = relative).
                    let rel = -(((t - now).max(0.0) * 10_000.0) as i64).max(1);
                    let _ = SetWaitableTimer(self.timer, &rel, 0, None, None, false);
                }
                None => {
                    let _ = CancelWaitableTimer(self.timer);
                }
            }
        }
    }

    fn on_flush_tick(&mut self) {
        let now = self.now();
        let mut finished = false;
        while self.typing.front().is_some_and(|(t, _)| *t <= now) {
            let (_, c) = self.typing.pop_front().expect("checked");
            finished = self.typing.is_empty();
            self.apply(&mut vec![c]);
        }
        if finished {
            log!("clipboard: typed");
        }
        while self.timed.front().is_some_and(|(t, _, _)| *t <= now) {
            let (_, t, c) = self.timed.pop_front().expect("checked");
            self.sched(t).push(&c);
        }
        self.pump();
        self.reschedule();
    }

    fn latency_summary(&self) -> String {
        let pct = |v: &VecDeque<f64>, p: f64| -> Option<f64> {
            if v.is_empty() {
                return None;
            }
            let mut s: Vec<f64> = v.iter().copied().collect();
            s.sort_by(f64::total_cmp);
            Some(s[((s.len() as f64 - 1.0) * p).round() as usize])
        };
        let fmt = |v: &VecDeque<f64>| match (pct(v, 0.5), pct(v, 0.95)) {
            (Some(a), Some(b)) => format!("p50 {a:.0} ms, p95 {b:.0} ms (n={})", v.len()),
            _ => "no samples".into(),
        };
        format!("pointer {} · keys/clicks {}", fmt(&self.lat_motion), fmt(&self.lat_key))
    }

    // --------------------------------------------------------- clipboard

    fn type_clipboard(&mut self, target: TargetId) {
        if self.route != Some(target) {
            return;
        }
        let Some(text) = system::clipboard_text() else {
            log!("clipboard: no text on this PC's clipboard to type on {}", self.name_of(target));
            return;
        };
        let (script, typed, skipped) = typing_script(self.now() + 30.0, &text);
        if typed == 0 {
            log!("clipboard: nothing typeable ({skipped} character(s) have no key on a US keyboard)");
            return;
        }
        log!("clipboard: typing {typed} character(s) on {}; any key stops it", self.name_of(target));
        self.typing = script;
        self.reschedule();
    }

    fn stop_typing(&mut self, why: &str, on: Option<TargetId>) {
        if self.typing.is_empty() {
            return;
        }
        let left = self.typing.len() / 2;
        self.typing.clear();
        log!("clipboard: stopped with about {left} character(s) to go ({why})");
        if let Some(t) = on.or(self.route) {
            self.sched(t).push(&Command::Keyboard(KeyboardReport::EMPTY));
        }
    }

    // -------------------------------------------------------------- menu

    fn reconfigure(&mut self, id: TargetId, f: impl FnOnce(&mut Settings)) {
        if self.engine.active_target() == Some(id) {
            self.run_engine(|e, now, out| e.suspend(now, out));
        }
        f(&mut self.settings);
        self.save();
        self.sync_targets();
    }

    fn on_menu(&mut self, t: u32) {
        let (action, id, val) = untag(t);
        match action {
            A_CONTROL => {
                let pos = display::cursor_position();
                self.run_engine(|e, now, out| e.enter_target(now, id, pos, out));
            }
            A_EDGE => self.reconfigure(id, |s| s.set_edge(id, EDGES[val.min(3)])),
            A_SPAN => self.reconfigure(id, |s| s.set_span(id, SPANS[val.min(SPANS.len() - 1)])),
            A_ATTACH => {
                let parent = if val == 0 { None } else { self.settings.attach_candidates(id).get(val - 1).copied() };
                if val == 0 || parent.is_some() {
                    self.reconfigure(id, |s| {
                        s.set_parent(id, parent);
                    });
                }
            }
            A_KIND => self.reconfigure(id, |s| s.set_kind(id, DeviceKind::ALL[val.min(DeviceKind::ALL.len() - 1)])),
            A_TV => self.reconfigure(id, |s| {
                if let Some(d) = s.by_id_mut(id) {
                    d.tv_control = if val == 1 { TvControl::Dpad } else { TvControl::Pointer };
                }
            }),
            A_LANDSCAPE => self.reconfigure(id, |s| {
                if let Some(d) = s.by_id_mut(id) {
                    d.landscape = !d.landscape;
                }
            }),
            A_SPEED => self.reconfigure(id, |s| {
                if let Some(d) = s.by_id_mut(id) {
                    d.speed = SPEEDS[val.min(SPEEDS.len() - 1)];
                }
            }),
            A_SCROLL => self.reconfigure(id, |s| {
                if let Some(d) = s.by_id_mut(id) {
                    d.invert_scroll = !d.invert_scroll;
                }
            }),
            A_FORGET => {
                let name = self.name_of(id);
                self.reconfigure(id, |s| s.forget(id));
                log!("{name} forgotten (if it is still paired in Windows Bluetooth settings, remove it there too)");
            }
            A_PAUSE => {
                self.settings.paused = !self.settings.paused;
                if self.settings.paused {
                    self.run_engine(|e, now, out| e.suspend(now, out));
                }
                log!("{}", if self.settings.paused { "paused" } else { "resumed" });
                self.save();
                self.update_ui();
            }
            A_LOGIN => {
                let on = !system::login_item();
                let ok = system::set_login_item(on);
                log!("open at login: {} {}", if on { "on" } else { "off" }, if ok { "" } else { "(FAILED)" });
                if !ok {
                    self.ui.send(ToUi::Info {
                        title: "Couldn't change Open at sign-in".into(),
                        message: "Windows didn't accept the change. Check Settings › Apps › Startup.".into(),
                    });
                }
                self.update_ui();
            }
            // Feedback (the crossing overlay reads `settings.feedback`).
            A_GLOW => {
                self.settings.feedback.glow = !self.settings.feedback.glow;
                self.save();
            }
            A_STYLE => {
                self.settings.feedback.animation = Animation::ALL[val.min(Animation::ALL.len() - 1)];
                self.settings.feedback.glow = true;
                self.save();
                log!("animation style: {}", self.settings.feedback.animation.label());
                self.preview_animation();
            }
            A_PREVIEW => self.preview_animation(),
            A_ACCENT => {
                self.settings.feedback.accent = Accent::ALL[val.min(Accent::ALL.len() - 1)];
                self.settings.feedback.glow = true;
                self.save();
                self.preview_animation();
            }
            A_SIZE => {
                self.settings.feedback.intensity = SIZES[val.min(SIZES.len() - 1)];
                self.settings.feedback.glow = true;
                self.save();
                self.preview_animation();
            }
            A_SOUND => {
                self.settings.feedback.sound = !self.settings.feedback.sound;
                self.save();
            }
            A_LOG => system::open_path(&self.log_path),
            A_OPEN_BT => system::open_uri("ms-settings:bluetooth"),
            A_KEYBOARD => self.toggle_keyboard(id),
            A_SWIPES => {
                let off = !system::swipes_off();
                let ok = system::set_swipes_off(off);
                log!("Windows' 3/4-finger swipes {} {}", if off { "off: swipes go to devices only" } else { "back on" }, if ok { "" } else { "(FAILED)" });
                self.update_ui();
            }
            A_TOUCHPAD_SETTINGS => system::open_uri("ms-settings:devices-touchpad"),
            A_QUIT => self.begin_shutdown("quit from menu"),
            A_OPEN => self.show_window(Some(Page::Arrange)),
            A_SETTINGS => self.show_window(Some(Page::General)),
            A_ADD_MENU => {
                self.start_adding();
                self.show_window(Some(Page::Arrange));
            }
            A_LAYOUT_MENU => {
                // Same as choosing it at the top of Arrange.
                self.choose_layout(val);
                self.update_ui();
            }
            _ => {}
        }
    }

    /// Play the chosen crossing style at the right edge of the screen under the
    /// pointer, arriving (Feedback page).
    fn preview_animation(&self) {
        let pos = display::cursor_position();
        let Some(m) = display::monitor_at(&self.monitors, pos) else { return };
        let d = m.rect;
        let at = oc_engine::Point::new(d.max_x() - 1.0, pos.y.clamp(d.y + 40.0, d.max_y() - 40.0));
        let look = self.look_for(None);
        self.ui.send(ToUi::Cross { look, at, display: d, side: oc_engine::Side::Right, leaving: false, speed: 900.0 });
        if self.settings.feedback.sound {
            self.ui.send(ToUi::Sound("Tink"));
        }
    }

    /// Show or hide an iPhone/iPad's on-screen keyboard: the Eject key, which iOS
    /// uses for that whenever a hardware keyboard is connected.
    pub(super) fn toggle_keyboard(&mut self, t: TargetId) {
        const EJECT: u16 = 0x00B8;
        log!("{}: on-screen keyboard (Eject key)", self.name_of(t));
        self.media_press(t, EJECT);
    }

    /// Press a media-style key on device `t` and let go 80 ms later (hosts ignore
    /// presses much shorter than a finger's, as iOS does with clicks).
    fn media_press(&mut self, t: TargetId, usage: u16) {
        log!("{}: media key {usage:#06x}", self.name_of(t));
        self.sched(t).push(&Command::Consumer(usage));
        self.timed.push_back((self.now() + 80.0, t, Command::Consumer(0)));
        self.pump();
        self.reschedule();
    }

    /// Raw touchpad fingers: while on a device, recognise gestures and send them.
    fn on_touch(&mut self, l: LPARAM) {
        let Some(touches) = self.touchpad.on_input(l) else { return };
        if !self.touch_logged && !touches.is_empty() {
            self.touch_logged = true;
            log!("touchpad: raw fingers arriving ({} on the pad); gestures can reach devices", touches.len());
        }
        let Some(t) = self.route else {
            self.recognizer.update(&[]);
            return;
        };
        if let Some(g) = self.recognizer.update(&touches) {
            self.send_gesture(t, g);
        }
    }

    /// What a recognised gesture does on each kind of device.
    fn send_gesture(&mut self, t: TargetId, g: oc_engine::gesture::Gesture) {
        use oc_engine::gesture::{Gesture, Swipe};
        use oc_hid::usage::consumer;
        const GUI: u8 = key::LEFT_GUI;
        const CTRL: u8 = key::LEFT_CTRL;
        const ALT: u8 = key::LEFT_ALT;
        const TAB: u8 = key::TAB;
        const D: u8 = 0x07;
        const RIGHT: u8 = 0x4F;
        const LEFT: u8 = 0x50;
        let Some(kind) = self.settings.by_id(t).map(|d| d.kind) else { return };
        enum Out {
            Keys(&'static [u8]),
            Media(u16),
            Zoom(i32),
        }
        let out = match (kind, g) {
            (DeviceKind::Computer, Gesture::Zoom(steps)) => Out::Zoom(steps),
            // A PC: the Windows touchpad defaults.
            (DeviceKind::Computer, Gesture::Swipe { dir: Swipe::Up, .. }) => Out::Keys(&[GUI, TAB]),
            (DeviceKind::Computer, Gesture::Swipe { dir: Swipe::Down, .. }) => Out::Keys(&[GUI, D]),
            (DeviceKind::Computer, Gesture::Swipe { fingers: 3, dir: Swipe::Left | Swipe::Right }) => Out::Keys(&[ALT, TAB]),
            (DeviceKind::Computer, Gesture::Swipe { dir: Swipe::Left, .. }) => Out::Keys(&[CTRL, GUI, RIGHT]),
            (DeviceKind::Computer, Gesture::Swipe { dir: Swipe::Right, .. }) => Out::Keys(&[CTRL, GUI, LEFT]),
            // iPhone/iPad: up goes Home, with the Home key iOS keyboards have (AC Home).
            (DeviceKind::Iphone | DeviceKind::Ipad, Gesture::Swipe { dir: Swipe::Up, .. }) => Out::Media(consumer::AC_HOME),
            // Android: up goes Home, sideways goes Back.
            (DeviceKind::Android | DeviceKind::AndroidTablet | DeviceKind::AndroidTv, Gesture::Swipe { dir: Swipe::Up, .. }) => Out::Media(consumer::AC_HOME),
            // Back as Esc: Android's own key map turns Esc into Back on keyboards.
            (DeviceKind::Android | DeviceKind::AndroidTablet | DeviceKind::AndroidTv, Gesture::Swipe { dir: Swipe::Left | Swipe::Right, .. }) => {
                Out::Keys(&[key::ESCAPE])
            }
            _ => {
                log!("gesture on {}: {g:?} (nothing to do there)", self.name_of(t));
                return;
            }
        };
        log!("gesture on {}: {g:?}", self.name_of(t));
        match out {
            Out::Keys(chord) => {
                self.apply(&mut vec![Command::Keyboard(KeyboardReport::from_held(chord.iter().copied())), Command::Keyboard(KeyboardReport::EMPTY)])
            }
            Out::Media(u) => self.media_press(t, u),
            Out::Zoom(steps) => self.apply(&mut vec![Command::Zoom { steps }]),
        }
    }

    /// Connection cards aren't drawn on Windows yet: play the connect sound instead.
    fn preview_card(&self, _id: TargetId) {
        if self.settings.feedback.connect_sound {
            self.ui.send(ToUi::Sound("Pop"));
        }
    }

    /// The crossing look, in the device's own colour when that's chosen.
    fn look_for(&self, target: Option<TargetId>) -> Look {
        let f = &self.settings.feedback;
        let style = match f.animation {
            Animation::PortalGlow => Style::PortalGlow,
            Animation::ElasticMembrane => Style::ElasticMembrane,
            Animation::VelocitySparks => Style::VelocitySparks,
            Animation::SonarRipple => Style::SonarRipple,
            Animation::EdgeLaserSweep => Style::EdgeLaserSweep,
        };
        Look { style, rgb: self.rgb_for(target), intensity: f.intensity }
    }

    fn rgb_for(&self, target: Option<TargetId>) -> [f64; 3] {
        let f = &self.settings.feedback;
        match target.filter(|_| f.device_colour) {
            Some(id) => {
                let c = self.color_of(id);
                [((c >> 16) & 0xff) as f64 / 255.0, ((c >> 8) & 0xff) as f64 / 255.0, (c & 0xff) as f64 / 255.0]
            }
            None => f.accent.rgb(),
        }
    }

    /// Pointer speed over the last 60 ms in points per second.
    fn crossing_speed(&self) -> f64 {
        let now = self.now();
        let recent: f64 = self.motion.iter().filter(|(t, _)| now - t <= 60.0).map(|(_, m)| m).sum();
        if recent == 0.0 { 900.0 } else { recent / 60.0 * 1000.0 }
    }

    fn note_motion(&mut self, magnitude: f64) {
        let now = self.now();
        self.motion.push_back((now, magnitude));
        while self.motion.front().is_some_and(|(t, _)| now - t > 120.0) {
            self.motion.pop_front();
        }
    }

    /// Animation and sound for a crossing. `entering`: onto a device (this screen
    /// shows the exit variant); otherwise back here (the full effect).
    fn cross_feedback(&self, entering: bool, at: oc_engine::Point, target: TargetId) {
        let f = &self.settings.feedback;
        if f.glow
            && let Some(side) = self.settings.by_id(target).map(|d| d.edge.side())
            && let Some(m) = display::monitor_at(&self.monitors, at)
        {
            let look = self.look_for(Some(target));
            self.ui.send(ToUi::Cross { look, at, display: m.rect, side, leaving: entering, speed: self.crossing_speed() });
        }
        if f.sound {
            self.ui.send(ToUi::Sound(if entering { "Pop" } else { "Tink" }));
        }
    }

    /// Light the seam as the pointer nears the edge of a connected device (only on
    /// this PC). Sent to the window thread only when it changes noticeably.
    fn update_proximity(&mut self, pos: oc_engine::Point) {
        const PROXIMITY_PX: f64 = 110.0;
        let near = if self.settings.feedback.glow && !self.engine.is_remote() && !self.settings.paused {
            display::monitor_at(&self.monitors, pos).and_then(|m| {
                let d = m.rect;
                let reach = PROXIMITY_PX * m.scale;
                self.settings
                    .devices
                    .iter()
                    .filter(|dev| self.engine.is_linked(dev.id) && self.engine.covers(dev.id, pos))
                    .map(|dev| {
                        let side = dev.edge.side();
                        let dist = match side {
                            oc_engine::Side::Right => d.max_x() - 1.0 - pos.x,
                            oc_engine::Side::Left => pos.x - d.x,
                            oc_engine::Side::Top => pos.y - d.y,
                            oc_engine::Side::Bottom => d.max_y() - 1.0 - pos.y,
                        };
                        (dist.max(0.0), side, dev.id)
                    })
                    .filter(|(dist, _, _)| *dist < reach)
                    .min_by(|a, b| a.0.total_cmp(&b.0))
                    .map(|(dist, side, id)| (pos, d, side, 1.0 - dist / reach, id))
            })
        } else {
            None
        };
        let key = near.map(|n| ((n.3 * 50.0).round() as i32, n.2, (n.0.y / 4.0) as i32, (n.0.x / 4.0) as i32));
        if key == self.prox_key {
            return;
        }
        self.prox_key = key;
        let rgb = self.rgb_for(near.map(|n| n.4));
        self.ui.send(ToUi::Proximity { near: near.map(|(p, d, s, k, _)| (p, d, s, k)), rgb });
    }

    /// Open the oneCursor window (on `page`, if given) or bring it to the front.
    pub(super) fn show_window(&mut self, page: Option<Page>) {
        self.view.open = true;
        if let Some(p) = page {
            self.view.page = p;
        }
        self.ui.send(ToUi::Show(page));
        self.ui.send(ToUi::Model(self.window_model()));
    }

    fn status(&self) -> (Status, String) {
        if !self.bt_on {
            (Status::Off, "oneCursor — Bluetooth is off".into())
        } else if self.settings.paused {
            (Status::Paused, "oneCursor — paused".into())
        } else if let Some(t) = self.engine.active_target() {
            (Status::Controlling, format!("oneCursor — controlling {}", self.name_of(t)))
        } else {
            (Status::Idle, format!("oneCursor — {} connected", self.ready.len()))
        }
    }

    fn menu_entries(&self) -> Vec<MenuEntry> {
        let active = self.engine.active_target();
        let status = if !self.bt_on {
            "Bluetooth is off".to_string()
        } else if self.settings.paused {
            "paused".to_string()
        } else if self.locked || self.secure {
            "on hold while a secure screen is up".to_string()
        } else if let Some(t) = active {
            format!("controlling {}", self.name_of(t))
        } else if self.ready.is_empty() {
            "waiting for devices".to_string()
        } else {
            format!("{} connected", self.ready.len())
        };
        // The tray is for getting somewhere fast; everything else lives in the window.
        let mut v = vec![MenuEntry::Title(format!("oneCursor — {status}")), MenuEntry::Separator];
        if self.settings.devices.is_empty() {
            v.push(MenuEntry::Title("No devices yet".into()));
        }
        for (n, d) in self.settings.devices.iter().enumerate() {
            let linked = self.engine.is_linked(d.id);
            let shortcut = if n < 9 { format!("\tCtrl+Alt+{}", n + 1) } else { String::new() };
            let (dot, state) = if active == Some(d.id) {
                ("▶", "in use")
            } else if linked {
                ("●", "connected")
            } else {
                ("○", "offline")
            };
            // Choosing a connected device moves the pointer onto it.
            v.push(MenuEntry::Item {
                title: format!("{dot} {} — {state}{shortcut}", d.label()),
                tag: tag(A_CONTROL, d.id, 0),
                checked: false,
                enabled: linked && !self.settings.paused,
            });
        }
        if !self.settings.layouts.is_empty() {
            v.push(MenuEntry::Separator);
            for (i, l) in self.settings.layouts.iter().enumerate() {
                v.push(MenuEntry::check(l.name.clone(), tag(A_LAYOUT_MENU, 0, i), self.settings.layout.as_deref() == Some(&l.name)));
            }
        }
        v.push(MenuEntry::Separator);
        v.push(MenuEntry::item("Add a device…", tag(A_ADD_MENU, 0, 0)));
        v.push(MenuEntry::item("Open oneCursor…", tag(A_OPEN, 0, 0)));
        v.push(MenuEntry::item("Settings…", tag(A_SETTINGS, 0, 0)));
        v.push(MenuEntry::Separator);
        v.push(MenuEntry::check("Pause oneCursor", tag(A_PAUSE, 0, 0), self.settings.paused));
        v.push(MenuEntry::item("Quit oneCursor", tag(A_QUIT, 0, 0)));
        v
    }

    /// Send the tray its icon state and menu (only when something changed).
    fn update_ui(&mut self) {
        let (status, tip) = self.status();
        let menu = self.menu_entries();
        let now = (status, tip, menu);
        if self.view.open {
            let m = self.window_model();
            self.ui.send(ToUi::Model(m));
        }
        if self.last_ui.as_ref() == Some(&now) {
            return;
        }
        self.last_ui = Some(now.clone());
        self.ui.send(ToUi::Status { status: now.0, tip: now.1, menu: now.2 });
    }

    /// Secure screens and lost key releases: keep the engine's idea of what is
    /// held true, and keep control on this PC while Windows owns the keyboard.
    fn check_input_health(&mut self) {
        let secure = !system::input_desktop_is_default();
        if secure != self.secure {
            self.secure = secure;
            if secure {
                log!("a secure screen has the keyboard (Ctrl+Alt+Del, UAC or lock): control returns to this PC");
            } else {
                log!("secure screen gone: crossings resume");
                // Its key releases never reached the hooks.
                capture::forget_held();
            }
            let hold = secure || self.locked;
            self.run_engine(|e, now, out| e.set_hold(now, hold, out));
            if !secure {
                self.release_stale_now();
            }
            self.update_ui();
        }
        if !self.engine.is_remote() && !secure {
            let stale = capture::stale_keys();
            if !stale.is_empty() {
                log!("releasing {} key(s) whose release never arrived: {stale:02x?}", stale.len());
                self.release_keys(&stale);
            }
        }
    }

    /// Tell the engine every modifier is up (after a secure screen took the keyboard).
    fn release_stale_now(&mut self) {
        let all: Vec<u8> = (0xE0..=0xE7).collect();
        self.release_keys(&all);
    }

    fn release_keys(&mut self, usages: &[u8]) {
        let now = self.now();
        let mut out = std::mem::take(&mut self.out);
        for &usage in usages {
            let _ = self.engine.handle(now, Input::Key { usage, down: false, repeat: false }, &mut out);
        }
        self.apply(&mut out);
        self.out = out;
    }

    // ------------------------------------------------------ housekeeping

    fn begin_shutdown(&mut self, why: &str) {
        if self.shutdown_at.is_some() {
            return;
        }
        log!("shutting down ({why}): releasing everything on the device");
        self.run_engine(|e, now, out| e.suspend(now, out));
        self.shutdown_at = Some(self.now() + 300.0);
        self.reschedule();
    }

    fn housekeeping(&mut self) {
        let now = self.now();
        if let Some(t) = self.shutdown_at {
            self.pump();
            if now >= t {
                unsafe { PostQuitMessage(0) };
            }
            return;
        }
        self.check_input_health();
        if self.view.res.launch_mb == 0.0 && now > 3000.0 {
            self.view.res.launch_mb = system::memory_mb();
        }
        if now - self.last_monitors > 2000.0 {
            self.last_monitors = now;
            self.refresh_monitors();
        }
        if now - self.last_adv > 5000.0 {
            self.last_adv = now;
            if self.bt_on {
                self.periph.ensure_advertising();
            }
            let peers: Vec<String> = self.settings.devices.iter().map(|d| d.peer.clone()).collect();
            for p in peers {
                self.update_link_for(&p);
            }
        }
        // Get back in front of hooks installed since ours (remote-desktop clients), and
        // recover if Windows dropped ours after a timeout.
        if now - self.last_rearm > 30_000.0 && !self.engine.is_remote() {
            self.last_rearm = now;
            self.later.push(Later::Rearm);
        }
        if now - self.last_stats > 60_000.0 && self.stats.sent > 0 {
            self.last_stats = now;
            log!(
                "stats: sent {} reports, busy {}, dropped {}, input events {}; subscribed: [{}]",
                self.stats.sent,
                self.stats.busy,
                self.stats.dropped,
                self.stats.events,
                self.periph.report()
            );
        }
        // Safety net: a completion Windows never reported must not stall a device.
        self.busy.clear();
        self.pump();
        self.reschedule();
        // CPU for the window's meter and General page; the model sent below carries it.
        self.sample_cpu(now);
        self.update_ui();
    }
}

/// Adapter, monitors and files: `onecursor doctor`.
pub fn doctor_report() -> String {
    let a = oc_windows::peripheral::adapter_info();
    let mut s = String::new();
    s.push_str(&format!(
        "Bluetooth adapter: {}\n  LE: {} · LE peripheral role: {} · LE Secure Connections: {}\n",
        if a.present { a.address.as_str() } else { "NOT FOUND" },
        yn(a.low_energy),
        yn(a.peripheral_role),
        yn(a.secure_connections)
    ));
    if a.present && !a.peripheral_role {
        s.push_str("  This adapter can't act as a Bluetooth keyboard. A USB Bluetooth 5 adapter that supports the LE peripheral role is needed.\n");
    }
    for m in display::monitors() {
        s.push_str(&format!(
            "Display: {}×{} at {},{} · scale {}%{}\n",
            m.rect.w,
            m.rect.h,
            m.rect.x,
            m.rect.y,
            (m.scale * 100.0).round(),
            if m.primary { " · main" } else { "" }
        ));
    }
    s.push_str(&format!("Open at sign-in: {}\n", yn(system::login_item())));
    s.push_str(&format!("Settings: {}\n", system::settings_dir().join("config.toml").display()));
    s.push_str(&format!("Log: {}\n", system::data_dir().join("oneCursor.log").display()));
    s
}

fn yn(b: bool) -> &'static str {
    if b { "yes" } else { "no" }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_tags_round_trip() {
        assert_eq!(untag(tag(A_EDGE, 513, 3)), (A_EDGE, 513, 3));
    }

    #[test]
    fn clipboard_text_becomes_press_release_pairs() {
        let (v, typed, skipped) = typing_script(0.0, "Hi!\r\n€");
        assert_eq!((typed, skipped), (4, 1));
        assert_eq!(v.len(), 8);
        assert!(v.iter().skip(1).step_by(2).all(|(_, c)| *c == Command::Keyboard(KeyboardReport::EMPTY)));
    }
}
