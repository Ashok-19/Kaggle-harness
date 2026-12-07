//! Workspace operations behind the `hk` CLI: contract, gates, status, submissions, frontier.

use crate::context;
use crate::kjobs::Kaggle;
use crate::model::*;
use crate::paths::Ws;
use crate::store;
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::time::Duration;

// ---------- hooks: the seams the main thread wires git / Slack / usage into ----------

/// Things that happened in the loop. Fired synchronously right after the fact is persisted.
#[derive(Clone, Debug, serde::Serialize)]
#[serde(tag = "happening", rename_all = "snake_case")]
pub enum Happening {
    /// A ledger row was appended (once per exp).
    LedgerRow { exp: String, idea_id: Option<String>, status: ExpStatus, holdout: Option<f64>, champion: bool },
    NewChampion { exp: String, holdout: f64, previous: Option<String> },
    ChampionRevoked { exp: String, restored: Option<String> },
    /// A file went to Kaggle. `via`: "user" | "auto" | "final_default" | "final_user".
    Submitted { exp: String, gate: String, via: String, message: String },
    LbScore { exp: String, holdout: Option<f64>, lb: f64 },
    GateOpened { id: String, kind: String, summary: String },
    GateDecided { id: String, kind: String, status: GateStatus },
    PlanApplied { gate: Option<String>, via: String },
    PhaseChanged { from: Option<String>, to: String },
    FinalPicks { gate: String, picks: Vec<String>, due: chrono::DateTime<chrono::Utc> },
    BankPruned { exps: Vec<String>, freed_bytes: u64 },
}

pub type Hook = Box<dyn Fn(&Ws, &Happening) + Send + Sync>;

static HOOKS: std::sync::Mutex<Vec<Hook>> = std::sync::Mutex::new(Vec::new());

/// Register a hook (git commit, Slack post, ...). Hooks must not block for long.
#[allow(dead_code)]
pub fn add_hook(h: Hook) {
    HOOKS.lock().unwrap().push(h);
}

pub fn fire(ws: &Ws, h: &Happening) {
    for f in HOOKS.lock().unwrap().iter() {
        f(ws, h);
    }
}

pub fn load_comp(ws: &Ws) -> Result<Comp> {
    let c: Comp = store::load_json(&ws.comp_json())?;
    if c.schema > COMP_SCHEMA {
        bail!("{} has schema {} but this hk knows only {} (written by a newer hk; upgrade)", ws.comp_json().display(), c.schema, COMP_SCHEMA);
    }
    Ok(c)
}

pub fn event(ws: &Ws, kind: &str, data: Value) -> Result<()> {
    crate::events::append(ws, &Event { ts: now(), kind: kind.into(), data })
}

pub fn mission_md(c: &Comp) -> String {
    if let Some(o) = &c.objective {
        return format!(
            "# Mission: {slug}\n\n\
             Objective contract. Approved by the user; agents cannot edit it.\n\n\
             | Field | Value |\n|---|---|\n\
             | Competition | `{comp}` |\n\
             | Target | {target} |\n\
             | Scorer | exact_objective (evaluator `{ev}`, sha {esha}) |\n\
             | Metric | {metric} ({dir:?}): geomean over tasks of reference / cost |\n\
             | Tasks | {tasks} |\n\
             | Reference costs | {refs} |\n\
             | Data sha | {dsha} |\n\
             | Docker image | {img} |\n\
             | Verification | desktop: {desk}; Kaggle: the rest. Smoke, full if smoke < {gate}x champion, then {na} hidden audit salts |\n\
             | Promotion | all audit salts pass at full shots; worst-salt cost beats the champion by > {mg:e} relative and the salt spread |\n\
             | Lanes | {lanes} build kernels + 1 verify kernel |\n\
             | Daily submission cap | {cap} (2 kept in reserve; the first probe and the finals are user gates) |\n\
             | Deadline | {deadline} |\n\n\
             ## Definition of progress\n\n\
             A lower verified cost on some task, at every hidden salt, that the leaderboard confirms (one-task-delta probes).\n\n\
             ## Out of scope\n\n{oos}\n",
            slug = c.slug,
            comp = c.competition,
            target = c.target,
            ev = o.evaluator,
            esha = &o.evaluator_sha[..12.min(o.evaluator_sha.len())],
            metric = c.metric,
            dir = c.direction,
            tasks = o.tasks.join(", "),
            refs = o.reference_costs.iter().map(|(k, v)| format!("{k} {v}")).collect::<Vec<_>>().join("; "),
            dsha = o.data_sha.as_deref().map(|s| &s[..12.min(s.len())]).unwrap_or("not measured yet"),
            img = o.docker_image.as_deref().unwrap_or("default (not pinned)"),
            desk = o.desktop_tasks.join(", "),
            gate = o.smoke_gate,
            na = o.audit_salts.max(8),
            mg = o.min_rel_gain,
            lanes = o.build_lanes,
            cap = c.daily_submission_cap,
            deadline = c.final_deadline.as_deref().or(c.deadline.as_deref()).unwrap_or("not set"),
            oos = if c.out_of_scope.is_empty() { "- none listed".to_string() } else { c.out_of_scope.iter().map(|s| format!("- {s}")).collect::<Vec<_>>().join("\n") },
        );
    }
    format!(
        "# Mission: {slug}\n\n\
         Objective contract. Approved by the user; agents cannot edit it.\n\n\
         | Field | Value |\n|---|---|\n\
         | Competition | `{comp}` |\n\
         | Target | {target} |\n\
         | Metric | {metric} ({dir:?}) |\n\
         | Scorer type | {scorer:?} |\n\
         | Task | {task:?} |\n\
         | Id / target columns | `{id}` / `{tg}` |\n\
         | Files | {tr}, {te}, {ss} |\n\
         | Holdout | {ho:.0}% of train, {nf} folds over the rest, seed {seed} |\n\
         | Daily submission cap | {cap} (final 2 picks are always a user gate) |\n\
         | Automatic LB probes | {probe} |\n\
         | Deadline | {deadline} |\n\
         | Experimenter | {em} / {ee}, max {mt} turns |\n\n\
         ## Definition of progress\n\n\
         Holdout gain over the champion, scored by the harness, that transfers to the leaderboard. Each new champion family needs one LB probe. A strong holdout score with a large LB gap is an alarm.\n\n\
         ## Out of scope\n\n{oos}\n",
        slug = c.slug,
        comp = c.competition,
        target = c.target,
        metric = c.metric,
        dir = c.direction,
        scorer = c.scorer,
        task = c.task,
        id = c.id_col,
        tg = c.target_cols.join(", "),
        tr = c.train_file,
        te = c.test_file,
        ss = c.sample_submission,
        ho = c.holdout_frac * 100.0,
        nf = c.n_folds,
        seed = c.seed,
        cap = c.daily_submission_cap,
        probe = if c.autonomy.auto_lb_probe { format!("ON: audited new champions are submitted without asking, up to {} a day (cap minus reserve {}{})", c.autonomy.max_probes_per_day.map(|m| m.min(c.daily_submission_cap.saturating_sub(c.autonomy.submission_reserve))).unwrap_or(c.daily_submission_cap.saturating_sub(c.autonomy.submission_reserve)), c.autonomy.submission_reserve, c.autonomy.max_probes_per_day.map(|m| format!(", probe limit {m}")).unwrap_or_default()) + &c.autonomy.reserve_opens_utc_hour.map(|h| format!("; from {h:02}:00 UTC until the daily reset the reserve opens to automatic probes")).unwrap_or_default() } else { "off: every LB probe is a submit gate".to_string() },
        deadline = c.deadline.as_deref().unwrap_or("not set"),
        em = crate::roles::resolve("experimenter", Some(c)).cfg.model,
        ee = crate::roles::resolve("experimenter", Some(c)).cfg.effort,
        mt = crate::roles::resolve("experimenter", Some(c)).cfg.max_turns,
        oos = if c.out_of_scope.is_empty() { "- none listed".to_string() } else { c.out_of_scope.iter().map(|s| format!("- {s}")).collect::<Vec<_>>().join("\n") },
    )
}

pub fn comp_new(comp: Comp) -> Result<Ws> {
    let ws = Ws::create(&comp.slug)?;
    store::save_json(&ws.comp_json(), &comp)?;
    store::write_atomic(&ws.mission_md(), mission_md(&comp).as_bytes())?;
    store::save_json(&ws.state_json(), &State { phase: "onboard".into(), ..Default::default() })?;
    store::save_json(&ws.plan_json(), &Plan::default())?;
    open_gate(&ws, "mission", "Approve the objective contract (mission.md)", json!({}))?;
    event(&ws, "comp_created", json!({"competition": comp.competition}))?;
    Ok(ws)
}

/// Kickoff (docs/serve-kickoff.md B): write the drafted contract into the workspace and open
/// the `kickoff` gate, which replaces the `mission` gate for competitions created by `hk new`.
/// Re-run after an edit: rewrites the files, keeps the open gate. Returns the gate id.
pub fn kickoff_contract(ws: &Ws, comp: &Comp, mission: &str, plan: &Plan, summary: &str) -> Result<String> {
    if let Ok(old) = load_comp(ws) {
        if old.approved {
            bail!("{} is already approved; edit it with `hk comp` / `hk directions`", ws.slug);
        }
    }
    for d in [ws.split_dir(), ws.work_dir(), ws.raw_dir(), ws.jobs_dir(), ws.cards_dir(), ws.runs_dir()] {
        crate::paths::ensure_dir(&d)?;
    }
    let first = !ws.comp_json().exists();
    store::save_json(&ws.comp_json(), comp)?;
    store::write_atomic(&ws.mission_md(), mission.as_bytes())?;
    store::save_json(&ws.plan_json(), plan)?;
    if !ws.state_json().exists() {
        store::save_json(&ws.state_json(), &State { phase: "onboard".into(), ..Default::default() })?;
    }
    if first {
        event(ws, "comp_created", json!({"competition": comp.competition, "via": "kickoff"}))?;
    }
    if let Some(g) = gates(ws)?.into_values().find(|g| g.kind == "kickoff" && g.status == GateStatus::Open) {
        event(ws, "kickoff_draft_updated", json!({"gate": g.id}))?;
        return Ok(g.id);
    }
    open_gate(ws, "kickoff", summary, json!({"draft": "kickoff/draft.json"}))
}

// ---------- gates ----------

/// Latest row per gate id.
pub fn gates(ws: &Ws) -> Result<BTreeMap<String, Gate>> {
    let rows: Vec<Gate> = store::read_jsonl(&ws.gates())?;
    let mut m = BTreeMap::new();
    for g in rows {
        m.insert(g.id.clone(), g);
    }
    Ok(m)
}

/// The next gate id: one more than the highest `gNNN` so far. Pure.
pub fn next_gate_id(existing: &BTreeMap<String, Gate>) -> String {
    let n = existing.keys().filter_map(|k| k.strip_prefix('g').and_then(|x| x.parse::<u64>().ok())).max().unwrap_or(0) + 1;
    format!("g{n:03}")
}

pub fn open_gate(ws: &Ws, kind: &str, summary: &str, data: Value) -> Result<String> {
    // G12: id and row under the gates file lock, so the API and the loop never collide.
    let id = {
        let l = store::lock_exclusive(&ws.gates())?;
        let id = next_gate_id(&gates(ws)?);
        store::append_jsonl_held(
            &l,
            &ws.gates(),
            &Gate { id: id.clone(), kind: kind.into(), status: GateStatus::Open, ts: now(), summary: summary.into(), data },
        )?;
        id
    };
    event(ws, "gate_open", json!({"id": id, "kind": kind}))?;
    fire(ws, &Happening::GateOpened { id: id.clone(), kind: kind.into(), summary: summary.into() });
    Ok(id)
}

/// An automatic probe that could not submit becomes an ordinary user gate: "[auto]" leaves the
/// summary and `via: auto` the data, so approving it later is a user submission (it does not
/// count toward `max_probes_per_day`). The reason is kept in `data.auto_fallback`.
pub fn hand_to_user(ws: &Ws, id: &str, why: &str) -> Result<()> {
    let l = store::lock_exclusive(&ws.gates())?;
    let Some(g) = gates(ws)?.get(id).cloned() else { return Ok(()) };
    if g.status != GateStatus::Open {
        return Ok(());
    }
    let mut data = g.data.clone();
    if let Some(o) = data.as_object_mut() {
        o.remove("via");
        o.insert("auto_fallback".into(), json!(why));
    }
    let summary = g.summary.trim_end_matches(" [auto]").to_string();
    store::append_jsonl_held(&l, &ws.gates(), &Gate { summary, data, ts: now(), ..g })
}

/// Rewrite an OPEN gate's data in place (a new row, same id, still open), under the gates lock:
/// the final-pick gate gains its refit results as the refits finish (E2). The gate's rev changes,
/// so an app approval of the older view is refused as stale. Returns false (nothing written)
/// when the gate is gone or no longer open, or `f` changed nothing.
pub fn update_open_gate(ws: &Ws, id: &str, f: impl FnOnce(&mut Value)) -> Result<bool> {
    let l = store::lock_exclusive(&ws.gates())?;
    let Some(g) = gates(ws)?.get(id).cloned() else { return Ok(false) };
    if g.status != GateStatus::Open {
        return Ok(false);
    }
    let mut data = g.data.clone();
    f(&mut data);
    if data == g.data {
        return Ok(false);
    }
    // The lock is held: the plain append would take it again and wait forever.
    store::append_jsonl_held(&l, &ws.gates(), &Gate { data, ts: now(), ..g })?;
    Ok(true)
}

/// The user's per-pick choice on an open final-pick gate (E2): "asis" or "refit". Only the user
/// sets it (`hk gate choose`, the app's `gate.choose`); the harness never does. Choosing
/// "refit" needs a finished refit whose file is on disk. Nothing is submitted here: approving
/// the gate submits the chosen files.
pub fn set_final_choice(ws: &Ws, id: &str, exp: &str, choice: &str) -> Result<()> {
    anyhow::ensure!(matches!(choice, "asis" | "refit"), "choice must be asis or refit, not {choice}");
    let g = gates(ws)?.get(id).cloned().with_context(|| format!("no gate {id}"))?;
    anyhow::ensure!(g.kind == "final_pick", "gate {id} is a {} gate, not final_pick", g.kind);
    anyhow::ensure!(g.status == GateStatus::Open, "gate {id} is already {:?}", g.status);
    let picks: Vec<String> = g.data.get("picks").and_then(|p| serde_json::from_value(p.clone()).ok()).unwrap_or_default();
    anyhow::ensure!(picks.iter().any(|p| p == exp), "{exp} is not a pick of gate {id} ({})", picks.join(", "));
    if choice == "refit" {
        let r = crate::refit::pick_refit(&g.data, exp);
        let file = r.as_ref().and_then(|r| r["file"].as_str()).map(std::path::PathBuf::from);
        anyhow::ensure!(r.as_ref().and_then(|r| r["status"].as_str()) == Some("done") && file.map(|f| f.exists()).unwrap_or(false), "{exp} has no finished refit ({})", r.as_ref().and_then(|r| r["why"].as_str().or(r["status"].as_str())).unwrap_or("none"));
    }
    let ok = update_open_gate(ws, id, |d| {
        d["choices"][exp] = json!(choice);
        d["chosen_by"][exp] = json!("user");
    })?;
    event(ws, "final_choice", json!({"gate": id, "exp": exp, "choice": choice, "changed": ok}))?;
    Ok(())
}

pub fn decide(ws: &Ws, g: &Gate, status: GateStatus, data: Value) -> Result<()> {
    let by_harness = data.get("by").and_then(|b| b.as_str()) == Some("harness") || data.get("superseded").is_some();
    store::append_jsonl(
        &ws.gates(),
        &Gate { id: g.id.clone(), kind: g.kind.clone(), status, ts: now(), summary: g.summary.clone(), data },
    )?;
    event(ws, "gate_decided", json!({"id": g.id, "kind": g.kind, "status": status}))?;
    if matches!(g.kind.as_str(), "notebook_inputs" | "external_data" | "prior_work" | crate::prior_work::DATASETS_GATE) && status != GateStatus::Open && !by_harness && ws.root.join("state.json").exists() {
        let _ = context::update_state(ws, |st| st.sources_changed = true);
    }
    fire(ws, &Happening::GateDecided { id: g.id.clone(), kind: g.kind.clone(), status });
    Ok(())
}

pub fn gate_list(ws: &Ws, all: bool) -> Result<()> {
    let gs = gates(ws)?;
    let mut n = 0;
    for g in gs.values() {
        if all || g.status == GateStatus::Open {
            println!("{}  {:<8} {:?}  {}  {}", g.id, g.kind, g.status, g.ts.format("%Y-%m-%d %H:%M"), g.summary);
            n += 1;
        }
    }
    if n == 0 {
        println!("no {}gates", if all { "" } else { "open " });
    }
    Ok(())
}

/// Checks every approval path runs before an approval is accepted (or held for its undo
/// window): the app, Slack, `hk gate approve`. G09: a kickoff gate needs its must-confirm
/// fields confirmed through the app's form or `hk new`.
pub fn approval_precheck(ws: &Ws, g: &Gate) -> Result<()> {
    if g.kind == "kickoff" {
        crate::kickoff::confirmation_ok(ws)?;
    }
    Ok(())
}

pub async fn gate_decide(ws: &Ws, id: &str, approve: bool) -> Result<()> {
    let gs = gates(ws)?;
    let g = gs.get(id).with_context(|| format!("no gate {id}"))?.clone();
    if g.status != GateStatus::Open {
        bail!("gate {id} is already {:?}", g.status);
    }
    if approve {
        if let Err(e) = approval_precheck(ws, &g) {
            event(ws, "approval_refused", json!({"gate": id, "kind": g.kind, "why": format!("{e:#}")}))?;
            return Err(e);
        }
    }
    if !approve {
        decide(ws, &g, GateStatus::Rejected, g.data.clone())?;
        crate::research::lane::on_gate_rejected(ws, &g)?;
        if g.kind == "submit" {
            crate::package::reject_gate(ws, &g)?;
        }
        // "Run without": the waiting ideas run without the notebook's inputs (nbinputs.rs).
        if g.kind == crate::nbinputs::GATE_KIND {
            crate::nbinputs::on_rejected(ws, &g)?;
        }
        // External data declined: ideas that name it run without it (xdata.rs).
        if g.kind == crate::xdata::GATE_KIND {
            crate::xdata::on_rejected(ws, &g)?;
        }
        if g.kind == "prior_work" {
            // Rejected prior work is not kept around to anchor anything.
            let _ = std::fs::remove_dir_all(crate::prior_work::dir(ws));
        }
        // "Leave it stopped" answers pause the competition with a reason the app explains, so
        // nothing waits on an answer that was already given; resuming means "try again".
        if let Some(reason) = reject_pause_reason(&g.kind) {
            set_paused_for(ws, true, reason)?;
            println!("rejected {id}: {} paused ({reason})", ws.slug);
            return Ok(());
        }
        println!("rejected {id}");
        return Ok(());
    }
    match g.kind.as_str() {
        "mission" => {
            // G33: the decision first, `approved` last (a crash in between leaves the loop off).
            decide(ws, &g, GateStatus::Approved, g.data.clone())?;
            let mut c = load_comp(ws)?;
            c.approved = true;
            store::save_json(&ws.comp_json(), &c)?;
            println!("mission approved. Next: `hk split {}`", ws.slug);
        }
        // A code-competition package (G03): approving lets the package job submit it.
        "submit" if g.data.get("kind").and_then(|k| k.as_str()) == Some("package") => {
            crate::package::approve_gate(ws, &g)?;
            decide(ws, &g, GateStatus::Approved, g.data.clone())?;
            println!("package submission {id} approved: the package job submits it on its next step");
        }
        "submit" => {
            let r = do_submit(ws, &g, "user").await;
            match r {
                Ok(data) => {
                    decide(ws, &g, GateStatus::Approved, data)?;
                }
                Err(e) if is_refused(&e) => return Err(e),
                Err(e) => {
                    event(ws, "submit_failed", json!({"gate": id, "error": e.to_string()}))?;
                    return Err(e);
                }
            }
        }
        "final_pick" => {
            let data = submit_finals(ws, &g, "final_user").await?;
            decide(ws, &g, GateStatus::Approved, data)?;
        }
        "plan_diff" => apply_plan_diff(ws, &g, "approved by user")?,
        // A no-op gate for testing approval channels (Slack reactions).
        "ping" => {
            decide(ws, &g, GateStatus::Approved, g.data.clone())?;
            println!("ping gate {id} approved");
        }
        // Acknowledged by the user (the revocation already happened).
        "audit_review" => decide(ws, &g, GateStatus::Approved, g.data.clone())?,
        // Kickoff (hk new): approving writes the directions and seed ideas and approves the contract.
        "kickoff" => {
            // G33: directions, ideas and state first, then the decision, `approved` last. Each
            // step is idempotent; a crash in between is finished by `kickoff::recover`.
            let applied = crate::kickoff::apply_approval(ws).await?;
            let mut data = g.data.clone();
            data["applied"] = json!(applied);
            decide(ws, &g, GateStatus::Approved, data)?;
            crate::kickoff::mark_approved(ws)?;
            println!("kickoff approved{}", if applied.is_empty() { String::new() } else { format!(":\n{applied}") });
        }
        // docs/mechanics.md §3: approving starts a new split epoch once the lanes drain.
        "cv_change" => {
            crate::cv::approve_change(ws, &g)?;
            println!("CV change approved: a new split epoch starts once the experiments in flight finish");
        }
        // Local-only bank rows after a data change (local is light): acknowledged; they stay void.
        "local_only_drift" => {
            crate::objective::ack_local_only(ws, &g)?;
            decide(ws, &g, GateStatus::Approved, g.data.clone())?;
        }
        // Adapter competitions: approving pins the adapter's sha (adapter.rs).
        "adapter" => {
            crate::adapter::approve(ws, &g)?;
            decide(ws, &g, GateStatus::Approved, g.data.clone())?;
            println!("adapter approved and pinned");
        }
        // Every automatic adapter draft failed: approving gives the author a new round of tries.
        "adapter_help" => {
            let _ = std::fs::remove_file(crate::adapter::auto_author_path(ws));
            decide(ws, &g, GateStatus::Approved, g.data.clone())?;
            println!("the adapter author gets {} more tries", crate::adapter::AUTO_AUTHOR_MAX);
        }
        // Imported prior work, read into claims: approving puts them in use.
        "prior_work" => {
            let n = crate::prior_work::approve(ws)?;
            decide(ws, &g, GateStatus::Approved, g.data.clone())?;
            println!("{n} prior-work claims in use");
        }
        // A Colab run the user must approve (lanes.rs try_colab reads the Approved status).
        "colab_run" => decide(ws, &g, GateStatus::Approved, g.data.clone())?,
        // A user direction the auditor says was violated: acknowledged by the user.
        "direction_drift" => decide(ws, &g, GateStatus::Approved, g.data.clone())?,
        // A kernel came back public: approving lets the next push read its visibility back
        // again (the re-check); if it is still public, a new gate opens.
        "kernel_private" => {
            decide(ws, &g, GateStatus::Approved, g.data.clone())?;
            println!("kernel_private {id} approved: the next push checks the visibility again");
        }
        // Every automatic round of the label-isolation data kernel failed: a new round.
        "data_kernel_help" => {
            crate::isolate::new_round(ws)?;
            decide(ws, &g, GateStatus::Approved, g.data.clone())?;
            println!("the data kernel gets a new round of tries");
        }
        // The same loop error kept coming back: approving retries now (the decision wakes
        // the loop).
        "loop_error" => decide(ws, &g, GateStatus::Approved, g.data.clone())?,
        // A kickoff that kept failing: approving gives it a new series of automatic retries.
        "kickoff_help" => {
            decide(ws, &g, GateStatus::Approved, g.data.clone())?;
            crate::kickoff::retry_now(ws)?;
            println!("kickoff of {} retried", ws.slug);
        }
        // A preference nothing used for days: Retire (approve) or Keep (reject).
        "direction_retire" => {
            let did = g.data["id"].as_str().context("gate without a direction id")?;
            // Already retired or replaced in the app meanwhile: nothing left to do.
            let active = crate::directions::active(ws)?.iter().any(|d| d.id == did);
            if active {
                crate::directions::retire(ws, did)?;
            }
            decide(ws, &g, GateStatus::Approved, g.data.clone())?;
            println!("direction {did} {}", if active { "retired" } else { "was no longer active" });
        }
        // Research lane: L3 priors diff after the post-close sweep; licence user gate.
        "priors_diff" | "research_licence" => {
            crate::research::lane::apply_gate(ws, &g)?;
        }
        // A public notebook's inputs: approving puts them on the allowed sources, so the ideas
        // reproducing it dispatch with them attached (nbinputs.rs).
        "notebook_inputs" => {
            crate::nbinputs::approve(ws, &g)?;
            decide(ws, &g, GateStatus::Approved, g.data.clone())?;
            println!("public inputs of {} allowed", g.data["notebook"].as_str().unwrap_or("?"));
            let closed = crate::nbinputs::supersede_covered(ws, &g.id)?;
            if !closed.is_empty() {
                println!("closed {} (their inputs are now allowed)", closed.join(", "));
            }
        }
        // External data (xdata.rs): the next active tick pushes the fetch kernel.
        "external_data" => {
            crate::xdata::approve(ws, &g)?;
            decide(ws, &g, GateStatus::Approved, g.data.clone())?;
            println!("external data {} approved: it is fetched next", g.data["name"].as_str().unwrap_or("?"));
        }
        // The earlier work's private datasets: allowed; ideas attach them by name.
        "prior_datasets" => {
            let n = crate::prior_work::approve_datasets(ws, &g)?;
            decide(ws, &g, GateStatus::Approved, g.data.clone())?;
            println!("{n} earlier-work dataset(s) allowed");
        }
        other => bail!("unknown gate kind {other}"),
    }
    Ok(())
}

/// Gate kinds whose rejection pauses the competition, and the pause reason. Pure.
pub fn reject_pause_reason(kind: &str) -> Option<&'static str> {
    match kind {
        "adapter_help" => Some("adapter_rejected"),
        "data_kernel_help" => Some("data_kernel_rejected"),
        "loop_error" => Some("loop_error"),
        "kernel_private" => Some("kernel_private"),
        _ => None,
    }
}

// ---------- submissions (LB probes) ----------

/// A submission the kill switch refused (G10). Recorded as `submit_refused`, never counted as
/// a failure.
#[derive(Debug)]
pub struct SubmitRefused(pub String);

impl std::fmt::Display for SubmitRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "submission refused: {}", self.0)
    }
}

impl std::error::Error for SubmitRefused {}

pub fn is_refused(e: &anyhow::Error) -> bool {
    e.chain().any(|c| c.downcast_ref::<SubmitRefused>().is_some())
}

/// The code-level kill switch (G10): `HK_NO_SUBMIT` set and non-empty, or `$HK_HOME/no_submit`.
#[cfg(test)]
thread_local! {
    /// Tests: the kill switch for this thread only (HK_NO_SUBMIT is process-wide).
    pub static NO_SUBMIT_TEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub fn submit_disabled() -> Option<String> {
    #[cfg(test)]
    if NO_SUBMIT_TEST.with(|c| c.get()) {
        return Some("HK_NO_SUBMIT is set (test)".into());
    }
    submit_disabled_in(&crate::paths::hk_home(), std::env::var("HK_NO_SUBMIT").ok().as_deref())
}

/// Pure but for the file check: the kill switch from an env value and a harness home.
pub fn submit_disabled_in(home: &std::path::Path, env: Option<&str>) -> Option<String> {
    if env.map(|v| !v.is_empty() && v != "0").unwrap_or(false) {
        return Some("HK_NO_SUBMIT is set".into());
    }
    let f = home.join("no_submit");
    f.exists().then(|| format!("{} exists", f.display()))
}

/// Every submit path calls this right before talking to Kaggle (file submits, finals, the
/// package job, probes). Refusals are recorded in events.jsonl.
pub fn submit_guard(ws: &Ws, what: &str, gate: &str) -> Result<()> {
    if let Some(why) = submit_disabled() {
        event(ws, "submit_refused", json!({"what": what, "gate": gate, "why": why}))?;
        println!("{what}: not submitted ({why})");
        return Err(SubmitRefused(why).into());
    }
    Ok(())
}

fn submission_file(ws: &Ws, exp: &str) -> std::path::PathBuf {
    ws.jobs_dir().join(exp).join("full").join("out").join("submission.csv")
}

fn submissions_log(ws: &Ws) -> std::path::PathBuf {
    ws.root.join("submissions.jsonl")
}

/// Submissions the harness made today (UTC day, Kaggle's reset), from its own log and from
/// approved submit gates of older workspaces.
fn harness_submissions_today(ws: &Ws) -> Result<usize> {
    let today = now().date_naive();
    let logged: Vec<Value> = store::read_jsonl(&submissions_log(ws))?;
    let n_log = logged
        .iter()
        .filter(|v| v.get("ts").and_then(|t| serde_json::from_value::<chrono::DateTime<chrono::Utc>>(t.clone()).ok()).map(|t| t.date_naive() == today).unwrap_or(false))
        .count();
    let rows: Vec<Gate> = store::read_jsonl(&ws.gates())?;
    let n_gates = rows.iter().filter(|g| g.kind == "submit" && g.status == GateStatus::Approved && g.ts.date_naive() == today).count();
    Ok(n_log.max(n_gates))
}

/// Automatic LB probes submitted today (submit gates approved `via: auto`).
pub fn auto_probes_today(ws: &Ws) -> Result<usize> {
    let today = now().date_naive();
    let rows: Vec<Gate> = store::read_jsonl(&ws.gates())?;
    let mut last: std::collections::BTreeMap<String, Gate> = Default::default();
    for g in rows {
        last.insert(g.id.clone(), g);
    }
    Ok(last.values().filter(|g| g.kind == "submit" && g.status == GateStatus::Approved && g.ts.date_naive() == today && g.data.get("via").and_then(|v| v.as_str()) == Some("auto")).count())
}

/// The per-day probe limit (`autonomy.max_probes_per_day`): Some(reason) when today's are used up.
pub fn probe_limit_reached(ws: &Ws, comp: &Comp) -> Result<Option<String>> {
    let Some(max) = comp.autonomy.max_probes_per_day else { return Ok(None) };
    let n = auto_probes_today(ws)?;
    Ok((n >= max as usize).then(|| format!("automatic probe limit: {n} of {max} today")))
}

/// Submissions Kaggle lists for today (counts ones made outside the harness too).
pub fn kaggle_submissions_today(subs: &[Value], today: chrono::NaiveDate) -> usize {
    let d = today.format("%Y-%m-%d").to_string();
    subs.iter().filter(|s| s.get("date").and_then(|x| x.as_str()).map(|x| x.starts_with(&d)).unwrap_or(false)).count()
}

/// Daily budget. The harness itself keeps `reserve` submissions for the user; the user (and
/// the finals) may use the whole cap.
pub fn budget_allows(cap: u32, reserve: u32, used: usize, n: usize, automatic: bool) -> bool {
    let limit = if automatic { cap.saturating_sub(reserve) } else { cap } as usize;
    used + n <= limit
}

async fn used_today(ws: &Ws, comp: &Comp, kg: Option<&Kaggle>) -> Result<usize> {
    let mine = harness_submissions_today(ws)?;
    let theirs = match kg {
        Some(k) => match k.submissions(&comp.competition).await {
            Ok(s) => kaggle_submissions_today(&s, now().date_naive()),
            Err(_) => 0,
        },
        None => 0,
    };
    Ok(mine.max(theirs))
}

pub(crate) fn submit_gate_data(ws: &Ws, exp: &str) -> Result<(String, Value)> {
    let rows: Vec<LedgerRow> = store::read_jsonl(&ws.ledger())?;
    let row = rows.iter().rev().find(|r| r.exp == exp).with_context(|| format!("{exp} not in ledger"))?;
    if row.status != ExpStatus::Scored {
        bail!("{exp} is {:?}, not scored", row.status);
    }
    let f = submission_file(ws, exp);
    if !f.exists() {
        bail!("no submission.csv for {exp} at {}", f.display());
    }
    let bytes = std::fs::read(&f)?;
    let hash = store::sha256_hex(&bytes);
    // De-duplicate by file hash against earlier submit gates.
    for g in gates(ws)?.values() {
        if g.kind == "submit" && g.data.get("sha256").and_then(|v| v.as_str()) == Some(hash.as_str()) && g.status != GateStatus::Rejected {
            bail!("an identical file was already submitted or is pending ({})", g.id);
        }
    }
    let summary = format!("LB probe {exp} (holdout {:.5})", row.holdout.unwrap_or(f64::NAN));
    Ok((summary, json!({"exp": exp, "file": f, "sha256": hash, "holdout": row.holdout})))
}

/// Open a submit gate for the user.
pub fn submit_request(ws: &Ws, exp: &str) -> Result<String> {
    let comp = load_comp(ws)?;
    let (summary, data) = submit_gate_data(ws, exp)?;
    let used = harness_submissions_today(ws)?;
    if !budget_allows(comp.daily_submission_cap, comp.autonomy.submission_reserve, used, 1, false) {
        bail!("daily submission budget used: {used} of {}", comp.daily_submission_cap);
    }
    open_gate(ws, "submit", &summary, data)
}

/// Result of an LB-probe attempt for a new champion.
#[derive(Clone, Debug)]
pub enum Probe {
    /// Submitted automatically (gate opened and approved by the harness, `via: auto`).
    Submitted { gate: String, lb: Option<f64> },
    /// Left for the user: budget, autonomy off, or the auto submit failed.
    Gate { gate: String, why: String },
    /// V2: not probed, no submission spent: the public LB can't resolve the change (lbtrust.rs).
    Skipped { why: String },
}

/// LB probe for an audited new champion: automatic within (daily cap - reserve), else a user gate.
pub async fn auto_probe(ws: &Ws, exp: &str) -> Result<Probe> {
    let comp = load_comp(ws)?;
    let (summary, data) = submit_gate_data(ws, exp)?;
    if let Some(why) = crate::lbtrust::should_skip_probe(ws, &comp, exp) {
        event(ws, "probe_skipped", json!({"exp": exp, "why": why}))?;
        return Ok(Probe::Skipped { why });
    }
    let kg = Kaggle::new().ok();
    let used = used_today(ws, &comp, kg.as_ref()).await?;
    let limit = probe_limit_reached(ws, &comp)?;
    let reserve = auto_reserve(&comp, now());
    let auto_ok = comp.autonomy.auto_lb_probe && limit.is_none() && budget_allows(comp.daily_submission_cap, reserve, used, 1, true);
    if !auto_ok {
        let why = if !comp.autonomy.auto_lb_probe {
            "automatic LB probes are off".to_string()
        } else if let Some(l) = limit {
            l
        } else {
            format!("daily budget: {used} used of {} (reserve {reserve})", comp.daily_submission_cap)
        };
        let id = open_gate(ws, "submit", &summary, data)?;
        return Ok(Probe::Gate { gate: id, why });
    }
    let mut data = data;
    data["via"] = json!("auto");
    let id = open_gate(ws, "submit", &format!("{summary} [auto]"), data)?;
    let g = gates(ws)?.get(&id).cloned().context("gate vanished")?;
    match do_submit(ws, &g, "auto").await {
        Ok(mut out) => {
            out["via"] = json!("auto");
            let lb = out.get("lb").and_then(|v| v.as_f64());
            decide(ws, &g, GateStatus::Approved, out)?;
            Ok(Probe::Submitted { gate: id, lb })
        }
        Err(e) if is_refused(&e) => {
            hand_to_user(ws, &id, &format!("{e:#}"))?;
            Ok(Probe::Gate { gate: id, why: format!("{e:#}") })
        }
        Err(e) => {
            event(ws, "submit_failed", json!({"gate": id, "via": "auto", "error": format!("{e:#}")}))?;
            hand_to_user(ws, &id, &format!("automatic submit failed: {e:#}"))?;
            Ok(Probe::Gate { gate: id, why: format!("automatic submit failed: {e:#}") })
        }
    }
}

fn public_score(s: &Value) -> Option<f64> {
    s.get("publicScore")
        .or_else(|| s.get("public_score"))
        .and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|x| x.trim().parse().ok())))
}

/// Submit one file and log it. Shared by LB probes and finals.
async fn submit_file(ws: &Ws, kg: &Kaggle, comp: &Comp, exp: &str, gate: &str, file: &std::path::Path, msg: &str, via: &str) -> Result<()> {
    kg.submit(&comp.competition, file, msg).await?;
    store::append_jsonl(&submissions_log(ws), &json!({"ts": now(), "exp": exp, "gate": gate, "via": via, "message": msg}))?;
    event(ws, "submitted", json!({"exp": exp, "message": msg, "via": via, "gate": gate}))?;
    fire(ws, &Happening::Submitted { exp: exp.into(), gate: gate.into(), via: via.into(), message: msg.into() });
    Ok(())
}

/// Has submissions.jsonl a row for gate `gate`? Pure.
pub fn gate_submitted(logged: &[Value], gate: &str) -> bool {
    logged.iter().any(|v| v.get("gate").and_then(|x| x.as_str()) == Some(gate))
}

async fn do_submit(ws: &Ws, g: &Gate, via: &str) -> Result<Value> {
    let comp = load_comp(ws)?;
    let exp = g.data["exp"].as_str().context("gate without exp")?.to_string();
    let file = std::path::PathBuf::from(g.data["file"].as_str().context("gate without file")?);
    let bytes = std::fs::read(&file)?;
    if Some(store::sha256_hex(&bytes).as_str()) != g.data["sha256"].as_str() {
        bail!("submission file changed since the gate opened");
    }
    let objective_zip = g.data.get("kind").and_then(|k| k.as_str()) == Some("objective_zip");
    if objective_zip {
        if let Some(d) = crate::objective::load_state(ws)?.drift {
            bail!("LB probes are blocked until the bank is re-verified after a data change ({})", d.reason);
        }
    }
    // A gate submits at most once (a retry after an unclear error must not upload it again).
    let logged: Vec<Value> = store::read_jsonl(&submissions_log(ws))?;
    if gate_submitted(&logged, &g.id) {
        return Err(SubmitRefused(format!("{} was already submitted (submissions.jsonl); not submitting it again", g.id)).into());
    }
    submit_guard(ws, &format!("LB probe {exp}"), &g.id)?;
    let kg = Kaggle::new()?;
    let used = used_today(ws, &comp, Some(&kg)).await?;
    if !budget_allows(comp.daily_submission_cap, reserve_for(&comp), used, 1, via == "auto") {
        bail!("daily submission budget used: {used} of {}", comp.daily_submission_cap);
    }
    let holdout = g.data["holdout"].as_f64();
    let msg = format!("hk {} {exp} holdout {}", ws.slug, holdout.map(|h| format!("{h:.5}")).unwrap_or("-".into()));
    submit_file(ws, &kg, &comp, &exp, &g.id, &file, &msg, via).await?;
    println!("submitted {exp}; waiting for the public score ...");
    // Submitted: from here on a CLI error only means the LB score is unknown (never an Err,
    // which would leave the gate open and invite a second upload).
    let mut lb = None;
    for _ in 0..40 {
        tokio::time::sleep(Duration::from_secs(15)).await;
        let subs = match kg.submissions(&comp.competition).await {
            Ok(s) => s,
            Err(e) if crate::kjobs::is_transient_err(&e) => continue,
            Err(e) => {
                println!("submitted {exp}; reading the score failed ({e:#})");
                break;
            }
        };
        if let Some(s) = subs.iter().find(|s| s.get("description").and_then(|d| d.as_str()) == Some(msg.as_str())) {
            if let Some(score) = public_score(s) {
                lb = Some(score);
                break;
            }
        }
    }
    let Some(lb) = lb else {
        println!("no public score yet; re-run `hk lb {} {exp}` later", ws.slug);
        return Ok(json!({"exp": exp, "submitted": true, "lb": null, "via": via}));
    };
    record_lb(ws, &exp, holdout, lb)?;
    if objective_zip {
        crate::objective::record_scored(ws, g, lb)?;
    }
    Ok(json!({"exp": exp, "submitted": true, "lb": lb, "via": via}))
}

/// Submissions used today (the harness's own log and Kaggle's list), for the package job.
pub async fn submissions_used_today(ws: &Ws, comp: &Comp, kg: Option<&Kaggle>) -> Result<usize> {
    used_today(ws, comp, kg).await
}

/// Log a submission made outside `submit_file` (code-competition packages).
pub fn log_submission(ws: &Ws, exp: &str, gate: &str, via: &str, msg: &str) -> Result<()> {
    store::append_jsonl(&submissions_log(ws), &json!({"ts": now(), "exp": exp, "gate": gate, "via": via, "message": msg}))?;
    event(ws, "submitted", json!({"exp": exp, "message": msg, "via": via, "gate": gate}))?;
    fire(ws, &Happening::Submitted { exp: exp.into(), gate: gate.into(), via: via.into(), message: msg.into() });
    Ok(())
}

/// Daily submissions the harness keeps for the user: exact-objective competitions keep 2.
pub fn reserve_for(comp: &Comp) -> u32 {
    if comp.objective.is_some() {
        comp.autonomy.submission_reserve.max(2)
    } else {
        comp.autonomy.submission_reserve
    }
}

/// The late window: from `reserve_opens_utc_hour` until the daily reset at 00:00 UTC.
pub fn late_window_open(comp: &Comp, now: chrono::DateTime<chrono::Utc>) -> bool {
    use chrono::Timelike;
    comp.autonomy.reserve_opens_utc_hour.map(|h| now.hour() >= h.min(23)).unwrap_or(false)
}

/// The reserve automatic probes keep free right now. In the late window it opens (the slots
/// would be lost at the reset otherwise; an automatic probe only ever fires for a new
/// champion or promotion, so whatever takes them beats the day's earlier probes). From the
/// final-pick gate (T-72h) on, 2 always stay free for the finals: the user may approve on any
/// of those days, and a chosen refit file is a new upload that needs its own slot (E2).
pub fn auto_reserve(comp: &Comp, now: chrono::DateTime<chrono::Utc>) -> u32 {
    let mut r = if late_window_open(comp, now) { 0 } else { reserve_for(comp) };
    if crate::daemon::final_deadline(comp).map(|d| d - now <= chrono::Duration::hours(72)).unwrap_or(false) {
        r = r.max(2);
    }
    r
}

/// Automatic one-task-delta probe for exact-objective competitions after a task promotion:
/// only once a calibration probe has scored, within (cap - 2); otherwise the gate waits for you.
pub async fn auto_probe_objective(ws: &Ws) -> Result<Probe> {
    let comp = load_comp(ws)?;
    let kg = Kaggle::new()?;
    let calibrated = crate::objective::load_state(ws)?.last_scored.is_some();
    let gate = match crate::objective::probe(ws, &comp, &kg).await? {
        crate::objective::ProbeOutcome::Gate { gate, .. } => gate,
        crate::objective::ProbeOutcome::Nothing(why) => bail!("{why}"),
    };
    let used = used_today(ws, &comp, Some(&kg)).await?;
    let limit = probe_limit_reached(ws, &comp)?;
    let reserve = auto_reserve(&comp, now());
    let auto_ok = calibrated && comp.autonomy.auto_lb_probe && limit.is_none() && budget_allows(comp.daily_submission_cap, reserve, used, 1, true);
    if !auto_ok {
        let why = if !calibrated { "the first probe is an LB calibration probe and needs your go-ahead".to_string() } else if !comp.autonomy.auto_lb_probe { "automatic LB probes are off".into() } else if let Some(l) = limit { l } else { format!("daily budget: {used} used of {} (reserve {reserve})", comp.daily_submission_cap) };
        return Ok(Probe::Gate { gate, why });
    }
    let g = gates(ws)?.get(&gate).cloned().context("gate vanished")?;
    match do_submit(ws, &g, "auto").await {
        Ok(mut out) => {
            out["via"] = json!("auto");
            let lb = out.get("lb").and_then(|v| v.as_f64());
            decide(ws, &g, GateStatus::Approved, out)?;
            Ok(Probe::Submitted { gate, lb })
        }
        Err(e) if is_refused(&e) => Ok(Probe::Gate { gate, why: format!("{e:#}") }),
        Err(e) => {
            event(ws, "submit_failed", json!({"gate": gate, "via": "auto", "error": format!("{e:#}")}))?;
            Ok(Probe::Gate { gate, why: format!("automatic submit failed: {e:#}") })
        }
    }
}

/// Make the final picks the LAST submissions on Kaggle. The CLI (2.2.5) has no way to select
/// final submissions, so the user must tick them on the website; this says so loudly.
pub async fn submit_finals(ws: &Ws, g: &Gate, via: &str) -> Result<Value> {
    let comp = load_comp(ws)?;
    let picks: Vec<String> = g.data.get("picks").and_then(|p| serde_json::from_value(p.clone()).ok()).context("final_pick gate without picks")?;
    if now() >= crate::daemon::final_deadline(&comp).unwrap_or_else(|| now() + chrono::Duration::days(1)) {
        bail!("the final deadline has passed: nothing is submitted");
    }
    // Code competitions: the finals are code submissions that already scored; nothing to upload.
    // Unscored picks are packaged now (your approval of this gate is the approval of those
    // package submissions); select them on Kaggle once they scored.
    if comp.code.is_some() {
        let scored = crate::package::scored_exps(ws);
        let missing: Vec<String> = picks.iter().filter(|p| !scored.contains(p)).cloned().collect();
        if !missing.is_empty() {
            submit_guard(ws, "final picks (packages)", &g.id)?;
            let started = crate::package::start_finals(ws, &comp, &missing, &g.id)?;
            event(ws, "finals_packaging", json!({"picks": picks, "packaging": missing, "started": started, "gate": g.id}))?;
            let body = format!("Packaging {} as code submissions (approved in {}). Once they score, tick {} as your finals at https://www.kaggle.com/competitions/{}/submissions.", missing.join(", "), g.id, picks.join(" and "), comp.competition);
            notify_level(crate::slackfmt::Level::Ping, &format!("hk {}: final picks are being packaged", ws.slug), &body);
            return Ok(json!({"picks": picks, "packaging": missing, "via": via, "user_must_select": true}));
        }
        let body = format!("ACTION NEEDED: open https://www.kaggle.com/competitions/{}/submissions and tick the code submissions of {} as your 2 finals (their messages start with \"hk <exp>\").", comp.competition, picks.join(" and "));
        event(ws, "finals_ready", json!({"picks": picks, "submitted": [], "via": via, "code": true}))?;
        notify_level(crate::slackfmt::Level::Ping, &format!("hk {}: select your final submissions on Kaggle", ws.slug), &body);
        return Ok(json!({"picks": picks, "submitted": [], "via": via, "user_must_select": true}));
    }
    submit_guard(ws, "final picks", &g.id)?;
    // E2: per pick the file the user chose on the gate (as-is unless they chose a finished refit).
    let files = final_files(ws, &g.data, &picks);
    let late: Vec<&FinalFile> = files.iter().filter(|f| f.note.is_some()).collect();
    if !late.is_empty() {
        let body = late.iter().map(|f| format!("{}: {}", f.exp, f.note.clone().unwrap_or_default())).collect::<Vec<_>>().join("; ");
        event(ws, "refit_fallback", json!({"gate": g.id, "why": body}))?;
        notify_level(crate::slackfmt::Level::Post, &format!("hk {}: final picks submitted as-is", ws.slug), &body);
    }
    let kg = Kaggle::new()?;
    let subs = kg.submissions(&comp.competition).await.unwrap_or_default();
    let newest: Vec<String> = subs.iter().take(picks.len()).filter_map(|s| s.get("description").and_then(|d| d.as_str()).map(String::from)).collect();
    let already = files.iter().all(|f| newest.iter().any(|d| d.starts_with(&f.tag(&ws.slug))));
    let mut submitted = vec![];
    if !already {
        let used = used_today(ws, &comp, Some(&kg)).await?;
        if !budget_allows(comp.daily_submission_cap, 0, used, picks.len(), false) {
            bail!("not enough submissions left today for the finals ({used} used of {})", comp.daily_submission_cap);
        }
        // Submit in reverse so the best-holdout pick is the newest.
        for f in files.iter().rev() {
            let rows: Vec<LedgerRow> = store::read_jsonl(&ws.ledger())?;
            let h = rows.iter().rev().find(|r| r.exp == f.exp).and_then(|r| r.holdout);
            let msg = format!("{} {}", f.tag(&ws.slug), h.map(|h| format!("{h:.5}")).unwrap_or("-".into()));
            submit_file(ws, &kg, &comp, &f.exp, &g.id, &f.file, &msg, via).await?;
            submitted.push(json!({"exp": f.exp, "variant": f.variant}));
        }
    }
    let body = format!(
        "ACTION NEEDED: open https://www.kaggle.com/competitions/{}/submissions and tick these as your 2 final submissions: {}. The Kaggle CLI cannot select finals; if you don't tick them, Kaggle picks by public score.",
        comp.competition,
        files.iter().map(|f| f.tag(&ws.slug)).collect::<Vec<_>>().join(" and ")
    );
    let chosen: serde_json::Map<String, Value> = files.iter().map(|f| (f.exp.clone(), json!(f.variant))).collect();
    event(ws, "finals_ready", json!({"picks": picks, "submitted": submitted, "files": chosen, "via": via}))?;
    notify_level(crate::slackfmt::Level::Ping, &format!("hk {}: select your final submissions on Kaggle", ws.slug), &body);
    println!("{body}");
    Ok(json!({"picks": picks, "submitted": submitted, "files": chosen, "via": via, "user_must_select": true}))
}

/// One final pick's file, as approved.
#[derive(Clone, Debug, PartialEq)]
pub struct FinalFile {
    pub exp: String,
    /// "asis" | "refit"
    pub variant: &'static str,
    pub file: std::path::PathBuf,
    /// Why a refit the user chose fell back to as-is.
    pub note: Option<String>,
}

impl FinalFile {
    /// The submission message prefix (`hk <slug> <exp> final-pick holdout|refit`).
    pub fn tag(&self, slug: &str) -> String {
        format!("hk {slug} {} final-pick {}", self.exp, if self.variant == "refit" { "refit" } else { "holdout" })
    }
}

/// The files approving a final-pick gate submits (E2): per pick, the refit file only when the
/// user chose "refit" on the gate and the finished refit's file still has the sha256 shown on the
/// gate; otherwise the as-is file (with a note when a chosen refit could not be used). Pure apart
/// from reading the files.
pub fn final_files(ws: &Ws, data: &Value, picks: &[String]) -> Vec<FinalFile> {
    picks
        .iter()
        .map(|e| {
            let asis = FinalFile { exp: e.clone(), variant: "asis", file: submission_file(ws, e), note: None };
            let r = crate::refit::pick_refit(data, e).unwrap_or(Value::Null);
            if data.pointer(&format!("/choices/{e}")).and_then(|c| c.as_str()) != Some("refit") {
                // Approved while its refit still ran: as-is, and the user is told.
                if r["status"].as_str() == Some("running") {
                    return FinalFile { note: Some("its refit was still running at approval; the as-is file was submitted".into()), ..asis };
                }
                return asis;
            }
            if r["status"].as_str() != Some("done") {
                return FinalFile { note: Some(format!("the refit was not finished ({}); the as-is file was submitted", r["status"].as_str().unwrap_or("none"))), ..asis };
            }
            let f = std::path::PathBuf::from(r["file"].as_str().unwrap_or_default());
            match std::fs::read(&f) {
                Ok(b) if Some(store::sha256_hex(&b).as_str()) == r["sha256"].as_str() => FinalFile { exp: e.clone(), variant: "refit", file: f, note: None },
                _ => FinalFile { note: Some("the refit file is missing or changed since the gate showed it; the as-is file was submitted".into()), ..asis },
            }
        })
        .collect()
}

/// Entry check: reading our own submissions fails with 403 until the user has joined the
/// competition and accepted its rules. Never tries to join automatically.
pub async fn entry_check(ws: &Ws, comp: &Comp, kg: &Kaggle) -> Result<()> {
    match entry_wait(ws, comp, kg).await? {
        Some(msg) => bail!("{msg}"),
        None => Ok(()),
    }
}

/// The marker in `State.reminded` of a not-entered wait that was already pinged.
const NOT_ENTERED_PINGED: &str = "not_entered";

/// The entry check for the loop: Some(why it waits) while the user has not joined, None once
/// entered (or when Kaggle could not say: retried later). The user is pinged once per wait,
/// not on every check; the loop checks again by itself.
pub async fn entry_wait(ws: &Ws, comp: &Comp, kg: &Kaggle) -> Result<Option<String>> {
    if context::load_state(ws)?.entry_ok.is_some() {
        return Ok(None);
    }
    match kg.submissions(&comp.competition).await {
        Ok(_) => {
            context::update_state(ws, |st| {
                st.entry_ok = Some(now());
                st.reminded.retain(|r| r != NOT_ENTERED_PINGED);
            })?;
            event(ws, "entry_ok", json!({}))?;
            Ok(None)
        }
        Err(e) if crate::kjobs::is_not_entered(&format!("{e:#}")) => {
            let msg = format!(
                "You have not entered '{c}' or not accepted its rules. Join and accept the rules at https://www.kaggle.com/competitions/{c}/rules (the harness never does this for you). The harness checks again every 30 min by itself and carries on once you have joined.",
                c = comp.competition
            );
            let first = context::update_state(ws, |st| {
                let first = !st.reminded.iter().any(|r| r == NOT_ENTERED_PINGED);
                if first {
                    st.reminded.push(NOT_ENTERED_PINGED.into());
                }
                first
            })?;
            if first {
                event(ws, "not_entered", json!({"error": format!("{e:#}")}))?;
                notify_level(crate::slackfmt::Level::Ping, &format!("hk {}: competition not entered", ws.slug), &msg);
            }
            Ok(Some(format!("waiting for your answer on kaggle.com: join '{}' and accept its rules (checked every 30 min)", comp.competition)))
        }
        Err(e) => {
            println!("entry check skipped (will retry): {e:#}");
            Ok(None)
        }
    }
}

pub fn record_lb(ws: &Ws, exp: &str, holdout: Option<f64>, lb: f64) -> Result<()> {
    context::update_state(ws, |st| {
        if let Some(h) = holdout {
            st.transfer.push(TransferPoint { exp: exp.into(), holdout: h, lb, ts: now() });
        }
        if let Some(c) = st.champion.as_mut() {
            if c.exp == exp {
                c.lb = Some(lb);
            }
        }
    })?;
    event(ws, "lb_score", json!({"exp": exp, "holdout": holdout, "lb": lb}))?;
    // V2: the probe against the previous one of the epoch, and the two-probe break rule.
    if let Some(h) = holdout {
        if let Err(e) = crate::lbtrust::on_lb(ws, exp, h, lb) {
            event(ws, "lbtrust_error", json!({"exp": exp, "error": format!("{e:#}")}))?;
        }
    }
    if holdout.is_some() {
        if let Err(e) = crate::transfer::on_lb(ws, exp) {
            event(ws, "transfer_error", json!({"exp": exp, "error": format!("{e:#}")}))?;
        }
    }
    // A provisional run's probe settles whether its holdout can be trusted (leakscan.rs).
    if let Some(h) = holdout {
        if let Err(e) = crate::leakscan::on_lb(ws, exp, h, lb) {
            event(ws, "leakscan_error", json!({"exp": exp, "error": format!("{e:#}")}))?;
        }
    }
    fire(ws, &Happening::LbScore { exp: exp.into(), holdout, lb });
    println!("{exp}: LB {lb:.5}{}", holdout.map(|h| format!(" (holdout {h:.5})")).unwrap_or_default());
    Ok(())
}

/// Fetch the public score of an earlier submission by its message.
pub async fn lb_fetch(ws: &Ws, exp: &str) -> Result<()> {
    let comp = load_comp(ws)?;
    let kg = Kaggle::new()?;
    let subs = kg.submissions(&comp.competition).await?;
    let tag = format!("hk {} {exp} ", ws.slug);
    let s = subs
        .iter()
        .find(|s| s.get("description").and_then(|d| d.as_str()).map(|d| d.starts_with(&tag)).unwrap_or(false))
        .with_context(|| format!("no submission found for {exp}"))?;
    let score = public_score(s).context("submission has no public score yet")?;
    let rows: Vec<LedgerRow> = store::read_jsonl(&ws.ledger())?;
    let mut holdout = rows.iter().rev().find(|r| r.exp == exp).and_then(|r| r.holdout);
    // An exact-objective zip probe: its gate carries the expected score and the task hashes.
    let zgate = gates(ws)?.into_values().find(|g| g.kind == "submit" && g.data.get("kind").and_then(|k| k.as_str()) == Some("objective_zip") && g.data["exp"].as_str() == Some(exp));
    if let Some(g) = &zgate {
        holdout = g.data["holdout"].as_f64();
    }
    record_lb(ws, exp, holdout, score)?;
    if let Some(g) = zgate {
        crate::objective::record_scored(ws, &g, score)?;
    }
    Ok(())
}

/// Refresh the frontier (top-3 public LB score).
pub async fn frontier(ws: &Ws) -> Result<()> {
    let comp = load_comp(ws)?;
    let kg = Kaggle::new()?;
    let top = kg.leaderboard_top(&comp.competition, 3).await?;
    context::update_state(ws, |st| {
        st.frontier.top3_lb = top.get(2).or(top.last()).copied();
        st.frontier.updated = Some(now());
    })?;
    event(ws, "frontier", json!({"top": top}))?;
    println!("frontier: top-3 LB {:?}", top);
    Ok(())
}

// ---------- read-only views ----------

pub fn status(ws: &Ws) -> Result<()> {
    let c = load_comp(ws)?;
    println!("{}", context::goal_block(ws, &c)?);
    let rows: Vec<LedgerRow> = store::read_jsonl(&ws.ledger())?;
    let scored = rows.iter().filter(|r| r.status == ExpStatus::Scored).count();
    let mut u = Usage::default();
    for r in &rows {
        u.add(&r.usage);
    }
    println!(
        "experiments: {} ({} scored) | worker tokens out {} | est. cost if metered ${:.2}",
        rows.len(),
        scored,
        u.output_tokens,
        u.cost_usd
    );
    let open = gates(ws)?.values().filter(|g| g.status == GateStatus::Open).count();
    println!("open gates: {open} | mission approved: {}", c.approved);
    Ok(())
}

pub fn ledger(ws: &Ws, n: usize) -> Result<()> {
    let rows: Vec<LedgerRow> = store::read_jsonl(&ws.ledger())?;
    if rows.is_empty() {
        println!("ledger is empty");
    }
    for r in rows.iter().rev().take(n) {
        let idea: String = r.idea.chars().take(70).collect();
        println!(
            "{} {} {:<13} holdout {:>8} spot {:<5} {}{} r{} | {}",
            r.exp,
            r.ts.format("%m-%d %H:%M"),
            format!("{:?}", r.status),
            r.holdout.map(|h| format!("{h:.5}")).unwrap_or("-".into()),
            r.spot_check.map(|b| if b { "ok" } else { "FAIL" }).unwrap_or("-"),
            if r.champion { "C" } else { " " },
            if r.banked { "B" } else { " " },
            r.debug_rounds,
            idea
        );
    }
    Ok(())
}

pub fn jobs(ws: &Ws, n: usize) -> Result<()> {
    let rows: Vec<JobRecord> = store::read_jsonl(&ws.jobs())?;
    for j in rows.iter().rev().take(n) {
        println!(
            "{} {:<6} {:<6} {:<10} {:>6}s {}",
            j.ts.format("%m-%d %H:%M"),
            j.exp.as_deref().unwrap_or("-"),
            j.kind,
            j.status,
            j.elapsed_s.map(|e| format!("{e:.0}")).unwrap_or("-".into()),
            j.kernel_ref
        );
    }
    Ok(())
}

// ---------- S2: notifications, plan diffs, pause ----------

/// Desktop notification (best effort) plus stderr and Slack, at the level its title implies
/// (slackfmt::classify_title). Call sites that know their level use `notify_level`.
pub fn notify(title: &str, body: &str) {
    let (_, rest) = crate::slackfmt::split_title(title);
    notify_level(crate::slackfmt::classify_title(&rest), title, body);
}

/// Ping (needs the user, ignores quiet hours), Post, or Thread (daily thread).
pub fn notify_level(level: crate::slackfmt::Level, title: &str, body: &str) {
    eprintln!("[notify] {title}: {body}");
    crate::wire::slack_msg(crate::slackfmt::from_notify(level, title, body));
    // The app has focus, the competition is muted or snoozed there, or the desktop level
    // (`notify.settings`) or quiet hours say no: no desktop popup. Slack has its own levels.
    let Some(sound) = crate::api::notifyset::desktop_plan(level, title) else {
        return;
    };
    // Tests never pop desktop notifications on the developer's screen.
    if cfg!(test) {
        return;
    }
    let hint = if sound == hk_proto::NotifySound::Off { "--hint=boolean:suppress-sound:true" } else { "--hint=string:sound-name:message-new-instant" };
    let _ = std::process::Command::new("notify-send")
        .arg("--app-name=hk")
        .arg(hint)
        .arg(title)
        .arg(body)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

pub fn apply_plan_diff(ws: &Ws, g: &Gate, via: &str) -> Result<()> {
    let diff: PlanDiff = serde_json::from_value(g.data.get("diff").cloned().context("plan_diff gate without diff")?)?;
    store::save_json(&ws.plan_json(), &diff.proposed)?;
    decide(ws, g, GateStatus::Approved, g.data.clone())?;
    event(ws, "plan_applied", json!({"gate": g.id, "via": via}))?;
    // Slack hears about it once, from the PlanApplied happening.
    fire(ws, &Happening::PlanApplied { gate: Some(g.id.clone()), via: via.into() });
    Ok(())
}

/// G05: manual runs (`hk step|run|rerun|reconcile|strategist|audit|split`, `act.*`) refuse a
/// paused competition unless forced.
pub fn refuse_if_paused(ws: &Ws, force: bool) -> Result<()> {
    if force {
        return Ok(());
    }
    let st = context::load_state(ws)?;
    if st.paused {
        bail!("{} is paused ({}): resume it first, or pass --force / force: true", ws.slug, st.pause_reason.as_deref().unwrap_or("user"));
    }
    Ok(())
}

/// Pause or resume by the user (CLI, app, Slack). A user's pause is never undone by the login
/// watcher (G04): the slug leaves `auth_paused.json` and the reason becomes "user".
pub fn set_paused(ws: &Ws, paused: bool) -> Result<()> {
    set_paused_for(ws, paused, "user")
}

/// Pause/resume with a reason ("user" | "auth" | "overage"). Only a "user" call clears an auth
/// pause record; an "auth" resume is refused when the pause is not an auth pause.
pub fn set_paused_for(ws: &Ws, paused: bool, reason: &str) -> Result<()> {
    if !paused && reason != "user" {
        let st = context::load_state(ws)?;
        if st.paused && st.pause_reason.as_deref() != Some(reason) {
            bail!("{} is paused for '{}', not '{reason}': only the user resumes it", ws.slug, st.pause_reason.as_deref().unwrap_or("user"));
        }
    }
    context::set_pause(ws, paused, Some(reason))?;
    if reason == "user" {
        crate::serve::forget_auth_pause(ws);
    }
    event(ws, if paused { "paused" } else { "resumed" }, json!({"reason": reason}))?;
    // Paused means nothing spends Claude usage from now: stop the agents it has running (in
    // the service; the CLI pokes the service, whose rescan stops the loop and its agents).
    if paused {
        if let Ok(h) = tokio::runtime::Handle::try_current() {
            let (w, why) = (ws.clone(), if reason == "user" { "you paused the competition".to_string() } else { format!("the competition was paused ({reason})") });
            h.spawn(async move {
                let stopped = crate::adaptive::evict_comp(&w.slug, &why).await;
                if !stopped.is_empty() {
                    let _ = event(&w, "pause_stopped_agents", json!({"units": stopped}));
                }
            });
        }
    }
    Ok(())
}

pub fn ideas_print(ws: &Ws, all: bool) -> Result<()> {
    let list = crate::ideas::list(ws)?;
    let mut n = 0;
    for i in &list {
        if !all && !matches!(i.status, IdeaStatus::Queued | IdeaStatus::Running) {
            continue;
        }
        n += 1;
        let text: String = i.draft.text.chars().take(90).collect();
        println!(
            "{} {:<10} p{} {:<8} {}{}{}",
            i.id,
            format!("{:?}", i.source).to_lowercase(),
            i.draft.priority.unwrap_or(3),
            format!("{:?}", i.status).to_lowercase(),
            text,
            i.exp.as_deref().map(|e| format!(" → {e}")).unwrap_or_default(),
            i.reason.as_deref().map(|r| format!(" [{}]", r.chars().take(60).collect::<String>())).unwrap_or_default()
        );
    }
    if n == 0 {
        println!("no {}ideas", if all { "" } else { "queued " });
    }
    Ok(())
}

pub fn tombstones_print(ws: &Ws) -> Result<()> {
    let t = crate::ideas::tombstones(ws)?;
    if t.is_empty() {
        println!("no tombstones");
    }
    for x in t {
        println!("{} {} — {} [{}]", x.id, x.claim, x.reason.chars().take(100).collect::<String>(), x.evidence.join(","));
    }
    Ok(())
}

/// `hk comp allow`: add (or replace) an external source on the allowlist.
pub fn allow_source(ws: &Ws, src: AllowedSource) -> Result<()> {
    if src.reference.trim().is_empty() || src.licence.trim().is_empty() {
        bail!("a source needs a ref and a licence");
    }
    let mut c = load_comp(ws)?;
    c.allowed_sources.retain(|a| a.reference != src.reference);
    event(ws, "source_allowed", json!({"ref": src.reference, "kind": src.kind, "licence": src.licence}))?;
    println!("allowed {:?} {} ({})", src.kind, src.reference, src.licence);
    c.allowed_sources.push(src);
    store::save_json(&ws.comp_json(), &c)
}

#[cfg(test)]
mod s3_tests {
    use super::*;

    #[test]
    fn auto_probe_budget_keeps_the_reserve() {
        // cap 5, reserve 1: the harness may use 4 a day on its own, the user all 5.
        assert!(budget_allows(5, 1, 0, 1, true));
        assert!(budget_allows(5, 1, 3, 1, true));
        assert!(!budget_allows(5, 1, 4, 1, true));
        assert!(budget_allows(5, 1, 4, 1, false));
        assert!(!budget_allows(5, 1, 5, 1, false));
        // Finals need room for both picks.
        assert!(!budget_allows(5, 0, 4, 2, false));
        assert!(budget_allows(5, 0, 3, 2, false));
        // Reserve >= cap: never automatic.
        assert!(!budget_allows(1, 1, 0, 1, true));
        assert!(!budget_allows(2, 5, 0, 1, true));
    }

    #[test]
    fn kaggle_submissions_counted_by_utc_day() {
        let subs = vec![json!({"date": "2026-11-28T01:02:03"}), json!({"date": "2026-11-28 23:00:00"}), json!({"date": "2026-11-27T23:59:59"}), json!({})];
        let d = chrono::NaiveDate::from_ymd_opt(2026, 11, 28).unwrap();
        assert_eq!(kaggle_submissions_today(&subs, d), 2);
    }

    #[test]
    fn old_comp_json_loads_with_s3_defaults() {
        let old = json!({"slug": "t", "competition": "titanic", "metric": "accuracy", "direction": "max", "scorer": "holdout",
            "task": "binary", "id_col": "id", "target_cols": ["y"], "train_file": "a", "test_file": "b", "sample_submission": "c",
            "holdout_frac": 0.2, "n_folds": 5, "seed": 1, "smoke_rows": 10, "daily_submission_cap": 5, "target": "x",
            "deadline": null, "out_of_scope": []});
        let c: Comp = serde_json::from_value(old).unwrap();
        assert!(c.autonomy.auto_lb_probe);
        assert_eq!(c.autonomy.submission_reserve, 1);
        assert_eq!(c.workspace_cap_gb, 2.0);
        assert!(c.allowed_sources.is_empty() && c.public_code_policy.is_none());
        let s: State = serde_json::from_value(json!({"phase": "explore", "champion": null, "next_exp_seq": 3, "split_sha": null})).unwrap();
        assert!(s.deadline_phase.is_none() && s.last_idle_notify.is_none());
    }
}

#[cfg(test)]
mod audit_fix_tests {
    use super::*;

    #[test]
    fn a_gate_is_submitted_once() {
        let logged = vec![json!({"exp": "e1", "gate": "g0003", "via": "auto", "message": "m"}), json!({"exp": "e2", "message": "x"})];
        assert!(gate_submitted(&logged, "g0003"));
        assert!(!gate_submitted(&logged, "g0004"));
        assert!(!gate_submitted(&[], "g0003"));
    }
}
