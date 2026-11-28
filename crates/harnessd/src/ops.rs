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

pub fn load_comp(ws: &Ws) -> Result<Comp> {
    store::load_json(&ws.comp_json())
}

pub fn event(ws: &Ws, kind: &str, data: Value) -> Result<()> {
    store::append_jsonl(&ws.events(), &Event { ts: now(), kind: kind.into(), data })
}

pub fn mission_md(c: &Comp) -> String {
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
        deadline = c.deadline.as_deref().unwrap_or("not set"),
        em = c.roles.experimenter.model,
        ee = c.roles.experimenter.effort,
        mt = c.roles.experimenter.max_turns,
        oos = if c.out_of_scope.is_empty() { "- none listed".to_string() } else { c.out_of_scope.iter().map(|s| format!("- {s}")).collect::<Vec<_>>().join("\n") },
    )
}

pub fn comp_new(comp: Comp) -> Result<Ws> {
    let ws = Ws::create(&comp.slug)?;
    store::save_json(&ws.comp_json(), &comp)?;
    std::fs::write(ws.mission_md(), mission_md(&comp))?;
    store::save_json(&ws.state_json(), &State { phase: "onboard".into(), ..Default::default() })?;
    store::save_json(&ws.plan_json(), &Plan::default())?;
    open_gate(&ws, "mission", "Approve the objective contract (mission.md)", json!({}))?;
    event(&ws, "comp_created", json!({"competition": comp.competition}))?;
    Ok(ws)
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

pub fn open_gate(ws: &Ws, kind: &str, summary: &str, data: Value) -> Result<String> {
    let n = gates(ws)?.len() + 1;
    let id = format!("g{n:03}");
    store::append_jsonl(
        &ws.gates(),
        &Gate { id: id.clone(), kind: kind.into(), status: GateStatus::Open, ts: now(), summary: summary.into(), data },
    )?;
    event(ws, "gate_open", json!({"id": id, "kind": kind}))?;
    Ok(id)
}

fn decide(ws: &Ws, g: &Gate, status: GateStatus, data: Value) -> Result<()> {
    store::append_jsonl(
        &ws.gates(),
        &Gate { id: g.id.clone(), kind: g.kind.clone(), status, ts: now(), summary: g.summary.clone(), data },
    )?;
    event(ws, "gate_decided", json!({"id": g.id, "kind": g.kind, "status": status}))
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

pub async fn gate_decide(ws: &Ws, id: &str, approve: bool) -> Result<()> {
    let gs = gates(ws)?;
    let g = gs.get(id).with_context(|| format!("no gate {id}"))?.clone();
    if g.status != GateStatus::Open {
        bail!("gate {id} is already {:?}", g.status);
    }
    if !approve {
        decide(ws, &g, GateStatus::Rejected, g.data.clone())?;
        println!("rejected {id}");
        return Ok(());
    }
    match g.kind.as_str() {
        "mission" => {
            let mut c = load_comp(ws)?;
            c.approved = true;
            store::save_json(&ws.comp_json(), &c)?;
            decide(ws, &g, GateStatus::Approved, g.data.clone())?;
            println!("mission approved. Next: `hk split {}`", ws.slug);
        }
        "submit" => {
            let r = do_submit(ws, &g).await;
            match r {
                Ok(data) => {
                    decide(ws, &g, GateStatus::Approved, data)?;
                }
                Err(e) => {
                    event(ws, "submit_failed", json!({"gate": id, "error": e.to_string()}))?;
                    return Err(e);
                }
            }
        }
        "plan_diff" => apply_plan_diff(ws, &g, "approved by user")?,
        other => bail!("unknown gate kind {other}"),
    }
    Ok(())
}

// ---------- submissions (LB probes) ----------

fn submission_file(ws: &Ws, exp: &str) -> std::path::PathBuf {
    ws.jobs_dir().join(exp).join("full").join("out").join("submission.csv")
}

fn approved_submissions_today(ws: &Ws) -> Result<usize> {
    let rows: Vec<Gate> = store::read_jsonl(&ws.gates())?;
    let today = now().date_naive();
    Ok(rows
        .iter()
        .filter(|g| g.kind == "submit" && g.status == GateStatus::Approved && g.ts.date_naive() == today)
        .count())
}

pub fn submit_request(ws: &Ws, exp: &str) -> Result<String> {
    let comp = load_comp(ws)?;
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
    let used = approved_submissions_today(ws)?;
    let reserve = 1;
    if used + reserve >= comp.daily_submission_cap as usize {
        bail!("daily submission budget used: {used} of {} (reserve {reserve})", comp.daily_submission_cap);
    }
    let id = open_gate(
        ws,
        "submit",
        &format!("LB probe {exp} (holdout {:.5})", row.holdout.unwrap_or(f64::NAN)),
        json!({"exp": exp, "file": f, "sha256": hash, "holdout": row.holdout}),
    )?;
    Ok(id)
}

async fn do_submit(ws: &Ws, g: &Gate) -> Result<Value> {
    let comp = load_comp(ws)?;
    let exp = g.data["exp"].as_str().context("gate without exp")?.to_string();
    let file = std::path::PathBuf::from(g.data["file"].as_str().context("gate without file")?);
    let bytes = std::fs::read(&file)?;
    if Some(store::sha256_hex(&bytes).as_str()) != g.data["sha256"].as_str() {
        bail!("submission file changed since the gate opened");
    }
    let holdout = g.data["holdout"].as_f64();
    let kg = Kaggle::new()?;
    let msg = format!("hk {} {exp} holdout {}", ws.slug, holdout.map(|h| format!("{h:.5}")).unwrap_or("-".into()));
    kg.submit(&comp.competition, &file, &msg).await?;
    println!("submitted {exp}; waiting for the public score ...");
    event(ws, "submitted", json!({"exp": exp, "message": msg}))?;
    let mut lb = None;
    for _ in 0..40 {
        tokio::time::sleep(Duration::from_secs(15)).await;
        let subs = kg.submissions(&comp.competition).await?;
        if let Some(s) = subs.iter().find(|s| s.get("description").and_then(|d| d.as_str()) == Some(msg.as_str())) {
            let score = s
                .get("publicScore")
                .or_else(|| s.get("public_score"))
                .and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|x| x.parse().ok())));
            if score.is_some() {
                lb = score;
                break;
            }
        }
    }
    let Some(lb) = lb else {
        println!("no public score yet; re-run `hk lb {} {exp}` later", ws.slug);
        return Ok(json!({"exp": exp, "submitted": true, "lb": null}));
    };
    record_lb(ws, &exp, holdout, lb)?;
    Ok(json!({"exp": exp, "submitted": true, "lb": lb}))
}

pub fn record_lb(ws: &Ws, exp: &str, holdout: Option<f64>, lb: f64) -> Result<()> {
    let mut st = context::load_state(ws)?;
    if let Some(h) = holdout {
        st.transfer.push(TransferPoint { exp: exp.into(), holdout: h, lb, ts: now() });
    }
    if let Some(c) = st.champion.as_mut() {
        if c.exp == exp {
            c.lb = Some(lb);
        }
    }
    store::save_json(&ws.state_json(), &st)?;
    event(ws, "lb_score", json!({"exp": exp, "holdout": holdout, "lb": lb}))?;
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
    let score = s
        .get("publicScore")
        .or_else(|| s.get("public_score"))
        .and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|x| x.parse().ok())))
        .context("submission has no public score yet")?;
    let rows: Vec<LedgerRow> = store::read_jsonl(&ws.ledger())?;
    let holdout = rows.iter().rev().find(|r| r.exp == exp).and_then(|r| r.holdout);
    record_lb(ws, exp, holdout, score)
}

/// Refresh the frontier (top-3 public LB score).
pub async fn frontier(ws: &Ws) -> Result<()> {
    let comp = load_comp(ws)?;
    let kg = Kaggle::new()?;
    let top = kg.leaderboard_top(&comp.competition, 3).await?;
    let mut st = context::load_state(ws)?;
    st.frontier.top3_lb = top.get(2).or(top.last()).copied();
    st.frontier.updated = Some(now());
    store::save_json(&ws.state_json(), &st)?;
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

/// Desktop notification (best effort) plus stderr.
pub fn notify(title: &str, body: &str) {
    eprintln!("[notify] {title}: {body}");
    let _ = std::process::Command::new("notify-send")
        .arg("--app-name=hk")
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
    notify(&format!("hk {}: plan updated", ws.slug), &diff.proposed.bet);
    Ok(())
}

pub fn set_paused(ws: &Ws, paused: bool) -> Result<()> {
    let mut st = context::load_state(ws)?;
    st.paused = paused;
    store::save_json(&ws.state_json(), &st)?;
    event(ws, if paused { "paused" } else { "resumed" }, json!({}))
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
