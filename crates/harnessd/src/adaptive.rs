//! The adaptive controller (docs/adaptive-compute.md Part B): within the active limits profile
//! (the ceiling, which caps the *whole harness* through `hk.slice`), measure what the user is
//! using and lower the harness below the ceiling, in cgroups and code, never in a prompt.
//!
//! - [`decide`] is pure: thresholds, hysteresis, cooldowns and floors, all unit-tested.
//! - [`Actuate`] performs its [`Action`]s (`systemctl --user set-property --runtime`, `freeze`,
//!   `memory.reclaim`, evictions); tests record them instead.
//! - [`task`] samples every 2 s (plus a PSI trigger) only while local workers run, and parks on
//!   a `Notify` when the harness is idle: no ticks, no fds, no wake-ups.
//!
//! CPU pressure only ever slows workers down (the slice's CPU quota; `CPUWeight=idle` always).
//! Memory pressure holds admissions, clamps growth, then evicts the youngest (or fastest
//! growing) worker: freeze → checkpoint → kill → requeue, never a failure. Kaggle kernels are
//! never touched: only local scopes register here.

use crate::limits::{self, Adaptive, Limits};
use crate::pressure::{self, Raw, Roots, Sample, GIB, MIB};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// What kind of local job a scope runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    #[default]
    Claude,
    Helper,
}

/// The controller's view of one running local scope.
#[derive(Clone, Debug, Default)]
pub struct JobView {
    pub unit: String,
    pub kind: Kind,
    /// Start time (controller clock, seconds).
    pub started: f64,
    pub mem: u64,
    /// `memory.current` about 60 s ago (fast-grower detection).
    pub mem_60s_ago: u64,
    /// Page cache (`memory.stat file`).
    pub file_bytes: u64,
    pub vram_mb: u64,
    pub gpu: bool,
}

/// The ceiling: the active profile, the whole harness's share.
#[derive(Clone, Debug, PartialEq)]
pub struct Ceiling {
    pub name: String,
    pub cpus: f64,
    pub mem: u64,
    pub gpu: bool,
    pub vram_mb: Option<u64>,
    /// Logical CPUs of the machine.
    pub ncpu: f64,
}

impl Ceiling {
    pub fn from_limits(name: &str, l: &Limits, ncpu: f64) -> Ceiling {
        Ceiling { name: name.into(), cpus: l.cpus, mem: (l.memory_gb * GIB as f64) as u64, gpu: l.gpu, vram_mb: l.gpu_mem_mb, ncpu }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// `CPUWeight=idle` on the slice (tier 1, applied once per activation).
    SliceIdle,
    /// The slice's CPU quota, cores (all local work together).
    SliceQuota(f64),
    /// The slice's MemoryMax / MemoryHigh, bytes.
    SliceMemory { max: u64, high: u64 },
    /// `memory.reclaim` on a scope (page cache only, swap is off).
    Reclaim { unit: String, bytes: u64 },
    /// freeze → mark preempted → kill → requeue from a checkpoint.
    Evict { unit: String, reason: String },
}

/// Controller state. Times are seconds on the controller's clock.
#[derive(Clone, Debug, Default)]
pub struct CtlState {
    /// CPU level C0..C3 and memory level M0..M3.
    pub cpu: u8,
    pub mem: u8,
    pub since: f64,
    pub c1_n: u32,
    pub c2_since: Option<f64>,
    pub c3_since: Option<f64>,
    pub cpu_calm_since: Option<f64>,
    pub mem_calm_since: Option<f64>,
    pub full2_n: u32,
    /// When M1 (the growth clamp) began.
    pub m1_since: Option<f64>,
    /// Applied slice values (0 = not applied since activation).
    pub idle_applied: bool,
    pub quota: f64,
    pub quota_at: f64,
    pub mem_max: u64,
    pub mem_high: u64,
    pub mem_at: f64,
    pub reclaimed: bool,
    pub last_evict: Option<f64>,
    pub evictions: Vec<f64>,
    pub evicting: BTreeSet<String>,
    pub hold_only_until: Option<f64>,
    /// Set once when the hold-only guard starts (the task notifies and clears it).
    pub hold_only_new: bool,
    pub last_admit: Option<f64>,
    /// The harness is above a lowered ceiling (hold, clamp growth).
    pub over_ceiling: bool,
    pub gpu_user_n: u32,
    pub gpu_free_n: u32,
    pub gpu_held: bool,
    pub user_vram_mb: u64,
    /// Why the current level (for the app's line).
    pub reason: String,
}

const STEP_CALM_S: f64 = 30.0;
const MEM_CALM_S: f64 = 60.0;
const EVICT_COOLDOWN_S: f64 = 20.0;
const MARGIN: u64 = limits::MEM_MARGIN_BYTES;

fn round_half(x: f64) -> f64 {
    (x * 2.0).floor() / 2.0
}

fn gb(x: u64) -> f64 {
    x as f64 / GIB as f64
}

/// The victim of one eviction: helpers first (cheap to rerun), then a scope that grew by
/// ≥ 512 MiB in the last 60 s (the cause), then the youngest claude worker (least sunk work);
/// ties go to the largest `memory.current`. Pure.
pub fn victim<'a>(jobs: &'a [JobView], skip: &BTreeSet<String>) -> Option<&'a JobView> {
    let live: Vec<&JobView> = jobs.iter().filter(|j| !skip.contains(&j.unit)).collect();
    let by_mem = |v: Vec<&'a JobView>| v.into_iter().max_by(|a, b| a.mem.cmp(&b.mem));
    if let Some(h) = by_mem(live.iter().copied().filter(|j| j.kind == Kind::Helper).collect()) {
        return Some(h);
    }
    if let Some(g) = by_mem(live.iter().copied().filter(|j| j.mem >= j.mem_60s_ago + 512 * MIB).collect()) {
        return Some(g);
    }
    live.into_iter().max_by(|a, b| a.started.partial_cmp(&b.started).unwrap_or(std::cmp::Ordering::Equal).then(a.mem.cmp(&b.mem)))
}

/// One controller step. Pure: all thresholds, hysteresis, cooldowns and floors live here.
pub fn decide(st: &CtlState, s: &Sample, c: &Ceiling, jobs: &[JobView], cfg: &Adaptive, now: f64) -> (CtlState, Vec<Action>) {
    let mut n = st.clone();
    let mut acts = vec![];
    let units: BTreeSet<String> = jobs.iter().map(|j| j.unit.clone()).collect();
    n.evicting.retain(|u| units.contains(u));
    n.evictions.retain(|t| now - t < 3600.0);
    if n.hold_only_until.map(|t| now >= t).unwrap_or(false) {
        n.hold_only_until = None;
    }
    if !n.idle_applied {
        acts.push(Action::SliceIdle);
        n.idle_applied = true;
    }
    let floor = cfg.cpu_floor.min(c.cpus);

    // ---------- CPU ladder (slows down, never kills) ----------
    let c1 = s.user_cores >= cfg.busy_cores || s.user_cpu_psi >= 20.0;
    let c2 = s.user_cores >= cfg.heavy_cores || s.user_cpu_psi >= 40.0;
    let c3 = s.user_cores >= cfg.saturated_cores || s.user_cpu_psi >= 60.0;
    n.c1_n = if c1 { st.c1_n + 1 } else { 0 };
    n.c2_since = if c2 { st.c2_since.or(Some(now)) } else { None };
    n.c3_since = if c3 { st.c3_since.or(Some(now)) } else { None };
    let target = if n.c3_since.map(|t| now - t >= 20.0).unwrap_or(false) {
        3
    } else if n.c2_since.map(|t| now - t >= 10.0).unwrap_or(false) {
        2
    } else if n.c1_n >= 2 {
        1
    } else {
        0
    };
    let old_cpu = st.cpu;
    if target > n.cpu {
        n.cpu = target;
        n.cpu_calm_since = None;
    } else if target < n.cpu {
        // One level down per 30 s of calm, calm relative to the level held.
        let calm = match n.cpu {
            1 => s.user_cores < cfg.busy_cores / 2.0 && s.user_cpu_psi < 5.0,
            2 => !c1,
            _ => !c2,
        };
        if calm {
            let since = *n.cpu_calm_since.get_or_insert(now);
            if now - since >= STEP_CALM_S {
                n.cpu -= 1;
                n.cpu_calm_since = Some(now);
            }
        } else {
            n.cpu_calm_since = None;
        }
    } else {
        n.cpu_calm_since = None;
    }
    let spare = c.ncpu - s.user_cores - 2.0;
    let want = match n.cpu {
        0 => c.cpus,
        1 => round_half(spare.clamp(1.0, c.cpus.max(1.0))).min(c.cpus),
        2 => round_half(spare.max(1.0)).min(c.cpus),
        _ => floor,
    }
    .max(floor)
    .min(c.cpus);
    let q = if n.quota <= 0.0 || n.quota > c.cpus + 1e-9 || n.cpu > old_cpu {
        // First apply, a lowered ceiling, or a level just entered: at once.
        (want - n.quota).abs() > 1e-9
    } else if want < n.quota {
        n.quota - want >= 1.0 && now - n.quota_at >= STEP_CALM_S
    } else if want > n.quota {
        now - n.quota_at >= STEP_CALM_S
    } else {
        false
    };
    if q {
        let up = want > n.quota && n.quota > 0.0 && n.cpu <= old_cpu;
        let v = if up { want.min(n.quota + 2.0) } else { want };
        n.quota = v;
        n.quota_at = now;
        acts.push(Action::SliceQuota(v));
    }

    // ---------- memory ladder (the crash guard) ----------
    let r = (cfg.reserve_gb * GIB as f64) as u64;
    let tight = (cfg.tight_gb * GIB as f64) as u64;
    let emerg = (cfg.emergency_gb * GIB as f64) as u64;
    n.full2_n = if s.user_mem_full >= 2.0 { st.full2_n + 1 } else { 0 };
    // The host `full` trigger also counts the harness's own stalls (a new worker faulting in
    // with swap full), so a burst is the user's emergency only when their own cgroups stalled
    // in the same interval or memory is actually short. Seen live: a burst with 4.6 GB free
    // and zero user stall evicted the worker that had just started.
    let burst = s.full_burst && (s.user_mem_full >= 1.0 || s.mem_avail < r);
    let m3 = s.mem_avail < emerg || s.user_mem_full >= 10.0 || burst;
    let m2 = s.mem_avail < r || n.full2_n >= 2 || s.user_mem_some >= 15.0;
    let m1 = s.mem_avail < tight || s.user_mem_some >= 5.0;
    let mtarget = if m3 { 3 } else if m2 { 2 } else if m1 { 1 } else { 0 };
    let old_mem = st.mem;
    if mtarget >= 2 {
        n.mem = mtarget;
        n.mem_calm_since = None;
    } else if mtarget == 1 || n.mem >= 2 {
        // M2/M3 fall back to M1 rules; M0 rises to M1.
        n.mem = 1;
        n.mem_calm_since = None;
    } else if n.mem == 1 {
        let calm = s.mem_avail >= r + (1.5 * GIB as f64) as u64 && s.user_mem_some < 1.0;
        if calm {
            let since = *n.mem_calm_since.get_or_insert(now);
            if now - since >= MEM_CALM_S {
                n.mem = 0;
                n.mem_calm_since = None;
            }
        } else {
            n.mem_calm_since = None;
        }
    }
    // Slice memory: MemoryMax is the ceiling, never below current use + margin (lowering it
    // under the working set is what turns a squeeze into an OOM kill); MemoryHigh is the squeeze.
    let cur = s.hk_mem;
    let old_max = if n.mem_max == 0 { c.mem.max(cur + MARGIN) } else { n.mem_max };
    let max_gb = limits::soft_mem_gb(gb(c.mem), gb(old_max), Some(cur));
    let max = ((max_gb * GIB as f64).round() as u64).clamp(cur + MARGIN, c.mem.max(cur + MARGIN));
    n.over_ceiling = cur + MARGIN > c.mem;
    let high = if n.mem >= 1 || n.over_ceiling {
        (cur + MARGIN).min(max)
    } else {
        let b = (cur + s.mem_avail).saturating_sub(r);
        b.clamp(cur + MARGIN, c.mem.max(cur + MARGIN)).min(max)
    };
    let entered = n.mem > old_mem;
    let moved = high.abs_diff(n.mem_high) >= 256 * MIB && now - n.mem_at >= 10.0;
    if n.mem_max == 0 || max != n.mem_max || entered || moved {
        n.mem_max = max;
        n.mem_high = high;
        n.mem_at = now;
        acts.push(Action::SliceMemory { max, high });
    }
    if n.mem >= 1 && old_mem == 0 && !n.reclaimed {
        for j in jobs {
            let b = j.file_bytes / 4;
            if b >= MIB {
                acts.push(Action::Reclaim { unit: j.unit.clone(), bytes: b });
            }
        }
        n.reclaimed = true;
    }
    if n.mem == 0 {
        n.reclaimed = false;
    }
    let free_txt = format!("{:.1} GB free", gb(s.mem_avail));
    // The clamp is short by design (pitfall 4, F11): with swap off a scope held at its
    // MemoryHigh stalls instead of shrinking, so a clamp that is still hit after 60 s at M1
    // becomes an eviction, as at M2.
    n.m1_since = if n.mem == 1 { st.m1_since.or(Some(now)) } else { None };
    let clamp_stuck = n.mem == 1 && n.m1_since.map(|t| now - t >= MEM_CALM_S).unwrap_or(false) && cur + 64 * MIB >= n.mem_high;
    let evict = |n: &mut CtlState, acts: &mut Vec<Action>, j: &JobView, why: String| {
        n.evicting.insert(j.unit.clone());
        n.evictions.push(now);
        n.last_evict = Some(now);
        acts.push(Action::Evict { unit: j.unit.clone(), reason: why });
    };
    if n.mem == 3 {
        // Everything local, helpers first, no cooldown.
        let mut order: Vec<&JobView> = jobs.iter().filter(|j| !n.evicting.contains(&j.unit)).collect();
        order.sort_by_key(|j| (j.kind != Kind::Helper, std::cmp::Reverse(j.mem)));
        for j in order {
            evict(&mut n, &mut acts, j, format!("you needed the memory ({free_txt}, emergency)"));
        }
    } else if (n.mem == 2 || clamp_stuck) && n.last_evict.map(|t| now - t >= EVICT_COOLDOWN_S).unwrap_or(true) {
        let skip = n.evicting.clone();
        if let Some(j) = victim(jobs, &skip).cloned() {
            evict(&mut n, &mut acts, &j, format!("you needed the memory ({free_txt}, < {:.1} reserve)", cfg.reserve_gb));
        }
    }

    // ---------- GPU rule ----------
    if let Some(g) = s.gpu {
        n.user_vram_mb = g.user_mb;
        if g.user_mb >= cfg.vram_reserve_mb {
            n.gpu_user_n += 1;
            n.gpu_free_n = 0;
        } else {
            n.gpu_free_n += 1;
            n.gpu_user_n = 0;
        }
        if n.gpu_user_n >= 2 {
            n.gpu_held = true;
        }
        if n.gpu_free_n >= 4 {
            n.gpu_held = false;
        }
        let prof_cap = if c.gpu { c.vram_mb.unwrap_or(g.total_mb) } else { 0 };
        let eff = prof_cap.min(g.total_mb.saturating_sub(g.user_mb + cfg.vram_reserve_mb));
        if n.gpu_held {
            for j in jobs.iter().filter(|j| j.gpu && j.vram_mb > eff && j.vram_mb <= prof_cap) {
                if !n.evicting.contains(&j.unit) {
                    let j = j.clone();
                    evict(&mut n, &mut acts, &j, "GPU needed by you".into());
                }
            }
        }
    }

    // ---------- flap guards ----------
    if n.evictions.len() > 3 && n.hold_only_until.is_none() {
        n.hold_only_until = Some(now + 600.0);
        n.hold_only_new = true;
    }

    if n.cpu != st.cpu || n.mem != st.mem {
        n.since = now;
    }
    n.reason = if n.mem >= 2 {
        format!("memory critical: {free_txt}")
    } else if n.mem == 1 && s.mem_avail < tight {
        format!("memory tight: {free_txt} (needs {:.1})", cfg.tight_gb)
    } else if n.mem == 1 {
        format!("settling after memory pressure ({free_txt}, your stall {:.1} %)", s.user_mem_some)
    } else if n.over_ceiling {
        format!("above the '{}' profile: holding until it shrinks", c.name)
    } else if n.cpu >= 1 {
        format!("you're busy: you use {:.1} of {} cores; harness {:.1} of {}", s.user_cores, c.ncpu, n.quota, c.cpus)
    } else if n.gpu_held {
        "GPU in use by you".into()
    } else {
        String::new()
    };
    (n, acts)
}

/// Why a new job must wait now (None = admit). Pure.
pub fn admission(st: &CtlState, s: &Sample, cfg: &Adaptive, kind: Kind, est: u64, now: f64) -> Option<String> {
    if !cfg.enabled {
        return None;
    }
    if st.hold_only_until.map(|t| now < t).unwrap_or(false) {
        return Some(format!("hold-only for {:.0} min after {} evictions in an hour", (st.hold_only_until.unwrap() - now) / 60.0, st.evictions.len()));
    }
    if st.mem >= 1 {
        return Some(if s.mem_avail < (cfg.tight_gb * GIB as f64) as u64 {
            format!("{:.1} GB RAM free (needs {:.1})", gb(s.mem_avail), cfg.tight_gb)
        } else {
            format!("settling after memory pressure ({:.1} GB free)", gb(s.mem_avail))
        });
    }
    if st.over_ceiling {
        return Some("the harness is above the active profile; waiting for it to shrink".into());
    }
    if st.cpu >= 2 || (kind == Kind::Helper && st.cpu >= 1) {
        return Some(format!("you're busy (you use {:.1} cores)", s.user_cores));
    }
    let recent = st.evictions.iter().filter(|t| now - **t < 600.0).count() as u64;
    let need = (cfg.reserve_gb * GIB as f64) as u64 + recent * GIB + est;
    if s.mem_avail < need {
        return Some(format!("{:.1} GB RAM free (needs {:.1})", gb(s.mem_avail), gb(need)));
    }
    if kind == Kind::Claude {
        let gap = if st.last_evict.map(|t| now - t < 600.0).unwrap_or(false) { 60.0 } else { 10.0 };
        if let Some(t) = st.last_admit {
            if now - t < gap {
                return Some(format!("slow start: one new worker per {gap:.0} s"));
            }
        }
    }
    None
}

/// The p90 of learned `memory.peak`s for a role (0.6 GB before any is known). Pure.
pub fn estimate(peaks: &[u64]) -> u64 {
    if peaks.is_empty() {
        return (0.6 * GIB as f64) as u64;
    }
    let mut v = peaks.to_vec();
    v.sort();
    v[((v.len() as f64 * 0.9).ceil() as usize).saturating_sub(1).min(v.len() - 1)]
}

// ---------------------------------------------------------------- the actuator

/// Performs actions. Tests use a recorder.
pub trait Actuate {
    fn apply<'a>(&'a mut self, a: &'a Action) -> futures_util::future::BoxFuture<'a, anyhow::Result<()>>;
}

/// The real actuator: systemd (runtime-only), cgroup files, the registry's preempt flags.
pub struct SystemdActuator;

impl Actuate for SystemdActuator {
    fn apply<'a>(&'a mut self, a: &'a Action) -> futures_util::future::BoxFuture<'a, anyhow::Result<()>> {
        Box::pin(async move {
            let slice = crate::paths::hk_slice();
            match a {
                Action::SliceIdle => limits::set_unit_props(&slice, &["CPUWeight=idle".to_string()]).await,
                Action::SliceQuota(q) => limits::set_unit_props(&slice, &[format!("CPUQuota={}%", (q * 100.0).round().max(1.0) as u64)]).await,
                Action::SliceMemory { max, high } => limits::set_unit_props(&slice, &[format!("MemoryMax={max}"), format!("MemoryHigh={}", high.min(max)), "MemorySwapMax=0".to_string()]).await,
                Action::Reclaim { unit, bytes } => {
                    let cg = limits::scope_cgroup(unit).await.ok_or_else(|| anyhow::anyhow!("no cgroup for {unit}"))?;
                    limits::reclaim(&cg, *bytes)
                }
                Action::Evict { unit, reason } => evict(unit, reason).await,
            }
        })
    }
}

/// Eviction: freeze (growth stops in ms), mark the job preempted, kill and stop the scope
/// (systemd thaws a unit before stopping it). The engine returns `preempted`; step.rs writes a
/// checkpoint and requeues: never a failure, no debug round.
async fn evict(unit: &str, reason: &str) -> anyhow::Result<()> {
    let _ = limits::freeze(unit).await;
    if let Some(e) = shared().reg.lock().unwrap_or_else(|e| e.into_inner()).get(unit) {
        *e.preempt.lock().unwrap_or_else(|e| e.into_inner()) = Some(reason.to_string());
    }
    limits::stop(unit).await;
    Ok(())
}

/// The competition a run dir belongs to: the component after the last `comps`. Pure.
pub fn comp_of(run_dir: &std::path::Path) -> Option<String> {
    let parts: Vec<String> = run_dir.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    let i = parts.iter().rposition(|c| c == "comps")?;
    parts.get(i + 1).filter(|s| !s.is_empty()).cloned()
}

/// The registered jobs working for `slug`. Pure over the registry.
pub fn units_for_comp(slug: &str) -> Vec<String> {
    shared().reg.lock().unwrap_or_else(|e| e.into_inner()).iter().filter(|(_, e)| e.comp.as_deref() == Some(slug)).map(|(u, _)| u.clone()).collect()
}

/// A pause stops what the competition has running now (agents mid-session included), through
/// the eviction path: each engine returns `preempted`, an experimenter is requeued from its
/// checkpoint, and nothing spends Claude usage after the pause. Returns the stopped units.
pub async fn evict_comp(slug: &str, reason: &str) -> Vec<String> {
    let units = units_for_comp(slug);
    for u in &units {
        let _ = evict(u, reason).await;
    }
    units
}

// ---------------------------------------------------------------- registry, status, admission

struct Entry {
    kind: Kind,
    role: String,
    started: std::time::Instant,
    preempt: Arc<Mutex<Option<String>>>,
    gpu: bool,
    cg: Option<PathBuf>,
    hist: std::collections::VecDeque<(f64, u64)>,
    /// The competition the job works for (`tag_comp`), so a pause can stop it.
    comp: Option<String>,
}

#[derive(Default)]
struct Ctl {
    st: CtlState,
    last: Option<Sample>,
    prev_raw: Option<Raw>,
    peaks: BTreeMap<String, Vec<u64>>,
    throttled_s: f64,
    last_notice: Option<std::time::Instant>,
    hold_since: Option<std::time::Instant>,
    held: u32,
}

struct Shared {
    reg: Mutex<BTreeMap<String, Entry>>,
    ctl: Mutex<Ctl>,
    wake: tokio::sync::Notify,
    ver: tokio::sync::watch::Sender<u64>,
    running: std::sync::atomic::AtomicBool,
    epoch: std::time::Instant,
}

fn shared() -> &'static Shared {
    static S: std::sync::OnceLock<Shared> = std::sync::OnceLock::new();
    S.get_or_init(|| Shared {
        reg: Mutex::new(BTreeMap::new()),
        ctl: Mutex::new(Ctl::default()),
        wake: tokio::sync::Notify::new(),
        ver: tokio::sync::watch::channel(0).0,
        running: std::sync::atomic::AtomicBool::new(false),
        epoch: std::time::Instant::now(),
    })
}

fn clock() -> f64 {
    shared().epoch.elapsed().as_secs_f64()
}

fn bump() {
    shared().ver.send_modify(|v| *v += 1);
}

/// A local scope known to the controller; unregisters on drop.
pub struct Registration {
    unit: String,
    pub preempt: Arc<Mutex<Option<String>>>,
}

impl Registration {
    /// The eviction reason, if the controller preempted this job.
    pub fn preempted(&self) -> Option<String> {
        self.preempt.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Record the competition this job works for, read from its run dir
    /// (`…/comps/<slug>/…`), so pausing that competition stops it (`evict_comp`).
    pub fn tag_comp(&self, run_dir: &std::path::Path) {
        let slug = comp_of(run_dir);
        if let Some(e) = shared().reg.lock().unwrap_or_else(|e| e.into_inner()).get_mut(&self.unit) {
            e.comp = slug;
        }
    }

    /// Learn the job's `memory.peak` (admission estimates per role).
    pub fn finish(&self, peak: Option<u64>) {
        let role = shared().reg.lock().unwrap_or_else(|e| e.into_inner()).get(&self.unit).map(|e| e.role.clone());
        if let (Some(p), Some(role)) = (peak, role) {
            let mut c = shared().ctl.lock().unwrap_or_else(|e| e.into_inner());
            let v = c.peaks.entry(role).or_default();
            v.push(p);
            if v.len() > 50 {
                v.remove(0);
            }
        }
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        shared().reg.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.unit);
        bump();
    }
}

/// Register a running local scope (claude worker or helper) with the controller.
pub fn register(unit: &str, kind: Kind, role: &str, gpu: bool, cg: Option<PathBuf>) -> Registration {
    let preempt: Arc<Mutex<Option<String>>> = Default::default();
    shared().reg.lock().unwrap_or_else(|e| e.into_inner()).insert(
        unit.to_string(),
        Entry { kind, role: role.to_string(), started: std::time::Instant::now(), preempt: preempt.clone(), gpu, cg, hist: Default::default(), comp: None },
    );
    shared().wake.notify_one();
    bump();
    Registration { unit: unit.to_string(), preempt }
}

/// Seconds spent at CPU level ≥ C2 since the service started (deadline extension).
pub fn throttled_secs() -> f64 {
    shared().ctl.lock().unwrap_or_else(|e| e.into_inner()).throttled_s
}

/// New local workers start without the GPU while the user uses it.
pub fn gpu_held() -> bool {
    shared().ctl.lock().unwrap_or_else(|e| e.into_inner()).st.gpu_held
}

/// The admission estimate for a role (all roles' peaks when this one has none yet).
fn est_for(role: &str) -> u64 {
    let c = shared().ctl.lock().unwrap_or_else(|e| e.into_inner());
    match c.peaks.get(role) {
        Some(v) if !v.is_empty() => estimate(v),
        _ => estimate(&c.peaks.values().flatten().copied().collect::<Vec<_>>()),
    }
}

/// A fresh sample for an admission decision (the task's last one when recent).
fn sample_now() -> Sample {
    let now = clock();
    {
        let c = shared().ctl.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(s) = &c.last {
            if now - s.t < 3.0 {
                return s.clone();
            }
        }
    }
    let roots = Roots::real();
    let prev = shared().ctl.lock().unwrap_or_else(|e| e.into_inner()).prev_raw.clone();
    let prev = match prev {
        Some(p) if now - p.t < 30.0 => p,
        _ => {
            let p = pressure::read_raw(&roots, now - 0.25);
            std::thread::sleep(std::time::Duration::from_millis(250));
            p
        }
    };
    let cur = pressure::read_raw(&roots, clock());
    pressure::sample_from(&prev, &cur)
}

/// Wait until a new claude worker may start (tier 3): memory level ≥ M1, CPU ≥ C2, too little
/// free RAM for its learned estimate, the hold-only guard, or slow start make it wait. Wakes on
/// a controller change (a `watch`, never polling) or every 30 s; honours `daemon::stopping()`.
pub async fn admit(kind: Kind, role: &str) -> anyhow::Result<()> {
    let cfg = limits::load().map(|c| c.adaptive).unwrap_or_default();
    if !cfg.enabled || !shared().running.load(std::sync::atomic::Ordering::SeqCst) {
        return Ok(());
    }
    let est = est_for(role);
    let rx = shared().ver.subscribe();
    let check = || {
        let s = sample_now();
        let c = shared().ctl.lock().unwrap_or_else(|e| e.into_inner());
        admission(&c.st, &s, &cfg, kind, est, clock())
    };
    // A daemon tick never waits for admission: holding is "busy, next tick".
    if crate::daemon::in_tick() {
        return match check() {
            Some(reason) => anyhow::bail!("holding new local work ({reason}): {}", crate::daemon::BUSY),
            None => {
                // Slow start counts tick-started workers too.
                if kind == Kind::Claude {
                    shared().ctl.lock().unwrap_or_else(|e| e.into_inner()).st.last_admit = Some(clock());
                    bump();
                }
                Ok(())
            }
        };
    }
    let mut first = true;
    let on_hold = |reason: &str| {
        if !std::mem::replace(&mut first, false) {
            return;
        }
        let mut c = shared().ctl.lock().unwrap_or_else(|e| e.into_inner());
        c.held += 1;
        c.hold_since.get_or_insert_with(std::time::Instant::now);
        if c.st.reason.is_empty() {
            c.st.reason = format!("holding new local work: {reason}");
        }
        drop(c);
        crate::serve::log("INFO", None, &format!("adaptive: holding a new {role} worker: {reason}"));
        shared().wake.notify_one();
        bump();
    };
    let r = wait_admit(rx, check, on_hold, crate::daemon::stopping, std::time::Duration::from_secs(30)).await;
    let mut c = shared().ctl.lock().unwrap_or_else(|e| e.into_inner());
    if !first {
        c.held = c.held.saturating_sub(1);
        if c.held == 0 {
            c.hold_since = None;
        }
    }
    if r.is_ok() && kind == Kind::Claude {
        c.st.last_admit = Some(clock());
    }
    drop(c);
    // The slice is garbage-collected when empty: the task re-applies its properties on
    // activation (pitfall 3).
    shared().wake.notify_one();
    bump();
    r
}

/// The admission wait: `check` says why to wait (None = go); wakes on `rx` changes or every
/// `every`, never spins; `stopping` ends it with an error.
pub async fn wait_admit(mut rx: tokio::sync::watch::Receiver<u64>, check: impl Fn() -> Option<String>, mut on_hold: impl FnMut(&str), stopping: impl Fn() -> bool, every: std::time::Duration) -> anyhow::Result<()> {
    loop {
        if stopping() {
            anyhow::bail!("the supervisor is stopping: no new workers");
        }
        match check() {
            None => return Ok(()),
            Some(reason) => {
                on_hold(&reason);
                let _ = tokio::time::timeout(every, rx.changed()).await;
            }
        }
    }
}

/// Admission for a helper job (run_tool): waits at C1+ or M1+, at most `helper_freeze_max_s`.
pub async fn admit_helper(what: &str) -> bool {
    let cfg = limits::load().map(|c| c.adaptive).unwrap_or_default();
    if !cfg.enabled || !shared().running.load(std::sync::atomic::Ordering::SeqCst) {
        return true;
    }
    let max = std::time::Duration::from_secs(cfg.helper_freeze_max_s);
    tokio::time::timeout(max, admit(Kind::Helper, &format!("helper-{what}"))).await.map(|r| r.is_ok()).unwrap_or(false)
}

// ---------------------------------------------------------------- status and push events

type Sub = Box<dyn Fn(Value) + Send + Sync>;

fn subs() -> &'static Mutex<Vec<Sub>> {
    static S: Mutex<Vec<Sub>> = Mutex::new(Vec::new());
    &S
}

/// Receive `limits.adaptive` payloads (transitions only); the API bus installs one.
pub fn subscribe(f: Sub) {
    subs().lock().unwrap_or_else(|e| e.into_inner()).push(f);
}

fn level_name(cpu: u8, mem: u8) -> (&'static str, &'static str) {
    (["C0 normal", "C1 busy", "C2 heavy", "C3 saturated"][cpu.min(3) as usize], ["M0 normal", "M1 tight", "M2 critical", "M3 emergency"][mem.min(3) as usize])
}

/// The controller's state for `limits.status` (None when it has nothing running and never ran).
pub fn status() -> Option<hk_proto::AdaptiveStatus> {
    let reg = shared().reg.lock().unwrap_or_else(|e| e.into_inner());
    let c = shared().ctl.lock().unwrap_or_else(|e| e.into_inner());
    let cfgall = limits::load().ok()?;
    let (name, l) = limits::active_now(&cfgall);
    let s = c.last.clone().unwrap_or_default();
    let mut eff = l.clone();
    if c.st.quota > 0.0 {
        eff.cpus = c.st.quota.min(l.cpus);
    }
    if c.st.mem_high > 0 {
        eff.memory_gb = ((gb(c.st.mem_high) * 100.0).round() / 100.0).min(l.memory_gb);
    }
    if c.st.gpu_held {
        eff.gpu = false;
    }
    let (cl, ml) = level_name(c.st.cpu, c.st.mem);
    let evicted_now: Vec<String> = c.st.evicting.iter().cloned().collect();
    Some(hk_proto::AdaptiveStatus {
        enabled: cfgall.adaptive.enabled,
        active: shared().running.load(std::sync::atomic::Ordering::SeqCst) && (!reg.is_empty() || c.held > 0),
        cpu_level: cl.into(),
        mem_level: ml.into(),
        gpu_held: c.st.gpu_held,
        reason: c.st.reason.clone(),
        since: (c.st.since > 0.0).then(|| (chrono::Utc::now() - chrono::Duration::milliseconds(((clock() - c.st.since) * 1000.0) as i64)).to_rfc3339()),
        effective: to_proto(&eff),
        ceiling_name: name,
        user_cores: (s.user_cores * 10.0).round() / 10.0,
        mem_avail_gb: (gb(s.mem_avail) * 100.0).round() / 100.0,
        user_mem_psi: (s.user_mem_some * 10.0).round() / 10.0,
        held_admissions: c.held,
        evictions_1h: c.st.evictions.len() as u32,
        frozen: evicted_now,
        line: line(&c.st, c.held, &s, &l),
        local_jobs: reg.len() as u32,
    })
}

fn to_proto(l: &Limits) -> hk_proto::Limits {
    hk_proto::Limits { cpus: l.cpus, memory_gb: l.memory_gb, gpu: l.gpu, gpu_mem_mb: l.gpu_mem_mb, tasks: l.tasks, work_disk_gb: l.work_disk_gb, tmp_mb: l.tmp_mb }
}

/// The one banner line, by priority (empty when the controller is idle).
pub fn line(st: &CtlState, held: u32, s: &Sample, ceil: &Limits) -> String {
    if !st.evicting.is_empty() || st.last_evict.map(|t| clock() - t < 120.0).unwrap_or(false) && st.mem >= 1 {
        return format!("Paused {} local worker(s) to free memory. Requeued, they resume automatically.", st.evicting.len().max(1));
    }
    if st.mem >= 1 || held > 0 && (st.mem >= 1 || st.over_ceiling || st.hold_only_until.is_some()) {
        return format!("Holding new local work: {:.1} GB RAM free (needs {:.1}).", gb(s.mem_avail), limits::load().map(|c| c.adaptive.tight_gb).unwrap_or(3.0));
    }
    if st.cpu >= 1 {
        return format!("Throttled: you're busy. Workers yield CPU (you: {:.1} of {} cores; harness {:.1} of {}).", s.user_cores, s.ncpu, st.quota, ceil.cpus);
    }
    if st.gpu_held {
        return "GPU in use by you. New local runs start without GPU.".into();
    }
    if held > 0 {
        return format!("Holding new local work: {}", st.reason.trim_start_matches("holding new local work: "));
    }
    String::new()
}

/// One line for `hk limits` and `/hk limits`: the live state in the service process, else the
/// last transition from the log (the CLI is another process).
pub fn summary_line() -> String {
    let cfg = limits::load().map(|c| c.adaptive).unwrap_or_default();
    if !cfg.enabled {
        return "adaptive: off (the slice holds the profile total; nothing yields to you)".into();
    }
    let head = format!("adaptive: on (reserve {:.1} GB, busy at {} of your cores)", cfg.reserve_gb, cfg.busy_cores);
    if shared().running.load(std::sync::atomic::Ordering::SeqCst) {
        return match status() {
            Some(s) if !s.line.is_empty() => format!("{head}: {} ({}, {})", s.line, s.cpu_level, s.mem_level),
            Some(s) => format!("{head}: {}, {}; {} local job(s), {} eviction(s) in the last hour", s.cpu_level, s.mem_level, s.local_jobs, s.evictions_1h),
            None => head,
        };
    }
    let p = crate::paths::hk_home().join("logs").join("compute.jsonl");
    let last = std::fs::read_to_string(&p).ok().and_then(|t| t.lines().last().and_then(|l| serde_json::from_str::<Value>(l).ok()));
    match last {
        Some(v) => format!("{head}; last change {}: C{} M{} ({})", v["ts"].as_str().unwrap_or("?").get(..19).unwrap_or("?"), v["to"]["cpu"], v["to"]["mem"], v["reason"].as_str().unwrap_or("")),
        None => format!("{head}; no change logged yet"),
    }
}

// ---------------------------------------------------------------- the task

/// `~/.hk/compute.jsonl`-style transitions log in the harness home (5 MB, rotated once).
fn log_transition(from: (u8, u8, bool), to: (u8, u8, bool), reason: &str, s: &Sample, acts: &[Action]) {
    let p = crate::paths::hk_home().join("logs").join("compute.jsonl");
    let _ = crate::paths::ensure_dir(p.parent().unwrap());
    if std::fs::metadata(&p).map(|m| m.len() > 5 * 1024 * 1024).unwrap_or(false) {
        let _ = std::fs::rename(&p, p.with_extension("jsonl.1"));
    }
    let row = json!({"ts": chrono::Utc::now().to_rfc3339(), "from": {"cpu": from.0, "mem": from.1, "gpu": from.2}, "to": {"cpu": to.0, "mem": to.1, "gpu": to.2}, "reason": reason,
        "sample": {"mem_avail_gb": gb(s.mem_avail), "swap_free_gb": gb(s.swap_free), "user_cores": s.user_cores, "hk_cores": s.hk_cores, "user_cpu_psi": s.user_cpu_psi, "user_mem_some": s.user_mem_some, "user_mem_full": s.user_mem_full, "host_mem_full": s.host_mem_full, "io_psi": s.io_psi, "hk_mem_gb": gb(s.hk_mem)},
        "actions": acts.iter().map(|a| format!("{a:?}")).collect::<Vec<_>>()});
    let _ = crate::store::append_jsonl(&p, &row);
}

fn jobs_view(now: f64) -> Vec<JobView> {
    let mut reg = shared().reg.lock().unwrap_or_else(|e| e.into_inner());
    let mut v = vec![];
    for (unit, e) in reg.iter_mut() {
        let (mem, file) = match &e.cg {
            Some(cg) => (limits::mem_current(cg).unwrap_or(0), limits::cg_key(cg, "memory.stat", "file").unwrap_or(0)),
            None => (0, 0),
        };
        e.hist.push_back((now, mem));
        while e.hist.len() > 1 && now - e.hist.front().map(|x| x.0).unwrap_or(now) > 70.0 {
            e.hist.pop_front();
        }
        let ago = e.hist.iter().find(|(t, _)| now - t <= 65.0).map(|x| x.1).unwrap_or(mem);
        v.push(JobView { unit: unit.clone(), kind: e.kind, started: now - e.started.elapsed().as_secs_f64(), mem, mem_60s_ago: ago, file_bytes: file, vram_mb: 0, gpu: e.gpu });
    }
    v
}

/// The controller task (spawned by `serve`): parks while no local scope runs or waits.
pub async fn task(mut stop: tokio::sync::watch::Receiver<bool>) {
    shared().running.store(true, std::sync::atomic::Ordering::SeqCst);
    let roots = Roots::real();
    let mut act = SystemdActuator;
    let mut psi_note = false;
    loop {
        // Idle: park. No ticks, no fds.
        loop {
            let idle = shared().reg.lock().unwrap_or_else(|e| e.into_inner()).is_empty() && shared().ctl.lock().unwrap_or_else(|e| e.into_inner()).held == 0;
            if !idle {
                break;
            }
            tokio::select! {
                _ = shared().wake.notified() => {}
                _ = stop.changed() => return,
            }
        }
        // Activation: the slice's properties are re-applied (it is GC'd when empty).
        {
            let mut c = shared().ctl.lock().unwrap_or_else(|e| e.into_inner());
            c.st.idle_applied = false;
            c.st.quota = 0.0;
            c.st.mem_max = 0;
            c.prev_raw = Some(pressure::read_raw(&roots, clock()));
        }
        let trig = pressure::PsiTrigger::open(&roots.proc_.join("pressure/memory"), "full 50000 2000000");
        if let Err(e) = &trig {
            if !psi_note {
                crate::serve::log("INFO", None, &format!("adaptive: no PSI trigger ({e}); sampling every 2 s"));
                psi_note = true;
            }
        }
        let trig = trig.ok();
        let mut fires: Vec<f64> = vec![];
        let mut last_gpu = -100.0f64;
        let mut gpu_s: Option<pressure::GpuSample> = None;
        loop {
            let fired = tokio::select! {
                _ = tokio::time::sleep(std::time::Duration::from_secs(2)) => false,
                r = async { match &trig { Some(t) => t.fired().await.is_ok(), None => std::future::pending().await } } => r,
                _ = stop.changed() => return,
            };
            let now = clock();
            if fired {
                fires.push(now);
            }
            fires.retain(|t| now - t <= 4.0);
            let cur = pressure::read_raw(&roots, now);
            let prev = shared().ctl.lock().unwrap_or_else(|e| e.into_inner()).prev_raw.replace(cur.clone());
            let Some(prev) = prev else { continue };
            if cur.t - prev.t < 0.5 {
                continue;
            }
            let mut s = pressure::sample_from(&prev, &cur);
            s.full_burst = fires.len() >= 2;
            let cfgall = limits::load().unwrap_or_default();
            let (name, l) = limits::active_now(&cfgall);
            let jobs = jobs_view(now);
            let gpu_running = jobs.iter().any(|j| j.gpu);
            if gpu_running && l.gpu && now - last_gpu >= 15.0 {
                last_gpu = now;
                gpu_s = pressure::gpu_sample(&roots).await;
            } else if !gpu_running {
                gpu_s = None;
            }
            s.gpu = gpu_s;
            let ceil = Ceiling::from_limits(&name, &l, s.ncpu as f64);
            if !cfgall.adaptive.enabled {
                // Disabled: the slice still holds the profile total, nothing adapts.
                let st = shared().ctl.lock().unwrap_or_else(|e| e.into_inner()).st.clone();
                let (mut n, acts) = decide(&st, &Sample { mem_avail: u64::MAX / 4, hk_mem: s.hk_mem, ncpu: s.ncpu, ..Default::default() }, &ceil, &[], &cfgall.adaptive, now);
                for a in &acts {
                    let _ = act.apply(a).await;
                }
                n.cpu = 0;
                n.mem = 0;
                shared().ctl.lock().unwrap_or_else(|e| e.into_inner()).st = n;
            } else {
                let st = shared().ctl.lock().unwrap_or_else(|e| e.into_inner()).st.clone();
                let (mut n, acts) = decide(&st, &s, &ceil, &jobs, &cfgall.adaptive, now);
                for a in &acts {
                    if let Err(e) = act.apply(a).await {
                        crate::serve::log("WARN", None, &format!("adaptive: {a:?} failed: {e:#}"));
                    }
                }
                let changed = (st.cpu, st.mem, st.gpu_held) != (n.cpu, n.mem, n.gpu_held);
                let evicted: Vec<(String, String)> = acts.iter().filter_map(|a| if let Action::Evict { unit, reason } = a { Some((unit.clone(), reason.clone())) } else { None }).collect();
                if changed || !evicted.is_empty() {
                    log_transition((st.cpu, st.mem, st.gpu_held), (n.cpu, n.mem, n.gpu_held), &n.reason, &s, &acts);
                }
                notify_if_needed(&mut n, &evicted, &s);
                {
                    let mut c = shared().ctl.lock().unwrap_or_else(|e| e.into_inner());
                    if n.cpu >= 2 {
                        c.throttled_s += cur.t - prev.t;
                    }
                    c.st = n;
                    c.last = Some(s.clone());
                }
                if changed || !evicted.is_empty() {
                    publish();
                }
            }
            bump();
            let idle = shared().reg.lock().unwrap_or_else(|e| e.into_inner()).is_empty() && shared().ctl.lock().unwrap_or_else(|e| e.into_inner()).held == 0;
            if idle {
                // Back to normal on the next activation; tell the app the line is gone.
                {
                    let mut c = shared().ctl.lock().unwrap_or_else(|e| e.into_inner());
                    let keep = (c.st.evictions.clone(), c.st.last_evict, c.st.hold_only_until);
                    c.st = CtlState { evictions: keep.0, last_evict: keep.1, hold_only_until: keep.2, ..Default::default() };
                }
                publish();
                break;
            }
        }
    }
}

fn publish() {
    let Some(st) = status() else { return };
    let v = serde_json::to_value(&st).unwrap_or(Value::Null);
    for f in subs().lock().unwrap_or_else(|e| e.into_inner()).iter() {
        f(v.clone());
    }
}

/// Slack/desktop: an eviction, a hold over 30 min, the hold-only guard; at most one per hour,
/// never in quiet hours. A yield or a quota change is never notified.
fn notify_if_needed(n: &mut CtlState, evicted: &[(String, String)], s: &Sample) {
    let mut c = shared().ctl.lock().unwrap_or_else(|e| e.into_inner());
    let due = c.last_notice.map(|t| t.elapsed() >= std::time::Duration::from_secs(3600)).unwrap_or(true);
    let long_hold = c.hold_since.map(|t| t.elapsed() >= std::time::Duration::from_secs(1800)).unwrap_or(false);
    let msg = if n.hold_only_new {
        n.hold_only_new = false;
        Some(("hk: local work on hold for 10 min".to_string(), format!("{} local workers were paused for memory within an hour, so new local work waits 10 minutes. Kaggle kernels keep running.", n.evictions.len())))
    } else if !evicted.is_empty() {
        Some((format!("hk: paused {} local worker(s) so your apps had memory", evicted.len()), format!("{:.1} GB was free. They resume automatically from a checkpoint.", gb(s.mem_avail))))
    } else if long_hold {
        Some(("hk: new local work has waited 30 min".to_string(), format!("Holding because {}. Kaggle kernels keep running.", if n.reason.is_empty() { "you're busy".to_string() } else { n.reason.clone() })))
    } else {
        None
    };
    if let Some((t, b)) = msg {
        if due && !crate::notify::quiet_now() {
            c.last_notice = Some(std::time::Instant::now());
            if long_hold {
                c.hold_since = Some(std::time::Instant::now());
            }
            drop(c);
            crate::ops::notify_level(crate::slackfmt::Level::Post, &t, &b);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> Adaptive {
        Adaptive::default()
    }
    fn ceil() -> Ceiling {
        Ceiling { name: "default".into(), cpus: 4.0, mem: 4 * GIB, gpu: true, vram_mb: Some(3072), ncpu: 16.0 }
    }
    fn calm() -> Sample {
        Sample { mem_avail: 8 * GIB, ncpu: 16, hk_mem: GIB, ..Default::default() }
    }
    fn job(unit: &str, kind: Kind, started: f64, mem: u64) -> JobView {
        JobView { unit: unit.into(), kind, started, mem, mem_60s_ago: mem, ..Default::default() }
    }
    fn run(st: &mut CtlState, s: &Sample, c: &Ceiling, jobs: &[JobView], now: f64) -> Vec<Action> {
        let (n, a) = decide(st, s, c, jobs, &cfg(), now);
        *st = n;
        a
    }

    #[test]
    fn start_applies_idle_profile_and_memory_once() {
        let mut st = CtlState::default();
        let a = run(&mut st, &calm(), &ceil(), &[], 0.0);
        assert_eq!(a[0], Action::SliceIdle);
        assert!(a.contains(&Action::SliceQuota(4.0)));
        assert!(a.iter().any(|x| matches!(x, Action::SliceMemory { max, .. } if *max == 4 * GIB)));
        assert!(run(&mut st, &calm(), &ceil(), &[], 2.0).is_empty(), "nothing re-applied while calm");
    }

    #[test]
    fn harness_own_stall_burst_is_not_the_users_emergency() {
        // The live sample (2026-11-29 16:11:47): host trigger fired twice, 4.6 GB free, swap
        // full, the user's cgroups had no memory stall; only the new worker stalled.
        let w = [job("hk-experimenter-a.scope", Kind::Claude, 0.0, GIB / 3)];
        let mut st = CtlState::default();
        run(&mut st, &calm(), &ceil(), &w, 0.0);
        let mut s = Sample { mem_avail: 4_890_000_000, ncpu: 16, hk_mem: GIB / 3, full_burst: true, ..Default::default() };
        let a = run(&mut st, &s, &ceil(), &w, 2.0);
        assert!(st.mem < 3 && !a.iter().any(|x| matches!(x, Action::Evict { .. })), "{a:?}");
        // The same burst while the user stalled too is still an emergency.
        s.user_mem_full = 2.0;
        let a = run(&mut st, &s, &ceil(), &w, 4.0);
        assert_eq!(st.mem, 3);
        assert!(a.iter().any(|x| matches!(x, Action::Evict { .. })));
        // And a burst with memory actually short (under the reserve).
        let mut st = CtlState::default();
        run(&mut st, &calm(), &ceil(), &w, 0.0);
        let s = Sample { mem_avail: GIB, ncpu: 16, hk_mem: GIB / 3, full_burst: true, ..Default::default() };
        run(&mut st, &s, &ceil(), &w, 2.0);
        assert_eq!(st.mem, 3);
    }

    #[test]
    fn hysteresis_one_transition_for_oscillation() {
        // user_cores oscillating ±5 % around the busy threshold for 5 min.
        let mut st = CtlState::default();
        let mut transitions = 0;
        let mut last = 0;
        for i in 0..150 {
            let mut s = calm();
            s.user_cores = if i % 2 == 0 { 4.2 } else { 3.8 };
            run(&mut st, &s, &ceil(), &[], i as f64 * 2.0);
            if st.cpu != last {
                transitions += 1;
                last = st.cpu;
            }
        }
        assert!(transitions <= 1, "{transitions}");
    }

    #[test]
    fn cooldown_evicts_once_then_waits() {
        let mut st = CtlState::default();
        let jobs = vec![job("a", Kind::Claude, 0.0, GIB), job("b", Kind::Claude, 10.0, GIB)];
        let mut s = calm();
        s.mem_avail = (1.8 * GIB as f64) as u64;
        let mut evs = vec![];
        for t in 0..10 {
            let now = 100.0 + t as f64 * 2.0;
            for a in run(&mut st, &s, &ceil(), &jobs, now) {
                if let Action::Evict { unit, .. } = a {
                    evs.push((now, unit));
                }
            }
        }
        assert_eq!(evs.len(), 1, "{evs:?}");
        assert_eq!(evs[0].1, "b", "the youngest");
        // After the 20 s cooldown, still critical: the next one.
        let a = run(&mut st, &s, &ceil(), &jobs, 121.0);
        assert!(a.iter().any(|x| matches!(x, Action::Evict { unit, .. } if unit == "a")), "{a:?}");
    }

    #[test]
    fn a_clamp_still_hit_after_a_minute_becomes_an_eviction() {
        // M1 (2.6 GB free) with the harness pinned at its growth clamp: stalled, not shrinking.
        let mut st = CtlState::default();
        let jobs = vec![job("w", Kind::Claude, 0.0, GIB)];
        let mut s = calm();
        s.mem_avail = (2.6 * GIB as f64) as u64;
        let mut ev = None;
        for t in 0..40 {
            let now = t as f64 * 2.0;
            // It grows into the clamp (current + 256 MiB) and stalls there.
            if t >= 2 {
                s.hk_mem = GIB + 220 * MIB;
            }
            if run(&mut st, &s, &ceil(), &jobs, now).iter().any(|a| matches!(a, Action::Evict { .. })) {
                ev.get_or_insert(now);
            }
        }
        assert_eq!(st.mem, 1);
        let t = ev.expect("evicted");
        assert!((60.0..=64.0).contains(&t), "after about a minute at the clamp: {t}");
    }

    #[test]
    fn ceiling_and_floors_hold_for_random_samples() {
        let mut st = CtlState::default();
        let mut seed: u64 = 42;
        let mut rnd = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as f64 / (1u64 << 31) as f64
        };
        let c = ceil();
        let cf = cfg();
        for i in 0..2000 {
            let s = Sample { mem_avail: (rnd() * 10.0 * GIB as f64) as u64, user_cores: rnd() * 16.0, user_cpu_psi: rnd() * 80.0, user_mem_some: rnd() * 20.0, user_mem_full: rnd() * 12.0, hk_mem: (rnd() * 5.0 * GIB as f64) as u64, ncpu: 16, ..Default::default() };
            let jobs = vec![job("a", Kind::Claude, 0.0, s.hk_mem)];
            for a in run(&mut st, &s, &c, &jobs, i as f64 * 2.0) {
                match a {
                    Action::SliceQuota(q) => assert!(q <= c.cpus + 1e-9 && q >= cf.cpu_floor - 1e-9, "{q}"),
                    Action::SliceMemory { max, high } => {
                        assert!(max >= s.hk_mem + MARGIN, "MemoryMax {max} under use {}", s.hk_mem);
                        assert!(max <= c.mem.max(s.hk_mem + MARGIN));
                        assert!(high <= max);
                    }
                    _ => {}
                }
            }
        }
    }

    #[test]
    fn recovery_steps_down_and_quota_climbs_two_per_step() {
        let mut st = CtlState::default();
        let c = ceil();
        let mut s = calm();
        s.user_cores = 15.0;
        let mut quotas = vec![];
        for t in 0..20 {
            for a in run(&mut st, &s, &c, &[], t as f64 * 2.0) {
                if let Action::SliceQuota(q) = a {
                    quotas.push(q);
                }
            }
        }
        assert_eq!(st.cpu, 3);
        assert_eq!(*quotas.last().unwrap(), 1.0);
        s.user_cores = 0.5;
        let mut levels = vec![];
        for t in 20..200 {
            for a in run(&mut st, &s, &c, &[], t as f64 * 2.0) {
                if let Action::SliceQuota(q) = a {
                    quotas.push(q);
                }
            }
            if levels.last() != Some(&st.cpu) {
                levels.push(st.cpu);
            }
        }
        assert_eq!(levels, vec![3, 2, 1, 0], "one level at a time");
        let up: Vec<f64> = quotas.iter().copied().skip_while(|q| *q > 1.0).collect();
        for w in up.windows(2) {
            assert!(w[1] - w[0] <= 2.0 + 1e-9, "{quotas:?}");
        }
        assert_eq!(*quotas.last().unwrap(), 4.0, "back to the profile: {quotas:?}");
    }

    #[test]
    fn victim_order_helpers_growers_youngest() {
        let none = BTreeSet::new();
        let mut grower = job("g", Kind::Claude, 0.0, 2 * GIB);
        grower.mem_60s_ago = GIB;
        let jobs = vec![job("old", Kind::Claude, 0.0, GIB), job("young", Kind::Claude, 50.0, GIB), grower.clone(), job("h", Kind::Helper, 10.0, 100 * MIB)];
        assert_eq!(victim(&jobs, &none).unwrap().unit, "h");
        assert_eq!(victim(&jobs[..3], &none).unwrap().unit, "g");
        assert_eq!(victim(&jobs[..2], &none).unwrap().unit, "young");
        let skip: BTreeSet<String> = ["young".to_string()].into();
        assert_eq!(victim(&jobs[..2], &skip).unwrap().unit, "old");
    }

    #[test]
    fn flap_guard_switches_to_hold_only() {
        let mut st = CtlState::default();
        let mut s = calm();
        s.mem_avail = (1.5 * GIB as f64) as u64;
        let mut now = 0.0;
        for i in 0..4 {
            let jobs = vec![job(&format!("w{i}"), Kind::Claude, now, GIB)];
            run(&mut st, &s, &ceil(), &jobs, now);
            now += 25.0;
        }
        assert_eq!(st.evictions.len(), 4);
        assert!(st.hold_only_until.is_some() && st.hold_only_new);
        let why = admission(&st, &calm(), &cfg(), Kind::Claude, 0, now).unwrap();
        assert!(why.contains("hold-only"), "{why}");
        // Ten minutes later (memory back to normal) the guard is over.
        st.mem = 0;
        st.evictions.clear();
        assert!(admission(&st, &calm(), &cfg(), Kind::Claude, 0, now + 601.0).is_none());
    }

    #[test]
    fn battery_lowers_the_ceiling_mid_pressure() {
        let mut st = CtlState::default();
        let mut s = calm();
        s.user_cores = 9.0;
        for t in 0..10 {
            run(&mut st, &s, &ceil(), &[], t as f64 * 2.0);
        }
        assert_eq!(st.cpu, 2);
        let bat = Ceiling { cpus: 2.0, gpu: false, ..ceil() };
        let a = run(&mut st, &s, &bat, &[], 22.0);
        let q = a.iter().find_map(|x| if let Action::SliceQuota(q) = x { Some(*q) } else { None }).unwrap_or(st.quota);
        assert!(q <= 2.0, "effective = min(ceiling, dynamic): {q}");
        assert!(st.quota <= 2.0);
    }

    #[test]
    fn only_registered_local_jobs_are_ever_targeted() {
        // Kaggle kernels never register: every action names a local unit or the slice.
        let mut st = CtlState::default();
        let jobs = vec![job("hk-experimenter-1.scope", Kind::Claude, 0.0, GIB)];
        let mut s = calm();
        s.mem_avail = GIB / 2;
        for t in 0..30 {
            for a in run(&mut st, &s, &ceil(), &jobs, t as f64 * 2.0) {
                match a {
                    Action::Evict { unit, .. } | Action::Reclaim { unit, .. } => assert!(jobs.iter().any(|j| j.unit == unit)),
                    _ => {}
                }
            }
        }
    }

    #[test]
    fn gpu_rule_holds_admissions_and_evicts_with_reason() {
        let mut st = CtlState::default();
        let mut w = job("gw", Kind::Claude, 0.0, GIB);
        w.gpu = true;
        w.vram_mb = 2000;
        let mut s = calm();
        s.gpu = Some(pressure::GpuSample { total_mb: 4096, used_mb: 2300, hk_mb: 2000, user_mb: 300 });
        assert!(run(&mut st, &s, &ceil(), &[w.clone()], 0.0).iter().all(|a| !matches!(a, Action::Evict { .. })));
        assert!(!st.gpu_held);
        // The user starts a game: 1.8 GB of VRAM, two GPU samples.
        s.gpu = Some(pressure::GpuSample { total_mb: 4096, used_mb: 3800, hk_mb: 2000, user_mb: 1800 });
        run(&mut st, &s, &ceil(), &[w.clone()], 15.0);
        let a = run(&mut st, &s, &ceil(), &[w.clone()], 30.0);
        assert!(st.gpu_held, "the next admission gets gpu=false");
        assert!(a.iter().any(|x| matches!(x, Action::Evict { unit, reason } if unit == "gw" && reason == "GPU needed by you")), "{a:?}");
    }

    #[test]
    fn admission_blocks_at_m1_and_c2_and_slow_starts() {
        let mut st = CtlState::default();
        let c = cfg();
        assert!(admission(&st, &calm(), &c, Kind::Claude, GIB, 0.0).is_none());
        st.mem = 1;
        assert!(admission(&st, &calm(), &c, Kind::Claude, GIB, 0.0).is_some());
        st.mem = 0;
        st.cpu = 1;
        assert!(admission(&st, &calm(), &c, Kind::Claude, GIB, 0.0).is_none(), "claude workers still start at C1");
        assert!(admission(&st, &calm(), &c, Kind::Helper, GIB, 0.0).is_some(), "no new helper scopes at C1");
        st.cpu = 2;
        assert!(admission(&st, &calm(), &c, Kind::Claude, GIB, 0.0).is_some());
        st.cpu = 0;
        let mut low = calm();
        low.mem_avail = (2.4 * GIB as f64) as u64;
        assert!(admission(&st, &low, &c, Kind::Claude, GIB, 0.0).unwrap().contains("needs"), "reserve + estimate");
        st.last_admit = Some(100.0);
        assert!(admission(&st, &calm(), &c, Kind::Claude, 0, 105.0).is_some());
        assert!(admission(&st, &calm(), &c, Kind::Claude, 0, 111.0).is_none());
        assert_eq!(estimate(&[]), (0.6 * GIB as f64) as u64);
        assert_eq!(estimate(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10]), 9);
    }

    #[tokio::test]
    async fn admit_waits_for_a_change_and_honours_stopping() {
        // Not running in this process: admission is immediate (tests, CLI tools).
        assert!(admit(Kind::Claude, "x").await.is_ok());
        // Blocks while the level is >= M1, wakes on the watch change (not on a timer).
        let (tx, rx) = tokio::sync::watch::channel(0u64);
        let st = Arc::new(Mutex::new(CtlState { mem: 1, ..Default::default() }));
        let st2 = st.clone();
        let holds = Arc::new(Mutex::new(0u32));
        let h2 = holds.clone();
        let t0 = std::time::Instant::now();
        let w = tokio::spawn(async move {
            wait_admit(rx, move || admission(&st2.lock().unwrap(), &calm(), &cfg(), Kind::Claude, 0, 0.0), move |_| *h2.lock().unwrap() += 1, || false, std::time::Duration::from_secs(3600)).await
        });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(!w.is_finished(), "held at M1");
        st.lock().unwrap().mem = 0;
        tx.send(1).unwrap();
        w.await.unwrap().unwrap();
        assert!(t0.elapsed() < std::time::Duration::from_secs(5), "woken by the change");
        assert!(*holds.lock().unwrap() >= 1);
        // stopping() ends the wait with an error.
        let (_tx2, rx2) = tokio::sync::watch::channel(0u64);
        let e = wait_admit(rx2, || Some("m1".into()), |_| {}, || true, std::time::Duration::from_secs(1)).await.unwrap_err();
        assert!(e.to_string().contains("stopping"));
    }

    #[tokio::test]
    async fn pausing_a_competition_preempts_only_its_agents() {
        use std::path::Path;
        assert_eq!(comp_of(Path::new("/h/.local/share/kaggle-harness/comps/titanic/runs/strategist-1")).as_deref(), Some("titanic"));
        assert_eq!(comp_of(Path::new("/tmp/x/runs/e0001/r0")), None);
        let a = register("hk-test-pause-a.scope", Kind::Claude, "strategist", false, None);
        a.tag_comp(Path::new("/w/comps/titanic-pt/runs/strategist-1"));
        let b = register("hk-test-pause-b.scope", Kind::Claude, "experimenter", false, None);
        b.tag_comp(Path::new("/w/comps/casmi-pt/runs/e0003/r0"));
        assert_eq!(units_for_comp("titanic-pt"), vec!["hk-test-pause-a.scope".to_string()]);
        let stopped = evict_comp("titanic-pt", "you paused the competition").await;
        assert_eq!(stopped, vec!["hk-test-pause-a.scope".to_string()]);
        assert_eq!(a.preempted().as_deref(), Some("you paused the competition"));
        assert!(b.preempted().is_none(), "another competition's agent keeps running");
    }

    /// Live (a real throwaway scope in the test slice; never real pressure): an eviction
    /// freezes, marks and stops the scope. Run with `cargo test -- --ignored live_eviction`.
    #[tokio::test]
    #[ignore]
    async fn live_eviction_freezes_marks_and_stops_a_real_scope() {
        let unit = limits::unit_name("adaptive-live");
        let l = Limits { cpus: 1.0, memory_gb: 0.5, ..Limits::default() };
        let (p, a) = limits::wrap(&unit, &l, "sleep", &["60".into()]);
        let mut child = tokio::process::Command::new(p).args(a).spawn().unwrap();
        limits::verify(&unit, &l).await.unwrap();
        let cg = limits::scope_cgroup(&unit).await;
        assert!(cg.as_ref().map(|c| c.to_string_lossy().contains(&crate::paths::hk_slice())).unwrap_or(false), "in the slice: {cg:?}");
        let reg = register(&unit, Kind::Helper, "live", false, cg);
        SystemdActuator.apply(&Action::Evict { unit: unit.clone(), reason: "you needed the memory (test)".into() }).await.unwrap();
        let st = tokio::time::timeout(std::time::Duration::from_secs(10), child.wait()).await.unwrap().unwrap();
        assert!(!st.success());
        assert_eq!(reg.preempted().as_deref(), Some("you needed the memory (test)"));
        assert!(limits::scope_cgroup(&unit).await.is_none(), "the scope is gone");
        let _ = tokio::process::Command::new("systemctl").args(["--user", "stop", &crate::paths::hk_slice()]).status().await;
    }

    // ------------------------------------------------------------ simulated pressure

    struct Fixture {
        _d: tempfile::TempDir,
        roots: Roots,
    }

    impl Fixture {
        fn new() -> Fixture {
            let d = tempfile::tempdir().unwrap();
            let roots = Roots { proc_: d.path().join("proc"), cgroup: d.path().join("cg"), uid: 1000, slice_rel: crate::paths::slice_rel(1000, "hk.slice"), pci: d.path().join("pci") };
            for p in [roots.proc_.join("pressure"), roots.slice(), roots.cgroup.join("user.slice/user-1000.slice/session-c2.scope"), roots.slice().join("hk-w1.scope"), roots.slice().join("hk-w2.scope")] {
                std::fs::create_dir_all(p).unwrap();
            }
            Fixture { _d: d, roots }
        }
        /// One virtual tick's state of the machine.
        fn write(&self, busy_jiffies: u64, hk_usec: u64, avail_gb: f64, user_some_us: u64, user_full_us: u64, w1: u64, w2: u64) {
            let r = &self.roots;
            std::fs::write(r.proc_.join("meminfo"), format!("MemTotal: 16150564 kB\nMemAvailable: {} kB\nSwapFree: 0 kB\n", (avail_gb * 1024.0 * 1024.0) as u64)).unwrap();
            let mut stat = format!("cpu  {busy_jiffies} 0 0 100000 0 0 0 0 0 0\n");
            for i in 0..16 {
                stat.push_str(&format!("cpu{i} 0 0 0 0 0 0 0 0 0 0\n"));
            }
            std::fs::write(r.proc_.join("stat"), stat).unwrap();
            std::fs::write(r.proc_.join("pressure/memory"), format!("some avg10=0.00 avg60=0.00 avg300=0.00 total={user_some_us}\nfull avg10=0.00 avg60=0.00 avg300=0.00 total={user_full_us}\n")).unwrap();
            std::fs::write(r.proc_.join("pressure/io"), "some avg10=0.00 avg60=0.00 avg300=0.00 total=0\n").unwrap();
            std::fs::write(r.slice().join("cpu.stat"), format!("usage_usec {hk_usec}\n")).unwrap();
            std::fs::write(r.slice().join("memory.current"), (w1 + w2).to_string()).unwrap();
            std::fs::write(r.slice().join("memory.stat"), "anon 0\nfile 0\n").unwrap();
            let sess = r.cgroup.join("user.slice/user-1000.slice/session-c2.scope");
            std::fs::write(sess.join("memory.pressure"), format!("some avg10=0.00 avg60=0.00 avg300=0.00 total={user_some_us}\nfull avg10=0.00 avg60=0.00 avg300=0.00 total={user_full_us}\n")).unwrap();
            std::fs::write(sess.join("cpu.pressure"), "some avg10=0.00 avg60=0.00 avg300=0.00 total=0\n").unwrap();
            for (u, m) in [("hk-w1.scope", w1), ("hk-w2.scope", w2)] {
                std::fs::write(r.slice().join(u).join("memory.current"), m.to_string()).unwrap();
                std::fs::write(r.slice().join(u).join("memory.stat"), format!("anon {m}\nfile {}\n", 400 * MIB)).unwrap();
            }
        }
    }

    /// The fake actuator: records every call.
    #[derive(Default)]
    struct Recorder(Vec<(f64, Action)>, f64);

    impl Actuate for Recorder {
        fn apply<'a>(&'a mut self, a: &'a Action) -> futures_util::future::BoxFuture<'a, anyhow::Result<()>> {
            let t = self.1;
            self.0.push((t, a.clone()));
            Box::pin(async { Ok(()) })
        }
    }

    /// docs/adaptive-compute.md §3.3: the user starts a 12-thread compile (then it widens),
    /// opens an app that takes 3 GB, one worker's memory grows by 700 MiB, then everything
    /// clears. Over 40+ virtual ticks of 2 s, with no root and no real pressure.
    #[tokio::test]
    async fn scripted_user_burst() {
        let f = Fixture::new();
        let c = ceil();
        let cf = cfg();
        let mut st = CtlState::default();
        let mut rec = Recorder::default();
        let (mut busy, mut hk, mut some, full) = (0u64, 0u64, 0u64, 0u64);
        let (w1, mut w2) = (900 * MIB, 800 * MIB);
        let mut prev: Option<Raw> = None;
        let mut admissions: Vec<(f64, Option<String>)> = vec![];
        let mut hist: BTreeMap<String, Vec<(f64, u64)>> = BTreeMap::new();
        let mut held_seen = false;
        for tick in 0..120u32 {
            let now = tick as f64 * 2.0;
            // The script. Harness uses 1 core throughout (2 s × 1e6 µs).
            let user_cores = match tick {
                5..=14 => 12.0,
                15..=30 => 15.0,
                _ => 0.5,
            };
            let avail = match tick {
                0..=31 => 8.0,
                32..=35 => 2.6, // the 3 GB app: tight
                36..=40 => 1.7, // the worker grows on top of it: critical
                _ => 8.0,
            };
            if tick == 36 {
                w2 += 700 * MIB;
            }
            if (32..=40).contains(&tick) {
                some += 120_000; // 6 % of 2 s
            }
            busy += ((user_cores + 1.0) * 2.0 * 100.0) as u64;
            hk += 2_000_000;
            f.write(busy, hk, avail, some, full, w1, w2);
            let raw = pressure::read_raw(&f.roots, now);
            let Some(p) = prev.replace(raw.clone()) else { continue };
            let s = pressure::sample_from(&p, &raw);
            // Jobs from the fixture's scope files (evicted ones disappear).
            let mut jobs = vec![];
            for (u, started) in [("hk-w1.scope", 0.0), ("hk-w2.scope", 10.0)] {
                if st.evicting.contains(u) || rec.0.iter().any(|(_, a)| matches!(a, Action::Evict { unit, .. } if unit == u)) {
                    continue;
                }
                let cg = f.roots.slice().join(u);
                let mem = limits::mem_current(&cg).unwrap();
                let h = hist.entry(u.to_string()).or_default();
                h.push((now, mem));
                let ago = h.iter().find(|(t, _)| now - t <= 60.0).map(|x| x.1).unwrap();
                jobs.push(JobView { unit: u.into(), kind: Kind::Claude, started, mem, mem_60s_ago: ago, file_bytes: limits::cg_key(&cg, "memory.stat", "file").unwrap(), ..Default::default() });
            }
            let (n, acts) = decide(&st, &s, &c, &jobs, &cf, now);
            st = n;
            rec.1 = now;
            for a in &acts {
                rec.apply(a).await.unwrap();
                if let Action::Evict { unit, .. } = a {
                    if unit == "hk-w2.scope" {
                        w2 = 0;
                    }
                }
            }
            let a = admission(&st, &s, &cf, Kind::Claude, (0.6 * GIB as f64) as u64, now);
            if a.is_some() && (tick >= 14) {
                held_seen = true;
            }
            if tick >= 60 {
                if a.is_none() {
                    st.last_admit = Some(now);
                }
                admissions.push((now, a));
            }
        }
        let acts: Vec<&Action> = rec.0.iter().map(|x| &x.1).collect();
        // CPUWeight=idle at start.
        assert_eq!(acts[0], &Action::SliceIdle);
        // Quota 4 → 2 → 1, then stepwise back to the profile.
        let quotas: Vec<f64> = acts.iter().filter_map(|a| if let Action::SliceQuota(q) = a { Some(*q) } else { None }).collect();
        assert_eq!(&quotas[..3], &[4.0, 2.0, 1.0], "{quotas:?}");
        assert_eq!(*quotas.last().unwrap(), 4.0, "{quotas:?}");
        for w in quotas[2..].windows(2) {
            assert!(w[1] > w[0] && w[1] - w[0] <= 2.0 + 1e-9, "stepwise recovery: {quotas:?}");
        }
        // Admissions were held.
        assert!(held_seen);
        // Growth clamp and reclaim when memory got tight (before any eviction).
        let first_evict = rec.0.iter().position(|(_, a)| matches!(a, Action::Evict { .. })).expect("an eviction");
        let clamp = rec.0[..first_evict].iter().any(|(_, a)| matches!(a, Action::SliceMemory { high, .. } if *high <= 1700 * MIB + MARGIN));
        assert!(clamp, "MemoryHigh clamped to current + 256 MiB: {:?}", rec.0);
        assert!(rec.0[..first_evict].iter().any(|(_, a)| matches!(a, Action::Reclaim { .. })));
        // Exactly one eviction, of the fast grower; it ends as Interrupted (requeued).
        let evs: Vec<&(f64, Action)> = rec.0.iter().filter(|(_, a)| matches!(a, Action::Evict { .. })).collect();
        assert_eq!(evs.len(), 1, "{evs:?}");
        let Action::Evict { unit, reason } = &evs[0].1 else { unreachable!() };
        assert_eq!(unit, "hk-w2.scope");
        match crate::step::preempt_end(reason) {
            crate::step::WorkerEnd::Interrupted(r) => assert!(r.contains("memory"), "{r}"),
            _ => panic!("an eviction is never a failure"),
        }
        // 20 s cooldown: no second eviction while critical within 20 s (the victim left).
        assert!(rec.0.iter().filter(|(t, a)| matches!(a, Action::Evict { .. }) && *t < evs[0].0 + 20.0).count() == 1);
        // Recovered to M0/C0 and the profile's memory.
        assert_eq!((st.cpu, st.mem), (0, 0));
        // One admission per 60 s afterwards (slow start after an eviction).
        let ok: Vec<f64> = admissions.iter().filter(|(_, a)| a.is_none()).map(|(t, _)| *t).collect();
        assert!(ok.len() >= 2, "{admissions:?}");
        for w in ok.windows(2) {
            assert!(w[1] - w[0] >= 60.0 - 1e-9, "{ok:?}");
        }
    }
}
