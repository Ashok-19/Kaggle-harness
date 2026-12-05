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
use serde_json::json;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

pub fn bank_path(ws: &Ws) -> PathBuf {
    ws.root.join("bank.jsonl")
}

fn out_dir(ws: &Ws, exp: &str) -> PathBuf {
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
    let (h, t) = (d.join("hk_holdout_preds.csv"), d.join("submission.csv"));
    if !h.exists() || !t.exists() {
        bail!("{}: banked but predictions missing under {}", row.exp, d.display());
    }
    let hb = std::fs::read(&h)?;
    let tb = std::fs::read(&t)?;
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
        for p in [&b.holdout_preds, &b.test_preds] {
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

/// Metrics a weighted average of predictions makes sense for.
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

/// The out-of-fold blend and its check (B1).
#[derive(Clone, Debug)]
pub struct OofBlend {
    /// Per row: the blend with weights fitted on the other folds (averaged over repetitions).
    pub oof: Vec<f64>,
    pub score: f64,
    /// The best single candidate on the full holdout (what a blend has to displace).
    pub best_single: usize,
    pub single_score: f64,
    /// Paired bootstrap of `oof` against the best single, by block when there are blocks.
    pub check: crate::accept::Acceptance,
}

/// Out-of-fold blend: for every fold, hill-climb weights on the other folds and apply them to
/// this fold; a row's blended prediction never comes from weights that saw its label. The check
/// compares those predictions with the best single candidate as chosen on the full holdout,
/// whose score carries the selection optimism, so the comparison leans against the blend.
/// `boot_blocks`: row groups for the block bootstrap. Pure.
#[allow(clippy::too_many_arguments)]
pub fn oof_blend(metric: &str, dir: Direction, y: &[f64], preds: &[Vec<f64>], folds: &[Vec<usize>], boot_blocks: Option<&[Vec<usize>]>, b: usize, seed: u64) -> Result<OofBlend> {
    if preds.len() < 2 || folds.is_empty() {
        bail!("need 2+ candidates and folds");
    }
    let n = y.len();
    let (mut sum, mut cnt) = (vec![0.0; n], vec![0usize; n]);
    let pick = |idx: &[usize], v: &[f64]| idx.iter().map(|&i| v[i]).collect::<Vec<f64>>();
    for f in folds {
        let k = f.iter().copied().max().unwrap_or(0) + 1;
        for fold in 0..k {
            let (val, fit): (Vec<usize>, Vec<usize>) = (0..n).partition(|&i| f[i] == fold);
            if val.is_empty() || fit.is_empty() {
                continue;
            }
            let pf: Vec<Vec<f64>> = preds.iter().map(|p| pick(&fit, p)).collect();
            let (w, _) = hill_climb(metric, dir, &pick(&fit, y), &pf, 50).with_context(|| format!("fitting blend weights without fold {fold}"))?;
            let pv: Vec<Vec<f64>> = preds.iter().map(|p| pick(&val, p)).collect();
            for (j, v) in val.iter().zip(weighted(&pv, &w)) {
                sum[*j] += v;
                cnt[*j] += 1;
            }
        }
    }
    if cnt.iter().any(|c| *c == 0) {
        bail!("some holdout rows got no out-of-fold prediction");
    }
    let oof: Vec<f64> = sum.iter().zip(&cnt).map(|(s, c)| s / *c as f64).collect();
    let oof_score = score(metric, y, &oof)?;
    let singles: Vec<f64> = preds.iter().map(|p| score(metric, y, p)).collect::<Result<_>>()?;
    let mut best_single = 0;
    for i in 1..singles.len() {
        if dir.better(singles[i], singles[best_single]) {
            best_single = i;
        }
    }
    let check = crate::accept::paired_bootstrap_vecs(metric, dir, y, &oof, &preds[best_single], boot_blocks, 0.0, crate::accept::MIN_P_BETTER, b, seed)?;
    Ok(OofBlend { oof, score: oof_score, best_single, single_score: singles[best_single], check })
}

/// Read one numeric target column aligned to `ids` order.
fn read_aligned(path: &Path, id_col: &str, target: &str, ids: &[String]) -> Result<Vec<f64>> {
    let (h, rows) = read_csv(path)?;
    let (ic, tc) = (col(&h, id_col)?, col(&h, target)?);
    let mut m: HashMap<String, f64> = HashMap::new();
    for r in &rows {
        m.insert(id_key(r.get(ic).context("short row")?), num(r.get(tc).context("short row")?)?);
    }
    ids.iter().map(|i| m.get(i).copied().with_context(|| format!("{}: missing id {i}", path.display()))).collect()
}

fn ids_of(path: &Path, id_col: &str) -> Result<(Vec<String>, Vec<String>)> {
    let (h, rows) = read_csv(path)?;
    let ic = col(&h, id_col)?;
    Ok((rows.iter().map(|r| id_key(&r[ic])).collect(), rows.iter().map(|r| r[ic].clone()).collect()))
}

/// What the ensemble step produced.
#[derive(Clone, Debug)]
pub enum BlendOutcome {
    Skipped(String),
    Rejected(String),
    Scored(crate::step::Committed),
}

/// Ensemble phase: hill-climb blend of the banked candidates, judged out of fold (`oof_blend`:
/// block-aware 5-fold, repeated for small holdouts). The out-of-fold blend must beat the best
/// single by paired bootstrap; then it is scored through the normal acceptance path as a
/// harness experiment, on the out-of-fold predictions only. Test weights are refitted on the
/// full holdout after that check.
pub fn blend(ws: &Ws, comp: &Comp) -> Result<BlendOutcome> {
    if comp.target_cols.len() != 1 || !blendable(&comp.metric) || comp.scorer != ScorerType::Holdout {
        return Ok(BlendOutcome::Skipped(format!("blend needs one numeric target and a blendable metric (have {} / {:?})", comp.metric, comp.scorer)));
    }
    let target = &comp.target_cols[0];
    // Public twins are banked with a flag but never blended (twins.rs). Blends stay within one
    // split epoch (docs/mechanics.md §3); in code competitions every member needs a saved model.
    let cands: Vec<BankRec> = kept(ws)?
        .into_iter()
        .filter(|c| !crate::twins::is_twin(ws, &c.exp) && crate::cv::in_current_epoch(ws, &c.exp))
        .filter(|c| comp.code.is_none() || ws.jobs_dir().join(&c.exp).join("full").join("out").join("hk_model").join("manifest.json").exists())
        .collect();
    if cands.len() < 2 {
        return Ok(BlendOutcome::Skipped(format!("{} banked candidates with predictions", cands.len())));
    }
    let labels = ws.split_dir().join("holdout_labels.csv");
    let (lids, _) = ids_of(&labels, &comp.id_col)?;
    let y = read_aligned(&labels, &comp.id_col, target, &lids)?;
    let rank = comp.metric == "auc";
    let mut names = vec![];
    let mut hp = vec![];
    for c in &cands {
        match read_aligned(Path::new(&c.holdout_preds), &comp.id_col, target, &lids) {
            Ok(p) => {
                names.push(c.exp.clone());
                hp.push(if rank { ranks(&p) } else { p });
            }
            Err(e) => println!("  blend: skip {}: {e:#}", c.exp),
        }
    }
    if hp.len() < 2 {
        return Ok(BlendOutcome::Skipped("fewer than 2 readable candidates".into()));
    }
    // Out-of-fold check (B1): weights fitted on 4 folds score the 5th, folds made of whole
    // blocks (groups, or contiguous time units) when the split has them, stratified by label
    // otherwise; small holdouts repeat the folds. Only these out-of-fold predictions are
    // scored and go to the acceptance bootstrap: no row is judged by weights fitted on it.
    let scheme = crate::cv::spec_of(comp).scheme;
    let keyed = if scheme.structured() { crate::step::holdout_blocks(ws).map(|m| keyed_blocks(&lids, &m)) } else { None };
    let reps = if y.len() < BLEND_SMALL { BLEND_REPS } else { 1 };
    let folds = blend_folds(&y, keyed.as_deref(), scheme.is_time(), BLEND_FOLDS, reps, comp.seed);
    if folds.is_empty() {
        return Ok(BlendOutcome::Skipped("too few holdout blocks or rows for out-of-fold blending".into()));
    }
    let boot: Option<Vec<Vec<usize>>> = keyed.as_ref().map(|k| k.iter().map(|(_, r)| r.clone()).collect());
    let ob = oof_blend(&comp.metric, comp.direction, &y, &hp, &folds, boot.as_deref(), crate::accept::BOOTSTRAP_B, comp.seed)?;
    let hold = ob.score;
    let fold_note = format!(
        "{BLEND_FOLDS}-fold out-of-fold{}{}",
        match (&keyed, scheme.is_time()) {
            (Some(k), true) => format!(", contiguous time blocks ({} blocks)", k.len()),
            (Some(k), false) => format!(", whole groups ({} blocks)", k.len()),
            (None, _) => ", stratified rows".to_string(),
        },
        if folds.len() > 1 { format!(", {} repetitions", folds.len()) } else { String::new() }
    );
    if comp.direction.gain(ob.score, ob.single_score) <= 0.0 || !ob.check.accept {
        return Ok(BlendOutcome::Rejected(format!(
            "out-of-fold blend {:.6} vs best single {} {:.6} ({fold_note}): {}",
            ob.score, names[ob.best_single], ob.single_score, ob.check.detail
        )));
    }
    // Accepted on out-of-fold evidence: only now are the test weights refitted on the full
    // holdout. They never score the holdout rows.
    let (w, _) = hill_climb(&comp.metric, comp.direction, &y, &hp, 50)?;
    let used: Vec<(String, f64)> = names.iter().cloned().zip(w.iter().copied()).filter(|(_, x)| *x > 0.0).collect();
    if used.len() < 2 {
        return Ok(BlendOutcome::Rejected("the full-holdout refit kept a single model".into()));
    }
    // Same weights on the test predictions (id order of the first used candidate).
    let first = cands.iter().find(|c| c.exp == used[0].0).context("candidate vanished")?;
    let (tids, traw) = ids_of(Path::new(&first.test_preds), &comp.id_col)?;
    let mut tp = vec![];
    let mut tw = vec![];
    for (e, wt) in &used {
        let c = cands.iter().find(|c| &c.exp == e).context("candidate vanished")?;
        let p = read_aligned(Path::new(&c.test_preds), &comp.id_col, target, &tids)?;
        tp.push(if rank { ranks(&p) } else { p });
        tw.push(*wt);
    }
    let test_blend = weighted(&tp, &tw);
    // The holdout file is the out-of-fold blend: the spot check, the acceptance bootstrap
    // against the champion and later reads of this candidate all see honest predictions.
    let hold_blend = ob.oof.clone();
    let exp = crate::step::next_exp_id(ws)?;
    let out = out_dir(ws, &exp);
    crate::paths::ensure_dir(&out)?;
    let (_, lraw) = ids_of(&labels, &comp.id_col)?;
    let mut hs = format!("{},{}\n", comp.id_col, target);
    for (id, v) in lraw.iter().zip(&hold_blend) {
        hs.push_str(&format!("{id},{v}\n"));
    }
    // Sealed vault rows (vault.rs) get the refitted weights, which never saw them, so the
    // final-pick check can score the blend there; every open scorer skips them.
    if let Ok((vids, vraw)) = ids_of(&crate::vault::labels_path(ws), &comp.id_col) {
        let mut vp = vec![];
        let mut vw = vec![];
        for (e, wt) in &used {
            let c = cands.iter().find(|c| &c.exp == e).context("candidate vanished")?;
            match read_aligned(Path::new(&c.holdout_preds), &comp.id_col, target, &vids) {
                Ok(p) => vp.push(if rank { ranks(&p) } else { p }),
                Err(err) => {
                    println!("  blend: no vault rows ({e}: {err:#})");
                    vp.clear();
                    break;
                }
            }
            vw.push(*wt);
        }
        if vp.len() == used.len() && !vids.is_empty() {
            for (id, v) in vraw.iter().zip(weighted(&vp, &vw)) {
                hs.push_str(&format!("{id},{v}\n"));
            }
        }
    }
    std::fs::write(out.join("hk_holdout_preds.csv"), hs)?;
    let mut ts = format!("{},{}\n", comp.id_col, target);
    for (id, v) in traw.iter().zip(&test_blend) {
        ts.push_str(&format!("{id},{v}\n"));
    }
    std::fs::write(out.join("submission.csv"), ts)?;
    let recipe = used.iter().map(|(e, x)| format!("{e}×{x}")).collect::<Vec<_>>().join(" + ");
    let meta = ExpMeta {
        exp: exp.clone(),
        idea: format!("harness blend ({}): {recipe}", if rank { "rank average" } else { "weighted average" }),
        started: Some(now()),
        notes: format!("greedy hill-climb; {fold_note} holdout {hold:.6} (best single {:.6}); test weights refitted on the full holdout", ob.single_score),
        ..Default::default()
    };
    store::save_json(&ws.jobs_dir().join(&exp).join("meta.json"), &meta)?;
    // Code competitions: the blend is a spec (members + holdout-fitted weights); the package
    // runs every member, and its rehearsal sums their runtimes.
    if comp.code.is_some() {
        let members: Vec<crate::package::Member> = used.iter().map(|(e, w)| crate::package::Member { exp: e.clone(), weight: *w }).collect();
        crate::package::write_blend_spec(ws, &exp, &members, if rank { "rank" } else { "mean" })?;
    }
    ops::event(ws, "blend", json!({"exp": exp, "weights": used, "holdout": hold}))?;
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
    let next_best = |skip: &str| {
        cands.iter().filter(|c| c.0 != skip && !c.1.is_nan()).fold(None::<&(String, f64, PickPreds)>, |acc, c| match acc {
            Some(a) if !dir.better(c.1, a.1) => Some(a),
            _ => Some(c),
        })
    };
    let best = next_best("\u{0}")?;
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

/// Default final picks from the bank (holdout preds aligned to the labels).
pub fn default_finals(ws: &Ws, comp: &Comp) -> Result<Option<(String, Option<String>)>> {
    let labels = ws.split_dir().join("holdout_labels.csv");
    let mut cands = vec![];
    let ids = ids_of(&labels, &comp.id_col).map(|x| x.0);
    for c in kept(ws)? {
        if !Path::new(&c.test_preds).exists() || crate::twins::is_twin(ws, &c.exp) || !crate::cv::in_current_epoch(ws, &c.exp) {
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
    Ok(pick_finals(&cands, comp.direction, 0.01))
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

    /// B1: 20 pure-noise candidates. Hill-climbing on the full holdout finds a blend that looks
    /// better than every single; out of fold it doesn't, and the blend is rejected.
    #[test]
    fn oof_blend_rejects_pure_noise_candidates() {
        for seed in [1u64, 2, 3] {
            let mut s = seed * 7919;
            let n = 500;
            let y: Vec<f64> = (0..n).map(|_| (lcg(&mut s) > 0.5) as u8 as f64).collect();
            let preds: Vec<Vec<f64>> = (0..20).map(|_| ranks(&(0..n).map(|_| lcg(&mut s)).collect::<Vec<f64>>())).collect();
            // The in-sample blend overfits: better than the best single on the same rows.
            let (_, in_sample) = hill_climb("auc", Direction::Max, &y, &preds, 50).unwrap();
            let best = preds.iter().map(|p| score("auc", &y, p).unwrap()).fold(0.0, f64::max);
            assert!(in_sample > best, "in-sample hill climb should look better: {in_sample} vs {best}");
            let folds = blend_folds(&y, None, false, BLEND_FOLDS, 1, seed);
            let ob = oof_blend("auc", Direction::Max, &y, &preds, &folds, None, 1000, seed).unwrap();
            assert!(!ob.check.accept, "seed {seed}: noise blend accepted: {}", ob.check.detail);
            assert!(ob.score < in_sample, "out of fold must not keep the in-sample optimism");
            // Also with blocks (groups of 10 rows) and with a small repeated holdout.
            let keyed: Vec<(String, Vec<usize>)> = (0..n / 10).map(|g| (format!("g{g}"), (g * 10..g * 10 + 10).collect())).collect();
            let bf = blend_folds(&y, Some(&keyed), false, BLEND_FOLDS, 1, seed);
            let boot: Vec<Vec<usize>> = keyed.iter().map(|(_, r)| r.clone()).collect();
            let ob = oof_blend("auc", Direction::Max, &y, &preds, &bf, Some(&boot), 1000, seed).unwrap();
            assert!(!ob.check.accept, "seed {seed}: blocked noise blend accepted: {}", ob.check.detail);
            let (ys, ps): (Vec<f64>, Vec<Vec<f64>>) = (y[..150].to_vec(), preds.iter().map(|p| p[..150].to_vec()).collect());
            let sf = blend_folds(&ys, None, false, BLEND_FOLDS, BLEND_REPS, seed);
            assert_eq!(sf.len(), BLEND_REPS);
            let ob = oof_blend("auc", Direction::Max, &ys, &ps, &sf, None, 1000, seed).unwrap();
            assert!(!ob.check.accept, "seed {seed}: small noise blend accepted: {}", ob.check.detail);
        }
    }

    /// The out-of-fold check still accepts a real blend: independent errors average out.
    #[test]
    fn oof_blend_accepts_independent_errors() {
        let mut s = 11u64;
        let n = 600;
        let y: Vec<f64> = (0..n).map(|_| lcg(&mut s) * 10.0).collect();
        let preds: Vec<Vec<f64>> = (0..3).map(|_| y.iter().map(|v| v + (lcg(&mut s) - 0.5) * 5.0).collect()).collect();
        let folds = blend_folds(&y, None, false, BLEND_FOLDS, 1, 5);
        let ob = oof_blend("rmse", Direction::Min, &y, &preds, &folds, None, 1000, 5).unwrap();
        assert!(ob.check.accept && ob.score < ob.single_score * 0.9, "{}", ob.check.detail);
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
