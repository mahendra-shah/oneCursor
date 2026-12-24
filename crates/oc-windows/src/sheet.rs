//! Page content for the oneCursor window, as data: headings, notes, stat cards,
//! grouped rows with switches, selectors, segmented controls, swatches, sliders,
//! key chips, steps and cards. Same model as the Mac window (oc-macos `sheet`), so
//! the app builds pages the same way on both systems. Drawn by `window`.
//!
//! Every interactive element reports `(tag, value)`: switch → new state (1/0),
//! button → 0, select / segment / swatch / card / slider → chosen index.

#[derive(Clone)]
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
    /// `open`: show the symbols; otherwise a button (`open_tag`) offers them.
    Identity { name: String, symbol: Option<String>, color: u32, picks: Vec<String>, open: bool, name_tag: u32, symbol_tag: u32, pick_tag: u32, more_tag: u32, open_tag: u32 },
    /// Something the user should know or do now, with buttons for it.
    Banner { text: String, sub: String, tone: Tone, ctls: Vec<Ctl> },
}

#[derive(Clone)]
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
            Tone::Good => crate::paint::OK,
            Tone::Live => crate::paint::AMBER,
            Tone::Quiet => crate::paint::MUTED,
            Tone::Attention => 0xff6a4d,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Look {
    Normal,
    Primary,
    Ghost,
    Danger,
}

#[derive(Clone)]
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
    /// An editable text box (a real edit control over the drawn box). Every change
    /// is sent as it's typed, as `Event::Text`.
    Input { text: String, placeholder: String, tag: u32, width: f64 },
    /// A row of emoji to pick from with one click (`selected`: highlighted one, if any).
    Emoji { items: Vec<String>, selected: usize, tag: u32 },
}

// ═══════════════════════════════ Layout and drawing ═══════════════════════════════
// A port of the Mac's sheet drawing (oc-macos `sheet.rs`): same metrics, in DIPs.

use crate::gfx::{Gfx, R, mono, sans};
use crate::paint::*;

const GAP: f32 = 12.0;
const LABEL: u32 = MUTED;
const ROW_CTL_H: f32 = 34.0;
const CHEVRON: f32 = 16.0;
const ID_BADGE: f32 = 60.0;
const ID_CHIP: f32 = 26.0;
const ID_STEP: f32 = 30.0;
const STEP_INDENT: f32 = 46.0;

/// What a click on a spot does.
#[derive(Clone, Debug)]
pub enum HitKind {
    Value(f64),
    /// Where a text box goes (a real edit control is placed over it).
    Input { text: String, placeholder: String },
    Select { items: Vec<String>, selected: usize },
    Slider { track: R, steps: usize, value: usize },
}

#[derive(Clone, Debug)]
pub struct Hit {
    pub r: R,
    pub tag: u32,
    pub kind: HitKind,
    /// What it is called and what it is, for screen readers.
    pub name: String,
    pub role: Role,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Button,
    /// On or off.
    Toggle(bool),
    /// One of several, chosen or not.
    Choice(bool),
    Text,
    List,
    Slider,
}

impl Hit {
    pub fn new(r: R, tag: u32, value: f64, name: impl Into<String>, role: Role) -> Hit {
        Hit { r, tag, kind: HitKind::Value(value), name: name.into(), role }
    }
}

thread_local! {
    /// The row a control is in, so that its name says what it is for.
    static ROW: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

fn in_row(what: &str) -> String {
    ROW.with(|r| {
        let r = r.borrow();
        if r.is_empty() { what.to_string() } else if what.is_empty() { r.clone() } else { format!("{r}: {what}") }
    })
}

pub fn initials(name: &str) -> String {
    let words: Vec<&str> = name.split_whitespace().filter(|w| w.chars().next().is_some_and(char::is_alphanumeric)).collect();
    match words.as_slice() {
        [] => "?".into(),
        [one] => one.chars().take(2).collect(),
        [a, b, ..] => [a, b].iter().filter_map(|w| w.chars().next()).flat_map(char::to_uppercase).collect(),
    }
}

fn key_w(g: &Gfx, k: &str) -> f32 {
    (g.text_w(k, mono(11.0, 600)) + 12.0).max(22.0)
}

pub fn ctl_w(g: &Gfx, c: &Ctl) -> f32 {
    match c {
        Ctl::Switch { .. } => 38.0,
        Ctl::Status { text, .. } => 13.0 + g.text_w(text, sans(12.0, 600)),
        Ctl::Button { title, .. } => g.text_w(title, sans(12.5, 600)) + 24.0,
        Ctl::Keys(keys) => keys.iter().map(|k| key_w(g, k) + 4.0).sum::<f32>() - 4.0,
        Ctl::Select { items, selected, .. } => {
            let none = if *selected < items.len() { 0.0 } else { g.text_w("Choose…", sans(12.0, 400)) };
            (items.iter().map(|i| g.text_w(i, sans(12.0, 400))).fold(none, f32::max) + 38.0).min(190.0)
        }
        Ctl::Seg { items, .. } => items.iter().map(|i| g.text_w(i, sans(12.0, 400)) + 20.0).sum::<f32>() + 4.0,
        Ctl::Swatches { colors, .. } => colors.len() as f32 * 32.0 - 10.0,
        Ctl::Slider { .. } => 116.0 + 8.0 + 36.0,
        Ctl::Text(t) => g.text_w(t, sans(12.0, 400)),
        Ctl::Input { width, .. } => *width as f32,
        Ctl::Emoji { items, .. } => items.len() as f32 * 28.0 - 4.0,
    }
}

pub fn row_width(g: &Gfx, ctls: &[Ctl]) -> f32 {
    ctls.iter().map(|c| ctl_w(g, c)).sum::<f32>() + 8.0 * ctls.len().saturating_sub(1) as f32
}

fn stat_cols(n: usize, w: f32) -> usize {
    if w < 520.0 { 2.min(n.max(1)) } else { 4.min(n.max(1)) }
}

fn card_cols(w: f32, n: usize) -> usize {
    let mut cols = (((w + GAP) / (200.0 + GAP)).floor() as usize).clamp(1, n.max(1));
    while cols > 2 && !n.is_multiple_of(cols) && (n % cols) * 2 < cols {
        cols -= 1;
    }
    cols
}

struct Row {
    h: f32,
    stacked: bool,
    lx: f32,
    lw: f32,
    sub: Vec<String>,
}

fn row(g: &Gfx, f: &Field, w: f32) -> Row {
    let lx = 12.0 + if f.dot.is_some() { 16.0 } else { 0.0 };
    let tw: f32 = f.trailing.iter().map(|c| ctl_w(g, c) + 10.0).sum::<f32>() + if f.link.is_some() { CHEVRON } else { 0.0 };
    let side = w - lx - tw - 16.0;
    let need = g.text_w(&f.label, sans(12.5, 400)).min(150.0) + 8.0;
    let stacked = !f.trailing.is_empty() && side < need;
    let lw = if stacked { w - lx - 12.0 } else { side.max(60.0) };
    let mut sub = f.sub.as_ref().map(|s| g.wrap(s, sans(11.0, 400), lw)).unwrap_or_default();
    if sub.len() > 3 {
        sub.truncate(3);
        if let Some(last) = sub.last_mut() {
            last.push('…');
        }
    }
    let text_h = 17.0 + 15.0 * sub.len() as f32;
    let h = if stacked { 10.0 + text_h + ROW_CTL_H + 6.0 } else { (18.0 + text_h).max(42.0) };
    Row { h, stacked, lx, lw, sub }
}

fn identity_grid(n: usize, w: f32) -> (usize, usize) {
    let cols = (((w - 28.0 + (ID_STEP - ID_CHIP)) / ID_STEP).floor() as usize).max(4);
    (cols, (n + 3).div_ceil(cols))
}

fn identity_h(n: usize, w: f32, open: bool) -> f32 {
    if !open {
        return 12.0 + ID_BADGE + 12.0;
    }
    let (_, rows) = identity_grid(n, w);
    12.0 + ID_BADGE + 14.0 + rows as f32 * ID_STEP + 10.0
}

fn step_rows(g: &Gfx, items: &[(String, String)], w: f32) -> Vec<(Vec<usize>, f32)> {
    let cols = if w >= 3.0 * 180.0 + 2.0 * GAP {
        items.len().clamp(1, 3)
    } else if w >= 2.0 * 180.0 + GAP {
        2.min(items.len().max(1))
    } else {
        1
    };
    let cw = (w - GAP * (cols - 1) as f32) / cols as f32;
    (0..items.len())
        .collect::<Vec<_>>()
        .chunks(cols)
        .map(|c| {
            let (inset, top) = if cols == 1 { (STEP_INDENT + 14.0, 40.0) } else { (28.0, 64.0) };
            let body = c.iter().map(|i| g.wrap(&items[*i].1, sans(12.0, 400), cw - inset).len()).max().unwrap_or(1);
            (c.to_vec(), top + body as f32 * 17.0)
        })
        .collect()
}

pub fn block_h(g: &Gfx, b: &Block, w: f32, first: bool) -> f32 {
    match b {
        Block::Title { .. } => 50.0,
        Block::Heading(_) => (if first { 0.0 } else { 22.0 }) + 24.0,
        Block::Note(t) => 6.0 + g.wrap(t, sans(12.0, 400), w).len() as f32 * 17.0 + 4.0,
        Block::Stats(items) => {
            let rows = items.len().div_ceil(stat_cols(items.len(), w));
            rows as f32 * (74.0 + GAP) - GAP
        }
        Block::Group(fields) => fields.iter().map(|f| row(g, f, w).h).sum::<f32>(),
        Block::Steps(items) => {
            let rows = step_rows(g, items, w);
            rows.iter().map(|r| r.1).sum::<f32>() + GAP * rows.len().saturating_sub(1) as f32
        }
        Block::Cards { items, .. } => {
            let cols = card_cols(w, items.len());
            (if first { 0.0 } else { GAP }) + items.len().div_ceil(cols) as f32 * (172.0 + GAP) - GAP
        }
        Block::Buttons(ctls) => 14.0 + button_rows(g, ctls, w).len() as f32 * BUTTON_ROW,
        Block::Identity { picks, open, .. } => identity_h(picks.len(), w, *open),
        Block::Banner { text, sub, ctls, .. } => (if first { 0.0 } else { 8.0 }) + banner_h(g, text, sub, ctls, w),
    }
}

const BUTTON_ROW: f32 = 34.0;

/// Which buttons go on which line: as many as fit `w`.
fn button_rows(g: &Gfx, ctls: &[Ctl], w: f32) -> Vec<Vec<usize>> {
    let mut rows: Vec<Vec<usize>> = Vec::new();
    let mut used = 0.0;
    for (i, c) in ctls.iter().enumerate() {
        let cw = ctl_w(g, c);
        match rows.last_mut() {
            Some(r) if used + 8.0 + cw <= w + 0.5 => {
                r.push(i);
                used += 8.0 + cw;
            }
            _ => {
                rows.push(vec![i]);
                used = cw;
            }
        }
    }
    rows
}

fn banner_h(g: &Gfx, text: &str, sub: &str, ctls: &[Ctl], w: f32) -> f32 {
    let iw = w - 28.0;
    let lines = |s: &str, f| if s.is_empty() { 0 } else { g.wrap(s, f, iw).len() };
    let buttons = button_rows(g, ctls, iw).len() as f32 * BUTTON_ROW;
    12.0 + lines(text, sans(13.0, 600)) as f32 * 18.0 + lines(sub, sans(12.0, 400)) as f32 * 17.0 + if buttons > 0.0 { 6.0 + buttons } else { 6.0 } + 6.0 + 10.0
}

/// Total height of `blocks` laid out `w` wide.
pub fn content_h(g: &Gfx, blocks: &[Block], w: f32) -> f32 {
    blocks.iter().enumerate().map(|(i, b)| block_h(g, b, w, i == 0)).sum()
}

fn panel(g: &Gfx, r: R) {
    g.round(r, 6.0, PANEL, 1.0);
    g.round_stroke(r, 6.0, PANEL_LINE, 1.0, 1.0);
}

#[allow(clippy::too_many_arguments)]
/// Paint `blocks` in a column at `x`, `w` wide, starting at `y`; collects click targets.
/// `press`: index (in `hits`) of the target being pressed, drawn pressed.
pub fn paint(g: &Gfx, blocks: &[Block], x: f32, y: f32, w: f32, hits: &mut Vec<Hit>, press: Option<usize>, view: R) {
    let mut y = y;
    for (i, b) in blocks.iter().enumerate() {
        let h = block_h(g, b, w, i == 0);
        // Only what's visible is drawn, but every target is collected (inputs need theirs).
        paint_block(g, b, x, y, w, i == 0, hits, press, y + h >= view.y && y <= view.b());
        y += h;
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_block(g: &Gfx, b: &Block, x: f32, y: f32, w: f32, first: bool, hits: &mut Vec<Hit>, press: Option<usize>, visible: bool) {
    // Drawing calls outside the visible part are cheap no-ops for Direct2D, but text
    // layout isn't: skip painting when off screen, keep the targets.
    let g_draw = visible;
    match b {
        Block::Title { text: t, sub, dot } => {
            if !g_draw {
                return;
            }
            let mut tx = x;
            if let Some(c) = dot {
                g.round(R::new(x, y + 6.0, 10.0, 10.0), 2.0, *c, 1.0);
                tx += 18.0;
            }
            g.text(t, tx, y, sans(15.0, 600), TEXT, 1.0, w - (tx - x));
            g.text(sub, x, y + 24.0, sans(11.5, 400), MUTED, 1.0, w);
        }
        Block::Heading(t) => {
            if g_draw {
                let y = y + if first { 0.0 } else { 22.0 };
                g.text(t, x, y - 2.0, sans(13.0, 600), TEXT2, 1.0, w);
            }
        }
        Block::Note(t) => {
            if g_draw {
                let f = sans(12.0, 400);
                for (i, l) in g.wrap(t, f, w).iter().enumerate() {
                    g.text(l, x, y + 6.0 + i as f32 * 17.0, f, TEXT2, 1.0, w + 4.0);
                }
            }
        }
        Block::Stats(items) => {
            if !g_draw {
                return;
            }
            let cols = stat_cols(items.len(), w);
            let cw = (w - GAP * (cols - 1) as f32) / cols as f32;
            for (i, (v, l)) in items.iter().enumerate() {
                let (cx, cy) = (x + (i % cols) as f32 * (cw + GAP), y + (i / cols) as f32 * (74.0 + GAP));
                panel(g, R::new(cx, cy, cw, 74.0));
                g.text(v, cx + 14.0, cy + 10.0, mono(22.0, 500), TEXT, 1.0, cw - 28.0);
                g.text(l, cx + 14.0, cy + 46.0, sans(11.5, 400), MUTED, 1.0, cw - 28.0);
            }
        }
        Block::Group(fields) => {
            let rows: Vec<Row> = fields.iter().map(|f| row(g, f, w)).collect();
            let h: f32 = rows.iter().map(|r| r.h).sum();
            if g_draw {
                panel(g, R::new(x, y, w, h));
            }
            let mut fy = y;
            for (i, (f, r)) in fields.iter().zip(&rows).enumerate() {
                if g_draw && i > 0 {
                    g.fill(R::new(x + 1.0, fy, w - 2.0, 1.0), LINE, 1.0);
                }
                let lx = x + r.lx;
                let text_h = 17.0 + 15.0 * r.sub.len() as f32;
                let ty = if r.stacked { fy + 10.0 } else { fy + (r.h - text_h) / 2.0 };
                if g_draw {
                    if let Some(c) = f.dot {
                        g.round(R::new(x + 12.0, ty + 5.0, 8.0, 8.0), 2.0, c, 1.0);
                    }
                    g.text(&f.label, lx, ty, sans(12.5, 400), TEXT, 1.0, r.lw);
                    for (j, l) in r.sub.iter().enumerate() {
                        g.text(l, lx, ty + 18.0 + j as f32 * 15.0, sans(11.0, 400), LABEL, 1.0, r.lw + 4.0);
                    }
                }
                ROW.with(|c| *c.borrow_mut() = f.label.clone());
                let first_hit = hits.len();
                let cy = if r.stacked { fy + r.h - 6.0 - ROW_CTL_H / 2.0 } else { fy + r.h / 2.0 };
                if r.stacked {
                    let mut cx = lx;
                    for c in &f.trailing {
                        paint_ctl(g, c, cx, cy, hits, press, g_draw);
                        cx += ctl_w(g, c) + 10.0;
                    }
                } else {
                    let mut rx = x + w - 12.0 - if f.link.is_some() { CHEVRON } else { 0.0 };
                    for c in f.trailing.iter().rev() {
                        rx -= ctl_w(g, c);
                        paint_ctl(g, c, rx, cy, hits, press, g_draw);
                        rx -= 10.0;
                    }
                }
                // A row with one switch: the whole row works it.
                if let ([Ctl::Switch { locked: false, .. }], [hit]) = (f.trailing.as_slice(), &mut hits[first_hit..]) {
                    hit.r = R::new(x + 1.0, fy + 1.0, w - 2.0, r.h - 2.0);
                }
                ROW.with(|c| c.borrow_mut().clear());
                if let Some(tag) = f.link {
                    let rr = R::new(x + 1.0, fy + if i > 0 { 1.0 } else { 0.0 }, w - 2.0, r.h - 1.0);
                    if g_draw {
                        if press == Some(hits.len()) {
                            g.fill(rr, 0xffffff, 0.04);
                        }
                        let (vx, vy) = (x + w - 16.0, fy + r.h / 2.0);
                        g.line(vx - 2.0, vy - 4.0, vx + 2.0, vy, MUTED, 1.0, 1.5);
                        g.line(vx + 2.0, vy, vx - 2.0, vy + 4.0, MUTED, 1.0, 1.5);
                    }
                    let state: Vec<&str> = f.trailing.iter().filter_map(|c| if let Ctl::Status { text, .. } = c { Some(text.as_str()) } else { None }).collect();
                    let mut name = f.label.clone();
                    for s in state.into_iter().chain(f.sub.as_deref()) {
                        name = format!("{name}, {s}");
                    }
                    hits.push(Hit::new(rr, tag, 0.0, name, Role::Button));
                }
                fy += r.h;
            }
        }
        Block::Steps(items) => {
            if !g_draw {
                return;
            }
            let rows = step_rows(g, items, w);
            let cols = rows.first().map_or(1, |r| r.0.len());
            let cw = (w - GAP * (cols - 1) as f32) / cols as f32;
            let mut ry = y;
            for (idx, h) in rows {
                for (k, i) in idx.iter().enumerate() {
                    let (i, (t, body)) = (*i, &items[*i]);
                    let (cx, y) = (x + k as f32 * (cw + GAP), ry);
                    panel(g, R::new(cx, y, cw, h));
                    g.circle(cx + 25.0, y + 23.0, 11.0, TEXT, 1.0);
                    let n = format!("{}", i + 1);
                    let f = sans(11.0, 700);
                    g.text(&n, cx + 25.0 - g.text_w(&n, f) / 2.0, y + 15.5, f, 0x151515, 1.0, 20.0);
                    let (tx, ty) = if cols == 1 { (cx + STEP_INDENT, y + 14.0) } else { (cx + 14.0, y + 42.0) };
                    let bw = cw - (tx - cx) - 14.0;
                    g.text(t, tx, ty, sans(12.5, 600), TEXT, 1.0, bw);
                    let f = sans(12.0, 400);
                    for (j, l) in g.wrap(body, f, bw).iter().enumerate() {
                        g.text(l, tx, ty + 18.0 + j as f32 * 17.0, f, MUTED, 1.0, bw + 4.0);
                    }
                }
                ry += h + GAP;
            }
        }
        Block::Cards { items, selected, tag, color } => {
            let y = if first { y } else { y + GAP };
            let cols = card_cols(w, items.len());
            let cw = (w - GAP * (cols - 1) as f32) / cols as f32;
            for (i, (name, sub)) in items.iter().enumerate() {
                let (cx, cy) = (x + (i % cols) as f32 * (cw + GAP), y + (i / cols) as f32 * (172.0 + GAP));
                let r = R::new(cx, cy, cw, 172.0);
                if g_draw {
                    panel(g, r);
                    let pv = R::new(cx + 1.0, cy + 1.0, cw - 2.0, 117.0);
                    g.clip(pv);
                    g.fill(pv, 0x11141b, 1.0);
                    preview(g, i, pv, *color);
                    g.unclip();
                    g.fill(R::new(cx + 1.0, cy + 118.0, cw - 2.0, 1.0), PANEL_LINE, 1.0);
                    g.text(name, cx + 12.0, cy + 127.0, sans(13.0, 600), TEXT, 1.0, cw - 24.0);
                    g.text(sub, cx + 12.0, cy + 147.0, sans(11.5, 400), MUTED, 1.0, cw - 24.0);
                    if i == *selected {
                        g.round_stroke(R::new(cx - 3.0, cy - 3.0, cw + 6.0, 178.0), 8.0, AMBER, 1.0, 2.0);
                    }
                }
                hits.push(Hit::new(r, *tag, i as f64, format!("{name}. {sub}"), Role::Choice(i == *selected)));
            }
        }
        Block::Banner { text, sub, tone, ctls } => {
            let y = if first { y } else { y + 8.0 };
            let h = banner_h(g, text, sub, ctls, w) - 10.0;
            let r = R::new(x, y, w, h);
            if g_draw {
                panel(g, r);
                g.round_stroke(r, 6.0, tone.color(), 0.9, 1.0);
                g.round(R::new(x, y + 8.0, 3.0, h - 16.0), 1.5, tone.color(), 1.0);
            }
            let mut ty = y + 10.0;
            for (s, f, step, c) in [(text, sans(13.0, 600), 18.0, TEXT), (sub, sans(12.0, 400), 17.0, TEXT2)] {
                if s.is_empty() {
                    continue;
                }
                for l in g.wrap(s, f, w - 28.0) {
                    if g_draw {
                        g.text(&l, x + 14.0, ty, f, c, 1.0, w - 24.0);
                    }
                    ty += step;
                }
            }
            ty += 6.0;
            for row in button_rows(g, ctls, w - 28.0) {
                let mut bx = x + 14.0;
                for i in row {
                    paint_ctl(g, &ctls[i], bx, ty + 14.0, hits, press, g_draw);
                    bx += ctl_w(g, &ctls[i]) + 8.0;
                }
                ty += BUTTON_ROW;
            }
        }
        Block::Identity { name, symbol, color, picks, open, name_tag, symbol_tag, pick_tag, more_tag, open_tag } => {
            let c = *color;
            if g_draw {
                panel(g, R::new(x, y, w, identity_h(picks.len(), w, *open)));
            }
            let y = y + 12.0;
            let b = R::new(x + 14.0, y, ID_BADGE, ID_BADGE);
            if g_draw {
                g.round(b, ID_BADGE * 0.26, c, 0.16);
                g.round_stroke(b, ID_BADGE * 0.26, c, 0.5, 1.0);
                let (mark, f, col) = match symbol.as_deref().filter(|s| !s.is_empty()) {
                    Some(sym) => (sym.to_string(), sans(28.0, 400), TEXT),
                    None => (initials(name), sans(21.0, 600), c),
                };
                g.text_aligned(&mark, b.x, b.y + (ID_BADGE - f.size * 1.36) / 2.0, f, col, 1.0, ID_BADGE, crate::gfx::Align::Center);
            }
            let change = if *open { "Hide the symbols" } else { "Change symbol" };
            hits.push(Hit::new(b, *open_tag, 0.0, change, Role::Button));
            let rx = x + 14.0 + ID_BADGE + 14.0;
            let rw = (x + w - 14.0 - rx).max(60.0);
            if g_draw {
                g.text("Name", rx, y - 2.0, sans(11.0, 400), LABEL, 1.0, rw);
            }
            let nr = R::new(rx, y + 14.0, rw, 26.0);
            if g_draw {
                g.round(nr, 6.0, CTL, 1.0);
                g.round_stroke(nr, 6.0, CTL_LINE, 1.0, 1.0);
            }
            hits.push(Hit { r: nr, tag: *name_tag, kind: HitKind::Input { text: name.clone(), placeholder: "Device name".into() }, name: "Name".into(), role: Role::Text });
            let cr = R::new(rx, y + 44.0, g.text_w(change, sans(12.0, 600)) + 12.0, 20.0);
            if g_draw {
                g.text(change, cr.x + 2.0, cr.y + 1.0, sans(12.0, 600), TEXT2, 1.0, rw);
                g.line(cr.x + 2.0, cr.b() - 2.0, cr.r() - 10.0, cr.b() - 2.0, MUTED, 1.0, 1.0);
            }
            hits.push(Hit::new(cr, *open_tag, 0.0, change, Role::Button));
            // The emoji panel types into a box kept out of sight.
            hits.push(Hit { r: R::new(-2000.0, -2000.0, 60.0, 24.0), tag: *symbol_tag, kind: HitKind::Input { text: symbol.clone().unwrap_or_default(), placeholder: String::new() }, name: "Symbol".into(), role: Role::Text });
            if !*open {
                return;
            }
            let (cols, _) = identity_grid(picks.len(), w);
            let gx = x + 14.0;
            let gy = y + ID_BADGE + 14.0;
            let cell = |i: usize, span: usize| R::new(gx + (i % cols) as f32 * ID_STEP, gy + (i / cols) as f32 * ID_STEP, ID_CHIP + (span - 1) as f32 * ID_STEP, ID_CHIP);
            let current = symbol.as_deref().unwrap_or("");
            let chip = |r: R, on: bool| {
                if g_draw {
                    g.round(r, 7.0, if on { 0x2e2614 } else { CTL }, 1.0);
                    g.round_stroke(r, 7.0, if on { AMBER } else { CTL_LINE }, 1.0, if on { 1.5 } else { 1.0 });
                }
            };
            let r0 = cell(0, 1);
            chip(r0, current.is_empty());
            if g_draw {
                g.text_aligned("Aa", r0.x, r0.y + 5.0, sans(11.0, 600), TEXT, 1.0, ID_CHIP, crate::gfx::Align::Center);
            }
            hits.push(Hit::new(r0, *pick_tag, 0.0, "Initials", Role::Choice(current.is_empty())));
            for (i, e) in picks.iter().enumerate() {
                let r = cell(i + 1, 1);
                chip(r, current == e.as_str());
                if g_draw {
                    g.text_aligned(e, r.x, r.y + 2.0, sans(14.0, 400), TEXT, 1.0, ID_CHIP, crate::gfx::Align::Center);
                }
                hits.push(Hit::new(r, *pick_tag, (i + 1) as f64, e.as_str(), Role::Choice(current == e.as_str())));
            }
            let k = picks.len() + 1;
            let k = if k % cols == cols - 1 { k + 1 } else { k };
            let rm = cell(k, 2);
            let custom = !current.is_empty() && !picks.iter().any(|e| e == current);
            chip(rm, custom);
            if g_draw {
                let label = if custom { format!("{current} More") } else { "More…".to_string() };
                g.text_aligned(&label, rm.x, rm.y + 5.0, sans(11.5, 600), if custom { TEXT } else { MUTED }, 1.0, rm.w, crate::gfx::Align::Center);
            }
            hits.push(Hit::new(rm, *more_tag, 0.0, "More symbols", Role::Button));
        }
        Block::Buttons(ctls) => {
            for (n, row) in button_rows(g, ctls, w).into_iter().enumerate() {
                let cy = y + 28.0 + n as f32 * BUTTON_ROW;
                let mut bx = x;
                for i in row {
                    let c = &ctls[i];
                    if let Ctl::Emoji { items, selected, tag } = c
                        && ctl_w(g, c) > w
                    {
                        let step = (w + 4.0) / items.len().max(1) as f32;
                        emoji_row(g, items, *selected, *tag, bx, cy, step, hits, g_draw);
                        continue;
                    }
                    paint_ctl(g, c, bx, cy, hits, press, g_draw);
                    bx += ctl_w(g, c) + 8.0;
                }
            }
        }
    }
}

/// A still picture of each crossing animation, in the chosen colour.
fn preview(g: &Gfx, style: usize, r: R, c: u32) {
    let seam = r.x + r.w * 0.6;
    let (top, h) = (r.y, r.h);
    let mid = top + h / 2.0;
    g.fill(R::new(seam, top, 1.0, h), 0xffffff, 0.1);
    match style {
        0 => {
            for (k, a) in [(1.0f32, 0.10), (0.7, 0.16), (0.42, 0.3), (0.18, 0.7)] {
                let (ew, eh) = (44.0 * k, 100.0 * (0.6 + 0.4 * k));
                ellipse(g, seam, mid, ew / 2.0, eh / 2.0, c, a);
            }
            ellipse(g, seam, mid, 3.0, 26.0, 0xffffff, 0.85);
        }
        1 => {
            // The edge bowed inward (a smooth curve from line segments).
            let mut prev = (seam, top);
            for i in 1..=24 {
                let t = i as f32 / 24.0;
                let y = top + h * t;
                let x = seam + 34.0 * 4.0 * t * (1.0 - t) * 0.75;
                g.line(prev.0, prev.1, x, y, c, 1.0, 2.0);
                prev = (x, y);
            }
        }
        2 => {
            for (i, (dy, len, dx)) in [(-40.0f32, 26.0f32, 10.0f32), (-24.0, 14.0, 34.0), (-9.0, 32.0, 6.0), (6.0, 18.0, 26.0), (20.0, 28.0, 14.0), (35.0, 12.0, 44.0), (46.0, 20.0, 4.0)]
                .iter()
                .enumerate()
            {
                g.line(seam + dx, mid + dy, seam + dx + len, mid + dy, c, 1.0 - i as f32 * 0.08, 2.0);
            }
        }
        3 => {
            for (k, a) in [(14.0, 0.9), (28.0, 0.55), (44.0, 0.3)] {
                g.circle_stroke(seam, mid, k, c, a, 1.5);
            }
        }
        _ => {
            for i in 0..14 {
                let a = (i as f32 + 1.0) / 14.0;
                let y = top + 10.0 + i as f32 * 5.0;
                g.fill(R::new(seam - 4.0, y, 9.0, 5.0), c, 0.12 * a);
                g.fill(R::new(seam - 1.0, y, 3.0, 5.0), c, a);
            }
            g.fill(R::new(seam - 1.0, top + 80.0, 3.0, 8.0), 0xffffff, 1.0);
        }
    }
}

fn ellipse(g: &Gfx, cx: f32, cy: f32, rx: f32, ry: f32, c: u32, a: f32) {
    // Few points are enough at preview size.
    let pts: Vec<(f32, f32)> = (0..32).map(|i| {
        let t = i as f32 / 32.0 * std::f32::consts::TAU;
        (cx + rx * t.cos(), cy + ry * t.sin())
    }).collect();
    g.polygon(&pts, Some((c, a)), None);
}

#[allow(clippy::too_many_arguments)]
fn emoji_row(g: &Gfx, items: &[String], selected: usize, tag: u32, x: f32, cy: f32, step: f32, hits: &mut Vec<Hit>, draw: bool) {
    let cell = (step - 4.0).clamp(20.0, 24.0);
    for (i, e) in items.iter().enumerate() {
        let r = R::new(x + i as f32 * step, cy - cell / 2.0, cell, cell);
        if draw {
            let on = i == selected;
            g.round(r, 6.0, if on { 0x2e2614 } else { CTL }, 1.0);
            g.round_stroke(r, 6.0, if on { AMBER } else { CTL_LINE }, 1.0, if on { 1.5 } else { 1.0 });
            g.text_aligned(e, r.x, r.y + cell * 0.08, sans(cell * 0.56, 400), TEXT, 1.0, cell, crate::gfx::Align::Center);
        }
        hits.push(Hit::new(r, tag, i as f64, e.as_str(), Role::Choice(i == selected)));
    }
}

/// One control with its left edge at `x`, vertically centred on `cy`.
#[allow(clippy::too_many_arguments)]
fn paint_ctl(g: &Gfx, c: &Ctl, x: f32, cy: f32, hits: &mut Vec<Hit>, press: Option<usize>, draw: bool) {
    let pressed = press == Some(hits.len());
    match c {
        Ctl::Switch { on, tag, locked } => {
            let r = R::new(x, cy - 11.0, 38.0, 22.0);
            if draw {
                let a = if *locked { 0.5 } else { 1.0 };
                g.round(r, 11.0, if *on { AMBER } else { 0x3a3a3f }, a);
                if !*on {
                    g.round_stroke(r, 11.0, CTL_LINE, a, 1.0);
                }
                let kx = if *on { x + 18.0 } else { x + 2.0 };
                g.circle(kx + 9.0, cy, 9.0, if *on { 0xffffff } else { 0xd9d9d9 }, a);
            }
            if !locked {
                hits.push(Hit::new(r, *tag, if *on { 0.0 } else { 1.0 }, in_row(""), Role::Toggle(*on)));
            }
        }
        Ctl::Status { text, tone } => {
            if draw {
                let col = tone.color();
                if *tone == Tone::Quiet {
                    g.circle_stroke(x + 3.5, cy, 3.0, col, 1.0, 1.0);
                } else {
                    g.circle(x + 3.5, cy, 3.5, col, 1.0);
                }
                let fg = if *tone == Tone::Quiet { MUTED } else { col };
                g.text(text, x + 13.0, cy - 8.5, sans(12.0, 600), fg, 1.0, 200.0);
            }
        }
        Ctl::Button { title, tag, look } => {
            let w = ctl_w(g, c);
            let r = R::new(x, cy - 13.0, w, 26.0);
            if draw {
                let (bg, line_c, fg) = match look {
                    Look::Normal => (Some(if pressed { 0x2b2b2b } else { CTL }), Some(CTL_LINE), TEXT),
                    Look::Primary => (Some(if pressed { 0xe09a00 } else { AMBER }), None, 0x131313),
                    Look::Ghost => (pressed.then_some(0x222222), None, MUTED),
                    Look::Danger => (pressed.then_some(0x222222), Some(CTL_LINE), BAD),
                };
                if let Some(bg) = bg {
                    g.round(r, 5.0, bg, 1.0);
                }
                if let Some(lc) = line_c {
                    g.round_stroke(r, 5.0, lc, 1.0, 1.0);
                }
                g.text_aligned(title, x, cy - 8.5, sans(12.5, 600), fg, 1.0, w, crate::gfx::Align::Center);
            }
            hits.push(Hit::new(r, *tag, 0.0, in_row(title), Role::Button));
        }
        Ctl::Keys(keys) => {
            if draw {
                let mut kx = x;
                let f = mono(11.0, 600);
                for k in keys {
                    let w = key_w(g, k);
                    g.round(R::new(kx, cy - 10.0, w, 22.0), 5.0, 0x3a3a3a, 1.0);
                    let r = R::new(kx, cy - 11.0, w, 22.0);
                    g.round(r, 5.0, 0x1f1f1f, 1.0);
                    g.round_stroke(r, 5.0, 0x3d3d3d, 1.0, 1.0);
                    g.text_aligned(k, kx, cy - 8.0, f, TEXT, 1.0, w, crate::gfx::Align::Center);
                    kx += w + 4.0;
                }
            }
        }
        Ctl::Select { items, selected, tag } => {
            let w = ctl_w(g, c);
            let r = R::new(x, cy - 13.0, w, 26.0);
            if draw {
                g.round(r, 5.0, CTL, 1.0);
                g.round_stroke(r, 5.0, CTL_LINE, 1.0, 1.0);
                let label = items.get(*selected).map(String::as_str).unwrap_or("Choose…");
                g.text(label, x + 10.0, cy - 8.0, sans(12.0, 400), TEXT, 1.0, w - 34.0);
                let (vx, vy) = (x + w - 15.0, cy + 1.0);
                g.line(vx - 3.5, vy - 1.5, vx, vy + 2.0, TEXT, 0.7, 1.5);
                g.line(vx, vy + 2.0, vx + 3.5, vy - 1.5, TEXT, 0.7, 1.5);
            }
            let now = items.get(*selected).map_or("not chosen", |s| s);
            hits.push(Hit { r, tag: *tag, kind: HitKind::Select { items: items.clone(), selected: *selected }, name: in_row(now), role: Role::List });
        }
        Ctl::Seg { items, selected, tag } => {
            let w = ctl_w(g, c);
            if draw {
                let r = R::new(x, cy - 13.0, w, 26.0);
                g.round(r, 7.0, 0x1f1f1f, 1.0);
                g.round_stroke(r, 7.0, CTL_LINE, 1.0, 1.0);
            }
            let f = sans(12.0, 400);
            let mut sx = x + 2.0;
            for (i, it) in items.iter().enumerate() {
                let iw = g.text_w(it, f) + 20.0;
                let r = R::new(sx, cy - 11.0, iw, 22.0);
                let on = i == *selected;
                if draw {
                    if on {
                        g.round(r, 5.0, 0x2c2c2c, 1.0);
                        g.fill(R::new(sx + 9.0, cy + 8.0, iw - 18.0, 2.0), AMBER, 1.0);
                    }
                    g.text(it, sx + 10.0, cy - 8.0, f, if on { AMBER } else { MUTED }, 1.0, iw);
                }
                hits.push(Hit::new(R::new(sx, cy - 13.0, iw, 26.0), *tag, i as f64, in_row(it), Role::Choice(on)));
                sx += iw;
            }
        }
        Ctl::Input { text, placeholder, tag, width } => {
            let r = R::new(x, cy - 12.0, *width as f32, 24.0);
            if draw {
                g.round(r, 5.0, CTL, 1.0);
                g.round_stroke(r, 5.0, CTL_LINE, 1.0, 1.0);
            }
            hits.push(Hit { r, tag: *tag, kind: HitKind::Input { text: text.clone(), placeholder: placeholder.clone() }, name: in_row(""), role: Role::Text });
        }
        Ctl::Emoji { items, selected, tag } => emoji_row(g, items, *selected, *tag, x, cy, 28.0, hits, draw),
        Ctl::Swatches { colors, selected, tag } => {
            for (i, col) in colors.iter().enumerate() {
                let sx = x + i as f32 * 32.0;
                let r = R::new(sx, cy - 11.0, 22.0, 22.0);
                if draw {
                    if i == *selected {
                        g.circle_stroke(sx + 11.0, cy, 14.0, TEXT, 1.0, 2.0);
                    }
                    crate::paint::as_is(|| g.circle(sx + 11.0, cy, 11.0, *col, 1.0));
                    g.circle_stroke(sx + 11.0, cy, 11.0, CTL_LINE, 1.0, 1.0);
                }
                hits.push(Hit::new(r, *tag, i as f64, in_row(&format!("colour {}", i + 1)), Role::Choice(i == *selected)));
            }
        }
        Ctl::Slider { steps, value, label, tag } => {
            let track = R::new(x + 8.0, cy - 2.0, 100.0, 4.0);
            if draw {
                let f = if *steps > 1 { *value as f32 / (*steps - 1) as f32 } else { 0.0 };
                g.round(track, 2.0, 0x2c2c2c, 1.0);
                g.round(R::new(track.x, track.y, track.w * f, 4.0), 2.0, AMBER, 1.0);
                let kx = track.x + track.w * f - 8.0;
                let knob = R::new(kx, cy - 8.0, 16.0, 16.0);
                g.round(knob, 3.0, TEXT, 1.0);
                g.round_stroke(knob, 3.0, CTL_LINE, 1.0, 1.0);
                let lf = mono(11.5, 400);
                g.text_aligned(label, x + 124.0, cy - 8.0, lf, MUTED, 1.0, 36.0, crate::gfx::Align::Right);
            }
            hits.push(Hit { r: R::new(x, cy - 12.0, 116.0, 24.0), tag: *tag, kind: HitKind::Slider { track, steps: *steps, value: *value }, name: in_row(label), role: Role::Slider });
        }
        Ctl::Text(t) => {
            if draw {
                g.text(t, x, cy - 8.0, sans(12.0, 400), MUTED, 1.0, 300.0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initials_from_names() {
        assert_eq!(initials("Work laptop"), "WL");
        assert_eq!(initials("iPhone"), "iP");
        assert_eq!(initials(""), "?");
    }

    #[test]
    fn five_cards_lay_out_three_and_two() {
        assert_eq!(card_cols(660.0, 5), 3);
        assert_eq!(card_cols(180.0, 5), 1);
    }
}
