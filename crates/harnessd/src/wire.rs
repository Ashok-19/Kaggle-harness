//! Connects loop events to the outside world: git commits/tags/pushes and Slack.
//!
//! `ops::fire` calls hooks synchronously; this module turns each event into a message on one
//! queue, processed in order by a background task, so git history follows the ledger exactly
//! and a slow network call never blocks the loop. `flush()` drains the queue before exit.
//! `background()` runs the periodic jobs of `hk run`: Slack polling (commands, gate reactions),
//! daily digests and hourly pushes.

use crate::gitsync;
use crate::ideas;
use crate::model::*;
use crate::notify::{self, Command};
use crate::ops::{self, Happening};
use crate::paths::Ws;
use crate::{context, digest};
use serde_json::json;
use std::sync::OnceLock;
use tokio::sync::{mpsc, oneshot};

enum Msg {
    Ev(Ws, Happening),
    Text(String),
    Flush(oneshot::Sender<()>),
}

static TX: OnceLock<mpsc::UnboundedSender<Msg>> = OnceLock::new();

/// Start the event worker and register the hook. Call once, inside the tokio runtime.
pub fn init() {
    if TX.get().is_some() {
        return;
    }
    let (tx, rx) = mpsc::unbounded_channel();
    if TX.set(tx).is_err() {
        return;
    }
    tokio::spawn(worker(rx));
    ops::add_hook(Box::new(|ws: &Ws, h: &Happening| {
        if let Some(tx) = TX.get() {
            let _ = tx.send(Msg::Ev(ws.clone(), h.clone()));
        }
    }));
}

/// Forward a notification to Slack (quiet hours respected by notify::post_info).
pub fn slack_text(text: String) {
    if let Some(tx) = TX.get() {
        let _ = tx.send(Msg::Text(text));
    }
}

/// Wait until every queued event has been handled (call before the process exits).
pub async fn flush() {
    let Some(tx) = TX.get() else { return };
    let (s, r) = oneshot::channel();
    if tx.send(Msg::Flush(s)).is_ok() {
        let _ = tokio::time::timeout(std::time::Duration::from_secs(600), r).await;
    }
}

async fn worker(mut rx: mpsc::UnboundedReceiver<Msg>) {
    while let Some(m) = rx.recv().await {
        match m {
            Msg::Ev(ws, h) => {
                if let Err(e) = handle(&ws, &h).await {
                    eprintln!("[wire] {}: {e:#}", ws.slug);
                    let _ = ops::event(&ws, "wire_error", json!({"error": format!("{e:#}"), "happening": h}));
                }
            }
            Msg::Text(t) => {
                let _ = notify::post_info(&t).await;
            }
            Msg::Flush(s) => {
                let _ = s.send(());
            }
        }
    }
}

fn git_on(ws: &Ws) -> bool {
    matches!(gitsync::load(ws), Ok(Some(_)))
}

/// Commit, then return the sha (or the experiment's existing commit).
async fn commit(ws: &Ws, msg: &str, trailers: &[(&str, &str)]) -> anyhow::Result<Option<String>> {
    match gitsync::commit(ws, msg, trailers).await {
        Ok(sha) => Ok(sha),
        Err(e) => {
            // Scanner refusals and git errors never stop the loop; the user is told.
            ops::notify(&format!("hk {}: git commit refused", ws.slug), &format!("{e:#}"));
            Err(e)
        }
    }
}

async fn push(ws: &Ws, reason: &str) {
    if let Err(e) = gitsync::push(ws, reason).await {
        eprintln!("[wire] push refused: {e:#}");
    }
}

async fn handle(ws: &Ws, h: &Happening) -> anyhow::Result<()> {
    let git = git_on(ws);
    let s = &ws.slug;
    match h {
        Happening::LedgerRow { exp, idea_id, status, holdout, .. } => {
            if git {
                let msg = format!(
                    "{exp}: {status:?}{}",
                    holdout.map(|x| format!(" holdout {x:.5}")).unwrap_or_default()
                );
                let mut tr: Vec<(&str, &str)> = vec![("Hk-Exp", exp.as_str())];
                if let Some(i) = idea_id {
                    tr.push(("Hk-Idea", i.as_str()));
                }
                let _ = commit(ws, &msg, &tr).await;
            }
        }
        Happening::NewChampion { exp, holdout, previous } => {
            if git {
                let sha = match gitsync::exp_commit(ws, exp) {
                    Some(x) => Some(x),
                    None => commit(ws, &format!("{exp}: new champion"), &[("Hk-Exp", exp.as_str())]).await.ok().flatten(),
                };
                if let Some(sha) = sha {
                    gitsync::tag(ws, &format!("champion/{exp}"), &sha).await?;
                }
                push(ws, "champion").await;
            }
            let _ = notify::post_info(&format!(
                "*{s}*: new champion `{exp}` holdout {holdout:.5}{}",
                previous.as_ref().map(|p| format!(" (was `{p}`)")).unwrap_or_default()
            ))
            .await;
        }
        Happening::ChampionRevoked { exp, restored } => {
            let _ = notify::post(&format!("*{s}*: champion `{exp}` revoked by the audit; restored {:?}", restored), None).await;
        }
        Happening::Submitted { exp, via, .. } => {
            if git {
                let _ = commit(ws, &format!("{exp}: submitted ({via})"), &[]).await;
                push(ws, "submission").await;
            }
            let _ = notify::post_info(&format!("*{s}*: submitted `{exp}` ({via})")).await;
        }
        Happening::LbScore { exp, holdout, lb } => {
            if git {
                if let Some(sha) = gitsync::exp_commit(ws, exp) {
                    gitsync::tag(ws, &format!("lb/{exp}-{lb:.5}"), &sha).await?;
                    push(ws, "lb").await;
                }
            }
            let _ = notify::post_info(&format!(
                "*{s}*: `{exp}` LB {lb:.5}{}",
                holdout.map(|h| format!(" (holdout {h:.5})")).unwrap_or_default()
            ))
            .await;
        }
        Happening::GateOpened { id, .. } => {
            if let Some(g) = ops::gates(ws)?.get(id) {
                let _ = notify::post_gate(s, g).await;
            }
        }
        Happening::GateDecided { id, kind, status } => {
            if git {
                let _ = commit(ws, &format!("gate {id} ({kind}): {status:?}"), &[]).await;
            }
        }
        Happening::PlanApplied { via, .. } => {
            if git {
                let _ = commit(ws, &format!("plan updated ({via})"), &[]).await;
                push(ws, "plan").await;
            }
            let plan = context::plan_text(ws).unwrap_or_default();
            let _ = notify::post_info(&format!("*{s}*: plan updated ({via})\n{plan}")).await;
        }
        Happening::PhaseChanged { from, to } => {
            let _ = notify::post(&format!("*{s}*: phase {} → *{to}*", from.as_deref().unwrap_or("-")), None).await;
        }
        Happening::FinalPicks { gate, picks, due } => {
            if git {
                for (i, p) in picks.iter().enumerate().take(2) {
                    if let Some(sha) = gitsync::exp_commit(ws, p) {
                        let _ = gitsync::tag(ws, &format!("final-{}", i + 1), &sha).await;
                    }
                }
                push(ws, "finals").await;
            }
            let _ = notify::post(
                &format!(
                    "*{s}*: FINAL PICKS proposed ({gate}): {}. Default applies {}. You must tick the two finals on the Kaggle website.",
                    picks.join(", "),
                    due.format("%Y-%m-%d %H:%M UTC")
                ),
                None,
            )
            .await;
        }
        Happening::BankPruned { .. } => {}
    }
    Ok(())
}

// ---------- periodic jobs for `hk run` ----------

fn status_text(slug: Option<&str>) -> String {
    let slugs: Vec<String> = match slug {
        Some(s) => vec![s.to_string()],
        None => std::fs::read_dir(crate::paths::hk_home().join("comps"))
            .map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect())
            .unwrap_or_default(),
    };
    let mut out = vec![];
    for s in slugs {
        let line = (|| -> anyhow::Result<String> {
            let ws = Ws::open(&s)?;
            let comp = ops::load_comp(&ws)?;
            let st = context::load_state(&ws)?;
            let open = ops::gates(&ws)?.values().filter(|g| g.status == GateStatus::Open).count();
            Ok(format!(
                "*{s}* [{}{}] {} | open gates {open}",
                st.phase,
                if st.paused { ", paused" } else { "" },
                context::goal_line(&ws, &comp)?.trim_start_matches("GOAL: ")
            ))
        })();
        out.push(line.unwrap_or_else(|e| format!("*{s}*: {e}")));
    }
    if out.is_empty() {
        "no competitions".into()
    } else {
        out.join("\n")
    }
}

async fn exec(cmd: Command) {
    let reply = match cmd {
        Command::Status(slug) => status_text(slug.as_deref()),
        Command::Pause(s) => match Ws::open(&s).and_then(|ws| ops::set_paused(&ws, true)) {
            Ok(()) => format!("paused {s}"),
            Err(e) => format!("pause {s}: {e}"),
        },
        Command::Resume(s) => match Ws::open(&s).and_then(|ws| ops::set_paused(&ws, false)) {
            Ok(()) => format!("resumed {s}"),
            Err(e) => format!("resume {s}: {e}"),
        },
        Command::Idea { slug, text } => match Ws::open(&slug) {
            Ok(ws) => {
                let draft = IdeaDraft { text, priority: Some(2), ..Default::default() };
                match ideas::add(&ws, draft, IdeaSource::User) {
                    Ok(Ok(i)) => format!("{slug}: added {} (deadline {})", i.id, i.deadline.map(|d| d.format("%m-%d %H:%M UTC").to_string()).unwrap_or_default()),
                    Ok(Err(r)) => format!("{slug}: refused: {}", r.reason),
                    Err(e) => format!("{slug}: {e}"),
                }
            }
            Err(e) => format!("{slug}: {e}"),
        },
        Command::Approve { slug, gate } => decide(&slug, &gate, true).await,
        Command::Reject { slug, gate } => decide(&slug, &gate, false).await,
        Command::Help | Command::Unknown(_) => return, // answered inside notify::poll_once
    };
    let _ = notify::post(&reply, None).await;
}

async fn decide(slug: &str, gate: &str, approve: bool) -> String {
    let ws = match Ws::open(slug) {
        Ok(w) => w,
        Err(e) => return format!("{slug}: {e}"),
    };
    match ops::gate_decide(&ws, gate, approve).await {
        Ok(()) => format!("{slug}: {} {gate}", if approve { "approved" } else { "rejected" }),
        Err(e) => format!("{slug}: {gate}: {e:#}"),
    }
}

/// Periodic jobs while `hk run` is alive: Slack commands and gate reactions, the daily digest,
/// and hourly git pushes. Errors are logged, never fatal.
pub async fn background(slug: String) {
    let mut last_poll = std::time::Instant::now() - notify::poll_interval();
    loop {
        if notify::configured() && last_poll.elapsed() >= notify::poll_interval() {
            last_poll = std::time::Instant::now();
            match notify::poll_once().await {
                Ok(cmds) => {
                    for c in cmds {
                        exec(c).await;
                    }
                }
                Err(e) => eprintln!("[wire] slack poll: {e:#}"),
            }
        }
        if let Ok(ws) = Ws::open(&slug) {
            if notify::configured() && digest::due(&ws, chrono::Local::now()) {
                if let Ok(text) = digest::build(&ws) {
                    if notify::post(&text, None).await.is_ok() {
                        let _ = digest::mark_sent(&ws);
                    }
                }
            }
            if git_on(&ws) && gitsync::push_due(&ws) {
                push(&ws, "hourly").await;
            }
        }
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    }
}
