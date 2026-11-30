//! Crossing feedback: the five transition animations from the EdgeWrap playground,
//! plus a sound and a trackpad haptic.
//!
//! Rendering mirrors the playground's Canvas 2D code through a thin CoreGraphics
//! wrapper (`Canvas`): plus-lighter blending, shadow glows, linear and radial
//! gradients, and transforms. Each screen edge gets one click-through overlay
//! window spanning the whole edge; effects are drawn in the canonical edge frame
//! from `fx` (edge at `x = edge_x`, `inward` into the screen, `y` along the edge).
//! Top/bottom edges reuse the same drawing code by swapping axes.
//!
//! As in the playground, the screen being *left* shows the subtler exit variant
//! and the screen being *entered* shows the full effect, and every crossing
//! flashes the seam. The seam also glows as the pointer approaches a device edge.

use crate::ffi::*;
use crate::fx::{clamp, ease_out_cubic, ease_out_expo, union, Effect, Kind, Rect4, Rng, SeamFlash, Spawn};
pub use crate::fx::Style;
use crate::runloop::{Timer, TimerHandle};
use objc2::encode::{Encoding, RefEncode};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{class, define_class, msg_send, DefinedClass, MainThreadOnly};
use objc2_app_kit::{
    NSBackingStoreType, NSColor, NSHapticFeedbackManager, NSHapticFeedbackPattern, NSHapticFeedbackPerformanceTime,
    NSHapticFeedbackPerformer, NSSound, NSView, NSWindow, NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSSize, NSString};
use oc_engine::{Point, Rect, Side};
use std::cell::{Cell, RefCell};
use std::f64::consts::PI;
use std::rc::Rc;
use std::time::Instant;

const WHITE: [f64; 3] = [1.0, 1.0, 1.0];
/// How far into the screen an edge window reaches (sparks travel furthest).
const DEPTH: f64 = 460.0;

/// The user's animation choice.
#[derive(Clone, Copy, Debug)]
pub struct Look {
    pub style: Style,
    /// Accent colour, sRGB 0..=1.
    pub rgb: [f64; 3],
    /// Scale setting (0.5–2.0).
    pub intensity: f64,
}

// --------------------------------------------------------------------------
// Canvas: a Canvas-2D-like wrapper over the current CoreGraphics context.
// --------------------------------------------------------------------------

#[repr(C)]
struct OpaqueCGContext {
    _priv: [u8; 0],
}

// SAFETY: matches `CGContextRef` = `struct CGContext *`.
unsafe impl RefEncode for OpaqueCGContext {
    const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("CGContext", &[]));
}

/// (location 0..=1, rgb, alpha)
type Stop = (f64, [f64; 3], f64);

struct Canvas {
    c: CGContextRef,
    space: CGColorSpaceRef,
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe { CGColorSpaceRelease(self.space) }
    }
}

fn pt(x: f64, y: f64) -> CGPoint {
    CGPoint { x, y }
}

impl Canvas {
    fn current() -> Option<Canvas> {
        unsafe {
            let gc: Option<Retained<AnyObject>> = msg_send![class!(NSGraphicsContext), currentContext];
            let gc = gc?;
            let c: *mut OpaqueCGContext = msg_send![&*gc, CGContext];
            if c.is_null() {
                return None;
            }
            Some(Canvas { c: c as CGContextRef, space: CGColorSpaceCreateWithName(kCGColorSpaceSRGB) })
        }
    }

    fn save(&self) {
        unsafe { CGContextSaveGState(self.c) }
    }
    fn restore(&self) {
        unsafe { CGContextRestoreGState(self.c) }
    }
    fn translate(&self, x: f64, y: f64) {
        unsafe { CGContextTranslateCTM(self.c, x, y) }
    }
    fn scale(&self, sx: f64, sy: f64) {
        unsafe { CGContextScaleCTM(self.c, sx, sy) }
    }
    fn swap_axes(&self) {
        unsafe { CGContextConcatCTM(self.c, CGAffineTransform { a: 0.0, b: 1.0, c: 1.0, d: 0.0, tx: 0.0, ty: 0.0 }) }
    }
    fn clear(&self, r: NSRect) {
        let rect = CGRect { origin: CGPoint { x: r.origin.x, y: r.origin.y }, size: CGSize { width: r.size.width, height: r.size.height } };
        unsafe { CGContextClearRect(self.c, rect) }
    }
    fn lighter(&self) {
        unsafe { CGContextSetBlendMode(self.c, kCGBlendModePlusLighter) }
    }
    fn round(&self) {
        unsafe {
            CGContextSetLineCap(self.c, kCGLineCapRound);
            CGContextSetLineJoin(self.c, kCGLineJoinRound);
        }
    }
    fn begin(&self) {
        unsafe { CGContextBeginPath(self.c) }
    }
    fn move_to(&self, x: f64, y: f64) {
        unsafe { CGContextMoveToPoint(self.c, x, y) }
    }
    fn line_to(&self, x: f64, y: f64) {
        unsafe { CGContextAddLineToPoint(self.c, x, y) }
    }
    #[allow(clippy::too_many_arguments)]
    fn curve_to(&self, c1x: f64, c1y: f64, c2x: f64, c2y: f64, x: f64, y: f64) {
        unsafe { CGContextAddCurveToPoint(self.c, c1x, c1y, c2x, c2y, x, y) }
    }
    fn arc(&self, x: f64, y: f64, r: f64, a0: f64, a1: f64) {
        unsafe { CGContextAddArc(self.c, x, y, r, a0, a1, 0) }
    }
    fn close(&self) {
        unsafe { CGContextClosePath(self.c) }
    }
    fn circle(&self, x: f64, y: f64, r: f64) {
        self.begin();
        self.arc(x, y, r, 0.0, 2.0 * PI);
    }
    fn fill(&self, rgb: [f64; 3], a: f64) {
        unsafe {
            CGContextSetRGBFillColor(self.c, rgb[0], rgb[1], rgb[2], clamp(a, 0.0, 1.0));
            CGContextFillPath(self.c);
        }
    }
    fn stroke(&self, rgb: [f64; 3], a: f64, width: f64) {
        unsafe {
            CGContextSetRGBStrokeColor(self.c, rgb[0], rgb[1], rgb[2], clamp(a, 0.0, 1.0));
            CGContextSetLineWidth(self.c, width);
            CGContextStrokePath(self.c);
        }
    }
    fn gradient(&self, stops: &[Stop]) -> CGGradientRef {
        let comps: Vec<f64> = stops.iter().flat_map(|(_, c, a)| [c[0], c[1], c[2], clamp(*a, 0.0, 1.0)]).collect();
        let locs: Vec<f64> = stops.iter().map(|s| s.0).collect();
        unsafe { CGGradientCreateWithColorComponents(self.space, comps.as_ptr(), locs.as_ptr(), stops.len()) }
    }
    /// Radial gradient from the centre out to `r` (like filling an arc with a radial gradient).
    fn radial(&self, x: f64, y: f64, r: f64, stops: &[Stop]) {
        if r <= 0.0 {
            return;
        }
        unsafe {
            let g = self.gradient(stops);
            CGContextDrawRadialGradient(self.c, g, pt(x, y), 0.0, pt(x, y), r, 0);
            CGGradientRelease(g);
        }
    }
    /// Stroke the current path with a linear gradient (Canvas `strokeStyle = gradient`).
    fn stroke_linear(&self, width: f64, p0: (f64, f64), p1: (f64, f64), stops: &[Stop]) {
        unsafe {
            self.save();
            CGContextSetLineWidth(self.c, width);
            CGContextReplacePathWithStrokedPath(self.c);
            CGContextClip(self.c);
            let g = self.gradient(stops);
            CGContextDrawLinearGradient(self.c, g, pt(p0.0, p0.1), pt(p1.0, p1.1), 3);
            CGGradientRelease(g);
            self.restore();
        }
    }
    /// Fill the current path with a linear gradient.
    fn fill_linear(&self, p0: (f64, f64), p1: (f64, f64), stops: &[Stop]) {
        unsafe {
            self.save();
            CGContextClip(self.c);
            let g = self.gradient(stops);
            CGContextDrawLinearGradient(self.c, g, pt(p0.0, p0.1), pt(p1.0, p1.1), 3);
            CGGradientRelease(g);
            self.restore();
        }
    }
    /// Stroke `path` with a soft glow: three wider, fainter passes approximate a
    /// Gaussian shadow of radius `blur` without the CPU blur convolution (which was
    /// the single largest drawing cost), then the crisp core stroke on top.
    fn glow_stroke(&self, path: &dyn Fn(), glow: ([f64; 3], f64, f64), core: ([f64; 3], f64, f64)) {
        let (grgb, ga, blur) = glow;
        let (crgb, ca, width) = core;
        self.round();
        for (spread, alpha) in [(1.6, 0.10), (0.95, 0.17), (0.45, 0.26)] {
            path();
            self.stroke(grgb, ga * alpha, width + blur * spread);
        }
        path();
        self.stroke(crgb, ca, width);
    }

    /// A straight line stroked with a gradient along it.
    fn gradient_line(&self, width: f64, p0: (f64, f64), p1: (f64, f64), stops: &[Stop]) {
        self.begin();
        self.move_to(p0.0, p0.1);
        self.line_to(p1.0, p1.1);
        self.stroke_linear(width, p0, p1, stops);
    }
}

// --------------------------------------------------------------------------
// Renderers — ports of the playground's draw functions.
// --------------------------------------------------------------------------

fn by_exit(fx: &Effect, exit: f64, entry: f64) -> f64 {
    if fx.is_exit { exit } else { entry }
}

/// PRESET 1: Portal Glow — soft elliptical light bloom + glowing bezel filament.
fn draw_portal_glow(c: &Canvas, fx: &Effect, t: f64) {
    let ease = ease_out_expo(t);
    let fade = (1.0 - t).powf(1.55);
    let depth = by_exit(fx, 58.0, 118.0) * (0.7 + fx.vel_norm * 0.4) * fx.scale * (0.45 + 0.55 * ease);
    let spread_y = by_exit(fx, 92.0, 168.0) * (0.75 + fx.vel_norm * 0.32) * fx.scale * (0.5 + 0.5 * ease);

    c.save();
    c.translate(fx.edge_x, fx.y);
    c.scale(depth / spread_y, 1.0);
    c.radial(
        0.0,
        0.0,
        spread_y,
        &[
            (0.0, WHITE, by_exit(fx, 0.35, 0.72) * fade),
            (0.22, fx.rgb, by_exit(fx, 0.42, 0.78) * fade),
            (0.58, fx.rgb, by_exit(fx, 0.14, 0.26) * fade),
            (1.0, fx.rgb, 0.0),
        ],
    );
    c.restore();

    let fl = spread_y * (0.85 + 0.3 * ease);
    let x = fx.edge_x + fx.inward;
    let a = by_exit(fx, 0.45, 0.9) * fade;
    c.gradient_line(
        by_exit(fx, 3.0, 5.0) * fx.scale.min(1.5),
        (x, fx.y - fl),
        (x, fx.y + fl),
        &[
            (0.0, fx.rgb, 0.0),
            (0.35, fx.rgb, a),
            (0.5, WHITE, by_exit(fx, 0.6, 1.0) * fade),
            (0.65, fx.rgb, a),
            (1.0, fx.rgb, 0.0),
        ],
    );
}

/// PRESET 2: Elastic Membrane — spring-driven bezier membrane snapping back.
fn draw_elastic_membrane(c: &Canvas, fx: &Effect, t: f64) {
    let Kind::Membrane { displacement, span, .. } = fx.kind else { return };
    let fade = if t < 0.72 { 1.0 } else { 1.0 - (t - 0.72) / 0.28 };
    let tip_x = fx.edge_x + fx.inward * displacement;
    let half = span * (1.0 - t * 0.22);
    let (top, bot) = (fx.y - half, fx.y + half);
    let ctrl = half * 0.48;
    let path = || {
        c.begin();
        c.move_to(fx.edge_x, top);
        c.curve_to(fx.edge_x, top + ctrl, tip_x, fx.y - ctrl * 0.62, tip_x, fx.y);
        c.curve_to(tip_x, fx.y + ctrl * 0.62, fx.edge_x, bot - ctrl, fx.edge_x, bot);
    };

    if (tip_x - fx.edge_x).abs() > 0.5 {
        path();
        c.close();
        c.fill_linear(
            (fx.edge_x, fx.y),
            (tip_x, fx.y),
            &[(0.0, fx.rgb, 0.34 * fade), (0.65, fx.rgb, 0.16 * fade), (1.0, WHITE, 0.42 * fade)],
        );
    }

    c.glow_stroke(&path, (fx.rgb, 0.9 * fade, 16.0 * fx.scale), (WHITE, 0.85 * fade, by_exit(fx, 1.8, 2.6) * fx.scale.min(1.4)));

    if !fx.is_exit && displacement.abs() > 4.0 {
        c.circle(tip_x, fx.y, 3.2 * fx.scale.min(1.4));
        c.fill(WHITE, 0.9 * fade);
    }
}

/// PRESET 3: Velocity Sparks — impact flare + directional particles and streaks.
fn draw_velocity_sparks(c: &Canvas, fx: &Effect, t: f64) {
    let Kind::Sparks { particles } = &fx.kind else { return };
    if t < 0.35 {
        let fa = (1.0 - t / 0.35) * by_exit(fx, 0.35, 0.72);
        let r = (28.0 + t * 50.0) * fx.scale;
        c.radial(fx.edge_x, fx.y, r, &[(0.0, WHITE, fa), (0.35, fx.rgb, fa * 0.8), (1.0, fx.rgb, 0.0)]);
    }
    c.round();
    for p in particles.iter().filter(|p| p.life > 0.0) {
        let alpha = clamp(p.life / p.max_life, 0.0, 1.0) * p.brightness;
        if p.streak {
            let tail = (p.x - p.vx * 0.045, p.y - p.vy * 0.045);
            c.gradient_line(
                p.size * 0.9,
                tail,
                (p.x, p.y),
                &[(0.0, fx.rgb, 0.0), (0.6, fx.rgb, alpha * 0.85), (1.0, WHITE, alpha)],
            );
        } else {
            c.circle(p.x, p.y, p.size * 1.9);
            c.fill(fx.rgb, alpha * 0.55);
            c.circle(p.x, p.y, p.size * 0.75);
            c.fill(WHITE, alpha);
        }
    }
}

/// PRESET 4: Sonar Ripple — staggered semicircular rings + directional chevron.
fn draw_sonar_ripple(c: &Canvas, fx: &Effect, t: f64) {
    let Kind::Sonar { rings, max_radius } = fx.kind else { return };
    let (start, end) = if fx.inward > 0.0 { (-PI * 0.5, PI * 0.5) } else { (PI * 0.5, PI * 1.5) };
    for i in 0..rings {
        let delay = i as f64 * 0.14;
        let lt = clamp((t - delay) / (1.0 - delay), 0.0, 1.0);
        if lt <= 0.0 || lt >= 1.0 {
            continue;
        }
        let radius = 6.0 + max_radius * ease_out_cubic(lt) * (1.0 - i as f64 * 0.12);
        let alpha = (1.0 - lt).powf(1.35) * by_exit(fx, 0.55, 0.95);
        let (rgb, a, w) = if i == 0 { (WHITE, alpha * 0.85, 2.2) } else { (fx.rgb, alpha, 1.5) };
        let ring = || {
            c.begin();
            c.arc(fx.edge_x, fx.y, radius, start, end);
        };
        c.glow_stroke(&ring, (fx.rgb, alpha * 0.8, 10.0 * fx.scale), (rgb, a, w * fx.scale.min(1.4) * (1.0 - lt * 0.4)));
    }
    if !fx.is_exit && t < 0.78 {
        let ct = t / 0.78;
        let alpha = (ct * PI).sin() * 0.95;
        let travel = (16.0 + 48.0 * ease_out_cubic(ct)) * fx.scale;
        let chev = 9.0 * fx.scale.min(1.45);
        let cx = fx.edge_x + fx.inward * travel;
        let chevron = || {
            c.begin();
            c.move_to(cx - fx.inward * chev, fx.y - chev);
            c.line_to(cx, fx.y);
            c.line_to(cx - fx.inward * chev, fx.y + chev);
        };
        c.glow_stroke(&chevron, (fx.rgb, alpha, 12.0), (WHITE, alpha, 2.2 * fx.scale.min(1.35)));
    }
}

/// PRESET 5: Edge Laser Sweep — chromatic bezel bar shooting both ways + core flare.
fn draw_edge_laser_sweep(c: &Canvas, fx: &Effect, t: f64) {
    let Kind::Laser { max_spread } = fx.kind else { return };
    let fade = (1.0 - t).powf(1.25);
    let spread = max_spread * ease_out_expo(t);
    let bar = by_exit(fx, 3.5, 5.5) * fx.scale.min(1.5);
    let x_base = fx.edge_x + fx.inward * (bar * 0.5);
    let chroma = by_exit(fx, 1.5, 3.2) * (1.0 - t * 0.5) * fx.scale.min(1.4);
    let layers: [(f64, f64, [f64; 3], f64, f64); 4] = [
        (fx.inward * chroma, -2.0, [56.0 / 255.0, 189.0 / 255.0, 248.0 / 255.0], 0.65 * fade, bar * 0.7),
        (fx.inward * chroma * 1.6, 2.0, [232.0 / 255.0, 121.0 / 255.0, 249.0 / 255.0], 0.55 * fade, bar * 0.65),
        (0.0, 0.0, fx.rgb, 0.95 * fade, bar),
        (0.0, 0.0, WHITE, fade, bar * 0.42),
    ];
    for (dx, dy, rgb, a, w) in layers {
        let (y0, y1) = (fx.y - spread + dy, fx.y + spread + dy);
        c.gradient_line(
            w,
            (x_base + dx, y0),
            (x_base + dx, y1),
            &[(0.0, rgb, 0.0), (0.18, rgb, a * 0.85), (0.5, rgb, a), (0.82, rgb, a * 0.85), (1.0, rgb, 0.0)],
        );
    }
    if t < 0.65 {
        let ff = (1.0 - t / 0.65).powf(1.4);
        let bw = by_exit(fx, 26.0, 58.0) * fx.scale;
        let bh = by_exit(fx, 16.0, 30.0) * fx.scale;
        c.save();
        c.translate(fx.edge_x, fx.y);
        c.scale(bw / bh, 1.0);
        c.radial(0.0, 0.0, bh, &[(0.0, WHITE, ff), (0.35, fx.rgb, ff * 0.7), (1.0, fx.rgb, 0.0)]);
        c.restore();
    }
}

fn draw_effect(c: &Canvas, fx: &Effect) {
    let t = fx.t();
    c.save();
    c.lighter();
    match fx.kind {
        Kind::Portal => draw_portal_glow(c, fx, t),
        Kind::Membrane { .. } => draw_elastic_membrane(c, fx, t),
        Kind::Sparks { .. } => draw_velocity_sparks(c, fx, t),
        Kind::Sonar { .. } => draw_sonar_ripple(c, fx, t),
        Kind::Laser { .. } => draw_edge_laser_sweep(c, fx, t),
    }
    c.restore();
}

/// Crossing flash on the seam (the screen edge).
fn draw_seam_flash(c: &Canvas, sf: &SeamFlash, seam_x: f64) {
    let t = sf.t();
    let fade = (1.0 - t).powf(1.5);
    let span = (60.0 + 130.0 * ease_out_expo(t)) * sf.scale;
    c.gradient_line(
        4.0 * sf.scale.min(1.4),
        (seam_x, sf.y - span),
        (seam_x, sf.y + span),
        &[
            (0.0, sf.rgb, 0.0),
            (0.42, sf.rgb, 0.85 * fade),
            (0.5, WHITE, fade),
            (0.58, sf.rgb, 0.85 * fade),
            (1.0, sf.rgb, 0.0),
        ],
    );
}

/// The seam brightens as the pointer approaches a device edge.
fn draw_proximity(c: &Canvas, seam_x: f64, y: f64, prox: f64, rgb: [f64; 3]) {
    let h = 75.0 + prox * 65.0;
    c.gradient_line(
        3.0 + prox * 3.0,
        (seam_x, y - h),
        (seam_x, y + h),
        &[(0.0, rgb, 0.0), (0.5, rgb, prox * 0.65), (1.0, rgb, 0.0)],
    );
}

// --------------------------------------------------------------------------
// Edge overlay windows
// --------------------------------------------------------------------------

/// Canonical frame for a side: where the edge is and which way is inward.
fn edge_frame(side: Side) -> (f64, f64) {
    match side {
        Side::Left | Side::Bottom => (0.0, 1.0),
        Side::Right | Side::Top => (DEPTH, -1.0),
    }
}

fn side_index(side: Side) -> usize {
    match side {
        Side::Right => 0,
        Side::Left => 1,
        Side::Top => 2,
        Side::Bottom => 3,
    }
}

#[derive(Default)]
struct EdgeState {
    display: Option<Rect>,
    effects: Vec<Effect>,
    flashes: Vec<SeamFlash>,
    /// (y along the edge, proximity 0..=1, colour)
    prox: Option<(f64, f64, [f64; 3])>,
    /// Area drawn last frame (so it gets cleared too), canonical [x0, x1, y0, y1].
    last_rect: Option<Rect4>,
}

impl EdgeState {
    fn active(&self) -> bool {
        !self.effects.is_empty() || !self.flashes.is_empty() || self.prox.is_some()
    }

    /// Union of everything drawn this frame (tight per-effect boxes).
    fn bounds(&self, seam_x: f64) -> Option<Rect4> {
        let effects = self.effects.iter().map(Effect::extent);
        let flashes = self.flashes.iter().map(|f| f.extent(seam_x));
        let prox = self.prox.map(|(y, _, _)| [seam_x - 12.0, seam_x + 12.0, y - 150.0, y + 150.0]);
        effects.chain(flashes).chain(prox).reduce(union)
    }
}

pub struct FxIvars {
    side: Cell<Side>,
    state: RefCell<EdgeState>,
}

define_class!(
    // SAFETY: NSView subclass that only overrides drawing; no Drop impl.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "OCCrossingFxView"]
    #[ivars = FxIvars]
    pub struct FxView;

    impl FxView {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, dirty: NSRect) {
            let Some(c) = Canvas::current() else { return };
            c.clear(dirty);
            let side = self.ivars().side.get();
            let (edge_x, inward) = edge_frame(side);
            let seam_x = edge_x + inward * 2.0;
            let st = self.ivars().state.borrow();
            c.save();
            if matches!(side, Side::Top | Side::Bottom) {
                c.swap_axes();
            }
            c.save();
            c.lighter();
            if let Some((y, prox, rgb)) = st.prox {
                draw_proximity(&c, seam_x, y, prox, rgb);
            }
            for f in &st.flashes {
                draw_seam_flash(&c, f, seam_x);
            }
            c.restore();
            for e in &st.effects {
                draw_effect(&c, e);
            }
            c.restore();
        }
    }
);

impl FxView {
    fn new(mtm: MainThreadMarker, side: Side, frame: NSRect) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(FxIvars { side: Cell::new(side), state: RefCell::new(EdgeState::default()) });
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }

    /// Request a redraw of a canonical [x0, x1, y0, y1] box (axes swapped for top/bottom).
    fn invalidate(&self, r: Rect4) {
        let [x0, x1, y0, y1] = r;
        let rect = match self.ivars().side.get() {
            Side::Left | Side::Right => NSRect::new(NSPoint::new(x0, y0), NSSize::new(x1 - x0, y1 - y0)),
            Side::Top | Side::Bottom => NSRect::new(NSPoint::new(y0, x0), NSSize::new(y1 - y0, x1 - x0)),
        };
        self.setNeedsDisplayInRect(rect);
    }
}

struct EdgeWin {
    window: Retained<NSWindow>,
    view: Retained<FxView>,
    visible: Cell<bool>,
    /// When the window last went idle (hidden); it is destroyed after `RELEASE_AFTER`.
    idle_since: Cell<Option<Instant>>,
}

/// Idle overlay windows are closed after this long, freeing their backing buffers
/// (tens of MB on Retina); they are recreated on the next crossing.
const RELEASE_AFTER: f64 = 3.0;

/// Close and drop every edge window that has been idle for `RELEASE_AFTER`.
fn release_idle(edges: &Edges) {
    for slot in edges.borrow_mut().iter_mut() {
        let expired = slot.as_ref().is_some_and(|w| {
            !w.visible.get() && w.idle_since.get().is_some_and(|t| t.elapsed().as_secs_f64() >= RELEASE_AFTER)
        });
        if expired {
            if let Some(w) = slot.take() {
                w.window.close();
            }
        }
    }
}

type Edges = Rc<RefCell<[Option<EdgeWin>; 4]>>;

/// Plays crossing effects in per-edge overlay windows.
pub struct Animator {
    mtm: MainThreadMarker,
    edges: Edges,
    rng: RefCell<Rng>,
    last_tick: Rc<Cell<Instant>>,
    running: Rc<Cell<bool>>,
    frames: TimerHandle,
    _timer: Timer,
}

fn new_window(mtm: MainThreadMarker, side: Side) -> EdgeWin {
    let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(DEPTH, DEPTH));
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
    window.setHasShadow(false);
    window.setLevel(1000); // NSScreenSaverWindowLevel: above menus and full-screen apps
    window.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::Stationary
            | NSWindowCollectionBehavior::IgnoresCycle
            | NSWindowCollectionBehavior::FullScreenAuxiliary,
    );
    let view = FxView::new(mtm, side, frame);
    window.setContentView(Some(&view));
    EdgeWin { window, view, visible: Cell::new(false), idle_since: Cell::new(None) }
}

impl Animator {
    pub fn new(mtm: MainThreadMarker) -> Self {
        let edges: Edges = Rc::new(RefCell::new([None, None, None, None]));
        let last_tick = Rc::new(Cell::new(Instant::now()));
        let running = Rc::new(Cell::new(false));
        let handle: Rc<Cell<Option<TimerHandle>>> = Rc::new(Cell::new(None));
        let (e, l, r, h) = (edges.clone(), last_tick.clone(), running.clone(), handle.clone());
        let timer = Timer::new(1.0 / 60.0, true, move || {
            let now = Instant::now();
            let dt = (now - l.get()).as_secs_f64().min(0.05);
            l.set(now);
            let mut any = false;
            let mut went_idle = false;
            for w in e.borrow().iter().flatten() {
                let (active, band) = {
                    let mut st = w.view.ivars().state.borrow_mut();
                    st.effects.retain_mut(|fx| fx.step(dt));
                    st.flashes.retain_mut(|f| f.step(dt));
                    let (edge_x, inward) = edge_frame(w.view.ivars().side.get());
                    let now_rect = st.bounds(edge_x + inward * 2.0);
                    let prev = st.last_rect;
                    st.last_rect = now_rect;
                    let dirty = match (now_rect, prev) {
                        (Some(a), Some(b)) => Some(union(a, b)),
                        (a, b) => a.or(b),
                    };
                    (st.active(), dirty)
                };
                if let Some(r) = band {
                    w.view.invalidate(r);
                }
                if active {
                    any = true;
                } else if w.visible.get() {
                    w.window.orderOut(None);
                    w.visible.set(false);
                    w.idle_since.set(Some(Instant::now()));
                    went_idle = true;
                }
            }
            if went_idle {
                let edges = e.clone();
                crate::runloop::after(RELEASE_AFTER + 0.1, move || release_idle(&edges));
            }
            if !any {
                r.set(false);
                if let Some(h) = h.get() {
                    h.pause();
                }
            }
        });
        let frames = timer.handle();
        handle.set(Some(frames));
        let seed = Instant::now().elapsed().subsec_nanos() ^ 0x9E37_79B9;
        Self { mtm, edges, rng: RefCell::new(Rng::new(seed)), last_tick, running, frames, _timer: timer }
    }

    fn kick(&self) {
        if !self.running.get() {
            self.running.set(true);
            self.last_tick.set(Instant::now());
            self.frames.resume();
        }
    }

    /// Make sure the side's window exists and covers that edge of `display`.
    fn place(&self, side: Side, display: Rect) {
        let mut edges = self.edges.borrow_mut();
        let slot = &mut edges[side_index(side)];
        let w = slot.get_or_insert_with(|| new_window(self.mtm, side));
        let mut st = w.view.ivars().state.borrow_mut();
        if st.display == Some(display) {
            return;
        }
        st.display = Some(display);
        st.effects.clear();
        st.flashes.clear();
        st.last_rect = None;
        drop(st);
        let primary_h = unsafe { CGDisplayBounds(CGMainDisplayID()).size.height };
        let (x, y_cg, w_, h_) = match side {
            Side::Right => (display.max_x() - DEPTH, display.y, DEPTH, display.h),
            Side::Left => (display.x, display.y, DEPTH, display.h),
            Side::Top => (display.x, display.y, display.w, DEPTH),
            Side::Bottom => (display.x, display.max_y() - DEPTH, display.w, DEPTH),
        };
        let frame = NSRect::new(NSPoint::new(x, primary_h - (y_cg + h_)), NSSize::new(w_, h_));
        w.window.setFrame_display(frame, false);
    }

    fn show(&self, side: Side) {
        if let Some(w) = &self.edges.borrow()[side_index(side)]
            && !w.visible.get() {
                w.window.orderFrontRegardless();
                w.idle_since.set(None);
                w.visible.set(true);
            }
    }

    /// Canonical along-edge coordinate of a CoreGraphics point on `display`.
    fn along(side: Side, display: Rect, at: Point) -> f64 {
        match side {
            // Cocoa y grows upward from the window's bottom (= display bottom).
            Side::Left | Side::Right => display.max_y() - at.y,
            Side::Top | Side::Bottom => at.x - display.x,
        }
    }

    /// A crossing at `at` on `side` of `display`. `leaving` = the cursor is leaving
    /// this screen (exit variant); otherwise it is arriving (full effect).
    /// `speed` is the pointer speed in px/s.
    pub fn cross(&self, look: Look, at: Point, display: Rect, side: Side, leaving: bool, speed: f64) {
        self.place(side, display);
        let (edge_x, inward) = edge_frame(side);
        let y = Self::along(side, display, at);
        {
            let edges = self.edges.borrow();
            let Some(w) = &edges[side_index(side)] else { return };
            let mut st = w.view.ivars().state.borrow_mut();
            let spawn = Spawn {
                style: look.style,
                edge_x,
                y,
                inward,
                speed,
                is_exit: leaving,
                intensity: look.intensity,
                rgb: look.rgb,
            };
            st.effects.push(Effect::spawn(spawn, &mut self.rng.borrow_mut()));
            st.flashes.push(SeamFlash::new(y, look.intensity, look.rgb));
            let n = st.effects.len();
            if n > 8 {
                st.effects.drain(..n - 8);
            }
        }
        self.show(side);
        self.kick();
    }

    /// Just the seam flash at `at`: a crossing that was refused (no particles).
    pub fn flash(&self, look: Look, at: Point, display: Rect, side: Side) {
        self.place(side, display);
        let y = Self::along(side, display, at);
        {
            let edges = self.edges.borrow();
            let Some(w) = &edges[side_index(side)] else { return };
            w.view.ivars().state.borrow_mut().flashes.push(SeamFlash::new(y, look.intensity * 0.6, look.rgb));
        }
        self.show(side);
        self.kick();
    }

    /// Seam glow as the pointer nears a device edge: `Some((pointer, display, side,
    /// proximity 0..=1))`, or `None` to clear it everywhere.
    pub fn proximity(&self, near: Option<(Point, Rect, Side, f64)>, rgb: [f64; 3]) {
        if let Some((_, display, side, _)) = near {
            self.place(side, display);
        }
        let target = near.map(|(_, _, s, _)| side_index(s));
        let mut show = None;
        for (i, slot) in self.edges.borrow().iter().enumerate() {
            let Some(w) = slot else { continue };
            let mut st = w.view.ivars().state.borrow_mut();
            st.prox = match (target == Some(i), near) {
                (true, Some((at, display, side, prox))) => {
                    show = Some(side);
                    Some((Self::along(side, display, at), prox.clamp(0.0, 1.0), rgb))
                }
                _ => None,
            };
        }
        if let Some(side) = show {
            self.show(side);
        }
        self.kick();
    }
}

/// Play a system sound by name ("Pop", "Tink", "Bottle", ...).
pub fn play_sound(name: &str) {
    if let Some(s) = NSSound::soundNamed(&NSString::from_str(name)) {
        s.setVolume(0.45);
        s.play();
    }
}

/// A short haptic tap on a Force Touch trackpad (no-op on other hardware).
pub fn haptic() {
    let performer: Retained<ProtocolObject<dyn NSHapticFeedbackPerformer>> = NSHapticFeedbackManager::defaultPerformer();
    performer.performFeedbackPattern_performanceTime(
        NSHapticFeedbackPattern::LevelChange,
        NSHapticFeedbackPerformanceTime::Now,
    );
}
