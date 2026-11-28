//! Filesystem layout: the harness home, competition workspaces and the runtime dir.

use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};

/// `$HK_HOME`, or `~/.local/share/kaggle-harness`.
pub fn hk_home() -> PathBuf {
    if let Ok(h) = std::env::var("HK_HOME") {
        return PathBuf::from(h);
    }
    home_dir().join(".local/share/kaggle-harness")
}

pub fn home_dir() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into()))
}

/// Per-user runtime dir for sockets and worker run files: `$XDG_RUNTIME_DIR/hk`.
pub fn runtime_dir() -> PathBuf {
    match std::env::var("XDG_RUNTIME_DIR") {
        Ok(d) => PathBuf::from(d).join("hk"),
        Err(_) => std::env::temp_dir().join(format!("hk-{}", whoami_uid())),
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
