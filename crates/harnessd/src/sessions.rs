//! The Kaggle session governor (docs/mechanics.md §4 "Kaggle sessions"): lock files that work
//! across processes and survive restarts.
//!
//! A session is a kernel running on Kaggle, not a process, so it is a file in
//! `<hk_home>/locks/sessions/`:
//! - `r-<uuid>.json`: a reservation taken just before a push (owned by a live pid; a dead pid or
//!   an age over 30 min frees it);
//! - `k-<kref>.json`: a pushed kernel, held until the kernel is seen terminal, collected, or its
//!   timeout (+1 h) passes. These outlive the process that pushed them; at start they are rebuilt
//!   from the workspaces' pending rows, so kernels still running on Kaggle stay counted.
//!
//! Every check-and-take runs under an exclusive `flock` on `<dir>/.lock`, so two processes never
//! both take the last slot. Caps: 2 GPU, 5 CPU (Kaggle allows 5 concurrent CPU sessions; env `HK_KAGGLE_GPU_SESSIONS` /
//! `HK_KAGGLE_CPU_SESSIONS`). A "too many sessions" push error lowers the cap by 1 for an hour.
//! Fair share (audit #2): while other competitions want a session of a kind (a waiting marker
//! from a refused take, fresh for 2 min), a competition may hold at most ceil(cap / wanting)
//! of that kind; with 2 GPU and one other waiting that is 1, with 5 CPU and two comps, 3.
//! Opportunistic takes (`try_acquire_keeping`) never post a marker and leave `keep` free.
//! Release is by kernel ref and idempotent: releasing a session nobody holds is a no-op.

use anyhow::{Context, Result};
use chrono::{DateTime, Duration as CDuration, Utc};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Gpu,
    Cpu,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Gpu => "gpu",
            Kind::Cpu => "cpu",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Rec {
    pub id: String,
    pub kind: Kind,
    /// Competition (Kaggle ref) the session belongs to.
    pub comp: String,
    /// Kernel ref once pushed; None for a reservation.
    #[serde(default)]
    pub kref: Option<String>,
    pub pid: u32,
    pub taken: DateTime<Utc>,
    pub expires: DateTime<Utc>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Penalty {
    #[serde(default)]
    gpu: Option<(DateTime<Utc>, usize)>,
    #[serde(default)]
    cpu: Option<(DateTime<Utc>, usize)>,
}

/// Reservations older than this are stale even if their pid lives (a hung push).
const RESERVATION_MAX: i64 = 30;
/// A waiting marker older than this no longer counts as waiting.
const WAITING_MAX_S: i64 = 120;
const POLL: Duration = Duration::from_millis(1500);

pub struct Governor {
    pub gpu_cap: usize,
    pub cpu_cap: usize,
    dir: PathBuf,
    /// In-process FIFO: one acquirer per kind polls at a time (tokio's Mutex is fair).
    gpu_q: tokio::sync::Mutex<()>,
    cpu_q: tokio::sync::Mutex<()>,
}

/// A reservation taken but not yet registered under a kernel ref (dropping it gives it back).
pub struct Session {
    file: PathBuf,
    pub kind: Kind,
    pub comp: String,
    consumed: bool,
}

impl Drop for Session {
    fn drop(&mut self) {
        if !self.consumed {
            let _ = std::fs::remove_file(&self.file);
        }
    }
}

fn pid_alive(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

fn sanitize(kref: &str) -> String {
    kref.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '~' }).collect()
}

/// Exclusive flock on `<dir>/.lock` for one check-and-take.
struct DirLock(std::fs::File);

impl DirLock {
    fn take(dir: &Path) -> Result<DirLock> {
        std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        let f = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(dir.join(".lock"))?;
        f.lock().context("lock the session dir")?;
        Ok(DirLock(f))
    }
}

impl Drop for DirLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

impl Governor {
    pub fn new_in(dir: PathBuf, gpu_cap: usize, cpu_cap: usize) -> Governor {
        Governor { gpu_cap, cpu_cap, dir, gpu_q: tokio::sync::Mutex::new(()), cpu_q: tokio::sync::Mutex::new(()) }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn cap(&self, k: Kind) -> usize {
        match k {
            Kind::Gpu => self.gpu_cap,
            Kind::Cpu => self.cpu_cap,
        }
    }

    fn penalty(&self) -> Penalty {
        std::fs::read_to_string(self.dir.join("penalty.json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }

    /// The cap after "too many sessions" penalties (never below 1).
    pub fn effective_cap(&self, k: Kind, t: DateTime<Utc>) -> usize {
        let p = self.penalty();
        let pen = match k {
            Kind::Gpu => p.gpu,
            Kind::Cpu => p.cpu,
        };
        let d = pen.filter(|(until, _)| *until > t).map(|x| x.1).unwrap_or(0);
        self.cap(k).saturating_sub(d).max(1)
    }

    /// Kaggle refused a push for too many sessions: lower the cap by 1 for an hour.
    pub fn note_too_many(&self, k: Kind) -> Result<usize> {
        let _l = DirLock::take(&self.dir)?;
        let t = Utc::now();
        let mut p = self.penalty();
        let slot = match k {
            Kind::Gpu => &mut p.gpu,
            Kind::Cpu => &mut p.cpu,
        };
        let cur = slot.filter(|(u, _)| *u > t).map(|x| x.1).unwrap_or(0);
        let d = (cur + 1).min(self.cap(k).saturating_sub(1));
        *slot = Some((t + CDuration::hours(1), d));
        crate::store::save_json(&self.dir.join("penalty.json"), &p)?;
        Ok(self.cap(k).saturating_sub(d).max(1))
    }

    /// Live session records (stale ones are deleted). Caller holds the dir lock.
    /// The live records of a session dir, read only (no lock, nothing removed): the app's live
    /// occupancy view must never change the governor's files.
    pub fn read_live_in(dir: &Path, t: DateTime<Utc>) -> Vec<Rec> {
        let mut out = vec![];
        let Ok(rd) = std::fs::read_dir(dir) else { return out };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if !(name.starts_with("r-") || name.starts_with("k-")) || !name.ends_with(".json") {
                continue;
            }
            let Some(r) = std::fs::read_to_string(e.path()).ok().and_then(|s| serde_json::from_str::<Rec>(&s).ok()) else { continue };
            let alive = match &r.kref {
                Some(_) => r.expires > t,
                None => pid_alive(r.pid) && t - r.taken < CDuration::minutes(RESERVATION_MAX),
            };
            if alive {
                out.push(r);
            }
        }
        out.sort_by(|a, b| a.taken.cmp(&b.taken).then(a.id.cmp(&b.id)));
        out
    }

    /// Competitions (Kaggle refs) waiting for a session of each kind now, read only.
    pub fn read_waiting_in(dir: &Path, t: DateTime<Utc>) -> Vec<(String, String)> {
        let mut out = vec![];
        let Ok(rd) = std::fs::read_dir(dir) else { return out };
        for e in rd.flatten() {
            if !e.file_name().to_string_lossy().starts_with("w-") {
                continue;
            }
            let Some(v) = std::fs::read_to_string(e.path()).ok().and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok()) else { continue };
            let fresh = v["ts"].as_str().and_then(|s| DateTime::parse_from_rfc3339(s).ok()).map(|d| (t - d.with_timezone(&Utc)).num_seconds() < WAITING_MAX_S).unwrap_or(false);
            if fresh && pid_alive(v["pid"].as_u64().unwrap_or(0) as u32) {
                out.push((v["kind"].as_str().unwrap_or("").to_string(), v["comp"].as_str().unwrap_or("").to_string()));
            }
        }
        out.sort();
        out.dedup();
        out
    }

    fn live(&self, t: DateTime<Utc>) -> Vec<Rec> {
        let mut out = vec![];
        let Ok(rd) = std::fs::read_dir(&self.dir) else { return out };
        for e in rd.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().to_string();
            if !(name.starts_with("r-") || name.starts_with("k-")) || !name.ends_with(".json") {
                continue;
            }
            let Some(r) = std::fs::read_to_string(&p).ok().and_then(|s| serde_json::from_str::<Rec>(&s).ok()) else {
                let _ = std::fs::remove_file(&p);
                continue;
            };
            let alive = match &r.kref {
                Some(_) => r.expires > t,
                None => pid_alive(r.pid) && t - r.taken < CDuration::minutes(RESERVATION_MAX),
            };
            if alive {
                out.push(r);
            } else {
                let _ = std::fs::remove_file(&p);
            }
        }
        out
    }

    /// How many competitions other than `comp` have `kind` work waiting.
    fn waiting_others(&self, kind: Kind, comp: &str, t: DateTime<Utc>) -> usize {
        let mut others = std::collections::BTreeSet::new();
        let Ok(rd) = std::fs::read_dir(&self.dir) else { return 0 };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if !name.starts_with("w-") {
                continue;
            }
            let Some(v) = std::fs::read_to_string(e.path()).ok().and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok()) else { continue };
            let pid = v["pid"].as_u64().unwrap_or(0) as u32;
            let ts = v["ts"].as_str().and_then(|s| DateTime::parse_from_rfc3339(s).ok()).map(|d| d.with_timezone(&Utc));
            let fresh = pid_alive(pid) && ts.map(|x| t - x < CDuration::seconds(WAITING_MAX_S)).unwrap_or(false);
            if !fresh {
                let _ = std::fs::remove_file(e.path());
                continue;
            }
            // Markers before kinds existed count as GPU.
            let k = if v["kind"].as_str() == Some("cpu") { Kind::Cpu } else { Kind::Gpu };
            if k == kind && v["comp"].as_str() != Some(comp) {
                others.insert(v["comp"].as_str().unwrap_or("").to_string());
            }
        }
        others.len()
    }

    fn waiting_file(&self, kind: Kind, comp: &str) -> PathBuf {
        self.dir.join(format!("w-{}-{}-{}.json", kind.as_str(), sanitize(comp), std::process::id()))
    }

    fn mark_waiting(&self, kind: Kind, comp: &str) {
        let _ = crate::store::save_json(&self.waiting_file(kind, comp), &serde_json::json!({"comp": comp, "kind": kind.as_str(), "pid": std::process::id(), "ts": Utc::now()}));
    }

    /// Why a session of `kind` for `comp` can't be taken now (None = it can). Pure over the
    /// records: the cap less `keep` free, then the fair share while `others_waiting` comps wait.
    pub fn refusal(kind: Kind, comp: &str, live: &[Rec], cap: usize, others_waiting: usize, keep: usize) -> Option<String> {
        let used = live.iter().filter(|r| r.kind == kind).count();
        if used + keep >= cap {
            return Some(if keep > 0 { format!("{used} of {cap} {} sessions in use ({keep} kept free)", kind.as_str()) } else { format!("{used} of {cap} {} sessions in use", kind.as_str()) });
        }
        if others_waiting > 0 {
            let share = cap.div_ceil(others_waiting + 1).max(1);
            let mine = live.iter().filter(|r| r.kind == kind && r.comp == comp).count();
            if mine >= share {
                return Some(format!("{comp} holds {mine} {} session(s), its fair share while {others_waiting} other competition(s) wait", kind.as_str()));
            }
        }
        None
    }

    /// Take a session now if one is free; a refusal marks `comp` as waiting (fair share).
    pub fn try_acquire(&self, kind: Kind, comp: &str) -> Result<Option<Session>> {
        self.take(kind, comp, 0)
    }

    /// Opportunistic take: only while `keep` more sessions stay free afterwards, checked under
    /// the same lock (audit #16). It never marks the competition as waiting.
    pub fn try_acquire_keeping(&self, kind: Kind, comp: &str, keep: usize) -> Result<Option<Session>> {
        self.take(kind, comp, keep)
    }

    fn take(&self, kind: Kind, comp: &str, keep: usize) -> Result<Option<Session>> {
        let _l = DirLock::take(&self.dir)?;
        let t = Utc::now();
        let live = self.live(t);
        let others = self.waiting_others(kind, comp, t);
        if Self::refusal(kind, comp, &live, self.effective_cap(kind, t), others, keep).is_some() {
            if keep == 0 {
                self.mark_waiting(kind, comp);
            }
            return Ok(None);
        }
        let _ = std::fs::remove_file(self.waiting_file(kind, comp));
        let id = format!("r-{}", uuid::Uuid::new_v4());
        let rec = Rec { id: id.clone(), kind, comp: comp.into(), kref: None, pid: std::process::id(), taken: t, expires: t + CDuration::minutes(RESERVATION_MAX) };
        let file = self.dir.join(format!("{id}.json"));
        crate::store::save_json(&file, &rec)?;
        Ok(Some(Session { file, kind, comp: comp.into(), consumed: false }))
    }

    /// Wait (FIFO within this process, polling across processes) for a session.
    pub async fn acquire(&self, kind: Kind, comp: &str) -> Session {
        let q = match kind {
            Kind::Gpu => &self.gpu_q,
            Kind::Cpu => &self.cpu_q,
        };
        let _turn = q.lock().await;
        loop {
            // A refusal (re)marks `comp` as waiting; a take clears the marker.
            match self.try_acquire(kind, comp) {
                Ok(Some(s)) => return s,
                Ok(None) => {}
                Err(e) => eprintln!("session governor: {e:#}"),
            }
            crate::serve::beat();
            tokio::time::sleep(POLL).await;
        }
    }

    /// Register a pushed kernel under its ref until `release(kref)` or `ttl`.
    pub fn hold(&self, kref: &str, mut s: Session, ttl: Duration) {
        let r = (|| -> Result<()> {
            let _l = DirLock::take(&self.dir)?;
            let t = Utc::now();
            let rec = Rec { id: format!("k-{}", sanitize(kref)), kind: s.kind, comp: s.comp.clone(), kref: Some(kref.into()), pid: std::process::id(), taken: t, expires: t + CDuration::from_std(ttl).unwrap_or(CDuration::hours(13)) };
            crate::store::save_json(&self.dir.join(format!("{}.json", rec.id)), &rec)?;
            let _ = std::fs::remove_file(&s.file);
            s.consumed = true;
            Ok(())
        })();
        if let Err(e) = r {
            eprintln!("session governor: hold {kref}: {e:#}");
        }
    }

    /// Release the session held for `kref`. Only a held session is released (never one taken
    /// by another kernel); returns whether one was.
    pub fn release(&self, kref: &str) -> bool {
        let p = self.dir.join(format!("k-{}.json", sanitize(kref)));
        if !p.exists() {
            return false;
        }
        let Ok(_l) = DirLock::take(&self.dir) else { return false };
        std::fs::remove_file(&p).is_ok()
    }

    /// Re-create held sessions for kernels still pending (at start, from pending rows). Existing
    /// records are kept. Returns how many were added.
    pub fn rebuild(&self, pending: &[(String, Kind, String, DateTime<Utc>, Duration)]) -> Result<usize> {
        let _l = DirLock::take(&self.dir)?;
        let t = Utc::now();
        let mut n = 0;
        for (kref, kind, comp, pushed, ttl) in pending {
            let p = self.dir.join(format!("k-{}.json", sanitize(kref)));
            if p.exists() {
                continue;
            }
            let expires = *pushed + CDuration::from_std(*ttl).unwrap_or(CDuration::hours(13));
            if expires <= t {
                continue;
            }
            let rec = Rec { id: format!("k-{}", sanitize(kref)), kind: *kind, comp: comp.clone(), kref: Some(kref.clone()), pid: std::process::id(), taken: *pushed, expires };
            crate::store::save_json(&p, &rec)?;
            n += 1;
        }
        Ok(n)
    }

    pub fn records(&self) -> Vec<Rec> {
        match DirLock::take(&self.dir) {
            Ok(_l) => self.live(Utc::now()),
            Err(_) => vec![],
        }
    }

    /// (gpu in use, cpu in use), across every process.
    pub fn in_use(&self) -> (usize, usize) {
        let r = self.records();
        (r.iter().filter(|x| x.kind == Kind::Gpu).count(), r.iter().filter(|x| x.kind == Kind::Cpu).count())
    }

    pub fn held_refs(&self) -> Vec<String> {
        let mut v: Vec<String> = self.records().into_iter().filter_map(|r| r.kref).collect();
        v.sort();
        v
    }
}

fn env_usize(k: &str, d: usize) -> usize {
    std::env::var(k).ok().and_then(|v| v.trim().parse().ok()).filter(|n: &usize| *n > 0).unwrap_or(d)
}

pub fn default_dir() -> PathBuf {
    match std::env::var("HK_SESSIONS_DIR") {
        Ok(d) if !d.is_empty() => PathBuf::from(d),
        _ => crate::paths::hk_home().join("locks").join("sessions"),
    }
}

/// The process-wide governor (its state is the shared directory).
pub fn governor() -> &'static Governor {
    static G: std::sync::OnceLock<Governor> = std::sync::OnceLock::new();
    G.get_or_init(|| {
        // concurrency.json (floors and ceilings in code); the env vars stay for tests and instances.
        let c = crate::concurrency::current();
        Governor::new_in(default_dir(), env_usize("HK_KAGGLE_GPU_SESSIONS", c.kaggle_gpu_sessions as usize), env_usize("HK_KAGGLE_CPU_SESSIONS", c.kaggle_cpu_sessions as usize))
    })
}

/// Re-create held sessions for a workspace's still-pending kernels (daemon start, reconcile).
pub fn rebuild_from_pending(ws: &crate::paths::Ws) -> Result<usize> {
    let comp = crate::ops::load_comp(ws).map(|c| c.competition).unwrap_or_else(|_| ws.slug.clone());
    let rows = crate::step::pending_latest(ws)?;
    let list: Vec<(String, Kind, String, DateTime<Utc>, Duration)> = rows
        .into_iter()
        // Colab jobs (`colab:` refs) hold no Kaggle session.
        .filter(|p| p.status == crate::model::PendingStatus::Pending && !p.kernel_ref.is_empty() && !p.kernel_ref.starts_with("colab:"))
        .map(|p| {
            let kind = if p.accel.as_deref().map(|a| a != "Cpu" && !a.is_empty()).unwrap_or(false) { Kind::Gpu } else { Kind::Cpu };
            let ttl = Duration::from_secs(p.timeout_s.unwrap_or(12 * 3600) + 3600);
            (p.kernel_ref, kind, comp.clone(), p.ts, ttl)
        })
        .collect();
    governor().rebuild(&list)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn caps_fifo_and_release_by_ref() {
        let d = tempfile::tempdir().unwrap();
        let g = std::sync::Arc::new(Governor::new_in(d.path().to_path_buf(), 2, 1));
        let a = g.acquire(Kind::Gpu, "comp-a").await;
        g.hold("u/hk-a-e0001-f", a, Duration::from_secs(3600));
        let b = g.acquire(Kind::Gpu, "comp-b").await;
        g.hold("u/hk-b-e0001-f", b, Duration::from_secs(3600));
        assert_eq!(g.in_use(), (2, 0));
        let g2 = g.clone();
        let third = tokio::spawn(async move {
            let s = g2.acquire(Kind::Gpu, "comp-c").await;
            g2.hold("u/hk-c-e0001-f", s, Duration::from_secs(3600));
        });
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!third.is_finished(), "a third GPU session must wait");
        let c = g.acquire(Kind::Cpu, "comp-a").await;
        assert_eq!(g.in_use(), (2, 1));
        assert!(g.try_acquire(Kind::Cpu, "comp-a").unwrap().is_none());
        drop(c);
        assert!(g.try_acquire(Kind::Cpu, "comp-a").unwrap().is_some());
        // Releasing a kernel nobody holds is a no-op (the old bug: releasing sessions never taken).
        assert!(!g.release("u/never-pushed"));
        assert_eq!(g.in_use().0, 2);
        assert!(g.release("u/hk-a-e0001-f"));
        tokio::time::timeout(Duration::from_secs(5), third).await.unwrap().unwrap();
        assert_eq!(g.held_refs(), vec!["u/hk-b-e0001-f".to_string(), "u/hk-c-e0001-f".to_string()]);
        assert!(!g.release("u/hk-a-e0001-f"), "released once");
    }

    #[test]
    fn survives_restart_and_counts_other_processes() {
        let d = tempfile::tempdir().unwrap();
        // "Process 1" pushes a kernel, then dies; its held session stays (the kernel still runs).
        {
            let g = Governor::new_in(d.path().to_path_buf(), 2, 4);
            let s = g.try_acquire(Kind::Gpu, "c").unwrap().unwrap();
            g.hold("u/k1", s, Duration::from_secs(3600));
        }
        let g = Governor::new_in(d.path().to_path_buf(), 2, 4);
        assert_eq!(g.in_use(), (1, 0), "a restart still counts the running kernel");
        // Another live process holds a reservation (its pid is alive): counted.
        let mut child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let t = Utc::now();
        let rec = Rec { id: "r-other".into(), kind: Kind::Gpu, comp: "c2".into(), kref: None, pid: child.id(), taken: t, expires: t + CDuration::minutes(30) };
        crate::store::save_json(&d.path().join("r-other.json"), &rec).unwrap();
        assert_eq!(g.in_use(), (2, 0));
        assert!(g.try_acquire(Kind::Gpu, "c").unwrap().is_none(), "the cap is shared across processes");
        // That process dies: its reservation is reclaimed.
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(g.in_use(), (1, 0));
        // Rebuild from pending rows: a kernel pushed before the restart whose record was lost.
        std::fs::remove_file(d.path().join("k-u~k1.json")).unwrap();
        let n = g.rebuild(&[("u/k1".into(), Kind::Gpu, "c".into(), Utc::now() - CDuration::minutes(10), Duration::from_secs(3600)), ("u/old".into(), Kind::Cpu, "c".into(), Utc::now() - CDuration::hours(30), Duration::from_secs(3600))]).unwrap();
        assert_eq!(n, 1, "expired kernels are not rebuilt");
        assert_eq!(g.in_use(), (1, 0));
        assert_eq!(g.rebuild(&[("u/k1".into(), Kind::Gpu, "c".into(), Utc::now(), Duration::from_secs(3600))]).unwrap(), 0, "idempotent");
        // An expired held kernel frees its session.
        let s = g.try_acquire(Kind::Cpu, "c").unwrap().unwrap();
        g.hold("u/short", s, Duration::from_millis(1));
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(g.in_use(), (1, 0));
    }

    #[test]
    fn too_many_sessions_lowers_cap_for_an_hour() {
        let d = tempfile::tempdir().unwrap();
        let g = Governor::new_in(d.path().to_path_buf(), 2, 4);
        assert_eq!(g.effective_cap(Kind::Cpu, Utc::now()), 4);
        assert_eq!(g.note_too_many(Kind::Cpu).unwrap(), 3);
        assert_eq!(g.note_too_many(Kind::Cpu).unwrap(), 2);
        assert_eq!(g.effective_cap(Kind::Cpu, Utc::now()), 2);
        assert_eq!(g.effective_cap(Kind::Cpu, Utc::now() + CDuration::minutes(61)), 4, "an hour later the cap is back");
        assert_eq!(g.note_too_many(Kind::Gpu).unwrap(), 1);
        assert_eq!(g.note_too_many(Kind::Gpu).unwrap(), 1, "never below 1");
    }

    #[test]
    fn gpu_fairness_rule() {
        let t = Utc::now();
        let rec = |kind, comp: &str| Rec { id: "x".into(), kind, comp: comp.into(), kref: Some("k".into()), pid: 1, taken: t, expires: t };
        let live = vec![rec(Kind::Gpu, "a")];
        assert!(Governor::refusal(Kind::Gpu, "a", &live, 2, 0, 0).is_none(), "nobody waits: a may take a second GPU");
        assert!(Governor::refusal(Kind::Gpu, "a", &live, 2, 1, 0).unwrap().contains("fair share"));
        assert!(Governor::refusal(Kind::Gpu, "b", &live, 2, 1, 0).is_none(), "the waiting competition gets it");
        assert!(Governor::refusal(Kind::Cpu, "a", &live, 4, 1, 0).is_none(), "no CPU held: a gets one");
        let full = vec![rec(Kind::Gpu, "a"), rec(Kind::Gpu, "b")];
        assert!(Governor::refusal(Kind::Gpu, "c", &full, 2, 0, 0).unwrap().contains("2 of 2"));
        // CPU fair share: 5 sessions, one other comp waiting: a may hold 3 at most.
        let cpu3 = vec![rec(Kind::Cpu, "a"), rec(Kind::Cpu, "a"), rec(Kind::Cpu, "a")];
        assert!(Governor::refusal(Kind::Cpu, "a", &cpu3[..2], 5, 1, 0).is_none());
        assert!(Governor::refusal(Kind::Cpu, "a", &cpu3, 5, 1, 0).unwrap().contains("fair share"));
        assert!(Governor::refusal(Kind::Cpu, "a", &cpu3, 5, 0, 0).is_none(), "alone it may use all 5");
        assert!(Governor::refusal(Kind::Cpu, "b", &cpu3, 5, 1, 0).is_none());
        // Keep-free: 3 used of 5, keep 1 -> one more; at 4 used, none.
        assert!(Governor::refusal(Kind::Cpu, "a", &cpu3, 5, 0, 1).is_none());
        let cpu4 = [cpu3.clone(), vec![rec(Kind::Cpu, "b")]].concat();
        assert!(Governor::refusal(Kind::Cpu, "a", &cpu4, 5, 0, 1).unwrap().contains("kept free"));
    }
}
