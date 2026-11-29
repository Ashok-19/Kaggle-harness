//! exact_objective experiments (docs/quantum-integration.md "The cycle for one experiment"):
//! one task + one generator. worker → lint → build kernel (agent code only, per-experiment slug
//! `hk-<slug>-<exp>-build`, docker image pinned) → artifacts downloaded and checked against the
//! manifest's sha256 → verify (desktop tasks inside a local limits scope; the others in a Kaggle
//! verify kernel `hk-<slug>-<exp>-verify`) → deterministic per-task acceptance → every verified
//! artifact banked → ledger row (+ `ledger_tasks.jsonl`).
//!
//! The state lives in `jobs/<exp>/meta.json` (`ExpMeta.obj`), so the daemon can run N builds at once
//! (build lanes) and one verify kernel at a time (the verify lane), and a restarted harness can pick
//! every experiment up where it was (`advance_all`).

use crate::engine;
use crate::kernel;
use crate::kjobs::{self, KStatus, Kaggle};
use crate::lint;
use crate::model::*;
use crate::objective::{self as obj, CandResult, VerifyDoc, VerifyInput};
use crate::ops;
use crate::paths::{self, Ws};
use crate::server::{self, ServerCtx};
use crate::step::{self, Committed};
use crate::store;
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

const MAX_DEBUG_ROUNDS: u32 = 3;
const VERIFY_TIMEOUT: Duration = Duration::from_secs(6 * 3600);

fn build_what(exp: &str) -> String {
    format!("{exp}-build")
}
fn verify_what(exp: &str) -> String {
    format!("{exp}-verify")
}

/// The experiment's target task: the `--task` override, else `task:<name>` in the idea's refs or
/// text, else the only task name the idea mentions.
pub fn target_task(comp: &Comp, text: &str, refs: &[String], over: Option<&str>) -> Result<String> {
    let o = obj::cfg(comp)?;
    if let Some(t) = over {
        if !o.tasks.iter().any(|x| x == t) {
            bail!("unknown task {t} (tasks: {})", o.tasks.join(", "));
        }
        return Ok(t.into());
    }
    let tagged = |s: &str| -> Option<String> {
        let l = s.to_lowercase();
        for key in ["task:", "task=", "[task:", "[task="] {
            if let Some(i) = l.find(key) {
                let rest = l[i + key.len()..].trim_start();
                let name: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
                if o.tasks.iter().any(|t| *t == name) {
                    return Some(name);
                }
            }
        }
        None
    };
    for r in refs {
        if let Some(t) = tagged(r) {
            return Ok(t);
        }
    }
    if let Some(t) = tagged(text) {
        return Ok(t);
    }
    let lt = text.to_lowercase();
    let words: Vec<&str> = lt.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).collect();
    let named: Vec<&String> = o.tasks.iter().filter(|t| words.contains(&t.as_str())).collect();
    if named.len() == 1 {
        return Ok(named[0].clone());
    }
    bail!("the idea names no single target task (add `task:<name>` to its refs or use --task; tasks: {})", o.tasks.join(", "))
}

// ---------------------------------------------------------------- worker side

/// `work/_sample/` for objective local checks: kit, evaluator copy, runner, config (score salt
/// only; champions as fallback costs; comp_dir = the read-only data mirror).
pub fn install_sample(ws: &Ws, comp: &Comp, task: &str) -> Result<()> {
    let ev = obj::evaluator_src(ws, comp)?;
    let sd = ws.sample_dir();
    paths::ensure_dir(&sd)?;
    std::fs::write(sd.join("hk.py"), kernel::KIT_SRC)?;
    std::fs::write(sd.join("evaluator.py"), &ev)?;
    std::fs::write(sd.join("run_local.py"), kernel::RUN_LOCAL_OBJECTIVE)?;
    let mut opts = kernel::ObjectiveOpts { target_tasks: vec![task.into()], ..Default::default() };
    for t in &obj::cfg(comp)?.tasks {
        if let Some(c) = obj::champion(ws, t)?.filter(|c| c.status == TaskBankStatus::Verified) {
            opts.fallback.insert(t.clone(), kernel::Fallback { cost: c.cost_score, source: c.source.label(), sha256: None });
        }
    }
    opts.reference_costs = obj::cfg(comp)?.reference_costs.clone();
    std::fs::write(sd.join("hk_config.json"), kernel::objective_local_config_json(comp, &ev, &opts, &obj::data_dir(ws).to_string_lossy()))?;
    Ok(())
}

pub fn objective_brief(ws: &Ws, comp: &Comp, exp: &str, idea: &str, task: &str, parent: Option<&str>) -> Result<String> {
    let o = obj::cfg(comp)?;
    let parent_s = match parent {
        Some(p) => format!("PARENT: build on `{p}/solution.py` (copy it into `{exp}/` first)."),
        None => "PARENT: none (start from scratch or from the competition data's reference circuits).".into(),
    };
    let limits = {
        let (n, l) = crate::limits::active_now(&crate::limits::load()?);
        crate::limits::brief_line(&n, &l)
    };
    Ok(format!(
        "COMPETITION CONTRACT (exact objective)\n\
         - Kaggle competition: `{c}` | tasks: {tasks} | metric: {m} (higher is better)\n\
         - A pinned harness evaluator scores artifacts; costs are deterministic for fixed bytes under a salt.\n\
         - Out of scope: {oos}\n\n\
         {plan}\n\n{goal}\n\n\
         BRIEF ({exp}, task `{task}`)\n\
         Idea to test: {idea}\n\n\
         Deliverable: `{exp}/solution.py` defining `build(out_dir, tasks=None)` that writes the `{task}` artifact in the\n\
         submission layout ({layout}) into `out_dir`, or up to {mc} candidates into `out_dir/c0`, `out_dir/c1`, ...\n\
         (optionally `out_dir/proxy_costs.json` = {{\"c0\": <your proxy cost>}}). Read the competition data with\n\
         `hk.comp_path(...)`; long searches must checkpoint and stop on `hk.time_left()` (budget {budget} s).\n\
         A parameter sweep belongs inside one build: emit the best candidates, not one experiment per setting.\n\
         Check it locally: `$HK_PY _sample/run_local.py {exp}/solution.py --task {task} --mode smoke --workers 1`\n\
         ($HK_PY is CPython 3.13 with numpy/scipy; kickmix needs 3.13). The local data has no reference dqi.kmb.\n\
         Then call `experiment_submit` with notes (what you built, local costs, observations). Stop after an accepted submit.\n\
         The harness runs your build in a Kaggle kernel (no evaluator there), verifies the artifacts itself (smoke, then\n\
         full shots, then hidden audit salts for improvers) and promotes per task. A failure resumes you with the error.\n\n\
         {limits}\n\n{parent_s}\n\n\
         REMINDER: {goal_line} Your task now: implement and submit `{exp}` for task `{task}`.",
        c = comp.competition,
        tasks = o.tasks.join(", "),
        m = comp.metric,
        oos = if comp.out_of_scope.is_empty() { "none listed".to_string() } else { comp.out_of_scope.join("; ") },
        plan = crate::context::plan_text(ws)?,
        goal = obj::goal_block(ws, comp)?,
        layout = o.layout.get(task).map(|l| l.join(", ")).unwrap_or_default(),
        mc = o.max_candidates,
        budget = o.build_budget_s,
        goal_line = format!("{} on `{}`: overall {:.5}; promotion needs every hidden audit salt and a worst-salt gain.", comp.target, comp.competition, obj::overall(ws, comp)?.0),
    ))
}

enum WorkerEnd {
    Submitted,
    Failed(LedgerRow),
}

/// Run (or resume) the experimenter until a lint-clean submit, with bounded debug rounds.
async fn worker_phase(ws: &Ws, comp: &Comp, meta: &mut ExpMeta, first_prompt: String) -> Result<WorkerEnd> {
    let exp = meta.exp.clone();
    let task = meta.obj.as_ref().map(|o| o.task.clone()).unwrap_or_default();
    install_sample(ws, comp, &task)?;
    let rt = paths::runtime_dir();
    paths::ensure_dir(&rt)?;
    let socket = rt.join(format!("{}-{exp}.sock", ws.slug));
    let ctx = Arc::new(ServerCtx::new(ws.clone(), comp.clone(), "experimenter", &exp));
    let handle = server::serve(socket.clone(), ctx.clone()).await?;
    let r = worker_loop(ws, comp, meta, first_prompt, &socket, &ctx).await;
    handle.abort();
    let _ = std::fs::remove_file(&socket);
    r
}

async fn worker_loop(ws: &Ws, comp: &Comp, meta: &mut ExpMeta, mut prompt: String, socket: &Path, ctx: &Arc<ServerCtx>) -> Result<WorkerEnd> {
    let exp = meta.exp.clone();
    loop {
        let round = meta.debug_rounds;
        let mut spec = step::worker_spec(ws, comp, &exp, prompt.clone(), socket, round)?;
        spec.resume = meta.obj.as_ref().and_then(|o| o.session.clone());
        // The data mirror is visible read-only (local checks); nothing else of the workspace is.
        if obj::data_dir(ws).exists() {
            spec.readonly.push(obj::data_dir(ws));
        }
        println!("  {exp}: experimenter round {round} ({} / {})", spec.model, spec.effort);
        let wo = {
            let _slot = crate::daemon::acquire_slot().await?;
            engine::run_worker(&spec).await?
        };
        meta.usage.add(&wo.usage);
        if let Some(rl) = &wo.rate_limit {
            crate::context::update_state(ws, |st| st.last_rate = Some(rl.clone()))?;
        }
        // G23: the usage limit (or an overage stop) ended the call: not the idea's fault. The
        // error path requeues the idea without a ledger row; the governor waits for the reset.
        if wo.usage_limited {
            ops::event(ws, "worker_usage_limited", json!({"exp": exp, "overage": wo.overage, "subtype": wo.subtype}))?;
            step::save_meta_pub(ws, meta)?;
            anyhow::bail!("{exp}: stopped by the Claude usage limit ({}); the idea is requeued", wo.subtype);
        }
        if let Some(v) = &wo.init_violation {
            ops::event(ws, "init_violation", json!({"exp": exp, "violation": v}))?;
            return Ok(WorkerEnd::Failed(step::base_row_pub(meta, ExpStatus::WorkerFailed, Some(format!("fail-closed init check: {v}")))));
        }
        // Stopped by the user (worker.stop): no debug round.
        if let Some(req) = crate::stages::stop_requested(ws, &exp) {
            ops::event(ws, "worker_stopped", json!({"exp": exp, "requeue": req.requeue, "via": req.via}))?;
            return Ok(WorkerEnd::Failed(step::base_row_pub(meta, ExpStatus::WorkerFailed, Some(crate::stages::stopped_failure(&req)))));
        }
        if !wo.session_id.is_empty() {
            if let Some(o) = meta.obj.as_mut() {
                o.session = Some(wo.session_id.clone());
            }
        }
        step::save_meta_pub(ws, meta)?;
        let notes = ctx.submitted.lock().unwrap().take();
        let can_resume = meta.obj.as_ref().and_then(|o| o.session.as_ref()).is_some();
        let Some(notes) = notes else {
            if round < MAX_DEBUG_ROUNDS && can_resume && wo.subtype != "timeout" {
                meta.debug_rounds += 1;
                prompt = format!("You stopped without an accepted `experiment_submit` for `{exp}`. Last result: {}\nFinish `{exp}/solution.py`, check it locally, and call `experiment_submit`.", store::tail(&wo.result_text, 1500));
                continue;
            }
            return Ok(WorkerEnd::Failed(step::base_row_pub(meta, ExpStatus::WorkerFailed, Some(format!("worker ended ({}) without an accepted submit: {}", wo.subtype, store::tail(&wo.result_text, 500))))));
        };
        meta.notes = notes;
        crate::stages::record(ws, &exp, "lint", "started", "", "objective");
        let lr = lint::lint_objective(&ws.exp_dir(&exp).join("solution.py"));
        crate::stages::record(ws, &exp, "lint", if lr.ok { "done" } else { "failed" }, &lr.problems.join("; "), "objective");
        if !lr.ok {
            if round < MAX_DEBUG_ROUNDS && can_resume {
                meta.debug_rounds += 1;
                prompt = format!("Lint failed after submit:\n- {}\nFix and resubmit.", lr.problems.join("\n- "));
                continue;
            }
            return Ok(WorkerEnd::Failed(step::base_row_pub(meta, ExpStatus::LintFailed, Some(lr.problems.join("; ")))));
        }
        step::save_meta_pub(ws, meta)?;
        return Ok(WorkerEnd::Submitted);
    }
}

// ---------------------------------------------------------------- kernels

fn append_pending(ws: &Ws, exp: &str, mode: &str, kref: &str, idea_id: Option<&str>, status: PendingStatus, ok: Option<bool>, note: Option<String>) -> Result<()> {
    store::append_jsonl(&step::pending_path(ws), &PendingRec { ts: now(), exp: exp.into(), mode: mode.into(), kernel_ref: kref.into(), idea_id: idea_id.map(String::from), status, ok, score: None, note, accel: None, timeout_s: None })
}

/// Push the build kernel for the experiment's current solution.
async fn push_build(ws: &Ws, comp: &Comp, kg: &Kaggle, meta: &mut ExpMeta) -> Result<String> {
    let o = obj::cfg(comp)?;
    let exp = meta.exp.clone();
    let task = meta.obj.as_ref().context("no objective meta")?.task.clone();
    let solution = std::fs::read_to_string(ws.exp_dir(&exp).join("solution.py"))?;
    let code = kernel::assemble_build(comp, &exp, &task, &solution)?;
    // Agent code: no kernel sources at all (continuation experiments come later).
    let spec = obj::harness_spec(ws, comp, kg, &build_what(&exp), code, vec![], &[])?;
    let dir = ws.jobs_dir().join(&exp).join("build");
    paths::ensure_dir(&dir)?;
    println!("  {exp}: build kernel {} pushing ...", spec.slug);
    let kref = kg.push_timed(&spec, &dir.join("push"), Duration::from_secs(o.build_budget_s + 1800)).await?;
    append_pending(ws, &exp, "build", &kref, meta.idea_id.as_deref(), PendingStatus::Pending, None, None)?;
    let ob = meta.obj.as_mut().unwrap();
    ob.stage = "build".into();
    ob.build_kref = Some(kref.clone());
    ob.candidates.clear();
    ob.verify.clear();
    step::save_meta_pub(ws, meta)?;
    let _ = std::fs::remove_file(ws.jobs_dir().join(&exp).join("verify_desktop.json"));
    let _ = std::fs::remove_file(ws.jobs_dir().join(&exp).join("verify_kaggle.json"));
    Ok(kref)
}

/// Collect a finished build kernel: HK_RESULT + manifest. Err(message) = the build failed.
async fn collect_build(ws: &Ws, comp: &Comp, kg: &Kaggle, meta: &mut ExpMeta, kref: &str) -> Result<std::result::Result<(), String>> {
    let o = obj::cfg(comp)?;
    let exp = meta.exp.clone();
    let out = ws.jobs_dir().join(&exp).join("build").join("out");
    let _ = std::fs::remove_dir_all(&out);
    let jo = match kg.collect(kref, &out, Duration::from_secs(o.build_budget_s + 3600), &["hk_artifacts/manifest.json"]).await {
        Ok(j) => j,
        Err(e) if kjobs::is_transient_err(&e) => return Err(e),
        Err(e) => {
            append_pending(ws, &exp, "build", kref, meta.idea_id.as_deref(), PendingStatus::Failed, Some(false), Some(store::tail(&format!("{e:#}"), 300)))?;
            return Ok(Err(format!("build kernel could not be collected: {e:#}")));
        }
    };
    store::append_jsonl(&ws.jobs(), &JobRecord { ts: now(), exp: Some(exp.clone()), kind: "build".into(), kernel_ref: kref.into(), status: format!("{:?}", jo.status), elapsed_s: Some(jo.elapsed_s), accel: "Cpu".into() })?;
    std::fs::write(ws.jobs_dir().join(&exp).join("build").join("log.txt"), store::tail(&jo.log_text, 200_000))?;
    let res = kernel::parse_result(&jo.log_text);
    let fail = match (&jo.status, &res) {
        (KStatus::Complete, Some(r)) if r.ok => None,
        (_, Some(r)) if !r.ok => Some(r.error.clone().unwrap_or_else(|| "build cell reported failure".into())),
        (KStatus::Complete, None) => Some("build kernel completed but printed no HK_RESULT line".into()),
        (s, _) => Some(format!("build kernel ended with status {s:?}\n{}", store::tail(&jo.log_tail, 2000))),
    };
    if let Some(f) = fail {
        append_pending(ws, &exp, "build", kref, meta.idea_id.as_deref(), PendingStatus::Done, Some(false), Some(store::tail(&f, 300)))?;
        return Ok(Err(format!("{f}\n\nLog tail:\n{}", store::tail(&jo.log_tail, 3000))));
    }
    let man: Value = store::load_json(&out.join("hk_artifacts").join("manifest.json")).context("build output has no hk_artifacts/manifest.json")?;
    if man["exp"].as_str() != Some(exp.as_str()) || man["kind"].as_str() != Some("build") {
        bail!("build manifest belongs to {:?}/{:?}, not {exp}", man["exp"], man["kind"]);
    }
    let cands: Vec<BuildCand> = serde_json::from_value(man["candidates"].clone())?;
    let task = meta.obj.as_ref().unwrap().task.clone();
    let cands: Vec<BuildCand> = cands.into_iter().filter(|c| c.task == task).collect();
    if cands.is_empty() {
        return Ok(Err(format!("the build wrote no {task} candidates")));
    }
    append_pending(ws, &exp, "build", kref, meta.idea_id.as_deref(), PendingStatus::Done, Some(true), None)?;
    let ob = meta.obj.as_mut().unwrap();
    ob.candidates = cands;
    ob.build_seconds = res.and_then(|r| r.runtime_s);
    ob.stage = "verify".into();
    step::save_meta_pub(ws, meta)?;
    Ok(Ok(()))
}

/// Download the desktop candidates' zips (within the cap), each checked against the manifest.
async fn fetch_desktop(ws: &Ws, comp: &Comp, kg: &Kaggle, meta: &ExpMeta, cands: &[BuildCand]) -> Result<Vec<(BuildCand, PathBuf)>> {
    let o = obj::cfg(comp)?;
    let exp = &meta.exp;
    let kref = meta.obj.as_ref().and_then(|x| x.build_kref.clone()).context("no build kernel")?;
    let dir = ws.jobs_dir().join(exp).join("build").join("artifacts");
    let mut out = vec![];
    let mut want = vec![];
    for c in cands {
        if c.zip_bytes / (1024 * 1024) > o.desktop_artifact_cap_mb {
            bail!("{} candidate {} is {} MB, above the desktop cap of {} MB", c.task, c.cand, c.zip_bytes / (1024 * 1024), o.desktop_artifact_cap_mb);
        }
        want.push(regex::escape(&c.zip));
    }
    let _ = std::fs::remove_dir_all(&dir);
    let pat = format!("^(?:.*/)?(?:{})$", want.join("|"));
    let (_, files) = kg.output_matching(&kref, &dir, &pat).await?;
    for c in cands {
        let f = files.iter().find(|p| p.file_name().map(|n| n.to_string_lossy() == c.zip).unwrap_or(false)).with_context(|| format!("build output has no {}", c.zip))?;
        let bytes = std::fs::read(f)?;
        let sha = store::sha256_hex(&bytes);
        if sha != c.zip_sha256 {
            bail!("{} does not match the manifest (zip sha256 {} vs {})", c.zip, &sha[..12], &c.zip_sha256[..12.min(c.zip_sha256.len())]);
        }
        out.push((c.clone(), f.clone()));
    }
    Ok(out)
}

/// Is a verify kernel of another experiment still running (the verify lane is one kernel)?
fn verify_lane_busy(ws: &Ws, except: &str) -> Result<bool> {
    Ok(step::pending_latest(ws)?.iter().any(|p| p.status == PendingStatus::Pending && matches!(p.mode.as_str(), "verify" | "ingest" | "reverify") && p.exp != except))
}

// ---------------------------------------------------------------- the state machine

/// Start an experiment: worker phase, then the build push. Returns a committed row if it ended
/// before the build (worker or lint failure).
pub async fn dispatch(ws: &Ws, comp: &Comp, kg: &Kaggle, idea: &str, parent: Option<&str>, idea_id: Option<&str>, task: &str) -> Result<(String, Option<Committed>)> {
    let exp = step::next_exp_id(ws)?;
    paths::ensure_dir(&ws.exp_dir(&exp))?;
    let _lock = step::lock_exp_pub(ws, &exp)?;
    let mut meta = ExpMeta {
        exp: exp.clone(),
        idea: idea.into(),
        idea_id: idea_id.map(String::from),
        parent: parent.map(String::from),
        started: Some(now()),
        obj: Some(ObjMeta { task: task.into(), stage: "worker".into(), ..Default::default() }),
        ..Default::default()
    };
    step::save_meta_pub(ws, &meta)?;
    if let Some(id) = idea_id {
        crate::ideas::set_status(ws, id, IdeaStatus::Running, Some(&exp), None)?;
    }
    ops::event(ws, "step_start", json!({"exp": exp, "idea": idea, "idea_id": idea_id, "parent": parent, "task": task}))?;
    println!("{exp} [{task}]: {idea}");
    let brief = objective_brief(ws, comp, &exp, idea, task, parent)?;
    match worker_phase(ws, comp, &mut meta, brief).await? {
        WorkerEnd::Failed(row) => {
            mark_stage(ws, &mut meta, "failed")?;
            let c = commit(ws, comp, row, &meta, None)?;
            return Ok((exp, Some(c)));
        }
        WorkerEnd::Submitted => {}
    }
    push_build(ws, comp, kg, &mut meta).await?;
    Ok((exp, None))
}

/// A harness-run experiment (no worker): `solution` is used as is (e.g. a trivial generator).
pub async fn dispatch_solution(ws: &Ws, comp: &Comp, kg: &Kaggle, idea: &str, task: &str, solution: &str) -> Result<(String, Option<Committed>)> {
    let exp = step::next_exp_id(ws)?;
    paths::ensure_dir(&ws.exp_dir(&exp))?;
    let _lock = step::lock_exp_pub(ws, &exp)?;
    std::fs::write(ws.exp_dir(&exp).join("solution.py"), solution)?;
    let mut meta = ExpMeta {
        exp: exp.clone(),
        idea: idea.into(),
        started: Some(now()),
        notes: "harness-run solution (no worker)".into(),
        obj: Some(ObjMeta { task: task.into(), stage: "worker".into(), ..Default::default() }),
        ..Default::default()
    };
    step::save_meta_pub(ws, &meta)?;
    let lr = lint::lint_objective(&ws.exp_dir(&exp).join("solution.py"));
    if !lr.ok {
        mark_stage(ws, &mut meta, "failed")?;
        let row = step::base_row_pub(&meta, ExpStatus::LintFailed, Some(lr.problems.join("; ")));
        return Ok((exp, Some(commit(ws, comp, row, &meta, None)?)));
    }
    ops::event(ws, "step_start", json!({"exp": exp, "idea": idea, "task": task, "harness": true}))?;
    push_build(ws, comp, kg, &mut meta).await?;
    Ok((exp, None))
}

fn mark_stage(ws: &Ws, meta: &mut ExpMeta, stage: &str) -> Result<()> {
    if let Some(o) = meta.obj.as_mut() {
        o.stage = stage.into();
    }
    step::save_meta_pub(ws, meta)
}

/// Experiments in flight (build or verify stage), oldest first.
pub fn in_flight(ws: &Ws) -> Result<Vec<ExpMeta>> {
    let mut v = vec![];
    let Ok(rd) = std::fs::read_dir(ws.jobs_dir()) else { return Ok(v) };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if !name.starts_with('e') || !e.path().join("meta.json").exists() {
            continue;
        }
        if let Ok(m) = step::load_meta(ws, &name) {
            if m.obj.as_ref().map(|o| matches!(o.stage.as_str(), "build" | "verify")).unwrap_or(false) && !step::ledger_has(ws, &m.exp)? {
                v.push(m);
            }
        }
    }
    v.sort_by(|a, b| a.exp.cmp(&b.exp));
    Ok(v)
}

pub fn builds_in_flight(ws: &Ws) -> Result<usize> {
    Ok(in_flight(ws)?.iter().filter(|m| m.obj.as_ref().map(|o| o.stage == "build").unwrap_or(false)).count())
}

/// Move one experiment forward. `block` waits on kernels; otherwise a running kernel returns
/// None at once. Returns the committed row once the experiment is finished.
pub async fn drive(ws: &Ws, comp: &Comp, kg: &Kaggle, exp: &str, block: bool) -> Result<Option<Committed>> {
    if step::exp_locked_by_other_pub(ws, exp) {
        return Ok(None);
    }
    let _lock = step::lock_exp_pub(ws, exp)?;
    loop {
        let mut meta = step::load_meta(ws, exp)?;
        let ob = meta.obj.clone().context("not an objective experiment")?;
        match ob.stage.as_str() {
            "build" => {
                let kref = ob.build_kref.clone().context("build stage without a kernel")?;
                if !block {
                    match kg.status(&kref).await {
                        Ok(s) if s.is_terminal() => {}
                        Ok(KStatus::Unknown(_)) | Ok(_) => return Ok(None),
                        Err(e) if kjobs::is_transient_err(&e) => return Ok(None),
                        Err(_) => {}
                    }
                }
                match collect_build(ws, comp, kg, &mut meta, &kref).await? {
                    Ok(()) => continue,
                    Err(msg) => {
                        if let Some(c) = debug_or_fail(ws, comp, kg, &mut meta, "build", &msg, ExpStatus::RunFailed).await? {
                            return Ok(Some(c));
                        }
                        if !block {
                            return Ok(None);
                        }
                    }
                }
            }
            "verify" => {
                let o = obj::cfg(comp)?;
                let (desk, kag): (Vec<BuildCand>, Vec<BuildCand>) = ob.candidates.iter().cloned().partition(|c| o.desktop_tasks.contains(&c.task));
                let dpath = ws.jobs_dir().join(exp).join("verify_desktop.json");
                let kpath = ws.jobs_dir().join(exp).join("verify_kaggle.json");
                if !desk.is_empty() && !dpath.exists() {
                    let files = fetch_desktop(ws, comp, kg, &meta, &desk).await?;
                    let inputs: Vec<VerifyInput> = files.iter().map(|(c, f)| VerifyInput { id: format!("{}:{}", c.cand, c.task), task: c.task.clone(), zip: f.clone(), sha256: Some(c.sha256.clone()) }).collect();
                    let t0 = std::time::Instant::now();
                    println!("  {exp}: verifying {} candidate(s) on the desktop ...", inputs.len());
                    let doc = obj::verify_desktop(ws, comp, &inputs, &ws.jobs_dir().join(exp).join("verify")).await?;
                    // Keep local copies of what may be banked.
                    for (c, f) in &files {
                        let keep = obj::artifact_store(ws, &c.task, &c.sha256);
                        if doc.results.iter().any(|r| r.id == format!("{}:{}", c.cand, c.task) && r.cost_score.is_some()) && !keep.exists() {
                            paths::ensure_dir(keep.parent().unwrap())?;
                            std::fs::copy(f, &keep)?;
                        }
                    }
                    let _ = std::fs::remove_dir_all(ws.jobs_dir().join(exp).join("build").join("artifacts"));
                    store::save_json(&dpath, &doc)?;
                    let mut m2 = step::load_meta(ws, exp)?;
                    if let Some(x) = m2.obj.as_mut() {
                        x.verify_seconds = Some(x.verify_seconds.unwrap_or(0.0) + t0.elapsed().as_secs_f64());
                    }
                    step::save_meta_pub(ws, &m2)?;
                    continue;
                }
                if !kag.is_empty() && !kpath.exists() {
                    let job = ob.verify.iter().find(|v| v.kind == "kaggle").cloned();
                    match job.and_then(|j| j.kernel_ref) {
                        None => {
                            if verify_lane_busy(ws, exp)? && !block {
                                return Ok(None);
                            }
                            let ev = obj::evaluator_src(ws, comp)?;
                            let (cfgv, ids) = obj::kaggle_verify_cfg(ws, comp, exp, &kag)?;
                            let code = kernel::assemble_verify(&ev, &cfgv)?;
                            let build_ref = ob.build_kref.clone().context("no build kernel")?;
                            let spec = obj::harness_spec(ws, comp, kg, &verify_what(exp), code, vec![build_ref], &[])?;
                            let dir = ws.jobs_dir().join(exp).join("kverify");
                            println!("  {exp}: verify kernel {} pushing ...", spec.slug);
                            let k = kg.push_timed(&spec, &dir.join("push"), VERIFY_TIMEOUT).await?;
                            // The pushed script holds audit salts: keep no copy of it on disk.
                            let _ = std::fs::remove_file(dir.join("push").join("main.py"));
                            append_pending(ws, exp, "verify", &k, meta.idea_id.as_deref(), PendingStatus::Pending, None, None)?;
                            meta.obj.as_mut().unwrap().verify.push(VerifyJob { kind: "kaggle".into(), kernel_ref: Some(k), started: Some(now()), salt_ids: ids, ..Default::default() });
                            step::save_meta_pub(ws, &meta)?;
                            if !block {
                                return Ok(None);
                            }
                            continue;
                        }
                        Some(k) => {
                            if !block {
                                match kg.status(&k).await {
                                    Ok(s) if s.is_terminal() => {}
                                    Err(e) if !kjobs::is_transient_err(&e) => {}
                                    _ => return Ok(None),
                                }
                            }
                            let out = ws.jobs_dir().join(exp).join("kverify").join("out");
                            let _ = std::fs::remove_dir_all(&out);
                            let jo = kg.collect(&k, &out, VERIFY_TIMEOUT, &["hk_verify.json"]).await?;
                            std::fs::write(ws.jobs_dir().join(exp).join("kverify").join("log.txt"), store::tail(&jo.log_text, 200_000))?;
                            store::append_jsonl(&ws.jobs(), &JobRecord { ts: now(), exp: Some(exp.into()), kind: "verify".into(), kernel_ref: k.clone(), status: format!("{:?}", jo.status), elapsed_s: Some(jo.elapsed_s), accel: "Cpu".into() })?;
                            let doc = match kernel::parse_result(&jo.log_text) {
                                Some(r) => obj::doc_from_result(&r).0,
                                None => VerifyDoc { ok: false, error: Some(format!("verify kernel ended {:?} without HK_RESULT: {}", jo.status, store::tail(&jo.log_tail, 1500))), ..Default::default() },
                            };
                            append_pending(ws, exp, "verify", &k, meta.idea_id.as_deref(), PendingStatus::Done, Some(doc.ok), doc.error.as_ref().map(|e| store::tail(e, 300)))?;
                            if !doc.ok && jo.status != KStatus::Complete {
                                // A harness-side failure: count the attempt and retry once.
                                let j = meta.obj.as_mut().unwrap().verify.iter_mut().find(|v| v.kind == "kaggle").unwrap();
                                j.attempts += 1;
                                if j.attempts < 2 {
                                    j.kernel_ref = None;
                                    step::save_meta_pub(ws, &meta)?;
                                    continue;
                                }
                            }
                            store::save_json(&kpath, &doc)?;
                            continue;
                        }
                    }
                }
                // Every place verified: finish.
                let mut docs = vec![];
                for p in [&dpath, &kpath] {
                    if p.exists() {
                        docs.push(store::load_json::<VerifyDoc>(p)?);
                    }
                }
                let all_broken = docs.iter().flat_map(|d| d.results.iter()).all(|r| r.error.is_some()) || docs.iter().any(|d| !d.ok);
                if all_broken {
                    let msg = docs.iter().flat_map(|d| d.error.iter().cloned().chain(d.results.iter().filter_map(|r| r.error.as_ref().map(|e| format!("{}: {e}", r.id))))).collect::<Vec<_>>().join("\n");
                    if let Some(c) = debug_or_fail(ws, comp, kg, &mut meta, "verify", &format!("every candidate failed verification:\n{msg}"), ExpStatus::SmokeFailed).await? {
                        return Ok(Some(c));
                    }
                    if !block {
                        return Ok(None);
                    }
                    continue;
                }
                let row = finish(ws, comp, &meta, &docs)?;
                mark_stage(ws, &mut meta, "done")?;
                let c = commit(ws, comp, row.0, &meta, Some(row.1))?;
                if let Some(id) = &meta.idea_id {
                    crate::ideas::set_status(ws, id, IdeaStatus::Done, Some(exp), Some(&step::outcome_text(&c.row)))?;
                }
                return Ok(Some(c));
            }
            _ => return Ok(None),
        }
    }
}

/// A failed build or verification: resume the worker with the error (bounded), re-lint and
/// re-push the build; or write the failed row. Returns the committed row when it gave up.
async fn debug_or_fail(ws: &Ws, comp: &Comp, kg: &Kaggle, meta: &mut ExpMeta, stage: &str, msg: &str, status: ExpStatus) -> Result<Option<Committed>> {
    let can = meta.debug_rounds < MAX_DEBUG_ROUNDS && meta.obj.as_ref().and_then(|o| o.session.clone()).is_some();
    if can {
        meta.debug_rounds += 1;
        let prompt = crate::context::debug_message(&meta.exp, stage, msg, "");
        mark_stage(ws, meta, "worker")?;
        match worker_phase(ws, comp, meta, prompt).await? {
            WorkerEnd::Submitted => {
                push_build(ws, comp, kg, meta).await?;
                return Ok(None);
            }
            WorkerEnd::Failed(row) => {
                mark_stage(ws, meta, "failed")?;
                let c = commit(ws, comp, row, meta, None)?;
                crate::stages::settle_stopped(ws, meta.idea_id.as_deref(), &meta.exp)?;
                return Ok(Some(c));
            }
        }
    }
    mark_stage(ws, meta, "failed")?;
    let mut row = step::base_row_pub(meta, status, Some(store::tail(msg, 800)));
    row.kernel_ref = meta.obj.as_ref().and_then(|o| o.build_kref.clone());
    let c = commit(ws, comp, row, meta, None)?;
    if let Some(id) = &meta.idea_id {
        crate::ideas::set_status(ws, id, IdeaStatus::Done, Some(&meta.exp), Some(&step::outcome_text(&c.row)))?;
    }
    Ok(Some(c))
}

/// Acceptance, bank, card and ledger rows for a verified experiment.
fn finish(ws: &Ws, comp: &Comp, meta: &ExpMeta, docs: &[VerifyDoc]) -> Result<(LedgerRow, LedgerTaskRow)> {
    let o = obj::cfg(comp)?;
    let ob = meta.obj.as_ref().unwrap();
    let exp = meta.exp.as_str();
    let task = ob.task.clone();
    let reference = o.reference_costs[&task];
    let before = obj::champion(ws, &task)?.filter(|c| c.status == TaskBankStatus::Verified);
    let before_cost = before.as_ref().map(|c| c.cost_score).unwrap_or(reference);
    let kref = ob.build_kref.clone().unwrap_or_default();
    let cands = ob.candidates.clone();
    let place = |r: &CandResult| {
        let (cand, t) = r.id.split_once(':')?;
        let c = cands.iter().find(|c| c.cand == cand && c.task == t)?;
        let path = if o.desktop_tasks.contains(&c.task) {
            obj::artifact_store(ws, &c.task, &c.sha256).to_string_lossy().to_string()
        } else {
            format!("kaggle:{kref}:hk_artifacts/{}", c.zip)
        };
        Some((TaskSource { kind: "exp".into(), exp: Some(exp.into()), cand: Some(cand.into()), kernel_ref: Some(kref.clone()), ..Default::default() }, "own".to_string(), path, c.zip_bytes, None))
    };
    let mut applied = obj::Applied::default();
    for d in docs {
        let a = obj::apply_results(ws, comp, d, &place)?;
        applied.banked.extend(a.banked);
        applied.promoted.extend(a.promoted);
        applied.decisions.extend(a.decisions);
    }
    let results: Vec<&CandResult> = docs.iter().flat_map(|d| d.results.iter()).collect();
    let best = results.iter().filter_map(|r| r.cost_score.map(|c| (c, *r))).min_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
    let promoted = applied.promoted.iter().any(|p| p.0 == task);
    let (overall_now, _) = obj::overall(ws, comp)?;
    let score = match best {
        Some((c, _)) => if promoted { overall_now } else { obj::overall_with(ws, comp, &task, c)? },
        None => overall_now,
    };
    let mut log_ratios = std::collections::BTreeMap::new();
    if let Some((c, _)) = best {
        log_ratios.insert(task.clone(), (reference / c).ln());
    }
    let log_gain = best.map(|(c, _)| (before_cost / c).ln());
    // Harness state (the champion field is a cache for displays; the overall is computed on read).
    let mut st = crate::context::load_state(ws)?;
    if promoted {
        st.prev_champion = st.champion.clone();
        st.champion = Some(Champion { exp: exp.into(), holdout: overall_now, lb: None });
        st.champion_changed = true;
        st.stall = 0;
    } else {
        st.stall += 1;
    }
    crate::context::save_state(&ws, &st)?;
    let card = json!({
        "exp": exp, "idea": meta.idea, "idea_id": meta.idea_id, "parent": meta.parent, "task": task,
        "status": "scored", "overall_with_best": score, "overall_now": overall_now,
        "champion_before": before.as_ref().map(|c| json!({"source": c.source.label(), "cost_score": c.cost_score, "cost_audit_worst": c.cost_audit_worst})),
        "candidates": applied.decisions, "banked": applied.banked, "promoted": applied.promoted.iter().map(|p| json!({"task": p.0, "sha": p.1, "acceptance": p.2})).collect::<Vec<_>>(),
        "build_kernel": kref, "build_seconds": ob.build_seconds, "verify_seconds": ob.verify_seconds,
        "data_sha": docs.iter().find_map(|d| d.data_sha.clone()),
        "worker_notes": store::tail(&meta.notes, 2000), "debug_rounds": meta.debug_rounds,
        "rule": "promotion: every hidden audit salt passes at full shots, worst-salt cost beats the champion by > min_rel_gain and by more than the salt spread",
    });
    store::save_json(&ws.cards_dir().join(format!("{exp}.json")), &card)?;
    println!(
        "  {exp}: {task} best cost {} (ratio {}), overall {score:.5}{}",
        best.map(|b| format!("{:.6e}", b.0)).unwrap_or("-".into()),
        best.map(|b| format!("{:.4}", reference / b.0)).unwrap_or("-".into()),
        if promoted { " NEW TASK CHAMPION" } else { "" }
    );
    let mut row = step::base_row_pub(meta, ExpStatus::Scored, None);
    row.holdout = Some(score);
    row.kernel_ref = Some(kref.clone());
    row.banked = !applied.banked.is_empty();
    row.champion = promoted;
    row.kit_sha = Some(kernel::build_kit_sha());
    row.runtime_s = ob.build_seconds.map(|b| b + ob.verify_seconds.unwrap_or(0.0));
    row.pred_hash = best.and_then(|b| b.1.sha256.clone());
    let trow = LedgerTaskRow { exp: exp.into(), ts: now(), task: task.clone(), log_ratios, log_gain, promoted, candidates: card["candidates"].as_array().cloned().unwrap_or_default() };
    Ok((row, trow))
}

fn commit(ws: &Ws, comp: &Comp, row: LedgerRow, meta: &ExpMeta, trow: Option<LedgerTaskRow>) -> Result<Committed> {
    let _ = comp;
    let trow = trow.unwrap_or_else(|| LedgerTaskRow {
        exp: row.exp.clone(),
        ts: now(),
        task: meta.obj.as_ref().map(|o| o.task.clone()).unwrap_or_default(),
        log_ratios: Default::default(),
        log_gain: None,
        promoted: false,
        candidates: vec![],
    });
    let c = step::commit_row(ws, row, meta.idea_id.as_deref())?;
    if c.appended {
        store::append_jsonl(&obj::ledger_tasks_path(ws), &trow)?;
    }
    Ok(c)
}

/// Move every in-flight experiment forward without blocking (daemon ticks, reconcile), and
/// collect finished ingest kernels. Returns newly committed rows.
pub async fn advance_all(ws: &Ws, comp: &Comp, kg: &Kaggle) -> Result<Vec<Committed>> {
    let mut out = vec![];
    for m in in_flight(ws)? {
        match drive(ws, comp, kg, &m.exp, false).await {
            Ok(Some(c)) => out.push(c),
            Ok(None) => {}
            Err(e) => {
                println!("  {}: {e:#}", m.exp);
                ops::event(ws, "objective_advance_error", json!({"exp": m.exp, "error": format!("{e:#}")}))?;
            }
        }
    }
    // Re-verify kernels (data drift).
    for p in step::pending_latest(ws)?.into_iter().filter(|p| p.mode == "reverify" && p.status == PendingStatus::Pending) {
        let task = p.exp.trim_start_matches("_reverify/").to_string();
        match obj::collect_reverify(ws, comp, kg, &task, false).await {
            Ok(Some(msg)) => println!("{msg}"),
            Ok(None) => {}
            Err(e) => {
                println!("re-verify {task}: {e:#}");
                ops::event(ws, "reverify_error", json!({"task": task, "error": format!("{e:#}")}))?;
            }
        }
    }
    // Ingest kernels.
    for p in step::pending_latest(ws)?.into_iter().filter(|p| p.mode == "ingest" && p.status == PendingStatus::Pending) {
        let name = p.exp.trim_start_matches("_ingest/").to_string();
        match obj::collect_ingest(ws, comp, kg, &name, false).await {
            Ok(Some(rep)) => println!("ingest {name}: {}", serde_json::to_string(&rep.applied).unwrap_or_default()),
            Ok(None) => {}
            Err(e) => {
                println!("ingest {name}: {e:#}");
                ops::event(ws, "ingest_error", json!({"job": name, "error": format!("{e:#}")}))?;
            }
        }
    }
    Ok(out)
}

/// `hk step` for an objective competition: the whole cycle, blocking.
pub async fn step_blocking(ws: &Ws, comp: &Comp, idea: &str, parent: Option<&str>, idea_id: Option<&str>, task: &str) -> Result<Committed> {
    let kg = Kaggle::new()?;
    let (exp, early) = dispatch(ws, comp, &kg, idea, parent, idea_id, task).await?;
    if let Some(c) = early {
        return Ok(c);
    }
    finish_blocking(ws, comp, &kg, &exp).await
}

pub async fn finish_blocking(ws: &Ws, comp: &Comp, kg: &Kaggle, exp: &str) -> Result<Committed> {
    loop {
        if let Some(c) = drive(ws, comp, kg, exp, true).await? {
            return Ok(c);
        }
        if step::ledger_has(ws, exp)? {
            bail!("{exp} was finished by another process");
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::objective::tests::{obj_cfg, ws_with};
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn target_task_from_override_refs_text() {
        let comp = Comp { scorer: ScorerType::ExactObjective, objective: Some(obj_cfg()), ..Default::default() };
        assert_eq!(target_task(&comp, "anything", &[], Some("b")).unwrap(), "b");
        assert!(target_task(&comp, "anything", &[], Some("zz")).is_err());
        assert_eq!(target_task(&comp, "x", &["task:c".into()], None).unwrap(), "c");
        assert_eq!(target_task(&comp, "Shorter loaders [task=a]", &[], None).unwrap(), "a");
        assert_eq!(target_task(&comp, "improve the b circuit", &[], None).unwrap(), "b");
        assert!(target_task(&comp, "improve a and b", &[], None).is_err());
    }

    /// A fake evaluator with the internals the objective tool uses: task `a` is `a.txt` (desktop),
    /// `b` is `b.txt` (Kaggle); the file holds "cost" or "cost,salt-sensitive-extra". Pure Python.
    pub const FAKE_EV: &str = r#"
import hashlib, os, pathlib, shutil, zipfile
TASKS = ("a", "b", "c")
_ERRORS = (ValueError, OSError)
def find_comp_dir(root=None):
    return root or "/nonexistent"
def prepare(comp_dir=None):
    return find_comp_dir(comp_dir)
def data_sha(comp_dir):
    return "d1"
def _modules(comp_dir):
    return {}
def task_artifacts(root, task):
    if task == "c":
        d = os.path.join(root, "c")
        return sorted("c/" + n for n in os.listdir(d)) if os.path.isdir(d) else []
    return [task + ".txt"] if os.path.exists(os.path.join(root, task + ".txt")) else []
def reference_artifacts(comp_dir, task):
    return comp_dir, []
def sha_files(root, rels):
    h = hashlib.sha256()
    for r in sorted(rels):
        h.update(r.encode() + b"\0")
        h.update(open(os.path.join(root, r), "rb").read())
        h.update(b"\0")
    return h.hexdigest()
def check_files(root, tasks=None, comp_dir=None):
    return [] if all(task_artifacts(root, t) for t in tasks) else ["missing"]
SCORE = "score-salt-visible-to-workers-0123456789"
def _cost(root, task, salt, smoke):
    v = open(os.path.join(root, task + ".txt")).read().strip().split(",")
    if len(v) > 1 and v[1] == "fail" and salt != SCORE:
        raise ValueError("wrong on a rare branch")
    return float(v[0]) * (1.5 if smoke else 1.0)
def _v(task):
    def f(m, root, salt, smoke, workers=None):
        return {"score": _cost(root, task, salt, smoke)}
    return f
_VERIFY = {"a": _v("a"), "b": _v("b"), "c": _v("c")}
def _summary(task, r):
    return {"cost": r["score"]}
def unpack_submission(zip_path, dest):
    with zipfile.ZipFile(zip_path) as z:
        z.extractall(dest)
    return [], {t: task_artifacts(dest, t) for t in TASKS if task_artifacts(dest, t)}
def validate_zip(zip_path, comp_dir=None):
    import tempfile
    d = tempfile.mkdtemp()
    errs, found = unpack_submission(zip_path, d)
    for t in TASKS:
        if t not in found:
            errs.append("no " + t)
        elif t != "c" and open(os.path.join(d, t + ".txt")).read().startswith("bad"):
            errs.append(t + " is invalid: unsupported instruction")
    data = open(zip_path, "rb").read()
    return {"valid": not errs, "errors": errs, "tasks": {t: sha_files(d, r) for t, r in found.items()},
            "zip_sha256": hashlib.sha256(data).hexdigest(), "bytes": len(data)}
"#;

    /// Fake kaggle CLI: per-experiment build kernels; e0001's completed (manifest + zip), e0002's
    /// errored. Outputs are routed by kernel slug, so concurrent experiments can't be mixed up.
    fn fake_kaggle(dir: &Path, zip_for_e1: &Path, man_e1: &str) -> PathBuf {
        let fx = dir.join("fx");
        std::fs::create_dir_all(fx.join("e0001/hk_artifacts")).unwrap();
        std::fs::create_dir_all(fx.join("e0002")).unwrap();
        std::fs::copy(zip_for_e1, fx.join("e0001/hk_artifacts/a-c0.zip")).unwrap();
        std::fs::write(fx.join("e0001/hk_artifacts/manifest.json"), man_e1).unwrap();
        let res = json!({"exp": "e0001", "mode": "build", "ok": true, "error": null, "holdout_score": null, "pred_hash": "p", "n_holdout": null, "n_test": null, "runtime_s": 3.0, "kit_sha": "k"});
        std::fs::write(fx.join("e0001/hk-gq-e0001-build.log"), json!([{"stream_name": "stdout", "time": 1.0, "data": format!("HK_RESULT {res}\n")}]).to_string()).unwrap();
        let bad = json!({"exp": "e0002", "mode": "build", "ok": false, "error": "Traceback: ValueError boom", "holdout_score": null, "pred_hash": null, "n_holdout": null, "n_test": null, "runtime_s": 3.0, "kit_sha": "k"});
        std::fs::write(fx.join("e0002/hk-gq-e0002-build.log"), json!([{"stream_name": "stdout", "time": 1.0, "data": format!("HK_RESULT {bad}\n")}]).to_string()).unwrap();
        let script = dir.join("fake-kaggle");
        std::fs::write(
            &script,
            format!(
                r#"#!/bin/sh
F={fx}
case "$1 $2" in
"kernels status")
  case "$3" in
    *e0001-build) echo "$3 has status \"KernelWorkerStatus.COMPLETE\"" ;;
    *e0002-build) echo "$3 has status \"KernelWorkerStatus.ERROR\"" ;;
    *) echo "$3 has status \"KernelWorkerStatus.RUNNING\"" ;;
  esac ;;
"kernels output")
  echo "$3" >> "$F/outputs"
  case "$3" in
    *e0001-build) cp -r "$F"/e0001/* "$5"/ ;;
    *e0002-build) cp -r "$F"/e0002/* "$5"/ ;;
  esac ;;
*) echo "unexpected: $*" >&2; exit 1 ;;
esac
"#,
                fx = fx.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        script
    }

    fn py_zip(zip: &Path, name: &str, body: &str) {
        let st = std::process::Command::new("python3")
            .args(["-c", "import sys, zipfile\nz = zipfile.ZipFile(sys.argv[1], 'w')\nz.writestr(sys.argv[2], sys.argv[3])\nz.close()"])
            .arg(zip)
            .arg(name)
            .arg(body)
            .status()
            .unwrap();
        assert!(st.success());
    }

    fn task_sha(name: &str, body: &str) -> String {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        h.update(name.as_bytes());
        h.update(b"\0");
        h.update(body.as_bytes());
        h.update(b"\0");
        hex::encode(h.finalize())
    }

    fn bank_local(ws: &Ws, d: &Path, task: &str, body: &str) -> TaskBankRec {
        let name = if task == "c" { "c/x0.txt".to_string() } else { format!("{task}.txt") };
        let z = d.join(format!("{task}-{body}.zip"));
        py_zip(&z, &name, body);
        let sha = task_sha(&name, body);
        let cost: f64 = body.trim_start_matches("bad").parse().unwrap_or(1.0);
        let mut r = crate::objective::tests::rec(task, &sha, cost, Some(cost), "exp");
        r.path = z.to_string_lossy().into();
        obj::bank_add(ws, &r).unwrap();
        r
    }

    /// Desktop zip assembly with the evaluator's file rules, and one-task-delta probes against
    /// the last scored zip (largest log-gain task first, every other task unchanged).
    #[tokio::test]
    async fn one_task_delta_probe_assembly_and_validation() {
        let d = tempfile::tempdir().unwrap();
        let (ws, mut comp) = ws_with(&d.path().join("ws"));
        std::fs::create_dir_all(obj::evaluator_dir(&ws)).unwrap();
        std::fs::write(obj::evaluator_path(&ws), FAKE_EV).unwrap();
        comp.objective.as_mut().unwrap().evaluator_sha = kernel::sha256_hex(FAKE_EV);
        store::save_json(&ws.comp_json(), &comp).unwrap();
        std::env::set_var("HK_OBJ_PY", "python3");
        let kg = Kaggle::with_bin("u", "/bin/false");
        let a1 = bank_local(&ws, d.path(), "a", "50");
        let b1 = bank_local(&ws, d.path(), "b", "500");
        let c1 = bank_local(&ws, d.path(), "c", "8");
        for r in [&a1, &b1, &c1] {
            obj::promote(&ws, r, "t").unwrap();
        }
        // First probe: the calibration probe of all champions (a user gate, nothing submitted).
        let g = match obj::probe(&ws, &comp, &kg).await.unwrap() {
            obj::ProbeOutcome::Gate { gate, summary } => {
                assert!(summary.contains("calibration"), "{summary}");
                gate
            }
            other => panic!("{other:?}"),
        };
        let gate = ops::gates(&ws).unwrap()[&g].clone();
        assert_eq!(gate.status, GateStatus::Open);
        assert_eq!(gate.data["calibration"], json!(true));
        let zip = gate.data["file"].as_str().unwrap().to_string();
        assert!(Path::new(&zip).exists());
        // A second probe while that gate is open does nothing.
        assert!(matches!(obj::probe(&ws, &comp, &kg).await.unwrap(), obj::ProbeOutcome::Nothing(_)));
        obj::record_scored(&ws, &gate, 1.7).unwrap();
        let st = obj::load_state(&ws).unwrap();
        assert_eq!(st.last_scored.as_ref().unwrap().tasks["a"], a1.sha256);
        // New champions for a (small gain) and c (large gain): the probe changes only c.
        let a2 = bank_local(&ws, d.path(), "a", "45");
        let c2 = bank_local(&ws, d.path(), "c", "4");
        obj::promote(&ws, &a2, "t").unwrap();
        obj::promote(&ws, &c2, "t").unwrap();
        let g2 = match obj::probe(&ws, &comp, &kg).await.unwrap() {
            obj::ProbeOutcome::Gate { gate, .. } => gate,
            other => panic!("{other:?}"),
        };
        let gate2 = ops::gates(&ws).unwrap()[&g2].clone();
        assert_eq!(gate2.data["delta_task"], json!("c"));
        assert_eq!(gate2.data["tasks"]["c"], json!(c2.sha256));
        assert_eq!(gate2.data["tasks"]["a"], json!(a1.sha256), "a stays as in the last scored zip");
        assert_eq!(gate2.data["tasks"]["b"], json!(b1.sha256));
        let want = ((100.0f64 / 50.0) * (1000.0 / 500.0) * (10.0 / 4.0)).powf(1.0 / 3.0);
        assert!((gate2.data["holdout"].as_f64().unwrap() - want).abs() < 1e-9);
        obj::record_scored(&ws, &gate2, 1.8).unwrap();
        assert!(Path::new(&zip).exists() == false, "the superseded scored zip is dropped; the last one is kept");
        assert!(Path::new(gate2.data["file"].as_str().unwrap()).exists());
        // Next: a; then nothing left to probe.
        let g3 = match obj::probe(&ws, &comp, &kg).await.unwrap() {
            obj::ProbeOutcome::Gate { gate, .. } => gate,
            other => panic!("{other:?}"),
        };
        let gate3 = ops::gates(&ws).unwrap()[&g3].clone();
        assert_eq!(gate3.data["delta_task"], json!("a"));
        ops::decide(&ws, &gate3, GateStatus::Rejected, gate3.data.clone()).unwrap();
        assert!(matches!(obj::probe(&ws, &comp, &kg).await.unwrap(), obj::ProbeOutcome::Nothing(_)), "at most one probe per task champion");
        // A champion artifact that breaks the file rules: no gate, the zip is refused.
        let bad = bank_local(&ws, d.path(), "b", "bad400");
        obj::promote(&ws, &bad, "t").unwrap();
        let e = obj::probe(&ws, &comp, &kg).await.unwrap_err();
        assert!(format!("{e:#}").contains("unsupported instruction"), "{e:#}");
        // Data drift blocks probes.
        let mut st = obj::load_state(&ws).unwrap();
        obj::mark_drift(&ws, &mut st, Some("d9".into()), "test").unwrap();
        assert!(matches!(obj::probe(&ws, &comp, &kg).await.unwrap(), obj::ProbeOutcome::Nothing(w) if w.contains("blocked")));
    }

    /// data_sha drift: the bank is voided, probes are blocked, the desktop artifacts are
    /// re-verified automatically under the new data, champions re-pointed, and the block lifts.
    #[tokio::test]
    async fn data_sha_drift_reverifies_bank_and_unblocks() {
        let d = tempfile::tempdir().unwrap();
        let (ws, mut comp) = ws_with(&d.path().join("ws"));
        std::fs::create_dir_all(obj::evaluator_dir(&ws)).unwrap();
        std::fs::write(obj::evaluator_path(&ws), FAKE_EV).unwrap();
        comp.objective.as_mut().unwrap().evaluator_sha = kernel::sha256_hex(FAKE_EV);
        comp.objective.as_mut().unwrap().data_sha = Some("d0".into());
        store::save_json(&ws.comp_json(), &comp).unwrap();
        std::env::set_var("HK_OBJ_PY", "python3");
        std::env::set_var("HK_OBJ_NO_SCOPE", "1");
        let a1 = bank_local(&ws, d.path(), "a", "50");
        obj::promote(&ws, &a1, "t").unwrap();
        // The fake evaluator's data is "d1": observing it voids the bank.
        assert!(obj::observe_data_sha(&ws, &comp, "d1", "test").unwrap());
        assert!(obj::bank_latest(&ws).unwrap().iter().all(|r| r.status == TaskBankStatus::Void));
        assert_eq!(obj::overall(&ws, &comp).unwrap().0, 1.0, "void champions don't count");
        let kg = Kaggle::with_bin("u", "/bin/false");
        assert!(matches!(obj::probe(&ws, &comp, &kg).await.unwrap(), obj::ProbeOutcome::Nothing(w) if w.contains("blocked")));
        let msg = obj::reverify_bank(&ws, &comp, None).await.unwrap();
        assert!(msg.contains("unblocked"), "{msg}");
        let st = obj::load_state(&ws).unwrap();
        assert!(st.drift.is_none());
        let c = obj::champion(&ws, "a").unwrap().unwrap();
        assert_eq!((c.status, c.data_sha.as_deref(), c.salts_passed), (TaskBankStatus::Verified, Some("d1"), 8));
        assert_eq!(ops::load_comp(&ws).unwrap().objective.unwrap().data_sha.as_deref(), Some("d1"));
        assert!((obj::overall(&ws, &comp).unwrap().0 - 2.0f64.powf(1.0 / 3.0)).abs() < 1e-9);
    }

    /// Reconcile after a restart with two experiments' builds in flight under per-experiment
    /// slugs: e0001's output is verified (desktop, fake evaluator), banked and promoted; e0002's
    /// failed build becomes a failed row and its idea is requeued-or-closed; nothing is collected twice.
    #[tokio::test]
    async fn reconcile_routes_per_experiment_build_slugs() {
        let d = tempfile::tempdir().unwrap();
        let (ws, comp) = ws_with(&d.path().join("ws"));
        std::fs::create_dir_all(obj::evaluator_dir(&ws)).unwrap();
        std::fs::write(obj::evaluator_path(&ws), FAKE_EV).unwrap();
        let mut comp = comp;
        comp.objective.as_mut().unwrap().evaluator_sha = kernel::sha256_hex(FAKE_EV);
        store::save_json(&ws.comp_json(), &comp).unwrap();
        // The candidate: task a at cost 40 (reference 100).
        let z = d.path().join("a.zip");
        py_zip(&z, "a.txt", "40");
        let zbytes = std::fs::read(&z).unwrap();
        let sha = task_sha("a.txt", "40");
        let man = json!({"exp": "e0001", "kind": "build", "candidates": [{"cand": "c0", "task": "a", "sha256": sha, "zip": "a-c0.zip",
            "zip_sha256": store::sha256_hex(&zbytes), "zip_bytes": zbytes.len(), "files": ["a.txt"], "bytes": 2, "proxy_cost": 39.0}]}).to_string();
        let bin = fake_kaggle(d.path(), &z, &man);
        let kg = Kaggle::with_bin("u", bin.to_str().unwrap());
        let a = crate::ideas::add(&ws, IdeaDraft { text: "constructive a circuit".into(), ..Default::default() }, IdeaSource::User).unwrap().unwrap();
        let b = crate::ideas::add(&ws, IdeaDraft { text: "a totally different b search".into(), ..Default::default() }, IdeaSource::User).unwrap().unwrap();
        for (idea, exp, task) in [(&a, "e0001", "a"), (&b, "e0002", "b")] {
            crate::ideas::set_status(&ws, &idea.id, IdeaStatus::Running, Some(exp), None).unwrap();
            std::fs::create_dir_all(ws.exp_dir(exp)).unwrap();
            std::fs::write(ws.exp_dir(exp).join("solution.py"), "def build(o, t=None):\n    pass\n").unwrap();
            let kref = format!("u/hk-gq-{exp}-build");
            step::save_meta_pub(&ws, &ExpMeta { exp: exp.into(), idea: idea.draft.text.clone(), idea_id: Some(idea.id.clone()),
                obj: Some(ObjMeta { task: task.into(), stage: "build".into(), build_kref: Some(kref.clone()), ..Default::default() }), ..Default::default() }).unwrap();
            append_pending(&ws, exp, "build", &kref, Some(&idea.id), PendingStatus::Pending, None, None).unwrap();
        }
        std::env::set_var("HK_OBJ_NO_SCOPE", "1");
        std::env::set_var("HK_OBJ_PY", "python3");
        let r = step::reconcile_with(&ws, &kg).await.unwrap();
        assert_eq!(r.iter().filter(|x| x.committed.is_some()).count(), 2, "{r:?}");
        let rows: Vec<LedgerRow> = store::read_jsonl(&ws.ledger()).unwrap();
        let r1 = rows.iter().find(|r| r.exp == "e0001").unwrap();
        assert_eq!(r1.status, ExpStatus::Scored);
        assert!(r1.champion && r1.banked, "{r1:?}");
        assert_eq!(r1.kernel_ref.as_deref(), Some("u/hk-gq-e0001-build"));
        // Overall: a at ratio 100/40 = 2.5, b and c at 1.
        assert!((r1.holdout.unwrap() - 2.5f64.powf(1.0 / 3.0)).abs() < 1e-9, "{r1:?}");
        let r2 = rows.iter().find(|r| r.exp == "e0002").unwrap();
        assert_eq!(r2.status, ExpStatus::RunFailed);
        assert!(r2.failure.as_deref().unwrap().contains("boom"));
        let c = obj::champion(&ws, "a").unwrap().unwrap();
        assert_eq!((c.sha256.as_str(), c.salts_passed, c.cost_audit_worst), (sha.as_str(), 8, Some(40.0)));
        assert!(Path::new(&c.path).exists() && c.path.contains("artifacts/a/"));
        let lt: Vec<LedgerTaskRow> = store::read_jsonl(&obj::ledger_tasks_path(&ws)).unwrap();
        assert!((lt.iter().find(|x| x.exp == "e0001").unwrap().log_ratios["a"] - 2.5f64.ln()).abs() < 1e-12);
        assert_eq!(crate::ideas::get(&ws, &a.id).unwrap().unwrap().status, IdeaStatus::Done);
        // The card names no salt; the plan with salts was removed after the job.
        let card = std::fs::read_to_string(ws.cards_dir().join("e0001.json")).unwrap();
        for s in obj::all_salts(&ws).unwrap() {
            assert!(!card.contains(&s.salt));
        }
        assert!(!ws.jobs_dir().join("e0001/verify/plan.json").exists());
        // A second reconcile finds nothing; each build output was fetched exactly as needed.
        let r = step::reconcile_with(&ws, &kg).await.unwrap();
        assert!(r.iter().all(|x| x.committed.is_none()), "{r:?}");
        assert_eq!(store::read_jsonl::<LedgerRow>(&ws.ledger()).unwrap().len(), 2);
        let outs = std::fs::read_to_string(d.path().join("fx/outputs")).unwrap();
        assert!(outs.lines().all(|l| l.ends_with("-build")));
        assert_eq!(outs.lines().filter(|l| l.contains("e0002")).count(), 1, "{outs}");
    }
}
