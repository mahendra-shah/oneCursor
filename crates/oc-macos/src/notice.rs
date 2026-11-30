//! A short message pinned beside a screen edge ("Chrome has a password field
//! active…"), shown where the pointer was refused and gone after a few seconds.
//! It never takes focus or mouse events.

use crate::ffi::*;
use crate::paint::{self, attrs, fill_path, nsrect, rounded, sans, stroke_path, Font, AMBER, LINE, TEXT, TEXT2};
use objc2::rc::Retained;
use objc2::{define_class, msg_send, DefinedClass, MainThreadOnly};
use objc2_app_kit::{NSBackingStoreType, NSColor, NSStringDrawing, NSView, NSWindow, NSWindowCollectionBehavior, NSWindowStyleMask};
use objc2_foundation::{MainThreadMarker, NSRect, NSSize};
use oc_engine::{Point, Rect, Side};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const WIDTH: f64 = 330.0;
const PAD: f64 = 14.0;
/// Gap between the panel and the screen edge it points at.
const INSET: f64 = 18.0;
const GAP: f64 = 4.0;

fn title_font() -> Font {
    sans(13.0, true)
}

fn body_font() -> Font {
    sans(12.0, false)
}

/// Height `s` needs when wrapped to `w` points.
fn wrapped_h(s: &str, f: &Font, w: f64) -> f64 {
    let r: NSRect = unsafe {
        msg_send![&*paint::ns(s), boundingRectWithSize: NSSize::new(w, 1000.0), options: 1usize, attributes: &*attrs(f, TEXT, 1.0)]
    };
    r.size.height.ceil()
}

pub struct NoticeIvars {
    text: RefCell<(String, String)>,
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
            let panel = rounded(nsrect(0.5, 0.5, w - 1.0, h - 1.0), 10.0);
            fill_path(&panel, 0x161616, 0.97);
            stroke_path(&panel, LINE, 1.0, 1.0);
            // The amber tick sits on the side facing the edge that refused the pointer.
            let bar = match self.ivars().side.get() {
                Side::Right => nsrect(w - 4.0, 12.0, 2.0, h - 24.0),
                Side::Left => nsrect(2.0, 12.0, 2.0, h - 24.0),
                Side::Top => nsrect(12.0, 2.0, w - 24.0, 2.0),
                Side::Bottom => nsrect(12.0, h - 4.0, w - 24.0, 2.0),
            };
            fill_path(&rounded(bar, 1.0), AMBER, 1.0);
            let (title, body) = &*self.ivars().text.borrow();
            let tw = w - 2.0 * PAD;
            let th = wrapped_h(title, &title_font(), tw);
            let bh = wrapped_h(body, &body_font(), tw);
            unsafe {
                paint::ns(title).drawInRect_withAttributes(nsrect(PAD, PAD, tw, th), Some(&attrs(&title_font(), TEXT, 1.0)));
                paint::ns(body).drawInRect_withAttributes(nsrect(PAD, PAD + th + GAP, tw, bh), Some(&attrs(&body_font(), TEXT2, 1.0)));
            }
        }
    }
);

/// One reusable notice window.
pub struct Notice {
    window: Retained<NSWindow>,
    view: Retained<NoticeView>,
    /// Bumped on every show, so an older hide timer leaves a newer notice alone.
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
        let ivars = NoticeIvars { text: RefCell::new((String::new(), String::new())), side: Cell::new(Side::Right) };
        let view: Retained<NoticeView> = unsafe { msg_send![super(NoticeView::alloc(mtm).set_ivars(ivars)), initWithFrame: frame] };
        window.setContentView(Some(&view));
        Self { window, view, generation: Rc::new(Cell::new(0)) }
    }

    /// Show `title` / `body` beside `side` of `display`, level with `at` (CoreGraphics
    /// global points), for `secs` seconds.
    pub fn show(&self, title: &str, body: &str, at: Point, display: Rect, side: Side, secs: f64) {
        *self.view.ivars().text.borrow_mut() = (title.to_string(), body.to_string());
        self.view.ivars().side.set(side);
        let tw = WIDTH - 2.0 * PAD;
        let h = (PAD + wrapped_h(title, &title_font(), tw) + GAP + wrapped_h(body, &body_font(), tw) + PAD).ceil();
        let clamp = |v: f64, lo: f64, hi: f64| v.max(lo).min(hi.max(lo));
        // Top-left in CoreGraphics coordinates (y down), kept on the display.
        let (x, y) = match side {
            Side::Right => (display.max_x() - INSET - WIDTH, at.y - h / 2.0),
            Side::Left => (display.x + INSET, at.y - h / 2.0),
            Side::Top => (at.x - WIDTH / 2.0, display.y + INSET),
            Side::Bottom => (at.x - WIDTH / 2.0, display.max_y() - INSET - h),
        };
        let x = clamp(x, display.x + 8.0, display.max_x() - 8.0 - WIDTH);
        let y = clamp(y, display.y + 30.0, display.max_y() - 8.0 - h);
        let primary_h = unsafe { CGDisplayBounds(CGMainDisplayID()).size.height };
        self.window.setFrame_display(nsrect(x, primary_h - (y + h), WIDTH, h), false);
        self.view.setNeedsDisplay(true);
        self.window.setAlphaValue(1.0);
        self.window.orderFrontRegardless();

        let g = self.generation.get() + 1;
        self.generation.set(g);
        // Fade out over 0.3 s once the time is up.
        for step in 1..=6 {
            let (window, generation) = (self.window.clone(), self.generation.clone());
            crate::runloop::after(secs + step as f64 * 0.05, move || {
                if generation.get() != g {
                    return;
                }
                if step == 6 {
                    window.orderOut(None);
                } else {
                    window.setAlphaValue(1.0 - step as f64 / 6.0);
                }
            });
        }
    }

    /// Render the notice for `side` to a PNG at 2× (for checks; nothing is shown).
    #[doc(hidden)]
    pub fn write_png(&self, title: &str, body: &str, side: Side, path: &str) -> bool {
        let d = Rect::new(0.0, 0.0, 800.0, 600.0);
        self.show(title, body, Point::new(800.0, 300.0), d, side, 0.0);
        self.hide();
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
