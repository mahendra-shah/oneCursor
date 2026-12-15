//! The oneCursor window: a native, on-demand desktop window in the "Instrument"
//! design (design/instrument.html). Graphite surfaces, one amber signal colour,
//! monospaced readouts and rulers in macOS points.
//!
//! Pages: **Arrange** (a canvas showing this Mac's displays and every device where
//! the pointer meets it, with drag-to-place and an inspector), **Feedback** and
//! **General** (settings rows supplied by the app).
//!
//! Like `form`, this module knows nothing about the app: it draws a [`Model`] and
//! reports [`Event`]s. While the window is open the app shows in the Dock and
//! the ⌘-Tab switcher; closing it returns oneCursor to the menu bar.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadOnly};
use objc2_app_kit::{
    NSAppearance, NSAppearanceCustomization, NSAppearanceNameDarkAqua, NSApplication, NSApplicationActivationPolicy,
    NSAutoresizingMaskOptions, NSBackingStoreType, NSBezierPath, NSBitmapImageFileType, NSEvent, NSFont, NSMenu,
    NSMenuItem, NSScreen, NSScrollView, NSTextField, NSTrackingArea, NSTrackingAreaOptions, NSView, NSWindow,
    NSWindowCollectionBehavior, NSWindowDelegate, NSWindowStyleMask, NSWindowTitleVisibility,
};
use objc2_foundation::{MainThreadMarker, NSDictionary, NSNotification, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize};
use oc_engine::{Rect, Side};

use crate::sheet::{Block, Ctl, SheetView};
use crate::paint::*;

// ───────────── Model ─────────────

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
    /// The iPhone/iPad it sits beside; `None` = this Mac.
    pub parent: Option<u32>,
    /// Other devices may sit beside this one (iPhone/iPad: exact pointer position).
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
    fn title(self) -> &'static str {
        match self {
            Page::Arrange => "Arrange",
            Page::Devices => "Devices",
            Page::Feedback => "Feedback",
            Page::Shortcuts => "Shortcuts",
            Page::General => "General",
        }
    }
    fn subtitle(self) -> &'static str {
        match self {
            Page::Arrange => "Put each device where it really sits. The pointer crosses where they touch.",
            Page::Devices => "Everything paired with this Mac.",
            Page::Feedback => "What you see, hear and feel as you move between devices.",
            Page::Shortcuts => "Move between screens without an edge.",
            Page::General => "Permissions, startup and troubleshooting.",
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
    /// Shown while the pointer rests on the status card.
    pub memory: String,
    pub cpu: String,
}

/// Everything the window shows, rebuilt by the app after every change.
pub struct Model {
    pub page: Page,
    pub tiles: Vec<Tile>,
    pub selected: Option<u32>,
    /// The Arrange inspector: the selected device, or this Mac.
    pub inspector: Vec<Block>,
    /// The current page when it is not Arrange.
    pub page_blocks: Vec<Block>,
    /// Controls at the right of the Arrange header (a row of `Ctl`s, sent as `Form`).
    pub header: Vec<Ctl>,
    /// Devices left out of the canvas (hidden, or offline while offline ones are hidden).
    pub hidden: usize,
    pub meter: Meter,
    /// Glide the devices to their new places (a layout was chosen).
    pub animate: bool,
}

pub enum Event {
    Select(Option<u32>),
    /// A device was dropped: beside `parent` (`None` = this Mac) on `edge`, covering `span`.
    Place { id: u32, parent: Option<u32>, edge: Side, span: (f64, f64) },
    Page(Page),
    /// A control on a page or in the inspector: `(tag, value)` as in `sheet`.
    Form(u32, f64),
    /// Text typed into an input on a page or in the inspector, on every change.
    Text(u32, String),
    /// The window was closed; the app may drop it to free its memory.
    Closed,
}

/// Colour of the n-th device (0-based), as drawn on the canvas.
pub fn device_color(n: usize) -> u32 {
    DEVICE_COLORS[n % DEVICE_COLORS.len()]
}

type Emit = Rc<dyn Fn(Event)>;
type ResizeFn = Box<dyn Fn(NSSize)>;

// ───────────── Geometry (world = macOS global points, y down) ─────────────

struct Display {
    r: Rect,
    name: String,
    main: bool,
}

fn screens(mtm: MainThreadMarker) -> Vec<Display> {
    let list = NSScreen::screens(mtm);
    let Some(first) = list.firstObject() else {
        return Vec::new();
    };
    let h0 = first.frame().size.height;
    list.iter()
        .enumerate()
        .map(|(i, s)| {
            let f = s.frame();
            Display {
                r: Rect::new(f.origin.x, h0 - (f.origin.y + f.size.height), f.size.width, f.size.height),
                name: s.localizedName().to_string(),
                main: i == 0,
            }
        })
        .collect()
}

fn union(a: Rect, b: Rect) -> Rect {
    let x0 = a.x.min(b.x);
    let y0 = a.y.min(b.y);
    Rect::new(x0, y0, (a.x + a.w).max(b.x + b.w) - x0, (a.y + a.h).max(b.y + b.h) - y0)
}

fn vertical(s: Side) -> bool {
    matches!(s, Side::Left | Side::Right)
}

fn natural(t: &Tile) -> (f64, f64) {
    let (w, h) = match t.shape {
        Shape::Phone | Shape::Unknown => (402.0, 874.0),
        Shape::AndroidPhone => (412.0, 915.0),
        Shape::Tablet => (820.0, 1180.0),
        Shape::AndroidTablet => (800.0, 1280.0),
        Shape::Screen => return (1536.0, 864.0),
        Shape::Laptop => return (1512.0, 1060.0),
    };
    if t.landscape { (h, w) } else { (w, h) }
}

/// Where a device of `size` sits on `side` of `anchor` covering `span`: scaled down
/// so it is no longer than its part of the edge. Returns (rect, portal endpoints).
fn place_rect(anchor: Rect, side: Side, span: (f64, f64), size: (f64, f64), gap: f64) -> (Rect, [(f64, f64); 2]) {
    let (len, start) = if vertical(side) { (anchor.h, anchor.y) } else { (anchor.w, anchor.x) };
    let (a, b) = (start + span.0 * len, start + span.1 * len);
    let along = if vertical(side) { size.1 } else { size.0 };
    let k = (0.9 * (b - a) / along).min(1.0);
    let (w, h) = (size.0 * k, size.1 * k);
    let mid = (a + b) / 2.0;
    match side {
        Side::Right => {
            let x = anchor.x + anchor.w;
            (Rect::new(x + gap, mid - h / 2.0, w, h), [(x, a), (x, b)])
        }
        Side::Left => (Rect::new(anchor.x - gap - w, mid - h / 2.0, w, h), [(anchor.x, a), (anchor.x, b)]),
        Side::Bottom => {
            let y = anchor.y + anchor.h;
            (Rect::new(mid - w / 2.0, y + gap, w, h), [(a, y), (b, y)])
        }
        Side::Top => (Rect::new(mid - w / 2.0, anchor.y - gap - h, w, h), [(a, anchor.y), (b, anchor.y)]),
    }
}

#[derive(Clone, Copy)]
struct Placed {
    rect: Rect,
    portal: [(f64, f64); 2],
}

/// Lay every tile out around the desktop. `ghost` pins one tile (being dragged)
/// at a rect; its chained devices follow it.
fn layout(desk: Rect, tiles: &[Tile], ghost: Option<(u32, Rect)>, gap: f64) -> HashMap<u32, Placed> {
    let mut out: HashMap<u32, Placed> = HashMap::new();
    for _ in 0..=tiles.len() {
        let mut progress = false;
        for t in tiles {
            if out.contains_key(&t.id) {
                continue;
            }
            if let Some((gid, r)) = ghost
                && gid == t.id
            {
                out.insert(t.id, Placed { rect: r, portal: [(0.0, 0.0); 2] });
                progress = true;
                continue;
            }
            let parent = t.parent.and_then(|p| tiles.iter().find(|x| x.id == p)).filter(|p| p.chainable);
            let anchor = match parent {
                None => desk,
                Some(p) => match out.get(&p.id) {
                    Some(pp) => pp.rect,
                    None => continue, // parent not laid out yet
                },
            };
            let (rect, portal) = place_rect(anchor, t.edge, t.span, natural(t), gap);
            out.insert(t.id, Placed { rect, portal });
            progress = true;
        }
        if !progress {
            break;
        }
    }
    out
}

fn descends(tiles: &[Tile], id: u32, ancestor: u32) -> bool {
    let mut cur = tiles.iter().find(|t| t.id == id).and_then(|t| t.parent);
    for _ in 0..=tiles.len() {
        match cur {
            None => return false,
            Some(p) if p == ancestor => return true,
            Some(p) => cur = tiles.iter().find(|t| t.id == p).and_then(|t| t.parent),
        }
    }
    true
}

const WHOLE: [(f64, f64); 1] = [(0.0, 1.0)];
const HALVES: [(f64, f64); 2] = [(0.0, 0.5), (0.5, 1.0)];
const THIRDS: [(f64, f64); 3] = [(0.0, 1.0 / 3.0), (1.0 / 3.0, 2.0 / 3.0), (2.0 / 3.0, 1.0)];

fn span_word(side: Side, span: (f64, f64)) -> String {
    let (a, b) = if vertical(side) { ("top", "bottom") } else { ("left", "right") };
    let near = |x: (f64, f64)| (x.0 - span.0).abs() < 1e-3 && (x.1 - span.1).abs() < 1e-3;
    if near(WHOLE[0]) {
        "whole edge".into()
    } else if near(HALVES[0]) {
        format!("{a} half")
    } else if near(HALVES[1]) {
        format!("{b} half")
    } else if near(THIRDS[0]) {
        format!("{a} third")
    } else if near(THIRDS[1]) {
        "middle third".into()
    } else if near(THIRDS[2]) {
        format!("{b} third")
    } else {
        format!("{:.0}–{:.0}%", span.0 * 100.0, span.1 * 100.0)
    }
}

fn side_word(s: Side) -> &'static str {
    match s {
        Side::Right => "Right",
        Side::Left => "Left",
        Side::Top => "Top",
        Side::Bottom => "Bottom",
    }
}

/// A drop target found while dragging.
#[derive(Clone, Copy)]
struct Cand {
    parent: Option<u32>,
    side: Side,
    span: (f64, f64),
    rect: Rect,
    portal: [(f64, f64); 2],
}

/// The best place for tile `id` whose dragged centre is at `c`: the nearest edge of
/// the desktop or of a chainable device, covering `width` of it (whole, half or
/// third). Dropping a whole-edge device on an occupied edge takes half of it.
fn snap(desk: Rect, tiles: &[Tile], placed: &HashMap<u32, Placed>, id: u32, c: (f64, f64), width: f64, gap: f64) -> Option<Cand> {
    let me = tiles.iter().find(|t| t.id == id)?;
    let size = natural(me);
    let mut anchors: Vec<(Option<u32>, Rect, Option<Side>)> = vec![(None, desk, None)];
    for t in tiles {
        if t.chainable
            && t.id != id
            && !descends(tiles, t.id, id)
            && let Some(p) = placed.get(&t.id)
        {
            // The side facing back where that device is entered from leads back, not onward.
            anchors.push((Some(t.id), p.rect, Some(t.edge.opposite())));
        }
    }
    let mut best: Option<(f64, Cand)> = None;
    for (parent, a, back) in anchors {
        for side in [Side::Right, Side::Left, Side::Top, Side::Bottom] {
            if back == Some(side) {
                continue;
            }
            let occupied = tiles.iter().any(|t| t.id != id && t.parent == parent && t.edge == side);
            let presets: &[(f64, f64)] = if width > 0.9 {
                if occupied { &HALVES } else { &WHOLE }
            } else if width > 0.4 {
                &HALVES
            } else {
                &THIRDS
            };
            let f = if vertical(side) { (c.1 - a.y) / a.h } else { (c.0 - a.x) / a.w };
            let span = *presets
                .iter()
                .min_by(|x, y| ((x.0 + x.1) / 2.0 - f).abs().total_cmp(&((y.0 + y.1) / 2.0 - f).abs()))
                .expect("non-empty");
            let (rect, portal) = place_rect(a, side, span, size, gap);
            let d = (rect.x + rect.w / 2.0 - c.0).hypot(rect.y + rect.h / 2.0 - c.1);
            if best.as_ref().is_none_or(|(bd, _)| d < *bd) {
                best = Some((d, Cand { parent, side, span, rect, portal }));
            }
        }
    }
    best.map(|(_, c)| c)
}

/// Shaking a device while dragging it: three quick back-and-forth reversals on
/// either axis within `WINDOW` seconds.
#[derive(Default)]
struct Shake {
    /// Per axis: direction of travel (-1, 0, 1) and distance moved against it so far.
    dir: [f64; 2],
    against: [f64; 2],
    reversals: Vec<f64>,
    fired_at: Option<f64>,
}

impl Shake {
    const WINDOW: f64 = 0.7;
    /// Distance (points) of travel the other way that counts as a reversal.
    const MIN_TRAVEL: f64 = 6.0;
    const COOLDOWN: f64 = 0.8;

    /// Feed one mouse movement (`d` in view points) at time `t` (seconds); true
    /// when this movement completes a shake.
    fn feed(&mut self, t: f64, d: (f64, f64)) -> bool {
        for (axis, v) in [d.0, d.1].into_iter().enumerate() {
            if v == 0.0 {
                continue;
            }
            let sign = v.signum();
            if self.dir[axis] == 0.0 || sign == self.dir[axis] {
                self.dir[axis] = sign;
                self.against[axis] = 0.0;
                continue;
            }
            self.against[axis] += v.abs();
            if self.against[axis] >= Self::MIN_TRAVEL {
                self.dir[axis] = sign;
                self.against[axis] = 0.0;
                self.reversals.push(t);
            }
        }
        self.reversals.retain(|&r| t - r <= Self::WINDOW);
        let cooled = self.fired_at.is_none_or(|f| t - f >= Self::COOLDOWN);
        if self.reversals.len() >= 3 && cooled {
            self.reversals.clear();
            self.fired_at = Some(t);
            return true;
        }
        false
    }
}

/// What a shake switches a dragged device's coverage to: whole edge ↔ half.
fn shaken(width: f64) -> f64 {
    if width > 0.9 { 0.5 } else { 1.0 }
}

// ───────────── Canvas ─────────────

const STATUS: f64 = 26.0;

#[derive(Clone, Copy)]
struct Xf {
    s: f64,
    ox: f64,
    oy: f64,
}

impl Xf {
    fn pt(&self, x: f64, y: f64) -> (f64, f64) {
        (x * self.s + self.ox, y * self.s + self.oy)
    }
    fn rect(&self, r: Rect) -> NSRect {
        let (x, y) = self.pt(r.x, r.y);
        nsrect(x, y, r.w * self.s, r.h * self.s)
    }
    fn world(&self, p: NSPoint) -> (f64, f64) {
        ((p.x - self.ox) / self.s, (p.y - self.oy) / self.s)
    }
}

struct Drag {
    id: u32,
    /// World offset from the tile's top-left to the mouse.
    grab: (f64, f64),
    size: (f64, f64),
    mouse: (f64, f64),
    cand: Option<Cand>,
    /// How much of an edge the device will cover (shaking switches whole ↔ half).
    width: f64,
    shake: Shake,
    /// Last mouse position in view points (for shake detection).
    last: NSPoint,
}

impl Drag {
    /// Start dragging tile `id`, keeping the share of its edge it covers now.
    fn new(tiles: &[Tile], id: u32, grab: (f64, f64), size: (f64, f64), mouse: (f64, f64), at: NSPoint) -> Self {
        let width = tiles.iter().find(|t| t.id == id).map_or(1.0, |t| t.span.1 - t.span.0);
        Self { id, grab, size, mouse, cand: None, width, shake: Shake::default(), last: at }
    }
}

#[derive(Default)]
struct CanvasState {
    displays: Vec<Display>,
    tiles: Vec<Tile>,
    selected: Option<u32>,
    hover: Option<(f64, f64)>,
    press: Option<(u32, NSPoint)>,
    drag: Option<Drag>,
    /// The view transform is frozen while dragging so the stage does not jump.
    frozen: Option<Xf>,
    /// Devices not drawn (for the status bar).
    hidden: usize,
    /// A glide in progress (a layout was chosen): when it started, and where each
    /// device was drawn before.
    glide: Option<(std::time::Instant, HashMap<u32, Rect>)>,
}

/// How long devices take to glide to a layout's places.
const GLIDE_S: f64 = 0.45;

fn lerp_rect(a: Rect, b: Rect, t: f64) -> Rect {
    let l = |x: f64, y: f64| x + (y - x) * t;
    Rect::new(l(a.x, b.x), l(a.y, b.y), l(a.w, b.w), l(a.h, b.h))
}

impl CanvasState {
    fn desk(&self) -> Rect {
        self.displays.iter().map(|d| d.r).reduce(union).unwrap_or(Rect::new(0.0, 0.0, 1440.0, 900.0))
    }
    fn gap(&self) -> f64 {
        let d = self.desk();
        0.045 * d.w.max(d.h)
    }
    fn ghost(&self) -> Option<(u32, Rect)> {
        self.drag.as_ref().map(|d| (d.id, Rect::new(d.mouse.0 - d.grab.0, d.mouse.1 - d.grab.1, d.size.0, d.size.1)))
    }
    fn placed(&self) -> HashMap<u32, Placed> {
        layout(self.desk(), &self.tiles, self.ghost(), self.gap())
    }
    fn xf(&self, stage: NSRect) -> Xf {
        if let Some(x) = self.frozen {
            return x;
        }
        let desk = self.desk();
        let placed = layout(desk, &self.tiles, None, self.gap());
        let mut b = placed.values().map(|p| p.rect).fold(desk, union);
        // Room for a device on every side, so dragging around never runs off the stage.
        let m = 0.3 * desk.w.max(desk.h);
        b = union(b, Rect::new(desk.x - m, desk.y - m * 0.8, desk.w + 2.0 * m, desk.h + 1.6 * m));
        let s = (stage.size.width * 0.94 / b.w).min(stage.size.height * 0.92 / b.h);
        Xf {
            s,
            ox: stage.origin.x + (stage.size.width - b.w * s) / 2.0 - b.x * s,
            oy: stage.origin.y + (stage.size.height - b.h * s) / 2.0 - b.y * s,
        }
    }
}

pub struct CanvasIvars {
    st: RefCell<CanvasState>,
    emit: RefCell<Option<Emit>>,
    strips: RefCell<Vec<Retained<StripView>>>,
    ghost: RefCell<Option<Retained<GhostView>>>,
}

define_class!(
    // SAFETY: NSView subclass overriding drawing and mouse handling; no Drop impl.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "OCArrangeCanvas"]
    #[ivars = CanvasIvars]
    struct CanvasView;

    impl CanvasView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _e: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            self.draw();
        }

        #[unsafe(method(setFrameSize:))]
        fn set_frame_size(&self, size: NSSize) {
            let _: () = unsafe { msg_send![super(self), setFrameSize: size] };
            self.layout_strips();
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, e: &NSEvent) {
            let p = self.local(e);
            let xf = self.ivars().st.borrow().xf(self.stage());
            self.ivars().st.borrow_mut().hover = Some(xf.world(p));
            self.touch_strips();
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _e: &NSEvent) {
            self.ivars().st.borrow_mut().hover = None;
            self.touch_strips();
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, e: &NSEvent) {
            // Clicking the canvas finishes typing in the inspector.
            if let Some(w) = self.window() {
                w.makeFirstResponder(None);
            }
            let p = self.local(e);
            let hit = {
                let st = self.ivars().st.borrow();
                let w = st.xf(self.stage()).world(p);
                let placed = st.placed();
                st.tiles.iter().rev().find(|t| placed.get(&t.id).is_some_and(|pl| contains(pl.rect, w))).map(|t| t.id)
            };
            {
                let mut st = self.ivars().st.borrow_mut();
                st.selected = hit;
                st.press = hit.map(|id| (id, p));
            }
            self.touch_all();
            self.emit(Event::Select(hit));
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, e: &NSEvent) {
            let p = self.local(e);
            let stage = self.stage();
            let mut st = self.ivars().st.borrow_mut();
            let xf = st.xf(stage);
            let w = xf.world(p);
            st.hover = Some(w);
            if st.drag.is_none() {
                let Some((id, at)) = st.press else { return };
                if (p.x - at.x).hypot(p.y - at.y) < 4.0 {
                    return;
                }
                let Some(r) = st.placed().get(&id).map(|pl| pl.rect) else { return };
                st.frozen = Some(xf);
                let start = xf.world(at);
                st.drag = Some(Drag::new(&st.tiles, id, (start.0 - r.x, start.1 - r.y), (r.w, r.h), w, at));
            }
            let started = st.drag.as_ref().is_some_and(|d| d.cand.is_none() && d.mouse == w);
            let shook = st.drag.as_mut().is_some_and(|d| {
                let moved = (p.x - d.last.x, p.y - d.last.y);
                d.last = p;
                let shook = d.shake.feed(e.timestamp(), moved);
                if shook {
                    d.width = shaken(d.width);
                }
                shook
            });
            drop(st);
            if shook {
                crate::feedback::haptic();
            }
            self.drag_update(w, started || shook);
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, _e: &NSEvent) {
            let dropped = {
                let mut st = self.ivars().st.borrow_mut();
                st.press = None;
                st.frozen = None;
                let d = st.drag.take();
                let dropped = d.and_then(|d| d.cand.map(|c| (d.id, c)));
                // Show the result at once; the app's refresh confirms it.
                if let Some((id, c)) = dropped
                    && let Some(t) = st.tiles.iter_mut().find(|t| t.id == id)
                {
                    t.parent = c.parent;
                    t.edge = c.side;
                    t.span = c.span;
                }
                dropped
            };
            // The drag is over: hide the dragged copy, repaint the canvas with the device in place.
            self.sync_ghost(false);
            self.touch_all();
            if let Some((id, c)) = dropped {
                self.emit(Event::Place { id, parent: c.parent, edge: c.side, span: c.span });
            }
        }
    }
);

/// The status bar: a small view of its own, so moving the mouse repaints a few
/// thousand pixels instead of the whole canvas.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Strip {
    Status,
}

pub struct StripIvars {
    kind: Strip,
    canvas: objc2::rc::Weak<CanvasView>,
}

define_class!(
    // SAFETY: NSView subclass overriding drawing and hit testing; no Drop impl.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "OCArrangeStrip"]
    #[ivars = StripIvars]
    struct StripView;

    impl StripView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        /// Clicks fall through to the canvas.
        #[unsafe(method(hitTest:))]
        fn hit_test(&self, _p: NSPoint) -> *mut NSView {
            std::ptr::null_mut()
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let Some(canvas) = self.ivars().canvas.load() else { return };
            let stage = canvas.stage();
            let st = canvas.ivars().st.borrow();
            let xf = st.xf(stage);
            let b = self.bounds();
            match self.ivars().kind {
                Strip::Status => status(b.size.width, &st, &xf),
            }
        }
    }
);

impl StripView {
    fn new(mtm: MainThreadMarker, kind: Strip, canvas: &CanvasView) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(StripIvars { kind, canvas: objc2::rc::Weak::from(canvas) });
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: nsrect(0.0, 0.0, 10.0, 10.0)] };
        this
    }
}

/// The device being dragged (with anything chained to it), drawn once into a small
/// view that then just moves — the big canvas is not repainted for every mouse move.
pub struct GhostIvars {
    canvas: objc2::rc::Weak<CanvasView>,
}

define_class!(
    // SAFETY: NSView subclass overriding drawing and hit testing; no Drop impl.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "OCArrangeGhost"]
    #[ivars = GhostIvars]
    struct GhostView;

    impl GhostView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(hitTest:))]
        fn hit_test(&self, _p: NSPoint) -> *mut NSView {
            std::ptr::null_mut()
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let Some(canvas) = self.ivars().canvas.load() else { return };
            let st = canvas.ivars().st.borrow();
            let Some(d) = &st.drag else { return };
            let xf = st.xf(canvas.stage());
            let o = self.frame().origin;
            // Draw in canvas coordinates, shifted to this view.
            let xf = Xf { s: xf.s, ox: xf.ox - o.x, oy: xf.oy - o.y };
            let placed = st.placed();
            let index = |id: u32| st.tiles.iter().position(|t| t.id == id).unwrap_or(0);
            for t in st.tiles.iter().filter(|t| t.id == d.id || descends(&st.tiles, t.id, d.id)) {
                if let Some(p) = placed.get(&t.id) {
                    if t.id != d.id {
                        beam(&xf, p, t.edge, device_color(index(t.id)), 0.07);
                        portal(&xf, p.portal, device_color(index(t.id)), false);
                    }
                    let _ = tile(&xf, p.rect, t, device_color(index(t.id)), t.id == d.id, 0.94);
                }
            }
        }
    }
);

impl GhostView {
    fn new(mtm: MainThreadMarker, canvas: &CanvasView) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(GhostIvars { canvas: objc2::rc::Weak::from(canvas) });
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: nsrect(0.0, 0.0, 10.0, 10.0)] };
        this.setHidden(true);
        this
    }
}

fn contains(r: Rect, p: (f64, f64)) -> bool {
    p.0 >= r.x && p.0 <= r.x + r.w && p.1 >= r.y && p.1 <= r.y + r.h
}

impl CanvasView {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(CanvasIvars {
            st: RefCell::new(CanvasState::default()),
            emit: RefCell::new(None),
            strips: RefCell::new(Vec::new()),
            ghost: RefCell::new(None),
        });
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: nsrect(0.0, 0.0, 800.0, 600.0)] };
        let opts = NSTrackingAreaOptions::MouseMoved
            | NSTrackingAreaOptions::MouseEnteredAndExited
            | NSTrackingAreaOptions::ActiveInActiveApp
            | NSTrackingAreaOptions::InVisibleRect;
        let owner: &AnyObject = &this;
        let area = unsafe {
            NSTrackingArea::initWithRect_options_owner_userInfo(objc2::AllocAnyThread::alloc(), NSRect::ZERO, opts, Some(owner), None)
        };
        this.addTrackingArea(&area);
        let _: () = unsafe { msg_send![&*this, setClipsToBounds: true] };
        let ghost = GhostView::new(mtm, &this);
        this.addSubview(&ghost);
        *this.ivars().ghost.borrow_mut() = Some(ghost);
        let strips: Vec<_> = [Strip::Status].into_iter().map(|k| StripView::new(mtm, k, &this)).collect();
        for s in &strips {
            this.addSubview(s);
        }
        *this.ivars().strips.borrow_mut() = strips;
        this.layout_strips();
        this
    }

    fn layout_strips(&self) {
        let b = self.bounds();
        for s in self.ivars().strips.borrow().iter() {
            s.setFrame(match s.ivars().kind {
                Strip::Status => nsrect(0.0, b.size.height - STATUS, b.size.width, STATUS),
            });
            s.setNeedsDisplay(true);
        }
    }

    /// Repaint the rulers and status bar only (pointer moved).
    fn touch_strips(&self) {
        for s in self.ivars().strips.borrow().iter() {
            s.setNeedsDisplay(true);
        }
    }

    /// Where the dragged device and its chain are, in view coordinates (with room for
    /// the selection outline and colour tab).
    fn ghost_frame(&self) -> Option<NSRect> {
        let st = self.ivars().st.borrow();
        let d = st.drag.as_ref()?;
        let xf = st.xf(self.stage());
        let placed = st.placed();
        let r = st
            .tiles
            .iter()
            .filter(|t| t.id == d.id || descends(&st.tiles, t.id, d.id))
            .filter_map(|t| placed.get(&t.id))
            .flat_map(|p| {
                let a = p.rect;
                let mut v = vec![a];
                if p.portal[0] != p.portal[1] {
                    let (x0, y0) = p.portal[0];
                    let (x1, y1) = p.portal[1];
                    v.push(Rect::new(x0.min(x1), y0.min(y1), (x1 - x0).abs(), (y1 - y0).abs()));
                }
                v
            })
            .reduce(union)?;
        let n = xf.rect(r);
        Some(nsrect(n.origin.x - 16.0, n.origin.y - 16.0, n.size.width + 32.0, n.size.height + 36.0))
    }

    /// Move the drag to world point `w` (the mouse). The canvas is repainted only when
    /// the drop target changes; otherwise just the dragged view moves.
    fn drag_update(&self, w: (f64, f64), started: bool) {
        let changed = {
            let mut st = self.ivars().st.borrow_mut();
            st.hover = Some(w);
            let (desk, gap) = (st.desk(), st.gap());
            let Some((id, grab, size, width)) = st.drag.as_ref().map(|d| (d.id, d.grab, d.size, d.width)) else {
                return;
            };
            let centre = (w.0 - grab.0 + size.0 / 2.0, w.1 - grab.1 + size.1 / 2.0);
            let placed = layout(desk, &st.tiles, None, gap);
            let found = snap(desk, &st.tiles, &placed, id, centre, width, gap);
            let d = st.drag.as_mut().expect("dragging");
            d.mouse = w;
            let key = |c: &Option<Cand>| c.map(|c| (c.parent, c.side, c.span));
            let changed = key(&d.cand) != key(&found);
            d.cand = found;
            changed
        };
        self.sync_ghost(started);
        if started || changed {
            self.setNeedsDisplay(true);
        }
        self.touch_strips();
    }

    /// Start, move or end the dragged view.
    fn sync_ghost(&self, start: bool) {
        let Some(g) = self.ivars().ghost.borrow().clone() else {
            return;
        };
        match self.ghost_frame() {
            Some(f) if start => {
                g.setFrame(f);
                g.setHidden(false);
                g.setNeedsDisplay(true);
            }
            Some(f) => g.setFrameOrigin(f.origin),
            None => g.setHidden(true),
        }
    }

    /// Repaint everything (the layout or a drag changed).
    fn touch_all(&self) {
        self.setNeedsDisplay(true);
        self.touch_strips();
    }

    fn emit(&self, e: Event) {
        let f = self.ivars().emit.borrow().clone();
        if let Some(f) = f {
            f(e);
        }
    }

    fn local(&self, e: &NSEvent) -> NSPoint {
        self.convertPoint_fromView(e.locationInWindow(), None)
    }

    fn stage(&self) -> NSRect {
        let b = self.bounds();
        nsrect(0.0, 0.0, b.size.width.max(1.0), (b.size.height - STATUS).max(1.0))
    }

    fn set(&self, displays: Vec<Display>, tiles: Vec<Tile>, selected: Option<u32>, hidden: usize, glide: bool) {
        let mut st = self.ivars().st.borrow_mut();
        if st.drag.is_some() {
            return; // never yank a tile out from under the pointer
        }
        // Where everything is drawn now, to glide from (not with Reduce Motion on).
        let from = (glide && !crate::notice::reduce_motion()).then(|| st.placed().into_iter().map(|(id, p)| (id, p.rect)).collect::<HashMap<_, _>>());
        st.hidden = hidden;
        st.displays = displays;
        st.tiles = tiles;
        st.selected = selected;
        if let Some(from) = from {
            st.glide = Some((std::time::Instant::now(), from));
        }
        let gliding = st.glide.is_some();
        drop(st);
        self.touch_all();
        if gliding {
            Self::glide_frame(objc2::Message::retain(self));
        }
    }

    /// One frame of a glide: redraw, and come back for the next until it's done.
    fn glide_frame(this: Retained<Self>) {
        let done = {
            let mut st = this.ivars().st.borrow_mut();
            let done = st.glide.as_ref().is_none_or(|(t0, _)| t0.elapsed().as_secs_f64() >= GLIDE_S);
            if done {
                st.glide = None;
            }
            done
        };
        this.touch_all();
        if !done {
            crate::runloop::after(1.0 / 60.0, move || Self::glide_frame(this));
        }
    }

    fn draw(&self) {
        let st = self.ivars().st.borrow();
        let b = self.bounds();
        let stage = self.stage();
        let xf = st.xf(stage);
        let desk = st.desk();

        // Stage and a quiet dot grid: a surface to arrange on, not a drawing board.
        fill(stage, 0x111111, 1.0);
        let grid = NSBezierPath::new();
        let mut y = stage.origin.y + 12.0;
        while y < stage.origin.y + stage.size.height {
            let mut x = stage.origin.x + 12.0;
            while x < stage.origin.x + stage.size.width {
                grid.appendBezierPathWithRect(nsrect(x.floor(), y.floor(), 1.5, 1.5));
                x += 24.0;
            }
            y += 24.0;
        }
        fill_path(&grid, 0x2a2a2a, 1.0);

        let mut placed = st.placed();
        // Mid-glide: each device between where it was and where it's going (ease out).
        let gliding = if let Some((t0, from)) = &st.glide {
            let t = (t0.elapsed().as_secs_f64() / GLIDE_S).clamp(0.0, 1.0);
            let e = 1.0 - (1.0 - t).powi(3);
            for (id, p) in placed.iter_mut() {
                if let Some(a) = from.get(id) {
                    p.rect = lerp_rect(*a, p.rect, e);
                }
            }
            true
        } else {
            false
        };
        let index = |id: u32| st.tiles.iter().position(|t| t.id == id).unwrap_or(0);
        let color = |id: u32| DEVICE_COLORS[index(id) % DEVICE_COLORS.len()];
        let dragging = st.drag.as_ref().map(|d| d.id);
        let moving = |id: u32| dragging.is_some_and(|g| g == id || descends(&st.tiles, id, g));

        // Beams: the part of the edge each device covers, fanning out to the device.
        for t in st.tiles.iter().filter(|t| !moving(t.id) && !gliding) {
            if let Some(p) = placed.get(&t.id) {
                beam(&xf, p, t.edge, color(t.id), 0.07);
            }
        }

        // Displays.
        for d in &st.displays {
            let r = xf.rect(d.r);
            let body = rounded(r, 4.0);
            fill_path(&body, 0x161616, 1.0);
            stroke_path(&body, 0x3d3d3d, 1.0, 1.0);
            if d.main {
                let mb = NSBezierPath::new();
                let yy = (r.origin.y + 7.0).floor() + 0.5;
                mb.moveToPoint(NSPoint::new(r.origin.x + 1.0, yy));
                mb.lineToPoint(NSPoint::new(r.origin.x + r.size.width - 1.0, yy));
                dashed(&mb, 3.0, 3.0);
                stroke_path(&mb, 0x333333, 1.0, 1.0);
            }
            let cx = r.origin.x + r.size.width / 2.0;
            let cy = r.origin.y + r.size.height / 2.0;
            text_centered(&d.name, cx, cy - 16.0, &sans(13.0, true), TEXT, 1.0, r.size.width - 16.0);
            let dims = format!("{:.0} × {:.0}{}", d.r.w, d.r.h, if d.main { " · main" } else { "" });
            text_centered(&dims, cx, cy + 3.0, &mono(10.5, false), MUTED, 1.0, r.size.width - 16.0);
        }

        // Portals: where the pointer crosses.
        for t in st.tiles.iter().filter(|t| !moving(t.id) && !gliding) {
            if let Some(p) = placed.get(&t.id) {
                portal(&xf, p.portal, color(t.id), dragging.is_some());
            }
        }

        // Devices at rest. A name that doesn't fit inside its tile goes under it, below
        // the colour tab, wherever that doesn't run into another device or a display.
        let mut unnamed = Vec::new();
        for t in st.tiles.iter().filter(|t| !moving(t.id)) {
            if let Some(p) = placed.get(&t.id)
                && !tile(&xf, p.rect, t, color(t.id), st.selected == Some(t.id), 1.0)
            {
                unnamed.push((t, xf.rect(p.rect)));
            }
        }
        let blocks: Vec<NSRect> = placed
            .iter()
            .filter(|(id, _)| !moving(**id))
            .map(|(_, p)| xf.rect(p.rect))
            .chain(st.displays.iter().map(|d| xf.rect(d.r)))
            .collect();
        let cf = sans(10.5, true);
        for (t, r) in unnamed {
            let w = text_w(&t.name, &cf).min(r.size.width * 3.0);
            let y = r.origin.y + r.size.height + 13.0;
            let overlaps = |cap: &NSRect, b: &NSRect| {
                cap.origin.x < b.origin.x + b.size.width
                    && b.origin.x < cap.origin.x + cap.size.width
                    && cap.origin.y < b.origin.y + b.size.height
                    && b.origin.y < cap.origin.y + cap.size.height
            };
            // Centred under the tile, else flush with its right or left side.
            let spot = [r.origin.x + (r.size.width - w) / 2.0, r.origin.x + r.size.width - w, r.origin.x]
                .into_iter()
                .map(|x| nsrect(x, y, w, 14.0))
                .find(|cap| {
                    !blocks.iter().any(|b| overlaps(cap, b))
                        && cap.origin.x >= stage.origin.x
                        && cap.origin.x + w <= stage.origin.x + stage.size.width
                        && y + 14.0 < stage.origin.y + stage.size.height
                });
            if let Some(cap) = spot {
                text(&t.name, cap.origin.x, cap.origin.y, &cf, TEXT2, 1.0, w + 1.0);
            }
        }

        // Drop target (the dragged device itself is drawn by the ghost view).
        if let Some(d) = &st.drag
            && let Some(c) = &d.cand
        {
            let r = xf.rect(c.rect);
            let outline = rounded(r, 6.0);
            fill_path(&outline, AMBER, 0.06);
            dashed(&outline, 4.0, 3.0);
            stroke_path(&outline, AMBER, 0.9, 1.0);
            portal(&xf, c.portal, AMBER, false);
        }

        if st.tiles.is_empty() {
            let r = xf.rect(desk);
            text_centered(
                "No devices yet. Pair one from its Bluetooth settings.",
                r.origin.x + r.size.width / 2.0,
                r.origin.y + r.size.height + 26.0,
                &sans(13.0, false),
                MUTED,
                1.0,
                stage.size.width - 40.0,
            );
        }

        let _ = b;
    }
}

fn place_words(tiles: &[Tile], parent: Option<u32>, side: Side, span: (f64, f64)) -> String {
    let place = match parent.and_then(|p| tiles.iter().find(|t| t.id == p)) {
        None => format!("{} edge", side_word(side)),
        Some(p) => format!("{} of {}", side_word(side), p.name),
    };
    format!("{place} · {}", span_word(side, span))
}

fn status(width: f64, st: &CanvasState, _xf: &Xf) {
    fill(nsrect(0.0, 0.0, width, STATUS), 0x121212, 1.0);
    fill(nsrect(0.0, 0.0, width, 1.0), LINE, 1.0);
    let sf = sans(11.5, false);
    let sb = sans(11.5, true);
    let ty = 6.0;
    let mut x = 12.0;
    let plural = |n: usize, one: &'static str, many: &'static str| if n == 1 { one } else { many };
    let (nt, nc) = (st.tiles.len(), st.tiles.iter().filter(|t| t.connected).count());
    let hovered = st.hover.and_then(|h| {
        let placed = st.placed();
        st.tiles.iter().find(|t| placed.get(&t.id).is_some_and(|p| contains(p.rect, h)))
    });
    // What the bar says: the drop spot while dragging, else the device under the
    // pointer or the one selected, else the counts and a hint.
    let line: Option<(String, u32, bool)> = if let Some(d) = &st.drag {
        Some(match &d.cand {
            None => ("No spot here".to_string(), MUTED, true),
            Some(c) => (
                format!("Drop: {}  ·  shake for {}", place_words(&st.tiles, c.parent, c.side, c.span), if d.width > 0.9 { "half an edge" } else { "the whole edge" }),
                AMBER,
                true,
            ),
        })
    } else {
        hovered.or_else(|| st.selected.and_then(|id| st.tiles.iter().find(|t| t.id == id))).map(|t| {
            (format!("{}  ·  {}  ·  {}", t.name, tile_state(t).0, place_words(&st.tiles, t.parent, t.edge, t.span)), TEXT2, false)
        })
    };
    if let Some((msg, c, bold)) = line {
        text(&msg, x, ty, if bold { &sb } else { &sf }, c, 1.0, width - 24.0);
        return;
    }
    for (value, label) in [(nc, "connected"), (nt, plural(nt, "device", "devices")), (st.hidden, "hidden")] {
        if label == "hidden" && value == 0 {
            continue;
        }
        x += text(&value.to_string(), x, ty, &sb, TEXT, 1.0, 400.0) + 4.0;
        x += text(label, x, ty, &sf, MUTED, 1.0, 400.0) + 14.0;
    }
    let hint = "Drop a device beside another to chain them · shake while dragging for half an edge";
    let hw = text_w(hint, &sf);
    if width - x - 12.0 >= hw {
        text(hint, width - hw - 12.0, ty, &sf, MUTED, 1.0, hw + 2.0);
    }
}

/// Faint fan from the covered part of the edge to the device's facing side.
fn beam(xf: &Xf, p: &Placed, side: Side, c: u32, a: f64) {
    let [(ax, ay), (bx, by)] = p.portal;
    if (ax, ay) == (bx, by) {
        return;
    }
    let r = p.rect;
    let (f0, f1) = match side {
        Side::Right => ((r.x, r.y), (r.x, r.y + r.h)),
        Side::Left => ((r.x + r.w, r.y), (r.x + r.w, r.y + r.h)),
        Side::Bottom => ((r.x, r.y), (r.x + r.w, r.y)),
        Side::Top => ((r.x, r.y + r.h), (r.x + r.w, r.y + r.h)),
    };
    let path = NSBezierPath::new();
    let pts = [xf.pt(ax, ay), xf.pt(f0.0, f0.1), xf.pt(f1.0, f1.1), xf.pt(bx, by)];
    path.moveToPoint(NSPoint::new(pts[0].0, pts[0].1));
    for q in &pts[1..] {
        path.lineToPoint(NSPoint::new(q.0, q.1));
    }
    path.closePath();
    fill_path(&path, c, a);
}

fn portal(xf: &Xf, seg: [(f64, f64); 2], c: u32, dim: bool) {
    let [(ax, ay), (bx, by)] = seg;
    if (ax, ay) == (bx, by) {
        return;
    }
    let (x0, y0) = xf.pt(ax, ay);
    let (x1, y1) = xf.pt(bx, by);
    let a = if dim { 0.35 } else { 1.0 };
    line(x0, y0, x1, y1, c, 0.22 * a, 6.0);
    line(x0, y0, x1, y1, c, a, 2.0);
}

/// Returns false when the name did not fit inside (the caller may caption it).
fn tile(xf: &Xf, r: Rect, t: &Tile, c: u32, selected: bool, alpha: f64) -> bool {
    let full = xf.rect(r);
    // A laptop is its lid (the screen) over a wider, thin keyboard deck.
    let (r, deck) = if t.shape == Shape::Laptop {
        let (w, h) = (full.size.width, full.size.height);
        let dh = (h * 0.075).max(3.0);
        let side = w * 0.07;
        (nsrect(full.origin.x + side, full.origin.y, w - 2.0 * side, h - dh), Some(nsrect(full.origin.x, full.origin.y + h - dh, w, dh)))
    } else {
        (full, None)
    };
    let short = r.size.width.min(r.size.height);
    let rad = match t.shape {
        Shape::Phone | Shape::Unknown => short * 0.14,
        Shape::AndroidPhone => short * 0.09,
        Shape::Tablet => short * 0.06,
        Shape::AndroidTablet => short * 0.04,
        Shape::Screen => 3.0,
        Shape::Laptop => (short * 0.035).max(3.0),
    };
    if selected {
        let o = rounded(nsrect(full.origin.x - 4.0, full.origin.y - 4.0, full.size.width + 8.0, full.size.height + 8.0), rad + 4.0);
        stroke_path(&o, AMBER, alpha, 2.0);
    }
    if t.active {
        let o = rounded(nsrect(full.origin.x - 9.0, full.origin.y - 9.0, full.size.width + 18.0, full.size.height + 18.0), rad + 9.0);
        dashed(&o, 2.0, 3.0);
        stroke_path(&o, c, alpha, 1.0);
    }
    if let Some(d) = deck {
        let p = rounded(d, (d.size.height * 0.45).min(4.0));
        fill_path(&p, 0x1e1e1e, alpha);
        stroke_path(&p, if selected { 0x8a8a8a } else { 0x555555 }, alpha, 1.0);
        // The thumb notch at the front edge of the deck.
        let nw = d.size.width * 0.14;
        fill(nsrect(d.origin.x + (d.size.width - nw) / 2.0, d.origin.y + d.size.height - 1.5, nw, 1.0), 0x555555, alpha);
    }
    let body = rounded(r, rad);
    fill_path(&body, 0x151515, alpha);
    if t.shape == Shape::Unknown {
        dashed(&body, 4.0, 3.0);
    }
    stroke_path(&body, if selected { 0x8a8a8a } else { 0x555555 }, alpha, 1.0);
    let inset = (short * 0.035).clamp(2.0, 5.0);
    let scr = nsrect(r.origin.x + inset, r.origin.y + inset, r.size.width - 2.0 * inset, r.size.height - 2.0 * inset);
    fill_path(&rounded(scr, (rad - inset).max(1.0)), 0x1b1b1b, alpha);
    // Dynamic Island, drawn as an outline.
    if t.shape == Shape::Phone && short > 36.0 {
        let (iw, ih) = (short * 0.3, (short * 0.07).max(4.0));
        let isl = if r.size.height >= r.size.width {
            nsrect(r.origin.x + (r.size.width - iw) / 2.0, r.origin.y + inset + short * 0.05, iw, ih)
        } else {
            nsrect(r.origin.x + inset + short * 0.05, r.origin.y + (r.size.height - iw) / 2.0, ih, iw)
        };
        stroke_path(&rounded(isl, ih / 2.0), 0x555555, alpha, 1.0);
    }
    let portrait = r.size.height >= r.size.width;
    let cam = |cx: f64, cy: f64, d: f64| stroke_path(&NSBezierPath::bezierPathWithOvalInRect(nsrect(cx - d / 2.0, cy - d / 2.0, d, d)), 0x555555, alpha, 1.0);
    match t.shape {
        // Punch-hole camera near the top (or the side, in landscape).
        Shape::AndroidPhone if short > 30.0 => {
            let d = (short * 0.07).clamp(3.0, 7.0);
            if portrait {
                cam(r.origin.x + r.size.width / 2.0, r.origin.y + inset + short * 0.07, d)
            } else {
                cam(r.origin.x + inset + short * 0.07, r.origin.y + r.size.height / 2.0, d)
            }
        }
        // iPad: camera centred on the top bezel (the long edge in landscape).
        Shape::Tablet if short > 30.0 => cam(r.origin.x + r.size.width / 2.0, r.origin.y + inset / 2.0 + 0.5, 2.5),
        // Android tablet: camera on the long edge, off to one side, and speaker grilles.
        Shape::AndroidTablet if short > 30.0 => {
            let (x0, y0, w, h) = (r.origin.x, r.origin.y, r.size.width, r.size.height);
            if portrait {
                cam(x0 + w / 2.0, y0 + inset / 2.0 + 0.5, 2.5);
                fill(nsrect(x0 + w * 0.3, y0 + h - inset / 2.0 - 0.5, w * 0.12, 1.0), 0x555555, alpha);
                fill(nsrect(x0 + w * 0.58, y0 + h - inset / 2.0 - 0.5, w * 0.12, 1.0), 0x555555, alpha);
            } else {
                cam(x0 + w / 2.0, y0 + inset / 2.0 + 0.5, 2.5);
                fill(nsrect(x0 + inset / 2.0 - 0.5, y0 + h * 0.35, 1.0, h * 0.3), 0x555555, alpha);
                fill(nsrect(x0 + w - inset / 2.0 - 0.5, y0 + h * 0.35, 1.0, h * 0.3), 0x555555, alpha);
            }
        }
        // Laptop: camera centred in the top bezel.
        Shape::Laptop if short > 30.0 => cam(r.origin.x + r.size.width / 2.0, r.origin.y + inset / 2.0 + 0.5, 2.5),
        // TV: a stand under the screen.
        Shape::Screen => {
            fill(nsrect(r.origin.x + r.size.width * 0.42, r.origin.y + r.size.height, r.size.width * 0.16, 3.0), 0x444444, alpha);
        }
        Shape::Unknown => {
            let f = mono((short * 0.35).clamp(14.0, 34.0), true);
            let q = "?";
            text(q, r.origin.x + (r.size.width - text_w(q, &f)) / 2.0, r.origin.y + r.size.height * 0.2, &f, 0x444444, alpha, short);
        }
        _ => {}
    }
    // Monogram badge, name and state, centred; a state light in the corner.
    let cx = r.origin.x + r.size.width / 2.0;
    let mw = r.size.width - 10.0;
    let (state, state_c) = tile_state(t);
    // The name on one line, or on two at a word break; never cut short. When it
    // can't fit, the badge carries the initials and the status bar the full name.
    let name_lines: Option<(Vec<String>, Font)> = [12.0, 11.0, 10.0].into_iter().find_map(|sz| {
        let f = sans(sz, true);
        if text_w(&t.name, &f) <= mw {
            return Some((vec![t.name.clone()], f));
        }
        let (a, b) = t.name.split_once(' ')?;
        (text_w(a, &f) <= mw && text_w(b, &f) <= mw).then(|| (vec![a.to_string(), b.to_string()], f))
    });
    let state_f = sans(10.5, true);
    let state_fits = text_w(state, &state_f) <= mw;
    let avail = r.size.height - 14.0;
    let full_badge = (short * 0.34).clamp(18.0, 36.0).min(r.size.width - 12.0);
    let name_h = name_lines.as_ref().map_or(0.0, |(l, _)| 15.0 * l.len() as f64);
    // What fits, most first. The name is what identifies a device, so it goes last:
    // the badge drops first, then the state. A name too wide for the tile leaves the
    // badge, with initials (a symbol alone says nothing about which device it is).
    let need = |b: f64, n: bool, st: bool| b + if b > 0.0 && n { 6.0 } else { 0.0 } + if n { name_h } else { 0.0 } + if st { 15.0 } else { 0.0 };
    let options: [(f64, bool, bool); 6] = [
        (full_badge, true, true),
        (0.0, true, true),
        (0.0, true, false),
        (full_badge, false, true),
        (full_badge.min(avail - 4.0), false, false),
        (0.0, false, false),
    ];
    let (badge, show_name, show_state) = options
        .into_iter()
        .filter(|(_, n, st)| (!n || name_lines.is_some()) && (!st || state_fits))
        .find(|(b, n, st)| (*b == 0.0 || *b >= 14.0) && need(*b, *n, *st) <= avail)
        .unwrap_or((0.0, false, false));
    let block = need(badge, show_name, show_state);
    let mut y = r.origin.y + 3.0 + (r.size.height - block) / 2.0;
    if badge > 0.0 {
        monogram(nsrect(cx - badge / 2.0, y, badge, badge), t, c, alpha, name_lines.is_none());
        y += badge + 6.0;
    }
    if show_name && let Some((lines, f)) = &name_lines {
        for l in lines {
            text_centered(l, cx, y, f, TEXT, alpha, mw);
            y += 15.0;
        }
    }
    if show_state {
        text_centered(state, cx, y + 1.0, &state_f, state_c, alpha, mw);
    }
    let led = NSBezierPath::bezierPathWithOvalInRect(nsrect(r.origin.x + r.size.width - 12.0, r.origin.y + 7.0, 6.0, 6.0));
    if t.connected {
        fill_path(&led, state_c, alpha);
    } else {
        stroke_path(&led, FAINT, alpha, 1.0);
    }
    fill(nsrect(cx - 9.0, full.origin.y + full.size.height + 6.0, 18.0, 3.0), c, alpha);
    show_name
}

/// The one word a device's state reads as, and its colour (the same rule as the
/// status dots on every page: amber in use, green connected, grey offline).
fn tile_state(t: &Tile) -> (&'static str, u32) {
    if t.active {
        ("In use", AMBER)
    } else if t.connected {
        ("Connected", OK)
    } else {
        ("Offline", MUTED)
    }
}

/// "Work laptop" → "WL", "iPhone" → "iP": what a badge shows without a symbol.
pub(crate) fn initials(name: &str) -> String {
    let words: Vec<&str> = name.split_whitespace().filter(|w| w.chars().next().is_some_and(char::is_alphanumeric)).collect();
    match words.as_slice() {
        [] => "?".into(),
        [one] => one.chars().take(2).collect(),
        [a, b, ..] => [a, b].iter().filter_map(|w| w.chars().next()).flat_map(char::to_uppercase).collect(),
    }
}

/// A rounded square in the device's colour with its symbol, or its initials.
/// `initials_only`: the tile has no room for the name, so the badge must say who it is.
fn monogram(r: NSRect, t: &Tile, c: u32, alpha: f64, initials_only: bool) {
    let side = r.size.width;
    let p = rounded(r, side * 0.28);
    fill_path(&p, c, 0.16 * alpha);
    stroke_path(&p, c, 0.45 * alpha, 1.0);
    let (s, f, col) = match t.symbol.as_ref().filter(|_| !initials_only) {
        Some(sym) => (sym.clone(), sans(side * 0.55, false), TEXT),
        None => (initials(&t.name), sans(side * 0.4, true), c),
    };
    let h = f.font.ascender() - f.font.descender();
    text_centered(&s, r.origin.x + side / 2.0, r.origin.y + (side - h) / 2.0, &f, col, alpha, side);
}

// ───────────── Sidebar ─────────────

pub struct SideIvars {
    page: Cell<Page>,
    meter: RefCell<Meter>,
    emit: RefCell<Option<Emit>>,
    /// Icons only (narrow window); the page names then show as tooltips.
    compact: Cell<bool>,
    tips: RefCell<Vec<Retained<objc2_foundation::NSString>>>,
    /// The pointer is over the status card: it opens to show resource use.
    hover: Cell<bool>,
}

const NAV_TOP: f64 = 104.0;
const NAV_H: f64 = 36.0;

define_class!(
    // SAFETY: NSView subclass overriding drawing and clicks; no Drop impl.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "OCArrangeSidebar"]
    #[ivars = SideIvars]
    struct SidebarView;

    impl SidebarView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _e: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, e: &NSEvent) {
            let p = self.convertPoint_fromView(e.locationInWindow(), None);
            let i = ((p.y - NAV_TOP) / NAV_H).floor();
            if p.y < NAV_TOP || i < 0.0 || i as usize >= Page::ALL.len() || p.x < 8.0 || p.x > self.bounds().size.width - 8.0 {
                return;
            }
            let page = Page::ALL[i as usize];
            self.ivars().page.set(page);
            self.setNeedsDisplay(true);
            let f = self.ivars().emit.borrow().clone();
            if let Some(f) = f {
                f(Event::Page(page));
            }
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, e: &NSEvent) {
            let p = self.convertPoint_fromView(e.locationInWindow(), None);
            self.set_hover(inside_rect(self.card_rect(), p));
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _e: &NSEvent) {
            self.set_hover(false);
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            self.draw();
        }
    }
);

fn inside_rect(r: NSRect, p: NSPoint) -> bool {
    p.x >= r.origin.x && p.x <= r.origin.x + r.size.width && p.y >= r.origin.y && p.y <= r.origin.y + r.size.height
}

impl SidebarView {
    /// The status card at the bottom: two lines at rest, resource use under the pointer.
    fn card_rect(&self) -> NSRect {
        let b = self.bounds();
        if self.ivars().compact.get() {
            let h = if self.ivars().hover.get() { 118.0 } else { 44.0 };
            return nsrect(10.0, b.size.height - h - 14.0, b.size.width - 20.0, h);
        }
        let h = if self.ivars().hover.get() { 112.0 } else { 60.0 };
        nsrect(12.0, b.size.height - h - 14.0, b.size.width - 24.0, h)
    }

    fn set_hover(&self, on: bool) {
        if self.ivars().hover.replace(on) != on {
            self.setNeedsDisplay(true);
        }
    }

    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(SideIvars {
            page: Cell::new(Page::Arrange),
            meter: RefCell::default(),
            emit: RefCell::new(None),
            compact: Cell::new(false),
            tips: RefCell::new(Vec::new()),
            hover: Cell::new(false),
        });
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: nsrect(0.0, 0.0, SIDEBAR, 600.0)] };
        let opts = NSTrackingAreaOptions::MouseMoved
            | NSTrackingAreaOptions::MouseEnteredAndExited
            | NSTrackingAreaOptions::ActiveInActiveApp
            | NSTrackingAreaOptions::InVisibleRect;
        let owner: &AnyObject = &this;
        let area = unsafe {
            NSTrackingArea::initWithRect_options_owner_userInfo(objc2::AllocAnyThread::alloc(), NSRect::ZERO, opts, Some(owner), None)
        };
        this.addTrackingArea(&area);
        this
    }

    /// Icons only, or icons with names. In icon mode each page's name is a tooltip.
    fn set_compact(&self, compact: bool) {
        if self.ivars().compact.replace(compact) == compact {
            return;
        }
        self.removeAllToolTips();
        let mut tips = self.ivars().tips.borrow_mut();
        tips.clear();
        if compact {
            for (i, p) in Page::ALL.iter().enumerate() {
                let tip = ns(p.title());
                // SAFETY: an NSString owner is shown as the tooltip text; it's kept alive in `tips`.
                unsafe {
                    self.addToolTipRect_owner_userData(nsrect(8.0, NAV_TOP + i as f64 * NAV_H, SIDEBAR_COMPACT - 16.0, NAV_H - 4.0), &tip, std::ptr::null_mut());
                }
                tips.push(tip);
            }
        }
        self.setNeedsDisplay(true);
    }

    fn draw(&self) {
        let b = self.bounds();
        let compact = self.ivars().compact.get();
        fill(b, 0x111111, 1.0);
        fill(nsrect(b.size.width - 1.0, 0.0, 1.0, b.size.height), LINE, 1.0);

        // Brand: the app icon itself, so the window and the Dock always match.
        crate::logo::icon(nsrect(11.0, 40.0, 42.0, 42.0));
        if !compact {
            text("oneCursor", 56.0, 46.0, &Font { kern: 0.4, ..sans(13.0, true) }, TEXT, 1.0, 140.0);
            text(&format!("Version {}", env!("CARGO_PKG_VERSION")), 56.0, 64.0, &sans(11.0, false), MUTED, 1.0, 140.0);
        }

        let page = self.ivars().page.get();
        for (i, p) in Page::ALL.iter().enumerate() {
            let y = NAV_TOP + i as f64 * NAV_H;
            let on = *p == page;
            if on {
                fill_path(&rounded(nsrect(10.0, y, b.size.width - 20.0, NAV_H - 4.0), 6.0), 0x232323, 1.0);
                fill(nsrect(10.0, y + 6.0, 2.0, NAV_H - 16.0), AMBER, 1.0);
            }
            nav_icon(*p, 22.0, y + 8.0, if on { AMBER } else { MUTED });
            if !compact {
                text(p.title(), 47.0, y + 8.0, &sans(13.0, true), if on { TEXT } else { TEXT2 }, 1.0, 140.0);
            }
        }

        // Live meter (icon mode: Bluetooth dot and the number connected).
        let mt = self.ivars().meter.borrow();
        let hover = self.ivars().hover.get();
        if compact {
            let r = self.card_rect();
            let frame = rounded(r, 6.0);
            fill_path(&frame, 0x171717, 1.0);
            stroke_path(&frame, 0x262626, 1.0, 1.0);
            let dot = NSBezierPath::bezierPathWithOvalInRect(nsrect(r.origin.x + r.size.width / 2.0 - 3.0, r.origin.y + 9.0, 6.0, 6.0));
            fill_path(&dot, if mt.bluetooth { OK } else { 0xff6a4d }, 1.0);
            let f = mono(11.0, true);
            let cx = r.origin.x + r.size.width / 2.0;
            let n = mt.connected.to_string();
            text(&n, cx - text_w(&n, &f) / 2.0, r.origin.y + 21.0, &f, TEXT, 1.0, 40.0);
            if hover {
                let sf = sans(9.5, false);
                let mut y = r.origin.y + 44.0;
                for (k, v) in [("MB", mt.memory.trim_end_matches(" MB").to_string()), ("CPU", mt.cpu.clone())] {
                    text(&v, cx - text_w(&v, &f) / 2.0, y, &f, TEXT, 1.0, 44.0);
                    text(k, cx - text_w(k, &sf) / 2.0, y + 15.0, &sf, MUTED, 1.0, 44.0);
                    y += 36.0;
                }
            }
            return;
        }
        // State of the whole app in two lines: is it ready, and how much is here.
        let r = self.card_rect();
        let frame = rounded(r, 8.0);
        fill_path(&frame, 0x171717, 1.0);
        stroke_path(&frame, 0x262626, 1.0, 1.0);
        let x = r.origin.x + 12.0;
        let y = r.origin.y + 12.0;
        let (word, c) = if !mt.bluetooth {
            ("Bluetooth is off", 0xff6a4d)
        } else if mt.paused {
            ("Paused", MUTED)
        } else {
            ("Ready", OK)
        };
        fill_path(&NSBezierPath::bezierPathWithOvalInRect(nsrect(x, y + 4.5, 7.0, 7.0)), c, 1.0);
        text(word, x + 14.0, y, &sans(12.5, true), TEXT, 1.0, r.size.width - 40.0);
        let sub = match (mt.connected, mt.total) {
            (_, 0) => "No devices yet".to_string(),
            (c, t) => format!("{c} of {t} connected"),
        };
        text(&sub, x + 14.0, y + 19.0, &sans(11.5, false), MUTED, 1.0, r.size.width - 40.0);
        if hover {
            // Resource use, for the curious: the app sleeps until there's input to send.
            fill(nsrect(r.origin.x + 12.0, y + 44.0, r.size.width - 24.0, 1.0), LINE, 1.0);
            let right = r.origin.x + r.size.width - 12.0;
            let mut ry = y + 54.0;
            for (k, v) in [("Memory", &mt.memory), ("CPU", &mt.cpu)] {
                text(k, x + 14.0, ry, &sans(11.5, false), MUTED, 1.0, 100.0);
                let f = mono(11.0, true);
                text(v, right - text_w(v, &f), ry, &f, TEXT, 1.0, 100.0);
                ry += 19.0;
            }
        }
    }
}

fn nav_icon(p: Page, x: f64, y: f64, c: u32) {
    let r = |x0: f64, y0: f64, w: f64, h: f64, rad: f64| stroke_path(&rounded(nsrect(x + x0, y + y0, w, h), rad), c, 1.0, 1.3);
    let ln = |a: (f64, f64), b: (f64, f64)| line(x + a.0, y + a.1, x + b.0, y + b.1, c, 1.0, 1.3);
    let ring = |cx: f64, cy: f64, rad: f64| stroke_path(&NSBezierPath::bezierPathWithOvalInRect(nsrect(x + cx - rad, y + cy - rad, 2.0 * rad, 2.0 * rad)), c, 1.0, 1.3);
    match p {
        Page::Arrange => {
            r(1.5, 3.0, 8.0, 6.0, 1.2);
            r(11.0, 2.0, 3.5, 7.0, 1.0);
            r(4.0, 11.0, 6.0, 3.0, 1.0);
        }
        Page::Devices => {
            r(4.5, 1.5, 7.0, 13.0, 1.8);
            ln((7.0, 12.2), (9.0, 12.2));
        }
        Page::Feedback => {
            for (a, b) in [((8.0, 1.5), (8.0, 4.5)), ((8.0, 11.5), (8.0, 14.5)), ((1.5, 8.0), (4.5, 8.0)), ((11.5, 8.0), (14.5, 8.0))] {
                ln(a, b);
            }
            for (a, b) in [((3.4, 3.4), (5.5, 5.5)), ((10.5, 10.5), (12.6, 12.6)), ((3.4, 12.6), (5.5, 10.5)), ((10.5, 5.5), (12.6, 3.4))] {
                ln(a, b);
            }
        }
        Page::Shortcuts => {
            r(5.5, 5.5, 5.0, 5.0, 0.0);
            for (cx, cy) in [(4.0, 4.0), (12.0, 4.0), (4.0, 12.0), (12.0, 12.0)] {
                ring(cx, cy, 1.6);
            }
        }
        Page::General => {
            ring(8.0, 8.0, 2.4);
            for (a, b) in [((8.0, 1.0), (8.0, 3.5)), ((8.0, 12.5), (8.0, 15.0)), ((1.0, 8.0), (3.5, 8.0)), ((12.5, 8.0), (15.0, 8.0))] {
                ln(a, b);
            }
        }
    }
}

// ───────────── Plain panels ─────────────

pub struct PanelIvars {
    bg: u32,
    on_resize: RefCell<Option<ResizeFn>>,
}

/// `CGColorRef`, typed so objc2 can check `setBackgroundColor:`'s signature.
#[repr(C)]
struct CGColorOpaque {
    _p: [u8; 0],
}
// SAFETY: matches the Objective-C encoding of `CGColorRef` (`^{CGColor=}`).
unsafe impl objc2::RefEncode for CGColorOpaque {
    const ENCODING_REF: objc2::Encoding = objc2::Encoding::Pointer(&objc2::Encoding::Struct("CGColor", &[]));
}

define_class!(
    // SAFETY: NSView subclass overriding drawing and resizing; no Drop impl.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "OCArrangePanel"]
    #[ivars = PanelIvars]
    struct Panel;

    impl Panel {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        // A solid colour on the layer: no backing store, no drawing.
        #[unsafe(method(wantsUpdateLayer))]
        fn wants_update_layer(&self) -> bool {
            true
        }

        #[unsafe(method(updateLayer))]
        fn update_layer(&self) {
            unsafe {
                let layer: Option<Retained<AnyObject>> = msg_send![self, layer];
                if let Some(l) = layer {
                    let c = rgb(self.ivars().bg, 1.0);
                    let cg: *const CGColorOpaque = msg_send![&*c, CGColor];
                    let _: () = msg_send![&*l, setBackgroundColor: cg];
                }
            }
        }

        #[unsafe(method(setFrameSize:))]
        fn set_frame_size(&self, size: NSSize) {
            let _: () = unsafe { msg_send![super(self), setFrameSize: size] };
            if let Some(f) = self.ivars().on_resize.borrow().as_ref() {
                f(size);
            }
        }
    }
);

impl Panel {
    fn new(mtm: MainThreadMarker, bg: u32, left: bool, bottom: bool) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(PanelIvars { bg, on_resize: RefCell::new(None) });
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: nsrect(0.0, 0.0, 100.0, 100.0)] };
        this.setWantsLayer(true);
        // Hairlines are 1-pt child panels that follow the edge as the panel resizes.
        if left {
            let l = Panel::new(mtm, LINE, false, false);
            l.setFrame(nsrect(0.0, 0.0, 1.0, 100.0));
            l.setAutoresizingMask(NSAutoresizingMaskOptions::ViewHeightSizable);
            this.addSubview(&l);
        }
        if bottom {
            let l = Panel::new(mtm, LINE, false, false);
            l.setFrame(nsrect(0.0, 99.0, 100.0, 1.0));
            l.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewMinYMargin);
            this.addSubview(&l);
        }
        this
    }
}

// ───────────── Window ─────────────

pub struct DelegateIvars {
    on_close: Box<dyn Fn()>,
    on_page: Box<dyn Fn(Page)>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; no Drop impl.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[name = "OCArrangeWindowDelegate"]
    #[ivars = DelegateIvars]
    struct WinDelegate;

    unsafe impl NSObjectProtocol for WinDelegate {}

    unsafe impl NSWindowDelegate for WinDelegate {
        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, _n: &NSNotification) {
            (self.ivars().on_close)();
        }
    }

    impl WinDelegate {
        /// View menu (⌘1–⌘5) and oneCursor › Settings… (⌘,): the item's tag is the page.
        #[unsafe(method(showPage:))]
        fn show_page(&self, sender: &NSMenuItem) {
            let page = match sender.tag() {
                1 => Page::Devices,
                2 => Page::Feedback,
                3 => Page::Shortcuts,
                4 => Page::General,
                _ => Page::Arrange,
            };
            (self.ivars().on_page)(page);
        }
    }
);

const SIDEBAR: f64 = 220.0;
/// Below this window width the sidebar shows icons only and the inspector narrows,
/// so the Arrange canvas keeps room on small screens.
const COMPACT_BELOW: f64 = 1180.0;
const SIDEBAR_COMPACT: f64 = 64.0;
const INSPECTOR_COMPACT: f64 = 290.0;
/// Widest the Devices, Feedback, Shortcuts and General pages' column gets.
const PAGE_W: f64 = 860.0;
const HEADER: f64 = 74.0;
const INSPECTOR: f64 = 310.0;

pub struct ArrangeWindow {
    mtm: MainThreadMarker,
    window: Retained<NSWindow>,
    root: Retained<Panel>,
    sidebar: Retained<SidebarView>,
    canvas: Retained<CanvasView>,
    inspector: Retained<Panel>,
    inspector_sheet: Retained<SheetView>,
    page_view: Retained<NSScrollView>,
    page_sheet: Retained<SheetView>,
    header_action: Retained<SheetView>,
    /// Width of the header's control row, for right-aligning it.
    header_w: Rc<Cell<f64>>,
    title: Retained<NSTextField>,
    subtitle: Retained<NSTextField>,
    _delegate: Retained<WinDelegate>,
    placed: Cell<bool>,
}

impl ArrangeWindow {
    pub fn new(mtm: MainThreadMarker, on_event: impl Fn(Event) + 'static) -> Self {
        let emit: Emit = Rc::new(on_event);
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                nsrect(0.0, 0.0, 1180.0, 800.0),
                NSWindowStyleMask::Titled
                    | NSWindowStyleMask::Closable
                    | NSWindowStyleMask::Miniaturizable
                    | NSWindowStyleMask::Resizable
                    | NSWindowStyleMask::FullSizeContentView,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(&ns("oneCursor"));
        window.setTitlebarAppearsTransparent(true);
        window.setTitleVisibility(NSWindowTitleVisibility::Hidden);
        window.setMinSize(NSSize::new(960.0, 620.0));
        // sRGB, 8 bits per channel: on XDR displays AppKit otherwise backs every view
        // with 16-bit float pixels — twice the memory, no visible gain in this design.
        window.setColorSpace(Some(&objc2_app_kit::NSColorSpace::sRGBColorSpace()));
        // Open on whichever desktop (Space) the user is looking at.
        window.setCollectionBehavior(NSWindowCollectionBehavior::MoveToActiveSpace);
        window.setBackgroundColor(Some(&rgb(0x151515, 1.0)));
        if let Some(dark) = NSAppearance::appearanceNamed(unsafe { NSAppearanceNameDarkAqua }) {
            window.setAppearance(Some(&dark));
        }

        let root = Panel::new(mtm, 0x151515, false, false);
        let sidebar = SidebarView::new(mtm);
        let header = Panel::new(mtm, 0x151515, false, true);
        let canvas = CanvasView::new(mtm);
        let inspector = Panel::new(mtm, 0x151515, true, false);
        *sidebar.ivars().emit.borrow_mut() = Some(emit.clone());
        *canvas.ivars().emit.borrow_mut() = Some(emit.clone());

        let form = |emit: Emit| move |t: u32, v: f64| emit(Event::Form(t, v));
        let (insp_scroll, inspector_sheet) = SheetView::new(mtm, (20.0, 20.0), 270.0, form(emit.clone()));
        let (page_view, page_sheet) = SheetView::new(mtm, (30.0, 26.0), PAGE_W, form(emit.clone()));
        for sheet in [&inspector_sheet, &page_sheet] {
            let e = emit.clone();
            sheet.on_text(move |t, s| e(Event::Text(t, s)));
        }
        let (_, header_action) = SheetView::new(mtm, (0.0, 0.0), 400.0, form(emit.clone()));
        header_action.removeFromSuperview();
        let header_w = Rc::new(Cell::new(0.0));
        inspector.addSubview(&insp_scroll);

        let title = NSTextField::labelWithString(&ns("Arrange"), mtm);
        title.setFont(Some(&NSFont::systemFontOfSize_weight(17.0, unsafe { objc2_app_kit::NSFontWeightSemibold })));
        title.setTextColor(Some(&rgb(TEXT, 1.0)));
        let subtitle = NSTextField::labelWithString(&ns(""), mtm);
        subtitle.setFont(Some(&NSFont::systemFontOfSize(12.5)));
        subtitle.setTextColor(Some(&rgb(MUTED, 1.0)));
        header.addSubview(&title);
        header.addSubview(&subtitle);
        header.addSubview(&header_action);

        for v in [&*sidebar as &NSView, &header, &canvas, &inspector, &page_view] {
            root.addSubview(v);
        }
        {
            let (sb, hd, cv, insp, isc, isv, pv, psv) = (
                sidebar.clone(),
                header.clone(),
                canvas.clone(),
                inspector.clone(),
                insp_scroll.clone(),
                inspector_sheet.clone(),
                page_view.clone(),
                page_sheet.clone(),
            );
            let (tt, st, ha, hw) = (title.clone(), subtitle.clone(), header_action.clone(), header_w.clone());
            *root.ivars().on_resize.borrow_mut() = Some(Box::new(move |s: NSSize| {
                let (w, h) = (s.width, s.height);
                let compact = w < COMPACT_BELOW;
                let (side, insp_w) = if compact { (SIDEBAR_COMPACT, INSPECTOR_COMPACT) } else { (SIDEBAR, INSPECTOR) };
                let main_w = w - side;
                sb.set_compact(compact);
                sb.setFrame(nsrect(0.0, 0.0, side, h));
                hd.setFrame(nsrect(side, 0.0, main_w, HEADER));
                let bw = hw.get();
                ha.setFrame(nsrect(main_w - 28.0 - bw, 10.0, bw, 44.0));
                // On the pages the column is centred when there's room; the title lines up with it.
                let tx = if ha.isHidden() { 30.0 + ((main_w - 60.0 - PAGE_W) / 2.0).max(0.0) } else { 30.0 };
                let tw = main_w - tx - 30.0 - if ha.isHidden() { 0.0 } else { bw + 20.0 };
                tt.setFrame(nsrect(tx, 18.0, tw, 22.0));
                st.setFrame(nsrect(tx, 42.0, tw, 18.0));
                // Hidden views shrink to a point, so their drawing buffers are released.
                let tiny = nsrect(side, HEADER, 1.0, 1.0);
                if cv.isHidden() {
                    cv.setFrame(tiny);
                    insp.setFrame(tiny);
                    isc.setFrame(nsrect(0.0, 0.0, 1.0, 1.0));
                } else {
                    cv.setFrame(nsrect(side, HEADER, main_w - insp_w, h - HEADER));
                    insp.setFrame(nsrect(w - insp_w, HEADER, insp_w, h - HEADER));
                    isc.setFrame(nsrect(1.0, 0.0, insp_w - 1.0, h - HEADER));
                }
                isv.relayout();
                pv.setFrame(if pv.isHidden() { tiny } else { nsrect(side, HEADER, main_w, h - HEADER) });
                psv.relayout();
            }));
        }
        window.setContentView(Some(&root));

        let e3 = emit.clone();
        let on_close = Box::new(move || {
            // Back to a menu-bar app: no Dock icon, no ⌘-Tab entry.
            NSApplication::sharedApplication(mtm).setActivationPolicy(NSApplicationActivationPolicy::Accessory);
            e3(Event::Closed);
        });
        let e4 = emit.clone();
        let on_page = Box::new(move |p: Page| e4(Event::Page(p)));
        let delegate = WinDelegate::alloc(mtm).set_ivars(DelegateIvars { on_close, on_page });
        let delegate: Retained<WinDelegate> = unsafe { msg_send![super(delegate), init] };
        window.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));

        Self {
            mtm,
            window,
            root,
            sidebar,
            canvas,
            inspector,
            inspector_sheet,
            page_view,
            page_sheet,
            header_action,
            header_w,
            title,
            subtitle,
            _delegate: delegate,
            placed: Cell::new(false),
        }
    }

    pub fn is_visible(&self) -> bool {
        self.window.isVisible()
    }

    #[doc(hidden)]
    pub fn debug_state(&self) -> String {
        let f = self.window.frame();
        format!(
            "frame {:.0},{:.0} {:.0}x{:.0}, visible {}, on active space {}, number {}, occlusion-visible {}, alpha {}, level {}",
            f.origin.x,
            f.origin.y,
            f.size.width,
            f.size.height,
            self.window.isVisible(),
            self.window.isOnActiveSpace(),
            self.window.windowNumber(),
            self.window.occlusionState().contains(objc2_app_kit::NSWindowOcclusionState::Visible),
            self.window.alphaValue(),
            self.window.level()
        )
    }

    /// Development aid: make the window fill the screen.
    #[doc(hidden)]
    pub fn debug_maximise(&self) {
        if let Some(scr) = self.window.screen() {
            self.window.setFrame_display(scr.visibleFrame(), true);
        }
    }

    /// Development aid: one frame of the mouse moving over the canvas (step `i`).
    #[doc(hidden)]
    pub fn debug_hover(&self, i: usize) {
        self.canvas.ivars().st.borrow_mut().hover = Some(((i % 60) as f64 * 30.0, 300.0 + (i % 7) as f64 * 20.0));
        self.canvas.touch_strips();
    }

    /// Development aid: one frame of dragging device `id` around (step `i`); `None` ends it.
    #[doc(hidden)]
    pub fn debug_drag(&self, id: u32, i: Option<usize>) {
        let stage = self.canvas.stage();
        let Some(i) = i else {
            {
                let mut st = self.canvas.ivars().st.borrow_mut();
                st.drag = None;
                st.frozen = None;
            }
            self.canvas.sync_ghost(false);
            self.canvas.touch_all();
            return;
        };
        let a = i as f64 * 0.05;
        let mouse = (900.0 + 1400.0 * a.cos(), 600.0 + 900.0 * a.sin());
        let started = {
            let mut st = self.canvas.ivars().st.borrow_mut();
            let xf = st.xf(stage);
            let Some(r) = st.placed().get(&id).map(|p| p.rect) else {
                return;
            };
            let start = st.drag.is_none();
            if start {
                st.frozen = Some(xf);
                st.drag = Some(Drag::new(&st.tiles, id, (r.w / 2.0, r.h / 2.0), (r.w, r.h), mouse, NSPoint::new(0.0, 0.0)));
            }
            start
        };
        self.canvas.drag_update(mouse, started);
    }

    /// Development aid: is the dragged copy showing?
    #[doc(hidden)]
    /// Show the sidebar's status card as it looks under the pointer (snapshots).
    pub fn debug_sidebar_hover(&self, on: bool) {
        self.sidebar.set_hover(on);
    }

    pub fn debug_ghost_visible(&self) -> bool {
        self.canvas.ivars().ghost.borrow().as_ref().is_some_and(|g| !g.isHidden())
    }

    /// Development aid: the centre of device `id` on the canvas, in world points.
    #[doc(hidden)]
    pub fn debug_tile_centre(&self, id: u32) -> Option<(f64, f64)> {
        let st = self.canvas.ivars().st.borrow();
        st.placed().get(&id).map(|p| (p.rect.x + p.rect.w / 2.0, p.rect.y + p.rect.h / 2.0))
    }

    /// Development aid: a real mouse event (0 down, 1 dragged, 2 up) at world point `w`,
    /// delivered through the canvas's own handlers.
    #[doc(hidden)]
    pub fn debug_mouse(&self, kind: u8, w: (f64, f64)) {
        use objc2_app_kit::{NSEventModifierFlags, NSEventType};
        let stage = self.canvas.stage();
        let xf = self.canvas.ivars().st.borrow().xf(stage);
        let (vx, vy) = xf.pt(w.0, w.1);
        let at = self.canvas.convertPoint_toView(NSPoint::new(vx, vy), None);
        let ty = match kind {
            0 => NSEventType::LeftMouseDown,
            1 => NSEventType::LeftMouseDragged,
            _ => NSEventType::LeftMouseUp,
        };
        let ev = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
            ty,
            at,
            NSEventModifierFlags::empty(),
            0.0,
            self.window.windowNumber(),
            None,
            0,
            1,
            1.0,
        );
        let Some(ev) = ev else { return };
        unsafe {
            match kind {
                0 => {
                    let _: () = msg_send![&*self.canvas, mouseDown: &*ev];
                }
                1 => {
                    let _: () = msg_send![&*self.canvas, mouseDragged: &*ev];
                }
                _ => {
                    let _: () = msg_send![&*self.canvas, mouseUp: &*ev];
                }
            }
        }
    }

    /// What the red close button does (for tests): returns whether the window closed.
    #[doc(hidden)]
    pub fn debug_perform_close(&self) -> String {
        use objc2_app_kit::NSWindowButton;
        let button = self.window.standardWindowButton(NSWindowButton::CloseButton);
        let has = button.as_ref().is_some_and(|b| b.isEnabled());
        let key = self.window.isKeyWindow();
        let active = NSApplication::sharedApplication(self.mtm).isActive();
        let closable = self.window.styleMask().contains(NSWindowStyleMask::Closable);
        let delegate_ok = self.window.delegate().is_some();
        let modal = NSApplication::sharedApplication(self.mtm).modalWindow().is_some();
        let (target, action): (Option<Retained<AnyObject>>, Option<objc2::runtime::Sel>) = match &button {
            Some(b) => unsafe { (msg_send![&**b, target], msg_send![&**b, action]) },
            None => (None, None),
        };
        let target_is_window = target.as_ref().is_some_and(|t| std::ptr::eq(&**t as *const AnyObject, &*self.window as *const NSWindow as *const AnyObject));
        if let Some(b) = &button {
            unsafe { b.performClick(None) };
        }
        let after_click = self.window.isVisible();
        self.window.performClose(None);
        format!(
            "button {has}, closable {closable}, delegate {delegate_ok}, modal {modal}, key {key}, active {active}, target is window {target_is_window}, action {action:?}, visible after click {after_click}, after performClose {}",
            self.window.isVisible()
        )
    }

    /// Show the window and bring oneCursor forward (with a Dock icon while open).
    #[allow(deprecated)]
    pub fn show(&self) {
        let app = NSApplication::sharedApplication(self.mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
        install_main_menu(self.mtm);
        if !self.placed.replace(true) {
            self.window.center();
            self.window.setFrameAutosaveName(&ns("oneCursorMain"));
        }
        app.activateIgnoringOtherApps(true);
        self.window.makeKeyAndOrderFront(None);
    }

    /// Development aid: render the window's content to a PNG (no screen-recording
    /// permission needed). With `drag`, first shows device `id` being dragged so
    /// its centre sits at world point (x, y).
    #[doc(hidden)]
    pub fn debug_snapshot(&self, path: &str, drag: Option<(u32, f64, f64)>) -> bool {
        self.inspector_sheet.sync_now();
        self.page_sheet.sync_now();
        if let Some((id, x, y)) = drag {
            let stage = self.canvas.stage();
            {
                let mut st = self.canvas.ivars().st.borrow_mut();
                let xf = st.xf(stage);
                let Some(r) = st.placed().get(&id).map(|p| p.rect) else {
                    return false;
                };
                st.frozen = Some(xf);
                st.drag = Some(Drag::new(&st.tiles, id, (r.w / 2.0, r.h / 2.0), (r.w, r.h), (x, y), NSPoint::new(0.0, 0.0)));
            }
            self.canvas.drag_update((x, y), true);
        }
        let Some(view) = self.window.contentView() else {
            return false;
        };
        let b = view.bounds();
        let ok = objc2::rc::autoreleasepool(|_| match view.bitmapImageRepForCachingDisplayInRect(b) {
            Some(rep) => {
                view.cacheDisplayInRect_toBitmapImageRep(b, &rep);
                let data = unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new()) };
                data.is_some_and(|d| std::fs::write(path, d.to_vec()).is_ok())
            }
            None => false,
        });
        if drag.is_some() {
            {
                let mut st = self.canvas.ivars().st.borrow_mut();
                st.drag = None;
                st.frozen = None;
            }
            self.canvas.sync_ghost(false);
            self.canvas.touch_all();
        }
        ok
    }

    /// Development aid: type `s` into whatever has the keyboard focus, through the
    /// window's field editor (as real typing does).
    pub fn debug_type(&self, s: &str) {
        if let Some(r) = self.window.firstResponder() {
            // SAFETY: the first responder of a focused text field is its field editor
            // (an NSTextView), which implements insertText:.
            let _: () = unsafe { msg_send![&*r, insertText: &*ns(s)] };
        }
    }

    /// Development aid: set the window's content size (for screenshots at a given size).
    pub fn debug_resize(&self, w: f64, h: f64) {
        self.window.setContentSize(NSSize::new(w, h));
    }

    /// Put the keyboard focus in the inspector's text field with `tag`.
    pub fn focus_input(&self, tag: u32) -> bool {
        self.inspector_sheet.focus_input(tag)
    }

    /// Redraw everything from `m`.
    pub fn update(&self, m: Model) {
        self.sidebar.ivars().page.set(m.page);
        self.update_meter(m.meter);
        self.title.setStringValue(&ns(m.page.title()));
        self.subtitle.setStringValue(&ns(m.page.subtitle()));

        let arrange = m.page == Page::Arrange;
        if arrange {
            self.header_w.set(crate::sheet::row_width(&m.header) + 2.0);
            self.header_action.set(vec![Block::Buttons(m.header)]);
        }
        self.canvas.setHidden(!arrange);
        self.inspector.setHidden(!arrange);
        self.header_action.setHidden(!arrange);
        self.page_view.setHidden(arrange);
        if arrange {
            self.inspector_sheet.set(m.inspector);
            self.page_sheet.set(Vec::new());
        } else {
            self.inspector_sheet.set(Vec::new());
            self.page_sheet.set(m.page_blocks);
        }
        // Re-lay the window so hidden views give up their buffers.
        let size = self.root.bounds().size;
        if let Some(f) = self.root.ivars().on_resize.borrow().as_ref() {
            f(size);
        }
        if arrange {
            self.canvas.set(screens(self.mtm), m.tiles, m.selected, m.hidden, m.animate);
        }
    }

    /// Refresh just the sidebar's live readout (cheap; called every couple of seconds).
    pub fn update_meter(&self, meter: Meter) {
        *self.sidebar.ivars().meter.borrow_mut() = meter;
        self.sidebar.setNeedsDisplay(true);
    }
}

impl Drop for ArrangeWindow {
    fn drop(&mut self) {
        self.window.setDelegate(None);
    }
}

/// The menu bar shown while the window is open: About, Hide, Quit, Close.
fn install_main_menu(mtm: MainThreadMarker) {
    thread_local! { static DONE: Cell<bool> = const { Cell::new(false) }; }
    if DONE.with(|d| d.replace(true)) {
        return;
    }
    let item = |title: &str, action: Option<objc2::runtime::Sel>, key: &str| unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(NSMenuItem::alloc(mtm), &ns(title), action, &ns(key))
    };
    let bar = NSMenu::new(mtm);
    let app_item = item("oneCursor", None, "");
    let app_menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &ns("oneCursor"));
    let page_item = |title: &str, tag: isize, key: &str| {
        let it = item(title, Some(sel!(showPage:)), key);
        it.setTag(tag);
        it
    };
    app_menu.addItem(&item("About oneCursor", Some(sel!(orderFrontStandardAboutPanel:)), ""));
    app_menu.addItem(&NSMenuItem::separatorItem(mtm));
    app_menu.addItem(&page_item("Settings…", 4, ","));
    app_menu.addItem(&NSMenuItem::separatorItem(mtm));
    app_menu.addItem(&item("Hide oneCursor", Some(sel!(hide:)), "h"));
    app_menu.addItem(&NSMenuItem::separatorItem(mtm));
    app_menu.addItem(&item("Quit oneCursor", Some(sel!(terminate:)), "q"));
    app_item.setSubmenu(Some(&app_menu));
    bar.addItem(&app_item);
    let view_item = item("View", None, "");
    let view_menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &ns("View"));
    for (i, title) in ["Arrange", "Devices", "Feedback", "Shortcuts", "General"].iter().enumerate() {
        view_menu.addItem(&page_item(title, i as isize, &(i + 1).to_string()));
    }
    view_item.setSubmenu(Some(&view_menu));
    bar.addItem(&view_item);
    let win_item = item("Window", None, "");
    let win_menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &ns("Window"));
    win_menu.addItem(&item("Close", Some(sel!(performClose:)), "w"));
    win_menu.addItem(&item("Minimize", Some(sel!(performMiniaturize:)), "m"));
    win_menu.addItem(&item("Zoom", Some(sel!(performZoom:)), ""));
    win_item.setSubmenu(Some(&win_menu));
    bar.addItem(&win_item);
    NSApplication::sharedApplication(mtm).setMainMenu(Some(&bar));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(id: u32, edge: Side, span: (f64, f64), parent: Option<u32>) -> Tile {
        Tile {
            id,
            name: format!("D{id}"),
            kind: "iPhone".into(),
            shape: Shape::Phone,
            symbol: None,
            landscape: false,
            edge,
            span,
            parent,
            chainable: true,
            connected: true,
            active: false,
        }
    }

    const DESK: Rect = Rect { x: 0.0, y: 0.0, w: 1728.0, h: 1117.0 };

    #[test]
    fn halves_sit_side_by_side_and_chains_follow_their_parent() {
        let tiles = [t(1, Side::Right, (0.0, 0.5), None), t(2, Side::Right, (0.5, 1.0), None), t(3, Side::Bottom, (0.0, 1.0), Some(1))];
        let p = layout(DESK, &tiles, None, 60.0);
        let (a, b, c) = (p[&1].rect, p[&2].rect, p[&3].rect);
        assert!(a.x > DESK.w && b.x > DESK.w);
        assert!(a.y + a.h <= b.y, "top half above bottom half");
        assert!(a.h <= 0.5 * DESK.h, "scaled to its half");
        assert!(c.y > a.y + a.h, "chained device below its parent");
        assert_eq!(p[&1].portal, [(DESK.w, 0.0), (DESK.w, DESK.h / 2.0)]);
    }

    #[test]
    fn a_dragged_device_brings_its_chain_along() {
        let tiles = [t(1, Side::Right, (0.0, 1.0), None), t(2, Side::Bottom, (0.0, 1.0), Some(1))];
        let ghost = Rect::new(-900.0, 100.0, 402.0, 874.0);
        let p = layout(DESK, &tiles, Some((1, ghost)), 60.0);
        assert_eq!(p[&1].rect, ghost);
        assert!(p[&2].rect.x < 0.0, "the chained device follows its parent");
    }

    #[test]
    fn snapping_picks_the_nearest_edge_and_splits_an_occupied_one() {
        let tiles = [t(1, Side::Right, (0.0, 1.0), None), t(2, Side::Left, (0.0, 1.0), None)];
        let placed = layout(DESK, &tiles, None, 60.0);
        // Above the desktop: the top edge, whole.
        let c = snap(DESK, &tiles, &placed, 2, (DESK.w / 2.0, -500.0), 1.0, 60.0).unwrap();
        assert_eq!((c.parent, c.side, c.span), (None, Side::Top, (0.0, 1.0)));
        // Low on the right, near the Mac's edge: the right edge is taken, so its bottom half.
        let r1 = placed[&1].rect;
        let c = snap(DESK, &tiles, &placed, 2, (r1.x + r1.w / 2.0, DESK.h * 0.85), 1.0, 60.0).unwrap();
        assert!(c.parent == Some(1) || (c.parent, c.side, c.span) == (None, Side::Right, (0.5, 1.0)));
    }

    #[test]
    fn never_offers_the_side_facing_back_or_a_loop() {
        let tiles = [t(1, Side::Right, (0.0, 1.0), None), t(2, Side::Right, (0.0, 1.0), Some(1))];
        let placed = layout(DESK, &tiles, None, 60.0);
        let (r1, r2) = (placed[&1].rect, placed[&2].rect);
        // Device 1 dragged beyond its own chained device: it can't sit beside it.
        let c = snap(DESK, &tiles, &placed, 1, (r2.x + r2.w + 300.0, r1.y + r1.h / 2.0), 1.0, 60.0).unwrap();
        assert!(c.parent != Some(2) && c.parent != Some(1));
        // Device 2 dropped between the Mac and device 1: device 1's left side is not offered.
        let c = snap(DESK, &tiles, &placed, 2, (r1.x - 10.0, r1.y + r1.h / 2.0), 1.0, 60.0).unwrap();
        assert!(!(c.parent == Some(1) && c.side == Side::Left));
    }

    /// Mouse moves of `step` points along x, flipping direction every `every` moves.
    fn wiggle(sh: &mut Shake, t0: f64, dt: f64, step: f64, every: usize, n: usize) -> Vec<f64> {
        let mut fired = vec![];
        for i in 0..n {
            let dir = if (i / every).is_multiple_of(2) { 1.0 } else { -1.0 };
            let t = t0 + i as f64 * dt;
            if sh.feed(t, (dir * step, 0.0)) {
                fired.push(t);
            }
        }
        fired
    }

    #[test]
    fn quick_back_and_forth_is_a_shake() {
        let mut sh = Shake::default();
        // 10 pt per 16 ms frame, reversing every 3 frames: a brisk shake.
        let fired = wiggle(&mut sh, 0.0, 0.016, 10.0, 3, 20);
        assert_eq!(fired.len(), 1, "one toggle per shake: {fired:?}");
        assert!(fired[0] < 0.25);
    }

    #[test]
    fn slow_repositioning_is_not_a_shake() {
        let mut sh = Shake::default();
        // Reversing every 30 frames at 16 ms: about one reversal every half second.
        assert!(wiggle(&mut sh, 0.0, 0.016, 10.0, 30, 200).is_empty());
        // Tiny jitter (2 pt) never adds up to a reversal.
        let mut sh = Shake::default();
        assert!(wiggle(&mut sh, 0.0, 0.016, 2.0, 1, 200).is_empty());
    }

    #[test]
    fn a_long_shake_toggles_again_only_after_the_cooldown() {
        let mut sh = Shake::default();
        let fired = wiggle(&mut sh, 0.0, 0.016, 10.0, 3, 120);
        assert!(fired.len() >= 2);
        assert!(fired.windows(2).all(|w| w[1] - w[0] >= Shake::COOLDOWN));
    }

    #[test]
    fn monogram_initials_read_like_the_name() {
        assert_eq!(initials("Work laptop"), "WL");
        assert_eq!(initials("iPhone"), "iP");
        assert_eq!(initials("Kids' iPad"), "KI");
        assert_eq!(initials("  "), "?");
    }

    #[test]
    fn shake_switches_whole_and_half() {
        assert_eq!(shaken(1.0), 0.5);
        assert_eq!(shaken(0.5), 1.0);
        assert_eq!(shaken(1.0 / 3.0), 1.0);
    }
}
