//! V1 (docs/wave2-design.md, docs/wave2-critique.md §1-2): seed noise in the acceptance rule.
//!
//! A paired bootstrap over holdout rows holds both prediction files fixed, so it can't see how
//! much a score moves when the same solution trains with another seed. After each promotion
//! the harness queues two **reseeds** of the champion: its solution, unchanged, run as one full
//! kernel with `hk.SEED = comp.seed + k` (k = 1, 2; `RunOpts.seed_offset`).
//!
//! - A reseed is never promoted, never a parent, and never counts toward the epoch's
//!   comparisons (the reuse bar), the stall counter, the family attempts (the tightening bar)
//!   or the diversity quota. It is banked, so blends get seed averaging for free.
//! - σ² of a family is pooled over the reseed pairs of its champions in this split epoch,
//!   centred within each pair (`accept::seed_var_pooled`). The champion's own score is left
//!   out: it was selected for being high, and pairing it with a reseed overstates σ.
//! - Acceptance adds σ²(candidate family) + σ²(champion family) to the variance of the
//!   bootstrap gain (`accept::decide`). A family without pairs yet borrows the pooled σ² of
//!   every family; before any pair exists nothing changes. There is no margin and no steeper
//!   reuse exponent (critique §1: gq's failure was stalling, not false promotions).
//! - Cost: one Kaggle CPU kernel (or the champion's accelerator) per reseed, no Claude tokens.
//!   In explore and exploit a queued reseed takes the next free lane; in converge and
//!   ensemble only a lane no queued idea wants; from endgame on, none.

use crate::model::*;
use crate::paths::Ws;
use crate::store;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

/// Reseeds per promoted champion (two reseeds give one centred degree of freedom).
pub const PER_CHAMPION: u64 = 2;
/// Reseeded champions per family and split epoch: the latest ones are pooled, and no more
/// reseeds are queued for a family that has them.
pub const SETS_PER_FAMILY: usize = 5;
/// Champions waiting for reseeds at once (older ones are dropped when a newer one arrives).
pub const MAX_PENDING_CHAMPIONS: usize = 2;

/// One reseed: written at dispatch, and again with its holdout once applied.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ReseedRec {
    pub exp: String,
    /// The champion reseeded.
    pub src: String,
    pub k: u64,
    #[serde(default)]
    pub split_sha: Option<String>,
    /// The champion's family label (`bucket/rephash`) at dispatch.
    #[serde(default)]
    pub family: Option<String>,
    #[serde(default)]
    pub holdout: Option<f64>,
    pub ts: chrono::DateTime<chrono::Utc>,
}

pub fn path(ws: &Ws) -> std::path::PathBuf {
    ws.root.join("reseeds.jsonl")
}

/// Every reseed, the latest row per exp, in first-seen order.
pub fn all(ws: &Ws) -> Vec<ReseedRec> {
    let rows: Vec<ReseedRec> = store::read_jsonl(&path(ws)).unwrap_or_default();
    let mut order: Vec<String> = vec![];
    let mut m: BTreeMap<String, ReseedRec> = BTreeMap::new();
    for r in rows {
        if !m.contains_key(&r.exp) {
            order.push(r.exp.clone());
        }
        m.insert(r.exp.clone(), r);
    }
    order.into_iter().filter_map(|e| m.remove(&e)).collect()
}

pub fn exps(ws: &Ws) -> HashSet<String> {
    all(ws).into_iter().map(|r| r.exp).collect()
}

pub fn is_reseed(ws: &Ws, exp: &str) -> bool {
    path(ws).exists() && all(ws).iter().any(|r| r.exp == exp)
}

/// The family key σ is pooled by: the model bucket of a family label (`gbdt/1a2b` → `gbdt`).
/// Seed noise is a property of the learner far more than of the columns. Pure.
pub fn family_key(label: Option<&str>) -> Option<String> {
    label.map(|l| l.split('/').next().unwrap_or(l).to_string()).filter(|s| !s.is_empty())
}

/// Parse a queue entry "<src>:<k>". Pure.
pub fn parse_entry(s: &str) -> Option<(String, u64)> {
    let (src, k) = s.rsplit_once(':')?;
    Some((src.to_string(), k.parse().ok()?))
}

/// Queue the reseeds of a new champion. Skipped for scorers without a bootstrap, champions
/// without a solution (harness blends), champions already reseeded or queued, and families
/// that have `SETS_PER_FAMILY` reseeded champions in this split. Returns the entries queued.
pub fn queue_after_promotion(ws: &Ws, comp: &Comp, exp: &str) -> Result<Vec<String>> {
    if !matches!(comp.scorer, ScorerType::Holdout | ScorerType::Adapter) || !ws.exp_dir(exp).join("solution.py").exists() {
        return Ok(vec![]);
    }
    let recs = all(ws);
    if recs.iter().any(|r| r.src == exp) {
        return Ok(vec![]);
    }
    // Seeds fixed in the code (written before the seed lint): a reseed reruns the same seed,
    // measures nothing and only takes a lane.
    if ignores_run_seed(ws, exp) {
        crate::ops::event(ws, "reseed_skipped", serde_json::json!({"champion": exp, "why": "its solution hard-codes its seeds: a reseed would not change them"}))?;
        return Ok(vec![]);
    }
    let st = crate::context::load_state(ws)?;
    let fam = family_key(crate::family::analysis_of(ws, exp).ok().flatten().and_then(|a| a.family).as_deref());
    let sets: HashSet<&str> = recs
        .iter()
        .filter(|r| r.split_sha == st.split_sha && family_key(r.family.as_deref()) == fam && fam.is_some())
        .map(|r| r.src.as_str())
        .collect();
    if sets.len() >= SETS_PER_FAMILY {
        return Ok(vec![]);
    }
    // A family whose reseed reproduced its champion's score exactly is deterministic: another
    // seed measures nothing and only takes a lane.
    if fam.is_some() && deterministic_srcs(ws, &recs).iter().any(|src| recs.iter().any(|r| &r.src == src && family_key(r.family.as_deref()) == fam)) {
        crate::ops::event(ws, "reseed_skipped", serde_json::json!({"champion": exp, "why": "deterministic family: an earlier reseed matched its champion exactly"}))?;
        return Ok(vec![]);
    }
    let entries: Vec<String> = (1..=PER_CHAMPION).map(|k| format!("{exp}:{k}")).collect();
    let queued = crate::context::update_state(ws, |s| {
        if s.reseed_queue.iter().any(|e| parse_entry(e).map(|(src, _)| src == exp).unwrap_or(false)) {
            return vec![];
        }
        let mut srcs: Vec<String> = vec![];
        for e in &s.reseed_queue {
            if let Some((src, _)) = parse_entry(e) {
                if !srcs.contains(&src) {
                    srcs.push(src);
                }
            }
        }
        while srcs.len() >= MAX_PENDING_CHAMPIONS {
            let old = srcs.remove(0);
            s.reseed_queue.retain(|e| parse_entry(e).map(|(src, _)| src != old).unwrap_or(false));
        }
        s.reseed_queue.extend(entries.iter().cloned());
        entries.clone()
    })?;
    if !queued.is_empty() {
        crate::ops::event(ws, "reseed_queued", serde_json::json!({"champion": exp, "reseeds": queued}))?;
    }
    Ok(queued)
}

/// May a queued reseed take a free lane now? Explore and exploit: yes. Converge and
/// ensemble: only when no idea is waiting (never displaces one). Later: no. Pure.
pub fn lane_allowed(phase: &str, idea_waiting: bool) -> bool {
    match phase {
        "explore" | "exploit" | "onboard" => true,
        "converge" | "ensemble" => !idea_waiting,
        _ => false,
    }
}

/// Take the next queued reseed whose champion still has a solution and was scored in the
/// current split epoch. Stale entries go: a reseed of a champion from before a CV change would
/// measure seed noise under a split it was never selected on.
pub fn take_next(ws: &Ws) -> Result<Option<(String, u64)>> {
    let since = crate::cv::load_epoch(ws).ok().and_then(|e| e.started);
    let rows: Vec<crate::model::LedgerRow> = crate::store::read_jsonl(&ws.ledger()).unwrap_or_default();
    crate::context::update_state(ws, |s| {
        while !s.reseed_queue.is_empty() {
            let e = s.reseed_queue.remove(0);
            if let Some((src, k)) = parse_entry(&e) {
                if ws.exp_dir(&src).join("solution.py").exists() && in_epoch(&rows, &src, since) {
                    return Some((src, k));
                }
            }
        }
        None
    })
}

/// Was `exp` scored in the epoch that started at `since` (no epoch start: always)? Pure.
pub fn in_epoch(rows: &[crate::model::LedgerRow], exp: &str, since: Option<chrono::DateTime<chrono::Utc>>) -> bool {
    match since {
        None => true,
        Some(t) => rows.iter().rev().find(|r| r.exp == exp).map(|r| r.ts >= t).unwrap_or(false),
    }
}

pub fn record_dispatch(ws: &Ws, exp: &str, src: &str, k: u64) -> Result<()> {
    let split_sha = crate::context::load_state(ws)?.split_sha;
    let family = crate::family::analysis_of(ws, src).ok().flatten().and_then(|a| a.family);
    store::append_jsonl(&path(ws), &ReseedRec { exp: exp.into(), src: src.into(), k, split_sha, family, holdout: None, ts: now() })
}

pub fn record_score(ws: &Ws, exp: &str, holdout: f64) -> Result<()> {
    let Some(mut r) = all(ws).into_iter().find(|r| r.exp == exp) else { return Ok(()) };
    r.holdout = Some(holdout);
    r.ts = now();
    store::append_jsonl(&path(ws), &r)?;
    // Same score as the champion to the last bit: the pipeline ignores the seed. Drop the
    // champion's other queued reseeds instead of spending lanes on copies.
    if champion_holdout(ws, &r.src) == Some(holdout) {
        let src = r.src.clone();
        let dropped = crate::context::update_state(ws, |s| {
            let before = s.reseed_queue.len();
            s.reseed_queue.retain(|e| parse_entry(e).map(|(x, _)| x != src).unwrap_or(true));
            before - s.reseed_queue.len()
        })?;
        crate::ops::event(ws, "reseed_deterministic", serde_json::json!({"champion": r.src, "reseed": exp, "holdout": holdout, "dropped": dropped}))?;
    }
    Ok(())
}

/// The champion's own holdout (its latest ledger row).
fn champion_holdout(ws: &Ws, src: &str) -> Option<f64> {
    let rows: Vec<crate::model::LedgerRow> = store::read_jsonl(&ws.ledger()).unwrap_or_default();
    rows.iter().rev().find(|r| r.exp == src).and_then(|r| r.holdout)
}

/// A solution that fixes its own seeds (`cv::lint_seeds`): its reseeds can't differ, so an
/// identical reseed says nothing about determinism.
pub fn ignores_run_seed(ws: &Ws, exp: &str) -> bool {
    std::fs::read_to_string(ws.exp_dir(exp).join("solution.py")).map(|s| !crate::cv::lint_seeds(&s, false).is_empty()).unwrap_or(false)
}

/// Champions whose reseed scored exactly what they scored (deterministic pipelines). A champion
/// whose solution hard-codes its seeds is not one: its reseed never changed the seed.
fn deterministic_srcs(ws: &Ws, recs: &[ReseedRec]) -> Vec<String> {
    let rows: Vec<crate::model::LedgerRow> = store::read_jsonl(&ws.ledger()).unwrap_or_default();
    let mut out: Vec<String> = vec![];
    for r in recs {
        let champ = rows.iter().rev().find(|x| x.exp == r.src).and_then(|x| x.holdout);
        if r.holdout.is_some() && r.holdout == champ && !out.contains(&r.src) && !ignores_run_seed(ws, &r.src) {
            out.push(r.src.clone());
        }
    }
    out
}

/// σ² per family key and pooled over every family, from the reseeds of this split's champions
/// (the latest `SETS_PER_FAMILY` reseeded champions per family). Pure.
pub fn family_vars(recs: &[ReseedRec], split_sha: Option<&str>) -> (BTreeMap<String, (f64, usize)>, Option<(f64, usize)>) {
    // family -> [src in first-seen order], src -> scores
    let mut fams: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut scores: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    for r in recs.iter().filter(|r| r.split_sha.as_deref() == split_sha) {
        let (Some(f), Some(h)) = (family_key(r.family.as_deref()), r.holdout) else { continue };
        let srcs = fams.entry(f).or_default();
        if !srcs.contains(&r.src) {
            srcs.push(r.src.clone());
        }
        scores.entry(r.src.clone()).or_default().push(h);
    }
    let mut per = BTreeMap::new();
    let mut every: Vec<Vec<f64>> = vec![];
    for (f, srcs) in fams {
        let groups: Vec<Vec<f64>> = srcs.iter().rev().filter_map(|s| scores.get(s).cloned()).filter(|g| g.len() >= 2).take(SETS_PER_FAMILY).collect();
        if let Some(v) = crate::accept::seed_var_pooled(&groups) {
            per.insert(f, v);
        }
        every.extend(groups);
    }
    (per, crate::accept::seed_var_pooled(&every))
}

/// The seed variance of a candidate's gain over the champion: σ²(candidate's family) +
/// σ²(champion's family), each the family's own estimate when it has one, else the pooled
/// one, else 0. Returns (variance, a note for the card). Pure.
pub fn gain_var(per: &BTreeMap<String, (f64, usize)>, pooled: Option<(f64, usize)>, cand_family: Option<&str>, champ_family: Option<&str>) -> (f64, String) {
    let one = |label: Option<&str>| -> (f64, String) {
        let key = family_key(label);
        match key.as_ref().and_then(|k| per.get(k).map(|v| (k, v))) {
            Some((k, (v, df))) => (*v, format!("{k}: sd {:.6} ({df} df)", v.sqrt())),
            None => match pooled {
                Some((v, df)) => (v, format!("{}: pooled sd {:.6} ({df} df)", key.unwrap_or_else(|| "?".into()), v.sqrt())),
                None => (0.0, String::new()),
            },
        }
    };
    let (a, na) = one(cand_family);
    let (b, nb) = one(champ_family);
    if a + b <= 0.0 {
        return (0.0, "no reseed pairs yet: seed noise not counted".into());
    }
    (a + b, format!("seed variance added: candidate {na}; champion {nb}"))
}

/// `gain_var` for this workspace's current split.
pub fn gain_var_ws(ws: &Ws, split_sha: Option<&str>, cand_family: Option<&str>, champ_family: Option<&str>) -> (f64, String) {
    let (per, pooled) = family_vars(&all(ws), split_sha);
    gain_var(&per, pooled, cand_family, champ_family)
}

#[cfg(test)]
mod tests {

    #[test]
    fn reseeds_from_an_old_epoch_are_stale() {
        let t0 = chrono::Utc::now();
        let row = |exp: &str, ts| crate::model::LedgerRow {
            exp: exp.into(), ts, idea: String::new(), parent: None, status: crate::model::ExpStatus::Scored, holdout: Some(0.8), pred_hash: None, runtime_s: None,
            kernel_ref: None, failure: None, notes: String::new(), usage: crate::model::Usage::default(), debug_rounds: 0, spot_check: None,
            banked: false, champion: false, kit_sha: None, family: None,
            public_inputs: vec![],
        };
        let rows = vec![row("e0001", t0 - chrono::Duration::hours(2)), row("e0005", t0 + chrono::Duration::minutes(5))];
        assert!(in_epoch(&rows, "e0001", None), "no epoch start: always");
        assert!(!in_epoch(&rows, "e0001", Some(t0)), "scored before the CV change");
        assert!(in_epoch(&rows, "e0005", Some(t0)));
        assert!(!in_epoch(&rows, "e0009", Some(t0)), "unknown champion");
    }
    use super::*;

    #[test]
    fn a_reseed_that_matches_its_champion_exactly_drops_the_rest() {
        let d = tempfile::tempdir().unwrap();
        let ws = crate::paths::Ws { slug: "rs".into(), root: d.path().to_path_buf() };
        std::fs::create_dir_all(ws.jobs_dir()).unwrap();
        let row = crate::model::LedgerRow {
            exp: "e0004".into(), ts: chrono::Utc::now(), idea: String::new(), parent: None, status: crate::model::ExpStatus::Scored, holdout: Some(0.3817631696849651), pred_hash: None, runtime_s: None,
            kernel_ref: None, failure: None, notes: String::new(), usage: crate::model::Usage::default(), debug_rounds: 0, spot_check: None,
            banked: true, champion: true, kit_sha: None, family: None, public_inputs: vec![],
        };
        crate::store::append_jsonl(&ws.ledger(), &row).unwrap();
        crate::context::update_state(&ws, |s| s.reseed_queue = vec!["e0004:2".into(), "e0009:1".into()]).unwrap();
        record_dispatch(&ws, "e0005", "e0004", 1).unwrap();
        record_score(&ws, "e0005", 0.3817631696849651).unwrap();
        let q = crate::context::load_state(&ws).unwrap().reseed_queue;
        assert_eq!(q, vec!["e0009:1".to_string()], "the champion's other reseed is dropped, others stay");
        assert_eq!(deterministic_srcs(&ws, &all(&ws)), vec!["e0004".to_string()]);
    }

    fn rec(exp: &str, src: &str, fam: &str, h: Option<f64>, sha: &str) -> ReseedRec {
        ReseedRec { exp: exp.into(), src: src.into(), k: 1, split_sha: Some(sha.into()), family: Some(fam.into()), holdout: h, ts: now() }
    }

    #[test]
    fn family_variance_pools_pairs_and_borrows_when_missing() {
        let recs = vec![
            rec("e10", "e1", "gbdt/aa", Some(0.80), "s"),
            rec("e11", "e1", "gbdt/aa", Some(0.82), "s"),
            rec("e12", "e2", "gbdt/bb", Some(0.84), "s"),
            rec("e13", "e2", "gbdt/bb", Some(0.84), "s"),
            rec("e14", "e3", "linear/cc", Some(0.70), "s"),
            // one reseed only: no degree of freedom
            rec("e15", "e4", "nn/dd", Some(0.75), "s"),
            // another split: ignored
            rec("e16", "e5", "nn/ee", Some(0.5), "old"),
            rec("e17", "e5", "nn/ee", Some(0.9), "old"),
        ];
        let (per, pooled) = family_vars(&recs, Some("s"));
        let (v, df) = per["gbdt"];
        assert_eq!(df, 2);
        assert!((v - 0.0002 / 2.0).abs() < 1e-12, "{v}");
        assert!(!per.contains_key("nn") && !per.contains_key("linear"));
        assert_eq!(pooled.unwrap().1, 2);
        let (g, note) = gain_var(&per, pooled, Some("gbdt/zz"), Some("nn/dd"));
        assert!((g - 2.0 * 0.0001).abs() < 1e-12, "own + pooled: {g} {note}");
        let (z, note) = gain_var(&BTreeMap::new(), None, Some("gbdt/aa"), Some("gbdt/aa"));
        assert_eq!(z, 0.0);
        assert!(note.contains("not counted"));
    }

    #[test]
    fn lanes_for_reseeds_by_phase() {
        assert!(lane_allowed("explore", true) && lane_allowed("exploit", true));
        assert!(!lane_allowed("converge", true) && lane_allowed("converge", false));
        assert!(!lane_allowed("endgame", false) && !lane_allowed("closed", false));
        assert_eq!(parse_entry("e0012:2"), Some(("e0012".into(), 2)));
        assert_eq!(parse_entry("e0012"), None);
        assert_eq!(family_key(Some("gbdt/12ab")), Some("gbdt".into()));
    }
}
