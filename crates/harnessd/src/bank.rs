//! Banked predictions (docs/m1-s3.md): every banked candidate keeps its holdout and test
//! predictions under `jobs/<exp>/full/out/`, recorded in `bank.jsonl`, within the workspace
//! size cap. Also the mechanical ensemble (greedy hill-climb blend) and the final-pick choice.
//! Final picks are chosen by holdout evidence only; the public LB is never a target.

use crate::model::*;
use crate::ops;
use crate::paths::Ws;
use crate::rescore::{col, id_key, num, read_csv};
use crate::store;
use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use serde_json::json;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

pub fn bank_path(ws: &Ws) -> PathBuf {
    ws.root.join("bank.jsonl")
}

pub(crate) fn out_dir(ws: &Ws, exp: &str) -> PathBuf {
    ws.jobs_dir().join(exp).join("full").join("out")
}

/// Latest row per exp.
pub fn latest(ws: &Ws) -> Result<BTreeMap<String, BankRec>> {
    let rows: Vec<BankRec> = store::read_jsonl(&bank_path(ws))?;
    let mut m = BTreeMap::new();
    for r in rows {
        m.insert(r.exp.clone(), r);
    }
    Ok(m)
}

/// Kept candidates whose files are still on disk.
pub fn kept(ws: &Ws) -> Result<Vec<BankRec>> {
    Ok(latest(ws)?
        .into_values()
        .filter(|r| r.status == BankStatus::Kept && Path::new(&r.holdout_preds).exists() && Path::new(&r.test_preds).exists())
        .collect())
}

/// Record a banked candidate's prediction files.
pub fn record(ws: &Ws, row: &LedgerRow) -> Result<()> {
    let d = out_dir(ws, &row.exp);
    let (h, t) = (d.join("hk_holdout_preds.csv"), d.join(crate::adapter::submission_file(ws)));
    if !h.exists() || !t.exists() {
        bail!("{}: banked but predictions missing under {}", row.exp, d.display());
    }
    let hb = std::fs::read(&h)?;
    let tb = std::fs::read(&t)?;
    // The optional predict_proba() output (wave-2 E1), when the run wrote both files.
    let both = d.join("hk_holdout_proba.csv").exists() && d.join("hk_test_proba.csv").exists();
    let proba = |f: &str| both.then(|| d.join(f).to_string_lossy().into_owned());
    store::append_jsonl(
        &bank_path(ws),
        &BankRec {
            ts: now(),
            exp: row.exp.clone(),
            holdout: row.holdout.unwrap_or(f64::NAN),
            holdout_preds: h.to_string_lossy().into(),
            test_preds: t.to_string_lossy().into(),
            holdout_bytes: hb.len() as u64,
            test_bytes: tb.len() as u64,
            holdout_sha: store::sha256_hex(&hb),
            test_sha: store::sha256_hex(&tb),
            status: BankStatus::Kept,
            note: None,
            holdout_proba: proba("hk_holdout_proba.csv"),
            test_proba: proba("hk_test_proba.csv"),
        },
    )
}

fn dir_size(p: &Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(p) else { return 0 };
    let mut n = 0;
    for e in rd.flatten() {
        let Ok(md) = e.metadata() else { continue };
        if md.is_dir() {
            n += dir_size(&e.path());
        } else {
            n += md.len();
        }
    }
    n
}

/// Experiments whose predictions must never be pruned: the champion and LB-probed ones.
fn protected(ws: &Ws) -> Result<HashSet<String>> {
    let st = crate::context::load_state(ws)?;
    let mut p: HashSet<String> = st.transfer.iter().map(|t| t.exp.clone()).collect();
    for c in [st.champion, st.prev_champion].into_iter().flatten() {
        p.insert(c.exp);
    }
    for g in ops::gates(ws)?.values() {
        if matches!(g.kind.as_str(), "submit" | "final_pick") {
            if let Some(e) = g.data.get("exp").and_then(|e| e.as_str()) {
                p.insert(e.into());
            }
            if let Some(ps) = g.data.get("picks").and_then(|e| e.as_array()) {
                p.extend(ps.iter().filter_map(|x| x.as_str().map(String::from)));
            }
        }
    }
    Ok(p)
}

/// Pruning order: weakest banked candidate first, never a protected one. Pure.
pub fn prune_order(cands: &[(String, f64)], protected: &HashSet<String>, dir: Direction) -> Vec<String> {
    let mut v: Vec<&(String, f64)> = cands.iter().filter(|(e, _)| !protected.contains(e)).collect();
    // Worst first: for Max ascending, for Min descending. NaN scores go first.
    v.sort_by(|a, b| {
        let (x, y) = (a.1, b.1);
        match (x.is_nan(), y.is_nan()) {
            (true, false) => std::cmp::Ordering::Less,
            (false, true) => std::cmp::Ordering::Greater,
            _ => match dir {
                Direction::Max => x.total_cmp(&y),
                Direction::Min => y.total_cmp(&x),
            },
        }
    });
    v.into_iter().map(|(e, _)| e.clone()).collect()
}

/// Keep the workspace under `Comp.workspace_cap_gb`: first drop outputs of unbanked
/// experiments, then the predictions of the weakest banked candidates (never the champion or
/// LB-probed ones). Logged in events and bank.jsonl.
pub fn enforce_cap(ws: &Ws, comp: &Comp) -> Result<Vec<String>> {
    let cap = (comp.workspace_cap_gb.max(0.0) * 1e9) as u64;
    let mut size = dir_size(&ws.root);
    if size <= cap {
        return Ok(vec![]);
    }
    let prot = protected(ws)?;
    let bank = latest(ws)?;
    let mut dropped = vec![];
    let rm = |p: &Path| -> u64 {
        let n = if p.is_dir() { dir_size(p) } else { std::fs::metadata(p).map(|m| m.len()).unwrap_or(0) };
        let _ = if p.is_dir() { std::fs::remove_dir_all(p) } else { std::fs::remove_file(p) };
        n
    };
    // 0. Prunable run files and build dirs (retention.rs): oldest first, protected runs kept.
    let mut freed = 0u64;
    {
        let n = crate::retention::free_for_cap(ws, size - cap);
        size = size.saturating_sub(n);
        freed += n;
    }
    // 1. Unbanked experiments' kernel outputs (smoke and full) — not ensemble material.
    let rows: Vec<LedgerRow> = store::read_jsonl(&ws.ledger())?;
    for r in &rows {
        if size <= cap {
            break;
        }
        if bank.contains_key(&r.exp) || prot.contains(&r.exp) {
            continue;
        }
        for m in ["smoke", "full"] {
            let o = ws.jobs_dir().join(&r.exp).join(m).join("out");
            if o.exists() {
                let n = rm(&o);
                size = size.saturating_sub(n);
                freed += n;
            }
        }
    }
    // 2. Weakest banked candidates.
    let cands: Vec<(String, f64)> = bank.values().filter(|b| b.status == BankStatus::Kept).map(|b| (b.exp.clone(), b.holdout)).collect();
    for e in prune_order(&cands, &prot, comp.direction) {
        if size <= cap {
            break;
        }
        let b = &bank[&e];
        let mut n = 0;
        for p in [Some(&b.holdout_preds), Some(&b.test_preds), b.holdout_proba.as_ref(), b.test_proba.as_ref()].into_iter().flatten() {
            n += rm(Path::new(p));
        }
        size = size.saturating_sub(n);
        freed += n;
        let mut pr = b.clone();
        pr.ts = now();
        pr.status = BankStatus::Pruned;
        pr.note = Some(format!("workspace over {:.2} GB cap", comp.workspace_cap_gb));
        store::append_jsonl(&bank_path(ws), &pr)?;
        dropped.push(e);
    }
    ops::event(ws, "workspace_pruned", json!({"dropped_banked": dropped, "freed_bytes": freed, "size_after": size, "cap": cap}))?;
    ops::fire(ws, &ops::Happening::BankPruned { exps: dropped.clone(), freed_bytes: freed });
    if size > cap {
        ops::notify(&format!("hk {}: workspace over cap", ws.slug), &format!("{:.2} GB after pruning (cap {:.2} GB); only protected files remain", size as f64 / 1e9, comp.workspace_cap_gb));
    }
    Ok(dropped)
}

// ---------- numeric predictions ----------

/// Metrics a weighted average of the banked predictions themselves makes sense for (the
/// twins check, twins.rs). The bank's blends cover every metric: `blend::blend_kind`.
pub fn blendable(metric: &str) -> bool {
    matches!(metric, "rmse" | "mae" | "rmsle" | "logloss" | "auc")
}

pub fn score(metric: &str, y: &[f64], p: &[f64]) -> Result<f64> {
    let n = y.len() as f64;
    if y.is_empty() || y.len() != p.len() {
        bail!("bad lengths");
    }
    Ok(match metric {
        "rmse" => (y.iter().zip(p).map(|(a, b)| (a - b).powi(2)).sum::<f64>() / n).sqrt(),
        "mae" => y.iter().zip(p).map(|(a, b)| (a - b).abs()).sum::<f64>() / n,
        "rmsle" => (y.iter().zip(p).map(|(a, b)| ((1.0 + b.max(0.0)).ln() - (1.0 + a.max(0.0)).ln()).powi(2)).sum::<f64>() / n).sqrt(),
        "logloss" => {
            let eps = 1e-15;
            -y.iter().zip(p).map(|(a, q)| {
                let q = q.clamp(eps, 1.0 - eps);
                a * q.ln() + (1.0 - a) * (1.0 - q).ln()
            }).sum::<f64>() / n
        }
        "auc" => crate::rescore::auc(y, p)?,
        other => bail!("metric {other} is not blendable"),
    })
}

/// Normalised ranks in [0, 1] (ties averaged), for rank-averaging AUC blends.
pub fn ranks(p: &[f64]) -> Vec<f64> {
    let n = p.len();
    let mut idx: Vec<usize> = (0..n).collect();
    idx.sort_by(|&a, &b| p[a].total_cmp(&p[b]));
    let mut r = vec![0.0; n];
    let mut i = 0;
    while i < n {
        let mut j = i;
        while j + 1 < n && p[idx[j + 1]] == p[idx[i]] {
            j += 1;
        }
        let avg = (i + j) as f64 / 2.0;
        for k in i..=j {
            r[idx[k]] = if n > 1 { avg / (n - 1) as f64 } else { 0.5 };
        }
        i = j + 1;
    }
    r
}

pub fn pearson(a: &[f64], b: &[f64]) -> f64 {
    let n = a.len().min(b.len()) as f64;
    if n < 2.0 {
        return 1.0;
    }
    let ma = a.iter().sum::<f64>() / n;
    let mb = b.iter().sum::<f64>() / n;
    let (mut sab, mut saa, mut sbb) = (0.0, 0.0, 0.0);
    for (x, y) in a.iter().zip(b) {
        sab += (x - ma) * (y - mb);
        saa += (x - ma).powi(2);
        sbb += (y - mb).powi(2);
    }
    if saa <= 0.0 || sbb <= 0.0 {
        return 1.0;
    }
    sab / (saa.sqrt() * sbb.sqrt())
}

fn weighted(preds: &[Vec<f64>], w: &[f64]) -> Vec<f64> {
    let n = preds[0].len();
    let tot: f64 = w.iter().sum();
    (0..n).map(|i| preds.iter().zip(w).map(|(p, wi)| p[i] * wi).sum::<f64>() / tot).collect()
}

/// Greedy forward selection with replacement (Caruana): start from the best single model, keep
/// adding the model that improves the blend most; stop when nothing improves. Returns integer
/// weights (counts). The blend score is never worse than the best single. Pure.
pub fn hill_climb(metric: &str, dir: Direction, y: &[f64], preds: &[Vec<f64>], max_iter: usize) -> Result<(Vec<f64>, f64)> {
    if preds.is_empty() {
        bail!("no candidates");
    }
    let singles: Vec<f64> = preds.iter().map(|p| score(metric, y, p)).collect::<Result<_>>()?;
    let mut best_i = 0;
    for i in 1..singles.len() {
        if dir.better(singles[i], singles[best_i]) {
            best_i = i;
        }
    }
    let mut w = vec![0.0; preds.len()];
    w[best_i] = 1.0;
    let mut cur = singles[best_i];
    for _ in 0..max_iter {
        let mut step: Option<(usize, f64)> = None;
        for j in 0..preds.len() {
            let mut w2 = w.clone();
            w2[j] += 1.0;
            let s = score(metric, y, &weighted(preds, &w2))?;
            if dir.better(s, step.map(|x| x.1).unwrap_or(cur)) {
                step = Some((j, s));
            }
        }
        match step {
            Some((j, s)) if dir.gain(s, cur) > 1e-12 => {
                w[j] += 1.0;
                cur = s;
            }
            _ => break,
        }
    }
    Ok((w, cur))
}

/// Out-of-fold blend folds.
pub const BLEND_FOLDS: usize = 5;
/// Holdouts smaller than this repeat the folds (`BLEND_REPS` shuffles) and average the
/// out-of-fold predictions, so one unlucky fold assignment doesn't decide.
pub const BLEND_SMALL: usize = 200;
pub const BLEND_REPS: usize = 5;

/// A stable 64-bit mix of (seed, i), for shuffles without a rand crate. Pure.
fn mix(seed: u64, i: u64) -> u64 {
    let mut z = seed.wrapping_add(i.wrapping_mul(0x9E37_79B9_7F4A_7C15)).wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Holdout rows grouped by block key (`step::holdout_blocks`: a group, or a time unit), in
/// first-appearance order, keys kept. Rows without a key are their own block. Pure.
pub fn keyed_blocks(ids: &[String], blocks: &HashMap<String, String>) -> Vec<(String, Vec<usize>)> {
    let mut order: Vec<String> = vec![];
    let mut m: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, id) in ids.iter().enumerate() {
        let k = blocks.get(id).cloned().unwrap_or_else(|| format!("\u{1}row{i}"));
        if !m.contains_key(&k) {
            order.push(k.clone());
        }
        m.entry(k).or_default().push(i);
    }
    order.into_iter().filter_map(|k| m.remove(&k).map(|v| (k, v))).collect()
}

/// Fold assignments for the out-of-fold blend (B1): per repetition, a fold id per row.
/// - With blocks: whole blocks per fold. Under a time scheme the blocks are ordered by their key
///   (numeric when it parses) and cut into `k` contiguous runs, once; otherwise blocks are
///   shuffled and dealt round-robin, `reps` times.
/// - Without blocks: rows sorted by label (ties shuffled) and dealt round-robin, so every fold
///   gets the same label mix (stratified for classes, by quantile for regression), `reps` times.
///
/// Fewer than 2 blocks or rows: no folds. Pure.
pub fn blend_folds(y: &[f64], blocks: Option<&[(String, Vec<usize>)]>, time: bool, k: usize, reps: usize, seed: u64) -> Vec<Vec<usize>> {
    let n = y.len();
    let reps = reps.max(1);
    match blocks {
        Some(bl) => {
            let nb = bl.len();
            if nb < 2 {
                return vec![];
            }
            let kk = k.clamp(2, nb);
            if time {
                let mut ord: Vec<usize> = (0..nb).collect();
                ord.sort_by(|&a, &b| match (bl[a].0.parse::<f64>(), bl[b].0.parse::<f64>()) {
                    (Ok(x), Ok(z)) => x.total_cmp(&z),
                    _ => bl[a].0.cmp(&bl[b].0),
                });
                let mut f = vec![0; n];
                for (pos, &bi) in ord.iter().enumerate() {
                    for &r in &bl[bi].1 {
                        f[r] = pos * kk / nb;
                    }
                }
                return vec![f];
            }
            (0..reps)
                .map(|rep| {
                    let s = seed ^ mix(0xB1E4D, rep as u64);
                    let mut ord: Vec<usize> = (0..nb).collect();
                    ord.sort_by_key(|&b| mix(s, b as u64));
                    let mut f = vec![0; n];
                    for (pos, &bi) in ord.iter().enumerate() {
                        for &r in &bl[bi].1 {
                            f[r] = pos % kk;
                        }
                    }
                    f
                })
                .collect()
        }
        None => {
            if n < 2 {
                return vec![];
            }
            let kk = k.clamp(2, n);
            (0..reps)
                .map(|rep| {
                    let s = seed ^ mix(0xB1E4D, rep as u64);
                    let mut ord: Vec<usize> = (0..n).collect();
                    ord.sort_by(|&a, &b| y[a].total_cmp(&y[b]).then(mix(s, a as u64).cmp(&mix(s, b as u64))));
                    // Deal round-robin from a random offset per stratum run, so fold 0 isn't
                    // always the one that gets the extra rows.
                    let off = (mix(s, u64::MAX) % kk as u64) as usize;
                    let mut f = vec![0; n];
                    for (pos, &r) in ord.iter().enumerate() {
                        f[r] = (pos + off) % kk;
                    }
                    f
                })
                .collect()
        }
    }
}

/// A harness blend's ledger idea starts with this (blend-only: reruns and reseeds don't).
pub const BLEND_IDEA: &str = "harness blend";

/// Is this ledger idea a harness blend? Blends never become members of later blends (they are
/// banked through `finish_external`); reseeds and reruns stay members. Pure.
pub fn is_harness_blend(idea: &str) -> bool {
    idea.starts_with(BLEND_IDEA)
}

/// Experiments that are harness blends, from the ledger.
pub fn harness_blends(ws: &Ws) -> HashSet<String> {
    let rows: Vec<LedgerRow> = store::read_jsonl(&ws.ledger()).unwrap_or_default();
    rows.into_iter().filter(|r| is_harness_blend(&r.idea)).map(|r| r.exp).collect()
}

fn extra_path(ws: &Ws) -> PathBuf {
    ws.root.join("comparisons_extra.jsonl")
}

/// Record a selection step on the holdout that is not a ledger row (the stacker-vs-blend
/// choice, critique 7): it counts toward `step::epoch_comparisons`.
pub fn record_extra_comparison(ws: &Ws, why: &str) -> Result<()> {
    store::append_jsonl(&extra_path(ws), &json!({"ts": now(), "why": why}))
}

/// Extra comparisons recorded since `since` (all when None).
pub fn extra_comparisons(ws: &Ws, since: Option<DateTime<Utc>>) -> usize {
    let rows: Vec<serde_json::Value> = store::read_jsonl(&extra_path(ws)).unwrap_or_default();
    rows.iter()
        .filter(|r| match (since, r["ts"].as_str().and_then(|t| t.parse::<DateTime<Utc>>().ok())) {
            (Some(s), Some(t)) => t >= s,
            (Some(_), None) => false,
            (None, _) => true,
        })
        .count()
}

/// Named numeric columns aligned to `ids`, row-major (n × cols). Ids the file holds but `ids`
/// doesn't (vault rows) are skipped; a missing id is an error.
fn read_matrix(path: &Path, id_col: &str, cols: &[String], ids: &[String]) -> Result<Vec<f64>> {
    let (h, rows) = read_csv(path)?;
    let ic = col(&h, id_col)?;
    let cc: Vec<usize> = cols.iter().map(|c| col(&h, c)).collect::<Result<_>>()?;
    let mut m: HashMap<String, &Vec<String>> = HashMap::new();
    for r in &rows {
        m.insert(id_key(r.get(ic).context("short row")?), r);
    }
    let mut out = Vec::with_capacity(ids.len() * cols.len());
    for i in ids {
        let r = m.get(i).with_context(|| format!("{}: missing id {i}", path.display()))?;
        for &c in &cc {
            out.push(num(r.get(c).context("short row")?)?);
        }
    }
    Ok(out)
}

/// The non-id columns of a CSV, in file order.
fn value_cols(path: &Path, id_col: &str) -> Result<Vec<String>> {
    let (h, _) = read_csv(path)?;
    Ok(h.into_iter().filter(|c| c != id_col).collect())
}

fn ids_of(path: &Path, id_col: &str) -> Result<(Vec<String>, Vec<String>)> {
    let (h, rows) = read_csv(path)?;
    let ic = col(&h, id_col)?;
    Ok((rows.iter().map(|r| id_key(&r[ic])).collect(), rows.iter().map(|r| r[ic].clone()).collect()))
}

/// Binary classes as the kit orders them (`sorted(np.unique(y))`): numeric when every label is
/// a number (booleans as 0/1), else by string; the larger is positive. Returns the canonical
/// forms and one raw spelling of each. Pure.
pub fn sorted_classes(labels: &[String]) -> (Vec<String>, Vec<String>) {
    let mut seen: Vec<(String, String)> = vec![];
    for l in labels {
        let k = crate::rescore::norm_bool(l);
        if !seen.iter().any(|(c, _)| *c == k) {
            seen.push((k, l.clone()));
        }
    }
    let numeric = seen.iter().all(|(c, _)| c.parse::<f64>().is_ok());
    seen.sort_by(|a, b| if numeric { a.0.parse::<f64>().unwrap().total_cmp(&b.0.parse::<f64>().unwrap()) } else { a.0.cmp(&b.0) });
    seen.into_iter().unzip()
}

/// The spelling a submission uses for a class (e.g. "True" for "1"), else the class itself.
fn spelling_in(values: &[String], class: &str) -> String {
    let k = crate::rescore::norm_bool(class);
    values
        .iter()
        .find(|v| {
            let n = crate::rescore::norm_bool(v);
            n == k || matches!((n.parse::<f64>(), k.parse::<f64>()), (Ok(a), Ok(b)) if (a - b).abs() < 1e-9)
        })
        .cloned()
        .unwrap_or_else(|| class.to_string())
}

/// The CSV text of an id column and n×d values (labels for label kinds).
fn csv_text(header: &[String], ids: &[String], vals: &[f64], d: usize, labels: Option<&[String]>) -> String {
    let mut s = header.join(",") + "\n";
    for (i, id) in ids.iter().enumerate() {
        s.push_str(id);
        for k in 0..d {
            let v = vals[i * d + k];
            match labels {
                Some(l) => {
                    s.push(',');
                    s.push_str(l.get(v as usize).map(|x| x.as_str()).unwrap_or(""));
                }
                None => s.push_str(&format!(",{v}")),
            }
        }
        s.push('\n');
    }
    s
}

/// What the ensemble step produced.
#[derive(Clone, Debug)]
pub enum BlendOutcome {
    Skipped(String),
    Rejected(String),
    Scored(crate::step::Committed),
}

/// Ensemble phase (wave-2 E1, every metric): blend the banked candidates in the metric's space
/// (`blend::blend_kind`), judged out of fold (`blend::oof_blend`: block-aware 5-fold, repeated for
/// small holdouts; weights, and for accuracy/F1 the threshold, fitted on the other folds). The
/// stacker is tried outside code competitions and must beat the blend out of fold; that choice
/// is recorded as an extra holdout comparison. The chosen output must beat the best single
/// member (thresholded out of fold too) by paired bootstrap; for accuracy/F1 a failed blend
/// falls back to the best member with its out-of-fold threshold (a one-member output). Then it
/// is scored through the normal acceptance path as a harness experiment, on the out-of-fold
/// predictions only. Test weights and the test threshold are refitted on the full holdout
/// after that check. Members exclude earlier harness blends (`is_harness_blend`), never reseeds.
pub fn blend(ws: &Ws, comp: &Comp) -> Result<BlendOutcome> {
    let Some(kind) = crate::blend::blend_kind(comp) else {
        return Ok(BlendOutcome::Skipped(format!("no blend for metric {} ({:?}, {} targets, {:?})", comp.metric, comp.task, comp.target_cols.len(), comp.scorer)));
    };
    let target = &comp.target_cols[0];
    // Public twins are banked with a flag but never blended (twins.rs). Blends stay within one
    // split epoch (docs/mechanics.md §3); in code competitions every member needs a saved model.
    let blends = harness_blends(ws);
    let cands: Vec<BankRec> = kept(ws)?
        .into_iter()
        .filter(|c| !crate::twins::is_twin(ws, &c.exp) && crate::cv::in_current_epoch(ws, &c.exp) && !blends.contains(&c.exp))
        .filter(|c| comp.code.is_none() || ws.jobs_dir().join(&c.exp).join("full").join("out").join("hk_model").join("manifest.json").exists())
        .filter(|c| !kind.needs_proba() || (c.holdout_proba.as_deref().map(|p| Path::new(p).exists()).unwrap_or(false) && c.test_proba.as_deref().map(|p| Path::new(p).exists()).unwrap_or(false)))
        .collect();
    let min_members = if kind == crate::blend::BlendKind::Threshold { 1 } else { 2 };
    if cands.len() < min_members {
        return Ok(BlendOutcome::Skipped(format!(
            "{} banked candidates with {}",
            cands.len(),
            if kind.needs_proba() { "predict_proba() output (hk_holdout_proba.csv)" } else { "predictions" }
        )));
    }
    let labels = ws.split_dir().join("holdout_labels.csv");
    let (lids, lraw) = ids_of(&labels, &comp.id_col)?;
    let holdout_file = |c: &BankRec| -> PathBuf { PathBuf::from(if kind.needs_proba() { c.holdout_proba.clone().unwrap_or_default() } else { c.holdout_preds.clone() }) };
    let test_file = |c: &BankRec| -> PathBuf { PathBuf::from(if kind.needs_proba() { c.test_proba.clone().unwrap_or_default() } else { c.test_preds.clone() }) };
    // Labels and the member columns, by kind.
    use crate::blend::BlendKind as K;
    let (lh, lrows) = read_csv(&labels)?;
    let (lic, ltc) = (col(&lh, &comp.id_col)?, col(&lh, target)?);
    let lab_by_id: HashMap<String, String> = lrows.iter().map(|r| (id_key(&r[lic]), r[ltc].clone())).collect();
    let ylab: Vec<String> = lids.iter().map(|i| lab_by_id.get(i).cloned().unwrap_or_default()).collect();
    // Classes (label kinds and multiclass): canonical, the raw holdout spelling, and member columns.
    let (d, y, cols, class_raw): (usize, Vec<f64>, Vec<String>, Vec<String>) = match kind {
        K::Linear => {
            let y = read_matrix(&labels, &comp.id_col, &comp.target_cols, &lids)?;
            (comp.target_cols.len(), y, comp.target_cols.clone(), vec![])
        }
        K::Logit | K::Rank | K::Threshold => {
            let (canon, raw) = sorted_classes(&ylab);
            if canon.len() != 2 {
                return Ok(BlendOutcome::Skipped(format!("binary blend needs 2 classes in the holdout labels, got {}", canon.len())));
            }
            let y = ylab.iter().map(|l| (crate::rescore::norm_bool(l) == canon[1]) as u8 as f64).collect();
            let cols = if kind == K::Threshold { value_cols(&holdout_file(&cands[0]), &comp.id_col)? } else { vec![target.clone()] };
            if cols.len() != 1 {
                return Ok(BlendOutcome::Skipped(format!("{}: binary probabilities need one column, found {}", cands[0].exp, cols.len())));
            }
            (1, y, cols, raw)
        }
        K::Prob | K::Argmax => {
            let cols = value_cols(&holdout_file(&cands[0]), &comp.id_col)?;
            let keys: Vec<String> = cols.iter().map(|c| id_key(c)).collect();
            let mut y = Vec::with_capacity(lids.len());
            for l in &ylab {
                let k = id_key(&crate::rescore::norm_bool(l));
                match keys.iter().position(|c| *c == k || *c == id_key(l)) {
                    Some(j) => y.push(j as f64),
                    None => return Ok(BlendOutcome::Skipped(format!("label '{l}' has no probability column in {}", cands[0].exp))),
                }
            }
            (cols.len(), y, cols.clone(), cols)
        }
    };
    let mut names = vec![];
    let mut used_cands = vec![];
    let mut hp = vec![];
    for c in &cands {
        match read_matrix(&holdout_file(c), &comp.id_col, &cols, &lids) {
            Ok(p) => {
                names.push(c.exp.clone());
                used_cands.push(c.clone());
                hp.push(p);
            }
            Err(e) => println!("  blend: skip {}: {e:#}", c.exp),
        }
    }
    if hp.len() < min_members {
        return Ok(BlendOutcome::Skipped(format!("fewer than {min_members} readable candidates")));
    }
    let cands = used_cands;
    // Out-of-fold check (B1): weights fitted on 4 folds score the 5th, folds made of whole
    // blocks (groups, or contiguous time units) when the split has them, stratified by label
    // otherwise; small holdouts repeat the folds. Only these out-of-fold predictions are
    // scored and go to the acceptance bootstrap: no row is judged by weights fitted on it.
    let scheme = crate::cv::spec_of(comp).scheme;
    let keyed = if scheme.structured() { crate::step::holdout_blocks(ws).map(|m| keyed_blocks(&lids, &m)) } else { None };
    let n = lids.len();
    let strat: Vec<f64> = (0..n).map(|i| y[i * if kind == K::Linear { d } else { 1 }]).collect();
    let reps = if n < BLEND_SMALL { BLEND_REPS } else { 1 };
    let folds = blend_folds(&strat, keyed.as_deref(), scheme.is_time(), BLEND_FOLDS, reps, comp.seed);
    if folds.is_empty() {
        return Ok(BlendOutcome::Skipped("too few holdout blocks or rows for out-of-fold blending".into()));
    }
    let boot: Option<Vec<Vec<usize>>> = keyed.as_ref().map(|k| k.iter().map(|(_, r)| r.clone()).collect());
    let inp = crate::blend::BlendInput {
        kind,
        metric: &comp.metric,
        dir: comp.direction,
        d,
        y: &y,
        preds: &hp,
        folds: &folds,
        boot: boot.as_deref(),
        b: crate::accept::BOOTSTRAP_B,
        seed: comp.seed,
        stack: comp.code.is_none(),
    };
    let ob = crate::blend::oof_blend(&inp)?;
    if ob.stack_tried {
        record_extra_comparison(ws, "stacker vs blend")?;
    }
    let fold_note = format!(
        "{BLEND_FOLDS}-fold out-of-fold{}{}",
        match (&keyed, scheme.is_time()) {
            (Some(k), true) => format!(", contiguous time blocks ({} blocks)", k.len()),
            (Some(k), false) => format!(", whole groups ({} blocks)", k.len()),
            (None, _) => ", stratified rows".to_string(),
        },
        if folds.len() > 1 { format!(", {} repetitions", folds.len()) } else { String::new() }
    );
    let blend_ok = hp.len() >= 2 && comp.direction.gain(ob.score, ob.single_score) > 0.0 && ob.check.accept;
    // Accuracy/F1: when blending adds nothing, the best member with its out-of-fold threshold
    // is still a candidate (a one-member output), if its out-of-fold score beats both its own
    // labels and the champion's point score; the acceptance path then decides.
    let champ_h = crate::context::load_state(ws)?.champion.map(|c| c.holdout);
    let single_ok = kind == K::Threshold
        && comp.direction.gain(ob.single_score, cands[ob.best_single].holdout) > 0.0
        && champ_h.map(|h| comp.direction.gain(ob.single_score, h) > 0.0).unwrap_or(true);
    let (method, only, hold_out, hold) = if blend_ok {
        (ob.method, None, ob.oof.clone(), ob.score)
    } else if single_ok {
        (crate::blend::Method::Blend, Some(ob.best_single), ob.single_oof.clone(), ob.single_score)
    } else {
        return Ok(BlendOutcome::Rejected(format!(
            "out-of-fold {} {:.6} vs best single {} {:.6} ({fold_note}): {}{}",
            if ob.method == crate::blend::Method::Stack { "stacker" } else { "blend" },
            ob.score,
            names[ob.best_single],
            ob.single_score,
            ob.check.detail,
            if ob.notes.is_empty() { String::new() } else { format!("; {}", ob.notes.join("; ")) }
        )));
    };
    // Accepted on out-of-fold evidence: only now are the test weights (and threshold) refitted
    // on the full holdout. They never score the holdout rows.
    let (fitted, thr) = crate::blend::fit_full(&inp, method, only)?;
    let used: Vec<(usize, f64)> = fitted.used();
    if used.is_empty() || (used.len() < 2 && kind != K::Threshold) {
        return Ok(BlendOutcome::Rejected("the full-holdout refit kept a single model".into()));
    }
    let intercept = match &fitted {
        crate::blend::Fitted::Stack { intercept, .. } => Some(*intercept),
        _ => None,
    };
    let recipe = used.iter().map(|(j, x)| if intercept.is_some() { format!("{}×{x:.4}", names[*j]) } else { format!("{}×{x}", names[*j]) }).collect::<Vec<_>>().join(" + ");
    let how = match (method, only) {
        (_, Some(_)) => "one member, out-of-fold threshold".to_string(),
        (crate::blend::Method::Stack, _) => format!("stacker, {}", if kind == K::Linear { "non-negative ridge" } else { "non-negative L2 logistic" }),
        _ => kind.describe().to_string(),
    };
    let thr_note = if kind == K::Threshold { format!(" @ threshold {thr:.4}") } else { String::new() };
    let icpt_note = intercept.map(|b| format!(" + intercept {b:.4}")).unwrap_or_default();
    let idea = format!("{BLEND_IDEA} ({how}): {recipe}{icpt_note}{thr_note}");
    // The same recipe again (the same members since the last attempt): nothing new to compare.
    let rows: Vec<LedgerRow> = store::read_jsonl(&ws.ledger()).unwrap_or_default();
    if let Some(r) = rows.iter().find(|r| r.idea == idea) {
        return Ok(BlendOutcome::Skipped(format!("same recipe as {} ({idea})", r.exp)));
    }
    // Members that matter, in the fitted order.
    let fit_members: Vec<&BankRec> = cands.iter().collect();
    // Test: the first used member's submission gives the ids, their order and the header.
    let first = fit_members[used[0].0];
    let (sh, srows) = read_csv(Path::new(&first.test_preds))?;
    if sh.len() < 2 {
        bail!("{}: submission has no prediction column", first.exp);
    }
    let sid = sh[0].clone();
    let traw: Vec<String> = srows.iter().map(|r| r.first().cloned().unwrap_or_default()).collect();
    let tids: Vec<String> = traw.iter().map(|i| id_key(i)).collect();
    let (test_id_col, test_cols): (String, Vec<String>) = if kind.needs_proba() { (comp.id_col.clone(), cols.clone()) } else { (sid.clone(), sh[1..].to_vec()) };
    if !kind.needs_proba() && test_cols.len() != d {
        return Ok(BlendOutcome::Skipped(format!("{}: submission has {} prediction columns, the holdout {d}", first.exp, test_cols.len())));
    }
    // Members the fit gave no weight are never read (zeros, ignored by the fit).
    let is_used = |j: usize| used.iter().any(|(u, _)| *u == j);
    let mut tp = vec![];
    for (j, c) in fit_members.iter().enumerate() {
        tp.push(if is_used(j) { read_matrix(&test_file(c), &test_id_col, &test_cols, &tids).with_context(|| format!("{}: test predictions", c.exp))? } else { vec![0.0; tids.len() * test_cols.len()] });
    }
    let test_out = crate::blend::predict(kind, d, &fitted, &tp, thr);
    // Holdout: the out-of-fold output. Sealed vault rows (vault.rs) get the refitted weights,
    // which never saw them, so the final-pick check can score the blend there; every open
    // scorer skips them.
    let od = kind.out_d(d);
    let (hold_header, hold_labels): (Vec<String>, Option<Vec<String>>) = match kind {
        K::Prob => (std::iter::once(comp.id_col.clone()).chain(cols.iter().cloned()).collect(), None),
        K::Linear => (std::iter::once(comp.id_col.clone()).chain(comp.target_cols.iter().cloned()).collect(), None),
        K::Threshold | K::Argmax => (vec![comp.id_col.clone(), target.clone()], Some(class_raw.clone())),
        _ => (vec![comp.id_col.clone(), target.clone()], None),
    };
    let mut hs = csv_text(&hold_header, &lraw, &hold_out, od, hold_labels.as_deref());
    if let Ok((vids, vraw)) = ids_of(&crate::vault::labels_path(ws), &comp.id_col) {
        let vp: Result<Vec<Vec<f64>>> = fit_members.iter().enumerate().map(|(j, c)| if is_used(j) { read_matrix(&holdout_file(c), &comp.id_col, &cols, &vids) } else { Ok(vec![0.0; vids.len() * d]) }).collect();
        match vp {
            Ok(vp) if !vids.is_empty() => {
                let vo = crate::blend::predict(kind, d, &fitted, &vp, thr);
                let body = csv_text(&hold_header, &vraw, &vo, od, hold_labels.as_deref());
                hs.push_str(body.split_once('\n').map(|x| x.1).unwrap_or(""));
            }
            Ok(_) => {}
            Err(err) => println!("  blend: no vault rows ({err:#})"),
        }
    }
    let exp = crate::step::next_exp_id(ws)?;
    let out = out_dir(ws, &exp);
    crate::paths::ensure_dir(&out)?;
    std::fs::write(out.join("hk_holdout_preds.csv"), hs)?;
    // The submission in the sample's format: the first used member's header; class labels in
    // the spelling its submission uses.
    let sub_labels: Option<Vec<String>> = if kind.labels_out() {
        let seen: Vec<String> = srows.iter().filter_map(|r| r.get(1).cloned()).collect();
        Some(class_raw.iter().map(|c| spelling_in(&seen, c)).collect())
    } else {
        None
    };
    let sub_header: Vec<String> = if kind.labels_out() { vec![sid.clone(), sh[1].clone()] } else { sh.clone() };
    std::fs::write(out.join("submission.csv"), csv_text(&sub_header, &traw, &test_out, od, sub_labels.as_deref()))?;
    let meta = ExpMeta {
        exp: exp.clone(),
        idea,
        started: Some(now()),
        notes: format!(
            "{}; {fold_note}; holdout {hold:.6} (best single {} {:.6}); {}{}; test weights{} refitted on the full holdout",
            if only.is_some() { "blend rejected, best member thresholded out of fold" } else if method == crate::blend::Method::Stack { "stacker beat the blend out of fold" } else { "greedy hill-climb" },
            names[ob.best_single],
            ob.single_score,
            ob.check.detail,
            if ob.notes.is_empty() { String::new() } else { format!("; {}", ob.notes.join("; ")) },
            if kind == K::Threshold { " and threshold" } else { "" }
        ),
        ..Default::default()
    };
    store::save_json(&ws.jobs_dir().join(&exp).join("meta.json"), &meta)?;
    // Code competitions: the blend is a spec (members + holdout-fitted weights, the rule, and
    // for label kinds the threshold and classes); the package runs every member (their
    // `predict_proba` for label kinds), and its rehearsal sums their runtimes.
    if comp.code.is_some() {
        let members: Vec<crate::package::Member> = used.iter().map(|(j, w)| crate::package::Member { exp: names[*j].clone(), weight: *w }).collect();
        crate::package::write_blend_spec_with(ws, &exp, &members, kind.rule(), (kind == K::Threshold).then_some(thr), if kind.labels_out() { &class_raw } else { &[] })?;
    }
    ops::event(
        ws,
        "blend",
        json!({"exp": exp, "kind": kind.rule(), "method": format!("{method:?}"), "one_member": only.is_some(), "weights": used.iter().map(|(j, w)| (names[*j].clone(), *w)).collect::<Vec<_>>(), "threshold": (kind == K::Threshold).then_some(thr), "holdout": hold}),
    )?;
    let c = crate::step::finish_external(ws, comp, &meta, hold)?;
    Ok(BlendOutcome::Scored(c))
}

// ---------- final picks ----------

/// A candidate's holdout predictions for the final-pick diversity choice (B8).
#[derive(Clone, Debug)]
pub enum PickPreds {
    /// Scores or probabilities (several columns flattened row by row).
    Numeric(Vec<f64>),
    /// Class labels (strings, booleans, or integer class ids under a label metric).
    Labels(Vec<String>),
    /// Not comparable: why.
    Unreadable(String),
}

/// Similarity of two candidates' holdout predictions: Pearson for numeric predictions, 1 minus
/// the disagreement rate for labels. None when they can't be compared (unreadable, different
/// kinds or lengths, constant numeric predictions): never a silent 1.0. Pure.
pub fn similarity(a: &PickPreds, b: &PickPreds) -> Option<f64> {
    match (a, b) {
        (PickPreds::Numeric(x), PickPreds::Numeric(z)) if x.len() == z.len() && x.len() >= 2 => {
            let var = |v: &[f64]| {
                let m = v.iter().sum::<f64>() / v.len() as f64;
                v.iter().map(|t| (t - m).powi(2)).sum::<f64>()
            };
            (var(x) > 0.0 && var(z) > 0.0).then(|| pearson(x, z))
        }
        (PickPreds::Labels(x), PickPreds::Labels(z)) if x.len() == z.len() && !x.is_empty() => {
            let agree = x.iter().zip(z).filter(|(p, q)| p == q).count();
            Some(agree as f64 / x.len() as f64)
        }
        _ => None,
    }
}

/// Choose 2 finals by holdout evidence only: the best holdout, and among the strong candidates
/// (within `tol_rel` relative of the best) the one least similar to it (`similarity`). Strong
/// candidates whose similarity can't be measured rank after every measured one; if none can be
/// measured, the strongest is taken. Pure.
pub fn pick_finals(cands: &[(String, f64, PickPreds)], dir: Direction, tol_rel: f64) -> Option<(String, Option<String>)> {
    pick_finals_from(cands, dir, tol_rel, None)
}

/// `pick_finals` with pick #1 fixed to the champion when it is a candidate. A banked run the
/// acceptance rule rejected (its gain was within noise) may sit a hair above the champion on
/// point score; ranking by point score alone would make it pick #1 and bypass the bar. It can
/// still be pick #2, by diversity. Pure.
pub fn pick_finals_from(cands: &[(String, f64, PickPreds)], dir: Direction, tol_rel: f64, champion: Option<&str>) -> Option<(String, Option<String>)> {
    let next_best = |skip: &str| {
        cands.iter().filter(|c| c.0 != skip && !c.1.is_nan()).fold(None::<&(String, f64, PickPreds)>, |acc, c| match acc {
            Some(a) if !dir.better(c.1, a.1) => Some(a),
            _ => Some(c),
        })
    };
    let best = match champion.and_then(|ch| cands.iter().find(|c| c.0 == ch && !c.1.is_nan())) {
        Some(c) => c,
        None => next_best("\u{0}")?,
    };
    let tol = tol_rel * best.1.abs().max(1e-12);
    let strong: Vec<(&(String, f64, PickPreds), Option<f64>)> = cands
        .iter()
        .filter(|c| c.0 != best.0 && !c.1.is_nan() && dir.gain(c.1, best.1) >= -tol)
        .map(|c| (c, similarity(&c.2, &best.2)))
        .collect();
    let measured = strong.iter().filter_map(|(c, s)| s.map(|s| (*c, s))).min_by(|a, b| a.1.total_cmp(&b.1)).map(|(c, _)| c);
    // Nothing within tolerance, or nothing measurable: the next best by holdout.
    let second = measured.or_else(|| next_best(&best.0));
    Some((best.0.clone(), second.map(|s| s.0.clone())))
}

/// Read a candidate's holdout predictions for `similarity`, aligned to `ids`. Label metrics
/// and non-numeric cells give labels; a missing target column (per-class probability columns)
/// reads every non-id column as numbers.
fn pick_preds(path: &Path, comp: &Comp, ids: &[String]) -> PickPreds {
    let read = || -> Result<PickPreds> {
        let (h, rows) = read_csv(path)?;
        let ic = col(&h, &comp.id_col)?;
        let tcols: Vec<usize> = match comp.target_cols.first().and_then(|t| h.iter().position(|c| c == t)) {
            Some(t) => vec![t],
            None => (0..h.len()).filter(|&j| j != ic).collect(),
        };
        if tcols.is_empty() {
            bail!("no prediction columns");
        }
        let mut m: HashMap<String, &Vec<String>> = HashMap::new();
        for r in &rows {
            m.insert(id_key(r.get(ic).context("short row")?), r);
        }
        let mut cells: Vec<String> = vec![];
        for id in ids {
            let r = m.get(id).with_context(|| format!("missing id {id}"))?;
            for &j in &tcols {
                cells.push(crate::rescore::norm_bool(r.get(j).context("short row")?));
            }
        }
        let label_metric = matches!(comp.metric.as_str(), "accuracy" | "f1");
        let nums: Option<Vec<f64>> = cells.iter().map(|c| c.parse::<f64>().ok()).collect();
        Ok(match nums {
            Some(v) if !label_metric => PickPreds::Numeric(v),
            _ => PickPreds::Labels(cells),
        })
    };
    read().unwrap_or_else(|e| PickPreds::Unreadable(format!("{e:#}")))
}

/// One field of a CSV line and the rest of the line: a quoted field is unquoted (`""` → `"`).
/// Pure.
fn csv_field(line: &str) -> Option<(String, &str)> {
    if let Some(rest) = line.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = rest.char_indices().peekable();
        while let Some((i, c)) = chars.next() {
            if c == '"' {
                if matches!(chars.peek(), Some((_, '"'))) {
                    out.push('"');
                    chars.next();
                } else {
                    let after = &rest[i + 1..];
                    return Some((out, after.strip_prefix(',').unwrap_or(after)));
                }
            } else {
                out.push(c);
            }
        }
        None
    } else {
        Some(match line.split_once(',') {
            Some((a, b)) => (a.to_string(), b),
            None => (line.to_string(), ""),
        })
    }
}

/// Adapter predictions in the default `save_preds` format (`uid,pred` with the prediction as a
/// JSON cell, quoted when it holds commas): uid → the prediction's text.
fn read_adapter_preds(path: &Path) -> Result<HashMap<String, String>> {
    let s = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    let mut lines = s.lines();
    let head = lines.next().context("empty predictions")?;
    if !head.starts_with("uid") {
        bail!("not the default uid,pred format (header {})", store::tail(head, 60));
    }
    let mut m = HashMap::new();
    for l in lines.filter(|l| !l.trim().is_empty()) {
        let (uid, rest) = csv_field(l).context("bad uid field")?;
        let (pred, _) = csv_field(rest).context("bad pred field")?;
        m.insert(uid, pred);
    }
    Ok(m)
}

/// Adapter competitions have no `holdout_labels.csv`: final picks compare candidates on the
/// open holdout units (`split.json` minus the sealed vault). Decomposable metrics compare
/// per-unit scores (`hk_unit_scores.json`: where two candidates are right and wrong) when every
/// candidate has them; otherwise the predictions themselves (numbers by Pearson, anything else
/// by disagreement). Never the holdout order alone.
fn adapter_finals(ws: &Ws, comp: &Comp) -> Result<Option<(String, Option<String>)>> {
    let split = crate::step::load_split(ws)?;
    let vault: HashSet<String> = store::load_json::<serde_json::Value>(&crate::vault::uids_path(ws))
        .ok()
        .and_then(|v| serde_json::from_value::<Vec<String>>(v["uids"].clone()).ok())
        .unwrap_or_default()
        .into_iter()
        .collect();
    let uids: Vec<String> = split.holdout_ids.iter().filter(|u| !vault.contains(*u)).cloned().collect();
    let cands: Vec<BankRec> = kept(ws)?.into_iter().filter(|c| !crate::twins::is_twin(ws, &c.exp) && crate::cv::in_current_epoch(ws, &c.exp) && !crate::leakscan::blocks_final(ws, &c.exp)).collect();
    let units = |e: &str| store::load_json::<BTreeMap<String, f64>>(&out_dir(ws, e).join("hk_unit_scores.json")).ok();
    let by_units = !cands.is_empty() && cands.iter().all(|c| units(&c.exp).is_some());
    let mut out = vec![];
    for c in cands {
        let preds = if by_units {
            let u = units(&c.exp).unwrap_or_default();
            match uids.iter().map(|k| u.get(k).copied()).collect::<Option<Vec<f64>>>() {
                Some(v) => PickPreds::Numeric(v),
                None => PickPreds::Unreadable("unit scores miss some open units".into()),
            }
        } else {
            match read_adapter_preds(Path::new(&c.holdout_preds)) {
                Ok(m) => match uids.iter().map(|k| m.get(k).cloned()).collect::<Option<Vec<String>>>() {
                    Some(cells) => match cells.iter().map(|x| x.parse::<f64>().ok()).collect::<Option<Vec<f64>>>() {
                        Some(v) => PickPreds::Numeric(v),
                        None => PickPreds::Labels(cells),
                    },
                    None => PickPreds::Unreadable("predictions miss some open units".into()),
                },
                Err(e) => PickPreds::Unreadable(format!("{e:#}")),
            }
        };
        if let PickPreds::Unreadable(why) = &preds {
            println!("  final picks: {} predictions not comparable ({why}); it ranks after measured candidates for diversity", c.exp);
        }
        out.push((c.exp, c.holdout, preds));
    }
    let champ = crate::context::load_state(ws).ok().and_then(|st| st.champion).map(|c| c.exp);
    Ok(pick_finals_from(&out, comp.direction, 0.01, champ.as_deref()))
}

/// Default final picks from the bank (holdout preds aligned to the labels).
pub fn default_finals(ws: &Ws, comp: &Comp) -> Result<Option<(String, Option<String>)>> {
    if comp.scorer == ScorerType::Adapter {
        return adapter_finals(ws, comp);
    }
    let labels = ws.split_dir().join("holdout_labels.csv");
    let mut cands = vec![];
    let ids = ids_of(&labels, &comp.id_col).map(|x| x.0);
    for c in kept(ws)? {
        if !Path::new(&c.test_preds).exists() || crate::twins::is_twin(ws, &c.exp) || !crate::cv::in_current_epoch(ws, &c.exp) || crate::leakscan::blocks_final(ws, &c.exp) {
            continue;
        }
        let preds = match &ids {
            Ok(ids) => pick_preds(Path::new(&c.holdout_preds), comp, ids),
            Err(e) => PickPreds::Unreadable(format!("holdout labels: {e:#}")),
        };
        if let PickPreds::Unreadable(why) = &preds {
            println!("  final picks: {} predictions not comparable ({why}); it ranks after measured candidates for diversity", c.exp);
        }
        cands.push((c.exp, c.holdout, preds));
    }
    let champ = crate::context::load_state(ws).ok().and_then(|st| st.champion).map(|c| c.exp);
    Ok(pick_finals_from(&cands, comp.direction, 0.01, champ.as_deref()))
}

// ---------- prediction-space novelty (wave2-C N1) ----------

/// How differently a candidate errs from the champion on the open holdout rows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Novelty {
    /// Pearson correlation of the residuals (pred - y; one-hot residuals for labels and class
    /// probabilities). None when either residual vector is constant (a perfect model).
    pub resid_corr: Option<f64>,
    /// Share of rows whose predicted label differs (labels, class argmax, or 0/1 at 0.5).
    pub disagree: Option<f64>,
    /// Rows compared.
    pub n: usize,
}

/// One target's predictions: a single column, or per-class probability columns.
#[derive(Clone, Debug, PartialEq)]
pub enum PredCol {
    Single(Vec<String>),
    Classes(Vec<(String, Vec<String>)>),
}

fn label_eq(a: &str, b: &str) -> bool {
    let (a, b) = (crate::rescore::norm_bool(a), crate::rescore::norm_bool(b));
    match (a.parse::<f64>(), b.parse::<f64>()) {
        (Ok(x), Ok(y)) => (x - y).abs() < 1e-9,
        _ => a.eq_ignore_ascii_case(&b),
    }
}

fn nums_of(v: &[String]) -> Option<Vec<f64>> {
    v.iter().map(|s| crate::rescore::norm_bool(s).parse::<f64>().ok().filter(|x| x.is_finite())).collect()
}

/// The classes seen in `y` and the label predictions, normalised so "True"/"1" and "Yes"/"yes"
/// are one class. Sorted.
fn classes_of(cols: &[&[String]]) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for c in cols {
        for v in c.iter() {
            if !out.iter().any(|o| label_eq(o, v)) {
                out.push(crate::rescore::norm_bool(v).to_lowercase());
            }
        }
    }
    out.sort();
    out
}

/// Residuals of one target's predictions against `y`, flattened row by row: pred - y for
/// numbers, one-hot(pred) - one-hot(y) over `classes` for labels (string labels, or numeric
/// class ids when `label` is set: accuracy, f1), p_c - 1[y = c] for class probabilities. Pure.
fn residuals(y: &[String], p: &PredCol, label: bool, classes: &[String]) -> Option<Vec<f64>> {
    match p {
        PredCol::Single(v) => {
            if v.len() != y.len() {
                return None;
            }
            if !label {
                if let (Some(yy), Some(pp)) = (nums_of(y), nums_of(v)) {
                    return Some(pp.iter().zip(&yy).map(|(a, b)| a - b).collect());
                }
            }
            let mut out = Vec::with_capacity(y.len() * classes.len());
            for (pv, yv) in v.iter().zip(y) {
                for c in classes {
                    out.push(f64::from(label_eq(pv, c) as u8) - f64::from(label_eq(yv, c) as u8));
                }
            }
            Some(out)
        }
        PredCol::Classes(cols) => {
            let mut num: Vec<(String, Vec<f64>)> = vec![];
            for (c, v) in cols {
                let v = nums_of(v)?;
                if v.len() != y.len() {
                    return None;
                }
                num.push((c.clone(), v));
            }
            let mut out = Vec::with_capacity(y.len() * num.len());
            for (i, yv) in y.iter().enumerate() {
                for (c, v) in &num {
                    out.push(v[i] - f64::from(label_eq(yv, c) as u8));
                }
            }
            Some(out)
        }
    }
}

/// The predicted label of each row when the predictions are labels: the label itself, the
/// class argmax, or a probability at 0.5 when y is 0/1. None for regression. Pure.
fn hard_labels(y: &[String], p: &PredCol, label: bool) -> Option<Vec<String>> {
    match p {
        PredCol::Single(v) => {
            let binary = nums_of(y).map(|yy| yy.iter().all(|x| *x == 0.0 || *x == 1.0)).unwrap_or(false);
            match nums_of(v) {
                Some(pp) if !label => (binary && pp.iter().all(|x| (0.0..=1.0).contains(x))).then(|| pp.iter().map(|x| if *x >= 0.5 { "1".to_string() } else { "0".to_string() }).collect()),
                _ => Some(v.iter().map(|s| crate::rescore::norm_bool(s).to_lowercase()).collect()),
            }
        }
        PredCol::Classes(cols) => {
            let num: Vec<Vec<f64>> = cols.iter().map(|(_, v)| nums_of(v)).collect::<Option<_>>()?;
            let n = num.first().map(|v| v.len()).unwrap_or(0);
            Some(
                (0..n)
                    .map(|i| {
                        let j = (0..num.len()).max_by(|a, b| num[*a][i].total_cmp(&num[*b][i])).unwrap_or(0);
                        cols[j].0.clone()
                    })
                    .collect(),
            )
        }
    }
}

fn varies(v: &[f64]) -> bool {
    v.len() >= 2 && v.iter().any(|x| (x - v[0]).abs() > 1e-12)
}

/// Novelty of candidate `a` against champion `b` over per-target labels `ys`. Pure.
pub fn novelty_of(ys: &[Vec<String>], a: &[PredCol], b: &[PredCol], label_metric: bool) -> Novelty {
    let (mut ra, mut rb) = (vec![], vec![]);
    let mut dis = vec![];
    let n = ys.first().map(|y| y.len()).unwrap_or(0);
    for ((y, pa), pb) in ys.iter().zip(a).zip(b) {
        let mut all: Vec<&[String]> = vec![y.as_slice()];
        for p in [pa, pb] {
            if let PredCol::Single(v) = p {
                all.push(v.as_slice());
            }
        }
        let classes = classes_of(&all);
        match (residuals(y, pa, label_metric, &classes), residuals(y, pb, label_metric, &classes)) {
            (Some(x), Some(z)) if x.len() == z.len() => {
                ra.extend(x);
                rb.extend(z);
            }
            _ => return Novelty { resid_corr: None, disagree: None, n },
        }
        if let (Some(la), Some(lb)) = (hard_labels(y, pa, label_metric), hard_labels(y, pb, label_metric)) {
            if la.len() == lb.len() && !la.is_empty() {
                dis.push(la.iter().zip(&lb).filter(|(p, q)| !label_eq(p, q)).count() as f64 / la.len() as f64);
            }
        }
    }
    Novelty {
        resid_corr: (varies(&ra) && varies(&rb)).then(|| pearson(&ra, &rb)),
        disagree: (!dis.is_empty()).then(|| dis.iter().sum::<f64>() / dis.len() as f64),
        n,
    }
}

/// One target's predictions aligned to `ids`: its column, or (single target, column absent)
/// every non-id column as a class probability.
fn pred_col(h: &[String], rows: &HashMap<String, Vec<String>>, id_col: &str, target: &str, single_target: bool, ids: &[String]) -> Result<PredCol> {
    let cell = |id: &String, j: usize| -> Result<String> { rows.get(id).with_context(|| format!("missing id {id}"))?.get(j).cloned().context("short row") };
    if let Some(j) = h.iter().position(|c| c == target) {
        return Ok(PredCol::Single(ids.iter().map(|i| cell(i, j)).collect::<Result<_>>()?));
    }
    if !single_target {
        bail!("no column {target}");
    }
    let mut cols = vec![];
    for (j, c) in h.iter().enumerate().filter(|(_, c)| c.as_str() != id_col) {
        cols.push((c.clone(), ids.iter().map(|i| cell(i, j)).collect::<Result<Vec<_>>>()?));
    }
    if cols.is_empty() {
        bail!("no prediction columns");
    }
    Ok(PredCol::Classes(cols))
}

/// Novelty of a candidate's holdout predictions against the champion's, over the labelled rows
/// both cover (the open holdout). String labels are one-hot encoded.
pub fn novelty(comp: &Comp, cand: &Path, champ: &Path, labels: &Path) -> Result<Novelty> {
    let read = |p: &Path| -> Result<(Vec<String>, HashMap<String, Vec<String>>)> {
        let (h, rows) = read_csv(p)?;
        let ic = col(&h, &comp.id_col)?;
        let m = rows.into_iter().filter(|r| r.len() > ic).map(|r| (id_key(&r[ic]), r)).collect();
        Ok((h, m))
    };
    let (lh, lr) = read(labels)?;
    let (ah, ar) = read(cand)?;
    let (bh, br) = read(champ)?;
    let mut ids: Vec<String> = lr.keys().filter(|k| ar.contains_key(*k) && br.contains_key(*k)).cloned().collect();
    ids.sort();
    if ids.len() < 2 {
        bail!("fewer than 2 shared holdout ids");
    }
    let single = comp.target_cols.len() == 1;
    let (mut ys, mut pa, mut pb) = (vec![], vec![], vec![]);
    for t in &comp.target_cols {
        let tc = col(&lh, t)?;
        ys.push(ids.iter().map(|i| lr[i].get(tc).cloned().unwrap_or_default()).collect::<Vec<String>>());
        pa.push(pred_col(&ah, &ar, &comp.id_col, t, single, &ids)?);
        pb.push(pred_col(&bh, &br, &comp.id_col, t, single, &ids)?);
    }
    Ok(novelty_of(&ys, &pa, &pb, matches!(comp.metric.as_str(), "accuracy" | "f1")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lcg(seed: &mut u64) -> f64 {
        *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((*seed >> 11) as f64) / ((1u64 << 53) as f64)
    }

    #[test]
    fn hill_climb_blend_beats_best_single() {
        let mut s = 7u64;
        let n = 400;
        let y: Vec<f64> = (0..n).map(|_| lcg(&mut s) * 10.0).collect();
        // Three models with independent noise of different sizes.
        let noisy = |amp: f64, s: &mut u64| y.iter().map(|v| v + (lcg(s) - 0.5) * amp).collect::<Vec<f64>>();
        let preds = vec![noisy(4.0, &mut s), noisy(5.0, &mut s), noisy(6.0, &mut s)];
        let best_single = preds.iter().map(|p| score("rmse", &y, p).unwrap()).fold(f64::INFINITY, f64::min);
        let (w, blend) = hill_climb("rmse", Direction::Min, &y, &preds, 50).unwrap();
        assert!(blend <= best_single, "{blend} > {best_single}");
        assert!(blend < best_single * 0.95, "independent errors should average out: {blend} vs {best_single}");
        assert!(w.iter().filter(|x| **x > 0.0).count() >= 2);
        // AUC with ranks, Max direction.
        let yb: Vec<f64> = (0..n).map(|i| (i % 2) as f64).collect();
        let pb: Vec<Vec<f64>> = (0..3).map(|_| yb.iter().map(|v| v * 0.3 + lcg(&mut s)).collect()).collect();
        let pb: Vec<Vec<f64>> = pb.iter().map(|p| ranks(p)).collect();
        let bs = pb.iter().map(|p| score("auc", &yb, p).unwrap()).fold(0.0, f64::max);
        let (_, ba) = hill_climb("auc", Direction::Max, &yb, &pb, 50).unwrap();
        assert!(ba >= bs);
    }

    #[test]
    fn final_pick_prefers_the_most_different_strong_candidate() {
        let mut s = 3u64;
        let base: Vec<f64> = (0..200).map(|_| lcg(&mut s)).collect();
        let near_copy: Vec<f64> = base.iter().map(|v| v + 0.01 * lcg(&mut s)).collect();
        let different: Vec<f64> = (0..200).map(|_| lcg(&mut s)).collect();
        let weak_and_different: Vec<f64> = (0..200).map(|_| lcg(&mut s)).collect();
        let n = PickPreds::Numeric;
        let cands = vec![
            ("best".to_string(), 0.900, n(base.clone())),
            ("copy".to_string(), 0.899, n(near_copy)),
            ("diff".to_string(), 0.896, n(different)),
            ("weak".to_string(), 0.800, n(weak_and_different)),
        ];
        let (a, b) = pick_finals(&cands, Direction::Max, 0.01).unwrap();
        assert_eq!(a, "best");
        assert_eq!(b.as_deref(), Some("diff"));
        // Min direction and nothing within tolerance: next best.
        let c2 = vec![("x".to_string(), 1.0, n(base.clone())), ("y".to_string(), 2.0, n(base.clone())), ("z".to_string(), 3.0, n(base))];
        assert_eq!(pick_finals(&c2, Direction::Min, 0.01).unwrap(), ("x".to_string(), Some("y".to_string())));
        assert!(pick_finals(&[], Direction::Max, 0.01).is_none());
        // A rejected run a hair above the champion on point score is not pick #1.
        let c3 = vec![("champ".to_string(), 0.4160, PickPreds::Numeric(vec![1.0, 0.0, 1.0])), ("noise".to_string(), 0.4165, PickPreds::Numeric(vec![1.0, 0.0, 0.0]))];
        assert_eq!(pick_finals_from(&c3, Direction::Max, 0.01, Some("champ")).unwrap(), ("champ".to_string(), Some("noise".to_string())));
        assert_eq!(pick_finals_from(&c3, Direction::Max, 0.01, Some("gone")).unwrap().0, "noise", "champion not banked: best holdout");
    }

    /// B8: label predictions (strings, booleans) are compared by disagreement rate, and an
    /// unreadable candidate is never treated as perfectly correlated or as the most different.
    #[test]
    fn final_pick_on_labels_uses_disagreement_and_never_defaults() {
        let lab = |v: &[&str]| PickPreds::Labels(v.iter().map(|s| s.to_string()).collect());
        let best = lab(&["True", "False", "True", "True", "False", "True"]);
        let cands = vec![
            ("best".to_string(), 0.80, best.clone()),
            ("same".to_string(), 0.80, best.clone()),
            ("two_off".to_string(), 0.799, lab(&["False", "False", "True", "False", "False", "True"])),
            ("broken".to_string(), 0.7995, PickPreds::Unreadable("missing id 3".into())),
        ];
        assert_eq!(similarity(&cands[0].2, &cands[2].2), Some(4.0 / 6.0));
        assert_eq!(similarity(&cands[0].2, &cands[3].2), None);
        assert_eq!(pick_finals(&cands, Direction::Max, 0.01).unwrap().1.as_deref(), Some("two_off"));
        // Only unmeasurable strong candidates: the strongest of them, not an arbitrary one.
        let only = vec![
            ("best".to_string(), 0.80, best.clone()),
            ("u1".to_string(), 0.799, PickPreds::Unreadable("x".into())),
            ("u2".to_string(), 0.7999, PickPreds::Unreadable("y".into())),
        ];
        assert_eq!(pick_finals(&only, Direction::Max, 0.01).unwrap().1.as_deref(), Some("u2"));
        // Constant numeric predictions have no correlation: not comparable, not 1.0.
        assert_eq!(similarity(&PickPreds::Numeric(vec![1.0; 5]), &PickPreds::Numeric(vec![1.0, 2.0, 3.0, 4.0, 5.0])), None);
        assert_eq!(similarity(&PickPreds::Numeric(vec![1.0, 2.0]), &lab(&["a", "b"])), None);
    }

    #[test]
    fn pick_preds_reads_labels_booleans_and_probability_columns() {
        let d = tempfile::tempdir().unwrap();
        let ids: Vec<String> = (0..4).map(|i| i.to_string()).collect();
        let comp = Comp { id_col: "id".into(), target_cols: vec!["y".into()], metric: "accuracy".into(), ..Default::default() };
        let p = d.path().join("a.csv");
        std::fs::write(&p, "id,y\n3,True\n0,False\n1,True\n2,False\n").unwrap();
        match pick_preds(&p, &comp, &ids) {
            PickPreds::Labels(v) => assert_eq!(v, vec!["0", "1", "0", "1"]),
            other => panic!("{other:?}"),
        }
        // Integer class ids under a label metric are labels, not numbers.
        std::fs::write(&p, "id,y\n0,2\n1,0\n2,1\n3,2\n").unwrap();
        assert!(matches!(pick_preds(&p, &comp, &ids), PickPreds::Labels(_)));
        // Multiclass probabilities: no target column, every class column flattened.
        let comp = Comp { metric: "logloss".into(), ..comp };
        std::fs::write(&p, "id,a,b\n0,0.1,0.9\n1,0.5,0.5\n2,0.2,0.8\n3,0.7,0.3\n").unwrap();
        match pick_preds(&p, &comp, &ids) {
            PickPreds::Numeric(v) => assert_eq!(v.len(), 8),
            other => panic!("{other:?}"),
        }
        std::fs::write(&p, "id,y\n0,0.1\n").unwrap();
        assert!(matches!(pick_preds(&p, &comp, &ids), PickPreds::Unreadable(_)));
    }

    #[test]
    fn blend_folds_keep_blocks_whole_and_time_contiguous() {
        let y: Vec<f64> = (0..100).map(|i| (i % 3) as f64).collect();
        // Time blocks given out of order by key: folds follow the key order, contiguous.
        let keyed: Vec<(String, Vec<usize>)> = (0..10).rev().map(|b| (format!("{}", b * 100), (b * 10..b * 10 + 10).collect())).collect();
        let f = blend_folds(&y, Some(&keyed), true, 5, 5, 1);
        assert_eq!(f.len(), 1, "time folds are not repeated");
        for b in 0..10 {
            assert!((b * 10..b * 10 + 10).all(|r| f[0][r] == b / 2), "block {b} -> fold {}", b / 2);
        }
        // Group blocks: whole, every fold used, reshuffled per repetition.
        let g = blend_folds(&y, Some(&keyed), false, 5, 3, 1);
        assert_eq!(g.len(), 3);
        for rep in &g {
            for (_, rows) in &keyed {
                assert!(rows.iter().all(|&r| rep[r] == rep[rows[0]]), "a block was split");
            }
            assert_eq!(rep.iter().copied().collect::<HashSet<_>>().len(), 5);
        }
        assert_ne!(g[0], g[1]);
        // Rows: stratified by label, folds the same size.
        let r = blend_folds(&y, None, false, 5, 1, 1);
        for f in 0..5 {
            let rows: Vec<usize> = (0..100).filter(|&i| r[0][i] == f).collect();
            assert_eq!(rows.len(), 20);
            let ones = rows.iter().filter(|&&i| y[i] == 1.0).count();
            assert!((6..=7).contains(&ones), "fold {f}: {ones} rows of class 1");
        }
        assert!(blend_folds(&y, Some(&keyed[..1]), false, 5, 1, 1).is_empty());
    }

    fn gauss(s: &mut u64) -> f64 {
        let (a, b) = (lcg(s).max(1e-12), lcg(s));
        (-2.0 * a.ln()).sqrt() * (2.0 * std::f64::consts::PI * b).cos()
    }

    /// A banked member with labels (True/False), test labels and both probability files.
    #[allow(clippy::too_many_arguments)]
    fn bank_member(ws: &Ws, exp: &str, idea: &str, ids: &[String], y: &[bool], tids: &[String], p: &[f64], tp: &[f64]) {
        let o = out_dir(ws, exp);
        std::fs::create_dir_all(&o).unwrap();
        let lab = |b: bool| if b { "True" } else { "False" };
        let csv = |ids: &[String], v: &[f64], labels: bool| {
            let mut t = String::from("id,y\n");
            for (i, x) in ids.iter().zip(v) {
                t.push_str(&if labels { format!("{i},{}\n", lab(*x >= 0.5)) } else { format!("{i},{x}\n") });
            }
            t
        };
        std::fs::write(o.join("hk_holdout_preds.csv"), csv(ids, p, true)).unwrap();
        std::fs::write(o.join("submission.csv"), csv(tids, tp, true)).unwrap();
        std::fs::write(o.join("hk_holdout_proba.csv"), csv(ids, p, false)).unwrap();
        std::fs::write(o.join("hk_test_proba.csv"), csv(tids, tp, false)).unwrap();
        let acc = p.iter().zip(y).filter(|(q, t)| (**q >= 0.5) == **t).count() as f64 / y.len() as f64;
        let row = LedgerRow {
            exp: exp.into(), ts: now(), idea: idea.into(), parent: None, status: ExpStatus::Scored, holdout: Some(acc),
            pred_hash: None, runtime_s: None, kernel_ref: None, failure: None, notes: String::new(), usage: Usage::default(),
            debug_rounds: 0, spot_check: None, banked: true, champion: false, kit_sha: None, family: None,
            public_inputs: vec![],
        };
        store::append_jsonl(&ws.ledger(), &row).unwrap();
        record(ws, &row).unwrap();
    }

    /// The blend-only predicate: harness blends are excluded from later blends, reruns and
    /// reseeds ("rerun of ...") are not.
    #[test]
    fn blend_excludes_harness_blends_but_keeps_reseeds() {
        assert!(is_harness_blend("harness blend (logit average): e0001×1 + e0002×2"));
        assert!(is_harness_blend("harness blend (adapter combine, equal weights): e0001 + e0003"));
        assert!(!is_harness_blend("rerun of e0001 (reseed 1)"));
        assert!(!is_harness_blend("gradient boosting with target encoding"));
    }

    /// wave-2 E1 end to end on a binary accuracy competition with True/False labels: members
    /// with `predict_proba` output are blended in logit space with an out-of-fold threshold;
    /// an earlier harness blend (here a perfect one, which would dominate) is never a member,
    /// a reseed is; the outputs keep the labels' spelling; the same recipe isn't tried twice.
    #[test]
    fn threshold_blend_end_to_end_excludes_harness_blends() {
        let d = tempfile::tempdir().unwrap();
        let ws = Ws { slug: "t".into(), root: d.path().to_path_buf() };
        for p in [ws.jobs_dir(), ws.split_dir(), ws.cards_dir(), ws.runs_dir(), ws.work_dir(), ws.raw_dir()] {
            std::fs::create_dir_all(p).unwrap();
        }
        let comp = Comp {
            slug: "t".into(), competition: "c".into(), metric: "accuracy".into(), task: Task::Binary, direction: Direction::Max,
            scorer: ScorerType::Holdout, id_col: "id".into(), target_cols: vec!["y".into()], seed: 3, approved: true, ..Default::default()
        };
        store::save_json(&ws.comp_json(), &comp).unwrap();
        store::save_json(&ws.state_json(), &State { phase: "ensemble".into(), next_exp_seq: 5, ..Default::default() }).unwrap();
        let mut s = 99u64;
        let (n, nt) = (1500, 40);
        let v: Vec<f64> = (0..n).map(|_| gauss(&mut s)).collect();
        let y: Vec<bool> = v.iter().map(|x| x + 0.8 * gauss(&mut s) > 0.3).collect();
        let ids: Vec<String> = (0..n).map(|i| (1000 + i).to_string()).collect();
        let tids: Vec<String> = (0..nt).map(|i| (9000 + i).to_string()).collect();
        let mut lab = String::from("id,y\n");
        for (i, t) in ids.iter().zip(&y) {
            lab.push_str(&format!("{i},{}\n", if *t { "True" } else { "False" }));
        }
        std::fs::write(ws.split_dir().join("holdout_labels.csv"), lab).unwrap();
        let sig = |x: f64| 1.0 / (1.0 + (-x).exp());
        let noisy = |s: &mut u64| -> (Vec<f64>, Vec<f64>) { (v.iter().map(|x| sig(1.5 * (x + gauss(s)))).collect(), (0..nt).map(|_| sig(gauss(s))).collect()) };
        for (e, idea) in [("e0001", "gbm"), ("e0002", "linear"), ("e0003", "knn")] {
            let (p, tp) = noisy(&mut s);
            bank_member(&ws, e, idea, &ids, &y, &tids, &p, &tp);
        }
        let perfect: Vec<f64> = y.iter().map(|t| if *t { 0.99 } else { 0.01 }).collect();
        bank_member(&ws, "e0004", "harness blend (logit average): e0001×1 + e0002×1", &ids, &y, &tids, &perfect, &vec![0.5; nt]);
        let (p, tp) = noisy(&mut s);
        bank_member(&ws, "e0005", "rerun of e0001 (reseed 1)", &ids, &y, &tids, &p, &tp);
        assert_eq!(harness_blends(&ws), ["e0004".to_string()].into_iter().collect::<HashSet<_>>());
        let c = match blend(&ws, &comp).unwrap() {
            BlendOutcome::Scored(c) => c,
            other => panic!("{other:?}"),
        };
        assert_eq!(c.row.exp, "e0006");
        assert!(is_harness_blend(&c.row.idea) && !c.row.idea.contains("e0004"), "{}", c.row.idea);
        assert!(c.row.idea.contains("threshold"), "{}", c.row.idea);
        let o = out_dir(&ws, "e0006");
        let sub = std::fs::read_to_string(o.join("submission.csv")).unwrap();
        assert_eq!(sub.lines().count(), nt + 1);
        assert!(sub.lines().skip(1).all(|l| l.ends_with(",True") || l.ends_with(",False")), "{sub}");
        let hold = std::fs::read_to_string(o.join("hk_holdout_preds.csv")).unwrap();
        assert_eq!(hold.lines().count(), n + 1);
        assert!(hold.lines().skip(1).all(|l| l.ends_with(",True") || l.ends_with(",False")));
        // The blend is now a harness blend too: the next attempt has the same members and the
        // same recipe, and is skipped rather than compared again.
        match blend(&ws, &comp).unwrap() {
            BlendOutcome::Skipped(why) => assert!(why.contains("same recipe"), "{why}"),
            other => panic!("{other:?}"),
        }
        // Stacker-vs-blend choices count as extra holdout comparisons.
        assert!(extra_comparisons(&ws, None) >= 1);
    }

    #[test]
    fn adapter_final_picks_compare_unit_scores_or_predictions() {
        let d = tempfile::tempdir().unwrap();
        let ws = Ws { slug: "a".into(), root: d.path().to_path_buf() };
        for p in [ws.jobs_dir(), ws.split_dir()] {
            std::fs::create_dir_all(p).unwrap();
        }
        let uids: Vec<String> = (0..40).map(|i| format!("u{i}")).collect();
        store::save_json(&ws.split_dir().join("split.json"), &json!({"holdout_ids": uids, "folds": {}, "seed": 1})).unwrap();
        // The vault's units never enter the comparison.
        store::save_json(&crate::vault::uids_path(&ws), &json!({"uids": ["u38", "u39"]})).unwrap();
        let comp = Comp { scorer: ScorerType::Adapter, direction: Direction::Max, ..Default::default() };
        let pred = |e: &str, f: &dyn Fn(usize) -> String| {
            let o = out_dir(&ws, e);
            std::fs::create_dir_all(&o).unwrap();
            let mut t = String::from("uid,pred\n");
            for (i, u) in uids.iter().enumerate() {
                t.push_str(&format!("{u},{}\n", f(i)));
            }
            std::fs::write(o.join("hk_holdout_preds.csv"), t).unwrap();
            std::fs::write(o.join("submission.csv"), "id,x\n1,2\n").unwrap();
        };
        // Label predictions with JSON quoting: "best" and "copy" agree everywhere, "diff"
        // disagrees on half the units; all three are strong.
        pred("best", &|i| format!("\"[\"\"m{}\"\", 1]\"", i % 4));
        pred("copy", &|i| format!("\"[\"\"m{}\"\", 1]\"", i % 4));
        pred("diff", &|i| format!("\"[\"\"m{}\"\", 1]\"", if i % 2 == 0 { i % 4 } else { 9 }));
        for (e, h) in [("best", 0.900), ("copy", 0.8995), ("diff", 0.899)] {
            let o = out_dir(&ws, e);
            store::append_jsonl(&bank_path(&ws), &BankRec {
                ts: now(), exp: e.into(), holdout: h, holdout_preds: o.join("hk_holdout_preds.csv").to_string_lossy().into(),
                test_preds: o.join("submission.csv").to_string_lossy().into(), holdout_bytes: 0, test_bytes: 0, holdout_sha: String::new(),
                test_sha: String::new(), status: BankStatus::Kept, note: None, holdout_proba: None, test_proba: None,
            }).unwrap();
        }
        assert_eq!(default_finals(&ws, &comp).unwrap(), Some(("best".to_string(), Some("diff".to_string()))));
        // With unit scores for every candidate, the per-unit scores decide: "copy" now errs
        // where "best" is right.
        let units = |e: &str, f: &dyn Fn(usize) -> f64| {
            let m: BTreeMap<String, f64> = uids.iter().enumerate().map(|(i, u)| (u.clone(), f(i))).collect();
            store::save_json(&out_dir(&ws, e).join("hk_unit_scores.json"), &m).unwrap();
        };
        units("best", &|i| (i % 3 != 0) as u8 as f64);
        units("copy", &|i| (i % 3 == 0) as u8 as f64);
        units("diff", &|i| (i % 3 != 0 || i % 2 == 0) as u8 as f64);
        assert_eq!(default_finals(&ws, &comp).unwrap(), Some(("best".to_string(), Some("copy".to_string()))));
        // Quoted CSV cells are read whole.
        assert_eq!(csv_field("\"a,\"\"b\"\"\",rest"), Some(("a,\"b\"".to_string(), "rest")));
        assert_eq!(csv_field("u1,[1, 2]"), Some(("u1".to_string(), "[1, 2]")));
    }

    #[test]
    fn prune_order_weakest_first_and_protected_never() {
        let cands = vec![("a".to_string(), 0.80), ("b".to_string(), 0.70), ("c".to_string(), 0.90), ("d".to_string(), 0.60)];
        let prot: HashSet<String> = ["d".to_string(), "c".to_string()].into_iter().collect();
        assert_eq!(prune_order(&cands, &prot, Direction::Max), vec!["b", "a"]);
        assert_eq!(prune_order(&cands, &HashSet::new(), Direction::Min), vec!["c", "a", "b", "d"]);
    }

    #[test]
    fn enforce_cap_drops_weakest_banked_but_keeps_champion() {
        let d = tempfile::tempdir().unwrap();
        let ws = Ws { slug: "t".into(), root: d.path().to_path_buf() };
        for p in [ws.jobs_dir(), ws.split_dir()] {
            std::fs::create_dir_all(p).unwrap();
        }
        let mut st = State::default();
        st.champion = Some(Champion { exp: "e0001".into(), holdout: 0.5, lb: None });
        store::save_json(&ws.state_json(), &st).unwrap();
        let big = "x".repeat(400_000);
        for (e, h) in [("e0001", 0.5), ("e0002", 0.7), ("e0003", 0.9)] {
            let o = out_dir(&ws, e);
            std::fs::create_dir_all(&o).unwrap();
            std::fs::write(o.join("hk_holdout_preds.csv"), &big).unwrap();
            std::fs::write(o.join("submission.csv"), &big).unwrap();
            let row = LedgerRow {
                exp: e.into(), ts: now(), idea: "i".into(), parent: None, status: ExpStatus::Scored, holdout: Some(h),
                pred_hash: None, runtime_s: None, kernel_ref: None, failure: None, notes: String::new(), usage: Usage::default(),
                debug_rounds: 0, spot_check: None, banked: true, champion: false, kit_sha: None, family: None,
                public_inputs: vec![],
            };
            record(&ws, &row).unwrap();
        }
        // ~2.4 MB on disk, cap 1.8 MB: one candidate must go: the weakest non-champion (e0002).
        let comp = Comp { workspace_cap_gb: 0.0018, direction: Direction::Max, ..Default::default() };
        let dropped = enforce_cap(&ws, &comp).unwrap();
        assert_eq!(dropped, vec!["e0002"]);
        assert!(out_dir(&ws, "e0001").join("submission.csv").exists());
        assert!(!out_dir(&ws, "e0002").join("submission.csv").exists());
        assert_eq!(latest(&ws).unwrap()["e0002"].status, BankStatus::Pruned);
    }

    #[test]
    fn ranks_and_pearson() {
        assert_eq!(ranks(&[3.0, 1.0, 2.0, 2.0]), vec![1.0, 0.0, 0.5, 0.5]);
        assert!((pearson(&[1.0, 2.0, 3.0], &[2.0, 4.0, 6.0]) - 1.0).abs() < 1e-12);
        assert!((pearson(&[1.0, 2.0, 3.0], &[3.0, 2.0, 1.0]) + 1.0).abs() < 1e-12);
    }
}

#[cfg(test)]
mod novelty_tests {
    use super::*;

    fn sv(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn resid_corr_detects_clone_on_numeric_labels() {
        let y = sv(&["1.0", "2.0", "3.0", "4.0", "5.0", "6.0"]);
        let a = PredCol::Single(sv(&["1.2", "1.7", "3.4", "3.9", "5.3", "5.6"]));
        // The same errors, shifted slightly: a relabelled clone.
        let clone = PredCol::Single(sv(&["1.21", "1.71", "3.41", "3.91", "5.31", "5.61"]));
        let n = novelty_of(&[y.clone()], &[a.clone()], &[clone], false);
        assert!(n.resid_corr.unwrap() > 0.999, "{n:?}");
        assert_eq!(n.disagree, None, "regression has no labels to disagree on");
        // Errors of the opposite sign: a genuinely different model.
        let other = PredCol::Single(sv(&["0.8", "2.3", "2.6", "4.1", "4.7", "6.4"]));
        let n = novelty_of(&[y.clone()], &[a.clone()], &[other], false);
        assert!(n.resid_corr.unwrap() < 0.0, "{n:?}");
        // A perfect champion has constant residuals: no correlation, never a silent 1.0.
        let n = novelty_of(&[y.clone()], &[a], &[PredCol::Single(y.clone())], false);
        assert_eq!(n.resid_corr, None);
    }

    #[test]
    fn novelty_on_string_labels_and_binary_probabilities() {
        let y = sv(&["cat", "dog", "bird", "cat", "dog", "bird", "cat", "dog"]);
        let a = PredCol::Single(sv(&["cat", "cat", "bird", "cat", "dog", "dog", "cat", "dog"]));
        let same = PredCol::Single(sv(&["Cat", "cat", "bird", "cat", "dog", "dog", "cat", "dog"]));
        let n = novelty_of(&[y.clone()], &[a.clone()], &[same], true);
        assert!((n.resid_corr.unwrap() - 1.0).abs() < 1e-9, "case-insensitive labels are one class: {n:?}");
        assert_eq!(n.disagree, Some(0.0));
        let diff = PredCol::Single(sv(&["dog", "dog", "cat", "cat", "dog", "bird", "bird", "dog"]));
        let n = novelty_of(&[y.clone()], &[a], &[diff], true);
        assert!(n.resid_corr.unwrap() < 0.5, "{n:?}");
        assert!((n.disagree.unwrap() - 5.0 / 8.0).abs() < 1e-9, "{n:?}");
        // Booleans and 0/1 are the same labels.
        let yb = sv(&["True", "False", "True", "False", "True"]);
        let pa = PredCol::Single(sv(&["1", "0", "0", "0", "1"]));
        let pb = PredCol::Single(sv(&["True", "False", "False", "False", "True"]));
        let n = novelty_of(&[yb], &[pa], &[pb], true);
        assert!((n.resid_corr.unwrap() - 1.0).abs() < 1e-9 && n.disagree == Some(0.0), "{n:?}");
        // Binary probabilities against 0/1 labels: numeric residuals, labels at 0.5.
        let y01 = sv(&["1", "0", "1", "0", "1", "0"]);
        let p1 = PredCol::Single(sv(&["0.9", "0.2", "0.4", "0.1", "0.7", "0.6"]));
        let p2 = PredCol::Single(sv(&["0.8", "0.3", "0.6", "0.2", "0.9", "0.4"]));
        let n = novelty_of(&[y01], &[p1], &[p2], false);
        assert!(n.resid_corr.is_some());
        assert!((n.disagree.unwrap() - 2.0 / 6.0).abs() < 1e-9, "{n:?}");
    }

    #[test]
    fn novelty_reads_files_with_string_labels_and_class_probabilities() {
        let d = tempfile::tempdir().unwrap();
        let w = |name: &str, body: &str| {
            let p = d.path().join(name);
            std::fs::write(&p, body).unwrap();
            p
        };
        let labels = w("labels.csv", "id,species\n1,cat\n2,dog\n3,bird\n4,cat\n5,dog\n9,cat\n");
        let a = w("a.csv", "id,species\n1,cat\n2,cat\n3,bird\n4,cat\n5,dog\n");
        let b = w("b.csv", "id,species\n5,dog\n4,cat\n3,bird\n2,cat\n1,cat\n");
        let comp = Comp { id_col: "id".into(), target_cols: vec!["species".into()], metric: "accuracy".into(), ..Default::default() };
        let n = novelty(&comp, &a, &b, &labels).unwrap();
        assert_eq!(n.n, 5, "only ids all three files share");
        assert!((n.resid_corr.unwrap() - 1.0).abs() < 1e-9 && n.disagree == Some(0.0), "{n:?}");
        // Multiclass probabilities (one column per class).
        let pa = w("pa.csv", "id,bird,cat,dog\n1,0.1,0.8,0.1\n2,0.2,0.3,0.5\n3,0.7,0.2,0.1\n4,0.1,0.6,0.3\n5,0.2,0.2,0.6\n");
        let pb = w("pb.csv", "id,bird,cat,dog\n1,0.3,0.4,0.3\n2,0.1,0.7,0.2\n3,0.2,0.2,0.6\n4,0.5,0.2,0.3\n5,0.1,0.1,0.8\n");
        let comp = Comp { metric: "logloss".into(), ..comp };
        let n = novelty(&comp, &pa, &pb, &labels).unwrap();
        assert!(n.resid_corr.unwrap() < 0.95, "{n:?}");
        assert!((n.disagree.unwrap() - 3.0 / 5.0).abs() < 1e-9, "{n:?}");
    }
}
