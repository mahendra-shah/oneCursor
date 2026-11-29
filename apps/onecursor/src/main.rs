//! oneCursor (macOS host).
//!
//!   onecursor                 menu-bar app: edge-warp to every paired device (default)
//!   onecursor doctor          permissions, Bluetooth authorization, displays, devices
//!   onecursor advertise       publish the HID peripheral and log what hosts do
//!   onecursor demo            after a host subscribes: pointer square + typing
//!
//! Everything runs on the main run loop: tap callbacks, CoreBluetooth delegate
//! callbacks, menu actions and timers are serialized, so the engine needs no locks.

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("This build only has the macOS backend. Windows/Linux backends come next (see SPEC.md §10).");
    std::process::exit(2);
}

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
    use oc_config::{Accent, Animation, DeviceKind, Edge, SPANS, Settings, TvControl};
    use oc_engine::{Command, Config, Engine, Point, Rect, Scheduler, TargetId, Verdict};
    use oc_hid::descriptor::Topology;
    use oc_hid::keymap::us_ascii_to_usage;
    use oc_hid::usage::key;
    use oc_hid::{KeyboardReport, Report};
    use oc_macos::cursor::{self, CursorControl};
    use oc_macos::feedback::{self, Animator, Look, Style};
    use oc_macos::peripheral::{HidPeripheral, PeripheralConfig, PeripheralEvent, SendResult};
    use oc_macos::login::{self, LoginItem};
    use oc_macos::perms;
    use oc_macos::runloop::{self, Timer};
    use oc_macos::tap::{EventTap, TapMessage};
    use oc_macos::form::{Control, FormRow, FormWindow};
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
    const SIZES: [f64; 6] = [0.5, 0.75, 1.0, 1.25, 1.5, 2.0];
    /// The seam starts glowing when the pointer is this close to a device edge.
    const PROXIMITY_PX: f64 = 110.0;
    const A_PAUSE: u32 = 23;
    const A_HELP: u32 = 24;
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

    const HELP: &str = "Keep oneCursor running: it shows up in Bluetooth as \"oneCursor\".\n\n\
On the device, open its Bluetooth settings and pair with oneCursor:\n\
• iPhone / iPad: Settings › Bluetooth (it is listed under this Mac's name, not \"oneCursor\")\n\
• Android: Settings › Connected devices › Pair new device\n\
• Android TV / Airtel Xstream: Settings › Remotes & Accessories › Add accessory\n\n\
Accept the pairing on both sides. oneCursor then asks what the device is and which edge of this screen leads to it.\n\n\
iPhone: the pointer needs Settings › Accessibility › Touch › AssistiveTouch.\n\n\
Shortcuts: Ctrl+Option+1…9 jumps to device 1…9 (same again to come back), Ctrl+Option+W toggles the last device, Left-Ctrl ×3 always returns to this Mac.";

    /// Work that must run outside the app borrow (modal alerts, quitting).
    enum Deferred {
        PromptNewDevice(TargetId),
        Info(String, String),
        OpenLog,
        OpenSettings,
        Quit,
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

    struct App {
        mode: Mode,
        t0: Instant,
        periph: HidPeripheral,
        engine: Engine,
        scheds: BTreeMap<TargetId, Scheduler>,
        route: Option<TargetId>,
        cursor: CursorControl,
        anim: Animator,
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
        ready: BTreeSet<TargetId>,
        settings: Settings,
        settings_path: PathBuf,
        log_path: PathBuf,
        interval_ms: f64,
        prompts: VecDeque<TargetId>,
        prompt_open: bool,
        demo: VecDeque<(f64, Command)>,
        demo_due: Option<f64>,
        demo_repeat_ms: f64,
        demo_text: String,
        demo_ready: bool,
        stats: Stats,
        shutdown_at: Option<f64>,
        last_display_refresh: f64,
        last_stats_log: f64,
    }

    thread_local! {
        static APP: RefCell<Option<App>> = const { RefCell::new(None) };
        static DEFERRED: RefCell<VecDeque<PeripheralEvent>> = const { RefCell::new(VecDeque::new()) };
        static FLUSH: RefCell<Option<Timer>> = const { RefCell::new(None) };
        static MENU: RefCell<Option<StatusMenu>> = const { RefCell::new(None) };
        static SETTINGS_WIN: RefCell<Option<FormWindow>> = const { RefCell::new(None) };
    }

    fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
        APP.with(|cell| {
            let mut g = cell.try_borrow_mut().ok()?;
            g.as_mut().map(f)
        })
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

    fn set_icon(symbol: &str, tooltip: &str) {
        MENU.with(|m| {
            if let Some(m) = m.borrow().as_ref() {
                m.set_icon(symbol, tooltip);
            }
        });
    }

    fn dispatch_peripheral(ev: PeripheralEvent) {
        // Delegate callbacks can re-enter while the app is mid-send; defer those.
        if with_app(|a| a.on_peripheral(ev.clone())).is_none() {
            DEFERRED.with(|d| d.borrow_mut().push_back(ev));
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
            Deferred::PromptNewDevice(id) => prompt_new_device(mtm, id),
            Deferred::Info(title, msg) => ui::info(mtm, &title, &msg),
            Deferred::OpenSettings => open_settings(mtm),
            Deferred::OpenLog => {
                let p = with_app(|a| a.log_path.clone()).unwrap_or_else(default_log_path);
                let _ = std::process::Command::new("open").arg(p).spawn();
            }
            Deferred::Quit => ui::quit(mtm),
        }
    }

    fn open_settings(mtm: MainThreadMarker) {
        let Some(rows) = with_app(|a| a.settings_rows()) else { return };
        SETTINGS_WIN.with(|w| {
            let mut w = w.borrow_mut();
            let win = w.get_or_insert_with(|| {
                FormWindow::new(mtm, "oneCursor Settings", move |t, v| {
                    if let Some(Some(d)) = with_app(|a| a.on_form(t, v)) {
                        run_deferred(mtm, d);
                    }
                    runloop::after(0.0, refresh_settings);
                })
            });
            win.show(&rows);
        });
    }

    /// Re-render the Settings window from current state, if it is open.
    fn refresh_settings() {
        let visible = SETTINGS_WIN.with(|w| w.borrow().as_ref().is_some_and(FormWindow::is_visible));
        if !visible {
            return;
        }
        if let Some(rows) = with_app(|a| a.settings_rows()) {
            SETTINGS_WIN.with(|w| {
                if let Some(win) = w.borrow().as_ref() {
                    win.render(&rows);
                }
            });
        }
    }

    fn prompt_new_device(mtm: MainThreadMarker, id: TargetId) {
        let kinds: Vec<&str> = DeviceKind::ALL.iter().map(|k| k.label()).collect();
        let known = with_app(|a| a.settings.devices.iter().filter(|d| d.id != id).map(|d| d.name.clone()).collect::<Vec<_>>())
            .unwrap_or_default();
        let others = if known.is_empty() { String::new() } else { format!("\n\nAlready set up: {}.", known.join(", ")) };
        let k = ui::ask(
            mtm,
            "A device connected to oneCursor for the first time",
            &format!(
                "Bluetooth doesn't tell oneCursor the device's name. It is the device that just paired — \
                 or one that was paired before and reconnected (its Bluetooth settings show “oneCursor — Connected”).\n\n\
                 What kind of device is it? You can change this later from the oneCursor menu-bar icon.{others}"
            ),
            &kinds,
        );
        let edges: Vec<&str> = EDGES.iter().map(|e| e.label()).collect();
        let e = ui::ask(
            mtm,
            "Where is it?",
            "Which edge of this screen should lead to it?\nPush the pointer past that edge to start controlling it.",
            &edges,
        );
        let kind = DeviceKind::ALL[k.min(DeviceKind::ALL.len() - 1)];
        let edge = EDGES[e.min(EDGES.len() - 1)];
        let tip = with_app(|a| a.configure_new_device(id, kind, edge)).flatten();
        if let Some((title, msg)) = tip {
            ui::info(mtm, &title, &msg);
        }
        with_app(|a| a.prompt_open = false);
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

        fn save(&self) {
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
            let targets = self.settings.targets();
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
            runloop::after(0.0, refresh_settings);
            if self.mode != Mode::App {
                return;
            }
            if self.settings.paused {
                set_icon("pause.circle", "oneCursor — paused");
            } else if let Some(t) = self.engine.active_target() {
                set_icon("cursorarrow.motionlines", &format!("oneCursor — controlling {}", self.name_of(t)));
            } else {
                set_icon("cursorarrow.rays", &format!("oneCursor — {} connected", self.ready.len()));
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
                PeripheralEvent::Read { characteristic, offset } => {
                    log!("host read {characteristic} (offset {offset})");
                }
                PeripheralEvent::Write { characteristic: "keyboard_output", value } => {
                    let leds = value.first().copied().unwrap_or(0);
                    log!("host wrote keyboard LEDs = {leds:#04x} (caps lock {})", if leds & 2 != 0 { "ON" } else { "off" });
                }
                PeripheralEvent::Write { characteristic, value } => log!("host wrote {characteristic} = {value:02x?}"),
                PeripheralEvent::State(s) => log!("bluetooth: {s}"),
                PeripheralEvent::ServiceAdded { name, error: None } => log!("service added: {name} ✓"),
                PeripheralEvent::ServiceAdded { name, error: Some(e) } => log!("service FAILED: {name}: {e}"),
                PeripheralEvent::ServiceBuildFailed { name, reason } => log!("characteristic build FAILED: {name}: {reason}"),
                PeripheralEvent::AdvertisingStarted { error: None } => log!("advertising as \"oneCursor\" ✓"),
                PeripheralEvent::AdvertisingStarted { error: Some(e) } => log!("advertising FAILED: {e}"),
                PeripheralEvent::Subscribed { central, characteristic, max_update_len } => {
                    log!("host {} subscribed {characteristic} (max update {max_update_len} B)", short(central))
                }
                PeripheralEvent::Unsubscribed { central, characteristic } => {
                    log!("host {} unsubscribed {characteristic}", short(central))
                }
            }
            match ev {
                PeripheralEvent::Subscribed { central, .. } => {
                    if self.mode == Mode::App && self.settings.by_peer(&central).is_none() {
                        let id = self.settings.register(&central);
                        log!("new device {} registered as #{id}", short(&central));
                        self.save();
                        self.sync_targets();
                        self.prompts.push_back(id);
                    }
                    self.update_link_for(&central);
                }
                PeripheralEvent::Unsubscribed { central, .. } => self.update_link_for(&central),
                _ => {}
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
        }

        fn configure_new_device(&mut self, id: TargetId, kind: DeviceKind, edge: Edge) -> Option<(String, String)> {
            self.settings.set_kind(id, kind);
            self.settings.set_edge(id, edge);
            self.save();
            self.sync_targets();
            let name = self.name_of(id);
            log!("{name}: {} on the {} edge", kind.label(), edge.label());
            let side = edge.label().to_lowercase();
            let tip = match kind {
                DeviceKind::Iphone => format!(
                    "Push the pointer past the {side} edge of this screen to control your iPhone.\n\n\
                     The pointer appears only with Settings › Accessibility › Touch › AssistiveTouch turned on."
                ),
                DeviceKind::AndroidTv => format!(
                    "Push past the {side} edge to control the TV.\n\n\
                     Right-click = Back, middle-click = Home, media keys work.\n\
                     If the TV shows no pointer, switch to “Remote-style (D-pad)” in the menu: then the mouse moves the selection, \
                     click selects, and a quick flick toward this screen comes back."
                ),
                _ => format!("Push the pointer past the {side} edge of this screen to control {name}."),
            };
            Some((format!("{name} is set up"), tip))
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
                                log!(
                                    "session: {secs:.1} s on device, CPU {:.1}% of one core, flush timer {:.0} wakeups/s, latency {}",
                                    100.0 * cpu / secs,
                                    (self.flush_ticks - ticks0) as f64 / secs,
                                    self.latency_summary()
                                );
                            }
                        }
                        log!("← back from {} ({reason:?})", self.name_of(target));
                        self.cross_feedback(false, restore, target);
                        self.update_icon();
                    }
                    Command::SwitchRemote { from, to } => {
                        // Straight from one device to the next (chained placement); the Mac
                        // cursor stays parked. Releases for `from` were queued just before.
                        self.route = Some(to);
                        log!("→ {} (from {})", self.name_of(to), self.name_of(from));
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
            if !self.busy {
                for s in self.scheds.values() {
                    if let Some(t) = s.next_due(now) {
                        at(t);
                    }
                }
            }
            if let Some(d) = self.demo_due {
                at(d);
            }
            if let Some((t, _)) = self.demo.front() {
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
            let look = self.look();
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

        fn look(&self) -> Look {
            let f = &self.settings.feedback;
            Look { style: style_of(f.animation), rgb: f.accent.rgb(), intensity: f.intensity }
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
                        let side = dev.edge.side();
                        let dist = match side {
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
            if near.is_none() && !self.prox_on {
                return;
            }
            self.prox_on = near.is_some();
            let first = self.prox_pending.replace(near).is_none() && !self.prox_scheduled;
            if first {
                self.prox_scheduled = true;
                let rgb = self.settings.feedback.accent.rgb();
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
            let look = self.look();
            let pos = cursor::cursor_position();
            let d = display_at(pos);
            let at = Point::new(d.max_x() - 1.0, d.y + d.h / 2.0);
            // Deferred: this runs inside a menu action that holds the app borrow.
            // Full arrival effect first, then the subtler exit variant.
            runloop::after(0.0, move || play_crossing(look, at, oc_engine::Side::Right, false, 1100.0));
            runloop::after(1.15, move || play_crossing(look, at, oc_engine::Side::Right, true, 1100.0));
        }

        fn pump(&mut self) {
            if self.busy {
                return;
            }
            let now = self.now();
            for (&tid, sched) in self.scheds.iter_mut() {
                let peer = if tid == BROADCAST { None } else { self.settings.by_id(tid).map(|d| d.peer.clone()) };
                if tid != BROADCAST && peer.is_none() {
                    sched.clear();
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
                            self.busy = true;
                            self.stats.busy += 1;
                            return;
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
            self.pump();
            self.reschedule();
        }

        fn on_tap(&mut self, msg: TapMessage) -> bool {
            if self.settings.paused || self.shutdown_at.is_some() {
                return false;
            }
            match msg {
                TapMessage::Gesture { .. } => {
                    let remote = self.engine.is_remote();
                    if remote {
                        self.stats.gestures_blocked += 1;
                    }
                    remote
                }
                TapMessage::ReEnabled { by_timeout } => {
                    log!("event tap was disabled by macOS ({}) — re-enabled", if by_timeout { "timeout" } else { "user input" });
                    false
                }
                TapMessage::Input(i) => {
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

        /// The Settings window, as data (rendered by `oc_macos::form`).
        fn settings_rows(&self) -> Vec<FormRow> {
            let mut rows = vec![FormRow::Heading("Devices".into())];
            if self.settings.devices.is_empty() {
                rows.push(FormRow::Note("No devices yet. Pair from the device's own Bluetooth settings (see “How to add a device”).".into()));
            }
            let active = self.engine.active_target();
            for (n, d) in self.settings.devices.iter().enumerate() {
                let linked = self.engine.is_linked(d.id);
                let dot = if active == Some(d.id) { "▶︎" } else if linked { "●" } else { "○" };
                let shortcut = if n < 9 { format!("  ⌃⌥{}", n + 1) } else { String::new() };
                let mut row = vec![
                    Control::Label { text: format!("{dot} {}{shortcut}", d.name), bold: true },
                    Control::Popup {
                        items: DeviceKind::ALL.iter().map(|k| k.label().to_string()).collect(),
                        selected: DeviceKind::ALL.iter().position(|k| *k == d.kind).unwrap_or(0),
                        tag: tag(A_KIND, d.id, 0),
                    },
                    Control::Segmented {
                        labels: EDGES.iter().map(|e| e.label().to_string()).collect(),
                        selected: EDGES.iter().position(|e| *e == d.edge).unwrap_or(0),
                        tag: tag(A_EDGE, d.id, 0),
                    },
                    Control::Popup {
                        items: SPEEDS.iter().map(|s| format!("Speed {s}×")).collect(),
                        selected: SPEEDS.iter().position(|s| (d.speed - s).abs() < 1e-6).unwrap_or(2),
                        tag: tag(A_SPEED, d.id, 0),
                    },
                    Control::Check { title: "Reverse scroll".into(), on: d.invert_scroll, tag: tag(A_SCROLL, d.id, 0) },
                ];
                if d.is_ios() {
                    row.push(Control::Check { title: "Landscape".into(), on: d.landscape, tag: tag(A_LANDSCAPE, d.id, 0) });
                }
                row.push(Control::Button { title: "Forget".into(), tag: tag(A_FORGET, d.id, 0) });
                rows.push(FormRow::Row(row));
                let candidates = self.settings.attach_candidates(d.id);
                let mut beside = vec!["Beside this Mac".to_string()];
                beside.extend(candidates.iter().filter_map(|c| self.settings.by_id(*c)).map(|p| format!("Beside {}", p.name)));
                rows.push(FormRow::Row(vec![
                    Control::Label { text: "      Position".into(), bold: false },
                    Control::Popup {
                        items: beside,
                        selected: d.parent.and_then(|p| candidates.iter().position(|c| *c == p)).map_or(0, |i| i + 1),
                        tag: tag(A_ATTACH, d.id, 0),
                    },
                    Control::Popup {
                        items: SPANS.iter().map(|s| d.edge.span_label(*s)).collect(),
                        selected: SPANS.iter().position(|s| *s == d.span).unwrap_or(0),
                        tag: tag(A_SPAN, d.id, 0),
                    },
                ]));
                if d.kind == DeviceKind::AndroidTv {
                    rows.push(FormRow::Row(vec![
                        Control::Label { text: "      TV control".into(), bold: false },
                        Control::Segmented {
                            labels: vec!["Mouse pointer".into(), "Remote-style (D-pad)".into()],
                            selected: usize::from(d.tv_control == TvControl::Dpad),
                            tag: tag(A_TV, d.id, 0),
                        },
                    ]));
                }
            }
            let f = &self.settings.feedback;
            rows.push(FormRow::Heading("Crossing animation".into()));
            rows.push(FormRow::Row(vec![
                Control::Check { title: "Animate crossings".into(), on: f.glow, tag: tag(A_GLOW, 0, 0) },
                Control::Popup {
                    items: Animation::ALL.iter().map(|a| a.label().to_string()).collect(),
                    selected: Animation::ALL.iter().position(|a| *a == f.animation).unwrap_or(0),
                    tag: tag(A_STYLE, 0, 0),
                },
                Control::Popup {
                    items: Accent::ALL.iter().map(|a| a.label().to_string()).collect(),
                    selected: Accent::ALL.iter().position(|a| *a == f.accent).unwrap_or(0),
                    tag: tag(A_ACCENT, 0, 0),
                },
                Control::Label { text: "Size".into(), bold: false },
                Control::Slider {
                    min: 0.0,
                    max: (SIZES.len() - 1) as f64,
                    value: SIZES.iter().position(|s| (f.intensity - s).abs() < 1e-6).unwrap_or(2) as f64,
                    ticks: SIZES.len(),
                    tag: tag(A_SIZE, 0, 0),
                },
                Control::Label { text: format!("{}×", f.intensity), bold: false },
                Control::Button { title: "Preview".into(), tag: tag(A_PREVIEW, 0, 0) },
            ]));
            rows.push(FormRow::Heading("Feedback".into()));
            rows.push(FormRow::Row(vec![
                Control::Check { title: "Sound".into(), on: f.sound, tag: tag(A_SOUND, 0, 0) },
                Control::Check { title: "Trackpad haptic".into(), on: f.haptic, tag: tag(A_HAPTIC, 0, 0) },
            ]));
            rows.push(FormRow::Heading("General".into()));
            rows.push(FormRow::Row(vec![
                Control::Check { title: "Open at login".into(), on: login::state() != LoginItem::Off, tag: tag(A_LOGIN, 0, 0) },
                Control::Check { title: "Pause oneCursor".into(), on: self.settings.paused, tag: tag(A_PAUSE, 0, 0) },
            ]));
            rows.push(FormRow::Row(vec![
                Control::Button { title: "How to add a device…".into(), tag: tag(A_HELP, 0, 0) },
                Control::Button { title: "Diagnostics…".into(), tag: tag(A_DOCTOR, 0, 0) },
                Control::Button { title: "Open log".into(), tag: tag(A_LOG, 0, 0) },
            ]));
            rows.push(FormRow::Note(
                "Shortcuts: ⌃⌥1…9 jump to a device (same again to come back) · ⌃⌥W toggles the last device · Left-Ctrl ×3 always returns to this Mac".into(),
            ));
            rows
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
                    self.reconfigure(id, |s| s.forget(id));
                    return Some(Deferred::Info(
                        format!("{name} forgotten"),
                        "To remove the Bluetooth pairing too, choose “Forget This Device” in the device's Bluetooth settings.".into(),
                    ));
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
                A_HELP => return Some(Deferred::Info("Add a device".into(), HELP.into())),
                A_DOCTOR => return Some(Deferred::Info("oneCursor diagnostics".into(), self.doctor_text())),
                A_LOG => return Some(Deferred::OpenLog),
                A_QUIT => self.begin_shutdown("quit from menu"),
                A_SETTINGS => return Some(Deferred::OpenSettings),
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
            } else if let Some(t) = active {
                format!("controlling {}", self.name_of(t))
            } else if self.ready.is_empty() {
                "waiting for devices".to_string()
            } else {
                format!("{} connected", self.ready.len())
            };
            let mut v = vec![MenuEntry::Title(format!("oneCursor — {status}")), MenuEntry::Separator];
            v.push(MenuEntry::item("Settings…", tag(A_SETTINGS, 0, 0)));
            v.push(MenuEntry::Separator);
            if self.settings.devices.is_empty() {
                v.push(MenuEntry::Title("No devices yet. Pair from the device's Bluetooth settings.".into()));
            }
            for (n, d) in self.settings.devices.iter().enumerate() {
                let linked = self.engine.is_linked(d.id);
                let shortcut = if n < 9 { format!("   ⌃⌥{}", n + 1) } else { String::new() };
                let dot = if active == Some(d.id) { "▶︎" } else if linked { "●" } else { "○" };
                let mut sub = vec![
                    MenuEntry::Title(format!("{} · {}", d.kind.label(), if linked { "connected" } else { "not connected" })),
                    MenuEntry::Item {
                        title: "Control now".into(),
                        tag: tag(A_CONTROL, d.id, 0),
                        checked: false,
                        enabled: linked && !self.settings.paused,
                    },
                    MenuEntry::Separator,
                    MenuEntry::Submenu {
                        title: "Position".into(),
                        entries: {
                            let mut p: Vec<MenuEntry> = EDGES
                                .iter()
                                .enumerate()
                                .map(|(i, e)| MenuEntry::check(format!("{} edge", e.label()), tag(A_EDGE, d.id, i), d.edge == *e))
                                .collect();
                            p.push(MenuEntry::Separator);
                            p.extend(
                                SPANS
                                    .iter()
                                    .enumerate()
                                    .map(|(i, s)| MenuEntry::check(d.edge.span_label(*s), tag(A_SPAN, d.id, i), d.span == *s)),
                            );
                            p.push(MenuEntry::Separator);
                            p.push(MenuEntry::check("Beside this Mac", tag(A_ATTACH, d.id, 0), d.parent.is_none()));
                            for (i, c) in self.settings.attach_candidates(d.id).iter().enumerate() {
                                if let Some(pd) = self.settings.by_id(*c) {
                                    p.push(MenuEntry::check(format!("Beside {}", pd.name), tag(A_ATTACH, d.id, i + 1), d.parent == Some(*c)));
                                }
                            }
                            p
                        },
                    },
                    MenuEntry::Submenu {
                        title: "Device type".into(),
                        entries: DeviceKind::ALL
                            .iter()
                            .enumerate()
                            .map(|(i, k)| MenuEntry::check(k.label(), tag(A_KIND, d.id, i), d.kind == *k))
                            .collect(),
                    },
                ];
                if d.kind == DeviceKind::AndroidTv {
                    sub.push(MenuEntry::Submenu {
                        title: "TV control".into(),
                        entries: vec![
                            MenuEntry::check("Mouse pointer", tag(A_TV, d.id, 0), d.tv_control == TvControl::Pointer),
                            MenuEntry::check("Remote-style (D-pad)", tag(A_TV, d.id, 1), d.tv_control == TvControl::Dpad),
                        ],
                    });
                }
                if d.is_ios() {
                    sub.push(MenuEntry::check("Landscape", tag(A_LANDSCAPE, d.id, 0), d.landscape));
                }
                sub.push(MenuEntry::Submenu {
                    title: "Pointer speed".into(),
                    entries: SPEEDS
                        .iter()
                        .enumerate()
                        .map(|(i, s)| MenuEntry::check(format!("{s}×"), tag(A_SPEED, d.id, i), (d.speed - s).abs() < 1e-6))
                        .collect(),
                });
                sub.push(MenuEntry::check("Reverse scrolling", tag(A_SCROLL, d.id, 0), d.invert_scroll));
                sub.push(MenuEntry::Separator);
                sub.push(MenuEntry::item("Forget this device", tag(A_FORGET, d.id, 0)));
                v.push(MenuEntry::Submenu {
                    title: format!("{dot} {} — {}{shortcut}", d.name, self.settings.placement_label(d)),
                    entries: sub,
                });
            }
            v.push(MenuEntry::Separator);
            v.push(MenuEntry::item("How to add a device…", tag(A_HELP, 0, 0)));
            let f = &self.settings.feedback;
            v.push(MenuEntry::Submenu {
                title: "Crossing feedback".into(),
                entries: vec![
                    MenuEntry::check("Crossing animation", tag(A_GLOW, 0, 0), f.glow),
                    MenuEntry::Submenu {
                        title: format!("Animation style: {}", f.animation.label()),
                        entries: Animation::ALL
                            .iter()
                            .enumerate()
                            .map(|(i, a)| MenuEntry::check(a.label(), tag(A_STYLE, 0, i), f.animation == *a))
                            .collect(),
                    },
                    MenuEntry::Submenu {
                        title: format!("Colour: {}", f.accent.label()),
                        entries: Accent::ALL
                            .iter()
                            .enumerate()
                            .map(|(i, a)| MenuEntry::check(a.label(), tag(A_ACCENT, 0, i), f.accent == *a))
                            .collect(),
                    },
                    MenuEntry::Submenu {
                        title: format!("Size: {}×", f.intensity),
                        entries: SIZES
                            .iter()
                            .enumerate()
                            .map(|(i, s)| MenuEntry::check(format!("{s}×"), tag(A_SIZE, 0, i), (f.intensity - s).abs() < 1e-6))
                            .collect(),
                    },
                    MenuEntry::item("Preview animation", tag(A_PREVIEW, 0, 0)),
                    MenuEntry::Separator,
                    MenuEntry::check("Sound", tag(A_SOUND, 0, 0), f.sound),
                    MenuEntry::check("Trackpad haptic", tag(A_HAPTIC, 0, 0), f.haptic),
                ],
            });
            v.push(MenuEntry::check("Pause oneCursor", tag(A_PAUSE, 0, 0), self.settings.paused));
            v.push(match login::state() {
                LoginItem::On => MenuEntry::check("Open at login", tag(A_LOGIN, 0, 0), true),
                LoginItem::Off => MenuEntry::check("Open at login", tag(A_LOGIN, 0, 0), false),
                LoginItem::NeedsApproval => MenuEntry::check("Open at login (approve in System Settings)", tag(A_LOGIN, 0, 0), true),
            });
            v.push(MenuEntry::Separator);
            v.push(MenuEntry::item("Permissions & diagnostics…", tag(A_DOCTOR, 0, 0)));
            v.push(MenuEntry::item("Open log", tag(A_LOG, 0, 0)));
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
                s.push_str(&format!(
                    "  {} — {}, {}, {}\n",
                    d.name,
                    d.kind.label(),
                    self.settings.placement_label(d),
                    if self.engine.is_linked(d.id) { "connected" } else { "not connected" }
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
            if self.engine.is_remote() && perms::secure_input_enabled() {
                log!("secure input is active (password field?) — returning to this Mac so keys can't leak");
                self.run_engine(|e, now, out| e.suspend(now, out));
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
            if !self.prompt_open
                && let Some(id) = self.prompts.pop_front()
                    && self.settings.by_id(id).is_some() {
                        self.prompt_open = true;
                        return Some(Deferred::PromptNewDevice(id));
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

    fn play_crossing(look: Look, at: Point, edge: oc_engine::Side, leaving: bool, speed: f64) {
        let display = display_at(at);
        with_app(|a| a.anim.cross(look, at, display, edge, leaving, speed));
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
        s.push_str(&format!("Secure input active: {}\n", perms::secure_input_enabled()));
        for (i, d) in cursor::displays().iter().enumerate() {
            s.push_str(&format!("Display {i}: {:.0}×{:.0} at ({:.0},{:.0})\n", d.w, d.h, d.x, d.y));
        }
        s
    }

    pub fn main() {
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
                    log!("another oneCursor is already running — this copy exits");
                    eprintln!("oneCursor is already running (see the menu bar).");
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
        log!(
            "oneCursor {} — {:?} mode, {} known device(s), layout {:?}",
            env!("CARGO_PKG_VERSION"),
            o.mode,
            settings.devices.len(),
            o.layout
        );
        runloop::install_signal_flag();
        cursor::disable_warp_suppression();

        let periph = HidPeripheral::new(
            mtm,
            PeripheralConfig { local_name: "oneCursor".into(), topology: o.layout, include_device_info: true, include_battery: true },
            dispatch_peripheral,
        );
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
                ready: BTreeSet::new(),
                settings,
                settings_path,
                log_path: log_path.clone(),
                interval_ms: o.interval_ms,
                prompts: VecDeque::new(),
                prompt_open: false,
                demo: VecDeque::new(),
                demo_due: None,
                demo_repeat_ms: o.repeat_s * 1000.0,
                demo_text: o.text.clone(),
                demo_ready: false,
                stats: Stats::default(),
                shutdown_at: None,
                last_display_refresh: 0.0,
                last_stats_log: 0.0,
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
        let _tap = match EventTap::install(|m| with_app(|a| a.on_tap(m)).unwrap_or(false)) {
            Ok(t) => {
                log!("input capture on — push past a device's edge, Ctrl+Option+W toggles, Left-Ctrl ×3 = emergency return");
                Some(t)
            }
            Err(_) => {
                log!("input capture DENIED: grant oneCursor Accessibility + Input Monitoring, then relaunch");
                runloop::after(0.5, move || {
                    ui::info(
                        mtm,
                        "oneCursor needs two permissions",
                        "Open System Settings › Privacy & Security and turn on oneCursor under both Accessibility and Input Monitoring, then relaunch oneCursor.\n\nDevices can still pair in the meantime.",
                    );
                });
                None
            }
        };

        ui::run_application(mtm);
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
