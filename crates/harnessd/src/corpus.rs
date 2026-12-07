//! The harness-owned public corpus (docs/m1-s3.md "Public work and local optima").
//!
//! At onboarding and then daily the harness itself (never a worker) fetches:
//! - the code cells of the top `TOP_VOTES` notebooks by votes and the top `TOP_SCORE` by score
//!   (`kernels list --competition <c> --sort-by voteCount|scoreDescending`), stored as extracted
//!   code text (not ipynb JSON) under `<ws>/intel/kernels/<name>.txt`, with first-seen timestamps;
//! - the `submission.csv` of the top `TOP_SUBS` by score (`kernels output --file-pattern`),
//!   at most `SUBS_CAP_BYTES` in total, under `<ws>/intel/subs/<name>.csv`.
//!
//! Notebooks the strategist reads through `kaggle_read` are added too (source "kaggle_read").
//!
//! The corpus feeds the provenance backstop (`provenance.rs`), the prediction-twin gate
//! (`twins.rs`) and, for `EnsembleAllowed` competitions, attribution metadata (ref, author,
//! version, licence, sha) for the per-task bank.
//!
//! Public floor: the Kaggle CLI's `kernels list` exposes only ref, title, author, lastRunTime
//! and totalVotes (checked against CLI 2.2.5 on titanic, 2026-11-28): no notebook score. A score
//! field is picked up automatically if a later CLI exposes one. Until then the floor is the best
//! LB score a notebook title claims near our own (`public_track::parse_claim`), kind "claimed"
//! (unverified); with no such claim gap mode stays dormant (logged). Nothing is ever run or
//! submitted to obtain one.

use crate::kjobs::Kaggle;
use crate::model::*;
use crate::ops;
use crate::paths::{self, Ws};
use crate::store;
use anyhow::{Context, Result};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub const TOP_VOTES: usize = 30;
pub const TOP_SCORE: usize = 20;
pub const TOP_SUBS: usize = 10;
pub const SUBS_CAP_BYTES: u64 = 50 * 1024 * 1024;
pub const REFRESH_EVERY_H: i64 = 24;

/// List fields that would carry a notebook's public score, if the CLI exposed one.
const SCORE_FIELDS: &[&str] = &["bestPublicScore", "publicScore", "public_score", "score", "bestScore"];

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CorpusEntry {
    #[serde(rename = "ref")]
    pub kref: String,
    /// File stem under intel/kernels/ and intel/subs/.
    pub name: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub votes: i64,
    /// `lastRunTime` from the list: our version marker (the CLI exposes no version number).
    #[serde(default)]
    pub last_run: Option<String>,
    /// When the harness first cached this notebook (prior-art cut-off for provenance).
    pub first_seen: DateTime<Utc>,
    #[serde(default)]
    pub last_pulled: Option<DateTime<Utc>>,
    /// "votes", "score", "kaggle_read".
    #[serde(default)]
    pub sources: Vec<String>,
    #[serde(default)]
    pub vote_rank: Option<u32>,
    #[serde(default)]
    pub score_rank: Option<u32>,
    #[serde(default)]
    pub code_sha: Option<String>,
    #[serde(default)]
    pub code_bytes: u64,
    #[serde(default)]
    pub language: Option<String>,
    /// Not exposed by the CLI (list or pull metadata): None = unknown. EnsembleAllowed banking
    /// must treat an unknown licence as "refuse".
    #[serde(default)]
    pub licence: Option<String>,
    /// Public LB score if the CLI ever exposes it (never claimed, never trusted for banking).
    #[serde(default)]
    pub public_score: Option<f64>,
    /// LB score the notebook's title claims (`public_track::parse_claim`, near our own score):
    /// unverified, feeds the public floor as "claimed", never banking.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claimed_score: Option<f64>,
    /// Sources declared in the notebook's kernel-metadata.json (`dataset_sources`,
    /// `kernel_sources`, `competition_sources`, `model_sources`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dataset_sources: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kernel_sources: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub competition_sources: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub model_sources: Vec<String>,
    /// When the declared sources above were read from kernel-metadata.json. None: never read
    /// (an index older than the metadata, or a pull without metadata), so empty lists mean
    /// "unknown", not "no inputs".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sources_at: Option<DateTime<Utc>>,
    /// The notebook runs on a GPU (`enable_gpu` in its kernel-metadata.json). None: not read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enable_gpu: Option<bool>,
    /// Failed attempts to read the sources of a notebook whose sources are unknown (nbinputs.rs).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub sources_tries: u32,
    /// An identical copy (same code_sha) of this already-stored notebook: its code file and
    /// submission are not stored again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork_of: Option<String>,
    #[serde(default)]
    pub sub_file: Option<String>,
    #[serde(default)]
    pub sub_bytes: u64,
    #[serde(default)]
    pub sub_sha: Option<String>,
    /// `last_run` of the version the submission was taken from.
    #[serde(default)]
    pub sub_last_run: Option<String>,
    /// Why the submission was not stored (too big, missing, error).
    #[serde(default)]
    pub sub_note: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CorpusMeta {
    pub last_refresh: Option<DateTime<Utc>>,
    #[serde(default)]
    pub policy: String,
    #[serde(default)]
    pub notebooks: usize,
    #[serde(default)]
    pub subs: usize,
    #[serde(default)]
    pub subs_bytes: u64,
    /// Fields the list rows carried at the last refresh.
    #[serde(default)]
    pub list_fields: Vec<String>,
    #[serde(default)]
    pub public_floor: Option<f64>,
    #[serde(default)]
    pub public_floor_ref: Option<String>,
    /// "list score" (a score field of `kernels list`) or "claimed" (a notebook title's claim).
    #[serde(default)]
    pub floor_kind: String,
    #[serde(default)]
    pub floor_note: String,
    #[serde(default)]
    pub errors: Vec<String>,
    /// A submission download came back empty (exit 0, nothing downloaded) without the output
    /// listing saying there is no submission.csv: refresh again at this time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_at: Option<DateTime<Utc>>,
    /// Consecutive retry refreshes (at most `MAX_RETRIES` before the daily cadence resumes).
    #[serde(default)]
    pub retries: u32,
}

/// Minutes until a retry refresh after an empty download, and how many in a row.
pub const RETRY_MIN: i64 = 40;
pub const MAX_RETRIES: u32 = 3;

pub fn intel_dir(ws: &Ws) -> PathBuf {
    ws.root.join("intel")
}
pub fn kernels_dir(ws: &Ws) -> PathBuf {
    intel_dir(ws).join("kernels")
}
pub fn subs_dir(ws: &Ws) -> PathBuf {
    intel_dir(ws).join("subs")
}
fn index_path(ws: &Ws) -> PathBuf {
    kernels_dir(ws).join("index.json")
}
fn meta_path(ws: &Ws) -> PathBuf {
    intel_dir(ws).join("corpus.json")
}

/// File stem for a kernel ref.
pub fn name_for(kref: &str) -> String {
    kref.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect()
}

pub fn index(ws: &Ws) -> Result<Vec<CorpusEntry>> {
    let p = index_path(ws);
    if !p.exists() {
        return Ok(vec![]);
    }
    store::load_json(&p)
}

pub(crate) fn save_index(ws: &Ws, idx: &[CorpusEntry]) -> Result<()> {
    paths::ensure_dir(&kernels_dir(ws))?;
    store::save_json(&index_path(ws), &idx)
}

pub fn meta(ws: &Ws) -> Result<CorpusMeta> {
    let p = meta_path(ws);
    if !p.exists() {
        return Ok(CorpusMeta::default());
    }
    store::load_json(&p)
}

/// A cached notebook for provenance: (name, ref, first seen, code path).
#[derive(Clone, Debug)]
pub struct Notebook {
    pub name: String,
    pub kref: String,
    pub first_seen: DateTime<Utc>,
    pub path: PathBuf,
}

/// Every cached notebook with code on disk. Files without an index row (older caches) use
/// their mtime as first-seen.
pub fn notebooks(ws: &Ws) -> Result<Vec<Notebook>> {
    let dir = kernels_dir(ws);
    let idx = index(ws)?;
    let mut out: Vec<Notebook> = vec![];
    for e in &idx {
        let p = dir.join(format!("{}.txt", e.name));
        if p.exists() {
            out.push(Notebook { name: e.name.clone(), kref: e.kref.clone(), first_seen: e.first_seen, path: p });
        }
    }
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for f in rd.flatten() {
            let p = f.path();
            if p.extension().and_then(|x| x.to_str()) != Some("txt") {
                continue;
            }
            let stem = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
            if out.iter().any(|n| n.name == stem) {
                continue;
            }
            let t = f.metadata().ok().and_then(|m| m.modified().ok()).map(DateTime::<Utc>::from).unwrap_or_else(Utc::now);
            out.push(Notebook { name: stem.clone(), kref: stem.replacen('_', "/", 1), first_seen: t, path: p });
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// A stored public submission: (corpus entry, csv path).
pub fn submissions(ws: &Ws) -> Result<Vec<(CorpusEntry, PathBuf)>> {
    let d = subs_dir(ws);
    Ok(index(ws)?
        .into_iter()
        .filter_map(|e| {
            let p = d.join(e.sub_file.clone()?);
            p.exists().then_some((e, p))
        })
        .collect())
}

/// Store a notebook's code (extracted code text) and register it. Keeps the original
/// first-seen time when the notebook is already known.
/// Record what a list row says of a notebook (author, title, lastRunTime version) in the index.
pub fn set_listing(ws: &Ws, kref: &str, author: &str, title: &str, last_run: Option<String>) -> Result<CorpusEntry> {
    let mut idx = index(ws)?;
    let e = idx.iter_mut().find(|e| e.kref == kref).with_context(|| format!("{kref} is not in the corpus"))?;
    if !author.is_empty() {
        e.author = author.into();
    }
    if !title.is_empty() {
        e.title = title.into();
    }
    if last_run.is_some() {
        e.last_run = last_run;
    }
    let out = e.clone();
    save_index(ws, &idx)?;
    Ok(out)
}

pub fn record_code(ws: &Ws, kref: &str, code: &str, source: &str) -> Result<CorpusEntry> {
    let mut idx = index(ws)?;
    let e = upsert_code(ws, &mut idx, kref, code, source, None)?;
    save_index(ws, &idx)?;
    Ok(e)
}

/// The declared sources of a kernel-metadata.json, by key (strings only). Pure.
pub fn meta_sources(m: &Value, key: &str) -> Vec<String> {
    m.get(key).and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_str()).map(String::from).filter(|s| !s.is_empty()).collect()).unwrap_or_default()
}

/// Another entry whose stored code has this sha (the notebook is an identical fork of it). Pure.
pub fn fork_origin(idx: &[CorpusEntry], kref: &str, sha: &str) -> Option<String> {
    idx.iter().find(|e| e.kref != kref && e.fork_of.is_none() && e.code_sha.as_deref() == Some(sha)).map(|e| e.kref.clone())
}

fn upsert_code(ws: &Ws, idx: &mut Vec<CorpusEntry>, kref: &str, code: &str, source: &str, meta: Option<&Value>) -> Result<CorpusEntry> {
    let name = name_for(kref);
    paths::ensure_dir(&kernels_dir(ws))?;
    let sha = store::sha256_hex(code.as_bytes());
    // Corpus refresh: an identical fork of a stored notebook is recorded, not stored again
    // (kaggle_read always stores what the strategist read).
    let fork = if source == "kaggle_read" { None } else { fork_origin(idx, kref, &sha) };
    let file = kernels_dir(ws).join(format!("{name}.txt"));
    if fork.is_none() {
        std::fs::write(&file, code)?;
    } else {
        let _ = std::fs::remove_file(&file);
    }
    let pos = match idx.iter().position(|e| e.kref == kref) {
        Some(p) => p,
        None => {
            idx.push(CorpusEntry { kref: kref.into(), name: name.clone(), first_seen: now(), ..Default::default() });
            idx.len() - 1
        }
    };
    let e = &mut idx[pos];
    if !e.sources.iter().any(|s| s == source) {
        e.sources.push(source.into());
    }
    e.code_sha = Some(sha);
    e.code_bytes = code.len() as u64;
    e.last_pulled = Some(now());
    e.fork_of = fork;
    // kernel-metadata.json has no licence field: `licence` stays None (unknown).
    if let Some(m) = meta.filter(|m| m.is_object()) {
        if let Some(l) = m.get("language").and_then(|v| v.as_str()) {
            e.language = Some(l.into());
        }
        e.dataset_sources = meta_sources(m, "dataset_sources");
        e.kernel_sources = meta_sources(m, "kernel_sources");
        e.competition_sources = meta_sources(m, "competition_sources");
        e.model_sources = meta_sources(m, "model_sources");
        e.enable_gpu = Some(m.get("enable_gpu").and_then(|v| v.as_bool()).unwrap_or(false));
        e.sources_at = Some(now());
        e.sources_tries = 0;
    }
    Ok(e.clone())
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// Record a notebook's declared sources from its kernel-metadata.json (nbinputs.rs fetches them
/// for entries cached before the index kept them). A non-object `meta` counts as a failed try.
pub fn record_sources(ws: &Ws, kref: &str, meta: &Value) -> Result<CorpusEntry> {
    let mut idx = index(ws)?;
    let e = idx.iter_mut().find(|e| e.kref == kref).with_context(|| format!("{kref} is not in the corpus"))?;
    if meta.is_object() {
        e.dataset_sources = meta_sources(meta, "dataset_sources");
        e.kernel_sources = meta_sources(meta, "kernel_sources");
        e.competition_sources = meta_sources(meta, "competition_sources");
        e.model_sources = meta_sources(meta, "model_sources");
        e.enable_gpu = Some(meta.get("enable_gpu").and_then(|v| v.as_bool()).unwrap_or(false));
        e.sources_at = Some(now());
        e.sources_tries = 0;
    } else {
        e.sources_tries += 1;
    }
    let out = e.clone();
    save_index(ws, &idx)?;
    Ok(out)
}

/// A failed attempt to read a notebook's sources.
pub fn note_sources_failed(ws: &Ws, kref: &str) -> Result<()> {
    let mut idx = index(ws)?;
    if let Some(e) = idx.iter_mut().find(|e| e.kref == kref) {
        e.sources_tries += 1;
        save_index(ws, &idx)?;
    }
    Ok(())
}

fn jstr(v: &Value, k: &str) -> String {
    match v.get(k) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

/// A notebook's public score from a list row, if the row carries one. Pure.
pub fn row_score(v: &Value) -> Option<f64> {
    SCORE_FIELDS.iter().find_map(|k| match v.get(*k) {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => s.trim().parse().ok(),
        _ => None,
    })
}

/// Best public score among entries (the public floor), with its ref. Pure.
pub fn public_floor(entries: &[CorpusEntry], dir: Direction) -> Option<(f64, String)> {
    let mut best: Option<(f64, String)> = None;
    for e in entries {
        let Some(s) = e.public_score.filter(|s| s.is_finite()) else { continue };
        if best.as_ref().map(|b| dir.better(s, b.0)).unwrap_or(true) {
            best = Some((s, e.kref.clone()));
        }
    }
    best
}

/// Best title-claimed score among entries (the "claimed" public floor), with its ref. Pure.
pub fn claimed_floor(entries: &[CorpusEntry], dir: Direction) -> Option<(f64, String)> {
    let mut best: Option<(f64, String)> = None;
    for e in entries {
        let Some(s) = e.claimed_score.filter(|s| s.is_finite()) else { continue };
        if best.as_ref().map(|b| dir.better(s, b.0)).unwrap_or(true) {
            best = Some((s, e.kref.clone()));
        }
    }
    best
}

/// Our own score on the LB's scale, the reference titles' claims are read against: the
/// objective lane's overall score, else the champion's LB score, else its holdout.
fn our_reference(ws: &Ws, comp: &Comp) -> Option<f64> {
    let v = if comp.scorer == ScorerType::ExactObjective {
        crate::objective::overall(ws, comp).ok().map(|x| x.0)
    } else {
        crate::context::load_state(ws).ok().and_then(|s| s.champion).map(|c| c.lb.unwrap_or(c.holdout))
    };
    v.filter(|v| v.is_finite() && *v > 0.0)
}

/// What an empty submission download (exit 0, nothing downloaded) means, from the output listing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EmptyDownload {
    /// The listing has files but no submission.csv.
    NoSubmission,
    /// The listing has a submission.csv, or is itself empty: try again later.
    Retry,
}

/// Pure.
pub fn empty_download_verdict(listed: &[String]) -> EmptyDownload {
    let has_sub = listed.iter().any(|n| n == "submission.csv" || n.ends_with("/submission.csv"));
    if listed.is_empty() || has_sub {
        EmptyDownload::Retry
    } else {
        EmptyDownload::NoSubmission
    }
}

pub fn due(ws: &Ws) -> bool {
    let m = meta(ws).unwrap_or_default();
    if m.retry_at.map(|t| now() >= t).unwrap_or(false) {
        return true;
    }
    match m.last_refresh {
        Some(t) => now() - t >= Duration::hours(REFRESH_EVERY_H),
        None => true,
    }
}

fn dir_bytes(p: &Path) -> u64 {
    std::fs::read_dir(p).map(|rd| rd.flatten().filter_map(|e| e.metadata().ok()).filter(|m| m.is_file()).map(|m| m.len()).sum()).unwrap_or(0)
}

/// Refresh the corpus with the real CLI.
pub async fn refresh(ws: &Ws, comp: &Comp) -> Result<CorpusMeta> {
    let kg = Kaggle::reader();
    refresh_with(ws, comp, &kg).await
}

/// Refresh with a given client (tests use a fake CLI). Never fatal for single notebooks.
pub async fn refresh_with(ws: &Ws, comp: &Comp, kg: &Kaggle) -> Result<CorpusMeta> {
    let policy = if crate::provenance::ideas_only(comp) { "ideas_only" } else { "ensemble_allowed" };
    let mut errors = vec![];
    let mut fields: Vec<String> = vec![];
    let mut lists: Vec<(&str, Vec<Value>)> = vec![];
    for (sort, n) in [("voteCount", TOP_VOTES), ("scoreDescending", TOP_SCORE)] {
        match kg.kernels_list_json(&comp.competition, sort, n).await {
            Ok(rows) => {
                if let Some(Value::Object(o)) = rows.first() {
                    for k in o.keys() {
                        if !fields.contains(k) {
                            fields.push(k.clone());
                        }
                    }
                }
                lists.push((sort, rows.into_iter().take(n).collect()));
            }
            Err(e) => errors.push(format!("kernels list {sort}: {}", store::tail(&format!("{e:#}"), 300))),
        }
    }
    let mut idx = index(ws)?;
    // Ranks are per refresh.
    for e in idx.iter_mut() {
        e.vote_rank = None;
        e.score_rank = None;
    }
    let mut order: Vec<String> = vec![];
    for (sort, rows) in &lists {
        for (i, r) in rows.iter().enumerate() {
            let kref = jstr(r, "ref");
            if !crate::kjobs::valid_kernel_ref(&kref) {
                continue;
            }
            let pos = match idx.iter().position(|e| e.kref == kref) {
                Some(p) => p,
                None => {
                    idx.push(CorpusEntry { kref: kref.clone(), name: name_for(&kref), first_seen: now(), ..Default::default() });
                    idx.len() - 1
                }
            };
            let e = &mut idx[pos];
            e.title = jstr(r, "title");
            e.author = jstr(r, "author");
            e.votes = r.get("totalVotes").and_then(|v| v.as_i64()).unwrap_or(e.votes);
            let lr = jstr(r, "lastRunTime");
            let src = if *sort == "voteCount" { "votes" } else { "score" };
            if !e.sources.iter().any(|s| s == src) {
                e.sources.push(src.into());
            }
            if *sort == "voteCount" {
                e.vote_rank = Some(i as u32 + 1);
            } else {
                e.score_rank = Some(i as u32 + 1);
            }
            if let Some(s) = row_score(r) {
                e.public_score = Some(s);
            }
            let stored = e.fork_of.is_some() || kernels_dir(ws).join(format!("{}.txt", e.name)).exists();
            let changed = e.last_run.as_deref() != Some(lr.as_str()) || !stored;
            if !lr.is_empty() {
                e.last_run = Some(lr);
            }
            if changed && !order.contains(&kref) {
                order.push(kref);
            }
        }
    }
    // Pull changed or new notebooks' code.
    for kref in &order {
        match kg.kernel_pull_code(kref).await {
            Ok((code, m)) => {
                let src = idx.iter().find(|e| &e.kref == kref).and_then(|e| e.sources.first().cloned()).unwrap_or_else(|| "votes".into());
                upsert_code(ws, &mut idx, kref, &code, &src, Some(&m))?;
            }
            Err(e) => errors.push(format!("pull {kref}: {}", store::tail(&format!("{e:#}"), 300))),
        }
    }
    // Top submissions by score, capped in total size.
    let sd = subs_dir(ws);
    paths::ensure_dir(&sd)?;
    let mut by_score: Vec<usize> = (0..idx.len()).filter(|&i| idx[i].score_rank.map(|r| r as usize <= TOP_SUBS).unwrap_or(false)).collect();
    by_score.sort_by_key(|&i| idx[i].score_rank);
    let mut total: u64 = 0;
    let mut retry = false;
    for i in by_score {
        let (kref, name, lr) = (idx[i].kref.clone(), idx[i].name.clone(), idx[i].last_run.clone());
        let dest = sd.join(format!("{name}.csv"));
        if dest.exists() && idx[i].sub_last_run == lr {
            total += idx[i].sub_bytes;
            continue;
        }
        // An identical fork's submission adds nothing: not downloaded again.
        if let Some(o) = idx[i].fork_of.clone() {
            idx[i].sub_note = Some(format!("fork of {o} (same code): submission not stored again"));
            continue;
        }
        let tmp = sd.join(format!(".tmp-{name}"));
        let _ = std::fs::remove_dir_all(&tmp);
        paths::ensure_dir(&tmp)?;
        // Only submission.csv (no log: it can be large and is not used here).
        let got = kg.output_files_only(&kref, &tmp, &["submission.csv"]).await;
        let f = match &got {
            Ok(files) => files.iter().find(|p| p.file_name().map(|n| n == "submission.csv").unwrap_or(false)).cloned().unwrap_or_else(|| tmp.join("submission.csv")),
            Err(_) => tmp.join("submission.csv"),
        };
        // Exit 0 with nothing downloaded: a real "no submission.csv" only when the output
        // listing says so; otherwise retryable.
        let empty_verdict = match &got {
            Ok(files) if files.is_empty() && !f.exists() => Some(match kg.kernel_files(&kref).await {
                Ok(names) => empty_download_verdict(&names),
                Err(_) => EmptyDownload::Retry,
            }),
            _ => None,
        };
        let e = &mut idx[i];
        match empty_verdict {
            Some(EmptyDownload::NoSubmission) => {
                e.sub_note = Some("no submission.csv in the notebook's output".into());
                let _ = std::fs::remove_dir_all(&tmp);
                continue;
            }
            Some(EmptyDownload::Retry) => {
                e.sub_note = Some("download came back empty (exit 0, no files): retrying within the hour".into());
                retry = true;
                let _ = std::fs::remove_dir_all(&tmp);
                continue;
            }
            None => {}
        }
        match got {
            Ok(_) if f.exists() => {
                let n = std::fs::metadata(&f).map(|m| m.len()).unwrap_or(0);
                if total + n > SUBS_CAP_BYTES {
                    e.sub_note = Some(format!("skipped: {n} bytes would exceed the {SUBS_CAP_BYTES}-byte cap"));
                } else {
                    std::fs::rename(&f, &dest)?;
                    let bytes = std::fs::read(&dest)?;
                    total += n;
                    e.sub_file = Some(format!("{name}.csv"));
                    e.sub_bytes = n;
                    e.sub_sha = Some(store::sha256_hex(&bytes));
                    e.sub_last_run = lr;
                    e.sub_note = None;
                }
            }
            Ok(_) => e.sub_note = Some("no submission.csv in the notebook's output".into()),
            Err(err) => e.sub_note = Some(format!("output failed: {}", store::tail(&format!("{err:#}"), 200))),
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }
    // Claimed scores: the LB score a title claims near our own (public_track::parse_claim).
    // Claims are read near our own score and near the leaderboard's top 3 (a title claiming a
    // score close to the top of the board is plausible; one claiming ours is too).
    let ours = our_reference(ws, comp);
    let top3 = crate::context::load_state(ws).ok().and_then(|s| s.frontier.top3_lb).filter(|v| v.is_finite() && *v > 0.0);
    let refs: Vec<f64> = [ours, top3].into_iter().flatten().collect();
    for e in idx.iter_mut() {
        e.claimed_score = refs.iter().filter_map(|o| crate::public_track::parse_claim(&e.title, *o, comp.direction)).reduce(|a, b| if comp.direction.better(a, b) { a } else { b });
    }
    save_index(ws, &idx)?;
    let (floor, floor_kind) = match public_floor(&idx, comp.direction) {
        Some(f) => (Some(f), "list score"),
        None => (claimed_floor(&idx, comp.direction), "claimed"),
    };
    let floor_note = match &floor {
        Some((s, r)) if floor_kind == "claimed" => format!("public floor {s} claimed in the title of {r} (unverified)"),
        Some((s, r)) => format!("public floor {s} from {r} (kernel list score)"),
        None => format!(
            "no public notebook score obtainable: `kernels list` exposes only [{}] and no title claims a score near ours ({}); public gap mode is dormant",
            if fields.is_empty() { "nothing".to_string() } else { fields.join(", ") },
            ours.map(|o| o.to_string()).unwrap_or_else(|| "no own score yet".into())
        ),
    };
    let prev = meta(ws).unwrap_or_default();
    let retries = if retry { prev.retries + 1 } else { 0 };
    let retry_at = (retry && retries <= MAX_RETRIES).then(|| now() + Duration::minutes(RETRY_MIN));
    let m = CorpusMeta {
        last_refresh: Some(now()),
        policy: policy.into(),
        notebooks: notebooks(ws)?.len(),
        subs: submissions(ws)?.len(),
        subs_bytes: dir_bytes(&sd),
        list_fields: fields,
        public_floor: floor.as_ref().map(|f| f.0),
        public_floor_ref: floor.as_ref().map(|f| f.1.clone()),
        floor_kind: if floor.is_some() { floor_kind.into() } else { String::new() },
        floor_note,
        errors,
        retry_at,
        retries: if retry_at.is_some() { retries } else { 0 },
    };
    paths::ensure_dir(&intel_dir(ws))?;
    store::save_json(&meta_path(ws), &m)?;
    ops::event(ws, "corpus_refresh", json!({"notebooks": m.notebooks, "subs": m.subs, "subs_bytes": m.subs_bytes, "floor": m.public_floor, "note": m.floor_note, "errors": m.errors.len()}))?;
    Ok(m)
}

/// Attribution record of one public source (used by the EnsembleAllowed per-task bank, next) (EnsembleAllowed): ref, version, author, licence, sha.
#[allow(dead_code)]
pub fn attribution(e: &CorpusEntry) -> Value {
    json!({
        "ref": e.kref,
        "version": e.last_run,
        "author": e.author,
        "licence": e.licence.clone().unwrap_or_else(|| "unknown (not exposed by the Kaggle CLI)".into()),
        "code_sha": e.code_sha,
        "sub_sha": e.sub_sha,
        "licence_known": e.licence.is_some(),
    })
}

/// Attribution list for EnsembleAllowed workspaces.
#[allow(dead_code)]
pub fn attributions(ws: &Ws) -> Result<Vec<Value>> {
    Ok(index(ws)?.iter().map(attribution).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn fake_kaggle(dir: &Path) -> PathBuf {
        let fx = dir.join("fx");
        std::fs::create_dir_all(&fx).unwrap();
        let nb = json!({"cells": [{"cell_type": "markdown", "source": "# hi"}, {"cell_type": "code", "source": ["import pandas as pd\n", "x = 1\n"]}]});
        std::fs::write(fx.join("nb.ipynb"), nb.to_string()).unwrap();
        let nb2 = json!({"cells": [{"cell_type": "code", "source": ["import pandas as pd\n", "y = 2\n"]}]});
        std::fs::write(fx.join("nb2.ipynb"), nb2.to_string()).unwrap();
        let meta = json!({"id": "b/two", "language": "python", "dataset_sources": ["someone/extra-data"], "kernel_sources": ["c/three"], "competition_sources": ["comp-x"], "model_sources": []});
        std::fs::write(fx.join("kernel-metadata.json"), meta.to_string()).unwrap();
        std::fs::write(fx.join("submission.csv"), "id,y\n1,0\n2,1\n").unwrap();
        let script = dir.join("fake-kaggle");
        std::fs::write(
            &script,
            format!(
                r#"#!/bin/sh
F={fx}
case "$1 $2" in
"kernels list")
  case "$*" in
    *voteCount*) echo '[{{"ref":"a/one","title":"One","author":"A","lastRunTime":"2026-01-01","totalVotes":10}},{{"ref":"b/two","title":"Two","author":"B","lastRunTime":"2026-01-02","totalVotes":5}}]' ;;
    *) echo '[{{"ref":"b/two","title":"Two","author":"B","lastRunTime":"2026-01-02","totalVotes":5}}]' ;;
  esac ;;
"kernels pull")
  echo x >> "$F/pulls"
  case "$3" in
    b/two) cp "$F/nb2.ipynb" "$5/nb.ipynb"; cp "$F/kernel-metadata.json" "$5/" ;;
    *) cp "$F/nb.ipynb" "$5/" ;;
  esac ;;
"kernels output")
  cp "$F/submission.csv" "$5/" ;;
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
    async fn refresh_stores_code_text_subs_and_first_seen() {
        let d = tempfile::tempdir().unwrap();
        let ws = Ws { slug: "c".into(), root: d.path().join("ws") };
        std::fs::create_dir_all(&ws.root).unwrap();
        let bin = fake_kaggle(d.path());
        let kg = Kaggle::with_bin("u", bin.to_str().unwrap());
        let comp = Comp { competition: "comp-x".into(), ..Default::default() };
        let m = refresh_with(&ws, &comp, &kg).await.unwrap();
        assert_eq!(m.notebooks, 2, "{m:?}");
        assert_eq!(m.subs, 1);
        assert!(m.public_floor.is_none() && m.floor_note.contains("dormant"), "{}", m.floor_note);
        let code = std::fs::read_to_string(kernels_dir(&ws).join("b_two.txt")).unwrap();
        assert!(code.contains("import pandas as pd") && !code.contains("cell_type"), "{code}");
        assert!(std::fs::read_to_string(kernels_dir(&ws).join("a_one.txt")).unwrap().starts_with("# # hi"), "markdown kept as a comment");
        let idx = index(&ws).unwrap();
        let two = idx.iter().find(|e| e.kref == "b/two").unwrap();
        assert_eq!(two.dataset_sources, vec!["someone/extra-data".to_string()]);
        assert_eq!(two.kernel_sources, vec!["c/three".to_string()]);
        assert_eq!(two.competition_sources, vec!["comp-x".to_string()]);
        assert!(two.licence.is_none() && two.fork_of.is_none());
        assert_eq!(two.score_rank, Some(1));
        assert_eq!(two.vote_rank, Some(2));
        assert!(two.sub_file.is_some() && two.sub_sha.is_some());
        let one = idx.iter().find(|e| e.kref == "a/one").unwrap();
        assert!(one.sub_file.is_none(), "only score-ranked notebooks get a submission");
        let first = two.first_seen;
        // Second refresh: unchanged versions are not pulled again; first_seen is kept.
        refresh_with(&ws, &comp, &kg).await.unwrap();
        let pulls = std::fs::read_to_string(d.path().join("fx/pulls")).unwrap();
        assert_eq!(pulls.lines().count(), 2);
        assert_eq!(index(&ws).unwrap().iter().find(|e| e.kref == "b/two").unwrap().first_seen, first);
        // kaggle_read caching keeps first_seen and adds the source.
        let e = record_code(&ws, "b/two", "print(2)\n", "kaggle_read").unwrap();
        assert_eq!(e.first_seen, first);
        assert!(e.sources.contains(&"kaggle_read".to_string()));
        assert_eq!(notebooks(&ws).unwrap().len(), 2);
        assert_eq!(attribution(&e)["licence_known"], json!(false));
    }

    /// Real, read-only: what `kernels list --sort-by scoreDescending` exposes
    /// (`cargo test -p harnessd -- --ignored corpus_real`). On CLI 2.2.5: ref, title, author,
    /// lastRunTime, totalVotes, and no score, so the public floor is None and gap mode is dormant.
    #[tokio::test]
    #[ignore]
    async fn corpus_real_kernels_list_fields() {
        let kg = Kaggle::reader();
        let rows = kg.kernels_list_json("titanic", "scoreDescending", 5).await.unwrap();
        assert!(!rows.is_empty());
        let keys: Vec<String> = rows[0].as_object().unwrap().keys().cloned().collect();
        eprintln!("kernels list fields: {keys:?}; score: {:?}", row_score(&rows[0]));
        assert!(keys.contains(&"ref".to_string()) && keys.contains(&"totalVotes".to_string()));
    }

    #[test]
    fn score_fields_and_floor() {
        assert_eq!(row_score(&json!({"ref": "a/b", "totalVotes": 3})), None);
        assert_eq!(row_score(&json!({"bestPublicScore": "0.81"})), Some(0.81));
        let e = |r: &str, s: Option<f64>| CorpusEntry { kref: r.into(), public_score: s, first_seen: now(), ..Default::default() };
        let es = vec![e("a/x", Some(0.7)), e("a/y", Some(0.9)), e("a/z", None)];
        assert_eq!(public_floor(&es, Direction::Max).unwrap().1, "a/y");
        assert_eq!(public_floor(&es, Direction::Min).unwrap().1, "a/x");
        assert!(public_floor(&[e("a/z", None)], Direction::Max).is_none());
    }

    #[test]
    fn claimed_floor_from_titles() {
        let e = |r: &str, title: &str| CorpusEntry { kref: r.into(), title: title.into(), first_seen: now(), ..Default::default() };
        let mut es = vec![e("a/x", "Titanic | LB 0.80382 | stacking"), e("a/y", "0.82 top 3% simple WCG"), e("a/z", "EDA 2026 tutorial")];
        for x in es.iter_mut() {
            x.claimed_score = crate::public_track::parse_claim(&x.title, 0.78, Direction::Max);
        }
        assert_eq!(es[2].claimed_score, None);
        let (s, r) = claimed_floor(&es, Direction::Max).unwrap();
        assert_eq!((s, r.as_str()), (0.82, "a/y"));
        assert!(public_floor(&es, Direction::Max).is_none(), "a claim is not a list score");
    }

    #[test]
    fn empty_downloads_retry_unless_the_listing_has_no_submission() {
        assert_eq!(empty_download_verdict(&[]), EmptyDownload::Retry);
        assert_eq!(empty_download_verdict(&["submission.csv".into()]), EmptyDownload::Retry);
        assert_eq!(empty_download_verdict(&["out/submission.csv".into(), "x.png".into()]), EmptyDownload::Retry);
        assert_eq!(empty_download_verdict(&["model.pkl".into(), "__results__.html".into()]), EmptyDownload::NoSubmission);
    }

    #[test]
    fn metadata_sources_and_forks() {
        let m = json!({"dataset_sources": ["a/b", "", 3], "kernel_sources": [], "license": "nope"});
        assert_eq!(meta_sources(&m, "dataset_sources"), vec!["a/b".to_string()]);
        assert!(meta_sources(&m, "model_sources").is_empty());
        let e = |r: &str, sha: &str, fork: Option<&str>| CorpusEntry { kref: r.into(), code_sha: Some(sha.into()), fork_of: fork.map(String::from), first_seen: now(), ..Default::default() };
        let idx = vec![e("a/orig", "s1", None), e("b/copy", "s1", Some("a/orig")), e("c/other", "s2", None)];
        assert_eq!(fork_origin(&idx, "d/new", "s1").as_deref(), Some("a/orig"));
        assert_eq!(fork_origin(&idx, "a/orig", "s1"), None, "not a fork of itself");
        assert_eq!(fork_origin(&idx, "d/new", "s3"), None);
    }
}
