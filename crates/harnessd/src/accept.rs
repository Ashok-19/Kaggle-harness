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
    if by_id.len() != label_ids.len() {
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
/// their own group). With fewer than 30 groups the bar rises to P(better) >= 0.95, since a
/// bootstrap over few groups is optimistic. Pure.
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
    let few = blocks.len() < 30;
    let need = if few { min_p.max(0.95) } else { min_p };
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
    draws.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let p_better = draws.iter().filter(|x| **x > 0.0).count() as f64 / b as f64;
    let ci = |q: f64| draws[((q * (b - 1) as f64).round() as usize).min(b - 1)];
    let accept = gain > min_effect && p_better >= need;
    Ok(Acceptance {
        accept,
        gain,
        p_better,
        ci_low: ci(0.025),
        ci_high: ci(0.975),
        detail: format!(
            "unit scores: gain {gain:+.6} over {} units in {} groups, P(better) {p_better:.3} (need >= {need:.2}{}){}",
            ids.len(),
            blocks.len(),
            if few { ", raised: fewer than 30 groups" } else { "" },
            if accept { ": accept" } else { ": reject" }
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
    let cand = aligned(cand_preds, id_col, targets, &ids, "candidate")?;
    let champ = aligned(champ_preds, id_col, targets, &ids, "champion")?;
    let mut ccols = vec![];
    let mut hcols = vec![];
    for k in 0..targets.len() {
        ccols.push(build_col(metric, &ylab[k], &cand[k])?);
        hcols.push(build_col(metric, &ylab[k], &champ[k])?);
    }
    let n = ids.len();
    let full: Vec<usize> = (0..n).collect();
    let gain = direction.gain(mean_score(metric, &ccols, &full)?, mean_score(metric, &hcols, &full)?);

    let mut rng = Rng(seed);
    let bl = blocks.map(|m| block_index(&ids, m)).filter(|b| b.len() >= 2);
    let mut idx = Vec::with_capacity(n);
    let mut gains = Vec::with_capacity(b);
    let mut wins = 0.0;
    for _ in 0..b {
        resample(&mut rng, n, bl.as_deref(), &mut idx);
        // A degenerate resample (e.g. a single class for AUC) is skipped.
        let (Ok(sc), Ok(sh)) = (mean_score(metric, &ccols, &idx), mean_score(metric, &hcols, &idx)) else { continue };
        let g = direction.gain(sc, sh);
        if g > 0.0 {
            wins += 1.0;
        } else if g == 0.0 {
            wins += 0.5;
        }
        gains.push(g);
    }
    if gains.is_empty() {
        bail!("all bootstrap resamples were degenerate");
    }
    gains.sort_by(|a, b| a.total_cmp(b));
    let m = gains.len();
    let p_better = wins / m as f64;
    let q = |f: f64| gains[((f * (m - 1) as f64).round() as usize).min(m - 1)];
    let (ci_low, ci_high) = (q(0.05), q(0.95));
    let accept = p_better >= min_p && gain > min_effect;
    let unit = match &bl {
        Some(b) => format!("{} blocks ({n} rows)", b.len()),
        None => format!("{n} rows"),
    };
    let detail = format!(
        "{metric}: gain {gain:+.6} (90% CI {ci_low:+.6}..{ci_high:+.6}), P(better) {p_better:.3} over {m} resamples of {unit}; need P>={min_p} and gain>{min_effect}: {}",
        if accept { "accept" } else { "reject" }
    );
    Ok(Acceptance { accept, gain, p_better, ci_low, ci_high, detail })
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
    use super::*;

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
}
