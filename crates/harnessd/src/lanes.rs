//! Concurrent experiments per competition (docs/mechanics.md §4).
//!
//! - Each holdout experiment is a saved state machine (`jobs/<exp>/lane.json`), as in objstep:
//!   worker → (lint, inside the worker phase) → smoke → full → scored → audited → applied (or
//!   failed). The daemon advances every experiment each tick without waiting on any one of them.
//! - 2 lanes per competition by default (`Comp.lanes`), at most 1 of them on GPU. Harness jobs
//!   (split, probe, verify, package rehearsal) run on their own lane and never take one of these.
//! - Claude slots are held only while a worker writes or debugs code: worker phases run as tasks.
//! - The apply queue (`apply_queue.jsonl`, one per competition) is processed in order under a
//!   file lock: results are applied in the order they finish; the audit runs before acceptance;
//!   acceptance is recomputed when applied, from banked predictions, against the current audited
//!   champion; a run is promoted only after its audit passes; the card records the champion at
//!   dispatch and at apply.
//! - Dispatch rules: at most 1 run in flight per family and per parent; exploration quotas count
//!   runs in flight (daemon `select_idea`); trap and stall counters count finished runs only.
//! - A restart picks every lane up where it was: kernels keep being polled (pending rows and the
//!   session governor are rebuilt), scored runs stay queued, an interrupted worker phase is a
//!   failed row and its idea is requeued.

use crate::daemon::Selection;
use crate::gpu;
use crate::kernel::{self, Mode};
use crate::kjobs::{self, Accel, KStatus, Kaggle};
use crate::model::*;
use crate::ops;
use crate::paths::{self, Ws};
use crate::step::{self, Committed, KernelRun, Poll, Pushed, WorkerCtx, WorkerEnd};
use crate::store;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    #[default]
    Worker,
    Smoke,
    Full,
    Scored,
    Audited,
    Applied,
    Failed,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Lane {
    pub exp: String,
    #[serde(default)]
    pub idea_id: Option<String>,
    pub stage: Stage,
    /// "worker" | "rerun:<src exp>" (harness reruns: no worker, CPU).
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub parent: Option<String>,
    #[serde(default)]
    pub family_claim: Option<String>,
    #[serde(default)]
    pub gpu_need: gpu::Need,
    #[serde(default)]
    pub smoke: Option<Pushed>,
    #[serde(default)]
    pub full: Option<Pushed>,
    /// Why the next kernel isn't pushed yet (GPU quota/pacing, capacity, GPU lane busy).
    #[serde(default)]
    pub wait: Option<String>,
    #[serde(default)]
    pub wait_until: Option<chrono::DateTime<chrono::Utc>>,
    /// When this lane first waited for a Colab-only machine (the wait is capped).
    #[serde(default)]
    pub colab_wait_since: Option<chrono::DateTime<chrono::Utc>>,
    /// The smoke ran into its timeout without crashing: a long run (a multi-hour public
    /// notebook). Its full run gets the competition's notebook limit.
    #[serde(default)]
    pub long_run: bool,
    /// The full run was stopped on Kaggle before its timeout (by the user): the lane waits up
    /// to `ADOPT_H` for a re-run of the same kernel there and adopts it (`held_poll`).
    #[serde(default)]
    pub cancel_hold: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default)]
    pub champion_at_dispatch: Option<String>,
    #[serde(default)]
    pub wc: WorkerCtx,
    /// Set when the full run scored (the apply queue finishes it).
    #[serde(default)]
    pub scored: Option<ScoredRec>,
    #[serde(default)]
    pub audit_ok: Option<bool>,
    #[serde(default)]
    pub audit_note: Option<String>,
    #[serde(default)]
    pub audit_attempts: u32,
    /// A failed row not yet committed.
    #[serde(default)]
    pub failed_row: Option<LedgerRow>,
    #[serde(default)]
    pub committed: bool,
    pub dispatched: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default)]
    pub owner_pid: u32,
    /// The owner's process start time (G30: a reused pid is not the owner).
    #[serde(default)]
    pub owner_start: Option<u64>,
    /// A worker round (kernel debug) waits for the usage governor (G28): spawned once Claude
    /// may run again.
    #[serde(default)]
    pub pending_spawn: bool,
    /// A Colab machine the idea asked for (`accel:<name>`, `mem:high`; docs/colab.md).
    #[serde(default)]
    pub colab_req: Option<crate::colab::Machine>,
    /// A Colab retry after an out-of-memory Kaggle run.
    #[serde(default)]
    pub colab_want: Option<crate::colab::Machine>,
    #[serde(default)]
    pub colab_oom_retried: bool,
    /// Colab runs of this experiment (at most one: environment failures must not burn CU).
    #[serde(default)]
    pub colab_runs: u32,
    /// The open `colab_run` gate of a machine that needs the user's approval.
    #[serde(default)]
    pub colab_gate: Option<String>,
    /// Colab had no high-RAM T4 last time: overflow asks for a standard T4.
    #[serde(default)]
    pub colab_plain_t4: bool,
    /// Colab jobs of this lane that never ran (no capacity, VM reclaimed): capped.
    #[serde(default)]
    pub colab_retries: u32,
    /// V1 reseeds (`kind` "reseed:<src>:<k>"): added to the competition seed of the full run.
    #[serde(default)]
    pub seed_offset: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ScoredRec {
    pub holdout: f64,
    pub result: kernel::HkResult,
    pub kernel_ref: String,
    #[serde(default)]
    pub log_tail: String,
    #[serde(default)]
    pub elapsed_s: f64,
    pub finished: chrono::DateTime<chrono::Utc>,
}

impl Lane {
    pub fn in_flight(&self) -> bool {
        !matches!(self.stage, Stage::Applied) && !(self.stage == Stage::Failed && self.committed)
    }
    /// A GPU kernel pushed and not yet collected. A lane held after a cancel on Kaggle
    /// (`cancel_hold`) runs nothing: its GPU reservation was settled, so it holds no GPU.
    pub fn on_gpu(&self) -> bool {
        self.stage == Stage::Full && self.cancel_hold.is_none() && self.full.as_ref().map(|p| p.accel != "Cpu" && !p.accel.starts_with("colab:")).unwrap_or(false)
    }
    /// A Colab job of this lane in flight.
    pub fn on_colab(&self) -> bool {
        self.stage == Stage::Full && self.full.as_ref().map(|p| p.accel.starts_with("colab:")).unwrap_or(false)
    }
    /// Waiting for GPU quota or pacing: holds no lane.
    pub fn gpu_waiting(&self) -> bool {
        self.stage == Stage::Full && self.full.is_none() && self.wait.is_some() && self.gpu_need.gpu
    }
    pub fn rerun_of(&self) -> Option<&str> {
        self.kind.strip_prefix("rerun:")
    }
    /// A reseed of a champion (reseed.rs): (champion, k).
    pub fn reseed_of(&self) -> Option<(&str, u64)> {
        let (src, k) = self.kind.strip_prefix("reseed:")?.rsplit_once(':')?;
        Some((src, k.parse().ok()?))
    }
    /// Harness runs of unchanged code (reruns and reseeds): no worker, no audit, no debug round.
    pub fn harness_run(&self) -> bool {
        self.rerun_of().is_some() || self.reseed_of().is_some()
    }
}

/// A lane waits this long for a machine only Colab has (Colab off, blocked or over its cap),
/// then tries Kaggle instead of waiting forever.
pub const COLAB_WAIT_H: i64 = 6;

/// The Colab-only wait is over. Pure.
pub fn colab_wait_over(since: chrono::DateTime<chrono::Utc>, now: chrono::DateTime<chrono::Utc>) -> bool {
    now - since >= chrono::Duration::hours(COLAB_WAIT_H)
}

/// Colab jobs that never ran before a lane stops asking Colab.
pub const COLAB_RETRY_MAX: u32 = 6;

/// A lane stops trying Colab: too many jobs that never ran, or waiting since its first attempt
/// for longer than `COLAB_WAIT_H`. Pure.
pub fn colab_gave_up(retries: u32, since: Option<chrono::DateTime<chrono::Utc>>, now: chrono::DateTime<chrono::Utc>) -> bool {
    retries >= COLAB_RETRY_MAX || since.map(|s| colab_wait_over(s, now)).unwrap_or(false)
}

/// An unanswered `colab_run` gate stops holding its lane after `COLAB_WAIT_H`. Pure.
pub fn colab_gate_expired(opened: chrono::DateTime<chrono::Utc>, now: chrono::DateTime<chrono::Utc>) -> bool {
    colab_wait_over(opened, now)
}

/// A lane's own open `colab_run` gate is no longer needed (the run went to Kaggle, or nobody
/// answered in time): decided as superseded so the app stops showing it.
fn supersede_colab_gate(ws: &Ws, lane: &mut Lane, why: &str) -> Result<()> {
    let Some(id) = lane.colab_gate.take() else { return Ok(()) };
    if let Some(g) = ops::gates(ws)?.get(&id).filter(|g| g.status == GateStatus::Open) {
        let mut data = g.data.clone();
        data["superseded"] = json!(why);
        data["by"] = json!("harness");
        ops::decide(ws, g, GateStatus::Rejected, data)?;
    }
    Ok(())
}

/// Scope of a lane's error streak (streaks.rs).
fn streak_scope(exp: &str) -> String {
    format!("lane:{exp}")
}

/// A lane step failed. Expired logins pause the competition; a kernel that came back public
/// opens the `kernel_private` gate and holds pushes; any other error that repeats
/// `STREAK_MAX` times in a row ends the lane (no ledger row) and requeues its idea (or sets it
/// aside after repeated harness errors), with one notice.
fn lane_error(ws: &Ws, exp: &str, text: &str) -> Result<()> {
    if crate::streaks::auth_paused(ws, text) {
        return Ok(());
    }
    if crate::streaks::is_not_private(text) {
        let id = crate::streaks::kernel_private_gate(ws, text)?;
        if let Ok(mut l) = load(ws, exp) {
            l.wait = Some(format!("waiting for your answer: a kernel came back public (gate {id})"));
            save(ws, &l)?;
        }
        return Ok(());
    }
    // The stopped data kernel is a wait for every lane (dispatch holds; its gate asks), never
    // the idea's fault.
    if crate::isolate::is_data_kernel_err(text) {
        return Ok(());
    }
    let n = crate::streaks::bump(ws, &streak_scope(exp), text)?;
    if n < crate::streaks::STREAK_MAX {
        return Ok(());
    }
    crate::streaks::clear(ws, &streak_scope(exp));
    let mut l = load(ws, exp)?;
    if !l.in_flight() {
        return Ok(());
    }
    // A kernel the lane was waiting on no longer holds its session in the pending log.
    let note = Some(store::tail(&format!("lane given up: {text}"), 300));
    for (mode, p) in [(Mode::Smoke, l.smoke.clone()), (Mode::Full, l.full.clone())] {
        if let Some(p) = p {
            step::append_pending_pub(ws, exp, mode, &p.kref, l.idea_id.as_deref(), PendingStatus::Failed, Some(false), None, note.clone())?;
        }
    }
    supersede_colab_gate(ws, &mut l, "the lane stopped after repeated errors")?;
    l.failed_row = None;
    l.stage = Stage::Failed;
    l.committed = true;
    l.wait = Some(format!("stopped after {n} identical errors: {}", store::tail(text, 200)));
    save(ws, &l)?;
    ops::event(ws, "lane_given_up", json!({"exp": exp, "idea": l.idea_id, "errors": n, "error": store::tail(text, 400)}))?;
    ops::notify(
        &format!("hk {}: {exp} stopped", ws.slug),
        &format!("The same error came back {n} times in a row, so the lane was freed{}: {}", if l.idea_id.is_some() { " and its idea goes back to the queue" } else { "" }, store::tail(text, 300)),
    );
    if let Some(id) = &l.idea_id {
        crate::daemon::requeue_or_retire(ws, id, text)?;
    }
    Ok(())
}

pub fn lane_path(ws: &Ws, exp: &str) -> PathBuf {
    ws.jobs_dir().join(exp).join("lane.json")
}

pub fn is_lane(ws: &Ws, exp: &str) -> bool {
    lane_path(ws, exp).exists()
}

pub fn load(ws: &Ws, exp: &str) -> Result<Lane> {
    store::load_json(&lane_path(ws, exp))
}

pub fn save(ws: &Ws, l: &Lane) -> Result<()> {
    paths::ensure_dir(&ws.jobs_dir().join(&l.exp))?;
    // exp.stage events: every stage change goes through here.
    let old = store::load_json::<Lane>(&lane_path(ws, &l.exp)).ok().map(|o| o.stage);
    crate::stages::lane_transition(ws, old, l);
    store::save_json(&lane_path(ws, &l.exp), l)
}

/// Every lane, oldest first.
pub fn all(ws: &Ws) -> Result<Vec<Lane>> {
    let mut v = vec![];
    let Ok(rd) = std::fs::read_dir(ws.jobs_dir()) else { return Ok(v) };
    for e in rd.flatten() {
        if let Ok(l) = store::load_json::<Lane>(&e.path().join("lane.json")) {
            v.push(l);
        }
    }
    v.sort_by(|a, b| a.exp.cmp(&b.exp));
    Ok(v)
}

pub fn in_flight(ws: &Ws) -> Result<Vec<Lane>> {
    Ok(all(ws)?.into_iter().filter(|l| l.in_flight()).collect())
}

// ---------------------------------------------------------------- worker tasks

fn tasks() -> &'static Mutex<HashMap<String, tokio::task::JoinHandle<()>>> {
    static T: std::sync::OnceLock<Mutex<HashMap<String, tokio::task::JoinHandle<()>>>> = std::sync::OnceLock::new();
    T.get_or_init(|| Mutex::new(HashMap::new()))
}

fn task_key(ws: &Ws, exp: &str) -> String {
    format!("{}/{exp}", ws.root.display())
}

pub fn task_running(ws: &Ws, exp: &str) -> bool {
    let mut t = tasks().lock().unwrap();
    let k = task_key(ws, exp);
    match t.get(&k) {
        Some(h) if !h.is_finished() => true,
        Some(_) => {
            t.remove(&k);
            false
        }
        None => false,
    }
}

/// Drop this experiment's worker task (a user stop): its claude process is killed on drop.
pub fn abort_task(ws: &Ws, exp: &str) -> bool {
    match tasks().lock().unwrap().remove(&task_key(ws, exp)) {
        Some(h) => {
            let live = !h.is_finished();
            h.abort();
            live
        }
        None => false,
    }
}

/// Wait for this competition's worker tasks (`hk run --once` must not kill them on exit).
pub async fn join_tasks(ws: &Ws) {
    let prefix = format!("{}/", ws.root.display());
    let hs: Vec<tokio::task::JoinHandle<()>> = {
        let mut t = tasks().lock().unwrap();
        let keys: Vec<String> = t.keys().filter(|k| k.starts_with(&prefix)).cloned().collect();
        keys.into_iter().filter_map(|k| t.remove(&k)).collect()
    };
    for h in hs {
        let _ = h.await;
    }
}

/// Woken when a worker task ends, so the loop advances that lane at once.
/// This competition's loop wake-up: a worker task that ends wakes its own competition's loop,
/// never another's (audit #17).
pub fn wake(slug: &str) -> std::sync::Arc<tokio::sync::Notify> {
    static M: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, std::sync::Arc<tokio::sync::Notify>>>> = std::sync::OnceLock::new();
    M.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner()).entry(slug.to_string()).or_default().clone()
}

fn spawn_worker(ws: &Ws, comp: &Comp, exp: &str) {
    let (ws2, comp2, exp2) = (ws.clone(), comp.clone(), exp.to_string());
    let h = tokio::spawn(async move {
        if let Err(e) = worker_task(&ws2, &comp2, &exp2).await {
            println!("  {exp2}: worker task error: {e:#}");
            if let Ok(mut l) = load(&ws2, &exp2) {
                if l.stage == Stage::Worker {
                    if format!("{e:#}").contains("supervisor is stopping") {
                        // Refused because the service is stopping: not the idea's fault.
                        let _ = requeue_interrupted(&ws2, &mut l, "was not started: the service was stopping");
                        let _ = save(&ws2, &l);
                    } else {
                        // A harness-side crash (claude CLI, MCP bridge, socket): not the idea's
                        // fault. No ledger row; the idea is requeued, and set aside only when
                        // the same happens IDEA_ERROR_MAX times in a row.
                        let text = format!("harness error in the worker phase: {e:#}");
                        l.failed_row = None;
                        l.stage = Stage::Failed;
                        l.committed = true;
                        let _ = save(&ws2, &l);
                        let _ = ops::event(&ws2, "worker_harness_error", json!({"exp": exp2, "idea": l.idea_id, "error": store::tail(&text, 400)}));
                        if let Some(id) = &l.idea_id {
                            if let Err(e2) = crate::daemon::requeue_or_retire(&ws2, id, &text) {
                                println!("  {exp2}: requeue: {e2:#}");
                            }
                        }
                    }
                }
            }
        }
        wake(&ws2.slug).notify_one();
    });
    tasks().lock().unwrap().insert(task_key(ws, exp), h);
}

/// One worker phase (a claude slot only while the worker runs). Ends in Smoke (solution
/// submitted, not yet pushed) or Failed (row kept for the daemon to commit).
async fn worker_task(ws: &Ws, comp: &Comp, exp: &str) -> Result<()> {
    let mut lane = load(ws, exp)?;
    let mut meta = step::load_meta(ws, exp)?;
    let mut wc = lane.wc.clone();
    let end = step::worker_phase(ws, comp, &mut meta, &mut wc).await;
    // G22: the lane's rate-limit reading reaches state.json too (the engine already saved it
    // account-wide for the governor).
    step::save_rate(ws, &mut wc)?;
    let end = end?;
    let mut lane2 = load(ws, exp)?;
    lane2.wc = wc;
    match end {
        WorkerEnd::Submitted(sol) => {
            std::fs::write(kernel_solution_path(ws, exp), sol)?;
            lane2.stage = Stage::Smoke;
            lane2.smoke = None;
            lane2.full = None;
        }
        WorkerEnd::Failed(row) => {
            lane2.failed_row = Some(row);
            lane2.stage = Stage::Failed;
        }
        WorkerEnd::Interrupted(why) => {
            // G23: no ledger row; the lane closes and the idea goes back to the queue.
            requeue_interrupted(ws, &mut lane2, &why)?;
        }
    }
    lane = lane2;
    save(ws, &lane)
}

/// Close a lane without a ledger row and requeue its idea (usage limit, G23).
pub(crate) fn requeue_interrupted(ws: &Ws, lane: &mut Lane, why: &str) -> Result<()> {
    lane.failed_row = None;
    lane.stage = Stage::Failed;
    lane.committed = true;
    if let Some(id) = &lane.idea_id {
        if crate::expstop::stopped(ws, &lane.exp).is_some() {
            // Stopped by the user: requeued only while still running here (it may be running
            // again in a newer experiment by now).
            crate::expstop::requeue_idea(ws, id, &lane.exp)?;
        } else {
            crate::ideas::set_status(ws, id, IdeaStatus::Queued, None, Some(&format!("requeued: {} {why}", lane.exp)))?;
        }
    }
    ops::event(ws, "exp_interrupted", json!({"exp": lane.exp, "idea": lane.idea_id, "why": why}))?;
    Ok(())
}

fn kernel_solution_path(ws: &Ws, exp: &str) -> PathBuf {
    ws.jobs_dir().join(exp).join("kernel_solution.py")
}

// ---------------------------------------------------------------- GPU plan and dispatch rules

#[derive(Clone, Debug, PartialEq)]
pub enum GpuPlan {
    Cpu(String),
    Gpu(String),
    /// A GPU idea that may not run on CPU here (not `cpu_ok`) and has no GPU hours.
    Refuse(String),
}

/// Who gets a GPU (docs/mechanics.md §1): the idea says it needs one, the competition has GPU
/// hours, and the code has GPU-capable training. A GPU idea moves to CPU only if `cpu_ok`. Pure.
pub fn gpu_plan(comp: &Comp, need: &gpu::Need, src: &str, rows: u64, cols: u64) -> GpuPlan {
    if !need.gpu {
        return GpuPlan::Cpu("CPU idea".into());
    }
    if comp.gpu_hours_week <= 0.0 {
        return if need.cpu_ok { GpuPlan::Cpu("gpu_hours_week is 0; the idea is cpu_ok".into()) } else { GpuPlan::Refuse("the idea needs a GPU but this competition has gpu_hours_week = 0 (not cpu_ok)".into()) };
    }
    match gpu::gpu_capable(src, rows, cols) {
        Some(why) => GpuPlan::Gpu(why),
        None => GpuPlan::Cpu("no GPU-capable training in the code (torch/TF/JAX, or GBDT GPU params at ≥ 1e7 cells)".into()),
    }
}

/// The experimenter brief's GPU line for an idea that asked for a GPU.
pub fn gpu_brief_line(comp: &Comp, need: &gpu::Need) -> Option<String> {
    if !need.gpu || comp.gpu_hours_week <= 0.0 {
        return None;
    }
    Some(format!(
        "GPU: this idea may get a Kaggle T4×2 full run (~{:.1} h estimated; smoke runs stay on CPU). Use `hk.DEVICE` and `hk.N_GPU` for devices \
         (never hard-code `.cuda()` or `device=\"cuda\"`: the lint refuses it), `hk.amp()` for fp16 with a gradient scaler, \
         `hk.parallel_folds(fn, hk.cv_splits(train))` to run fold k on GPU k % 2, and stop training on `hk.time_left()`. \
         Check device code locally with `HK_DEVICE=cuda python3 _sample/run_local.py <exp>/solution.py` (a tiny sample: never train locally).",
        need.hours
    ))
}

/// At most 1 run in flight per family and per parent. Pure.
pub fn conflict(idea: &Idea, flying: &[Lane]) -> Option<String> {
    for l in flying.iter().filter(|l| l.in_flight() && l.idea_id.as_deref() != Some(idea.id.as_str())) {
        if let (Some(a), Some(b)) = (idea.draft.parent.as_deref(), l.parent.as_deref()) {
            if a == b {
                return Some(format!("{} already runs from parent {a}", l.exp));
            }
        }
        if let (Some(a), Some(b)) = (idea.draft.family.as_deref().filter(|s| !s.trim().is_empty()), l.family_claim.as_deref()) {
            if a.trim().eq_ignore_ascii_case(b.trim()) {
                return Some(format!("{} already runs in family {a}", l.exp));
            }
        }
    }
    None
}

#[derive(Clone, Debug, PartialEq)]
pub struct Capacity {
    pub free: usize,
    pub gpu_busy: bool,
}

/// Free experiment lanes: `lanes` minus those in flight (a lane waiting for GPU quota holds no
/// lane, so CPU ideas continue); at most 1 GPU run. Pure.
pub fn capacity(comp: &Comp, flying: &[Lane]) -> Capacity {
    // A lane held for the user's re-run on Kaggle (`cancel_hold`) runs nothing: no lane.
    let busy = flying.iter().filter(|l| l.in_flight() && !l.gpu_waiting() && l.cancel_hold.is_none()).count();
    Capacity { free: (comp.lanes.max(1) as usize).saturating_sub(busy), gpu_busy: flying.iter().any(|l| l.in_flight() && l.cancel_hold.is_none() && (l.on_gpu() || l.gpu_waiting())) }
}

/// A queued harness rerun of a GPU notebook's reproduction that may take one lane beyond
/// `comp.lanes` when every lane is busy: it has no worker (no Claude spend, which is what the
/// lane cap bounds), the GPU slot is free, and its CPU-fallback runs measured nothing, so it
/// should not wait hours behind multi-hour CPU runs. At most one such extra lane.
pub fn extra_gpu_rerun(ws: &Ws, comp: &Comp) -> Result<Option<Idea>> {
    if crate::cv::draining(ws) {
        return Ok(None);
    }
    let flying = in_flight(ws)?;
    let cap = capacity(comp, &flying);
    if cap.free > 0 || cap.gpu_busy || flying.iter().filter(|l| l.in_flight() && l.cancel_hold.is_none()).count() > comp.lanes.max(1) as usize {
        return Ok(None);
    }
    Ok(crate::ideas::dispatch_order(ws)?.into_iter().find(|i| {
        i.source == crate::model::IdeaSource::Harness
            && i.draft.refs.iter().filter_map(|r| r.strip_prefix("rerun:")).any(|src| crate::step::rerun_gpu_notebook(ws, src).is_some())
            && conflict(i, &flying).is_none()
    }))
}

/// Choose the next idea: the daemon's selection (user share, exploration quotas with runs in
/// flight, the trap), then skip ideas that conflict with runs in flight; with the GPU lane busy,
/// GPU ideas wait and CPU ideas continue.
pub fn select(ws: &Ws, comp: &Comp, st: &State, phase: &str) -> Result<Selection> {
    let flying = in_flight(ws)?;
    let cap = capacity(comp, &flying);
    let sel = crate::daemon::select_idea(ws, comp, st, phase)?;
    let Selection::Run(first) = sel else { return Ok(sel) };
    let ok = |i: &Idea| conflict(i, &flying).is_none() && !(cap.gpu_busy && gpu::need_of(&i.draft).gpu && !gpu::need_of(&i.draft).cpu_ok);
    if ok(&first) {
        return Ok(Selection::Run(first));
    }
    if let Some(i) = crate::ideas::dispatch_order(ws)?.into_iter().find(|i| i.id != first.id && ok(i)) {
        return Ok(Selection::Run(i));
    }
    Ok(Selection::Idle(format!("every queued idea conflicts with a run in flight ({})", conflict(&first, &flying).unwrap_or_else(|| "the GPU lane is busy".into()))))
}

/// Runs in flight in the champion's family (parent in the champion family, or the champion itself).
fn in_flight_same_family(ws: &Ws, flying: &[Lane], except: &str) -> u32 {
    let Some(champ) = crate::context::load_state(ws).ok().and_then(|s| s.champion) else { return 0 };
    flying
        .iter()
        .filter(|l| l.exp != except && l.in_flight() && l.reseed_of().is_none())
        .filter(|l| match l.parent.as_deref() {
            Some(p) if p == champ.exp => true,
            Some(p) => crate::family::analysis_of(ws, p).ok().flatten().map(|a| a.in_champion_family).unwrap_or(false),
            None => false,
        })
        .count() as u32
}

/// The ref that marks a no-parent restart (wave2-C N1).
pub const RESTART_REF: &str = "restart";

/// Is this idea a no-parent restart? Pure.
pub fn is_restart(d: &IdeaDraft) -> bool {
    d.refs.iter().any(|r| r == RESTART_REF)
}

/// The harness's no-parent restart idea, queued when the search has stalled for long
/// (`daemon::restart_due`). Its brief (`context::restart_brief`) carries no parent, code map or
/// component library: the data card, the tombstones and the untapped signal instead.
pub fn restart_idea(stalled: u32) -> IdeaDraft {
    IdeaDraft {
        text: format!("Restart from scratch with a complete new pipeline (no parent), after {stalled} scored runs without a promotion"),
        mechanism: "the search has stalled around the champion's lineage; a pipeline designed from the data, the metric and the \
                    falsified claims alone can reach a basin that small edits of the champion cannot"
            .into(),
        test: "a full run whose holdout beats the champion, or whose residuals correlate below 0.95 with the champion's (blend value)".into(),
        family: Some("restart".into()),
        parent: None,
        priority: Some(1),
        refs: vec![RESTART_REF.into()],
        research: None,
        runtime_h: None,
    }
}

/// Dispatch an idea into a free lane: the experiment starts and its worker phase runs as a task
/// (harness reruns skip the worker and go straight to smoke on CPU).
pub async fn dispatch(ws: &Ws, comp: &Comp, idea: &Idea) -> Result<String> {
    if crate::cv::draining(ws) {
        bail!("a CV change waits for the lanes to drain");
    }
    let text = crate::daemon::idea_prompt_text(idea);
    // A restart never gets a parent copy, whatever its draft says.
    let parent = if is_restart(&idea.draft) { None } else { idea.draft.parent.as_deref() };
    let rerun = idea.draft.refs.iter().find_map(|r| r.strip_prefix("rerun:")).map(String::from);
    step::check_parent(ws, comp, parent)?;
    let meta = step::new_exp(ws, &text, parent, Some(&idea.id))?;
    let exp = meta.exp.clone();
    let champ = crate::context::load_state(ws)?.champion.map(|c| c.exp);
    let mut lane = Lane {
        exp: exp.clone(),
        idea_id: Some(idea.id.clone()),
        stage: Stage::Worker,
        kind: "worker".into(),
        parent: parent.map(String::from),
        family_claim: idea.draft.family.clone(),
        gpu_need: gpu::need_of(&idea.draft),
        colab_req: if colab_can_run(comp) { crate::colab::request_of(&idea.draft.refs) } else { None },
        champion_at_dispatch: champ,
        dispatched: Some(now()),
        owner_pid: std::process::id(),
        owner_start: Some(paths::my_start()),
        ..Default::default()
    };
    // A public notebook that runs on a GPU fails on CPU (and falls back): its reproduction
    // inherits the GPU, for the notebook time limit.
    if !lane.gpu_need.gpu && !lane.gpu_need.cpu_ok {
        if let Some(nb) = crate::nbinputs::needs_gpu(ws, &meta) {
            lane.gpu_need = gpu::Need { gpu: true, hours: comp.code.as_ref().map(|c| c.gpu_limit_h).filter(|h| *h > 0.0).unwrap_or(9.0).min(gpu::RESERVE_MAX_H), cpu_ok: false };
            ops::event(ws, "gpu_from_notebook", json!({"exp": exp, "notebook": nb, "hours": lane.gpu_need.hours}))?;
        }
    }
    if let Some(src) = rerun {
        let sol = ws.exp_dir(&src).join("solution.py");
        if !sol.exists() {
            bail!("rerun source {src} has no solution.py");
        }
        std::fs::copy(&sol, ws.exp_dir(&exp).join("solution.py"))?;
        let s = std::fs::read_to_string(&sol)?;
        std::fs::write(kernel_solution_path(ws, &exp), format!("{}{s}", crate::hklib::kernel_preamble(ws, &s)?))?;
        let mut m = meta.clone();
        m.notes = format!("harness rerun of {src}; code unchanged");
        step::save_meta_pub(ws, &m)?;
        lane.kind = format!("rerun:{src}");
        lane.stage = Stage::Smoke;
        // Reruns are CPU, except a rerun of a GPU notebook's reproduction (set above).
        if crate::nbinputs::needs_gpu(ws, &meta).is_none() {
            lane.gpu_need = gpu::Need::default();
        }
        save(ws, &lane)?;
        return Ok(exp);
    }
    lane.wc = WorkerCtx::new(ws, comp, &meta)?;
    save(ws, &lane)?;
    spawn_worker(ws, comp, &exp);
    Ok(exp)
}

/// V1: start the next queued reseed (reseed.rs) in a free lane, if the phase allows it
/// (`reseed::lane_allowed`: in converge and ensemble only when no idea is waiting). The
/// champion's solution runs unchanged as one full kernel (no smoke: the code already ran)
/// with `seed_offset` k, on the champion's accelerator. No idea, no worker, no audit.
/// Call only with a free lane (`room`). Returns the experiment started.
pub fn dispatch_reseed(ws: &Ws, comp: &Comp, st: &State, phase: &str) -> Result<Option<String>> {
    if st.reseed_queue.is_empty() || crate::cv::draining(ws) || !matches!(comp.scorer, ScorerType::Holdout | ScorerType::Adapter) {
        return Ok(None);
    }
    if !crate::reseed::lane_allowed(phase, false) {
        return Ok(None);
    }
    if !crate::reseed::lane_allowed(phase, true) && crate::ideas::pick_next(ws, st.since_user, now())?.is_some() {
        return Ok(None);
    }
    let Some((src, k)) = crate::reseed::take_next(ws)? else { return Ok(None) };
    let sol = ws.exp_dir(&src).join("solution.py");
    let meta = step::new_exp(ws, &format!("rerun of {src} with seed offset {k} (reseed: banked, never promoted)"), Some(&src), None)?;
    let exp = meta.exp.clone();
    let r: Result<()> = (|| {
        std::fs::copy(&sol, ws.exp_dir(&exp).join("solution.py"))?;
        let s = std::fs::read_to_string(&sol)?;
        paths::ensure_dir(&ws.jobs_dir().join(&exp))?;
        std::fs::write(kernel_solution_path(ws, &exp), format!("{}{s}", crate::hklib::kernel_preamble(ws, &s)?))?;
        let mut m = meta.clone();
        m.notes = format!("harness reseed of {src}: code unchanged, seed = competition seed + {k}");
        step::save_meta_pub(ws, &m)?;
        crate::reseed::record_dispatch(ws, &exp, &src, k)?;
        // The champion's accelerator (a GPU solution would time out on CPU); Colab is never
        // requested for a reseed.
        let gpu_need = load(ws, &src).map(|l| l.gpu_need).unwrap_or_default();
        save(
            ws,
            &Lane {
                exp: exp.clone(),
                stage: Stage::Full,
                kind: format!("reseed:{src}:{k}"),
                parent: Some(src.clone()),
                gpu_need,
                champion_at_dispatch: st.champion.as_ref().map(|c| c.exp.clone()),
                dispatched: Some(now()),
                owner_pid: std::process::id(),
                owner_start: Some(paths::my_start()),
                seed_offset: k,
                ..Default::default()
            },
        )
    })();
    if let Err(e) = r {
        // Dropped, not requeued: a reseed that can't start would retry every tick.
        return Err(e.context(format!("reseed {k} of {src} dropped")));
    }
    ops::event(ws, "reseed_start", json!({"exp": exp, "of": src, "seed_offset": k}))?;
    Ok(Some(exp))
}

// ---------------------------------------------------------------- advancing lanes

/// The training data size for the GPU code scan (split profile).
fn data_size(ws: &Ws) -> (u64, u64) {
    let p: serde_json::Value = store::load_json(&ws.split_dir().join("profile.json")).unwrap_or(json!({}));
    (p["n_train"].as_u64().unwrap_or(0), p["n_cols"].as_u64().unwrap_or(0))
}

fn fail_lane(ws: &Ws, lane: &mut Lane, meta: &ExpMeta, mode: Mode, kr: KernelRun) -> Result<()> {
    let status = if mode == Mode::Smoke { ExpStatus::SmokeFailed } else { ExpStatus::RunFailed };
    let mut row = step::base_row_pub(meta, status, Some(store::tail(&kr.error, 800)));
    row.kernel_ref = Some(kr.kernel_ref);
    lane.failed_row = Some(row);
    lane.stage = Stage::Failed;
    save(ws, lane)
}

/// Can the Colab lane run this competition's experiments at all? Adapter competitions and
/// code competitions (internet off) are Kaggle-only; `try_colab` refuses them, so an OOM retry
/// there would only rerun the same Kaggle kernel.
fn colab_can_run(comp: &Comp) -> bool {
    comp.scorer != crate::model::ScorerType::Adapter && comp.code.is_none()
}

/// A kernel failed: resume the worker to debug (bounded), or end the experiment.
fn kernel_failed(ws: &Ws, comp: &Comp, lane: &mut Lane, mode: Mode, kr: KernelRun) -> Result<()> {
    let meta = step::load_meta(ws, &lane.exp)?;
    // Out of memory on Kaggle: one retry on a Colab high-RAM machine (docs/colab.md).
    let was_kaggle = lane.full.as_ref().map(|p| !p.accel.starts_with("colab:")).unwrap_or(false);
    if mode == Mode::Full && was_kaggle && !lane.colab_oom_retried && lane.reseed_of().is_none() && lane.colab_runs == 0 && colab_can_run(comp) && crate::colab::load_cfg().enabled && kjobs::is_oom(&format!("{}\n{}", kr.error, kr.log_tail)) {
        let gpu = lane.full.as_ref().map(|p| p.accel != "Cpu").unwrap_or(false);
        lane.colab_oom_retried = true;
        lane.colab_want = Some(if gpu { crate::colab::Machine { accel: "T4".into(), high_mem: true } } else { crate::colab::Machine::cpu_hm() });
        lane.full = None;
        lane.wait = Some("out of memory on Kaggle: retrying on a Colab high-RAM machine".into());
        save(ws, lane)?;
        return Ok(());
    }
    if !lane.harness_run() && lane.wc.debug_after_kernel(&lane.exp, mode, &kr) {
        lane.stage = Stage::Worker;
        lane.smoke = None;
        lane.full = None;
        lane.owner_pid = std::process::id();
        lane.owner_start = Some(paths::my_start());
        // G28: while the usage governor waits, the debug round waits in its lane.
        lane.pending_spawn = crate::usage::claude_wait().is_some();
        save(ws, lane)?;
        if !lane.pending_spawn {
            spawn_worker(ws, comp, &lane.exp);
        }
        return Ok(());
    }
    fail_lane(ws, lane, &meta, mode, kr)
}

pub(crate) enum ColabTry {
    Started,
    /// Waiting for the user's approval (a `colab_run` gate).
    Gated,
    NotNow(String),
}

/// Try to run the lane's full kernel on Colab (docs/colab.md): one run per experiment, never
/// for a code competition (Colab has internet), a gate for machines outside `colab.json`
/// `auto`, then the CU admission in `colab_job::reserve`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn try_colab(ws: &Ws, comp: &Comp, split: &kernel::Split, lane: &mut Lane, sol: &str, m: crate::colab::Machine, hours: f64, why: &str) -> Result<ColabTry> {
    let cfg = crate::colab::load_cfg();
    if !cfg.enabled {
        return Ok(ColabTry::NotNow("the Colab lane is off".into()));
    }
    if comp.scorer == crate::model::ScorerType::Adapter {
        return Ok(ColabTry::NotNow("the Colab lane does not run adapter competitions yet".into()));
    }
    if lane.colab_runs >= 1 {
        return Ok(ColabTry::NotNow("this experiment already had its Colab run".into()));
    }
    if comp.code.is_some() {
        return Ok(ColabTry::NotNow("a code competition runs with internet off: Kaggle only".into()));
    }
    let hours = hours.clamp(0.25, 12.0);
    let rate = crate::colab::rate_for(&cfg, &m.key(), &Default::default());
    if !crate::colab::check_auto(&cfg, &m) {
        match lane.colab_gate.clone() {
            None => {
                let used = crate::colab::month_used(&crate::colab::load_ledger(), now());
                let est = crate::colab::reservation(hours, rate);
                let id = ops::open_gate(
                    ws,
                    "colab_run",
                    &format!("Run {} on Colab {} (about {hours:.1} h, up to {est:.1} CU; {used:.1} of {:.0} CU used this month)?", lane.exp, m.key(), cfg.monthly_cap_cu),
                    json!({"exp": lane.exp, "machine": m, "hours": hours, "cu": est, "why": why}),
                )?;
                lane.colab_gate = Some(id.clone());
                lane.wait = Some(format!("Colab {}: waiting for your approval ({id})", m.key()));
                return Ok(ColabTry::Gated);
            }
            Some(id) => match ops::gates(ws)?.get(&id).map(|g| (g.status.clone(), g.ts)) {
                Some((GateStatus::Approved, _)) => {}
                // Unanswered for COLAB_WAIT_H: the lane stops holding on it (Kaggle instead).
                Some((GateStatus::Open, opened)) if colab_gate_expired(opened, now()) => {
                    supersede_colab_gate(ws, lane, &format!("expired: no answer in {COLAB_WAIT_H} h, so the run went to Kaggle"))?;
                    lane.colab_req = None;
                    lane.colab_want = None;
                    return Ok(ColabTry::NotNow(format!("no answer on Colab {} for {COLAB_WAIT_H} h ({id} expired)", m.key())));
                }
                Some((GateStatus::Open, _)) => return Ok(ColabTry::Gated),
                _ => {
                    lane.colab_req = None;
                    lane.colab_want = None;
                    return Ok(ColabTry::NotNow(format!("you declined Colab {} ({id})", m.key())));
                }
            },
        }
    }
    let timeout_s = (hours * 3600.0 * 1.3).min(12.0 * 3600.0) as u64;
    let mut opts = kernel::RunOpts::for_timeout(comp, Mode::Full, timeout_s);
    opts.seed_offset = lane.seed_offset;
    if m.is_gpu() {
        opts.device = "cuda".into();
    }
    // Label isolation (isolate.rs): the VM downloads the data kernel's output, never the
    // competition (whose train file holds the holdout labels).
    let data = if comp.scorer == crate::model::ScorerType::Holdout {
        match crate::isolate::ensure(ws, comp, &Kaggle::new()?, split).await? {
            crate::isolate::Data::Ready(k) => Some(k),
            crate::isolate::Data::Building(why) => return Ok(ColabTry::NotNow(format!("label isolation: {why}"))),
        }
    } else {
        None
    };
    opts.isolated = data.is_some();
    let code = kernel::assemble_experiment_with(comp, split, &lane.exp, Mode::Full, sol, &opts)?;
    let req = crate::colab_job::StartReq {
        slug: &ws.slug,
        exp: &lane.exp,
        mode: Mode::Full.as_str(),
        machine: m.clone(),
        code: &code,
        timeout_s,
        competition: if data.is_some() { None } else { Some(comp.competition.clone()) },
        datasets: vec![],
        kernels: data.into_iter().collect(),
        allow: crate::step::full_outputs(ws),
    };
    match crate::colab_job::reserve(req).await? {
        Err(reason) => Ok(ColabTry::NotNow(reason)),
        Ok(session) => {
            let kref = format!("{}{session}", crate::colab_job::KREF_PREFIX);
            step::append_pending_pub(ws, &lane.exp, Mode::Full, &kref, lane.idea_id.as_deref(), PendingStatus::Pending, None, None, Some(format!("Colab {} ({why})", m.key())))?;
            lane.full = Some(Pushed { kref, version: None, accel: format!("colab:{}", m.key()), timeout_s, key: step::push_key(&lane.exp, Mode::Full, &code), pushed_at: now(), reserved_h: 0.0, budget_s: opts.budget_s });
            lane.colab_runs += 1;
            lane.wait = Some(format!("Colab {}: {why}", m.key()));
            lane.wait_until = None;
            println!("  {}: full kernel on Colab {} ({why})", lane.exp, m.key());
            Ok(ColabTry::Started)
        }
    }
}

pub(crate) enum ColabPoll {
    Running(String),
    /// The job never ran (no capacity, VM reclaimed): back to the Kaggle path.
    Retry(String),
    Done(KernelRun),
}

/// One step of a lane's Colab job; a finished one becomes a KernelRun like a Kaggle kernel's.
pub(crate) async fn poll_colab(ws: &Ws, exp: &str, p: &Pushed, idea_id: Option<&str>) -> Result<ColabPoll> {
    let session = p.kref.trim_start_matches(crate::colab_job::KREF_PREFIX);
    let job_dir = ws.jobs_dir().join(exp).join(Mode::Full.as_str());
    let out = job_dir.join("out");
    paths::ensure_dir(&out)?;
    let st = match crate::colab_job::advance(session, &out).await {
        Ok(s) => s,
        // A CLI hiccup: try again next tick.
        Err(e) => return Ok(ColabPoll::Running(format!("Colab: {e:#}"))),
    };
    match st {
        crate::colab_job::State::Running(why) => Ok(ColabPoll::Running(format!("Colab: {why}"))),
        crate::colab_job::State::Failed { error, retryable } => {
            step::append_pending_pub(ws, exp, Mode::Full, &p.kref, idea_id, PendingStatus::Failed, Some(false), None, Some(store::tail(&error, 300)))?;
            if retryable {
                return Ok(ColabPoll::Retry(error));
            }
            Ok(ColabPoll::Done(KernelRun { ok: false, result: None, error: format!("Colab: {error}"), log_tail: String::new(), log_text: String::new(), kernel_ref: p.kref.clone(), out_dir: out, elapsed_s: (now() - p.pushed_at).num_seconds().max(0) as f64 }))
        }
        crate::colab_job::State::Done { exit, error, log, elapsed_s } => {
            std::fs::write(job_dir.join("log.txt"), store::tail(&log, 200_000))?;
            let mut result = kernel::parse_result(&log);
            let (mut ok, mut err) = match (&result, exit, &error) {
                (_, _, Some(e)) => (false, format!("Colab bootstrap: {e}")),
                (Some(r), Some(0), _) if r.ok => (true, String::new()),
                (Some(r), _, _) if !r.ok => (false, r.error.clone().unwrap_or_else(|| "score cell reported failure".into())),
                (None, Some(0), _) => (false, "Colab job finished but printed no HK_RESULT line".into()),
                (_, x, _) => (false, format!("Colab job exited with {x:?}")),
            };
            if ok {
                if let Err(e) = step::score_locally(ws, Mode::Full, &out, result.as_mut()) {
                    ok = false;
                    err = format!("{e:#}");
                }
            }
            let score = result.as_ref().and_then(|r| r.holdout_score);
            step::append_pending_pub(ws, exp, Mode::Full, &p.kref, idea_id, PendingStatus::Done, Some(ok), score, if ok { None } else { Some(store::tail(&err, 300)) })?;
            store::append_jsonl(&ws.jobs(), &JobRecord { ts: now(), exp: Some(exp.into()), kind: "full".into(), kernel_ref: p.kref.clone(), status: if ok { "Complete".into() } else { "Error".into() }, elapsed_s: Some(elapsed_s), accel: p.accel.clone() })?;
            println!("  {exp}: full on {} {} ({elapsed_s:.0}s){}", p.accel, if ok { "ok" } else { "FAILED" }, score.map(|s| format!(" holdout {s:.5}")).unwrap_or_default());
            Ok(ColabPoll::Done(KernelRun { ok, result, error: err, log_tail: store::tail(&log, 8000), log_text: log, kernel_ref: p.kref.clone(), out_dir: out, elapsed_s }))
        }
    }
}

/// Commit a failed lane's row and requeue/close its idea. Returns the committed row.
fn commit_failed(ws: &Ws, lane: &mut Lane, requeue: bool) -> Result<Option<Committed>> {
    let Some(row) = lane.failed_row.clone() else { return Ok(None) };
    let c = step::commit_row(ws, row, lane.idea_id.as_deref())?;
    lane.committed = true;
    save(ws, lane)?;
    if crate::stages::settle_stopped(ws, lane.idea_id.as_deref(), &lane.exp)? {
        return Ok(Some(c));
    }
    if let Some(id) = &lane.idea_id {
        if requeue {
            crate::ideas::set_status(ws, id, IdeaStatus::Queued, None, Some(&format!("requeued: {} was interrupted by a harness restart", lane.exp)))?;
        } else {
            close_idea(ws, id, &c.row)?;
        }
    }
    Ok(Some(c))
}

/// Runs of one idea that a worker block may end before the idea stays closed. A block is a
/// harness fault (famkey::harness_fault: the idea was never tested), so the idea goes back to
/// the queue; one that keeps blocking is closed so it can't loop.
pub const MAX_BLOCKED_RUNS: usize = 2;

/// Worker-blocked rows of this idea (same idea text) in the ledger. Pure over the rows.
pub fn blocked_runs(rows: &[LedgerRow], idea: &str) -> usize {
    rows.iter().filter(|r| r.idea == idea && r.failure.as_deref().map(|f| f.starts_with(step::WORKER_BLOCKED)).unwrap_or(false)).count()
}

/// Close an idea from its experiment's row (public-derived refusals are rejections; a worker
/// block requeues it, up to `MAX_BLOCKED_RUNS`).
pub fn close_idea(ws: &Ws, id: &str, row: &LedgerRow) -> Result<()> {
    if row.failure.as_deref().map(|f| f.starts_with(step::WORKER_BLOCKED)).unwrap_or(false) {
        let rows: Vec<LedgerRow> = store::read_jsonl(&ws.ledger()).unwrap_or_default();
        if blocked_runs(&rows, &row.idea) < MAX_BLOCKED_RUNS {
            crate::ideas::set_status(ws, id, IdeaStatus::Queued, None, Some(&format!("requeued: {} was blocked (a harness fault, the idea was never tested)", row.exp)))?;
            ops::event(ws, "idea_requeued_blocked", json!({"idea": id, "exp": row.exp}))?;
            return Ok(());
        }
    }
    match row.failure.as_deref().filter(|f| crate::provenance::is_public_derived(Some(f))) {
        Some(f) => {
            crate::ideas::set_status(ws, id, IdeaStatus::Rejected, Some(&row.exp), Some(&store::tail(f, 600)))?;
            ops::event(ws, "idea_public_derived", json!({"idea": id, "exp": row.exp}))?;
        }
        None => crate::ideas::set_status(ws, id, IdeaStatus::Done, Some(&row.exp), Some(&step::outcome_text(row)))?,
    }
    Ok(())
}

/// One-time recovery (0.1.67): ideas closed by a worker block before blocks requeued them go
/// back to the queue, within `MAX_BLOCKED_RUNS`. Returns how many. Marker: blocked_requeue_v1.
pub fn requeue_blocked_once(ws: &Ws) -> Result<usize> {
    let marker = ws.root.join("blocked_requeue_v1");
    if marker.exists() {
        return Ok(0);
    }
    let rows: Vec<LedgerRow> = store::read_jsonl(&ws.ledger()).unwrap_or_default();
    let by_exp: std::collections::HashMap<&str, &LedgerRow> = rows.iter().map(|r| (r.exp.as_str(), r)).collect();
    let mut n = 0;
    for i in crate::ideas::list(ws)?.into_iter().filter(|i| i.status == IdeaStatus::Done) {
        let Some(r) = i.exp.as_deref().and_then(|e| by_exp.get(e)) else { continue };
        if r.failure.as_deref().map(|f| f.starts_with(step::WORKER_BLOCKED)).unwrap_or(false) && blocked_runs(&rows, &r.idea) < MAX_BLOCKED_RUNS {
            crate::ideas::set_status(ws, &i.id, IdeaStatus::Queued, None, Some(&format!("requeued: {} was blocked by a harness fault (fixed), the idea was never tested", r.exp)))?;
            ops::event(ws, "idea_requeued_blocked", json!({"idea": i.id, "exp": r.exp, "recovery": true}))?;
            n += 1;
        }
    }
    std::fs::write(&marker, format!("{n}\n"))?;
    Ok(n)
}

/// Move every lane forward without blocking. Returns the rows committed (failures).
/// The Colab sweep (stop harness VMs with no live job), at most every 10 minutes per process.
pub(crate) async fn colab_sweep_due() {
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    {
        let mut l = LAST.lock().unwrap();
        if l.map(|t| t.elapsed() < std::time::Duration::from_secs(600)).unwrap_or(false) {
            return;
        }
        *l = Some(std::time::Instant::now());
    }
    if !crate::colab::load_cfg().enabled && crate::colab_job::all().iter().all(|j| !j.phase.active()) {
        return;
    }
    match crate::colab_job::sweep().await {
        Ok(v) if !v.is_empty() => println!("colab sweep stopped {v:?}"),
        Ok(_) => {}
        Err(e) => println!("colab sweep: {e:#}"),
    }
}

pub async fn advance(ws: &Ws, comp: &Comp, kg: &Kaggle) -> Result<Vec<Committed>> {
    colab_sweep_due().await;
    let mut out = vec![];
    let split = step::load_split(ws).ok();
    let mut quota: Option<gpu::Quota> = None;
    // A kernel came back public: no experiment kernel is pushed until the user answers.
    let private_hold = crate::streaks::open_gate_of(ws, "kernel_private").map(|g| g.id);
    let hold_wait = |id: &str| format!("waiting for your answer: a kernel came back public (gate {id}); nothing is pushed until then");
    for mut lane in all(ws)? {
        if !lane.in_flight() {
            continue;
        }
        let exp = lane.exp.clone();
        // Stopped by the user (expstop.rs): closed again, whatever a task saved since.
        if crate::expstop::stopped(ws, &exp).is_some() {
            if let Err(e) = crate::expstop::settle(ws, &exp) {
                println!("  {exp}: settling the stop: {e:#}");
            }
            continue;
        }
        let r: Result<()> = async {
            let pushes = matches!((lane.stage, &lane.smoke, &lane.full), (Stage::Smoke, None, _) | (Stage::Full, _, None));
            if let (true, Some(id)) = (pushes, private_hold.as_deref()) {
                if lane.wait.as_deref() != Some(hold_wait(id).as_str()) {
                    lane.wait = Some(hold_wait(id));
                    save(ws, &lane)?;
                }
                return Ok(());
            }
            match lane.stage {
                Stage::Worker => {
                    if task_running(ws, &exp) {
                        return Ok(());
                    }
                    let mine = lane.owner_pid == std::process::id() && lane.owner_start.map(|s| s == paths::my_start()).unwrap_or(true);
                    if !mine && lane.owner_pid != 0 && paths::pid_alive_since(lane.owner_pid, lane.owner_start) {
                        return Ok(());
                    }
                    // A debug round waiting for the governor (G28): spawn it once Claude may run.
                    if lane.pending_spawn {
                        if crate::usage::claude_wait().is_none() {
                            lane.pending_spawn = false;
                            lane.owner_pid = std::process::id();
                            lane.owner_start = Some(paths::my_start());
                            save(ws, &lane)?;
                            spawn_worker(ws, comp, &exp);
                        }
                        return Ok(());
                    }
                    // Our own worker task may have just finished and moved the lane on since
                    // `all()` read it: judge the lane as it is now, never the stale copy.
                    if mine {
                        match load(ws, &exp) {
                            Ok(fresh) if fresh.stage != Stage::Worker || !fresh.in_flight() => return Ok(()),
                            Ok(fresh) => lane = fresh,
                            Err(_) => return Ok(()),
                        }
                        if task_running(ws, &exp) {
                            return Ok(());
                        }
                    }
                    // Interrupted by a restart during the worker phase: no ledger row, the
                    // idea goes back to the queue (the restart is not the idea's fault).
                    requeue_interrupted(ws, &mut lane, "was interrupted by a harness restart during the worker phase")?;
                    save(ws, &lane)?;
                }
                Stage::Failed => {
                    if let Some(c) = commit_failed(ws, &mut lane, false)? {
                        out.push(c);
                    }
                }
                Stage::Smoke => {
                    let split = split.as_ref().context("no split")?;
                    match lane.smoke.clone() {
                        None if run_hours(ws, &lane).map(|h| h > kernel::LONG_RUN_H).unwrap_or(false) => {
                            let h = run_hours(ws, &lane).unwrap_or_default();
                            ops::event(ws, "smoke_skipped", json!({"exp": exp, "runtime_h": h, "timeout_s": kernel::full_timeout_for(comp, Some(h))}))?;
                            println!("  {exp}: expected runtime {h:.1} h: no smoke, straight to the full run");
                            lane.stage = Stage::Full;
                            lane.full = None;
                            save(ws, &lane)?;
                        }
                        None => {
                            if lane.wait_until.map(|u| u > now()).unwrap_or(false) {
                                return Ok(());
                            }
                            let sol = std::fs::read_to_string(kernel_solution_path(ws, &exp))?;
                            let opts = kernel::RunOpts::for_timeout(comp, Mode::Smoke, kernel::SMOKE_TIMEOUT_S);
                            match step::push_exp_kernel(ws, comp, kg, split, &exp, Mode::Smoke, &sol, lane.idea_id.as_deref(), Accel::Cpu, kernel::SMOKE_TIMEOUT_S, &opts).await {
                                Ok(p) => {
                                    lane.smoke = Some(p);
                                    lane.wait = None;
                                    lane.wait_until = None;
                                }
                                Err(e) if kjobs::is_capacity_err(&e) || kjobs::is_transient_err(&e) => {
                                    lane.wait = Some(format!("smoke push requeued: {e:#}"));
                                    if !kjobs::is_no_slot(&e) {
                                        lane.wait_until = Some(now() + chrono::Duration::minutes(10));
                                        ops::event(ws, "push_requeued", json!({"exp": exp, "mode": "smoke", "error": store::tail(&format!("{e:#}"), 300)}))?;
                                    }
                                }
                                Err(e) => return Err(e),
                            }
                            save(ws, &lane)?;
                        }
                        Some(p) => {
                            if let Poll::Done(kr) = step::poll_exp_kernel(ws, kg, &exp, Mode::Smoke, &p.kref, lane.idea_id.as_deref(), &Accel::Cpu, p.timeout_s, false).await? {
                                if kr.ok {
                                    let mut meta = step::load_meta(ws, &exp)?;
                                    meta.smoke_score = kr.result.as_ref().and_then(|r| r.holdout_score);
                                    step::save_meta_pub(ws, &meta)?;
                                    lane.stage = Stage::Full;
                                    lane.full = None;
                                    save(ws, &lane)?;
                                } else if smoke_timed_out(&kr, p.timeout_s) && !lane.long_run {
                                    // Ran the whole smoke budget without crashing: too long for a
                                    // smoke, not broken. Straight to a full run sized to it.
                                    lane.long_run = true;
                                    ops::event(ws, "smoke_timeout_long_run", json!({"exp": exp, "ran_s": kr.elapsed_s, "timeout_s": p.timeout_s, "full_timeout_s": kernel::full_timeout_for(comp, run_hours(ws, &lane))}))?;
                                    println!("  {exp}: smoke ran its full {} min without crashing: a long run, straight to the full run", p.timeout_s / 60);
                                    lane.stage = Stage::Full;
                                    lane.full = None;
                                    save(ws, &lane)?;
                                } else {
                                    kernel_failed(ws, comp, &mut lane, Mode::Smoke, kr)?;
                                }
                            }
                        }
                    }
                }
                Stage::Full => {
                    let split = split.as_ref().context("no split")?;
                    match lane.full.clone() {
                        None => {
                            if lane.wait_until.map(|u| u > now()).unwrap_or(false) {
                                return Ok(());
                            }
                            let sol = std::fs::read_to_string(kernel_solution_path(ws, &exp))?;
                            // Colab first when the idea asked for a machine Kaggle lacks, or a
                            // Kaggle run died of OOM (docs/colab.md).
                            // Colab jobs that keep not running (or a wait since the first try
                            // past COLAB_WAIT_H) end the Colab attempt: Kaggle instead.
                            if (lane.colab_want.is_some() || lane.colab_req.is_some()) && colab_gave_up(lane.colab_retries, lane.colab_wait_since, now()) {
                                lane.colab_want = None;
                                lane.colab_req = None;
                                lane.wait = Some(format!("Colab never ran this ({} tries in {COLAB_WAIT_H} h at most); trying Kaggle instead", lane.colab_retries));
                                ops::event(ws, "colab_given_up", json!({"exp": exp, "retries": lane.colab_retries}))?;
                            }
                            if let Some(m) = lane.colab_want.clone().or_else(|| lane.colab_req.clone()) {
                                let hours = if m.accel == "NONE" { kernel::FULL_TIMEOUT_S as f64 / 3600.0 } else { lane.gpu_need.hours.max(1.0) };
                                match try_colab(ws, comp, split, &mut lane, &sol, m, hours, "requested").await? {
                                    ColabTry::Started | ColabTry::Gated => {
                                        save(ws, &lane)?;
                                        return Ok(());
                                    }
                                    ColabTry::NotNow(why) => {
                                        // A machine only Colab has can't fall back: wait for it.
                                        let kaggle_can = lane.colab_want.is_some() || matches!(lane.colab_req.as_ref().map(|m| m.accel.as_str()), Some("T4"));
                                        let since = *lane.colab_wait_since.get_or_insert_with(now);
                                        if !kaggle_can && lane.colab_runs == 0 && !why.contains("declined") && !why.contains("expired") && !colab_wait_over(since, now()) {
                                            lane.wait = Some(format!("Colab: {why}"));
                                            lane.wait_until = Some(now() + chrono::Duration::minutes(30));
                                            save(ws, &lane)?;
                                            return Ok(());
                                        }
                                        lane.wait = Some(if kaggle_can { format!("Colab: {why}; running on Kaggle") } else { format!("Colab unavailable for {COLAB_WAIT_H} h ({why}); trying Kaggle instead") });
                                    }
                                }
                            }
                            let (rows, cols) = data_size(ws);
                            let gpu_hours = lane.gpu_need.hours;
                            let overflow_m = crate::colab::Machine { accel: "T4".into(), high_mem: !lane.colab_plain_t4 };
                            let mut plan = gpu_plan(comp, &lane.gpu_need, &sol, rows, cols);
                            // A GPU notebook's reproduction: the notebook's own GPU setting beats
                            // the code heuristic (its device code may be inside a pipeline).
                            if matches!(plan, GpuPlan::Cpu(_)) && lane.gpu_need.gpu && comp.gpu_hours_week > 0.0 {
                                if let Some(nb) = step::load_meta(ws, &exp).ok().and_then(|m| crate::nbinputs::needs_gpu(ws, &m)) {
                                    plan = GpuPlan::Gpu(format!("reproduces the GPU notebook {nb}"));
                                }
                            }
                            let (accel, timeout_s, reserved) = match &plan {
                                GpuPlan::Refuse(why) => {
                                    // Refused before any kernel ran (no GPU hours on this
                                    // competition): the harness's call, no attempt of the family.
                                    let meta = step::load_meta(ws, &exp)?;
                                    lane.failed_row = Some(step::base_row_pub(&meta, ExpStatus::RunFailed, Some(format!("{}: {why}", step::PUSH_REFUSED))));
                                    lane.stage = Stage::Failed;
                                    save(ws, &lane)?;
                                    return Ok(());
                                }
                                GpuPlan::Cpu(_) => (Accel::Cpu, kernel::full_timeout_for(comp, run_hours(ws, &lane)), 0.0),
                                GpuPlan::Gpu(_) => {
                                    if all(ws)?.iter().any(|l| l.exp != exp && l.on_gpu()) {
                                        // GPU overflow: the Kaggle GPU lane is busy, try Colab.
                                        let try_it = !colab_gave_up(lane.colab_retries, lane.colab_wait_since, now());
                                        if try_it && matches!(try_colab(ws, comp, split, &mut lane, &sol, overflow_m.clone(), gpu_hours, "overflow: the Kaggle GPU lane is busy").await?, ColabTry::Started | ColabTry::Gated) {
                                            save(ws, &lane)?;
                                            return Ok(());
                                        }
                                        lane.wait = Some("the GPU lane is busy".into());
                                        save(ws, &lane)?;
                                        return Ok(());
                                    }
                                    let q = match &quota {
                                        Some(q) => q.clone(),
                                        None => {
                                            let q = gpu::quota(kg).await?;
                                            quota = Some(q.clone());
                                            q
                                        }
                                    };
                                    match gpu::admit_for(ws, comp, lane.gpu_need.hours, &q, "train") {
                                        gpu::Admission::Admit { reserve_h, timeout_s } => {
                                            // Dev cap on GPU kernel timeouts (live verification runs).
                                            let cap = std::env::var("HK_MAX_GPU_TIMEOUT_S").ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(u64::MAX);
                                            (Accel::T4x2, timeout_s.min(cap), reserve_h)
                                        }
                                        gpu::Admission::Wait { why, until } => {
                                            // GPU overflow: a quota wait of more than an hour goes to Colab.
                                            if until.map(|u| u > now() + chrono::Duration::hours(1)).unwrap_or(true) && !colab_gave_up(lane.colab_retries, lane.colab_wait_since, now()) {
                                                if let ColabTry::Started | ColabTry::Gated = try_colab(ws, comp, split, &mut lane, &sol, overflow_m.clone(), gpu_hours, &format!("overflow: {why}")).await? {
                                                    save(ws, &lane)?;
                                                    return Ok(());
                                                }
                                            }
                                            lane.wait = Some(why);
                                            lane.wait_until = until.map(|u| u.min(now() + chrono::Duration::minutes(30)));
                                            save(ws, &lane)?;
                                            return Ok(());
                                        }
                                        gpu::Admission::Refuse(why) if lane.gpu_need.cpu_ok => {
                                            lane.wait = Some(format!("{why}; cpu_ok: running on CPU"));
                                            (Accel::Cpu, kernel::full_timeout_for(comp, run_hours(ws, &lane)), 0.0)
                                        }
                                        gpu::Admission::Refuse(why) => {
                                            // No GPU quota is not the idea's fault: no family attempt.
                                            let meta = step::load_meta(ws, &exp)?;
                                            lane.failed_row = Some(step::base_row_pub(&meta, ExpStatus::RunFailed, Some(format!("{}: no GPU: {why}", step::PUSH_REFUSED))));
                                            lane.stage = Stage::Failed;
                                            save(ws, &lane)?;
                                            return Ok(());
                                        }
                                    }
                                }
                            };
                            let timeout_s = match step::push_check(ws, comp, &step::load_meta(ws, &exp)?, accel.is_gpu(), lane.gpu_need.cpu_ok, timeout_s) {
                                Ok(t) => t,
                                Err(why) => {
                                    ops::event(ws, "push_refused", json!({"exp": exp, "why": why}))?;
                                    let meta = step::load_meta(ws, &exp)?;
                                    lane.failed_row = Some(step::base_row_pub(&meta, ExpStatus::RunFailed, Some(why)));
                                    lane.stage = Stage::Failed;
                                    save(ws, &lane)?;
                                    return Ok(());
                                }
                            };
                            let mut opts = kernel::RunOpts::for_timeout(comp, Mode::Full, timeout_s);
                            opts.seed_offset = lane.seed_offset;
                            if accel.is_gpu() {
                                opts.device = "cuda".into();
                            }
                            let q_used = quota.as_ref().map(|q| q.used_h);
                            match step::push_exp_kernel(ws, comp, kg, split, &exp, Mode::Full, &sol, lane.idea_id.as_deref(), accel.clone(), timeout_s, &opts).await {
                                Ok(mut p) => {
                                    // The run went to Kaggle: a Colab gate still open for it is moot.
                                    supersede_colab_gate(ws, &mut lane, "the run went to Kaggle instead")?;
                                    if accel.is_gpu() {
                                        gpu::reserve(ws, &exp, &p.kref, &accel, reserved, q_used, "train")?;
                                        p.reserved_h = reserved;
                                    }
                                    lane.full = Some(p);
                                    lane.wait = Some(match &plan {
                                        GpuPlan::Gpu(w) | GpuPlan::Cpu(w) | GpuPlan::Refuse(w) => w.clone(),
                                    });
                                    lane.wait_until = None;
                                }
                                // Capacity refusals are requeued, never counted as failures.
                                Err(e) if kjobs::is_capacity_err(&e) || kjobs::is_transient_err(&e) => {
                                    lane.wait = Some(format!("full push requeued: {e:#}"));
                                    // No free session now: retry next tick, so this competition's
                                    // fair-share claim stays fresh. Kaggle's own refusal backs off.
                                    if !kjobs::is_no_slot(&e) {
                                        lane.wait_until = Some(now() + chrono::Duration::minutes(10));
                                        ops::event(ws, "push_requeued", json!({"exp": exp, "mode": "full", "error": store::tail(&format!("{e:#}"), 300)}))?;
                                    }
                                }
                                Err(e) => return Err(e),
                            }
                            save(ws, &lane)?;
                        }
                        Some(p) if p.accel.starts_with("colab:") => {
                            match poll_colab(ws, &exp, &p, lane.idea_id.as_deref()).await? {
                                ColabPoll::Running(why) => {
                                    if lane.wait.as_deref() != Some(why.as_str()) {
                                        lane.wait = Some(why);
                                        save(ws, &lane)?;
                                    }
                                }
                                ColabPoll::Retry(why) => {
                                    // No capacity (or the VM was reclaimed): the run didn't happen, so it
                                    // doesn't count; try again in 10 minutes (Kaggle meanwhile if it can).
                                    lane.full = None;
                                    lane.colab_runs = lane.colab_runs.saturating_sub(1);
                                    // Capped (colab_gave_up): counted, and the wait runs from the first try.
                                    lane.colab_retries += 1;
                                    lane.colab_wait_since.get_or_insert(p.pushed_at);
                                    if p.accel == "colab:T4-hm" && why.contains("no capacity") {
                                        lane.colab_plain_t4 = true;
                                    }
                                    lane.wait = Some(format!("Colab: {why}"));
                                    lane.wait_until = Some(now() + chrono::Duration::minutes(10));
                                    save(ws, &lane)?;
                                }
                                ColabPoll::Done(kr) => match (kr.ok, kr.result.clone().and_then(|r| r.holdout_score.map(|h| (r, h)))) {
                                    (true, Some((res, holdout))) => {
                                        lane.scored = Some(ScoredRec { holdout, result: res, kernel_ref: kr.kernel_ref.clone(), log_tail: store::tail(&kr.log_tail, 8000), elapsed_s: kr.elapsed_s, finished: now() });
                                        lane.stage = Stage::Scored;
                                        save(ws, &lane)?;
                                        enqueue(ws, &exp)?;
                                        preliminary_card(ws, &lane)?;
                                    }
                                    _ => kernel_failed(ws, comp, &mut lane, Mode::Full, kr)?,
                                },
                            }
                        }
                        Some(_) if lane.cancel_hold.is_some() => held_poll(ws, kg, &mut lane).await?,
                        Some(p) => {
                            let accel = Accel::from_label(&p.accel).unwrap_or(Accel::Cpu);
                            if let Poll::Done(mut kr) = step::poll_exp_kernel(ws, kg, &exp, Mode::Full, &p.kref, lane.idea_id.as_deref(), &accel, p.timeout_s, false).await? {
                                // Stopped on Kaggle before its timeout (the log's own runtime, not
                                // the queue wait): not a failure; wait for a re-run there.
                                if user_cancelled(&kr, p.timeout_s) && crate::expstop::stopped(ws, &exp).is_none() {
                                    if accel.is_gpu() && p.reserved_h > 0.0 {
                                        let wall = (now() - p.pushed_at).num_milliseconds().max(0) as f64 / 1000.0;
                                        if let Err(e) = gpu::settle(ws, &exp, &p.kref, wall, kg).await {
                                            println!("  {exp}: GPU settle: {e:#}");
                                        }
                                    }
                                    lane.cancel_hold = Some(now());
                                    lane.wait = Some(format!("stopped on Kaggle; re-run {} there within {ADOPT_H} h and the harness adopts it", p.kref));
                                    lane.wait_until = Some(now() + chrono::Duration::minutes(10));
                                    save(ws, &lane)?;
                                    ops::event(ws, "run_cancelled_held", json!({"exp": exp, "kref": p.kref, "ran_s": kr.elapsed_s}))?;
                                    ops::notify(&format!("hk {}: {exp} stopped on Kaggle", ws.slug), &format!("{} was cancelled before its timeout. Re-run it on Kaggle within {ADOPT_H} h and the harness picks the run up; otherwise it is recorded as stopped (not counted against the idea).", p.kref));
                                    return Ok(());
                                }
                                // Wall-clock of the kernel session (push → seen finished), not of the collect call.
                                kr.elapsed_s = (now() - p.pushed_at).num_milliseconds().max(0) as f64 / 1000.0;
                                if accel.is_gpu() && p.reserved_h > 0.0 {
                                    if let Err(e) = gpu::settle(ws, &exp, &p.kref, kr.elapsed_s, kg).await {
                                        println!("  {exp}: GPU settle: {e:#}");
                                    }
                                }
                                match (kr.ok, kr.result.clone().and_then(|r| r.holdout_score.map(|h| (r, h)))) {
                                    (true, Some((res, holdout))) => {
                                        lane.scored = Some(ScoredRec { holdout, result: res, kernel_ref: kr.kernel_ref.clone(), log_tail: store::tail(&kr.log_tail, 8000), elapsed_s: kr.elapsed_s, finished: now() });
                                        lane.stage = Stage::Scored;
                                        save(ws, &lane)?;
                                        enqueue(ws, &exp)?;
                                        preliminary_card(ws, &lane)?;
                                    }
                                    _ => kernel_failed(ws, comp, &mut lane, Mode::Full, kr)?,
                                }
                            }
                        }
                    }
                }
                Stage::Scored | Stage::Audited | Stage::Applied => {}
            }
            Ok(())
        }
        .await;
        match r {
            Err(e) => {
                let text = format!("{e:#}");
                println!("  {exp}: lane error: {text}");
                ops::event(ws, "lane_error", json!({"exp": exp, "stage": lane.stage, "error": text}))?;
                if let Err(e2) = lane_error(ws, &exp, &text) {
                    println!("  {exp}: lane error handling: {e2:#}");
                }
            }
            Ok(()) => crate::streaks::clear(ws, &streak_scope(&exp)),
        }
    }
    Ok(out)
}

/// Hours a lane waits for the user's re-run of a full kernel they stopped on Kaggle.
pub const ADOPT_H: i64 = 24;
/// Failure text of a stopped run nobody re-ran (`famkey::harness_fault`: no family attempt).
pub const STOPPED_ON_KAGGLE: &str = "stopped on kaggle";

/// A full run cancelled before its timeout: stopped by someone, not timed out or broken.
/// `kr.elapsed_s` must be the kernel's own runtime (the log), not the queue wait. Pure.
pub fn user_cancelled(kr: &KernelRun, timeout_s: u64) -> bool {
    !kr.ok && kr.error.contains("Cancelled") && !smoke_timed_out(kr, timeout_s)
}

/// A held lane (`cancel_hold`): every 10 min, read the kernel slot's status. A version that
/// ended Cancelled never changes status, so any other status is a newer version (the user's
/// re-run): adopt it (normal polling and scoring continue on this lane, which keeps its single
/// ledger row). After `ADOPT_H` with none, the run is recorded as stopped.
async fn held_poll(ws: &Ws, kg: &Kaggle, lane: &mut Lane) -> Result<()> {
    let (Some(since), Some(p)) = (lane.cancel_hold, lane.full.clone()) else { return Ok(()) };
    if lane.wait_until.map(|u| u > now()).unwrap_or(false) {
        return Ok(());
    }
    let st = kg.status(&p.kref).await?;
    if !matches!(st, KStatus::Cancelled | KStatus::Unknown(_)) {
        let mut q = p.clone();
        q.pushed_at = now();
        q.reserved_h = 0.0;
        q.version = None;
        lane.full = Some(q);
        lane.cancel_hold = None;
        lane.wait = Some(format!("adopted your re-run of {} on Kaggle", p.kref));
        lane.wait_until = None;
        step::append_pending_pub(ws, &lane.exp, Mode::Full, &p.kref, lane.idea_id.as_deref(), PendingStatus::Pending, None, None, Some("adopted: the user's re-run on Kaggle".into()))?;
        save(ws, lane)?;
        ops::event(ws, "run_adopted", json!({"exp": lane.exp, "kref": p.kref, "status": format!("{st:?}")}))?;
        ops::notify(&format!("hk {}: {} re-run adopted", ws.slug, lane.exp), &format!("The harness is tracking your re-run of {} and will score it like any run.", p.kref));
        return Ok(());
    }
    if now() - since >= chrono::Duration::hours(ADOPT_H) {
        let meta = step::load_meta(ws, &lane.exp)?;
        let mut row = step::base_row_pub(&meta, ExpStatus::RunFailed, Some(format!("{STOPPED_ON_KAGGLE}: cancelled before its timeout and not re-run within {ADOPT_H} h")));
        row.kernel_ref = Some(p.kref.clone());
        lane.failed_row = Some(row);
        lane.stage = Stage::Failed;
        lane.cancel_hold = None;
        return save(ws, lane);
    }
    lane.wait_until = Some(now() + chrono::Duration::minutes(10));
    save(ws, lane)
}

/// Adopt the user's re-run on Kaggle of `src`'s full kernel after `src` was already recorded
/// (a stop seen before `cancel_hold` existed, or a hold that expired): a new experiment with
/// `src`'s code and inputs, whose lane tracks the kernel slot from now and scores it like any
/// run. Refused unless the slot shows a newer run (not Cancelled) and no lane tracks it already.
pub async fn adopt(ws: &Ws, kg: &Kaggle, src: &str) -> Result<String> {
    let sl = load(ws, src).with_context(|| format!("{src} has no lane"))?;
    let p = sl.full.clone().with_context(|| format!("{src} never pushed a full kernel"))?;
    if p.accel.starts_with("colab:") {
        bail!("{src} ran on Colab, not a Kaggle kernel");
    }
    if let Some(l) = all(ws)?.into_iter().find(|l| l.exp != src && l.in_flight() && l.full.as_ref().map(|q| q.kref == p.kref).unwrap_or(false)) {
        bail!("{} already tracks {}", l.exp, p.kref);
    }
    let st = kg.status(&p.kref).await?;
    if matches!(st, KStatus::Cancelled | KStatus::Unknown(_)) {
        bail!("{} shows no re-run on Kaggle (status {st:?})", p.kref);
    }
    let sm = step::load_meta(ws, src)?;
    let meta = step::new_exp(ws, &format!("adopted: your re-run of {} on Kaggle (the code of {src})", p.kref), sm.parent.as_deref(), None)?;
    let exp = meta.exp.clone();
    std::fs::copy(ws.exp_dir(src).join("solution.py"), ws.exp_dir(&exp).join("solution.py"))?;
    paths::ensure_dir(&ws.jobs_dir().join(&exp))?;
    std::fs::copy(kernel_solution_path(ws, src), kernel_solution_path(ws, &exp))?;
    let mut m = meta.clone();
    m.public_inputs = sm.public_inputs.clone();
    m.notes = format!("harness adoption of the user's Kaggle re-run of {src}; code unchanged");
    step::save_meta_pub(ws, &m)?;
    let champ = crate::context::load_state(ws)?.champion.map(|c| c.exp);
    let full = step::Pushed { pushed_at: now(), reserved_h: 0.0, version: None, ..p.clone() };
    save(ws, &Lane { exp: exp.clone(), stage: Stage::Full, kind: format!("adopt:{src}"), parent: sm.parent.clone(), gpu_need: sl.gpu_need.clone(), full: Some(full), wait: Some(format!("adopted your re-run of {} on Kaggle", p.kref)), champion_at_dispatch: champ, dispatched: Some(now()), ..Default::default() })?;
    step::append_pending_pub(ws, &exp, Mode::Full, &p.kref, None, PendingStatus::Pending, None, None, Some(format!("adopted: the user's re-run of {src}")))?;
    ops::event(ws, "run_adopted", json!({"exp": exp, "src": src, "kref": p.kref, "status": format!("{st:?}")}))?;
    Ok(exp)
}

/// The experimenter's line on its run's time limits.
pub fn runtime_line(ws: &Ws, comp: &Comp, exp: &str) -> String {
    let lane = load(ws, exp).unwrap_or_else(|_| Lane { exp: exp.into(), ..Default::default() });
    let h = run_hours(ws, &lane);
    let full = kernel::full_timeout_for(comp, h) as f64 / 3600.0;
    // A GPU notebook's reproduction is pushed on a GPU (pre-push check), unless its idea allows CPU.
    let gpu_nb = comp.gpu_hours_week > 0.0 && !lane.gpu_need.cpu_ok && step::load_meta(ws, exp).ok().and_then(|m| crate::nbinputs::needs_gpu(ws, &m)).is_some();
    let hw = if gpu_nb { "a Kaggle GPU" } else { "Kaggle CPU" };
    if h.map(|h| h > kernel::LONG_RUN_H).unwrap_or(false) {
        format!("Time: this is a long run: no smoke, and the full kernel may run {full:.1} h on {hw}. Use that time for the real pipeline; a time-out fallback to a simpler method only measures the fallback.")
    } else {
        format!("Time: the smoke kernel (a subset) gets {} min and the full kernel {full:.1} h on {hw}. If the method needs hours, say so: an idea's runtime_h gets it a longer run.", kernel::SMOKE_TIMEOUT_S / 60)
    }
}

/// A smoke the platform cancelled at its timeout after running (nearly) all of it. Pure.
pub fn smoke_timed_out(kr: &step::KernelRun, timeout_s: u64) -> bool {
    kr.error.contains("Cancelled") && kr.elapsed_s >= 0.8 * timeout_s as f64
}

/// Full-run hours for the timeout: the idea's declared runtime, else the notebook limit for a
/// lane whose smoke timed out.
fn run_hours(ws: &Ws, lane: &Lane) -> Option<f64> {
    idea_runtime_h(ws, lane).or(lane.long_run.then_some(12.0)).or_else(|| reproduces_public_notebook(ws, &lane.exp).then_some(12.0))
}

/// Does this experiment run a public notebook's pipeline (it attached that notebook's inputs) in
/// a code competition? Such notebooks are built to use the notebook time limit: a 30-minute
/// smoke or a 3-hour run only measures their time-out fallback.
fn reproduces_public_notebook(ws: &Ws, exp: &str) -> bool {
    let code = crate::ops::load_comp(ws).map(|c| c.code.is_some()).unwrap_or(false);
    code && step::load_meta(ws, exp).map(|m| m.public_inputs.iter().any(|i| !i.notebook.is_empty() && !i.notebook.starts_with("xdata:") && !i.notebook.starts_with("prior:"))).unwrap_or(false)
}

/// The expected full-run CPU hours of the lane's idea (None for reruns and unknown ideas).
fn idea_runtime_h(ws: &Ws, lane: &Lane) -> Option<f64> {
    let id = lane.idea_id.as_deref()?;
    crate::ideas::get(ws, id).ok().flatten()?.draft.runtime_h
}

/// The auditor reads the result card: write what is known before the audit.
fn preliminary_card(ws: &Ws, lane: &Lane) -> Result<()> {
    let s = lane.scored.as_ref().context("not scored")?;
    let meta = step::load_meta(ws, &lane.exp)?;
    let card = json!({
        "exp": lane.exp, "idea": meta.idea, "idea_id": meta.idea_id, "parent": meta.parent, "status": "scored (awaiting audit and apply)",
        "holdout": s.holdout, "smoke_holdout": meta.smoke_score, "runtime_s": s.result.runtime_s, "n_holdout": s.result.n_holdout, "n_test": s.result.n_test,
        "worker_notes": store::tail(&meta.notes, 2000), "debug_rounds": meta.debug_rounds, "log_tail": store::tail(&s.log_tail, 1500),
        "champion_at_dispatch": lane.champion_at_dispatch,
    });
    store::save_json(&ws.cards_dir().join(format!("{}.json", lane.exp)), &card)
}

// ---------------------------------------------------------------- the apply queue

pub fn queue_path(ws: &Ws) -> PathBuf {
    ws.root.join("apply_queue.jsonl")
}

/// Results join the queue in the order they finish.
pub fn enqueue(ws: &Ws, exp: &str) -> Result<()> {
    store::append_jsonl(&queue_path(ws), &json!({"exp": exp, "ts": now()}))
}

/// Queue order, each exp once (first appearance).
pub fn queue(ws: &Ws) -> Result<Vec<String>> {
    let rows: Vec<serde_json::Value> = store::read_jsonl(&queue_path(ws))?;
    let mut seen = std::collections::HashSet::new();
    Ok(rows.into_iter().filter_map(|v| v["exp"].as_str().map(String::from)).filter(|e| seen.insert(e.clone())).collect())
}

/// Exclusive, non-blocking lock on the apply queue (another process applying: skip this tick).
struct ApplyLock(std::fs::File);

impl ApplyLock {
    fn try_take(ws: &Ws) -> Result<Option<ApplyLock>> {
        let f = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(ws.root.join("apply.lock"))?;
        match f.try_lock() {
            Ok(()) => Ok(Some(ApplyLock(f))),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
        }
    }
}

impl Drop for ApplyLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// How the audit before acceptance is done (tests use a fixed verdict).
#[derive(Clone, Copy, Debug)]
pub enum Auditor {
    Real,
    Fixed(bool),
}

const AUDIT_ATTEMPTS: u32 = 2;

/// Process the apply queue in order. Each scored run: audit (before acceptance), then the
/// acceptance rule recomputed now, against the current audited champion, from banked
/// predictions; promoted only if the audit passed. Returns the committed rows.
pub async fn apply(ws: &Ws, comp: &Comp, auditor: Auditor) -> Result<Vec<Committed>> {
    let Some(_lock) = ApplyLock::try_take(ws)? else { return Ok(vec![]) };
    let mut out = vec![];
    for exp in queue(ws)? {
        let Ok(mut lane) = load(ws, &exp) else { continue };
        if lane.committed || !matches!(lane.stage, Stage::Scored | Stage::Audited) {
            continue;
        }
        if step::ledger_has(ws, &exp)? {
            lane.committed = true;
            lane.stage = Stage::Applied;
            save(ws, &lane)?;
            continue;
        }
        let s = lane.scored.clone().context("scored lane without a result")?;
        let meta = step::load_meta(ws, &exp)?;
        if lane.stage == Stage::Scored {
            // Harness reruns carry no new agent code: nothing to audit.
            let mut audit_busy = false;
            let verdict = match (auditor, lane.rerun_of().or(lane.reseed_of().map(|r| r.0))) {
                (_, Some(_)) => Some((true, if lane.reseed_of().is_some() { "harness reseed: code unchanged" } else { "harness rerun: code unchanged" }.to_string())),
                (Auditor::Fixed(ok), None) => Some((ok, "fixed".to_string())),
                (Auditor::Real, None) => {
                    let mut row = step::base_row_pub(&meta, ExpStatus::Scored, None);
                    row.holdout = Some(s.holdout);
                    row.kernel_ref = Some(s.kernel_ref.clone());
                    match crate::daemon::run_auditor(ws, &row).await {
                        Ok(Some(v)) => Some((v.verdict != VerdictKind::Fail && v.leakage != Leakage::Confirmed, crate::kickoff::clip(&v.notes, 200))),
                        Ok(None) => None,
                        Err(e) => {
                            audit_busy = crate::daemon::is_busy(&e);
                            if !audit_busy {
                                println!("  {exp}: auditor error: {e:#}");
                            }
                            None
                        }
                    }
                }
            };
            match verdict {
                Some((ok, note)) => {
                    lane.audit_ok = Some(ok);
                    lane.audit_note = Some(note);
                }
                None => {
                    // G23: an audit stopped by the usage limit, or not started because every
                    // Claude slot was busy, is not an attempt; it waits.
                    if crate::usage::claude_wait().is_some() || audit_busy {
                        save(ws, &lane)?;
                        break;
                    }
                    lane.audit_attempts += 1;
                    if lane.audit_attempts < AUDIT_ATTEMPTS {
                        save(ws, &lane)?;
                        // Strictly in order: later results wait for this audit.
                        break;
                    }
                    lane.audit_ok = None;
                    lane.audit_note = Some("no audit verdict after 2 attempts: banked, not promoted".into());
                }
            }
            lane.stage = Stage::Audited;
            save(ws, &lane)?;
        }
        let flying = in_flight(ws)?;
        let ac = step::ApplyCtx {
            audit_ok: Some(lane.audit_ok.unwrap_or(true)),
            audit_note: lane.audit_note.clone(),
            champion_at_dispatch: lane.champion_at_dispatch.clone(),
            in_flight_same_family: in_flight_same_family(ws, &flying, &exp),
            accel: lane.full.as_ref().map(|p| p.accel.clone()),
            gpu_reserved_h: lane.full.as_ref().map(|p| p.reserved_h).filter(|h| *h > 0.0),
            timeout_s: lane.full.as_ref().map(|p| p.timeout_s),
            source: lane.rerun_of().map(String::from).or_else(|| lane.reseed_of().map(|(s, _)| s.to_string())),
        };
        let out_dir = ws.jobs_dir().join(&exp).join("full").join("out");
        let kr = KernelRun { ok: true, result: Some(s.result.clone()), error: String::new(), log_tail: s.log_tail.clone(), log_text: s.log_tail.clone(), kernel_ref: s.kernel_ref.clone(), out_dir, elapsed_s: s.elapsed_s };
        let mut row = step::finish_with(ws, comp, &meta, kr, s.result.clone(), s.holdout, &ac)?;
        if lane.audit_ok.is_none() && row.champion {
            // No verdict: never promoted.
            row.champion = false;
            crate::context::update_state(ws, |st| {
                if st.champion.as_ref().map(|c| c.exp == exp).unwrap_or(false) {
                    st.champion = st.prev_champion.take();
                }
            })?;
        }
        if let Some(src) = lane.rerun_of() {
            note_rerun(ws, &exp, src, s.holdout, lane.full.as_ref().map(|p| p.accel != "Cpu").unwrap_or(false))?;
        }
        if lane.reseed_of().is_some() && row.status == ExpStatus::Scored {
            crate::reseed::record_score(ws, &exp, s.holdout)?;
        }
        let c = step::commit_row(ws, row, lane.idea_id.as_deref())?;
        lane.committed = true;
        lane.stage = Stage::Applied;
        save(ws, &lane)?;
        if let Some(id) = &lane.idea_id {
            close_idea(ws, id, &c.row)?;
        }
        out.push(c);
    }
    Ok(out)
}

/// Reruns compare scores within a tolerance, never prediction hashes (GPU runs aren't
/// bit-reproducible). Pure.
pub fn rerun_matches(a: f64, b: f64, gpu: bool) -> bool {
    let tol = if gpu { 2e-3 } else { 1e-6 } * a.abs().max(b.abs()).max(1.0);
    (a - b).abs() <= tol
}

fn note_rerun(ws: &Ws, exp: &str, src: &str, holdout: f64, gpu: bool) -> Result<()> {
    let rows: Vec<LedgerRow> = store::read_jsonl(&ws.ledger())?;
    let Some(h0) = rows.iter().rev().find(|r| r.exp == src).and_then(|r| r.holdout) else { return Ok(()) };
    let p = ws.cards_dir().join(format!("{exp}.json"));
    let mut card: serde_json::Value = store::load_json(&p).unwrap_or(json!({}));
    card["rerun"] = json!({"of": src, "holdout_then": h0, "holdout_now": holdout, "within_tolerance": rerun_matches(holdout, h0, gpu), "rule": "scores within a tolerance, not prediction hashes"});
    store::save_json(&p, &card)
}

/// One lane step for the daemon: advance every lane, then apply what finished, in order.
pub async fn progress(ws: &Ws, comp: &Comp) -> Result<Vec<Committed>> {
    if all(ws)?.iter().all(|l| !l.in_flight()) {
        return Ok(vec![]);
    }
    let kg = Kaggle::new()?;
    let mut out = advance(ws, comp, &kg).await?;
    // G28: audits are Claude calls; while the governor waits, scored lanes wait to be applied.
    if crate::usage::claude_wait().is_none() {
        out.extend(apply(ws, comp, Auditor::Real).await?);
    }
    Ok(out)
}

/// Is there room to dispatch? `Err(sleep)` when not (lanes full, or a CV change draining).
pub fn room(ws: &Ws, comp: &Comp) -> Result<std::result::Result<(), (u64, String)>> {
    let flying = in_flight(ws)?;
    if crate::cv::draining(ws) {
        if let Some(q) = crate::cv::maybe_start_epoch(ws, flying.len())? {
            return Ok(Err((0, format!("new split epoch: {} reruns queued", q.len()))));
        }
        return Ok(Err((60, format!("a CV change waits for {} lane(s) to drain", flying.len()))));
    }
    let cap = capacity(comp, &flying);
    if cap.free == 0 {
        return Ok(Err((60, format!("{} lane(s) busy", flying.len()))));
    }
    Ok(Ok(()))
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_smoke_cancelled_at_its_timeout_is_a_long_run_not_a_failure() {
        let kr = |err: &str, ran: f64| KernelRun { ok: false, result: None, error: err.into(), log_tail: String::new(), log_text: String::new(), kernel_ref: "k".into(), out_dir: std::path::PathBuf::new(), elapsed_s: ran };
        assert!(smoke_timed_out(&kr("kernel ended with status Cancelled", 1790.0), 1800));
        assert!(!smoke_timed_out(&kr("kernel ended with status Cancelled", 5.0), 1800), "cancelled early: not a timeout");
        assert!(!smoke_timed_out(&kr("ValueError: bad", 1790.0), 1800), "a crash is a crash");
    }
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn setup(root: &std::path::Path) -> (Ws, Comp) {
        let ws = Ws { slug: "ln".into(), root: root.to_path_buf() };
        for d in [ws.split_dir(), ws.work_dir(), ws.raw_dir(), ws.jobs_dir(), ws.cards_dir(), ws.runs_dir()] {
            std::fs::create_dir_all(d).unwrap();
        }
        let comp = Comp { slug: "ln".into(), competition: "comp-x".into(), metric: "accuracy".into(), id_col: "id".into(), target_cols: vec!["y".into()], approved: true, ..Default::default() };
        store::save_json(&ws.comp_json(), &comp).unwrap();
        store::save_json(&ws.state_json(), &State { phase: "explore".into(), ..Default::default() }).unwrap();
        std::fs::write(ws.split_dir().join("holdout_labels.csv"), "id,y\n1,1\n2,0\n3,1\n4,0\n5,1\n6,0\n7,1\n8,0\n").unwrap();
        let split = json!({"holdout_ids": ["1","2","3","4","5","6","7","8"], "folds": {"9": 0, "10": 1}, "seed": 1});
        store::save_json(&ws.split_dir().join("split.json"), &split).unwrap();
        crate::isolate::mark_ready_for_tests(&ws, "u/hk-test-data");
        (ws, comp)
    }

    /// Fake kaggle routing by per-experiment slug: e0001's kernels finish late with 6/8 right,
    /// e0002's finish first with 7/8 right. Pushes print a version.
    fn fake(dir: &std::path::Path) -> PathBuf {
        let fx = dir.join("fx");
        for (e, preds) in [("e0001", "1,1\n2,0\n3,1\n4,0\n5,1\n6,0\n7,0\n8,1\n"), ("e0002", "1,1\n2,0\n3,1\n4,0\n5,1\n6,0\n7,1\n8,1\n")] {
            let d = fx.join(e);
            std::fs::create_dir_all(&d).unwrap();
            let p = format!("id,y\n{preds}");
            std::fs::write(d.join("hk_holdout_preds.csv"), &p).unwrap();
            std::fs::write(d.join("submission.csv"), "id,y\n20,1\n").unwrap();
            let right = p.lines().skip(1).zip("1,1\n2,0\n3,1\n4,0\n5,1\n6,0\n7,1\n8,0".lines()).filter(|(a, b)| a == b).count();
            let res = json!({"exp": e, "mode": "full", "ok": true, "holdout_score": right as f64 / 8.0, "pred_hash": store::sha256_hex(p.as_bytes()), "n_holdout": 8, "n_test": 1, "runtime_s": 1.0, "kit_sha": "k", "fit_s": 0.5, "predict_s": 0.1, "peak_ram_mb": 120.0});
            std::fs::write(d.join("run.log"), json!([{"stream_name": "stdout", "time": 1.0, "data": format!("HK_RESULT {res}\n")}]).to_string()).unwrap();
        }
        let script = dir.join("fake-kaggle");
        std::fs::write(&script, format!(r#"#!/bin/sh
F={fx}
case "$1 $2" in
"kernels push") echo "Kernel version 1 successfully pushed." ;;
"kernels pull") echo '{{"is_private": true}}' > "$6/kernel-metadata.json" ;;
"kernels status")
  if [ -f "$F/cancelled-$(basename $3)" ]; then echo "$3 has status \"KernelWorkerStatus.CANCEL_ACKNOWLEDGED\""; elif [ -f "$F/running-$(basename $3)" ]; then echo "$3 has status \"KernelWorkerStatus.RUNNING\""; else echo "$3 has status \"KernelWorkerStatus.COMPLETE\""; fi ;;
"kernels output")
  e=$(echo "$3" | sed -n 's/.*-\(e[0-9]*\)-[sf]$/\1/p')
  echo "$3" >> "$F/outputs"
  cp "$F/$e"/* "$5"/ ;;
*) echo "unexpected: $*" >&2; exit 1 ;;
esac
"#, fx = fx.display())).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        script
    }

    fn lane_at_smoke(ws: &Ws, exp: &str, parent: Option<&str>) {
        std::fs::create_dir_all(ws.exp_dir(exp)).unwrap();
        std::fs::write(ws.exp_dir(exp).join("solution.py"), "def fit(t, u):\n    return 1\ndef predict(m, f):\n    return [1] * len(f)\n").unwrap();
        std::fs::create_dir_all(ws.jobs_dir().join(exp)).unwrap();
        std::fs::write(kernel_solution_path(ws, exp), "def fit(t, u):\n    return 1\ndef predict(m, f):\n    return [1] * len(f)\n").unwrap();
        step::save_meta_pub(ws, &ExpMeta { exp: exp.into(), idea: format!("idea {exp}"), started: Some(now()), notes: "n".into(), parent: parent.map(String::from), ..Default::default() }).unwrap();
        save(ws, &Lane { exp: exp.into(), stage: Stage::Smoke, kind: "rerun:e0000".into(), parent: parent.map(String::from), dispatched: Some(now()), owner_pid: std::process::id(), ..Default::default() }).unwrap();
    }

    #[tokio::test]
    async fn a_run_stopped_on_kaggle_is_held_then_adopted_or_recorded_as_stopped() {
        let kr = |err: &str, ran: f64| KernelRun { ok: false, result: None, error: err.into(), log_tail: String::new(), log_text: String::new(), kernel_ref: "k".into(), out_dir: PathBuf::new(), elapsed_s: ran };
        assert!(user_cancelled(&kr("kernel ended with status Cancelled", 2200.0), 32400), "stopped after 37 min of a 9 h run");
        assert!(!user_cancelled(&kr("kernel ended with status Cancelled", 31000.0), 32400), "at its timeout: a timeout");
        assert!(!user_cancelled(&kr("ValueError", 5.0), 32400));
        let d = tempfile::tempdir().unwrap();
        let (ws, comp) = setup(&d.path().join("ws"));
        let bin = fake(d.path());
        let kg = Kaggle::with_bin("u", bin.to_str().unwrap());
        let fx = d.path().join("fx");
        let held = |exp: &str, since: chrono::DateTime<chrono::Utc>| {
            lane_at_smoke(&ws, exp, None);
            let mut l = load(&ws, exp).unwrap();
            l.stage = Stage::Full;
            l.full = Some(step::Pushed { kref: format!("u/hk-ln-{exp}-f"), version: Some(1), accel: "T4x2".into(), timeout_s: 32400, key: "k".into(), pushed_at: since, reserved_h: 9.0, budget_s: 25920 });
            l.cancel_hold = Some(since);
            save(&ws, &l).unwrap();
        };
        // Still cancelled: waits (no lane taken), and polls at most every 10 min.
        held("e0001", now());
        std::fs::write(fx.join("cancelled-hk-ln-e0001-f"), "").unwrap();
        let mut l = load(&ws, "e0001").unwrap();
        held_poll(&ws, &kg, &mut l).await.unwrap();
        assert!(l.cancel_hold.is_some() && l.wait_until.unwrap() > now() && l.failed_row.is_none());
        assert_eq!(capacity(&comp, &in_flight(&ws).unwrap()), Capacity { free: comp.lanes.max(1) as usize, gpu_busy: false }, "a held lane runs nothing, on no GPU");
        assert!(!l.on_gpu(), "the GPU push check sees no busy GPU either");
        assert!(runtime_line(&ws, &comp, "e0001").contains("Kaggle CPU"));
        // The user re-ran it on Kaggle: adopted on this lane, the GPU reservation not counted twice.
        std::fs::remove_file(fx.join("cancelled-hk-ln-e0001-f")).unwrap();
        std::fs::write(fx.join("running-hk-ln-e0001-f"), "").unwrap();
        l.wait_until = None;
        held_poll(&ws, &kg, &mut l).await.unwrap();
        let p = l.full.clone().unwrap();
        assert!(l.cancel_hold.is_none() && l.failed_row.is_none() && p.reserved_h == 0.0 && p.pushed_at > now() - chrono::Duration::minutes(1));
        assert_eq!(l.stage, Stage::Full);
        // Never re-run within ADOPT_H: one failed row that is no attempt of the idea's family.
        held("e0002", now() - chrono::Duration::hours(ADOPT_H + 1));
        std::fs::write(fx.join("cancelled-hk-ln-e0002-f"), "").unwrap();
        let mut l2 = load(&ws, "e0002").unwrap();
        held_poll(&ws, &kg, &mut l2).await.unwrap();
        let f = l2.failed_row.clone().expect("recorded as stopped");
        assert_eq!(l2.stage, Stage::Failed);
        assert!(crate::famkey::harness_fault(f.failure.as_deref().unwrap()));
        assert!(crate::famkey::harness_fault(&format!("{}: GPU needed but this competition has no GPU hours", step::PUSH_REFUSED)));
        // `hk adopt`: a recorded run's kernel re-run on Kaggle → a new experiment tracks it, once.
        held("e0003", now());
        std::fs::write(fx.join("cancelled-hk-ln-e0003-f"), "").unwrap();
        assert!(adopt(&ws, &kg, "e0003").await.unwrap_err().to_string().contains("no re-run"));
        std::fs::remove_file(fx.join("cancelled-hk-ln-e0003-f")).unwrap();
        let mut l3 = load(&ws, "e0003").unwrap();
        l3.stage = Stage::Applied;
        save(&ws, &l3).unwrap();
        let e = adopt(&ws, &kg, "e0003").await.unwrap();
        let a = load(&ws, &e).unwrap();
        assert_eq!((a.stage, a.kind.as_str(), a.full.as_ref().unwrap().kref.as_str()), (Stage::Full, "adopt:e0003", "u/hk-ln-e0003-f"));
        assert!(kernel_solution_path(&ws, &e).exists());
        assert!(adopt(&ws, &kg, "e0003").await.unwrap_err().to_string().contains("already tracks"));
        // The adopted kernel finishes: its output (written by the source's code, so its result
        // names the source experiment) is collected, scored and applied as exactly one row of the
        // new experiment, with the card's checks; the source gets no second row.
        let src_out = fx.join("e0003");
        std::fs::create_dir_all(&src_out).unwrap();
        for f in ["hk_holdout_preds.csv", "submission.csv"] {
            std::fs::copy(fx.join("e0002").join(f), src_out.join(f)).unwrap();
        }
        let log = std::fs::read_to_string(fx.join("e0002/run.log")).unwrap().replace("\\\"exp\\\":\\\"e0002\\\"", "\\\"exp\\\":\\\"e0003\\\"");
        assert!(log.contains("e0003"), "{log}");
        std::fs::write(src_out.join("run.log"), log).unwrap();
        std::fs::remove_file(fx.join("running-hk-ln-e0001-f")).unwrap();
        for _ in 0..3 {
            advance(&ws, &comp, &kg).await.unwrap();
        }
        assert_eq!(load(&ws, &e).unwrap().stage, Stage::Scored, "{:?}", load(&ws, &e).unwrap());
        let c = apply(&ws, &comp, Auditor::Fixed(true)).await.unwrap();
        assert!(c.iter().any(|c| c.row.exp == e && c.row.status == ExpStatus::Scored), "{c:?}");
        let rows = store::read_jsonl::<LedgerRow>(&ws.ledger()).unwrap();
        assert_eq!(rows.iter().filter(|r| r.exp == e).count(), 1, "one row for the adopted run");
        assert!(!rows.iter().any(|r| r.exp == "e0003"), "the source is not recorded again");
        let card: serde_json::Value = store::load_json(&ws.cards_dir().join(format!("{e}.json"))).unwrap();
        assert_eq!(card["compute"]["accel"], "T4x2");
        assert!(apply(&ws, &comp, Auditor::Fixed(true)).await.unwrap().is_empty(), "applied once");
    }

    #[test]
    fn a_gpu_notebook_rerun_takes_one_extra_lane_when_all_are_busy() {
        let d = tempfile::tempdir().unwrap();
        let (ws, mut comp) = setup(&d.path().join("ws"));
        comp.lanes = 2;
        let nb = crate::corpus::CorpusEntry { kref: "bob/nb".into(), first_seen: now(), enable_gpu: Some(true), ..Default::default() };
        crate::corpus::save_index(&ws, &[nb]).unwrap();
        for (exp, notebook) in [("e0005", "bob/nb"), ("e0006", "carol/cpu")] {
            std::fs::create_dir_all(ws.exp_dir(exp)).unwrap();
            std::fs::write(ws.exp_dir(exp).join("solution.py"), "x=1\n").unwrap();
            let pi = crate::model::PublicInput { reference: "x/pool".into(), kind: crate::model::SourceKind::Dataset, notebook: notebook.into() };
            step::save_meta_pub(&ws, &ExpMeta { exp: exp.into(), public_inputs: vec![pi], ..Default::default() }).unwrap();
        }
        let cpu = crate::step::queue_rerun(&ws, "e0006", "cpu notebook", None).unwrap();
        lane_at_smoke(&ws, "e0001", None);
        lane_at_smoke(&ws, "e0002", None);
        assert!(extra_gpu_rerun(&ws, &comp).unwrap().is_none(), "a CPU notebook's rerun ({cpu}) waits for a lane");
        let gpu = crate::step::queue_rerun(&ws, "e0005", "gpu copy", None).unwrap();
        assert_eq!(extra_gpu_rerun(&ws, &comp).unwrap().map(|i| i.id), Some(gpu.clone()));
        lane_at_smoke(&ws, "e0003", None);
        assert!(extra_gpu_rerun(&ws, &comp).unwrap().is_none(), "at most one extra lane");
    }

    #[tokio::test]
    async fn lanes_run_concurrently_and_apply_in_finish_order() {
        let d = tempfile::tempdir().unwrap();
        let (ws, comp) = setup(&d.path().join("ws"));
        let bin = fake(d.path());
        let gov: &'static kjobs::Governor = Box::leak(Box::new(kjobs::Governor::new_in(d.path().join("sessions"), 2, 4)));
        let kg = Kaggle::with_bin("u", bin.to_str().unwrap()).with_governor(gov);
        lane_at_smoke(&ws, "e0001", None);
        lane_at_smoke(&ws, "e0002", None);
        assert_eq!(capacity(&comp, &in_flight(&ws).unwrap()), Capacity { free: 0, gpu_busy: false }, "2 lanes in flight");
        // Tick 1: both smoke kernels pushed (per-experiment slugs).
        advance(&ws, &comp, &kg).await.unwrap();
        let l1 = load(&ws, "e0001").unwrap();
        assert_eq!(l1.smoke.as_ref().unwrap().kref, "u/hk-ln-e0001-s");
        assert_eq!(load(&ws, "e0002").unwrap().smoke.as_ref().unwrap().kref, "u/hk-ln-e0002-s");
        assert_eq!(gov.in_use(), (0, 2), "two CPU sessions held across both lanes");
        // e0001's kernels are slow: keep them running; e0002 completes smoke and full first.
        std::fs::write(d.path().join("fx/running-hk-ln-e0001-s"), "").unwrap();
        for _ in 0..3 {
            advance(&ws, &comp, &kg).await.unwrap();
        }
        assert_eq!(load(&ws, "e0001").unwrap().stage, Stage::Smoke, "e0001 doesn't block e0002");
        assert_eq!(load(&ws, "e0002").unwrap().stage, Stage::Scored);
        std::fs::remove_file(d.path().join("fx/running-hk-ln-e0001-s")).unwrap();
        for _ in 0..3 {
            advance(&ws, &comp, &kg).await.unwrap();
        }
        assert_eq!(load(&ws, "e0001").unwrap().stage, Stage::Scored);
        assert_eq!(queue(&ws).unwrap(), vec!["e0002".to_string(), "e0001".to_string()], "queued in finish order");
        // Apply in order: e0002 (7/8) becomes champion first; e0001 (6/8) is then judged against it.
        let c = apply(&ws, &comp, Auditor::Fixed(true)).await.unwrap();
        assert_eq!(c.iter().map(|c| c.row.exp.as_str()).collect::<Vec<_>>(), vec!["e0002", "e0001"]);
        assert!(c[0].row.champion && !c[1].row.champion);
        let card: serde_json::Value = store::load_json(&ws.cards_dir().join("e0001.json")).unwrap();
        assert_eq!(card["champion_at_apply"], "e0002", "acceptance recomputed at apply against the current champion");
        assert!(card["champion_at_dispatch"].is_null());
        assert_eq!(card["compute"]["peak_ram_mb"], 120.0);
        // Applied once: a second apply (another process, a restart) writes nothing.
        assert!(apply(&ws, &comp, Auditor::Fixed(true)).await.unwrap().is_empty());
        assert_eq!(store::read_jsonl::<LedgerRow>(&ws.ledger()).unwrap().len(), 2);
        assert_eq!(gov.in_use(), (0, 0), "every session released");
        // Each output collected once per kernel.
        let outs = std::fs::read_to_string(d.path().join("fx/outputs")).unwrap();
        assert_eq!(outs.lines().filter(|l| l.ends_with("e0002-f")).count(), 1);
    }

    /// V1 (critique §2): a reseed is one full kernel with the seed offset in its config; it is
    /// banked but never promoted (even when it scores above the champion), and it counts in no
    /// comparison, stall step, family attempt or diversity-quota slot.
    #[tokio::test]
    async fn reseeds_never_promote_and_count_in_nothing() {
        let d = tempfile::tempdir().unwrap();
        let (ws, comp) = setup(&d.path().join("ws"));
        let bin = fake(d.path());
        let gov: &'static kjobs::Governor = Box::leak(Box::new(kjobs::Governor::new_in(d.path().join("sessions"), 2, 4)));
        let kg = Kaggle::with_bin("u", bin.to_str().unwrap()).with_governor(gov);
        // e0001 (6/8) becomes champion through a normal lane.
        lane_at_smoke(&ws, "e0001", None);
        let mut l = load(&ws, "e0001").unwrap();
        l.kind = "worker".into();
        save(&ws, &l).unwrap();
        for _ in 0..4 {
            advance(&ws, &comp, &kg).await.unwrap();
        }
        let c = apply(&ws, &comp, Auditor::Fixed(true)).await.unwrap();
        assert!(c[0].row.champion);
        // Its reseed (the e0002 fixture, 7/8: above the champion).
        let st = crate::context::update_state(&ws, |s| {
            s.next_exp_seq = 1;
            s.reseed_queue = vec!["e0001:1".into()];
            s.clone()
        })
        .unwrap();
        assert_eq!(dispatch_reseed(&ws, &comp, &st, "converge").unwrap(), Some("e0002".into()), "no idea waiting: a converge lane is free for it");
        let lane = load(&ws, "e0002").unwrap();
        assert_eq!((lane.stage, lane.reseed_of(), lane.seed_offset), (Stage::Full, Some(("e0001", 1)), 1), "one full kernel, no smoke");
        assert!(crate::context::load_state(&ws).unwrap().reseed_queue.is_empty());
        for _ in 0..3 {
            advance(&ws, &comp, &kg).await.unwrap();
        }
        assert!(load(&ws, "e0002").unwrap().smoke.is_none());
        let build = ws.jobs_dir().join("e0002").join("full").join("build");
        let code: String = std::fs::read_dir(&build).unwrap().flatten().filter_map(|e| std::fs::read_to_string(e.path()).ok()).collect();
        assert!(code.contains(&format!("\\\"seed\\\":{}", comp.seed + 1)), "the seed offset reaches hk.SEED");
        let c = apply(&ws, &comp, Auditor::Fixed(true)).await.unwrap();
        assert_eq!(c.len(), 1);
        let row = &c[0].row;
        assert!(!row.champion && row.banked && row.holdout == Some(0.875), "{row:?}");
        let st = crate::context::load_state(&ws).unwrap();
        assert_eq!(st.champion.as_ref().map(|c| c.exp.as_str()), Some("e0001"));
        assert_eq!(st.stall, 0, "a reseed is no stall step");
        let rows: Vec<LedgerRow> = store::read_jsonl(&ws.ledger()).unwrap();
        assert_eq!(step::comparisons_in(&rows, None, &crate::reseed::exps(&ws)), 1, "a reseed is no comparison");
        assert!(crate::family::analysis_of(&ws, "e0002").unwrap().is_none(), "no family attempt recorded");
        let champ = crate::family::FamilyInfo { bucket: "gbdt".into(), rep_hash: "x".into(), columns: vec![], transforms: vec![], models: vec![] };
        assert_eq!(crate::daemon::quota_counts(&rows, &Default::default(), &champ, 10).1, 1, "a reseed is no quota slot");
        assert_eq!(crate::reseed::all(&ws)[0].holdout, Some(0.875));
        let card: serde_json::Value = store::load_json(&ws.cards_dir().join("e0002.json")).unwrap();
        assert_eq!(card["reseed"]["of"], "e0001");
        assert!(card["acceptance"].is_null());
        // From endgame on, and in converge with an idea waiting, no reseed takes a lane.
        crate::context::update_state(&ws, |s| s.reseed_queue = vec!["e0001:2".into()]).unwrap();
        let st = crate::context::load_state(&ws).unwrap();
        assert_eq!(dispatch_reseed(&ws, &comp, &st, "endgame").unwrap(), None);
        crate::ideas::add(&ws, IdeaDraft { text: "a gradient boosted baseline".into(), ..Default::default() }, IdeaSource::User).unwrap().unwrap();
        assert_eq!(dispatch_reseed(&ws, &comp, &st, "converge").unwrap(), None, "never displaces a queued idea late");
    }

    #[tokio::test]
    async fn audit_before_acceptance_blocks_promotion_and_bank() {
        let d = tempfile::tempdir().unwrap();
        let (ws, comp) = setup(&d.path().join("ws"));
        let bin = fake(d.path());
        let gov: &'static kjobs::Governor = Box::leak(Box::new(kjobs::Governor::new_in(d.path().join("sessions"), 2, 4)));
        let kg = Kaggle::with_bin("u", bin.to_str().unwrap()).with_governor(gov);
        lane_at_smoke(&ws, "e0002", None);
        let mut l = load(&ws, "e0002").unwrap();
        l.kind = "worker".into();
        save(&ws, &l).unwrap();
        for _ in 0..4 {
            advance(&ws, &comp, &kg).await.unwrap();
        }
        let c = apply(&ws, &comp, Auditor::Fixed(false)).await.unwrap();
        assert_eq!(c.len(), 1);
        assert!(!c[0].row.champion && !c[0].row.banked, "a failed audit is never promoted or banked");
        assert!(crate::context::load_state(&ws).unwrap().champion.is_none());
        let card: serde_json::Value = store::load_json(&ws.cards_dir().join("e0002.json")).unwrap();
        assert!(card["audit"].as_str().unwrap().starts_with("FAILED"));
    }

    #[tokio::test]
    async fn restart_recovery_and_apply_lock() {
        let d = tempfile::tempdir().unwrap();
        let (ws, comp) = setup(&d.path().join("ws"));
        let bin = fake(d.path());
        let gov: &'static kjobs::Governor = Box::leak(Box::new(kjobs::Governor::new_in(d.path().join("sessions"), 2, 4)));
        let kg = Kaggle::with_bin("u", bin.to_str().unwrap()).with_governor(gov);
        // A worker phase interrupted by a restart (owner dead, no task): no ledger row, idea requeued.
        let idea = crate::ideas::add(&ws, IdeaDraft { text: "a gradient boosted baseline".into(), ..Default::default() }, IdeaSource::User).unwrap().unwrap();
        crate::ideas::set_status(&ws, &idea.id, IdeaStatus::Running, Some("e0003"), None).unwrap();
        step::save_meta_pub(&ws, &ExpMeta { exp: "e0003".into(), idea: "x".into(), idea_id: Some(idea.id.clone()), ..Default::default() }).unwrap();
        save(&ws, &Lane { exp: "e0003".into(), idea_id: Some(idea.id.clone()), stage: Stage::Worker, kind: "worker".into(), owner_pid: 999_999_999, ..Default::default() }).unwrap();
        // A smoke kernel pushed before the restart: its pending row is still open.
        lane_at_smoke(&ws, "e0001", None);
        advance(&ws, &comp, &kg).await.unwrap();
        let e3 = load(&ws, "e0003").unwrap();
        assert!(e3.committed && e3.stage == Stage::Failed);
        assert_eq!(crate::ideas::get(&ws, &idea.id).unwrap().unwrap().status, IdeaStatus::Queued);
        let rows: Vec<LedgerRow> = store::read_jsonl(&ws.ledger()).unwrap_or_default();
        assert!(!rows.iter().any(|r| r.exp == "e0003"), "a restart is not the idea's failure: no ledger row");
        let ev: Vec<serde_json::Value> = crate::events::read_all(&ws);
        assert!(ev.iter().any(|e| e["kind"] == "exp_interrupted" && e["data"]["exp"] == "e0003"));
        // "Restart": the session governor is rebuilt from pending rows; the lane keeps polling.
        let fresh: &'static kjobs::Governor = Box::leak(Box::new(kjobs::Governor::new_in(d.path().join("sessions2"), 2, 4)));
        let pend: Vec<_> = step::pending_latest(&ws).unwrap().into_iter().filter(|p| p.status == PendingStatus::Pending).map(|p| (p.kernel_ref, crate::sessions::Kind::Cpu, "comp-x".to_string(), p.ts, std::time::Duration::from_secs(3600))).collect();
        assert_eq!(fresh.rebuild(&pend).unwrap(), 1);
        assert_eq!(fresh.in_use(), (0, 1));
        // The reconcile of the old step path leaves lane experiments alone.
        let r = step::reconcile_with(&ws, &kg).await.unwrap();
        assert!(r.iter().all(|x| x.exp != "e0001"), "{r:?}");
        // Another process holds the apply lock: this one skips the queue.
        let held = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(ws.root.join("apply.lock")).unwrap();
        held.lock().unwrap();
        for _ in 0..3 {
            advance(&ws, &comp, &kg).await.unwrap();
        }
        assert_eq!(load(&ws, "e0001").unwrap().stage, Stage::Scored);
        let other = std::thread::spawn({
            let ws = ws.clone();
            let comp = comp.clone();
            move || tokio::runtime::Runtime::new().unwrap().block_on(apply(&ws, &comp, Auditor::Fixed(true))).unwrap().len()
        });
        assert_eq!(other.join().unwrap(), 0, "the queue is processed under the file lock");
        held.unlock().unwrap();
        assert_eq!(apply(&ws, &comp, Auditor::Fixed(true)).await.unwrap().len(), 1);
    }

    const LIVE_CPU: &str = r#"
import hk
import numpy as np
from sklearn.ensemble import HistGradientBoostingClassifier

def prep(df):
    X = df[["Pclass", "Age", "SibSp", "Parch", "Fare"]].copy()
    X["Sex"] = (df["Sex"] == "male").astype(int)
    return X

def fit(train, unlabeled):
    hk.seed_everything()
    hk.report(n_train=len(train), n_unlabeled=len(unlabeled), device=hk.DEVICE, budget=round(hk.time_left()))
    return HistGradientBoostingClassifier(max_iter=80, random_state=hk.SEED).fit(prep(train), train[hk.TARGET_COLS[0]])

def predict(model, features):
    return model.predict(prep(features))
"#;

    const LIVE_GPU: &str = r#"
import hk
import numpy as np
import torch

def prep(df):
    X = df[["Pclass", "Age", "SibSp", "Parch", "Fare"]].astype(float).fillna(0.0).to_numpy()
    X = np.c_[X, (df["Sex"] == "male").astype(float).to_numpy()]
    return (X - X.mean(0)) / (X.std(0) + 1e-6)

def train_one(X, y, device):
    torch.manual_seed(hk.SEED)
    m = torch.nn.Sequential(torch.nn.Linear(X.shape[1], 64), torch.nn.ReLU(), torch.nn.Linear(64, 1)).to(device)
    opt = torch.optim.Adam(m.parameters(), lr=1e-2)
    amp = hk.amp()
    xt = torch.tensor(X, dtype=torch.float32, device=device)
    yt = torch.tensor(y, dtype=torch.float32, device=device).view(-1, 1)
    for _ in range(200):
        with amp.autocast():
            loss = torch.nn.functional.binary_cross_entropy_with_logits(m(xt), yt)
        amp.step(loss, opt)
    return m.to("cpu").eval()

def fit(train, unlabeled):
    hk.seed_everything()
    X, y = prep(train), train[hk.TARGET_COLS[0]].to_numpy()
    def fold(k, tr, va, device):
        m = train_one(X[tr], y[tr], device)
        with torch.no_grad():
            p = (m(torch.tensor(X[va], dtype=torch.float32)).numpy().ravel() > 0).astype(int)
        return float((p == y[va]).mean()), device
    res = hk.parallel_folds(fold, hk.cv_splits(train)[:4])
    hk.report(device=hk.DEVICE, n_gpu=hk.N_GPU, fold_acc=[r[0] for r in res], fold_devices=[r[1] for r in res], cuda=torch.cuda.is_available())
    return train_one(X, y, hk.DEVICE)

def predict(model, features):
    with torch.no_grad():
        return (model(torch.tensor(prep(features), dtype=torch.float32)).numpy().ravel() > 0).astype(int)
"#;

    /// LIVE (pushes real private kernels; run alone): `HK_LIVE=1 cargo test -p harnessd --
    /// --ignored live_titanic_lanes --nocapture`. A scratch harness home with a copy of the titanic
    /// workspace marked as a code competition: two lanes at once (CPU HGB with a saved model; a
    /// short T4×2 torch run, timeout capped at 10 min) → apply in finish order → GPU ledger
    /// settled against `kaggle quota` → the package job's offline rehearsal of the CPU model.
    /// Never submits (HK_NO_SUBMIT, and the test stops at the submit stage).
    #[tokio::test]
    #[ignore]
    async fn live_titanic_lanes_gpu_package() {
        assert_eq!(std::env::var("HK_LIVE").as_deref(), Ok("1"), "set HK_LIVE=1");
        std::env::set_var("HK_NO_SUBMIT", "1");
        std::env::set_var("HK_MAX_GPU_TIMEOUT_S", "600");
        std::env::set_var("HK_POLL_SCHEDULE", "20,30,45");
        let real = crate::paths::hk_home().join("comps/titanic");
        let home = std::env::var("HK_LIVE_HOME").map(PathBuf::from).unwrap_or_else(|_| std::env::temp_dir().join(format!("hk-live-{}", std::process::id())));
        std::env::set_var("HK_HOME", &home);
        let ws = Ws { slug: "titanic".into(), root: home.join("comps/titanic") };
        for d in [ws.split_dir(), ws.work_dir(), ws.raw_dir(), ws.jobs_dir(), ws.cards_dir(), ws.runs_dir()] {
            std::fs::create_dir_all(d).unwrap();
        }
        for f in ["split.json", "holdout_labels.csv", "profile.json"] {
            if real.join("split").join(f).exists() && !ws.split_dir().join(f).exists() {
                std::fs::copy(real.join("split").join(f), ws.split_dir().join(f)).unwrap();
            }
        }
        let mut comp: Comp = store::load_json(&real.join("comp.json")).unwrap();
        comp.slug = "titanic".into();
        comp.gpu_hours_week = 2.0;
        comp.code = Some(crate::package::CodeCfg { hidden_rows: Some(418), runtime_noise_s: 30.0, cpu_limit_h: 9.0, ..Default::default() });
        store::save_json(&ws.comp_json(), &comp).unwrap();
        if !ws.state_json().exists() {
            store::save_json(&ws.state_json(), &State { phase: "explore".into(), ..Default::default() }).unwrap();
        }
        let kg = Kaggle::new().unwrap();
        let q0 = gpu::quota(&kg).await.unwrap();
        println!("quota before: {q0:?}");
        let tag = std::env::var("HK_LIVE_TAG").unwrap_or_else(|_| "e9001".into());
        let (cpu_exp, gpu_exp) = (tag.clone(), format!("e{}", tag.trim_start_matches('e').parse::<u32>().unwrap() + 1));
        for (exp, src, need) in [(&cpu_exp, LIVE_CPU, gpu::Need::default()), (&gpu_exp, LIVE_GPU, gpu::Need { gpu: true, hours: 0.25, cpu_ok: false })] {
            if is_lane(&ws, exp) {
                continue;
            }
            std::fs::create_dir_all(ws.exp_dir(exp)).unwrap();
            std::fs::write(ws.exp_dir(exp).join("solution.py"), src).unwrap();
            std::fs::create_dir_all(ws.jobs_dir().join(exp)).unwrap();
            std::fs::write(kernel_solution_path(&ws, exp), src).unwrap();
            step::save_meta_pub(&ws, &ExpMeta { exp: exp.clone(), idea: format!("live check {exp}"), started: Some(now()), notes: "live".into(), ..Default::default() }).unwrap();
            save(&ws, &Lane { exp: exp.clone(), stage: Stage::Smoke, kind: "rerun:live".into(), gpu_need: need, dispatched: Some(now()), owner_pid: std::process::id(), ..Default::default() }).unwrap();
        }
        let t0 = std::time::Instant::now();
        loop {
            advance(&ws, &comp, &kg).await.unwrap();
            let ls: Vec<Lane> = all(&ws).unwrap();
            let line: Vec<String> = ls.iter().map(|l| format!("{} {:?} {}", l.exp, l.stage, l.wait.clone().unwrap_or_default())).collect();
            println!("[{:>4}s] {} | sessions {:?}", t0.elapsed().as_secs(), line.join(" | "), kg.gov().in_use());
            if ls.iter().all(|l| matches!(l.stage, Stage::Scored | Stage::Failed | Stage::Applied)) {
                break;
            }
            assert!(t0.elapsed().as_secs() < 3600, "live run took over an hour");
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        }
        let done = apply(&ws, &comp, Auditor::Fixed(true)).await.unwrap();
        for c in &done {
            println!("applied {} {:?} holdout {:?} champion {}", c.row.exp, c.row.status, c.row.holdout, c.row.champion);
        }
        for e in [&cpu_exp, &gpu_exp] {
            let card: serde_json::Value = store::load_json(&ws.cards_dir().join(format!("{e}.json"))).unwrap_or_default();
            println!("{e} compute: {} model: {} reports: {}", card["compute"], card["model"], card["reports"]);
        }
        let q1 = gpu::quota(&kg).await.unwrap();
        println!("quota after: {q1:?} (Δ {:.3} h)", q1.used_h - q0.used_h);
        for r in gpu::load_ledger_at(&home.join("gpu_ledger.jsonl")) {
            println!("gpu ledger: {} {} {} reserved {:.3} used {:?} wall {:?} note {:?}", r.kind, r.exp, r.accel, r.reserved_h, r.used_h, r.elapsed_h, r.note);
        }
        println!("multipliers: {:?}", gpu::load_state().multipliers);
        // The package job: offline rehearsal of the CPU model; stop at the submit stage.
        if crate::package::active(&ws).unwrap().is_empty() && !crate::package::job_path(&ws, &cpu_exp).exists() {
            crate::package::start(&ws, &comp, &cpu_exp, "user").unwrap();
        }
        loop {
            let j = crate::package::load_job(&ws, &cpu_exp).unwrap();
            if matches!(j.stage.as_str(), "submit" | "await_gate" | "refused" | "failed" | "done" | "poll") {
                println!("package: stage {} gate {:?} projected {:?} failure {:?}\nrehearsal: {}", j.stage, j.gate, j.projected_s, j.failure, j.rehearsal.clone().unwrap_or_default());
                assert_ne!(j.stage, "poll", "nothing may be submitted");
                break;
            }
            if let Some(l) = crate::package::advance(&ws, &comp, &kg).await.unwrap() {
                println!("[{:>4}s] {l}", t0.elapsed().as_secs());
            }
            assert!(t0.elapsed().as_secs() < 5400);
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        }
        println!("live home: {}", home.display());
    }

    #[test]
    fn idea_gate_checks_running_ideas() {
        let d = tempfile::tempdir().unwrap();
        let (ws, _comp) = setup(d.path());
        let draft = |t: &str| IdeaDraft { text: t.into(), mechanism: "target encoding of the ticket prefix captures group survival".into(), test: "holdout accuracy gain above 0.005".into(), ..Default::default() };
        let a = crate::ideas::add(&ws, draft("target-encode the ticket prefix with 5-fold smoothing"), IdeaSource::Strategist).unwrap().unwrap();
        crate::ideas::set_status(&ws, &a.id, IdeaStatus::Running, Some("e0001"), None).unwrap();
        let r = crate::ideas::add(&ws, draft("target-encode the ticket prefix with 5-fold smoothing"), IdeaSource::Auditor).unwrap();
        assert!(r.unwrap_err().reason.contains("Running"), "a duplicate of a running idea is refused");
    }

    #[test]
    fn dispatch_rules_and_gpu_plan() {
        let lane = |exp: &str, parent: Option<&str>, fam: Option<&str>| Lane { exp: exp.into(), stage: Stage::Smoke, parent: parent.map(String::from), family_claim: fam.map(String::from), ..Default::default() };
        let idea = |parent: Option<&str>, fam: Option<&str>| Idea { id: "i9".into(), ts: now(), source: IdeaSource::Strategist, draft: IdeaDraft { text: "t".into(), parent: parent.map(String::from), family: fam.map(String::from), ..Default::default() }, status: IdeaStatus::Queued, deadline: None, exp: None, reason: None };
        let flying = vec![lane("e1", Some("e0"), Some("gbdt")), lane("e2", None, None)];
        assert!(conflict(&idea(Some("e0"), None), &flying).unwrap().contains("parent e0"));
        assert!(conflict(&idea(None, Some("GBDT")), &flying).unwrap().contains("family"));
        assert!(conflict(&idea(Some("e5"), Some("nn")), &flying).is_none());
        let c = Comp { lanes: 2, ..Default::default() };
        assert_eq!(capacity(&c, &flying).free, 0);
        let mut w = lane("e3", None, None);
        w.stage = Stage::Full;
        w.gpu_need = gpu::Need { gpu: true, hours: 2.0, cpu_ok: false };
        w.wait = Some("pacing".into());
        let cap = capacity(&c, &[lane("e1", None, None), w.clone()]);
        assert_eq!(cap, Capacity { free: 1, gpu_busy: true }, "a GPU wait holds no lane; CPU ideas continue");
        let gpu_need = gpu::Need { gpu: true, hours: 2.0, cpu_ok: false };
        let torch = "import torch\n";
        let mut g = Comp { gpu_hours_week: 10.0, ..Default::default() };
        assert!(matches!(gpu_plan(&g, &gpu_need, torch, 0, 0), GpuPlan::Gpu(_)));
        assert!(matches!(gpu_plan(&g, &gpu::Need::default(), torch, 0, 0), GpuPlan::Cpu(_)), "the model said no GPU");
        assert!(matches!(gpu_plan(&g, &gpu_need, "import sklearn\n", 0, 0), GpuPlan::Cpu(_)), "no GPU-capable code");
        g.gpu_hours_week = 0.0;
        assert!(matches!(gpu_plan(&g, &gpu_need, torch, 0, 0), GpuPlan::Refuse(_)), "never moved to CPU unless cpu_ok");
        assert!(matches!(gpu_plan(&g, &gpu::Need { cpu_ok: true, ..gpu_need }, torch, 0, 0), GpuPlan::Cpu(_)));
        assert!(rerun_matches(0.8001, 0.8, true) && !rerun_matches(0.81, 0.8, true) && !rerun_matches(0.8001, 0.8, false));
        assert!(gpu_brief_line(&Comp { gpu_hours_week: 5.0, ..Default::default() }, &gpu::Need { gpu: true, hours: 2.0, cpu_ok: false }).unwrap().contains("hk.DEVICE"));
    }
}

#[cfg(test)]
mod colab_wait_tests {
    use super::*;

    #[test]
    fn a_colab_only_lane_stops_waiting_after_the_cap() {
        let t0 = chrono::Utc::now();
        assert!(!colab_wait_over(t0, t0 + chrono::Duration::hours(COLAB_WAIT_H - 1)));
        assert!(colab_wait_over(t0, t0 + chrono::Duration::hours(COLAB_WAIT_H)));
    }

    #[test]
    fn colab_retries_are_capped_from_the_first_attempt_and_gates_expire() {
        let t0 = chrono::Utc::now();
        let h = |n: i64| t0 + chrono::Duration::hours(n);
        assert!(!colab_gave_up(0, None, t0), "never tried");
        assert!(!colab_gave_up(2, Some(t0), h(1)));
        assert!(colab_gave_up(COLAB_RETRY_MAX, Some(t0), h(1)), "too many jobs that never ran");
        assert!(colab_gave_up(1, Some(t0), h(COLAB_WAIT_H)), "waiting since the first attempt");
        assert!(!colab_gate_expired(t0, h(COLAB_WAIT_H - 1)));
        assert!(colab_gate_expired(t0, h(COLAB_WAIT_H)), "an unanswered colab_run gate stops holding the lane");
    }

    #[test]
    fn a_lane_error_repeated_three_times_frees_the_lane_and_requeues_the_idea() {
        let d = tempfile::tempdir().unwrap();
        let ws = Ws { slug: "le".into(), root: d.path().to_path_buf() };
        std::fs::create_dir_all(ws.jobs_dir()).unwrap();
        let draft = IdeaDraft { text: "Swap the GBDT for a linear model on the raw features".into(), ..Default::default() };
        let idea = crate::ideas::add(&ws, draft, IdeaSource::User).unwrap().map_err(|r| anyhow::anyhow!("{r:?}")).unwrap();
        crate::ideas::set_status(&ws, &idea.id, IdeaStatus::Running, None, None).unwrap();
        let lane = Lane { exp: "e0001".into(), idea_id: Some(idea.id.clone()), stage: Stage::Smoke, ..Default::default() };
        save(&ws, &lane).unwrap();
        for i in 1..crate::streaks::STREAK_MAX {
            lane_error(&ws, "e0001", &format!("kaggle push rejected: bad metadata (try {i})")).unwrap();
            assert!(load(&ws, "e0001").unwrap().in_flight(), "error {i} is retried");
        }
        lane_error(&ws, "e0001", "kaggle push rejected: bad metadata (try 3)").unwrap();
        let l = load(&ws, "e0001").unwrap();
        assert!(!l.in_flight() && l.failed_row.is_none(), "freed, no ledger row");
        assert_eq!(crate::ideas::get(&ws, &idea.id).unwrap().unwrap().status, IdeaStatus::Queued);
        // The stopped data kernel never counts against a lane.
        let lane = Lane { exp: "e0002".into(), stage: Stage::Smoke, ..Default::default() };
        save(&ws, &lane).unwrap();
        for _ in 0..5 {
            lane_error(&ws, "e0002", "the label-isolation data kernel failed 2 times (x); experiments wait").unwrap();
        }
        assert!(load(&ws, "e0002").unwrap().in_flight());
    }

    #[test]
    fn a_blocked_run_requeues_its_idea_once_then_closes_it() {
        let (_d, ws) = {
            let d = tempfile::tempdir().unwrap();
            let ws = Ws { slug: "bl".into(), root: d.path().to_path_buf() };
            (d, ws)
        };
        let idea = crate::ideas::add(&ws, crate::model::IdeaDraft { text: "pool from the attached catalogue".into(), mechanism: "more candidates reach the ranker".into(), test: "holdout gain above noise".into(), ..Default::default() }, crate::model::IdeaSource::Strategist).unwrap().unwrap();
        let row = |exp: &str| step::base_row_pub(&ExpMeta { exp: exp.into(), idea: "pool from the attached catalogue".into(), ..Default::default() }, crate::model::ExpStatus::WorkerFailed, Some(format!("{}: lint refused the attached path", step::WORKER_BLOCKED)));
        for (k, exp) in ["e0001", "e0002", "e0003"].iter().enumerate() {
            store::append_jsonl(&ws.ledger(), &row(exp)).unwrap();
            close_idea(&ws, &idea.id, &row(exp)).unwrap();
            let st = crate::ideas::get(&ws, &idea.id).unwrap().unwrap().status;
            assert_eq!(st, if k + 1 < MAX_BLOCKED_RUNS { IdeaStatus::Queued } else { IdeaStatus::Done }, "run {k}");
        }
        // Recovery: a Done idea whose last run was blocked once goes back (once per workspace).
        let d2 = tempfile::tempdir().unwrap();
        let ws2 = Ws { slug: "br".into(), root: d2.path().to_path_buf() };
        let i2 = crate::ideas::add(&ws2, crate::model::IdeaDraft { text: "pool from the attached catalogue".into(), mechanism: "more candidates reach the ranker".into(), test: "holdout gain above noise".into(), ..Default::default() }, crate::model::IdeaSource::Strategist).unwrap().unwrap();
        store::append_jsonl(&ws2.ledger(), &row("e0001")).unwrap();
        crate::ideas::set_status(&ws2, &i2.id, IdeaStatus::Done, Some("e0001"), Some("WorkerFailed: worker blocked")).unwrap();
        assert_eq!(requeue_blocked_once(&ws2).unwrap(), 1);
        assert_eq!(crate::ideas::get(&ws2, &i2.id).unwrap().unwrap().status, IdeaStatus::Queued);
        assert_eq!(requeue_blocked_once(&ws2).unwrap(), 0, "once");
    }
}
