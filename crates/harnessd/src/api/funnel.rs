//! `stages.funnel` (docs/app-visual.md (b), M7): from `stages.jsonl`, how many experiments
//! reached each stage, how many stopped there (their last failure) and why, and how many are in
//! a stage now. Cached per workspace on the file's length and mtime.

use super::glance::{file_key, FileKey};
use super::{Api, ApiErr, R};
use hk_proto::{self as p, stages as st};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// The funnel of a set of transitions (pure). `objective`: label `full` "Build" and `score`
/// "Verify". Stages nobody reached are left out.
pub fn funnel(rows: &[p::ExpStage], objective: bool) -> Vec<p::FunnelStage> {
    // Per experiment, in file order: stages reached, the stage of its last failure, and the stage
    // it is in now (a start with nothing after it).
    let mut per: BTreeMap<&str, (Vec<&str>, Option<(&str, &str)>, Option<&str>)> = BTreeMap::new();
    for r in rows {
        let e = per.entry(r.exp.as_str()).or_default();
        let stage = r.stage.as_str();
        if !st::ALL.contains(&stage) {
            continue;
        }
        if !e.0.contains(&stage) {
            e.0.push(stage);
        }
        match r.status.as_str() {
            st::FAILED => {
                e.1 = Some((stage, r.detail.as_str()));
                e.2 = None;
            }
            // It moved on after a failure (a debug round): that failure was not where it stopped.
            st::STARTED => {
                e.1 = None;
                e.2 = Some(stage);
            }
            _ => {
                e.1 = None;
                if e.2 == Some(stage) {
                    e.2 = None;
                }
            }
        }
    }
    let label = |s: &str| -> String {
        match (s, objective) {
            (st::FULL, true) => "Build".into(),
            (st::SCORE, true) => "Verify".into(),
            (st::FULL, false) => "Full run".into(),
            (st::SCORE, false) => "Holdout".into(),
            (st::APPLIED, _) => "Applied".into(),
            (o, _) => {
                let mut c = o.chars();
                c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
            }
        }
    };
    st::ALL
        .iter()
        .filter_map(|s| {
            let reached = per.values().filter(|v| v.0.contains(s)).count() as u32;
            if reached == 0 {
                return None;
            }
            let stops: Vec<&str> = per.values().filter_map(|v| v.1.filter(|(fs, _)| fs == s).map(|(_, d)| d)).collect();
            let running = per.values().filter(|v| v.2 == Some(*s)).count() as u32;
            // The reasons: the detail up to its first ':' or 60 characters, most common first.
            let mut counts: HashMap<String, u32> = HashMap::new();
            for d in &stops {
                let d = d.trim();
                let key = if d.is_empty() { "no detail".to_string() } else { crate::kickoff::clip(d.split(" — ").next().unwrap_or(d), 60) };
                *counts.entry(key).or_default() += 1;
            }
            let mut reasons: Vec<(String, u32)> = counts.into_iter().collect();
            reasons.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
            reasons.truncate(3);
            Some(p::FunnelStage { stage: s.to_string(), label: label(s), reached, stopped: stops.len() as u32, running, reasons })
        })
        .collect()
}

type Cache = HashMap<PathBuf, (FileKey, Arc<p::Funnel>)>;
static CACHE: Mutex<Option<Cache>> = Mutex::new(None);

pub fn stages_funnel(api: &Arc<Api>, s: p::Slug) -> R<p::Funnel> {
    let ws = api.ws(&s.slug)?;
    let path = crate::stages::path(&ws);
    let key = file_key(&[path.clone(), ws.ledger()]);
    if let Some((k, f)) = CACHE.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|m| m.get(&ws.root)) {
        if *k == key {
            return Ok((**f).clone());
        }
    }
    let c = crate::ops::load_comp(&ws).map_err(ApiErr::from)?;
    let rows: Vec<p::ExpStage> = crate::store::read_jsonl(&path).unwrap_or_default();
    let tracked = rows.iter().map(|r| r.exp.as_str()).collect::<std::collections::HashSet<_>>().len() as u32;
    let f = Arc::new(p::Funnel { slug: s.slug.clone(), tracked, experiments: super::views::ledger_rows(&ws).len() as u32, stages: funnel(&rows, c.objective.is_some()) });
    CACHE.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(ws.root.clone(), (key, f.clone()));
    Ok((*f).clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(exp: &str, stage: &str, status: &str, detail: &str) -> p::ExpStage {
        p::ExpStage { exp: exp.into(), stage: stage.into(), status: status.into(), detail: detail.into(), ts: "t".into(), ..Default::default() }
    }

    #[test]
    fn reached_stopped_running() {
        let rows = vec![
            r("e1", "worker", "started", ""), r("e1", "worker", "done", ""), r("e1", "lint", "started", ""), r("e1", "lint", "failed", "lint: hard-coded .cuda()"),
            r("e2", "worker", "started", ""), r("e2", "worker", "done", ""), r("e2", "lint", "done", ""), r("e2", "smoke", "started", ""), r("e2", "smoke", "done", ""), r("e2", "full", "started", ""),
            r("e3", "worker", "started", ""), r("e3", "worker", "done", ""), r("e3", "lint", "started", ""), r("e3", "lint", "failed", "lint: hard-coded .cuda()"),
            r("e4", "worker", "started", ""), r("e4", "worker", "failed", "refuted: no gain"),
            r("e5", "worker", "started", ""), r("e5", "worker", "failed", "debug round 1"), r("e5", "worker", "started", "debug"), r("e5", "worker", "done", ""), r("e5", "lint", "done", ""),
        ];
        let f = funnel(&rows, false);
        let get = |s: &str| f.iter().find(|x| x.stage == s).unwrap().clone();
        assert_eq!(f.iter().map(|x| x.stage.as_str()).collect::<Vec<_>>(), ["worker", "lint", "smoke", "full"], "stages nobody reached are left out");
        let w = get("worker");
        // e4 stopped at the worker; e5 failed its first round but its debug round went on, so it
        // did not stop there.
        assert_eq!((w.reached, w.stopped, w.running), (5, 1, 0));
        assert_eq!(w.reasons, vec![("refuted: no gain".to_string(), 1)]);
        let l = get("lint");
        assert_eq!((l.reached, l.stopped), (4, 2));
        assert_eq!(l.reasons, vec![("lint: hard-coded .cuda()".to_string(), 2)]);
        assert_eq!((get("full").reached, get("full").running, get("full").label.as_str()), (1, 1, "Full run"));
        assert_eq!(funnel(&rows, true).iter().find(|x| x.stage == "full").unwrap().label, "Build");
    }
}
