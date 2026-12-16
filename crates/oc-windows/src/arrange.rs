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
    /// The pointer is on this device right now.
    pub active: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Page {
    #[default]
    Arrange,
    Devices,
    Feedback,
    Shortcuts,
    General,
}

impl Page {
    pub const ALL: [Page; 5] = [Page::Arrange, Page::Devices, Page::Feedback, Page::Shortcuts, Page::General];
    pub fn title(self) -> &'static str {
        match self {
            Page::Arrange => "Arrange",
            Page::Devices => "Devices",
            Page::Feedback => "Feedback",
            Page::Shortcuts => "Shortcuts",
            Page::General => "General",
        }
    }
    pub fn subtitle(self) -> &'static str {
        match self {
            Page::Arrange => "Put each device where it really sits. The pointer crosses where they touch.",
            Page::Devices => "Everything paired with this PC.",
            Page::Feedback => "What you see and hear as you move between devices.",
            Page::Shortcuts => "Move between screens without an edge.",
            Page::General => "Startup, resource use and troubleshooting.",
        }
    }
}

/// The live readout at the bottom of the sidebar.
#[derive(Clone, Debug, Default)]
pub struct Meter {
    pub bluetooth: bool,
    pub paused: bool,
    pub connected: usize,
    /// Devices added, connected or not.
    pub total: usize,
    pub memory: String,
    pub cpu: String,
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

/// Colour of the n-th device (0-based), as drawn on the canvas.
pub fn device_color(n: usize) -> u32 {
    crate::paint::DEVICE_COLORS[n % crate::paint::DEVICE_COLORS.len()]
}
