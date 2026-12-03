//! Timeline playhead presentation. macOS keeps the playhead in CoreAnimation
//! layers fed by the display link; Linux uses GPUI repaints driven by the
//! software playback clock, so these types are small state-compatible seams.
#[cfg(target_os = "macos")]
mod playhead_macos;
#[cfg(target_os = "macos")]
pub use playhead_macos::*;

#[cfg(not(target_os = "macos"))]
mod linux {
    use std::time::Instant;

    const TRAIL_GAIN: f64 = 0.3;
    const TRAIL_RESPONSE: f64 = 0.15;
    const TRAIL_MAX: f64 = 150.;

    #[derive(Default)]
    struct Trail {
        at: Option<(f64, Instant)>,
        width: f64,
        velocity: f64,
    }
    impl Trail {
        fn step(&mut self, x: f64, now: Instant) -> f64 {
            let Some((last, then)) = self.at.replace((x, now)) else {
                return 0.;
            };
            let dt = now.duration_since(then).as_secs_f64().min(0.25);
            if dt <= 0. {
                return self.width;
            }
            let target = (TRAIL_GAIN * (x - last) / dt).clamp(-TRAIL_MAX, TRAIL_MAX);
            let omega = 2. / TRAIL_RESPONSE;
            let decay = (-omega * dt).exp();
            let error = self.width - target;
            let b = self.velocity + omega * error;
            self.width = target + (error + b * dt) * decay;
            self.velocity = (self.velocity - omega * b * dt) * decay;
            if self.width.abs() < 0.5 && target.abs() < 0.5 {
                (self.width, self.velocity) = (0., 0.);
            }
            self.width
        }
        fn reset(&mut self) {
            *self = Self::default();
        }
    }

    /// Linux draws transport chrome in GPUI. This object keeps the same
    /// placement semantics and motion-trail state as the native implementation,
    /// so the transport feed can be shared without platform branching.
    #[derive(Default)]
    pub struct Playhead {
        spring: Trail,
        pub(crate) x: f64,
        pub(crate) travel: f64,
        pub(crate) visible: bool,
        shown: Vec<pm_panel_timeline::graph_render::Mark>,
    }
    impl Playhead {
        pub fn new() -> Self {
            Self::default()
        }
        pub fn style(&self, _t: &pm_design::Tokens, _scale: f64) {}
        #[allow(clippy::too_many_arguments)]
        pub fn place(
            &mut self,
            x: f64,
            travel: f64,
            _tracks_left: f64,
            _bottom: f64,
            _line: f64,
            _tall: f64,
            _ruler: f64,
            _playing: bool,
            _t: &pm_design::Tokens,
        ) {
            self.x = x;
            self.travel = travel;
            self.visible = true;
            let _ = self.spring.step(travel, Instant::now());
        }
        pub fn marks(
            &mut self,
            marks: &[pm_panel_timeline::graph_render::Mark],
            _height: f64,
            _scale: f64,
            _t: &pm_design::Tokens,
        ) {
            self.shown = marks.to_vec();
        }
        pub fn hide(&mut self) {
            self.visible = false;
            self.spring.reset();
            self.shown.clear();
        }
    }

    /// The skimmer's GPUI overlay state. The timeline surface already owns
    /// hover input; this records the line/chip placement for its repaint.
    #[derive(Default)]
    pub struct Skimmer {
        pub(crate) x: f64,
        pub(crate) top: f64,
        pub(crate) bottom: f64,
        pub(crate) code: String,
        pub(crate) visible: bool,
    }
    impl Skimmer {
        pub fn new() -> Self {
            Self::default()
        }
        #[allow(clippy::too_many_arguments)]
        pub fn place(
            &mut self,
            x: f64,
            top: f64,
            bottom: f64,
            code: &str,
            _height: f64,
            _scale: f64,
            _t: &pm_design::Tokens,
        ) {
            self.x = x;
            self.top = top;
            self.bottom = bottom;
            self.code = code.to_owned();
            self.visible = true;
        }
        pub fn hide(&mut self) {
            self.visible = false;
        }
    }

    #[cfg(test)]
    mod tests {
        use super::Trail;
        use std::time::{Duration, Instant};
        #[test]
        fn the_trail_follows_speed_then_settles_to_nothing() {
            let mut trail = Trail::default();
            let start = Instant::now();
            assert_eq!(trail.step(0., start), 0.);
            let mut width = 0.;
            for i in 1..=60 {
                width = trail.step(i as f64 * 5., start + Duration::from_millis(i * 1000 / 60));
            }
            assert!((width - 90.).abs() < 2., "{width}");
            let stop = start + Duration::from_secs(1);
            for i in 1..=60 {
                width = trail.step(300., stop + Duration::from_millis(i * 1000 / 60));
                assert!(width >= 0.);
            }
            assert_eq!(width, 0.);
        }
    }
}
#[cfg(not(target_os = "macos"))]
pub use linux::*;
