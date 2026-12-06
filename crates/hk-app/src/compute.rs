//! Compute and usage view models (docs/serve-kickoff.md limits profiles, docs/m1-s3.md usage
//! pacing): the week grid of time windows, a drag-to-select brush that becomes a
//! `limits.window.upsert`, the temporary override's expiry text, live meters from two
//! `limits.status` readings, and the usage pacing curve. Pure and tested.

use chrono::{DateTime, Datelike, Local, TimeZone, Timelike, Utc};
use hk_proto::{Limits, LimitsOverride, LimitsWindow, ScopeUsage};

pub const DAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];
pub const DAY_LABELS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

fn hm(s: &str) -> Option<u32> {
    let (h, m) = s.trim().split_once(':')?;
    let (h, m): (u32, u32) = (h.parse().ok()?, m.parse().ok()?);
    (h <= 24 && m < 60).then_some(h * 60 + m)
}

/// The days a window applies to (empty or "all" = every day; "mon-fri" ranges; lists).
pub fn days_of(w: &LimitsWindow) -> [bool; 7] {
    let mut on = [false; 7];
    if w.days.is_empty() {
        return [true; 7];
    }
    for part in w.days.iter().flat_map(|d| d.split(',')) {
        let p = part.trim().to_lowercase();
        if p == "all" || p == "every" || p.is_empty() {
            return [true; 7];
        }
        let idx = |s: &str| DAYS.iter().position(|d| s.starts_with(d));
        if let Some((a, b)) = p.split_once('-') {
            if let (Some(a), Some(b)) = (idx(a), idx(b)) {
                let mut i = a;
                loop {
                    on[i] = true;
                    if i == b {
                        break;
                    }
                    i = (i + 1) % 7;
                }
            }
        } else if let Some(i) = idx(&p) {
            on[i] = true;
        }
    }
    on
}

/// Does window `w` cover the hour slot [h, h+1) of `day` (0 = Monday)? Windows may cross
/// midnight: the part after midnight belongs to the next day.
pub fn covers(w: &LimitsWindow, day: usize, hour: u32) -> bool {
    let (Some(s), Some(e)) = (hm(&w.start), hm(&w.end)) else {
        return false;
    };
    let days = days_of(w);
    let (a, b) = (hour * 60, hour * 60 + 60);
    let overlaps = |x: u32, y: u32| x < b && a < y;
    if s < e {
        days[day] && overlaps(s, e)
    } else if s > e {
        // e.g. 22:00-07:00: [s, 24:00) on the day, [0, e) on the next day.
        let prev = (day + 6) % 7;
        (days[day] && overlaps(s, 1440)) || (days[prev] && overlaps(0, e))
    } else {
        false
    }
}

/// 7 × 24: the first window (in list order, which is the service's precedence) covering each
/// hour, if any.
pub fn grid(ws: &[LimitsWindow]) -> [[Option<usize>; 24]; 7] {
    let mut g = [[None; 24]; 7];
    for (d, row) in g.iter_mut().enumerate() {
        for (h, cell) in row.iter_mut().enumerate() {
            *cell = ws.iter().position(|w| covers(w, d, h as u32));
        }
    }
    g
}

/// A brush over the grid: from the cell pressed to the cell under the cursor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Brush {
    pub a: (usize, u32),
    pub b: (usize, u32),
}

impl Brush {
    pub fn days(&self) -> (usize, usize) {
        (self.a.0.min(self.b.0), self.a.0.max(self.b.0))
    }

    pub fn hours(&self) -> (u32, u32) {
        (self.a.1.min(self.b.1), self.a.1.max(self.b.1))
    }

    pub fn contains(&self, d: usize, h: u32) -> bool {
        let ((d0, d1), (h0, h1)) = (self.days(), self.hours());
        d >= d0 && d <= d1 && h >= h0 && h <= h1
    }

    /// The window the brush describes: days as a list or a range, HH:00 to (last + 1):00.
    pub fn to_window(&self) -> (Vec<String>, String, String) {
        let ((d0, d1), (h0, h1)) = (self.days(), self.hours());
        let days = if d0 == 0 && d1 == 6 {
            vec![]
        } else if d0 == d1 {
            vec![DAYS[d0].to_string()]
        } else {
            vec![format!("{}-{}", DAYS[d0], DAYS[d1])]
        };
        let end = if h1 + 1 >= 24 {
            "24:00".to_string()
        } else {
            format!("{:02}:00", h1 + 1)
        };
        (days, format!("{h0:02}:00"), end)
    }
}

/// A default name for a new window from its brush ("weekday nights", "sat 09-17", ...).
pub fn suggest_name(b: &Brush, taken: &[String]) -> String {
    let ((d0, d1), (h0, h1)) = (b.days(), b.hours());
    let days = match (d0, d1) {
        (0, 6) => "daily".to_string(),
        (0, 4) => "weekdays".to_string(),
        (5, 6) => "weekend".to_string(),
        (a, b) if a == b => DAYS[a].to_string(),
        (a, b) => format!("{}-{}", DAYS[a], DAYS[b]),
    };
    let base = format!("{days}-{h0:02}-{:02}", (h1 + 1).min(24));
    let mut name = base.clone();
    let mut n = 2;
    while taken.iter().any(|t| *t == name) {
        name = format!("{base}-{n}");
        n += 1;
    }
    name
}

/// One line for limits: "4 cores · 4 GB · GPU ≤ 3072 MiB · 512 tasks".
pub fn limits_line(l: &Limits) -> String {
    let gpu = match (l.gpu, l.gpu_mem_mb) {
        (false, _) => "no GPU".to_string(),
        (true, Some(m)) => format!("GPU ≤ {m} MiB"),
        (true, None) => "GPU".to_string(),
    };
    format!(
        "{} cores · {} GB · {gpu} · {} tasks",
        trim_num(l.cpus),
        trim_num(l.memory_gb),
        l.tasks
    )
}

pub fn trim_num(v: f64) -> String {
    if (v - v.round()).abs() < 1e-9 {
        format!("{}", v.round() as i64)
    } else {
        format!("{v:.2}")
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_string()
    }
}

/// "until 18:00 · 1h 12m left (set via app)" or "expired 18:00".
pub fn override_text(o: &LimitsOverride, now: DateTime<Utc>, twelve: bool) -> String {
    let at = crate::fmt::clock(&o.expires_at, twelve);
    let via = if o.set_via.is_empty() {
        String::new()
    } else {
        format!(" (set via {})", o.set_via)
    };
    match crate::fmt::secs_until(&o.expires_at, now) {
        Some(s) if s > 0 => format!("until {at} · {} left{via}", crate::fmt::span(s)),
        Some(_) => format!("expired {at}{via}"),
        None => format!("until {}{via}", o.expires_at),
    }
}

/// Is the override still in force?
pub fn override_live(o: &LimitsOverride, now: DateTime<Utc>) -> bool {
    crate::fmt::secs_until(&o.expires_at, now).is_some_and(|s| s > 0)
}

/// The next local `HH:MM` after `now` as RFC 3339 ("until 18:00": tomorrow if 18:00 passed).
pub fn next_local(hhmm: &str, now: DateTime<Utc>) -> Option<String> {
    let m = hm(hhmm)?;
    let l = now.with_timezone(&Local);
    let mut day = l.date_naive();
    let target = chrono::NaiveTime::from_hms_opt((m / 60).min(23), m % 60, 0)?;
    if l.time() >= target {
        day += chrono::Duration::days(1);
    }
    let at = Local
        .from_local_datetime(&day.and_time(target))
        .earliest()?;
    Some(
        at.with_timezone(&Utc)
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
    )
}

/// The week-grid cell of `now` (day 0 = Monday, hour).
pub fn now_cell(now: DateTime<Utc>) -> (usize, u32) {
    let l = now.with_timezone(&Local);
    (l.weekday().num_days_from_monday() as usize, l.hour())
}

/// A live meter of one worker scope from two readings `dt` seconds apart.
#[derive(Clone, Debug, PartialEq)]
pub struct Meter {
    pub unit: String,
    /// CPU use in cores (None until two readings).
    pub cores: Option<f64>,
    pub memory_gb: f64,
    pub procs: u32,
}

pub fn meters(prev: Option<(&[ScopeUsage], f64)>, cur: &[ScopeUsage], t: f64) -> Vec<Meter> {
    cur.iter()
        .map(|s| {
            let cores = prev.and_then(|(p, t0)| {
                let dt = t - t0;
                let old = p.iter().find(|x| x.unit == s.unit)?;
                (dt > 0.05).then(|| ((s.cpu_s - old.cpu_s) / dt).max(0.0))
            });
            Meter {
                unit: s.unit.clone(),
                cores,
                memory_gb: s.memory_gb,
                procs: s.procs,
            }
        })
        .collect()
}

/// A worker's display name from its systemd unit ("hk-w-titanic-e0007.scope" → "titanic e0007").
pub fn unit_label(unit: &str) -> String {
    let u = unit.trim_end_matches(".scope").trim_end_matches(".service");
    let u = u
        .strip_prefix("hk-w-")
        .or_else(|| u.strip_prefix("hk-"))
        .unwrap_or(u);
    u.replacen('-', " ", 1)
}

/// The pacing curve (m1-s3 "Usage pacing"), as the service computes it (harnessd usage.rs
/// `allowed`): the share of the seven-day window the harness may have used by `now`, `floor`
/// at the start of the window, rising linearly to `share` at the reset.
pub fn pace_allowed(
    share: f64,
    floor: f64,
    seven_day_resets_at: Option<i64>,
    now: DateTime<Utc>,
) -> Option<f64> {
    let reset = seven_day_resets_at?;
    let floor = floor.min(share);
    let left = (reset - now.timestamp()) as f64;
    let week = 7.0 * 86400.0;
    let elapsed = (1.0 - left / week).clamp(0.0, 1.0);
    Some(floor + (share - floor) * elapsed)
}

/// The usage numbers in force at `now` (local time): the first schedule window of the usage
/// config covering it, else the defaults. (profile name, seven-day share, five-hour cap), as
/// the service's `effective_local`.
pub fn usage_effective(cfg: &hk_proto::UsageCfg, now: DateTime<Utc>) -> (String, f64, f64) {
    let l = now.with_timezone(&Local);
    let day = l.weekday().num_days_from_monday() as usize;
    let minute = l.hour() * 60 + l.minute();
    for w in &cfg.windows {
        let lw = LimitsWindow {
            name: w.get("name").and_then(|x| x.as_str()).unwrap_or_default().to_string(),
            days: w.get("days").and_then(|x| x.as_array()).map(|a| a.iter().filter_map(|d| d.as_str().map(String::from)).collect()).unwrap_or_default(),
            start: w.get("start").and_then(|x| x.as_str()).unwrap_or_default().to_string(),
            end: w.get("end").and_then(|x| x.as_str()).unwrap_or_default().to_string(),
            limits: Limits::default(),
        };
        if covers_minute(&lw, day, minute) {
            let share = w.get("seven_day_share").and_then(|x| x.as_f64()).unwrap_or(cfg.seven_day_share);
            let cap = w.get("five_hour_cap").and_then(|x| x.as_f64()).unwrap_or(cfg.five_hour_cap);
            return (lw.name, share, cap);
        }
    }
    ("default".into(), cfg.seven_day_share, cfg.five_hour_cap)
}

/// Does window `w` cover minute `minute` of `day` (0 = Monday)? As the service's
/// `window_covers`: [start, end), crossing midnight onto the next day.
pub fn covers_minute(w: &LimitsWindow, day: usize, minute: u32) -> bool {
    let (Some(s), Some(e)) = (hm(&w.start), hm(&w.end)) else {
        return false;
    };
    let days = days_of(w);
    if s <= e {
        days[day] && minute >= s && minute < e
    } else {
        (days[day] && minute >= s) || (days[(day + 6) % 7] && minute < e)
    }
}

pub const USAGE_STALE_NOTE: &str = "Out of date: a usage window has reset since this reading. Reload for the current numbers.";

/// When and where the usage reading was taken: "as of 4m ago · live check", "as of 1h ago ·
/// from the last strategist run", "no reading yet".
pub fn usage_asof(u: &hk_proto::UsageView, now: DateTime<Utc>) -> String {
    match (&u.reading_ts, u.source.as_deref()) {
        (Some(ts), src) => format!(
            "as of {}{}",
            crate::fmt::ago(ts, now),
            match src {
                Some("get_usage") => " · live check".to_string(),
                Some(r) if !r.is_empty() => format!(" · from the last {} run", crate::fmt::plain(r)),
                _ => String::new(),
            }
        ),
        (None, _) => "no reading yet".into(),
    }
}

/// The pacing decision the app works out from a usage view (the service's `decide`).
#[derive(Clone, Debug, PartialEq)]
pub enum Pace {
    /// No reading to pace on yet.
    NoReading,
    /// New Claude work may start.
    Go,
    /// New Claude work waits about `secs` seconds, for the reason in words.
    Wait { secs: i64, why: String },
}

pub fn pace(u: &hk_proto::UsageView, now: DateTime<Utc>) -> Pace {
    let Some(rd) = &u.reading else { return Pace::NoReading };
    if rd.five_hour.is_none() && rd.seven_day.is_none() {
        return Pace::NoReading;
    }
    let (_, share, cap) = usage_effective(&u.cfg, now);
    let now_s = now.timestamp();
    let mut worst: Option<(i64, String)> = None;
    let mut consider = |secs: i64, why: String| {
        let secs = secs.max(30);
        if worst.as_ref().map_or(true, |(s, _)| secs > *s) {
            worst = Some((secs, why));
        }
    };
    if let Some(f) = rd.five_hour {
        let live = rd.resets_at.map_or(true, |r| r > now_s);
        if live && f >= cap {
            consider(rd.resets_at.map_or(1800, |r| r - now_s), format!("Claude's 5-hour use ({:.0}%) reached the cap you set ({:.0}%)", f * 100.0, cap * 100.0));
        }
    }
    if let Some(sv) = rd.seven_day {
        match rd.seven_day_resets_at {
            Some(reset) if reset > now_s => {
                let a = pace_allowed(share, u.cfg.floor, Some(reset), now).unwrap_or(share);
                if sv > a + 1e-6 {
                    let floor = u.cfg.floor.min(share);
                    let span = share - floor;
                    let start = reset - 7 * 86400;
                    let secs = if span <= 0.0 || sv >= share {
                        reset - now_s
                    } else {
                        let f = ((sv - floor) / span).clamp(0.0, 1.0);
                        ((start as f64 + f * (reset - start) as f64 - now_s as f64).ceil() as i64).min(reset - now_s)
                    };
                    consider(secs, format!("Claude's 7-day use ({:.0}%) is ahead of the pacing curve ({:.0}% allowed by now)", sv * 100.0, a * 100.0));
                }
            }
            Some(_) => {}
            None if sv >= share => consider(3600, format!("Claude's 7-day use ({:.0}%) reached its share ({:.0}%)", sv * 100.0, share * 100.0)),
            None => {}
        }
    }
    match worst {
        Some((secs, why)) => Pace::Wait { secs, why },
        None => Pace::Go,
    }
}

/// The pacing decision as one plain sentence (replaces the service's raw "usage [default]: …"
/// line), naming the schedule window in force when it is not the default.
pub fn pace_line(u: &hk_proto::UsageView, now: DateTime<Utc>) -> String {
    let (name, share, cap) = usage_effective(&u.cfg, now);
    let sched = if name == "default" { String::new() } else { format!(" Schedule \"{name}\" is in force: 7-day share {:.0}%, 5-hour cap {:.0}%.", share * 100.0, cap * 100.0) };
    let stale = if u.stale { " (the reading is out of date)" } else { "" };
    match pace(u, now) {
        Pace::NoReading => format!("Pacing: no usage reading yet, so nothing is held back.{sched}"),
        Pace::Go => format!("Pacing: new Claude work may start{stale}.{sched}"),
        Pace::Wait { secs, why } => format!("Pacing: new Claude work waits about {}{stale}: {why}.{sched}", crate::fmt::span(secs)),
    }
}

/// The fraction of the seven-day window elapsed at `now`.
pub fn week_elapsed(seven_day_resets_at: Option<i64>, now: DateTime<Utc>) -> Option<f64> {
    let reset = seven_day_resets_at?;
    Some((1.0 - (reset - now.timestamp()) as f64 / (7.0 * 86400.0)).clamp(0.0, 1.0))
}

/// "ahead of pace by 16%" / "under pace" for the usage screen.
pub fn pace_text(used: Option<f64>, allowed: Option<f64>) -> String {
    match (used, allowed) {
        (Some(u), Some(a)) if u > a + 0.005 => format!(
            "{:.0}% over the curve ({:.0}% used, curve allows {:.0}%): new work waits",
            (u - a) * 100.0,
            u * 100.0,
            a * 100.0
        ),
        (Some(u), Some(a)) => format!("{:.0}% used, curve allows {:.0}%", u * 100.0, a * 100.0),
        (Some(u), None) => format!("{:.0}% used", u * 100.0),
        _ => "no reading yet".into(),
    }
}

/// A limits field edited as text, parsed and validated.
pub fn parse_field(key: &str, v: &str) -> Result<serde_json::Value, String> {
    let v = v.trim();
    // Errors name the field as the form shows it ("CPU", not "cpus").
    let name = LIMIT_FIELDS.iter().find(|f| f.0 == key).map(|f| f.1).unwrap_or(key);
    let num = |lo: f64, hi: f64| -> Result<f64, String> {
        let x: f64 = v.parse().map_err(|_| format!("{name}: not a number"))?;
        if !(lo..=hi).contains(&x) {
            return Err(format!("{name}: must be between {lo} and {hi}"));
        }
        Ok(x)
    };
    Ok(match key {
        "cpus" => serde_json::json!(num(0.1, 512.0)?),
        "memory_gb" => serde_json::json!(num(0.25, 4096.0)?),
        "work_disk_gb" => serde_json::json!(num(0.1, 100000.0)?),
        "tasks" => serde_json::json!(num(16.0, 1_000_000.0)? as u64),
        "tmp_mb" => serde_json::json!(num(16.0, 1_000_000.0)? as u64),
        "gpu_mem_mb" if v.is_empty() || v == "none" || v == "-" => serde_json::Value::Null,
        "gpu_mem_mb" => serde_json::json!(num(0.0, 1_000_000.0)? as u64),
        "gpu" => serde_json::json!(matches!(v, "true" | "on" | "yes" | "1")),
        _ => return Err(format!("unknown limit {key}")),
    })
}

pub const LIMIT_FIELDS: &[(&str, &str, &str)] = &[
    ("cpus", "CPU", "cores"),
    ("memory_gb", "Memory", "GB"),
    ("gpu", "GPU", ""),
    ("gpu_mem_mb", "VRAM cap", "MiB"),
    ("tasks", "Tasks (processes)", ""),
    ("work_disk_gb", "work/ disk", "GB"),
    ("tmp_mb", "/tmp", "MiB"),
];

pub fn field_text(l: &Limits, key: &str) -> String {
    match key {
        "cpus" => trim_num(l.cpus),
        "memory_gb" => trim_num(l.memory_gb),
        "gpu" => l.gpu.to_string(),
        "gpu_mem_mb" => l.gpu_mem_mb.map(|m| m.to_string()).unwrap_or_default(),
        "tasks" => l.tasks.to_string(),
        "work_disk_gb" => trim_num(l.work_disk_gb),
        "tmp_mb" => l.tmp_mb.to_string(),
        _ => String::new(),
    }
}

/// The sidebar's short form of the adaptive controller's banner line (None when idle). Pure.
pub fn adaptive_short(line: &str) -> Option<&'static str> {
    let l = line.trim();
    if l.is_empty() {
        None
    } else if l.starts_with("Throttled") {
        Some("Throttled: you're busy")
    } else if l.starts_with("Paused") {
        Some("Evicted, waiting to resume")
    } else if l.starts_with("Holding") {
        Some("Holding new local work")
    } else if l.starts_with("GPU") {
        Some("GPU in use by you")
    } else {
        Some("Adapting to your load")
    }
}

/// "2 of 4 cores · 3.1 of 4 GB · GPU off" for the effective caps against the ceiling. Pure.
pub fn effective_text(eff: &Limits, ceil: &Limits) -> String {
    format!(
        "{} of {} cores · {} of {} GB · GPU {}",
        trim_num(eff.cpus),
        trim_num(ceil.cpus),
        trim_num((eff.memory_gb * 10.0).round() / 10.0),
        trim_num(ceil.memory_gb),
        if eff.gpu { "on" } else if ceil.gpu { "held (in use by you)" } else { "off" }
    )
}

/// Bytes as "563 MB" / "48.2 GB". Pure.
pub fn bytes_text(b: u64) -> String {
    let gb = b as f64 / (1024.0 * 1024.0 * 1024.0);
    if gb >= 1.0 {
        format!("{gb:.1} GB")
    } else {
        format!("{:.0} MB", b as f64 / (1024.0 * 1024.0))
    }
}

/// "12.5 of 180 CU this month (keeps 20 for you)". Pure.
pub fn colab_month_text(s: &hk_proto::ColabStatus) -> String {
    format!("{} of {} CU this month (keeps {} for you)", trim_num((s.month_used_cu * 10.0).round() / 10.0), trim_num(s.monthly_cap_cu), trim_num(s.user_reserve_cu))
}

/// Share of the month's cap used (0–1; 0 without a cap). Pure.
pub fn colab_month_frac(s: &hk_proto::ColabStatus) -> f64 {
    if s.monthly_cap_cu > 0.0 {
        (s.month_used_cu / s.monthly_cap_cu).clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// A harness VM: "T4 · e0007 (gq) · running · 4.5 CU reserved". Pure.
pub fn colab_job_text(j: &hk_proto::ColabJob) -> String {
    let phase = match j.phase.as_str() {
        "reserved" => "reserved",
        "assigning" => "starting",
        "assigned" => "set up",
        "launched" => "running",
        other => other,
    };
    let comp = if j.slug.is_empty() { String::new() } else { format!(" ({})", j.slug) };
    format!("{} · {}{comp} · {phase} · {} CU reserved", j.machine, j.exp, trim_num((j.reserve_cu * 10.0).round() / 10.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colab_lines() {
        let mut s = hk_proto::ColabStatus { monthly_cap_cu: 180.0, user_reserve_cu: 20.0, month_used_cu: 12.46, ..Default::default() };
        assert_eq!(colab_month_text(&s), "12.5 of 180 CU this month (keeps 20 for you)");
        assert!((colab_month_frac(&s) - 12.46 / 180.0).abs() < 1e-9);
        s.monthly_cap_cu = 0.0;
        assert_eq!(colab_month_frac(&s), 0.0);
        let j = hk_proto::ColabJob { session: "hk-gq-e7".into(), slug: "gq".into(), exp: "e0007".into(), machine: "T4".into(), phase: "launched".into(), reserve_cu: 4.5 };
        assert_eq!(colab_job_text(&j), "T4 · e0007 (gq) · running · 4.5 CU reserved");
        assert_eq!(colab_job_text(&hk_proto::ColabJob { phase: "assigning".into(), slug: String::new(), ..j }), "T4 · e0007 · starting · 4.5 CU reserved");
    }

    #[test]
    fn adaptive_lines() {
        assert_eq!(adaptive_short(""), None);
        assert_eq!(adaptive_short("Throttled: you're busy. Workers yield CPU (you: 9.1 of 16 cores; harness 1.5 of 4)."), Some("Throttled: you're busy"));
        assert_eq!(adaptive_short("Paused 1 local worker(s) to free memory. Requeued, they resume automatically."), Some("Evicted, waiting to resume"));
        assert_eq!(adaptive_short("Holding new local work: 2.6 GB RAM free (needs 3.0)."), Some("Holding new local work"));
        assert_eq!(adaptive_short("GPU in use by you. New local runs start without GPU."), Some("GPU in use by you"));
        let ceil = Limits { cpus: 4.0, memory_gb: 4.0, gpu: true, ..Default::default() };
        let eff = Limits { cpus: 1.5, memory_gb: 3.14, gpu: false, ..Default::default() };
        assert_eq!(effective_text(&eff, &ceil), "1.5 of 4 cores · 3.1 of 4 GB · GPU held (in use by you)");
        assert_eq!(bytes_text(563 * 1024 * 1024), "563 MB");
        assert_eq!(bytes_text(48 * 1024 * 1024 * 1024), "48.0 GB");
    }

    fn w(name: &str, days: &[&str], s: &str, e: &str) -> LimitsWindow {
        LimitsWindow {
            name: name.into(),
            days: days.iter().map(|d| d.to_string()).collect(),
            start: s.into(),
            end: e.into(),
            limits: Limits::default(),
        }
    }

    #[test]
    fn day_parsing() {
        assert_eq!(days_of(&w("a", &[], "0:00", "1:00")), [true; 7]);
        assert_eq!(
            days_of(&w("a", &["mon-fri"], "0:00", "1:00")),
            [true, true, true, true, true, false, false]
        );
        assert_eq!(
            days_of(&w("a", &["sat,sun"], "0:00", "1:00")),
            [false, false, false, false, false, true, true]
        );
        assert_eq!(
            days_of(&w("a", &["fri-mon"], "0:00", "1:00")),
            [true, false, false, false, true, true, true]
        );
        assert_eq!(
            days_of(&w("a", &["tue", "thu"], "0:00", "1:00")),
            [false, true, false, true, false, false, false]
        );
    }

    #[test]
    fn grid_covers_windows_and_midnight() {
        let ws = vec![
            w("work", &["mon-fri"], "09:00", "17:30"),
            w("night", &["sun"], "22:00", "07:00"),
        ];
        let g = grid(&ws);
        assert_eq!(g[0][9], Some(0));
        assert_eq!(
            g[0][17],
            Some(0),
            "17:00-18:00 overlaps a window ending 17:30"
        );
        assert_eq!(g[0][18], None);
        assert_eq!(g[5][10], None, "not on Saturday");
        assert_eq!(g[6][23], Some(1));
        assert_eq!(
            g[0][3],
            Some(1),
            "Sunday night continues into Monday morning"
        );
        assert_eq!(g[0][7], None);
        assert_eq!(g[6][3], None, "Saturday night is not covered");
    }

    #[test]
    fn brush_becomes_a_window() {
        let b = Brush {
            a: (4, 20),
            b: (0, 9),
        };
        assert_eq!(b.days(), (0, 4));
        assert_eq!(b.hours(), (9, 20));
        assert!(b.contains(2, 15) && !b.contains(5, 15) && !b.contains(2, 21));
        assert_eq!(
            b.to_window(),
            (
                vec!["mon-fri".to_string()],
                "09:00".to_string(),
                "21:00".to_string()
            )
        );
        assert_eq!(
            Brush {
                a: (0, 0),
                b: (6, 23)
            }
            .to_window(),
            (vec![], "00:00".to_string(), "24:00".to_string())
        );
        assert_eq!(
            Brush {
                a: (5, 8),
                b: (5, 8)
            }
            .to_window()
            .0,
            vec!["sat"]
        );
        assert_eq!(suggest_name(&b, &[]), "weekdays-09-21");
        assert_eq!(
            suggest_name(&b, &["weekdays-09-21".into()]),
            "weekdays-09-21-2"
        );
        // The window the brush makes covers exactly the brushed cells.
        let (days, s, e) = b.to_window();
        let g = grid(&[LimitsWindow {
            name: "x".into(),
            days,
            start: s,
            end: e,
            limits: Limits::default(),
        }]);
        for d in 0..7 {
            for h in 0..24 {
                assert_eq!(g[d][h as usize].is_some(), b.contains(d, h), "{d} {h}");
            }
        }
    }

    #[test]
    fn override_expiry_display() {
        let now = crate::fmt::parse_ts("2026-11-29T10:00:00Z").unwrap();
        let o = LimitsOverride {
            profile: None,
            limits: Limits::default(),
            expires_at: "2026-11-29T11:12:00Z".into(),
            set_via: "app".into(),
        };
        let t = override_text(&o, now, false);
        assert!(
            t.starts_with("until ") && t.contains("1h 12m left") && t.ends_with("(set via app)"),
            "{t}"
        );
        assert!(override_live(&o, now));
        let later = crate::fmt::parse_ts("2026-11-29T12:00:00Z").unwrap();
        assert!(override_text(&o, later, false).starts_with("expired "));
        assert!(!override_live(&o, later));
        let n = next_local("18:00", now).unwrap();
        let s = crate::fmt::secs_until(&n, now).unwrap();
        assert!(s > 0 && s <= 86400);
        assert!(next_local("25:00", now).is_none());
    }

    #[test]
    fn meters_from_two_readings() {
        let a = vec![ScopeUsage {
            unit: "hk-w-titanic-e0007.scope".into(),
            cpu_s: 10.0,
            memory_gb: 1.0,
            procs: 3,
        }];
        let b = vec![ScopeUsage {
            unit: "hk-w-titanic-e0007.scope".into(),
            cpu_s: 16.0,
            memory_gb: 1.5,
            procs: 4,
        }];
        let m = meters(Some((&a, 100.0)), &b, 102.0);
        assert_eq!(m[0].cores, Some(3.0));
        assert_eq!(meters(None, &b, 1.0)[0].cores, None);
        assert_eq!(unit_label("hk-w-titanic-e0007.scope"), "titanic e0007");
    }

    #[test]
    fn pacing_curve() {
        let now = crate::fmt::parse_ts("2026-11-29T00:00:00Z").unwrap();
        // Resets in 3.5 days: half the week gone, share 0.8 → 0.4 allowed.
        let reset = now.timestamp() + (3.5 * 86400.0) as i64;
        assert!((pace_allowed(0.8, 0.0, Some(reset), now).unwrap() - 0.4).abs() < 1e-9);
        // The floor: allowed at the start of the window, rising to the share at the reset.
        assert!((pace_allowed(0.8, 0.2, Some(reset), now).unwrap() - 0.5).abs() < 1e-9);
        assert!((pace_allowed(0.8, 0.2, Some(now.timestamp() + 7 * 86400), now).unwrap() - 0.2).abs() < 1e-9);
        assert!((pace_allowed(0.1, 0.2, Some(now.timestamp() + 7 * 86400), now).unwrap() - 0.1).abs() < 1e-9, "the floor never exceeds the share");
        assert_eq!(pace_allowed(0.8, 0.0, None, now), None);
        assert!(pace_text(Some(0.61), Some(0.45)).starts_with("16% over the curve"));
        assert_eq!(
            pace_text(Some(0.30), Some(0.45)),
            "30% used, curve allows 45%"
        );
    }

    #[test]
    fn pacing_decision_matches_the_service() {
        let now = crate::fmt::parse_ts("2026-11-29T00:00:00Z").unwrap();
        let reset = now.timestamp() + (3.5 * 86400.0) as i64;
        let mut u = hk_proto::UsageView { cfg: hk_proto::UsageCfg { seven_day_share: 0.8, five_hour_cap: 0.9, floor: 0.2, windows: vec![] }, ..Default::default() };
        assert_eq!(pace(&u, now), Pace::NoReading);
        assert!(pace_line(&u, now).starts_with("Pacing: no usage reading yet"));
        u.reading = Some(hk_proto::UsageReading { five_hour: Some(0.3), seven_day: Some(0.45), resets_at: Some(now.timestamp() + 3600), seven_day_resets_at: Some(reset), ..Default::default() });
        // The curve allows 50% with the floor counted: 45% goes.
        assert_eq!(pace(&u, now), Pace::Go);
        assert_eq!(pace_line(&u, now), "Pacing: new Claude work may start.");
        u.reading.as_mut().unwrap().five_hour = Some(0.95);
        match pace(&u, now) {
            Pace::Wait { secs, why } => {
                assert_eq!(secs, 3600);
                assert!(why.contains("5-hour use (95%)"), "{why}");
            }
            p => panic!("{p:?}"),
        }
        assert!(pace_line(&u, now).starts_with("Pacing: new Claude work waits about 1h: Claude's 5-hour"));
        u.reading.as_mut().unwrap().five_hour = Some(0.1);
        // start == end covers nothing (as the service), so the defaults stay.
        u.cfg.windows = vec![serde_json::json!({"name": "never", "days": [], "start": "00:00", "end": "00:00", "seven_day_share": 0.3})];
        assert_eq!(usage_effective(&u.cfg, now).0, "default");
        // A window covering the whole day overrides the share.
        u.cfg.windows = vec![serde_json::json!({"name": "night", "start": "00:00", "end": "23:59", "seven_day_share": 0.3})];
        assert_eq!(usage_effective(&u.cfg, now), ("night".into(), 0.3, 0.9));
        assert!(matches!(pace(&u, now), Pace::Wait { .. }));
        assert!(pace_line(&u, now).contains("Schedule \"night\" is in force"));
    }

    #[test]
    fn limit_fields_validate() {
        assert_eq!(parse_field("cpus", "4").unwrap(), serde_json::json!(4.0));
        assert_eq!(parse_field("cpus", "0").unwrap_err(), "CPU: must be between 0.1 and 512");
        assert_eq!(parse_field("work_disk_gb", "x").unwrap_err(), "work/ disk: not a number");
        assert!(parse_field("memory_gb", "x").is_err());
        assert_eq!(
            parse_field("gpu_mem_mb", "").unwrap(),
            serde_json::Value::Null
        );
        assert_eq!(parse_field("tasks", "512").unwrap(), serde_json::json!(512));
        let l = Limits {
            cpus: 2.5,
            memory_gb: 4.0,
            gpu: true,
            gpu_mem_mb: Some(3072),
            tasks: 512,
            work_disk_gb: 2.0,
            tmp_mb: 1024,
        };
        assert_eq!(field_text(&l, "cpus"), "2.5");
        assert_eq!(
            limits_line(&l),
            "2.5 cores · 4 GB · GPU ≤ 3072 MiB · 512 tasks"
        );
    }
}
