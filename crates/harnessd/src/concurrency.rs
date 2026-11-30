//! How much runs at once across every competition (`<hk_home>/concurrency.json`): Claude worker
//! slots and Kaggle CPU / GPU sessions (docs/app-visual.md "Configuration guard rails").
//!
//! Read once per process (the slot semaphore and the session governor are process-wide), so a
//! change applies at the next service start. The floors are code, not advice: 2 Claude slots and
//! 2 Kaggle CPU sessions, so two competitions can always both make progress; a file below a floor
//! (hand-edited) is raised to it when read. The ceilings are Kaggle's (5 CPU, 2 GPU sessions) and
//! the laptop's (4 Claude workers).

use crate::paths;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const CLAUDE: (u32, u32) = (2, 4);
pub const KAGGLE_CPU: (u32, u32) = (2, 5);
pub const KAGGLE_GPU: (u32, u32) = (1, 2);

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Concurrency {
    #[serde(default = "d_claude")]
    pub claude_slots: u32,
    #[serde(default = "d_cpu")]
    pub kaggle_cpu_sessions: u32,
    #[serde(default = "d_gpu")]
    pub kaggle_gpu_sessions: u32,
}

fn d_claude() -> u32 {
    3
}
fn d_cpu() -> u32 {
    5
}
fn d_gpu() -> u32 {
    2
}

impl Default for Concurrency {
    fn default() -> Self {
        Concurrency { claude_slots: d_claude(), kaggle_cpu_sessions: d_cpu(), kaggle_gpu_sessions: d_gpu() }
    }
}

impl Concurrency {
    /// Every value inside its range (a hand-edited file is pulled back in, never trusted).
    pub fn clamped(self) -> Concurrency {
        Concurrency {
            claude_slots: self.claude_slots.clamp(CLAUDE.0, CLAUDE.1),
            kaggle_cpu_sessions: self.kaggle_cpu_sessions.clamp(KAGGLE_CPU.0, KAGGLE_CPU.1),
            kaggle_gpu_sessions: self.kaggle_gpu_sessions.clamp(KAGGLE_GPU.0, KAGGLE_GPU.1),
        }
    }

    /// Refuse a value outside its range (the API), with the range in words.
    pub fn validate(&self) -> Result<(), String> {
        for (name, v, (lo, hi)) in [("Claude slots", self.claude_slots, CLAUDE), ("Kaggle CPU sessions", self.kaggle_cpu_sessions, KAGGLE_CPU), ("Kaggle GPU sessions", self.kaggle_gpu_sessions, KAGGLE_GPU)] {
            if v < lo || v > hi {
                return Err(format!("{name}: {lo}–{hi}, not {v}"));
            }
        }
        Ok(())
    }
}

pub fn path_in(home: &Path) -> PathBuf {
    home.join("concurrency.json")
}

pub fn load_in(home: &Path) -> Concurrency {
    let p = path_in(home);
    if !p.exists() {
        return Concurrency::default();
    }
    match crate::store::load_json::<Concurrency>(&p) {
        Ok(c) => c.clamped(),
        Err(e) => {
            eprintln!("concurrency.json: {e:#}; using the defaults");
            Concurrency::default()
        }
    }
}

/// What this process uses (read once, at first use).
pub fn current() -> Concurrency {
    static C: std::sync::OnceLock<Concurrency> = std::sync::OnceLock::new();
    *C.get_or_init(|| load_in(&paths::hk_home()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floors_and_ceilings_hold() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(load_in(d.path()), Concurrency::default());
        std::fs::write(path_in(d.path()), r#"{"claude_slots": 1, "kaggle_cpu_sessions": 0, "kaggle_gpu_sessions": 9}"#).unwrap();
        assert_eq!(load_in(d.path()), Concurrency { claude_slots: 2, kaggle_cpu_sessions: 2, kaggle_gpu_sessions: 2 }, "a hand-edited file is pulled back to the floors");
        assert!(Concurrency { claude_slots: 1, ..Default::default() }.validate().unwrap_err().contains("2–4"));
        assert!(Concurrency { kaggle_cpu_sessions: 1, ..Default::default() }.validate().unwrap_err().contains("2–5"));
        assert!(Concurrency { kaggle_cpu_sessions: 6, ..Default::default() }.validate().is_err());
        assert!(Concurrency { kaggle_gpu_sessions: 0, ..Default::default() }.validate().is_err());
        assert!(Concurrency::default().validate().is_ok());
    }
}
