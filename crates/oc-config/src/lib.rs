//! oneCursor settings and device registry. Platform-independent: the host layer
//! only supplies the file path and the transport's peer id for each device.
//!
//! A device is remembered by its Bluetooth peer id (CoreBluetooth central UUID on
//! macOS, the BT address on Windows/Linux). Each device has a kind (which decides
//! how it is driven), a placement and a few per-device preferences.
//!
//! Placement: an edge, the share of that edge it covers (`span`, so several devices
//! can share an edge), and optionally a `parent` — an iPhone/iPad it sits beside
//! instead of the Mac (the edge is then that device's side).

use oc_engine::{Side, Target, TargetId, TargetMode};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DeviceKind {
    Iphone,
    Ipad,
    /// Android phone (saved as "android", as before the tablet split).
    Android,
    AndroidTablet,
    AndroidTv,
    Computer,
    Unknown,
}

impl DeviceKind {
    pub const ALL: [DeviceKind; 6] = [
        DeviceKind::Iphone,
        DeviceKind::Ipad,
        DeviceKind::Android,
        DeviceKind::AndroidTablet,
        DeviceKind::AndroidTv,
        DeviceKind::Computer,
    ];

    pub fn label(self) -> &'static str {
        match self {
            DeviceKind::Iphone => "iPhone",
            DeviceKind::Ipad => "iPad",
            DeviceKind::Android => "Android phone",
            DeviceKind::AndroidTablet => "Android tablet",
            DeviceKind::AndroidTv => "TV / Android TV",
            DeviceKind::Computer => "Laptop or PC",
            DeviceKind::Unknown => "Unknown device",
        }
    }

    fn short_name(self) -> &'static str {
        match self {
            DeviceKind::Iphone => "iPhone",
            DeviceKind::Ipad => "iPad",
            DeviceKind::Android => "Android",
            DeviceKind::AndroidTablet => "Android tablet",
            DeviceKind::AndroidTv => "TV",
            DeviceKind::Computer => "Computer",
            DeviceKind::Unknown => "Device",
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Edge {
    Left,
    Right,
    Top,
    Bottom,
}

impl Edge {
    pub const ALL: [Edge; 4] = [Edge::Right, Edge::Left, Edge::Top, Edge::Bottom];

    pub fn side(self) -> Side {
        match self {
            Edge::Left => Side::Left,
            Edge::Right => Side::Right,
            Edge::Top => Side::Top,
            Edge::Bottom => Side::Bottom,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Edge::Left => "Left",
            Edge::Right => "Right",
            Edge::Top => "Top",
            Edge::Bottom => "Bottom",
        }
    }

    /// "Top half", "Middle third", … for a span on this edge.
    pub fn span_label(self, span: [f64; 2]) -> String {
        let (a, b) = if matches!(self, Edge::Left | Edge::Right) { ("Top", "Bottom") } else { ("Left", "Right") };
        match SPANS.iter().position(|s| (s[0] - span[0]).abs() < 1e-3 && (s[1] - span[1]).abs() < 1e-3) {
            Some(0) => "Whole edge".into(),
            Some(1) => format!("{a} half"),
            Some(2) => format!("{b} half"),
            Some(3) => format!("{a} third"),
            Some(4) => "Middle third".into(),
            Some(5) => format!("{b} third"),
            _ => format!("{:.0}–{:.0} %", span[0] * 100.0, span[1] * 100.0),
        }
    }
}

/// Placement presets offered in the UI (fractions along the edge).
pub const SPANS: [[f64; 2]; 6] =
    [[0.0, 1.0], [0.0, 0.5], [0.5, 1.0], [0.0, 1.0 / 3.0], [1.0 / 3.0, 2.0 / 3.0], [2.0 / 3.0, 1.0]];

fn whole() -> [f64; 2] {
    [0.0, 1.0]
}

fn overlaps(a: [f64; 2], b: [f64; 2]) -> bool {
    a[0] < b[1] - 1e-6 && b[0] < a[1] - 1e-6
}

/// How a TV is driven: an on-screen mouse cursor, or remote-style navigation.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum TvControl {
    #[default]
    Pointer,
    Dpad,
}

fn one() -> f64 {
    1.0
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Device {
    /// Stable small number used by the engine.
    pub id: TargetId,
    /// Transport peer id.
    pub peer: String,
    pub name: String,
    pub kind: DeviceKind,
    pub edge: Edge,
    #[serde(default = "one")]
    pub speed: f64,
    /// Flip scroll relative to the kind's default.
    #[serde(default)]
    pub invert_scroll: bool,
    #[serde(default)]
    pub tv_control: TvControl,
    /// iPhone/iPad held sideways (absolute mapping uses landscape dimensions).
    #[serde(default)]
    pub landscape: bool,
    /// Share of the edge this device covers, as fractions along it.
    #[serde(default = "whole")]
    pub span: [f64; 2],
    /// Sits beside this iPhone/iPad instead of the Mac; `edge` is then its side.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<TargetId>,
    /// The device's Bluetooth address in the Mac's paired list, once identified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    /// A symbol or emoji the user picked to tell devices apart at a glance ("💼").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
    /// Left out of the Arrange view (it still works as usual).
    #[serde(default, skip_serializing_if = "is_false")]
    pub hidden: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}

impl Device {
    /// The engine target for this device.
    pub fn target(&self) -> Target {
        let mode = match self.kind {
            DeviceKind::Iphone => {
                let (w, h) = (393.0, 852.0);
                if self.landscape { TargetMode::Absolute { width: h, height: w } } else { TargetMode::Absolute { width: w, height: h } }
            }
            DeviceKind::Ipad => {
                let (w, h) = (820.0, 1180.0);
                if self.landscape { TargetMode::Absolute { width: h, height: w } } else { TargetMode::Absolute { width: w, height: h } }
            }
            DeviceKind::AndroidTv if self.tv_control == TvControl::Dpad => TargetMode::Dpad { step: 60.0 },
            _ => TargetMode::Relative,
        };
        let mut t = Target::new(self.id, self.edge.side(), mode);
        t.sensitivity = self.speed;
        // Mobile/TV hosts treat the wheel classically; macOS natural scrolling needs a flip
        // there. A computer target applies its own scrolling preference.
        let flip = !matches!(self.kind, DeviceKind::Computer);
        t.scroll_scale = if flip != self.invert_scroll { -1.0 } else { 1.0 };
        t.remote_depth = match self.kind {
            DeviceKind::AndroidTv => 2400.0,
            DeviceKind::Computer => 2600.0,
            _ => 1400.0,
        };
        // Relative devices: a generous guess at the screen in HID counts, so the
        // pointer estimate reaches a side no sooner than the real pointer does.
        let (w, h) = match self.kind {
            DeviceKind::Computer => (2600.0, 1600.0),
            DeviceKind::AndroidTv => (2600.0, 1500.0),
            DeviceKind::AndroidTablet => (1700.0, 2600.0),
            _ => (1300.0, 2800.0),
        };
        t.rel_size = if self.landscape { (h, w) } else { (w, h) };
        t.tv_buttons = self.kind == DeviceKind::AndroidTv;
        t.span = (self.span[0], self.span[1]);
        t.parent = self.parent;
        t
    }

    pub fn is_ios(&self) -> bool {
        matches!(self.kind, DeviceKind::Iphone | DeviceKind::Ipad)
    }

    /// Another device can sit beside this one, the pointer crossing between them:
    /// everything with a pointer (exact on iPhone/iPad, estimated elsewhere), not a TV
    /// steered by D-pad and not a device of unknown kind.
    pub fn leads_on(&self) -> bool {
        match self.kind {
            DeviceKind::Unknown => false,
            DeviceKind::AndroidTv => self.tv_control == TvControl::Pointer,
            _ => true,
        }
    }

    /// The name as lists and menus show it: with the user's symbol in front, if any.
    pub fn label(&self) -> String {
        match &self.symbol {
            Some(s) => format!("{s} {}", self.name),
            None => self.name.clone(),
        }
    }
}

/// A symbol as typed or picked: trimmed, the first word only, at most 8 characters
/// (enough for any emoji, including flags and joined sequences). Empty = none.
pub fn clean_symbol(s: &str) -> Option<String> {
    let first = s.split_whitespace().next()?;
    Some(first.chars().take(8).collect())
}

/// Crossing animation style.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum Animation {
    #[default]
    PortalGlow,
    ElasticMembrane,
    VelocitySparks,
    SonarRipple,
    EdgeLaserSweep,
}

impl Animation {
    pub const ALL: [Animation; 5] = [
        Animation::PortalGlow,
        Animation::ElasticMembrane,
        Animation::VelocitySparks,
        Animation::SonarRipple,
        Animation::EdgeLaserSweep,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Animation::PortalGlow => "Portal Glow",
            Animation::ElasticMembrane => "Elastic Membrane",
            Animation::VelocitySparks => "Velocity Sparks",
            Animation::SonarRipple => "Sonar Ripple",
            Animation::EdgeLaserSweep => "Edge Laser Sweep",
        }
    }
}

/// Animation colour (the playground swatches).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum Accent {
    #[default]
    Cyan,
    Violet,
    Emerald,
    Amber,
    White,
}

impl Accent {
    pub const ALL: [Accent; 5] = [Accent::Cyan, Accent::Violet, Accent::Emerald, Accent::Amber, Accent::White];

    pub fn label(self) -> &'static str {
        match self {
            Accent::Cyan => "Cyan",
            Accent::Violet => "Violet",
            Accent::Emerald => "Emerald",
            Accent::Amber => "Amber",
            Accent::White => "White",
        }
    }

    /// sRGB 0..=1 (#22d3ee, #a78bfa, #34d399, #fbbf24, #f8fafc).
    pub fn rgb(self) -> [f64; 3] {
        let (r, g, b) = match self {
            Accent::Cyan => (34, 211, 238),
            Accent::Violet => (167, 139, 250),
            Accent::Emerald => (52, 211, 153),
            Accent::Amber => (251, 191, 36),
            Accent::White => (248, 250, 252),
        };
        [r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0]
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Feedback {
    /// Play a crossing animation at all.
    pub glow: bool,
    #[serde(default)]
    pub animation: Animation,
    #[serde(default)]
    pub accent: Accent,
    /// Animation scale, 0.5–2.0.
    #[serde(default = "one")]
    pub intensity: f64,
    pub sound: bool,
    pub haptic: bool,
    /// Animate in each device's own colour (its colour on the canvas) instead of `accent`.
    #[serde(default)]
    pub device_colour: bool,
    /// A card at the device's edge when it connects or disconnects.
    #[serde(default = "yes")]
    pub connect_cards: bool,
    /// A sound when a device connects.
    #[serde(default = "yes")]
    pub connect_sound: bool,
}

impl Default for Feedback {
    fn default() -> Self {
        Self {
            glow: true,
            animation: Animation::default(),
            accent: Accent::default(),
            intensity: 1.0,
            sound: true,
            haptic: true,
            device_colour: false,
            connect_cards: true,
            connect_sound: true,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Settings {
    #[serde(default)]
    pub feedback: Feedback,
    #[serde(default)]
    pub paused: bool,
    /// Open the oneCursor window when the app is launched by hand (never at login).
    #[serde(default = "yes")]
    pub show_window: bool,
    /// Show devices that aren't connected in the Arrange view.
    #[serde(default = "yes")]
    pub show_offline: bool,
    /// The layout in use: it keeps every change to where devices sit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<String>,
    #[serde(default)]
    pub devices: Vec<Device>,
    /// Saved arrangements ("Home desk", "Office"), each remembering where every
    /// device sits; switching to one puts them all back there.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layouts: Vec<Layout>,
}

/// A saved arrangement of devices.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Layout {
    pub name: String,
    #[serde(default)]
    pub places: Vec<Place>,
}

/// Where one device sits in a layout, by its Bluetooth identity (ids can change
/// when a device is forgotten and added again).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Place {
    pub peer: String,
    pub edge: Edge,
    pub span: [f64; 2],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub beside: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub hidden: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub landscape: bool,
}

fn yes() -> bool {
    true
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            feedback: Feedback::default(),
            paused: false,
            show_window: true,
            show_offline: true,
            layout: None,
            devices: Vec::new(),
            layouts: Vec::new(),
        }
    }
}

#[derive(Debug)]
pub enum ConfigError {
    Io(std::io::Error),
    Parse(String),
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConfigError::Io(e) => write!(f, "{e}"),
            ConfigError::Parse(e) => write!(f, "invalid settings file: {e}"),
        }
    }
}

impl Settings {
    /// Load settings; a missing file yields defaults.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        match std::fs::read_to_string(path) {
            Ok(s) => Self::from_toml(&s),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(ConfigError::Io(e)),
        }
    }

    pub fn from_toml(s: &str) -> Result<Self, ConfigError> {
        toml::from_str(s).map_err(|e| ConfigError::Parse(e.to_string()))
    }

    pub fn to_toml(&self) -> String {
        toml::to_string_pretty(self).expect("settings always serialize")
    }

    /// Atomic save (write a temp file, then rename over the old one).
    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(ConfigError::Io)?;
        }
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, self.to_toml()).map_err(ConfigError::Io)?;
        std::fs::rename(&tmp, path).map_err(ConfigError::Io)
    }

    pub fn by_peer(&self, peer: &str) -> Option<&Device> {
        self.devices.iter().find(|d| d.peer == peer)
    }

    pub fn by_id(&self, id: TargetId) -> Option<&Device> {
        self.devices.iter().find(|d| d.id == id)
    }

    pub fn by_id_mut(&mut self, id: TargetId) -> Option<&mut Device> {
        self.devices.iter_mut().find(|d| d.id == id)
    }

    /// Remember a newly connected device: next free id, first free edge, kind unknown.
    pub fn register(&mut self, peer: &str) -> TargetId {
        if let Some(d) = self.by_peer(peer) {
            return d.id;
        }
        let id = self.devices.iter().map(|d| d.id).max().unwrap_or(0) + 1;
        let edge = Edge::ALL
            .into_iter()
            .find(|e| !self.devices.iter().any(|d| d.parent.is_none() && d.edge == *e))
            .unwrap_or(Edge::Right);
        self.devices.push(Device {
            id,
            peer: peer.to_string(),
            name: self.unique_name(DeviceKind::Unknown, id),
            kind: DeviceKind::Unknown,
            edge,
            speed: 1.0,
            invert_scroll: false,
            tv_control: TvControl::default(),
            landscape: false,
            span: whole(),
            parent: None,
            address: None,
            symbol: None,
            hidden: false,
        });
        id
    }

    /// The user's own name and symbol for a device. An empty name keeps the current one;
    /// an empty symbol removes it.
    pub fn rename(&mut self, id: TargetId, name: &str, symbol: &str) {
        if let Some(d) = self.by_id_mut(id) {
            let name = name.trim();
            if !name.is_empty() {
                d.name = name.chars().take(40).collect();
            }
            d.symbol = clean_symbol(symbol);
        }
    }

    /// Assign an edge. A device already there whose span overlaps this one's takes
    /// this one's old edge (swap); devices on other parts of the edge stay put.
    pub fn set_edge(&mut self, id: TargetId, edge: Edge) {
        let Some((old, span, parent)) = self.by_id(id).map(|d| (d.edge, d.span, d.parent)) else { return };
        for d in self.devices.iter_mut() {
            if d.id != id && d.parent == parent && d.edge == edge && overlaps(d.span, span) {
                d.edge = old;
            }
        }
        if let Some(d) = self.by_id_mut(id) {
            d.edge = edge;
        }
    }

    /// Set which part of its edge a device covers. A neighbour on the same edge that
    /// would overlap takes this device's old span (swap).
    pub fn set_span(&mut self, id: TargetId, span: [f64; 2]) {
        let Some((edge, old, parent)) = self.by_id(id).map(|d| (d.edge, d.span, d.parent)) else { return };
        for d in self.devices.iter_mut() {
            if d.id != id && d.parent == parent && d.edge == edge && overlaps(d.span, span) {
                d.span = old;
            }
        }
        if let Some(d) = self.by_id_mut(id) {
            d.span = span;
        }
    }

    /// Attach a device beside another (iPhone/iPad), or back to the Mac with `None`.
    /// Returns false (and changes nothing) if that would be invalid or circular.
    pub fn set_parent(&mut self, id: TargetId, parent: Option<TargetId>) -> bool {
        if let Some(p) = parent
            && !self.attach_candidates(id).contains(&p)
        {
            return false;
        }
        let Some(d) = self.by_id(id) else { return false };
        // Keep the current side unless something already covers it there.
        let (span, keep) = (d.span, d.edge);
        let taken = |e: Edge| self.devices.iter().any(|o| o.id != id && o.parent == parent && o.edge == e && overlaps(o.span, span));
        let edge = if taken(keep) { Edge::ALL.into_iter().find(|e| !taken(*e)).unwrap_or(keep) } else { keep };
        let d = self.by_id_mut(id).expect("checked");
        d.parent = parent;
        d.edge = edge;
        true
    }

    /// One drag-and-drop in the Arrange window: put `id` on `edge` of `parent`
    /// (`None` = this Mac's desktop) covering `span`. Devices it lands on make room:
    /// one on a half moves to the other half if that is free (a whole-edge device
    /// shrinks to the other half); anyone else takes the dropped device's old spot,
    /// or a free edge of the Mac. Returns false, changing nothing, if `parent` is not
    /// an iPhone/iPad, is circular, or `edge` faces back toward the parent's own anchor.
    pub fn place(&mut self, id: TargetId, parent: Option<TargetId>, edge: Edge, span: [f64; 2]) -> bool {
        if let Some(p) = parent {
            if !self.attach_candidates(id).contains(&p) {
                return false;
            }
            if self.by_id(p).is_some_and(|pd| pd.edge.side().opposite() == edge.side()) {
                return false; // that side of the parent leads back where the parent came from
            }
        }
        let Some(d) = self.by_id(id) else { return false };
        let old = (d.parent, d.edge, d.span);
        let hit: Vec<TargetId> = self
            .devices
            .iter()
            .filter(|o| o.id != id && o.parent == parent && o.edge == edge && overlaps(o.span, span))
            .map(|o| o.id)
            .collect();
        {
            let d = self.by_id_mut(id).expect("checked");
            d.parent = parent;
            d.edge = edge;
            d.span = span;
        }
        let other_half = if span == SPANS[1] {
            Some(SPANS[2])
        } else if span == SPANS[2] {
            Some(SPANS[1])
        } else {
            None
        };
        for o in hit {
            let free = |s: &Self, p: Option<TargetId>, e: Edge, sp: [f64; 2]| {
                !s.devices.iter().any(|x| x.id != o && x.parent == p && x.edge == e && overlaps(x.span, sp))
            };
            let slot = if let Some(h) = other_half.filter(|h| free(self, parent, edge, *h)) {
                (parent, edge, h)
            } else {
                let (op, oe, os) = old;
                let parent_ok = op.is_none_or(|p| p != o && !self.descends_from(p, o) && self.by_id(p).is_some_and(Device::is_ios));
                if parent_ok && free(self, op, oe, os) {
                    old
                } else {
                    let e = Edge::ALL.into_iter().find(|e| free(self, None, *e, whole())).unwrap_or(oe);
                    (None, e, whole())
                }
            };
            if let Some(x) = self.by_id_mut(o) {
                (x.parent, x.edge, x.span) = slot;
            }
        }
        true
    }

    /// Devices this one can be attached beside: iPhones/iPads other than itself and
    /// anything already attached (directly or not) to it.
    pub fn attach_candidates(&self, id: TargetId) -> Vec<TargetId> {
        self.devices
            .iter()
            .filter(|p| p.id != id && p.leads_on() && !self.descends_from(p.id, id))
            .map(|p| p.id)
            .collect()
    }

    /// True if `id` sits (directly or through others) beside `ancestor`.
    fn descends_from(&self, id: TargetId, ancestor: TargetId) -> bool {
        let mut cur = self.by_id(id).and_then(|d| d.parent);
        for _ in 0..=self.devices.len() {
            match cur {
                None => return false,
                Some(p) if p == ancestor => return true,
                Some(p) => cur = self.by_id(p).and_then(|d| d.parent),
            }
        }
        true // a loop: treat as related
    }

    /// The parent as the engine should see it: dropped if missing, not an
    /// iPhone/iPad, or circular (the device then falls back to the Mac's edge).
    fn valid_parent(&self, d: &Device) -> Option<TargetId> {
        let p = d.parent?;
        let pd = self.by_id(p)?;
        (p != d.id && pd.leads_on() && !self.descends_from(p, d.id)).then_some(p)
    }

    /// Name and kind learned from the Mac's Bluetooth list ("Redmi 13C 5G", Android phone).
    pub fn identify(&mut self, id: TargetId, name: &str, kind: DeviceKind, address: &str) {
        self.set_kind(id, kind);
        let taken = self.devices.iter().any(|d| d.id != id && d.name == name);
        // Replace only a default name ("Device", "iPhone 2"), never one the user chose.
        let default = self.by_id(id).is_some_and(|d| {
            DeviceKind::ALL.iter().chain([DeviceKind::Unknown].iter()).any(|k| d.name == k.short_name() || d.name.starts_with(&format!("{} ", k.short_name())))
        });
        if let Some(d) = self.by_id_mut(id) {
            if !name.is_empty() && !taken && default {
                d.name = name.to_string();
            }
            d.address = Some(address.to_string());
        }
    }

    /// Set the kind; a still-default name follows the kind ("Device 2" → "iPhone").
    pub fn set_kind(&mut self, id: TargetId, kind: DeviceKind) {
        let Some(d) = self.by_id(id) else { return };
        let had_default_name = DeviceKind::ALL
            .iter()
            .chain([DeviceKind::Unknown].iter())
            .any(|k| d.name == k.short_name() || d.name.starts_with(&format!("{} ", k.short_name())));
        let new_name = if had_default_name { Some(self.unique_name(kind, id)) } else { None };
        if let Some(d) = self.by_id_mut(id) {
            d.kind = kind;
            if matches!(kind, DeviceKind::Ipad | DeviceKind::AndroidTablet) {
                d.landscape = true;
            }
            if let Some(n) = new_name {
                d.name = n;
            }
        }
        if !self.by_id(id).is_some_and(Device::leads_on) {
            self.detach_children(id);
        }
    }

    /// Remove a device. If it is still paired on its side it may reconnect; it then
    /// comes back as a new device.
    pub fn forget(&mut self, id: TargetId) {
        self.devices.retain(|d| d.id != id);
        self.detach_children(id);
    }

    /// Devices that sat beside `id` move back to the Mac's edge.
    fn detach_children(&mut self, id: TargetId) {
        for d in self.devices.iter_mut().filter(|d| d.parent == Some(id)) {
            d.parent = None;
        }
    }

    pub fn targets(&self) -> Vec<Target> {
        self.devices
            .iter()
            .map(|d| {
                let mut t = d.target();
                t.parent = self.valid_parent(d);
                t
            })
            .collect()
    }

    /// Where every device sits now, as a layout would remember it.
    fn places(&self) -> Vec<Place> {
        self.devices
            .iter()
            .map(|d| Place {
                peer: d.peer.clone(),
                edge: d.edge,
                span: d.span,
                beside: self.valid_parent(d).and_then(|p| self.by_id(p)).map(|p| p.peer.clone()),
                hidden: d.hidden,
                landscape: d.landscape,
            })
            .collect()
    }

    /// Save the desk as it is now under `name` (replacing a layout of that name) and
    /// make it the layout in use.
    pub fn save_layout(&mut self, name: &str) -> bool {
        let name: String = name.trim().chars().take(30).collect();
        if name.is_empty() {
            return false;
        }
        let places = self.places();
        match self.layouts.iter_mut().find(|l| l.name == name) {
            Some(l) => l.places = places,
            None => self.layouts.push(Layout { name: name.clone(), places }),
        }
        self.layout = Some(name);
        true
    }

    /// The layout in use follows every change: call after anything moves.
    pub fn remember_layout(&mut self) {
        let Some(name) = self.layout.clone() else { return };
        let places = self.places();
        match self.layouts.iter_mut().find(|l| l.name == name) {
            Some(l) => l.places = places,
            None => self.layout = None,
        }
    }

    /// Put every device where layout `name` has it. Devices it doesn't know (added
    /// since) stay where they are. Returns false for an unknown layout.
    pub fn use_layout(&mut self, name: &str) -> bool {
        self.remember_layout();
        let Some(l) = self.layouts.iter().find(|l| l.name == name).cloned() else { return false };
        let ids: std::collections::BTreeMap<String, TargetId> = self.devices.iter().map(|d| (d.peer.clone(), d.id)).collect();
        for p in &l.places {
            let parent = p.beside.as_ref().and_then(|b| ids.get(b).copied());
            if let Some(d) = self.devices.iter_mut().find(|d| d.peer == p.peer) {
                d.edge = p.edge;
                d.span = p.span;
                d.parent = parent;
                d.hidden = p.hidden;
                d.landscape = p.landscape;
            }
        }
        self.layout = Some(l.name);
        true
    }

    pub fn delete_layout(&mut self, name: &str) {
        self.layouts.retain(|l| l.name != name);
        if self.layout.as_deref() == Some(name) {
            self.layout = None;
        }
    }

    pub fn rename_layout(&mut self, old: &str, new: &str) -> bool {
        let new: String = new.trim().chars().take(30).collect();
        if new.is_empty() || self.layouts.iter().any(|l| l.name == new) {
            return false;
        }
        let Some(l) = self.layouts.iter_mut().find(|l| l.name == old) else { return false };
        l.name = new.clone();
        if self.layout.as_deref() == Some(old) {
            self.layout = Some(new);
        }
        true
    }

    /// "Right edge", "Right edge · top half", "Right of iPhone" — for menus and logs.
    pub fn placement_label(&self, d: &Device) -> String {
        let part = if d.span == whole() { String::new() } else { format!(" · {}", d.edge.span_label(d.span).to_lowercase()) };
        match self.valid_parent(d).and_then(|p| self.by_id(p)) {
            Some(p) => format!("{} of {}{part}", d.edge.label(), p.name),
            None => format!("{} edge{part}", d.edge.label()),
        }
    }

    fn unique_name(&self, kind: DeviceKind, own_id: TargetId) -> String {
        let base = kind.short_name();
        let taken = |n: &str| self.devices.iter().any(|d| d.id != own_id && d.name == n);
        if !taken(base) {
            return base.to_string();
        }
        (2..).map(|i| format!("{base} {i}")).find(|n| !taken(n)).expect("infinite")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rename_sets_name_and_symbol_and_survives_a_round_trip() {
        let mut s = Settings::default();
        let id = s.register("p");
        s.rename(id, "  Work laptop ", " 💼 extra");
        let d = s.by_id(id).unwrap();
        assert_eq!((d.name.as_str(), d.symbol.as_deref()), ("Work laptop", Some("💼")));
        assert_eq!(d.label(), "💼 Work laptop");
        // An empty name keeps the old one; an empty symbol clears it.
        s.rename(id, "   ", "");
        let d = s.by_id(id).unwrap();
        assert_eq!((d.name.as_str(), d.symbol.as_deref()), ("Work laptop", None));
        s.rename(id, "Work laptop", "👩‍💻");
        s.by_id_mut(id).unwrap().hidden = true;
        s.show_offline = false;
        let back = Settings::from_toml(&s.to_toml()).unwrap();
        let d = back.by_id(id).unwrap();
        assert_eq!(d.symbol.as_deref(), Some("👩‍💻"));
        assert!(d.hidden && !back.show_offline);
    }

    #[test]
    fn older_settings_files_show_everything() {
        let s = Settings::from_toml("[[devices]]\nid = 1\npeer = \"x\"\nname = \"iPhone\"\nkind = \"iphone\"\nedge = \"right\"\n").unwrap();
        assert!(s.show_offline);
        assert!(!s.devices[0].hidden && s.devices[0].symbol.is_none());
    }

    fn ios_pair() -> (Settings, TargetId, TargetId) {
        let mut s = Settings::default();
        let a = s.register("a");
        let b = s.register("b");
        s.set_kind(a, DeviceKind::Iphone);
        s.set_kind(b, DeviceKind::Ipad);
        s.place(a, None, Edge::Right, whole());
        s.place(b, None, Edge::Left, whole());
        (s, a, b)
    }

    fn slot(s: &Settings, id: TargetId) -> (Option<TargetId>, Edge, [f64; 2]) {
        let d = s.by_id(id).unwrap();
        (d.parent, d.edge, d.span)
    }

    #[test]
    fn dropping_a_half_onto_a_whole_edge_splits_it() {
        let (mut s, a, b) = ios_pair();
        assert!(s.place(b, None, Edge::Right, SPANS[2]));
        assert_eq!(slot(&s, b), (None, Edge::Right, SPANS[2]));
        assert_eq!(slot(&s, a), (None, Edge::Right, SPANS[1]), "the iPhone keeps the other half");
    }

    #[test]
    fn dropping_onto_an_occupied_spot_swaps() {
        let (mut s, a, b) = ios_pair();
        assert!(s.place(b, None, Edge::Right, whole()));
        assert_eq!(slot(&s, b), (None, Edge::Right, whole()));
        assert_eq!(slot(&s, a), (None, Edge::Left, whole()), "the iPhone takes the iPad's old edge");
    }

    #[test]
    fn drop_beside_a_device_chains_and_rejects_bad_sides_and_loops() {
        let (mut s, a, b) = ios_pair();
        // The iPhone sits on the Mac's right edge: its left side leads back to the Mac.
        assert!(!s.place(b, Some(a), Edge::Left, whole()));
        assert!(s.place(b, Some(a), Edge::Right, whole()));
        assert_eq!(slot(&s, b), (Some(a), Edge::Right, whole()));
        // The iPhone can't now go beside the iPad that sits beside it.
        assert!(!s.place(a, Some(b), Edge::Right, whole()));
        assert_eq!(slot(&s, a), (None, Edge::Right, whole()));
    }

    #[test]
    fn a_displaced_device_never_ends_up_beside_itself() {
        let (mut s, a, b) = ios_pair();
        let c = s.register("c");
        s.set_kind(c, DeviceKind::Iphone);
        assert!(s.place(c, Some(a), Edge::Top, whole())); // c beside a
        assert!(s.place(b, Some(c), Edge::Right, whole())); // b beside c
        // Move c onto a's right edge... a is the Mac's right device; drop c on the Mac's right edge.
        assert!(s.place(c, None, Edge::Right, whole()));
        // a was there and takes c's old slot (beside a) — impossible, so it gets a free Mac edge.
        let (pa, _, _) = slot(&s, a);
        assert_eq!(pa, None);
        assert!(s.targets().iter().all(|t| t.parent != Some(t.id)));
        assert_eq!(slot(&s, b), (Some(c), Edge::Right, whole()), "b still rides along beside c");
    }

    fn three_ios() -> Settings {
        let mut s = Settings::default();
        for p in ["a", "b", "c"] {
            let id = s.register(p);
            s.set_kind(id, DeviceKind::Iphone);
        }
        s
    }

    #[test]
    fn devices_share_an_edge_when_their_spans_do_not_overlap() {
        let mut s = three_ios();
        s.set_span(1, SPANS[1]); // device 1: right edge, top half
        s.set_edge(2, Edge::Right);
        assert_eq!(s.by_id(1).unwrap().edge, Edge::Left, "whole-edge device 2 overlaps device 1 → they swap edges");
        s.set_edge(1, Edge::Right);
        s.set_span(2, SPANS[2]);
        s.set_edge(2, Edge::Right);
        let (d1, d2) = (s.by_id(1).unwrap(), s.by_id(2).unwrap());
        assert_eq!((d1.edge, d2.edge), (Edge::Right, Edge::Right), "top half + bottom half share the edge");
        s.set_span(2, SPANS[1]);
        assert_eq!(s.by_id(1).unwrap().span, SPANS[2], "taking the other's half swaps halves");
    }

    #[test]
    fn parents_need_a_pointer_and_are_never_circular() {
        let mut s = three_ios();
        assert!(s.set_parent(2, Some(1)));
        assert!(s.set_parent(3, Some(2)));
        assert!(!s.set_parent(1, Some(3)), "1 → 3 → 2 → 1 would be a loop");
        assert!(!s.set_parent(1, Some(1)));
        s.set_kind(2, DeviceKind::Android);
        assert_eq!(s.by_id(3).unwrap().parent, Some(2), "an Android phone leads on too (from an estimate)");
        s.set_kind(2, DeviceKind::Unknown);
        assert_eq!(s.by_id(3).unwrap().parent, None, "a device of unknown kind can't: its children return to the Mac");
        assert!(!s.set_parent(3, Some(2)));
        s.forget(1);
        assert_eq!(s.by_id(2).unwrap().parent, None, "forgetting a parent frees its children");
    }

    #[test]
    fn layouts_put_every_device_back_and_follow_changes() {
        let mut s = three_ios();
        s.set_edge(1, Edge::Left);
        assert!(s.set_parent(2, Some(1)));
        assert!(s.save_layout("Home"));
        let home = s.devices.clone();
        // Rearrange for the office, saved as its own layout.
        s.set_parent(2, None);
        s.set_edge(2, Edge::Top);
        s.set_span(3, SPANS[1]);
        assert!(s.save_layout("Office"));
        let office = s.devices.clone();
        assert!(s.use_layout("Home"));
        assert_eq!(s.devices, home, "switching back puts everything where it was");
        assert_eq!(s.layout.as_deref(), Some("Home"));
        // The layout in use keeps later changes.
        s.devices[0].hidden = true;
        s.remember_layout();
        s.use_layout("Office");
        assert_eq!(s.devices, office);
        s.use_layout("Home");
        assert!(s.devices[0].hidden, "Home remembered the change made while it was in use");
        // Saved to disk and back.
        let back = Settings::from_toml(&s.to_toml()).unwrap();
        assert_eq!(back, s);
        assert!(back.layouts.iter().any(|l| l.name == "Office"));
        // Rename and delete.
        assert!(s.rename_layout("Home", "Home desk"));
        assert_eq!(s.layout.as_deref(), Some("Home desk"));
        assert!(!s.rename_layout("Office", "Home desk"), "names stay unique");
        s.delete_layout("Home desk");
        assert_eq!(s.layout, None);
        assert!(!s.use_layout("Home desk"));
    }

    #[test]
    fn engine_never_sees_an_invalid_parent() {
        let mut s = three_ios();
        s.devices[1].parent = Some(9); // hand-edited file pointing nowhere
        s.devices[2].parent = Some(3); // and one pointing at itself
        let t = s.targets();
        assert_eq!((t[1].parent, t[2].parent), (None, None));
    }

    #[test]
    fn placement_round_trips_and_old_files_still_load() {
        let mut s = three_ios();
        s.set_span(2, SPANS[4]);
        assert!(s.set_parent(2, Some(1)));
        let back = Settings::from_toml(&s.to_toml()).unwrap();
        assert_eq!(back, s);
        assert_eq!(back.placement_label(back.by_id(2).unwrap()), "Left of iPhone · middle third");
        let old = "[[devices]]\nid = 1\npeer = \"p\"\nname = \"iPhone\"\nkind = \"iphone\"\nedge = \"right\"\n";
        let s = Settings::from_toml(old).unwrap();
        assert_eq!((s.devices[0].span, s.devices[0].parent), ([0.0, 1.0], None));
    }

    #[test]
    fn register_assigns_ids_and_free_edges() {
        let mut s = Settings::default();
        let a = s.register("peer-a");
        let b = s.register("peer-b");
        assert_eq!((a, b), (1, 2));
        assert_eq!(s.by_id(1).unwrap().edge, Edge::Right);
        assert_eq!(s.by_id(2).unwrap().edge, Edge::Left);
        assert_eq!(s.register("peer-a"), 1, "known peer keeps its id");
    }

    #[test]
    fn set_edge_swaps_with_the_current_owner() {
        let mut s = Settings::default();
        s.register("a");
        s.register("b");
        s.set_edge(2, Edge::Right);
        assert_eq!(s.by_id(2).unwrap().edge, Edge::Right);
        assert_eq!(s.by_id(1).unwrap().edge, Edge::Left);
    }

    #[test]
    fn kind_drives_mode_and_default_name() {
        let mut s = Settings::default();
        s.register("a");
        s.register("b");
        s.set_kind(1, DeviceKind::Iphone);
        s.set_kind(2, DeviceKind::AndroidTv);
        assert_eq!(s.by_id(1).unwrap().name, "iPhone");
        assert_eq!(s.by_id(2).unwrap().name, "TV");
        let iphone = s.by_id(1).unwrap().target();
        assert_eq!(iphone.mode, TargetMode::Absolute { width: 393.0, height: 852.0 });
        assert_eq!(iphone.scroll_scale, -1.0);
        let tv = s.by_id(2).unwrap().target();
        assert_eq!(tv.mode, TargetMode::Relative);
        assert!(tv.tv_buttons);
        s.by_id_mut(2).unwrap().tv_control = TvControl::Dpad;
        assert_eq!(s.by_id(2).unwrap().target().mode, TargetMode::Dpad { step: 60.0 });
    }

    #[test]
    fn custom_names_survive_kind_changes() {
        let mut s = Settings::default();
        s.register("a");
        s.by_id_mut(1).unwrap().name = "Living room".into();
        s.set_kind(1, DeviceKind::AndroidTv);
        assert_eq!(s.by_id(1).unwrap().name, "Living room");
    }

    #[test]
    fn toml_round_trip_and_forward_compat() {
        let mut s = Settings::default();
        s.register("1AFD273A-0000");
        s.set_kind(1, DeviceKind::Ipad);
        s.feedback.sound = false;
        s.feedback.animation = Animation::SonarRipple;
        s.feedback.accent = Accent::Amber;
        s.feedback.intensity = 1.5;
        let text = s.to_toml();
        assert_eq!(Settings::from_toml(&text).unwrap(), s);
        // older/partial files load with defaults
        let partial = Settings::from_toml("[[devices]]\nid = 3\npeer = \"x\"\nname = \"TV\"\nkind = \"android_tv\"\nedge = \"top\"\n").unwrap();
        assert_eq!(partial.devices[0].speed, 1.0);
        assert!(partial.feedback.glow);
        assert_eq!(partial.feedback.animation, Animation::PortalGlow, "older files get the default style");
        let old = Settings::from_toml("[feedback]\nglow = true\nsound = false\nhaptic = true\n").unwrap();
        assert_eq!(old.feedback.animation, Animation::PortalGlow);
        assert_eq!((old.feedback.accent, old.feedback.intensity), (Accent::Cyan, 1.0));
        assert_eq!(Accent::Cyan.rgb(), [34.0 / 255.0, 211.0 / 255.0, 238.0 / 255.0]);
    }

    #[test]
    fn save_and_load_from_disk() {
        let dir = std::env::temp_dir().join(format!("oc-config-test-{}", std::process::id()));
        let path = dir.join("config.toml");
        let mut s = Settings::default();
        s.register("peer");
        s.save(&path).unwrap();
        assert_eq!(Settings::load(&path).unwrap(), s);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(Settings::load(&path).unwrap(), Settings::default(), "missing file → defaults");
    }
}
