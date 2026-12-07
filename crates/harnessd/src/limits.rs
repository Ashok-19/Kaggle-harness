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
        Limits { cpus: 4.0, memory_gb: default_memory_gb(), gpu: true, gpu_mem_mb: Some(3072), tasks: 2048, work_disk_gb: 8.0, tmp_mb: 4096 }
    }
}

/// Total RAM of this machine in bytes, from /proc/meminfo (None when unreadable).
pub fn total_mem_bytes() -> Option<u64> {
    let s = std::fs::read_to_string("/proc/meminfo").ok()?;
    let line = s.lines().find(|l| l.starts_with("MemTotal:"))?;
    let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb * 1024)
}

/// Default worker RAM: max(4 GB, half the machine), rounded down to 0.5 GB.
pub fn default_memory_gb_for(total_bytes: Option<u64>) -> f64 {
    let half = total_bytes.map(|b| b as f64 / 2.0 / (1024.0 * 1024.0 * 1024.0)).unwrap_or(0.0);
    ((half * 2.0).floor() / 2.0).max(4.0)
}

fn default_memory_gb() -> f64 {
    default_memory_gb_for(total_mem_bytes())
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
    /// "Local is light" budgets for helper jobs, worker checks and downloads (docs/adaptive-compute.md A3/A4).
    #[serde(default)]
    pub local: LocalBudget,
    /// The adaptive controller (docs/adaptive-compute.md §1.7).
    #[serde(default)]
    pub adaptive: Adaptive,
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
    let mut c: LimitsCfg = store::load_json(&p)?;
    if migrate(&mut c) {
        store::save_json(&p, &c)?;
    }
    validate(&c)?;
    Ok(c)
}

/// Saved values that are exactly an older release's shipped defaults (never set by the user)
/// move to the current defaults; anything the user changed stays. True when something moved.
pub fn migrate(c: &mut LimitsCfg) -> bool {
    let mut moved = false;
    let new = Limits::default();
    let mut lim = |l: &mut Limits| {
        // 0.1.63 and earlier: 4 GB, 512 tasks, 2 GB work disk, 1 GiB /tmp.
        if l.memory_gb == 4.0 && l.tasks == 512 && l.work_disk_gb == 2.0 && l.tmp_mb == 1024 {
            l.memory_gb = new.memory_gb;
            l.tasks = new.tasks;
            l.work_disk_gb = new.work_disk_gb;
            l.tmp_mb = new.tmp_mb;
            moved = true;
        }
    };
    lim(&mut c.default);
    for w in c.windows.iter_mut() {
        lim(&mut w.limits);
    }
    let d = LocalBudget::default();
    let b = &mut c.local;
    if b.worker_cpu_s == 600 {
        b.worker_cpu_s = d.worker_cpu_s;
        moved = true;
    }
    if b.bash_default_ms == 120_000 && b.bash_max_ms == 300_000 {
        b.bash_default_ms = d.bash_default_ms;
        b.bash_max_ms = d.bash_max_ms;
        moved = true;
    }
    if b.analysis == (Budget { wall_s: 90, cpu_s: 90, cores: 1.0, ram_mb: 1024 }) {
        b.analysis = d.analysis;
        moved = true;
    }
    moved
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
    validate_local(&c.local)?;
    validate_adaptive(&c.adaptive)?;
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

/// systemd properties for the scope. At MemoryMax the OOM killer picks the largest process,
/// normally the runaway python job rather than claude. `OOMPolicy=continue` (F1): the user
/// manager's default `stop` would end the whole scope, claude included, when one python child
/// is OOM-killed; with `continue` only the victim dies and claude reports the failure.
/// No per-scope `MemoryHigh` (F11, probed 2026-11-29): with swap off, a process growing past
/// memory.high is throttled in D state indefinitely instead of reaching MemoryMax and being
/// OOM-killed (a 1 GB allocation in a 512 MiB scope with MemoryHigh at 92% hung for minutes;
/// without it the child died at once and the parent saw 137). The squeeze lives on the slice,
/// where the adaptive controller keeps it short (clamp, then evict).
pub fn scope_props(l: &Limits) -> Vec<String> {
    let max = mem_bytes(l.memory_gb);
    vec![
        format!("CPUQuota={}%", (l.cpus * 100.0).round() as u64),
        "CPUWeight=20".into(),
        format!("MemoryMax={max}"),
        "MemorySwapMax=0".into(),
        format!("TasksMax={}", l.tasks),
        "OOMPolicy=continue".into(),
    ]
}

/// The `systemd-run` prefix for a scope in the harness slice, with `props`.
fn scope_prefix_args(unit: &str, props: &[String]) -> Vec<String> {
    let mut a: Vec<String> = vec!["--user".into(), "--scope".into(), "--quiet".into(), "--collect".into(), format!("--slice={}", paths::hk_slice()), format!("--unit={unit}")];
    for p in props {
        a.push("-p".into());
        a.push(p.clone());
    }
    a
}

/// Wrap a command in a limited scope inside the harness slice:
/// `systemd-run --user --scope --slice=hk.slice … -- choom -n 1000 -- nice -n 10 <cmd>`.
/// `choom` sets `oom_score_adj=1000` on everything in the jail (F4: scopes reject
/// `OOMScoreAdjust=`), so a global OOM takes harness work before the user's apps. There is no
/// `ionice`: the io controller is not delegated to the user manager here (F7).
pub fn wrap(unit: &str, l: &Limits, prog: &str, args: &[String]) -> (String, Vec<String>) {
    let mut a = scope_prefix_args(unit, &scope_props(l));
    a.extend(["--".into(), "choom".into(), "-n".into(), "1000".into(), "--".into(), "nice".into(), "-n".into(), "10".into(), prog.into()]);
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
    let mut last_adj: Option<i32> = None;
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
            let slice = paths::hk_slice();
            let slice_ok = m["ControlGroup"].split('/').any(|seg| seg == slice);
            if !slice_ok {
                bail!("scope {unit} is not in the harness slice {slice} (cgroup {})", m["ControlGroup"]);
            }
            // choom runs right after systemd-run moves itself into the scope: retry until the
            // exec chain has reached it (a few ms), fail closed after the wait.
            let adj = scope_pids(&cg).first().and_then(|p| oom_score_adj(*p));
            if cpu_ok && mem_ok && pids_ok && adj == Some(1000) {
                return Ok(());
            }
            if cpu_ok && mem_ok && pids_ok {
                last_adj = adj;
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                continue;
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
    if last_adj.is_some() {
        bail!("scope {unit}: oom_score_adj is {:?}, not 1000 (choom did not apply)", last_adj);
    }
    bail!("scope {unit} did not appear; cgroup limits unavailable")
}

/// `oom_score_adj` of a pid (host view).
pub fn oom_score_adj(pid: u32) -> Option<i32> {
    std::fs::read_to_string(format!("/proc/{pid}/oom_score_adj")).ok()?.trim().parse().ok()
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
/// The budgets are facts the code enforces (Bash timeout, CPU-seconds watchdog), not rules.
pub fn brief_line(name: &str, l: &Limits) -> String {
    let b = load().map(|c| c.local).unwrap_or_default();
    format!(
        "LOCAL LIMITS (profile '{name}', enforced by the kernel; exceeding them kills the process): up to {} CPU cores and {} GB RAM, shared by all local workers (your tools included), GPU {}, work/ ≤ {} GB. Local is light: checks are smoke-only with 1 worker, ≤ {} min per command and ≤ {} CPU-min per run (over that, your processes are killed). Full verification and heavy training run in Kaggle kernels. The harness may slow local work down while the user is busy.",
        l.cpus,
        l.memory_gb,
        if l.gpu && crate::adaptive::gpu_held() {
            "off for this run (the user is using it)".into()
        } else if l.gpu {
            match l.gpu_mem_mb {
                Some(m) => format!("on (≤ {m} MiB VRAM)"),
                None => "on".into(),
            }
        } else {
            "off".into()
        },
        l.work_disk_gb,
        b.bash_max_ms / 60_000,
        b.worker_cpu_s / 60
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

// ---------- local is light: job classes, budgets, the download policy ----------

/// What a local helper job is. Every local job declares one; the budget is enforced by systemd
/// and the kernel (RuntimeMaxSec, CPUQuota, MemoryMax, RLIMIT_CPU), never by the job itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum JobClass {
    /// AST parsing of a solution (lint, family, outline, provenance).
    Ast,
    /// sha / datasha.
    Hash,
    /// Zip assembly and the evaluator's file rules on the exact upload bytes.
    Assemble,
    /// The researcher's `analysis_run` on the sample.
    Analysis,
    /// Never local: routed to the Kaggle verify kernel.
    Verify,
    /// Never local: the ingest kernel extracts public outputs.
    Extract,
    /// Never local: training runs in build kernels.
    Train,
}

impl JobClass {
    pub fn name(&self) -> &'static str {
        match self {
            JobClass::Ast => "Ast",
            JobClass::Hash => "Hash",
            JobClass::Assemble => "Assemble",
            JobClass::Analysis => "Analysis",
            JobClass::Verify => "Verify",
            JobClass::Extract => "Extract",
            JobClass::Train => "Train",
        }
    }

    /// Classes that are refused before spawning (local is light).
    pub fn never_local(&self) -> bool {
        matches!(self, JobClass::Verify | JobClass::Extract | JobClass::Train)
    }

    /// The class of an `objective_tool.py` sub-command (None = unknown, refused).
    pub fn of_tool(cmd: &str) -> Option<JobClass> {
        Some(match cmd {
            "verify" => JobClass::Verify,
            "extract" => JobClass::Extract,
            "train" | "build" => JobClass::Train,
            "sha" | "datasha" | "unpack" => JobClass::Hash,
            "assemble" => JobClass::Assemble,
            _ => return None,
        })
    }
}

/// One class's budget.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
pub struct Budget {
    pub wall_s: u64,
    pub cpu_s: u64,
    pub cores: f64,
    pub ram_mb: u64,
}

/// `limits.json` → `local` (hidden from the jail like the rest of the file).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct LocalBudget {
    pub ast: Budget,
    pub hash: Budget,
    pub assemble: Budget,
    pub analysis: Budget,
    /// Worker Bash tool: default and maximum timeout per command (pinned in settings.json).
    pub bash_default_ms: u64,
    pub bash_max_ms: u64,
    /// CPU-seconds per worker run, summed over the worker's processes except claude itself.
    pub worker_cpu_s: u64,
    /// Download caps.
    pub comp_mirror_total_mb: u64,
    pub artifact_mb: u64,
    pub public_output_mb: u64,
    pub kernel_output_mb: u64,
    pub paper_mb: u64,
    /// Free disk on the harness home's filesystem must stay above max(gb, pct %) after a download.
    pub free_floor_gb: f64,
    pub free_floor_pct: f64,
    /// The harness home is held at or under this size.
    pub home_cap_gb: f64,
}

impl Default for LocalBudget {
    fn default() -> Self {
        LocalBudget {
            ast: Budget { wall_s: 30, cpu_s: 20, cores: 1.0, ram_mb: 512 },
            hash: Budget { wall_s: 120, cpu_s: 60, cores: 1.0, ram_mb: 512 },
            assemble: Budget { wall_s: 300, cpu_s: 120, cores: 1.0, ram_mb: 1024 },
            analysis: Budget { wall_s: 600, cpu_s: 1200, cores: 2.0, ram_mb: 4096 },
            bash_default_ms: 600_000,
            bash_max_ms: 3 * 3600 * 1000,
            worker_cpu_s: 8 * 3600,
            comp_mirror_total_mb: 200,
            artifact_mb: 100,
            public_output_mb: 100,
            kernel_output_mb: 50,
            paper_mb: 30,
            free_floor_gb: 10.0,
            free_floor_pct: 10.0,
            home_cap_gb: 5.0,
        }
    }
}

impl LocalBudget {
    /// The budget of a class that may run locally (None for the never-local ones).
    pub fn budget(&self, c: JobClass) -> Option<Budget> {
        match c {
            JobClass::Ast => Some(self.ast),
            JobClass::Hash => Some(self.hash),
            JobClass::Assemble => Some(self.assemble),
            JobClass::Analysis => Some(self.analysis),
            JobClass::Verify | JobClass::Extract | JobClass::Train => None,
        }
    }
}

/// Upper bound accepted for `bash_max_ms` in limits.json (24 h).
pub const BASH_MAX_MS_CEILING: u64 = 24 * 3600 * 1000;

fn validate_local(b: &LocalBudget) -> Result<()> {
    for (n, x) in [("ast", b.ast), ("hash", b.hash), ("assemble", b.assemble), ("analysis", b.analysis)] {
        if x.wall_s == 0 || x.cpu_s == 0 || x.ram_mb < 64 || !(0.1..=4.0).contains(&x.cores) {
            bail!("local.{n}: wall_s and cpu_s must be positive, ram_mb >= 64, cores 0.1..4");
        }
    }
    if b.bash_default_ms == 0 || b.bash_max_ms < b.bash_default_ms || b.bash_max_ms > BASH_MAX_MS_CEILING {
        bail!("local: need 0 < bash_default_ms <= bash_max_ms <= {BASH_MAX_MS_CEILING}");
    }
    if b.worker_cpu_s < 30 {
        bail!("local.worker_cpu_s must be at least 30");
    }
    if b.free_floor_gb < 0.0 || !(0.0..=90.0).contains(&b.free_floor_pct) || b.home_cap_gb <= 0.0 {
        bail!("local: free_floor_gb >= 0, free_floor_pct 0..90, home_cap_gb > 0");
    }
    Ok(())
}

/// The refusal for a never-local class (no process is spawned).
pub fn refusal(c: JobClass, what: &str) -> String {
    format!("{what} is not run locally (local is light: {} jobs are never local): route it through the Kaggle verify kernel (objstep verify / reverify / ingest)", c.name())
}

/// Do helper jobs get their own systemd scope? Always in the service; tests opt in with
/// `HK_TEST_SCOPES=1` (otherwise they run under `prlimit` only, which needs no user manager).
pub fn helper_scopes() -> bool {
    if cfg!(test) {
        std::env::var_os("HK_TEST_SCOPES").is_some()
    } else {
        true
    }
}

/// argv for a local helper job of `class`: a scope in the harness slice with
/// `RuntimeMaxSec=<wall>`, `CPUQuota=<cores>`, `MemoryMax=<ram>`, `OOMPolicy=continue`, then
/// `choom -n 1000`, `prlimit --cpu=<cpu_s>` (RLIMIT_CPU: SIGXCPU, then SIGKILL; children
/// inherit it) and `nice`. A never-local class is an error before anything is spawned.
pub fn wrap_job(class: JobClass, b: &LocalBudget, prog: &str, args: &[String]) -> Result<(String, Vec<String>)> {
    wrap_job_scoped(class, b, prog, args, helper_scopes())
}

/// [`wrap_job`] with the scope choice explicit (`scoped` = false: `prlimit` only).
pub fn wrap_job_scoped(class: JobClass, b: &LocalBudget, prog: &str, args: &[String], scoped: bool) -> Result<(String, Vec<String>)> {
    let Some(bg) = b.budget(class) else { bail!("{}", refusal(class, &format!("a {} job", class.name()))) };
    let mut inner: Vec<String> = vec!["prlimit".into(), format!("--cpu={}:{}", bg.cpu_s, bg.cpu_s + 5), "--".into(), "nice".into(), "-n".into(), "10".into(), prog.into()];
    inner.extend(args.iter().cloned());
    if !scoped {
        let prog = inner.remove(0);
        return Ok((prog, inner));
    }
    let unit = unit_name(&format!("job-{}", class.name().to_ascii_lowercase()));
    let max = bg.ram_mb * 1024 * 1024;
    let props = vec![
        format!("RuntimeMaxSec={}", bg.wall_s),
        format!("CPUQuota={}%", (bg.cores * 100.0).round() as u64),
        "CPUWeight=20".into(),
        format!("MemoryMax={max}"),
        "MemorySwapMax=0".into(),
        "TasksMax=128".into(),
        "OOMPolicy=continue".into(),
    ];
    let mut a = scope_prefix_args(&unit, &props);
    a.extend(["--".into(), "choom".into(), "-n".into(), "1000".into(), "--".into()]);
    a.extend(inner);
    Ok(("systemd-run".into(), a))
}

/// A `std::process::Command` for a local helper job (see [`wrap_job`]).
pub fn job_command(class: JobClass, prog: &str, args: &[String]) -> Result<std::process::Command> {
    let b = load().map(|c| c.local).unwrap_or_default();
    let (p, a) = wrap_job(class, &b, prog, args)?;
    let mut c = std::process::Command::new(p);
    c.args(a);
    for (k, v) in thread_caps(class, &b) {
        c.env(k, v);
    }
    Ok(c)
}

/// The tokio form of [`job_command`].
pub fn job_command_async(class: JobClass, prog: &str, args: &[String]) -> Result<Command> {
    let b = load().map(|c| c.local).unwrap_or_default();
    let (p, a) = wrap_job(class, &b, prog, args)?;
    let mut c = Command::new(p);
    c.args(a);
    for (k, v) in thread_caps(class, &b) {
        c.env(k, v);
    }
    Ok(c)
}

/// Thread-pool sizes for a local helper: its budget's cores (at least 1). numpy/scipy/sklearn
/// otherwise start one BLAS/OpenMP thread per machine core in every process; with a few helpers
/// at once that oversubscribes the CPU (measured on a 2-core runner: six kit runs took 890 s
/// each, 20 s capped). Local compute stays light, as the budgets intend.
pub fn thread_caps(class: JobClass, b: &LocalBudget) -> Vec<(&'static str, String)> {
    let n = b.budget(class).map(|g| g.cores.ceil().max(1.0) as u32).unwrap_or(1).to_string();
    ["OMP_NUM_THREADS", "OPENBLAS_NUM_THREADS", "MKL_NUM_THREADS", "NUMEXPR_NUM_THREADS", "VECLIB_MAXIMUM_THREADS"].into_iter().map(|k| (k, n.clone())).collect()
}

/// Why a helper ended over its budget, if it did (None = it ended on its own). Pure.
/// RuntimeMaxSec sends SIGTERM, RLIMIT_CPU SIGXCPU (then SIGKILL), the memory cap SIGKILL.
pub fn budget_exceeded(class: JobClass, b: &Budget, signal: Option<i32>, elapsed: std::time::Duration) -> Option<String> {
    let sig = signal?;
    let over_wall = elapsed.as_secs_f64() + 1.0 >= b.wall_s as f64;
    let what = match sig {
        24 => format!("{} s of CPU", b.cpu_s),
        15 | 9 if over_wall => format!("{} s wall-clock", b.wall_s),
        9 => format!("{} MB of RAM", b.ram_mb),
        _ => return None,
    };
    Some(format!("exceeded the local {} budget ({what}): run it in a kernel", class.name()))
}

/// Check a finished helper: `Err` naming the budget and the Kaggle route when it was killed.
pub fn check_job(class: JobClass, what: &str, status: &std::process::ExitStatus, elapsed: std::time::Duration) -> Result<()> {
    use std::os::unix::process::ExitStatusExt;
    let b = load().map(|c| c.local).unwrap_or_default();
    let Some(bg) = b.budget(class) else { return Ok(()) };
    if let Some(m) = budget_exceeded(class, &bg, status.signal(), elapsed) {
        bail!("{what} {m}");
    }
    Ok(())
}

// ---------- downloads and disk ----------

/// Free and total bytes of the filesystem holding `p` (statvfs).
pub fn fs_space(p: &Path) -> Option<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt;
    let mut q = p.to_path_buf();
    while !q.exists() {
        q = q.parent()?.to_path_buf();
    }
    let c = std::ffi::CString::new(q.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    let f = st.f_frsize as u64;
    Some((st.f_bavail as u64 * f, st.f_blocks as u64 * f))
}

/// The free-disk floor in bytes for a filesystem of `total` bytes: max(gb, pct %). Pure.
pub fn free_floor(b: &LocalBudget, total: u64) -> u64 {
    let gb = (b.free_floor_gb * 1024.0 * 1024.0 * 1024.0) as u64;
    gb.max((total as f64 * b.free_floor_pct / 100.0) as u64)
}

/// The download decision (pure): `Err(why)` when `expected` bytes would exceed `cap_mb`, leave
/// less than the free-disk floor, or push the harness home past its cap.
pub fn download_ok(b: &LocalBudget, kind: &str, expected: u64, cap_mb: u64, free: u64, total: u64, home_used: u64) -> std::result::Result<(), String> {
    let mb = |x: u64| x as f64 / (1024.0 * 1024.0);
    let gb = |x: u64| x as f64 / (1024.0 * 1024.0 * 1024.0);
    let route = "attach the data to a Kaggle kernel instead (competition_sources / kernel_sources); the kernel reads it in place";
    if expected > cap_mb * 1024 * 1024 {
        return Err(format!("download refused ({kind}): {:.1} MB is over the local {kind} cap of {cap_mb} MB (local is light); {route}", mb(expected)));
    }
    let floor = free_floor(b, total);
    if free < floor.saturating_add(expected) {
        return Err(format!("download refused ({kind}): {:.1} MB would leave {:.1} GB free, under the floor of {:.1} GB; {route}", mb(expected), gb(free.saturating_sub(expected)), gb(floor)));
    }
    let cap = (b.home_cap_gb * 1024.0 * 1024.0 * 1024.0) as u64;
    if home_used.saturating_add(expected) > cap {
        return Err(format!("download refused ({kind}): the harness home would reach {:.2} GB, over its {} GB cap (retention frees old artifacts); {route}", gb(home_used + expected), b.home_cap_gb));
    }
    Ok(())
}

// ---------- the adaptive controller's config (docs/adaptive-compute.md §1.7) ----------

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Adaptive {
    pub enabled: bool,
    /// Headroom always left to the user (GB of MemAvailable).
    pub reserve_gb: f64,
    /// Below this, admissions are held and growth is clamped.
    pub tight_gb: f64,
    /// Below this, all local work is evicted at once.
    pub emergency_gb: f64,
    /// Non-harness logical CPUs in use that make the user "busy", "heavy", "saturated".
    pub busy_cores: f64,
    pub heavy_cores: f64,
    pub saturated_cores: f64,
    /// The slice's CPU quota never goes below this (cores, all workers together).
    pub cpu_floor: f64,
    pub vram_reserve_mb: u64,
    pub helper_freeze_max_s: u64,
}

impl Default for Adaptive {
    fn default() -> Self {
        Adaptive { enabled: true, reserve_gb: 2.0, tight_gb: 3.0, emergency_gb: 0.75, busy_cores: 4.0, heavy_cores: 8.0, saturated_cores: 14.0, cpu_floor: 1.0, vram_reserve_mb: 512, helper_freeze_max_s: 600 }
    }
}

fn validate_adaptive(a: &Adaptive) -> Result<()> {
    if !(a.emergency_gb > 0.0 && a.emergency_gb < a.reserve_gb && a.reserve_gb < a.tight_gb && a.tight_gb <= 1024.0) {
        bail!("adaptive: need 0 < emergency_gb < reserve_gb < tight_gb");
    }
    if a.cpu_floor < 0.5 {
        bail!("adaptive.cpu_floor must be at least 0.5");
    }
    if !(a.busy_cores > 0.0 && a.busy_cores < a.heavy_cores && a.heavy_cores < a.saturated_cores) {
        bail!("adaptive: need 0 < busy_cores < heavy_cores < saturated_cores");
    }
    Ok(())
}

// ---------- the harness slice (all worker and helper scopes) ----------

/// Runtime-only `systemctl --user set-property` (never persisted: `--runtime`, F6, pitfall 2).
pub async fn set_unit_props(unit: &str, props: &[String]) -> Result<()> {
    let st = Command::new("systemctl").args(["--user", "set-property", "--runtime", unit]).args(props).stderr(std::process::Stdio::null()).status().await?;
    if !st.success() {
        bail!("systemctl set-property {unit} failed");
    }
    Ok(())
}

pub async fn freeze(unit: &str) -> Result<()> {
    let st = Command::new("systemctl").args(["--user", "freeze", unit]).stderr(std::process::Stdio::null()).status().await?;
    if !st.success() {
        bail!("systemctl freeze {unit} failed");
    }
    Ok(())
}

/// Ask the kernel to reclaim `bytes` from a cgroup (`memory.reclaim`; page cache only with swap off).
pub fn reclaim(cg: &Path, bytes: u64) -> Result<()> {
    if bytes == 0 {
        return Ok(());
    }
    std::fs::write(cg.join("memory.reclaim"), bytes.to_string()).context("memory.reclaim")
}

/// One key of a flat-keyed cgroup file (`memory.stat`, `memory.events`, `cpu.stat`).
pub fn cg_key(cg: &Path, file: &str, key: &str) -> Option<u64> {
    crate::pressure::parse_flat(&std::fs::read_to_string(cg.join(file)).ok()?, key)
}

/// `memory.events oom_kill` of a scope (a child OOM inside the scope, or an oomd kill).
pub fn mem_events_oom_kill(cg: &Path) -> u64 {
    cg_key(cg, "memory.events", "oom_kill").unwrap_or(0)
}

/// `memory.peak` of a scope (learned admission estimates).
pub fn memory_peak(cg: &Path) -> Option<u64> {
    std::fs::read_to_string(cg.join("memory.peak")).ok()?.trim().parse().ok()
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
        assert!(p.contains(&"OOMPolicy=continue".to_string()));
        let (prog, a) = wrap("hk-x.scope", &l, "bwrap", &["--ro-bind".into()]);
        assert_eq!(prog, "systemd-run");
        assert!(a.contains(&format!("--slice={}", paths::hk_slice())));
        let dd = a.iter().position(|x| x == "--").unwrap();
        assert_eq!(&a[dd + 1..dd + 9], &["choom", "-n", "1000", "--", "nice", "-n", "10", "bwrap"]);
        assert!(!a.iter().any(|x| x == "ionice"));
    }

    #[test]
    fn job_classes_budgets_and_refusals() {
        let b = LocalBudget::default();
        // Never-local classes are refused before anything is spawned.
        for c in [JobClass::Verify, JobClass::Extract, JobClass::Train] {
            let e = wrap_job_scoped(c, &b, "python3", &[], true).unwrap_err().to_string();
            assert!(e.contains("not run locally") && e.contains("Kaggle verify kernel"), "{e}");
        }
        assert_eq!(JobClass::of_tool("verify"), Some(JobClass::Verify));
        assert_eq!(JobClass::of_tool("sha"), Some(JobClass::Hash));
        assert_eq!(JobClass::of_tool("nope"), None);
        // A helper scope: wall-clock, 1 core, RAM, OOMPolicy, in the slice, choom, RLIMIT_CPU.
        let (p, a) = wrap_job_scoped(JobClass::Hash, &b, "python3", &["-I".into()], true).unwrap();
        assert_eq!(p, "systemd-run");
        let j = a.join(" ");
        for want in ["RuntimeMaxSec=120", "CPUQuota=100%", "MemoryMax=536870912", "OOMPolicy=continue", "MemorySwapMax=0", "choom -n 1000 --", "prlimit --cpu=60:65 -- nice -n 10 python3 -I"] {
            assert!(j.contains(want), "{want}: {j}");
        }
        assert!(j.contains(&format!("--slice={}", paths::hk_slice())));
        let (p, a) = wrap_job_scoped(JobClass::Ast, &b, "python3", &[], false).unwrap();
        assert_eq!((p.as_str(), a[0].as_str()), ("prlimit", "--cpu=20:25"));
        // Over-budget is never silent: the message names the budget and the Kaggle route.
        let bg = b.hash;
        let d = std::time::Duration::from_secs;
        assert!(budget_exceeded(JobClass::Hash, &bg, Some(24), d(3)).unwrap().contains("60 s of CPU"));
        assert!(budget_exceeded(JobClass::Hash, &bg, Some(15), d(120)).unwrap().contains("120 s wall-clock"));
        assert!(budget_exceeded(JobClass::Hash, &bg, Some(9), d(5)).unwrap().contains("512 MB of RAM"));
        assert!(budget_exceeded(JobClass::Hash, &bg, Some(9), d(5)).unwrap().contains("run it in a kernel"));
        assert!(budget_exceeded(JobClass::Hash, &bg, None, d(500)).is_none());
        assert!(budget_exceeded(JobClass::Hash, &bg, Some(15), d(5)).is_none(), "a plain SIGTERM early is not the budget");
        // Defaults round-trip and older files without the blocks load.
        let c: LimitsCfg = serde_json::from_str(r#"{"default":{"cpus":4.0,"memory_gb":4.0,"gpu":true,"gpu_mem_mb":3072,"tasks":512,"work_disk_gb":2.0,"tmp_mb":1024},"windows":[]}"#).unwrap();
        assert_eq!(c.local, LocalBudget::default());
        assert_eq!(c.adaptive, Adaptive::default());
        let mut bad = LimitsCfg::default();
        bad.adaptive.reserve_gb = 5.0;
        assert!(validate(&bad).is_err(), "emergency < reserve < tight");
        let mut bad = LimitsCfg::default();
        bad.local.bash_max_ms = BASH_MAX_MS_CEILING + 1;
        assert!(validate(&bad).is_err());
        let mut bad = LimitsCfg::default();
        bad.local.bash_default_ms = bad.local.bash_max_ms + 1;
        assert!(validate(&bad).is_err());
        // Agents are not handicapped: long commands, a whole worker run of CPU, a real analysis budget.
        let d = LocalBudget::default();
        assert_eq!((d.bash_default_ms, d.bash_max_ms, d.worker_cpu_s), (600_000, 10_800_000, 28_800));
        assert_eq!(d.analysis, Budget { wall_s: 600, cpu_s: 1200, cores: 2.0, ram_mb: 4096 });
        assert!(validate(&LimitsCfg::default()).is_ok());
        // Default cgroup: RAM is max(4 GB, half the machine), bigger disk, /tmp and tasks.
        let gib = 1024u64 * 1024 * 1024;
        assert_eq!(default_memory_gb_for(None), 4.0);
        assert_eq!(default_memory_gb_for(Some(6 * gib)), 4.0);
        assert_eq!(default_memory_gb_for(Some(16 * gib)), 8.0);
        assert_eq!(default_memory_gb_for(Some(15 * gib)), 7.5);
        let l = Limits::default();
        assert!(l.memory_gb >= 4.0);
        assert_eq!((l.tasks, l.work_disk_gb, l.tmp_mb), (2048, 8.0, 4096));
    }

    /// RLIMIT_CPU really ends a CPU burner, reported as the local budget (no systemd needed).
    #[test]
    fn helper_over_its_cpu_budget_is_killed_and_named() {
        let b = LocalBudget { hash: Budget { wall_s: 30, cpu_s: 1, cores: 1.0, ram_mb: 256 }, ..Default::default() };
        let (p, a) = wrap_job_scoped(JobClass::Hash, &b, "python3", &["-c".into(), "while True: pass".into()], false).unwrap();
        let t0 = std::time::Instant::now();
        let st = std::process::Command::new(p).args(a).status().unwrap();
        use std::os::unix::process::ExitStatusExt;
        let m = budget_exceeded(JobClass::Hash, &b.hash, st.signal(), t0.elapsed()).expect("killed by RLIMIT_CPU");
        assert!(m.contains("1 s of CPU") && m.contains("kernel"), "{m}");
        assert!(t0.elapsed() < std::time::Duration::from_secs(20));
    }

    /// A real helper scope (throwaway, in the test slice): RuntimeMaxSec ends it. Skipped when
    /// there is no user manager (CI containers).
    #[test]
    fn helper_scope_runtime_max_sec_is_enforced() {
        if !crate::testenv::user_scopes_work() {
            return crate::testenv::skip("helper_scope_runtime_max_sec_is_enforced", "no user systemd manager");
        }
        let b = LocalBudget { hash: Budget { wall_s: 2, cpu_s: 30, cores: 1.0, ram_mb: 256 }, ..Default::default() };
        let (p, a) = wrap_job_scoped(JobClass::Hash, &b, "sleep", &["8".into()], true).unwrap();
        let t0 = std::time::Instant::now();
        let st = std::process::Command::new(p).args(a).status().unwrap();
        use std::os::unix::process::ExitStatusExt;
        let el = t0.elapsed();
        assert!(el < std::time::Duration::from_secs(7), "{el:?}");
        let m = budget_exceeded(JobClass::Hash, &b.hash, st.signal(), el).expect("ended by RuntimeMaxSec");
        assert!(m.contains("2 s wall-clock"), "{m}");
        let _ = std::process::Command::new("systemctl").args(["--user", "stop", &paths::hk_slice()]).status();
    }

    #[test]
    fn download_gate_caps_floor_and_home() {
        let b = LocalBudget::default();
        let mb = 1024 * 1024u64;
        let gb = 1024 * mb;
        let total = 500 * gb;
        // gq's mirror: 155 MB of 200, 48 GB free on this laptop's 243 GB disk (floor 24.3 GB).
        assert!(download_ok(&b, "comp_mirror", 155 * mb, 200, 48 * gb, 243 * gb, 563 * mb).is_ok());
        let e = download_ok(&b, "artifact", 150 * mb, 100, 50 * gb, total, 0).unwrap_err();
        assert!(e.contains("over the local artifact cap of 100 MB") && e.contains("attach the data to a Kaggle kernel"), "{e}");
        // The floor is max(10 GB, 10 %): 50 GB on a 500 GB disk.
        assert_eq!(free_floor(&b, total), 50 * gb);
        let e = download_ok(&b, "artifact", 50 * mb, 100, 50 * gb, total, 0).unwrap_err();
        assert!(e.contains("under the floor"), "{e}");
        assert!(download_ok(&b, "artifact", 50 * mb, 100, 12 * gb, 60 * gb, 0).is_ok(), "10 GB floor on a small disk");
        let e = download_ok(&b, "artifact", 50 * mb, 100, 100 * gb, total, 5 * gb).unwrap_err();
        assert!(e.contains("5 GB cap"), "{e}");
        assert!(fs_space(std::path::Path::new("/tmp/does/not/exist/yet")).map(|(f, t)| f <= t).unwrap_or(false));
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

    #[test]
    fn old_shipped_defaults_migrate_and_user_values_stay() {
        let old = Limits { cpus: 4.0, memory_gb: 4.0, gpu: true, gpu_mem_mb: Some(3072), tasks: 512, work_disk_gb: 2.0, tmp_mb: 1024 };
        let mut c = LimitsCfg { default: old.clone(), ..Default::default() };
        c.local.worker_cpu_s = 600;
        c.local.bash_default_ms = 120_000;
        c.local.bash_max_ms = 300_000;
        c.local.analysis = Budget { wall_s: 90, cpu_s: 90, cores: 1.0, ram_mb: 1024 };
        assert!(migrate(&mut c));
        let d = Limits::default();
        assert_eq!((c.default.tasks, c.default.work_disk_gb, c.default.tmp_mb, c.default.memory_gb), (d.tasks, d.work_disk_gb, d.tmp_mb, d.memory_gb));
        assert_eq!(c.local, LocalBudget::default());
        assert!(!migrate(&mut c), "a second pass moves nothing");
        // A user's own value is never touched.
        let mut u = LimitsCfg { default: Limits { tasks: 300, ..old }, ..Default::default() };
        u.local.worker_cpu_s = 1200;
        assert!(!migrate(&mut u));
        assert_eq!((u.default.tasks, u.default.memory_gb, u.local.worker_cpu_s), (300, 4.0, 1200));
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

    // F1: a child's OOM inside a scope must leave its parent (claude, in a worker) alive.
    let unit = unit_name("canary-oom");
    let small = Limits { memory_gb: 0.5, ..l.clone() };
    let script = "python3 -c 'b = bytearray(1024 * 1024 * 1024)\nfor j in range(0, len(b), 4096): b[j] = 1'; echo parent-alive $?".to_string();
    let (prog, args) = wrap(&unit, &small, "sh", &["-c".into(), script]);
    let out = Command::new(&prog).args(&args).output().await.context("spawn OOM canary")?;
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let parent_ok = text.contains("parent-alive 137");
    report.push(format!("OOM: a child over a 0.5 GB scope cap → {}", if parent_ok { "child killed, parent alive (OOMPolicy=continue)" } else { "PARENT KILLED TOO" }));
    stop(&unit).await;

    // GPU visibility is a property of the jail: report what the jail would expose.
    report.push(format!(
        "GPU: {} ({} device nodes would be exposed)",
        if l.gpu { "allowed" } else { "hidden" },
        if l.gpu { gpu_devices().len() } else { 0 }
    ));
    if !ok_cpu || survived || !parent_ok {
        bail!("limits canary FAILED:\n{}", report.join("\n"));
    }
    Ok(report.join("\n"))
}
