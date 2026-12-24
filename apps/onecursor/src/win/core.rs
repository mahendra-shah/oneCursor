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
use super::store::{self, Prefs, Saver, ThemeChoice};
use super::Done;
use oc_windows::paint::Theme;
use oc_windows::screen::{About, Os, ScreenEvent, Screens};
use oc_windows::peripheral::{Air, Peripheral, PeripheralEvent, SendResult, masked, short};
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
/// Open the oneCursor window on its Settings page.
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
pub const A_CONNECT_SOUND: u32 = 58;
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
/// Open Windows' touchpad settings.
pub const A_TOUCHPAD_SETTINGS: u32 = 72;
pub const A_THEME: u32 = 73;
pub const A_TEXT_SIZE: u32 = 74;
/// Full-screen games keep the pointer.
pub const A_GAMES: u32 = 75;
/// Ctrl+Alt shortcuts from this PC.
pub const A_KEYS: u32 = 76;
/// Show or hide the symbols to choose from.
pub const A_SYMBOLS: u32 = 77;
/// Cross at this device's edge, or reach it by shortcut only.
pub const A_USE_EDGE: u32 = 78;
/// "Is this your old …?": yes (tag value 1) or no.
pub const A_SAME: u32 = 79;
pub const A_STARTUP_SETTINGS: u32 = 80;
pub const A_PRIVACY: u32 = 81;
pub const A_WEBSITE: u32 = 82;
pub const A_WELCOME: u32 = 83;
/// Back to this PC (tray).
pub const A_BACK: u32 = 84;
pub const A_TOUCH_DONE: u32 = 85;
pub const A_REPORT: u32 = 86;
pub const A_LICENCES: u32 = 87;
/// Open the window on its Help page.
pub const A_HELP: u32 = 88;
/// See a device's screen in a window here.
pub const A_SEE: u32 = 89;

const PRIVACY_URL: &str = "https://mahendra-shah.github.io/oneCursor/privacy.html";
const WEBSITE_URL: &str = "https://mahendra-shah.github.io/oneCursor/";
const REPORT_URL: &str = "https://github.com/mahendra-shah/oneCursor/issues";
/// An engine span no pointer position falls on: the device has no edge, only shortcuts.
const NO_EDGE: (f64, f64) = (0.499_901_37, 0.499_901_37);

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

/// Key presses that open web page `url` in a computer's browser, as someone at its
/// keyboard would: Windows' Run box, the Mac's Spotlight, Linux desktops' Alt+F2.
pub fn opening_script(start: f64, os: Os, url: &str) -> VecDeque<(f64, Command)> {
    const GUI: u8 = 0xE3;
    const ALT: u8 = 0xE2;
    const R: u8 = 0x15;
    const SPACE: u8 = 0x2C;
    const F2: u8 = 0x3B;
    const ENTER: u8 = 0x28;
    let (keys, text) = match os {
        Os::Windows => ([GUI, R], url.to_string()),
        Os::Mac => ([GUI, SPACE], url.to_string()),
        Os::Linux => ([ALT, F2], format!("xdg-open {url}")),
    };
    let press = |t: f64, held: &[u8]| (t, Command::Keyboard(KeyboardReport::from_held(held.iter().copied())));
    let mut v = VecDeque::from([press(start, &keys[..1]), press(start + 40.0, &keys), press(start + 120.0, &keys[..1]), press(start + 150.0, &[])]);
    // Its box takes a moment to open, and another to take in what was typed.
    let (typing, _, _) = typing_script(start + 1100.0, &text);
    let done = typing.back().map_or(start, |(t, _)| *t) + 500.0;
    v.extend(typing);
    v.extend([press(done, &[ENTER]), press(done + TYPE_HOLD_MS, &[])]);
    v
}

/// Layout a device should get: absolute pointer for iPhone/iPad, plain otherwise.
fn layout_of(d: &Device) -> Topology {
    if d.is_ios() { Topology::CompositeAbsolute } else { Topology::Composite }
}

/// Work done after the current hook callback or event returns (never inside one).
enum Later {
    TypeClipboard(TargetId),
    /// Install the input hooks (once, when the user has started oneCursor).
    Hook,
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
    saver: Saver,
    pub prefs: Prefs,
    prefs_path: PathBuf,
    /// This thread's window, to be woken by helper threads.
    wake: isize,
    pub log_path: PathBuf,
    interval_ms: f64,
    bt_on: bool,
    advertising: String,
    typing: VecDeque<(f64, Command)>,
    later: Vec<Later>,
    /// Session locked: crossings held until it unlocks.
    locked: bool,
    /// This PC is used from afar: its keyboard isn't the one being typed on.
    afar: bool,
    /// A full-screen game has the pointer.
    game: bool,
    /// Hooks and Bluetooth are running (after the welcome).
    live: bool,
    /// Colours, size and motion last sent to the window.
    looks: Option<(Theme, f32, bool)>,
    animate: bool,
    /// Devices' last disconnection, and last "didn't arrive" repair (ms).
    gone_at: BTreeMap<TargetId, f64>,
    repaired_at: BTreeMap<TargetId, f64>,
    /// "Check again" was pressed at (ms): say how it went.
    checking: Option<f64>,
    /// Devices can't find this PC since (ms).
    quiet_since: Option<f64>,
    /// When a notice about an administrator window was last shown.
    admin_told: f64,
    last_device_change: f64,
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
    /// The touchpad scrolled or moved the pointer since the fingers came down (then a
    /// pinch isn't one), and a swipe was made with them (one per touch).
    pad_moved: bool,
    pad_swiped: bool,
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
    fake: BTreeSet<String>,
    /// Test driver: pretend Bluetooth state.
    dry_published: bool,
    /// Windows showing devices' screens (made when the first is opened).
    screens: Option<oc_windows::screen::Screens>,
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
                    a.run_later();
                });
            }
            const PBT_APMRESUMEAUTOMATIC: usize = 18;
            if w.0 == PBT_APMRESUMEAUTOMATIC {
                with_app(|a| {
                    log!("awake again");
                    a.release_all();
                    a.periph.resumed();
                });
            }
            LRESULT(1)
        }
        WM_ENDSESSION if w.0 != 0 => {
            // Windows is shutting down or signing out, or the Store is updating this app:
            // it ends as soon as this returns.
            with_app(|a| {
                a.run_engine(|e, now, out| e.suspend(now, out));
                a.pump();
                a.run_later();
            });
            oc_windows::cursor::emergency_restore();
            super::log::flush();
            LRESULT(0)
        }
        WM_DEVICECHANGE => {
            // Perhaps a Bluetooth adapter was plugged in. These come in bursts.
            with_app(|a| {
                if a.now() - a.last_device_change > 3000.0 {
                    a.last_device_change = a.now();
                    a.periph.check();
                }
            });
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
    unsafe {
        use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
        // Every key and mouse move on this PC waits for this thread.
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }
    let (mut settings, trouble) = store::load(&settings_path);
    if let Some(t) = &trouble {
        log!("{t}");
    }
    let prefs_path = settings_path.with_file_name("windows.txt");
    let mut prefs = Prefs::load(&prefs_path);
    // Whoever has devices already knows what oneCursor does.
    prefs.welcomed |= !settings.devices.is_empty();
    if let Some(id) = settings.by_peer(OLD_PLACEHOLDER_PEER).map(|d| d.id) {
        settings.forget(id);
        log!("removed a placeholder device left by an earlier experimental build");
    }

    // Bluetooth events arrive on WinRT threads: hand them to this thread.
    let tx = ui.core_tx.clone();
    let wake = hwnd.0 as isize;
    let layouts = settings.devices.iter().map(|d| (d.peer.clone(), layout_of(d))).collect();
    let periph = Peripheral::start(
        move |e| {
            let _ = tx.send(ToCore::Bt(e));
            unsafe {
                let _ = PostMessageW(Some(HWND(wake as *mut _)), WM_CORE_WAKE, WPARAM(0), LPARAM(0));
            }
        },
        layouts,
        // First-time iPhones/iPads get the absolute-pointer layout from their name.
        |name| match guess(name) {
            Guess::Iphone | Guess::Ipad => Some(Topology::CompositeAbsolute),
            Guess::Unknown => None,
            _ => Some(Topology::Composite),
        },
    );

    let monitors = display::monitors();
    let mut engine = Engine::new(Config::default());
    engine.set_displays(monitors.iter().map(|m| m.rect).collect());
    log!(
        "oneCursor {} for Windows{} — {} device(s); {} monitor(s): {}",
        oc_windows::gfx::APP_VERSION,
        if system::packaged() { " (Store)" } else { "" },
        settings.devices.len(),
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
        saver: Saver::new(settings_path.clone()),
        settings_path,
        prefs,
        prefs_path,
        wake,
        log_path,
        interval_ms: 30.0,
        bt_on: true,
        advertising: String::new(),
        typing: VecDeque::new(),
        later: Vec::new(),
        locked: false,
        afar: false,
        game: false,
        live: false,
        looks: None,
        animate: true,
        gone_at: BTreeMap::new(),
        repaired_at: BTreeMap::new(),
        checking: None,
        quiet_since: None,
        admin_told: -1e9,
        last_device_change: 0.0,
        session: None,
        lat_motion: VecDeque::new(),
        motion: VecDeque::new(),
        touchpad: Default::default(),
        recognizer: Default::default(),
        sink: oc_windows::touchpad::Sink::new(hwnd),
        mods: 0,
        k_swallowed: false,
        pad_moved: false,
        pad_swiped: false,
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
        fake: BTreeSet::new(),
        dry_published: true,
        screens: None,
        view: view::ViewState::default(),
        ui,
        events,
    };
    APP.with(|c| *c.borrow_mut() = Some(app));
    if system::dev_env("ONECURSOR_FAKE_DEVICE").is_some() {
        with_app(|a| {
            let peer = "test-fake-device".to_string();
            let id = a.settings.register(&peer);
            a.settings.set_kind(id, DeviceKind::Android);
            a.fake.insert(peer);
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
        if system::dry() {
            a.view.adapter = oc_windows::peripheral::AdapterInfo { present: true, low_energy: true, peripheral_role: true, secure_connections: true, address: "00:00:00:00:00:00".into() };
            a.view.adapter_known = true;
        }
        a.send_looks();
        // Launching oneCursor by hand opens its window (not when started at sign-in).
        if !login && (a.settings.show_window || a.settings.devices.is_empty()) {
            a.show_window(Some(Page::Arrange));
        }
        if let Some(t) = trouble {
            a.ui.send(ToUi::Notify { title: "oneCursor's settings were damaged".into(), message: "The previous version is in use; check that your devices are where they should be.".into() });
            log!("told the user: {t}");
        }
        if a.prefs.welcomed {
            a.go_live();
        } else if !system::dry() {
            // Say so at once if this PC can't do it.
            a.help(|| Done::Adapter(oc_windows::peripheral::adapter_info()));
        }
        // Asking Windows about sign-in may take a moment.
        a.help(|| {
            let on = system::refresh_login_item();
            Done::Login { wanted: on, ok: true }
        });
        a.run_later();
    });

    if system::dry() {
        log!("test copy: no input hooks, no Bluetooth");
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
        if a.cursor.is_parked() {
            a.cursor.restore(display::cursor_position());
        }
        a.screens = None;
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
        // Not `remember_layout`: a layout changes only when the user says so (testers lost
        // "Home" by arranging "Office").
        self.saver.save(&self.settings);
    }

    pub(super) fn save_prefs(&self) {
        let (p, path) = (self.prefs.clone(), self.prefs_path.clone());
        // A few bytes; not on this thread all the same.
        let _ = std::thread::Builder::new().name("oneCursor preferences".into()).spawn(move || {
            static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
            let _one = ONE.lock();
            p.save(&path);
        });
    }

    /// Do something that may take a while on a thread of its own; the result comes back
    /// as `ToCore::Done`.
    pub(super) fn help(&self, f: impl FnOnce() -> Done + Send + 'static) {
        let (tx, wake) = (self.ui.core_tx.clone(), self.wake);
        let spawned = std::thread::Builder::new().name("oneCursor helper".into()).spawn(move || {
            unsafe {
                let _ = windows::Win32::System::WinRT::RoInitialize(windows::Win32::System::WinRT::RO_INIT_MULTITHREADED);
            }
            let _ = tx.send(ToCore::Done(f()));
            unsafe {
                let _ = PostMessageW(Some(HWND(wake as *mut _)), WM_CORE_WAKE, WPARAM(0), LPARAM(0));
            }
        });
        if let Err(e) = spawned {
            log!("helper thread: {e}");
        }
    }

    fn on_done(&mut self, d: Done) {
        match d {
            Done::Adapter(a) => {
                if !self.live {
                    self.view.adapter = a;
                    self.view.adapter_known = true;
                }
                self.update_ui();
            }
            Done::Clipboard(t, text) => self.type_text(t, text),
            Done::Login { wanted, ok } => {
                if !ok {
                    log!("start with Windows: {} (refused)", if wanted { "on" } else { "off" });
                    self.ui.send(ToUi::Confirm {
                        title: "Windows didn't allow that".into(),
                        message: "oneCursor is turned off under Startup apps, and only you can turn it on again there.".into(),
                        ok: "Open Startup apps".into(),
                        danger: false,
                        tag: tag(A_STARTUP_SETTINGS, 0, 0),
                    });
                }
                self.update_ui();
            }
        }
    }

    /// The user knows what oneCursor does (now, or from an earlier start): capture input
    /// and go on the air.
    pub(super) fn go_live(&mut self) {
        if !self.live {
            self.live = true;
            self.periph.go();
            self.later.push(Later::Hook);
        }
    }

    /// Crossings are held: Windows (or someone elsewhere) has the keyboard.
    fn on_hold(&self) -> bool {
        self.locked || self.secure || self.afar
    }

    /// Colours, text size and motion: the user's choice here, or what Windows says.
    fn send_looks(&mut self) {
        let theme = if system::high_contrast() {
            Theme::Contrast
        } else {
            match self.prefs.theme {
                ThemeChoice::Light => Theme::Light,
                ThemeChoice::Dark => Theme::Dark,
                ThemeChoice::Windows => if system::theme_value("AppsUseLightTheme") == Some(1) { Theme::Light } else { Theme::Dark },
            }
        };
        self.animate = system::animations_on();
        let now = (theme, (self.prefs.size as f32 / 100.0 * system::text_size()).min(2.5), self.animate);
        if self.looks != Some(now) {
            self.looks = Some(now);
            self.ui.send(ToUi::Looks { theme: now.0, zoom: now.1, animate: now.2 });
            if let Some(s) = &self.screens {
                s.looks();
            }
        }
    }

    // ------------------------------------------------------ devices' screens

    fn screen_about(&self, d: &Device) -> About {
        use oc_windows::screen::Way::{Browser, Wireless};
        About {
            id: d.id,
            peer: d.peer.clone(),
            name: d.name.clone(),
            ways: match d.kind {
                DeviceKind::Android | DeviceKind::AndroidTablet => vec![Wireless],
                DeviceKind::Computer | DeviceKind::Unknown => vec![Browser, Wireless],
                // AirPlay only (iPhone, iPad), or a screen that is a television.
                _ => Vec::new(),
            },
            linked: self.engine.is_linked(d.id) && !self.settings.paused,
            active: self.engine.active_target() == Some(d.id),
        }
    }

    /// Can this device's screen be shown here at all?
    pub(super) fn can_see(&self, d: &Device) -> bool {
        !self.screen_about(d).ways.is_empty()
    }

    fn see_screen(&mut self, id: TargetId) {
        let Some(a) = self.settings.by_id(id).map(|d| self.screen_about(d)).filter(|a| !a.ways.is_empty()) else { return };
        if self.screens.is_none() {
            let (tx, wake) = (self.ui.core_tx.clone(), self.wake);
            let dir = self.log_path.parent().map(PathBuf::from).unwrap_or_default();
            self.screens = Screens::new(dir, move |e| {
                let _ = tx.send(ToCore::Screen(e));
                unsafe {
                    let _ = PostMessageW(Some(HWND(wake as *mut _)), WM_CORE_WAKE, WPARAM(0), LPARAM(0));
                }
            });
        }
        if let Some(s) = &mut self.screens {
            log!("opening a window for the screen of {}", a.name);
            s.open(a);
        }
    }

    fn update_screens(&mut self) {
        if self.screens.is_some() {
            let v = self.settings.devices.iter().map(|d| self.screen_about(d)).collect();
            if let Some(s) = &mut self.screens {
                s.about(v);
            }
        }
    }

    fn on_screen(&mut self, e: ScreenEvent) {
        match e {
            ScreenEvent::Control(id) => self.on_menu(tag(A_CONTROL, id, 0)),
            ScreenEvent::Back => self.on_menu(tag(A_BACK, 0, 0)),
            ScreenEvent::OpenThere { id, os, url } => {
                // Go there, as the browser's questions are answered there too.
                self.on_menu(tag(A_CONTROL, id, 0));
                if self.route != Some(id) {
                    log!("could not go to {} to open the page", self.name_of(id));
                    return;
                }
                log!("opening the sharing page on {} with its keyboard ({os:?})", self.name_of(id));
                self.typing = opening_script(self.now() + 400.0, os, &url);
                self.reschedule();
            }
            ScreenEvent::Closed(id) => log!("closed the window for the screen of {}", self.name_of(id)),
            ScreenEvent::Log(s) => log!("{s}"),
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
        let hold = self.on_hold();
        self.run_engine(|e, now, out| e.set_hold(now, hold, out));
        if on {
            self.hide_glow();
        } else {
            self.release_all();
        }
        self.update_ui();
    }

    /// Device targets for the engine. On Windows the wheel is not inverted by any
    /// natural-scrolling setting (unlike macOS), so only the user's own flip applies.
    fn targets(&self) -> Vec<oc_engine::Target> {
        let mut targets = self.settings.targets();
        for t in targets.iter_mut() {
            let Some(d) = self.settings.by_id(t.id) else { continue };
            t.scroll_scale = if d.invert_scroll { -1.0 } else { 1.0 };
            // Not said yet what it is, or reached by shortcut only: no live edge.
            if d.kind == DeviceKind::Unknown || self.prefs.no_edge.contains(&d.peer) {
                t.span = NO_EDGE;
            }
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
                ToCore::Done(d) => self.on_done(d),
                ToCore::Screen(e) => self.on_screen(e),
                ToCore::LooksChanged => {
                    self.send_looks();
                    // The tray follows the taskbar's colour.
                    self.last_ui = None;
                    self.update_ui();
                }
                #[cfg(debug_assertions)]
                ToCore::Dev(c, answer) => {
                    let r = self.on_dev(&c);
                    let _ = answer.send(r);
                }
            }
        }
    }

    fn run_later(&mut self) {
        let notes: Vec<String> = capture::NOTES.lock().map(|mut v| std::mem::take(&mut *v)).unwrap_or_default();
        for n in notes {
            log!("{n}");
        }
        for l in std::mem::take(&mut self.later) {
            // A test copy leaves the real cursor and hooks alone.
            if system::dry() && !matches!(l, Later::TypeClipboard(_)) {
                continue;
            }
            match l {
                Later::TypeClipboard(t) => self.type_clipboard(t),
                Later::Hook => match capture::install(|raw| {
                    // Busy (a message arrived inside another one's work): never let the
                    // other device's input fall through to this PC.
                    with_app(|a| a.on_raw(raw)).unwrap_or_else(|| capture::REMOTE.load(std::sync::atomic::Ordering::Relaxed))
                }) {
                    Ok(()) => {
                        log!("input capture on");
                        if !oc_windows::touchpad::register(HWND(self.wake as *mut _)) {
                            log!("touchpad raw input unavailable: touchpad gestures won't reach devices");
                        }
                    }
                    Err(e) => {
                        log!("input hooks could not be installed: {e}");
                        self.ui.send(ToUi::Notify { title: "oneCursor can't see the keyboard and mouse".into(), message: "Another program may be blocking it. Quit oneCursor and start it again.".into() });
                    }
                },
                Later::Park(p) => {
                    self.cursor.park(p);
                    self.check_admin();
                }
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
                if self.bt_on != on {
                    self.quiet_since = None;
                }
                self.bt_on = on;
                if !on {
                    self.run_engine(|e, now, out| e.suspend(now, out));
                    for s in self.scheds.values_mut() {
                        s.clear();
                    }
                }
                self.update_ui();
            }
            PeripheralEvent::Adapter(a) => {
                log!(
                    "Bluetooth adapter: {} (LE peripheral role: {})",
                    if a.present { masked(&a.address) } else { "not found".into() },
                    if a.peripheral_role { "yes" } else { "NO" }
                );
                if !a.present {
                    self.run_engine(|e, now, out| e.suspend(now, out));
                }
                self.view.adapter = a;
                self.view.adapter_known = true;
                self.update_ui();
            }
            PeripheralEvent::Undelivered { peer } => {
                // A lost release would leave a key or button held there: say "all up",
                // once a second at most (it may really be gone).
                let now = self.now();
                if let Some(id) = self.settings.by_peer(&peer).map(|d| d.id)
                    && self.repaired_at.get(&id).is_none_or(|t| now - t > 1000.0)
                {
                    self.repaired_at.insert(id, now);
                    self.scheds.remove(&id);
                    let s = self.sched(id);
                    for c in [Command::Keyboard(KeyboardReport::EMPTY), Command::Buttons(0), Command::Consumer(0)] {
                        s.push(&c);
                    }
                    self.pump();
                    self.reschedule();
                }
            }
            PeripheralEvent::Published { error: None } => log!("HID service published (keyboard, mouse, media keys)"),
            PeripheralEvent::Published { error: Some(e) } => log!("HID service FAILED to publish: {e}"),
            PeripheralEvent::Advertising(s) => {
                log!("advertising: {s} (as this PC's Bluetooth name)");
                self.advertising = s;
                self.update_ui();
            }
            PeripheralEvent::Subscribed { peer, characteristic } => {
                log!("host {} subscribed {characteristic}", masked(&peer));
                self.adopt(&peer);
                self.update_link_for(&peer);
            }
            PeripheralEvent::Unsubscribed { peer, characteristic } => {
                log!("host {} unsubscribed {characteristic}", masked(&peer));
                self.update_link_for(&peer);
            }
            PeripheralEvent::Connection { peer, connected } => {
                log!("host {} link {}", masked(&peer), if connected { "up" } else { "down" });
                self.update_link_for(&peer);
            }
            PeripheralEvent::Name { peer, name } => {
                if let Some(id) = self.settings.by_peer(&peer).map(|d| d.id) {
                    self.identify(id, &name);
                }
            }
            PeripheralEvent::LayoutServed { peer, topology } => {
                let who = self.settings.by_peer(&peer).map(|d| d.name.clone()).unwrap_or_else(|| format!("host {}", masked(&peer)));
                log!("{who} reads the report layout: given {topology:?}");
                // Its reports are now packed for this layout: start a fresh scheduler.
                if let Some(id) = self.settings.by_peer(&peer).map(|d| d.id) {
                    self.scheds.remove(&id);
                }
                self.sync_targets();
            }
            PeripheralEvent::Write { peer, characteristic: "keyboard_output", .. } => log!("host {} set the keyboard lights", masked(&peer)),
            PeripheralEvent::Write { peer, characteristic, value } => log!("host {} wrote {characteristic} = {value:02x?}", masked(&peer)),
            PeripheralEvent::Log(s) => log!("{s}"),
        }
    }

    /// A device that subscribed: remember it if it's new.
    pub(super) fn adopt(&mut self, peer: &str) {
        // Removed a moment ago: it stays away until it is added again.
        if peer.is_empty() || self.settings.by_peer(peer).is_some() || self.view.forgotten.contains(peer) {
            return;
        }
        let id = self.settings.register(peer);
        self.settle(id);
        let (adding, said) = (self.view.adding, self.view.add_kind);
        self.view.adding = false;
        log!("new device {} registered as #{id}", masked(peer));
        if let Some(name) = self.periph.name_of(peer) {
            self.identify(id, &name);
        }
        // Its name says nothing, but the user said what they were adding.
        if adding
            && let Some(kind) = said.and_then(|i| view::ADD_KINDS.get(i)).and_then(|k| k.2)
            && self.settings.by_id(id).is_some_and(|d| d.kind == DeviceKind::Unknown)
        {
            self.set_kind(id, kind);
        }
        self.periph.set_expected(None);
        self.save();
        self.sync_targets();
        // Show it in the window, selected, to say what it is and where it sits. A window
        // nobody asked for would be in the way of whatever this PC is being used for.
        self.view.new_device = Some(id);
        self.view.selected = Some(id);
        if adding || self.view.open {
            self.show_window(Some(Page::Arrange));
        } else {
            self.ui.send(ToUi::Notify { title: format!("{} connected", self.name_of(id)), message: "Open oneCursor to say where it sits.".into() });
        }
    }

    /// Give a new device a place of its own: never on top of another.
    fn settle(&mut self, id: TargetId) {
        let (parent, edge, span) = view::free_spot(&self.settings, id);
        if let Some(d) = self.settings.by_id_mut(id) {
            (d.parent, d.edge, d.span) = (parent, edge, span);
        }
    }

    /// Set what a device is. A name the user chose stays, and a phone or computer isn't
    /// left lying on its side by what it was before.
    pub(super) fn set_kind(&mut self, id: TargetId, kind: DeviceKind) {
        let before = self.settings.by_id(id).map(|d| (d.name.clone(), d.kind));
        self.settings.set_kind(id, kind);
        if let (Some((name, was)), Some(d)) = (before, self.settings.by_id_mut(id)) {
            if !view::is_default_name(&name) {
                d.name = name;
            }
            if was != kind && !matches!(kind, DeviceKind::Ipad | DeviceKind::AndroidTablet) {
                d.landscape = false;
            }
        }
    }

    /// Name a device from Windows' record of it; its kind follows when the name says so.
    fn identify(&mut self, id: TargetId, name: &str) {
        let Some(d) = self.settings.by_id(id) else { return };
        let (peer, kind, had, old) = (d.peer.clone(), d.kind, d.address.clone(), d.name.clone());
        let new_kind = match (kind, guess(name)) {
            (DeviceKind::Unknown, Guess::Iphone) => DeviceKind::Iphone,
            (DeviceKind::Unknown, Guess::Ipad) => DeviceKind::Ipad,
            (DeviceKind::Unknown, Guess::Android) => DeviceKind::Android,
            (DeviceKind::Unknown, Guess::AndroidTablet) => DeviceKind::AndroidTablet,
            (DeviceKind::Unknown, Guess::Tv) => DeviceKind::AndroidTv,
            (DeviceKind::Unknown, Guess::Computer) => DeviceKind::Computer,
            (k, _) => k,
        };
        let address = short(&peer);
        if had.as_deref() == Some(address.as_str()) && new_kind == kind && (old == name || !view::is_default_name(&old)) {
            return;
        }
        self.settings.identify(id, name, new_kind, &address);
        if !view::is_default_name(&old)
            && let Some(d) = self.settings.by_id_mut(id)
        {
            d.name = old;
        }
        log!("#{id} ({}) named by Windows; type {}", masked(&peer), new_kind.label());
        self.save();
        self.sync_targets();
    }

    fn update_link_for(&mut self, peer: &str) {
        let Some(id) = self.settings.by_peer(peer).map(|d| d.id) else { return };
        let r = self.periph.is_ready_for(peer) || self.fake.contains(peer);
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
        // A link that drops for a moment (or everything reconnecting at start) isn't news.
        let now = self.now();
        let gone = match self.gone_at.get(&id) {
            Some(t) => now - t,
            None => now,
        };
        if !r {
            self.gone_at.insert(id, now);
        } else if self.settings.feedback.connect_sound && gone > 15_000.0 && !self.on_hold() {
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
        let remote = self.engine.is_remote();
        let input = match raw {
            // A game has the pointer: pushing at its edge must not take it away.
            Raw::Move { .. } if !remote && self.game && self.prefs.games => return false,
            Raw::Char(c) => {
                if remote {
                    self.type_char(c);
                }
                return remote;
            }
            Raw::Move { pt, from } => {
                // Movement in "points" (physical pixels / scale), like the Mac's deltas.
                let scale = display::monitor_at(&self.monitors, from).map_or(1.0, |m| m.scale);
                let (dx, dy) = ((pt.x - from.x) / scale, (pt.y - from.y) / scale);
                if dx == 0.0 && dy == 0.0 {
                    return self.engine.is_remote();
                }
                let pos = display::clamp_to(&self.monitors, pt);
                self.note_motion(dx.abs() + dy.abs());
                self.pad_moved = true;
                self.update_proximity(pos);
                Input::Motion { dx, dy, pos }
            }
            Raw::Button { index, down } => Input::Button { index, down },
            Raw::Wheel { v, h } => {
                self.pad_moved = true;
                Input::Scroll { v, h }
            }
            Raw::Key { usage, down, repeat } => Input::Key { usage, down, repeat },
            Raw::Consumer { usage, down } => Input::Consumer { usage, down },
            Raw::Other { down, vk, .. } => {
                if down && self.unmapped_logged.insert(vk) {
                    log!("a key that devices don't know was pressed (not sent to them)");
                }
                return self.engine.is_remote();
            }
        };
        if let Input::Key { usage, down, repeat } = input {
            const K: u8 = 0x0E;
            const W: u8 = 0x1A;
            const DIGIT_1: u8 = 0x1E;
            const DIGIT_9: u8 = 0x26;
            let bit = match usage {
                0xE0 | 0xE4 => 1,
                0xE2 | 0xE6 => 2,
                _ => 0,
            };
            if bit != 0 {
                if down { self.mods |= bit } else { self.mods &= !bit }
            }
            // Other programs use Ctrl + Alt chords too (and AltGr types with them): they
            // keep the ones that have nowhere to go.
            if !remote && down && self.mods == 3 {
                let leads = match usage {
                    DIGIT_1..=DIGIT_9 => Some(self.settings.devices.get((usage - DIGIT_1) as usize).is_some_and(|d| self.engine.is_linked(d.id))),
                    W => Some(!self.ready.is_empty()),
                    _ => None,
                };
                if leads.is_some_and(|l| !l || !self.prefs.keys) {
                    return false;
                }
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
                    if !self.prefs.been_back {
                        self.ui.send(ToUi::Notify {
                            title: format!("You're on {}", self.name_of(target)),
                            message: "To come back, push the pointer out the way it went in, or press the left Ctrl key three times.".into(),
                        });
                    }
                    self.update_ui();
                }
                Command::ExitRemote { restore, reason, target } => {
                    capture::REMOTE.store(false, std::sync::atomic::Ordering::Relaxed);
                    self.later.push(Later::Restore(restore));
                    self.later.push(Later::Sink(None));
                    self.route = None;
                    if !self.prefs.been_back {
                        self.prefs.been_back = true;
                        self.save_prefs();
                    }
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
        // The program that owns the clipboard may take its time to hand it over.
        self.help(move || Done::Clipboard(target, system::clipboard_text()));
    }

    fn type_text(&mut self, target: TargetId, text: Option<String>) {
        if self.route != Some(target) {
            return;
        }
        let Some(text) = text else {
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

    /// A character without a key of its own (touch keyboard, dictation, text expander).
    fn type_char(&mut self, c: char) {
        let start = self.typing.back().map_or(self.now(), |(t, _)| t + TYPE_GAP_MS);
        let (script, _, _) = typing_script(start, &c.to_string());
        self.typing.extend(script);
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
        let place = |s: &Settings| s.devices.iter().map(|d| (d.id, d.parent, d.edge)).collect::<Vec<_>>();
        let before = place(&self.settings);
        f(&mut self.settings);
        view::untangle(&mut self.settings, id, &before);
        // Another device had to make room: say so, or it seems to have vanished.
        let after = place(&self.settings);
        let moved: Vec<String> = after
            .iter()
            .filter(|a| a.0 != id && before.iter().any(|b| b.0 == a.0 && b != *a))
            .filter_map(|a| self.settings.by_id(a.0))
            .map(|d| format!("{} made room: now {}", d.name, self.settings.placement_label(d).to_lowercase()))
            .collect();
        if before.len() == after.len() && !moved.is_empty() {
            self.ui.send(ToUi::Toast(moved.join(" · ")));
        }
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
            A_KIND => {
                let kind = DeviceKind::ALL[val.min(DeviceKind::ALL.len() - 1)];
                self.reconfigure(id, |_| {});
                self.set_kind(id, kind);
                self.save();
                self.sync_targets();
            }
            A_BACK => self.run_engine(|e, now, out| e.suspend(now, out)),
            A_SEE => self.see_screen(id),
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
                let Some(peer) = self.settings.by_id(id).map(|d| d.peer.clone()) else { return };
                let name = self.name_of(id);
                self.reconfigure(id, |s| view::remove_device(s, id));
                self.ready.remove(&id);
                self.gone_at.remove(&id);
                self.prefs.no_edge.retain(|p| *p != peer);
                self.save_prefs();
                self.periph.unpair_device(&peer);
                self.view.forgotten.insert(peer);
                self.sync_targets();
                log!("{name} removed");
            }
            A_PAUSE => {
                self.settings.paused = !self.settings.paused;
                if self.settings.paused {
                    self.run_engine(|e, now, out| e.suspend(now, out));
                    self.hide_glow();
                }
                // Keys pressed while paused were never seen.
                self.release_all();
                log!("{}", if self.settings.paused { "paused" } else { "resumed" });
                self.save();
                self.update_ui();
            }
            A_LOGIN => {
                let on = !system::login_item();
                self.help(move || Done::Login { wanted: on, ok: system::set_login_item(on) });
            }
            A_STARTUP_SETTINGS => system::open_uri("ms-settings:startupapps"),
            A_PRIVACY => system::open_uri(PRIVACY_URL),
            A_WEBSITE => system::open_uri(WEBSITE_URL),
            A_REPORT => system::open_uri(REPORT_URL),
            A_HELP => self.show_window(Some(Page::Help)),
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
            A_TOUCHPAD_SETTINGS => system::open_uri("ms-settings:devices-touchpad"),
            A_QUIT => self.begin_shutdown("quit from menu"),
            A_OPEN => self.show_window(Some(Page::Arrange)),
            A_SETTINGS => self.show_window(Some(Page::Settings)),
            A_ADD_MENU => {
                self.start_adding();
                self.show_window(Some(Page::Arrange));
            }
            A_LAYOUT_MENU => {
                // Same as choosing it at the top of Arrange.
                self.choose_layout(val, false);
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
        if touches.is_empty() {
            (self.pad_moved, self.pad_swiped) = (false, false);
        }
        if let Some(g) = self.recognizer.update(&touches) {
            use oc_engine::gesture::Gesture;
            match g {
                // Two fingers that scroll drift apart too: not a pinch.
                Gesture::Zoom(_) if self.pad_moved => {}
                // A finger lifting late must not make a second swipe of one.
                Gesture::Swipe { .. } if std::mem::replace(&mut self.pad_swiped, true) => {}
                _ => self.send_gesture(t, g),
            }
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
            && self.animate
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

    fn hide_glow(&mut self) {
        if self.prox_key.take().is_some() {
            self.ui.send(ToUi::Proximity { near: None, rgb: [0.0; 3] });
        }
    }

    /// The window in front belongs to a program run as administrator: Windows would give
    /// it every key meant for the device. Come back and say so.
    fn check_admin(&mut self) {
        if !self.engine.is_remote() || !system::admin_window_in_front() {
            return;
        }
        log!("an administrator window is in front and keeps the keyboard: back to this PC");
        self.run_engine(|e, now, out| e.suspend(now, out));
        let now = self.now();
        if now - self.admin_told > 60_000.0 {
            self.admin_told = now;
            self.ui.send(ToUi::Notify {
                title: "Click another window first".into(),
                message: "The window in front runs as administrator, and Windows keeps the keyboard and mouse there. Click any other window, then cross again.".into(),
            });
        }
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
        let h = self.health();
        if !h.good {
            (Status::Off, format!("oneCursor — {}", h.word))
        } else if self.settings.paused {
            (Status::Paused, "oneCursor — Paused".into())
        } else if let Some(t) = self.engine.active_target() {
            (Status::Controlling, format!("oneCursor — on {}", self.name_of(t)))
        } else {
            (Status::Idle, format!("oneCursor — {}, {} connected", h.word, self.ready.len()))
        }
    }

    fn menu_entries(&self) -> Vec<MenuEntry> {
        let active = self.engine.active_target();
        let h = self.health();
        let status = if !h.good || !self.prefs.welcomed {
            h.word
        } else if self.settings.paused {
            "Paused".to_string()
        } else if self.on_hold() {
            "On hold while a secure screen is up".to_string()
        } else if let Some(t) = active {
            format!("On {}", self.name_of(t))
        } else if self.ready.is_empty() {
            "Waiting for devices".to_string()
        } else {
            format!("{} connected", self.ready.len())
        };
        // The tray is for getting somewhere fast; everything else lives in the window.
        let mut v = vec![MenuEntry::Title(format!("oneCursor — {status}")), MenuEntry::Separator];
        if active.is_some() {
            v.push(MenuEntry::item("Back to this PC\tCtrl Ctrl Ctrl", tag(A_BACK, 0, 0)));
            v.push(MenuEntry::Separator);
        }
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
        v.push(MenuEntry::item("Help…", tag(A_HELP, 0, 0)));
        v.push(MenuEntry::Separator);
        if self.prefs.welcomed {
            v.push(MenuEntry::check("Pause oneCursor", tag(A_PAUSE, 0, 0), self.settings.paused));
        }
        v.push(MenuEntry::item("Quit oneCursor", tag(A_QUIT, 0, 0)));
        v
    }

    /// Can devices find this PC?
    fn air(&self) -> Air {
        if system::dry() {
            return if self.dry_published { Air::Up } else { Air::Failed("test".into()) };
        }
        self.periph.air()
    }

    /// Send the tray its icon state and menu (only when something changed).
    fn update_ui(&mut self) {
        self.update_screens();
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
            }
            let hold = self.on_hold();
            self.run_engine(|e, now, out| e.set_hold(now, hold, out));
            if secure {
                self.hide_glow();
            } else {
                // Its key releases never reached the hooks.
                self.release_all();
            }
            self.update_ui();
        }
        // Someone uses this PC over Remote Desktop: its own keyboard and mouse are not
        // the ones in their hands.
        let afar = !system::dry() && unsafe { GetSystemMetrics(SM_REMOTESESSION) } != 0;
        if afar != self.afar {
            self.afar = afar;
            log!("{}", if afar { "remote desktop session: crossings held" } else { "remote desktop session ended" });
            let hold = self.on_hold();
            self.run_engine(|e, now, out| e.set_hold(now, hold, out));
            self.update_ui();
        }
        let game = self.prefs.games && !self.engine.is_remote() && system::game_has_pointer();
        if game != self.game {
            self.game = game;
            log!("{}", if game { "a full-screen game has the pointer: edges off (shortcuts still work)" } else { "no full-screen game any more: edges on" });
            self.hide_glow();
        }
        if self.engine.is_remote() {
            self.check_admin();
            // The parked cursor moved by itself: Windows dropped the hooks, and input
            // is going to this PC.
            if let Some(at) = self.cursor.strayed().filter(|_| self.engine.is_remote()) {
                log!("the parked cursor moved: hooking input again");
                self.later.push(Later::Rearm);
                self.later.push(Later::Park(at));
            }
        }
        if !self.engine.is_remote() && !secure {
            let stale = capture::stale_keys();
            if !stale.is_empty() {
                log!("releasing {} key(s) whose release never arrived", stale.len());
                self.release_keys(&stale);
            }
        }
    }

    /// Forget everything held (a secure screen, a pause or sleep hid the releases).
    fn release_all(&mut self) {
        let mut all: Vec<u8> = (0xE0..=0xE7).collect();
        all.extend(capture::forget_held());
        self.release_keys(&all);
        self.mods = 0;
        self.k_swallowed = false;
    }

    fn release_keys(&mut self, usages: &[u8]) {
        let now = self.now();
        for u in usages {
            match u {
                0xE0 | 0xE4 => self.mods &= !1,
                0xE2 | 0xE6 => self.mods &= !2,
                _ => {}
            }
        }
        let mut out = std::mem::take(&mut self.out);
        for &usage in usages {
            let _ = self.engine.handle(now, Input::Key { usage, down: false, repeat: false }, &mut out);
        }
        self.apply(&mut out);
        self.out = out;
    }

    /// Test driver commands: a pretend device pairs, connects, drops; Bluetooth changes.
    #[cfg(debug_assertions)]
    fn on_dev(&mut self, c: &str) -> String {
        let mut w = c.split_whitespace();
        let (cmd, a, b) = (w.next().unwrap_or(""), w.next().unwrap_or(""), w.next().unwrap_or(""));
        let id = a.parse::<TargetId>().ok();
        match cmd {
            // `pair <name>`: a new device finishes pairing, as Windows reports it.
            "pair" => {
                let name = c["pair".len()..].trim().to_string();
                let peer = format!("test-{}-{}", self.settings.devices.len() + 1, name.replace(' ', "-"));
                self.fake.insert(peer.clone());
                self.adopt(&peer);
                if let Some(id) = self.settings.by_peer(&peer).map(|d| d.id)
                    && !name.is_empty()
                {
                    self.identify(id, &name);
                }
                self.update_link_for(&peer);
                String::new()
            }
            "link" => {
                let Some(peer) = id.and_then(|i| self.settings.by_id(i)).map(|d| d.peer.clone()) else { return "no such device".into() };
                if b == "off" { self.fake.remove(&peer) } else { self.fake.insert(peer.clone()) };
                self.update_link_for(&peer);
                String::new()
            }
            // The pointer goes onto device N (`cross 0`: back).
            "cross" => {
                match id {
                    Some(i) if i > 0 => self.run_engine(|e, now, out| e.enter_target(now, i, oc_engine::Point::new(500.0, 500.0), out)),
                    _ => self.run_engine(|e, now, out| e.suspend(now, out)),
                }
                String::new()
            }
            "bluetooth" => {
                self.bt_on = a != "off";
                self.update_ui();
                String::new()
            }
            "adapter" => {
                self.view.adapter.present = a != "none";
                self.view.adapter.peripheral_role = a == "ok";
                self.dry_published = a == "ok";
                self.update_ui();
                String::new()
            }
            // `looks light|dark|contrast 1.5`: colours and text size.
            "looks" => {
                let theme = match a { "light" => Theme::Light, "contrast" => Theme::Contrast, _ => Theme::Dark };
                self.ui.send(ToUi::Looks { theme, zoom: b.parse().unwrap_or(1.0), animate: true });
                String::new()
            }
            "welcomed" => {
                self.prefs.welcomed = true;
                self.go_live();
                self.update_ui();
                String::new()
            }
            // `see ID`: open its screen window; `screen …`: what is in them.
            "see" => {
                self.see_screen(id.unwrap_or(0));
                String::new()
            }
            "screen" => self.screens.as_ref().map_or("no screen window is open".into(), |s| s.dev(c["screen".len()..].trim())),
            "typed" => {
                let mut t = String::new();
                for (at, c) in &self.typing {
                    t.push_str(&format!("{:.0} {c:?}\n", at - self.now()));
                }
                t
            }
            "devices" => self.settings.devices.iter().map(|d| format!("  #{} {} — {}, {}, {}", d.id, d.label(), d.kind.label(), self.settings.placement_label(d), self.peer_status(d).0)).collect::<Vec<_>>().join("\n"),
            "quit" => {
                self.begin_shutdown("test driver");
                String::new()
            }
            _ => format!("unknown command `{c}`"),
        }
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
        if self.live && self.bt_on && self.air() == Air::Quiet {
            self.quiet_since.get_or_insert(now);
        } else {
            self.quiet_since = None;
        }
        if self.checking.is_some_and(|t| now - t > 2500.0) {
            self.checking = None;
            let h = self.health();
            self.ui.send(ToUi::Toast(if h.good { format!("Bluetooth: {}", h.word) } else { h.title }));
        }
        if now - self.last_adv > 5000.0 {
            self.last_adv = now;
            let peers: Vec<String> = self.settings.devices.iter().map(|d| d.peer.clone()).collect();
            for p in peers {
                self.update_link_for(&p);
            }
        }
        // Get back in front of hooks installed since ours (remote-desktop clients), and
        // recover if Windows dropped ours after a timeout.
        let every = if self.engine.is_remote() { 5_000.0 } else { 30_000.0 };
        if self.live && now - self.last_rearm > every {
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

    #[test]
    fn opening_a_page_uses_each_systems_shortcut_and_lets_go_of_every_key() {
        let url = "https://192.168.1.20:47110/ab3cd4ef";
        for (os, held, typed) in [(Os::Windows, [0xE3u8, 0x15], url.to_string()), (Os::Mac, [0xE3, 0x2C], url.to_string()), (Os::Linux, [0xE2, 0x3B], format!("xdg-open {url}"))] {
            let v: Vec<_> = opening_script(10.0, os, url).into();
            assert!(v.windows(2).all(|w| w[0].0 <= w[1].0), "in order");
            assert_eq!(v[1].1, Command::Keyboard(KeyboardReport::from_held(held)));
            assert_eq!(v[3].1, Command::Keyboard(KeyboardReport::EMPTY));
            let (text, n, skipped) = typing_script(0.0, &typed);
            assert_eq!((n, skipped), (typed.chars().count(), 0));
            assert!(v[4..v.len() - 2].iter().map(|c| &c.1).eq(text.iter().map(|c| &c.1)));
            assert_eq!(v[v.len() - 2].1, Command::Keyboard(KeyboardReport::from_held([0x28])));
            assert_eq!(v[v.len() - 1].1, Command::Keyboard(KeyboardReport::EMPTY));
        }
    }
}
