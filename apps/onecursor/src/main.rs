//! oneCursor (macOS host).
//!
//!   onecursor                 menu-bar app: edge-warp to every paired device (default)
//!   onecursor doctor          permissions, Bluetooth authorization, displays, devices
//!   onecursor advertise       publish the HID peripheral and log what hosts do
//!   onecursor demo            after a host subscribes: pointer square + typing
//!
//! Everything runs on the main run loop: tap callbacks, CoreBluetooth delegate
//! callbacks, menu actions and timers are serialized, so the engine needs no locks.
//!
//! The Windows host lives in `win/` (tray app; see win/mod.rs).

#![cfg_attr(all(target_os = "windows", not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn main() {
    eprintln!("This build has the macOS and Windows backends only. A Linux backend comes next (see SPEC.md §10).");
    std::process::exit(2);
}

#[cfg(target_os = "windows")]
fn main() {
    win::main();
}

#[cfg(target_os = "windows")]
mod win;

#[cfg(target_os = "macos")]
fn main() {
    mac::main();
}

#[cfg(target_os = "macos")]
mod log {
    use std::fs::{File, OpenOptions};
    use std::io::Write;
    use std::sync::{Mutex, OnceLock};
    use std::time::Instant;

    static T0: OnceLock<Instant> = OnceLock::new();
    static FILE: OnceLock<Mutex<Option<File>>> = OnceLock::new();

    pub fn init(path: Option<&str>) {
        T0.get_or_init(Instant::now);
        if let Some(dir) = path.and_then(|p| std::path::Path::new(p).parent()) {
            let _ = std::fs::create_dir_all(dir);
        }
        let f = path.and_then(|p| OpenOptions::new().create(true).append(true).open(p).ok());
        let _ = FILE.set(Mutex::new(f));
    }

    pub fn line(s: &str) {
        let t = T0.get_or_init(Instant::now).elapsed().as_secs_f64();
        let l = format!("[{t:9.3}] {s}\n");
        eprint!("{l}");
        if let Some(m) = FILE.get()
            && let Ok(mut g) = m.lock()
                && let Some(f) = g.as_mut() {
                    let _ = f.write_all(l.as_bytes());
                    let _ = f.flush();
                }
    }
}

#[cfg(target_os = "macos")]
macro_rules! log {
    ($($t:tt)*) => { crate::log::line(&format!($($t)*)) };
}

#[cfg(target_os = "macos")]
mod mac {
    use oc_config::{Accent, Animation, Device, DeviceKind, Edge, SPANS, Settings, TvControl};
    use oc_engine::{Command, Config, Engine, Point, Rect, Scheduler, TargetId, Verdict};
    use oc_hid::descriptor::Topology;
    use oc_hid::keymap::us_ascii_to_usage;
    use oc_hid::usage::key;
    use oc_hid::{KeyboardReport, Report};
    use oc_macos::cursor::{self, CursorControl};
    use oc_macos::feedback::{self, Animator, Look, Style};
    use oc_macos::notice::{Card, Glyph, Notice, Tone};
    use oc_macos::peripheral::{HidPeripheral, PeripheralConfig, PeripheralEvent, SendResult};
    use oc_macos::login::{self, LoginItem};
    use oc_macos::perms;
    use oc_macos::runloop::{self, Timer};
    use oc_macos::tap::{EventTap, TapMessage};
    use oc_macos::arrange::{self, ArrangeWindow, Model, Page, Shape, Tile};
    use oc_macos::logo;
    use oc_macos::sheet::{Block, Ctl, Field, Look as BtnLook, Tone as Shade};
    use oc_macos::ui::{self, MenuEntry, StatusMenu};
    use objc2_foundation::MainThreadMarker;
    use std::cell::RefCell;
    use std::collections::{BTreeMap, BTreeSet, VecDeque};
    use std::path::PathBuf;
    use std::time::Instant;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Mode {
        App,
        Doctor,
        Advertise,
        Demo,
        BenchFx,
    }

    struct Opts {
        mode: Mode,
        interval_ms: f64,
        threshold: f64,
        log: Option<String>,
        text: String,
        repeat_s: f64,
        layout: Topology,
    }

    const USAGE: &str = "\
usage: onecursor [doctor|advertise|demo] [options]
  (no command)          menu-bar app: control every paired device by pushing past its screen edge
  --layout ios|standard HID layout for all devices (default ios: absolute pointer for iPhone/iPad)
  --interval-ms N       motion report period, phase-locked (default 30)
  --threshold N         edge push needed to cross, counts (default 12)
  --log FILE            append log lines to FILE (default ~/Library/Logs/oneCursor.log)
  --text TEXT           demo: text to type (default \"Hello oneCursor!\")
  --repeat S            demo: rerun every S seconds while connected";

    fn home() -> PathBuf {
        PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into()))
    }

    fn settings_path() -> PathBuf {
        home().join("Library/Application Support/oneCursor/config.toml")
    }

    /// The desk the showcase draws: a work laptop on the left, an iPad with an Android
    /// tablet beside it and an iPhone on the right, an Android phone below.
    fn showcase_settings() -> Settings {
        let mut s = Settings::default();
        let mut add = |peer: &str, name: &str, kind: DeviceKind, edge: Edge, span: [f64; 2], landscape: bool, parent: Option<TargetId>| {
            let id = s.register(peer);
            if let Some(d) = s.by_id_mut(id) {
                (d.name, d.kind, d.edge, d.span, d.landscape, d.parent) = (name.into(), kind, edge, span, landscape, parent);
            }
            id
        };
        let laptop = add("showcase-laptop", "Work laptop", DeviceKind::Computer, Edge::Left, [0.0, 1.0], false, None);
        let ipad = add("showcase-ipad", "iPad Air", DeviceKind::Ipad, Edge::Right, [0.0, 0.5], true, None);
        add("showcase-iphone", "iPhone", DeviceKind::Iphone, Edge::Right, [0.5, 1.0], false, None);
        let tab = add("showcase-tab", "Galaxy Tab", DeviceKind::AndroidTablet, Edge::Right, [0.0, 1.0], true, Some(ipad));
        let pixel = add("showcase-pixel", "Test Pixel", DeviceKind::Android, Edge::Bottom, [0.62, 1.0], false, None);
        // Paired but switched off: shows how offline devices look, and hide.
        add("showcase-old", "Kids' iPad", DeviceKind::Ipad, Edge::Top, [0.0, 0.5], true, None);
        // The user's own symbols, on some devices (the iPhone keeps its plain name).
        for (id, name, sym) in [(laptop, "Work laptop", "💼"), (ipad, "iPad Air", "🎨"), (tab, "Galaxy Tab", "🎬"), (pixel, "Test Pixel", "🧪")] {
            s.rename(id, name, sym);
        }
        s
    }

    fn default_log_path() -> PathBuf {
        home().join("Library/Logs/oneCursor.log")
    }

    fn parse() -> Opts {
        let mut args: Vec<String> = std::env::args().skip(1).collect();
        let mode = match args.first().map(String::as_str) {
            Some("doctor") => Mode::Doctor,
            Some("advertise") => Mode::Advertise,
            Some("demo") => Mode::Demo,
            Some("bench-fx") => Mode::BenchFx,
            Some("app") | Some("run") => Mode::App,
            Some(s) if !s.starts_with("--") => {
                eprintln!("{USAGE}");
                std::process::exit(2);
            }
            _ => {
                args.insert(0, "app".into());
                Mode::App
            }
        };
        let mut o = Opts {
            mode,
            interval_ms: 30.0,
            threshold: 12.0,
            log: None,
            text: "Hello oneCursor!".into(),
            repeat_s: 0.0,
            layout: Topology::CompositeAbsolute,
        };
        let mut a = args.into_iter().skip(1);
        let num = |v: Option<String>, flag: &str| -> f64 {
            v.and_then(|s| s.parse().ok()).unwrap_or_else(|| {
                eprintln!("{flag} needs a number\n{USAGE}");
                std::process::exit(2)
            })
        };
        while let Some(f) = a.next() {
            match f.as_str() {
                "--interval-ms" => o.interval_ms = num(a.next(), "--interval-ms"),
                "--threshold" => o.threshold = num(a.next(), "--threshold"),
                "--repeat" => o.repeat_s = num(a.next(), "--repeat"),
                "--log" => o.log = a.next(),
                "--text" => o.text = a.next().unwrap_or_default(),
                "--layout" => {
                    o.layout = match a.next().as_deref() {
                        Some("ios") => Topology::CompositeAbsolute,
                        Some("standard") => Topology::Composite,
                        _ => {
                            eprintln!("--layout must be ios|standard");
                            std::process::exit(2)
                        }
                    }
                }
                _ if mode == Mode::BenchFx => {}
                other => {
                    eprintln!("unknown option {other}\n{USAGE}");
                    std::process::exit(2);
                }
            }
        }
        o
    }

    // ------------------------------------------------------------ menu tags

    const A_CONTROL: u32 = 1;
    const A_EDGE: u32 = 2;
    const A_KIND: u32 = 3;
    const A_TV: u32 = 4;
    const A_LANDSCAPE: u32 = 5;
    const A_SPEED: u32 = 6;
    const A_SCROLL: u32 = 7;
    const A_FORGET: u32 = 8;
    const A_GLOW: u32 = 20;
    const A_SOUND: u32 = 21;
    const A_HAPTIC: u32 = 22;
    const A_STYLE: u32 = 29;
    const A_PREVIEW: u32 = 30;
    const A_ACCENT: u32 = 31;
    const A_SIZE: u32 = 32;
    const A_SETTINGS: u32 = 33;
    /// Which part of its edge a device covers (index into `SPANS`).
    const A_SPAN: u32 = 34;
    /// Beside the Mac (0) or beside the n-th attach candidate (n + 1).
    const A_ATTACH: u32 = 35;
    /// Open the oneCursor window on its Arrange page.
    const A_OPEN: u32 = 36;
    /// Select a device in the Arrange inspector.
    const A_SELECT: u32 = 37;
    /// Toggle "show this window at launch".
    const A_SHOWWIN: u32 = 38;
    /// Open a Privacy & Security pane: 0 Bluetooth, 1 Accessibility, 2 Input Monitoring.
    const A_PRIVACY: u32 = 39;
    /// Show a device on the Arrange page (from the Devices page).
    const A_ARRANGE_DEV: u32 = 40;
    /// Restart the Bluetooth service (clears connections macOS failed to drop).
    const A_RESET_BT: u32 = 41;
    /// Show devices that aren't connected in Arrange (header switch and General).
    const A_SHOW_OFFLINE: u32 = 42;
    /// Show this device in Arrange (inspector switch).
    const A_SHOW_DEV: u32 = 43;
    /// A device's name, typed in the inspector.
    const A_NAME: u32 = 44;
    /// "Pair a device" in the Arrange header.
    const A_PAIR: u32 = 45;
    /// A device's symbol, typed in the inspector.
    const A_SYMBOL: u32 = 46;
    /// One of the suggested symbols, clicked (value = index in `SYMBOL_PICKS`).
    const A_SYMBOL_PICK: u32 = 47;
    /// "Emoji & Symbols": the system viewer, typing into the symbol field.
    const A_EMOJI: u32 = 48;
    const A_CONNECT: u32 = 49;
    const A_DISCONNECT: u32 = 50;
    const A_OPEN_BT: u32 = 51;
    const A_REFRESH_BT: u32 = 52;
    const A_CONNECT_CAND: u32 = 53;
    /// Close the "Add a device" panel in Arrange.
    const A_ADD_DONE: u32 = 54;
    const A_ADD_KIND: u32 = 55;
    const A_DEV_COLOUR: u32 = 56;
    const A_CONNECT_CARDS: u32 = 57;
    const A_CONNECT_SOUND: u32 = 58;
    const A_CARD_PREVIEW: u32 = 59;
    const A_ADD_MENU: u32 = 60;
    const A_LAYOUT: u32 = 61;
    const A_LAYOUT_NEW: u32 = 62;
    const A_LAYOUT_RENAME: u32 = 63;
    const A_LAYOUT_DELETE: u32 = 64;
    const A_LAYOUT_USE: u32 = 65;
    const A_LAYOUT_MENU: u32 = 66;
    /// The kinds "Add a device" has steps for.
    const ADD_KINDS: [&str; 4] = ["iPhone or iPad", "Android phone or tablet", "Windows PC", "Something else"];
    /// Symbols offered with one click; any other can be typed or picked in the viewer.
    const SYMBOL_PICKS: [&str; 17] = ["💼", "🏠", "💻", "🖥️", "📱", "📲", "⌨️", "🎮", "📺", "🎧", "🎨", "🎬", "📚", "🧪", "🚀", "❤️", "⭐"];

    /// The last symbol in `s`: the emoji viewer types each pick after the last one, and
    /// the newest pick is the one meant. Joiners, variation selectors, skin tones and
    /// keycaps stay with the emoji they belong to; flags are pairs of letters.
    fn last_symbol(s: &str) -> String {
        let cs: Vec<char> = s.trim().chars().collect();
        let joins = |c: char| matches!(c as u32, 0x200D | 0xFE0E | 0xFE0F | 0x20E3 | 0x1F3FB..=0x1F3FF | 0xE0020..=0xE007F);
        let regional = |c: char| (0x1F1E6..=0x1F1FF).contains(&(c as u32));
        let mut start = cs.len();
        while start > 0 {
            start -= 1;
            let c = cs[start];
            let after_zwj = start > 0 && cs[start - 1] as u32 == 0x200D;
            if joins(c) || after_zwj {
                continue;
            }
            // A flag: two regional letters make one symbol.
            if regional(c) {
                // Letters pair up from the start of the run: an even count ending here
                // means this is the second letter of a flag.
                let run = cs[..=start].iter().rev().take_while(|c| regional(**c)).count();
                if run % 2 == 0 {
                    start -= 1;
                }
            }
            break;
        }
        cs[start..].iter().collect()
    }
    const SIZES: [f64; 6] = [0.5, 0.75, 1.0, 1.25, 1.5, 2.0];
    /// The seam starts glowing when the pointer is this close to a device edge.
    const PROXIMITY_PX: f64 = 110.0;
    const A_PAUSE: u32 = 23;
    const A_DOCTOR: u32 = 25;
    const A_LOG: u32 = 26;
    const A_QUIT: u32 = 27;
    const A_LOGIN: u32 = 28;
    const SPEEDS: [f64; 6] = [0.5, 0.75, 1.0, 1.25, 1.5, 2.0];
    const EDGES: [Edge; 4] = [Edge::Right, Edge::Left, Edge::Top, Edge::Bottom];

    fn tag(action: u32, dev: TargetId, val: usize) -> u32 {
        (action << 24) | ((dev & 0xFFFF) << 8) | (val as u32 & 0xFF)
    }

    fn untag(t: u32) -> (u32, TargetId, usize) {
        (t >> 24, (t >> 8) & 0xFFFF, (t & 0xFF) as usize)
    }

    /// Work that must run outside the app borrow (modal alerts, quitting).
    enum Deferred {
        Info(String, String),
        /// Open the Emoji & Symbols viewer on this device's symbol field.
        Emoji(TargetId),
        OpenLog,
        OpenWindow(Page),
        Quit,
        /// Ask for a name and save the desk as a new layout.
        NewLayout,
        /// Ask for a new name for this layout.
        RenameLayout(String),
    }

    /// Measured resource use, shown on the General page.
    #[derive(Default)]
    struct Resources {
        /// Physical footprint right after launch (MB).
        launch_mb: f64,
        /// CPU sampling window: (time ms, CPU seconds) at its start.
        mark: Option<(f64, f64)>,
        /// CPU over the last sample window (% of one core).
        now: f64,
        /// Smoothed CPU while idle in the menu bar (window closed, not controlling).
        idle: Option<f64>,
        /// CPU during the last session on a device.
        controlling: Option<f64>,
        /// Median pointer-to-radio latency of the last session (ms).
        latency_p50: Option<f64>,
        /// When the window last had a click or change (ms): such samples aren't idle.
        ui_at: f64,
    }

    #[derive(Default)]
    struct Stats {
        sent: u64,
        busy: u64,
        dropped: u64,
        tap_events: u64,
        gestures_blocked: u64,
    }

    /// Pseudo target for demo mode: sends to every subscriber.
    const BROADCAST: TargetId = 0;
    const CLASSIC_BUSY_RETRY_MS: f64 = 15.0;

    fn should_skip_pump_target(is_classic: bool, ble_busy: bool, classic_busy_until: Option<f64>, now: f64) -> bool {
        if is_classic {
            classic_busy_until.is_some_and(|until| now < until)
        } else {
            ble_busy
        }
    }

    struct App {
        mode: Mode,
        t0: Instant,
        periph: HidPeripheral,
        engine: Engine,
        scheds: BTreeMap<TargetId, Scheduler>,
        route: Option<TargetId>,
        cursor: CursorControl,
        anim: Animator,
        /// The message shown beside an edge when a crossing is refused.
        notice: Notice,
        /// One status card per device, so devices reconnecting together each get theirs.
        cards: BTreeMap<TargetId, Notice>,
        /// Secure input is on: crossings are held. The app holding it, if known.
        secure: Option<Option<String>>,
        /// The held-crossing message was shown for this secure-input episode.
        secure_noticed: bool,
        motion: VecDeque<(f64, f64)>,
        prox_on: bool,
        /// Per remote session: start time, CPU seconds at start, flush ticks at start.
        session: Option<(Instant, f64, u64)>,
        /// Input → radio latency samples (ms): pointer motion, and keys/clicks.
        lat_motion: VecDeque<f64>,
        lat_key: VecDeque<f64>,
        pending_motion_since: Option<f64>,
        pending_key_since: Option<f64>,
        /// Latency line of the last finished session (for Diagnostics).
        last_latency: Option<String>,
        flush_ticks: u64,
        prox_pending: Option<Option<(Point, Rect, oc_engine::Side, f64)>>,
        prox_scheduled: bool,
        out: Vec<Command>,
        busy: bool,
        /// Per-target temporary pause (ms) when a Classic L2CAP socket hits back-pressure;
        /// prevents Classic peers from stalling BLE flushes or wedging without `ReadyToUpdate`.
        classic_busy_until: BTreeMap<TargetId, f64>,
        ready: BTreeSet<TargetId>,
        settings: Settings,
        settings_path: PathBuf,
        log_path: PathBuf,
        interval_ms: f64,
        /// New devices whose setup the window should open on.
        prompts: VecDeque<TargetId>,
        /// Last subscription snapshot compared with CoreBluetooth's (diagnostics).
        sub_check: (f64, String),
        /// Real device names from macOS (by Bluetooth id).
        names: oc_macos::paired::Names,
        /// When names were last looked up for unnamed devices (ms).
        names_at: f64,
        /// Last logged list of LE links (diagnostics).
        linked_log: String,
        /// Devices forgotten while still connected: not re-added until they disconnect.
        forgotten_live: BTreeSet<String>,
        /// `ONECURSOR_SHOWCASE`: a sample desk of devices for screenshots, shown as
        /// connected, kept in memory (saved to a temp file only); real hosts are ignored.
        showcase: bool,
        /// The Arrange inspector shows "Add a device" (steps, what is waiting, what just connected).
        ui_adding: bool,
        /// Which kind of device "Add a device" shows the steps for (`ADD_KINDS`).
        ui_add_kind: usize,
        /// A device added just now: its panel opens with a welcome until another is chosen.
        ui_new: Option<TargetId>,
        /// The next window update moves the devices to their places with a glide.
        ui_animate: std::cell::RefCell<bool>,
        /// What the classic side was last told about `ui_adding`.
        adding_told: bool,
        /// Secure input went off at this time; crossings resume once it stays off.
        secure_off_since: Option<f64>,
        /// Latest connections and disconnections, newest first: (when, text).
        activity: VecDeque<(f64, String)>,
        /// Bluetooth LE devices that keep linking and dropping without ever being
        /// usable: (links seen, first, latest). Their pairing with this Mac is broken.
        flaps: BTreeMap<String, (u32, f64, f64)>,
        out_of_sync: BTreeSet<String>,
        /// Computers whose only link to this Mac is classic (audio), not the keyboard and mouse.
        classic_up: BTreeSet<TargetId>,
        /// This Mac's name: what devices list it as once paired.
        mac_name: String,
        /// Pinch not yet sent as a zoom notch.
        pinch: f64,
        /// Trackpad gestures recognised from raw touches while on a device.
        recognizer: oc_engine::gesture::Recognizer,
        /// Fingers in the last gesture event.
        gesture_fingers: usize,
        /// This pinch was already logged.
        zoom_logged: bool,
        /// Clipboard text being typed on the active device (Ctrl+Option+V), as timed key reports.
        typing: VecDeque<(f64, Command)>,
        /// Until then, classic phones that aren't linked are not paged.
        page_hold_until: f64,
        /// Bluetooth LE devices linked to this Mac right now (whether or not they use oneCursor).
        le_linked: BTreeSet<String>,
        demo: VecDeque<(f64, Command)>,
        demo_due: Option<f64>,
        demo_repeat_ms: f64,
        demo_text: String,
        demo_ready: bool,
        stats: Stats,
        shutdown_at: Option<f64>,
        last_display_refresh: f64,
        last_stats_log: f64,
        bt_on: bool,
        /// Resource readings for the General page and the sidebar meter.
        res: Resources,
        /// The oneCursor window's page and selected device.
        ui_page: Page,
        ui_selected: Option<TargetId>,
    }

    thread_local! {
        static APP: RefCell<Option<App>> = const { RefCell::new(None) };
        static DEFERRED: RefCell<VecDeque<PeripheralEvent>> = const { RefCell::new(VecDeque::new()) };
        static FLUSH: RefCell<Option<Timer>> = const { RefCell::new(None) };
        static MENU: RefCell<Option<StatusMenu>> = const { RefCell::new(None) };
        static WINDOW: RefCell<Option<ArrangeWindow>> = const { RefCell::new(None) };
    }

    /// Run `f` on the app, if it's there and not already borrowed. At quit the app is
    /// dropped during thread-local teardown and its Bluetooth objects still report
    /// closing links: `try_with` turns those into no-ops instead of an abort.
    fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
        APP.try_with(|cell| {
            let mut g = cell.try_borrow_mut().ok()?;
            g.as_mut().map(f)
        })
        .ok()
        .flatten()
    }

    fn flush_fire_in(secs: f64) {
        FLUSH.with(|t| {
            if let Some(t) = t.borrow().as_ref() {
                t.fire_in(secs);
            }
        });
    }

    fn flush_pause() {
        FLUSH.with(|t| {
            if let Some(t) = t.borrow().as_ref() {
                t.pause();
            }
        });
    }

    fn set_icon(state: logo::Status, tooltip: &str) {
        MENU.with(|m| {
            if let Some(m) = m.borrow().as_ref() {
                m.set_status(state, tooltip);
            }
        });
    }

    fn dispatch_peripheral(ev: PeripheralEvent) {
        // Delegate callbacks can re-enter while the app is mid-send; defer those.
        if with_app(|a| a.on_peripheral(ev.clone())).is_none() {
            // During teardown the queue may be gone too: then there's nobody to tell.
            let _ = DEFERRED.try_with(|d| d.borrow_mut().push_back(ev));
        }
    }

    fn drain_deferred() {
        loop {
            let Some(ev) = DEFERRED.with(|d| d.borrow_mut().pop_front()) else { break };
            if with_app(|a| a.on_peripheral(ev.clone())).is_none() {
                DEFERRED.with(|d| d.borrow_mut().push_front(ev));
                break;
            }
        }
    }

    fn run_deferred(mtm: MainThreadMarker, d: Deferred) {
        match d {
            Deferred::Info(title, msg) => ui::info(mtm, &title, &msg),
            Deferred::OpenWindow(p) => open_window(mtm, Some(p)),
            Deferred::OpenLog => {
                let p = with_app(|a| a.log_path.clone()).unwrap_or_else(default_log_path);
                let _ = std::process::Command::new("open").arg(p).spawn();
            }
            Deferred::Quit => ui::quit(mtm),
            Deferred::NewLayout => {
                let n = with_app(|a| a.settings.layouts.len()).unwrap_or(0);
                let suggestion = ["Home desk", "Office", "Travel", "Studio", "Couch"].get(n).copied().unwrap_or("Layout");
                if let Some(name) = ui::prompt(
                    mtm,
                    "Save this desk as a layout",
                    "Every device and where it sits. Switch layouts from the top of Arrange, and devices move back into place.",
                    suggestion,
                    "Save",
                ) {
                    with_app(|a| {
                        if a.settings.save_layout(&name) {
                            log!("layout saved: {name}");
                            a.save();
                        }
                    });
                }
                refresh_window();
            }
            Deferred::RenameLayout(old) => {
                if let Some(name) = ui::prompt(mtm, "Rename layout", "", &old, "Rename") {
                    with_app(|a| {
                        if a.settings.rename_layout(&old, &name) {
                            a.save();
                        }
                    });
                }
                refresh_window();
            }
            Deferred::Emoji(id) => {
                WINDOW.with(|w| {
                    if let Some(win) = w.borrow().as_ref() {
                        win.focus_input(tag(A_SYMBOL, id, 0));
                    }
                });
                ui::character_palette(mtm);
            }
        }
    }

    /// Show the oneCursor window (created on first use), on `page` if given.
    fn open_window(mtm: MainThreadMarker, page: Option<Page>) {
        if let Some(p) = page {
            with_app(|a| a.ui_page = p);
        }
        // Opening the window is a good moment to retry devices that are waiting.
        with_app(|a| a.refresh_connections());
        let Some(model) = with_app(|a| a.window_model()) else {
            log!("open window: app busy, skipped");
            return;
        };
        WINDOW.with(|w| {
            let mut w = w.borrow_mut();
            let win = w.get_or_insert_with(|| ArrangeWindow::new(mtm, move |e| on_window_event(mtm, e)));
            win.update(model);
            win.show();
        });
    }

    fn on_window_event(mtm: MainThreadMarker, e: arrange::Event) {
        if matches!(e, arrange::Event::Closed) {
            // Closing the window ends "Add a device".
            with_app(|a| a.ui_adding = false);
            // Free the window's views and buffers; it is rebuilt on the next open.
            runloop::after(0.2, || {
                runloop::pool(|| WINDOW.with(|w| drop(w.borrow_mut().take())));
                log!("window closed and freed");
            });
            return;
        }
        if let Some(Some(d)) = with_app(|a| a.on_window(e)) {
            run_deferred(mtm, d);
        }
        runloop::after(0.0, refresh_window);
    }

    /// Development aid (`ONECURSOR_SNAPSHOT=/dir`): write PNGs of the window's pages,
    /// a selected device and a drag in progress.
    fn debug_snapshots(mtm: MainThreadMarker, dir: &str) {
        let first = with_app(|a| a.settings.devices.first().map(|d| d.id)).flatten();
        let shot = |name: &str, drag: Option<(u32, f64, f64)>| {
            if dir == "-" {
                return; // memory probe only
            }
            let path = format!("{dir}/{name}.png");
            let ok = WINDOW.with(|w| w.borrow().as_ref().is_some_and(|win| win.debug_snapshot(&path, drag)));
            log!("snapshot {path}: {}", if ok { "ok" } else { "FAILED" });
        };
        log!("memory: before opening the window {:.1} MB", crate::bench::footprint_now_mb());
        open_window(mtm, Some(Page::Arrange));
        // `ONECURSOR_SNAPSIZE=1280x800`: take the pictures at that window size.
        if let Some((w, h)) = std::env::var("ONECURSOR_SNAPSIZE").ok().and_then(|v| {
            let (w, h) = v.split_once('x')?;
            Some((w.parse::<f64>().ok()?, h.parse::<f64>().ok()?))
        }) {
            WINDOW.with(|win| win.borrow().as_ref().map(|win| win.debug_resize(w, h)));
            open_window(mtm, Some(Page::Arrange));
        }
        shot("1-arrange", None);
        WINDOW.with(|w| w.borrow().as_ref().map(|win| win.debug_sidebar_hover(true)));
        shot("1a-meter-hover", None);
        WINDOW.with(|w| w.borrow().as_ref().map(|win| win.debug_sidebar_hover(false)));
        with_app(|a| a.ui_adding = true);
        open_window(mtm, Some(Page::Arrange));
        shot("1b-add-device", None);
        with_app(|a| a.ui_add_kind = 2);
        open_window(mtm, Some(Page::Arrange));
        shot("1c-add-windows", None);
        with_app(|a| {
            a.ui_add_kind = 0;
            a.ui_adding = false;
        });
        if let Some(id) = first {
            with_app(|a| {
                a.ui_selected = Some(id);
                a.ui_new = Some(id);
            });
            open_window(mtm, Some(Page::Arrange));
            shot("2-selected", None);
            with_app(|a| a.ui_new = None);
            let below = cursor::displays().iter().map(|r| r.y + r.h).fold(0.0, f64::max);
            shot("3-drag-bottom", Some((id, 700.0, below + 420.0)));
            shot("4-drag-left", Some((id, -520.0, 300.0)));
            with_app(|a| a.ui_selected = None);
        }
        open_window(mtm, Some(Page::Devices));
        shot("5-devices", None);
        open_window(mtm, Some(Page::Feedback));
        shot("6-feedback", None);
        open_window(mtm, Some(Page::Shortcuts));
        shot("7-shortcuts", None);
        open_window(mtm, Some(Page::General));
        shot("8-general", None);
        // Arrange with offline devices hidden (not saved).
        let was = with_app(|a| std::mem::replace(&mut a.settings.show_offline, false)).unwrap_or(true);
        open_window(mtm, Some(Page::Arrange));
        shot("9-offline-hidden", None);
        with_app(|a| a.settings.show_offline = was);
        // Two layouts: the desk as it is, and one with the laptop moved to the right.
        with_app(|a| {
            a.settings.save_layout("Home desk");
            if let Some(id) = a.settings.devices.first().map(|d| d.id) {
                a.settings.set_edge(id, Edge::Bottom);
            }
            a.settings.save_layout("Office");
            a.settings.use_layout("Home desk");
            a.sync_targets();
        });
        open_window(mtm, Some(Page::Arrange));
        shot("10-layouts", None);
        open_window(mtm, Some(Page::Arrange));
        // Memory: realistic use of the window at 60 frames/s through the run loop,
        // with a settle after each phase, then after closing it.
        log!("memory: window open {:.1} MB", crate::bench::footprint_now_mb());
        probe_step(mtm, 0);
    }

    /// Development aid (`ONECURSOR_TYPETEST=/dir`): rename the first device and give
    /// it a symbol the way a person would — a key at a time, then the emoji viewer
    /// twice — logging the result and taking a picture after each stage.
    fn type_test(mtm: MainThreadMarker, dir: String) {
        let Some(id) = with_app(|a| a.settings.devices.first().map(|d| d.id)).flatten() else { return };
        with_app(|a| a.ui_selected = Some(id));
        open_window(mtm, Some(Page::Arrange));
        let win = |f: Box<dyn Fn(&ArrangeWindow)>| WINDOW.with(|w| w.borrow().as_ref().map(|win| f(win)));
        let report = move |stage: &'static str, dir: String| {
            let label = with_app(|a| a.settings.by_id(id).map(|d| format!("{:?} / {:?}", d.name, d.symbol))).flatten().unwrap_or_default();
            let path = format!("{dir}/{stage}.png");
            let ok = WINDOW.with(|w| w.borrow().as_ref().is_some_and(|win| win.debug_snapshot(&path, None)));
            log!("type test {stage}: device is {label} (snapshot {ok})");
        };
        let mut t = 0.6;
        let d = dir.clone();
        runloop::after(t, move || {
            let focused = win(Box::new(move |w| { w.focus_input(tag(A_NAME, id, 0)); })).is_some();
            log!("type test: name field focused: {focused}");
            report("a-focused", d);
        });
        for ch in "Office PC".chars() {
            t += 0.12;
            runloop::after(t, move || {
                win(Box::new(move |w| w.debug_type(&ch.to_string())));
            });
        }
        t += 0.5;
        let d = dir.clone();
        runloop::after(t, move || report("b-renamed", d));
        // The emoji viewer types into the focused symbol field; a second pick lands after the first.
        t += 0.3;
        runloop::after(t, move || {
            win(Box::new(move |w| { w.focus_input(tag(A_SYMBOL, id, 0)); w.debug_type("🚀"); }));
        });
        t += 0.5;
        let d = dir.clone();
        runloop::after(t, move || report("c-first-emoji", d));
        t += 0.3;
        runloop::after(t, move || {
            win(Box::new(move |w| w.debug_type("🎧")));
        });
        t += 0.5;
        let d = dir.clone();
        runloop::after(t, move || report("d-second-emoji", d));
        t += 0.3;
        runloop::after(t, move || on_window_event(mtm, arrange::Event::Form(tag(A_SYMBOL_PICK, id, 0), 3.0)));
        t += 0.5;
        runloop::after(t, move || report("e-chip", dir.clone()));
    }

    /// Development aid (`ONECURSOR_DRAGTEST=/dir`): drag the first device with real
    /// mouse events to the left edge and back, rendering each stage.
    fn drag_test(mtm: MainThreadMarker, dir: String, step: usize) {
        let Some(id) = with_app(|a| a.settings.devices.first().map(|d| d.id)).flatten() else { return };
        let shot = |name: &str| {
            let path = format!("{dir}/{name}.png");
            let ok = WINDOW.with(|w| w.borrow().as_ref().is_some_and(|win| win.debug_snapshot(&path, None)));
            log!("dragtest {name}: {}", if ok { "ok" } else { "FAILED" });
        };
        let win = |f: &dyn Fn(&ArrangeWindow)| WINDOW.with(|w| w.borrow().as_ref().map(f));
        let next = move |dt: f64, dir: String| runloop::after(dt, move || drag_test(mtm, dir, step + 1));
        let desk = cursor::displays().into_iter().reduce(|a, b| {
            let x0 = a.x.min(b.x);
            let y0 = a.y.min(b.y);
            Rect::new(x0, y0, (a.x + a.w).max(b.x + b.w) - x0, (a.y + a.h).max(b.y + b.h) - y0)
        });
        let Some(desk) = desk else { return };
        let mid_y = desk.y + desk.h / 2.0;
        match step {
            0 => {
                open_window(mtm, Some(Page::Arrange));
                with_app(|a| a.ui_selected = None);
                open_window(mtm, Some(Page::Arrange));
                return next(0.5, dir);
            }
            1 => shot("a-before"),
            2 => {
                let c = WINDOW.with(|w| w.borrow().as_ref().and_then(|win| win.debug_tile_centre(id)));
                let Some(c) = c else { return };
                win(&|w| w.debug_mouse(0, c));
                // Drag in 12 steps to just left of the desktop.
                for k in 1..=12 {
                    let f = k as f64 / 12.0;
                    let p = (c.0 + (desk.x - 350.0 - c.0) * f, c.1 + (mid_y - c.1) * f);
                    win(&|w| w.debug_mouse(1, p));
                }
                return next(0.2, dir);
            }
            3 => shot("b-mid-drag"),
            4 => {
                win(&|w| w.debug_mouse(2, (desk.x - 350.0, mid_y)));
                return next(0.5, dir);
            }
            5 => {
                let ghost = WINDOW.with(|w| w.borrow().as_ref().is_some_and(ArrangeWindow::debug_ghost_visible));
                log!("dragtest dragged copy after drop: {}", if ghost { "STILL VISIBLE (bug)" } else { "hidden" });
                shot("c-after-drop-left");
            }
            6 => {
                let c = WINDOW.with(|w| w.borrow().as_ref().and_then(|win| win.debug_tile_centre(id)));
                let Some(c) = c else { return };
                win(&|w| w.debug_mouse(0, c));
                for k in 1..=12 {
                    let f = k as f64 / 12.0;
                    let p = (c.0 + (desk.x + desk.w + 350.0 - c.0) * f, c.1 + (mid_y - c.1) * f);
                    win(&|w| w.debug_mouse(1, p));
                }
                win(&|w| w.debug_mouse(2, (desk.x + desk.w + 350.0, mid_y)));
                return next(0.5, dir);
            }
            7 => {
                shot("d-after-drop-right");
                return;
            }
            _ => return,
        }
        next(0.2, dir);
    }

    /// One frame of the memory probe; phases run back to back.
    fn probe_step(mtm: MainThreadMarker, i: usize) {
        const F: usize = 60; // frames per second
        let mb = crate::bench::footprint_now_mb;
        let first = with_app(|a| a.settings.devices.first().map(|d| d.id)).flatten();
        let win = |f: &dyn Fn(&ArrangeWindow)| WINDOW.with(|w| w.borrow().as_ref().map(f));
        let next = |dt: f64| runloop::after(dt, move || probe_step(mtm, i + 1));
        match i {
            // 30 page switches, 10 per second.
            0..30 => {
                runloop::pool(|| open_window(mtm, Some([Page::Arrange, Page::Feedback, Page::General][i % 3])));
                return next(0.1);
            }
            30 => {
                open_window(mtm, Some(Page::Arrange));
                return next(1.0);
            }
            31 => {
                log!("memory: after 30 page switches {:.1} MB", mb());
                return next(8.0);
            }
            32 => {
                log!("memory: 8 s later {:.1} MB", mb());
                win(&|w| w.debug_maximise());
                return next(1.0);
            }
            33 => log!("memory: maximised {:.1} MB", mb()),
            // 4 s of mouse movement.
            34..=272 => {
                win(&|w| w.debug_hover(i));
                return next(1.0 / F as f64);
            }
            273 => {
                return next(1.0);
            }
            274 => log!("memory: after 4 s of hovering {:.1} MB", mb()),
            // 3 s of dragging a device around.
            275..=454 => {
                if let Some(id) = first {
                    win(&|w| w.debug_drag(id, Some(i)));
                }
                return next(1.0 / F as f64);
            }
            455 => {
                if let Some(id) = first {
                    win(&|w| w.debug_drag(id, None));
                }
                return next(1.0);
            }
            456 => log!("memory: after 3 s of dragging {:.1} MB", mb()),
            457 => {
                let r = WINDOW.with(|w| w.borrow().as_ref().map(ArrangeWindow::debug_perform_close));
                log!("close button: {r:?}");
                return next(3.0);
            }
            458 => {
                log!("memory: 3 s after closing the window {:.1} MB", mb());
                return;
            }
            _ => return,
        }
        next(0.0);
    }

    /// Update just the sidebar's live readout, if the window is open.
    fn refresh_meter() {
        let Some(meter) = with_app(|a| a.meter()) else { return };
        WINDOW.with(|w| {
            if let Some(win) = w.borrow().as_ref().filter(|w| w.is_visible()) {
                win.update_meter(meter);
            }
        });
    }

    /// Re-render the window from current state, if it is open.
    fn refresh_window() {
        let visible = WINDOW.with(|w| w.borrow().as_ref().is_some_and(ArrangeWindow::is_visible));
        if !visible {
            return;
        }
        if let Some(model) = with_app(|a| a.window_model()) {
            WINDOW.with(|w| {
                if let Some(win) = w.borrow().as_ref() {
                    win.update(model);
                }
            });
        }
    }

    fn demo_script(start: f64, has_mouse: bool, text: &str) -> VecDeque<(f64, Command)> {
        let mut v = VecDeque::new();
        let mut t = start;
        if has_mouse {
            for (dx, dy) in [(1, 0), (0, 1), (-1, 0), (0, -1)] {
                for _ in 0..30 {
                    v.push_back((t, Command::Motion { dx: dx * 10, dy: dy * 10 }));
                    t += 16.0;
                }
                t += 150.0;
            }
            t += 300.0;
        }
        for c in text.chars() {
            let Some((u, shift)) = us_ascii_to_usage(c) else { continue };
            let held: Vec<u8> = if shift { vec![key::LEFT_SHIFT, u] } else { vec![u] };
            v.push_back((t, Command::Keyboard(KeyboardReport::from_held(held))));
            t += 40.0;
            v.push_back((t, Command::Keyboard(KeyboardReport::EMPTY)));
            t += 60.0;
        }
        v
    }

    /// Secure input must stay off this long before crossings resume.
    const SECURE_OFF_SETTLE_MS: f64 = 1500.0;
    /// A device that links this many times within the window, never usable, has a
    /// pairing this Mac can't decrypt (macOS drops each link in under a second).
    const FLAP_LINKS: u32 = 4;
    const FLAP_WINDOW_MS: f64 = 60_000.0;
    /// Pinch amount (NSEvent magnification) per Ctrl + wheel notch on a computer.
    const PINCH_STEP: f64 = 0.08;
    /// Longest clipboard text typed in one go.
    const TYPE_MAX_CHARS: usize = 5000;
    /// Each key is held this long, then released for `TYPE_GAP_MS` (about 22 a second).
    const TYPE_HOLD_MS: f64 = 30.0;
    const TYPE_GAP_MS: f64 = 15.0;
    /// While a Bluetooth LE host is reading or subscribing, phones that aren't
    /// linked are not paged: paging takes the radio and stalls that host's setup.
    const PAGE_HOLD_MS: f64 = 20_000.0;

    /// Key presses that type `text` on a device with a US keyboard layout, the count
    /// typed, and the count left out (characters with no key there, or past the cap).
    fn typing_script(start: f64, text: &str) -> (VecDeque<(f64, Command)>, usize, usize) {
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

    impl App {
        fn now(&self) -> f64 {
            self.t0.elapsed().as_secs_f64() * 1000.0
        }

        fn new_sched(&self) -> Scheduler {
            let topo = self.periph.topology();
            let mut s = Scheduler::new(self.interval_ms, topo.has_mouse());
            s.rel_max = topo.relative_max();
            s.abs_click_pair = topo.has_absolute();
            s
        }

        fn name_of(&self, id: TargetId) -> String {
            self.settings.by_id(id).map(|d| d.name.clone()).unwrap_or_else(|| format!("device {id}"))
        }

        /// Connected, as the window shows it (every device, in the showcase).
        fn shown_linked(&self, id: TargetId) -> bool {
            (self.showcase && self.settings.by_id(id).is_some_and(|d| d.peer != "showcase-old")) || self.engine.is_linked(id)
        }

        fn save(&mut self) {
            // The layout in use keeps every change to where devices sit.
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

        fn sync_targets(&mut self) {
            // The report layout each phone gets at its next connection.
            let layouts = self
                .settings
                .devices
                .iter()
                .map(|d| (d.peer.clone(), if d.is_ios() { Topology::CompositeAbsolute } else { Topology::Composite }))
                .collect();
            self.periph.set_layouts(layouts);
            let mut targets = self.settings.targets();
            // A phone drives the pointer it was actually given: an iPhone that connected
            // while unidentified has the plain layout until it reconnects.
            for t in targets.iter_mut() {
                let peer = self.settings.by_id(t.id).map(|d| d.peer.clone()).unwrap_or_default();
                if matches!(t.mode, oc_engine::TargetMode::Absolute { .. }) && self.periph.served_layout(&peer) == Some(Topology::Composite) {
                    t.mode = oc_engine::TargetMode::Relative;
                }
            }
            self.run_engine(|e, now, out| e.set_targets(now, targets, out));
            let ids: Vec<TargetId> = self.settings.devices.iter().map(|d| d.id).collect();
            self.scheds.retain(|id, _| *id == BROADCAST || ids.contains(id));
            self.ready.retain(|id| ids.contains(id));
            let peers: Vec<String> = self.settings.devices.iter().map(|d| d.peer.clone()).collect();
            for p in peers {
                self.update_link_for(&p);
            }
            self.update_icon();
        }

        fn update_icon(&self) {
            runloop::after(0.0, refresh_window);
            if self.mode != Mode::App {
                return;
            }
            if self.settings.paused {
                set_icon(logo::Status::Paused, "oneCursor — paused");
            } else if let Some(owner) = &self.secure {
                set_icon(logo::Status::Held, &format!("oneCursor — on hold: {}", held_reason(owner.as_deref())));
            } else if let Some(t) = self.engine.active_target() {
                set_icon(logo::Status::Controlling, &format!("oneCursor — controlling {}", self.name_of(t)));
            } else {
                set_icon(logo::Status::Idle, &format!("oneCursor — {} connected", self.ready.len()));
            }
        }

        fn on_peripheral(&mut self, ev: PeripheralEvent) {
            match &ev {
                PeripheralEvent::ReadyToUpdate => {
                    self.busy = false;
                    self.pump();
                    self.reschedule();
                    return;
                }
                PeripheralEvent::ClassicReadyToUpdate(central) => {
                    if let Some(d) = self.settings.by_peer(central) {
                        self.classic_busy_until.remove(&d.id);
                    }
                    self.pump();
                    self.reschedule();
                    return;
                }
                PeripheralEvent::LayoutServed { .. } => {}
                PeripheralEvent::Read { characteristic, offset } => {
                    log!("host read {characteristic} (offset {offset})");
                    self.page_hold_until = self.now() + PAGE_HOLD_MS;
                }
                PeripheralEvent::Write { characteristic: "keyboard_output", value } => {
                    let leds = value.first().copied().unwrap_or(0);
                    log!("host wrote keyboard LEDs = {leds:#04x} (caps lock {})", if leds & 2 != 0 { "ON" } else { "off" });
                }
                PeripheralEvent::Write { characteristic, value } => {
                    log!("host wrote {characteristic} = {value:02x?}");
                    if *characteristic == "control_point" {
                        self.update_icon();
                        if self.mode == Mode::App
                            && self.ui_page == Page::Devices
                            && WINDOW.with(|w| w.try_borrow().ok().is_some_and(|w| w.as_ref().is_some_and(ArrangeWindow::is_visible)))
                        {
                            runloop::after(0.0, refresh_window);
                        }
                    }
                }
                PeripheralEvent::State(s) => {
                    log!("bluetooth: {s}");
                    self.bt_on = *s == "poweredOn";
                    if self.bt_on {
                        self.periph.classic_on_powered_on();
                    } else {
                        self.busy = false;
                        self.classic_busy_until.clear();
                        self.periph.classic_on_powered_off();
                    }
                    self.update_icon();
                }
                PeripheralEvent::ClassicLog(msg) => {
                    log!("{msg}");
                    self.update_icon();
                }
                PeripheralEvent::ServiceAdded { name, error: None } => log!("service added: {name} ✓"),
                PeripheralEvent::ServiceAdded { name, error: Some(e) } => log!("service FAILED: {name}: {e}"),
                PeripheralEvent::ServiceBuildFailed { name, reason } => log!("characteristic build FAILED: {name}: {reason}"),
                PeripheralEvent::AdvertisingStarted { error: None } => match std::env::var("ONECURSOR_ADV_APPEARANCE") {
                    Ok(v) => log!("advertising as \"oneCursor\" ✓ (experiment: appearance {v} requested)"),
                    Err(_) => log!("advertising as \"oneCursor\" ✓"),
                },
                PeripheralEvent::AdvertisingStarted { error: Some(e) } => log!("advertising FAILED: {e}"),
                PeripheralEvent::Subscribed { central, characteristic, max_update_len } => {
                    log!("host {} subscribed {characteristic} (max update {max_update_len} B)", short(central));
                    if !Self::is_classic_peer(central) {
                        self.page_hold_until = self.now() + PAGE_HOLD_MS;
                    }
                }
                PeripheralEvent::Unsubscribed { central, characteristic } => {
                    log!("host {} unsubscribed {characteristic}", short(central))
                }
            }
            match ev {
                PeripheralEvent::Subscribed { central, .. } => {
                    self.adopt(&central);
                    self.update_link_for(&central);
                }
                PeripheralEvent::Unsubscribed { central, .. } => {
                    if let Some(d) = self.settings.by_peer(&central) {
                        self.classic_busy_until.remove(&d.id);
                    }
                    if !self.periph.is_ready_for(&central) {
                        self.forgotten_live.remove(&central);
                    }
                    self.update_link_for(&central);
                }
                PeripheralEvent::LayoutServed { central, topology } => {
                    let who = self.settings.by_peer(&central).map(|d| d.name.clone()).unwrap_or_else(|| format!("host {}", short(&central)));
                    log!("{who} reads the report layout: given {topology:?}");
                    if self.mode == Mode::App {
                        self.sync_targets();
                    }
                }
                _ => {}
            }
        }

        /// A host that subscribed: register it if it's new (unless forgotten while still
        /// connected), and show it in the window to set up.
        fn adopt(&mut self, peer: &str) {
            if self.mode != Mode::App || self.showcase || self.settings.by_peer(peer).is_some() || self.forgotten_live.contains(peer) {
                return;
            }
            let id = self.settings.register(peer);
            self.ui_adding = false;
            log!("new device {} registered as #{id}; opening the window to set it up", short(peer));
            self.identify(id);
            self.save();
            self.sync_targets();
            self.prompts.push_back(id);
            self.ui_new = Some(id);
        }

        /// Name a device from macOS's own record of it ("mahendra's iPhone"); its kind
        /// follows when the name says iPhone/iPad. Other kinds are left for the user.
        fn identify(&mut self, id: TargetId) {
            use oc_macos::paired::{guess, Guess};
            let Some(d) = self.settings.by_id(id) else { return };
            let (peer, kind) = (d.peer.clone(), d.kind);
            let classic = peer.strip_prefix(oc_macos::classic::PREFIX);
            let name = match classic {
                Some(addr) => oc_macos::classic::ClassicHid::name_of(addr),
                None => self.names.name_of(&peer),
            };
            let Some(name) = name else { return };
            let new_kind = match (kind, guess(&name)) {
                // Classic HID hosts: Android phones and tablets, and laptops, told
                // apart by the class they announce (iPhone/iPad use Bluetooth LE).
                (DeviceKind::Unknown, _) if classic.is_some() => {
                    use oc_macos::classic::{ClassicHid, ClassicKind};
                    match classic.and_then(ClassicHid::kind_of) {
                        Some(ClassicKind::Tablet) => DeviceKind::AndroidTablet,
                        Some(ClassicKind::Computer) => DeviceKind::Computer,
                        _ if guess(&name) == Guess::Computer => DeviceKind::Computer,
                        _ => DeviceKind::Android,
                    }
                }
                (DeviceKind::Unknown, Guess::Iphone) => DeviceKind::Iphone,
                (DeviceKind::Unknown, Guess::Ipad) => DeviceKind::Ipad,
                (DeviceKind::Unknown, Guess::Android) => DeviceKind::Android,
                (DeviceKind::Unknown, Guess::AndroidTablet) => DeviceKind::AndroidTablet,
                (DeviceKind::Unknown, Guess::Computer) => DeviceKind::Computer,
                (k, _) => k,
            };
            self.settings.identify(id, &name, new_kind, &peer);
            log!("#{id} ({}) is \"{name}\" per macOS; type {}", short(&peer), new_kind.label());
            self.save();
            self.sync_targets();
        }

        /// Start oneCursor afresh. macOS sometimes keeps a phone listed as connected
        /// after it has gone (unpaired, out of range); while it does, that phone can't
        /// pair again, and only a new process clears it. Devices still paired reconnect
        /// within a couple of seconds, as at any launch.
        fn reset_bluetooth(&mut self, why: &str) {
            let app = std::env::current_exe().ok().and_then(|exe| {
                exe.ancestors().nth(3).filter(|p| p.extension().is_some_and(|e| e == "app")).map(|p| p.to_path_buf())
            });
            match app {
                Some(app) => {
                    log!("restarting oneCursor ({why}) so Bluetooth starts fresh; paired devices will reconnect");
                    // Reopen once this copy has quit (the single-instance lock is free by then).
                    let _ = std::process::Command::new("/bin/sh")
                        .arg("-c")
                        .arg("sleep 1.2; /usr/bin/open \"$0\"")
                        .arg(&app)
                        .spawn();
                    self.begin_shutdown("restart for a fresh Bluetooth session");
                }
                None => log!("can't restart ({why}): not running from an app bundle"),
            }
        }

        fn update_link_for(&mut self, peer: &str) {
            if self.mode != Mode::App {
                let r = self.periph.is_ready();
                if r != self.demo_ready {
                    self.demo_ready = r;
                    log!("link {}", if r { "READY" } else { "lost" });
                    if !r {
                        self.scheds.clear();
                        self.demo.clear();
                        self.demo_due = None;
                    } else if self.mode == Mode::Demo {
                        self.demo_due = Some(self.now() + 1500.0);
                        log!("demo starts in 1.5 s (open a text field on the device)");
                        self.reschedule();
                    }
                }
                return;
            }
            let Some(id) = self.settings.by_peer(peer).map(|d| d.id) else { return };
            let r = self.periph.is_ready_for(peer);
            if r == self.ready.contains(&id) {
                return;
            }
            if r {
                self.ready.insert(id);
            } else {
                self.ready.remove(&id);
                if let Some(s) = self.scheds.get_mut(&id) {
                    s.clear();
                }
            }
            log!("{} {}", self.name_of(id), if r { "connected — ready" } else { "disconnected" });
            self.run_engine(|e, now, out| e.set_link(now, id, r, out));
            self.update_icon();
            if r {
                if !Self::is_classic_peer(peer) {
                    // That host finished setting up: phones may be paged again shortly.
                    self.page_hold_until = self.page_hold_until.min(self.now() + 2000.0);
                }
                self.flaps.remove(peer);
                self.out_of_sync.remove(peer);
                if self.ui_adding {
                    // The device being added just arrived: show it.
                    self.ui_adding = false;
                    self.ui_selected = Some(id);
                }
            }
            self.activity.push_front((self.now(), format!("{} {}", self.name_of(id), if r { "connected" } else { "disconnected" })));
            self.activity.truncate(4);
            // Say so on screen (not from inside the Bluetooth callback), and redraw the window.
            runloop::after(0.0, move || {
                with_app(|a| a.announce(id, r));
                refresh_window();
            });
        }

        /// A card at the device's edge of the desktop: it connected (and how to
        /// reach it) or it disconnected.
        fn announce(&mut self, id: TargetId, connected: bool) {
            if self.showcase || self.shutdown_at.is_some() || self.mode != Mode::App {
                return;
            }
            let Some(n) = self.settings.devices.iter().position(|d| d.id == id) else { return };
            let d = &self.settings.devices[n];
            let Some(display) = cursor::displays().first().copied() else { return };
            let side = d.edge.side();
            let mid = (d.span[0] + d.span[1]) / 2.0;
            use oc_engine::Side;
            let at = match side {
                Side::Left => Point::new(display.x, display.y + display.h * mid),
                Side::Right => Point::new(display.x + display.w, display.y + display.h * mid),
                Side::Top => Point::new(display.x + display.w * mid, display.y),
                Side::Bottom => Point::new(display.x + display.w * mid, display.y + display.h),
            };
            let card = device_card(d, n, connected, self.settings.paused, &self.settings.placement_label(d), self.color_of(id));
            if connected && self.settings.feedback.connect_sound {
                feedback::play_sound("Pop");
            }
            if !self.settings.feedback.connect_cards {
                return;
            }
            let secs = if connected { 5.0 } else { 3.5 };
            let Some(mtm) = MainThreadMarker::new() else { return };
            self.cards.entry(id).or_insert_with(|| Notice::new(mtm)).show_card(&card, at, display, side, secs);
        }

        /// Make sure advertising and the services are up, pick up connections macOS
        /// didn't announce, and let waiting phones be tried again straight away.
        fn refresh_connections(&mut self) {
            let (came, went) = self.periph.soft_refresh();
            for p in &came {
                self.adopt(p);
                self.update_link_for(p);
            }
            for p in &went {
                self.forgotten_live.remove(p);
                self.update_link_for(p);
            }
            self.update_icon();
        }

        fn apply(&mut self, cmds: &mut Vec<Command>) {
            for c in cmds.drain(..) {
                match c {
                    Command::EnterRemote { park, via, target } => {
                        self.route = Some(target);
                        self.session = Some((Instant::now(), crate::bench::cpu_seconds(), self.flush_ticks));
                        self.lat_motion.clear();
                        self.lat_key.clear();
                        self.pending_motion_since = None;
                        self.pending_key_since = None;
                        self.cursor.park(park);
                        log!("→ {} ({via:?})", self.name_of(target));
                        self.cross_feedback(true, park, target);
                        self.update_icon();
                    }
                    Command::ExitRemote { restore, reason, target } => {
                        self.cursor.restore(restore);
                        self.route = None;
                        if let Some((t0, cpu0, ticks0)) = self.session.take() {
                            let secs = t0.elapsed().as_secs_f64();
                            if secs > 1.0 {
                                self.last_latency = Some(self.latency_summary());
                                let cpu = crate::bench::cpu_seconds() - cpu0;
                                self.res.controlling = Some(100.0 * cpu / secs);
                                if !self.lat_motion.is_empty() {
                                    let mut v: Vec<f64> = self.lat_motion.iter().copied().collect();
                                    v.sort_by(f64::total_cmp);
                                    self.res.latency_p50 = Some(v[v.len() / 2]);
                                }
                                log!(
                                    "session: {secs:.1} s on device, CPU {:.1}% of one core, flush timer {:.0} wakeups/s, latency {}",
                                    100.0 * cpu / secs,
                                    (self.flush_ticks - ticks0) as f64 / secs,
                                    self.latency_summary()
                                );
                            }
                        }
                        self.stop_typing("left the device", Some(target));
                        log!("← back from {} ({reason:?})", self.name_of(target));
                        self.cross_feedback(false, restore, target);
                        self.update_icon();
                    }
                    Command::Held { target, at } => {
                        let side = self.settings.by_id(target).map(|d| d.edge.side());
                        let first = !self.secure_noticed;
                        self.secure_noticed = true;
                        let (look, haptic) = (self.look_for(Some(target)), self.settings.feedback.haptic);
                        // Not inside the event-tap callback: next run-loop turn.
                        runloop::after(0.0, move || {
                            let Some(side) = side else { return };
                            let display = display_at(at);
                            with_app(|a| a.anim.flash(look, at, display, side));
                            if haptic {
                                feedback::haptic();
                            }
                            if first {
                                let owner = perms::secure_input_owner();
                                let (title, body) = held_message(owner.as_ref());
                                log!("crossing held: {title}");
                                with_app(|a| a.notice.show(&title, &body, at, display, side, 4.0));
                            }
                        });
                    }
                    Command::SwitchRemote { from, to } => {
                        // Straight from one device to the next (chained placement); the Mac
                        // cursor stays parked. Releases for `from` were queued just before.
                        self.stop_typing("moved to another device", Some(from));
                        self.route = Some(to);
                        match self.engine.take_hop_estimate() {
                            Some(((x, y), (w, h))) => log!(
                                "→ {} (from {}; its pointer estimated at {x:.0},{y:.0} of {w:.0}×{h:.0} counts)",
                                self.name_of(to),
                                self.name_of(from)
                            ),
                            None => log!("→ {} (from {})", self.name_of(to), self.name_of(from)),
                        }
                        let f = self.settings.feedback.clone();
                        runloop::after(0.0, move || {
                            if f.sound {
                                feedback::play_sound("Pop");
                            }
                            if f.haptic {
                                feedback::haptic();
                            }
                        });
                        self.update_icon();
                    }
                    Command::TypeClipboard { target } => {
                        // The pasteboard is read on the next run-loop turn, not inside
                        // the event-tap callback.
                        runloop::after(0.0, move || {
                            with_app(|a| a.type_clipboard(target));
                        });
                    }
                    hid => {
                        let target = if self.mode == Mode::App { self.route } else { Some(BROADCAST) };
                        let Some(t) = target else { continue };
                        if matches!(hid, Command::Buttons(b) if b != 0) {
                            log!("click → {}: {hid:?}", self.name_of(t));
                        }
                        if !self.scheds.contains_key(&t) {
                            let s = self.new_sched();
                            self.scheds.insert(t, s);
                        }
                        self.scheds.get_mut(&t).unwrap().push(&hid);
                    }
                }
            }
            self.pump();
            self.reschedule();
        }

        /// Sleep the send timer until the next report is actually due (motion grid slot,
        /// click-hold release, keep-alive, demo step) instead of polling every 2 ms.
        /// Input events and Bluetooth "ready" callbacks pump immediately anyway.
        fn reschedule(&self) {
            let now = self.now();
            let mut due: Option<f64> = None;
            let mut at = |t: f64| due = Some(due.map_or(t, |d: f64| d.min(t)));
            for (&tid, s) in &self.scheds {
                if let Some(&until) = self.classic_busy_until.get(&tid)
                    && until > now
                {
                    at(until);
                    continue;
                }
                let is_classic = tid != BROADCAST
                    && self.settings.by_id(tid).is_some_and(|d| Self::is_classic_peer(&d.peer));
                if self.busy && !is_classic {
                    continue;
                }
                if let Some(t) = s.next_due(now) {
                    at(t);
                }
            }
            if let Some(d) = self.demo_due {
                at(d);
            }
            if let Some((t, _)) = self.demo.front() {
                at(*t);
            }
            if let Some((t, _)) = self.typing.front() {
                at(*t);
            }
            match due {
                Some(t) => flush_fire_in((t - now).max(0.0) / 1000.0),
                None => flush_pause(),
            }
        }

        /// Glow, sound and haptic run on the next run-loop turn, never inside the
        /// event-tap callback: macOS disables a tap whose callback is slow.
        fn cross_feedback(&self, entering: bool, at: Point, target: TargetId) {
            let f = self.settings.feedback.clone();
            let edge = self.settings.by_id(target).map(|d| d.edge.side());
            let speed = self.crossing_speed();
            let look = self.look_for(Some(target));
            runloop::after(0.0, move || {
                if let (true, Some(edge)) = (f.glow, edge) {
                    // Entering a device = leaving this screen (exit variant); returning = full effect.
                    play_crossing(look, at, edge, entering, speed);
                }
                if f.sound {
                    feedback::play_sound(if entering { "Pop" } else { "Tink" });
                }
                if f.haptic {
                    feedback::haptic();
                }
            });
        }

        /// Pointer speed over the last 60 ms in px/s (macOS deltas are in points).
        fn crossing_speed(&self) -> f64 {
            let now = self.now();
            let recent: f64 = self.motion.iter().filter(|(t, _)| now - t <= 60.0).map(|(_, m)| m).sum();
            if recent == 0.0 { 900.0 } else { recent / 60.0 * 1000.0 }
        }

        /// "motion p50/p95 a/b ms (n), keys+clicks p50/p95 c/d ms (m)" for this session.
        fn latency_summary(&self) -> String {
            fn part(name: &str, v: &VecDeque<f64>) -> String {
                if v.is_empty() {
                    return format!("{name} —");
                }
                let mut s: Vec<f64> = v.iter().copied().collect();
                s.sort_by(f64::total_cmp);
                let q = |p: f64| s[((s.len() - 1) as f64 * p).round() as usize];
                format!("{name} p50/p95 {:.0}/{:.0} ms (n={})", q(0.5), q(0.95), s.len())
            }
            format!("{}, {}", part("motion", &self.lat_motion), part("keys+clicks", &self.lat_key))
        }

        /// The crossing look, in the device's own colour when that's chosen.
        fn look_for(&self, target: Option<TargetId>) -> Look {
            let f = &self.settings.feedback;
            Look { style: style_of(f.animation), rgb: self.rgb_for(target), intensity: f.intensity }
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

        /// Light the seam as the pointer nears the edge of a connected device (LOCAL only).
        /// Coalesced: at most one overlay update per run-loop turn, outside the tap callback.
        fn update_proximity(&mut self, pos: Point) {
            let near = if self.settings.feedback.glow && !self.engine.is_remote() && !self.settings.paused {
                let d = display_at(pos);
                self.settings
                    .devices
                    .iter()
                    .filter(|dev| self.engine.is_linked(dev.id) && self.engine.covers(dev.id, pos))
                    .map(|dev| {
                        let side = (dev.edge.side(), dev.id);
                        let dist = match side.0 {
                            oc_engine::Side::Right => d.max_x() - 1.0 - pos.x,
                            oc_engine::Side::Left => pos.x - d.x,
                            oc_engine::Side::Top => pos.y - d.y,
                            oc_engine::Side::Bottom => d.max_y() - 1.0 - pos.y,
                        };
                        (dist.max(0.0), side)
                    })
                    .filter(|(dist, _)| *dist < PROXIMITY_PX)
                    .min_by(|a, b| a.0.total_cmp(&b.0))
                    .map(|(dist, side)| (pos, d, side, 1.0 - dist / PROXIMITY_PX))
            } else {
                None
            };
            let rgb = self.rgb_for(near.map(|n| n.2 .1));
            let near = near.map(|(p, d, (side, _), k)| (p, d, side, k));
            if near.is_none() && !self.prox_on {
                return;
            }
            self.prox_on = near.is_some();
            let first = self.prox_pending.replace(near).is_none() && !self.prox_scheduled;
            if first {
                self.prox_scheduled = true;
                runloop::after(0.0, move || {
                    if let Some(Some(near)) = with_app(|a| {
                        a.prox_scheduled = false;
                        a.prox_pending.take()
                    }) {
                        with_app(|a| a.anim.proximity(near, rgb));
                    }
                });
            }
        }

        fn note_motion(&mut self, magnitude: f64) {
            let now = self.now();
            self.motion.push_back((now, magnitude));
            while self.motion.front().is_some_and(|(t, _)| now - t > 120.0) {
                self.motion.pop_front();
            }
        }

        /// Play the chosen style at the right edge of the screen under the pointer:
        /// leaving, then returning.
        fn preview_animation(&self) {
            let look = self.look_for(self.settings.devices.first().map(|d| d.id));
            let pos = cursor::cursor_position();
            let d = display_at(pos);
            let at = Point::new(d.max_x() - 1.0, d.y + d.h / 2.0);
            // Deferred: this runs inside a menu action that holds the app borrow.
            // Full arrival effect first, then the subtler exit variant.
            runloop::after(0.0, move || play_crossing(look, at, oc_engine::Side::Right, false, 1100.0));
            runloop::after(1.15, move || play_crossing(look, at, oc_engine::Side::Right, true, 1100.0));
        }

        fn pump(&mut self) {
            let now = self.now();
            self.classic_busy_until.retain(|_, until| *until > now);
            for (&tid, sched) in self.scheds.iter_mut() {
                let peer = if tid == BROADCAST { None } else { self.settings.by_id(tid).map(|d| d.peer.clone()) };
                if tid != BROADCAST && peer.is_none() {
                    sched.clear();
                    continue;
                }
                let is_classic = peer.as_deref().is_some_and(Self::is_classic_peer);
                let busy_until = self.classic_busy_until.get(&tid).copied();
                if should_skip_pump_target(is_classic, self.busy, busy_until, now) {
                    continue;
                }
                while let Some(r) = sched.poll(now) {
                    match self.periph.send(&r, peer.as_deref()) {
                        SendResult::Sent => {
                            self.stats.sent += 1;
                            // Latency: from the oldest unsent input of that kind to this send.
                            let (motion, key) = match r {
                                Report::Mouse(_) | Report::Absolute(_) => (self.pending_motion_since.take(), self.pending_key_since.take()),
                                Report::Keyboard(_) | Report::Consumer(_) => (None, self.pending_key_since.take()),
                            };
                            for (since, buf) in [(motion, &mut self.lat_motion), (key, &mut self.lat_key)] {
                                // > 1 s means the input produced no report (e.g. a no-op key);
                                // that is not latency, so drop it.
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
                            if is_classic {
                                self.classic_busy_until.insert(tid, now + CLASSIC_BUSY_RETRY_MS);
                                break;
                            } else {
                                self.busy = true;
                                break;
                            }
                        }
                        SendResult::NotSubscribed => self.stats.dropped += 1,
                    }
                }
            }
        }

        fn on_flush_tick(&mut self) {
            self.flush_ticks += 1;
            let now = self.now();
            if let Some(due) = self.demo_due
                && now >= due && self.demo.is_empty() {
                    let mouse = self.periph.has_mouse() && self.periph.is_subscribed("mouse_input");
                    self.demo = demo_script(now, mouse, &self.demo_text);
                    self.demo_due = if self.demo_repeat_ms > 0.0 { Some(now + self.demo_repeat_ms) } else { None };
                    log!("demo: pointer square + typing {:?}", self.demo_text);
                }
            while self.demo.front().is_some_and(|(t, _)| *t <= now) {
                let (_, c) = self.demo.pop_front().unwrap();
                self.apply(&mut vec![c]);
            }
            let mut finished = false;
            while self.typing.front().is_some_and(|(t, _)| *t <= now) {
                let (_, c) = self.typing.pop_front().unwrap();
                finished = self.typing.is_empty();
                self.apply(&mut vec![c]);
            }
            if finished {
                log!("clipboard: typed");
            }
            self.pump();
            self.reschedule();
        }

        /// Type this Mac's clipboard text on `target` as keystrokes (Ctrl+Option+V
        /// while controlling it). The text itself is never logged.
        fn type_clipboard(&mut self, target: TargetId) {
            if self.route != Some(target) {
                return;
            }
            let sound = self.settings.feedback.sound;
            let Some(text) = oc_macos::clipboard::text() else {
                log!("clipboard: no text on this Mac's clipboard to type on {}", self.name_of(target));
                if sound {
                    feedback::play_sound("Funk");
                }
                return;
            };
            let (script, typed, skipped) = typing_script(self.now() + 30.0, &text);
            if typed == 0 {
                log!("clipboard: nothing typeable ({skipped} character(s) have no key on a US keyboard)");
                if sound {
                    feedback::play_sound("Funk");
                }
                return;
            }
            let left_out = if skipped > 0 { format!(", {skipped} left out (no key for them, or past {TYPE_MAX_CHARS})") } else { String::new() };
            log!("clipboard: typing {typed} character(s) on {}{left_out}; any key stops it", self.name_of(target));
            self.typing = script;
            self.reschedule();
        }

        /// Stop typing the clipboard, leaving no key held on the device.
        fn stop_typing(&mut self, why: &str, on: Option<TargetId>) {
            if self.typing.is_empty() {
                return;
            }
            let left = self.typing.len() / 2;
            self.typing.clear();
            log!("clipboard: stopped with about {left} character(s) to go ({why})");
            if let Some(t) = on.or(self.route) {
                if !self.scheds.contains_key(&t) {
                    let s = self.new_sched();
                    self.scheds.insert(t, s);
                }
                self.scheds.get_mut(&t).unwrap().push(&Command::Keyboard(KeyboardReport::EMPTY));
            }
        }

        fn on_tap(&mut self, msg: TapMessage) -> bool {
            if self.settings.paused || self.shutdown_at.is_some() {
                return false;
            }
            match msg {
                TapMessage::Gesture { event_type, magnify, touches, info } => {
                    let remote = self.engine.is_remote();
                    if remote {
                        self.stats.gestures_blocked += 1;
                        self.on_remote_gesture(event_type, magnify, touches, info);
                    } else {
                        self.recognizer.update(&[]);
                    }
                    remote
                }
                TapMessage::ReEnabled { by_timeout } => {
                    log!("event tap was disabled by macOS ({}) — re-enabled", if by_timeout { "timeout" } else { "user input" });
                    false
                }
                TapMessage::Input(i) => {
                    if !self.typing.is_empty() && matches!(i, oc_engine::Input::Key { down: true, repeat: false, .. }) {
                        self.stop_typing("a key was pressed", None);
                        self.pump();
                        self.reschedule();
                    }
                    if let oc_engine::Input::Motion { dx, dy, pos } = i {
                        self.note_motion(dx.abs() + dy.abs());
                        self.update_proximity(pos);
                    }
                    self.stats.tap_events += 1;
                    let now = self.now();
                    let mut out = std::mem::take(&mut self.out);
                    let was_remote = self.engine.is_remote();
                    let v = self.engine.handle(now, i, &mut out);
                    if was_remote && self.engine.is_remote() && v == Verdict::Swallow {
                        match i {
                            oc_engine::Input::Motion { .. } | oc_engine::Input::Scroll { .. } => {
                                self.pending_motion_since.get_or_insert(now);
                            }
                            oc_engine::Input::Key { repeat: true, .. } => {}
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
            }
        }

        /// A trackpad gesture while controlling a device. On a computer, a pinch zooms
        /// (Ctrl + wheel, which Windows apps and browsers understand). Other gestures
        /// are logged (rate-limited) so their raw fields can be mapped later.
        fn on_remote_gesture(
            &mut self,
            event_type: u32,
            magnify: Option<f64>,
            touches: Option<Vec<oc_engine::gesture::Touch>>,
            info: oc_macos::tap::GestureInfo,
        ) {
            let Some(t) = self.route else { return };
            let computer = self.settings.by_id(t).is_some_and(|d| d.kind == DeviceKind::Computer);
            if let Some(touches) = touches {
                if touches.len() != self.gesture_fingers {
                    self.gesture_fingers = touches.len();
                    self.zoom_logged = false;
                }
                if !computer {
                    return;
                }
                if let Some(g) = self.recognizer.update(&touches) {
                    self.send_gesture(t, g);
                }
                return;
            }
            if let Some(m) = magnify {
                if !computer {
                    return;
                }
                self.pinch += m;
                let steps = (self.pinch / PINCH_STEP).trunc();
                if steps != 0.0 {
                    self.pinch -= steps * PINCH_STEP;
                    self.apply(&mut vec![Command::Zoom { steps: steps as i32 }]);
                }
                return;
            }
            let _ = (event_type, info);
        }

        /// What a recognised gesture does on a PC (the Windows touchpad defaults).
        fn send_gesture(&mut self, t: TargetId, g: oc_engine::gesture::Gesture) {
            use oc_engine::gesture::{Gesture, Swipe};
            const GUI: u8 = key::LEFT_GUI;
            const CTRL: u8 = key::LEFT_CTRL;
            const ALT: u8 = key::LEFT_ALT;
            const TAB: u8 = key::TAB;
            const D: u8 = 0x07;
            const RIGHT: u8 = 0x4F;
            const LEFT: u8 = 0x50;
            let chord: &[u8] = match g {
                Gesture::Zoom(steps) => {
                    if !self.zoom_logged {
                        self.zoom_logged = true;
                        log!("gesture on {}: pinch → zoom (Ctrl + wheel)", self.name_of(t));
                    }
                    self.apply(&mut vec![Command::Zoom { steps }]);
                    return;
                }
                Gesture::Swipe { dir: Swipe::Up, .. } => &[GUI, TAB],
                Gesture::Swipe { dir: Swipe::Down, .. } => &[GUI, D],
                Gesture::Swipe { fingers: 3, dir: Swipe::Left | Swipe::Right } => &[ALT, TAB],
                Gesture::Swipe { dir: Swipe::Left, .. } => &[CTRL, GUI, RIGHT],
                Gesture::Swipe { dir: Swipe::Right, .. } => &[CTRL, GUI, LEFT],
            };
            log!("gesture on {}: {g:?} → keys {chord:02x?}", self.name_of(t));
            let press = KeyboardReport::from_held(chord.iter().copied());
            self.apply(&mut vec![Command::Keyboard(press), Command::Keyboard(KeyboardReport::EMPTY)]);
        }

        fn reconfigure(&mut self, id: TargetId, f: impl FnOnce(&mut Settings)) {
            if self.engine.active_target() == Some(id) {
                self.run_engine(|e, now, out| e.suspend(now, out));
            }
            f(&mut self.settings);
            self.save();
            self.sync_targets();
        }

        /// A change in the Settings window. Choice controls report the chosen index,
        /// which replaces the tag's value; toggles and buttons reuse the menu actions
        /// unchanged (the window is re-rendered from settings after every change).
        fn on_form(&mut self, t: u32, value: f64) -> Option<Deferred> {
            let (action, id, val) = untag(t);
            let val = match action {
                A_EDGE | A_KIND | A_TV | A_SPEED | A_STYLE | A_ACCENT | A_SIZE | A_SPAN | A_ATTACH => value.round().max(0.0) as usize,
                _ => val,
            };
            self.on_menu(tag(action, id, val))
        }

        /// Sample CPU every 2 s: the sidebar's live figure, and the idle average
        /// (menu bar only: window closed, not on a device).
        fn sample_cpu(&mut self, now: f64) {
            let cpu = crate::bench::cpu_seconds();
            let Some((t0, c0)) = self.res.mark else {
                self.res.mark = Some((now, cpu));
                return;
            };
            if now - t0 < 2000.0 {
                return;
            }
            self.res.mark = Some((now, cpu));
            let pct = 100.0 * (cpu - c0) / ((now - t0) / 1000.0);
            self.res.now = pct;
            let window_open = WINDOW.with(|w| w.try_borrow().ok().is_some_and(|w| w.as_ref().is_some_and(ArrangeWindow::is_visible)));
            // Idle: not on a device, and the window (if open) untouched for this sample.
            if !self.engine.is_remote() && now - self.res.ui_at > 2500.0 {
                self.res.idle = Some(match self.res.idle {
                    Some(v) => 0.8 * v + 0.2 * pct,
                    None => pct,
                });
            }
            if window_open {
                runloop::after(0.0, refresh_meter);
            }
        }

        fn meter(&self) -> arrange::Meter {
            arrange::Meter {
                bluetooth: self.bt_on,
                paused: self.settings.paused,
                connected: self.settings.devices.iter().filter(|d| self.shown_linked(d.id)).count(),
                total: self.settings.devices.len(),
                memory: format!("{:.1} MB", crate::bench::footprint_now_mb()),
                cpu: format!("{:.1}%", self.res.now),
            }
        }

        /// Everything the oneCursor window shows.
        fn window_model(&self) -> Model {
            let active = self.engine.active_target().or_else(|| self.showcase.then(|| self.settings.devices.first().map(|d| d.id)).flatten());
            let parents: BTreeMap<TargetId, Option<TargetId>> = self.settings.targets().iter().map(|t| (t.id, t.parent)).collect();
            let tiles = self
                .settings
                .devices
                .iter()
                .map(|d| Tile {
                    id: d.id,
                    name: d.name.clone(),
                    kind: d.kind.label().to_string(),
                    shape: match d.kind {
                        DeviceKind::Iphone => Shape::Phone,
                        DeviceKind::Android => Shape::AndroidPhone,
                        DeviceKind::Ipad => Shape::Tablet,
                        DeviceKind::AndroidTablet => Shape::AndroidTablet,
                        DeviceKind::AndroidTv => Shape::Screen,
                        DeviceKind::Computer => Shape::Laptop,
                        DeviceKind::Unknown => Shape::Unknown,
                    },
                    symbol: d.symbol.clone(),
                    landscape: d.landscape,
                    edge: d.edge.side(),
                    span: (d.span[0], d.span[1]),
                    parent: parents.get(&d.id).copied().flatten(),
                    chainable: d.leads_on(),
                    connected: self.shown_linked(d.id),
                    active: active == Some(d.id),
                })
                .collect::<Vec<Tile>>();
            // Leave out devices the user hid, and offline ones while those are hidden;
            // a device chained beside one that's left out goes with it.
            let total = tiles.len();
            let mut tiles: Vec<Tile> = tiles
                .into_iter()
                .filter(|t| {
                    let hidden = self.settings.by_id(t.id).is_some_and(|d| d.hidden);
                    !hidden && (self.settings.show_offline || t.connected || t.active)
                })
                .collect();
            loop {
                let kept: BTreeSet<TargetId> = tiles.iter().map(|t| t.id).collect();
                let before = tiles.len();
                tiles.retain(|t| t.parent.is_none_or(|p| kept.contains(&p)));
                if tiles.len() == before {
                    break;
                }
            }
            let hidden = total - tiles.len();
            if std::env::var("ONECURSOR_SHAPES").is_ok() {
                // Development aid: one sample of each frame, drawn only (never saved).
                let sample = |id: u32, name: &str, kind: &str, shape: Shape, edge: oc_engine::Side, span: (f64, f64), landscape: bool| Tile {
                    id,
                    name: name.into(),
                    kind: kind.into(),
                    shape,
                    symbol: None,
                    landscape,
                    edge,
                    span,
                    parent: None,
                    chainable: false,
                    connected: true,
                    active: false,
                };
                use oc_engine::Side::{Bottom, Top};
                tiles.push(sample(901, "Pixel", "Android phone", Shape::AndroidPhone, Top, (0.0, 1.0 / 3.0), false));
                tiles.push(sample(902, "iPad", "iPad", Shape::Tablet, Top, (1.0 / 3.0, 2.0 / 3.0), true));
                tiles.push(sample(903, "Galaxy Tab", "Android tablet", Shape::AndroidTablet, Top, (2.0 / 3.0, 1.0), true));
                tiles.push(sample(904, "TV", "TV", Shape::Screen, Bottom, (0.0, 0.5), false));
                tiles.push(sample(905, "Pixel", "Android phone", Shape::AndroidPhone, Bottom, (0.5, 1.0), true));
            }
            // Nothing chosen: show a device still waiting to be set up, if any.
            let selected = self
                .ui_selected
                .filter(|id| self.settings.by_id(*id).is_some())
                .or_else(|| self.settings.devices.iter().find(|d| d.kind == DeviceKind::Unknown).map(|d| d.id));
            let adding = self.ui_adding && self.ui_selected.is_none();
            Model {
                page: self.ui_page,
                tiles,
                selected: if adding { None } else { selected },
                inspector: if adding { self.add_blocks() } else { self.inspector_blocks(selected) },
                page_blocks: match self.ui_page {
                    Page::Arrange => Vec::new(),
                    Page::Devices => self.devices_blocks(),
                    Page::Feedback => self.feedback_blocks(),
                    Page::Shortcuts => self.shortcuts_blocks(),
                    Page::General => self.general_blocks(),
                },
                header: {
                    let mut h = Vec::new();
                    if self.settings.layouts.is_empty() {
                        h.push(Ctl::Button { title: "Save layout…".into(), tag: tag(A_LAYOUT_NEW, 0, 0), look: BtnLook::Ghost });
                    } else {
                        h.push(Ctl::Seg {
                            items: self.settings.layouts.iter().map(|l| l.name.clone()).collect(),
                            selected: self.settings.layout.as_ref().and_then(|n| self.settings.layouts.iter().position(|l| &l.name == n)).unwrap_or(usize::MAX),
                            tag: tag(A_LAYOUT, 0, 0),
                        });
                        h.push(Ctl::Button { title: "+".into(), tag: tag(A_LAYOUT_NEW, 0, 0), look: BtnLook::Ghost });
                    }
                    h.push(Ctl::Button { title: "Add a device".into(), tag: tag(A_PAIR, 0, 0), look: BtnLook::Normal });
                    h
                },
                hidden,
                animate: std::mem::take(&mut *self.ui_animate.borrow_mut()),
                meter: self.meter(),
            }
        }

        fn is_classic_peer(peer: &str) -> bool {
            peer.starts_with(oc_macos::classic::PREFIX)
        }

        /// The tone a device's status word reads in, everywhere in the window.
        fn tone_for(status: &str, linked: bool) -> Shade {
            if status == "In use" {
                Shade::Live
            } else if linked {
                Shade::Good
            } else if status == "Refused by phone" || status == "Keeps dropping" || status == "Audio only" {
                Shade::Attention
            } else {
                Shade::Quiet
            }
        }

        fn classic_status_label(st: oc_macos::classic::ClassicLinkState) -> (String, bool, bool) {
            use oc_macos::classic::ClassicLinkState as C;
            match st {
                C::Ready => ("Connected".into(), true, false),
                C::Connecting | C::OpeningChannels => ("Connecting…".into(), false, true),
                C::BackingOff { last_error: Some(oc_macos::classic::REMOTE_REJECTED_REASON), .. } => {
                    ("Refused by phone".into(), false, false)
                }
                C::BackingOff { wait_secs, .. } => {
                    let label = if wait_secs >= 60 {
                        format!("Retry in {}m", (wait_secs + 30) / 60)
                    } else {
                        format!("Retry in {wait_secs}s")
                    };
                    (label, false, false)
                }
                C::Idle => ("Offline".into(), false, false),
            }
        }

        /// Visible unlinked Classic phones/tablets worth showing in Devices (connected on Mac or rejected/retrying).
        fn visible_unlinked_classic(&self) -> Vec<oc_macos::classic::ClassicCandidateInfo> {
            let known: BTreeSet<String> = self.settings.devices.iter().map(|d| d.peer.clone()).collect();
            self.periph
                .classic_unlinked(&known)
        }

        /// The Arrange inspector while adding a device: what to do on the device, what
        /// is waiting, and what just connected. A device that connects shows up on the
        /// canvas and takes this panel's place.
        fn add_blocks(&self) -> Vec<Block> {
            let mut v = vec![
                Block::Title {
                    text: "Add a device".into(),
                    sub: if self.bt_on { "Waiting for a device to connect…".into() } else { "Bluetooth is off on this Mac".into() },
                    dot: None,
                },
                Block::Group(vec![Field::new(
                    "Adding",
                    vec![Ctl::Select { items: ADD_KINDS.iter().map(|k| k.to_string()).collect(), selected: self.ui_add_kind, tag: tag(A_ADD_KIND, 0, 0) }],
                )]),
                Block::Steps(self.add_steps()),
                Block::Note(format!("Once paired, the device may list this Mac as “{}”. That's the same connection.", self.mac_name)),
                Block::Buttons(vec![
                    Ctl::Button { title: "Bluetooth Settings".into(), tag: tag(A_OPEN_BT, 0, 0), look: BtnLook::Normal },
                    Ctl::Button { title: "Done".into(), tag: tag(A_ADD_DONE, 0, 0), look: BtnLook::Ghost },
                ]),
            ];
            if !self.activity.is_empty() {
                let now = self.now();
                v.push(Block::Heading("Just now".into()));
                v.extend(self.activity.iter().map(|(t, what)| Block::Note(format!("{what} · {}", ago(now - t)))));
            }
            let waiting: Vec<&Device> = self.settings.devices.iter().filter(|d| !d.hidden && !self.shown_linked(d.id)).collect();
            if !waiting.is_empty() {
                v.push(Block::Heading("Already added, not connected".into()));
                v.push(Block::Group(
                    waiting
                        .iter()
                        .map(|d| {
                            let (status, _, busy) = self.peer_status(d);
                            // Rows are narrow: a short reason here, the full advice when selected.
                            let why = if self.out_of_sync.contains(&d.peer) {
                                "Connects and drops at once; still trying"
                            } else if Self::is_classic_peer(&d.peer) {
                                "Turn on its Bluetooth, then Connect"
                            } else if self.classic_up.contains(&d.id) {
                                "Audio only: on the PC, turn Bluetooth off and on"
                            } else if d.kind == DeviceKind::Computer {
                                "On the PC, turn Bluetooth off and on"
                            } else if self.le_linked.contains(&d.peer) {
                                "In range: tap this Mac in its Bluetooth list"
                            } else {
                                "Out of range, or its Bluetooth is off"
                            };
                            let mut trailing = if busy { Vec::new() } else { vec![Ctl::Status { tone: Self::tone_for(&status, false), text: status }] };
                            if Self::is_classic_peer(&d.peer) {
                                trailing.push(Ctl::Button {
                                    title: if busy { "Connecting…" } else { "Connect" }.into(),
                                    tag: tag(A_CONNECT, d.id, 0),
                                    look: if busy { BtnLook::Ghost } else { BtnLook::Normal },
                                });
                            }
                            Field::new(d.label(), trailing).note(why).dot(self.color_of(d.id)).link(tag(A_SELECT, d.id, 0))
                        })
                        .collect(),
                ));
            }
            let phones = if self.showcase { Vec::new() } else { self.visible_unlinked_classic() };
            if !phones.is_empty() {
                v.push(Block::Heading("Paired with this Mac, not added".into()));
                v.push(Block::Group(
                    phones
                        .iter()
                        .enumerate()
                        .map(|(idx, c)| {
                            let busy = matches!(
                                c.status,
                                oc_macos::classic::ClassicLinkState::Connecting | oc_macos::classic::ClassicLinkState::OpeningChannels
                            );
                            let note = if c.rejected_hid {
                                "Refused: forget this Mac on it, pair again"
                            } else {
                                "Turn on its Bluetooth, then Connect"
                            };
                            let name = if c.name.is_empty() { c.addr.clone() } else { c.name.clone() };
                            Field::new(
                                name,
                                vec![Ctl::Button {
                                    title: if busy { "Connecting…" } else { "Connect" }.into(),
                                    tag: tag(A_CONNECT_CAND, 0, idx),
                                    look: if busy { BtnLook::Ghost } else { BtnLook::Normal },
                                }],
                            )
                            .note(note)
                        })
                        .collect(),
                ));
            }
            v
        }

        /// The steps on the device being added, for the kind chosen in the panel.
        fn add_steps(&self) -> Vec<(String, String)> {
            let mac = &self.mac_name;
            let s = |a: &str, b: String| (a.to_string(), b);
            match self.ui_add_kind {
                // iPhone or iPad
                0 => vec![
                    s("Open Bluetooth", "On the iPhone or iPad: Settings › Bluetooth.".into()),
                    s("Tap oneCursor", "Under Other Devices. Tap Pair when asked.".into()),
                    s("Show the pointer", "Settings › Accessibility › Touch › AssistiveTouch on. Then drag it here to where it sits.".into()),
                ],
                // Android
                1 => vec![
                    s("Open Bluetooth", "Settings › Connected devices › Pair new device. Keep it open until it pairs.".into()),
                    s(&format!("Tap {mac}"), "Android lists this Mac by its own name. Confirm the code on both.".into()),
                    s("Place it", "It appears here by itself. Drag it to where it sits.".into()),
                ],
                // Windows PC
                2 => vec![
                    s("Open Bluetooth", "On the PC: Settings › Bluetooth & devices › Add device › Bluetooth.".into()),
                    s("Choose oneCursor", "Confirm the code on both sides.".into()),
                    s("Place it", "It appears here by itself. Drag it to the side where the PC sits.".into()),
                ],
                // Anything else
                _ => vec![
                    s("Open Bluetooth", "On the device, open the settings that list new Bluetooth devices.".into()),
                    s("Choose oneCursor", format!("Some devices list “{mac}” instead. Accept the code on both sides.")),
                    s("Place it", "It appears here by itself. Drag it to where it sits.".into()),
                ],
            }
        }

        /// What to do about a device that is added but not connected.
        fn offline_hint(&self, d: &Device) -> String {
            if self.out_of_sync.contains(&d.peer) {
                "It reaches this Mac and drops within a second, over and over. oneCursor keeps accepting it; it shows as connected as soon as a link holds.".into()
            } else if Self::is_classic_peer(&d.peer) {
                "Turn on Bluetooth on the device, then click Connect.".into()
            } else if self.classic_up.contains(&d.id) {
                "The PC is connected for audio only, not as a keyboard and mouse. On the PC, turn Bluetooth off and on again (Settings › Bluetooth & devices). If this Mac shows a pairing code, accept it; the keyboard and mouse are back within about three minutes.".to_string()
            } else if d.kind == DeviceKind::Computer {
                // A PC reconnects from its side; the Mac can't call it back over Bluetooth LE.
                // Verified 2026-12-15: Bluetooth off/on on the PC brings it back (Connect only opens audio).
                "Reconnect from the PC: turn its Bluetooth off and on (Settings › Bluetooth & devices). If this Mac shows a pairing code, accept it; the keyboard and mouse are back within about three minutes. Clicking Connect on the PC opens only an audio link.".to_string()
            } else if self.le_linked.contains(&d.peer) {
                format!(
                    "It is in range but isn't using this Mac's keyboard and mouse. On the device, open Bluetooth settings and tap “{}”.",
                    self.mac_name
                )
            } else {
                format!(
                    "Turn on Bluetooth on the device and bring it near; it reconnects by itself. If it doesn't, tap “{}” in its Bluetooth settings.",
                    self.mac_name
                )
            }
        }

        /// Human-readable status, whether connected, and whether Classic is actively connecting.
        fn peer_status(&self, d: &Device) -> (String, bool, bool) {
            if self.engine.active_target() == Some(d.id) {
                return ("In use".into(), true, false);
            }
            if self.shown_linked(d.id) {
                if !Self::is_classic_peer(&d.peer) && self.periph.is_suspended(&d.peer) {
                    return ("Asleep".into(), true, false);
                }
                return ("Connected".into(), true, false);
            }
            if Self::is_classic_peer(&d.peer) {
                return Self::classic_status_label(self.periph.classic_status(&d.peer));
            }
            if self.out_of_sync.contains(&d.peer) {
                return ("Keeps dropping".into(), false, false);
            }
            if self.le_linked.contains(&d.peer) {
                // In range and linked to this Mac, but not using its keyboard and mouse.
                return ("Nearby".into(), false, false);
            }
            if self.classic_up.contains(&d.id) {
                // The PC reconnected "oneCursor" from its side and got only the audio link.
                return ("Audio only".into(), false, false);
            }
            ("Offline".into(), false, false)
        }

        fn open_bluetooth_settings() {
            let _ = std::process::Command::new("open")
                .arg("x-apple.systempreferences:com.apple.BluetoothSettings")
                .spawn();
        }

        fn on_window(&mut self, e: arrange::Event) -> Option<Deferred> {
            self.res.ui_at = self.now();
            match e {
                arrange::Event::Select(id) => {
                    if id != self.ui_new {
                        self.ui_new = None;
                    }
                    self.ui_selected = id;
                    if id.is_some() {
                        self.ui_adding = false;
                    }
                }
                arrange::Event::Page(p) => self.ui_page = p,
                arrange::Event::Place { id, parent, edge, span } => {
                    let edge = EDGES.into_iter().find(|e| e.side() == edge).unwrap_or(Edge::Right);
                    let mut ok = false;
                    self.reconfigure(id, |s| ok = s.place(id, parent, edge, [span.0, span.1]));
                    let what = self.settings.by_id(id).map(|d| self.settings.placement_label(d)).unwrap_or_default();
                    log!("arrange: {} → {}{}", self.name_of(id), what, if ok { "" } else { " (that spot is not allowed)" });
                    self.update_icon();
                }
                arrange::Event::Form(t, v) => {
                    let (action, id, val) = untag(t);
                    match action {
                        A_SELECT => {
                            self.ui_selected = Some(id);
                            self.ui_adding = false;
                        }
                        A_ARRANGE_DEV => {
                            self.ui_selected = Some(id);
                            self.ui_page = Page::Arrange;
                        }
                        A_SHOWWIN => {
                            self.settings.show_window = !self.settings.show_window;
                            self.save();
                        }
                        A_PRIVACY => {
                            let pane = ["Privacy_Bluetooth", "Privacy_Accessibility", "Privacy_ListenEvent"][val.min(2)];
                            let url = format!("x-apple.systempreferences:com.apple.preference.security?{pane}");
                            let _ = std::process::Command::new("open").arg(url).spawn();
                        }
                        A_FORGET => {
                            self.ui_selected = None;
                            return self.on_form(t, v);
                        }
                        A_RESET_BT => self.reset_bluetooth("asked from the window"),
                        A_REFRESH_BT => {
                            log!("refreshing Bluetooth state and resyncing connections (non-destructive)");
                            self.refresh_connections();
                            if self.bt_on {
                                let known = self.settings.devices.iter().map(|d| d.peer.clone()).collect();
                                self.periph.classic_tick(known, true);
                            }
                            self.update_icon();
                        }
                        A_OPEN_BT => Self::open_bluetooth_settings(),
                        A_CONNECT => {
                            if let Some(d) = self.settings.by_id(id) {
                                let peer = d.peer.clone();
                                if Self::is_classic_peer(&peer) {
                                    self.periph.classic_connect(&peer);
                                } else {
                                    self.periph.ensure_advertising();
                                    let _ = self.periph.resync();
                                    Self::open_bluetooth_settings();
                                }
                                self.update_icon();
                            }
                        }
                        A_CONNECT_CAND => {
                            let cands = self.visible_unlinked_classic();
                            if let Some(c) = cands.get(val) {
                                let peer = format!("{}{}", oc_macos::classic::PREFIX, c.addr);
                                self.periph.classic_connect(&peer);
                                self.update_icon();
                            }
                        }
                        A_DISCONNECT => {
                            if let Some(d) = self.settings.by_id(id) {
                                let peer = d.peer.clone();
                                if Self::is_classic_peer(&peer) {
                                    self.periph.classic_disconnect(&peer);
                                    self.update_link_for(&peer);
                                }
                            }
                        }
                        A_SHOW_OFFLINE => {
                            self.settings.show_offline = !self.settings.show_offline;
                            log!("arrange: offline devices {}", if self.settings.show_offline { "shown" } else { "hidden" });
                            self.save();
                        }
                        A_SHOW_DEV => {
                            if let Some(d) = self.settings.by_id_mut(id) {
                                d.hidden = !d.hidden;
                            }
                            self.save();
                        }
                        A_SYMBOL_PICK => {
                            // 0: initials (no symbol). Clicking the symbol a device already has takes it off.
                            // The chip clicked comes as the value (the tag only names the device).
                            let i = v.max(0.0) as usize;
                            let pick = if i == 0 { "" } else { SYMBOL_PICKS[(i - 1).min(SYMBOL_PICKS.len() - 1)] };
                            let same = self.settings.by_id(id).is_some_and(|d| d.symbol.as_deref() == Some(pick));
                            self.settings.rename(id, "", if same { "" } else { pick });
                            self.save();
                        }
                        A_EMOJI => return Some(Deferred::Emoji(id)),
                        A_PAIR => {
                            // Everything about adding a device stays on Arrange, where it will appear.
                            self.ui_page = Page::Arrange;
                            self.ui_selected = None;
                            self.ui_adding = true;
                            log!("add a device: waiting for one to connect");
                            self.refresh_connections();
                        }
                        A_ADD_DONE => self.ui_adding = false,
                        A_DEV_COLOUR => {
                            self.settings.feedback.device_colour = !self.settings.feedback.device_colour;
                            self.save();
                            self.preview_animation();
                        }
                        A_CONNECT_CARDS => {
                            self.settings.feedback.connect_cards = !self.settings.feedback.connect_cards;
                            self.save();
                        }
                        A_CONNECT_SOUND => {
                            self.settings.feedback.connect_sound = !self.settings.feedback.connect_sound;
                            self.save();
                        }
                        A_CARD_PREVIEW => {
                            // Show the card of a connected device (or the first one) as it would appear.
                            let pick = self.settings.devices.iter().find(|d| self.shown_linked(d.id)).or(self.settings.devices.first()).map(|d| d.id);
                            if let Some(id) = pick {
                                let was = self.settings.feedback.connect_cards;
                                self.settings.feedback.connect_cards = true;
                                self.announce(id, self.shown_linked(id));
                                self.settings.feedback.connect_cards = was;
                            }
                        }
                        A_LAYOUT => {
                            let i = v.max(0.0) as usize;
                            if let Some(name) = self.settings.layouts.get(i).map(|l| l.name.clone()) {
                                if self.engine.is_remote() {
                                    self.run_engine(|e, now, out| e.suspend(now, out));
                                }
                                if self.settings.use_layout(&name) {
                                    log!("layout: {name}");
                                    *self.ui_animate.borrow_mut() = true;
                                    self.save();
                                    self.sync_targets();
                                    self.update_icon();
                                }
                            }
                        }
                        A_LAYOUT_NEW => return Some(Deferred::NewLayout),
                        A_LAYOUT_USE => return self.on_window(arrange::Event::Form(tag(A_LAYOUT, 0, 0), val as f64)),
                        A_LAYOUT_RENAME => {
                            if let Some(name) = self.settings.layouts.get(val).map(|l| l.name.clone()) {
                                return Some(Deferred::RenameLayout(name));
                            }
                        }
                        A_LAYOUT_DELETE => {
                            if let Some(name) = self.settings.layouts.get(val).map(|l| l.name.clone()) {
                                self.settings.delete_layout(&name);
                                log!("layout deleted: {name}");
                                self.save();
                            }
                        }
                        A_ADD_KIND => self.ui_add_kind = (v.max(0.0) as usize).min(ADD_KINDS.len() - 1),
                        _ => return self.on_form(t, v),
                    }
                }
                arrange::Event::Text(t, text) => {
                    // Typed in the inspector: applied as it's typed, saved each time.
                    let (action, id, _) = untag(t);
                    let symbol = self.settings.by_id(id).and_then(|d| d.symbol.clone()).unwrap_or_default();
                    match action {
                        A_NAME => self.settings.rename(id, &text, &symbol),
                        A_SYMBOL => self.settings.rename(id, "", &last_symbol(&text)),
                        _ => return None,
                    }
                    self.save();
                }
                arrange::Event::Closed => {}
            }
            None
        }

        fn color_of(&self, id: TargetId) -> u32 {
            arrange::device_color(self.settings.devices.iter().position(|d| d.id == id).unwrap_or(0))
        }

        /// The Arrange inspector: the selected device, or this Mac.
        fn inspector_blocks(&self, selected: Option<TargetId>) -> Vec<Block> {
            let Some((n, d)) = selected.and_then(|id| self.settings.devices.iter().enumerate().find(|(_, d)| d.id == id)) else {
                let displays = cursor::displays().len();
                let count = self.settings.devices.len();
                let hidden_manual = self.settings.devices.iter().filter(|d| d.hidden).count();
                let hidden_offline = if self.settings.show_offline {
                    0
                } else {
                    self.settings.devices.iter().filter(|d| !d.hidden && !self.shown_linked(d.id)).count()
                };
                let linked = self.settings.devices.iter().filter(|d| self.shown_linked(d.id)).count();
                let mut v = vec![Block::Title {
                    text: "Your desk".into(),
                    sub: if count == 0 {
                        format!("{displays} display{} · no devices yet", if displays == 1 { "" } else { "s" })
                    } else {
                        format!("{linked} of {count} connected · {displays} display{}", if displays == 1 { "" } else { "s" })
                    },
                    dot: None,
                }];
                if hidden_manual > 0 || hidden_offline > 0 {
                    let msg = match (hidden_manual, hidden_offline) {
                        (m, o) if m > 0 && o > 0 => format!("{m} hidden and {o} offline not shown. Show them from Devices, or with Show offline in General."),
                        (1, _) => "1 device is hidden from Arrange. Show it again from Devices.".to_string(),
                        (m, _) if m > 0 => format!("{m} devices are hidden from Arrange. Show them again from Devices."),
                        (_, 1) => "1 offline device is not shown. Turn on Show offline in General to see it.".to_string(),
                        (_, o) => format!("{o} offline devices are not shown. Turn on Show offline in General to see them."),
                    };
                    v.push(Block::Note(msg));
                }
                if count > 0 {
                    v.push(Block::Heading("Devices".into()));
                    v.push(Block::Group(
                        self.settings
                            .devices
                            .iter()
                            .map(|d| {
                                let (status, linked, _) = self.peer_status(d);
                                let where_ = if d.hidden { "Hidden from Arrange".to_string() } else { self.settings.placement_label(d) };
                                Field::new(d.label(), vec![Ctl::Status { tone: Self::tone_for(&status, linked), text: status }])
                                    .note(where_)
                                    .dot(self.color_of(d.id))
                                    .link(tag(A_SELECT, d.id, 0))
                            })
                            .collect(),
                    ));
                    v.push(Block::Heading("Layouts".into()));
                    if self.settings.layouts.is_empty() {
                        v.push(Block::Note(
                            "Save this desk as a layout, then arrange another for elsewhere. Switching puts every device back where it sat.".into(),
                        ));
                    } else {
                        v.push(Block::Group(
                            self.settings
                                .layouts
                                .iter()
                                .enumerate()
                                .map(|(i, l)| {
                                    let current = self.settings.layout.as_deref() == Some(&l.name);
                                    let trailing = if current { vec![Ctl::Status { text: "In use".into(), tone: Shade::Live }] } else { Vec::new() };
                                    let n = l.places.iter().filter(|p| !p.hidden).count();
                                    let f = Field::new(l.name.clone(), trailing).note(format!("{n} device{}", if n == 1 { "" } else { "s" }));
                                    // Click a layout to switch to it.
                                    if current { f } else { f.link(tag(A_LAYOUT_USE, 0, i)) }
                                })
                                .collect(),
                        ));
                    }
                    let mut btns = vec![Ctl::Button { title: "Save as new…".into(), tag: tag(A_LAYOUT_NEW, 0, 0), look: BtnLook::Normal }];
                    if let Some(i) = self.settings.layout.as_ref().and_then(|n| self.settings.layouts.iter().position(|l| &l.name == n)) {
                        btns.push(Ctl::Button { title: "Rename…".into(), tag: tag(A_LAYOUT_RENAME, 0, i), look: BtnLook::Ghost });
                        btns.push(Ctl::Button { title: "Delete".into(), tag: tag(A_LAYOUT_DELETE, 0, i), look: BtnLook::Danger });
                    }
                    v.push(Block::Buttons(btns));
                    v.push(Block::Heading("Tips".into()));
                    v.push(Block::Note("Push the pointer through a device's coloured line to move onto it; push back to return.".into()));
                    v.push(Block::Note("Drop a device on another's spot to share that edge, or beside another device to chain them.".into()));
                } else {
                    v.push(Block::Note("Add your first device and it appears here as soon as it connects.".into()));
                    v.push(Block::Buttons(vec![Ctl::Button { title: "Add a device".into(), tag: tag(A_PAIR, 0, 0), look: BtnLook::Primary }]));
                }
                return v;
            };
            let (status_label, linked, classic_busy) = self.peer_status(d);
            let state = status_label.to_lowercase();
            let shortcut = if n < 9 { format!(" · ⌃⌥{}", n + 1) } else { String::new() };
            let candidates = self.settings.attach_candidates(d.id);
            let mut beside = vec!["This Mac".to_string()];
            beside.extend(candidates.iter().filter_map(|c| self.settings.by_id(*c)).map(|p| p.name.clone()));
            let unknown = d.kind == DeviceKind::Unknown;
            let kind_select = Ctl::Select {
                items: DeviceKind::ALL.iter().map(|k| k.label().to_string()).collect(),
                // Not set yet: the selector reads "Choose…".
                selected: DeviceKind::ALL.iter().position(|k| *k == d.kind).unwrap_or(usize::MAX),
                tag: tag(A_KIND, d.id, 0),
            };
            let mut input = Vec::new();
            // A new device chooses its type at the top instead.
            if !unknown {
                input.push(Field::new("Type", vec![kind_select]));
            }
            input.extend([
                Field::new(
                    "Speed",
                    vec![Ctl::Select {
                        items: SPEEDS.iter().map(|s| format!("{s}×")).collect(),
                        selected: SPEEDS.iter().position(|s| (d.speed - s).abs() < 1e-6).unwrap_or(2),
                        tag: tag(A_SPEED, d.id, 0),
                    }],
                ),
                Field::new("Reverse scroll", vec![Ctl::Switch { on: d.invert_scroll, tag: tag(A_SCROLL, d.id, 0), locked: false }]),
            ]);
            if d.is_ios() || d.kind == DeviceKind::AndroidTablet {
                input.push(Field::new("Landscape", vec![Ctl::Switch { on: d.landscape, tag: tag(A_LANDSCAPE, d.id, 0), locked: false }]));
            }
            if d.kind == DeviceKind::AndroidTv {
                input.push(Field::new(
                    "Control",
                    vec![Ctl::Seg {
                        items: vec!["Pointer".into(), "D-pad".into()],
                        selected: usize::from(d.tv_control == TvControl::Dpad),
                        tag: tag(A_TV, d.id, 0),
                    }],
                ));
            }
            let mut v = Vec::new();
            if unknown {
                v.push(Block::Title { text: "New device".into(), sub: format!("{state}{shortcut}"), dot: Some(self.color_of(d.id)) });
                v.push(Block::Note(
                    "Bluetooth doesn't say what it is. Choose its type, then drag it to the edge of your screen it really sits beside.".into(),
                ));
                v.push(Block::Group(vec![Field::new(
                    "This is",
                    vec![Ctl::Select {
                        items: DeviceKind::ALL.iter().map(|k| k.label().to_string()).collect(),
                        selected: usize::MAX,
                        tag: tag(A_KIND, d.id, 0),
                    }],
                )]));
            } else {
                v.push(Block::Title { text: d.label(), sub: format!("{} · {state}{shortcut}", d.kind.label()), dot: Some(self.color_of(d.id)) });
            }
            if self.ui_new == Some(d.id) {
                v.push(Block::Group(vec![Field::new("Added just now", vec![Ctl::Status { text: status_label.clone(), tone: Self::tone_for(&status_label, linked) }])
                    .note("Name it, then drag it to where it really sits")]));
            }
            // How it appears: the user's own name and symbol, and whether it's on the canvas.
            let shown_note = if d.hidden {
                "Hidden from this view. It still works as usual"
            } else if !self.settings.show_offline && !linked {
                "Offline devices are hidden; Show offline is in General"
            } else {
                "Turn off to keep the view tidy"
            };
            // Name and symbol in one place, with the badge they make; changes apply as you type.
            v.push(Block::Identity {
                name: d.name.clone(),
                symbol: d.symbol.clone(),
                color: self.color_of(d.id),
                picks: SYMBOL_PICKS.iter().map(|e| e.to_string()).collect(),
                name_tag: tag(A_NAME, d.id, 0),
                symbol_tag: tag(A_SYMBOL, d.id, 0),
                pick_tag: tag(A_SYMBOL_PICK, d.id, 0),
                more_tag: tag(A_EMOJI, d.id, 0),
            });
            v.push(Block::Group(vec![
                Field::new("Show in Arrange", vec![Ctl::Switch { on: !d.hidden, tag: tag(A_SHOW_DEV, d.id, 0), locked: false }]).note(shown_note),
            ]));
            let tip = match d.kind {
                DeviceKind::Iphone => Some("The pointer shows on iPhone only with Settings › Accessibility › Touch › AssistiveTouch turned on."),
                DeviceKind::AndroidTv => Some("Right-click is Back, middle-click is Home. If the TV shows no pointer, choose D-pad above."),
                _ => None,
            };
            v.extend([
                Block::Heading("Placement".into()),
                Block::Group(vec![
                    Field::new(
                        "Beside",
                        vec![Ctl::Select {
                            items: beside,
                            selected: d.parent.and_then(|p| candidates.iter().position(|c| *c == p)).map_or(0, |i| i + 1),
                            tag: tag(A_ATTACH, d.id, 0),
                        }],
                    ),
                    Field::new(
                        "Edge",
                        vec![Ctl::Seg {
                            items: EDGES.iter().map(|e| e.label().to_string()).collect(),
                            selected: EDGES.iter().position(|e| *e == d.edge).unwrap_or(0),
                            tag: tag(A_EDGE, d.id, 0),
                        }],
                    ),
                    Field::new(
                        "Covers",
                        vec![Ctl::Select {
                            items: SPANS.iter().map(|s| d.edge.span_label(*s)).collect(),
                            selected: SPANS.iter().position(|s| *s == d.span).unwrap_or(0),
                            tag: tag(A_SPAN, d.id, 0),
                        }],
                    ),
                ]),
                Block::Heading("Input".into()),
                Block::Group(input),
            ]);
            if let Some(t) = tip {
                v.push(Block::Note(t.into()));
            }
            if self.settings.paused {
                v.push(Block::Note("Capturing is paused — resume oneCursor to control connected devices.".into()));
                v.push(Block::Buttons(vec![
                    Ctl::Button { title: "Resume".into(), tag: tag(A_PAUSE, 0, 0), look: BtnLook::Normal },
                    Ctl::Button { title: "Forget…".into(), tag: tag(A_FORGET, d.id, 0), look: BtnLook::Danger },
                ]));
            } else if linked {
                let mut btns = vec![Ctl::Button { title: "Control now".into(), tag: tag(A_CONTROL, d.id, 0), look: BtnLook::Normal }];
                if Self::is_classic_peer(&d.peer) {
                    btns.push(Ctl::Button { title: "Disconnect".into(), tag: tag(A_DISCONNECT, d.id, 0), look: BtnLook::Ghost });
                }
                btns.push(Ctl::Button { title: "Forget…".into(), tag: tag(A_FORGET, d.id, 0), look: BtnLook::Danger });
                v.push(Block::Buttons(btns));
            } else if Self::is_classic_peer(&d.peer) {
                let label = if classic_busy { "Connecting…" } else { "Connect" };
                v.push(Block::Note("Turn on Bluetooth on the device, then click Connect.".into()));
                v.push(Block::Buttons(vec![
                    Ctl::Button { title: label.into(), tag: tag(A_CONNECT, d.id, 0), look: BtnLook::Normal },
                    Ctl::Button { title: "Forget…".into(), tag: tag(A_FORGET, d.id, 0), look: BtnLook::Danger },
                ]));
            } else {
                v.push(Block::Note(self.offline_hint(d)));
                v.push(Block::Buttons(vec![
                    Ctl::Button { title: "Bluetooth Settings".into(), tag: tag(A_OPEN_BT, 0, 0), look: BtnLook::Normal },
                    Ctl::Button { title: "Forget…".into(), tag: tag(A_FORGET, d.id, 0), look: BtnLook::Danger },
                ]));
            }
            v
        }

        fn devices_blocks(&self) -> Vec<Block> {
            let bt_allowed = HidPeripheral::authorization() == "allowed";
            let ble_adv = self.showcase || self.periph.is_advertising();
            let classic_ok = self.showcase || self.periph.classic_published();
            let bt_note = if !bt_allowed {
                "Bluetooth permission is required in System Settings › Privacy & Security › Bluetooth.".to_string()
            } else if !self.bt_on && !self.showcase {
                "Bluetooth is turned off on this Mac.".to_string()
            } else if !ble_adv {
                "Getting ready…".to_string()
            } else {
                format!(
                    "Devices find it as “oneCursor”{}.",
                    if classic_ok { ", Android phones as this Mac" } else { "" }
                )
            };
            let mut bt_trailing = vec![Ctl::Status {
                text: if bt_allowed && (self.bt_on || self.showcase) { "Ready".into() } else { "Unavailable".into() },
                tone: if bt_allowed && (self.bt_on || self.showcase) { Shade::Good } else { Shade::Attention },
            }];
            if !bt_allowed {
                bt_trailing.push(Ctl::Button { title: "Open Privacy".into(), tag: tag(A_PRIVACY, 0, 0), look: BtnLook::Normal });
            } else {
                bt_trailing.push(Ctl::Button { title: "Refresh".into(), tag: tag(A_REFRESH_BT, 0, 0), look: BtnLook::Ghost });
                bt_trailing.push(Ctl::Button { title: "Bluetooth Settings".into(), tag: tag(A_OPEN_BT, 0, 0), look: BtnLook::Normal });
            }

            let mut v = vec![
                Block::Heading("This Mac".into()),
                Block::Group(vec![Field::new("Bluetooth", bt_trailing).note(bt_note)]),
                Block::Heading("Devices".into()),
            ];
            if self.settings.devices.is_empty() {
                v.push(Block::Note("Nothing paired yet. Follow the three steps below on the device you want to control.".into()));
            } else {
                v.push(Block::Group(
                    self.settings
                        .devices
                        .iter()
                        .enumerate()
                        .map(|(n, d)| {
                            let (status_text, linked, classic_busy) = self.peer_status(d);
                            let mut trailing = vec![Ctl::Status { tone: Self::tone_for(&status_text, linked), text: status_text }];
                            if Self::is_classic_peer(&d.peer) && !linked {
                                trailing.push(Ctl::Button {
                                    title: if classic_busy { "Connecting…" } else { "Connect" }.into(),
                                    tag: tag(A_CONNECT, d.id, 0),
                                    look: if classic_busy { BtnLook::Ghost } else { BtnLook::Normal },
                                });
                            }
                            if d.hidden {
                                trailing.push(Ctl::Button { title: "Show".into(), tag: tag(A_SHOW_DEV, d.id, 0), look: BtnLook::Ghost });
                            }
                            if n < 9 && linked {
                                trailing.push(Ctl::Keys(vec!["⌃".into(), "⌥".into(), format!("{}", n + 1)]));
                            }
                            let hidden = if d.hidden { " · hidden from Arrange" } else { "" };
                            Field::new(d.label(), trailing)
                                .note(format!("{} · {}{hidden}", d.kind.label(), self.settings.placement_label(d)))
                                .dot(self.color_of(d.id))
                                .link(tag(A_ARRANGE_DEV, d.id, 0))
                        })
                        .collect(),
                ));
            }
            v.push(Block::Note(
                "Open a device to rename or forget it. To remove one for good, also forget this Mac in its Bluetooth settings, or it comes back when it reconnects.".into(),
            ));
            let unlinked = if self.showcase { Vec::new() } else { self.visible_unlinked_classic() };
            if !unlinked.is_empty() {
                v.push(Block::Heading("Paired with this Mac, not added".into()));
                v.push(Block::Group(
                    unlinked
                        .iter()
                        .enumerate()
                        .map(|(idx, c)| {
                            let kind_label = match c.kind {
                                oc_macos::classic::ClassicKind::Phone => "Android phone",
                                oc_macos::classic::ClassicKind::Tablet => "Android tablet",
                                oc_macos::classic::ClassicKind::Computer => "Computer",
                            };
                            let (badge, busy) = if c.rejected_hid {
                                ("Refused by phone".to_string(), false)
                            } else {
                                match c.status {
                                    oc_macos::classic::ClassicLinkState::Connecting
                                    | oc_macos::classic::ClassicLinkState::OpeningChannels => {
                                        ("Connecting…".to_string(), true)
                                    }
                                    oc_macos::classic::ClassicLinkState::BackingOff { wait_secs, .. } => {
                                        (format!("Retry in {wait_secs}s"), false)
                                    }
                                    oc_macos::classic::ClassicLinkState::Ready => ("Connected".to_string(), false),
                                    oc_macos::classic::ClassicLinkState::Idle => {
                                        (if c.acl_connected { "Nearby" } else { "Paired" }.to_string(), false)
                                    }
                                }
                            };
                            let note = if c.rejected_hid {
                                format!(
                                    "{kind_label} · The phone refused the keyboard and mouse connection (code {}). On the phone, open Bluetooth, tap the gear next to this Mac and turn on \"Input device\". If there is no such switch, forget this Mac on the phone and pair again while oneCursor is running.",
                                    c.last_error.unwrap_or(oc_macos::classic::REMOTE_REJECTED_REASON)
                                )
                            } else if c.acl_connected {
                                format!("{kind_label} · Connected to this Mac. Click Connect to use it as a keyboard and mouse.")
                            } else {
                                format!("{kind_label} · Paired with this Mac.")
                            };
                            let title = if busy { "Connecting…" } else if c.rejected_hid { "Retry" } else { "Connect" };
                            let trailing = vec![
                                Ctl::Status { tone: if c.rejected_hid { Shade::Attention } else { Shade::Quiet }, text: badge },
                                Ctl::Button {
                                    title: title.into(),
                                    tag: tag(A_CONNECT_CAND, 0, idx),
                                    look: if busy { BtnLook::Ghost } else { BtnLook::Normal },
                                },
                            ];
                            let name = if c.name.is_empty() { c.addr.clone() } else { c.name.clone() };
                            Field::new(name, trailing).note(note)
                        })
                        .collect(),
                ));
            }
            v.push(Block::Heading("Add a device".into()));
            v.push(Block::Buttons(vec![Ctl::Button { title: "Add a device".into(), tag: tag(A_PAIR, 0, 0), look: BtnLook::Primary }]));
            v.push(Block::Note("iPhone and iPad show the pointer only with Settings › Accessibility › Touch › AssistiveTouch turned on.".into()));
            v
        }

        fn feedback_blocks(&self) -> Vec<Block> {
            let f = &self.settings.feedback;
            let hex = |rgb: [f64; 3]| rgb.iter().fold(0u32, |acc, c| (acc << 8) | (c * 255.0).round() as u32);
            let subs = [
                "A soft burst at the crossing",
                "The edge stretches as you push",
                "Sparks at your crossing speed",
                "Rings spread from where you land",
                "Traces the edge you crossed",
            ];
            let size_i = SIZES.iter().position(|s| (f.intensity - s).abs() < 1e-6).unwrap_or(2);
            let switch = |on: bool, a: u32| vec![Ctl::Switch { on, tag: tag(a, 0, 0), locked: false }];
            let mut v = vec![
                Block::Heading("When the pointer crosses".into()),
                Block::Group(vec![Field::new("Animate crossings", switch(f.glow, A_GLOW))
                    .note("A short animation where the pointer leaves and arrives, and a glow as it nears a device")]),
            ];
            if f.glow {
                v.push(Block::Cards {
                    items: Animation::ALL.iter().zip(subs).map(|(a, s)| (a.label().to_string(), s.to_string())).collect(),
                    selected: Animation::ALL.iter().position(|a| *a == f.animation).unwrap_or(0),
                    tag: tag(A_STYLE, 0, 0),
                    color: if f.device_colour { self.settings.devices.first().map_or(hex(f.accent.rgb()), |d| self.color_of(d.id)) } else { hex(f.accent.rgb()) },
                });
                v.push(Block::Note("Choose one to see it play at the edge of your screen.".into()));
                let mut look = vec![Field::new("Each device's own colour", switch(f.device_colour, A_DEV_COLOUR))
                    .note("The colour it has on the canvas, so you can tell where you're going")];
                if !f.device_colour {
                    look.push(Field::new(
                        "Colour",
                        vec![Ctl::Swatches {
                            colors: Accent::ALL.iter().map(|a| hex(a.rgb())).collect(),
                            selected: Accent::ALL.iter().position(|a| *a == f.accent).unwrap_or(0),
                            tag: tag(A_ACCENT, 0, 0),
                        }],
                    ));
                }
                look.push(Field::new(
                    "Size",
                    vec![
                        Ctl::Slider { steps: SIZES.len(), value: size_i, label: format!("{}×", SIZES[size_i]), tag: tag(A_SIZE, 0, 0) },
                        Ctl::Button { title: "Play".into(), tag: tag(A_PREVIEW, 0, 0), look: BtnLook::Normal },
                    ],
                ));
                v.push(Block::Group(look));
            }
            v.extend([
                Block::Heading("Sound and touch".into()),
                Block::Group(vec![
                    Field::new("Sound on crossing", switch(f.sound, A_SOUND)).note("A soft pop going over, a tink coming back"),
                    Field::new("Trackpad tap", switch(f.haptic, A_HAPTIC)).note("A light click you feel as you cross"),
                ]),
                Block::Heading("When a device connects".into()),
                Block::Group(vec![
                    Field::new("Show a card at its edge", switch(f.connect_cards, A_CONNECT_CARDS)).note("Its name and state, where it sits; also when it disconnects"),
                    Field::new("Play a sound", switch(f.connect_sound, A_CONNECT_SOUND)),
                    Field::new("See the card", vec![Ctl::Button { title: "Show".into(), tag: tag(A_CARD_PREVIEW, 0, 0), look: BtnLook::Normal }]),
                ]),
            ]);
            v
        }

        fn shortcuts_blocks(&self) -> Vec<Block> {
            let keys = |k: &[&str]| Ctl::Keys(k.iter().map(|s| s.to_string()).collect());
            vec![
                Block::Heading("Move between screens".into()),
                Block::Group(vec![
                    Field::new("Jump to device 1–9", vec![keys(&["⌃", "⌥", "1…9"])]).note("Press again to come back"),
                    Field::new("Back to this Mac", vec![keys(&["⌃", "⌥", "0"])]).note("From any device, however many are stacked"),
                    Field::new("Toggle the last device", vec![keys(&["⌃", "⌥", "W"])]),
                    Field::new("Always return to the Mac", vec![keys(&["⌃", "⌃", "⌃"])]).note("Left Control three times. Works any time"),
                ]),
                Block::Heading("Clipboard".into()),
                Block::Group(vec![
                    Field::new("Type this Mac's clipboard on the device", vec![keys(&["⌃", "⌥", "V"])])
                        .note("While on a device. Typed as keystrokes (US layout); press any key to stop"),
                ]),
                Block::Note("A keyboard and mouse link only carries input to the device, so copying back to this Mac isn't possible. An iPhone or iPad on your Apple Account shares its clipboard with this Mac through Universal Clipboard.".into()),
                Block::Heading("Safety".into()),
                Block::Group(vec![
                    Field::new("Release every key and button when control returns", vec![Ctl::Status { text: "Always on".into(), tone: Shade::Good }])
                        .note("Also on sleep, disconnect, Bluetooth reset, secure input and quit"),
                    Field::new("Block Mac gestures while on a device", vec![Ctl::Status { text: "Always on".into(), tone: Shade::Good }])
                        .note("A swipe can't switch Spaces behind your back"),
                ]),
            ]
        }

        fn general_blocks(&self) -> Vec<Block> {
            let r = &self.res;
            let pct = |v: Option<f64>| v.map_or("—".to_string(), |v| format!("{v:.1}%"));
            let p = perms::check();
            let bt = HidPeripheral::authorization() == "allowed";
            let perm = |label: &str, sub: &str, ok: bool, pane: usize| {
                let trailing = if ok {
                    vec![Ctl::Status { text: "Allowed".into(), tone: Shade::Good }]
                } else {
                    vec![
                        Ctl::Status { text: "Not allowed".into(), tone: Shade::Attention },
                        Ctl::Button { title: "Open Settings".into(), tag: tag(A_PRIVACY, 0, pane), look: BtnLook::Normal },
                    ]
                };
                Field::new(label, trailing).note(sub)
            };
            vec![
                Block::Heading("Permissions".into()),
                Block::Group(vec![
                    perm("Bluetooth", "Appear as a keyboard and mouse", bt, 0),
                    perm("Accessibility", "Move the pointer between screens", p.accessibility, 1),
                    perm("Input Monitoring", "Forward keys and clicks", p.input_monitoring, 2),
                ]),
                Block::Heading("Startup".into()),
                Block::Group(vec![
                    Field::new("Open at login", vec![Ctl::Switch { on: login::state() != LoginItem::Off, tag: tag(A_LOGIN, 0, 0), locked: false }])
                        .note("Starts quietly in the menu bar"),
                    Field::new("Show this window at launch", vec![Ctl::Switch { on: self.settings.show_window, tag: tag(A_SHOWWIN, 0, 0), locked: false }])
                        .note("When you open oneCursor yourself, not at login"),
                ]),
                Block::Heading("oneCursor".into()),
                Block::Group(vec![
                    Field::new("Pause oneCursor", vec![Ctl::Switch { on: self.settings.paused, tag: tag(A_PAUSE, 0, 0), locked: false }])
                        .note("The pointer stays on this Mac until you turn this off"),
                    Field::new(
                        "Show offline devices",
                        vec![Ctl::Switch { on: self.settings.show_offline, tag: tag(A_SHOW_OFFLINE, 0, 0), locked: false }],
                    )
                    .note("Off: Arrange shows only connected devices"),
                    Field::new("Quit oneCursor", vec![Ctl::Button { title: "Quit".into(), tag: tag(A_QUIT, 0, 0), look: BtnLook::Normal }]),
                ]),
                Block::Heading("Troubleshooting".into()),
                Block::Group(vec![
                    Field::new("Reconnect devices", vec![Ctl::Button { title: "Refresh".into(), tag: tag(A_REFRESH_BT, 0, 0), look: BtnLook::Normal }])
                        .note("Looks for devices again without dropping the ones connected"),
                    Field::new("Restart Bluetooth", vec![Ctl::Button { title: "Restart".into(), tag: tag(A_RESET_BT, 0, 0), look: BtnLook::Normal }])
                        .note("Relaunches oneCursor. Phones and tablets reconnect by themselves; a Windows PC may need its Bluetooth turned off and on, and its pairing code accepted"),
                    Field::new("Diagnostics", vec![Ctl::Button { title: "Show".into(), tag: tag(A_DOCTOR, 0, 0), look: BtnLook::Normal }])
                        .note("Bluetooth, permissions, devices and latency"),
                    Field::new("Log", vec![Ctl::Button { title: "Open".into(), tag: tag(A_LOG, 0, 0), look: BtnLook::Normal }])
                        .note("~/Library/Logs/oneCursor.log"),
                ]),
                Block::Heading("Resource use".into()),
                Block::Stats(vec![
                    (format!("{:.1} MB", r.launch_mb), "Memory at launch".into()),
                    (pct(r.idle), "CPU while idle".into()),
                    (pct(r.controlling), "CPU while controlling".into()),
                    (r.latency_p50.map_or("—".into(), |v| format!("{v:.0} ms")), "Pointer to radio".into()),
                ]),
                Block::Note(
                    "oneCursor sleeps until there's input to send, and gives most of its memory back when this window closes. A dash means not measured yet."
                        .into(),
                ),
            ]
        }

        fn on_menu(&mut self, t: u32) -> Option<Deferred> {
            let (action, id, val) = untag(t);
            match action {
                A_CONTROL => {
                    let pos = cursor::cursor_position();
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
                    if let Some(peer) = self.settings.by_id(id).map(|d| d.peer.clone()) {
                        if Self::is_classic_peer(&peer) {
                            self.periph.classic_disconnect(&peer);
                        } else if self.periph.is_ready_for(&peer) {
                            self.forgotten_live.insert(peer);
                        }
                        self.classic_busy_until.remove(&id);
                    }
                    self.reconfigure(id, |s| s.forget(id));
                    log!("{name} forgotten (if still paired in macOS Bluetooth Settings, unpair it there too)");
                }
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
                A_HAPTIC => {
                    self.settings.feedback.haptic = !self.settings.feedback.haptic;
                    self.save();
                }
                A_PAUSE => {
                    self.settings.paused = !self.settings.paused;
                    if self.settings.paused {
                        self.run_engine(|e, now, out| e.suspend(now, out));
                    }
                    log!("{}", if self.settings.paused { "paused" } else { "resumed" });
                    self.save();
                    self.update_icon();
                }
                A_DOCTOR => return Some(Deferred::Info("oneCursor diagnostics".into(), self.doctor_text())),
                A_OPEN_BT => Self::open_bluetooth_settings(),
                A_CONNECT => {
                    if let Some(d) = self.settings.by_id(id) {
                        let peer = d.peer.clone();
                        if Self::is_classic_peer(&peer) {
                            self.periph.classic_connect(&peer);
                        } else {
                            self.periph.ensure_advertising();
                            Self::open_bluetooth_settings();
                        }
                        self.update_icon();
                    }
                }
                A_DISCONNECT => {
                    if let Some(d) = self.settings.by_id(id) {
                        let peer = d.peer.clone();
                        if Self::is_classic_peer(&peer) {
                            self.periph.classic_disconnect(&peer);
                            self.update_link_for(&peer);
                        }
                    }
                }
                A_LOG => return Some(Deferred::OpenLog),
                A_QUIT => self.begin_shutdown("quit from menu"),
                A_SETTINGS => return Some(Deferred::OpenWindow(Page::General)),
                A_OPEN => return Some(Deferred::OpenWindow(Page::Arrange)),
                A_LAYOUT_MENU => {
                    // Same as choosing it at the top of Arrange.
                    let _ = self.on_window(arrange::Event::Form(tag(A_LAYOUT, 0, 0), val as f64));
                    runloop::after(0.0, refresh_window);
                }
                A_ADD_MENU => {
                    self.ui_selected = None;
                    self.ui_adding = true;
                    self.refresh_connections();
                    return Some(Deferred::OpenWindow(Page::Arrange));
                }
                A_LOGIN => {
                    let enable = login::state() == LoginItem::Off;
                    return match login::set(enable) {
                        Ok(LoginItem::NeedsApproval) => Some(Deferred::Info(
                            "Allow oneCursor to open at login".into(),
                            "macOS needs your OK: System Settings › General › Login Items › turn on oneCursor.".into(),
                        )),
                        Ok(s) => {
                            log!("open at login: {s:?}");
                            None
                        }
                        Err(e) => Some(Deferred::Info("Couldn't change the login item".into(), e)),
                    };
                }
                _ => {}
            }
            None
        }

        fn menu_entries(&self) -> Vec<MenuEntry> {
            let active = self.engine.active_target();
            let status = if self.settings.paused {
                "paused".to_string()
            } else if let Some(owner) = &self.secure {
                format!("on hold: {}", held_reason(owner.as_deref()))
            } else if let Some(t) = active {
                format!("controlling {}", self.name_of(t))
            } else if self.ready.is_empty() {
                "waiting for devices".to_string()
            } else {
                format!("{} connected", self.ready.len())
            };
            // The menu bar is for getting somewhere fast; everything else lives in the window.
            let mut v = vec![MenuEntry::Title(format!("oneCursor — {status}")), MenuEntry::Separator];
            if self.settings.devices.is_empty() {
                v.push(MenuEntry::Title("No devices yet".into()));
            }
            for (n, d) in self.settings.devices.iter().enumerate() {
                let linked = self.shown_linked(d.id);
                let shortcut = if n < 9 { format!("   ⌃⌥{}", n + 1) } else { String::new() };
                let (dot, state) = if active == Some(d.id) {
                    ("▶︎", "in use")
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

        fn doctor_text(&self) -> String {
            let mut s = doctor_report();
            let lat = if self.engine.is_remote() { Some(self.latency_summary()) } else { self.last_latency.clone() };
            s.push_str(&format!(
                "\nLatency, input → handed to Bluetooth (the radio then adds ~1 connection interval, ≈15–30 ms on iPhone):\n  {}\n",
                lat.as_deref().unwrap_or("no session yet — control a device for a few seconds")
            ));
            s.push_str("\nDevices:\n");
            if self.settings.devices.is_empty() {
                s.push_str("  none paired yet\n");
            }
            for d in &self.settings.devices {
                let (st, _, _) = self.peer_status(d);
                s.push_str(&format!(
                    "  {} — {}, {}, {}\n",
                    d.name,
                    d.kind.label(),
                    self.settings.placement_label(d),
                    st.to_lowercase()
                ));
            }
            s.push_str(&format!("\nSettings: {}\nLog: {}\n", self.settings_path.display(), self.log_path.display()));
            s
        }

        fn begin_shutdown(&mut self, why: &str) {
            if self.shutdown_at.is_some() {
                return;
            }
            log!("shutting down ({why}): releasing everything on the device");
            self.run_engine(|e, now, out| e.suspend(now, out));
            self.shutdown_at = Some(self.now() + 300.0);
        }

        fn on_housekeeping(&mut self) -> Option<Deferred> {
            let now = self.now();
            if runloop::terminate_requested() {
                self.begin_shutdown("signal");
            }
            if let Some(t) = self.shutdown_at {
                self.pump();
                if now >= t {
                    if self.mode == Mode::App {
                        return Some(Deferred::Quit);
                    }
                    runloop::stop();
                }
                return None;
            }
            // On at once (keys must not leak), off only once it has stayed off: iPhone
            // Mirroring flips it on and off every 100 ms while it has focus.
            let raw = perms::secure_input_enabled();
            let secure = if raw || self.secure.is_none() {
                self.secure_off_since = None;
                raw
            } else {
                let since = *self.secure_off_since.get_or_insert(now);
                now - since < SECURE_OFF_SETTLE_MS
            };
            if secure != self.secure.is_some() {
                if secure {
                    let owner = perms::secure_input_owner().map(|(name, _)| name);
                    let who = owner.clone().unwrap_or_else(|| "an app".into());
                    log!("secure input is on ({who}) — crossings held so keys can't leak");
                    self.secure = Some(owner);
                } else {
                    log!("secure input is off — crossings resume");
                    self.secure = None;
                    self.secure_noticed = false;
                    self.notice.hide();
                }
                self.run_engine(|e, now, out| e.set_hold(now, secure, out));
                self.update_icon();
            }
            if self.ui_adding != self.adding_told {
                self.adding_told = self.ui_adding;
                self.periph.classic_set_adding(self.ui_adding);
            }
            self.sample_cpu(now);
            // Devices still without a real name: ask macOS (Bluetooth may not have been up yet).
            if now - self.names_at > 2000.0 {
                self.names_at = now;
                let linked = self.names.linked();
                let ids: BTreeSet<String> = linked.iter().map(|(id, _)| id.clone()).collect();
                let arrived: Vec<String> = ids.difference(&self.le_linked).cloned().collect();
                for id in arrived {
                    let known_idle = self.settings.by_peer(&id).is_some_and(|d| !self.ready.contains(&d.id));
                    if !known_idle {
                        // A new Bluetooth LE host: give it the radio while it sets up.
                        self.page_hold_until = now + PAGE_HOLD_MS;
                        continue;
                    }
                    // A device we know linked again without being usable since last time.
                    let e = self.flaps.entry(id.clone()).or_insert((0, now, now));
                    if now - e.1 > FLAP_WINDOW_MS {
                        *e = (0, now, now);
                    }
                    *e = (e.0 + 1, e.1, now);
                    if e.0 < 2 {
                        self.page_hold_until = now + PAGE_HOLD_MS;
                    }
                    if is_flapping(e.0, e.1, e.2) && self.out_of_sync.insert(id.clone()) {
                        let name = self.settings.by_peer(&id).map(|d| d.name.clone()).unwrap_or_default();
                        log!("{name} keeps linking and dropping without connecting (macOS drops each link; see bluetoothd for the reason)");
                        runloop::after(0.0, refresh_window);
                    }
                }
                // Quiet for a while: no longer flapping (it stayed linked, or went away).
                let stale: Vec<String> = self.flaps.iter().filter(|(_, e)| now - e.2 > 90_000.0).map(|(k, _)| k.clone()).collect();
                for id in stale {
                    self.flaps.remove(&id);
                    if self.out_of_sync.remove(&id) {
                        runloop::after(0.0, refresh_window);
                    }
                }
                self.le_linked = ids;
                // Computers on a classic (audio) link only: shown as such, not as offline.
                // Matched by the name macOS has for the computer (the user may rename it
                // here), and only looked up while a known computer is offline.
                let offline_pcs: Vec<(TargetId, String)> = self
                    .settings
                    .devices
                    .iter()
                    .filter(|d| d.kind == DeviceKind::Computer && !self.engine.is_linked(d.id) && !self.le_linked.contains(&d.peer) && !self.showcase)
                    .map(|d| (d.id, self.names.name_of(&d.peer).unwrap_or_else(|| d.name.clone())))
                    .collect();
                let audio: BTreeSet<TargetId> = if offline_pcs.is_empty() {
                    BTreeSet::new()
                } else {
                    let classic: BTreeSet<String> = oc_macos::classic::classic_connected_names().into_iter().collect();
                    offline_pcs.iter().filter(|(_, n)| classic.contains(n)).map(|(id, _)| *id).collect()
                };
                if audio != self.classic_up {
                    for id in audio.difference(&self.classic_up) {
                        log!("{} is linked to this Mac for audio only (classic), not as a keyboard and mouse", self.name_of(*id));
                    }
                    self.classic_up = audio;
                    runloop::after(0.0, refresh_window);
                }
                let summary = linked.iter().map(|(id, n)| format!("{} \"{n}\"", short(id))).collect::<Vec<_>>().join(", ");
                if summary != self.linked_log {
                    log!("Bluetooth LE links to this Mac: [{summary}]");
                    self.linked_log = summary;
                }
                // Keep BLE advertising alive if macOS dropped it silently, and tick Classic HID.
                if self.bt_on {
                    self.periph.ensure_advertising();
                    let known = self.settings.devices.iter().map(|d| d.peer.clone()).collect();
                    // Not while controlling a device either: a page would make the pointer stutter.
                    let allow_page = now >= self.page_hold_until && self.route.is_none();
                    self.periph.classic_tick(known, allow_page);
                }
                // Keep Devices page connection/retry badges fresh without disturbing typing in Arrange.
                if self.mode == Mode::App
                    && (self.ui_page == Page::Devices || (self.ui_page == Page::Arrange && self.ui_adding))
                    && WINDOW.with(|w| w.try_borrow().ok().is_some_and(|w| w.as_ref().is_some_and(ArrangeWindow::is_visible)))
                {
                    runloop::after(0.0, refresh_window);
                }
                // Catch subscriptions macOS didn't announce (and ones it dropped silently).
                let (came, went) = self.periph.resync();
                for p in &came {
                    log!("host {} is subscribed (macOS didn't announce it); picking it up", short(p));
                    self.adopt(p);
                    self.update_link_for(p);
                }
                for p in &went {
                    log!("host {} is no longer subscribed", short(p));
                    self.forgotten_live.remove(p);
                    self.update_link_for(p);
                }
                let unnamed: Vec<TargetId> = self.settings.devices.iter().filter(|d| d.address.is_none()).map(|d| d.id).collect();
                for id in unnamed {
                    self.identify(id);
                }

            }
            if now - self.sub_check.0 > 5000.0 {
                self.sub_check.0 = now;
                let snap = self.periph.subscription_report();
                if snap != self.sub_check.1 {
                    log!("subscriptions: {snap}");
                    self.sub_check.1 = snap;
                }
            }
            if now - self.last_display_refresh > 2000.0 {
                self.last_display_refresh = now;
                self.engine.set_displays(cursor::displays());
            }
            if now - self.last_stats_log > 60_000.0 && self.stats.sent > 0 {
                self.last_stats_log = now;
                log!(
                    "stats: sent {} reports, busy {}, dropped {}, tap events {}, gestures blocked {}",
                    self.stats.sent, self.stats.busy, self.stats.dropped, self.stats.tap_events, self.stats.gestures_blocked
                );
            }
            self.pump();
            // A new device: show it in the window, selected, to say what it is and where.
            if let Some(id) = self.prompts.pop_front()
                && self.settings.by_id(id).is_some()
            {
                self.ui_selected = Some(id);
                return Some(Deferred::OpenWindow(Page::Arrange));
            }
            None
        }
    }

    fn style_of(a: Animation) -> Style {
        match a {
            Animation::PortalGlow => Style::PortalGlow,
            Animation::ElasticMembrane => Style::ElasticMembrane,
            Animation::VelocitySparks => Style::VelocitySparks,
            Animation::SonarRipple => Style::SonarRipple,
            Animation::EdgeLaserSweep => Style::EdgeLaserSweep,
        }
    }

    /// The display containing `p`, or the nearest one.
    fn display_at(p: Point) -> Rect {
        let displays = cursor::displays();
        displays
            .iter()
            .copied()
            .find(|r| r.contains(p))
            .or_else(|| displays.iter().copied().min_by(|a, b| a.dist2(p).total_cmp(&b.dist2(p))))
            .unwrap_or(Rect::new(0.0, 0.0, 1.0, 1.0))
    }

    /// Why crossings are held, for the menu and the icon's tooltip.
    fn held_reason(owner: Option<&str>) -> String {
        format!("{} has secure typing on", owner.unwrap_or("an app"))
    }

    /// The message beside the edge when a crossing is held: (title, body).
    fn held_message(owner: Option<&(String, String)>) -> (String, String) {
        const STAYS: &str = "oneCursor paused here so your typing stays on this Mac.";
        match owner {
            Some((name, bundle)) if bundle == "com.apple.Terminal" || bundle == "com.googlecode.iterm2" => (
                format!("{name} has Secure Keyboard Entry on"),
                format!("{STAYS} Turn it off in the {name} menu to cross again."),
            ),
            Some((name, _)) => (
                format!("{name} has a password field active"),
                format!("{STAYS} Click outside the field or switch tabs to cross again."),
            ),
            None => ("A password field is active".into(), format!("{STAYS} Click outside the field to cross again.")),
        }
    }

    fn play_crossing(look: Look, at: Point, edge: oc_engine::Side, leaving: bool, speed: f64) {
        let display = display_at(at);
        with_app(|a| a.anim.cross(look, at, display, edge, leaving, speed));
    }

    /// The name in System Settings › General › Sharing ("Mahendra's MacBook Pro").
    fn mac_name() -> String {
        std::process::Command::new("/usr/sbin/scutil")
            .args(["--get", "ComputerName"])
            .output()
            .ok()
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "this Mac".into())
    }

    /// The status card for device `d` (list position `n`): connected, or gone.
    fn device_card(d: &Device, n: usize, connected: bool, paused: bool, placement: &str, color: u32) -> Card {
        let glyph = match d.kind {
            DeviceKind::Iphone | DeviceKind::Android => Glyph::Phone,
            DeviceKind::Ipad | DeviceKind::AndroidTablet => Glyph::Tablet,
            DeviceKind::Computer => Glyph::Laptop,
            DeviceKind::AndroidTv => Glyph::Screen,
            DeviceKind::Unknown => Glyph::Unknown,
        };
        let unknown = d.kind == DeviceKind::Unknown;
        let (state, tone) = match (connected, unknown) {
            (true, true) => ("New device", Tone::Attention),
            (true, false) => ("Connected", Tone::Good),
            (false, _) => ("Disconnected", Tone::Quiet),
        };
        let classic = d.peer.starts_with(oc_macos::classic::PREFIX);
        let (hint, keys) = if !connected && classic {
            // oneCursor reconnects Android phones itself, less often the longer they're away.
            (Some("Click Connect in oneCursor when it's back".to_string()), Vec::new())
        } else if !connected {
            (Some("Reconnects by itself when it's back".to_string()), Vec::new())
        } else if unknown {
            (Some("Open oneCursor to place it".to_string()), Vec::new())
        } else if paused {
            (Some("oneCursor is paused".to_string()), Vec::new())
        } else {
            let keys = if n < 9 { vec!["⌃".to_string(), "⌥".to_string(), format!("{}", n + 1)] } else { Vec::new() };
            (Some(format!("Push through the {} edge", d.edge.label().to_lowercase())), keys)
        };
        Card {
            title: d.name.clone(),
            state: state.into(),
            tone,
            glyph: Some(glyph),
            symbol: d.symbol.clone(),
            color: Some(color),
            detail: if unknown { "Say what it is and where it sits".into() } else { format!("{} · {}", d.kind.label(), placement.to_lowercase()) },
            arrow: connected && !unknown && !paused,
            hint,
            keys,
        }
    }

    /// "just now", "2 min ago", "1 h ago".
    fn ago(ms: f64) -> String {
        let s = (ms / 1000.0).max(0.0) as u64;
        match s {
            0..=59 => "just now".into(),
            60..=3599 => format!("{} min ago", s / 60),
            _ => format!("{} h ago", s / 3600),
        }
    }

    /// Whether a Bluetooth LE device that links `count` times between `first` and
    /// `latest` (ms) without becoming usable has a broken pairing.
    fn is_flapping(count: u32, first: f64, latest: f64) -> bool {
        count >= FLAP_LINKS && latest - first <= FLAP_WINDOW_MS
    }

    /// Local date and time, so a session in the log can be matched to system logs.
    fn started_at() -> String {
        std::process::Command::new("/bin/date")
            .arg("+%Y-%m-%d %H:%M:%S %z")
            .output()
            .ok()
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|| "at an unknown time".into())
    }

    fn short(id: &str) -> &str {
        &id[..id.len().min(8)]
    }

    fn doctor_report() -> String {
        let p = perms::check();
        let mut s = String::new();
        s.push_str(&format!("Bluetooth authorization: {}\n", HidPeripheral::authorization()));
        s.push_str(&format!("Accessibility: {}\n", if p.accessibility { "granted" } else { "NOT granted" }));
        s.push_str(&format!("Input Monitoring: {}\n", if p.input_monitoring { "granted" } else { "NOT granted" }));
        let holder = perms::secure_input_owner().map(|(n, b)| format!(" (held by {n}, {b})")).unwrap_or_default();
        s.push_str(&format!("Secure input active: {}{holder}\n", perms::secure_input_enabled()));
        for (i, d) in cursor::displays().iter().enumerate() {
            s.push_str(&format!("Display {i}: {:.0}×{:.0} at ({:.0},{:.0})\n", d.w, d.h, d.x, d.y));
        }
        s
    }

    pub fn main() {
        // `onecursor make-icon DIR`: render the app icon set (see scripts/make-icon.sh).
        let args: Vec<String> = std::env::args().collect();
        if args.get(1).map(String::as_str) == Some("notice-png") {
            // Render the held-crossing message for each case, for visual checks.
            let mtm = MainThreadMarker::new().expect("main thread");
            let dir = args.get(2).cloned().unwrap_or_else(|| ".".into());
            let n = Notice::new(mtm);
            let cases = [
                ("chrome", Some(("Google Chrome".to_string(), "com.google.Chrome".to_string()))),
                ("terminal", Some(("Terminal".to_string(), "com.apple.Terminal".to_string()))),
                ("unknown", None),
            ];
            for (name, owner) in cases {
                let (title, body) = held_message(owner.as_ref());
                let card = Notice::held_card(&title, &body);
                println!("{name}: {}", n.write_png(&card, oc_engine::Side::Right, &format!("{dir}/notice-{name}.png")));
            }
            // Device cards, from sample devices (nothing is saved).
            let mut s = Settings::default();
            let samples = [
                ("NONU", DeviceKind::Computer, Edge::Right, None, true),
                ("mahendra’s iPhone", DeviceKind::Iphone, Edge::Left, None, true),
                ("Galaxy A04e", DeviceKind::Android, Edge::Bottom, Some("📱"), false),
                ("Device", DeviceKind::Unknown, Edge::Top, None, true),
            ];
            for (i, (name, kind, edge, symbol, connected)) in samples.into_iter().enumerate() {
                let id = s.register(&format!("sample-{i}"));
                s.identify(id, name, kind, &format!("sample-{i}"));
                if let Some(d) = s.by_id_mut(id) {
                    d.edge = edge;
                    d.symbol = symbol.map(str::to_string);
                }
                let d = s.by_id(id).unwrap().clone();
                let card = device_card(&d, i, connected, false, &s.placement_label(&d), arrange::device_color(i));
                let file = format!("{dir}/card-{i}-{}.png", if connected { "connected" } else { "disconnected" });
                println!("{name}: {}", n.write_png(&card, edge.side(), &file));
            }
            return;
        }
        if args.get(1).map(String::as_str) == Some("make-icon") {
            let dir = args.get(2).cloned().unwrap_or_else(|| "AppIcon.iconset".into());
            let _ = std::fs::create_dir_all(&dir);
            let mut ok = true;
            for (pt, scale) in [(16, 1), (16, 2), (32, 1), (32, 2), (128, 1), (128, 2), (256, 1), (256, 2), (512, 1), (512, 2)] {
                let name = if scale == 1 { format!("icon_{pt}x{pt}.png") } else { format!("icon_{pt}x{pt}@2x.png") };
                ok &= oc_macos::logo::write_icon_png(pt * scale, &format!("{dir}/{name}"));
            }
            if let Some(extra) = args.get(3) {
                for (name, st) in [("idle", logo::Status::Idle), ("controlling", logo::Status::Controlling), ("paused", logo::Status::Paused), ("held", logo::Status::Held)] {
                    ok &= logo::write_status_png(st, &format!("{extra}/status-{name}.png"));
                }
            }
            println!("{} {dir}", if ok { "wrote" } else { "FAILED writing" });
            return;
        }
        let o = parse();
        let log_path = o.log.clone().map(PathBuf::from).unwrap_or_else(default_log_path);
        crate::log::init(Some(log_path.to_str().unwrap_or("/tmp/oneCursor.log")));
        let mtm = MainThreadMarker::new().expect("must run on the main thread");
        if o.mode == Mode::Doctor {
            println!("oneCursor doctor\n{}", doctor_report());
            return;
        }
        if o.mode == Mode::BenchFx {
            crate::bench_fx(mtm);
            return;
        }
        // One oneCursor at a time: two copies would both capture the keyboard, both
        // advertise over Bluetooth and both put an icon in the menu bar. The lock is
        // released by the OS when the process ends, however it ends.
        let lock_path = settings_path().with_file_name("instance.lock");
        let _ = std::fs::create_dir_all(lock_path.parent().unwrap_or(std::path::Path::new("/tmp")));
        match std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&lock_path) {
            Ok(f) => match f.try_lock() {
                Ok(()) => std::mem::forget(f),
                Err(_) => {
                    log!("another oneCursor is already running — asking it to open its window; this copy exits");
                    eprintln!("oneCursor is already running (see the menu bar).");
                    ui::ask_running_copy_to_show();
                    return;
                }
            },
            Err(e) => log!("instance lock unavailable ({e}); continuing"),
        }

        let settings_path = settings_path();
        let settings = Settings::load(&settings_path).unwrap_or_else(|e| {
            log!("settings unreadable ({e}); starting fresh");
            Settings::default()
        });
        let showcase = std::env::var("ONECURSOR_SHOWCASE").is_ok();
        let (settings, settings_path) =
            if showcase { (showcase_settings(), std::env::temp_dir().join("onecursor-showcase.toml")) } else { (settings, settings_path) };
        log!(
            "oneCursor {} — {:?} mode, {} known device(s), layout {:?}, started {}",
            env!("CARGO_PKG_VERSION"),
            o.mode,
            settings.devices.len(),
            o.layout,
            started_at()
        );
        runloop::install_signal_flag();
        cursor::disable_warp_suppression();

        let periph = HidPeripheral::new(
            mtm,
            PeripheralConfig { local_name: "oneCursor".into(), topology: o.layout, include_device_info: true, include_battery: true },
            dispatch_peripheral,
        );
        log!("classic Bluetooth keyboard/mouse (Android): published while an Android phone is known (off while adding a device)");
        // Each known phone's report layout, in place before any phone asks for it.
        periph.set_layouts(
            settings
                .devices
                .iter()
                .map(|d| (d.peer.clone(), if d.is_ios() { Topology::CompositeAbsolute } else { Topology::Composite }))
                .collect(),
        );
        // Resolve first-time iOS devices before they even finish subscribing so they
        // get CompositeAbsolute immediately instead of needing a reconnect.
        let resolver_names = oc_macos::paired::Names::new();
        periph.set_layout_resolver(move |peer| {
            use oc_macos::paired::{guess, Guess};
            let name = resolver_names.name_of(peer)?;
            match guess(&name) {
                Guess::Iphone | Guess::Ipad => Some(Topology::CompositeAbsolute),
                _ => None,
            }
        });
        let mut engine = Engine::new(Config { push_threshold: o.threshold, ..Config::default() });
        engine.set_displays(cursor::displays());
        let mut out = vec![];
        engine.set_targets(0.0, settings.targets(), &mut out);

        APP.with(|a| {
            *a.borrow_mut() = Some(App {
                mode: o.mode,
                t0: Instant::now(),
                periph,
                engine,
                scheds: BTreeMap::new(),
                route: None,
                cursor: CursorControl::new(),
                anim: Animator::new(mtm),
                notice: Notice::new(mtm),
                cards: BTreeMap::new(),
                secure: None,
                secure_noticed: false,
                motion: VecDeque::new(),
                prox_on: false,
                session: None,
                lat_motion: VecDeque::new(),
                lat_key: VecDeque::new(),
                pending_motion_since: None,
                pending_key_since: None,
                last_latency: None,
                flush_ticks: 0,
                prox_pending: None,
                prox_scheduled: false,
                out: Vec::with_capacity(16),
                busy: false,
                classic_busy_until: BTreeMap::new(),
                ready: BTreeSet::new(),
                settings,
                settings_path,
                log_path: log_path.clone(),
                interval_ms: o.interval_ms,
                prompts: VecDeque::new(),
                sub_check: (0.0, String::new()),
                names: oc_macos::paired::Names::new(),
                names_at: 0.0,
                linked_log: String::new(),
                forgotten_live: BTreeSet::new(),
                showcase,
                ui_adding: false,
                ui_add_kind: 0,
                ui_new: None,
                ui_animate: std::cell::RefCell::new(false),
                adding_told: false,
                secure_off_since: None,
                activity: VecDeque::new(),
                flaps: BTreeMap::new(),
                out_of_sync: BTreeSet::new(),
                classic_up: BTreeSet::new(),
                mac_name: mac_name(),
                pinch: 0.0,
                recognizer: oc_engine::gesture::Recognizer::default(),
                gesture_fingers: 0,
                zoom_logged: false,
                typing: VecDeque::new(),
                page_hold_until: 0.0,
                le_linked: BTreeSet::new(),
                demo: VecDeque::new(),
                demo_due: None,
                demo_repeat_ms: o.repeat_s * 1000.0,
                demo_text: o.text.clone(),
                demo_ready: false,
                stats: Stats::default(),
                shutdown_at: None,
                last_display_refresh: 0.0,
                last_stats_log: 0.0,
                bt_on: false,
                res: Resources::default(),
                ui_page: Page::Arrange,
                ui_selected: None,
            })
        });

        // One-shot style: `reschedule()` sets every next fire date explicitly.
        let flush = Timer::new(1000.0, true, || {
            with_app(|a| a.on_flush_tick());
        });
        FLUSH.with(|f| *f.borrow_mut() = Some(flush));
        let _housekeeping = Timer::new(0.1, false, move || {
            drain_deferred();
            if let Some(Some(d)) = with_app(|a| a.on_housekeeping()) {
                run_deferred(mtm, d);
            }
        });

        if o.mode != Mode::App {
            runloop::run();
            FLUSH.with(|f| f.borrow_mut().take());
            APP.with(|a| a.borrow_mut().take());
            log!("bye");
            return;
        }

        // ---- menu-bar app ----
        let menu = StatusMenu::new(
            mtm,
            || with_app(|a| a.menu_entries()).unwrap_or_default(),
            move |t| {
                if let Some(Some(d)) = with_app(|a| a.on_menu(t)) {
                    run_deferred(mtm, d);
                }
            },
        );
        MENU.with(|m| *m.borrow_mut() = Some(menu));
        with_app(|a| a.update_icon());

        perms::request();
        let _tap = if std::env::var("ONECURSOR_NO_RADIO").is_ok() {
            log!("input capture off (ONECURSOR_NO_RADIO)");
            None
        } else {
            match EventTap::install(|m| with_app(|a| a.on_tap(m)).unwrap_or(false)) {
            Ok(t) => {
                log!("input capture on — push past a device's edge, Ctrl+Option+W toggles, Left-Ctrl ×3 = emergency return");
                Some(t)
            }
            Err(_) => {
                log!("input capture DENIED: grant oneCursor Accessibility + Input Monitoring, then relaunch");
                let automated = std::env::var("ONECURSOR_SNAPSHOT").is_ok()
                    || std::env::var("ONECURSOR_DRAGTEST").is_ok()
                    || std::env::var("ONECURSOR_TYPETEST").is_ok();
                if !automated {
                    runloop::after(0.5, move || {
                        ui::info(
                            mtm,
                            "oneCursor needs two permissions",
                            "Open System Settings › Privacy & Security and turn on oneCursor under both Accessibility and Input Monitoring, then relaunch oneCursor.\n\nDevices can still pair in the meantime.",
                        );
                    });
                }
                None
            }
            }
        };

        // Launching the app opens its window (not when macOS starts it at login);
        // opening it again while it runs (Finder, Spotlight, a second copy) does too.
        ui::run_application_with_open(
            mtm,
            move |at_login| {
                log!("launched{}", if at_login { " at login — staying in the menu bar" } else { "" });
                let show = with_app(|a| {
                    a.res.launch_mb = crate::bench::footprint_now_mb();
                    a.settings.show_window
                })
                .unwrap_or(true);
                if !at_login && show && std::env::var("ONECURSOR_SNAPSHOT").is_err() {
                    // A beat later, once the app is fully up and can take focus.
                    runloop::after(0.15, move || open_window(mtm, Some(Page::Arrange)));
                }
                if std::env::var("ONECURSOR_BTRESET").is_ok() {
                    runloop::after(4.0, || {
                        with_app(|a| a.reset_bluetooth("test"));
                    });
                }
                if let Ok(dir) = std::env::var("ONECURSOR_DRAGTEST") {
                    runloop::after(1.0, move || drag_test(mtm, dir, 0));
                }
                if let Ok(dir) = std::env::var("ONECURSOR_TYPETEST") {
                    // Development aid: type into the first device's Name field through the
                    // real text system, click a symbol chip, then snapshot the window.
                    runloop::after(3.0, move || type_test(mtm, dir));
                }
                if let Ok(path) = std::env::var("ONECURSOR_SNAPSHOT") {
                    runloop::after(6.0, move || debug_snapshots(mtm, &path));
                }
            },
            move || open_window(mtm, None),
        );
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use oc_macos::classic::{ClassicLinkState, REMOTE_REJECTED_REASON};

        #[test]
        fn clipboard_text_becomes_press_release_pairs() {
            let (script, typed, skipped) = typing_script(100.0, "Hi\r\n é!");
            // H i Enter space ! are typed; é has no key on a US layout; \r is dropped silently.
            assert_eq!((typed, skipped), (5, 1));
            assert_eq!(script.len(), 10);
            let reports: Vec<KeyboardReport> = script.iter().map(|(_, c)| match c {
                Command::Keyboard(k) => *k,
                other => panic!("unexpected {other:?}"),
            }).collect();
            assert_eq!(reports[0], KeyboardReport::from_held([key::LEFT_SHIFT, 0x0B]));
            assert_eq!(reports[2], KeyboardReport::from_held([0x0C]));
            assert_eq!(reports[4], KeyboardReport::from_held([key::ENTER]));
            // Every press is followed by a release, in time order, ending with nothing held.
            assert!(reports.iter().skip(1).step_by(2).all(|r| *r == KeyboardReport::EMPTY));
            assert!(script.iter().zip(script.iter().skip(1)).all(|(a, b)| a.0 < b.0));
            assert_eq!(script[0].0, 100.0);

            let long = "a".repeat(TYPE_MAX_CHARS + 7);
            let (script, typed, skipped) = typing_script(0.0, &long);
            assert_eq!((typed, skipped, script.len()), (TYPE_MAX_CHARS, 7, TYPE_MAX_CHARS * 2));
            assert_eq!(typing_script(0.0, "日本語"), (VecDeque::new(), 0, 3));
        }

        #[test]
        fn a_device_that_keeps_linking_and_dropping_is_out_of_sync() {
            // Four links inside a minute, never usable: the pairing is broken.
            assert!(is_flapping(4, 0.0, 6_000.0));
            assert!(is_flapping(9, 1_000.0, 59_000.0));
            // A device that links now and then (walking past, waking up) is not.
            assert!(!is_flapping(3, 0.0, 6_000.0));
            assert!(!is_flapping(4, 0.0, 61_000.0));
            assert_eq!(ago(4_000.0), "just now");
            assert_eq!(ago(125_000.0), "2 min ago");
            assert_eq!(ago(7_300_000.0), "2 h ago");
        }

        #[test]
        fn action_tag_roundtrip_preserves_fields() {
            let packed = tag(A_CONNECT_CAND, 42, 7);
            assert_eq!(untag(packed), (A_CONNECT_CAND, 42, 7));

            let refresh = tag(A_REFRESH_BT, 0, 255);
            assert_eq!(untag(refresh), (A_REFRESH_BT, 0, 255));
        }

        #[test]
        fn classic_status_labels_cover_all_states() {
            assert_eq!(App::classic_status_label(ClassicLinkState::Ready), ("Connected".into(), true, false));
            assert_eq!(App::classic_status_label(ClassicLinkState::Connecting), ("Connecting…".into(), false, true));
            assert_eq!(App::classic_status_label(ClassicLinkState::OpeningChannels), ("Connecting…".into(), false, true));
            assert_eq!(
                App::classic_status_label(ClassicLinkState::BackingOff {
                    attempts: 1,
                    wait_secs: 15,
                    last_error: Some(REMOTE_REJECTED_REASON),
                }),
                ("Refused by phone".into(), false, false)
            );
            assert_eq!(
                App::classic_status_label(ClassicLinkState::BackingOff {
                    attempts: 2,
                    wait_secs: 30,
                    last_error: Some(0x149),
                }),
                ("Retry in 30s".into(), false, false)
            );
            assert_eq!(
                App::classic_status_label(ClassicLinkState::BackingOff {
                    attempts: 4,
                    wait_secs: 120,
                    last_error: Some(0x149),
                }),
                ("Retry in 2m".into(), false, false)
            );
            assert_eq!(App::classic_status_label(ClassicLinkState::Idle), ("Offline".into(), false, false));
        }

        #[test]
        fn the_newest_emoji_pick_wins_and_stays_whole() {
            assert_eq!(last_symbol("🚀🎧"), "🎧");
            assert_eq!(last_symbol("💼"), "💼");
            assert_eq!(last_symbol("🚀👩‍💻"), "👩‍💻", "a joined emoji stays whole");
            assert_eq!(last_symbol("⭐👍🏽"), "👍🏽", "with its skin tone");
            assert_eq!(last_symbol("💼🖥️"), "🖥️", "with its variation selector");
            assert_eq!(last_symbol("🚀🇮🇳"), "🇮🇳", "a flag is two letters");
            assert_eq!(last_symbol(""), "");
        }

        #[test]
        fn showcase_settings_has_valid_sample_devices_isolated_from_user_config() {
            let s = showcase_settings();
            assert!(!s.devices.is_empty());
            assert!(s.devices.iter().all(|d| d.peer.starts_with("showcase-") && !d.name.is_empty()));
        }

        #[test]
        fn pump_gate_isolates_classic_backpressure_from_ble_and_recovers() {
            // BLE ReadyToUpdate backlog must NOT freeze Classic devices:
            assert!(!should_skip_pump_target(true, true, None, 100.0));
            assert!(should_skip_pump_target(false, true, None, 100.0));

            // Classic backpressure only pauses that target briefly and recovers at deadline:
            let deadline = Some(100.0 + CLASSIC_BUSY_RETRY_MS);
            assert!(should_skip_pump_target(true, false, deadline, 105.0));
            assert!(!should_skip_pump_target(true, false, deadline, 100.0 + CLASSIC_BUSY_RETRY_MS));
            // Classic pause must NEVER block BLE targets:
            assert!(!should_skip_pump_target(false, false, deadline, 105.0));
        }
    }
}

/// `onecursor bench-fx`: plays every crossing animation (arrival + exit) at the right
/// edge of the main display, then reports process CPU time and memory footprint at
/// the end of the run and again after 4 s idle. Used to measure optimisations.
#[cfg(target_os = "macos")]
mod bench {
    #[repr(C)]
    #[derive(Default)]
    struct Timeval {
        sec: i64,
        usec: i32,
    }
    #[repr(C)]
    #[derive(Default)]
    struct Rusage {
        utime: Timeval,
        stime: Timeval,
        rest: [i64; 14],
    }
    unsafe extern "C" {
        fn getrusage(who: i32, usage: *mut Rusage) -> i32;
    }

    #[repr(C)]
    struct TaskVmInfo {
        virtual_size: u64,
        region_count: i32,
        page_size: i32,
        rest: [u64; 16],
        phys_footprint: u64,
    }
    unsafe extern "C" {
        static mach_task_self_: u32;
        fn task_info(task: u32, flavor: i32, info: *mut TaskVmInfo, count: *mut u32) -> i32;
    }

    /// Physical footprint in MB (what Activity Monitor shows as Memory), cheaply.
    pub fn footprint_now_mb() -> f64 {
        const TASK_VM_INFO: i32 = 22;
        let mut info = TaskVmInfo { virtual_size: 0, region_count: 0, page_size: 0, rest: [0; 16], phys_footprint: 0 };
        let mut count = (std::mem::size_of::<TaskVmInfo>() / 4) as u32;
        let ok = unsafe { task_info(mach_task_self_, TASK_VM_INFO, &mut info, &mut count) } == 0;
        if ok { info.phys_footprint as f64 / (1024.0 * 1024.0) } else { 0.0 }
    }

    /// User + system CPU seconds used by this process so far.
    pub fn cpu_seconds() -> f64 {
        let mut r = Rusage::default();
        unsafe { getrusage(0, &mut r) };
        let t = |tv: &Timeval| tv.sec as f64 + tv.usec as f64 / 1e6;
        t(&r.utime) + t(&r.stime)
    }

    /// Physical footprint in MB, via the system `footprint` tool.
    pub fn footprint_mb() -> String {
        let out = std::process::Command::new("footprint").arg(std::process::id().to_string()).output();
        out.ok()
            .and_then(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .find(|l| l.contains("Footprint:"))
                    .and_then(|l| l.split("Footprint:").nth(1).map(|s| s.trim().split(" (").next().unwrap_or("").to_string()))
            })
            .unwrap_or_else(|| "?".into())
    }
}

#[cfg(target_os = "macos")]
fn bench_fx(mtm: objc2_foundation::MainThreadMarker) {
    use oc_engine::{Point, Side};
    use oc_macos::feedback::{Animator, Look, Style};
    use oc_macos::{cursor, runloop, ui};
    use std::rc::Rc;
    use std::time::Instant;

    let anim = Rc::new(Animator::new(mtm));
    let d = cursor::displays().into_iter().next().unwrap_or(oc_engine::Rect::new(0.0, 0.0, 1440.0, 900.0));
    let at = Point::new(d.max_x() - 1.0, d.y + d.h / 2.0);
    let all = [Style::PortalGlow, Style::ElasticMembrane, Style::VelocitySparks, Style::SonarRipple, Style::EdgeLaserSweep];
    let only = std::env::args().nth(2).and_then(|n| n.parse::<usize>().ok()).and_then(|i| all.get(i).copied());
    let styles: Vec<Style> = match only {
        Some(s) => vec![s; 5],
        None => all.to_vec(),
    };
    let rgb = oc_config::Accent::Cyan.rgb();
    println!("bench-fx: {} styles × (arrival + exit) × 3 rounds at the right edge…", styles.len());
    println!("  footprint before: {}", bench::footprint_mb());
    let cpu0 = bench::cpu_seconds();
    let t0 = Instant::now();
    let mut delay = 0.2;
    for _round in 0..3 {
        for &style in &styles {
            for leaving in [false, true] {
                let a = anim.clone();
                let look = Look { style, rgb, intensity: 1.0 };
                runloop::after(delay, move || a.cross(look, at, d, Side::Right, leaving, 1100.0));
                delay += 0.55;
            }
        }
    }
    let end_anim = delay + 1.2;
    runloop::after(end_anim, move || {
        let cpu = bench::cpu_seconds() - cpu0;
        let wall = t0.elapsed().as_secs_f64();
        println!("  animating: {wall:.1} s wall, {cpu:.2} s CPU → {:.1}% of one core", 100.0 * cpu / wall);
        println!("  footprint right after: {}", bench::footprint_mb());
    });
    let a2 = anim.clone();
    runloop::after(end_anim + 4.0, move || {
        let _keep = &a2;
        println!("  footprint after 4 s idle: {}", bench::footprint_mb());
        ui::quit(mtm);
    });
    ui::run_application(mtm);
}
