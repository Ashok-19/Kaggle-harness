//! Retention (G25): bounded disk growth for multi-week runs.
//!
//! Defaults (overridable in `$HK_HOME/retention.json`):
//! - Worker run files (`runs/**/transcript.jsonl`, `stderr.log`) are gzipped after 7 days and
//!   deleted after 60, except the runs of protected experiments: the champion (and the previous
//!   one), LB-probed and banked experiments, final picks. Result cards are never touched.
//! - Kernel build dirs (`jobs/*/**/push`, `jobs/*/**/build`) are deleted after 3 days.
//! - Archived event months (`events-YYYYMM.jsonl`, see events.rs) are gzipped after 7 days.
//! - Claude's own session files of harness workers (`~/.claude/projects/<mangled harness
//!   home>/comps-…`) follow the transcript rule. Only directories whose name is the mangled
//!   path of this harness home's `comps/` are considered: never the user's own sessions.
//! - The workspace cap (`bank::enforce_cap`) first frees prunable files here (oldest first),
//!   before it ever drops banked predictions.
//!
//! The supervisor runs `sweep` hourly for every workspace (any scorer).

use crate::paths::Ws;
use crate::store;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Policy {
    #[serde(default = "d_compress")]
    pub compress_after_days: u64,
    #[serde(default = "d_delete")]
    pub delete_after_days: u64,
    #[serde(default = "d_build")]
    pub build_after_days: u64,
    #[serde(default = "yes")]
    pub claude_sessions: bool,
}

fn d_compress() -> u64 {
    7
}
fn d_delete() -> u64 {
    60
}
fn d_build() -> u64 {
    3
}
fn yes() -> bool {
    true
}

impl Default for Policy {
    fn default() -> Self {
        Policy { compress_after_days: d_compress(), delete_after_days: d_delete(), build_after_days: d_build(), claude_sessions: true }
    }
}

pub fn load_policy(home: &Path) -> Policy {
    store::load_json(&home.join("retention.json")).unwrap_or_default()
}

#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct Report {
    pub compressed: u32,
    pub deleted: u32,
    pub builds: u32,
    pub sessions: u32,
    pub freed: u64,
}

impl Report {
    pub fn any(&self) -> bool {
        self.compressed + self.deleted + self.builds + self.sessions > 0
    }
}

fn age(p: &Path, now: SystemTime) -> Duration {
    std::fs::metadata(p).and_then(|m| m.modified()).ok().and_then(|t| now.duration_since(t).ok()).unwrap_or_default()
}

fn days(n: u64) -> Duration {
    Duration::from_secs(n * 86400)
}

fn size(p: &Path) -> u64 {
    if p.is_dir() {
        crate::limits::dir_size(p)
    } else {
        std::fs::metadata(p).map(|m| m.len()).unwrap_or(0)
    }
}

/// gzip `p` to `p.gz` (keeping its mtime), remove `p`. Returns bytes freed.
pub fn gzip(p: &Path) -> Result<u64> {
    use std::io::Write;
    let before = size(p);
    let mtime = std::fs::metadata(p)?.modified()?;
    let data = std::fs::read(p)?;
    let gz = PathBuf::from(format!("{}.gz", p.display()));
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    e.write_all(&data)?;
    store::write_atomic(&gz, &e.finish()?)?;
    let f = std::fs::File::options().write(true).open(&gz)?;
    let _ = f.set_modified(mtime);
    std::fs::remove_file(p)?;
    Ok(before.saturating_sub(size(&gz)))
}

/// Experiments whose run files are kept forever: champion and previous champion, LB-probed,
/// banked (kept), submit-gate and final-pick experiments.
pub fn protected(ws: &Ws) -> HashSet<String> {
    let mut p: HashSet<String> = HashSet::new();
    if let Ok(st) = crate::context::load_state(ws) {
        p.extend(st.transfer.iter().map(|t| t.exp.clone()));
        for c in [st.champion, st.prev_champion].into_iter().flatten() {
            p.insert(c.exp);
        }
    }
    if let Ok(b) = crate::bank::latest(ws) {
        p.extend(b.values().filter(|r| r.status == crate::model::BankStatus::Kept).map(|r| r.exp.clone()));
    }
    if let Ok(gs) = crate::ops::gates(ws) {
        for g in gs.values().filter(|g| matches!(g.kind.as_str(), "submit" | "final_pick")) {
            if let Some(e) = g.data.get("exp").and_then(|e| e.as_str()) {
                p.insert(e.into());
            }
            if let Some(ps) = g.data.get("picks").and_then(|e| e.as_array()) {
                p.extend(ps.iter().filter_map(|x| x.as_str().map(String::from)));
            }
        }
    }
    p
}

/// The run files under `runs/`: (experiment or role run name, file).
fn run_files(ws: &Ws) -> Vec<(String, PathBuf)> {
    let mut out = vec![];
    let mut stack: Vec<(String, PathBuf)> = std::fs::read_dir(ws.runs_dir()).into_iter().flatten().flatten().map(|e| (e.file_name().to_string_lossy().to_string(), e.path())).collect();
    while let Some((owner, d)) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push((owner.clone(), p));
                continue;
            }
            let n = e.file_name().to_string_lossy().to_string();
            if n.starts_with("transcript.jsonl") || n.starts_with("stderr.log") {
                out.push((owner.clone(), p));
            }
        }
    }
    out
}

/// Session ids named in the transcripts of protected runs (their Claude session files stay).
fn protected_sessions(ws: &Ws, prot: &HashSet<String>) -> HashSet<String> {
    let mut ids = HashSet::new();
    for (owner, p) in run_files(ws) {
        if !prot.contains(&owner) || !p.to_string_lossy().ends_with("transcript.jsonl") {
            continue;
        }
        use std::io::BufRead;
        let Ok(f) = std::fs::File::open(&p) else { continue };
        for l in std::io::BufReader::new(f).lines().map_while(|l| l.ok()).take(5) {
            if let Some(id) = serde_json::from_str::<serde_json::Value>(&l).ok().and_then(|v| v["session_id"].as_str().map(String::from)) {
                ids.insert(id);
            }
        }
    }
    ids
}

/// Claude's mangling of a cwd into a `~/.claude/projects` directory name.
pub fn mangle(p: &Path) -> String {
    p.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

/// `~/.claude/projects` directories of this harness home's workers (and only those): the
/// mangled `<home>/comps` path followed by '-'. Pure but for the directory listing.
pub fn harness_session_dirs(projects: &Path, home: &Path) -> Vec<PathBuf> {
    let prefix = format!("{}-", mangle(&home.join("comps")));
    std::fs::read_dir(projects)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(&prefix))
        .map(|e| e.path())
        .collect()
}

/// One workspace: compress and delete old run files, delete old build dirs, compress old
/// event months.
pub fn sweep_ws(ws: &Ws, pol: &Policy, now: SystemTime) -> Report {
    let mut r = Report::default();
    let prot = protected(ws);
    for (owner, p) in run_files(ws) {
        if prot.contains(&owner) {
            continue;
        }
        let a = age(&p, now);
        let gz = p.extension().map(|e| e == "gz").unwrap_or(false);
        if a >= days(pol.delete_after_days) {
            r.freed += size(&p);
            if std::fs::remove_file(&p).is_ok() {
                r.deleted += 1;
            }
        } else if !gz && a >= days(pol.compress_after_days) && size(&p) > 0 {
            if let Ok(n) = gzip(&p) {
                r.freed += n;
                r.compressed += 1;
            }
        }
    }
    // Kernel build dirs: only needed while the push happens.
    for e in std::fs::read_dir(ws.jobs_dir()).into_iter().flatten().flatten() {
        let mut stack = vec![e.path()];
        while let Some(d) = stack.pop() {
            for x in std::fs::read_dir(&d).into_iter().flatten().flatten() {
                let p = x.path();
                if !p.is_dir() {
                    continue;
                }
                let n = x.file_name().to_string_lossy().to_string();
                if (n == "push" || n == "build") && age(&p, now) >= days(pol.build_after_days) {
                    r.freed += size(&p);
                    if std::fs::remove_dir_all(&p).is_ok() {
                        r.builds += 1;
                    }
                } else if n != "out" {
                    stack.push(p);
                }
            }
        }
    }
    for (_, p) in crate::events::archives(ws) {
        if age(&p, now) >= days(pol.compress_after_days) {
            if let Ok(n) = gzip(&p) {
                r.freed += n;
                r.compressed += 1;
            }
        }
    }
    r
}

/// Claude session files of this home's workers, with the transcript rule.
pub fn sweep_sessions(home: &Path, projects: &Path, keep_ids: &HashSet<String>, pol: &Policy, now: SystemTime) -> Report {
    let mut r = Report::default();
    if !pol.claude_sessions {
        return r;
    }
    for d in harness_session_dirs(projects, home) {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().to_string();
            let id = name.trim_end_matches(".gz").trim_end_matches(".jsonl").to_string();
            if keep_ids.contains(&id) {
                continue;
            }
            let a = age(&p, now);
            if a >= days(pol.delete_after_days) {
                r.freed += size(&p);
                let ok = if p.is_dir() { std::fs::remove_dir_all(&p).is_ok() } else { std::fs::remove_file(&p).is_ok() };
                if ok {
                    r.sessions += 1;
                }
            } else if p.is_file() && name.ends_with(".jsonl") && a >= days(pol.compress_after_days) {
                if let Ok(n) = gzip(&p) {
                    r.freed += n;
                    r.sessions += 1;
                }
            }
        }
        if std::fs::read_dir(&d).map(|mut x| x.next().is_none()).unwrap_or(false) {
            let _ = std::fs::remove_dir(&d);
        }
    }
    r
}

/// Every workspace of `home`, then the harness's Claude sessions. Logged per workspace.
pub fn sweep(home: &Path, now: SystemTime) -> Report {
    let pol = load_policy(home);
    let mut total = Report::default();
    let mut keep = HashSet::new();
    for e in std::fs::read_dir(home.join("comps")).into_iter().flatten().flatten() {
        let slug = e.file_name().to_string_lossy().to_string();
        let ws = Ws { slug: slug.clone(), root: e.path() };
        if !ws.comp_json().exists() {
            continue;
        }
        let prot = protected(&ws);
        keep.extend(protected_sessions(&ws, &prot));
        let r = sweep_ws(&ws, &pol, now);
        if r.any() {
            let _ = crate::ops::event(&ws, "retention", serde_json::to_value(&r).unwrap_or_default());
        }
        if let Ok(c) = crate::ops::load_comp(&ws) {
            if let Err(e) = crate::bank::enforce_cap(&ws, &c) {
                eprintln!("workspace cap {slug}: {e:#}");
            }
        }
        total.compressed += r.compressed;
        total.deleted += r.deleted;
        total.builds += r.builds;
        total.freed += r.freed;
    }
    let s = sweep_sessions(home, &crate::paths::home_dir().join(".claude/projects"), &keep, &pol, now);
    total.sessions += s.sessions;
    total.freed += s.freed;
    // Local is light: the harness home is held under `local.home_cap_gb`. Local copies of
    // non-champion artifacts that a Kaggle kernel still serves go first, oldest first.
    let cap = (crate::limits::load().map(|c| c.local.home_cap_gb).unwrap_or(5.0) * 1024.0 * 1024.0 * 1024.0) as u64;
    let used = crate::limits::dir_size(home);
    if used > cap {
        let mut need = used - cap;
        for e in std::fs::read_dir(home.join("comps")).into_iter().flatten().flatten() {
            let ws = Ws { slug: e.file_name().to_string_lossy().to_string(), root: e.path() };
            if need == 0 || !ws.comp_json().exists() {
                continue;
            }
            let n = crate::objective::evict_local_copies(&ws, need);
            if n > 0 {
                let _ = crate::ops::event(&ws, "home_cap_evicted", serde_json::json!({"freed": n, "home_bytes": used, "cap_bytes": cap}));
            }
            need = need.saturating_sub(n);
            total.freed += n;
        }
    }
    total
}

/// For the workspace cap: delete prunable files (compressed or not) of unprotected runs,
/// oldest first, and build dirs, until `need` bytes are freed. Returns bytes freed.
pub fn free_for_cap(ws: &Ws, need: u64) -> u64 {
    let prot = protected(ws);
    let mut files: Vec<(SystemTime, PathBuf)> = run_files(ws)
        .into_iter()
        .filter(|(o, _)| !prot.contains(o))
        .filter_map(|(_, p)| Some((std::fs::metadata(&p).ok()?.modified().ok()?, p)))
        .collect();
    files.sort();
    let mut freed = 0;
    for (_, p) in files {
        if freed >= need {
            break;
        }
        let n = size(&p);
        if std::fs::remove_file(&p).is_ok() {
            freed += n;
        }
    }
    freed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set_age(p: &Path, d: u64) {
        let t = SystemTime::now() - days(d) - Duration::from_secs(60);
        std::fs::File::open(p).unwrap().set_modified(t).unwrap();
    }

    fn ws(root: &Path) -> Ws {
        let ws = Ws { slug: "rt".into(), root: root.join("comps").join("rt") };
        for d in [ws.runs_dir(), ws.jobs_dir()] {
            std::fs::create_dir_all(d).unwrap();
        }
        store::save_json(&ws.comp_json(), &crate::model::Comp { slug: "rt".into(), ..Default::default() }).unwrap();
        store::save_json(&ws.state_json(), &crate::model::State { champion: Some(crate::model::Champion { exp: "e0002".into(), holdout: 0.9, lb: None }), ..Default::default() }).unwrap();
        ws
    }

    fn file(p: &Path, body: &str, age_days: u64) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
        set_age(p, age_days);
    }

    #[test]
    fn compresses_deletes_and_keeps_the_champion() {
        let d = tempfile::tempdir().unwrap();
        let ws = ws(d.path());
        let big = "x".repeat(10_000);
        file(&ws.runs_dir().join("e0001/r0/transcript.jsonl"), &big, 8);
        file(&ws.runs_dir().join("e0001/r0/stderr.log"), &big, 61);
        file(&ws.runs_dir().join("e0002/r0/transcript.jsonl"), &big, 90);
        file(&ws.runs_dir().join("e0003/r0/transcript.jsonl"), &big, 1);
        file(&ws.runs_dir().join("strategist-20261101-000000/transcript.jsonl"), &big, 70);
        file(&ws.jobs_dir().join("e0001/smoke/push/main.py"), "code", 4);
        set_age(&ws.jobs_dir().join("e0001/smoke/push"), 4);
        file(&ws.jobs_dir().join("e0003/full/push/main.py"), "code", 1);
        set_age(&ws.jobs_dir().join("e0003/full/push"), 1);
        file(&ws.jobs_dir().join("e0001/smoke/out/log.txt"), "log", 30);
        let r = sweep_ws(&ws, &Policy::default(), SystemTime::now());
        assert_eq!((r.compressed, r.deleted, r.builds), (1, 2, 1), "{r:?}");
        assert!(ws.runs_dir().join("e0001/r0/transcript.jsonl.gz").exists());
        assert!(!ws.runs_dir().join("e0001/r0/stderr.log").exists());
        assert!(ws.runs_dir().join("e0002/r0/transcript.jsonl").exists(), "the champion's run is kept");
        assert!(ws.runs_dir().join("e0003/r0/transcript.jsonl").exists(), "recent runs stay as they are");
        assert!(!ws.jobs_dir().join("e0001/smoke/push").exists());
        assert!(ws.jobs_dir().join("e0003/full/push").exists());
        assert!(ws.jobs_dir().join("e0001/smoke/out/log.txt").exists(), "kernel outputs are the cap's business");
        // The gzip round-trips.
        let gz = std::fs::read(ws.runs_dir().join("e0001/r0/transcript.jsonl.gz")).unwrap();
        let mut s = String::new();
        use std::io::Read;
        flate2::read::GzDecoder::new(&gz[..]).read_to_string(&mut s).unwrap();
        assert_eq!(s, big);
        // A second sweep 61 days on deletes the gz too.
        let later = SystemTime::now() + days(60);
        let r2 = sweep_ws(&ws, &Policy::default(), later);
        assert!(!ws.runs_dir().join("e0001/r0/transcript.jsonl.gz").exists(), "{r2:?}");
    }

    #[test]
    fn only_this_homes_worker_sessions_are_touched() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path().join("share/kaggle-harness");
        let projects = d.path().join("claude/projects");
        let mine = projects.join(format!("{}-titanic-work", mangle(&home.join("comps"))));
        let e2e = projects.join(format!("{}-titanic-work", mangle(&d.path().join("share/kaggle-harness-e2e/comps"))));
        let user = projects.join("-home-u-Desktop-myproject");
        for (dir, age) in [(&mine, 70), (&e2e, 70), (&user, 70)] {
            file(&dir.join("old.jsonl"), "{}", age);
        }
        file(&mine.join("mid.jsonl"), "{\"a\":1}", 10);
        file(&mine.join("keep.jsonl"), "{}", 70);
        let keep: HashSet<String> = ["keep".to_string()].into_iter().collect();
        let r = sweep_sessions(&home, &projects, &keep, &Policy::default(), SystemTime::now());
        assert_eq!(r.sessions, 2, "{r:?}");
        assert!(!mine.join("old.jsonl").exists());
        assert!(mine.join("mid.jsonl.gz").exists());
        assert!(mine.join("keep.jsonl").exists(), "a protected run's session stays");
        assert!(e2e.join("old.jsonl").exists(), "another instance's sessions are not this home's");
        assert!(user.join("old.jsonl").exists(), "the user's own sessions are never touched");
    }
}
