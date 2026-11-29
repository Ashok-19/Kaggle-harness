//! Slack Socket Mode client (docs/slack.md, "Transport").
//!
//! * `apps.connections.open` (app-level token, via the curl client) gives a `wss://` URL. The
//!   URL carries a ticket and is never logged: errors are redacted.
//! * Every envelope is acked within 3 s. A fast answer goes in the ack; slow work answers later.
//! * `disconnect` (`warning`, `refresh_requested`): open the new connection first, then close
//!   the old one. Errors reconnect with jittered backoff.
//! * One catch-up poll after every (re)connect; 30 s polling while down for more than 2 min.
//!
//! Also here: envelope parsing and authorization, the 60 s grace for irreversible gates, and
//! the single-owner lock for Slack input.

use anyhow::{anyhow, Result};
use futures_util::future::BoxFuture;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::Message;

// ---------- envelopes ----------

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Hello,
    Disconnect(String),
    Slash,
    Interactive,
    Events,
    Other(String),
}

#[derive(Clone, Debug)]
pub struct Envelope {
    pub kind: Kind,
    pub id: Option<String>,
    pub payload: Value,
    /// Slack's redelivery counter (duplicates are dropped by `dedupe_key`).
    #[allow(dead_code)]
    pub retry: u64,
}

pub fn parse_envelope(text: &str) -> Option<Envelope> {
    let v: Value = serde_json::from_str(text).ok()?;
    let ty = v.get("type")?.as_str()?.to_string();
    let kind = match ty.as_str() {
        "hello" => Kind::Hello,
        "disconnect" => Kind::Disconnect(v.get("reason").and_then(|r| r.as_str()).unwrap_or("").to_string()),
        "slash_commands" => Kind::Slash,
        "interactive" => Kind::Interactive,
        "events_api" => Kind::Events,
        _ => Kind::Other(ty),
    };
    Some(Envelope {
        kind,
        id: v.get("envelope_id").and_then(|e| e.as_str()).map(String::from),
        payload: v.get("payload").cloned().unwrap_or(Value::Null),
        retry: v.get("retry_attempt").and_then(|r| r.as_u64()).unwrap_or(0),
    })
}

/// The ack Slack expects: the envelope id, plus an optional payload (a fast answer).
pub fn ack(id: &str, payload: Option<&Value>) -> String {
    match payload {
        Some(p) => json!({"envelope_id": id, "payload": p}).to_string(),
        None => json!({"envelope_id": id}).to_string(),
    }
}

/// Who an envelope comes from: (user, team, app).
pub fn origin(e: &Envelope) -> (Option<String>, Option<String>, Option<String>) {
    let p = &e.payload;
    let s = |v: Option<&Value>| v.and_then(|x| x.as_str()).map(String::from);
    match e.kind {
        Kind::Slash => (s(p.get("user_id")), s(p.get("team_id")), s(p.get("api_app_id"))),
        Kind::Interactive => (
            s(p.pointer("/user/id")),
            s(p.pointer("/team/id")).or_else(|| s(p.pointer("/user/team_id"))),
            s(p.get("api_app_id")),
        ),
        Kind::Events => (s(p.pointer("/event/user")), s(p.get("team_id")), s(p.get("api_app_id"))),
        _ => (None, None, None),
    }
}

/// A command or click counts only if user, team and app all match the config.
pub fn authorized(e: &Envelope, user: &str, team: &str, app: &str) -> bool {
    let (u, t, a) = origin(e);
    !user.is_empty() && !team.is_empty() && !app.is_empty() && u.as_deref() == Some(user) && t.as_deref() == Some(team) && a.as_deref() == Some(app)
}

/// The key duplicate deliveries share: the Events API `event_id`, else the envelope id.
pub fn dedupe_key(e: &Envelope) -> Option<String> {
    e.payload.get("event_id").and_then(|x| x.as_str()).map(|x| format!("ev:{x}")).or_else(|| e.id.as_ref().map(|i| format!("env:{i}")))
}

/// Remove anything URL-like from an error message (the wss URL carries a ticket).
pub fn redact(msg: &str, url: &str) -> String {
    let mut m = if url.is_empty() { msg.to_string() } else { msg.replace(url, "<socket url>") };
    for scheme in ["wss://", "ws://"] {
        while let Some(i) = m.find(scheme) {
            let end = m[i..].find(|c: char| c.is_whitespace() || c == '"' || c == '\'' || c == ')').map(|e| i + e).unwrap_or(m.len());
            m.replace_range(i..end, "<socket url>");
        }
    }
    m
}

// ---------- the 60 s undo for irreversible gates ----------

pub const GRACE: Duration = Duration::from_secs(60);

/// Pending 👍 on irreversible gates, keyed by (slug, gate). Pure.
#[derive(Default, Debug)]
pub struct Grace {
    pending: BTreeMap<(String, String), (Instant, String)>,
}

impl Grace {
    /// Start the window (no-op if already pending). Returns true when it started now.
    pub fn add(&mut self, slug: &str, gate: &str, ts: &str, now: Instant) -> bool {
        let k = (slug.to_string(), gate.to_string());
        if self.pending.contains_key(&k) {
            return false;
        }
        self.pending.insert(k, (now + GRACE, ts.to_string()));
        true
    }
    /// The reaction was removed in time. Returns true if something was pending.
    pub fn cancel(&mut self, slug: &str, gate: &str) -> bool {
        self.pending.remove(&(slug.to_string(), gate.to_string())).is_some()
    }
    pub fn cancel_ts(&mut self, ts: &str) -> Option<(String, String)> {
        let k = self.pending.iter().find(|(_, v)| v.1 == ts).map(|(k, _)| k.clone())?;
        self.pending.remove(&k);
        Some(k)
    }
    #[allow(dead_code)]
    pub fn is_pending(&self, slug: &str, gate: &str) -> bool {
        self.pending.contains_key(&(slug.to_string(), gate.to_string()))
    }
    /// Windows that ran out: (slug, gate, message ts). They are removed.
    pub fn due(&mut self, now: Instant) -> Vec<(String, String, String)> {
        let keys: Vec<(String, String)> = self.pending.iter().filter(|(_, v)| v.0 <= now).map(|(k, _)| k.clone()).collect();
        keys.into_iter()
            .filter_map(|k| {
                let v = self.pending.remove(&k)?;
                Some((k.0, k.1, v.1))
            })
            .collect()
    }
    pub fn len(&self) -> usize {
        self.pending.len()
    }
}

// ---------- single owner of Slack input ----------

/// `hk_home/locks/slack.lock`, created O_EXCL with our pid; reclaimed when its pid is dead.
/// Only the owner reads Slack (socket or polling); everyone else only posts.
#[derive(Debug)]
pub struct OwnerLock {
    path: PathBuf,
    pid: u32,
}

fn pid_alive(pid: u32) -> bool {
    pid != 0 && Path::new(&format!("/proc/{pid}")).exists()
}

impl OwnerLock {
    pub fn path_in(home: &Path) -> PathBuf {
        home.join("locks").join("slack.lock")
    }

    /// Ok(None) when another live process owns it.
    pub fn acquire(home: &Path) -> Result<Option<OwnerLock>> {
        Self::acquire_as(home, std::process::id())
    }

    pub fn acquire_as(home: &Path, pid: u32) -> Result<Option<OwnerLock>> {
        use std::io::Write;
        let p = Self::path_in(home);
        crate::paths::ensure_dir(p.parent().unwrap())?;
        for _ in 0..2 {
            match std::fs::OpenOptions::new().write(true).create_new(true).open(&p) {
                Ok(mut f) => {
                    f.write_all(format!("{pid}\n").as_bytes())?;
                    return Ok(Some(OwnerLock { path: p, pid }));
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let other: u32 = std::fs::read_to_string(&p).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0);
                    if other == pid {
                        return Ok(Some(OwnerLock { path: p, pid }));
                    }
                    if pid_alive(other) {
                        return Ok(None);
                    }
                    // Dead owner (or garbage): reclaim.
                    let _ = std::fs::remove_file(&p);
                }
                Err(e) => return Err(e.into()),
            }
        }
        Ok(None)
    }

    /// The pid holding the lock, if alive.
    pub fn holder(home: &Path) -> Option<u32> {
        let pid: u32 = std::fs::read_to_string(Self::path_in(home)).ok()?.trim().parse().ok()?;
        pid_alive(pid).then_some(pid)
    }
}

impl Drop for OwnerLock {
    fn drop(&mut self) {
        if std::fs::read_to_string(&self.path).ok().and_then(|s| s.trim().parse::<u32>().ok()) == Some(self.pid) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

// ---------- the connection loop ----------

/// What the loop needs from its owner.
pub trait Driver: Send + Sync + 'static {
    /// A fresh `wss://` URL (`apps.connections.open`).
    fn open_url(&self) -> BoxFuture<'_, Result<String>>;
    /// Handle one envelope quickly; the returned value goes into the ack.
    fn on_envelope(&self, e: Envelope) -> BoxFuture<'_, Option<Value>>;
    /// Runs after every (re)connect.
    fn catch_up(&self) -> BoxFuture<'_, ()>;
    /// Runs every `poll_every` while the socket has been down for `fallback_after`.
    fn fallback_poll(&self) -> BoxFuture<'_, ()>;
}

#[derive(Clone, Debug)]
pub struct Cfg {
    pub backoff_min: Duration,
    pub backoff_max: Duration,
    pub fallback_after: Duration,
    pub poll_every: Duration,
    /// Envelope handling budget (Slack wants the ack within 3 s).
    pub ack_budget: Duration,
}

impl Default for Cfg {
    fn default() -> Self {
        Cfg { backoff_min: Duration::from_secs(1), backoff_max: Duration::from_secs(60), fallback_after: Duration::from_secs(120), poll_every: Duration::from_secs(30), ack_budget: Duration::from_millis(2500) }
    }
}

/// Up to +-30% jitter.
pub fn jitter(d: Duration) -> Duration {
    let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0) ^ std::process::id().wrapping_mul(2654435761);
    let f = 0.7 + (n % 600) as f64 / 1000.0;
    Duration::from_secs_f64(d.as_secs_f64() * f)
}

struct Conn {
    rx: mpsc::UnboundedReceiver<String>,
    tx: mpsc::UnboundedSender<Message>,
    task: tokio::task::JoinHandle<()>,
}

impl Conn {
    fn close(self) {
        let _ = self.tx.send(Message::Close(None));
        let task = self.task;
        tokio::spawn(async move {
            if tokio::time::timeout(Duration::from_secs(5), task).await.is_err() {
                // The task is dropped with its socket.
            }
        });
    }
}

static TLS: std::sync::Once = std::sync::Once::new();

/// Our own ping interval on the Socket Mode connection (G36).
pub const PING_EVERY: Duration = Duration::from_secs(30);

/// No frame for twice the ping interval: the socket is dead. Pure.
pub fn read_timed_out(silent: Duration, ping_every: Duration) -> bool {
    silent > ping_every * 2
}

async fn connect(url: &str) -> Result<Conn> {
    TLS.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
    let (ws, _) = tokio::time::timeout(Duration::from_secs(20), tokio_tungstenite::connect_async(url))
        .await
        .map_err(|_| anyhow!("socket connect timed out"))?
        .map_err(|e| anyhow!("socket connect failed: {}", redact(&e.to_string(), url)))?;
    let (mut write, mut read) = ws.split();
    let (in_tx, in_rx) = mpsc::unbounded_channel::<String>();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Message>();
    let task = tokio::spawn(async move {
        // G36: a half-open socket is noticed. We ping every PING_EVERY; no frame at all (text,
        // ping or pong) for 2 × PING_EVERY closes the connection and the caller reconnects.
        let mut ping = tokio::time::interval(PING_EVERY);
        ping.tick().await;
        let mut last_rx = tokio::time::Instant::now();
        loop {
            tokio::select! {
                _ = ping.tick() => {
                    if read_timed_out(last_rx.elapsed(), PING_EVERY) {
                        eprintln!("[slack] socket silent for {:?}: reconnecting", last_rx.elapsed());
                        break;
                    }
                    if write.send(Message::Ping(Vec::new().into())).await.is_err() {
                        break;
                    }
                }
                m = read.next() => match m {
                    Some(Ok(Message::Text(t))) => {
                        last_rx = tokio::time::Instant::now();
                        if in_tx.send(t.to_string()).is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Ping(p))) => {
                        last_rx = tokio::time::Instant::now();
                        let _ = write.send(Message::Pong(p)).await;
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    Some(Ok(_)) => last_rx = tokio::time::Instant::now(),
                },
                o = out_rx.recv() => match o {
                    Some(Message::Close(f)) => {
                        let _ = write.send(Message::Close(f)).await;
                        break;
                    }
                    Some(m) => {
                        if write.send(m).await.is_err() {
                            break;
                        }
                    }
                    None => break,
                },
            }
        }
        let _ = write.close().await;
    });
    Ok(Conn { rx: in_rx, tx: out_tx, task })
}

async fn open(driver: &Arc<dyn Driver>) -> Result<Conn> {
    let url = driver.open_url().await?;
    connect(&url).await.map_err(|e| anyhow!("{}", redact(&format!("{e:#}"), &url)))
}

async fn handle(driver: &Arc<dyn Driver>, cfg: &Cfg, conn: &Conn, text: &str) -> Option<String> {
    let e = parse_envelope(text)?;
    match &e.kind {
        Kind::Hello => None,
        Kind::Disconnect(r) => Some(r.clone()),
        _ => {
            let id = e.id.clone();
            let payload = tokio::time::timeout(cfg.ack_budget, driver.on_envelope(e)).await.ok().flatten();
            if let Some(id) = id {
                let _ = conn.tx.send(Message::Text(ack(&id, payload.as_ref()).into()));
            }
            None
        }
    }
}

static RECONNECT: tokio::sync::Notify = tokio::sync::Notify::const_new();

/// Drop the current connection and reconnect now (after a suspend or a network change).
pub fn kick() {
    RECONNECT.notify_waiters();
}

/// Run until `stop` turns true. Never returns an error: everything reconnects.
pub async fn run(driver: Arc<dyn Driver>, cfg: Cfg, mut stop: watch::Receiver<bool>) {
    let mut backoff = cfg.backoff_min;
    let mut down_since = Instant::now();
    let mut last_poll: Option<Instant> = None;
    loop {
        if *stop.borrow() {
            return;
        }
        let mut conn = match open(&driver).await {
            Ok(c) => c,
            Err(e) => {
                eprintln!("[slack] socket: {e:#}; retrying");
                if down_since.elapsed() >= cfg.fallback_after && last_poll.map_or(true, |t| t.elapsed() >= cfg.poll_every) {
                    driver.fallback_poll().await;
                    last_poll = Some(Instant::now());
                }
                let wait = jitter(backoff).min(cfg.poll_every);
                backoff = (backoff * 2).min(cfg.backoff_max);
                tokio::select! {
                    _ = tokio::time::sleep(wait) => {}
                    _ = RECONNECT.notified() => backoff = cfg.backoff_min,
                    _ = stop.changed() => return,
                }
                continue;
            }
        };
        backoff = cfg.backoff_min;
        driver.catch_up().await;
        loop {
            let m = tokio::select! {
                m = conn.rx.recv() => m,
                _ = RECONNECT.notified() => {
                    eprintln!("[slack] reconnecting now (resume or network change)");
                    None
                }
                _ = stop.changed() => {
                    conn.close();
                    return;
                }
            };
            let Some(text) = m else { break };
            if let Some(reason) = handle(&driver, &cfg, &conn, &text).await {
                // Open the new connection first, then close the old one.
                match open(&driver).await {
                    Ok(new) => {
                        while let Ok(t) = conn.rx.try_recv() {
                            let _ = handle(&driver, &cfg, &conn, &t).await;
                        }
                        let old = std::mem::replace(&mut conn, new);
                        old.close();
                        driver.catch_up().await;
                    }
                    Err(e) => {
                        eprintln!("[slack] socket refresh ({reason}): {e:#}");
                        break;
                    }
                }
            }
        }
        conn.close();
        down_since = Instant::now();
        tokio::select! {
            _ = tokio::time::sleep(jitter(backoff)) => {}
            _ = RECONNECT.notified() => backoff = cfg.backoff_min,
            _ = stop.changed() => return,
        }
        backoff = (backoff * 2).min(cfg.backoff_max);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    fn env(kind: &str, payload: Value) -> Envelope {
        parse_envelope(&json!({"type": kind, "envelope_id": "E1", "payload": payload, "retry_attempt": 0}).to_string()).unwrap()
    }

    #[test]
    fn envelopes_and_acks() {
        let h = parse_envelope(r#"{"type":"hello","num_connections":1,"connection_info":{"app_id":"A1"}}"#).unwrap();
        assert_eq!(h.kind, Kind::Hello);
        let d = parse_envelope(r#"{"type":"disconnect","reason":"refresh_requested"}"#).unwrap();
        assert_eq!(d.kind, Kind::Disconnect("refresh_requested".into()));
        let s = env("slash_commands", json!({"command": "/hk", "text": "status"}));
        assert_eq!((s.kind.clone(), s.id.as_deref()), (Kind::Slash, Some("E1")));
        assert!(parse_envelope("not json").is_none());
        assert!(parse_envelope(r#"{"no":"type"}"#).is_none());
        assert_eq!(parse_envelope(r#"{"type":"weird"}"#).unwrap().kind, Kind::Other("weird".into()));
        assert_eq!(ack("E1", None), r#"{"envelope_id":"E1"}"#);
        let a: Value = serde_json::from_str(&ack("E1", Some(&json!({"text": "hi"})))).unwrap();
        assert_eq!(a["payload"]["text"], "hi");
        let ev = env("events_api", json!({"event_id": "Ev9", "team_id": "T1", "api_app_id": "A1", "event": {"type": "message", "user": "U1"}}));
        assert_eq!(dedupe_key(&ev).as_deref(), Some("ev:Ev9"));
        assert_eq!(dedupe_key(&s).as_deref(), Some("env:E1"));
    }

    #[test]
    fn authorization_needs_user_team_and_app() {
        let ok = |k: &str, p: Value| authorized(&env(k, p), "U1", "T1", "A1");
        assert!(ok("slash_commands", json!({"user_id": "U1", "team_id": "T1", "api_app_id": "A1"})));
        assert!(!ok("slash_commands", json!({"user_id": "U2", "team_id": "T1", "api_app_id": "A1"})), "wrong user");
        assert!(!ok("slash_commands", json!({"user_id": "U1", "team_id": "T9", "api_app_id": "A1"})), "wrong team");
        assert!(!ok("slash_commands", json!({"user_id": "U1", "team_id": "T1", "api_app_id": "A9"})), "wrong app");
        assert!(!ok("slash_commands", json!({"user_id": "U1", "team_id": "T1"})), "missing app");
        assert!(ok("interactive", json!({"user": {"id": "U1", "team_id": "T1"}, "api_app_id": "A1"})));
        assert!(ok("interactive", json!({"user": {"id": "U1"}, "team": {"id": "T1"}, "api_app_id": "A1"})));
        assert!(!ok("interactive", json!({"user": {"id": "U2"}, "team": {"id": "T1"}, "api_app_id": "A1"})));
        assert!(ok("events_api", json!({"team_id": "T1", "api_app_id": "A1", "event": {"user": "U1"}})));
        assert!(!ok("events_api", json!({"team_id": "T1", "api_app_id": "A1", "event": {"user": "U3"}})));
        assert!(!ok("hello", json!({})));
        // An empty config never authorizes anyone.
        assert!(!authorized(&env("slash_commands", json!({"user_id": "", "team_id": "", "api_app_id": ""})), "", "", ""));
    }

    #[test]
    fn redaction() {
        let u = "wss://wss-primary.slack.com/link/?ticket=abc123&app_id=A1";
        let r = redact(&format!("IO error connecting to {u}: refused"), u);
        assert!(!r.contains("ticket") && !r.contains("abc123"), "{r}");
        let r2 = redact("error at wss://x.example/?ticket=zzz now", "");
        assert!(!r2.contains("zzz"), "{r2}");
    }

    #[test]
    fn grace_window_and_cancel() {
        let t0 = Instant::now();
        let mut g = Grace::default();
        assert!(g.add("titanic", "g001", "1.1", t0));
        assert!(!g.add("titanic", "g001", "1.1", t0 + Duration::from_secs(5)), "a second 👍 does not restart it");
        assert!(g.due(t0 + Duration::from_secs(59)).is_empty());
        assert_eq!(g.due(t0 + Duration::from_secs(60)), vec![("titanic".into(), "g001".into(), "1.1".into())]);
        assert!(g.due(t0 + Duration::from_secs(120)).is_empty(), "fires once");
        // Removing the reaction within the window cancels it.
        g.add("titanic", "g002", "2.2", t0);
        assert_eq!(g.cancel_ts("2.2"), Some(("titanic".into(), "g002".into())));
        assert!(g.due(t0 + Duration::from_secs(61)).is_empty());
        g.add("t", "g3", "3.3", t0);
        assert!(g.is_pending("t", "g3") && g.cancel("t", "g3") && !g.cancel("t", "g3"));
        assert_eq!(g.len(), 0);
    }

    #[test]
    fn owner_lock_is_exclusive_and_reclaims_dead_pids() {
        let tmp = tempfile::tempdir().unwrap();
        let h = tmp.path();
        let a = OwnerLock::acquire(h).unwrap().expect("first owner");
        // Another live process (pid 1 is always alive) cannot take it.
        drop(a);
        std::fs::write(OwnerLock::path_in(h), "1\n").unwrap();
        assert!(OwnerLock::acquire(h).unwrap().is_none());
        assert_eq!(OwnerLock::holder(h), Some(1));
        // A dead pid is reclaimed.
        std::fs::write(OwnerLock::path_in(h), "999999999\n").unwrap();
        let b = OwnerLock::acquire(h).unwrap().expect("reclaimed");
        assert_eq!(std::fs::read_to_string(OwnerLock::path_in(h)).unwrap().trim(), std::process::id().to_string());
        drop(b);
        assert!(!OwnerLock::path_in(h).exists(), "released on drop");
        // Garbage is reclaimed too; dropping someone else's lock leaves it.
        std::fs::write(OwnerLock::path_in(h), "junk").unwrap();
        let c = OwnerLock::acquire(h).unwrap().unwrap();
        std::fs::write(OwnerLock::path_in(h), "1\n").unwrap();
        drop(c);
        assert!(OwnerLock::path_in(h).exists());
    }

    // ---------- a local websocket server ----------

    struct TestDriver {
        url: Mutex<Vec<String>>,
        opens: AtomicUsize,
        catch_ups: AtomicUsize,
        polls: AtomicUsize,
        seen: Mutex<Vec<String>>,
    }

    impl Driver for TestDriver {
        fn open_url(&self) -> BoxFuture<'_, Result<String>> {
            Box::pin(async move {
                self.opens.fetch_add(1, Ordering::SeqCst);
                let u = self.url.lock().unwrap().first().cloned();
                u.ok_or_else(|| anyhow!("no server"))
            })
        }
        fn on_envelope(&self, e: Envelope) -> BoxFuture<'_, Option<Value>> {
            Box::pin(async move {
                let t = e.payload.get("text").and_then(|t| t.as_str()).unwrap_or("").to_string();
                self.seen.lock().unwrap().push(t.clone());
                (e.kind == Kind::Slash).then(|| json!({"response_type": "ephemeral", "text": format!("echo {t}")}))
            })
        }
        fn catch_up(&self) -> BoxFuture<'_, ()> {
            Box::pin(async move {
                self.catch_ups.fetch_add(1, Ordering::SeqCst);
            })
        }
        fn fallback_poll(&self) -> BoxFuture<'_, ()> {
            Box::pin(async move {
                self.polls.fetch_add(1, Ordering::SeqCst);
            })
        }
    }

    type Ws = tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>;

    async fn next_text(ws: &mut Ws) -> Value {
        loop {
            match tokio::time::timeout(Duration::from_secs(3), ws.next()).await.expect("ack within 3 s") {
                Some(Ok(Message::Text(t))) => return serde_json::from_str(&t).unwrap(),
                Some(Ok(_)) => continue,
                other => panic!("socket ended: {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn hello_ack_refresh_and_reconnect() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (conn_tx, mut conn_rx) = mpsc::unbounded_channel::<Ws>();
        tokio::spawn(async move {
            loop {
                let (s, _) = listener.accept().await.unwrap();
                let ws = tokio_tungstenite::accept_async(s).await.unwrap();
                conn_tx.send(ws).unwrap();
            }
        });
        let d = Arc::new(TestDriver { url: Mutex::new(vec![format!("ws://{addr}/link/?ticket=secret")]), opens: AtomicUsize::new(0), catch_ups: AtomicUsize::new(0), polls: AtomicUsize::new(0), seen: Mutex::new(vec![]) });
        let (stop_tx, stop_rx) = watch::channel(false);
        let cfg = Cfg { backoff_min: Duration::from_millis(20), backoff_max: Duration::from_millis(100), fallback_after: Duration::from_millis(50), poll_every: Duration::from_millis(30), ack_budget: Duration::from_millis(500) };
        let task = tokio::spawn(run(d.clone() as Arc<dyn Driver>, cfg, stop_rx));

        // 1. hello, then a slash command: acked with the fast answer inside.
        let mut a = tokio::time::timeout(Duration::from_secs(3), conn_rx.recv()).await.unwrap().unwrap();
        a.send(Message::Text(r#"{"type":"hello","num_connections":1}"#.into())).await.unwrap();
        a.send(Message::Text(json!({"type": "slash_commands", "envelope_id": "E1", "payload": {"text": "status"}, "accepts_response_payload": true}).to_string().into())).await.unwrap();
        let ack1 = next_text(&mut a).await;
        assert_eq!(ack1["envelope_id"], "E1");
        assert_eq!(ack1["payload"]["text"], "echo status");
        // An events envelope is acked without a payload.
        a.send(Message::Text(json!({"type": "events_api", "envelope_id": "E2", "payload": {"event_id": "Ev1"}}).to_string().into())).await.unwrap();
        let ack2 = next_text(&mut a).await;
        assert_eq!(ack2, json!({"envelope_id": "E2"}));
        assert_eq!(d.catch_ups.load(Ordering::SeqCst), 1, "catch-up after the first connect");

        // 2. refresh_requested: the new connection opens while the old one is still up.
        a.send(Message::Text(r#"{"type":"disconnect","reason":"refresh_requested"}"#.into())).await.unwrap();
        let mut b = tokio::time::timeout(Duration::from_secs(3), conn_rx.recv()).await.unwrap().unwrap();
        // The old one is closed after the new one exists.
        let closed = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                match a.next().await {
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    _ => {}
                }
            }
        })
        .await;
        assert!(closed.is_ok(), "old connection closed");
        b.send(Message::Text(json!({"type": "slash_commands", "envelope_id": "E3", "payload": {"text": "gates"}}).to_string().into())).await.unwrap();
        assert_eq!(next_text(&mut b).await["envelope_id"], "E3");
        assert_eq!(d.catch_ups.load(Ordering::SeqCst), 2);

        // 3. The server drops the socket: the client reconnects with backoff and catches up.
        drop(b);
        let mut c = tokio::time::timeout(Duration::from_secs(3), conn_rx.recv()).await.unwrap().unwrap();
        c.send(Message::Text(json!({"type": "interactive", "envelope_id": "E4", "payload": {}}).to_string().into())).await.unwrap();
        assert_eq!(next_text(&mut c).await["envelope_id"], "E4");
        assert!(d.catch_ups.load(Ordering::SeqCst) >= 3);

        // 4. Down for longer than fallback_after: polling takes over until it is back.
        d.url.lock().unwrap().clear();
        drop(c);
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(d.polls.load(Ordering::SeqCst) >= 1, "fallback polling while down");
        d.url.lock().unwrap().push(format!("ws://{addr}/"));
        let _d2 = tokio::time::timeout(Duration::from_secs(3), conn_rx.recv()).await.unwrap().unwrap();
        assert_eq!(d.seen.lock().unwrap().as_slice(), ["status", "", "gates", ""]);
        stop_tx.send(true).unwrap();
        tokio::time::timeout(Duration::from_secs(3), task).await.unwrap().unwrap();
    }
}
