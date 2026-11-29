//! The "sheet": one custom-drawn view that renders a page of the oneCursor window
//! from data — headings, notes, stat cards, grouped rows with switches, pop-up
//! selectors, segmented controls, swatches, sliders, key chips, steps and cards —
//! in the Instrument design (design/instrument.html).
//!
//! One view per page means one drawing buffer, instead of a stack of native
//! controls each with its own layers; that keeps the window light.
//!
//! Every interactive element reports `(tag, value)`: switch → new state (1/0),
//! button → 0, select / segment / swatch / card / slider → chosen index.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadOnly};
use objc2_app_kit::{NSBezierPath, NSEvent, NSMenu, NSMenuItem, NSScrollView, NSView};
use objc2_foundation::{MainThreadMarker, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize};

use crate::paint::*;

// ───────────── Model ─────────────

pub enum Block {
    /// A name with a line under it (inspector header). `dot`: device colour.
    Title { text: String, sub: String, dot: Option<u32> },
    Heading(String),
    Note(String),
    /// Big monospaced figures with a label under each.
    Stats(Vec<(String, String)>),
    Group(Vec<Field>),
    /// Numbered steps side by side: (title, text).
    Steps(Vec<(String, String)>),
    /// Selectable preview cards for the crossing animations: (name, text).
    Cards { items: Vec<(String, String)>, selected: usize, tag: u32, color: u32 },
    Buttons(Vec<Ctl>),
}

pub struct Field {
    pub label: String,
    pub sub: Option<String>,
    /// A small colour square before the label (a device's colour).
    pub dot: Option<u32>,
    pub trailing: Vec<Ctl>,
}

impl Field {
    pub fn new(label: impl Into<String>, trailing: Vec<Ctl>) -> Self {
        Field { label: label.into(), sub: None, dot: None, trailing }
    }
    pub fn note(mut self, s: impl Into<String>) -> Self {
        self.sub = Some(s.into());
        self
    }
    pub fn dot(mut self, c: u32) -> Self {
        self.dot = Some(c);
        self
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Look {
    Normal,
    Primary,
    Ghost,
    Danger,
}

pub enum Ctl {
    /// `locked`: shown but not changeable (always on).
    Switch { on: bool, tag: u32, locked: bool },
    Status { text: String, ok: bool },
    Button { title: String, tag: u32, look: Look },
    Keys(Vec<String>),
    Select { items: Vec<String>, selected: usize, tag: u32 },
    Seg { items: Vec<String>, selected: usize, tag: u32 },
    Swatches { colors: Vec<u32>, selected: usize, tag: u32 },
    Slider { steps: usize, value: usize, label: String, tag: u32 },
    Text(String),
}

// ───────────── Metrics ─────────────

const GAP: f64 = 12.0;
const PANEL: u32 = 0x1a1a1a;
const PANEL_LINE: u32 = 0x262626;
const CTL: u32 = 0x212121;
const CTL_LINE: u32 = 0x343434;
const LABEL: u32 = 0x8c8c8c;
const BAD: u32 = 0xff6a4d;

fn wrap(s: &str, f: &Font, w: f64) -> Vec<String> {
    let mut lines = Vec::new();
    for para in s.split('\n') {
        let mut cur = String::new();
        for word in para.split(' ') {
            let cand = if cur.is_empty() { word.to_string() } else { format!("{cur} {word}") };
            if text_w(&cand, f) > w && !cur.is_empty() {
                lines.push(std::mem::replace(&mut cur, word.to_string()));
            } else {
                cur = cand;
            }
        }
        lines.push(cur);
    }
    lines
}

fn ctl_w(c: &Ctl) -> f64 {
    match c {
        Ctl::Switch { .. } => 38.0,
        Ctl::Status { text, .. } => text_w(text, &sans(12.0, true)),
        Ctl::Button { title, .. } => text_w(title, &sans(12.5, true)) + 24.0,
        Ctl::Keys(keys) => keys.iter().map(|k| key_w(k) + 4.0).sum::<f64>() - 4.0,
        Ctl::Select { items, .. } => (items.iter().map(|i| text_w(i, &sans(12.0, false))).fold(0.0, f64::max) + 38.0).min(190.0),
        Ctl::Seg { items, .. } => items.iter().map(|i| text_w(i, &sans(12.0, false)) + 20.0).sum::<f64>() + 4.0,
        Ctl::Swatches { colors, .. } => colors.len() as f64 * 32.0 - 10.0,
        Ctl::Slider { .. } => 116.0 + 8.0 + 36.0,
        Ctl::Text(t) => text_w(t, &sans(12.0, false)),
    }
}

fn key_w(k: &str) -> f64 {
    (text_w(k, &mono(11.0, true)) + 12.0).max(22.0)
}

// ───────────── Hits ─────────────

enum HitKind {
    Value(f64),
    Select { items: Vec<String>, selected: usize },
    Slider { track: NSRect, steps: usize },
}

struct Hit {
    r: NSRect,
    tag: u32,
    kind: HitKind,
}

// ───────────── View ─────────────

type SendFn = Rc<dyn Fn(u32, f64)>;

pub struct SheetIvars {
    blocks: RefCell<Vec<Block>>,
    hits: RefCell<Vec<Hit>>,
    emit: RefCell<Option<SendFn>>,
    /// Left/top padding and the widest the content may get.
    pad: (f64, f64),
    max_w: f64,
    /// Index of the hit being pressed (buttons show it), and of a slider being dragged.
    press: Cell<Option<usize>>,
    slider: Cell<Option<(usize, usize)>>,
}

define_class!(
    // SAFETY: NSView subclass overriding drawing and mouse handling; no Drop impl.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "OCSheetView"]
    #[ivars = SheetIvars]
    pub struct SheetView;

    impl SheetView {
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
            let w = self.bounds().size.width;
            fill(self.bounds(), 0x151515, 1.0);
            let hits = self.lay(w, true);
            *self.ivars().hits.borrow_mut() = hits;
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, e: &NSEvent) {
            let p = self.convertPoint_fromView(e.locationInWindow(), None);
            let found = self.ivars().hits.borrow().iter().position(|h| inside(h.r, p));
            let Some(i) = found else { return };
            let (tag, select, slider) = {
                let hits = self.ivars().hits.borrow();
                let h = &hits[i];
                match &h.kind {
                    HitKind::Select { items, selected } => (h.tag, Some((items.clone(), *selected, h.r)), None),
                    HitKind::Slider { track, steps } => (h.tag, None, Some((*track, *steps))),
                    HitKind::Value(_) => (h.tag, None, None),
                }
            };
            if let Some((items, selected, r)) = select {
                if let Some(v) = pick(self, &items, selected, r) {
                    self.send(tag, v as f64);
                }
                return;
            }
            if let Some((track, steps)) = slider {
                let v = slider_value(track, steps, p.x);
                self.ivars().slider.set(Some((i, v)));
                self.send(tag, v as f64);
                return;
            }
            self.ivars().press.set(Some(i));
            self.setNeedsDisplay(true);
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, e: &NSEvent) {
            let Some((i, last)) = self.ivars().slider.get() else { return };
            let p = self.convertPoint_fromView(e.locationInWindow(), None);
            let (tag, v) = {
                let hits = self.ivars().hits.borrow();
                let Some(h) = hits.get(i) else { return };
                let HitKind::Slider { track, steps } = h.kind else { return };
                (h.tag, slider_value(track, steps, p.x))
            };
            if v != last {
                self.ivars().slider.set(Some((i, v)));
                self.send(tag, v as f64);
            }
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, e: &NSEvent) {
            self.ivars().slider.set(None);
            let Some(i) = self.ivars().press.take() else { return };
            self.setNeedsDisplay(true);
            let p = self.convertPoint_fromView(e.locationInWindow(), None);
            let fire = {
                let hits = self.ivars().hits.borrow();
                hits.get(i).filter(|h| inside(h.r, p)).and_then(|h| match h.kind {
                    HitKind::Value(v) => Some((h.tag, v)),
                    _ => None,
                })
            };
            if let Some((tag, v)) = fire {
                self.send(tag, v);
            }
        }
    }
);

fn inside(r: NSRect, p: NSPoint) -> bool {
    p.x >= r.origin.x && p.x <= r.origin.x + r.size.width && p.y >= r.origin.y && p.y <= r.origin.y + r.size.height
}

fn slider_value(track: NSRect, steps: usize, x: f64) -> usize {
    let f = ((x - track.origin.x) / track.size.width).clamp(0.0, 1.0);
    (f * (steps.max(2) - 1) as f64).round() as usize
}

impl SheetView {
    /// A sheet inside a scroll view (the scroll view is what you add to the window).
    pub fn new(mtm: MainThreadMarker, pad: (f64, f64), max_w: f64, emit: impl Fn(u32, f64) + 'static) -> (Retained<NSScrollView>, Retained<SheetView>) {
        let this = Self::alloc(mtm).set_ivars(SheetIvars {
            blocks: RefCell::new(Vec::new()),
            hits: RefCell::new(Vec::new()),
            emit: RefCell::new(Some(Rc::new(emit))),
            pad,
            max_w,
            press: Cell::new(None),
            slider: Cell::new(None),
        });
        let sheet: Retained<SheetView> = unsafe { msg_send![super(this), initWithFrame: nsrect(0.0, 0.0, 300.0, 300.0)] };
        let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), nsrect(0.0, 0.0, 300.0, 300.0));
        scroll.setHasVerticalScroller(true);
        scroll.setAutohidesScrollers(true);
        scroll.setDrawsBackground(false);
        scroll.setDocumentView(Some(&sheet));
        (scroll, sheet)
    }

    fn send(&self, tag: u32, v: f64) {
        let f = self.ivars().emit.borrow().clone();
        if let Some(f) = f {
            f(tag, v);
        }
    }

    /// Show `blocks`, laid out to the scroll view's width.
    pub fn set(&self, blocks: Vec<Block>) {
        *self.ivars().blocks.borrow_mut() = blocks;
        self.relayout();
    }

    /// Re-fit to the enclosing scroll view (after it resized).
    pub fn relayout(&self) {
        let (w, min_h) = match self.enclosingScrollView() {
            Some(sv) => {
                let s = sv.contentSize();
                (s.width, s.height)
            }
            None => (self.bounds().size.width, 0.0),
        };
        let h = self.content_height(w);
        self.setFrameSize(NSSize::new(w, h.max(min_h)));
        self.setNeedsDisplay(true);
    }

    fn content_height(&self, w: f64) -> f64 {
        let blocks = self.ivars().blocks.borrow();
        let (px, py) = self.ivars().pad;
        let cw = (w - 2.0 * px).min(self.ivars().max_w);
        let mut y = py;
        for (i, b) in blocks.iter().enumerate() {
            y += block_h(b, cw, i == 0);
        }
        y + py
    }

    /// Lay out (and with `draw`, paint) every block; returns the click targets.
    fn lay(&self, w: f64, draw: bool) -> Vec<Hit> {
        let blocks = self.ivars().blocks.borrow();
        let (px, py) = self.ivars().pad;
        let cw = (w - 2.0 * px).min(self.ivars().max_w);
        let press = self.ivars().press.get();
        let mut hits = Vec::new();
        let mut y = py;
        for (i, b) in blocks.iter().enumerate() {
            let h = block_h(b, cw, i == 0);
            if draw {
                paint_block(b, px, y, cw, i == 0, &mut hits, press);
            }
            y += h;
        }
        hits
    }
}

fn block_h(b: &Block, w: f64, first: bool) -> f64 {
    match b {
        Block::Title { .. } => 50.0,
        Block::Heading(_) => (if first { 0.0 } else { 22.0 }) + 24.0,
        Block::Note(t) => 6.0 + wrap(t, &sans(12.0, false), w).len() as f64 * 17.0 + 4.0,
        Block::Stats(items) => {
            let rows = items.len().div_ceil(stat_cols(items.len(), w));
            rows as f64 * (74.0 + GAP) - GAP
        }
        Block::Group(fields) => fields.iter().map(field_h).sum::<f64>(),
        Block::Steps(items) => {
            let cols = items.len().clamp(1, 3);
            let cw = (w - GAP * (cols - 1) as f64) / cols as f64;
            let body = items.iter().map(|(_, t)| wrap(t, &sans(12.0, false), cw - 28.0).len()).max().unwrap_or(1);
            64.0 + body as f64 * 17.0
        }
        Block::Cards { items, .. } => {
            let cols = card_cols(w, items.len());
            items.len().div_ceil(cols) as f64 * (172.0 + GAP) - GAP
        }
        Block::Buttons(_) => 14.0 + 28.0,
    }
}

fn stat_cols(n: usize, w: f64) -> usize {
    if w < 520.0 { 2.min(n.max(1)) } else { 4.min(n.max(1)) }
}

/// As many 200-pt columns as fit, then fewer if that leaves a lonely last row
/// (five cards: 3 + 2, not 4 + 1).
fn card_cols(w: f64, n: usize) -> usize {
    let mut cols = (((w + GAP) / (200.0 + GAP)).floor() as usize).clamp(1, n.max(1));
    while cols > 2 && !n.is_multiple_of(cols) && (n % cols) * 2 < cols {
        cols -= 1;
    }
    cols
}

fn field_h(f: &Field) -> f64 {
    if f.sub.is_some() { 52.0 } else { 42.0 }
}

fn panel(r: NSRect) {
    let p = rounded(r, 6.0);
    fill_path(&p, PANEL, 1.0);
    stroke_path(&p, PANEL_LINE, 1.0, 1.0);
}

fn paint_block(b: &Block, x: f64, y: f64, w: f64, first: bool, hits: &mut Vec<Hit>, press: Option<usize>) {
    match b {
        Block::Title { text: t, sub, dot } => {
            let mut tx = x;
            if let Some(c) = dot {
                fill_path(&rounded(nsrect(x, y + 6.0, 10.0, 10.0), 2.0), *c, 1.0);
                tx += 18.0;
            }
            text(t, tx, y, &sans(15.0, true), TEXT, 1.0, w - (tx - x));
            text(sub, x, y + 24.0, &sans(11.5, false), MUTED, 1.0, w);
        }
        Block::Heading(t) => {
            let y = y + if first { 0.0 } else { 22.0 };
            text(t, x, y - 2.0, &sans(13.0, true), TEXT2, 1.0, w);
        }
        Block::Note(t) => {
            let f = sans(12.0, false);
            for (i, l) in wrap(t, &f, w).iter().enumerate() {
                text(l, x, y + 6.0 + i as f64 * 17.0, &f, TEXT2, 1.0, w + 4.0);
            }
        }
        Block::Stats(items) => {
            let cols = stat_cols(items.len(), w);
            let cw = (w - GAP * (cols - 1) as f64) / cols as f64;
            for (i, (v, l)) in items.iter().enumerate() {
                let (cx, cy) = (x + (i % cols) as f64 * (cw + GAP), y + (i / cols) as f64 * (74.0 + GAP));
                panel(nsrect(cx, cy, cw, 74.0));
                let f = Font { kern: -0.3, ..mono(22.0, true) };
                text(v, cx + 14.0, cy + 12.0, &f, TEXT, 1.0, cw - 28.0);
                text(l, cx + 14.0, cy + 46.0, &sans(11.5, false), MUTED, 1.0, cw - 28.0);
            }
        }
        Block::Group(fields) => {
            let h: f64 = fields.iter().map(field_h).sum();
            panel(nsrect(x, y, w, h));
            let mut fy = y;
            for (i, f) in fields.iter().enumerate() {
                let fh = field_h(f);
                if i > 0 {
                    fill(nsrect(x + 1.0, fy, w - 2.0, 1.0), LINE, 1.0);
                }
                let mut lx = x + 12.0;
                if let Some(c) = f.dot {
                    fill_path(&rounded(nsrect(lx, fy + fh / 2.0 - 4.0, 8.0, 8.0), 2.0), c, 1.0);
                    lx += 16.0;
                }
                let tw: f64 = f.trailing.iter().map(|c| ctl_w(c) + 10.0).sum();
                let lw = (w - (lx - x) - tw - 16.0).max(60.0);
                match &f.sub {
                    Some(sub) => {
                        text(&f.label, lx, fy + 9.0, &sans(12.5, false), TEXT, 1.0, lw);
                        text(sub, lx, fy + 27.0, &sans(11.0, false), LABEL, 1.0, lw);
                    }
                    None => {
                        text(&f.label, lx, fy + 12.0, &sans(12.5, false), TEXT, 1.0, lw);
                    }
                }
                let mut rx = x + w - 12.0;
                for c in f.trailing.iter().rev() {
                    let cw = ctl_w(c);
                    rx -= cw;
                    paint_ctl(c, rx, fy + fh / 2.0, hits, press);
                    rx -= 10.0;
                }
                fy += fh;
            }
        }
        Block::Steps(items) => {
            let cols = items.len().clamp(1, 3);
            let cw = (w - GAP * (cols - 1) as f64) / cols as f64;
            let h = block_h(b, w, first);
            for (i, (t, body)) in items.iter().enumerate() {
                let cx = x + i as f64 * (cw + GAP);
                panel(nsrect(cx, y, cw, h));
                let o = NSBezierPath::bezierPathWithOvalInRect(nsrect(cx + 14.0, y + 14.0, 22.0, 22.0));
                fill_path(&o, TEXT, 1.0);
                let n = format!("{}", i + 1);
                let f = sans(11.0, true);
                text(&n, cx + 25.0 - text_w(&n, &f) / 2.0, y + 17.0, &f, 0x151515, 1.0, 20.0);
                text(t, cx + 14.0, y + 42.0, &sans(12.5, true), TEXT, 1.0, cw - 28.0);
                let f = sans(12.0, false);
                for (j, l) in wrap(body, &f, cw - 28.0).iter().enumerate() {
                    text(l, cx + 14.0, y + 60.0 + j as f64 * 17.0, &f, MUTED, 1.0, cw - 24.0);
                }
            }
        }
        Block::Cards { items, selected, tag, color } => {
            let cols = card_cols(w, items.len());
            let cw = (w - GAP * (cols - 1) as f64) / cols as f64;
            for (i, (name, sub)) in items.iter().enumerate() {
                let (cx, cy) = (x + (i % cols) as f64 * (cw + GAP), y + (i / cols) as f64 * (172.0 + GAP));
                let r = nsrect(cx, cy, cw, 172.0);
                panel(r);
                let pv = nsrect(cx + 1.0, cy + 1.0, cw - 2.0, 117.0);
                let _: () = unsafe { msg_send![objc2::class!(NSGraphicsContext), saveGraphicsState] };
                let clip = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(nsrect(cx + 1.0, cy + 1.0, cw - 2.0, 170.0), 5.0, 5.0);
                clip.addClip();
                fill(pv, 0x11141b, 1.0);
                preview(i, pv, *color);
                let _: () = unsafe { msg_send![objc2::class!(NSGraphicsContext), restoreGraphicsState] };
                fill(nsrect(cx + 1.0, cy + 118.0, cw - 2.0, 1.0), PANEL_LINE, 1.0);
                text(name, cx + 12.0, cy + 128.0, &sans(13.0, true), TEXT, 1.0, cw - 24.0);
                text(sub, cx + 12.0, cy + 147.0, &sans(11.5, false), MUTED, 1.0, cw - 24.0);
                if i == *selected {
                    stroke_path(&rounded(nsrect(cx - 3.0, cy - 3.0, cw + 6.0, 178.0), 8.0), AMBER, 1.0, 2.0);
                }
                hits.push(Hit { r, tag: *tag, kind: HitKind::Value(i as f64) });
            }
        }
        Block::Buttons(ctls) => {
            let mut bx = x;
            for c in ctls {
                paint_ctl(c, bx, y + 14.0 + 14.0, hits, press);
                bx += ctl_w(c) + 8.0;
            }
        }
    }
}

/// A static picture of each crossing animation, in the chosen colour.
fn preview(style: usize, r: NSRect, c: u32) {
    let seam = r.origin.x + r.size.width * 0.6;
    let (top, h) = (r.origin.y, r.size.height);
    let mid = top + h / 2.0;
    fill(nsrect(seam, top, 1.0, h), 0xffffff, 0.1);
    match style {
        0 => {
            // Portal glow: a soft vertical bloom on the edge.
            for (k, a) in [(1.0, 0.10), (0.7, 0.16), (0.42, 0.3), (0.18, 0.7)] {
                let ew = 44.0 * k;
                let eh = 100.0 * (0.6 + 0.4 * k);
                fill_path(&NSBezierPath::bezierPathWithOvalInRect(nsrect(seam - ew / 2.0, mid - eh / 2.0, ew, eh)), c, a);
            }
            fill_path(&NSBezierPath::bezierPathWithOvalInRect(nsrect(seam - 3.0, mid - 26.0, 6.0, 52.0)), 0xffffff, 0.85);
        }
        1 => {
            // Elastic membrane: the edge bowed inward.
            let p = NSBezierPath::new();
            p.moveToPoint(NSPoint::new(seam, top));
            p.curveToPoint_controlPoint1_controlPoint2(NSPoint::new(seam, top + h), NSPoint::new(seam + 34.0, mid - 10.0), NSPoint::new(seam + 34.0, mid + 10.0));
            stroke_path(&p, c, 1.0, 2.0);
        }
        2 => {
            // Velocity sparks: streaks thrown off the edge.
            for (i, (dy, len, dx)) in [(-40.0, 26.0, 10.0), (-24.0, 14.0, 34.0), (-9.0, 32.0, 6.0), (6.0, 18.0, 26.0), (20.0, 28.0, 14.0), (35.0, 12.0, 44.0), (46.0, 20.0, 4.0)]
                .iter()
                .enumerate()
            {
                let a = 1.0 - i as f64 * 0.08;
                line(seam + dx, mid + dy, seam + dx + len, mid + dy, c, a, 2.0);
            }
        }
        3 => {
            // Sonar ripple: rings spreading from the landing point.
            for (k, a) in [(14.0, 0.9), (28.0, 0.55), (44.0, 0.3)] {
                let o = NSBezierPath::bezierPathWithOvalInRect(nsrect(seam - k, mid - k, 2.0 * k, 2.0 * k));
                stroke_path(&o, c, a, 1.5);
            }
        }
        _ => {
            // Edge laser sweep: a bright bar travelling down the edge, its trail fading.
            for i in 0..14 {
                let a = (i as f64 + 1.0) / 14.0;
                let y = top + 10.0 + i as f64 * 5.0;
                fill(nsrect(seam - 4.0, y, 9.0, 5.0), c, 0.12 * a);
                fill(nsrect(seam - 1.0, y, 3.0, 5.0), c, a);
            }
            fill(nsrect(seam - 1.0, top + 80.0, 3.0, 8.0), 0xffffff, 1.0);
        }
    }
}

/// Paint one control with its left edge at `x`, vertically centred on `cy`.
fn paint_ctl(c: &Ctl, x: f64, cy: f64, hits: &mut Vec<Hit>, press: Option<usize>) {
    let pressed = |hits: &Vec<Hit>| press == Some(hits.len());
    match c {
        Ctl::Switch { on, tag, locked } => {
            // A macOS-shaped switch: pill track (visible when off too), round knob.
            let r = nsrect(x, cy - 11.0, 38.0, 22.0);
            let a = if *locked { 0.5 } else { 1.0 };
            let track = rounded(r, 11.0);
            fill_path(&track, if *on { AMBER } else { 0x3a3a3f }, a);
            if !*on {
                stroke_path(&track, 0x55555c, a, 1.0);
            }
            let kx = if *on { x + 18.0 } else { x + 2.0 };
            fill_path(&rounded(nsrect(kx, cy - 9.0, 18.0, 18.0), 9.0), if *on { 0xffffff } else { 0xd9d9d9 }, a);
            if !locked {
                hits.push(Hit { r, tag: *tag, kind: HitKind::Value(if *on { 0.0 } else { 1.0 }) });
            }
        }
        Ctl::Status { text: t, ok } => {
            text(t, x, cy - 8.0, &sans(12.0, true), if *ok { OK } else { BAD }, 1.0, 200.0);
        }
        Ctl::Button { title, tag, look } => {
            let w = ctl_w(c);
            let r = nsrect(x, cy - 13.0, w, 26.0);
            let down = pressed(hits);
            let (bg, line_c, fg) = match look {
                Look::Normal => (Some(if down { 0x2b2b2b } else { CTL }), Some(CTL_LINE), TEXT),
                Look::Primary => (Some(if down { 0xe09a00 } else { AMBER }), None, 0x131313),
                Look::Ghost => (down.then_some(0x222222), None, MUTED),
                Look::Danger => (down.then_some(0x222222), None, BAD),
            };
            let p = rounded(r, 5.0);
            if let Some(bg) = bg {
                fill_path(&p, bg, 1.0);
            }
            if let Some(lc) = line_c {
                stroke_path(&p, lc, 1.0, 1.0);
            }
            let f = sans(12.5, true);
            text(title, x + (w - text_w(title, &f)) / 2.0, cy - 8.0, &f, fg, 1.0, w);
            hits.push(Hit { r, tag: *tag, kind: HitKind::Value(0.0) });
        }
        Ctl::Keys(keys) => {
            let mut kx = x;
            let f = mono(11.0, true);
            for k in keys {
                let w = key_w(k);
                let r = nsrect(kx, cy - 11.0, w, 22.0);
                fill_path(&rounded(nsrect(kx, cy - 10.0, w, 22.0), 5.0), 0x3a3a3a, 1.0);
                let p = rounded(r, 5.0);
                fill_path(&p, 0x1f1f1f, 1.0);
                stroke_path(&p, 0x3a3a3a, 1.0, 1.0);
                text(k, kx + (w - text_w(k, &f)) / 2.0, cy - 7.0, &f, TEXT, 1.0, w);
                kx += w + 4.0;
            }
        }
        Ctl::Select { items, selected, tag } => {
            let w = ctl_w(c);
            let r = nsrect(x, cy - 13.0, w, 26.0);
            let p = rounded(r, 5.0);
            fill_path(&p, CTL, 1.0);
            stroke_path(&p, CTL_LINE, 1.0, 1.0);
            let label = items.get(*selected).map(String::as_str).unwrap_or("Choose…");
            text(label, x + 10.0, cy - 7.5, &sans(12.0, false), TEXT, 1.0, w - 34.0);
            // Chevron.
            let (vx, vy) = (x + w - 15.0, cy - 2.0);
            let ch = NSBezierPath::new();
            ch.moveToPoint(NSPoint::new(vx - 3.5, vy - 1.5));
            ch.lineToPoint(NSPoint::new(vx, vy + 2.0));
            ch.lineToPoint(NSPoint::new(vx + 3.5, vy - 1.5));
            stroke_path(&ch, TEXT, 0.7, 1.5);
            hits.push(Hit { r, tag: *tag, kind: HitKind::Select { items: items.clone(), selected: *selected } });
        }
        Ctl::Seg { items, selected, tag } => {
            let w = ctl_w(c);
            let p = rounded(nsrect(x, cy - 13.0, w, 26.0), 7.0);
            fill_path(&p, 0x1f1f1f, 1.0);
            stroke_path(&p, LINE, 1.0, 1.0);
            let f = sans(12.0, false);
            let mut sx = x + 2.0;
            for (i, it) in items.iter().enumerate() {
                let iw = text_w(it, &f) + 20.0;
                let r = nsrect(sx, cy - 11.0, iw, 22.0);
                let on = i == *selected;
                if on {
                    fill_path(&rounded(r, 5.0), 0x2c2c2c, 1.0);
                }
                text(it, sx + 10.0, cy - 7.5, &f, if on { AMBER } else { MUTED }, 1.0, iw);
                hits.push(Hit { r, tag: *tag, kind: HitKind::Value(i as f64) });
                sx += iw;
            }
        }
        Ctl::Swatches { colors, selected, tag } => {
            for (i, col) in colors.iter().enumerate() {
                let sx = x + i as f64 * 32.0;
                let r = nsrect(sx, cy - 11.0, 22.0, 22.0);
                if i == *selected {
                    stroke_path(&NSBezierPath::bezierPathWithOvalInRect(nsrect(sx - 3.0, cy - 14.0, 28.0, 28.0)), TEXT, 1.0, 2.0);
                }
                fill_path(&NSBezierPath::bezierPathWithOvalInRect(r), *col, 1.0);
                hits.push(Hit { r, tag: *tag, kind: HitKind::Value(i as f64) });
            }
        }
        Ctl::Slider { steps, value, label, tag } => {
            let track = nsrect(x + 8.0, cy - 2.0, 100.0, 4.0);
            let f = if *steps > 1 { *value as f64 / (*steps - 1) as f64 } else { 0.0 };
            fill_path(&rounded(track, 2.0), 0x2c2c2c, 1.0);
            fill_path(&rounded(nsrect(track.origin.x, track.origin.y, track.size.width * f, 4.0), 2.0), AMBER, 1.0);
            let kx = track.origin.x + track.size.width * f - 8.0;
            let knob = rounded(nsrect(kx, cy - 8.0, 16.0, 16.0), 3.0);
            fill_path(&knob, TEXT, 1.0);
            stroke_path(&knob, CTL_LINE, 1.0, 1.0);
            let lf = mono(11.5, false);
            text(label, x + 124.0 + 36.0 - text_w(label, &lf), cy - 7.5, &lf, MUTED, 1.0, 40.0);
            hits.push(Hit {
                r: nsrect(x, cy - 12.0, 116.0, 24.0),
                tag: *tag,
                kind: HitKind::Slider { track, steps: *steps },
            });
        }
        Ctl::Text(t) => {
            text(t, x, cy - 7.5, &sans(12.0, false), MUTED, 1.0, 300.0);
        }
    }
}

// ───────────── Pop-up menu for selects ─────────────

pub struct PickIvars {
    chosen: Cell<isize>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; no Drop impl.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[name = "OCSheetPick"]
    #[ivars = PickIvars]
    struct PickTarget;

    unsafe impl NSObjectProtocol for PickTarget {}

    impl PickTarget {
        #[unsafe(method(pick:))]
        fn pick(&self, sender: &NSMenuItem) {
            self.ivars().chosen.set(sender.tag());
        }
    }
);

/// Show `items` as a native pop-up menu over `r`; returns the chosen index.
fn pick(view: &SheetView, items: &[String], selected: usize, r: NSRect) -> Option<usize> {
    let mtm = view.mtm();
    let target = PickTarget::alloc(mtm).set_ivars(PickIvars { chosen: Cell::new(-1) });
    let target: Retained<PickTarget> = unsafe { msg_send![super(target), init] };
    let menu = NSMenu::new(mtm);
    menu.setAutoenablesItems(false);
    let mut at = None;
    for (i, it) in items.iter().enumerate() {
        let item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(NSMenuItem::alloc(mtm), &ns(it), Some(sel!(pick:)), &ns(""))
        };
        let t: &AnyObject = &target;
        unsafe { item.setTarget(Some(t)) };
        item.setTag(i as isize);
        if i == selected {
            item.setState(objc2_app_kit::NSControlStateValueOn);
            at = Some(item.clone());
        }
        menu.addItem(&item);
    }
    menu.setMinimumWidth(r.size.width);
    // Like a native pop-up button: the current item sits over the control.
    menu.popUpMenuPositioningItem_atLocation_inView(at.as_deref(), NSPoint::new(r.origin.x, r.origin.y + r.size.height - 4.0), Some(view));
    let c = target.ivars().chosen.get();
    (c >= 0).then_some(c as usize)
}
