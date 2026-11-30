//! Local spot re-scoring (architecture §8.2 step 3): an independent Rust implementation of the
//! metrics, run on the downloaded holdout predictions against the harness-only holdout labels.

use anyhow::{bail, Context, Result};
use std::collections::HashMap;
use std::path::Path;

/// Minimal CSV reader for simple numeric/label files (no quoted commas expected in these files).
pub(crate) fn read_csv(path: &Path) -> Result<(Vec<String>, Vec<Vec<String>>)> {
    let s = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    let mut lines = s.lines().filter(|l| !l.trim().is_empty());
    let header: Vec<String> = lines
        .next()
        .context("empty csv")?
        .split(',')
        .map(|h| h.trim().trim_matches('"').to_string())
        .collect();
    let rows = lines
        .map(|l| l.split(',').map(|c| c.trim().trim_matches('"').to_string()).collect())
        .collect();
    Ok((header, rows))
}

pub(crate) fn col(header: &[String], name: &str) -> Result<usize> {
    header.iter().position(|h| h == name).with_context(|| format!("column '{name}' missing"))
}

/// Canonical id key: "3" and "3.0" match.
pub(crate) fn id_key(s: &str) -> String {
    match s.parse::<f64>() {
        Ok(f) if f.fract() == 0.0 && f.abs() < 1e15 => format!("{}", f as i64),
        _ => s.to_string(),
    }
}

pub(crate) fn num(s: &str) -> Result<f64> {
    match s.to_ascii_lowercase().as_str() {
        "true" => Ok(1.0),
        "false" => Ok(0.0),
        _ => s.parse::<f64>().with_context(|| format!("not a number: '{s}'")),
    }
}

/// Re-score `preds_csv` (id + one column per target) against `labels_csv` (id + targets).
/// Multi-target scores are the mean over targets.
pub fn rescore(metric: &str, id_col: &str, targets: &[String], preds_csv: &Path, labels_csv: &Path) -> Result<f64> {
    let (ph, prows) = read_csv(preds_csv)?;
    let (lh, lrows) = read_csv(labels_csv)?;
    let pid = col(&ph, id_col)?;
    let lid = col(&lh, id_col)?;
    let mut total = 0.0;
    for t in targets {
        let pc = col(&ph, t)?;
        let lc = col(&lh, t)?;
        let labels: HashMap<String, String> = lrows.iter().map(|r| (id_key(&r[lid]), r[lc].clone())).collect();
        let mut y = vec![];
        let mut p = vec![];
        for r in &prows {
            let k = id_key(&r[pid]);
            let Some(l) = labels.get(&k) else { continue };
            y.push(l.clone());
            p.push(r[pc].clone());
        }
        if y.len() != labels.len() {
            bail!("{} predictions for {} holdout rows", y.len(), labels.len());
        }
        total += score_one(metric, &y, &p)?;
    }
    Ok(total / targets.len() as f64)
}

/// The holdout score of a run under label isolation, where the harness is the only scorer: the
/// same metrics as the kernel's score cell (`kit/score_cell.py`), including multiclass logloss
/// (one probability column per class, rows normalised) and binary metrics on string labels (the
/// larger label is positive). `subset`: the predictions may cover part of the holdout (smoke).
/// Prediction rows whose id the labels don't hold are skipped (vault rows, `vault.rs`); every
/// label id must still be predicted unless `subset`.
pub fn score_holdout(metric: &str, id_col: &str, targets: &[String], preds_csv: &Path, labels_csv: &Path, subset: bool) -> Result<f64> {
    let (ph, prows) = read_csv(preds_csv)?;
    let (lh, lrows) = read_csv(labels_csv)?;
    let pid = col(&ph, id_col)?;
    let lid = col(&lh, id_col)?;
    if prows.is_empty() {
        bail!("no holdout predictions");
    }
    let check_n = |n: usize| -> Result<()> {
        if !subset && n != lrows.len() {
            bail!("{n} predictions for {} holdout rows", lrows.len());
        }
        Ok(())
    };
    // Multiclass logloss: the prediction columns are the classes.
    if metric == "logloss" && targets.len() == 1 && !ph.iter().any(|h| h == &targets[0]) {
        let lc = col(&lh, &targets[0])?;
        let labels: HashMap<String, String> = lrows.iter().map(|r| (id_key(&r[lid]), id_key(&r[lc]))).collect();
        let classes: Vec<(usize, String)> = ph.iter().enumerate().filter(|(i, _)| *i != pid).map(|(i, h)| (i, id_key(h))).collect();
        let eps = 1e-15;
        let mut total = 0.0;
        let mut matched = 0usize;
        for r in &prows {
            let k = id_key(&r[pid]);
            let Some(y) = labels.get(&k) else { continue };
            matched += 1;
            let q: Vec<f64> = classes.iter().map(|(i, _)| num(&r[*i]).map(|v| v.clamp(eps, 1.0 - eps))).collect::<Result<_>>()?;
            let sum: f64 = q.iter().sum();
            let j = classes.iter().position(|(_, c)| c == y).with_context(|| format!("label '{y}' has no prediction column"))?;
            total += -(q[j] / sum).ln();
        }
        check_n(matched)?;
        if matched == 0 {
            bail!("no prediction matches a holdout label");
        }
        return Ok(total / matched as f64);
    }
    let one = if metric == "mcrmse" { "rmse" } else { metric };
    let mut total = 0.0;
    for t in targets {
        let pc = col(&ph, t)?;
        let lc = col(&lh, t)?;
        let labels: HashMap<String, String> = lrows.iter().map(|r| (id_key(&r[lid]), r[lc].clone())).collect();
        let mut y = vec![];
        let mut p = vec![];
        for r in &prows {
            let k = id_key(&r[pid]);
            let Some(l) = labels.get(&k) else { continue };
            y.push(l.clone());
            p.push(r[pc].clone());
        }
        check_n(y.len())?;
        // Binary metrics on string labels: the larger label is positive, as in the kernel.
        if matches!(one, "auc" | "logloss" | "f1") && y.iter().any(|v| num(&norm_bool(v)).is_err()) {
            let mut u: Vec<String> = lrows.iter().map(|r| r[lc].clone()).collect();
            u.sort();
            u.dedup();
            if u.len() != 2 {
                bail!("binary metric needs 2 classes in holdout labels, got {}", u.len());
            }
            let pos = u[1].clone();
            let map = |v: &String| if *v == pos { "1".to_string() } else if num(&norm_bool(v)).is_ok() { v.clone() } else { "0".to_string() };
            y = y.iter().map(map).collect();
            if one == "f1" {
                p = p.iter().map(map).collect();
            }
        }
        total += score_one(one, &y, &p)?;
    }
    Ok(total / targets.len() as f64)
}

/// Boolean labels as numbers, like the kit's Python scorer: "True"/"False" (any case) → 1/0,
/// so a `True`/`False` label column matches 0/1 predictions.
pub fn norm_bool(v: &str) -> String {
    let t = v.trim();
    if t.eq_ignore_ascii_case("true") {
        "1".into()
    } else if t.eq_ignore_ascii_case("false") {
        "0".into()
    } else {
        t.to_string()
    }
}

pub fn score_one(metric: &str, y: &[String], p: &[String]) -> Result<f64> {
    let y: Vec<String> = y.iter().map(|v| norm_bool(v)).collect();
    let p: Vec<String> = p.iter().map(|v| norm_bool(v)).collect();
    let (y, p) = (y.as_slice(), p.as_slice());
    let n = y.len() as f64;
    if y.is_empty() {
        bail!("no rows");
    }
    match metric {
        "accuracy" => {
            let hits = y
                .iter()
                .zip(p)
                .filter(|(a, b)| match (a.parse::<f64>(), b.parse::<f64>()) {
                    (Ok(x), Ok(z)) => (x - z).abs() < 1e-9,
                    _ => a.eq_ignore_ascii_case(b),
                })
                .count();
            Ok(hits as f64 / n)
        }
        "rmse" | "mae" | "rmsle" => {
            let yv: Vec<f64> = y.iter().map(|s| num(s)).collect::<Result<_>>()?;
            let pv: Vec<f64> = p.iter().map(|s| num(s)).collect::<Result<_>>()?;
            let e: f64 = yv
                .iter()
                .zip(&pv)
                .map(|(a, b)| match metric {
                    "rmse" => (a - b).powi(2),
                    "mae" => (a - b).abs(),
                    _ => ((1.0 + b.max(0.0)).ln() - (1.0 + a.max(0.0)).ln()).powi(2),
                })
                .sum::<f64>()
                / n;
            Ok(if metric == "mae" { e } else { e.sqrt() })
        }
        "logloss" => {
            let yv: Vec<f64> = y.iter().map(|s| num(s)).collect::<Result<_>>()?;
            let pv: Vec<f64> = p.iter().map(|s| num(s)).collect::<Result<_>>()?;
            let eps = 1e-15;
            Ok(-yv
                .iter()
                .zip(&pv)
                .map(|(a, b)| {
                    let q = b.clamp(eps, 1.0 - eps);
                    a * q.ln() + (1.0 - a) * (1.0 - q).ln()
                })
                .sum::<f64>()
                / n)
        }
        "f1" => {
            let yv: Vec<f64> = y.iter().map(|s| num(s)).collect::<Result<_>>()?;
            let pv: Vec<f64> = p.iter().map(|s| num(s)).collect::<Result<_>>()?;
            let (mut tp, mut fp, mut fneg) = (0.0, 0.0, 0.0);
            for (a, b) in yv.iter().zip(&pv) {
                let (a, b) = (*a >= 0.5, *b >= 0.5);
                match (a, b) {
                    (true, true) => tp += 1.0,
                    (false, true) => fp += 1.0,
                    (true, false) => fneg += 1.0,
                    _ => {}
                }
            }
            Ok(if tp == 0.0 { 0.0 } else { 2.0 * tp / (2.0 * tp + fp + fneg) })
        }
        "auc" => {
            let yv: Vec<f64> = y.iter().map(|s| num(s)).collect::<Result<_>>()?;
            let pv: Vec<f64> = p.iter().map(|s| num(s)).collect::<Result<_>>()?;
            Ok(auc(&yv, &pv)?)
        }
        other => bail!("metric '{other}' has no local re-scorer"),
    }
}

/// Rank-based AUC with average ranks for ties.
pub(crate) fn auc(y: &[f64], p: &[f64]) -> Result<f64> {
    let mut idx: Vec<usize> = (0..p.len()).collect();
    idx.sort_by(|&a, &b| p[a].partial_cmp(&p[b]).unwrap_or(std::cmp::Ordering::Equal));
    let mut ranks = vec![0.0; p.len()];
    let mut i = 0;
    while i < idx.len() {
        let mut j = i;
        while j + 1 < idx.len() && p[idx[j + 1]] == p[idx[i]] {
            j += 1;
        }
        let r = (i + j) as f64 / 2.0 + 1.0;
        for k in i..=j {
            ranks[idx[k]] = r;
        }
        i = j + 1;
    }
    let npos = y.iter().filter(|v| **v >= 0.5).count() as f64;
    let nneg = y.len() as f64 - npos;
    if npos == 0.0 || nneg == 0.0 {
        bail!("AUC needs both classes");
    }
    let sum_pos: f64 = y.iter().zip(&ranks).filter(|(v, _)| **v >= 0.5).map(|(_, r)| r).sum();
    Ok((sum_pos - npos * (npos + 1.0) / 2.0) / (npos * nneg))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }
    #[test]
    fn metrics() {
        assert_eq!(score_one("accuracy", &s(&["1", "0", "1"]), &s(&["1.0", "1", "1"])).unwrap(), 2.0 / 3.0);
        // Boolean labels (spaceship-titanic's Transported) against 0/1 or True/False predictions.
        assert_eq!(score_one("accuracy", &s(&["True", "True", "False"]), &s(&["0", "1", "0"])).unwrap(), 2.0 / 3.0);
        assert_eq!(score_one("accuracy", &s(&["True", "false"]), &s(&["true", "False"])).unwrap(), 1.0);
        assert!((score_one("auc", &s(&["False", "False", "True", "True"]), &s(&["0.1", "0.4", "0.35", "0.8"])).unwrap() - 0.75).abs() < 1e-12);
        let a = score_one("auc", &s(&["0", "0", "1", "1"]), &s(&["0.1", "0.4", "0.35", "0.8"])).unwrap();
        assert!((a - 0.75).abs() < 1e-12);
        let r = score_one("rmse", &s(&["1", "2"]), &s(&["1", "4"])).unwrap();
        assert!((r - 2f64.sqrt()).abs() < 1e-12);
    }
    #[test]
    fn files() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("p.csv");
        let l = d.path().join("l.csv");
        std::fs::write(&p, "PassengerId,Survived\n1,1\n2,0\n3.0,1\n").unwrap();
        std::fs::write(&l, "PassengerId,Survived\n3,1\n1,1\n2,1\n").unwrap();
        let v = rescore("accuracy", "PassengerId", &["Survived".into()], &p, &l).unwrap();
        assert!((v - 2.0 / 3.0).abs() < 1e-12);
    }
}
