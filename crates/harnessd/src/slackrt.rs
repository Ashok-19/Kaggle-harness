//! The owner of Slack input: one process at a time (socket::OwnerLock). It reads commands,
//! clicks and reactions over Socket Mode when the app token is set up, else by polling, and
//! runs them. Slow work runs on a job queue so acks are never late.

use crate::model::GateStatus;
use crate::notify::{self, Client, GateMsg, Polled};
use crate::slackcmd::{self, Cmd, Out, Reply, Seen};
use crate::slackfmt;
use crate::socket::{self, Driver, Envelope, Grace, Kind, OwnerLock};
use anyhow::Result;
use futures_util::future::BoxFuture;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};

type Job = BoxFuture<'static, ()>;

/// Where an answer goes.
#[derive(Clone, Debug)]
pub enum ReplyTo {
    /// The interaction's response_url; `replace`: replace the message the click came from.
    Url(String, bool),
    /// chat.postEphemeral to the user in the channel.
    Ephemeral,
}

pub struct Rt {
    pub client: Client,
    grace: Mutex<Grace>,
    seen: Mutex<Seen>,
    jobs: mpsc::UnboundedSender<Job>,
    busy: Arc<AtomicUsize>,
}

impl Rt {
    pub fn start(client: Client) -> Arc<Rt> {
        let (tx, mut rx) = mpsc::unbounded_channel::<Job>();
        let busy = Arc::new(AtomicUsize::new(0));
        let b2 = busy.clone();
        tokio::spawn(async move {
            while let Some(j) = rx.recv().await {
                j.await;
                b2.fetch_sub(1, Ordering::SeqCst);
            }
        });
        Arc::new(Rt { client, grace: Mutex::new(Grace::default()), seen: Mutex::new(Seen::new(2000)), jobs: tx, busy })
    }

    fn spawn(&self, j: Job) {
        self.busy.fetch_add(1, Ordering::SeqCst);
        if self.jobs.send(j).is_err() {
            self.busy.fetch_sub(1, Ordering::SeqCst);
        }
    }

    /// Nothing queued and no undo window open.
    pub fn idle(&self) -> bool {
        self.busy.load(Ordering::SeqCst) == 0 && self.grace.lock().unwrap().len() == 0
    }

    fn first(&self, key: &str) -> bool {
        self.seen.lock().unwrap().first(key)
    }

    /// Send what a command produced: the reply where it belongs, the receipt to the channel.
    pub async fn deliver(&self, out: Out, to: ReplyTo) {
        if let Some(m) = &out.receipt {
            if let Err(e) = self.client.post_msg(m, None).await {
                eprintln!("[slack] receipt: {e:#}");
            }
        }
        let r = match (&out.reply, &to) {
            (Some(r), ReplyTo::Url(u, replace)) => self.client.respond(u, &r.ephemeral_json(*replace)).await,
            (None, ReplyTo::Url(u, true)) => self.client.respond(u, &json!({"delete_original": true})).await,
            (Some(r), ReplyTo::Ephemeral) => self.client.ephemeral(&r.text, Some(r.blocks.clone())).await,
            _ => Ok(()),
        };
        if let Err(e) = r {
            eprintln!("[slack] reply: {e:#}");
        }
    }

    fn run_job(self: &Arc<Self>, cmd: Cmd, confirmed: bool, via: &'static str, to: ReplyTo) {
        let me = self.clone();
        self.spawn(Box::pin(async move {
            let out = slackcmd::exec(&cmd, &me.client.home, confirmed, via).await;
            me.deliver(out, to).await;
        }));
    }

    /// A plain-text message from the user (socket event or poll). Dedupe by message ts.
    pub fn on_text(self: &Arc<Self>, ts: &str, text: &str) {
        if !self.first(&format!("ts:{ts}")) {
            return;
        }
        self.client.saw_message(ts);
        let cmd = slackcmd::parse(text);
        self.run_job(cmd, false, "message", ReplyTo::Ephemeral);
    }

    /// `/hk …`: the answer goes in the ack when it is fast.
    pub async fn on_slash(self: &Arc<Self>, p: &Value) -> Option<Value> {
        let text = p.get("text").and_then(|t| t.as_str()).unwrap_or("");
        let url = p.get("response_url").and_then(|u| u.as_str()).unwrap_or("").to_string();
        let cmd = slackcmd::parse(text);
        if slackcmd::is_slow(&cmd) {
            self.run_job(cmd, false, "slash", ReplyTo::Url(url, false));
            return Some(Reply::text("Working on it…").ephemeral_json(false));
        }
        let out = slackcmd::exec(&cmd, &self.client.home, false, "slash").await;
        let reply = out.reply.clone();
        if out.receipt.is_some() {
            let me = self.clone();
            self.spawn(Box::pin(async move { me.deliver(Out { reply: None, receipt: out.receipt }, ReplyTo::Ephemeral).await }));
        }
        reply.map(|r| r.ephemeral_json(false))
    }

    /// Button clicks. Gate buttons re-read the gate (a stale one says "already decided").
    pub async fn on_interactive(self: &Arc<Self>, p: &Value) -> Option<Value> {
        if p.get("type").and_then(|t| t.as_str()) != Some("block_actions") {
            return None;
        }
        let url = p.get("response_url").and_then(|u| u.as_str()).unwrap_or("").to_string();
        let a = p.pointer("/actions/0")?;
        let action = a.get("action_id").and_then(|x| x.as_str()).unwrap_or("").split('#').next().unwrap_or("").to_string();
        let value = a.get("value").and_then(|x| x.as_str()).unwrap_or("").to_string();
        match action.as_str() {
            "gate_approve" | "gate_reject" => {
                let mut it = value.split_whitespace();
                let (Some(slug), Some(gate)) = (it.next(), it.next().and_then(slackcmd::norm_gate)) else { return None };
                if crate::paths::validate_slug(slug).is_err() {
                    return None;
                }
                let approve = action == "gate_approve";
                // A tapped Reject also cancels a pending 👍.
                if !approve {
                    self.grace.lock().unwrap().cancel(slug, &gate);
                }
                // A tap on the `/hk gates` list (an ephemeral reply) replaces that list with a
                // fresh one led by what happened, so a decided gate keeps no live buttons. A tap on
                // a gate message is answered separately (the message itself is edited in place).
                let from_list = p.pointer("/container/is_ephemeral").and_then(|b| b.as_bool()).unwrap_or(false);
                let (me, slug, to) = (self.clone(), slug.to_string(), ReplyTo::Url(url, from_list));
                self.spawn(Box::pin(async move {
                    let mut out = slackcmd::decide(&me.client.home, &slug, &gate, approve, "via button").await;
                    if from_list {
                        let note = match (&out.reply, &out.receipt) {
                            (Some(r), _) => r.text.clone(),
                            (None, Some(m)) => m.head.clone(),
                            (None, None) => format!("{} *{slug}* {gate} {}", if approve { ":white_check_mark:" } else { ":x:" }, if approve { "approved" } else { "rejected" }),
                        };
                        out.reply = Some(slackcmd::gates_with(&me.client.home, Some(&note)));
                    }
                    me.deliver(out, to).await;
                }));
                None
            }
            "run_cmd" => {
                let cmd = slackcmd::parse(&value);
                if matches!(cmd, Cmd::Unknown(_)) {
                    return None;
                }
                self.run_job(cmd, true, "button", ReplyTo::Url(url, true));
                None
            }
            _ => None,
        }
    }

    /// Events API: messages from the user, 👍/👎 on gate messages.
    pub fn on_event(self: &Arc<Self>, p: &Value) {
        let Some(ev) = p.get("event") else { return };
        let cfg = &self.client.cfg;
        let ty = ev.get("type").and_then(|t| t.as_str()).unwrap_or("");
        match ty {
            "message" => {
                if ev.get("channel").and_then(|c| c.as_str()) != Some(cfg.channel.as_str()) || !notify::is_user_message(ev, &cfg.user) {
                    return;
                }
                let ts = ev.get("ts").and_then(|t| t.as_str()).unwrap_or("");
                self.on_text(ts, &notify::message_text(ev));
            }
            "reaction_added" | "reaction_removed" => {
                if ev.get("user").and_then(|u| u.as_str()) != Some(cfg.user.as_str()) || ev.pointer("/item/channel").and_then(|c| c.as_str()) != Some(cfg.channel.as_str()) {
                    return;
                }
                let Some(kind) = notify::reaction_kind(ev.get("reaction").and_then(|r| r.as_str()).unwrap_or("")) else { return };
                let ts = ev.pointer("/item/ts").and_then(|t| t.as_str()).unwrap_or("");
                if ty == "reaction_added" {
                    if let Some(gm) = notify::gate_msg_at(&self.client.home, ts) {
                        self.on_reaction(gm, kind);
                    }
                } else if kind {
                    self.cancel_pending(ts);
                }
            }
            _ => {}
        }
    }

    fn cancel_pending(self: &Arc<Self>, ts: &str) {
        if self.grace.lock().unwrap().cancel_ts(ts).is_some() {
            if let Some(gm) = notify::gate_msg_at(&self.client.home, ts) {
                let me = self.clone();
                self.spawn(Box::pin(async move {
                    let _ = me.client.gate_restore(&gm).await;
                }));
            }
        }
    }

    /// 👍 on an irreversible gate waits 60 s; everything else applies now.
    pub fn on_reaction(self: &Arc<Self>, gm: GateMsg, approve: bool) {
        let Some(g) = notify::gate_now(&self.client.home, &gm.slug, &gm.gate) else { return };
        if g.status != GateStatus::Open {
            return;
        }
        // G09: an approval this path may not give (a kickoff with unconfirmed fields) is
        // refused at once, with the reason posted, instead of after the undo window.
        if approve && crate::ops::approval_precheck(&notify::ws_in(&self.client.home, &gm.slug), &g).is_err() {
            self.decide_job(gm, approve);
            return;
        }
        if approve && slackfmt::irreversible(&g.kind) {
            if self.grace.lock().unwrap().add(&gm.slug, &gm.gate, &gm.ts, Instant::now()) {
                let _ = crate::ops::event(&notify::ws_in(&self.client.home, &gm.slug), "decision_pending", serde_json::json!({"gate": gm.gate, "via": "via 👍"}));
                let me = self.clone();
                let until = chrono::Utc::now() + chrono::Duration::from_std(socket::GRACE).unwrap_or_default();
                self.spawn(Box::pin(async move {
                    let _ = me.client.gate_pending(&gm, until).await;
                }));
            }
            return;
        }
        if !approve {
            self.grace.lock().unwrap().cancel(&gm.slug, &gm.gate);
        }
        self.decide_job(gm, approve);
    }

    fn decide_job(self: &Arc<Self>, gm: GateMsg, approve: bool) {
        let me = self.clone();
        self.spawn(Box::pin(async move {
            let via = if approve { "via 👍" } else { "via 👎" };
            let out = slackcmd::decide(&me.client.home, &gm.slug, &gm.gate, approve, via).await;
            // Errors and "already decided" go to the channel as a receipt: there is no URL.
            let out = Out { receipt: out.receipt.or(out.reply.map(|r| slackfmt::Msg::new(Some(&gm.slug), slackfmt::Level::Post, r.text))), reply: None };
            me.deliver(out, ReplyTo::Ephemeral).await;
        }));
    }

    /// Apply a poll: texts as commands, reaction states against the undo windows.
    pub fn apply_poll(self: &Arc<Self>, p: Polled) {
        for t in p.texts {
            self.on_text(&t.ts, &t.text);
        }
        for (gm, d) in p.reactions {
            match d {
                Some(x) => self.on_reaction(gm, x),
                None => {
                    if self.grace.lock().unwrap().cancel(&gm.slug, &gm.gate) {
                        let me = self.clone();
                        self.spawn(Box::pin(async move {
                            let _ = me.client.gate_restore(&gm).await;
                        }));
                    }
                }
            }
        }
    }

    pub async fn poll_and_apply(self: &Arc<Self>) {
        let p = self.client.poll().await;
        self.apply_poll(p);
    }

    /// Undo windows that ran out: check the 👍 is still there, then approve.
    pub fn tick(self: &Arc<Self>) {
        let due = self.grace.lock().unwrap().due(Instant::now());
        for (slug, gate, ts) in due {
            let me = self.clone();
            self.spawn(Box::pin(async move {
                match me.client.reaction_on(&ts).await {
                    Ok(Some(true)) => me.decide_job(GateMsg { slug, gate, ts, closed: false }, true),
                    Ok(_) => {
                        let _ = me.client.gate_restore(&GateMsg { slug, gate, ts, closed: false }).await;
                    }
                    Err(e) => {
                        // Not verified: give it another window rather than submit blind.
                        eprintln!("[slack] reaction check {slug}/{gate}: {e:#}");
                        me.grace.lock().unwrap().add(&slug, &gate, &ts, Instant::now());
                    }
                }
            }));
        }
    }

    /// One envelope: authorize, dedupe, dispatch. Returns the ack payload.
    pub async fn envelope(self: &Arc<Self>, e: Envelope) -> Option<Value> {
        let cfg = &self.client.cfg;
        if !socket::authorized(&e, &cfg.user, cfg.team_id.as_deref().unwrap_or(""), cfg.app_id.as_deref().unwrap_or("")) {
            return None;
        }
        if let Some(k) = socket::dedupe_key(&e) {
            if !self.first(&k) {
                return None;
            }
        }
        match e.kind {
            Kind::Slash => self.on_slash(&e.payload).await,
            Kind::Interactive => self.on_interactive(&e.payload).await,
            Kind::Events => {
                self.on_event(&e.payload);
                None
            }
            _ => None,
        }
    }
}

struct SocketDriver(Arc<Rt>);

impl Driver for SocketDriver {
    fn open_url(&self) -> BoxFuture<'_, Result<String>> {
        Box::pin(self.0.client.open_socket_url())
    }
    fn on_envelope(&self, e: Envelope) -> BoxFuture<'_, Option<Value>> {
        Box::pin(self.0.envelope(e))
    }
    fn catch_up(&self) -> BoxFuture<'_, ()> {
        Box::pin(self.0.poll_and_apply())
    }
    fn fallback_poll(&self) -> BoxFuture<'_, ()> {
        Box::pin(self.0.poll_and_apply())
    }
}

static WAKE: tokio::sync::Notify = tokio::sync::Notify::const_new();

/// After a suspend or an outage: reconnect Socket Mode now, or poll now when polling.
pub fn resume_kick() {
    socket::kick();
    WAKE.notify_waiters();
}

/// Is this process the Slack input owner right now?
pub fn owner_here() -> bool {
    OwnerLock::holder(&crate::paths::hk_home()) == Some(std::process::id())
}

/// Own Slack input while this lock is held: Socket Mode if set up, else polling.
async fn own(lock: OwnerLock, mut stop: watch::Receiver<bool>) {
    let Some(client) = Client::load() else { return };
    let socket_mode = client.cfg.socket_ready();
    let rt = Rt::start(client);
    let ticker = {
        let rt = rt.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                rt.tick();
            }
        })
    };
    if socket_mode {
        eprintln!("[slack] Socket Mode");
        socket::run(Arc::new(SocketDriver(rt.clone())), socket::Cfg::default(), stop).await;
    } else {
        loop {
            rt.poll_and_apply().await;
            tokio::select! {
                _ = tokio::time::sleep(notify::poll_interval()) => {}
                _ = WAKE.notified() => {}
                _ = stop.changed() => break,
            }
            if *stop.borrow() {
                break;
            }
        }
    }
    ticker.abort();
    drop(lock);
}

/// Background task of every long-running `hk` process: whoever holds the lock reads Slack;
/// the others retry every 30 s (so input survives the owner exiting).
pub async fn owner_loop(stop: watch::Receiver<bool>) {
    loop {
        if *stop.borrow() {
            return;
        }
        if notify::configured() {
            match OwnerLock::acquire(&crate::paths::hk_home()) {
                Ok(Some(lock)) => {
                    own(lock, stop.clone()).await;
                    if *stop.borrow() {
                        return;
                    }
                }
                Ok(None) => {}
                Err(e) => eprintln!("[slack] lock: {e:#}"),
            }
        }
        let mut s = stop.clone();
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(30)) => {}
            _ = s.changed() => return,
        }
    }
}

/// `hk slack poll`: one poll, run what it found, wait out any undo window. Needs the lock.
pub async fn poll_once_cli() -> Result<usize> {
    let home = crate::paths::hk_home();
    let client = Client::load().ok_or_else(|| anyhow::anyhow!("Slack is not set up: run `hk slack setup`"))?;
    let Some(_lock) = OwnerLock::acquire(&home)? else {
        anyhow::bail!("another hk process (pid {}) owns Slack input; it is already polling", OwnerLock::holder(&home).unwrap_or(0));
    };
    let rt = Rt::start(client);
    let p = rt.client.poll().await;
    let n = p.texts.len() + p.reactions.iter().filter(|r| r.1.is_some()).count();
    rt.apply_poll(p);
    let t0 = Instant::now();
    let mut said = false;
    while !rt.idle() && t0.elapsed() < Duration::from_secs(15 * 60) {
        if !said && rt.grace.lock().unwrap().len() > 0 {
            println!("waiting out the 60 s undo window …");
            said = true;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        rt.tick();
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notify::SlackCfg;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    /// A fake curl answering by method from `<dir>/<method>.json` and logging the calls.
    fn fake_curl(dir: &Path) -> String {
        let p = dir.join("fakecurl");
        std::fs::write(
            &p,
            r#"#!/bin/sh
D="$(dirname "$0")"
cfg="$(cat)"
echo "$cfg" >> "$D/stdin.log"
m="$(printf '%s\n' "$cfg" | sed -n 's#^url = ".*/api/\([A-Za-z.]*\)"$#\1#p')"
[ -z "$m" ] && m=response_url
echo "$m" >> "$D/calls.log"
printf 'HTTP/2 200\r\ncontent-type: application/json\r\n\r\n'
if [ -f "$D/$m.json" ]; then cat "$D/$m.json"; else echo '{"ok":true,"ts":"1700000000.000900"}'; fi
"#,
        )
        .unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p.to_string_lossy().into_owned()
    }

    fn rt(dir: &Path) -> Arc<Rt> {
        let cfg = SlackCfg {
            token: "xoxb-t".into(),
            channel: "C1".into(),
            user: "U1".into(),
            poll_secs: 30,
            quiet: None,
            digest_time: "08:30".into(),
            app_token: Some("xapp-t".into()),
            team_id: Some("T1".into()),
            app_id: Some("A1".into()),
        };
        Rt::start(Client { home: dir.to_path_buf(), curl: fake_curl(dir), cfg })
    }

    fn mk_gate(home: &Path, kind: &str) -> GateMsg {
        let ws = notify::ws_in(home, "titanic");
        std::fs::create_dir_all(&ws.root).unwrap();
        std::fs::write(ws.comp_json(), "{}").unwrap();
        let id = crate::ops::open_gate(&ws, kind, "test", json!({})).unwrap();
        let gm = GateMsg { slug: "titanic".into(), gate: id, ts: "1700000000.000100".into(), closed: false };
        crate::store::append_jsonl(&home.join("slack_gates.jsonl"), &gm).unwrap();
        gm
    }

    async fn settle(r: &Arc<Rt>) {
        for _ in 0..100 {
            if r.busy.load(Ordering::SeqCst) == 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn calls(d: &Path) -> String {
        std::fs::read_to_string(d.join("calls.log")).unwrap_or_default()
    }

    fn env(kind: &str, payload: Value, id: &str) -> Envelope {
        socket::parse_envelope(&json!({"type": kind, "envelope_id": id, "payload": payload}).to_string()).unwrap()
    }

    #[tokio::test]
    async fn reactions_grace_and_cancel() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        let r = rt(d);
        // A 👍 on an irreversible gate waits; removing it cancels.
        let gm = mk_gate(d, "mission");
        let ev = |ty: &str, name: &str, user: &str| json!({"team_id": "T1", "api_app_id": "A1", "event_id": format!("{ty}{name}{user}{}", uuid::Uuid::new_v4()), "event": {"type": ty, "user": user, "reaction": name, "item": {"type": "message", "channel": "C1", "ts": gm.ts}}});
        r.envelope(env("events_api", ev("reaction_added", "+1::skin-tone-2", "U1"), "E1")).await;
        settle(&r).await;
        assert!(r.grace.lock().unwrap().is_pending("titanic", &gm.gate));
        assert!(calls(d).contains("chat.update"), "the message shows the undo window");
        r.envelope(env("events_api", ev("reaction_removed", "+1", "U1"), "E2")).await;
        settle(&r).await;
        assert!(!r.grace.lock().unwrap().is_pending("titanic", &gm.gate));
        assert_eq!(notify::gate_now(d, "titanic", &gm.gate).unwrap().status, GateStatus::Open);
        // Someone else's reaction does nothing.
        r.envelope(env("events_api", ev("reaction_added", "+1", "U2"), "E3")).await;
        assert_eq!(r.grace.lock().unwrap().len(), 0);
        // A reversible gate is approved at once by 👍.
        let gm2 = mk_gate(d, "ping");
        r.on_reaction(gm2.clone(), true);
        settle(&r).await;
        assert_eq!(notify::gate_now(d, "titanic", &gm2.gate).unwrap().status, GateStatus::Approved);
        // 👎 rejects at once even on irreversible gates, and cancels a pending 👍.
        let gm3 = mk_gate(d, "mission");
        r.on_reaction(gm3.clone(), true);
        r.on_reaction(gm3.clone(), false);
        settle(&r).await;
        assert_eq!(notify::gate_now(d, "titanic", &gm3.gate).unwrap().status, GateStatus::Rejected);
        assert_eq!(r.grace.lock().unwrap().len(), 0);
    }

    #[tokio::test]
    async fn grace_expiry_rechecks_the_reaction() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        let r = rt(d);
        let gm = mk_gate(d, "ping");
        r.grace.lock().unwrap().add("titanic", &gm.gate, &gm.ts, Instant::now() - socket::GRACE);
        // The reaction is gone by the time the window ends: nothing happens.
        std::fs::write(d.join("reactions.get.json"), r#"{"ok":true,"message":{"reactions":[]}}"#).unwrap();
        r.tick();
        settle(&r).await;
        assert_eq!(notify::gate_now(d, "titanic", &gm.gate).unwrap().status, GateStatus::Open);
        // Still there: approved.
        r.grace.lock().unwrap().add("titanic", &gm.gate, &gm.ts, Instant::now() - socket::GRACE);
        std::fs::write(d.join("reactions.get.json"), r#"{"ok":true,"message":{"reactions":[{"name":"+1","users":["U1"]}]}}"#).unwrap();
        r.tick();
        settle(&r).await;
        settle(&r).await;
        assert_eq!(notify::gate_now(d, "titanic", &gm.gate).unwrap().status, GateStatus::Approved);
    }

    #[tokio::test]
    async fn unauthorized_and_duplicate_envelopes_are_ignored() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        let r = rt(d);
        let slash = |user: &str, team: &str, app: &str| json!({"user_id": user, "team_id": team, "api_app_id": app, "text": "help", "response_url": "https://hooks.slack.com/x"});
        assert!(r.envelope(env("slash_commands", slash("U2", "T1", "A1"), "E1")).await.is_none());
        assert!(r.envelope(env("slash_commands", slash("U1", "T2", "A1"), "E2")).await.is_none());
        assert!(r.envelope(env("slash_commands", slash("U1", "T1", "A2"), "E3")).await.is_none());
        let ok = r.envelope(env("slash_commands", slash("U1", "T1", "A1"), "E4")).await.unwrap();
        assert_eq!(ok["response_type"], "ephemeral");
        assert!(ok["text"].as_str().unwrap().contains("/hk commands"));
        // A redelivery of the same envelope is dropped.
        assert!(r.envelope(env("slash_commands", slash("U1", "T1", "A1"), "E4")).await.is_none());
        // A plain message seen over the socket and again in a poll runs once.
        let msg = json!({"team_id": "T1", "api_app_id": "A1", "event_id": "Ev1", "event": {"type": "message", "channel": "C1", "user": "U1", "text": "hk help", "ts": "1700000001.000001"}});
        r.envelope(env("events_api", msg, "E5")).await;
        r.apply_poll(Polled { texts: vec![notify::UserText { ts: "1700000001.000001".into(), text: "hk help".into() }], reactions: vec![] });
        settle(&r).await;
        assert_eq!(calls(d).matches("chat.postEphemeral").count(), 1, "{}", calls(d));
        // Wrong channel or a bot: ignored.
        let bot = json!({"team_id": "T1", "api_app_id": "A1", "event_id": "Ev2", "event": {"type": "message", "channel": "C9", "user": "U1", "text": "hk help", "ts": "1700000002.000001"}});
        r.envelope(env("events_api", bot, "E6")).await;
        settle(&r).await;
        assert_eq!(calls(d).matches("chat.postEphemeral").count(), 1);
    }

    #[tokio::test]
    async fn buttons_and_confirmations() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        let r = rt(d);
        let gm = mk_gate(d, "ping");
        let click = |action: &str, value: &str| json!({"type": "block_actions", "user": {"id": "U1"}, "team": {"id": "T1"}, "api_app_id": "A1", "response_url": "https://hooks.slack.com/actions/x", "actions": [{"action_id": action, "value": value}]});
        assert!(r.envelope(env("interactive", click("gate_approve#1", &format!("titanic {}", gm.gate)), "E1")).await.is_none(), "empty ack");
        settle(&r).await;
        assert_eq!(notify::gate_now(d, "titanic", &gm.gate).unwrap().status, GateStatus::Approved);
        // A stale button answers "already decided" through the response_url.
        r.envelope(env("interactive", click("gate_reject", &format!("titanic {}", gm.gate)), "E2")).await;
        settle(&r).await;
        let stdin = std::fs::read_to_string(d.join("stdin.log")).unwrap();
        assert!(stdin.contains("already approved"), "{stdin}");
        // Garbage values do nothing.
        assert!(r.envelope(env("interactive", click("gate_approve", "../x g1"), "E3")).await.is_none());
        assert!(r.envelope(env("interactive", click("run_cmd", "rm -rf /"), "E4")).await.is_none());
        // `/hk resume all` asks first: the ack is the confirm prompt.
        let ack = r.envelope(env("slash_commands", json!({"user_id": "U1", "team_id": "T1", "api_app_id": "A1", "text": "resume all", "response_url": "https://hooks.slack.com/c"}), "E5")).await.unwrap();
        assert_eq!(ack["blocks"][1]["elements"][0]["confirm"]["style"], "danger");
        assert_eq!(ack["blocks"][1]["elements"][0]["value"], "resume all");
        // Confirmed click runs it and leaves a receipt.
        r.envelope(env("interactive", click("run_cmd", "pause all"), "E6")).await;
        settle(&r).await;
        assert!(crate::context::load_state(&notify::ws_in(d, "titanic")).unwrap().paused);
        assert!(std::fs::read_to_string(d.join("stdin.log")).unwrap().contains("paused by you"));
    }

    /// A tap on the `/hk gates` list replaces that list: the decided gate and its buttons go,
    /// a note says what happened, the other gates keep theirs.
    #[tokio::test]
    async fn list_buttons_refresh_the_list() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        let r = rt(d);
        let a = mk_gate(d, "ping");
        let b = mk_gate(d, "ping");
        let click = json!({"type": "block_actions", "user": {"id": "U1"}, "team": {"id": "T1"}, "api_app_id": "A1", "container": {"type": "message", "is_ephemeral": true}, "response_url": "https://hooks.slack.com/actions/list", "actions": [{"action_id": "gate_approve", "value": format!("titanic {}", a.gate)}]});
        r.envelope(env("interactive", click, "L1")).await;
        settle(&r).await;
        assert_eq!(notify::gate_now(d, "titanic", &a.gate).unwrap().status, GateStatus::Approved);
        let stdin = std::fs::read_to_string(d.join("stdin.log")).unwrap();
        let text = stdin.lines().filter(|l| l.contains("replace_original")).last().unwrap().to_string();
        assert!(text.contains("replace_original") && text.contains(":true,\\\"response_type"), "the list is replaced, not answered below: {text}");
        assert!(text.contains(&format!("{} approved", a.gate)), "{text}");
        assert!(!text.contains(&format!("Approve {}", a.gate)), "no live button for the decided gate: {text}");
        assert!(text.contains(&format!("Approve {}", b.gate)), "the other gate keeps its buttons: {text}");
    }
}
