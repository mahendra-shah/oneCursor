//! oneCursor settings and device registry. Platform-independent: the host layer
//! only supplies the file path and the transport's peer id for each device.
//!
//! A device is remembered by its Bluetooth peer id (CoreBluetooth central UUID on
//! macOS, the BT address on Windows/Linux). Each device has a kind (which decides
//! how it is driven), an assigned screen edge, and a few per-device preferences.

use oc_engine::{Side, Target, TargetId, TargetMode};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DeviceKind {
    Iphone,
    Ipad,
    Android,
    AndroidTv,
    Computer,
    Unknown,
}

impl DeviceKind {
    pub const ALL: [DeviceKind; 5] =
        [DeviceKind::Iphone, DeviceKind::Ipad, DeviceKind::Android, DeviceKind::AndroidTv, DeviceKind::Computer];

    pub fn label(self) -> &'static str {
        match self {
            DeviceKind::Iphone => "iPhone",
            DeviceKind::Ipad => "iPad",
            DeviceKind::Android => "Android phone/tablet",
            DeviceKind::AndroidTv => "TV / Android TV",
            DeviceKind::Computer => "Computer",
            DeviceKind::Unknown => "Unknown device",
        }
    }

    fn short_name(self) -> &'static str {
        match self {
            DeviceKind::Iphone => "iPhone",
            DeviceKind::Ipad => "iPad",
            DeviceKind::Android => "Android",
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
        t.tv_buttons = self.kind == DeviceKind::AndroidTv;
        t
    }

    pub fn is_ios(&self) -> bool {
        matches!(self.kind, DeviceKind::Iphone | DeviceKind::Ipad)
    }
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
}

impl Default for Feedback {
    fn default() -> Self {
        Self { glow: true, animation: Animation::default(), accent: Accent::default(), intensity: 1.0, sound: true, haptic: true }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Settings {
    #[serde(default)]
    pub feedback: Feedback,
    #[serde(default)]
    pub paused: bool,
    #[serde(default)]
    pub devices: Vec<Device>,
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
            .find(|e| !self.devices.iter().any(|d| d.edge == *e))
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
        });
        id
    }

    /// Assign an edge; a device already on that edge takes this one's old edge (swap).
    pub fn set_edge(&mut self, id: TargetId, edge: Edge) {
        let Some(old) = self.by_id(id).map(|d| d.edge) else { return };
        for d in self.devices.iter_mut() {
            if d.id != id && d.edge == edge {
                d.edge = old;
            }
        }
        if let Some(d) = self.by_id_mut(id) {
            d.edge = edge;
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
            if kind == DeviceKind::Ipad {
                d.landscape = true;
            }
            if let Some(n) = new_name {
                d.name = n;
            }
        }
    }

    pub fn forget(&mut self, id: TargetId) {
        self.devices.retain(|d| d.id != id);
    }

    pub fn targets(&self) -> Vec<Target> {
        self.devices.iter().map(Device::target).collect()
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
