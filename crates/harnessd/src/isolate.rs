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
    match rec.status.as_str() {
        "ready" => return Ok(Data::Ready(rec.kref)),
        "failed" if rec.failures >= MAX_FAILURES => {
            bail!("the label-isolation data kernel failed {} times ({}); experiments stay stopped until it is fixed (delete {} to retry)", rec.failures, rec.error.clone().unwrap_or_default(), record_path(ws).display())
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
            let marker = if comp.scorer == crate::model::ScorerType::Adapter { "hk_adapter_data.json" } else { "hk_data_meta.json" };
            let jo = kg.collect(&rec.kref, &out, DATA_TIMEOUT, &[marker]).await?;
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
    let spec = JobSpec { slug: slug.clone(), title: slug, code, competition_sources: vec![comp.competition.clone()], dataset_sources: vec![], kernel_sources: vec![], accel: Accel::Cpu, internet: false, docker_image: None };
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

/// The last `HK_RESULT {json}` line of a data job's log, as JSON. Pure.
pub fn data_result(log: &str) -> Option<serde_json::Value> {
    log.lines().rev().find_map(|l| l.strip_prefix("HK_RESULT ")).and_then(|j| serde_json::from_str(j).ok())
}

fn fail(ws: &Ws, rec: &mut DataKernel, why: String) -> Result<Data> {
    rec.failures += 1;
    rec.status = "failed".into();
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
