//! `exp.tree`: the trajectory tree's data (docs/app-visual.md (a), M6). Families are the
//! canonical keys of `famkey.rs`; pivots come from the `worker_refuted` / `worker_blocked`
//! events (the cached events digest), debug rounds from the ledger. Cached per workspace on the
//! ledger, events and ideas files (length and mtime), like `overview.glance`.

use super::glance::{events_digest, file_key, FileKey};
use super::{ts_s, Api, ApiErr, R};
use crate::model::{Comp, Direction, IdeaStatus, LedgerRow};
use crate::paths::Ws;
use hk_proto::{self as p};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

pub const POLISH: &str = "polish";
pub const HARNESS: &str = "harness";

fn clip(s: &str, n: usize) -> String {
    crate::kickoff::clip(&s.split_whitespace().collect::<Vec<_>>().join(" "), n)
}

/// The family of every ledger row: its canonical key (famkey), or polish / harness.
fn families(ws: &Ws, comp: &Comp, rows: &[LedgerRow]) -> (BTreeMap<String, String>, BTreeMap<String, crate::famkey::Stats>) {
    let (stats, _) = crate::famkey::stats(ws, comp);
    let mut of: BTreeMap<String, String> = BTreeMap::new();
    for (k, s) in &stats {
        for e in &s.exps {
            of.insert(e.clone(), k.clone());
        }
    }
    for r in rows {
        if crate::polish::is_polish(&r.idea) {
            of.insert(r.exp.clone(), POLISH.into());
        } else if r.idea.starts_with("harness-run") {
            of.insert(r.exp.clone(), HARNESS.into());
        }
    }
    (of, stats)
}

/// Build the tree (no cache). Rows oldest first; running experiments (an idea running with no
/// ledger row yet) after them.
pub fn build(ws: &Ws, comp: &Comp) -> p::ExpTree {
    let mut rows = super::views::ledger_rows(ws);
    rows.sort_by(|a, b| a.ts.cmp(&b.ts).then(a.exp.cmp(&b.exp)));
    let (fam, stats) = families(ws, comp, &rows);
    let ev = events_digest(ws);
    let objective = comp.objective.is_some();
    let st = crate::context::load_state(ws).unwrap_or_default();
    let mut nodes: Vec<p::TreeNode> = rows
        .iter()
        .map(|r| {
            let mut wp: Vec<p::Waypoint> = ev.pivots.get(&r.exp).cloned().unwrap_or_default();
            wp.extend((1..=r.debug_rounds).map(|i| p::Waypoint { kind: "debug".into(), text: format!("debug round {i}") }));
            let mut outcome = super::glance::outcome(r, objective).to_string();
            if crate::polish::is_polish(&r.idea) && outcome != "promoted" {
                outcome = POLISH.into();
            }
            p::TreeNode {
                exp: r.exp.clone(),
                ts: ts_s(&r.ts),
                family: fam.get(&r.exp).cloned().unwrap_or_else(|| "unlabelled".into()),
                parent: r.parent.clone(),
                idea: clip(&r.idea, 160),
                outcome,
                holdout: r.holdout,
                lb: st.transfer.iter().find(|t| t.exp == r.exp).map(|t| t.lb),
                waypoints: wp,
            }
        })
        .collect();
    // Running: ideas in flight with no ledger row yet, in the family a new idea would join.
    let have: HashSet<String> = nodes.iter().map(|n| n.exp.clone()).collect();
    let (_, seen) = crate::famkey::stats(ws, comp);
    let mut running: Vec<p::TreeNode> = crate::ideas::list(ws)
        .unwrap_or_default()
        .into_iter()
        .filter(|i| i.status == IdeaStatus::Running)
        .filter_map(|i| {
            let exp = i.exp.clone().filter(|e| !have.contains(e))?;
            let task = crate::famkey::task_of(&i.draft.text);
            let label = i.draft.family.clone().unwrap_or_else(|| i.draft.text.split_whitespace().take(2).collect::<Vec<_>>().join(" "));
            let family = if crate::polish::is_polish(&i.draft.text) { POLISH.into() } else { crate::famkey::key_for(&seen, &task, &label) };
            Some(p::TreeNode { exp, ts: ts_s(&i.ts), family, parent: i.draft.parent.clone(), idea: clip(&i.draft.text, 160), outcome: "running".into(), ..Default::default() })
        })
        .collect();
    running.sort_by(|a, b| a.ts.cmp(&b.ts).then(a.exp.cmp(&b.exp)));
    nodes.extend(running);
    // Families in order of their first experiment.
    let mut order: Vec<String> = vec![];
    for n in &nodes {
        if !order.contains(&n.family) {
            order.push(n.family.clone());
        }
    }
    let families = order
        .into_iter()
        .map(|k| {
            let s = stats.get(&k).cloned().unwrap_or_default();
            p::TreeFamily { dead: s.dead(), informative: s.informative, promotions: s.promotions, near_misses: s.near_misses, key: k }
        })
        .collect();
    // The champion's ancestry through ledger parents (cycles and missing parents end it).
    let champion = st.champion.as_ref().map(|c| c.exp.clone());
    let parent_of: HashMap<&str, Option<&str>> = rows.iter().map(|r| (r.exp.as_str(), r.parent.as_deref())).collect();
    let mut path = vec![];
    let mut cur = champion.as_deref();
    while let Some(e) = cur {
        if path.iter().any(|x: &String| x == e) || !parent_of.contains_key(e) {
            break;
        }
        path.push(e.to_string());
        cur = parent_of.get(e).copied().flatten();
    }
    path.reverse();
    p::ExpTree {
        slug: ws.slug.clone(),
        goal: comp.target.clone(),
        target: comp.target_score,
        direction: if comp.direction == Direction::Max { "max".into() } else { "min".into() },
        metric: comp.metric.clone(),
        champion,
        champion_path: path,
        families,
        nodes,
    }
}

fn files(ws: &Ws) -> Vec<PathBuf> {
    let mut v = vec![ws.ledger(), ws.state_json(), ws.comp_json(), ws.root.join("ideas.jsonl")];
    v.extend(crate::events::archives(ws).into_iter().map(|(_, p)| p));
    v.push(ws.events());
    v
}

type Cache = HashMap<PathBuf, (FileKey, Arc<p::ExpTree>, u64)>;
static TREE: Mutex<Option<Cache>> = Mutex::new(None);

/// The tree of `ws`, rebuilt only when one of its files changed.
pub fn cached(ws: &Ws, comp: &Comp) -> Arc<p::ExpTree> {
    let key = file_key(&files(ws));
    let builds = {
        let g = TREE.lock().unwrap_or_else(|e| e.into_inner());
        match g.as_ref().and_then(|m| m.get(&ws.root)) {
            Some((k, t, _)) if *k == key => return t.clone(),
            Some((_, _, n)) => *n,
            None => 0,
        }
    };
    let t = Arc::new(build(ws, comp));
    TREE.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(ws.root.clone(), (key, t.clone(), builds + 1));
    t
}

/// How many times `ws`'s tree was built (tests).
pub fn builds(ws: &Ws) -> u64 {
    TREE.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|m| m.get(&ws.root)).map_or(0, |x| x.2)
}

pub fn exp_tree(api: &Arc<Api>, s: p::Slug) -> R<p::ExpTree> {
    let ws = api.ws(&s.slug)?;
    let c = crate::ops::load_comp(&ws).map_err(ApiErr::from)?;
    Ok((*cached(&ws, &c)).clone())
}
