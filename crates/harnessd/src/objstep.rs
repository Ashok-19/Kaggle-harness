//! exact_objective experiments (docs/quantum-integration.md "The cycle for one experiment"):
//! one task + one generator. worker → lint → build kernel (agent code only, per-experiment slug
//! `hk-<slug>-<exp>-build`, docker image pinned) → artifacts downloaded and checked against the
//! manifest's sha256 → verify in a Kaggle CPU verify kernel `hk-<slug>-<exp>-verify` (every
//! task: local is light, docs/adaptive-compute.md Part A) → deterministic per-task acceptance →
//! every verified artifact banked → ledger row (+ `ledger_tasks.jsonl`).
//!
//! The state lives in `jobs/<exp>/meta.json` (`ExpMeta.obj`), so the daemon can run N builds at once
//! (build lanes) and `verify_lanes` verify kernels at a time, and a restarted harness can pick
//! every experiment up where it was (`advance_all`).

use crate::engine;
use crate::kernel;
use crate::kjobs::{self, KStatus, Kaggle};
use crate::lint;
use crate::model::*;
use crate::objective::{self as obj, CandResult, VerifyDoc};
use crate::ops;
use crate::paths::{self, Ws};
use crate::server::{self, ServerCtx};
use crate::step::{self, Committed};
use crate::store;
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

const MAX_DEBUG_ROUNDS: u32 = 10;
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
/// only; champions as fallback costs; comp_dir = the read-only data mirror; `champions` = the
/// read-only champion views, docs/champion-access.md). Returns the `champions` map.
pub async fn install_sample(ws: &Ws, comp: &Comp, task: &str) -> Result<std::collections::BTreeMap<String, Value>> {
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
    let champions = obj::install_champion_views(ws, comp).await?;
    let mut cfgv: Value = serde_json::from_str(&kernel::objective_local_config_json(comp, &ev, &opts, &obj::data_dir(ws).to_string_lossy()))?;
    cfgv["champions"] = json!(champions);
    std::fs::write(sd.join("hk_config.json"), cfgv.to_string())?;
    Ok(champions)
}

/// What an objective worker may read but never change: the data mirror and the champion views.
pub fn objective_readonly(ws: &Ws) -> Vec<std::path::PathBuf> {
    [obj::data_dir(ws), obj::champion_view_dir(ws), ws.shared_dir()].into_iter().filter(|p| p.exists()).collect()
}

/// The CHAMPION block of the brief (from `champion_access`, like the views and the build).
/// Research item 3 (inspirations): the two best verified near-misses of our own on this task,
/// as code outlines (not code), so a worker can combine ideas instead of only climbing the
/// champion. About 300 tokens.
fn inspirations(ws: &Ws, task: &str, exp: &str) -> String {
    let Ok(bank) = obj::bank_latest(ws) else { return String::new() };
    let champ = obj::champion(ws, task).ok().flatten().map(|c| c.sha256);
    let mut own: Vec<TaskBankRec> = bank
        .into_iter()
        .filter(|r| r.task == task && r.status == TaskBankStatus::Verified && r.source.kind == "exp" && Some(&r.sha256) != champ.as_ref() && r.source.exp.as_deref() != Some(exp))
        .collect();
    own.sort_by(|a, b| a.cost_score.partial_cmp(&b.cost_score).unwrap_or(std::cmp::Ordering::Equal));
    let mut seen = std::collections::HashSet::new();
    let picks: Vec<TaskBankRec> = own.into_iter().filter(|r| r.source.exp.as_ref().map(|e| seen.insert(e.clone())).unwrap_or(false)).take(2).collect();
    if picks.is_empty() {
        return String::new();
    }
    let mut s = String::from("\nINSPIRATIONS (our best near-misses on this task; outlines only, read their solution.py if useful):\n");
    for r in picks {
        let e = r.source.exp.clone().unwrap_or_default();
        let map = crate::context::code_map(&ws.exp_dir(&e).join("solution.py"));
        s.push_str(&format!("- {e}: cost {:.6e}\n  {}\n", r.cost_score, crate::kickoff::clip(&map.replace('\n', " | "), 500)));
    }
    s
}

fn champion_block(ws: &Ws, comp: &Comp, task: &str) -> Result<String> {
    let acc = match obj::champion_access(ws, comp, task)? {
        Ok(a) => a,
        Err(why) => return Ok(format!("CHAMPION bytes not available: {why}.")),
    };
    let r = &acc.rec;
    let source = match r.source.kind.as_str() {
        "exp" => format!("`{}/solution.py`", r.source.exp.clone().unwrap_or_default()),
        _ => format!("`kaggle_read {{\"kind\": \"kernel\", \"ref\": \"{}\"}}`", r.source.public_ref.clone().unwrap_or_default()),
    };
    let head = format!("CHAMPION (`{task}`): {}, cost {:.6e}, sha {}.", r.source.label(), r.cost_score, obj::short(&r.sha256));
    let tail = format!("Improving it is the default starting point; copying it unchanged is detected by sha and recorded as no change.\nSource: {source}. Facts: `hk.champion_info(\"{task}\")`.");
    Ok(match (&acc.local_zip, &acc.attach) {
        (Some(_), Some(_)) => format!("{head} Its files are read-only at `hk.champion_path(\"{task}\")` locally and in the build kernel.\n{tail}"),
        (None, Some(_)) => format!("{head} Its files are read-only at `hk.champion_path(\"{task}\")` in the build kernel: locally unavailable ({}); available inside `build()`.\n{tail}", acc.why_local.clone().unwrap_or_default()),
        (Some(_), None) => format!("{head} Its files are read-only at `hk.champion_path(\"{task}\")` locally only; not inside `build()` ({}): copy what you need into your solution's output yourself.\n{tail}", acc.why_kernel.clone().unwrap_or_default()),
        (None, None) => format!("{head} CHAMPION bytes not available: locally {}; in the build kernel {}.", acc.why_local.clone().unwrap_or_default(), acc.why_kernel.clone().unwrap_or_default()),
    })
}

pub fn objective_brief(ws: &Ws, comp: &Comp, exp: &str, idea: &str, task: &str, parent: Option<&str>) -> Result<String> {
    let o = obj::cfg(comp)?;
    let parent_s = match parent {
        Some(p) => format!("PARENT: build on `{p}/solution.py` (copy it into `{exp}/` first)."),
        None => "PARENT: none (start from the champion above if available, else from the reference circuits).".into(),
    };
    let champion = format!("{}{}", champion_block(ws, comp, task)?, inspirations(ws, task, exp));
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
         Use the budget: where the task allows search, the build should start from the champion and keep improving it until\n\
         time runs out: `seed = hk.seed_artifact(\"{task}\")` (its files, or None) and `hk.anytime(step, state, cost=my_cost)`\n\
         (step(state) -> (state, files or None); keeps the lowest-cost candidate, checkpoints it to out_dir/c0 and returns\n\
         it before `hk.time_left()` ends; locally it stops after 30 s). A pure construction sets `SEARCH = False`.\n\
         The result card shows the share of the budget your build used.\n\
         Optimisers, fits and searches go inside `build()`: it runs in a Kaggle CPU kernel (4 cores, about 30 GB). Locally,\n\
         only read the data, try small pieces, and smoke-check; a long local run is killed and wastes the round.\n\
         To wait for a local background run, poll in one call: `timeout 600 bash -c 'until grep -q DONE /tmp/run.log; do sleep 5; done'`\n\
         (a bare `sleep N; tail` is blocked, and Monitor is not available); anything longer belongs in `kaggle_analyze`.\n\
         Check it locally: `$HK_PY _sample/run_local.py {exp}/solution.py --task {task} --mode smoke --workers 1`\n\
         ($HK_PY is CPython 3.13 with numpy/scipy; kickmix needs 3.13). The local data has no reference dqi.kmb.\n\
         Step 1 first: measure the number your idea depends on (locally if light; with `kaggle_analyze` on Kaggle when it needs\n\
         the champion's bytes or heavy compute). Then call `experiment_submit` with `evidence` (that number and how) and outcome\n\
         candidate (solution.py changes the circuits), refuted (measured: it cannot work; give `claim`) or blocked (what you lack).\n\
         A copy of the champion is not a candidate. After a refutation the harness asks you to pivot: keep going until it stops you.\n\
         Code worth reusing (a parser, a census, a simulator): pass it in `share` so later workers start from it.\n\
         {lib}\n\
         The harness runs your build in a Kaggle kernel (no evaluator there), verifies the artifacts itself (smoke, then\n\
         full shots, then hidden audit salts for improvers) and promotes per task. A failure resumes you with the error.\n\n\
         {limits}\n\n{champion}\n\n{parent_s}\n\n\
         REMINDER: {goal_line} Your task now: implement and submit `{exp}` for task `{task}`.",
        c = comp.competition,
        tasks = o.tasks.join(", "),
        m = comp.metric,
        oos = if comp.out_of_scope.is_empty() { "none listed".to_string() } else { comp.out_of_scope.join("; ") },
        plan = crate::context::plan_text(ws)?,
        goal = obj::goal_block(ws, comp)?,
        lib = crate::toolib::index_text(&crate::toolib::load(ws), crate::toolib::BRIEF_ENTRIES),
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
    let champions = install_sample(ws, comp, &task).await?;
    // The champion this worker is shown (kept from GC while it runs; re-set at the build push).
    if let (Some(ob), Some(c)) = (meta.obj.as_mut(), champions.get(&task)) {
        let info = &c["info"];
        if let Some(sha) = info["sha256"].as_str() {
            let mut base = ob.champion_base.clone().filter(|b| b["sha256"].as_str() == Some(sha)).unwrap_or_else(|| json!({"task": task, "sha256": sha}));
            let public = info["kind"].as_str() == Some("public");
            base["label"] = info["source"].clone();
            base["public"] = json!(public);
            base["derived"] = json!(!public && info["derived_from"].as_array().map(|a| !a.is_empty()).unwrap_or(false));
            base["local_view"] = json!(!c["dir"].is_null() || base["local_view"].as_bool().unwrap_or(false));
            ob.champion_base = Some(base);
            step::save_meta_pub(ws, meta)?;
        }
    }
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
    let mut history: Vec<String> = vec![];
    loop {
        // Resume only while the session is small and its cache warm; otherwise (and always
        // after the context ceiling) start fresh from a harness-written checkpoint. Without
        // this, a stop near the ceiling resumed straight into it and burned every debug round.
        if let Some(reason) = meta.obj.as_ref().and_then(|o| restart_reason(o, chrono::Utc::now())) {
            let tokens = meta.obj.as_ref().and_then(|o| o.session_tokens).unwrap_or(0);
            prompt = fresh_from_checkpoint(ws, &exp, meta.debug_rounds, &reason, &history, ctx, tokens, &prompt)?;
            if let Some(o) = meta.obj.as_mut() {
                o.session = None;
                o.session_tokens = None;
                o.session_ended = None;
            }
        }
        let round = meta.debug_rounds;
        let mut spec = step::worker_spec(ws, comp, &exp, prompt.clone(), socket, round)?;
        spec.resume = meta.obj.as_ref().and_then(|o| o.session.clone());
        // Step-1 measurements on Kaggle (docs/persistence.md): `kaggle_analyze` is in the
        // experimenter's tool list on every exact-objective competition (step::worker_spec).
        spec.timeout = step::WORKER_TIMEOUT;
        // The data mirror and the champion views are visible read-only (local checks);
        // nothing else of the workspace is.
        spec.readonly.extend(objective_readonly(ws));
        println!("  {exp}: experimenter round {round} ({} / {})", spec.model, spec.effort);
        let wo = {
            let _slot = crate::daemon::acquire_slot(&ws.slug, "experimenter").await?;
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
        // Evicted by the adaptive controller (the user needed the memory): like the usage
        // limit, not a failure and no debug round; the session resumes on the next run.
        if let Some(p) = &wo.preempted {
            ops::event(ws, "worker_preempted", json!({"exp": exp, "reason": p}))?;
            if !wo.session_id.is_empty() {
                if let Some(o) = meta.obj.as_mut() {
                    o.session = Some(wo.session_id.clone());
                }
            }
            step::save_meta_pub(ws, meta)?;
            anyhow::bail!("{exp}: paused: {p}; the idea is requeued");
        }
        if let Some(v) = &wo.init_violation {
            ops::event(ws, "init_violation", json!({"exp": exp, "violation": v}))?;
            return Ok(WorkerEnd::Failed(step::base_row_pub(meta, ExpStatus::WorkerFailed, Some(format!("fail-closed init check: {v}")))));
        }
        // Stopped by the user (exp.stop): the experiment is closed elsewhere, no debug round.
        if crate::expstop::stopped(ws, &exp).is_some() {
            return Ok(WorkerEnd::Failed(step::base_row_pub(meta, ExpStatus::WorkerFailed, Some(crate::expstop::NOTE.into()))));
        }
        // Stopped by the user (worker.stop): no debug round.
        if let Some(req) = crate::stages::stop_requested(ws, &exp) {
            ops::event(ws, "worker_stopped", json!({"exp": exp, "requeue": req.requeue, "via": req.via}))?;
            return Ok(WorkerEnd::Failed(step::base_row_pub(meta, ExpStatus::WorkerFailed, Some(crate::stages::stopped_failure(&req)))));
        }
        if !wo.session_id.is_empty() {
            if let Some(o) = meta.obj.as_mut() {
                o.session = Some(wo.session_id.clone());
                o.session_tokens = Some(wo.last_context_tokens);
                o.session_ended = Some(wo.ended_at.unwrap_or_else(chrono::Utc::now));
            }
        }
        // The context ceiling: never resume into it; restart fresh from a checkpoint.
        if wo.subtype == "context_ceiling" && ctx.submitted.lock().unwrap().is_none() {
            ops::event(ws, "worker_restart", json!({"exp": exp, "reason": "context ceiling", "context_tokens": wo.last_context_tokens}))?;
            if round < MAX_DEBUG_ROUNDS {
                meta.debug_rounds += 1;
                history.push("context ceiling".into());
                prompt = fresh_from_checkpoint(ws, &exp, meta.debug_rounds, "context ceiling", &history, ctx, wo.last_context_tokens, "")?;
                if let Some(o) = meta.obj.as_mut() {
                    o.session = None;
                    o.session_tokens = None;
                    o.session_ended = None;
                }
                step::save_meta_pub(ws, meta)?;
                continue;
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
        // A measured refutation or a block: no build. The refutation becomes a dead end the
        // strategist must respect; then the worker is pushed to pivot in the same (warm) session
        // instead of stopping (docs/persistence.md), a bounded number of times.
        let oc = ctx.outcome.lock().unwrap().take();
        let kind = oc.as_ref().and_then(|v| v["outcome"].as_str().map(String::from)).unwrap_or_else(|| "candidate".into());
        if kind != "candidate" {
            let oc = oc.unwrap_or_default();
            let evidence = oc["evidence"].as_str().unwrap_or("").to_string();
            let claim = oc["claim"].as_str().unwrap_or("").to_string();
            let what = if kind == "refuted" {
                // Scoped to the task, with a short reason so a re-proposal of the same claim
                // matches it (the measured evidence goes into the evidence list).
                let task = meta.obj.as_ref().map(|o| o.task.clone()).unwrap_or_default();
                let t = crate::ideas::add_tombstone(ws, &format!("{task}: {claim}"), &format!("measured in {exp}"), vec![exp.clone(), store::tail(&evidence, 600)], "worker")?;
                ops::event(ws, "worker_refuted", json!({"exp": exp, "tombstone": t.id, "claim": claim}))?;
                format!("Recorded as a dead end ({}): {}.", t.id, store::tail(&claim, 200))
            } else {
                ops::event(ws, "worker_blocked", json!({"exp": exp, "evidence": store::tail(&evidence, 600)}))?;
                format!("Noted as blocked: {}. If what you lack is the champion's bytes or heavy compute, run it on Kaggle with `kaggle_analyze` (the champion is attached there): that is not a block.", store::tail(&evidence, 300))
            };
            let pivots = meta.obj.as_ref().map(|o| o.pivots).unwrap_or(0);
            if pivots < MAX_PIVOTS && can_resume && crate::usage::claude_wait().is_some() {
                // The usage governor says wait: not the idea's fault; it is requeued, not closed.
                step::save_meta_pub(ws, meta)?;
                anyhow::bail!("{exp}: stopped by the Claude usage limit before a pivot; the idea is requeued");
            }
            if pivots < MAX_PIVOTS && can_resume {
                if let Some(o) = meta.obj.as_mut() {
                    o.pivots += 1;
                }
                step::save_meta_pub(ws, meta)?;
                prompt = pivot_message(&what, pivots + 1);
                continue;
            }
            let head = |t: &str, n: usize| t.chars().take(n).collect::<String>();
            meta.notes = format!("{notes}\n{kind}: {}", head(if claim.is_empty() { &evidence } else { &claim }, 600));
            step::save_meta_pub(ws, meta)?;
            return Ok(WorkerEnd::Failed(step::base_row_pub(meta, ExpStatus::WorkerFailed, Some(format!("{kind}: {}", head(&format!("{claim} | {evidence}"), 500))))));
        }
        if let Some(ev) = oc.as_ref().and_then(|v| v["evidence"].as_str()) {
            meta.notes = format!("{notes}\nStep 1: {}", store::tail(ev, 800));
        } else {
            meta.notes = notes;
        }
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

/// Errors that end a worker round through no fault of the idea (requeue it, no ledger row).
pub fn is_requeue_error(e: &anyhow::Error) -> bool {
    let t = format!("{e:#}");
    t.contains("supervisor is stopping") || t.contains("usage limit") || t.contains(": paused: ")
}

/// Worker rounds resumed after restarts, per experiment; past this the experiment fails as before.
pub const MAX_RESTART_RESUMES: u32 = 5;

/// The nudge a resumed session gets after a restart cut it off.
const RESTART_NUDGE: &str = "The harness restarted while you were working; your files are as you left them. Continue the task from where you stopped and finish with experiment_submit.";

/// The session id and last activity of a worker round, from its transcript (the engine writes
/// it as the stream arrives, so it survives a kill). None when the round never started.
pub(crate) fn transcript_session(path: &Path) -> Option<(String, chrono::DateTime<chrono::Utc>)> {
    use std::io::BufRead;
    let f = std::fs::File::open(path).ok()?;
    let sid = std::io::BufReader::new(f).lines().take(50).map_while(|l| l.ok()).find_map(|l| serde_json::from_str::<Value>(&l).ok().and_then(|v| v.get("session_id").and_then(|s| s.as_str()).map(String::from)))?;
    let t: chrono::DateTime<chrono::Utc> = std::fs::metadata(path).and_then(|m| m.modified()).ok()?.into();
    Some((sid, t))
}

/// How to continue a worker round a restart cut off: the prompt for the next round (the
/// session, when warm and small, is set in `meta`), or None when the resumes are used up.
fn restart_resume(ws: &Ws, exp: &str, meta: &mut ExpMeta) -> Result<Option<String>> {
    let round = meta.debug_rounds;
    let tr = ws.runs_dir().join(exp).join(format!("r{round}")).join("transcript.jsonl");
    let Some(o) = meta.obj.as_mut() else { return Ok(None) };
    if o.restarts >= MAX_RESTART_RESUMES {
        return Ok(None);
    }
    let Some(original) = o.worker_prompt.clone().filter(|p| !p.is_empty()) else { return Ok(None) };
    o.restarts += 1;
    match transcript_session(&tr) {
        Some((sid, last)) => {
            let age = (chrono::Utc::now() - last).to_std().unwrap_or_default();
            if crate::checkpoint::should_resume(age, o.session_tokens.unwrap_or(0)) {
                o.session = Some(sid);
                o.session_ended = Some(last);
                return Ok(Some(RESTART_NUDGE.into()));
            }
            o.session = None;
            Ok(Some(format!("(A harness restart cut your last session off; the files you wrote are still in your folder.)\n\n{original}")))
        }
        None => {
            o.session = None;
            Ok(Some(original))
        }
    }
}

/// Pivots after a refutation or a block, per experiment (each resumes the warm session).
pub const MAX_PIVOTS: u32 = 10;

/// The push after a refutation or a block: keep going on the nearest untried variant. Pure.
pub fn pivot_message(what: &str, k: u32) -> String {
    format!(
        "{what} Your session continues (pivot {k} of {MAX_PIVOTS}): pivot now to the nearest variant of this idea that your evidence does not kill, or to the next cheapest lever on this task. Measure its Step-1 number first (`kaggle_analyze` runs anything that needs the champion's bytes or more than a light local check), then call experiment_submit again with outcome candidate, refuted or blocked."
    )
}

/// Why a stored session must not be resumed (None = resume it, or there is none). Pure.
/// Rows saved before sizes were recorded resume as before.
fn restart_reason(o: &ObjMeta, now: chrono::DateTime<chrono::Utc>) -> Option<String> {
    o.session.as_ref()?;
    let tokens = o.session_tokens?;
    let age = o.session_ended.map(|t| (now - t).to_std().unwrap_or_default()).unwrap_or_default();
    (!crate::checkpoint::should_resume(age, tokens)).then(|| format!("restart instead of resume (last call {} min ago, context {tokens} tokens)", age.as_secs() / 60))
}

/// Write a harness-side checkpoint of the last run and return the fresh-session prompt: the
/// checkpoint brief, then `next` (the instruction that was going to be sent), if any.
#[allow(clippy::too_many_arguments)]
fn fresh_from_checkpoint(ws: &Ws, exp: &str, round: u32, reason: &str, history: &[String], ctx: &ServerCtx, tokens: u64, next: &str) -> Result<String> {
    let last = ws.runs_dir().join(exp);
    let transcript = std::fs::read_dir(&last)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path().join("transcript.jsonl"))
        .filter(|p| p.exists())
        .max_by_key(|p| p.metadata().and_then(|m| m.modified()).ok());
    let info = crate::checkpoint::OutcomeInfo {
        reason: reason.to_string(),
        transcript,
        history: history.to_vec(),
        kernel_errors: vec![],
        budgets_left: server::budgets_left(ctx),
        context_tokens: tokens,
    };
    let cp = crate::checkpoint::write(ws, exp, round, &info)?;
    let brief = crate::checkpoint::brief(&crate::checkpoint::load(&cp)?);
    Ok(if next.trim().is_empty() { brief } else { format!("{brief}\n\n{next}") })
}

// ---------------------------------------------------------------- kernels

fn append_pending(ws: &Ws, exp: &str, mode: &str, kref: &str, idea_id: Option<&str>, status: PendingStatus, ok: Option<bool>, note: Option<String>) -> Result<()> {
    store::append_jsonl(&step::pending_path(ws), &PendingRec { ts: now(), exp: exp.into(), mode: mode.into(), kernel_ref: kref.into(), idea_id: idea_id.map(String::from), status, ok, score: None, note, accel: None, timeout_s: None })
}

/// Push the build kernel for the experiment's current solution.
/// Push the build kernel. `wait`: take a Kaggle session even if that means waiting (CLI paths);
/// otherwise (the daemon tick) only a free one: with none, the experiment waits in stage
/// `push_build` and the next tick tries again — the tick never blocks on a slot.
async fn push_build(ws: &Ws, comp: &Comp, kg: &Kaggle, meta: &mut ExpMeta, wait: bool) -> Result<Option<String>> {
    let o = obj::cfg(comp)?;
    let exp = meta.exp.clone();
    let task = meta.obj.as_ref().context("no objective meta")?.task.clone();
    let solution = paths::read_worker_file(ws, &exp, &ws.exp_dir(&exp).join("solution.py"), 4_000_000)?;
    // Shared library modules it imports travel inside the script (sha-checked).
    let solution = crate::toolib::bundle(ws, &solution)?;
    // Agent code: the only source is the task champion's (the workspace's private champion
    // carrier dataset, our own build kernel, or its original public notebook), resolved by
    // `champion_access` and checked by `check_build_sources`; the cell finds the bytes by sha
    // (docs/champion-access.md).
    let access = obj::champion_access(ws, comp, &task)?;
    let mut attach = access.as_ref().ok().and_then(|a| a.attach.clone());
    let mut refused = None;
    let spec = loop {
        let code = kernel::assemble_build(comp, &exp, &task, &solution, attach.as_ref())?;
        let sources: Vec<String> = attach.iter().filter(|a| !a.dataset).map(|a| a.kref()).collect();
        let datasets: Vec<String> = attach.iter().filter(|a| a.dataset).map(|a| a.kref()).collect();
        let public: Vec<String> = attach.iter().filter(|a| a.public).map(|a| a.kref()).collect();
        match obj::build_spec(ws, comp, kg, &build_what(&exp), code, sources, datasets, &public) {
            Ok(s) => break s,
            Err(e) if attach.is_some() => {
                // Never attach what the check refuses; build without the champion instead.
                ops::event(ws, "champion_attach_refused", json!({"exp": exp, "task": task, "kernel_ref": attach.as_ref().map(|a| a.kref()), "why": format!("{e:#}")}))?;
                refused = Some(format!("{e:#}"));
                attach = None;
            }
            Err(e) => return Err(e),
        }
    };
    let base = match &access {
        Ok(a) => {
            let prev = meta.obj.as_ref().and_then(|o| o.champion_base.clone()).filter(|b| b["sha256"].as_str() == Some(a.rec.sha256.as_str()));
            let mut b = prev.unwrap_or_else(|| json!({}));
            b["task"] = json!(task);
            b["sha256"] = json!(a.rec.sha256);
            b["label"] = json!(a.rec.source.label());
            b["public"] = json!(a.rec.source.kind == "public");
            b["derived"] = json!(!obj::derived_chain(&a.rec).is_empty() && a.rec.source.kind != "public");
            b["kernel_ref"] = json!(attach.as_ref().map(|x| x.kref()));
            b["ok"] = Value::Null;
            b["why"] = json!(if attach.is_some() { None } else { refused.clone().or_else(|| a.why_kernel.clone()) });
            Some(b)
        }
        Err(_) => None,
    };
    let dir = ws.jobs_dir().join(&exp).join("build");
    paths::ensure_dir(&dir)?;
    println!("  {exp}: build kernel {} pushing ...", spec.slug);
    let timeout = Duration::from_secs(o.build_budget_s + 1800);
    let adopted = adopt_interrupted(&dir, kg, comp, spec.accel.session_kind(), timeout + Duration::from_secs(3600)).await;
    let marker = mark_pushing(&dir, kg, &spec, &[])?;
    let kref = if let Some((k, _)) = adopted {
        k
    } else if wait {
        kg.push_timed(&spec, &dir.join("push"), timeout).await?
    } else {
        match kg.try_push_timed(&spec, &dir.join("push"), timeout).await? {
            Some(k) => k,
            None => {
                let _ = std::fs::remove_file(&marker);
                let ob = meta.obj.as_mut().unwrap();
                if ob.stage != "push_build" {
                    ob.stage = "push_build".into();
                    step::save_meta_pub(ws, meta)?;
                    println!("  {exp}: no free Kaggle session; the build waits for one");
                }
                return Ok(None);
            }
        }
    };
    append_pending(ws, &exp, "build", &kref, meta.idea_id.as_deref(), PendingStatus::Pending, None, None)?;
    let _ = std::fs::remove_file(&marker);
    let ob = meta.obj.as_mut().unwrap();
    ob.stage = "build".into();
    ob.build_kref = Some(kref.clone());
    ob.candidates.clear();
    ob.known.clear();
    ob.verify.clear();
    ob.audits.clear();
    ob.champion_base = base;
    ob.solution_sha = Some(store::sha256_hex(solution.as_bytes()));
    step::save_meta_pub(ws, meta)?;
    let _ = std::fs::remove_file(ws.jobs_dir().join(&exp).join("verify_desktop.json"));
    let _ = std::fs::remove_file(ws.jobs_dir().join(&exp).join("verify_kaggle.json"));
    let _ = std::fs::remove_file(ws.jobs_dir().join(&exp).join("verify_phase1.json"));
    Ok(Some(kref))
}

/// How a collected build ended.
enum BuildEnd {
    /// New candidates to verify.
    Verify,
    /// The build failed (message for a debug round).
    Failed(String),
    /// Every candidate's bytes were already banked (message for a debug round).
    NoChange(String),
}

/// Collect a finished build kernel: HK_RESULT + manifest, the champion it resolved, and the
/// partition of its candidates into known (banked) and new ones.
async fn collect_build(ws: &Ws, comp: &Comp, kg: &Kaggle, meta: &mut ExpMeta, kref: &str) -> Result<BuildEnd> {
    let o = obj::cfg(comp)?;
    let exp = meta.exp.clone();
    let out = ws.jobs_dir().join(&exp).join("build").join("out");
    let _ = std::fs::remove_dir_all(&out);
    let jo = match kg.collect(kref, &out, Duration::from_secs(o.build_budget_s + 3600), &["hk_artifacts/manifest.json"]).await {
        Ok(j) => j,
        Err(e) if kjobs::is_transient_err(&e) => return Err(e),
        Err(e) => {
            append_pending(ws, &exp, "build", kref, meta.idea_id.as_deref(), PendingStatus::Failed, Some(false), Some(store::tail(&format!("{e:#}"), 300)))?;
            return Ok(BuildEnd::Failed(format!("build kernel could not be collected: {e:#}")));
        }
    };
    store::append_jsonl(&ws.jobs(), &JobRecord { ts: now(), exp: Some(exp.clone()), kind: "build".into(), kernel_ref: kref.into(), status: format!("{:?}", jo.status), elapsed_s: Some(jo.elapsed_s), accel: "Cpu".into() })?;
    std::fs::write(ws.jobs_dir().join(&exp).join("build").join("log.txt"), store::tail(&jo.log_text, 200_000))?;
    let res = kernel::parse_result(&jo.log_text);
    record_champion_used(ws, meta, res.as_ref().and_then(|r| r.champion_used.clone()))?;
    let fail = match (&jo.status, &res) {
        (KStatus::Complete, Some(r)) if r.ok => None,
        (_, Some(r)) if !r.ok => Some(r.error.clone().unwrap_or_else(|| "build cell reported failure".into())),
        (KStatus::Complete, None) => Some("build kernel completed but printed no HK_RESULT line".into()),
        (s, _) => Some(format!("build kernel ended with status {s:?}\n{}", store::tail(&jo.log_tail, 2000))),
    };
    if let Some(f) = fail {
        append_pending(ws, &exp, "build", kref, meta.idea_id.as_deref(), PendingStatus::Done, Some(false), Some(store::tail(&f, 300)))?;
        return Ok(BuildEnd::Failed(format!("{f}\n\nLog tail:\n{}", store::tail(&jo.log_tail, 3000))));
    }
    let man: Value = store::load_json(&out.join("hk_artifacts").join("manifest.json")).context("build output has no hk_artifacts/manifest.json")?;
    if man["exp"].as_str() != Some(exp.as_str()) || man["kind"].as_str() != Some("build") {
        bail!("build manifest belongs to {:?}/{:?}, not {exp}", man["exp"], man["kind"]);
    }
    let cands: Vec<BuildCand> = serde_json::from_value(man["candidates"].clone())?;
    let task = meta.obj.as_ref().unwrap().task.clone();
    let cands: Vec<BuildCand> = cands.into_iter().filter(|c| c.task == task).collect();
    if cands.is_empty() {
        return Ok(BuildEnd::Failed(format!("the build wrote no {task} candidates")));
    }
    append_pending(ws, &exp, "build", kref, meta.idea_id.as_deref(), PendingStatus::Done, Some(true), None)?;
    // Bytes already banked (or the champion's) need no verify kernel: same bytes, same costs.
    let known_rows: std::collections::BTreeMap<String, String> = obj::bank_latest(ws)?
        .into_iter()
        .filter(|r| r.task == task && r.status == TaskBankStatus::Verified)
        .map(|r| (r.sha256.clone(), r.source.label()))
        .chain(obj::champions(ws)?.get(&task).map(|c| (c.sha256.clone(), c.label.clone())))
        .collect();
    let (known, new): (Vec<BuildCand>, Vec<BuildCand>) = cands.into_iter().partition(|c| known_rows.contains_key(&c.sha256));
    let ob = meta.obj.as_mut().unwrap();
    if let Some(r) = &res {
        ob.build_share = r.build_share;
        ob.search = r.search;
        ob.anytime = r.anytime.clone();
    }
    ob.build_seconds = res.and_then(|r| r.runtime_s);
    ob.known = known.clone();
    if new.is_empty() {
        ob.candidates.clear();
        step::save_meta_pub(ws, meta)?;
        let what = known.iter().map(|c| format!("{} ({})", obj::short(&c.sha256), known_rows[&c.sha256])).collect::<Vec<_>>().join(", ");
        return Ok(BuildEnd::NoChange(format!("your build reproduced banked artifact {what}: nothing to verify. Copying the champion unchanged can never promote; change the circuit (and check it locally) before submitting again.")));
    }
    if !known.is_empty() {
        ops::event(ws, "build_known_candidates", json!({"exp": exp, "known": known.iter().map(|c| format!("{}:{}", c.cand, obj::short(&c.sha256))).collect::<Vec<_>>()}))?;
    }
    ob.candidates = new;
    ob.stage = "verify".into();
    step::save_meta_pub(ws, meta)?;
    Ok(BuildEnd::Verify)
}

/// The build cell's `champion_used` into `champion_base` (ok / why); a failed resolution of an
/// attached champion is logged so `champion_access` stops attaching it until the row is re-homed.
fn record_champion_used(ws: &Ws, meta: &mut ExpMeta, used: Option<Value>) -> Result<()> {
    let exp = meta.exp.clone();
    let Some(ob) = meta.obj.as_mut() else { return Ok(()) };
    let Some(base) = ob.champion_base.as_mut() else { return Ok(()) };
    if base["kernel_ref"].is_null() {
        return Ok(());
    }
    let Some(u) = used else {
        base["ok"] = json!(false);
        base["why"] = json!("the build printed no champion_used");
        return Ok(());
    };
    let ok = u["ok"].as_bool().unwrap_or(false) && u["sha256"] == base["sha256"];
    base["ok"] = json!(ok);
    base["why"] = u["why"].clone();
    if !ok {
        let row = json!({"ts": now(), "task": base["task"], "sha256": base["sha256"], "exp": exp, "kernel_ref": base["kernel_ref"], "why": u["why"]});
        store::append_jsonl(&obj::champion_access_log(ws), &row)?;
        ops::event(ws, "champion_attach_failed", row.clone())?;
        // A public notebook that no longer serves the bytes: its output changed, or it was not
        // mounted twice (deleted or made private). Marked dead, never attached again; the
        // champion carrier re-homes the champion.
        let (task, sha, kref, why) = (row["task"].as_str().unwrap_or(""), row["sha256"].as_str().unwrap_or(""), row["kernel_ref"].as_str().unwrap_or(""), row["why"].as_str().unwrap_or(""));
        if let Some(rec) = obj::bank_find(ws, task, sha)? {
            if rec.source.kind == "public" && rec.source.public_ref.as_deref() == Some(kref) {
                let misses = store::read_jsonl::<Value>(&obj::champion_access_log(ws))?
                    .iter()
                    .filter(|r| r["task"].as_str() == Some(task) && r["sha256"].as_str() == Some(sha) && r["kernel_ref"].as_str() == Some(kref) && r["why"].as_str().unwrap_or("").contains("not attached"))
                    .count();
                if why.contains("public output changed") || misses >= 2 {
                    obj::mark_path_dead(ws, task, sha, &format!("{kref}: {why}"))?;
                }
            }
        }
    }
    Ok(())
}

/// Close the idea of a committed experiment: a user stop requeues or drops it (settle_stopped);
/// a worker cut off by a harness shutdown or upgrade drain is requeued; anything else is Done.
/// (Before 0.1.5 a worker that failed in a debug round left its idea Running, and the next
/// reconcile requeued it as if a restart had cut it off: the same failing idea ran again.)
pub fn close_idea(ws: &Ws, idea_id: Option<&str>, row: &LedgerRow) -> Result<()> {
    close_idea_with(ws, idea_id, row, crate::daemon::stopping())
}

fn close_idea_with(ws: &Ws, idea_id: Option<&str>, row: &LedgerRow, stopping: bool) -> Result<()> {
    let Some(id) = idea_id else { return Ok(()) };
    if crate::stages::settle_stopped(ws, Some(id), &row.exp)? {
        return Ok(());
    }
    if row.status == ExpStatus::WorkerFailed && stopping {
        crate::ideas::set_status(ws, id, IdeaStatus::Queued, None, Some(&format!("requeued: {} was cut off by a harness shutdown", row.exp)))?;
    } else {
        crate::ideas::set_status(ws, id, IdeaStatus::Done, Some(&row.exp), Some(&step::outcome_text(row)))?;
    }
    Ok(())
}

/// The pending-row key of an audit shard (one row per shard: rows are keyed by exp + mode).
pub fn shard_key(exp: &str, task: &str, i: usize) -> String {
    format!("_audit/{exp}/{task}/{i}")
}

/// One step of a sharded audit (docs/speed-2.md). Returns the finished verify doc once every
/// task's audit is settled, else None (shards still to push or running).
async fn drive_audits(ws: &Ws, comp: &Comp, kg: &Kaggle, meta: &mut ExpMeta, p1path: &Path, block: bool) -> Result<Option<VerifyDoc>> {
    let o = obj::cfg(comp)?;
    let exp = meta.exp.clone();
    let p1: VerifyDoc = store::load_json(p1path)?;
    let n_shards = o.audit_shards.max(1) as usize;
    let n_salts = o.audit_salts.max(8);
    let tasks: std::collections::BTreeSet<String> = p1.results.iter().filter(|r| r.pending_audit).map(|r| r.task.clone()).collect();
    // Start (or move on) each task's run: the cheapest pending full cost not yet tried, if it
    // still beats the current champion (another experiment may have promoted meanwhile).
    let mut changed = false;
    for task in &tasks {
        let run = meta.obj.as_ref().unwrap().audits.get(task).cloned();
        let need_new = match &run {
            None => true,
            Some(r) => !r.done && r.merged.is_some() && !r.passed,
        };
        if !need_new {
            continue;
        }
        let mut tried = run.as_ref().map(|r| r.tried.clone()).unwrap_or_default();
        if let Some(prev) = &run {
            tried.push(prev.cand.clone());
            // Keep the failed candidate's merged result for the final doc.
            if let Some(m) = &prev.merged {
                meta.obj.as_mut().unwrap().audits.insert(format!("{task}#{}", prev.cand), AuditRun { cand: prev.cand.clone(), merged: Some(m.clone()), done: true, ..Default::default() });
            }
        }
        let champ = obj::champion(ws, task)?.filter(|c| c.status == TaskBankStatus::Verified);
        let beats = |c: f64| champ.as_ref().map(|ch| c < ch.cost_score * (1.0 - o.min_rel_gain)).unwrap_or(true);
        let mut pend: Vec<&CandResult> = p1.results.iter().filter(|r| r.pending_audit && &r.task == task && r.same_as.is_none() && !tried.contains(&r.id)).collect();
        pend.sort_by(|a, b| a.cost_score.partial_cmp(&b.cost_score).unwrap_or(std::cmp::Ordering::Equal));
        let newrun = match pend.into_iter().find(|r| r.cost_score.map(beats).unwrap_or(false)) {
            Some(r) => AuditRun {
                cand: r.id.clone(),
                sha256: r.sha256.clone().unwrap_or_default(),
                cost_score: r.cost_score.unwrap_or(f64::NAN),
                shards: split_salts(n_salts, n_shards).into_iter().map(|n| AuditShard { n, ..Default::default() }).collect(),
                tried,
                ..Default::default()
            },
            None => AuditRun { done: true, tried, ..Default::default() },
        };
        meta.obj.as_mut().unwrap().audits.insert(task.clone(), newrun);
        changed = true;
    }
    if changed {
        step::save_meta_pub(ws, meta)?;
    }
    // Push, poll and collect the shards of every live run.
    let builds_waiting = in_flight(ws)?.iter().any(|m| m.obj.as_ref().map(|o| o.stage == "push_build").unwrap_or(false));
    let open = step::pending_latest(ws)?;
    for task in &tasks {
        let Some(run) = meta.obj.as_ref().unwrap().audits.get(task).cloned() else { continue };
        if run.done || run.merged.is_some() {
            continue;
        }
        for i in 0..run.shards.len() {
            let sh = meta.obj.as_ref().unwrap().audits[task].shards[i].clone();
            if sh.result.is_some() || sh.failed.is_some() {
                continue;
            }
            let key = shard_key(&exp, task, i);
            // A shard pushed just before a crash is adopted from its open row, never pushed twice.
            let adopted = open.iter().find(|p| p.exp == key && p.mode == "audit" && p.status == PendingStatus::Pending).map(|p| p.kernel_ref.clone());
            let kref = match sh.kernel_ref.clone().or(adopted) {
                Some(k) => k,
                None => {
                    // Builds first; then only within the verify lanes.
                    if !block && (builds_waiting || verify_busy_count(ws, "")? >= o.verify_lanes.max(1) as usize) {
                        continue;
                    }
                    let dir = ws.jobs_dir().join(&exp).join(format!("kaudit-{task}-{i}"));
                    // An interrupted push of this shard first: it keeps its own salts.
                    let (k, ids) = match adopt_interrupted(&dir, kg, comp, crate::sessions::Kind::Cpu, VERIFY_TIMEOUT + Duration::from_secs(3600)).await {
                        Some(x) => x,
                        None => {
                            if !block && !cpu_session_free(kg) {
                                continue;
                            }
                            let ev = obj::evaluator_src(ws, comp)?;
                            let (mut cfgv, ids) = obj::kaggle_shard_cfg(ws, comp, &exp, &run.cand, task, sh.n)?;
                            let build_ref = meta.obj.as_ref().unwrap().build_kref.clone().context("no build kernel")?;
                            obj::guard_verify_cfg(&mut cfgv, comp, std::slice::from_ref(&build_ref));
                            let code = kernel::assemble_verify(&ev, &cfgv)?;
                            let spec = obj::harness_spec(ws, comp, kg, &format!("{exp}-audit-{task}-{i}"), code, vec![build_ref], vec![], &[])?;
                            // The pushed script holds this shard's salts only; no copy stays on disk.
                            let marker = mark_pushing(&dir, kg, &spec, &ids)?;
                            let k = if block {
                                kg.push_salted(&spec, &dir.join("push"), VERIFY_TIMEOUT).await?
                            } else {
                                match kg.try_push_salted(&spec, &dir.join("push"), VERIFY_TIMEOUT).await? {
                                    Some(k) => k,
                                    None => {
                                        let _ = std::fs::remove_file(&marker);
                                        continue;
                                    }
                                }
                            };
                            (k, ids)
                        }
                    };
                    println!("  {exp}: audit shard {} of {} for {} pushed ({k})", i + 1, run.shards.len(), run.cand);
                    append_pending(ws, &key, "audit", &k, meta.idea_id.as_deref(), PendingStatus::Pending, None, None)?;
                    let _ = std::fs::remove_file(dir.join("pushing.json"));
                    let s = &mut meta.obj.as_mut().unwrap().audits.get_mut(task).unwrap().shards[i];
                    s.kernel_ref = Some(k);
                    s.salt_ids = ids;
                    step::save_meta_pub(ws, meta)?;
                    continue;
                }
            };
            if sh.kernel_ref.is_none() {
                meta.obj.as_mut().unwrap().audits.get_mut(task).unwrap().shards[i].kernel_ref = Some(kref.clone());
            }
            if !block {
                match kg.status(&kref).await {
                    Ok(s) if s.is_terminal() => {}
                    Ok(KStatus::Unknown(_)) => {}
                    Err(e) if !kjobs::is_transient_err(&e) => {}
                    _ => continue,
                }
            }
            let out = ws.jobs_dir().join(&exp).join(format!("kaudit-{task}-{i}")).join("out");
            let _ = std::fs::remove_dir_all(&out);
            let want_ids = meta.obj.as_ref().unwrap().audits[task].shards[i].salt_ids.clone();
            let got: std::result::Result<Vec<Value>, String> = match kg.collect(&kref, &out, VERIFY_TIMEOUT, &["hk_verify.json"]).await {
                Ok(jo) => match kernel::parse_result(&jo.log_text) {
                    Some(res) => {
                        let (d, _) = obj::doc_from_result(&res);
                        if let (Some(ds), Some(p1ds)) = (&d.data_sha, &p1.data_sha) {
                            if ds != p1ds {
                                obj::observe_data_sha(ws, comp, ds, "audit shard")?;
                            }
                        }
                        let r = d.results.iter().find(|r| r.id == run.cand).cloned();
                        let ids_back: Vec<String> = r.as_ref().map(|r| r.audit.iter().filter_map(|a| a["id"].as_str().map(String::from)).collect()).unwrap_or_default();
                        match r {
                            None => Err(format!("no result for {} ({})", run.cand, store::tail(&d.error.clone().unwrap_or_default(), 300))),
                            Some(r) if r.error.is_some() => Err(format!("shard error: {}", store::tail(r.error.as_deref().unwrap_or(""), 300))),
                            Some(r) if r.sha256.as_deref() != Some(run.sha256.as_str()) => Err("the shard verified other bytes than phase 1".into()),
                            Some(_) if d.data_sha != p1.data_sha => Err("the competition data changed between phase 1 and the audit".into()),
                            Some(_) if !want_ids.is_empty() && ids_back != want_ids => Err("the shard reported other salts than it was given".into()),
                            Some(r) => Ok(r.audit),
                        }
                    }
                    None => Err(format!("shard kernel ended {:?} without HK_RESULT", jo.status)),
                },
                Err(e) if kjobs::is_transient_err(&e) => continue,
                Err(e) => Err(format!("{e:#}")),
            };
            match got {
                Ok(entries) => {
                    append_pending(ws, &key, "audit", &kref, meta.idea_id.as_deref(), PendingStatus::Done, Some(true), None)?;
                    meta.obj.as_mut().unwrap().audits.get_mut(task).unwrap().shards[i].result = Some(entries);
                }
                Err(why) => {
                    append_pending(ws, &key, "audit", &kref, meta.idea_id.as_deref(), PendingStatus::Failed, Some(false), Some(store::tail(&why, 300)))?;
                    let s = &mut meta.obj.as_mut().unwrap().audits.get_mut(task).unwrap().shards[i];
                    s.attempts += 1;
                    if s.attempts < 2 {
                        // One retry, with fresh salts.
                        s.kernel_ref = None;
                        s.salt_ids.clear();
                    } else {
                        s.failed = Some(why);
                    }
                }
            }
            step::save_meta_pub(ws, meta)?;
        }
        // Every shard settled: merge by the kit's audit rules.
        let run = meta.obj.as_ref().unwrap().audits[task].clone();
        if run.shards.iter().all(|s| s.result.is_some() || s.failed.is_some()) {
            let p1r = p1.results.iter().find(|r| r.id == run.cand).cloned().context("phase-1 result vanished")?;
            let m = obj::merge_audit(&p1r, &run.shards);
            let passed = m.salts_total > 0 && m.salts_passed == m.salts_total;
            let r = meta.obj.as_mut().unwrap().audits.get_mut(task).unwrap();
            r.merged = Some(serde_json::to_value(&m)?);
            r.passed = passed;
            r.done = passed;
            step::save_meta_pub(ws, meta)?;
        }
    }
    // Finished when every task's run is done (passed, or nothing left to try).
    let audits = meta.obj.as_ref().unwrap().audits.clone();
    if !tasks.iter().all(|t| audits.get(t).map(|r| r.done).unwrap_or(false)) {
        return Ok(None);
    }
    Ok(Some(finalize_audits(&p1, &audits)))
}

/// Salts per shard: `n` split as evenly as possible over `k` shards. Pure.
pub fn split_salts(n: u32, k: usize) -> Vec<u32> {
    let k = k.clamp(1, n.max(1) as usize) as u32;
    (0..k).map(|i| n / k + u32::from(i < n % k)).collect()
}

/// The final verify doc: merged results for audited candidates; the other pending ones get a
/// gate saying why they weren't audited; copies (`same_as`) follow their original. Pure.
pub fn finalize_audits(p1: &VerifyDoc, audits: &std::collections::BTreeMap<String, AuditRun>) -> VerifyDoc {
    let mut merged: std::collections::BTreeMap<String, CandResult> = Default::default();
    for r in audits.values() {
        if let Some(m) = r.merged.as_ref().and_then(|m| serde_json::from_value::<CandResult>(m.clone()).ok()) {
            merged.insert(m.id.clone(), m);
        }
    }
    let winner = |task: &str| audits.get(task).filter(|r| r.passed).map(|r| r.cand.clone());
    let mut doc = p1.clone();
    for r in doc.results.iter_mut() {
        let src = r.same_as.clone().unwrap_or_else(|| r.id.clone());
        if let Some(m) = merged.get(&src) {
            let (id, same_as) = (r.id.clone(), r.same_as.clone());
            *r = m.clone();
            r.id = id;
            r.same_as = same_as;
        } else if r.pending_audit {
            r.pending_audit = false;
            r.gate = Some(match winner(&r.task) {
                Some(w) => format!("not audited: {w} is cheaper for {} and passed every audit salt", r.task),
                None => "not audited: it no longer beats the champion, or a cheaper candidate was audited instead".into(),
            });
        }
    }
    doc
}

/// Record a pushed Kaggle verify kernel. A retry fills the existing job (keeping its attempt
/// count), so `find(kind == "kaggle")` always sees the latest push: appending a second job left
/// the first one without a kernel and pushed the verify again on every pass.
/// Crash-safe pushes (audit #8). Before a push, `pushing.json` in the slot's job dir records the
/// deterministic kernel ref and the sha of the code (never the code: verify scripts hold salts).
/// A crash or an aborted tick between the push and its pending row leaves the marker; the next
/// attempt then adopts the kernel if Kaggle holds exactly that code, instead of pushing again.
/// `salt_ids`: the ids of the salts in the pushed script (an adopted kernel keeps its own).
fn mark_pushing(dir: &Path, kg: &Kaggle, spec: &kjobs::JobSpec, salt_ids: &[String]) -> Result<std::path::PathBuf> {
    paths::ensure_dir(dir)?;
    let marker = dir.join("pushing.json");
    store::save_json(&marker, &json!({"ts": now(), "kref": format!("{}/{}", kg.username(), spec.slug), "code_sha": store::sha256_hex(spec.code.as_bytes()), "salt_ids": salt_ids}))?;
    Ok(marker)
}

/// Is a Kaggle CPU session free right now? A cheap check before minting salts for a push from
/// the tick (a refused push would mint fresh ones every 30 s). Not a reservation.
fn cpu_session_free(kg: &Kaggle) -> bool {
    let (_, used) = kg.gov().in_use();
    used < kg.gov().effective_cap(crate::sessions::Kind::Cpu, now())
}

/// The kernel an interrupted push of this slot left running, adopted (its session held), with
/// the salt ids its script holds; or None. Called before any salts are minted.
async fn adopt_interrupted(dir: &Path, kg: &Kaggle, comp: &Comp, kind: crate::sessions::Kind, ttl: Duration) -> Option<(String, Vec<String>)> {
    let marker = dir.join("pushing.json");
    let m: Value = store::load_json(&marker).ok()?;
    let (kref, sha) = (m["kref"].as_str()?.to_string(), m["code_sha"].as_str()?.to_string());
    let ids: Vec<String> = serde_json::from_value(m["salt_ids"].clone()).unwrap_or_default();
    match kg.pushed_code_sha(&kref).await {
        Ok(Some(s)) if s == sha => {
            println!("  {kref}: pushed before an interruption; adopting it");
            if !kg.gov().held_refs().contains(&kref) {
                if let Ok(Some(sess)) = kg.gov().try_acquire(kind, &comp.competition) {
                    kg.gov().hold(&kref, sess, ttl);
                }
            }
            let _ = std::fs::remove_file(&marker);
            Some((kref, ids))
        }
        // A transient CLI error: keep the marker and try again next time.
        Err(_) => None,
        _ => {
            let _ = std::fs::remove_file(&marker);
            None
        }
    }
}

fn set_kaggle_verify(o: &mut ObjMeta, kref: String, salt_ids: Vec<String>, t: chrono::DateTime<chrono::Utc>) {
    match o.verify.iter_mut().find(|v| v.kind == "kaggle") {
        Some(j) => {
            j.kernel_ref = Some(kref);
            j.started = Some(t);
            j.salt_ids = salt_ids;
        }
        None => o.verify.push(VerifyJob { kind: "kaggle".into(), kernel_ref: Some(kref), started: Some(t), salt_ids, ..Default::default() }),
    }
}

/// Are all `verify_lanes` taken by verify, ingest or re-verify kernels of other jobs? (The
/// session governor still bounds the total with the build lanes.)
fn verify_lane_busy(ws: &Ws, comp: &Comp, except: &str) -> Result<bool> {
    let lanes = obj::cfg(comp)?.verify_lanes.max(1) as usize;
    Ok(verify_busy_count(ws, except)? >= lanes)
}

/// Verify, ingest and re-verify kernels in flight (other than `except`'s).
pub(crate) fn verify_busy_count(ws: &Ws, except: &str) -> Result<usize> {
    Ok(step::pending_latest(ws)?.iter().filter(|p| p.status == PendingStatus::Pending && matches!(p.mode.as_str(), "verify" | "ingest" | "reverify" | "audit") && p.exp != except && !p.exp.starts_with(&format!("_audit/{except}/"))).count())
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
    push_build(ws, comp, kg, &mut meta, false).await?;
    Ok((exp, None))
}

/// Start an experiment for the daemon: id, meta and brief now; the worker round runs as a
/// background task from the next `drive` (docs/speed-2.md B). Returns the experiment id.
pub async fn dispatch_start(ws: &Ws, comp: &Comp, idea: &str, parent: Option<&str>, idea_id: Option<&str>, task: &str) -> Result<String> {
    let exp = step::next_exp_id(ws)?;
    paths::ensure_dir(&ws.exp_dir(&exp))?;
    let mut meta = ExpMeta {
        exp: exp.clone(),
        idea: idea.into(),
        idea_id: idea_id.map(String::from),
        parent: parent.map(String::from),
        started: Some(now()),
        obj: Some(ObjMeta { task: task.into(), stage: "worker_pending".into(), ..Default::default() }),
        ..Default::default()
    };
    if let Some(id) = idea_id {
        crate::ideas::set_status(ws, id, IdeaStatus::Running, Some(&exp), None)?;
    }
    ops::event(ws, "step_start", json!({"exp": exp, "idea": idea, "idea_id": idea_id, "parent": parent, "task": task}))?;
    println!("{exp} [{task}]: {idea}");
    let brief = objective_brief(ws, comp, &exp, idea, task, parent)?;
    if let Some(o) = meta.obj.as_mut() {
        o.worker_prompt = Some(brief);
        o.worker_ctx = Some(json!({"kind": "dispatch"}));
    }
    step::save_meta_pub(ws, &meta)?;
    Ok(exp)
}

/// Queue a worker round (debug after a build/verify end) for a background task.
fn queue_worker(ws: &Ws, meta: &mut ExpMeta, prompt: String, ctx: Value) -> Result<()> {
    if let Some(o) = meta.obj.as_mut() {
        o.worker_prompt = Some(prompt);
        o.worker_ctx = Some(ctx);
        o.worker_failed = None;
    }
    mark_stage(ws, meta, "worker_pending")
}

/// The worker round itself: run the worker, record how it ended, stage `worker_done`. The
/// next `drive` does the rest (push the build, skip identical code, or commit the failure).
async fn run_worker_round(ws: &Ws, comp: &Comp, exp: &str) -> Result<()> {
    let mut meta = step::load_meta(ws, exp)?;
    let prompt = meta.obj.as_ref().and_then(|o| o.worker_prompt.clone()).unwrap_or_default();
    let failed = match worker_phase(ws, comp, &mut meta, prompt).await {
        Ok(WorkerEnd::Submitted) => None,
        Ok(WorkerEnd::Failed(row)) => Some(row),
        // The usage limit, a memory preemption or a shutdown: not the idea's fault. It is
        // requeued without a ledger row (stage "requeue"; the next drive settles it).
        Err(e) if is_requeue_error(&e) => {
            let mut meta = step::load_meta(ws, exp).unwrap_or(meta);
            if let Some(o) = meta.obj.as_mut() {
                o.worker_ctx = Some(json!({"kind": "requeue", "why": store::tail(&format!("{e:#}"), 300)}));
            }
            mark_stage(ws, &mut meta, "requeue")?;
            return Err(e);
        }
        // A harness-side crash (the claude CLI, the MCP bridge, a socket): not the idea's fault.
        // No ledger row; the next drive requeues the idea through `requeue_or_retire`.
        Err(e) => {
            let mut meta = step::load_meta(ws, exp).unwrap_or(meta);
            if let Some(o) = meta.obj.as_mut() {
                o.worker_ctx = Some(json!({"kind": "requeue", "why": store::tail(&format!("harness error in the worker phase: {e:#}"), 300), "harness_error": true}));
            }
            mark_stage(ws, &mut meta, "requeue")?;
            return Err(e);
        }
    };
    let mut meta = step::load_meta(ws, exp).unwrap_or(meta);
    if let Some(o) = meta.obj.as_mut() {
        o.worker_failed = failed.map(|r| serde_json::to_value(r).unwrap_or_default());
    }
    mark_stage(ws, &mut meta, "worker_done")
}

fn worker_tasks() -> &'static std::sync::Mutex<std::collections::HashMap<String, tokio::task::JoinHandle<()>>> {
    static T: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, tokio::task::JoinHandle<()>>>> = std::sync::OnceLock::new();
    T.get_or_init(Default::default)
}

/// A background worker round of this experiment is running (a finished one is forgotten).
pub fn worker_task_running(ws: &Ws, exp: &str) -> bool {
    let k = format!("{}/{exp}", ws.root.display());
    let mut t = worker_tasks().lock().unwrap();
    match t.get(&k) {
        Some(h) if !h.is_finished() => true,
        Some(_) => {
            t.remove(&k);
            false
        }
        None => false,
    }
}

fn spawn_worker_round(ws: &Ws, comp: &Comp, exp: &str, lock: step::ExpLockGuard) {
    let (ws2, comp2, exp2) = (ws.clone(), comp.clone(), exp.to_string());
    let h = tokio::spawn(async move {
        let _lock = lock;
        if let Err(e) = run_worker_round(&ws2, &comp2, &exp2).await {
            println!("  {exp2}: worker round: {e:#}");
        }
        crate::lanes::wake(&ws2.slug).notify_one();
    });
    worker_tasks().lock().unwrap().insert(format!("{}/{exp}", ws.root.display()), h);
}

/// Drop this experiment's background worker round (a user stop): its claude process is killed
/// on drop and the experiment's lock is released.
pub fn abort_worker_task(ws: &Ws, exp: &str) -> bool {
    match worker_tasks().lock().unwrap().remove(&format!("{}/{exp}", ws.root.display())) {
        Some(h) => {
            let live = !h.is_finished();
            h.abort();
            live
        }
        None => false,
    }
}

/// Wait for this competition's background worker rounds (`hk run --once`).
pub async fn join_worker_tasks(ws: &Ws) {
    let prefix = format!("{}/", ws.root.display());
    let hs: Vec<tokio::task::JoinHandle<()>> = {
        let mut t = worker_tasks().lock().unwrap();
        let keys: Vec<String> = t.keys().filter(|k| k.starts_with(&prefix)).cloned().collect();
        keys.into_iter().filter_map(|k| t.remove(&k)).collect()
    };
    for h in hs {
        let _ = h.await;
    }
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
    push_build(ws, comp, kg, &mut meta, false).await?;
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
            if m.obj.as_ref().map(|o| matches!(o.stage.as_str(), "worker_pending" | "worker" | "worker_done" | "requeue" | "build" | "push_build" | "verify")).unwrap_or(false) && !step::ledger_has(ws, &m.exp)? {
                v.push(m);
            }
        }
    }
    v.sort_by(|a, b| a.exp.cmp(&b.exp));
    Ok(v)
}

pub fn builds_in_flight(ws: &Ws) -> Result<usize> {
    // A worker round (pending, running or just done) holds the lane its build will need.
    // Polish runs (polish.rs) use idle capacity only and never hold a worker lane.
    Ok(in_flight(ws)?.iter().filter(|m| !crate::polish::is_polish(&m.idea) && m.obj.as_ref().map(|o| matches!(o.stage.as_str(), "worker_pending" | "worker" | "worker_done" | "build" | "push_build")).unwrap_or(false)).count())
}

/// Move one experiment forward. `block` waits on kernels; otherwise a running kernel returns
/// None at once. Returns the committed row once the experiment is finished.
pub async fn drive(ws: &Ws, comp: &Comp, kg: &Kaggle, exp: &str, block: bool) -> Result<Option<Committed>> {
    if worker_task_running(ws, exp) {
        // A background worker round holds this experiment (and its lock).
        return Ok(None);
    }
    // Driven elsewhere (the app's finish, a CLI, another task): not this call's turn.
    let Some(l) = step::try_lock_exp_pub(ws, exp)? else { return Ok(None) };
    let mut lock = Some(l);
    loop {
        // Stopped by the user (expstop.rs): closed, no row, the idea requeued.
        if crate::expstop::stopped(ws, exp).is_some() {
            crate::expstop::settle(ws, exp)?;
            return Ok(None);
        }
        let mut meta = step::load_meta(ws, exp)?;
        let ob = meta.obj.clone().context("not an objective experiment")?;
        match ob.stage.as_str() {
            "worker_pending" => {
                if block {
                    run_worker_round(ws, comp, exp).await?;
                    continue;
                }
                // The worker round runs as a background task that owns the experiment's lock;
                // the tick goes on (docs/speed-2.md B).
                mark_stage(ws, &mut meta, "worker")?;
                spawn_worker_round(ws, comp, exp, lock.take().context("lock taken twice")?);
                return Ok(None);
            }
            "requeue" => {
                // The round ended through no fault of the idea: requeue it, no ledger row.
                let why = ob.worker_ctx.as_ref().and_then(|c| c["why"].as_str().map(String::from)).unwrap_or_default();
                // A harness error (a crash of the worker's tools, or one that kept repeating) is
                // counted, so an idea that always hits it is set aside instead of looping.
                let harness = ob.worker_ctx.as_ref().and_then(|c| c["harness_error"].as_bool()).unwrap_or(false);
                if let Some(id) = &meta.idea_id {
                    let live = crate::ideas::get(ws, id)?.map(|i| i.status == IdeaStatus::Running && i.exp.as_deref() == Some(exp)).unwrap_or(false);
                    if live && harness {
                        crate::daemon::requeue_or_retire(ws, id, &format!("{exp}: {}", store::tail(&why, 200)))?;
                    } else if live {
                        crate::ideas::set_status(ws, id, IdeaStatus::Queued, None, Some(&format!("requeued: {exp}: {}", store::tail(&why, 200))))?;
                    }
                }
                ops::event(ws, "worker_requeued", json!({"exp": exp, "why": why, "harness_error": harness}))?;
                mark_stage(ws, &mut meta, "abandoned")?;
                return Ok(None);
            }
            "worker" => {
                // No live task: the round was cut off by a restart. Resume it in this experiment
                // (the session if it is still warm, else a fresh start on the same prompt)
                // instead of failing the experiment and requeueing the idea (research item 1:
                // 18% of gq's rows were restart failures).
                if let Some(prompt) = restart_resume(ws, exp, &mut meta)? {
                    if let Some(o) = meta.obj.as_mut() {
                        o.worker_prompt = Some(prompt);
                    }
                    mark_stage(ws, &mut meta, "worker_pending")?;
                    ops::event(ws, "worker_restart_resumed", json!({"exp": exp, "session": meta.obj.as_ref().and_then(|o| o.session.clone())}))?;
                    continue;
                }
                let row = step::base_row_pub(&meta, ExpStatus::WorkerFailed, Some("interrupted by a harness restart during the worker phase".into()));
                mark_stage(ws, &mut meta, "failed")?;
                let c = commit(ws, comp, row, &meta, None)?;
                // Requeue only an idea still running on this experiment (an old one left in
                // stage "worker" by an earlier version may long be done through a later one).
                if let Some(id) = &meta.idea_id {
                    let live = crate::ideas::get(ws, id)?.map(|i| i.status == IdeaStatus::Running && i.exp.as_deref() == Some(exp)).unwrap_or(false);
                    if live {
                        crate::ideas::set_status(ws, id, IdeaStatus::Queued, None, Some(&format!("requeued: {exp} was interrupted by a harness restart")))?;
                    }
                }
                return Ok(Some(c));
            }
            "worker_done" => {
                let ctx = ob.worker_ctx.clone().unwrap_or_else(|| json!({"kind": "dispatch"}));
                if let Some(o) = meta.obj.as_mut() {
                    o.worker_prompt = None;
                    o.worker_ctx = None;
                }
                if let Some(row) = meta.obj.as_mut().and_then(|o| o.worker_failed.take()).and_then(|v| serde_json::from_value::<LedgerRow>(v).ok()) {
                    mark_stage(ws, &mut meta, "failed")?;
                    let c = commit(ws, comp, row, &meta, None)?;
                    close_idea(ws, meta.idea_id.as_deref(), &c.row)?;
                    return Ok(Some(c));
                }
                let kind = ctx["kind"].as_str().unwrap_or("dispatch").to_string();
                if kind != "dispatch" && same_solution(ws, &meta) {
                    // Byte-identical code gives the same result: no second build kernel.
                    ops::event(ws, "build_skipped_same_code", json!({"exp": meta.exp}))?;
                    if kind == "no_change" {
                        let (row, trow) = finish_no_change(ws, comp, &meta)?;
                        mark_stage(ws, &mut meta, "done")?;
                        let c = commit(ws, comp, row, &meta, Some(trow))?;
                        if let Some(id) = &meta.idea_id {
                            crate::ideas::set_status(ws, id, IdeaStatus::Done, Some(&meta.exp), Some(&step::outcome_text(&c.row)))?;
                        }
                        return Ok(Some(c));
                    }
                    let status: ExpStatus = serde_json::from_value(ctx["status"].clone()).unwrap_or(ExpStatus::RunFailed);
                    mark_stage(ws, &mut meta, "failed")?;
                    let mut row = step::base_row_pub(&meta, status, Some(store::tail(ctx["msg"].as_str().unwrap_or(""), 800)));
                    row.kernel_ref = meta.obj.as_ref().and_then(|o| o.build_kref.clone());
                    let c = commit(ws, comp, row, &meta, None)?;
                    if let Some(id) = &meta.idea_id {
                        crate::ideas::set_status(ws, id, IdeaStatus::Done, Some(&meta.exp), Some(&step::outcome_text(&c.row)))?;
                    }
                    return Ok(Some(c));
                }
                if push_build(ws, comp, kg, &mut meta, block).await?.is_none() {
                    return Ok(None);
                }
                continue;
            }
            "push_build" => {
                if push_build(ws, comp, kg, &mut meta, block).await?.is_none() {
                    return Ok(None);
                }
                continue;
            }
            "build" => {
                let kref = ob.build_kref.clone().context("build stage without a kernel")?;
                if !block {
                    match kg.status(&kref).await {
                        Ok(s) if s.is_terminal() => {}
                        Ok(s) => match step::kernel_gone(ws, &kref, &s, obj::cfg(comp)?.build_budget_s + 1800) {
                            None => return Ok(None),
                            Some(why) => {
                                // Vanished or overdue: the lane ends with a build failure.
                                append_pending(ws, exp, "build", &kref, meta.idea_id.as_deref(), PendingStatus::Failed, Some(false), Some(why.clone()))?;
                                if let Some(c) = debug_or_fail(ws, comp, kg, &mut meta, "build", &why, ExpStatus::RunFailed, block).await? {
                                    return Ok(Some(c));
                                }
                                continue;
                            }
                        },
                        Err(e) if kjobs::is_transient_err(&e) => return Ok(None),
                        Err(_) => {}
                    }
                }
                match collect_build(ws, comp, kg, &mut meta, &kref).await? {
                    BuildEnd::Verify => continue,
                    BuildEnd::Failed(msg) => {
                        if let Some(c) = debug_or_fail(ws, comp, kg, &mut meta, "build", &msg, ExpStatus::RunFailed, block).await? {
                            return Ok(Some(c));
                        }
                    }
                    BuildEnd::NoChange(msg) => {
                        if let Some(c) = no_change(ws, comp, kg, &mut meta, &msg, block).await? {
                            return Ok(Some(c));
                        }
                    }
                }
            }
            "verify" => {
                // Every task is verified in a Kaggle CPU kernel (local is light). A
                // `verify_desktop.json` of an experiment verified before the switch still counts.
                let dpath = ws.jobs_dir().join(exp).join("verify_desktop.json");
                let kpath = ws.jobs_dir().join(exp).join("verify_kaggle.json");
                let done_local: Vec<String> = if dpath.exists() { store::load_json::<VerifyDoc>(&dpath)?.results.into_iter().map(|r| r.id).collect() } else { vec![] };
                let kag: Vec<BuildCand> = ob.candidates.iter().filter(|c| !done_local.contains(&format!("{}:{}", c.cand, c.task))).cloned().collect();
                let p1path = ws.jobs_dir().join(exp).join("verify_phase1.json");
                let sharded = obj::cfg(comp)?.audit_shards > 0;
                if !kag.is_empty() && !kpath.exists() && p1path.exists() {
                    // Audit salts across shard kernels (docs/speed-2.md).
                    match drive_audits(ws, comp, kg, &mut meta, &p1path, block).await? {
                        Some(doc) => {
                            store::save_json(&kpath, &doc)?;
                            continue;
                        }
                        None if !block => return Ok(None),
                        None => {
                            tokio::time::sleep(Duration::from_secs(30)).await;
                            continue;
                        }
                    }
                }
                if !kag.is_empty() && !kpath.exists() {
                    let job = ob.verify.iter().find(|v| v.kind == "kaggle").cloned();
                    match job.and_then(|j| j.kernel_ref) {
                        None => {
                            if verify_lane_busy(ws, comp, exp)? && !block {
                                return Ok(None);
                            }
                            let dir = ws.jobs_dir().join(exp).join("kverify");
                            // An interrupted push first: it keeps its own salts.
                            let (k, ids) = match adopt_interrupted(&dir, kg, comp, crate::sessions::Kind::Cpu, VERIFY_TIMEOUT + Duration::from_secs(3600)).await {
                                Some(x) => x,
                                None => {
                                    if !block && !cpu_session_free(kg) {
                                        return Ok(None);
                                    }
                                    let ev = obj::evaluator_src(ws, comp)?;
                                    let (mut cfgv, ids) = if sharded { (obj::kaggle_verify_cfg_phase1(ws, comp, exp, &kag)?, vec![]) } else { obj::kaggle_verify_cfg(ws, comp, exp, &kag)? };
                                    let build_ref = ob.build_kref.clone().context("no build kernel")?;
                                    obj::guard_verify_cfg(&mut cfgv, comp, std::slice::from_ref(&build_ref));
                                    let code = kernel::assemble_verify(&ev, &cfgv)?;
                                    let spec = obj::harness_spec(ws, comp, kg, &verify_what(exp), code, vec![build_ref], vec![], &[])?;
                                    println!("  {exp}: verify kernel {} pushing ...", spec.slug);
                                    // The pushed script holds audit salts: no copy of it stays on
                                    // disk. The tick takes only a free Kaggle session.
                                    let marker = mark_pushing(&dir, kg, &spec, &ids)?;
                                    let k = if block {
                                        kg.push_salted(&spec, &dir.join("push"), VERIFY_TIMEOUT).await?
                                    } else {
                                        match kg.try_push_salted(&spec, &dir.join("push"), VERIFY_TIMEOUT).await? {
                                            Some(k) => k,
                                            None => {
                                                let _ = std::fs::remove_file(&marker);
                                                return Ok(None);
                                            }
                                        }
                                    };
                                    (k, ids)
                                }
                            };
                            append_pending(ws, exp, "verify", &k, meta.idea_id.as_deref(), PendingStatus::Pending, None, None)?;
                            let _ = std::fs::remove_file(dir.join("pushing.json"));
                            set_kaggle_verify(meta.obj.as_mut().unwrap(), k, ids, now());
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
                                    Ok(s) => match step::kernel_gone(ws, &k, &s, VERIFY_TIMEOUT.as_secs()) {
                                        None => return Ok(None),
                                        Some(why) => {
                                            // Vanished or overdue: a harness-side failure, retried once.
                                            append_pending(ws, exp, "verify", &k, meta.idea_id.as_deref(), PendingStatus::Failed, Some(false), Some(why.clone()))?;
                                            let j = meta.obj.as_mut().unwrap().verify.iter_mut().find(|v| v.kind == "kaggle").unwrap();
                                            j.attempts += 1;
                                            if j.attempts < 2 {
                                                j.kernel_ref = None;
                                                step::save_meta_pub(ws, &meta)?;
                                                continue;
                                            }
                                            store::save_json(&kpath, &VerifyDoc { ok: false, error: Some(why), ..Default::default() })?;
                                            continue;
                                        }
                                    },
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
                            if sharded && doc.ok && doc.results.iter().any(|r| r.pending_audit) {
                                // Phase 1 done: the best per task is audited in shard kernels.
                                meta.obj.as_mut().unwrap().audits.clear();
                                step::save_meta_pub(ws, &meta)?;
                                store::save_json(&p1path, &doc)?;
                            } else {
                                store::save_json(&kpath, &doc)?;
                            }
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
                    if let Some(c) = debug_or_fail(ws, comp, kg, &mut meta, "verify", &format!("every candidate failed verification:\n{msg}"), ExpStatus::SmokeFailed, block).await? {
                        return Ok(Some(c));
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

/// A build that reproduced only banked bytes: the first time, with a resumable session and debug
/// rounds left, the worker is resumed with that news; otherwise the experiment is committed as
/// scored with no change (no verify kernel is spent). Returns the committed row when it ended.
async fn no_change(ws: &Ws, comp: &Comp, kg: &Kaggle, meta: &mut ExpMeta, msg: &str, block: bool) -> Result<Option<Committed>> {
    let first = meta.obj.as_ref().map(|o| o.no_change_rounds == 0).unwrap_or(false);
    if let Some(o) = meta.obj.as_mut() {
        o.no_change_rounds += 1;
    }
    let can = first && meta.debug_rounds < MAX_DEBUG_ROUNDS && meta.obj.as_ref().and_then(|o| o.session.clone()).is_some();
    ops::event(ws, "build_no_change", json!({"exp": meta.exp, "known": meta.obj.as_ref().map(|o| o.known.iter().map(|c| obj::short(&c.sha256).to_string()).collect::<Vec<_>>()), "debug_round": can}))?;
    if can {
        meta.debug_rounds += 1;
        let prompt = format!("The build kernel for `{}` finished, but {msg}\nA copy of the champion is not a result. Implement the idea's change and submit it as a candidate, or submit outcome refuted (with the measured evidence and the claim it falsifies) or blocked (with what you lack).", meta.exp);
        if !block {
            queue_worker(ws, meta, prompt, json!({"kind": "no_change", "msg": msg}))?;
            return Ok(None);
        }
        mark_stage(ws, meta, "worker")?;
        match worker_phase(ws, comp, meta, prompt).await? {
            WorkerEnd::Submitted if same_solution(ws, meta) => {
                // Byte-identical code gives the same result (deterministic objective): no second
                // build kernel (e0031 re-ran a 621 s build for the same code). Falls through.
                ops::event(ws, "build_skipped_same_code", json!({"exp": meta.exp}))?;
            }
            WorkerEnd::Submitted => {
                push_build(ws, comp, kg, meta, false).await?;
                return Ok(None);
            }
            WorkerEnd::Failed(row) => {
                mark_stage(ws, meta, "failed")?;
                let c = commit(ws, comp, row, meta, None)?;
                close_idea(ws, meta.idea_id.as_deref(), &c.row)?;
                return Ok(Some(c));
            }
        }
    }
    let (row, trow) = finish_no_change(ws, comp, meta)?;
    mark_stage(ws, meta, "done")?;
    let c = commit(ws, comp, row, meta, Some(trow))?;
    if let Some(id) = &meta.idea_id {
        crate::ideas::set_status(ws, id, IdeaStatus::Done, Some(&meta.exp), Some(&step::outcome_text(&c.row)))?;
    }
    Ok(Some(c))
}

/// Is the submitted solution byte-identical to the one the last build ran?
fn same_solution(ws: &Ws, meta: &ExpMeta) -> bool {
    let prev = meta.obj.as_ref().and_then(|o| o.solution_sha.clone());
    let now = std::fs::read_to_string(ws.exp_dir(&meta.exp).join("solution.py")).ok().map(|s| store::sha256_hex(s.as_bytes()));
    prev.is_some() && prev == now
}

/// Card and ledger rows of a no-change experiment: scored at the current overall, nothing banked.
fn finish_no_change(ws: &Ws, comp: &Comp, meta: &ExpMeta) -> Result<(LedgerRow, LedgerTaskRow)> {
    let ob = meta.obj.as_ref().context("no objective meta")?;
    let exp = meta.exp.as_str();
    let (overall_now, _) = obj::overall(ws, comp)?;
    let kref = ob.build_kref.clone().unwrap_or_default();
    let known: Vec<Value> = ob
        .known
        .iter()
        .map(|c| {
            let label = obj::bank_find(ws, &c.task, &c.sha256).ok().flatten().map(|r| r.source.label());
            json!({"id": format!("{}:{}", c.cand, c.task), "task": c.task, "sha256": c.sha256, "known_as": label, "level": "known"})
        })
        .collect();
    crate::context::update_state(ws, |st| st.stall += 1)?;
    let card = json!({
        "exp": exp, "idea": meta.idea, "idea_id": meta.idea_id, "parent": meta.parent, "task": ob.task,
        "status": "scored", "no_change": true, "overall_now": overall_now, "overall_with_best": overall_now,
        "known": known, "candidates": [], "banked": [], "promoted": [],
        "champion_base": base_card(ws, &ob.task, ob.champion_base.as_ref()),
        "build_kernel": kref, "build_seconds": ob.build_seconds, "build": build_use(ob),
        "worker_notes": store::tail(&meta.notes, 2000), "debug_rounds": meta.debug_rounds,
        "rule": "a build whose every candidate is already banked (the same bytes) is recorded as no change; nothing is verified",
    });
    store::save_json(&ws.cards_dir().join(format!("{exp}.json")), &card)?;
    println!("  {exp}: {} build reproduced banked bytes: no change", ob.task);
    let mut row = step::base_row_pub(meta, ExpStatus::Scored, None);
    row.holdout = Some(overall_now);
    row.kernel_ref = Some(kref);
    row.banked = false;
    row.champion = false;
    row.kit_sha = Some(kernel::build_kit_sha());
    row.runtime_s = ob.build_seconds;
    row.pred_hash = ob.known.first().map(|c| c.sha256.clone());
    let trow = LedgerTaskRow { exp: exp.into(), ts: now(), task: ob.task.clone(), log_ratios: Default::default(), log_gain: Some(0.0), promoted: false, candidates: known };
    Ok((row, trow))
}

/// How much of build()'s budget the build used (the share), whether it searched (`SEARCH`,
/// hk.anytime stats per candidate), for the result card. Null for builds that reported nothing.
pub fn build_use(ob: &ObjMeta) -> Value {
    if ob.build_share.is_none() && ob.search.is_none() && ob.anytime.is_none() {
        return Value::Null;
    }
    let search = match (ob.search, &ob.anytime) {
        (Some(false), _) => "off (SEARCH = False)",
        (_, Some(_)) => "hk.anytime",
        _ => "none",
    };
    json!({"budget_share": ob.build_share, "search": search, "anytime": ob.anytime})
}

/// `champion_base` for a card: built on <sha12>, and the champion now if it moved since.
fn base_card(ws: &Ws, task: &str, base: Option<&Value>) -> Value {
    let Some(b) = base else { return Value::Null };
    let now_sha = obj::champions(ws).ok().and_then(|m| m.get(task).map(|c| c.sha256.clone()));
    let built = b["sha256"].as_str().unwrap_or("");
    json!({"built_on": obj::short(built), "label": b["label"], "kernel_ref": b["kernel_ref"], "ok": b["ok"], "why": b["why"], "local_view": b["local_view"],
        "now": now_sha.as_deref().filter(|s| *s != built).map(obj::short)})
}

/// A failed build or verification: resume the worker with the error (bounded), re-lint and
/// re-push the build; or write the failed row. Returns the committed row when it gave up.
async fn debug_or_fail(ws: &Ws, comp: &Comp, kg: &Kaggle, meta: &mut ExpMeta, stage: &str, msg: &str, status: ExpStatus, block: bool) -> Result<Option<Committed>> {
    let can = meta.debug_rounds < MAX_DEBUG_ROUNDS && meta.obj.as_ref().and_then(|o| o.session.clone()).is_some();
    if can {
        meta.debug_rounds += 1;
        let prompt = crate::context::debug_message(&meta.exp, stage, msg, "");
        if !block {
            queue_worker(ws, meta, prompt, json!({"kind": "debug", "stage": stage, "msg": msg, "status": status}))?;
            return Ok(None);
        }
        mark_stage(ws, meta, "worker")?;
        match worker_phase(ws, comp, meta, prompt).await? {
            WorkerEnd::Submitted if same_solution(ws, meta) => {
                // Byte-identical code gives the same result (deterministic objective): no second
                // build kernel (e0031 re-ran a 621 s build for the same code). Falls through.
                ops::event(ws, "build_skipped_same_code", json!({"exp": meta.exp}))?;
            }
            WorkerEnd::Submitted => {
                push_build(ws, comp, kg, meta, false).await?;
                return Ok(None);
            }
            WorkerEnd::Failed(row) => {
                mark_stage(ws, meta, "failed")?;
                let c = commit(ws, comp, row, meta, None)?;
                close_idea(ws, meta.idea_id.as_deref(), &c.row)?;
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
    let derived = derived_attribution(ws, ob.champion_base.as_ref());
    let place = |r: &CandResult| {
        let (cand, t) = r.id.split_once(':')?;
        let c = cands.iter().find(|c| c.cand == cand && c.task == t)?;
        let path = format!("kaggle:{kref}:hk_artifacts/{}", c.zip);
        Some((TaskSource { kind: "exp".into(), exp: Some(exp.into()), cand: Some(cand.into()), kernel_ref: Some(kref.clone()), ..Default::default() }, "own".to_string(), path, c.zip_bytes, derived.clone()))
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
    crate::context::update_state(ws, |st| {
        if promoted {
            st.prev_champion = st.champion.clone();
            st.champion = Some(Champion { exp: exp.into(), holdout: overall_now, lb: None });
            st.champion_changed = true;
            st.stall = 0;
        } else {
            st.stall += 1;
        }
    })?;
    let card = json!({
        "exp": exp, "idea": meta.idea, "idea_id": meta.idea_id, "parent": meta.parent, "task": task,
        "status": "scored", "overall_with_best": score, "overall_now": overall_now,
        "champion_before": before.as_ref().map(|c| json!({"source": c.source.label(), "cost_score": c.cost_score, "cost_audit_worst": c.cost_audit_worst})),
        "candidates": applied.decisions, "banked": applied.banked, "promoted": applied.promoted.iter().map(|p| json!({"task": p.0, "sha": p.1, "acceptance": p.2})).collect::<Vec<_>>(),
        "champion_base": base_card(ws, &task, ob.champion_base.as_ref()),
        "known": ob.known.iter().map(|c| json!({"id": format!("{}:{}", c.cand, c.task), "sha256": c.sha256, "level": "known"})).collect::<Vec<_>>(),
        "build_kernel": kref, "build_seconds": ob.build_seconds, "build": build_use(ob), "verify_seconds": ob.verify_seconds,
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

/// Attribution of rows built on a champion with a public origin (its own, or one it derives
/// from), when the worker or the build could see its bytes (local view or attached kernel). The
/// harness cannot prove the bytes went unused, so it attributes conservatively; the licence stays
/// "own" and the chain is carried forward to every later derivation.
fn derived_attribution(ws: &Ws, base: Option<&Value>) -> Option<Value> {
    let b = base?;
    let seen = b["ok"].as_bool() == Some(true) || b["local_view"].as_bool() == Some(true);
    if !seen {
        return None;
    }
    let rec = obj::bank_find(ws, b["task"].as_str()?, b["sha256"].as_str()?).ok()??;
    let chain = obj::derived_chain(&rec);
    if chain.is_empty() {
        return None;
    }
    Some(json!({"derived_from": chain, "champion_sha": rec.sha256, "champion": rec.source.label()}))
}

fn commit(ws: &Ws, comp: &Comp, mut row: LedgerRow, meta: &ExpMeta, trow: Option<LedgerTaskRow>) -> Result<Committed> {
    let _ = comp;
    // The idea's family (the family table groups by it; objective rows had none).
    if row.family.is_none() {
        if let Some(id) = &meta.idea_id {
            row.family = crate::ideas::get(ws, id).ok().flatten().and_then(|i| i.draft.family.clone());
        }
    }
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
    } else if crate::expstop::stopped(ws, &meta.exp).is_some() {
        // Stopped by the user mid-step: no row, and the idea is not closed (the next drive
        // settles the stop and requeues it).
        bail!("{}: stopped by you; no ledger row", meta.exp);
    }
    Ok(c)
}

/// Stages whose next step may push a Kaggle kernel (a build or a verify shard). Pure.
pub fn pushes_kernels(stage: &str) -> bool {
    matches!(stage, "worker_done" | "push_build" | "verify")
}

fn obj_scope(exp: &str) -> String {
    format!("obj:{exp}")
}

/// An experiment's step failed. Expired logins pause the competition; a kernel that came back
/// public opens the `kernel_private` gate (pushes wait for it); any other error that repeats
/// `STREAK_MAX` times in a row ends the experiment without a ledger row and requeues its idea
/// (set aside after repeated harness errors), with one notice.
fn obj_error(ws: &Ws, exp: &str, text: &str) -> Result<()> {
    if crate::streaks::auth_paused(ws, text) {
        return Ok(());
    }
    if crate::streaks::is_not_private(text) {
        crate::streaks::kernel_private_gate(ws, text)?;
        return Ok(());
    }
    let n = crate::streaks::bump(ws, &obj_scope(exp), text)?;
    if n < crate::streaks::STREAK_MAX {
        return Ok(());
    }
    // Driven elsewhere right now: the next error counts again.
    let Some(_lock) = step::try_lock_exp_pub(ws, exp)? else { return Ok(()) };
    crate::streaks::clear(ws, &obj_scope(exp));
    let mut meta = step::load_meta(ws, exp)?;
    if let Some(o) = meta.obj.as_mut() {
        o.worker_ctx = Some(json!({"kind": "requeue", "why": store::tail(text, 300), "harness_error": true}));
    }
    mark_stage(ws, &mut meta, "requeue")?;
    ops::event(ws, "exp_given_up", json!({"exp": exp, "idea": meta.idea_id, "errors": n, "error": store::tail(text, 400)}))?;
    ops::notify(&format!("hk {}: {exp} stopped", ws.slug), &format!("The same error came back {n} times in a row, so the experiment was ended{}: {}", if meta.idea_id.is_some() { " and its idea goes back to the queue" } else { "" }, store::tail(text, 300)));
    Ok(())
}

/// Move every in-flight experiment forward without blocking (daemon ticks, reconcile), and
/// collect finished ingest kernels. Returns newly committed rows.
pub async fn advance_all(ws: &Ws, comp: &Comp, kg: &Kaggle) -> Result<Vec<Committed>> {
    let mut out = vec![];
    // A kernel came back public: no stage that pushes a kernel moves until the user answers.
    let private_hold = crate::streaks::open_gate_of(ws, "kernel_private").is_some();
    for m in in_flight(ws)? {
        if private_hold && m.obj.as_ref().map(|o| pushes_kernels(&o.stage)).unwrap_or(false) {
            continue;
        }
        match drive(ws, comp, kg, &m.exp, false).await {
            Ok(Some(c)) => {
                crate::streaks::clear(ws, &obj_scope(&m.exp));
                out.push(c)
            }
            Ok(None) => crate::streaks::clear(ws, &obj_scope(&m.exp)),
            Err(e) => {
                let text = format!("{e:#}");
                println!("  {}: {text}", m.exp);
                ops::event(ws, "objective_advance_error", json!({"exp": m.exp, "error": text}))?;
                if let Err(e2) = obj_error(ws, &m.exp, &text) {
                    println!("  {}: error handling: {e2:#}", m.exp);
                }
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
    // Worker analyses (kaggle_analyze): settle finished or vanished ones even if the worker
    // never asked again, so their Kaggle sessions are released.
    for p in step::pending_latest(ws)?.into_iter().filter(|p| p.mode == "analysis" && p.status == PendingStatus::Pending) {
        let overdue = now() - p.ts > chrono::Duration::from_std(crate::analyze::KERNEL_TIMEOUT).unwrap_or_default() + chrono::Duration::hours(1);
        let settle = |status: PendingStatus, note: &str| step::append_pending_mode_pub(ws, &p.exp, "analysis", &p.kernel_ref, None, status, Some(status == PendingStatus::Done), Some(note.into()));
        match kg.status(&p.kernel_ref).await {
            Ok(s) if s.is_terminal() => settle(PendingStatus::Done, "finished")?,
            Ok(KStatus::Unknown(_)) => {
                kg.gov().release(&p.kernel_ref);
                settle(PendingStatus::Failed, "not found")?;
            }
            _ if overdue => {
                kg.gov().release(&p.kernel_ref);
                settle(PendingStatus::Failed, "past its timeout + 1 h")?;
            }
            _ => {}
        }
    }
    // Audit shard rows whose experiment is no longer in flight: nothing will collect them.
    let flying: Vec<String> = in_flight(ws)?.into_iter().map(|m| m.exp).collect();
    for p in step::pending_latest(ws)?.into_iter().filter(|p| p.mode == "audit" && p.status == PendingStatus::Pending) {
        let owner = p.exp.trim_start_matches("_audit/").split('/').next().unwrap_or("").to_string();
        if !flying.contains(&owner) {
            // Its session stays held until Kaggle reports the kernel finished (the service's
            // reaper polls it): releasing now would let a sixth kernel start (audit #17).
            append_pending(ws, &p.exp, "audit", &p.kernel_ref, p.idea_id.as_deref(), PendingStatus::Failed, Some(false), Some("its experiment is no longer in flight".into()))?;
        }
    }
    // Ingest kernels (one past its kernel timeout + 1 h is given up: it would hold a lane).
    for p in step::pending_latest(ws)?.into_iter().filter(|p| p.mode == "ingest" && p.status == PendingStatus::Pending) {
        let name = p.exp.trim_start_matches("_ingest/").to_string();
        let limit = chrono::Duration::from_std(obj::VERIFY_KERNEL_TIMEOUT).unwrap_or_default() + chrono::Duration::hours(1);
        if now() - p.ts > limit {
            kg.gov().release(&p.kernel_ref);
            obj::fail_ingest(ws, &name, &p.kernel_ref, "no result within the kernel timeout + 1 h")?;
            continue;
        }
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
    fn a_restart_resumes_the_round_instead_of_failing_it() {
        let d = tempfile::tempdir().unwrap();
        let (ws, _comp) = ws_with(d.path());
        let mut meta = ExpMeta { exp: "e0007".into(), obj: Some(ObjMeta { stage: "worker".into(), worker_prompt: Some("TASK".into()), ..Default::default() }), ..Default::default() };
        // Never started: the same prompt again, no session.
        assert_eq!(restart_resume(&ws, "e0007", &mut meta).unwrap().as_deref(), Some("TASK"));
        // Started: the transcript names the session; warm, so it is resumed with the nudge.
        let tr = ws.runs_dir().join("e0007").join("r0");
        std::fs::create_dir_all(&tr).unwrap();
        std::fs::write(tr.join("transcript.jsonl"), "{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"S1\"}\n").unwrap();
        assert_eq!(restart_resume(&ws, "e0007", &mut meta).unwrap().as_deref(), Some(RESTART_NUDGE));
        assert_eq!(meta.obj.as_ref().unwrap().session.as_deref(), Some("S1"));
        // Resumes are bounded: past the cap the experiment fails as before.
        for _ in 2..MAX_RESTART_RESUMES {
            assert!(restart_resume(&ws, "e0007", &mut meta).unwrap().is_some());
        }
        assert!(restart_resume(&ws, "e0007", &mut meta).unwrap().is_none());
    }

    #[tokio::test]
    async fn an_interrupted_push_is_adopted_not_repeated() {
        let d = tempfile::tempdir().unwrap();
        let script = d.path().join("fake-kaggle-adopt");
        // `kernels pull <ref> -p <dir>` writes the code Kaggle holds.
        std::fs::write(&script, "#!/bin/sh\nif [ \"$2\" = pull ]; then printf 'print(1)' > \"$5/k.py\"; exit 0; fi\nexit 1\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let gov: &'static crate::sessions::Governor = Box::leak(Box::new(crate::sessions::Governor::new_in(d.path().join("sessions"), 2, 5)));
        let kg = Kaggle::with_bin("u", script.to_str().unwrap()).with_governor(gov);
        let comp = Comp { competition: "c".into(), ..Default::default() };
        let spec = kjobs::JobSpec { slug: "hk-x-e1-build".into(), title: "t".into(), code: "print(1)".into(), competition_sources: vec![], dataset_sources: vec![], kernel_sources: vec![], model_sources: vec![], accel: kjobs::Accel::Cpu, internet: false, docker_image: None };
        let dir = d.path().join("build");
        assert!(adopt_interrupted(&dir, &kg, &comp, crate::sessions::Kind::Cpu, Duration::from_secs(60)).await.is_none(), "no marker: push normally");
        mark_pushing(&dir, &kg, &spec, &["s1".to_string()]).unwrap();
        let k = adopt_interrupted(&dir, &kg, &comp, crate::sessions::Kind::Cpu, Duration::from_secs(60)).await;
        assert_eq!(k, Some(("u/hk-x-e1-build".to_string(), vec!["s1".to_string()])), "adopted with the salt ids it was pushed with");
        assert_eq!(gov.in_use(), (0, 1), "the adopted kernel's session is held");
        assert!(!dir.join("pushing.json").exists());
        // Different code on Kaggle: not ours, the marker goes and a normal push follows.
        let other = kjobs::JobSpec { code: "print(2)".into(), ..spec };
        mark_pushing(&dir, &kg, &other, &[]).unwrap();
        assert!(adopt_interrupted(&dir, &kg, &comp, crate::sessions::Kind::Cpu, Duration::from_secs(60)).await.is_none());
        assert!(!dir.join("pushing.json").exists());
    }

    /// A fake kaggle CLI for the public tracker: `kernels list` from fx/list.json, public pulls
    /// write a notebook (a GPL one is refused by the licence gate), pushes are recorded, status
    /// from fx/status.
    fn tracker_cli(dir: &Path) -> Kaggle {
        let fx = dir.join("fx");
        std::fs::create_dir_all(&fx).unwrap();
        let script = dir.join("fake-kaggle-pt");
        std::fs::write(&script, format!(r##"#!/bin/sh
F={fx}
echo "$*" >> "$F/calls"
case "$1 $2" in
"kernels list") cat "$F/list.json" ;;
"kernels pull")
  d=""; prev=""; for a in "$@"; do [ "$prev" = "-p" ] && d="$a"; prev="$a"; done
  case "$3" in
  u/*) echo '{{"is_private": true}}' > "$d/kernel-metadata.json" ;;
  gpl/*) echo "# Licensed under the GPL" > "$d/nb.py"; echo '{{"id": "'$3'"}}' > "$d/kernel-metadata.json" ;;
  *) echo "print('public $3')" > "$d/nb.py"; echo '{{"id": "'$3'"}}' > "$d/kernel-metadata.json" ;;
  esac ;;
"kernels push")
  s=$(python3 -c "import json,sys;print(json.load(open(sys.argv[1]))['id'].split('/')[1])" "$4/kernel-metadata.json")
  echo "$s" >> "$F/pushes"; cp "$4/kernel-metadata.json" "$F/meta-$s.json"
  echo "Kernel version 1 successfully pushed." ;;
"kernels status") echo "$3 has status \"KernelWorkerStatus.$(cat "$F/status" 2>/dev/null || echo RUNNING)\"" ;;
*) echo "unexpected: $*" >&2; exit 1 ;;
esac
"##, fx = fx.display())).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let gov: &'static crate::sessions::Governor = Box::leak(Box::new(crate::sessions::Governor::new_in(dir.join("sessions"), 2, 4)));
        Kaggle::with_bin("u", script.to_str().unwrap()).with_governor(gov)
    }

    /// The public tracker end to end on a fake CLI: titles that claim to beat us go to ONE
    /// private ingest kernel with salts and no local script, each source gets a pending row, a
    /// GPL notebook is refused for good; while that kernel is in flight the next pass defers; a
    /// vanished kernel fails its rows, which are retried later; no free Kaggle session defers
    /// instead of waiting.
    #[tokio::test]
    async fn public_tracker_ingests_claims_and_never_waits() {
        use crate::public_track::{latest, Outcome};
        let d = tempfile::tempdir().unwrap();
        let (ws, comp) = fake_ws(d.path());
        let kg = tracker_cli(d.path());
        let rows = json!([
            {"ref": "p/best", "author": "p", "title": "QCC 1.50 best", "lastRunTime": "2026-11-30 03:14:00"},
            {"ref": "q/next", "author": "q", "title": "VQCC 1.40", "lastRunTime": "2026-11-30 02:57:00"},
            {"ref": "gpl/nb", "author": "g", "title": "fork 1.45", "lastRunTime": "2026-11-30 01:00:00"},
            {"ref": "r/low", "author": "r", "title": "baseline 0.50", "lastRunTime": "2026-11-29 01:00:00"},
            {"ref": "s/eda", "author": "s", "title": "EDA and plots", "lastRunTime": "2026-11-29 01:00:00"}
        ]);
        std::fs::write(d.path().join("fx/list.json"), rows.to_string()).unwrap();
        // Ours is 1.0 (no champions): claims 1.40–1.50 beat it; 0.50 is out of band.
        crate::public_track::pass(&ws, &comp, &kg).await.unwrap();
        let pushes = std::fs::read_to_string(d.path().join("fx/pushes")).unwrap();
        assert_eq!(pushes.lines().count(), 3, "one ingest kernel per task (a, b, c): {pushes}");
        for slug in pushes.lines() {
            assert!(slug.starts_with("hk-gq-ing-"), "{slug}");
            let meta: Value = store::load_json(&d.path().join(format!("fx/meta-{slug}.json"))).unwrap();
            assert_eq!(meta["is_private"], json!(true));
            let ks = meta["kernel_sources"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect::<Vec<_>>();
            assert!(ks.contains(&"p/best".to_string()) && ks.contains(&"q/next".to_string()) && !ks.iter().any(|k| k.starts_with("gpl/") || k == "r/low"), "{ks:?}");
        }
        for job in std::fs::read_dir(ws.jobs_dir().join("_ingest")).unwrap() {
            assert!(!job.unwrap().path().join("build/main.py").exists(), "the salted script is not kept");
        }
        let t = latest(&ws).unwrap();
        let kt = |r: &str, v: &str, task: &str| crate::public_track::key_t(r, Some(v), Some(task));
        let best = t.get(&kt("p/best", "2026-11-30 03:14:00", "a")).unwrap();
        assert_eq!((best.outcome, best.attempts, best.claim), (Outcome::Pending, 1, Some(1.5)));
        assert!(t.get(&kt("p/best", "2026-11-30 03:14:00", "c")).is_some(), "a row per task");
        assert_eq!(t.get(&kt("gpl/nb", "2026-11-30 01:00:00", "a")).unwrap().outcome, Outcome::Refused);
        assert!(!t.keys().any(|k| k.starts_with("r/low") || k.starts_with("s/eda")));
        let st = obj::load_state(&ws).unwrap();
        assert_eq!(st.public_best, Some((1.5, "p/best".to_string())));
        assert!(obj::goal_block(&ws, &comp).unwrap().contains("Public best claim 1.5 (p/best) vs ours 1.00000"));
        // Three ingests in flight: the next pass waits.
        let force = |ws: &Ws| {
            let mut st = obj::load_state(ws).unwrap();
            st.public_next = None;
            obj::save_state(ws, &st).unwrap();
        };
        force(&ws);
        std::fs::write(d.path().join("fx/list.json"), json!([{"ref": "t/new", "author": "t", "title": "1.30", "lastRunTime": "2026-11-30 04:00:00"}]).to_string()).unwrap();
        crate::public_track::pass(&ws, &comp, &kg).await.unwrap();
        assert_eq!(std::fs::read_to_string(d.path().join("fx/pushes")).unwrap().lines().count(), 3, "no fourth ingest");
        let ev: Vec<Event> = crate::events::read_all(&ws);
        let last = ev.iter().rev().find(|e| e.kind == "public_frontier").unwrap();
        assert!(last.data["deferred"].as_str().unwrap().contains("in flight"), "{}", last.data);
        assert_eq!(obj::load_state(&ws).unwrap().public_defers, 1);
        // The kernel vanished: its pending row and its sources become Failed (a lane is freed).
        std::fs::write(d.path().join("fx/status"), "UNKNOWN_THING").unwrap();
        advance_all(&ws, &comp, &kg).await.unwrap();
        assert!(!step::pending_latest(&ws).unwrap().iter().any(|p| p.mode == "ingest" && p.status == PendingStatus::Pending));
        let t = latest(&ws).unwrap();
        for task in ["a", "b", "c"] {
            assert_eq!(t.get(&kt("p/best", "2026-11-30 03:14:00", task)).unwrap().outcome, Outcome::Failed);
        }
        assert_eq!(t.get(&kt("gpl/nb", "2026-11-30 01:00:00", "a")).unwrap().outcome, Outcome::Refused, "a refusal stays");
        // No free Kaggle session: the pass defers instead of waiting.
        assert_eq!(kg.gov().in_use(), (0, 0), "the vanished kernel's session was released");
        let mut i = 0;
        while let Some(sess) = kg.gov().try_acquire(crate::sessions::Kind::Cpu, "x").unwrap() {
            kg.gov().hold(&format!("u/other-{i}"), sess, Duration::from_secs(3600));
            i += 1;
        }
        assert_eq!(i, 4);
        force(&ws);
        crate::public_track::pass(&ws, &comp, &kg).await.unwrap();
        assert_eq!(std::fs::read_to_string(d.path().join("fx/pushes")).unwrap().lines().count(), 3, "nothing new pushed");
        let ev: Vec<Event> = crate::events::read_all(&ws);
        let last = ev.iter().rev().find(|e| e.kind == "public_frontier").unwrap();
        assert!(last.data["deferred"].as_str().unwrap().contains("free Kaggle"), "{}", last.data);
    }

    /// Per-source outcomes of a collected ingest kernel.
    #[test]
    fn ingest_outcomes_per_source() {
        use crate::public_track::Outcome;
        let r = |id: &str, task: &str, sha: &str, err: Option<&str>| obj::CandResult { id: id.into(), task: task.into(), ok: err.is_none(), error: err.map(String::from), sha256: Some(sha.into()), ..Default::default() };
        let pubman = json!({"sources": {"p1": {"manifest": {}}, "p2": {"manifest": {}}, "p3": {"error": "output not attached"}, "p4": {"manifest": {}}}});
        let results = vec![r("p1:a", "a", "s1", None), r("p1:b", "b", "s2", None), r("p2:a", "a", "s3", Some("smoke failed"))];
        let promoted = vec![("b".to_string(), "s2".to_string(), "x".to_string())];
        let o = obj::source_outcomes(&["p1".into(), "p2".into(), "p3".into(), "p4".into()], &pubman, &results, &promoted);
        assert_eq!(o["p1"].0, Outcome::Banked);
        assert!(o["p1"].1.contains("b"));
        assert_eq!(o["p2"].0, Outcome::NoGain);
        assert!(o["p2"].1.contains("1 failed verification"));
        assert_eq!(o["p3"].0, Outcome::NoOutput);
        assert_eq!(o["p4"].0, Outcome::NoGain, "every task already known");
    }

    /// A worker that fails in a debug round closes its idea (it ran again and again before
    /// 0.1.5: reconcile took the Running idea for one a restart had cut off); a worker cut off by
    /// a shutdown is requeued, and a scored row closes as before.
    #[test]
    fn worker_failure_closes_the_idea_unless_the_harness_stopped() {
        let d = tempfile::tempdir().unwrap();
        let (ws, _comp) = ws_with(&d.path().join("ws"));
        let a = crate::ideas::add(&ws, IdeaDraft { text: "dqi: idea a about the decoder".into(), mechanism: "the decoder spends most of its Toffolis here".into(), test: "cost drops by at least one percent".into(), ..Default::default() }, IdeaSource::Strategist).unwrap().unwrap();
        let b = crate::ideas::add(&ws, IdeaDraft { text: "dfthcsos: idea b about the loaders".into(), mechanism: "the decoder spends most of its Toffolis here".into(), test: "cost drops by at least one percent".into(), ..Default::default() }, IdeaSource::Strategist).unwrap().unwrap();
        for i in [&a, &b] {
            crate::ideas::set_status(&ws, &i.id, IdeaStatus::Running, Some("e0001"), None).unwrap();
        }
        let row = |exp: &str| step::base_row_pub(&ExpMeta { exp: exp.into(), ..Default::default() }, ExpStatus::WorkerFailed, None);
        close_idea_with(&ws, Some(&a.id), &row("e0001"), false).unwrap();
        close_idea_with(&ws, Some(&b.id), &row("e0002"), true).unwrap();
        assert_eq!(crate::ideas::get(&ws, &a.id).unwrap().unwrap().status, IdeaStatus::Done);
        let bi = crate::ideas::get(&ws, &b.id).unwrap().unwrap();
        assert_eq!(bi.status, IdeaStatus::Queued);
        assert!(bi.reason.unwrap_or_default().contains("harness shutdown"));
    }

    /// Background worker rounds (docs/speed-2.md B), the stage machine without a real worker:
    /// a "worker" stage with no live task was cut off by a restart (committed, idea requeued);
    /// "worker_done" with a failure row commits it; "worker_done" after a no-change with the
    /// same code finishes as no change without a build; the stages hold a build lane.
    #[tokio::test]
    async fn background_worker_stages_finish_without_blocking_the_tick() {
        let d = tempfile::tempdir().unwrap();
        let (ws, comp) = fake_ws(d.path());
        let kg = crate::carrier::tests::test_kaggle(d.path());
        let mk = |exp: &str, stage: &str, f: &dyn Fn(&mut ObjMeta)| {
            std::fs::create_dir_all(ws.exp_dir(exp)).unwrap();
            std::fs::write(ws.exp_dir(exp).join("solution.py"), "def build(out_dir, tasks=None):\n    pass\n").unwrap();
            let mut o = ObjMeta { task: "a".into(), stage: stage.into(), build_kref: Some(format!("u/hk-gq-{exp}-build")), ..Default::default() };
            f(&mut o);
            step::save_meta_pub(&ws, &ExpMeta { exp: exp.into(), idea: "x".into(), obj: Some(o), ..Default::default() }).unwrap();
        };
        let sol_sha = store::sha256_hex(b"def build(out_dir, tasks=None):\n    pass\n");
        // e0001: cut off while its idea runs on it (requeued); e0009: a stale "worker" stage
        // whose idea was done through a later experiment (left alone).
        let live = crate::ideas::add(&ws, IdeaDraft { text: "dqi: a live idea on the decoder".into(), mechanism: "the decoder spends most of its Toffolis".into(), test: "cost drops one percent".into(), ..Default::default() }, IdeaSource::Strategist).unwrap().unwrap();
        let old = crate::ideas::add(&ws, IdeaDraft { text: "dfthcsos: an old idea on the loaders".into(), mechanism: "the loaders dominate the Toffoli count".into(), test: "cost drops one percent".into(), ..Default::default() }, IdeaSource::Strategist).unwrap().unwrap();
        crate::ideas::set_status(&ws, &live.id, IdeaStatus::Running, Some("e0001"), None).unwrap();
        crate::ideas::set_status(&ws, &old.id, IdeaStatus::Done, Some("e0010"), Some("Scored")).unwrap();
        mk("e0001", "worker", &|_| {});
        mk("e0009", "worker", &|_| {});
        for (e, id) in [("e0001", &live.id), ("e0009", &old.id)] {
            let mut m = step::load_meta(&ws, e).unwrap();
            m.idea_id = Some(id.clone());
            step::save_meta_pub(&ws, &m).unwrap();
        }
        mk("e0002", "worker_done", &|o| o.worker_failed = Some(serde_json::to_value(step::base_row_pub(&ExpMeta { exp: "e0002".into(), ..Default::default() }, ExpStatus::WorkerFailed, Some("gave up".into()))).unwrap()));
        mk("e0003", "worker_done", &|o| {
            o.worker_ctx = Some(json!({"kind": "no_change", "msg": "only banked bytes"}));
            o.solution_sha = Some(sol_sha.clone());
        });
        mk("e0004", "worker_pending", &|o| o.worker_ctx = Some(json!({"kind": "dispatch"})));
        // e0011: a round ended by the usage limit: the idea is requeued, no ledger row.
        let usage = crate::ideas::add(&ws, IdeaDraft { text: "invsqrt: an idea cut by the usage limit".into(), mechanism: "the Newton step dominates the Toffolis".into(), test: "cost drops one percent".into(), ..Default::default() }, IdeaSource::Strategist).unwrap().unwrap();
        crate::ideas::set_status(&ws, &usage.id, IdeaStatus::Running, Some("e0011"), None).unwrap();
        mk("e0011", "requeue", &|o| o.worker_ctx = Some(json!({"kind": "requeue", "why": "stopped by the Claude usage limit"})));
        let mut m = step::load_meta(&ws, "e0011").unwrap();
        m.idea_id = Some(usage.id.clone());
        step::save_meta_pub(&ws, &m).unwrap();
        assert!(drive(&ws, &comp, &kg, "e0011", false).await.unwrap().is_none(), "no ledger row");
        assert_eq!(crate::ideas::get(&ws, &usage.id).unwrap().unwrap().status, IdeaStatus::Queued);
        assert!(!step::ledger_has(&ws, "e0011").unwrap());
        assert!(is_requeue_error(&anyhow::anyhow!("e0001: stopped by the Claude usage limit (x); the idea is requeued")) && is_requeue_error(&anyhow::anyhow!("e0001: paused: you needed the memory")));
        assert_eq!(builds_in_flight(&ws).unwrap(), 5, "every worker stage holds a build lane");
        drive(&ws, &comp, &kg, "e0009", false).await.unwrap().expect("stale round committed");
        assert_eq!(crate::ideas::get(&ws, &old.id).unwrap().unwrap().status, IdeaStatus::Done, "a done idea is not requeued");
        let c1 = drive(&ws, &comp, &kg, "e0001", false).await.unwrap().expect("interrupted round committed");
        assert_eq!(c1.row.status, ExpStatus::WorkerFailed);
        assert_eq!(crate::ideas::get(&ws, &live.id).unwrap().unwrap().status, IdeaStatus::Queued, "the live idea is requeued");
        let c2 = drive(&ws, &comp, &kg, "e0002", false).await.unwrap().expect("failure committed");
        assert_eq!(c2.row.status, ExpStatus::WorkerFailed);
        let c3 = drive(&ws, &comp, &kg, "e0003", false).await.unwrap().expect("no change, no second build");
        assert_eq!(step::load_meta(&ws, "e0003").unwrap().obj.unwrap().stage, "done");
        assert!(c3.appended);
        assert!(crate::events::read_all::<Event>(&ws).iter().any(|e| e.kind == "build_skipped_same_code"));
        assert!(!d.path().join("fx/pushes").exists() || !std::fs::read_to_string(d.path().join("fx/pushes")).unwrap().contains("e0003"), "no build pushed for e0003");
    }

    /// A sharded audit end to end on the fake Kaggle CLI: phase 1 (no salts) leaves the
    /// candidate pending; 2 shard kernels of 4 salts each are pushed (their scripts not kept);
    /// shard results carrying the salts they were given are merged and the candidate is promoted
    /// exactly as an in-kernel audit would be (8/8 salts, worst = the max cost).
    #[tokio::test]
    async fn sharded_audit_runs_end_to_end() {
        let d = tempfile::tempdir().unwrap();
        let (ws, mut comp) = ws_with(&d.path().join("ws"));
        std::fs::create_dir_all(obj::evaluator_dir(&ws)).unwrap();
        std::fs::write(obj::evaluator_path(&ws), FAKE_EV).unwrap();
        {
            let o = comp.objective.as_mut().unwrap();
            o.evaluator_sha = kernel::sha256_hex(FAKE_EV);
            o.audit_shards = 2;
            o.verify_lanes = 2;
            o.desktop_tasks.clear();
        }
        store::save_json(&ws.comp_json(), &comp).unwrap();
        let z = d.path().join("a.zip");
        py_zip(&z, "a.txt", "40");
        let zbytes = std::fs::read(&z).unwrap();
        let sha = task_sha("a.txt", "40");
        let man = d.path().join("manifest.json");
        std::fs::write(&man, json!({"exp": "e0001", "kind": "build", "candidates": [{"cand": "c0", "task": "a", "sha256": sha, "zip": "a-c0.zip",
            "zip_sha256": store::sha256_hex(&zbytes), "zip_bytes": zbytes.len(), "files": ["a.txt"], "bytes": 2, "proxy_cost": 39.0}]}).to_string()).unwrap();
        let ok = json!({"exp": "e0001", "mode": "build", "ok": true, "error": null, "holdout_score": null, "pred_hash": "p", "n_holdout": null, "n_test": null, "runtime_s": 3.0, "kit_sha": "k"});
        fake_kernel(d.path(), "hk-gq-e0001-build", "COMPLETE", Some(&ok), &[("hk_artifacts/a-c0.zip", &z), ("hk_artifacts/manifest.json", &man)]);
        let kg = test_kaggle(d.path());
        std::fs::create_dir_all(ws.exp_dir("e0001")).unwrap();
        std::fs::write(ws.exp_dir("e0001").join("solution.py"), "def build(o, t=None):\n    pass\n").unwrap();
        step::save_meta_pub(&ws, &ExpMeta { exp: "e0001".into(), idea: "x".into(), obj: Some(ObjMeta { task: "a".into(), stage: "build".into(), build_kref: Some("u/hk-gq-e0001-build".into()), ..Default::default() }), ..Default::default() }).unwrap();
        append_pending(&ws, "e0001", "build", "u/hk-gq-e0001-build", None, PendingStatus::Pending, None, None).unwrap();
        // Build collected, phase-1 verify pushed: its plan carries no salt and defers the audit.
        assert!(drive(&ws, &comp, &kg, "e0001", false).await.unwrap().is_none());
        let pushes = std::fs::read_to_string(d.path().join("fx/pushes")).unwrap();
        assert_eq!(pushes.trim(), "hk-gq-e0001-verify");
        // Phase 1 finishes: smoke + full done, the audit pending.
        let p1 = json!({"exp": "e0001", "mode": "verify", "ok": true, "error": null, "holdout_score": null, "pred_hash": null, "n_holdout": null, "n_test": null, "runtime_s": 9.0, "kit_sha": "k", "data_sha": "d1",
            "components": {"results": [{"id": "c0:a", "task": "a", "ok": true, "level": "full", "sha256": sha, "cost_smoke": 60.0, "cost_score": 40.0, "salts_passed": 0, "salts_total": 0, "pending_audit": true}], "reference_smoke": {}, "skipped": []}});
        fake_kernel(d.path(), "hk-gq-e0001-verify", "COMPLETE", Some(&p1), &[]);
        assert!(drive(&ws, &comp, &kg, "e0001", false).await.unwrap().is_none(), "shards pushed, not finished");
        let pushes = std::fs::read_to_string(d.path().join("fx/pushes")).unwrap();
        assert!(pushes.contains("hk-gq-e0001-audit-a-0") && pushes.contains("hk-gq-e0001-audit-a-1"), "{pushes}");
        assert!(!ws.jobs_dir().join("e0001/kaudit-a-0/push/main.py").exists(), "no salted script kept");
        let run = step::load_meta(&ws, "e0001").unwrap().obj.unwrap().audits["a"].clone();
        assert_eq!(run.shards.iter().map(|s| (s.n, s.salt_ids.len())).collect::<Vec<_>>(), vec![(4, 4), (4, 4)]);
        assert!(!std::fs::read_to_string(ws.jobs_dir().join("e0001/meta.json")).unwrap().contains("\"salt\""), "salt values never in meta");
        // Shards finish, each reporting the salts it was given.
        for (i, sh) in run.shards.iter().enumerate() {
            let audit: Vec<Value> = sh.salt_ids.iter().enumerate().map(|(k, id)| json!({"id": id, "cost": 40.0 + (i * 4 + k) as f64 * 0.1, "error": null})).collect();
            let r = json!({"exp": "e0001", "mode": "verify", "ok": true, "error": null, "holdout_score": null, "pred_hash": null, "n_holdout": null, "n_test": null, "runtime_s": 9.0, "kit_sha": "k", "data_sha": "d1",
                "components": {"results": [{"id": "c0:a", "task": "a", "ok": true, "level": "audit_shard", "sha256": sha, "audit": audit, "salts_passed": 4, "salts_total": 4}], "reference_smoke": {}, "skipped": []}});
            fake_kernel(d.path(), &format!("hk-gq-e0001-audit-a-{i}"), "COMPLETE", Some(&r), &[]);
        }
        let c = drive(&ws, &comp, &kg, "e0001", false).await.unwrap().expect("finished after the shards");
        assert_eq!(c.row.status, ExpStatus::Scored);
        assert!(c.row.champion, "{:?}", c.row);
        let champ = obj::champion(&ws, "a").unwrap().unwrap();
        assert_eq!((champ.salts_passed, champ.salts_total), (8, 8));
        assert!((champ.cost_audit_worst.unwrap() - 40.7).abs() < 1e-9, "{:?}", champ.cost_audit_worst);
        assert!(!step::pending_latest(&ws).unwrap().iter().any(|p| p.mode == "audit" && p.status == PendingStatus::Pending));
    }

    /// The family table counts runs, no gains, refutations, blocks and promotions per family.
    #[test]
    fn family_table_counts_outcomes() {
        let row = |idea: &str, st: ExpStatus, fail: Option<&str>, champ: bool| {
            let mut r = step::base_row_pub(&ExpMeta { exp: "e1".into(), idea: idea.into(), ..Default::default() }, st, fail.map(String::from));
            r.champion = champ;
            r
        };
        let rows = vec![
            row("dfthcsos: value-interval don't-cares for loaders", ExpStatus::WorkerFailed, Some("refuted: no slack"), false),
            row("dfthcsos: value-interval don't-cares again", ExpStatus::Scored, None, false),
            row("dqi: failure-budgeted decoder", ExpStatus::WorkerFailed, Some("blocked: champion not visible"), false),
        ];
        let mut refs = std::collections::BTreeMap::new();
        refs.insert("e1".to_string(), 1u32);
        let rows: Vec<LedgerRow> = rows.into_iter().enumerate().map(|(i, mut r)| { r.exp = if i == 0 { "e1".into() } else { format!("e{}", i + 10) }; r }).collect();
        let t = obj::family_table(&rows, &refs, 8);
        assert!(t.contains("dfthcsos: value-interval don't-cares: 2 runs, 1 no gain, 1 refuted, 0 blocked, 0 promoted"), "{t}");
        assert!(t.contains("dqi: failure-budgeted decoder: 1 runs, 0 no gain, 0 refuted, 1 blocked"), "{t}");
        assert!(pivot_message("Recorded as a dead end (t0001): x.", 1).contains(&format!("pivot 1 of {MAX_PIVOTS}")));
    }

    /// Sharded audits (docs/speed-2.md): salts split evenly; the merge follows the kit's audit
    /// loop (planned total, spread over full + passed costs, worst only when all passed, a
    /// failed shard's salts as errors); finalize gives non-audited candidates a gate and copies
    /// follow their original.
    #[test]
    fn sharded_audit_split_merge_and_finalize() {
        assert_eq!(split_salts(8, 2), vec![4, 4]);
        assert_eq!(split_salts(8, 3), vec![3, 3, 2]);
        assert_eq!(split_salts(8, 20), vec![1; 8]);
        let p1r = obj::CandResult { id: "c0:a".into(), task: "a".into(), ok: true, cost_score: Some(100.0), sha256: Some("s".into()), pending_audit: true, level: Some("full".into()), ..Default::default() };
        let ok = |id: &str, c: f64| json!({"id": id, "cost": c, "error": Value::Null});
        let shards = vec![
            AuditShard { n: 2, salt_ids: vec!["x1".into(), "x2".into()], result: Some(vec![ok("x1", 101.0), ok("x2", 99.0)]), ..Default::default() },
            AuditShard { n: 2, salt_ids: vec!["x3".into(), "x4".into()], result: Some(vec![ok("x3", 102.0), ok("x4", 100.5)]), ..Default::default() },
        ];
        let m = obj::merge_audit(&p1r, &shards);
        assert_eq!((m.salts_passed, m.salts_total, m.level.as_deref(), m.pending_audit), (4, 4, Some("audit"), false));
        assert_eq!(m.cost_audit_worst, Some(102.0));
        assert!((m.spread.unwrap() - (102.0 - 99.0) / 99.0).abs() < 1e-12);
        // A shard that failed twice: its salts count as errors; no worst cost.
        let bad = vec![shards[0].clone(), AuditShard { n: 2, salt_ids: vec!["x3".into(), "x4".into()], failed: Some("kernel error".into()), ..Default::default() }];
        let m2 = obj::merge_audit(&p1r, &bad);
        assert_eq!((m2.salts_passed, m2.salts_total, m2.cost_audit_worst), (2, 4, None));
        assert!(m2.audit.iter().filter(|a| a["error"].as_str().unwrap_or("").contains("kernel error")).count() == 2);
        assert!((m2.spread.unwrap() - (101.0 - 99.0) / 99.0).abs() < 1e-12, "spread over full + passed only");
        // Finalize: c0 passed; c1 pending but cheaper-than-champion loser; c2 a copy of c0.
        let p1 = VerifyDoc { ok: true, results: vec![
            p1r.clone(),
            obj::CandResult { id: "c1:a".into(), task: "a".into(), ok: true, cost_score: Some(100.2), pending_audit: true, ..Default::default() },
            obj::CandResult { id: "p9:a".into(), task: "a".into(), ok: true, cost_score: Some(100.0), pending_audit: true, same_as: Some("c0:a".into()), ..Default::default() },
        ], ..Default::default() };
        let mut audits = std::collections::BTreeMap::new();
        audits.insert("a".to_string(), AuditRun { cand: "c0:a".into(), merged: Some(serde_json::to_value(&m).unwrap()), passed: true, done: true, ..Default::default() });
        let d = finalize_audits(&p1, &audits);
        assert_eq!(d.results[0].salts_passed, 4);
        assert!(d.results[1].gate.as_deref().unwrap().contains("not audited: c0:a is cheaper"));
        assert!(!d.results.iter().any(|r| r.pending_audit), "nothing stays pending");
        assert_eq!((d.results[2].id.as_str(), d.results[2].salts_passed, d.results[2].same_as.as_deref()), ("p9:a", 4, Some("c0:a")));
    }

    /// A verify retry fills the one Kaggle job (the 0.1.3 bug appended a new job, left the first
    /// without a kernel and re-pushed the verify on every pass: 47 pushes for e0014).
    #[test]
    fn verify_retry_fills_the_existing_job() {
        let t = now();
        let mut o = ObjMeta::default();
        set_kaggle_verify(&mut o, "u/k".into(), vec!["s1".into()], t);
        assert_eq!(o.verify.len(), 1);
        // The retry path: count the attempt, clear the ref.
        let j = o.verify.iter_mut().find(|v| v.kind == "kaggle").unwrap();
        j.attempts += 1;
        j.kernel_ref = None;
        set_kaggle_verify(&mut o, "u/k".into(), vec!["s2".into()], t);
        assert_eq!(o.verify.len(), 1, "no second job");
        let j = o.verify.iter().find(|v| v.kind == "kaggle").unwrap();
        assert_eq!((j.kernel_ref.as_deref(), j.attempts, j.salt_ids.clone()), (Some("u/k"), 1, vec!["s2".to_string()]), "the next pass sees the new kernel; the attempt cap still counts");
        // A desktop job before it is left alone.
        let mut o = ObjMeta { verify: vec![VerifyJob { kind: "desktop".into(), ..Default::default() }], ..Default::default() };
        set_kaggle_verify(&mut o, "u/k".into(), vec![], t);
        assert_eq!(o.verify.iter().map(|v| v.kind.as_str()).collect::<Vec<_>>(), ["desktop", "kaggle"]);
    }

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

    /// Fake kaggle CLI routed by kernel slug: `fx/<slug>/STATUS` is the kernel status (RUNNING
    /// when absent), `fx/<slug>/out/` its output; pushes are recorded in `fx/pushes` (their
    /// metadata in `fx/meta-<slug>.json`), outputs fetched in `fx/outputs`.
    fn fake_cli(dir: &Path) -> std::path::PathBuf {
        let fx = dir.join("fx");
        std::fs::create_dir_all(&fx).unwrap();
        let script = dir.join("fake-kaggle");
        std::fs::write(
            &script,
            format!(
                r#"#!/bin/sh
F={fx}
slug() {{ echo "$1" | sed 's|.*/||'; }}
case "$1 $2" in
"kernels status")
  s=$(slug "$3"); st=$(cat "$F/$s/STATUS" 2>/dev/null || echo RUNNING)
  echo "$3 has status \"KernelWorkerStatus.$st\"" ;;
"kernels output")
  echo "$3" >> "$F/outputs"; s=$(slug "$3")
  if [ -d "$F/$s/out" ]; then cp -r "$F/$s/out/." "$5"/; fi ;;
"kernels push")
  s=$(python3 -c "import json,sys;print(json.load(open(sys.argv[1]))['id'].split('/')[1])" "$4/kernel-metadata.json")
  echo "$s" >> "$F/pushes"; cp "$4/kernel-metadata.json" "$F/meta-$s.json"
  echo "Kernel version 1 successfully pushed." ;;
"kernels pull") echo '{{"is_private": true}}' > "$6/kernel-metadata.json" ;;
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

    /// A kernel's finished state for the fake CLI: status, an HK_RESULT log, extra output files.
    fn fake_kernel(dir: &Path, slug: &str, status: &str, result: Option<&Value>, files: &[(&str, &Path)]) {
        let k = dir.join("fx").join(slug);
        std::fs::create_dir_all(k.join("out")).unwrap();
        std::fs::write(k.join("STATUS"), status).unwrap();
        if let Some(r) = result {
            std::fs::write(k.join("out").join(format!("{slug}.log")), json!([{"stream_name": "stdout", "time": 1.0, "data": format!("HK_RESULT {r}\n")}]).to_string()).unwrap();
        }
        for (rel, src) in files {
            let d = k.join("out").join(rel);
            std::fs::create_dir_all(d.parent().unwrap()).unwrap();
            std::fs::copy(src, d).unwrap();
        }
    }

    fn test_kaggle(dir: &Path) -> Kaggle {
        let gov: &'static crate::sessions::Governor = Box::leak(Box::new(crate::sessions::Governor::new_in(dir.join("sessions"), 2, 4)));
        Kaggle::with_bin("u", fake_cli(dir).to_str().unwrap()).with_governor(gov)
    }

    /// The verify kernel's HK_RESULT for one audited candidate.
    fn verify_result(exp: &str, id: &str, task: &str, sha: &str, cost: f64) -> Value {
        json!({"exp": exp, "mode": "verify", "ok": true, "error": null, "holdout_score": null, "pred_hash": null, "n_holdout": null, "n_test": null, "runtime_s": 9.0, "kit_sha": "k", "data_sha": "d1",
            "components": {"results": [{"id": id, "task": task, "ok": true, "level": "audit", "sha256": sha, "cost_smoke": cost * 1.5, "cost_score": cost, "salts_passed": 8, "salts_total": 8, "cost_audit_worst": cost, "spread": 0.0}], "reference_smoke": {}, "skipped": []}})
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

    fn fake_ws(d: &Path) -> (Ws, Comp) {
        let (ws, mut comp) = ws_with(&d.join("ws"));
        std::fs::create_dir_all(obj::evaluator_dir(&ws)).unwrap();
        std::fs::write(obj::evaluator_path(&ws), FAKE_EV).unwrap();
        comp.objective.as_mut().unwrap().evaluator_sha = kernel::sha256_hex(FAKE_EV);
        store::save_json(&ws.comp_json(), &comp).unwrap();
        std::env::set_var("HK_OBJ_PY", "python3");
        (ws, comp)
    }

    /// Local champion views: built from an existing local zip only, sha-checked by the tool,
    /// `champion.json` without salts; a mismatching zip, the reference and a too-large artifact
    /// give no view and a why; a cached view is not re-extracted; GC keeps running bases.
    #[tokio::test]
    async fn install_champion_views_copies_and_checks_sha() {
        let d = tempfile::tempdir().unwrap();
        let (ws, comp) = fake_ws(d.path());
        let salts = obj::fresh_salts(&ws, 8, "t").unwrap();
        let a1 = bank_local(&ws, d.path(), "a", "50");
        obj::promote(&ws, &a1, "t").unwrap();
        // b: the bank's sha differs from the local zip's bytes.
        let mut b1 = bank_local(&ws, d.path(), "b", "500");
        b1.sha256 = "f".repeat(64);
        obj::bank_add(&ws, &b1).unwrap();
        obj::promote(&ws, &b1, "t").unwrap();
        let m = obj::install_champion_views(&ws, &comp).await.unwrap();
        let dir = std::path::PathBuf::from(m["a"]["dir"].as_str().unwrap());
        assert_eq!(dir, obj::champion_view_dir(&ws).join("a").join(obj::short(&a1.sha256)));
        assert!(!dir.starts_with(ws.work_dir()), "outside work/");
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "50");
        let cj = std::fs::read_to_string(dir.join("champion.json")).unwrap();
        let v: Value = serde_json::from_str(&cj).unwrap();
        assert_eq!((v["sha256"].as_str(), v["files"].clone()), (Some(a1.sha256.as_str()), json!(["a.txt"])));
        assert!(!cj.contains("salt"), "{cj}");
        for s in &salts {
            assert!(!cj.contains(&s.salt) && !cj.contains(&s.id));
        }
        assert!(m["b"]["dir"].is_null() && m["b"]["why"].as_str().unwrap().contains("does not match the bank"), "{}", m["b"]);
        assert!(crate::events::read_all::<Event>(&ws).iter().any(|e| e.kind == "champion_view_mismatch"));
        assert!(m["c"]["why"].as_str().unwrap().contains("reference is champion"));
        // Cached per sha: the zip is not needed again, the files are not rewritten.
        let t0 = std::fs::metadata(dir.join("a.txt")).unwrap().modified().unwrap();
        std::fs::remove_file(&a1.path).unwrap();
        let m = obj::install_champion_views(&ws, &comp).await.unwrap();
        assert_eq!(m["a"]["dir"].as_str(), Some(dir.to_str().unwrap()));
        assert_eq!(std::fs::metadata(dir.join("a.txt")).unwrap().modified().unwrap(), t0);
        // Over the local cap: no view (the kernel path is unaffected).
        let mut b2 = bank_local(&ws, d.path(), "b", "400");
        b2.bytes = 200 * 1024 * 1024;
        obj::bank_add(&ws, &b2).unwrap();
        obj::promote(&ws, &b2, "t").unwrap();
        // A new a champion while e0009 still runs on the old one: both views stay; once e0009
        // is done the old one goes.
        step::save_meta_pub(&ws, &ExpMeta { exp: "e0009".into(), obj: Some(ObjMeta { task: "a".into(), stage: "build".into(), champion_base: Some(json!({"task": "a", "sha256": a1.sha256})), ..Default::default() }), ..Default::default() }).unwrap();
        let a2 = bank_local(&ws, d.path(), "a", "45");
        obj::promote(&ws, &a2, "t").unwrap();
        let m = obj::install_champion_views(&ws, &comp).await.unwrap();
        assert!(m["b"]["why"].as_str().unwrap().contains("over the local view cap"), "{}", m["b"]);
        assert!(dir.exists(), "the running experiment's base stays");
        assert!(Path::new(m["a"]["dir"].as_str().unwrap()).join("a.txt").exists());
        let mut e9 = step::load_meta(&ws, "e0009").unwrap();
        e9.obj.as_mut().unwrap().stage = "done".into();
        step::save_meta_pub(&ws, &e9).unwrap();
        // install_sample puts the map into the shared local config.
        let m = install_sample(&ws, &comp, "a").await.unwrap();
        assert!(!dir.exists(), "GC'd");
        let cfg: Value = store::load_json(&ws.sample_dir().join("hk_config.json")).unwrap();
        assert_eq!(cfg["champions"]["a"]["dir"], m["a"]["dir"]);
        assert_eq!(cfg["champions"]["a"]["info"]["sha256"], json!(a2.sha256));
        assert_eq!(objective_readonly(&ws), vec![obj::champion_view_dir(&ws)], "the data mirror does not exist here");
    }

    /// The brief's CHAMPION block, from champion_access: exposable (local and kernel), kernel
    /// only (no local copy), and not exposable.
    #[test]
    fn brief_mentions_champion_path() {
        let d = tempfile::tempdir().unwrap();
        let (ws, comp) = fake_ws(d.path());
        let mut a = bank_local(&ws, d.path(), "a", "50");
        a.path = "kaggle:u/hk-gq-e0001-build:hk_artifacts/a-c0.zip".into();
        a.source.cand = Some("c0".into());
        obj::bank_add(&ws, &a).unwrap();
        obj::promote(&ws, &a, "t").unwrap();
        let b = champion_block(&ws, &comp, "a").unwrap();
        assert!(b.contains("CHAMPION (`a`)") && b.contains("in the build kernel: locally unavailable (no local copy") && b.contains("available inside `build()`"), "{b}");
        let p = obj::artifact_store(&ws, "a", &a.sha256);
        paths::ensure_dir(p.parent().unwrap()).unwrap();
        std::fs::write(&p, "z").unwrap();
        let b = champion_block(&ws, &comp, "a").unwrap();
        assert!(b.contains("`hk.champion_path(\"a\")` locally and in the build kernel") && b.contains("`e0001/solution.py`") && b.contains("recorded as no change"), "{b}");
        let mut pb = crate::objective::tests::rec("b", &"9".repeat(64), 10.0, Some(10.0), "public");
        pb.source = TaskSource { kind: "public".into(), public_ref: Some("alice/sota".into()), ..Default::default() };
        pb.licence = "MIT".into();
        obj::bank_add(&ws, &pb).unwrap();
        obj::promote(&ws, &pb, "t").unwrap();
        assert_eq!(champion_block(&ws, &comp, "b").unwrap(), "CHAMPION bytes not available: licence MIT: bytes not exposed.");
        let brief = objective_brief(&ws, &comp, "e0002", "shorter a", "a", None).unwrap();
        assert!(brief.contains("hk.champion_path(\"a\")") && brief.contains("PARENT: none (start from the champion above if available"), "{brief}");
    }

    /// A build whose every candidate is already banked: no verify kernel, a scored no-change row
    /// (no worker session to resume); mixed builds verify only the new candidates. A failed
    /// champion resolution is logged for champion_access.
    #[tokio::test]
    async fn collect_build_known_sha_is_no_change() {
        let d = tempfile::tempdir().unwrap();
        let (ws, comp) = fake_ws(d.path());
        let a1 = bank_local(&ws, d.path(), "a", "50");
        obj::promote(&ws, &a1, "t").unwrap();
        let a0 = bank_local(&ws, d.path(), "a", "60"); // banked, not champion
        let zip = d.path().join("a-50.zip");
        let zb = std::fs::read(&zip).unwrap();
        let new_zip = d.path().join("a-new.zip");
        py_zip(&new_zip, "a.txt", "41");
        let nb = std::fs::read(&new_zip).unwrap();
        let cand = |c: &str, sha: &str, z: &[u8]| json!({"cand": c, "task": "a", "sha256": sha, "zip": format!("a-{c}.zip"), "zip_sha256": store::sha256_hex(z), "zip_bytes": z.len(), "files": ["a.txt"], "bytes": 2});
        let res = |exp: &str, used: Value| json!({"exp": exp, "mode": "build", "ok": true, "error": null, "holdout_score": null, "pred_hash": "p", "n_holdout": null, "n_test": null, "runtime_s": 3.0, "kit_sha": "k", "champion_used": used, "build_s": 1.5, "build_budget_s": 3000.0, "build_share": 0.0005, "search": false});
        // e0001: c0 = the champion, c1 = another banked artifact.
        let man1 = d.path().join("man1.json");
        std::fs::write(&man1, json!({"exp": "e0001", "kind": "build", "candidates": [cand("c0", &a1.sha256, &zb), cand("c1", &a0.sha256, &zb)]}).to_string()).unwrap();
        fake_kernel(d.path(), "hk-gq-e0001-build", "COMPLETE", Some(&res("e0001", json!({"task": "a", "sha256": a1.sha256, "ok": false, "why": "public output changed: no a artifact"}))), &[("hk_artifacts/manifest.json", &man1)]);
        // e0002: c0 = the champion, c1 = new bytes.
        let man2 = d.path().join("man2.json");
        let new_sha = task_sha("a.txt", "41");
        std::fs::write(&man2, json!({"exp": "e0002", "kind": "build", "candidates": [cand("c0", &a1.sha256, &zb), cand("c1", &new_sha, &nb)]}).to_string()).unwrap();
        fake_kernel(d.path(), "hk-gq-e0002-build", "COMPLETE", Some(&res("e0002", json!({"task": "a", "sha256": a1.sha256, "ok": true, "why": null}))), &[("hk_artifacts/manifest.json", &man2)]);
        let kg = test_kaggle(d.path());
        for exp in ["e0001", "e0002"] {
            std::fs::create_dir_all(ws.exp_dir(exp)).unwrap();
            let kref = format!("u/hk-gq-{exp}-build");
            let base = json!({"task": "a", "sha256": a1.sha256, "label": "e0001:c0", "kernel_ref": "u/hk-gq-e0000-build", "ok": null, "local_view": false});
            step::save_meta_pub(&ws, &ExpMeta { exp: exp.into(), idea: "copy".into(), obj: Some(ObjMeta { task: "a".into(), stage: "build".into(), build_kref: Some(kref.clone()), champion_base: Some(base), ..Default::default() }), ..Default::default() }).unwrap();
            append_pending(&ws, exp, "build", &kref, None, PendingStatus::Pending, None, None).unwrap();
        }
        let c = drive(&ws, &comp, &kg, "e0001", false).await.unwrap().expect("committed without a verify kernel");
        assert_eq!(c.row.status, ExpStatus::Scored);
        assert!(!c.row.champion && !c.row.banked, "{:?}", c.row);
        let overall = obj::overall(&ws, &comp).unwrap().0;
        assert!((c.row.holdout.unwrap() - overall).abs() < 1e-12);
        let card: Value = store::load_json(&ws.cards_dir().join("e0001.json")).unwrap();
        assert_eq!(card["no_change"], json!(true));
        assert_eq!(card["known"].as_array().unwrap().len(), 2);
        assert_eq!(card["champion_base"]["ok"], json!(false));
        assert_eq!((card["build"]["budget_share"].as_f64(), card["build"]["search"].as_str()), (Some(0.0005), Some("off (SEARCH = False)")), "{card}");
        assert!(!d.path().join("fx/pushes").exists(), "no verify kernel");
        assert!(crate::events::read_all::<Event>(&ws).iter().any(|e| e.kind == "build_no_change"));
        let log: Vec<Value> = store::read_jsonl(&obj::champion_access_log(&ws)).unwrap();
        assert_eq!(log.len(), 1);
        assert!(log[0]["why"].as_str().unwrap().contains("public output changed"));
        // Mixed: only the new candidate goes to verification.
        assert!(drive(&ws, &comp, &kg, "e0002", false).await.unwrap().is_none());
        let m = step::load_meta(&ws, "e0002").unwrap().obj.unwrap();
        assert_eq!(m.stage, "verify");
        assert_eq!(m.candidates.iter().map(|c| c.cand.as_str()).collect::<Vec<_>>(), vec!["c1"]);
        assert_eq!(m.known.iter().map(|c| c.cand.as_str()).collect::<Vec<_>>(), vec!["c0"]);
        assert_eq!(m.champion_base.unwrap()["ok"], json!(true));
        assert_eq!(std::fs::read_to_string(d.path().join("fx/pushes")).unwrap().trim(), "hk-gq-e0002-verify");
        let meta: Value = store::load_json(&d.path().join("fx/meta-hk-gq-e0002-verify.json")).unwrap();
        assert_eq!(meta["kernel_sources"], json!(["u/hk-gq-e0002-build"]));
        assert_eq!(store::read_jsonl::<Value>(&obj::champion_access_log(&ws)).unwrap().len(), 1, "an ok resolution logs nothing");
    }

    /// A champion held by the carrier: the build kernel attaches the carrier dataset and no
    /// kernel (the public notebook is gone), its config names it as a dataset, the base points
    /// at it; `check_build_sources` refuses any other dataset. A public notebook that a build
    /// could not mount twice is marked dead and never attached again.
    #[tokio::test]
    async fn push_build_attaches_the_champion_carrier() {
        let d = tempfile::tempdir().unwrap();
        let (ws, comp) = fake_ws(d.path());
        let sa = "a".repeat(64);
        let sb = "b".repeat(64);
        crate::carrier::tests::public_champion(&ws, "a", &sa, "37", "kaggle:ozertuu/sota-apex:@extract");
        let kg = crate::carrier::tests::test_kaggle(d.path());
        assert!(matches!(crate::carrier::sync(&ws, &comp, &kg, &crate::carrier::tests::fast()).await.unwrap(), crate::carrier::Synced::Pushed { created: true, .. }));
        let (exp, early) = dispatch_solution(&ws, &comp, &kg, "improve a", "a", "def build(out_dir, tasks=None):\n    pass\n").await.unwrap();
        assert!(early.is_none());
        let slug = format!("hk-gq-{exp}-build");
        let meta: Value = store::load_json(&d.path().join(format!("fx/meta-{slug}.json"))).unwrap();
        assert_eq!(meta["dataset_sources"], json!(["u/hk-gq-champions"]));
        assert_eq!(meta["kernel_sources"], json!([]), "never the dead public notebook, never an ingest kernel");
        assert_eq!(meta["is_private"], json!(true));
        let code = std::fs::read_to_string(d.path().join(format!("fx/main-{slug}.py"))).unwrap();
        assert!(code.contains("hk-gq-champions") && code.contains(&format!("a-{}.hkz", &sa[..16])), "the champion spec names the carrier");
        assert!(!code.contains("audit_salts") && !code.contains("public_salts"));
        let base = step::load_meta(&ws, &exp).unwrap().obj.unwrap().champion_base.unwrap();
        assert_eq!(base["kernel_ref"], json!("u/hk-gq-champions"));
        assert!(obj::build_spec(&ws, &comp, &kg, "e0099-build", "x".into(), vec![], vec!["u/other-data".into()], &[]).is_err());
        assert!(obj::build_spec(&ws, &comp, &kg, "e0099-build", "x".into(), vec![], vec!["u/hk-gq-champions".into()], &[]).is_ok());
        // Without the carrier: a public notebook not mounted twice is dead, never attached again.
        let mut pb = crate::objective::tests::rec("b", &sb, 400.0, Some(400.0), "public");
        pb.source = TaskSource { kind: "public".into(), public_ref: Some("ozertuu/sota-apex".into()), ..Default::default() };
        pb.licence = obj::DEFAULT_LICENCE.into();
        pb.path = "kaggle:ozertuu/sota-apex:@extract".into();
        obj::bank_add(&ws, &pb).unwrap();
        obj::promote(&ws, &pb, "t").unwrap();
        assert!(obj::champion_access(&ws, &comp, "b").unwrap().unwrap().attach.is_some_and(|a| a.public && !a.dataset));
        for i in 0..2 {
            let mut m = ExpMeta { exp: format!("e00{}", 50 + i), obj: Some(ObjMeta { task: "b".into(), champion_base: Some(json!({"task": "b", "sha256": sb, "kernel_ref": "ozertuu/sota-apex"})), ..Default::default() }), ..Default::default() };
            record_champion_used(&ws, &mut m, Some(json!({"task": "b", "sha256": sb, "ok": false, "why": "champion source ozertuu/sota-apex is not attached"}))).unwrap();
            assert_eq!(obj::champion(&ws, "b").unwrap().unwrap().path_dead.is_some(), i == 1, "dead after the second miss");
        }
        let acc = obj::champion_access(&ws, &comp, "b").unwrap().unwrap();
        assert!(acc.attach.is_none() && acc.why_kernel.as_deref().unwrap_or("").contains("source is gone"), "{:?}", acc.why_kernel);
        assert!(crate::carrier::load(&ws).unwrap().dirty_since.is_some(), "the carrier re-homes it");
        assert!(crate::events::read_all::<Event>(&ws).iter().any(|e| e.kind == "champion_source_dead"));
    }

    /// gq after a data change: the carried public champion (its notebook gone) is re-verified
    /// on Kaggle from the carrier (a dataset source, no kernel source), not gated as local-only;
    /// a lost local copy is fetched back from the carrier (zip_sha256 checked).
    #[tokio::test]
    async fn reverify_and_local_copy_come_from_the_carrier() {
        let d = tempfile::tempdir().unwrap();
        let (ws, comp) = fake_ws(d.path());
        let sa = "a".repeat(64);
        crate::carrier::tests::public_champion(&ws, "a", &sa, "37", "kaggle:ozertuu/sota-apex:@extract");
        obj::mark_path_dead(&ws, "a", &sa, "ozertuu/sota-apex: 404").unwrap();
        let kg = crate::carrier::tests::test_kaggle(d.path());
        crate::carrier::sync(&ws, &comp, &kg, &crate::carrier::tests::fast()).await.unwrap();
        // The local copy is lost: fetched back from the carrier, never from the dead notebook.
        let local = obj::artifact_store(&ws, "a", &sa);
        let bytes = std::fs::read(&local).unwrap();
        std::fs::remove_file(&local).unwrap();
        let rec = obj::champion(&ws, "a").unwrap().unwrap();
        assert_eq!(obj::local_artifact(&ws, &comp, &kg, &rec).await.unwrap(), local);
        assert_eq!(std::fs::read(&local).unwrap(), bytes);
        let calls = std::fs::read_to_string(d.path().join("fx/calls")).unwrap();
        assert!(calls.contains(&format!("datasets download u/hk-gq-champions -f a-{}.hkz", &sa[..16])) && !calls.contains("kernels output"), "{calls}");
        assert!(obj::observe_data_sha(&ws, &comp, "d9", "test").unwrap());
        let msg = obj::reverify_bank(&ws, &comp, Some(&kg)).await.unwrap();
        assert!(msg.contains("a: re-verify kernel u/hk-gq-reverify-a pushed") && !msg.contains("user gate"), "{msg}");
        let meta: Value = store::load_json(&d.path().join("fx/meta-hk-gq-reverify-a.json")).unwrap();
        assert_eq!((meta["dataset_sources"].clone(), meta["kernel_sources"].clone()), (json!(["u/hk-gq-champions"]), json!([])));
        let code = std::fs::read_to_string(d.path().join("fx/main-hk-gq-reverify-a.py")).unwrap();
        assert!(code.contains("hk-gq-champions") && code.contains(&format!("a-{}.hkz", &sa[..16])));
    }

    /// Rows built on a champion with a public origin carry `derived_from` (licence stays own);
    /// a later build on such a row carries the chain forward. A build that saw no champion
    /// bytes gets no attribution.
    #[tokio::test]
    async fn finish_attributes_derived_rows() {
        let d = tempfile::tempdir().unwrap();
        let (ws, comp) = fake_ws(d.path());
        let kg = test_kaggle(d.path());
        let mut p = crate::objective::tests::rec("a", &"p".repeat(64), 50.0, Some(50.0), "public");
        p.source = TaskSource { kind: "public".into(), public_ref: Some("alice/sota".into()), ..Default::default() };
        p.licence = obj::DEFAULT_LICENCE.into();
        p.attribution = Some(json!({"ref": "alice/sota", "licence": obj::DEFAULT_LICENCE, "author": "Alice", "code_snapshot": "/h/x"}));
        obj::bank_add(&ws, &p).unwrap();
        obj::promote(&ws, &p, "t").unwrap();
        let run = |exp: &'static str, base: Value, sha: String, cost: f64| {
            let ws = ws.clone();
            let comp = comp.clone();
            let kg = &kg;
            async move {
                std::fs::create_dir_all(ws.exp_dir(exp)).unwrap();
                let c = BuildCand { cand: "c0".into(), task: "a".into(), sha256: sha.clone(), zip: "a-c0.zip".into(), zip_sha256: "z".into(), ..Default::default() };
                step::save_meta_pub(&ws, &ExpMeta { exp: exp.into(), idea: "i".into(), obj: Some(ObjMeta { task: "a".into(), stage: "verify".into(), build_kref: Some(format!("u/hk-gq-{exp}-build")), candidates: vec![c], champion_base: Some(base), ..Default::default() }), ..Default::default() }).unwrap();
                let doc = VerifyDoc { ok: true, results: vec![crate::objective::tests::audited("a", &sha, cost, cost, 8, 0.0)], data_sha: Some("d1".into()), done: true, ..Default::default() };
                store::save_json(&ws.jobs_dir().join(exp).join("verify_kaggle.json"), &doc).unwrap();
                drive(&ws, &comp, kg, exp, false).await.unwrap().expect("committed");
                obj::bank_find(&ws, "a", &sha).unwrap().unwrap()
            }
        };
        let r1 = run("e0001", json!({"task": "a", "sha256": p.sha256, "public": true, "ok": true, "kernel_ref": "alice/sota"}), "1".repeat(64), 40.0).await;
        assert_eq!(r1.licence, "own");
        let a = r1.attribution.clone().unwrap();
        assert_eq!(a["champion_sha"], json!(p.sha256));
        assert_eq!(a["derived_from"][0]["ref"], json!("alice/sota"));
        assert!(a["derived_from"][0].get("code_snapshot").is_none());
        assert_eq!(obj::champion(&ws, "a").unwrap().unwrap().sha256, r1.sha256, "promoted");
        // Built on the derived row (seen through the local view only): the chain is carried.
        let r2 = run("e0002", json!({"task": "a", "sha256": r1.sha256, "ok": false, "local_view": true}), "2".repeat(64), 30.0).await;
        assert_eq!(r2.attribution.unwrap()["derived_from"][0]["author"], json!("Alice"));
        // Built on an own, underived champion, or without seeing the bytes: no attribution.
        let r3 = run("e0003", json!({"task": "a", "sha256": p.sha256, "ok": false, "local_view": false}), "3".repeat(64), 20.0).await;
        assert!(r3.attribution.is_none());
        let card: Value = store::load_json(&ws.cards_dir().join("e0002.json")).unwrap();
        assert_eq!(card["champion_base"]["built_on"], json!(obj::short(&r1.sha256)));
        assert!(card["champion_base"]["now"].is_string(), "the champion moved since: {card}");
    }

    /// Desktop zip assembly with the evaluator's file rules, and one-task-delta probes against
    /// the last scored zip (largest log-gain task first, every other task unchanged).
    #[test]
    fn big_or_cold_sessions_restart_fresh_instead_of_resuming() {
        let now = chrono::Utc::now();
        let mut o = ObjMeta { task: "t".into(), session: Some("s".into()), session_tokens: Some(12_000), session_ended: Some(now), ..Default::default() };
        assert_eq!(restart_reason(&o, now), None, "small and warm: resume");
        // Past the resume limit (crate::checkpoint::RESUME_MAX_CONTEXT): a fresh session.
        o.session_tokens = Some(400_187);
        assert!(restart_reason(&o, now).unwrap().contains("400187 tokens"));
        o.session_tokens = Some(12_000);
        o.session_ended = Some(now - chrono::Duration::minutes(365));
        assert!(restart_reason(&o, now).unwrap().contains("365 min ago"));
        // No session, or a row from before sizes were recorded: unchanged behaviour.
        assert_eq!(restart_reason(&ObjMeta { session_tokens: Some(500_000), ..Default::default() }, now), None);
        assert_eq!(restart_reason(&ObjMeta { session: Some("s".into()), ..Default::default() }, now), None);
    }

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

    /// data_sha drift (local is light): the bank is voided and probes are blocked; the
    /// Kaggle-held artifact is re-verified in a re-verify kernel, the local-only one is never
    /// verified locally but raises a user gate; once both are settled the block lifts.
    #[tokio::test]
    async fn data_sha_drift_reverifies_on_kaggle_and_gates_local_only() {
        let d = tempfile::tempdir().unwrap();
        let (ws, mut comp) = ws_with(&d.path().join("ws"));
        std::fs::create_dir_all(obj::evaluator_dir(&ws)).unwrap();
        std::fs::write(obj::evaluator_path(&ws), FAKE_EV).unwrap();
        comp.objective.as_mut().unwrap().evaluator_sha = kernel::sha256_hex(FAKE_EV);
        comp.objective.as_mut().unwrap().data_sha = Some("d0".into());
        store::save_json(&ws.comp_json(), &comp).unwrap();
        // a: held only here (no Kaggle origin). b: in e0001's build kernel output.
        let a1 = bank_local(&ws, d.path(), "a", "50");
        obj::promote(&ws, &a1, "t").unwrap();
        let mut b1 = crate::objective::tests::rec("b", &"b".repeat(64), 500.0, Some(500.0), "exp");
        b1.path = "kaggle:u/hk-gq-e0001-build:hk_artifacts/b-c0.zip".into();
        b1.data_sha = Some("d0".into());
        obj::bank_add(&ws, &b1).unwrap();
        obj::promote(&ws, &b1, "t").unwrap();
        assert!(obj::observe_data_sha(&ws, &comp, "d1", "test").unwrap());
        assert!(obj::bank_latest(&ws).unwrap().iter().all(|r| r.status == TaskBankStatus::Void));
        let kg = test_kaggle(d.path());
        assert!(matches!(obj::probe(&ws, &comp, &kg).await.unwrap(), obj::ProbeOutcome::Nothing(w) if w.contains("blocked")));
        let msg = obj::reverify_bank(&ws, &comp, Some(&kg)).await.unwrap();
        assert!(msg.contains("b: re-verify kernel u/hk-gq-reverify-b pushed"), "{msg}");
        assert!(msg.contains("a: 1 local-only artifact(s): user gate"), "{msg}");
        let rows = obj::bank_latest(&ws).unwrap();
        assert!(rows.iter().any(|r| r.task == "a" && r.local_only), "no Kaggle origin: local only");
        let pushes = std::fs::read_to_string(d.path().join("fx/pushes")).unwrap();
        assert_eq!(pushes.trim(), "hk-gq-reverify-b", "one kernel, nothing local");
        let meta: Value = store::load_json(&d.path().join("fx/meta-hk-gq-reverify-b.json")).unwrap();
        assert_eq!(meta["kernel_sources"], json!(["u/hk-gq-e0001-build"]));
        assert!(!crate::events::read_all::<Event>(&ws).iter().any(|e| e.kind == "verify_desktop" || e.kind == "local_budget_exceeded"));
        // A second pass changes nothing (one gate, the kernel already runs).
        let msg = obj::reverify_bank(&ws, &comp, Some(&kg)).await.unwrap();
        assert!(msg.contains("re-verify kernel running") && !msg.contains("user gate"), "{msg}");
        assert_eq!(ops::gates(&ws).unwrap().values().filter(|g| g.kind == "local_only_drift").count(), 1);
        // The kernel finishes: b is re-banked under the new data.
        fake_kernel(d.path(), "hk-gq-reverify-b", "COMPLETE", Some(&verify_result("reverify-b", &format!("rv:{}", b1.sha256), "b", &b1.sha256, 450.0)), &[]);
        let out = obj::collect_reverify(&ws, &comp, &kg, "b", false).await.unwrap().unwrap();
        assert!(out.contains("1 artifact(s) re-verified on Kaggle"), "{out}");
        let b2 = obj::champion(&ws, "b").unwrap().unwrap();
        assert_eq!((b2.status, b2.data_sha.as_deref()), (TaskBankStatus::Verified, Some("d1")));
        // Still blocked until the user settles the local-only gate.
        assert!(obj::load_state(&ws).unwrap().drift.is_some());
        let g = ops::gates(&ws).unwrap().values().find(|g| g.kind == "local_only_drift").cloned().unwrap();
        obj::ack_local_only(&ws, &g).unwrap();
        let msg = obj::reverify_bank(&ws, &comp, Some(&kg)).await.unwrap();
        assert!(msg.contains("unblocked"), "{msg}");
        assert!(obj::load_state(&ws).unwrap().drift.is_none());
        assert_eq!(ops::load_comp(&ws).unwrap().objective.unwrap().data_sha.as_deref(), Some("d1"));
    }

    /// The one-time migration: desktop_tasks emptied; local rows of our build kernels and of
    /// public sources pointed back at Kaggle (an ingest kernel of ours, else the public kernel
    /// with re-extraction); rows without an origin become local only. Idempotent, one event.
    #[test]
    fn migration_rebases_local_rows_once() {
        let d = tempfile::tempdir().unwrap();
        let (ws, mut comp) = ws_with(&d.path().join("ws"));
        comp.objective.as_mut().unwrap().desktop_tasks = vec!["a".into(), "c".into()];
        store::save_json(&ws.comp_json(), &comp).unwrap();
        // Own experiment e0001 (zip name from its meta), a public source extracted by an ingest
        // kernel of ours (task a), the same source's task c that the kernel did not extract.
        step::save_meta_pub(&ws, &ExpMeta { exp: "e0001".into(), obj: Some(ObjMeta { task: "b".into(), stage: "done".into(), build_kref: Some("u/hk-gq-e0001-build".into()),
            candidates: vec![BuildCand { cand: "c0".into(), task: "b".into(), zip: "b-c0.zip".into(), ..Default::default() }], ..Default::default() }), ..Default::default() }).unwrap();
        let ing = ws.jobs_dir().join("_ingest/ing-1");
        std::fs::create_dir_all(&ing).unwrap();
        store::save_json(&ing.join("sources.json"), &json!({"kernel_ref": "u/hk-gq-ing-1", "tasks": ["a", "b"], "verify_tasks": ["b"], "sources": [{"kref": "pub/sota", "label": "p1"}]})).unwrap();
        let mut own = crate::objective::tests::rec("b", &"1".repeat(64), 5.0, Some(5.0), "exp");
        own.source.cand = Some("c0".into());
        own.path = d.path().join("own.zip").to_string_lossy().into();
        std::fs::write(&own.path, "zip").unwrap();
        let mut pa = crate::objective::tests::rec("a", &"2".repeat(64), 5.0, Some(5.0), "public");
        pa.source = TaskSource { kind: "public".into(), public_ref: Some("pub/sota".into()), ..Default::default() };
        let mut pc = pa.clone();
        pc.task = "c".into();
        pc.sha256 = "3".repeat(64);
        let mut none = crate::objective::tests::rec("c", &"4".repeat(64), 5.0, Some(5.0), "reference");
        none.source = TaskSource { kind: "reference".into(), ..Default::default() };
        let mut kag = crate::objective::tests::rec("a", &"5".repeat(64), 5.0, Some(5.0), "exp");
        kag.path = "kaggle:u/k:hk_artifacts/a.zip".into();
        for r in [&own, &pa, &pc, &none, &kag] {
            obj::bank_add(&ws, r).unwrap();
        }
        let notes = obj::migrate_local_is_light(&ws).unwrap();
        assert_eq!(notes.len(), 5, "{notes:?}");
        assert!(ops::load_comp(&ws).unwrap().objective.unwrap().desktop_tasks.is_empty());
        let by: std::collections::BTreeMap<String, TaskBankRec> = obj::bank_latest(&ws).unwrap().into_iter().map(|r| (r.sha256[..1].to_string(), r)).collect();
        assert_eq!(by["1"].path, "kaggle:u/hk-gq-e0001-build:hk_artifacts/b-c0.zip");
        assert!(obj::artifact_store(&ws, "b", &own.sha256).exists(), "the local copy stays for zip assembly");
        assert_eq!(by["2"].path, "kaggle:u/hk-gq-ing-1:hk_artifacts/p1/a.zip");
        assert_eq!(by["3"].path, "kaggle:pub/sota:@extract");
        assert!(by["4"].local_only && !by["4"].path.starts_with("kaggle:"));
        assert_eq!(by["5"].path, kag.path, "already on Kaggle: untouched");
        let evs = crate::events::read_all::<Event>(&ws);
        assert_eq!(evs.iter().filter(|e| e.kind == "local_is_light_migration").count(), 1);
        // Idempotent: nothing more to do, no second event.
        assert!(obj::migrate_local_is_light(&ws).unwrap().is_empty());
        let evs = crate::events::read_all::<Event>(&ws);
        assert_eq!(evs.iter().filter(|e| e.kind == "local_is_light_migration").count(), 1);
    }

    /// Reconcile after a restart with two experiments' builds in flight under per-experiment
    /// slugs: e0001's output is verified in a Kaggle verify kernel (never on the desktop, local
    /// is light), banked with its Kaggle path and promoted; e0002's failed build becomes a failed
    /// row; nothing is collected twice.
    #[tokio::test]
    async fn reconcile_routes_per_experiment_build_slugs() {
        let d = tempfile::tempdir().unwrap();
        let (ws, comp) = ws_with(&d.path().join("ws"));
        std::fs::create_dir_all(obj::evaluator_dir(&ws)).unwrap();
        std::fs::write(obj::evaluator_path(&ws), FAKE_EV).unwrap();
        let mut comp = comp;
        comp.objective.as_mut().unwrap().evaluator_sha = kernel::sha256_hex(FAKE_EV);
        // Even a workspace that still lists desktop tasks verifies on Kaggle.
        assert_eq!(comp.objective.as_ref().unwrap().desktop_tasks, vec!["a".to_string(), "c".to_string()]);
        store::save_json(&ws.comp_json(), &comp).unwrap();
        // The candidate: task a at cost 40 (reference 100).
        let z = d.path().join("a.zip");
        py_zip(&z, "a.txt", "40");
        let zbytes = std::fs::read(&z).unwrap();
        let sha = task_sha("a.txt", "40");
        let man = d.path().join("manifest.json");
        std::fs::write(&man, json!({"exp": "e0001", "kind": "build", "candidates": [{"cand": "c0", "task": "a", "sha256": sha, "zip": "a-c0.zip",
            "zip_sha256": store::sha256_hex(&zbytes), "zip_bytes": zbytes.len(), "files": ["a.txt"], "bytes": 2, "proxy_cost": 39.0}]}).to_string()).unwrap();
        let ok = json!({"exp": "e0001", "mode": "build", "ok": true, "error": null, "holdout_score": null, "pred_hash": "p", "n_holdout": null, "n_test": null, "runtime_s": 3.0, "kit_sha": "k"});
        fake_kernel(d.path(), "hk-gq-e0001-build", "COMPLETE", Some(&ok), &[("hk_artifacts/a-c0.zip", &z), ("hk_artifacts/manifest.json", &man)]);
        let bad = json!({"exp": "e0002", "mode": "build", "ok": false, "error": "Traceback: ValueError boom", "holdout_score": null, "pred_hash": null, "n_holdout": null, "n_test": null, "runtime_s": 3.0, "kit_sha": "k"});
        fake_kernel(d.path(), "hk-gq-e0002-build", "ERROR", Some(&bad), &[]);
        let kg = test_kaggle(d.path());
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
        // 1st pass: e0002's failure is committed; e0001's verify kernel is pushed.
        let r = step::reconcile_with(&ws, &kg).await.unwrap();
        assert_eq!(r.iter().filter(|x| x.committed.is_some()).count(), 1, "{r:?}");
        let pushes = std::fs::read_to_string(d.path().join("fx/pushes")).unwrap();
        assert_eq!(pushes.trim(), "hk-gq-e0001-verify");
        let meta: Value = store::load_json(&d.path().join("fx/meta-hk-gq-e0001-verify.json")).unwrap();
        assert_eq!(meta["kernel_sources"], json!(["u/hk-gq-e0001-build"]), "the build output is attached");
        assert!(!meta.to_string().contains("enable_gpu\":true"), "a CPU kernel");
        assert!(!ws.jobs_dir().join("e0001/kverify/push/main.py").exists(), "the pushed script holds salts: no copy kept");
        // 2nd pass: the verify kernel finished; banked and promoted from its result.
        fake_kernel(d.path(), "hk-gq-e0001-verify", "COMPLETE", Some(&verify_result("e0001", "c0:a", "a", &sha, 40.0)), &[]);
        let r = step::reconcile_with(&ws, &kg).await.unwrap();
        assert_eq!(r.iter().filter(|x| x.committed.is_some()).count(), 1, "{r:?}");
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
        assert_eq!(c.path, "kaggle:u/hk-gq-e0001-build:hk_artifacts/a-c0.zip", "the artifact stays on Kaggle");
        let lt: Vec<LedgerTaskRow> = store::read_jsonl(&obj::ledger_tasks_path(&ws)).unwrap();
        assert!((lt.iter().find(|x| x.exp == "e0001").unwrap().log_ratios["a"] - 2.5f64.ln()).abs() < 1e-12);
        assert_eq!(crate::ideas::get(&ws, &a.id).unwrap().unwrap().status, IdeaStatus::Done);
        // The card names no salt.
        let card = std::fs::read_to_string(ws.cards_dir().join("e0001.json")).unwrap();
        for s in obj::all_salts(&ws).unwrap() {
            assert!(!card.contains(&s.salt));
        }
        // Nothing ran on the desktop.
        let evs = crate::events::read_all::<Event>(&ws);
        assert!(!evs.iter().any(|e| e.kind == "verify_desktop" || e.kind == "local_refused"), "no local verify was even attempted");
        assert!(!ws.jobs_dir().join("e0001/verify_desktop.json").exists());
        // A third reconcile finds nothing; each output was fetched exactly as needed.
        let r = step::reconcile_with(&ws, &kg).await.unwrap();
        assert!(r.iter().all(|x| x.committed.is_none()), "{r:?}");
        assert_eq!(store::read_jsonl::<LedgerRow>(&ws.ledger()).unwrap().len(), 2);
        let outs = std::fs::read_to_string(d.path().join("fx/outputs")).unwrap();
        assert_eq!(outs.lines().filter(|l| l.contains("e0002")).count(), 1, "{outs}");
        assert_eq!(outs.lines().filter(|l| l.ends_with("e0001-verify")).count(), 1, "{outs}");
    }
}
