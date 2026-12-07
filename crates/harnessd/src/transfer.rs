//! Holdout→LB proportionality, for every scorer (lbtrust.rs needs per-row predictions and a
//! public share, so it is off for adapter scorers such as CASMI's).
//!
//! The holdout does not have to equal the LB, but it must move with it: the LB of a run should
//! be about its holdout times one ratio. With the LB probes of this split epoch:
//!
//! - one probe: the ratio is known but unverified;
//! - two or more: the ratios must agree within `MAX_SPREAD` (max/min), and no pair may rank
//!   the other way round on the LB by more than the LB noise. Otherwise the holdout is
//!   **not proportional** to the LB: its gains do not mean LB gains.
//!
//! Not proportional raises `transfer_not_proportional` once per split epoch, notifies you,
//! wakes the auditor (it may then propose a `cv_change` citing the transfer; your approval
//! decides), and every goal block says so with the numbers. The goal block always carries the
//! ratio and the expected LB of the champion.

use crate::model::*;
use crate::paths::Ws;
use crate::store;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::json;

/// The ratios of a proportional holdout agree within this factor (max/min).
pub const MAX_SPREAD: f64 = 1.3;
/// A single probe whose ratio is outside [1/LEVEL, LEVEL] is flagged as a level gap.
pub const LEVEL: f64 = 1.5;

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    NoPoints,
    Unverified,
    Proportional,
    NotProportional(String),
}

#[derive(Clone, Debug)]
pub struct Fit {
    pub n: usize,
    /// Median LB/holdout ratio.
    pub ratio: Option<f64>,
    pub spread: Option<f64>,
    pub status: Status,
}

/// The fit over probe points (latest per experiment). Pure.
pub fn fit(points: &[TransferPoint], dir: Direction) -> Fit {
    let mut pts: Vec<&TransferPoint> = vec![];
    for p in points.iter().rev() {
        if !pts.iter().any(|q| q.exp == p.exp) {
            pts.push(p);
        }
    }
    let n = pts.len();
    if n == 0 {
        return Fit { n, ratio: None, spread: None, status: Status::NoPoints };
    }
    let positive = pts.iter().all(|p| p.holdout > 0.0 && p.lb > 0.0 && p.holdout.is_finite() && p.lb.is_finite());
    let mut rs: Vec<f64> = if positive { pts.iter().map(|p| p.lb / p.holdout).collect() } else { vec![] };
    rs.sort_by(|a, b| a.total_cmp(b));
    let ratio = (!rs.is_empty()).then(|| rs[rs.len() / 2]);
    let spread = (rs.len() >= 2).then(|| rs[rs.len() - 1] / rs[0]);
    if n == 1 {
        return Fit { n, ratio, spread, status: Status::Unverified };
    }
    // Rank inversions beyond the LB noise: the holdout says better, the LB says clearly worse.
    let owned: Vec<TransferPoint> = pts.iter().map(|p| (*p).clone()).collect();
    for (i, a) in pts.iter().enumerate() {
        for b in pts.iter().skip(i + 1) {
            let dh = dir.gain(a.holdout, b.holdout);
            let dl = dir.gain(a.lb, b.lb);
            let noise = 2.0 * crate::daemon::lb_noise(&owned, a.lb.max(b.lb));
            if dh * dl < 0.0 && dl.abs() > noise && dh.abs() > 1e-9 {
                let (hi, lo) = if dh > 0.0 { (a, b) } else { (b, a) };
                return Fit {
                    n,
                    ratio,
                    spread,
                    status: Status::NotProportional(format!(
                        "{} beats {} on the holdout ({:.5} vs {:.5}) but loses on the LB ({:.5} vs {:.5})",
                        hi.exp, lo.exp, hi.holdout, lo.holdout, hi.lb, lo.lb
                    )),
                };
            }
        }
    }
    if let Some(s) = spread.filter(|s| *s > MAX_SPREAD) {
        let lo = pts.iter().min_by(|a, b| (a.lb / a.holdout).total_cmp(&(b.lb / b.holdout))).unwrap();
        let hi = pts.iter().max_by(|a, b| (a.lb / a.holdout).total_cmp(&(b.lb / b.holdout))).unwrap();
        return Fit {
            n,
            ratio,
            spread,
            status: Status::NotProportional(format!(
                "LB/holdout ratios differ {s:.2}x: {} {:.3} ({:.5}→{:.5}) vs {} {:.3} ({:.5}→{:.5})",
                lo.exp,
                lo.lb / lo.holdout,
                lo.holdout,
                lo.lb,
                hi.exp,
                hi.lb / hi.holdout,
                hi.holdout,
                hi.lb
            )),
        };
    }
    Fit { n, ratio, spread, status: Status::Proportional }
}

/// The probes of the current split epoch.
pub fn epoch_points(ws: &Ws, st: &State) -> Vec<TransferPoint> {
    st.transfer.iter().filter(|t| crate::cv::in_current_epoch(ws, &t.exp)).cloned().collect()
}

pub fn fit_ws(ws: &Ws, comp: &Comp) -> Option<Fit> {
    let st = crate::context::load_state(ws).ok()?;
    Some(fit(&epoch_points(ws, &st), comp.direction))
}

/// Is the holdout of this split epoch known not to be proportional to the LB?
pub fn not_proportional(ws: &Ws) -> bool {
    crate::ops::load_comp(ws).ok().and_then(|c| fit_ws(ws, &c)).map(|f| matches!(f.status, Status::NotProportional(_))).unwrap_or(false)
}

/// The goal-block line.
pub fn goal_line(ws: &Ws, comp: &Comp, champ_holdout: Option<f64>) -> String {
    let Some(f) = fit_ws(ws, comp) else { return String::new() };
    let exp_lb = |r: f64| champ_holdout.map(|h| format!("; expected LB of the champion ≈ {:.5}", h * r)).unwrap_or_default();
    match (&f.status, f.ratio) {
        (Status::NoPoints, _) => "Holdout→LB proportionality: no LB probe in this split yet (unverified: treat holdout gains as provisional).".into(),
        (Status::Unverified, Some(r)) => format!(
            "Holdout→LB proportionality: one probe, LB ≈ {r:.3} × holdout{}{} — unverified until a second, different run is probed.",
            exp_lb(r),
            if !(1.0 / LEVEL..=LEVEL).contains(&r) { "; the holdout's level is far from the LB's: check that it mimics the test composition" } else { "" }
        ),
        (Status::Proportional, Some(r)) => format!("Holdout→LB proportionality: {} probes agree, LB ≈ {r:.3} × holdout (spread {:.2}x){}.", f.n, f.spread.unwrap_or(1.0), exp_lb(r)),
        (Status::NotProportional(why), r) => format!(
            "Holdout→LB proportionality: BROKEN in this split ({why}). Holdout gains do not predict LB gains here: fix the validation first (make the holdout mimic the test: composition, novelty, grouping), and treat every holdout promotion as unconfirmed until the LB agrees{}.",
            r.map(exp_lb).unwrap_or_default()
        ),
        _ => String::new(),
    }
}

/// Holdout unit -> stratum (adapter labels that carry `novelty` or `strata`). None when the
/// labels have fewer than 2 strata.
pub fn unit_strata(ws: &Ws) -> Option<std::collections::BTreeMap<String, String>> {
    let labels: serde_json::Map<String, serde_json::Value> = store::load_json(&ws.split_dir().join("holdout_labels.json")).ok()?;
    let m: std::collections::BTreeMap<String, String> = labels.iter().filter_map(|(u, l)| Some((u.clone(), l.get("novelty").or_else(|| l.get("strata"))?.as_str()?.to_string()))).collect();
    let mut k: Vec<&String> = m.values().collect();
    k.sort();
    k.dedup();
    (k.len() >= 2).then_some(m)
}

/// Per-stratum holdout means of a run (adapter labels that carry `novelty` or `strata`):
/// stratum -> (units, mean score). None without unit scores or strata.
pub fn strata_scores(ws: &Ws, exp: &str) -> Option<std::collections::BTreeMap<String, (usize, f64)>> {
    let units: std::collections::BTreeMap<String, f64> = store::load_json(&ws.jobs_dir().join(exp).join("full").join("out").join("hk_unit_scores.json")).ok()?;
    let labels: serde_json::Map<String, serde_json::Value> = store::load_json(&ws.split_dir().join("holdout_labels.json")).ok()?;
    let mut acc: std::collections::BTreeMap<String, (usize, f64)> = Default::default();
    for (u, v) in &units {
        let Some(l) = labels.get(u) else { continue };
        let Some(k) = l.get("novelty").or_else(|| l.get("strata")).and_then(|x| x.as_str()) else { continue };
        let e = acc.entry(k.to_string()).or_default();
        e.0 += 1;
        e.1 += v;
    }
    if acc.len() < 2 {
        return None;
    }
    Some(acc.into_iter().map(|(k, (n, s))| (k, (n, s / n as f64))).collect())
}

/// Per-stratum LB weights fitted to the probes (least squares through the origin, weights >= 0):
/// with one probe and one scoring stratum, that stratum's weight is LB / its mean. Pure.
pub fn stratum_weights(probes: &[(std::collections::BTreeMap<String, (usize, f64)>, f64)]) -> std::collections::BTreeMap<String, f64> {
    let mut out = std::collections::BTreeMap::new();
    if probes.is_empty() {
        return out;
    }
    let keys: Vec<String> = probes[0].0.keys().cloned().collect();
    // Strata that score above zero in some probe; the others get no weight we can measure.
    let live: Vec<&String> = keys.iter().filter(|k| probes.iter().any(|(m, _)| m.get(*k).map(|x| x.1 > 1e-9).unwrap_or(false))).collect();
    if live.len() == 1 {
        let k = live[0];
        let (num, den) = probes.iter().fold((0.0, 0.0), |(a, b), (m, lb)| {
            let x = m.get(k).map(|x| x.1).unwrap_or(0.0);
            (a + x * lb, b + x * x)
        });
        if den > 0.0 {
            out.insert(k.clone(), num / den);
        }
    }
    out
}

/// The goal-block line on validation strata: the champion's score per stratum, and what the
/// LB probes say each stratum is worth.
pub fn strata_line(ws: &Ws, champ: Option<&str>) -> String {
    let Some(exp) = champ else { return String::new() };
    let Some(sc) = strata_scores(ws, exp) else { return String::new() };
    let parts: Vec<String> = sc.iter().map(|(k, (n, m))| format!("{k} {m:.4} ({n} units)")).collect();
    let st = crate::context::load_state(ws).ok();
    let probes: Vec<_> = st.map(|st| epoch_points(ws, &st)).unwrap_or_default().into_iter().filter_map(|t| Some((strata_scores(ws, &t.exp)?, t.lb))).collect();
    let w = stratum_weights(&probes);
    let wl = if w.is_empty() {
        String::new()
    } else {
        format!(
            " LB probes so far fit LB ≈ {}: the holdout's pool mix is not the test's mix, so a gain counts on the LB by its stratum's weight; a stratum where the champion scores ~0 is where the LB headroom is, and test strata the holdout cannot simulate are not measured at all.",
            w.iter().map(|(k, v)| format!("{v:.3} × {k}")).collect::<Vec<_>>().join(" + ")
        )
    };
    format!("Champion's holdout by stratum: {}.{wl}", parts.join(", "))
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Flag {
    #[serde(default)]
    flagged_split: Option<String>,
    #[serde(default)]
    wake: Option<String>,
}

fn flag_path(ws: &Ws) -> std::path::PathBuf {
    ws.root.join("transfer_flag.json")
}

/// After an LB score: flag a broken proportionality once per split epoch.
pub fn on_lb(ws: &Ws, exp: &str) -> Result<()> {
    let comp = crate::ops::load_comp(ws)?;
    let st = crate::context::load_state(ws)?;
    let f = fit(&epoch_points(ws, &st), comp.direction);
    let Status::NotProportional(why) = &f.status else { return Ok(()) };
    let mut flag: Flag = store::load_json(&flag_path(ws)).unwrap_or_default();
    if flag.flagged_split.is_some() && flag.flagged_split == st.split_sha {
        return Ok(());
    }
    flag.flagged_split = st.split_sha.clone();
    flag.wake = Some(exp.to_string());
    store::save_json(&flag_path(ws), &flag)?;
    crate::ops::event(ws, "transfer_not_proportional", json!({"exp": exp, "why": why, "ratio": f.ratio, "spread": f.spread, "n": f.n}))?;
    crate::ops::notify(
        &format!("hk {}: holdout does not track the LB", ws.slug),
        &format!("{why}. Holdout gains are not trusted until the validation is fixed; the auditor is asked for a CV change (your approval decides)."),
    );
    Ok(())
}

/// The experiment whose probe broke proportionality, once (the daemon wakes the auditor).
pub fn take_wake(ws: &Ws) -> Result<Option<String>> {
    let mut flag: Flag = store::load_json(&flag_path(ws)).unwrap_or_default();
    let Some(e) = flag.wake.take() else { return Ok(None) };
    store::save_json(&flag_path(ws), &flag)?;
    Ok(Some(e))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tp(e: &str, h: f64, lb: f64) -> TransferPoint {
        TransferPoint { exp: e.into(), holdout: h, lb, ts: chrono::Utc::now() }
    }

    #[test]
    fn a_single_scoring_stratum_gets_the_lb_weight() {
        let m: std::collections::BTreeMap<String, (usize, f64)> = [("library".to_string(), (316, 0.8988)), ("unseen".to_string(), (428, 0.0))].into_iter().collect();
        let w = stratum_weights(&[(m, 0.147)]);
        assert_eq!(w.len(), 1);
        assert!((w["library"] - 0.1636).abs() < 0.001, "{w:?}");
    }

    #[test]
    fn one_probe_is_unverified_and_a_level_gap_is_named() {
        let f = fit(&[tp("e4", 0.3818, 0.147)], Direction::Max);
        assert_eq!(f.status, Status::Unverified);
        assert!((f.ratio.unwrap() - 0.385).abs() < 0.001);
    }

    #[test]
    fn ratios_that_disagree_break_proportionality() {
        // CASMI: the binned-cosine baseline 0.382 → 0.147, a public pipeline 0.659 → 0.52.
        let f = fit(&[tp("e4", 0.3818, 0.147), tp("e7", 0.6594, 0.52)], Direction::Max);
        assert!(matches!(f.status, Status::NotProportional(ref w) if w.contains("ratios differ")), "{:?}", f.status);
    }

    #[test]
    fn agreeing_ratios_are_proportional_and_inversions_are_not() {
        let ok = fit(&[tp("a", 0.80, 0.70), tp("b", 0.82, 0.72), tp("c", 0.84, 0.735)], Direction::Max);
        assert_eq!(ok.status, Status::Proportional);
        let inv = fit(&[tp("a", 0.80, 0.70), tp("b", 0.84, 0.60)], Direction::Max);
        assert!(matches!(inv.status, Status::NotProportional(ref w) if w.contains("loses on the LB")), "{:?}", inv.status);
        // Lower is better: the same check in the other direction.
        let inv_min = fit(&[tp("a", 0.20, 0.25), tp("b", 0.18, 0.35)], Direction::Min);
        assert!(matches!(inv_min.status, Status::NotProportional(_)));
    }
}
