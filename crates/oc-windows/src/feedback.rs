//! Crossing feedback on Windows: the five transition animations from the EdgeWrap
//! playground (a port of `oc-macos/src/feedback.rs`), plus a sound.
//!
//! Rendering mirrors the Mac's Canvas-2D-style wrapper with Direct2D: additive
//! (plus-lighter) blending, layered-stroke glows, linear and radial gradients and
//! transforms. Each screen edge gets one layered, click-through, topmost overlay
//! window spanning the whole edge, `DEPTH` points deep. Every frame only the area
//! the effects touch (this frame's boxes ∪ last frame's) is redrawn: a software
//! Direct2D DC render target is bound to that rectangle of the window's 32-bit
//! premultiplied DIB, and `UpdateLayeredWindowIndirect` presents just that rectangle.
//!
//! Effects are modelled in the canonical edge frame from `fx`, in Mac points with
//! the Mac's y-up orientation (edge at `x = edge_x`, `inward` into the screen, `y`
//! along the edge). The render transform maps that frame to the window's physical
//! pixels: it scales by the monitor's scale factor (so an effect is as big as on a
//! Mac at the same density), flips y, and for top/bottom edges swaps the axes, so
//! the drawing code is the Mac's, unchanged.
//!
//! As on the Mac, the screen being *left* shows the subtler exit variant and the
//! screen being *entered* the full effect, every crossing flashes the seam, and the
//! seam glows as the pointer approaches a device edge.
//!
//! Everything runs on the thread that creates the `Animator`; frames are driven by
//! a timer on a message-only window, so that thread must pump messages.

pub use crate::fx::Style;
use crate::fx::{Effect, Kind, Rect4, Rng, SeamFlash, Spawn, clamp, ease_out_cubic, ease_out_expo, union};
use oc_engine::{Point, Rect, Side};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::f64::consts::PI;
use std::mem::ManuallyDrop;
use std::rc::{Rc, Weak};
use std::time::Instant;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_FILENAME, SND_NODEFAULT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, Interface, PCWSTR, w};
use windows_numerics::{Matrix3x2, Vector2};

const WHITE: [f64; 3] = [1.0, 1.0, 1.0];
/// How far into the screen an edge window reaches, in points (sparks travel furthest).
const DEPTH: f64 = 460.0;
/// Frame timer period. Win32 timers tick on the 15.6 ms system clock unless some
/// process raised the resolution; 15 ms lands on every tick (≈64 fps) either way.
const FRAME_MS: u32 = 15;
const FRAME_TIMER: usize = 1;
const RELEASE_TIMER: usize = 2;
/// Idle overlay windows are destroyed after this long, freeing their bitmaps
/// (several MB each on a high-resolution panel); they are recreated on the next crossing.
const RELEASE_AFTER: f64 = 3.0;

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
// Canvas: a Canvas-2D-like wrapper over a Direct2D render target.
// --------------------------------------------------------------------------

/// (location 0..=1, rgb, alpha)
type Stop = (f64, [f64; 3], f64);

/// Affine transform, row-vector convention like Direct2D: [m11, m12, m21, m22, dx, dy].
type Xf = [f64; 6];

/// `a` then `b`.
fn mul(a: Xf, b: Xf) -> Xf {
    [
        a[0] * b[0] + a[1] * b[2],
        a[0] * b[1] + a[1] * b[3],
        a[2] * b[0] + a[3] * b[2],
        a[2] * b[1] + a[3] * b[3],
        a[4] * b[0] + a[5] * b[2] + b[4],
        a[4] * b[1] + a[5] * b[3] + b[5],
    ]
}

fn apply(m: Xf, x: f64, y: f64) -> (f64, f64) {
    (x * m[0] + y * m[2] + m[4], x * m[1] + y * m[3] + m[5])
}

fn matrix(m: Xf) -> Matrix3x2 {
    Matrix3x2 { M11: m[0] as f32, M12: m[1] as f32, M21: m[2] as f32, M22: m[3] as f32, M31: m[4] as f32, M32: m[5] as f32 }
}

fn v(x: f64, y: f64) -> Vector2 {
    Vector2 { X: x as f32, Y: y as f32 }
}

fn color(rgb: [f64; 3], a: f64) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r: rgb[0] as f32, g: rgb[1] as f32, b: rgb[2] as f32, a: clamp(a, 0.0, 1.0) as f32 }
}

#[derive(Clone, Copy)]
enum Seg {
    Move(f64, f64),
    Line(f64, f64),
    Curve([f64; 6]),
    /// Centre, radius, start and end angle (counter-clockwise in the y-up frame, like CoreGraphics).
    Arc(f64, f64, f64, f64, f64),
    Close,
}

/// Gradient stops (position, r, g, b, alpha ÷ peak alpha), each ×1000.
type GradKey = Vec<[u16; 5]>;

/// A gradient's stops and the brushes made from them (reused, re-pointed per draw).
struct Gradient {
    stops: ID2D1GradientStopCollection,
    linear: Option<ID2D1LinearGradientBrush>,
    radial: Option<ID2D1RadialGradientBrush>,
}

struct Canvas<'a> {
    rt: &'a ID2D1RenderTarget,
    grads: &'a RefCell<HashMap<GradKey, Gradient>>,
    factory: &'a ID2D1Factory,
    round_style: &'a ID2D1StrokeStyle,
    solid: ID2D1SolidColorBrush,
    xf: Cell<Xf>,
    round: Cell<bool>,
    stack: RefCell<Vec<(Xf, bool)>>,
    path: RefCell<Vec<Seg>>,
}

impl Canvas<'_> {
    fn save(&self) {
        self.stack.borrow_mut().push((self.xf.get(), self.round.get()));
    }
    fn restore(&self) {
        if let Some((xf, round)) = self.stack.borrow_mut().pop() {
            self.xf.set(xf);
            self.round.set(round);
        }
    }
    fn translate(&self, x: f64, y: f64) {
        self.xf.set(mul([1.0, 0.0, 0.0, 1.0, x, y], self.xf.get()));
    }
    fn scale(&self, sx: f64, sy: f64) {
        self.xf.set(mul([sx, 0.0, 0.0, sy, 0.0, 0.0], self.xf.get()));
    }
    fn round(&self) {
        self.round.set(true);
    }
    fn begin(&self) {
        self.path.borrow_mut().clear();
    }
    fn move_to(&self, x: f64, y: f64) {
        self.path.borrow_mut().push(Seg::Move(x, y));
    }
    fn line_to(&self, x: f64, y: f64) {
        self.path.borrow_mut().push(Seg::Line(x, y));
    }
    fn curve_to(&self, c1x: f64, c1y: f64, c2x: f64, c2y: f64, x: f64, y: f64) {
        self.path.borrow_mut().push(Seg::Curve([c1x, c1y, c2x, c2y, x, y]));
    }
    fn arc(&self, x: f64, y: f64, r: f64, a0: f64, a1: f64) {
        self.path.borrow_mut().push(Seg::Arc(x, y, r, a0, a1));
    }
    fn close(&self) {
        self.path.borrow_mut().push(Seg::Close);
    }
    fn circle(&self, x: f64, y: f64, r: f64) {
        self.begin();
        self.arc(x, y, r, 0.0, 2.0 * PI);
    }

    fn sync(&self) {
        unsafe { self.rt.SetTransform(&matrix(self.xf.get())) };
    }
    fn style(&self) -> Option<&ID2D1StrokeStyle> {
        self.round.get().then_some(self.round_style)
    }
    /// The current path when it is exactly one full circle: (x, y, r).
    fn as_circle(&self) -> Option<(f64, f64, f64)> {
        match self.path.borrow().as_slice() {
            [Seg::Arc(x, y, r, a0, a1)] if (a1 - a0 - 2.0 * PI).abs() < 1e-9 => Some((*x, *y, *r)),
            _ => None,
        }
    }
    /// Build the current path as a Direct2D geometry (CoreGraphics path semantics).
    fn geometry(&self) -> Option<ID2D1PathGeometry> {
        let g = unsafe { self.factory.CreatePathGeometry() }.ok()?;
        let sink = unsafe { g.Open() }.ok()?;
        let mut open = false;
        let start = |sink: &ID2D1GeometrySink, open: &mut bool, x: f64, y: f64| unsafe {
            if *open {
                sink.AddLine(v(x, y));
            } else {
                sink.BeginFigure(v(x, y), D2D1_FIGURE_BEGIN_FILLED);
                *open = true;
            }
        };
        for seg in self.path.borrow().iter() {
            unsafe {
                match *seg {
                    Seg::Move(x, y) => {
                        if open {
                            sink.EndFigure(D2D1_FIGURE_END_OPEN);
                        }
                        sink.BeginFigure(v(x, y), D2D1_FIGURE_BEGIN_FILLED);
                        open = true;
                    }
                    Seg::Line(x, y) => start(&sink, &mut open, x, y),
                    Seg::Curve(c) => {
                        if open {
                            sink.AddBezier(&D2D1_BEZIER_SEGMENT { point1: v(c[0], c[1]), point2: v(c[2], c[3]), point3: v(c[4], c[5]) });
                        }
                    }
                    Seg::Arc(x, y, r, a0, mut a1) => {
                        while a1 < a0 {
                            a1 += 2.0 * PI;
                        }
                        start(&sink, &mut open, x + r * a0.cos(), y + r * a0.sin());
                        // Quarter turns at most, so the arc is never ambiguous.
                        let n = ((a1 - a0) / (PI / 2.0)).ceil().max(1.0) as usize;
                        for i in 1..=n {
                            let a = a0 + (a1 - a0) * i as f64 / n as f64;
                            sink.AddArc(&D2D1_ARC_SEGMENT {
                                point: v(x + r * a.cos(), y + r * a.sin()),
                                size: D2D_SIZE_F { width: r as f32, height: r as f32 },
                                rotationAngle: 0.0,
                                // Increasing angle with y pointing "down" in geometry space.
                                sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                                arcSize: D2D1_ARC_SIZE_SMALL,
                            });
                        }
                    }
                    Seg::Close => {
                        if open {
                            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                            open = false;
                        }
                    }
                }
            }
        }
        unsafe {
            if open {
                sink.EndFigure(D2D1_FIGURE_END_OPEN);
            }
            sink.Close().ok()?;
        }
        Some(g)
    }

    fn fill_with(&self, brush: &ID2D1Brush) {
        self.sync();
        unsafe {
            if let Some((x, y, r)) = self.as_circle() {
                self.rt.FillEllipse(&D2D1_ELLIPSE { point: v(x, y), radiusX: r as f32, radiusY: r as f32 }, brush);
            } else if let Some(g) = self.geometry() {
                self.rt.FillGeometry(&g, brush, None);
            }
        }
        self.begin();
    }
    fn stroke_with(&self, brush: &ID2D1Brush, width: f64) {
        self.sync();
        if let Some(g) = self.geometry() {
            unsafe { self.rt.DrawGeometry(&g, brush, width as f32, self.style()) };
        }
        self.begin();
    }
    fn fill(&self, rgb: [f64; 3], a: f64) {
        if a <= 0.0 {
            return self.begin();
        }
        unsafe { self.solid.SetColor(&color(rgb, a)) };
        match self.solid.cast::<ID2D1Brush>() {
            Ok(b) => self.fill_with(&b),
            Err(_) => self.begin(),
        }
    }
    fn stroke(&self, rgb: [f64; 3], a: f64, width: f64) {
        if a <= 0.0 {
            return self.begin();
        }
        unsafe { self.solid.SetColor(&color(rgb, a)) };
        match self.solid.cast::<ID2D1Brush>() {
            Ok(b) => self.stroke_with(&b, width),
            Err(_) => self.begin(),
        }
    }
    /// The cached gradient for `stops` scaled to a peak alpha of 1, and that peak
    /// (applied as brush opacity). Effects fade by scaling every stop alike, so
    /// one gradient serves a whole animation instead of one per frame.
    fn gradient(&self, stops: &[Stop]) -> Option<(GradKey, f64)> {
        let peak = stops.iter().map(|s| clamp(s.2, 0.0, 1.0)).fold(0.0, f64::max);
        if peak <= 0.0 {
            return None; // fully transparent: nothing to draw
        }
        let q = |x: f64| (x * 1000.0).round() as u16;
        let key: GradKey = stops.iter().map(|(p, c, a)| [q(*p), q(c[0]), q(c[1]), q(c[2]), q(clamp(*a, 0.0, 1.0) / peak)]).collect();
        let mut cache = self.grads.borrow_mut();
        if !cache.contains_key(&key) {
            if cache.len() >= 64 {
                cache.clear();
            }
            let s: Vec<D2D1_GRADIENT_STOP> =
                stops.iter().map(|(p, c, a)| D2D1_GRADIENT_STOP { position: *p as f32, color: color(*c, clamp(*a, 0.0, 1.0) / peak) }).collect();
            let stops = unsafe { self.rt.CreateGradientStopCollection(&s, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP) }.ok()?;
            cache.insert(key.clone(), Gradient { stops, linear: None, radial: None });
        }
        Some((key, peak))
    }
    fn linear(&self, p0: (f64, f64), p1: (f64, f64), stops: &[Stop]) -> Option<ID2D1Brush> {
        let (key, peak) = self.gradient(stops)?;
        let mut cache = self.grads.borrow_mut();
        let g = cache.get_mut(&key)?;
        if g.linear.is_none() {
            let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: v(p0.0, p0.1), endPoint: v(p1.0, p1.1) };
            g.linear = unsafe { self.rt.CreateLinearGradientBrush(&props, None, &g.stops) }.ok();
        }
        let b = g.linear.as_ref()?;
        unsafe {
            b.SetStartPoint(v(p0.0, p0.1));
            b.SetEndPoint(v(p1.0, p1.1));
            b.SetOpacity(peak as f32);
        }
        b.cast().ok()
    }
    /// Radial gradient from the centre out to `r` (nothing drawn beyond `r`).
    fn radial(&self, x: f64, y: f64, r: f64, stops: &[Stop]) {
        if r <= 0.0 {
            return;
        }
        let Some((key, peak)) = self.gradient(stops) else { return };
        let brush = {
            let mut cache = self.grads.borrow_mut();
            let Some(g) = cache.get_mut(&key) else { return };
            if g.radial.is_none() {
                let props = D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
                    center: v(x, y),
                    gradientOriginOffset: v(0.0, 0.0),
                    radiusX: r as f32,
                    radiusY: r as f32,
                };
                g.radial = unsafe { self.rt.CreateRadialGradientBrush(&props, None, &g.stops) }.ok();
            }
            let Some(b) = g.radial.clone() else { return };
            b
        };
        self.sync();
        unsafe {
            brush.SetCenter(v(x, y));
            brush.SetRadiusX(r as f32);
            brush.SetRadiusY(r as f32);
            brush.SetOpacity(peak as f32);
            self.rt.FillEllipse(&D2D1_ELLIPSE { point: v(x, y), radiusX: r as f32, radiusY: r as f32 }, &brush);
        }
    }
    /// Fill the current path with a linear gradient.
    fn fill_linear(&self, p0: (f64, f64), p1: (f64, f64), stops: &[Stop]) {
        match self.linear(p0, p1, stops) {
            Some(b) => self.fill_with(&b),
            None => self.begin(),
        }
    }
    /// Stroke `path` with a soft glow: three wider, fainter passes approximate a
    /// Gaussian shadow of radius `blur`, then the crisp core stroke on top.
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
        let Some(b) = self.linear(p0, p1, stops) else { return };
        self.sync();
        unsafe { self.rt.DrawLine(v(p0.0, p0.1), v(p1.0, p1.1), &b, width as f32, self.style()) };
    }
}

// --------------------------------------------------------------------------
// Renderers — ports of the playground's draw functions (identical to the Mac's).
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
            c.gradient_line(p.size * 0.9, tail, (p.x, p.y), &[(0.0, fx.rgb, 0.0), (0.6, fx.rgb, alpha * 0.85), (1.0, WHITE, alpha)]);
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
        &[(0.0, sf.rgb, 0.0), (0.42, sf.rgb, 0.85 * fade), (0.5, WHITE, fade), (0.58, sf.rgb, 0.85 * fade), (1.0, sf.rgb, 0.0)],
    );
}

/// The seam brightens as the pointer approaches a device edge.
fn draw_proximity(c: &Canvas, seam_x: f64, y: f64, prox: f64, rgb: [f64; 3]) {
    let h = 75.0 + prox * 65.0;
    c.gradient_line(3.0 + prox * 3.0, (seam_x, y - h), (seam_x, y + h), &[(0.0, rgb, 0.0), (0.5, rgb, prox * 0.65), (1.0, rgb, 0.0)]);
}

/// Everything on one edge, in plus-lighter (the caller set additive blending).
fn draw_edge(c: &Canvas, side: Side, st: &EdgeState) {
    let (edge_x, inward) = edge_frame(side);
    let seam_x = edge_x + inward * 2.0;
    if let Some((y, prox, rgb)) = st.prox {
        draw_proximity(c, seam_x, y, prox, rgb);
    }
    for f in &st.flashes {
        draw_seam_flash(c, f, seam_x);
    }
    for e in &st.effects {
        draw_effect(c, e);
    }
}

// --------------------------------------------------------------------------
// Surface: a 32-bit premultiplied DIB with a Direct2D DC render target.
// --------------------------------------------------------------------------

thread_local! {
    static FACTORY: RefCell<Option<ID2D1Factory>> = const { RefCell::new(None) };
}

fn factory() -> Option<ID2D1Factory> {
    FACTORY.with(|f| {
        let mut f = f.borrow_mut();
        if f.is_none() {
            *f = unsafe { D2D1CreateFactory::<ID2D1Factory>(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }.ok();
        }
        f.clone()
    })
}

struct Target {
    rt: ID2D1DCRenderTarget,
    /// For additive blending; absent only on systems without Direct2D 1.1.
    ctx: Option<ID2D1DeviceContext>,
    solid: ID2D1SolidColorBrush,
    /// Gradients by their stops (they belong to this render target).
    grads: RefCell<HashMap<GradKey, Gradient>>,
}

struct Surface {
    factory: ID2D1Factory,
    round: ID2D1StrokeStyle,
    target: Option<Target>,
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    w: i32,
    h: i32,
}

impl Surface {
    fn new(w: i32, h: i32) -> Option<Surface> {
        let factory = factory()?;
        let props = D2D1_STROKE_STYLE_PROPERTIES {
            startCap: D2D1_CAP_STYLE_ROUND,
            endCap: D2D1_CAP_STYLE_ROUND,
            dashCap: D2D1_CAP_STYLE_ROUND,
            lineJoin: D2D1_LINE_JOIN_ROUND,
            miterLimit: 10.0,
            dashStyle: D2D1_DASH_STYLE_SOLID,
            dashOffset: 0.0,
        };
        let round = unsafe { factory.CreateStrokeStyle(&props, None) }.ok()?;
        unsafe {
            let bi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h, // top-down
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return None;
            }
            let mut bits = std::ptr::null_mut();
            let Ok(bmp) = CreateDIBSection(Some(dc), &bi, DIB_RGB_COLORS, &mut bits, None, 0) else {
                let _ = DeleteDC(dc);
                return None;
            };
            let old = SelectObject(dc, bmp.into());
            Some(Surface { factory, round, target: None, dc, bmp, old, bits: bits as *mut u8, w, h })
        }
    }

    fn target(&mut self) -> Option<&Target> {
        if self.target.is_none() {
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                // Software: each frame binds a different small rectangle, and a
                // hardware target would read the result back from the GPU anyway.
                r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                // Physical pixels: the render transform does all the scaling.
                dpiX: 96.0,
                dpiY: 96.0,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            let rt = unsafe { self.factory.CreateDCRenderTarget(&props) }.ok()?;
            let solid = unsafe { rt.CreateSolidColorBrush(&color(WHITE, 1.0), None) }.ok()?;
            let ctx = rt.cast::<ID2D1DeviceContext>().ok();
            self.target = Some(Target { rt, ctx, solid, grads: RefCell::default() });
        }
        self.target.as_ref()
    }

    /// Clear the pixel rectangle `px` and draw `side`'s state into it.
    fn paint(&mut self, side: Side, scale: f64, st: &EdgeState, px: RECT) -> bool {
        let base = mul(base_xf(side, scale, self.h), [1.0, 0.0, 0.0, 1.0, -px.left as f64, -px.top as f64]);
        let (dc, factory, round) = (self.dc, self.factory.clone(), self.round.clone());
        let Some(t) = self.target() else { return false };
        let rt: &ID2D1RenderTarget = &t.rt;
        let ok = unsafe {
            if t.rt.BindDC(dc, &px).is_err() {
                return false;
            }
            rt.BeginDraw();
            rt.SetTransform(&Matrix3x2::identity());
            rt.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            if let Some(ctx) = &t.ctx {
                ctx.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_ADD);
            }
            let c = Canvas {
                rt,
                grads: &t.grads,
                factory: &factory,
                round_style: &round,
                solid: t.solid.clone(),
                xf: Cell::new(base),
                round: Cell::new(false),
                stack: RefCell::new(Vec::new()),
                path: RefCell::new(Vec::new()),
            };
            draw_edge(&c, side, st);
            if let Some(ctx) = &t.ctx {
                ctx.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_SOURCE_OVER);
            }
            rt.EndDraw(None, None).is_ok()
        };
        if !ok {
            self.target = None; // recreate next frame
        }
        ok
    }

    /// Zero every pixel (after a move to another display).
    fn wipe(&mut self) {
        unsafe {
            let _ = GdiFlush();
            std::ptr::write_bytes(self.bits, 0, (self.w * self.h * 4) as usize);
        }
    }

    #[cfg(test)]
    fn pixels(&self) -> &[u8] {
        unsafe {
            let _ = GdiFlush();
            std::slice::from_raw_parts(self.bits, (self.w * self.h * 4) as usize)
        }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        self.target = None;
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bmp.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

// --------------------------------------------------------------------------
// Edge overlay windows
// --------------------------------------------------------------------------

/// Canonical frame for a side (Mac points, y up): where the edge is and which way is inward.
fn edge_frame(side: Side) -> (f64, f64) {
    match side {
        Side::Left | Side::Bottom => (0.0, 1.0),
        Side::Right | Side::Top => (DEPTH, -1.0),
    }
}

/// Canonical frame → window pixels: scale, flip y (Cocoa's y grows upward), and
/// for top/bottom swap the axes, as the Mac view does. `h` is the window height.
fn base_xf(side: Side, s: f64, h: i32) -> Xf {
    match side {
        Side::Left | Side::Right => [s, 0.0, 0.0, -s, 0.0, h as f64],
        Side::Top | Side::Bottom => [0.0, -s, s, 0.0, 0.0, h as f64],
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

/// Canonical along-edge coordinate (points) of a desktop point on `display`.
fn along(side: Side, display: Rect, scale: f64, at: Point) -> f64 {
    match side {
        Side::Left | Side::Right => (display.max_y() - at.y) / scale,
        Side::Top | Side::Bottom => (at.x - display.x) / scale,
    }
}

/// A canonical box as a pixel rectangle of a `w`×`h` window (padded, clipped).
fn px_rect(xf: Xf, r: Rect4, w: i32, h: i32) -> Option<RECT> {
    let pts = [(r[0], r[2]), (r[1], r[2]), (r[0], r[3]), (r[1], r[3])].map(|(x, y)| apply(xf, x, y));
    let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for (x, y) in pts {
        (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
    }
    let rc = RECT {
        left: ((x0.floor() as i32) - 2).max(0),
        top: ((y0.floor() as i32) - 2).max(0),
        right: ((x1.ceil() as i32) + 2).min(w),
        bottom: ((y1.ceil() as i32) + 2).min(h),
    };
    (rc.left < rc.right && rc.top < rc.bottom).then_some(rc)
}

#[derive(Default)]
struct EdgeState {
    display: Option<Rect>,
    effects: Vec<Effect>,
    flashes: Vec<SeamFlash>,
    /// (y along the edge, proximity 0..=1, colour)
    prox: Option<(f64, f64, [f64; 3])>,
    /// The glow as last drawn.
    prox_drawn: Option<(f64, f64, [f64; 3])>,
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

/// Monitor scale (1.0 = 96 dpi) of `display`.
fn scale_of(display: Rect) -> f64 {
    let mons = crate::display::monitors();
    let centre = Point::new(display.x + display.w / 2.0, display.y + display.h / 2.0);
    mons.iter().find(|m| m.rect == display).or_else(|| mons.iter().find(|m| m.rect.contains(centre))).map_or(1.0, |m| m.scale)
}

/// The window rectangle (physical pixels) covering `side` of `display`.
fn edge_rect(side: Side, display: Rect, scale: f64) -> (POINT, SIZE) {
    let (x, y) = (display.x.round() as i32, display.y.round() as i32);
    let (w, h) = (display.w.round() as i32, display.h.round() as i32);
    let d = |len: i32| ((DEPTH * scale).round() as i32).clamp(1, len.max(1));
    match side {
        Side::Right => (POINT { x: x + w - d(w), y }, SIZE { cx: d(w), cy: h }),
        Side::Left => (POINT { x, y }, SIZE { cx: d(w), cy: h }),
        Side::Top => (POINT { x, y }, SIZE { cx: w, cy: d(h) }),
        Side::Bottom => (POINT { x, y: y + h - d(h) }, SIZE { cx: w, cy: d(h) }),
    }
}

const BLEND: BLENDFUNCTION =
    BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };

unsafe extern "system" fn edge_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

fn register_class(name: PCWSTR, proc_: WNDPROC) -> Option<windows::Win32::Foundation::HINSTANCE> {
    unsafe {
        let inst = GetModuleHandleW(None).ok()?;
        let wc = WNDCLASSW { lpfnWndProc: proc_, hInstance: inst.into(), lpszClassName: name, ..Default::default() };
        RegisterClassW(&wc); // 0 when already registered: fine
        Some(inst.into())
    }
}

struct Edge {
    side: Side,
    hwnd: HWND,
    surf: Surface,
    origin: POINT,
    size: SIZE,
    scale: f64,
    st: EdgeState,
    visible: bool,
    /// When the window last went idle (hidden); it is destroyed after `RELEASE_AFTER`.
    idle_since: Option<Instant>,
}

impl Edge {
    fn new(side: Side, display: Rect, scale: f64) -> Option<Edge> {
        let class = w!("oneCursorCrossingFx");
        let inst = register_class(class, Some(edge_proc))?;
        let (origin, size) = edge_rect(side, display, scale);
        let surf = Surface::new(size.cx, size.cy)?;
        let ex = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        let hwnd = unsafe {
            CreateWindowExW(ex, class, w!(""), WS_POPUP, origin.x, origin.y, size.cx, size.cy, None, None, Some(inst), None)
        }
        .ok()?;
        let mut e = Edge { side, hwnd, surf, origin, size, scale, st: EdgeState::default(), visible: false, idle_since: None };
        e.st.display = Some(display);
        e.present_all();
        Some(e)
    }

    /// Cover `side` of a different display (or the same one at a new scale).
    fn move_to(&mut self, display: Rect, scale: f64) -> bool {
        let (origin, size) = edge_rect(self.side, display, scale);
        if size.cx != self.size.cx || size.cy != self.size.cy {
            let Some(surf) = Surface::new(size.cx, size.cy) else { return false };
            self.surf = surf;
        } else {
            self.surf.wipe();
        }
        self.st = EdgeState { display: Some(display), ..EdgeState::default() };
        (self.origin, self.size, self.scale) = (origin, size, scale);
        self.present_all();
        true
    }

    /// Present the whole bitmap (and set the window's position and size).
    fn present_all(&self) {
        unsafe {
            let _ = UpdateLayeredWindow(
                self.hwnd,
                None,
                Some(&self.origin),
                Some(&self.size),
                Some(self.surf.dc),
                Some(&POINT::default()),
                COLORREF(0),
                Some(&BLEND),
                ULW_ALPHA,
            );
        }
    }

    /// Redraw and present the canonical box `r`.
    fn present(&mut self, r: Rect4) {
        let xf = base_xf(self.side, self.scale, self.size.cy);
        let Some(px) = px_rect(xf, r, self.size.cx, self.size.cy) else { return };
        if !self.surf.paint(self.side, self.scale, &self.st, px) {
            #[cfg(test)]
            tests::FAILURES.with(|f| f.set(f.get() + 1));
            return;
        }
        let src = POINT::default();
        let info = UPDATELAYEREDWINDOWINFO {
            cbSize: std::mem::size_of::<UPDATELAYEREDWINDOWINFO>() as u32,
            hdcDst: HDC::default(),
            pptDst: std::ptr::null(),
            psize: &self.size,
            hdcSrc: self.surf.dc,
            pptSrc: &src,
            crKey: COLORREF(0),
            pblend: &BLEND,
            dwFlags: ULW_ALPHA,
            prcDirty: &px,
        };
        if !unsafe { UpdateLayeredWindowIndirect(self.hwnd, &info) }.as_bool() {
            #[cfg(test)]
            tests::FAILURES.with(|f| f.set(f.get() + 1));
            self.present_all();
        }
    }
}

impl Drop for Edge {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

#[cfg(not(test))]
fn may_show() -> bool {
    true
}

/// Tests drive a real animator without putting anything on screen.
#[cfg(test)]
fn may_show() -> bool {
    !tests::HEADLESS.with(Cell::get)
}

struct Inner {
    /// Message-only window owning the frame and release timers.
    timer: HWND,
    edges: RefCell<[Option<Edge>; 4]>,
    rng: RefCell<Rng>,
    last_tick: Cell<Instant>,
    running: Cell<bool>,
    #[cfg(test)]
    frames: Cell<u32>,
    /// Seconds spent inside each `tick`.
    #[cfg(test)]
    busy: RefCell<Vec<f64>>,
}

/// Records the time until it is dropped.
#[cfg(test)]
struct Busy<'a>(&'a RefCell<Vec<f64>>, Instant);

#[cfg(test)]
impl Drop for Busy<'_> {
    fn drop(&mut self) {
        self.0.borrow_mut().push(self.1.elapsed().as_secs_f64());
    }
}

unsafe extern "system" fn timer_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg != WM_TIMER {
        return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    }
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const Inner;
    if !ptr.is_null() {
        // SAFETY: set from `Weak::into_raw` in `Animator::new`, reclaimed (after
        // clearing the slot) in `Drop`.
        let weak = ManuallyDrop::new(unsafe { Weak::from_raw(ptr) });
        if let Some(inner) = weak.upgrade() {
            match wp.0 {
                FRAME_TIMER => inner.tick(),
                RELEASE_TIMER => inner.release_idle(),
                _ => {}
            }
        }
    }
    LRESULT(0)
}

impl Inner {
    fn tick(&self) {
        let now = Instant::now();
        let dt = (now - self.last_tick.get()).as_secs_f64().min(0.05);
        self.last_tick.set(now);
        #[cfg(test)]
        self.frames.set(self.frames.get() + 1);
        #[cfg(test)]
        let _busy = Busy(&self.busy, now);
        let (mut any, mut hide) = (false, Vec::new());
        for e in self.edges.borrow_mut().iter_mut().flatten() {
            e.st.effects.retain_mut(|fx| fx.step(dt));
            e.st.flashes.retain_mut(|f| f.step(dt));
            let (edge_x, inward) = edge_frame(e.side);
            let now_rect = e.st.bounds(edge_x + inward * 2.0);
            let dirty = match (now_rect, e.st.last_rect) {
                (Some(a), Some(b)) => Some(union(a, b)),
                (a, b) => a.or(b),
            };
            e.st.last_rect = now_rect;
            if let Some(r) = dirty {
                e.present(r);
            }
            if e.st.active() {
                // A glow that isn't changing stays as it is without redrawing it.
                any |= !e.st.effects.is_empty() || !e.st.flashes.is_empty() || e.st.prox != e.st.prox_drawn;
                e.st.prox_drawn = e.st.prox;
            } else if e.visible {
                e.visible = false;
                e.idle_since = Some(Instant::now());
                hide.push(e.hwnd);
            }
        }
        // Window calls happen with no borrow held.
        for h in &hide {
            unsafe {
                let _ = ShowWindow(*h, SW_HIDE);
            }
        }
        if !hide.is_empty() {
            unsafe { SetTimer(Some(self.timer), RELEASE_TIMER, (RELEASE_AFTER * 1000.0) as u32 + 100, None) };
        }
        if !any {
            self.running.set(false);
            unsafe {
                let _ = KillTimer(Some(self.timer), FRAME_TIMER);
            }
        }
    }

    /// Destroy every edge window that has been idle for `RELEASE_AFTER`.
    fn release_idle(&self) {
        unsafe {
            let _ = KillTimer(Some(self.timer), RELEASE_TIMER);
        }
        let mut gone = Vec::new();
        let mut wait: Option<f64> = None;
        for slot in self.edges.borrow_mut().iter_mut() {
            let Some(e) = slot else { continue };
            if e.visible {
                continue;
            }
            if let Some(t) = e.idle_since {
                let idle = t.elapsed().as_secs_f64();
                if idle >= RELEASE_AFTER {
                    gone.extend(slot.take());
                } else {
                    wait = Some(wait.unwrap_or(f64::MAX).min(RELEASE_AFTER - idle));
                }
            }
        }
        drop(gone); // DestroyWindow with no borrow held
        if let Some(s) = wait {
            unsafe { SetTimer(Some(self.timer), RELEASE_TIMER, (s * 1000.0) as u32 + 100, None) };
        }
    }

    fn kick(&self) {
        if !self.running.get() {
            self.running.set(true);
            self.last_tick.set(Instant::now());
            unsafe { SetCoalescableTimer(Some(self.timer), FRAME_TIMER, FRAME_MS, None, TIMERV_NO_COALESCING) };
        }
    }

    /// Make sure the side's window exists and covers that edge of `display`.
    fn place(&self, side: Side, display: Rect) {
        let i = side_index(side);
        if self.edges.borrow()[i].as_ref().is_some_and(|e| e.st.display == Some(display)) {
            return;
        }
        let scale = scale_of(display);
        let existing = self.edges.borrow_mut()[i].take();
        let placed = match existing {
            Some(mut e) => e.move_to(display, scale).then_some(e),
            None => Edge::new(side, display, scale),
        };
        self.edges.borrow_mut()[i] = placed;
    }

    fn show(&self, side: Side) {
        let hwnd = {
            let mut edges = self.edges.borrow_mut();
            let Some(e) = &mut edges[side_index(side)] else { return };
            if e.visible {
                return;
            }
            e.visible = true;
            e.idle_since = None;
            e.hwnd
        };
        if may_show() {
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_SHOWWINDOW,
                );
            }
        }
    }
}

/// Plays crossing effects in per-edge overlay windows. Create and use it on one
/// thread that pumps messages (the UI thread).
pub struct Animator {
    inner: Rc<Inner>,
}

impl Default for Animator {
    fn default() -> Self {
        Self::new()
    }
}

impl Animator {
    pub fn new() -> Self {
        let class = w!("oneCursorCrossingFxTimer");
        let timer = register_class(class, Some(timer_proc))
            .and_then(|inst| unsafe {
                CreateWindowExW(WINDOW_EX_STYLE(0), class, w!(""), WS_POPUP, 0, 0, 0, 0, Some(HWND_MESSAGE), None, Some(inst), None).ok()
            })
            .unwrap_or_default();
        let seed = Instant::now().elapsed().subsec_nanos() ^ std::process::id() ^ 0x9E37_79B9;
        let inner = Rc::new(Inner {
            timer,
            edges: RefCell::new([None, None, None, None]),
            rng: RefCell::new(Rng::new(seed)),
            last_tick: Cell::new(Instant::now()),
            running: Cell::new(false),
            #[cfg(test)]
            frames: Cell::new(0),
            #[cfg(test)]
            busy: RefCell::new(Vec::new()),
        });
        if !timer.is_invalid() {
            unsafe { SetWindowLongPtrW(timer, GWLP_USERDATA, Weak::into_raw(Rc::downgrade(&inner)) as isize) };
        }
        // The first Direct2D render target in a process costs ~30 ms (loading the
        // software rasteriser); pay it now rather than on the first crossing's frame.
        if let Some(mut s) = Surface::new(1, 1) {
            s.target();
        }
        Self { inner }
    }

    /// A crossing at `at` (desktop physical pixels) on `side` of `display`.
    /// `leaving` = the cursor is leaving this screen (exit variant); otherwise it is
    /// arriving (full effect). `speed` is the pointer speed in points/s.
    pub fn cross(&self, look: Look, at: Point, display: Rect, side: Side, leaving: bool, speed: f64) {
        let inner = &self.inner;
        inner.place(side, display);
        let (edge_x, inward) = edge_frame(side);
        {
            let mut edges = inner.edges.borrow_mut();
            let Some(e) = &mut edges[side_index(side)] else { return };
            let y = along(side, display, e.scale, at);
            let spawn = Spawn {
                style: look.style,
                edge_x,
                y,
                inward,
                // Points per second, like the model.
                speed,
                is_exit: leaving,
                intensity: look.intensity,
                rgb: look.rgb,
            };
            e.st.effects.push(Effect::spawn(spawn, &mut inner.rng.borrow_mut()));
            e.st.flashes.push(SeamFlash::new(y, look.intensity, look.rgb));
            let n = e.st.effects.len();
            if n > 8 {
                e.st.effects.drain(..n - 8);
            }
        }
        inner.show(side);
        inner.kick();
    }

    /// Just the seam flash at `at`: a crossing that was refused (no particles).
    pub fn flash(&self, look: Look, at: Point, display: Rect, side: Side) {
        let inner = &self.inner;
        inner.place(side, display);
        {
            let mut edges = inner.edges.borrow_mut();
            let Some(e) = &mut edges[side_index(side)] else { return };
            let y = along(side, display, e.scale, at);
            e.st.flashes.push(SeamFlash::new(y, look.intensity * 0.6, look.rgb));
        }
        inner.show(side);
        inner.kick();
    }

    /// Seam glow as the pointer nears a device edge: `Some((pointer, display, side,
    /// proximity 0..=1))`, or `None` to fade it out everywhere.
    pub fn proximity(&self, near: Option<(Point, Rect, Side, f64)>, rgb: [f64; 3]) {
        let inner = &self.inner;
        if let Some((_, display, side, _)) = near {
            inner.place(side, display);
        }
        let target = near.map(|(_, _, s, _)| side_index(s));
        let mut show = None;
        for (i, slot) in inner.edges.borrow_mut().iter_mut().enumerate() {
            let Some(e) = slot else { continue };
            e.st.prox = match (target == Some(i), near) {
                (true, Some((at, display, side, prox))) => {
                    show = Some(side);
                    Some((along(side, display, e.scale, at), prox.clamp(0.0, 1.0), rgb))
                }
                _ => None,
            };
        }
        if let Some(side) = show {
            inner.show(side);
        }
        inner.kick();
    }
}

impl Drop for Animator {
    fn drop(&mut self) {
        let timer = self.inner.timer;
        if !timer.is_invalid() {
            unsafe {
                let _ = KillTimer(Some(timer), FRAME_TIMER);
                let _ = KillTimer(Some(timer), RELEASE_TIMER);
                let ptr = SetWindowLongPtrW(timer, GWLP_USERDATA, 0) as *const Inner;
                if !ptr.is_null() {
                    drop(Weak::from_raw(ptr));
                }
                let _ = DestroyWindow(timer);
            }
        }
        let edges = std::mem::take(&mut *self.inner.edges.borrow_mut());
        drop(edges);
    }
}

/// Play a short, quiet system sound for a Mac sound name: "Pop" (arriving,
/// connected), "Tink" (leaving), "Funk"/"Basso" (refused); anything else pops.
pub fn play_sound(name: &str) {
    let file = match name {
        "Tink" | "Morse" | "Bottle" | "Frog" => "Windows Navigation Start.wav",
        "Funk" | "Basso" | "Sosumi" => "Speech Misrecognition.wav",
        _ => "Windows Information Bar.wav",
    };
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let path = HSTRING::from(format!(r"{root}\Media\{file}"));
    unsafe {
        let _ = PlaySoundW(&path, None, SND_FILENAME | SND_ASYNC | SND_NODEFAULT);
    }
}

/// Trackpad haptics have no Windows equivalent; kept so callers match the Mac.
pub fn haptic() {}

#[cfg(test)]
mod tests {
    use super::*;

    thread_local! {
        pub(super) static HEADLESS: Cell<bool> = const { Cell::new(false) };
        /// Failed paints or layered-window updates.
        pub(super) static FAILURES: Cell<u32> = const { Cell::new(0) };
    }

    const CYAN: [f64; 3] = [0.13, 0.83, 0.93];
    const OUT: &str = "C:/Users/aj987/AppData/Local/Temp/claude/s/001025080123/scratchpad/fx";

    fn px(s: &Surface, x: i32, y: i32) -> [u8; 4] {
        let i = ((y * s.w + x) * 4) as usize;
        s.pixels()[i..i + 4].try_into().unwrap()
    }

    /// Plus-lighter: overlapping light adds up, and untouched pixels stay clear.
    #[test]
    fn strokes_add_up_and_the_rest_stays_transparent() {
        let full = RECT { left: 0, top: 0, right: 64, bottom: 160 };
        let mut s = Surface::new(64, 160).expect("surface");
        assert!(s.target().expect("target").ctx.is_some(), "DC render target exposes ID2D1DeviceContext");
        // Two seam flashes on top of each other at a left edge, sampled where
        // each is about a third opaque.
        let mut st = EdgeState::default();
        for _ in 0..2 {
            st.flashes.push(SeamFlash { y: 80.0, age: 0.0, duration: 1.0, scale: 1.0, rgb: [0.5, 0.5, 0.5] });
        }
        assert!(s.paint(Side::Left, 1.0, &st, full));
        let one = {
            let mut s1 = Surface::new(64, 160).unwrap();
            st.flashes.truncate(1);
            assert!(s1.paint(Side::Left, 1.0, &st, full));
            px(&s1, 2, 40)
        };
        let two = px(&s, 2, 40);
        assert!(one[3] > 40 && one[3] < 120, "one flash is partly transparent: {one:?}");
        assert!((two[3] as i32 - 2 * one[3] as i32).abs() <= 3, "alpha adds: {one:?} + {one:?} ≈ {two:?}");
        assert_eq!(px(&s, 40, 5), [0, 0, 0, 0]);
    }

    /// Premultiplied BGRA over the window-preview background, as RGBA.
    fn composite(bgra: &[u8]) -> Vec<u8> {
        let bg = [17.0, 19.0, 24.0];
        let mut out = Vec::with_capacity(bgra.len());
        for p in bgra.as_chunks::<4>().0 {
            let (b, g, r, a) = (p[0], p[1], p[2], p[3]);
            assert!(r.max(g).max(b) <= a, "premultiplied pixel {p:?}");
            let k = 1.0 - a as f64 / 255.0;
            for (c, bgc) in [r, g, b].into_iter().zip(bg) {
                out.push((c as f64 + bgc * k).round().min(255.0) as u8);
            }
            out.push(255);
        }
        out
    }

    struct Sheet {
        w: usize,
        h: usize,
        rgba: Vec<u8>,
    }

    impl Sheet {
        fn new(w: usize, h: usize) -> Self {
            let mut rgba = vec![0u8; w * h * 4];
            for p in rgba.as_chunks_mut::<4>().0 {
                p.copy_from_slice(&[60, 60, 70, 255]);
            }
            Self { w, h, rgba }
        }
        fn blit(&mut self, rgba: &[u8], fw: usize, fh: usize, ox: usize, oy: usize) {
            for y in 0..fh {
                let src = &rgba[y * fw * 4..(y + 1) * fw * 4];
                let d = ((oy + y) * self.w + ox) * 4;
                self.rgba[d..d + fw * 4].copy_from_slice(src);
            }
        }
        fn save(&self, name: &str) {
            std::fs::create_dir_all(OUT).unwrap();
            let path = format!("{OUT}/{name}");
            std::fs::write(&path, crate::snapshot::png(self.w as u32, self.h as u32, &self.rgba)).unwrap();
            println!("wrote {path}");
        }
    }

    /// One frame of a single effect on `side` of a `len`-pixel-long edge, `age`
    /// seconds in (stepped at 60 fps like the real thing).
    fn frame(style: Style, side: Side, exit: bool, scale: f64, len: i32, age: f64) -> (Vec<u8>, usize, usize) {
        let depth = (DEPTH * scale).round() as i32;
        let (w, h) = match side {
            Side::Left | Side::Right => (depth, len),
            _ => (len, depth),
        };
        let (edge_x, inward) = edge_frame(side);
        let mut rng = Rng::new(7);
        let y = len as f64 / scale / 2.0;
        let mut e = Effect::spawn(
            Spawn { style, edge_x, y, inward, speed: 1100.0, is_exit: exit, intensity: 1.0, rgb: CYAN },
            &mut rng,
        );
        let mut f = SeamFlash::new(y, 1.0, CYAN);
        let mut t = 0.0;
        while t + 1e-9 < age {
            e.step(1.0 / 60.0);
            f.step(1.0 / 60.0);
            t += 1.0 / 60.0;
        }
        let mut st = EdgeState::default();
        st.effects.push(e);
        st.flashes.push(f);
        let mut s = Surface::new(w, h).expect("surface");
        let start = Instant::now();
        assert!(s.paint(side, scale, &st, RECT { left: 0, top: 0, right: w, bottom: h }));
        let ms = start.elapsed().as_secs_f64() * 1000.0;
        if ms > 8.0 {
            println!("{style:?} {side:?} full-surface frame took {ms:.1} ms");
        }
        (composite(s.pixels()), w as usize, h as usize)
    }

    /// Renders each style offscreen (entry and exit, left/right/top/bottom) to
    /// PNG contact sheets for eyeballing. `cargo test -p oc-windows -- --ignored`
    #[test]
    #[ignore]
    fn render_style_sheets() {
        let styles = [
            (Style::PortalGlow, "portal"),
            (Style::ElasticMembrane, "membrane"),
            (Style::VelocitySparks, "sparks"),
            (Style::SonarRipple, "sonar"),
            (Style::EdgeLaserSweep, "laser"),
        ];
        let ages = [0.05, 0.15, 0.3, 0.5];
        let (len, gap) = (560usize, 8usize);
        let d = DEPTH as usize;
        for (style, name) in styles {
            // Row 1: left edge, entering, at four ages. Row 2: right edge, leaving.
            let mut sheet = Sheet::new(4 * (d + gap), 2 * (len + gap));
            for (i, &age) in ages.iter().enumerate() {
                let (img, w, h) = frame(style, Side::Left, false, 1.0, len as i32, age);
                sheet.blit(&img, w, h, i * (d + gap), 0);
                let (img, w, h) = frame(style, Side::Right, true, 1.0, len as i32, age * 0.6);
                sheet.blit(&img, w, h, i * (d + gap), len + gap);
            }
            sheet.save(&format!("{name}.png"));
        }
        // Top (entering) and bottom (leaving) edges at 1.5× scale, mid-animation.
        let s = 1.5;
        let (tl, td) = (900usize, (DEPTH * s) as usize);
        let mut sheet = Sheet::new(2 * (tl + gap), 5 * (td + gap));
        for (row, (style, _)) in styles.iter().enumerate() {
            let (img, w, h) = frame(*style, Side::Top, false, s, tl as i32, 0.2);
            sheet.blit(&img, w, h, 0, row * (td + gap));
            let (img, w, h) = frame(*style, Side::Bottom, true, s, tl as i32, 0.12);
            sheet.blit(&img, w, h, tl + gap, row * (td + gap));
        }
        sheet.save("top_bottom.png");

        // Seam: proximity glow at 0.3 and 1.0, and a refused crossing's flash
        // (0.6 intensity, 0.1 s in), on a left edge; then the same on a top edge.
        let seam = |side: Side, len: i32, which: usize| {
            let mut st = EdgeState::default();
            let y = len as f64 / 2.0;
            match which {
                0 => st.prox = Some((y, 0.3, CYAN)),
                1 => st.prox = Some((y, 1.0, CYAN)),
                _ => {
                    let mut f = SeamFlash::new(y, 0.6, CYAN);
                    for _ in 0..6 {
                        f.step(1.0 / 60.0);
                    }
                    st.flashes.push(f);
                }
            }
            paint_state(side, 1.0, len, &st)
        };
        let mut sheet = Sheet::new(3 * (d + gap), len + gap + d);
        for which in 0..3 {
            let (img, w, h) = seam(Side::Left, len as i32, which);
            sheet.blit(&img, w, h, which * (d + gap), 0);
            let (img, w, h) = seam(Side::Top, d as i32, which);
            sheet.blit(&img, w, h, which * (d + gap), len + gap);
        }
        sheet.save("seam.png");
    }

    fn paint_state(side: Side, scale: f64, len: i32, st: &EdgeState) -> (Vec<u8>, usize, usize) {
        let depth = (DEPTH * scale).round() as i32;
        let (w, h) = match side {
            Side::Left | Side::Right => (depth, len),
            _ => (len, depth),
        };
        let mut s = Surface::new(w, h).expect("surface");
        assert!(s.paint(side, scale, st, RECT { left: 0, top: 0, right: w, bottom: h }));
        (composite(s.pixels()), w as usize, h as usize)
    }

    fn pump(ms: u64) {
        let end = Instant::now() + std::time::Duration::from_millis(ms);
        let mut msg = MSG::default();
        while Instant::now() < end {
            unsafe {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    /// Drives a real animator (windows created but never shown): frames tick at
    /// about 60 Hz, the timer stops when idle, and windows are released after 3 s.
    #[test]
    #[ignore]
    fn animator_ticks_stops_and_releases() {
        HEADLESS.with(|h| h.set(true));
        let a = Animator::new();
        let display = crate::display::monitors().first().map_or(Rect::new(0.0, 0.0, 1920.0, 1080.0), |m| m.rect);
        let look = Look { style: Style::VelocitySparks, rgb: CYAN, intensity: 1.0 };
        let at = Point::new(display.x, display.y + display.h / 2.0);
        a.cross(look, at, display, Side::Left, false, 1500.0);
        a.cross(Look { style: Style::SonarRipple, ..look }, Point::new(display.max_x() - 1.0, at.y), display, Side::Right, true, 1500.0);
        assert!(a.inner.edges.borrow()[side_index(Side::Left)].is_some());
        let start = Instant::now();
        pump(100);
        // What the window shows (built from per-frame dirty rectangles) equals a
        // fresh full repaint of the same state.
        {
            let mut edges = a.inner.edges.borrow_mut();
            let e = edges[side_index(Side::Left)].as_mut().unwrap();
            let (w, h) = (e.size.cx, e.size.cy);
            let mut fresh = Surface::new(w, h).unwrap();
            assert!(fresh.paint(Side::Left, e.scale, &e.st, RECT { left: 0, top: 0, right: w, bottom: h }));
            let (shown, want) = (e.surf.pixels(), fresh.pixels());
            assert!(want.iter().any(|&b| b > 0), "something was drawn");
            // Antialiasing in a sub-rectangle can differ by a few levels on thin
            // strokes; a stale or missing shape shows up as light against nothing.
            let stale = shown.iter().zip(want).filter(|(a, b)| (**a > 24 && **b == 0) || (**b > 24 && **a == 0)).count();
            assert_eq!(stale, 0, "{stale} bytes lit in only one of the window bitmap and a full repaint");
            let lit = want.iter().filter(|&&b| b > 0).count();
            let off = shown.iter().zip(want).filter(|(a, b)| a.abs_diff(**b) > 12).count();
            assert!(off * 200 < lit, "{off} of {lit} bytes differ between the window bitmap and a full repaint");
        }
        pump(400);
        let frames = a.inner.frames.get();
        let fps = frames as f64 / start.elapsed().as_secs_f64();
        let mut ms: Vec<f64> = a.inner.busy.borrow().iter().map(|s| s * 1000.0).collect();
        println!("frame ms: {:?}", ms.iter().map(|m| (m * 10.0).round() / 10.0).collect::<Vec<_>>());
        ms.sort_by(f64::total_cmp);
        println!("{frames} frames in 0.5 s ≈ {fps:.0} fps, median {:.2} ms per frame", ms[ms.len() / 2]);
        assert!(fps > 45.0, "about 60 fps, got {fps:.0}");
        pump(1000);
        assert!(!a.inner.running.get(), "frame timer stopped once everything finished");
        let settled = a.inner.frames.get();
        pump(200);
        assert_eq!(a.inner.frames.get(), settled, "no frames while idle");
        assert!(a.inner.edges.borrow().iter().flatten().all(|e| !e.visible));
        // The DIB was cleared where effects were drawn.
        {
            let edges = a.inner.edges.borrow();
            let e = edges[side_index(Side::Left)].as_ref().unwrap();
            assert!(e.surf.pixels().iter().all(|&b| b == 0), "left edge bitmap fully transparent at rest");
        }
        pump(3300);
        assert!(a.inner.edges.borrow().iter().all(Option::is_none), "idle windows released");
        // Proximity glow comes and goes.
        a.proximity(Some((at, display, Side::Left, 0.8)), CYAN);
        pump(100);
        assert!(a.inner.running.get());
        a.proximity(None, CYAN);
        pump(100);
        assert!(!a.inner.running.get());
        assert_eq!(FAILURES.with(Cell::get), 0, "every paint and layered update succeeded");
        HEADLESS.with(|h| h.set(false));
    }
}
