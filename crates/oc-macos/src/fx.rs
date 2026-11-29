//! Crossing-effect model, ported from the EdgeWrap transition playground
//! (`edgewrap_cursor_transition_playground.html`): same spawn parameters, timings,
//! spring sub-stepping and particle drag. Pure Rust — drawing lives in `feedback.rs`.
//!
//! Geometry uses a canonical edge frame: the screen edge is the line `x = edge_x`,
//! `inward` (+1 / −1) points into the screen, and `y` runs along the edge.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    /// Soft directional light bloom and glowing bezel filament.
    PortalGlow,
    /// Damped spring-physics bezier membrane that stretches inward and snaps back.
    ElasticMembrane,
    /// Directional glowing micro-particles and streaks scaled by crossing speed.
    VelocitySparks,
    /// Concentric semicircular rings with a directional entry chevron pulse.
    SonarRipple,
    /// Sharp chromatic bezel light bar flaring and shooting outward along the edge.
    EdgeLaserSweep,
}

pub fn clamp(v: f64, lo: f64, hi: f64) -> f64 {
    v.max(lo).min(hi)
}

pub fn ease_out_cubic(t: f64) -> f64 {
    1.0 - (1.0 - t).powi(3)
}

pub fn ease_out_expo(t: f64) -> f64 {
    if t >= 1.0 { 1.0 } else { 1.0 - 2f64.powf(-10.0 * t) }
}

/// xorshift32 → [0, 1). Stands in for Math.random().
#[derive(Clone, Debug)]
pub struct Rng(u32);

impl Rng {
    pub fn new(seed: u32) -> Self {
        Self(seed | 1)
    }
    pub fn next_f64(&mut self) -> f64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.0 = x;
        (x >> 8) as f64 / (1u32 << 24) as f64
    }
}

#[derive(Clone, Debug)]
pub struct Particle {
    pub x: f64,
    pub y: f64,
    pub vx: f64,
    pub vy: f64,
    pub size: f64,
    pub streak: bool,
    pub life: f64,
    pub max_life: f64,
    pub brightness: f64,
}

#[derive(Clone, Debug)]
pub enum Kind {
    Portal,
    Membrane { displacement: f64, spring_vel: f64, stiffness: f64, damping: f64, span: f64 },
    Sparks { particles: Vec<Particle> },
    Sonar { rings: u32, max_radius: f64 },
    Laser { max_spread: f64 },
}

#[derive(Clone, Debug)]
pub struct Effect {
    pub kind: Kind,
    pub edge_x: f64,
    pub y: f64,
    pub inward: f64,
    pub vel_norm: f64,
    pub scale: f64,
    /// The screen being left gets a subtler "exit" variant.
    pub is_exit: bool,
    pub rgb: [f64; 3],
    pub age: f64,
    pub duration: f64,
}

/// Everything a crossing needs to spawn an effect.
#[derive(Clone, Copy, Debug)]
pub struct Spawn {
    pub style: Style,
    pub edge_x: f64,
    pub y: f64,
    pub inward: f64,
    /// Pointer speed in px/s.
    pub speed: f64,
    pub is_exit: bool,
    /// The user's Scale setting (0.5–2.0).
    pub intensity: f64,
    pub rgb: [f64; 3],
}

impl Effect {
    pub fn spawn(s: Spawn, rng: &mut Rng) -> Effect {
        let vel_norm = clamp(s.speed / 900.0, 0.45, 2.2);
        let scale = s.intensity * if s.is_exit { 0.62 } else { 1.0 };
        let x = s.is_exit;
        let (kind, duration) = match s.style {
            Style::PortalGlow => (Kind::Portal, if x { 0.44 } else { 0.78 }),
            Style::ElasticMembrane => {
                let initial_depth = (if x { -36.0 } else { 74.0 }) * clamp(vel_norm, 0.7, 1.85) * scale;
                (
                    Kind::Membrane {
                        displacement: if x { initial_depth * 0.4 } else { initial_depth * 0.25 },
                        spring_vel: (if x { -220.0 } else { 620.0 }) * clamp(vel_norm, 0.7, 1.8) * scale,
                        stiffness: if x { 240.0 } else { 210.0 },
                        damping: if x { 14.0 } else { 10.5 },
                        span: (if x { 78.0 } else { 118.0 }) * clamp(0.85 + vel_norm * 0.25, 0.85, 1.45) * scale,
                    },
                    if x { 0.62 } else { 1.05 },
                )
            }
            Style::VelocitySparks => {
                let count = ((if x { 10.0 } else { 24.0 }) * clamp(vel_norm, 0.6, 1.9) * s.intensity.min(1.5)).round() as usize;
                let particles = (0..count)
                    .map(|_| {
                        let spread = (rng.next_f64() - 0.5) * if x { 1.5 } else { 1.35 };
                        let p_speed = (140.0 + rng.next_f64() * 440.0) * clamp(vel_norm, 0.65, 2.0) * scale;
                        let dir = if x { s.inward * 0.55 } else { s.inward };
                        let y = s.y + (rng.next_f64() - 0.5) * 14.0;
                        let size = (1.2 + rng.next_f64() * 2.4) * scale.sqrt();
                        let streak = rng.next_f64() < 0.45;
                        let life = 0.35 + rng.next_f64() * 0.45;
                        let max_life = 0.35 + rng.next_f64() * 0.45;
                        let brightness = 0.7 + rng.next_f64() * 0.3;
                        Particle {
                            x: s.edge_x,
                            y,
                            vx: spread.cos() * p_speed * dir,
                            vy: spread.sin() * p_speed,
                            size,
                            streak,
                            life,
                            max_life,
                            brightness,
                        }
                    })
                    .collect();
                (Kind::Sparks { particles }, if x { 0.48 } else { 0.85 })
            }
            Style::SonarRipple => (
                Kind::Sonar {
                    rings: if x { 2 } else { 3 },
                    max_radius: (if x { 76.0 } else { 138.0 }) * clamp(0.75 + vel_norm * 0.35, 0.75, 1.55) * scale,
                },
                if x { 0.48 } else { 0.88 },
            ),
            Style::EdgeLaserSweep => (
                Kind::Laser {
                    max_spread: (if x { 140.0 } else { 280.0 }) * clamp(0.75 + vel_norm * 0.45, 0.8, 1.75) * scale,
                },
                if x { 0.42 } else { 0.68 },
            ),
        };
        Effect {
            kind,
            edge_x: s.edge_x,
            y: s.y,
            inward: s.inward,
            vel_norm,
            scale,
            is_exit: s.is_exit,
            rgb: s.rgb,
            age: 0.0,
            duration,
        }
    }

    /// Conservative bounding box of everything this effect draws right now, in the
    /// canonical frame, as (x0, x1, y0, y1). Padded for glows, shadows and
    /// antialiasing. Only this area (∪ last frame's) is redrawn.
    pub fn extent(&self) -> Rect4 {
        const PAD: f64 = 22.0;
        let s = self.scale;
        let v = self.vel_norm;
        let ex = |e: bool, exit: f64, entry: f64| if e { exit } else { entry };
        // (signed depth range into the screen [min, max], half-length along the edge)
        let (back, depth, half) = match &self.kind {
            Kind::Portal => {
                let spread = ex(self.is_exit, 92.0, 168.0) * (0.75 + v * 0.32) * s;
                (0.0, ex(self.is_exit, 58.0, 118.0) * (0.7 + v * 0.4) * s, spread * 1.15)
            }
            Kind::Membrane { displacement, span, .. } => (displacement.min(0.0), displacement.max(0.0) + 16.0 * s, *span),
            Kind::Sparks { particles } => {
                let flare = (28.0 + 50.0) * s;
                let (mut lo, mut d, mut h): (f64, f64, f64) = (-flare, flare, flare);
                for p in particles.iter().filter(|p| p.life > 0.0) {
                    // head and tail (tail is 45 ms behind along the velocity)
                    for (x, y) in [(p.x, p.y), (p.x - p.vx * 0.045, p.y - p.vy * 0.045)] {
                        let depth = (x - self.edge_x) * self.inward;
                        lo = lo.min(depth - p.size * 2.0);
                        d = d.max(depth + p.size * 2.0);
                        h = h.max((y - self.y).abs() + p.size * 2.0);
                    }
                }
                (lo, d, h)
            }
            Kind::Sonar { max_radius, .. } => {
                let r = 6.0 + max_radius + 10.0 * s;
                (0.0, r.max((16.0 + 48.0) * s + 9.0 * s.min(1.45)), r)
            }
            Kind::Laser { max_spread } => {
                let bar = ex(self.is_exit, 3.5, 5.5) * s.min(1.5);
                let chroma = ex(self.is_exit, 1.5, 3.2) * s.min(1.4);
                let flare = ex(self.is_exit, 26.0, 58.0) * s;
                (-flare, flare.max(bar + chroma * 1.6 + bar), max_spread + 2.0)
            }
        };
        let far = self.edge_x + self.inward * (depth + PAD);
        let near = self.edge_x + self.inward * (back - PAD);
        [near.min(far), near.max(far), self.y - half - PAD, self.y + half + PAD]
    }

    /// Normalised progress 0..=1.
    pub fn t(&self) -> f64 {
        clamp(self.age / self.duration, 0.0, 1.0)
    }

    /// Advance by `dt` seconds (age and physics). Returns false once finished.
    pub fn step(&mut self, dt: f64) -> bool {
        self.age += dt;
        if self.age >= self.duration {
            return false;
        }
        match &mut self.kind {
            Kind::Membrane { displacement, spring_vel, stiffness, damping, .. } => {
                // Sub-stepped damped harmonic oscillator, as in the playground.
                let sub = 3;
                let h = dt.min(0.033) / sub as f64;
                for _ in 0..sub {
                    let acc = -*stiffness * *displacement - *damping * *spring_vel;
                    *spring_vel += acc * h;
                    *displacement += *spring_vel * h;
                }
            }
            Kind::Sparks { particles } => {
                let drag = 0.06f64.powf(dt); // smooth exponential deceleration
                for p in particles.iter_mut() {
                    p.life -= dt;
                    if p.life <= 0.0 {
                        continue;
                    }
                    p.x += p.vx * dt;
                    p.y += p.vy * dt;
                    p.vx *= drag;
                    p.vy *= drag;
                }
            }
            _ => {}
        }
        true
    }
}

/// Bright line flash on the seam (the screen edge) at the crossing point.
#[derive(Clone, Debug)]
pub struct SeamFlash {
    pub y: f64,
    pub age: f64,
    pub duration: f64,
    pub scale: f64,
    pub rgb: [f64; 3],
}

/// Axis-aligned box in the canonical frame: [x0, x1, y0, y1].
pub type Rect4 = [f64; 4];

/// Smallest box containing both.
pub fn union(a: Rect4, b: Rect4) -> Rect4 {
    [a[0].min(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].max(b[3])]
}

impl SeamFlash {
    /// Bounding box of the flash line drawn at `seam_x`.
    pub fn extent(&self, seam_x: f64) -> Rect4 {
        let half = (60.0 + 130.0) * self.scale + 8.0;
        [seam_x - 10.0, seam_x + 10.0, self.y - half, self.y + half]
    }

    pub fn new(y: f64, intensity: f64, rgb: [f64; 3]) -> Self {
        Self { y, age: 0.0, duration: 0.52, scale: intensity, rgb }
    }

    pub fn t(&self) -> f64 {
        clamp(self.age / self.duration, 0.0, 1.0)
    }

    pub fn step(&mut self, dt: f64) -> bool {
        self.age += dt;
        self.age < self.duration
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spawn(style: Style, is_exit: bool, speed: f64) -> Effect {
        let mut rng = Rng::new(42);
        Effect::spawn(
            Spawn { style, edge_x: 0.0, y: 300.0, inward: 1.0, speed, is_exit, intensity: 1.0, rgb: [0.13, 0.83, 0.93] },
            &mut rng,
        )
    }

    #[test]
    fn exit_variant_is_smaller_and_shorter() {
        for style in [Style::PortalGlow, Style::ElasticMembrane, Style::VelocitySparks, Style::SonarRipple, Style::EdgeLaserSweep] {
            let (entry, exit) = (spawn(style, false, 900.0), spawn(style, true, 900.0));
            assert!(exit.duration < entry.duration, "{style:?}");
            assert!((exit.scale - 0.62).abs() < 1e-9 && entry.scale == 1.0);
        }
    }

    #[test]
    fn membrane_stretches_inward_then_settles() {
        let mut e = spawn(Style::ElasticMembrane, false, 900.0);
        let mut peak: f64 = 0.0;
        while e.step(1.0 / 60.0) {
            if let Kind::Membrane { displacement, .. } = e.kind {
                peak = peak.max(displacement);
            }
        }
        assert!(peak > 30.0, "visible inward stretch (playground constants), got {peak}");
        let Kind::Membrane { displacement, .. } = e.kind else { unreachable!() };
        assert!(displacement.abs() < 6.0, "settled near rest at the end, got {displacement}");
    }

    #[test]
    fn faster_crossings_make_more_sparks_and_throw_them_inward() {
        let count = |speed| match spawn(Style::VelocitySparks, false, speed).kind {
            Kind::Sparks { particles } => particles.len(),
            _ => 0,
        };
        assert!(count(2000.0) > count(300.0));
        let mut e = spawn(Style::VelocitySparks, false, 1200.0);
        for _ in 0..10 {
            e.step(1.0 / 60.0);
        }
        let Kind::Sparks { particles } = &e.kind else { unreachable!() };
        assert!(particles.iter().all(|p| p.x > 0.0), "every spark moved into the screen");
    }

    #[test]
    fn velocity_normalisation_matches_playground() {
        assert_eq!(spawn(Style::PortalGlow, false, 0.0).vel_norm, 0.45);
        assert_eq!(spawn(Style::PortalGlow, false, 900.0).vel_norm, 1.0);
        assert_eq!(spawn(Style::PortalGlow, false, 99_999.0).vel_norm, 2.2);
    }

    /// Every point an effect can draw must lie inside its extent, or redraws would
    /// leave smears. Check sparks (the moving, hardest case) every frame.
    #[test]
    fn spark_extent_contains_every_particle_every_frame() {
        for inward in [1.0, -1.0] {
            let mut rng = Rng::new(9);
            let mut e = Effect::spawn(
                Spawn { style: Style::VelocitySparks, edge_x: 200.0, y: 400.0, inward, speed: 2600.0, is_exit: false, intensity: 2.0, rgb: [1.0; 3] },
                &mut rng,
            );
            while e.step(1.0 / 60.0) {
                let [x0, x1, y0, y1] = e.extent();
                let Kind::Sparks { particles } = &e.kind else { unreachable!() };
                for p in particles.iter().filter(|p| p.life > 0.0) {
                    for (x, y) in [(p.x, p.y), (p.x - p.vx * 0.045, p.y - p.vy * 0.045)] {
                        assert!(x >= x0 && x <= x1 && y >= y0 && y <= y1, "particle ({x},{y}) outside {:?}", [x0, x1, y0, y1]);
                    }
                }
            }
        }
    }

    #[test]
    fn extents_are_far_smaller_than_a_full_band() {
        for style in [Style::PortalGlow, Style::ElasticMembrane, Style::SonarRipple, Style::EdgeLaserSweep] {
            let e = spawn(style, false, 900.0);
            let [x0, x1, y0, y1] = e.extent();
            let area = (x1 - x0) * (y1 - y0);
            assert!(area < 0.5 * 920.0 * 460.0, "{style:?} extent {area} px²");
        }
    }

    #[test]
    fn effects_and_flashes_finish() {
        let mut e = spawn(Style::SonarRipple, false, 900.0);
        let mut frames = 0;
        while e.step(1.0 / 60.0) {
            frames += 1;
        }
        assert!((50..=54).contains(&frames), "≈0.88 s at 60 fps, got {frames}");
        let mut f = SeamFlash::new(0.0, 1.0, [1.0, 1.0, 1.0]);
        let mut n = 0;
        while f.step(1.0 / 60.0) {
            n += 1;
        }
        assert!((30..=32).contains(&n));
    }
}
