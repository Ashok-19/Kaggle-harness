//! `notify.settings.get|set`: desktop notification level and sound, kept by the service in
//! `<hk_home>/app/notify.json`; quiet hours are Slack's (`slack.json`), shared. `ops::notify_level`
//! asks `desktop_plan` before it pops anything. Slack keeps its own levels.

use super::{check_rev, config, Api, ApiErr, Mode, R};
use crate::slackfmt::Level;
use hk_proto::{self as p, kinds, topics, DesktopNotify, NotifySound};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

#[derive(Clone, Copy, Default, serde::Serialize, serde::Deserialize)]
struct File {
    #[serde(default)]
    desktop: DesktopNotify,
    #[serde(default)]
    sound: NotifySound,
    /// G47: hold non-urgent Slack posts while the app is in use (default on).
    #[serde(default = "yes")]
    away_only: bool,
}

fn yes() -> bool {
    true
}

/// What the notification path reads (no file reads there). Defaults until the service loads it.
static ACTIVE: RwLock<(DesktopNotify, NotifySound)> = RwLock::new((DesktopNotify::PingsPosts, NotifySound::Soft));

fn path(home: &Path) -> PathBuf {
    home.join("app").join("notify.json")
}

/// Read the stored settings into the notification path (service start).
pub fn load_active(home: &Path) {
    let f: File = crate::store::load_json(&path(home)).unwrap_or(File { away_only: true, ..Default::default() });
    *ACTIVE.write().unwrap_or_else(|e| e.into_inner()) = (f.desktop, f.sound);
    crate::presence::set_away_only(f.away_only);
}

/// Pure: does a desktop popup at `level` pass the level setting and quiet hours? Pings always
/// pass quiet hours; threads (the daily digest thread) never pop.
pub fn allows(level: Level, desktop: DesktopNotify, quiet_now: bool) -> bool {
    match (desktop, level) {
        (DesktopNotify::Off, _) | (_, Level::Thread) => false,
        (_, Level::Ping) => true,
        (DesktopNotify::Pings, Level::Post) => false,
        (DesktopNotify::PingsPosts, Level::Post) => !quiet_now,
    }
}

/// `Some(sound)` when a desktop notification should pop now, `None` to skip it.
pub fn desktop_plan(level: Level, title: &str) -> Option<NotifySound> {
    if super::desktop_suppressed(title) {
        return None;
    }
    let (desktop, sound) = *ACTIVE.read().unwrap_or_else(|e| e.into_inner());
    // Quiet hours are only read when they can matter.
    let quiet = matches!((desktop, level), (DesktopNotify::PingsPosts, Level::Post)) && crate::notify::quiet_now();
    allows(level, desktop, quiet).then_some(sound)
}

fn view(desktop: DesktopNotify, sound: NotifySound, quiet: Option<String>, away_only: bool) -> p::NotifySettings {
    let rev = super::rev_value(&(desktop, sound, &quiet, away_only));
    p::NotifySettings { desktop, sound, quiet, rev, away_only }
}

pub fn get(api: &Api) -> R<p::NotifySettings> {
    if api.mode == Mode::Mock {
        let (d, s, q) = api.notify_mock.lock().unwrap().clone();
        return Ok(view(d, s, q, true));
    }
    let f: File = crate::store::load_json(&path(&api.home)).unwrap_or(File { away_only: true, ..Default::default() });
    let quiet = config::slack_raw(&api.home).quiet.map(|q| format!("{}-{}", q.start, q.end));
    Ok(view(f.desktop, f.sound, quiet, f.away_only))
}

pub async fn set(api: &std::sync::Arc<Api>, pp: p::NotifySettingsSetParams) -> R<p::NotifySettings> {
    let _l = api.cfg_lock.lock().await;
    let cur = get(api)?;
    check_rev(&pp.m, &cur.rev)?;
    let desktop = pp.desktop.unwrap_or(cur.desktop);
    let sound = pp.sound.unwrap_or(cur.sound);
    let away_only = pp.away_only.unwrap_or(cur.away_only);
    let quiet_parsed = pp.quiet.as_deref().map(config::parse_quiet).transpose()?;
    let quiet = match &quiet_parsed {
        Some(q) => q.as_ref().map(|q| format!("{}-{}", q.start, q.end)),
        None => cur.quiet.clone(),
    };
    if api.mode == Mode::Mock {
        *api.notify_mock.lock().unwrap() = (desktop, sound, quiet.clone());
    } else {
        if let Some(q) = quiet_parsed {
            let mut c = config::slack_raw(&api.home);
            c.quiet = q;
            crate::notify::save_cfg_in(&api.home, &c).map_err(ApiErr::from)?;
        }
        crate::paths::ensure_dir(&api.home.join("app")).map_err(ApiErr::from)?;
        crate::store::save_json(&path(&api.home), &File { desktop, sound, away_only }).map_err(ApiErr::from)?;
        *ACTIVE.write().unwrap_or_else(|e| e.into_inner()) = (desktop, sound);
        crate::presence::set_away_only(away_only);
    }
    api.publish(topics::SECRETS, kinds::SECRETS_CHANGED, None, json!({"name": "notify_settings"}));
    Ok(view(desktop, sound, quiet, away_only))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_and_quiet_hours() {
        use DesktopNotify::*;
        for quiet in [false, true] {
            assert!(allows(Level::Ping, Pings, quiet) && allows(Level::Ping, PingsPosts, quiet));
            assert!(!allows(Level::Ping, Off, quiet) && !allows(Level::Post, Off, quiet));
            assert!(!allows(Level::Post, Pings, quiet) && !allows(Level::Thread, PingsPosts, quiet));
        }
        assert!(allows(Level::Post, PingsPosts, false));
        assert!(!allows(Level::Post, PingsPosts, true));
    }
}
