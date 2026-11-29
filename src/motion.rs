//! Motion primitives, mirroring Pulse's `ui::EasingCurve` / `MotionSpec`.
//!
//! Pulse defines `EasingCurve { Linear, OutQuad, OutCubic, InOutQuad,
//! InOutSine, OutSine }` and `MotionSpec { duration_ms, easing, delay_ms }`
//! (`src/ui/fluent_components.h:34..59`), then evaluates
//! `Ease(curve, (elapsed - delay) / duration)`. Using the same names and the
//! same formulas keeps our timings comparable with theirs.

use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Easing {
    Linear,
    OutQuad,
    OutCubic,
    InOutQuad,
    InOutSine,
    OutSine,
    /// CSS-style cubic bezier: control points (x1, y1, x2, y2), both x in 0..1.
    Bezier(f32, f32, f32, f32),
}

/// Evaluate `y` for progress `x` on the cubic bezier (0,0)-(x1,y1)-(x2,y2)-(1,1).
///
/// Solves `x(u) = t` with Newton-Raphson (three refinements, bisection fallback)
/// then reads `y(u)`; the same approach browsers use for `cubic-bezier()`.
fn cubic_bezier(t: f32, x1: f32, y1: f32, x2: f32, y2: f32) -> f32 {
    let cx = 3.0 * x1;
    let bx = 3.0 * (x2 - x1) - cx;
    let ax = 1.0 - cx - bx;
    let cy = 3.0 * y1;
    let by = 3.0 * (y2 - y1) - cy;
    let ay = 1.0 - cy - by;
    let sample_x = |u: f32| ((ax * u + bx) * u + cx) * u;
    let sample_dx = |u: f32| (3.0 * ax * u + 2.0 * bx) * u + cx;
    let sample_y = |u: f32| ((ay * u + by) * u + cy) * u;

    let mut u = t;
    for _ in 0..4 {
        let x = sample_x(u) - t;
        if x.abs() < 1e-5 {
            return sample_y(u);
        }
        let dx = sample_dx(u);
        if dx.abs() < 1e-6 {
            break;
        }
        u = (u - x / dx).clamp(0.0, 1.0);
    }
    // Bisection over u when Newton stalled (degenerate control points).
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    let mut u = t;
    for _ in 0..24 {
        let x = sample_x(u);
        if (x - t).abs() < 1e-5 {
            break;
        }
        if x < t {
            lo = u;
        } else {
            hi = u;
        }
        u = (lo + hi) * 0.5;
    }
    sample_y(u)
}

pub fn ease(curve: Easing, t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    match curve {
        Easing::Linear => t,
        Easing::OutQuad => 1.0 - (1.0 - t) * (1.0 - t),
        Easing::OutCubic => 1.0 - (1.0 - t) * (1.0 - t) * (1.0 - t),
        Easing::InOutQuad => {
            if t < 0.5 {
                2.0 * t * t
            } else {
                1.0 - (-2.0 * t + 2.0).powi(2) * 0.5
            }
        }
        Easing::InOutSine => -((std::f32::consts::PI * t).cos() - 1.0) * 0.5,
        Easing::OutSine => (std::f32::consts::PI * t * 0.5).sin(),
        Easing::Bezier(x1, y1, x2, y2) => cubic_bezier(t, x1, y1, x2, y2),
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Motion {
    pub duration_ms: f32,
    pub easing: Easing,
}

impl Motion {
    pub const fn new(duration_ms: f32, easing: Easing) -> Self {
        Self {
            duration_ms,
            easing,
        }
    }

    /// 0..1 eased progress after `elapsed`.
    pub fn progress(&self, elapsed: Duration) -> f32 {
        if self.duration_ms <= 0.0 {
            return 1.0;
        }
        let t = elapsed.as_secs_f32() * 1000.0 / self.duration_ms;
        ease(self.easing, t)
    }

    pub fn finished(&self, elapsed: Duration) -> bool {
        elapsed.as_secs_f32() * 1000.0 >= self.duration_ms
    }
}

// Pulse's named specs, plus the durations our controls use.
pub const HOVER: Motion = Motion::new(120.0, Easing::OutQuad);
/// `motion::SwitchSlide{120.0f, EasingCurve::Linear}`
pub const SWITCH: Motion = Motion::new(120.0, Easing::Linear);
pub const SLIDER: Motion = Motion::new(140.0, Easing::OutCubic);
/// Segmented-control pill travel: deliberately non-linear so the switch reads
/// as movement rather than a jump.
pub const SLIDE: Motion = Motion::new(160.0, Easing::OutCubic);
/// Pressing a slider grows its knob; releasing settles it back.
pub const PRESS: Motion = Motion::new(130.0, Easing::OutQuad);
/// Flyout open: 200 ms cubic-bezier(0.1, 0.9, 0.2, 1.0). Fast start, long
/// settle — the curve Windows 11 uses for flyout/popup reveals.
pub const FLYOUT: Motion = Motion::new(200.0, Easing::Bezier(0.1, 0.9, 0.2, 1.0));
/// Flyout dismiss: 140 ms ease-in cubic-bezier(0.4, 0.0, 0.9, 0.55) so it
/// accelerates away instead of lingering.
pub const FLYOUT_CLOSE: Motion = Motion::new(140.0, Easing::Bezier(0.4, 0.0, 0.9, 0.55));
/// `motion::MenuTravelDip`
pub const MENU_TRAVEL_DIP: f32 = 8.0;

/// A value tween: eases from `from` to `to` once `started`.
#[derive(Debug, Clone, Copy)]
pub struct Tween {
    pub from: f32,
    pub to: f32,
    pub started: std::time::Instant,
    pub motion: Motion,
}

impl Tween {
    pub fn new(from: f32, to: f32, motion: Motion) -> Self {
        Self {
            from,
            to,
            started: std::time::Instant::now(),
            motion,
        }
    }

    pub fn value(&self) -> f32 {
        let p = self.motion.progress(self.started.elapsed());
        self.from + (self.to - self.from) * p
    }

    pub fn done(&self) -> bool {
        self.motion.finished(self.started.elapsed())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn easing_endpoints() {
        for curve in [
            Easing::Linear,
            Easing::OutQuad,
            Easing::OutCubic,
            Easing::InOutQuad,
            Easing::InOutSine,
            Easing::OutSine,
        ] {
            assert!((ease(curve, 0.0)).abs() < 0.001, "{curve:?} at 0");
            assert!((ease(curve, 1.0) - 1.0).abs() < 0.001, "{curve:?} at 1");
        }
    }

    #[test]
    fn easing_is_monotonic() {
        for curve in [Easing::OutQuad, Easing::OutCubic, Easing::InOutQuad] {
            let mut previous = 0.0;
            for i in 0..=20 {
                let v = ease(curve, i as f32 / 20.0);
                assert!(v + 1e-4 >= previous, "{curve:?} went backwards at {i}");
                previous = v;
            }
        }
    }

    #[test]
    fn bezier_matches_endpoints_and_is_monotonic() {
        let curve = Easing::Bezier(0.1, 0.9, 0.2, 1.0);
        assert!((ease(curve, 0.0)).abs() < 1e-3);
        assert!((ease(curve, 1.0) - 1.0).abs() < 1e-3);
        // Same shape as a linear curve when control points sit on the diagonal.
        for i in 0..=10 {
            let t = i as f32 / 10.0;
            let linear = ease(Easing::Bezier(0.0, 0.0, 1.0, 1.0), t);
            assert!((linear - t).abs() < 1e-3, "linear bezier at {t} was {linear}");
        }
        let mut previous = 0.0;
        for i in 0..=20 {
            let v = ease(curve, i as f32 / 20.0);
            assert!(v + 1e-3 >= previous, "bezier went backwards at {i}");
            previous = v;
        }
        // Ease-in-out symmetrical curve is ~0.5 at the midpoint.
        let mid = ease(Easing::Bezier(0.42, 0.0, 0.58, 1.0), 0.5);
        assert!((mid - 0.5).abs() < 0.02, "midpoint was {mid}");
    }

    #[test]
    fn out_cubic_matches_formula() {
        // 1 - (1-t)^3, the same expression Pulse uses.
        let t = 0.5f32;
        assert!((ease(Easing::OutCubic, t) - (1.0 - 0.5f32.powi(3))).abs() < 1e-6);
    }

    #[test]
    fn motion_progress_clamps() {
        let m = Motion::new(100.0, Easing::Linear);
        assert_eq!(m.progress(Duration::from_millis(0)), 0.0);
        assert_eq!(m.progress(Duration::from_millis(50)), 0.5);
        assert_eq!(m.progress(Duration::from_millis(500)), 1.0);
        assert!(m.finished(Duration::from_millis(120)));
        assert!(!m.finished(Duration::from_millis(80)));
    }
}
