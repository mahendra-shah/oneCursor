//! The oneCursor window, app side: builds the window's `Model` from settings and
//! live state, and handles its `Event`s. Ported from the Mac app (`mod mac` in
//! main.rs: `window_model`, `inspector_blocks`, `devices_blocks`, …).
//!
//! Builders run on the core thread, sometimes from inside an input hook callback
//! (a crossing updates the window): nothing here may block.

use super::{
    A_ACCENT, A_ADD_DONE, A_ADD_KIND, A_ARRANGE_DEV, A_ATTACH, A_CARD_PREVIEW, A_CONNECT_CARDS, A_CONNECT_SOUND, A_CONTROL, A_DEV_COLOUR, A_DOCTOR,
    A_EDGE, A_EMOJI, A_FORGET, A_GLOW, A_KIND, A_LANDSCAPE, A_LAYOUT, A_LAYOUT_DELETE, A_LAYOUT_NEW, A_LAYOUT_RENAME, A_LAYOUT_USE, A_LOG,
    A_LOGIN, A_NAME, A_OPEN_BT, A_PAIR, A_PAUSE, A_PREVIEW, A_QUIT, A_REFRESH_BT, A_SCROLL, A_SELECT, A_SHOW_DEV, A_SHOW_OFFLINE, A_SHOWWIN,
    A_SIZE, A_SOUND, A_SPAN, A_SPEED, A_STYLE, A_SYMBOL, A_SYMBOL_PICK, A_TV, App, EDGES, SIZES, SPEEDS, ToUi, tag, untag,
};
use oc_config::{Accent, Animation, Device, DeviceKind, Edge, SPANS, TvControl};
use oc_engine::TargetId;
use oc_windows::arrange::{Event, Meter, Model, Page, Shape, Tile, device_color};
use oc_windows::peripheral::AdapterInfo;
use oc_windows::sheet::{Block, Ctl, Field, Look, Tone};
use oc_windows::system;
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// The kinds "Add a device" has steps for.
const ADD_KINDS: [&str; 4] = ["iPhone or iPad", "Android phone or tablet", "Windows PC or Mac", "Something else"];
/// Symbols offered with one click; any other can be typed or picked in the emoji panel.
const SYMBOL_PICKS: [&str; 17] = ["💼", "🏠", "💻", "🖥️", "📱", "📲", "⌨️", "🎮", "📺", "🎧", "🎨", "🎬", "📚", "🧪", "🚀", "❤️", "⭐"];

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

fn ago(ms: f64) -> String {
    let s = (ms / 1000.0).max(0.0) as u64;
    match s {
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", s / 60),
        _ => format!("{} h ago", s / 3600),
    }
}

/// This PC's name as devices list it once paired (Windows advertises under it).
fn pc_name() -> String {
    std::env::var("COMPUTERNAME").ok().filter(|n| !n.trim().is_empty()).unwrap_or_else(|| "this PC".into())
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

/// Measured resource use, shown on the General page and in the sidebar meter.
#[derive(Default)]
pub struct Resources {
    /// Memory right after launch (MB).
    pub launch_mb: f64,
    /// CPU sampling window: (time ms, CPU seconds) at its start.
    mark: Option<(f64, f64)>,
    /// CPU over the last sample window (% of one core).
    now: f64,
    /// Smoothed CPU while idle (not controlling, window untouched).
    idle: Option<f64>,
    /// CPU during the last session on a device.
    pub controlling: Option<f64>,
    /// Median pointer-to-radio latency of the last session (ms).
    pub latency_p50: Option<f64>,
    /// When the window last had a click or change (ms): such samples aren't idle.
    ui_at: f64,
}

#[derive(Default)]
pub struct ViewState {
    /// The window is open: send it a model after every change.
    pub open: bool,
    pub page: Page,
    pub selected: Option<TargetId>,
    /// Started at sign-in (don't open the window by itself).
    pub login: bool,
    /// The Arrange inspector shows "Add a device" (steps, what is waiting, what just connected).
    pub adding: bool,
    /// Which kind of device "Add a device" shows the steps for (`ADD_KINDS`).
    add_kind: usize,
    /// A device added just now: its panel opens with a welcome until another is chosen.
    pub new_device: Option<TargetId>,
    /// The next model moves the devices to their places with a glide.
    animate: Cell<bool>,
    /// Latest connections and disconnections, newest first: (when ms, text).
    activity: VecDeque<(f64, String)>,
    /// Bluetooth adapter facts, read once at launch (reading them blocks briefly).
    pub adapter: AdapterInfo,
    pub res: Resources,
    /// The layout a rename prompt is open for.
    renaming: Option<String>,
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
        device_color(self.settings.devices.iter().position(|d| d.id == id).unwrap_or(0))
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
            format!(
                "Reconnect from the computer: turn its Bluetooth off and on, or choose “{pc}” in its Bluetooth settings. If this PC asks to allow the pairing, accept it."
            )
        } else {
            format!("Turn on Bluetooth on the device and bring it near; it reconnects by itself. If it doesn't, tap “{pc}” in its Bluetooth settings.")
        }
    }

    /// A device connected or disconnected (from `update_link_for`).
    pub(super) fn note_link(&mut self, id: TargetId, connected: bool) {
        if connected && self.view.adding {
            // The device being added just arrived: show it.
            self.view.adding = false;
            self.view.selected = Some(id);
        }
        let now = self.now();
        let what = format!("{} {}", self.name_of(id), if connected { "connected" } else { "disconnected" });
        self.view.activity.push_front((now, what));
        self.view.activity.truncate(4);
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
        r.now = pct;
        // Idle: not on a device, and the window (if open) untouched for this sample.
        if !self.engine.is_remote() && now - r.ui_at > 2500.0 {
            r.idle = Some(match r.idle {
                Some(v) => 0.8 * v + 0.2 * pct,
                None => pct,
            });
        }
    }

    fn meter(&self) -> Meter {
        Meter {
            bluetooth: self.bt_on,
            paused: self.settings.paused,
            connected: self.settings.devices.iter().filter(|d| self.engine.is_linked(d.id)).count(),
            total: self.settings.devices.len(),
            memory: format!("{:.1} MB", system::memory_mb()),
            cpu: format!("{:.1}%", self.view.res.now),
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
        s.push_str(&format!("\nSettings in use: {}\n", self.settings_path.display()));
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

    /// Ask for a name and save the desk as a new layout (answer: `Event::Text`).
    fn ask_new_layout(&mut self) {
        let suggestion = ["Home desk", "Office", "Travel", "Studio", "Couch"].get(self.settings.layouts.len()).copied().unwrap_or("Layout");
        self.ui.send(ToUi::Prompt {
            title: "Save this desk as a layout".into(),
            message: "Every device and where it sits. Switch layouts from the top of Arrange, and devices move back into place.".into(),
            default: suggestion.into(),
            ok: "Save".into(),
            tag: tag(A_LAYOUT_NEW, 0, 0),
        });
    }

    /// Switch to the `i`-th layout (top of Arrange, the inspector, or the tray).
    pub(super) fn choose_layout(&mut self, i: usize) {
        let Some(name) = self.settings.layouts.get(i).map(|l| l.name.clone()) else { return };
        if self.engine.is_remote() {
            self.run_engine(|e, now, out| e.suspend(now, out));
        }
        if self.settings.use_layout(&name) {
            log!("layout: {name}");
            self.view.animate.set(true);
            self.save();
            self.sync_targets();
        }
    }

    /// "Add a device" in Arrange, waiting for one to connect.
    pub(super) fn start_adding(&mut self) {
        self.view.page = Page::Arrange;
        self.view.selected = None;
        self.view.adding = true;
        log!("add a device: waiting for one to connect");
        if self.bt_on {
            self.periph.ensure_advertising();
        }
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
                let what = self.settings.by_id(id).map(|d| self.settings.placement_label(d)).unwrap_or_default();
                log!("arrange: {} → {}{}", self.name_of(id), what, if ok { "" } else { " (that spot is not allowed)" });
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
                        if self.settings.save_layout(&text) {
                            log!("layout saved: {}", text.trim());
                            self.save();
                        }
                    }
                    A_LAYOUT_RENAME => {
                        if let Some(old) = self.view.renaming.take()
                            && self.settings.rename_layout(&old, &text)
                        {
                            log!("layout renamed: {old} → {}", text.trim());
                            self.save();
                        }
                    }
                    _ => {}
                }
            }
            Event::Closed => {
                self.view.open = false;
                // Closing the window ends "Add a device".
                self.view.adding = false;
            }
        }
        self.update_ui();
    }

    fn on_window_form(&mut self, t: u32, v: f64) {
        let (action, id, val) = untag(t);
        match action {
            A_SELECT => {
                self.view.selected = Some(id);
                self.view.adding = false;
            }
            A_ARRANGE_DEV => {
                self.view.selected = Some(id);
                self.view.page = Page::Arrange;
            }
            A_SHOWWIN => {
                self.settings.show_window = !self.settings.show_window;
                self.save();
            }
            A_FORGET => {
                self.view.selected = None;
                self.on_form(t, v);
            }
            A_REFRESH_BT => {
                log!("refreshing Bluetooth: advertising, and each device's connection");
                self.periph.ensure_advertising();
                let peers: Vec<String> = self.settings.devices.iter().map(|d| d.peer.clone()).collect();
                for p in peers {
                    self.update_link_for(&p);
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
            // The window puts the caret in the symbol field and opens the emoji panel,
            // which types into it (arrives as `Event::Text` with A_SYMBOL).
            A_EMOJI => self.ui.send(ToUi::EmojiPanel(tag(A_SYMBOL, id, 0))),
            // Everything about adding a device stays on Arrange, where it will appear.
            A_PAIR => self.start_adding(),
            A_ADD_DONE => self.view.adding = false,
            A_ADD_KIND => self.view.add_kind = (v.max(0.0) as usize).min(ADD_KINDS.len() - 1),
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
                // The card of a connected device (or the first one) as it would appear.
                let pick = self.settings.devices.iter().find(|d| self.engine.is_linked(d.id)).or(self.settings.devices.first()).map(|d| d.id);
                if let Some(id) = pick {
                    self.preview_card(id);
                }
            }
            A_LAYOUT => self.choose_layout(v.max(0.0) as usize),
            A_LAYOUT_USE => self.choose_layout(val),
            A_LAYOUT_NEW => self.ask_new_layout(),
            A_LAYOUT_RENAME => {
                if let Some(name) = self.settings.layouts.get(val).map(|l| l.name.clone()) {
                    self.view.renaming = Some(name.clone());
                    self.ui.send(ToUi::Prompt { title: "Rename layout".into(), message: String::new(), default: name, ok: "Rename".into(), tag: t });
                }
            }
            A_LAYOUT_DELETE => {
                if let Some(name) = self.settings.layouts.get(val).map(|l| l.name.clone()) {
                    self.settings.delete_layout(&name);
                    log!("layout deleted: {name}");
                    self.save();
                }
            }
            A_DOCTOR => self.show_diagnostics(),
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
        // Nothing chosen: show a device still waiting to be set up, if any.
        let selected = self
            .view
            .selected
            .filter(|id| self.settings.by_id(*id).is_some())
            .or_else(|| self.settings.devices.iter().find(|d| d.kind == DeviceKind::Unknown).map(|d| d.id));
        let adding = self.view.adding && self.view.selected.is_none();
        Model {
            page: self.view.page,
            tiles,
            selected: if adding { None } else { selected },
            inspector: if adding { self.add_blocks() } else { self.inspector_blocks(selected) },
            page_blocks: match self.view.page {
                Page::Arrange => Vec::new(),
                Page::Devices => self.devices_blocks(),
                Page::Feedback => self.feedback_blocks(),
                Page::Shortcuts => self.shortcuts_blocks(),
                Page::General => self.general_blocks(),
            },
            header: self.header(),
            hidden,
            meter: self.meter(),
            animate: self.view.animate.take(),
        }
    }

    /// Controls at the right of the Arrange header: layouts, offline devices, adding.
    fn header(&self) -> Vec<Ctl> {
        let mut h = Vec::new();
        if self.settings.layouts.is_empty() {
            h.push(Ctl::Button { title: "Save layout…".into(), tag: tag(A_LAYOUT_NEW, 0, 0), look: Look::Ghost });
        } else {
            h.push(Ctl::Seg {
                items: self.settings.layouts.iter().map(|l| l.name.clone()).collect(),
                selected: self.settings.layout.as_ref().and_then(|n| self.settings.layouts.iter().position(|l| &l.name == n)).unwrap_or(usize::MAX),
                tag: tag(A_LAYOUT, 0, 0),
            });
            h.push(Ctl::Button { title: "+".into(), tag: tag(A_LAYOUT_NEW, 0, 0), look: Look::Ghost });
        }
        h.push(Ctl::Text("Show offline".into()));
        h.push(Ctl::Switch { on: self.settings.show_offline, tag: tag(A_SHOW_OFFLINE, 0, 0), locked: false });
        h.push(Ctl::Button { title: "Pair a device".into(), tag: tag(A_PAIR, 0, 0), look: Look::Normal });
        h
    }

    /// The Arrange inspector while adding a device: what to do on the device, what
    /// is waiting, and what just connected. A device that connects shows up on the
    /// canvas and takes this panel's place.
    fn add_blocks(&self) -> Vec<Block> {
        let a = &self.view.adapter;
        let sub = if !a.present {
            "No Bluetooth adapter found on this PC"
        } else if !self.bt_on {
            "Bluetooth is off on this PC"
        } else {
            "Waiting for a device to connect…"
        };
        let mut v = vec![
            Block::Title { text: "Add a device".into(), sub: sub.into(), dot: None },
            Block::Group(vec![Field::new(
                "Adding",
                vec![Ctl::Select { items: ADD_KINDS.iter().map(|k| k.to_string()).collect(), selected: self.view.add_kind, tag: tag(A_ADD_KIND, 0, 0) }],
            )]),
            Block::Steps(self.add_steps()),
            Block::Note(format!("Devices list this PC by its Bluetooth name, “{}”. If Windows asks to allow the pairing, accept it.", pc_name())),
            Block::Buttons(vec![
                Ctl::Button { title: "Bluetooth settings".into(), tag: tag(A_OPEN_BT, 0, 0), look: Look::Normal },
                Ctl::Button { title: "Done".into(), tag: tag(A_ADD_DONE, 0, 0), look: Look::Ghost },
            ]),
        ];
        if !self.view.activity.is_empty() {
            let now = self.now();
            v.push(Block::Heading("Just now".into()));
            v.extend(self.view.activity.iter().map(|(t, what)| Block::Note(format!("{what} · {}", ago(now - t)))));
        }
        let waiting: Vec<&Device> = self.settings.devices.iter().filter(|d| !d.hidden && !self.engine.is_linked(d.id)).collect();
        if !waiting.is_empty() {
            v.push(Block::Heading("Already added, not connected".into()));
            v.push(Block::Group(
                waiting
                    .iter()
                    .map(|d| {
                        let (status, _) = self.peer_status(d);
                        // Rows are narrow: a short reason here, the full advice when selected.
                        let why = if d.kind == DeviceKind::Computer { "Reconnect from the computer's Bluetooth settings" } else { "Out of range, or its Bluetooth is off" };
                        Field::new(d.label(), vec![Ctl::Status { tone: Self::tone_for(&status, false), text: status }])
                            .note(why)
                            .dot(self.color_of(d.id))
                            .link(tag(A_SELECT, d.id, 0))
                    })
                    .collect(),
            ));
        }
        v
    }

    /// The steps on the device being added, for the kind chosen in the panel.
    fn add_steps(&self) -> Vec<(String, String)> {
        let pc = pc_name();
        let s = |a: &str, b: String| (a.to_string(), b);
        match self.view.add_kind {
            // iPhone or iPad
            0 => vec![
                s("Open Bluetooth", "On the iPhone or iPad: Settings › Bluetooth.".into()),
                s(&format!("Tap {pc}"), "Under Other Devices. Accept the pairing on the device and on this PC.".into()),
                s("Show the pointer", "Settings › Accessibility › Touch › AssistiveTouch on. Then drag it here to where it sits.".into()),
            ],
            // Android
            1 => vec![
                s("Open Bluetooth", "Settings › Connected devices › Pair new device. Keep it open until it pairs.".into()),
                s(&format!("Tap {pc}"), "Confirm the code on both. This works when the phone pairs over Bluetooth LE.".into()),
                s("Place it", "It appears here by itself. Drag it to where it sits.".into()),
            ],
            // Windows PC or Mac
            2 => vec![
                s(
                    "Open Bluetooth",
                    "On a PC: Settings › Bluetooth & devices › Add device › Bluetooth. On a Mac: System Settings › Bluetooth.".into(),
                ),
                s(&format!("Choose {pc}"), "Pick the entry shown as a keyboard or computer, not audio. Confirm the code on both sides.".into()),
                s("Place it", "It appears here by itself. Drag it to the side where the computer sits.".into()),
            ],
            // Anything else
            _ => vec![
                s("Open Bluetooth", "On the device, open the settings that list new Bluetooth devices.".into()),
                s(&format!("Choose {pc}"), "Accept the code on both sides.".into()),
                s("Place it", "It appears here by itself. Drag it to where it sits.".into()),
            ],
        }
    }

    /// The Arrange inspector: the selected device, or this PC.
    fn inspector_blocks(&self, selected: Option<TargetId>) -> Vec<Block> {
        let Some((n, d)) = selected.and_then(|id| self.settings.devices.iter().enumerate().find(|(_, d)| d.id == id)) else {
            return self.desk_blocks();
        };
        let (status_label, linked) = self.peer_status(d);
        let state = status_label.to_lowercase();
        let shortcut = if n < 9 { format!(" · Ctrl+Alt+{}", n + 1) } else { String::new() };
        let candidates = self.settings.attach_candidates(d.id);
        let mut beside = vec!["This PC".to_string()];
        beside.extend(candidates.iter().filter_map(|c| self.settings.by_id(*c)).map(|p| p.name.clone()));
        let unknown = d.kind == DeviceKind::Unknown;
        let kinds: Vec<String> = DeviceKind::ALL.iter().map(|k| k.label().to_string()).collect();
        let mut input = Vec::new();
        // A new device chooses its type at the top instead.
        if !unknown {
            input.push(Field::new(
                "Type",
                vec![Ctl::Select {
                    items: kinds.clone(),
                    // Not set yet: the selector reads "Choose…".
                    selected: DeviceKind::ALL.iter().position(|k| *k == d.kind).unwrap_or(usize::MAX),
                    tag: tag(A_KIND, d.id, 0),
                }],
            ));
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
        if d.is_ios() && self.engine.is_linked(d.id) {
            input.push(
                Field::new("On-screen keyboard", vec![Ctl::Button { title: "Show or hide".into(), tag: tag(super::A_KEYBOARD, d.id, 0), look: Look::Normal }])
                    .note("iOS hides it while a keyboard is connected. Also Ctrl+Alt+K while on it"),
            );
        }
        if d.kind == DeviceKind::AndroidTv {
            input.push(Field::new(
                "Control",
                vec![Ctl::Seg { items: vec!["Pointer".into(), "D-pad".into()], selected: usize::from(d.tv_control == TvControl::Dpad), tag: tag(A_TV, d.id, 0) }],
            ));
        }
        let mut v = Vec::new();
        if unknown {
            v.push(Block::Title { text: "New device".into(), sub: format!("{state}{shortcut}"), dot: Some(self.color_of(d.id)) });
            v.push(Block::Note("Bluetooth doesn't say what it is. Choose its type, then drag it to the edge of your screen it really sits beside.".into()));
            v.push(Block::Group(vec![Field::new("This is", vec![Ctl::Select { items: kinds, selected: usize::MAX, tag: tag(A_KIND, d.id, 0) }])]));
        } else {
            v.push(Block::Title { text: d.label(), sub: format!("{} · {state}{shortcut}", d.kind.label()), dot: Some(self.color_of(d.id)) });
        }
        if self.view.new_device == Some(d.id) {
            v.push(Block::Group(vec![
                Field::new("Added just now", vec![Ctl::Status { text: status_label.clone(), tone: Self::tone_for(&status_label, linked) }])
                    .note("Name it, then drag it to where it really sits"),
            ]));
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
        let forget = Ctl::Button { title: "Forget…".into(), tag: tag(A_FORGET, d.id, 0), look: Look::Danger };
        if self.settings.paused {
            v.push(Block::Note("Capturing is paused — resume oneCursor to control connected devices.".into()));
            v.push(Block::Buttons(vec![Ctl::Button { title: "Resume".into(), tag: tag(A_PAUSE, 0, 0), look: Look::Normal }, forget]));
        } else if linked {
            v.push(Block::Buttons(vec![Ctl::Button { title: "Control now".into(), tag: tag(A_CONTROL, d.id, 0), look: Look::Normal }, forget]));
        } else {
            v.push(Block::Note(self.offline_hint(d)));
            v.push(Block::Buttons(vec![Ctl::Button { title: "Bluetooth settings".into(), tag: tag(A_OPEN_BT, 0, 0), look: Look::Normal }, forget]));
        }
        v
    }

    /// The inspector with nothing selected: this PC, its devices and layouts.
    fn desk_blocks(&self) -> Vec<Block> {
        let displays = self.monitors.len();
        let count = self.settings.devices.len();
        let hidden_manual = self.settings.devices.iter().filter(|d| d.hidden).count();
        let hidden_offline =
            if self.settings.show_offline { 0 } else { self.settings.devices.iter().filter(|d| !d.hidden && !self.engine.is_linked(d.id)).count() };
        let linked = self.settings.devices.iter().filter(|d| self.engine.is_linked(d.id)).count();
        let mut v = vec![Block::Title {
            text: "Your desk".into(),
            sub: if count == 0 {
                format!("{displays} display{} · no devices yet", plural(displays))
            } else {
                format!("{linked} of {count} connected · {displays} display{}", plural(displays))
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
        if count == 0 {
            v.push(Block::Note("Add your first device and it appears here as soon as it connects.".into()));
            v.push(Block::Buttons(vec![Ctl::Button { title: "Add a device".into(), tag: tag(A_PAIR, 0, 0), look: Look::Primary }]));
            return v;
        }
        v.push(Block::Heading("Devices".into()));
        v.push(Block::Group(
            self.settings
                .devices
                .iter()
                .map(|d| {
                    let (status, linked) = self.peer_status(d);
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
            v.push(Block::Note("Save this desk as a layout, then arrange another for elsewhere. Switching puts every device back where it sat.".into()));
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
        let mut btns = vec![Ctl::Button { title: "Save as new…".into(), tag: tag(A_LAYOUT_NEW, 0, 0), look: Look::Normal }];
        if let Some(i) = self.settings.layout.as_ref().and_then(|n| self.settings.layouts.iter().position(|l| &l.name == n)) {
            btns.push(Ctl::Button { title: "Rename…".into(), tag: tag(A_LAYOUT_RENAME, 0, i), look: Look::Ghost });
            btns.push(Ctl::Button { title: "Delete".into(), tag: tag(A_LAYOUT_DELETE, 0, i), look: Look::Danger });
        }
        v.push(Block::Buttons(btns));
        v.push(Block::Heading("Tips".into()));
        v.push(Block::Note("Push the pointer through a device's coloured line to move onto it; push back to return.".into()));
        v.push(Block::Note("Drop a device on another's spot to share that edge, or beside another device to chain them.".into()));
        v
    }

    /// Bluetooth on this PC: (status word, tone, explanation).
    fn bluetooth_state(&self) -> (String, Tone, String) {
        let a = &self.view.adapter;
        if !a.present {
            ("Needs an adapter".into(), Tone::Attention, "No Bluetooth adapter found. Turn Bluetooth on, or plug in a USB Bluetooth 5 adapter.".into())
        } else if !a.peripheral_role {
            (
                "Not supported".into(),
                Tone::Attention,
                "This adapter can't act as a Bluetooth keyboard. A USB Bluetooth 5 adapter that supports the LE peripheral role is needed.".into(),
            )
        } else if !self.bt_on {
            ("Off".into(), Tone::Attention, "Bluetooth is turned off on this PC.".into())
        } else if !self.periph.is_published() {
            ("Getting ready".into(), Tone::Quiet, "Getting ready…".into())
        } else {
            ("Ready".into(), Tone::Good, format!("Devices find it as “{}”.", pc_name()))
        }
    }

    fn devices_blocks(&self) -> Vec<Block> {
        let (word, tone, note) = self.bluetooth_state();
        let bt_trailing = vec![
            Ctl::Status { text: word, tone },
            Ctl::Button { title: "Refresh".into(), tag: tag(A_REFRESH_BT, 0, 0), look: Look::Ghost },
            Ctl::Button { title: "Bluetooth settings".into(), tag: tag(A_OPEN_BT, 0, 0), look: Look::Normal },
        ];
        let mut v = vec![
            Block::Heading("This PC".into()),
            Block::Group(vec![Field::new("Bluetooth", bt_trailing).note(note)]),
            Block::Heading("Devices".into()),
        ];
        if self.settings.devices.is_empty() {
            v.push(Block::Note("Nothing paired yet. Add a device and follow the three steps on it.".into()));
        } else {
            v.push(Block::Group(
                self.settings
                    .devices
                    .iter()
                    .enumerate()
                    .map(|(n, d)| {
                        let (status_text, linked) = self.peer_status(d);
                        let mut trailing = vec![Ctl::Status { tone: Self::tone_for(&status_text, linked), text: status_text }];
                        if d.hidden {
                            trailing.push(Ctl::Button { title: "Show".into(), tag: tag(A_SHOW_DEV, d.id, 0), look: Look::Ghost });
                        }
                        if n < 9 && linked {
                            trailing.push(Ctl::Keys(vec!["Ctrl".into(), "Alt".into(), format!("{}", n + 1)]));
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
            "Open a device to rename or forget it. To remove one for good, also forget this PC in its Bluetooth settings (and remove it under Bluetooth & devices here), or it comes back when it reconnects.".into(),
        ));
        v.push(Block::Heading("Add a device".into()));
        v.push(Block::Buttons(vec![Ctl::Button { title: "Add a device".into(), tag: tag(A_PAIR, 0, 0), look: Look::Primary }]));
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
            Block::Group(vec![
                Field::new("Animate crossings", switch(f.glow, A_GLOW)).note("A short animation where the pointer leaves and arrives, and a glow as it nears a device"),
            ]),
        ];
        if f.glow {
            v.push(Block::Cards {
                items: Animation::ALL.iter().zip(subs).map(|(a, s)| (a.label().to_string(), s.to_string())).collect(),
                selected: Animation::ALL.iter().position(|a| *a == f.animation).unwrap_or(0),
                tag: tag(A_STYLE, 0, 0),
                color: if f.device_colour { self.settings.devices.first().map_or(hex(f.accent.rgb()), |d| self.color_of(d.id)) } else { hex(f.accent.rgb()) },
            });
            v.push(Block::Note("Choose one to see it play at the edge of your screen.".into()));
            let mut look = vec![
                Field::new("Each device's own colour", switch(f.device_colour, A_DEV_COLOUR)).note("The colour it has on the canvas, so you can tell where you're going"),
            ];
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
                    Ctl::Button { title: "Play".into(), tag: tag(A_PREVIEW, 0, 0), look: Look::Normal },
                ],
            ));
            v.push(Block::Group(look));
        }
        v.extend([
            Block::Heading("Sound".into()),
            Block::Group(vec![Field::new("Sound on crossing", switch(f.sound, A_SOUND)).note("A soft pop going over, a tink coming back")]),
            Block::Heading("When a device connects".into()),
            Block::Group(vec![
                Field::new("Show a card at its edge", switch(f.connect_cards, A_CONNECT_CARDS)).note("Its name and state, where it sits; also when it disconnects"),
                Field::new("Play a sound", switch(f.connect_sound, A_CONNECT_SOUND)),
                Field::new("See the card", vec![Ctl::Button { title: "Show".into(), tag: tag(A_CARD_PREVIEW, 0, 0), look: Look::Normal }]),
            ]),
        ]);
        v
    }

    fn shortcuts_blocks(&self) -> Vec<Block> {
        let keys = |k: &[&str]| Ctl::Keys(k.iter().map(|s| s.to_string()).collect());
        let always = || vec![Ctl::Status { text: "Always on".into(), tone: Tone::Good }];
        vec![
            Block::Heading("Move between screens".into()),
            Block::Group(vec![
                Field::new("Jump to device 1–9", vec![keys(&["Ctrl", "Alt", "1…9"])]).note("Press again to come back"),
                Field::new("Back to this PC", vec![keys(&["Ctrl", "Alt", "0"])]).note("From any device, however many are stacked"),
                Field::new("Toggle the last device", vec![keys(&["Ctrl", "Alt", "W"])]),
                Field::new("Always return to this PC", vec![keys(&["Ctrl", "Ctrl", "Ctrl"])]).note("Left Ctrl three times. Works any time"),
            ]),
            Block::Heading("Clipboard".into()),
            Block::Group(vec![
                Field::new("Type this PC's clipboard on the device", vec![keys(&["Ctrl", "Alt", "V"])])
                    .note("While on a device. Typed as keystrokes (US layout); press any key to stop"),
            ]),
            Block::Note("A keyboard and mouse link only carries input to the device, so copying back to this PC isn't possible.".into()),
            Block::Heading("On the device".into()),
            Block::Group(vec![
                Field::new("Show or hide the on-screen keyboard", vec![keys(&["Ctrl", "Alt", "K"])])
                    .note("iPhone and iPad hide it while a keyboard is connected"),
                Field::new("Touchpad: three or four fingers up", vec![Ctl::Text("Home".into())])
                    .note("iPhone, iPad and Android. On Android, sideways is Back; on a PC, the Windows gestures"),
                Field::new("Touchpad: two fingers", vec![Ctl::Text("Scroll".into())]).note("Pinch zooms on a PC"),
            ]),
            Block::Heading("Safety".into()),
            Block::Group(vec![
                Field::new("Release every key and button when control returns", always()).note("Also on sleep, disconnect, lock and quit"),
                Field::new("Return to this PC for secure screens", always()).note("Ctrl+Alt+Del, UAC prompts and the lock screen keep the keyboard here"),
            ]),
        ]
    }

    fn general_blocks(&self) -> Vec<Block> {
        let r = &self.view.res;
        let a = &self.view.adapter;
        let pct = |v: Option<f64>| v.map_or("—".to_string(), |v| format!("{v:.1}%"));
        let status = |ok: bool, yes: &str, no: &str| vec![Ctl::Status { text: if ok { yes } else { no }.into(), tone: if ok { Tone::Good } else { Tone::Attention } }];
        let switch = |on: bool, t: u32| vec![Ctl::Switch { on, tag: tag(t, 0, 0), locked: false }];
        let button = |title: &str, t: u32| vec![Ctl::Button { title: title.into(), tag: tag(t, 0, 0), look: Look::Normal }];
        let (word, tone, bt_note) = self.bluetooth_state();
        let mut radio = vec![Ctl::Status { text: word, tone }];
        radio.extend(button("Bluetooth settings", A_OPEN_BT));
        vec![
            Block::Heading("Resource use".into()),
            Block::Stats(vec![
                (format!("{:.1} MB", system::memory_mb()), "Memory now".into()),
                (format!("{:.1} MB", r.launch_mb), "Memory at launch".into()),
                (pct(r.idle), "CPU while idle".into()),
                (pct(r.controlling), "CPU while controlling".into()),
                (r.latency_p50.map_or("—".into(), |v| format!("{v:.0} ms")), "Pointer to radio".into()),
            ]),
            Block::Note("oneCursor sleeps until there's input to send. A dash means not measured yet.".into()),
            Block::Heading("Bluetooth".into()),
            Block::Group(vec![
                Field::new("Bluetooth", radio).note(bt_note),
                Field::new("Adapter", status(a.present, "Found", "Needs an adapter")).note(if a.present {
                    format!("Address {}", a.address)
                } else {
                    "No Bluetooth adapter was found when oneCursor started".into()
                }),
                Field::new("LE peripheral role", status(a.present && a.peripheral_role, "Supported", "Not supported"))
                    .note("Lets this PC appear to devices as a Bluetooth keyboard and mouse"),
            ]),
            Block::Heading("Touchpad".into()),
            Block::Group(vec![
                Field::new("3- and 4-finger swipes go to devices", vec![Ctl::Switch { on: system::swipes_off(), tag: tag(super::A_SWIPES, 0, 0), locked: false }])
                    .note("Swipe up for Home, sideways for Back (Android). Windows' own swipes are then off on this PC"),
                Field::new("Touchpad settings", vec![Ctl::Button { title: "Open".into(), tag: tag(super::A_TOUCHPAD_SETTINGS, 0, 0), look: Look::Normal }])
                    .note("If this PC still reacts to swipes, set Three- and Four-finger gestures › Swipes to Nothing there; Windows applies it at once"),
            ]),
            Block::Heading("Startup".into()),
            Block::Group(vec![
                Field::new("Open at sign-in", switch(system::login_item(), A_LOGIN)).note("Starts quietly in the tray"),
                Field::new("Show this window at launch", switch(self.settings.show_window, A_SHOWWIN)).note("When you open oneCursor yourself, not at sign-in"),
            ]),
            Block::Heading("Arrange".into()),
            Block::Group(vec![
                Field::new("Show offline devices", switch(self.settings.show_offline, A_SHOW_OFFLINE)).note("Off: Arrange shows only connected devices"),
            ]),
            Block::Heading("oneCursor".into()),
            Block::Group(vec![
                Field::new("Pause oneCursor", switch(self.settings.paused, A_PAUSE)).note("The pointer stays on this PC until you turn this off"),
                Field::new("How to add a device", button("Show", A_PAIR)).note("The steps for each kind of device, in Arrange"),
                Field::new("Diagnostics", button("Show", A_DOCTOR)).note("Bluetooth adapter, displays, devices and latency"),
                Field::new("Log", button("Open", A_LOG)).note(self.log_path.display().to_string()),
                Field::new("Quit oneCursor", button("Quit", A_QUIT)).note("Closing the window keeps oneCursor in the notification area"),
            ]),
        ]
    }
}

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
    fn activity_times_read_naturally() {
        assert_eq!(ago(5_000.0), "just now");
        assert_eq!(ago(125_000.0), "2 min ago");
        assert_eq!(ago(7_300_000.0), "2 h ago");
    }

    #[test]
    fn symbol_pick_values_cover_every_chip() {
        // pick_tag reports 0 for initials and i + 1 for picks[i]: every chip maps somewhere.
        assert!(SYMBOL_PICKS.iter().all(|s| oc_config::clean_symbol(s).as_deref() == Some(*s)));
    }
}
