//! Motion primitives, mirroring Pulse's `ui::EasingCurve` / `MotionSpec`.
//!
//! Pulse defines `EasingCurve { Linear, OutQuad, OutCubic, InOutQuad,
//! InOutSine, OutSine }` and `MotionSpec { duration_ms, easing, delay_ms }`
//! (`src/ui/fluent_components.h:34..59`), then evaluates
//! `Ease(curve, (elapsed - delay) / duration)`. Using the same names and the
//! same formulas keeps our timings comparable with theirs.

use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Easing {
    Linear,
    OutQuad,
    OutCubic,
    InOutQuad,
    InOutSine,
    OutSine,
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
/// Pulse menus open with `MotionSpec{120.0f, OutQuad}` and travel
/// `MenuTravelDip` (8 DIP) while fading in (`fluent_menu.cpp:2646`).
pub const FLYOUT: Motion = Motion::new(120.0, Easing::OutQuad);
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
