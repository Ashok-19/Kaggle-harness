//! "Where did this experiment stop?" (docs/app-visual.md (e)): an experiment's path as checks,
//! local → on Kaggle → decision, each with its number and the bar it had to meet, so the app can
//! highlight the failing one without parsing any text.
//!
//! Pure functions over what the service already keeps: the ledger row (as the app sees it), the
//! result card, and for exact-objective experiments the verify doc. Hidden information stays
//! hidden: a salt is only its index and pass/fail (never its id or its cost), and no kernel ref
//! is copied.

use crate::objective::{CandResult, VerifyDoc};
use hk_proto::{Check, CheckItem, LedgerRow};
use serde_json::Value;

const LOCAL: &str = "local";
const KAGGLE: &str = "kaggle";
const DECISION: &str = "decision";

fn ck(stage: &str, label: &str, band: &str, state: &str) -> Check {
    Check { stage: stage.into(), label: label.into(), band: band.into(), state: state.into(), ..Default::default() }
}

fn f(v: &Value, k: &str) -> Option<f64> {
    v.get(k).and_then(Value::as_f64).filter(|x| x.is_finite())
}

/// After the first failure, every later check was not reached.
fn settle(mut v: Vec<Check>) -> Vec<Check> {
    let mut stopped = false;
    for c in v.iter_mut() {
        if stopped {
            c.state = "skip".into();
            if c.detail.is_empty() {
                c.detail = "not reached".into();
            }
        } else if c.state == "fail" {
            stopped = true;
        }
    }
    v
}

fn failure(row: &LedgerRow) -> String {
    row.failure.clone().unwrap_or_default()
}

/// Holdout-scored experiments: worker → lint → smoke → full → score → audit → gain → P(better)
/// → promoted → LB probe.
pub fn holdout(row: &LedgerRow, card: Option<&Value>) -> Vec<Check> {
    let status = row.status.as_deref().unwrap_or("");
    let fail_at = match status {
        "worker_failed" => "worker",
        "lint_failed" => "lint",
        "smoke_failed" => "smoke",
        "run_failed" => "full",
        "score_mismatch" | "fallback" => "score",
        _ => "",
    };
    let at = |stage: &str| if fail_at == stage { "fail" } else { "pass" };
    let mut v = vec![];
    let mut w = ck("worker", "Worker", LOCAL, at("worker"));
    if fail_at == "worker" {
        w.detail = failure(row);
    }
    v.push(w);
    let mut l = ck("lint", "Lint", LOCAL, at("lint"));
    if fail_at == "lint" {
        l.detail = failure(row);
    }
    v.push(l);
    let mut s = ck("smoke", "Smoke", KAGGLE, at("smoke"));
    s.value = card.and_then(|c| f(c, "smoke_holdout"));
    if fail_at == "smoke" {
        s.detail = failure(row);
    }
    v.push(s);
    let mut fu = ck("full", "Full run", KAGGLE, at("full"));
    fu.value = row.runtime_s;
    fu.unit = Some("s".into());
    if fail_at == "full" {
        fu.detail = failure(row);
    }
    v.push(fu);
    let mut sc = ck("score", "Holdout", KAGGLE, at("score"));
    sc.value = row.holdout;
    if fail_at == "score" {
        sc.detail = failure(row);
    } else if row.spot_check == Some(false) {
        sc.state = "fail".into();
        sc.detail = "the spot check disagreed with the kernel's score".into();
    }
    v.push(sc);
    if status == "scored" {
        // The auditor sees candidates that would be promoted; others skip this check.
        let mut a = ck("audit", "Audit", DECISION, "skip");
        match row.audit.as_deref() {
            Some("ok") | Some("pass") => a.state = "pass".into(),
            Some(verdict) => {
                a.state = "fail".into();
                a.detail = format!("the auditor's verdict: {verdict}");
            }
            None => a.detail = "audited only before a promotion".into(),
        }
        let acc = card.and_then(|c| c.get("acceptance")).filter(|a| a.is_object());
        let mut g = ck("gain", "Gain vs champion", DECISION, "pending");
        let mut pb = ck("p_better", "P(better)", DECISION, "pending");
        match acc {
            Some(acc) => {
                let gain = f(acc, "gain");
                g.value = gain;
                g.threshold = Some(0.0);
                g.cmp = Some(">".into());
                g.state = if gain.is_some_and(|x| x > 0.0) { "pass" } else { "fail" }.into();
                if let Some(ci) = acc.get("ci").and_then(Value::as_array) {
                    if let (Some(lo), Some(hi)) = (ci.first().and_then(Value::as_f64), ci.get(1).and_then(Value::as_f64)) {
                        g.detail = format!("90% CI {lo:+.4} … {hi:+.4}");
                    }
                }
                pb.value = f(acc, "p_better");
                pb.threshold = card.and_then(|c| f(c, "required_p_better")).or(Some(crate::accept::MIN_P_BETTER));
                pb.cmp = Some(">=".into());
                pb.state = match (pb.value, pb.threshold) {
                    (Some(p), Some(t)) if p >= t => "pass",
                    _ => "fail",
                }
                .into();
                if pb.state == "fail" {
                    pb.detail = format!("P(better) {:.2} below the {:.2} required", pb.value.unwrap_or(0.0), pb.threshold.unwrap_or(0.0));
                }
                if g.state == "fail" {
                    g.detail = format!("no gain over the champion{}", if g.detail.is_empty() { String::new() } else { format!(" ({})", g.detail) });
                }
            }
            None => {
                // The first scored experiment (no champion to beat) or a card from before
                // acceptance was recorded.
                g.state = if row.champion == Some(true) { "pass" } else { "skip" }.into();
                pb.state = g.state.clone();
                g.detail = "no champion to compare with".into();
            }
        }
        // The audit runs after acceptance would promote; order the checks as they happen.
        v.push(g);
        v.push(pb);
        if a.state != "skip" {
            v.push(a);
        }
        let mut pr = ck("promoted", "Promoted", DECISION, if row.champion == Some(true) { "pass" } else { "fail" });
        if row.champion != Some(true) && v.iter().all(|c| c.state != "fail") {
            pr.detail = "not promoted".into();
        }
        v.push(pr);
        let mut lb = ck("probe", "LB probe", DECISION, if row.lb.is_some() { "pass" } else { "skip" });
        lb.value = row.lb;
        if row.lb.is_none() {
            lb.detail = "not probed".into();
        }
        v.push(lb);
    } else {
        for (stage, label) in [("gain", "Gain vs champion"), ("p_better", "P(better)"), ("promoted", "Promoted")] {
            v.push(ck(stage, label, DECISION, "skip"));
        }
    }
    let mut v = settle(v);
    // The LB probe is optional: never "not reached" just because it didn't happen.
    if let Some(lb) = v.iter_mut().find(|c| c.stage == "probe" && c.state == "skip" && c.detail.is_empty()) {
        lb.detail = "not probed".into();
    }
    v
}

/// The acceptance settings a candidate was judged with.
#[derive(Clone, Copy, Debug)]
pub struct ObjRules {
    pub smoke_gate: f64,
    pub min_rel_gain: f64,
    pub audit_salts: u32,
}

/// Which candidate tells the story: an accepted one, else the one that got furthest, else the
/// cheapest.
fn pick<'a>(doc: &'a VerifyDoc, task: Option<&str>) -> Option<&'a CandResult> {
    let lvl = |r: &CandResult| match r.level.as_deref() {
        Some("audit") => 3,
        Some("full") => 2,
        Some("smoke") => 1,
        _ => 0,
    };
    doc.results
        .iter()
        .filter(|r| task.is_none_or(|t| r.task == t) && r.same_as.is_none())
        .max_by(|a, b| {
            (lvl(a), a.salts_passed, -(a.cost_score.unwrap_or(f64::MAX) as i64)).cmp(&(lvl(b), b.salts_passed, -(b.cost_score.unwrap_or(f64::MAX) as i64)))
        })
}

/// Exact-objective experiments: worker → lint → build → smoke (gate) → full → salts →
/// acceptance → promoted. `decision` is the card's stored decision for the chosen candidate
/// (`apply_results`: its TaskAccept), if any.
pub fn objective(row: &LedgerRow, card: Option<&Value>, doc: Option<&VerifyDoc>, rules: ObjRules) -> Vec<Check> {
    let status = row.status.as_deref().unwrap_or("");
    let fail = failure(row);
    let task = card.and_then(|c| c.get("task")).and_then(Value::as_str).map(String::from);
    let mut v = vec![];
    let mut w = ck("worker", "Worker", LOCAL, "pass");
    if status == "worker_failed" {
        w.state = "fail".into();
        w.detail = fail.clone();
    }
    v.push(w);
    let mut l = ck("lint", "Lint", LOCAL, if status == "lint_failed" { "fail" } else { "pass" });
    if status == "lint_failed" {
        l.detail = fail.clone();
    }
    v.push(l);
    let cand = doc.and_then(|d| pick(d, task.as_deref()));
    let mut b = ck("build", "Build kernel", KAGGLE, "pass");
    if status == "run_failed" || (cand.is_none() && status != "worker_failed" && status != "lint_failed") {
        b.state = "fail".into();
        b.detail = if fail.is_empty() { "the build produced no candidate".into() } else { fail.clone() };
    }
    v.push(b);
    let task_of = |mut c: Check| {
        c.task = task.clone();
        c
    };
    if let Some(r) = cand {
        let level = r.level.as_deref().unwrap_or("");
        let mut s = task_of(ck("smoke", "Smoke", KAGGLE, "pass"));
        s.value = r.cost_smoke;
        s.champion_value = r.champion_smoke;
        if let Some(cs) = r.champion_smoke {
            s.threshold = Some(cs * rules.smoke_gate);
            s.cmp = Some("<=".into());
        }
        if level == "smoke" || (level.is_empty() && r.error.is_some()) {
            s.state = "fail".into();
            s.detail = r.gate.clone().or_else(|| r.error.clone()).unwrap_or_else(|| "stopped at smoke".into());
        }
        v.push(s);
        let mut fu = task_of(ck("full", "Full verification", KAGGLE, if matches!(level, "full" | "audit") { "pass" } else { "pending" }));
        fu.value = r.cost_score;
        if level == "full" && !r.pending_audit {
            if let Some(e) = &r.error {
                fu.state = "fail".into();
                fu.detail = e.clone();
            }
        }
        v.push(fu);
        let need = rules.audit_salts.max(8).min(r.salts_total.max(8));
        let mut sl = task_of(ck("salts", "Hidden salts", KAGGLE, "pending"));
        sl.value = Some(r.salts_passed as f64);
        sl.threshold = Some(need as f64);
        sl.cmp = Some(">=".into());
        // Index and pass/fail only: no salt id, no per-salt cost.
        sl.items = r
            .audit
            .iter()
            .enumerate()
            .map(|(i, a)| CheckItem { index: i as u32, ok: a.get("error").is_none_or(Value::is_null) && a.get("cost").and_then(Value::as_f64).is_some() })
            .collect();
        if level == "audit" {
            if r.salts_total >= need && r.salts_passed == r.salts_total {
                sl.state = "pass".into();
            } else {
                sl.state = "fail".into();
                sl.detail = format!("{} of {} salts passed (all of at least {need} needed)", r.salts_passed, r.salts_total);
            }
        } else if level == "full" && !r.pending_audit {
            sl.state = "skip".into();
            sl.detail = r.gate.clone().unwrap_or_else(|| "not audited (it did not beat the champion at full)".into());
        }
        v.push(sl);
        let dec = card.and_then(|c| c.get("candidates")).and_then(Value::as_array).and_then(|a| a.iter().find(|d| d.get("id").and_then(Value::as_str) == Some(r.id.as_str()))).and_then(|d| d.get("acceptance")).cloned();
        let mut ac = task_of(ck("accept", "Acceptance", DECISION, "pending"));
        ac.threshold = Some(rules.min_rel_gain.max(r.spread.unwrap_or(0.0)));
        ac.cmp = Some(">".into());
        if let Some(d) = &dec {
            ac.value = f(d, "rel_gain");
            ac.champion_value = f(d, "champ_cost");
            let ok = d.get("accept").and_then(Value::as_bool).unwrap_or(false);
            ac.state = if ok { "pass" } else { "fail" }.into();
            ac.detail = d.get("detail").and_then(Value::as_str).unwrap_or_default().to_string();
        }
        v.push(ac);
        let promoted = card.and_then(|c| c.get("promoted")).and_then(Value::as_array).is_some_and(|p| p.iter().any(|x| x.get("task").and_then(Value::as_str) == Some(r.task.as_str())));
        v.push(task_of(ck("promoted", "Promoted", DECISION, if promoted { "pass" } else if dec.is_some() { "fail" } else { "pending" })));
    } else {
        for (stage, label, band) in [("smoke", "Smoke", KAGGLE), ("full", "Full verification", KAGGLE), ("salts", "Hidden salts", KAGGLE), ("accept", "Acceptance", DECISION), ("promoted", "Promoted", DECISION)] {
            v.push(ck(stage, label, band, "skip"));
        }
    }
    settle(v)
}

/// The checks of `exp` from the workspace's files.
pub fn for_exp(ws: &crate::paths::Ws, comp: &crate::model::Comp, row: &LedgerRow, card: Option<&Value>) -> Vec<Check> {
    match comp.objective.as_ref() {
        Some(o) => {
            let doc: Option<VerifyDoc> = crate::store::load_json(&ws.jobs_dir().join(&row.exp).join("verify_kaggle.json")).ok();
            objective(row, card, doc.as_ref(), ObjRules { smoke_gate: o.smoke_gate, min_rel_gain: o.min_rel_gain, audit_salts: o.audit_salts })
        }
        None => holdout(row, card),
    }
}

/// The first failing check, in words ("Stopped at P(better): P(better) 0.50 below the 0.80
/// required"), or None when nothing failed.
pub fn stopped_line(v: &[Check]) -> Option<String> {
    v.iter().find(|c| c.state == "fail").map(|c| if c.detail.is_empty() { format!("Stopped at {}", c.label) } else { format!("Stopped at {}: {}", c.label, c.detail) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row(status: &str) -> LedgerRow {
        LedgerRow { exp: "e0006".into(), status: Some(status.into()), holdout: Some(0.8436), runtime_s: Some(43.0), ..Default::default() }
    }

    fn states(v: &[Check]) -> Vec<(String, String)> {
        v.iter().map(|c| (c.stage.clone(), c.state.clone())).collect()
    }

    /// e0006 of the titanic fixture: scored, no gain, P(better) 0.50 under the 0.80 bar.
    #[test]
    fn holdout_stops_at_acceptance() {
        let card = json!({"smoke_holdout": 0.8436, "acceptance": {"accept": false, "gain": 0.0, "p_better": 0.5, "ci": [-0.01, 0.01], "detail": "..."}, "required_p_better": 0.8});
        let v = holdout(&row("scored"), Some(&card));
        assert_eq!(v.iter().find(|c| c.state == "fail").unwrap().stage, "gain");
        let pb = v.iter().find(|c| c.stage == "p_better").unwrap();
        assert_eq!((pb.state.as_str(), pb.value, pb.threshold), ("skip", Some(0.5), Some(0.8)), "after the first failure: not reached");
        assert_eq!(stopped_line(&v).unwrap(), "Stopped at Gain vs champion: no gain over the champion (90% CI -0.0100 … +0.0100)");
        assert_eq!(v.iter().find(|c| c.stage == "probe").unwrap().state, "skip");
    }

    #[test]
    fn holdout_champion_passes_everything() {
        let mut r = row("scored");
        r.champion = Some(true);
        r.audit = Some("ok".into());
        r.lb = Some(0.8014);
        let card = json!({"acceptance": {"accept": true, "gain": 0.0503, "p_better": 0.979, "ci": [0.011, 0.089]}, "required_p_better": 0.8});
        let v = holdout(&r, Some(&card));
        assert!(v.iter().all(|c| c.state == "pass"), "{:?}", states(&v));
        assert_eq!(stopped_line(&v), None);
        assert_eq!(v.iter().map(|c| c.band.as_str()).collect::<Vec<_>>(), ["local", "local", "kaggle", "kaggle", "kaggle", "decision", "decision", "decision", "decision", "decision"]);
    }

    #[test]
    fn holdout_failures_stop_where_they_happen() {
        let mut r = row("lint_failed");
        r.failure = Some("lint: hard-coded .cuda()".into());
        let v = holdout(&r, None);
        assert_eq!(stopped_line(&v).unwrap(), "Stopped at Lint: lint: hard-coded .cuda()");
        assert!(v.iter().skip(2).all(|c| c.state == "skip"));
        let mut r = row("scored");
        r.spot_check = Some(false);
        assert_eq!(holdout(&r, None).iter().find(|c| c.state == "fail").unwrap().stage, "score");
        let mut r = row("scored");
        r.audit = Some("invalid".into());
        let card = json!({"acceptance": {"accept": true, "gain": 0.01, "p_better": 0.95}});
        assert_eq!(holdout(&r, Some(&card)).iter().find(|c| c.state == "fail").unwrap().stage, "audit");
    }

    fn cand(level: &str, passed: u32, audit: Vec<Value>) -> CandResult {
        CandResult { id: "c0:a".into(), task: "a".into(), ok: true, level: Some(level.into()), sha256: Some("s".into()), cost_smoke: Some(41.9), cost_score: Some(41.6), salts_passed: passed, salts_total: 8, cost_audit_worst: None, spread: Some(0.0), champion_smoke: Some(41.5), audit, ..Default::default() }
    }

    const RULES: ObjRules = ObjRules { smoke_gate: 1.02, min_rel_gain: 1e-9, audit_salts: 8 };

    /// A failing salt: shown by index and pass/fail only.
    #[test]
    fn objective_stops_at_a_salt() {
        let salts: Vec<Value> = (0..8).map(|i| if i == 5 { json!({"id": "SALT-ID-7", "cost": null, "error": "boom"}) } else { json!({"id": format!("SALT-ID-{i}"), "cost": 41.0 + i as f64, "error": null}) }).collect();
        let doc = VerifyDoc { ok: true, results: vec![cand("audit", 7, salts)], ..Default::default() };
        let card = json!({"task": "a", "candidates": [{"id": "c0:a", "acceptance": {"accept": false, "detail": "audit salts: 7 of 8 passed", "rel_gain": null, "champ_cost": 41.5}}], "promoted": []});
        let v = objective(&row("scored"), Some(&card), Some(&doc), RULES);
        let s = v.iter().find(|c| c.stage == "salts").unwrap();
        assert_eq!(s.state, "fail");
        assert_eq!(s.items.iter().filter(|i| !i.ok).map(|i| i.index).collect::<Vec<_>>(), [5]);
        let smoke = v.iter().find(|c| c.stage == "smoke").unwrap();
        assert_eq!((smoke.state.as_str(), smoke.threshold.map(|t| (t * 1000.0).round())), ("pass", Some(42330.0)));
        // Nothing secret leaves: no salt ids, no per-salt costs.
        let out = serde_json::to_string(&v).unwrap();
        assert!(!out.contains("SALT-ID") && !out.contains("42.0") && !out.contains("47.0"), "{out}");
        assert_eq!(v.iter().find(|c| c.stage == "accept").unwrap().state, "skip");
    }

    #[test]
    fn objective_gate_and_build() {
        let mut c = cand("smoke", 0, vec![]);
        c.cost_smoke = Some(50.0);
        c.gate = Some("smoke cost 50 over 1.02 × the champion's 41.5".into());
        let doc = VerifyDoc { ok: true, results: vec![c], ..Default::default() };
        let v = objective(&row("scored"), Some(&json!({"task": "a"})), Some(&doc), RULES);
        assert_eq!(stopped_line(&v).unwrap(), "Stopped at Smoke: smoke cost 50 over 1.02 × the champion's 41.5");
        let mut r = row("run_failed");
        r.failure = Some("kernel error".into());
        assert_eq!(objective(&r, None, None, RULES).iter().find(|c| c.state == "fail").unwrap().stage, "build");
        let mut r = row("worker_failed");
        r.failure = Some("refuted: target encoding leaks".into());
        assert_eq!(stopped_line(&objective(&r, None, None, RULES)).unwrap(), "Stopped at Worker: refuted: target encoding leaks");
    }

    #[test]
    fn objective_promoted() {
        let salts: Vec<Value> = (0..8).map(|i| json!({"id": i, "cost": 40.0, "error": null})).collect();
        let doc = VerifyDoc { ok: true, results: vec![cand("audit", 8, salts)], ..Default::default() };
        let card = json!({"task": "a", "candidates": [{"id": "c0:a", "acceptance": {"accept": true, "detail": "accept", "rel_gain": 0.02, "champ_cost": 41.5}}], "promoted": [{"task": "a", "sha": "s"}]});
        let v = objective(&row("scored"), Some(&card), Some(&doc), RULES);
        assert!(v.iter().all(|c| c.state == "pass"), "{:?}", states(&v));
    }
}
