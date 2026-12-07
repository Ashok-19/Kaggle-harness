//! The researcher role and its triggers (docs/research-lane.md "Researcher role"), decided by the
//! harness:
//! 1. onboarding priors, once (Sonnet medium);
//! 2. `research_ask` from the strategist (Opus medium), queued as an open question;
//! 3. the stall/minor-gain trap: the harness writes the question from the champion family and the
//!    stalled lever, replacing the third diverge strategist run in a row (Opus medium);
//! 4. the post-close sweep: top-3 writeups vs our ledger → a "what we missed" record and an L3
//!    priors diff for the user to approve (Sonnet medium; exempt from the shares).
//!
//! Budgets: 1 researcher at a time (all competitions) and runs per day; usage is bounded only by
//! the global usage governor (usage.rs). The end-of-run contract is checked here.

use super::memory::{self, Question, RunRec};
use crate::engine::{self, WorkerSpec};
use crate::model::{Comp, IdeaSource, IdeaStatus};
use crate::paths::{self, Ws};
use crate::server::{self, ServerCtx};
use crate::{context, ops, store};
use anyhow::{bail, Result};
use chrono::{DateTime, Duration as CDuration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;

/// Read/Grep/Glob see only the run dir: the jail hides the harness home (holdout labels included).
pub const RESEARCHER_TOOLS: &[&str] = &["WebSearch", "WebFetch", "Read", "Grep", "Glob"];
pub const RESEARCHER_MCP: &[&str] = &["paper_search", "paper_read", "code_search", "kaggle_read", "read_note", "analysis_run", "research_record", "idea_propose"];
/// Not enforced (the global usage governor bounds research like every other call); kept at 1.0
/// for the app's wording.
pub const FIVE_HOUR_SHARE: f64 = 1.0;
/// Five-hour-window fraction assumed for a run whose usage could not be measured.
pub const EST_RUN_FRACTION: f64 = 0.04;
/// Open questions at most; asks per strategist run.
pub const MAX_OPEN: usize = 10;
pub const ASKS_PER_RUN: u32 = 5;
/// Four empty runs close a question for good.
pub const EMPTIES_TO_CLOSE: u32 = 4;
/// Research experiments before the payoff review.
pub const PAYOFF_AFTER: u32 = 10;
/// The third diverge run in a row becomes a researcher run.
pub const DIVERGE_REPLACE_AT: u32 = 3;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LaneState {
    #[serde(default)]
    pub onboarded: bool,
    #[serde(default)]
    pub diverge_streak: u32,
    #[serde(default)]
    pub day: String,
    #[serde(default)]
    pub runs_today: u32,
    #[serde(default)]
    pub payoff_reviewed: bool,
    /// The lane on/off (A/B); toggles are kept for the report.
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub toggles: Vec<(DateTime<Utc>, bool)>,
    #[serde(default)]
    pub domain: Option<String>,
    /// Ideas already retried after debug-failed, and those tombstoned as infeasible.
    #[serde(default)]
    pub retried: Vec<String>,
    #[serde(default)]
    pub infeasible: Vec<String>,
    #[serde(default)]
    pub sweep_done: bool,
}

fn yes() -> bool {
    true
}

impl Default for LaneState {
    fn default() -> Self {
        LaneState { onboarded: false, diverge_streak: 0, day: String::new(), runs_today: 0, payoff_reviewed: false, enabled: true, toggles: vec![], domain: None, retried: vec![], infeasible: vec![], sweep_done: false }
    }
}

fn state_path(ws: &Ws) -> std::path::PathBuf {
    memory::dir(ws).join("state.json")
}

pub fn load(ws: &Ws) -> LaneState {
    store::load_json(&state_path(ws)).unwrap_or_default()
}

pub fn save(ws: &Ws, s: &LaneState) -> Result<()> {
    paths::ensure_dir(&memory::dir(ws))?;
    store::save_json(&state_path(ws), s)
}

fn now() -> DateTime<Utc> {
    Utc::now()
}

// ---------------------------------------------------------------------------------------------
// Budgets: one at a time, five-hour share, runs per day
// ---------------------------------------------------------------------------------------------

/// One researcher at a time across competitions and processes (pid lock file).
pub struct RunLock(std::path::PathBuf);

impl Drop for RunLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

pub fn try_lock(global: &std::path::Path) -> Option<RunLock> {
    let p = global.join("research").join("running.lock");
    paths::ensure_dir(p.parent()?).ok()?;
    if let Ok(s) = std::fs::read_to_string(&p) {
        if let Ok(pid) = s.trim().parse::<u32>() {
            if !std::path::Path::new(&format!("/proc/{pid}")).exists() {
                let _ = std::fs::remove_file(&p);
            }
        }
    }
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&p).ok()?;
    use std::io::Write;
    let _ = write!(f, "{}", std::process::id());
    Some(RunLock(p))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct GlobalRun {
    ts: DateTime<Utc>,
    slug: String,
    five_hour: f64,
}

fn global_runs_path(global: &std::path::Path) -> std::path::PathBuf {
    global.join("research").join("runs.jsonl")
}

/// Five-hour-window fraction used by researcher runs (all competitions) in the last 5 h.
pub fn five_hour_used(global: &std::path::Path, t: DateTime<Utc>) -> f64 {
    let rows: Vec<GlobalRun> = store::read_jsonl(&global_runs_path(global)).unwrap_or_default();
    rows.iter().filter(|r| t - r.ts < CDuration::hours(5)).map(|r| r.five_hour).sum()
}

/// May a researcher run start? Pure parts: runs today and the per-day cap. The five-hour usage
/// of research runs is no longer capped here (`_used_5h` is kept for the record); the global
/// usage governor (checked in `can_run`) bounds it.
pub fn budget_ok(_used_5h: f64, runs_today: u32, per_day: u32, exempt: bool) -> std::result::Result<(), String> {
    if !exempt && runs_today >= per_day {
        return Err(format!("{runs_today} of {per_day} research runs today for this phase"));
    }
    Ok(())
}

/// Five-hour usage of one run: the measured window delta when both readings are in the same
/// window, else an estimate.
pub fn run_fraction(before: Option<&crate::model::RateLimit>, after: Option<&crate::model::RateLimit>) -> (f64, bool) {
    match (before, after) {
        (Some(b), Some(a)) if b.resets_at.is_some() && b.resets_at == a.resets_at => match (b.five_hour, a.five_hour) {
            (Some(x), Some(y)) if y >= x => ((y - x).max(0.0), false),
            _ => (EST_RUN_FRACTION, true),
        },
        _ => (EST_RUN_FRACTION, true),
    }
}

// ---------------------------------------------------------------------------------------------
// End-of-run contract
// ---------------------------------------------------------------------------------------------

/// What a run produced, from the server context.
#[derive(Clone, Debug, Default)]
pub struct Produced {
    pub ideas: Vec<String>,
    /// (kind, id) of research_record writes.
    pub records: Vec<(String, String)>,
}

/// idea | tombstone | no_fit | research_empty (sweep: sweep | research_empty).
pub fn contract(p: &Produced, trigger: &str) -> &'static str {
    if trigger == "sweep" {
        return if p.records.iter().any(|(k, _)| k == "missed") { "sweep" } else { "research_empty" };
    }
    if !p.ideas.is_empty() {
        "idea"
    } else if p.records.iter().any(|(k, _)| k == "tombstone") {
        "tombstone"
    } else if p.records.iter().any(|(k, _)| k == "no_fit") {
        "no_fit"
    } else {
        "research_empty"
    }
}

/// A question that keeps being interrupted (the CLI crashing every time) is closed after this
/// many runs in all.
pub const MAX_RUNS: u32 = 10;

/// Apply the contract result to the question: answered, or one more empty (`EMPTIES_TO_CLOSE`
/// close it).
/// `interrupted` (the service stopped, the usage limit, the CLI died) counts as neither: the
/// question stays open and is asked again.
pub fn settle(q: &mut Question, outcome: &str, ideas: &[String]) {
    q.runs += 1;
    if outcome == "interrupted" {
        if q.runs >= MAX_RUNS {
            q.status = "closed".into();
        }
        return;
    }
    if outcome == "research_empty" {
        q.empties += 1;
        if q.empties >= EMPTIES_TO_CLOSE {
            q.status = "closed".into();
        } else if q.trigger == "onboarding" {
            // Onboarding runs once; an empty one does not repeat.
            q.status = "closed".into();
        }
    } else {
        q.status = "answered".into();
        q.outcome.extend(ideas.iter().cloned());
        q.outcome.push(format!("outcome:{outcome}"));
    }
}

// ---------------------------------------------------------------------------------------------
// Running the researcher
// ---------------------------------------------------------------------------------------------

/// The role a trigger runs as: onboarding and sweeps are light, everything else deep (the
/// models and efforts come from `roles::resolve`).
pub fn role_for(trigger: &str) -> &'static str {
    match trigger {
        "onboarding" | "sweep" => "researcher_light",
        _ => "researcher",
    }
}

/// Run the researcher on one question; apply the contract. Returns the run record.
pub async fn run_researcher(ws: &Ws, comp: &Comp, q: &Question) -> Result<RunRec> {
    let global = super::store::global_root(ws);
    let Some(_lock) = try_lock(&global) else { bail!("another researcher run is in progress") };
    let rc = crate::roles::resolve(role_for(&q.trigger), Some(comp)).cfg;
    let (model, effort) = (rc.model.as_str(), rc.effort.as_str());
    let brief = context::researcher_brief(ws, comp, q)?;
    // The slot first (a tick may be refused at once; nothing is left behind then).
    let slot = crate::daemon::acquire_slot(&ws.slug, "researcher").await?;
    let tag = format!("researcher-{}", now().format("%Y%m%d-%H%M%S"));
    let run_dir = ws.runs_dir().join(&tag);
    paths::ensure_dir(&run_dir)?;
    let rt = paths::runtime_dir();
    paths::ensure_dir(&rt)?;
    let socket = rt.join(format!("{}-{tag}.sock", ws.slug));
    let ctx = Arc::new(ServerCtx::new(ws.clone(), comp.clone(), "researcher", ""));
    *ctx.question.lock().unwrap() = Some(q.id.clone());
    let handle = server::serve(socket.clone(), ctx.clone()).await?;
    let _served = server::ServeGuard::new(&handle, &socket);
    let spec = WorkerSpec {
        role: "researcher".into(),
        model: model.into(),
        effort: effort.into(),
        system_prompt: context::system_prompt(ws, comp, "researcher"),
        prompt: brief,
        tools: RESEARCHER_TOOLS.iter().map(|s| s.to_string()).collect(),
        mcp_tools: RESEARCHER_MCP.iter().map(|s| s.to_string()).collect(),
        max_turns: rc.max_turns,
        cwd: run_dir.clone(),
        writable: vec![],
        readonly: paths::home_ro_allowlist(),
        hidden: vec![paths::home_dir()],
        socket: socket.clone(),
        resume: None,
        run_dir,
        timeout: Duration::from_secs(6 * 3600),
        hook_exe: engine::hook_exe()?,
        limits: None,
    };
    // G24: the account-wide governor first (overage stop, pacing, a reached limit).
    if let Some((_, why)) = crate::usage::claude_wait() {
        handle.abort();
        let _ = std::fs::remove_file(&socket);
        anyhow::bail!("research waits for the usage governor: {why}");
    }
    let before = crate::usage::load_reading().map(|r| r.rate).or(context::load_state(ws)?.last_rate);
    let res = {
        let _slot = slot;
        println!("{}  researcher: {} ({} / {}) {}", crate::serve::tag(), q.id, spec.model, spec.effort, super::guards::cut(&q.question, 80));
        engine::run_worker(&spec).await
    };
    handle.abort();
    let _ = std::fs::remove_file(&socket);
    let outcome = res?;
    if let Some(rl) = &outcome.rate_limit {
        crate::context::update_state(ws, |st| st.last_rate = Some(rl.clone()))?;
    }
    if let Some(v) = &outcome.init_violation {
        ops::event(ws, "init_violation", json!({"role": "researcher", "violation": v}))?;
        ops::notify_level(crate::slackfmt::Level::Ping, &format!("hk {}: worker killed", ws.slug), &format!("researcher failed the fail-closed check: {v}"));
    }
    let produced = Produced {
        ideas: ctx.proposed.lock().unwrap().clone(),
        records: ctx.research.lock().unwrap().clone(),
    };
    // A run that never finished (killed by a stop or upgrade, the usage limit, the CLI dying)
    // and produced nothing is interrupted, not empty: empties would close the question.
    let interrupted = (outcome.subtype == "no_result" || outcome.usage_limited || outcome.preempted.is_some()) && produced.ideas.is_empty() && produced.records.is_empty();
    let result = if interrupted { "interrupted" } else { contract(&produced, &q.trigger) };
    let (frac, est) = run_fraction(before.as_ref(), outcome.rate_limit.as_ref());
    let rec = RunRec {
        ts: now(),
        question: q.id.clone(),
        trigger: q.trigger.clone(),
        model: model.into(),
        outcome: result.into(),
        ideas: produced.ideas.clone(),
        records: produced.records.iter().map(|(k, id)| format!("{k}:{id}")).collect(),
        usage: outcome.usage.clone(),
        five_hour: frac,
        estimated: est,
        subtype: outcome.subtype.clone(),
    };
    memory::put_run(ws, &rec)?;
    memory::append(&global_runs_path(&global), &GlobalRun { ts: rec.ts, slug: ws.slug.clone(), five_hour: frac })?;
    let mut qq = memory::question(ws, &q.id).unwrap_or_else(|| q.clone());
    settle(&mut qq, result, &produced.ideas);
    memory::put_question(ws, &qq)?;
    let mut ls = load(ws);
    let today = now().date_naive().to_string();
    if ls.day != today {
        ls.day = today;
        ls.runs_today = 0;
    }
    if q.trigger != "sweep" && result != "interrupted" {
        ls.runs_today += 1;
    }
    save(ws, &ls)?;
    ops::event(ws, "research_done", json!({"question": q.id, "trigger": q.trigger, "outcome": result, "ideas": produced.ideas, "records": rec.records, "usage": outcome.usage, "subtype": outcome.subtype, "five_hour": frac}))?;
    if q.trigger == "sweep" {
        sweep_gate(ws, comp)?;
    }
    println!("{}  researcher: {} → {result} ({} ideas, {} records, ${:.3})", crate::serve::tag(), q.id, produced.ideas.len(), produced.records.len(), outcome.usage.cost_usd);
    Ok(rec)
}

/// Budget check for a run of this trigger now.
pub fn can_run(ws: &Ws, phase: &str, trigger: &str) -> std::result::Result<(), String> {
    let ls = load(ws);
    if !ls.enabled {
        return Err("the research lane is off for this competition (`hk research on`)".into());
    }
    if let Some((_, why)) = crate::usage::claude_wait() {
        return Err(format!("usage governor: {why}"));
    }
    let today = now().date_naive().to_string();
    let runs = if ls.day == today { ls.runs_today } else { 0 };
    let global = super::store::global_root(ws);
    budget_ok(five_hour_used(&global, now()), runs, super::gate::runs_per_day(phase), trigger == "sweep")
}

// ---------------------------------------------------------------------------------------------
// Triggers (called from the daemon)
// ---------------------------------------------------------------------------------------------

/// One research step per tick, when due: housekeeping (expired questions, debug-failed retries,
/// payoff review), then onboarding priors, then the oldest open question. Returns true when a
/// researcher ran (the caller ends the tick).
pub async fn tick(ws: &Ws, comp: &Comp, phase: &str) -> Result<bool> {
    let mut ls = load(ws);
    if !ls.enabled {
        return Ok(false);
    }
    expire_questions(ws)?;
    debug_failed_followups(ws, &mut ls)?;
    payoff_review(ws, &mut ls)?;
    save(ws, &ls)?;
    if !ls.onboarded && phase == "explore" {
        if can_run(ws, phase, "onboarding").is_err() {
            return Ok(false);
        }
        let domain = super::priors::domain_of(comp, ls.domain.as_deref());
        let q = memory::new_question(
            ws,
            &format!("Onboarding priors for this {domain} competition: which recurring winning techniques and past podium writeups apply to our data, metric and compute?"),
            "plan",
            None,
            "onboarding",
        )?;
        ls.onboarded = true;
        save(ws, &ls)?;
        run_researcher(ws, comp, &q).await?;
        return Ok(true);
    }
    // An onboarding question cut short (interrupted) is asked again here.
    let open: Vec<Question> = memory::open_questions(ws).into_iter().filter(|q| matches!(q.trigger.as_str(), "ask" | "trap" | "onboarding")).collect();
    if let Some(q) = open.into_iter().next() {
        if let Err(why) = can_run(ws, phase, &q.trigger) {
            let _ = why;
            return Ok(false);
        }
        run_researcher(ws, comp, &q).await?;
        return Ok(true);
    }
    Ok(false)
}

/// Called at the start of every strategist run. The third diverge run in a row is replaced by a
/// researcher run on a harness-written stall/trap question. Some(ideas) = replaced.
pub async fn on_strategist(ws: &Ws, comp: &Comp, reason: &str, mode: &str) -> Result<Option<u32>> {
    let mut ls = load(ws);
    if mode != "diverge" {
        if ls.diverge_streak != 0 {
            ls.diverge_streak = 0;
            save(ws, &ls)?;
        }
        return Ok(None);
    }
    ls.diverge_streak += 1;
    save(ws, &ls)?;
    if ls.diverge_streak < DIVERGE_REPLACE_AT || !ls.enabled {
        return Ok(None);
    }
    let phase = context::load_state(ws)?.deadline_phase.unwrap_or_else(|| "explore".into());
    if let Err(why) = can_run(ws, &phase, "trap") {
        ops::event(ws, "research_trap_skipped", json!({"why": why}))?;
        return Ok(None);
    }
    ls.diverge_streak = 0;
    save(ws, &ls)?;
    let text = trap_question(ws, reason)?;
    let q = memory::new_question(ws, &text, "plan", Some(now() + CDuration::days(3)), "trap")?;
    let rec = run_researcher(ws, comp, &q).await?;
    Ok(Some(rec.ideas.len() as u32))
}

/// The harness-written stall/trap question: champion family and the stalled lever.
pub fn trap_question(ws: &Ws, reason: &str) -> Result<String> {
    let st = context::load_state(ws)?;
    let plan = context::load_plan(ws)?;
    let fam = if plan.champion_family.is_empty() { "the champion's family".to_string() } else { plan.champion_family.clone() };
    let ideas = crate::ideas::list(ws)?;
    // The stalled lever: the most common lever among the last research ideas, else the plan's bet.
    let mut levers: std::collections::BTreeMap<String, u32> = Default::default();
    for i in ideas.iter().rev().filter(|i| i.status == IdeaStatus::Done).take(8) {
        if let Some(m) = &i.draft.research {
            *levers.entry(m.lever.clone()).or_default() += 1;
        }
    }
    let lever = levers.into_iter().max_by_key(|(_, n)| *n).map(|(l, _)| l).unwrap_or_else(|| "the current lever".into());
    let champ = st.champion.as_ref().map(|c| format!("{} (holdout {:.5})", c.exp, c.holdout)).unwrap_or_else(|| "none yet".into());
    Ok(format!(
        "The {fam} family has stalled ({}; champion {champ}). Which method with released code or a podium writeup changes the stalled lever ({lever}) or the family, fits our compute and rules, and could beat the champion by more than the seed noise?",
        super::guards::cut(reason, 160)
    ))
}

/// The post-close sweep, once, exempt from the shares.
pub async fn post_close(ws: &Ws, comp: &Comp) -> Result<bool> {
    let mut ls = load(ws);
    if ls.sweep_done || !ls.enabled {
        return Ok(false);
    }
    if can_run(ws, "closed", "sweep").is_err() {
        return Ok(false);
    }
    ls.sweep_done = true;
    save(ws, &ls)?;
    let q = memory::new_question(
        ws,
        "Post-close sweep: compare this competition's top-3 writeups with our ledger. What did the podium do that we did not try, or tried and dropped? Record each as `missed`, and each transferable technique as a `prior`.",
        "plan",
        None,
        "sweep",
    )?;
    run_researcher(ws, comp, &q).await?;
    Ok(true)
}

/// After a sweep: the prior rows become a diff the user approves (`priors_diff` gate).
fn sweep_gate(ws: &Ws, comp: &Comp) -> Result<()> {
    let rows = pending_priors(ws);
    if rows.is_empty() {
        return Ok(());
    }
    let ls = load(ws);
    let domain = super::priors::domain_of(comp, ls.domain.as_deref());
    let summary = format!("L3 priors diff for {domain}: {} technique(s) from the post-close sweep", rows.len());
    ops::open_gate(ws, "priors_diff", &summary, json!({"domain": domain, "rows": rows}))?;
    Ok(())
}

fn pending_path(ws: &Ws) -> std::path::PathBuf {
    memory::dir(ws).join("priors_pending.jsonl")
}

pub fn pending_priors(ws: &Ws) -> Vec<super::priors::Prior> {
    store::read_jsonl(&pending_path(ws)).unwrap_or_default()
}

pub fn add_pending_prior(ws: &Ws, p: &super::priors::Prior) -> Result<()> {
    memory::append(&pending_path(ws), p)
}

/// Gate decisions owned by the research lane. Ok(true) = handled.
pub fn apply_gate(ws: &Ws, g: &crate::model::Gate) -> Result<bool> {
    match g.kind.as_str() {
        "priors_diff" => {
            let domain = g.data["domain"].as_str().unwrap_or("tabular").to_string();
            let rows: Vec<super::priors::Prior> = serde_json::from_value(g.data["rows"].clone()).unwrap_or_default();
            let global = super::store::global_root(ws);
            for r in &rows {
                memory::append(&super::priors::priors_path(&global, &domain), r)?;
            }
            ops::decide(ws, g, crate::model::GateStatus::Approved, g.data.clone())?;
            println!("L3 priors: {} row(s) added to {domain}", rows.len());
            Ok(true)
        }
        "research_licence" => {
            ops::decide(ws, g, crate::model::GateStatus::Approved, g.data.clone())?;
            if let Some(id) = g.data["idea"].as_str() {
                ops::event(ws, "research_licence_approved", json!({"idea": id, "licence": g.data["licence"]}))?;
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// A rejected licence gate rejects its idea.
pub fn on_gate_rejected(ws: &Ws, g: &crate::model::Gate) -> Result<()> {
    if g.kind == "research_licence" {
        if let Some(id) = g.data["idea"].as_str() {
            crate::ideas::set_status(ws, id, IdeaStatus::Rejected, None, Some(&format!("licence {} refused by the user", g.data["licence"].as_str().unwrap_or("?"))))?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Housekeeping
// ---------------------------------------------------------------------------------------------

fn expire_questions(ws: &Ws) -> Result<()> {
    for mut q in memory::open_questions(ws) {
        if q.kill_by.map(|k| k < now()).unwrap_or(false) {
            q.status = "expired".into();
            memory::put_question(ws, &q)?;
            ops::event(ws, "research_question_expired", json!({"question": q.id}))?;
        }
    }
    Ok(())
}

/// A research experiment that ended `debug-failed` is unresolved: one retry, then the tombstone
/// "infeasible in budget" (scoped with its paper).
fn debug_failed_followups(ws: &Ws, ls: &mut LaneState) -> Result<()> {
    let ideas = crate::ideas::list(ws)?;
    for a in memory::attributed(ws).into_iter().filter(|a| a.source == IdeaSource::Research) {
        if !a.failure.as_deref().map(|f| f.starts_with("debug-failed")).unwrap_or(false) {
            continue;
        }
        let Some(idea) = ideas.iter().find(|i| i.id == a.idea) else { continue };
        let root = idea.draft.research.as_ref().and_then(|m| m.retry_of.clone()).unwrap_or_else(|| idea.id.clone());
        if idea.draft.research.as_ref().and_then(|m| m.retry_of.as_ref()).is_some() {
            if ls.infeasible.contains(&root) {
                continue;
            }
            let scope = super::tomb_scope_for_exp(ws, &a.exp);
            let t = crate::ideas::add_tombstone_scoped(ws, &format!("{} is feasible within our budget", super::guards::cut(&idea.draft.text, 160)), "infeasible in budget: debug-failed twice (once on retry)", vec![a.exp.clone()], "research", scope)?;
            ls.infeasible.push(root.clone());
            ops::event(ws, "research_infeasible", json!({"idea": root, "tombstone": t.id}))?;
        } else if !ls.retried.contains(&root) {
            let r = crate::ideas::add_retry(ws, idea)?;
            ls.retried.push(root.clone());
            ops::event(ws, "research_retry", json!({"idea": root, "retry": r.id, "exp": a.exp}))?;
        }
    }
    Ok(())
}

/// After `PAYOFF_AFTER` research experiments: research vs strategist hit rate, to the user. The
/// share is never shrunk automatically.
fn payoff_review(ws: &Ws, ls: &mut LaneState) -> Result<()> {
    if ls.payoff_reviewed {
        return Ok(());
    }
    let att = memory::attributed(ws);
    let (rh, rn) = memory::hit_rate(&att, IdeaSource::Research);
    if rn < PAYOFF_AFTER {
        return Ok(());
    }
    let (sh, sn) = memory::hit_rate(&att, IdeaSource::Strategist);
    ls.payoff_reviewed = true;
    let body = format!(
        "After {rn} research experiments: research hit rate {rh}/{rn}, strategist {sh}/{sn}. The research share is unchanged; the full report is in the app (the competition's Ideas & Plan tab).",
    );
    ops::event(ws, "research_payoff_review", json!({"research": [rh, rn], "strategist": [sh, sn]}))?;
    ops::notify(&format!("hk {}: research payoff review", ws.slug), &body);
    Ok(())
}

/// The user's own question (`research.ask`): the same caps as the strategist's `research_ask`
/// (a decision hook, at most [`MAX_OPEN`] open, no near-duplicate, kill_by within 14 days), but
/// not the per-run ask limit. Queued for the researcher like an `ask` question. Err = refusal.
pub fn ask_user(ws: &Ws, text: &str, hook: &str, kill_by: Option<DateTime<Utc>>) -> std::result::Result<Question, String> {
    let text = text.trim();
    if text.chars().count() < 20 {
        return Err("a question needs at least 20 characters: say what decision it informs and under which constraint".into());
    }
    let hook = hook.trim();
    if hook.is_empty() {
        return Err("a question without a decision hook is refused: name the queued idea id (i0012) or \"plan\" it informs".into());
    }
    if hook != "plan" {
        match crate::ideas::get(ws, hook).map_err(|e| format!("{e:#}"))? {
            Some(i) if i.status == IdeaStatus::Queued => {}
            Some(i) => return Err(format!("decision hook {hook} is {:?}, not queued: hook a queued idea or \"plan\"", i.status).to_lowercase()),
            None => return Err(format!("decision hook '{}' is neither a queued idea id nor \"plan\"", super::guards::cut(hook, 20))),
        }
    }
    let t = now();
    let kill_by = kill_by.unwrap_or(t + CDuration::days(3));
    if kill_by <= t || kill_by - t > CDuration::days(14) {
        return Err("'kill_by' must be in the future and within 14 days".into());
    }
    let open = memory::open_questions(ws);
    if open.len() >= MAX_OPEN {
        return Err(format!("{} questions are already open (the limit is {MAX_OPEN}): {}", open.len(), open.iter().map(|q| q.id.as_str()).collect::<Vec<_>>().join(", ")));
    }
    if let Some(d) = open.iter().find(|o| crate::ideas::jaccard(&crate::ideas::tokens(&o.question), &crate::ideas::tokens(text)) >= 0.6) {
        return Err(format!("duplicate of open question {}: \"{}\"", d.id, super::guards::cut(&d.question, 120)));
    }
    let q = memory::new_question_by(ws, text, hook, Some(kill_by), "ask", "user").map_err(|e| format!("{e:#}"))?;
    let _ = ops::event(ws, "research_ask", json!({"question": q.id, "hook": hook, "by": "user"}));
    Ok(q)
}

/// Toggle the lane (A/B report).
pub fn set_enabled(ws: &Ws, on: bool) -> Result<()> {
    let mut ls = load(ws);
    if ls.enabled != on {
        ls.enabled = on;
        ls.toggles.push((now(), on));
        save(ws, &ls)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn end_of_run_contract() {
        let p = |ideas: &[&str], recs: &[(&str, &str)]| Produced { ideas: ideas.iter().map(|s| s.to_string()).collect(), records: recs.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect() };
        assert_eq!(contract(&p(&["i0003"], &[]), "ask"), "idea");
        assert_eq!(contract(&p(&[], &[("paper", "arXiv:1"), ("tombstone", "t0002")]), "ask"), "tombstone");
        assert_eq!(contract(&p(&[], &[("no_fit", "n0001")]), "trap"), "no_fit");
        assert_eq!(contract(&p(&[], &[("paper", "arXiv:1"), ("claim", "c0001")]), "ask"), "research_empty", "papers and claims alone are not an outcome");
        assert_eq!(contract(&p(&[], &[("missed", "m1")]), "sweep"), "sweep");
        assert_eq!(contract(&p(&["i1"], &[]), "sweep"), "research_empty");

        let mut q = Question { id: "q0001".into(), trigger: "ask".into(), status: "open".into(), ..Default::default() };
        settle(&mut q, "research_empty", &[]);
        assert_eq!((q.status.as_str(), q.empties, q.runs), ("open", 1, 1));
        for _ in 2..EMPTIES_TO_CLOSE {
            settle(&mut q, "research_empty", &[]);
            assert_eq!(q.status, "open");
        }
        settle(&mut q, "research_empty", &[]);
        assert_eq!(q.status, "closed", "EMPTIES_TO_CLOSE empties close the question for good");
        let mut q2 = Question { id: "q0002".into(), trigger: "trap".into(), status: "open".into(), ..Default::default() };
        settle(&mut q2, "idea", &["i0009".into()]);
        assert_eq!(q2.status, "answered");
        assert_eq!(q2.outcome, vec!["i0009".to_string(), "outcome:idea".to_string()]);
        let mut q3 = Question { id: "q0003".into(), trigger: "onboarding".into(), status: "open".into(), ..Default::default() };
        settle(&mut q3, "research_empty", &[]);
        assert_eq!(q3.status, "closed");
        // Interrupted runs neither answer nor count as empty; too many close the question.
        let mut q4 = Question { id: "q0004".into(), trigger: "onboarding".into(), status: "open".into(), ..Default::default() };
        settle(&mut q4, "interrupted", &[]);
        assert_eq!((q4.status.as_str(), q4.empties), ("open", 0), "an onboarding run cut short is asked again");
        for _ in 1..MAX_RUNS {
            settle(&mut q4, "interrupted", &[]);
        }
        assert_eq!(q4.status, "closed");
    }

    #[test]
    fn budgets() {
        assert!(budget_ok(0.0, 0, 3, false).is_ok());
        assert!(budget_ok(0.10, 0, 3, false).is_ok());
        assert!(budget_ok(0.90, 0, 3, false).is_ok(), "no five-hour share cap: the global governor bounds usage");
        assert!(budget_ok(0.0, 3, 3, false).unwrap_err().contains("3 of 3"));
        assert!(budget_ok(0.0, 3, 3, true).is_ok(), "the sweep is exempt from runs per day");
        assert!(budget_ok(0.0, 0, 0, false).is_err(), "no runs from T-7d");
        let rl = |f: f64, r: i64| crate::model::RateLimit { five_hour: Some(f), resets_at: Some(r), ..Default::default() };
        assert_eq!(run_fraction(Some(&rl(0.30, 10)), Some(&rl(0.36, 10))), (0.36 - 0.30, false));
        assert_eq!(run_fraction(Some(&rl(0.90, 10)), Some(&rl(0.05, 20))), (EST_RUN_FRACTION, true), "window rolled over: estimate");
        assert_eq!(run_fraction(None, Some(&rl(0.1, 1))), (EST_RUN_FRACTION, true));
        let g = tempfile::tempdir().unwrap();
        let t = Utc::now();
        memory::append(&global_runs_path(g.path()), &GlobalRun { ts: t - CDuration::hours(6), slug: "a".into(), five_hour: 0.5 }).unwrap();
        memory::append(&global_runs_path(g.path()), &GlobalRun { ts: t - CDuration::hours(1), slug: "b".into(), five_hour: 0.05 }).unwrap();
        assert!((five_hour_used(g.path(), t) - 0.05).abs() < 1e-9);
        let l1 = try_lock(g.path()).unwrap();
        assert!(try_lock(g.path()).is_none(), "one researcher at a time");
        drop(l1);
        assert!(try_lock(g.path()).is_some());
        assert_eq!(role_for("onboarding"), "researcher_light");
        assert_eq!(role_for("ask"), "researcher");
    }
}
