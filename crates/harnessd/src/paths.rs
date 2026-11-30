//! Filesystem layout: the harness home, competition workspaces and the runtime dir.

use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};

/// The instance name (G50): `HK_INSTANCE` (the CLI's `--instance` sets it), validated; None for
/// the default instance. An instance has its own unit (`hk-<name>.service`), harness home
/// (`~/.local/share/kaggle-harness-<name>`), socket dir (`$XDG_RUNTIME_DIR/hk-<name>/`) and
/// worker scope names (`hkx-<name>-*.scope`), so a test service never touches the real one.
pub fn instance() -> Option<String> {
    let v = std::env::var("HK_INSTANCE").ok()?;
    let v = v.trim().to_string();
    if v.is_empty() || v == "default" {
        return None;
    }
    valid_instance(&v).then_some(v)
}

pub fn valid_instance(v: &str) -> bool {
    !v.is_empty() && v.len() <= 20 && v.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()) && v != "alert"
}

/// `$HK_HOME`, else `~/.local/share/kaggle-harness[-<instance>]`.
pub fn hk_home() -> PathBuf {
    if let Ok(h) = std::env::var("HK_HOME") {
        if !h.is_empty() {
            return PathBuf::from(h);
        }
    }
    // Tests never see the real harness home: without HK_HOME they get a scratch one.
    #[cfg(test)]
    {
        static T: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
        return T.get_or_init(|| std::env::temp_dir().join(format!("hk-test-home-{}", std::process::id()))).clone();
    }
    #[allow(unreachable_code)]
    match instance() {
        Some(i) => home_dir().join(format!(".local/share/kaggle-harness-{i}")),
        None => home_dir().join(".local/share/kaggle-harness"),
    }
}

/// The default home of an instance (ignores HK_HOME). Pure.
pub fn instance_home(home: &Path, instance: Option<&str>) -> PathBuf {
    match instance {
        Some(i) => home.join(format!(".local/share/kaggle-harness-{i}")),
        None => home.join(".local/share/kaggle-harness"),
    }
}

pub fn home_dir() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into()))
}

/// Per-user runtime dir for sockets and worker run files: `$HK_RUNTIME_DIR`, else
/// `$XDG_RUNTIME_DIR/hk[-<instance>]`.
pub fn runtime_dir() -> PathBuf {
    if let Ok(d) = std::env::var("HK_RUNTIME_DIR") {
        if !d.is_empty() {
            return PathBuf::from(d);
        }
    }
    let name = match instance() {
        Some(i) => format!("hk-{i}"),
        None => "hk".to_string(),
    };
    match std::env::var("XDG_RUNTIME_DIR") {
        Ok(d) => PathBuf::from(d).join(name),
        Err(_) => std::env::temp_dir().join(format!("{name}-{}", whoami_uid())),
    }
}

/// Worker scope unit prefix: "hk-" for the default instance, "hkx-<instance>-" otherwise
/// (disjoint: `hk-*.scope` never matches another instance's workers).
pub fn scope_prefix() -> String {
    match instance() {
        Some(i) => format!("hkx-{i}-"),
        None => "hk-".to_string(),
    }
}

/// The user slice every worker and helper scope of this instance runs in: `hk.slice`, or
/// `hkx-<instance>.slice` (a test instance; tests use `hkx-cargotest.slice`). It holds the
/// whole harness's share (docs/adaptive-compute.md §1.1).
pub fn hk_slice() -> String {
    match instance() {
        Some(i) => format!("hkx-{i}.slice"),
        None if cfg!(test) => "hkx-cargotest.slice".to_string(),
        None => "hk.slice".to_string(),
    }
}

/// The cgroup path of a user slice under `user@<uid>.service` (a dash nests: `a-b.slice` lives
/// in `a.slice/a-b.slice`). Relative to the cgroup root. Pure.
pub fn slice_rel(uid: u32, slice: &str) -> PathBuf {
    let mut p = PathBuf::from(format!("user.slice/user-{uid}.slice/user@{uid}.service"));
    let stem = slice.trim_end_matches(".slice");
    let parts: Vec<&str> = stem.split('-').collect();
    for i in 1..=parts.len() {
        p.push(format!("{}.slice", parts[..i].join("-")));
    }
    p
}

/// The glob for this instance's worker scopes.
pub fn scope_glob() -> String {
    format!("{}*.scope", scope_prefix())
}

/// Is this unit one of this instance's worker scopes?
pub fn is_my_scope(unit: &str) -> bool {
    unit.starts_with(&scope_prefix()) && unit.ends_with(".scope")
}

/// Any harness worker scope, of any instance (the control socket refuses peers inside one).
pub fn is_any_worker_scope(seg: &str) -> bool {
    (seg.starts_with("hk-") || seg.starts_with("hkx-")) && seg.ends_with(".scope")
}

/// The systemd unit of this instance.
pub fn unit_name() -> String {
    match instance() {
        Some(i) => format!("hk-{i}.service"),
        None => "hk.service".to_string(),
    }
}

pub fn alert_unit_name() -> String {
    match instance() {
        Some(i) => format!("hk-{i}-alert.service"),
        None => "hk-alert.service".to_string(),
    }
}

fn whoami_uid() -> String {
    std::env::var("UID").unwrap_or_else(|_| "user".into())
}

/// One competition workspace: `<hk_home>/comps/<slug>/`.
#[derive(Clone, Debug)]
pub struct Ws {
    pub slug: String,
    pub root: PathBuf,
}

impl Ws {
    pub fn path_for(slug: &str) -> PathBuf {
        hk_home().join("comps").join(slug)
    }

    pub fn open(slug: &str) -> Result<Ws> {
        validate_slug(slug)?;
        let root = Self::path_for(slug);
        if !root.join("comp.json").exists() {
            bail!("no competition workspace '{slug}' (expected {})", root.display());
        }
        Ok(Ws { slug: slug.to_string(), root })
    }

    pub fn create(slug: &str) -> Result<Ws> {
        validate_slug(slug)?;
        let root = Self::path_for(slug);
        if root.join("comp.json").exists() {
            bail!("workspace '{slug}' already exists at {}", root.display());
        }
        let ws = Ws { slug: slug.to_string(), root };
        for d in [ws.split_dir(), ws.work_dir(), ws.raw_dir(), ws.jobs_dir(), ws.cards_dir(), ws.runs_dir()] {
            std::fs::create_dir_all(&d).with_context(|| format!("create {}", d.display()))?;
        }
        Ok(ws)
    }

    pub fn comp_json(&self) -> PathBuf { self.root.join("comp.json") }
    pub fn mission_md(&self) -> PathBuf { self.root.join("mission.md") }
    pub fn plan_json(&self) -> PathBuf { self.root.join("plan.json") }
    pub fn state_json(&self) -> PathBuf { self.root.join("state.json") }
    pub fn ledger(&self) -> PathBuf { self.root.join("ledger.jsonl") }
    pub fn events(&self) -> PathBuf { self.root.join("events.jsonl") }
    pub fn gates(&self) -> PathBuf { self.root.join("gates.jsonl") }
    pub fn jobs(&self) -> PathBuf { self.root.join("jobs.jsonl") }
    /// Harness-only: holdout ids, folds, holdout labels. Never visible to workers.
    pub fn split_dir(&self) -> PathBuf { self.root.join("split") }
    /// The only worker-visible directory.
    pub fn work_dir(&self) -> PathBuf { self.root.join("work") }
    /// Harness-owned files workers may read (read-only bind): the shared tooling library.
    pub fn shared_dir(&self) -> PathBuf { self.root.join("shared") }
    pub fn exp_dir(&self, exp: &str) -> PathBuf { self.work_dir().join(exp) }
    /// Labelled sample of non-holdout rows for local tests (worker-visible).
    pub fn sample_dir(&self) -> PathBuf { self.work_dir().join("_sample") }
    pub fn raw_dir(&self) -> PathBuf { self.root.join("raw") }
    /// Kernel build dirs and fetched outputs, one subdir per job.
    pub fn jobs_dir(&self) -> PathBuf { self.root.join("jobs") }
    pub fn cards_dir(&self) -> PathBuf { self.root.join("cards") }
    /// Worker run files: settings, system prompt, transcripts.
    pub fn runs_dir(&self) -> PathBuf { self.root.join("runs") }
}

pub fn validate_slug(slug: &str) -> Result<()> {
    let ok = !slug.is_empty()
        && slug.len() <= 40
        && slug.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !slug.starts_with('-');
    if !ok {
        bail!("invalid slug '{slug}': use lowercase letters, digits and '-' (max 40)");
    }
    Ok(())
}

pub fn ensure_dir(p: &Path) -> Result<()> {
    std::fs::create_dir_all(p).with_context(|| format!("create {}", p.display()))
}

/// Worker jails hide the whole home directory (ssh keys, gh/git credentials, cloud configs,
/// browser profiles, keyrings, other projects) and re-expose only what a worker needs,
/// read-only: the claude binary, user-installed tools and Python packages.
/// `~/.claude` and `~/.claude.json` are bound read-write by the engine itself.
pub fn home_ro_allowlist() -> Vec<PathBuf> {
    let h = home_dir();
    [".local/share/claude", ".local/bin", ".local/lib"]
        .iter()
        .map(|p| h.join(p))
        .filter(|p| p.exists())
        .collect()
}

/// Start time of a process (clock ticks since boot, `/proc/<pid>/stat` field 22), or None.
pub fn proc_start(pid: u32) -> Option<u64> {
    let s = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The command name (field 2) may contain spaces and parentheses: split after the last ')'.
    let rest = &s[s.rfind(')')? + 1..];
    rest.split_whitespace().nth(19)?.parse().ok()
}

/// This process's start time (cached).
pub fn my_start() -> u64 {
    static S: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *S.get_or_init(|| proc_start(std::process::id()).unwrap_or(0))
}

/// Is `pid` alive *and* the same process (G30)? A pid reused after a reboot has another start
/// time. `start` None (an old record) falls back to the pid alone.
pub fn pid_alive_since(pid: u32, start: Option<u64>) -> bool {
    if pid == 0 {
        return false;
    }
    match (proc_start(pid), start) {
        (None, _) => false,
        (Some(_), None) => true,
        (Some(now), Some(then)) => now == then,
    }
}

/// A worker-written file the harness is about to read (it runs outside the sandbox and would
/// follow symlinks): the experiment folder must be a real directory, the file a regular file
/// (neither a symlink), and its resolved path inside that folder. Returns the resolved path.
/// Without this a symlink to the secrets store would hand hidden salts to a kernel or a reply.
/// Read a file without following a symlink at its last component and without blocking on a
/// FIFO; the descriptor must be a regular file under `max` bytes. Returns the bytes and the path
/// the open descriptor really names (`/proc/self/fd`), so a parent swapped for a symlink shows.
pub fn read_nofollow(path: &std::path::Path, max: u64) -> anyhow::Result<(PathBuf, Vec<u8>)> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::AsRawFd;
    let f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
        .map_err(|e| if e.raw_os_error() == Some(libc::ELOOP) { anyhow::anyhow!("{} is a symlink (refused)", path.display()) } else { anyhow::anyhow!("{}: {e}", path.display()) })?;
    let m = f.metadata()?;
    if !m.file_type().is_file() {
        anyhow::bail!("{} is not a regular file", path.display());
    }
    if m.len() > max {
        anyhow::bail!("{} is over {} KB", path.display(), max / 1000);
    }
    let real = std::fs::read_link(format!("/proc/self/fd/{}", f.as_raw_fd()))?;
    let mut buf = Vec::with_capacity(m.len() as usize);
    f.take(max + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > max {
        anyhow::bail!("{} is over {} KB", path.display(), max / 1000);
    }
    Ok((real, buf))
}

/// `worker_file`, then the read itself from one descriptor (audit #4: a check by path and a
/// second open by path let a worker swap in a symlink between the two). The bytes returned are
/// those of a regular file whose real path lies inside the experiment folder.
pub fn read_worker_file(ws: &Ws, exp: &str, path: &std::path::Path, max: u64) -> anyhow::Result<String> {
    worker_file(ws, exp, path)?;
    let (real, buf) = read_nofollow(path, max)?;
    let root = std::fs::canonicalize(ws.exp_dir(exp))?;
    if !real.starts_with(&root) || !real.starts_with(std::fs::canonicalize(ws.work_dir())?) {
        anyhow::bail!("{} resolves outside {exp}/", path.display());
    }
    String::from_utf8(buf).map_err(|_| anyhow::anyhow!("{} is not UTF-8 text", path.display()))
}

pub fn worker_file(ws: &Ws, exp: &str, path: &std::path::Path) -> anyhow::Result<PathBuf> {
    let exp_dir = ws.exp_dir(exp);
    let dm = std::fs::symlink_metadata(&exp_dir).map_err(|e| anyhow::anyhow!("{exp}/: {e}"))?;
    if !dm.file_type().is_dir() {
        anyhow::bail!("{exp}/ is not a plain folder");
    }
    let fm = std::fs::symlink_metadata(path).map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
    if !fm.file_type().is_file() {
        anyhow::bail!("{} is not a regular file (symlinks are refused)", path.display());
    }
    let real = std::fs::canonicalize(path)?;
    let root = std::fs::canonicalize(&exp_dir)?;
    if !real.starts_with(&root) || !real.starts_with(std::fs::canonicalize(ws.work_dir())?) {
        anyhow::bail!("{} resolves outside {exp}/", path.display());
    }
    Ok(real)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_reads_refuse_symlinks_and_fifos() {
        let d = tempfile::tempdir().unwrap();
        let ws = Ws { slug: "rw".into(), root: d.path().to_path_buf() };
        let exp = ws.exp_dir("e1");
        std::fs::create_dir_all(&exp).unwrap();
        std::fs::write(exp.join("a.py"), "x = 1\n").unwrap();
        assert_eq!(read_worker_file(&ws, "e1", &exp.join("a.py"), 1000).unwrap(), "x = 1\n");
        let secret = d.path().join("salts.jsonl");
        std::fs::write(&secret, "SECRET").unwrap();
        std::os::unix::fs::symlink(&secret, exp.join("b.py")).unwrap();
        assert!(read_worker_file(&ws, "e1", &exp.join("b.py"), 1000).is_err());
        assert!(read_nofollow(&exp.join("b.py"), 1000).unwrap_err().to_string().contains("symlink"));
        let fifo = exp.join("c.py");
        let cs = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(cs.as_ptr(), 0o600) }, 0);
        assert!(read_nofollow(&fifo, 1000).unwrap_err().to_string().contains("not a regular file"), "no hang on a FIFO");
        assert!(read_worker_file(&ws, "e1", &exp.join("a.py"), 3).unwrap_err().to_string().contains("over"));
    }
}
