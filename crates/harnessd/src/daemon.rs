//! `hk run`: the per-competition loop clock (docs/m1-s2.md "Daemon").
//!
//! The next step is always chosen by this code, never left to a model: housekeeping → usage
//! governor → strategist triggers → next idea → step → auditor → apply verdict.

use crate::context;
use crate::engine::{self, WorkerSpec};
use crate::ideas;
use crate::model::*;
use crate::ops;
use crate::paths::{self, Ws};
use crate::server::{self, ServerCtx};
use crate::step;
use crate::store;
use anyhow::{bail, Result};
use chrono::Duration as CDuration;
use serde_json::json;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

const STRATEGIST_TOOLS: &[&str] = &["WebSearch", "WebFetch"];
const STRATEGIST_MCP: &[&str] = &[
    "goal_show", "plan_show", "ledger_query", "result_card", "ideas_list", "tombstones_list",
    "profile_show", "idea_propose", "plan_diff_propose", "kaggle_read",
];
const AUDITOR_TOOLS: &[&str] = &["Read", "Glob", "Grep"];
const AUDITOR_MCP: &[&str] = &["goal_show", "plan_show", "ledger_query", "result_card", "ideas_list", "tombstones_list", "verdict_submit"];

const STALL_TRIGGER: u32 = 3;
const DIVERGE_EVERY: u32 = 5;
const QUEUE_LOW: usize = 2;
const PLAN_VETO_H: i64 = 6;
const FIVE_HOUR_PAUSE: f64 = 0.85;
const SEVEN_DAY_PAUSE: f64 = 0.90;
/// Global cap on concurrent claude workers across all competitions.
const CLAUDE_SLOTS: usize = 3;

fn save_state(ws: &Ws, st: &State) -> Result<()> {
    store::save_json(&ws.state_json(), st)
}

// ---------- global worker slots (cross-competition cap) ----------

pub struct Slot(PathBuf);

impl Drop for Slot {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn pid_alive(pid: u32) -> bool {
    PathBuf::from(format!("/proc/{pid}")).exists()
}

/// Take one of CLAUDE_SLOTS lock files (O_EXCL create; stale locks of dead pids are reclaimed).
pub async fn acquire_slot() -> Result<Slot> {
    let dir = paths::hk_home().join("locks");
    paths::ensure_dir(&dir)?;
    let mut waited = false;
    loop {
        for i in 0..CLAUDE_SLOTS {
            let p = dir.join(format!("claude-slot-{i}.lock"));
            if let Ok(s) = std::fs::read_to_string(&p) {
                if let Ok(pid) = s.trim().parse::<u32>() {
                    if !pid_alive(pid) {
                        let _ = std::fs::remove_file(&p);
                    }
                }
            }
            if let Ok(mut f) = std::fs::OpenOptions::new().write(true).create_new(true).open(&p) {
                use std::io::Write;
                let _ = write!(f, "{}", std::process::id());
                return Ok(Slot(p));
            }
        }
        if !waited {
            println!("all {CLAUDE_SLOTS} claude slots busy; waiting");
            waited = true;
        }
        tokio::time::sleep(Duration::from_secs(30)).await;
    }
}

// ---------- role workers (strategist, auditor) ----------

struct RoleRun {
    ctx: Arc<ServerCtx>,
    outcome: engine::WorkerOutcome,
}

async fn run_role(ws: &Ws, comp: &Comp, role: &str, exp: &str, prompt: String) -> Result<RoleRun> {
    let (cfg, system, tools, mcp_tools, readonly, cwd) = match role {
        "strategist" => (
            comp.roles.strategist.clone(),
            context::STRATEGIST_SYSTEM,
            STRATEGIST_TOOLS,
            STRATEGIST_MCP,
            vec![],
            None,
        ),
        "auditor" => (
            comp.roles.auditor.clone(),
            context::AUDITOR_SYSTEM,
            AUDITOR_TOOLS,
            AUDITOR_MCP,
            vec![ws.work_dir()],
            Some(ws.work_dir()),
        ),
        other => bail!("unknown role {other}"),
    };
    let tag = format!("{role}-{}", now().format("%Y%m%d-%H%M%S"));
    let run_dir = ws.runs_dir().join(&tag);
    paths::ensure_dir(&run_dir)?;
    let rt = paths::runtime_dir();
    paths::ensure_dir(&rt)?;
    let socket = rt.join(format!("{}-{tag}.sock", ws.slug));
    let ctx = Arc::new(ServerCtx::new(ws.clone(), comp.clone(), role, exp));
    let handle = server::serve(socket.clone(), ctx.clone()).await?;
    let home = paths::home_dir();
    let spec = WorkerSpec {
        role: role.into(),
        model: cfg.model.clone(),
        effort: cfg.effort.clone(),
        system_prompt: system.to_string(),
        prompt,
        tools: tools.iter().map(|s| s.to_string()).collect(),
        mcp_tools: mcp_tools.iter().map(|s| s.to_string()).collect(),
        max_turns: cfg.max_turns,
        cwd: cwd.unwrap_or_else(|| run_dir.clone()),
        writable: vec![],
        readonly,
        hidden: vec![paths::hk_home(), home.join(".kaggle")],
        socket: socket.clone(),
        resume: None,
        run_dir,
        timeout: Duration::from_secs(40 * 60),
        hook_exe: std::env::current_exe()?,
        limits: None,
    };
    let _slot = acquire_slot().await?;
    println!("  {role}: running ({} / {})", spec.model, spec.effort);
    let res = engine::run_worker(&spec).await;
    handle.abort();
    let _ = std::fs::remove_file(&socket);
    let outcome = res?;
    if let Some(rl) = &outcome.rate_limit {
        let mut st = context::load_state(ws)?;
        st.last_rate = Some(rl.clone());
        save_state(ws, &st)?;
    }
    if let Some(v) = &outcome.init_violation {
        ops::event(ws, "init_violation", json!({"role": role, "violation": v}))?;
        ops::notify(&format!("hk {}: worker killed", ws.slug), &format!("{role} failed the fail-closed check: {v}"));
    }
    Ok(RoleRun { ctx, outcome })
}

/// Run the strategist; open a plan-diff gate if it proposed one.
pub async fn run_strategist(ws: &Ws, reason: &str, diverge: bool) -> Result<u32> {
    let comp = ops::load_comp(ws)?;
    let brief = context::strategist_brief(ws, &comp, reason, diverge)?;
    println!("strategist: {reason}{}", if diverge { " (diverge)" } else { "" });
    let r = run_role(ws, &comp, "strategist", "", brief).await?;
    let proposed = r.ctx.proposed.lock().unwrap().clone();
    let diff = r.ctx.plan_diff.lock().unwrap().take();
    let mut st = context::load_state(ws)?;
    st.strategist_runs += 1;
    st.last_strategist = Some(now());
    st.last_proposals = proposed.len() as u32;
    st.exps_since_strategist = 0;
    st.champion_changed = false;
    if reason.starts_with("stall") {
        st.stall = 0;
    }
    save_state(ws, &st)?;
    ops::event(
        ws,
        "strategist_done",
        json!({"reason": reason, "diverge": diverge, "proposed": proposed, "plan_diff": diff.is_some(),
               "subtype": r.outcome.subtype, "usage": r.outcome.usage}),
    )?;
    if let Some(d) = diff {
        let plan = context::load_plan(ws)?;
        if plan.bet.is_empty() {
            // No plan yet: nothing to drift from. Apply now and tell the user.
            store::save_json(&ws.plan_json(), &d.proposed)?;
            ops::event(ws, "plan_applied", json!({"diff": d, "via": "first plan"}))?;
            ops::notify(&format!("hk {}: first plan set", ws.slug), &d.proposed.bet);
        } else {
            let due = now() + CDuration::hours(PLAN_VETO_H);
            let id = ops::open_gate(
                ws,
                "plan_diff",
                &format!("Plan change (auto-applies {}): {}", due.format("%m-%d %H:%M UTC"), d.proposed.bet.chars().take(80).collect::<String>()),
                json!({"diff": d, "due": due}),
            )?;
            ops::notify(&format!("hk {}: plan change proposed ({id})", ws.slug), &format!("Veto with `hk gate reject {} {id}` within {PLAN_VETO_H} h", ws.slug));
        }
    }
    println!("strategist: {} ideas accepted", proposed.len());
    Ok(proposed.len() as u32)
}

/// Audit one scored experiment and apply the verdict.
pub async fn run_auditor(ws: &Ws, row: &LedgerRow) -> Result<Option<Verdict>> {
    let comp = ops::load_comp(ws)?;
    let brief = context::auditor_brief(ws, &comp, &row.exp, row.parent.as_deref())?;
    let r = run_role(ws, &comp, "auditor", &row.exp, brief).await?;
    let verdict = r.ctx.verdict.lock().unwrap().take();
    let Some(v) = verdict else {
        ops::event(ws, "audit_missing", json!({"exp": row.exp, "subtype": r.outcome.subtype}))?;
        println!("  auditor: no verdict ({})", r.outcome.subtype);
        return Ok(None);
    };
    apply_verdict(ws, row, &v)?;
    Ok(Some(v))
}

pub fn apply_verdict(ws: &Ws, row: &LedgerRow, v: &Verdict) -> Result<()> {
    store::append_jsonl(&ws.root.join("audits.jsonl"), &json!({"ts": now(), "verdict": v}))?;
    let unsound = v.verdict == VerdictKind::Fail || v.leakage == Leakage::Confirmed;
    if unsound {
        let mut st = context::load_state(ws)?;
        if st.champion.as_ref().map(|c| c.exp == row.exp).unwrap_or(false) {
            st.champion = st.prev_champion.take();
            save_state(ws, &st)?;
            ops::event(ws, "champion_revoked", json!({"exp": row.exp, "restored": st.champion.as_ref().map(|c| &c.exp)}))?;
            ops::notify(&format!("hk {}: champion {} revoked", ws.slug, row.exp), &v.notes.chars().take(200).collect::<String>());
        }
        ops::event(ws, "audit_failed", json!({"exp": row.exp, "leakage": v.leakage, "notes": v.notes}))?;
    }
    if let Some(t) = &v.tombstone {
        let tb = ideas::add_tombstone(ws, &t.claim, &t.reason, vec![row.exp.clone()], "auditor")?;
        println!("  auditor: tombstone {} — {}", tb.id, t.claim);
    }
    let mut added = 0;
    for d in &v.ideas {
        if let Ok(Ok(_)) = ideas::add(ws, d.clone(), IdeaSource::Auditor) {
            added += 1;
        }
    }
    println!(
        "  auditor: {:?}, leakage {:?}, claims {} , {added} ideas added",
        v.verdict,
        v.leakage,
        if v.claims_ok { "ok" } else { "NOT SUPPORTED" }
    );
    Ok(())
}

// ---------- housekeeping ----------

fn apply_due_plan_diffs(ws: &Ws) -> Result<()> {
    for g in ops::gates(ws)?.values() {
        if g.kind != "plan_diff" || g.status != GateStatus::Open {
            continue;
        }
        let due = g.data.get("due").and_then(|d| serde_json::from_value::<chrono::DateTime<chrono::Utc>>(d.clone()).ok());
        if due.map(|d| d <= now()).unwrap_or(false) {
            ops::apply_plan_diff(ws, g, "veto window passed")?;
        }
    }
    Ok(())
}

fn escalate_overdue(ws: &Ws) -> Result<()> {
    let mut st = context::load_state(ws)?;
    let mut changed = false;
    for i in ideas::overdue_user_ideas(ws, now())? {
        if st.escalated.contains(&i.id) {
            continue;
        }
        ops::event(ws, "user_idea_overdue", json!({"id": i.id, "text": i.draft.text}))?;
        ops::notify(&format!("hk {}: your idea {} is overdue", ws.slug, i.id), &i.draft.text);
        st.escalated.push(i.id.clone());
        changed = true;
    }
    if changed {
        save_state(ws, &st)?;
    }
    Ok(())
}

/// Some(seconds to sleep) when the usage governor says pause.
fn governor_pause(st: &State) -> Option<(u64, String)> {
    let rl = st.last_rate.as_ref()?;
    let nowts = now().timestamp();
    if let Some(u) = rl.seven_day {
        if u >= SEVEN_DAY_PAUSE {
            return Some((6 * 3600, format!("seven-day usage at {:.0}%", u * 100.0)));
        }
    }
    if let Some(u) = rl.five_hour {
        if u >= FIVE_HOUR_PAUSE {
            let until = rl.resets_at.unwrap_or(nowts + 1800);
            if until > nowts {
                return Some(((until - nowts) as u64 + 60, format!("five-hour usage at {:.0}%", u * 100.0)));
            }
        }
    }
    None
}

fn strategist_trigger(ws: &Ws, st: &State) -> Result<Option<(String, bool)>> {
    if st.strategist_runs == 0 {
        return Ok(Some(("onboarding: first look at the competition".into(), false)));
    }
    let queued = ideas::list(ws)?.into_iter().filter(|i| i.status == IdeaStatus::Queued).count();
    let recent_empty = st.last_proposals == 0
        && st.last_strategist.map(|t| now() - t < CDuration::minutes(30)).unwrap_or(false);
    if queued < QUEUE_LOW && !recent_empty {
        return Ok(Some((format!("queue low ({queued} queued)"), false)));
    }
    if st.champion_changed {
        return Ok(Some(("new champion: re-plan around it".into(), false)));
    }
    if st.stall >= STALL_TRIGGER {
        return Ok(Some((format!("stall: {} scored experiments without a promotion", st.stall), true)));
    }
    if st.exps_since_strategist >= DIVERGE_EVERY {
        return Ok(Some((format!("periodic review after {} experiments", st.exps_since_strategist), true)));
    }
    let plan = context::load_plan(ws)?;
    if let Some(r) = plan.review_at.as_deref() {
        if let Ok(d) = chrono::NaiveDate::parse_from_str(r.get(..10).unwrap_or(r), "%Y-%m-%d") {
            if now().date_naive() >= d && st.last_strategist.map(|t| t.date_naive() < d).unwrap_or(true) {
                return Ok(Some((format!("plan review date {r}"), false)));
            }
        }
    }
    Ok(None)
}

fn idea_prompt_text(i: &Idea) -> String {
    let mut t = i.draft.text.clone();
    if !i.draft.mechanism.is_empty() {
        t.push_str(&format!("\nMechanism (why it should work): {}", i.draft.mechanism));
    }
    if !i.draft.test.is_empty() {
        t.push_str(&format!("\nPre-registered test: {}", i.draft.test));
    }
    if !i.draft.refs.is_empty() {
        t.push_str(&format!("\nRefs: {}", i.draft.refs.join("; ")));
    }
    if i.source == IdeaSource::User {
        t.push_str("\n(This idea comes from the user. Implement it faithfully; if it can't work, show why in your notes.)");
    }
    t
}

/// One loop iteration. Returns a sleep hint in seconds (0 = continue immediately).
pub async fn tick(ws: &Ws) -> Result<u64> {
    let comp = ops::load_comp(ws)?;
    if !comp.approved {
        bail!("the mission gate is not approved yet");
    }
    if !ws.split_dir().join("split.json").exists() && comp.scorer == ScorerType::Holdout {
        step::split(ws).await?;
    }
    apply_due_plan_diffs(ws)?;
    escalate_overdue(ws)?;
    let st = context::load_state(ws)?;
    if st.paused {
        println!("paused (`hk comp resume {}`)", ws.slug);
        return Ok(300);
    }
    let stale = st.frontier.updated.map(|t| now() - t > CDuration::hours(24)).unwrap_or(true);
    if stale {
        if let Err(e) = ops::frontier(ws).await {
            println!("frontier refresh failed: {e:#}");
        }
    }
    if let Some((secs, why)) = governor_pause(&st) {
        ops::event(ws, "governor_pause", json!({"seconds": secs, "why": why}))?;
        ops::notify(&format!("hk {}: pausing", ws.slug), &format!("{why}; sleeping {} min", secs / 60));
        println!("governor: {why}; sleeping {} min", secs / 60);
        return Ok(secs);
    }
    if let Some((reason, diverge)) = strategist_trigger(ws, &st)? {
        run_strategist(ws, &reason, diverge).await?;
        return Ok(0);
    }
    let Some(idea) = ideas::pick_next(ws, st.since_user, now())? else {
        println!("queue empty and the strategist proposed nothing recently; sleeping 10 min");
        ops::event(ws, "idle", json!({"why": "queue empty"}))?;
        return Ok(600);
    };
    ideas::set_status(ws, &idea.id, IdeaStatus::Running, None, None)?;
    let text = idea_prompt_text(&idea);
    let row = {
        let _slot = acquire_slot().await?;
        step::step(ws, &text, idea.draft.parent.as_deref()).await
    };
    let row = match row {
        Ok(r) => r,
        Err(e) => {
            ideas::set_status(ws, &idea.id, IdeaStatus::Queued, None, Some(&format!("harness error, requeued: {e:#}")))?;
            ops::event(ws, "step_error", json!({"idea": idea.id, "error": format!("{e:#}")}))?;
            return Ok(300);
        }
    };
    let outcome = format!(
        "{:?}{}",
        row.status,
        row.holdout.map(|h| format!(" holdout {h:.5}")).unwrap_or_default()
    );
    ideas::set_status(ws, &idea.id, IdeaStatus::Done, Some(&row.exp), Some(&outcome))?;
    let mut st = context::load_state(ws)?;
    st.exps_since_strategist += 1;
    st.since_user = if idea.source == IdeaSource::User { 0 } else { st.since_user + 1 };
    save_state(ws, &st)?;
    let mut verdict = None;
    if row.status == ExpStatus::Scored {
        match run_auditor(ws, &row).await {
            Ok(v) => verdict = v,
            Err(e) => {
                println!("auditor error: {e:#}");
                ops::event(ws, "audit_error", json!({"exp": row.exp, "error": format!("{e:#}")}))?;
            }
        }
    }
    // A new champion needs an LB probe (§8.3). The submission itself stays a user gate.
    let still_champion = context::load_state(ws)?.champion.map(|c| c.exp == row.exp).unwrap_or(false);
    let audited_ok = verdict.as_ref().map(|v| v.verdict != VerdictKind::Fail && v.leakage != Leakage::Confirmed).unwrap_or(false);
    if row.champion && still_champion && audited_ok && comp.scorer != ScorerType::LbOnly {
        match ops::submit_request(ws, &row.exp) {
            Ok(id) => ops::notify(
                &format!("hk {}: new champion {}", ws.slug, row.exp),
                &format!("LB probe ready: `hk gate approve {} {id}`", ws.slug),
            ),
            Err(e) => println!("no LB probe gate for {}: {e:#}", row.exp),
        }
    }
    Ok(0)
}

pub async fn run(ws: &Ws, once: bool) -> Result<()> {
    ops::event(ws, "daemon_start", json!({"pid": std::process::id(), "once": once}))?;
    loop {
        let sleep = match tick(ws).await {
            Ok(s) => s,
            Err(e) => {
                println!("tick error: {e:#}");
                ops::event(ws, "tick_error", json!({"error": format!("{e:#}")}))?;
                ops::notify(&format!("hk {}: loop error", ws.slug), &format!("{e:#}"));
                if once {
                    return Err(e);
                }
                300
            }
        };
        if once {
            return Ok(());
        }
        if sleep > 0 {
            tokio::time::sleep(Duration::from_secs(sleep)).await;
        }
    }
}
