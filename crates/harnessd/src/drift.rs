//! Drift audit in code (wave2-C D1, docs/wave2-design.md): every `DRIFT_EVERY` scored
//! dispatched runs and at each phase change, the harness measures how the search behaves over
//! the last `DRIFT_WINDOW` dispatched runs. No model call:
//! - `modeling_share`: runs whose AST family against their parent changed the bucket, the
//!   representation hash or an estimator keyword literal (`family.rs` `model_kwargs`); a run
//!   without a parent is a new pipeline. Refactors and re-plumbing count as non-modeling.
//! - `top_family_share`: the largest group of mutually same-family runs (`family::same_family`).
//! - `fault_share`: harness faults (`famkey::harness_fault`) among the window's rows.
//! - `user_share_honoured`: no queued user idea is past its deadline.
//! - `direction_violations`: auditor checks marked violated for runs in the window.
//!
//! Flags: modeling share < 0.5, top family share > 0.8 in explore, fault share > 0.3, any
//! direction violation. Two or more flags wake the existing fresh-eyes strategist (bypassing its
//! 3-day clock) and notify the user. The latest report is a 3-line DRIFT block in the strategist
//! brief.

use crate::model::{ExpAnalysis, ExpStatus, LedgerRow};
use crate::paths::Ws;
use crate::store;
use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

pub const DRIFT_EVERY: u32 = 25;
pub const DRIFT_WINDOW: usize = 25;
pub const MODELING_MIN: f64 = 0.5;
pub const TOP_FAMILY_MAX: f64 = 0.8;
pub const FAULT_MAX: f64 = 0.3;
/// Flags that wake the fresh-eyes strategist.
pub const FRESH_FLAGS: usize = 2;
/// The share measures flag only over at least this many analysed runs.
pub const MIN_ANALYSED: usize = 5;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct DriftReport {
    pub ts: DateTime<Utc>,
    pub phase: String,
    /// Dispatched rows in the window, and the scored ones with a family analysis.
    pub rows: usize,
    pub analysed: usize,
    pub modeling_share: Option<f64>,
    pub top_family_share: Option<f64>,
    pub fault_share: f64,
    pub user_share_honoured: bool,
    pub direction_violations: u32,
    pub flags: Vec<String>,
}

impl DriftReport {
    pub fn wakes_fresh_eyes(&self) -> bool {
        self.flags.len() >= FRESH_FLAGS
    }
}

pub fn path(ws: &Ws) -> std::path::PathBuf {
    ws.root.join("drift.json")
}

/// Rows the harness made itself (blends, reruns): not dispatched ideas.
fn harness_row(r: &LedgerRow) -> bool {
    r.idea.starts_with("harness blend") || r.idea.starts_with("rerun of")
}

/// Dispatched rows (ideas the agents proposed), in ledger order.
pub fn dispatched(rows: &[LedgerRow]) -> Vec<&LedgerRow> {
    rows.iter().filter(|r| !harness_row(r)).collect()
}

/// Scored dispatched runs so far.
pub fn scored_count(rows: &[LedgerRow]) -> u32 {
    dispatched(rows).iter().filter(|r| r.status == ExpStatus::Scored).count() as u32
}

/// Did this run change the model against its parent (bucket, representation hash or an
/// estimator keyword literal)? No parent analysis: a new pipeline, so yes. Pure.
pub fn modeling_change(a: &ExpAnalysis, parent: Option<&ExpAnalysis>) -> bool {
    let Some(p) = parent else { return true };
    let rh = |x: &ExpAnalysis| crate::family::rep_hash(&x.columns, &x.transforms);
    let (ka, kp): (HashSet<&String>, HashSet<&String>) = (a.model_kwargs.iter().collect(), p.model_kwargs.iter().collect());
    a.bucket != p.bucket || rh(a) != rh(p) || ka != kp
}

/// The report over a window of dispatched rows. Pure.
pub fn report_of(window: &[&LedgerRow], an: &HashMap<String, ExpAnalysis>, violations: u32, user_overdue: usize, phase: &str, ts: DateTime<Utc>) -> DriftReport {
    let analysed: Vec<&ExpAnalysis> = window.iter().filter(|r| r.status == ExpStatus::Scored).filter_map(|r| an.get(&r.exp)).filter(|a| a.full_run && a.bucket.is_some()).collect();
    let n = analysed.len();
    let modeling_share = (n > 0).then(|| {
        let parent_of: HashMap<&str, Option<&str>> = window.iter().map(|r| (r.exp.as_str(), r.parent.as_deref())).collect();
        let changed = analysed.iter().filter(|a| modeling_change(a, parent_of.get(a.exp.as_str()).copied().flatten().and_then(|p| an.get(p)))).count();
        changed as f64 / n as f64
    });
    // Greedy groups of same-family runs (each run joins the first group whose founder it matches).
    let top_family_share = (n > 0).then(|| {
        let infos: Vec<crate::family::FamilyInfo> = analysed.iter().filter_map(|a| crate::family::info_of(a)).collect();
        let mut groups: Vec<(crate::family::FamilyInfo, usize)> = vec![];
        for f in infos {
            match groups.iter_mut().find(|(g, _)| crate::family::same_family(g, &f)) {
                Some(g) => g.1 += 1,
                None => groups.push((f, 1)),
            }
        }
        groups.iter().map(|g| g.1).max().unwrap_or(0) as f64 / n as f64
    });
    let faults = window.iter().filter(|r| r.failure.as_deref().map(crate::famkey::harness_fault).unwrap_or(false)).count();
    let fault_share = if window.is_empty() { 0.0 } else { faults as f64 / window.len() as f64 };
    let mut flags = vec![];
    if let Some(m) = modeling_share.filter(|m| n >= MIN_ANALYSED && *m < MODELING_MIN) {
        flags.push(format!("modeling share {m:.2} < {MODELING_MIN:.2}: most runs changed neither model, representation nor estimator settings"));
    }
    if let Some(t) = top_family_share.filter(|t| n >= MIN_ANALYSED && *t > TOP_FAMILY_MAX && phase == "explore") {
        flags.push(format!("top family share {t:.2} > {TOP_FAMILY_MAX:.2} in explore: one family takes almost every run"));
    }
    if fault_share > FAULT_MAX {
        flags.push(format!("harness-fault share {fault_share:.2} > {FAULT_MAX:.2}: runs die for reasons unrelated to their ideas"));
    }
    if violations > 0 {
        flags.push(format!("{violations} direction violation(s) by the auditor's checks"));
    }
    DriftReport {
        ts,
        phase: phase.to_string(),
        rows: window.len(),
        analysed: n,
        modeling_share,
        top_family_share,
        fault_share,
        user_share_honoured: user_overdue == 0,
        direction_violations: violations,
        flags,
    }
}

/// Is a check due? Every `DRIFT_EVERY` scored runs since the last one, or at a phase change
/// once anything has scored. Pure.
pub fn due(scored: u32, last_at: u32, phase_changed: bool) -> bool {
    scored > 0 && (scored >= last_at + DRIFT_EVERY || phase_changed)
}

/// Run the check when due: the report over the last `DRIFT_WINDOW` dispatched rows, saved to
/// `drift.json`, with the counter moved. None when not due.
pub fn check(ws: &Ws, phase: &str, phase_changed: bool) -> Result<Option<DriftReport>> {
    let rows: Vec<LedgerRow> = store::read_jsonl(&ws.ledger())?;
    let scored = scored_count(&rows);
    let st = crate::context::load_state(ws)?;
    if !due(scored, st.drift_at_scored, phase_changed) {
        return Ok(None);
    }
    let disp = dispatched(&rows);
    let window = &disp[disp.len().saturating_sub(DRIFT_WINDOW)..];
    let an: HashMap<String, ExpAnalysis> = crate::family::analyses(ws)?.into_iter().map(|a| (a.exp.clone(), a)).collect();
    let exps: HashSet<&str> = window.iter().map(|r| r.exp.as_str()).collect();
    let checks: Vec<serde_json::Value> = store::read_jsonl(&crate::directions::checks_path(ws)).unwrap_or_default();
    let violations = checks.iter().filter(|c| c["status"] == "violated" && c["exp"].as_str().map(|e| exps.contains(e)).unwrap_or(false)).count() as u32;
    let overdue = crate::ideas::overdue_user_ideas(ws, Utc::now()).map(|v| v.len()).unwrap_or(0);
    let rep = report_of(window, &an, violations, overdue, phase, Utc::now());
    store::save_json(&path(ws), &rep)?;
    crate::context::update_state(ws, |s| s.drift_at_scored = scored)?;
    Ok(Some(rep))
}

fn share(v: Option<f64>) -> String {
    v.map(|x| format!("{x:.2}")).unwrap_or_else(|| "n/a".into())
}

/// The strategist's DRIFT block from the latest report (3 lines), or "".
pub fn brief_block(ws: &Ws) -> String {
    let Ok(r) = store::load_json::<DriftReport>(&path(ws)) else { return String::new() };
    format!(
        "DRIFT CHECK (harness metrics over the last {} dispatched runs, {} analysed; {} UTC, phase {}): modeling share {} | top family share {} | harness-fault share {:.2} | direction violations {} | user share {}\n\
         Flags: {}\n\
         {}",
        r.rows,
        r.analysed,
        r.ts.format("%m-%d %H:%M"),
        r.phase,
        share(r.modeling_share),
        share(r.top_family_share),
        r.fault_share,
        r.direction_violations,
        if r.user_share_honoured { "honoured" } else { "behind (a user idea is overdue)" },
        if r.flags.is_empty() { "none".to_string() } else { r.flags.join("; ") },
        if r.flags.is_empty() {
            "No correction needed from these measures."
        } else {
            "Correct course: prefer ideas that change the model or the representation, outside the dominant family, and honour the user's directions."
        }
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ExpMeta;

    fn row(exp: &str, parent: Option<&str>, status: ExpStatus, failure: Option<&str>) -> LedgerRow {
        let meta = ExpMeta { exp: exp.into(), idea: "idea".into(), parent: parent.map(String::from), ..Default::default() };
        crate::step::base_row_pub(&meta, status, failure.map(String::from))
    }

    fn an(exp: &str, bucket: &str, cols: &[&str], kw: &[&str]) -> ExpAnalysis {
        ExpAnalysis {
            exp: exp.into(),
            ts: Utc::now(),
            bucket: Some(bucket.into()),
            columns: cols.iter().map(|c| c.to_string()).collect(),
            model_kwargs: kw.iter().map(|c| c.to_string()).collect(),
            full_run: true,
            ..Default::default()
        }
    }

    #[test]
    fn modeling_share_counts_refactors_as_non_modeling() {
        let base = an("e1", "gbdt", &["a", "b"], &["LGBMClassifier.num_leaves=31"]);
        // A refactor: same bucket, columns and estimator settings (column order differs).
        let refactor = an("e2", "gbdt", &["b", "a"], &["LGBMClassifier.num_leaves=31"]);
        assert!(!modeling_change(&refactor, Some(&base)));
        assert!(modeling_change(&an("e3", "gbdt", &["a", "b"], &["LGBMClassifier.num_leaves=63"]), Some(&base)), "a new estimator setting");
        assert!(modeling_change(&an("e4", "gbdt", &["a", "b", "c"], &["LGBMClassifier.num_leaves=31"]), Some(&base)), "a new feature");
        assert!(modeling_change(&an("e5", "linear", &["a", "b"], &[]), Some(&base)), "a new model");
        assert!(modeling_change(&base, None), "no parent: a new pipeline");
        // Window: e1 (new), then six refactors of it: modeling share 1/7, flagged.
        let mut rows = vec![row("e1", None, ExpStatus::Scored, None)];
        let mut m: HashMap<String, ExpAnalysis> = HashMap::from([("e1".to_string(), base.clone())]);
        for i in 2..=7 {
            let e = format!("e{i}");
            rows.push(row(&e, Some("e1"), ExpStatus::Scored, None));
            m.insert(e.clone(), an(&e, "gbdt", &["a", "b"], &["LGBMClassifier.num_leaves=31"]));
        }
        let w: Vec<&LedgerRow> = rows.iter().collect();
        let r = report_of(&w, &m, 0, 0, "exploit", Utc::now());
        assert!((r.modeling_share.unwrap() - 1.0 / 7.0).abs() < 1e-9, "{r:?}");
        assert!(r.flags.iter().any(|f| f.starts_with("modeling share")), "{r:?}");
        assert!(!r.flags.iter().any(|f| f.starts_with("top family")), "top family flags only in explore: {r:?}");
        assert_eq!(r.flags.len(), 1);
        assert!(!r.wakes_fresh_eyes());
    }

    #[test]
    fn two_drift_flags_wake_fresh_eyes() {
        let d = tempfile::tempdir().unwrap();
        let ws = Ws { slug: "dr".into(), root: d.path().to_path_buf() };
        std::fs::create_dir_all(ws.jobs_dir()).unwrap();
        let comp = crate::model::Comp { slug: "dr".into(), competition: "c".into(), ..Default::default() };
        store::save_json(&ws.comp_json(), &comp).unwrap();
        // 25 dispatched runs: one pipeline, then re-plumbing of it (same family, same settings),
        // and 10 harness faults among them.
        crate::family::record(&ws, &an("e0001", "gbdt", &["a"], &["LGBMClassifier.n_estimators=500"])).unwrap();
        store::append_jsonl(&ws.ledger(), &row("e0001", None, ExpStatus::Scored, None)).unwrap();
        for i in 2..=25 {
            let e = format!("e{i:04}");
            if i % 2 == 0 && i <= 20 {
                store::append_jsonl(&ws.ledger(), &row(&e, Some("e0001"), ExpStatus::WorkerFailed, Some("interrupted by a harness restart during the worker phase"))).unwrap();
            } else {
                crate::family::record(&ws, &an(&e, "gbdt", &["a"], &["LGBMClassifier.n_estimators=500"])).unwrap();
                store::append_jsonl(&ws.ledger(), &row(&e, Some("e0001"), ExpStatus::Scored, None)).unwrap();
            }
        }
        // 15 scored: not due yet (every 25 scored), but due at a phase change.
        assert!(check(&ws, "explore", false).unwrap().is_none());
        let st = crate::context::load_state(&ws).unwrap();
        assert!(st.drift_fresh.is_none());
        let r = crate::daemon::drift_step(&ws, "explore", true).unwrap().expect("due at a phase change");
        assert_eq!(r.rows, 25);
        assert!(r.flags.len() >= 2, "modeling share, top family, faults: {r:?}");
        assert!(r.wakes_fresh_eyes());
        let st = crate::context::load_state(&ws).unwrap();
        assert!(st.drift_fresh.as_deref().unwrap_or("").starts_with("drift check"), "{:?}", st.drift_fresh);
        assert_eq!(st.drift_at_scored, 15);
        let b = brief_block(&ws);
        assert_eq!(b.lines().count(), 3, "{b}");
        assert!(b.contains("DRIFT CHECK") && b.contains("modeling share 0.07"), "{b}");
        // The counter moved: not due again until 25 more scored runs.
        assert!(check(&ws, "explore", false).unwrap().is_none());
        assert!(due(40, 15, false) && !due(39, 15, false));
    }
}
