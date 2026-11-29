//! App-side animation state (docs/app-restyle.md "Motion"): pane open/close and chevron
//! rotation, at most 150 ms, ease-out. Pure and clock-injected so it is testable.
//!
//! The app subscribes to `window::frames()` only while [`Motion::active`] (see
//! `App::subscription`); each frame calls [`Motion::frame`], which drops finished animations,
//! so the subscription ends by itself. With reduce-motion on, [`Motion::start`] records nothing
//! and every change is instant.

use crate::app::Pane;
use hk_ui::motion::{ease_out, DURATION};
use std::collections::HashMap;
use std::time::Instant;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    /// The right pane: 0 hidden … 1 shown.
    Pane,
    /// The inline sidebar: 0 hidden … 1 shown.
    Sidebar,
    /// A sidebar group's chevron: 0 collapsed (pointing right) … 1 open (pointing down).
    Group(String),
}

#[derive(Clone, Copy, Debug)]
struct Anim {
    start: Instant,
    from: f32,
    to: f32,
}

#[derive(Debug)]
pub struct Motion {
    anims: HashMap<Key, Anim>,
    /// The clock the view reads (the last frame's time, so `view` stays pure).
    pub now: Instant,
    /// A pane that is sliding out: still drawn until its animation ends.
    pub closing_pane: Option<Pane>,
    /// The sidebar is sliding out.
    pub closing_sidebar: bool,
}

impl Default for Motion {
    fn default() -> Self {
        Motion { anims: HashMap::new(), now: Instant::now(), closing_pane: None, closing_sidebar: false }
    }
}

impl Motion {
    /// Animate `key` from where it is now (mid-flight or `from`) to `to`. With `enabled` false
    /// (reduce-motion) nothing is recorded: the value jumps.
    pub fn start(&mut self, key: Key, from: f32, to: f32, enabled: bool, now: Instant) {
        if !enabled {
            self.anims.remove(&key);
            if key == Key::Pane {
                self.closing_pane = None;
            }
            if key == Key::Sidebar {
                self.closing_sidebar = false;
            }
            return;
        }
        let cur = self.value_at(&key, from, now);
        self.now = now;
        self.anims.insert(key, Anim { start: now, from: cur, to });
    }

    fn value_at(&self, key: &Key, rest: f32, now: Instant) -> f32 {
        match self.anims.get(key) {
            Some(a) => {
                let t = now.saturating_duration_since(a.start).as_secs_f32() / DURATION.as_secs_f32();
                a.from + (a.to - a.from) * ease_out(t)
            }
            None => rest,
        }
    }

    /// The value of `key` at the last frame, or `rest` when it is not animating.
    pub fn value(&self, key: &Key, rest: f32) -> f32 {
        self.value_at(key, rest, self.now)
    }

    pub fn animating(&self, key: &Key) -> bool {
        self.anims.contains_key(key)
    }

    /// Anything in flight (the frames subscription is on exactly while this is true).
    pub fn active(&self) -> bool {
        !self.anims.is_empty()
    }

    /// A frame at `now`: advance the clock and drop what has finished.
    pub fn frame(&mut self, now: Instant) {
        self.now = now;
        self.anims.retain(|_, a| now.saturating_duration_since(a.start) < DURATION);
        if !self.anims.contains_key(&Key::Pane) {
            self.closing_pane = None;
        }
        if !self.anims.contains_key(&Key::Sidebar) {
            self.closing_sidebar = false;
        }
    }

    /// Turning reduce-motion on mid-flight: finish everything now.
    pub fn stop_all(&mut self) {
        self.anims.clear();
        self.closing_pane = None;
        self.closing_sidebar = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn runs_150ms_ease_out_then_goes_idle() {
        let t0 = Instant::now();
        let mut m = Motion::default();
        assert!(!m.active());
        m.start(Key::Pane, 0.0, 1.0, true, t0);
        assert!(m.active());
        m.frame(t0 + Duration::from_millis(50));
        let v = m.value(&Key::Pane, 1.0);
        assert!(v > 50.0 / 150.0 && v < 1.0, "ease-out runs ahead of linear: {v}");
        m.frame(t0 + Duration::from_millis(149));
        assert!(m.active());
        m.frame(t0 + Duration::from_millis(150));
        assert!(!m.active(), "done at 150 ms");
        assert_eq!(m.value(&Key::Pane, 1.0), 1.0);
    }

    #[test]
    fn reduce_motion_records_nothing() {
        let t0 = Instant::now();
        let mut m = Motion::default();
        m.closing_pane = Some(Pane::Ledger);
        m.start(Key::Pane, 1.0, 0.0, false, t0);
        assert!(!m.active());
        assert_eq!(m.closing_pane, None);
        m.start(Key::Group("Pinned".into()), 0.0, 1.0, false, t0);
        assert!(!m.active());
    }

    #[test]
    fn reversing_mid_flight_starts_from_the_current_value() {
        let t0 = Instant::now();
        let mut m = Motion::default();
        m.start(Key::Sidebar, 0.0, 1.0, true, t0);
        m.frame(t0 + Duration::from_millis(40));
        let mid = m.value(&Key::Sidebar, 1.0);
        m.start(Key::Sidebar, 1.0, 0.0, true, t0 + Duration::from_millis(40));
        assert!((m.value(&Key::Sidebar, 0.0) - mid).abs() < 1e-4, "no jump");
        m.closing_sidebar = true;
        m.frame(t0 + Duration::from_millis(400));
        assert!(!m.active() && !m.closing_sidebar);
    }
}
