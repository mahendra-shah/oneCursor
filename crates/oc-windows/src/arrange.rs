//! The oneCursor window's model: what the app gives the window to draw, and the
//! events it reports back. Same shape as the Mac window (oc-macos `arrange`).
//! Coordinates are this PC's desktop in physical pixels.

use crate::sheet::{Block, Ctl};
use oc_engine::Side;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Shape {
    /// iPhone: rounded corners, Dynamic Island.
    Phone,
    /// Android phone: squarer corners, punch-hole camera.
    AndroidPhone,
    /// iPad: even bezel, camera on the top bezel.
    Tablet,
    /// Android tablet: 16:10, camera on the long edge.
    AndroidTablet,
    /// TVs: a landscape screen on a stand.
    Screen,
    /// Laptops and PCs: an open lid over a keyboard deck.
    Laptop,
    /// Not identified yet: dashed outline with a question mark.
    Unknown,
}

/// One device as the canvas draws it.
#[derive(Clone, Debug)]
pub struct Tile {
    pub id: u32,
    pub name: String,
    /// "iPhone", "Android tablet", …
    pub kind: String,
    pub shape: Shape,
    pub color: u32,
    /// The user's symbol or emoji for this device, drawn above its name.
    pub symbol: Option<String>,
    pub landscape: bool,
    pub edge: Side,
    /// Fractions of the anchor's edge this device covers.
    pub span: (f64, f64),
    /// The device it sits beside; `None` = this PC.
    pub parent: Option<u32>,
    /// Other devices may sit beside this one.
    pub chainable: bool,
    pub connected: bool,
    /// The pointer crosses at its side (otherwise only a shortcut goes there).
    pub crosses: bool,
    /// The pointer is on this device right now.
    pub active: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Page {
    /// Every device, where it sits, and its settings: one place for all of it.
    #[default]
    Arrange,
    Effects,
    Shortcuts,
    Settings,
    Help,
}

impl Page {
    pub const ALL: [Page; 5] = [Page::Arrange, Page::Effects, Page::Shortcuts, Page::Settings, Page::Help];
    pub fn title(self) -> &'static str {
        match self {
            Page::Arrange => "Arrange",
            Page::Effects => "Effects",
            Page::Shortcuts => "Shortcuts",
            Page::Settings => "Settings",
            Page::Help => "Help",
        }
    }
    /// For a narrow window.
    pub fn short_subtitle(self) -> &'static str {
        match self {
            Page::Arrange => "Drag each device to where it sits.",
            Page::Effects => "What you see and hear.",
            Page::Shortcuts => "Keys and gestures.",
            Page::Settings => "How oneCursor behaves.",
            Page::Help => "Answers, and your privacy.",
        }
    }
    pub fn subtitle(self) -> &'static str {
        match self {
            Page::Arrange => "Drag each device to where it really sits. The pointer crosses where they touch.",
            Page::Effects => "What you see and hear as you move between devices.",
            Page::Shortcuts => "Keys and touchpad gestures.",
            Page::Settings => "How oneCursor starts, looks and behaves.",
            Page::Help => "How it works, what to do when something doesn't, and your privacy.",
        }
    }
}

/// The live readout at the bottom of the sidebar.
#[derive(Clone, Debug, Default)]
pub struct Meter {
    /// Bluetooth's state in a few words, and whether it is fine.
    pub state: String,
    pub good: bool,
    pub paused: bool,
    pub connected: usize,
    /// Devices added, connected or not.
    pub total: usize,
    /// Reported when the card is pressed (pause or resume).
    pub tag: u32,
}

/// Everything the window shows, rebuilt by the app after every change.
pub struct Model {
    pub page: Page,
    pub tiles: Vec<Tile>,
    pub selected: Option<u32>,
    /// The Arrange inspector: the selected device, or this PC.
    pub inspector: Vec<Block>,
    /// The current page when it is not Arrange.
    pub page_blocks: Vec<Block>,
    /// Controls at the right of the Arrange header (sent as `Form`).
    pub header: Vec<Ctl>,
    /// Devices left out of the canvas (hidden, or offline while offline ones are hidden).
    pub hidden: usize,
    pub meter: Meter,
    /// Glide the devices to their new places (a layout was chosen).
    pub animate: bool,
}

pub enum Event {
    Select(Option<u32>),
    /// A device was dropped: beside `parent` (`None` = this PC) on `edge`, covering `span`.
    Place { id: u32, parent: Option<u32>, edge: Side, span: (f64, f64) },
    Page(Page),
    /// A control on a page or in the inspector: `(tag, value)` as in `sheet`.
    Form(u32, f64),
    /// Text typed into an input, on every change.
    Text(u32, String),
    /// The window was closed (oneCursor stays in the tray).
    Closed,
}

/// A device's colour, by its number (from 1): the same however many come and go.
pub fn device_color(id: u32) -> u32 {
    crate::paint::DEVICE_COLORS[(id.max(1) - 1) as usize % crate::paint::DEVICE_COLORS.len()]
}
