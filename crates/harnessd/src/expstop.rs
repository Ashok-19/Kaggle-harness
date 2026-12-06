//! The user's "Stop experiment" (app: `exp.stop`).
//!
//! A running experiment, at any stage, is cancelled: its worker task is aborted (the app call
//! also signals the worker's scope), its open kernel rows are marked failed with "stopped by
//! you", a GPU reservation is cancelled and a Colab job is stopped, the lane closes (its slot is
//! free at once), no ledger row is written and its idea goes back to the queue. A stop is not
//! the idea's fault: nothing is counted against it (no harness-error count, no debug retry).
//!
//! The stop is recorded in `jobs/<exp>/user_stop.json`. Whoever touches the experiment next
//! honours it: the lane loop and the objective driver settle it again (a task that was mid-step
//! may have saved a stage after the stop), the worker loops end without a debug round, and
//! `step::commit_row` never writes a row for it. Settling is idempotent.
//!
//! Stopping an experiment that already finished (or was never running) changes nothing.

use crate::colab_job;
use crate::gpu;
use crate::lanes::{self, Stage};
use crate::model::*;
use crate::ops;
use crate::paths::Ws;
use crate::step;
use crate::store;
use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::PathBuf;

/// The note on everything a user stop closes.
pub const NOTE: &str = "stopped by you";

/// Objective stages of a running experiment (`objstep::in_flight`).
const OBJ_RUNNING: &[&str] = &["worker_pending", "worker", "worker_done", "build", "push_build", "verify"];

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct UserStop {
    pub ts: DateTime<Utc>,
    /// "via app", …
    pub via: String,
    /// The stage it was in when stopped.
    pub stage: String,
}

pub fn marker_path(ws: &Ws, exp: &str) -> PathBuf {
    ws.jobs_dir().join(exp).join("user_stop.json")
}

/// The user stopped this experiment.
pub fn stopped(ws: &Ws, exp: &str) -> Option<UserStop> {
    store::load_json(&marker_path(ws, exp)).ok()
}

/// What a stop did.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Settled {
    pub stage: String,
    pub idea: Option<String>,
    /// The idea went back to the queue.
    pub requeued: bool,
    /// Kernel rows closed (Kaggle kernel refs, Colab jobs).
    pub kernels: Vec<String>,
    /// Colab sessions to stop (async: `stop_colab`).
    pub colab: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Stopped(Settled),
    /// Nothing to stop (finished, unknown, already stopped): why, in plain words.
    NotRunning(String),
}

/// Is `exp` running? Ok(stage) when there is something to stop, else Err(why not), in plain words.
pub fn running_stage(ws: &Ws, exp: &str) -> Result<std::result::Result<String, String>> {
    let dir = ws.jobs_dir().join(exp);
    if !dir.exists() && !ws.exp_dir(exp).exists() {
        return Ok(Err(format!("There is no experiment {exp}.")));
    }
    if stopped(ws, exp).is_some() {
        return Ok(Err(format!("{exp} was already stopped.")));
    }
    if step::ledger_has(ws, exp)? {
        return Ok(Err(format!("{exp} already finished, so there is nothing to stop.")));
    }
    if lanes::is_lane(ws, exp) {
        let lane = lanes::load(ws, exp)?;
        if !lane.in_flight() {
            return Ok(Err(format!("{exp} already finished, so there is nothing to stop.")));
        }
        return Ok(match lane.stage {
            Stage::Scored | Stage::Audited => Err(format!("{exp} already has its result and is being recorded, so there is nothing to stop.")),
            Stage::Failed => Err(format!("{exp} already ended and is being recorded, so there is nothing to stop.")),
            s => Ok(lane_stage(s)),
        });
    }
    let Ok(meta) = step::load_meta(ws, exp) else { return Ok(Err(format!("There is no experiment {exp}."))) };
    Ok(match meta.obj.as_ref().map(|o| o.stage.as_str()) {
        Some(s) if OBJ_RUNNING.contains(&s) => Ok(s.to_string()),
        Some("requeue") => Err(format!("{exp} is already going back to the queue.")),
        _ => Err(format!("{exp} is not running, so there is nothing to stop.")),
    })
}

fn lane_stage(s: Stage) -> String {
    serde_json::to_value(s).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default()
}

/// Stop `exp` (sync part). A no-op with a reason when it is not running. The caller stops the
/// Colab sessions in `Settled::colab` (`stop_colab`) and signals the worker's scope.
pub fn stop(ws: &Ws, exp: &str, via: &str) -> Result<Outcome> {
    let stage = match running_stage(ws, exp)? {
        Ok(s) => s,
        Err(why) => return Ok(Outcome::NotRunning(why)),
    };
    crate::paths::ensure_dir(&ws.jobs_dir().join(exp))?;
    store::save_json(&marker_path(ws, exp), &UserStop { ts: now(), via: via.into(), stage: stage.clone() })?;
    // A worker round of this process: dropped now (its claude process is killed on drop).
    let aborted = lanes::abort_task(ws, exp) | crate::objstep::abort_worker_task(ws, exp);
    let mut s = settle(ws, exp)?.unwrap_or_default();
    if s.stage.is_empty() {
        s.stage = stage;
    }
    ops::event(ws, "exp_stopped", json!({"exp": exp, "idea": s.idea, "stage": s.stage, "requeued": s.requeued, "kernels": s.kernels, "via": via, "worker_aborted": aborted}))?;
    println!("{exp}: stopped by you at {} ({}){}", s.stage, if s.requeued { "idea requeued" } else { "no idea to requeue" }, if s.kernels.is_empty() { String::new() } else { format!("; kernels closed: {}", s.kernels.join(", ")) });
    Ok(Outcome::Stopped(s))
}

/// Close a stopped experiment: lane closed, open kernel rows failed, GPU reservation cancelled,
/// idea requeued, no ledger row. None when it is not stopped or is already closed.
pub fn settle(ws: &Ws, exp: &str) -> Result<Option<Settled>> {
    if stopped(ws, exp).is_none() {
        return Ok(None);
    }
    let mut s = Settled::default();
    let idea = if lanes::is_lane(ws, exp) {
        let mut lane = lanes::load(ws, exp)?;
        if !lane.in_flight() {
            return Ok(None);
        }
        s.stage = lane_stage(lane.stage);
        if let Some(f) = &lane.full {
            if lane.on_gpu() && f.reserved_h > 0.0 {
                gpu::cancel(ws, exp, &f.kref, NOTE)?;
            }
            if let Some(sess) = f.kref.strip_prefix(colab_job::KREF_PREFIX) {
                if lane.on_colab() {
                    s.colab.push(sess.to_string());
                }
            }
        }
        lane.failed_row = None;
        lane.stage = Stage::Failed;
        lane.committed = true;
        lane.pending_spawn = false;
        lane.wait = Some(NOTE.into());
        lane.wait_until = None;
        lanes::save(ws, &lane)?;
        lane.idea_id.clone()
    } else {
        let mut meta = step::load_meta(ws, exp)?;
        let Some(o) = meta.obj.as_mut() else { return Ok(None) };
        if !OBJ_RUNNING.contains(&o.stage.as_str()) && o.stage != "requeue" {
            return Ok(None);
        }
        s.stage = o.stage.clone();
        o.stage = "abandoned".into();
        o.worker_prompt = None;
        o.worker_ctx = Some(json!({"kind": "user_stop"}));
        step::save_meta_pub(ws, &meta)?;
        meta.idea_id.clone()
    };
    s.kernels = close_pending(ws, exp)?;
    if let Some(id) = &idea {
        s.requeued = requeue_idea(ws, id, exp)?;
    }
    s.idea = idea;
    Ok(Some(s))
}

/// Mark this experiment's open kernel rows (its own and its audit shards') failed. Returns the
/// kernel refs closed. A Kaggle kernel can't be cancelled from here: it runs out on Kaggle and
/// the session reaper frees its session once it ends.
fn close_pending(ws: &Ws, exp: &str) -> Result<Vec<String>> {
    let shard = format!("_audit/{exp}/");
    let mut out = vec![];
    for p in step::pending_latest(ws)? {
        if p.status != PendingStatus::Pending || !(p.exp == exp || p.exp.starts_with(&shard)) {
            continue;
        }
        store::append_jsonl(&step::pending_path(ws), &PendingRec { ts: now(), status: PendingStatus::Failed, ok: Some(false), score: None, note: Some(NOTE.into()), ..p.clone() })?;
        out.push(p.kernel_ref);
    }
    Ok(out)
}

/// Back to the queue, only while the idea is still running on this experiment. Never counted
/// against the idea (no harness-error count, no attempt).
pub fn requeue_idea(ws: &Ws, id: &str, exp: &str) -> Result<bool> {
    let Some(i) = crate::ideas::get(ws, id)? else { return Ok(false) };
    if i.status != IdeaStatus::Running || i.exp.as_deref().is_some_and(|e| e != exp) {
        return Ok(false);
    }
    crate::ideas::set_status(ws, id, IdeaStatus::Queued, None, Some(&format!("requeued: {exp} was {NOTE}")))?;
    Ok(true)
}

/// Stop the Colab VMs of a stopped experiment (best effort).
pub async fn stop_colab(sessions: Vec<String>) {
    for s in sessions {
        colab_job::cancel(&s, NOTE).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ws() -> (tempfile::TempDir, Ws) {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("comps").join("xs");
        std::fs::create_dir_all(root.join("jobs")).unwrap();
        (d, Ws { slug: "xs".into(), root })
    }

    fn running_idea(w: &Ws, exp: &str) -> String {
        let idea = crate::ideas::add(w, IdeaDraft { text: format!("gradient boosting with tuned depth for {exp}"), ..Default::default() }, IdeaSource::User).unwrap().unwrap();
        crate::ideas::set_status(w, &idea.id, IdeaStatus::Running, Some(exp), None).unwrap();
        step::save_meta_pub(w, &ExpMeta { exp: exp.into(), idea: "x".into(), idea_id: Some(idea.id.clone()), ..Default::default() }).unwrap();
        idea.id
    }

    fn pending(w: &Ws, exp: &str, mode: &str, kref: &str) {
        store::append_jsonl(&step::pending_path(w), &PendingRec { ts: now(), exp: exp.into(), mode: mode.into(), kernel_ref: kref.into(), idea_id: None, status: PendingStatus::Pending, ok: None, score: None, note: None, accel: Some("Cpu".into()), timeout_s: None }).unwrap();
    }

    fn ledger(w: &Ws) -> Vec<LedgerRow> {
        store::read_jsonl(&w.ledger()).unwrap_or_default()
    }

    #[test]
    fn stopping_a_lane_frees_it_requeues_the_idea_and_writes_no_row() {
        let (_d, w) = ws();
        let id = running_idea(&w, "e0001");
        let pushed = step::Pushed { kref: "u/hk-xs-e0001-f".into(), version: None, accel: "Cpu".into(), timeout_s: 3600, key: "k".into(), pushed_at: now(), reserved_h: 0.0, budget_s: 0 };
        lanes::save(&w, &lanes::Lane { exp: "e0001".into(), idea_id: Some(id.clone()), stage: Stage::Full, kind: "worker".into(), full: Some(pushed), ..Default::default() }).unwrap();
        pending(&w, "e0001", "full", "u/hk-xs-e0001-f");
        pending(&w, "e0009", "full", "u/hk-xs-e0009-f");
        assert_eq!(lanes::in_flight(&w).unwrap().len(), 1);
        let errors_before = std::fs::read_to_string(w.root.join("idea_errors.json")).ok();

        let Outcome::Stopped(s) = stop(&w, "e0001", "via app").unwrap() else { panic!("not stopped") };
        assert_eq!((s.stage.as_str(), s.idea.as_deref(), s.requeued), ("full", Some(id.as_str()), true));
        assert_eq!(s.kernels, vec!["u/hk-xs-e0001-f".to_string()]);
        // The lane slot is free, the idea is queued, no ledger row, no attempt counted.
        assert!(lanes::in_flight(&w).unwrap().is_empty());
        let l = lanes::load(&w, "e0001").unwrap();
        assert!(l.committed && l.stage == Stage::Failed && l.failed_row.is_none());
        let i = crate::ideas::get(&w, &id).unwrap().unwrap();
        assert_eq!(i.status, IdeaStatus::Queued);
        assert!(i.reason.unwrap().contains(NOTE));
        assert!(ledger(&w).is_empty());
        assert_eq!(std::fs::read_to_string(w.root.join("idea_errors.json")).ok(), errors_before, "a user stop is not a harness error");
        // Its kernel row is closed; another experiment's is not.
        let p = step::pending_latest(&w).unwrap();
        let st = |e: &str| p.iter().find(|r| r.exp == e).unwrap().status;
        assert_eq!(st("e0001"), PendingStatus::Failed);
        assert_eq!(st("e0009"), PendingStatus::Pending);
        let ev: Vec<serde_json::Value> = crate::events::read_all(&w);
        assert!(ev.iter().any(|e| e["kind"] == "exp_stopped" && e["data"]["exp"] == "e0001" && e["data"]["requeued"] == true));
        // The timeline says why.
        let t = crate::stages::timeline(&w, "e0001");
        assert!(t.last().is_some_and(|r| r.detail.contains(NOTE)), "{t:?}");

        // A second stop is a harmless no-op.
        assert!(matches!(stop(&w, "e0001", "via app").unwrap(), Outcome::NotRunning(why) if why.contains("already stopped")));
        // A task that saved a stage after the stop: the next settle closes it again.
        let mut l = lanes::load(&w, "e0001").unwrap();
        l.stage = Stage::Smoke;
        l.committed = false;
        lanes::save(&w, &l).unwrap();
        assert!(settle(&w, "e0001").unwrap().is_some());
        assert!(lanes::in_flight(&w).unwrap().is_empty());
        // A row committed for it anyway is refused.
        let row = step::base_row_pub(&step::load_meta(&w, "e0001").unwrap(), ExpStatus::WorkerFailed, Some("late".into()));
        let c = step::commit_row(&w, row, Some(&id)).unwrap();
        assert!(!c.appended && ledger(&w).is_empty());
        assert_eq!(crate::ideas::get(&w, &id).unwrap().unwrap().status, IdeaStatus::Queued);
    }

    #[test]
    fn stopping_an_objective_experiment_abandons_it_and_requeues() {
        let (_d, w) = ws();
        let id = running_idea(&w, "e0002");
        let mut m = step::load_meta(&w, "e0002").unwrap();
        m.obj = Some(ObjMeta { task: "t".into(), stage: "build".into(), build_kref: Some("u/hk-xs-e0002-b".into()), ..Default::default() });
        step::save_meta_pub(&w, &m).unwrap();
        pending(&w, "e0002", "build", "u/hk-xs-e0002-b");
        pending(&w, "_audit/e0002/t/0", "audit", "u/hk-xs-e0002-a0");
        assert_eq!(crate::objstep::in_flight(&w).unwrap().len(), 1);
        assert_eq!(crate::objstep::builds_in_flight(&w).unwrap(), 1);

        let Outcome::Stopped(s) = stop(&w, "e0002", "via app").unwrap() else { panic!("not stopped") };
        assert_eq!((s.stage.as_str(), s.requeued), ("build", true));
        assert_eq!(s.kernels.len(), 2, "its build and audit shard rows: {:?}", s.kernels);
        assert!(crate::objstep::in_flight(&w).unwrap().is_empty());
        assert_eq!(crate::objstep::builds_in_flight(&w).unwrap(), 0);
        assert_eq!(step::load_meta(&w, "e0002").unwrap().obj.unwrap().stage, "abandoned");
        assert_eq!(crate::ideas::get(&w, &id).unwrap().unwrap().status, IdeaStatus::Queued);
        assert!(ledger(&w).is_empty());
        assert!(!w.root.join("idea_errors.json").exists());
    }

    #[test]
    fn stopping_a_finished_or_unknown_experiment_changes_nothing() {
        let (_d, w) = ws();
        // Unknown.
        assert!(matches!(stop(&w, "e0404", "via app").unwrap(), Outcome::NotRunning(why) if why.contains("no experiment")));
        assert!(!marker_path(&w, "e0404").exists());
        // Finished: a ledger row exists; its idea is done.
        let id = running_idea(&w, "e0003");
        crate::ideas::set_status(&w, &id, IdeaStatus::Done, Some("e0003"), Some("scored")).unwrap();
        lanes::save(&w, &lanes::Lane { exp: "e0003".into(), idea_id: Some(id.clone()), stage: Stage::Applied, committed: true, ..Default::default() }).unwrap();
        let row = step::base_row_pub(&step::load_meta(&w, "e0003").unwrap(), ExpStatus::Scored, None);
        step::commit_row(&w, row, Some(&id)).unwrap();
        let before = std::fs::read_to_string(lanes::lane_path(&w, "e0003")).unwrap();
        assert!(matches!(stop(&w, "e0003", "via app").unwrap(), Outcome::NotRunning(why) if why.contains("already finished")));
        assert_eq!(std::fs::read_to_string(lanes::lane_path(&w, "e0003")).unwrap(), before);
        assert_eq!(crate::ideas::get(&w, &id).unwrap().unwrap().status, IdeaStatus::Done);
        assert_eq!(ledger(&w).len(), 1);
        assert!(!marker_path(&w, "e0003").exists());
        // Scored and waiting to be applied: not stopped either.
        lanes::save(&w, &lanes::Lane { exp: "e0004".into(), stage: Stage::Scored, ..Default::default() }).unwrap();
        assert!(matches!(stop(&w, "e0004", "via app").unwrap(), Outcome::NotRunning(why) if why.contains("being recorded")));
        // A finished objective experiment.
        step::save_meta_pub(&w, &ExpMeta { exp: "e0005".into(), obj: Some(ObjMeta { stage: "done".into(), ..Default::default() }), ..Default::default() }).unwrap();
        assert!(matches!(stop(&w, "e0005", "via app").unwrap(), Outcome::NotRunning(_)));
        assert!(!crate::events::read_all::<serde_json::Value>(&w).iter().any(|e| e["kind"] == "exp_stopped"));
    }
}
