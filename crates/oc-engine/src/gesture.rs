//! Trackpad gestures recognised from raw finger positions.
//!
//! While a device is being controlled the Mac's own gesture events are kept from
//! macOS (so a swipe can't switch Spaces behind the user's back), which also keeps
//! macOS from turning touches into pinch and swipe events. oneCursor reads the
//! touches itself and recognises the few gestures a computer understands: pinch
//! (zoom) and three- or four-finger swipes.

/// A finger on the trackpad, normalised: x 0 (left) ..= 1 (right), y 0 (bottom) ..= 1 (top).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Touch {
    pub x: f64,
    pub y: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Swipe {
    Up,
    Down,
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gesture {
    /// Zoom by this many steps (+ = in).
    Zoom(i32),
    /// A swipe with this many fingers (3 or 4).
    Swipe { fingers: u8, dir: Swipe },
}

/// Distance change (fraction of the starting distance) that makes two fingers a pinch
/// rather than a two-finger scroll.
const PINCH_START: f64 = 0.12;
/// Distance change (log ratio) per zoom step once pinching.
const PINCH_STEP: f64 = 0.10;
/// Centroid travel (fraction of the trackpad) that makes a swipe.
const SWIPE_X: f64 = 0.12;
const SWIPE_Y: f64 = 0.10;

#[derive(Default)]
pub struct Recognizer {
    fingers: usize,
    start: (f64, f64),
    start_dist: f64,
    last_dist: f64,
    pinching: bool,
    /// Log-ratio of distance not yet turned into zoom steps.
    pinch_acc: f64,
    /// A swipe already fired in this gesture (one per gesture).
    fired: bool,
}

fn centroid(t: &[Touch]) -> (f64, f64) {
    let n = t.len() as f64;
    (t.iter().map(|p| p.x).sum::<f64>() / n, t.iter().map(|p| p.y).sum::<f64>() / n)
}

fn spread(t: &[Touch]) -> f64 {
    let dx = t[0].x - t[1].x;
    let dy = t[0].y - t[1].y;
    (dx * dx + dy * dy).sqrt()
}

impl Recognizer {
    /// Feed the fingers currently on the trackpad; returns a gesture when one is made.
    pub fn update(&mut self, touches: &[Touch]) -> Option<Gesture> {
        let n = touches.len();
        if n == 0 {
            *self = Self::default();
            return None;
        }
        if n != self.fingers {
            // A finger landed or lifted: a new gesture starts here.
            *self = Self { fingers: n, start: centroid(touches), ..Self::default() };
            if n == 2 {
                self.start_dist = spread(touches);
                self.last_dist = self.start_dist;
            }
            return None;
        }
        match n {
            2 => {
                let d = spread(touches);
                if self.start_dist <= 1e-6 || d <= 1e-6 {
                    return None;
                }
                if !self.pinching && (d / self.start_dist - 1.0).abs() > PINCH_START {
                    self.pinching = true;
                    self.last_dist = self.start_dist;
                }
                if !self.pinching {
                    return None;
                }
                self.pinch_acc += (d / self.last_dist).ln();
                self.last_dist = d;
                let steps = (self.pinch_acc / PINCH_STEP).trunc();
                if steps == 0.0 {
                    return None;
                }
                self.pinch_acc -= steps * PINCH_STEP;
                Some(Gesture::Zoom(steps as i32))
            }
            3 | 4 if !self.fired => {
                let c = centroid(touches);
                let (dx, dy) = (c.0 - self.start.0, c.1 - self.start.1);
                let dir = if dx.abs() > SWIPE_X && dx.abs() > dy.abs() * 1.5 {
                    if dx > 0.0 { Swipe::Right } else { Swipe::Left }
                } else if dy.abs() > SWIPE_Y && dy.abs() > dx.abs() * 1.5 {
                    if dy > 0.0 { Swipe::Up } else { Swipe::Down }
                } else {
                    return None;
                };
                self.fired = true;
                Some(Gesture::Swipe { fingers: n as u8, dir })
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(pts: &[(f64, f64)]) -> Vec<Touch> {
        pts.iter().map(|&(x, y)| Touch { x, y }).collect()
    }

    #[test]
    fn spreading_two_fingers_zooms_in_and_pinching_zooms_out() {
        let mut r = Recognizer::default();
        let mut zoom = 0;
        for i in 0..=20 {
            let half = 0.1 + i as f64 * 0.01; // 0.2 apart -> 0.6 apart
            if let Some(Gesture::Zoom(s)) = r.update(&t(&[(0.5 - half, 0.5), (0.5 + half, 0.5)])) {
                zoom += s;
            }
        }
        assert!(zoom >= 8, "spread a lot: zoomed in {zoom}");
        let mut r = Recognizer::default();
        let mut zoom = 0;
        for i in 0..=20 {
            let half = 0.3 - i as f64 * 0.01;
            if let Some(Gesture::Zoom(s)) = r.update(&t(&[(0.5 - half, 0.5), (0.5 + half, 0.5)])) {
                zoom += s;
            }
        }
        assert!(zoom <= -6, "pinched: zoomed out {zoom}");
    }

    #[test]
    fn two_finger_scrolling_is_not_a_pinch() {
        let mut r = Recognizer::default();
        for i in 0..=30 {
            let y = 0.2 + i as f64 * 0.02;
            assert_eq!(r.update(&t(&[(0.4, y), (0.6, y + 0.01)])), None);
        }
    }

    #[test]
    fn three_and_four_finger_swipes_fire_once_in_their_direction() {
        let mut r = Recognizer::default();
        let mut got = Vec::new();
        for i in 0..=20 {
            let y = 0.3 + i as f64 * 0.02; // upward
            if let Some(g) = r.update(&t(&[(0.3, y), (0.5, y), (0.7, y)])) {
                got.push(g);
            }
        }
        assert_eq!(got, vec![Gesture::Swipe { fingers: 3, dir: Swipe::Up }]);
        r.update(&[]);
        let mut got = Vec::new();
        for i in 0..=20 {
            let x = 0.6 - i as f64 * 0.02; // leftward
            if let Some(g) = r.update(&t(&[(x, 0.4), (x + 0.1, 0.5), (x + 0.2, 0.4), (x + 0.3, 0.5)])) {
                got.push(g);
            }
        }
        assert_eq!(got, vec![Gesture::Swipe { fingers: 4, dir: Swipe::Left }]);
    }

    #[test]
    fn a_resting_hand_does_nothing() {
        let mut r = Recognizer::default();
        for _ in 0..50 {
            assert_eq!(r.update(&t(&[(0.3, 0.3), (0.5, 0.31), (0.7, 0.3)])), None);
        }
    }
}
