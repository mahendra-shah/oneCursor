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
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadOnly};
use objc2_app_kit::{
    NSBezierPath, NSControl, NSControlTextEditingDelegate, NSEvent, NSFont, NSMenu, NSMenuItem, NSScrollView, NSTextField, NSTextFieldDelegate, NSView,
};
use objc2_foundation::{MainThreadMarker, NSNotification, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize};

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
    /// How a device looks everywhere: a large badge (its symbol, or its initials) in
    /// its colour, its name, and the symbols to choose from, all in one place.
    /// `pick_tag` reports 0 for initials, `i + 1` for `picks[i]`; `more_tag` asks for
    /// the emoji picker, which types into the small field at the end (`symbol_tag`).
    Identity { name: String, symbol: Option<String>, color: u32, picks: Vec<String>, name_tag: u32, symbol_tag: u32, pick_tag: u32, more_tag: u32 },
}

pub struct Field {
    pub label: String,
    pub sub: Option<String>,
    /// A small colour square before the label (a device's colour).
    pub dot: Option<u32>,
    pub trailing: Vec<Ctl>,
    /// The whole row is a button (reports `(tag, 0)`), shown by a chevron at its end.
    pub link: Option<u32>,
}

impl Field {
    pub fn new(label: impl Into<String>, trailing: Vec<Ctl>) -> Self {
        Field { label: label.into(), sub: None, dot: None, trailing, link: None }
    }
    pub fn note(mut self, s: impl Into<String>) -> Self {
        self.sub = Some(s.into());
        self
    }
    pub fn dot(mut self, c: u32) -> Self {
        self.dot = Some(c);
        self
    }
    pub fn link(mut self, tag: u32) -> Self {
        self.link = Some(tag);
        self
    }
}

/// How a state reads. One rule for the whole window: green means working,
/// amber means in use right now, grey means simply not here, red means it needs you.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tone {
    Good,
    Live,
    Quiet,
    Attention,
}

impl Tone {
    pub fn color(self) -> u32 {
        match self {
            Tone::Good => OK,
            Tone::Live => AMBER,
            Tone::Quiet => 0x8c8c8c,
            Tone::Attention => 0xff6a4d,
        }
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
    /// A state word with a dot before it, coloured by its tone.
    Status { text: String, tone: Tone },
    Button { title: String, tag: u32, look: Look },
    Keys(Vec<String>),
    Select { items: Vec<String>, selected: usize, tag: u32 },
    Seg { items: Vec<String>, selected: usize, tag: u32 },
    Swatches { colors: Vec<u32>, selected: usize, tag: u32 },
    Slider { steps: usize, value: usize, label: String, tag: u32 },
    Text(String),
    /// An editable text box (a real text field over the drawn box). Every change is
    /// sent as it's typed, through `SheetView::on_text`.
    Input {
        text: String,
        placeholder: String,
        tag: u32,
        width: f64,
    },
    /// A row of emoji to pick from with one click (`selected`: highlighted one, if any).
    Emoji {
        items: Vec<String>,
        selected: usize,
        tag: u32,
    },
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

/// Width of a `Block::Buttons` row holding `ctls` (to right-align it).
pub fn row_width(ctls: &[Ctl]) -> f64 {
    ctls.iter().map(ctl_w).sum::<f64>() + 8.0 * ctls.len().saturating_sub(1) as f64
}

fn ctl_w(c: &Ctl) -> f64 {
    match c {
        Ctl::Switch { .. } => 38.0,
        Ctl::Status { text, .. } => 13.0 + text_w(text, &sans(12.0, true)),
        Ctl::Button { title, .. } => text_w(title, &sans(12.5, true)) + 24.0,
        Ctl::Keys(keys) => keys.iter().map(|k| key_w(k) + 4.0).sum::<f64>() - 4.0,
        Ctl::Select { items, .. } => (items.iter().map(|i| text_w(i, &sans(12.0, false))).fold(0.0, f64::max) + 38.0).min(190.0),
        Ctl::Seg { items, .. } => items.iter().map(|i| text_w(i, &sans(12.0, false)) + 20.0).sum::<f64>() + 4.0,
        Ctl::Swatches { colors, .. } => colors.len() as f64 * 32.0 - 10.0,
        Ctl::Slider { .. } => 116.0 + 8.0 + 36.0,
        Ctl::Text(t) => text_w(t, &sans(12.0, false)),
        Ctl::Input { width, .. } => *width,
        Ctl::Emoji { items, .. } => items.len() as f64 * 28.0 - 4.0,
    }
}

fn key_w(k: &str) -> f64 {
    (text_w(k, &mono(11.0, true)) + 12.0).max(22.0)
}

// ───────────── Hits ─────────────

enum HitKind {
    Value(f64),
    /// Where a text field goes (it takes its own clicks).
    Input {
        text: String,
        placeholder: String,
    },
    Select {
        items: Vec<String>,
        selected: usize,
    },
    Slider {
        track: NSRect,
        steps: usize,
    },
}

struct Hit {
    r: NSRect,
    tag: u32,
    kind: HitKind,
}

// ───────────── View ─────────────

type SendFn = Rc<dyn Fn(u32, f64)>;
type TextFn = Rc<dyn Fn(u32, String)>;

/// One text field's place and contents, as last put on screen.
#[derive(PartialEq, Clone)]
struct Slot {
    tag: u32,
    r: [i64; 4],
    text: String,
    placeholder: String,
}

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
    /// Real text fields over the `Ctl::Input` boxes, and what they were last set to.
    fields: RefCell<Vec<Retained<NSTextField>>>,
    slots: RefCell<Vec<Slot>>,
    on_text: RefCell<Option<TextFn>>,
    relay: RefCell<Option<Retained<TextRelay>>>,
}

pub struct RelayIvars {
    on_text: TextFn,
}

define_class!(
    // SAFETY: NSObject subclass acting as the text fields' delegate; no Drop impl.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[name = "OCSheetTextRelay"]
    #[ivars = RelayIvars]
    struct TextRelay;

    unsafe impl NSObjectProtocol for TextRelay {}

    unsafe impl NSControlTextEditingDelegate for TextRelay {
        /// Every keystroke (and every emoji from the system viewer): send the text.
        #[unsafe(method(controlTextDidChange:))]
        fn text_did_change(&self, n: &NSNotification) {
            let Some(field) = n.object().and_then(|o| o.downcast::<NSTextField>().ok()) else {
                return;
            };
            (self.ivars().on_text)(field.tag() as u32, field.stringValue().to_string());
        }

        /// Return or Escape: done typing (what was typed is already saved).
        #[unsafe(method(control:textView:doCommandBySelector:))]
        fn do_command(&self, control: &NSControl, _tv: &AnyObject, sel: objc2::runtime::Sel) -> objc2::runtime::Bool {
            if sel == sel!(insertNewline:) || sel == sel!(cancelOperation:) {
                if let Some(w) = control.window() {
                    w.makeFirstResponder(None);
                }
                return objc2::runtime::Bool::YES;
            }
            objc2::runtime::Bool::NO
        }
    }

    unsafe impl NSTextFieldDelegate for TextRelay {}
);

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
            // Text fields follow the boxes drawn for them; move them after drawing.
            let slots: Vec<Slot> = hits
                .iter()
                .filter_map(|h| match &h.kind {
                    HitKind::Input { text, placeholder } => Some(Slot {
                        tag: h.tag,
                        r: [h.r.origin.x, h.r.origin.y, h.r.size.width, h.r.size.height].map(|v| v.round() as i64),
                        text: text.clone(),
                        placeholder: placeholder.clone(),
                    }),
                    _ => None,
                })
                .collect();
            *self.ivars().hits.borrow_mut() = hits;
            if *self.ivars().slots.borrow() != slots {
                *self.ivars().slots.borrow_mut() = slots;
                // SAFETY: performSelector on self with a selector this class implements.
                let _: () = unsafe { msg_send![self, performSelector: sel!(syncInputs), withObject: None::<&AnyObject>, afterDelay: 0.0f64] };
            }
        }

        /// Put a real text field over each drawn input box (reusing the ones there),
        /// without touching the text of a field that's being typed in.
        #[unsafe(method(syncInputs))]
        fn sync_inputs(&self) {
            let slots = self.ivars().slots.borrow().clone();
            let mut fields = self.ivars().fields.borrow_mut();
            while fields.len() > slots.len() {
                if let Some(f) = fields.pop() {
                    f.removeFromSuperview();
                }
            }
            let relay = self.relay();
            for (i, s) in slots.iter().enumerate() {
                if i == fields.len() {
                    let f = NSTextField::new(self.mtm());
                    f.setBezeled(false);
                    f.setBordered(false);
                    f.setDrawsBackground(false);
                    f.setFont(Some(&NSFont::systemFontOfSize(12.5)));
                    f.setTextColor(Some(&rgb(TEXT, 1.0)));
                    if let Some(cell) = f.cell() {
                        // SAFETY: standard NSCell setters.
                        let _: () = unsafe { msg_send![&*cell, setScrollable: true] };
                        let _: () = unsafe { msg_send![&*cell, setWraps: false] };
                    }
                    if let Some(r) = &relay {
                        // SAFETY: the field holds its delegate weakly; the relay is kept in
                        // this view's ivars for as long as the view (and its fields) exist.
                        unsafe { f.setDelegate(Some(ProtocolObject::from_ref(&**r))) };
                    }
                    self.addSubview(&f);
                    fields.push(f);
                }
                let f = &fields[i];
                let [x, y, w, h] = s.r.map(|v| v as f64);
                f.setFrame(nsrect(x + 7.0, y + (h - 17.0) / 2.0, w - 14.0, 17.0));
                f.setTag(s.tag as isize);
                f.setPlaceholderString(Some(&ns(&s.placeholder)));
                let editing = f.currentEditor().is_some();
                if !editing && f.stringValue().to_string() != s.text {
                    f.setStringValue(&ns(&s.text));
                }
            }
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, e: &NSEvent) {
            let p = self.convertPoint_fromView(e.locationInWindow(), None);
            // A click anywhere else on the page finishes typing in a field.
            if let Some(w) = self.window() {
                w.makeFirstResponder(None);
            }
            let found = self.ivars().hits.borrow().iter().position(|h| inside(h.r, p));
            let Some(i) = found else { return };
            let (tag, select, slider) = {
                let hits = self.ivars().hits.borrow();
                let h = &hits[i];
                match &h.kind {
                    HitKind::Select { items, selected } => (h.tag, Some((items.clone(), *selected, h.r)), None),
                    HitKind::Slider { track, steps } => (h.tag, None, Some((*track, *steps))),
                    HitKind::Value(_) => (h.tag, None, None),
                    HitKind::Input { .. } => return,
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
            fields: RefCell::new(Vec::new()),
            slots: RefCell::new(Vec::new()),
            on_text: RefCell::new(None),
            relay: RefCell::new(None),
        });
        let sheet: Retained<SheetView> = unsafe { msg_send![super(this), initWithFrame: nsrect(0.0, 0.0, 300.0, 300.0)] };
        let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), nsrect(0.0, 0.0, 300.0, 300.0));
        scroll.setHasVerticalScroller(true);
        scroll.setAutohidesScrollers(true);
        scroll.setDrawsBackground(false);
        scroll.setDocumentView(Some(&sheet));
        (scroll, sheet)
    }

    /// Where typed text goes: `(tag, text)` on every change.
    pub fn on_text(&self, f: impl Fn(u32, String) + 'static) {
        *self.ivars().on_text.borrow_mut() = Some(Rc::new(f));
    }

    /// Draw now and put the text fields in place straight away (normally they follow
    /// a moment after drawing); for pictures of the window.
    pub fn sync_now(&self) {
        self.displayIfNeeded();
        // SAFETY: this class implements syncInputs.
        let _: () = unsafe { msg_send![self, syncInputs] };
    }

    /// Put the keyboard focus in the text field with `tag`, if it's on screen.
    pub fn focus_input(&self, tag: u32) -> bool {
        let fields = self.ivars().fields.borrow();
        let Some(f) = fields.iter().find(|f| f.tag() as u32 == tag) else {
            return false;
        };
        self.window().is_some_and(|w| w.makeFirstResponder(Some(f)))
    }

    fn relay(&self) -> Option<Retained<TextRelay>> {
        if self.ivars().relay.borrow().is_none() {
            let f = self.ivars().on_text.borrow().clone()?;
            let r = TextRelay::alloc(self.mtm()).set_ivars(RelayIvars { on_text: f });
            // SAFETY: NSObject's init on a freshly allocated subclass instance.
            let r: Retained<TextRelay> = unsafe { msg_send![super(r), init] };
            *self.ivars().relay.borrow_mut() = Some(r);
        }
        self.ivars().relay.borrow().clone()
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
        // A wide pane centres the column instead of leaving the space on one side.
        let x0 = px + ((w - 2.0 * px - cw) / 2.0).max(0.0);
        let press = self.ivars().press.get();
        let mut hits = Vec::new();
        let mut y = py;
        for (i, b) in blocks.iter().enumerate() {
            let h = block_h(b, cw, i == 0);
            if draw {
                paint_block(b, x0, y, cw, i == 0, &mut hits, press);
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
        Block::Group(fields) => fields.iter().map(|f| row(f, w).h).sum::<f64>(),
        Block::Steps(items) => step_rows(items, w).iter().map(|r| r.1).sum::<f64>() + GAP * (step_rows(items, w).len().saturating_sub(1)) as f64,
        Block::Cards { items, .. } => {
            let cols = card_cols(w, items.len());
            items.len().div_ceil(cols) as f64 * (172.0 + GAP) - GAP
        }
        Block::Buttons(_) => 14.0 + 28.0 + 6.0,
        Block::Identity { picks, .. } => identity_h(picks.len(), w),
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

/// How a grouped row fits its width: label (and note) beside the controls, or, when
/// the controls leave too little room, the controls on a line of their own below.
struct Row {
    h: f64,
    stacked: bool,
    /// Left edge of the label, relative to the row; width the label and note may use.
    lx: f64,
    lw: f64,
    /// The note, wrapped to `lw` (at most three lines).
    sub: Vec<String>,
}

const ROW_CTL_H: f64 = 34.0;
/// Room a row's chevron takes at its right end.
const CHEVRON: f64 = 16.0;

fn row(f: &Field, w: f64) -> Row {
    let lx = 12.0 + if f.dot.is_some() { 16.0 } else { 0.0 };
    let tw: f64 = f.trailing.iter().map(|c| ctl_w(c) + 10.0).sum::<f64>() + if f.link.is_some() { CHEVRON } else { 0.0 };
    let side = w - lx - tw - 16.0;
    // Enough room for the label beside the controls: its own width, up to 150 pt.
    let need = text_w(&f.label, &sans(12.5, false)).min(150.0) + 8.0;
    let stacked = !f.trailing.is_empty() && side < need;
    let lw = if stacked { w - lx - 12.0 } else { side.max(60.0) };
    let mut sub = f.sub.as_ref().map(|s| wrap(s, &sans(11.0, false), lw)).unwrap_or_default();
    if sub.len() > 3 {
        sub.truncate(3);
        if let Some(last) = sub.last_mut() {
            last.push('…');
        }
    }
    let text_h = 17.0 + 15.0 * sub.len() as f64;
    let h = if stacked { 10.0 + text_h + ROW_CTL_H + 6.0 } else { (18.0 + text_h).max(42.0) };
    Row { h, stacked, lx, lw, sub }
}

/// The badge on the identity block.
const ID_BADGE: f64 = 60.0;
/// Symbol chips on the identity block: size and pitch.
const ID_CHIP: f64 = 26.0;
const ID_STEP: f64 = 30.0;

/// Chips per row on an identity block `w` wide, and how many rows `n` symbols take
/// (plus the initials chip and "More…", which is two chips wide).
fn identity_grid(n: usize, w: f64) -> (usize, usize) {
    let cols = (((w - 28.0 + (ID_STEP - ID_CHIP)) / ID_STEP).floor() as usize).max(4);
    (cols, (n + 3).div_ceil(cols))
}

fn identity_h(n: usize, w: f64) -> f64 {
    let (_, rows) = identity_grid(n, w);
    12.0 + ID_BADGE + 14.0 + rows as f64 * ID_STEP + 10.0
}

/// Where a one-column step's title and body start, past its number.
const STEP_INDENT: f64 = 46.0;

/// Steps side by side when there's room (about 180 pt each), otherwise one per row.
/// Returns, per row, the steps in it and its height.
fn step_rows(items: &[(String, String)], w: f64) -> Vec<(Vec<usize>, f64)> {
    let cols = if w >= 3.0 * 180.0 + 2.0 * GAP {
        items.len().clamp(1, 3)
    } else if w >= 2.0 * 180.0 + GAP {
        2.min(items.len().max(1))
    } else {
        1
    };
    let cw = (w - GAP * (cols - 1) as f64) / cols as f64;
    (0..items.len())
        .collect::<Vec<_>>()
        .chunks(cols)
        .map(|c| {
            // One column: the number sits beside the title, so the body starts a line higher.
            let (inset, top) = if cols == 1 { (STEP_INDENT + 14.0, 40.0) } else { (28.0, 64.0) };
            let body = c.iter().map(|i| wrap(&items[*i].1, &sans(12.0, false), cw - inset).len()).max().unwrap_or(1);
            (c.to_vec(), top + body as f64 * 17.0)
        })
        .collect()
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
            let rows: Vec<Row> = fields.iter().map(|f| row(f, w)).collect();
            let h: f64 = rows.iter().map(|r| r.h).sum();
            panel(nsrect(x, y, w, h));
            let mut fy = y;
            for (i, (f, r)) in fields.iter().zip(&rows).enumerate() {
                if i > 0 {
                    fill(nsrect(x + 1.0, fy, w - 2.0, 1.0), LINE, 1.0);
                }
                let lx = x + r.lx;
                // Text sits centred in the row, or at the top when the controls go below it.
                let text_h = 17.0 + 15.0 * r.sub.len() as f64;
                let ty = if r.stacked { fy + 10.0 } else { fy + (r.h - text_h) / 2.0 };
                if let Some(c) = f.dot {
                    fill_path(&rounded(nsrect(x + 12.0, ty + 5.0, 8.0, 8.0), 2.0), c, 1.0);
                }
                text(&f.label, lx, ty, &sans(12.5, false), TEXT, 1.0, r.lw);
                for (j, l) in r.sub.iter().enumerate() {
                    text(l, lx, ty + 18.0 + j as f64 * 15.0, &sans(11.0, false), LABEL, 1.0, r.lw + 4.0);
                }
                // Controls: right-aligned beside the text, or on their own line below it.
                let cy = if r.stacked { fy + r.h - 6.0 - ROW_CTL_H / 2.0 } else { fy + r.h / 2.0 };
                if r.stacked {
                    let mut cx = lx;
                    for c in &f.trailing {
                        paint_ctl(c, cx, cy, hits, press);
                        cx += ctl_w(c) + 10.0;
                    }
                } else {
                    let mut rx = x + w - 12.0 - if f.link.is_some() { CHEVRON } else { 0.0 };
                    for c in f.trailing.iter().rev() {
                        rx -= ctl_w(c);
                        paint_ctl(c, rx, cy, hits, press);
                        rx -= 10.0;
                    }
                }
                if let Some(tag) = f.link {
                    // After the row's own controls, so a click on one of them still goes to it.
                    let rr = nsrect(x + 1.0, fy + if i > 0 { 1.0 } else { 0.0 }, w - 2.0, r.h - 1.0);
                    if press == Some(hits.len()) {
                        fill(rr, 0xffffff, 0.04);
                    }
                    let (vx, vy) = (x + w - 16.0, fy + r.h / 2.0);
                    let ch = NSBezierPath::new();
                    ch.moveToPoint(NSPoint::new(vx - 2.0, vy - 4.0));
                    ch.lineToPoint(NSPoint::new(vx + 2.0, vy));
                    ch.lineToPoint(NSPoint::new(vx - 2.0, vy + 4.0));
                    stroke_path(&ch, MUTED, 1.0, 1.5);
                    hits.push(Hit { r: rr, tag, kind: HitKind::Value(0.0) });
                }
                fy += r.h;
            }
        }
        Block::Steps(items) => {
            let rows = step_rows(items, w);
            let cols = rows.first().map_or(1, |r| r.0.len());
            let cw = (w - GAP * (cols - 1) as f64) / cols as f64;
            let mut ry = y;
            for (idx, h) in rows {
                for (k, i) in idx.iter().enumerate() {
                    let (i, (t, body)) = (*i, &items[*i]);
                    let (cx, y) = (x + k as f64 * (cw + GAP), ry);
                    panel(nsrect(cx, y, cw, h));
                    let o = NSBezierPath::bezierPathWithOvalInRect(nsrect(cx + 14.0, y + 12.0, 22.0, 22.0));
                    fill_path(&o, TEXT, 1.0);
                    let n = format!("{}", i + 1);
                    let f = sans(11.0, true);
                    text(&n, cx + 25.0 - text_w(&n, &f) / 2.0, y + 15.0, &f, 0x151515, 1.0, 20.0);
                    // One column: title beside the number; several: under it.
                    let (tx, ty) = if cols == 1 { (cx + STEP_INDENT, y + 14.0) } else { (cx + 14.0, y + 42.0) };
                    let bw = cw - (tx - cx) - 14.0;
                    text(t, tx, ty, &sans(12.5, true), TEXT, 1.0, bw);
                    let f = sans(12.0, false);
                    for (j, l) in wrap(body, &f, bw).iter().enumerate() {
                        text(l, tx, ty + 18.0 + j as f64 * 17.0, &f, MUTED, 1.0, bw + 4.0);
                    }
                }
                ry += h + GAP;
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
        Block::Identity { name, symbol, color, picks, name_tag, symbol_tag, pick_tag, more_tag } => {
            let c = *color;
            panel(nsrect(x, y, w, identity_h(picks.len(), w)));
            let y = y + 12.0;
            // The badge, as the canvas and the connection cards show it. Clicking it
            // opens the emoji viewer, like "More…".
            let b = nsrect(x + 14.0, y, ID_BADGE, ID_BADGE);
            let p = rounded(b, ID_BADGE * 0.26);
            fill_path(&p, c, 0.16);
            stroke_path(&p, c, 0.5, 1.0);
            let (mark, f, col) = match symbol.as_deref().filter(|s| !s.is_empty()) {
                Some(sym) => (sym.to_string(), sans(30.0, false), TEXT),
                None => (crate::arrange::initials(name), sans(22.0, true), c),
            };
            let h = f.font.ascender() - f.font.descender();
            let mw = text_w(&mark, &f).min(ID_BADGE);
            text(&mark, b.origin.x + (ID_BADGE - mw) / 2.0, b.origin.y + (ID_BADGE - h) / 2.0, &f, col, 1.0, ID_BADGE);
            hits.push(Hit { r: b, tag: *more_tag, kind: HitKind::Value(0.0) });
            // The name beside it.
            let rx = x + 14.0 + ID_BADGE + 14.0;
            let rw = (x + w - 14.0 - rx).max(60.0);
            text("Name", rx, y + 6.0, &sans(11.0, false), LABEL, 1.0, rw);
            let nr = nsrect(rx, y + 24.0, rw, 28.0);
            let np = rounded(nr, 6.0);
            fill_path(&np, CTL, 1.0);
            stroke_path(&np, CTL_LINE, 1.0, 1.0);
            hits.push(Hit { r: nr, tag: *name_tag, kind: HitKind::Input { text: name.clone(), placeholder: "Device name".into() } });
            // Symbols: initials, every pick, then "More…" for any emoji at all.
            let (cols, _) = identity_grid(picks.len(), w);
            let gx = x + 14.0;
            let gy = y + ID_BADGE + 14.0;
            let cell = |i: usize, span: usize| {
                nsrect(gx + (i % cols) as f64 * ID_STEP, gy + (i / cols) as f64 * ID_STEP, ID_CHIP + (span - 1) as f64 * ID_STEP, ID_CHIP)
            };
            let current = symbol.as_deref().unwrap_or("");
            let paint_chip = |r: NSRect, on: bool| {
                let p = rounded(r, 7.0);
                fill_path(&p, if on { 0x2e2614 } else { CTL }, 1.0);
                stroke_path(&p, if on { AMBER } else { CTL_LINE }, 1.0, if on { 1.5 } else { 1.0 });
            };
            let r0 = cell(0, 1);
            paint_chip(r0, current.is_empty());
            let af = sans(11.0, true);
            text("Aa", r0.origin.x + (ID_CHIP - text_w("Aa", &af)) / 2.0, r0.origin.y + 6.0, &af, TEXT, 1.0, ID_CHIP);
            hits.push(Hit { r: r0, tag: *pick_tag, kind: HitKind::Value(0.0) });
            for (i, e) in picks.iter().enumerate() {
                let r = cell(i + 1, 1);
                paint_chip(r, current == e.as_str());
                let ef = sans(15.0, false);
                text(e, r.origin.x + (ID_CHIP - text_w(e, &ef)) / 2.0, r.origin.y + 3.5, &ef, TEXT, 1.0, ID_CHIP);
                hits.push(Hit { r, tag: *pick_tag, kind: HitKind::Value((i + 1) as f64) });
            }
            // "More…" two chips wide, on the same row when there's room.
            let k = picks.len() + 1;
            let k = if k % cols == cols - 1 { k + 1 } else { k };
            let rm = cell(k, 2);
            let custom = !current.is_empty() && !picks.iter().any(|e| e == current);
            paint_chip(rm, custom);
            let mf = sans(11.5, true);
            let label = if custom { format!("{current} More") } else { "More…".to_string() };
            let lw = text_w(&label, &mf);
            text(&label, rm.origin.x + (rm.size.width - lw) / 2.0, rm.origin.y + 6.0, &mf, if custom { TEXT } else { MUTED }, 1.0, rm.size.width);
            hits.push(Hit { r: rm, tag: *more_tag, kind: HitKind::Value(0.0) });
            // The emoji viewer types into a text field: one that sits out of sight
            // above the page, so a pick never shows up half-cut in a tiny box.
            hits.push(Hit {
                r: nsrect(x, -400.0, 60.0, 24.0),
                tag: *symbol_tag,
                kind: HitKind::Input { text: current.to_string(), placeholder: String::new() },
            });
        }
        Block::Buttons(ctls) => {
            let mut bx = x;
            for c in ctls {
                if let Ctl::Emoji { items, selected, tag } = c
                    && ctl_w(c) > w
                {
                    let step = (w + 4.0) / items.len().max(1) as f64;
                    emoji_row(items, *selected, *tag, bx, y + 14.0 + 14.0, step, hits);
                    bx += w + 8.0;
                    continue;
                }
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

/// A row of symbol chips, `step` apart (narrower in a narrow pane so the row fits).
fn emoji_row(items: &[String], selected: usize, tag: u32, x: f64, cy: f64, step: f64, hits: &mut Vec<Hit>) {
    let cell = (step - 4.0).clamp(20.0, 24.0);
    for (i, e) in items.iter().enumerate() {
        let r = nsrect(x + i as f64 * step, cy - cell / 2.0, cell, cell);
        let p = rounded(r, 6.0);
        let on = i == selected;
        fill_path(&p, if on { 0x2e2614 } else { CTL }, 1.0);
        stroke_path(&p, if on { AMBER } else { CTL_LINE }, 1.0, if on { 1.5 } else { 1.0 });
        let f = sans(cell * 0.58, false);
        text(e, r.origin.x + (cell - text_w(e, &f)) / 2.0, r.origin.y + cell * 0.13, &f, TEXT, 1.0, cell);
        hits.push(Hit { r, tag, kind: HitKind::Value(i as f64) });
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
        Ctl::Status { text: t, tone } => {
            let c = tone.color();
            let dot = NSBezierPath::bezierPathWithOvalInRect(nsrect(x, cy - 3.5, 7.0, 7.0));
            if *tone == Tone::Quiet {
                stroke_path(&NSBezierPath::bezierPathWithOvalInRect(nsrect(x + 0.5, cy - 3.0, 6.0, 6.0)), c, 1.0, 1.0);
            } else {
                fill_path(&dot, c, 1.0);
            }
            let fg = if *tone == Tone::Quiet { MUTED } else { c };
            text(t, x + 13.0, cy - 8.0, &sans(12.0, true), fg, 1.0, 200.0);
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
        Ctl::Input { text, placeholder, tag, width } => {
            let r = nsrect(x, cy - 12.0, *width, 24.0);
            let p = rounded(r, 5.0);
            fill_path(&p, CTL, 1.0);
            stroke_path(&p, CTL_LINE, 1.0, 1.0);
            hits.push(Hit { r, tag: *tag, kind: HitKind::Input { text: text.clone(), placeholder: placeholder.clone() } });
        }
        Ctl::Emoji { items, selected, tag } => emoji_row(items, *selected, *tag, x, cy, 28.0, hits),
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
