//! Edge state machine, multi-device routing, key ownership and motion pipeline.
//!
//! Several targets (phones, tablets, TVs, computers) can be linked at once, each
//! assigned to one local screen edge. At most one is *active* (REMOTE) at a time.
//!
//! Core safety rule (key ownership): every key/button *down* is owned by the
//! side it was delivered to, and its *up* always goes to that same side —
//! regardless of what mode we are in when the up arrives. Keys still held when
//! leaving REMOTE are released on the target immediately and become `Orphan`,
//! so their later physical up is swallowed. Result: nothing can stay held on
//! either side.
//!
//! Routing contract for the caller: HID commands always belong to the target
//! named by the most recent `EnterRemote` or `SwitchRemote`, up to and including
//! the releases emitted just before the next `SwitchRemote` or `ExitRemote`.
//!
//! Placement: a target covers a `span` (fraction) of the edge it is attached to,
//! so several targets can share one edge. A target is attached either to the
//! local desktop's outer edge or, when `parent` is set, to a side of another
//! (absolute-mode) target — pushing past that side hops straight across, and
//! pushing back returns to the parent, without ever showing the local cursor.

use crate::geometry::{Point, Rect, Side};
use oc_hid::usage::{consumer, key};
use oc_hid::KeyboardReport;

pub type TargetId = u32;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Input {
    /// Keyboard page usage (positional). `repeat` = OS auto-repeat.
    Key { usage: u8, down: bool, repeat: bool },
    /// Raw device delta plus the current local cursor position.
    Motion { dx: f64, dy: f64, pos: Point },
    /// 0 = left, 1 = right, 2 = middle, 3 = back, 4 = forward.
    Button { index: u8, down: bool },
    /// Wheel ticks; +v = scroll up, +h = scroll right.
    Scroll { v: f64, h: f64 },
    /// Consumer page usage (media keys).
    Consumer { usage: u16, down: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Deliver the event to the local OS.
    Pass,
    /// Consume the event; the local OS never sees it.
    Swallow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnterReason {
    Edge,
    Hotkey,
    /// Requested from the UI ("control this device now").
    Manual,
}

/// Where a motion step leads.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Hop {
    Stay,
    /// Back toward the anchor: the parent device, or the local screen.
    Back,
    /// Into a chained child (slot) at `along` (0..1) of its attach side.
    Into(usize, f64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitReason {
    Edge,
    Hotkey,
    Failsafe,
    LinkLost,
    Suspended,
    /// D-pad mode: quick fling back toward the local screen.
    Fling,
    /// The active target was removed or reconfigured away.
    Removed,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Command {
    /// Hide the local cursor and pin it at `park`; route HID to `target`.
    EnterRemote { park: Point, via: EnterReason, target: TargetId },
    /// Show the local cursor again at `restore`; routing to `target` ends.
    ExitRemote { restore: Point, reason: ExitReason, target: TargetId },
    /// Control moves straight from one device to another (chained placement). The
    /// local cursor stays hidden; HID now routes to `to`. Everything held on `from`
    /// was released by the commands just before this one.
    SwitchRemote { from: TargetId, to: TargetId },
    /// A crossing to `target` was refused because the engine is on hold (secure
    /// input); the cursor stays on this Mac at `at`.
    Held { target: TargetId, at: Point },
    Keyboard(KeyboardReport),
    /// Scaled relative motion in HID counts (scheduler packs/coalesces).
    Motion { dx: i32, dy: i32 },
    Buttons(u8),
    Wheel { v: i32, h: i32 },
    Consumer(u16),
    /// Absolute target cursor position, 0..=ABS_MAX on both axes.
    Absolute { x: u16, y: u16 },
    /// Ctrl + Alt + V was pressed on `target` and every key is up again: the host
    /// app may now type its clipboard text there as keystrokes.
    TypeClipboard { target: TargetId },
    /// Zoom by `steps` wheel notches with Ctrl held (+ = in): what a pinch means on a
    /// PC. Sent as Ctrl down, wheel, Ctrl up, in that order.
    Zoom { steps: i32 },
}

/// How a target is driven.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TargetMode {
    /// Relative HID mouse; the target cursor position is estimated pessimistically
    /// (Android phones/tablets, Android TV pointer, computers).
    Relative,
    /// Absolute pointer over a `width`×`height` (target points) screen: exact
    /// return and height carried over (iOS/iPadOS).
    Absolute { width: f64, height: f64 },
    /// TV navigation: motion → arrow keys every `step` counts, left click →
    /// Select, right → Back, middle → Home. Return with a fling or the hotkey.
    Dpad { step: f64 },
}

/// One linked device as the engine sees it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Target {
    pub id: TargetId,
    /// Local screen edge that leads to this device.
    pub edge: Side,
    pub mode: TargetMode,
    /// Multiplier from local device counts to target counts/points.
    pub sensitivity: f64,
    /// Multiplier for wheel ticks (negative flips direction).
    pub scroll_scale: f64,
    /// Relative mode: estimated target extent along the warp axis, in HID counts.
    pub remote_depth: f64,
    /// Relative mode: right click → Back, middle → Home (TVs ignore those buttons).
    pub tv_buttons: bool,
    /// Share of the attach edge this target covers, as fractions 0..=1 along it
    /// (top→bottom on left/right edges, left→right on top/bottom edges).
    pub span: (f64, f64),
    /// `None`: attached to the local desktop's outer `edge`. `Some(p)`: attached to
    /// side `edge` of target `p`. An absolute-mode parent knows its pointer exactly; a
    /// relative one leads on from an estimate (see `rel_size`).
    pub parent: Option<TargetId>,
    /// Relative mode: the screen's assumed size in HID counts (width, height), used to
    /// estimate where the pointer is so devices beside this one can be reached. Sized
    /// generously: too big costs a firmer push at the far side, too small would hop
    /// before the pointer gets there.
    pub rel_size: (f64, f64),
}

impl Target {
    pub fn new(id: TargetId, edge: Side, mode: TargetMode) -> Self {
        Self {
            id,
            edge,
            mode,
            sensitivity: 1.0,
            scroll_scale: 1.0,
            remote_depth: 1400.0,
            tv_buttons: false,
            span: (0.0, 1.0),
            parent: None,
            rel_size: (1400.0, 1400.0),
        }
    }
}

fn span_hit(span: (f64, f64), f: f64) -> bool {
    f >= span.0 - 1e-9 && f <= span.1 + 1e-9
}

/// Fraction along the parent's side → fraction along the child's own side.
fn to_child(span: (f64, f64), f: f64) -> f64 {
    let len = span.1 - span.0;
    if len < 1e-9 { 0.5 } else { ((f - span.0) / len).clamp(0.0, 1.0) }
}

/// Fraction along the child's side → fraction along the parent's side.
fn to_parent(span: (f64, f64), f: f64) -> f64 {
    span.0 + f.clamp(0.0, 1.0) * (span.1 - span.0)
}

fn vertical(side: Side) -> bool {
    matches!(side, Side::Left | Side::Right)
}

/// Absolute position on `side` of a w×h target screen, `along` 0..1 down/across it.
fn side_pos(side: Side, along: f64, w: f64, h: f64) -> (f64, f64) {
    let (mx, my) = ((w - 1.0).max(0.0), (h - 1.0).max(0.0));
    let a = along.clamp(0.0, 1.0);
    match side {
        Side::Left => (0.0, a * my),
        Side::Right => (mx, a * my),
        Side::Top => (a * mx, 0.0),
        Side::Bottom => (a * mx, my),
    }
}

/// Where `abs` sits along `side` of a w×h target screen (0..1).
fn along_on(side: Side, abs: (f64, f64), w: f64, h: f64) -> f64 {
    let (mx, my) = ((w - 1.0).max(1.0), (h - 1.0).max(1.0));
    if vertical(side) { (abs.1 / my).clamp(0.0, 1.0) } else { (abs.0 / mx).clamp(0.0, 1.0) }
}

/// Global tuning shared by all targets.
#[derive(Clone, Debug)]
pub struct Config {
    /// Outward counts needed (with decay) to cross an edge. Rejects resting/brushing.
    pub push_threshold: f64,
    /// Decay time constant of the push accumulator.
    pub push_tau_ms: f64,
    /// Dead zone near corners of an edge (hot corners, close buttons).
    pub corner_px: f64,
    /// Relative mode: pessimism factor for motion *away* from the return edge (>1
    /// so the estimate never reaches the return edge before the real cursor does).
    pub away_factor: f64,
    /// Relative mode: on entry, slam the target cursor against its return edge.
    pub edge_slam: bool,
    /// After returning, block re-entry for this long (prevents ping-pong).
    pub rearm_cooldown_ms: f64,
    /// Left-Ctrl ×3 within this window forces LOCAL.
    pub failsafe_window_ms: f64,
    /// D-pad: minimum time between arrow steps (like a real remote's repeat).
    pub dpad_min_interval_ms: f64,
    /// D-pad: fling strength toward the local screen that returns control.
    pub fling_threshold: f64,
    pub fling_tau_ms: f64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            push_threshold: 12.0,
            push_tau_ms: 150.0,
            corner_px: 8.0,
            away_factor: 2.0,
            edge_slam: true,
            rearm_cooldown_ms: 400.0,
            failsafe_window_ms: 700.0,
            dpad_min_interval_ms: 110.0,
            fling_threshold: 400.0,
            fling_tau_ms: 120.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Owner {
    Local,
    Remote,
    /// Released on the target already; swallow the physical up.
    Orphan,
}

/// What a remote button press was turned into, so its release mirrors it exactly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ButtonOut {
    Mouse,
    Key(u8),
    Consumer(u16),
    Nothing,
}

const BUTTONS: usize = 5;
const ARROW_RIGHT: u8 = 0x4F;
const ARROW_LEFT: u8 = 0x50;
const ARROW_DOWN: u8 = 0x51;
const ARROW_UP: u8 = 0x52;
const DIGIT_1: u8 = 0x1E;
const DIGIT_9: u8 = 0x26;
const DIGIT_0: u8 = 0x27;

struct Slot {
    t: Target,
    link: bool,
}

pub struct Engine {
    cfg: Config,
    displays: Vec<Rect>,
    targets: Vec<Slot>,
    active: Option<usize>,
    last_target: Option<TargetId>,

    key_owner: [Option<Owner>; 256],
    physical: [bool; 256],
    /// Remote-owned held keyboard keys in press order (drives the 6KRO report).
    remote_keys: Vec<u8>,
    /// Keys synthesized from mouse buttons (D-pad Select).
    extra_keys: Vec<u8>,

    btn_owner: [Option<Owner>; BUTTONS],
    btn_out: [ButtonOut; BUTTONS],
    local_buttons: u8,
    remote_buttons: u8,
    consumer_owner: Option<Owner>,

    push: f64,
    push_ms: f64,
    push_slot: Option<usize>,
    park: Point,
    depth: f64,
    abs: (f64, f64),
    entry_display: Option<Rect>,
    frac: (f64, f64),
    scroll_frac: (f64, f64),
    dpad_acc: (f64, f64),
    dpad_last_ms: f64,
    fling: f64,
    fling_ms: f64,
    last_exit_ms: f64,
    /// Crossings are refused (secure input is on).
    hold: bool,
    /// Fraction along the attach side where the active target was entered.
    entry_along: f64,
    /// Which side of the active absolute target the push accumulator is filling.
    push_side: Option<Side>,
    /// Relative mode: push through a side that leads on to another device (kept apart
    /// from `push`, which the return path resets on every outward move).
    onward: f64,
    onward_ms: f64,
    onward_side: Option<Side>,
    /// The estimate (position, screen size) when the last hop left a relative device.
    hop_estimate: Option<((f64, f64), (f64, f64))>,

    ctrl_tap_armed: bool,
    ctrl_taps: [f64; 3],
    ctrl_tap_count: usize,
    /// Ctrl + Alt + V was pressed on the active target; fires once all keys are up.
    paste_armed: bool,
}

impl Engine {
    pub fn new(cfg: Config) -> Self {
        Self {
            cfg,
            displays: Vec::new(),
            targets: Vec::new(),
            active: None,
            last_target: None,
            key_owner: [None; 256],
            physical: [false; 256],
            remote_keys: Vec::with_capacity(8),
            extra_keys: Vec::with_capacity(2),
            btn_owner: [None; BUTTONS],
            btn_out: [ButtonOut::Nothing; BUTTONS],
            local_buttons: 0,
            remote_buttons: 0,
            consumer_owner: None,
            push: 0.0,
            push_ms: 0.0,
            push_slot: None,
            park: Point::default(),
            depth: 0.0,
            abs: (0.0, 0.0),
            onward: 0.0,
            onward_ms: 0.0,
            onward_side: None,
            hop_estimate: None,
            entry_display: None,
            frac: (0.0, 0.0),
            scroll_frac: (0.0, 0.0),
            dpad_acc: (0.0, 0.0),
            dpad_last_ms: f64::NEG_INFINITY,
            fling: 0.0,
            fling_ms: 0.0,
            last_exit_ms: f64::NEG_INFINITY,
            hold: false,
            entry_along: 0.5,
            push_side: None,
            ctrl_tap_armed: false,
            paste_armed: false,
            ctrl_taps: [0.0; 3],
            ctrl_tap_count: 0,
        }
    }

    pub fn config(&self) -> &Config {
        &self.cfg
    }

    pub fn is_remote(&self) -> bool {
        self.active.is_some()
    }

    /// Where the pointer was believed to be when the last hop left a relative device
    /// (for the log: tells whether hops come early or late). Taken once.
    pub fn take_hop_estimate(&mut self) -> Option<((f64, f64), (f64, f64))> {
        self.hop_estimate.take()
    }

    pub fn active_target(&self) -> Option<TargetId> {
        self.active.map(|i| self.targets[i].t.id)
    }

    pub fn is_linked(&self, id: TargetId) -> bool {
        self.targets.iter().any(|s| s.t.id == id && s.link)
    }

    /// True if target `id` sits on the local desktop's edge at `pos`'s place along it
    /// (used to light the edge only where that device actually is).
    pub fn covers(&self, id: TargetId, pos: Point) -> bool {
        self.targets
            .iter()
            .find(|s| s.t.id == id)
            .is_some_and(|s| s.t.parent.is_none() && span_hit(s.t.span, self.desktop_along(s.t.edge, pos)))
    }

    pub fn set_displays(&mut self, displays: Vec<Rect>) {
        self.displays = displays;
    }

    /// Replace the target list (devices added/removed/reconfigured). Link state is
    /// kept per id. If the active target disappears, control returns safely.
    pub fn set_targets(&mut self, now: f64, targets: Vec<Target>, out: &mut Vec<Command>) {
        let active_id = self.active_target();
        if let Some(id) = active_id
            && !targets.iter().any(|t| t.id == id) {
                self.exit(now, ExitReason::Removed, out);
            }
        let still_active = self.active_target();
        let old: Vec<(TargetId, bool)> = self.targets.iter().map(|s| (s.t.id, s.link)).collect();
        self.targets = targets
            .into_iter()
            .map(|t| {
                let link = old.iter().any(|&(id, l)| id == t.id && l);
                Slot { t, link }
            })
            .collect();
        self.active = still_active.and_then(|id| self.targets.iter().position(|s| s.t.id == id));
        self.push_slot = None;
        self.push = 0.0;
    }

    /// Transport readiness of one target (connected and subscribed). Losing the
    /// link of the active target forces LOCAL.
    pub fn set_link(&mut self, now: f64, id: TargetId, ready: bool, out: &mut Vec<Command>) {
        let Some(i) = self.targets.iter().position(|s| s.t.id == id) else { return };
        self.targets[i].link = ready;
        if !ready && self.active == Some(i) {
            self.exit(now, ExitReason::LinkLost, out);
        }
    }

    /// Sleep, screen lock, secure input, shutdown: always return to LOCAL safely.
    pub fn suspend(&mut self, now: f64, out: &mut Vec<Command>) {
        self.exit(now, ExitReason::Suspended, out);
    }

    /// Refuse every crossing while `on` (secure input), returning first if remote.
    /// A refused crossing emits `Command::Held` instead of `EnterRemote`.
    pub fn set_hold(&mut self, now: f64, on: bool, out: &mut Vec<Command>) {
        self.hold = on;
        if on {
            self.suspend(now, out);
        }
    }

    /// Toggle as if the hotkey were pressed (used by UI / CLI).
    pub fn toggle(&mut self, now: f64, pos: Point, out: &mut Vec<Command>) {
        if self.is_remote() {
            self.exit(now, ExitReason::Hotkey, out);
        } else if let Some(i) = self.hotkey_slot() {
            self.enter(i, pos, EnterReason::Hotkey, out);
        }
    }

    /// Start controlling a specific target now (UI "control this device").
    pub fn enter_target(&mut self, now: f64, id: TargetId, pos: Point, out: &mut Vec<Command>) {
        let Some(i) = self.targets.iter().position(|s| s.t.id == id && s.link) else { return };
        if self.active == Some(i) {
            return;
        }
        self.exit(now, ExitReason::Hotkey, out);
        self.enter(i, pos, EnterReason::Manual, out);
    }

    pub fn handle(&mut self, now: f64, input: Input, out: &mut Vec<Command>) -> Verdict {
        match input {
            Input::Key { usage, down, repeat } => self.on_key(now, usage, down, repeat, out),
            Input::Motion { dx, dy, pos } => self.on_motion(now, dx, dy, pos, out),
            Input::Button { index, down } => self.on_button(index, down, out),
            Input::Scroll { v, h } => self.on_scroll(now, v, h, out),
            Input::Consumer { usage, down } => self.on_consumer(usage, down, out),
        }
    }

    fn at(&self) -> Option<Target> {
        self.active.map(|i| self.targets[i].t)
    }

    fn hotkey_slot(&self) -> Option<usize> {
        if let Some(id) = self.last_target
            && let Some(i) = self.targets.iter().position(|s| s.t.id == id && s.link) {
                return Some(i);
            }
        self.targets.iter().position(|s| s.link)
    }

    // ---------------------------------------------------------------- keys

    fn ctrl_held(&self) -> bool {
        self.physical[key::LEFT_CTRL as usize] || self.physical[key::RIGHT_CTRL as usize]
    }

    fn alt_held(&self) -> bool {
        self.physical[key::LEFT_ALT as usize] || self.physical[key::RIGHT_ALT as usize]
    }

    fn on_key(&mut self, now: f64, u: u8, down: bool, repeat: bool, out: &mut Vec<Command>) -> Verdict {
        let ui = u as usize;
        let remote = self.is_remote();

        if down && repeat {
            // Targets generate their own typematic repeat; never forward OS repeats.
            return match (self.key_owner[ui], remote) {
                (Some(Owner::Local) | None, false) => Verdict::Pass,
                _ => Verdict::Swallow,
            };
        }

        if down {
            self.physical[ui] = true;
            // Failsafe tap tracking: a "tap" is LeftCtrl down→up with nothing in between.
            self.ctrl_tap_armed = u == key::LEFT_CTRL;
            if u != key::LEFT_CTRL {
                self.ctrl_tap_count = 0;
            }

            // Hotkey: Ctrl + Alt + W toggles. W never reaches either side.
            if u == key::W && self.ctrl_held() && self.alt_held() {
                self.key_owner[ui] = Some(Owner::Orphan);
                let p = self.park;
                self.toggle(now, p, out);
                return Verdict::Swallow;
            }

            // Ctrl + Alt + V on a device: type this computer's clipboard there. It
            // starts when the chord is fully released, so the typed text isn't
            // modified by the Ctrl and Alt still held on the device.
            if u == key::V && remote && self.ctrl_held() && self.alt_held() {
                self.key_owner[ui] = Some(Owner::Orphan);
                self.paste_armed = true;
                return Verdict::Swallow;
            }

            // Ctrl + Alt + 0: home. From any device, however deep in a chain, straight
            // back to this computer, where the pointer left it. On this computer it's
            // an ordinary key press.
            if u == DIGIT_0 && remote && self.ctrl_held() && self.alt_held() {
                self.key_owner[ui] = Some(Owner::Orphan);
                self.exit(now, ExitReason::Hotkey, out);
                return Verdict::Swallow;
            }

            // Ctrl + Alt + 1…9 jumps straight to device N (list order); the same
            // chord on the active device comes back. The digit reaches no one.
            if (DIGIT_1..=DIGIT_9).contains(&u) && self.ctrl_held() && self.alt_held() {
                self.key_owner[ui] = Some(Owner::Orphan);
                if let Some(id) = self.targets.get((u - DIGIT_1) as usize).map(|s| s.t.id) {
                    if self.active_target() == Some(id) {
                        self.exit(now, ExitReason::Hotkey, out);
                    } else {
                        let p = self.park;
                        self.enter_target(now, id, p, out);
                    }
                }
                return Verdict::Swallow;
            }

            return if remote {
                self.key_owner[ui] = Some(Owner::Remote);
                if !self.remote_keys.contains(&u) {
                    self.remote_keys.push(u);
                }
                self.emit_keyboard(out);
                Verdict::Swallow
            } else {
                self.key_owner[ui] = Some(Owner::Local);
                Verdict::Pass
            };
        }

        // key up
        self.physical[ui] = false;
        if u == key::LEFT_CTRL && self.ctrl_tap_armed {
            self.register_ctrl_tap(now, out);
        }
        self.ctrl_tap_armed = false;

        let verdict = match self.key_owner[ui].take() {
            None | Some(Owner::Local) => Verdict::Pass,
            Some(Owner::Orphan) => Verdict::Swallow,
            Some(Owner::Remote) => {
                self.remote_keys.retain(|&k| k != u);
                self.emit_keyboard(out);
                Verdict::Swallow
            }
        };
        if self.paste_armed && !self.physical.iter().any(|&held| held) {
            self.paste_armed = false;
            if let Some(t) = self.at() {
                out.push(Command::TypeClipboard { target: t.id });
            }
        }
        verdict
    }

    fn register_ctrl_tap(&mut self, now: f64, out: &mut Vec<Command>) {
        let w = self.cfg.failsafe_window_ms;
        let mut kept = [0.0; 3];
        let mut n = 0;
        for &t in &self.ctrl_taps[..self.ctrl_tap_count] {
            if now - t <= w {
                kept[n] = t;
                n += 1;
            }
        }
        if n == 3 {
            kept.copy_within(1..3, 0);
            n = 2;
        }
        kept[n] = now;
        n += 1;
        self.ctrl_taps = kept;
        self.ctrl_tap_count = n;
        if n == 3 {
            self.ctrl_tap_count = 0;
            self.exit(now, ExitReason::Failsafe, out);
        }
    }

    fn held_report(&self, extra: Option<u8>) -> KeyboardReport {
        KeyboardReport::from_held(self.remote_keys.iter().chain(self.extra_keys.iter()).copied().chain(extra))
    }

    fn emit_keyboard(&self, out: &mut Vec<Command>) {
        out.push(Command::Keyboard(self.held_report(None)));
    }

    /// Press-and-release a key on the target (D-pad arrows); the scheduler holds it
    /// long enough for the host to register.
    fn tap_key(&self, usage: u8, out: &mut Vec<Command>) {
        out.push(Command::Keyboard(self.held_report(Some(usage))));
        out.push(Command::Keyboard(self.held_report(None)));
    }

    // ------------------------------------------------------------- buttons

    fn on_button(&mut self, index: u8, down: bool, out: &mut Vec<Command>) -> Verdict {
        let i = index as usize;
        if i >= BUTTONS {
            return if self.is_remote() { Verdict::Swallow } else { Verdict::Pass };
        }
        let bit = 1u8 << i;
        if down {
            let Some(t) = self.at() else {
                self.btn_owner[i] = Some(Owner::Local);
                self.local_buttons |= bit;
                return Verdict::Pass;
            };
            let kind = match t.mode {
                TargetMode::Dpad { .. } => match i {
                    0 => ButtonOut::Key(key::ENTER),
                    1 | 3 => ButtonOut::Consumer(consumer::AC_BACK),
                    2 => ButtonOut::Consumer(consumer::AC_HOME),
                    _ => ButtonOut::Nothing,
                },
                _ if t.tv_buttons => match i {
                    1 | 3 => ButtonOut::Consumer(consumer::AC_BACK),
                    2 => ButtonOut::Consumer(consumer::AC_HOME),
                    _ => ButtonOut::Mouse,
                },
                _ => ButtonOut::Mouse,
            };
            self.btn_owner[i] = Some(Owner::Remote);
            self.btn_out[i] = kind;
            match kind {
                ButtonOut::Mouse => {
                    self.remote_buttons |= bit;
                    out.push(Command::Buttons(self.remote_buttons));
                }
                ButtonOut::Key(u) => {
                    if !self.extra_keys.contains(&u) {
                        self.extra_keys.push(u);
                    }
                    self.emit_keyboard(out);
                }
                ButtonOut::Consumer(u) => out.push(Command::Consumer(u)),
                ButtonOut::Nothing => {}
            }
            Verdict::Swallow
        } else {
            match self.btn_owner[i].take() {
                None | Some(Owner::Local) => {
                    self.local_buttons &= !bit;
                    Verdict::Pass
                }
                Some(Owner::Orphan) => Verdict::Swallow,
                Some(Owner::Remote) => {
                    match self.btn_out[i] {
                        ButtonOut::Mouse => {
                            self.remote_buttons &= !bit;
                            out.push(Command::Buttons(self.remote_buttons));
                        }
                        ButtonOut::Key(u) => {
                            self.extra_keys.retain(|&k| k != u);
                            self.emit_keyboard(out);
                        }
                        ButtonOut::Consumer(_) => out.push(Command::Consumer(0)),
                        ButtonOut::Nothing => {}
                    }
                    Verdict::Swallow
                }
            }
        }
    }

    // -------------------------------------------------------------- scroll

    fn on_scroll(&mut self, now: f64, v: f64, h: f64, out: &mut Vec<Command>) -> Verdict {
        let Some(t) = self.at() else { return Verdict::Pass };
        let fv = v * t.scroll_scale + self.scroll_frac.0;
        let fh = h * t.scroll_scale + self.scroll_frac.1;
        let (iv, ih) = (fv.trunc(), fh.trunc());
        self.scroll_frac = (fv - iv, fh - ih);
        if iv == 0.0 && ih == 0.0 {
            return Verdict::Swallow;
        }
        if let TargetMode::Dpad { .. } = t.mode {
            // Wheel steps the D-pad, rate-limited like motion.
            if now - self.dpad_last_ms >= self.cfg.dpad_min_interval_ms {
                let usage = if iv.abs() >= ih.abs() {
                    if iv > 0.0 { ARROW_UP } else { ARROW_DOWN }
                } else if ih > 0.0 {
                    ARROW_RIGHT
                } else {
                    ARROW_LEFT
                };
                self.tap_key(usage, out);
                self.dpad_last_ms = now;
            }
        } else {
            out.push(Command::Wheel { v: iv as i32, h: ih as i32 });
        }
        Verdict::Swallow
    }

    // ------------------------------------------------------------ consumer

    fn on_consumer(&mut self, usage: u16, down: bool, out: &mut Vec<Command>) -> Verdict {
        let remote = self.is_remote();
        if down {
            if remote {
                self.consumer_owner = Some(Owner::Remote);
                out.push(Command::Consumer(usage));
                Verdict::Swallow
            } else {
                self.consumer_owner = Some(Owner::Local);
                Verdict::Pass
            }
        } else {
            match self.consumer_owner.take() {
                None | Some(Owner::Local) => {
                    if remote { Verdict::Swallow } else { Verdict::Pass }
                }
                Some(Owner::Orphan) => Verdict::Swallow,
                Some(Owner::Remote) => {
                    out.push(Command::Consumer(0));
                    Verdict::Swallow
                }
            }
        }
    }

    // -------------------------------------------------------------- motion

    fn on_motion(&mut self, now: f64, dx: f64, dy: f64, pos: Point, out: &mut Vec<Command>) -> Verdict {
        let Some(t) = self.at() else {
            self.park = pos;
            if let Some((slot, park)) = self.local_push(now, dx, dy, pos) {
                if self.hold {
                    // Re-arm only after the cooldown, so a held push reports once per shove.
                    self.last_exit_ms = now;
                    out.push(Command::Held { target: self.targets[slot].t.id, at: pos });
                    return Verdict::Pass;
                }
                self.enter(slot, park, EnterReason::Edge, out);
                return Verdict::Swallow;
            }
            return Verdict::Pass;
        };
        let hop = match t.mode {
            TargetMode::Absolute { width, height } => self.absolute_motion(now, &t, dx, dy, width, height, out),
            TargetMode::Dpad { step } => {
                if self.dpad_motion(now, &t, dx, dy, step, out) { Hop::Back } else { Hop::Stay }
            }
            TargetMode::Relative => {
                let fx = dx * t.sensitivity + self.frac.0;
                let fy = dy * t.sensitivity + self.frac.1;
                let (ix, iy) = (fx.trunc(), fy.trunc());
                self.frac = (fx - ix, fy - iy);
                if ix != 0.0 || iy != 0.0 {
                    out.push(Command::Motion { dx: ix as i32, dy: iy as i32 });
                    let over = self.track_relative(&t, ix, iy);
                    if self.remote_buttons != 0 {
                        Hop::Stay
                    } else if self.remote_return(now, &t, ix, iy) {
                        Hop::Back
                    } else {
                        self.relative_onward(now, &t, over)
                    }
                } else {
                    Hop::Stay
                }
            }
        };
        match hop {
            Hop::Stay => {}
            Hop::Back => self.back(now, &t, out),
            Hop::Into(slot, along) => {
                let side = self.targets[slot].t.edge.opposite();
                self.switch(slot, along, side, out);
            }
        }
        Verdict::Swallow
    }

    /// Leave the active target toward its anchor: the parent device if it has one
    /// (and it is linked), otherwise the local screen.
    fn back(&mut self, now: f64, t: &Target, out: &mut Vec<Command>) {
        if let Some(pid) = t.parent
            && let Some(ps) = self.targets.iter().position(|s| s.t.id == pid && s.link)
        {
            let along = match t.mode {
                TargetMode::Absolute { width, height } => along_on(t.edge.opposite(), self.abs, width, height),
                _ => self.entry_along,
            };
            // `along` is on this device's side; the parent's matching side is `t.edge`.
            self.switch(ps, to_parent(t.span, along), t.edge, out);
            return;
        }
        let reason = if matches!(t.mode, TargetMode::Dpad { .. }) { ExitReason::Fling } else { ExitReason::Edge };
        self.exit(now, reason, out);
    }

    /// Hand control straight to another target, arriving on its `side` at `along`.
    fn switch(&mut self, slot: usize, along: f64, side: Side, out: &mut Vec<Command>) {
        let Some(from) = self.active_target() else { return };
        self.release_remote(out);
        let t = self.targets[slot].t;
        self.active = Some(slot);
        self.last_target = Some(t.id);
        self.depth = 0.0;
        self.push = 0.0;
        self.push_side = None;
        self.frac = (0.0, 0.0);
        self.scroll_frac = (0.0, 0.0);
        self.dpad_acc = (0.0, 0.0);
        self.fling = 0.0;
        self.onward = 0.0;
        self.onward_side = None;
        self.entry_along = along;
        out.push(Command::SwitchRemote { from, to: t.id });
        match t.mode {
            TargetMode::Absolute { width, height } => {
                self.abs = side_pos(side, along, width, height);
                out.push(Self::abs_command(self.abs, width, height));
            }
            TargetMode::Relative if self.cfg.edge_slam => {
                // Pin the cursor against the side we arrived through (estimate starts exact).
                let (ux, uy) = side.opposite().unit();
                let mag = (t.remote_depth * 3.0).min(30000.0);
                out.push(Command::Motion { dx: (-ux * mag) as i32, dy: (-uy * mag) as i32 });
                self.abs = side_pos(side, along, t.rel_size.0, t.rel_size.1);
                // Arriving through a side other than the way back (from a device beside
                // this one): the way back to the anchor is across the whole screen.
                self.depth = Self::depth_from(&t, self.abs);
            }
            _ => {}
        }
    }

    /// Relative mode: how far the estimated pointer is from the side leading back to
    /// the anchor, in the return path's terms (counts, at most `remote_depth`).
    fn depth_from(t: &Target, abs: (f64, f64)) -> f64 {
        let (w, h) = t.rel_size;
        let (mx, my) = ((w - 1.0).max(0.0), (h - 1.0).max(0.0));
        let d = match t.edge.opposite() {
            Side::Left => abs.0,
            Side::Right => mx - abs.0,
            Side::Top => abs.1,
            Side::Bottom => my - abs.1,
        };
        d.clamp(0.0, t.remote_depth)
    }

    /// LOCAL: accumulate outward push at an armed edge. Returns (slot, park point) on fire.
    fn local_push(&mut self, now: f64, dx: f64, dy: f64, pos: Point) -> Option<(usize, Point)> {
        let blocked = self.local_buttons != 0 || now - self.last_exit_ms < self.cfg.rearm_cooldown_ms;
        let Some(d) = self.display_for(pos) else {
            self.push = 0.0;
            return None;
        };

        let slot = self.targets.iter().position(|s| {
            s.link
                && s.t.parent.is_none()
                && Self::at_edge(s.t.edge, d, pos)
                && self.is_outer(s.t.edge, d, pos)
                && !self.in_corner(s.t.edge, d, pos)
                && span_hit(s.t.span, self.desktop_along(s.t.edge, pos))
        });
        let Some(slot) = slot.filter(|_| !blocked) else {
            self.push = 0.0;
            self.push_slot = None;
            return None;
        };
        let edge = self.targets[slot].t.edge;
        let outward = edge.outward(dx, dy);
        if self.push_slot != Some(slot) || outward < 0.0 {
            self.push = 0.0;
            self.push_slot = Some(slot);
        }
        if outward <= 0.0 {
            return None;
        }
        let dt = (now - self.push_ms).max(0.0);
        self.push = self.push * (-dt / self.cfg.push_tau_ms).exp() + outward;
        self.push_ms = now;
        if self.push < self.cfg.push_threshold {
            return None;
        }
        self.push = 0.0;
        // Park two pixels inside the edge so the restore point does not re-arm.
        let (ux, uy) = edge.unit();
        Some((slot, Point::new(pos.x - 2.0 * ux, pos.y - 2.0 * uy)))
    }

    fn at_edge(edge: Side, d: Rect, pos: Point) -> bool {
        match edge {
            Side::Right => pos.x >= d.max_x() - 1.5,
            Side::Left => pos.x <= d.x + 0.5,
            Side::Bottom => pos.y >= d.max_y() - 1.5,
            Side::Top => pos.y <= d.y + 0.5,
        }
    }

    /// Extent of the whole desktop along an edge's axis (global points).
    fn desktop_extent(&self, side: Side) -> (f64, f64) {
        let v = vertical(side);
        let lo = self.displays.iter().map(|d| if v { d.y } else { d.x }).fold(f64::INFINITY, f64::min);
        let hi = self.displays.iter().map(|d| if v { d.max_y() } else { d.max_x() }).fold(f64::NEG_INFINITY, f64::max);
        if lo.is_finite() && hi > lo { (lo, hi) } else { (0.0, 1.0) }
    }

    /// Where `p` lies along the desktop's `side` (0..1).
    fn desktop_along(&self, side: Side, p: Point) -> f64 {
        let (lo, hi) = self.desktop_extent(side);
        let c = if vertical(side) { p.y } else { p.x };
        ((c - lo) / (hi - lo)).clamp(0.0, 1.0)
    }

    /// Point just inside the desktop's outer `side` at fraction `along`.
    fn desktop_point(&self, side: Side, along: f64) -> Option<Point> {
        let (lo, hi) = self.desktop_extent(side);
        let c = lo + along.clamp(0.0, 1.0) * (hi - lo - 1.0).max(0.0);
        let inset = 2.0;
        let v = vertical(side);
        let on = self.displays.iter().filter(|d| if v { c >= d.y && c < d.max_y() } else { c >= d.x && c < d.max_x() });
        let d = match side {
            Side::Right => on.max_by(|a, b| a.max_x().total_cmp(&b.max_x())),
            Side::Left => on.min_by(|a, b| a.x.total_cmp(&b.x)),
            Side::Bottom => on.max_by(|a, b| a.max_y().total_cmp(&b.max_y())),
            Side::Top => on.min_by(|a, b| a.y.total_cmp(&b.y)),
        }?;
        Some(match side {
            Side::Right => Point::new(d.max_x() - inset, c),
            Side::Left => Point::new(d.x + inset, c),
            Side::Bottom => Point::new(c, d.max_y() - inset),
            Side::Top => Point::new(c, d.y + inset),
        })
    }

    fn display_for(&self, p: Point) -> Option<Rect> {
        if let Some(r) = self.displays.iter().find(|r| r.contains(p)) {
            return Some(*r);
        }
        self.displays.iter().copied().min_by(|a, b| a.dist2(p).total_cmp(&b.dist2(p)))
    }

    /// An edge is "outer" only if no other display continues past it at this point.
    fn is_outer(&self, edge: Side, d: Rect, p: Point) -> bool {
        const GAP: f64 = 2.0;
        !self.displays.iter().any(|e| {
            if *e == d {
                return false;
            }
            let span_y = p.y >= e.y && p.y < e.max_y();
            let span_x = p.x >= e.x && p.x < e.max_x();
            match edge {
                Side::Right => span_y && (e.x - d.max_x()).abs() < GAP,
                Side::Left => span_y && (e.max_x() - d.x).abs() < GAP,
                Side::Bottom => span_x && (e.y - d.max_y()).abs() < GAP,
                Side::Top => span_x && (e.max_y() - d.y).abs() < GAP,
            }
        })
    }

    fn in_corner(&self, edge: Side, d: Rect, p: Point) -> bool {
        let c = self.cfg.corner_px;
        match edge {
            Side::Left | Side::Right => p.y < d.y + c || p.y >= d.max_y() - c,
            Side::Top | Side::Bottom => p.x < d.x + c || p.x >= d.max_x() - c,
        }
    }

    /// Relative mode: update the pessimistic estimate of the target cursor's
    /// distance from the return edge; true when the user pushes through it.
    fn remote_return(&mut self, now: f64, t: &Target, ix: f64, iy: f64) -> bool {
        let away = t.edge.outward(ix, iy);
        if away > 0.0 {
            self.depth = (self.depth + away * self.cfg.away_factor).min(t.remote_depth);
            self.push = 0.0;
            return false;
        }
        let toward = -away;
        let overflow = if self.depth >= toward {
            self.depth -= toward;
            0.0
        } else {
            let o = toward - self.depth;
            self.depth = 0.0;
            o
        };
        if overflow <= 0.0 {
            return false;
        }
        self.accumulate_push(now, overflow)
    }

    /// Relative mode: move the estimate of the target's pointer, pinned to its screen
    /// like the real one. Returns the side pushed past and by how much, if any.
    fn track_relative(&mut self, t: &Target, ix: f64, iy: f64) -> Option<(Side, f64)> {
        let (w, h) = t.rel_size;
        let (mx, my) = ((w - 1.0).max(0.0), (h - 1.0).max(0.0));
        let (nx, ny) = (self.abs.0 + ix, self.abs.1 + iy);
        self.abs = (nx.clamp(0.0, mx), ny.clamp(0.0, my));
        let over = [(Side::Left, -nx), (Side::Right, nx - mx), (Side::Top, -ny), (Side::Bottom, ny - my)];
        over.into_iter().filter(|o| o.1 > 0.0).max_by(|a, b| a.1.total_cmp(&b.1))
    }

    /// Relative mode: pushing on past a side with a device beside it hops into that
    /// device. The side facing back is the return path's (`remote_return`).
    fn relative_onward(&mut self, now: f64, t: &Target, over: Option<(Side, f64)>) -> Hop {
        let Some((side, amount)) = over.filter(|(side, _)| *side != t.edge.opposite()) else {
            self.onward = 0.0;
            self.onward_side = None;
            return Hop::Stay;
        };
        let (w, h) = t.rel_size;
        let along = along_on(side, self.abs, w, h);
        let Some(child) = self.targets.iter().position(|s| s.link && s.t.parent == Some(t.id) && s.t.edge == side && span_hit(s.t.span, along)) else {
            return Hop::Stay;
        };
        if self.onward_side != Some(side) {
            self.onward = 0.0;
            self.onward_side = Some(side);
        }
        let dt = (now - self.onward_ms).max(0.0);
        self.onward = self.onward * (-dt / self.cfg.push_tau_ms).exp() + amount;
        self.onward_ms = now;
        if self.onward >= self.cfg.push_threshold {
            self.onward = 0.0;
            self.onward_side = None;
            self.hop_estimate = Some((self.abs, t.rel_size));
            Hop::Into(child, to_child(self.targets[child].t.span, along))
        } else {
            Hop::Stay
        }
    }

    fn accumulate_push(&mut self, now: f64, amount: f64) -> bool {
        let dt = (now - self.push_ms).max(0.0);
        self.push = self.push * (-dt / self.cfg.push_tau_ms).exp() + amount;
        self.push_ms = now;
        self.push >= self.cfg.push_threshold
    }

    /// Absolute mode: move the exact target cursor. Pushing through the side that
    /// faces the anchor goes back; through a side with a chained device, into it.
    #[allow(clippy::too_many_arguments)]
    fn absolute_motion(&mut self, now: f64, t: &Target, dx: f64, dy: f64, w: f64, h: f64, out: &mut Vec<Command>) -> Hop {
        let s = t.sensitivity;
        let (nx, ny) = (self.abs.0 + dx * s, self.abs.1 + dy * s);
        let (mx, my) = ((w - 1.0).max(0.0), (h - 1.0).max(0.0));

        if self.remote_buttons != 0 {
            // Dragging: iOS ignores absolute-pointer buttons, so a drag must be relative
            // motion with the button held. Keep the estimate, never exit mid-drag.
            let fx = dx * s + self.frac.0;
            let fy = dy * s + self.frac.1;
            let (ix, iy) = (fx.trunc(), fy.trunc());
            self.frac = (fx - ix, fy - iy);
            if ix != 0.0 || iy != 0.0 {
                out.push(Command::Motion { dx: ix as i32, dy: iy as i32 });
            }
            self.abs = (nx.clamp(0.0, mx), ny.clamp(0.0, my));
            self.push = 0.0;
            return Hop::Stay;
        }

        let prev = self.abs;
        self.abs = (nx.clamp(0.0, mx), ny.clamp(0.0, my));
        if self.abs != prev {
            out.push(Self::abs_command(self.abs, w, h));
        }
        // Which side (if any) the user is pushing through, and how hard.
        let over = [(Side::Left, -nx), (Side::Right, nx - mx), (Side::Top, -ny), (Side::Bottom, ny - my)];
        let Some((side, amount)) = over.into_iter().filter(|o| o.1 > 0.0).max_by(|a, b| a.1.total_cmp(&b.1)) else {
            if let Some(ps) = self.push_side
                && ps.outward(dx, dy) < 0.0
            {
                self.push = 0.0;
            }
            return Hop::Stay;
        };
        let hop = if side == t.edge.opposite() {
            Hop::Back
        } else {
            let along = along_on(side, self.abs, w, h);
            match self.targets.iter().position(|s| {
                s.link && s.t.parent == Some(t.id) && s.t.edge == side && span_hit(s.t.span, along)
            }) {
                Some(child) => Hop::Into(child, to_child(self.targets[child].t.span, along)),
                None => return Hop::Stay,
            }
        };
        if self.push_side != Some(side) {
            self.push = 0.0;
            self.push_side = Some(side);
        }
        if self.accumulate_push(now, amount) { hop } else { Hop::Stay }
    }

    fn abs_command(abs: (f64, f64), w: f64, h: f64) -> Command {
        let max = oc_hid::report::ABS_MAX as f64;
        let scale = |v: f64, extent: f64| -> u16 {
            if extent <= 1.0 {
                return 0;
            }
            ((v / (extent - 1.0)) * max).round().clamp(0.0, max) as u16
        };
        Command::Absolute { x: scale(abs.0, w), y: scale(abs.1, h) }
    }

    /// D-pad mode: motion → arrow steps; a quick fling toward the local screen returns.
    #[allow(clippy::too_many_arguments)]
    fn dpad_motion(&mut self, now: f64, t: &Target, dx: f64, dy: f64, step: f64, out: &mut Vec<Command>) -> bool {
        let (mx, my) = (dx * t.sensitivity, dy * t.sensitivity);

        let toward = -t.edge.outward(mx, my);
        let dt = (now - self.fling_ms).max(0.0);
        self.fling = (self.fling * (-dt / self.cfg.fling_tau_ms).exp() + toward).max(0.0);
        self.fling_ms = now;
        if self.fling >= self.cfg.fling_threshold {
            self.fling = 0.0;
            return true;
        }

        // Stale motion fades, so a pause "resets the thumb" and the next step follows
        // the new direction instead of leftovers from a rate-limited burst.
        let fade = (-dt / 150.0).exp();
        self.dpad_acc.0 = self.dpad_acc.0 * fade + mx;
        self.dpad_acc.1 = self.dpad_acc.1 * fade + my;
        let cap = step * 1.5;
        self.dpad_acc = (self.dpad_acc.0.clamp(-cap, cap), self.dpad_acc.1.clamp(-cap, cap));
        if now - self.dpad_last_ms < self.cfg.dpad_min_interval_ms {
            return false;
        }
        let (ax, ay) = self.dpad_acc;
        if ax.abs() < step && ay.abs() < step {
            return false;
        }
        let usage = if ax.abs() >= ay.abs() {
            if ax > 0.0 { ARROW_RIGHT } else { ARROW_LEFT }
        } else if ay > 0.0 {
            ARROW_DOWN
        } else {
            ARROW_UP
        };
        self.tap_key(usage, out);
        self.dpad_last_ms = now;
        self.dpad_acc = (0.0, 0.0);
        false
    }

    // --------------------------------------------------------- transitions

    fn enter(&mut self, slot: usize, park: Point, via: EnterReason, out: &mut Vec<Command>) {
        if self.active.is_some() {
            return;
        }
        let t = self.targets[slot].t;
        if self.hold {
            out.push(Command::Held { target: t.id, at: park });
            return;
        }
        self.active = Some(slot);
        self.last_target = Some(t.id);
        self.park = park;
        self.depth = 0.0;
        self.push = 0.0;
        self.frac = (0.0, 0.0);
        self.scroll_frac = (0.0, 0.0);
        self.dpad_acc = (0.0, 0.0);
        self.fling = 0.0;
        self.push_side = None;
        self.onward = 0.0;
        self.onward_side = None;
        self.entry_display = self.display_for(park);
        self.entry_along = to_child(t.span, self.desktop_along(t.edge, park));
        out.push(Command::EnterRemote { park, via, target: t.id });

        match t.mode {
            TargetMode::Absolute { width, height } => {
                // Carry the position over: same place along the shared edge.
                self.abs = match via {
                    EnterReason::Hotkey | EnterReason::Manual => {
                        let d = self.entry_display.unwrap_or(Rect::new(0.0, 0.0, 1.0, 1.0));
                        let fx = ((park.x - d.x) / d.w).clamp(0.0, 1.0);
                        let fy = ((park.y - d.y) / d.h).clamp(0.0, 1.0);
                        ((width - 1.0).max(0.0) * fx, (height - 1.0).max(0.0) * fy)
                    }
                    EnterReason::Edge => side_pos(t.edge.opposite(), self.entry_along, width, height),
                };
                out.push(Self::abs_command(self.abs, width, height));
            }
            TargetMode::Relative if self.cfg.edge_slam => {
                // Pin the target cursor against its return edge so the estimate starts exact.
                let (ux, uy) = t.edge.unit();
                let mag = (t.remote_depth * 3.0).min(30000.0);
                out.push(Command::Motion { dx: (-ux * mag) as i32, dy: (-uy * mag) as i32 });
                self.abs = side_pos(t.edge.opposite(), self.entry_along, t.rel_size.0, t.rel_size.1);
            }
            _ => {}
        }
    }

    fn exit(&mut self, now: f64, reason: ExitReason, out: &mut Vec<Command>) {
        let Some(slot) = self.active else { return };
        let t = self.targets[slot].t;
        self.active = None;
        self.paste_armed = false;
        self.last_exit_ms = now;
        self.push = 0.0;
        self.push_side = None;
        self.release_remote(out);

        // Absolute mode + edge return: come back at the matching place on the local edge.
        let mut restore = self.park;
        if let (ExitReason::Edge, TargetMode::Absolute { width, height }, None) = (reason, t.mode, t.parent) {
            let along = to_parent(t.span, along_on(t.edge.opposite(), self.abs, width, height));
            if let Some(p) = self.desktop_point(t.edge, along) {
                restore = p;
            }
        }
        self.park = restore;
        out.push(Command::ExitRemote { restore, reason, target: t.id });
    }

    /// Release everything held on the active target and orphan its owners, so the
    /// physical ups that follow are swallowed.
    fn release_remote(&mut self, out: &mut Vec<Command>) {
        for &k in &self.remote_keys {
            self.key_owner[k as usize] = Some(Owner::Orphan);
        }
        self.remote_keys.clear();
        self.extra_keys.clear();
        for o in self.btn_owner.iter_mut() {
            if *o == Some(Owner::Remote) {
                *o = Some(Owner::Orphan);
            }
        }
        self.remote_buttons = 0;
        if self.consumer_owner == Some(Owner::Remote) {
            self.consumer_owner = Some(Owner::Orphan);
        }

        // Release everything on the target, unconditionally.
        out.push(Command::Keyboard(KeyboardReport::EMPTY));
        out.push(Command::Buttons(0));
        out.push(Command::Consumer(0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: Rect = Rect::new(0.0, 0.0, 1000.0, 800.0);
    const EDGE: Point = Point::new(999.0, 400.0);
    const LEFT_EDGE: Point = Point::new(0.0, 400.0);
    const TOP_EDGE: Point = Point::new(500.0, 0.0);
    const MID: Point = Point::new(500.0, 400.0);

    fn engine_with(targets: Vec<Target>, cfg: Config) -> Engine {
        let mut e = Engine::new(cfg);
        e.set_displays(vec![SCREEN]);
        let mut out = vec![];
        let ids: Vec<TargetId> = targets.iter().map(|t| t.id).collect();
        e.set_targets(0.0, targets, &mut out);
        for id in ids {
            e.set_link(0.0, id, true, &mut out);
        }
        e
    }

    fn engine() -> Engine {
        engine_with(vec![Target::new(1, Side::Right, TargetMode::Relative)], Config::default())
    }

    fn key(e: &mut Engine, t: f64, u: u8, down: bool, out: &mut Vec<Command>) -> Verdict {
        e.handle(t, Input::Key { usage: u, down, repeat: false }, out)
    }

    fn push_at(e: &mut Engine, t: f64, pos: Point, dx: f64, dy: f64, out: &mut Vec<Command>) {
        for i in 0..5 {
            e.handle(t + i as f64, Input::Motion { dx, dy, pos }, out);
        }
    }

    fn push_edge(e: &mut Engine, t: f64, out: &mut Vec<Command>) {
        push_at(e, t, EDGE, 5.0, 0.0, out);
    }

    fn last_kb(out: &[Command]) -> Option<KeyboardReport> {
        out.iter().rev().find_map(|c| match c {
            Command::Keyboard(r) => Some(*r),
            _ => None,
        })
    }

    #[test]
    fn push_through_edge_enters_remote() {
        let mut e = engine();
        let mut out = vec![];
        push_edge(&mut e, 10.0, &mut out);
        assert!(e.is_remote());
        assert!(matches!(out[0], Command::EnterRemote { via: EnterReason::Edge, target: 1, .. }));
    }

    #[test]
    fn hold_refuses_crossing_and_reports_it() {
        let mut e = engine();
        let mut out = vec![];
        e.set_hold(0.0, true, &mut out);
        push_edge(&mut e, 10.0, &mut out);
        assert!(!e.is_remote());
        assert!(out.iter().any(|c| matches!(c, Command::Held { target: 1, .. })));
        assert!(!out.iter().any(|c| matches!(c, Command::EnterRemote { .. })));
        out.clear();
        e.toggle(20.0, MID, &mut out);
        assert!(!e.is_remote(), "the hotkey is refused too");
        assert!(matches!(out[..], [Command::Held { target: 1, .. }]));

        e.set_hold(5_000.0, false, &mut out);
        out.clear();
        push_edge(&mut e, 10_000.0, &mut out);
        assert!(e.is_remote());
    }

    #[test]
    fn hold_returns_from_remote() {
        let mut e = engine();
        let mut out = vec![];
        push_edge(&mut e, 10.0, &mut out);
        assert!(e.is_remote());
        e.set_hold(100.0, true, &mut out);
        assert!(!e.is_remote());
        assert!(matches!(out.last(), Some(Command::ExitRemote { reason: ExitReason::Suspended, .. })));
    }

    #[test]
    fn resting_or_brushing_edge_does_not_enter() {
        let mut e = engine();
        let mut out = vec![];
        for i in 0..20 {
            e.handle(i as f64 * 1000.0, Input::Motion { dx: 2.0, dy: 0.0, pos: EDGE }, &mut out);
        }
        assert!(!e.is_remote());
        e.handle(30_000.0, Input::Motion { dx: 50.0, dy: 0.0, pos: MID }, &mut out);
        assert!(!e.is_remote());
    }

    #[test]
    fn drag_guard_blocks_entry() {
        let mut e = engine();
        let mut out = vec![];
        e.handle(0.0, Input::Button { index: 0, down: true }, &mut out);
        push_edge(&mut e, 10.0, &mut out);
        assert!(!e.is_remote());
    }

    #[test]
    fn corner_guard_blocks_entry() {
        let mut e = engine();
        let mut out = vec![];
        push_at(&mut e, 0.0, Point::new(999.0, 2.0), 10.0, 0.0, &mut out);
        assert!(!e.is_remote());
    }

    #[test]
    fn inner_edge_between_monitors_is_not_armed() {
        let mut e = engine();
        e.set_displays(vec![SCREEN, Rect::new(1000.0, 0.0, 1000.0, 800.0)]);
        let mut out = vec![];
        push_edge(&mut e, 10.0, &mut out);
        assert!(!e.is_remote());
    }

    #[test]
    fn no_link_no_entry() {
        let mut e = engine();
        let mut out = vec![];
        e.set_link(0.0, 1, false, &mut out);
        push_edge(&mut e, 10.0, &mut out);
        assert!(!e.is_remote());
    }

    #[test]
    fn shift_held_across_warp_is_released_locally() {
        let mut e = engine();
        let mut out = vec![];
        assert_eq!(key(&mut e, 0.0, key::LEFT_SHIFT, true, &mut out), Verdict::Pass);
        push_edge(&mut e, 10.0, &mut out);
        assert!(e.is_remote());
        assert_eq!(key(&mut e, 20.0, key::LEFT_SHIFT, false, &mut out), Verdict::Pass);
        assert!(out.iter().all(|c| !matches!(c, Command::Keyboard(r) if r.modifiers != 0)));
    }

    #[test]
    fn key_held_on_target_is_released_on_exit_and_up_swallowed() {
        let mut e = engine();
        let mut out = vec![];
        push_edge(&mut e, 0.0, &mut out);
        assert_eq!(key(&mut e, 10.0, key::A, true, &mut out), Verdict::Swallow);
        assert_eq!(last_kb(&out).unwrap().keys[0], key::A);
        e.set_link(20.0, 1, false, &mut out);
        assert!(!e.is_remote());
        assert!(last_kb(&out).unwrap().is_empty());
        out.clear();
        assert_eq!(key(&mut e, 30.0, key::A, false, &mut out), Verdict::Swallow);
        assert!(out.is_empty());
    }

    #[test]
    fn hotkey_toggles_and_w_reaches_no_one() {
        let mut e = engine();
        let mut out = vec![];
        assert_eq!(key(&mut e, 0.0, key::LEFT_CTRL, true, &mut out), Verdict::Pass);
        assert_eq!(key(&mut e, 1.0, key::LEFT_ALT, true, &mut out), Verdict::Pass);
        assert_eq!(key(&mut e, 2.0, key::W, true, &mut out), Verdict::Swallow);
        assert!(e.is_remote());
        assert_eq!(key(&mut e, 3.0, key::W, false, &mut out), Verdict::Swallow);
        assert_eq!(key(&mut e, 4.0, key::LEFT_ALT, false, &mut out), Verdict::Pass);
        assert_eq!(key(&mut e, 5.0, key::LEFT_CTRL, false, &mut out), Verdict::Pass);
        assert!(out.iter().all(|c| !matches!(c, Command::Keyboard(_))));

        key(&mut e, 10.0, key::LEFT_CTRL, true, &mut out);
        key(&mut e, 11.0, key::LEFT_ALT, true, &mut out);
        key(&mut e, 12.0, key::W, true, &mut out);
        assert!(!e.is_remote());
        assert!(last_kb(&out).unwrap().is_empty());
        assert_eq!(key(&mut e, 13.0, key::LEFT_ALT, false, &mut out), Verdict::Swallow);
        assert_eq!(key(&mut e, 14.0, key::LEFT_CTRL, false, &mut out), Verdict::Swallow);
    }

    #[test]
    fn triple_ctrl_failsafe_forces_local() {
        let mut e = engine();
        let mut out = vec![];
        push_edge(&mut e, 0.0, &mut out);
        for i in 0..3 {
            let t = 100.0 + i as f64 * 100.0;
            key(&mut e, t, key::LEFT_CTRL, true, &mut out);
            key(&mut e, t + 30.0, key::LEFT_CTRL, false, &mut out);
        }
        assert!(!e.is_remote());
    }

    #[test]
    fn ctrl_taps_interrupted_by_other_key_do_not_fire() {
        let mut e = engine();
        let mut out = vec![];
        push_edge(&mut e, 0.0, &mut out);
        for i in 0..3 {
            let t = 100.0 + i as f64 * 100.0;
            key(&mut e, t, key::LEFT_CTRL, true, &mut out);
            key(&mut e, t + 10.0, key::LEFT_CTRL, false, &mut out);
            key(&mut e, t + 20.0, key::A, true, &mut out);
            key(&mut e, t + 30.0, key::A, false, &mut out);
        }
        assert!(e.is_remote());
    }

    #[test]
    fn repeats_are_never_forwarded() {
        let mut e = engine();
        let mut out = vec![];
        push_edge(&mut e, 0.0, &mut out);
        key(&mut e, 1.0, key::A, true, &mut out);
        out.clear();
        let v = e.handle(2.0, Input::Key { usage: key::A, down: true, repeat: true }, &mut out);
        assert_eq!(v, Verdict::Swallow);
        assert!(out.is_empty());
    }

    #[test]
    fn edge_slam_then_pushing_back_returns_local() {
        let mut e = engine();
        let mut out = vec![];
        // Crossing fires on the 3rd of push_edge's 5 motions; the last two (+10 counts)
        // already count as remote travel (×2 pessimism = depth 20).
        push_edge(&mut e, 0.0, &mut out);
        assert!(matches!(out[1], Command::Motion { dx, .. } if dx < 0), "slam toward return edge");
        e.handle(100.0, Input::Motion { dx: 100.0, dy: 0.0, pos: EDGE }, &mut out);
        e.handle(200.0, Input::Motion { dx: -100.0, dy: 0.0, pos: EDGE }, &mut out);
        assert!(e.is_remote(), "pessimistic estimate: real cursor is at edge, estimate not yet");
        e.handle(300.0, Input::Motion { dx: -100.0, dy: 0.0, pos: EDGE }, &mut out);
        assert!(e.is_remote());
        e.handle(310.0, Input::Motion { dx: -40.0, dy: 0.0, pos: EDGE }, &mut out);
        assert!(!e.is_remote());
        let restore = out.iter().find_map(|c| match c {
            Command::ExitRemote { restore, reason: ExitReason::Edge, .. } => Some(*restore),
            _ => None,
        });
        assert_eq!(restore, Some(Point::new(997.0, 400.0)));
    }

    #[test]
    fn cooldown_prevents_ping_pong() {
        let mut e = engine();
        let mut out = vec![];
        push_edge(&mut e, 0.0, &mut out);
        e.suspend(10.0, &mut out);
        push_edge(&mut e, 20.0, &mut out);
        assert!(!e.is_remote());
        push_edge(&mut e, 1000.0, &mut out);
        assert!(e.is_remote());
    }

    fn abs_engine() -> Engine {
        engine_with(
            vec![Target::new(1, Side::Right, TargetMode::Absolute { width: 401.0, height: 801.0 })],
            Config::default(),
        )
    }

    fn last_abs(out: &[Command]) -> Option<(u16, u16)> {
        out.iter().rev().find_map(|c| match c {
            Command::Absolute { x, y } => Some((*x, *y)),
            _ => None,
        })
    }

    #[test]
    fn absolute_entry_carries_height_over() {
        let mut e = abs_engine();
        let mut out = vec![];
        push_at(&mut e, 0.0, Point::new(999.0, 600.0), 5.0, 0.0, &mut out);
        assert!(e.is_remote());
        assert!(out.iter().all(|c| !matches!(c, Command::Motion { .. })), "no slam in absolute mode");
        let first = out.iter().find_map(|c| if let Command::Absolute { x, y } = c { Some((*x, *y)) } else { None });
        assert_eq!(first, Some((0, 24575)));
    }

    #[test]
    fn absolute_return_is_exact_and_maps_height_back() {
        let mut e = abs_engine();
        let mut out = vec![];
        push_edge(&mut e, 0.0, &mut out);
        e.handle(100.0, Input::Motion { dx: 200.0, dy: 200.0, pos: EDGE }, &mut out);
        assert_eq!(
            last_abs(&out),
            Some(((210.0 / 400.0 * 32767.0f64).round() as u16, (600.0 / 800.0 * 32767.0f64).round() as u16))
        );
        e.handle(200.0, Input::Motion { dx: -210.0, dy: 0.0, pos: EDGE }, &mut out);
        assert!(e.is_remote());
        assert_eq!(last_abs(&out).unwrap().0, 0);
        e.handle(210.0, Input::Motion { dx: -20.0, dy: 0.0, pos: EDGE }, &mut out);
        assert!(!e.is_remote());
        let restore = out.iter().find_map(|c| match c {
            Command::ExitRemote { restore, reason: ExitReason::Edge, .. } => Some(*restore),
            _ => None,
        });
        assert_eq!(restore, Some(Point::new(998.0, 600.0 / 800.0 * 799.0)));
    }

    #[test]
    fn absolute_drag_is_relative_and_never_exits() {
        let mut e = abs_engine();
        let mut out = vec![];
        push_edge(&mut e, 0.0, &mut out);
        e.handle(50.0, Input::Button { index: 0, down: true }, &mut out);
        out.clear();
        e.handle(60.0, Input::Motion { dx: -500.0, dy: 30.0, pos: EDGE }, &mut out);
        assert!(e.is_remote(), "no return while dragging");
        assert!(out.iter().all(|c| !matches!(c, Command::Absolute { .. })));
        assert!(out.iter().any(|c| matches!(c, Command::Motion { dx: -500, dy: 30 })));
        e.handle(70.0, Input::Button { index: 0, down: false }, &mut out);
        out.clear();
        e.handle(80.0, Input::Motion { dx: 5.0, dy: 0.0, pos: EDGE }, &mut out);
        assert!(out.iter().any(|c| matches!(c, Command::Absolute { .. })));
    }

    #[test]
    fn absolute_clamps_at_far_edges_without_exiting() {
        let mut e = abs_engine();
        let mut out = vec![];
        push_edge(&mut e, 0.0, &mut out);
        e.handle(100.0, Input::Motion { dx: 5000.0, dy: -5000.0, pos: EDGE }, &mut out);
        assert!(e.is_remote(), "far edges never trigger a return");
        assert_eq!(last_abs(&out), Some((32767, 0)));
    }

    #[test]
    fn sub_count_motion_is_not_lost() {
        let mut t = Target::new(1, Side::Right, TargetMode::Relative);
        t.sensitivity = 0.25;
        let mut e = engine_with(vec![t], Config { edge_slam: false, ..Config::default() });
        let mut out = vec![];
        push_edge(&mut e, 0.0, &mut out);
        out.clear();
        for i in 0..8 {
            e.handle(100.0 + i as f64, Input::Motion { dx: 1.0, dy: 0.0, pos: EDGE }, &mut out);
        }
        let total: i32 = out.iter().map(|c| if let Command::Motion { dx, .. } = c { *dx } else { 0 }).sum();
        assert_eq!(total, 2);
    }

    // ---------------------------------------------------------- multi-device

    fn two_device_engine() -> Engine {
        engine_with(
            vec![
                Target::new(1, Side::Right, TargetMode::Absolute { width: 393.0, height: 852.0 }),
                Target::new(2, Side::Left, TargetMode::Relative),
            ],
            Config::default(),
        )
    }

    fn entered(out: &[Command]) -> Option<TargetId> {
        out.iter().find_map(|c| if let Command::EnterRemote { target, .. } = c { Some(*target) } else { None })
    }

    #[test]
    fn each_edge_routes_to_its_own_device() {
        let mut e = two_device_engine();
        let mut out = vec![];
        push_at(&mut e, 0.0, EDGE, 5.0, 0.0, &mut out);
        assert_eq!(entered(&out), Some(1));
        e.suspend(10.0, &mut out);
        out.clear();
        push_at(&mut e, 1000.0, LEFT_EDGE, -5.0, 0.0, &mut out);
        assert_eq!(entered(&out), Some(2));
        assert_eq!(e.active_target(), Some(2));
    }

    #[test]
    fn unlinked_device_edge_is_inert_and_inactive_link_loss_is_ignored() {
        let mut e = two_device_engine();
        let mut out = vec![];
        e.set_link(0.0, 2, false, &mut out);
        push_at(&mut e, 0.0, LEFT_EDGE, -5.0, 0.0, &mut out);
        assert!(!e.is_remote());
        push_at(&mut e, 10.0, EDGE, 5.0, 0.0, &mut out);
        assert_eq!(e.active_target(), Some(1));
        e.set_link(20.0, 2, true, &mut out);
        e.set_link(21.0, 2, false, &mut out);
        assert_eq!(e.active_target(), Some(1), "other device dropping does not kick us out");
    }

    #[test]
    fn hotkey_returns_to_last_used_device() {
        let mut e = two_device_engine();
        let mut out = vec![];
        push_at(&mut e, 0.0, LEFT_EDGE, -5.0, 0.0, &mut out);
        e.suspend(10.0, &mut out);
        out.clear();
        e.toggle(2000.0, MID, &mut out);
        assert_eq!(entered(&out), Some(2));
    }

    #[test]
    fn removing_the_active_device_returns_control() {
        let mut e = two_device_engine();
        let mut out = vec![];
        push_at(&mut e, 0.0, EDGE, 5.0, 0.0, &mut out);
        key(&mut e, 5.0, key::A, true, &mut out);
        e.set_targets(10.0, vec![Target::new(2, Side::Left, TargetMode::Relative)], &mut out);
        assert!(!e.is_remote());
        assert!(matches!(out.last(), Some(Command::ExitRemote { reason: ExitReason::Removed, target: 1, .. })));
        assert!(last_kb(&out).unwrap().is_empty());
    }

    #[test]
    fn reconfiguring_keeps_the_active_device_active() {
        let mut e = two_device_engine();
        let mut out = vec![];
        push_at(&mut e, 0.0, EDGE, 5.0, 0.0, &mut out);
        e.set_targets(
            10.0,
            vec![
                Target::new(2, Side::Left, TargetMode::Relative),
                Target::new(1, Side::Right, TargetMode::Absolute { width: 393.0, height: 852.0 }),
            ],
            &mut out,
        );
        assert_eq!(e.active_target(), Some(1));
        assert!(e.is_linked(1) && e.is_linked(2));
    }

    #[test]
    fn manual_enter_switches_devices_safely() {
        let mut e = two_device_engine();
        let mut out = vec![];
        push_at(&mut e, 0.0, EDGE, 5.0, 0.0, &mut out);
        out.clear();
        e.enter_target(100.0, 2, MID, &mut out);
        assert_eq!(e.active_target(), Some(2));
        let exit_pos = out.iter().position(|c| matches!(c, Command::ExitRemote { target: 1, .. })).unwrap();
        let enter_pos = out.iter().position(|c| matches!(c, Command::EnterRemote { target: 2, .. })).unwrap();
        assert!(exit_pos < enter_pos);
    }

    #[test]
    fn ctrl_alt_v_asks_for_the_clipboard_once_every_key_is_up() {
        let mut e = two_device_engine();
        let mut out = vec![];
        // On the Mac the chord is an ordinary keystroke.
        key(&mut e, 0.0, key::LEFT_CTRL, true, &mut out);
        key(&mut e, 1.0, key::LEFT_ALT, true, &mut out);
        assert_eq!(key(&mut e, 2.0, key::V, true, &mut out), Verdict::Pass);
        key(&mut e, 3.0, key::V, false, &mut out);
        key(&mut e, 4.0, key::LEFT_ALT, false, &mut out);
        key(&mut e, 5.0, key::LEFT_CTRL, false, &mut out);
        assert!(out.iter().all(|c| !matches!(c, Command::TypeClipboard { .. })));

        e.enter_target(100.0, 2, MID, &mut out);
        out.clear();
        key(&mut e, 110.0, key::LEFT_CTRL, true, &mut out);
        key(&mut e, 111.0, key::LEFT_ALT, true, &mut out);
        assert_eq!(key(&mut e, 112.0, key::V, true, &mut out), Verdict::Swallow);
        key(&mut e, 113.0, key::V, false, &mut out);
        key(&mut e, 114.0, key::LEFT_ALT, false, &mut out);
        assert!(out.iter().all(|c| !matches!(c, Command::TypeClipboard { .. })), "waits for Ctrl to come up");
        key(&mut e, 115.0, key::LEFT_CTRL, false, &mut out);
        assert_eq!(out.last(), Some(&Command::TypeClipboard { target: 2 }));
        // The V itself never reaches the device, and nothing is left held there.
        assert!(out.iter().all(|c| !matches!(c, Command::Keyboard(r) if r.keys.contains(&key::V))));
        let last_kb = out.iter().rev().find_map(|c| if let Command::Keyboard(r) = c { Some(*r) } else { None });
        assert_eq!(last_kb, Some(KeyboardReport::EMPTY));
    }

    #[test]
    fn ctrl_alt_digit_jumps_between_devices() {
        let mut e = two_device_engine();
        let mut out = vec![];
        let chord = |e: &mut Engine, t: f64, digit: u8, out: &mut Vec<Command>| -> Verdict {
            key(e, t, key::LEFT_CTRL, true, out);
            key(e, t + 1.0, key::LEFT_ALT, true, out);
            let v = key(e, t + 2.0, digit, true, out);
            key(e, t + 3.0, digit, false, out);
            key(e, t + 4.0, key::LEFT_ALT, false, out);
            key(e, t + 5.0, key::LEFT_CTRL, false, out);
            v
        };
        assert_eq!(chord(&mut e, 0.0, DIGIT_1 + 1, &mut out), Verdict::Swallow);
        assert_eq!(e.active_target(), Some(2), "⌃⌥2 → second device");
        chord(&mut e, 100.0, DIGIT_1, &mut out);
        assert_eq!(e.active_target(), Some(1), "⌃⌥1 switches directly");
        chord(&mut e, 200.0, DIGIT_1, &mut out);
        assert!(!e.is_remote(), "same chord again returns");
        chord(&mut e, 300.0, DIGIT_9, &mut out);
        assert!(!e.is_remote(), "no ninth device: nothing happens");
        assert!(out.iter().all(|c| !matches!(c, Command::Keyboard(r) if r.keys.iter().any(|&k| (DIGIT_1..=DIGIT_9).contains(&k)))));
    }

    #[test]
    fn ctrl_alt_0_comes_home_from_deep_in_a_chain() {
        let mut e = chain_engine((0.0, 1.0));
        let mut out = vec![];
        push_edge(&mut e, 0.0, &mut out);
        let mut now = 10.0;
        motion(&mut e, &mut now, 100.0, 0.0, 6, &mut out);
        assert_eq!(e.active_target(), Some(2), "on the chained iPad, two devices away");
        out.clear();
        key(&mut e, now, key::LEFT_CTRL, true, &mut out);
        key(&mut e, now + 1.0, key::LEFT_ALT, true, &mut out);
        assert_eq!(key(&mut e, now + 2.0, DIGIT_0, true, &mut out), Verdict::Swallow);
        assert!(!e.is_remote(), "back on this computer in one press");
        assert!(out.iter().any(|c| matches!(c, Command::ExitRemote { reason: ExitReason::Hotkey, .. })));
        assert_eq!(key(&mut e, now + 3.0, DIGIT_0, false, &mut out), Verdict::Swallow, "its release reaches no one");
        key(&mut e, now + 4.0, key::LEFT_ALT, false, &mut out);
        key(&mut e, now + 5.0, key::LEFT_CTRL, false, &mut out);
        // On this computer the chord is left alone.
        key(&mut e, now + 10.0, key::LEFT_CTRL, true, &mut out);
        key(&mut e, now + 11.0, key::LEFT_ALT, true, &mut out);
        assert_eq!(key(&mut e, now + 12.0, DIGIT_0, true, &mut out), Verdict::Pass);
    }

    // ----------------------------------------------------------------- D-pad

    fn tv_engine() -> Engine {
        let mut e = engine_with(vec![Target::new(7, Side::Top, TargetMode::Dpad { step: 60.0 })], Config::default());
        let mut out = vec![];
        push_at(&mut e, 0.0, TOP_EDGE, 0.0, -5.0, &mut out);
        assert!(e.is_remote());
        e
    }

    fn taps(out: &[Command]) -> Vec<u8> {
        out.iter()
            .filter_map(|c| if let Command::Keyboard(r) = c { Some(r.keys[0]) } else { None })
            .filter(|&k| k != 0)
            .collect()
    }

    #[test]
    fn dpad_motion_steps_arrows_rate_limited() {
        let mut e = tv_engine();
        let mut out = vec![];
        // 200 counts right within 50 ms → only one step (rate limit 110 ms)
        for i in 0..10 {
            e.handle(200.0 + i as f64 * 5.0, Input::Motion { dx: 20.0, dy: 0.0, pos: TOP_EDGE }, &mut out);
        }
        assert_eq!(taps(&out), vec![ARROW_RIGHT]);
        out.clear();
        e.handle(400.0, Input::Motion { dx: 0.0, dy: 70.0, pos: TOP_EDGE }, &mut out);
        assert_eq!(taps(&out), vec![ARROW_DOWN]);
        assert!(last_kb(&out).unwrap().is_empty(), "every tap is followed by a release");
    }

    #[test]
    fn dpad_buttons_map_to_select_back_home() {
        let mut e = tv_engine();
        let mut out = vec![];
        e.handle(10.0, Input::Button { index: 0, down: true }, &mut out);
        assert_eq!(last_kb(&out).unwrap().keys[0], key::ENTER);
        e.handle(20.0, Input::Button { index: 0, down: false }, &mut out);
        assert!(last_kb(&out).unwrap().is_empty());
        e.handle(30.0, Input::Button { index: 1, down: true }, &mut out);
        assert_eq!(out.last(), Some(&Command::Consumer(consumer::AC_BACK)));
        e.handle(40.0, Input::Button { index: 1, down: false }, &mut out);
        assert_eq!(out.last(), Some(&Command::Consumer(0)));
        e.handle(50.0, Input::Button { index: 2, down: true }, &mut out);
        assert_eq!(out.last(), Some(&Command::Consumer(consumer::AC_HOME)));
        assert!(out.iter().all(|c| !matches!(c, Command::Buttons(b) if *b != 0)), "no mouse buttons on a D-pad");
    }

    #[test]
    fn dpad_fling_toward_local_screen_returns() {
        let mut e = tv_engine();
        let mut out = vec![];
        // slow downward navigation (toward the local screen) does not return
        for i in 0..10 {
            e.handle(100.0 + i as f64 * 150.0, Input::Motion { dx: 0.0, dy: 30.0, pos: TOP_EDGE }, &mut out);
        }
        assert!(e.is_remote());
        // fast fling down: 6 × 120 counts within 30 ms
        for i in 0..6 {
            e.handle(3000.0 + i as f64 * 5.0, Input::Motion { dx: 0.0, dy: 120.0, pos: TOP_EDGE }, &mut out);
        }
        assert!(!e.is_remote());
        assert!(matches!(out.last(), Some(Command::ExitRemote { reason: ExitReason::Fling, .. })));
    }

    #[test]
    fn tv_pointer_mode_maps_right_click_to_back() {
        let mut t = Target::new(3, Side::Right, TargetMode::Relative);
        t.tv_buttons = true;
        let mut e = engine_with(vec![t], Config::default());
        let mut out = vec![];
        push_edge(&mut e, 0.0, &mut out);
        out.clear();
        e.handle(10.0, Input::Button { index: 1, down: true }, &mut out);
        assert_eq!(out.last(), Some(&Command::Consumer(consumer::AC_BACK)));
        e.handle(20.0, Input::Button { index: 0, down: true }, &mut out);
        assert_eq!(out.last(), Some(&Command::Buttons(1)));
    }

    // ------------------------------------------------ spans and chaining

    fn switched(out: &[Command]) -> Vec<(TargetId, TargetId)> {
        out.iter().filter_map(|c| if let Command::SwitchRemote { from, to } = c { Some((*from, *to)) } else { None }).collect()
    }

    /// Where the pointer was placed right after the last hop.
    fn abs_after_switch(out: &[Command]) -> (u16, u16) {
        let sw = out.iter().rposition(|c| matches!(c, Command::SwitchRemote { .. })).expect("no hop");
        out[sw..].iter().find_map(|c| if let Command::Absolute { x, y } = c { Some((*x, *y)) } else { None }).expect("no position")
    }

    fn motion(e: &mut Engine, t: &mut f64, dx: f64, dy: f64, n: usize, out: &mut Vec<Command>) {
        for _ in 0..n {
            *t += 1.0;
            e.handle(*t, Input::Motion { dx, dy, pos: MID }, out);
        }
    }

    /// iPhone (401×801 points) on the Mac's right edge, iPad (1181×821) chained to
    /// the iPhone's right side over `ipad_span`.
    fn chain_engine(ipad_span: (f64, f64)) -> Engine {
        let phone = Target::new(1, Side::Right, TargetMode::Absolute { width: 401.0, height: 801.0 });
        let mut ipad = Target::new(2, Side::Right, TargetMode::Absolute { width: 1181.0, height: 821.0 });
        ipad.parent = Some(1);
        ipad.span = ipad_span;
        engine_with(vec![phone, ipad], Config::default())
    }

    #[test]
    fn devices_can_share_an_edge_by_span() {
        let mk = || {
            let mut a = Target::new(1, Side::Right, TargetMode::Relative);
            a.span = (0.0, 0.5);
            let mut b = Target::new(2, Side::Right, TargetMode::Relative);
            b.span = (0.5, 1.0);
            engine_with(vec![a, b], Config::default())
        };
        let mut out = vec![];
        let mut e = mk();
        push_at(&mut e, 0.0, Point::new(999.0, 200.0), 5.0, 0.0, &mut out);
        assert_eq!(entered(&out), Some(1), "upper half of the right edge leads to device 1");
        out.clear();
        let mut e = mk();
        push_at(&mut e, 0.0, Point::new(999.0, 600.0), 5.0, 0.0, &mut out);
        assert_eq!(entered(&out), Some(2), "lower half leads to device 2");
    }

    #[test]
    fn span_maps_height_onto_the_device() {
        // A phone covering only the lower half of the edge: crossing at 75 % of the
        // edge lands in the middle of the phone, and comes back at the same place.
        let mut t = Target::new(1, Side::Right, TargetMode::Absolute { width: 401.0, height: 801.0 });
        t.span = (0.5, 1.0);
        let mut e = engine_with(vec![t], Config::default());
        let mut out = vec![];
        push_at(&mut e, 0.0, Point::new(999.0, 200.0), 5.0, 0.0, &mut out);
        assert_eq!(entered(&out), None, "upper half is not this device's");
        push_at(&mut e, 10.0, Point::new(999.0, 600.0), 5.0, 0.0, &mut out);
        assert_eq!(entered(&out), Some(1));
        let (_, y) = last_abs(&out).unwrap();
        assert!((y as i32 - 16384).abs() < 60, "75% of the edge → middle of the phone, got {y}");
        out.clear();
        let mut now = 100.0;
        motion(&mut e, &mut now, -50.0, 0.0, 3, &mut out);
        let restore = out.iter().find_map(|c| if let Command::ExitRemote { restore, .. } = c { Some(*restore) } else { None });
        let r = restore.expect("pushed back out");
        assert!((r.y - 599.0).abs() < 2.0, "returns at the same height, got {r:?}");
    }

    #[test]
    fn chain_hops_to_the_next_device_and_back_without_the_mac() {
        let mut e = chain_engine((0.0, 1.0));
        let mut out = vec![];
        push_edge(&mut e, 0.0, &mut out);
        assert_eq!(entered(&out), Some(1), "the Mac edge leads to the phone, never to the chained iPad");
        out.clear();

        let mut now = 10.0;
        motion(&mut e, &mut now, 100.0, 0.0, 6, &mut out);
        assert_eq!(switched(&out), vec![(1, 2)], "pushing past the phone's right side reaches the iPad");
        assert!(!out.iter().any(|c| matches!(c, Command::ExitRemote { .. })), "the Mac cursor never comes back");
        let (x, y) = abs_after_switch(&out);
        assert_eq!(x, 0, "arrives on the iPad's left side");
        assert!((y as i32 - 16384).abs() < 60, "same height carried across, got {y}");
        assert_eq!(e.active_target(), Some(2));

        out.clear();
        motion(&mut e, &mut now, -100.0, 0.0, 2, &mut out);
        assert_eq!(switched(&out), vec![(2, 1)], "pushing back returns to the phone");
        let (x, _) = abs_after_switch(&out);
        assert_eq!(x, oc_hid::report::ABS_MAX, "arrives on the phone's right side");

        out.clear();
        motion(&mut e, &mut now, -100.0, 0.0, 6, &mut out);
        assert!(out.iter().any(|c| matches!(c, Command::ExitRemote { reason: ExitReason::Edge, .. })), "then back to the Mac");
        assert!(!e.is_remote());
    }

    #[test]
    fn chained_span_limits_where_the_hop_happens() {
        let mut e = chain_engine((0.5, 1.0));
        let mut out = vec![];
        push_at(&mut e, 0.0, Point::new(999.0, 80.0), 5.0, 0.0, &mut out); // top of the phone
        let mut now = 10.0;
        motion(&mut e, &mut now, 100.0, 0.0, 8, &mut out);
        assert!(switched(&out).is_empty(), "the iPad only borders the lower half of the phone");
        assert_eq!(e.active_target(), Some(1));

        motion(&mut e, &mut now, 0.0, 560.0, 1, &mut out); // down to 80 % of the phone
        out.clear();
        motion(&mut e, &mut now, 100.0, 0.0, 3, &mut out);
        assert_eq!(switched(&out), vec![(1, 2)]);
        let (_, y) = abs_after_switch(&out);
        // 80 % of the phone side = 60 % of the iPad's (span 0.5..1).
        assert!((y as f64 / 32767.0 - 0.6).abs() < 0.01, "got {y}");
    }

    #[test]
    fn a_hop_releases_everything_held_on_the_device_left_behind() {
        let mut e = chain_engine((0.0, 1.0));
        let mut out = vec![];
        push_edge(&mut e, 0.0, &mut out);
        assert_eq!(key(&mut e, 5.0, key::A, true, &mut out), Verdict::Swallow);
        e.handle(6.0, Input::Button { index: 0, down: true }, &mut out);
        e.handle(7.0, Input::Button { index: 0, down: false }, &mut out);
        out.clear();
        let mut now = 10.0;
        motion(&mut e, &mut now, 100.0, 0.0, 6, &mut out);
        let sw = out.iter().position(|c| matches!(c, Command::SwitchRemote { .. })).expect("hopped");
        assert!(out[..sw].contains(&Command::Keyboard(KeyboardReport::EMPTY)), "released on the phone before switching");
        out.clear();
        assert_eq!(key(&mut e, now + 1.0, key::A, false, &mut out), Verdict::Swallow);
        assert!(last_kb(&out).is_none(), "the iPad never sees the A release (it never saw the press)");
    }

    /// A Windows laptop (relative, 2600×1500 counts) on the Mac's right edge, an
    /// iPhone beside the laptop's right side.
    fn relative_chain() -> Engine {
        let mut pc = Target::new(1, Side::Right, TargetMode::Relative);
        pc.rel_size = (2600.0, 1500.0);
        pc.remote_depth = 2600.0;
        let mut phone = Target::new(2, Side::Right, TargetMode::Absolute { width: 401.0, height: 801.0 });
        phone.parent = Some(1);
        engine_with(vec![pc, phone], Config::default())
    }

    #[test]
    fn a_relative_device_leads_on_once_the_pointer_is_pinned_at_its_far_side() {
        let mut e = relative_chain();
        let mut out = vec![];
        push_edge(&mut e, 0.0, &mut out);
        assert_eq!(entered(&out), Some(1));
        out.clear();
        let mut now = 10.0;
        motion(&mut e, &mut now, 100.0, 0.0, 20, &mut out); // 2000 of 2600 counts across
        assert!(switched(&out).is_empty(), "no hop before the far side");
        motion(&mut e, &mut now, 100.0, 0.0, 8, &mut out); // past the far side and pushing
        assert_eq!(switched(&out), vec![(1, 2)], "pushing on past the laptop's right side reaches the iPhone");
        assert!(!out.iter().any(|c| matches!(c, Command::ExitRemote { .. })));
        let (x, _) = abs_after_switch(&out);
        assert_eq!(x, 0, "arrives on the iPhone's left side");
    }

    #[test]
    fn coming_back_to_a_relative_device_does_not_drop_straight_to_the_mac() {
        let mut e = relative_chain();
        let mut out = vec![];
        push_edge(&mut e, 0.0, &mut out);
        let mut now = 10.0;
        motion(&mut e, &mut now, 100.0, 0.0, 28, &mut out);
        assert_eq!(e.active_target(), Some(2));
        out.clear();
        while e.active_target() == Some(2) && now < 2000.0 {
            motion(&mut e, &mut now, -100.0, 0.0, 1, &mut out); // back out of the iPhone
        }
        assert_eq!(switched(&out), vec![(2, 1)]);
        out.clear();
        motion(&mut e, &mut now, -100.0, 0.0, 5, &mut out); // a little way back across the laptop
        assert!(!out.iter().any(|c| matches!(c, Command::ExitRemote { .. })), "the laptop's far side is a long way from the Mac");
        assert_eq!(e.active_target(), Some(1));
    }

    #[test]
    fn no_hop_from_a_relative_device_while_dragging() {
        let mut e = relative_chain();
        let mut out = vec![];
        push_edge(&mut e, 0.0, &mut out);
        e.handle(5.0, Input::Button { index: 0, down: true }, &mut out);
        out.clear();
        let mut now = 10.0;
        motion(&mut e, &mut now, 100.0, 0.0, 40, &mut out);
        assert!(switched(&out).is_empty(), "a drag never leaves the device");
    }

    #[test]
    fn relative_child_returns_to_its_parent_where_it_entered() {
        let phone = Target::new(1, Side::Right, TargetMode::Absolute { width: 401.0, height: 801.0 });
        let mut android = Target::new(2, Side::Bottom, TargetMode::Relative);
        android.parent = Some(1);
        let mut e = engine_with(vec![phone, android], Config::default());
        let mut out = vec![];
        push_edge(&mut e, 0.0, &mut out);
        let mut now = 10.0;
        motion(&mut e, &mut now, 100.0, 0.0, 1, &mut out); // move right along the phone
        let (x_before, _) = last_abs(&out).unwrap();
        out.clear();
        motion(&mut e, &mut now, 0.0, 200.0, 3, &mut out); // down through the phone's bottom (hops on step 3)
        assert_eq!(switched(&out), vec![(1, 2)]);
        out.clear();
        motion(&mut e, &mut now, 0.0, -30.0, 3, &mut out); // straight back up
        assert_eq!(switched(&out), vec![(2, 1)]);
        let (x, y) = abs_after_switch(&out);
        assert!((x as i32 - x_before as i32).abs() <= 1, "same place along the side: {x} vs {x_before}");
        assert_eq!(y, oc_hid::report::ABS_MAX, "arrives on the phone's bottom side");
    }
}
