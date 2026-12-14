//! Back-pressure report scheduler.
//!
//! - Discrete reports (keys, buttons, consumer) are queued in order and never dropped.
//! - Motion and wheel are *coalesced* into one pending accumulator and emitted at
//!   most every `min_motion_interval_ms`, so a slow link never builds a backlog of
//!   stale motion (the "pointer trail" seen with fixed-rate senders).
//! - Pending motion is flushed *before* a button change, so clicks land where
//!   the user sees the cursor.
//! - While keys/buttons are held, the state is re-sent every `keepalive_ms` to
//!   recover from a dropped notification.
//!
//! The transport calls `poll()` until it returns `None` or the link is busy; on
//! busy it hands the report back with `requeue_front()`.

use crate::engine::Command;
use oc_hid::{AbsoluteReport, ConsumerReport, KeyboardReport, MouseReport, Report};
use std::collections::VecDeque;

pub struct Scheduler {
    queue: VecDeque<Report>,
    /// Latest absolute target position not yet sent (coalesced: only the newest matters).
    abs: Option<(u16, u16)>,
    dx: i32,
    dy: i32,
    wheel: i32,
    pan: i32,
    buttons: u8,
    has_mouse: bool,
    pub min_motion_interval_ms: f64,
    pub keepalive_ms: f64,
    /// Minimum time between a button press and its release on the wire. Trackpad
    /// tap-to-click produces down/up a few ms apart; iOS ignores such clicks.
    pub min_hold_ms: f64,
    /// Largest relative delta per report (127 for the compact iOS mouse).
    pub rel_max: i32,
    /// iOS absolute layout: every button change is sent as an absolute report carrying
    /// the buttons at the current position, immediately followed by the relative report.
    pub abs_click_pair: bool,
    abs_last: Option<(u16, u16)>,
    sent_abs_buttons: u8,
    sent_buttons: u8,
    /// Minimum time a key stays down on the wire (synthesized taps such as D-pad arrows).
    pub min_key_hold_ms: f64,
    kb_on_wire: KeyboardReport,
    kb_press_ms: f64,
    press_sent_ms: f64,
    last_motion_ms: f64,
    last_kb: KeyboardReport,
    last_kb_sent_ms: f64,
    last_mouse_sent_ms: f64,
}

impl Scheduler {
    pub fn new(min_motion_interval_ms: f64, has_mouse: bool) -> Self {
        Self {
            queue: VecDeque::with_capacity(32),
            abs: None,
            dx: 0,
            dy: 0,
            wheel: 0,
            pan: 0,
            buttons: 0,
            has_mouse,
            min_motion_interval_ms,
            keepalive_ms: 100.0,
            min_hold_ms: 80.0,
            rel_max: 32767,
            abs_click_pair: false,
            abs_last: None,
            sent_abs_buttons: 0,
            sent_buttons: 0,
            min_key_hold_ms: 30.0,
            kb_on_wire: KeyboardReport::EMPTY,
            kb_press_ms: f64::NEG_INFINITY,
            press_sent_ms: f64::NEG_INFINITY,
            last_motion_ms: f64::NEG_INFINITY,
            last_kb: KeyboardReport::EMPTY,
            last_kb_sent_ms: f64::NEG_INFINITY,
            last_mouse_sent_ms: f64::NEG_INFINITY,
        }
    }

    pub fn push(&mut self, cmd: &Command) {
        match *cmd {
            Command::Keyboard(r) => {
                self.last_kb = r;
                self.queue.push_back(Report::Keyboard(r));
            }
            Command::Motion { dx, dy } if self.has_mouse => {
                self.dx = self.dx.saturating_add(dx);
                self.dy = self.dy.saturating_add(dy);
            }
            Command::Wheel { v, h } if self.has_mouse => {
                self.wheel = self.wheel.saturating_add(v);
                self.pan = self.pan.saturating_add(h);
            }
            Command::Absolute { x, y } if self.has_mouse => self.abs = Some((x, y)),
            Command::Buttons(b) if self.has_mouse => {
                // Position first, so the click lands where the user sees the cursor.
                if let Some((x, y)) = self.abs.take() {
                    let buttons = if self.abs_click_pair { self.buttons } else { 0 };
                    self.queue.push_back(Report::Absolute(AbsoluteReport { buttons, x, y }));
                    self.abs_last = Some((x, y));
                }
                while let Some(m) = self.take_motion() {
                    self.queue.push_back(Report::Mouse(m));
                }
                self.buttons = b;
                if self.abs_click_pair
                    && let Some((x, y)) = self.abs_last {
                        self.queue.push_back(Report::Absolute(AbsoluteReport { buttons: b, x, y }));
                    }
                self.queue.push_back(Report::Mouse(MouseReport { buttons: b, ..Default::default() }));
            }
            Command::Consumer(usage) => self.queue.push_back(Report::Consumer(ConsumerReport { usage })),
            Command::Zoom { steps } if self.has_mouse && steps != 0 => {
                // Pending motion first, then Ctrl down, the wheel, Ctrl up: queued in
                // order (accumulated wheel would go out after the keys).
                while let Some(m) = self.take_motion() {
                    self.queue.push_back(Report::Mouse(m));
                }
                let ctrl = KeyboardReport { modifiers: self.last_kb.modifiers | 0x01, keys: self.last_kb.keys };
                self.queue.push_back(Report::Keyboard(ctrl));
                let mut left = steps;
                while left != 0 {
                    let w = left.clamp(-127, 127);
                    left -= w;
                    self.queue.push_back(Report::Mouse(MouseReport { buttons: self.buttons, wheel: w as i8, ..Default::default() }));
                }
                self.queue.push_back(Report::Keyboard(self.last_kb));
            }
            _ => {}
        }
    }

    /// Next report to send, if any is due at `now`.
    pub fn poll(&mut self, now: f64) -> Option<Report> {
        if let Some(Report::Keyboard(k)) = self.queue.front()
            && releases_keys(&self.kb_on_wire, k) && now - self.kb_press_ms < self.min_key_hold_ms {
                return None;
            }
        let releases = match self.queue.front() {
            Some(Report::Mouse(m)) => self.sent_buttons & !m.buttons != 0,
            Some(Report::Absolute(a)) => self.sent_abs_buttons & !a.buttons != 0,
            _ => false,
        };
        if releases && now - self.press_sent_ms < self.min_hold_ms {
            // Hold everything (order matters) until the click is long enough to register.
            return None;
        }
        if let Some(r) = self.queue.pop_front() {
            match r {
                Report::Keyboard(k) => {
                    if presses_keys(&self.kb_on_wire, &k) {
                        self.kb_press_ms = now;
                    }
                    self.kb_on_wire = k;
                    self.last_kb_sent_ms = now;
                }
                Report::Mouse(m) => {
                    self.note_buttons_sent(m.buttons, now);
                    self.last_mouse_sent_ms = now;
                }
                Report::Absolute(a) => {
                    if a.buttons & !self.sent_abs_buttons != 0 {
                        self.press_sent_ms = now;
                    }
                    self.sent_abs_buttons = a.buttons;
                    self.last_mouse_sent_ms = now;
                }
                Report::Consumer(_) => {}
            }
            return Some(r);
        }
        let due = self.last_motion_ms + self.min_motion_interval_ms;
        if self.has_mouse && now >= due {
            let abs_buttons = if self.abs_click_pair { self.buttons } else { 0 };
            let abs = self.abs.take().map(|(x, y)| {
                self.abs_last = Some((x, y));
                Report::Absolute(AbsoluteReport { buttons: abs_buttons, x, y })
            });
            let rel = self.take_motion().map(Report::Mouse);
            let first = match (abs, rel) {
                (Some(a), Some(r)) => {
                    self.queue.push_front(r); // wheel/rel motion goes right after, same tick
                    Some(a)
                }
                (a, r) => a.or(r),
            };
            if let Some(r) = first {
                // Phase-lock to a fixed grid while streaming: iOS derives pointer
                // acceleration from report arrival rate, so jitter reads as erratic speed.
                self.last_motion_ms = if now - due < self.min_motion_interval_ms { due } else { now };
                self.last_mouse_sent_ms = now;
                return Some(r);
            }
        }
        if !self.last_kb.is_empty() && now - self.last_kb_sent_ms >= self.keepalive_ms {
            self.last_kb_sent_ms = now;
            return Some(Report::Keyboard(self.last_kb));
        }
        if self.has_mouse && self.buttons != 0 && now - self.last_mouse_sent_ms >= self.keepalive_ms {
            self.last_mouse_sent_ms = now;
            return Some(Report::Mouse(MouseReport { buttons: self.buttons, ..Default::default() }));
        }
        None
    }

    /// When `poll` will next have something to send (ms, same clock as `now`), or
    /// `None` when idle. Lets the caller sleep until then instead of polling.
    pub fn next_due(&self, now: f64) -> Option<f64> {
        let mut due: Option<f64> = None;
        let mut at = |t: f64| {
            let t = t.max(now);
            due = Some(due.map_or(t, |d: f64| d.min(t)));
        };
        if let Some(front) = self.queue.front() {
            at(match front {
                Report::Keyboard(k) if releases_keys(&self.kb_on_wire, k) => self.kb_press_ms + self.min_key_hold_ms,
                Report::Mouse(m) if self.sent_buttons & !m.buttons != 0 => self.press_sent_ms + self.min_hold_ms,
                Report::Absolute(a) if self.sent_abs_buttons & !a.buttons != 0 => self.press_sent_ms + self.min_hold_ms,
                _ => now,
            });
        }
        let motion = self.abs.is_some() || self.dx != 0 || self.dy != 0 || self.wheel != 0 || self.pan != 0;
        if self.has_mouse && motion {
            at(self.last_motion_ms + self.min_motion_interval_ms);
        }
        if !self.last_kb.is_empty() {
            at(self.last_kb_sent_ms + self.keepalive_ms);
        }
        if self.has_mouse && self.buttons != 0 {
            at(self.last_mouse_sent_ms + self.keepalive_ms);
        }
        due
    }

    /// Return a report the transport could not send (link busy). It goes first next time.
    pub fn requeue_front(&mut self, r: Report) {
        self.queue.push_front(r);
    }

    /// True when anything is waiting (used to decide whether a flush timer is needed).
    pub fn has_pending(&self) -> bool {
        !self.queue.is_empty()
            || self.abs.is_some()
            || self.dx != 0
            || self.dy != 0
            || self.wheel != 0
            || self.pan != 0
            || !self.last_kb.is_empty()
            || self.buttons != 0
    }

    /// Drop everything (link lost: the target releases on disconnect by itself).
    pub fn clear(&mut self) {
        self.queue.clear();
        self.abs = None;
        self.dx = 0;
        self.dy = 0;
        self.wheel = 0;
        self.pan = 0;
        self.buttons = 0;
        self.last_kb = KeyboardReport::EMPTY;
        self.kb_on_wire = KeyboardReport::EMPTY;
    }

    fn note_buttons_sent(&mut self, buttons: u8, now: f64) {
        if buttons & !self.sent_buttons != 0 {
            self.press_sent_ms = now;
        }
        self.sent_buttons = buttons;
    }

    fn take_motion(&mut self) -> Option<MouseReport> {
        if self.dx == 0 && self.dy == 0 && self.wheel == 0 && self.pan == 0 {
            return None;
        }
        let x = self.dx.clamp(-self.rel_max, self.rel_max);
        let y = self.dy.clamp(-self.rel_max, self.rel_max);
        let w = self.wheel.clamp(-127, 127);
        let p = self.pan.clamp(-127, 127);
        self.dx -= x;
        self.dy -= y;
        self.wheel -= w;
        self.pan -= p;
        Some(MouseReport { buttons: self.buttons, x: x as i16, y: y as i16, wheel: w as i8, pan: p as i8 })
    }
}

/// Does `next` release any key or modifier that `prev` holds?
fn releases_keys(prev: &KeyboardReport, next: &KeyboardReport) -> bool {
    prev.modifiers & !next.modifiers != 0 || prev.keys.iter().any(|&k| k != 0 && !next.keys.contains(&k))
}

/// Does `next` press any key or modifier that `prev` does not hold?
fn presses_keys(prev: &KeyboardReport, next: &KeyboardReport) -> bool {
    releases_keys(next, prev)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn motion_is_coalesced_not_queued() {
        let mut s = Scheduler::new(15.0, true);
        for _ in 0..100 {
            s.push(&Command::Motion { dx: 3, dy: -1 });
        }
        let r = s.poll(0.0).unwrap();
        assert_eq!(r, Report::Mouse(MouseReport { x: 300, y: -100, ..Default::default() }));
        assert_eq!(s.poll(1.0), None);
    }

    #[test]
    fn motion_respects_interval() {
        let mut s = Scheduler::new(15.0, true);
        s.push(&Command::Motion { dx: 1, dy: 0 });
        assert!(s.poll(0.0).is_some());
        s.push(&Command::Motion { dx: 1, dy: 0 });
        assert_eq!(s.poll(5.0), None);
        assert!(s.poll(15.0).is_some());
    }

    #[test]
    fn streaming_motion_is_phase_locked_to_grid() {
        let mut s = Scheduler::new(30.0, true);
        let mut sent_at = vec![];
        // timer ticks every 2 ms with constant motion; jittery poll times must not drift the grid
        let mut t = 0.0;
        while t < 200.0 {
            s.push(&Command::Motion { dx: 1, dy: 0 });
            if s.poll(t).is_some() {
                sent_at.push(t);
            }
            t += 2.0;
        }
        assert_eq!(sent_at, vec![0.0, 30.0, 60.0, 90.0, 120.0, 150.0, 180.0]);
    }

    #[test]
    fn grid_resets_after_idle() {
        let mut s = Scheduler::new(30.0, true);
        s.push(&Command::Motion { dx: 1, dy: 0 });
        assert!(s.poll(0.0).is_some());
        // idle for a long time, then new motion goes out immediately
        s.push(&Command::Motion { dx: 1, dy: 0 });
        assert!(s.poll(1000.0).is_some());
        s.push(&Command::Motion { dx: 1, dy: 0 });
        assert!(s.poll(1020.0).is_none());
        assert!(s.poll(1030.0).is_some());
    }

    #[test]
    fn motion_flushed_before_click() {
        let mut s = Scheduler::new(15.0, true);
        s.push(&Command::Motion { dx: 10, dy: 0 });
        s.push(&Command::Buttons(1));
        assert_eq!(s.poll(0.0), Some(Report::Mouse(MouseReport { x: 10, ..Default::default() })));
        assert_eq!(s.poll(0.0), Some(Report::Mouse(MouseReport { buttons: 1, ..Default::default() })));
    }

    #[test]
    fn tap_to_click_is_held_long_enough() {
        let mut s = Scheduler::new(30.0, true);
        // trackpad tap: down and up arrive 3 ms apart
        s.push(&Command::Buttons(1));
        s.push(&Command::Buttons(0));
        assert_eq!(s.poll(0.0), Some(Report::Mouse(MouseReport { buttons: 1, ..Default::default() })));
        assert_eq!(s.poll(3.0), None, "release must wait");
        assert_eq!(s.poll(79.0), None);
        assert_eq!(s.poll(80.0), Some(Report::Mouse(MouseReport { buttons: 0, ..Default::default() })));
    }

    #[test]
    fn ios_click_is_absolute_then_relative_pair_held() {
        let mut s = Scheduler::new(30.0, true);
        s.abs_click_pair = true;
        s.rel_max = 127;
        s.push(&Command::Absolute { x: 100, y: 200 });
        assert_eq!(s.poll(0.0), Some(Report::Absolute(AbsoluteReport { buttons: 0, x: 100, y: 200 })));
        s.push(&Command::Buttons(1));
        s.push(&Command::Buttons(0));
        let abs = |b| Some(Report::Absolute(AbsoluteReport { buttons: b, x: 100, y: 200 }));
        let rel = |b| Some(Report::Mouse(MouseReport { buttons: b, ..Default::default() }));
        assert_eq!(s.poll(1.0), abs(1));
        assert_eq!(s.poll(1.0), rel(1));
        assert_eq!(s.poll(40.0), None, "release pair waits for the hold");
        assert_eq!(s.poll(81.0), abs(0));
        assert_eq!(s.poll(81.0), rel(0));
    }

    #[test]
    fn compact_mouse_motion_splits_at_127() {
        let mut s = Scheduler::new(0.0, true);
        s.rel_max = 127;
        s.push(&Command::Motion { dx: 300, dy: -5 });
        let mut xs = vec![];
        while let Some(Report::Mouse(m)) = s.poll(0.0) {
            xs.push(m.x);
        }
        assert_eq!(xs, vec![127, 127, 46]);
    }

    #[test]
    fn next_due_tracks_what_poll_will_send() {
        let mut s = Scheduler::new(30.0, true);
        assert_eq!(s.next_due(0.0), None, "idle: nothing to wake for");
        // motion: first report immediately, the next one on the 30 ms grid
        s.push(&Command::Motion { dx: 5, dy: 0 });
        assert_eq!(s.next_due(0.0), Some(0.0));
        assert!(s.poll(0.0).is_some());
        assert_eq!(s.next_due(1.0), None);
        s.push(&Command::Motion { dx: 5, dy: 0 });
        assert_eq!(s.next_due(4.0), Some(30.0));
        assert_eq!(s.poll(29.0), None);
        assert!(s.poll(30.0).is_some());
        // tap-to-click: release is due when the 80 ms hold ends
        s.push(&Command::Buttons(1));
        s.push(&Command::Buttons(0));
        assert!(s.poll(100.0).is_some());
        assert_eq!(s.next_due(101.0), Some(180.0));
        assert!(s.poll(180.0).is_some());
        // held key: keep-alive 100 ms after it was sent
        let held = KeyboardReport::from_held([4]);
        s.push(&Command::Keyboard(held));
        assert!(s.poll(200.0).is_some());
        assert_eq!(s.next_due(201.0), Some(300.0));
    }

    /// Driving the scheduler only at the times `next_due` asks for must send exactly
    /// what polling every millisecond would have sent.
    #[test]
    fn sleeping_until_next_due_loses_nothing() {
        let script: Vec<(f64, Command)> = vec![
            (0.0, Command::Motion { dx: 3, dy: 1 }),
            (7.0, Command::Motion { dx: 3, dy: 1 }),
            (12.0, Command::Buttons(1)),
            (15.0, Command::Buttons(0)),
            (40.0, Command::Keyboard(KeyboardReport::from_held([4]))),
            (90.0, Command::Motion { dx: -9, dy: 2 }),
            (260.0, Command::Keyboard(KeyboardReport::EMPTY)),
        ];
        let run = |event_driven: bool| -> Vec<(f64, Report)> {
            let mut s = Scheduler::new(30.0, true);
            let mut sent = vec![];
            let mut i = 0;
            let mut t = 0.0;
            let mut wake: Option<f64> = None;
            while t <= 600.0 {
                let mut woke = !event_driven || wake.is_some_and(|w| t >= w);
                while i < script.len() && script[i].0 <= t {
                    s.push(&script[i].1);
                    i += 1;
                    woke = true; // an input event also wakes the loop
                }
                if woke {
                    while let Some(r) = s.poll(t) {
                        sent.push((t, r));
                    }
                    wake = s.next_due(t);
                }
                t += 1.0;
            }
            sent
        };
        assert_eq!(run(true), run(false));
    }

    #[test]
    fn synthesized_key_tap_is_held() {
        let mut s = Scheduler::new(30.0, true);
        let arrow = KeyboardReport::from_held([0x4F]);
        s.push(&Command::Keyboard(arrow));
        s.push(&Command::Keyboard(KeyboardReport::EMPTY));
        assert_eq!(s.poll(0.0), Some(Report::Keyboard(arrow)));
        assert_eq!(s.poll(10.0), None);
        assert_eq!(s.poll(30.0), Some(Report::Keyboard(KeyboardReport::EMPTY)));
    }

    #[test]
    fn slow_click_is_not_delayed() {
        let mut s = Scheduler::new(30.0, true);
        s.push(&Command::Buttons(1));
        assert!(s.poll(0.0).is_some());
        s.push(&Command::Buttons(0));
        assert_eq!(s.poll(120.0), Some(Report::Mouse(MouseReport { buttons: 0, ..Default::default() })));
    }

    #[test]
    fn absolute_position_is_coalesced_and_precedes_click() {
        let mut s = Scheduler::new(30.0, true);
        s.push(&Command::Absolute { x: 1, y: 1 });
        s.push(&Command::Absolute { x: 500, y: 600 });
        s.push(&Command::Buttons(1));
        assert_eq!(s.poll(0.0), Some(Report::Absolute(AbsoluteReport { buttons: 0, x: 500, y: 600 })));
        assert_eq!(s.poll(0.0), Some(Report::Mouse(MouseReport { buttons: 1, ..Default::default() })));
        assert_eq!(s.poll(0.0), None);
    }

    #[test]
    fn absolute_and_wheel_share_a_tick() {
        let mut s = Scheduler::new(30.0, true);
        s.push(&Command::Absolute { x: 10, y: 20 });
        s.push(&Command::Wheel { v: 2, h: 0 });
        assert_eq!(s.poll(0.0), Some(Report::Absolute(AbsoluteReport { buttons: 0, x: 10, y: 20 })));
        assert_eq!(s.poll(0.0), Some(Report::Mouse(MouseReport { wheel: 2, ..Default::default() })));
    }

    #[test]
    fn huge_motion_splits_without_loss() {
        let mut s = Scheduler::new(0.0, true);
        s.push(&Command::Motion { dx: -70000, dy: 0 });
        let mut total = 0i32;
        while let Some(Report::Mouse(m)) = s.poll(0.0) {
            total += m.x as i32;
        }
        assert_eq!(total, -70000);
    }

    #[test]
    fn held_key_keepalive() {
        let mut s = Scheduler::new(15.0, true);
        let held = KeyboardReport::from_held([4]);
        s.push(&Command::Keyboard(held));
        assert_eq!(s.poll(0.0), Some(Report::Keyboard(held)));
        assert_eq!(s.poll(50.0), None);
        assert_eq!(s.poll(100.0), Some(Report::Keyboard(held)));
        s.push(&Command::Keyboard(KeyboardReport::EMPTY));
        assert_eq!(s.poll(101.0), Some(Report::Keyboard(KeyboardReport::EMPTY)));
        assert_eq!(s.poll(500.0), None);
    }

    #[test]
    fn requeued_report_goes_first() {
        let mut s = Scheduler::new(15.0, true);
        s.push(&Command::Consumer(0xE9));
        s.push(&Command::Consumer(0));
        let first = s.poll(0.0).unwrap();
        s.requeue_front(first);
        assert_eq!(s.poll(0.0), Some(first));
    }

    #[test]
    fn keyboard_only_drops_mouse_commands() {
        let mut s = Scheduler::new(15.0, false);
        s.push(&Command::Motion { dx: 5, dy: 5 });
        s.push(&Command::Buttons(1));
        assert_eq!(s.poll(100.0), None);
    }

    #[test]
    fn zoom_sends_ctrl_down_wheel_ctrl_up_in_order() {
        let mut s = Scheduler::new(8.0, true);
        s.push(&Command::Zoom { steps: 2 });
        let mut got = Vec::new();
        let mut t = 0.0;
        while got.len() < 3 && t < 500.0 {
            if let Some(r) = s.poll(t) {
                got.push(r);
            }
            t += 5.0;
        }
        assert!(matches!(got[0], Report::Keyboard(k) if k.modifiers & 0x01 != 0));
        assert!(matches!(got[1], Report::Mouse(m) if m.wheel == 2));
        assert!(matches!(got[2], Report::Keyboard(k) if k.modifiers == 0));
    }
}