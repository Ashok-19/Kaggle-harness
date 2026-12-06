//! Label isolation for holdout competitions (docs/adaptive-validation.md, step 0).
//!
//! Experiment kernels run agent code in the same Python process as the score cell. With the
//! competition attached, the full train file, holdout labels included, would be on disk for that
//! code to read: no lint can stop a path built at run time. So experiment kernels never attach
//! the competition. They attach the output of one harness "data" kernel per split epoch
//! (`kit/isolate_job.py`): the fit side, the holdout's features without targets, and test. The
//! harness scores the holdout predictions locally against the labels only it holds
//! (`rescore.rs`).
//!
//! Fail closed: until the data kernel is ready, no experiment kernel is pushed. After 2 failed
//! builds the competition's experiments stop with an error that names the cause.

use crate::kjobs::{Accel, JobSpec, KStatus, Kaggle};
use crate::paths::Ws;
use crate::store;
use anyhow::{bail, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::time::Duration;

pub const ISOLATE_JOB: &str = include_str!("../../../kit/isolate_job.py");
const DATA_TIMEOUT: Duration = Duration::from_secs(3600);
const MAX_FAILURES: u32 = 2;
/// After `MAX_FAILURES` the data kernel cools down, then gets a new round of tries (a Kaggle
/// outage or a full session queue heals by itself); after `MAX_ROUNDS` it stays stopped.
const COOLDOWN_H: i64 = 6;
const MAX_ROUNDS: u32 = 3;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct DataKernel {
    pub kref: String,
    /// sha256 of the split the data was cut from (a new split epoch needs a new data kernel).
    pub split_sha: String,
    /// "pending" | "ready" | "failed"
    pub status: String,
    #[serde(default)]
    pub failures: u32,
    pub pushed_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub n_holdout: Option<u64>,
    #[serde(default)]
    pub failed_at: Option<DateTime<Utc>>,
    /// Rounds of `MAX_FAILURES` tries used so far.
    #[serde(default)]
    pub rounds: u32,
    /// Adapter competitions: the data kernel was pushed again once to get the workers' data
    /// card and local sample (a kernel from before they existed has neither).
    #[serde(default)]
    pub card_repush: bool,
}

/// A stopped data kernel gets a new round after the cooldown, up to `MAX_ROUNDS`. Pure.
pub fn retry_round_due(rec: &DataKernel, now: DateTime<Utc>) -> bool {
    rec.rounds + 1 < MAX_ROUNDS && rec.failed_at.map(|t| now - t >= chrono::Duration::hours(COOLDOWN_H)).unwrap_or(true)
}

fn record_path(ws: &Ws) -> std::path::PathBuf {
    ws.split_dir().join("data_kernel.json")
}

pub fn load(ws: &Ws) -> Option<DataKernel> {
    store::load_json(&record_path(ws)).ok()
}

fn save(ws: &Ws, d: &DataKernel) -> Result<()> {
    store::save_json(&record_path(ws), d)
}

/// The split's identity: its holdout and folds (any change needs new data).
pub fn split_sha(split: &crate::kernel::Split) -> String {
    store::sha256_hex(&serde_json::to_vec(split).unwrap_or_default())
}

/// What `ensure` found.
#[derive(Debug, PartialEq)]
pub enum Data {
    Ready(String),
    /// Being built (or waiting for a Kaggle session): try again later.
    Building(String),
}

/// The data kernel for the current split: ready, or one step of building it. Never waits for
/// a Kaggle session (a push that finds none tries again on the next call).
pub async fn ensure(ws: &Ws, comp: &crate::model::Comp, kg: &Kaggle, split: &crate::kernel::Split) -> Result<Data> {
    let sha = split_sha(split);
    let mut rec = load(ws).filter(|d| d.split_sha == sha).unwrap_or_else(|| DataKernel { split_sha: sha.clone(), ..Default::default() });
    let adapter = comp.scorer == crate::model::ScorerType::Adapter;
    match rec.status.as_str() {
        "ready" if adapter && !crate::adapter::local_card_path(ws).exists() && !rec.card_repush => {
            // Built before the data card existed: build once more (the card is what workers read).
            rec.card_repush = true;
            rec.status = String::new();
            save(ws, &rec)?;
            crate::ops::event(ws, "data_kernel_repush", serde_json::json!({"why": "workers' data card and local sample"}))?;
        }
        "ready" => return Ok(Data::Ready(rec.kref)),
        "failed" if rec.failures >= MAX_FAILURES && retry_round_due(&rec, Utc::now()) => {
            rec.rounds += 1;
            rec.failures = 0;
            rec.status = String::new();
            save(ws, &rec)?;
            crate::ops::event(ws, "data_kernel_retry", serde_json::json!({"round": rec.rounds + 1}))?;
        }
        "failed" if rec.failures >= MAX_FAILURES => {
            let when = if rec.rounds + 1 < MAX_ROUNDS { format!("it tries again {COOLDOWN_H} h after the last failure") } else { "every automatic retry is used; the app and Slack ask you whether to try again (data kernel help gate)".into() };
            bail!("the label-isolation data kernel failed {} times ({}); experiments wait: {when}", rec.failures, rec.error.clone().unwrap_or_default())
        }
        "pending" => {
            let s = match kg.status(&rec.kref).await {
                Ok(s) => s,
                Err(e) if crate::kjobs::is_transient_err(&e) => return Ok(Data::Building("data kernel status: Kaggle CLI hiccup".into())),
                Err(e) => return Err(e),
            };
            if !s.is_terminal() {
                if let KStatus::Unknown(t) = &s {
                    if rec.pushed_at.map(|t0| Utc::now() - t0 > chrono::Duration::minutes(20)).unwrap_or(true) {
                        return fail(ws, &mut rec, format!("unknown to Kaggle: {t}"));
                    }
                }
                return Ok(Data::Building(format!("data kernel {} is {s:?}", rec.kref)));
            }
            let out = ws.split_dir().join("data_kernel_out");
            let _ = std::fs::remove_dir_all(&out);
            crate::paths::ensure_dir(&out)?;
            let marker = if adapter { "hk_adapter_data.json" } else { "hk_data_meta.json" };
            let allow: Vec<&str> = if adapter { vec![marker, "hk_adapter_card.json", "hk_sample.tgz"] } else { vec![marker] };
            let jo = kg.collect(&rec.kref, &out, DATA_TIMEOUT, &allow).await?;
            // The data job's result is not an experiment's (no exp; mode "data"): read it as JSON.
            let res = data_result(&jo.log_text);
            let meta: Option<serde_json::Value> = store::load_json(&out.join(marker)).ok();
            let n = meta.as_ref().and_then(|m| m["n_holdout"].as_u64());
            let ok = s == KStatus::Complete && res.as_ref().and_then(|r| r["ok"].as_bool()).unwrap_or(false) && n == Some(split.holdout_ids.len() as u64);
            if !ok {
                let why = res.as_ref().and_then(|r| r["error"].as_str().map(String::from)).unwrap_or_else(|| format!("status {s:?}, holdout rows {n:?} of {}", split.holdout_ids.len()));
                return fail(ws, &mut rec, store::tail(&why, 400));
            }
            rec.status = "ready".into();
            rec.n_holdout = n;
            rec.error = None;
            save(ws, &rec)?;
            if adapter {
                if let Err(e) = crate::adapter::install_local(ws, comp, &out) {
                    println!("adapter local sample: {e:#}");
                }
            }
            crate::ops::event(ws, "data_kernel_ready", serde_json::json!({"kref": rec.kref, "n_holdout": n}))?;
            return Ok(Data::Ready(rec.kref));
        }
        _ => {}
    }
    // Push (first build, a new split epoch, or a retry after a failure).
    let code = if comp.scorer == crate::model::ScorerType::Adapter {
        let src = crate::adapter::pinned(ws, comp)?;
        crate::adapter::assemble_job(comp, &src, "data", serde_json::json!({"split_b64": crate::kernel::split_b64_pub(split)?}), None)?
    } else {
        assemble(comp, split)?
    };
    let slug = crate::objective::kernel_slug(ws, &format!("data-{}", &sha[..8]));
    let spec = JobSpec { slug: slug.clone(), title: slug, code, competition_sources: vec![comp.competition.clone()], dataset_sources: vec![], kernel_sources: vec![], model_sources: vec![], accel: Accel::Cpu, internet: false, docker_image: None };
    let dir = ws.split_dir().join("data_kernel_push");
    crate::paths::ensure_dir(&dir)?;
    let Some(k) = kg.try_push_timed(&spec, &dir, DATA_TIMEOUT).await? else {
        return Ok(Data::Building("the data kernel waits for a free Kaggle session".into()));
    };
    rec.kref = k.clone();
    rec.status = "pending".into();
    rec.pushed_at = Some(Utc::now());
    save(ws, &rec)?;
    println!("label isolation: data kernel {k} pushed");
    Ok(Data::Building(format!("data kernel {k} pushed")))
}

/// Is this error the stopped data kernel (experiments wait for it; never the idea's fault)? Pure.
pub fn is_data_kernel_err(text: &str) -> bool {
    text.contains("label-isolation data kernel failed")
}

/// What dispatch does about the data kernel of the current split. Pure.
#[derive(Debug, PartialEq)]
pub enum Hold {
    /// Ready, building, or a new round is due (dispatch lets `ensure` start it).
    Go,
    /// Cooling down between automatic rounds.
    Cooling,
    /// Every automatic round is used: the user decides (the `data_kernel_help` gate).
    Ask,
}

pub fn hold_of(rec: Option<&DataKernel>, now: DateTime<Utc>) -> Hold {
    let Some(rec) = rec else { return Hold::Go };
    if rec.status != "failed" || rec.failures < MAX_FAILURES || retry_round_due(rec, now) {
        return Hold::Go;
    }
    if rec.rounds + 1 < MAX_ROUNDS {
        Hold::Cooling
    } else {
        Hold::Ask
    }
}

/// Why dispatch must not start a worker now (the data kernel of this split is stopped), or
/// None. Once every automatic round is used it asks the user once (`data_kernel_help`, app +
/// Slack): approving gives a new round of tries (`new_round`); rejecting pauses the
/// competition, and resuming it is taken as "try again".
pub fn blocked(ws: &Ws, split: &crate::kernel::Split) -> Option<String> {
    let rec = load(ws).filter(|d| d.split_sha == split_sha(split));
    match hold_of(rec.as_ref(), Utc::now()) {
        Hold::Go => None,
        Hold::Cooling => Some(format!("the label-isolation data kernel failed ({}); experiments wait, it tries again {COOLDOWN_H} h after the last failure", store::tail(rec.as_ref()?.error.as_deref().unwrap_or(""), 200))),
        Hold::Ask => {
            let rec = rec?;
            let round = rec.failed_at.map(|t| t.to_rfc3339()).unwrap_or_default();
            let gates = crate::ops::gates(ws).ok()?;
            let mine = gates.values().filter(|g| g.kind == "data_kernel_help" && g.data["round"].as_str() == Some(round.as_str())).max_by_key(|g| g.ts);
            match mine.map(|g| (g.id.clone(), g.status.clone())) {
                Some((id, crate::model::GateStatus::Open)) => Some(format!("the label-isolation data kernel is stopped: waiting for your answer (gate {id})")),
                // Rejected, then resumed by the user: that is a "try again".
                Some((_, crate::model::GateStatus::Rejected)) | Some((_, crate::model::GateStatus::Approved)) => {
                    let _ = new_round(ws);
                    Some("the label-isolation data kernel starts a new round of tries".into())
                }
                None => {
                    let summary = format!(
                        "The label-isolation data kernel of {} failed {} rounds of tries; no experiment runs without it. Last error: {}. Approve to give it a new round of tries; reject to pause the competition.",
                        ws.slug,
                        MAX_ROUNDS,
                        store::tail(rec.error.as_deref().unwrap_or("?"), 400)
                    );
                    match crate::ops::open_gate(ws, "data_kernel_help", &summary, serde_json::json!({"round": round, "kref": rec.kref, "error": rec.error})) {
                        Ok(id) => Some(format!("the label-isolation data kernel is stopped: waiting for your answer (gate {id})")),
                        Err(e) => Some(format!("the label-isolation data kernel is stopped (gate not opened: {e:#})")),
                    }
                }
            }
        }
    }
}

/// A new round of data kernel tries (the `data_kernel_help` gate was approved).
pub fn new_round(ws: &Ws) -> Result<()> {
    let Some(mut rec) = load(ws) else { return Ok(()) };
    rec.rounds = 0;
    rec.failures = 0;
    rec.status = String::new();
    rec.failed_at = None;
    save(ws, &rec)?;
    crate::ops::event(ws, "data_kernel_retry", serde_json::json!({"round": 1, "via": "user"}))
}

/// The last `HK_RESULT {json}` line of a data job's log, as JSON. Pure.
pub fn data_result(log: &str) -> Option<serde_json::Value> {
    log.lines().rev().find_map(|l| l.strip_prefix("HK_RESULT ")).and_then(|j| serde_json::from_str(j).ok())
}

fn fail(ws: &Ws, rec: &mut DataKernel, why: String) -> Result<Data> {
    rec.failures += 1;
    rec.status = "failed".into();
    rec.failed_at = Some(Utc::now());
    rec.error = Some(why.clone());
    save(ws, rec)?;
    crate::ops::event(ws, "data_kernel_failed", serde_json::json!({"kref": rec.kref, "failures": rec.failures, "error": why}))?;
    if rec.failures >= MAX_FAILURES {
        crate::ops::notify_level(crate::slackfmt::Level::Ping, &format!("hk {}: label-isolation data kernel failed", ws.slug), &why);
        bail!("the label-isolation data kernel failed {} times: {why}", rec.failures);
    }
    // One more try on the next call.
    rec.status = String::new();
    save(ws, rec)?;
    Ok(Data::Building(format!("data kernel failed ({why}); rebuilding")))
}

/// The data kernel's script: config, then `kit/isolate_job.py`.
pub fn assemble(comp: &crate::model::Comp, split: &crate::kernel::Split) -> Result<String> {
    let cfg = serde_json::json!({
        "competition": comp.competition, "slug": comp.slug, "task": comp.task, "id_col": comp.id_col,
        "target_cols": comp.target_cols, "train_file": comp.train_file, "test_file": comp.test_file,
        "sample_submission": comp.sample_submission,
        "split_b64": crate::kernel::split_b64_pub(split)?,
    })
    .to_string();
    Ok(format!("# === hk data config ===\nimport json\nHK_CONFIG = json.loads({})\n# === hk data job ===\n{}\n", serde_json::to_string(&cfg)?, ISOLATE_JOB))
}

/// Wait (outside a daemon tick) until the data kernel is ready, up to `max`.
pub async fn ensure_blocking(ws: &Ws, comp: &crate::model::Comp, kg: &Kaggle, split: &crate::kernel::Split, max: Duration) -> Result<String> {
    let t0 = std::time::Instant::now();
    loop {
        match ensure(ws, comp, kg, split).await? {
            Data::Ready(k) => return Ok(k),
            Data::Building(why) => {
                if t0.elapsed() > max {
                    bail!("label isolation: {why} (gave up after {} min)", max.as_secs() / 60);
                }
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
        }
    }
}

/// Tests: a ready data kernel for the workspace's current split.
#[cfg(test)]
pub fn mark_ready_for_tests(ws: &Ws, kref: &str) {
    let split = crate::step::load_split(ws).unwrap();
    save(ws, &DataKernel { kref: kref.into(), split_sha: split_sha(&split), status: "ready".into(), ..Default::default() }).unwrap();
}

#[cfg(test)]
mod tests {
    #[test]
    fn data_job_results_parse_without_an_experiment_id() {
        let log = "x\nHK_RESULT {\"ok\": true, \"mode\": \"data\", \"n_holdout\": 180}\n";
        assert!(crate::kernel::parse_result(log).is_none(), "the typed experiment result can't read it");
        assert_eq!(super::data_result(log).unwrap()["n_holdout"], 180);
        assert_eq!(super::data_result("HK_RESULT {\"ok\": false, \"mode\": \"adapter_data\", \"error\": \"boom\"}").unwrap()["error"], "boom");
    }
}

#[cfg(test)]
mod retry_tests {
    use super::*;

    #[test]
    fn a_stopped_data_kernel_gets_new_rounds_after_a_cooldown() {
        let now = Utc::now();
        let rec = |rounds: u32, ago_h: i64| DataKernel { status: "failed".into(), failures: MAX_FAILURES, rounds, failed_at: Some(now - chrono::Duration::hours(ago_h)), ..Default::default() };
        assert!(!retry_round_due(&rec(0, 1), now), "cooling down");
        assert!(retry_round_due(&rec(0, COOLDOWN_H), now));
        assert!(retry_round_due(&rec(MAX_ROUNDS - 2, COOLDOWN_H), now));
        assert!(!retry_round_due(&rec(MAX_ROUNDS - 1, 10 * COOLDOWN_H), now), "every round used");
    }

    #[test]
    fn dispatch_waits_while_cooling_and_asks_once_every_round_is_used() {
        let now = Utc::now();
        let rec = |rounds: u32, ago_h: i64| DataKernel { status: "failed".into(), failures: MAX_FAILURES, rounds, failed_at: Some(now - chrono::Duration::hours(ago_h)), ..Default::default() };
        assert_eq!(hold_of(None, now), Hold::Go);
        assert_eq!(hold_of(Some(&DataKernel { status: "ready".into(), ..Default::default() }), now), Hold::Go);
        assert_eq!(hold_of(Some(&DataKernel { status: "failed".into(), failures: 1, ..Default::default() }), now), Hold::Go, "one failure rebuilds");
        assert_eq!(hold_of(Some(&rec(0, 1)), now), Hold::Cooling);
        assert_eq!(hold_of(Some(&rec(0, COOLDOWN_H)), now), Hold::Go, "the next round is due: ensure starts it");
        assert_eq!(hold_of(Some(&rec(MAX_ROUNDS - 1, 100)), now), Hold::Ask);
        assert!(is_data_kernel_err("e0004: the label-isolation data kernel failed 2 times (boom); experiments wait"));
    }
}
