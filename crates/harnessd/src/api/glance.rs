//! Cached reads of workspace files for the score views (docs/app-visual.md, review "Service
//! cost"): the events log is scanned once per change of its files (length and mtime), not on
//! every `ledger.series` call, and `overview.glance` serves every competition's glance row from
//! a cache keyed the same way on all the files it reads.

use super::{ts_s, Api, R};
use crate::model::{Comp, Direction, ExpStatus, LedgerRow, LedgerTaskRow};
use crate::paths::Ws;
use hk_proto::{self as p};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

/// The identity of a set of files: each one's length and mtime (missing: (0, None)).
pub type FileKey = Vec<(u64, Option<SystemTime>)>;

pub fn file_key(paths: &[PathBuf]) -> FileKey {
    paths.iter().map(|p| std::fs::metadata(p).map(|m| (m.len(), m.modified().ok())).unwrap_or((0, None))).collect()
}

fn events_files(ws: &Ws) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = crate::events::archives(ws).into_iter().map(|(_, p)| p).collect();
    v.push(ws.events());
    v
}

/// What the score views take from the events log.
#[derive(Clone, Debug, Default)]
pub struct EventsDigest {
    pub paused: Vec<p::Span>,
    pub suspended: Vec<p::Span>,
    /// (time, marker), every one (callers filter by range).
    pub markers: Vec<(Option<chrono::DateTime<chrono::Utc>>, p::Marker)>,
    /// The public top-3 LB at each `frontier` refresh.
    pub frontier: Vec<(chrono::DateTime<chrono::Utc>, f64)>,
    /// The best public claim at each `public_frontier` pass.
    pub claims: Vec<(chrono::DateTime<chrono::Utc>, f64)>,
    /// Pivots per experiment, in time order (`worker_refuted` / `worker_blocked`).
    pub pivots: BTreeMap<String, Vec<p::Waypoint>>,
    /// Scans done (tests: a cached read does not scan).
    pub scans: u64,
}

fn parse_t(s: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    chrono::DateTime::parse_from_rfc3339(s).ok().map(|d| d.with_timezone(&chrono::Utc))
}

fn scan_events(ws: &Ws) -> EventsDigest {
    let mut d = EventsDigest::default();
    let mut open: Option<String> = None;
    for e in crate::events::read_all::<Value>(ws) {
        let (Some(kind), Some(ts)) = (e["kind"].as_str(), e["ts"].as_str()) else { continue };
        let t = parse_t(ts);
        match kind {
            "paused" | "auth_paused" => {
                if open.is_none() {
                    open = Some(ts.to_string());
                }
            }
            "resumed" | "auth_resumed" => {
                if let Some(s) = open.take() {
                    d.paused.push(p::Span { start: s, end: Some(ts.to_string()) });
                }
            }
            "suspended" => d.suspended.push(p::Span { start: e["data"]["start"].as_str().unwrap_or(ts).to_string(), end: e["data"]["end"].as_str().map(String::from) }),
            "plan_applied" | "phase" | "plan_restored" => d.markers.push((t, p::Marker { ts: ts.to_string(), kind: if kind == "phase" { "phase".into() } else { "plan".into() }, label: e["data"]["via"].as_str().or(e["data"]["to"].as_str()).unwrap_or(kind).to_string() })),
            "champion_revoked" => d.markers.push((t, p::Marker { ts: ts.to_string(), kind: "revoked".into(), label: e["data"]["exp"].as_str().unwrap_or("").into() })),
            "frontier" => {
                // `ops::frontier` records the top scores in leaderboard order: the third is the
                // top-3 line (fewer teams: the last one).
                let top: Vec<f64> = e["data"]["top"].as_array().map(|a| a.iter().filter_map(Value::as_f64).collect()).unwrap_or_default();
                if let (Some(t), Some(v)) = (t, top.get(2).or(top.last())) {
                    d.frontier.push((t, *v));
                }
            }
            "public_frontier" => {
                if let (Some(t), Some(v)) = (t, e["data"]["best_claim"].as_f64()) {
                    d.claims.push((t, v));
                }
            }
            // Pivots (objstep.rs): a worker refuted or blocked, then resumed on a variant.
            "worker_refuted" | "worker_blocked" => {
                if let Some(exp) = e["data"]["exp"].as_str() {
                    let text = if kind == "worker_refuted" { e["data"]["claim"].as_str() } else { e["data"]["evidence"].as_str() }.unwrap_or("");
                    d.pivots.entry(exp.to_string()).or_default().push(p::Waypoint { kind: kind.trim_start_matches("worker_").to_string(), text: crate::kickoff::clip(text, 200) });
                }
            }
            _ => {}
        }
    }
    if let Some(s) = open {
        d.paused.push(p::Span { start: s, end: None });
    }
    d
}

static EVENTS: Mutex<Option<HashMap<PathBuf, (FileKey, Arc<EventsDigest>)>>> = Mutex::new(None);

/// The events digest of `ws`, scanned again only when an events file changed.
pub fn events_digest(ws: &Ws) -> Arc<EventsDigest> {
    let key = file_key(&events_files(ws));
    let mut g = EVENTS.lock().unwrap_or_else(|e| e.into_inner());
    let m = g.get_or_insert_with(HashMap::new);
    if let Some((k, d)) = m.get(&ws.root) {
        if *k == key {
            return d.clone();
        }
    }
    let scans = m.get(&ws.root).map_or(0, |(_, d)| d.scans);
    let mut d = scan_events(ws);
    d.scans = scans + 1;
    let d = Arc::new(d);
    m.insert(ws.root.clone(), (key, d.clone()));
    d
}

/// A ledger row's outcome for the glyph strips (hk_ui::viz::Status names).
pub fn outcome(r: &LedgerRow, objective: bool) -> &'static str {
    match r.status {
        ExpStatus::Scored if r.champion => "promoted",
        ExpStatus::Scored if r.banked && objective => "banked",
        ExpStatus::Scored => "no_gain",
        ExpStatus::WorkerFailed => {
            let f = r.failure.as_deref().unwrap_or("");
            if f.starts_with("refuted") {
                "refuted"
            } else if f.starts_with("blocked") {
                "blocked"
            } else if f == crate::stages::STOPPED {
                "stopped"
            } else {
                "failed"
            }
        }
        _ => "failed",
    }
}

fn better(d: Direction, a: f64, b: f64) -> bool {
    d.better(a, b)
}

/// Best-so-far holdout as a step series (all time).
pub fn best_steps(rows: &[LedgerRow], dir: Direction) -> Vec<p::StepPoint> {
    let mut sorted: Vec<&LedgerRow> = rows.iter().filter(|r| r.status == ExpStatus::Scored && r.holdout.is_some_and(f64::is_finite)).collect();
    sorted.sort_by_key(|r| r.ts);
    let mut out = vec![];
    let mut cur: Option<f64> = None;
    for r in sorted {
        let h = r.holdout.unwrap_or_default();
        if cur.is_none_or(|b| better(dir, h, b)) {
            cur = Some(h);
            out.push(p::StepPoint { ts: ts_s(&r.ts), value: h, exp: r.exp.clone() });
        }
    }
    out
}

/// Each task's champion over time (log ratio vs the reference cost: up is better).
pub fn task_steps(ws: &Ws) -> BTreeMap<String, Vec<p::StepPoint>> {
    let rows: Vec<LedgerTaskRow> = crate::store::read_jsonl(&crate::objective::ledger_tasks_path(ws)).unwrap_or_default();
    let mut out: BTreeMap<String, Vec<p::StepPoint>> = BTreeMap::new();
    for r in rows.iter().filter(|r| r.promoted) {
        if let Some(v) = r.log_ratios.get(&r.task).copied().filter(|v| v.is_finite()) {
            out.entry(r.task.clone()).or_default().push(p::StepPoint { ts: ts_s(&r.ts), value: v, exp: r.exp.clone() });
        }
    }
    out
}

fn glance_files(ws: &Ws) -> Vec<PathBuf> {
    let mut v = vec![ws.ledger(), ws.state_json(), ws.comp_json()];
    v.extend(events_files(ws));
    v
}

fn build_row(ws: &Ws, c: &Comp) -> p::GlanceRow {
    let rows = super::views::ledger_rows(ws);
    let st = crate::context::load_state(ws).unwrap_or_default();
    let objective = c.objective.is_some();
    let mut best = best_steps(&rows, c.direction);
    if best.len() > 60 {
        best.drain(..best.len() - 60);
    }
    let mut by_time: Vec<&LedgerRow> = rows.iter().collect();
    by_time.sort_by_key(|r| r.ts);
    let last = by_time.iter().rev().take(30).rev().map(|r| p::GlanceExp { exp: r.exp.clone(), outcome: outcome(r, objective).into(), holdout: r.holdout }).collect();
    let frontier = events_digest(ws).frontier.last().map(|x| x.1).or(st.frontier.top3_lb);
    p::GlanceRow {
        slug: ws.slug.clone(),
        direction: if c.direction == Direction::Max { "max".into() } else { "min".into() },
        metric: c.metric.clone(),
        best,
        last,
        champion: st.champion.as_ref().map(|ch| p::ChampionView { exp: ch.exp.clone(), holdout: ch.holdout, lb: ch.lb }),
        frontier,
        target: c.target_score,
        experiments: rows.len() as u32,
    }
}

/// Per workspace: the files' key, the row, and how many times it was built.
type GlanceCache = HashMap<PathBuf, (FileKey, p::GlanceRow, u64)>;
static GLANCE: Mutex<Option<GlanceCache>> = Mutex::new(None);

/// One competition's glance row, rebuilt only when one of its files changed.
pub fn glance_row(ws: &Ws, c: &Comp) -> p::GlanceRow {
    let key = file_key(&glance_files(ws));
    let builds = {
        let g = GLANCE.lock().unwrap_or_else(|e| e.into_inner());
        match g.as_ref().and_then(|m| m.get(&ws.root)) {
            Some((k, row, _)) if *k == key => return row.clone(),
            Some((_, _, n)) => *n,
            None => 0,
        }
    };
    let row = build_row(ws, c);
    GLANCE.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(ws.root.clone(), (key, row.clone(), builds + 1));
    row
}

/// How many times `ws`'s glance row was built (tests: a cached read builds nothing).
pub fn glance_builds(ws: &Ws) -> u64 {
    GLANCE.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|m| m.get(&ws.root)).map_or(0, |x| x.2)
}

/// `overview.glance`: every competition's row (archived ones left out).
pub fn overview_glance(api: &Arc<Api>, _: Value) -> R<p::OverviewGlance> {
    let mut comps = vec![];
    for s in api.slugs() {
        let Ok(ws) = api.ws(&s) else { continue };
        if api.meta.get(&s).archived {
            continue;
        }
        if let Ok(c) = crate::ops::load_comp(&ws) {
            comps.push(glance_row(&ws, &c));
        }
    }
    Ok(p::OverviewGlance { comps })
}
