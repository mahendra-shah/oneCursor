//! The Arrange canvas: this PC's displays and every device where the pointer meets
//! it, drawn to scale, with drag-to-place. A port of the Mac canvas (oc-macos
//! `arrange.rs`): same geometry, snapping, chaining and shake-for-half-an-edge.
//! World coordinates are this PC's desktop in physical pixels.

use crate::arrange::{Shape, Tile};
use crate::gfx::{Align, Gfx, R, mono, sans};
use crate::paint::*;
use crate::sheet::initials;
use oc_engine::{Rect, Side};
use std::collections::HashMap;
use std::time::Instant;

pub struct Display {
    pub r: Rect,
    pub name: String,
    pub main: bool,
}

pub fn displays() -> Vec<Display> {
    let mons = crate::display::monitors();
    let many = mons.len() > 1;
    mons.iter()
        .enumerate()
        .map(|(i, m)| Display {
            r: m.rect,
            name: if !many { "This PC's display".into() } else if m.primary { "Main display".into() } else { format!("Display {}", i + 1) },
            main: m.primary,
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

/// A device's size in world units (its screen in points, scaled to this PC's pixels).
fn natural(t: &Tile, k: f64) -> (f64, f64) {
    let (w, h) = match t.shape {
        Shape::Phone | Shape::Unknown => (402.0, 874.0),
        Shape::AndroidPhone => (412.0, 915.0),
        Shape::Tablet => (820.0, 1180.0),
        Shape::AndroidTablet => (800.0, 1280.0),
        Shape::Screen => return (1536.0 * k, 864.0 * k),
        Shape::Laptop => return (1512.0 * k, 1060.0 * k),
    };
    if t.landscape { (h * k, w * k) } else { (w * k, h * k) }
}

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
pub struct Placed {
    pub rect: Rect,
    pub portal: [(f64, f64); 2],
}

fn layout(desk: Rect, tiles: &[Tile], ghost: Option<(u32, Rect)>, gap: f64, k: f64) -> HashMap<u32, Placed> {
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
                    None => continue,
                },
            };
            let (rect, portal) = place_rect(anchor, t.edge, t.span, natural(t, k), gap);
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

#[derive(Clone, Copy)]
pub struct Cand {
    pub parent: Option<u32>,
    pub side: Side,
    pub span: (f64, f64),
    rect: Rect,
    portal: [(f64, f64); 2],
}

#[allow(clippy::too_many_arguments)]
fn snap(desk: Rect, tiles: &[Tile], placed: &HashMap<u32, Placed>, id: u32, c: (f64, f64), width: f64, gap: f64, k: f64) -> Option<Cand> {
    let me = tiles.iter().find(|t| t.id == id)?;
    let size = natural(me, k);
    let mut anchors: Vec<(Option<u32>, Rect, Option<Side>)> = vec![(None, desk, None)];
    for t in tiles {
        if t.chainable
            && t.id != id
            && !descends(tiles, t.id, id)
            && let Some(p) = placed.get(&t.id)
        {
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
            let span = *presets.iter().min_by(|x, y| ((x.0 + x.1) / 2.0 - f).abs().total_cmp(&((y.0 + y.1) / 2.0 - f).abs())).expect("non-empty");
            let (rect, portal) = place_rect(a, side, span, size, gap);
            let d = (rect.x + rect.w / 2.0 - c.0).hypot(rect.y + rect.h / 2.0 - c.1);
            if best.as_ref().is_none_or(|(bd, _)| d < *bd) {
                best = Some((d, Cand { parent, side, span, rect, portal }));
            }
        }
    }
    best.map(|(_, c)| c)
}

/// Shaking a device while dragging it: three quick back-and-forth reversals.
#[derive(Default)]
struct Shake {
    dir: [f64; 2],
    against: [f64; 2],
    reversals: Vec<f64>,
    fired_at: Option<f64>,
}

impl Shake {
    const WINDOW: f64 = 0.7;
    const MIN_TRAVEL: f64 = 6.0;
    const COOLDOWN: f64 = 0.8;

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

fn shaken(width: f64) -> f64 {
    if width > 0.9 { 0.5 } else { 1.0 }
}

pub const STATUS: f32 = 26.0;

#[derive(Clone, Copy)]
struct Xf {
    s: f64,
    ox: f64,
    oy: f64,
}

impl Xf {
    fn pt(&self, x: f64, y: f64) -> (f32, f32) {
        ((x * self.s + self.ox) as f32, (y * self.s + self.oy) as f32)
    }
    fn rect(&self, r: Rect) -> R {
        let (x, y) = self.pt(r.x, r.y);
        R::new(x, y, (r.w * self.s) as f32, (r.h * self.s) as f32)
    }
    fn world(&self, x: f32, y: f32) -> (f64, f64) {
        ((x as f64 - self.ox) / self.s, (y as f64 - self.oy) / self.s)
    }
}

struct Drag {
    id: u32,
    grab: (f64, f64),
    size: (f64, f64),
    mouse: (f64, f64),
    cand: Option<Cand>,
    width: f64,
    shake: Shake,
    last: (f32, f32),
}

/// Canvas state kept by the window between model updates.
#[derive(Default)]
pub struct Canvas {
    pub displays: Vec<Display>,
    pub tiles: Vec<Tile>,
    pub selected: Option<u32>,
    pub hidden: usize,
    hover: Option<(f64, f64)>,
    press: Option<(u32, (f32, f32))>,
    drag: Option<Drag>,
    frozen: Option<Xf>,
    glide: Option<(Instant, HashMap<u32, Rect>)>,
    t0: Option<Instant>,
}

const GLIDE_S: f64 = 0.45;

fn lerp_rect(a: Rect, b: Rect, t: f64) -> Rect {
    let l = |x: f64, y: f64| x + (y - x) * t;
    Rect::new(l(a.x, b.x), l(a.y, b.y), l(a.w, b.w), l(a.h, b.h))
}

fn contains(r: Rect, p: (f64, f64)) -> bool {
    p.0 >= r.x && p.0 < r.x + r.w && p.1 >= r.y && p.1 < r.y + r.h
}

/// What a mouse action on the canvas leads to.
pub enum Outcome {
    None,
    Select(Option<u32>),
    Place { id: u32, parent: Option<u32>, edge: Side, span: (f64, f64) },
}

impl Canvas {
    fn k(&self) -> f64 {
        // Device sizes are in points; this PC's desktop is in pixels.
        crate::display::monitors().first().map_or(1.0, |m| m.scale)
    }
    fn desk(&self) -> Rect {
        self.displays.iter().map(|d| d.r).reduce(union).unwrap_or(Rect::new(0.0, 0.0, 1920.0, 1080.0))
    }
    fn gap(&self) -> f64 {
        let d = self.desk();
        0.045 * d.w.max(d.h)
    }
    fn ghost(&self) -> Option<(u32, Rect)> {
        self.drag.as_ref().map(|d| (d.id, Rect::new(d.mouse.0 - d.grab.0, d.mouse.1 - d.grab.1, d.size.0, d.size.1)))
    }
    fn placed(&self) -> HashMap<u32, Placed> {
        layout(self.desk(), &self.tiles, self.ghost(), self.gap(), self.k())
    }
    fn xf(&self, stage: R) -> Xf {
        if let Some(x) = self.frozen {
            return x;
        }
        let desk = self.desk();
        let placed = layout(desk, &self.tiles, None, self.gap(), self.k());
        let mut b = placed.values().map(|p| p.rect).fold(desk, union);
        let m = 0.3 * desk.w.max(desk.h);
        b = union(b, Rect::new(desk.x - m, desk.y - m * 0.8, desk.w + 2.0 * m, desk.h + 1.6 * m));
        let s = (stage.w as f64 * 0.94 / b.w).min(stage.h as f64 * 0.92 / b.h);
        Xf {
            s,
            ox: stage.x as f64 + (stage.w as f64 - b.w * s) / 2.0 - b.x * s,
            oy: stage.y as f64 + (stage.h as f64 - b.h * s) / 2.0 - b.y * s,
        }
    }

    /// New tiles from the app. `glide`: animate devices to their new places.
    pub fn set(&mut self, tiles: Vec<Tile>, selected: Option<u32>, hidden: usize, glide: bool) {
        if glide {
            let from: HashMap<u32, Rect> = self.placed().into_iter().map(|(id, p)| (id, p.rect)).collect();
            self.glide = Some((Instant::now(), from));
        }
        self.displays = displays();
        // Keep the device being dragged under the pointer.
        if self.drag.is_none() {
            self.tiles = tiles;
        }
        self.selected = selected;
        self.hidden = hidden;
    }

    pub fn gliding(&mut self) -> bool {
        if let Some((t0, _)) = &self.glide
            && t0.elapsed().as_secs_f64() >= GLIDE_S
        {
            self.glide = None;
        }
        self.glide.is_some()
    }

    fn secs(&mut self) -> f64 {
        self.t0.get_or_insert_with(Instant::now).elapsed().as_secs_f64()
    }

    pub fn mouse_down(&mut self, stage: R, x: f32, y: f32) -> Outcome {
        let w = self.xf(stage).world(x, y);
        let placed = self.placed();
        let hit = self.tiles.iter().rev().find(|t| placed.get(&t.id).is_some_and(|pl| contains(pl.rect, w))).map(|t| t.id);
        self.selected = hit;
        self.press = hit.map(|id| (id, (x, y)));
        Outcome::Select(hit)
    }

    /// Returns true when the canvas needs repainting.
    pub fn mouse_move(&mut self, stage: R, x: f32, y: f32, buttons: bool) -> bool {
        let xf = self.xf(stage);
        let w = xf.world(x, y);
        let old_hover = self.hover;
        self.hover = Some(w);
        if !buttons {
            return old_hover.is_none() || self.hovered_id(old_hover) != self.hovered_id(self.hover);
        }
        if self.drag.is_none() {
            let Some((id, at)) = self.press else { return false };
            if (x - at.0).hypot(y - at.1) < 4.0 {
                return false;
            }
            let Some(r) = self.placed().get(&id).map(|pl| pl.rect) else { return false };
            self.frozen = Some(xf);
            let start = xf.world(at.0, at.1);
            let width = self.tiles.iter().find(|t| t.id == id).map_or(1.0, |t| t.span.1 - t.span.0);
            self.drag = Some(Drag { id, grab: (start.0 - r.x, start.1 - r.y), size: (r.w, r.h), mouse: w, cand: None, width, shake: Shake::default(), last: (x, y) });
        }
        let t = self.secs();
        if let Some(d) = self.drag.as_mut() {
            let moved = ((x - d.last.0) as f64, (y - d.last.1) as f64);
            d.last = (x, y);
            if d.shake.feed(t, moved) {
                d.width = shaken(d.width);
            }
            d.mouse = w;
        }
        let (id, width) = self.drag.as_ref().map(|d| (d.id, d.width)).expect("dragging");
        let others: Vec<Tile> = self.tiles.clone();
        let placed = layout(self.desk(), &others, None, self.gap(), self.k());
        let c = (w.0 - self.drag.as_ref().unwrap().grab.0 + self.drag.as_ref().unwrap().size.0 / 2.0, w.1 - self.drag.as_ref().unwrap().grab.1 + self.drag.as_ref().unwrap().size.1 / 2.0);
        let cand = snap(self.desk(), &others, &placed, id, c, width, self.gap(), self.k());
        if let Some(d) = self.drag.as_mut() {
            // Outside the canvas there is nowhere to drop it: letting go there leaves it
            // where it was.
            d.cand = cand.filter(|_| stage.contains(x, y));
        }
        true
    }

    pub fn mouse_up(&mut self) -> Outcome {
        self.press = None;
        self.frozen = None;
        let d = self.drag.take();
        match d.and_then(|d| d.cand.map(|c| (d.id, c))) {
            Some((id, c)) => {
                if let Some(t) = self.tiles.iter_mut().find(|t| t.id == id) {
                    t.parent = c.parent;
                    t.edge = c.side;
                    t.span = c.span;
                }
                Outcome::Place { id, parent: c.parent, edge: c.side, span: c.span }
            }
            None => Outcome::None,
        }
    }

    /// Give up a drag: the device goes back to where it was.
    pub fn cancel(&mut self) -> bool {
        self.press = None;
        self.frozen = None;
        self.drag.take().is_some()
    }

    pub fn leave(&mut self) -> bool {
        self.hover.take().is_some()
    }

    pub fn dragging(&self) -> bool {
        self.drag.is_some()
    }

    fn hovered_id(&self, h: Option<(f64, f64)>) -> Option<u32> {
        let h = h?;
        let placed = self.placed();
        self.tiles.iter().find(|t| placed.get(&t.id).is_some_and(|p| contains(p.rect, h))).map(|t| t.id)
    }

    /// Draw the stage (canvas minus status bar) and the status bar.
    pub fn draw(&self, g: &Gfx, stage: R, status: R) {
        let xf = self.xf(stage);
        let desk = self.desk();
        g.clip(stage);
        g.fill(stage, STAGE, 1.0);
        // A quiet dot grid.
        let mut y = stage.y + 12.0;
        while y < stage.b() {
            let mut x = stage.x + 12.0;
            while x < stage.r() {
                g.fill(R::new(x.floor(), y.floor(), 1.5, 1.5), 0x2a2a2a, 1.0);
                x += 24.0;
            }
            y += 24.0;
        }

        let mut placed = self.placed();
        let gliding = if let Some((t0, from)) = &self.glide {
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
        let color = |id: u32| self.tiles.iter().find(|t| t.id == id).map_or(MUTED, |t| t.color);
        let dragging = self.drag.as_ref().map(|d| d.id);
        let moving = |id: u32| dragging.is_some_and(|g| g == id || descends(&self.tiles, id, g));

        for t in self.tiles.iter().filter(|t| t.crosses && !moving(t.id) && !gliding) {
            if let Some(p) = placed.get(&t.id) {
                beam(g, &xf, p, t.edge, color(t.id), 0.07);
            }
        }
        for d in &self.displays {
            let r = xf.rect(d.r);
            g.round(r, 4.0, 0x161616, 1.0);
            g.round_stroke(r, 4.0, 0x3d3d3d, 1.0, 1.0);
            if d.main {
                let yy = (r.y + 7.0).floor() + 0.5;
                g.dashed_line(r.x + 1.0, yy, r.r() - 1.0, yy, 0x333333, 1.0, 1.0);
            }
            g.text_aligned(&d.name, r.x + 8.0, r.cy() - 17.0, sans(13.0, 600), TEXT, 1.0, r.w - 16.0, Align::Center);
            let dims = format!("{:.0} × {:.0}{}", d.r.w, d.r.h, if d.main { " · main" } else { "" });
            g.text_aligned(&dims, r.x + 8.0, r.cy() + 2.0, mono(10.5, 400), MUTED, 1.0, r.w - 16.0, Align::Center);
        }
        for t in self.tiles.iter().filter(|t| t.crosses && !moving(t.id) && !gliding) {
            if let Some(p) = placed.get(&t.id) {
                portal(g, &xf, p.portal, color(t.id), dragging.is_some());
            }
        }
        let mut unnamed = Vec::new();
        for t in self.tiles.iter().filter(|t| !moving(t.id)) {
            if let Some(p) = placed.get(&t.id)
                && !tile(g, &xf, p.rect, t, color(t.id), self.selected == Some(t.id), 1.0)
            {
                unnamed.push((t, xf.rect(p.rect)));
            }
        }
        let blocks: Vec<R> = placed.iter().filter(|(id, _)| !moving(**id)).map(|(_, p)| xf.rect(p.rect)).chain(self.displays.iter().map(|d| xf.rect(d.r))).collect();
        let cf = sans(10.5, 600);
        for (t, r) in unnamed {
            let full = g.text_w(&t.name, cf);
            let y = r.b() + 13.0;
            let overlaps = |c: &R, b: &R| c.x < b.r() && b.x < c.r() && c.y < b.b() && b.y < c.b();
            // A long name is cut short rather than left out.
            let spot = [3.0, 1.5, 1.0]
                .into_iter()
                .map(|k| full.min(r.w * k))
                .flat_map(|w| [r.x + (r.w - w) / 2.0, r.r() - w, r.x].map(|x| R::new(x, y, w, 14.0)))
                .find(|c| !blocks.iter().any(|b| overlaps(c, b)) && c.x >= stage.x && c.r() <= stage.r() && y + 14.0 < stage.b());
            if let Some(c) = spot {
                g.text(&t.name, c.x, c.y, cf, TEXT2, 1.0, c.w + 1.0);
            }
        }
        if let Some(d) = &self.drag {
            if let Some(c) = &d.cand {
                let r = xf.rect(c.rect);
                g.round(r, 6.0, AMBER, 0.06);
                g.round_dashed(r, 6.0, AMBER, 0.9, 1.0);
                portal(g, &xf, c.portal, AMBER, false);
            }
            // The device being dragged (and its chain) under the pointer.
            for t in self.tiles.iter().filter(|t| moving(t.id)) {
                if let Some(p) = placed.get(&t.id) {
                    tile(g, &xf, p.rect, t, color(t.id), false, 0.85);
                }
            }
        }
        if self.tiles.is_empty() {
            let r = xf.rect(desk);
            g.text_aligned("No devices yet. They appear here as they connect.", stage.x + 20.0, r.b() + 26.0, sans(13.0, 400), MUTED, 1.0, stage.w - 40.0, Align::Center);
        }
        g.unclip();
        self.status(g, status);
    }

    fn status(&self, g: &Gfx, r: R) {
        g.fill(r, 0x121212, 1.0);
        g.fill(R::new(r.x, r.y, r.w, 1.0), LINE, 1.0);
        let sf = sans(11.5, 400);
        let sb = sans(11.5, 600);
        let ty = r.y + 5.0;
        let mut x = r.x + 12.0;
        let plural = |n: usize, one: &'static str, many: &'static str| if n == 1 { one } else { many };
        let (nt, nc) = (self.tiles.len(), self.tiles.iter().filter(|t| t.connected).count());
        let hovered = self.hovered_id(self.hover).and_then(|id| self.tiles.iter().find(|t| t.id == id));
        let line: Option<(String, u32, bool)> = if let Some(d) = &self.drag {
            Some(match &d.cand {
                None => ("Let go here to leave it where it was".to_string(), MUTED, true),
                Some(c) => (
                    format!("Drop: {}  ·  shake for {}", place_words(&self.tiles, c.parent, c.side, c.span), if d.width > 0.9 { "half an edge" } else { "the whole edge" }),
                    AMBER,
                    true,
                ),
            })
        } else {
            hovered
                .or_else(|| self.selected.and_then(|id| self.tiles.iter().find(|t| t.id == id)))
                .map(|t| (format!("{}  ·  {}  ·  {}", t.name, tile_state(t).0, place_words(&self.tiles, t.parent, t.edge, t.span)), TEXT2, false))
        };
        if let Some((msg, c, bold)) = line {
            g.text(&msg, x, ty, if bold { sb } else { sf }, c, 1.0, r.w - 24.0);
            return;
        }
        for (value, label) in [(nc, "connected"), (nt, plural(nt, "device", "devices")), (self.hidden, "hidden")] {
            if label == "hidden" && value == 0 {
                continue;
            }
            x += g.text(&value.to_string(), x, ty, sb, TEXT, 1.0, 400.0) + 4.0;
            x += g.text(label, x, ty, sf, MUTED, 1.0, 400.0) + 14.0;
        }
        let hint = if nt == 0 { "" } else { "Drag to move · shake it while dragging to share a side" };
        let hw = g.text_w(hint, sf);
        if r.r() - x - 12.0 >= hw {
            g.text(hint, r.r() - hw - 12.0, ty, sf, MUTED, 1.0, hw + 2.0);
        }
    }
}

fn place_words(tiles: &[Tile], parent: Option<u32>, side: Side, span: (f64, f64)) -> String {
    let place = match parent.and_then(|p| tiles.iter().find(|t| t.id == p)) {
        None => format!("{} edge", side_word(side)),
        Some(p) => format!("{} of {}", side_word(side), p.name),
    };
    format!("{place} · {}", span_word(side, span))
}

fn beam(g: &Gfx, xf: &Xf, p: &Placed, side: Side, c: u32, a: f32) {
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
    let pts = [xf.pt(ax, ay), xf.pt(f0.0, f0.1), xf.pt(f1.0, f1.1), xf.pt(bx, by)];
    g.polygon(&pts, Some((c, a)), None);
}

fn portal(g: &Gfx, xf: &Xf, seg: [(f64, f64); 2], c: u32, dim: bool) {
    let [(ax, ay), (bx, by)] = seg;
    if (ax, ay) == (bx, by) {
        return;
    }
    let (x0, y0) = xf.pt(ax, ay);
    let (x1, y1) = xf.pt(bx, by);
    let a = if dim { 0.35 } else { 1.0 };
    g.line(x0, y0, x1, y1, c, 0.22 * a, 6.0);
    g.line(x0, y0, x1, y1, c, a, 2.0);
}

fn tile_state(t: &Tile) -> (&'static str, u32) {
    if t.active {
        ("In use", AMBER)
    } else if t.connected {
        ("Connected", OK)
    } else {
        ("Offline", MUTED)
    }
}

fn monogram(g: &Gfx, r: R, t: &Tile, c: u32, alpha: f32, initials_only: bool) {
    let side = r.w;
    g.round(r, side * 0.28, c, 0.16 * alpha);
    g.round_stroke(r, side * 0.28, c, 0.45 * alpha, 1.0);
    let (s, f, col) = match t.symbol.as_ref().filter(|_| !initials_only) {
        Some(sym) => (sym.clone(), sans(side * 0.52, 400), TEXT),
        None => (initials(&t.name), sans(side * 0.4, 600), c),
    };
    g.text_aligned(&s, r.x, r.y + (side - f.size * 1.33) / 2.0, f, col, alpha, side, Align::Center);
}

/// Returns false when the name didn't fit inside (the caller may caption it).
fn tile(g: &Gfx, xf: &Xf, r: Rect, t: &Tile, c: u32, selected: bool, alpha: f32) -> bool {
    let full = xf.rect(r);
    let (r, deck) = if t.shape == Shape::Laptop {
        let (w, h) = (full.w, full.h);
        let dh = (h * 0.075).max(3.0);
        let side = w * 0.07;
        (R::new(full.x + side, full.y, w - 2.0 * side, h - dh), Some(R::new(full.x, full.y + h - dh, w, dh)))
    } else {
        (full, None)
    };
    let short = r.w.min(r.h);
    let rad = match t.shape {
        Shape::Phone | Shape::Unknown => short * 0.14,
        Shape::AndroidPhone => short * 0.09,
        Shape::Tablet => short * 0.06,
        Shape::AndroidTablet => short * 0.04,
        Shape::Screen => 3.0,
        Shape::Laptop => (short * 0.035).max(3.0),
    };
    if selected {
        g.round_stroke(R::new(full.x - 4.0, full.y - 4.0, full.w + 8.0, full.h + 8.0), rad + 4.0, AMBER, alpha, 2.0);
    }
    if t.active {
        g.round_dashed(R::new(full.x - 9.0, full.y - 9.0, full.w + 18.0, full.h + 18.0), rad + 9.0, c, alpha, 1.0);
    }
    if let Some(d) = deck {
        let dr = (d.h * 0.45).min(4.0);
        g.round(d, dr, 0x1e1e1e, alpha);
        g.round_stroke(d, dr, if selected { 0x8a8a8a } else { 0x555555 }, alpha, 1.0);
        let nw = d.w * 0.14;
        g.fill(R::new(d.x + (d.w - nw) / 2.0, d.b() - 1.5, nw, 1.0), 0x555555, alpha);
    }
    g.round(r, rad, 0x151515, alpha);
    if t.shape == Shape::Unknown {
        g.round_dashed(r, rad, if selected { 0x8a8a8a } else { 0x555555 }, alpha, 1.0);
    } else {
        g.round_stroke(r, rad, if selected { 0x8a8a8a } else { 0x555555 }, alpha, 1.0);
    }
    let inset = (short * 0.035).clamp(2.0, 5.0);
    let scr = r.inset(inset, inset);
    g.round(scr, (rad - inset).max(1.0), 0x1b1b1b, alpha);
    if t.shape == Shape::Phone && short > 36.0 {
        let (iw, ih) = (short * 0.3, (short * 0.07).max(4.0));
        let isl = if r.h >= r.w { R::new(r.x + (r.w - iw) / 2.0, r.y + inset + short * 0.05, iw, ih) } else { R::new(r.x + inset + short * 0.05, r.y + (r.h - iw) / 2.0, ih, iw) };
        g.round_stroke(isl, ih.min(isl.w) / 2.0, 0x555555, alpha, 1.0);
    }
    let portrait = r.h >= r.w;
    let cam = |cx: f32, cy: f32, d: f32| g.circle_stroke(cx, cy, d / 2.0, 0x555555, alpha, 1.0);
    match t.shape {
        Shape::AndroidPhone if short > 30.0 => {
            let d = (short * 0.07).clamp(3.0, 7.0);
            if portrait { cam(r.cx(), r.y + inset + short * 0.07, d) } else { cam(r.x + inset + short * 0.07, r.cy(), d) }
        }
        Shape::Tablet if short > 30.0 => cam(r.cx(), r.y + inset / 2.0 + 0.5, 2.5),
        Shape::AndroidTablet if short > 30.0 => {
            cam(r.cx(), r.y + inset / 2.0 + 0.5, 2.5);
            if portrait {
                g.fill(R::new(r.x + r.w * 0.3, r.b() - inset / 2.0 - 0.5, r.w * 0.12, 1.0), 0x555555, alpha);
                g.fill(R::new(r.x + r.w * 0.58, r.b() - inset / 2.0 - 0.5, r.w * 0.12, 1.0), 0x555555, alpha);
            } else {
                g.fill(R::new(r.x + inset / 2.0 - 0.5, r.y + r.h * 0.35, 1.0, r.h * 0.3), 0x555555, alpha);
                g.fill(R::new(r.r() - inset / 2.0 - 0.5, r.y + r.h * 0.35, 1.0, r.h * 0.3), 0x555555, alpha);
            }
        }
        Shape::Laptop if short > 30.0 => cam(r.cx(), r.y + inset / 2.0 + 0.5, 2.5),
        Shape::Screen => g.fill(R::new(r.x + r.w * 0.42, r.b(), r.w * 0.16, 3.0), 0x444444, alpha),
        Shape::Unknown => {
            let f = mono((short * 0.35).clamp(14.0, 34.0), 600);
            g.text_aligned("?", r.x, r.y + r.h * 0.2, f, 0x444444, alpha, r.w, Align::Center);
        }
        _ => {}
    }
    let cx = r.cx();
    let mw = r.w - 10.0;
    let (state, state_c) = tile_state(t);
    let name_lines: Option<(Vec<String>, crate::gfx::Font)> = [12.0, 11.0, 10.0].into_iter().find_map(|sz| {
        let f = sans(sz, 600);
        if g.text_w(&t.name, f) <= mw {
            return Some((vec![t.name.clone()], f));
        }
        let (a, b) = t.name.split_once(' ')?;
        (g.text_w(a, f) <= mw && g.text_w(b, f) <= mw).then(|| (vec![a.to_string(), b.to_string()], f))
    });
    let state_f = sans(10.5, 600);
    let state_fits = g.text_w(state, state_f) <= mw;
    let avail = r.h - 14.0;
    let full_badge = (short * 0.34).clamp(18.0, 36.0).min(r.w - 12.0);
    let name_h = name_lines.as_ref().map_or(0.0, |(l, _)| 15.0 * l.len() as f32);
    let need = |b: f32, n: bool, st: bool| b + if b > 0.0 && n { 6.0 } else { 0.0 } + if n { name_h } else { 0.0 } + if st { 15.0 } else { 0.0 };
    let options: [(f32, bool, bool); 6] = [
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
    let mut y = r.y + 3.0 + (r.h - block) / 2.0;
    if badge > 0.0 {
        monogram(g, R::new(cx - badge / 2.0, y, badge, badge), t, c, alpha, name_lines.is_none());
        y += badge + 6.0;
    }
    if show_name && let Some((lines, f)) = &name_lines {
        for l in lines {
            g.text_aligned(l, r.x + 5.0, y - 2.0, *f, TEXT, alpha, mw, Align::Center);
            y += 15.0;
        }
    }
    if show_state {
        g.text_aligned(state, r.x + 5.0, y - 1.0, state_f, state_c, alpha, mw, Align::Center);
    }
    if t.connected {
        g.circle(r.r() - 9.0, r.y + 10.0, 3.0, state_c, alpha);
    } else {
        g.circle_stroke(r.r() - 9.0, r.y + 10.0, 3.0, FAINT, alpha, 1.0);
    }
    g.fill(R::new(cx - 9.0, full.b() + 6.0, 18.0, 3.0), c, alpha);
    show_name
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
            color: 0x4fc3b4,
            symbol: None,
            landscape: false,
            edge,
            span,
            parent,
            chainable: true,
            connected: true,
            crosses: true,
            active: false,
        }
    }

    #[test]
    fn halves_sit_side_by_side_and_chains_follow_their_parent() {
        let desk = Rect::new(0.0, 0.0, 1920.0, 1080.0);
        let tiles = vec![t(1, Side::Right, (0.0, 0.5), None), t(2, Side::Right, (0.5, 1.0), None), t(3, Side::Right, (0.0, 1.0), Some(1))];
        let p = layout(desk, &tiles, None, 80.0, 1.0);
        assert!(p[&1].rect.y + p[&1].rect.h <= p[&2].rect.y + 1e-6);
        assert!(p[&3].rect.x > p[&1].rect.x + p[&1].rect.w);
    }

    #[test]
    fn snapping_never_offers_the_side_facing_back() {
        let desk = Rect::new(0.0, 0.0, 1920.0, 1080.0);
        let tiles = vec![t(1, Side::Right, (0.0, 1.0), None), t(2, Side::Bottom, (0.0, 1.0), None)];
        let placed = layout(desk, &tiles, None, 80.0, 1.0);
        let r1 = placed[&1].rect;
        // Just left of device 1 (its side facing this PC): must not chain there.
        let c = snap(desk, &tiles, &placed, 2, (r1.x - 5.0, r1.y + r1.h / 2.0), 1.0, 80.0, 1.0).unwrap();
        assert!(!(c.parent == Some(1) && c.side == Side::Left));
    }

    #[test]
    fn quick_back_and_forth_is_a_shake() {
        let mut s = Shake::default();
        let mut fired = false;
        for i in 0..8 {
            let dir = if i % 2 == 0 { 10.0 } else { -10.0 };
            fired |= s.feed(i as f64 * 0.05, (dir, 0.0));
        }
        assert!(fired);
    }
}
