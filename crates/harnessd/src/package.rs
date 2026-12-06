//! Code competitions: the package job (docs/mechanics.md §2).
//!
//! Contract (`Comp.code`, user-approved at kickoff): CPU and GPU runtime limits, rerun hardware,
//! internet off, output file name, mode (file or the `kaggle_evaluation` gateway), the hidden
//! test row count and runtime noise. Each value must quote the Code Requirements page.
//!
//! Flow per package (`jobs/<exp>/package.json`), advanced one step per daemon tick on the harness
//! lane: [wheels] → push (offline, attaches the training kernels' `hk_model/`, rerun hardware) →
//! rehearse (Kaggle's required completed run doubles as the rehearsal; gate on projected runtime,
//! peak RAM, messy input and a valid output file) → submit (`competitions submit <comp> -k
//! user/slug -v <version> -f <file> -m "hk <exp> <sha>"`) → poll (`competitions submissions`,
//! never `--wait`) → scored or a failure class.
//!
//! Adapter competitions (`ScorerType::Adapter`) keep no trained model: their package is the
//! notebook `kit/adapter_package.py`, which retrains the champion (or each member of an adapter
//! blend, combined by the adapter's `combine`) inside the time limit through the pinned adapter
//! and writes the adapter's submission file. No training kernel is attached.
//!
//! The governor (`code_state.json`): at most one pending code submission per competition,
//! packages deduplicated by hash, a hash refused after 2 failures (and never retried unchanged),
//! timeouts scale future runtime projections by 1.25×.

use crate::kernel;
use crate::kjobs::{self, JobSpec, KStatus, Kaggle};
use crate::model::*;
use crate::ops;
use crate::paths::{self, Ws};
use crate::store;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CodeMode {
    /// The kernel writes the output file.
    #[default]
    File,
    /// `kaggle_evaluation` inference server: predict is served, the gateway writes the file.
    Gateway,
}

fn d_limit() -> f64 {
    9.0
}
fn d_output() -> String {
    "submission.csv".into()
}
fn d_rerun() -> String {
    "cpu".into()
}
fn d_ram() -> f64 {
    30.0
}
fn d_reserve() -> f64 {
    crate::gpu::PACKAGE_RESERVE_H
}

/// The Code Requirements contract. `quotes` maps each field set from the page to its quote.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CodeCfg {
    #[serde(default = "d_limit")]
    pub cpu_limit_h: f64,
    #[serde(default = "d_limit")]
    pub gpu_limit_h: f64,
    /// Rerun hardware: "cpu", "gpu" (T4×2) or a competition-only pool flag (also in `pools`).
    #[serde(default = "d_rerun")]
    pub rerun_accel: String,
    /// Must be false (internet off during the rerun).
    #[serde(default)]
    pub internet: bool,
    #[serde(default = "d_output")]
    pub output_file: String,
    #[serde(default)]
    pub mode: CodeMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway_module: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway_class: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gateway_paths: Vec<String>,
    /// Hidden test rows (asked at kickoff when the page doesn't say).
    #[serde(default)]
    pub hidden_rows: Option<u64>,
    /// Runtime noise of the rerun hardware, seconds.
    #[serde(default)]
    pub runtime_noise_s: f64,
    #[serde(default = "d_ram")]
    pub ram_gb: f64,
    /// Competition-only accelerator flags (package kernels of this competition only).
    #[serde(default)]
    pub pools: Vec<String>,
    #[serde(default = "d_reserve")]
    pub package_reserve_h: f64,
    #[serde(default)]
    pub quotes: BTreeMap<String, String>,
}

impl Default for CodeCfg {
    fn default() -> Self {
        CodeCfg {
            cpu_limit_h: d_limit(),
            gpu_limit_h: d_limit(),
            rerun_accel: d_rerun(),
            internet: false,
            output_file: d_output(),
            mode: CodeMode::File,
            gateway_module: None,
            gateway_class: None,
            gateway_paths: vec![],
            hidden_rows: None,
            runtime_noise_s: 0.0,
            ram_gb: d_ram(),
            pools: vec![],
            package_reserve_h: d_reserve(),
            quotes: BTreeMap::new(),
        }
    }
}

/// Fields that must quote the Code Requirements page.
pub const QUOTED: &[&str] = &["cpu_limit_h", "gpu_limit_h", "internet", "output_file", "mode"];

impl CodeCfg {
    pub fn uses_gpu(&self) -> bool {
        self.rerun_accel != "cpu"
    }
    /// The runtime limit of the rerun hardware, seconds.
    pub fn limit_s(&self) -> f64 {
        3600.0 * if self.uses_gpu() { self.gpu_limit_h } else { self.cpu_limit_h }
    }
    /// Contract problems: missing quotes, quotes not on the page, internet on, gateway without
    /// its module. Pure (pages = (name, text)).
    pub fn problems(&self, pages: &[(String, String)]) -> Vec<String> {
        let norm = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
        let mut out = vec![];
        for f in QUOTED {
            match self.quotes.get(*f) {
                None => out.push(format!("code.{f}: no quote from the Code Requirements page")),
                Some(q) if !pages.iter().any(|(_, t)| norm(t).contains(&norm(q))) => out.push(format!("code.{f}: quote not found on any page: \"{}\"", crate::kickoff::clip(q, 60))),
                _ => {}
            }
        }
        if self.internet {
            out.push("code.internet: package kernels run with internet off".into());
        }
        if self.mode == CodeMode::Gateway && (self.gateway_module.is_none() || self.gateway_class.is_none()) {
            out.push("code.mode gateway needs gateway_module and gateway_class".into());
        }
        if self.hidden_rows.is_none() {
            out.push("code.hidden_rows unknown: answer the kickoff question".into());
        }
        out
    }
}

// ---------------------------------------------------------------- rehearsal gate

pub const GATE_RUNTIME_SHARE: f64 = 0.7;
pub const GATE_RAM_SHARE: f64 = 0.8;
pub const GATE_MARGIN: f64 = 1.1;

/// Gate: projected runtime × scale × 1.1 + noise ≤ 70% of the limit, peak RAM ≤ 80%, a valid
/// output file, every messy input handled, no errors. Pure (`rep` = the HK_PACKAGE line).
pub fn rehearsal_gate(rep: &Value, cfg: &CodeCfg, scale: f64) -> std::result::Result<f64, Vec<String>> {
    let mut why = vec![];
    for e in rep["errors"].as_array().cloned().unwrap_or_default() {
        why.push(format!("error: {}", crate::kickoff::clip(e.as_str().unwrap_or(""), 300)));
    }
    let projected = rep["projected_s"].as_f64();
    let need = projected.map(|p| p * scale * GATE_MARGIN + cfg.runtime_noise_s);
    match need {
        Some(n) if n <= GATE_RUNTIME_SHARE * cfg.limit_s() => {}
        Some(n) => why.push(format!("projected runtime {n:.0}s (×{scale:.2} scale, ×1.1, + {:.0}s noise) is over 70% of the {:.0}s limit", cfg.runtime_noise_s, cfg.limit_s())),
        None => why.push("no runtime projection".into()),
    }
    match rep["peak_ram_mb"].as_f64() {
        Some(r) if r <= GATE_RAM_SHARE * cfg.ram_gb * 1024.0 => {}
        Some(r) => why.push(format!("peak RAM {r:.0} MB is over 80% of {:.0} GB", cfg.ram_gb)),
        None => {}
    }
    if rep["output_valid"].as_bool() != Some(true) {
        why.push(format!("output file not valid: {}", rep["output_note"].as_str().unwrap_or("not checked")));
    }
    for (k, v) in rep["messy"].as_object().cloned().unwrap_or_default() {
        if v.as_str() != Some("ok") {
            why.push(format!("messy input `{k}`: {}", crate::kickoff::clip(v.as_str().unwrap_or("?"), 200)));
        }
    }
    if why.is_empty() {
        Ok(need.unwrap_or(0.0))
    } else {
        Err(why)
    }
}

// ---------------------------------------------------------------- failures and the governor

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailClass {
    Timeout,
    ExceededCompute,
    ThrewException,
    ScoringError,
    Other,
}

impl FailClass {
    pub fn action(self) -> &'static str {
        match self {
            FailClass::Timeout => "future runtime projections ×1.25; this package is blocked until a faster one",
            FailClass::ExceededCompute => "fix RAM, disk or data-source use before resubmitting",
            FailClass::ThrewException => "rehearse again with harsher messy input; tombstone after 2",
            FailClass::ScoringError => "fix the output format",
            FailClass::Other => "unclassified failure",
        }
    }
}

/// Kaggle's submission error text → failure class. Pure.
pub fn classify(desc: &str) -> FailClass {
    let l = desc.to_lowercase();
    if l.contains("timeout") || l.contains("timed out") || l.contains("exceeded") && l.contains("time") {
        FailClass::Timeout
    } else if l.contains("exceeded allowed compute") || l.contains("allowed compute") || l.contains("out of memory") || l.contains("memory") && l.contains("exceed") || l.contains("disk") {
        FailClass::ExceededCompute
    } else if l.contains("threw exception") || l.contains("exception") || l.contains("error running") {
        FailClass::ThrewException
    } else if l.contains("scoring error") || l.contains("scoring") || l.contains("submission format") || l.contains("invalid submission") {
        FailClass::ScoringError
    } else {
        FailClass::Other
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum SubState {
    Pending,
    Scored(Option<f64>),
    Failed(FailClass, String),
}

/// One row of `competitions submissions --format json`. Pure.
pub fn sub_state(v: &Value) -> SubState {
    let status = v["status"].as_str().unwrap_or("").to_lowercase();
    let desc = v.get("errorDescription").or_else(|| v.get("error_description")).and_then(|x| x.as_str()).unwrap_or("").to_string();
    let score = v.get("publicScore").or_else(|| v.get("public_score")).and_then(|s| s.as_f64().or_else(|| s.as_str().and_then(|x| x.trim().parse().ok())));
    if status.contains("error") || status.contains("fail") || !desc.is_empty() {
        return SubState::Failed(classify(&desc), desc);
    }
    if status.contains("complete") {
        return SubState::Scored(score);
    }
    SubState::Pending
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PkgRec {
    pub exp: String,
    #[serde(default)]
    pub submitted: u32,
    #[serde(default)]
    pub failures: u32,
    #[serde(default)]
    pub classes: Vec<FailClass>,
    #[serde(default)]
    pub scored: Option<f64>,
    #[serde(default)]
    pub projected_s: Option<f64>,
    /// Timeout: blocked until a package projects faster than this.
    #[serde(default)]
    pub blocked_projected_s: Option<f64>,
    #[serde(default)]
    pub tombstoned: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CodeState {
    #[serde(default = "one")]
    pub runtime_scale: f64,
    #[serde(default)]
    pub packages: BTreeMap<String, PkgRec>,
    /// The one pending code submission (package hash).
    #[serde(default)]
    pub pending: Option<String>,
    /// Harshness of the messy-input rehearsal per exp (raised after an exception).
    #[serde(default)]
    pub harsh: BTreeMap<String, u32>,
    /// Final picks to package after the user approved the final-pick gate: (exp, gate id).
    #[serde(default)]
    pub finals_queue: Vec<(String, String)>,
}

fn one() -> f64 {
    1.0
}

impl Default for CodeState {
    fn default() -> Self {
        CodeState { runtime_scale: 1.0, packages: BTreeMap::new(), pending: None, harsh: BTreeMap::new(), finals_queue: vec![] }
    }
}

pub fn state_path(ws: &Ws) -> PathBuf {
    ws.root.join("code_state.json")
}

pub fn load_state(ws: &Ws) -> CodeState {
    store::load_json(&state_path(ws)).unwrap_or_default()
}

pub fn save_state(ws: &Ws, s: &CodeState) -> Result<()> {
    store::save_json(&state_path(ws), s)
}

/// May this package be submitted? Pure.
pub fn may_submit(st: &CodeState, sha: &str, projected_s: f64) -> std::result::Result<(), String> {
    if let Some(p) = &st.pending {
        return Err(format!("a code submission is already pending ({})", &p[..12.min(p.len())]));
    }
    let Some(r) = st.packages.get(sha) else { return Ok(()) };
    if r.scored.is_some() || (r.submitted > r.failures) {
        return Err("this package was already submitted (deduplicated by hash)".into());
    }
    if r.failures >= 2 || r.tombstoned {
        return Err(format!("package refused after {} failures", r.failures));
    }
    if let Some(b) = r.blocked_projected_s {
        if projected_s >= b {
            return Err(format!("timed out before: blocked until it projects under {b:.0}s"));
        }
    }
    if r.failures >= 1 && r.classes.last() != Some(&FailClass::Other) {
        return Err(format!("failed as {:?}: a failed package is never retried unchanged", r.classes.last().unwrap()));
    }
    Ok(())
}

/// Record a failed submission and apply its class's action. Returns the action text. Pure.
pub fn on_failure(st: &mut CodeState, sha: &str, exp: &str, class: FailClass, projected_s: Option<f64>) -> String {
    let r = st.packages.entry(sha.into()).or_insert_with(|| PkgRec { exp: exp.into(), ..Default::default() });
    r.failures += 1;
    r.classes.push(class);
    match class {
        FailClass::Timeout => {
            st.runtime_scale *= 1.25;
            r.blocked_projected_s = projected_s.or(r.projected_s).map(|p| p.max(1.0));
        }
        FailClass::ThrewException => {
            let h = st.harsh.entry(exp.into()).or_insert(0);
            *h += 1;
            let n = st.packages.values().filter(|p| p.exp == exp && p.classes.contains(&FailClass::ThrewException)).count();
            if n >= 2 {
                if let Some(r) = st.packages.get_mut(sha) {
                    r.tombstoned = true;
                }
            }
        }
        _ => {}
    }
    if st.pending.as_deref() == Some(sha) {
        st.pending = None;
    }
    class.action().to_string()
}

// ---------------------------------------------------------------- the package job

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Member {
    pub exp: String,
    pub weight: f64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PkgJob {
    pub exp: String,
    pub members: Vec<Member>,
    /// Blend rule of a blend spec (wave-2 E1, `blend::BlendKind::rule`): "mean" | "rank" |
    /// "logit" | "prob" | "threshold" | "argmax".
    #[serde(default)]
    pub blend: String,
    /// "threshold": the harness threshold on the blended P(positive).
    #[serde(default)]
    pub threshold: Option<f64>,
    /// "threshold" / "argmax": the class labels, in the kit's class order (negative, positive).
    #[serde(default)]
    pub classes: Vec<String>,
    /// "push" | "wheels" | "rehearse" | "submit" | "poll" | "done" | "failed"
    pub stage: String,
    #[serde(default)]
    pub via: String,
    #[serde(default)]
    pub package_sha: Option<String>,
    #[serde(default)]
    pub kref: Option<String>,
    #[serde(default)]
    pub version: Option<u32>,
    #[serde(default)]
    pub wheels: Vec<String>,
    #[serde(default)]
    pub wheels_kref: Option<String>,
    #[serde(default)]
    pub rehearsal: Option<Value>,
    #[serde(default)]
    pub gate: Vec<String>,
    #[serde(default)]
    pub projected_s: Option<f64>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub submitted_at: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default)]
    pub lb: Option<f64>,
    #[serde(default)]
    pub failure: Option<String>,
    #[serde(default)]
    pub gpu_reserved: bool,
    pub started: Option<chrono::DateTime<chrono::Utc>>,
    /// The `submit` gate this package waits on (G03), or the approved final-pick gate.
    #[serde(default)]
    pub submit_gate: Option<String>,
    /// The user approved the submission (a submit gate or the final-pick gate).
    #[serde(default)]
    pub approved: bool,
    /// Set (and saved) just before `competitions submit`: a tick that finds it set checks
    /// Kaggle's list for the message before submitting again.
    #[serde(default)]
    pub submitting_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Consecutive ticks the wheels/package kernel was not found or not readable.
    #[serde(default)]
    pub gone_rounds: u32,
    /// The file the package writes and submits, when it isn't the contract's (adapter packages
    /// record theirs at start).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_file: Option<String>,
}

/// Ticks a kernel may be not found / not readable before its job fails.
pub const GONE_ROUNDS: u32 = 3;

/// Does a status answer say the kernel is gone (not found, no access)? Pure.
pub fn status_says_gone(r: &Result<KStatus>) -> bool {
    match r {
        Ok(KStatus::Unknown(_)) => true,
        Err(e) => !kjobs::is_transient_err(e),
        _ => false,
    }
}

/// One more tick with the job's kernel gone; at GONE_ROUNDS the job fails, its pending row is
/// resolved and its GPU reservation cancelled.
fn gone_round(ws: &Ws, job: &mut PkgJob, kref: &str, mode: &str, why: &str) -> Result<Option<String>> {
    job.gone_rounds += 1;
    if job.gone_rounds < GONE_ROUNDS {
        save_job(ws, job)?;
        return Ok(Some(format!("package {}: {why} (round {} of {GONE_ROUNDS})", job.exp, job.gone_rounds)));
    }
    crate::step::resolve_pending_kernel(ws, &job.exp, mode, kref, false)?;
    if mode == "package" && job.gpu_reserved {
        crate::gpu::cancel(ws, &job.exp, kref, why)?;
        job.gpu_reserved = false;
    }
    job.stage = "failed".into();
    job.failure = Some(why.to_string());
    save_job(ws, job)?;
    ops::event(ws, "package_kernel_gone", json!({"exp": job.exp, "kref": kref, "mode": mode, "why": why}))?;
    Ok(job.failure.clone())
}

/// The package `sha` reached Kaggle as `msg`: log it, approve an [auto] gate, set the
/// governor's pending submission and move the job to `poll`.
fn record_submitted(ws: &Ws, job: &mut PkgJob, st: &mut CodeState, sha: &str, gate: &str, msg: &str) -> Result<Option<String>> {
    ops::log_submission(ws, &job.exp, gate, &job.via, msg)?;
    if !job.approved {
        if let Some(g) = ops::gates(ws)?.get(gate).cloned().filter(|g| g.status == GateStatus::Open) {
            ops::decide(ws, &g, GateStatus::Approved, json!({"kind": "package", "exp": job.exp, "via": "auto", "message": msg}))?;
        }
    }
    let r = st.packages.entry(sha.to_string()).or_insert_with(|| PkgRec { exp: job.exp.clone(), ..Default::default() });
    r.submitted += 1;
    r.projected_s = job.projected_s;
    st.pending = Some(sha.to_string());
    save_state(ws, st)?;
    job.message = Some(msg.to_string());
    job.submitted_at = Some(now());
    job.submitting_at = None;
    job.stage = "poll".into();
    save_job(ws, job)?;
    Ok(Some(format!("package {}: submitted ({msg})", job.exp)))
}

/// Seconds since the kernel `kref` of (exp, mode) was pushed: its last `Pending` row. Pure.
pub fn push_elapsed_s(rows: &[PendingRec], exp: &str, mode: &str, kref: &str, now: chrono::DateTime<chrono::Utc>) -> Option<f64> {
    rows.iter()
        .rev()
        .find(|r| r.exp == exp && r.mode == mode && r.kernel_ref == kref && r.status == PendingStatus::Pending)
        .map(|r| (now - r.ts).num_milliseconds().max(0) as f64 / 1000.0)
}

/// A submission that never appeared or never scored is given up after the rerun limit plus
/// this margin (hours), so `pending` doesn't block every later package.
pub const POLL_MARGIN_H: f64 = 6.0;

/// Has the poll of a code submission run out? Pure.
pub fn poll_expired(submitted_at: Option<chrono::DateTime<chrono::Utc>>, limit_s: f64, now: chrono::DateTime<chrono::Utc>) -> bool {
    submitted_at.map(|t| (now - t).num_seconds() as f64 > limit_s + POLL_MARGIN_H * 3600.0).unwrap_or(false)
}

/// After a `submitting` marker of age `age_s`: check Kaggle's list before submitting again;
/// not there yet and younger than this → wait (the list can lag).
pub const SUBMIT_RECHECK_S: i64 = 300;

pub fn job_path(ws: &Ws, exp: &str) -> PathBuf {
    ws.jobs_dir().join(exp).join("package.json")
}

pub fn load_job(ws: &Ws, exp: &str) -> Result<PkgJob> {
    store::load_json(&job_path(ws, exp))
}

fn save_job(ws: &Ws, j: &PkgJob) -> Result<()> {
    paths::ensure_dir(&ws.jobs_dir().join(&j.exp))?;
    store::save_json(&job_path(ws, &j.exp), j)
}

/// Package jobs not yet done, failed, rejected or refused.
pub fn active(ws: &Ws) -> Result<Vec<PkgJob>> {
    let mut v = vec![];
    let Ok(rd) = std::fs::read_dir(ws.jobs_dir()) else { return Ok(v) };
    for e in rd.flatten() {
        let p = e.path().join("package.json");
        if let Ok(j) = store::load_json::<PkgJob>(&p) {
            if !matches!(j.stage.as_str(), "done" | "failed" | "rejected" | "refused") {
                v.push(j);
            }
        }
    }
    v.sort_by(|a, b| a.started.cmp(&b.started));
    Ok(v)
}

/// Experiments whose package scored (final picks must be submissions that scored).
pub fn scored_exps(ws: &Ws) -> Vec<String> {
    load_state(ws).packages.values().filter(|p| p.scored.is_some()).map(|p| p.exp.clone()).collect()
}

/// A blend is a spec in code competitions: members plus holdout-fitted weights
/// (`jobs/<exp>/blend_spec.json`); a single experiment is one member.
pub fn members_for(ws: &Ws, exp: &str) -> Vec<Member> {
    let p = ws.jobs_dir().join(exp).join("blend_spec.json");
    if let Ok(v) = store::load_json::<Value>(&p) {
        if let Ok(m) = serde_json::from_value::<Vec<Member>>(v["members"].clone()) {
            if !m.is_empty() {
                return m;
            }
        }
    }
    // An adapter blend accepted before its spec was written: the members its kernel chose.
    if let Some(fin) = crate::adapter::blend_final_members(ws, exp) {
        let w = 1.0 / fin.len() as f64;
        return fin.into_iter().map(|e| Member { exp: e, weight: w }).collect();
    }
    vec![Member { exp: exp.into(), weight: 1.0 }]
}

/// With the label kinds' threshold and classes (wave-2 E1), the package cell blends the
/// members' `predict_proba` output and applies them.
pub fn write_blend_spec_with(ws: &Ws, exp: &str, members: &[Member], rule: &str, threshold: Option<f64>, classes: &[String]) -> Result<()> {
    paths::ensure_dir(&ws.jobs_dir().join(exp))?;
    store::save_json(&ws.jobs_dir().join(exp).join("blend_spec.json"), &json!({"members": members, "rule": rule, "threshold": threshold, "classes": classes}))
}

/// The training kernel ref of a member (its full run), from the ledger.
fn training_kref(ws: &Ws, exp: &str) -> Result<String> {
    let rows: Vec<LedgerRow> = store::read_jsonl(&ws.ledger())?;
    rows.iter().rev().find(|r| r.exp == exp && r.status == ExpStatus::Scored).and_then(|r| r.kernel_ref.clone()).with_context(|| format!("{exp} has no scored full run to attach"))
}

/// Short workspace slug used in kernel slugs (`hk-<s≤28>-...`).
pub fn short_slug(slug: &str) -> String {
    let s: String = slug.chars().take(28).collect();
    s.trim_end_matches('-').to_string()
}

/// The package kernel's config. Deterministic for the same members, contract and split.
pub fn package_config(comp: &Comp, holdout_ids: &[String], job: &PkgJob, harsh: u32) -> Result<Value> {
    let code = comp.code.as_ref().context("not a code competition (no Comp.code)")?;
    Ok(json!({
        "competition": comp.competition, "slug": comp.slug, "exp": job.exp, "mode": "package",
        "id_col": comp.id_col, "target_cols": comp.target_cols, "task": comp.task, "metric": comp.metric,
        "direction": comp.direction, "seed": comp.seed,
        "train_file": comp.train_file, "test_file": comp.test_file, "sample_submission": comp.sample_submission,
        "exclude_features": comp.exclude_features.iter().map(|e| e.column.clone()).collect::<Vec<_>>(),
        "output_file": code.output_file, "code_mode": code.mode, "gateway_module": code.gateway_module,
        "gateway_class": code.gateway_class, "gateway_paths": code.gateway_paths,
        "hidden_rows": code.hidden_rows, "harsh": harsh, "members": job.members, "blend": if job.blend.is_empty() { "mean" } else { job.blend.as_str() },
        "threshold": job.threshold, "classes": job.classes,
        "wheels": job.wheels, "holdout_b64": kernel::ids_b64(holdout_ids)?, "kit_sha": kernel::package_kit_sha(),
        "device": if code.uses_gpu() { "cuda" } else { "cpu" }, "time_budget_s": code.limit_s(),
    }))
}

fn is_adapter(comp: &Comp) -> bool {
    comp.scorer == ScorerType::Adapter
}

/// The file an adapter package writes and submits: the Code Requirements output file; an
/// adapter that declares `SUBMISSION_FILE` must name the same file. Pure.
pub fn adapter_output_file(src: &str, code: &CodeCfg) -> std::result::Result<String, String> {
    match crate::adapter::py_const(src, "SUBMISSION_FILE") {
        Some(f) if !f.is_empty() && f != code.output_file => Err(format!("the adapter's SUBMISSION_FILE `{f}` is not the Code Requirements output file `{}`", code.output_file)),
        _ => Ok(code.output_file.clone()),
    }
}

/// The units an adapter package trains on: every labelled unit, the fit side (fold ≥ 0) and
/// the holdout (open and vault). Selection is over when a package is built, so the holdout's
/// labels only add training data; for retrieval and library methods each held-out structure is
/// one more candidate the hidden test can match. Gap rows of a time split (-2) stay out. Pure.
pub fn adapter_fit_uids(split: &kernel::Split) -> Vec<String> {
    let mut v: Vec<String> = split.folds.iter().filter(|(_, f)| **f >= 0).map(|(u, _)| u.clone()).collect();
    for u in &split.holdout_ids {
        if !split.folds.contains_key(u) {
            v.push(u.clone());
        }
    }
    v
}

/// The adapter package notebook's config. Deterministic for the same members, contract and split.
pub fn adapter_package_config(comp: &Comp, fit_ids: &[String], job: &PkgJob, harsh: u32, output_file: &str) -> Result<Value> {
    let code = comp.code.as_ref().context("not a code competition (no Comp.code)")?;
    Ok(json!({
        "competition": comp.competition, "slug": comp.slug, "exp": job.exp, "mode": "package", "seed": comp.seed,
        "output_file": output_file, "hidden_rows": code.hidden_rows, "harsh": harsh, "members": job.members,
        "wheels": job.wheels, "fit_b64": kernel::ids_b64(fit_ids)?, "kit_sha": store::sha256_hex(crate::adapter::PACKAGE.as_bytes()),
        "device": if code.uses_gpu() { "cuda" } else { "cpu" }, "time_budget_s": code.limit_s(),
    }))
}

fn member_sources(ws: &Ws, job: &PkgJob) -> Result<Vec<(String, String)>> {
    let mut sources = vec![];
    for m in &job.members {
        let src = std::fs::read_to_string(ws.exp_dir(&m.exp).join("solution.py")).with_context(|| format!("{} has no solution.py", m.exp))?;
        let src = format!("{}{src}", crate::hklib::kernel_preamble(ws, &src)?);
        sources.push((m.exp.clone(), src));
    }
    Ok(sources)
}

/// An adapter competition's package notebook: (code, package hash = sha256 of the code, which
/// holds everything it runs).
pub fn assemble_adapter(ws: &Ws, comp: &Comp, job: &PkgJob, harsh: u32) -> Result<(String, String)> {
    let src = crate::adapter::pinned(ws, comp)?;
    let code = comp.code.as_ref().context("not a code competition (no Comp.code)")?;
    let out = adapter_output_file(&src, code).map_err(anyhow::Error::msg)?;
    let split = crate::step::load_split(ws)?;
    let cfg = adapter_package_config(comp, &adapter_fit_uids(&split), job, harsh, &out)?;
    let script = crate::adapter::assemble_package(&src, &cfg, &member_sources(ws, job)?)?;
    let h = store::sha256_hex(script.as_bytes());
    Ok((script, h))
}

/// Assemble the package for a job: (code, package hash).
pub fn assemble(ws: &Ws, comp: &Comp, job: &PkgJob, harsh: u32) -> Result<(String, String)> {
    if is_adapter(comp) {
        return assemble_adapter(ws, comp, job, harsh);
    }
    let split = crate::step::load_split(ws)?;
    let sources = member_sources(ws, job)?;
    let cfg = package_config(comp, &split.holdout_ids, job, harsh)?;
    let code = kernel::assemble_package(&cfg, &sources)?;
    // The hash covers the package code and the members' model manifests (same code, same models).
    let mut h = store::sha256_hex(code.as_bytes());
    for m in &job.members {
        if let Ok(man) = std::fs::read(ws.jobs_dir().join(&m.exp).join("full").join("out").join("hk_model").join("manifest.json")) {
            h = store::sha256_hex(format!("{h}{}", store::sha256_hex(&man)).as_bytes());
        }
    }
    Ok((code, h))
}

/// `competitions submit` argv for a code competition (built here, run by kjobs). Pure.
pub fn submit_args(competition: &str, kref: &str, version: u32, file: &str, msg: &str) -> Vec<String> {
    ["competitions", "submit", competition, "-k", kref, "-v", &version.to_string(), "-f", file, "-m", msg].iter().map(|s| s.to_string()).collect()
}

/// Start a package job for `exp` (a scored experiment, or a blend with a spec). Refused while
/// another package job of the competition is active (the harness lane holds one at a time).
pub fn start(ws: &Ws, comp: &Comp, exp: &str, via: &str) -> Result<PkgJob> {
    if comp.code.is_none() {
        bail!("{} is not a code competition", ws.slug);
    }
    if let Some(a) = active(ws)?.first() {
        bail!("package job {} is still running ({})", a.exp, a.stage);
    }
    let members = members_for(ws, exp);
    let mut output_file = None;
    if is_adapter(comp) {
        // Retrained inside the notebook: the members' sources, no saved model to attach.
        let src = crate::adapter::pinned(ws, comp)?;
        if members.len() > 1 && !crate::adapter::has_combine(&src) {
            bail!("{exp} blends {} members but the adapter defines no combine()", members.len());
        }
        for m in &members {
            if !ws.exp_dir(&m.exp).join("solution.py").exists() {
                bail!("{} has no solution.py to retrain in the package", m.exp);
            }
        }
        output_file = Some(adapter_output_file(&src, comp.code.as_ref().context("not a code competition")?).map_err(anyhow::Error::msg)?);
    } else {
        for m in &members {
            training_kref(ws, &m.exp)?;
        }
    }
    let spec = store::load_json::<Value>(&ws.jobs_dir().join(exp).join("blend_spec.json")).ok();
    let blend = spec.as_ref().and_then(|v| v["rule"].as_str().map(String::from)).unwrap_or_else(|| "mean".into());
    let threshold = spec.as_ref().and_then(|v| v["threshold"].as_f64());
    let classes: Vec<String> = spec.as_ref().and_then(|v| serde_json::from_value(v["classes"].clone()).ok()).unwrap_or_default();
    let job = PkgJob { exp: exp.into(), members, blend, threshold, classes, stage: "push".into(), via: via.into(), started: Some(now()), output_file, ..Default::default() };
    save_job(ws, &job)?;
    ops::event(ws, "package_start", json!({"exp": exp, "via": via, "members": job.members}))?;
    Ok(job)
}

/// The user approved a package's `submit` gate (ops::gate_decide): the job may submit.
pub fn approve_gate(ws: &Ws, g: &Gate) -> Result<()> {
    let exp = g.data["exp"].as_str().context("package gate without exp")?;
    let mut job = load_job(ws, exp)?;
    if job.submit_gate.as_deref() != Some(g.id.as_str()) {
        bail!("package job of {exp} waits on {:?}, not {}", job.submit_gate, g.id);
    }
    job.approved = true;
    job.via = "user".into();
    save_job(ws, &job)
}

/// A package's `submit` gate was rejected: the job ends (no submission).
pub fn reject_gate(ws: &Ws, g: &Gate) -> Result<()> {
    let Some(exp) = g.data["exp"].as_str() else { return Ok(()) };
    let Ok(mut job) = load_job(ws, exp) else { return Ok(()) };
    if job.submit_gate.as_deref() == Some(g.id.as_str()) && job.stage == "await_gate" {
        job.stage = "rejected".into();
        save_job(ws, &job)?;
        ops::event(ws, "package_rejected", json!({"exp": exp, "gate": g.id}))?;
    }
    Ok(())
}

/// The final-pick gate was approved with unscored picks (G02/G03): package them one at a time,
/// each pre-approved by that gate. Returns the job started now, if any.
pub fn start_finals(ws: &Ws, comp: &Comp, picks: &[String], gate: &str) -> Result<Option<String>> {
    let mut st = load_state(ws);
    for p in picks {
        if !st.finals_queue.iter().any(|(e, _)| e == p) {
            st.finals_queue.push((p.clone(), gate.to_string()));
        }
    }
    save_state(ws, &st)?;
    next_final(ws, comp)
}

/// Start the next queued final pick when the harness lane is free.
fn next_final(ws: &Ws, comp: &Comp) -> Result<Option<String>> {
    if !active(ws)?.is_empty() {
        return Ok(None);
    }
    let mut st = load_state(ws);
    let Some((exp, gate)) = st.finals_queue.first().cloned() else { return Ok(None) };
    st.finals_queue.remove(0);
    save_state(ws, &st)?;
    let _ = std::fs::remove_file(job_path(ws, &exp));
    let mut job = start(ws, comp, &exp, "final_user")?;
    job.submit_gate = Some(gate);
    job.approved = true;
    save_job(ws, &job)?;
    Ok(Some(exp))
}

/// What the package job may do at its submit stage (G03). Pure.
#[derive(Debug, PartialEq)]
pub enum SubmitAuth {
    /// Approved (by the user's gate, or the final-pick gate): submit within the full cap.
    User,
    /// An automatic LB probe within the auto-probe budget: self-approve like a file probe.
    Auto,
    /// Open a `submit` gate and wait.
    NeedsGate(String),
}

/// `probes_today`: automatic probes already submitted today (for `max_probes_per_day`).
pub fn submit_auth(job: &PkgJob, comp: &Comp, used: usize, reserve: u32, probes_today: usize) -> SubmitAuth {
    if job.approved {
        return SubmitAuth::User;
    }
    let probe_limit = comp.autonomy.max_probes_per_day.filter(|&m| probes_today >= m as usize);
    if job.via == "auto" && comp.autonomy.auto_lb_probe && probe_limit.is_none() && ops::budget_allows(comp.daily_submission_cap, reserve, used, 1, true) {
        return SubmitAuth::Auto;
    }
    let why = if job.via != "auto" {
        "a package submission needs your approval".to_string()
    } else if !comp.autonomy.auto_lb_probe {
        "automatic LB probes are off".to_string()
    } else if let Some(m) = probe_limit {
        format!("automatic probe limit: {probes_today} of {m} today")
    } else {
        format!("daily budget: {used} used of {} (reserve {reserve})", comp.daily_submission_cap)
    };
    SubmitAuth::NeedsGate(why)
}

fn pkg_slug(ws: &Ws, exp: &str) -> String {
    format!("hk-{}-{exp}-p", short_slug(&ws.slug))
}

/// Pip requirements for missing imports, pinned from the training manifests' `pip freeze`. Pure.
pub fn wheel_reqs(missing: &[String], freeze: &[String]) -> Vec<String> {
    let alias: BTreeMap<&str, &str> = [("sklearn", "scikit-learn"), ("cv2", "opencv-python"), ("PIL", "pillow"), ("yaml", "pyyaml"), ("skimage", "scikit-image")].into_iter().collect();
    let mut out = vec![];
    for m in missing {
        let dist = alias.get(m.as_str()).copied().unwrap_or(m.as_str()).to_lowercase().replace('_', "-");
        let pinned = freeze.iter().find(|l| l.to_lowercase().replace('_', "-").starts_with(&format!("{dist}==")));
        let r = pinned.cloned().unwrap_or(dist);
        if !out.contains(&r) {
            out.push(r);
        }
    }
    out
}

fn wheels_hash(reqs: &[String]) -> String {
    store::sha256_hex(reqs.join("\n").as_bytes())[..8].to_string()
}

/// One step of the active package job (non-blocking). Returns a line for the log when something
/// happened.
pub async fn advance(ws: &Ws, comp: &Comp, kg: &Kaggle) -> Result<Option<String>> {
    if let Some(e) = next_final(ws, comp)? {
        return Ok(Some(format!("package {e}: final pick packaging started")));
    }
    let Some(mut job) = active(ws)?.into_iter().next() else { return Ok(None) };
    let code = comp.code.clone().context("not a code competition")?;
    let out_file = job.output_file.clone().unwrap_or_else(|| code.output_file.clone());
    match job.stage.as_str() {
        "push" => {
            let mut st = load_state(ws);
            let harsh = st.harsh.get(&job.exp).copied().unwrap_or(0);
            let (src, sha) = assemble(ws, comp, &job, harsh)?;
            if let Some(r) = st.packages.get(&sha) {
                if r.failures >= 2 || r.tombstoned || r.scored.is_some() {
                    job.stage = "failed".into();
                    job.failure = Some(format!("package {} refused by the governor (failures {}, scored {:?})", &sha[..12], r.failures, r.scored));
                    save_job(ws, &job)?;
                    return Ok(job.failure.clone());
                }
            }
            let mut sources: Vec<String> = vec![];
            if !is_adapter(comp) {
                for m in &job.members {
                    sources.push(training_kref(ws, &m.exp)?);
                }
            }
            if let Some(w) = &job.wheels_kref {
                sources.push(w.clone());
            }
            let use_gpu = code.uses_gpu();
            let accel = crate::gpu::choose_accel(comp, "package", use_gpu, &comp.competition);
            let timeout = Duration::from_secs(code.limit_s().min(12.0 * 3600.0) as u64);
            if use_gpu {
                let q = crate::gpu::quota(kg).await?;
                match crate::gpu::admit_for(ws, comp, timeout.as_secs_f64() / 3600.0 / crate::gpu::RESERVE_FACTOR, &q, "package") {
                    crate::gpu::Admission::Admit { .. } => {}
                    crate::gpu::Admission::Wait { why, .. } | crate::gpu::Admission::Refuse(why) => return Ok(Some(format!("package {}: GPU waits: {why}", job.exp))),
                }
            }
            let slug = pkg_slug(ws, &job.exp);
            let mut spec = JobSpec { slug: slug.clone(), title: slug.clone(), code: src, competition_sources: vec![comp.competition.clone()], dataset_sources: vec![], kernel_sources: sources, model_sources: vec![], accel: accel.clone(), internet: false, docker_image: None };
            // Public notebook inputs (nbinputs.rs) the packaged experiment and its members ran with.
            let mut exps: Vec<&str> = vec![job.exp.as_str()];
            exps.extend(job.members.iter().map(|m| m.exp.as_str()));
            crate::nbinputs::attach(&mut spec, &crate::nbinputs::of_exps(ws, comp, &exps));
            kjobs::check_sources_harness(&spec, &comp.competition, &comp.allowed_sources, kg.username(), &short_slug(&ws.slug), &[])?;
            let dir = ws.jobs_dir().join(&job.exp).join("package");
            let q_before = if use_gpu { crate::gpu::quota(kg).await.ok().map(|q| q.used_h) } else { None };
            let (kref, version) = kg.push_timed_versioned(&spec, &dir.join("push"), timeout).await?;
            crate::step::append_pending_kernel(ws, &job.exp, "package", &kref, None, &accel, timeout.as_secs())?;
            if use_gpu {
                crate::gpu::reserve(ws, &job.exp, &kref, &accel, timeout.as_secs_f64() / 3600.0, q_before, "package")?;
                job.gpu_reserved = true;
            }
            st.packages.entry(sha.clone()).or_insert_with(|| PkgRec { exp: job.exp.clone(), ..Default::default() });
            save_state(ws, &st)?;
            job.package_sha = Some(sha);
            job.kref = Some(kref.clone());
            job.version = version;
            job.stage = "rehearse".into();
            save_job(ws, &job)?;
            Ok(Some(format!("package {}: pushed {kref} v{}", job.exp, version.map(|v| v.to_string()).unwrap_or("?".into()))))
        }
        "wheels" => {
            let kref = match job.wheels_kref.clone() {
                Some(k) => k,
                None => {
                    let slug = format!("hk-{}-wheels-{}", short_slug(&ws.slug), wheels_hash(&job.wheels));
                    let spec = JobSpec { slug: slug.clone(), title: slug, code: kernel::assemble_wheels(&job.wheels), competition_sources: vec![], dataset_sources: vec![], kernel_sources: vec![], model_sources: vec![], accel: kjobs::Accel::Cpu, internet: true, docker_image: None };
                    let dir = ws.jobs_dir().join(&job.exp).join("wheels");
                    let k = kjobs::with_comp_key(&comp.competition, kg.push_timed(&spec, &dir.join("push"), Duration::from_secs(1800))).await?;
                    crate::step::append_pending_kernel(ws, &job.exp, "wheels", &k, None, &kjobs::Accel::Cpu, 1800)?;
                    job.wheels_kref = Some(k.clone());
                    save_job(ws, &job)?;
                    return Ok(Some(format!("package {}: wheels kernel {k} for {}", job.exp, job.wheels.join(" "))));
                }
            };
            let st = kg.status(&kref).await;
            if status_says_gone(&st) {
                let why = match &st {
                    Ok(s) => format!("{s:?}"),
                    Err(e) => format!("{e:#}"),
                };
                return gone_round(ws, &mut job, &kref, "wheels", &format!("wheels kernel {kref} is gone: {why}"));
            }
            job.gone_rounds = 0;
            match st {
                Ok(KStatus::Complete) => {
                    crate::step::resolve_pending_kernel(ws, &job.exp, "wheels", &kref, true)?;
                    job.stage = "push".into();
                    save_job(ws, &job)?;
                    Ok(Some(format!("package {}: wheels ready", job.exp)))
                }
                Ok(s) if s.is_terminal() => {
                    crate::step::resolve_pending_kernel(ws, &job.exp, "wheels", &kref, false)?;
                    job.stage = "failed".into();
                    job.failure = Some(format!("wheels kernel ended {s:?}"));
                    save_job(ws, &job)?;
                    Ok(job.failure.clone())
                }
                _ => Ok(None),
            }
        }
        "rehearse" => {
            let kref = job.kref.clone().context("rehearse without a kernel")?;
            let st = kg.status(&kref).await;
            if status_says_gone(&st) {
                let why = match &st {
                    Ok(s) => format!("{s:?}"),
                    Err(e) => format!("{e:#}"),
                };
                return gone_round(ws, &mut job, &kref, "package", &format!("package kernel {kref} is gone: {why}"));
            }
            match st {
                Ok(s) if s.is_terminal() => {}
                _ => return Ok(None),
            }
            let out = ws.jobs_dir().join(&job.exp).join("package").join("out");
            let _ = std::fs::remove_dir_all(&out);
            let o = match kg.collect(&kref, &out, Duration::from_secs(600), &[out_file.as_str()]).await {
                Ok(o) => o,
                Err(e) if kjobs::is_disk_refusal(&e) => return Ok(Some(format!("package {}: rehearsal finished; waiting for disk space to collect it: {e:#}", job.exp))),
                Err(e) if kjobs::is_transient_err(&e) => return Err(e),
                Err(e) => return gone_round(ws, &mut job, &kref, "package", &format!("package kernel {kref} could not be collected: {e:#}")),
            };
            job.gone_rounds = 0;
            crate::step::resolve_pending_kernel(ws, &job.exp, "package", &kref, o.status == KStatus::Complete)?;
            std::fs::write(ws.jobs_dir().join(&job.exp).join("package").join("log.txt"), store::tail(&o.log_text, 200_000))?;
            if job.gpu_reserved {
                // Billed for the kernel session (push → seen finished), not the collect call.
                let rows: Vec<PendingRec> = store::read_jsonl(&crate::step::pending_path(ws)).unwrap_or_default();
                let elapsed_s = push_elapsed_s(&rows, &job.exp, "package", &kref, now()).unwrap_or(o.elapsed_s);
                if let Err(e) = crate::gpu::settle(ws, &job.exp, &kref, elapsed_s, kg).await {
                    println!("gpu settle {kref}: {e:#}");
                }
            }
            let rep = kernel::parse_package(&o.log_text).unwrap_or_else(|| json!({"errors": [format!("package kernel ended {:?} without HK_PACKAGE: {}", o.status, store::tail(&o.log_tail, 1500))]}));
            let missing: Vec<String> = rep["missing_imports"].as_array().cloned().unwrap_or_default().iter().filter_map(|x| x.as_str().map(String::from)).collect();
            if !missing.is_empty() && job.wheels_kref.is_none() {
                let mut freeze = vec![];
                for m in &job.members {
                    if let Ok(man) = store::load_json::<Value>(&ws.jobs_dir().join(&m.exp).join("full").join("out").join("hk_model").join("manifest.json")) {
                        freeze.extend(man["pip_freeze"].as_array().cloned().unwrap_or_default().iter().filter_map(|x| x.as_str().map(String::from)));
                    }
                }
                job.wheels = wheel_reqs(&missing, &freeze);
                job.stage = "wheels".into();
                job.rehearsal = Some(rep);
                save_job(ws, &job)?;
                return Ok(Some(format!("package {}: the image lacks {}; building wheels", job.exp, missing.join(", "))));
            }
            let scale = load_state(ws).runtime_scale;
            match rehearsal_gate(&rep, &code, scale) {
                Ok(p) => {
                    job.projected_s = Some(p);
                    job.stage = "submit".into();
                }
                Err(why) => {
                    job.gate = why.clone();
                    job.stage = "failed".into();
                    job.failure = Some(format!("rehearsal gate: {}", why.join("; ")));
                }
            }
            job.rehearsal = Some(rep.clone());
            save_job(ws, &job)?;
            let mut card: Value = store::load_json(&ws.cards_dir().join(format!("{}.json", job.exp))).unwrap_or(json!({}));
            card["package"] = json!({"kernel": kref, "version": job.version, "sha": job.package_sha, "rehearsal": rep, "gate": job.gate, "projected_s": job.projected_s});
            store::save_json(&ws.cards_dir().join(format!("{}.json", job.exp)), &card)?;
            ops::event(ws, "package_rehearsal", json!({"exp": job.exp, "ok": job.stage == "submit", "gate": job.gate, "projected_s": job.projected_s}))?;
            Ok(Some(format!("package {}: rehearsal {}", job.exp, if job.stage == "submit" { "passed".to_string() } else { job.failure.clone().unwrap_or_default() })))
        }
        "await_gate" => {
            // Waiting for the user's decision on the package's submit gate.
            let Some(gid) = job.submit_gate.clone() else {
                job.stage = "submit".into();
                save_job(ws, &job)?;
                return Ok(None);
            };
            match ops::gates(ws)?.get(&gid).map(|g| g.status) {
                Some(GateStatus::Approved) => {
                    job.approved = true;
                    job.via = "user".into();
                    job.stage = "submit".into();
                    save_job(ws, &job)?;
                    Ok(Some(format!("package {}: {gid} approved", job.exp)))
                }
                Some(GateStatus::Rejected) | None => {
                    job.stage = "rejected".into();
                    save_job(ws, &job)?;
                    Ok(Some(format!("package {}: {gid} rejected; not submitted", job.exp)))
                }
                Some(GateStatus::Open) => {
                    if job.approved {
                        job.stage = "submit".into();
                        save_job(ws, &job)?;
                    }
                    Ok(None)
                }
            }
        }
        "submit" => {
            // G10: the kill switch, recorded (the job ends as "refused", not "failed").
            if let Err(e) = ops::submit_guard(ws, &format!("package {}", job.exp), job.submit_gate.as_deref().unwrap_or("package")) {
                job.stage = "refused".into();
                job.message = Some(format!("{e:#}"));
                save_job(ws, &job)?;
                return Ok(Some(format!("package {}: rehearsal passed; {e:#}", job.exp)));
            }
            let sha = job.package_sha.clone().context("no package hash")?;
            let mut st = load_state(ws);
            // An earlier attempt ended unclearly: did it reach Kaggle?
            if let Some(t0) = job.submitting_at {
                let msg = format!("hk {} {}", job.exp, &sha[..12]);
                let subs = kg.submissions(&comp.competition).await?;
                if subs.iter().any(|s| s.get("description").and_then(|d| d.as_str()) == Some(msg.as_str())) {
                    let gate = job.submit_gate.clone().unwrap_or_else(|| "package".into());
                    return record_submitted(ws, &mut job, &mut st, &sha, &gate, &msg);
                }
                if now() - t0 < chrono::Duration::seconds(SUBMIT_RECHECK_S) {
                    return Ok(None);
                }
            }
            if let Err(why) = may_submit(&st, &sha, job.projected_s.unwrap_or(0.0)) {
                if why.contains("pending") {
                    return Ok(None);
                }
                job.stage = "failed".into();
                job.failure = Some(why.clone());
                save_job(ws, &job)?;
                return Ok(Some(format!("package {}: {why}", job.exp)));
            }
            let used = ops::submissions_used_today(ws, comp, Some(kg)).await?;
            // The reserve, opened in the late window; the last two days keep 2 for the finals.
            let reserve = ops::auto_reserve(comp, now());
            // G03: the same policy as file submissions. An automatic LB probe within the auto
            // budget self-approves (gate `via: auto`); anything else waits for a submit gate.
            let gate = match submit_auth(&job, comp, used, reserve, ops::auto_probes_today(ws).unwrap_or(0)) {
                SubmitAuth::User => job.submit_gate.clone().unwrap_or_else(|| "package".into()),
                SubmitAuth::Auto => {
                    // The [auto] gate of an earlier, unfinished attempt is reused (never a second one).
                    let gates = ops::gates(ws)?;
                    match job.submit_gate.clone().filter(|id| gates.get(id).map(|g| g.status == GateStatus::Open).unwrap_or(false)) {
                        Some(id) => id,
                        None => {
                            let id = ops::open_gate(ws, "submit", &format!("LB probe (code) {} [auto]", job.exp), json!({"kind": "package", "exp": job.exp, "sha256": sha, "via": "auto", "kref": job.kref, "version": job.version}))?;
                            job.submit_gate = Some(id.clone());
                            save_job(ws, &job)?;
                            id
                        }
                    }
                }
                SubmitAuth::NeedsGate(why) => {
                    let id = ops::open_gate(ws, "submit", &format!("Code submission {} (package {})", job.exp, &sha[..12]), json!({"kind": "package", "exp": job.exp, "sha256": sha, "kref": job.kref, "version": job.version, "projected_s": job.projected_s, "why": why}))?;
                    job.submit_gate = Some(id.clone());
                    job.stage = "await_gate".into();
                    save_job(ws, &job)?;
                    ops::notify_level(crate::slackfmt::Level::Thread, &format!("hk {}: code submission of {} waits for you ({id})", ws.slug, job.exp), &why);
                    return Ok(Some(format!("package {}: {why}; gate {id}", job.exp)));
                }
            };
            let automatic = !job.approved;
            if !ops::budget_allows(comp.daily_submission_cap, reserve, used, 1, automatic) {
                return Ok(Some(format!("package {}: daily submission budget used ({used} of {}, reserve {reserve}); waiting", job.exp, comp.daily_submission_cap)));
            }
            let kref = job.kref.clone().context("no package kernel")?;
            let version = job.version.context("the package kernel's version is unknown (push output had none)")?;
            let msg = format!("hk {} {}", job.exp, &sha[..12]);
            // The gate and the marker are saved before the call: an error (or a crash) leaves
            // them, and the next tick checks Kaggle's list before submitting again.
            job.submitting_at = Some(now());
            save_job(ws, &job)?;
            kg.submit_code(&comp.competition, &kref, version, &out_file, &msg).await?;
            record_submitted(ws, &mut job, &mut st, &sha, &gate, &msg)
        }
        "poll" => {
            let msg = job.message.clone().context("poll without a message")?;
            let sha = job.package_sha.clone().unwrap_or_default();
            let subs = kg.submissions(&comp.competition).await?;
            let found = subs.iter().find(|s| s.get("description").and_then(|d| d.as_str()) == Some(msg.as_str()));
            let mut st = load_state(ws);
            // Never seen, or never scored, long past the rerun limit: the outcome is unknown;
            // the pending slot is freed so later packages aren't blocked forever.
            if found.map(|s| sub_state(s) == SubState::Pending).unwrap_or(true) && poll_expired(job.submitted_at, code.limit_s(), now()) {
                if st.pending.as_deref() == Some(sha.as_str()) {
                    st.pending = None;
                    save_state(ws, &st)?;
                }
                let why = format!("submission {msg} {} after the {:.1} h rerun limit + {POLL_MARGIN_H} h; outcome unknown", if found.is_some() { "still pending" } else { "never appeared on Kaggle" }, code.limit_s() / 3600.0);
                job.stage = "failed".into();
                job.failure = Some(why.clone());
                save_job(ws, &job)?;
                ops::event(ws, "package_unknown", json!({"exp": job.exp, "sha": sha, "message": msg, "why": why}))?;
                return Ok(Some(format!("package {}: {why}", job.exp)));
            }
            let Some(s) = found else {
                return Ok(None);
            };
            match sub_state(s) {
                SubState::Pending => Ok(None),
                SubState::Scored(lb) => {
                    let r = st.packages.entry(sha.clone()).or_insert_with(|| PkgRec { exp: job.exp.clone(), ..Default::default() });
                    r.scored = Some(lb.unwrap_or(f64::NAN));
                    st.pending = None;
                    save_state(ws, &st)?;
                    job.lb = lb;
                    job.stage = "done".into();
                    save_job(ws, &job)?;
                    if let Some(l) = lb {
                        let rows: Vec<LedgerRow> = store::read_jsonl(&ws.ledger())?;
                        let h = rows.iter().rev().find(|r| r.exp == job.exp).and_then(|r| r.holdout);
                        ops::record_lb(ws, &job.exp, h, l)?;
                    }
                    ops::event(ws, "package_scored", json!({"exp": job.exp, "lb": lb, "sha": sha}))?;
                    Ok(Some(format!("package {}: scored {}", job.exp, lb.map(|l| format!("{l:.5}")).unwrap_or("(no public score)".into()))))
                }
                SubState::Failed(class, desc) => {
                    let action = on_failure(&mut st, &sha, &job.exp, class, job.projected_s);
                    let tomb = st.packages.get(&sha).map(|p| p.tombstoned).unwrap_or(false);
                    save_state(ws, &st)?;
                    job.stage = "failed".into();
                    job.failure = Some(format!("{class:?}: {desc}"));
                    save_job(ws, &job)?;
                    if tomb {
                        crate::ideas::add_tombstone(ws, &format!("package of {} throws on Kaggle's hidden rerun", job.exp), &format!("threw exception twice: {desc}"), vec![job.exp.clone()], "harness")?;
                    }
                    ops::event(ws, "package_failed", json!({"exp": job.exp, "class": class, "desc": desc, "action": action}))?;
                    ops::notify(&format!("hk {}: code submission of {} failed ({class:?})", ws.slug, job.exp), &format!("{desc}\nNext: {action}"));
                    // An exception: rehearse again with harsher messy input.
                    if class == FailClass::ThrewException && !tomb {
                        let _ = std::fs::remove_file(job_path(ws, &job.exp));
                        start(ws, comp, &job.exp, &job.via)?;
                    }
                    Ok(Some(format!("package {}: failed {class:?} — {action}", job.exp)))
                }
            }
        }
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn adapter_package_trains_on_fit_and_holdout_but_not_gap_rows() {
        let split = kernel::Split {
            holdout_ids: vec!["h1".into(), "h2".into()],
            folds: [("f1".to_string(), 0), ("f2".to_string(), 3), ("g1".to_string(), -2)].into_iter().collect(),
            seed: 1,
            extra: Default::default(),
        };
        let mut u = adapter_fit_uids(&split);
        u.sort();
        assert_eq!(u, vec!["f1", "f2", "h1", "h2"]);
    }
    use super::*;

    fn cfg() -> CodeCfg {
        CodeCfg { cpu_limit_h: 9.0, hidden_rows: Some(100_000), runtime_noise_s: 60.0, ..Default::default() }
    }

    fn rep(projected: f64, ram: f64, valid: bool, messy_ok: bool) -> Value {
        json!({"errors": [], "projected_s": projected, "peak_ram_mb": ram, "output_valid": valid, "output_note": if valid {"ok"} else {"3 rows, expected 4"},
               "messy": {"shuffled": "ok", "nans": if messy_ok {"ok"} else {"ValueError: Input contains NaN"}}})
    }

    #[test]
    fn rehearsal_gate_rules() {
        let c = cfg();
        // 70% of 9 h = 22680 s; (20000 × 1.1) + 60 = 22060 ≤ 22680.
        assert!(rehearsal_gate(&rep(20000.0, 1000.0, true, true), &c, 1.0).is_ok());
        let e = rehearsal_gate(&rep(20700.0, 1000.0, true, true), &c, 1.0).unwrap_err();
        assert!(e[0].contains("70%"), "{e:?}");
        // A timeout scaled projections ×1.25: the same run no longer passes.
        assert!(rehearsal_gate(&rep(18000.0, 1000.0, true, true), &c, 1.0).is_ok());
        assert!(rehearsal_gate(&rep(18000.0, 1000.0, true, true), &c, 1.25).is_err());
        // RAM ≤ 80% of 30 GB = 24576 MB.
        assert!(rehearsal_gate(&rep(100.0, 24000.0, true, true), &c, 1.0).is_ok());
        assert!(rehearsal_gate(&rep(100.0, 25000.0, true, true), &c, 1.0).unwrap_err()[0].contains("RAM"));
        assert!(rehearsal_gate(&rep(100.0, 10.0, false, true), &c, 1.0).unwrap_err()[0].contains("output"));
        assert!(rehearsal_gate(&rep(100.0, 10.0, true, false), &c, 1.0).unwrap_err()[0].contains("nans"));
        assert!(rehearsal_gate(&json!({"errors": ["Traceback boom"]}), &c, 1.0).unwrap_err().len() >= 2);
        // GPU rerun hardware uses the GPU limit.
        let g = CodeCfg { rerun_accel: "gpu".into(), gpu_limit_h: 5.0, ..cfg() };
        assert_eq!(g.limit_s(), 18000.0);
    }

    #[test]
    fn failure_classes_and_states() {
        assert_eq!(classify("Notebook Timeout"), FailClass::Timeout);
        assert_eq!(classify("Notebook Exceeded Allowed Compute"), FailClass::ExceededCompute);
        assert_eq!(classify("Notebook Threw Exception"), FailClass::ThrewException);
        assert_eq!(classify("Submission Scoring Error"), FailClass::ScoringError);
        assert_eq!(classify("weird"), FailClass::Other);
        assert_eq!(sub_state(&json!({"status": "SubmissionStatus.PENDING", "description": "x"})), SubState::Pending);
        assert_eq!(sub_state(&json!({"status": "SubmissionStatus.COMPLETE", "publicScore": "0.812"})), SubState::Scored(Some(0.812)));
        assert_eq!(sub_state(&json!({"status": "SubmissionStatus.ERROR", "errorDescription": "Notebook Timeout"})), SubState::Failed(FailClass::Timeout, "Notebook Timeout".into()));
    }

    #[test]
    fn governor_dedupes_limits_and_scales() {
        let mut st = CodeState::default();
        assert!(may_submit(&st, "aaa", 100.0).is_ok());
        st.pending = Some("aaa".into());
        assert!(may_submit(&st, "bbb", 100.0).unwrap_err().contains("pending"), "one pending code submission per competition");
        // aaa scored: never resubmitted (dedupe by hash).
        st.pending = None;
        st.packages.insert("aaa".into(), PkgRec { exp: "e1".into(), submitted: 1, scored: Some(0.8), ..Default::default() });
        assert!(may_submit(&st, "aaa", 100.0).unwrap_err().contains("already"));
        // Timeout: projections ×1.25, the package blocked until faster.
        st.packages.insert("bbb".into(), PkgRec { exp: "e2".into(), submitted: 1, ..Default::default() });
        st.pending = Some("bbb".into());
        let a = on_failure(&mut st, "bbb", "e2", FailClass::Timeout, Some(30000.0));
        assert!(a.contains("1.25") && st.pending.is_none());
        assert_eq!(st.runtime_scale, 1.25);
        assert!(may_submit(&st, "bbb", 30000.0).is_err());
        // An unclassified failure may be retried once; a second failure refuses the hash.
        st.packages.insert("ccc".into(), PkgRec { exp: "e3".into(), submitted: 1, ..Default::default() });
        on_failure(&mut st, "ccc", "e3", FailClass::Other, None);
        assert!(may_submit(&st, "ccc", 10.0).is_ok());
        st.packages.get_mut("ccc").unwrap().submitted = 2;
        on_failure(&mut st, "ccc", "e3", FailClass::Other, None);
        assert!(may_submit(&st, "ccc", 10.0).unwrap_err().contains("2 failures"));
        // Exceptions: harsher rehearsal, tombstone after 2 (across that experiment's packages).
        st.packages.insert("d1".into(), PkgRec { exp: "e4".into(), submitted: 1, ..Default::default() });
        on_failure(&mut st, "d1", "e4", FailClass::ThrewException, None);
        assert_eq!(st.harsh["e4"], 1);
        assert!(!st.packages["d1"].tombstoned);
        st.packages.insert("d2".into(), PkgRec { exp: "e4".into(), submitted: 1, ..Default::default() });
        on_failure(&mut st, "d2", "e4", FailClass::ThrewException, None);
        assert!(st.packages["d2"].tombstoned && st.harsh["e4"] == 2);
        assert!(may_submit(&st, "d1", 1.0).is_err(), "a failed package is never retried unchanged");
    }

    /// The package job end to end against a fake kaggle: push (offline, the training kernel
    /// attached), rehearse (gate), submit with `-k -v -f`, poll; an exception rehearses again with
    /// harsher input, the second exception tombstones; never two pending submissions.
    #[tokio::test]
    async fn package_job_end_to_end_with_fake_kaggle() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let ws = Ws { slug: "pk".into(), root: d.path().join("ws") };
        for dd in [ws.split_dir(), ws.work_dir(), ws.jobs_dir(), ws.cards_dir()] {
            std::fs::create_dir_all(dd).unwrap();
        }
        let comp = Comp { slug: "pk".into(), competition: "comp-c".into(), metric: "accuracy".into(), id_col: "id".into(), target_cols: vec!["y".into()], approved: true, daily_submission_cap: 5,
            code: Some(CodeCfg { hidden_rows: Some(1000), ..Default::default() }), ..Default::default() };
        store::save_json(&ws.comp_json(), &comp).unwrap();
        store::save_json(&ws.split_dir().join("split.json"), &json!({"holdout_ids": ["1", "2"], "folds": {"3": 0}, "seed": 1})).unwrap();
        std::fs::create_dir_all(ws.exp_dir("e0001")).unwrap();
        std::fs::write(ws.exp_dir("e0001").join("solution.py"), "def fit(t, u):\n    return 1\ndef predict(m, f):\n    return [1] * len(f)\n").unwrap();
        let mut row = crate::step::base_row_pub(&ExpMeta { exp: "e0001".into(), idea: "i".into(), ..Default::default() }, ExpStatus::Scored, None);
        row.kernel_ref = Some("u/hk-pk-e0001-f".into());
        row.holdout = Some(0.8);
        store::append_jsonl(&ws.ledger(), &row).unwrap();
        let fx = d.path().join("fx");
        std::fs::create_dir_all(&fx).unwrap();
        let rep = json!({"ok": true, "errors": [], "projected_s": 120.0, "peak_ram_mb": 900.0, "output_valid": true, "output_note": "ok", "messy": {"nans": "ok", "shuffled": "ok"}, "missing_imports": []});
        std::fs::write(fx.join("pkg.log"), json!([{"stream_name": "stdout", "time": 1.0, "data": format!("HK_PACKAGE {rep}\n")}]).to_string()).unwrap();
        std::fs::write(fx.join("status"), "SubmissionStatus.PENDING").unwrap();
        std::fs::write(fx.join("err"), "").unwrap();
        let script = d.path().join("fake-kaggle");
        std::fs::write(&script, format!(r#"#!/bin/sh
F={fx}
case "$1 $2" in
"kernels push") cp "$4/main.py" "$F/pushed-$(date +%s%N).py"; echo "Kernel version 3 successfully pushed." ;;
"kernels pull") echo '{{"is_private": true}}' > "$6/kernel-metadata.json" ;;
"kernels status") echo "$3 has status \"KernelWorkerStatus.COMPLETE\"" ;;
"kernels output") cp "$F/pkg.log" "$5/" ;;
"competitions submit") echo "$@" >> "$F/submits"; echo "${{11}}" > "$F/msg"; echo "Successfully submitted" ;;
"competitions submissions")
  if [ -f "$F/msg" ]; then printf '[{{"description": "%s", "status": "%s", "errorDescription": "%s", "publicScore": "0.79", "date": "2026-01-01T00:00:00"}}]\n' "$(cat $F/msg)" "$(cat $F/status)" "$(cat $F/err)"; else echo '[]'; fi ;;
*) echo "unexpected $*" >&2; exit 1 ;;
esac
"#, fx = fx.display())).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let gov: &'static kjobs::Governor = Box::leak(Box::new(kjobs::Governor::new_in(d.path().join("sessions"), 2, 4)));
        let kg = Kaggle::with_bin("u", script.to_str().unwrap()).with_governor(gov);
        start(&ws, &comp, "e0001", "auto").unwrap();
        assert!(start(&ws, &comp, "e0001", "auto").unwrap_err().to_string().contains("still running"), "one package job at a time");
        let mut lines = vec![];
        for _ in 0..4 {
            lines.push(advance(&ws, &comp, &kg).await.unwrap());
        }
        let j = load_job(&ws, "e0001").unwrap();
        assert_eq!(j.stage, "poll", "{lines:?} {:?}", j.failure);
        assert_eq!(j.kref.as_deref(), Some("u/hk-pk-e0001-p"));
        let subs = std::fs::read_to_string(fx.join("submits")).unwrap();
        assert!(subs.starts_with("competitions submit comp-c -k u/hk-pk-e0001-p -v 3 -f submission.csv -m hk e0001 "), "{subs}");
        let pushed: Vec<_> = std::fs::read_dir(&fx).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("pushed-")).collect();
        let meta: Value = serde_json::from_str(&std::fs::read_to_string(ws.jobs_dir().join("e0001/package/push/kernel-metadata.json")).unwrap()).unwrap();
        assert_eq!(meta["kernel_sources"], json!(["u/hk-pk-e0001-f"]), "the training kernel is attached");
        assert_eq!(meta["enable_internet"], false);
        assert_eq!(pushed.len(), 1);
        assert!(load_state(&ws).pending.is_some(), "one pending code submission");
        // G03: the automatic probe (within the auto budget) self-approved its own submit gate.
        let g = crate::ops::gates(&ws).unwrap().into_values().find(|g| g.data["kind"] == "package").unwrap();
        assert_eq!((g.status, g.data["via"].as_str()), (GateStatus::Approved, Some("auto")), "{g:?}");
        // Still pending: nothing changes; a second package can't be submitted meanwhile.
        assert!(advance(&ws, &comp, &kg).await.unwrap().is_none());
        // Kaggle: Notebook Threw Exception → harsher rehearsal (a new package), then a tombstone.
        std::fs::write(fx.join("status"), "SubmissionStatus.ERROR").unwrap();
        std::fs::write(fx.join("err"), "Notebook Threw Exception").unwrap();
        let l = advance(&ws, &comp, &kg).await.unwrap().unwrap();
        assert!(l.contains("ThrewException"), "{l}");
        let st = load_state(&ws);
        assert_eq!(st.harsh["e0001"], 1);
        assert!(st.pending.is_none());
        let j = load_job(&ws, "e0001").unwrap();
        assert_eq!(j.stage, "push", "restarted with harsher messy input");
        std::fs::write(fx.join("status"), "SubmissionStatus.PENDING").unwrap();
        std::fs::write(fx.join("err"), "").unwrap();
        for _ in 0..3 {
            advance(&ws, &comp, &kg).await.unwrap();
        }
        let j2 = load_job(&ws, "e0001").unwrap();
        assert_eq!(j2.stage, "poll");
        assert_ne!(j2.package_sha, j.package_sha, "the harsher package is a different package");
        std::fs::write(fx.join("status"), "SubmissionStatus.ERROR").unwrap();
        std::fs::write(fx.join("err"), "Notebook Threw Exception").unwrap();
        advance(&ws, &comp, &kg).await.unwrap();
        assert_eq!(load_job(&ws, "e0001").unwrap().stage, "failed");
        assert!(crate::ideas::tombstones(&ws).unwrap().iter().any(|t| t.claim.contains("e0001")), "tombstone after 2 exceptions");
        // Scored path: a new package for the same exp scores and becomes eligible as a final.
        let _ = std::fs::remove_file(job_path(&ws, "e0001"));
        let mut st = load_state(&ws);
        st.harsh.insert("e0001".into(), 5);
        save_state(&ws, &st).unwrap();
        start(&ws, &comp, "e0001", "user").unwrap();
        std::fs::write(fx.join("status"), "SubmissionStatus.COMPLETE").unwrap();
        std::fs::write(fx.join("err"), "").unwrap();
        // G03: anything but an automatic probe within budget waits for a submit gate.
        for _ in 0..3 {
            advance(&ws, &comp, &kg).await.unwrap();
        }
        let jw = load_job(&ws, "e0001").unwrap();
        assert_eq!(jw.stage, "await_gate");
        let gid = jw.submit_gate.clone().unwrap();
        assert_eq!(std::fs::read_to_string(fx.join("submits")).unwrap().lines().count(), 2, "nothing submitted before the approval");
        assert!(advance(&ws, &comp, &kg).await.unwrap().is_none(), "still waiting");
        crate::ops::gate_decide(&ws, &gid, true).await.unwrap();
        for _ in 0..3 {
            advance(&ws, &comp, &kg).await.unwrap();
        }
        let j3 = load_job(&ws, "e0001").unwrap();
        assert_eq!((j3.stage.as_str(), j3.lb), ("done", Some(0.79)));
        assert_eq!(scored_exps(&ws), vec!["e0001".to_string()]);
        assert_eq!(std::fs::read_to_string(fx.join("submits")).unwrap().lines().count(), 3, "every failure used a daily submission");
        // G10: the kill switch holds in the package job too: recorded, the job ends "refused"
        // (not "failed"), nothing reaches Kaggle.
        let mut j4 = j3.clone();
        j4.stage = "submit".into();
        j4.package_sha = Some("f".repeat(64));
        j4.approved = true;
        save_job(&ws, &j4).unwrap();
        crate::ops::NO_SUBMIT_TEST.with(|c| c.set(true));
        let l = advance(&ws, &comp, &kg).await.unwrap().unwrap();
        crate::ops::NO_SUBMIT_TEST.with(|c| c.set(false));
        assert!(l.contains("HK_NO_SUBMIT"), "{l}");
        assert_eq!(load_job(&ws, "e0001").unwrap().stage, "refused");
        assert_eq!(std::fs::read_to_string(fx.join("submits")).unwrap().lines().count(), 3);
        assert!(crate::events::read_all::<crate::model::Event>(&ws).iter().any(|e| e.kind == "submit_refused"));
    }

    #[test]
    fn contract_quotes_and_args() {
        let pages = vec![("code-requirements".to_string(), "CPU Notebook <= 9 hours run-time. GPU Notebook <= 9 hours run-time. Internet access disabled. Submission file must be named submission.csv".to_string())];
        let mut c = CodeCfg { hidden_rows: Some(10), ..Default::default() };
        assert!(c.problems(&pages).iter().any(|p| p.contains("no quote")));
        for (k, q) in [("cpu_limit_h", "CPU Notebook <= 9 hours run-time"), ("gpu_limit_h", "GPU Notebook <= 9 hours"), ("internet", "Internet access disabled"), ("output_file", "must be named submission.csv"), ("mode", "Submission file must be named")] {
            c.quotes.insert(k.into(), q.into());
        }
        assert!(c.problems(&pages).is_empty(), "{:?}", c.problems(&pages));
        c.quotes.insert("mode".into(), "uses the kaggle_evaluation API".into());
        assert!(c.problems(&pages)[0].contains("not found"));
        c.hidden_rows = None;
        assert!(c.problems(&pages).iter().any(|p| p.contains("hidden_rows")));
        let a = submit_args("comp-x", "u/hk-c-e0003-p", 4, "submission.csv", "hk e0003 abc");
        assert_eq!(a.join(" "), "competitions submit comp-x -k u/hk-c-e0003-p -v 4 -f submission.csv -m hk e0003 abc");
        assert!(kjobs::check_allowed(&a.iter().map(|s| s.as_str()).collect::<Vec<_>>()).is_ok());
        assert_eq!(wheel_reqs(&["sklearn".into(), "polars".into()], &["scikit-learn==1.5.2".into()]), vec!["scikit-learn==1.5.2".to_string(), "polars".to_string()]);
        assert_eq!(short_slug(&"x".repeat(40)).len(), 28);
    }

    /// Adapter code competitions: the package notebook retrains the champion (or an adapter
    /// blend's members) from the pinned adapter, on the visible test (rehearsal) and on a
    /// swapped-in hidden test (rerun), and writes the submission. No hk_model/, no training kernel.
    #[test]
    fn adapter_package_retrains_in_the_notebook_and_writes_the_submission() {
        if std::process::Command::new("python3").arg("-c").arg("import pandas, numpy").status().map(|s| !s.success()).unwrap_or(true) {
            return;
        }
        let d = tempfile::tempdir().unwrap();
        let ws = Ws { slug: "ap".into(), root: d.path().join("ws") };
        for dd in [ws.split_dir(), ws.work_dir(), ws.jobs_dir(), ws.cards_dir()] {
            std::fs::create_dir_all(dd).unwrap();
        }
        let toy = format!("{}\ndef combine(preds_list, weights):\n    out = []\n    for i in range(len(preds_list[0])):\n        v = {{}}\n        for w, p in zip(weights, preds_list):\n            v[p[i]] = v.get(p[i], 0) + w\n        out.append(max(sorted(v), key=lambda k: v[k]))\n    return out\n", crate::adapter::tests::TOY);
        std::fs::create_dir_all(crate::adapter::dir(&ws)).unwrap();
        std::fs::write(crate::adapter::source_path(&ws), &toy).unwrap();
        let mut comp = Comp { slug: "ap".into(), competition: "ntl".into(), scorer: ScorerType::Adapter, approved: true, daily_submission_cap: 5, seed: 7,
            code: Some(CodeCfg { hidden_rows: Some(40), ..Default::default() }), ..Default::default() };
        comp.adapter = Some(AdapterCfg { sha: store::sha256_hex(toy.as_bytes()), ..Default::default() });
        store::save_json(&ws.comp_json(), &comp).unwrap();
        // Holdout units 0..9; fit units 10..399 (one gap row, fold -2, is left out).
        let mut folds = serde_json::Map::new();
        for i in 10..400 {
            folds.insert(i.to_string(), json!(if i == 10 { -2 } else { i % 4 }));
        }
        store::save_json(&ws.split_dir().join("split.json"), &json!({"holdout_ids": (0..10).map(|i| i.to_string()).collect::<Vec<_>>(), "folds": folds, "seed": 7})).unwrap();
        let sols = [
            ("e0001", "import random\ndef fit(train, unlabeled):\n    assert len(train) == 399, len(train)\n    return {'r': random.random()}\ndef predict(m, x):\n    print('SEEDED', m['r'])\n    return [t.split()[0] for t in x['text']]\n"),
            ("e0002", "def fit(train, unlabeled):\n    return None\ndef predict(m, x):\n    return ['gpt' for _ in range(len(x))]\n"),
            ("e0003", "def fit(train, unlabeled):\n    return None\ndef predict(m, x):\n    return [t.split()[0] for t in x['text']]\n"),
        ];
        for (e, src) in sols {
            std::fs::create_dir_all(ws.exp_dir(e)).unwrap();
            std::fs::write(ws.exp_dir(e).join("solution.py"), src).unwrap();
        }
        // An adapter blend accepted before blend specs were written: its members come from its log.
        std::fs::create_dir_all(ws.jobs_dir().join("e0009").join("adapter_blend")).unwrap();
        std::fs::write(ws.jobs_dir().join("e0009/adapter_blend/log.txt"), "x\nHK_RESULT {\"ok\": true, \"final\": [\"e0001\", \"e0003\", \"e0002\"]}\n").unwrap();
        // The competition: train with labels, a visible test of 2 rows.
        let input = d.path().join("input");
        let cdir = input.join("ntl");
        std::fs::create_dir_all(&cdir).unwrap();
        let models = ["gpt", "claude", "llama", "gemini"];
        let mut train = String::from("id,prompt,text,model\n");
        for i in 0..400 {
            let m = models[(i * 7 + i / 3) % 4];
            train.push_str(&format!("{i},p{},{m} writes about {},{m}\n", i % 40, i % 13));
        }
        std::fs::write(cdir.join("train.csv"), train).unwrap();
        std::fs::write(cdir.join("test.csv"), "id,prompt,text\n9001,q1,gpt writes about 1\n9002,q2,claude writes about 2\n").unwrap();
        let run = |script: &str, work: &std::path::Path, rerun: bool| -> (Option<Value>, String) {
            let f = d.path().join(format!("{}.py", uuid::Uuid::new_v4()));
            std::fs::write(&f, script).unwrap();
            std::fs::create_dir_all(work).unwrap();
            let mut c = std::process::Command::new("python3");
            c.arg(&f).env("HK_INPUT_DIR", &input).env("HK_WORK_DIR", work);
            if rerun {
                c.env("KAGGLE_IS_COMPETITION_RERUN", "1");
            }
            let o = c.output().unwrap();
            let log = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
            (kernel::parse_package(&log), log)
        };

        // A single champion: no training kernel needed, the adapter's file recorded.
        let job = start(&ws, &comp, "e0001", "auto").unwrap();
        assert_eq!((job.members.len(), job.output_file.as_deref()), (1, Some("submission.csv")));
        let (script, sha) = assemble(&ws, &comp, &job, 0).unwrap();
        assert!(script.contains("hk adapter package") && !script.contains("hk_model"));
        assert_eq!(assemble(&ws, &comp, &job, 0).unwrap().1, sha, "deterministic");
        let w1 = d.path().join("w1");
        let (rep, log) = run(&script, &w1, false);
        let rep = rep.unwrap_or_else(|| panic!("{log}"));
        assert_eq!(rep["ok"], true, "{log}");
        assert_eq!((rep["n_fit"].as_u64(), rep["n_test"].as_u64(), rep["test_scale"].as_f64()), (Some(399), Some(2), Some(20.0)), "{rep}");
        assert!(rehearsal_gate(&rep, comp.code.as_ref().unwrap(), 1.0).is_ok(), "{rep}");
        let sub = std::fs::read_to_string(w1.join("submission.csv")).unwrap();
        assert_eq!(sub.trim(), "id,model\n9001,gpt\n9002,claude");
        // Seeded like the experiment kernels: the same draw on every run.
        let seeded = |l: &str| l.lines().find(|x| x.starts_with("SEEDED")).map(String::from);
        let (_, log2) = run(&script, &d.path().join("w1b"), false);
        assert!(seeded(&log).is_some() && seeded(&log) == seeded(&log2), "{log}");

        // Kaggle's rerun: the hidden test replaces the visible one; any error raises.
        std::fs::write(cdir.join("test.csv"), "id,prompt,text\n7001,q1,llama writes about 1\n7002,q2,gemini writes\n7003,q3,gpt writes\n").unwrap();
        let w2 = d.path().join("w2");
        let (rep, log) = run(&script, &w2, true);
        assert_eq!(rep.map(|r| (r["ok"].clone(), r["rerun"].clone())), Some((json!(true), json!(true))), "{log}");
        assert_eq!(std::fs::read_to_string(w2.join("submission.csv")).unwrap().trim(), "id,model\n7001,llama\n7002,gemini\n7003,gpt");

        // An adapter blend: each member retrained, combined by the adapter's equal-weight vote.
        let _ = std::fs::remove_file(job_path(&ws, "e0001"));
        let job = start(&ws, &comp, "e0009", "auto").unwrap();
        assert_eq!(job.members.iter().map(|m| m.exp.as_str()).collect::<Vec<_>>(), ["e0001", "e0003", "e0002"]);
        let (script, _) = assemble(&ws, &comp, &job, 0).unwrap();
        let w3 = d.path().join("w3");
        let (rep, log) = run(&script, &w3, false);
        let rep = rep.unwrap_or_else(|| panic!("{log}"));
        assert_eq!(rep["ok"], true, "{log}");
        assert_eq!(rep["members"].as_array().unwrap().len(), 3);
        assert_eq!(std::fs::read_to_string(w3.join("submission.csv")).unwrap().trim(), "id,model\n7001,llama\n7002,gemini\n7003,gpt", "two members out-vote the constant one");

        // A solution that breaks check_preds fails the rehearsal gate.
        std::fs::write(ws.exp_dir("e0002").join("solution.py"), "def fit(t, u):\n    return None\ndef predict(m, x):\n    return ['gpt']\n").unwrap();
        let _ = std::fs::remove_file(job_path(&ws, "e0009"));
        let job = start(&ws, &comp, "e0002", "auto").unwrap();
        let (rep, log) = run(&assemble(&ws, &comp, &job, 0).unwrap().0, &d.path().join("w4"), false);
        let rep = rep.unwrap_or_else(|| panic!("{log}"));
        assert!(rep["errors"][0].as_str().unwrap().contains("ValueError: length"), "{rep}");
        assert!(rehearsal_gate(&rep, comp.code.as_ref().unwrap(), 1.0).is_err());

        // SUBMISSION_FILE must match the Code Requirements output file.
        let c = comp.code.clone().unwrap();
        assert_eq!(adapter_output_file("SUBMISSION_FILE = \"submission.csv\"\n", &c).unwrap(), "submission.csv");
        assert!(adapter_output_file("SUBMISSION_FILE = \"preds.parquet\"\n", &c).unwrap_err().contains("preds.parquet"));
        assert_eq!(crate::adapter::submission_file_of("SUBMISSION_FILE = 'preds.parquet'\n"), "preds.parquet");
        assert_eq!(crate::adapter::submission_file_of("NAME = 'x'\n"), "submission.csv");
    }
}

#[cfg(test)]
mod audit_fix_tests {
    use super::*;

    #[test]
    fn a_gone_kernel_is_permanent_only() {
        assert!(status_says_gone(&Ok(KStatus::Unknown("404".into()))));
        assert!(status_says_gone(&Err(kjobs::KError::Permanent("404 Client Error".into()).into())));
        assert!(!status_says_gone(&Err(kjobs::KError::Transient("502".into()).into())));
        assert!(!status_says_gone(&Ok(KStatus::Running)));
        assert!(!status_says_gone(&Ok(KStatus::Complete)));
    }

    #[test]
    fn gpu_billing_counts_from_the_push() {
        let t = now();
        let row = |status: PendingStatus, ts| PendingRec { ts, exp: "e1".into(), mode: "package".into(), kernel_ref: "u/k".into(), idea_id: None, status, ok: None, score: None, note: None, accel: None, timeout_s: None };
        let rows = vec![row(PendingStatus::Pending, t - chrono::Duration::hours(2)), row(PendingStatus::Done, t - chrono::Duration::minutes(1))];
        let s = push_elapsed_s(&rows, "e1", "package", "u/k", t).unwrap();
        assert!((s - 7200.0).abs() < 1.0, "{s}");
        assert!(push_elapsed_s(&rows, "e1", "wheels", "u/k", t).is_none());
    }

    #[test]
    fn a_poll_gives_up_after_the_limit_and_margin() {
        let t = now();
        let limit = 9.0 * 3600.0;
        assert!(!poll_expired(Some(t - chrono::Duration::hours(10)), limit, t));
        assert!(poll_expired(Some(t - chrono::Duration::hours(16)), limit, t));
        assert!(!poll_expired(None, limit, t));
    }
}
