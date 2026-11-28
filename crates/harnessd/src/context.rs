//! Prompt assembly: goal block, plan, briefs, system prompts.
//!
//! Order of a worker's context (architecture §6.1): system prompt (cache-stable) → stable
//! competition context → goal block (volatile) → one brief → state slice → closing restatement.

use crate::model::{Comp, Direction, LedgerRow, Plan, State};
use crate::paths::Ws;
use crate::store;
use anyhow::Result;

pub const EXPERIMENTER_SYSTEM: &str = include_str!("../../../prompts/experimenter.md");

/// Minimum holdout gain for a new champion in S1 (S2 replaces this with the acceptance rule).
pub const MIN_EFFECT: f64 = 0.0;

pub fn load_state(ws: &Ws) -> Result<State> {
    if ws.state_json().exists() {
        store::load_json(&ws.state_json())
    } else {
        Ok(State { phase: "onboard".into(), ..Default::default() })
    }
}

pub fn load_plan(ws: &Ws) -> Result<Plan> {
    if ws.plan_json().exists() {
        store::load_json(&ws.plan_json())
    } else {
        Ok(Plan::default())
    }
}

fn fmt(v: Option<f64>) -> String {
    v.map(|x| format!("{x:.5}")).unwrap_or_else(|| "none yet".into())
}

fn dir_word(d: Direction) -> &'static str {
    match d {
        Direction::Max => "higher is better",
        Direction::Min => "lower is better",
    }
}

/// Full goal block (multi-line): objective, champion, frontier, gap, phase, next acceptance criterion.
pub fn goal_block(ws: &Ws, comp: &Comp) -> Result<String> {
    let st = load_state(ws)?;
    let champ_holdout = st.champion.as_ref().map(|c| c.holdout);
    let champ_lb = st.champion.as_ref().and_then(|c| c.lb);
    let top3 = st.frontier.top3_lb;
    let gap = match (champ_lb, top3) {
        (Some(lb), Some(t)) => format!("{:+.5} (LB vs top-3; positive = ahead)", comp.direction.gain(lb, t)),
        _ => "unknown until the champion has an LB probe".into(),
    };
    let next = match &st.champion {
        Some(c) => format!(
            "beat the champion {} holdout {:.5} ({}), with a gain > {MIN_EFFECT}",
            c.exp,
            c.holdout,
            dir_word(comp.direction)
        ),
        None => "produce the first valid, scored solution".into(),
    };
    let transfer = if st.transfer.is_empty() {
        "no CV/LB points yet".to_string()
    } else {
        st.transfer
            .iter()
            .rev()
            .take(3)
            .map(|t| format!("{} holdout {:.5} → LB {:.5}", t.exp, t.holdout, t.lb))
            .collect::<Vec<_>>()
            .join("; ")
    };
    Ok(format!(
        "GOAL BLOCK\n\
         - Objective: {target} in Kaggle competition `{c}`. Metric: {m} ({d}).\n\
         - Real progress = holdout gain that transfers to the leaderboard. A strong local score with a large LB gap is an alarm, not success.\n\
         - Champion: {champ} | holdout {h} | LB {lb}\n\
         - Frontier: top-3 LB {t3} | best public notebook {bp}\n\
         - Gap to top-3: {gap}\n\
         - CV→LB transfer: {transfer}\n\
         - Phase: {phase}\n\
         - Next acceptance criterion: {next}",
        target = comp.target,
        c = comp.competition,
        m = comp.metric,
        d = dir_word(comp.direction),
        champ = st.champion.as_ref().map(|c| c.exp.as_str()).unwrap_or("none"),
        h = fmt(champ_holdout),
        lb = fmt(champ_lb),
        t3 = fmt(top3),
        bp = fmt(st.frontier.best_public),
        phase = st.phase,
    ))
}

/// One-line goal reminder for hooks.
pub fn goal_line(ws: &Ws, comp: &Comp) -> Result<String> {
    let st = load_state(ws)?;
    let champ = match &st.champion {
        Some(c) => format!("champion {} holdout {:.5}", c.exp, c.holdout),
        None => "no champion yet".into(),
    };
    Ok(format!(
        "GOAL: {} on `{}` ({}, {}); {champ}; top-3 LB {}. Stay on the brief; real progress is holdout gain that transfers to LB.",
        comp.target,
        comp.competition,
        comp.metric,
        dir_word(comp.direction),
        fmt(st.frontier.top3_lb)
    ))
}

/// The live plan as text.
pub fn plan_text(ws: &Ws) -> Result<String> {
    let p = load_plan(ws)?;
    if p.bet.is_empty() {
        return Ok("PLAN: none set yet (S1). Work from the brief.".into());
    }
    Ok(format!(
        "PLAN\n- Current bet: {}\n- Champion family: {}\n- Kill criterion: {}\n- Next review: {}",
        p.bet,
        p.champion_family,
        p.kill_criterion,
        p.review_at.as_deref().unwrap_or("not set")
    ))
}

/// Stable competition context (contract digest). Cache-stable within a phase.
pub fn contract_digest(comp: &Comp) -> String {
    let oos = if comp.out_of_scope.is_empty() { "none listed".into() } else { comp.out_of_scope.join("; ") };
    format!(
        "COMPETITION CONTRACT\n\
         - Kaggle competition: `{}` | task: {:?} | metric: {} ({})\n\
         - Columns: id `{}`, target(s) `{}`\n\
         - Files (read only through the kit, never directly): {}, {}, {}\n\
         - Holdout: {:.0}% of train, hidden from you; {} folds over the rest (`hk.folds`).\n\
         - Out of scope: {}",
        comp.competition,
        comp.task,
        comp.metric,
        dir_word(comp.direction),
        comp.id_col,
        comp.target_cols.join(", "),
        comp.train_file,
        comp.test_file,
        comp.sample_submission,
        comp.holdout_frac * 100.0,
        comp.n_folds,
        oos
    )
}

fn parent_slice(ws: &Ws, parent: Option<&str>) -> Result<String> {
    let Some(p) = parent else {
        return Ok("PARENT: none (fresh solution).".into());
    };
    let card = ws.cards_dir().join(format!("{p}.json"));
    let body = if card.exists() {
        store::tail(&std::fs::read_to_string(card)?, 3000)
    } else {
        "(no result card)".into()
    };
    Ok(format!(
        "PARENT {p}: its code is at `{p}/solution.py` (read it first; build on it, don't restart).\nResult card:\n{body}"
    ))
}

fn recent_ledger(ws: &Ws, n: usize) -> Result<String> {
    let rows: Vec<LedgerRow> = store::read_jsonl(&ws.ledger())?;
    if rows.is_empty() {
        return Ok("LEDGER: empty.".into());
    }
    let mut out = String::from("RECENT LEDGER (newest first):\n");
    for r in rows.iter().rev().take(n) {
        let idea: String = r.idea.chars().take(90).collect();
        out.push_str(&format!(
            "- {} {:?} holdout {} {}: {}\n",
            r.exp,
            r.status,
            r.holdout.map(|h| format!("{h:.5}")).unwrap_or("-".into()),
            if r.champion { "[champion]" } else { "" },
            idea
        ));
    }
    Ok(out)
}

/// The experimenter's first message: stable context → goal → brief → state slice → closing restatement.
pub fn experimenter_brief(ws: &Ws, comp: &Comp, exp: &str, idea: &str, parent: Option<&str>) -> Result<String> {
    Ok(format!(
        "{contract}\n\n{plan}\n\n{goal}\n\n\
         BRIEF ({exp})\n\
         Idea to test: {idea}\n\n\
         Deliverable: write `{exp}/solution.py` (relative to your cwd) defining\n\
         `fit(train, unlabeled)` → model and `predict(model, features)` → predictions, using `import hk` for\n\
         columns, folds, metric and seeding (see the kit API in your instructions).\n\
         Check it locally with `python3 _sample/run_local.py {exp}/solution.py` (small labelled sample, no holdout).\n\
         When it runs cleanly, call the `experiment_submit` tool with notes: what you built, internal CV if\n\
         you measured it, and any observations or surprises (these feed the idea queue).\n\
         If experiment_submit returns lint problems, fix them and call it again.\n\
         Stop right after an accepted submit. The harness runs the smoke and full kernels and scores the holdout;\n\
         if the run fails you will be resumed with the log tail.\n\n\
         {limits}\n\n{parent}\n\n{ledger}\n\n\
         REMINDER: {goal_line} Your task now: implement and submit `{exp}` for the idea above.",
        limits = {
            let (n, l) = crate::limits::active_now(&crate::limits::load()?);
            crate::limits::brief_line(&n, &l)
        },
        contract = contract_digest(comp),
        plan = plan_text(ws)?,
        goal = goal_block(ws, comp)?,
        parent = parent_slice(ws, parent)?,
        ledger = recent_ledger(ws, 5)?,
        goal_line = goal_line(ws, comp)?,
    ))
}

/// Follow-up message when a kernel run fails and the same session is resumed to debug.
pub fn debug_message(exp: &str, stage: &str, error: &str, log_tail: &str) -> String {
    format!(
        "The {stage} kernel for `{exp}` failed.\n\nError:\n{}\n\nLog tail:\n{}\n\n\
         Find the cause, fix `{exp}/solution.py`, re-check it locally, and call `experiment_submit` again.\n\
         If the idea itself cannot work, say so in the submit notes instead of patching around it.",
        store::tail(error, 3000),
        store::tail(log_tail, 4000)
    )
}

pub const STRATEGIST_SYSTEM: &str = include_str!("../../../prompts/strategist.md");
pub const AUDITOR_SYSTEM: &str = include_str!("../../../prompts/auditor.md");

/// The strategist's brief. `reason` is the wake trigger.
pub fn strategist_brief(ws: &Ws, comp: &Comp, reason: &str, diverge: bool) -> Result<String> {
    let ideas = crate::ideas::list(ws)?;
    let queued: Vec<_> = ideas.iter().filter(|i| i.status == crate::model::IdeaStatus::Queued).collect();
    let user_q = queued.iter().filter(|i| i.source == crate::model::IdeaSource::User).count();
    let tomb = crate::ideas::tombstones(ws)?.len();
    let diverge_txt = if diverge {
        "\nDIVERGE: propose at least two ideas from outside the current champion family.\n"
    } else {
        ""
    };
    Ok(format!(
        "{contract}\n\n{plan}\n\n{goal}\n\n\
         STRATEGIST BRIEF\n\
         Why you were woken: {reason}.{diverge_txt}\n\
         Queue: {nq} queued ideas ({user_q} from the user, who has a reserved share), {tomb} tombstones.\n\
         Task: read the evidence (ledger, result cards, ideas, tombstones, data profile, Kaggle discussions and\n\
         public notebooks, papers), then add the ideas the evidence supports with `idea_propose` (aim for 3-6\n\
         strong ones, each with mechanism, pre-registered test, family and refs), and propose a plan diff only if\n\
         the evidence says the plan is wrong or missing. Then stop with a short summary.\n\n\
         {ledger}\n\n\
         REMINDER: {goal_line} Your task now: decide what is worth testing next, and why.",
        contract = contract_digest(comp),
        plan = plan_text(ws)?,
        goal = goal_block(ws, comp)?,
        nq = queued.len(),
        ledger = recent_ledger(ws, 10)?,
        goal_line = goal_line(ws, comp)?,
    ))
}

/// Unified diff of an experiment's solution against its parent's (bounded), or the full file.
pub fn solution_diff(ws: &Ws, exp: &str, parent: Option<&str>) -> String {
    let cur = ws.exp_dir(exp).join("solution.py");
    if let Some(p) = parent {
        let prev = ws.exp_dir(p).join("solution.py");
        if let Ok(out) = std::process::Command::new("diff").arg("-u").arg(&prev).arg(&cur).output() {
            let d = String::from_utf8_lossy(&out.stdout).to_string();
            return format!("DIFF {p} → {exp}:\n{}", store::tail(&d, 8000));
        }
    }
    let src = std::fs::read_to_string(&cur).unwrap_or_else(|e| format!("(unreadable: {e})"));
    format!("SOLUTION {exp} (no parent):\n{}", store::tail(&src, 8000))
}

/// The auditor's brief for one scored experiment.
pub fn auditor_brief(ws: &Ws, comp: &Comp, exp: &str, parent: Option<&str>) -> Result<String> {
    let card_p = ws.cards_dir().join(format!("{exp}.json"));
    let card = std::fs::read_to_string(&card_p).unwrap_or_else(|_| "(no card)".into());
    Ok(format!(
        "{contract}\n\n{goal}\n\n\
         AUDIT BRIEF ({exp})\n\
         Audit experiment `{exp}`. Its code is `{exp}/solution.py` (read-only for you; other experiments are\n\
         readable too). The harness result card (harness-computed scores, worker notes, log tail):\n{card}\n\n\
         {diff}\n\n\
         Check leakage, claims and outcome as your instructions say, then call `verdict_submit` once and stop.\n\n\
         REMINDER: {goal_line} Your task now: audit `{exp}`.",
        contract = contract_digest(comp),
        goal = goal_block(ws, comp)?,
        card = store::tail(&card, 4000),
        diff = solution_diff(ws, exp, parent),
        goal_line = goal_line(ws, comp)?,
    ))
}
