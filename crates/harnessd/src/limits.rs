//! Local compute limits, enforced by the kernel rather than by prompts.
//!
//! Every worker (claude and everything it starts) runs inside a transient systemd user scope with
//! cgroup v2 limits: CPU quota, memory (no swap), task count, and a low CPU weight so the user's
//! own work wins under contention. The GPU is visible only when the active profile allows it, and
//! a watchdog enforces what cgroups cannot: a VRAM cap (per-process, via nvidia-smi) and a disk
//! cap on the worker's writable dirs. Profiles can depend on the time of day; a profile switch is
//! applied live to running workers.
//!
//! The config lives in the harness home, which is hidden inside the jail: agents can neither
//! read nor change it. If the limits cannot be applied and verified, the worker is not started.

use crate::paths;
use crate::store;
use anyhow::{bail, Context, Result};
use chrono::{Datelike, Local, NaiveTime, Timelike};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tokio::process::Command;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Limits {
    /// CPU cores (fractional allowed), as a hard quota.
    pub cpus: f64,
    /// RAM in GB for the whole worker (claude itself included), no swap.
    pub memory_gb: f64,
    pub gpu: bool,
    /// VRAM cap in MiB for the worker's processes (enforced by the watchdog). None = no cap.
    pub gpu_mem_mb: Option<u64>,
    /// Max processes/threads.
    pub tasks: u32,
    /// Disk cap in GB for the worker's writable dirs (work/).
    pub work_disk_gb: f64,
    /// Size of the private /tmp inside the jail, MiB (memory-backed, counts toward RAM).
    pub tmp_mb: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { cpus: 4.0, memory_gb: 4.0, gpu: true, gpu_mem_mb: Some(3072), tasks: 512, work_disk_gb: 2.0, tmp_mb: 1024 }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Window {
    pub name: String,
    /// Days this window applies to (mon..sun). Empty = every day.
    #[serde(default)]
    pub days: Vec<String>,
    /// Local time "HH:MM". A window may cross midnight (start > end).
    pub start: String,
    pub end: String,
    pub limits: Limits,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct LimitsCfg {
    pub default: Limits,
    #[serde(default)]
    pub windows: Vec<Window>,
    /// A temporary override (`/hk limits <profile> for 2h`), honoured until it expires.
    #[serde(default, rename = "override", skip_serializing_if = "Option::is_none")]
    pub override_: Option<Override>,
    /// On battery (every `/sys/class/power_supply/AC*/online` is 0): these limits, or when
    /// unset a derived profile (half the default CPUs, no GPU). `battery_off` disables it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub battery: Option<Limits>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub battery_off: bool,
}

/// A temporary limits override. Raising limits through it needs a confirmation (Slack).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Override {
    /// The profile it copies ("default" or a window name), if any.
    #[serde(default)]
    pub profile: Option<String>,
    pub limits: Limits,
    pub expires_at: chrono::DateTime<chrono::Utc>,
    /// Who set it ("slack", "cli").
    pub set_via: String,
}

pub fn cfg_path() -> PathBuf {
    paths::hk_home().join("limits.json")
}

/// Load the config, writing the default on first use.
pub fn load() -> Result<LimitsCfg> {
    let p = cfg_path();
    if !p.exists() {
        paths::ensure_dir(&paths::hk_home())?;
        let c = LimitsCfg::default();
        store::save_json(&p, &c)?;
        return Ok(c);
    }
    let c: LimitsCfg = store::load_json(&p)?;
    validate(&c)?;
    Ok(c)
}

pub fn save(c: &LimitsCfg) -> Result<()> {
    validate(c)?;
    store::save_json(&cfg_path(), c)
}

fn validate_limits(l: &Limits, what: &str) -> Result<()> {
    let cores = std::thread::available_parallelism().map(|n| n.get() as f64).unwrap_or(1.0);
    if !(0.1..=cores).contains(&l.cpus) {
        bail!("{what}: cpus must be between 0.1 and {cores}");
    }
    if !(0.5..=1024.0).contains(&l.memory_gb) {
        bail!("{what}: memory_gb must be between 0.5 and 1024");
    }
    if l.tasks < 32 {
        bail!("{what}: tasks must be at least 32 (claude itself needs some)");
    }
    if l.work_disk_gb <= 0.0 {
        bail!("{what}: work_disk_gb must be positive");
    }
    Ok(())
}

pub fn validate(c: &LimitsCfg) -> Result<()> {
    validate_limits(&c.default, "default")?;
    if let Some(b) = &c.battery {
        validate_limits(b, "battery")?;
    }
    if let Some(o) = &c.override_ {
        validate_limits(&o.limits, "override")?;
    }
    for w in &c.windows {
        validate_limits(&w.limits, &format!("window {}", w.name))?;
        parse_hm(&w.start)?;
        parse_hm(&w.end)?;
        for d in &w.days {
            day_index(d)?;
        }
    }
    Ok(())
}

pub fn parse_hm(s: &str) -> Result<NaiveTime> {
    NaiveTime::parse_from_str(s, "%H:%M").with_context(|| format!("time '{s}' is not HH:MM"))
}

fn day_index(d: &str) -> Result<u32> {
    Ok(match d.to_ascii_lowercase().get(..3).unwrap_or("") {
        "mon" => 0,
        "tue" => 1,
        "wed" => 2,
        "thu" => 3,
        "fri" => 4,
        "sat" => 5,
        "sun" => 6,
        _ => bail!("unknown day '{d}' (use mon..sun)"),
    })
}

/// Expand "mon-fri", "sat,sun", "all".
pub fn parse_days(s: &str) -> Result<Vec<String>> {
    const NAMES: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];
    if s.is_empty() || s == "all" {
        return Ok(vec![]);
    }
    let mut out = vec![];
    for part in s.split(',') {
        if let Some((a, b)) = part.split_once('-') {
            let (a, b) = (day_index(a)?, day_index(b)?);
            let mut i = a;
            loop {
                out.push(NAMES[i as usize].to_string());
                if i == b {
                    break;
                }
                i = (i + 1) % 7;
            }
        } else {
            out.push(NAMES[day_index(part)? as usize].to_string());
        }
    }
    Ok(out)
}

/// Does `w` cover weekday `wd` (0 = Monday) at time `t`? A window crossing midnight belongs to
/// the day it starts on.
pub fn window_covers(w: &Window, wd: u32, t: NaiveTime) -> bool {
    let (Ok(s), Ok(e)) = (parse_hm(&w.start), parse_hm(&w.end)) else { return false };
    let day_ok = |d: u32| w.days.is_empty() || w.days.iter().any(|x| day_index(x).ok() == Some(d));
    if s <= e {
        day_ok(wd) && t >= s && t < e
    } else {
        (day_ok(wd) && t >= s) || (day_ok((wd + 6) % 7) && t < e)
    }
}

/// The profile in force at a given local weekday/time: the first matching window, else default.
pub fn active_at(c: &LimitsCfg, wd: u32, t: NaiveTime) -> (String, Limits) {
    for w in &c.windows {
        if window_covers(w, wd, t) {
            return (w.name.clone(), w.limits.clone());
        }
    }
    ("default".into(), c.default.clone())
}

/// The profile in force now: an unexpired override first, then the battery profile when the
/// laptop runs on battery, then the time windows.
pub fn active_now(c: &LimitsCfg) -> (String, Limits) {
    active_with_power(c, chrono::Utc::now(), on_battery(&power_supply_dir()))
}

pub fn power_supply_dir() -> PathBuf {
    std::env::var_os("HK_POWER_SUPPLY").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/sys/class/power_supply"))
}

/// True when at least one mains adapter (`AC*`, `ADP*`, or type "Mains") exists and none is
/// online. A desktop without adapters is never "on battery".
pub fn on_battery(dir: &Path) -> bool {
    let Ok(rd) = std::fs::read_dir(dir) else { return false };
    let mut seen = false;
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let p = e.path();
        let mains = name.starts_with("AC") || name.starts_with("ADP") || std::fs::read_to_string(p.join("type")).map(|t| t.trim() == "Mains").unwrap_or(false);
        if !mains {
            continue;
        }
        match std::fs::read_to_string(p.join("online")) {
            Ok(v) => {
                seen = true;
                if v.trim() == "1" {
                    return false;
                }
            }
            Err(_) => continue,
        }
    }
    seen
}

/// The battery profile in force (explicit, or derived from the default).
pub fn battery_limits(c: &LimitsCfg) -> Limits {
    c.battery.clone().unwrap_or_else(|| {
        let mut l = c.default.clone();
        l.cpus = (l.cpus / 2.0).max(1.0).min(l.cpus);
        l.gpu = false;
        l
    })
}

pub fn active_with_power(c: &LimitsCfg, now: chrono::DateTime<chrono::Utc>, battery: bool) -> (String, Limits) {
    if c.override_.as_ref().map(|o| o.expires_at > now).unwrap_or(false) || !battery || c.battery_off {
        return active_at_time(c, now);
    }
    ("battery".into(), battery_limits(c))
}

pub fn active_at_time(c: &LimitsCfg, now: chrono::DateTime<chrono::Utc>) -> (String, Limits) {
    if let Some(o) = c.override_.as_ref().filter(|o| o.expires_at > now) {
        return (format!("override {}", o.profile.as_deref().unwrap_or("custom")), o.limits.clone());
    }
    let n = now.with_timezone(&Local);
    let t = NaiveTime::from_hms_opt(n.hour(), n.minute(), 0).unwrap_or_default();
    active_at(c, n.weekday().num_days_from_monday(), t)
}

/// The limits of a named profile: "default" or a window name.
pub fn profile(c: &LimitsCfg, name: &str) -> Option<Limits> {
    if name == "default" {
        return Some(c.default.clone());
    }
    if name == "battery" {
        return Some(battery_limits(c));
    }
    c.windows.iter().find(|w| w.name == name).map(|w| w.limits.clone())
}

/// Does `new` allow more than `old` on any axis? (Then a confirmation is needed.)
pub fn is_raise(old: &Limits, new: &Limits) -> bool {
    let vram = |l: &Limits| if l.gpu { l.gpu_mem_mb.map(|m| m as f64).unwrap_or(f64::INFINITY) } else { 0.0 };
    new.cpus > old.cpus
        || new.memory_gb > old.memory_gb
        || (new.gpu && !old.gpu)
        || vram(new) > vram(old)
        || new.tasks > old.tasks
        || new.work_disk_gb > old.work_disk_gb
        || new.tmp_mb > old.tmp_mb
}

/// Set (or with `None`, clear) the override and save. Returns (before, after) in force now.
pub fn set_override(o: Option<Override>) -> Result<((String, Limits), (String, Limits))> {
    let mut c = load()?;
    let before = active_now(&c);
    c.override_ = o;
    save(&c)?;
    Ok((before, active_now(&c)))
}

// ---------- cgroup scope ----------

fn mem_bytes(gb: f64) -> u64 {
    (gb * 1024.0 * 1024.0 * 1024.0) as u64
}

/// systemd properties for the scope. MemoryHigh at 92% makes the kernel reclaim and throttle
/// before the hard cap, so the OOM killer is the last resort (and it picks the largest process,
/// normally the runaway training job rather than claude).
pub fn scope_props(l: &Limits) -> Vec<String> {
    let max = mem_bytes(l.memory_gb);
    vec![
        format!("CPUQuota={}%", (l.cpus * 100.0).round() as u64),
        "CPUWeight=20".into(),
        format!("MemoryMax={max}"),
        format!("MemoryHigh={}", max / 100 * 92),
        "MemorySwapMax=0".into(),
        format!("TasksMax={}", l.tasks),
    ]
}

/// Wrap a command in a limited scope: `systemd-run --user --scope … -- nice ionice <cmd>`.
pub fn wrap(unit: &str, l: &Limits, prog: &str, args: &[String]) -> (String, Vec<String>) {
    let mut a: Vec<String> = vec!["--user".into(), "--scope".into(), "--quiet".into(), "--collect".into(), format!("--unit={unit}")];
    for p in scope_props(l) {
        a.push("-p".into());
        a.push(p);
    }
    a.extend(["--".into(), "nice".into(), "-n".into(), "10".into(), "ionice".into(), "-c2".into(), "-n7".into(), prog.into()]);
    a.extend(args.iter().cloned());
    ("systemd-run".into(), a)
}

pub fn unit_name(role: &str) -> String {
    format!("{}{role}-{}.scope", crate::paths::scope_prefix(), &uuid::Uuid::new_v4().simple().to_string()[..12])
}

async fn systemctl_show(unit: &str, props: &[&str]) -> Result<std::collections::HashMap<String, String>> {
    let mut cmd = Command::new("systemctl");
    cmd.args(["--user", "show", unit]);
    for p in props {
        cmd.arg("-p").arg(p);
    }
    let out = cmd.output().await.context("systemctl --user show")?;
    let s = String::from_utf8_lossy(&out.stdout);
    Ok(s.lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect())
}

/// Confirm the scope exists and carries the requested limits. Waits up to ~5 s for it to appear.
pub async fn verify(unit: &str, l: &Limits) -> Result<()> {
    let want_cpu = (l.cpus * 1_000_000.0).round() as u64; // µs per second
    let want_mem = mem_bytes(l.memory_gb);
    for _ in 0..50 {
        let m = systemctl_show(unit, &["ActiveState", "CPUQuotaPerSecUSec", "MemoryMax", "TasksMax", "ControlGroup"]).await?;
        if m.get("ActiveState").map(|s| s == "active").unwrap_or(false) && !m.get("ControlGroup").map(|s| s.is_empty()).unwrap_or(true) {
            let cg = PathBuf::from("/sys/fs/cgroup").join(m["ControlGroup"].trim_start_matches('/'));
            let cpu_max = std::fs::read_to_string(cg.join("cpu.max")).unwrap_or_default();
            let mem_max = std::fs::read_to_string(cg.join("memory.max")).unwrap_or_default();
            let pids_max = std::fs::read_to_string(cg.join("pids.max")).unwrap_or_default();
            let mut it = cpu_max.split_whitespace();
            let (q, p) = (it.next().unwrap_or("max"), it.next().unwrap_or("100000"));
            let cpu_ok = match (q.parse::<u64>(), p.parse::<u64>()) {
                (Ok(q), Ok(p)) if p > 0 => (q * 1_000_000 / p).abs_diff(want_cpu) <= 10_000,
                _ => false,
            };
            let mem_ok = mem_max.trim().parse::<u64>().map(|v| v.abs_diff(want_mem) <= 4096).unwrap_or(false);
            let pids_ok = pids_max.trim().parse::<u32>().map(|v| v == l.tasks).unwrap_or(false);
            if cpu_ok && mem_ok && pids_ok {
                return Ok(());
            }
            bail!(
                "scope {unit} limits not applied as requested (cpu.max '{}', memory.max '{}', pids.max '{}')",
                cpu_max.trim(),
                mem_max.trim(),
                pids_max.trim()
            );
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    bail!("scope {unit} did not appear; cgroup limits unavailable")
}

/// Apply a new profile's CPU/memory/task limits to a running scope (runtime only).
pub async fn apply_live(unit: &str, l: &Limits) -> Result<()> {
    let mut cmd = Command::new("systemctl");
    cmd.args(["--user", "set-property", "--runtime", unit]);
    for p in scope_props(l) {
        cmd.arg(p);
    }
    let st = cmd.status().await?;
    if !st.success() {
        bail!("systemctl set-property failed for {unit}");
    }
    verify(unit, l).await
}

/// Headroom kept above a worker's current memory when a profile switch lowers the cap (G29).
pub const MEM_MARGIN_BYTES: u64 = 256 * 1024 * 1024;

/// The memory cap to apply now when the profile wants `want_gb` and the worker uses `current`
/// bytes: never below current use plus the margin (lowering MemoryMax under the working set
/// OOM-kills the worker), never above the old cap. Pure.
pub fn soft_mem_gb(want_gb: f64, old_gb: f64, current: Option<u64>) -> f64 {
    let Some(cur) = current else { return want_gb };
    if want_gb >= old_gb {
        return want_gb;
    }
    let floor_gb = (cur + MEM_MARGIN_BYTES) as f64 / (1024.0 * 1024.0 * 1024.0);
    want_gb.max(floor_gb).min(old_gb)
}

/// `memory.current` of a scope's cgroup.
pub fn mem_current(cg: &std::path::Path) -> Option<u64> {
    std::fs::read_to_string(cg.join("memory.current")).ok()?.trim().parse().ok()
}

pub async fn stop(unit: &str) {
    let _ = Command::new("systemctl").args(["--user", "kill", "--signal=SIGKILL", unit]).stderr(std::process::Stdio::null()).status().await;
    let _ = Command::new("systemctl").args(["--user", "stop", unit]).stderr(std::process::Stdio::null()).status().await;
}

pub async fn scope_cgroup(unit: &str) -> Option<PathBuf> {
    let m = systemctl_show(unit, &["ControlGroup"]).await.ok()?;
    let cg = m.get("ControlGroup")?;
    if cg.is_empty() {
        return None;
    }
    Some(PathBuf::from("/sys/fs/cgroup").join(cg.trim_start_matches('/')))
}

pub fn scope_pids(cg: &Path) -> Vec<u32> {
    std::fs::read_to_string(cg.join("cgroup.procs"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.trim().parse().ok())
        .collect()
}

/// (cpu usage µs total, memory bytes now) for a scope's cgroup.
pub fn scope_usage(cg: &Path) -> (u64, u64) {
    let cpu = std::fs::read_to_string(cg.join("cpu.stat"))
        .unwrap_or_default()
        .lines()
        .find_map(|l| l.strip_prefix("usage_usec ").and_then(|v| v.trim().parse().ok()))
        .unwrap_or(0);
    let mem = std::fs::read_to_string(cg.join("memory.current")).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0);
    (cpu, mem)
}

// ---------- GPU ----------

/// NVIDIA device nodes to expose in the jail when the GPU is allowed.
pub fn gpu_devices() -> Vec<PathBuf> {
    let mut v = vec![];
    if let Ok(rd) = std::fs::read_dir("/dev") {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if n.starts_with("nvidia") {
                v.push(e.path());
            }
        }
    }
    v.sort();
    v
}

/// VRAM in MiB per pid, from nvidia-smi (empty if unavailable).
pub async fn gpu_mem_by_pid() -> Vec<(u32, u64)> {
    let Ok(out) = Command::new("nvidia-smi")
        .args(["--query-compute-apps=pid,used_memory", "--format=csv,noheader,nounits"])
        .output()
        .await
    else {
        return vec![];
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            let mut it = l.split(',').map(|x| x.trim());
            Some((it.next()?.parse().ok()?, it.next()?.parse().ok()?))
        })
        .collect()
}

// ---------- disk ----------

/// Total size of regular files under `p` (no symlink following).
pub fn dir_size(p: &Path) -> u64 {
    let mut total = 0;
    let mut stack = vec![p.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                stack.push(e.path());
            } else if ft.is_file() {
                total += e.metadata().map(|m| m.len()).unwrap_or(0);
            }
        }
    }
    total
}

/// One line for the worker's brief, so it plans within the limits instead of discovering them.
pub fn brief_line(name: &str, l: &Limits) -> String {
    format!(
        "LOCAL LIMITS (profile '{name}', enforced by the kernel; exceeding them kills the process): {} CPU cores, {} GB RAM including your tools, GPU {}, work/ ≤ {} GB. Local runs are for correctness checks; heavy training belongs in Kaggle kernels.",
        l.cpus,
        l.memory_gb,
        if l.gpu {
            match l.gpu_mem_mb {
                Some(m) => format!("on (≤ {m} MiB VRAM)"),
                None => "on".into(),
            }
        } else {
            "off".into()
        },
        l.work_disk_gb
    )
}

pub fn describe(l: &Limits) -> String {
    format!(
        "{} {}, {} GB RAM, GPU {}{}, {} tasks, work/ ≤ {} GB, /tmp {} MiB",
        l.cpus,
        if l.cpus == 1.0 { "core" } else { "cores" },
        l.memory_gb,
        if l.gpu { "on" } else { "off" },
        l.gpu_mem_mb.map(|m| format!(" (≤ {m} MiB VRAM)")).unwrap_or_default(),
        l.tasks,
        l.work_disk_gb,
        l.tmp_mb
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn override_wins_until_it_expires() {
        let now = chrono::Utc::now();
        let low = Limits { cpus: 1.0, gpu: false, ..Limits::default() };
        let mut c = LimitsCfg { default: Limits::default(), windows: vec![], override_: None, ..Default::default() };
        assert_eq!(active_at_time(&c, now).0, "default");
        c.override_ = Some(Override { profile: Some("quiet".into()), limits: low.clone(), expires_at: now + chrono::Duration::hours(2), set_via: "slack".into() });
        let (n, l) = active_at_time(&c, now);
        assert_eq!((n.as_str(), l.cpus, l.gpu), ("override quiet", 1.0, false));
        // Expired: back to the normal profile, no clean-up needed.
        assert_eq!(active_at_time(&c, now + chrono::Duration::hours(3)).0, "default");
        // It survives a save/load round trip and old files without it still load.
        let j = serde_json::to_string(&c).unwrap();
        assert!(j.contains("\"override\""));
        let back: LimitsCfg = serde_json::from_str(&j).unwrap();
        assert_eq!(back.override_, c.override_);
        let old: LimitsCfg = serde_json::from_str(&serde_json::to_string(&LimitsCfg::default()).unwrap()).unwrap();
        assert!(old.override_.is_none());
        // Raising is any axis going up.
        assert!(!is_raise(&Limits::default(), &low));
        assert!(is_raise(&low, &Limits::default()));
        assert!(is_raise(&Limits { gpu_mem_mb: Some(1000), ..Limits::default() }, &Limits { gpu_mem_mb: None, ..Limits::default() }));
        assert_eq!(profile(&c, "default"), Some(Limits::default()));
        assert!(profile(&c, "nope").is_none());
    }

    fn w(name: &str, days: &str, s: &str, e: &str, cpus: f64) -> Window {
        Window {
            name: name.into(),
            days: parse_days(days).unwrap(),
            start: s.into(),
            end: e.into(),
            limits: Limits { cpus, ..Limits::default() },
        }
    }
    fn t(h: u32, m: u32) -> NaiveTime {
        NaiveTime::from_hms_opt(h, m, 0).unwrap()
    }

    #[test]
    fn windows_and_days() {
        assert_eq!(parse_days("mon-fri").unwrap().len(), 5);
        assert_eq!(parse_days("fri-mon").unwrap(), vec!["fri", "sat", "sun", "mon"]);
        assert_eq!(parse_days("sat,sun").unwrap(), vec!["sat", "sun"]);
        assert!(parse_days("xyz").is_err());
        let c = LimitsCfg {
            default: Limits::default(),
            windows: vec![w("night", "", "23:00", "08:00", 12.0), w("work", "mon-fri", "09:00", "18:00", 2.0)],
            override_: None,
            ..Default::default()
        };
        assert_eq!(active_at(&c, 2, t(23, 30)).0, "night");
        assert_eq!(active_at(&c, 2, t(7, 59)).0, "night");
        assert_eq!(active_at(&c, 2, t(8, 0)).0, "default");
        assert_eq!(active_at(&c, 0, t(10, 0)).0, "work");
        assert_eq!(active_at(&c, 5, t(10, 0)).0, "default"); // Saturday
        // Weekday-only window crossing midnight: Friday 23:00-Saturday 02:00 counts, Saturday night doesn't.
        let c2 = LimitsCfg { default: Limits::default(), windows: vec![w("late", "mon-fri", "23:00", "02:00", 8.0)], override_: None, ..Default::default() };
        assert_eq!(active_at(&c2, 5, t(1, 0)).0, "late");
        assert_eq!(active_at(&c2, 6, t(1, 0)).0, "default");
    }

    #[test]
    fn props_and_wrap() {
        let l = Limits { cpus: 4.0, memory_gb: 4.0, ..Limits::default() };
        let p = scope_props(&l);
        assert!(p.contains(&"CPUQuota=400%".to_string()));
        assert!(p.contains(&"MemoryMax=4294967296".to_string()));
        assert!(p.contains(&"MemorySwapMax=0".to_string()));
        let (prog, a) = wrap("hk-x.scope", &l, "bwrap", &["--ro-bind".into()]);
        assert_eq!(prog, "systemd-run");
        let dd = a.iter().position(|x| x == "--").unwrap();
        assert_eq!(&a[dd + 1..dd + 8], &["nice", "-n", "10", "ionice", "-c2", "-n7", "bwrap"]);
    }

    #[test]
    fn validation() {
        let mut c = LimitsCfg::default();
        assert!(validate(&c).is_ok());
        c.default.cpus = 0.0;
        assert!(validate(&c).is_err());
        c.default.cpus = 2.0;
        c.windows.push(w("bad", "", "25:00", "08:00", 2.0));
        assert!(validate(&c).is_err());
    }

    #[test]
    fn battery_profile_switches_on_ac_state() {
        let d = tempfile::tempdir().unwrap();
        let ps = d.path();
        let set_ac = |v: &str| {
            std::fs::create_dir_all(ps.join("AC0")).unwrap();
            std::fs::write(ps.join("AC0/online"), v).unwrap();
        };
        // A desktop without adapters is never on battery.
        assert!(!on_battery(ps));
        std::fs::create_dir_all(ps.join("BAT0")).unwrap();
        std::fs::write(ps.join("BAT0/type"), "Battery\n").unwrap();
        assert!(!on_battery(ps));
        set_ac("1\n");
        assert!(!on_battery(ps));
        set_ac("0\n");
        assert!(on_battery(ps));
        // A second adapter online wins.
        std::fs::create_dir_all(ps.join("ADP1")).unwrap();
        std::fs::write(ps.join("ADP1/online"), "1").unwrap();
        assert!(!on_battery(ps));
        std::fs::write(ps.join("ADP1/online"), "0").unwrap();
        assert!(on_battery(ps));

        let now = chrono::Utc::now();
        let mut c = LimitsCfg::default();
        assert_eq!(active_with_power(&c, now, false).0, "default");
        let (n, l) = active_with_power(&c, now, true);
        assert_eq!(n, "battery");
        assert!(!l.gpu && l.cpus == 2.0, "derived: half the CPUs, no GPU: {l:?}");
        c.battery = Some(Limits { cpus: 1.0, ..Limits::default() });
        assert_eq!(active_with_power(&c, now, true).1.cpus, 1.0);
        assert_eq!(profile(&c, "battery").unwrap().cpus, 1.0);
        c.battery_off = true;
        assert_eq!(active_with_power(&c, now, true).0, "default");
        c.battery_off = false;
        // An explicit override beats the battery profile.
        c.override_ = Some(Override { profile: None, limits: Limits { cpus: 3.0, ..Limits::default() }, expires_at: now + chrono::Duration::hours(1), set_via: "cli".into() });
        assert_eq!(active_with_power(&c, now, true).1.cpus, 3.0);
        // Serialized config stays backward compatible.
        let j = serde_json::to_string(&LimitsCfg::default()).unwrap();
        assert!(!j.contains("battery"), "{j}");
        let back: LimitsCfg = serde_json::from_str(r#"{"default":{"cpus":4.0,"memory_gb":4.0,"gpu":true,"gpu_mem_mb":3072,"tasks":512,"work_disk_gb":2.0,"tmp_mb":1024},"windows":[]}"#).unwrap();
        assert!(back.battery.is_none() && !back.battery_off);
    }
}

/// Prove the limits hold on this machine: a CPU burn on every core must be capped at the quota,
/// and an allocation past the memory cap must be killed. Returns a short report.
pub async fn canary(l: &Limits) -> Result<String> {
    let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
    let mut report = vec![];

    // CPU: burn all cores for 6 s, read the scope's usage.
    let unit = unit_name("canary-cpu");
    let burn = format!(
        "import multiprocessing as m, time\n\
         def f():\n    t=time.time()\n    while time.time()-t<6: pass\n\
         ps=[m.Process(target=f) for _ in range({cores})]\n[p.start() for p in ps]; [p.join() for p in ps]"
    );
    let (prog, args) = wrap(&unit, l, "python3", &["-c".into(), burn]);
    let t0 = std::time::Instant::now();
    let mut child = Command::new(&prog).args(&args).spawn().context("spawn cpu canary")?;
    verify(&unit, l).await?;
    let cg = scope_cgroup(&unit).await.context("canary scope cgroup")?;
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    let (u0, _) = scope_usage(&cg);
    let s0 = std::time::Instant::now();
    tokio::time::sleep(std::time::Duration::from_secs(4)).await;
    let (u1, _) = scope_usage(&cg);
    let used = (u1.saturating_sub(u0)) as f64 / 1e6 / s0.elapsed().as_secs_f64();
    let _ = child.wait().await;
    let ok_cpu = used <= l.cpus * 1.1 + 0.1;
    report.push(format!(
        "CPU: {cores} busy processes used {used:.2} cores (cap {}) → {}",
        l.cpus,
        if ok_cpu { "capped" } else { "NOT CAPPED" }
    ));
    let _ = t0;

    // Memory: allocate 1.5× the cap in 256 MiB steps; must be killed.
    let unit = unit_name("canary-mem");
    let target_mb = (l.memory_gb * 1024.0 * 1.5) as u64;
    let alloc = format!(
        "import sys\nb=[]\nfor i in range({}):\n    b.append(bytearray(256*1024*1024))\n    for j in range(0, len(b[-1]), 4096): b[-1][j]=1\nprint('survived', flush=True)",
        target_mb / 256 + 1
    );
    let (prog, args) = wrap(&unit, l, "python3", &["-c".into(), alloc]);
    let out = Command::new(&prog).args(&args).output().await.context("spawn memory canary")?;
    let survived = String::from_utf8_lossy(&out.stdout).contains("survived");
    report.push(format!(
        "RAM: allocating {target_mb} MiB (cap {} GB) → {}",
        l.memory_gb,
        if survived { "NOT KILLED".to_string() } else { format!("killed ({})", out.status) }
    ));
    stop(&unit).await;

    // GPU visibility is a property of the jail: report what the jail would expose.
    report.push(format!(
        "GPU: {} ({} device nodes would be exposed)",
        if l.gpu { "allowed" } else { "hidden" },
        if l.gpu { gpu_devices().len() } else { 0 }
    ));
    if !ok_cpu || survived {
        bail!("limits canary FAILED:\n{}", report.join("\n"));
    }
    Ok(report.join("\n"))
}
