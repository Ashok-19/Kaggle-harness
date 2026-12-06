//! exact_objective competitions (docs/quantum-integration.md): the per-task bank, champion
//! pointers, the overall score computed on read, hidden audit salts, deterministic per-task
//! acceptance, harness-side verification (always in a Kaggle CPU verify kernel: local is light,
//! docs/adaptive-compute.md Part A), desktop zip assembly with the evaluator's file rules,
//! one-task-delta LB probes, public-artifact ingestion (`EnsembleAllowed`) and data_sha drift.
//!
//! Workspace files (all harness-only; workers see none of them):
//! - `evaluator/evaluator.py`  the pinned evaluator (sha in comp.json), `evaluator/objective_tool.py`
//! - `data/comp/`              slim desktop mirror: `sample_submission/*` only, ≤ the local mirror cap
//! - `bank_tasks.jsonl`        one row per verified artifact (latest per (task, sha256) wins)
//! - `champions.json`          per task: a pointer (sha256) into the bank
//! - `ledger_tasks.jsonl`      per-experiment per-task log-ratios (the ledger's extension)
//! - `artifacts/<task>/<sha>.zip`  local copies of verified artifacts (desktop tasks, small ones)
//! - `secrets/audit_salts.jsonl`   hidden audit salts (mode 600)
//! - `objective/state.json`    reference smoke costs, drift, last scored zip, probes
//! - `objective/zips/`         assembled submission zips (the last scored one is kept)
//! - `public/<name>/`          public notebook snapshots (code, version, licence) and artifacts

use crate::kjobs::{self, Accel, JobSpec, KStatus, Kaggle};
use crate::model::*;
use crate::ops;
use crate::paths::{self, Ws};
use crate::store;
use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Licence recorded for public notebooks: the Kaggle CLI exposes none, and Kaggle's default for
/// public notebooks is Apache 2.0 (compatible with the winners' Apache 2.0 duty).
pub const DEFAULT_LICENCE: &str = "kaggle-default (Apache-2.0)";
pub const LICENCE_NOTE: &str = "the Kaggle CLI exposes no notebook licence; Kaggle's default for public notebooks (Apache 2.0) is assumed; refused if the code or metadata states another licence";
pub const VERIFY_KERNEL_TIMEOUT: Duration = Duration::from_secs(6 * 3600);
/// Verifier processes in a Kaggle CPU verify kernel (a CPU session has 4 cores and ~30 GB RAM).
pub const KAGGLE_VERIFY_WORKERS: u32 = 4;

pub fn cfg(comp: &Comp) -> Result<&ObjectiveCfg> {
    comp.objective.as_ref().context("not an exact_objective competition (comp.json has no objective config)")
}

pub fn is_objective(comp: &Comp) -> bool {
    comp.scorer == ScorerType::ExactObjective && comp.objective.is_some()
}

// ---------------------------------------------------------------- paths

pub fn evaluator_dir(ws: &Ws) -> PathBuf {
    ws.root.join("evaluator")
}
pub fn evaluator_path(ws: &Ws) -> PathBuf {
    evaluator_dir(ws).join("evaluator.py")
}
pub fn data_dir(ws: &Ws) -> PathBuf {
    ws.root.join("data").join("comp")
}
pub fn obj_dir(ws: &Ws) -> PathBuf {
    ws.root.join("objective")
}
pub fn bank_path(ws: &Ws) -> PathBuf {
    ws.root.join("bank_tasks.jsonl")
}
pub fn champions_path(ws: &Ws) -> PathBuf {
    ws.root.join("champions.json")
}
pub fn ledger_tasks_path(ws: &Ws) -> PathBuf {
    ws.root.join("ledger_tasks.jsonl")
}
pub fn secrets_dir(ws: &Ws) -> PathBuf {
    ws.root.join("secrets")
}
fn salts_path(ws: &Ws) -> PathBuf {
    secrets_dir(ws).join("audit_salts.jsonl")
}
pub fn artifact_store(ws: &Ws, task: &str, sha: &str) -> PathBuf {
    ws.root.join("artifacts").join(task).join(format!("{sha}.zip"))
}
pub fn public_dir(ws: &Ws) -> PathBuf {
    ws.root.join("public")
}
fn state_path(ws: &Ws) -> PathBuf {
    obj_dir(ws).join("state.json")
}

/// The pinned evaluator's source; refuses a copy whose sha256 differs from comp.json.
pub fn evaluator_src(ws: &Ws, comp: &Comp) -> Result<String> {
    let o = cfg(comp)?;
    let src = std::fs::read_to_string(evaluator_path(ws)).with_context(|| format!("read {}", evaluator_path(ws).display()))?;
    let sha = crate::kernel::sha256_hex(&src);
    if sha != o.evaluator_sha {
        bail!("evaluator {} has sha {} but comp.json pins {}: refusing to score with it", evaluator_path(ws).display(), &sha[..12], &o.evaluator_sha[..12.min(o.evaluator_sha.len())]);
    }
    Ok(src)
}

/// The harness tool, written from the binary (harness code is pinned by the hk build itself).
pub fn tool_path(ws: &Ws) -> Result<PathBuf> {
    let p = evaluator_dir(ws).join("objective_tool.py");
    if std::fs::read_to_string(&p).ok().as_deref() != Some(crate::kernel::OBJECTIVE_TOOL) {
        paths::ensure_dir(&evaluator_dir(ws))?;
        std::fs::write(&p, crate::kernel::OBJECTIVE_TOOL)?;
    }
    Ok(p)
}

// ---------------------------------------------------------------- objective state

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Drift {
    /// The new data_sha, once measured.
    pub new_sha: Option<String>,
    pub since: Option<DateTime<Utc>>,
    pub reason: String,
    /// Tasks whose bank was re-verified under the new data.
    #[serde(default)]
    pub done_tasks: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ScoredZip {
    pub zip_sha256: String,
    pub path: String,
    pub tasks: BTreeMap<String, String>,
    pub expected: f64,
    #[serde(default)]
    pub lb: Option<f64>,
    pub gate: String,
    pub ts: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ObjState {
    /// Smoke cost of each task's reference artifact under the score salt.
    #[serde(default)]
    pub reference_smoke: BTreeMap<String, f64>,
    #[serde(default)]
    pub drift: Option<Drift>,
    /// The last zip Kaggle scored (kept on disk; one-task-delta probes are built from it).
    #[serde(default)]
    pub last_scored: Option<ScoredZip>,
    /// Probe gates opened and not yet scored or rejected.
    #[serde(default)]
    pub pending_probe: Option<ScoredZip>,
    /// `task:sha256` already probed (at most one probe per new task champion).
    #[serde(default)]
    pub probed: Vec<String>,
    #[serde(default)]
    pub last_ingest: Option<DateTime<Utc>>,
    #[serde(default)]
    pub last_drift_check: Option<DateTime<Utc>>,
    /// Public frontier tracker (public_track.rs): next pass, deferred passes in a row, and the
    /// best score a public title claims, with its ref.
    #[serde(default)]
    pub public_next: Option<DateTime<Utc>>,
    #[serde(default)]
    pub public_defers: u32,
    #[serde(default)]
    pub public_best: Option<(f64, String)>,
}

pub fn load_state(ws: &Ws) -> Result<ObjState> {
    let p = state_path(ws);
    if !p.exists() {
        return Ok(ObjState::default());
    }
    store::load_json(&p)
}

/// Write the whole state. Only for tests and fresh states: every change to a live state goes
/// through `update_state`, so concurrent writers (the tick, the background probe, the public
/// tracker, the CLI) never undo each other's fields (audit #3).
pub fn save_state(ws: &Ws, st: &ObjState) -> Result<()> {
    paths::ensure_dir(&obj_dir(ws))?;
    let _l = store::lock_exclusive(&state_path(ws))?;
    store::save_json(&state_path(ws), st)
}

/// Read-modify-write of the objective state under its file lock (never across an `.await`).
pub fn update_state<T>(ws: &Ws, f: impl FnOnce(&mut ObjState) -> T) -> Result<T> {
    paths::ensure_dir(&obj_dir(ws))?;
    let _l = store::lock_exclusive(&state_path(ws))?;
    let mut st = load_state(ws)?;
    let r = f(&mut st);
    store::save_json(&state_path(ws), &st)?;
    Ok(r)
}

// ---------------------------------------------------------------- hidden audit salts

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct AuditSalt {
    pub id: String,
    pub salt: String,
    pub ts: DateTime<Utc>,
    pub purpose: String,
}

fn secure_dir(p: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    paths::ensure_dir(p)?;
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o700))?;
    Ok(())
}

/// `n` fresh audit salts (64 hex chars each, never reused), stored in the harness home only.
pub fn fresh_salts(ws: &Ws, n: u32, purpose: &str) -> Result<Vec<AuditSalt>> {
    use std::os::unix::fs::PermissionsExt;
    secure_dir(&secrets_dir(ws))?;
    let mut out = vec![];
    for _ in 0..n {
        let salt = format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple());
        let id = format!("a{}", &store::sha256_hex(salt.as_bytes())[..10]);
        let s = AuditSalt { id, salt, ts: now(), purpose: purpose.into() };
        store::append_jsonl(&salts_path(ws), &s)?;
        out.push(s);
    }
    std::fs::set_permissions(salts_path(ws), std::fs::Permissions::from_mode(0o600))?;
    Ok(out)
}

pub fn all_salts(ws: &Ws) -> Result<Vec<AuditSalt>> {
    store::read_jsonl(&salts_path(ws))
}

// ---------------------------------------------------------------- per-task bank and champions

/// Every bank row, in file order.
pub fn bank_all(ws: &Ws) -> Result<Vec<TaskBankRec>> {
    store::read_jsonl(&bank_path(ws))
}

/// Latest row per (task, sha256), in order of first appearance.
pub fn bank_latest(ws: &Ws) -> Result<Vec<TaskBankRec>> {
    let mut order: Vec<(String, String)> = vec![];
    let mut m: BTreeMap<(String, String), TaskBankRec> = BTreeMap::new();
    for r in bank_all(ws)? {
        let k = (r.task.clone(), r.sha256.clone());
        if !m.contains_key(&k) {
            order.push(k.clone());
        }
        m.insert(k, r);
    }
    Ok(order.into_iter().filter_map(|k| m.remove(&k)).collect())
}

pub fn bank_find(ws: &Ws, task: &str, sha: &str) -> Result<Option<TaskBankRec>> {
    Ok(bank_latest(ws)?.into_iter().find(|r| r.task == task && r.sha256 == sha))
}

pub fn bank_add(ws: &Ws, rec: &TaskBankRec) -> Result<()> {
    store::append_jsonl(&bank_path(ws), rec)?;
    ops::event(ws, "task_banked", json!({"task": rec.task, "sha": &rec.sha256[..12.min(rec.sha256.len())], "source": rec.source.label(),
        "cost_score": rec.cost_score, "cost_audit_worst": rec.cost_audit_worst, "salts_passed": rec.salts_passed, "status": rec.status}))
}

pub fn champions(ws: &Ws) -> Result<BTreeMap<String, TaskChampion>> {
    let p = champions_path(ws);
    if !p.exists() {
        return Ok(BTreeMap::new());
    }
    store::load_json(&p)
}

/// The bank row a task's champion pointer resolves to (None = the reference is champion).
pub fn champion(ws: &Ws, task: &str) -> Result<Option<TaskBankRec>> {
    let Some(c) = champions(ws)?.get(task).cloned() else { return Ok(None) };
    bank_find(ws, task, &c.sha256)
}

/// Point a task's champion at a bank row.
pub fn promote(ws: &Ws, rec: &TaskBankRec, why: &str) -> Result<()> {
    let mut cs = champions(ws)?;
    let prev = cs.get(&rec.task).map(|c| c.sha256.clone());
    cs.insert(rec.task.clone(), TaskChampion { sha256: rec.sha256.clone(), since: now(), label: rec.source.label(), previous: prev.clone() });
    store::save_json(&champions_path(ws), &cs)?;
    // The champion carrier may need a new version (synced in the background, debounced).
    if let Err(e) = crate::carrier::mark_dirty(ws, &format!("promotion {} {}", rec.task, short(&rec.sha256))) {
        eprintln!("champion carrier: could not mark a sync: {e:#}");
    }
    ops::event(ws, "task_champion", json!({"task": rec.task, "sha": rec.sha256, "source": rec.source.label(), "cost_score": rec.cost_score,
        "cost_audit_worst": rec.cost_audit_worst, "previous": prev, "why": why}))
}

/// The bank row's `path` no longer serves its bytes (a public notebook deleted, made private or
/// replaced): a new row with `path_dead`, so the path is never attached or fetched again (the
/// champion carrier re-homes the bytes). Idempotent.
pub fn mark_path_dead(ws: &Ws, task: &str, sha: &str, why: &str) -> Result<bool> {
    let Some(r) = bank_find(ws, task, sha)? else { return Ok(false) };
    if r.path_dead.is_some() {
        return Ok(false);
    }
    let mut n = r.clone();
    n.ts = now();
    n.path_dead = Some(why.to_string());
    n.note = Some(format!("path dead: {why}"));
    store::append_jsonl(&bank_path(ws), &n)?;
    ops::event(ws, "champion_source_dead", json!({"task": task, "sha256": sha, "path": r.path, "why": why}))?;
    let _ = crate::carrier::mark_dirty(ws, &format!("source dead {task} {}", short(sha)));
    Ok(true)
}

/// An unsound experiment (failed audit): its artifacts are voided and any task champion it
/// holds goes back to the previous pointer (or the reference). Returns the tasks restored.
pub fn revoke_exp(ws: &Ws, exp: &str, why: &str) -> Result<Vec<String>> {
    let mut restored = vec![];
    for mut r in bank_latest(ws)?.into_iter().filter(|r| r.source.exp.as_deref() == Some(exp) && r.status == TaskBankStatus::Verified) {
        r.ts = now();
        r.status = TaskBankStatus::Void;
        r.note = Some(format!("void: {why}"));
        store::append_jsonl(&bank_path(ws), &r)?;
    }
    let mut cs = champions(ws)?;
    for (task, c) in cs.clone() {
        let held = bank_find(ws, &task, &c.sha256)?.map(|r| r.source.exp.as_deref() == Some(exp)).unwrap_or(false);
        if !held {
            continue;
        }
        match c.previous.as_ref().and_then(|p| bank_find(ws, &task, p).ok().flatten()).filter(|r| r.status == TaskBankStatus::Verified) {
            Some(p) => {
                cs.insert(task.clone(), TaskChampion { sha256: p.sha256.clone(), since: now(), label: p.source.label(), previous: None });
            }
            None => {
                cs.remove(&task);
            }
        }
        restored.push(task);
    }
    store::save_json(&champions_path(ws), &cs)?;
    if !restored.is_empty() {
        ops::event(ws, "task_champion_revoked", json!({"exp": exp, "tasks": restored, "why": why}))?;
    }
    Ok(restored)
}

/// One task's standing, computed from the champion pointer (or the reference).
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct TaskView {
    pub task: String,
    pub cost: f64,
    pub reference: f64,
    pub ratio: f64,
    pub label: String,
    pub sha256: Option<String>,
    pub salts_passed: u32,
}

/// The overall score: geomean over tasks of reference / champion cost (score salt). Computed on
/// read from the champion pointers; never stored.
pub fn overall(ws: &Ws, comp: &Comp) -> Result<(f64, Vec<TaskView>)> {
    let o = cfg(comp)?;
    let mut views = vec![];
    for t in &o.tasks {
        let reference = *o.reference_costs.get(t).with_context(|| format!("no reference cost for {t}"))?;
        let v = match champion(ws, t)?.filter(|r| r.status == TaskBankStatus::Verified) {
            Some(r) => TaskView { task: t.clone(), cost: r.cost_score, reference, ratio: reference / r.cost_score, label: r.source.label(), sha256: Some(r.sha256.clone()), salts_passed: r.salts_passed },
            None => TaskView { task: t.clone(), cost: reference, reference, ratio: 1.0, label: "reference".into(), sha256: None, salts_passed: 0 },
        };
        views.push(v);
    }
    Ok((geomean(&views.iter().map(|v| v.ratio).collect::<Vec<_>>()), views))
}

/// The first 12 chars of a hash (or all of a shorter string).
pub fn short(s: &str) -> &str {
    &s[..12.min(s.len())]
}

pub fn geomean(ratios: &[f64]) -> f64 {
    if ratios.is_empty() {
        return f64::NAN;
    }
    (ratios.iter().map(|r| r.ln()).sum::<f64>() / ratios.len() as f64).exp()
}

/// The overall score with `task` at `cost` instead of its champion.
pub fn overall_with(ws: &Ws, comp: &Comp, task: &str, cost: f64) -> Result<f64> {
    let (_, views) = overall(ws, comp)?;
    Ok(geomean(&views.iter().map(|v| if v.task == task { v.reference / cost } else { v.ratio }).collect::<Vec<_>>()))
}

// ---------------------------------------------------------------- verification results

/// One candidate's result from the verify tool (salts appear only by id).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct CandResult {
    pub id: String,
    pub task: String,
    pub ok: bool,
    #[serde(default)]
    pub error: Option<String>,
    /// "smoke" | "full" | "audit": how far it got.
    #[serde(default)]
    pub level: Option<String>,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub cost_smoke: Option<f64>,
    #[serde(default)]
    pub cost_score: Option<f64>,
    #[serde(default)]
    pub audit: Vec<Value>,
    #[serde(default)]
    pub salts_passed: u32,
    #[serde(default)]
    pub salts_total: u32,
    #[serde(default)]
    pub cost_audit_worst: Option<f64>,
    #[serde(default)]
    pub spread: Option<f64>,
    #[serde(default)]
    pub gate: Option<String>,
    #[serde(default)]
    pub details: Option<Value>,
    #[serde(default)]
    pub seconds: Option<f64>,
    #[serde(default)]
    pub champion_smoke: Option<f64>,
    /// Phase 1 of a sharded audit: this candidate would be audited (docs/speed-2.md).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pending_audit: bool,
    /// A duplicate artifact verified once: the id whose result this copies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub same_as: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct VerifyDoc {
    pub ok: bool,
    #[serde(default)]
    pub results: Vec<CandResult>,
    #[serde(default)]
    pub data_sha: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub seconds: Option<f64>,
    #[serde(default)]
    pub reference_smoke: BTreeMap<String, f64>,
    #[serde(default)]
    pub done: bool,
}

/// Deterministic per-task acceptance (docs/quantum-integration.md "Acceptance").
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct TaskAccept {
    pub accept: bool,
    pub detail: String,
    pub rel_gain: Option<f64>,
    pub champ_cost: f64,
}

/// Promote only if every audit salt passed at full shots, the worst-salt cost beats the
/// champion by more than `min_rel_gain` relative, and the gain exceeds the spread observed
/// across salts (the dqi rule; ~0 for the salt-independent tasks). Pure.
pub fn accept_task(o: &ObjectiveCfg, r: &CandResult, champ: Option<&TaskBankRec>, reference: f64) -> TaskAccept {
    let champ_cost = champ.map(|c| c.cost_audit_worst.unwrap_or(c.cost_score)).unwrap_or(reference);
    let no = |d: String| TaskAccept { accept: false, detail: d, rel_gain: None, champ_cost };
    if !r.ok || r.error.is_some() {
        return no(format!("not verified: {}", r.error.clone().unwrap_or_default()));
    }
    if r.level.as_deref() != Some("audit") {
        return no(format!("stopped at {}: {}", r.level.clone().unwrap_or_default(), r.gate.clone().unwrap_or_default()));
    }
    // A candidate is judged by the salt plan it ran with (an `audit_salts` change applies to the
    // next candidate), never below 8.
    let need = o.audit_salts.max(8).min(r.salts_total.max(8));
    if r.salts_total < need || r.salts_passed < r.salts_total {
        return no(format!("audit salts: {} of {} passed (need all of at least {need})", r.salts_passed, r.salts_total));
    }
    let Some(worst) = r.cost_audit_worst else { return no("no worst-salt cost".into()) };
    let rel = (champ_cost - worst) / champ_cost;
    let spread = r.spread.unwrap_or(0.0).max(0.0);
    let ok_gain = rel > o.min_rel_gain;
    let ok_spread = rel > spread;
    let accept = ok_gain && ok_spread;
    TaskAccept {
        accept,
        rel_gain: Some(rel),
        champ_cost,
        detail: format!(
            "worst-salt cost {worst:.10e} vs champion {champ_cost:.10e}: relative gain {rel:+.3e} (need > {:.0e}{}{})",
            o.min_rel_gain,
            if spread > 0.0 { format!(" and > salt spread {spread:.3e}") } else { String::new() },
            if accept { ": accept" } else { ": reject" }
        ),
    }
}

/// A bank row for a full-verified result (None for results that stopped at smoke or failed).
pub fn bank_rec(comp: &Comp, r: &CandResult, source: TaskSource, licence: &str, path: &str, bytes: u64, data_sha: Option<String>, attribution: Option<Value>) -> Option<TaskBankRec> {
    let o = comp.objective.as_ref()?;
    let cost = r.cost_score.filter(|_| r.ok && r.error.is_none())?;
    Some(TaskBankRec {
        ts: now(),
        task: r.task.clone(),
        source,
        sha256: r.sha256.clone()?,
        cost_score: cost,
        cost_smoke: r.cost_smoke,
        cost_audit_worst: r.cost_audit_worst,
        salts_passed: r.salts_passed,
        salts_total: r.salts_total,
        spread: r.spread,
        licence: licence.into(),
        path: path.into(),
        bytes,
        data_sha,
        evaluator_sha: o.evaluator_sha.clone(),
        status: TaskBankStatus::Verified,
        note: r.gate.clone(),
        attribution,
        local_only: false,
        carrier: None,
        path_dead: None,
    })
}

/// What a set of results did to the bank and the champions.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Applied {
    pub banked: Vec<String>,
    /// (task, sha, acceptance detail) of promotions.
    pub promoted: Vec<(String, String, String)>,
    pub decisions: Vec<Value>,
}

/// Bank every full-verified result and promote, per task, the best accepted one. `place` maps a
/// result id to (source, licence, path, bytes, attribution).
pub fn apply_results(ws: &Ws, comp: &Comp, doc: &VerifyDoc, place: &dyn Fn(&CandResult) -> Option<(TaskSource, String, String, u64, Option<Value>)>) -> Result<Applied> {
    let o = cfg(comp)?;
    let mut out = Applied::default();
    if let Some(ds) = &doc.data_sha {
        observe_data_sha(ws, comp, ds, "verify result")?;
    }
    let drifting = load_state(ws)?.drift.is_some();
    let mut best: BTreeMap<String, (TaskBankRec, TaskAccept)> = BTreeMap::new();
    for r in &doc.results {
        let champ = champion(ws, &r.task)?.filter(|c| c.status == TaskBankStatus::Verified);
        let reference = o.reference_costs.get(&r.task).copied().unwrap_or(f64::NAN);
        let acc = accept_task(o, r, champ.as_ref(), reference);
        out.decisions.push(json!({"id": r.id, "task": r.task, "level": r.level, "cost_smoke": r.cost_smoke, "cost_score": r.cost_score,
            "cost_audit_worst": r.cost_audit_worst, "salts": format!("{}/{}", r.salts_passed, r.salts_total), "spread": r.spread,
            "gate": r.gate, "error": r.error.as_ref().map(|e| store::tail(e, 600)), "acceptance": acc}));
        let Some((src, licence, path, bytes, attr)) = place(r) else { continue };
        let Some(mut rec) = bank_rec(comp, r, src, &licence, &path, bytes, doc.data_sha.clone(), attr) else { continue };
        // The same artifact verified again: keep one row unless this one went further.
        let known = bank_find(ws, &rec.task, &rec.sha256)?;
        if let Some(k) = &known {
            rec.carrier = k.carrier.clone();
        }
        let further = known.as_ref().map(|k| k.status != TaskBankStatus::Verified || rec.salts_passed > k.salts_passed || k.data_sha != rec.data_sha).unwrap_or(true);
        if further {
            bank_add(ws, &rec)?;
            out.banked.push(format!("{}:{}", rec.task, short(&rec.sha256)));
        }
        if acc.accept && !drifting {
            let better = best.get(&rec.task).map(|(b, _)| rec.cost_audit_worst < b.cost_audit_worst).unwrap_or(true);
            if better {
                best.insert(rec.task.clone(), (rec, acc));
            }
        }
    }
    for (task, (rec, acc)) in best {
        promote(ws, &rec, &acc.detail)?;
        out.promoted.push((task, rec.sha256.clone(), acc.detail.clone()));
    }
    Ok(out)
}

// ---------------------------------------------------------------- running the tool

/// Interpreter for harness-side tools (the resolved Python 3.13; `$HK_OBJ_PY` overrides).
pub fn python_for(_comp: &Comp) -> Result<PathBuf> {
    crate::py::python()
}

// ---------------------------------------------------------------- onboarding

/// Options of `hk comp new --scorer exact_objective`.
#[derive(Clone, Debug, Default)]
pub struct Onboard {
    pub evaluator: String,
    /// Kernel whose metadata carries the official metric's docker image.
    pub metric_kernel: Option<String>,
    /// Copy the data mirror from here instead of downloading it.
    pub mirror_from: Option<PathBuf>,
    pub no_mirror: bool,
    pub build_lanes: Option<u32>,
}

/// Facts `evaluator.py --describe` prints (no competition data needed).
#[derive(Clone, Debug, Default, Deserialize)]
pub struct Described {
    pub tasks: Vec<String>,
    pub reference_costs: BTreeMap<String, f64>,
    pub default_salt: String,
    #[serde(default)]
    pub layout: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub comp_markers: Vec<String>,
}

pub fn describe(evaluator_path: &Path) -> Result<Described> {
    let t0 = std::time::Instant::now();
    let out = crate::limits::job_command(crate::limits::JobClass::Ast, "python3", &["-I".into(), evaluator_path.to_string_lossy().into(), "--describe".into()])?.output()?;
    crate::limits::check_job(crate::limits::JobClass::Ast, "evaluator --describe", &out.status, t0.elapsed())?;
    if !out.status.success() {
        bail!("{} --describe failed: {}", evaluator_path.display(), String::from_utf8_lossy(&out.stderr));
    }
    Ok(serde_json::from_slice(&out.stdout)?)
}

/// Pin the evaluator (copy + sha), its tasks, reference costs and score salt, the metric's docker
/// image, the data mirror and its data_sha, and the competition file fingerprint.
pub async fn onboard(ws: &Ws, kg: Option<&Kaggle>, ob: &Onboard) -> Result<Vec<String>> {
    let mut comp = ops::load_comp(ws)?;
    let src = crate::kernel::builtin_evaluator(&ob.evaluator).with_context(|| format!("unknown evaluator {:?} (known: quantum)", ob.evaluator))?;
    paths::ensure_dir(&evaluator_dir(ws))?;
    std::fs::write(evaluator_path(ws), src)?;
    let d = describe(&evaluator_path(ws))?;
    let mut notes = vec![];
    let mut o = ObjectiveCfg {
        evaluator: ob.evaluator.clone(),
        evaluator_sha: crate::kernel::sha256_hex(src),
        tasks: d.tasks.clone(),
        reference_costs: d.reference_costs.clone(),
        score_salt: d.default_salt.clone(),
        layout: d.layout.clone(),
        comp_markers: d.comp_markers.clone(),
        ..serde_json::from_value(json!({"evaluator": "", "evaluator_sha": "", "tasks": [], "reference_costs": {}, "score_salt": ""}))?
    };
    if let Some(n) = ob.build_lanes {
        o.build_lanes = n.max(1);
    }
    comp.scorer = ScorerType::ExactObjective;
    comp.metric = "geomean_ratio".into();
    comp.direction = Direction::Max;
    comp.objective = Some(o);
    store::save_json(&ws.comp_json(), &comp)?;
    tool_path(ws)?;
    notes.push(format!("evaluator {} pinned (sha {}), tasks {}", ob.evaluator, &crate::kernel::sha256_hex(src)[..12], d.tasks.join(", ")));
    if let Some(kg) = kg {
        if let Some(mk) = ob.metric_kernel.as_deref() {
            match kg.kernel_pull_code(mk).await {
                Ok((_, meta)) => match meta.get("docker_image").and_then(|v| v.as_str()).filter(|s| s.contains("@sha256:")) {
                    Some(img) => {
                        comp.objective.as_mut().unwrap().docker_image = Some(img.into());
                        notes.push(format!("docker image pinned to the metric's {img}"));
                    }
                    None => notes.push(format!("{mk} has no digest-pinned docker_image; kernels use Kaggle's default image")),
                },
                Err(e) => notes.push(format!("could not read {mk}: {e:#}; docker image not pinned")),
            }
        }
        match kg.comp_files(&comp.competition).await {
            Ok(files) => comp.objective.as_mut().unwrap().files_fingerprint = Some(files_fingerprint(&files)),
            Err(e) => notes.push(format!("competition file listing unavailable: {e:#}")),
        }
        store::save_json(&ws.comp_json(), &comp)?;
    }
    if !ob.no_mirror {
        let msg = match (&ob.mirror_from, kg) {
            (Some(p), Some(k)) => mirror(ws, &comp, k, Some(p)).await?,
            (Some(p), None) => mirror(ws, &comp, &Kaggle::reader(), Some(p)).await?,
            (None, Some(k)) => mirror(ws, &comp, k, None).await?,
            (None, None) => "no mirror (no Kaggle client)".into(),
        };
        notes.push(msg);
        match local_data_sha(ws, &comp).await {
            Ok(sha) => {
                comp.objective.as_mut().unwrap().data_sha = Some(sha.clone());
                store::save_json(&ws.comp_json(), &comp)?;
                notes.push(format!("data_sha {} (desktop mirror)", &sha[..12]));
            }
            Err(e) => notes.push(format!("data_sha not measured: {e:#}")),
        }
    }
    std::fs::write(ws.mission_md(), ops::mission_md(&comp))?;
    save_state(ws, &ObjState::default())?;
    Ok(notes)
}

/// Run the objective tool as a local helper job (local is light). The job class comes from the
/// sub-command: `verify`/`extract` are refused before anything is spawned (they run in Kaggle
/// kernels); `sha`/`datasha` and `assemble` run in a budgeted helper scope (wall-clock, CPU
/// seconds, 1 core, RAM). A helper killed over its budget is an error naming the budget and the
/// Kaggle route, logged as `local_budget_exceeded`.
pub async fn run_tool(ws: &Ws, comp: &Comp, args: &[String]) -> Result<(bool, String)> {
    use crate::limits::JobClass;
    let cmd = args.first().map(|s| s.as_str()).unwrap_or("");
    let class = JobClass::of_tool(cmd).with_context(|| format!("unknown objective tool command {cmd:?}"))?;
    if class.never_local() {
        let why = crate::limits::refusal(class, cmd);
        ops::event(ws, "local_refused", json!({"tool": cmd, "class": class.name()}))?;
        bail!("{why}");
    }
    let py = std::env::var("HK_OBJ_PY").map(PathBuf::from).or_else(|_| python_for(comp))?;
    let tool = tool_path(ws)?;
    let mut full: Vec<String> = vec!["-I".into(), tool.to_string_lossy().into(), "--evaluator".into(), evaluator_path(ws).to_string_lossy().into()];
    full.extend(args.iter().cloned());
    let budget = crate::limits::load().map(|c| c.local).unwrap_or_default();
    let wall = budget.budget(class).map(|b| b.wall_s).unwrap_or(60);
    let _admitted = crate::adaptive::admit_helper(cmd).await;
    let mut cmd_ = crate::limits::job_command_async(class, &py.to_string_lossy(), &full)?;
    cmd_.current_dir(evaluator_dir(ws)).stdin(std::process::Stdio::null()).kill_on_drop(true);
    // The verifiers read nothing from the environment; keep it minimal.
    cmd_.env_remove("PYTHONPATH").env("PYTHONDONTWRITEBYTECODE", "1");
    let t0 = std::time::Instant::now();
    // RuntimeMaxSec ends the scope at the budget; this is the backstop for the spawn itself.
    let out = tokio::time::timeout(Duration::from_secs(wall + 15), cmd_.output()).await.with_context(|| format!("{cmd} exceeded the local {} budget ({wall} s wall-clock): run it in a kernel", class.name()))??;
    if let Err(e) = crate::limits::check_job(class, cmd, &out.status, t0.elapsed()) {
        ops::event(ws, "local_budget_exceeded", json!({"tool": cmd, "class": class.name(), "why": format!("{e:#}"), "seconds": t0.elapsed().as_secs_f64()}))?;
        return Err(e);
    }
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    Ok((out.status.success(), text))
}

/// Champion facts a verify plan needs per task (the reference when no artifact is champion).
pub fn champion_info(ws: &Ws, comp: &Comp, task: &str) -> Result<Value> {
    Ok(match champion(ws, task)?.filter(|c| c.status == TaskBankStatus::Verified) {
        Some(c) => json!({"cost_score": c.cost_score, "cost_smoke": c.cost_smoke, "source": c.source.label()}),
        None => {
            let st = load_state(ws)?;
            json!({"cost_score": cfg(comp)?.reference_costs.get(task), "cost_smoke": st.reference_smoke.get(task), "source": "reference"})
        }
    })
}

fn remember_reference_smoke(ws: &Ws, doc: &VerifyDoc) -> Result<()> {
    if doc.reference_smoke.is_empty() {
        return Ok(());
    }
    update_state(ws, |st| {
        for (t, c) in &doc.reference_smoke {
            if st.reference_smoke.get(t) != Some(c) {
                st.reference_smoke.insert(t.clone(), *c);
            }
        }
    })

}

/// Slug of a harness kernel for this workspace (`hk-<slug>-<what>`), within Kaggle's 50 chars.
/// A longer name keeps its first 41 characters plus 8 hex of the full name's hash, so names
/// that differ only at the end (shard indices, tasks) never collide (audit #18).
pub fn kernel_slug(ws: &Ws, what: &str) -> String {
    let full = format!("hk-{}-{}", ws.slug, what);
    if full.len() <= 50 {
        return full.trim_end_matches('-').to_string();
    }
    let head: String = full.chars().filter(|c| c.is_ascii()).take(41).collect();
    format!("{}-{}", head.trim_end_matches('-'), &store::sha256_hex(full.as_bytes())[..8])
}

/// A harness-owned objective kernel spec: pinned docker image, CPU, no internet.
pub fn harness_spec(ws: &Ws, comp: &Comp, kg: &Kaggle, what: &str, code: String, kernel_sources: Vec<String>, dataset_sources: Vec<String>, public: &[String]) -> Result<JobSpec> {
    let spec = spec_of(ws, comp, what, code, kernel_sources, dataset_sources)?;
    kjobs::check_sources_harness(&spec, &comp.competition, &comp.allowed_sources, kg.username(), &ws.slug, public)?;
    Ok(spec)
}

fn spec_of(ws: &Ws, comp: &Comp, what: &str, code: String, kernel_sources: Vec<String>, dataset_sources: Vec<String>) -> Result<JobSpec> {
    let o = cfg(comp)?;
    let slug = kernel_slug(ws, what);
    Ok(JobSpec {
        slug: slug.clone(),
        title: slug,
        code,
        competition_sources: vec![comp.competition.clone()],
        dataset_sources,
        kernel_sources,
        model_sources: vec![],
        accel: Accel::Cpu,
        internet: false,
        docker_image: o.docker_image.clone(),
    })
}

/// Config of a Kaggle verify kernel for build candidates of `exp` (dqi and other Kaggle tasks).
pub fn kaggle_verify_cfg(ws: &Ws, comp: &Comp, exp: &str, cands: &[BuildCand]) -> Result<(Value, Vec<String>)> {
    let o = cfg(comp)?;
    let st = load_state(ws)?;
    let mut list = vec![];
    let mut ids = vec![];
    for c in cands {
        let salts = fresh_salts(ws, o.audit_salts.max(8), &format!("kaggle verify {exp}:{}:{}", c.cand, c.task))?;
        ids.extend(salts.iter().map(|s| s.id.clone()));
        list.push(json!({"id": format!("{}:{}", c.cand, c.task), "task": c.task, "champion": champion_info(ws, comp, &c.task)?,
            "audit_salts": salts.iter().map(|s| json!({"id": s.id, "salt": s.salt})).collect::<Vec<_>>()}));
    }
    Ok((
        json!({"exp": exp, "build_exp": exp, "kit_sha": crate::kernel::build_kit_sha(), "evaluator_sha": o.evaluator_sha,
            "plan": {"score_salt": o.score_salt, "smoke_gate": o.smoke_gate, "min_rel_gain": o.min_rel_gain, "workers": KAGGLE_VERIFY_WORKERS, "candidates": list,
                     "reference_smoke": st.reference_smoke, "evaluator_sha": o.evaluator_sha}}),
        ids,
    ))
}

/// Phase 1 of a sharded audit (docs/speed-2.md): the verify kernel config with no salts and
/// `defer_audit`, so it stops after smoke, gate and full.
pub fn kaggle_verify_cfg_phase1(ws: &Ws, comp: &Comp, exp: &str, cands: &[BuildCand]) -> Result<Value> {
    let o = cfg(comp)?;
    let st = load_state(ws)?;
    let mut list = vec![];
    for c in cands {
        list.push(json!({"id": format!("{}:{}", c.cand, c.task), "task": c.task, "champion": champion_info(ws, comp, &c.task)?}));
    }
    Ok(json!({"exp": exp, "build_exp": exp, "kit_sha": crate::kernel::build_kit_sha(), "evaluator_sha": o.evaluator_sha,
        "plan": {"score_salt": o.score_salt, "smoke_gate": o.smoke_gate, "min_rel_gain": o.min_rel_gain, "workers": KAGGLE_VERIFY_WORKERS, "candidates": list,
                 "reference_smoke": st.reference_smoke, "evaluator_sha": o.evaluator_sha, "defer_audit": true}}))
}

/// One audit shard's kernel config: one candidate, `n` fresh salts, `audit_only`. Returns the
/// config and the salt ids (the values stay in the secrets store and the pushed script only).
pub fn kaggle_shard_cfg(ws: &Ws, comp: &Comp, exp: &str, cand_id: &str, task: &str, n: u32) -> Result<(Value, Vec<String>)> {
    let o = cfg(comp)?;
    let salts = fresh_salts(ws, n, &format!("audit shard {exp}:{cand_id}"))?;
    let ids: Vec<String> = salts.iter().map(|s| s.id.clone()).collect();
    Ok((
        json!({"exp": exp, "build_exp": exp, "kit_sha": crate::kernel::build_kit_sha(), "evaluator_sha": o.evaluator_sha,
            "plan": {"score_salt": o.score_salt, "workers": KAGGLE_VERIFY_WORKERS, "audit_only": true, "evaluator_sha": o.evaluator_sha,
                     "candidates": [{"id": cand_id, "task": task, "audit_salts": salts.iter().map(|s| json!({"id": s.id, "salt": s.salt})).collect::<Vec<_>>()}]}}),
        ids,
    ))
}

/// Merge an audited candidate's shards into its phase-1 result, by the kit's own audit rules:
/// level "audit"; salts_total = the planned count (a failed shard's salts count as errors);
/// spread over [full cost] + the passed salt costs; cost_audit_worst only when every salt
/// passed. Pure.
pub fn merge_audit(p1: &CandResult, shards: &[AuditShard]) -> CandResult {
    let mut r = p1.clone();
    r.pending_audit = false;
    r.level = Some("audit".into());
    let mut audit = vec![];
    for (i, s) in shards.iter().enumerate() {
        match &s.result {
            Some(entries) => audit.extend(entries.iter().cloned()),
            None => {
                let why = s.failed.clone().unwrap_or_else(|| "shard not run".into());
                for k in 0..s.n {
                    let id = s.salt_ids.get(k as usize).cloned().unwrap_or_else(|| format!("shard{i}-{k}"));
                    audit.push(json!({"id": id, "cost": Value::Null, "error": format!("audit shard failed: {why}")}));
                }
            }
        }
    }
    let total: u32 = shards.iter().map(|s| s.n).sum();
    let passed: Vec<f64> = audit.iter().filter(|a| a["error"].is_null()).filter_map(|a| a["cost"].as_f64()).collect();
    let mut costs: Vec<f64> = p1.cost_score.into_iter().collect();
    costs.extend(passed.iter().copied());
    r.salts_total = total;
    r.salts_passed = passed.len() as u32;
    r.audit = audit;
    let (mx, mn) = (costs.iter().cloned().fold(f64::MIN, f64::max), costs.iter().cloned().fold(f64::MAX, f64::min));
    r.spread = if costs.is_empty() { None } else { Some((mx - mn) / mn) };
    r.cost_audit_worst = (r.salts_passed == total && total > 0).then_some(mx);
    r
}

/// Parse a verify kernel's HK_RESULT components into a VerifyDoc (+ the public manifest).
pub fn doc_from_result(res: &crate::kernel::HkResult) -> (VerifyDoc, Option<Value>) {
    let comps = res.components.clone().unwrap_or(Value::Null);
    let results: Vec<CandResult> = serde_json::from_value(comps.get("results").cloned().unwrap_or(json!([]))).unwrap_or_default();
    let reference_smoke: BTreeMap<String, f64> = serde_json::from_value(comps.get("reference_smoke").cloned().unwrap_or(json!({}))).unwrap_or_default();
    let public = comps.get("public").cloned().filter(|v| !v.is_null());
    (
        VerifyDoc { ok: res.ok, results, data_sha: res.data_sha.clone(), error: res.error.clone(), seconds: res.runtime_s, reference_smoke, done: true },
        public,
    )
}

// ---------------------------------------------------------------- champion access (docs/champion-access.md)

/// Licences under which a champion's bytes may be shown to workers and build kernels (the
/// row's own licence and that of every origin it derives from).
pub const EXPOSABLE_LICENCES: &[&str] = &["own", DEFAULT_LICENCE];
/// All local champion views together (per view: `limits.local.artifact_mb`).
const CHAMPION_VIEWS_TOTAL_MB: u64 = 300;
const MB: u64 = 1024 * 1024;

/// Where a build kernel finds the champion's bytes: the workspace's champion carrier dataset
/// (preferred), our own build kernel's `hk_artifacts/<zip>`, or a public notebook's output
/// searched by sha (`@extract`).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ChampionAttach {
    pub task: String,
    pub sha256: String,
    pub owner: String,
    pub slug: String,
    /// `hk_artifacts/<zip>` or "@extract".
    pub file: String,
    pub public: bool,
    /// The experiment whose build output holds the zip (own builds; the manifest's `exp`).
    #[serde(default)]
    pub exp: Option<String>,
    /// `champion_info_public`: all the build child learns besides the files.
    #[serde(default)]
    pub info: Value,
    /// `owner/slug` is the workspace's champion carrier dataset (`carrier.rs`) and `file` the
    /// champion's zip in it: attached as a dataset source, found by manifest and sha.
    #[serde(default)]
    pub dataset: bool,
}

impl ChampionAttach {
    pub fn kref(&self) -> String {
        format!("{}/{}", self.owner, self.slug)
    }
}

/// An exposable task champion: its bank row, a local zip for the read-only view (or why not),
/// and the kernel attachment for build kernels (or why not).
#[derive(Clone, Debug)]
pub struct ChampionAccess {
    pub rec: TaskBankRec,
    pub local_zip: Option<PathBuf>,
    pub attach: Option<ChampionAttach>,
    pub why_local: Option<String>,
    pub why_kernel: Option<String>,
}

/// `<ws>/champion_view/<task>/<sha12>/`: harness-owned, bound read-only into workers.
pub fn champion_view_dir(ws: &Ws) -> PathBuf {
    ws.root.join("champion_view")
}

/// Failed champion resolutions in build kernels (`{ts, task, sha256, exp, kernel_ref, why}`).
pub fn champion_access_log(ws: &Ws) -> PathBuf {
    ws.root.join("champion_access.jsonl")
}

/// Drop harness-side paths (code snapshots) from an attribution, at any depth.
pub(crate) fn clean_attr(v: &Value) -> Value {
    match v {
        Value::Object(m) => Value::Object(m.iter().filter(|(k, _)| k.as_str() != "code_snapshot").map(|(k, v)| (k.clone(), clean_attr(v))).collect()),
        Value::Array(a) => Value::Array(a.iter().map(clean_attr).collect()),
        x => x.clone(),
    }
}

/// The public origins a bank row's bytes derive from: its own public source, then its
/// `attribution.derived_from` chain (so a writeup always reaches the public origin).
pub fn derived_chain(rec: &TaskBankRec) -> Vec<Value> {
    let mut v = vec![];
    if rec.source.kind == "public" {
        let mut a = rec.attribution.as_ref().map(clean_attr).unwrap_or_else(|| json!({}));
        if let Some(o) = a.as_object_mut() {
            o.remove("derived_from");
            o.entry("ref").or_insert(json!(rec.source.public_ref));
            o.entry("licence").or_insert(json!(rec.licence));
        }
        v.push(a);
    }
    if let Some(df) = rec.attribution.as_ref().and_then(|a| a.get("derived_from")).and_then(Value::as_array) {
        v.extend(df.iter().map(clean_attr));
    }
    v
}

/// What a worker or a build child may know about a champion: costs, source, licence,
/// attribution, files and where its source code is. Never a salt, a salt id or a harness path.
pub fn champion_info_public(ws: &Ws, rec: &TaskBankRec) -> Value {
    let (solution, matches, files) = match rec.source.kind.as_str() {
        "exp" => {
            let exp = rec.source.exp.clone().unwrap_or_default();
            let ob = crate::step::load_meta(ws, &exp).ok().and_then(|m| m.obj);
            let now_sha = std::fs::read(ws.exp_dir(&exp).join("solution.py")).ok().map(|b| store::sha256_hex(&b));
            let built = ob.as_ref().and_then(|o| o.solution_sha.clone());
            let matches = match (now_sha, built) {
                (Some(a), Some(b)) => Some(a == b),
                _ => None,
            };
            let files = ob.and_then(|o| o.candidates.into_iter().chain(o.known).find(|c| c.task == rec.task && c.sha256 == rec.sha256).map(|c| c.files));
            (json!(format!("{exp}/solution.py")), json!(matches), json!(files))
        }
        "public" => (json!(format!("kaggle_read {{\"kind\": \"kernel\", \"ref\": \"{}\"}}", rec.source.public_ref.clone().unwrap_or_default())), Value::Null, Value::Null),
        _ => (Value::Null, Value::Null, Value::Null),
    };
    json!({"task": rec.task, "sha256": rec.sha256, "cost_score": rec.cost_score, "cost_audit_worst": rec.cost_audit_worst,
        "source": rec.source.label(), "kind": rec.source.kind, "public_ref": rec.source.public_ref, "licence": rec.licence,
        "derived_from": derived_chain(rec), "files": files, "bytes": rec.bytes,
        "solution": solution, "solution_matches_build": matches})
}

/// `<owner>/hk-<slug>-eNNNN-build`: one of our build kernels (their scripts hold no secret).
pub(crate) fn is_build_kref(ws: &Ws, kref: &str) -> bool {
    regex::Regex::new(&format!(r"^[^/]+/hk-{}-e\d{{4,}}-build$", regex::escape(&ws.slug))).map(|r| r.is_match(kref)).unwrap_or(false)
}

/// The latest failed build-kernel resolution of these bytes from a source `of` accepts, after
/// `since` (the bank row, or the carrier version).
fn attach_failure(ws: &Ws, rec: &TaskBankRec, since: DateTime<Utc>, of: &dyn Fn(&str) -> bool) -> Option<String> {
    let rows: Vec<Value> = store::read_jsonl(&champion_access_log(ws)).ok()?;
    // "not attached" is Kaggle's side (no mount): not evidence that the bytes are gone.
    let f = rows.iter().rev().find(|r| {
        r["task"].as_str() == Some(rec.task.as_str()) && r["sha256"].as_str() == Some(rec.sha256.as_str()) && !r["why"].as_str().unwrap_or("").contains("not attached") && of(r["kernel_ref"].as_str().unwrap_or(""))
    })?;
    let ts: DateTime<Utc> = serde_json::from_value(f["ts"].clone()).ok()?;
    (ts > since).then(|| format!("a build at {} could not resolve these bytes ({}); not attached until a re-verify, ingest or carrier version re-homes the row", ts.format("%Y-%m-%d %H:%M"), f["why"].as_str().unwrap_or("?")))
}

fn champion_attach(ws: &Ws, rec: &TaskBankRec) -> (Option<ChampionAttach>, Option<String>) {
    let info = champion_info_public(ws, rec);
    // The carrier first: our own private dataset, holding exactly these bytes in a ready version.
    if let Some(h) = crate::carrier::held(ws, &rec.task, &rec.sha256) {
        let dref = h.dataset.clone();
        match attach_failure(ws, rec, h.since, &|k| k == dref) {
            Some(why) => return (None, Some(why)),
            None => {
                let (owner, slug) = h.owner_slug();
                return (Some(ChampionAttach { task: rec.task.clone(), sha256: rec.sha256.clone(), owner, slug, file: h.zip.clone(), public: false, exp: None, info, dataset: true }), None);
            }
        }
    }
    if rec.local_only {
        return (None, Some("held only locally: no Kaggle kernel serves these bytes (the champion carrier will)".into()));
    }
    if let Some(why) = &rec.path_dead {
        return (None, Some(format!("its source is gone ({why}); the champion carrier re-homes it at the next sync")));
    }
    if let Some(why) = attach_failure(ws, rec, rec.ts, &|k| !crate::kjobs::is_carrier_ref(k.split('/').next().unwrap_or(""), k)) {
        return (None, Some(why));
    }
    match rec.source.kind.as_str() {
        // Wherever the bank keeps a public row (an ingest kernel of ours holds audit salts in its
        // script), the build attaches the original public notebook and finds the bytes by sha.
        "public" => match rec.source.public_ref.as_deref().and_then(|p| p.split_once('/')) {
            Some((owner, slug)) => (Some(ChampionAttach { task: rec.task.clone(), sha256: rec.sha256.clone(), owner: owner.into(), slug: slug.into(), file: "@extract".into(), public: true, exp: None, info, dataset: false }), None),
            None => (None, Some("public row without a public notebook ref".into())),
        },
        "exp" => {
            let path = if rec.path.starts_with("kaggle:") { Some(rec.path.clone()) } else { kaggle_origin(ws, rec) };
            let Some((kref, file)) = path.as_deref().and_then(|p| p.strip_prefix("kaggle:")).and_then(|p| p.rsplit_once(':')) else {
                return (None, Some("no Kaggle kernel holds these bytes".into()));
            };
            if !is_build_kref(ws, kref) || !file.starts_with("hk_artifacts/") || file.contains("..") {
                return (None, Some(format!("held in {kref}, which is not one of our build kernels")));
            }
            let (owner, slug) = kref.split_once('/').unwrap_or(("", kref));
            (Some(ChampionAttach { task: rec.task.clone(), sha256: rec.sha256.clone(), owner: owner.into(), slug: slug.into(), file: file.into(), public: false, exp: rec.source.exp.clone(), info, dataset: false }), None)
        }
        k => (None, Some(format!("{k} rows are not attachable"))),
    }
}

/// The licence half of the exposure gate: the row's own licence and that of every origin it
/// derives from are exposable, and public bytes only when the policy is not ideas-only. Also
/// decides what the champion carrier may hold (build kernels read all of it).
pub fn exposable(comp: &Comp, rec: &TaskBankRec) -> std::result::Result<(), String> {
    if !EXPOSABLE_LICENCES.contains(&rec.licence.as_str()) {
        return Err(format!("licence {}: bytes not exposed", rec.licence));
    }
    let chain = derived_chain(rec);
    for a in &chain {
        if let Some(l) = a.get("licence").and_then(Value::as_str) {
            if !EXPOSABLE_LICENCES.contains(&l) {
                return Err(format!("derived from {} under licence {l}: bytes not exposed", a.get("ref").and_then(Value::as_str).unwrap_or("a public source")));
            }
        }
    }
    if !chain.is_empty() && crate::provenance::ideas_only(comp) {
        return Err("the public code policy is ideas-only: public bytes are not exposed".into());
    }
    Ok(())
}

/// The one place that decides whether a task champion's bytes may be exposed (local view, build
/// kernel, brief) and where they are. `Err(why)` = not exposable. Never downloads anything.
pub fn champion_access(ws: &Ws, comp: &Comp, task: &str) -> Result<std::result::Result<ChampionAccess, String>> {
    let Some(rec) = champion(ws, task)? else {
        return Ok(Err(format!("the reference is champion: hk.comp_path('sample_submission', ...) (task {task})")));
    };
    if rec.status != TaskBankStatus::Verified {
        return Ok(Err(format!("the champion {} is void until re-verified (data drift)", short(&rec.sha256))));
    }
    if let Err(why) = exposable(comp, &rec) {
        return Ok(Err(why));
    }
    let cap_mb = crate::limits::load().map(|c| c.local.artifact_mb).unwrap_or(100);
    let stored = artifact_store(ws, task, &rec.sha256);
    let local = if stored.is_file() {
        Some(stored)
    } else if !rec.path.starts_with("kaggle:") && Path::new(&rec.path).is_file() {
        Some(PathBuf::from(&rec.path))
    } else {
        None
    };
    // The bank's `bytes` is the zip size for ingested rows; the cap is on the extracted bytes
    // (gq's dqi: a 76 MB zip of 617 MB), read from the zip's central directory.
    let extracted = local.as_deref().and_then(zip_uncompressed_size).unwrap_or(rec.bytes);
    let (local_zip, why_local) = if rec.bytes.max(extracted) > cap_mb * MB {
        (None, Some(format!("{} MB extracted is over the local view cap of {cap_mb} MB", rec.bytes.max(extracted) / MB)))
    } else if local.is_none() {
        (None, Some("no local copy (the bytes are kept on Kaggle; nothing is downloaded for a view)".into()))
    } else {
        (local, None)
    };
    let (attach, why_kernel) = champion_attach(ws, &rec);
    Ok(Ok(ChampionAccess { rec, local_zip, attach, why_local, why_kernel }))
}

/// Sum of the uncompressed sizes in a zip's central directory (zip64 included), without
/// extracting anything. None if it is not a readable zip.
pub fn zip_uncompressed_size(p: &Path) -> Option<u64> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(p).ok()?;
    let len = f.metadata().ok()?.len();
    let tail_len = len.min(22 + 65535 + 20);
    f.seek(SeekFrom::Start(len - tail_len)).ok()?;
    let mut tail = vec![0u8; tail_len as usize];
    f.read_exact(&mut tail).ok()?;
    let u16le = |b: &[u8], i: usize| u16::from_le_bytes([b[i], b[i + 1]]) as u64;
    let u32le = |b: &[u8], i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap()) as u64;
    let u64le = |b: &[u8], i: usize| u64::from_le_bytes(b[i..i + 8].try_into().unwrap());
    let e = (0..=tail.len().checked_sub(22)?).rev().find(|&i| tail[i..i + 4] == [0x50, 0x4b, 0x05, 0x06])?;
    let (mut count, mut cd_size, mut cd_off) = (u16le(&tail, e + 10), u32le(&tail, e + 12), u32le(&tail, e + 16));
    if (count == 0xFFFF || cd_off == 0xFFFF_FFFF || cd_size == 0xFFFF_FFFF) && e >= 20 && tail[e - 20..e - 16] == [0x50, 0x4b, 0x06, 0x07] {
        let z64 = u64le(&tail, e - 12);
        let mut r = [0u8; 56];
        f.seek(SeekFrom::Start(z64)).ok()?;
        f.read_exact(&mut r).ok()?;
        if r[..4] != [0x50, 0x4b, 0x06, 0x06] {
            return None;
        }
        (count, cd_size, cd_off) = (u64le(&r, 32), u64le(&r, 40), u64le(&r, 48));
    }
    if cd_size > 64 * MB || cd_off + cd_size > len {
        return None;
    }
    let mut cd = vec![0u8; cd_size as usize];
    f.seek(SeekFrom::Start(cd_off)).ok()?;
    f.read_exact(&mut cd).ok()?;
    let (mut i, mut total) = (0usize, 0u64);
    for _ in 0..count {
        if i + 46 > cd.len() || cd[i..i + 4] != [0x50, 0x4b, 0x01, 0x02] {
            return None;
        }
        let (n, x, c) = (u16le(&cd, i + 28) as usize, u16le(&cd, i + 30) as usize, u16le(&cd, i + 32) as usize);
        let mut size = u32le(&cd, i + 24);
        if size == 0xFFFF_FFFF {
            // zip64 extra field (id 1): the uncompressed size comes first.
            let (mut j, end) = (i + 46 + n, (i + 46 + n + x).min(cd.len()));
            size = u64::MAX;
            while j + 4 <= end {
                let (id, l) = (u16le(&cd, j), u16le(&cd, j + 2) as usize);
                if id == 1 && j + 12 <= end {
                    size = u64le(&cd, j + 4);
                    break;
                }
                j += 4 + l;
            }
        }
        total = total.saturating_add(size);
        i += 46 + n + x + c;
    }
    Some(total)
}

/// Champion shas of experiments still running (their views survive GC).
fn in_flight_bases(ws: &Ws) -> Vec<(String, String)> {
    let mut v = vec![];
    for e in std::fs::read_dir(ws.jobs_dir()).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if !name.starts_with('e') || !e.path().join("meta.json").exists() {
            continue;
        }
        let Some(ob) = crate::step::load_meta(ws, &name).ok().and_then(|m| m.obj) else { continue };
        if !matches!(ob.stage.as_str(), "worker" | "build" | "verify") {
            continue;
        }
        if let Some(b) = &ob.champion_base {
            if let (Some(t), Some(s)) = (b["task"].as_str(), b["sha256"].as_str()) {
                v.push((t.to_string(), s.to_string()));
            }
        }
    }
    v
}

/// Unpack one view (sha-checked by the tool) into a temp dir, then rename it into place.
async fn build_view(ws: &Ws, comp: &Comp, acc: &ChampionAccess, zip: &Path, dest: &Path, max_bytes: u64, info: &Value) -> std::result::Result<Value, String> {
    let rec = &acc.rec;
    let parent = dest.parent().ok_or("no parent")?;
    paths::ensure_dir(parent).map_err(|e| format!("{e:#}"))?;
    let nonce = format!("{}-{}", std::process::id(), Utc::now().timestamp_nanos_opt().unwrap_or(0));
    let tmp = parent.join(format!(".{}.tmp-{nonce}", short(&rec.sha256)));
    let args: Vec<String> = vec!["unpack".into(), zip.to_string_lossy().into(), rec.task.clone(), tmp.to_string_lossy().into(), format!("--max-bytes={max_bytes}")];
    let r = run_tool(ws, comp, &args).await;
    let fail = |why: String| {
        let _ = std::fs::remove_dir_all(&tmp);
        Err(why)
    };
    let (ok, text) = match r {
        Ok(x) => x,
        Err(e) => return fail(format!("the local view could not be built: {e:#}")),
    };
    let got: Option<Value> = text.lines().rev().find_map(|l| serde_json::from_str::<Value>(l.trim()).ok()).filter(|v| v.get("sha256").is_some());
    let Some(got) = got.filter(|_| ok) else {
        return fail(format!("the local view could not be built: {}", store::tail(&text, 300)));
    };
    if got["sha256"].as_str() != Some(rec.sha256.as_str()) {
        let _ = ops::event(ws, "champion_view_mismatch", json!({"task": rec.task, "want": rec.sha256, "got": got["sha256"], "zip": zip}));
        return fail("local copy does not match the bank".into());
    }
    let mut v = info.clone();
    v["files"] = got["files"].clone();
    v["bytes"] = got["bytes"].clone();
    if let Err(e) = store::save_json(&tmp.join("champion.json"), &v) {
        return fail(format!("{e:#}"));
    }
    if dest.exists() {
        // Another worker start built the same view meanwhile.
        let _ = std::fs::remove_dir_all(&tmp);
    } else if let Err(e) = std::fs::rename(&tmp, dest) {
        return fail(format!("{e:#}"));
    }
    Ok(v)
}

/// Read-only champion views for every task whose champion is exposable and held locally (built
/// once per sha, never downloaded), plus GC of views no longer needed (current champions and
/// the bases of running experiments stay). Returns `{task: {dir, info}}` or `{dir: null, why}`
/// for `_sample/hk_config.json` → `champions` (what `hk.champion_path` reads). Never fails on a
/// single task: a broken view is a `why`.
pub async fn install_champion_views(ws: &Ws, comp: &Comp) -> Result<BTreeMap<String, Value>> {
    let o = cfg(comp)?;
    let root = champion_view_dir(ws);
    let cap = crate::limits::load().map(|c| c.local.artifact_mb).unwrap_or(100) * MB;
    let mut out = BTreeMap::new();
    let mut keep: Vec<PathBuf> = vec![];
    let mut total = 0u64;
    for t in &o.tasks {
        let acc = match champion_access(ws, comp, t)? {
            Ok(a) => a,
            Err(why) => {
                out.insert(t.clone(), json!({"dir": null, "why": why}));
                continue;
            }
        };
        let info = champion_info_public(ws, &acc.rec);
        let kernel_note = if acc.attach.is_some() { "; available inside build()" } else { "" };
        let dest = root.join(t).join(short(&acc.rec.sha256));
        let cached = store::load_json::<Value>(&dest.join("champion.json")).ok().filter(|v| v["sha256"].as_str() == Some(acc.rec.sha256.as_str()));
        let zip = match (&acc.local_zip, &cached) {
            (Some(z), _) => z.clone(),
            (None, Some(_)) => PathBuf::new(), // built earlier: the view no longer needs the zip
            (None, None) => {
                out.insert(t.clone(), json!({"dir": null, "why": format!("locally unavailable ({}){kernel_note}", acc.why_local.clone().unwrap_or_default()), "info": info}));
                continue;
            }
        };
        let view = match cached {
            Some(c) => {
                // Refresh the facts (solution_matches_build changes); the files stay.
                let mut v = info.clone();
                v["files"] = c["files"].clone();
                v["bytes"] = c["bytes"].clone();
                if v != c {
                    let _ = store::save_json(&dest.join("champion.json"), &v);
                }
                Ok(v)
            }
            None if total + acc.rec.bytes > CHAMPION_VIEWS_TOTAL_MB * MB => Err(format!("locally unavailable (all champion views together would exceed {CHAMPION_VIEWS_TOTAL_MB} MB)")),
            None => build_view(ws, comp, &acc, &zip, &dest, cap, &info).await,
        };
        match view {
            Ok(v) => {
                total += v["bytes"].as_u64().unwrap_or(0);
                keep.push(dest.clone());
                out.insert(t.clone(), json!({"dir": dest, "info": v}));
            }
            Err(why) => {
                out.insert(t.clone(), json!({"dir": null, "why": format!("{why}{kernel_note}"), "info": info}));
            }
        }
    }
    for (t, s) in in_flight_bases(ws) {
        keep.push(root.join(t).join(short(&s)));
    }
    gc_views(&root, &keep);
    Ok(out)
}

fn gc_views(root: &Path, keep: &[PathBuf]) {
    let stale = std::time::Duration::from_secs(3600);
    for t in std::fs::read_dir(root).into_iter().flatten().flatten() {
        for v in std::fs::read_dir(t.path()).into_iter().flatten().flatten() {
            let p = v.path();
            if keep.contains(&p) {
                continue;
            }
            // A temp dir of a view being built right now is left alone.
            let young = v.metadata().and_then(|m| m.modified()).ok().and_then(|m| m.elapsed().ok()).map(|a| a < stale).unwrap_or(true);
            if v.file_name().to_string_lossy().starts_with('.') && young {
                continue;
            }
            let _ = std::fs::remove_dir_all(&p);
        }
    }
}

/// A build kernel spec: like `harness_spec`, but its sources pass `kjobs::check_build_sources`
/// (only our own build kernels, the champion's public notebook and the champion carrier).
pub fn build_spec(ws: &Ws, comp: &Comp, kg: &Kaggle, what: &str, code: String, kernel_sources: Vec<String>, dataset_sources: Vec<String>, public: &[String]) -> Result<JobSpec> {
    let spec = spec_of(ws, comp, what, code, kernel_sources, dataset_sources)?;
    kjobs::check_build_sources(&spec, &comp.competition, &comp.allowed_sources, kg.username(), &ws.slug, public)?;
    Ok(spec)
}

/// Keys of a verify, ingest or re-verify kernel config that pin the competition data lookup:
/// the competition mount is preferred and attached outputs are never taken for it
/// (`objective_tool.guard_comp_dir`).
pub fn guard_verify_cfg(cfgv: &mut Value, comp: &Comp, sources: &[String]) {
    cfgv["competition"] = json!(comp.competition);
    cfgv["comp_markers"] = json!(comp.objective.as_ref().map(|o| o.comp_markers.clone()).unwrap_or_default());
    cfgv["source_refs"] = json!(sources);
}

// ---------------------------------------------------------------- data_sha drift

/// A data_sha seen in a verification. A change voids the bank (re-verified automatically) and
/// blocks LB probes until done.
pub fn observe_data_sha(ws: &Ws, comp: &Comp, seen: &str, origin: &str) -> Result<bool> {
    let o = cfg(comp)?;
    let Some(pinned) = o.data_sha.clone() else {
        // First measurement pins it.
        let mut c = comp.clone();
        if let Some(oo) = c.objective.as_mut() {
            oo.data_sha = Some(seen.into());
        }
        store::save_json(&ws.comp_json(), &c)?;
        return Ok(false);
    };
    if pinned == seen {
        return Ok(false);
    }
    let mut st = load_state(ws)?;
    if st.drift.as_ref().and_then(|d| d.new_sha.as_deref()) == Some(seen) {
        return Ok(true);
    }
    mark_drift(ws, &mut st, Some(seen.to_string()), &format!("data_sha {} -> {} ({origin})", &pinned[..12.min(pinned.len())], &seen[..12.min(seen.len())]))?;
    Ok(true)
}

pub fn mark_drift(ws: &Ws, st: &mut ObjState, new_sha: Option<String>, reason: &str) -> Result<()> {
    st.drift = Some(Drift { new_sha, since: Some(now()), reason: reason.into(), done_tasks: vec![] });
    let d = st.drift.clone();
    update_state(ws, |cur| cur.drift = d)?;
    // Every banked cost is void until re-verified under the new data.
    for mut r in bank_latest(ws)?.into_iter().filter(|r| r.status == TaskBankStatus::Verified) {
        r.ts = now();
        r.status = TaskBankStatus::Void;
        r.note = Some(format!("void: {reason}"));
        store::append_jsonl(&bank_path(ws), &r)?;
    }
    ops::event(ws, "data_drift", json!({"reason": reason}))?;
    ops::notify(&format!("hk {}: competition data changed", ws.slug), &format!("{reason}. The per-task bank is void and is being re-verified; LB probes are blocked until that is done."));
    Ok(())
}

/// Fingerprint of the competition file listing (names, sizes, dates). Pure.
pub fn files_fingerprint(files: &[(String, u64, String)]) -> String {
    let mut v: Vec<String> = files.iter().map(|(n, s, d)| format!("{n}\t{s}\t{d}")).collect();
    v.sort();
    store::sha256_hex(v.join("\n").as_bytes())
}

/// Daily tripwire: a changed file listing re-mirrors the desktop data and re-measures data_sha.
pub async fn check_drift(ws: &Ws, comp: &Comp, kg: &Kaggle) -> Result<Option<String>> {
    let o = cfg(comp)?;
    update_state(ws, |st| st.last_drift_check = Some(now()))?;
    let files = kg.comp_files(&comp.competition).await?;
    let fp = files_fingerprint(&files);
    match &o.files_fingerprint {
        None => {
            let mut c = comp.clone();
            c.objective.as_mut().unwrap().files_fingerprint = Some(fp);
            store::save_json(&ws.comp_json(), &c)?;
            Ok(None)
        }
        Some(p) if *p == fp => Ok(None),
        Some(_) => {
            ops::event(ws, "data_listing_changed", json!({"files": files.len()}))?;
            mirror(ws, comp, kg, None).await?;
            let sha = local_data_sha(ws, comp).await?;
            let mut c = ops::load_comp(ws)?;
            c.objective.as_mut().unwrap().files_fingerprint = Some(fp);
            store::save_json(&ws.comp_json(), &c)?;
            let drift = observe_data_sha(ws, &c, &sha, "competition file listing changed")?;
            Ok(drift.then_some(sha))
        }
    }
}

pub async fn local_data_sha(ws: &Ws, comp: &Comp) -> Result<String> {
    let (ok, text) = run_tool(ws, comp, &["datasha".into(), data_dir(ws).to_string_lossy().into()]).await?;
    if !ok {
        bail!("datasha failed: {}", store::tail(&text, 800));
    }
    let v: Value = text.lines().rev().find_map(|l| serde_json::from_str(l).ok()).context("datasha printed no JSON")?;
    Ok(v["data_sha"].as_str().context("no data_sha")?.to_string())
}

/// Files the slim desktop mirror never holds (local is light). It keeps only what light local
/// jobs read: the top-level dirs the evaluator declares as the data root's markers
/// (`comp_markers`: for gq `sample_submission/` for reference artifacts in zip assembly and
/// `verifiers/` for workers' smoke checks and `data_sha`) plus the `kickmix/` simulator. Never the
/// 886 MB reference dqi circuit, documents, or a file over the local artifact cap. The whole
/// mirror is also held to `local.comp_mirror_total_mb`. Full verification reads the data in
/// Kaggle kernels through `competition_sources`.
pub fn mirror_skips(o: &ObjectiveCfg, name: &str, size: u64) -> bool {
    let cap = crate::limits::load().map(|c| c.local.artifact_mb).unwrap_or(100) * 1024 * 1024;
    let top = name.split('/').next().unwrap_or("");
    let keep_top = if o.comp_markers.is_empty() { top == "sample_submission" } else { o.comp_markers.iter().any(|m| m == top) || top == "kickmix" };
    !keep_top || !name.contains('/') || name == "sample_submission/dqi.kmb" || name.ends_with(".pdf") || size > cap
}

/// Build `data/comp/` (from a local copy, or from Kaggle one file at a time), without dqi.kmb.
pub async fn mirror(ws: &Ws, comp: &Comp, kg: &Kaggle, from: Option<&Path>) -> Result<String> {
    let dest = data_dir(ws);
    let tmp = ws.root.join("data").join(".mirror-tmp");
    let _ = std::fs::remove_dir_all(&tmp);
    paths::ensure_dir(&tmp)?;
    let mut n = 0u64;
    let mut bytes = 0u64;
    match from {
        Some(src) => {
            fn walk(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) {
                if let Ok(rd) = std::fs::read_dir(dir) {
                    for e in rd.flatten() {
                        let p = e.path();
                        if p.is_dir() {
                            walk(root, &p, out);
                        } else if p.is_file() {
                            out.push(p.strip_prefix(root).unwrap().to_path_buf());
                        }
                    }
                }
            }
            let mut rels = vec![];
            walk(src, src, &mut rels);
            let total_cap = crate::limits::load().map(|c| c.local.comp_mirror_total_mb).unwrap_or(200) * 1024 * 1024;
            for r in rels {
                let size = std::fs::metadata(src.join(&r))?.len();
                if mirror_skips(cfg(comp)?, &r.to_string_lossy(), size) {
                    continue;
                }
                if bytes + size > total_cap {
                    bail!("mirror refused: more than the local mirror cap of {} MB (local is light); kernels read the competition data through competition_sources", total_cap / (1024 * 1024));
                }
                let d = tmp.join(&r);
                paths::ensure_dir(d.parent().unwrap())?;
                std::fs::copy(src.join(&r), &d)?;
                n += 1;
                bytes += size;
            }
        }
        None => {
            let files: Vec<(String, u64, String)> = kg.comp_files(&comp.competition).await?.into_iter().filter(|(name, size, _)| !(mirror_skips(cfg(comp).unwrap(), name, *size) || name.contains("..") || name.starts_with('/'))).collect();
            // The listed total is checked before anything is downloaded.
            let total: u64 = files.iter().map(|f| f.1).sum();
            let total_cap = crate::limits::load().map(|c| c.local.comp_mirror_total_mb).unwrap_or(200) * 1024 * 1024;
            if total > total_cap {
                bail!("mirror refused: {:.0} MB of mirrored files is over the local mirror cap of {} MB (local is light); kernels read the competition data through competition_sources", total as f64 / 1048576.0, total_cap / (1024 * 1024));
            }
            for (name, size, _) in files {
                let d = tmp.join(&name);
                let parent = d.parent().unwrap().to_path_buf();
                kg.comp_download(&comp.competition, &name, &parent, size).await?;
                let base = Path::new(&name).file_name().unwrap().to_string_lossy().to_string();
                let zipped = parent.join(format!("{base}.zip"));
                if !d.exists() && zipped.exists() {
                    let t0 = std::time::Instant::now();
                    let st = crate::limits::job_command(crate::limits::JobClass::Assemble, "python3", &["-I".into(), "-c".into(), "import sys, zipfile; zipfile.ZipFile(sys.argv[1]).extractall(sys.argv[2])".into(), zipped.to_string_lossy().into(), parent.to_string_lossy().into()])?.status()?;
                    crate::limits::check_job(crate::limits::JobClass::Assemble, "unzip", &st, t0.elapsed())?;
                    if !st.success() {
                        bail!("could not unzip {}", zipped.display());
                    }
                    let _ = std::fs::remove_file(&zipped);
                }
                if !d.exists() {
                    bail!("download of {name} produced no file");
                }
                n += 1;
                bytes += size;
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dest);
    paths::ensure_dir(dest.parent().unwrap())?;
    std::fs::rename(&tmp, &dest)?;
    ops::event(ws, "data_mirror", json!({"files": n, "bytes": bytes, "from": from.map(|p| p.display().to_string())}))?;
    Ok(format!("mirrored {n} files ({:.1} MB) into {} (slim mirror: no dqi.kmb, no other data)", bytes as f64 / 1e6, dest.display()))
}

/// Re-verify the bank after a data_sha change: per task, one Kaggle re-verify kernel attaching
/// the kernels that hold its artifacts (local is light: nothing is verified on the desktop).
/// Rows held only locally (`local_only`, or a path no migration could point at a kernel) are
/// never verified locally: they raise one user gate per task instead. The probe block lifts
/// when every task is done.
pub async fn reverify_bank(ws: &Ws, comp: &Comp, kg: Option<&Kaggle>) -> Result<String> {
    let o = cfg(comp)?;
    let Some(drift) = load_state(ws)?.drift else { return Ok("no data drift".into()) };
    // Old local-only rows first get their Kaggle origin back (idempotent).
    rebase_bank_paths(ws)?;
    let void: Vec<TaskBankRec> = bank_latest(ws)?.into_iter().filter(|r| r.status == TaskBankStatus::Void).collect();
    let mut notes = vec![];
    for task in &o.tasks {
        if drift.done_tasks.contains(task) {
            continue;
        }
        let all: Vec<&TaskBankRec> = void.iter().filter(|r| &r.task == task).collect();
        // On Kaggle: in the champion carrier, or in a kernel output whose path is still alive.
        let (recs, local): (Vec<&TaskBankRec>, Vec<&TaskBankRec>) = all
            .into_iter()
            .partition(|r| !r.local_only && (crate::carrier::held(ws, &r.task, &r.sha256).is_some() || (r.path.starts_with("kaggle:") && r.path_dead.is_none())));
        if !local.is_empty() {
            let open = ops::gates(ws)?.values().any(|g| g.kind == "local_only_drift" && g.status == GateStatus::Open && g.data["task"] == json!(task));
            if !open {
                let shas: Vec<String> = local.iter().map(|r| r.sha256.clone()).collect();
                let g = ops::open_gate(ws, "local_only_drift", &format!("{task}: {} banked artifact(s) are held only on this machine and cannot be re-verified on Kaggle after the data change; approve to leave them void", shas.len()), json!({"task": task, "shas": shas}))?;
                notes.push(format!("{task}: {} local-only artifact(s): user gate {g} (never verified locally)", local.len()));
            }
        }
        if recs.is_empty() {
            if local.is_empty() {
                update_state(ws, |st| {
                    if let Some(d) = st.drift.as_mut() {
                        if !d.done_tasks.contains(task) {
                            d.done_tasks.push(task.clone());
                        }
                    }
                })?;
            }
            continue;
        }
        let pending = crate::step::pending_latest(ws)?.into_iter().any(|p| p.mode == "reverify" && p.status == PendingStatus::Pending && p.exp == format!("_reverify/{task}"));
        if !pending {
            if let Some(kg) = kg {
                let k = push_reverify_kernel(ws, comp, kg, task, &recs).await?;
                notes.push(format!("{task}: re-verify kernel {k} pushed for {} artifact(s)", recs.len()));
            } else {
                notes.push(format!("{task}: {} artifact(s) need a Kaggle re-verify kernel", recs.len()));
            }
        } else {
            notes.push(format!("{task}: re-verify kernel running"));
        }
    }
    let st = load_state(ws)?;
    let all_done = o.tasks.iter().all(|t| st.drift.as_ref().map(|d| d.done_tasks.contains(t)).unwrap_or(true));
    if all_done {
        if let Some(ns) = st.drift.as_ref().and_then(|d| d.new_sha.clone()) {
            let mut c = ops::load_comp(ws)?;
            c.objective.as_mut().unwrap().data_sha = Some(ns);
            store::save_json(&ws.comp_json(), &c)?;
        }
        update_state(ws, |st| st.drift = None)?;
        ops::event(ws, "data_drift_resolved", json!({"notes": notes}))?;
        notes.push("bank re-verified; LB probes unblocked".into());
    }
    Ok(notes.join("\n"))
}

/// The user acknowledged a `local_only_drift` gate: those rows stay void; the task counts as
/// re-verified once its kernel rows (if any) are done.
pub fn ack_local_only(ws: &Ws, g: &Gate) -> Result<()> {
    let task = g.data["task"].as_str().context("gate has no task")?.to_string();
    let kernel_pending = crate::step::pending_latest(ws)?.into_iter().any(|p| p.mode == "reverify" && p.status == PendingStatus::Pending && p.exp == format!("_reverify/{task}"));
    update_state(ws, |st| {
        if let Some(d) = st.drift.as_mut() {
            if !kernel_pending && !d.done_tasks.contains(&task) {
                d.done_tasks.push(task.clone());
            }
        }
    })?;
    ops::event(ws, "local_only_acknowledged", json!({"task": task, "gate": g.id}))?;
    Ok(())
}

// ---------------------------------------------------------------- local is light: migration

/// Where a bank row's bytes live on Kaggle, from its source (None = no known kernel serves them).
/// Own experiments: the build kernel's `hk_artifacts/<zip>` (the zip name from the experiment's
/// meta). Public artifacts: an ingest kernel of ours that extracted the task from the same
/// public source (`hk_artifacts/<label>/<task>.zip`), else the public kernel itself, extracted
/// in the re-verify kernel (`@extract`); the sha256 check happens there.
pub fn kaggle_origin(ws: &Ws, r: &TaskBankRec) -> Option<String> {
    match r.source.kind.as_str() {
        "exp" => {
            let exp = r.source.exp.as_deref()?;
            let cand = r.source.cand.as_deref()?;
            let kref = r.source.kernel_ref.clone().or_else(|| crate::step::load_meta(ws, exp).ok().and_then(|m| m.obj.and_then(|o| o.build_kref)))?;
            let zip = crate::step::load_meta(ws, exp)
                .ok()
                .and_then(|m| m.obj)
                .and_then(|o| o.candidates.into_iter().find(|c| c.cand == cand && c.task == r.task).map(|c| c.zip))
                .unwrap_or_else(|| format!("{}-{cand}.zip", r.task));
            Some(format!("kaggle:{kref}:hk_artifacts/{zip}"))
        }
        "public" => {
            let pref = r.source.public_ref.as_deref()?;
            if let Ok(rd) = std::fs::read_dir(ws.jobs_dir().join("_ingest")) {
                let mut names: Vec<_> = rd.flatten().map(|e| e.path()).collect();
                names.sort();
                for d in names {
                    let Ok(info) = store::load_json::<Value>(&d.join("sources.json")) else { continue };
                    let Some(k) = info["kernel_ref"].as_str() else { continue };
                    let has_task = info["tasks"].as_array().map(|a| a.iter().any(|t| t.as_str() == Some(r.task.as_str()))).unwrap_or(false);
                    let label = info["sources"].as_array().and_then(|a| a.iter().find(|s| s["kref"].as_str() == Some(pref))).and_then(|s| s["label"].as_str());
                    if let (true, Some(label)) = (has_task, label) {
                        return Some(format!("kaggle:{k}:hk_artifacts/{label}/{}.zip", r.task));
                    }
                }
            }
            Some(format!("kaggle:{pref}:@extract"))
        }
        _ => None,
    }
}

/// Point bank rows held only on the desktop back at the Kaggle kernels they came from (a new
/// row per artifact, same bytes and costs; the local copy in `artifacts/` stays for zip
/// assembly). Rows with no Kaggle origin become `local_only`. Idempotent. Returns the changes.
pub fn rebase_bank_paths(ws: &Ws) -> Result<Vec<String>> {
    let mut changed = vec![];
    for r in bank_latest(ws)? {
        if r.path.starts_with("kaggle:") || r.local_only {
            continue;
        }
        let mut n = r.clone();
        n.ts = now();
        match kaggle_origin(ws, &r) {
            Some(path) => {
                // Keep the local copy where `local_artifact` looks for it first.
                let keep = artifact_store(ws, &r.task, &r.sha256);
                if !keep.exists() && Path::new(&r.path).is_file() {
                    paths::ensure_dir(keep.parent().unwrap())?;
                    std::fs::copy(&r.path, &keep)?;
                }
                n.note = Some(format!("rebased from {} (local is light)", r.path));
                changed.push(format!("{} {}: {} -> {}", r.task, short(&r.sha256), r.path, path));
                n.path = path;
            }
            None => {
                n.local_only = true;
                n.note = Some("local only: no Kaggle kernel holds these bytes".into());
                changed.push(format!("{} {}: local only", r.task, short(&r.sha256)));
            }
        }
        store::append_jsonl(&bank_path(ws), &n)?;
    }
    Ok(changed)
}

/// One-time migration to "local is light", run at serve start for every exact_objective
/// workspace (idempotent; logged as one `local_is_light_migration` event when it changed
/// anything): `desktop_tasks` becomes `[]` (every task is verified on Kaggle) and bank rows
/// held only locally are pointed back at their Kaggle kernels.
pub fn migrate_local_is_light(ws: &Ws) -> Result<Vec<String>> {
    let mut comp = ops::load_comp(ws)?;
    let Some(o) = comp.objective.as_mut() else { return Ok(vec![]) };
    let mut notes = vec![];
    if !o.desktop_tasks.is_empty() {
        notes.push(format!("desktop_tasks {:?} -> [] (verify runs in Kaggle CPU kernels)", o.desktop_tasks));
        o.desktop_tasks.clear();
        o.desktop_workers = None;
        store::save_json(&ws.comp_json(), &comp)?;
    }
    notes.extend(rebase_bank_paths(ws)?);
    if !notes.is_empty() {
        ops::event(ws, "local_is_light_migration", json!({"changes": notes}))?;
    }
    Ok(notes)
}

/// Push a Kaggle kernel that re-verifies a task's Kaggle-held bank artifacts under the new data.
pub async fn push_reverify_kernel(ws: &Ws, comp: &Comp, kg: &Kaggle, task: &str, recs: &[&TaskBankRec]) -> Result<String> {
    // From a tick a push never waits: no CPU session free means "busy" before any salts are
    // minted (a refused push would mint new ones every tick).
    if crate::daemon::in_tick() {
        let (_, used) = kg.gov().in_use();
        if used >= kg.gov().effective_cap(crate::sessions::Kind::Cpu, now()) {
            anyhow::bail!("re-verify of {task} waits for a free Kaggle CPU session: {}", crate::daemon::BUSY);
        }
    }
    let o = cfg(comp)?;
    let ev = evaluator_src(ws, comp)?;
    let mut arts = vec![];
    let mut sources: Vec<String> = vec![];
    let mut datasets: Vec<String> = vec![];
    let reference = json!({"cost_score": o.reference_costs.get(task), "cost_smoke": null, "source": "reference"});
    for r in recs {
        // The champion carrier first (our private dataset; the public source may be gone).
        if let Some(h) = crate::carrier::held(ws, &r.task, &r.sha256) {
            let (owner, slug) = h.owner_slug();
            let salts = fresh_salts(ws, o.audit_salts.max(8), &format!("reverify {task}:{}", short(&r.sha256)))?;
            arts.push(json!({"id": format!("rv:{}", r.sha256), "task": task, "owner": owner, "slug": slug, "file": h.zip, "dataset": true, "zip_sha256": h.zip_sha256, "sha256": r.sha256,
                "champion": reference, "audit_salts": salts.iter().map(|s| json!({"id": s.id, "salt": s.salt})).collect::<Vec<_>>()}));
            if !datasets.contains(&h.dataset) {
                datasets.push(h.dataset.clone());
            }
            continue;
        }
        if r.path_dead.is_some() {
            continue;
        }
        let Some(rest) = r.path.strip_prefix("kaggle:") else { continue };
        let Some((kref, file)) = rest.rsplit_once(':') else { continue };
        let (owner, slug) = kref.split_once('/').context("bad kernel ref")?;
        let salts = fresh_salts(ws, o.audit_salts.max(8), &format!("reverify {task}:{}", short(&r.sha256)))?;
        arts.push(json!({"id": format!("rv:{}", r.sha256), "task": task, "owner": owner, "slug": slug, "file": file, "sha256": r.sha256,
            "champion": reference, "audit_salts": salts.iter().map(|s| json!({"id": s.id, "salt": s.salt})).collect::<Vec<_>>()}));
        if !sources.contains(&kref.to_string()) {
            sources.push(kref.to_string());
        }
    }
    let st = load_state(ws)?;
    let mut cfgv = json!({"exp": format!("reverify-{task}"), "kit_sha": crate::kernel::build_kit_sha(), "evaluator_sha": o.evaluator_sha, "artifacts": arts,
        "plan": {"score_salt": o.score_salt, "smoke_gate": o.smoke_gate, "min_rel_gain": o.min_rel_gain, "workers": KAGGLE_VERIFY_WORKERS, "candidates": [], "reference_smoke": st.reference_smoke, "evaluator_sha": o.evaluator_sha}});
    let refs: Vec<String> = sources.iter().chain(&datasets).cloned().collect();
    guard_verify_cfg(&mut cfgv, comp, &refs);
    let code = crate::kernel::assemble_verify(&ev, &cfgv)?;
    // Public sources among them (ingested artifacts kept in an ingest kernel are ours).
    let public: Vec<String> = sources.iter().filter(|k| !k.starts_with(&format!("{}/hk-{}-", kg.username(), ws.slug))).cloned().collect();
    let spec = harness_spec(ws, comp, kg, &format!("reverify-{task}"), code, sources.clone(), datasets.clone(), &public)?;
    let job = ws.jobs_dir().join("_reverify").join(task);
    let k = kg.push_salted(&spec, &job.join("push"), VERIFY_KERNEL_TIMEOUT).await?;
    store::save_json(&job.join("reverify.json"), &json!({"kernel_ref": k, "shas": recs.iter().map(|r| r.sha256.clone()).collect::<Vec<_>>()}))?;
    store::append_jsonl(&crate::step::pending_path(ws), &PendingRec { ts: now(), exp: format!("_reverify/{task}"), mode: "reverify".into(), kernel_ref: k.clone(), idea_id: None, status: PendingStatus::Pending, ok: None, score: None, note: None, accel: None, timeout_s: None })?;
    ops::event(ws, "reverify_kernel", json!({"task": task, "kernel_ref": k, "artifacts": recs.len()}))?;
    Ok(k)
}

/// Collect a finished re-verify kernel: re-bank what passed, re-point the champion, mark the task done.
pub async fn collect_reverify(ws: &Ws, comp: &Comp, kg: &Kaggle, task: &str, block: bool) -> Result<Option<String>> {
    let o = cfg(comp)?;
    let job = ws.jobs_dir().join("_reverify").join(task);
    let info: Value = store::load_json(&job.join("reverify.json"))?;
    let kref = info["kernel_ref"].as_str().context("no kernel_ref")?.to_string();
    if !block && !kg.status(&kref).await?.is_terminal() {
        return Ok(None);
    }
    let out = job.join("out");
    let _ = std::fs::remove_dir_all(&out);
    let jo = kg.collect(&kref, &out, VERIFY_KERNEL_TIMEOUT, &["hk_verify.json"]).await?;
    let res = crate::kernel::parse_result(&jo.log_text).context("re-verify kernel printed no HK_RESULT")?;
    let mark = |ok: bool| store::append_jsonl(&crate::step::pending_path(ws), &PendingRec { ts: now(), exp: format!("_reverify/{task}"), mode: "reverify".into(), kernel_ref: kref.clone(), idea_id: None, status: PendingStatus::Done, ok: Some(ok), score: None, note: None, accel: None, timeout_s: None });
    if !res.ok {
        mark(false)?;
        bail!("re-verify kernel {kref} failed: {}", store::tail(&res.error.unwrap_or_default(), 1500));
    }
    let (doc, _) = doc_from_result(&res);
    if let Some(ds) = &doc.data_sha {
        update_state(ws, |st| {
            if let Some(d) = st.drift.as_mut() {
                d.new_sha.get_or_insert(ds.clone());
            }
        })?;
    }
    let void: BTreeMap<String, TaskBankRec> = bank_latest(ws)?.into_iter().filter(|r| r.task == task && r.status == TaskBankStatus::Void).map(|r| (r.sha256.clone(), r)).collect();
    let mut best: Option<TaskBankRec> = None;
    let mut n = 0;
    for r in &doc.results {
        let Some(old) = r.sha256.as_ref().and_then(|s| void.get(s)) else { continue };
        if let Some(mut rec) = bank_rec(comp, r, old.source.clone(), &old.licence, &old.path, old.bytes, doc.data_sha.clone(), old.attribution.clone()) {
            rec.carrier = old.carrier.clone();
            rec.path_dead = old.path_dead.clone();
            bank_add(ws, &rec)?;
            n += 1;
            if accept_task(o, r, None, o.reference_costs[task]).accept && best.as_ref().map(|b| rec.cost_audit_worst < b.cost_audit_worst).unwrap_or(true) {
                best = Some(rec);
            }
        }
    }
    match best {
        Some(b) => promote(ws, &b, "re-verified after a data_sha change")?,
        None => {
            let mut cs = champions(ws)?;
            cs.remove(task);
            store::save_json(&champions_path(ws), &cs)?;
        }
    }
    // Rows the kernel could not find, or whose bytes changed on Kaggle: local only from now on,
    // never re-verified locally; the user decides (gate).
    let skipped: Vec<(String, String)> = res
        .components
        .as_ref()
        .and_then(|c| c.get("skipped"))
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| Some((x["sha256"].as_str()?.to_string(), x["why"].as_str().unwrap_or("").to_string()))).collect())
        .unwrap_or_default();
    let mut local = vec![];
    for (sha, why) in &skipped {
        if let Some(old) = void.get(sha) {
            // A public notebook that no longer serves these bytes is never retried; the carrier
            // re-homes them when they are a champion's.
            if old.source.kind == "public" && old.path.ends_with(":@extract") && !why.contains("carrier") && (why.contains("changed") || why.contains("not attached")) {
                mark_path_dead(ws, task, sha, why)?;
            }
            let mut r = bank_find(ws, task, sha)?.unwrap_or_else(|| old.clone());
            r.ts = now();
            r.local_only = true;
            r.note = Some(format!("local only: {why}"));
            store::append_jsonl(&bank_path(ws), &r)?;
            local.push(sha.clone());
        }
    }
    if !local.is_empty() {
        let g = ops::open_gate(ws, "local_only_drift", &format!("{task}: {} banked artifact(s) are no longer served by a Kaggle kernel and cannot be re-verified after the data change; approve to leave them void", local.len()), json!({"task": task, "shas": local}))?;
        ops::event(ws, "reverify_local_only", json!({"task": task, "shas": local, "gate": g}))?;
    }
    update_state(ws, |st| {
        if let Some(d) = st.drift.as_mut() {
            if local.is_empty() && !d.done_tasks.iter().any(|t| t == task) {
                d.done_tasks.push(task.into());
            }
        }
    })?;
    mark(true)?;
    Ok(Some(format!("{task}: {n} artifact(s) re-verified on Kaggle{}", if local.is_empty() { String::new() } else { format!("; {} local only (user gate)", local.len()) })))
}

// ---------------------------------------------------------------- artifacts on disk

/// A local copy of a banked artifact (downloads Kaggle-held ones up to the desktop cap).
pub async fn local_artifact(ws: &Ws, comp: &Comp, kg: &Kaggle, rec: &TaskBankRec) -> Result<PathBuf> {
    let o = cfg(comp)?;
    if !rec.path.starts_with("kaggle:") {
        let p = PathBuf::from(&rec.path);
        if p.exists() {
            return Ok(p);
        }
        bail!("{} artifact {} is missing on disk", rec.task, rec.path);
    }
    let dest = artifact_store(ws, &rec.task, &rec.sha256);
    if dest.exists() {
        return Ok(dest);
    }
    let cap = o.desktop_artifact_cap_mb.min(crate::limits::load().map(|c| c.local.artifact_mb).unwrap_or(100));
    let mb = rec.bytes / (1024 * 1024);
    if mb > cap {
        bail!("{} artifact is {mb} MB, above the local artifact cap of {cap} MB: it stays on Kaggle (attach it to a kernel instead)", rec.task);
    }
    // Our private champion carrier (preferred over a public source that may be gone).
    if let Some(h) = crate::carrier::held(ws, &rec.task, &rec.sha256) {
        let tmp = ws.root.join("artifacts").join(".dl").join(format!("c{}", &rec.sha256[..16.min(rec.sha256.len())]));
        let _ = std::fs::remove_dir_all(&tmp);
        let f = kg.dataset_download_file(&h.dataset, &h.zip, &tmp, h.zip_bytes).await?;
        let got = std::fs::read(&f)?;
        if store::sha256_hex(&got) != h.zip_sha256 {
            let _ = std::fs::remove_dir_all(&tmp);
            bail!("{} from {} does not match the carrier's zip_sha256; deleted", h.zip, h.dataset);
        }
        paths::ensure_dir(dest.parent().unwrap())?;
        std::fs::rename(&f, &dest)?;
        let _ = std::fs::remove_dir_all(&tmp);
        return Ok(dest);
    }
    if rec.local_only {
        bail!("{} artifact {} is held only locally and its copy is missing", rec.task, short(&rec.sha256));
    }
    if let Some(why) = &rec.path_dead {
        bail!("{} artifact {}: its Kaggle source is gone ({why}) and the champion carrier does not hold it", rec.task, short(&rec.sha256));
    }
    let rest = &rec.path["kaggle:".len()..];
    let (kref, file) = rest.rsplit_once(':').context("bad kaggle artifact path")?;
    let tmp = ws.root.join("artifacts").join(".dl").join(&rec.sha256[..16]);
    let _ = std::fs::remove_dir_all(&tmp);
    let pat = format!("^(?:.*/)?{}$", regex::escape(file));
    let (_, files) = kg.output_matching(kref, &tmp, &pat).await?;
    let f = files.first().with_context(|| format!("{kref} has no output {file}"))?;
    let got = std::fs::metadata(f)?.len();
    if got / (1024 * 1024) > cap {
        let _ = std::fs::remove_dir_all(&tmp);
        bail!("downloaded {} is {} MB, above the local cap of {cap} MB; deleted", file, got / (1024 * 1024));
    }
    let (ok, text) = run_tool(ws, comp, &["sha".into(), f.to_string_lossy().into(), rec.task.clone()]).await?;
    let sha = text.lines().last().unwrap_or("").trim().to_string();
    if !ok || sha != rec.sha256 {
        let _ = std::fs::remove_dir_all(&tmp);
        bail!("downloaded {} does not match the bank's sha256 ({} vs {})", file, short(&sha), short(&rec.sha256));
    }
    paths::ensure_dir(dest.parent().unwrap())?;
    std::fs::rename(f, &dest)?;
    let _ = std::fs::remove_dir_all(&tmp);
    Ok(dest)
}

/// Free up to `need` bytes of `artifacts/`: local copies of non-champion artifacts whose bank
/// row points at a Kaggle kernel (re-fetchable on demand), oldest first. Returns bytes freed.
pub fn evict_local_copies(ws: &Ws, need: u64) -> u64 {
    let champs: std::collections::HashSet<String> = champions(ws).map(|m| m.values().map(|c| c.sha256.clone()).collect()).unwrap_or_default();
    let remote: std::collections::HashSet<String> = bank_latest(ws).unwrap_or_default().into_iter().filter(|r| r.path.starts_with("kaggle:") && !r.local_only).map(|r| r.sha256).collect();
    let mut files: Vec<(std::time::SystemTime, PathBuf, u64)> = vec![];
    for t in std::fs::read_dir(ws.root.join("artifacts")).into_iter().flatten().flatten() {
        for f in std::fs::read_dir(t.path()).into_iter().flatten().flatten() {
            let p = f.path();
            let sha = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
            if champs.contains(&sha) || !remote.contains(&sha) {
                continue;
            }
            if let Ok(m) = f.metadata() {
                files.push((m.modified().unwrap_or(std::time::UNIX_EPOCH), p, m.len()));
            }
        }
    }
    files.sort();
    let mut freed = 0;
    for (_, p, n) in files {
        if freed >= need {
            break;
        }
        if std::fs::remove_file(&p).is_ok() {
            freed += n;
        }
    }
    freed
}

// ---------------------------------------------------------------- submission zips and probes

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Assembled {
    pub path: String,
    pub zip_sha256: String,
    pub bytes: u64,
    pub tasks: BTreeMap<String, String>,
    pub expected: f64,
    pub valid: bool,
    pub errors: Vec<String>,
}

/// Build a submission zip on the desktop from per-task artifacts (`picks`: task -> bank row or
/// None for the reference), then run the evaluator's file rules on the exact zip bytes.
/// Largest per-task artifact zip assembled on the desktop; anything bigger (gq's dqi is ~76 MB
/// zipped, ~590 MB unpacked) is assembled and validated in a Kaggle kernel (local is light).
pub const LOCAL_ASSEMBLE_MAX_BYTES: u64 = 30 * 1024 * 1024;

/// Build and validate a submission zip: on the desktop when every artifact is small and local,
/// else in a Kaggle kernel (only the finished zip is downloaded, under the artifact cap).
pub async fn assemble_zip(ws: &Ws, comp: &Comp, kg: &Kaggle, picks: &BTreeMap<String, Option<TaskBankRec>>) -> Result<Assembled> {
    let small_local = picks.values().all(|p| match p {
        Some(r) => r.bytes <= LOCAL_ASSEMBLE_MAX_BYTES && (!r.path.starts_with("kaggle:") || artifact_store(ws, &r.task, &r.sha256).exists()),
        None => true,
    });
    if small_local {
        return assemble_local(ws, comp, kg, picks).await;
    }
    assemble_on_kaggle(ws, comp, kg, picks).await
}

/// Assembly in a Kaggle CPU kernel: each champion attached where it lives (the carrier dataset,
/// else the kernel output that holds it), packed and validated there; the harness downloads
/// `submission.zip` (artifact cap) and checks its sha. Blocks until the kernel ends (CLI and
/// background probe paths only, never the daemon tick).
pub async fn assemble_on_kaggle(ws: &Ws, comp: &Comp, kg: &Kaggle, picks: &BTreeMap<String, Option<TaskBankRec>>) -> Result<Assembled> {
    let o = cfg(comp)?;
    let ev = evaluator_src(ws, comp)?;
    let mut arts = vec![];
    let mut sources: Vec<String> = vec![];
    let mut datasets: Vec<String> = vec![];
    let mut ratios = vec![];
    for t in &o.tasks {
        let r = picks.get(t).cloned().flatten().with_context(|| format!("{t}: assembling on Kaggle needs a banked {t} champion"))?;
        ratios.push(o.reference_costs[t] / r.cost_score);
        if let Some(h) = crate::carrier::held(ws, &r.task, &r.sha256) {
            let (owner, slug) = h.owner_slug();
            arts.push(json!({"id": format!("as:{t}"), "task": t, "owner": owner, "slug": slug, "file": h.zip, "dataset": true, "zip_sha256": h.zip_sha256, "sha256": r.sha256}));
            if !datasets.contains(&h.dataset) {
                datasets.push(h.dataset.clone());
            }
            continue;
        }
        let rest = r.path.strip_prefix("kaggle:").with_context(|| format!("{t}: the champion is held only locally ({}); it can't be attached to a kernel", r.path))?;
        let (kref, file) = rest.rsplit_once(':').context("bad kaggle path")?;
        let (owner, slug) = kref.split_once('/').context("bad kernel ref")?;
        arts.push(json!({"id": format!("as:{t}"), "task": t, "owner": owner, "slug": slug, "file": file, "sha256": r.sha256}));
        if !sources.contains(&kref.to_string()) {
            sources.push(kref.to_string());
        }
    }
    let mut cfgv = json!({"exp": "assemble", "assemble": true, "kit_sha": crate::kernel::build_kit_sha(), "evaluator_sha": o.evaluator_sha, "artifacts": arts,
        "plan": {"score_salt": o.score_salt, "workers": KAGGLE_VERIFY_WORKERS, "candidates": [], "evaluator_sha": o.evaluator_sha}});
    let refs: Vec<String> = sources.iter().chain(&datasets).cloned().collect();
    guard_verify_cfg(&mut cfgv, comp, &refs);
    let code = crate::kernel::assemble_verify(&ev, &cfgv)?;
    let tag = &store::sha256_hex(arts.iter().map(|a| a["sha256"].as_str().unwrap_or("")).collect::<Vec<_>>().join(",").as_bytes())[..8];
    let spec = harness_spec(ws, comp, kg, &format!("assemble-{tag}"), code, sources, datasets, &[])?;
    let job = ws.jobs_dir().join("_assemble").join(tag);
    let out = job.join("out");
    let _ = std::fs::remove_dir_all(&out);
    println!("assembling the submission zip on Kaggle ({}) ...", spec.slug);
    // The zip (~78 MB for gq) comes down under the artifact cap, not the smaller log cap.
    let kref = kg.push_timed(&spec, &job.join("build"), Duration::from_secs(3600)).await?;
    kg.wait(&kref, Duration::from_secs(3600)).await?;
    let (log_text, files) = kg.output_matching(&kref, &out, r"^(?:.*/)?submission\.zip$").await?;
    let res = crate::kernel::parse_result(&log_text).context("assemble kernel printed no HK_RESULT")?;
    let a = res.components.as_ref().map(|c| c["assemble"].clone()).unwrap_or(Value::Null);
    let errors: Vec<String> = serde_json::from_value(a["errors"].clone()).unwrap_or_default();
    if !a["valid"].as_bool().unwrap_or(false) {
        return Ok(Assembled { valid: false, errors: if errors.is_empty() { vec![res.error.unwrap_or_else(|| "assembly failed".into())] } else { errors }, ..Default::default() });
    }
    let zsha = a["zip_sha256"].as_str().unwrap_or("").to_string();
    let got = files.iter().find(|p| p.file_name().and_then(|n| n.to_str()) == Some("submission.zip")).cloned().unwrap_or_else(|| out.join("submission.zip"));
    let bytes = std::fs::read(&got).with_context(|| "the assembled zip was not downloaded")?;
    if store::sha256_hex(&bytes) != zsha {
        bail!("the downloaded zip does not match the kernel's sha256");
    }
    let dir = obj_dir(ws).join("zips");
    paths::ensure_dir(&dir)?;
    let path = dir.join(format!("{}.zip", &zsha[..16]));
    std::fs::rename(&got, &path).or_else(|_| std::fs::copy(&got, &path).map(|_| ()))?;
    let tasks: BTreeMap<String, String> = serde_json::from_value(a["tasks"].clone()).unwrap_or_default();
    ops::event(ws, "assembled_on_kaggle", json!({"kernel_ref": kref, "zip_sha256": zsha, "bytes": bytes.len()}))?;
    Ok(Assembled { path: path.to_string_lossy().into(), zip_sha256: zsha, bytes: bytes.len() as u64, tasks, expected: geomean(&ratios), valid: true, errors: vec![] })
}

/// Desktop assembly (small local artifacts).
async fn assemble_local(ws: &Ws, comp: &Comp, kg: &Kaggle, picks: &BTreeMap<String, Option<TaskBankRec>>) -> Result<Assembled> {
    let o = cfg(comp)?;
    evaluator_src(ws, comp)?;
    let mut args = vec!["assemble".to_string(), String::new()];
    let mut expect = BTreeMap::new();
    let mut ratios = vec![];
    let tmpd = obj_dir(ws).join("zips").join(".ref");
    for t in &o.tasks {
        let reference = o.reference_costs[t];
        let path = match picks.get(t).cloned().flatten() {
            Some(r) => {
                expect.insert(t.clone(), r.sha256.clone());
                ratios.push(reference / r.cost_score);
                local_artifact(ws, comp, kg, &r).await?
            }
            None => {
                ratios.push(1.0);
                // The reference artifact from the mirror (never dqi: it is not mirrored).
                let base = data_dir(ws).join("sample_submission");
                let pats = o.layout.get(t).cloned().unwrap_or_default();
                let mut rels = vec![];
                for p in &pats {
                    let (dir, name) = match p.rsplit_once('/') { Some((d, n)) => (base.join(d), n.to_string()), None => (base.clone(), p.clone()) };
                    let re = regex::Regex::new(&format!("^{}$", regex::escape(&name).replace("\\*", ".*").replace("\\[xb\\]", "[xb]"))).unwrap();
                    if let Ok(rd) = std::fs::read_dir(&dir) {
                        for e in rd.flatten() {
                            let n = e.file_name().to_string_lossy().to_string();
                            if re.is_match(&n) {
                                rels.push(e.path().strip_prefix(&base).unwrap().to_string_lossy().to_string());
                            }
                        }
                    }
                }
                if rels.is_empty() {
                    bail!("{t}: the reference artifact is not in the desktop mirror (dqi's 886 MB reference is never mirrored); a zip needs a banked {t} champion");
                }
                paths::ensure_dir(&tmpd)?;
                let z = tmpd.join(format!("{t}.zip"));
                let mut pa: Vec<String> = vec!["-I".into(), "-c".into(), "import sys, zipfile, os\nz = zipfile.ZipFile(sys.argv[1], 'w', zipfile.ZIP_DEFLATED)\nfor r in sys.argv[3:]:\n    z.write(os.path.join(sys.argv[2], r), r)\nz.close()".into(), z.to_string_lossy().into(), base.to_string_lossy().into()];
                pa.extend(rels.iter().cloned());
                let t0 = std::time::Instant::now();
                let st = crate::limits::job_command(crate::limits::JobClass::Assemble, "python3", &pa)?.status()?;
                crate::limits::check_job(crate::limits::JobClass::Assemble, "reference zip", &st, t0.elapsed())?;
                if !st.success() {
                    bail!("could not pack the {t} reference");
                }
                z
            }
        };
        args.push(format!("{t}={}", path.display()));
    }
    let dir = obj_dir(ws).join("zips");
    paths::ensure_dir(&dir)?;
    let tmp = dir.join(format!(".assembling-{}.zip", uuid::Uuid::new_v4().simple()));
    args[1] = tmp.to_string_lossy().into();
    args.push(format!("--expect={}", serde_json::to_string(&expect)?));
    if data_dir(ws).exists() {
        args.push(format!("--comp-dir={}", data_dir(ws).display()));
    }
    let (_, text) = run_tool(ws, comp, &args).await?;
    let _ = std::fs::remove_dir_all(&tmpd);
    let v: Value = text.lines().rev().find_map(|l| serde_json::from_str(l).ok()).with_context(|| format!("assemble printed no JSON: {}", store::tail(&text, 800)))?;
    let valid = v["valid"].as_bool().unwrap_or(false);
    let errors: Vec<String> = serde_json::from_value(v["errors"].clone()).unwrap_or_default();
    if !valid {
        let _ = std::fs::remove_file(&tmp);
        return Ok(Assembled { valid, errors, ..Default::default() });
    }
    let zsha = v["zip_sha256"].as_str().unwrap_or("").to_string();
    let path = dir.join(format!("{}.zip", &zsha[..16]));
    std::fs::rename(&tmp, &path)?;
    let tasks: BTreeMap<String, String> = serde_json::from_value(v["tasks"].clone()).unwrap_or_default();
    Ok(Assembled { path: path.to_string_lossy().into(), zip_sha256: zsha, bytes: v["bytes"].as_u64().unwrap_or(0), tasks, expected: geomean(&ratios), valid, errors })
}

/// Which tasks differ between the champions and the last scored zip, best log-gain first. Pure.
pub fn probe_delta(champ: &BTreeMap<String, (String, f64)>, last: &ScoredZip, last_costs: &BTreeMap<String, f64>) -> Vec<(String, f64)> {
    let mut v: Vec<(String, f64)> = champ
        .iter()
        .filter(|(t, (sha, _))| last.tasks.get(*t) != Some(sha))
        .map(|(t, (_, cost))| (t.clone(), last_costs.get(t).map(|lc| (lc / cost).ln()).unwrap_or(0.0)))
        .collect();
    v.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    v
}

/// What `probe` did.
#[derive(Clone, Debug)]
pub enum ProbeOutcome {
    Gate { gate: String, summary: String },
    Nothing(String),
}

/// Open an LB probe gate: the first one is a calibration probe of all per-task champions (always
/// a user gate); later ones change exactly one task relative to the last scored zip.
pub async fn probe(ws: &Ws, comp: &Comp, kg: &Kaggle) -> Result<ProbeOutcome> {
    let o = cfg(comp)?;
    let st = load_state(ws)?;
    if let Some(d) = &st.drift {
        return Ok(ProbeOutcome::Nothing(format!("probes are blocked until the bank is re-verified after a data change ({})", d.reason)));
    }
    if let Some(p) = &st.pending_probe {
        if ops::gates(ws)?.get(&p.gate).map(|g| g.status == GateStatus::Open).unwrap_or(false) {
            return Ok(ProbeOutcome::Nothing(format!("probe gate {} is still open", p.gate)));
        }
    }
    let mut picks: BTreeMap<String, Option<TaskBankRec>> = BTreeMap::new();
    let mut champ: BTreeMap<String, (String, f64)> = BTreeMap::new();
    for t in &o.tasks {
        let c = champion(ws, t)?.filter(|r| r.status == TaskBankStatus::Verified);
        if let Some(r) = &c {
            champ.insert(t.clone(), (r.sha256.clone(), r.cost_score));
        }
        picks.insert(t.clone(), c);
    }
    let (calibration, delta_task) = match &st.last_scored {
        None => (true, None),
        Some(last) => {
            let mut last_costs = BTreeMap::new();
            for (t, sha) in &last.tasks {
                if let Some(r) = bank_find(ws, t, sha)? {
                    last_costs.insert(t.clone(), r.cost_score);
                }
            }
            let delta: Vec<(String, f64)> = probe_delta(&champ, last, &last_costs).into_iter().filter(|(t, _)| !st.probed.contains(&format!("{t}:{}", champ[t].0))).collect();
            let Some((t, _)) = delta.first().cloned() else { return Ok(ProbeOutcome::Nothing("no task champion differs from the last scored zip (or it was probed already)".into())) };
            // Every other task exactly as in the last scored zip.
            for (tt, sha) in &last.tasks {
                if *tt != t {
                    picks.insert(tt.clone(), bank_find(ws, tt, sha)?);
                }
            }
            (false, Some(t))
        }
    };
    let a = assemble_zip(ws, comp, kg, &picks).await?;
    if !a.valid {
        ops::event(ws, "probe_zip_invalid", json!({"errors": a.errors}))?;
        bail!("the assembled zip fails the evaluator's file rules: {}", a.errors.join("; "));
    }
    let label = match &delta_task {
        Some(t) => format!("z{}-{t}", &a.zip_sha256[..8]),
        None => format!("z{}-cal", &a.zip_sha256[..8]),
    };
    let summary = if calibration {
        format!("LB calibration probe: per-task champions, expected {:.5} ({})", a.expected, a.tasks.keys().map(|t| format!("{t} {}", picks[t].as_ref().map(|r| r.source.label()).unwrap_or("reference".into()))).collect::<Vec<_>>().join(", "))
    } else {
        format!("LB probe {label}: one-task delta ({}) vs the last scored zip, expected {:.5}", delta_task.clone().unwrap_or_default(), a.expected)
    };
    let data = json!({"kind": "objective_zip", "exp": label, "file": a.path, "sha256": a.zip_sha256, "holdout": a.expected,
        "tasks": a.tasks, "delta_task": delta_task, "calibration": calibration, "bytes": a.bytes});
    // De-duplicate by zip hash.
    for g in ops::gates(ws)?.values() {
        if g.kind == "submit" && g.data.get("sha256").and_then(|v| v.as_str()) == Some(a.zip_sha256.as_str()) && g.status != GateStatus::Rejected {
            return Ok(ProbeOutcome::Nothing(format!("an identical zip was already submitted or is pending ({})", g.id)));
        }
    }
    let gate = ops::open_gate(ws, "submit", &summary, data)?;
    update_state(ws, |st| {
        st.pending_probe = Some(ScoredZip { zip_sha256: a.zip_sha256.clone(), path: a.path.clone(), tasks: a.tasks.clone(), expected: a.expected, lb: None, gate: gate.clone(), ts: Some(now()) });
        if let Some(t) = &delta_task {
            st.probed.push(format!("{t}:{}", a.tasks[t]));
        }
    })?;
    Ok(ProbeOutcome::Gate { gate, summary })
}

/// Called when an objective zip got its LB score: it becomes the last scored zip (kept on disk).
pub fn record_scored(ws: &Ws, gate: &Gate, lb: f64) -> Result<()> {
    let tasks: BTreeMap<String, String> = serde_json::from_value(gate.data.get("tasks").cloned().unwrap_or(json!({}))).unwrap_or_default();
    let z = ScoredZip {
        zip_sha256: gate.data["sha256"].as_str().unwrap_or("").into(),
        path: gate.data["file"].as_str().unwrap_or("").into(),
        tasks,
        expected: gate.data["holdout"].as_f64().unwrap_or(f64::NAN),
        lb: Some(lb),
        gate: gate.id.clone(),
        ts: Some(now()),
    };
    ops::event(ws, "objective_lb", json!({"gate": gate.id, "lb": lb, "expected": z.expected, "ratio": lb / z.expected}))?;
    let prev = update_state(ws, |st| {
        st.pending_probe = None;
        st.last_scored.replace(z.clone())
    })?;
    // Older assembled zips may go; the last scored one stays.
    if let Some(prev) = prev {
        if prev.path != z.path {
            let _ = std::fs::remove_file(&prev.path);
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- public artifacts (EnsembleAllowed)

/// Licence decision for a public source: the code (or metadata) must not state a licence other
/// than Apache 2.0; otherwise Kaggle's default (Apache 2.0) is recorded with a note. Pure.
pub fn licence_check(code: &str, meta_licence: Option<&str>) -> std::result::Result<String, String> {
    if let Some(l) = meta_licence.filter(|l| !l.trim().is_empty()) {
        let ll = l.to_lowercase();
        return if ll.contains("apache") { Ok(format!("{l} (from metadata)")) } else { Err(format!("metadata licence {l:?} is not Apache 2.0")) };
    }
    let lc = code.to_lowercase();
    const OTHER: &[&str] = &["gpl", "agpl", "lgpl", "mit license", "cc by-nc", "cc-by-nc", "creative commons", "bsd license", "mozilla public", "mpl-2", "all rights reserved", "proprietary", "non-commercial", "noncommercial"];
    for line in lc.lines() {
        let mentions = line.contains("licen") || line.contains("copyright") || line.contains("rights reserved");
        if !mentions {
            continue;
        }
        if let Some(o) = OTHER.iter().find(|o| line.contains(*o)) {
            if !line.contains("apache") {
                return Err(format!("the code states another licence ({o}): {}", line.trim().chars().take(120).collect::<String>()));
            }
        }
    }
    Ok(DEFAULT_LICENCE.into())
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PublicSnapshot {
    pub kref: String,
    pub label: String,
    pub version: Option<String>,
    pub author: String,
    pub title: String,
    pub licence: String,
    pub licence_note: String,
    pub code_sha: Option<String>,
    pub code_path: String,
    pub ts: Option<DateTime<Utc>>,
}

/// Snapshot a public notebook's code, version and licence into the workspace (authors can
/// delete versions). Refuses a source whose code or metadata states another licence.
pub fn snapshot_public(ws: &Ws, e: &crate::corpus::CorpusEntry) -> Result<PublicSnapshot> {
    let code_src = crate::corpus::kernels_dir(ws).join(format!("{}.txt", e.name));
    let code = std::fs::read_to_string(&code_src).with_context(|| format!("{} has no cached code (corpus refresh first)", e.kref))?;
    let licence = licence_check(&code, e.licence.as_deref()).map_err(|why| anyhow::anyhow!("{}: refused: {why}", e.kref))?;
    let ver = e.last_run.clone().unwrap_or_else(|| "unknown".into());
    let vdir = public_dir(ws).join(&e.name).join(ver.replace([':', '.', ' '], "-"));
    paths::ensure_dir(&vdir)?;
    let code_path = vdir.join("code.txt");
    std::fs::write(&code_path, &code)?;
    let label = format!("p{}", &store::sha256_hex(format!("{}@{}", e.kref, ver).as_bytes())[..8]);
    let snap = PublicSnapshot {
        kref: e.kref.clone(),
        label,
        version: e.last_run.clone(),
        author: e.author.clone(),
        title: e.title.clone(),
        licence: licence.clone(),
        licence_note: if licence == DEFAULT_LICENCE { LICENCE_NOTE.into() } else { String::new() },
        code_sha: Some(store::sha256_hex(code.as_bytes())),
        code_path: code_path.to_string_lossy().into(),
        ts: Some(now()),
    };
    store::save_json(&vdir.join("meta.json"), &snap)?;
    Ok(snap)
}

pub fn attribution(s: &PublicSnapshot) -> Value {
    json!({"ref": s.kref, "version": s.version, "author": s.author, "title": s.title, "licence": s.licence, "licence_note": s.licence_note, "code_sha": s.code_sha, "code_snapshot": s.code_path})
}

/// Report of an ingestion run.
#[derive(Clone, Debug, Default, Serialize)]
pub struct IngestReport {
    pub sources: Vec<Value>,
    pub refused: Vec<String>,
    pub applied: Option<Applied>,
    pub kaggle_verify: Option<String>,
    pub notes: Vec<String>,
}

/// Ingest public artifacts: snapshot each source (code, version, licence), then one Kaggle
/// ingest kernel attaches the public outputs, extracts one artifact per task, verifies it with
/// the same pipeline as our own candidates, and `collect_ingest` banks with attribution (the
/// artifacts stay in that kernel's output: local is light).
pub async fn ingest(ws: &Ws, comp: &Comp, kg: &Kaggle, refs: &[String], top: usize, tasks: &[String]) -> Result<IngestReport> {
    let o = cfg(comp)?;
    if crate::provenance::ideas_only(comp) {
        bail!("public artifacts are ingested only under the EnsembleAllowed policy");
    }
    // Named sources are pulled on their own; the top-N path refreshes the corpus first.
    if refs.is_empty() && (crate::corpus::index(ws)?.is_empty() || crate::corpus::due(ws)) {
        crate::corpus::refresh_with(ws, comp, kg).await?;
    }
    let idx = crate::corpus::index(ws)?;
    let chosen: Vec<crate::corpus::CorpusEntry> = if refs.is_empty() {
        let mut v: Vec<_> = idx.iter().filter(|e| e.score_rank.is_some()).cloned().collect();
        v.sort_by_key(|e| e.score_rank);
        v.into_iter().take(top).collect()
    } else {
        // List rows carry the version marker (lastRunTime), author and title.
        let mut rows: Vec<Value> = vec![];
        for sort in ["scoreDescending", "voteCount", "dateRun"] {
            rows.extend(kg.kernels_list_json(&comp.competition, sort, 100).await.unwrap_or_default());
        }
        let mut v = vec![];
        for r in refs {
            let row = rows.iter().find(|x| x.get("ref").and_then(|v| v.as_str()) == Some(r.as_str()));
            v.push(entry_for(ws, kg, r, row).await?);
        }
        v
    };
    let mut chosen: Vec<(crate::corpus::CorpusEntry, Option<f64>, u32)> = chosen.into_iter().map(|e| (e, None, 0)).collect();
    chosen.dedup_by(|a, b| a.0.kref == b.0.kref);
    let tasks: Vec<String> = if tasks.is_empty() { o.tasks.clone() } else { tasks.to_vec() };
    ingest_entries(ws, comp, kg, &chosen, &tasks, false).await
}

/// The corpus entry of `kref` at the version a list `row` shows: the cached code is reused only
/// when it is of that version (an older cache would verify and attribute the wrong version).
async fn entry_for(ws: &Ws, kg: &Kaggle, kref: &str, row: Option<&Value>) -> Result<crate::corpus::CorpusEntry> {
    let g = |k: &str| row.and_then(|r| r.get(k)).and_then(|v| v.as_str()).unwrap_or("").to_string();
    let ver = Some(g("lastRunTime")).filter(|s| !s.is_empty());
    let cached = crate::corpus::kernels_dir(ws).join(format!("{}.txt", crate::corpus::name_for(kref)));
    if let Some(e) = crate::corpus::index(ws)?.into_iter().find(|e| e.kref == kref) {
        if cached.exists() && (ver.is_none() || e.last_run == ver) {
            return Ok(e);
        }
    }
    let (code, meta) = kg.kernel_pull_code(kref).await?;
    crate::corpus::record_code(ws, kref, &code, "ingest")?;
    let mut author = g("author");
    if author.is_empty() {
        author = meta.get("id").and_then(|i| i.as_str()).and_then(|i| i.split('/').next()).unwrap_or("").into();
    }
    crate::corpus::set_listing(ws, kref, &author, &g("title"), ver)
}

/// Ingest the tracker's candidates (public_track.rs) without waiting for a Kaggle session: the
/// report's notes say "deferred" when none was free.
pub async fn ingest_candidates(ws: &Ws, comp: &Comp, kg: &Kaggle, cands: &[crate::public_track::Cand], task: Option<&str>) -> Result<IngestReport> {
    let o = cfg(comp)?;
    if crate::provenance::ideas_only(comp) {
        bail!("public artifacts are ingested only under the EnsembleAllowed policy");
    }
    let mut chosen = vec![];
    for c in cands {
        match entry_for(ws, kg, &c.kref, Some(&c.row)).await {
            Ok(e) => chosen.push((e, Some(c.claim), c.attempts)),
            Err(err) => {
                let note = format!("pull failed: {err:#}");
                println!("public tracker: {}: {note}", c.kref);
                crate::public_track::record(ws, &crate::public_track::TrackRow { ts: now(), kref: c.kref.clone(), version: c.version.clone(), claim: Some(c.claim), label: None, kernel: None, outcome: crate::public_track::Outcome::Failed, attempts: c.attempts + 1, note: Some(store::tail(&note, 300)), task: task.map(String::from) })?;
            }
        }
    }
    let tasks: Vec<String> = match task {
        Some(t) => vec![t.to_string()],
        None => o.tasks.clone(),
    };
    ingest_entries(ws, comp, kg, &chosen, &tasks, true).await
}

/// Snapshot each entry, push one ingest kernel for them, and record a tracker row per source.
/// `nowait`: with no Kaggle session free, push nothing and note "deferred".
async fn ingest_entries(ws: &Ws, comp: &Comp, kg: &Kaggle, chosen: &[(crate::corpus::CorpusEntry, Option<f64>, u32)], tasks: &[String], nowait: bool) -> Result<IngestReport> {
    use crate::public_track::{record, Outcome, TrackRow};
    let mut rep = IngestReport::default();
    let mut snaps = vec![];
    let mut rows = vec![];
    for (e, claim, attempts) in chosen {
        // One task per kernel: its rows are that task's (all tasks: an all-task row).
        let row_task = (tasks.len() == 1).then(|| tasks[0].clone());
        let row = TrackRow { ts: now(), kref: e.kref.clone(), version: e.last_run.clone(), claim: *claim, label: None, kernel: None, outcome: Outcome::Pending, attempts: attempts + 1, note: None, task: row_task };
        match snapshot_public(ws, e) {
            Ok(s) => {
                rows.push(TrackRow { label: Some(s.label.clone()), ..row });
                snaps.push(s);
            }
            Err(err) => {
                ops::event(ws, "public_refused", json!({"ref": e.kref, "why": format!("{err:#}")}))?;
                rep.refused.push(format!("{err:#}"));
                record(ws, &TrackRow { outcome: Outcome::Refused, note: Some(store::tail(&format!("{err:#}"), 300)), ..row })?;
            }
        }
    }
    // Local is light: every task's public artifacts are extracted and verified in one Kaggle
    // ingest kernel that attaches the public outputs; nothing is downloaded or verified here.
    if !snaps.is_empty() {
        match push_ingest_kernel(ws, comp, kg, &snaps, tasks, tasks, nowait).await {
            Ok(Some(kref)) => {
                for r in rows {
                    record(ws, &TrackRow { kernel: Some(kref.clone()), ..r })?;
                }
                rep.kaggle_verify = Some(kref);
            }
            Ok(None) => {
                rep.notes.push("deferred: no free Kaggle CPU session".into());
                return Ok(rep);
            }
            Err(err) => {
                for r in rows {
                    record(ws, &TrackRow { outcome: Outcome::Failed, note: Some(store::tail(&format!("push failed: {err:#}"), 300)), ..r })?;
                }
                return Err(err);
            }
        }
    }
    update_state(ws, |st| st.last_ingest = Some(now()))?;
    ops::event(ws, "public_ingest", json!({"sources": snaps.len(), "refused": rep.refused.len(), "kaggle": rep.kaggle_verify, "promoted": rep.applied.as_ref().map(|a| a.promoted.len())}))?;
    Ok(rep)
}

/// Push the Kaggle ingest kernel: extracts every task from the attached public outputs, verifies
/// the Kaggle tasks there and writes the desktop tasks' artifacts for the harness to fetch.
pub async fn push_ingest_kernel(ws: &Ws, comp: &Comp, kg: &Kaggle, snaps: &[PublicSnapshot], tasks: &[String], verify_tasks: &[String], nowait: bool) -> Result<Option<String>> {
    let o = cfg(comp)?;
    let ev = evaluator_src(ws, comp)?;
    let mut public_salts = serde_json::Map::new();
    for s in snaps {
        let salts = fresh_salts(ws, o.audit_salts.max(8), &format!("ingest {}", s.kref))?;
        public_salts.insert(s.label.clone(), json!(salts.iter().map(|x| json!({"id": x.id, "salt": x.salt})).collect::<Vec<_>>()));
    }
    let mut champs = serde_json::Map::new();
    for t in &o.tasks {
        champs.insert(t.clone(), champion_info(ws, comp, t)?);
    }
    let known: Vec<String> = bank_latest(ws)?.into_iter().filter(|r| r.status == TaskBankStatus::Verified && r.data_sha == o.data_sha).map(|r| r.sha256).collect();
    let st = load_state(ws)?;
    let mut cfgv = json!({"exp": "ingest", "kit_sha": crate::kernel::build_kit_sha(), "evaluator_sha": o.evaluator_sha,
        "public": snaps.iter().map(|s| json!({"ref": s.kref, "label": s.label})).collect::<Vec<_>>(),
        "tasks": tasks, "verify_tasks": verify_tasks, "champions": champs, "known_shas": known, "public_salts": public_salts,
        "plan": {"score_salt": o.score_salt, "smoke_gate": o.smoke_gate, "min_rel_gain": o.min_rel_gain, "workers": KAGGLE_VERIFY_WORKERS, "candidates": [], "reference_smoke": st.reference_smoke, "evaluator_sha": o.evaluator_sha}});
    let refs: Vec<String> = snaps.iter().map(|s| s.kref.clone()).collect();
    guard_verify_cfg(&mut cfgv, comp, &refs);
    let code = crate::kernel::assemble_verify(&ev, &cfgv)?;
    // Named by the versions: a new version of the same notebooks is a new job.
    // Named by the versions and the tasks: a new version, or another task's kernel for the same
    // notebooks, is a new job.
    let mut versions: Vec<String> = snaps.iter().map(|s| format!("{}@{}", s.kref, s.version.as_deref().unwrap_or(""))).collect();
    versions.push(format!("tasks={}", tasks.join("+")));
    let what = format!("ing-{}", &store::sha256_hex(versions.join(",").as_bytes())[..8]);
    let spec = harness_spec(ws, comp, kg, &what, code, refs.clone(), vec![], &refs)?;
    let job = ws.jobs_dir().join("_ingest").join(&what);
    // The ingest script holds audit salts: no copy of it stays on disk.
    let k = if nowait {
        // Public imports are opportunistic: one session stays free for our own work.
        match kg.try_push_salted_keeping(&spec, &job.join("build"), VERIFY_KERNEL_TIMEOUT, 1).await? {
            Some(k) => k,
            None => return Ok(None),
        }
    } else {
        kg.push_salted(&spec, &job.join("build"), VERIFY_KERNEL_TIMEOUT).await?
    };
    store::save_json(&job.join("sources.json"), &json!({"kernel_ref": k, "sources": snaps, "tasks": tasks, "verify_tasks": verify_tasks}))?;
    store::append_jsonl(&crate::step::pending_path(ws), &PendingRec { ts: now(), exp: format!("_ingest/{what}"), mode: "ingest".into(), kernel_ref: k.clone(), idea_id: None, status: PendingStatus::Pending, ok: None, score: None, note: None, accel: None, timeout_s: None })?;
    ops::event(ws, "ingest_kernel", json!({"kernel_ref": k, "sources": refs}))?;
    Ok(Some(k))
}

/// Collect a finished ingest kernel: bank its Kaggle-verified results (the artifacts stay in its
/// output; zip assembly fetches them on demand under the local download cap). `block` waits.
pub async fn collect_ingest(ws: &Ws, comp: &Comp, kg: &Kaggle, job_name: &str, block: bool) -> Result<Option<IngestReport>> {
    cfg(comp)?;
    let job = ws.jobs_dir().join("_ingest").join(job_name);
    let info: Value = store::load_json(&job.join("sources.json"))?;
    let kref = info["kernel_ref"].as_str().context("no kernel_ref")?.to_string();
    if !block {
        match kg.status(&kref).await {
            Ok(s) if s.is_terminal() => {}
            // Gone from Kaggle, or unreadable for good: nothing will ever come of it.
            Ok(KStatus::Unknown(t)) => {
                kg.gov().release(&kref);
                fail_ingest(ws, job_name, &kref, &format!("kernel not found: {t}"))?;
                return Ok(None);
            }
            Err(e) if !crate::kjobs::is_transient_err(&e) => {
                kg.gov().release(&kref);
                fail_ingest(ws, job_name, &kref, &format!("{e:#}"))?;
                return Ok(None);
            }
            _ => return Ok(None),
        }
    }
    // Every way out settles the pending row and the tracker rows (a row left Pending would
    // hold a verify lane and the tracker's one-in-flight gate for good).
    match collect_ingest_done(ws, comp, kg, job_name, &job, &info, &kref).await {
        Ok(rep) => Ok(Some(rep)),
        Err(e) => {
            fail_ingest(ws, job_name, &kref, &format!("{e:#}"))?;
            Err(e)
        }
    }
}

/// An ingest kernel that failed, vanished or timed out: its pending row and its sources'
/// tracker rows become Failed (the tracker retries them).
pub fn fail_ingest(ws: &Ws, job_name: &str, kref: &str, why: &str) -> Result<()> {
    store::append_jsonl(&crate::step::pending_path(ws), &PendingRec { ts: now(), exp: format!("_ingest/{job_name}"), mode: "ingest".into(), kernel_ref: kref.into(), idea_id: None, status: PendingStatus::Failed, ok: Some(false), score: None, note: Some(store::tail(why, 300)), accel: None, timeout_s: None })?;
    crate::public_track::settle_kernel(ws, kref, crate::public_track::Outcome::Failed, why)?;
    ops::event(ws, "ingest_error", json!({"job": job_name, "kernel_ref": kref, "error": store::tail(why, 600)}))?;
    Ok(())
}

/// Each source's outcome from a collected ingest kernel. Pure.
/// - the kernel had no usable output of it → NoOutput;
/// - one of its results was promoted → Banked;
/// - otherwise NoGain (also when every task of it was already known).
pub fn source_outcomes(labels: &[String], pubman: &Value, results: &[CandResult], promoted: &[(String, String, String)]) -> BTreeMap<String, (crate::public_track::Outcome, String)> {
    use crate::public_track::Outcome;
    let mut out = BTreeMap::new();
    for l in labels {
        let src = &pubman["sources"][l.as_str()];
        let mine: Vec<&CandResult> = results.iter().filter(|r| r.id.split_once(':').map(|x| x.0) == Some(l.as_str())).collect();
        let won: Vec<String> = mine.iter().filter(|r| r.sha256.as_ref().map(|h| promoted.iter().any(|p| p.0 == r.task && &p.1 == h)).unwrap_or(false)).map(|r| r.task.clone()).collect();
        let v = if let Some(e) = src.get("error").and_then(|e| e.as_str()) {
            (Outcome::NoOutput, e.to_string())
        } else if !won.is_empty() {
            (Outcome::Banked, format!("promoted: {}", won.join(", ")))
        } else if mine.is_empty() {
            (Outcome::NoGain, "every task already known or not extractable".into())
        } else {
            let bad = mine.iter().filter(|r| r.error.is_some()).count();
            (Outcome::NoGain, format!("{} task(s) verified, none better{}", mine.len(), if bad > 0 { format!(", {bad} failed verification") } else { String::new() }))
        };
        out.insert(l.clone(), v);
    }
    out
}

async fn collect_ingest_done(ws: &Ws, comp: &Comp, kg: &Kaggle, job_name: &str, job: &Path, info: &Value, kref: &str) -> Result<IngestReport> {
    let snaps: Vec<PublicSnapshot> = serde_json::from_value(info["sources"].clone())?;
    let out = job.join("out");
    let _ = std::fs::remove_dir_all(&out);
    let o2 = kg.collect(kref, &out, VERIFY_KERNEL_TIMEOUT, &["hk_verify.json"]).await?;
    let res = crate::kernel::parse_result(&o2.log_text).context("ingest kernel printed no HK_RESULT")?;
    if !res.ok || o2.status != KStatus::Complete {
        bail!("ingest kernel {kref} failed: {}", store::tail(&res.error.unwrap_or_default(), 1500));
    }
    let (doc, public) = doc_from_result(&res);
    remember_reference_smoke(ws, &doc)?;
    let by_label: BTreeMap<String, PublicSnapshot> = snaps.iter().map(|s| (s.label.clone(), s.clone())).collect();
    let pubman = public.unwrap_or(json!({}));
    let mut rep = IngestReport { kaggle_verify: Some(kref.to_string()), ..Default::default() };
    // Kaggle-verified (dqi): the artifact stays in the ingest kernel's output.
    let place = |r: &CandResult| {
        let (label, task) = r.id.split_once(':')?;
        let s = by_label.get(label)?;
        let a = pubman["sources"][label]["manifest"]["tasks"].get(task)?;
        let path = format!("kaggle:{kref}:hk_artifacts/{label}/{}", a["zip"].as_str()?);
        Some((TaskSource { kind: "public".into(), public_ref: Some(s.kref.clone()), version: s.version.clone(), author: Some(s.author.clone()), kernel_ref: Some(kref.to_string()), ..Default::default() }, s.licence.clone(), path, a["zip_bytes"].as_u64().unwrap_or(0), Some(attribution(s))))
    };
    let applied = apply_results(ws, comp, &doc, &place)?;
    rep.sources = pubman["sources"].as_object().map(|m| m.values().cloned().collect()).unwrap_or_default();
    let _ = std::fs::remove_dir_all(out.join("hk_artifacts"));
    store::append_jsonl(&crate::step::pending_path(ws), &PendingRec { ts: now(), exp: format!("_ingest/{job_name}"), mode: "ingest".into(), kernel_ref: kref.to_string(), idea_id: None, status: PendingStatus::Done, ok: Some(true), score: None, note: None, accel: None, timeout_s: None })?;
    // Per-source outcomes for the tracker (also for a manual `hk objective ingest`).
    let labels: Vec<String> = snaps.iter().map(|s| s.label.clone()).collect();
    let outcomes = source_outcomes(&labels, &pubman, &doc.results, &applied.promoted);
    let track = crate::public_track::latest(ws)?;
    let ktasks: Vec<String> = serde_json::from_value(info["tasks"].clone()).unwrap_or_default();
    let row_task = (ktasks.len() == 1).then(|| ktasks[0].clone());
    for s in &snaps {
        let Some((outcome, note)) = outcomes.get(&s.label) else { continue };
        let prev = track.get(&crate::public_track::key_t(&s.kref, s.version.as_deref(), row_task.as_deref())).cloned();
        let row = crate::public_track::TrackRow { ts: now(), kref: s.kref.clone(), version: s.version.clone(), claim: prev.as_ref().and_then(|p| p.claim), label: Some(s.label.clone()), kernel: Some(kref.to_string()), outcome: *outcome, attempts: prev.as_ref().map(|p| p.attempts).unwrap_or(1), note: Some(note.clone()), task: row_task.clone() };
        crate::public_track::record(ws, &row)?;
    }
    ops::event(ws, "ingest_done", json!({"kernel_ref": kref, "promoted": applied.promoted.iter().map(|p| json!({"task": p.0, "sha": short(&p.1)})).collect::<Vec<_>>(),
        "outcomes": outcomes.iter().map(|(l, (o, n))| json!({"label": l, "ref": by_label.get(l).map(|s| s.kref.clone()), "outcome": o, "note": n})).collect::<Vec<_>>()}))?;
    rep.applied = Some(applied);
    Ok(rep)
}

// ---------------------------------------------------------------- strategy view (goal block)

/// Recent yield per task: summed log-gain (ln champion/candidate, promotions only count their
/// gain) over the task's last `n` experiments, and how many ran. Pure over ledger_tasks rows.
pub fn recent_yield(rows: &[LedgerTaskRow], task: &str, n: usize) -> (f64, usize) {
    let mine: Vec<&LedgerTaskRow> = rows.iter().filter(|r| r.task == task).collect();
    let last: Vec<&&LedgerTaskRow> = mine.iter().rev().take(n).collect();
    let gain = last.iter().filter(|r| r.promoted).filter_map(|r| r.log_gain).filter(|g| *g > 0.0).sum();
    (gain, last.len())
}

/// A row's family: its idea family, else the task prefix and first words of the idea. Pure.
pub fn family_of(r: &LedgerRow) -> String {
    if let Some(f) = r.family.as_ref().filter(|f| !f.trim().is_empty()) {
        return f.trim().to_string();
    }
    let (task, rest) = r.idea.split_once(':').unwrap_or(("?", r.idea.as_str()));
    let words: Vec<String> = rest.split_whitespace().take(2).map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase()).filter(|w| !w.is_empty()).collect();
    format!("{}: {}", task.trim(), words.join(" "))
}

/// Per family: runs, no gain, refuted, blocked, promoted (most runs first). Pure.
pub fn family_table(rows: &[LedgerRow], refutations: &BTreeMap<String, u32>, max: usize) -> String {
    let mut m: BTreeMap<String, [u32; 5]> = BTreeMap::new();
    for r in rows {
        let e = m.entry(family_of(r)).or_default();
        e[0] += 1;
        let f = r.failure.as_deref().unwrap_or("");
        e[2] += refutations.get(&r.exp).copied().unwrap_or(0);
        if r.champion {
            e[4] += 1;
        } else if f.starts_with("refuted:") {
            // Counted through its tombstone(s) above.
        } else if f.starts_with("blocked:") {
            e[3] += 1;
        } else if r.status == ExpStatus::Scored {
            e[1] += 1;
        }
    }
    let mut v: Vec<(String, [u32; 5])> = m.into_iter().collect();
    v.sort_by(|a, b| b.1[0].cmp(&a.1[0]).then(a.0.cmp(&b.0)));
    if v.is_empty() {
        return "    (none yet)".into();
    }
    v.into_iter().take(max).map(|(f, c)| format!("    {f}: {} runs, {} no gain, {} refuted, {} blocked, {} promoted", c[0], c[1], c[2], c[3], c[4])).collect::<Vec<_>>().join("\n")
}

/// The exact_objective goal block: overall (computed on read), per-task headroom and recent yield,
/// the acceptance rule and LB calibration. For context::goal_block's exact_objective branch.
pub fn goal_block(ws: &Ws, comp: &Comp) -> Result<String> {
    let o = cfg(comp)?;
    let (score, views) = overall(ws, comp)?;
    let st = load_state(ws)?;
    let hs = crate::context::load_state(ws)?;
    let rows: Vec<LedgerTaskRow> = store::read_jsonl(&ledger_tasks_path(ws))?;
    let bank = bank_latest(ws)?;
    let mut lines = vec![];
    for v in &views {
        let best_public = bank.iter().filter(|r| r.task == v.task && r.source.kind == "public" && r.status == TaskBankStatus::Verified).map(|r| r.cost_score).fold(f64::INFINITY, f64::min);
        let target = o.targets.get(&v.task).copied().unwrap_or(f64::INFINITY);
        let best = best_public.min(target);
        let (y, n) = recent_yield(&rows, &v.task, 8);
        let headroom = if best.is_finite() {
            format!("headroom ln {:.3} (best known {:.4e}{})", (v.cost / best).ln().max(0.0), best, if target <= best_public { ", target" } else { ", verified public" })
        } else {
            "headroom unknown (no public artifact or target)".into()
        };
        let yld = if n == 0 { "no runs yet".to_string() } else { format!("yield {y:+.4} over the last {n} run(s)") };
        lines.push(format!("  - {}: cost {:.6e} (ratio {:.4}, {}, {} salts) | {headroom} | {yld}", v.task, v.cost, v.ratio, v.label, v.salts_passed));
    }
    let lb = match &st.last_scored {
        Some(z) => format!("last scored zip LB {} (expected {:.5}; transfer {:.4})", z.lb.map(|l| format!("{l:.5}")).unwrap_or("-".into()), z.expected, z.lb.map(|l| l / z.expected).unwrap_or(f64::NAN)),
        None => "no zip scored yet (the first probe is a calibration probe, gated)".into(),
    };
    Ok(format!(
        "GOAL BLOCK (exact objective)\n\
         - Objective: {target} in `{c}`. Score = geomean over {nt} tasks of reference/cost (higher is better); a 5% cost cut is worth the same on every task, and each task also has its own prize.\n\
         - Overall now (per-task champions, computed on read): {score:.5}\n\
         - Per task (headroom = ln(champion / best known cost); yield = log-gain of recent runs):\n{lines}\n\
         - Promotion: every hidden audit salt ({na}) passes at full shots and the worst-salt cost beats the champion by > {mg:.0e} relative (and by more than the salt spread). You only ever see the score salt.\n\
         - LB: {lb}; frontier top-3 {t3}\n\
         - {public}\n\
         - Families tried (code-kept; a family full of no-gain and refuted runs needs a new mechanism, not another variant):\n{families}\n\
         - {drift}Phase: {phase}",
        target = comp.target,
        c = comp.competition,
        nt = o.tasks.len(),
        lines = lines.join("\n"),
        na = o.audit_salts.max(8),
        mg = o.min_rel_gain,
        t3 = hs.frontier.top3_lb.map(|v| format!("{v:.5}")).unwrap_or("unknown".into()),
        drift = st.drift.as_ref().map(|d| format!("DATA CHANGED ({}): the bank is being re-verified; probes blocked. ", d.reason)).unwrap_or_default(),
        phase = hs.phase,
        families = {
            // Refutations per experiment from worker tombstones (a refutation followed by a
            // pivot still counts for the family).
            let mut refs: BTreeMap<String, u32> = BTreeMap::new();
            for t in crate::ideas::tombstones_all(ws).unwrap_or_default().into_iter().filter(|t| t.source == "worker") {
                if let Some(e) = t.evidence.first() {
                    *refs.entry(e.clone()).or_default() += 1;
                }
            }
            family_table(&store::read_jsonl::<LedgerRow>(&ws.ledger()).unwrap_or_default(), &refs, 8)
        },
        public = crate::public_track::frontier_line(st.public_best.as_ref(), score, comp.direction)
            .map(|l| format!("{l}. The harness ingests and verifies public notebooks that may beat us on its own; their circuits become champions only through our hidden salts."))
            .unwrap_or_else(|| "Public frontier: not read yet".into()),
    ))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn long_kernel_slugs_stay_distinct_and_short() {
        let ws = Ws { slug: "a-rather-long-competition-workspace".into(), root: "/nonexistent".into() };
        let a = kernel_slug(&ws, "e0123-audit-task042-0");
        let b = kernel_slug(&ws, "e0123-audit-task042-1");
        assert!(a.len() <= 50 && b.len() <= 50, "{a} {b}");
        assert_ne!(a, b);
        assert_eq!(kernel_slug(&Ws { slug: "gq".into(), root: "/x".into() }, "e1-build"), "hk-gq-e1-build", "short names unchanged");
    }

    pub fn obj_cfg() -> ObjectiveCfg {
        ObjectiveCfg {
            evaluator: "fake".into(),
            evaluator_sha: "e".repeat(64),
            data_sha: Some("d1".into()),
            tasks: vec!["a".into(), "b".into(), "c".into()],
            reference_costs: [("a".to_string(), 100.0), ("b".to_string(), 1000.0), ("c".to_string(), 10.0)].into_iter().collect(),
            score_salt: "score-salt-visible-to-workers-0123456789".into(),
            layout: [("a".to_string(), vec!["a.txt".to_string()]), ("b".to_string(), vec!["b.txt".to_string()]), ("c".to_string(), vec!["c/x*.txt".to_string()])].into_iter().collect(),
            comp_markers: vec!["sample_submission".into()],
            desktop_tasks: vec!["a".into(), "c".into()],
            build_lanes: 2,
            max_candidates: 3,
            audit_salts: 8,
            min_rel_gain: 1e-4,
            smoke_gate: 1.02,
            build_budget_s: 3600,
            desktop_workers: Some(1),
            desktop_artifact_cap_mb: 300,
            ..Default::default()
        }
    }

    pub fn ws_with(root: &Path) -> (Ws, Comp) {
        let ws = Ws { slug: "gq".into(), root: root.to_path_buf() };
        for d in [ws.split_dir(), ws.work_dir(), ws.raw_dir(), ws.jobs_dir(), ws.cards_dir(), ws.runs_dir()] {
            std::fs::create_dir_all(d).unwrap();
        }
        let comp = Comp { slug: "gq".into(), competition: "comp-q".into(), metric: "geomean_ratio".into(), scorer: ScorerType::ExactObjective, approved: true, objective: Some(obj_cfg()), ..Default::default() };
        store::save_json(&ws.comp_json(), &comp).unwrap();
        store::save_json(&ws.state_json(), &State { phase: "explore".into(), ..Default::default() }).unwrap();
        (ws, comp)
    }

    pub fn rec(task: &str, sha: &str, cost: f64, worst: Option<f64>, kind: &str) -> TaskBankRec {
        TaskBankRec {
            ts: now(),
            task: task.into(),
            source: TaskSource { kind: kind.into(), exp: Some("e0001".into()), ..Default::default() },
            sha256: sha.into(),
            cost_score: cost,
            cost_smoke: Some(cost * 1.1),
            cost_audit_worst: worst,
            salts_passed: if worst.is_some() { 8 } else { 0 },
            salts_total: if worst.is_some() { 8 } else { 0 },
            spread: Some(0.0),
            licence: "own".into(),
            path: "/x".into(),
            bytes: 1,
            data_sha: Some("d1".into()),
            evaluator_sha: "e".repeat(64),
            status: TaskBankStatus::Verified,
            note: None,
            attribution: None,
            local_only: false,
            carrier: None,
            path_dead: None,
        }
    }

    pub fn audited(task: &str, sha: &str, score: f64, worst: f64, passed: u32, spread: f64) -> CandResult {
        CandResult { id: format!("c0:{task}"), task: task.into(), ok: true, level: Some("audit".into()), sha256: Some(sha.into()), cost_smoke: Some(score * 1.1), cost_score: Some(score), salts_passed: passed, salts_total: 8, cost_audit_worst: (passed == 8).then_some(worst), spread: Some(spread), ..Default::default() }
    }

    #[test]
    fn bank_champions_and_geomean_on_read() {
        let d = tempfile::tempdir().unwrap();
        let (ws, comp) = ws_with(d.path());
        // Nothing banked: every task at its reference, overall 1.0.
        let (s, v) = overall(&ws, &comp).unwrap();
        assert!((s - 1.0).abs() < 1e-12 && v.iter().all(|x| x.label == "reference"));
        // Bank two artifacts for a; the champion pointer picks one; the other stays banked.
        bank_add(&ws, &rec("a", "s1", 50.0, Some(50.0), "exp")).unwrap();
        bank_add(&ws, &rec("a", "s2", 25.0, Some(26.0), "public")).unwrap();
        promote(&ws, &bank_find(&ws, "a", "s1").unwrap().unwrap(), "test").unwrap();
        let (s, v) = overall(&ws, &comp).unwrap();
        assert!((s - (2.0f64 * 1.0 * 1.0).powf(1.0 / 3.0)).abs() < 1e-12, "{s}");
        assert_eq!(v[0].label, "e0001");
        promote(&ws, &bank_find(&ws, "a", "s2").unwrap().unwrap(), "better").unwrap();
        let (s, _) = overall(&ws, &comp).unwrap();
        assert!((s - 4.0f64.powf(1.0 / 3.0)).abs() < 1e-12);
        assert_eq!(champions(&ws).unwrap()["a"].previous.as_deref(), Some("s1"));
        // Nothing about the overall score is stored: changing the bank row changes the read.
        let mut r = bank_find(&ws, "a", "s2").unwrap().unwrap();
        r.cost_score = 10.0;
        bank_add(&ws, &r).unwrap();
        let (s, _) = overall(&ws, &comp).unwrap();
        assert!((s - 10.0f64.powf(1.0 / 3.0)).abs() < 1e-12);
        assert_eq!(bank_latest(&ws).unwrap().len(), 2);
        assert!((overall_with(&ws, &comp, "b", 500.0).unwrap() - (10.0f64 * 2.0).powf(1.0 / 3.0)).abs() < 1e-12);
        // A voided champion falls back to the reference in the overall score.
        let mut st = load_state(&ws).unwrap();
        mark_drift(&ws, &mut st, Some("d2".into()), "test drift").unwrap();
        let (s, _) = overall(&ws, &comp).unwrap();
        assert!((s - 1.0).abs() < 1e-12);
        assert!(bank_latest(&ws).unwrap().iter().all(|r| r.status == TaskBankStatus::Void));
    }

    #[test]
    fn per_task_acceptance_rules() {
        let o = obj_cfg();
        let champ = rec("a", "s1", 50.0, Some(50.0), "exp");
        // Better worst-salt cost, all salts: accept.
        let a = accept_task(&o, &audited("a", "n", 40.0, 41.0, 8, 0.0), Some(&champ), 100.0);
        assert!(a.accept, "{a:?}");
        // One salt failed: reject even though the score-salt cost is much better.
        let a = accept_task(&o, &audited("a", "n", 10.0, 10.0, 7, 0.0), Some(&champ), 100.0);
        assert!(!a.accept && a.detail.contains("7 of 8"), "{a:?}");
        // Gain within 1e-4 relative: reject.
        let a = accept_task(&o, &audited("a", "n", 49.999, 49.999, 8, 0.0), Some(&champ), 100.0);
        assert!(!a.accept, "{a:?}");
        // dqi-style salt dependence: a 1% gain with 2% spread across salts is rejected.
        let a = accept_task(&o, &audited("b", "n", 480.0, 495.0, 8, 0.02), Some(&rec("b", "s", 500.0, Some(500.0), "exp")), 1000.0);
        assert!(!a.accept && a.detail.contains("spread"), "{a:?}");
        let a = accept_task(&o, &audited("b", "n", 400.0, 405.0, 8, 0.02), Some(&rec("b", "s", 500.0, Some(500.0), "exp")), 1000.0);
        assert!(a.accept, "{a:?}");
        // The champion's worst-salt cost is the bar (not its score-salt cost).
        let c2 = rec("a", "s1", 40.0, Some(45.0), "exp");
        assert!(accept_task(&o, &audited("a", "n", 44.0, 44.0, 8, 0.0), Some(&c2), 100.0).accept);
        // Stopped at smoke or full: never promoted. No champion: the reference is the bar.
        let mut r = audited("a", "n", 40.0, 41.0, 8, 0.0);
        r.level = Some("full".into());
        assert!(!accept_task(&o, &r, None, 100.0).accept);
        assert!(accept_task(&o, &audited("a", "n", 40.0, 41.0, 8, 0.0), None, 100.0).accept);
        // Fewer than 8 salts configured: still 8 needed.
        let mut few = audited("a", "n", 40.0, 41.0, 4, 0.0);
        few.salts_total = 4;
        few.cost_audit_worst = Some(41.0);
        assert!(!accept_task(&o, &few, None, 100.0).accept);
        // audit_salts raised to 16 while an 8-salt candidate was verifying: it is judged by the
        // plan it ran with (the change applies to the next candidate) ...
        let mut o16 = o.clone();
        o16.audit_salts = 16;
        assert!(accept_task(&o16, &audited("a", "n", 40.0, 41.0, 8, 0.0), None, 100.0).accept);
        // ... and a failed salt still refuses, whatever the plan.
        assert!(!accept_task(&o16, &audited("a", "n", 40.0, 41.0, 7, 0.0), None, 100.0).accept);
    }

    #[test]
    fn apply_results_banks_all_verified_promotes_best_accepted() {
        let d = tempfile::tempdir().unwrap();
        let (ws, comp) = ws_with(d.path());
        let doc = VerifyDoc {
            ok: true,
            data_sha: Some("d1".into()),
            results: vec![
                audited("a", "sa1", 60.0, 61.0, 8, 0.0),
                CandResult { id: "c1:a".into(), ..audited("a", "sa2", 55.0, 56.0, 8, 0.0) },
                CandResult { id: "c2:a".into(), task: "a".into(), ok: true, level: Some("full".into()), sha256: Some("sa3".into()), cost_score: Some(150.0), gate: Some("no improvement".into()), ..Default::default() },
                CandResult { id: "c3:a".into(), task: "a".into(), ok: true, level: Some("smoke".into()), sha256: Some("sa4".into()), cost_smoke: Some(500.0), ..Default::default() },
            ],
            ..Default::default()
        };
        let place = |r: &CandResult| Some((TaskSource { kind: "exp".into(), exp: Some("e0003".into()), cand: Some(r.id.clone()), ..Default::default() }, "own".to_string(), format!("/z/{}", r.id), 1u64, None));
        let a = apply_results(&ws, &comp, &doc, &place).unwrap();
        assert_eq!(a.banked.len(), 3, "full-verified ones are banked (smoke-only is not): {a:?}");
        assert_eq!(a.promoted.len(), 1);
        assert_eq!(a.promoted[0].1, "sa2");
        assert_eq!(champion(&ws, "a").unwrap().unwrap().sha256, "sa2");
        // A changed data_sha in a result voids the bank and blocks promotion.
        let doc2 = VerifyDoc { ok: true, data_sha: Some("d2".into()), results: vec![CandResult { id: "c9:a".into(), ..audited("a", "sa9", 5.0, 5.0, 8, 0.0) }], ..Default::default() };
        let a = apply_results(&ws, &comp, &doc2, &place).unwrap();
        assert!(a.promoted.is_empty());
        assert!(load_state(&ws).unwrap().drift.is_some());
    }

    #[test]
    fn audit_salts_are_fresh_hidden_and_never_in_worker_config() {
        let d = tempfile::tempdir().unwrap();
        let (ws, comp) = ws_with(d.path());
        let s1 = fresh_salts(&ws, 8, "t").unwrap();
        let s2 = fresh_salts(&ws, 8, "t").unwrap();
        assert_eq!(s1.len(), 8);
        let all: std::collections::HashSet<String> = s1.iter().chain(&s2).map(|s| s.salt.clone()).collect();
        assert_eq!(all.len(), 16, "fresh per candidate, never reused");
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(salts_path(&ws)).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert!(!salts_path(&ws).starts_with(ws.work_dir()), "salts live outside the worker-visible dir");
        // Worker-facing material: the build kernel script, the local config, the brief's goal block.
        let build = crate::kernel::assemble_build(&comp, "e0001", "a", "def build(o, t=None):\n    pass\n", None).unwrap();
        let local = crate::kernel::objective_local_config_json(&comp, "x", &Default::default(), "/data/comp");
        let goal = goal_block(&ws, &comp).unwrap();
        for s in &all {
            assert!(!build.contains(s.as_str()) && !local.contains(s.as_str()) && !goal.contains(s.as_str()));
        }
        assert!(build.contains(&comp.objective.as_ref().unwrap().score_salt), "workers get the score salt");
        assert!(local.contains(&comp.objective.as_ref().unwrap().score_salt));
        // Verify kernels carry fresh salts; results report only their ids.
        let (cfgv, ids) = kaggle_verify_cfg(&ws, &comp, "e0001", &[BuildCand { cand: "c0".into(), task: "b".into(), sha256: "x".into(), zip: "b-c0.zip".into(), zip_sha256: "y".into(), ..Default::default() }]).unwrap();
        assert_eq!(ids.len(), 8);
        assert!(cfgv.to_string().contains("audit_salts"));
        let doc = doc_from_result(&serde_json::from_value(json!({"exp": "e0001", "mode": "verify", "ok": true,
            "components": {"results": [{"id": "c0:b", "task": "b", "ok": true, "audit": [{"id": ids[0], "cost": 1.0, "error": null}]}]}})).unwrap()).0;
        assert_eq!(doc.results[0].audit[0]["id"], json!(ids[0]));
    }

    fn public_rec(task: &str, sha: &str, licence: &str) -> TaskBankRec {
        let mut p = rec(task, sha, 25.0, Some(25.0), "public");
        p.source = TaskSource { kind: "public".into(), public_ref: Some("alice/sota".into()), ..Default::default() };
        p.licence = licence.into();
        p.path = "kaggle:alice/sota:@extract".into();
        p.attribution = Some(json!({"ref": "alice/sota", "licence": licence, "code_snapshot": "/home/x/public/code.txt"}));
        p
    }

    /// The exposure gate: verified rows under an exposable licence (own or derived) only; never a
    /// stated other licence, an ideas-only competition's public bytes, or the reference.
    #[test]
    fn champion_access_gate() {
        let d = tempfile::tempdir().unwrap();
        let (ws, mut comp) = ws_with(d.path());
        let set = |r: &TaskBankRec| {
            bank_add(&ws, r).unwrap();
            promote(&ws, r, "t").unwrap();
        };
        // Reference champion.
        assert!(champion_access(&ws, &comp, "c").unwrap().unwrap_err().contains("the reference is champion"));
        // Own row in our build kernel: attachable, no local copy yet.
        let mut own = rec("a", &"1".repeat(64), 50.0, Some(50.0), "exp");
        own.source.cand = Some("c0".into());
        own.path = "kaggle:u/hk-gq-e0001-build:hk_artifacts/a-c0.zip".into();
        set(&own);
        let acc = champion_access(&ws, &comp, "a").unwrap().unwrap();
        let at = acc.attach.clone().unwrap();
        assert_eq!((at.kref().as_str(), at.file.as_str(), at.public, at.exp.as_deref()), ("u/hk-gq-e0001-build", "hk_artifacts/a-c0.zip", false, Some("e0001")));
        assert!(acc.local_zip.is_none() && acc.why_local.unwrap().contains("no local copy"));
        let store_p = artifact_store(&ws, "a", &own.sha256);
        paths::ensure_dir(store_p.parent().unwrap()).unwrap();
        std::fs::write(&store_p, "zip").unwrap();
        assert_eq!(champion_access(&ws, &comp, "a").unwrap().unwrap().local_zip, Some(store_p));
        // Over the local view cap: kernel only.
        let mut big = own.clone();
        big.sha256 = "2".repeat(64);
        big.bytes = 101 * MB;
        set(&big);
        let acc = champion_access(&ws, &comp, "a").unwrap().unwrap();
        assert!(acc.local_zip.is_none() && acc.why_local.unwrap().contains("over the local view cap") && acc.attach.is_some());
        // Public, Kaggle's default licence: exposable, attached as the public notebook.
        set(&public_rec("b", &"3".repeat(64), DEFAULT_LICENCE));
        let acc = champion_access(&ws, &comp, "b").unwrap().unwrap();
        let at = acc.attach.unwrap();
        assert_eq!((at.kref().as_str(), at.file.as_str(), at.public), ("alice/sota", "@extract", true));
        assert!(!at.info.to_string().contains("code_snapshot") && !at.info.to_string().contains("/home/x"), "{}", at.info);
        // A stated other licence: not exposed.
        set(&public_rec("b", &"4".repeat(64), "MIT"));
        assert_eq!(champion_access(&ws, &comp, "b").unwrap().unwrap_err(), "licence MIT: bytes not exposed");
        // An own row derived from a public origin under another licence: not exposed either.
        let mut der = own.clone();
        der.sha256 = "5".repeat(64);
        der.bytes = 1;
        der.attribution = Some(json!({"derived_from": [{"ref": "bob/x", "licence": "GPL-3.0"}], "champion_sha": "4"}));
        set(&der);
        assert!(champion_access(&ws, &comp, "a").unwrap().unwrap_err().contains("GPL-3.0"));
        // Ideas-only competitions never expose public bytes (own bytes stay exposable).
        set(&public_rec("b", &"6".repeat(64), DEFAULT_LICENCE));
        comp.public_code_policy = Some(PublicCodePolicy::IdeasOnly);
        assert!(champion_access(&ws, &comp, "b").unwrap().unwrap_err().contains("ideas-only"));
        set(&own);
        assert!(champion_access(&ws, &comp, "a").unwrap().is_ok());
        comp.public_code_policy = None;
        // Local only: no attach. Void (drift): not exposed.
        let mut lo = public_rec("b", &"7".repeat(64), DEFAULT_LICENCE);
        lo.local_only = true;
        set(&lo);
        let acc = champion_access(&ws, &comp, "b").unwrap().unwrap();
        assert!(acc.attach.is_none() && acc.why_kernel.unwrap().contains("only locally"));
        let mut st = load_state(&ws).unwrap();
        mark_drift(&ws, &mut st, Some("d2".into()), "t").unwrap();
        assert!(champion_access(&ws, &comp, "b").unwrap().unwrap_err().contains("void"));
    }

    /// The local view cap is on extracted bytes, read from the zip's directory (plain and zip64).
    #[test]
    fn zip_uncompressed_size_reads_the_directory() {
        let d = tempfile::tempdir().unwrap();
        for (name, force64) in [("plain.zip", "False"), ("z64.zip", "True")] {
            let p = d.path().join(name);
            let st = std::process::Command::new("python3")
                .args(["-c", &format!("import sys, zipfile\nz = zipfile.ZipFile(sys.argv[1], 'w', zipfile.ZIP_DEFLATED, allowZip64=True)\nfor n, k in (('a.kmb', 3000000), ('b.kmx', 5)):\n    zi = zipfile.ZipInfo(n)\n    zi.compress_type = zipfile.ZIP_DEFLATED\n    with z.open(zi, 'w', force_zip64={force64}) as f:\n        f.write(b'0' * k)\nz.close()")])
                .arg(&p)
                .status()
                .unwrap();
            assert!(st.success());
            assert!(std::fs::metadata(&p).unwrap().len() < 100_000, "compressible");
            assert_eq!(zip_uncompressed_size(&p), Some(3_000_005), "{name}");
        }
        std::fs::write(d.path().join("junk.zip"), "not a zip").unwrap();
        assert_eq!(zip_uncompressed_size(&d.path().join("junk.zip")), None);
    }

    /// Public rows kept in an ingest kernel of ours (whose script holds audit salts) attach the
    /// public notebook with `@extract`, never the ingest kernel; exp rows only our build kernels.
    /// A failed resolution stops the attach until the row is re-homed.
    #[test]
    fn champion_access_maps_ingest_paths_to_public_extract() {
        let d = tempfile::tempdir().unwrap();
        let (ws, comp) = ws_with(d.path());
        let mut p = public_rec("a", &"1".repeat(64), DEFAULT_LICENCE);
        p.path = "kaggle:u/hk-gq-ing-051c0617:hk_artifacts/pdc7338ef/a.zip".into();
        p.source.kernel_ref = Some("u/hk-gq-ing-051c0617".into());
        bank_add(&ws, &p).unwrap();
        promote(&ws, &p, "t").unwrap();
        let at = champion_access(&ws, &comp, "a").unwrap().unwrap().attach.unwrap();
        assert_eq!((at.kref().as_str(), at.file.as_str()), ("alice/sota", "@extract"));
        // Not attachable: an exp row in a kernel that is not a build kernel.
        let mut e = rec("b", &"2".repeat(64), 5.0, Some(5.0), "exp");
        e.path = "kaggle:u/hk-gq-e0001-verify:hk_artifacts/x/b.zip".into();
        bank_add(&ws, &e).unwrap();
        promote(&ws, &e, "t").unwrap();
        let acc = champion_access(&ws, &comp, "b").unwrap().unwrap();
        assert!(acc.attach.is_none() && acc.why_kernel.unwrap().contains("not one of our build kernels"));
        // A failed resolution after the row was written: no attach; a "not attached" one is
        // Kaggle's side and does not count; a newer row (re-homed) attaches again.
        store::append_jsonl(&champion_access_log(&ws), &json!({"ts": now(), "task": "a", "sha256": p.sha256, "why": "alice/sota is not attached"})).unwrap();
        assert!(champion_access(&ws, &comp, "a").unwrap().unwrap().attach.is_some());
        store::append_jsonl(&champion_access_log(&ws), &json!({"ts": now(), "task": "a", "sha256": p.sha256, "why": "public output changed: no a artifact"})).unwrap();
        let acc = champion_access(&ws, &comp, "a").unwrap().unwrap();
        assert!(acc.attach.is_none() && acc.why_kernel.unwrap().contains("public output changed"));
        std::thread::sleep(std::time::Duration::from_millis(5));
        let mut p2 = p.clone();
        p2.ts = now();
        bank_add(&ws, &p2).unwrap();
        assert!(champion_access(&ws, &comp, "a").unwrap().unwrap().attach.is_some());
    }

    #[test]
    fn probe_delta_changes_one_task_best_first() {
        let last = ScoredZip { tasks: [("a".to_string(), "s1".to_string()), ("b".to_string(), "t1".to_string()), ("c".to_string(), "u1".to_string())].into_iter().collect(), ..Default::default() };
        let champ: BTreeMap<String, (String, f64)> = [("a".to_string(), ("s2".to_string(), 50.0)), ("b".to_string(), ("t1".to_string(), 500.0)), ("c".to_string(), ("u2".to_string(), 4.0))].into_iter().collect();
        let costs: BTreeMap<String, f64> = [("a".to_string(), 55.0), ("b".to_string(), 500.0), ("c".to_string(), 8.0)].into_iter().collect();
        let d = probe_delta(&champ, &last, &costs);
        assert_eq!(d.iter().map(|x| x.0.as_str()).collect::<Vec<_>>(), vec!["c", "a"]);
    }

    #[test]
    fn licence_rules() {
        assert_eq!(licence_check("import numpy\n# build circuits\n", None).unwrap(), DEFAULT_LICENCE);
        assert!(licence_check("# Licensed under the Apache License, Version 2.0\n", None).is_ok());
        assert!(licence_check("# This notebook is licensed under GPL-3.0\n", None).is_err());
        assert!(licence_check("# Copyright 2026 X. All rights reserved.\n", None).is_err());
        assert!(licence_check("x = 1", Some("MIT")).is_err());
        assert!(licence_check("x = 1", Some("Apache 2.0")).is_ok());
        // Mentions of other words without a licence statement are fine.
        assert!(licence_check("gpl_like = 3  # unrelated comment\n", None).is_ok());
    }

    #[test]
    fn home_cap_evicts_refetchable_non_champions_oldest_first() {
        let d = tempfile::tempdir().unwrap();
        let (ws, _) = ws_with(d.path());
        let mk = |sha: &str, kaggle: bool, champ: bool| {
            let mut r = rec("a", sha, 5.0, Some(5.0), "exp");
            r.path = if kaggle { format!("kaggle:u/k:hk_artifacts/{sha}.zip") } else { "/x".into() };
            bank_add(&ws, &r).unwrap();
            if champ {
                promote(&ws, &r, "t").unwrap();
            }
            let p = artifact_store(&ws, "a", sha);
            paths::ensure_dir(p.parent().unwrap()).unwrap();
            std::fs::write(&p, vec![0u8; 1000]).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(20));
            p
        };
        let old = mk(&"1".repeat(64), true, false);
        let newer = mk(&"2".repeat(64), true, false);
        let champ = mk(&"3".repeat(64), true, true);
        let local = mk(&"4".repeat(64), false, false);
        assert_eq!(evict_local_copies(&ws, 500), 1000);
        assert!(!old.exists() && newer.exists(), "oldest first, only what is needed");
        assert_eq!(evict_local_copies(&ws, 1_000_000), 1000);
        assert!(champ.exists() && local.exists(), "champions and local-only copies are kept");
    }

    /// Local is light: `verify` and `extract` are refused before anything is spawned (the
    /// interpreter does not even exist here), with the Kaggle route; logged as `local_refused`.
    #[tokio::test]
    async fn run_tool_refuses_heavy_work_before_spawning() {
        let d = tempfile::tempdir().unwrap();
        let (ws, comp) = ws_with(d.path());
        for cmd in ["verify", "extract", "train"] {
            let e = run_tool(&ws, &comp, &[cmd.into(), "plan.json".into()]).await.unwrap_err().to_string();
            assert!(e.contains("not run locally") && e.contains("Kaggle verify kernel"), "{e}");
        }
        assert!(run_tool(&ws, &comp, &["frobnicate".into()]).await.unwrap_err().to_string().contains("unknown objective tool command"));
        let evs = crate::events::read_all::<Event>(&ws);
        assert_eq!(evs.iter().filter(|e| e.kind == "local_refused").count(), 3);
    }

    #[test]
    fn files_fingerprint_is_order_free() {
        let a = vec![("x".to_string(), 1u64, "d".to_string()), ("y".to_string(), 2, "e".to_string())];
        let b = vec![a[1].clone(), a[0].clone()];
        assert_eq!(files_fingerprint(&a), files_fingerprint(&b));
        // The slim mirror (local is light): only the evaluator's marker dirs and the simulator.
        let o = ObjectiveCfg { comp_markers: vec!["verifiers".into(), "sample_submission".into()], ..obj_cfg() };
        assert!(mirror_skips(&o, "sample_submission/dqi.kmb", 10) && mirror_skips(&o, "docs/paper.pdf", 1) && mirror_skips(&o, "paper.pdf", 1));
        assert!(!mirror_skips(&o, "verifiers/x.py", 1) && !mirror_skips(&o, "sample_submission/invsqrt.kmb", 1) && !mirror_skips(&o, "kickmix/kickmix.so", 1));
        assert!(mirror_skips(&o, "train/big.parquet", 1), "data outside the markers stays on Kaggle");
        assert!(mirror_skips(&o, "sample_submission/huge.kmb", 101 * 1024 * 1024), "over the local artifact cap");
    }

    #[test]
    fn goal_block_shows_headroom_and_yield() {
        let d = tempfile::tempdir().unwrap();
        let (ws, comp) = ws_with(d.path());
        bank_add(&ws, &rec("a", "s1", 50.0, Some(50.0), "exp")).unwrap();
        promote(&ws, &bank_find(&ws, "a", "s1").unwrap().unwrap(), "t").unwrap();
        let mut p = rec("a", "p1", 25.0, Some(25.0), "public");
        p.source = TaskSource { kind: "public".into(), public_ref: Some("x/y".into()), ..Default::default() };
        bank_add(&ws, &p).unwrap();
        store::append_jsonl(&ledger_tasks_path(&ws), &LedgerTaskRow { exp: "e0001".into(), ts: now(), task: "a".into(), log_ratios: Default::default(), log_gain: Some(0.1), promoted: true, candidates: vec![] }).unwrap();
        let g = goal_block(&ws, &comp).unwrap();
        assert!(g.contains("headroom ln 0.693"), "{g}");
        assert!(g.contains("yield +0.1000 over the last 1 run(s)"), "{g}");
        assert!(g.contains("calibration probe"), "{g}");
    }
}
