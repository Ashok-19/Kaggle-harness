//! The backend thread: owns the socket, the reducer and every shell-out.
//!
//! One `std::thread` runs a current-thread tokio runtime. It:
//! - connects to the control socket, says `hello` (protocol and version handshake), opens the
//!   event stream with `since_seq` (only when the service process is the same one; a restarted
//!   service starts its seq again), and resyncs (re-reads everything, resubscribes) on
//!   `resync_required` or a lost stream;
//! - feeds events to the [`Model`] and runs the reads it asks for, coalesced (at most one in
//!   flight per read, plus one queued);
//! - delivers the view model to the UI at most every `pace` (100 ms focused, 1 s unfocused,
//!   held while minimised); replies to the UI's own requests go out at once;
//! - streams the watched competition's transcript, with assistant text coalesced by
//!   [`hk_ui::StreamBatcher`] (~10 updates/s, the user's decision);
//! - probes systemd while the socket is down, runs service actions and setup checks, and
//!   writes persisted files with a debounce.

use crate::checks::{self, Check, CheckResult};
use crate::client::{self, Reply, Rpc, RpcError};
use crate::model::{Conn, Fetch, Model, Notice, ServiceState, Vm};
use crate::persist::Debouncer;
use crate::service::{self, Action};
use crate::tmap::{self, TOp};
use hk_proto::{self as p, codes, methods as m};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot};

/// Requests from the UI.
#[derive(Debug, Clone)]
pub enum Cmd {
    /// A socket call; the answer comes back as [`Update::Reply`] with the same `req`.
    Call { req: u64, method: String, params: Value },
    /// How often the view model may be delivered (None: hold, the window is minimised).
    Pace(Option<Duration>),
    /// What to report with `app.focus` (kept on the long-lived connection).
    Focus(bool),
    /// The window's real focus, for `app.presence` (on each change, and every 60 s while
    /// focused, from the backend's own timer: no UI frames).
    Presence(bool),
    Service(Action),
    Logs,
    Check(Check),
    /// File picker → kaggle.json → `secrets.set`.
    ImportKaggle,
    /// The competition on screen (its transcript and palette data are kept fresh).
    Watch(Option<String>),
    /// Which run of the watched competition the transcript shows (read-only for a past run).
    WatchRun(RunPick),
    Refresh(Fetch),
    Save { path: PathBuf, contents: String },
    Reconnect,
    Quit,
}

/// The transcript's run: follow the live one, or pin a past run through `transcript.read`'s
/// selectors (the newest run of an experiment or of a role).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum RunPick {
    /// The live run (newest start), else the newest experiment run; new runs replace it.
    #[default]
    Live,
    /// The newest worker run of this experiment (`exp` selector).
    Exp(String),
    /// The newest run of this role: strategist, auditor, researcher … (`role` selector).
    Role(String),
    /// One run by name (`adapter_author-20261206-090715`, `e0004/r1`).
    Run(String),
}

impl RunPick {
    /// `transcript.read` params for a pinned pick: the selector, newest items first (a
    /// backward read from the end of the file).
    pub fn read_params(&self, slug: &str) -> Option<Value> {
        let end = 9_007_199_254_740_991u64; // read_backward clamps to the file size
        match self {
            RunPick::Live => None,
            RunPick::Exp(e) => Some(json!({"slug": slug, "run": "", "exp": e, "before": end, "limit": 400})),
            RunPick::Role(r) => Some(json!({"slug": slug, "run": "", "role": r, "before": end, "limit": 400})),
            RunPick::Run(r) => Some(json!({"slug": slug, "run": r, "before": end, "limit": 400})),
        }
    }
}

/// Transcript changes for the competition on screen.
#[derive(Debug, Clone)]
pub struct TUpdate {
    pub slug: String,
    pub run: String,
    /// Replace everything (a new competition or run).
    pub reset: bool,
    pub ops: Vec<TOp>,
    /// The run's usage and what it is doing (sent when it changed).
    pub stats: Option<p::RunStats>,
}

/// Deliveries to the UI.
#[derive(Debug, Clone)]
pub enum Update {
    Vm(Arc<Vm>),
    Notices(Vec<Notice>),
    Reply { req: u64, method: String, params: Value, result: Reply },
    Transcript(TUpdate),
    ServiceDone { action: Action, result: Result<String, String> },
    Logs(String),
    Check(CheckResult),
    /// A result line for a toast (kaggle.json import, ...).
    Info(Result<String, String>),
    /// Another launch asked this window to come forward.
    FocusWindow,
    /// "Drain and stop" as a long op (G42).
    Drain(DrainUpdate),
}

/// The drain's progress: started, then either the stop follows (a `ServiceDone` for
/// `DrainStop`) or it failed and the unit is still running.
#[derive(Debug, Clone, PartialEq)]
pub enum DrainUpdate {
    Started,
    /// Drained: `aborted` workers were stopped at the grace limit; the unit is being stopped.
    Drained { aborted: u64 },
    Failed(String),
    /// Ended without a result of its own ("Stop now" stopped the unit meanwhile).
    Ended,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub socket: PathBuf,
    /// `--socket` was given (the mock): no systemd probing or control.
    pub custom_socket: bool,
}

pub fn spawn(cfg: Config, ui: mpsc::UnboundedSender<Update>) -> mpsc::UnboundedSender<Cmd> {
    let (tx, rx) = mpsc::unbounded_channel();
    std::thread::Builder::new()
        .name("hk-backend".into())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("tokio runtime");
            rt.block_on(Backend::new(cfg, ui).run(rx));
        })
        .expect("backend thread");
    tx
}

enum Int {
    Connected(Rpc, oneshot::Receiver<()>, p::Hello),
    ConnectFailed(Option<RpcError>),
    Subscribed(Result<(p::Subscribed, mpsc::Receiver<p::Event>), RpcError>),
    Fetched(Fetch, Reply),
    Probed(ServiceState, String, Vec<String>),
    Runs(String, Reply),
    /// (slug, run, the watch's pick generation, reply).
    TranscriptPage(String, String, u64, Reply),
    ServiceDone(Action, Result<String, String>),
    Drained(Result<Value, String>),
    /// `hk service build-id` of the installed binary.
    InstalledBuild(Option<String>),
    Presence(Reply),
    /// The Logs dialog's text: journalctl, else the service's own log file (`logs.tail`).
    Logs(String, Option<Reply>),
    /// The resubscribe backoff ran out: subscribe again.
    Resubscribe,
}

/// The events resubscribe backoff (G41): 1 s, doubling, at most 10 s.
pub fn next_backoff(cur: Option<Duration>) -> Duration {
    match cur {
        None => Duration::from_secs(1),
        Some(d) => (d * 2).min(Duration::from_secs(10)),
    }
}

struct Watch {
    slug: String,
    run: Option<String>,
    pick: RunPick,
    /// Bumped on each pick: a page read for an older pick is dropped.
    gen: u64,
    batch: hk_ui::StreamBatcher,
    queue: Vec<TOp>,
    reset_pending: bool,
    /// The run's stats, to send with the next flush.
    stats: Option<p::RunStats>,
    /// Live: when the shown run last wrote, and whether it has ended (its result line), to
    /// move to another live run only once this one is done or quiet (no flip-flop between two
    /// live runs).
    last_line: Option<Instant>,
    ended: bool,
}

/// Live follows another run only when the shown one has ended or been quiet this long.
pub const LIVE_QUIET: Duration = Duration::from_secs(120);

/// Whether Live moves from the shown run to `other`, which just wrote.
pub fn live_switch(shown: Option<&str>, other: &str, ended: bool, quiet: Option<Duration>) -> bool {
    match shown {
        None => true,
        Some(r) if r == other => false,
        Some(_) => ended || quiet.is_none_or(|q| q >= LIVE_QUIET),
    }
}

struct Backend {
    cfg: Config,
    ui: mpsc::UnboundedSender<Update>,
    int_tx: mpsc::UnboundedSender<Int>,
    int_rx: mpsc::UnboundedReceiver<Int>,
    model: Model,
    rpc: Option<Rpc>,
    rpc_closed: Option<oneshot::Receiver<()>>,
    events: Option<mpsc::Receiver<p::Event>>,
    connecting: bool,
    last_pid: Option<u32>,
    retry_at: Option<Instant>,
    fast_until: Option<Instant>,
    probe_at: Instant,
    pace: Option<Duration>,
    last_flush: Option<Instant>,
    dirty: bool,
    notices: Vec<Notice>,
    in_flight: BTreeSet<Fetch>,
    again: BTreeSet<Fetch>,
    focus: bool,
    watch: Option<Watch>,
    saves: Debouncer,
    /// The pending subscription resumes from this seq (None: from scratch).
    sub_since: Option<u64>,
    /// The resubscribe backoff after a failed subscribe (None: the last one worked).
    sub_backoff: Option<Duration>,
    /// A drain is in flight; `stop_asked`: "Stop now" was pressed meanwhile.
    draining: bool,
    stop_asked: bool,
    /// The window has focus (for `app.presence`); the next 60 s presence call.
    present: bool,
    presence_at: Option<Instant>,
}

const STREAM_EVERY: Duration = Duration::from_millis(100);

fn far() -> Instant {
    Instant::now() + Duration::from_secs(86400)
}

impl Backend {
    fn new(cfg: Config, ui: mpsc::UnboundedSender<Update>) -> Backend {
        let (int_tx, int_rx) = mpsc::unbounded_channel();
        let mut model = Model::new();
        model.vm.service.custom_socket = cfg.custom_socket;
        Backend {
            cfg,
            ui,
            int_tx,
            int_rx,
            model,
            rpc: None,
            rpc_closed: None,
            events: None,
            connecting: false,
            last_pid: None,
            retry_at: Some(Instant::now()),
            fast_until: None,
            probe_at: Instant::now(),
            pace: Some(Duration::from_millis(100)),
            last_flush: None,
            dirty: true,
            notices: vec![],
            in_flight: BTreeSet::new(),
            again: BTreeSet::new(),
            focus: false,
            watch: None,
            saves: Debouncer::default(),
            sub_since: None,
            sub_backoff: None,
            draining: false,
            stop_asked: false,
            present: false,
            presence_at: None,
        }
    }

    fn flush_at(&self) -> Option<Instant> {
        let pace = self.pace?;
        let base = self.last_flush.map(|t| t + pace).unwrap_or_else(Instant::now);
        let ready = self.watch.as_ref().map(|w| !w.queue.is_empty() || w.reset_pending).unwrap_or(false);
        if self.dirty || !self.notices.is_empty() || ready {
            return Some(base);
        }
        // Only buffered stream text: deliver it when the batcher says.
        self.watch.as_ref().and_then(|w| w.batch.deadline()).map(|d| d.max(base))
    }

    async fn run(mut self, mut cmds: mpsc::UnboundedReceiver<Cmd>) {
        loop {
            let flush_at = self.flush_at();
            let retry_at = if self.rpc.is_none() && !self.connecting { self.retry_at } else { None };
            let save_at = self.saves.deadline();
            let presence_at = if self.rpc.is_some() && self.present { self.presence_at } else { None };
            tokio::select! {
                c = cmds.recv() => match c {
                    None | Some(Cmd::Quit) => {
                        self.saves.write_due(Instant::now(), true);
                        return;
                    }
                    Some(c) => self.cmd(c),
                },
                Some(i) = self.int_rx.recv() => self.internal(i),
                e = async { match self.events.as_mut() { Some(r) => r.recv().await, None => std::future::pending().await } } => match e {
                    Some(e) => self.event(e),
                    None => self.stream_lost(),
                },
                _ = async { match self.rpc_closed.as_mut() { Some(r) => { let _ = r.await; } None => std::future::pending().await } } => self.conn_lost(),
                _ = tokio::time::sleep_until(flush_at.unwrap_or_else(far).into()), if flush_at.is_some() => self.flush(),
                _ = tokio::time::sleep_until(retry_at.unwrap_or_else(far).into()), if retry_at.is_some() => self.connect(),
                _ = tokio::time::sleep_until(presence_at.unwrap_or_else(far).into()), if presence_at.is_some() => self.presence(),
                _ = tokio::time::sleep_until(save_at.unwrap_or_else(far).into()), if save_at.is_some() => {
                    for e in self.saves.write_due(Instant::now(), false) {
                        let _ = self.ui.send(Update::Info(Err(format!("could not save {e}"))));
                    }
                }
            }
        }
    }

    // ---------- connection ----------

    fn connect(&mut self) {
        self.connecting = true;
        self.retry_at = None;
        let path = self.cfg.socket.clone();
        let tx = self.int_tx.clone();
        tokio::spawn(async move {
            let (rpc, closed) = match Rpc::connect(&path).await {
                Ok(x) => x,
                Err(_) => {
                    let _ = tx.send(Int::ConnectFailed(None));
                    return;
                }
            };
            let hello = rpc.call_timeout(m::HELLO, json!({"proto": p::PROTO, "version": env!("CARGO_PKG_VERSION"), "client": "app"}), Duration::from_secs(10)).await;
            match hello.and_then(|v| serde_json::from_value::<p::Hello>(v).map_err(|e| RpcError::local(e.to_string()))) {
                Ok(h) => {
                    let _ = tx.send(Int::Connected(rpc, closed, h));
                }
                Err(e) => {
                    let _ = tx.send(Int::ConnectFailed(Some(e)));
                }
            }
        });
    }

    fn retry_delay(&self) -> Duration {
        if self.fast_until.is_some_and(|t| Instant::now() < t) {
            Duration::from_millis(400)
        } else {
            Duration::from_secs(2)
        }
    }

    fn subscribe(&mut self, since: Option<u64>) {
        self.sub_since = since;
        let path = self.cfg.socket.clone();
        let tx = self.int_tx.clone();
        let sp = p::SubscribeParams { topics: vec![], slugs: vec![], since_seq: since };
        tokio::spawn(async move {
            let r = client::subscribe(&path, &sp).await;
            let _ = tx.send(Int::Subscribed(r));
        });
    }

    /// Where a resubscribe to the same service process resumes (its seq so far).
    fn resume_seq(&self) -> Option<u64> {
        (self.model.vm.seq > 0 && self.last_pid.is_some() && self.model.vm.service.pid == self.last_pid).then_some(self.model.vm.seq)
    }

    fn conn_lost(&mut self) {
        self.rpc = None;
        self.rpc_closed = None;
        self.events = None;
        self.in_flight.clear();
        self.again.clear();
        self.sub_backoff = None;
        self.model.disconnected();
        self.model.set_service(if self.cfg.custom_socket { ServiceState::Unreachable } else { ServiceState::Unknown }, "the service went away".into(), vec![]);
        self.probe_at = Instant::now();
        self.retry_at = Some(Instant::now() + Duration::from_millis(300));
        self.dirty = true;
    }

    fn stream_lost(&mut self) {
        self.events = None;
        if self.rpc.is_some() {
            // The stream ended (overflow without a resync line, or the service is going
            // away): resume from the last seq; the service replays the gap, or says
            // resync_required (a full re-read) when its buffer no longer has it.
            let since = self.resume_seq();
            self.subscribe(since);
            if since.is_none() {
                self.fetch_all();
            }
        }
    }

    fn fetch_all(&mut self) {
        for f in Fetch::all() {
            self.fetch(f);
        }
        // A read: the service answers it while held (from a short cache) and the mock from
        // its fixture.
        self.fetch(Fetch::Quota);
        for s in self.model.watched.clone() {
            self.fetch(Fetch::Exps(s.clone()));
            self.fetch(Fetch::Ideas(s));
        }
    }

    fn fetch(&mut self, f: Fetch) {
        let Some(rpc) = self.rpc.clone() else { return };
        if self.in_flight.contains(&f) {
            self.again.insert(f);
            return;
        }
        self.in_flight.insert(f.clone());
        let tx = self.int_tx.clone();
        tokio::spawn(async move {
            let (method, params) = f.method();
            let r = rpc.call(method, params).await;
            let _ = tx.send(Int::Fetched(f, r));
        });
    }

    fn probe(&mut self) {
        if self.cfg.custom_socket {
            self.model.set_service(ServiceState::Unreachable, format!("nothing answers on {}", self.cfg.socket.display()), vec![]);
            self.dirty = true;
            return;
        }
        self.probe_at = Instant::now() + if self.fast_until.is_some_and(|t| Instant::now() < t) { Duration::from_millis(800) } else { Duration::from_secs(10) };
        let tx = self.int_tx.clone();
        tokio::spawn(async move {
            let (s, d, t) = service::probe().await;
            let _ = tx.send(Int::Probed(s, d, t));
        });
    }

    // ---------- inputs ----------

    fn internal(&mut self, i: Int) {
        match i {
            Int::Connected(rpc, closed, hello) => {
                self.connecting = false;
                let same = self.last_pid == Some(hello.pid);
                self.last_pid = Some(hello.pid);
                self.model.connected(hello);
                if !same {
                    self.model.vm.seq = 0;
                }
                if self.focus {
                    let r = rpc.clone();
                    tokio::spawn(async move {
                        let _ = r.call(m::APP_FOCUS, json!({"focused": true})).await;
                    });
                }
                // The installed binary's build id, to tell a stale service (G13).
                if !self.cfg.custom_socket && !self.model.vm.service.mock && self.model.vm.service.build.is_some() {
                    let tx = self.int_tx.clone();
                    tokio::spawn(async move {
                        let (ok, out) = service::run(&crate::paths::hk_bin(), &service::hk_args_pub(&["service", "build-id"]), Duration::from_secs(10)).await;
                        let id = out.lines().map(str::trim).find(|l| !l.is_empty()).map(String::from);
                        let _ = tx.send(Int::InstalledBuild(if ok { id } else { None }));
                    });
                }
                self.rpc = Some(rpc);
                self.rpc_closed = Some(closed);
                self.presence();
                self.subscribe(if same && self.model.vm.seq > 0 { Some(self.model.vm.seq) } else { None });
                self.fetch_all();
                if let Some(w) = &self.watch {
                    let s = w.slug.clone();
                    self.load_runs(&s);
                }
                self.dirty = true;
            }
            Int::ConnectFailed(err) => {
                self.connecting = false;
                self.model.vm.conn = Conn::Down;
                match err {
                    Some(e) if e.code == codes::PROTO_MISMATCH => {
                        self.model.vm.service.state = ServiceState::VersionMismatch;
                        self.model.vm.service.detail = e.message;
                        self.retry_at = Some(Instant::now() + Duration::from_secs(10));
                    }
                    other => {
                        if let Some(e) = other {
                            self.model.vm.service.detail = e.message;
                        }
                        if Instant::now() >= self.probe_at || self.model.vm.service.state == ServiceState::Unknown {
                            self.probe();
                        }
                        self.retry_at = Some(Instant::now() + self.retry_delay());
                    }
                }
                self.dirty = true;
            }
            Int::Subscribed(Ok((info, rx))) => {
                self.sub_backoff = None;
                // A resume the service did not replay (nothing buffered for the gap, yet the
                // seq moved): re-read everything once.
                if let Some(since) = self.sub_since.take() {
                    if info.seq > since && info.replayed == 0 {
                        self.fetch_all();
                    }
                }
                if self.model.vm.seq == 0 {
                    self.model.vm.seq = info.seq;
                }
                self.events = Some(rx);
            }
            Int::Subscribed(Err(_)) => {
                if self.rpc.is_some() {
                    // Back off 1 s → 10 s; the retry resumes from the seq we have.
                    let d = next_backoff(self.sub_backoff);
                    self.sub_backoff = Some(d);
                    let tx = self.int_tx.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(d).await;
                        let _ = tx.send(Int::Resubscribe);
                    });
                }
            }
            Int::Resubscribe => {
                if self.rpc.is_some() && self.events.is_none() {
                    let since = self.resume_seq();
                    self.subscribe(since);
                }
            }
            Int::Fetched(f, r) => {
                self.in_flight.remove(&f);
                match r {
                    Ok(v) => {
                        if self.model.apply_fetch(&f, v) {
                            self.dirty = true;
                        } else if !self.model.vm.service.mock || f != Fetch::Quota {
                            self.model.fetch_failed(&f, "unexpected reply".into());
                            self.dirty = true;
                        }
                    }
                    // A mock refuses some reads (quota.get): not an error worth showing.
                    Err(e) if !(self.model.vm.service.mock && e.code == codes::NOT_ALLOWED) => {
                        self.model.fetch_failed(&f, e.message);
                        self.dirty = true;
                    }
                    Err(_) => {}
                }
                if self.again.remove(&f) {
                    self.fetch(f);
                }
            }
            Int::InstalledBuild(b) => {
                self.model.vm.service.installed_build = b;
                self.dirty = true;
            }
            Int::Presence(r) => {
                if let Ok(pr) = r.and_then(|v| serde_json::from_value::<p::Presence>(v).map_err(|e| RpcError::local(e.to_string()))) {
                    // Only a change reaches the UI (a redraw); the 60 s calls are otherwise silent.
                    if self.model.vm.presence.as_ref() != Some(&pr) {
                        self.model.vm.presence = Some(pr);
                        self.dirty = true;
                    }
                }
            }
            Int::Logs(journal, tail) => {
                let file = tail.and_then(|r| r.ok()).and_then(|v| serde_json::from_value::<p::LogsTail>(v).ok());
                let text = match file {
                    Some(f) if journal.trim().is_empty() || journal.starts_with("(no journal") => {
                        if f.lines.is_empty() { format!("(no journal lines, and {} is empty)", f.path) } else { format!("{}\n{}", f.path, f.lines.join("\n")) }
                    }
                    Some(f) if !f.lines.is_empty() => format!("{journal}\n--- {} (last {} lines) ---\n{}", f.path, f.lines.len(), f.lines.join("\n")),
                    _ => journal,
                };
                let _ = self.ui.send(Update::Logs(text));
            }
            Int::Drained(r) => {
                self.draining = false;
                let asked = std::mem::take(&mut self.stop_asked);
                match r {
                    _ if asked => {
                        let _ = self.ui.send(Update::Drain(DrainUpdate::Ended));
                    }
                    Ok(v) => {
                        let aborted = v.get("aborted").and_then(|a| a.as_u64().or_else(|| a.as_array().map(|x| x.len() as u64))).unwrap_or(0);
                        let _ = self.ui.send(Update::Drain(DrainUpdate::Drained { aborted }));
                        self.run_service(Action::DrainStop);
                    }
                    Err(e) => {
                        let _ = self.ui.send(Update::Drain(DrainUpdate::Failed(e)));
                    }
                }
            }
            Int::Probed(s, d, t) => {
                if self.rpc.is_none() {
                    self.model.set_service(s, d, t);
                    self.dirty = true;
                }
            }
            Int::Runs(slug, r) => self.pick_run(slug, r),
            Int::TranscriptPage(slug, run, gen, r) => {
                let Some(w) = self.watch.as_mut().filter(|w| w.slug == slug && w.gen == gen) else { return };
                let mut ops = vec![];
                let mut run = run;
                match r.and_then(|v| serde_json::from_value::<p::TranscriptPage>(v).map_err(|e| RpcError::local(e.to_string()))) {
                    Ok(pg) => {
                        // A selector read names the run it resolved to.
                        if !pg.run.is_empty() {
                            run = pg.run.clone();
                        }
                        ops.push(TOp::Push(hk_ui::ItemContent::Divider(format!("run {run}"))));
                        for it in &pg.items {
                            if let Some(ts) = &it.ts {
                                ops.push(TOp::Ts(ts.clone()));
                            }
                            ops.extend(tmap::item_ops(it));
                        }
                        ops.push(TOp::EndStream);
                        w.ended = pg.stats.as_ref().is_some_and(|s| s.ended.is_some()) || pg.items.iter().any(|i| matches!(i.body, p::ItemBody::Result { .. }));
                        w.stats = pg.stats;
                    }
                    Err(e) => {
                        if run.is_empty() {
                            run = "none".into();
                        }
                        ops.push(TOp::Push(hk_ui::ItemContent::Tool { summary: format!("could not read the transcript: {e}"), detail: String::new() }));
                    }
                }
                w.run = Some(run.clone());
                w.last_line = Some(Instant::now());
                w.queue = ops;
                w.reset_pending = true;
                w.batch = hk_ui::StreamBatcher::new(STREAM_EVERY);
            }
            Int::ServiceDone(a, r) => {
                let _ = self.ui.send(Update::ServiceDone { action: a, result: r });
                self.fast_until = Some(Instant::now() + Duration::from_secs(30));
                if self.rpc.is_none() {
                    self.probe();
                    self.retry_at = Some(Instant::now());
                }
            }
        }
    }

    fn cmd(&mut self, c: Cmd) {
        match c {
            Cmd::Call { req, method, params } => {
                let ui = self.ui.clone();
                match self.rpc.clone() {
                    None => {
                        let _ = ui.send(Update::Reply { req, method, params, result: Err(RpcError::local("not connected to the service")) });
                    }
                    Some(rpc) => {
                        tokio::spawn(async move {
                            let result = rpc.call(&method, params.clone()).await;
                            let _ = ui.send(Update::Reply { req, method, params, result });
                        });
                    }
                }
            }
            Cmd::Pace(p) => {
                self.pace = p;
            }
            Cmd::Focus(f) => {
                self.focus = f;
                if let Some(rpc) = self.rpc.clone() {
                    tokio::spawn(async move {
                        let _ = rpc.call(m::APP_FOCUS, json!({"focused": f})).await;
                    });
                }
            }
            Cmd::Service(a) => {
                if self.cfg.custom_socket {
                    let _ = self.ui.send(Update::ServiceDone { action: a, result: Err("the app points at a custom socket (--socket): service control is off".into()) });
                    return;
                }
                if a == Action::DrainStop {
                    // A long op (G42): `drain` blocks until the in-flight work is done (10 min
                    // grace), then the unit is stopped; a drain error stops nothing.
                    if self.draining {
                        return;
                    }
                    self.draining = true;
                    self.stop_asked = false;
                    let _ = self.ui.send(Update::Drain(DrainUpdate::Started));
                    let tx = self.int_tx.clone();
                    let ctl = self.cfg.socket.clone();
                    tokio::spawn(async move {
                        let r = client::call_once(&ctl, m::DRAIN, json!({"grace_s": 600}), Duration::from_secs(700)).await;
                        let _ = tx.send(Int::Drained(r.map_err(|e| e.message)));
                    });
                    self.fetch(Fetch::Status);
                    return;
                }
                if a == Action::Stop && self.draining {
                    self.stop_asked = true;
                }
                self.run_service(a);
            }
            Cmd::Logs => {
                // journalctl, plus the service's own log file (G14) when the service answers.
                let tx = self.int_tx.clone();
                let rpc = self.rpc.clone();
                tokio::spawn(async move {
                    let journal = service::logs(300).await;
                    let tail = match rpc {
                        Some(r) => Some(r.call(m::LOGS_TAIL, json!({"lines": 300})).await),
                        None => None,
                    };
                    let _ = tx.send(Int::Logs(journal, tail));
                });
            }
            Cmd::Presence(f) => {
                if f != self.present {
                    self.present = f;
                    self.presence();
                }
            }
            Cmd::Check(c) => {
                let ui = self.ui.clone();
                tokio::spawn(async move {
                    let _ = ui.send(Update::Check(checks::run_check(c).await));
                });
            }
            Cmd::ImportKaggle => {
                let ui = self.ui.clone();
                let rpc = self.rpc.clone();
                tokio::spawn(async move {
                    let _ = ui.send(Update::Info(import_kaggle(rpc).await));
                });
            }
            Cmd::Watch(slug) => {
                self.model.watched.clear();
                match slug {
                    None => self.watch = None,
                    Some(s) => {
                        self.model.watched.insert(s.clone());
                        if self.watch.as_ref().map(|w| w.slug != s).unwrap_or(true) {
                            self.watch = Some(Watch { slug: s.clone(), run: None, pick: RunPick::Live, gen: 0, batch: hk_ui::StreamBatcher::new(STREAM_EVERY), queue: vec![], reset_pending: false, stats: None, last_line: None, ended: false });
                            self.load_runs(&s);
                        }
                        self.fetch(Fetch::Exps(s.clone()));
                        self.fetch(Fetch::Ideas(s));
                    }
                }
            }
            Cmd::WatchRun(pick) => {
                let Some(w) = self.watch.as_mut() else { return };
                if w.pick == pick && w.run.is_some() {
                    return;
                }
                w.pick = pick;
                w.gen += 1;
                w.run = None;
                w.ended = false;
                w.last_line = None;
                w.queue.clear();
                w.batch = hk_ui::StreamBatcher::new(STREAM_EVERY);
                let s = w.slug.clone();
                self.load_runs(&s);
            }
            Cmd::Refresh(f) => self.fetch(f),
            Cmd::Save { path, contents } => self.saves.put(path, contents, Instant::now()),
            Cmd::Reconnect => {
                if self.rpc.is_none() {
                    self.fast_until = Some(Instant::now() + Duration::from_secs(10));
                    self.retry_at = Some(Instant::now());
                    self.probe();
                }
            }
            Cmd::Quit => {}
        }
    }

    /// `app.presence {focused}`; while focused, again in 60 s.
    fn presence(&mut self) {
        self.presence_at = self.present.then(|| Instant::now() + Duration::from_secs(60));
        let Some(rpc) = self.rpc.clone() else { return };
        let (tx, f) = (self.int_tx.clone(), self.present);
        tokio::spawn(async move {
            let r = rpc.call(m::APP_PRESENCE, json!({"focused": f})).await;
            let _ = tx.send(Int::Presence(r));
        });
    }

    fn run_service(&mut self, a: Action) {
        if matches!(a, Action::Start | Action::StartPaused | Action::Restart) {
            self.model.set_service(ServiceState::Starting, "starting…".into(), vec![]);
            self.dirty = true;
        }
        let tx = self.int_tx.clone();
        let ctl = self.cfg.socket.clone();
        tokio::spawn(async move {
            let r = service::act(a, &ctl).await;
            let _ = tx.send(Int::ServiceDone(a, r));
        });
    }

    fn load_runs(&mut self, slug: &str) {
        let Some(rpc) = self.rpc.clone() else { return };
        let tx = self.int_tx.clone();
        let s = slug.to_string();
        tokio::spawn(async move {
            let r = rpc.call(m::RUNS_LIST, json!({"slug": s})).await;
            let _ = tx.send(Int::Runs(s, r));
        });
    }

    fn pick_run(&mut self, slug: String, r: Reply) {
        let Some(w) = self.watch.as_ref().filter(|w| w.slug == slug) else { return };
        let gen = w.gen;
        // A pinned run: let the service resolve the selector.
        if let Some(params) = w.pick.read_params(&slug) {
            let Some(rpc) = self.rpc.clone() else { return };
            let tx = self.int_tx.clone();
            tokio::spawn(async move {
                let res = rpc.call(m::TRANSCRIPT_READ, params).await;
                let _ = tx.send(Int::TranscriptPage(slug, String::new(), gen, res));
            });
            return;
        }
        let runs = r.ok().and_then(|v| serde_json::from_value::<p::RunsList>(v).ok()).map(|l| l.runs).unwrap_or_default();
        // The live run (newest start), else the newest experiment run, else the newest run.
        let start = |r: &&p::RunInfo| r.started.clone().unwrap_or_else(|| r.modified.clone());
        let best = runs.iter().filter(|r| r.live).max_by_key(start).or_else(|| runs.iter().filter(|r| r.role == "experimenter").max_by_key(start)).or_else(|| runs.iter().max_by_key(start));
        let Some(run) = best.cloned() else {
            if let Some(w) = self.watch.as_mut() {
                w.queue = vec![TOp::Push(hk_ui::ItemContent::Divider("no runs yet".into()))];
                w.reset_pending = true;
            }
            return;
        };
        let Some(rpc) = self.rpc.clone() else { return };
        let tx = self.int_tx.clone();
        tokio::spawn(async move {
            let res = rpc.call(m::TRANSCRIPT_READ, json!({"slug": slug, "run": run.run, "before": run.bytes, "limit": 400})).await;
            let _ = tx.send(Int::TranscriptPage(slug, run.run, gen, res));
        });
    }

    fn event(&mut self, e: p::Event) {
        if e.topic == hk_proto::topics::TRANSCRIPT {
            self.transcript_event(&e);
        }
        let r = self.model.apply_event(&e);
        if r.changed {
            self.dirty = true;
        }
        self.notices.extend(r.notices);
        if r.resubscribe {
            self.events = None;
            self.model.vm.seq = 0;
            self.sub_backoff = None;
            self.subscribe(None);
        }
        for f in r.fetch {
            self.fetch(f);
        }
    }

    fn transcript_event(&mut self, e: &p::Event) {
        let Some(w) = self.watch.as_mut() else { return };
        if e.slug.as_deref() != Some(w.slug.as_str()) {
            return;
        }
        let Ok(te) = serde_json::from_value::<p::TranscriptEvent>(e.data.clone()) else { return };
        // A pinned run only takes its own lines (and never switches to a newer run).
        if w.pick != RunPick::Live && w.run.as_deref() != Some(te.run.as_str()) {
            return;
        }
        let now = Instant::now();
        if w.run.as_deref() != Some(te.run.as_str()) {
            // Another live run: follow it only once the shown one is done or quiet; then read
            // it from its start of the page (which also brings its stats).
            if !live_switch(w.run.as_deref(), &te.run, w.ended, w.last_line.map(|t| now - t)) {
                return;
            }
            w.gen += 1;
            w.run = Some(te.run.clone());
            w.ended = false;
            w.last_line = Some(now);
            w.queue.clear();
            w.stats = None;
            let (slug, gen, run) = (w.slug.clone(), w.gen, te.run.clone());
            let Some(rpc) = self.rpc.clone() else { return };
            let tx = self.int_tx.clone();
            tokio::spawn(async move {
                let res = rpc.call(m::TRANSCRIPT_READ, json!({"slug": slug, "run": run, "before": 9_007_199_254_740_991u64, "limit": 400})).await;
                let _ = tx.send(Int::TranscriptPage(slug, run, gen, res));
            });
            return;
        }
        w.last_line = Some(now);
        if te.items.iter().any(|i| matches!(i.body, p::ItemBody::Result { .. })) {
            w.ended = true;
        }
        if let Some(st) = te.stats {
            w.stats = Some(st);
        }
        for it in &te.items {
            for op in tmap::item_ops(it) {
                match op {
                    TOp::Stream(t) => {
                        if let Some(out) = w.batch.push(&t, now) {
                            w.queue.push(TOp::Stream(out));
                        }
                    }
                    other => {
                        if let Some(out) = w.batch.flush(now) {
                            w.queue.push(TOp::Stream(out));
                        }
                        w.queue.push(other);
                    }
                }
            }
        }
    }

    fn flush(&mut self) {
        let now = Instant::now();
        self.last_flush = Some(now);
        if !self.notices.is_empty() {
            let _ = self.ui.send(Update::Notices(std::mem::take(&mut self.notices)));
        }
        if let Some(w) = self.watch.as_mut() {
            if w.batch.deadline().is_some_and(|d| d <= now) {
                if let Some(t) = w.batch.flush(now) {
                    w.queue.push(TOp::Stream(t));
                }
            }
            if !w.queue.is_empty() || w.reset_pending || w.stats.is_some() {
                let _ = self.ui.send(Update::Transcript(TUpdate { slug: w.slug.clone(), run: w.run.clone().unwrap_or_default(), reset: w.reset_pending, ops: std::mem::take(&mut w.queue), stats: w.stats.take() }));
                w.reset_pending = false;
            }
        }
        if self.dirty {
            self.dirty = false;
            let _ = self.ui.send(Update::Vm(self.model.snapshot()));
        }
    }
}

/// Pick kaggle.json, check its shape, and hand it to the service (`secrets.set`).
async fn import_kaggle(rpc: Option<Rpc>) -> Result<String, String> {
    let rpc = rpc.ok_or("start the service first: it stores the Kaggle key")?;
    let Some(path) = service::pick_file("Import kaggle.json", "kaggle.json | *.json").await? else {
        return Err("no file picked".into());
    };
    let meta = std::fs::metadata(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    if meta.len() > 8192 {
        return Err(format!("{} is too big to be kaggle.json", path.display()));
    }
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let v: Value = serde_json::from_str(&text).map_err(|_| format!("{} is not JSON", path.display()))?;
    if v.get("username").and_then(|u| u.as_str()).is_none() || v.get("key").and_then(|k| k.as_str()).is_none() {
        return Err("kaggle.json needs \"username\" and \"key\"".into());
    }
    rpc.call(m::SECRETS_SET, json!({"name": p::secret_names::KAGGLE_JSON, "value": text})).await.map_err(|e| e.message)?;
    Ok(format!("Kaggle key imported for {}", v["username"].as_str().unwrap_or("?")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Live keeps the shown run while it is going; another live run takes over once it has
    /// ended or been quiet for two minutes (no flip-flop between two live runs).
    #[test]
    fn live_switches_only_when_the_shown_run_is_done() {
        let s = Some("strategist-1");
        assert!(live_switch(None, "adapter_author-1", false, None));
        assert!(!live_switch(s, "strategist-1", true, None), "its own lines");
        assert!(!live_switch(s, "adapter_author-1", false, Some(Duration::from_secs(5))));
        assert!(live_switch(s, "adapter_author-1", true, Some(Duration::from_secs(5))), "ended");
        assert!(live_switch(s, "adapter_author-1", false, Some(LIVE_QUIET)), "quiet");
    }
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    /// A fake service: answers the reads, streams two gate events, then (on the first
    /// subscription only) a `resync_required`; records every subscribe's `since_seq`.
    fn fake_service(path: PathBuf, subs: Arc<Mutex<Vec<Option<u64>>>>) {
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            rt.block_on(async move {
                let l = tokio::net::UnixListener::bind(&path).unwrap();
                loop {
                    let (s, _) = l.accept().await.unwrap();
                    let subs = subs.clone();
                    tokio::spawn(async move {
                        let (r, mut w) = s.into_split();
                        let mut lines = BufReader::new(r).lines();
                        while let Ok(Some(line)) = lines.next_line().await {
                            let req: Value = serde_json::from_str(&line).unwrap();
                            let id = req["id"].clone();
                            let method = req["method"].as_str().unwrap_or("").to_string();
                            let out = |result: Value| format!("{}\n", json!({"jsonrpc": "2.0", "id": id, "result": result}));
                            if method == m::EVENTS_SUBSCRIBE {
                                let n = {
                                    let mut g = subs.lock().unwrap();
                                    g.push(req["params"]["since_seq"].as_u64());
                                    g.len()
                                };
                                w.write_all(out(json!({"subscribed": true, "seq": 10, "queue": 8})).as_bytes()).await.unwrap();
                                let ev = |seq: u64, topic: &str, kind: &str, data: Value| format!("{}\n", json!({"jsonrpc": "2.0", "method": "event", "params": {"seq": seq, "ts": "2026-11-29T00:00:00Z", "topic": topic, "kind": kind, "slug": "titanic", "data": data}}));
                                w.write_all(ev(11, "gate", "gate.opened", json!({"id": "g1", "kind": "submit", "summary": "Submit e0004"})).as_bytes()).await.unwrap();
                                if n == 1 {
                                    w.write_all(ev(11, "stream", "resync_required", json!({"reason": "queue overflow", "last_seq": 11})).as_bytes()).await.unwrap();
                                    return;
                                }
                                // Keep the stream open.
                                while let Ok(Some(_)) = lines.next_line().await {}
                                return;
                            }
                            let result = match method.as_str() {
                                "hello" => json!({"proto": p::PROTO, "version": "0.1.0", "pid": 42, "same_build": true, "mode": "mock", "held": true, "capabilities": []}),
                                "comp.list" => json!({"comps": [{"slug": "titanic", "name": "titanic", "competition": "titanic", "activity": "active", "running": false, "approved": true, "phase": "explore", "metric": "accuracy", "direction": "max", "experiments": 6, "open_gates": 1, "meta": {}, "since": {"runs": 0, "gates_waiting": 1, "errors": 0, "line": "1 gate waiting"}, "rev": "r"}]}),
                                "comp.pin" => json!({"slug": "titanic", "meta": {"pinned": true}, "rev": "r2"}),
                                _ => json!({}),
                            };
                            w.write_all(out(result).as_bytes()).await.unwrap();
                        }
                    });
                }
            });
        });
    }

    #[test]
    fn resubscribe_backs_off_to_ten_seconds() {
        let mut d = None;
        let mut seen = vec![];
        for _ in 0..6 {
            let n = next_backoff(d);
            seen.push(n.as_secs());
            d = Some(n);
        }
        assert_eq!(seen, vec![1, 2, 4, 8, 10, 10]);
    }

    #[test]
    fn connects_resyncs_and_answers_calls() {
        let dir = std::env::temp_dir().join(format!("hkapp-be-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("s.sock");
        let subs = Arc::new(Mutex::new(vec![]));
        fake_service(sock.clone(), subs.clone());
        std::thread::sleep(Duration::from_millis(100));
        let (ui_tx, mut ui_rx) = mpsc::unbounded_channel();
        let tx = spawn(Config { socket: sock, custom_socket: true }, ui_tx);
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut last: Option<Arc<Vm>> = None;
        let mut sent = false;
        let mut reply = None;
        while Instant::now() < deadline {
            match ui_rx.try_recv() {
                Ok(Update::Vm(vm)) => last = Some(vm),
                Ok(Update::Reply { req, result, .. }) => reply = Some((req, result)),
                Ok(_) => {}
                Err(_) => std::thread::sleep(Duration::from_millis(20)),
            }
            let ok = last.as_ref().map(|v| v.conn == Conn::Connected && v.comps.len() == 1).unwrap_or(false);
            if ok && !sent {
                tx.send(Cmd::Call { req: 7, method: "comp.pin".into(), params: json!({"slug": "titanic", "on": true}) }).unwrap();
                sent = true;
            }
            if reply.is_some() && subs.lock().unwrap().len() >= 2 && last.as_ref().map(|v| v.resyncs >= 1).unwrap_or(false) {
                break;
            }
        }
        let vm = last.expect("a view model arrived");
        assert_eq!(vm.conn, Conn::Connected);
        assert!(vm.service.mock && vm.service.held);
        assert_eq!(vm.comps[0].slug, "titanic");
        assert!(vm.resyncs >= 1, "resync_required was handled");
        let s = subs.lock().unwrap().clone();
        assert!(s.len() >= 2, "resubscribed after the resync: {s:?}");
        assert_eq!(s[1], None, "a resync resubscribes from scratch");
        let (req, res) = reply.expect("the call was answered");
        assert_eq!(req, 7);
        assert_eq!(res.unwrap()["meta"]["pinned"], true);
        tx.send(Cmd::Quit).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
