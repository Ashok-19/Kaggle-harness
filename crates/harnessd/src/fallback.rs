//! Fallback detector: a run that reproduces a public notebook under settings the notebook
//! can't run in (a GPU notebook on CPU, a timeout cut below the notebook limit) measures the
//! notebook's fallback, not the notebook. CASMI e0007/e0008 scored exactly the old baseline
//! that way and were recorded as results.
//!
//! - `judge` (pure) decides from the run's settings, never from log text: libraries print
//!   "falling back" all the time, and the log is only a tail.
//! - Predictions identical (same hash, same split) to an earlier run that is not the run's
//!   declared source make the row `Fallback`: never promoted, banked or counted as a family
//!   attempt. Wrong settings without identical predictions keep the row a result.
//! - One automatic correction per (notebook, cause): a harness rerun of the run on its GPU or
//!   at the notebook time limit (`step::queue_rerun`). A correction that is still a fallback is
//!   recorded and notified, never corrected again.
//! - `fallbacks.jsonl` (latest record per exp wins) is the dedupe record and the self-audit's
//!   cursor.

use crate::model::{Comp, ExpMeta, LedgerRow};
use crate::ops;
use crate::paths::Ws;
use crate::store;
use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;

/// Failure text of a `Fallback` row (`famkey::harness_fault` matches it: no family attempt).
pub const FAILURE_PREFIX: &str = "fallback measured";
/// A run that used this share of a timeout below the notebook limit was cut by time.
pub const TIME_USED: f64 = 0.8;
/// The notebook limit for the time check (hours, capped by the competition's CPU limit).
pub const NOTEBOOK_LIMIT_H: f64 = 12.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cause {
    Gpu,
    Time,
    Unknown,
}

/// The facts `judge` needs about one scored run.
#[derive(Clone, Debug, Default)]
pub struct Ev {
    /// The public notebook the run reproduces (None: not a reproduction, never judged).
    pub notebook: Option<String>,
    pub gpu_notebook: bool,
    pub on_gpu: bool,
    pub timeout_s: Option<u64>,
    pub elapsed_s: f64,
    pub max_timeout_s: u64,
    /// An earlier run with the same predictions on the same split (not the declared source).
    pub identical_to: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Verdict {
    pub notebook: String,
    pub cause: Cause,
    pub identical_to: Option<String>,
    pub evidence: String,
}

impl Verdict {
    /// Identical predictions: the run measured nothing new.
    pub fn invalid(&self) -> bool {
        self.identical_to.is_some()
    }
}

/// Test-pass check: a holdout pass that takes at least this long ...
pub const PASS_MIN_HOLDOUT_S: f64 = 60.0;
/// ... with a test pass below this share of its time per unit: the submission came from a
/// cheaper path (a time-budget fallback, a cached baseline) than the model the holdout scored.
pub const PASS_RATIO: f64 = 0.15;

/// Pure, any competition with a holdout predicted in two calls (a merged adapter run has one
/// call and no per-pass timings: it can't have the gap). The kit runs the test pass first, so a warm-up or a
/// cache fill lands on the test pass and can only make it slower: a test pass far faster per
/// unit than the holdout pass means the two passes ran different code. Some(evidence) when so.
pub fn pass_gap(hold_s: Option<f64>, n_hold: Option<u64>, test_s: Option<f64>, n_test: Option<u64>, batched: bool) -> Option<String> {
    let (hs, nh, ts, nt) = (hold_s?, n_hold? as f64, test_s?, n_test? as f64);
    if batched || hs < PASS_MIN_HOLDOUT_S || nh < 1.0 || nt < 1.0 {
        return None;
    }
    let (h, t) = (hs / nh, ts / nt);
    (t < PASS_RATIO * h).then(|| {
        format!("the test pass took {t:.3} s per unit against {h:.3} s on the holdout ({ts:.0} s for {nt:.0} units vs {hs:.0} s for {nh:.0}): the submission was not predicted by the model the holdout scored")
    })
}

/// Pure. None when the run is not a reproduction or nothing is wrong.
pub fn judge(ev: &Ev) -> Option<Verdict> {
    let nb = ev.notebook.clone()?;
    let (cause, why) = if ev.gpu_notebook && !ev.on_gpu {
        (Cause::Gpu, format!("reproduces the GPU notebook {nb} but ran on CPU"))
    } else if let Some(t) = ev.timeout_s.filter(|t| *t < ev.max_timeout_s && ev.elapsed_s >= TIME_USED * *t as f64) {
        (Cause::Time, format!("reproduces {nb} and used {:.0} of its {t} s timeout, below the notebook limit of {} s", ev.elapsed_s, ev.max_timeout_s))
    } else {
        (Cause::Unknown, format!("reproduces {nb}"))
    };
    if cause == Cause::Unknown && ev.identical_to.is_none() {
        return None;
    }
    let evidence = match &ev.identical_to {
        Some(x) => format!("{why}; its predictions are identical to {x}'s"),
        None => why,
    };
    Some(Verdict { notebook: nb, cause, identical_to: ev.identical_to.clone(), evidence })
}

/// The notebook a verdict names: the GPU notebook when one of the run's notebooks needs a GPU
/// (the dedupe key of corrections), else the first notebook it reproduces.
pub fn judged_notebook(ws: &Ws, meta: &ExpMeta) -> (Option<String>, bool) {
    match crate::nbinputs::needs_gpu(ws, meta) {
        Some(nb) => (Some(nb), true),
        None => (notebook_of(meta), false),
    }
}

/// The public notebook an experiment reproduces (not external data or earlier work).
pub fn notebook_of(meta: &ExpMeta) -> Option<String> {
    meta.public_inputs.iter().map(|i| i.notebook.as_str()).find(|n| !n.is_empty() && !n.starts_with("xdata:") && !n.starts_with("prior:")).map(String::from)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Rec {
    pub ts: DateTime<Utc>,
    pub exp: String,
    pub notebook: String,
    pub cause: Cause,
    #[serde(default)]
    pub identical_to: Option<String>,
    pub evidence: String,
    /// The correction idea queued for this run.
    #[serde(default)]
    pub correction: Option<String>,
    /// What `correct` decided ("" = not yet).
    #[serde(default)]
    pub note: String,
}

fn path(ws: &Ws) -> std::path::PathBuf {
    ws.root.join("fallbacks.jsonl")
}

/// Latest record per experiment.
pub fn all(ws: &Ws) -> BTreeMap<String, Rec> {
    let rows: Vec<Rec> = store::read_jsonl(&path(ws)).unwrap_or_default();
    rows.into_iter().map(|r| (r.exp.clone(), r)).collect()
}

fn append(ws: &Ws, r: &Rec) -> Result<()> {
    store::append_jsonl(&path(ws), r)
}

/// An earlier scored run with the same prediction hash on the same split. The declared
/// source of a rerun or reseed is exempt (identical on purpose), unless the source was itself
/// a fallback: then the correction failed.
pub fn identical_to(ws: &Ws, exp: &str, pred_hash: Option<&str>, split_sha: Option<&str>, source: Option<&str>) -> Option<String> {
    let h = pred_hash.filter(|h| !h.is_empty())?;
    let rows: Vec<LedgerRow> = store::read_jsonl(&ws.ledger()).unwrap_or_default();
    let fallbacks = all(ws);
    rows.iter()
        .filter(|r| r.exp != exp && r.pred_hash.as_deref() == Some(h))
        .filter(|r| matches!(r.status, crate::model::ExpStatus::Scored | crate::model::ExpStatus::Fallback))
        .filter(|r| Some(r.exp.as_str()) != source || fallbacks.contains_key(&r.exp))
        .find(|r| {
            let card: serde_json::Value = store::load_json(&ws.cards_dir().join(format!("{}.json", r.exp))).unwrap_or_default();
            card["split_sha"].as_str() == split_sha
        })
        .map(|r| r.exp.clone())
}

/// Judge a live run (step::finish_with) and record the verdict; the correction waits for the
/// committed row (`correct`).
#[allow(clippy::too_many_arguments)]
pub fn check(ws: &Ws, comp: &Comp, meta: &ExpMeta, on_gpu: bool, timeout_s: Option<u64>, elapsed_s: f64, pred_hash: Option<&str>, split_sha: Option<&str>, source: Option<&str>) -> Result<Option<Verdict>> {
    let (notebook, gpu_notebook) = judged_notebook(ws, meta);
    let ev = Ev {
        notebook,
        gpu_notebook,
        on_gpu,
        timeout_s,
        elapsed_s,
        max_timeout_s: crate::kernel::full_timeout_for(comp, Some(NOTEBOOK_LIMIT_H)),
        identical_to: None,
    };
    if ev.notebook.is_none() {
        return Ok(None);
    }
    let ev = Ev { identical_to: identical_to(ws, &meta.exp, pred_hash, split_sha, source), ..ev };
    let Some(v) = judge(&ev) else { return Ok(None) };
    append(ws, &Rec { ts: Utc::now(), exp: meta.exp.clone(), notebook: v.notebook.clone(), cause: v.cause, identical_to: v.identical_to.clone(), evidence: v.evidence.clone(), correction: None, note: String::new() })?;
    ops::event(ws, "fallback_detected", json!({"exp": meta.exp, "notebook": v.notebook, "cause": v.cause, "invalid": v.invalid(), "evidence": v.evidence}))?;
    Ok(Some(v))
}

/// After the row is committed: queue the one correction for its (notebook, cause), or record
/// why not. `idea_id` is the idea the row ran (a correction idea when it is one).
pub fn correct(ws: &Ws, exp: &str, idea_id: Option<&str>) -> Result<()> {
    let recs = all(ws);
    let Some(mut r) = recs.get(exp).cloned() else { return Ok(()) };
    if !r.note.is_empty() {
        return Ok(());
    }
    let was_correction = idea_id.is_some() && recs.values().any(|x| x.correction.as_deref() == idea_id);
    let done = recs.values().find(|x| x.exp != exp && x.notebook == r.notebook && x.cause == r.cause && x.correction.is_some());
    if was_correction {
        r.note = "the correction itself measured a fallback: not corrected again".into();
        ops::notify(&format!("hk {}: correction still a fallback", ws.slug), &format!("{exp}: {}. The harness won't rerun it again; the strategist sees it as a fallback.", r.evidence));
    } else if r.cause == Cause::Unknown {
        r.note = "no automatic correction: the cause is not in the run's settings".into();
        ops::notify(&format!("hk {}: fallback measured", ws.slug), &format!("{exp}: {}. The row is not a result; the cause is not the GPU or the time limit.", r.evidence));
    } else if let Some(d) = done {
        r.note = format!("already corrected by {} ({})", d.correction.clone().unwrap_or_default(), d.exp);
    } else {
        let (reason, runtime_h) = match r.cause {
            Cause::Gpu => ("fallback correction: on the GPU its notebook needs", None),
            _ => ("fallback correction: at the notebook time limit", Some(NOTEBOOK_LIMIT_H)),
        };
        match crate::step::queue_rerun(ws, exp, reason, runtime_h) {
            Ok(id) => {
                r.note = format!("queued correction {id}");
                r.correction = Some(id.clone());
                ops::event(ws, "fallback_corrected", json!({"exp": exp, "idea": id, "cause": r.cause}))?;
            }
            Err(e) => r.note = format!("correction not queued: {e:#}"),
        }
    }
    r.ts = Utc::now();
    append(ws, &r)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev() -> Ev {
        Ev { notebook: Some("bob/nb".into()), gpu_notebook: false, on_gpu: false, timeout_s: Some(10800), elapsed_s: 600.0, max_timeout_s: 31500, identical_to: None }
    }

    #[test]
    fn judge_reads_settings_and_identical_predictions() {
        assert_eq!(judge(&Ev { notebook: None, gpu_notebook: true, ..ev() }), None, "not a reproduction");
        assert_eq!(judge(&ev()), None, "a fine reproduction");
        let g = judge(&Ev { gpu_notebook: true, ..ev() }).unwrap();
        assert_eq!((g.cause, g.invalid()), (Cause::Gpu, false));
        assert_eq!(judge(&Ev { gpu_notebook: true, on_gpu: true, ..ev() }), None);
        let t = judge(&Ev { elapsed_s: 10000.0, ..ev() }).unwrap();
        assert_eq!(t.cause, Cause::Time);
        assert_eq!(judge(&Ev { elapsed_s: 10000.0, timeout_s: Some(31500), ..ev() }), None, "already at the notebook limit");
        let i = judge(&Ev { identical_to: Some("e0004".into()), ..ev() }).unwrap();
        assert_eq!((i.cause, i.invalid()), (Cause::Unknown, true));
        let gi = judge(&Ev { gpu_notebook: true, identical_to: Some("e0004".into()), ..ev() }).unwrap();
        assert_eq!((gi.cause, gi.invalid()), (Cause::Gpu, true));
        assert!(gi.evidence.contains("e0004"));
    }

    #[test]
    fn a_gpu_notebook_fallback_is_flagged_corrected_once_and_a_failed_correction_is_final() {
        use crate::model::{ExpStatus, PublicInput, SourceKind};
        let d = tempfile::tempdir().unwrap();
        let ws = Ws { slug: "fb".into(), root: d.path().to_path_buf() };
        std::fs::create_dir_all(ws.jobs_dir()).unwrap();
        std::fs::create_dir_all(ws.cards_dir()).unwrap();
        let comp = Comp::default();
        let nb = crate::corpus::CorpusEntry { kref: "bob/nb".into(), first_seen: Utc::now(), enable_gpu: Some(true), ..Default::default() };
        crate::corpus::save_index(&ws, &[nb]).unwrap();
        let meta = |exp: &str| ExpMeta { exp: exp.into(), public_inputs: vec![PublicInput { reference: "x/pool".into(), kind: SourceKind::Dataset, notebook: "bob/nb".into() }], ..Default::default() };
        let row = |exp: &str, h: &str| {
            let mut r = crate::step::base_row_pub(&ExpMeta { exp: exp.into(), ..Default::default() }, ExpStatus::Scored, None);
            r.pred_hash = Some(h.into());
            store::append_jsonl(&ws.ledger(), &r).unwrap();
            store::save_json(&ws.cards_dir().join(format!("{exp}.json")), &json!({"split_sha": "s1"})).unwrap();
        };
        row("e0004", "h1");
        for e in ["e0007", "e0008"] {
            std::fs::create_dir_all(ws.exp_dir(e)).unwrap();
            std::fs::write(ws.exp_dir(e).join("solution.py"), "x=1\n").unwrap();
        }
        // Same predictions as e0004 on another split, or from its declared source: not identical.
        assert_eq!(identical_to(&ws, "e0007", Some("h1"), Some("s2"), None), None);
        assert_eq!(identical_to(&ws, "e0007", Some("h1"), Some("s1"), Some("e0004")), None);
        // e0007: the GPU notebook on CPU, predictions identical to e0004 → a fallback, corrected.
        let v = check(&ws, &comp, &meta("e0007"), false, Some(10800), 600.0, Some("h1"), Some("s1"), None).unwrap().unwrap();
        assert_eq!((v.cause, v.invalid(), v.identical_to.as_deref()), (Cause::Gpu, true, Some("e0004")));
        correct(&ws, "e0007", None).unwrap();
        let id = all(&ws)["e0007"].correction.clone().expect("a correction is queued");
        let idea = crate::ideas::list(&ws).unwrap().into_iter().find(|i| i.id == id).unwrap();
        assert_eq!(idea.draft.refs, vec!["rerun:e0007".to_string()]);
        // e0008: the same notebook and cause → no second correction.
        check(&ws, &comp, &meta("e0008"), false, Some(10800), 600.0, Some("h2"), Some("s1"), None).unwrap().unwrap();
        correct(&ws, "e0008", None).unwrap();
        assert!(all(&ws)["e0008"].correction.is_none() && all(&ws)["e0008"].note.contains("already corrected"));
        assert_eq!(crate::ideas::list(&ws).unwrap().len(), 1);
        // The correction run is still a fallback → recorded as final, nothing queued.
        row("e0007", "h1");
        check(&ws, &comp, &meta("e0018"), false, Some(32400), 600.0, Some("h1"), Some("s1"), Some("e0007")).unwrap().unwrap();
        correct(&ws, "e0018", Some(&id)).unwrap();
        assert!(all(&ws)["e0018"].note.contains("correction itself"));
        assert_eq!(crate::ideas::list(&ws).unwrap().len(), 1);
        // Two notebooks, the GPU one second: the verdict names the GPU notebook (the dedupe key).
        let two = ExpMeta { exp: "e0010".into(), public_inputs: vec![
            PublicInput { reference: "y/other".into(), kind: SourceKind::Dataset, notebook: "carol/cpu".into() },
            PublicInput { reference: "x/pool".into(), kind: SourceKind::Dataset, notebook: "bob/nb".into() }], ..Default::default() };
        assert_eq!(check(&ws, &comp, &two, false, Some(32400), 600.0, Some("h7"), Some("s1"), None).unwrap().unwrap().notebook, "bob/nb");
        // A fine reproduction on its GPU leaves no record.
        assert!(check(&ws, &comp, &meta("e0019"), true, Some(32400), 600.0, Some("h9"), Some("s1"), None).unwrap().is_none());
        assert!(!all(&ws).contains_key("e0019"));
        assert!(crate::famkey::harness_fault(&format!("{FAILURE_PREFIX}: x")));
        // Pre-push check: a GPU notebook's reproduction never goes out on CPU unless cpu_ok; a
        // CPU reproduction gets the notebook limit; other runs are untouched.
        let max = crate::kernel::full_timeout_for(&comp, Some(NOTEBOOK_LIMIT_H));
        let why = crate::step::push_check(&ws, &comp, &meta("e0020"), false, false, 10800).unwrap_err();
        assert!(why.contains("bob/nb") && crate::famkey::harness_fault(&why), "{why}");
        assert_eq!(crate::step::push_check(&ws, &comp, &meta("e0020"), false, true, 10800), Ok(10800u64.max(max)));
        assert_eq!(crate::step::push_check(&ws, &comp, &meta("e0020"), true, false, 32400), Ok(32400));
        assert_eq!(crate::step::push_check(&ws, &comp, &ExpMeta { exp: "e0021".into(), ..Default::default() }, false, false, 10800), Ok(10800));
    }
    #[test]
    fn a_much_faster_test_pass_is_a_fallback() {
        // e0022's shape: a 911-unit holdout through the full pipeline, 400 test units through the fallback.
        assert!(pass_gap(Some(20000.0), Some(911), Some(60.0), Some(400), false).is_some());
        // Same speed per unit (any size, any competition): fine.
        assert!(pass_gap(Some(900.0), Some(900), Some(400.0), Some(400), false).is_none());
        // A test pass slower per unit (it carries the warm-up): fine.
        assert!(pass_gap(Some(100.0), Some(1000), Some(300.0), Some(1000), false).is_none());
        // A short holdout pass is noise; time-keyed batches aren't comparable; old kits report nothing.
        assert!(pass_gap(Some(30.0), Some(1000), Some(0.1), Some(1000), false).is_none());
        assert!(pass_gap(Some(20000.0), Some(911), Some(60.0), Some(400), true).is_none());
        assert!(pass_gap(None, Some(911), Some(60.0), Some(400), false).is_none());
        // Tabular shape: 50k holdout rows at 2 ms, 100k test rows at 0.1 ms.
        assert!(pass_gap(Some(100.0), Some(50000), Some(10.0), Some(100000), false).is_some());
    }

}
