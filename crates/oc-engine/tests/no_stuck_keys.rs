//! Property test for the core safety guarantee, across several devices at once.
//!
//! Whatever the interleaving of keys, buttons, media keys, edge crossings to any
//! of five devices (absolute, relative, D-pad, plus an iPad chained to the iPhone
//! and an Android chained below the iPad), hotkeys, failsafe taps, link
//! drops, device reconfiguration and suspends — once every physical key/button is
//! released, nothing is held on the local OS *or on any device*, HID data never
//! leaves while LOCAL, and every HID command is routed to exactly one device.

use oc_engine::{Command, Config, Engine, Input, Point, Rect, Side, Target, TargetId, TargetMode, Verdict};
use oc_hid::usage::key;
use oc_hid::KeyboardReport;
use proptest::prelude::*;
use std::collections::BTreeMap;

const KEYS: [u8; 8] = [key::LEFT_CTRL, key::LEFT_ALT, key::W, key::A, key::LEFT_SHIFT, 0x05, 0x1E, 0x20];
const RIGHT: Point = Point::new(999.0, 400.0);
const LEFT: Point = Point::new(0.0, 400.0);
const TOP: Point = Point::new(500.0, 0.0);
const MID: Point = Point::new(500.0, 400.0);

#[derive(Debug, Clone)]
enum Op {
    Key(usize),
    Repeat(usize),
    Button(u8),
    Push(u8),
    Move(i8, i8),
    Fling,
    Link(u8, bool),
    Reconfigure(bool),
    Manual(u8),
    Suspend,
    Wait(u16),
    Scroll,
    Media,
    CtrlTap,
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        4 => (0..KEYS.len()).prop_map(Op::Key),
        1 => (0..KEYS.len()).prop_map(Op::Repeat),
        3 => (0..3u8).prop_map(Op::Button),
        4 => (0..3u8).prop_map(Op::Push),
        3 => (any::<i8>(), any::<i8>()).prop_map(|(x, y)| Op::Move(x, y)),
        1 => Just(Op::Fling),
        1 => ((1..=5u8), any::<bool>()).prop_map(|(i, b)| Op::Link(i, b)),
        1 => any::<bool>().prop_map(Op::Reconfigure),
        1 => (1..=5u8).prop_map(Op::Manual),
        1 => Just(Op::Suspend),
        2 => (0..1500u16).prop_map(Op::Wait),
        1 => Just(Op::Scroll),
        1 => Just(Op::Media),
        1 => Just(Op::CtrlTap),
    ]
}

fn targets(all: bool) -> Vec<Target> {
    let mut v = vec![
        Target::new(1, Side::Right, TargetMode::Absolute { width: 393.0, height: 852.0 }),
        Target::new(2, Side::Left, TargetMode::Relative),
    ];
    // Chained: an iPad to the right of the iPhone, an Android below the iPad's right half.
    let mut ipad = Target::new(4, Side::Right, TargetMode::Absolute { width: 1180.0, height: 820.0 });
    ipad.parent = Some(1);
    ipad.span = (0.2, 0.9);
    v.push(ipad);
    let mut android = Target::new(5, Side::Bottom, TargetMode::Relative);
    android.parent = Some(4);
    android.span = (0.5, 1.0);
    v.push(android);
    if all {
        let mut tv = Target::new(3, Side::Top, TargetMode::Dpad { step: 60.0 });
        tv.tv_buttons = true;
        v.push(tv);
    }
    v
}

#[derive(Default, Clone, Copy)]
struct Remote {
    kb: KeyboardReport,
    buttons: u8,
    consumer: u16,
}

struct World {
    e: Engine,
    now: f64,
    phys_key: [bool; 256],
    phys_btn: [bool; 5],
    phys_media: bool,
    local_key: [bool; 256],
    local_btn: [bool; 5],
    route: Option<TargetId>,
    remotes: BTreeMap<TargetId, Remote>,
}

impl World {
    fn new() -> Self {
        let mut e = Engine::new(Config::default());
        e.set_displays(vec![Rect::new(0.0, 0.0, 1000.0, 800.0)]);
        let mut out = vec![];
        e.set_targets(0.0, targets(true), &mut out);
        for id in 1..=5 {
            e.set_link(0.0, id, true, &mut out);
        }
        Self {
            e,
            now: 0.0,
            phys_key: [false; 256],
            phys_btn: [false; 5],
            phys_media: false,
            local_key: [false; 256],
            local_btn: [false; 5],
            route: None,
            remotes: BTreeMap::new(),
        }
    }

    fn absorb(&mut self, out: &[Command]) {
        for c in out {
            match *c {
                Command::EnterRemote { target, .. } => {
                    assert!(self.route.is_none(), "entered {target} while still routed to {:?}", self.route);
                    self.route = Some(target);
                }
                Command::ExitRemote { target, .. } => {
                    assert_eq!(self.route, Some(target), "exit for a device we were not routed to");
                    self.route = None;
                }
                Command::SwitchRemote { from, to } => {
                    assert_eq!(self.route, Some(from), "switch from a device we were not routed to");
                    let r = self.remotes.entry(from).or_default();
                    assert!(r.kb.is_empty() && r.buttons == 0 && r.consumer == 0, "left {from} with something held");
                    self.route = Some(to);
                }
                hid => {
                    let Some(t) = self.route else {
                        panic!("HID data emitted while LOCAL: {hid:?}");
                    };
                    let r = self.remotes.entry(t).or_default();
                    match hid {
                        Command::Keyboard(k) => r.kb = k,
                        Command::Buttons(b) => r.buttons = b,
                        Command::Consumer(u) => r.consumer = u,
                        _ => {}
                    }
                }
            }
        }
        assert_eq!(self.route, self.e.active_target(), "routing and engine disagree");
    }

    fn run(&mut self, f: impl FnOnce(&mut Engine, f64, &mut Vec<Command>) -> Verdict) -> Verdict {
        self.now += 1.0;
        let mut out = vec![];
        let v = f(&mut self.e, self.now, &mut out);
        self.absorb(&out);
        v
    }

    fn input(&mut self, i: Input) -> Verdict {
        self.run(|e, now, out| e.handle(now, i, out))
    }

    fn key(&mut self, u: u8, down: bool) {
        self.phys_key[u as usize] = down;
        if self.input(Input::Key { usage: u, down, repeat: false }) == Verdict::Pass {
            self.local_key[u as usize] = down;
        }
    }

    fn button(&mut self, i: u8, down: bool) {
        self.phys_btn[i as usize] = down;
        if self.input(Input::Button { index: i, down }) == Verdict::Pass {
            self.local_btn[i as usize] = down;
        }
    }

    fn step(&mut self, op: &Op) {
        match *op {
            Op::Key(i) => {
                let u = KEYS[i];
                let down = !self.phys_key[u as usize];
                self.key(u, down);
            }
            Op::Repeat(i) => {
                let u = KEYS[i];
                if self.phys_key[u as usize]
                    && self.input(Input::Key { usage: u, down: true, repeat: true }) == Verdict::Pass
                {
                    self.local_key[u as usize] = true;
                }
            }
            Op::Button(i) => {
                let down = !self.phys_btn[i as usize];
                self.button(i, down);
            }
            Op::Push(which) => {
                let (pos, dx, dy) = match which {
                    0 => (RIGHT, 6.0, 0.0),
                    1 => (LEFT, -6.0, 0.0),
                    _ => (TOP, 0.0, -6.0),
                };
                for _ in 0..4 {
                    self.input(Input::Motion { dx, dy, pos });
                }
            }
            Op::Move(x, y) => {
                for _ in 0..3 {
                    self.input(Input::Motion { dx: x as f64 * 4.0, dy: y as f64 * 4.0, pos: MID });
                }
            }
            Op::Fling => {
                for _ in 0..6 {
                    self.input(Input::Motion { dx: 0.0, dy: 150.0, pos: MID });
                }
            }
            Op::Link(id, up) => {
                self.run(|e, now, out| {
                    e.set_link(now, id as TargetId, up, out);
                    Verdict::Pass
                });
            }
            Op::Reconfigure(all) => {
                self.run(|e, now, out| {
                    e.set_targets(now, targets(all), out);
                    Verdict::Pass
                });
            }
            Op::Manual(id) => {
                self.run(|e, now, out| {
                    e.enter_target(now, id as TargetId, MID, out);
                    Verdict::Pass
                });
            }
            Op::Suspend => {
                self.run(|e, now, out| {
                    e.suspend(now, out);
                    Verdict::Pass
                });
            }
            Op::Wait(ms) => self.now += ms as f64,
            Op::Scroll => {
                self.input(Input::Scroll { v: 1.0, h: 0.0 });
            }
            Op::Media => {
                let down = !self.phys_media;
                self.phys_media = down;
                self.input(Input::Consumer { usage: 0xE9, down });
            }
            Op::CtrlTap => {
                if !self.phys_key[key::LEFT_CTRL as usize] {
                    self.key(key::LEFT_CTRL, true);
                    self.key(key::LEFT_CTRL, false);
                }
            }
        }
    }

    fn release_everything(&mut self) {
        for u in KEYS {
            if self.phys_key[u as usize] {
                self.key(u, false);
            }
        }
        for i in 0..5u8 {
            if self.phys_btn[i as usize] {
                self.button(i, false);
            }
        }
        if self.phys_media {
            self.phys_media = false;
            self.input(Input::Consumer { usage: 0xE9, down: false });
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 4000, ..ProptestConfig::default() })]

    #[test]
    fn nothing_ever_stays_held_on_any_device(ops in proptest::collection::vec(op(), 1..250)) {
        let mut w = World::new();
        for o in &ops {
            w.step(o);
        }
        w.release_everything();

        let stuck_local: Vec<usize> = (0..256).filter(|&u| w.local_key[u]).collect();
        prop_assert!(stuck_local.is_empty(), "keys stuck on local OS: {:x?}", stuck_local);
        prop_assert!(w.local_btn.iter().all(|b| !b), "button stuck on local OS");
        for (id, r) in &w.remotes {
            prop_assert!(r.kb.is_empty(), "keys stuck on device {}: {:?}", id, r.kb);
            prop_assert_eq!(r.buttons, 0, "button stuck on device {}", id);
            prop_assert_eq!(r.consumer, 0, "media/Back/Home stuck on device {}", id);
        }
    }
}

/// The random sequences above can reach the chained devices: a short scripted run
/// hops iPhone → iPad → Android with keys held, and nothing stays held anywhere.
#[test]
fn chained_devices_are_reachable_by_the_property_ops() {
    let mut w = World::new();
    w.step(&Op::Manual(1));
    w.step(&Op::Key(3)); // hold A on the phone
    w.step(&Op::Move(127, 0));
    w.step(&Op::Move(127, 0));
    assert_eq!(w.route, Some(4), "phone → iPad");
    w.step(&Op::Move(127, 127));
    w.step(&Op::Move(0, 127));
    assert_eq!(w.route, Some(5), "iPad → Android below its right half");
    w.release_everything();
    for (id, r) in &w.remotes {
        assert!(r.kb.is_empty() && r.buttons == 0 && r.consumer == 0, "something held on {id}");
    }
    assert!(w.local_key.iter().all(|k| !k));
}
