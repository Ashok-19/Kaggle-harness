//! Connects loop events to the outside world: git commits/tags/pushes and Slack.
//!
//! `ops::fire` calls hooks synchronously; this module turns each event into a message on one
//! queue, processed in order by a background task, so git history follows the ledger exactly
//! and a slow network call never blocks the loop. `flush()` drains the queue before exit.
//! Slack messages go through the outbox (slackout.rs): pings at once, posts and thread replies
//! batched per competition and held in quiet hours. `background()` runs the periodic jobs of
//! `hk run`: the Slack input owner (slackrt.rs), daily digests and hourly pushes.

use crate::gitsync;
use crate::model::*;
use crate::notify::{self, Client};
use crate::ops::{self, Happening};
use crate::paths::Ws;
use crate::slackfmt::{self, Level, Msg};
use crate::slackout::{self, Outbox};
use crate::{digest, slackcmd, slackrt};
use serde_json::json;
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot};

enum WMsg {
    Ev(Ws, Happening),
    Note(Msg),
    Flush(oneshot::Sender<()>),
}

static TX: OnceLock<mpsc::UnboundedSender<WMsg>> = OnceLock::new();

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
            let _ = tx.send(WMsg::Ev(ws.clone(), h.clone()));
        }
    }));
}

/// Queue a notification for Slack at its level.
pub fn slack_msg(m: Msg) {
    if let Some(tx) = TX.get() {
        let _ = tx.send(WMsg::Note(m));
    }
}

/// Wait until every queued event has been handled and the outbox is sent (or, in quiet hours,
/// spooled). Call before the process exits.
pub async fn flush() {
    let Some(tx) = TX.get() else { return };
    let (s, r) = oneshot::channel();
    if tx.send(WMsg::Flush(s)).is_ok() {
        let _ = tokio::time::timeout(std::time::Duration::from_secs(600), r).await;
    }
}

/// Submit gates wait this long before their ping: an automatic probe decides them itself.
const SUBMIT_SETTLE: Duration = Duration::from_secs(30);

#[derive(Default)]
struct Out {
    outbox: Outbox,
    /// Gate pings waiting to settle: (when, slug, gate).
    delayed: Vec<(Instant, String, String)>,
    /// Non-urgent posts held while the app is in use (G47).
    away: Vec<slackout::Item>,
}

static AWAY_N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Posts held for the away window (G47), for `app.presence`.
pub fn away_held() -> usize {
    AWAY_N.load(std::sync::atomic::Ordering::SeqCst)
}

/// At most this many held posts; more are folded per competition into one (G36).
const AWAY_CAP: usize = 100;

/// Send with 3 tries (2 s, then 8 s apart); a message that still fails is logged and dropped.
async fn send_retry(c: &Client, m: &Msg) {
    let mut last = None;
    for (i, wait) in [0u64, 2, 8].into_iter().enumerate() {
        if wait > 0 {
            tokio::time::sleep(Duration::from_secs(wait)).await;
        }
        match slackout::send(c, m).await {
            Ok(_) => return,
            Err(e) => {
                eprintln!("[slack] send (try {}): {e:#}", i + 1);
                last = Some(e);
            }
        }
    }
    if let Some(e) = last {
        crate::serve::log("WARN", m.slug.as_deref(), &format!("slack message dropped after 3 tries: {e:#}"));
    }
}

impl Out {
    async fn deliver(&mut self, force: bool) {
        let Some(c) = Client::load() else {
            // Not configured: nothing to send, nothing to keep.
            self.outbox.take_all();
            self.delayed.clear();
            return;
        };
        let quiet = notify::quiet_now();
        if !quiet {
            self.outbox.extend(slackout::claim_held(&c.home));
        }
        let now = Instant::now();
        let ready: Vec<(String, String)> = self.delayed.iter().filter(|d| force || d.0 <= now).map(|d| (d.1.clone(), d.2.clone())).collect();
        self.delayed.retain(|d| !(force || d.0 <= now));
        for (slug, gate) in ready {
            post_gate(&c, &slug, &gate).await;
        }
        // G47: while the app is in use, non-urgent posts wait for the away window.
        let hold = crate::presence::holding();
        for m in self.outbox.take_due(chrono::Utc::now(), quiet, force) {
            if hold && !force && !crate::presence::urgent(&m) {
                self.away.push(slackout::Item { at: chrono::Utc::now(), msg: m });
                continue;
            }
            send_retry(&c, &m).await;
        }
        if self.away.len() > AWAY_CAP {
            self.away = slackout::fold(std::mem::take(&mut self.away));
        }
        if !self.away.is_empty() && (force || (!hold && !quiet)) {
            let items = crate::presence::unread(std::mem::take(&mut self.away), crate::api::meta::seen_at);
            if force {
                if let Err(e) = slackout::spool(&c.home, &items) {
                    eprintln!("[slack] spool: {e:#}");
                }
            } else {
                for m in slackout::fold(items).into_iter().map(|i| i.msg) {
                    send_retry(&c, &m).await;
                }
            }
        }
        AWAY_N.store(self.away.len(), std::sync::atomic::Ordering::SeqCst);
        if force && self.outbox.len() > 0 {
            if let Err(e) = slackout::spool(&c.home, &self.outbox.take_all()) {
                eprintln!("[slack] spool: {e:#}");
            }
        }
    }

    fn queue(&mut self, m: Msg) {
        self.outbox.push(m, chrono::Utc::now());
    }
}

async fn post_gate(c: &Client, slug: &str, gate: &str) {
    let Some(g) = notify::gate_now(&c.home, slug, gate) else { return };
    if g.status != GateStatus::Open {
        return;
    }
    if let Err(e) = c.post_gate(slug, &g).await {
        eprintln!("[slack] gate {slug}/{gate}: {e:#}");
    }
}

async fn worker(mut rx: mpsc::UnboundedReceiver<WMsg>) {
    let mut out = Out::default();
    let mut tick = tokio::time::interval(Duration::from_secs(5));
    loop {
        tokio::select! {
            m = rx.recv() => {
                let Some(m) = m else { break };
                match m {
                    WMsg::Ev(ws, h) => {
                        if let Err(e) = handle(&ws, &h, &mut out).await {
                            eprintln!("[wire] {}: {e:#}", ws.slug);
                            let _ = ops::event(&ws, "wire_error", json!({"error": format!("{e:#}"), "happening": h}));
                        }
                    }
                    WMsg::Note(m) => {
                        let ping = m.level == Level::Ping;
                        out.queue(m);
                        if ping {
                            out.deliver(false).await;
                        }
                    }
                    WMsg::Flush(s) => {
                        out.deliver(true).await;
                        let _ = s.send(());
                    }
                }
            }
            _ = tick.tick() => {
                if out.outbox.len() > 0 || !out.delayed.is_empty() || !out.away.is_empty() || (slackout::has_held(&crate::paths::hk_home()) && !notify::quiet_now()) {
                    out.deliver(false).await;
                }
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
            ops::notify_level(Level::Thread, &format!("hk {}: git commit refused", ws.slug), &format!("{e:#}"));
            Err(e)
        }
    }
}

async fn push(ws: &Ws, reason: &str) {
    if let Err(e) = gitsync::push(ws, reason).await {
        eprintln!("[wire] push refused: {e:#}");
    }
}

async fn handle(ws: &Ws, h: &Happening, out: &mut Out) -> anyhow::Result<()> {
    let git = git_on(ws);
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
        Happening::NewChampion { exp, .. } => {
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
        }
        Happening::Submitted { exp, via, gate, .. } => {
            if git {
                let _ = commit(ws, &format!("{exp}: submitted ({via})"), &[]).await;
                push(ws, "submission").await;
            }
            // An automatic probe decided its own gate: no ping for it.
            if via == "auto" {
                out.delayed.retain(|d| !(d.1 == ws.slug && &d.2 == gate));
            }
        }
        Happening::LbScore { exp, lb, .. } => {
            if git {
                if let Some(sha) = gitsync::exp_commit(ws, exp) {
                    gitsync::tag(ws, &format!("lb/{exp}-{lb:.5}"), &sha).await?;
                    push(ws, "lb").await;
                }
            }
        }
        Happening::GateOpened { id, kind, .. } => {
            let wait = if kind == "submit" { SUBMIT_SETTLE } else { Duration::ZERO };
            out.delayed.push((Instant::now() + wait, ws.slug.clone(), id.clone()));
            if wait.is_zero() {
                out.deliver(false).await;
            }
            return Ok(());
        }
        Happening::GateDecided { id, kind, status } => {
            if git {
                let _ = commit(ws, &format!("gate {id} ({kind}): {status:?}"), &[]).await;
            }
            out.delayed.retain(|d| !(d.1 == ws.slug && &d.2 == id));
            if let Some(c) = Client::load() {
                let auto = ops::gates(ws).ok().and_then(|g| g.get(id).map(|g| g.data.get("via").and_then(|v| v.as_str()) == Some("auto"))).unwrap_or(false);
                let via = slackcmd::take_via(&ws.slug, id).unwrap_or_else(|| if auto { "automatically".into() } else { "from the CLI".into() });
                if let Err(e) = c.gate_decided(&ws.slug, id, &via).await {
                    eprintln!("[slack] gate {}/{id}: {e:#}", ws.slug);
                }
            }
            return Ok(());
        }
        Happening::PlanApplied { via, .. } => {
            if git {
                let _ = commit(ws, &format!("plan updated ({via})"), &[]).await;
                push(ws, "plan").await;
            }
        }
        Happening::FinalPicks { picks, .. } => {
            if git {
                for (i, p) in picks.iter().enumerate().take(2) {
                    if let Some(sha) = gitsync::exp_commit(ws, p) {
                        let _ = gitsync::tag(ws, &format!("final-{}", i + 1), &sha).await;
                    }
                }
                push(ws, "finals").await;
            }
        }
        Happening::ChampionRevoked { .. } | Happening::PhaseChanged { .. } | Happening::BankPruned { .. } => {}
    }
    if notify::configured() {
        if let Some(m) = slackfmt::happening(&slackfmt::Ctx::load(ws), h) {
            let ping = m.level == Level::Ping;
            out.queue(m);
            if ping {
                out.deliver(false).await;
            }
        }
    }
    Ok(())
}

// ---------- periodic jobs for `hk run` ----------

static OWNER: OnceLock<tokio::sync::watch::Sender<bool>> = OnceLock::new();

/// Start the Slack input owner loop once per process (it takes the lock when it can).
fn start_owner() {
    if OWNER.get().is_none() {
        let (tx, rx) = tokio::sync::watch::channel(false);
        if OWNER.set(tx).is_ok() {
            tokio::spawn(slackrt::owner_loop(rx));
        }
    }
}

/// Stop owning Slack input (closes the socket, releases the lock). Used on shutdown.
pub fn stop_owner() {
    if let Some(tx) = OWNER.get() {
        let _ = tx.send(true);
    }
}

/// One competition's periodic jobs: the daily digest and the hourly push.
/// `active`: the loop runs. Paused competitions only get the cards that need the user (no
/// compute, no digest, no push).
async fn periodic(slug: &str, active: bool) {
    if let Ok(ws) = Ws::open(slug) {
        // Earlier work imported but never answered: its card, even while paused.
        if let Err(e) = crate::prior_work::ensure_gate(&ws) {
            println!("{slug}: prior work gate: {e:#}");
        }
        if !active {
            return;
        }
        if notify::configured() && !notify::quiet_now() && digest::due(&ws, chrono::Local::now()) {
            if let (Some(c), Ok(m)) = (Client::load(), digest::build_msg(&ws, chrono::Utc::now())) {
                if c.post_msg(&m, None).await.is_ok() {
                    let _ = digest::mark_sent(&ws);
                }
            }
        }
        if git_on(&ws) && gitsync::push_due(&ws) {
            push(&ws, "hourly").await;
        }
        // Your preferences that nothing acted on for 7 days are escalated (docs/serve-kickoff.md).
        let _ = crate::directions::escalate_stale(&ws);
    }
}

/// Periodic jobs while `hk run` is alive: the Slack input owner (if this process gets the
/// lock), the daily digest and hourly git pushes. Errors are logged, never fatal.
pub async fn background(slug: String) {
    start_owner();
    loop {
        periodic(&slug, true).await;
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    }
}

/// The supervisor's one timer loop over all its competitions (`slugs()` is asked every
/// round): digests and hourly pushes, plus the Slack input owner. Replaces `background(slug)`
/// under `hk serve`. Ends when `stop` turns true.
pub async fn timers_all(slugs: impl Fn() -> Vec<(String, bool)> + Send + 'static, mut stop: tokio::sync::watch::Receiver<bool>) {
    start_owner();
    loop {
        for (slug, active) in slugs() {
            periodic(&slug, active).await;
        }
        tokio::select! {
            _ = tokio::time::sleep(std::time::Duration::from_secs(5)) => {}
            _ = stop.changed() => return,
        }
        if *stop.borrow() {
            return;
        }
    }
}
