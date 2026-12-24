//! The oneCursor window, app side: builds the window's `Model` from settings and
//! live state, and handles its `Event`s.
//!
//! One place for each thing: Arrange has every device with its settings; Effects,
//! Shortcuts, Settings and Help have the rest. What is wrong with Bluetooth is decided
//! once ([`App::health`]) and said the same way everywhere.
//!
//! Builders run on the core thread, sometimes from inside an input hook callback
//! (a crossing updates the window): nothing here may block.

use super::super::Done;
use super::store::{SIZES_PCT, ThemeChoice};
use super::{
    A_ACCENT, A_ADD_DONE, A_ADD_KIND, A_ATTACH, A_CONNECT_SOUND, A_CONTROL, A_DEV_COLOUR, A_DOCTOR, A_EDGE, A_EMOJI, A_FORGET, A_GAMES, A_GLOW, A_KEYBOARD,
    A_KEYS, A_KIND, A_LANDSCAPE, A_LAYOUT, A_LAYOUT_DELETE, A_LAYOUT_NEW, A_LAYOUT_RENAME, A_LAYOUT_USE, A_LICENCES, A_LOG, A_LOGIN, A_NAME, A_OPEN_BT, A_PAIR,
    A_PAUSE, A_PREVIEW, A_PRIVACY, A_QUIT, A_REFRESH_BT, A_REPORT, A_SAME, A_SCROLL, A_SEE, A_SELECT, A_SHOW_DEV, A_SHOW_OFFLINE, A_SHOWWIN, A_SIZE, A_SOUND,
    A_SPAN, A_SPEED, A_STYLE, A_SYMBOL, A_SYMBOL_PICK, A_SYMBOLS, A_TEXT_SIZE, A_THEME, A_TOUCH_DONE, A_TOUCHPAD_SETTINGS, A_TV, A_USE_EDGE, A_WEBSITE,
    A_WELCOME, App, EDGES, SIZES, SPEEDS, ToUi, layout_of, tag, untag,
};
use oc_config::{Accent, Animation, Device, DeviceKind, Edge, SPANS, Settings, TvControl};
use oc_engine::TargetId;
use oc_hid::descriptor::Topology;
use oc_windows::arrange::{Event, Meter, Model, Page, Shape, Tile, device_color};
use oc_windows::peripheral::{AdapterInfo, Air};
use oc_windows::sheet::{Block, Ctl, Field, Look, Tone};
use oc_windows::system;
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};

/// What "Add a device" has steps for: the name, a line about it, and what it becomes
/// when its Bluetooth name doesn't say. No TV: Android TV and Google TV only list
/// remotes and keyboards by Bluetooth class, and a PC's class is "computer"
/// (docs/compat-matrix.md, T1–T3).
pub const ADD_KINDS: [(&str, &str, Option<DeviceKind>); 4] = [
    ("iPhone or iPad", "iOS or iPadOS 14 and later", Some(DeviceKind::Iphone)),
    ("Android phone or tablet", "Android 12 and later; some models can't", Some(DeviceKind::Android)),
    ("Another computer", "Windows PC, Mac or Chromebook", Some(DeviceKind::Computer)),
    ("Something else", "Anything that takes a Bluetooth keyboard and mouse", None),
];
/// Symbols offered with one click; any other can be typed or picked in the emoji panel.
const SYMBOL_PICKS: [&str; 17] = ["💼", "🏠", "💻", "🖥️", "📱", "📲", "⌨️", "🎮", "📺", "🎧", "🎨", "🎬", "📚", "🧪", "🚀", "❤️", "⭐"];
const LAYOUT_NAMES: [&str; 5] = ["Home desk", "Office", "Travel", "Studio", "Couch"];

/// Third-party software in this program and its terms.
const LICENCES: &str = include_str!("../../../../../packaging/windows/licences.txt");

/// The last symbol in `s`: the emoji panel types each pick after the last one, and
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

/// This PC's name as devices list it once paired (Windows advertises under it).
fn pc_name() -> String {
    std::env::var("COMPUTERNAME").ok().filter(|n| !n.trim().is_empty()).unwrap_or_else(|| "this PC".into())
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

/// "iPhone", "Android 2": a name the app gave, not the user.
pub fn is_default_name(name: &str) -> bool {
    ["iPhone", "iPad", "Android", "Android tablet", "TV", "Computer", "Device"]
        .iter()
        .any(|k| name.strip_prefix(k).is_some_and(|r| r.is_empty() || (r.starts_with(' ') && r[1..].parse::<u32>().is_ok())))
}

fn overlap(a: [f64; 2], b: [f64; 2]) -> bool {
    a[0] < b[1] - 1e-6 && b[0] < a[1] - 1e-6
}

/// Where device `id` can sit without lying on another: a free edge of this PC, else a
/// free part of one, else the far side of a device that is there already.
pub fn free_spot(s: &Settings, id: TargetId) -> (Option<TargetId>, Edge, [f64; 2]) {
    let free = |parent: Option<TargetId>, edge: Edge, span: [f64; 2]| !s.devices.iter().any(|d| d.id != id && d.parent == parent && d.edge == edge && overlap(d.span, span));
    let whole = [0.0, 1.0];
    for e in EDGES {
        if free(None, e, whole) {
            return (None, e, whole);
        }
    }
    for e in EDGES {
        if let Some(sp) = SPANS.iter().skip(1).find(|sp| free(None, e, **sp)) {
            return (None, e, *sp);
        }
    }
    for p in s.attach_candidates(id) {
        if let Some(e) = s.by_id(p).map(|d| d.edge).filter(|e| free(Some(p), *e, whole)) {
            return (Some(p), e, whole);
        }
    }
    (None, Edge::Right, whole)
}

/// After device `id` was given a place: whatever the shared rules pushed on top of
/// something else (they swap two devices, however many sit there) gets a free place of
/// its own. `before`: where everything was; what already moved is what moves on.
pub fn untangle(s: &mut Settings, id: TargetId, before: &[(TargetId, Option<TargetId>, Edge)]) {
    let mut moved = Vec::new();
    for _ in 0..s.devices.len() {
        let on_top = s
            .devices
            .iter()
            .filter(|d| d.id != id && s.devices.iter().any(|o| o.id != d.id && o.parent == d.parent && o.edge == d.edge && overlap(o.span, d.span)))
            .min_by_key(|d| before.contains(&(d.id, d.parent, d.edge)))
            .map(|d| d.id);
        let Some(d) = on_top.filter(|d| !moved.contains(d)) else { break };
        let spot = free_spot(s, d);
        if let Some(d) = s.by_id_mut(d) {
            (d.parent, d.edge, d.span) = spot;
        }
        moved.push(d);
    }
}

/// Put every device where layout `name` has it. One added since then keeps its place, or
/// gets a free one if the layout needs that.
pub fn use_saved_layout(s: &mut Settings, name: &str) -> bool {
    // With no layout "in use", the shared code leaves the saved ones as they are.
    let old = s.layout.take();
    if !s.use_layout(name) {
        s.layout = old;
        return false;
    }
    let known: Vec<String> = s.layouts.iter().filter(|l| l.name == name).flat_map(|l| l.places.iter().map(|p| p.peer.clone())).collect();
    let places: Vec<_> = s.devices.iter().filter(|d| known.contains(&d.peer)).map(|d| (d.id, d.parent, d.edge)).collect();
    untangle(s, 0, &places);
    true
}

/// Take a device away. What sat beside it moves up into its place; nothing ends up on
/// top of something else.
pub fn remove_device(s: &mut Settings, id: TargetId) {
    let Some(place) = s.by_id(id).map(|d| (d.parent, d.edge, d.span)) else { return };
    let children: Vec<TargetId> = s.devices.iter().filter(|d| d.parent == Some(id)).map(|d| d.id).collect();
    if let Some(peer) = s.by_id(id).map(|d| d.peer.clone()) {
        for l in s.layouts.iter_mut() {
            l.places.retain(|p| p.peer != peer);
        }
    }
    s.forget(id);
    for (i, c) in children.into_iter().enumerate() {
        let spot = if i == 0 { place } else { free_spot(s, c) };
        if let Some(d) = s.by_id_mut(c) {
            (d.parent, d.edge, d.span) = spot;
        }
    }
}

/// `new` turned out to be `old`, paired again under another address: the old entry (its
/// name, place and settings) lives on with the new link.
pub fn join_devices(s: &mut Settings, new: TargetId, old: TargetId) -> bool {
    let (Some(n), Some(o)) = (s.by_id(new).cloned(), s.by_id(old).cloned()) else { return false };
    remove_device(s, new);
    for p in s.layouts.iter_mut().flat_map(|l| l.places.iter_mut()) {
        if p.beside.as_deref() == Some(&o.peer) {
            p.beside = Some(n.peer.clone());
        }
    }
    for l in s.layouts.iter_mut() {
        l.places.retain(|p| p.peer != n.peer);
        for p in l.places.iter_mut().filter(|p| p.peer == o.peer) {
            p.peer = n.peer.clone();
        }
    }
    if let Some(d) = s.by_id_mut(old) {
        d.peer = n.peer;
        d.address = n.address;
    }
    true
}

/// Measured resource use, for Diagnostics.
#[derive(Default)]
pub struct Resources {
    /// Memory right after launch (MB).
    pub launch_mb: f64,
    /// CPU sampling window: (time ms, CPU seconds) at its start.
    mark: Option<(f64, f64)>,
    /// Smoothed CPU while idle (not controlling, window untouched).
    idle: Option<f64>,
    /// CPU during the last session on a device.
    pub controlling: Option<f64>,
    /// Median pointer-to-radio latency of the last session (ms).
    pub latency_p50: Option<f64>,
    /// When the window last had a click or change (ms): such samples aren't idle.
    ui_at: f64,
}

/// How Bluetooth on this PC is, in words for the user.
pub struct Health {
    pub good: bool,
    /// Two or three words, for the tray and the sidebar.
    pub word: String,
    /// What is wrong and what to do about it (empty when all is well).
    pub title: String,
    pub advice: String,
    /// Opening Windows' Bluetooth settings helps.
    pub settings: bool,
}

#[derive(Default)]
pub struct ViewState {
    /// The window is open: send it a model after every change.
    pub open: bool,
    pub page: Page,
    pub selected: Option<TargetId>,
    /// Started at sign-in (don't open the window by itself).
    pub login: bool,
    /// The Arrange inspector shows "Add a device".
    pub adding: bool,
    /// Which kind of device is being added (`ADD_KINDS`), once chosen.
    pub add_kind: Option<usize>,
    /// A device added just now: its panel opens with a welcome until another is chosen.
    pub new_device: Option<TargetId>,
    /// The new device isn't one of the old ones: the user said so.
    not_old: BTreeSet<TargetId>,
    /// The symbols to choose from are shown for this device.
    symbols: Option<TargetId>,
    /// The next model moves the devices to their places with a glide.
    animate: Cell<bool>,
    /// Bluetooth adapter facts, and whether they have been read yet.
    pub adapter: AdapterInfo,
    pub adapter_known: bool,
    pub res: Resources,
    /// The layout a rename prompt is open for.
    renaming: Option<String>,
    /// A new layout's name that is taken: asked whether to replace that one.
    replacing: Option<String>,
    /// Removed since the start: they must not come back by themselves.
    pub forgotten: BTreeSet<String>,
}

fn button(title: &str, t: u32, look: Look) -> Ctl {
    Ctl::Button { title: title.into(), tag: t, look }
}

fn switch(on: bool, t: u32) -> Vec<Ctl> {
    vec![Ctl::Switch { on, tag: t, locked: false }]
}

impl App {
    /// The tone a device's status word reads in, everywhere in the window.
    fn tone_for(status: &str, linked: bool) -> Tone {
        if status == "In use" {
            Tone::Live
        } else if linked {
            Tone::Good
        } else {
            Tone::Quiet
        }
    }

    pub(super) fn color_of(&self, id: TargetId) -> u32 {
        device_color(id)
    }

    /// The one answer to "is Bluetooth all right?".
    pub(super) fn health(&self) -> Health {
        let ok = |word: &str| Health { good: true, word: word.into(), title: String::new(), advice: String::new(), settings: false };
        let bad = |word: &str, title: &str, advice: String, settings| Health { good: false, word: word.into(), title: title.into(), advice, settings };
        let a = &self.view.adapter;
        if !self.view.adapter_known {
            return ok(if self.prefs.welcomed { "Starting…" } else { "Not started" });
        }
        if !a.present {
            return bad(
                "No Bluetooth",
                "This PC has no working Bluetooth",
                "If it does have Bluetooth, turn it on in Windows (or with its key on the keyboard). If not, plug in a USB Bluetooth 5 adapter; oneCursor notices it by itself.".into(),
                true,
            );
        }
        if !a.peripheral_role {
            return bad(
                "Adapter not supported",
                "This PC's Bluetooth can't do this",
                "Its adapter can use Bluetooth keyboards, but can't act as one, and no setting changes that. A newer USB Bluetooth adapter may work: Help says what to look for.".into(),
                false,
            );
        }
        if !self.prefs.welcomed {
            return ok("Not started");
        }
        if !self.bt_on {
            return bad("Bluetooth is off", "Bluetooth is off on this PC", if self.settings.devices.is_empty() { "Turn it on in Windows; then you can add a device." } else { "Turn it on in Windows. Your devices then reconnect by themselves." }.into(), true);
        }
        match self.air() {
            Air::Up => ok("Ready"),
            Air::Starting => ok("Starting…"),
            // Windows takes a few seconds; longer than that is a problem.
            Air::Quiet if self.quiet_since.is_none_or(|t| self.now() - t < 30_000.0) => ok("Starting…"),
            Air::Quiet => bad(
                "Can't be found",
                "Devices can't find this PC right now",
                "Windows has stopped announcing it. Turn Bluetooth off and on again in Windows; oneCursor keeps trying too.".into(),
                true,
            ),
            Air::Failed(e) => bad(
                "Bluetooth problem",
                "Windows didn't let oneCursor use Bluetooth",
                format!("Turn Bluetooth off and on again in Windows, or restart the PC; oneCursor keeps trying too. Windows says: {}", e.trim()),
                true,
            ),
        }
    }

    /// The problem and what to do, at the top of wherever the user is.
    fn trouble(&self) -> Option<Block> {
        let h = self.health();
        if h.good {
            return None;
        }
        let mut ctls = Vec::new();
        if h.settings {
            ctls.push(button("Bluetooth settings", tag(A_OPEN_BT, 0, 0), Look::Primary));
        }
        ctls.push(button("Check again", tag(A_REFRESH_BT, 0, 0), Look::Normal));
        Some(Block::Banner { text: h.title, sub: h.advice, tone: Tone::Attention, ctls })
    }

    fn paused_banner(&self) -> Option<Block> {
        self.settings.paused.then(|| Block::Banner {
            text: "oneCursor is paused".into(),
            sub: "The pointer stays on this PC until you resume.".into(),
            tone: Tone::Live,
            ctls: vec![button("Resume", tag(A_PAUSE, 0, 0), Look::Primary)],
        })
    }

    /// Human-readable status, and whether it is connected.
    pub(super) fn peer_status(&self, d: &Device) -> (String, bool) {
        if self.engine.active_target() == Some(d.id) {
            return ("In use".into(), true);
        }
        if self.engine.is_linked(d.id) {
            if self.periph.is_suspended(&d.peer) {
                return ("Asleep".into(), true);
            }
            return ("Connected".into(), true);
        }
        ("Offline".into(), false)
    }

    /// What to do about a device that is added but not connected.
    fn offline_hint(&self, d: &Device) -> String {
        let pc = pc_name();
        if d.kind == DeviceKind::Computer {
            // A computer reconnects from its side; this PC can't call it back over Bluetooth LE.
            format!("On the computer, turn Bluetooth off and on, or choose “{pc}” in its Bluetooth settings. If this PC asks to allow the pairing, accept it.")
        } else {
            format!("Unlock it, turn its Bluetooth on and bring it near; it reconnects by itself. If it doesn't, tap “{pc}” in its Bluetooth settings.")
        }
    }

    /// A device connected or disconnected (from `update_link_for`).
    pub(super) fn note_link(&mut self, id: TargetId, connected: bool) {
        if connected && self.view.adding {
            // The device being added just arrived: show it.
            self.view.adding = false;
            self.view.selected = Some(id);
        }
    }

    /// Sample CPU every 2 s: the sidebar's live figure, and the idle average.
    pub(super) fn sample_cpu(&mut self, now: f64) {
        let cpu = system::cpu_seconds();
        let Some((t0, c0)) = self.view.res.mark else {
            self.view.res.mark = Some((now, cpu));
            return;
        };
        if now - t0 < 2000.0 {
            return;
        }
        self.view.res.mark = Some((now, cpu));
        let pct = 100.0 * (cpu - c0) / ((now - t0) / 1000.0);
        let r = &mut self.view.res;
        // Idle: not on a device, and the window (if open) untouched for this sample.
        if !self.engine.is_remote() && now - r.ui_at > 2500.0 {
            r.idle = Some(match r.idle {
                Some(v) => 0.8 * v + 0.2 * pct,
                None => pct,
            });
        }
    }

    fn meter(&self) -> Meter {
        let h = self.health();
        let state = if !h.good || !self.prefs.welcomed {
            h.word
        } else if self.settings.paused {
            "Paused".into()
        } else if self.on_hold() {
            "On hold".into()
        } else if let Some(t) = self.engine.active_target() {
            format!("On {}", self.name_of(t))
        } else {
            h.word
        };
        Meter {
            state,
            good: h.good,
            paused: self.settings.paused || !self.prefs.welcomed,
            connected: self.settings.devices.iter().filter(|d| self.engine.is_linked(d.id)).count(),
            total: self.settings.devices.len(),
            // Not started: to the welcome, where "Get started" is.
            tag: if self.prefs.welcomed { tag(A_PAUSE, 0, 0) } else { tag(A_SELECT, 0, 0) },
        }
    }

    /// Diagnostics in a message box. Built off this thread: reading the adapter blocks briefly.
    fn show_diagnostics(&self) {
        let mut s = String::new();
        let lat = if self.engine.is_remote() { Some(self.latency_summary()) } else { self.last_latency.clone() };
        s.push_str(&format!(
            "\nLatency, input → handed to Bluetooth (the radio then adds about one connection interval):\n  {}\n",
            lat.as_deref().unwrap_or("no session yet — control a device for a few seconds")
        ));
        s.push_str("\nDevices:\n");
        if self.settings.devices.is_empty() {
            s.push_str("  none paired yet\n");
        }
        for d in &self.settings.devices {
            let (st, _) = self.peer_status(d);
            s.push_str(&format!("  {} — {}, {}, {}\n", d.name, d.kind.label(), self.settings.placement_label(d), st.to_lowercase()));
        }
        let r = &self.view.res;
        let pct = |v: Option<f64>| v.map_or("not measured yet".to_string(), |v| format!("{v:.1}% of one core"));
        s.push_str(&format!(
            "\nMemory: {:.1} MB (at launch {:.1} MB)\nCPU while idle: {}\nCPU while on a device: {}\n",
            system::memory_mb(),
            r.launch_mb,
            pct(r.idle),
            pct(r.controlling)
        ));
        s.push_str(&format!("\nSettings in use: {}\nLog: {}\n", self.settings_path.display(), self.log_path.display()));
        let ui = self.ui.clone();
        let spawned = std::thread::Builder::new().name("oneCursor diagnostics".into()).spawn(move || {
            unsafe {
                let _ = windows::Win32::System::WinRT::RoInitialize(windows::Win32::System::WinRT::RO_INIT_MULTITHREADED);
            }
            let message = format!("{}{s}", super::doctor_report());
            ui.send(ToUi::Info { title: "oneCursor diagnostics".into(), message });
        });
        if let Err(e) = spawned {
            log!("diagnostics: {e}");
        }
    }

    fn toast(&self, s: impl Into<String>) {
        self.ui.send(ToUi::Toast(s.into()));
    }

    /// Ask for a name and save the desk as a new layout (answer: `Event::Text`).
    fn ask_new_layout(&mut self) {
        let taken = |n: &str| self.settings.layouts.iter().any(|l| l.name == n);
        let suggestion = LAYOUT_NAMES.iter().find(|n| !taken(n)).map(|n| n.to_string()).unwrap_or_else(|| (2..).map(|i| format!("Layout {i}")).find(|n| !taken(n)).unwrap_or_default());
        self.ui.send(ToUi::Prompt {
            title: "Save this desk as a layout".into(),
            message: "It remembers where every device sits. Arrange them differently for another place, save that too, and switch between them at the top of Arrange.".into(),
            default: suggestion,
            ok: "Save".into(),
            tag: tag(A_LAYOUT_NEW, 0, 0),
        });
    }

    /// The layout in use, and whether the desk has changed since it was saved.
    fn layout_in_use(&self) -> Option<(usize, bool)> {
        let i = self.settings.layouts.iter().position(|l| Some(&l.name) == self.settings.layout.as_ref())?;
        let mut now = self.settings.clone();
        now.remember_layout();
        let sorted = |s: &Settings| {
            let mut p = s.layouts[i].places.clone();
            p.sort_by(|a, b| a.peer.cmp(&b.peer));
            p
        };
        Some((i, sorted(&now) != sorted(&self.settings)))
    }

    /// Switch to the `i`-th layout (top of Arrange, the inspector, or the tray). Changes
    /// that aren't saved would be lost: `sure` if the user has been asked.
    pub(super) fn choose_layout(&mut self, i: usize, sure: bool) {
        let Some(name) = self.settings.layouts.get(i).map(|l| l.name.clone()) else { return };
        if !sure
            && let Some((j, true)) = self.layout_in_use()
        {
            let old = self.settings.layouts[j].name.clone();
            let (title, message, ok) = if i == j {
                (format!("Go back to “{old}” as saved?"), "The changes since then are lost.".to_string(), "Go back")
            } else {
                (format!("Switch to “{name}”?"), format!("“{old}” has changes that aren't saved. Switching loses them; to keep them, cancel and press “Save changes”."), "Switch")
            };
            self.ui.send(ToUi::Confirm { title, message, ok: ok.into(), danger: true, tag: tag(A_LAYOUT_USE, 1, i) });
            return;
        }
        if self.engine.is_remote() {
            self.run_engine(|e, now, out| e.suspend(now, out));
        }
        if use_saved_layout(&mut self.settings, &name) {
            log!("layout chosen");
            self.view.animate.set(true);
            self.save();
            self.sync_targets();
        }
    }

    /// "Add a device" in Arrange, waiting for one to connect.
    pub(super) fn start_adding(&mut self) {
        self.view.page = Page::Arrange;
        self.view.selected = None;
        if !self.prefs.welcomed {
            // The welcome comes first; "Get started" leads here.
            return;
        }
        self.view.adding = true;
        self.view.add_kind = None;
        self.view.forgotten.clear();
        log!("add a device: waiting for one to connect");
        self.periph.check();
        // One that is connected already but isn't known here (removed, or paired while
        // oneCursor was closed) is the one that is meant.
        for p in self.periph.ready_peers() {
            self.adopt(&p);
            self.update_link_for(&p);
        }
    }

    /// The device this new one may really be: same kind, known, and not here now.
    fn maybe_old(&self, d: &Device) -> Option<&Device> {
        if self.view.new_device != Some(d.id) || self.view.not_old.contains(&d.id) {
            return None;
        }
        self.settings.devices.iter().find(|o| o.id != d.id && o.kind == d.kind && d.kind != DeviceKind::Unknown && !self.engine.is_linked(o.id))
    }

    /// A change in the window. Choice controls report the chosen index, which
    /// replaces the tag's value; toggles and buttons reuse the menu actions unchanged
    /// (the window is rebuilt from settings after every change).
    pub(super) fn on_form(&mut self, t: u32, value: f64) {
        let (action, id, val) = untag(t);
        let val = match action {
            A_EDGE | A_KIND | A_TV | A_SPEED | A_STYLE | A_ACCENT | A_SIZE | A_SPAN | A_ATTACH => value.round().max(0.0) as usize,
            _ => val,
        };
        // The last entry of "Covers" is the custom part it has now.
        if action == A_SPAN && val >= SPANS.len() {
            return;
        }
        self.on_menu(tag(action, id, val));
    }

    pub(super) fn on_window(&mut self, e: Event) {
        self.view.res.ui_at = self.now();
        match e {
            Event::Select(id) => {
                if id != self.view.new_device {
                    self.view.new_device = None;
                }
                self.view.selected = id;
                if id.is_some() {
                    self.view.adding = false;
                }
            }
            Event::Page(p) => self.view.page = p,
            Event::Place { id, parent, edge, span } => {
                let edge = EDGES.into_iter().find(|e| e.side() == edge).unwrap_or(Edge::Right);
                let mut ok = false;
                self.reconfigure(id, |s| ok = s.place(id, parent, edge, [span.0, span.1]));
                if !ok {
                    self.toast("It can't sit there");
                }
            }
            Event::Form(t, v) => self.on_window_form(t, v),
            Event::Text(t, text) => {
                // Typed in the inspector: applied as it's typed, saved each time.
                let (action, id, _) = untag(t);
                match action {
                    A_NAME => {
                        let symbol = self.settings.by_id(id).and_then(|d| d.symbol.clone()).unwrap_or_default();
                        self.settings.rename(id, &text, &symbol);
                        self.save();
                    }
                    A_SYMBOL => {
                        self.settings.rename(id, "", &last_symbol(&text));
                        self.save();
                    }
                    A_LAYOUT_NEW => {
                        let name: String = text.trim().chars().take(30).collect();
                        if name.is_empty() {
                            self.toast("Not saved: a layout needs a name");
                        } else if self.settings.layouts.iter().any(|l| l.name == name) {
                            self.view.replacing = Some(name.clone());
                            self.ui.send(ToUi::Confirm {
                                title: format!("Replace “{name}”?"),
                                message: "There is a layout with that name already. Replacing it forgets where the devices sat in it.".into(),
                                ok: "Replace".into(),
                                danger: true,
                                tag: tag(A_LAYOUT_NEW, 0, 1),
                            });
                        } else {
                            self.save_layout(&name);
                        }
                    }
                    A_LAYOUT_RENAME => {
                        if let Some(old) = self.view.renaming.take()
                            && old != text.trim()
                        {
                            if self.settings.rename_layout(&old, &text) {
                                self.save();
                            } else {
                                self.toast(format!("There is a layout called “{}” already", text.trim()));
                            }
                        }
                    }
                    _ => {}
                }
            }
            Event::Closed => {
                self.view.open = false;
                // Closing the window ends "Add a device".
                self.view.adding = false;
                self.periph.set_expected(None);
                if !self.prefs.closed_told && self.prefs.welcomed {
                    self.prefs.closed_told = true;
                    self.save_prefs();
                    self.ui.send(ToUi::Notify { title: "oneCursor is still running".into(), message: "It stays here, near the clock. Right-click its icon to quit.".into() });
                }
            }
        }
        self.update_ui();
    }

    fn save_layout(&mut self, name: &str) {
        if self.settings.save_layout(name) {
            self.save();
            self.toast(format!("Saved as “{name}”"));
        }
    }

    fn on_window_form(&mut self, t: u32, v: f64) {
        let (action, id, val) = untag(t);
        match action {
            A_SELECT => {
                // 0: back to the list.
                self.view.selected = (id != 0).then_some(id);
                self.view.new_device = self.view.new_device.filter(|n| *n == id);
                self.view.page = Page::Arrange;
                self.view.adding = false;
            }
            A_SHOWWIN => {
                self.settings.show_window = !self.settings.show_window;
                self.save();
            }
            A_FORGET if val == 0 => {
                let Some(d) = self.settings.by_id(id) else { return };
                let beside: Vec<&str> = self.settings.devices.iter().filter(|x| x.parent == Some(id)).map(|x| x.name.as_str()).collect();
                let beside = if beside.is_empty() { String::new() } else { format!(" What sits beside it ({}) moves up.", beside.join(", ")) };
                self.ui.send(ToUi::Confirm {
                    title: format!("Remove “{}”?", d.name),
                    message: format!("Its name, place and settings here are deleted, and it is unpaired from this PC.{beside} To use it again, add it again. On the device, also forget “{}” in its Bluetooth settings.", pc_name()),
                    ok: "Remove".into(),
                    danger: true,
                    tag: tag(A_FORGET, id, 1),
                });
            }
            A_FORGET => {
                self.view.selected = None;
                self.view.new_device = None;
                let name = self.name_of(id);
                let last = self.settings.devices.last().is_some_and(|d| d.id == id);
                self.on_menu(tag(A_FORGET, id, 0));
                // The shortcuts count along the list.
                self.toast(if last { format!("{name} removed") } else { format!("{name} removed. The devices after it have a new Ctrl+Alt number") });
            }
            A_REFRESH_BT => {
                log!("checking Bluetooth");
                if !self.live && !system::dry() {
                    self.help(|| Done::Adapter(oc_windows::peripheral::adapter_info()));
                }
                self.periph.check();
                let peers: Vec<String> = self.settings.devices.iter().map(|d| d.peer.clone()).collect();
                for p in peers {
                    self.update_link_for(&p);
                }
                self.toast("Checking Bluetooth…");
                self.checking = Some(self.now());
            }
            A_SHOW_OFFLINE => {
                self.settings.show_offline = !self.settings.show_offline;
                self.save();
            }
            A_SHOW_DEV => {
                if let Some(d) = self.settings.by_id_mut(id) {
                    d.hidden = !d.hidden;
                }
                self.save();
            }
            A_USE_EDGE => {
                let Some(peer) = self.settings.by_id(id).map(|d| d.peer.clone()) else { return };
                if self.prefs.no_edge.contains(&peer) {
                    self.prefs.no_edge.retain(|p| *p != peer);
                } else {
                    self.prefs.no_edge.push(peer);
                }
                self.save_prefs();
                self.reconfigure(id, |_| {});
            }
            A_SAME => {
                let new = self.view.new_device;
                if val != YES as usize {
                    self.view.not_old.extend(new);
                } else if let Some(new) = new {
                    let old = id;
                    let peer = self.settings.by_id(old).map(|d| d.peer.clone()).unwrap_or_default();
                    let fresh = self.settings.by_id(new).map(|d| d.peer.clone()).unwrap_or_default();
                    self.reconfigure(new, |s| {
                        join_devices(s, new, old);
                    });
                    for p in self.prefs.no_edge.iter_mut().filter(|p| **p == peer) {
                        *p = fresh.clone();
                    }
                    self.save_prefs();
                    self.view.new_device = None;
                    self.view.selected = Some(old);
                    self.toast(format!("{} is back", self.name_of(old)));
                }
            }
            A_SYMBOLS => self.view.symbols = if self.view.symbols == Some(id) { None } else { Some(id) },
            A_SYMBOL_PICK => {
                // 0: initials (no symbol). Clicking the symbol a device already has takes it off.
                // The chip clicked comes as the value (the tag only names the device).
                let i = v.max(0.0) as usize;
                let pick = if i == 0 { "" } else { SYMBOL_PICKS[(i - 1).min(SYMBOL_PICKS.len() - 1)] };
                let same = self.settings.by_id(id).is_some_and(|d| d.symbol.as_deref() == Some(pick));
                self.settings.rename(id, "", if same { "" } else { pick });
                self.save();
            }
            // The window puts the caret in the symbol field and opens the emoji panel,
            // which types into it (arrives as `Event::Text` with A_SYMBOL).
            A_EMOJI => self.ui.send(ToUi::EmojiPanel(tag(A_SYMBOL, id, 0))),
            // Everything about adding a device stays on Arrange, where it will appear.
            A_PAIR => self.start_adding(),
            A_ADD_DONE => {
                self.view.adding = false;
                self.periph.set_expected(None);
            }
            A_ADD_KIND => {
                // `val` 1: back to the question.
                self.view.add_kind = (val == 0).then_some((id as usize).min(ADD_KINDS.len() - 1));
                self.periph.set_expected((self.view.add_kind == Some(0)).then_some(Topology::CompositeAbsolute));
            }
            A_WELCOME => {
                self.prefs.welcomed = true;
                self.save_prefs();
                self.go_live();
                self.start_adding();
            }
            A_TOUCH_DONE => {
                self.prefs.touch_done = true;
                self.save_prefs();
            }
            A_THEME => {
                self.prefs.theme = [ThemeChoice::Windows, ThemeChoice::Light, ThemeChoice::Dark][(v.max(0.0) as usize).min(2)];
                self.save_prefs();
                self.send_looks();
            }
            A_TEXT_SIZE => {
                self.prefs.size = SIZES_PCT[(v.max(0.0) as usize).min(SIZES_PCT.len() - 1)];
                self.save_prefs();
                self.send_looks();
            }
            A_GAMES => {
                self.prefs.games = !self.prefs.games;
                self.save_prefs();
            }
            A_KEYS => {
                self.prefs.keys = !self.prefs.keys;
                self.save_prefs();
            }
            A_DEV_COLOUR => {
                self.settings.feedback.device_colour = !self.settings.feedback.device_colour;
                self.save();
                self.preview_animation();
            }
            A_CONNECT_SOUND => {
                self.settings.feedback.connect_sound = !self.settings.feedback.connect_sound;
                self.save();
                if self.settings.feedback.connect_sound {
                    self.ui.send(ToUi::Sound("Pop"));
                }
            }
            A_LAYOUT => self.choose_layout(v.max(0.0) as usize, false),
            A_LAYOUT_USE => self.choose_layout(val, id == 1),
            A_LAYOUT_NEW if val == 1 => {
                if let Some(name) = self.view.replacing.take() {
                    self.save_layout(&name);
                }
            }
            // 2: into the layout in use.
            A_LAYOUT_NEW if val == 2 => {
                if let Some(name) = self.settings.layout.clone() {
                    self.save_layout(&name);
                }
            }
            A_LAYOUT_NEW => self.ask_new_layout(),
            A_LAYOUT_RENAME => {
                if let Some(name) = self.settings.layouts.get(val).map(|l| l.name.clone()) {
                    self.view.renaming = Some(name.clone());
                    self.ui.send(ToUi::Prompt { title: "Rename layout".into(), message: String::new(), default: name, ok: "Rename".into(), tag: t });
                }
            }
            // `id` 1: the user has said yes.
            A_LAYOUT_DELETE => {
                let Some(name) = self.settings.layouts.get(val).map(|l| l.name.clone()) else { return };
                if id == 0 {
                    self.ui.send(ToUi::Confirm {
                        title: format!("Delete the layout “{name}”?"),
                        message: "Your devices stay, where they are now.".into(),
                        ok: "Delete".into(),
                        danger: true,
                        tag: tag(A_LAYOUT_DELETE, 1, val),
                    });
                } else {
                    self.settings.delete_layout(&name);
                    self.save();
                    self.toast(format!("“{name}” deleted"));
                }
            }
            A_DOCTOR => self.show_diagnostics(),
            A_LICENCES => {
                let p = self.log_path.with_file_name("Licences.txt");
                match std::fs::write(&p, LICENCES) {
                    Ok(()) => system::open_path(&p),
                    Err(e) => log!("licences: {e}"),
                }
            }
            A_KEYBOARD => {
                self.on_form(t, v);
                self.toast("Asked the device to show or hide its keyboard");
            }
            _ => self.on_form(t, v),
        }
    }

    /// Everything the oneCursor window shows.
    pub(super) fn window_model(&self) -> Model {
        let active = self.engine.active_target();
        let parents: BTreeMap<TargetId, Option<TargetId>> = self.settings.targets().iter().map(|t| (t.id, t.parent)).collect();
        let tiles = self
            .settings
            .devices
            .iter()
            .map(|d| Tile {
                id: d.id,
                name: d.name.clone(),
                kind: d.kind.label().to_string(),
                color: self.color_of(d.id),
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
                connected: self.engine.is_linked(d.id),
                crosses: d.kind != DeviceKind::Unknown && !self.prefs.no_edge.contains(&d.peer),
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
        let selected = self.view.selected.filter(|id| self.settings.by_id(*id).is_some());
        let adding = self.view.adding && self.view.selected.is_none();
        Model {
            page: self.view.page,
            tiles,
            selected: if adding { None } else { selected },
            inspector: if adding { self.add_blocks() } else { self.inspector_blocks(selected) },
            page_blocks: match self.view.page {
                Page::Arrange => Vec::new(),
                Page::Effects => self.effects_blocks(),
                Page::Shortcuts => self.shortcuts_blocks(),
                Page::Settings => self.settings_blocks(),
                Page::Help => self.help_blocks(),
            },
            header: self.header(),
            hidden,
            meter: self.meter(),
            animate: self.view.animate.take(),
        }
    }

    /// Controls at the right of the Arrange header: layouts, and adding a device.
    fn header(&self) -> Vec<Ctl> {
        let mut h = Vec::new();
        if !self.prefs.welcomed {
            return h;
        }
        if !self.settings.layouts.is_empty() {
            h.push(Ctl::Select {
                items: self.settings.layouts.iter().map(|l| l.name.clone()).collect(),
                selected: self.settings.layout.as_ref().and_then(|n| self.settings.layouts.iter().position(|l| &l.name == n)).unwrap_or(usize::MAX),
                tag: tag(A_LAYOUT, 0, 0),
            });
        }
        h.push(button("Add a device", tag(A_PAIR, 0, 0), Look::Primary));
        h
    }

    /// The first thing anyone sees: what this is, what it does with what they type, and
    /// one button to start.
    fn welcome_blocks(&self) -> Vec<Block> {
        let mut v = vec![Block::Title { text: "Welcome to oneCursor".into(), sub: "One mouse and keyboard for all your devices".into(), dot: None }];
        v.extend(self.trouble());
        if self.view.adapter_known && self.health().good {
            v.push(Block::Note("This PC's Bluetooth can do it: checked.".into()));
        }
        v.extend([
            Block::Steps(vec![
                ("Add your devices".into(), "Phones, tablets and computers. They connect over Bluetooth; nothing to install on them.".into()),
                ("Put them where they sit".into(), "Drag each one to the side of your screen it is really on.".into()),
                ("Push the pointer across".into(), "It moves onto the device, and your keyboard and touchpad go with it. Push back to return.".into()),
            ]),
            Block::Note("While you are on a device, oneCursor sends it what you type, click and scroll. That goes over encrypted Bluetooth straight to the device: nothing is recorded, and nothing goes to the internet.".into()),
            Block::Buttons(vec![button("Get started", tag(A_WELCOME, 0, 0), Look::Primary), button("Privacy policy", tag(A_PRIVACY, 0, 0), Look::Ghost)]),
        ]);
        v
    }

    /// The Arrange inspector while adding a device: what it is, what to do on it, and
    /// what to try when it doesn't show up. A device that connects shows up on the
    /// canvas and takes this panel's place.
    fn add_blocks(&self) -> Vec<Block> {
        let close = button("Close", tag(A_ADD_DONE, 0, 0), Look::Ghost);
        // Steps that can't work yet would only waste someone's time.
        if let Some(b) = self.trouble() {
            return vec![Block::Title { text: "Add a device".into(), sub: "Bluetooth first, then the device".into(), dot: None }, b, Block::Buttons(vec![close])];
        }
        let Some(k) = self.view.add_kind else {
            return vec![
                Block::Title { text: "Add a device".into(), sub: "What are you adding?".into(), dot: None },
                Block::Group(ADD_KINDS.iter().enumerate().map(|(i, (name, sub, _))| Field::new(*name, Vec::new()).note(*sub).link(tag(A_ADD_KIND, i as u32, 0))).collect()),
                Block::Buttons(vec![close]),
            ];
        };
        let pc = pc_name();
        let ready = self.health().word == "Ready";
        let mut v = vec![
            Block::Title {
                text: ADD_KINDS[k].0.into(),
                sub: if ready { "Waiting for it to connect…".into() } else { "Getting Bluetooth ready…".into() },
                dot: None,
            },
            Block::Steps(self.add_steps(k)),
            Block::Note("If this PC asks to allow the pairing, accept it. The device then appears here by itself.".into()),
            Block::Heading(format!("Can't see “{pc}”?")),
            Block::Note(match k {
                0 => format!("Wait half a minute with the Bluetooth page open. If “{pc}” is under My Devices from before, tap the ⓘ beside it, forget it, and try again."),
                1 => format!("Close the pairing page and open it again. If “{pc}” is listed from before, forget it first. Some Android phones can't use a PC as a keyboard: they pair, but never show as connected here."),
                2 => format!("Turn that computer's Bluetooth off and on and look again. If “{pc}” is listed from before, remove it first."),
                _ => format!("Search again on the device. If “{pc}” is listed from before, remove it first."),
            }),
        ];
        v.push(Block::Buttons(vec![button("Back", tag(A_ADD_KIND, 0, 1), Look::Normal), button("Bluetooth settings", tag(A_OPEN_BT, 0, 0), Look::Normal), close]));
        let waiting: Vec<&Device> = self.settings.devices.iter().filter(|d| !self.engine.is_linked(d.id)).collect();
        if !waiting.is_empty() {
            v.push(Block::Heading("Added before, offline now".into()));
            v.push(Block::Note("No need to add these again. Choose one to see how to bring it back.".into()));
            v.push(Block::Group(waiting.iter().map(|d| Field::new(d.label(), Vec::new()).dot(self.color_of(d.id)).link(tag(A_SELECT, d.id, 0))).collect()));
        }
        v
    }

    /// The steps on the device being added.
    fn add_steps(&self, kind: usize) -> Vec<(String, String)> {
        let pc = pc_name();
        let tap = |verb: &str| format!("{verb} “{pc}”");
        let s = |a: &str, b: &str| (a.to_string(), b.to_string());
        match kind {
            0 => vec![
                s("Open Bluetooth", "On the iPhone or iPad: Settings › Bluetooth."),
                s(&tap("Tap"), "It is this laptop or PC's name, under Other Devices. Then tap Pair."),
                s("Turn the pointer on", "iPhone only: Settings › Accessibility › Touch › AssistiveTouch. Without it an iPhone shows no pointer."),
            ],
            1 => vec![
                s("Open Bluetooth", "Settings › Connected devices › Pair new device. On Samsung: Settings › Connections › Bluetooth › Scan."),
                s(&tap("Tap"), "It is this PC's name. Compare the code on both and accept it."),
                s("Place it", "Drag it here to the side of your screen it sits on."),
            ],
            2 => vec![
                s("Open Bluetooth", "On a PC: Settings › Bluetooth & devices › Add device › Bluetooth. On a Mac: System Settings › Bluetooth."),
                s(&tap("Choose"), "It is this PC's name. Compare the code on both and accept it."),
                s("Place it", "Drag it here to the side of your screen it sits on."),
            ],
            _ => vec![
                s("Open Bluetooth", "On the device, open the settings that list new Bluetooth devices."),
                s(&tap("Choose"), "It is this PC's name. Accept the code on both sides."),
                s("Place it", "Drag it here to where it sits."),
            ],
        }
    }

    /// The Arrange inspector: the selected device, or this PC.
    fn inspector_blocks(&self, selected: Option<TargetId>) -> Vec<Block> {
        let Some((n, d)) = selected.and_then(|id| self.settings.devices.iter().enumerate().find(|(_, d)| d.id == id)) else {
            return self.desk_blocks();
        };
        let (status_label, linked) = self.peer_status(d);
        let shortcut = if n < 9 { format!(" · Ctrl+Alt+{}", n + 1) } else { String::new() };
        let unknown = d.kind == DeviceKind::Unknown;
        let kinds: Vec<String> = DeviceKind::ALL.iter().map(|k| k.label().to_string()).collect();
        let new = self.view.new_device == Some(d.id);

        // ---- what it is, how it is, and what to do about that
        let mut v = vec![Block::Buttons(vec![button("‹ All devices", tag(A_SELECT, 0, 0), Look::Ghost)]), Block::Title {
            text: if unknown && new { "New device".into() } else { d.label() },
            sub: if unknown { format!("{status_label}{shortcut}") } else { format!("{} · {status_label}{shortcut}", d.kind.label()) },
            dot: Some(self.color_of(d.id)),
        }];
        v.extend(self.trouble());
        v.extend(self.paused_banner());
        if let Some(o) = self.maybe_old(d) {
            v.push(Block::Banner {
                text: format!("Is this your “{}”?", o.name),
                sub: "It was added before and is offline now. If it is the same one, it keeps its name, place and settings.".into(),
                tone: Tone::Live,
                ctls: vec![
                    button("Yes, the same", tag(A_SAME, o.id, 0) | YES, Look::Normal),
                    button("No, it's another", tag(A_SAME, o.id, 0), Look::Normal),
                ],
            });
        }
        if unknown {
            v.push(Block::Group(vec![
                Field::new("What is it?", vec![Ctl::Select { items: kinds.clone(), selected: usize::MAX, tag: tag(A_KIND, d.id, 0) }])
                    .note("Its Bluetooth name doesn't say. The pointer goes there once you have chosen"),
            ]));
        } else if new {
            v.push(Block::Note("Added. Give it a name if you like, and drag it to the side of your screen it really sits on.".into()));
        }
        if self.health().good && !self.settings.paused {
            if linked && self.engine.active_target() == Some(d.id) {
                v.push(Block::Note("The pointer is on it now. To come back: push it out the way it went in, or press the left Ctrl key three times.".into()));
            } else if linked && unknown {
                // First say what it is.
            } else if linked {
                let mut b = vec![button("Control now", tag(A_CONTROL, d.id, 0), Look::Primary)];
                if self.can_see(d) {
                    b.push(button("See its screen", tag(A_SEE, d.id, 0), Look::Normal));
                }
                v.push(Block::Buttons(b));
                v.push(Block::Note(if self.prefs.no_edge.contains(&d.peer) {
                    "Or use its shortcut. To come back, press the left Ctrl key three times.".into()
                } else {
                    "Or push the pointer through its coloured line. To come back, push the other way, or press the left Ctrl key three times.".into()
                }));
            } else {
                v.push(Block::Banner {
                    text: "Not connected".into(),
                    sub: self.offline_hint(d),
                    tone: Tone::Quiet,
                    ctls: vec![button("Bluetooth settings", tag(A_OPEN_BT, 0, 0), Look::Normal)],
                });
            }
        }
        // An iPad shows the pointer by itself.
        if d.kind == DeviceKind::Iphone && !self.prefs.touch_done {
            v.push(Block::Banner {
                text: "One more step on the iPhone".into(),
                sub: "Turn on Settings › Accessibility › Touch › AssistiveTouch there. Without it an iPhone shows no pointer.".into(),
                tone: Tone::Live,
                ctls: vec![button("Done", tag(A_TOUCH_DONE, 0, 0), Look::Normal)],
            });
        }
        // It was given the other pointer layout before its type was known.
        if !unknown && linked && self.periph.served_layout(&d.peer).is_some_and(|t| t != layout_of(d)) {
            v.push(Block::Note("Turn Bluetooth off and on again on the device once: it still uses the pointer meant for another type of device.".into()));
        }

        // ---- its screen, here
        let see = if self.can_see(d) && linked && !self.settings.paused {
            None // The button is beside “Control now”.
        } else if self.can_see(d) {
            Some(("Open", if d.kind == DeviceKind::Computer { "In a window here, over your own network. Nothing to install there" } else { "In a window here, over Wi-Fi. Most phones can; Google Pixels can't" }))
        } else if d.is_ios() {
            Some(("", "Not possible yet. Apple devices send their screen only to AirPlay displays"))
        } else {
            None
        };
        if let Some((word, note)) = see {
            v.push(Block::Heading("Screen".into()));
            let ctl = if word.is_empty() { Vec::new() } else { vec![button(word, tag(A_SEE, d.id, 0), Look::Normal)] };
            v.push(Block::Group(vec![Field::new("See its screen on this PC", ctl).note(note)]));
        }

        // ---- name
        v.push(Block::Heading("Name".into()));
        v.push(Block::Identity {
            name: d.name.clone(),
            symbol: d.symbol.clone(),
            color: self.color_of(d.id),
            picks: SYMBOL_PICKS.iter().map(|e| e.to_string()).collect(),
            open: self.view.symbols == Some(d.id),
            name_tag: tag(A_NAME, d.id, 0),
            symbol_tag: tag(A_SYMBOL, d.id, 0),
            pick_tag: tag(A_SYMBOL_PICK, d.id, 0),
            more_tag: tag(A_EMOJI, d.id, 0),
            open_tag: tag(A_SYMBOLS, d.id, 0),
        });

        // ---- place
        let candidates = self.settings.attach_candidates(d.id);
        let uses_edge = !self.prefs.no_edge.contains(&d.peer);
        let mut place = Vec::new();
        if !candidates.is_empty() {
            let mut beside = vec!["This PC".to_string()];
            beside.extend(candidates.iter().filter_map(|c| self.settings.by_id(*c)).map(|p| p.name.clone()));
            place.push(Field::new(
                "Beside",
                vec![Ctl::Select { items: beside, selected: d.parent.and_then(|p| candidates.iter().position(|c| *c == p)).map_or(0, |i| i + 1), tag: tag(A_ATTACH, d.id, 0) }],
            ));
        }
        place.push(Field::new(
            "Side",
            vec![Ctl::Seg { items: EDGES.iter().map(|e| e.label().to_string()).collect(), selected: EDGES.iter().position(|e| *e == d.edge).unwrap_or(0), tag: tag(A_EDGE, d.id, 0) }],
        ));
        let mut parts: Vec<String> = SPANS.iter().map(|s| d.edge.span_label(*s)).collect();
        let part = SPANS.iter().position(|s| *s == d.span).unwrap_or_else(|| {
            parts.push(format!("{:.0}–{:.0} %", d.span[0] * 100.0, d.span[1] * 100.0));
            SPANS.len()
        });
        place.push(Field::new("Part of that side", vec![Ctl::Select { items: parts, selected: part, tag: tag(A_SPAN, d.id, 0) }]));
        place.push(Field::new("Cross at this side", switch(uses_edge, tag(A_USE_EDGE, d.id, 0))).note(if uses_edge {
            "Push the pointer through the side to move onto it".to_string()
        } else if n < 9 {
            format!("Off: reach it with Ctrl+Alt+{} or “Control now”", n + 1)
        } else {
            "Off: reach it with “Control now”".to_string()
        }));
        v.push(Block::Heading("Place".into()));
        v.push(Block::Group(place));

        // ---- pointer and keys
        let mut input = Vec::new();
        if !unknown {
            input.push(Field::new("Type", vec![Ctl::Select { items: kinds, selected: DeviceKind::ALL.iter().position(|k| *k == d.kind).unwrap_or(usize::MAX), tag: tag(A_KIND, d.id, 0) }]));
        }
        input.extend([
            Field::new(
                "Pointer speed",
                vec![Ctl::Select { items: SPEEDS.iter().map(|s| format!("{s}×")).collect(), selected: SPEEDS.iter().position(|s| (d.speed - s).abs() < 1e-6).unwrap_or(2), tag: tag(A_SPEED, d.id, 0) }],
            ),
            Field::new("Reverse scrolling", switch(d.invert_scroll, tag(A_SCROLL, d.id, 0))),
        ]);
        if d.is_ios() || d.kind == DeviceKind::AndroidTablet {
            input.push(Field::new("Held sideways", switch(d.landscape, tag(A_LANDSCAPE, d.id, 0))).note("Turn on when you use it in landscape"));
        }
        if d.is_ios() && linked {
            input.push(
                Field::new("On-screen keyboard", vec![button("Show or hide", tag(A_KEYBOARD, d.id, 0), Look::Normal)])
                    .note("It hides while a keyboard is connected. Also Ctrl+Alt+K while on it"),
            );
        }
        if d.kind == DeviceKind::AndroidTv {
            let dpad = d.tv_control == TvControl::Dpad;
            input.push(
                Field::new("Control it with", vec![Ctl::Seg { items: vec!["Pointer".into(), "Arrows".into()], selected: usize::from(dpad), tag: tag(A_TV, d.id, 0) }])
                    .note(if dpad { "Moving the mouse presses the remote's arrow keys; a click is OK" } else { "If the TV shows no pointer, choose Arrows. Right-click is Back, middle-click is Home" }),
            );
        }
        v.push(Block::Heading("Pointer and keys".into()));
        v.push(Block::Group(input));

        // ---- the rest
        v.push(Block::Heading("This device".into()));
        v.push(Block::Group(vec![Field::new("Show on the picture", switch(!d.hidden, tag(A_SHOW_DEV, d.id, 0))).note(if d.hidden { "Hidden. It works as usual" } else { "Off keeps the picture tidy; it works as usual" })]));
        v.push(Block::Buttons(vec![button("Remove device…", tag(A_FORGET, d.id, 0), Look::Danger)]));
        v
    }

    /// The inspector with nothing selected: this PC, its devices and layouts.
    fn desk_blocks(&self) -> Vec<Block> {
        if !self.prefs.welcomed {
            return self.welcome_blocks();
        }
        let displays = self.monitors.len();
        let count = self.settings.devices.len();
        let linked = self.settings.devices.iter().filter(|d| self.engine.is_linked(d.id)).count();
        let mut v = vec![Block::Title {
            text: "Your devices".into(),
            sub: if count == 0 { format!("None yet · {displays} display{}", plural(displays)) } else { format!("{linked} of {count} connected · {displays} display{}", plural(displays)) },
            dot: None,
        }];
        v.extend(self.trouble());
        v.extend(self.paused_banner());
        if count == 0 {
            v.push(Block::Note("Add a device. It appears here as soon as it connects, and you drag it to where it sits.".into()));
            v.push(Block::Buttons(vec![button("Add a device", tag(A_PAIR, 0, 0), Look::Primary)]));
            return v;
        }
        v.push(Block::Group(
            self.settings
                .devices
                .iter()
                .map(|d| {
                    let (status, linked) = self.peer_status(d);
                    let mut where_ = self.settings.placement_label(d);
                    if d.kind == DeviceKind::Unknown {
                        where_ = "Choose what it is".into();
                    } else if self.prefs.no_edge.contains(&d.peer) {
                        where_ = "Shortcut only".into();
                    }
                    if d.hidden {
                        where_.push_str(" · hidden");
                    }
                    if let Some(n) = self.settings.devices.iter().position(|x| x.id == d.id).filter(|n| *n < 9) {
                        where_ = format!("{} · {where_}", n + 1);
                    }
                    Field::new(d.label(), vec![Ctl::Status { tone: Self::tone_for(&status, linked), text: status }]).note(where_).dot(self.color_of(d.id)).link(tag(A_SELECT, d.id, 0))
                })
                .collect(),
        ));
        if linked > 0 && !self.prefs.been_back && !self.settings.paused {
            v.push(Block::Banner {
                text: "Try it now".into(),
                sub: "Push the pointer through a device's coloured line. To come back, push the other way, or press the left Ctrl key three times.".into(),
                tone: Tone::Live,
                ctls: Vec::new(),
            });
        }
        v.push(Block::Heading("Picture".into()));
        v.push(Block::Group(vec![
            Field::new("Show offline devices", switch(self.settings.show_offline, tag(A_SHOW_OFFLINE, 0, 0))).note("Dimmed until they are back"),
        ]));
        v.push(Block::Heading("Layouts".into()));
        if self.settings.layouts.is_empty() {
            v.push(Block::Note("Work in more than one place? Save where the devices sit here, arrange them for the other place, save that too, and switch.".into()));
        } else {
            v.push(Block::Group(
                self.settings
                    .layouts
                    .iter()
                    .enumerate()
                    .map(|(i, l)| {
                        let current = self.settings.layout.as_deref() == Some(&l.name);
                        let trailing = if current { vec![Ctl::Status { text: "In use".into(), tone: Tone::Live }] } else { Vec::new() };
                        let n = l.places.iter().filter(|p| !p.hidden).count();
                        let f = Field::new(l.name.clone(), trailing).note(format!("{n} device{}", plural(n)));
                        // Click a layout to switch to it.
                        if current { f } else { f.link(tag(A_LAYOUT_USE, 0, i)) }
                    })
                    .collect(),
            ));
        }
        let mut btns = Vec::new();
        let used = self.layout_in_use();
        if let Some((i, true)) = used {
            v.push(Block::Banner {
                text: format!("“{}” has changed", self.settings.layouts[i].name),
                sub: "Devices moved since it was saved.".into(),
                tone: Tone::Live,
                ctls: vec![button("Save changes", tag(A_LAYOUT_NEW, 0, 2), Look::Primary), button("Go back to saved", tag(A_LAYOUT_USE, 0, i), Look::Normal)],
            });
        }
        btns.push(button(if self.settings.layouts.is_empty() { "Save as a layout…" } else { "Save as a new layout…" }, tag(A_LAYOUT_NEW, 0, 0), Look::Normal));
        if let Some((i, _)) = used {
            let name = &self.settings.layouts[i].name;
            btns.push(button(&format!("Rename “{name}”…"), tag(A_LAYOUT_RENAME, 0, i), Look::Normal));
            btns.push(button(&format!("Delete “{name}”…"), tag(A_LAYOUT_DELETE, 0, i), Look::Danger));
        }
        v.push(Block::Buttons(btns));
        v
    }

    fn effects_blocks(&self) -> Vec<Block> {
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
        let on = |on: bool, a: u32| switch(on, tag(a, 0, 0));
        let mut v = vec![Block::Heading("When the pointer crosses".into())];
        if !self.animate {
            v.push(Block::Banner {
                text: "Animations are off in Windows".into(),
                sub: "Settings › Accessibility › Visual effects › Animation effects. oneCursor follows that: only the glow near a side is shown.".into(),
                tone: Tone::Quiet,
                ctls: Vec::new(),
            });
        }
        v.push(Block::Group(vec![
            Field::new("Animate crossings", on(f.glow, A_GLOW)).note("A short animation where the pointer leaves and arrives, and a glow as it nears a device"),
        ]));
        if f.glow {
            v.push(Block::Cards {
                items: Animation::ALL.iter().zip(subs).map(|(a, s)| (a.label().to_string(), s.to_string())).collect(),
                selected: Animation::ALL.iter().position(|a| *a == f.animation).unwrap_or(0),
                tag: tag(A_STYLE, 0, 0),
                color: if f.device_colour { self.settings.devices.first().map_or(hex(f.accent.rgb()), |d| self.color_of(d.id)) } else { hex(f.accent.rgb()) },
            });
            v.push(Block::Note("Choose one to see it play at the right side of your screen.".into()));
            let mut look = vec![Field::new("Each device's own colour", on(f.device_colour, A_DEV_COLOUR)).note("The colour it has on the picture, so you can tell where you're going")];
            if !f.device_colour {
                look.push(Field::new(
                    "Colour",
                    vec![Ctl::Swatches { colors: Accent::ALL.iter().map(|a| hex(a.rgb())).collect(), selected: Accent::ALL.iter().position(|a| *a == f.accent).unwrap_or(0), tag: tag(A_ACCENT, 0, 0) }],
                ));
            }
            look.push(Field::new(
                "Size",
                vec![Ctl::Slider { steps: SIZES.len(), value: size_i, label: format!("{}×", SIZES[size_i]), tag: tag(A_SIZE, 0, 0) }, button("Play", tag(A_PREVIEW, 0, 0), Look::Normal)],
            ));
            v.push(Block::Group(look));
        }
        v.extend([
            Block::Heading("Sounds".into()),
            Block::Group(vec![
                Field::new("When the pointer crosses", on(f.sound, A_SOUND)).note("A soft pop going over, a tink coming back"),
                Field::new("When a device connects", on(f.connect_sound, A_CONNECT_SOUND)).note("Not for one that was only gone for a moment"),
            ]),
        ]);
        v
    }

    fn shortcuts_blocks(&self) -> Vec<Block> {
        let keys = |k: &[&str]| vec![Ctl::Keys(k.iter().map(|s| s.to_string()).collect())];
        let text = |s: &str| vec![Ctl::Text(s.into())];
        vec![
            Block::Heading("Come back to this PC".into()),
            Block::Group(vec![
                Field::new("From anywhere, at any time", keys(&["Ctrl", "Ctrl", "Ctrl"])).note("The left Ctrl key three times, quickly"),
                Field::new("Straight back, however many devices away", keys(&["Ctrl", "Alt", "0"])),
            ]),
            Block::Heading("Go to a device".into()),
            Block::Group(vec![
                Field::new("Device 1 to 9", keys(&["Ctrl", "Alt", "1…9"])).note("Its number is under its name in Arrange. Again to come back"),
                Field::new("The last device, and back", keys(&["Ctrl", "Alt", "W"])),
                Field::new("Use these keys on this PC", switch(self.prefs.keys, tag(A_KEYS, 0, 0)))
                    .note("Turn off if another program needs them. Keys for a device that isn't connected always go to your programs"),
            ]),
            Block::Heading("While on a device".into()),
            Block::Group(vec![
                Field::new("Type this PC's copied text there", keys(&["Ctrl", "Alt", "V"])).note("Letters, digits and signs of a US keyboard. Any key stops it"),
                Field::new("Show or hide an iPhone or iPad's keyboard", keys(&["Ctrl", "Alt", "K"])).note("It hides while a keyboard is connected"),
            ]),
            Block::Note("Copying from a device back to this PC isn't possible: a keyboard and mouse only send.".into()),
            Block::Heading("Touchpad, while on a device".into()),
            Block::Group(vec![
                Field::new("Two fingers", text("Scroll")).note("Pinch zooms on a computer"),
                Field::new("Three or four fingers up", text("Home")).note("iPhone, iPad, Android. On a computer: its open windows"),
                Field::new("Three or four fingers sideways", text("Back")).note("Android. On a computer: switch windows or desktops"),
            ]),
            Block::Banner {
                text: "Does Windows react to the swipes as well?".into(),
                sub: "Windows sees them too. In its touchpad settings, set the three- and four-finger swipes to Nothing, and only the device reacts.".into(),
                tone: if system::swipes_off() { Tone::Good } else { Tone::Quiet },
                ctls: vec![button("Open touchpad settings", tag(A_TOUCHPAD_SETTINGS, 0, 0), Look::Normal)],
            },
        ]
    }

    fn settings_blocks(&self) -> Vec<Block> {
        let h = self.health();
        let on = |v: bool, t: u32| switch(v, tag(t, 0, 0));
        let theme = match self.prefs.theme {
            ThemeChoice::Windows => 0,
            ThemeChoice::Light => 1,
            ThemeChoice::Dark => 2,
        };
        let bt = if h.good { format!("Devices find this PC as “{}”", pc_name()) } else { h.title.clone() };
        vec![
            Block::Heading("Start".into()),
            Block::Group(vec![
                Field::new("Start with Windows", on(system::login_item(), A_LOGIN)).note("Quietly, near the clock, so your devices are ready"),
                Field::new("Open this window when I start oneCursor", on(self.settings.show_window, A_SHOWWIN)),
            ]),
            Block::Heading("Look".into()),
            Block::Group(vec![
                Field::new("Colours", vec![Ctl::Seg { items: vec!["Same as Windows".into(), "Light".into(), "Dark".into()], selected: theme, tag: tag(A_THEME, 0, 0) }]),
                Field::new(
                    "Text size",
                    vec![Ctl::Select { items: SIZES_PCT.iter().map(|p| format!("{p}%")).collect(), selected: SIZES_PCT.iter().position(|p| *p == self.prefs.size).unwrap_or(0), tag: tag(A_TEXT_SIZE, 0, 0) }],
                )
                .note("On top of the text size set in Windows"),
            ]),
            Block::Heading("Behaviour".into()),
            Block::Group(vec![
                Field::new("Stay on this PC in full-screen games", on(self.prefs.games, A_GAMES)).note("Pushing at the side of the screen then never leaves the game; shortcuts still do"),
                Field::new("Pause oneCursor", on(self.settings.paused, A_PAUSE)).note("Everything stays on this PC until you resume"),
            ]),
            Block::Heading("Bluetooth".into()),
            Block::Group(vec![
                Field::new("Bluetooth", vec![Ctl::Status { text: h.word, tone: if h.good { Tone::Good } else { Tone::Attention } }]).note(bt),
                Field::new("Something not connecting?", vec![button("Check again", tag(A_REFRESH_BT, 0, 0), Look::Normal), button("Bluetooth settings", tag(A_OPEN_BT, 0, 0), Look::Normal)]),
            ]),
            Block::Heading("Leave".into()),
            Block::Group(vec![
                Field::new("Quit oneCursor", vec![button("Quit", tag(A_QUIT, 0, 0), Look::Normal)]).note("Closing this window keeps it running near the clock; quitting stops it"),
            ]),
        ]
    }

    fn help_blocks(&self) -> Vec<Block> {
        let keys = |k: &[&str]| vec![Ctl::Keys(k.iter().map(|s| s.to_string()).collect())];
        let q = |a: &str, b: &str| [Block::Heading(a.into()), Block::Note(b.into())];
        let go = |title: &str, t: u32| vec![button(title, tag(t, 0, 0), Look::Normal)];
        let mut v = vec![
            Block::Heading("Pointer gone? Get it back".into()),
            Block::Group(vec![
                Field::new("Press the left Ctrl key three times", keys(&["Ctrl", "Ctrl", "Ctrl"])).note("Brings the pointer and keyboard back to this PC, always"),
                Field::new("Or lock the PC and unlock it", keys(&["Win", "L"])).note("Windows takes the keyboard back for that, whatever happens"),
            ]),
            Block::Heading("How it works".into()),
            Block::Steps(vec![
                ("Add".into(), "This PC looks like a Bluetooth keyboard and mouse to your device. Pair it there once.".into()),
                ("Arrange".into(), "Drag each device to where it sits. Its coloured line is where the pointer crosses.".into()),
                ("Cross".into(), "Push the pointer through the line. Mouse, touchpad and keyboard work there until you push back.".into()),
            ]),
        ];
        v.extend(q("The device doesn't list this PC", "Keep its Bluetooth page open for half a minute. If this PC is listed there from before, forget it and pair again. The status at the bottom left should say Ready."));
        v.extend(q("What Bluetooth does this PC need?", "An adapter that can act as a keyboard. Its makers call that the “Bluetooth LE peripheral role”. Many recent laptops have it. If yours doesn't, look for a USB adapter with Bluetooth 5 or later, and buy it where you can return it: the box rarely says. Turn the built-in Bluetooth off in Device Manager first, as Windows uses only one."));
        v.extend(q("The iPhone shows no pointer", "Turn on Settings › Accessibility › Touch › AssistiveTouch on the iPhone. An iPad shows it by itself."));
        v.extend(q("Can I see the device's screen here?", "Yes, for computers and most Android phones and tablets: choose the device in Arrange, then “See its screen”. A computer shares it from its browser, an Android device as to a wireless display. The picture goes over your own network. Films and some banking apps stay black: they forbid it. iPhones and iPads can't yet, as Apple devices send their screen only to AirPlay displays."));
        v.extend(q("The other computer can't open the sharing page", "Both must be on the same network, and guest networks often keep devices apart. If Windows asked whether to let oneCursor through its firewall, it must be allowed."));
        v.extend(q("Can it control my TV?", "Not yet. Android TV and Google TV mostly list only remotes and keyboards when they search, and to them a PC isn't one. If yours does list this PC, choose “Something else” when you add it."));
        v.extend(q("My Android phone pairs but never connects here", "Some Android phones insist on an older kind of Bluetooth that Windows doesn't let programs use as a keyboard. Close the Bluetooth page in Windows Settings, forget this PC on the phone, and pair once more; if it still doesn't connect, that phone can't be used."));
        v.extend(q("It says connected, but nothing moves", "On the device, turn Bluetooth off and on again. If that doesn't help, remove the device here, forget this PC on the device, and add it again."));
        v.extend(q("It doesn't cross while some windows are in front", "Windows keeps the keyboard and mouse for programs run as administrator. Click any other window first."));
        v.extend(q("Letters come out wrong", "The device decides what each key types. Set its hardware keyboard language to match your keyboard."));
        v.extend([
            Block::Heading("Your privacy".into()),
            Block::Note(
                "While the pointer is on a device, oneCursor passes your keys, clicks, scrolling and touchpad gestures to that device, over encrypted Bluetooth. Copied text is read only when you press Ctrl+Alt+V there. None of it is recorded, and oneCursor never connects to the internet. When you ask to see a device's screen, its picture comes over your own network straight to this PC, is shown, and is not kept. Its settings and a log of what the program does (without anything you type) stay on this PC."
                    .into(),
            ),
            Block::Buttons(vec![button("Privacy policy", tag(A_PRIVACY, 0, 0), Look::Normal)]),
            Block::Heading("About".into()),
            Block::Group(vec![
                Field::new("Version", vec![Ctl::Text(oc_windows::gfx::APP_VERSION.into())]),
                Field::new("Website", go("Open", A_WEBSITE)),
                Field::new("Report a problem or ask", go("Open", A_REPORT)).note("Diagnostics and the log help; look through them before you share them"),
                Field::new("Diagnostics", go("Show", A_DOCTOR)).note("Bluetooth adapter, displays, devices, speed. Ctrl+C copies it"),
                Field::new("Log", go("Open", A_LOG)).note("What the program did, never what you typed"),
                Field::new("Open-source licences", go("Open", A_LICENCES)),
            ]),
        ]);
        v
    }
}

/// Marks a button's tag as the "yes" of a question: buttons report no value of their own.
const YES: u32 = 1;

#[cfg(test)]
mod tests {
    use super::*;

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
    fn new_devices_never_lie_on_one_another() {
        let mut s = Settings::default();
        for i in 0..8 {
            let id = s.register(&format!("p{i}"));
            s.set_kind(id, DeviceKind::Android);
            let (p, e, sp) = free_spot(&s, id);
            let d = s.by_id_mut(id).unwrap();
            (d.parent, d.edge, d.span) = (p, e, sp);
        }
        for a in &s.devices {
            for b in s.devices.iter().filter(|b| b.id > a.id && b.parent == a.parent && b.edge == a.edge) {
                assert!(!overlap(a.span, b.span), "{} on {}", a.name, b.name);
            }
        }
    }

    #[test]
    fn a_device_pushed_aside_does_not_land_on_others() {
        let mut s = Settings::default();
        let ids: Vec<_> = (0..4).map(|i| s.register(&format!("p{i}"))).collect();
        for (id, edge, span) in [(ids[0], Edge::Left, SPANS[0]), (ids[1], Edge::Right, SPANS[1]), (ids[2], Edge::Right, SPANS[2]), (ids[3], Edge::Bottom, SPANS[0])] {
            let d = s.by_id_mut(id).unwrap();
            (d.kind, d.edge, d.span, d.parent) = (DeviceKind::Android, edge, span, None);
        }
        // The one on half of the right side goes to the left, where a whole-side one is.
        let before: Vec<_> = s.devices.iter().map(|d| (d.id, d.parent, d.edge)).collect();
        s.set_edge(ids[1], Edge::Left);
        untangle(&mut s, ids[1], &before);
        assert_eq!(s.by_id(ids[1]).unwrap().edge, Edge::Left);
        // The bystander stays where it was.
        assert_eq!((s.by_id(ids[2]).unwrap().edge, s.by_id(ids[2]).unwrap().span), (Edge::Right, SPANS[2]));
        for a in &s.devices {
            for b in s.devices.iter().filter(|b| b.id > a.id && b.parent == a.parent && b.edge == a.edge) {
                assert!(!overlap(a.span, b.span), "{} on {}", a.name, b.name);
            }
        }
    }

    #[test]
    fn a_saved_layout_stays_as_saved_and_newer_devices_make_room() {
        let mut s = Settings::default();
        let a = s.register("a");
        s.set_kind(a, DeviceKind::Computer);
        s.place(a, None, Edge::Left, SPANS[0]);
        s.save_layout("Home");
        s.place(a, None, Edge::Top, SPANS[0]);
        s.save_layout("Office");
        let b = s.register("b");
        s.set_kind(b, DeviceKind::Android);
        s.place(b, None, Edge::Left, SPANS[0]);
        assert!(use_saved_layout(&mut s, "Home"));
        assert_eq!(s.by_id(a).unwrap().edge, Edge::Left);
        assert_ne!(s.by_id(b).unwrap().edge, Edge::Left);
        assert!(use_saved_layout(&mut s, "Office"));
        assert_eq!(s.by_id(a).unwrap().edge, Edge::Top);
    }

    #[test]
    fn what_sat_beside_a_removed_device_takes_its_place() {
        let mut s = Settings::default();
        let (a, b, c) = (s.register("a"), s.register("b"), s.register("c"));
        for id in [a, b, c] {
            s.set_kind(id, DeviceKind::Android);
        }
        s.place(a, None, Edge::Top, SPANS[0]);
        assert!(s.place(b, Some(a), Edge::Top, SPANS[0]));
        remove_device(&mut s, a);
        let d = s.by_id(b).unwrap();
        assert_eq!((d.parent, d.edge), (None, Edge::Top));
        assert_ne!(s.by_id(c).unwrap().edge, Edge::Top);
    }

    #[test]
    fn a_device_paired_again_keeps_its_name_place_and_layouts() {
        let mut s = Settings::default();
        let old = s.register("old-address");
        s.set_kind(old, DeviceKind::Iphone);
        s.rename(old, "Work phone", "");
        s.place(old, None, Edge::Top, SPANS[0]);
        s.save_layout("Desk");
        let new = s.register("new-address");
        assert!(join_devices(&mut s, new, old));
        assert_eq!(s.devices.len(), 1);
        let d = s.by_id(old).unwrap();
        assert_eq!((d.peer.as_str(), d.name.as_str(), d.edge), ("new-address", "Work phone", Edge::Top));
        assert_eq!(s.layouts[0].places.iter().filter(|p| p.peer == "new-address").count(), 1);
    }

    #[test]
    fn names_the_user_chose_are_told_from_given_ones() {
        assert!(is_default_name("iPhone") && is_default_name("Android tablet 2") && is_default_name("Device 11"));
        assert!(!is_default_name("iPhone of Sam") && !is_default_name("TV room") && !is_default_name("Android "));
    }

    #[test]
    fn symbol_pick_values_cover_every_chip() {
        // pick_tag reports 0 for initials and i + 1 for picks[i]: every chip maps somewhere.
        assert!(SYMBOL_PICKS.iter().all(|s| oc_config::clean_symbol(s).as_deref() == Some(*s)));
    }
}
