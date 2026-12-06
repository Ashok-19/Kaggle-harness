//! V2: the LB trust model (docs/adaptive-validation.md "LB trust", docs/wave2-critique.md §3).
//!
//! Work in deltas between consecutive LB probes of one split epoch, so the unknown
//! holdout→LB offset cancels. For probe k after probe j (both champions, same split):
//!
//! - ΔH = gain of k over j on the open holdout, ΔLB = gain of k over j on the public LB.
//! - σ_pub: the sd of the paired score difference of j and k when both are scored on the same
//!   `n_pub` rows (bootstrap of the open holdout at size n_pub, B = 500). That is the public
//!   LB's own sampling noise on ΔLB. σ_hold: the same at the open holdout's size.
//! - **Winner's curse.** ΔH comes from the holdout that promoted k, so it is biased up. The
//!   break test therefore never compares ΔLB with ΔH: z = ΔLB / σ_pub tests whether the LB
//!   went *down* (ΔLB < 0) while the holdout went up. The card's interval uses a shrunken ΔH
//!   (positive-part James-Stein: ΔH · max(0, 1 − σ_hold²/ΔH²)) ± 1.645 σ_Δ.
//! - **Transfer break:** two consecutive probes with ΔH > 0 and z ≤ −2.5, and the joint
//!   probability of both under no break, P(Z1 ≤ z1, Z2 ≤ z2) with the correlation ρ of the two
//!   deltas (they share probe k, so they are not independent; ρ is bootstrapped from the three
//!   runs' holdout predictions), at most `BREAK_P`. At ρ = 0 two z of −2.5 give 3.9e-5; as ρ
//!   approaches 1 the pair is no stronger than one probe (6.2e-3) and is not a break.
//!   A break raises `transfer_break`, notifies you, and wakes the auditor with the numbers;
//!   an auditor `cv_change` citing a transfer break is refused unless a break is confirmed.
//! - **Probe skip:** an automatic probe whose |ΔH| < `PROBE_MIN_Z` · σ_pub is skipped (no
//!   submission spent): the LB can't resolve it. The first probe of an epoch is never skipped.
//! - **n_pub** = round(public_share × n_test). The share is quoted at kickoff ("approximately
//!   20% of the test data") or set with `hk comp set <slug> public_share 0.2`. n_test is the
//!   probe's submission row count; code competitions use the hidden test size
//!   (`code.hidden_rows`), and without it (or without a share) the model is off: no z, no
//!   skip, no break, and the old `lb_noise` rule stays.

use crate::accept;
use crate::model::*;
use crate::paths::Ws;
use crate::store;
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;

/// Probe skip: |ΔH| below this many σ_pub can't be resolved by the public LB.
pub const PROBE_MIN_Z: f64 = 1.0;
/// Each of the two consecutive probes of a break needs z ≤ this.
pub const BREAK_Z: f64 = -2.5;
/// The joint no-break probability of the pair must be at most this.
pub const BREAK_P: f64 = 1e-3;
/// Bootstrap draws for σ_pub, σ_hold and ρ.
pub const B: usize = 500;

/// One LB probe as the trust model saw it (`lbtrust.jsonl`).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ProbeRec {
    pub exp: String,
    pub ts: chrono::DateTime<chrono::Utc>,
    #[serde(default)]
    pub split_sha: Option<String>,
    pub holdout: f64,
    pub lb: f64,
    /// The previous probe of this split epoch (None: the first, never compared).
    #[serde(default)]
    pub prev: Option<String>,
    #[serde(default)]
    pub n_pub: Option<usize>,
    #[serde(default)]
    pub d_h: Option<f64>,
    #[serde(default)]
    pub d_h_shrunk: Option<f64>,
    #[serde(default)]
    pub d_lb: Option<f64>,
    #[serde(default)]
    pub sigma_pub: Option<f64>,
    #[serde(default)]
    pub sigma_hold: Option<f64>,
    /// ΔLB / σ_pub.
    #[serde(default)]
    pub z: Option<f64>,
    /// Correlation with the previous probe's delta, and the pair's joint no-break probability.
    #[serde(default)]
    pub rho_prev: Option<f64>,
    #[serde(default)]
    pub joint_p: Option<f64>,
    #[serde(default)]
    pub break_confirmed: bool,
    /// The auditor still has to hear about this break.
    #[serde(default)]
    pub wake_pending: bool,
    #[serde(default)]
    pub note: String,
}

pub fn path(ws: &Ws) -> std::path::PathBuf {
    ws.root.join("lbtrust.jsonl")
}

/// Every probe record, the latest per exp, in first-seen order.
pub fn all(ws: &Ws) -> Vec<ProbeRec> {
    let rows: Vec<ProbeRec> = store::read_jsonl(&path(ws)).unwrap_or_default();
    let mut order: Vec<String> = vec![];
    let mut m = std::collections::HashMap::new();
    for r in rows {
        if !m.contains_key(&r.exp) {
            order.push(r.exp.clone());
        }
        m.insert(r.exp.clone(), r);
    }
    order.into_iter().filter_map(|e| m.remove(&e)).collect()
}

// ---------- pure statistics ----------

/// Standard normal cdf (Abramowitz-Stegun 7.1.26 erf, |error| < 1.5e-7). Pure.
pub fn phi(x: f64) -> f64 {
    let z = x.abs() / std::f64::consts::SQRT_2;
    let t = 1.0 / (1.0 + 0.3275911 * z);
    let y = 1.0 - (((((1.061405429 * t - 1.453152027) * t) + 1.421413741) * t - 0.284496736) * t + 0.254829592) * t * (-z * z).exp();
    if x >= 0.0 { 0.5 * (1.0 + y) } else { 0.5 * (1.0 - y) }
}

/// Bivariate normal cdf P(Z1 ≤ a, Z2 ≤ b) with correlation rho (Simpson's rule over Z1). Pure.
pub fn phi2(a: f64, b: f64, rho: f64) -> f64 {
    let rho = rho.clamp(-1.0, 1.0);
    if rho >= 0.9999 {
        return phi(a.min(b));
    }
    if rho <= -0.9999 {
        return (phi(a) + phi(b) - 1.0).max(0.0);
    }
    let s = (1.0 - rho * rho).sqrt();
    let lo = -9.0f64;
    if a <= lo {
        return 0.0;
    }
    let n = 2000;
    let h = (a - lo) / n as f64;
    let f = |x: f64| (-0.5 * x * x).exp() / (std::f64::consts::TAU).sqrt() * phi((b - rho * x) / s);
    let mut sum = f(lo) + f(a);
    for i in 1..n {
        let x = lo + i as f64 * h;
        sum += if i % 2 == 1 { 4.0 } else { 2.0 } * f(x);
    }
    (sum * h / 3.0).clamp(0.0, 1.0)
}

/// z of one probe: the LB delta against no change, in units of the public LB's noise. Testing
/// against 0 rather than ΔH keeps the winner's curse (ΔH biased up) out of the test. Pure.
pub fn probe_z(d_lb: f64, sigma_pub: f64) -> Option<f64> {
    (sigma_pub > 0.0 && d_lb.is_finite()).then(|| d_lb / sigma_pub)
}

/// ΔH shrunk toward 0 for the winner's curse (positive-part James-Stein). Pure.
pub fn shrink(d_h: f64, sigma_hold: f64) -> f64 {
    if d_h == 0.0 {
        return 0.0;
    }
    d_h * (1.0 - sigma_hold.powi(2) / d_h.powi(2)).max(0.0)
}

/// The two-probe break rule. (break, joint no-break probability). Pure.
pub fn break_test(prev: Option<(f64, f64)>, cur: (f64, f64), rho: f64) -> (bool, Option<f64>) {
    // (z, ΔH) of each probe: only promotions (ΔH > 0) whose LB went significantly down count.
    let counts = |(z, d_h): (f64, f64)| d_h > 0.0 && z <= BREAK_Z;
    let Some(p) = prev else { return (false, None) };
    if !(counts(p) && counts(cur)) {
        return (false, None);
    }
    let joint = phi2(p.0, cur.0, rho);
    (joint <= BREAK_P, Some(joint))
}

/// Skip an automatic probe the LB can't resolve? Pure.
pub fn should_skip(d_h: f64, sigma_pub: f64) -> bool {
    sigma_pub > 0.0 && d_h.abs() < PROBE_MIN_Z * sigma_pub
}

/// round(share × n_test), when both are known and give at least 2 rows. Pure.
pub fn n_pub_of(share: Option<f64>, n_test: Option<usize>) -> Option<usize> {
    let s = share.filter(|s| *s > 0.0 && *s <= 1.0)?;
    let n = (s * n_test? as f64).round() as usize;
    (n >= 2).then_some(n)
}

/// `hk comp set <slug> public_share <v>`: "0.2", "20%" or "20" mean a fifth; "none" clears. Pure.
pub fn parse_share(v: &str) -> Result<Option<f64>> {
    let t = v.trim();
    if t.eq_ignore_ascii_case("none") || t.is_empty() {
        return Ok(None);
    }
    let pct = t.ends_with('%');
    let x: f64 = t.trim_end_matches('%').trim().parse().map_err(|_| anyhow::anyhow!("public_share: '{v}' is not a number"))?;
    let s = if pct || x > 1.0 { x / 100.0 } else { x };
    if !(s > 0.0 && s <= 1.0) {
        bail!("public_share must be in (0, 1] (or a percentage): got {v}");
    }
    Ok(Some(s))
}

// ---------- the workspace side ----------

fn preds(ws: &Ws, exp: &str) -> std::path::PathBuf {
    ws.jobs_dir().join(exp).join("full").join("out").join("hk_holdout_preds.csv")
}

/// Is the model on for this competition? (A public share, a built-in tabular metric.)
pub fn model_on(comp: &Comp) -> bool {
    comp.public_share.is_some() && comp.scorer == ScorerType::Holdout && !crate::objective::is_objective(comp)
}

/// The test size the public share applies to: the hidden test of a code competition, else
/// the probe's submission rows.
fn n_test(ws: &Ws, comp: &Comp, exp: &str) -> Option<usize> {
    if let Some(code) = &comp.code {
        return code.hidden_rows.map(|n| n as usize);
    }
    let f = ws.jobs_dir().join(exp).join("full").join("out").join("submission.csv");
    let text = std::fs::read_to_string(f).ok()?;
    let n = text.lines().skip(1).filter(|l| !l.trim().is_empty()).count();
    (n > 0).then_some(n)
}

/// The previous probe of this split epoch before `exp` (it must have holdout predictions).
fn prev_probe(ws: &Ws, st: &State, exp: &str) -> Option<TransferPoint> {
    st.transfer.iter().rev().find(|t| t.exp != exp && crate::cv::in_current_epoch(ws, &t.exp) && preds(ws, &t.exp).exists()).cloned()
}

/// σ_pub and σ_hold of the delta from `j` to `k` (and, with `i`, ρ of the two deltas i→j,
/// j→k at the public size).
fn spreads(ws: &Ws, comp: &Comp, runs: &[&str], n_pub: usize) -> Result<(accept::DeltaSpread, f64)> {
    let labels = ws.split_dir().join("holdout_labels.csv");
    if !labels.exists() {
        bail!("no open holdout labels");
    }
    let paths: Vec<std::path::PathBuf> = runs.iter().map(|e| preds(ws, e)).collect();
    let refs: Vec<&std::path::Path> = paths.iter().map(|p| p.as_path()).collect();
    let n_open = crate::rescore::read_csv(&labels)?.1.len();
    let at_pub = accept::delta_spread(&comp.metric, &comp.id_col, &comp.target_cols, &labels, &refs, comp.direction, n_pub, B, comp.seed)?;
    let last2 = &refs[refs.len() - 2..];
    let hold = accept::delta_spread(&comp.metric, &comp.id_col, &comp.target_cols, &labels, last2, comp.direction, n_open.max(2), B, comp.seed)?;
    Ok((at_pub, hold.sd1))
}

/// Should the automatic probe of `exp` be skipped? Some(why) when the model is on, this is not
/// the epoch's first probe, and |ΔH| < PROBE_MIN_Z · σ_pub. Errors count as "don't skip".
pub fn should_skip_probe(ws: &Ws, comp: &Comp, exp: &str) -> Option<String> {
    if !model_on(comp) {
        return None;
    }
    let st = crate::context::load_state(ws).ok()?;
    let prev = prev_probe(ws, &st, exp)?;
    let n_pub = n_pub_of(comp.public_share, n_test(ws, comp, exp))?;
    let rows: Vec<LedgerRow> = store::read_jsonl(&ws.ledger()).ok()?;
    let h = rows.iter().rev().find(|r| r.exp == exp).and_then(|r| r.holdout)?;
    let d_h = comp.direction.gain(h, prev.holdout);
    let (sp, _) = spreads(ws, comp, &[prev.exp.as_str(), exp], n_pub).ok()?;
    should_skip(d_h, sp.sd1).then(|| {
        format!(
            "holdout gain over the last probe ({}) is {d_h:+.5}, below {PROBE_MIN_Z} × the public LB's noise on it ({:.5}, {n_pub} public rows): the LB can't resolve it, so no submission is spent. Probe by hand if you want it anyway.",
            prev.exp, sp.sd1
        )
    })
}

/// After an LB score: the probe's record against the previous probe of the epoch, and the
/// two-probe break rule. Returns the record (None when the model is off).
pub fn on_lb(ws: &Ws, exp: &str, holdout: f64, lb: f64) -> Result<Option<ProbeRec>> {
    let comp = crate::ops::load_comp(ws)?;
    if !model_on(&comp) {
        return Ok(None);
    }
    let st = crate::context::load_state(ws)?;
    let mut rec = ProbeRec { exp: exp.into(), ts: now(), split_sha: st.split_sha.clone(), holdout, lb, ..Default::default() };
    let n_pub = n_pub_of(comp.public_share, n_test(ws, &comp, exp));
    rec.n_pub = n_pub;
    let prev = prev_probe(ws, &st, exp);
    match (prev, n_pub) {
        (None, _) => rec.note = "first probe of this split epoch: the reference for the next".into(),
        (Some(_), None) => rec.note = "n_test unknown: no public-noise model for this probe".into(),
        (Some(p), Some(n)) => {
            rec.prev = Some(p.exp.clone());
            let d_h = comp.direction.gain(holdout, p.holdout);
            let d_lb = comp.direction.gain(lb, p.lb);
            rec.d_h = Some(d_h);
            rec.d_lb = Some(d_lb);
            // The probe before the previous one, when it is the previous one's reference.
            let before = all(ws).into_iter().find(|r| r.exp == p.exp && r.split_sha == st.split_sha);
            let i = before.as_ref().and_then(|r| r.prev.clone()).filter(|i| preds(ws, i).exists());
            let runs: Vec<&str> = match &i {
                Some(i) => vec![i.as_str(), p.exp.as_str(), exp],
                None => vec![p.exp.as_str(), exp],
            };
            match spreads(ws, &comp, &runs, n) {
                Ok((sp, sd_hold)) => {
                    let sd_pub = sp.sd2.unwrap_or(sp.sd1);
                    rec.sigma_pub = Some(sd_pub);
                    rec.sigma_hold = Some(sd_hold);
                    rec.d_h_shrunk = Some(shrink(d_h, sd_hold));
                    rec.z = probe_z(d_lb, sd_pub);
                    rec.rho_prev = sp.rho;
                    let prev_zh = before.as_ref().and_then(|r| Some((r.z?, r.d_h?)));
                    if let Some(z) = rec.z {
                        let (brk, joint) = break_test(prev_zh, (z, d_h), sp.rho.unwrap_or(0.0));
                        rec.joint_p = joint;
                        rec.break_confirmed = brk;
                        rec.wake_pending = brk;
                    }
                    let sd_delta = (sd_pub.powi(2) + sd_hold.powi(2)).sqrt();
                    let c = rec.d_h_shrunk.unwrap_or(d_h);
                    rec.note = format!("ΔLB {d_lb:+.5} vs expected {c:+.5} ± {:.5} (90%); z = ΔLB/σ_pub = {}", 1.645 * sd_delta, rec.z.map(|z| format!("{z:+.2}")).unwrap_or("-".into()));
                }
                Err(e) => rec.note = format!("no spread: {e:#}"),
            }
        }
    }
    store::append_jsonl(&path(ws), &rec)?;
    annotate_card(ws, &rec)?;
    if rec.break_confirmed {
        crate::ops::event(ws, "transfer_break", json!({"exp": exp, "prev": rec.prev, "z": rec.z, "joint_p": rec.joint_p, "rho": rec.rho_prev, "d_h": rec.d_h, "d_lb": rec.d_lb, "sigma_pub": rec.sigma_pub}))?;
        crate::ops::notify(
            &format!("hk {}: CV→LB transfer break", ws.slug),
            &format!(
                "Two promotions in a row went down on the public LB beyond its noise (latest {exp}: z {:+.2}, joint probability {:.1e} with ρ {:.2}). The auditor is asked whether the CV scheme should change; any change waits for your approval.",
                rec.z.unwrap_or(f64::NAN),
                rec.joint_p.unwrap_or(f64::NAN),
                rec.rho_prev.unwrap_or(0.0)
            ),
        );
    }
    Ok(Some(rec))
}

/// The probe's numbers go on its result card (the auditor reads the card).
fn annotate_card(ws: &Ws, rec: &ProbeRec) -> Result<()> {
    let p = ws.cards_dir().join(format!("{}.json", rec.exp));
    if !p.exists() {
        return Ok(());
    }
    let mut card: serde_json::Value = store::load_json(&p).unwrap_or(json!({}));
    card["lb_trust"] = json!({
        "prev_probe": rec.prev, "n_pub": rec.n_pub, "d_holdout": rec.d_h, "d_holdout_shrunk": rec.d_h_shrunk, "d_lb": rec.d_lb,
        "sigma_pub": rec.sigma_pub, "sigma_hold": rec.sigma_hold, "z": rec.z, "rho_with_prev": rec.rho_prev, "joint_p": rec.joint_p,
        "transfer_break": rec.break_confirmed, "note": rec.note,
        "rule": "z = ΔLB/σ_pub; a break needs two consecutive promotions with z <= -2.5 and joint probability <= 1e-3 given their correlation",
    });
    store::save_json(&p, &card)
}

/// Has the current split epoch a confirmed transfer break?
pub fn break_confirmed(ws: &Ws) -> bool {
    let sha = crate::context::load_state(ws).ok().and_then(|s| s.split_sha);
    all(ws).iter().any(|r| r.break_confirmed && r.split_sha == sha)
}

/// A break the auditor hasn't heard about: its exp, once (the record is marked).
pub fn take_wake(ws: &Ws) -> Result<Option<String>> {
    let Some(mut r) = all(ws).into_iter().find(|r| r.wake_pending) else { return Ok(None) };
    r.wake_pending = false;
    store::append_jsonl(&path(ws), &r)?;
    Ok(Some(r.exp))
}

/// The guard on `cv::propose_change`: an auditor proposal that cites a transfer break is
/// refused while the model is on and no break is confirmed. Pure apart from the reads.
pub fn guard_cv_change(ws: &Ws, comp: &Comp, why: &str, by: &str) -> Result<()> {
    let cites = why.to_lowercase().contains("transfer");
    if by == "auditor" && cites && model_on(comp) && !break_confirmed(ws) && !crate::transfer::not_proportional(ws) {
        bail!("no transfer break is confirmed in this split epoch (two consecutive promotions with LB z <= {BREAK_Z} and joint probability <= {BREAK_P}); see lbtrust.jsonl. A CV change for another reason must say that reason.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_cdfs() {
        assert!((phi(0.0) - 0.5).abs() < 1e-7);
        assert!((phi(-2.5) - 0.00621).abs() < 1e-5);
        assert!((phi2(-2.5, -2.5, 0.0) - phi(-2.5).powi(2)).abs() < 1e-7);
        assert!((phi2(-2.5, -2.5, 1.0) - phi(-2.5)).abs() < 1e-9);
        let p5 = phi2(-2.5, -2.5, 0.5);
        assert!(p5 > phi(-2.5).powi(2) && p5 < phi(-2.5), "{p5}");
    }

    /// The offset between holdout and LB cancels in deltas: the same probes shifted by any
    /// constant give the same z, and the break rule sees the same numbers.
    #[test]
    fn delta_cancels_offset() {
        let probes = [(0.80, 0.78), (0.81, 0.775), (0.82, 0.77)];
        let zs = |off: f64| -> Vec<f64> { probes.windows(2).map(|w| probe_z((w[1].1 + off) - (w[0].1 + off), 0.002).unwrap()).collect() };
        let (a, b) = (zs(0.0), zs(-0.05));
        for (x, y) in a.iter().zip(&b) {
            assert!((x - y).abs() < 1e-9);
        }
        assert!((a[0] + 2.5).abs() < 1e-9);
        // Shrinkage only pulls ΔH toward 0, never past it.
        assert_eq!(shrink(0.001, 0.002), 0.0);
        assert!((shrink(0.01, 0.002) - 0.01 * (1.0 - 0.04)).abs() < 1e-12);
    }

    #[test]
    fn two_probe_break_needed() {
        // One bad probe is no break.
        assert!(!break_test(None, (-4.0, 0.01), 0.0).0);
        assert!(!break_test(Some((-1.0, 0.01)), (-4.0, 0.01), 0.0).0);
        // Two, independent: a break.
        let (b, p) = break_test(Some((-2.6, 0.01)), (-2.7, 0.01), 0.0);
        assert!(b && p.unwrap() < 1e-4, "{p:?}");
        // Two, but the deltas are almost the same draw: no stronger than one probe.
        assert!(!break_test(Some((-2.6, 0.01)), (-2.7, 0.01), 0.95).0);
        // The holdout didn't go up: an LB drop says nothing about transfer.
        assert!(!break_test(Some((-3.0, -0.01)), (-3.0, 0.01), 0.0).0);
        // False alarms per pair of honest probes (z ~ N(0,1) each, independent) ≈ Φ(-2.5)².
        assert!(phi2(BREAK_Z, BREAK_Z, 0.0) < 5e-5);
    }

    #[test]
    fn skip_when_unresolvable() {
        assert!(should_skip(0.001, 0.003));
        assert!(should_skip(-0.001, 0.003));
        assert!(!should_skip(0.004, 0.003));
        assert!(!should_skip(0.001, 0.0), "no noise estimate: never skip");
        assert_eq!(n_pub_of(Some(0.2), Some(1000)), Some(200));
        assert_eq!(n_pub_of(None, Some(1000)), None, "unknown share");
        assert_eq!(n_pub_of(Some(0.2), None), None, "unknown n_test (code competitions without hidden_rows)");
        assert_eq!(n_pub_of(Some(1.5), Some(1000)), None);
        assert_eq!(parse_share("0.2").unwrap(), Some(0.2));
        assert_eq!(parse_share("20%").unwrap(), Some(0.2));
        assert_eq!(parse_share("25").unwrap(), Some(0.25));
        assert_eq!(parse_share("none").unwrap(), None);
        assert!(parse_share("0").is_err() && parse_share("abc").is_err() && parse_share("150%").is_err());
    }

    /// The probe skip on a workspace: a candidate one public-noise unit apart is skipped, the
    /// first probe of the epoch never is, and without a public share nothing changes.
    #[test]
    fn skip_on_a_workspace_and_model_off_without_share() {
        let d = tempfile::tempdir().unwrap();
        let ws = Ws { slug: "lt".into(), root: d.path().to_path_buf() };
        for p in [ws.split_dir(), ws.jobs_dir(), ws.cards_dir()] {
            std::fs::create_dir_all(p).unwrap();
        }
        let n = 1000;
        std::fs::write(ws.split_dir().join("holdout_labels.csv"), (0..n).fold(String::from("id,y\n"), |s, i| s + &format!("{i},1\n"))).unwrap();
        for (e, right) in [("e1", 700), ("e2", 702)] {
            let o = ws.jobs_dir().join(e).join("full").join("out");
            std::fs::create_dir_all(&o).unwrap();
            std::fs::write(o.join("hk_holdout_preds.csv"), (0..n).fold(String::from("id,y\n"), |s, i| s + &format!("{i},{}\n", (i < right) as u8))).unwrap();
            std::fs::write(o.join("submission.csv"), (0..500).fold(String::from("id,y\n"), |s, i| s + &format!("{i},1\n"))).unwrap();
        }
        let row = |e: &str, h: f64| json!({"exp": e, "ts": now(), "idea": "x", "parent": null, "status": "scored", "holdout": h, "pred_hash": null, "runtime_s": null,
                                           "kernel_ref": null, "failure": null, "notes": "", "usage": Usage::default(), "debug_rounds": 0, "spot_check": null,
                                           "banked": true, "champion": true, "kit_sha": null});
        store::append_jsonl(&ws.ledger(), &row("e1", 0.700)).unwrap();
        store::append_jsonl(&ws.ledger(), &row("e2", 0.702)).unwrap();
        let mut comp = Comp { slug: "lt".into(), competition: "lt".into(), metric: "accuracy".into(), id_col: "id".into(), target_cols: vec!["y".into()], ..Default::default() };
        store::save_json(&ws.comp_json(), &comp).unwrap();
        let mut st = State { split_sha: Some("s".into()), ..Default::default() };
        store::save_json(&ws.state_json(), &st).unwrap();
        // No probe yet in the epoch: never skipped. No share: model off.
        comp.public_share = Some(0.2);
        assert_eq!(should_skip_probe(&ws, &comp, "e1"), None, "the first probe checks the format");
        st.transfer.push(TransferPoint { exp: "e1".into(), holdout: 0.700, lb: 0.69, ts: now() });
        store::save_json(&ws.state_json(), &st).unwrap();
        // +0.002 (2 rows of 1000) on 100 public rows: σ_pub ≈ sqrt(100 × 0.002) / 100 ≈ 0.0045,
        // so the LB can't resolve it.
        let why = should_skip_probe(&ws, &comp, "e2").expect("skipped");
        assert!(why.contains("100 public rows"), "{why}");
        comp.public_share = None;
        assert_eq!(should_skip_probe(&ws, &comp, "e2"), None, "unknown public share: today's behaviour");
        assert!(guard_cv_change(&ws, &comp, "transfer break", "auditor").is_ok(), "model off: no guard");
        comp.public_share = Some(0.2);
        assert!(guard_cv_change(&ws, &comp, "Transfer break: CV up, LB down", "auditor").is_err(), "auditor_break_refused_without_evidence");
        assert!(guard_cv_change(&ws, &comp, "transfer break", "user").is_ok(), "the user may always propose");
        assert!(guard_cv_change(&ws, &comp, "group leakage across folds", "auditor").is_ok());
    }
}
