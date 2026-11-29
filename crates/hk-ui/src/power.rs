//! Power awareness: battery detection, frame-rate cap and reduce-motion.
//!
//! Nothing here polls. The AC state is read from `/sys/class/power_supply/AC*/online` (also
//! `ADP*`/`ACAD*`) at most every 10 s, and only while frames are being drawn anyway, so an idle
//! window does no work at all.

use std::time::{Duration, Instant};

/// Reduce-motion setting (app-polish.md: auto = on while on battery).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReduceMotion {
    #[default]
    Auto,
    On,
    Off,
}

/// Power settings for the transcript.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PowerSettings {
    pub reduce_motion: ReduceMotion,
    /// Frame-rate cap on battery (`battery_fps_cap = 60`). 0 = no cap.
    pub battery_fps_cap: u32,
    /// Test override for the AC state (`Some(true)` = pretend to be on battery).
    pub force_battery: Option<bool>,
}

impl Default for PowerSettings {
    fn default() -> Self {
        let force = std::env::var("HK_UI_FORCE_BATTERY").ok().map(|v| v == "1");
        PowerSettings { reduce_motion: ReduceMotion::Auto, battery_fps_cap: 60, force_battery: force }
    }
}

/// Whether the machine runs on battery, from sysfs. No AC adapter found = mains.
pub fn read_on_battery(root: &std::path::Path) -> bool {
    let Ok(dir) = std::fs::read_dir(root) else { return false };
    let mut saw_ac = false;
    for e in dir.flatten() {
        let name = e.file_name();
        let name = name.to_string_lossy();
        if !(name.starts_with("AC") || name.starts_with("ADP") || name.starts_with("ACAD")) {
            continue;
        }
        if let Ok(s) = std::fs::read_to_string(e.path().join("online")) {
            saw_ac = true;
            if s.trim() == "1" {
                return false;
            }
        }
    }
    saw_ac
}

#[derive(Debug)]
pub(crate) struct Power {
    pub settings: PowerSettings,
    on_battery: bool,
    checked: Option<Instant>,
}

impl Power {
    pub fn new(settings: PowerSettings) -> Self {
        Power { settings, on_battery: false, checked: None }
    }

    /// Refresh the AC state if it is older than 10 s. Call only from frame work.
    pub fn refresh(&mut self, now: Instant) {
        if let Some(f) = self.settings.force_battery {
            self.on_battery = f;
            return;
        }
        if self.checked.is_none_or(|t| now.duration_since(t) > Duration::from_secs(10)) {
            self.on_battery = read_on_battery(std::path::Path::new("/sys/class/power_supply"));
            self.checked = Some(now);
        }
    }

    pub fn on_battery(&self) -> bool {
        self.on_battery
    }

    pub fn reduce_motion(&self) -> bool {
        match self.settings.reduce_motion {
            ReduceMotion::On => true,
            ReduceMotion::Off => false,
            ReduceMotion::Auto => self.on_battery,
        }
    }

    /// The earliest time the next frame may be drawn, after a frame at `last`.
    pub fn next_frame(&self, last: Option<Instant>, now: Instant) -> Option<Instant> {
        let cap = self.settings.battery_fps_cap;
        if !self.on_battery || cap == 0 {
            return None;
        }
        let at = last? + Duration::from_secs_f64(1.0 / cap as f64);
        (at > now).then_some(at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sysfs_reading() {
        let d = std::env::temp_dir().join(format!("hk-ui-ps-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("AC0")).unwrap();
        std::fs::create_dir_all(d.join("BAT0")).unwrap();
        std::fs::write(d.join("AC0/online"), "0\n").unwrap();
        assert!(read_on_battery(&d));
        std::fs::write(d.join("AC0/online"), "1\n").unwrap();
        assert!(!read_on_battery(&d));
        std::fs::remove_dir_all(d.join("AC0")).unwrap();
        assert!(!read_on_battery(&d), "no adapter: assume mains");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn cap_and_motion() {
        let mut p = Power::new(PowerSettings { force_battery: Some(true), ..Default::default() });
        let now = Instant::now();
        p.refresh(now);
        assert!(p.reduce_motion());
        let next = p.next_frame(Some(now), now).unwrap();
        assert!(next.duration_since(now) >= Duration::from_millis(16));
        p.settings.force_battery = Some(false);
        p.refresh(now);
        assert!(p.next_frame(Some(now), now).is_none());
        assert!(!p.reduce_motion());
    }
}
