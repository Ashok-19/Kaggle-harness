//! The step cycle, the split job and crash recovery.
//!
//! step: experimenter worker → lint → provenance → smoke kernel → full kernel → (debug by
//! resuming the same session on failure, bounded) → spot re-score → result card → ledger row →
//! champion update.
//!
//! Crash recovery (docs/m1-s3.md): every kernel push appends a `pending` row to
//! `pending.jsonl` and the experiment's harness-side facts live in `jobs/<exp>/meta.json`, so
//! `reconcile` can finish an experiment after a restart without its worker. The post-worker part
//! of the cycle (`run_kernels` + `finish` + `commit_row`) is shared by step, rerun and reconcile.

use crate::accept;
use crate::context;
use crate::engine::{self, WorkerSpec};
use crate::kernel::{self, Mode, Split};
use crate::kjobs::{self, Accel, JobSpec, KStatus, Kaggle};
use crate::lint;
use crate::provenance;
use crate::model::*;
use crate::ops;
use crate::paths::{self, Ws};
use crate::rescore;
use crate::server::{self, ServerCtx};
use crate::store;
use anyhow::{bail, Context, Result};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// Debug rounds (resumes of the same session) per experiment.
const MAX_DEBUG_ROUNDS: u32 = 10;
/// Minimum relative gain for deterministic (exact-objective) scorers.
const MIN_REL_EFFECT: f64 = 1e-4;
pub(crate) const WORKER_TIMEOUT: Duration = Duration::from_secs(12 * 3600);
const SMOKE_TIMEOUT: Duration = Duration::from_secs(kernel::SMOKE_TIMEOUT_S);

const EXPERIMENTER_TOOLS: &[&str] = &["Read", "Write", "Edit", "Bash", "Glob", "Grep", "WebSearch", "WebFetch"];
/// Loops that fail the experiment (each one already restarted the session once).
const MAX_LOOPS: u32 = 5;
const EXPERIMENTER_MCP: &[&str] = &[
    "goal_show",
    "plan_show",
    "ledger_query",
    "result_card",
    "experiment_submit",
    "kaggle_read",
    "read_note",
    "paper_search",
    "paper_read",
    "code_search",
    "kaggle_analyze",
];

fn kernel_slug(ws: &Ws, slot: &str) -> String {
    crate::objective::kernel_slug(ws, slot)
}

/// The only place kernel specs are built: enforces the external-source allowlist.
pub fn job_spec(ws: &Ws, comp: &Comp, slot: &str, code: String) -> Result<JobSpec> {
    let spec = JobSpec {
        slug: kernel_slug(ws, slot),
        title: kernel_slug(ws, slot),
        code,
        competition_sources: vec![comp.competition.clone()],
        dataset_sources: vec![],
        kernel_sources: vec![],
        model_sources: vec![],
        accel: Accel::Cpu,
        internet: false,
        docker_image: None,
    };
    kjobs::check_sources(&spec, &comp.competition, &comp.allowed_sources)?;
    Ok(spec)
}

fn record_job(ws: &Ws, exp: Option<&str>, kind: &str, kernel_ref: &str, status: &str, elapsed: Option<f64>, accel: &Accel) -> Result<()> {
    store::append_jsonl(
        &ws.jobs(),
        &JobRecord {
            ts: now(),
            exp: exp.map(String::from),
            kind: kind.into(),
            kernel_ref: kernel_ref.into(),
            status: status.into(),
            elapsed_s: elapsed,
            // "gpu:T4x2" for GPU runs (the digest counts GPU hours by "gpu").
            accel: if accel.is_gpu() { format!("gpu:{}", accel.label()) } else { accel.label() },
        },
    )
}

pub fn load_split(ws: &Ws) -> Result<Split> {
    let p = ws.split_dir().join("split.json");
    if !p.exists() {
        bail!("no split yet for {}: build it with Actions › Rebuild the split", ws.slug);
    }
    store::load_json(&p)
}

/// Run the harness-owned split kernel and install split/ and work/_sample/.
pub async fn split(ws: &Ws) -> Result<()> {
    let comp = ops::load_comp(ws)?;
    if !comp.approved {
        bail!("the mission gate of {} is not approved yet: approve it on the Gates screen (Needs you)", ws.slug);
    }
    let kg = Kaggle::new()?;
    // Entry check first: a competition we have not joined can't be submitted to.
    ops::entry_check(ws, &comp, &kg).await?;
    if comp.scorer == ScorerType::Adapter {
        return split_adapter(ws, &comp, &kg).await;
    }
    let code = kernel::assemble_split(&comp)?;
    let spec = job_spec(ws, &comp, "split", code)?;
    let job_dir = ws.jobs_dir().join("split");
    let build = job_dir.join("build");
    let out = job_dir.join("out");
    paths::ensure_dir(&build)?;
    paths::ensure_dir(&out)?;
    let allow = ["hk_split.json", "hk_holdout_labels.csv", "hk_sample_train.csv", "hk_sample_test.csv", "hk_holdout_blocks.csv"];
    println!("pushing split kernel {} ...", spec.slug);
    let o = kg.run(&spec, &build, &out, SMOKE_TIMEOUT, &allow).await?;
    record_job(ws, None, "split", &o.kernel_ref, &format!("{:?}", o.status), Some(o.elapsed_s), &Accel::Cpu)?;
    std::fs::write(ws.raw_dir().join("split.log"), store::tail(&o.log_text, 200_000))?;
    if o.status != KStatus::Complete {
        bail!("split kernel ended {:?}:\n{}", o.status, o.log_tail);
    }
    for f in &allow[..4] {
        if !out.join(f).exists() {
            bail!("split kernel did not produce {f}:\n{}", o.log_tail);
        }
    }
    let split_bytes = std::fs::read(out.join("hk_split.json"))?;
    let split: Split = serde_json::from_slice(&split_bytes).context("parse hk_split.json")?;
    let sd = ws.split_dir();
    std::fs::write(sd.join("split.json"), &split_bytes)?;
    std::fs::copy(out.join("hk_holdout_labels.csv"), sd.join("holdout_labels.csv"))?;
    if out.join("hk_holdout_blocks.csv").exists() {
        std::fs::copy(out.join("hk_holdout_blocks.csv"), sd.join("holdout_blocks.csv"))?;
    }
    if let Some(p) = kernel::parse_profile(&o.log_text) {
        store::save_json(&sd.join("profile.json"), &p)?;
    }
    install_sample(ws, &comp, &split, &out)?;
    let sha = store::sha256_hex(&split_bytes);
    // The sealed vault (vault.rs): a fifth of the holdout that only final picks are scored on,
    // and (V3) a tenth more as the canary, read once at exploit entry.
    match crate::vault::carve_with(ws, &sha, &out.join("hk_holdout_labels.csv"), &comp.id_col, holdout_blocks(ws).as_ref(), true) {
        Ok(v) => println!("vault: {v}"),
        Err(e) => println!("vault not carved: {e:#}"),
    }
    let mut ep = crate::cv::load_epoch(ws)?;
    ep.split_sha = Some(sha.clone());
    ep.scheme = Some(crate::cv::spec_of(&comp));
    ep.started.get_or_insert_with(now);
    crate::cv::save_epoch(ws, &ep)?;
    context::update_state(ws, |st| {
        st.split_sha = Some(sha.clone());
        if st.phase == "onboard" {
            st.phase = "explore".into();
        }
    })?;
    ops::event(ws, "split_done", json!({"sha": sha, "holdout": split.holdout_ids.len(), "folds_rows": split.folds.len(), "scheme": split.scheme().as_str(), "epoch": ep.epoch}))?;
    println!(
        "split installed: {} holdout ids, {} fold rows, sha {}",
        split.holdout_ids.len(),
        split.folds.len(),
        &sha[..12]
    );
    Ok(())
}

/// The split of an adapter competition: the pinned adapter's units and keys, a grouped holdout
/// with no dedup key across the line, and the holdout labels (harness-only).
async fn split_adapter(ws: &Ws, comp: &Comp, kg: &Kaggle) -> Result<()> {
    let src = crate::adapter::pinned(ws, comp)?;
    let code = crate::adapter::assemble_job(comp, &src, "split", json!({}), None)?;
    let spec = job_spec(ws, comp, "split", code)?;
    let job_dir = ws.jobs_dir().join("split");
    let (build, out) = (job_dir.join("build"), job_dir.join("out"));
    let _ = std::fs::remove_dir_all(&out);
    paths::ensure_dir(&build)?;
    paths::ensure_dir(&out)?;
    let allow = ["hk_split.json", "hk_holdout_labels.json"];
    println!("pushing adapter split kernel {} ...", spec.slug);
    let o = kg.run(&spec, &build, &out, SMOKE_TIMEOUT, &allow).await?;
    record_job(ws, None, "split", &o.kernel_ref, &format!("{:?}", o.status), Some(o.elapsed_s), &Accel::Cpu)?;
    std::fs::write(ws.raw_dir().join("split.log"), store::tail(&o.log_text, 200_000))?;
    let res = kernel::parse_result(&o.log_text);
    if o.status != KStatus::Complete || allow.iter().any(|f| !out.join(f).exists()) {
        bail!("adapter split kernel ended {:?}: {}", o.status, res.and_then(|r| r.error).unwrap_or_else(|| o.log_tail.clone()));
    }
    let split_bytes = std::fs::read(out.join("hk_split.json"))?;
    let split: Split = serde_json::from_slice(&split_bytes).context("parse hk_split.json")?;
    let sd = ws.split_dir();
    paths::ensure_dir(&sd)?;
    std::fs::write(sd.join("split.json"), &split_bytes)?;
    std::fs::copy(out.join("hk_holdout_labels.json"), sd.join("holdout_labels.json"))?;
    let sha = store::sha256_hex(&split_bytes);
    // The sealed vault (vault.rs): a fifth of the holdout units, by whole group, as a uid list
    // the metric step leaves out of every score but the final-pick check.
    let groups: Option<std::collections::HashMap<String, String>> = split.extra.get("holdout_groups").and_then(|g| serde_json::from_value(g.clone()).ok()).filter(|g: &std::collections::HashMap<String, String>| !g.is_empty());
    match crate::vault::carve_units(ws, &sha, &split.holdout_ids, groups.as_ref()) {
        Ok(v) => println!("vault: {v}"),
        Err(e) => println!("vault not carved: {e:#}"),
    }
    let mut ep = crate::cv::load_epoch(ws)?;
    ep.split_sha = Some(sha.clone());
    ep.started.get_or_insert_with(now);
    crate::cv::save_epoch(ws, &ep)?;
    crate::context::update_state(ws, |st| {
        st.split_sha = Some(sha.clone());
        if st.phase == "onboard" {
            st.phase = "explore".into();
        }
    })?;
    ops::event(ws, "split_done", json!({"sha": sha, "holdout": split.holdout_ids.len(), "folds_rows": split.folds.len(), "adapter": true, "epoch": ep.epoch}))?;
    println!("adapter split installed: {} holdout units, {} fit units, sha {}", split.holdout_ids.len(), split.folds.values().filter(|v| **v >= 0).count(), &sha[..12]);
    Ok(())
}

fn install_sample(ws: &Ws, comp: &Comp, split: &Split, out: &Path) -> Result<()> {
    let sd = ws.sample_dir();
    paths::ensure_dir(&sd)?;
    std::fs::copy(out.join("hk_sample_train.csv"), sd.join("train.csv"))?;
    std::fs::copy(out.join("hk_sample_test.csv"), sd.join("test.csv"))?;
    std::fs::write(sd.join("hk.py"), kernel::KIT_SRC)?;
    std::fs::write(sd.join("run_local.py"), kernel::RUN_LOCAL)?;
    std::fs::write(sd.join("hk_config.json"), kernel::local_config_json(comp, split))?;
    Ok(())
}

pub fn next_exp_id(ws: &Ws) -> Result<String> {
    context::update_state(ws, |st| {
        st.next_exp_seq += 1;
        format!("e{:04}", st.next_exp_seq)
    })
}

pub fn worker_spec(ws: &Ws, comp: &Comp, exp: &str, prompt: String, socket: &Path, round: u32) -> Result<WorkerSpec> {
    let home = paths::home_dir();
    let rc = &crate::roles::resolve("experimenter", Some(comp)).cfg;
    Ok(WorkerSpec {
        role: "experimenter".into(),
        model: rc.model.clone(),
        effort: rc.effort.clone(),
        system_prompt: context::system_prompt(ws, comp, "experimenter"),
        prompt,
        tools: EXPERIMENTER_TOOLS.iter().map(|s| s.to_string()).collect(),
        // kaggle_analyze: wherever it has a safe kernel (analyze::available).
        mcp_tools: EXPERIMENTER_MCP.iter().filter(|t| **t != "kaggle_analyze" || crate::analyze::available(comp)).map(|s| s.to_string()).collect(),
        max_turns: rc.max_turns,
        cwd: ws.work_dir(),
        // S1: the whole work/ dir is writable (the brief confines writes to <exp>/); the
        // harness keeps its own copy of every pushed script under jobs/.
        writable: vec![ws.work_dir()],
        // Imported prior work (prior_work.rs), once approved: readable, never writable.
        // Public notebook sources (intel/kernels) too: workers reuse their ideas and code.
        readonly: [paths::home_ro_allowlist(), if crate::prior_work::enabled(ws) { vec![crate::prior_work::src_dir(ws)] } else { vec![] }, Some(ws.root.join("intel").join("kernels")).filter(|p| p.is_dir() && !crate::provenance::ideas_only(comp)).into_iter().collect()].concat(),
        hidden: vec![home.clone()],
        socket: socket.to_path_buf(),
        resume: None,
        run_dir: ws.runs_dir().join(exp).join(format!("r{round}")),
        timeout: WORKER_TIMEOUT,
        hook_exe: crate::engine::hook_exe()?,
        limits: None,
    })
}

pub(crate) struct KernelRun {
    pub ok: bool,
    pub result: Option<kernel::HkResult>,
    pub error: String,
    pub log_tail: String,
    pub log_text: String,
    pub kernel_ref: String,
    pub out_dir: PathBuf,
    pub elapsed_s: f64,
}

// ---------- crash-recovery records ----------

pub fn pending_path(ws: &Ws) -> PathBuf {
    ws.root.join("pending.jsonl")
}

fn meta_path(ws: &Ws, exp: &str) -> PathBuf {
    ws.jobs_dir().join(exp).join("meta.json")
}

pub fn load_meta(ws: &Ws, exp: &str) -> Result<ExpMeta> {
    store::load_json(&meta_path(ws, exp))
}

fn save_meta(ws: &Ws, m: &ExpMeta) -> Result<()> {
    paths::ensure_dir(&ws.jobs_dir().join(&m.exp))?;
    let disk = store::load_json::<ExpMeta>(&meta_path(ws, &m.exp)).ok();
    // exp.stage events for the objective lane (its stage lives in the meta).
    if let Some(o) = &m.obj {
        let old = disk.as_ref().and_then(|x| x.obj.as_ref().map(|y| y.stage.clone()));
        crate::stages::obj_transition(ws, &m.exp, old.as_deref(), &o.stage, None);
    }
    // Public inputs are only ever added (the worker declares them through experiment_submit
    // while the step holds its own copy): a save never drops one already on disk.
    let mut m = m.clone();
    for i in disk.map(|d| d.public_inputs).unwrap_or_default() {
        if !m.public_inputs.iter().any(|x| x.reference == i.reference) {
            m.public_inputs.push(i);
        }
    }
    store::save_json(&meta_path(ws, &m.exp), &m)
}

/// Latest pending row per (exp, mode), in file order of first appearance.
pub fn pending_latest(ws: &Ws) -> Result<Vec<PendingRec>> {
    let rows: Vec<PendingRec> = store::read_jsonl(&pending_path(ws))?;
    let mut order: Vec<(String, String)> = vec![];
    let mut m: std::collections::HashMap<(String, String), PendingRec> = Default::default();
    for r in rows {
        let k = (r.exp.clone(), r.mode.clone());
        if !m.contains_key(&k) {
            order.push(k.clone());
        }
        m.insert(k, r);
    }
    Ok(order.into_iter().filter_map(|k| m.remove(&k)).collect())
}

fn mode_str(mode: Mode) -> &'static str {
    mode.as_str()
}

#[allow(clippy::too_many_arguments)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn append_pending_mode_pub(ws: &Ws, exp: &str, mode: &str, kref: &str, idea_id: Option<&str>, status: PendingStatus, ok: Option<bool>, note: Option<String>) -> Result<()> {
    append_pending_mode(ws, exp, mode, kref, idea_id, status, ok, note)
}

fn append_pending_mode(ws: &Ws, exp: &str, mode: &str, kref: &str, idea_id: Option<&str>, status: PendingStatus, ok: Option<bool>, note: Option<String>) -> Result<()> {
    store::append_jsonl(&pending_path(ws), &PendingRec { ts: now(), exp: exp.into(), mode: mode.into(), kernel_ref: kref.into(), idea_id: idea_id.map(String::from), status, ok, score: None, note, accel: None, timeout_s: None })
}

#[allow(clippy::too_many_arguments)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn append_pending_pub(ws: &Ws, exp: &str, mode: Mode, kref: &str, idea_id: Option<&str>, status: PendingStatus, ok: Option<bool>, score: Option<f64>, note: Option<String>) -> Result<()> {
    append_pending(ws, exp, mode, kref, idea_id, status, ok, score, note)
}

fn append_pending(ws: &Ws, exp: &str, mode: Mode, kref: &str, idea_id: Option<&str>, status: PendingStatus, ok: Option<bool>, score: Option<f64>, note: Option<String>) -> Result<()> {
    store::append_jsonl(
        &pending_path(ws),
        &PendingRec { ts: now(), exp: exp.into(), mode: mode_str(mode).into(), kernel_ref: kref.into(), idea_id: idea_id.map(String::from), status, ok, score, note, accel: None, timeout_s: None },
    )
}

/// Held while an experiment is being driven: an exclusive `flock` on `jobs/<exp>/lock` (audit
/// #7). It excludes other processes and other tasks of this one alike (every take opens its own
/// file description), and dies with its holder. The file is never deleted: unlinking a locked
/// file would let the next taker lock a fresh inode while the old holder still runs.
struct ExpLock(#[allow(dead_code)] std::fs::File);

fn open_exp_lock(ws: &Ws, exp: &str) -> Result<std::fs::File> {
    let d = ws.jobs_dir().join(exp);
    paths::ensure_dir(&d)?;
    Ok(std::fs::OpenOptions::new().create(true).truncate(false).read(true).write(true).open(d.join("lock"))?)
}

/// Take the experiment's lock, or None when someone (this process included) holds it.
fn try_lock_exp(ws: &Ws, exp: &str) -> Result<Option<ExpLock>> {
    let mut f = open_exp_lock(ws, exp)?;
    match f.try_lock() {
        Ok(()) => {
            use std::io::{Seek, Write};
            let _ = f.set_len(0);
            let _ = f.seek(std::io::SeekFrom::Start(0));
            let _ = write!(f, "{}", std::process::id());
            Ok(Some(ExpLock(f)))
        }
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
    }
}

/// Take the experiment's lock; held elsewhere is an error (callers that start new work).
fn lock_exp(ws: &Ws, exp: &str) -> Result<ExpLock> {
    try_lock_exp(ws, exp)?.with_context(|| format!("{exp} is being worked on elsewhere (its lock is held)"))
}

/// Is the experiment being driven right now (by another process or another task)?
fn exp_locked_by_other(ws: &Ws, exp: &str) -> bool {
    let p = ws.jobs_dir().join(exp).join("lock");
    let Ok(f) = std::fs::OpenOptions::new().read(true).write(true).open(&p) else { return false };
    matches!(f.try_lock(), Err(std::fs::TryLockError::WouldBlock))
}

pub(crate) fn save_meta_pub(ws: &Ws, m: &ExpMeta) -> Result<()> {
    save_meta(ws, m)
}

pub(crate) fn lock_exp_pub(ws: &Ws, exp: &str) -> Result<ExpLockGuard> {
    lock_exp(ws, exp).map(ExpLockGuard)
}

pub(crate) fn try_lock_exp_pub(ws: &Ws, exp: &str) -> Result<Option<ExpLockGuard>> {
    Ok(try_lock_exp(ws, exp)?.map(ExpLockGuard))
}

/// An experiment lock held by this process (dropped = released).
pub(crate) struct ExpLockGuard(#[allow(dead_code)] ExpLock);

pub(crate) fn exp_locked_by_other_pub(ws: &Ws, exp: &str) -> bool {
    exp_locked_by_other(ws, exp)
}

pub(crate) fn base_row_pub(meta: &ExpMeta, status: ExpStatus, failure: Option<String>) -> LedgerRow {
    base_row(meta, status, failure)
}

pub fn ledger_has(ws: &Ws, exp: &str) -> Result<bool> {
    let rows: Vec<LedgerRow> = store::read_jsonl(&ws.ledger())?;
    Ok(rows.iter().any(|r| r.exp == exp))
}

// ---------- kernels ----------

/// Per-experiment kernel slug (docs/mechanics.md §4): `hk-<s≤28>-<exp>-s|f|p`. One slug per
/// experiment and mode, so a pending row maps to one experiment, a trained model stays attachable
/// through `kernel_sources`, and recovery never guesses which version is current.
pub fn exp_slug(ws: &Ws, exp: &str, mode: &str) -> String {
    let m = match mode {
        "smoke" => "s",
        "full" => "f",
        "package" => "p",
        other => other,
    };
    format!("hk-{}-{exp}-{m}", crate::package::short_slug(&ws.slug))
}

/// A holdout experiment's kernel spec: the competition plus the experiment's public inputs
/// (`ExpMeta.public_inputs`, nbinputs.rs), each checked against the allowlist.
pub fn exp_job_spec(ws: &Ws, comp: &Comp, exp: &str, mode: Mode, code: String, accel: Accel, inputs: &[PublicInput]) -> Result<JobSpec> {
    let slug = exp_slug(ws, exp, mode.as_str());
    let mut spec = JobSpec { slug: slug.clone(), title: slug, code, competition_sources: vec![comp.competition.clone()], dataset_sources: vec![], kernel_sources: vec![], model_sources: vec![], accel, internet: false, docker_image: None };
    crate::nbinputs::attach(&mut spec, inputs);
    kjobs::check_sources(&spec, &comp.competition, &comp.allowed_sources)?;
    Ok(spec)
}

/// Label isolation (isolate.rs) on a checked spec: the competition is not mounted, the harness
/// data kernel's output is (a harness-owned source, added after the allowlist check). Another
/// competition a public notebook declared stays. Every kernel that runs agent code on a holdout
/// competition goes through here.
pub fn isolate_spec(spec: &mut JobSpec, comp: &Comp, data_kref: &str) {
    spec.competition_sources.retain(|c| *c != comp.competition);
    spec.kernel_sources.push(data_kref.to_string());
}

/// A pending row for any kernel (package, wheels...), with its accelerator and timeout so the
/// session governor can be rebuilt after a restart.
pub fn append_pending_kernel(ws: &Ws, exp: &str, mode: &str, kref: &str, idea_id: Option<&str>, accel: &Accel, timeout_s: u64) -> Result<()> {
    store::append_jsonl(
        &pending_path(ws),
        &PendingRec { ts: now(), exp: exp.into(), mode: mode.into(), kernel_ref: kref.into(), idea_id: idea_id.map(String::from), status: PendingStatus::Pending, ok: None, score: None, note: None, accel: Some(accel.label()), timeout_s: Some(timeout_s) },
    )
}

pub fn resolve_pending_kernel(ws: &Ws, exp: &str, mode: &str, kref: &str, ok: bool) -> Result<()> {
    append_pending_mode(ws, exp, mode, kref, None, PendingStatus::Done, Some(ok), None)
}

/// A pushed experiment kernel (kept in lane.json and `jobs/<exp>/<mode>/push.json`).
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct Pushed {
    pub kref: String,
    #[serde(default)]
    pub version: Option<u32>,
    pub accel: String,
    pub timeout_s: u64,
    /// Idempotency key: sha256(exp | mode | sha256(code)).
    pub key: String,
    pub pushed_at: chrono::DateTime<chrono::Utc>,
    #[serde(default)]
    pub reserved_h: f64,
    #[serde(default)]
    pub budget_s: u64,
}

pub fn push_key(exp: &str, mode: Mode, code: &str) -> String {
    store::sha256_hex(format!("{exp}|{}|{}", mode.as_str(), store::sha256_hex(code.as_bytes())).as_bytes())
}

fn push_record_path(ws: &Ws, exp: &str, mode: Mode) -> PathBuf {
    ws.jobs_dir().join(exp).join(mode.as_str()).join("push.json")
}

/// Push one experiment kernel, idempotently: the same experiment + mode + code is pushed once
/// (a pending push with that key is re-used); after an unclear push error the code on Kaggle is
/// checked before anything is pushed again. Records the pending row (with accel and timeout).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn push_exp_kernel(ws: &Ws, comp: &Comp, kg: &Kaggle, split: &Split, exp: &str, mode: Mode, solution: &str, idea_id: Option<&str>, accel: Accel, timeout_s: u64, opts: &kernel::RunOpts) -> Result<Pushed> {
    // Label isolation (isolate.rs): holdout experiment kernels attach only the harness data
    // kernel's output, never the competition. Until it is ready nothing is pushed (fail closed);
    // from a tick that is a capacity wait, elsewhere a wait of up to an hour.
    let data = if matches!(comp.scorer, crate::model::ScorerType::Holdout | crate::model::ScorerType::Adapter) {
        Some(if crate::daemon::in_tick() {
            match crate::isolate::ensure(ws, comp, kg, split).await? {
                crate::isolate::Data::Ready(k) => k,
                crate::isolate::Data::Building(why) => return Err(kjobs::KError::Capacity(format!("label isolation: {why}")).into()),
            }
        } else {
            crate::isolate::ensure_blocking(ws, comp, kg, split, Duration::from_secs(3600)).await?
        })
    } else {
        None
    };
    let mut opts = opts.clone();
    opts.isolated = data.is_some();
    let opts = &opts;
    let code = if comp.scorer == crate::model::ScorerType::Adapter {
        let src = crate::adapter::pinned(ws, comp)?;
        crate::adapter::assemble_job(comp, &src, "experiment", json!({"exp": exp, "mode": mode.as_str(), "kit_sha": kernel::kit_sha(), "time_budget_s": opts.budget_s, "seed": opts.seed(comp)}), Some(solution))?
    } else {
        kernel::assemble_experiment_with(comp, split, exp, mode, solution, opts)?
    };
    let key = push_key(exp, mode, &code);
    let rec_path = push_record_path(ws, exp, mode);
    if let Ok(p) = store::load_json::<Pushed>(&rec_path) {
        let still_pending = pending_latest(ws)?.iter().any(|r| r.exp == exp && r.mode == mode.as_str() && r.kernel_ref == p.kref && r.status == PendingStatus::Pending);
        if p.key == key && still_pending {
            println!("  {exp}: {} kernel already pushed with this code ({}); not pushing again", mode.as_str(), p.kref);
            return Ok(p);
        }
    }
    let inputs = load_meta(ws, exp).map(|m| m.public_inputs).unwrap_or_default();
    let mut spec = exp_job_spec(ws, comp, exp, mode, code.clone(), accel.clone(), &inputs)?;
    if let Some(k) = &data {
        isolate_spec(&mut spec, comp, k);
    }
    let build = ws.jobs_dir().join(exp).join(mode.as_str()).join("build");
    paths::ensure_dir(&build)?;
    let kref_guess = format!("{}/{}", kg.username(), spec.slug);
    // G31: a crash between a successful push and the pending row left a `pushing` marker. The
    // slug is deterministic: if Kaggle has our code under it, adopt that kernel instead of
    // pushing it twice.
    let marker = pushing_path(ws, exp, mode);
    let code_sha = store::sha256_hex(code.as_bytes());
    if let Ok(m) = store::load_json::<serde_json::Value>(&marker) {
        if m["key"].as_str() == Some(key.as_str()) {
            if let Ok(Some(sha)) = kg.pushed_code_sha(&kref_guess).await {
                if sha == code_sha {
                    println!("  {exp}: {} kernel {kref_guess} was pushed before a restart; adopting it", mode.as_str());
                    if let Ok(Some(s)) = kg.gov().try_acquire(accel.session_kind(), &comp.competition) {
                        kg.gov().hold(&kref_guess, s, Duration::from_secs(timeout_s + 3600));
                    }
                    return record_pushed(ws, exp, mode, kref_guess, None, idea_id, &accel, timeout_s, key, opts, &rec_path, &marker);
                }
            }
        }
    }
    store::save_json(&marker, &json!({"ts": now(), "kref": kref_guess, "key": key, "code_sha": code_sha}))?;
    println!("  {exp}: {} kernel {} pushing ({}) ...", mode.as_str(), spec.slug, accel.label());
    let (kref, version) = match kjobs::with_comp_key(&comp.competition, kg.push_timed_versioned(&spec, &build, Duration::from_secs(timeout_s))).await {
        Ok(x) => x,
        Err(e) if kjobs::is_transient_err(&e) && !kjobs::definitely_unprocessed(&format!("{e:#}")) => {
            // Unclear: the push may have reached Kaggle. Is our code there now?
            match kg.pushed_code_sha(&kref_guess).await {
                Ok(Some(sha)) if sha == store::sha256_hex(code.as_bytes()) => {
                    println!("  {exp}: push errored ({e:#}) but the kernel has our code: treating it as pushed");
                    let s = kg.gov().try_acquire(accel.session_kind(), &comp.competition)?;
                    if let Some(s) = s {
                        kg.gov().hold(&kref_guess, s, Duration::from_secs(timeout_s + 3600));
                    }
                    (kref_guess.clone(), None)
                }
                _ => return Err(e),
            }
        }
        // Nothing reached Kaggle (no free session, or a refusal before upload): no marker.
        Err(e) => {
            if kjobs::is_no_slot(&e) || kjobs::definitely_unprocessed(&format!("{e:#}")) {
                let _ = std::fs::remove_file(&marker);
            }
            return Err(e);
        }
    };
    record_pushed(ws, exp, mode, kref, version, idea_id, &accel, timeout_s, key, opts, &rec_path, &marker)
}

fn pushing_path(ws: &Ws, exp: &str, mode: Mode) -> PathBuf {
    ws.jobs_dir().join(exp).join(mode.as_str()).join("pushing.json")
}

/// The pending row and push record of a pushed kernel; the `pushing` marker goes last.
#[allow(clippy::too_many_arguments)]
fn record_pushed(ws: &Ws, exp: &str, mode: Mode, kref: String, version: Option<u32>, idea_id: Option<&str>, accel: &Accel, timeout_s: u64, key: String, opts: &kernel::RunOpts, rec_path: &Path, marker: &Path) -> Result<Pushed> {
    store::append_jsonl(
        &pending_path(ws),
        &PendingRec { ts: now(), exp: exp.into(), mode: mode.as_str().into(), kernel_ref: kref.clone(), idea_id: idea_id.map(String::from), status: PendingStatus::Pending, ok: None, score: None, note: None, accel: Some(accel.label()), timeout_s: Some(timeout_s) },
    )?;
    let p = Pushed { kref, version, accel: accel.label(), timeout_s, key, pushed_at: now(), reserved_h: 0.0, budget_s: opts.budget_s };
    store::save_json(rec_path, &p)?;
    let _ = std::fs::remove_file(marker);
    Ok(p)
}

/// Unknown-status sightings per kernel ref (a 404 right after a push is normal).
fn unknown_seen() -> &'static std::sync::Mutex<std::collections::HashMap<String, u32>> {
    static M: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, u32>>> = std::sync::OnceLock::new();
    M.get_or_init(Default::default)
}

/// Is a kernel that is not terminal over for good (audit #6)? Some(reason) when Kaggle has not
/// known it for 3 polls in a row, 20+ min after its push, or it is running 2 h past its timeout
/// counted from the push (Kaggle stops it at the timeout; the margin covers queueing). Its session is released; the caller ends the
/// lane's wait with a failure instead of polling forever.
pub(crate) fn kernel_gone(ws: &Ws, kref: &str, s: &KStatus, default_timeout_s: u64) -> Option<String> {
    if s.is_terminal() {
        unknown_seen().lock().unwrap_or_else(|e| e.into_inner()).remove(kref);
        return None;
    }
    let rec = pending_latest(ws).ok()?.into_iter().find(|p| p.kernel_ref == kref);
    let age = rec.as_ref().map(|r| (now() - r.ts).num_seconds().max(0) as u64).unwrap_or(0);
    let timeout = rec.as_ref().and_then(|r| r.timeout_s).unwrap_or(default_timeout_s);
    let why = match s {
        KStatus::Unknown(t) => {
            let mut m = unknown_seen().lock().unwrap_or_else(|e| e.into_inner());
            let n = m.entry(kref.to_string()).or_insert(0);
            *n += 1;
            if *n < 3 || age < 20 * 60 {
                return None;
            }
            m.remove(kref);
            format!("kernel {kref} is unknown to Kaggle {} min after its push: {}", age / 60, store::tail(t, 160))
        }
        // Still queued is not over: queue time doesn't count against the run's timeout.
        KStatus::Queued => {
            unknown_seen().lock().unwrap_or_else(|e| e.into_inner()).remove(kref);
            return None;
        }
        _ => {
            unknown_seen().lock().unwrap_or_else(|e| e.into_inner()).remove(kref);
            // Measured from the push, so a margin of 2 h covers the queue before it ran.
            if rec.is_none() || age <= timeout + 2 * 3600 {
                return None;
            }
            format!("kernel {kref} is still {s:?} {} min after its push (timeout {} min)", age / 60, timeout / 60)
        }
    };
    crate::sessions::governor().release(kref);
    Some(why)
}

/// Label isolation (isolate.rs): a kernel that had no holdout labels reports no holdout score;
/// the harness scores its predictions here, against the labels only it holds. A run that
/// reports a score itself (a kernel from before isolation) is left as it is.
/// Harness-side scoring attempts before a finished run counts as failed.
const SCORE_TRIES: u32 = 5;

pub(crate) fn score_locally(ws: &Ws, mode: Mode, out: &Path, result: Option<&mut kernel::HkResult>) -> Result<()> {
    let Some(r) = result else { return Ok(()) };
    if r.holdout_score.is_some() || !r.ok {
        return Ok(());
    }
    let comp = ops::load_comp(ws)?;
    let preds = out.join("hk_holdout_preds.csv");
    let labels = ws.split_dir().join("holdout_labels.csv");
    if !preds.exists() {
        bail!("the kernel wrote no hk_holdout_preds.csv to score");
    }
    let bytes = std::fs::read(&preds)?;
    if r.pred_hash.as_deref().map(|h| h != store::sha256_hex(&bytes)).unwrap_or(false) {
        bail!("holdout predictions do not match the hash the kernel reported");
    }
    if comp.scorer == ScorerType::Adapter {
        // The pinned adapter's metric, run by the harness (never next to worker code).
        let (s, units) = crate::adapter::score_preds(ws, &comp, &preds)?;
        if let Some(u) = units {
            store::save_json(&out.join("hk_unit_scores.json"), &u)?;
        }
        r.holdout_score = Some(s);
        return Ok(());
    }
    let s = rescore::score_holdout(&comp.metric, &comp.id_col, &comp.target_cols, &preds, &labels, mode == Mode::Smoke).context("scoring the holdout predictions")?;
    if !s.is_finite() {
        bail!("holdout score is not finite");
    }
    r.holdout_score = Some(s);
    Ok(())
}

/// Scored runs compared against a champion in the current split epoch (holdout reuse), plus
/// the extra selection steps the bank records (the stacker-vs-blend choice, wave-2 E1).
/// Reseeds (reseed.rs) are no comparison: they are never candidates.
fn epoch_comparisons(ws: &Ws) -> usize {
    let since = crate::cv::load_epoch(ws).ok().and_then(|e| e.started);
    let rows: Vec<crate::model::LedgerRow> = store::read_jsonl(&ws.ledger()).unwrap_or_default();
    comparisons_in(&rows, since, &crate::reseed::exps(ws)) + crate::bank::extra_comparisons(ws, since)
}

/// Pure part of `epoch_comparisons` (ledger rows only).
pub(crate) fn comparisons_in(rows: &[LedgerRow], since: Option<chrono::DateTime<chrono::Utc>>, reseeds: &std::collections::HashSet<String>) -> usize {
    rows.iter().filter(|r| r.status == ExpStatus::Scored && since.map(|t| r.ts >= t).unwrap_or(true) && !reseeds.contains(&r.exp)).count()
}

/// The files a full experiment kernel's output keeps: the holdout and test predictions, the
/// saved model's manifest, the optional `predict_proba()` files (wave-2 E1) and an adapter
/// run's raw test predictions (adapter blends combine them).
pub const FULL_OUTPUTS: &[&str] = &["hk_holdout_preds.csv", "submission.csv", "hk_model/manifest.json", "hk_holdout_proba.csv", "hk_test_proba.csv", "hk_test_preds.csv"];

/// `FULL_OUTPUTS` plus the adapter's own submission file (its optional `SUBMISSION_FILE`).
pub fn full_outputs(ws: &Ws) -> Vec<String> {
    let mut v: Vec<String> = FULL_OUTPUTS.iter().map(|s| s.to_string()).collect();
    let sub = crate::adapter::submission_file(ws);
    if !v.contains(&sub) {
        v.push(sub);
    }
    v
}

/// What a kernel poll found.
pub(crate) enum Poll {
    Running,
    Done(KernelRun),
}

/// Collect a pushed experiment kernel. `block` waits for it; otherwise a kernel still running
/// (or a transient CLI problem) is `Running`. Resolves the pending row once collected.
pub(crate) async fn poll_exp_kernel(ws: &Ws, kg: &Kaggle, exp: &str, mode: Mode, kref: &str, idea_id: Option<&str>, accel: &Accel, timeout_s: u64, block: bool) -> Result<Poll> {
    let slot = mode.as_str();
    let job_dir = ws.jobs_dir().join(exp).join(slot);
    let out = job_dir.join("out");
    paths::ensure_dir(&out)?;
    if !block {
        match kg.status(kref).await {
            Ok(s) if s.is_terminal() => {}
            Ok(s) => match kernel_gone(ws, kref, &s, timeout_s) {
                None => return Ok(Poll::Running),
                Some(why) => {
                    append_pending(ws, exp, mode, kref, idea_id, PendingStatus::Failed, Some(false), None, Some(why.clone()))?;
                    return Ok(Poll::Done(KernelRun { ok: false, result: None, error: why, log_tail: String::new(), log_text: String::new(), kernel_ref: kref.into(), out_dir: out, elapsed_s: 0.0 }));
                }
            },
            Err(e) if kjobs::is_transient_err(&e) => return Ok(Poll::Running),
            Err(_) => {}
        }
    }
    let full = full_outputs(ws);
    let allow: Vec<&str> = match mode {
        Mode::Full => full.iter().map(|s| s.as_str()).collect(),
        _ => vec!["hk_holdout_preds.csv"],
    };
    let o = match kg.collect(kref, &out, Duration::from_secs(timeout_s), &allow).await {
        Ok(o) => o,
        Err(e) if kjobs::is_transient_err(&e) => {
            if block {
                return Err(e);
            }
            return Ok(Poll::Running);
        }
        // A local reason (the free-disk floor / home cap): the kernel is fine and its outputs
        // wait on Kaggle. Keep the pending row; the next tick tries again.
        Err(e) if kjobs::is_disk_refusal(&e) => {
            if block {
                return Err(e);
            }
            println!("  {exp}: {slot} finished; waiting for disk space to collect it: {e:#}");
            return Ok(Poll::Running);
        }
        Err(e) => {
            // Kernel not found / not readable / timed out: nothing left to collect (and nothing
            // left running on Kaggle under this session).
            kg.gov().release(kref);
            append_pending(ws, exp, mode, kref, idea_id, PendingStatus::Failed, Some(false), None, Some(store::tail(&format!("{e:#}"), 300)))?;
            return Ok(Poll::Done(KernelRun { ok: false, result: None, error: format!("kernel could not be collected: {e:#}"), log_tail: String::new(), log_text: String::new(), kernel_ref: kref.into(), out_dir: out, elapsed_s: 0.0 }));
        }
    };
    record_job(ws, Some(exp), slot, &o.kernel_ref, &format!("{:?}", o.status), Some(o.elapsed_s), accel)?;
    std::fs::write(job_dir.join("log.txt"), store::tail(&o.log_text, 200_000))?;
    let mut result = kernel::parse_result(&o.log_text);
    let (mut ok, mut error) = match (&o.status, &result) {
        (KStatus::Complete, Some(r)) if r.ok => (true, String::new()),
        (_, Some(r)) if !r.ok => (false, r.error.clone().unwrap_or_else(|| "score cell reported failure".into())),
        (KStatus::Complete, None) => (false, "kernel completed but printed no HK_RESULT line".into()),
        (s, _) => (false, format!("kernel ended with status {s:?}")),
    };
    if ok {
        if let Err(e) = score_locally(ws, mode, &out, result.as_mut()) {
            // The kernel did its part; a failure here is the harness's (its interpreter, the
            // adapter metric). Retry on later ticks instead of blaming the worker, and keep the
            // metric's own output (it runs next to the labels) out of the worker's prompt.
            let tries_f = job_dir.join("score_errors");
            let tries = std::fs::read_to_string(&tries_f).ok().and_then(|t| t.trim().parse::<u32>().ok()).unwrap_or(0) + 1;
            let _ = std::fs::write(&tries_f, tries.to_string());
            ops::event(ws, "score_error", json!({"exp": exp, "mode": mode.as_str(), "try": tries, "error": store::tail(&format!("{e:#}"), 400)}))?;
            if tries < SCORE_TRIES {
                println!("  {exp}: {slot} finished but the harness could not score it yet (try {tries}/{SCORE_TRIES}): {e:#}");
                if tries == 1 {
                    ops::notify(&format!("hk {}: scoring {exp} failed on the harness side", ws.slug), &format!("The run itself finished. The harness retries scoring on the next ticks: {}", store::tail(&format!("{e:#}"), 300)));
                }
                return Ok(Poll::Running);
            }
            ok = false;
            error = format!("the harness could not score this run after {SCORE_TRIES} tries (a harness fault, not your code); the run is retried");
        }
    }
    let score = result.as_ref().and_then(|r| r.holdout_score);
    append_pending(ws, exp, mode, kref, idea_id, PendingStatus::Done, Some(ok), score, if ok { None } else { Some(store::tail(&error, 300)) })?;
    println!(
        "  {exp}: {slot} {} ({:.0}s){}",
        if ok { "ok" } else { "FAILED" },
        o.elapsed_s,
        score.map(|s| format!(" holdout {s:.5}")).unwrap_or_default()
    );
    Ok(Poll::Done(KernelRun { ok, result, error, log_tail: o.log_tail, log_text: o.log_text, kernel_ref: o.kernel_ref, out_dir: out, elapsed_s: o.elapsed_s }))
}

/// Failure text of a push the pre-push check refused (`famkey::harness_fault`: no attempt).
pub const PUSH_REFUSED: &str = "pre-push check";
/// Failure text of a run its worker reported blocked (nothing measured, no kernel run).
pub const WORKER_BLOCKED: &str = "worker blocked";

/// Pre-push check of a full run against what its experiment needs (every full push path calls
/// it): a public notebook's reproduction that needs a GPU never goes out on CPU unless its idea
/// allows CPU (`cpu_ok`), and a CPU reproduction gets the notebook time limit. Returns the
/// timeout to use, or the refusal (a failed row, never a run that can only measure a fallback).
pub fn push_check(ws: &Ws, comp: &Comp, meta: &ExpMeta, on_gpu: bool, cpu_ok: bool, timeout_s: u64) -> std::result::Result<u64, String> {
    if on_gpu || crate::fallback::notebook_of(meta).is_none() {
        return Ok(timeout_s);
    }
    if let Some(nb) = crate::nbinputs::needs_gpu(ws, meta).filter(|_| !cpu_ok) {
        return Err(format!("{PUSH_REFUSED}: {} reproduces the GPU notebook {nb} and would run on CPU, where it can only measure the notebook's fallback", meta.exp));
    }
    Ok(timeout_s.max(kernel::full_timeout_for(comp, Some(crate::fallback::NOTEBOOK_LIMIT_H))))
}

/// Push (or re-attach to) one kernel and wait for its outcome (CLI `hk step`, rerun, reconcile).
/// CPU, with the mode's default timeout.
#[allow(clippy::too_many_arguments)]
async fn run_kernel(ws: &Ws, comp: &Comp, kg: &Kaggle, split: Option<&Split>, exp: &str, mode: Mode, solution: &str, idea_id: Option<&str>, attach: Option<&str>) -> Result<KernelRun> {
    let mut timeout_s = if mode == Mode::Smoke { kernel::SMOKE_TIMEOUT_S } else { kernel::FULL_TIMEOUT_S };
    let kref = match attach {
        Some(k) => {
            println!("  {exp}: {} kernel re-attached ({k})", mode.as_str());
            k.to_string()
        }
        None => {
            let split = split.context("no split loaded")?;
            if mode == Mode::Full {
                timeout_s = push_check(ws, comp, &load_meta(ws, exp)?, false, false, timeout_s).map_err(|e| anyhow::anyhow!(e))?;
            }
            let opts = kernel::RunOpts::for_timeout(comp, mode, timeout_s);
            push_exp_kernel(ws, comp, kg, split, exp, mode, solution, idea_id, Accel::Cpu, timeout_s, &opts).await?.kref
        }
    };
    match poll_exp_kernel(ws, kg, exp, mode, &kref, idea_id, &Accel::Cpu, timeout_s, true).await? {
        Poll::Done(kr) => Ok(kr),
        Poll::Running => bail!("{exp}: kernel {kref} still running"),
    }
}

pub(crate) enum KernelsOutcome {
    Scored { kr: KernelRun, res: kernel::HkResult, holdout: f64 },
    Failed { mode: Mode, kr: KernelRun },
}

/// The post-worker kernel stage: smoke then full, optionally resuming at an already pushed
/// kernel (`resume`). Updates `meta.smoke_score`.
async fn run_kernels(ws: &Ws, comp: &Comp, kg: &Kaggle, split: Option<&Split>, meta: &mut ExpMeta, solution: &str, resume: Option<(Mode, &str)>) -> Result<KernelsOutcome> {
    let exp = meta.exp.clone();
    let modes: &[Mode] = match resume {
        Some((Mode::Full, _)) => &[Mode::Full],
        _ => &[Mode::Smoke, Mode::Full],
    };
    for &mode in modes {
        let attach = match resume {
            Some((m, k)) if m == mode => Some(k),
            _ => None,
        };
        let kr = run_kernel(ws, comp, kg, split, &exp, mode, solution, meta.idea_id.as_deref(), attach).await?;
        if !kr.ok {
            return Ok(KernelsOutcome::Failed { mode, kr });
        }
        if mode == Mode::Smoke {
            meta.smoke_score = kr.result.as_ref().and_then(|r| r.holdout_score);
            save_meta(ws, meta)?;
        } else {
            let res = kr.result.clone().context("ok implies result")?;
            let holdout = res.holdout_score.context("HK_RESULT without holdout_score")?;
            return Ok(KernelsOutcome::Scored { kr, res, holdout });
        }
    }
    bail!("kernel stage ended without a full run")
}

fn hk_reports(log: &str) -> Vec<serde_json::Value> {
    log.lines()
        .filter_map(|l| l.find("HK_REPORT ").map(|i| &l[i + 10..]))
        .filter_map(|j| serde_json::from_str(j).ok())
        .take(20)
        .collect()
}

fn base_row(meta: &ExpMeta, status: ExpStatus, failure: Option<String>) -> LedgerRow {
    LedgerRow {
        exp: meta.exp.clone(),
        ts: now(),
        idea: meta.idea.clone(),
        parent: meta.parent.clone(),
        status,
        holdout: None,
        pred_hash: None,
        runtime_s: None,
        kernel_ref: None,
        failure,
        notes: meta.notes.clone(),
        usage: meta.usage.clone(),
        debug_rounds: meta.debug_rounds,
        spot_check: None,
        banked: false,
        champion: false,
        kit_sha: Some(kernel::kit_sha()),
        family: None,
        public_inputs: crate::nbinputs::labels(&meta.public_inputs),
    }
}

fn failed_row(meta: &ExpMeta, mode: Mode, kr: KernelRun) -> LedgerRow {
    let status = if mode == Mode::Smoke { ExpStatus::SmokeFailed } else { ExpStatus::RunFailed };
    let mut r = base_row(meta, status, Some(store::tail(&kr.error, 800)));
    r.kernel_ref = Some(kr.kernel_ref);
    r
}

/// What `commit_row` did. The main thread hooks git commits / Slack on this.
#[derive(Clone, Debug)]
pub struct Committed {
    pub row: LedgerRow,
    pub idea_id: Option<String>,
    /// False when a row for this exp already existed (nothing was written).
    pub appended: bool,
}

/// The single place a ledger row is appended. Never writes a second row for the same exp.
/// Banks predictions, enforces the workspace cap and fires the `LedgerRow` / `NewChampion` hooks.
pub fn commit_row(ws: &Ws, row: LedgerRow, idea_id: Option<&str>) -> Result<Committed> {
    // Stopped by the user (expstop.rs): never a row, whatever was mid-step when it stopped.
    if crate::expstop::stopped(ws, &row.exp).is_some() {
        ops::event(ws, "ledger_skipped_stopped", json!({"exp": row.exp}))?;
        return Ok(Committed { row, idea_id: idea_id.map(String::from), appended: false });
    }
    if ledger_has(ws, &row.exp)? {
        ops::event(ws, "ledger_duplicate_skipped", json!({"exp": row.exp}))?;
        return Ok(Committed { row, idea_id: idea_id.map(String::from), appended: false });
    }
    store::append_jsonl(&ws.ledger(), &row)?;
    // The split hash / epoch the row ran under (acceptance, bank and blends stay in one epoch).
    if let Err(e) = crate::cv::record_exp(ws, &row.exp) {
        println!("  split epoch record: {e:#}");
    }
    ops::event(ws, "step_done", json!({"exp": row.exp, "idea_id": idea_id, "status": row.status, "holdout": row.holdout, "champion": row.champion}))?;
    ops::fire(ws, &ops::Happening::LedgerRow { exp: row.exp.clone(), idea_id: idea_id.map(String::from), status: row.status, holdout: row.holdout, champion: row.champion });
    if row.champion {
        let prev = context::load_state(ws)?.prev_champion.map(|c| c.exp);
        ops::fire(ws, &ops::Happening::NewChampion { exp: row.exp.clone(), holdout: row.holdout.unwrap_or(f64::NAN), previous: prev });
    }
    if row.banked {
        // exact_objective rows are banked per task (objective.rs) before the row is committed.
        if let Some(comp) = ops::load_comp(ws).ok().filter(|c| !crate::objective::is_objective(c)) {
            if let Err(e) = crate::bank::record(ws, &row) {
                println!("  bank: {e:#}");
            }
            if let Err(e) = crate::bank::enforce_cap(ws, &comp) {
                println!("  workspace cap: {e:#}");
            }
        }
    }
    if let Err(e) = crate::fallback::correct(ws, &row.exp, idea_id) {
        println!("  fallback correction: {e:#}");
    }
    Ok(Committed { row, idea_id: idea_id.map(String::from), appended: true })
}

// ---------- the step ----------

/// One experiment, end to end (CLI entry point: no idea id).
pub async fn step(ws: &Ws, idea: &str, parent: Option<&str>) -> Result<LedgerRow> {
    Ok(step_idea(ws, idea, parent, None).await?.row)
}

/// One experiment for a queued idea. The idea is marked Running with its exp id, so a restarted
/// harness can find it.
pub async fn step_idea(ws: &Ws, idea: &str, parent: Option<&str>, idea_id: Option<&str>) -> Result<Committed> {
    step_idea_task(ws, idea, parent, idea_id, None).await
}

/// Checks before an experiment starts from `parent`.
pub(crate) fn check_parent(ws: &Ws, comp: &Comp, parent: Option<&str>) -> Result<()> {
    if let Some(p) = parent {
        if !ws.exp_dir(p).join("solution.py").exists() {
            bail!("parent {p} has no solution.py");
        }
        if provenance::ideas_only(comp) && crate::twins::is_twin(ws, p) {
            bail!("parent {p} is a public twin and can't be a parent");
        }
    }
    Ok(())
}

/// A new experiment: id, work dir, meta.json, the idea marked Running.
pub(crate) fn new_exp(ws: &Ws, idea: &str, parent: Option<&str>, idea_id: Option<&str>) -> Result<ExpMeta> {
    let exp = next_exp_id(ws)?;
    paths::ensure_dir(&ws.exp_dir(&exp))?;
    let mut meta = ExpMeta { exp: exp.clone(), idea: idea.into(), idea_id: idea_id.map(String::from), parent: parent.map(String::from), started: Some(now()), ..Default::default() };
    // Public notebook inputs (nbinputs.rs): the idea's approved ones, plus those of the code it
    // starts from (a parent, or a rerun source), so that code still finds its inputs.
    if let Ok(comp) = ops::load_comp(ws) {
        let draft = match idea_id {
            Some(id) => crate::ideas::get(ws, id)?.map(|i| i.draft),
            None => None,
        };
        let mut from: Vec<String> = parent.map(String::from).into_iter().collect();
        if let Some(d) = &draft {
            let (inputs, note) = crate::nbinputs::for_idea(ws, d);
            meta.public_inputs = inputs;
            meta.public_inputs_note = note;
            from.extend(d.refs.iter().filter_map(|r| r.strip_prefix("rerun:")).map(String::from));
        }
        // External data the idea names (xdata.rs), when fetched and allowed.
        if let Some(d) = &draft {
            let (x, note) = crate::xdata::for_idea(ws, d);
            crate::nbinputs::merge(&mut meta.public_inputs, x);
            if let Some(n) = note {
                meta.public_inputs_note = Some(match meta.public_inputs_note.take() {
                    Some(p) => format!("{p}; {n}"),
                    None => n,
                });
            }
        }
        if let Some(d) = &draft {
            crate::nbinputs::merge(&mut meta.public_inputs, crate::prior_work::for_idea(ws, d));
        }
        let from: Vec<&str> = from.iter().map(String::as_str).collect();
        crate::nbinputs::merge(&mut meta.public_inputs, crate::nbinputs::of_exps(ws, &comp, &from));
    }
    save_meta(ws, &meta)?;
    if let Some(id) = idea_id {
        crate::ideas::set_status(ws, id, IdeaStatus::Running, Some(&exp), None)?;
    }
    ops::event(ws, "step_start", json!({"exp": exp, "idea": idea, "idea_id": idea_id, "parent": parent}))?;
    println!("{exp}: {idea}");
    Ok(meta)
}

/// `task` overrides an exact-objective idea's target task (ignored for other scorers).
/// The blocking CLI path: worker, smoke, full, finish (the daemon runs experiments in lanes).
pub async fn step_idea_task(ws: &Ws, idea: &str, parent: Option<&str>, idea_id: Option<&str>, task: Option<&str>) -> Result<Committed> {
    let comp = ops::load_comp(ws)?;
    if !comp.approved {
        bail!("the mission gate is not approved yet");
    }
    if crate::objective::is_objective(&comp) {
        let refs = match idea_id {
            Some(id) => crate::ideas::get(ws, id)?.map(|i| i.draft.refs).unwrap_or_default(),
            None => vec![],
        };
        let t = crate::objstep::target_task(&comp, idea, &refs, task)?;
        return crate::objstep::step_blocking(ws, &comp, idea, parent, idea_id, &t).await;
    }
    let split = load_split(ws)?;
    check_parent(ws, &comp, parent)?;
    let kg = Kaggle::new()?;
    let mut meta = new_exp(ws, idea, parent, idea_id)?;
    let _lock = lock_exp(ws, &meta.exp)?;
    let mut wc = WorkerCtx::new(ws, &comp, &meta)?;
    let row = loop {
        let end = worker_phase(ws, &comp, &mut meta, &mut wc).await;
        save_rate(ws, &mut wc)?;
        let solution = match end? {
            WorkerEnd::Failed(row) => break row,
            WorkerEnd::Submitted(s) => s,
            WorkerEnd::Interrupted(why) => {
                if let Some(id) = idea_id {
                    crate::ideas::set_status(ws, id, IdeaStatus::Queued, None, Some(&format!("requeued: {} {why}", meta.exp)))?;
                }
                ops::event(ws, "exp_interrupted", json!({"exp": meta.exp, "why": why}))?;
                bail!("{}: {why}; nothing was recorded in the ledger", meta.exp);
            }
        };
        match run_kernels(ws, &comp, &kg, Some(&split), &mut meta, &solution, None).await? {
            KernelsOutcome::Failed { mode, kr } => {
                if wc.debug_after_kernel(&meta.exp, mode, &kr) {
                    continue;
                }
                break failed_row(&meta, mode, kr);
            }
            KernelsOutcome::Scored { kr, res, holdout } => break finish(ws, &comp, &meta, kr, res, holdout)?,
        }
    };
    commit_row(ws, row, idea_id)
}

/// The experimenter's state across worker rounds and kernel debug rounds (saved in lane.json,
/// so a kernel failure can resume the same session after the worker phase ended).
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct WorkerCtx {
    pub round: u32,
    #[serde(default)]
    pub session: Option<String>,
    #[serde(default)]
    pub history: Vec<String>,
    #[serde(default)]
    pub kernel_errors: Vec<(String, String)>,
    #[serde(default)]
    pub loops: u32,
    #[serde(default)]
    pub escalated: bool,
    #[serde(default)]
    pub provenance_refusals: u32,
    /// (ended, context tokens, transcript) of the last worker call.
    #[serde(default)]
    pub last: Option<(chrono::DateTime<chrono::Utc>, u64, PathBuf)>,
    pub prompt: String,
    /// A rate-limit report the caller saves into state.json (workers never write state).
    #[serde(default)]
    pub rate: Option<RateLimit>,
}

impl WorkerCtx {
    /// The first brief of a new experiment (the parent's code is copied in first).
    pub fn new(ws: &Ws, comp: &Comp, meta: &ExpMeta) -> Result<WorkerCtx> {
        if let Some(p) = meta.parent.clone() {
            context::prepare_parent_copy(ws, &meta.exp, &p)?;
        }
        let restart = meta.idea_id.as_deref().and_then(|id| crate::ideas::get(ws, id).ok().flatten()).map(|i| crate::lanes::is_restart(&i.draft)).unwrap_or(false);
        // A no-parent restart (wave2-C N1): no parent slice, code map or component library.
        let mut prompt = if restart { context::restart_brief(ws, comp, &meta.exp, &meta.idea)? } else { context::experimenter_brief(ws, comp, &meta.exp, &meta.idea, meta.parent.as_deref())? };
        if let Some(i) = meta.idea_id.as_deref().and_then(|id| crate::ideas::get(ws, id).ok().flatten()) {
            if let Some(line) = crate::lanes::gpu_brief_line(comp, &crate::gpu::need_of(&i.draft)) {
                prompt.push_str(&format!("\n\n{line}"));
            }
        }
        // Time/group CV (docs/mechanics.md §3): rows aren't independent.
        let cv = crate::cv::spec_of(comp);
        if cv.scheme.structured() {
            prompt.push_str(&format!(
                "\n\nCV: the split is `{}`{}{}. For internal CV use `hk.cv_splits(train)` (train/validation index pairs: expanding time windows with a purge, or group-disjoint folds); KFold, ShuffleSplit or a shuffled train_test_split are refused by the lint.",
                cv.scheme.as_str(),
                cv.time_col.as_deref().map(|c| format!(" by time on `{c}`")).unwrap_or_default(),
                cv.group_col.as_deref().map(|c| format!(", groups `{c}`")).unwrap_or_default()
            ));
        }
        if let Some(code) = comp.code.as_ref().filter(|_| comp.scorer == ScorerType::Adapter) {
            prompt.push_str(&format!("\n\nCODE COMPETITION: no model is saved. The submission notebook retrains your solution from scratch on Kaggle's rerun (internet off, {:.0} h limit): `fit(train, test_inputs)` then `predict` on the hidden test, through the adapter. Everything (data preparation, fit, predict) must finish well inside that limit; `fit()`'s unlabeled argument is the test inputs there.", code.limit_s() / 3600.0));
        } else if comp.code.is_some() {
            prompt.push_str("\n\nCODE COMPETITION: `fit()` sees only the holdout's unlabeled features (the hidden test isn't there at fit time): anything that uses test rows belongs in `predict()`. The full run saves your model for the submission package: define `save(model, dir)` and `load(dir)` if joblib can't pickle it.");
        }
        // Model routing (docs/token-efficiency.md): a fresh pipeline (no parent = a new family's
        // first draft) uses Opus medium; otherwise the role default.
        let escalated = meta.parent.is_none() && context::load_state(ws)?.champion.is_some();
        Ok(WorkerCtx { prompt, escalated, ..Default::default() })
    }

    /// After a failed kernel: resume the same session with the log tail (bounded). False when
    /// the experiment ends here.
    pub fn debug_after_kernel(&mut self, exp: &str, mode: Mode, kr: &KernelRun) -> bool {
        if self.round < MAX_DEBUG_ROUNDS && self.session.is_some() {
            self.round += 1;
            let stage = mode_str(mode);
            self.kernel_errors.push((stage.to_string(), store::tail(&kr.error, 1500)));
            self.history.push(format!("{stage} kernel failed"));
            self.prompt = context::debug_message(exp, stage, &kr.error, &kr.log_tail);
            return true;
        }
        false
    }
}

/// Does this run's smoke score beat (or tie) the champion's smoke score? T6a: a champion
/// candidate keeps the strong model. A run with a smoke score but no champion smoke to compare
/// with counts as a candidate.
fn smoke_beats_champion(ws: &Ws, comp: &Comp, meta: &ExpMeta) -> bool {
    let Some(mine) = meta.smoke_score else { return false };
    let Some(ch) = context::load_state(ws).ok().and_then(|s| s.champion) else { return true };
    match load_meta(ws, &ch.exp).ok().and_then(|m| m.smoke_score) {
        Some(theirs) => !comp.direction.better(theirs, mine),
        None => true,
    }
}

/// Save a worker's rate-limit report into state.json (feeds usage pacing).
pub(crate) fn save_rate(ws: &Ws, wc: &mut WorkerCtx) -> Result<()> {
    if let Some(rl) = wc.rate.take() {
        context::update_state(ws, |st| st.last_rate = Some(rl))?;
    }
    Ok(())
}

/// What an eviction by the adaptive controller ends a worker phase with: an interruption
/// (the idea is requeued), never a failure. Pure.
pub(crate) fn preempt_end(why: &str) -> WorkerEnd {
    WorkerEnd::Interrupted(format!("paused: {why}; requeued from a checkpoint"))
}

pub(crate) enum WorkerEnd {
    /// A lint- and provenance-clean submit: the solution source to ship (with the hklib preamble).
    Submitted(String),
    Failed(LedgerRow),
    /// The Claude usage limit (or an overage stop) ended the worker (G23): no ledger row, the
    /// idea goes back to the queue, the governor waits for the reset.
    Interrupted(String),
}

/// The worker phase: run (or resume) the experimenter until a clean submit, with bounded debug
/// rounds, checkpoint restarts, loop detection and the provenance gate. Holds a claude slot only
/// while a worker runs. Never writes state.json (see `WorkerCtx::rate`).
pub(crate) async fn worker_phase(ws: &Ws, comp: &Comp, meta: &mut ExpMeta, wc: &mut WorkerCtx) -> Result<WorkerEnd> {
    let exp = meta.exp.clone();
    let rt = paths::runtime_dir();
    paths::ensure_dir(&rt)?;
    let socket = rt.join(format!("{}-{exp}.sock", ws.slug));
    let ctx = Arc::new(ServerCtx::new(ws.clone(), comp.clone(), "experimenter", &exp));
    let server_handle = server::serve(socket.clone(), ctx.clone()).await?;
    let r = worker_loop(ws, comp, meta, wc, &socket, &ctx).await;
    server_handle.abort();
    let _ = std::fs::remove_file(&socket);
    r
}

async fn worker_loop(ws: &Ws, comp: &Comp, meta: &mut ExpMeta, wc: &mut WorkerCtx, socket: &Path, ctx: &Arc<ServerCtx>) -> Result<WorkerEnd> {
    let exp = meta.exp.clone();
    loop {
        meta.debug_rounds = wc.round;
        // Resume only while the prompt cache is warm and the context small; otherwise restart
        // fresh from a harness-written checkpoint (no LLM summary).
        if let (Some(_), Some((ended, ctx_tokens, transcript))) = (&wc.session, &wc.last) {
            let age = (chrono::Utc::now() - *ended).to_std().unwrap_or_default();
            if wc.round > 0 && !crate::checkpoint::should_resume(age, *ctx_tokens) {
                let info = crate::checkpoint::OutcomeInfo {
                    reason: format!("restart instead of resume (last call {} min ago, context {ctx_tokens} tokens)", age.as_secs() / 60),
                    transcript: Some(transcript.clone()),
                    history: wc.history.clone(),
                    kernel_errors: wc.kernel_errors.clone(),
                    budgets_left: server::budgets_left(ctx),
                    context_tokens: *ctx_tokens,
                };
                let cp = crate::checkpoint::write(ws, &exp, wc.round, &info)?;
                wc.prompt = format!("{}\n\n{}", crate::checkpoint::brief(&crate::checkpoint::load(&cp)?), wc.prompt);
                wc.session = None;
            }
        }
        // 1. Worker (new session, or resume of the same session to debug).
        let mut spec = worker_spec(ws, comp, &exp, wc.prompt.clone(), socket, wc.round)?;
        spec.resume = wc.session.clone();
        if wc.escalated {
            // The configured escalation, never below the experimenter's own level, never fast.
            let base = crate::model::RoleCfg { model: spec.model.clone(), effort: spec.effort.clone(), max_turns: spec.max_turns };
            let e = crate::roles::escalate(&base, comp);
            spec.model = e.model;
            spec.effort = e.effort;
        } else if wc.round > 0 {
            // T6a (off unless `hk tiers enable`): a debug round in a fresh session is the
            // debug_fix tier; a resumed session keeps its model, and a run whose smoke beats
            // the champion's smoke keeps the strong one.
            let cx = crate::roles::TierCtx { resumed: spec.resume.is_some(), champion_candidate: smoke_beats_champion(ws, comp, meta), flagged: false };
            let t = crate::roles::resolve_tier("experimenter", "debug_fix", Some(comp), &cx).cfg;
            spec.model = t.model;
            spec.effort = t.effort;
        }
        println!("  {exp}: experimenter round {} ({} / {})", wc.round, spec.model, spec.effort);
        let wo = {
            // Hold a global claude slot only while the worker runs, never across Kaggle kernels.
            let _slot = crate::daemon::acquire_slot(&ws.slug, "experimenter").await?;
            engine::run_worker(&spec).await?
        };
        meta.usage.add(&wo.usage);
        save_meta(ws, meta)?;
        if let Some(rl) = &wo.rate_limit {
            ops::event(ws, "rate_limit", serde_json::to_value(rl)?)?;
            wc.rate = Some(rl.clone());
        }
        // Stopped by the user (exp.stop): no row, no debug round; the idea is requeued.
        if crate::expstop::stopped(ws, &exp).is_some() {
            return Ok(WorkerEnd::Interrupted(format!("was {}", crate::expstop::NOTE)));
        }
        // Stopped by the user (worker.stop): no debug round, the experiment ends here.
        if let Some(req) = crate::stages::stop_requested(ws, &exp) {
            ops::event(ws, "worker_stopped", json!({"exp": exp, "requeue": req.requeue, "via": req.via}))?;
            return Ok(WorkerEnd::Failed(base_row(meta, ExpStatus::WorkerFailed, Some(crate::stages::stopped_failure(&req)))));
        }
        // The service is stopping (stop, drain, upgrade): the worker was killed with it. Not the
        // idea's failure and no debug round: requeue.
        if crate::daemon::stopping() && wo.subtype != "success" {
            return Ok(WorkerEnd::Interrupted("was interrupted: the service stopped".into()));
        }
        // G23: the usage limit hit mid-worker. Not a failure and no debug round: requeue.
        if wo.usage_limited {
            ops::event(ws, "worker_usage_limited", json!({"exp": exp, "overage": wo.overage, "subtype": wo.subtype}))?;
            return Ok(WorkerEnd::Interrupted(format!("stopped by the Claude usage limit ({})", wo.subtype)));
        }
        // Evicted by the adaptive controller: a harness-side checkpoint (mined from the
        // transcript, the worker need not be alive), then requeue. Not a failure, no debug
        // round, `wc.loops` untouched; the next run resumes or restarts from the checkpoint.
        if let Some(why) = &wo.preempted {
            let info = crate::checkpoint::OutcomeInfo {
                reason: format!("preempted: {why}"),
                transcript: Some(wo.transcript.clone()),
                history: wc.history.clone(),
                kernel_errors: wc.kernel_errors.clone(),
                budgets_left: server::budgets_left(ctx),
                context_tokens: wo.last_context_tokens,
            };
            let cp = crate::checkpoint::write(ws, &exp, wc.round, &info)?;
            ops::event(ws, "worker_preempted", json!({"exp": exp, "reason": why, "checkpoint": cp.file_name().map(|f| f.to_string_lossy().to_string())}))?;
            return Ok(preempt_end(why));
        }
        if let Some(v) = &wo.init_violation {
            ops::event(ws, "init_violation", json!({"exp": exp, "violation": v}))?;
            return Ok(WorkerEnd::Failed(base_row(meta, ExpStatus::WorkerFailed, Some(format!("fail-closed init check: {v}")))));
        }
        if !wo.session_id.is_empty() {
            wc.session = Some(wo.session_id.clone());
        }
        wc.last = Some((wo.ended_at.unwrap_or_else(chrono::Utc::now), wo.last_context_tokens, wo.transcript.clone()));
        // Loop detected by the PreToolUse hook, or the context ceiling: restart from a checkpoint
        // (escalating to Opus once); the MAX_LOOPS-th loop ends the experiment.
        let looped = ctx.loop_detected.lock().unwrap_or_else(|e| e.into_inner()).take();
        if looped.is_some() || wo.subtype == "context_ceiling" {
            let reason = match &looped {
                Some(sig) => format!("debug-failed: {sig}"),
                None => "context ceiling".to_string(),
            };
            ops::event(ws, "worker_restart", json!({"exp": exp, "reason": reason, "context_tokens": wo.last_context_tokens}))?;
            if looped.is_some() {
                wc.loops += 1;
                if wc.loops >= MAX_LOOPS {
                    return Ok(WorkerEnd::Failed(base_row(meta, ExpStatus::WorkerFailed, Some(reason))));
                }
            }
            if wc.round < MAX_DEBUG_ROUNDS && ctx.submitted.lock().unwrap().is_none() {
                wc.round += 1;
                wc.escalated = wc.escalated || looped.is_some();
                wc.history.push(reason.clone());
                let info = crate::checkpoint::OutcomeInfo {
                    reason: reason.clone(),
                    transcript: Some(wo.transcript.clone()),
                    history: wc.history.clone(),
                    kernel_errors: wc.kernel_errors.clone(),
                    budgets_left: server::budgets_left(ctx),
                    context_tokens: wo.last_context_tokens,
                };
                let cp = crate::checkpoint::write(ws, &exp, wc.round, &info)?;
                wc.prompt = crate::checkpoint::brief(&crate::checkpoint::load(&cp)?);
                wc.session = None;
                wc.last = None;
                continue;
            }
        }
        let notes = ctx.submitted.lock().unwrap().take();
        let Some(notes) = notes else {
            if wc.round < MAX_DEBUG_ROUNDS && wc.session.is_some() && wo.subtype != "timeout" {
                wc.round += 1;
                wc.prompt = format!(
                    "You stopped without an accepted `experiment_submit` for `{exp}`. Last result: {}\n\
                     Finish `{exp}/solution.py`, check it locally, and call `experiment_submit`.",
                    store::tail(&wo.result_text, 1500)
                );
                continue;
            }
            return Ok(WorkerEnd::Failed(base_row(
                meta,
                ExpStatus::WorkerFailed,
                Some(format!("worker ended ({}) without an accepted submit: {}", wo.subtype, store::tail(&wo.result_text, 500))),
            )));
        };
        // A worker's measured refutation or block (any competition): no smoke or full run.
        let oc = ctx.outcome.lock().unwrap().take();
        let kind = oc.as_ref().and_then(|v| v["outcome"].as_str().map(String::from)).unwrap_or_else(|| "candidate".into());
        if kind != "candidate" {
            let oc = oc.unwrap_or_default();
            let evidence = oc["evidence"].as_str().unwrap_or("").to_string();
            let claim = oc["claim"].as_str().unwrap_or("").to_string();
            let head = |t: &str, n: usize| t.chars().take(n).collect::<String>();
            meta.notes = format!("{notes}\n{kind}: {}", head(if claim.is_empty() { &evidence } else { &claim }, 600));
            let failure = if kind == "refuted" {
                let t = crate::ideas::add_tombstone(ws, &claim, &format!("measured in {exp}"), vec![exp.clone(), store::tail(&evidence, 600)], "worker")?;
                ops::event(ws, "worker_refuted", json!({"exp": exp, "tombstone": t.id, "claim": claim}))?;
                format!("refuted: {}", head(&format!("{claim} | {evidence}"), 500))
            } else {
                ops::event(ws, "worker_blocked", json!({"exp": exp, "evidence": store::tail(&evidence, 600)}))?;
                format!("{WORKER_BLOCKED}: {}", head(if evidence.is_empty() { &meta.notes } else { &evidence }, 500))
            };
            return Ok(WorkerEnd::Failed(base_row(meta, ExpStatus::WorkerFailed, Some(failure))));
        }
        meta.notes = notes;

        // 2. Harness-side lint (the server already linted; re-check the file as it is now),
        //    then provenance (public-code policy).
        let sol_path = ws.exp_dir(&exp).join("solution.py");
        crate::stages::record(ws, &exp, "lint", "started", "", "holdout");
        let lr = lint::lint_solution(&sol_path);
        let mut problems = if lr.ok { vec![] } else { lr.problems.clone() };
        // Imported component-library modules must be unchanged (sha-pinned).
        problems.extend(crate::hklib::verify_used(ws, &sol_path));
        // A no-parent restart ships no champion components (wave2-C N1).
        problems.extend(restart_lib_problem(ws, meta, &sol_path));
        meta.provenance_note = None;
        if problems.is_empty() {
            // Every shipped file against the public corpus (docs/m1-s3.md "Code provenance").
            match provenance::check_detail(ws, &sol_path) {
                Ok(Some(r)) if provenance::ideas_only(comp) => {
                    wc.provenance_refusals += 1;
                    ops::event(ws, "provenance_refused", json!({"exp": exp, "notebook": r.notebook, "triggers": format!("{:?}", r.triggers),
                        "shared": r.shared, "sol_rare": r.sol_rare, "nb_rare": r.nb_rare, "shared_consts": r.shared_consts, "n": wc.provenance_refusals}))?;
                    if let Some(failure) = provenance::refusal_outcome(wc.provenance_refusals, &r.message) {
                        // Dropped; the daemon marks its idea public_derived.
                        return Ok(WorkerEnd::Failed(base_row(meta, ExpStatus::LintFailed, Some(failure))));
                    }
                    problems.push(format!("provenance: {}", r.message));
                }
                Ok(Some(r)) => meta.provenance_note = Some(format!("attribution: overlaps public notebook {} (EnsembleAllowed)", r.notebook)),
                Ok(None) => {}
                Err(e) => meta.provenance_note = Some(format!("provenance check unavailable: {e:#}")),
            }
        }
        crate::stages::record(ws, &exp, "lint", if problems.is_empty() { "done" } else { "failed" }, &problems.join("; "), "holdout");
        if !problems.is_empty() {
            if wc.round < MAX_DEBUG_ROUNDS && wc.session.is_some() {
                wc.round += 1;
                wc.history.push(format!("lint rejected: {}", problems.join("; ")));
                wc.prompt = format!("Lint failed after submit:\n- {}\nFix and resubmit.", problems.join("\n- "));
                continue;
            }
            return Ok(WorkerEnd::Failed(base_row(meta, ExpStatus::LintFailed, Some(problems.join("; ")))));
        }
        let solution = std::fs::read_to_string(&sol_path)?;
        // Ship the component-library modules it imports (kernels only receive the solution source).
        let solution = format!("{}{solution}", crate::hklib::kernel_preamble(ws, &solution)?);
        save_meta(ws, meta)?;
        return Ok(WorkerEnd::Submitted(solution));
    }
}

/// A restart experiment (its idea carries the `restart` ref) may not import `hklib` modules:
/// they are frozen components of earlier, champion-lineage runs. None otherwise.
fn restart_lib_problem(ws: &Ws, meta: &ExpMeta, sol: &Path) -> Option<String> {
    let idea = meta.idea_id.as_deref().and_then(|id| crate::ideas::get(ws, id).ok().flatten())?;
    if !crate::lanes::is_restart(&idea.draft) {
        return None;
    }
    let used = crate::hklib::used_by(&std::fs::read_to_string(sol).ok()?);
    (!used.is_empty()).then(|| format!("a restart is built from scratch: remove the hklib imports ({}); write the pipeline yourself", used.join(", ")))
}

/// What the apply queue knows when it applies a scored run (docs/mechanics.md §4).
#[derive(Clone, Debug, Default)]
pub struct ApplyCtx {
    /// The audit ran before acceptance: Some(false) = failed (never promoted, never banked),
    /// Some(true) = passed, None = not audited here (CLI path: the daemon audits afterwards).
    pub audit_ok: Option<bool>,
    pub audit_note: Option<String>,
    pub champion_at_dispatch: Option<String>,
    /// Runs in flight in the champion's family (the tightening threshold counts them too).
    pub in_flight_same_family: u32,
    /// Kernel facts for the card: accelerator, GPU hours reserved, wall-clock.
    pub accel: Option<String>,
    pub gpu_reserved_h: Option<f64>,
    /// The full run's timeout, and the declared source of a rerun or reseed (fallback.rs).
    pub timeout_s: Option<u64>,
    pub source: Option<String>,
}

pub(crate) fn finish(ws: &Ws, comp: &Comp, meta: &ExpMeta, kr: KernelRun, res: kernel::HkResult, holdout: f64) -> Result<LedgerRow> {
    finish_with(ws, comp, meta, kr, res, holdout, &ApplyCtx::default())
}

/// Holdout blocks for the block bootstrap (`split/holdout_blocks.csv`: id → group or time unit).
pub fn holdout_blocks(ws: &Ws) -> Option<std::collections::HashMap<String, String>> {
    let p = ws.split_dir().join("holdout_blocks.csv");
    let (h, rows) = crate::rescore::read_csv(&p).ok()?;
    let b = h.iter().position(|c| c == "block")?;
    let mut m = std::collections::HashMap::new();
    for r in rows {
        if let (Some(id), Some(bl)) = (r.first(), r.get(b)) {
            m.insert(crate::rescore::id_key(id), bl.clone());
        }
    }
    (!m.is_empty()).then_some(m)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn finish_with(ws: &Ws, comp: &Comp, meta: &ExpMeta, kr: KernelRun, res: kernel::HkResult, holdout: f64, ac: &ApplyCtx) -> Result<LedgerRow> {
    let exp = meta.exp.as_str();
    // A snapshot: the slow work below (re-score, bootstrap, analysis) runs without the state
    // lock; the changes are applied by one `update_state` at the end.
    let st = context::load_state(ws)?;
    let champ = st.champion.clone();
    let gain = champ.as_ref().map(|c| comp.direction.gain(holdout, c.holdout));

    // Spot check: always for champion candidates (S1 also checks every scored run: it is cheap).
    let preds = kr.out_dir.join("hk_holdout_preds.csv");
    let labels = ws.split_dir().join("holdout_labels.csv");
    let (spot_ok, spot_note) = match (preds.exists(), labels.exists()) {
        // Adapter scorers: the kernel reports no score; the harness itself ran the pinned
        // metric on these predictions (`score_locally`). What is left to check is that the
        // file scored is the file the kernel wrote.
        (true, _) if comp.scorer == ScorerType::Adapter => {
            match res.pred_hash.as_deref() {
                Some(h) => {
                    let hash_ok = h == store::sha256_hex(&std::fs::read(&preds)?).as_str();
                    (Some(hash_ok), format!("scored by the harness with the pinned adapter metric; prediction hash {}", if hash_ok { "ok" } else { "MISMATCH" }))
                }
                None => (None, "scored by the harness with the pinned adapter metric; the kernel reported no prediction hash".into()),
            }
        }
        (true, true) => {
            let bytes = std::fs::read(&preds)?;
            let hash_ok = res.pred_hash.as_deref() == Some(store::sha256_hex(&bytes).as_str());
            match rescore::rescore(&comp.metric, &comp.id_col, &comp.target_cols, &preds, &labels) {
                Ok(local) => {
                    let tol = 1e-6_f64.max(holdout.abs() * 1e-6);
                    let ok = hash_ok && (local - holdout).abs() <= tol;
                    (Some(ok), format!("local {local:.6} vs kernel {holdout:.6}, hash {}", if hash_ok { "ok" } else { "MISMATCH" }))
                }
                Err(e) => (None, format!("re-score unavailable: {e}")),
            }
        }
        _ => (None, "holdout preds or labels missing".into()),
    };
    if spot_ok == Some(false) {
        ops::event(ws, "spot_check_failed", json!({"exp": exp, "detail": spot_note}))?;
    }
    // A reproduction that measured its notebook's fallback (fallback.rs): CLI runs are CPU.
    let on_gpu = ac.accel.as_deref().map(|a| !a.is_empty() && a != "Cpu").unwrap_or(false);
    let fallback = crate::fallback::check(ws, comp, meta, on_gpu, ac.timeout_s, kr.elapsed_s, res.pred_hash.as_deref(), st.split_sha.as_deref(), ac.source.as_deref())?;
    // Any competition with a holdout: the submission must come from the model the holdout scored.
    let pass_gap = crate::fallback::pass_gap(res.predict_holdout_s, res.n_holdout, res.predict_test_s, res.n_test, res.predict_holdout_batched.unwrap_or(false));
    if let Some(g) = &pass_gap {
        ops::event(ws, "test_pass_fallback", json!({"exp": exp, "evidence": g}))?;
    }
    if res.merged.is_some() {
        ops::event(ws, "predict_passes", json!({"exp": exp, "merged": res.merged, "note": res.merge_note, "probe_agree": res.merge_probe_agree}))?;
    }
    let status = if spot_ok == Some(false) {
        ExpStatus::ScoreMismatch
    } else if fallback.as_ref().map(|v| v.invalid()).unwrap_or(false) || pass_gap.is_some() {
        ExpStatus::Fallback
    } else {
        ExpStatus::Scored
    };
    let audit_failed = ac.audit_ok == Some(false);
    let mut banked = status == ExpStatus::Scored && !audit_failed && gain.map(|g| g >= 0.0).unwrap_or(true);
    // V1: a reseed of the champion (reseed.rs) is banked (seed averaging for blends) but is no
    // candidate: never promoted, and no comparison, stall step or family attempt.
    let reseed = crate::reseed::all(ws).into_iter().find(|r| r.exp == exp);
    if reseed.is_some() {
        banked = status == ExpStatus::Scored && !audit_failed;
    }

    // Public work and local optima (docs/m1-s3.md): family, twins, mislabels, blend value.
    let pa = public_analysis(ws, comp, meta, &st, &kr.out_dir, status)?;
    if pa.twin_class() == Some("twin") {
        // Banked with a flag (twins never blend, promote, parent or probe).
        banked = status == ExpStatus::Scored && !audit_failed;
    }
    // The tightening threshold counts same-family runs in flight too.
    let min_p = match pa.analysis.required_p {
        Some(_) => accept::required_p_better(pa.analysis.family_attempts.saturating_sub(1) + ac.in_flight_same_family),
        None => accept::MIN_P_BETTER,
    };
    // Holdout reuse: the bar rises with the comparisons this split epoch has already made.
    let comparisons = epoch_comparisons(ws);
    let min_p = accept::reuse_adjusted(min_p, comparisons + 1);
    // V3: the canary found the open holdout optimistic in this split: the bar is floored.
    let suspect = crate::vault::floored(0.0, &st) > 0.0;
    let min_p = crate::vault::floored(min_p, &st);
    // V1: the seed variance of the gain (reseed pairs of this split), added to the bootstrap's.
    let (seed_var, seed_note) = if comp.scorer == ScorerType::Holdout || comp.scorer == ScorerType::Adapter {
        crate::reseed::gain_var_ws(ws, st.split_sha.as_deref(), pa.analysis.family.as_deref(), pa.analysis.champ_family.as_deref())
    } else {
        (0.0, String::new())
    };
    // Rows aren't independent under a time or group scheme: bootstrap by block.
    let blocks = if crate::cv::spec_of(comp).scheme.structured() { holdout_blocks(ws) } else { None };

    // Public inputs that saw the holdout (leakscan.rs): the units they contain leave acceptance
    // (the champion's tainted units too); a run whose inputs can't be checked or masked is
    // provisional: banked, never champion, until an LB probe settles it.
    let leak = if status == ExpStatus::Scored && reseed.is_none() { crate::leakscan::for_exp(ws, exp) } else { crate::leakscan::RunLeak::default() };
    let mut masked = leak.masked.clone();
    if let Some(c) = &champ {
        masked.extend(crate::leakscan::for_exp(ws, &c.exp).masked);
    }
    let mut provisional = leak.provisional.clone();
    let mut masked_note = String::new();

    // Acceptance rule (§8.3): paired bootstrap on holdout rows, or relative gain for
    // deterministic scorers. The first scored run becomes champion. A reseed is compared with
    // nothing.
    let acceptance = match (&champ, status) {
        _ if reseed.is_some() => None,
        (_, s) if s != ExpStatus::Scored => None,
        (None, _) => None,
        (Some(c), _) => Some(match comp.scorer {
            ScorerType::Holdout => {
                let mut champ_preds = ws.jobs_dir().join(&c.exp).join("full").join("out").join("hk_holdout_preds.csv");
                // Leaked rows leave the comparison: both runs are judged on the clean rows only.
                let (mut preds, mut labels) = (preds.clone(), labels.clone());
                if !masked.is_empty() {
                    let d = ws.jobs_dir().join(exp).join("leakmask");
                    crate::paths::ensure_dir(&d)?;
                    let (total, kept) = crate::leakscan::filter_csv(&labels, &d.join("labels.csv"), &comp.id_col, &masked)?;
                    crate::leakscan::filter_csv(&preds, &d.join("cand.csv"), &comp.id_col, &masked)?;
                    crate::leakscan::filter_csv(&champ_preds, &d.join("champ.csv"), &comp.id_col, &masked)?;
                    (preds, labels, champ_preds) = (d.join("cand.csv"), d.join("labels.csv"), d.join("champ.csv"));
                    masked_note = format!("{} of {total} holdout rows masked (in inputs that saw the competition's train set); judged on {kept}", total - kept);
                    if crate::leakscan::too_few_clean(total, total - kept) && provisional.is_none() {
                        provisional = Some(format!("only {kept} of {total} holdout rows are clean of leaked inputs"));
                    }
                }
                match accept::paired_bootstrap_blocks_sv(
                    &comp.metric,
                    &comp.id_col,
                    &comp.target_cols,
                    &preds,
                    &champ_preds,
                    &labels,
                    comp.direction,
                    context::MIN_EFFECT,
                    min_p,
                    accept::BOOTSTRAP_B,
                    comp.seed,
                    blocks.as_ref(),
                    seed_var,
                ) {
                    Ok(a) => a,
                    Err(e) => {
                        let g = comp.direction.gain(holdout, c.holdout);
                        accept::Acceptance {
                            accept: false,
                            gain: g,
                            p_better: f64::NAN,
                            ci_low: g,
                            ci_high: g,
                            detail: format!("bootstrap unavailable ({e}); not promoted"),
                        }
                    }
                }
            }
            ScorerType::Adapter => {
                let load = |e: &str| store::load_json::<std::collections::BTreeMap<String, f64>>(&ws.jobs_dir().join(e).join("full").join("out").join("hk_unit_scores.json")).ok();
                let groups: Option<std::collections::HashMap<String, String>> = load_split(ws).ok().and_then(|s| s.extra.get("holdout_groups").and_then(|g| serde_json::from_value(g.clone()).ok()));
                match (load(&meta.exp), load(&c.exp)) {
                    (Some(mut cu), Some(mut hu)) => {
                    if !masked.is_empty() {
                        let total = cu.len();
                        cu.retain(|u, _| !masked.contains(u));
                        hu.retain(|u, _| !masked.contains(u));
                        masked_note = format!("{} of {total} holdout units masked (in inputs that saw the competition's train set); judged on {}", total - cu.len(), cu.len());
                        if crate::leakscan::too_few_clean(total, total - cu.len()) && provisional.is_none() {
                            provisional = Some(format!("only {} of {total} holdout units are clean of leaked inputs", cu.len()));
                        }
                    }
                    match accept::paired_bootstrap_units_sv(&cu, &hu, groups.as_ref(), comp.direction, context::MIN_EFFECT, min_p, accept::BOOTSTRAP_B, comp.seed, seed_var) {
                        // The holdout's stratum mix is not the test's: no stratum may regress, and a
                        // significant gain where the champion has the most headroom counts.
                        Ok(raw) => match crate::transfer::unit_strata(ws) {
                            Some(st) => accept::by_strata(raw, &cu, &hu, &st, groups.as_ref(), comp.direction, min_p, accept::BOOTSTRAP_B, comp.seed, seed_var),
                            None => raw,
                        },
                        Err(e) => accept::Acceptance { accept: false, gain: comp.direction.gain(holdout, c.holdout), p_better: f64::NAN, ci_low: f64::NAN, ci_high: f64::NAN, detail: format!("unit bootstrap unavailable ({e}); not promoted") },
                    }
                    }
                    // A non-decomposable adapter metric (docs/adaptive-validation.md): both runs
                    // scored on the same B fixed half-samples of the holdout groups, seeded per
                    // epoch; P(better) over the paired resamples against the same reuse-adjusted
                    // bar (min_p) and 30-group guard as every bootstrap.
                    _ => {
                        let opts = crate::vault::resample_opts(ws, comp, "open");
                        let champ_preds = ws.jobs_dir().join(&c.exp).join("full").join("out").join("hk_holdout_preds.csv");
                        let r = crate::vault::adapter_metric(ws, comp, &preds, &opts)
                            .and_then(|cv| Ok((cv, crate::vault::adapter_metric(ws, comp, &champ_preds, &opts)?)))
                            .and_then(|(cv, hv)| crate::vault::paired_from_resamples_sv(&cv, &hv, comp.direction, context::MIN_EFFECT, min_p, seed_var));
                        r.unwrap_or_else(|e| accept::Acceptance { accept: false, gain: comp.direction.gain(holdout, c.holdout), p_better: f64::NAN, ci_low: f64::NAN, ci_high: f64::NAN, detail: format!("fixed-resample comparison unavailable ({e:#}); not promoted") })
                    }
                }
            }
            _ => accept::deterministic(holdout, c.holdout, comp.direction, MIN_REL_EFFECT),
        }),
    };
    // Would it have been promoted with trustworthy inputs? (the probe is opened only for those)
    let would_promote = status == ExpStatus::Scored && spot_ok != Some(false) && !audit_failed && reseed.is_none() && match &acceptance {
        None => champ.is_none(),
        Some(a) => a.accept,
    };
    if let Some(why) = &provisional {
        crate::leakscan::record_provisional(ws, &crate::leakscan::Provisional { ts: now(), exp: exp.into(), reason: why.clone(), compared_with: champ.as_ref().map(|c| c.exp.clone()), would_promote, state: "waiting".into(), note: String::new() })?;
        ops::event(ws, "run_provisional", json!({"exp": exp, "why": why, "would_promote": would_promote}))?;
    }
    let wants_champion = status == ExpStatus::Scored
        && provisional.is_none()
        && spot_ok != Some(false)
        && !audit_failed
        && pa.twin_class() != Some("twin")
        && reseed.is_none()
        && match &acceptance {
            None => champ.is_none(),
            Some(a) => a.accept,
        };
    // A reseed's analysis is not recorded: family attempts and the diversity quota count
    // candidates only.
    if reseed.is_none() {
        crate::family::record(ws, &pa.analysis)?;
    }
    // Promotion is decided against the champion it was compared with: if another writer moved
    // the champion meanwhile, this acceptance is stale and the run is not promoted.
    let (is_champion, labels_ignored) = context::update_state(ws, |s| {
        let mut labels_ignored = None;
        if pa.analysis.relabelled {
            s.mislabels += 1;
            if s.mislabels >= crate::family::MISLABEL_LIMIT && !s.ignore_family_labels {
                s.ignore_family_labels = true;
                labels_ignored = Some(s.mislabels);
            }
        }
        let promote = wants_champion && s.champion.as_ref().map(|c| &c.exp) == champ.as_ref().map(|c| &c.exp);
        if promote {
            s.prev_champion = s.champion.clone();
            s.champion = Some(Champion { exp: exp.into(), holdout, lb: None });
            s.champion_changed = true;
            s.stall = 0;
        } else if status == ExpStatus::Scored && reseed.is_none() {
            s.stall += 1;
        }
        (promote, labels_ignored)
    })?;
    if let Some(n) = labels_ignored {
        ops::event(ws, "family_labels_ignored", json!({"mislabels": n}))?;
    }
    if wants_champion && !is_champion {
        ops::event(ws, "promotion_stale", json!({"exp": exp, "compared_with": champ.as_ref().map(|c| &c.exp)}))?;
    }

    let by_stratum: Option<serde_json::Map<String, serde_json::Value>> = crate::transfer::strata_scores(ws, exp).map(|m| m.into_iter().map(|(k, (n, v))| (k, json!({"units": n, "mean": v}))).collect());
    let mut card = json!({
        "exp": exp,
        "idea": meta.idea,
        "idea_id": meta.idea_id,
        "parent": meta.parent,
        "status": status,
        "holdout": holdout,
        "smoke_holdout": meta.smoke_score,
        "gain_vs_champion": gain,
        "acceptance": acceptance.as_ref().map(|a| json!({"accept": a.accept, "gain": a.gain, "p_better": a.p_better, "ci": [a.ci_low, a.ci_high], "detail": a.detail})),
        "previous_champion": champ.as_ref().map(|c| &c.exp),
        "champion": is_champion,
        "banked": banked,
        "spot_check": spot_note,
        "provenance_note": meta.provenance_note,
        "family": pa.analysis.family,
        "family_detail": {"bucket": pa.analysis.bucket, "columns": pa.analysis.columns, "transforms": pa.analysis.transforms,
                          "claimed": pa.analysis.claimed_family, "claimed_different": pa.analysis.claimed_different,
                          "relabelled": pa.analysis.relabelled, "in_champion_family": pa.analysis.in_champion_family,
                          "champion_corr": pa.analysis.champ_corr,
                          "resid_corr": pa.analysis.resid_corr, "disagree": pa.analysis.disagree, "novelty": pa.analysis.novelty,
                          "novelty_vs": pa.analysis.resid_vs},
        "public_twin": pa.analysis.twin.as_ref().map(|t| json!({"class": t.class, "similarity": t.sim, "ref": t.kref, "measure": t.measure,
            "rule": match t.class.as_str() {
                "twin" => "public twin: banked but never promoted, never a parent, never LB-probed or blended",
                "near" => "near a public submission: flagged to the auditor",
                _ => "clear",
            }})),
        "blend_value": pa.analysis.blend_p.map(|p| json!({"p_better": p, "has_blend_value": pa.analysis.blend_ok, "rule": "fixed 50/50 average with the champion, paired bootstrap vs the champion"})),
        "required_p_better": min_p,
        "bootstrap": if blocks.is_some() { "block (by group or time unit)" } else { "rows" },
        "seed_noise": if acceptance.is_some() && !seed_note.is_empty() { json!({"variance": seed_var, "note": seed_note}) } else { json!(null) },
        "holdout_suspect": suspect.then_some("the canary found this split's open holdout optimistic: the bar is floored at 0.95"),
        "reseed": reseed.as_ref().map(|r| json!({"of": r.src, "seed_offset": r.k, "rule": "a reseed of the champion: banked, never promoted, counted in no comparison, stall or family attempt"})),
        "champion_at_dispatch": ac.champion_at_dispatch,
        "champion_at_apply": champ.as_ref().map(|c| &c.exp),
        "audit": match ac.audit_ok { Some(true) => json!("passed before acceptance"), Some(false) => json!(format!("FAILED: {}", ac.audit_note.clone().unwrap_or_default())), None => json!(null) },
        "in_flight_same_family": ac.in_flight_same_family,
        "split_epoch": crate::cv::load_epoch(ws).map(|e| e.epoch).unwrap_or(0),
        "split_sha": st.split_sha,
        "cv_scheme": crate::cv::spec_of(comp).scheme.as_str(),
        "compute": {"accel": ac.accel, "device": res.device, "gpu_reserved_h": ac.gpu_reserved_h, "kernel_s": kr.elapsed_s,
                    "fit_s": res.fit_s, "predict_s": res.predict_s, "time_budget_s": res.time_budget_s,
                    "peak_ram_mb": res.peak_ram_mb, "peak_vram_mb": res.peak_vram_mb},
        "model": res.model_sha.as_ref().map(|m| json!({"sha": m, "bytes": res.model_bytes, "kernel": kr.kernel_ref})),
        "n_dropped_gap": res.n_dropped_gap,
        "family_attempts": pa.analysis.family_attempts,
        "runtime_s": res.runtime_s,
        "n_holdout": res.n_holdout,
        "n_test": res.n_test,
        "reports": hk_reports(&kr.log_text),
        "worker_notes": store::tail(&meta.notes, 2000),
        "debug_rounds": meta.debug_rounds,
        "log_tail": store::tail(&kr.log_tail, 1500),
    });
    if leak != crate::leakscan::RunLeak::default() || !masked.is_empty() {
        card["leak"] = json!({"inputs": leak.inputs, "masked": masked_note, "provisional": provisional});
    }
    if let Some(m) = by_stratum {
        card["holdout_by_stratum"] = serde_json::Value::Object(m);
    }
    if let Some(v) = &fallback {
        card["fallback"] = json!({"cause": v.cause, "identical_to": v.identical_to, "evidence": v.evidence,
            "rule": if v.invalid() { "identical predictions: not a result (never promoted, banked or counted)" } else { "measured under settings its notebook can't run in: one correction rerun is queued" }});
    }
    if let Some(g) = &pass_gap {
        card["test_pass"] = json!({"evidence": g, "rule": "the test pass ran different code from the holdout pass: not a result (never promoted, banked or counted)"});
    }
    // How the two passes ran: merged (one predict over holdout + test), or two calls, test first.
    if res.merged.is_some() || res.merge_note.is_some() {
        card["predict_passes"] = json!({
            "merged": res.merged.unwrap_or(false), "note": res.merge_note, "union_s": res.predict_union_s,
            "probe_agree": res.merge_probe_agree, "holdout_s": res.predict_holdout_s, "test_s": res.predict_test_s,
            "rule": if res.merged == Some(true) { "one predict over the holdout and test units mixed: the holdout score describes the submission" } else { "two predict calls, test first; a test pass far faster per unit than the holdout pass makes the run a Fallback" }});
    }
    store::save_json(&ws.cards_dir().join(format!("{exp}.json")), &card)?;
    // Facts: close the idea's pre-registered test from harness numbers; freeze a new champion's
    // modules into the component library so children import instead of rewriting.
    match crate::facts::close_preregistered(ws, exp) {
        Ok(c) if !c.is_empty() => ops::event(ws, "prereg_closed", json!({"exp": exp, "n": c.len()}))?,
        Ok(_) => {}
        Err(e) => ops::event(ws, "prereg_error", json!({"exp": exp, "error": format!("{e:#}")}))?,
    }
    if is_champion {
        if let Err(e) = crate::hklib::freeze(ws, exp) {
            ops::event(ws, "hklib_error", json!({"exp": exp, "error": format!("{e:#}")}))?;
        }
    }
    println!(
        "  {exp}: holdout {holdout:.5}{}{} — spot check: {spot_note}",
        gain.map(|g| format!(" (gain {g:+.5})")).unwrap_or_default(),
        if is_champion { " NEW CHAMPION" } else { "" }
    );
    Ok(LedgerRow {
        exp: exp.into(),
        ts: now(),
        idea: meta.idea.clone(),
        parent: meta.parent.clone(),
        status,
        holdout: Some(holdout),
        pred_hash: res.pred_hash,
        runtime_s: res.runtime_s,
        kernel_ref: Some(kr.kernel_ref),
        failure: if status == ExpStatus::Fallback {
            fallback.as_ref().filter(|v| v.invalid()).map(|v| v.evidence.clone()).or_else(|| pass_gap.clone()).map(|e| format!("{}: {e}", crate::fallback::FAILURE_PREFIX))
        } else {
            None
        },
        notes: meta.notes.clone(),
        usage: meta.usage.clone(),
        debug_rounds: meta.debug_rounds,
        spot_check: spot_ok,
        banked,
        champion: is_champion,
        kit_sha: res.kit_sha,
        family: pa.analysis.family.clone(),
        public_inputs: crate::nbinputs::labels(&meta.public_inputs),
    })
}

/// What `public_analysis` found for a scored candidate.
pub(crate) struct PublicAnalysis {
    pub analysis: ExpAnalysis,
}

impl PublicAnalysis {
    pub fn twin_class(&self) -> Option<&str> {
        self.analysis.twin.as_ref().map(|t| t.class.as_str())
    }
}

/// Family (and mislabel relabelling), public twins, blend value with the champion, and the
/// acceptance threshold for this candidate. Best effort: a failed sub-analysis leaves its field empty.
fn public_analysis(ws: &Ws, comp: &Comp, meta: &ExpMeta, st: &State, out_dir: &Path, status: ExpStatus) -> Result<PublicAnalysis> {
    use crate::{family, twins};
    let exp = meta.exp.as_str();
    let scored = status == ExpStatus::Scored;
    let mut a = ExpAnalysis { exp: exp.into(), ts: now(), full_run: scored, ..Default::default() };
    let sol = ws.exp_dir(exp).join("solution.py");
    let fam = if scored && sol.exists() {
        match family::compute_full(&sol) {
            Ok((f, kw)) => {
                a.model_kwargs = kw;
                Some(f)
            }
            Err(e) => {
                println!("  {exp}: family analysis failed: {e:#}");
                None
            }
        }
    } else {
        None
    };
    let preds = out_dir.join("hk_holdout_preds.csv");
    let labels = ws.split_dir().join("holdout_labels.csv");
    if scored && provenance::ideas_only(comp) {
        a.twin = twins::check_public(ws, comp, &out_dir.join("submission.csv")).unwrap_or(None);
    }
    let claimed = meta.idea_id.as_deref().and_then(|id| crate::ideas::get(ws, id).ok().flatten()).and_then(|i| i.draft.family);
    a.claimed_family = claimed.clone();
    let champ = st.champion.as_ref();
    let champ_an = champ.and_then(|c| family::analysis_of(ws, &c.exp).ok().flatten());
    let champ_info = champ_an.as_ref().and_then(family::info_of);
    a.champ_exp = champ.map(|c| c.exp.clone());
    a.champ_family = champ_an.as_ref().and_then(|c| c.family.clone());
    a.champ_bucket = champ_info.as_ref().map(|c| c.bucket.clone());
    let champ_preds = champ.map(|c| ws.jobs_dir().join(&c.exp).join("full").join("out").join("hk_holdout_preds.csv"));
    if let (true, Some(cp)) = (scored, &champ_preds) {
        if preds.exists() && cp.exists() {
            a.champ_corr = twins::similarity(&preds, cp, &comp.id_col, &comp.target_cols, twins::measure_for(comp)).ok();
        }
        // Prediction-space novelty (wave2-C N1), with the champion it was measured against.
        if preds.exists() && cp.exists() && labels.exists() {
            match crate::bank::novelty(comp, &preds, cp, &labels) {
                Ok(n) => {
                    a.resid_corr = n.resid_corr;
                    a.disagree = n.disagree;
                    a.novelty = n.resid_corr.map(|r| 1.0 - r);
                    a.resid_vs = champ.map(|c| c.exp.clone());
                }
                Err(e) => println!("  {exp}: novelty unavailable: {e:#}"),
            }
        }
    }
    if let Some(f) = &fam {
        a.bucket = Some(f.bucket.clone());
        a.columns = f.columns.clone();
        a.transforms = f.transforms.clone();
        a.family = Some(f.label());
        if let Some(c) = &champ_info {
            let plan_label = context::load_plan(ws).ok().map(|p| p.champion_family).filter(|s| !s.is_empty());
            let champ_label = champ_an.as_ref().and_then(|x| x.claimed_family.clone()).or(plan_label);
            a.claimed_different = family::claims_different(claimed.as_deref(), &c.bucket, champ_label.as_deref());
            if family::is_mislabel(a.claimed_different, &f.bucket, &c.bucket, a.champ_corr) {
                // Relabelled into the champion's family.
                a.relabelled = true;
                a.columns = c.columns.clone();
                a.transforms = c.transforms.clone();
                a.family = champ_an.as_ref().and_then(|x| x.family.clone()).or(Some(c.label()));
                ops::event(ws, "family_relabelled", json!({"exp": exp, "claimed": claimed, "computed": f.label(), "champion": a.champ_exp, "corr": a.champ_corr}))?;
            }
            a.in_champion_family = a.relabelled || family::same_family(f, c);
        }
    }
    if a.in_champion_family {
        let recs = family::analyses(ws)?;
        a.family_attempts = family::attempts_in_family(&recs, a.champ_bucket.as_deref().unwrap_or("")) + 1;
        a.required_p = Some(accept::required_p_better(a.family_attempts - 1));
    }
    if let (true, Some(cp)) = (scored && a.twin.as_ref().map(|t| t.class != "twin").unwrap_or(true), &champ_preds) {
        if preds.exists() && cp.exists() && labels.exists() {
            match twins::blend_value(comp, &preds, cp, &labels, &ws.jobs_dir().join(exp).join("blend_value")) {
                Ok(Some(b)) => {
                    a.blend_p = Some(b.p_better);
                    a.blend_ok = Some(b.accept);
                }
                Ok(None) => {}
                Err(e) => println!("  {exp}: blend value unavailable: {e:#}"),
            }
        }
    }
    Ok(PublicAnalysis { analysis: a })
}

/// Score harness-made predictions (a blend) already placed in `jobs/<exp>/full/out/` through
/// the normal finish path (spot check, acceptance rule, card, ledger row).
pub(crate) fn finish_external(ws: &Ws, comp: &Comp, meta: &ExpMeta, holdout: f64) -> Result<Committed> {
    let out = ws.jobs_dir().join(&meta.exp).join("full").join("out");
    let preds = std::fs::read(out.join("hk_holdout_preds.csv"))?;
    let res: kernel::HkResult = serde_json::from_value(json!({
        "exp": meta.exp, "mode": "full", "ok": true, "holdout_score": holdout,
        "pred_hash": store::sha256_hex(&preds),
    }))?;
    let kr = KernelRun { ok: true, result: None, error: String::new(), log_tail: String::new(), log_text: String::new(), kernel_ref: "harness".into(), out_dir: out, elapsed_s: 0.0 };
    let mut row = finish(ws, comp, meta, kr, res, holdout)?;
    row.kernel_ref = None;
    row.kit_sha = None;
    commit_row(ws, row, None)
}

/// The GPU notebook `src` reproduces, if any. This CLI path runs kernels on CPU only, where
/// such a notebook falls back to a baseline: its rerun must go through the lanes (GPU).
pub fn rerun_gpu_notebook(ws: &Ws, src: &str) -> Option<String> {
    crate::nbinputs::needs_gpu(ws, &load_meta(ws, src).ok()?)
}

/// Queue a harness rerun of `src` for the daemon's lanes (which give a GPU notebook's
/// reproduction its GPU). Returns the idea id.
pub fn queue_rerun(ws: &Ws, src: &str, reason: &str, runtime_h: Option<f64>) -> Result<String> {
    if !ws.exp_dir(src).join("solution.py").exists() {
        bail!("{src} has no solution.py");
    }
    let d = IdeaDraft {
        text: format!("rerun of {src}: {reason}"),
        mechanism: "the same code on the accelerator its notebook needs".into(),
        test: "holdout of the unchanged code".into(),
        parent: Some(src.into()),
        priority: Some(1),
        refs: vec![format!("rerun:{src}")],
        runtime_h,
        ..Default::default()
    };
    match crate::ideas::add(ws, d, crate::model::IdeaSource::Harness)? {
        Ok(i) => Ok(i.id),
        Err(r) => bail!("rerun idea refused: {r:?}"),
    }
}

/// Re-run an existing solution unchanged (no worker) as a new experiment: used after kit or
/// score-cell fixes, and for reproducibility checks.
pub async fn rerun(ws: &Ws, src: &str, reason: &str) -> Result<LedgerRow> {
    let comp = ops::load_comp(ws)?;
    let split = load_split(ws)?;
    let src_sol = ws.exp_dir(src).join("solution.py");
    if !src_sol.exists() {
        bail!("{src} has no solution.py");
    }
    let lr = lint::lint_solution(&src_sol);
    if !lr.ok {
        bail!("{src} fails lint: {}", lr.problems.join("; "));
    }
    let kg = Kaggle::new()?;
    let exp = next_exp_id(ws)?;
    paths::ensure_dir(&ws.exp_dir(&exp))?;
    let _lock = lock_exp(ws, &exp)?;
    std::fs::copy(&src_sol, ws.exp_dir(&exp).join("solution.py"))?;
    let solution = std::fs::read_to_string(&src_sol)?;
    let mut meta = ExpMeta {
        exp: exp.clone(),
        idea: format!("rerun of {src}: {reason}"),
        parent: Some(src.into()),
        started: Some(now()),
        notes: format!("harness rerun of {src} ({reason}); code unchanged"),
        public_inputs: crate::nbinputs::of_exps(ws, &comp, &[src]),
        ..Default::default()
    };
    save_meta(ws, &meta)?;
    ops::event(ws, "rerun_start", json!({"exp": exp, "src": src, "reason": reason}))?;
    println!("{exp}: {}", meta.idea);
    let row = match run_kernels(ws, &comp, &kg, Some(&split), &mut meta, &solution, None).await? {
        KernelsOutcome::Failed { mode, kr } => {
            let mut r = failed_row(&meta, mode, kr);
            r.notes = String::new();
            r
        }
        KernelsOutcome::Scored { kr, res, holdout } => finish(ws, &comp, &meta, kr, res, holdout)?,
    };
    Ok(commit_row(ws, row, None)?.row)
}

// ---------- crash recovery ----------

/// What reconcile did for one experiment.
#[derive(Clone, Debug)]
pub struct Reconciled {
    pub exp: String,
    pub idea_id: Option<String>,
    /// The ledger row written (None when nothing new was written).
    pub committed: Option<Committed>,
    /// Requeued / marked done / skipped, for the log.
    pub action: String,
}

/// Re-check every unresolved pending kernel and every `Running` idea after a restart:
/// still running → wait and score; complete → collect and score; error/missing → failed row
/// and the idea requeued with a note. Never writes a second ledger row for one exp.
pub async fn reconcile(ws: &Ws) -> Result<Vec<Reconciled>> {
    let open = pending_latest(ws)?.iter().any(|p| p.status == PendingStatus::Pending && !crate::lanes::is_lane(ws, &p.exp));
    let running = crate::ideas::list(ws)?.iter().any(|i| i.status == IdeaStatus::Running);
    let in_flight = !crate::objstep::in_flight(ws)?.is_empty();
    if !open && !running && !in_flight {
        return Ok(vec![]);
    }
    let kg = Kaggle::new()?;
    reconcile_with(ws, &kg).await
}

pub(crate) async fn reconcile_with(ws: &Ws, kg: &Kaggle) -> Result<Vec<Reconciled>> {
    let mut out = vec![];
    let all = pending_latest(ws)?;
    let open: Vec<PendingRec> = all.iter().filter(|p| p.status == PendingStatus::Pending).cloned().collect();
    let mut handled: std::collections::HashSet<String> = Default::default();
    // exact_objective: builds, verify and ingest kernels have per-experiment slugs
    // (`hk-<slug>-<exp>-build|verify`), so each pending row maps to exactly one experiment;
    // the objective state machine moves each forward (collect, verify, finish).
    let comp = ops::load_comp(ws)?;
    if crate::objective::is_objective(&comp) {
        let flying: Vec<String> = crate::objstep::in_flight(ws)?.into_iter().map(|m| m.exp).collect();
        for p in &open {
            if matches!(p.mode.as_str(), "build" | "verify") && !flying.contains(&p.exp) {
                // Already finished (ledger row) or abandoned: close the row.
                append_pending_mode(ws, &p.exp, &p.mode, &p.kernel_ref, p.idea_id.as_deref(), PendingStatus::Failed, None, Some("no experiment in flight for this kernel".into()))?;
            }
        }
        for c in crate::objstep::advance_all(ws, &comp, kg).await? {
            handled.insert(c.row.exp.clone());
            out.push(Reconciled { exp: c.row.exp.clone(), idea_id: c.idea_id.clone(), committed: Some(c), action: "objective experiment finished after restart".into() });
        }
        // Still in flight: the loop keeps moving them (not reported every tick).
        for m in crate::objstep::in_flight(ws)? {
            handled.insert(m.exp.clone());
        }
    }
    for p in &open {
        if matches!(p.mode.as_str(), "build" | "verify" | "ingest" | "reverify" | "audit" | "analysis" | "package" | "wheels" | "adapter_blend") {
            continue;
        }
        // Lane experiments (the daemon's parallel lanes) recover through their own state.
        if crate::lanes::is_lane(ws, &p.exp) {
            continue;
        }
        if handled.contains(&p.exp) || exp_locked_by_other(ws, &p.exp) {
            continue;
        }
        handled.insert(p.exp.clone());
        let mode = if p.mode == "smoke" { Mode::Smoke } else { Mode::Full };
        // A later push to the same kernel slot overwrote this version.
        let superseded = all.iter().any(|q| q.kernel_ref == p.kernel_ref && q.ts > p.ts && q.exp != p.exp);
        if ledger_has(ws, &p.exp)? || superseded {
            let why = if superseded { "superseded by a later push" } else { "already in the ledger" };
            append_pending(ws, &p.exp, mode, &p.kernel_ref, p.idea_id.as_deref(), PendingStatus::Failed, None, None, Some(why.into()))?;
            if superseded && !ledger_has(ws, &p.exp)? {
                out.push(fail_and_requeue(ws, &p.exp, p.idea_id.as_deref(), mode, &p.kernel_ref, "kernel version was overwritten before it was collected")?);
            } else {
                out.push(Reconciled { exp: p.exp.clone(), idea_id: p.idea_id.clone(), committed: None, action: why.into() });
            }
            continue;
        }
        out.push(resume_exp(ws, kg, p, mode).await?);
    }
    // Running ideas with no open kernel: interrupted during the worker phase (or after the
    // ledger row but before the idea was closed).
    for i in crate::ideas::list(ws)?.into_iter().filter(|i| i.status == IdeaStatus::Running) {
        let Some(exp) = i.exp.clone() else {
            crate::ideas::set_status(ws, &i.id, IdeaStatus::Queued, None, Some("requeued: harness restarted before the experiment started"))?;
            out.push(Reconciled { exp: String::new(), idea_id: Some(i.id.clone()), committed: None, action: "requeued (not started)".into() });
            continue;
        };
        if handled.contains(&exp) || exp_locked_by_other(ws, &exp) || crate::lanes::is_lane(ws, &exp) {
            continue;
        }
        let rows: Vec<LedgerRow> = store::read_jsonl(&ws.ledger())?;
        if let Some(r) = rows.iter().rev().find(|r| r.exp == exp) {
            if r.status == ExpStatus::Scored {
                crate::ideas::set_status(ws, &i.id, IdeaStatus::Done, Some(&exp), Some(&outcome_text(r)))?;
            } else {
                crate::ideas::set_status(ws, &i.id, IdeaStatus::Queued, None, Some(&format!("requeued after restart: {exp} {:?}", r.status)))?;
            }
            out.push(Reconciled { exp, idea_id: Some(i.id.clone()), committed: None, action: "idea closed from ledger".into() });
            continue;
        }
        let meta = load_meta(ws, &exp).unwrap_or(ExpMeta { exp: exp.clone(), idea: i.draft.text.clone(), idea_id: Some(i.id.clone()), ..Default::default() });
        let row = base_row(&meta, ExpStatus::WorkerFailed, Some("interrupted by a harness restart during the worker phase".into()));
        let c = commit_row(ws, row, Some(&i.id))?;
        crate::ideas::set_status(ws, &i.id, IdeaStatus::Queued, None, Some(&format!("requeued: {exp} was interrupted by a harness restart")))?;
        out.push(Reconciled { exp, idea_id: Some(i.id.clone()), committed: Some(c), action: "interrupted; requeued".into() });
    }
    if !out.is_empty() {
        ops::event(ws, "reconciled", json!(out.iter().map(|r| json!({"exp": r.exp, "idea": r.idea_id, "action": r.action})).collect::<Vec<_>>()))?;
    }
    Ok(out)
}

pub fn outcome_text(r: &LedgerRow) -> String {
    let why = r.failure.as_deref().map(|f| format!(": {}", f.chars().take(300).collect::<String>().replace('\n', " "))).unwrap_or_default();
    format!("{:?}{}{why}", r.status, r.holdout.map(|h| format!(" holdout {h:.5}")).unwrap_or_default())
}

fn fail_and_requeue(ws: &Ws, exp: &str, idea_id: Option<&str>, mode: Mode, kref: &str, why: &str) -> Result<Reconciled> {
    let meta = load_meta(ws, exp).unwrap_or(ExpMeta { exp: exp.into(), idea: "(unknown: meta.json missing)".into(), ..Default::default() });
    let idea_id = idea_id.map(String::from).or(meta.idea_id.clone());
    let status = if mode == Mode::Smoke { ExpStatus::SmokeFailed } else { ExpStatus::RunFailed };
    let mut row = base_row(&meta, status, Some(format!("after restart: {why}")));
    row.kernel_ref = Some(kref.into());
    let c = commit_row(ws, row, idea_id.as_deref())?;
    if let Some(id) = &idea_id {
        crate::ideas::set_status(ws, id, IdeaStatus::Queued, None, Some(&format!("requeued after restart: {exp} {why}")))?;
    }
    Ok(Reconciled { exp: exp.into(), idea_id, committed: Some(c), action: format!("failed ({why}); requeued") })
}

async fn resume_exp(ws: &Ws, kg: &Kaggle, p: &PendingRec, mode: Mode) -> Result<Reconciled> {
    let comp = ops::load_comp(ws)?;
    // Taken between the caller's check and here: whoever holds it is driving it.
    let Some(_lock) = try_lock_exp(ws, &p.exp)? else {
        return Ok(Reconciled { exp: p.exp.clone(), idea_id: p.idea_id.clone(), committed: None, action: "being driven elsewhere; left alone".into() });
    };
    let mut meta = match load_meta(ws, &p.exp) {
        Ok(m) => m,
        Err(_) => ExpMeta { exp: p.exp.clone(), idea: "(unknown: meta.json missing)".into(), idea_id: p.idea_id.clone(), ..Default::default() },
    };
    if meta.idea_id.is_none() {
        meta.idea_id = p.idea_id.clone();
    }
    let solution = std::fs::read_to_string(ws.exp_dir(&p.exp).join("solution.py")).unwrap_or_default();
    let split = load_split(ws).ok();
    println!("reconcile: {} {} kernel {}", p.exp, p.mode, p.kernel_ref);
    match run_kernels(ws, &comp, kg, split.as_ref(), &mut meta, &solution, Some((mode, &p.kernel_ref))).await {
        Ok(KernelsOutcome::Scored { kr, res, holdout }) => {
            let row = finish(ws, &comp, &meta, kr, res, holdout)?;
            let c = commit_row(ws, row, meta.idea_id.as_deref())?;
            if let Some(id) = &meta.idea_id {
                crate::ideas::set_status(ws, id, IdeaStatus::Done, Some(&p.exp), Some(&format!("{} (finished after restart)", outcome_text(&c.row))))?;
            }
            Ok(Reconciled { exp: p.exp.clone(), idea_id: meta.idea_id.clone(), committed: Some(c), action: "scored after restart".into() })
        }
        Ok(KernelsOutcome::Failed { mode, kr }) => {
            let why = store::tail(&kr.error, 300);
            fail_and_requeue(ws, &p.exp, meta.idea_id.as_deref(), mode, &kr.kernel_ref, &why)
        }
        Err(e) if !kjobs::is_transient_err(&e) => fail_and_requeue(ws, &p.exp, meta.idea_id.as_deref(), mode, &p.kernel_ref, &store::tail(&format!("{e:#}"), 300)),
        // Transient CLI trouble: leave it pending for the next reconcile.
        Err(e) => Ok(Reconciled { exp: p.exp.clone(), idea_id: meta.idea_id.clone(), committed: None, action: format!("left pending: {e:#}") }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn the_experiment_lock_excludes_and_dies_with_its_holder() {
        let d = tempfile::tempdir().unwrap();
        let ws = setup(d.path());
        let a = try_lock_exp(&ws, "e9").unwrap().expect("free");
        assert!(try_lock_exp(&ws, "e9").unwrap().is_none(), "a second taker in the same process is refused");
        assert!(exp_locked_by_other(&ws, "e9"));
        assert!(lock_exp(&ws, "e9").is_err());
        drop(a);
        assert!(!exp_locked_by_other(&ws, "e9"));
        assert!(try_lock_exp(&ws, "e9").unwrap().is_some());
    }

    #[test]
    fn a_vanished_or_overdue_kernel_ends_the_wait() {
        let d = tempfile::tempdir().unwrap();
        let ws = setup(d.path());
        let row = |kref: &str, mins: i64, timeout_s: u64| PendingRec { ts: now() - chrono::Duration::minutes(mins), exp: "e1".into(), mode: "full".into(), kernel_ref: kref.into(), idea_id: None, status: PendingStatus::Pending, ok: None, score: None, note: None, accel: None, timeout_s: Some(timeout_s) };
        store::append_jsonl(&pending_path(&ws), &row("u/gone-a", 30, 3600)).unwrap();
        let unk = KStatus::Unknown("404".into());
        // Three unknown polls in a row, 20+ min after the push.
        assert!(kernel_gone(&ws, "u/gone-a", &unk, 3600).is_none());
        assert!(kernel_gone(&ws, "u/gone-a", &unk, 3600).is_none());
        assert!(kernel_gone(&ws, "u/gone-a", &unk, 3600).unwrap().contains("unknown to Kaggle"));
        // A fresh push is never "gone", however often it 404s.
        store::append_jsonl(&pending_path(&ws), &PendingRec { exp: "e2".into(), ..row("u/fresh", 2, 3600) }).unwrap();
        for _ in 0..5 {
            assert!(kernel_gone(&ws, "u/fresh", &unk, 3600).is_none());
        }
        // Running 1 h past its timeout: gone; within it: not.
        store::append_jsonl(&pending_path(&ws), &PendingRec { exp: "e3".into(), ..row("u/slow", 200, 3600) }).unwrap();
        assert!(kernel_gone(&ws, "u/slow", &KStatus::Queued, 3600).is_none(), "queued is never overdue");
        assert!(kernel_gone(&ws, "u/slow", &KStatus::Running, 3600).unwrap().contains("still Running"));
        store::append_jsonl(&pending_path(&ws), &PendingRec { exp: "e4".into(), ..row("u/ok", 150, 3600) }).unwrap();
        assert!(kernel_gone(&ws, "u/ok", &KStatus::Running, 3600).is_none());
    }

    fn setup(root: &Path) -> Ws {
        let ws = Ws { slug: "rc".into(), root: root.to_path_buf() };
        for d in [ws.split_dir(), ws.work_dir(), ws.raw_dir(), ws.jobs_dir(), ws.cards_dir(), ws.runs_dir()] {
            std::fs::create_dir_all(d).unwrap();
        }
        let comp = Comp {
            slug: "rc".into(),
            competition: "comp-x".into(),
            metric: "accuracy".into(),
            id_col: "id".into(),
            target_cols: vec!["y".into()],
            approved: true,
            ..Default::default()
        };
        store::save_json(&ws.comp_json(), &comp).unwrap();
        store::save_json(&ws.state_json(), &State { phase: "explore".into(), ..Default::default() }).unwrap();
        std::fs::write(ws.split_dir().join("holdout_labels.csv"), "id,y\n1,1\n2,0\n3,1\n4,0\n").unwrap();
        ws
    }

    /// Fake kaggle: the full kernel completed while the harness was down; the smoke kernel errored.
    fn fake_kaggle(dir: &Path) -> PathBuf {
        let fx = dir.join("fx");
        std::fs::create_dir_all(fx.join("full")).unwrap();
        std::fs::create_dir_all(fx.join("smoke")).unwrap();
        let preds = "id,y\n1,1\n2,0\n3,1\n4,1\n";
        std::fs::write(fx.join("full/hk_holdout_preds.csv"), preds).unwrap();
        std::fs::write(fx.join("full/submission.csv"), "id,y\n10,1\n11,0\n").unwrap();
        let res = json!({"exp": "e0001", "mode": "full", "ok": true, "holdout_score": 0.75,
            "pred_hash": store::sha256_hex(preds.as_bytes()), "n_holdout": 4, "n_test": 2, "runtime_s": 1.0, "kit_sha": "k"});
        let log = json!([{"stream_name": "stdout", "time": 1.0, "data": format!("training...\nHK_RESULT {res}\n")}]);
        std::fs::write(fx.join("full/hk-rc-full.log"), log.to_string()).unwrap();
        let elog = json!([{"stream_name": "stderr", "time": 1.0, "data": "Traceback: ValueError boom\n"}]);
        std::fs::write(fx.join("smoke/hk-rc-smoke.log"), elog.to_string()).unwrap();
        let script = dir.join("fake-kaggle");
        std::fs::write(
            &script,
            format!(
                r#"#!/bin/sh
F={fx}
case "$1 $2" in
"kernels status")
  case "$3" in
    *full*) echo "$3 has status \"KernelWorkerStatus.COMPLETE\"" ;;
    *) echo "$3 has status \"KernelWorkerStatus.ERROR\"" ;;
  esac ;;
"kernels output")
  echo x >> "$F/calls-$(basename $3)"
  case "$3" in
    *full*) cp "$F"/full/* "$5"/ ;;
    *) cp "$F"/smoke/* "$5"/ ;;
  esac ;;
*) echo "unexpected: $*" >&2; exit 1 ;;
esac
"#,
                fx = fx.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        script
    }

    #[tokio::test]
    async fn reconcile_scores_completed_once_and_requeues_errored() {
        let d = tempfile::tempdir().unwrap();
        let ws = setup(&d.path().join("ws"));
        let bin = fake_kaggle(d.path());
        let kg = Kaggle::with_bin("u", bin.to_str().unwrap());

        // Two ideas were Running when the harness died: e0001 at its full kernel, e0002 at smoke.
        let a = crate::ideas::add(&ws, IdeaDraft { text: "gradient boosting baseline".into(), ..Default::default() }, IdeaSource::User).unwrap().unwrap();
        let b = crate::ideas::add(&ws, IdeaDraft { text: "a totally different neural approach".into(), ..Default::default() }, IdeaSource::User).unwrap().unwrap();
        for (idea, exp, mode, kref) in [(&a, "e0001", Mode::Full, "u/hk-rc-full"), (&b, "e0002", Mode::Smoke, "u/hk-rc-smoke")] {
            crate::ideas::set_status(&ws, &idea.id, IdeaStatus::Running, Some(exp), None).unwrap();
            save_meta(&ws, &ExpMeta { exp: exp.into(), idea: idea.draft.text.clone(), idea_id: Some(idea.id.clone()), notes: "worker notes".into(), ..Default::default() }).unwrap();
            std::fs::create_dir_all(ws.exp_dir(exp)).unwrap();
            std::fs::write(ws.exp_dir(exp).join("solution.py"), "def fit_predict(): pass\n").unwrap();
            append_pending(&ws, exp, mode, kref, Some(&idea.id), PendingStatus::Pending, None, None, None).unwrap();
        }

        let r = reconcile_with(&ws, &kg).await.unwrap();
        assert_eq!(r.len(), 2, "{r:?}");
        let rows: Vec<LedgerRow> = store::read_jsonl(&ws.ledger()).unwrap();
        assert_eq!(rows.len(), 2);
        let r1 = rows.iter().find(|r| r.exp == "e0001").unwrap();
        assert_eq!(r1.status, ExpStatus::Scored);
        assert_eq!(r1.holdout, Some(0.75));
        assert_eq!(r1.spot_check, Some(true));
        assert!(r1.champion && r1.banked);
        assert_eq!(r1.notes, "worker notes");
        let r2 = rows.iter().find(|r| r.exp == "e0002").unwrap();
        assert_eq!(r2.status, ExpStatus::SmokeFailed);
        assert_eq!(crate::ideas::get(&ws, &a.id).unwrap().unwrap().status, IdeaStatus::Done);
        let ib = crate::ideas::get(&ws, &b.id).unwrap().unwrap();
        assert_eq!(ib.status, IdeaStatus::Queued);
        assert!(ib.reason.unwrap().contains("restart"));
        assert_eq!(context::load_state(&ws).unwrap().champion.unwrap().exp, "e0001");
        assert_eq!(crate::bank::kept(&ws).unwrap().len(), 1);

        // A second reconcile (another restart) finds nothing and writes nothing.
        let r = reconcile_with(&ws, &kg).await.unwrap();
        assert!(r.is_empty(), "{r:?}");
        assert_eq!(store::read_jsonl::<LedgerRow>(&ws.ledger()).unwrap().len(), 2);
        let calls = std::fs::read_to_string(d.path().join("fx/calls-hk-rc-full")).unwrap();
        assert_eq!(calls.lines().count(), 1, "full output collected exactly once");

        // commit_row itself refuses a duplicate exp.
        let c = commit_row(&ws, r1.clone(), None).unwrap();
        assert!(!c.appended);
        assert_eq!(store::read_jsonl::<LedgerRow>(&ws.ledger()).unwrap().len(), 2);
    }

    /// A run mounting a public input nobody checked for the holdout is provisional: scored and
    /// banked, never champion, never a final pick, and its LB probe is queued. Once the input is
    /// scanned clean, the same input no longer blocks.
    #[test]
    fn an_unchecked_public_input_makes_a_run_provisional() {
        use crate::twins::tests::{lcg, write};
        let d = tempfile::tempdir().unwrap();
        let ws = Ws { slug: "lk".into(), root: d.path().join("ws") };
        for dd in [ws.split_dir(), ws.work_dir(), ws.raw_dir(), ws.jobs_dir(), ws.cards_dir(), ws.runs_dir()] {
            std::fs::create_dir_all(dd).unwrap();
        }
        let comp = Comp { slug: "lk".into(), competition: "comp-x".into(), metric: "auc".into(), id_col: "id".into(), target_cols: vec!["y".into()], approved: true, ..Default::default() };
        store::save_json(&ws.comp_json(), &comp).unwrap();
        store::save_json(&ws.state_json(), &State { phase: "explore".into(), ..Default::default() }).unwrap();
        let mut sd = 7u64;
        let y: Vec<u8> = (0..600).map(|_| (lcg(&mut sd) > 0.5) as u8).collect();
        let labels = ws.split_dir().join("holdout_labels.csv");
        write(&labels, "id", "y", &y.iter().enumerate().map(|(i, l)| (format!("{i}"), format!("{l}"))).collect::<Vec<_>>());
        let input = PublicInput { reference: "bob/full-train-features".into(), kind: SourceKind::Dataset, notebook: "bob/nb".into() };
        let mut run = |exp: &str| -> LedgerRow {
            let out = ws.jobs_dir().join(exp).join("full").join("out");
            std::fs::create_dir_all(&out).unwrap();
            let hp = out.join("hk_holdout_preds.csv");
            write(&hp, "id", "y", &y.iter().enumerate().map(|(i, &l)| (format!("{i}"), format!("{}", l as f64 * 3.0 + lcg(&mut sd)))).collect::<Vec<_>>());
            write(&out.join("submission.csv"), "id", "y", &[("9000".to_string(), "0.5".to_string())]);
            let holdout = crate::rescore::rescore("auc", "id", &comp.target_cols, &hp, &labels).unwrap();
            let res: kernel::HkResult = serde_json::from_value(json!({"exp": exp, "mode": "full", "ok": true, "holdout_score": holdout, "pred_hash": store::sha256_hex(&std::fs::read(&hp).unwrap())})).unwrap();
            let kr = KernelRun { ok: true, result: None, error: String::new(), log_tail: String::new(), log_text: String::new(), kernel_ref: format!("u/{exp}"), out_dir: out, elapsed_s: 0.0 };
            let meta = ExpMeta { exp: exp.into(), idea: format!("idea {exp}"), started: Some(now()), public_inputs: vec![input.clone()], ..Default::default() };
            std::fs::create_dir_all(ws.exp_dir(exp)).unwrap();
            save_meta(&ws, &meta).unwrap();
            let row = finish(&ws, &comp, &meta, kr, res, holdout).unwrap();
            commit_row(&ws, row, None).unwrap().row
        };
        let r1 = run("e0001");
        assert_eq!(r1.status, ExpStatus::Scored);
        assert!(!r1.champion, "an unchecked input: never champion on its holdout");
        assert!(context::load_state(&ws).unwrap().champion.is_none());
        let p = crate::leakscan::provisional_all(&ws)["e0001"].clone();
        assert!(p.would_promote && p.state == "waiting" && p.reason.contains("not scanned"), "{p:?}");
        assert!(crate::leakscan::blocks_final(&ws, "e0001"));
        let card: serde_json::Value = store::load_json(&ws.cards_dir().join("e0001.json")).unwrap();
        assert!(card["leak"]["provisional"].as_str().unwrap().contains("bob/full-train-features"), "{card}");
        // Scanned clean: the input no longer blocks.
        let mut recs = std::collections::BTreeMap::new();
        recs.insert(input.reference.clone(), crate::leakscan::Rec { reference: input.reference.clone(), kind: SourceKind::Dataset, status: "done".into(), kref: "u/scan".into(), pushed_at: None, tries: 1, error: None, verdict: Some(crate::leakscan::Verdict::Clean), why: "no sign".into(), hits: vec![], opaque_share: 0.0, split_sha: None, provenance: None, provenance_checked: true, version: crate::leakscan::SCAN_VERSION });
        store::save_json(&ws.root.join("leakscan.json"), &recs).unwrap();
        let r2 = run("e0002");
        assert!(r2.champion, "a clean input: promoted as usual");
        assert!(!crate::leakscan::blocks_final(&ws, "e0002"));
        // Tainted with 100 of the 600 holdout rows inside: those rows leave the comparison (both
        // runs), the run is judged on the other 500 and is not provisional.
        let mut t = recs[&input.reference].clone();
        t.verdict = Some(crate::leakscan::Verdict::Tainted);
        t.hits = (0..100).map(|i| i.to_string()).collect();
        recs.insert(input.reference.clone(), t);
        store::save_json(&ws.root.join("leakscan.json"), &recs).unwrap();
        let r3 = run("e0003");
        let card: serde_json::Value = store::load_json(&ws.cards_dir().join("e0003.json")).unwrap();
        assert!(card["leak"]["masked"].as_str().unwrap().starts_with("100 of 600 holdout rows masked"), "{card}");
        assert!(card["leak"]["provisional"].is_null());
        assert!(!crate::leakscan::blocks_final(&ws, &r3.exp));
        // Tainted with 400 rows inside: too few clean rows left, provisional.
        let mut t = recs[&input.reference].clone();
        t.hits = (0..400).map(|i| i.to_string()).collect();
        recs.insert(input.reference.clone(), t);
        store::save_json(&ws.root.join("leakscan.json"), &recs).unwrap();
        let r4 = run("e0004");
        assert!(!r4.champion && crate::leakscan::blocks_final(&ws, "e0004"));
    }

    /// Integration: synthetic workspace + fake public corpus. A copied solution is refused by the
    /// provenance gate and an original one accepted; a public-twin candidate with the best holdout
    /// is banked but not promoted (and can't be a parent); a non-twin candidate is promoted.
    #[test]
    fn public_work_gates_end_to_end() {
        use crate::provenance::tests as pt;
        use crate::twins::tests::{lcg, write};
        let d = tempfile::tempdir().unwrap();
        let ws = Ws { slug: "pi".into(), root: d.path().join("ws") };
        for dd in [ws.split_dir(), ws.work_dir(), ws.raw_dir(), ws.jobs_dir(), ws.cards_dir(), ws.runs_dir()] {
            std::fs::create_dir_all(dd).unwrap();
        }
        let comp = Comp { slug: "pi".into(), competition: "comp-x".into(), metric: "auc".into(), id_col: "id".into(), target_cols: vec!["y".into()], approved: true, ..Default::default() };
        store::save_json(&ws.comp_json(), &comp).unwrap();
        store::save_json(&ws.state_json(), &State { phase: "explore".into(), ..Default::default() }).unwrap();
        pt::fake_corpus(&ws, now());

        // 1. Provenance gate: copy refused, original accepted.
        for (exp, code) in [("e0001", pt::ORIGINAL.to_string()), ("e0002", pt::ORIGINAL.replace("C=0.3", "C=0.5")), ("e0003", pt::ORIGINAL.replace("max_iter=500", "max_iter=800")), ("e0009", pt::copied_solution())] {
            std::fs::create_dir_all(ws.exp_dir(exp)).unwrap();
            std::fs::write(ws.exp_dir(exp).join("solution.py"), code).unwrap();
        }
        let r = provenance::check_detail(&ws, &ws.exp_dir("e0009").join("solution.py")).unwrap().expect("copy refused");
        assert!(r.message.contains("pub/titanic-lgbm-top"));
        assert!(provenance::check_detail(&ws, &ws.exp_dir("e0001").join("solution.py")).unwrap().is_none());
        // Idea texts that paste public code are refused at the gate.
        let pasted = IdeaDraft {
            text: "Port the feature block below into our pipeline".into(),
            mechanism: "df['FarePerPerson'] = df['Fare'] / df['FamilySize']\ndf['Age'] = df.groupby(['Pclass', 'Title'])['Age'].transform(lambda s: s.fillna(s.median()))\ndf['AgeBin'] = pd.cut(df['Age'], bins=[0, 12, 20, 40, 120], labels=False)".into(),
            test: "holdout gain above noise".into(),
            ..Default::default()
        };
        let rej = crate::ideas::add(&ws, pasted, IdeaSource::Strategist).unwrap().unwrap_err();
        assert!(rej.reason.contains("public code"), "{}", rej.reason);

        // 2. Holdout labels; a public submission; three candidates.
        let mut sd = 5u64;
        let n = 1500;
        let y: Vec<u8> = (0..n).map(|_| (lcg(&mut sd) > 0.5) as u8).collect();
        let labels = ws.split_dir().join("holdout_labels.csv");
        write(&labels, "id", "y", &y.iter().enumerate().map(|(i, l)| (format!("{i}"), format!("{l}"))).collect::<Vec<_>>());
        let public: Vec<f64> = (0..800).map(|_| lcg(&mut sd)).collect();
        let sub = crate::corpus::subs_dir(&ws).join("pub_titanic-lgbm-top.csv");
        std::fs::create_dir_all(crate::corpus::subs_dir(&ws)).unwrap();
        write(&sub, "id", "y", &public.iter().enumerate().map(|(i, v)| (format!("{}", 10_000 + i), format!("{v}"))).collect::<Vec<_>>());
        let mut idx = crate::corpus::index(&ws).unwrap();
        idx[0].sub_file = Some("pub_titanic-lgbm-top.csv".into());
        store::save_json(&crate::corpus::kernels_dir(&ws).join("index.json"), &idx).unwrap();

        let mut run = |exp: &str, strength: f64, test: Vec<f64>| -> Committed {
            let out = ws.jobs_dir().join(exp).join("full").join("out");
            std::fs::create_dir_all(&out).unwrap();
            let hp = out.join("hk_holdout_preds.csv");
            write(&hp, "id", "y", &y.iter().enumerate().map(|(i, &l)| (format!("{i}"), format!("{}", l as f64 * strength + lcg(&mut sd)))).collect::<Vec<_>>());
            write(&out.join("submission.csv"), "id", "y", &test.iter().enumerate().map(|(i, v)| (format!("{}", 10_000 + i), format!("{v}"))).collect::<Vec<_>>());
            let holdout = crate::rescore::rescore("auc", "id", &comp.target_cols, &hp, &labels).unwrap();
            let bytes = std::fs::read(&hp).unwrap();
            let res: kernel::HkResult = serde_json::from_value(json!({"exp": exp, "mode": "full", "ok": true, "holdout_score": holdout, "pred_hash": store::sha256_hex(&bytes)})).unwrap();
            let kr = KernelRun { ok: true, result: None, error: String::new(), log_tail: String::new(), log_text: String::new(), kernel_ref: format!("u/{exp}"), out_dir: out, elapsed_s: 0.0 };
            let meta = ExpMeta { exp: exp.into(), idea: format!("idea for {exp}"), started: Some(now()), ..Default::default() };
            let row = finish(&ws, &comp, &meta, kr, res, holdout).unwrap();
            commit_row(&ws, row, None).unwrap()
        };
        let mut s2 = 99u64;
        let indep = |s: &mut u64| (0..800).map(|_| lcg(s)).collect::<Vec<f64>>();
        let t1 = indep(&mut s2);
        let c1 = run("e0001", 0.4, t1);
        assert!(c1.row.champion && c1.row.family.as_deref().unwrap().starts_with("linear/"), "{:?}", c1.row.family);

        // The twin: much better holdout, test predictions a monotone copy of the public submission.
        let twin_test: Vec<f64> = public.iter().map(|v| v * 0.9 + 0.01).collect();
        let c2 = run("e0002", 1.6, twin_test);
        assert!(!c2.row.champion, "a public twin is never promoted");
        assert!(c2.row.banked, "but it is banked (with a flag)");
        assert!(crate::twins::is_twin(&ws, "e0002"));
        let card: serde_json::Value = store::load_json(&ws.cards_dir().join("e0002.json")).unwrap();
        assert_eq!(card["public_twin"]["class"], "twin", "{card}");
        assert_eq!(card["acceptance"]["accept"], true, "the bootstrap alone would have promoted it: {card}");
        assert_eq!(context::load_state(&ws).unwrap().champion.unwrap().exp, "e0001");
        assert!(crate::bank::kept(&ws).unwrap().iter().any(|b| b.exp == "e0002"));
        // It can't be a parent.
        let child = IdeaDraft { text: "tune the e0002 model".into(), mechanism: "more trees reduce the variance here".into(), test: "holdout gain above noise".into(), parent: Some("e0002".into()), ..Default::default() };
        let rej = crate::ideas::add(&ws, child, IdeaSource::Strategist).unwrap().unwrap_err();
        assert!(rej.reason.contains("public twin"), "{}", rej.reason);

        // A non-twin, clearly better candidate is promoted; blend value and family recorded.
        let t3 = indep(&mut s2);
        let c3 = run("e0003", 1.6, t3);
        assert!(c3.row.champion, "{:?}", c3.row);
        let a3 = crate::family::analysis_of(&ws, "e0003").unwrap().unwrap();
        assert_eq!(a3.twin.as_ref().unwrap().class, "clear");
        assert!(a3.blend_p.is_some() && a3.in_champion_family && a3.family_attempts >= 1, "{a3:?}");
        assert!(a3.required_p.unwrap() >= crate::accept::MIN_P_BETTER);
        let rows: Vec<LedgerRow> = store::read_jsonl(&ws.ledger()).unwrap();
        assert!(rows.iter().all(|r| r.family.is_some()));
    }

    #[test]
    fn job_spec_enforces_the_source_allowlist() {
        let d = tempfile::tempdir().unwrap();
        let ws = setup(d.path());
        let mut comp = ops::load_comp(&ws).unwrap();
        let ok = job_spec(&ws, &comp, "full", "print(1)".into()).unwrap();
        assert_eq!(ok.competition_sources, vec!["comp-x"]);
        let mut spec = ok.clone();
        spec.dataset_sources = vec!["someone/extra-data".into()];
        assert!(kjobs::check_sources(&spec, &comp.competition, &comp.allowed_sources).is_err());
        comp.allowed_sources.push(AllowedSource { reference: "someone/extra-data".into(), kind: SourceKind::Dataset, licence: "CC0".into(), note: String::new() });
        assert!(kjobs::check_sources(&spec, &comp.competition, &comp.allowed_sources).is_ok());
        // Kind must match: a dataset entry does not allow a kernel source of the same ref.
        spec.kernel_sources = vec!["someone/extra-data".into()];
        assert!(kjobs::check_sources(&spec, &comp.competition, &comp.allowed_sources).is_err());
        spec.kernel_sources.clear();
        spec.competition_sources.push("other-comp".into());
        assert!(kjobs::check_sources(&spec, &comp.competition, &comp.allowed_sources).is_err());
    }

    #[test]
    fn a_stale_meta_save_keeps_the_inputs_the_worker_declared() {
        let d = tempfile::tempdir().unwrap();
        let ws = Ws { slug: "pi".into(), root: d.path().to_path_buf() };
        let held = ExpMeta { exp: "e0001".into(), idea: "x".into(), ..Default::default() };
        save_meta(&ws, &held).unwrap();
        // The worker declares an input mid-run (server.rs experiment_submit)...
        let mut m = load_meta(&ws, "e0001").unwrap();
        let pi = PublicInput { reference: "o/pool".into(), kind: SourceKind::Dataset, notebook: String::new() };
        m.public_inputs.push(pi.clone());
        save_meta(&ws, &m).unwrap();
        // ...and the step then saves its copy from before the run (usage added).
        let mut stale = held.clone();
        stale.notes = "after the worker".into();
        save_meta(&ws, &stale).unwrap();
        let back = load_meta(&ws, "e0001").unwrap();
        assert_eq!(back.public_inputs, vec![pi.clone()], "the declared input survives");
        assert_eq!(back.notes, "after the worker");
        // And the lint sees it: the mount path is allowed for this experiment.
        let sol = ws.root.join("work").join("e0001");
        std::fs::create_dir_all(&sol).unwrap();
        std::fs::write(sol.join("solution.py"), "import pandas as pd\n\ndef fit(train, cfg):\n    return pd.read_parquet('/kaggle/input/pool/x.parquet')\n\ndef predict(model, test):\n    return test\n").unwrap();
        let r = crate::lint::lint_solution(&sol.join("solution.py"));
        assert!(!r.problems.iter().any(|p| p.contains("kaggle/input")), "{:?}", r.problems);
    }
}
