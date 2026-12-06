//! `hk serve`: one supervisor for every competition (docs/serve-kickoff.md, part A).
//!
//! One tokio task per active competition (approved, not paused, not closed) runs
//! `daemon::run_with` and holds that competition's `daemon.lock`. A loop that panics is caught
//! at its `JoinHandle` and restarted with backoff; the 3rd panic pings the user. Shared
//! governors live in-process: the FIFO claude-slot semaphore (daemon.rs), the Kaggle session
//! governor (kjobs.rs) and usage pacing. One timer loop runs digests and pushes for all
//! competitions (wire::timers_all), the Slack owner runs inside, and the control socket
//! (ctl.rs) is how the CLI and the app talk to it.
//!
//! Time: a 5 s clock task pings the systemd watchdog and compares the monotonic clock with
//! wall time; a gap over 60 s means the laptop slept (Socket Mode reconnects, loops wake up and
//! reconcile, the span is logged and shown in the digest). Stalls are measured on the monotonic
//! clock, so sleep never counts as a stall.

use crate::daemon::{self, LoopCtl};
use crate::ops;
use crate::paths::{self, Ws};
use crate::slackfmt::Level;
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use futures_util::future::BoxFuture;
use futures_util::FutureExt;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, watch, Notify};
use tokio::task::JoinHandle;

/// Exit status for configuration errors: the unit does not restart (RestartPreventExitStatus).
pub const EXIT_CONFIG: i32 = 78;

// ---------- logging, heartbeat and the loop tag ----------

struct LoopTag {
    slug: String,
    beat: Arc<AtomicI64>,
}

tokio::task_local! {
    static TAG: Arc<LoopTag>;
}

static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

/// Seconds on this process's monotonic clock (does not advance while the laptop sleeps).
pub fn mono_secs() -> i64 {
    START.get_or_init(Instant::now).elapsed().as_secs() as i64
}

/// Record activity of the current competition loop (no-op outside the supervisor).
pub fn beat() {
    let _ = TAG.try_with(|t| t.beat.fetch_max(mono_secs(), Ordering::SeqCst));
}

/// "[slug] " inside a supervised loop, else "".
pub fn tag() -> String {
    TAG.try_with(|t| format!("[{}] ", t.slug)).unwrap_or_default()
}

/// One journal line: `<prio>LEVEL [slug] msg` (the `<N>` prefix only under systemd).
pub fn log(level: &str, slug: Option<&str>, msg: &str) {
    let prio = match level {
        "ERROR" => "<3>",
        "WARN" => "<4>",
        _ => "<6>",
    };
    let p = if crate::sdnotify::under_systemd() { prio } else { "" };
    let line = match slug {
        Some(s) => format!("{level} [{s}] {msg}"),
        None => format!("{level} [hk] {msg}"),
    };
    println!("{p}{line}");
    // G14: the same line in the size-rotated file under the harness home (once stdout is
    // captured, the println above already reaches it).
    if !crate::logfile::captured() {
        crate::logfile::write_line(&line);
    }
}

// ---------- single instance ----------

/// `locks/serve.lock`: an flock held for the supervisor's lifetime (released by the kernel when
/// the process dies), with the pid written inside for `supervisor_pid`.
pub struct ServeLock {
    file: std::fs::File,
}

impl ServeLock {
    pub fn path_in(home: &Path) -> PathBuf {
        home.join("locks").join("serve.lock")
    }

    /// Ok(None): another supervisor holds it.
    pub fn acquire(home: &Path) -> Result<Option<ServeLock>> {
        use std::io::Write;
        let p = Self::path_in(home);
        paths::ensure_dir(p.parent().unwrap())?;
        let mut file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&p).with_context(|| format!("open {}", p.display()))?;
        match file.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => return Ok(None),
            Err(std::fs::TryLockError::Error(e)) => return Err(e.into()),
        }
        file.set_len(0)?;
        write!(file, "{}", std::process::id())?;
        file.flush()?;
        Ok(Some(ServeLock { file }))
    }
}

impl Drop for ServeLock {
    fn drop(&mut self) {
        let _ = self.file.set_len(0);
        let _ = self.file.unlock();
    }
}

fn pid_alive(pid: u32) -> bool {
    pid != 0 && Path::new(&format!("/proc/{pid}")).exists()
}

/// The pid of the running supervisor, if any.
pub fn supervisor_pid() -> Option<u32> {
    supervisor_pid_in(&paths::hk_home())
}

pub fn supervisor_pid_in(home: &Path) -> Option<u32> {
    let pid: u32 = std::fs::read_to_string(ServeLock::path_in(home)).ok()?.trim().parse().ok()?;
    pid_alive(pid).then_some(pid)
}

// ---------- credentials ----------

/// Does this error text say Claude or Kaggle credentials are gone? ("claude" | "kaggle")
pub fn auth_failure(text: &str) -> Option<&'static str> {
    let t = text.to_lowercase();
    const KAGGLE: &[&str] = &["cannot read kaggle.json", "could not find kaggle.json", "no username in kaggle.json", "401 client error", "401 - unauthorized", "unauthorized: "];
    const CLAUDE: &[&str] = &["invalid api key", "please run /login", "oauth token has expired", "not logged in", "authentication_error", "oauth token revoked"];
    if CLAUDE.iter().any(|m| t.contains(m)) {
        return Some("claude");
    }
    if KAGGLE.iter().any(|m| t.contains(m)) || (t.contains("kaggle") && t.contains("401") && t.contains("unauthorized")) {
        return Some("kaggle");
    }
    None
}

fn ws_home(ws: &Ws) -> PathBuf {
    ws.root.parent().and_then(|p| p.parent()).map(Path::to_path_buf).unwrap_or_else(paths::hk_home)
}

/// The user paused or resumed `ws` themselves: the login watcher forgets it (G04).
pub fn forget_auth_pause(ws: &Ws) {
    let home = ws_home(ws);
    let _l = crate::store::lock_exclusive(&auth_paused_path(&home));
    let mut m = load_auth_paused(&home);
    if m.remove(&ws.slug).is_some() {
        let _ = crate::store::save_json(&auth_paused_path(&home), &m);
    }
}

/// Auth-paused slugs the watcher may resume now: listed in `auth_paused.json` for a login that
/// works again, and still paused for "auth" (a later user pause wins).
pub fn auth_resumable(paused: &BTreeMap<String, String>, claude_ok: bool, kaggle_ok: bool, reason_of: impl Fn(&str) -> Option<String>) -> Vec<(String, String)> {
    paused
        .iter()
        .filter(|(_, which)| if which.as_str() == "kaggle" { kaggle_ok } else { claude_ok })
        .filter(|(slug, _)| reason_of(slug).as_deref() == Some("auth"))
        .map(|(s, w)| (s.clone(), w.clone()))
        .collect()
}

fn auth_paused_path(home: &Path) -> PathBuf {
    home.join("auth_paused.json")
}

fn load_auth_paused(home: &Path) -> BTreeMap<String, String> {
    std::fs::read_to_string(auth_paused_path(home)).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

/// Pause a competition whose credentials expired, remember why (it is resumed when the
/// credentials work again) and ping the user.
pub fn auth_pause(ws: &Ws, which: &str, text: &str) -> Result<()> {
    let home = ws_home(ws);
    // Already paused by the user: stays a user pause (the watcher must never resume it).
    let st = crate::context::load_state(ws)?;
    if st.paused && st.pause_reason.as_deref() != Some("auth") {
        ops::event(ws, "auth_failed_while_paused", json!({"which": which, "error": crate::store::tail(text, 400)}))?;
        return Ok(());
    }
    ops::set_paused_for(ws, true, "auth")?;
    {
        let _l = crate::store::lock_exclusive(&auth_paused_path(&home))?;
        let mut m = load_auth_paused(&home);
        m.insert(ws.slug.clone(), which.to_string());
        crate::store::save_json(&auth_paused_path(&home), &m)?;
    }
    ops::event(ws, "auth_paused", json!({"which": which, "error": crate::store::tail(text, 400)}))?;
    let fix = if which == "kaggle" { "import a fresh kaggle.json in the app (Settings › Setup › Import kaggle.json)" } else { "sign in to Claude again (the app's Settings › Setup shows the Claude login check)" };
    ops::notify_level(Level::Ping, &format!("hk {}: {which} login expired", ws.slug), &format!("Paused this competition; the service keeps running. Fix: {fix}. It resumes by itself once the login works."));
    Ok(())
}

// ---------- clocks: suspend and network ----------

pub trait Clock: Send + Sync {
    /// Monotonic time (stops while suspended).
    fn mono(&self) -> Duration;
    fn wall(&self) -> DateTime<Utc>;
}

pub struct SysClock;

impl Clock for SysClock {
    fn mono(&self) -> Duration {
        START.get_or_init(Instant::now).elapsed()
    }
    fn wall(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Suspend {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub secs: i64,
}

/// Wall time running ahead of monotonic time by more than `threshold` = a suspend.
pub struct SuspendDetector {
    last: Option<(Duration, DateTime<Utc>)>,
    pub threshold: Duration,
}

impl SuspendDetector {
    pub fn new(threshold: Duration) -> Self {
        SuspendDetector { last: None, threshold }
    }

    pub fn observe(&mut self, mono: Duration, wall: DateTime<Utc>) -> Option<Suspend> {
        let prev = self.last.replace((mono, wall));
        let (m0, w0) = prev?;
        let wall_d = (wall - w0).num_milliseconds();
        let mono_d = mono.saturating_sub(m0).as_millis() as i64;
        let gap = wall_d - mono_d;
        (gap > self.threshold.as_millis() as i64).then(|| Suspend { start: w0 + chrono::Duration::milliseconds(mono_d), end: wall, secs: gap / 1000 })
    }
}

#[derive(Debug, PartialEq)]
pub enum NetEvent {
    None,
    WentOffline,
    /// Back online; `summary` when the outage lasted longer than the threshold.
    BackOnline { secs: i64, summary: bool },
}

pub struct NetWatch {
    pub offline_since: Option<DateTime<Utc>>,
    pub threshold: Duration,
}

impl NetWatch {
    pub fn new(threshold: Duration) -> Self {
        NetWatch { offline_since: None, threshold }
    }

    pub fn observe(&mut self, online: bool, now: DateTime<Utc>) -> NetEvent {
        match (online, self.offline_since) {
            (false, None) => {
                self.offline_since = Some(now);
                NetEvent::WentOffline
            }
            (true, Some(t)) => {
                self.offline_since = None;
                let secs = (now - t).num_seconds();
                NetEvent::BackOnline { secs, summary: secs > self.threshold.as_secs() as i64 }
            }
            _ => NetEvent::None,
        }
    }
}

/// Any of Slack / Kaggle reachable over TCP within 5 s.
async fn online() -> bool {
    for host in ["slack.com:443", "www.kaggle.com:443", "api.anthropic.com:443"] {
        if let Ok(Ok(_)) = tokio::time::timeout(Duration::from_secs(5), tokio::net::TcpStream::connect(host)).await {
            return true;
        }
    }
    false
}

// ---------- discovery ----------

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Activity {
    Active,
    Paused,
    NotApproved,
    Closed,
    Broken(String),
}

fn read_json(p: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(p).ok()?).ok()
}

/// What each workspace under `<home>/comps` is, at `now`.
pub fn discover(home: &Path, now: DateTime<Utc>) -> BTreeMap<String, Activity> {
    let mut out = BTreeMap::new();
    let Ok(rd) = std::fs::read_dir(home.join("comps")) else { return out };
    for e in rd.flatten() {
        let slug = e.file_name().to_string_lossy().to_string();
        if paths::validate_slug(&slug).is_err() || !e.path().join("comp.json").exists() {
            continue;
        }
        let Some(comp) = read_json(&e.path().join("comp.json")) else {
            out.insert(slug, Activity::Broken("comp.json is not valid JSON".into()));
            continue;
        };
        let st = read_json(&e.path().join("state.json")).unwrap_or(json!({}));
        let deadline = ["final_deadline", "deadline"].iter().find_map(|k| comp.get(*k).and_then(|v| v.as_str()).and_then(daemon::parse_deadline));
        let a = if comp.get("approved").and_then(|v| v.as_bool()) != Some(true) {
            Activity::NotApproved
        } else if st.get("deadline_phase").and_then(|v| v.as_str()) == Some("closed") || deadline.map(|d| d < now).unwrap_or(false) {
            Activity::Closed
        } else if st.get("paused").and_then(|v| v.as_bool()) == Some(true) {
            Activity::Paused
        } else {
            Activity::Active
        };
        out.insert(slug, a);
    }
    out
}

// ---------- the supervisor ----------

pub type Runner = Arc<dyn Fn(Ws, LoopCtl) -> BoxFuture<'static, Result<()>> + Send + Sync>;
pub type Pinger = Arc<dyn Fn(&str, &str) + Send + Sync>;

#[derive(Clone)]
pub struct SupCfg {
    pub home: PathBuf,
    pub rescan_every: Duration,
    pub housekeeping: Duration,
    /// Restart delays after the 1st, 2nd, ... panic or error (the last repeats).
    pub backoff: Vec<Duration>,
    pub panic_ping_at: u32,
    /// A loop that ran this long without a panic starts counting again.
    pub panic_reset_after: Duration,
    pub stall_after: Duration,
    /// Also set daemon's process-wide "no new workers" flag when halting (off in unit tests,
    /// which share the process with other tests).
    pub global_stop: bool,
}

impl SupCfg {
    pub fn real(home: PathBuf) -> SupCfg {
        SupCfg {
            home,
            rescan_every: Duration::from_secs(60),
            housekeeping: Duration::from_secs(1),
            backoff: [10, 60, 300, 900].iter().map(|s| Duration::from_secs(*s)).collect(),
            panic_ping_at: 3,
            panic_reset_after: Duration::from_secs(3600),
            stall_after: Duration::from_secs(2 * 3600),
            global_stop: true,
        }
    }
}

struct Entry {
    handle: Option<JoinHandle<Result<()>>>,
    stop: watch::Sender<bool>,
    wake: Arc<Notify>,
    beat: Arc<AtomicI64>,
    starts: u32,
    panics: u32,
    errors: u32,
    state: String,
    last_error: Option<String>,
    next_start: Option<Duration>,
    started_mono: Duration,
    stall_alerted: bool,
}

impl Entry {
    fn new() -> Entry {
        let (stop, _) = watch::channel(false);
        Entry {
            handle: None,
            stop,
            wake: Arc::new(Notify::new()),
            beat: Arc::new(AtomicI64::new(0)),
            starts: 0,
            panics: 0,
            errors: 0,
            state: "new".into(),
            last_error: None,
            next_start: None,
            started_mono: Duration::ZERO,
            stall_alerted: false,
        }
    }

    fn running(&self) -> bool {
        self.handle.is_some()
    }
}

pub struct Supervisor {
    pub cfg: SupCfg,
    runner: Runner,
    pinger: Pinger,
    pub clock: Arc<dyn Clock>,
    loops: Mutex<BTreeMap<String, Entry>>,
    desired: Mutex<BTreeMap<String, Activity>>,
    pub rescan: Notify,
    draining: AtomicBool,
    stopping: AtomicBool,
    /// `hk serve --hold`: the socket answers, nothing is dispatched (no loops, no timers).
    hold: AtomicBool,
    pub events: broadcast::Sender<Value>,
    pub started: DateTime<Utc>,
    suspended_secs: AtomicI64,
    suspends: AtomicI64,
    pub hook_exe: Mutex<Option<PathBuf>>,
    pub doctor: Mutex<Vec<crate::doctor::Check>>,
    pub offline_since: Mutex<Option<DateTime<Utc>>>,
}

fn real_runner() -> Runner {
    Arc::new(|ws: Ws, ctl: LoopCtl| Box::pin(async move { daemon::run_with(&ws, false, ctl).await }))
}

fn real_pinger() -> Pinger {
    Arc::new(|title: &str, body: &str| ops::notify_level(Level::Ping, title, body))
}

impl Supervisor {
    pub fn new(cfg: SupCfg, runner: Runner, pinger: Pinger, clock: Arc<dyn Clock>) -> Arc<Supervisor> {
        let (events, _) = broadcast::channel(256);
        Arc::new(Supervisor {
            cfg,
            runner,
            pinger,
            clock,
            loops: Mutex::new(BTreeMap::new()),
            desired: Mutex::new(BTreeMap::new()),
            rescan: Notify::new(),
            draining: AtomicBool::new(false),
            stopping: AtomicBool::new(false),
            hold: AtomicBool::new(false),
            events,
            started: Utc::now(),
            suspended_secs: AtomicI64::new(0),
            suspends: AtomicI64::new(0),
            hook_exe: Mutex::new(None),
            doctor: Mutex::new(vec![]),
            offline_since: Mutex::new(None),
        })
    }

    pub fn ws(&self, slug: &str) -> Result<Ws> {
        paths::validate_slug(slug)?;
        let root = self.cfg.home.join("comps").join(slug);
        anyhow::ensure!(root.join("comp.json").exists(), "no competition workspace '{slug}'");
        Ok(Ws { slug: slug.to_string(), root })
    }

    /// Log a supervisor event and push it to `events.subscribe` clients.
    pub fn emit(&self, kind: &str, slug: Option<&str>, data: Value) {
        let level = if kind.contains("panic") || kind.contains("stall") || kind.contains("error") { "WARN" } else { "INFO" };
        log(level, slug, &format!("{kind} {}", if data.is_null() { String::new() } else { data.to_string() }));
        let _ = self.events.send(json!({"source": "supervisor", "kind": kind, "slug": slug, "data": data, "ts": Utc::now()}));
    }

    /// Ask the main loop to rescan `comps/` now.
    pub fn poke(&self) {
        self.rescan.notify_one();
    }

    pub fn active_slugs(&self) -> Vec<String> {
        self.desired.lock().unwrap().iter().filter(|(_, a)| **a == Activity::Active).map(|(s, _)| s.clone()).collect()
    }

    /// Every competition the user still has a say in (active or paused, not closed or broken),
    /// with whether its loop is active. Paused ones get cards (no compute), nothing else.
    pub fn open_slugs(&self) -> Vec<(String, bool)> {
        self.desired.lock().unwrap().iter().filter(|(_, a)| matches!(a, Activity::Active | Activity::Paused)).map(|(s, a)| (s.clone(), *a == Activity::Active)).collect()
    }

    pub fn running_slugs(&self) -> Vec<String> {
        self.loops.lock().unwrap().iter().filter(|(_, e)| e.running()).map(|(s, _)| s.clone()).collect()
    }

    pub fn draining(&self) -> bool {
        self.draining.load(Ordering::SeqCst)
    }

    pub fn stopping(&self) -> bool {
        self.stopping.load(Ordering::SeqCst)
    }

    pub fn held(&self) -> bool {
        self.hold.load(Ordering::SeqCst)
    }

    /// Hold (no loops, no timers) or release. Takes effect at once.
    pub fn set_hold(self: &Arc<Self>, on: bool) {
        // G08: the hold survives a crash restart (`Restart=on-failure` brings it back held).
        let f = hold_path(&self.cfg.home);
        if on {
            let _ = crate::store::write_atomic(&f, chrono::Utc::now().to_rfc3339().as_bytes());
        } else {
            let _ = std::fs::remove_file(&f);
        }
        if self.hold.swap(on, Ordering::SeqCst) != on {
            self.emit(if on { "hold" } else { "release" }, None, Value::Null);
            self.reconcile(None);
            self.poke();
        }
    }

    /// Wake every loop (resume from suspend, network back): its next tick reconciles Kaggle and
    /// re-reads usage.
    pub fn wake_all(&self) {
        for e in self.loops.lock().unwrap().values() {
            e.wake.notify_one();
        }
    }

    pub fn wake(&self, slug: &str) {
        if let Some(e) = self.loops.lock().unwrap().get(slug) {
            e.wake.notify_one();
        }
    }

    fn backoff(&self, n: u32) -> Duration {
        let i = (n.max(1) as usize - 1).min(self.cfg.backoff.len().saturating_sub(1));
        self.cfg.backoff.get(i).copied().unwrap_or(Duration::from_secs(60))
    }

    /// Reap finished loops, stop the ones no longer wanted, start the missing ones.
    /// `scan`: a fresh discovery (else the last one is used).
    pub fn reconcile(self: &Arc<Self>, scan: Option<BTreeMap<String, Activity>>) {
        if let Some(s) = scan {
            let mut d = self.desired.lock().unwrap();
            for (slug, a) in &s {
                if d.get(slug) != Some(a) {
                    log("INFO", Some(slug), &format!("discovered: {a:?}"));
                }
            }
            *d = s;
        }
        let want: Vec<String> = self.active_slugs();
        let now = self.clock.mono();
        let mut pings: Vec<(String, String)> = vec![];
        let mut emits: Vec<(String, String, Value)> = vec![];
        let mut loops = self.loops.lock().unwrap();
        // 1. Reap.
        for (slug, e) in loops.iter_mut() {
            let finished = e.handle.as_ref().map(|h| h.is_finished()).unwrap_or(false);
            if !finished {
                continue;
            }
            let h = e.handle.take().unwrap();
            let res = h.now_or_never().expect("finished task");
            let ran = now.saturating_sub(e.started_mono);
            match res {
                Ok(Ok(())) => {
                    e.state = "exited".into();
                    e.errors = 0;
                    e.next_start = Some(now + self.backoff(1));
                    emits.push((slug.clone(), "loop_exited".into(), Value::Null));
                    // It may have paused itself (expired login): look again now.
                    self.rescan.notify_one();
                }
                Ok(Err(err)) => {
                    e.errors += 1;
                    let msg = format!("{err:#}");
                    e.state = "error".into();
                    e.next_start = Some(now + self.backoff(e.errors));
                    emits.push((slug.clone(), "loop_error".into(), json!({"error": msg, "retry_s": self.backoff(e.errors).as_secs()})));
                    e.last_error = Some(msg);
                }
                Err(je) if je.is_panic() => {
                    if ran >= self.cfg.panic_reset_after {
                        e.panics = 0;
                    }
                    e.panics += 1;
                    let why = panic_text(je);
                    e.state = "backoff".into();
                    e.next_start = Some(now + self.backoff(e.panics));
                    emits.push((slug.clone(), "loop_panic".into(), json!({"panics": e.panics, "error": why, "retry_s": self.backoff(e.panics).as_secs()})));
                    if e.panics == self.cfg.panic_ping_at {
                        pings.push((format!("hk {slug}: loop crashed {} times", e.panics), format!("The loop panicked again ({why}). The supervisor keeps restarting it with backoff; the service log in the app shows the details.")));
                    }
                    e.last_error = Some(why);
                }
                Err(_) => {
                    e.state = "stopped".into();
                    e.next_start = None;
                }
            }
        }
        // 2. Stop the unwanted (and everything while draining or stopping).
        let halt = self.draining() || self.stopping() || self.held();
        for (slug, e) in loops.iter_mut() {
            if e.running() && (halt || !want.contains(slug)) && !*e.stop.borrow() {
                let _ = e.stop.send(true);
                e.wake.notify_one();
                e.state = "stopping".into();
                emits.push((slug.clone(), "loop_stopping".into(), json!({"why": if halt { "drain" } else { "no longer active" }})));
                // Paused (or closed): its agents stop now, not when their session ends.
                if !halt {
                    if let Ok(h) = tokio::runtime::Handle::try_current() {
                        let s = slug.clone();
                        h.spawn(async move {
                            crate::adaptive::evict_comp(&s, "the competition was paused").await;
                        });
                    }
                }
            }
        }
        loops.retain(|slug, e| e.running() || want.contains(slug));
        // 3. Start the missing.
        if !halt {
            for slug in &want {
                let e = loops.entry(slug.clone()).or_insert_with(Entry::new);
                if e.running() || e.next_start.map(|t| t > now).unwrap_or(false) {
                    continue;
                }
                let ws = Ws { slug: slug.clone(), root: self.cfg.home.join("comps").join(slug) };
                let (stop_tx, stop_rx) = watch::channel(false);
                e.stop = stop_tx;
                e.beat.store(self.clock.mono().as_secs() as i64, Ordering::SeqCst);
                let ctl = LoopCtl { stop: Some(stop_rx), wake: Some(e.wake.clone()), beat: Some(e.beat.clone()) };
                let tag = Arc::new(LoopTag { slug: slug.clone(), beat: e.beat.clone() });
                let fut = (self.runner)(ws, ctl);
                e.handle = Some(tokio::spawn(TAG.scope(tag, fut)));
                e.starts += 1;
                e.state = "running".into();
                e.started_mono = now;
                e.next_start = None;
                e.stall_alerted = false;
                emits.push((slug.clone(), "loop_started".into(), json!({"starts": e.starts})));
            }
        }
        let running = loops.values().filter(|e| e.running()).count();
        drop(loops);
        if !emits.is_empty() {
            crate::sdnotify::status(&format!("{running} competition loop(s) running{}", if halt { ", halting" } else { "" }));
        }
        for (slug, k, d) in emits {
            self.emit(&k, Some(&slug), d);
        }
        for (t, b) in pings {
            (self.pinger)(&t, &b);
        }
    }

    /// Ping once per stall: a running loop with no activity for `stall_after` of awake time.
    pub fn check_stalls(&self) {
        let now = self.clock.mono().as_secs() as i64;
        let mut pings = vec![];
        for (slug, e) in self.loops.lock().unwrap().iter_mut() {
            if !e.running() {
                continue;
            }
            let idle = now - e.beat.load(Ordering::SeqCst);
            if idle > self.cfg.stall_after.as_secs() as i64 {
                if !e.stall_alerted {
                    e.stall_alerted = true;
                    pings.push((slug.clone(), idle));
                }
            } else {
                e.stall_alerted = false;
            }
        }
        for (slug, idle) in pings {
            self.emit("loop_stalled", Some(&slug), json!({"idle_s": idle}));
            (self.pinger)(&format!("hk {slug}: loop stalled"), &format!("No loop activity for {:.1} h while the laptop was awake. The competition's Activity sheet in the app shows where it is stuck.", idle as f64 / 3600.0));
        }
    }

    /// The laptop slept: log it, wake everything, reconnect Slack.
    pub fn on_resume(&self, s: &Suspend) {
        self.suspended_secs.fetch_add(s.secs, Ordering::SeqCst);
        self.suspends.fetch_add(1, Ordering::SeqCst);
        self.emit("resumed", None, json!({"start": s.start, "end": s.end, "secs": s.secs}));
        let _ = crate::store::append_jsonl(&self.cfg.home.join("suspends.jsonl"), &json!({"start": s.start, "end": s.end, "secs": s.secs}));
        for slug in self.active_slugs() {
            if let Ok(ws) = self.ws(&slug) {
                let _ = ops::event(&ws, "suspended", json!({"start": s.start, "end": s.end, "seconds": s.secs}));
            }
        }
        crate::slackrt::resume_kick();
        self.wake_all();
    }

    /// Stop every loop: ask, SIGINT our workers, wait up to `grace`, then abort the rest.
    /// Returns the competitions that had to be aborted (their work is reconciled at the next
    /// start).
    pub async fn halt_loops(self: &Arc<Self>, grace: Duration) -> Vec<String> {
        if self.cfg.global_stop {
            daemon::set_stopping(true);
        }
        self.reconcile(None);
        if self.cfg.global_stop {
            let hit = sigint_workers().await;
            if !hit.is_empty() {
                self.emit("workers_interrupted", None, json!({"scopes": hit}));
            }
        }
        let t0 = Instant::now();
        loop {
            self.reconcile(None);
            if self.running_slugs().is_empty() || t0.elapsed() >= grace {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        let mut aborted = vec![];
        for (slug, e) in self.loops.lock().unwrap().iter_mut() {
            if let Some(h) = e.handle.take() {
                h.abort();
                aborted.push(slug.clone());
                e.state = "aborted".into();
            }
        }
        if !aborted.is_empty() {
            self.emit("loops_aborted", None, json!({"slugs": aborted}));
        }
        aborted
    }

    pub async fn shutdown(self: &Arc<Self>, grace: Duration) -> Vec<String> {
        self.stopping.store(true, Ordering::SeqCst);
        self.halt_loops(grace).await
    }

    /// No new workers, loops finish their tick (up to `grace`), then checkpoint-stop. The
    /// supervisor stays up, drained, until restarted (or `cancel`).
    pub async fn drain(self: &Arc<Self>, grace: Duration) -> Value {
        self.draining.store(true, Ordering::SeqCst);
        self.emit("drain", None, json!({"grace_s": grace.as_secs()}));
        let aborted = self.halt_loops(grace).await;
        json!({"drained": true, "aborted": aborted})
    }

    pub fn undrain(self: &Arc<Self>) {
        self.draining.store(false, Ordering::SeqCst);
        if self.cfg.global_stop {
            daemon::set_stopping(false);
        }
        self.emit("undrain", None, Value::Null);
        self.poke();
    }

    pub fn status(&self) -> Value {
        let now = self.clock.mono();
        let loops: Vec<Value> = self
            .loops
            .lock()
            .unwrap()
            .iter()
            .map(|(slug, e)| {
                json!({
                    "slug": slug,
                    "state": e.state,
                    "starts": e.starts,
                    "panics": e.panics,
                    "last_error": e.last_error,
                    "idle_s": e.running().then(|| (now.as_secs() as i64 - e.beat.load(Ordering::SeqCst)).max(0)),
                    "restart_in_s": e.next_start.map(|t| t.saturating_sub(now).as_secs()),
                })
            })
            .collect();
        let comps: BTreeMap<String, Activity> = self.desired.lock().unwrap().clone();
        let (gpu, cpu) = crate::kjobs::governor().in_use();
        let g = crate::kjobs::governor();
        let (slots, cap) = daemon::slots_in_use();
        json!({
            "version": env!("CARGO_PKG_VERSION"),
            "pid": std::process::id(),
            "started": self.started,
            "hook_exe": self.hook_exe.lock().unwrap().clone(),
            "draining": self.draining(),
            "stopping": self.stopping(),
            "held": self.held(),
            "loops": loops,
            "comps": comps,
            "claude_slots": {"in_use": slots, "cap": cap},
            "kaggle_sessions": {"gpu": gpu, "gpu_cap": g.gpu_cap, "cpu": cpu, "cpu_cap": g.cpu_cap, "held": g.held_refs()},
            "slack_owner": crate::slackrt::owner_here(),
            "slack_mode": crate::notify::load_cfg_in(&self.cfg.home).map(|c| if c.socket_ready() { "socket" } else { "polling" }),
            "suspended": {"count": self.suspends.load(Ordering::SeqCst), "secs": self.suspended_secs.load(Ordering::SeqCst)},
            "offline_since": *self.offline_since.lock().unwrap(),
            "doctor": self.doctor.lock().unwrap().iter().filter(|c| c.level != crate::doctor::Lvl::Ok).cloned().collect::<Vec<_>>(),
        })
    }

    /// The main loop: housekeeping every `housekeeping`, discovery every `rescan_every` or when
    /// poked. Ends when `stop` turns true.
    pub async fn run(self: &Arc<Self>, mut stop: watch::Receiver<bool>) {
        let mut last_scan: Option<Instant> = None;
        loop {
            let poked = tokio::select! {
                _ = tokio::time::sleep(self.cfg.housekeeping) => false,
                _ = self.rescan.notified() => true,
                _ = stop.changed() => return,
            };
            if *stop.borrow() {
                return;
            }
            let scan = (poked || last_scan.map(|t| t.elapsed() >= self.cfg.rescan_every).unwrap_or(true)).then(|| {
                last_scan = Some(Instant::now());
                discover(&self.cfg.home, self.clock.wall())
            });
            self.reconcile(scan);
            self.check_stalls();
        }
    }
}

fn panic_text(je: tokio::task::JoinError) -> String {
    let p = je.into_panic();
    p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_else(|| "panic".into())
}

// ---------- worker scopes ----------

async fn scope_units() -> Vec<String> {
    let Ok(out) = tokio::process::Command::new("systemctl").args(["--user", "list-units", "--type=scope", "--all", "--no-legend", "--plain", &paths::scope_glob()]).output().await else { return vec![] };
    String::from_utf8_lossy(&out.stdout).lines().filter_map(|l| l.split_whitespace().next()).filter(|u| paths::is_my_scope(u)).map(String::from).collect()
}

fn ppid_of(pid: u32) -> Option<u32> {
    let s = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    s.lines().find_map(|l| l.strip_prefix("PPid:")).and_then(|v| v.trim().parse().ok())
}

fn comm_of(pid: u32) -> String {
    std::fs::read_to_string(format!("/proc/{pid}/comm")).map(|s| s.trim().to_string()).unwrap_or_default()
}

/// A scope is an orphan when none of its processes has a live `hk` parent (its supervisor or
/// `hk run` died; it was reparented to the user manager).
pub fn is_orphan(parent_comms: &[String]) -> bool {
    !parent_comms.iter().any(|c| c == "hk" || c.starts_with("hk-"))
}

async fn scope_parents(unit: &str) -> Vec<(u32, String)> {
    let Some(cg) = crate::limits::scope_cgroup(unit).await else { return vec![] };
    crate::limits::scope_pids(&cg).into_iter().filter_map(ppid_of).map(|pp| (pp, comm_of(pp))).collect()
}

/// At start: stop `hk-*.scope` units left by a dead supervisor or dev loop (systemd thaws a
/// frozen unit before stopping it, so no scope stays frozen), then the harness slice when it is
/// empty (its runtime properties are re-applied when the first scope starts).
pub async fn stop_stale_scopes() -> Vec<String> {
    let mut stopped = vec![];
    for u in scope_units().await {
        let parents = scope_parents(&u).await;
        let comms: Vec<String> = parents.iter().map(|p| p.1.clone()).collect();
        if is_orphan(&comms) {
            crate::limits::stop(&u).await;
            stopped.push(u);
        }
    }
    if scope_units().await.is_empty() {
        let _ = tokio::process::Command::new("systemctl").args(["--user", "stop", &paths::hk_slice()]).stderr(std::process::Stdio::null()).status().await;
    }
    stopped
}

/// Run `objective::migrate_local_is_light` for every exact_objective workspace in `home`.
/// Returns (slug, changes) for the workspaces it changed. Errors are logged, never fatal.
pub fn migrate_local_is_light(home: &Path) -> Vec<(String, Vec<String>)> {
    let mut out = vec![];
    let Ok(rd) = std::fs::read_dir(home.join("comps")) else { return out };
    let mut dirs: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.join("comp.json").is_file()).collect();
    dirs.sort();
    for d in dirs {
        let slug = d.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default();
        let objective = read_json(&d.join("comp.json")).map(|c| c.get("scorer").and_then(|v| v.as_str()) == Some("exact_objective")).unwrap_or(false);
        if !objective {
            continue;
        }
        let ws = Ws { slug: slug.clone(), root: d.clone() };
        match crate::objective::migrate_local_is_light(&ws) {
            Ok(n) if !n.is_empty() => out.push((slug, n)),
            Ok(_) => {}
            Err(e) => log("WARN", Some(&slug), &format!("local-is-light migration failed: {e:#}")),
        }
    }
    out
}

/// Approved exact_objective workspaces in `home` (the champion carrier's serve-start sync).
pub fn carrier_workspaces(home: &Path) -> Vec<Ws> {
    let Ok(rd) = std::fs::read_dir(home.join("comps")) else { return vec![] };
    let mut dirs: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.join("comp.json").is_file()).collect();
    dirs.sort();
    dirs.into_iter()
        .filter(|d| read_json(&d.join("comp.json")).map(|c| c.get("scorer").and_then(|v| v.as_str()) == Some("exact_objective") && c.get("approved").and_then(|v| v.as_bool()) == Some(true)).unwrap_or(false))
        .map(|d| Ws { slug: d.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default(), root: d })
        .collect()
}

/// SIGINT the workers this process started (scopes whose processes we parent).
pub async fn sigint_workers() -> Vec<String> {
    let me = std::process::id();
    let mut hit = vec![];
    for u in scope_units().await {
        if scope_parents(&u).await.iter().any(|p| p.0 == me) {
            let _ = tokio::process::Command::new("systemctl").args(["--user", "kill", "--signal=SIGINT", &u]).status().await;
            hit.push(u);
        }
    }
    hit
}

// ---------- background tasks ----------

/// 5 s: watchdog ping (only while this task runs) and suspend detection.
async fn clock_task(sup: Arc<Supervisor>, mut stop: watch::Receiver<bool>) {
    let mut det = SuspendDetector::new(Duration::from_secs(60));
    loop {
        crate::sdnotify::watchdog();
        if let Some(s) = det.observe(sup.clock.mono(), sup.clock.wall()) {
            sup.on_resume(&s);
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(5)) => {}
            _ = stop.changed() => return,
        }
    }
}

/// 60 s: network reachability; one summary after an outage over 2 h.
async fn net_task(sup: Arc<Supervisor>, mut stop: watch::Receiver<bool>) {
    let mut nw = NetWatch::new(Duration::from_secs(2 * 3600));
    loop {
        let up = online().await;
        match nw.observe(up, Utc::now()) {
            NetEvent::WentOffline => {
                *sup.offline_since.lock().unwrap() = nw.offline_since;
                sup.emit("offline", None, Value::Null);
            }
            NetEvent::BackOnline { secs, summary } => {
                *sup.offline_since.lock().unwrap() = None;
                sup.emit("online", None, json!({"offline_s": secs}));
                crate::slackrt::resume_kick();
                sup.wake_all();
                if summary {
                    (sup.pinger)("hk: back online", &format!("The network was down for {:.1} h. Loops retried in code and are reconciling Kaggle now.", secs as f64 / 3600.0));
                }
            }
            NetEvent::None => {}
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(60)) => {}
            _ = stop.changed() => return,
        }
    }
}

/// 15 min: Claude login state; resumes competitions paused for expired logins once they work.
async fn auth_task(sup: Arc<Supervisor>, mut stop: watch::Receiver<bool>) {
    loop {
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(15 * 60)) => {}
            _ = stop.changed() => return,
        }
        let paused = load_auth_paused(&sup.cfg.home);
        let claude_ok = crate::doctor::claude_logged_in("claude").await.unwrap_or(false);
        if !claude_ok {
            for slug in sup.active_slugs() {
                if let Ok(ws) = sup.ws(&slug) {
                    let _ = auth_pause(&ws, "claude", "claude auth status: not logged in");
                }
            }
            sup.poke();
            continue;
        }
        if paused.is_empty() {
            continue;
        }
        let kaggle_ok = match crate::kjobs::Kaggle::new() {
            Ok(k) => k.quota().await.map(|_| true).or_else(|e| if auth_failure(&format!("{e:#}")).is_some() { Ok::<bool, ()>(false) } else { Err(()) }).unwrap_or(false),
            Err(_) => false,
        };
        let reason_of = |slug: &str| sup.ws(slug).ok().and_then(|ws| crate::context::load_state(&ws).ok()).filter(|st| st.paused).map(|st| st.pause_reason.unwrap_or_else(|| "user".into()));
        let resume = auth_resumable(&paused, claude_ok, kaggle_ok, reason_of);
        let mut done = vec![];
        for (slug, which) in &paused {
            let ok = if which == "kaggle" { kaggle_ok } else { claude_ok };
            if !ok {
                continue;
            }
            if resume.iter().any(|(s, _)| s == slug) {
                if let Ok(ws) = sup.ws(slug) {
                    if ops::set_paused_for(&ws, false, "auth").is_ok() {
                        let _ = ops::event(&ws, "auth_resumed", json!({"which": which}));
                        ops::notify_level(Level::Post, &format!("hk {slug}: resumed"), &format!("The {which} login works again."));
                    }
                }
            }
            // Resumed, or no longer an auth pause (the user paused or resumed it): forget it.
            done.push(slug.clone());
        }
        {
            let _l = crate::store::lock_exclusive(&auth_paused_path(&sup.cfg.home));
            let mut m = load_auth_paused(&sup.cfg.home);
            m.retain(|k, _| !done.contains(k));
            let _ = crate::store::save_json(&auth_paused_path(&sup.cfg.home), &m);
        }
        sup.poke();
    }
}

// ---------- `hk serve` ----------

/// `$HK_HOME/hold`: written by `--hold` / `service.hold`, removed by `service.release` (G08).
pub fn hold_path(home: &Path) -> PathBuf {
    home.join("hold")
}

/// G37: any workspace written by a newer hk (schema above this build's) stops the start.
pub fn newer_schema(home: &Path) -> Vec<String> {
    let mut bad = vec![];
    for e in std::fs::read_dir(home.join("comps")).into_iter().flatten().flatten() {
        let root = e.path();
        for (f, max) in [("state.json", crate::model::STATE_SCHEMA), ("comp.json", crate::model::COMP_SCHEMA)] {
            if let Some(s) = read_json(&root.join(f)).and_then(|v| v.get("schema").and_then(|x| x.as_u64())) {
                if s > max as u64 {
                    bad.push(format!("{}/{f} (schema {s} > {max})", e.file_name().to_string_lossy()));
                }
            }
        }
    }
    bad
}

/// G34: approvals waiting out their undo window when the service went down were lost (they live
/// in memory and fail safe). Tell the user, once per restart.
pub(crate) fn lost_undo_windows(home: &Path) -> Vec<(String, String)> {
    let mut lost = vec![];
    for e in std::fs::read_dir(home.join("comps")).into_iter().flatten().flatten() {
        let ws = Ws { slug: e.file_name().to_string_lossy().to_string(), root: e.path() };
        let Ok(gs) = ops::gates(&ws) else { continue };
        let evs: Vec<crate::model::Event> = crate::events::read_since(&ws, Utc::now() - chrono::Duration::hours(6));
        for ev in evs.iter().filter(|e| e.kind == "decision_pending") {
            let Some(g) = ev.data["gate"].as_str() else { continue };
            let settled = evs.iter().any(|x| x.ts > ev.ts && matches!(x.kind.as_str(), "decision_via" | "gate_decided" | "decision_lost" | "decision_failed" | "decision_cancelled") && (x.data["gate"].as_str() == Some(g) || x.data["id"].as_str() == Some(g)));
            if !settled && gs.get(g).map(|x| x.status == crate::model::GateStatus::Open).unwrap_or(false) {
                lost.push((ws.slug.clone(), g.to_string()));
                let _ = ops::event(&ws, "decision_lost", json!({"gate": g, "via": ev.data["via"]}));
            }
        }
    }
    lost
}

/// G26/G33: finish interrupted approvals and resume kickoffs nobody drives.
fn recover_kickoffs(home: &Path, resume: bool) -> Vec<String> {
    let mut out = vec![];
    for e in std::fs::read_dir(home.join("comps")).into_iter().flatten().flatten() {
        let ws = Ws { slug: e.file_name().to_string_lossy().to_string(), root: e.path() };
        match crate::kickoff::recover(&ws, resume) {
            Ok(Some(what)) => out.push(format!("{} ({what})", ws.slug)),
            Ok(None) => {}
            Err(err) => log("WARN", Some(&ws.slug), &format!("kickoff recovery: {err:#}")),
        }
    }
    out
}

/// Kickoffs never wait on a Retry press: one stopped by an error retries with backoff (then
/// asks through a gate), one waiting on Kaggle entry re-checks hourly (kickoff::auto_step).
fn kickoff_auto(home: &Path, resume: bool) {
    for e in std::fs::read_dir(home.join("comps")).into_iter().flatten().flatten() {
        let ws = Ws { slug: e.file_name().to_string_lossy().to_string(), root: e.path() };
        match crate::kickoff::auto_step(&ws, resume) {
            Ok(Some(what)) => log("INFO", Some(&ws.slug), &format!("kickoff: {what}")),
            Ok(None) => {}
            Err(err) => log("WARN", Some(&ws.slug), &format!("kickoff auto-retry: {err:#}")),
        }
    }
}

/// G48: one Slack message when a kickoff has waited on you for more than 10 min (per wait).
fn kickoff_waits(home: &Path) {
    for e in std::fs::read_dir(home.join("comps")).into_iter().flatten().flatten() {
        let ws = Ws { slug: e.file_name().to_string_lossy().to_string(), root: e.path() };
        let Ok(Some(st)) = crate::kickoff::load_state(&ws) else { continue };
        let Some(what) = crate::kickoff::waiting_for(&st, crate::kickoff::is_running(&ws.slug)) else { continue };
        if Utc::now() - st.updated < chrono::Duration::minutes(10) {
            continue;
        }
        // The hourly entry re-check and the automatic retries save the state again: one
        // message per entry wait, and per distinct error, not one per re-check.
        let key = match what {
            "entry" => "entry".to_string(),
            "error" => format!("error@{}", crate::streaks::err_key(st.error.as_deref().unwrap_or(""))),
            _ => format!("{what}@{}", st.updated.to_rfc3339()),
        };
        let marker = crate::kickoff::dir(&ws).join("slack_waiting.txt");
        if std::fs::read_to_string(&marker).ok().as_deref() == Some(key.as_str()) {
            continue;
        }
        let _ = std::fs::write(&marker, &key);
        let ask = match what {
            "entry" => format!("join the competition and accept its rules at https://www.kaggle.com/competitions/{}/rules; the harness re-checks every hour by itself (Recheck in the app checks at once)", st.competition),
            "answers" => format!("{} interview question(s) wait for your answers", st.questions.len()),
            "approval" => "the drafted contract waits for your approval".to_string(),
            _ => format!("it stopped with an error and retries by itself (10 min, 30 min, 2 h; then it asks you): {}", st.error.clone().unwrap_or_default()),
        };
        let _ = ops::event(&ws, "kickoff_waiting", json!({"for": what}));
        ops::notify_level(Level::Ping, &format!("hk {}: kickoff waiting for you in the app", ws.slug), &ask);
    }
}

/// Hourly upkeep: retention and the workspace cap for every workspace (G25).
/// Free disk near the harness's download floor: workers' Kaggle outputs (analyses, builds)
/// are refused below it, which looks like failing experiments. Ping the user early, at most
/// every 6 h, while free space is within 3 GB of the floor.
fn disk_watch(home: &std::path::Path) {
    static LAST: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
    let b = crate::limits::load().map(|c| c.local).unwrap_or_default();
    let Some((free, total)) = crate::limits::fs_space(home) else { return };
    let floor = crate::limits::free_floor(&b, total);
    let margin = 3u64 * 1024 * 1024 * 1024;
    if free >= floor.saturating_add(margin) {
        return;
    }
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if last.map(|t| t.elapsed() < Duration::from_secs(6 * 3600)).unwrap_or(false) {
        return;
    }
    *last = Some(std::time::Instant::now());
    let gb = |x: u64| x as f64 / (1024.0 * 1024.0 * 1024.0);
    let msg = format!("{:.1} GB free; downloads are refused below {:.1} GB, so workers' Kaggle outputs fail. Free some disk (build caches, old worktrees).", gb(free), gb(floor));
    log("WARN", None, &format!("disk: {msg}"));
    crate::ops::notify_level(crate::slackfmt::Level::Ping, "hk: disk almost at the harness floor", &msg);
}

async fn upkeep_task(sup: Arc<Supervisor>, mut stop: watch::Receiver<bool>) {
    let mut last_sweep: Option<std::time::Instant> = None;
    let mut last_reap: Option<std::time::Instant> = None;
    loop {
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(60)) => {}
            _ = stop.changed() => return,
        }
        kickoff_waits(&sup.cfg.home);
        kickoff_auto(&sup.cfg.home, !sup.held());
        // Shared compute, independent of any competition's tick (audit #2, #6, #14): release
        // sessions of finished kernels nobody polls, and end Colab jobs whose lanes stopped.
        if last_reap.map(|t| t.elapsed() >= Duration::from_secs(300)).unwrap_or(true) {
            last_reap = Some(std::time::Instant::now());
            let freed = crate::kjobs::reap_sessions().await;
            if !freed.is_empty() {
                log("INFO", None, &format!("session reaper: released {}", freed.join(", ")));
            }
            let ended = crate::colab_job::watchdog().await;
            if !ended.is_empty() {
                log("INFO", None, &format!("colab watchdog: ended {}", ended.join(", ")));
            }
            crate::lanes::colab_sweep_due().await;
            disk_watch(&sup.cfg.home);
        }
        if last_sweep.map(|t| t.elapsed() >= Duration::from_secs(3600)).unwrap_or(true) {
            last_sweep = Some(std::time::Instant::now());
            let home = sup.cfg.home.clone();
            let r = tokio::task::spawn_blocking(move || crate::retention::sweep(&home, std::time::SystemTime::now())).await;
            if let Ok(r) = r {
                if r.any() {
                    log("INFO", None, &format!("retention: {} compressed, {} deleted, {} build dirs, {} claude session files, {:.1} MB freed", r.compressed, r.deleted, r.builds, r.sessions, r.freed as f64 / 1e6));
                }
            }
        }
    }
}

fn config_error(msg: String) -> ! {
    log("ERROR", None, &format!("configuration error: {msg}"));
    eprintln!("hk serve: configuration error: {msg}");
    std::process::exit(EXIT_CONFIG);
}

/// The supervisor in the foreground (the systemd unit runs this).
pub async fn main_cli(hold: bool) -> Result<()> {
    crate::sdnotify::take_env();
    let _ = mono_secs();
    let home = paths::hk_home();
    if let Err(e) = paths::ensure_dir(&home.join("locks")) {
        config_error(format!("{e:#}"));
    }
    crate::logfile::init(&home);
    if let Err(e) = crate::logfile::capture_stdio() {
        eprintln!("log file: stdout not captured: {e}");
    }
    let newer = newer_schema(&home);
    if !newer.is_empty() {
        config_error(format!("written by a newer hk; upgrade this one first: {}", newer.join(", ")));
    }
    let hold = hold || hold_path(&home).exists();
    let _lock = match ServeLock::acquire(&home) {
        Ok(Some(l)) => l,
        Ok(None) => config_error(format!("another supervisor (pid {}) already runs for {}", supervisor_pid_in(&home).unwrap_or(0), home.display())),
        Err(e) => config_error(format!("serve lock: {e:#}")),
    };
    if let Err(e) = crate::limits::load() {
        config_error(format!("limits.json: {e:#}"));
    }
    if let Err(e) = crate::usage::load_cfg() {
        config_error(format!("usage.json: {e:#}"));
    }
    let exe = match crate::engine::pin_hook_exe() {
        Ok(p) => p,
        Err(e) => config_error(format!("{e:#}")),
    };
    log("INFO", None, &format!("hk serve {} build {} (pid {}), instance {}, home {}, hook_exe {}", env!("CARGO_PKG_VERSION"), crate::build_id(), std::process::id(), paths::instance().unwrap_or_else(|| "default".into()), home.display(), exe.display()));
    let stale = stop_stale_scopes().await;
    if !stale.is_empty() {
        log("WARN", None, &format!("stopped {} orphan worker scope(s): {}", stale.len(), stale.join(", ")));
    }
    // Local is light (docs/adaptive-compute.md A2): the one-time, idempotent migration of
    // exact_objective workspaces (verify on Kaggle; bank rows pointed back at their kernels).
    for (slug, notes) in migrate_local_is_light(&home) {
        log("INFO", Some(&slug), &format!("local-is-light migration: {}", notes.join("; ")));
    }
    // The champion carrier: once at serve start, every approved exact_objective workspace
    // (paused ones too: it only uploads existing local champion zips to our private dataset;
    // no kernel, no Claude call). Held: marked only; the first tick after release syncs.
    for ws in carrier_workspaces(&home) {
        match crate::carrier::mark_dirty(&ws, "serve start") {
            Ok(()) if !hold => crate::carrier::kick(&ws),
            Ok(()) => log("INFO", Some(&ws.slug), "champion carrier sync deferred: the supervisor is held"),
            Err(e) => log("WARN", Some(&ws.slug), &format!("champion carrier: {e:#}")),
        }
    }

    let sup = Supervisor::new(SupCfg::real(home.clone()), real_runner(), real_pinger(), Arc::new(SysClock));
    *sup.hook_exe.lock().unwrap() = Some(exe);
    if hold {
        // Start paused: the socket and reads only until `service.release`.
        sup.set_hold(true);
        log("INFO", None, "held (--hold or a saved hold): nothing is dispatched until the app (or `service.release`) starts it");
    }
    // Held: approvals are finished, but no kickoff round (a Claude call) is resumed.
    let resumed = recover_kickoffs(&home, !hold);
    if !resumed.is_empty() {
        log("INFO", None, &format!("kickoffs recovered: {}", resumed.join(", ")));
    }
    let lost = lost_undo_windows(&home);
    for (slug, g) in &lost {
        ops::notify_level(Level::Ping, &format!("hk {slug}: your approval of {g} was lost in a restart"), &format!("The service restarted while {g} waited out its 60 s undo window, so nothing happened. Approve it again if you still want it."));
    }
    // Loop happenings and kickoff pushes reach socket clients through crate::api::bus.
    let scan = discover(&home, Utc::now());
    sup.reconcile(Some(scan.clone()));

    // Doctor (claude pin and login, bwrap, kaggle, gh, python 3.13 when needed).
    let need_py = scan.iter().filter(|(_, a)| **a == Activity::Active).any(|(s, _)| read_json(&home.join("comps").join(s).join("comp.json")).and_then(|c| c.get("scorer").and_then(|v| v.as_str()).map(|x| x == "exact_objective")).unwrap_or(false));
    let checks = crate::doctor::run(&crate::doctor::DoctorEnv::real(home.clone(), need_py)).await;
    for c in &checks {
        log(if c.level == crate::doctor::Lvl::Ok { "INFO" } else { "WARN" }, None, &format!("doctor {}: {:?} {}", c.name, c.level, c.detail));
    }
    let failed: Vec<String> = checks.iter().filter(|c| c.level == crate::doctor::Lvl::Fail).map(|c| format!("{}: {}", c.name, c.detail)).collect();
    if !failed.is_empty() {
        (sup.pinger)("hk: doctor check failed", &format!("The supervisor started, but: {}. The app's Setup screen shows the checks.", failed.join("; ")));
    }
    *sup.doctor.lock().unwrap() = checks;

    let ctl_path = crate::ctl::socket_path();
    let ctl = match crate::ctl::serve(&ctl_path, sup.clone(), crate::ctl::proc_cgroup_reader()).await {
        Ok(h) => h,
        Err(e) => config_error(format!("control socket {}: {e:#}", ctl_path.display())),
    };

    let (stop_tx, stop_rx) = watch::channel(false);
    let tasks = vec![
        tokio::spawn(clock_task(sup.clone(), stop_rx.clone())),
        tokio::spawn(net_task(sup.clone(), stop_rx.clone())),
        tokio::spawn(auth_task(sup.clone(), stop_rx.clone())),
        tokio::spawn(upkeep_task(sup.clone(), stop_rx.clone())),
        // The adaptive controller: parks until a local scope runs (no ticks while idle).
        tokio::spawn(crate::adaptive::task(stop_rx.clone())),
        // Claude usage: a live reading from `claude` (get_usage) when the stored one is stale,
        // the app watches, or pacing holds work (docs: usage.rs refresh_due).
        tokio::spawn({
            let s = sup.clone();
            crate::usage::refresh_loop(move || s.wake_all())
        }),
        tokio::spawn({
            let s = sup.clone();
            crate::wire::timers_all(move || if s.held() { vec![] } else { s.open_slugs() }, stop_rx.clone())
        }),
    ];
    let main = tokio::spawn({
        let s = sup.clone();
        let rx = stop_rx.clone();
        async move { s.run(rx).await }
    });
    let n = sup.running_slugs().len();
    crate::sdnotify::ready(&format!("{n} competition loop(s)"));
    log("INFO", None, &format!("ready: {n} loop(s), control socket {}", ctl_path.display()));

    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let sig = tokio::select! {
        _ = term.recv() => "SIGTERM",
        _ = tokio::signal::ctrl_c() => "SIGINT",
    };
    log("INFO", None, &format!("{sig}: stopping dispatch, interrupting workers"));
    crate::sdnotify::stopping();
    let _ = stop_tx.send(true);
    let aborted = sup.shutdown(Duration::from_secs(60)).await;
    if !aborted.is_empty() {
        log("WARN", None, &format!("aborted mid-tick (reconciled at the next start): {}", aborted.join(", ")));
    }
    main.abort();
    for t in tasks {
        t.abort();
    }
    ctl.abort();
    let _ = std::fs::remove_file(&ctl_path);
    crate::wire::stop_owner();
    // Give the Slack owner a moment to close its socket and drop the lock.
    for _ in 0..30 {
        if !crate::slackrt::owner_here() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let _ = tokio::time::timeout(Duration::from_secs(20), crate::wire::flush()).await;
    log("INFO", None, "stopped");
    Ok(())
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    pub struct FakeClock {
        pub mono: Mutex<Duration>,
        pub wall: Mutex<DateTime<Utc>>,
    }

    impl FakeClock {
        pub fn new() -> Arc<FakeClock> {
            Arc::new(FakeClock { mono: Mutex::new(Duration::from_secs(1000)), wall: Mutex::new(Utc::now()) })
        }
        pub fn advance(&self, awake: Duration, asleep: Duration) {
            *self.mono.lock().unwrap() += awake;
            *self.wall.lock().unwrap() += chrono::Duration::from_std(awake + asleep).unwrap();
        }
    }

    impl Clock for FakeClock {
        fn mono(&self) -> Duration {
            *self.mono.lock().unwrap()
        }
        fn wall(&self) -> DateTime<Utc> {
            *self.wall.lock().unwrap()
        }
    }

    pub fn comp_ws(home: &Path, slug: &str, approved: bool, paused: bool) {
        let root = home.join("comps").join(slug);
        std::fs::create_dir_all(&root).unwrap();
        let comp = crate::model::Comp { slug: slug.into(), competition: "c".into(), approved, ..Default::default() };
        crate::store::save_json(&root.join("comp.json"), &comp).unwrap();
        std::fs::write(root.join("state.json"), json!({"phase": "explore", "next_exp_seq": 1, "paused": paused}).to_string()).unwrap();
    }

    pub fn test_cfg(home: &Path) -> SupCfg {
        SupCfg {
            home: home.to_path_buf(),
            rescan_every: Duration::from_millis(50),
            housekeeping: Duration::from_millis(10),
            backoff: vec![Duration::from_millis(20), Duration::from_millis(40), Duration::from_millis(60)],
            panic_ping_at: 3,
            panic_reset_after: Duration::from_secs(3600),
            stall_after: Duration::from_secs(2 * 3600),
            global_stop: false,
        }
    }

    /// A loop that never calls claude: beats, then waits for stop.
    pub fn idle_runner(started: Arc<AtomicU32>) -> Runner {
        Arc::new(move |_ws: Ws, ctl: LoopCtl| {
            let started = started.clone();
            Box::pin(async move {
                started.fetch_add(1, Ordering::SeqCst);
                let mut stop = ctl.stop.clone().unwrap();
                while !*stop.borrow() {
                    let _ = stop.changed().await;
                }
                Ok(())
            })
        })
    }

    fn pings() -> (Pinger, Arc<Mutex<Vec<String>>>) {
        let v: Arc<Mutex<Vec<String>>> = Default::default();
        let v2 = v.clone();
        (Arc::new(move |t: &str, _b: &str| v2.lock().unwrap().push(t.to_string())), v)
    }

    async fn until(mut f: impl FnMut() -> bool) {
        for _ in 0..300 {
            if f() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("condition not reached");
    }

    #[test]
    fn discovery_classifies_workspaces() {
        let d = tempfile::tempdir().unwrap();
        comp_ws(d.path(), "a", true, false);
        comp_ws(d.path(), "b", true, true);
        comp_ws(d.path(), "c", false, false);
        comp_ws(d.path(), "d", true, false);
        let mut c: Value = serde_json::from_str(&std::fs::read_to_string(d.path().join("comps/d/comp.json")).unwrap()).unwrap();
        c["final_deadline"] = json!("2020-01-01");
        std::fs::write(d.path().join("comps/d/comp.json"), c.to_string()).unwrap();
        std::fs::create_dir_all(d.path().join("comps/e")).unwrap();
        std::fs::write(d.path().join("comps/e/comp.json"), "{not json").unwrap();
        let m = discover(d.path(), Utc::now());
        assert_eq!(m["a"], Activity::Active);
        assert_eq!(m["b"], Activity::Paused);
        assert_eq!(m["c"], Activity::NotApproved);
        assert_eq!(m["d"], Activity::Closed);
        assert!(matches!(m["e"], Activity::Broken(_)));
    }

    #[tokio::test]
    async fn picks_up_and_drops_competitions() {
        let d = tempfile::tempdir().unwrap();
        comp_ws(d.path(), "alpha", true, false);
        comp_ws(d.path(), "beta", true, true);
        let started = Arc::new(AtomicU32::new(0));
        let (p, _) = pings();
        let sup = Supervisor::new(test_cfg(d.path()), idle_runner(started.clone()), p, FakeClock::new());
        let (stop_tx, stop_rx) = watch::channel(false);
        let main = tokio::spawn({
            let s = sup.clone();
            async move { s.run(stop_rx).await }
        });
        until(|| sup.running_slugs() == vec!["alpha".to_string()]).await;
        // Resume beta, approve a new one: picked up at once when poked.
        std::fs::write(d.path().join("comps/beta/state.json"), json!({"phase": "explore", "next_exp_seq": 1, "paused": false}).to_string()).unwrap();
        comp_ws(d.path(), "gamma", true, false);
        sup.poke();
        until(|| sup.running_slugs().len() == 3).await;
        // Pause alpha: its loop is told to stop and is dropped.
        std::fs::write(d.path().join("comps/alpha/state.json"), json!({"phase": "explore", "next_exp_seq": 1, "paused": true}).to_string()).unwrap();
        sup.poke();
        until(|| sup.running_slugs() == vec!["beta".to_string(), "gamma".to_string()]).await;
        assert_eq!(started.load(Ordering::SeqCst), 3);
        // Shutdown stops everything cleanly (no aborts).
        let aborted = sup.shutdown(Duration::from_secs(2)).await;
        assert!(aborted.is_empty(), "{aborted:?}");
        assert!(sup.running_slugs().is_empty());
        let _ = stop_tx.send(true);
        let _ = main.await;
    }

    #[tokio::test]
    async fn panics_are_isolated_restarted_with_backoff_and_ping_on_the_third() {
        let d = tempfile::tempdir().unwrap();
        comp_ws(d.path(), "boom", true, false);
        comp_ws(d.path(), "calm", true, false);
        let calls = Arc::new(AtomicU32::new(0));
        let calm_started = Arc::new(AtomicU32::new(0));
        let c2 = calls.clone();
        let idle = idle_runner(calm_started.clone());
        let runner: Runner = Arc::new(move |ws: Ws, ctl: LoopCtl| {
            if ws.slug == "boom" {
                let n = c2.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move {
                    tokio::task::yield_now().await;
                    if n < 3 {
                        panic!("synthetic panic {n}");
                    }
                    let mut stop = ctl.stop.clone().unwrap();
                    while !*stop.borrow() {
                        let _ = stop.changed().await;
                    }
                    Ok(())
                })
            } else {
                idle(ws, ctl)
            }
        });
        let (p, pinged) = pings();
        let clock = FakeClock::new();
        let sup = Supervisor::new(test_cfg(d.path()), runner, p, clock.clone());
        sup.reconcile(Some(discover(d.path(), Utc::now())));
        // Drive housekeeping by hand; the fake monotonic clock decides when backoff is over.
        for _ in 0..200 {
            tokio::time::sleep(Duration::from_millis(5)).await;
            clock.advance(Duration::from_millis(5), Duration::ZERO);
            sup.reconcile(None);
            if calls.load(Ordering::SeqCst) >= 4 && sup.running_slugs().len() == 2 {
                break;
            }
        }
        assert_eq!(calls.load(Ordering::SeqCst), 4, "three panics, then a healthy 4th start");
        assert_eq!(sup.running_slugs(), vec!["boom".to_string(), "calm".to_string()]);
        // The calm loop was never disturbed.
        assert_eq!(calm_started.load(Ordering::SeqCst), 1);
        let st = sup.status();
        let boom = st["loops"].as_array().unwrap().iter().find(|l| l["slug"] == "boom").unwrap().clone();
        assert_eq!(boom["panics"], 3);
        assert!(boom["last_error"].as_str().unwrap().contains("synthetic panic 2"));
        assert_eq!(pinged.lock().unwrap().clone(), vec!["hk boom: loop crashed 3 times".to_string()]);
        sup.shutdown(Duration::from_secs(1)).await;
    }

    #[tokio::test]
    async fn backoff_holds_restarts_until_due() {
        let d = tempfile::tempdir().unwrap();
        comp_ws(d.path(), "x", true, false);
        let calls = Arc::new(AtomicU32::new(0));
        let c2 = calls.clone();
        let runner: Runner = Arc::new(move |_ws, _ctl| {
            c2.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move { panic!("always") })
        });
        let (p, _) = pings();
        let clock = FakeClock::new();
        let mut cfg = test_cfg(d.path());
        cfg.backoff = vec![Duration::from_secs(10), Duration::from_secs(60)];
        let sup = Supervisor::new(cfg, runner, p, clock.clone());
        sup.reconcile(Some(discover(d.path(), Utc::now())));
        until(|| {
            sup.reconcile(None);
            sup.status()["loops"][0]["state"] == "backoff"
        })
        .await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        clock.advance(Duration::from_secs(9), Duration::ZERO);
        sup.reconcile(None);
        assert_eq!(calls.load(Ordering::SeqCst), 1, "still in the 10 s backoff");
        clock.advance(Duration::from_secs(2), Duration::ZERO);
        sup.reconcile(None);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        until(|| {
            sup.reconcile(None);
            sup.status()["loops"][0]["restart_in_s"] == 60
        })
        .await;
    }

    #[tokio::test]
    async fn stalls_ping_once_and_never_count_sleep() {
        let d = tempfile::tempdir().unwrap();
        comp_ws(d.path(), "s", true, false);
        let (p, pinged) = pings();
        let clock = FakeClock::new();
        let sup = Supervisor::new(test_cfg(d.path()), idle_runner(Default::default()), p, clock.clone());
        sup.reconcile(Some(discover(d.path(), Utc::now())));
        // Ten hours asleep: no stall.
        clock.advance(Duration::from_secs(60), Duration::from_secs(10 * 3600));
        sup.check_stalls();
        assert!(pinged.lock().unwrap().is_empty());
        // Two hours awake with no activity: one ping, not repeated.
        clock.advance(Duration::from_secs(2 * 3600), Duration::ZERO);
        sup.check_stalls();
        sup.check_stalls();
        assert_eq!(pinged.lock().unwrap().clone(), vec!["hk s: loop stalled".to_string()]);
        sup.shutdown(Duration::from_secs(1)).await;
    }

    #[test]
    fn suspend_detection_with_injected_clocks() {
        let c = FakeClock::new();
        let mut det = SuspendDetector::new(Duration::from_secs(60));
        assert!(det.observe(c.mono(), c.wall()).is_none());
        c.advance(Duration::from_secs(5), Duration::ZERO);
        assert!(det.observe(c.mono(), c.wall()).is_none());
        // 30 s of drift/jitter is not a suspend.
        c.advance(Duration::from_secs(5), Duration::from_secs(30));
        assert!(det.observe(c.mono(), c.wall()).is_none());
        let before = c.wall();
        c.advance(Duration::from_secs(5), Duration::from_secs(3 * 3600));
        let s = det.observe(c.mono(), c.wall()).unwrap();
        assert_eq!(s.secs, 3 * 3600);
        assert_eq!(s.end, c.wall());
        assert_eq!(s.start, before + chrono::Duration::seconds(5));
        assert!(det.observe(c.mono(), c.wall()).is_none());
    }

    #[test]
    fn network_outage_summary_only_after_two_hours() {
        let t0 = Utc::now();
        let mut n = NetWatch::new(Duration::from_secs(2 * 3600));
        assert_eq!(n.observe(true, t0), NetEvent::None);
        assert_eq!(n.observe(false, t0), NetEvent::WentOffline);
        assert_eq!(n.observe(false, t0 + chrono::Duration::minutes(5)), NetEvent::None);
        assert_eq!(n.observe(true, t0 + chrono::Duration::minutes(30)), NetEvent::BackOnline { secs: 1800, summary: false });
        n.observe(false, t0);
        assert_eq!(n.observe(true, t0 + chrono::Duration::hours(3)), NetEvent::BackOnline { secs: 3 * 3600, summary: true });
    }

    #[tokio::test]
    async fn resume_wakes_loops_and_records_the_span() {
        let d = tempfile::tempdir().unwrap();
        comp_ws(d.path(), "w", true, false);
        let woke = Arc::new(AtomicU32::new(0));
        let w2 = woke.clone();
        let runner: Runner = Arc::new(move |_ws, ctl: LoopCtl| {
            let w2 = w2.clone();
            Box::pin(async move {
                let wake = ctl.wake.clone().unwrap();
                let mut stop = ctl.stop.clone().unwrap();
                loop {
                    tokio::select! {
                        _ = wake.notified() => { w2.fetch_add(1, Ordering::SeqCst); }
                        _ = stop.changed() => return Ok(()),
                    }
                }
            })
        });
        let (p, _) = pings();
        let sup = Supervisor::new(test_cfg(d.path()), runner, p, FakeClock::new());
        sup.reconcile(Some(discover(d.path(), Utc::now())));
        tokio::time::sleep(Duration::from_millis(30)).await;
        let t = Utc::now();
        sup.on_resume(&Suspend { start: t - chrono::Duration::hours(1), end: t, secs: 3600 });
        until(|| woke.load(Ordering::SeqCst) == 1).await;
        let ev = std::fs::read_to_string(d.path().join("comps/w/events.jsonl")).unwrap();
        assert!(ev.contains("\"suspended\"") && ev.contains("3600"), "{ev}");
        assert!(d.path().join("suspends.jsonl").exists());
        assert_eq!(sup.status()["suspended"]["secs"], 3600);
        sup.shutdown(Duration::from_secs(1)).await;
    }

    #[test]
    fn serve_lock_is_exclusive() {
        let d = tempfile::tempdir().unwrap();
        let a = ServeLock::acquire(d.path()).unwrap().expect("first");
        assert!(ServeLock::acquire(d.path()).unwrap().is_none(), "second supervisor refused");
        assert_eq!(supervisor_pid_in(d.path()), Some(std::process::id()));
        drop(a);
        assert_eq!(supervisor_pid_in(d.path()), None);
        assert!(ServeLock::acquire(d.path()).unwrap().is_some());
    }

    #[test]
    fn auth_failures_and_orphans() {
        assert_eq!(auth_failure("strategist: Invalid API key · Please run /login"), Some("claude"));
        assert_eq!(auth_failure("kaggle quota: 401 Client Error: Unauthorized for url"), Some("kaggle"));
        assert_eq!(auth_failure("cannot read kaggle.json"), Some("kaggle"));
        assert_eq!(auth_failure("kaggle push rejected: 500 server error"), None);
        assert!(is_orphan(&["systemd".into()]));
        assert!(!is_orphan(&["systemd".into(), "hk".into()]));
        assert!(is_orphan(&[]));
    }

    #[tokio::test]
    async fn auth_pause_pauses_and_records() {
        let d = tempfile::tempdir().unwrap();
        comp_ws(d.path(), "k", true, false);
        let ws = Ws { slug: "k".into(), root: d.path().join("comps/k") };
        auth_pause(&ws, "kaggle", "401 Unauthorized").unwrap();
        assert_eq!(discover(d.path(), Utc::now())["k"], Activity::Paused);
        assert_eq!(load_auth_paused(d.path())["k"], "kaggle");
    }

    #[tokio::test]
    async fn loop_tag_and_beat_are_task_local() {
        let b = Arc::new(AtomicI64::new(-5));
        let t = Arc::new(LoopTag { slug: "tt".into(), beat: b.clone() });
        assert_eq!(tag(), "");
        TAG.scope(t, async {
            assert_eq!(tag(), "[tt] ");
            beat();
        })
        .await;
        assert!(b.load(Ordering::SeqCst) >= 0);
        beat(); // outside a loop: no-op
    }
}
