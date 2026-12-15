//! Status cards pinned beside a screen edge: a device connected ("NONU · Connected ·
//! push through the right edge"), went away, or a crossing was held ("Chrome has a
//! password field active…"). A card sits next to the edge it is about, slides in
//! from that edge, and fades after a few seconds. It never takes focus or mouse events.

use crate::ffi::*;
use crate::paint::{self, attrs, fill_path, line, nsrect, rounded, sans, stroke_path, text_w, Font, AMBER, LINE, MUTED, OK, TEXT, TEXT2};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{class, define_class, msg_send, DefinedClass, MainThreadOnly};
use objc2_app_kit::{
    NSBackingStoreType, NSBezierPath, NSColor, NSStringDrawing, NSView, NSWindow, NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSSize};
use oc_engine::{Point, Rect, Side};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const WIDTH: f64 = 312.0;
const PAD: f64 = 14.0;
/// Gap between the card and the screen edge it points at.
const INSET: f64 = 18.0;
/// The device glyph's square.
const GLYPH: f64 = 34.0;
/// Hint row: edge arrow, text, key caps.
const HINT_H: f64 = 20.0;
const KEY: f64 = 18.0;
/// Slide distance and timings (seconds).
const SLIDE: f64 = 14.0;
const IN_SECS: f64 = 0.18;
const OUT_SECS: f64 = 0.2;
const FRAMES_IN: u32 = 10;
const FRAMES_OUT: u32 = 8;

/// The shape drawn in the card's glyph square.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Glyph {
    Phone,
    Tablet,
    Laptop,
    Screen,
    Unknown,
}

/// What the state pill says about the device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    /// Connected and usable.
    Good,
    /// Gone, nothing to do.
    Quiet,
    /// Needs a look: a new device, or a crossing held.
    Attention,
}

impl Tone {
    fn color(self) -> u32 {
        match self {
            Tone::Good => OK,
            Tone::Quiet => MUTED,
            Tone::Attention => AMBER,
        }
    }
}

/// Everything one card shows.
#[derive(Clone, Debug, PartialEq)]
pub struct Card {
    /// Device name, or a headline when there is no device.
    pub title: String,
    /// Text of the state pill ("Connected").
    pub state: String,
    pub tone: Tone,
    /// Device shape; `None` = a text card without the glyph square.
    pub glyph: Option<Glyph>,
    /// The user's symbol or emoji for the device, drawn instead of the shape.
    pub symbol: Option<String>,
    /// The device's colour in Arrange (glyph, edge tick); `None` = amber.
    pub color: Option<u32>,
    /// One line under the title ("Laptop or PC · right edge"), or a paragraph.
    pub detail: String,
    /// What to do next ("Push through the right edge").
    pub hint: Option<String>,
    /// Draw an arrow into the edge before the hint (the hint is about pushing through it).
    pub arrow: bool,
    /// Key caps after the hint (["⌃", "⌥", "3"]).
    pub keys: Vec<String>,
}

fn title_font() -> Font {
    sans(13.0, true)
}

fn detail_font() -> Font {
    sans(12.0, false)
}

fn pill_font() -> Font {
    sans(11.0, true)
}

/// Key caps: the system font draws ⌃ ⌥ ⌘ properly (a monospaced font shows ⌃ as a caret).
fn key_font() -> Font {
    sans(11.0, true)
}

/// Height `s` needs when wrapped to `w` points.
fn wrapped_h(s: &str, f: &Font, w: f64) -> f64 {
    if s.is_empty() {
        return 0.0;
    }
    let r: NSRect = unsafe {
        msg_send![&*paint::ns(s), boundingRectWithSize: NSSize::new(w, 1000.0), options: 1usize, attributes: &*attrs(f, TEXT, 1.0)]
    };
    r.size.height.ceil()
}

fn pill_w(card: &Card) -> f64 {
    (text_w(&card.state, &pill_font()) + 8.0 + 6.0 + 16.0).ceil()
}

fn has_glyph(card: &Card) -> bool {
    card.glyph.is_some() || card.symbol.is_some()
}

/// Where the text column starts.
fn text_x(card: &Card) -> f64 {
    if has_glyph(card) { PAD + GLYPH + 12.0 } else { PAD + 4.0 }
}

/// The card's laid-out parts (flipped coordinates, origin top-left).
struct Layout {
    h: f64,
    title: NSRect,
    detail: NSRect,
    /// Top of the hint row (below a hairline), if there is one.
    hint_y: Option<f64>,
}

fn layout(card: &Card) -> Layout {
    let x = text_x(card);
    let title_w = WIDTH - x - PAD - pill_w(card) - 8.0;
    // Headlines wrap (a held crossing names the app); device names are one line.
    let title_h = if has_glyph(card) { 17.0 } else { wrapped_h(&card.title, &title_font(), title_w).max(17.0) };
    let detail_y = PAD + title_h + 4.0;
    let detail_w = WIDTH - x - PAD;
    let dh = wrapped_h(&card.detail, &detail_font(), detail_w);
    let glyph_bottom = if has_glyph(card) { PAD + GLYPH } else { 0.0 };
    let header_bottom = (detail_y + dh).max(glyph_bottom);
    let (hint_y, h) = match &card.hint {
        Some(_) => {
            let y = header_bottom + 22.0;
            (Some(y), y + HINT_H + PAD - 2.0)
        }
        None => (None, header_bottom + PAD),
    };
    Layout { h: h.ceil(), title: nsrect(x, PAD, title_w, title_h), detail: nsrect(x, detail_y, detail_w, dh), hint_y }
}

/// Outline of a device in a `GLYPH`-sized square at (`x`, `y`).
fn draw_glyph(g: Glyph, x: f64, y: f64, c: u32) {
    let cx = x + GLYPH / 2.0;
    let cy = y + GLYPH / 2.0;
    let outline = |w: f64, h: f64, r: f64, dy: f64| {
        let p = rounded(nsrect(cx - w / 2.0, cy - h / 2.0 + dy, w, h), r);
        stroke_path(&p, c, 1.0, 1.5);
    };
    match g {
        Glyph::Phone => {
            outline(13.0, 22.0, 3.5, 0.0);
            line(cx - 2.5, cy - 8.0, cx + 2.5, cy - 8.0, c, 0.9, 1.5);
        }
        Glyph::Tablet => {
            outline(19.0, 24.0, 3.0, 0.0);
            fill_path(&rounded(nsrect(cx - 1.0, cy - 10.0, 2.0, 2.0), 1.0), c, 0.9);
        }
        Glyph::Laptop => {
            outline(21.0, 14.0, 2.0, -2.5);
            line(cx - 13.0, cy + 7.5, cx + 13.0, cy + 7.5, c, 1.0, 1.5);
        }
        Glyph::Screen => {
            outline(24.0, 15.0, 1.5, -2.5);
            line(cx - 5.0, cy + 8.5, cx + 5.0, cy + 8.5, c, 1.0, 1.5);
        }
        Glyph::Unknown => {
            let p = rounded(nsrect(cx - 8.0, cy - 11.0, 16.0, 22.0), 3.0);
            paint::dashed(&p, 2.5, 2.0);
            stroke_path(&p, c, 0.9, 1.5);
        }
    }
}

/// A short arrow running into a bar (the edge to push through), toward `side`,
/// centred on (`cx`, `cy`) in flipped coordinates.
fn draw_edge_arrow(side: Side, cx: f64, cy: f64, c: u32) {
    let (dx, dy) = match side {
        Side::Right => (1.0, 0.0),
        Side::Left => (-1.0, 0.0),
        Side::Top => (0.0, -1.0),
        Side::Bottom => (0.0, 1.0),
    };
    let (sx, sy, ex, ey) = (cx - dx * 6.0, cy - dy * 6.0, cx + dx * 4.0, cy + dy * 4.0);
    line(sx, sy, ex, ey, c, 1.0, 1.5);
    let (px, py) = (-dy, dx);
    line(ex, ey, ex - dx * 3.5 + px * 3.5, ey - dy * 3.5 + py * 3.5, c, 1.0, 1.5);
    line(ex, ey, ex - dx * 3.5 - px * 3.5, ey - dy * 3.5 - py * 3.5, c, 1.0, 1.5);
    let (bx, by) = (cx + dx * 7.0, cy + dy * 7.0);
    line(bx - px * 6.0, by - py * 6.0, bx + px * 6.0, by + py * 6.0, c, 1.0, 1.5);
}

pub struct NoticeIvars {
    card: RefCell<Card>,
    side: Cell<Side>,
}

define_class!(
    // SAFETY: NSView subclass that only overrides drawing; no Drop impl.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "OCNoticeView"]
    #[ivars = NoticeIvars]
    pub struct NoticeView;

    impl NoticeView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let b = self.bounds();
            let (w, h) = (b.size.width, b.size.height);
            let card = self.ivars().card.borrow();
            let side = self.ivars().side.get();
            let accent = card.color.unwrap_or(AMBER);
            let l = layout(&card);

            let panel = rounded(nsrect(0.5, 0.5, w - 1.0, h - 1.0), 12.0);
            fill_path(&panel, 0x161616, 0.97);
            stroke_path(&panel, LINE, 1.0, 1.0);
            // The tick, in the device's Arrange colour, faces the edge the card is about.
            let tick = match side {
                Side::Right => nsrect(w - 4.0, 14.0, 2.0, h - 28.0),
                Side::Left => nsrect(2.0, 14.0, 2.0, h - 28.0),
                Side::Top => nsrect(14.0, 2.0, w - 28.0, 2.0),
                Side::Bottom => nsrect(14.0, h - 4.0, w - 28.0, 2.0),
            };
            fill_path(&rounded(tick, 1.0), accent, 1.0);

            // Glyph square: the user's symbol, or the device's outline.
            if has_glyph(&card) {
                let sq = rounded(nsrect(PAD, PAD, GLYPH, GLYPH), 9.0);
                fill_path(&sq, accent, 0.12);
                stroke_path(&sq, accent, 0.35, 1.0);
                match (&card.symbol, card.glyph) {
                    (Some(sym), _) => {
                        let f = sans(18.0, false);
                        let tw = text_w(sym, &f);
                        paint::text(sym, PAD + (GLYPH - tw) / 2.0, PAD + 6.5, &f, TEXT, 1.0, GLYPH);
                    }
                    (None, Some(g)) => draw_glyph(g, PAD, PAD, accent),
                    (None, None) => {}
                }
            }

            // Title and state pill.
            if has_glyph(&card) {
                paint::text(&card.title, l.title.origin.x, PAD, &title_font(), TEXT, 1.0, l.title.size.width);
            } else {
                unsafe { paint::ns(&card.title).drawInRect_withAttributes(l.title, Some(&attrs(&title_font(), TEXT, 1.0))) };
            }
            let tone = card.tone.color();
            let pw = pill_w(&card);
            let px = w - PAD - pw;
            fill_path(&rounded(nsrect(px, PAD - 0.5, pw, 18.0), 9.0), tone, 0.14);
            fill_path(&NSBezierPath::bezierPathWithOvalInRect(nsrect(px + 8.0, PAD + 5.5, 6.0, 6.0)), tone, 1.0);
            paint::text(&card.state, px + 19.0, PAD + 1.5, &pill_font(), tone, 1.0, pw);

            // Detail: one line for devices, a paragraph for held crossings.
            unsafe {
                paint::ns(&card.detail).drawInRect_withAttributes(l.detail, Some(&attrs(&detail_font(), TEXT2, 1.0)));
            }

            // Hint row: hairline, arrow toward the edge, what to do, key caps.
            if let (Some(hint), Some(y)) = (&card.hint, l.hint_y) {
                line(PAD, y - 11.0, w - PAD, y - 11.0, LINE, 1.0, 1.0);
                let hx = if card.arrow {
                    draw_edge_arrow(side, PAD + 10.0, y + HINT_H / 2.0, accent);
                    PAD + 28.0
                } else {
                    text_x(&card)
                };
                let kf = key_font();
                let caps: Vec<f64> = card.keys.iter().map(|k| (text_w(k, &kf) + 10.0).max(KEY)).collect();
                let caps_w: f64 = caps.iter().sum::<f64>() + 3.0 * caps.len().saturating_sub(1) as f64;
                let hint_w = w - PAD - hx - if caps.is_empty() { 0.0 } else { caps_w + 10.0 };
                paint::text(hint, hx, y + 2.5, &detail_font(), TEXT, 1.0, hint_w);
                let mut kx = w - PAD - caps_w;
                for (k, cw) in card.keys.iter().zip(&caps) {
                    let cap = rounded(nsrect(kx, y + 1.0, *cw, KEY), 4.0);
                    fill_path(&cap, 0x232323, 1.0);
                    stroke_path(&cap, 0x3a3a3a, 1.0, 1.0);
                    let tw = text_w(k, &kf);
                    paint::text(k, kx + (cw - tw) / 2.0, y + 3.0, &kf, TEXT, 1.0, *cw);
                    kx += cw + 3.0;
                }
            }
        }
    }
);

pub(crate) fn reduce_motion() -> bool {
    // SAFETY: documented NSWorkspace accessibility property.
    unsafe {
        let ws: Retained<AnyObject> = msg_send![class!(NSWorkspace), sharedWorkspace];
        msg_send![&*ws, accessibilityDisplayShouldReduceMotion]
    }
}

/// Ease-out cubic.
fn ease_out(t: f64) -> f64 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3)
}

/// Offset toward the edge at `side` by `d` points, in AppKit coordinates (y up).
fn toward(side: Side, d: f64) -> (f64, f64) {
    match side {
        Side::Right => (d, 0.0),
        Side::Left => (-d, 0.0),
        Side::Top => (0.0, d),
        Side::Bottom => (0.0, -d),
    }
}

/// One reusable card window.
pub struct Notice {
    window: Retained<NSWindow>,
    view: Retained<NoticeView>,
    /// Bumped on every show and hide, so older timers leave a newer card alone.
    generation: Rc<Cell<u64>>,
}

impl Notice {
    pub fn new(mtm: MainThreadMarker) -> Self {
        let frame = nsrect(0.0, 0.0, WIDTH, 80.0);
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                frame,
                NSWindowStyleMask::Borderless,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        unsafe { window.setReleasedWhenClosed(false) };
        window.setOpaque(false);
        window.setBackgroundColor(Some(&NSColor::clearColor()));
        window.setIgnoresMouseEvents(true);
        window.setHasShadow(true);
        window.setLevel(1000); // above menus and full-screen apps, like the edge effects
        window.setColorSpace(Some(&objc2_app_kit::NSColorSpace::sRGBColorSpace()));
        window.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::Stationary
                | NSWindowCollectionBehavior::IgnoresCycle
                | NSWindowCollectionBehavior::FullScreenAuxiliary,
        );
        let blank = Card {
            title: String::new(),
            state: String::new(),
            tone: Tone::Quiet,
            glyph: None,
            symbol: None,
            color: None,
            detail: String::new(),
            hint: None,
            arrow: false,
            keys: Vec::new(),
        };
        let ivars = NoticeIvars { card: RefCell::new(blank), side: Cell::new(Side::Right) };
        let view: Retained<NoticeView> = unsafe { msg_send![super(NoticeView::alloc(mtm).set_ivars(ivars)), initWithFrame: frame] };
        window.setContentView(Some(&view));
        Self { window, view, generation: Rc::new(Cell::new(0)) }
    }

    /// The card for a held crossing (`title` / `body`).
    pub fn held_card(title: &str, body: &str) -> Card {
        Card {
            title: title.to_string(),
            state: "On hold".into(),
            tone: Tone::Attention,
            glyph: None,
            symbol: None,
            color: None,
            detail: body.to_string(),
            hint: None,
            arrow: false,
            keys: Vec::new(),
        }
    }

    /// A held-crossing message: `title` / `body` beside `side` of `display`, level
    /// with `at` (CoreGraphics global points), for `secs` seconds.
    pub fn show(&self, title: &str, body: &str, at: Point, display: Rect, side: Side, secs: f64) {
        self.show_card(&Self::held_card(title, body), at, display, side, secs);
    }

    /// Show `card` beside `side` of `display`, level with `at` (CoreGraphics global
    /// points), for `secs` seconds: it slides in from that edge and fades out.
    pub fn show_card(&self, card: &Card, at: Point, display: Rect, side: Side, secs: f64) {
        let was_visible = self.window.isVisible();
        *self.view.ivars().card.borrow_mut() = card.clone();
        self.view.ivars().side.set(side);
        let h = layout(card).h;
        let clamp = |v: f64, lo: f64, hi: f64| v.max(lo).min(hi.max(lo));
        // Top-left in CoreGraphics coordinates (y down), kept on the display.
        let (x, y) = match side {
            Side::Right => (display.max_x() - INSET - WIDTH, at.y - h / 2.0),
            Side::Left => (display.x + INSET, at.y - h / 2.0),
            Side::Top => (at.x - WIDTH / 2.0, display.y + INSET + 24.0),
            Side::Bottom => (at.x - WIDTH / 2.0, display.max_y() - INSET - h),
        };
        let x = clamp(x, display.x + 8.0, display.max_x() - 8.0 - WIDTH);
        let y = clamp(y, display.y + 30.0, display.max_y() - 8.0 - h);
        let primary_h = unsafe { CGDisplayBounds(CGMainDisplayID()).size.height };
        let home = nsrect(x, primary_h - (y + h), WIDTH, h);
        self.view.setNeedsDisplay(true);

        let g = self.generation.get() + 1;
        self.generation.set(g);
        let slide = if reduce_motion() || was_visible { 0.0 } else { SLIDE };
        let at_offset = move |d: f64| {
            let (dx, dy) = toward(side, d);
            NSRect::new(NSPoint::new(home.origin.x + dx, home.origin.y + dy), home.size)
        };
        if was_visible {
            // Already up (a newer message for the same place): update it in place.
            self.window.setFrame_display(home, true);
            self.window.setAlphaValue(1.0);
        } else {
            self.window.setFrame_display(at_offset(slide), false);
            self.window.setAlphaValue(0.0);
            self.window.orderFrontRegardless();
            for step in 1..=FRAMES_IN {
                let (window, generation) = (self.window.clone(), self.generation.clone());
                let t = step as f64 / FRAMES_IN as f64;
                let frame = at_offset(slide * (1.0 - ease_out(t)));
                crate::runloop::after(IN_SECS * t, move || {
                    if generation.get() == g {
                        window.setFrame_display(frame, false);
                        window.setAlphaValue(ease_out(t));
                    }
                });
            }
        }
        // Then out: fade, drifting a little back toward the edge.
        let drift = if reduce_motion() { 0.0 } else { 6.0 };
        for step in 1..=FRAMES_OUT {
            let (window, generation) = (self.window.clone(), self.generation.clone());
            let t = step as f64 / FRAMES_OUT as f64;
            let frame = at_offset(drift * t);
            crate::runloop::after(secs + OUT_SECS * t, move || {
                if generation.get() != g {
                    return;
                }
                if step == FRAMES_OUT {
                    window.orderOut(None);
                } else {
                    window.setFrame_display(frame, false);
                    window.setAlphaValue(1.0 - t);
                }
            });
        }
    }

    /// Render `card` for `side` to a PNG at 2× (for checks; nothing is shown).
    #[doc(hidden)]
    pub fn write_png(&self, card: &Card, side: Side, path: &str) -> bool {
        *self.view.ivars().card.borrow_mut() = card.clone();
        self.view.ivars().side.set(side);
        let h = layout(card).h;
        self.view.setFrame(nsrect(0.0, 0.0, WIDTH, h));
        let b = self.view.bounds();
        let Some(rep) = self.view.bitmapImageRepForCachingDisplayInRect(b) else { return false };
        self.view.cacheDisplayInRect_toBitmapImageRep(b, &rep);
        let data = unsafe { rep.representationUsingType_properties(objc2_app_kit::NSBitmapImageFileType::PNG, &objc2_foundation::NSDictionary::new()) };
        data.is_some_and(|d| std::fs::write(path, d.to_vec()).is_ok())
    }

    pub fn hide(&self) {
        self.generation.set(self.generation.get() + 1);
        self.window.orderOut(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn easing_starts_fast_and_lands_exactly() {
        assert_eq!(ease_out(0.0), 0.0);
        assert_eq!(ease_out(1.0), 1.0);
        assert!(ease_out(0.5) > 0.8, "most of the travel happens early");
        assert_eq!(ease_out(2.0), 1.0);
    }

    #[test]
    fn slides_come_from_the_edge_the_card_is_about() {
        // AppKit y grows upward: the top edge is +y.
        assert_eq!(toward(Side::Right, 10.0), (10.0, 0.0));
        assert_eq!(toward(Side::Left, 10.0), (-10.0, 0.0));
        assert_eq!(toward(Side::Top, 10.0), (0.0, 10.0));
        assert_eq!(toward(Side::Bottom, 10.0), (0.0, -10.0));
    }
}
