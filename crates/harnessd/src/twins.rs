//! Prediction twins and blend value (docs/m1-s3.md "Prediction twins", "Minor-gain trap").
//!
//! **Twins (the hard gate, IdeasOnly).** For each scored candidate the harness compares its test
//! predictions (`submission.csv`) with every stored public submission (corpus.rs): Spearman rank
//! correlation for probabilities and regression, label agreement for class labels. Renaming or
//! paraphrasing code doesn't change predictions, so this can't be dodged.
//! - ≥ `TWIN` → public twin: banked with a flag, but never promoted, never a parent, never
//!   LB-probed, never blended or picked as a final.
//! - `NEAR` ..`TWIN` → flagged in the card and the auditor brief.
//!
//! **Blend value.** A fixed 50/50 average of the candidate's and the champion's holdout
//! predictions (rank average for AUC, plain mean for the other blendable metrics, where ranks
//! would destroy calibration), scored against the champion with the paired bootstrap; it has
//! blend value at P(better) ≥ `accept::MIN_P_BETTER`. Weights are never fitted on the holdout.

use crate::accept;
use crate::bank::{blendable, pearson, ranks};
use crate::model::*;
use crate::paths::Ws;
use crate::rescore::{col, id_key, read_csv};
use anyhow::{bail, Result};
use std::collections::HashMap;
use std::path::Path;

pub const TWIN: f64 = 0.995;
pub const NEAR: f64 = 0.98;
/// Share of the candidate's ids a public submission must cover to be compared.
const MIN_OVERLAP: f64 = 0.9;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Measure {
    Rank,
    Agreement,
}

impl Measure {
    pub fn name(self) -> &'static str {
        match self {
            Measure::Rank => "rank",
            Measure::Agreement => "agreement",
        }
    }
}

/// Class-label metrics compare by agreement, everything else by rank correlation.
pub fn measure_for(comp: &Comp) -> Measure {
    match comp.metric.as_str() {
        "accuracy" | "f1" | "macro_f1" | "micro_f1" | "map@3" | "qwk" | "kappa" => Measure::Agreement,
        _ if comp.task == Task::Multiclass && !matches!(comp.metric.as_str(), "logloss" | "mlogloss" | "auc") => Measure::Agreement,
        _ => Measure::Rank,
    }
}

pub fn classify(sim: f64) -> &'static str {
    if sim >= TWIN {
        "twin"
    } else if sim >= NEAR {
        "near"
    } else {
        "clear"
    }
}

/// Spearman correlation. Pure.
pub fn spearman(a: &[f64], b: &[f64]) -> f64 {
    pearson(&ranks(a), &ranks(b))
}

/// Share of equal labels (numbers compared numerically, text case-insensitively). Pure.
pub fn agreement(a: &[String], b: &[String]) -> f64 {
    if a.is_empty() {
        return 0.0;
    }
    let eq = a
        .iter()
        .zip(b)
        .filter(|(x, y)| {
            // True/False and 1/0 are the same prediction (public files mix both).
            let (x, y) = (crate::rescore::norm_bool(x), crate::rescore::norm_bool(y));
            match (x.parse::<f64>(), y.parse::<f64>()) {
                (Ok(p), Ok(q)) => (p - q).abs() < 1e-9,
                _ => x.eq_ignore_ascii_case(&y),
            }
        })
        .count();
    eq as f64 / a.len() as f64
}

/// Column values keyed by id.
fn by_id(path: &Path, id_col: &str, target: &str) -> Result<HashMap<String, String>> {
    let (h, rows) = read_csv(path)?;
    let (ic, tc) = (col(&h, id_col)?, col(&h, target)?);
    Ok(rows.iter().filter(|r| r.len() > ic.max(tc)).map(|r| (id_key(&r[ic]), r[tc].clone())).collect())
}

/// Similarity of two prediction files over the targets (mean over targets).
pub fn similarity(a: &Path, b: &Path, id_col: &str, targets: &[String], m: Measure) -> Result<f64> {
    if targets.is_empty() {
        bail!("no targets");
    }
    let mut tot = 0.0;
    for t in targets {
        let pa = by_id(a, id_col, t)?;
        let pb = by_id(b, id_col, t)?;
        let ids: Vec<&String> = pa.keys().filter(|k| pb.contains_key(*k)).collect();
        if pa.is_empty() || (ids.len() as f64) < MIN_OVERLAP * pa.len() as f64 {
            bail!("id sets differ ({} of {} ids shared)", ids.len(), pa.len());
        }
        let va: Vec<String> = ids.iter().map(|k| pa[*k].clone()).collect();
        let vb: Vec<String> = ids.iter().map(|k| pb[*k].clone()).collect();
        let nums = |v: &[String]| v.iter().map(|s| s.trim().parse::<f64>()).collect::<std::result::Result<Vec<f64>, _>>().ok();
        tot += match (m, nums(&va), nums(&vb)) {
            (Measure::Rank, Some(x), Some(y)) => spearman(&x, &y),
            _ => agreement(&va, &vb),
        };
    }
    Ok(tot / targets.len() as f64)
}

/// Compare a candidate's test predictions with every stored public submission.
pub fn check_public(ws: &Ws, comp: &Comp, cand_test: &Path) -> Result<Option<TwinCheck>> {
    if !cand_test.exists() {
        return Ok(None);
    }
    let m = measure_for(comp);
    let mut best: Option<TwinCheck> = None;
    for (e, p) in crate::corpus::submissions(ws)? {
        let Ok(s) = similarity(cand_test, &p, &comp.id_col, &comp.target_cols, m) else { continue };
        if !s.is_finite() {
            continue;
        }
        if best.as_ref().map(|b| s > b.sim).unwrap_or(true) {
            best = Some(TwinCheck { sim: s, kref: e.kref.clone(), measure: m.name().into(), class: classify(s).into() });
        }
    }
    Ok(best)
}

/// Is `exp` a public twin (from its analysis row)?
pub fn is_twin(ws: &Ws, exp: &str) -> bool {
    crate::family::analysis_of(ws, exp).ok().flatten().and_then(|a| a.twin).map(|t| t.class == "twin").unwrap_or(false)
}

/// Fixed 50/50 blend of candidate and champion holdout predictions, written to `out`. Pure I/O.
fn write_blend(metric: &str, id_col: &str, target: &str, cand: &Path, champ: &Path, labels: &Path, out: &Path) -> Result<()> {
    let (lh, lrows) = read_csv(labels)?;
    let lc = col(&lh, id_col)?;
    let ids: Vec<String> = lrows.iter().map(|r| r[lc].clone()).collect();
    let pa = by_id(cand, id_col, target)?;
    let pb = by_id(champ, id_col, target)?;
    let get = |m: &HashMap<String, String>, what: &str| -> Result<Vec<f64>> {
        ids.iter()
            .map(|i| m.get(&id_key(i)).and_then(|v| v.trim().parse::<f64>().ok()).ok_or_else(|| anyhow::anyhow!("{what}: missing or non-numeric id {i}")))
            .collect()
    };
    let (mut a, mut b) = (get(&pa, "candidate")?, get(&pb, "champion")?);
    if metric == "auc" {
        a = ranks(&a);
        b = ranks(&b);
    }
    let mut s = format!("{id_col},{target}\n");
    for (i, id) in ids.iter().enumerate() {
        s.push_str(&format!("{id},{}\n", (a[i] + b[i]) / 2.0));
    }
    std::fs::write(out, s)?;
    Ok(())
}

/// Blend value of a candidate against the champion (None when the metric can't be averaged).
pub fn blend_value(comp: &Comp, cand: &Path, champ: &Path, labels: &Path, scratch: &Path) -> Result<Option<accept::Acceptance>> {
    if comp.target_cols.len() != 1 || !blendable(&comp.metric) || comp.scorer != ScorerType::Holdout {
        return Ok(None);
    }
    let t = &comp.target_cols[0];
    std::fs::create_dir_all(scratch)?;
    let out = scratch.join("hk_blend_value_preds.csv");
    write_blend(&comp.metric, &comp.id_col, t, cand, champ, labels, &out)?;
    let a = accept::paired_bootstrap(&comp.metric, &comp.id_col, &comp.target_cols, &out, champ, labels, comp.direction, 0.0, accept::MIN_P_BETTER, accept::BOOTSTRAP_B, comp.seed)?;
    Ok(Some(a))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn lcg(s: &mut u64) -> f64 {
        *s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((*s >> 33) as f64) / (1u64 << 31) as f64
    }

    pub fn write(p: &Path, id: &str, t: &str, rows: &[(String, String)]) {
        let body: Vec<String> = rows.iter().map(|(a, b)| format!("{a},{b}")).collect();
        std::fs::write(p, format!("{id},{t}\n{}\n", body.join("\n"))).unwrap();
    }

    #[test]
    fn twin_correlation_and_thresholds() {
        let d = tempfile::tempdir().unwrap();
        let mut s = 3u64;
        let base: Vec<f64> = (0..2000).map(|_| lcg(&mut s)).collect();
        let rows = |v: &[f64]| v.iter().enumerate().map(|(i, x)| (format!("{i}"), format!("{x}"))).collect::<Vec<_>>();
        let a = d.path().join("a.csv");
        write(&a, "id", "p", &rows(&base));
        // Monotone transform + tiny noise: rank twin. Order of rows must not matter.
        let mut tw: Vec<(String, String)> = base.iter().enumerate().map(|(i, x)| (format!("{i}"), format!("{}", (x * 3.0).exp() + lcg(&mut s) * 1e-4))).collect();
        tw.reverse();
        let b = d.path().join("b.csv");
        write(&b, "id", "p", &tw);
        let t = vec!["p".to_string()];
        let sim = similarity(&a, &b, "id", &t, Measure::Rank).unwrap();
        assert!(sim >= TWIN, "{sim}");
        assert_eq!(classify(sim), "twin");
        // Moderate noise: near band. Heavy noise: clear.
        let near: Vec<f64> = base.iter().map(|x| x + (lcg(&mut s) - 0.5) * 0.12).collect();
        let c = d.path().join("c.csv");
        write(&c, "id", "p", &rows(&near));
        let sim = similarity(&a, &c, "id", &t, Measure::Rank).unwrap();
        assert_eq!(classify(sim), "near", "{sim}");
        let far: Vec<f64> = base.iter().map(|x| x + (lcg(&mut s) - 0.5) * 2.0).collect();
        let e = d.path().join("e.csv");
        write(&e, "id", "p", &rows(&far));
        assert_eq!(classify(similarity(&a, &e, "id", &t, Measure::Rank).unwrap()), "clear");
        // Different ids: not comparable.
        let other: Vec<(String, String)> = (5000..7000).map(|i| (format!("{i}"), "0.5".into())).collect();
        let f = d.path().join("f.csv");
        write(&f, "id", "p", &other);
        assert!(similarity(&a, &f, "id", &t, Measure::Rank).is_err());
        assert!((TWIN - 0.995).abs() < 1e-12 && (NEAR - 0.98).abs() < 1e-12);
        assert_eq!(classify(0.9949), "near");
        assert_eq!(classify(0.9799), "clear");
    }

    #[test]
    fn label_agreement() {
        let d = tempfile::tempdir().unwrap();
        let a = d.path().join("a.csv");
        let b = d.path().join("b.csv");
        let n = 1000;
        write(&a, "id", "y", &(0..n).map(|i| (format!("{i}"), format!("{}", i % 2))).collect::<Vec<_>>());
        // 3 of 1000 labels differ: 0.997 agreement → twin.
        write(&b, "id", "y", &(0..n).map(|i| (format!("{i}"), format!("{}", if i < 3 { 1 - i % 2 } else { i % 2 }))).collect::<Vec<_>>());
        let sim = similarity(&a, &b, "id", &["y".to_string()], Measure::Agreement).unwrap();
        assert!((sim - 0.997).abs() < 1e-9 && classify(sim) == "twin", "{sim}");
        assert_eq!(agreement(&["Cat".into(), "1.0".into()], &["cat".into(), "1".into()]), 1.0);
        let comp = |m: &str, t: Task| Comp { metric: m.into(), task: t, ..Default::default() };
        assert_eq!(measure_for(&comp("accuracy", Task::Binary)), Measure::Agreement);
        assert_eq!(measure_for(&comp("auc", Task::Binary)), Measure::Rank);
        assert_eq!(measure_for(&comp("rmse", Task::Regression)), Measure::Rank);
    }

    #[test]
    fn blend_value_rank_average() {
        let d = tempfile::tempdir().unwrap();
        let mut s = 17u64;
        let n = 3000;
        let y: Vec<u8> = (0..n).map(|_| (lcg(&mut s) > 0.5) as u8).collect();
        let labels = d.path().join("labels.csv");
        write(&labels, "id", "t", &y.iter().enumerate().map(|(i, l)| (format!("{i}"), format!("{l}"))).collect::<Vec<_>>());
        // Two equally good models with independent errors: the 50/50 average beats either.
        let mk = |name: &str, s: &mut u64| {
            let p = d.path().join(name);
            write(&p, "id", "t", &y.iter().enumerate().map(|(i, &l)| (format!("{i}"), format!("{}", l as f64 * 0.6 + lcg(s)))).collect::<Vec<_>>());
            p
        };
        let champ = mk("champ.csv", &mut s);
        let cand = mk("cand.csv", &mut s);
        let comp = Comp { metric: "auc".into(), id_col: "id".into(), target_cols: vec!["t".into()], ..Default::default() };
        let a = blend_value(&comp, &cand, &champ, &labels, &d.path().join("bv")).unwrap().unwrap();
        assert!(a.accept && a.p_better >= 0.8, "{}", a.detail);
        // The champion with itself (a twin of the champion) has no blend value.
        let a = blend_value(&comp, &champ, &champ, &labels, &d.path().join("bv2")).unwrap().unwrap();
        assert!(!a.accept, "{}", a.detail);
        // A much weaker candidate drags the blend down: no blend value.
        let weak = d.path().join("weak.csv");
        write(&weak, "id", "t", &y.iter().map(|_| lcg(&mut s)).enumerate().map(|(i, v)| (format!("{i}"), format!("{v}"))).collect::<Vec<_>>());
        let a = blend_value(&comp, &weak, &champ, &labels, &d.path().join("bv3")).unwrap().unwrap();
        assert!(!a.accept, "{}", a.detail);
        // Accuracy (labels) can't be averaged: no blend value computed.
        let acc = Comp { metric: "accuracy".into(), ..comp.clone() };
        assert!(blend_value(&acc, &cand, &champ, &labels, &d.path().join("bv4")).unwrap().is_none());
    }
}
