//! Per-experiment stage timeline for both lanes (`<ws>/stages.jsonl`) and the `exp.stage` push
//! events: worker → lint → smoke → full → score → audit → applied, each started / done / failed.
//!
//! The holdout lane records a transition whenever `lanes::save` changes a lane's stage; the
//! objective lane whenever `step::save_meta` changes `ExpMeta.obj.stage` (its build kernel is
//! `full`, its verification `score`); both worker loops record `lint`. Experiments from before
//! this file existed get a timeline reconstructed from events.jsonl, jobs.jsonl and audits.jsonl
//! (`derived: true`).
//!
//! Also the user's stop requests (`worker.stop`): `jobs/<exp>/stop.json`, read by the worker loops
//! (no debug retry after a stop) and when the stopped experiment's row is committed (requeue or
//! drop its idea).

use crate::lanes;
use crate::model::IdeaStatus;
use crate::paths::Ws;
use crate::store;
use anyhow::Result;
use chrono::{DateTime, Utc};
use hk_proto::{self as p, stages as st};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;

/// The ledger `failure` of an experiment the user stopped.
pub const STOPPED: &str = "stopped by the user";

pub fn path(ws: &Ws) -> PathBuf {
    ws.root.join("stages.jsonl")
}

pub type Sink = Box<dyn Fn(&Ws, &p::ExpStage) + Send + Sync>;
static SINKS: std::sync::Mutex<Vec<Sink>> = std::sync::Mutex::new(Vec::new());

/// Register a listener for every recorded transition (the app API's bus).
pub fn subscribe(f: Sink) {
    SINKS.lock().unwrap_or_else(|e| e.into_inner()).push(f);
}

fn ts_s(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// Record one transition (never fails the caller: a timeline is a view, not state).
pub fn record(ws: &Ws, exp: &str, stage: &str, status: &str, detail: &str, lane: &str) {
    let r = p::ExpStage { slug: ws.slug.clone(), exp: exp.into(), stage: stage.into(), status: status.into(), ts: ts_s(Utc::now()), detail: crate::kickoff::clip(detail, 300), lane: lane.into(), derived: false };
    if let Err(e) = store::append_jsonl(&path(ws), &r) {
        println!("  {exp}: stage record: {e:#}");
    }
    for f in SINKS.lock().unwrap_or_else(|e| e.into_inner()).iter() {
        f(ws, &r);
    }
}

fn lane_stage_name(s: lanes::Stage) -> &'static str {
    use lanes::Stage::*;
    match s {
        Worker => st::WORKER,
        Smoke => st::SMOKE,
        Full => st::FULL,
        // A scored lane waits in the apply queue for its audit.
        Scored => st::AUDIT,
        Audited | Applied => st::APPLIED,
        Failed => "failed",
    }
}

/// A holdout lane is about to be saved with `new`'s stage; `old` is the stage on disk.
pub fn lane_transition(ws: &Ws, old: Option<lanes::Stage>, new: &lanes::Lane) {
    use lanes::Stage::*;
    if old == Some(new.stage) {
        return;
    }
    let exp = new.exp.as_str();
    let rec = |stage: &str, status: &str, detail: &str| record(ws, exp, stage, status, detail, "holdout");
    let debug = format!("debug round {}", new.wc.round + 1);
    match (old, new.stage) {
        (None, Worker) => rec(st::WORKER, st::STARTED, new.idea_id.as_deref().map(|i| format!("idea {i}")).as_deref().unwrap_or("")),
        (None, s) => rec(lane_stage_name(s), st::STARTED, new.rerun_of().map(|r| format!("harness rerun of {r}")).as_deref().unwrap_or("")),
        (Some(o), Failed) => {
            let stopped = crate::expstop::stopped(ws, exp).map(|_| crate::expstop::NOTE.to_string());
            let why = new.failed_row.as_ref().and_then(|r| r.failure.clone()).or(stopped).unwrap_or_default();
            rec(lane_stage_name(o), st::FAILED, &why);
        }
        (Some(Worker), Smoke) => {
            rec(st::WORKER, st::DONE, "solution submitted");
            rec(st::SMOKE, st::STARTED, "");
        }
        (Some(Smoke), Full) => {
            rec(st::SMOKE, st::DONE, "");
            rec(st::FULL, st::STARTED, if new.gpu_need.gpu { "GPU" } else { "" });
        }
        (Some(o @ (Smoke | Full)), Worker) => {
            rec(lane_stage_name(o), st::FAILED, "kernel failed: back to the worker");
            rec(st::WORKER, st::STARTED, &debug);
        }
        (Some(Full), Scored) => {
            rec(st::FULL, st::DONE, "");
            rec(st::SCORE, st::DONE, &new.scored.as_ref().map(|s| format!("holdout {:.5}", s.holdout)).unwrap_or_default());
            rec(st::AUDIT, st::STARTED, "");
        }
        (Some(Scored), Audited) => {
            let note = new.audit_note.clone().unwrap_or_default();
            rec(st::AUDIT, if new.audit_ok == Some(false) { st::FAILED } else { st::DONE }, &note);
        }
        (Some(Scored), Applied) => {
            rec(st::AUDIT, st::DONE, new.audit_note.as_deref().unwrap_or(""));
            rec(st::APPLIED, st::DONE, "");
        }
        (Some(_), Applied) => rec(st::APPLIED, st::DONE, &new.scored.as_ref().map(|s| format!("holdout {:.5}", s.holdout)).unwrap_or_default()),
        (Some(o), n) => {
            rec(lane_stage_name(o), st::DONE, "");
            rec(lane_stage_name(n), st::STARTED, "");
        }
    }
}

fn obj_stage_name(s: &str) -> &str {
    match s {
        "build" => st::FULL,
        "verify" => st::SCORE,
        "done" => st::APPLIED,
        other => other,
    }
}

/// An objective experiment's `obj.stage` changes from `old` (None: new experiment) to `new`.
pub fn obj_transition(ws: &Ws, exp: &str, old: Option<&str>, new: &str, failure: Option<&str>) {
    if old == Some(new) {
        return;
    }
    let rec = |stage: &str, status: &str, detail: &str| record(ws, exp, stage, status, detail, "objective");
    match (old, new) {
        (None, "worker") => rec(st::WORKER, st::STARTED, ""),
        (None, n) => rec(obj_stage_name(n), st::STARTED, ""),
        (Some(o), "failed") => rec(obj_stage_name(o), st::FAILED, failure.unwrap_or("")),
        // Closed without a row: stopped by the user, or requeued (usage limit, shutdown).
        (Some(o), "abandoned") => {
            let why = if crate::expstop::stopped(ws, exp).is_some() { crate::expstop::NOTE } else { "requeued" };
            rec(obj_stage_name(o), st::FAILED, why);
        }
        (Some("worker"), "build") => {
            rec(st::WORKER, st::DONE, "solution submitted");
            rec(st::FULL, st::STARTED, "build kernel");
        }
        (Some("build"), "verify") => {
            rec(st::FULL, st::DONE, "build kernel");
            rec(st::SCORE, st::STARTED, "verification");
        }
        (Some("verify"), "done") => {
            rec(st::SCORE, st::DONE, "verification");
            rec(st::APPLIED, st::DONE, "");
        }
        (Some(o @ ("build" | "verify")), "worker") => {
            rec(obj_stage_name(o), st::FAILED, "back to the worker to debug");
            rec(st::WORKER, st::STARTED, "debug");
        }
        (Some(o), n) => {
            rec(obj_stage_name(o), st::DONE, "");
            rec(obj_stage_name(n), st::STARTED, "");
        }
    }
}

// ---------- reading ----------

fn parse_t(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s).ok().map(|t| t.with_timezone(&Utc))
}

/// The recorded timeline of `exp`, else one reconstructed from the logs. Oldest first.
pub fn timeline(ws: &Ws, exp: &str) -> Vec<p::ExpStage> {
    let rows: Vec<p::ExpStage> = store::read_jsonl::<p::ExpStage>(&path(ws)).unwrap_or_default().into_iter().filter(|r| r.exp == exp).collect();
    if !rows.is_empty() {
        return rows;
    }
    derived(ws, exp)
}

/// The stage started and not yet finished.
pub fn current(rows: &[p::ExpStage]) -> Option<String> {
    let last = rows.last()?;
    (last.status == st::STARTED).then(|| last.stage.clone())
}

fn v_ts(v: &Value) -> Option<DateTime<Utc>> {
    v.get("ts").and_then(|t| t.as_str()).and_then(parse_t)
}

/// Reconstruct a coarse timeline from events.jsonl (step_start, rerun_start, step_done),
/// jobs.jsonl (kernel kind, finish time, elapsed) and audits.jsonl.
pub fn derived(ws: &Ws, exp: &str) -> Vec<p::ExpStage> {
    let mut out: Vec<(DateTime<Utc>, u8, p::ExpStage)> = vec![];
    let mk = |t: DateTime<Utc>, order: u8, stage: &str, status: &str, detail: String| (t, order, p::ExpStage { slug: ws.slug.clone(), exp: exp.into(), stage: stage.into(), status: status.into(), ts: ts_s(t), detail, lane: String::new(), derived: true });
    macro_rules! add {
        ($($a:expr),*) => { out.push(mk($($a),*)) };
    }
    let read = |p: PathBuf| -> Vec<Value> { store::read_jsonl::<Value>(&p).unwrap_or_default() };
    for e in crate::events::read_all::<Value>(ws) {
        if e["data"]["exp"].as_str() != Some(exp) {
            continue;
        }
        let Some(t) = v_ts(&e) else { continue };
        match e["kind"].as_str().unwrap_or("") {
            "step_start" => add!(t, 0, st::WORKER, st::STARTED, String::new()),
            "rerun_start" => add!(t, 0, st::SMOKE, st::STARTED, format!("harness rerun of {}", e["data"]["src"].as_str().unwrap_or("?"))),
            "step_done" => {
                let d = &e["data"];
                let scored = d["status"] == "scored";
                if scored {
                    add!(t, 8, st::SCORE, st::DONE, d["holdout"].as_f64().map(|h| format!("holdout {h:.5}")).unwrap_or_default());
                }
                add!(t, 9, st::APPLIED, if scored { st::DONE } else { st::FAILED }, format!("{}{}", d["status"].as_str().unwrap_or(""), if d["champion"] == true { ", new champion" } else { "" }));
            }
            _ => {}
        }
    }
    for j in read(ws.jobs()) {
        if j["exp"].as_str() != Some(exp) {
            continue;
        }
        let Some(t) = v_ts(&j) else { continue };
        let kind = j["kind"].as_str().unwrap_or("");
        let stage = match kind {
            "smoke" => st::SMOKE,
            "full" | "build" => st::FULL,
            "verify" => st::SCORE,
            _ => continue,
        };
        let start = t - chrono::Duration::milliseconds((j["elapsed_s"].as_f64().unwrap_or(0.0) * 1000.0) as i64);
        if stage == st::SMOKE && !out.iter().any(|x| x.2.stage == st::SMOKE && x.2.status == st::STARTED) {
            add!(start, 1, st::WORKER, st::DONE, "solution submitted".into());
        }
        if !out.iter().any(|x| x.2.stage == stage && x.2.status == st::STARTED) {
            add!(start, 2, stage, st::STARTED, if kind == "build" { "build kernel".into() } else { String::new() });
        }
        let ok = j["status"] == "Complete";
        add!(t, 3, stage, if ok { st::DONE } else { st::FAILED }, if ok { String::new() } else { format!("kernel {}", j["status"].as_str().unwrap_or("?")) });
    }
    for a in read(ws.root.join("audits.jsonl")) {
        if a["verdict"]["exp"].as_str() != Some(exp) {
            continue;
        }
        let Some(t) = v_ts(&a) else { continue };
        let verdict = a["verdict"]["verdict"].as_str().unwrap_or("");
        add!(t, 7, st::AUDIT, if verdict == "fail" { st::FAILED } else { st::DONE }, verdict.to_string());
    }
    out.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
    out.into_iter().map(|x| x.2).collect()
}

// ---------- stop requests (worker.stop) ----------

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct StopReq {
    pub ts: DateTime<Utc>,
    /// Requeue the idea (else it is dropped).
    pub requeue: bool,
    pub via: String,
    pub run: String,
}

pub fn stop_path(ws: &Ws, exp: &str) -> PathBuf {
    ws.jobs_dir().join(exp).join("stop.json")
}

pub fn request_stop(ws: &Ws, exp: &str, req: &StopReq) -> Result<()> {
    crate::paths::ensure_dir(&ws.jobs_dir().join(exp))?;
    store::save_json(&stop_path(ws, exp), req)
}

pub fn stop_requested(ws: &Ws, exp: &str) -> Option<StopReq> {
    store::load_json(&stop_path(ws, exp)).ok()
}

/// The failure text of a stopped experiment.
pub fn stopped_failure(req: &StopReq) -> String {
    format!("{STOPPED} ({}; idea {})", req.via, if req.requeue { "requeued" } else { "dropped" })
}

/// After a stopped experiment's row is committed: requeue or drop its idea. Returns false when
/// the experiment was not stopped by the user (the caller closes the idea as usual).
pub fn settle_stopped(ws: &Ws, idea_id: Option<&str>, exp: &str) -> Result<bool> {
    // "Stop experiment" (expstop.rs): no row was written; the idea goes back to the queue.
    if crate::expstop::stopped(ws, exp).is_some() {
        if let Some(id) = idea_id {
            crate::expstop::requeue_idea(ws, id, exp)?;
        }
        return Ok(true);
    }
    let Some(req) = stop_requested(ws, exp) else { return Ok(false) };
    if let Some(id) = idea_id {
        if req.requeue {
            crate::ideas::set_status(ws, id, IdeaStatus::Queued, None, Some(&format!("requeued: {exp} was stopped by the user")))?;
        } else {
            crate::ideas::set_status(ws, id, IdeaStatus::Rejected, Some(exp), Some(&format!("dropped: {exp} was stopped by the user")))?;
        }
    }
    crate::ops::event(ws, "worker_stop_settled", json!({"exp": exp, "idea": idea_id, "requeue": req.requeue}))?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ws() -> (tempfile::TempDir, Ws) {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("comps").join("st");
        std::fs::create_dir_all(root.join("jobs")).unwrap();
        (d, Ws { slug: "st".into(), root })
    }

    #[test]
    fn lane_transitions_make_a_timeline() {
        let (_d, w) = ws();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(0usize));
        let s2 = seen.clone();
        subscribe(Box::new(move |ws, r| {
            if ws.slug == "st" && r.exp == "e0001" {
                *s2.lock().unwrap() += 1;
            }
        }));
        let mut l = lanes::Lane { exp: "e0001".into(), idea_id: Some("i0001".into()), ..Default::default() };
        lane_transition(&w, None, &l);
        l.stage = lanes::Stage::Smoke;
        lane_transition(&w, Some(lanes::Stage::Worker), &l);
        lane_transition(&w, Some(lanes::Stage::Smoke), &l); // no change: nothing
        l.stage = lanes::Stage::Worker;
        lane_transition(&w, Some(lanes::Stage::Smoke), &l); // smoke failed → debug
        l.stage = lanes::Stage::Failed;
        l.failed_row = Some(crate::step::base_row_pub(&crate::model::ExpMeta { exp: "e0001".into(), ..Default::default() }, crate::model::ExpStatus::WorkerFailed, Some("boom".into())));
        lane_transition(&w, Some(lanes::Stage::Worker), &l);
        let t = timeline(&w, "e0001");
        let got: Vec<(String, String)> = t.iter().map(|r| (r.stage.clone(), r.status.clone())).collect();
        let want: Vec<(String, String)> = [("worker", "started"), ("worker", "done"), ("smoke", "started"), ("smoke", "failed"), ("worker", "started"), ("worker", "failed")].iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
        assert_eq!(got, want);
        assert_eq!(t.last().unwrap().detail, "boom");
        assert!(t.iter().all(|r| r.lane == "holdout" && !r.derived));
        assert_eq!(current(&t), None);
        assert_eq!(current(&t[..3]), Some("smoke".into()));
        assert_eq!(*seen.lock().unwrap(), 6, "every transition is pushed");
        // Objective lane names.
        obj_transition(&w, "e0002", None, "worker", None);
        obj_transition(&w, "e0002", Some("worker"), "build", None);
        obj_transition(&w, "e0002", Some("build"), "verify", None);
        obj_transition(&w, "e0002", Some("verify"), "done", None);
        let t2: Vec<String> = timeline(&w, "e0002").iter().map(|r| format!("{}:{}", r.stage, r.status)).collect();
        assert_eq!(t2, ["worker:started", "worker:done", "full:started", "full:done", "score:started", "score:done", "applied:done"]);
    }

    #[test]
    fn derived_timeline_from_the_logs() {
        let (_d, w) = ws();
        let t0 = Utc::now() - chrono::Duration::minutes(10);
        let at = |m: i64| t0 + chrono::Duration::seconds(m);
        store::append_jsonl(&w.events(), &json!({"ts": at(0), "kind": "step_start", "data": {"exp": "e0001"}})).unwrap();
        store::append_jsonl(&w.jobs(), &json!({"ts": at(100), "exp": "e0001", "kind": "smoke", "status": "Complete", "elapsed_s": 40.0})).unwrap();
        store::append_jsonl(&w.jobs(), &json!({"ts": at(160), "exp": "e0001", "kind": "full", "status": "Complete", "elapsed_s": 50.0})).unwrap();
        store::append_jsonl(&w.events(), &json!({"ts": at(161), "kind": "step_done", "data": {"exp": "e0001", "status": "scored", "holdout": 0.8, "champion": true}})).unwrap();
        let t: Vec<String> = timeline(&w, "e0001").iter().map(|r| format!("{}:{}", r.stage, r.status)).collect();
        assert_eq!(t, ["worker:started", "worker:done", "smoke:started", "smoke:done", "full:started", "full:done", "score:done", "applied:done"]);
        assert!(timeline(&w, "e0001").iter().all(|r| r.derived));
        assert!(timeline(&w, "e0009").is_empty());
    }
}
