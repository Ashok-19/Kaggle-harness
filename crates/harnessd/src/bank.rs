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

/// Ensemble phase: hill-climb blend of the banked candidates on the holdout, with a nested
/// 2-fold check (weights fitted on one half must beat the best single on the other half, both
/// ways), then scored through the normal acceptance path as a harness experiment.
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
    // Nested check on two halves (by row position).
    let halves: [Vec<usize>; 2] = [(0..y.len()).filter(|i| i % 2 == 0).collect(), (0..y.len()).filter(|i| i % 2 == 1).collect()];
    let pick = |idx: &[usize], v: &[f64]| idx.iter().map(|&i| v[i]).collect::<Vec<f64>>();
    for k in 0..2 {
        let (fit, val) = (&halves[k], &halves[1 - k]);
        let yf = pick(fit, &y);
        let pf: Vec<Vec<f64>> = hp.iter().map(|p| pick(fit, p)).collect();
        let (w, _) = hill_climb(&comp.metric, comp.direction, &yf, &pf, 50)?;
        let yv = pick(val, &y);
        let pv: Vec<Vec<f64>> = hp.iter().map(|p| pick(val, p)).collect();
        let blend_v = score(&comp.metric, &yv, &weighted(&pv, &w))?;
        // Best single as chosen on the fitting half.
        let singles: Vec<f64> = pf.iter().map(|p| score(&comp.metric, &yf, p)).collect::<Result<_>>()?;
        let mut bi = 0;
        for i in 1..singles.len() {
            if comp.direction.better(singles[i], singles[bi]) {
                bi = i;
            }
        }
        let single_v = score(&comp.metric, &yv, &pv[bi])?;
        if comp.direction.gain(blend_v, single_v) < 0.0 {
            return Ok(BlendOutcome::Rejected(format!("nested check failed: half {k} weights score {blend_v:.6} on the other half vs best single {single_v:.6}")));
        }
    }
    let (w, hold) = hill_climb(&comp.metric, comp.direction, &y, &hp, 50)?;
    let used: Vec<(String, f64)> = names.iter().cloned().zip(w.iter().copied()).filter(|(_, x)| *x > 0.0).collect();
    if used.len() < 2 {
        return Ok(BlendOutcome::Rejected("hill climb kept a single model".into()));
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
    let hold_blend = {
        let ws_: Vec<f64> = w.clone();
        weighted(&hp, &ws_)
    };
    let exp = crate::step::next_exp_id(ws)?;
    let out = out_dir(ws, &exp);
    crate::paths::ensure_dir(&out)?;
    let (_, lraw) = ids_of(&labels, &comp.id_col)?;
    let mut hs = format!("{},{}\n", comp.id_col, target);
    for (id, v) in lraw.iter().zip(&hold_blend) {
        hs.push_str(&format!("{id},{v}\n"));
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
        notes: format!("greedy hill-climb on the holdout, nested 2-fold check passed; holdout {hold:.6}"),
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

/// Choose 2 finals by holdout evidence only: the best holdout, and among the strong candidates
/// (within `tol_rel` relative of the best) the one least correlated with it. Pure.
pub fn pick_finals(cands: &[(String, f64, Vec<f64>)], dir: Direction, tol_rel: f64) -> Option<(String, Option<String>)> {
    let best = cands.iter().filter(|c| !c.1.is_nan()).fold(None::<&(String, f64, Vec<f64>)>, |acc, c| match acc {
        Some(a) if !dir.better(c.1, a.1) => Some(a),
        _ => Some(c),
    })?;
    let tol = tol_rel * best.1.abs().max(1e-12);
    let strong: Vec<&(String, f64, Vec<f64>)> = cands.iter().filter(|c| c.0 != best.0 && !c.1.is_nan() && dir.gain(c.1, best.1) >= -tol).collect();
    let second = if strong.is_empty() {
        // Nothing within tolerance: the next best.
        cands.iter().filter(|c| c.0 != best.0 && !c.1.is_nan()).fold(None::<&(String, f64, Vec<f64>)>, |acc, c| match acc {
            Some(a) if !dir.better(c.1, a.1) => Some(a),
            _ => Some(c),
        })
    } else {
        strong.into_iter().min_by(|a, b| pearson(&a.2, &best.2).total_cmp(&pearson(&b.2, &best.2)))
    };
    Some((best.0.clone(), second.map(|s| s.0.clone())))
}

/// Default final picks from the bank (holdout preds aligned to the labels).
pub fn default_finals(ws: &Ws, comp: &Comp) -> Result<Option<(String, Option<String>)>> {
    let labels = ws.split_dir().join("holdout_labels.csv");
    let mut cands = vec![];
    let ids = ids_of(&labels, &comp.id_col).map(|x| x.0).ok();
    for c in kept(ws)? {
        if !Path::new(&c.test_preds).exists() || crate::twins::is_twin(ws, &c.exp) || !crate::cv::in_current_epoch(ws, &c.exp) {
            continue;
        }
        let preds = match (&ids, comp.target_cols.first()) {
            (Some(ids), Some(t)) => read_aligned(Path::new(&c.holdout_preds), &comp.id_col, t, ids).unwrap_or_default(),
            _ => vec![],
        };
        cands.push((c.exp, c.holdout, preds));
    }
    Ok(pick_finals(&cands, comp.direction, 0.01))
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
        let cands = vec![
            ("best".to_string(), 0.900, base.clone()),
            ("copy".to_string(), 0.899, near_copy),
            ("diff".to_string(), 0.896, different),
            ("weak".to_string(), 0.800, weak_and_different),
        ];
        let (a, b) = pick_finals(&cands, Direction::Max, 0.01).unwrap();
        assert_eq!(a, "best");
        assert_eq!(b.as_deref(), Some("diff"));
        // Min direction and nothing within tolerance: next best.
        let c2 = vec![("x".to_string(), 1.0, base.clone()), ("y".to_string(), 2.0, base.clone()), ("z".to_string(), 3.0, base)];
        assert_eq!(pick_finals(&c2, Direction::Min, 0.01).unwrap(), ("x".to_string(), Some("y".to_string())));
        assert!(pick_finals(&[], Direction::Max, 0.01).is_none());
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
