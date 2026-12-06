//! Colab job runner (docs/colab.md): one experiment kernel on a Colab VM, driven tick by tick.
//!
//! A job is a file `<hk_home>/colab/jobs/<session>.json`, written (with its CU reservation)
//! under a global lock BEFORE `colab new`, so a VM can never exist without the harness knowing
//! its name. Phases advance one step per tick, every CLI call has a hard timeout and a closed
//! stdin, and nothing waits inside the tick:
//!
//!   Reserved → (colab new) Assigned → (upload + launch) Launched → (poll … done) → collect →
//!   (colab stop) Stopped | Failed
//!
//! The sweep stops any `hk-*` session whose job is missing or finished; sessions the harness
//! didn't name (the user's own, shown as "?") are never touched.

use crate::colab::{self, ColabCfg, LedgerKind, LedgerRec, Machine};
use anyhow::{bail, Context, Result};
use chrono::{DateTime, Duration as CDuration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const KREF_PREFIX: &str = "colab:";
pub const BOOTSTRAP: &str = include_str!("../../../kit/colab_bootstrap.py");
pub const RELEASE: &str = include_str!("../../../kit/colab_release.py");
/// DNS fallback for *.colab.dev (some routers refuse it), loaded into every CLI process.
pub const DNS_SHIM: &str = include_str!("../../../kit/colab_dns/sitecustomize.py");

/// The directory holding the DNS shim as `sitecustomize.py` (PYTHONPATH of CLI processes).
fn dns_dir() -> Result<PathBuf> {
    let d = dir().join("dns");
    crate::paths::ensure_dir(&d)?;
    let p = d.join("sitecustomize.py");
    if std::fs::read_to_string(&p).ok().as_deref() != Some(DNS_SHIM) {
        std::fs::write(&p, DNS_SHIM)?;
    }
    Ok(d)
}
/// `colab new` may take minutes: the CLI's own request timeout, and our kill deadline after it.
pub const NEW_REQUEST_TIMEOUT_S: u64 = 240;
pub const NEW_DEADLINE_MIN: i64 = 15;
/// Upload + launch after assign; past this the VM is stopped.
pub const SETUP_DEADLINE_MIN: i64 = 20;
pub const POLL: &str = include_str!("../../../kit/colab_poll.py");
/// Where job files go on the VM (Jupyter contents API path, relative to the server root).
pub const REMOTE_DIR: &str = "/content/hk";
/// Grace past the job's timeout before the watchdog stops the VM (bootstrap + downloads).
pub const GRACE_MIN: i64 = 30;
/// Log tail fetched at the end (the HK_RESULT line is the last line the kit prints).
pub const LOG_TAIL: usize = 200_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Reserved,
    /// `colab new` runs as a detached process (it can take minutes); ticks check its exit file.
    Assigning,
    Assigned,
    Launched,
    Stopped,
    Failed,
}

impl Phase {
    pub fn active(self) -> bool {
        matches!(self, Phase::Reserved | Phase::Assigning | Phase::Assigned | Phase::Launched)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Job {
    pub session: String,
    pub slug: String,
    pub exp: String,
    pub mode: String,
    pub machine: Machine,
    pub phase: Phase,
    pub reserve_cu: f64,
    pub rate: f64,
    pub timeout_s: u64,
    pub created: DateTime<Utc>,
    #[serde(default)]
    pub assigned_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub ended_at: Option<DateTime<Utc>>,
    /// Kaggle sources the VM downloads (a Kaggle kernel would have them attached).
    #[serde(default)]
    pub competition: Option<String>,
    #[serde(default)]
    pub datasets: Vec<String>,
    #[serde(default)]
    pub kernels: Vec<String>,
    #[serde(default)]
    pub pip: Vec<String>,
    /// Output files to fetch (each under the local download cap).
    #[serde(default)]
    pub allow: Vec<String>,
    #[serde(default)]
    pub error: Option<String>,
    /// A failure worth trying again later (no capacity), not a verdict on the code.
    #[serde(default)]
    pub retryable: bool,
    #[serde(default)]
    pub settled: bool,
    #[serde(default)]
    pub last_poll: Option<Value>,
    #[serde(default)]
    pub new_started: Option<DateTime<Utc>>,
    /// Endpoints of unnamed sessions just before `colab new` (to spot an orphaned assign).
    #[serde(default)]
    pub unknown_before: Vec<String>,
    /// Collect rounds that left an allowed output unfetched (the VM stays up until all are
    /// fetched or COLLECT_TRIES rounds failed).
    #[serde(default)]
    pub collect_tries: u32,
}

/// What the lane sees.
#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Running(String),
    /// Finished: (ok exit, log text, downloaded files dir, elapsed seconds).
    Done { exit: Option<i32>, error: Option<String>, log: String, elapsed_s: f64 },
    Failed { error: String, retryable: bool },
}

pub fn dir() -> PathBuf {
    dir_in(&crate::paths::hk_home())
}
pub fn dir_in(home: &Path) -> PathBuf {
    home.join("colab")
}
fn jobs_dir() -> PathBuf {
    dir().join("jobs")
}
pub fn job_path(session: &str) -> PathBuf {
    jobs_dir().join(format!("{session}.json"))
}
fn work_dir(session: &str) -> PathBuf {
    jobs_dir().join(session)
}
pub fn blocked_path() -> PathBuf {
    blocked_path_in(&crate::paths::hk_home())
}
pub fn blocked_path_in(home: &Path) -> PathBuf {
    dir_in(home).join("blocked.json")
}

pub fn load(session: &str) -> Result<Job> {
    crate::store::load_json(&job_path(session))
}
pub fn save(j: &Job) -> Result<()> {
    crate::paths::ensure_dir(&jobs_dir())?;
    crate::store::save_json(&job_path(&j.session), j)
}
pub fn all() -> Vec<Job> {
    all_in(&crate::paths::hk_home())
}
pub fn all_in(home: &Path) -> Vec<Job> {
    let Ok(rd) = std::fs::read_dir(dir_in(home).join("jobs")) else { return vec![] };
    rd.flatten().filter(|e| e.path().extension().and_then(|x| x.to_str()) == Some("json")).filter_map(|e| crate::store::load_json::<Job>(&e.path()).ok()).collect()
}

/// Exclusive lock over the whole Colab lane (reservations and the sweep), across processes.
struct Lock(std::fs::File);
impl Lock {
    fn take() -> Result<Lock> {
        crate::paths::ensure_dir(&dir())?;
        let f = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(dir().join(".lock"))?;
        f.lock().context("lock the Colab lane")?;
        Ok(Lock(f))
    }
}
impl Drop for Lock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

// ---------------------------------------------------------------- the CLI

pub struct Out {
    pub ok: bool,
    pub stdout: String,
    pub stderr: String,
}

const ALLOWED: &[&str] = &["new", "upload", "exec", "download", "stop", "sessions", "status", "usage", "version"];

pub fn bin() -> PathBuf {
    if let Ok(b) = std::env::var("HK_COLAB_BIN") {
        if !b.is_empty() {
            return PathBuf::from(b);
        }
    }
    let home = std::env::var("HOME").map(PathBuf::from).unwrap_or_default();
    let p = home.join(".local/bin/colab");
    if p.exists() {
        p
    } else {
        PathBuf::from("colab")
    }
}

/// Run one allow-listed `colab` subcommand against the harness's own session store, with no
/// stdin (a missing login can't block on a prompt), no assign retries and a hard timeout.
pub async fn cli(args: &[&str], timeout: Duration) -> Result<Out> {
    let sub = args.first().copied().unwrap_or("");
    if !ALLOWED.contains(&sub) {
        bail!("colab {sub} is not allowed");
    }
    if args.iter().any(|a| *a == "--keep") {
        bail!("colab --keep is not allowed");
    }
    crate::paths::ensure_dir(&dir())?;
    let mut cmd = tokio::process::Command::new(bin());
    cmd.arg("--config").arg(dir().join("sessions.json")).args(args);
    cmd.env("COLAB_CLI_ASSIGN_RETRIES", "0").env("COLAB_CLI_REQUEST_TIMEOUT", "60").env("PYTHONPATH", dns_dir()?);
    cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).kill_on_drop(true);
    let child = cmd.spawn().with_context(|| format!("run {} (is google-colab-cli installed?)", bin().display()))?;
    let o = match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(r) => r?,
        Err(_) => bail!("colab {sub} timed out after {}s", timeout.as_secs()),
    };
    Ok(Out { ok: o.status.success(), stdout: String::from_utf8_lossy(&o.stdout).into(), stderr: String::from_utf8_lossy(&o.stderr).into() })
}

/// The `HKCOLAB {json}` sentinel line of an exec's output. Pure.
pub fn sentinel(text: &str) -> Option<Value> {
    text.lines().rev().find_map(|l| l.trim().strip_prefix("HKCOLAB ").and_then(|j| serde_json::from_str(j).ok()))
}

pub async fn usage() -> Result<colab::Usage> {
    let o = cli(&["usage"], Duration::from_secs(60)).await?;
    colab::parse_usage(&o.stdout).with_context(|| format!("unreadable `colab usage`: {}", crate::store::tail(&format!("{}{}", o.stdout, o.stderr), 300)))
}

pub async fn sessions() -> Result<Vec<colab::SessionLine>> {
    let o = cli(&["sessions"], Duration::from_secs(60)).await?;
    if !o.ok {
        bail!("colab sessions failed: {}", crate::store::tail(&o.stderr, 300));
    }
    Ok(colab::parse_sessions(&o.stdout))
}

async fn exec_file(session: &str, path: &Path, timeout: Duration) -> Result<Out> {
    let p = path.to_string_lossy().to_string();
    cli(&["exec", "-s", session, "-f", &p], timeout).await
}

/// How a failed `colab new` reads: (retryable, reason). Pure.
pub fn classify_new(stderr: &str, stdout: &str) -> (bool, String) {
    let t = format!("{stdout}\n{stderr}");
    let l = t.to_lowercase();
    let why = crate::store::tail(t.trim(), 400);
    if l.contains("rejected accelerator") || l.contains("not eligible") || l.contains("invalid") && l.contains("accelerator") {
        (false, format!("Colab refused this accelerator for the account: {why}"))
    } else if l.contains("allocation refused") || l.contains("unavailable") || l.contains("503") || l.contains("quota") || l.contains("too many") {
        (true, format!("Colab has no capacity now: {why}"))
    } else {
        (true, format!("colab new failed: {why}"))
    }
}

// ---------------------------------------------------------------- start (reserve)

pub struct StartReq<'a> {
    pub slug: &'a str,
    pub exp: &'a str,
    pub mode: &'a str,
    pub machine: Machine,
    pub code: &'a str,
    pub timeout_s: u64,
    pub competition: Option<String>,
    pub datasets: Vec<String>,
    pub kernels: Vec<String>,
    pub allow: Vec<String>,
}

/// Admission + reservation (global lock): Ok(session) or Err(reason) when it can't start now.
pub async fn reserve(req: StartReq<'_>) -> Result<std::result::Result<String, String>> {
    colab::validate(&req.machine)?;
    let cfg = colab::load_cfg();
    if blocked_path().exists() && !unblock_if_gone().await {
        return Ok(Err(format!("the Colab lane is blocked: {}", std::fs::read_to_string(blocked_path()).unwrap_or_default().trim())));
    }
    // The balance read is outside the lock (a network call); the check-and-take is inside.
    let balance = match usage().await {
        Ok(u) => Some(u.balance),
        Err(e) => {
            println!("colab usage: {e:#}");
            None
        }
    };
    let _l = Lock::take()?;
    let now = Utc::now();
    let rate = colab::rate_for(&cfg, &req.machine.key(), &Default::default());
    let hours = req.timeout_s as f64 / 3600.0 + GRACE_MIN as f64 / 60.0;
    let reserve_cu = colab::reservation(hours, rate);
    let act: Vec<Job> = all().into_iter().filter(|j| j.phase.active()).collect();
    let running = (act.len(), act.iter().filter(|j| j.machine.accel != "NONE").count());
    let used = colab::month_used(&colab::load_ledger(), now);
    if let Some(why) = colab::admit(&cfg, used, reserve_cu, balance, running, req.machine.accel != "NONE", colab::month_share(now)) {
        return Ok(Err(why));
    }
    let session = colab::session_name(req.slug, &format!("{}-{}", req.exp, req.mode));
    let wd = work_dir(&session);
    crate::paths::ensure_dir(&wd)?;
    std::fs::write(wd.join("main.py"), req.code)?;
    let job = Job {
        session: session.clone(),
        slug: req.slug.into(),
        exp: req.exp.into(),
        mode: req.mode.into(),
        machine: req.machine.clone(),
        phase: Phase::Reserved,
        reserve_cu,
        rate,
        timeout_s: req.timeout_s,
        created: now,
        assigned_at: None,
        ended_at: None,
        competition: req.competition,
        datasets: req.datasets,
        kernels: req.kernels,
        pip: vec!["catboost".into(), "optuna".into()],
        allow: req.allow,
        error: None,
        retryable: false,
        settled: false,
        last_poll: None,
        new_started: None,
        unknown_before: vec![],
        collect_tries: 0,
    };
    save(&job)?;
    colab::record(&LedgerRec { ts: now, kind: LedgerKind::Reserve, comp: req.slug.into(), exp: req.exp.into(), session: session.clone(), machine: req.machine.key(), cu: reserve_cu, hours: Some(hours), note: None })?;
    Ok(Ok(session))
}

/// An event in the job's workspace (best effort; the global log always gets a line).
fn event(slug: &str, kind: &str, data: Value) {
    println!("colab: {kind} {data}");
    if let Ok(ws) = crate::paths::Ws::open(slug) {
        let _ = crate::ops::event(&ws, kind, data);
    }
}

fn settle(j: &mut Job, note: &str) -> Result<()> {
    if j.settled {
        return Ok(());
    }
    let end = j.ended_at.unwrap_or_else(Utc::now);
    let (kind, cu, hours) = match j.assigned_at {
        Some(a) => {
            let h = ((end - a).num_seconds().max(0) as f64 / 3600.0).max(1.0 / 60.0);
            (LedgerKind::Settle, (h * j.rate * 100.0).ceil() / 100.0, Some(h))
        }
        None => (LedgerKind::Cancel, 0.0, None),
    };
    colab::record(&LedgerRec { ts: Utc::now(), kind, comp: j.slug.clone(), exp: j.exp.clone(), session: j.session.clone(), machine: j.machine.key(), cu, hours, note: Some(note.into()) })?;
    j.settled = true;
    Ok(())
}

async fn stop_vm(session: &str) {
    // "already gone" exits 1: either way nothing is left running under this name.
    let _ = cli(&["stop", "-s", session], Duration::from_secs(120)).await;
}

/// Its experiment was stopped by the user: stop the VM and settle the job (no retry).
pub async fn cancel(session: &str, why: &str) {
    stop_vm(session).await;
    let Ok(mut j) = load(session) else { return };
    if !j.phase.active() {
        return;
    }
    j.ended_at = Some(Utc::now());
    if fail(&mut j, why.to_string(), false).is_ok() {
        event(&j.slug, "colab_cancelled", json!({"session": j.session, "exp": j.exp, "why": why}));
    }
}

fn fail(j: &mut Job, error: String, retryable: bool) -> Result<State> {
    j.phase = Phase::Failed;
    j.error = Some(error.clone());
    j.retryable = retryable;
    j.ended_at.get_or_insert_with(Utc::now);
    settle(j, &error)?;
    save(j)?;
    Ok(State::Failed { error, retryable })
}

/// The lane was blocked by a stray VM: unblock once none of the VMs it named is listed any more
/// (you stopped it, or Colab reclaimed it). Re-checked at most every 10 min.
async fn unblock_if_gone() -> bool {
    let Ok(b) = crate::store::load_json::<Value>(&blocked_path()) else { return false };
    let ts = b["ts"].as_str().and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok()).map(|t| t.with_timezone(&Utc));
    let checked = b["checked"].as_str().and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok()).map(|t| t.with_timezone(&Utc));
    if checked.or(ts).map(|t| Utc::now() - t < CDuration::minutes(10)).unwrap_or(false) {
        return false;
    }
    let Ok(listed) = sessions().await else { return false };
    let left: Vec<String> = b["left"].as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default();
    if stray_gone(&left, &unknowns(&listed)) {
        let _ = std::fs::remove_file(blocked_path());
        crate::ops::notify("hk: Colab lane unblocked", "The stray Colab VM is gone, so the Colab lane runs again.");
        return true;
    }
    let mut b = b;
    b["checked"] = json!(Utc::now());
    let _ = crate::store::save_json(&blocked_path(), &b);
    false
}

/// None of the stray VMs is listed now. An old block without the list waits for every unnamed
/// VM to be gone. Pure.
pub fn stray_gone(left: &[String], unknown_now: &[String]) -> bool {
    if left.is_empty() {
        return unknown_now.is_empty();
    }
    !left.iter().any(|e| unknown_now.contains(e))
}

fn unknowns(s: &[colab::SessionLine]) -> Vec<String> {
    let mut v: Vec<String> = s.iter().filter(|x| !colab::is_ours(&x.name)).map(|x| x.endpoint.clone()).collect();
    v.sort();
    v
}

// ---------------------------------------------------------------- advance (one step per tick)

/// Move the job one step. `out_dir` receives the downloaded output files.
pub async fn advance(session: &str, out_dir: &Path) -> Result<State> {
    let mut j = load(session)?;
    match j.phase {
        Phase::Stopped => Ok(done_state(&j, out_dir)),
        Phase::Failed => Ok(State::Failed { error: j.error.clone().unwrap_or_default(), retryable: j.retryable }),
        Phase::Reserved => {
            j.unknown_before = sessions().await.map(|s| unknowns(&s)).unwrap_or_default();
            spawn_new(&j)?;
            j.phase = Phase::Assigning;
            j.new_started = Some(Utc::now());
            save(&j)?;
            Ok(State::Running(format!("asking Colab for a {} VM", j.machine.key())))
        }
        Phase::Assigning => {
            let wd = work_dir(&j.session);
            let rc = std::fs::read_to_string(wd.join("new.rc")).ok().and_then(|t| t.trim().parse::<i32>().ok());
            let started = j.new_started.unwrap_or(j.created);
            if rc.is_none() && Utc::now() - started < CDuration::minutes(NEW_DEADLINE_MIN) {
                return Ok(State::Running(format!("waiting for Colab to assign a {} VM", j.machine.key())));
            }
            let log = std::fs::read_to_string(wd.join("new.log")).unwrap_or_default();
            let listed = sessions().await.ok();
            let ours_up = listed.as_ref().map(|l| l.iter().any(|x| x.name == j.session)).unwrap_or(false);
            if rc == Some(0) || ours_up {
                j.phase = Phase::Assigned;
                j.assigned_at = Some(Utc::now());
                save(&j)?;
                event(&j.slug, "colab_start", json!({"session": j.session, "exp": j.exp, "machine": j.machine.key(), "reserve_cu": j.reserve_cu}));
                return Ok(State::Running("VM assigned".into()));
            }
            // Failed (or never finished). A VM assigned without local state bills and can't be
            // stopped by name: one that appeared on our hardware during our `new` is released.
            let after = listed.map(|s| unknowns(&s)).unwrap_or_default();
            let fresh: Vec<String> = after.into_iter().filter(|e| !j.unknown_before.contains(e)).collect();
            if !fresh.is_empty() {
                j.assigned_at = Some(started);
                j.ended_at = Some(Utc::now());
                let mine: Vec<&String> = fresh.iter().filter(|e| endpoint_matches(e, &j.machine)).collect();
                let mut released = vec![];
                for e in &mine {
                    if release_endpoint(e).await.is_ok() {
                        released.push(e.to_string());
                    }
                }
                let left: Vec<&String> = fresh.iter().filter(|e| !released.contains(e)).collect();
                if !left.is_empty() {
                    let msg = format!("a Colab VM ({}) appeared without a harness name during `colab new` for {} and could not be released; stop it in Colab (it may be billing). The Colab lane waits until that VM is gone and then unblocks by itself.", left.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", "), j.session);
                    crate::store::save_json(&blocked_path(), &json!({"why": msg, "ts": Utc::now(), "left": left}))?;
                    crate::ops::notify("hk: Colab VM needs your attention", &msg);
                } else {
                    crate::ops::notify("hk: Colab VM released", &format!("`colab new` for {} failed but Colab had assigned a VM ({}); the harness released it.", j.session, released.join(", ")));
                }
                event(&j.slug, "colab_orphan_released", json!({"session": j.session, "released": released, "left": left}));
            }
            let (retryable, why) = if rc.is_none() { (true, format!("colab new did not finish in {NEW_DEADLINE_MIN} min")) } else { classify_new(&log, "") };
            fail(&mut j, why, retryable)
        }
        Phase::Assigned => {
            // Setup (upload + launch) that can't finish (e.g. the runtime host doesn't resolve)
            // must not leave a VM billing: stop it after SETUP_DEADLINE_MIN.
            if j.assigned_at.map(|a| Utc::now() - a > CDuration::minutes(SETUP_DEADLINE_MIN)).unwrap_or(false) {
                stop_vm(&j.session).await;
                j.ended_at = Some(Utc::now());
                let why = format!("setup did not finish in {SETUP_DEADLINE_MIN} min (last error: {}); the VM was stopped", j.error.clone().unwrap_or_default());
                return fail(&mut j, why, true);
            }
            let wd = work_dir(&j.session);
            std::fs::write(wd.join("bootstrap.py"), BOOTSTRAP)?;
            std::fs::write(wd.join("job.json"), serde_json::to_string(&json!({"competition": j.competition, "datasets": j.datasets, "kernels": j.kernels, "timeout_s": j.timeout_s, "pip": j.pip}))?)?;
            let mkdir = wd.join("mkdir.py");
            std::fs::write(&mkdir, format!("import os\nos.makedirs({REMOTE_DIR:?}, exist_ok=True)\nprint('HKCOLAB {{\"ok\": true}}')\n"))?;
            let o = exec_file(&j.session, &mkdir, Duration::from_secs(120)).await?;
            if sentinel(&o.stdout).is_none() {
                return gone_or_running(&mut j, out_dir, &format!("prepare failed: {}", crate::store::tail(&format!("{}{}", o.stdout, o.stderr), 300))).await;
            }
            let token = kaggle_token();
            let mut files: Vec<(PathBuf, String)> = vec![(wd.join("main.py"), "main.py".into()), (wd.join("bootstrap.py"), "bootstrap.py".into()), (wd.join("job.json"), "job.json".into())];
            if let Some(t) = &token {
                files.push((t.clone(), "kaggle.json".into()));
            }
            for (local, name) in files {
                let l = local.to_string_lossy().to_string();
                let remote = format!("{REMOTE_DIR}/{name}");
                let o = cli(&["upload", "-s", &j.session, &l, &remote], Duration::from_secs(180)).await?;
                if !o.ok {
                    return gone_or_running(&mut j, out_dir, &format!("upload {name} failed: {}", crate::store::tail(&o.stdout, 300))).await;
                }
            }
            let launch = wd.join("launch.py");
            std::fs::write(&launch, format!(
                "import subprocess, pathlib\nsubprocess.Popen('setsid nohup python3 {d}/bootstrap.py </dev/null >{d}/boot.log 2>&1 &', shell=True)\npathlib.Path({d:?} + '/launched').write_text('1')\nprint('HKCOLAB {{\"launched\": true}}')\n",
                d = REMOTE_DIR
            ))?;
            let o = exec_file(&j.session, &launch, Duration::from_secs(120)).await?;
            if sentinel(&o.stdout).is_none() {
                return gone_or_running(&mut j, out_dir, &format!("launch failed: {}", crate::store::tail(&format!("{}{}", o.stdout, o.stderr), 300))).await;
            }
            j.phase = Phase::Launched;
            save(&j)?;
            Ok(State::Running("job launched".into()))
        }
        Phase::Launched => {
            let now = Utc::now();
            let started = j.assigned_at.unwrap_or(j.created);
            let elapsed_h = (now - started).num_seconds() as f64 / 3600.0;
            let past = now - started > CDuration::seconds(j.timeout_s as i64) + CDuration::minutes(GRACE_MIN) || elapsed_h * j.rate > j.reserve_cu;
            // Finished, with outputs still being fetched: one last round, then the VM stops.
            if past && j.collect_tries > 0 {
                if let Some(st) = j.last_poll.clone().filter(|p| !p["done"].is_null()) {
                    return collect(&mut j, &st, out_dir, true).await;
                }
            }
            if past {
                stop_vm(&j.session).await;
                j.ended_at = Some(now);
                let why = format!("watchdog: past the time or CU reservation ({elapsed_h:.2} h, {:.2} of {:.2} CU); the VM was stopped", elapsed_h * j.rate, j.reserve_cu);
                return fail(&mut j, why, false);
            }
            let poll = work_dir(&j.session).join("poll.py");
            std::fs::write(&poll, POLL)?;
            let o = exec_file(&j.session, &poll, Duration::from_secs(90)).await;
            let st = o.as_ref().ok().and_then(|o| sentinel(&o.stdout));
            let Some(st) = st else {
                let why = match o {
                    Ok(o) => crate::store::tail(&format!("{}{}", o.stdout, o.stderr), 300),
                    Err(e) => format!("{e:#}"),
                };
                return gone_or_running(&mut j, out_dir, &format!("poll failed: {why}")).await;
            };
            j.last_poll = Some(st.clone());
            save(&j)?;
            if st["done"].is_null() {
                return Ok(State::Running(format!("running on Colab {} ({elapsed_h:.2} h)", j.machine.key())));
            }
            collect(&mut j, &st, out_dir, false).await
        }
    }
}

/// Start `colab new` detached: its output and exit code land in files the next ticks read, so
/// a slow assign never holds the loop and a harness restart can't kill it mid-assign.
fn spawn_new(j: &Job) -> Result<()> {
    let wd = work_dir(&j.session);
    crate::paths::ensure_dir(&wd)?;
    let _ = std::fs::remove_file(wd.join("new.rc"));
    let mut args: Vec<String> = vec!["--config".into(), dir().join("sessions.json").to_string_lossy().into(), "new".into(), "-s".into(), j.session.clone()];
    args.extend(j.machine.flags());
    let quoted: Vec<String> = std::iter::once(bin().to_string_lossy().to_string()).chain(args).map(|a| shell_quote(&a)).collect();
    let line = format!("{} >{} 2>&1; echo $? >{}", quoted.join(" "), shell_quote(&wd.join("new.log").to_string_lossy()), shell_quote(&wd.join("new.rc").to_string_lossy()));
    std::process::Command::new("setsid")
        .args(["sh", "-c", &line])
        .env("COLAB_CLI_ASSIGN_RETRIES", "0")
        .env("COLAB_CLI_REQUEST_TIMEOUT", NEW_REQUEST_TIMEOUT_S.to_string())
        .env("PYTHONPATH", dns_dir()?)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .context("start colab new")?;
    Ok(())
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Does an unnamed session's endpoint look like the machine we asked for? ("tpu-v5e1-…",
/// "m-hm-…" for a high-RAM CPU.) Pure.
pub fn endpoint_matches(endpoint: &str, m: &Machine) -> bool {
    let e = endpoint.to_lowercase();
    if m.accel == "NONE" {
        return e.starts_with("m-") && (e.starts_with("m-hm-") == m.high_mem);
    }
    e.contains(&m.accel.to_lowercase())
}

/// Release a VM by endpoint with the CLI's own client (no name needed).
pub async fn release_endpoint(endpoint: &str) -> Result<()> {
    let colab = std::fs::canonicalize(bin()).unwrap_or_else(|_| bin());
    let py = colab.parent().map(|d| d.join("python")).filter(|p| p.exists()).context("the colab CLI's python was not found next to it")?;
    let script = dir().join("release.py");
    std::fs::write(&script, RELEASE)?;
    // Through the local limits like every Python spawn (one light network call).
    let mut cmd = crate::limits::job_command_async(crate::limits::JobClass::Hash, &py.to_string_lossy(), &["-I".into(), script.to_string_lossy().into(), endpoint.into()])?;
    cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).kill_on_drop(true);
    let o = tokio::time::timeout(Duration::from_secs(120), cmd.output()).await.context("release timed out")??;
    let out = String::from_utf8_lossy(&o.stdout);
    if !o.status.success() || sentinel(&out).is_none() {
        bail!("release {endpoint} failed: {}", crate::store::tail(&String::from_utf8_lossy(&o.stderr), 300));
    }
    Ok(())
}

/// A failed exec: if our VM is gone (reclaimed), the job failed; otherwise try again next tick.
async fn gone_or_running(j: &mut Job, _out: &Path, why: &str) -> Result<State> {
    match sessions().await {
        Ok(s) if !s.iter().any(|x| x.name == j.session) => {
            j.ended_at = Some(Utc::now());
            fail(j, format!("the Colab VM is gone (reclaimed or stopped): {why}"), true)
        }
        _ => {
            j.error = Some(crate::store::tail(why, 300));
            save(j)?;
            Ok(State::Running(format!("retrying: {why}")))
        }
    }
}

/// Collect rounds with an output left unfetched before the VM is stopped anyway.
pub const COLLECT_TRIES: u32 = 5;

/// After a collect round with `missing` outputs unfetched (round `tries`): stop the VM now?
/// Only with everything fetched, after COLLECT_TRIES rounds, or past the time limit. Pure.
pub fn stop_after_collect(missing: usize, tries: u32, past_deadline: bool) -> bool {
    missing == 0 || tries >= COLLECT_TRIES || past_deadline
}

/// `past_deadline`: past the time limit + grace (the last round: the VM is stopped after it).
async fn collect(j: &mut Job, st: &Value, out_dir: &Path, past_deadline: bool) -> Result<State> {
    crate::paths::ensure_dir(out_dir)?;
    // The log tail through exec (the full log can be large; HK_RESULT is near its end).
    let tailpy = work_dir(&j.session).join("tail.py");
    std::fs::write(&tailpy, format!("import json\ntry:\n    t = open('/kaggle/working/hk.log', errors='replace').read()[-{LOG_TAIL}:]\nexcept Exception as e:\n    t = ''\nprint('HKCOLAB ' + json.dumps({{'log': t}}))\n"))?;
    let log = match exec_file(&j.session, &tailpy, Duration::from_secs(120)).await {
        Ok(o) => sentinel(&o.stdout).and_then(|v| v["log"].as_str().map(String::from)).unwrap_or_default(),
        Err(_) => String::new(),
    };
    std::fs::write(out_dir.join("hk.log"), &log)?;
    let sizes = st["files"].as_object().cloned().unwrap_or_default();
    let mut fetched = vec![];
    let mut missing: Vec<String> = vec![];
    for name in j.allow.iter().chain(std::iter::once(&"hk_env.json".to_string())) {
        let Some(bytes) = sizes.get(name).and_then(|v| v.as_u64()) else { continue };
        let dest = out_dir.join(name);
        // Fetched in an earlier round.
        if std::fs::metadata(&dest).map(|m| m.len() == bytes).unwrap_or(false) {
            fetched.push(name.clone());
            continue;
        }
        if let Some(p) = dest.parent() {
            crate::paths::ensure_dir(p)?;
        }
        if let Err(e) = crate::kjobs::local_download("artifact", Some(bytes), &dest) {
            println!("  {}: {name} not fetched yet: {e:#}", j.exp);
            missing.push(format!("{name}: {e:#}"));
            continue;
        }
        let remote = format!("/kaggle/working/{name}");
        let d = dest.to_string_lossy().to_string();
        match cli(&["download", "-s", &j.session, &remote, &d], Duration::from_secs(600)).await {
            Ok(o) if o.ok => fetched.push(name.clone()),
            Ok(o) => missing.push(format!("{name}: download failed: {}", crate::store::tail(&o.stdout, 200))),
            Err(e) => missing.push(format!("{name}: download failed: {e:#}")),
        }
    }
    if !missing.is_empty() {
        j.collect_tries += 1;
        let why = format!("outputs not fetched (round {} of {COLLECT_TRIES}): {}", j.collect_tries, missing.join("; "));
        if !stop_after_collect(missing.len(), j.collect_tries, past_deadline) {
            // The VM keeps the outputs: try again next tick (within the grace window).
            j.error = Some(crate::store::tail(&why, 600));
            save(j)?;
            return Ok(State::Running(format!("finished; {why}")));
        }
        event(&j.slug, "colab_outputs_lost", json!({"session": j.session, "exp": j.exp, "tries": j.collect_tries, "missing": missing}));
        println!("  {}: stopping the VM with outputs unfetched: {why}", j.exp);
    }
    stop_vm(&j.session).await;
    j.ended_at = Some(Utc::now());
    j.phase = Phase::Stopped;
    let done = &st["done"];
    let lost = (!missing.is_empty()).then(|| format!("outputs not fetched after {} rounds: {}", j.collect_tries, missing.join("; ")));
    j.error = match (done["error"].as_str(), &lost) {
        (Some(e), Some(l)) => Some(format!("{e}; {l}")),
        (Some(e), None) => Some(e.to_string()),
        (None, l) => l.clone(),
    };
    settle(j, &format!("done: exit {:?}; fetched {}{}", done["exit"].as_i64(), fetched.join(", "), lost.as_deref().map(|l| format!("; {l}")).unwrap_or_default()))?;
    save(j)?;
    event(&j.slug, "colab_settle", json!({"session": j.session, "exp": j.exp, "machine": j.machine.key(), "exit": done["exit"], "fetched": fetched}));
    Ok(done_state(j, out_dir))
}

fn done_state(j: &Job, out_dir: &Path) -> State {
    let log = std::fs::read_to_string(out_dir.join("hk.log")).unwrap_or_default();
    let done = j.last_poll.as_ref().map(|p| p["done"].clone()).unwrap_or(Value::Null);
    State::Done { exit: done["exit"].as_i64().map(|x| x as i32), error: j.error.clone(), log, elapsed_s: done["elapsed_s"].as_f64().unwrap_or(0.0) }
}

/// The user's Kaggle token file, if any (uploaded to the VM; never read or logged here).
pub fn kaggle_token() -> Option<PathBuf> {
    let base = std::env::var("KAGGLE_CONFIG_DIR").map(PathBuf::from).unwrap_or_else(|_| std::env::var("HOME").map(|h| PathBuf::from(h).join(".kaggle")).unwrap_or_default());
    let p = base.join("kaggle.json");
    p.exists().then_some(p)
}

// ---------------------------------------------------------------- selftest

const SELFTEST_MAIN: &str = r#"import json, os, time
time.sleep(20)
os.makedirs("/kaggle/working/hk_model", exist_ok=True)
open("/kaggle/working/hk_model/manifest.json", "w").write(json.dumps({"ok": True}))
r = {"ok": True, "uid": os.getuid(),
     "token_gone": not os.path.exists("/content/hk/kaggle.json") and not os.path.exists("/dev/shm/hk"),
     "env_token": "KAGGLE_CONFIG_DIR" in os.environ, "cwd": os.getcwd(),
     "input_dir": os.environ.get("HK_INPUT_DIR")}
print("HK_RESULT " + json.dumps(r), flush=True)
"#;

/// `hk colab selftest`: a 20-second job on a standard CPU VM through every phase (assign,
/// upload, background launch, poll, log tail, download, stop, ledger). Blocks (CLI only).
pub async fn selftest() -> Result<String> {
    let req = StartReq {
        slug: "selftest",
        exp: "selftest",
        mode: "full",
        machine: Machine { accel: "NONE".into(), high_mem: false },
        code: SELFTEST_MAIN,
        timeout_s: 600,
        competition: None,
        datasets: vec![],
        kernels: vec![],
        allow: vec!["hk_model/manifest.json".into()],
    };
    let session = match reserve(req).await? {
        Ok(s) => s,
        Err(why) => bail!("not admitted: {why}"),
    };
    let out = work_dir(&session).join("out");
    let t0 = std::time::Instant::now();
    loop {
        let st = advance(&session, &out).await;
        println!("[{:>4}s] {:?}", t0.elapsed().as_secs(), st.as_ref().map(|s| match s {
            State::Running(w) => w.clone(),
            State::Done { exit, .. } => format!("done (exit {exit:?})"),
            State::Failed { error, .. } => format!("failed: {error}"),
        }));
        match st? {
            State::Running(_) if t0.elapsed() < Duration::from_secs(1500) => tokio::time::sleep(Duration::from_secs(15)).await,
            State::Running(w) => {
                let mut j = load(&session)?;
                stop_vm(&session).await;
                j.ended_at = Some(Utc::now());
                fail(&mut j, format!("selftest gave up: {w}"), false)?;
                bail!("selftest timed out ({w})");
            }
            State::Done { exit, error, log, .. } => {
                let line = log.lines().rev().find(|l| l.starts_with("HK_RESULT ")).map(String::from).unwrap_or_else(|| format!("no HK_RESULT; log tail: {}", crate::store::tail(&log, 800)));
                let j = load(&session)?;
                let manifest = out.join("hk_model/manifest.json").exists();
                return Ok(format!("exit {exit:?}, bootstrap error {error:?}\n{line}\nmanifest downloaded: {manifest}\nphase {:?}, settled {}", j.phase, j.settled));
            }
            State::Failed { error, .. } => bail!("selftest failed: {error}"),
        }
    }
}

// ---------------------------------------------------------------- sweep and status

/// The global Colab watchdog (audit #14), run by the service's upkeep every few minutes, so a
/// job of a paused or closed competition (whose lanes no longer tick) still ends. Its limits sit
/// 15 min past the lane's own watchdog, so an active lane always acts first.
pub async fn watchdog() -> Vec<String> {
    let now = Utc::now();
    let mut ended = vec![];
    for j in all().into_iter().filter(|j| j.phase.active()) {
        let late = CDuration::minutes(15);
        let why = match j.phase {
            Phase::Reserved if now - j.created > CDuration::minutes(30) => Some(("reserved but never started: its lane stopped", true, false)),
            Phase::Assigning if now - j.new_started.unwrap_or(j.created) > CDuration::minutes(NEW_DEADLINE_MIN) + late => Some(("the VM request was never settled: its lane stopped", true, true)),
            Phase::Assigned | Phase::Launched => {
                let started = j.assigned_at.unwrap_or(j.created);
                (now - started > CDuration::seconds(j.timeout_s as i64) + CDuration::minutes(GRACE_MIN) + late).then_some(("global watchdog: past its time limit while its lane was not polling; the VM was stopped", false, true))
            }
            _ => None,
        };
        let Some((why, retryable, stop)) = why else { continue };
        if stop {
            stop_vm(&j.session).await;
        }
        // Re-read: a lane may have moved the job meanwhile.
        let Ok(mut cur) = load(&j.session) else { continue };
        if cur.phase != j.phase {
            continue;
        }
        if stop {
            cur.ended_at = Some(Utc::now());
        }
        if fail(&mut cur, why.to_string(), retryable).is_ok() {
            event(&cur.slug, "colab_watchdog", json!({"session": cur.session, "why": why}));
            ended.push(cur.session.clone());
        }
    }
    ended
}

/// Stop every harness-named session whose job is missing or finished. Never a "?" session.
pub async fn sweep() -> Result<Vec<String>> {
    let listed = sessions().await?;
    let _l = Lock::take()?;
    let jobs: std::collections::BTreeMap<String, Job> = all().into_iter().map(|j| (j.session.clone(), j)).collect();
    let mut stopped = vec![];
    for s in listed.iter().filter(|s| colab::is_ours(&s.name)) {
        let keep = jobs.get(&s.name).map(|j| j.phase.active()).unwrap_or(false);
        if !keep {
            stop_vm(&s.name).await;
            event(jobs.get(&s.name).map(|j| j.slug.as_str()).unwrap_or(""), "colab_orphan_stopped", json!({"session": s.name, "hardware": s.hardware}));
            stopped.push(s.name.clone());
        }
    }
    Ok(stopped)
}

/// `hk colab status`: the month's CU, the balance and the harness VMs.
pub async fn status_text() -> String {
    let cfg: ColabCfg = colab::load_cfg();
    let now = Utc::now();
    let used = colab::month_used(&colab::load_ledger(), now);
    let bal = match usage().await {
        Ok(u) => format!("balance {:.2} CU, account rate {:.2}/h, {} assignment(s)", u.balance, u.rate, u.assignments),
        Err(e) => format!("balance unknown ({e:#})"),
    };
    let mut lines = vec![
        format!("Colab lane: {}", if cfg.enabled { "on" } else { "off" }),
        format!("This month: {used:.2} of {:.0} CU (keeps {:.0} CU for you); {bal}", cfg.monthly_cap_cu, cfg.user_reserve_cu),
    ];
    if blocked_path().exists() {
        lines.push(format!("BLOCKED: {}", std::fs::read_to_string(blocked_path()).unwrap_or_default().trim()));
    }
    for j in all().iter().filter(|j| j.phase.active()) {
        lines.push(format!("  {} {:?} {} {} (reserved {:.2} CU)", j.session, j.phase, j.exp, j.machine.key(), j.reserve_cu));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lane_unblocks_once_the_stray_vm_is_gone() {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(!stray_gone(&v(&["ep-1"]), &v(&["ep-1", "ep-2"])));
        assert!(stray_gone(&v(&["ep-1"]), &v(&["ep-2"])), "another unnamed VM is not ours to wait for");
        assert!(!stray_gone(&[], &v(&["ep-2"])), "an old block without the list waits for every unnamed VM");
        assert!(stray_gone(&[], &[]));
    }

    /// A fake `colab` (google-colab-cli's surface as the harness uses it), state in files.
    fn fake_colab(d: &Path) -> PathBuf {
        let st = d.join("st");
        std::fs::create_dir_all(st.join("s")).unwrap();
        std::fs::write(st.join("unknown"), "m-hm-users-own\n").unwrap();
        let script = d.join("colab");
        std::fs::write(&script, format!(r##"#!/bin/sh
F={st}
shift 2  # --config PATH
echo "$*" >> "$F/calls"
sub="$1"; shift
name=""; [ "$1" = "-s" ] && name="$2"
case "$sub" in
usage) printf 'Current balance: 150.00 compute units\nUsage rate: 0.34/hr\nActive assignments: 1\n' ;;
sessions)
  for u in $(cat "$F/unknown"); do echo "[?] $u | Hardware: CPU | Shape: High-RAM | Variant: DEFAULT"; done
  for s in $(ls "$F/s"); do echo "[$s] ep-$s | Hardware: CPU | Shape: Standard | Variant: DEFAULT"; done ;;
new) touch "$F/s/$name"; echo "[colab] Session READY." ;;
stop) rm -f "$F/s/$name"; echo "[colab] stopped" ;;
upload) echo "[colab] Uploaded '$3' to '$4'"; if [ "$(basename $4)" = kaggle.json ]; then touch "$F/token_uploaded"; fi ;;
download) mkdir -p "$(dirname "$4")"; echo '{{"ok": true}}' > "$4" ;;
exec)
  f="$4"
  if grep -q makedirs "$f"; then echo 'HKCOLAB {{"ok": true}}'
  elif grep -q launched "$f" && grep -q Popen "$f"; then echo 'HKCOLAB {{"launched": true}}'
  elif grep -q "hk.done" "$f"; then
    n=$(cat "$F/polls" 2>/dev/null || echo 0); echo $((n+1)) > "$F/polls"
    if [ "$n" -ge 1 ]; then echo 'HKCOLAB {{"launched": true, "done": {{"exit": 0, "error": null, "elapsed_s": 21.0}}, "files": {{"hk.log": 120, "hk_model/manifest.json": 13}}}}'
    else echo 'HKCOLAB {{"launched": true, "done": null, "files": {{}}}}'; fi
  elif grep -q "hk.log" "$f"; then printf '%s\n' 'HKCOLAB {{"log": "training\nHK_RESULT {{\"ok\": true}}\n"}}'
  else echo "unexpected exec" >&2; exit 1; fi ;;
*) echo "unexpected $sub" >&2; exit 1 ;;
esac
"##, st = st.display())).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        script
    }

    /// One job through every phase on the fake CLI: reserved (ledger) → a detached `new` →
    /// assigned → token, code and bootstrap uploaded → launched → running → done (log tail,
    /// allowed file downloaded) → stopped and settled. The sweep stops a harness-named VM with
    /// no job and never touches the user's "?" session; admission refuses when the lane is off.
    #[tokio::test]
    async fn a_job_runs_every_phase_and_the_sweep_spares_the_users_vm() {
        let d = tempfile::tempdir().unwrap();
        let bin = fake_colab(d.path());
        std::env::set_var("HK_COLAB_BIN", &bin);
        let req = || StartReq { slug: "tt", exp: "e0001", mode: "full", machine: Machine { accel: "NONE".into(), high_mem: false }, code: "print(1)", timeout_s: 600, competition: Some("comp-x".into()), datasets: vec![], kernels: vec![], allow: vec!["hk_model/manifest.json".into()] };
        let _ = std::fs::remove_file(colab::cfg_path());
        assert!(reserve(req()).await.unwrap().unwrap_err().contains("off"));
        crate::store::save_json(&colab::cfg_path(), &ColabCfg { enabled: true, ..Default::default() }).unwrap();
        let session = reserve(req()).await.unwrap().unwrap();
        assert_eq!(session, "hk-tt-e0001-full");
        assert!(colab::load_ledger().iter().any(|r| r.session == session && r.kind == LedgerKind::Reserve));
        crate::store::save_json(&colab::cfg_path(), &ColabCfg { enabled: true, max_vms: 1, ..Default::default() }).unwrap();
        assert!(reserve(StartReq { exp: "e0002", ..req() }).await.unwrap().unwrap_err().contains("already running"), "the VM cap");
        crate::store::save_json(&colab::cfg_path(), &ColabCfg { enabled: true, ..Default::default() }).unwrap();
        let out = d.path().join("out");
        assert!(matches!(advance(&session, &out).await.unwrap(), State::Running(_)));
        assert_eq!(load(&session).unwrap().phase, Phase::Assigning);
        assert_eq!(load(&session).unwrap().unknown_before, vec!["m-hm-users-own".to_string()]);
        for _ in 0..100 {
            if work_dir(&session).join("new.rc").exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(matches!(advance(&session, &out).await.unwrap(), State::Running(w) if w == "VM assigned"));
        assert!(matches!(advance(&session, &out).await.unwrap(), State::Running(w) if w == "job launched"));
        assert!(d.path().join("st/token_uploaded").exists() == kaggle_token().is_some());
        assert!(matches!(advance(&session, &out).await.unwrap(), State::Running(_)), "first poll: still running");
        match advance(&session, &out).await.unwrap() {
            State::Done { exit, error, log, .. } => {
                assert_eq!((exit, error), (Some(0), None));
                assert!(crate::kernel::parse_result(&log).is_some() || log.contains("HK_RESULT"));
            }
            s => panic!("{s:?}"),
        }
        assert!(out.join("hk_model/manifest.json").exists());
        let j = load(&session).unwrap();
        assert_eq!((j.phase, j.settled), (Phase::Stopped, true));
        assert!(colab::load_ledger().iter().any(|r| r.session == session && r.kind == LedgerKind::Settle));
        assert!(!d.path().join(format!("st/s/{session}")).exists(), "the VM was stopped");
        // Sweep: a harness-named VM without a job is stopped; the user's "?" one never is.
        std::fs::write(d.path().join("st/s/hk-tt-e0099-full"), "").unwrap();
        assert_eq!(sweep().await.unwrap(), vec!["hk-tt-e0099-full".to_string()]);
        let calls = std::fs::read_to_string(d.path().join("st/calls")).unwrap();
        assert!(!calls.contains("m-hm-users-own"), "never touched: {calls}");
        assert!(!calls.contains("--keep") && !calls.contains("pay") && !calls.contains("drivemount"));
        std::env::remove_var("HK_COLAB_BIN");
    }

    #[test]
    fn sentinel_and_new_errors() {
        assert_eq!(sentinel("[colab] Pruned 1\nHKCOLAB {\"done\": null}\n").unwrap()["done"], Value::Null);
        assert!(sentinel("nothing").is_none());
        assert!(!classify_new("Backend rejected accelerator H100", "").0);
        assert!(classify_new("Allocation refused (412)", "").0);
        assert!(classify_new("", "https://colab.research.google.com/tun/m/assign?...&accelerator=T4: Service Unavailable").0);
        assert!(!classify_new("[colab] Backend rejected accelerator 'H100'. You may not have quota or entitlement", "").0);
        assert!(endpoint_matches("tpu-v5e1-s-r-usw4a0-192q8apucnf2b", &Machine::gpu("v5e1")));
        assert!(!endpoint_matches("m-hm-ase1b0-2hldmfpbigcjj", &Machine::gpu("T4")));
        assert!(endpoint_matches("m-hm-ase1b0-2hldmfpbigcjj", &Machine::cpu_hm()));
        assert!(!endpoint_matches("m-s-abc", &Machine::cpu_hm()));
        assert_eq!(shell_quote("a'b"), "'a'\\''b'");
    }
}

#[cfg(test)]
mod audit_fix_tests {
    use super::*;

    #[test]
    fn vm_stops_only_when_outputs_are_fetched_or_tries_run_out() {
        assert!(stop_after_collect(0, 0, false), "all fetched");
        assert!(!stop_after_collect(1, 1, false), "retry next tick");
        assert!(!stop_after_collect(2, COLLECT_TRIES - 1, false));
        assert!(stop_after_collect(1, COLLECT_TRIES, false), "gave up after N rounds");
        assert!(stop_after_collect(1, 1, true), "past the time limit");
    }
}
