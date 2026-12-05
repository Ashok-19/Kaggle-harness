//! Ensembling for every metric (wave-2 E1, docs/adaptive-validation.md "Blending"): the blend
//! kinds, the out-of-fold blend and its check, the out-of-fold threshold, and the stacker.
//! Pure functions only; `bank::blend` does the I/O.
//!
//! | Metric | Space | Members need | Output |
//! |---|---|---|---|
//! | rmse, mae, rmsle, mcrmse | linear, weights shared across targets | preds | values |
//! | logloss, binary | logit (clamped at 1e-6) | preds | sigmoid |
//! | logloss, multiclass | per-class probabilities, shared weights, rows renormalised | preds | probabilities |
//! | auc | rank average | preds | ranks |
//! | accuracy / f1, binary | logit of P(positive), weights fitted on logloss, then a harness threshold tuned on the metric | proba | labels |
//! | accuracy, multiclass | probabilities, weights fitted on multiclass logloss, argmax | proba | labels |
//!
//! Every threshold and every weight that scores a holdout row is fitted on the other folds, and
//! the single-model baseline gets an out-of-fold threshold too, so threshold tuning alone is
//! never counted as blend gain.

use crate::accept::{self, Acceptance};
use crate::model::{Comp, Direction, ScorerType, Task};
use anyhow::{bail, Context, Result};

/// Quantile grid of the harness threshold.
pub const THRESH_GRID: usize = 200;
/// The stacker runs only on open holdouts up to this size (n × 20 members × 8 B ≤ 32 MB).
pub const STACK_MAX_ROWS: usize = 200_000;
pub const STACK_MAX_MEMBERS: usize = 20;
/// L2 strengths the stacker chooses from by an inner 3-fold split.
pub const STACK_LAMBDAS: [f64; 4] = [0.1, 1.0, 10.0, 100.0];
/// Hill-climb steps.
pub const MAX_STEPS: usize = 50;
const CLAMP: f64 = 1e-6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlendKind {
    /// rmse, mae, rmsle, mcrmse: a weighted average of values (shared weights across targets).
    Linear,
    /// Binary logloss: a weighted average of logits, then the sigmoid.
    Logit,
    /// Multiclass logloss: a weighted average of class probabilities, rows renormalised.
    Prob,
    /// AUC: a weighted average of ranks.
    Rank,
    /// Binary accuracy / F1: logits of P(positive) blended on logloss, then a threshold.
    Threshold,
    /// Multiclass accuracy: probabilities blended on multiclass logloss, then the argmax.
    Argmax,
}

use BlendKind::*;

impl BlendKind {
    /// Members must have `predict_proba` output (`hk_holdout_proba.csv`, `hk_test_proba.csv`).
    pub fn needs_proba(self) -> bool {
        matches!(self, Threshold | Argmax)
    }
    /// The blend rule the package cell applies (code competitions).
    pub fn rule(self) -> &'static str {
        match self {
            Linear => "mean",
            Logit => "logit",
            Prob => "prob",
            Rank => "rank",
            Threshold => "threshold",
            Argmax => "argmax",
        }
    }
    pub fn describe(self) -> &'static str {
        match self {
            Linear => "weighted average",
            Logit => "logit average",
            Prob => "probability average",
            Rank => "rank average",
            Threshold => "logit average of P(positive), out-of-fold threshold",
            Argmax => "probability average, argmax",
        }
    }
    /// Label outputs (combined over repetitions by vote, not by mean).
    pub fn labels_out(self) -> bool {
        matches!(self, Threshold | Argmax)
    }
    /// Output columns per row for `d` input columns.
    pub fn out_d(self, d: usize) -> usize {
        if self.labels_out() { 1 } else { d }
    }
    /// The metric the weights are fitted on: the competition's, or logloss for label metrics
    /// (critique: weights on logloss, only the threshold on the metric).
    fn fit_metric(self, metric: &str) -> &str {
        match self {
            Linear | Rank => metric,
            Logit | Threshold => "logloss",
            Prob | Argmax => "mlogloss",
        }
    }
    fn fit_dir(self, dir: Direction) -> Direction {
        match self {
            Linear | Rank => dir,
            _ => Direction::Min,
        }
    }
    /// Member predictions into the blending space.
    pub fn to_space(self, p: &[f64]) -> Vec<f64> {
        match self {
            Logit | Threshold => p.iter().map(|&v| logit(v)).collect(),
            Rank => crate::bank::ranks(p),
            _ => p.to_vec(),
        }
    }
    /// Blended space values back to predictions (probabilities, values or ranks).
    fn from_space(self, z: &[f64], d: usize) -> Vec<f64> {
        match self {
            Logit | Threshold => z.iter().map(|&v| sigmoid(v)).collect(),
            Prob | Argmax => renorm(z, d),
            _ => z.to_vec(),
        }
    }
    /// Predictions to the scored output: labels for the label kinds.
    fn output(self, q: &[f64], d: usize, t: f64) -> Vec<f64> {
        match self {
            Threshold => q.iter().map(|&v| if v >= t { 1.0 } else { 0.0 }).collect(),
            Argmax => argmax_rows(q, d),
            _ => q.to_vec(),
        }
    }
    fn can_stack(self, d: usize) -> bool {
        d == 1 && matches!(self, Linear | Logit | Threshold | Rank)
    }
}

/// The blend kind of a competition, or None when its metric has none. Pure.
pub fn blend_kind(comp: &Comp) -> Option<BlendKind> {
    if comp.scorer != ScorerType::Holdout || comp.target_cols.is_empty() {
        return None;
    }
    let one = comp.target_cols.len() == 1;
    match (comp.metric.as_str(), comp.task) {
        ("rmse" | "mae" | "rmsle", _) if one => Some(Linear),
        ("mcrmse", _) => Some(Linear),
        ("logloss", Task::Multiclass) if one => Some(Prob),
        ("logloss", _) if one => Some(Logit),
        ("auc", _) if one => Some(Rank),
        ("accuracy" | "f1", Task::Binary) if one => Some(Threshold),
        ("accuracy", Task::Multiclass) if one => Some(Argmax),
        _ => None,
    }
}

pub fn logit(p: f64) -> f64 {
    let q = p.clamp(CLAMP, 1.0 - CLAMP);
    (q / (1.0 - q)).ln()
}

pub fn sigmoid(z: f64) -> f64 {
    1.0 / (1.0 + (-z).exp())
}

fn renorm(z: &[f64], d: usize) -> Vec<f64> {
    let mut out = Vec::with_capacity(z.len());
    for row in z.chunks(d) {
        let r: Vec<f64> = row.iter().map(|v| v.max(1e-15)).collect();
        let s: f64 = r.iter().sum();
        out.extend(r.iter().map(|v| v / s));
    }
    out
}

fn argmax_rows(q: &[f64], d: usize) -> Vec<f64> {
    q.chunks(d)
        .map(|row| {
            let mut b = 0;
            for j in 1..row.len() {
                if row[j] > row[b] {
                    b = j;
                }
            }
            b as f64
        })
        .collect()
}

/// A metric on the rows `idx` (repeats allowed). Layouts: values metrics (rmse, mae, rmsle,
/// mcrmse) take `y` and `p` as n×d; logloss, auc, f1 and accuracy take n labels (0/1, or class
/// indices for accuracy) and n predictions; `mlogloss` takes n class indices and n×d
/// probabilities. Pure.
pub fn metric_idx(metric: &str, d: usize, y: &[f64], p: &[f64], idx: &[usize]) -> Result<f64> {
    if idx.is_empty() {
        bail!("no rows");
    }
    let n = idx.len() as f64;
    Ok(match metric {
        "rmse" | "mae" | "rmsle" | "mcrmse" => {
            let mut per = vec![0.0; d];
            for &i in idx {
                for (k, acc) in per.iter_mut().enumerate() {
                    let (a, b) = (y[i * d + k], p[i * d + k]);
                    *acc += match metric {
                        "mae" => (a - b).abs(),
                        "rmsle" => ((1.0 + b.max(0.0)).ln() - (1.0 + a.max(0.0)).ln()).powi(2),
                        _ => (a - b).powi(2),
                    };
                }
            }
            let cols: Vec<f64> = per.iter().map(|s| if metric == "mae" { s / n } else { (s / n).sqrt() }).collect();
            cols.iter().sum::<f64>() / d as f64
        }
        "logloss" => {
            let eps = 1e-15;
            -idx.iter()
                .map(|&i| {
                    let q = p[i].clamp(eps, 1.0 - eps);
                    if y[i] >= 0.5 { q.ln() } else { (1.0 - q).ln() }
                })
                .sum::<f64>()
                / n
        }
        "mlogloss" => {
            let eps = 1e-15;
            -idx.iter()
                .map(|&i| {
                    let row = &p[i * d..(i + 1) * d];
                    let s: f64 = row.iter().map(|v| v.clamp(eps, 1.0 - eps)).sum();
                    (row[y[i] as usize].clamp(eps, 1.0 - eps) / s).ln()
                })
                .sum::<f64>()
                / n
        }
        "accuracy" => idx.iter().filter(|&&i| (p[i] - y[i]).abs() < 1e-9).count() as f64 / n,
        "f1" => {
            let (mut tp, mut fp, mut fneg) = (0.0, 0.0, 0.0);
            for &i in idx {
                match (y[i] >= 0.5, p[i] >= 0.5) {
                    (true, true) => tp += 1.0,
                    (false, true) => fp += 1.0,
                    (true, false) => fneg += 1.0,
                    _ => {}
                }
            }
            if tp == 0.0 { 0.0 } else { 2.0 * tp / (2.0 * tp + fp + fneg) }
        }
        "auc" => {
            let yy: Vec<f64> = idx.iter().map(|&i| y[i]).collect();
            let pp: Vec<f64> = idx.iter().map(|&i| p[i]).collect();
            crate::rescore::auc(&yy, &pp)?
        }
        other => bail!("metric {other} has no blend scorer"),
    })
}

/// The metric on every row. Pure.
pub fn score_all(metric: &str, d: usize, y: &[f64], p: &[f64]) -> Result<f64> {
    let n = if matches!(metric, "rmse" | "mae" | "rmsle" | "mcrmse") { y.len() / d.max(1) } else { y.len() };
    metric_idx(metric, d, y, p, &(0..n).collect::<Vec<_>>())
}

/// Rows `rows` of an n×d vector.
fn take(v: &[f64], d: usize, rows: &[usize]) -> Vec<f64> {
    let mut o = Vec::with_capacity(rows.len() * d);
    for &i in rows {
        o.extend_from_slice(&v[i * d..(i + 1) * d]);
    }
    o
}

/// What a fit produced: blend weights, or a stacker.
#[derive(Clone, Debug, PartialEq)]
pub enum Fitted {
    Weights(Vec<f64>),
    /// Non-negative coefficients on the members' space values, free intercept (d = 1 only).
    Stack { intercept: f64, coef: Vec<f64> },
}

impl Fitted {
    /// Members with a positive weight or coefficient.
    pub fn used(&self) -> Vec<(usize, f64)> {
        let w = match self {
            Fitted::Weights(w) => w,
            Fitted::Stack { coef, .. } => coef,
        };
        w.iter().copied().enumerate().filter(|(_, x)| *x > 0.0).collect()
    }
}

/// Space values (n×d) of a fit applied to the members' space values. Pure.
fn apply(f: &Fitted, sp: &[Vec<f64>]) -> Vec<f64> {
    let len = sp[0].len();
    match f {
        Fitted::Weights(w) => {
            let tot: f64 = w.iter().sum();
            let mut o = vec![0.0; len];
            for (p, &wi) in sp.iter().zip(w) {
                if wi > 0.0 {
                    for (a, b) in o.iter_mut().zip(p) {
                        *a += wi * b;
                    }
                }
            }
            if tot > 0.0 {
                for a in o.iter_mut() {
                    *a /= tot;
                }
            }
            o
        }
        Fitted::Stack { intercept, coef } => {
            let mut o = vec![*intercept; len];
            for (p, &c) in sp.iter().zip(coef) {
                if c != 0.0 {
                    for (a, b) in o.iter_mut().zip(p) {
                        *a += c * b;
                    }
                }
            }
            o
        }
    }
}

/// Greedy forward selection with replacement (Caruana) on the rows `rows`, in the kind's space,
/// on its fit metric. Starts from the best single; adds the member that improves the fit metric
/// most; stops when nothing improves. Integer weights. Incremental sums: one pass per member
/// per step. Pure.
#[allow(clippy::too_many_arguments)]
pub fn fit_weights(kind: BlendKind, metric: &str, dir: Direction, d: usize, y: &[f64], sp: &[Vec<f64>], rows: &[usize], max_iter: usize) -> Result<Vec<f64>> {
    if sp.is_empty() {
        bail!("no candidates");
    }
    let fm = kind.fit_metric(metric);
    let fd = kind.fit_dir(dir);
    let yd = if matches!(fm, "rmse" | "mae" | "rmsle" | "mcrmse") { d } else { 1 };
    let ys = take(y, yd, rows);
    let subs: Vec<Vec<f64>> = sp.iter().map(|p| take(p, d, rows)).collect();
    let score = |z: &[f64]| score_all(fm, d, &ys, &kind.from_space(z, d));
    let singles: Vec<f64> = subs.iter().map(|p| score(p)).collect::<Result<_>>()?;
    let mut best_i = 0;
    for i in 1..singles.len() {
        if fd.better(singles[i], singles[best_i]) {
            best_i = i;
        }
    }
    let mut w = vec![0.0; sp.len()];
    w[best_i] = 1.0;
    let mut sum = subs[best_i].clone();
    let mut tot = 1.0;
    let mut cur = singles[best_i];
    for _ in 0..max_iter {
        let mut step: Option<(usize, f64)> = None;
        for (j, p) in subs.iter().enumerate() {
            let z: Vec<f64> = sum.iter().zip(p).map(|(a, b)| (a + b) / (tot + 1.0)).collect();
            let s = score(&z)?;
            if fd.better(s, step.map(|x| x.1).unwrap_or(cur)) {
                step = Some((j, s));
            }
        }
        match step {
            Some((j, s)) if fd.gain(s, cur) > 1e-12 => {
                w[j] += 1.0;
                for (a, b) in sum.iter_mut().zip(&subs[j]) {
                    *a += b;
                }
                tot += 1.0;
                cur = s;
            }
            _ => break,
        }
    }
    Ok(w)
}

/// The harness threshold for a binary label metric: the point of a `THRESH_GRID`-quantile grid
/// of `q` over `rows` (plus 0.5) that maximises accuracy or F1 on those rows; ties go to the
/// threshold nearest 0.5. One sort, then a binary search per grid point. Pure.
pub fn tune_threshold(metric: &str, y: &[f64], q: &[f64], rows: &[usize]) -> f64 {
    if rows.is_empty() {
        return 0.5;
    }
    let mut v: Vec<(f64, bool)> = rows.iter().map(|&i| (q[i], y[i] >= 0.5)).collect();
    v.sort_by(|a, b| b.0.total_cmp(&a.0));
    let n = v.len();
    let mut cum = vec![0usize; n + 1];
    for (k, x) in v.iter().enumerate() {
        cum[k + 1] = cum[k] + x.1 as usize;
    }
    let pos = cum[n];
    let mut asc: Vec<f64> = v.iter().map(|x| x.0).collect();
    asc.reverse();
    let mut cands: Vec<f64> = (0..THRESH_GRID).map(|g| asc[(((g as f64 + 0.5) / THRESH_GRID as f64) * (n - 1) as f64).round() as usize]).collect();
    cands.push(0.5);
    let mut best: (f64, f64) = (f64::NEG_INFINITY, 0.5);
    for t in cands {
        let k = v.partition_point(|x| x.0 >= t);
        let tp = cum[k] as f64;
        let fp = k as f64 - tp;
        let fneg = pos as f64 - tp;
        let s = if metric == "f1" {
            if tp == 0.0 { 0.0 } else { 2.0 * tp / (2.0 * tp + fp + fneg) }
        } else {
            (tp + (n - pos) as f64 - fp) / n as f64
        };
        if s > best.0 + 1e-12 || ((s - best.0).abs() <= 1e-12 && (t - 0.5).abs() < (best.1 - 0.5).abs()) {
            best = (s, t);
        }
    }
    best.1
}

/// A stable 64-bit mix of (seed, i). Pure.
fn mix(seed: u64, i: u64) -> u64 {
    let mut z = seed.wrapping_add(i.wrapping_mul(0x9E37_79B9_7F4A_7C15)).wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Minimise wᵀGw − 2rᵀw + λ‖w₁..‖² with w₁.. ≥ 0 (w₀ the free intercept) by cyclic coordinate
/// descent, from `w`. Pure.
fn solve_nn(g: &[Vec<f64>], r: &[f64], lambda: f64, w: &mut [f64]) {
    let k = r.len();
    for _ in 0..500 {
        let mut moved = 0.0f64;
        for j in 0..k {
            let mut s = r[j];
            for (l, wl) in w.iter().enumerate() {
                if l != j {
                    s -= g[j][l] * wl;
                }
            }
            let den = g[j][j] + if j == 0 { 0.0 } else { lambda };
            let mut nw = if den > 0.0 { s / den } else { 0.0 };
            if j > 0 {
                nw = nw.max(0.0);
            }
            moved = moved.max((nw - w[j]).abs());
            w[j] = nw;
        }
        if moved < 1e-10 {
            break;
        }
    }
}

/// Fit the stacker on `rows`: ridge on values (`logistic` false) or L2 logistic regression on
/// logits or ranks, non-negative coefficients (Breiman 1996), free intercept. Pure.
fn stack_fit_lambda(logistic: bool, y: &[f64], sp: &[Vec<f64>], rows: &[usize], lambda: f64) -> Fitted {
    let m = sp.len();
    let k = m + 1;
    let x = |i: usize, j: usize| if j == 0 { 1.0 } else { sp[j - 1][i] };
    let mut w = vec![0.0; k];
    let gram = |wt: &dyn Fn(usize) -> f64, z: &dyn Fn(usize) -> f64| {
        let mut g = vec![vec![0.0; k]; k];
        let mut r = vec![0.0; k];
        for &i in rows {
            let (a, zi) = (wt(i), z(i));
            for p in 0..k {
                let xp = x(i, p) * a;
                r[p] += xp * zi;
                for q in p..k {
                    g[p][q] += xp * x(i, q);
                }
            }
        }
        for p in 0..k {
            for q in 0..p {
                g[p][q] = g[q][p];
            }
        }
        (g, r)
    };
    if !logistic {
        let (g, r) = gram(&|_| 1.0, &|i| y[i]);
        solve_nn(&g, &r, lambda, &mut w);
    } else {
        let mean = rows.iter().map(|&i| y[i]).sum::<f64>() / rows.len().max(1) as f64;
        w[0] = logit(mean);
        for _ in 0..12 {
            let eta = |i: usize| (0..k).map(|j| w[j] * x(i, j)).sum::<f64>();
            let mut etas = vec![0.0; y.len()];
            for &i in rows {
                etas[i] = eta(i);
            }
            let wt = |i: usize| {
                let p = sigmoid(etas[i]);
                (p * (1.0 - p)).max(1e-6)
            };
            let z = |i: usize| {
                let p = sigmoid(etas[i]);
                etas[i] + (y[i] - p) / (p * (1.0 - p)).max(1e-6)
            };
            let (g, r) = gram(&wt, &z);
            let before = w.clone();
            solve_nn(&g, &r, lambda, &mut w);
            if w.iter().zip(&before).all(|(a, b)| (a - b).abs() < 1e-8) {
                break;
            }
        }
    }
    Fitted::Stack { intercept: w[0], coef: w[1..].to_vec() }
}

fn stack_loss(logistic: bool, f: &Fitted, y: &[f64], sp: &[Vec<f64>], rows: &[usize]) -> f64 {
    let (b, c) = match f {
        Fitted::Stack { intercept, coef } => (*intercept, coef),
        _ => return f64::INFINITY,
    };
    rows.iter()
        .map(|&i| {
            let z = b + c.iter().zip(sp).map(|(cj, p)| cj * p[i]).sum::<f64>();
            if logistic {
                let q = sigmoid(z).clamp(1e-15, 1.0 - 1e-15);
                if y[i] >= 0.5 { -q.ln() } else { -(1.0 - q).ln() }
            } else {
                (y[i] - z).powi(2)
            }
        })
        .sum::<f64>()
}

/// The stacker on `rows`, its λ chosen from `STACK_LAMBDAS` by an inner 3-fold split of those
/// rows. Pure.
pub fn stack_fit(kind: BlendKind, y: &[f64], sp: &[Vec<f64>], rows: &[usize], seed: u64) -> Fitted {
    let logistic = kind != Linear;
    let inner = |i: usize| (mix(seed ^ 0x57AC, i as u64) % 3) as usize;
    let mut best = (f64::INFINITY, STACK_LAMBDAS[0]);
    for &lam in &STACK_LAMBDAS {
        let mut loss = 0.0;
        for f in 0..3 {
            let (val, fit): (Vec<usize>, Vec<usize>) = rows.iter().copied().partition(|&i| inner(i) == f);
            if val.is_empty() || fit.is_empty() {
                continue;
            }
            let m = stack_fit_lambda(logistic, y, sp, &fit, lam);
            loss += stack_loss(logistic, &m, y, sp, &val);
        }
        if loss < best.0 {
            best = (loss, lam);
        }
    }
    stack_fit_lambda(logistic, y, sp, rows, best.1)
}

/// How the out-of-fold blend was made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Blend,
    Stack,
}

/// What one blend attempt is fitted on.
pub struct BlendInput<'a> {
    pub kind: BlendKind,
    /// The competition metric (accuracy, f1, rmse, ...); multiclass logloss is "logloss".
    pub metric: &'a str,
    pub dir: Direction,
    /// Columns per member row: targets (Linear), classes (Prob, Argmax), else 1.
    pub d: usize,
    /// Labels: n×d values (Linear), 0/1 (Logit, Rank, Threshold), class indices (Prob, Argmax).
    pub y: &'a [f64],
    /// Members' raw holdout predictions or probabilities, n×d each.
    pub preds: &'a [Vec<f64>],
    pub folds: &'a [Vec<usize>],
    pub boot: Option<&'a [Vec<usize>]>,
    pub b: usize,
    pub seed: u64,
    /// Try the stacker (off in code competitions: the package applies weights only).
    pub stack: bool,
}

impl BlendInput<'_> {
    fn n(&self) -> usize {
        self.preds[0].len() / self.d.max(1)
    }
    /// The metric name for the output (multiclass logloss scores as "mlogloss").
    fn out_metric(&self) -> &str {
        if self.kind == Prob { "mlogloss" } else { self.metric }
    }
    fn score_out(&self, out: &[f64], idx: &[usize]) -> Result<f64> {
        metric_idx(self.out_metric(), self.kind.out_d(self.d), self.y, out, idx)
    }
}

/// The out-of-fold blend and its check.
#[derive(Clone, Debug)]
pub struct OofBlend {
    pub method: Method,
    /// Per row: the output (labels for label kinds) from a fit that never saw the row.
    pub oof: Vec<f64>,
    pub score: f64,
    /// The best single member, chosen on its out-of-fold output over the full holdout (that
    /// choice carries selection optimism, so the check leans against the blend).
    pub best_single: usize,
    pub single_oof: Vec<f64>,
    pub single_score: f64,
    /// Paired bootstrap of `oof` against `single_oof`, by block when there are blocks.
    pub check: Acceptance,
    /// The stacker was tried: choosing max(stacker, blend) is a second selection step, counted
    /// as an extra comparison (critique 7).
    pub stack_tried: bool,
    pub notes: Vec<String>,
}

/// Out-of-fold outputs of a fit procedure: for every repetition and fold, `fit` sees the other
/// folds only, the threshold (label kinds) is tuned on those rows too, and both are applied to
/// the fold. Repetitions are averaged (values) or voted (labels). Pure.
fn oof_run(inp: &BlendInput, sp: &[Vec<f64>], fit: &dyn Fn(&[usize]) -> Result<Fitted>) -> Result<Vec<f64>> {
    let (n, d, kind) = (inp.n(), inp.d, inp.kind);
    let od = kind.out_d(d);
    let mut reps: Vec<Vec<f64>> = vec![];
    for f in inp.folds {
        let k = f.iter().copied().max().unwrap_or(0) + 1;
        let mut out = vec![f64::NAN; n * od];
        for fold in 0..k {
            let (val, fit_rows): (Vec<usize>, Vec<usize>) = (0..n).partition(|&i| f[i] == fold);
            if val.is_empty() || fit_rows.is_empty() {
                continue;
            }
            let fitted = fit(&fit_rows).with_context(|| format!("fitting without fold {fold}"))?;
            let q = kind.from_space(&apply(&fitted, sp), d);
            let t = if kind == Threshold { tune_threshold(inp.metric, inp.y, &q, &fit_rows) } else { 0.5 };
            let o = kind.output(&q, d, t);
            for &i in &val {
                out[i * od..(i + 1) * od].copy_from_slice(&o[i * od..(i + 1) * od]);
            }
        }
        if out.iter().any(|v| v.is_nan()) {
            bail!("some holdout rows got no out-of-fold prediction");
        }
        reps.push(out);
    }
    if reps.is_empty() {
        bail!("no folds");
    }
    if reps.len() == 1 {
        return Ok(reps.pop().unwrap());
    }
    let r = reps.len() as f64;
    Ok(if kind.labels_out() {
        (0..n * od)
            .map(|i| {
                let mut votes: Vec<(f64, usize)> = vec![];
                for rep in &reps {
                    match votes.iter_mut().find(|v| v.0 == rep[i]) {
                        Some(v) => v.1 += 1,
                        None => votes.push((rep[i], 1)),
                    }
                }
                votes.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.total_cmp(&b.0)));
                votes[0].0
            })
            .collect()
    } else {
        (0..n * od).map(|i| reps.iter().map(|rep| rep[i]).sum::<f64>() / r).collect()
    })
}

/// A single member's output without blending: its own predictions (ranks for AUC, argmax for
/// multiclass accuracy). Label kinds with a threshold go through `oof_run` instead. Pure.
fn single_output(kind: BlendKind, raw: &[f64], d: usize) -> Vec<f64> {
    match kind {
        Rank => crate::bank::ranks(raw),
        Argmax => argmax_rows(raw, d),
        _ => raw.to_vec(),
    }
}

/// The out-of-fold blend (wave-1 B1, generalised in wave-2 E1): weights (and the threshold)
/// fitted on the other folds score each fold; the stacker, when asked and allowed, must beat
/// that blend out of fold by paired bootstrap; the chosen output must then beat the best single
/// member's out-of-fold output (thresholded out of fold too, for label kinds). One member is
/// allowed: the check then compares a member with itself and fails, which `bank::blend` uses
/// for the one-member thresholded output. Pure.
pub fn oof_blend(inp: &BlendInput) -> Result<OofBlend> {
    if inp.preds.is_empty() || inp.folds.is_empty() {
        bail!("need candidates and folds");
    }
    let (kind, d, n) = (inp.kind, inp.d, inp.n());
    if inp.preds.iter().any(|p| p.len() != n * d) {
        bail!("members differ in length");
    }
    let sp: Vec<Vec<f64>> = inp.preds.iter().map(|p| kind.to_space(p)).collect();
    let all: Vec<usize> = (0..n).collect();
    let mut notes = vec![];
    // Singles, each with its own out-of-fold threshold for the label metrics.
    let mut singles: Vec<(Vec<f64>, f64)> = vec![];
    for (j, raw) in inp.preds.iter().enumerate() {
        let o = if kind == Threshold {
            let m = sp.len();
            oof_run(inp, &sp, &|_| {
                let mut w = vec![0.0; m];
                w[j] = 1.0;
                Ok(Fitted::Weights(w))
            })?
        } else {
            single_output(kind, raw, d)
        };
        let s = inp.score_out(&o, &all)?;
        singles.push((o, s));
    }
    let mut best_single = 0;
    for j in 1..singles.len() {
        if inp.dir.better(singles[j].1, singles[best_single].1) {
            best_single = j;
        }
    }
    let blend_oof = oof_run(inp, &sp, &|rows| Ok(Fitted::Weights(fit_weights(kind, inp.metric, inp.dir, d, inp.y, &sp, rows, MAX_STEPS)?)))?;
    let mut method = Method::Blend;
    let mut oof = blend_oof;
    let m = sp.len();
    let stack_tried = inp.stack && kind.can_stack(d) && n <= STACK_MAX_ROWS && (3..=STACK_MAX_MEMBERS).contains(&m);
    if stack_tried {
        let st = oof_run(inp, &sp, &|rows| Ok(stack_fit(kind, inp.y, &sp, rows, inp.seed)))?;
        let vs = accept::paired_bootstrap_fn("stacker vs blend", inp.dir, n, inp.boot, 0.0, accept::MIN_P_BETTER, inp.b, inp.seed ^ 0x57AC, &|c, idx| inp.score_out(if c { &st } else { &oof }, idx))?;
        notes.push(format!("stacker {}", vs.detail));
        if vs.accept {
            method = Method::Stack;
            oof = st;
        }
    } else if inp.stack && kind.can_stack(d) && m >= 3 {
        notes.push(format!("stacker skipped ({n} rows, {m} members; limits {STACK_MAX_ROWS} rows, {STACK_MAX_MEMBERS} members)"));
    }
    let score = inp.score_out(&oof, &all)?;
    let (single_oof, single_score) = singles.swap_remove(best_single);
    // Choosing max(stacker, blend) first is a second selection step: the bar rises as for a
    // second comparison on this holdout.
    let need = if stack_tried { accept::reuse_adjusted(accept::MIN_P_BETTER, 2) } else { accept::MIN_P_BETTER };
    let label = if method == Method::Stack { "stacker vs best single" } else { "blend vs best single" };
    let check = accept::paired_bootstrap_fn(label, inp.dir, n, inp.boot, 0.0, need, inp.b, inp.seed, &|c, idx| inp.score_out(if c { &oof } else { &single_oof }, idx))?;
    Ok(OofBlend { method, oof, score, best_single, single_oof, single_score, check, stack_tried, notes })
}

/// The fit on the full open holdout, after acceptance (test and vault only: it never scores a
/// holdout row). Returns the fit and the threshold (0.5 unless the kind has one). `only`: fit
/// one member (the one-member thresholded output). Pure.
pub fn fit_full(inp: &BlendInput, method: Method, only: Option<usize>) -> Result<(Fitted, f64)> {
    let (kind, d) = (inp.kind, inp.d);
    let sp: Vec<Vec<f64>> = inp.preds.iter().map(|p| kind.to_space(p)).collect();
    let rows: Vec<usize> = (0..inp.n()).collect();
    let f = match (only, method) {
        (Some(j), _) => {
            let mut w = vec![0.0; sp.len()];
            w[j] = 1.0;
            Fitted::Weights(w)
        }
        (None, Method::Blend) => Fitted::Weights(fit_weights(kind, inp.metric, inp.dir, d, inp.y, &sp, &rows, MAX_STEPS)?),
        (None, Method::Stack) => stack_fit(kind, inp.y, &sp, &rows, inp.seed),
    };
    let t = if kind == Threshold { tune_threshold(inp.metric, inp.y, &kind.from_space(&apply(&f, &sp), d), &rows) } else { 0.5 };
    Ok((f, t))
}

/// Apply a fit to new rows (test or vault): members' raw predictions → output. Pure.
pub fn predict(kind: BlendKind, d: usize, f: &Fitted, preds: &[Vec<f64>], t: f64) -> Vec<f64> {
    let sp: Vec<Vec<f64>> = preds.iter().map(|p| kind.to_space(p)).collect();
    kind.output(&kind.from_space(&apply(f, &sp), d), d, t)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bank::blend_folds;

    fn lcg(seed: &mut u64) -> f64 {
        *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((*seed >> 11) as f64) / ((1u64 << 53) as f64)
    }

    /// Standard normal by Box-Muller.
    fn gauss(s: &mut u64) -> f64 {
        let (a, b) = (lcg(s).max(1e-12), lcg(s));
        (-2.0 * a.ln()).sqrt() * (2.0 * std::f64::consts::PI * b).cos()
    }

    fn input<'a>(kind: BlendKind, metric: &'a str, dir: Direction, d: usize, y: &'a [f64], preds: &'a [Vec<f64>], folds: &'a [Vec<usize>], stack: bool, seed: u64) -> BlendInput<'a> {
        BlendInput { kind, metric, dir, d, y, preds, folds, boot: None, b: 1000, seed, stack }
    }

    /// Binary labels and a latent signal; members see the signal plus their own noise.
    fn binary(n: usize, s: &mut u64) -> (Vec<f64>, Vec<f64>) {
        let sig: Vec<f64> = (0..n).map(|_| gauss(s)).collect();
        let y: Vec<f64> = sig.iter().map(|v| ((v + 0.8 * gauss(s)) > 0.3) as u8 as f64).collect();
        (y, sig)
    }

    fn noise_members(n: usize, k: usize, s: &mut u64) -> Vec<Vec<f64>> {
        (0..k).map(|_| (0..n).map(|_| lcg(s)).collect()).collect()
    }

    #[test]
    fn noise_members_rejected_accuracy() {
        for seed in [1u64, 2, 3] {
            let mut s = seed * 7919;
            let n = 500;
            let (y, _) = binary(n, &mut s);
            let preds = noise_members(n, 20, &mut s);
            let folds = blend_folds(&y, None, false, crate::bank::BLEND_FOLDS, 1, seed);
            let ob = oof_blend(&input(Threshold, "accuracy", Direction::Max, 1, &y, &preds, &folds, true, seed)).unwrap();
            assert!(!ob.check.accept, "seed {seed}: noise accepted: {}", ob.check.detail);
        }
    }

    #[test]
    fn noise_members_rejected_f1() {
        for seed in [1u64, 2, 3] {
            let mut s = seed * 104729;
            let n = 500;
            let (y, _) = binary(n, &mut s);
            let preds = noise_members(n, 20, &mut s);
            let folds = blend_folds(&y, None, false, crate::bank::BLEND_FOLDS, 1, seed);
            let ob = oof_blend(&input(Threshold, "f1", Direction::Max, 1, &y, &preds, &folds, true, seed)).unwrap();
            assert!(!ob.check.accept, "seed {seed}: noise accepted: {}", ob.check.detail);
        }
    }

    /// On logloss, averaging pure-noise probabilities is a real gain (it hedges toward the
    /// prior), so "noise" here is 19 noise members next to one member that is the true
    /// conditional distribution (labels are drawn from it): any mixture is worse in expectation,
    /// and an in-sample hill climb that adds noise must not pass out of fold.
    #[test]
    fn noise_members_rejected_mc_logloss() {
        for seed in [1u64, 2, 3] {
            let mut s = seed * 31337;
            let (n, k) = (600, 3);
            let truth: Vec<f64> = (0..n)
                .flat_map(|_| {
                    let e: Vec<f64> = (0..k).map(|_| (1.5 * gauss(&mut s)).exp()).collect();
                    let t: f64 = e.iter().sum();
                    e.into_iter().map(move |v| v / t)
                })
                .collect();
            let y: Vec<f64> = (0..n)
                .map(|i| {
                    let u = lcg(&mut s);
                    let row = &truth[i * k..(i + 1) * k];
                    let mut acc = 0.0;
                    (0..k).find(|&c| {
                        acc += row[c];
                        u < acc
                    })
                    .unwrap_or(k - 1) as f64
                })
                .collect();
            let mut preds: Vec<Vec<f64>> = vec![truth];
            preds.extend((0..19).map(|_| renorm(&(0..n * k).map(|_| lcg(&mut s) + 0.05).collect::<Vec<f64>>(), k)));
            let folds = blend_folds(&y, None, false, crate::bank::BLEND_FOLDS, 1, seed);
            let ob = oof_blend(&input(Prob, "logloss", Direction::Min, k, &y, &preds, &folds, true, seed)).unwrap();
            assert!(!ob.check.accept, "seed {seed}: noise accepted: {}", ob.check.detail);
        }
    }

    /// Two members with independent errors around a shared multiclass signal: their average
    /// beats either one on multiclass logloss, out of fold.
    #[test]
    fn multiclass_blend_accepts_independent_errors() {
        let mut s = 5u64;
        let (n, k) = (900, 3);
        let y: Vec<f64> = (0..n).map(|_| ((lcg(&mut s) * k as f64) as usize).min(k - 1) as f64).collect();
        let member = |s: &mut u64| -> Vec<f64> {
            let mut z = vec![];
            for i in 0..n {
                let logits: Vec<f64> = (0..k).map(|c| if c as f64 == y[i] { 1.0 } else { 0.0 } + 1.2 * gauss(s)).collect();
                let e: Vec<f64> = logits.iter().map(|v| v.exp()).collect();
                let t: f64 = e.iter().sum();
                z.extend(e.iter().map(|v| v / t));
            }
            z
        };
        let preds = vec![member(&mut s), member(&mut s), member(&mut s)];
        let folds = blend_folds(&y, None, false, crate::bank::BLEND_FOLDS, 1, 3);
        let ob = oof_blend(&input(Prob, "logloss", Direction::Min, k, &y, &preds, &folds, false, 3)).unwrap();
        assert!(ob.check.accept && ob.score < ob.single_score, "{} ({} vs {})", ob.check.detail, ob.score, ob.single_score);
        // Multiclass accuracy from probabilities: argmax of the average.
        let ob = oof_blend(&input(Argmax, "accuracy", Direction::Max, k, &y, &preds, &folds, false, 3)).unwrap();
        assert!(ob.score > ob.single_score, "{} vs {}", ob.score, ob.single_score);
        assert!(ob.oof.iter().all(|c| *c == 0.0 || *c == 1.0 || *c == 2.0));
    }

    /// Accuracy/F1 with independent members: averaging logits then thresholding out of fold
    /// beats the best single member thresholded out of fold.
    #[test]
    fn threshold_blend_accepts_real_gain() {
        for metric in ["accuracy", "f1"] {
            let mut s = 17u64;
            let n = 3000;
            let (y, sig) = binary(n, &mut s);
            let preds: Vec<Vec<f64>> = (0..3).map(|_| sig.iter().map(|v| sigmoid(1.5 * (v + 1.0 * gauss(&mut s)))).collect()).collect();
            let folds = blend_folds(&y, None, false, crate::bank::BLEND_FOLDS, 1, 9);
            let ob = oof_blend(&input(Threshold, metric, Direction::Max, 1, &y, &preds, &folds, false, 9)).unwrap();
            assert!(ob.check.accept, "{metric}: {}", ob.check.detail);
            assert!(ob.oof.iter().all(|v| *v == 0.0 || *v == 1.0));
            let (f, t) = fit_full(&input(Threshold, metric, Direction::Max, 1, &y, &preds, &folds, false, 9), ob.method, None).unwrap();
            assert!(f.used().len() >= 2 && (0.0..1.0).contains(&t));
        }
    }

    /// A member that is perfect on one fold's rows only: tuning the threshold in sample would
    /// reward it; out of fold, its threshold comes from rows where it is noise.
    #[test]
    fn threshold_is_out_of_fold() {
        let mut s = 23u64;
        let n = 1000;
        let y: Vec<f64> = (0..n).map(|_| (lcg(&mut s) > 0.5) as u8 as f64).collect();
        let folds = blend_folds(&y, None, false, 5, 1, 4);
        // On fold 0 the probabilities are 0.9 (positive) and 0.899 (negative), so only a
        // threshold in (0.899, 0.9] separates them; elsewhere uniform noise.
        let p: Vec<f64> = (0..n).map(|i| if folds[0][i] == 0 { if y[i] == 1.0 { 0.9 } else { 0.899 } } else { lcg(&mut s) }).collect();
        let all: Vec<usize> = (0..n).collect();
        let fold0: Vec<usize> = all.iter().copied().filter(|&i| folds[0][i] == 0).collect();
        // In sample on fold 0, the tuned threshold is perfect there.
        let t0 = tune_threshold("accuracy", &y, &p, &fold0);
        let acc0 = fold0.iter().filter(|&&i| ((p[i] >= t0) as u8 as f64) == y[i]).count() as f64 / fold0.len() as f64;
        assert!(acc0 > 0.99, "{acc0}");
        // Out of fold, fold 0's threshold is fitted on the noise folds: no reward.
        let preds = vec![p.clone()];
        let ob = oof_blend(&input(Threshold, "accuracy", Direction::Max, 1, &y, &preds, &folds, false, 4)).unwrap();
        let oof0 = fold0.iter().filter(|&&i| ob.single_oof[i] == y[i]).count() as f64 / fold0.len() as f64;
        assert!(oof0 < 0.75, "fold 0 out-of-fold accuracy {oof0}");
        // One member: the check compares it with itself and cannot accept.
        assert!(!ob.check.accept);
    }

    /// The single model gets an out-of-fold threshold too: a miscalibrated member whose labels
    /// at 0.5 are poor is not beaten by a "blend" that only moves the threshold.
    #[test]
    fn threshold_gain_alone_is_not_blend_gain() {
        let mut s = 29u64;
        let n = 2000;
        let (y, sig) = binary(n, &mut s);
        // One good but miscalibrated member (shifted logits) and 5 noise members.
        let mut preds: Vec<Vec<f64>> = vec![sig.iter().map(|v| sigmoid(2.0 * v - 2.5)).collect()];
        preds.extend(noise_members(n, 5, &mut s));
        let folds = blend_folds(&y, None, false, 5, 1, 2);
        let ob = oof_blend(&input(Threshold, "accuracy", Direction::Max, 1, &y, &preds, &folds, false, 2)).unwrap();
        let at_half = score_all("accuracy", 1, &y, &preds[0].iter().map(|v| (*v >= 0.5) as u8 as f64).collect::<Vec<_>>()).unwrap();
        assert_eq!(ob.best_single, 0);
        assert!(ob.single_score > at_half + 0.03, "thresholded single {} vs at 0.5 {}", ob.single_score, at_half);
        assert!(!ob.check.accept, "{}", ob.check.detail);
    }

    #[test]
    fn logit_blend_beats_linear_on_fixture() {
        // Members with independent evidence: the logit average is monotone in the true logit
        // and keeps one member's confidence; on logloss it beats the probability average.
        let mut s = 41u64;
        let n = 2000;
        // y depends on two independent pieces of evidence; each member sees one of them (its
        // logit is that piece), so the true logit is their sum.
        let e: Vec<(f64, f64)> = (0..n).map(|_| (1.5 * gauss(&mut s), 1.5 * gauss(&mut s))).collect();
        let y: Vec<f64> = e.iter().map(|(a, b)| (lcg(&mut s) < sigmoid(a + b)) as u8 as f64).collect();
        let preds: Vec<Vec<f64>> = vec![e.iter().map(|x| sigmoid(x.0)).collect(), e.iter().map(|x| sigmoid(x.1)).collect()];
        let lin: Vec<f64> = (0..n).map(|i| (preds[0][i] + preds[1][i]) / 2.0).collect();
        let lg: Vec<f64> = (0..n).map(|i| sigmoid((logit(preds[0][i]) + logit(preds[1][i])) / 2.0)).collect();
        let (a, b) = (score_all("logloss", 1, &y, &lin).unwrap(), score_all("logloss", 1, &y, &lg).unwrap());
        assert!(b < a, "logit {b} vs linear {a}");
        let folds = blend_folds(&y, None, false, 5, 1, 1);
        let ob = oof_blend(&input(Logit, "logloss", Direction::Min, 1, &y, &preds, &folds, false, 1)).unwrap();
        assert!(ob.score < ob.single_score);
    }

    /// The stacker replaces the blend only when it beats it out of fold. One member is the
    /// conditional mean (y = m + noise) and two are noise: the blend takes that member, which is
    /// already the best linear predictor, so the stacker only adds estimation noise and it stays
    /// a blend; trying the stacker raised the bar.
    #[test]
    fn stacker_needs_to_beat_blend() {
        let mut s = 53u64;
        let n = 1500;
        let m: Vec<f64> = (0..n).map(|_| gauss(&mut s) * 3.0).collect();
        let y0: Vec<f64> = m.iter().map(|v| v + gauss(&mut s)).collect();
        let near: Vec<Vec<f64>> = vec![m.clone(), (0..n).map(|_| gauss(&mut s)).collect(), (0..n).map(|_| gauss(&mut s)).collect()];
        let folds = blend_folds(&y0, None, false, 5, 1, 1);
        let ob = oof_blend(&input(Linear, "rmse", Direction::Min, 1, &y0, &near, &folds, true, 1)).unwrap();
        assert!(ob.stack_tried);
        assert_eq!(ob.method, Method::Blend, "{:?}", ob.notes);
        assert!(ob.check.detail.contains("need P>=0.83"), "{}", ob.check.detail);
        // Members with a scale error the blend can't fix (all shrunk): the stacker's
        // coefficients can, and it wins.
        let y: Vec<f64> = (0..n).map(|_| gauss(&mut s) * 3.0).collect();
        let preds: Vec<Vec<f64>> = (0..3).map(|_| y.iter().map(|v| v + 2.0 * gauss(&mut s)).collect()).collect();
        let shrunk: Vec<Vec<f64>> = preds.iter().map(|p| p.iter().map(|v| v * 0.4).collect()).collect();
        let ob = oof_blend(&input(Linear, "rmse", Direction::Min, 1, &y, &shrunk, &folds, true, 1)).unwrap();
        assert_eq!(ob.method, Method::Stack, "{:?}", ob.notes);
        assert!(ob.check.accept, "{}", ob.check.detail);
        let (f, _) = fit_full(&input(Linear, "rmse", Direction::Min, 1, &y, &shrunk, &folds, true, 1), Method::Stack, None).unwrap();
        match f {
            Fitted::Stack { coef, .. } => assert!(coef.iter().all(|c| *c >= 0.0) && coef.iter().sum::<f64>() > 1.5, "{coef:?}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn tune_threshold_finds_the_separating_point() {
        let y = vec![0.0, 0.0, 0.0, 1.0, 1.0, 1.0];
        let q = vec![0.1, 0.2, 0.3, 0.35, 0.6, 0.9];
        let rows: Vec<usize> = (0..6).collect();
        let t = tune_threshold("accuracy", &y, &q, &rows);
        assert!(t > 0.3 && t <= 0.35, "{t}");
        // Ties prefer 0.5.
        let y2 = vec![0.0, 1.0];
        let q2 = vec![0.2, 0.8];
        assert_eq!(tune_threshold("accuracy", &y2, &q2, &[0, 1]), 0.5);
    }

    #[test]
    fn blend_kind_by_metric_and_task() {
        let c = |m: &str, t: Task, n: usize| Comp { metric: m.into(), task: t, target_cols: (0..n).map(|i| format!("t{i}")).collect(), ..Default::default() };
        assert_eq!(blend_kind(&c("rmse", Task::Regression, 1)), Some(Linear));
        assert_eq!(blend_kind(&c("mcrmse", Task::Regression, 3)), Some(Linear));
        assert_eq!(blend_kind(&c("logloss", Task::Binary, 1)), Some(Logit));
        assert_eq!(blend_kind(&c("logloss", Task::Multiclass, 1)), Some(Prob));
        assert_eq!(blend_kind(&c("auc", Task::Binary, 1)), Some(Rank));
        assert_eq!(blend_kind(&c("accuracy", Task::Binary, 1)), Some(Threshold));
        assert_eq!(blend_kind(&c("f1", Task::Binary, 1)), Some(Threshold));
        assert_eq!(blend_kind(&c("accuracy", Task::Multiclass, 1)), Some(Argmax));
        assert_eq!(blend_kind(&c("f1", Task::Multiclass, 1)), None);
        assert_eq!(blend_kind(&Comp { scorer: ScorerType::Adapter, ..c("rmse", Task::Regression, 1) }), None);
    }

    #[test]
    fn auc_rank_blend_rejects_pure_noise() {
        for seed in [1u64, 2, 3] {
            let mut s = seed * 7919;
            let n = 500;
            let y: Vec<f64> = (0..n).map(|_| (lcg(&mut s) > 0.5) as u8 as f64).collect();
            let preds = noise_members(n, 20, &mut s);
            let folds = blend_folds(&y, None, false, 5, 1, seed);
            let ob = oof_blend(&input(Rank, "auc", Direction::Max, 1, &y, &preds, &folds, true, seed)).unwrap();
            assert!(!ob.check.accept, "seed {seed}: {}", ob.check.detail);
            // Blocks and repeated small holdouts too.
            let keyed: Vec<(String, Vec<usize>)> = (0..n / 10).map(|g| (format!("g{g}"), (g * 10..g * 10 + 10).collect())).collect();
            let bf = blend_folds(&y, Some(&keyed), false, 5, 1, seed);
            let boot: Vec<Vec<usize>> = keyed.iter().map(|(_, r)| r.clone()).collect();
            let mut inp = input(Rank, "auc", Direction::Max, 1, &y, &preds, &bf, false, seed);
            inp.boot = Some(&boot);
            assert!(!oof_blend(&inp).unwrap().check.accept);
            let (ys, ps): (Vec<f64>, Vec<Vec<f64>>) = (y[..150].to_vec(), preds.iter().map(|p| p[..150].to_vec()).collect());
            let sf = blend_folds(&ys, None, false, 5, crate::bank::BLEND_REPS, seed);
            assert!(!oof_blend(&input(Rank, "auc", Direction::Max, 1, &ys, &ps, &sf, false, seed)).unwrap().check.accept);
        }
    }

    #[test]
    fn regression_blend_accepts_independent_errors_and_mcrmse_shares_weights() {
        let mut s = 11u64;
        let n = 600;
        let y: Vec<f64> = (0..n).map(|_| lcg(&mut s) * 10.0).collect();
        let preds: Vec<Vec<f64>> = (0..3).map(|_| y.iter().map(|v| v + (lcg(&mut s) - 0.5) * 5.0).collect()).collect();
        let folds = blend_folds(&y, None, false, 5, 1, 5);
        let ob = oof_blend(&input(Linear, "rmse", Direction::Min, 1, &y, &preds, &folds, false, 5)).unwrap();
        assert!(ob.check.accept && ob.score < ob.single_score * 0.9, "{}", ob.check.detail);
        // Two targets, n×2 interleaved.
        let y2: Vec<f64> = (0..n * 2).map(|_| lcg(&mut s) * 10.0).collect();
        let p2: Vec<Vec<f64>> = (0..3).map(|_| y2.iter().map(|v| v + (lcg(&mut s) - 0.5) * 5.0).collect()).collect();
        let strat: Vec<f64> = (0..n).map(|i| y2[i * 2]).collect();
        let f2 = blend_folds(&strat, None, false, 5, 1, 5);
        let ob = oof_blend(&input(Linear, "mcrmse", Direction::Min, 2, &y2, &p2, &f2, true, 5)).unwrap();
        assert!(ob.check.accept && !ob.stack_tried, "{}", ob.check.detail);
        assert_eq!(ob.oof.len(), n * 2);
    }
}
