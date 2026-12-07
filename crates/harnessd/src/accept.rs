//! Champion acceptance rule (architecture §8.3). OWNER: S2 worker agent 1.

use crate::model::Direction;
use crate::rescore::{auc, col, id_key, num, read_csv};
use anyhow::{bail, Context, Result};
use std::collections::HashMap;
use std::path::Path;

#[derive(Clone, Debug)]
pub struct Acceptance {
    pub accept: bool,
    /// Point gain of candidate over champion (positive = better).
    pub gain: f64,
    /// Bootstrap probability that the candidate is better.
    pub p_better: f64,
    pub ci_low: f64,
    pub ci_high: f64,
    pub detail: String,
}

/// Defaults for the holdout scorer.
pub const BOOTSTRAP_B: usize = 2000;
pub const MIN_P_BETTER: f64 = 0.8;
/// Asymptote of the tightening acceptance threshold.
pub const MAX_P_BETTER: f64 = 0.9;
/// Promotion attempts within one family that halve the remaining distance to `MAX_P_BETTER`.
pub const TIGHTEN_HALF_LIFE: f64 = 10.0;

/// Required P(better) for a candidate in the champion's family after `attempts` promotion
/// attempts in that family (docs/m1-s3.md "Acceptance"): many small promotions within one family
/// overfit the holdout, so the bar rises from `MIN_P_BETTER` (0.8) toward `MAX_P_BETTER` (0.9):
///
///   p_req(k) = 0.9 − 0.1 · 0.5^(k / 10)
///
/// k = 0 → 0.800, 10 → 0.850, 20 → 0.875, 30 → 0.888, 50 → 0.897. Candidates from another family
/// use the base 0.8. Pure.
pub fn required_p_better(attempts: u32) -> f64 {
    MAX_P_BETTER - (MAX_P_BETTER - MIN_P_BETTER) * 0.5f64.powf(attempts as f64 / TIGHTEN_HALF_LIFE)
}

/// Default minimum relative gain for deterministic scorers.
pub const MIN_REL_EFFECT: f64 = 1e-4;

/// Fewer independent resampling units than this (blocks, groups or rows): the bootstrap is
/// optimistic, so every paired bootstrap here raises the bar to `FEW_UNITS_P`.
pub const MIN_UNITS: usize = 30;
pub const FEW_UNITS_P: f64 = 0.95;
/// Every bootstrap here reports the same two-sided 90% interval (5th..95th percentile), which
/// the app, the checks and the daemon's trap label as "90% CI".
const CI_LO: f64 = 0.05;
const CI_HI: f64 = 0.95;

/// The decision every paired resampling here shares (`paired_bootstrap_blocks`, `_units`,
/// `_vecs` and `paired_resamples`): P(better) counts a tie as half a win, the CI is the 90%
/// percentile interval of the resampled gains, and fewer than `MIN_UNITS` units raise the bar.
struct Decision {
    accept: bool,
    p_better: f64,
    ci_low: f64,
    ci_high: f64,
    need: f64,
    few: bool,
    m: usize,
}

/// `gains`: per-resample gains, positive = candidate better; non-finite ones (degenerate
/// resamples) are dropped. `seed_var` (V1): the training-seed variance of the gain, which a
/// bootstrap over holdout rows can't see (both prediction files are fixed). Each resampled gain
/// gets an independent N(0, seed_var) draw, so P(better) and the CI carry both sources. 0 = none
/// (every caller before the first reseed pair lands). Pure: the draws are seeded.
fn decide(gain: f64, mut gains: Vec<f64>, units: usize, min_effect: f64, min_p: f64, seed_var: f64) -> Result<Decision> {
    gains.retain(|g| g.is_finite());
    if gains.is_empty() {
        bail!("all bootstrap resamples were degenerate");
    }
    if seed_var > 0.0 && seed_var.is_finite() {
        let sd = seed_var.sqrt();
        let mut rng = Rng(0x5EED_5EED ^ gains.len() as u64 ^ gain.to_bits());
        for g in gains.iter_mut() {
            *g += sd * rng.gauss();
        }
    }
    let m = gains.len();
    let wins: f64 = gains.iter().map(|&g| if g > 0.0 { 1.0 } else if g == 0.0 { 0.5 } else { 0.0 }).sum();
    gains.sort_by(|a, b| a.total_cmp(b));
    let q = |f: f64| gains[((f * (m - 1) as f64).round() as usize).min(m - 1)];
    let few = units < MIN_UNITS;
    let need = if few { min_p.max(FEW_UNITS_P) } else { min_p };
    let p_better = wins / m as f64;
    Ok(Decision { accept: gain > min_effect && p_better >= need, p_better, ci_low: q(CI_LO), ci_high: q(CI_HI), need, few, m })
}

fn raised(d: &Decision, what: &str) -> String {
    if d.few {
        format!(", raised: fewer than {MIN_UNITS} {what}")
    } else {
        String::new()
    }
}

/// Tiny splitmix64 PRNG (no rand crate).
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: usize) -> usize {
        (((self.next() >> 11) as u128 * n as u128) >> 53) as usize
    }
    /// Uniform in (0, 1).
    fn unit(&mut self) -> f64 {
        ((self.next() >> 11) as f64 + 0.5) / (1u64 << 53) as f64
    }
    /// Standard normal (Box-Muller).
    fn gauss(&mut self) -> f64 {
        let (u, v) = (self.unit(), self.unit());
        (-2.0 * u.ln()).sqrt() * (std::f64::consts::TAU * v).cos()
    }
}

/// The card's note on the seed variance of a decision.
fn seed_note(seed_var: f64) -> String {
    if seed_var > 0.0 {
        format!(" plus seed sd {:.6}", seed_var.sqrt())
    } else {
        String::new()
    }
}

/// One target, parsed once: `y` labels and `p` predictions as f64 (for accuracy, `p` holds
/// per-row hit indicators and `y` is unused).
struct Col {
    y: Vec<f64>,
    p: Vec<f64>,
}

fn score_idx(metric: &str, c: &Col, idx: &[usize]) -> Result<f64> {
    let n = idx.len() as f64;
    if idx.is_empty() {
        bail!("no rows");
    }
    Ok(match metric {
        "accuracy" => idx.iter().map(|&i| c.p[i]).sum::<f64>() / n,
        "rmse" => (idx.iter().map(|&i| (c.y[i] - c.p[i]).powi(2)).sum::<f64>() / n).sqrt(),
        "mae" => idx.iter().map(|&i| (c.y[i] - c.p[i]).abs()).sum::<f64>() / n,
        "rmsle" => {
            (idx.iter().map(|&i| ((1.0 + c.p[i].max(0.0)).ln() - (1.0 + c.y[i].max(0.0)).ln()).powi(2)).sum::<f64>() / n).sqrt()
        }
        "logloss" => {
            let eps = 1e-15;
            -idx.iter()
                .map(|&i| {
                    let (a, q) = (c.y[i], c.p[i].clamp(eps, 1.0 - eps));
                    a * q.ln() + (1.0 - a) * (1.0 - q).ln()
                })
                .sum::<f64>()
                / n
        }
        "f1" => {
            let (mut tp, mut fp, mut fneg) = (0.0, 0.0, 0.0);
            for &i in idx {
                match (c.y[i] >= 0.5, c.p[i] >= 0.5) {
                    (true, true) => tp += 1.0,
                    (false, true) => fp += 1.0,
                    (true, false) => fneg += 1.0,
                    _ => {}
                }
            }
            if tp == 0.0 { 0.0 } else { 2.0 * tp / (2.0 * tp + fp + fneg) }
        }
        "auc" => {
            let y: Vec<f64> = idx.iter().map(|&i| c.y[i]).collect();
            let p: Vec<f64> = idx.iter().map(|&i| c.p[i]).collect();
            auc(&y, &p)?
        }
        other => bail!("metric '{other}' has no local re-scorer"),
    })
}

fn mean_score(metric: &str, cols: &[Col], idx: &[usize]) -> Result<f64> {
    let mut t = 0.0;
    for c in cols {
        t += score_idx(metric, c, idx)?;
    }
    Ok(t / cols.len() as f64)
}

/// Read predictions aligned to `label_ids` order: per target, the raw cell strings.
fn aligned(path: &Path, id_col: &str, targets: &[String], label_ids: &[String], what: &str) -> Result<Vec<Vec<String>>> {
    let (h, rows) = read_csv(path)?;
    let idc = col(&h, id_col)?;
    let tcs: Vec<usize> = targets.iter().map(|t| col(&h, t)).collect::<Result<_>>()?;
    let mut by_id: HashMap<String, &Vec<String>> = HashMap::new();
    for r in &rows {
        if r.len() <= idc || tcs.iter().any(|&c| r.len() <= c) {
            bail!("{what}: short row in {}", path.display());
        }
        if by_id.insert(id_key(&r[idc]), r).is_some() {
            bail!("{what}: duplicate id {}", id_key(&r[idc]));
        }
    }
    // Prediction rows the labels don't hold are skipped: the sealed vault's rows (vault.rs) are
    // predicted with the rest of the holdout but never scored here. Every label id must be
    // predicted.
    if by_id.len() < label_ids.len() {
        bail!("{what}: {} rows for {} holdout rows (id sets differ)", by_id.len(), label_ids.len());
    }
    let mut out = vec![Vec::with_capacity(label_ids.len()); targets.len()];
    for id in label_ids {
        let Some(r) = by_id.get(id) else { bail!("{what}: missing id {id} (id sets differ)") };
        for (k, &c) in tcs.iter().enumerate() {
            out[k].push(r[c].clone());
        }
    }
    Ok(out)
}

fn build_col(metric: &str, y: &[String], p: &[String]) -> Result<Col> {
    // Boolean labels (True/False) score like 1/0, as in the kit and the spot check.
    let y: Vec<String> = y.iter().map(|v| crate::rescore::norm_bool(v)).collect();
    let p: Vec<String> = p.iter().map(|v| crate::rescore::norm_bool(v)).collect();
    let (y, p) = (y.as_slice(), p.as_slice());
    if metric == "accuracy" {
        let hits = y
            .iter()
            .zip(p)
            .map(|(a, b)| {
                let hit = match (a.parse::<f64>(), b.parse::<f64>()) {
                    (Ok(x), Ok(z)) => (x - z).abs() < 1e-9,
                    _ => a.eq_ignore_ascii_case(b),
                };
                if hit { 1.0 } else { 0.0 }
            })
            .collect();
        return Ok(Col { y: vec![], p: hits });
    }
    Ok(Col {
        y: y.iter().map(|s| num(s)).collect::<Result<_>>()?,
        p: p.iter().map(|s| num(s)).collect::<Result<_>>()?,
    })
}

/// Paired bootstrap over holdout rows: resample row indices, score both prediction files on the
/// same resample, count how often the candidate wins. Accept if p_better ≥ min_p and gain > min_effect.
#[allow(clippy::too_many_arguments)]
pub fn paired_bootstrap(
    metric: &str,
    id_col: &str,
    targets: &[String],
    cand_preds: &Path,
    champ_preds: &Path,
    labels: &Path,
    direction: Direction,
    min_effect: f64,
    min_p: f64,
    b: usize,
    seed: u64,
) -> Result<Acceptance> {
    paired_bootstrap_blocks(metric, id_col, targets, cand_preds, champ_preds, labels, direction, min_effect, min_p, b, seed, None)
}

/// Resample index vectors: rows, or whole blocks (docs/mechanics.md §3: a block bootstrap by
/// group or time unit, because a row bootstrap overstates confidence when rows aren't independent).
fn resample(rng: &mut Rng, n: usize, blocks: Option<&[Vec<usize>]>, idx: &mut Vec<usize>) {
    idx.clear();
    match blocks {
        None => {
            for _ in 0..n {
                idx.push(rng.below(n));
            }
        }
        Some(bl) => {
            for _ in 0..bl.len() {
                idx.extend_from_slice(&bl[rng.below(bl.len())]);
            }
        }
    }
}

/// Holdout reuse (docs/adaptive-validation.md, step 4): every comparison against the same
/// holdout adds optimism (best-of-K grows like sqrt(2 ln K)). The required P(better) rises with
/// the number of champion comparisons K made in this split epoch: 1 - (1 - base) / K^(1/4),
/// so base 0.8 needs 0.87 at K = 10, 0.94 at K = 100, capped at 0.99. Pure.
pub fn reuse_adjusted(base: f64, comparisons: usize) -> f64 {
    if comparisons <= 1 {
        return base;
    }
    (1.0 - (1.0 - base) / (comparisons as f64).powf(0.25)).min(0.99).max(base)
}

/// Acceptance on per-unit scores (adapter competitions): the mean unit score over the units
/// both runs scored, paired, bootstrapped by group (`groups`: uid -> group; units without one are
/// their own group). Same decision as every bootstrap here (`decide`): with fewer than 30 groups
/// the bar rises to P(better) >= 0.95, ties count half, 90% CI. Pure.
#[allow(clippy::too_many_arguments)]
pub fn paired_bootstrap_units(
    cand: &std::collections::BTreeMap<String, f64>,
    champ: &std::collections::BTreeMap<String, f64>,
    groups: Option<&HashMap<String, String>>,
    direction: Direction,
    min_effect: f64,
    min_p: f64,
    b: usize,
    seed: u64,
) -> Result<Acceptance> {
    paired_bootstrap_units_sv(cand, champ, groups, direction, min_effect, min_p, b, seed, 0.0)
}

/// `paired_bootstrap_units` with the seed variance of the gain added (V1, `decide`).
#[allow(clippy::too_many_arguments)]
pub fn paired_bootstrap_units_sv(
    cand: &std::collections::BTreeMap<String, f64>,
    champ: &std::collections::BTreeMap<String, f64>,
    groups: Option<&HashMap<String, String>>,
    direction: Direction,
    min_effect: f64,
    min_p: f64,
    b: usize,
    seed: u64,
    seed_var: f64,
) -> Result<Acceptance> {
    let ids: Vec<String> = cand.keys().filter(|k| champ.contains_key(*k)).cloned().collect();
    if ids.len() < 2 {
        bail!("only {} unit(s) scored by both runs", ids.len());
    }
    let sign = if direction == Direction::Max { 1.0 } else { -1.0 };
    let d: Vec<f64> = ids.iter().map(|k| sign * (cand[k] - champ[k])).collect();
    let empty = HashMap::new();
    let blocks = block_index(&ids, groups.unwrap_or(&empty));
    let (sums, counts): (Vec<f64>, Vec<f64>) = blocks.iter().map(|bl| (bl.iter().map(|&i| d[i]).sum::<f64>(), bl.len() as f64)).unzip();
    let total_n: f64 = counts.iter().sum();
    let gain = d.iter().sum::<f64>() / total_n;
    let mut rng = Rng(seed ^ 0xA11CE);
    let mut draws = Vec::with_capacity(b);
    for _ in 0..b {
        let (mut s, mut n) = (0.0, 0.0);
        for _ in 0..blocks.len() {
            let j = rng.below(blocks.len());
            s += sums[j];
            n += counts[j];
        }
        draws.push(if n > 0.0 { s / n } else { 0.0 });
    }
    let dc = decide(gain, draws, blocks.len(), min_effect, min_p, seed_var)?;
    Ok(Acceptance {
        accept: dc.accept,
        gain,
        p_better: dc.p_better,
        ci_low: dc.ci_low,
        ci_high: dc.ci_high,
        detail: format!(
            "unit scores: gain {gain:+.6} (90% CI {:+.6}..{:+.6}) over {} units in {} groups{}, P(better) {:.3} (need >= {:.2}{}){}",
            dc.ci_low,
            dc.ci_high,
            ids.len(),
            blocks.len(),
            seed_note(seed_var),
            dc.p_better,
            dc.need,
            raised(&dc, "groups"),
            if dc.accept { ": accept" } else { ": reject" }
        ),
    })
}

/// How far (absolute, metric units) a stratum may drop before a run counts as regressing on it.
pub const STRATUM_TOL: f64 = 0.01;

/// Per-stratum guard on a unit-score acceptance (holdout units tagged by stratum, e.g. library
/// vs unseen). The holdout's stratum mix is not the test's, and the probes can't say what every
/// stratum is worth on the LB, so no weights are fitted. Instead:
/// - a run that is significantly worse on any stratum (gain < -STRATUM_TOL with
///   P(better) <= 1 - min_p) is never accepted, whatever the pooled gain;
/// - a run the pooled rule rejects is still accepted when it significantly improves the stratum
///   with the most headroom (where the champion scores worst), the pooled gain is no worse than
///   -STRATUM_TOL, and no stratum regresses.
/// Strata with fewer than 2 shared units are skipped; with fewer than 2 strata the raw rule
/// stands. Pure.
#[allow(clippy::too_many_arguments)]
pub fn by_strata(
    raw: Acceptance,
    cand: &std::collections::BTreeMap<String, f64>,
    champ: &std::collections::BTreeMap<String, f64>,
    strata: &std::collections::BTreeMap<String, String>,
    groups: Option<&HashMap<String, String>>,
    direction: Direction,
    min_p: f64,
    b: usize,
    seed: u64,
    seed_var: f64,
) -> Acceptance {
    let mut names: Vec<&String> = strata.values().collect();
    names.sort();
    names.dedup();
    let mut per: Vec<(String, f64, Acceptance)> = vec![];
    for k in names {
        let pick = |m: &std::collections::BTreeMap<String, f64>| -> std::collections::BTreeMap<String, f64> { m.iter().filter(|(u, _)| strata.get(*u) == Some(k)).map(|(u, v)| (u.clone(), *v)).collect() };
        let (c, h) = (pick(cand), pick(champ));
        let shared: Vec<&String> = c.keys().filter(|u| h.contains_key(*u)).collect();
        if shared.len() < 2 {
            continue;
        }
        let champ_mean = shared.iter().map(|u| h[*u]).sum::<f64>() / shared.len() as f64;
        if let Ok(a) = paired_bootstrap_units_sv(&c, &h, groups, direction, 0.0, min_p, b, seed, seed_var) {
            per.push((k.clone(), champ_mean, a));
        }
    }
    if per.len() < 2 {
        return raw;
    }
    let regressed: Vec<&str> = per.iter().filter(|(_, _, a)| a.gain < -STRATUM_TOL && a.p_better <= 1.0 - min_p).map(|(k, _, _)| k.as_str()).collect();
    let head = per
        .iter()
        .min_by(|x, y| if direction == Direction::Max { x.1.total_cmp(&y.1) } else { y.1.total_cmp(&x.1) })
        .expect("two strata");
    // The headroom stratum alone is a second chance to pass, so a second test: it clears a
    // Bonferroni-tightened bar, keeping the two routes' false-accept rate at one test's.
    let head_need = 1.0 - (1.0 - min_p) / 2.0;
    let via_headroom = !raw.accept && head.2.gain > 0.0 && head.2.p_better >= head_need && raw.gain >= -STRATUM_TOL;
    let accept = regressed.is_empty() && (raw.accept || via_headroom);
    let parts: Vec<String> = per.iter().map(|(k, m, a)| format!("{k} {:+.4} (P {:.2}, champion {m:.3})", a.gain, a.p_better)).collect();
    let rule = if !regressed.is_empty() {
        format!("reject: worse on {}", regressed.join(", "))
    } else if via_headroom {
        format!("accept: gain on {}, the stratum with the most headroom", head.0)
    } else if accept {
        "accept".to_string()
    } else {
        "reject".to_string()
    };
    Acceptance { accept, detail: format!("{}; by stratum: {}: {rule}", raw.detail, parts.join(", ")), ..raw }
}

/// Acceptance for a non-decomposable metric (docs/adaptive-validation.md, "B fixed
/// resamples"): both runs were scored on the same B fixed resamples of the holdout units (seeded
/// per split epoch, so resample i is the same unit set for both); the gain on resample i is the
/// paired difference. `units`: the independent units resampled (groups, else units). Pure.
#[allow(clippy::too_many_arguments)]
pub fn paired_resamples(cand_full: f64, champ_full: f64, cand: &[f64], champ: &[f64], units: usize, direction: Direction, min_effect: f64, min_p: f64) -> Result<Acceptance> {
    paired_resamples_sv(cand_full, champ_full, cand, champ, units, direction, min_effect, min_p, 0.0)
}

/// `paired_resamples` with the seed variance of the gain added (V1, `decide`).
#[allow(clippy::too_many_arguments)]
pub fn paired_resamples_sv(cand_full: f64, champ_full: f64, cand: &[f64], champ: &[f64], units: usize, direction: Direction, min_effect: f64, min_p: f64, seed_var: f64) -> Result<Acceptance> {
    if cand.len() != champ.len() || cand.is_empty() {
        bail!("resample scores differ in count ({} vs {})", cand.len(), champ.len());
    }
    let gain = direction.gain(cand_full, champ_full);
    let gains: Vec<f64> = cand.iter().zip(champ).map(|(c, h)| direction.gain(*c, *h)).collect();
    let dc = decide(gain, gains, units, min_effect, min_p, seed_var)?;
    Ok(Acceptance {
        accept: dc.accept,
        gain,
        p_better: dc.p_better,
        ci_low: dc.ci_low,
        ci_high: dc.ci_high,
        detail: format!(
            "fixed resamples: gain {gain:+.6} (90% CI {:+.6}..{:+.6}), P(better) {:.3} over {} paired resamples of {units} units (need >= {:.2}{}){}",
            dc.ci_low,
            dc.ci_high,
            dc.p_better,
            dc.m,
            dc.need,
            format!("{}{}", raised(&dc, "units"), seed_note(seed_var)),
            if dc.accept { ": accept" } else { ": reject" }
        ),
    })
}

/// Group row indices by block key (rows without a key are their own block). Pure.
pub fn block_index(ids: &[String], blocks: &HashMap<String, String>) -> Vec<Vec<usize>> {
    let mut order: Vec<String> = vec![];
    let mut m: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, id) in ids.iter().enumerate() {
        let k = blocks.get(id).cloned().unwrap_or_else(|| format!("\u{1}row{i}"));
        if !m.contains_key(&k) {
            order.push(k.clone());
        }
        m.entry(k).or_default().push(i);
    }
    order.into_iter().filter_map(|k| m.remove(&k)).collect()
}

#[allow(clippy::too_many_arguments)]
pub fn paired_bootstrap_blocks(
    metric: &str,
    id_col: &str,
    targets: &[String],
    cand_preds: &Path,
    champ_preds: &Path,
    labels: &Path,
    direction: Direction,
    min_effect: f64,
    min_p: f64,
    b: usize,
    seed: u64,
    blocks: Option<&HashMap<String, String>>,
) -> Result<Acceptance> {
    paired_bootstrap_blocks_sv(metric, id_col, targets, cand_preds, champ_preds, labels, direction, min_effect, min_p, b, seed, blocks, 0.0)
}

/// `paired_bootstrap_blocks` with the seed variance of the gain added (V1, `decide`).
#[allow(clippy::too_many_arguments)]
pub fn paired_bootstrap_blocks_sv(
    metric: &str,
    id_col: &str,
    targets: &[String],
    cand_preds: &Path,
    champ_preds: &Path,
    labels: &Path,
    direction: Direction,
    min_effect: f64,
    min_p: f64,
    b: usize,
    seed: u64,
    blocks: Option<&HashMap<String, String>>,
    seed_var: f64,
) -> Result<Acceptance> {
    // Multiclass logloss (wave-2 E1): one probability column per class and no target column.
    // The per-row losses are paired and bootstrapped as a mean (`mae` against 0).
    if metric == "logloss" && targets.len() == 1 && !read_csv(cand_preds).map(|(h, _)| h.iter().any(|c| c == &targets[0])).unwrap_or(true) {
        let (lh, lrows) = read_csv(labels)?;
        let lid = col(&lh, id_col)?;
        let lt = col(&lh, &targets[0])?;
        let mut seen = std::collections::HashSet::new();
        let mut ids = vec![];
        for r in &lrows {
            let k = id_key(r.get(lid).context("short label row")?);
            if !seen.insert(k.clone()) {
                bail!("duplicate label id {k}");
            }
            ids.push(k);
        }
        if ids.is_empty() {
            bail!("no holdout rows");
        }
        let bl = blocks.map(|m| block_index(&ids, m)).filter(|b| b.len() >= 2);
        let ylab: Vec<String> = lrows.iter().map(|r| id_key(r.get(lt).map(|s| s.as_str()).unwrap_or(""))).collect();
        let cl = multiclass_losses(cand_preds, id_col, &ids, &ylab, "candidate")?;
        let hl = multiclass_losses(champ_preds, id_col, &ids, &ylab, "champion")?;
        let zeros = vec![0.0; ids.len()];
        let c = [Col { y: zeros.clone(), p: cl }];
        let h = [Col { y: zeros, p: hl }];
        return bootstrap_cols("mae", Direction::Min, &c, &h, ids.len(), bl, min_effect, min_p, b, seed, seed_var).map(|mut a| {
            a.detail = a.detail.replacen("mae:", "multiclass logloss (per-row losses):", 1);
            a
        });
    }
    let (ids, mut runs) = load_runs(metric, id_col, targets, labels, &[(cand_preds, "candidate"), (champ_preds, "champion")])?;
    let hcols = runs.pop().expect("two runs");
    let ccols = runs.pop().expect("two runs");
    let bl = blocks.map(|m| block_index(&ids, m)).filter(|b| b.len() >= 2);
    bootstrap_cols(metric, direction, &ccols, &hcols, ids.len(), bl, min_effect, min_p, b, seed, seed_var)
}

/// The open holdout labels and each run's predictions aligned to them, parsed per target.
fn load_runs(metric: &str, id_col: &str, targets: &[String], labels: &Path, runs: &[(&Path, &str)]) -> Result<(Vec<String>, Vec<Vec<Col>>)> {
    if targets.is_empty() {
        bail!("no target columns");
    }
    let (lh, lrows) = read_csv(labels)?;
    let lid = col(&lh, id_col)?;
    let ltc: Vec<usize> = targets.iter().map(|t| col(&lh, t)).collect::<Result<_>>()?;
    let mut seen = std::collections::HashSet::new();
    let mut ids = vec![];
    for r in &lrows {
        let k = id_key(r.get(lid).context("short label row")?);
        if !seen.insert(k.clone()) {
            bail!("duplicate label id {k}");
        }
        ids.push(k);
    }
    if ids.is_empty() {
        bail!("no holdout rows");
    }
    let ylab: Vec<Vec<String>> = ltc.iter().map(|&c| lrows.iter().map(|r| r.get(c).cloned().unwrap_or_default()).collect()).collect();
    let mut out = vec![];
    for (path, what) in runs {
        let p = aligned(path, id_col, targets, &ids, what)?;
        out.push((0..targets.len()).map(|k| build_col(metric, &ylab[k], &p[k])).collect::<Result<Vec<Col>>>()?);
    }
    Ok((ids, out))
}

/// V2 (lbtrust.rs): the sampling spread of paired score differences between consecutive LB
/// probes, as the public LB would see it. `runs` = [j, k] or [j, k, l] (holdout predictions of
/// the probed champions, in probe order); every bootstrap draws `n` rows with replacement from
/// the open holdout and scores all runs on the same rows. Returns, per size in `sizes`, the sd
/// of D1 = gain(k over j) and (with three runs) of D2 = gain(l over k), and their correlation
/// (consecutive deltas share run k, so they are not independent). Pure apart from reading files.
#[allow(clippy::too_many_arguments)]
pub fn delta_spread(metric: &str, id_col: &str, targets: &[String], labels: &Path, runs: &[&Path], direction: Direction, n: usize, b: usize, seed: u64) -> Result<DeltaSpread> {
    if !(2..=3).contains(&runs.len()) || n < 2 {
        bail!("delta_spread takes 2 or 3 runs and n >= 2");
    }
    let named: Vec<(&Path, &str)> = runs.iter().map(|p| (*p, "probe")).collect();
    let (ids, cols) = load_runs(metric, id_col, targets, labels, &named)?;
    let m = ids.len();
    let mut rng = Rng(seed ^ 0xD1FF);
    let mut idx = Vec::with_capacity(n);
    let (mut d1, mut d2) = (vec![], vec![]);
    for _ in 0..b {
        idx.clear();
        for _ in 0..n {
            idx.push(rng.below(m));
        }
        let s: Vec<Result<f64>> = cols.iter().map(|c| mean_score(metric, c, &idx)).collect();
        let (Ok(a), Ok(bb)) = (&s[0], &s[1]) else { continue };
        if cols.len() == 3 {
            let Ok(c) = &s[2] else { continue };
            d2.push(direction.gain(*c, *bb));
        }
        d1.push(direction.gain(*bb, *a));
    }
    Ok(DeltaSpread::from_draws(&d1, &d2))
}

/// What `delta_spread` measured.
#[derive(Clone, Debug, PartialEq)]
pub struct DeltaSpread {
    pub sd1: f64,
    pub sd2: Option<f64>,
    pub rho: Option<f64>,
}

impl DeltaSpread {
    /// sd of each draw list and their correlation (when both exist). Pure.
    pub fn from_draws(d1: &[f64], d2: &[f64]) -> DeltaSpread {
        let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len().max(1) as f64;
        let sd = |v: &[f64]| {
            let m = mean(v);
            (v.iter().map(|x| (x - m).powi(2)).sum::<f64>() / (v.len().max(2) - 1) as f64).sqrt()
        };
        let sd1 = sd(d1);
        if d2.len() != d1.len() || d2.is_empty() {
            return DeltaSpread { sd1, sd2: None, rho: None };
        }
        let sd2 = sd(d2);
        let (m1, m2) = (mean(d1), mean(d2));
        let cov = d1.iter().zip(d2).map(|(a, b)| (a - m1) * (b - m2)).sum::<f64>() / (d1.len().max(2) - 1) as f64;
        let rho = if sd1 > 0.0 && sd2 > 0.0 { (cov / (sd1 * sd2)).clamp(-1.0, 1.0) } else { 0.0 };
        DeltaSpread { sd1, sd2: Some(sd2), rho: Some(rho) }
    }
}

// ---------- V1: seed variance from reseeds ----------

/// Pooled seed variance of a holdout score from reseed groups (V1, docs/adaptive-validation.md
/// "Seed noise"). Each group holds the holdout scores of the reseeds of one champion; the
/// champion's own score is never in a group, because it was selected for being high (pairing
/// it with a reseed overstates the variance: the winner's curse). Scores are centred within
/// their group, so champions of different quality pool cleanly:
///
///   σ² = Σ_groups Σ_i (s_i − mean_group)² / Σ_groups (n_group − 1)
///
/// Groups with fewer than 2 scores add nothing. Returns (σ², degrees of freedom), or None
/// without any degree of freedom. Pure.
pub fn seed_var_pooled(groups: &[Vec<f64>]) -> Option<(f64, usize)> {
    let (mut ss, mut df) = (0.0, 0usize);
    for g in groups {
        let v: Vec<f64> = g.iter().copied().filter(|x| x.is_finite()).collect();
        if v.len() < 2 {
            continue;
        }
        let m = v.iter().sum::<f64>() / v.len() as f64;
        ss += v.iter().map(|x| (x - m).powi(2)).sum::<f64>();
        df += v.len() - 1;
    }
    (df > 0).then(|| (ss / df as f64, df))
}

/// Per-row multiclass logloss of a probability file (id + one column per class, rows
/// renormalised, clipped at 1e-15 as in the score cell), aligned to `ids`; `ylab` holds each
/// row's class (id_key form, matched against the column names).
fn multiclass_losses(path: &Path, id_col: &str, ids: &[String], ylab: &[String], what: &str) -> Result<Vec<f64>> {
    let (h, rows) = read_csv(path)?;
    let idc = col(&h, id_col)?;
    let classes: Vec<(usize, String)> = h.iter().enumerate().filter(|(i, _)| *i != idc).map(|(i, c)| (i, id_key(c))).collect();
    let mut by_id: HashMap<String, &Vec<String>> = HashMap::new();
    for r in &rows {
        by_id.insert(id_key(r.get(idc).with_context(|| format!("{what}: short row"))?), r);
    }
    let eps = 1e-15;
    ids.iter()
        .zip(ylab)
        .map(|(id, y)| {
            let r = by_id.get(id).with_context(|| format!("{what}: missing id {id}"))?;
            let q: Vec<f64> = classes.iter().map(|(i, _)| num(r.get(*i).map(|s| s.as_str()).unwrap_or("")).map(|v| v.clamp(eps, 1.0 - eps))).collect::<Result<_>>()?;
            let j = classes.iter().position(|(_, c)| c == y).with_context(|| format!("{what}: label '{y}' has no probability column"))?;
            Ok(-(q[j] / q.iter().sum::<f64>()).ln())
        })
        .collect()
}

/// A paired bootstrap over any score: `score(true, idx)` scores the candidate on the resampled
/// row indices, `score(false, idx)` the reference. Rows, or whole blocks when given. The same
/// decision as every bootstrap here (`decide`). Used by the bank's blend checks (wave-2 E1),
/// whose outputs (class indices, thresholded labels, several columns) don't fit one `Col`. Pure.
#[allow(clippy::too_many_arguments)]
pub fn paired_bootstrap_fn(
    label: &str,
    direction: Direction,
    n: usize,
    blocks: Option<&[Vec<usize>]>,
    min_effect: f64,
    min_p: f64,
    b: usize,
    seed: u64,
    score: &dyn Fn(bool, &[usize]) -> Result<f64>,
) -> Result<Acceptance> {
    if n == 0 {
        bail!("no rows");
    }
    let full: Vec<usize> = (0..n).collect();
    let gain = direction.gain(score(true, &full)?, score(false, &full)?);
    let bl: Option<Vec<Vec<usize>>> = blocks.map(|b| b.to_vec()).filter(|b| b.len() >= 2);
    let mut rng = Rng(seed);
    let mut idx = Vec::with_capacity(n);
    let mut gains = Vec::with_capacity(b);
    for _ in 0..b {
        resample(&mut rng, n, bl.as_deref(), &mut idx);
        let (Ok(sc), Ok(sh)) = (score(true, &idx), score(false, &idx)) else { continue };
        gains.push(direction.gain(sc, sh));
    }
    let units = bl.as_ref().map(|b| b.len()).unwrap_or(n);
    let dc = decide(gain, gains, units, min_effect, min_p, 0.0)?;
    let unit = match &bl {
        Some(b) => format!("{} blocks ({n} rows)", b.len()),
        None => format!("{n} rows"),
    };
    let detail = format!(
        "{label}: gain {gain:+.6} (90% CI {:+.6}..{:+.6}), P(better) {:.3} over {} resamples of {unit}; need P>={:.2}{} and gain>{min_effect}: {}",
        dc.ci_low,
        dc.ci_high,
        dc.p_better,
        dc.m,
        dc.need,
        raised(&dc, if bl.is_some() { "blocks" } else { "rows" }),
        if dc.accept { "accept" } else { "reject" }
    );
    Ok(Acceptance { accept: dc.accept, gain, p_better: dc.p_better, ci_low: dc.ci_low, ci_high: dc.ci_high, detail })
}

/// The same paired bootstrap on in-memory numeric predictions (one target): `y` labels, `cand`
/// and `champ` predictions in the same row order; `blocks` as row-index groups (from
/// `block_index`). Used by the bank's blend check. Pure.
#[allow(clippy::too_many_arguments)]
pub fn paired_bootstrap_vecs(
    metric: &str,
    direction: Direction,
    y: &[f64],
    cand: &[f64],
    champ: &[f64],
    blocks: Option<&[Vec<usize>]>,
    min_effect: f64,
    min_p: f64,
    b: usize,
    seed: u64,
) -> Result<Acceptance> {
    paired_bootstrap_vecs_sv(metric, direction, y, cand, champ, blocks, min_effect, min_p, b, seed, 0.0)
}

/// `paired_bootstrap_vecs` with the seed variance of the gain added (V1, `decide`).
#[allow(clippy::too_many_arguments)]
pub fn paired_bootstrap_vecs_sv(
    metric: &str,
    direction: Direction,
    y: &[f64],
    cand: &[f64],
    champ: &[f64],
    blocks: Option<&[Vec<usize>]>,
    min_effect: f64,
    min_p: f64,
    b: usize,
    seed: u64,
    seed_var: f64,
) -> Result<Acceptance> {
    if y.is_empty() || cand.len() != y.len() || champ.len() != y.len() {
        bail!("bad lengths: {} labels, {} vs {} predictions", y.len(), cand.len(), champ.len());
    }
    if metric == "accuracy" {
        bail!("accuracy needs label strings; use paired_bootstrap");
    }
    let c = [Col { y: y.to_vec(), p: cand.to_vec() }];
    let h = [Col { y: y.to_vec(), p: champ.to_vec() }];
    let bl = blocks.map(|b| b.to_vec()).filter(|b| b.len() >= 2);
    bootstrap_cols(metric, direction, &c, &h, y.len(), bl, min_effect, min_p, b, seed, seed_var)
}

#[allow(clippy::too_many_arguments)]
fn bootstrap_cols(
    metric: &str,
    direction: Direction,
    ccols: &[Col],
    hcols: &[Col],
    n: usize,
    bl: Option<Vec<Vec<usize>>>,
    min_effect: f64,
    min_p: f64,
    b: usize,
    seed: u64,
    seed_var: f64,
) -> Result<Acceptance> {
    let full: Vec<usize> = (0..n).collect();
    let gain = direction.gain(mean_score(metric, ccols, &full)?, mean_score(metric, hcols, &full)?);
    let mut rng = Rng(seed);
    let mut idx = Vec::with_capacity(n);
    let mut gains = Vec::with_capacity(b);
    for _ in 0..b {
        resample(&mut rng, n, bl.as_deref(), &mut idx);
        // A degenerate resample (e.g. a single class for AUC) is skipped.
        let (Ok(sc), Ok(sh)) = (mean_score(metric, ccols, &idx), mean_score(metric, hcols, &idx)) else { continue };
        gains.push(direction.gain(sc, sh));
    }
    let units = bl.as_ref().map(|b| b.len()).unwrap_or(n);
    let dc = decide(gain, gains, units, min_effect, min_p, seed_var)?;
    let unit = match &bl {
        Some(b) => format!("{} blocks ({n} rows)", b.len()),
        None => format!("{n} rows"),
    };
    let detail = format!(
        "{metric}: gain {gain:+.6} (90% CI {:+.6}..{:+.6}), P(better) {:.3} over {} resamples of {unit}{}; need P>={:.2}{} and gain>{min_effect}: {}",
        dc.ci_low,
        dc.ci_high,
        dc.p_better,
        dc.m,
        seed_note(seed_var),
        dc.need,
        raised(&dc, if bl.is_some() { "blocks" } else { "rows" }),
        if dc.accept { "accept" } else { "reject" }
    );
    Ok(Acceptance { accept: dc.accept, gain, p_better: dc.p_better, ci_low: dc.ci_low, ci_high: dc.ci_high, detail })
}

/// Deterministic scorers (exact_objective): accept if the relative gain exceeds `min_rel_effect`.
pub fn deterministic(cand: f64, champ: f64, direction: Direction, min_rel_effect: f64) -> Acceptance {
    let gain = direction.gain(cand, champ);
    let denom = if champ.abs() > 1e-12 { champ.abs() } else { 1.0 };
    let rel = gain / denom;
    let accept = rel > min_rel_effect;
    Acceptance {
        accept,
        gain,
        p_better: if gain > 0.0 { 1.0 } else { 0.0 },
        ci_low: gain,
        ci_high: gain,
        detail: format!(
            "deterministic: candidate {cand} vs champion {champ}, gain {gain:+.6} (relative {rel:+.6}); need relative > {min_rel_effect}: {}",
            if accept { "accept" } else { "reject" }
        ),
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_stratum_may_not_regress_and_headroom_gains_count() {
        use std::collections::BTreeMap;
        let mk = |lib: f64, unseen: f64| -> BTreeMap<String, f64> { (0..40).map(|i| (format!("l{i}"), lib)).chain((0..40).map(|i| (format!("u{i}"), unseen))).collect() };
        let strata: BTreeMap<String, String> = (0..40).map(|i| (format!("l{i}"), "library".to_string())).chain((0..40).map(|i| (format!("u{i}"), "unseen".to_string()))).collect();
        let champ = mk(0.98, 0.0);
        let run = |cand: &BTreeMap<String, f64>, st: &BTreeMap<String, String>| {
            let raw = paired_bootstrap_units_sv(cand, &champ, None, Direction::Max, 0.0, 0.8, 500, 1, 0.0).unwrap();
            (raw.accept, by_strata(raw, cand, &champ, st, None, Direction::Max, 0.8, 500, 1, 0.0))
        };
        // A trade: pooled gain +0.035 (raw accepts), library significantly worse: rejected.
        let (raw_ok, a) = run(&mk(0.90, 0.15), &strata);
        assert!(raw_ok && !a.accept, "{}", a.detail);
        assert!(a.detail.contains("worse on library"));
        // Pooled gain slightly negative (raw rejects), a real gain where the champion scores 0,
        // library within tolerance: accepted.
        let (raw_ok, a) = run(&mk(0.975, 0.004), &strata);
        assert!(!raw_ok && a.accept, "{}", a.detail);
        assert!(a.detail.contains("most headroom"));
        // A plain gain on both: accepted as before.
        assert!(run(&mk(0.99, 0.05), &strata).1.accept);
        // One stratum only: the raw rule stands unchanged.
        let one: BTreeMap<String, String> = strata.keys().map(|k| (k.clone(), "all".to_string())).collect();
        let (raw_ok, a) = run(&mk(0.90, 0.15), &one);
        assert_eq!(raw_ok, a.accept);
        assert!(!a.detail.contains("by stratum"));
    }
    use super::*;

    /// Multiclass logloss files (one probability column per class, no target column) are
    /// compared on paired per-row losses: a sharper correct model is accepted, the reverse not.
    #[test]
    fn multiclass_logloss_acceptance_on_class_columns() {
        let d = tempfile::tempdir().unwrap();
        let classes = ["a", "b", "c"];
        let n = 300;
        let mut lab = String::from("id,t\n");
        let mut good = String::from("id,a,b,c\n");
        let mut flat = String::from("id,a,b,c\n");
        for i in 0..n {
            let y = i % 3;
            lab.push_str(&format!("{i},{}\n", classes[y]));
            let p: Vec<f64> = (0..3).map(|c| if c == y { 0.6 } else { 0.2 }).collect();
            good.push_str(&format!("{i},{},{},{}\n", p[0], p[1], p[2]));
            flat.push_str(&format!("{i},0.34,0.33,0.33\n"));
        }
        let (l, g, f) = (d.path().join("l.csv"), d.path().join("g.csv"), d.path().join("f.csv"));
        std::fs::write(&l, lab).unwrap();
        std::fs::write(&g, good).unwrap();
        std::fs::write(&f, flat).unwrap();
        let t = vec!["t".to_string()];
        let a = paired_bootstrap("logloss", "id", &t, &g, &f, &l, Direction::Min, 0.0, 0.8, 500, 1).unwrap();
        assert!(a.accept && a.detail.starts_with("multiclass logloss"), "{}", a.detail);
        let b = paired_bootstrap("logloss", "id", &t, &f, &g, &l, Direction::Min, 0.0, 0.8, 500, 1).unwrap();
        assert!(!b.accept);
    }

    #[test]
    fn the_bar_rises_with_holdout_reuse() {
        assert_eq!(reuse_adjusted(0.8, 1), 0.8);
        assert!((reuse_adjusted(0.8, 10) - 0.8875).abs() < 1e-3);
        assert!((reuse_adjusted(0.8, 100) - 0.9368).abs() < 1e-3);
        assert_eq!(reuse_adjusted(0.8, 1_000_000), 0.99);
        assert_eq!(reuse_adjusted(0.95, 2), 0.95f64.max(1.0 - 0.05 / 2f64.powf(0.25)));
    }
    use crate::rescore::rescore;

    struct Fx {
        _d: tempfile::TempDir,
        labels: std::path::PathBuf,
        dir: std::path::PathBuf,
    }

    fn lcg(s: &mut u64) -> f64 {
        *s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((*s >> 33) as f64) / (1u64 << 31) as f64
    }

    /// Binary labels with scores = label signal * strength + noise.
    fn write_binary(fx: &Fx, name: &str, y: &[u8], strength: f64, seed: u64, rev: bool) -> std::path::PathBuf {
        let mut s = seed;
        let mut rows: Vec<String> = y
            .iter()
            .enumerate()
            .map(|(i, &l)| {
                let v = (l as f64 * strength + lcg(&mut s)).clamp(0.0, 3.0) / 3.0;
                format!("{i}.0,{v}")
            })
            .collect();
        if rev {
            rows.reverse();
        }
        let p = fx.dir.join(name);
        std::fs::write(&p, format!("id,t\n{}\n", rows.join("\n"))).unwrap();
        p
    }

    fn fixture(n: usize) -> (Fx, Vec<u8>) {
        let d = tempfile::tempdir().unwrap();
        let mut s = 7u64;
        let y: Vec<u8> = (0..n).map(|_| (lcg(&mut s) > 0.5) as u8).collect();
        let labels = d.path().join("labels.csv");
        let body: Vec<String> = y.iter().enumerate().map(|(i, l)| format!("{i},{l}")).collect();
        std::fs::write(&labels, format!("id,t\n{}\n", body.join("\n"))).unwrap();
        let dir = d.path().to_path_buf();
        (Fx { _d: d, labels, dir }, y)
    }

    fn t() -> Vec<String> {
        vec!["t".to_string()]
    }

    #[test]
    fn identical_is_a_coin_flip() {
        let (fx, y) = fixture(500);
        let a = write_binary(&fx, "a.csv", &y, 1.0, 1, false);
        let r = paired_bootstrap("auc", "id", &t(), &a, &a, &fx.labels, Direction::Max, 0.0, 0.8, 500, 1).unwrap();
        assert!((r.p_better - 0.5).abs() < 1e-9, "{}", r.detail);
        assert!(!r.accept);
        assert_eq!(r.gain, 0.0);
    }

    #[test]
    fn better_and_worse_auc() {
        let (fx, y) = fixture(1500);
        let strong = write_binary(&fx, "s.csv", &y, 1.5, 2, false);
        let weak = write_binary(&fx, "w.csv", &y, 0.3, 3, true); // also tests alignment by id
        let up = paired_bootstrap("auc", "id", &t(), &strong, &weak, &fx.labels, Direction::Max, 0.001, 0.8, BOOTSTRAP_B, 5).unwrap();
        assert!(up.accept && up.p_better >= 0.95, "{}", up.detail);
        assert!(up.ci_low <= up.gain + 1e-9 && up.gain <= up.ci_high + 0.05);
        let down = paired_bootstrap("auc", "id", &t(), &weak, &strong, &fx.labels, Direction::Max, 0.001, 0.8, BOOTSTRAP_B, 5).unwrap();
        assert!(!down.accept && down.p_better <= 0.05, "{}", down.detail);
        // Full-set gain equals the rescore difference.
        let rs = rescore("auc", "id", &t(), &strong, &fx.labels).unwrap() - rescore("auc", "id", &t(), &weak, &fx.labels).unwrap();
        assert!((up.gain - rs).abs() < 1e-12);
        // Same seed is reproducible.
        let again = paired_bootstrap("auc", "id", &t(), &strong, &weak, &fx.labels, Direction::Max, 0.001, 0.8, BOOTSTRAP_B, 5).unwrap();
        assert_eq!(again.p_better, up.p_better);
    }

    #[test]
    fn accuracy_and_rmse_paths() {
        let (fx, y) = fixture(800);
        // Accuracy: candidate flips 10% of labels, champion 40%.
        let mut s = 11u64;
        let mk = |name: &str, flip: f64, s: &mut u64| {
            let rows: Vec<String> = y.iter().enumerate().map(|(i, &l)| format!("{i},{}", if lcg(s) < flip { 1 - l } else { l })).collect();
            let p = fx.dir.join(name);
            std::fs::write(&p, format!("id,t\n{}\n", rows.join("\n"))).unwrap();
            p
        };
        let c = mk("c.csv", 0.1, &mut s);
        let h = mk("h.csv", 0.4, &mut s);
        let r = paired_bootstrap("accuracy", "id", &t(), &c, &h, &fx.labels, Direction::Max, 0.0, 0.8, 1000, 9).unwrap();
        assert!(r.accept && r.p_better > 0.99, "{}", r.detail);
        // Boolean labels (spaceship-titanic's Transported: True/False) against 0/1 predictions.
        let bl = fx.dir.join("bool_labels.csv");
        let rows: Vec<String> = y.iter().enumerate().map(|(i, &l)| format!("{i},{}", if l == 1 { "True" } else { "False" })).collect();
        std::fs::write(&bl, format!("id,t\n{}\n", rows.join("\n"))).unwrap();
        let rb = paired_bootstrap("accuracy", "id", &t(), &c, &h, &bl, Direction::Max, 0.0, 0.8, 1000, 9).unwrap();
        assert!(rb.accept && (rb.gain - r.gain).abs() < 1e-12, "{}", rb.detail);
        let rs = rescore("accuracy", "id", &t(), &c, &fx.labels).unwrap() - rescore("accuracy", "id", &t(), &h, &fx.labels).unwrap();
        assert!((r.gain - rs).abs() < 1e-12);

        // RMSE, Direction::Min: smaller noise wins.
        let mut s = 21u64;
        let mk2 = |name: &str, amp: f64, s: &mut u64| {
            let rows: Vec<String> = y.iter().enumerate().map(|(i, &l)| format!("{i},{}", l as f64 + (lcg(s) - 0.5) * amp)).collect();
            let p = fx.dir.join(name);
            std::fs::write(&p, format!("id,t\n{}\n", rows.join("\n"))).unwrap();
            p
        };
        let c = mk2("c2.csv", 0.2, &mut s);
        let h = mk2("h2.csv", 1.5, &mut s);
        let r = paired_bootstrap("rmse", "id", &t(), &c, &h, &fx.labels, Direction::Min, 0.0, 0.8, 1000, 9).unwrap();
        assert!(r.accept && r.gain > 0.0 && r.p_better > 0.99, "{}", r.detail);
        let rs = rescore("rmse", "id", &t(), &h, &fx.labels).unwrap() - rescore("rmse", "id", &t(), &c, &fx.labels).unwrap();
        assert!((r.gain - rs).abs() < 1e-12);
        let r = paired_bootstrap("rmse", "id", &t(), &h, &c, &fx.labels, Direction::Min, 0.0, 0.8, 1000, 9).unwrap();
        assert!(!r.accept && r.gain < 0.0);
    }

    #[test]
    fn id_mismatch_errors_and_min_effect() {
        let (fx, y) = fixture(300);
        let a = write_binary(&fx, "a.csv", &y, 1.5, 1, false);
        let b = write_binary(&fx, "b.csv", &y, 0.2, 2, false);
        let short = fx.dir.join("short.csv");
        let body = std::fs::read_to_string(&a).unwrap();
        let cut: Vec<&str> = body.lines().take(200).collect();
        std::fs::write(&short, cut.join("\n")).unwrap();
        assert!(paired_bootstrap("auc", "id", &t(), &short, &b, &fx.labels, Direction::Max, 0.0, 0.8, 100, 1).is_err());
        // A huge min_effect blocks an otherwise clear win.
        let r = paired_bootstrap("auc", "id", &t(), &a, &b, &fx.labels, Direction::Max, 0.9, 0.8, 200, 1).unwrap();
        assert!(!r.accept && r.p_better > 0.9);
    }

    #[test]
    fn speed() {
        let (fx, y) = fixture(4000);
        let a = write_binary(&fx, "a.csv", &y, 1.0, 1, false);
        let b = write_binary(&fx, "b.csv", &y, 0.8, 2, false);
        let t0 = std::time::Instant::now();
        paired_bootstrap("accuracy", "id", &t(), &a, &b, &fx.labels, Direction::Max, 0.0, 0.8, BOOTSTRAP_B, 1).unwrap();
        eprintln!("accuracy bootstrap 2000x4000: {:?}", t0.elapsed());
    }

    /// Rows within a group move together: the row bootstrap is overconfident, the block
    /// bootstrap isn't (docs/mechanics.md §3).
    #[test]
    fn block_bootstrap_is_less_confident_on_correlated_rows() {
        let d = tempfile::tempdir().unwrap();
        let (mut lab, mut cand, mut champ) = (String::from("id,t\n"), String::from("id,t\n"), String::from("id,t\n"));
        let mut blocks = HashMap::new();
        for g in 0..40 {
            let plus = g < 22;
            for r in 0..50 {
                let i = g * 50 + r;
                let y = (r % 2) as u8;
                let champ_right = r % 4 < 2;
                // 10 rows per group differ, all in the same direction within the group.
                let cand_right = if r < 10 { plus } else { champ_right };
                let champ_right = if r < 10 { !plus } else { champ_right };
                lab.push_str(&format!("{i},{y}\n"));
                cand.push_str(&format!("{i},{}\n", if cand_right { y } else { 1 - y }));
                champ.push_str(&format!("{i},{}\n", if champ_right { y } else { 1 - y }));
                blocks.insert(format!("{i}"), format!("g{g}"));
            }
        }
        let (l, c, h) = (d.path().join("l.csv"), d.path().join("c.csv"), d.path().join("h.csv"));
        std::fs::write(&l, lab).unwrap();
        std::fs::write(&c, cand).unwrap();
        std::fs::write(&h, champ).unwrap();
        let rows = paired_bootstrap("accuracy", "id", &t(), &c, &h, &l, Direction::Max, 0.0, 0.8, 2000, 7).unwrap();
        let blk = paired_bootstrap_blocks("accuracy", "id", &t(), &c, &h, &l, Direction::Max, 0.0, 0.8, 2000, 7, Some(&blocks)).unwrap();
        assert!((rows.gain - blk.gain).abs() < 1e-12 && rows.gain > 0.0);
        assert!(rows.p_better > 0.95 && rows.accept, "{}", rows.detail);
        assert!(blk.p_better < 0.9 && !blk.accept, "{}", blk.detail);
        assert!(blk.ci_high - blk.ci_low > 2.0 * (rows.ci_high - rows.ci_low), "wider CI by block");
        assert!(blk.detail.contains("40 blocks"));
        let ix = block_index(&["a".to_string(), "b".into(), "c".into()], &[("a".to_string(), "x".to_string()), ("c".to_string(), "x".to_string())].into_iter().collect());
        assert_eq!(ix, vec![vec![0, 2], vec![1]]);
    }

    /// B6b: the row/block bootstrap and the unit bootstrap share one rule: fewer than 30 blocks
    /// raise the bar to 0.95, ties count half, and both report the 5..95 percentile interval.
    #[test]
    fn block_and_unit_bootstraps_share_the_guard_ties_and_ci() {
        // 20 blocks of 10 rows: the candidate gets one more row right in 12 blocks and one
        // fewer in 8 (P(better) about 0.8 by block, below the raised 0.95 bar).
        let d = tempfile::tempdir().unwrap();
        let (mut lab, mut cand, mut champ) = (String::from("id,t\n"), String::from("id,t\n"), String::from("id,t\n"));
        let mut blocks = HashMap::new();
        let mut cu = std::collections::BTreeMap::new();
        let mut hu = std::collections::BTreeMap::new();
        for g in 0..20 {
            for r in 0..10 {
                let i = g * 10 + r;
                let y = (r % 2) as u8;
                let c_right = g < 12 || r != 0;
                let h_right = g >= 12 || r != 1;
                lab.push_str(&format!("{i},{y}\n"));
                cand.push_str(&format!("{i},{}\n", if c_right { y } else { 1 - y }));
                champ.push_str(&format!("{i},{}\n", if h_right { y } else { 1 - y }));
                blocks.insert(format!("{i}"), format!("g{g}"));
                cu.insert(format!("{i}"), c_right as u8 as f64);
                hu.insert(format!("{i}"), h_right as u8 as f64);
            }
        }
        let (l, c, h) = (d.path().join("l.csv"), d.path().join("c.csv"), d.path().join("h.csv"));
        std::fs::write(&l, lab).unwrap();
        std::fs::write(&c, cand).unwrap();
        std::fs::write(&h, champ).unwrap();
        let blk = paired_bootstrap_blocks("accuracy", "id", &t(), &c, &h, &l, Direction::Max, 0.0, 0.8, 2000, 3, Some(&blocks)).unwrap();
        let uni = paired_bootstrap_units(&cu, &hu, Some(&blocks), Direction::Max, 0.0, 0.8, 2000, 3).unwrap();
        assert!((blk.gain - uni.gain).abs() < 1e-12 && blk.gain > 0.0);
        for a in [&blk, &uni] {
            assert!(a.detail.contains("raised: fewer than 30"), "{}", a.detail);
            assert!(a.detail.contains("90% CI"), "{}", a.detail);
            assert!(!a.accept && a.p_better < FEW_UNITS_P, "{}", a.detail);
        }
        // Accuracy is a mean of unit hits: both bootstraps estimate the same P(better).
        assert!((blk.p_better - uni.p_better).abs() < 0.05, "{} vs {}", blk.detail, uni.detail);
        // Identical runs: every resample ties, so P(better) is 0.5 for both (ties count half).
        let same = paired_bootstrap_units(&cu, &cu, Some(&blocks), Direction::Max, 0.0, 0.8, 200, 1).unwrap();
        assert_eq!(same.p_better, 0.5);
        let same = paired_bootstrap_blocks("accuracy", "id", &t(), &c, &c, &l, Direction::Max, 0.0, 0.8, 200, 1, Some(&blocks)).unwrap();
        assert_eq!(same.p_better, 0.5);
        // Rows alone (200 >= 30) are not raised.
        let rows = paired_bootstrap("accuracy", "id", &t(), &c, &h, &l, Direction::Max, 0.0, 0.8, 500, 3).unwrap();
        assert!(!rows.detail.contains("raised"), "{}", rows.detail);
    }

    #[test]
    fn in_memory_bootstrap_matches_the_file_one() {
        let (fx, y) = fixture(400);
        let a = write_binary(&fx, "a.csv", &y, 1.2, 1, false);
        let b = write_binary(&fx, "b.csv", &y, 0.6, 2, false);
        let read = |p: &std::path::Path| -> Vec<f64> { std::fs::read_to_string(p).unwrap().lines().skip(1).map(|l| l.split(',').nth(1).unwrap().parse().unwrap()).collect() };
        let yf: Vec<f64> = y.iter().map(|v| *v as f64).collect();
        let f = paired_bootstrap("auc", "id", &t(), &a, &b, &fx.labels, Direction::Max, 0.0, 0.8, 500, 4).unwrap();
        let m = paired_bootstrap_vecs("auc", Direction::Max, &yf, &read(&a), &read(&b), None, 0.0, 0.8, 500, 4).unwrap();
        assert!((f.gain - m.gain).abs() < 1e-12 && f.p_better == m.p_better && f.ci_low == m.ci_low, "{} | {}", f.detail, m.detail);
    }

    #[test]
    fn fixed_resamples_are_paired() {
        // Candidate better on 90 of 100 resamples, 60 groups: P(better) 0.9.
        let champ: Vec<f64> = (0..100).map(|i| 0.5 + (i as f64) * 1e-3).collect();
        let cand: Vec<f64> = champ.iter().enumerate().map(|(i, v)| if i < 90 { v + 0.01 } else { v - 0.01 }).collect();
        let a = paired_resamples(0.56, 0.55, &cand, &champ, 60, Direction::Max, 0.0, 0.8).unwrap();
        assert!(a.accept && (a.p_better - 0.9).abs() < 1e-12, "{}", a.detail);
        // Same numbers over 12 groups: the bar rises to 0.95.
        let a = paired_resamples(0.56, 0.55, &cand, &champ, 12, Direction::Max, 0.0, 0.8).unwrap();
        assert!(!a.accept && a.detail.contains("raised"), "{}", a.detail);
        // Min direction flips the sign; identical runs are a coin flip.
        let a = paired_resamples(0.56, 0.55, &cand, &champ, 60, Direction::Min, 0.0, 0.8).unwrap();
        assert!(!a.accept && a.gain < 0.0 && (a.p_better - 0.1).abs() < 1e-12);
        assert_eq!(paired_resamples(0.5, 0.5, &champ, &champ, 60, Direction::Max, 0.0, 0.8).unwrap().p_better, 0.5);
        assert!(paired_resamples(0.5, 0.5, &champ, &champ[..10], 60, Direction::Max, 0.0, 0.8).is_err());
    }

    #[test]
    fn tightening_threshold() {
        assert!((required_p_better(0) - 0.8).abs() < 1e-12);
        assert!((required_p_better(10) - 0.85).abs() < 1e-12);
        assert!((required_p_better(20) - 0.875).abs() < 1e-12);
        let mut prev = 0.0;
        for k in 0..200 {
            let p = required_p_better(k);
            assert!(p >= prev && p < MAX_P_BETTER, "monotone and below the asymptote");
            prev = p;
        }
        assert!(required_p_better(200) > 0.8999);
        // A candidate at P(better) 0.86 passes early in a family, not after 20 attempts.
        assert!(0.86 >= required_p_better(5) && 0.86 < required_p_better(20));
    }

    #[test]
    fn deterministic_directions() {
        let r = deterministic(90.0, 100.0, Direction::Min, 0.01);
        assert!(r.accept && (r.gain - 10.0).abs() < 1e-12 && r.p_better == 1.0);
        let r = deterministic(100.5, 100.0, Direction::Min, 0.01);
        assert!(!r.accept && r.p_better == 0.0);
        let r = deterministic(105.0, 100.0, Direction::Max, 0.01);
        assert!(r.accept);
        let r = deterministic(100.5, 100.0, Direction::Max, 0.01);
        assert!(!r.accept && r.gain > 0.0 && r.p_better == 1.0);
        let r = deterministic(0.1, 0.0, Direction::Max, 0.01);
        assert!(r.accept);
    }

    /// V1: the pooled, centred estimator over reseed groups.
    #[test]
    fn seed_sigma_from_pairs() {
        let (v, df) = seed_var_pooled(&[vec![1.0, 3.0], vec![10.0, 12.0, 14.0], vec![5.0]]).unwrap();
        assert_eq!(df, 3);
        assert!((v - 10.0 / 3.0).abs() < 1e-12, "{v}");
        // A group's level doesn't matter, only its spread.
        let (a, _) = seed_var_pooled(&[vec![0.80, 0.81]]).unwrap();
        let (b, _) = seed_var_pooled(&[vec![0.90, 0.91]]).unwrap();
        assert!((a - b).abs() < 1e-12);
        assert!(seed_var_pooled(&[vec![1.0], vec![], vec![f64::NAN, 2.0]]).is_none(), "no degree of freedom");
    }

    /// V1 (critique 1): the champion was selected for a high score, so pairing it with its reseed
    /// overstates σ²; the two reseeds alone, centred, don't. 20 candidates of one family, the best
    /// observed is champion, two reseeds of it, repeated.
    #[test]
    fn seed_sigma_under_selection_uses_only_the_reseeds() {
        let sigma: f64 = 0.005;
        let mut rng = Rng(7);
        let (mut cent, mut paired) = (0.0, 0.0);
        let trials = 2000;
        for _ in 0..trials {
            let mu: Vec<f64> = (0..20).map(|_| 0.003 * rng.gauss()).collect();
            let obs: Vec<f64> = mu.iter().map(|m| m + sigma * rng.gauss()).collect();
            let b = (0..20).max_by(|&i, &j| obs[i].total_cmp(&obs[j])).unwrap();
            let re = [mu[b] + sigma * rng.gauss(), mu[b] + sigma * rng.gauss()];
            cent += seed_var_pooled(&[re.to_vec()]).unwrap().0;
            paired += re.iter().map(|r| (obs[b] - r).powi(2) / 2.0).sum::<f64>() / 2.0;
        }
        let (cent, paired) = (cent / trials as f64 / sigma.powi(2), paired / trials as f64 / sigma.powi(2));
        assert!((0.85..1.15).contains(&cent), "centred reseeds: E[σ̂²]/σ² = {cent:.3}");
        assert!(paired > 1.4, "champion vs reseed is biased up by selection: {paired:.3}");
    }

    /// V1: a candidate that differs from the champion only by its training seed. A bootstrap over
    /// holdout rows treats both prediction files as fixed, so a lucky seed looks significant;
    /// adding σ_seed² (pooled from 5 reseed pairs) to the gain variance brings the false
    /// promotions back to about the nominal 1 − 0.8. 200 null pairs of seeds.
    #[test]
    fn seed_variance_curbs_null_promotions() {
        let n = 400;
        let mut rng = Rng(11);
        let x: Vec<f64> = (0..n).map(|_| 2.0 * rng.unit() - 1.0).collect();
        let f: Vec<f64> = x.iter().map(|v| (2.0 * v).sin()).collect();
        let y: Vec<f64> = f.iter().map(|v| v + 0.5 * rng.gauss()).collect();
        // One training seed: a systematic shift (seen by every row) plus per-row jitter.
        let model = |s: u64| -> Vec<f64> {
            let mut r = Rng(10_000 + s);
            let b = 0.15 * r.gauss();
            (0..n).map(|i| f[i] + b * x[i] + 0.05 * r.gauss()).collect()
        };
        let rmse = |p: &[f64]| (p.iter().zip(&y).map(|(a, b)| (a - b).powi(2)).sum::<f64>() / n as f64).sqrt();
        let groups: Vec<Vec<f64>> = (0..5).map(|g| vec![rmse(&model(1 + 2 * g)), rmse(&model(2 + 2 * g))]).collect();
        let (var, _) = seed_var_pooled(&groups).unwrap();
        let (mut without, mut with) = (0, 0);
        let k = 200;
        for i in 0..k {
            let champ = model(1000 + 2 * i);
            let cand = model(1001 + 2 * i);
            let a = paired_bootstrap_vecs("rmse", Direction::Min, &y, &cand, &champ, None, 0.0, 0.8, 200, i).unwrap();
            let s = paired_bootstrap_vecs_sv("rmse", Direction::Min, &y, &cand, &champ, None, 0.0, 0.8, 200, i, 2.0 * var).unwrap();
            without += a.accept as u32;
            with += s.accept as u32;
            assert_eq!(a.gain, s.gain, "the point gain is unchanged");
        }
        let (wo, wi) = (without as f64 / k as f64, with as f64 / k as f64);
        assert!(wo >= 0.24, "rows alone over-promote null seeds: {wo}");
        assert!(wi <= 0.23 && wi < wo, "with seed variance: {wi} (without {wo})");
    }

    #[test]
    fn delta_spread_correlation() {
        let d1 = [1.0, 2.0, 3.0, 4.0];
        let d2 = [-1.0, -2.0, -3.0, -4.0];
        let s = DeltaSpread::from_draws(&d1, &d2);
        assert!((s.rho.unwrap() + 1.0).abs() < 1e-12 && (s.sd1 - s.sd2.unwrap()).abs() < 1e-12);
        assert_eq!(DeltaSpread::from_draws(&d1, &[]).rho, None);
    }
}
