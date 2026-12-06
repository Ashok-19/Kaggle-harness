//! Claude usage pacing.
//!
//! The harness shares the user's Claude subscription with the user. Instead of burning through
//! the window and then sleeping, it follows a pacing curve for the seven-day window: at the start
//! it may use only a small floor, rising linearly to `seven_day_share` at the reset. If current
//! utilization is above the curve it waits until the curve catches up (or the window resets).
//! The five-hour window is simply used up to a cap, then the harness waits for its reset.
//!
//! Everything that decides is pure (`decide_at`); only config load/save touch the disk. The raw
//! numbers come from the CLI's `rate_limit_event` (`parse_windows`).

use crate::limits;
use crate::paths;
use crate::store;
use anyhow::{bail, Result};
use chrono::{DateTime, Datelike, Local, NaiveTime, TimeZone, Timelike, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;

pub const SEVEN_DAY_SECS: i64 = 7 * 24 * 3600;

/// One usage window as reported by Claude: a fraction of the allowance used, and the reset time.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
pub struct Win {
    /// 0.0 ..= 1.0 (can exceed 1.0 when over the limit).
    pub utilization: f64,
    /// Unix seconds. None when unknown (then only the absolute rules apply).
    pub resets_at: Option<i64>,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Windows {
    #[serde(default)]
    pub five_hour: Option<Win>,
    #[serde(default)]
    pub seven_day: Option<Win>,
}

fn win_from(v: &Value) -> Option<Win> {
    let u = v.get("utilization")?.as_f64()?;
    let r = v.get("resetsAt").or_else(|| v.get("resets_at")).and_then(|x| x.as_i64());
    Some(Win { utilization: u, resets_at: r })
}

/// Parse a raw `rate_limit_event` (or just its `rate_limit_info`):
/// `rate_limit_info.unifiedWindows.{five_hour,seven_day}.{utilization,resetsAt}`.
pub fn parse_windows(event: &Value) -> Option<Windows> {
    let info = event.get("rate_limit_info").unwrap_or(event);
    let mut w = Windows::default();
    if let Some(u) = info.get("unifiedWindows") {
        w.five_hour = u.get("five_hour").and_then(win_from);
        w.seven_day = u.get("seven_day").and_then(win_from);
    }
    if w.five_hour.is_none() && w.seven_day.is_none() {
        // Older shape: one window named by rateLimitType at the top level.
        let win = win_from(info)?;
        match info.get("rateLimitType").and_then(|t| t.as_str()) {
            Some("five_hour") => w.five_hour = Some(win),
            Some("seven_day") => w.seven_day = Some(win),
            _ => return None,
        }
    }
    Some(w)
}

pub fn parse_windows_str(line: &str) -> Option<Windows> {
    parse_windows(&serde_json::from_str::<Value>(line).ok()?)
}

impl Windows {
    /// Best effort from the legacy `RateLimit` stored in state (five-hour reset only).
    pub fn from_rate_limit(rl: &crate::model::RateLimit) -> Windows {
        Windows {
            five_hour: rl.five_hour.map(|u| Win { utilization: u, resets_at: rl.resets_at }),
            seven_day: rl.seven_day.map(|u| Win { utilization: u, resets_at: rl.seven_day_resets_at }),
        }
    }
}

// ---------- config ----------

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UsageWindow {
    pub name: String,
    /// Days this window applies to (mon..sun). Empty = every day.
    #[serde(default)]
    pub days: Vec<String>,
    /// Local time "HH:MM"; may cross midnight.
    pub start: String,
    pub end: String,
    /// Override of `seven_day_share` while this window is active.
    #[serde(default)]
    pub seven_day_share: Option<f64>,
    /// Override of `five_hour_cap` while this window is active.
    #[serde(default)]
    pub five_hour_cap: Option<f64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UsageCfg {
    /// At most this share of the seven-day window is for the harness; the rest is the user's.
    #[serde(default = "d_share")]
    pub seven_day_share: f64,
    /// The harness stops when the five-hour window reaches this utilization.
    #[serde(default = "d_cap")]
    pub five_hour_cap: f64,
    /// Utilization always allowed at the start of the seven-day window, so a run can begin.
    #[serde(default = "d_floor")]
    pub floor: f64,
    /// First matching window wins; else the numbers above.
    #[serde(default)]
    pub windows: Vec<UsageWindow>,
}

fn d_share() -> f64 {
    0.65
}
fn d_cap() -> f64 {
    0.80
}
fn d_floor() -> f64 {
    0.03
}

impl Default for UsageCfg {
    fn default() -> Self {
        UsageCfg { seven_day_share: d_share(), five_hour_cap: d_cap(), floor: d_floor(), windows: vec![] }
    }
}

pub fn cfg_path() -> PathBuf {
    paths::hk_home().join("usage.json")
}

/// Load the config, writing the default on first use.
pub fn load_cfg() -> Result<UsageCfg> {
    let p = cfg_path();
    if !p.exists() {
        paths::ensure_dir(&paths::hk_home())?;
        let c = UsageCfg::default();
        store::save_json(&p, &c)?;
        return Ok(c);
    }
    let c: UsageCfg = store::load_json(&p)?;
    validate(&c)?;
    Ok(c)
}

/// The config if there is one, else the defaults (never writes).
pub fn load_cfg_or_default() -> UsageCfg {
    store::load_json(&cfg_path()).ok().filter(|c| validate(c).is_ok()).unwrap_or_default()
}

pub fn save_cfg(c: &UsageCfg) -> Result<()> {
    validate(c)?;
    store::save_json(&cfg_path(), c)
}

pub fn validate(c: &UsageCfg) -> Result<()> {
    let frac = |x: f64, what: &str| -> Result<()> {
        if !(x > 0.0 && x <= 1.0) {
            bail!("{what} must be in (0, 1], got {x}");
        }
        Ok(())
    };
    frac(c.seven_day_share, "seven_day_share")?;
    frac(c.five_hour_cap, "five_hour_cap")?;
    if !(0.0..1.0).contains(&c.floor) {
        bail!("floor must be in [0, 1)");
    }
    for w in &c.windows {
        limits::parse_hm(&w.start)?;
        limits::parse_hm(&w.end)?;
        limits::parse_days(&w.days.join(","))?;
        if let Some(x) = w.seven_day_share {
            frac(x, &format!("window {}: seven_day_share", w.name))?;
        }
        if let Some(x) = w.five_hour_cap {
            frac(x, &format!("window {}: five_hour_cap", w.name))?;
        }
    }
    Ok(())
}

/// The numbers in force at a local weekday (0 = Monday) and time: (profile name, share, cap).
pub fn effective_at(c: &UsageCfg, wd: u32, t: NaiveTime) -> (String, f64, f64) {
    for w in &c.windows {
        let lw = limits::Window {
            name: w.name.clone(),
            days: w.days.clone(),
            start: w.start.clone(),
            end: w.end.clone(),
            limits: limits::Limits::default(),
        };
        if limits::window_covers(&lw, wd, t) {
            return (
                w.name.clone(),
                w.seven_day_share.unwrap_or(c.seven_day_share),
                w.five_hour_cap.unwrap_or(c.five_hour_cap),
            );
        }
    }
    ("default".into(), c.seven_day_share, c.five_hour_cap)
}

pub fn effective_local(c: &UsageCfg, now: DateTime<Utc>) -> (String, f64, f64) {
    let l = now.with_timezone(&Local);
    let t = NaiveTime::from_hms_opt(l.hour(), l.minute(), 0).unwrap_or_default();
    effective_at(c, l.weekday().num_days_from_monday(), t)
}

// ---------- pacing ----------

#[derive(Clone, Debug, PartialEq)]
pub enum Decision {
    Go,
    Wait { seconds: u64, why: String },
}

/// Utilization the harness may have reached at `now` on the seven-day curve: `floor` at the
/// start of the window, `share` at the reset, linear in between.
pub fn allowed(share: f64, floor: f64, start: i64, reset: i64, now: i64) -> f64 {
    let floor = floor.min(share);
    let len = (reset - start).max(1) as f64;
    let f = ((now - start) as f64 / len).clamp(0.0, 1.0);
    floor + (share - floor) * f
}

/// Seconds from `now` until the curve reaches `util`; None if it never does before the reset.
fn seconds_until_allowed(util: f64, share: f64, floor: f64, start: i64, reset: i64, now: i64) -> i64 {
    let floor = floor.min(share);
    let span = share - floor;
    if span <= 0.0 || util >= share {
        return reset - now;
    }
    let f = ((util - floor) / span).clamp(0.0, 1.0);
    let t = start as f64 + f * (reset - start) as f64;
    ((t - now as f64).ceil() as i64).min(reset - now)
}

const MIN_WAIT: i64 = 30;

/// Pure pacing decision with explicit numbers.
pub fn decide_at(w: &Windows, now: DateTime<Utc>, share: f64, cap: f64, floor: f64) -> Decision {
    let now_s = now.timestamp();
    let mut worst: Option<(i64, String)> = None;
    let mut consider = |secs: i64, why: String| {
        let secs = secs.max(MIN_WAIT);
        if worst.as_ref().map_or(true, |(s, _)| secs > *s) {
            worst = Some((secs, why));
        }
    };

    if let Some(f) = &w.five_hour {
        // A reset in the past means the reading is stale; trust only live windows.
        let live = f.resets_at.map_or(true, |r| r > now_s);
        if live && f.utilization >= cap {
            let secs = f.resets_at.map_or(1800, |r| r - now_s);
            consider(secs, format!("five-hour usage {:.0}% >= cap {:.0}%", f.utilization * 100.0, cap * 100.0));
        }
    }
    if let Some(s) = &w.seven_day {
        match s.resets_at {
            Some(reset) if reset > now_s => {
                let start = reset - SEVEN_DAY_SECS;
                let a = allowed(share, floor, start, reset, now_s);
                if s.utilization > a + 1e-6 {
                    let secs = seconds_until_allowed(s.utilization, share, floor, start, reset, now_s);
                    consider(
                        secs,
                        format!(
                            "seven-day usage {:.0}% is above the pacing curve ({:.0}% allowed now, {:.0}% share)",
                            s.utilization * 100.0,
                            a * 100.0,
                            share * 100.0
                        ),
                    );
                }
            }
            Some(_) => {} // stale
            None => {
                if s.utilization >= share {
                    consider(3600, format!("seven-day usage {:.0}% >= share {:.0}%", s.utilization * 100.0, share * 100.0));
                }
            }
        }
    }
    match worst {
        Some((seconds, why)) => Decision::Wait { seconds: seconds as u64, why },
        None => Decision::Go,
    }
}

/// Pacing decision using the config's time-of-day profile for `now` (local time).
/// The caller should re-evaluate periodically (for example sleep at most 30 min) so a changed
/// config or fresh reading takes effect.
pub fn decide(w: &Windows, now: DateTime<Utc>, cfg: &UsageCfg) -> Decision {
    let (_, share, cap) = effective_local(cfg, now);
    decide_at(w, now, share, cap, cfg.floor)
}

/// One-line description for status output.
pub fn describe(w: &Windows, cfg: &UsageCfg, now: DateTime<Utc>) -> String {
    let (name, share, cap) = effective_local(cfg, now);
    let f = |x: &Option<Win>| x.map(|w| format!("{:.0}%", w.utilization * 100.0)).unwrap_or_else(|| "?".into());
    let allowed_now = w
        .seven_day
        .and_then(|s| s.resets_at)
        .map(|r| format!(", curve allows {:.0}%", allowed(share, cfg.floor, r - SEVEN_DAY_SECS, r, now.timestamp()) * 100.0))
        .unwrap_or_default();
    format!(
        "usage [{name}]: 5h {} (cap {:.0}%), 7d {} (share {:.0}%{allowed_now})",
        f(&w.five_hour),
        cap * 100.0,
        f(&w.seven_day),
        share * 100.0
    )
}

/// Seven-day utilization and what the pacing curve allows right now (for Slack).
pub fn pace(rl: &crate::model::RateLimit, cfg: &UsageCfg, now: DateTime<Utc>) -> (Option<f64>, Option<f64>, f64) {
    let (_, share, _) = effective_local(cfg, now);
    let allowed_now = rl.seven_day_resets_at.map(|r| allowed(share, cfg.floor, r - SEVEN_DAY_SECS, r, now.timestamp()));
    (rl.seven_day, allowed_now, share)
}

/// Change the default seven-day share (`/hk usage share X`). Returns the share before.
pub fn set_share(x: f64) -> Result<f64> {
    let mut c = load_cfg()?;
    let before = c.seven_day_share;
    c.seven_day_share = x;
    save_cfg(&c)?;
    Ok(before)
}

#[allow(dead_code)]
fn ts(s: i64) -> DateTime<Utc> {
    Utc.timestamp_opt(s, 0).unwrap()
}


// ---------- account-wide reading (G22, G24) ----------

/// The newest rate-limit reading of any Claude call the harness made (workers, lanes, kickoff,
/// research): the allowance is per account, so pacing reads this, not a workspace's own reading.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Reading {
    pub ts: DateTime<Utc>,
    pub rate: crate::model::RateLimit,
    #[serde(default)]
    pub source: String,
}

pub fn reading_path() -> PathBuf {
    paths::hk_home().join("usage_reading.json")
}

/// Store a reading; the newest `ts` wins (several workers report concurrently).
pub fn save_reading(rl: &crate::model::RateLimit, source: &str) -> Result<()> {
    save_reading_at(rl, source, Utc::now())
}

pub fn save_reading_at(rl: &crate::model::RateLimit, source: &str, ts: DateTime<Utc>) -> Result<()> {
    save_reading_in(&paths::hk_home(), rl, source, ts)
}

pub fn save_reading_in(home: &std::path::Path, rl: &crate::model::RateLimit, source: &str, ts: DateTime<Utc>) -> Result<()> {
    let p = home.join("usage_reading.json");
    paths::ensure_dir(home)?;
    let _l = store::lock_exclusive(&p)?;
    if let Some(old) = load_reading_in(home) {
        if old.ts > ts {
            return Ok(());
        }
    }
    store::save_json(&p, &Reading { ts, rate: rl.clone(), source: source.into() })
}

pub fn load_reading() -> Option<Reading> {
    store::load_json(&reading_path()).ok()
}

pub fn load_reading_in(home: &std::path::Path) -> Option<Reading> {
    store::load_json(&home.join("usage_reading.json")).ok()
}

/// Did a reading say the usage limit is reached (requests rejected)?
pub fn limit_reached(rl: &crate::model::RateLimit) -> bool {
    rl.status == "rejected"
}

/// The CLI's own words when the plan limit stops a call (result text or stderr).
pub fn limit_text(text: &str) -> bool {
    let t = text.to_lowercase();
    ["usage limit reached", "claude ai usage limit", "5-hour limit reached", "weekly limit reached", "limit will reset", "you've hit your limit", "you have hit your limit", "rate_limit_error"]
        .iter()
        .any(|m| t.contains(m))
}

/// The governor in one place (G22/G24/G07): Some((seconds, why)) when no new Claude call may
/// start. Reads the account-wide reading (or `fallback`, a workspace's older one), the overage
/// stop and the usage config. Capped at 30 min so callers re-check.
pub fn governor_wait(fallback: Option<&crate::model::RateLimit>, now: DateTime<Utc>) -> Option<(u64, String)> {
    governor_wait_in(&paths::hk_home(), fallback, now)
}

pub fn governor_wait_in(home: &std::path::Path, fallback: Option<&crate::model::RateLimit>, now: DateTime<Utc>) -> Option<(u64, String)> {
    if let Some((left, why)) = auth_stopped_in(home, now) {
        return Some((left, why));
    }
    if let Some(o) = overage_stopped_in(home) {
        return Some((1800, format!("dispatch stopped: extra usage (overage) was in use at {} — press 'Clear overage stop' in the app (Compute › Claude usage) once billing is off", o.get("ts").and_then(|t| t.as_str()).unwrap_or("?"))));
    }
    let rl = load_reading_in(home).map(|r| r.rate).or_else(|| fallback.cloned())?;
    if limit_reached(&rl) {
        let now_s = now.timestamp();
        let reset = [rl.resets_at, rl.seven_day_resets_at].into_iter().flatten().filter(|r| *r > now_s).min();
        if let Some(r) = reset {
            return Some(((r - now_s).clamp(MIN_WAIT, 1800) as u64, "the Claude usage limit is reached; waiting for the reset".into()));
        }
    }
    let cfg: UsageCfg = store::load_json(&home.join("usage.json")).ok().filter(|c| validate(c).is_ok()).unwrap_or_default();
    match decide(&Windows::from_rate_limit(&rl), now, &cfg) {
        Decision::Go => None,
        Decision::Wait { seconds, why } => Some((seconds.min(1800), why)),
    }
}

/// `governor_wait` now, account-wide only.
pub fn claude_wait() -> Option<(u64, String)> {
    governor_wait(None, Utc::now())
}

// ---------- overage: zero extra spend is a code rule (G07) ----------

/// Does this `rate_limit_event` say extra usage (overage) is being billed? `isUsingOverage`, or a
/// rejected plan window with the overage status letting the call through.
pub fn overage_billing(ev: &Value) -> bool {
    let info = ev.get("rate_limit_info").unwrap_or(ev);
    if info.get("isUsingOverage").and_then(|v| v.as_bool()).unwrap_or(false) {
        return true;
    }
    let status = info.get("status").and_then(|v| v.as_str()).unwrap_or("");
    let over = info.get("overageStatus").and_then(|v| v.as_str()).unwrap_or("");
    status == "rejected" && matches!(over, "allowed" | "allowed_warning")
}

pub fn overage_stopped() -> Option<Value> {
    overage_stopped_in(&paths::hk_home())
}

pub fn overage_stopped_in(home: &std::path::Path) -> Option<Value> {
    store::load_json(&home.join("overage_stop.json")).ok()
}

/// Stop all dispatch: written once, kept until the user clears it. Returns true when it is new.
pub fn overage_stop(source: &str, ev: &Value) -> bool {
    let new = overage_stop_in(&paths::hk_home(), source, ev);
    if new {
        notify_overage(source);
    }
    new
}

/// Record the stop in `home` (overage_stop.json and usage_events.jsonl). True when new.
pub fn overage_stop_in(home: &std::path::Path, source: &str, ev: &Value) -> bool {
    if overage_stopped_in(home).is_some() {
        return false;
    }
    let info = ev.get("rate_limit_info").cloned().unwrap_or_else(|| ev.clone());
    let rec = serde_json::json!({"ts": Utc::now(), "source": source, "rate_limit_info": info});
    let _ = paths::ensure_dir(home);
    let _ = store::save_json(&home.join("overage_stop.json"), &rec);
    let _ = store::append_jsonl(&home.join("usage_events.jsonl"), &serde_json::json!({"ts": Utc::now(), "kind": "overage_stop", "data": rec}));
    true
}

fn notify_overage(source: &str) {
    crate::ops::notify_level(
        crate::slackfmt::Level::Ping,
        "hk: STOPPED — extra usage (overage) is being billed",
        &format!("A Claude call ({source}) ran on extra usage. Every dispatch is stopped and the worker was killed. Turn extra usage off in your Claude account, then press 'Clear overage stop' in the app (Compute › Claude usage)."),
    );
}

pub fn clear_overage_stop() -> Result<bool> {
    let p = paths::hk_home().join("overage_stop.json");
    if !p.exists() {
        return Ok(false);
    }
    std::fs::remove_file(&p)?;
    store::append_jsonl(&paths::hk_home().join("usage_events.jsonl"), &serde_json::json!({"ts": Utc::now(), "kind": "overage_cleared", "data": {}}))?;
    Ok(true)
}

// ---------- live reading from the CLI (`get_usage`) ----------

/// Parse `claude`'s `get_usage` control response (Claude Code's SDK protocol) into a reading.
/// Percentages become fractions; ISO reset times become unix seconds. Extra-usage fields are
/// ignored (a misread one must never trip the overage stop). Pure.
pub fn parse_get_usage(resp: &Value) -> Result<crate::model::RateLimit> {
    if resp["rate_limits_available"] == false {
        bail!("this account reports no rate limits");
    }
    let rl = &resp["rate_limits"];
    if !rl.is_object() {
        bail!("no rate_limits in the reply");
    }
    let win = |k: &str| -> Result<(f64, Option<i64>, bool)> {
        let w = &rl[k];
        // A window with no use since its reset comes back as null: 0 % used, no reset yet.
        if w.is_null() {
            return Ok((0.0, None, false));
        }
        let u = w["utilization_precise"].as_f64().or_else(|| w["utilization"].as_f64()).ok_or_else(|| anyhow::anyhow!("no {k} utilization in the reply"))?;
        let reset = w["resets_at"].as_str().and_then(|t| DateTime::parse_from_rfc3339(t).ok()).map(|t| t.timestamp());
        let locked = !w["locked_reason"].is_null() || u >= 100.0;
        Ok((u / 100.0, reset, locked))
    };
    let (f, fr, fl) = win("five_hour")?;
    let (s, sr, sl) = win("seven_day")?;
    Ok(crate::model::RateLimit { status: if fl || sl { "rejected".into() } else { "allowed".into() }, five_hour: Some(f), seven_day: Some(s), resets_at: fr, seven_day_resets_at: sr })
}

/// Ask the installed `claude` for the account's live usage: an SDK `get_usage` control request
/// (no model call, no tools, no session saved). Fails fast on an error reply or an early exit.
pub async fn fetch_live() -> Result<crate::model::RateLimit> {
    use std::process::Stdio;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    // An empty working dir of its own (no project files, no CLAUDE.md).
    let cwd = paths::runtime_dir().join("usage-probe");
    paths::ensure_dir(&cwd)?;
    // No model call is made; the cheapest role's model only keeps the CLI's startup light.
    let model = crate::roles::resolve("digester", None).cfg.model;
    let mut child = tokio::process::Command::new("claude")
        .args(["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose", "--tools", "", "--model", &model, "--no-session-persistence", "--strict-mcp-config", "--setting-sources", ""])
        .current_dir(&cwd)
        .env_clear()
        .envs(crate::engine::worker_env())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| anyhow::anyhow!("could not start claude: {e}"))?;
    let mut stdin = child.stdin.take().ok_or_else(|| anyhow::anyhow!("no stdin"))?;
    stdin.write_all(b"{\"type\":\"control_request\",\"request_id\":\"hk-usage\",\"request\":{\"subtype\":\"get_usage\"}}\n").await?;
    stdin.flush().await?;
    let mut lines = tokio::io::BufReader::new(child.stdout.take().ok_or_else(|| anyhow::anyhow!("no stdout"))?).lines();
    let read = async {
        while let Some(l) = lines.next_line().await? {
            let Ok(v) = serde_json::from_str::<Value>(&l) else { continue };
            if v["type"] != "control_response" || v["response"]["request_id"] != "hk-usage" {
                continue;
            }
            let r = &v["response"];
            if r["subtype"] != "success" {
                bail!("claude refused get_usage: {}", r["error"].as_str().unwrap_or("unknown error"));
            }
            return parse_get_usage(&r["response"]);
        }
        bail!("claude exited before answering get_usage")
    };
    let out = tokio::time::timeout(std::time::Duration::from_secs(30), read).await;
    drop(stdin);
    let _ = child.start_kill();
    match out {
        Ok(r) => r,
        Err(_) => bail!("claude did not answer get_usage within 30 s"),
    }
}

type Sub = Box<dyn Fn() + Send + Sync>;

fn subs() -> &'static std::sync::Mutex<Vec<Sub>> {
    static S: std::sync::OnceLock<std::sync::Mutex<Vec<Sub>>> = std::sync::OnceLock::new();
    S.get_or_init(Default::default)
}

/// Called after each live reading is saved (the app's bus publishes `usage.changed`).
pub fn subscribe(f: Sub) {
    subs().lock().unwrap_or_else(|e| e.into_inner()).push(f);
}

/// One shared refresher: a single probe in flight, at least `MIN_GAP_S` between probes, and
/// "unsupported" remembered for the service's life (a `claude` without `get_usage`).
pub struct Refresher {
    inflight: tokio::sync::Mutex<()>,
    last_try: std::sync::Mutex<Option<std::time::Instant>>,
    unsupported: std::sync::Mutex<Option<String>>,
    watched: std::sync::Mutex<Option<std::time::Instant>>,
    last_error: std::sync::Mutex<Option<String>>,
}

pub const MIN_GAP_S: u64 = 60;

pub fn refresher() -> &'static Refresher {
    static R: std::sync::OnceLock<Refresher> = std::sync::OnceLock::new();
    R.get_or_init(|| Refresher { inflight: Default::default(), last_try: Default::default(), unsupported: Default::default(), watched: Default::default(), last_error: Default::default() })
}

impl Refresher {
    /// The app is showing usage (it calls `usage.get`): keep the reading fresh while it does.
    pub fn mark_watched(&self) {
        *self.watched.lock().unwrap() = Some(std::time::Instant::now());
    }

    pub fn watched_recently(&self) -> bool {
        self.watched.lock().unwrap().is_some_and(|t| t.elapsed().as_secs() < 180)
    }

    pub fn last_error(&self) -> Option<String> {
        self.last_error.lock().unwrap().clone()
    }

    /// Probe now unless one ran in the last `MIN_GAP_S` s (then the current reading stands).
    /// A failure never stops work (no auth or overage stop); it is kept as `last_error`.
    pub async fn refresh(&self) -> Result<()> {
        if let Some(u) = self.unsupported.lock().unwrap().clone() {
            bail!("{u}");
        }
        let _g = self.inflight.lock().await;
        if self.last_try.lock().unwrap().is_some_and(|t| t.elapsed().as_secs() < MIN_GAP_S) {
            return match self.last_error() {
                Some(e) => Err(anyhow::anyhow!("{e}")),
                None => Ok(()),
            };
        }
        *self.last_try.lock().unwrap() = Some(std::time::Instant::now());
        match fetch_live().await {
            Ok(rl) => {
                *self.last_error.lock().unwrap() = None;
                save_reading(&rl, "get_usage")?;
                for f in subs().lock().unwrap_or_else(|e| e.into_inner()).iter() {
                    f();
                }
                Ok(())
            }
            Err(e) => {
                let msg = format!("{e:#}");
                if msg.contains("Unsupported control request") {
                    *self.unsupported.lock().unwrap() = Some(format!("this claude version has no get_usage: {msg}"));
                }
                *self.last_error.lock().unwrap() = Some(msg.clone());
                bail!("{msg}")
            }
        }
    }
}

/// Seconds since the stored reading was taken (None: no reading).
pub fn reading_age_s(now: DateTime<Utc>) -> Option<i64> {
    load_reading().map(|r| (now - r.ts).num_seconds())
}

/// Is a reading stale: a window it describes has already reset? Pure.
pub fn reading_stale(rl: &crate::model::RateLimit, now: DateTime<Utc>) -> bool {
    let n = now.timestamp();
    [rl.resets_at, rl.seven_day_resets_at].into_iter().flatten().any(|r| r <= n)
}

/// Should the background loop probe now? While the app watches: every 2 min; while the
/// governor holds work: every 10 min; otherwise every 30 min; at once when a window reset. Pure.
pub fn refresh_due(age_s: Option<i64>, stale: bool, watched: bool, holding: bool) -> bool {
    let Some(age) = age_s else { return true };
    stale || (watched && age >= 120) || (holding && age >= 600) || age >= 1800
}

/// The service's refresh loop (every 60 s it checks [`refresh_due`]). `wake` runs when a new
/// reading lifts or sets a pacing hold, so loops re-check at once.
pub async fn refresh_loop(wake: impl Fn() + Send + 'static) {
    // Tests never start the real `claude`.
    if cfg!(test) {
        return std::future::pending().await;
    }
    loop {
        let now = Utc::now();
        let stale = load_reading().map(|r| reading_stale(&r.rate, now)).unwrap_or(true);
        let holding = governor_wait(None, now).is_some();
        if refresh_due(reading_age_s(now), stale, refresher().watched_recently(), holding) {
            if refresher().refresh().await.is_ok() && holding != governor_wait(None, Utc::now()).is_some() {
                wake();
            }
        }
        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn get_usage_reply_parses() {
        let r = serde_json::json!({"rate_limits_available": true, "rate_limits": {
            "five_hour": {"utilization_precise": 74.5, "resets_at": "2026-12-06T15:00:00Z", "locked_reason": null},
            "seven_day": {"utilization_precise": 62.0, "resets_at": "2026-12-10T09:00:00+00:00", "locked_reason": null}}});
        let rl = parse_get_usage(&r).unwrap();
        assert_eq!(rl.status, "allowed");
        assert!((rl.five_hour.unwrap() - 0.745).abs() < 1e-9 && (rl.seven_day.unwrap() - 0.62).abs() < 1e-9);
        assert_eq!(rl.resets_at, Some(DateTime::parse_from_rfc3339("2026-12-06T15:00:00Z").unwrap().timestamp()));
        // A locked window or a full one reads as rejected; no limits at all is an error.
        let mut l = r.clone();
        l["rate_limits"]["five_hour"]["locked_reason"] = "limit".into();
        assert_eq!(parse_get_usage(&l).unwrap().status, "rejected");
        let mut full = r.clone();
        full["rate_limits"]["seven_day"]["utilization_precise"] = 100.0.into();
        assert_eq!(parse_get_usage(&full).unwrap().status, "rejected");
        assert!(parse_get_usage(&serde_json::json!({"rate_limits_available": false})).is_err());
        assert!(parse_get_usage(&serde_json::json!({"rate_limits_available": true})).is_err());
        // Right after a reset the 5-hour window is null: 0 % used (6 Dec 2026 failure).
        let idle = parse_get_usage(&serde_json::json!({"rate_limits_available": true, "rate_limits": {"five_hour": null,
            "seven_day": {"utilization": 56, "utilization_precise": 55.2, "resets_at": "2026-12-09T02:00:00.335359+00:00", "locked_reason": null}}})).unwrap();
        assert_eq!((idle.five_hour, idle.resets_at, idle.status.as_str()), (Some(0.0), None, "allowed"));
        assert!((idle.seven_day.unwrap() - 0.552).abs() < 1e-9);
    }

    #[test]
    fn stale_readings_and_refresh_policy() {
        let now = DateTime::from_timestamp(RESET, 0).unwrap();
        let rl = |five: i64, seven: i64| crate::model::RateLimit { status: "allowed".into(), five_hour: Some(0.5), seven_day: Some(0.5), resets_at: Some(five), seven_day_resets_at: Some(seven) };
        assert!(!reading_stale(&rl(RESET + HOUR, RESET + 9 * HOUR), now));
        assert!(reading_stale(&rl(RESET - 1, RESET + 9 * HOUR), now));
        assert!(refresh_due(None, false, false, false));
        assert!(refresh_due(Some(5), true, false, false));
        assert!(refresh_due(Some(120), false, true, false) && !refresh_due(Some(119), false, true, false));
        assert!(refresh_due(Some(600), false, false, true) && !refresh_due(Some(599), false, false, true));
        assert!(refresh_due(Some(1800), false, false, false) && !refresh_due(Some(1799), false, false, false));
    }

    const RESET: i64 = 1_796_176_800;
    const START: i64 = RESET - SEVEN_DAY_SECS;
    const HOUR: i64 = 3600;

    fn wins(five: Option<(f64, i64)>, seven: Option<(f64, i64)>) -> Windows {
        Windows {
            five_hour: five.map(|(u, r)| Win { utilization: u, resets_at: Some(r) }),
            seven_day: seven.map(|(u, r)| Win { utilization: u, resets_at: Some(r) }),
        }
    }
    fn d(w: &Windows, now: i64) -> Decision {
        decide_at(w, ts(now), 0.65, 0.80, 0.03)
    }
    fn secs(d: Decision) -> u64 {
        match d {
            Decision::Wait { seconds, .. } => seconds,
            Decision::Go => panic!("expected wait"),
        }
    }

    #[test]
    fn parses_the_real_event() {
        let ev = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed","resetsAt":1795819200,"rateLimitType":"five_hour","unifiedWindows":{"five_hour":{"utilization":0.47,"resetsAt":1795819200,"status":"allowed"},"seven_day":{"utilization":0.49,"resetsAt":1796176800,"status":"allowed"}}},"uuid":"x"}"#;
        let w = parse_windows_str(ev).unwrap();
        assert_eq!(w.five_hour, Some(Win { utilization: 0.47, resets_at: Some(1795819200) }));
        assert_eq!(w.seven_day, Some(Win { utilization: 0.49, resets_at: Some(1796176800) }));
        // The info object alone also parses; garbage does not.
        let info: Value = serde_json::from_str(ev).unwrap();
        assert!(parse_windows(&info["rate_limit_info"]).is_some());
        assert!(parse_windows_str("{\"type\":\"result\"}").is_none());
        assert!(parse_windows_str("not json").is_none());
    }

    #[test]
    fn single_window_fallback_shape() {
        let v: Value = serde_json::json!({"rate_limit_info":{"rateLimitType":"seven_day","utilization":0.3,"resetsAt":5}});
        let w = parse_windows(&v).unwrap();
        assert!(w.five_hour.is_none());
        assert_eq!(w.seven_day.unwrap().utilization, 0.3);
    }

    #[test]
    fn start_of_window_floor_lets_a_run_start() {
        let w = wins(None, Some((0.02, RESET)));
        assert_eq!(d(&w, START + 60), Decision::Go);
        // Brand new window, nothing used: Go.
        assert_eq!(d(&wins(None, Some((0.0, RESET))), START), Decision::Go);
        // Above the floor right at the start: wait.
        assert!(matches!(d(&wins(None, Some((0.10, RESET))), START), Decision::Wait { .. }));
    }

    #[test]
    fn mid_window_ahead_and_behind_the_curve() {
        let mid = START + SEVEN_DAY_SECS / 2;
        // allowed at mid = 0.03 + 0.62*0.5 = 0.34
        assert!((allowed(0.65, 0.03, START, RESET, mid) - 0.34).abs() < 1e-9);
        assert_eq!(d(&wins(None, Some((0.30, RESET))), mid), Decision::Go);
        assert_eq!(d(&wins(None, Some((0.34, RESET))), mid), Decision::Go);
        // 0.40 is ahead: curve reaches 0.40 at f=(0.37/0.62), i.e. 0.0968*week after mid.
        let s = secs(d(&wins(None, Some((0.40, RESET))), mid)) as i64;
        let want = ((0.37 / 0.62 - 0.5) * SEVEN_DAY_SECS as f64).ceil() as i64;
        assert!((s - want).abs() <= 1, "{s} vs {want}");
        // After waiting that long it is a Go.
        assert_eq!(d(&wins(None, Some((0.40, RESET))), mid + s), Decision::Go);
    }

    #[test]
    fn over_the_share_waits_for_the_reset() {
        let now = START + 3 * 24 * 3600;
        let s = secs(d(&wins(None, Some((0.70, RESET))), now)) as i64;
        assert_eq!(s, RESET - now);
        let s = secs(d(&wins(None, Some((0.65, RESET))), now)) as i64;
        assert_eq!(s, RESET - now);
    }

    #[test]
    fn near_reset_allows_nearly_the_full_share() {
        let now = RESET - HOUR;
        assert_eq!(d(&wins(None, Some((0.64, RESET))), now), Decision::Go);
        // Slightly above: only a short wait, never past the reset.
        let s = secs(d(&wins(None, Some((0.66, RESET))), now)) as i64;
        assert!(s <= HOUR);
        // Reset already passed: stale reading, go.
        assert_eq!(d(&wins(None, Some((0.99, RESET))), RESET + 5), Decision::Go);
    }

    #[test]
    fn five_hour_cap() {
        let r5 = 1_795_819_200;
        let now = r5 - 2 * HOUR;
        let w = wins(Some((0.79, r5)), None);
        assert_eq!(d(&w, now), Decision::Go);
        let w = wins(Some((0.80, r5)), None);
        assert_eq!(secs(d(&w, now)) as i64, 2 * HOUR);
        // Stale five-hour reading is ignored.
        assert_eq!(d(&w, r5 + 10), Decision::Go);
    }

    #[test]
    fn longest_wait_wins_when_both_bind() {
        let r5 = RESET - 6 * 24 * 3600;
        let now = r5 - HOUR;
        let w = wins(Some((0.9, r5)), Some((0.7, RESET)));
        let Decision::Wait { seconds, why } = d(&w, now) else { panic!() };
        assert_eq!(seconds as i64, RESET - now);
        assert!(why.contains("seven-day"));
    }

    #[test]
    fn minimum_wait_and_unknown_reset() {
        // Barely above the curve: wait is clamped to the minimum, not 0.
        let now = START + SEVEN_DAY_SECS / 2;
        let a = allowed(0.65, 0.03, START, RESET, now);
        assert_eq!(secs(d(&wins(None, Some((a + 1e-5, RESET))), now)) as i64, MIN_WAIT);
        // Legacy RateLimit: seven-day without a reset only has the absolute rule.
        let rl = crate::model::RateLimit { status: "allowed".into(), five_hour: Some(0.1), seven_day: Some(0.7), resets_at: None, seven_day_resets_at: None };
        assert!(matches!(d(&Windows::from_rate_limit(&rl), now), Decision::Wait { seconds: 3600, .. }));
        let rl = crate::model::RateLimit { seven_day: Some(0.5), ..rl };
        assert_eq!(d(&Windows::from_rate_limit(&rl), now), Decision::Go);
    }

    #[test]
    fn window_overrides() {
        let mut c = UsageCfg::default();
        c.windows.push(UsageWindow {
            name: "daytime".into(),
            days: limits::parse_days("mon-fri").unwrap(),
            start: "09:00".into(),
            end: "18:00".into(),
            seven_day_share: Some(0.40),
            five_hour_cap: Some(0.50),
        });
        c.windows.push(UsageWindow {
            name: "night".into(),
            days: vec![],
            start: "22:00".into(),
            end: "06:00".into(),
            seven_day_share: Some(0.90),
            five_hour_cap: None,
        });
        validate(&c).unwrap();
        let hm = |h, m| NaiveTime::from_hms_opt(h, m, 0).unwrap();
        assert_eq!(effective_at(&c, 2, hm(10, 0)), ("daytime".into(), 0.40, 0.50)); // Wednesday
        assert_eq!(effective_at(&c, 5, hm(10, 0)), ("default".into(), 0.65, 0.80)); // Saturday
        assert_eq!(effective_at(&c, 2, hm(23, 30)), ("night".into(), 0.90, 0.80));
        assert_eq!(effective_at(&c, 3, hm(3, 0)), ("night".into(), 0.90, 0.80)); // crosses midnight
        assert_eq!(effective_at(&c, 2, hm(18, 0)), ("default".into(), 0.65, 0.80)); // end exclusive
        // A stricter share changes the decision.
        let now = START + SEVEN_DAY_SECS / 2;
        let w = wins(None, Some((0.30, RESET)));
        assert_eq!(decide_at(&w, ts(now), 0.65, 0.8, 0.03), Decision::Go);
        assert!(matches!(decide_at(&w, ts(now), 0.40, 0.8, 0.03), Decision::Wait { .. }));
    }

    #[test]
    fn validation_rejects_bad_values() {
        let mut c = UsageCfg::default();
        c.seven_day_share = 0.0;
        assert!(validate(&c).is_err());
        let mut c = UsageCfg::default();
        c.five_hour_cap = 1.5;
        assert!(validate(&c).is_err());
        let mut c = UsageCfg::default();
        c.windows.push(UsageWindow { name: "x".into(), days: vec!["funday".into()], start: "09:00".into(), end: "10:00".into(), seven_day_share: None, five_hour_cap: None });
        assert!(validate(&c).is_err());
        // A config file with only some keys fills in defaults.
        let c: UsageCfg = serde_json::from_str("{\"seven_day_share\":0.5}").unwrap();
        assert_eq!(c.five_hour_cap, 0.80);
        assert_eq!(c.floor, 0.03);
    }
}

// ---------- login trouble: no retry storm against a broken login ----------

/// How long dispatch pauses after `claude` reports a login problem.
pub const AUTH_PAUSE_S: i64 = 30 * 60;

/// Pause every new Claude call for [`AUTH_PAUSE_S`]: a refresh race or a logged-out CLI would
/// otherwise be hit by every worker in turn.
pub fn auth_stop(why: &str) {
    let _ = store::save_json(&paths::hk_home().join("auth_stop.json"), &serde_json::json!({"ts": Utc::now().timestamp(), "why": why}));
    eprintln!("hk: claude reported a login problem; dispatch paused for {} min: {why}", AUTH_PAUSE_S / 60);
}

pub fn auth_stopped_in(home: &std::path::Path, now: DateTime<Utc>) -> Option<(u64, String)> {
    let v: Value = store::load_json(&home.join("auth_stop.json")).ok()?;
    let left = v.get("ts")?.as_i64()? + AUTH_PAUSE_S - now.timestamp();
    (left > 0).then(|| (left as u64, format!("claude reported a login problem ({}); paused — run `claude` once to check the login", v.get("why").and_then(|w| w.as_str()).unwrap_or("?"))))
}
