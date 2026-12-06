//! Git/GitHub integration: the harness commits its own state to a `harness` branch of the
//! user's private competition repo, under `<prefix>/` only. Runs outside the worker jail.
//! Never force-pushes, never touches the user's other branches or files, never changes git config.

use crate::model::{LedgerRow, State, TransferPoint};
use crate::paths::{hk_home, Ws};
use crate::store;
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

pub const MAX_FILE_BYTES: u64 = 5 * 1024 * 1024;
pub const BAD_EXTENSIONS: &[&str] = &[
    "csv", "tsv", "parquet", "feather", "npy", "npz", "pkl", "pickle", "joblib", "h5", "hdf5", "pt", "pth", "ckpt", "onnx",
    "zip", "gz", "tar", "7z", "bin", "safetensors",
];
/// Exact (lowercase) file names; entries ending in `*` are prefix matches, starting with `*` suffix matches.
pub const BAD_NAMES: &[&str] = &["kaggle.json", "access_token", ".env", "*.pem", "id_rsa*", "credentials*"];
/// (label, regex) content patterns.
pub const SECRET_PATTERNS: &[(&str, &str)] = &[
    ("GitHub token", r"(ghp_|gho_|github_pat_)[A-Za-z0-9_]{10,}"),
    ("Slack token", r"xox[abprs]-[A-Za-z0-9-]{8,}"),
    ("Kaggle token", r"KGAT_[A-Za-z0-9]{8,}"),
    ("AWS access key", r"AKIA[0-9A-Z]{16}"),
    ("private key", r"-----BEGIN [A-Z ]*PRIVATE KEY-----"),
];
pub const HOLDOUT_MARKER: &str = "holdout_labels";
pub const SPLIT_DIR: &str = "split";
const GIT_TIMEOUT: u64 = 120;
const PUSH_TIMEOUT: u64 = 300;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct GitCfg {
    pub remote: String,
    #[serde(default = "d_branch")]
    pub branch: String,
    #[serde(default = "d_prefix")]
    pub prefix: String,
    #[serde(default = "d_push")]
    pub push_every_min: u32,
}
fn d_branch() -> String { "harness".into() }
fn d_prefix() -> String { "hk".into() }
fn d_push() -> u32 { 60 }

impl GitCfg {
    pub fn new(remote: &str) -> GitCfg {
        GitCfg { remote: remote.into(), branch: d_branch(), prefix: d_prefix(), push_every_min: d_push() }
    }
}

pub fn cfg_path(ws: &Ws) -> PathBuf { ws.root.join("git.json") }
pub fn load(ws: &Ws) -> Result<Option<GitCfg>> {
    let p = cfg_path(ws);
    if !p.exists() {
        return Ok(None);
    }
    Ok(Some(store::load_json(&p)?))
}
pub fn save(ws: &Ws, c: &GitCfg) -> Result<()> { store::save_json(&cfg_path(ws), c) }
pub fn repo_dir(ws: &Ws) -> PathBuf { ws.root.join("repo") }
fn commits_path(ws: &Ws) -> PathBuf { ws.root.join("commits.jsonl") }
fn push_state_path(ws: &Ws) -> PathBuf { ws.root.join("git_push.json") }
fn push_fail_path(ws: &Ws) -> PathBuf { ws.root.join("git_push_fail.json") }

/// A streak of failed pushes (G21): retries back off, one notification per streak.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct PushFail {
    pub streak: u32,
    pub first: Option<chrono::DateTime<chrono::Utc>>,
    pub last: Option<chrono::DateTime<chrono::Utc>>,
    pub next_at: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default)]
    pub error: String,
}

/// Wait before retry number `streak + 1`: 5 min, doubling, capped at 60 min. Pure.
pub fn push_backoff(streak: u32) -> chrono::Duration {
    let m = 5i64.saturating_mul(1i64 << streak.saturating_sub(1).min(10));
    chrono::Duration::minutes(m.min(60))
}

pub fn push_fail(ws: &Ws) -> Option<PushFail> {
    store::load_json(&push_fail_path(ws)).ok()
}

/// Inside a failure streak's backoff window?
pub fn push_backing_off(ws: &Ws, now: chrono::DateTime<chrono::Utc>) -> Option<chrono::DateTime<chrono::Utc>> {
    push_fail(ws).and_then(|f| f.next_at).filter(|t| *t > now)
}

/// Record a failed push; returns true for the first failure of a streak (notify once).
pub fn record_push_fail(ws: &Ws, err: &str, now: chrono::DateTime<chrono::Utc>) -> bool {
    let mut f = push_fail(ws).unwrap_or_default();
    f.streak += 1;
    f.first.get_or_insert(now);
    f.last = Some(now);
    f.next_at = Some(now + push_backoff(f.streak));
    f.error = err.chars().take(500).collect();
    let _ = store::save_json(&push_fail_path(ws), &f);
    f.streak == 1
}

fn ensure_parent(p: &Path) -> Result<()> {
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d).with_context(|| format!("create {}", d.display()))?;
    }
    Ok(())
}

// ---------- process helpers ----------

struct Out {
    ok: bool,
    code: i32,
    stdout: String,
    stderr: String,
}

async fn exec(dir: Option<&Path>, prog: &str, args: &[&str], secs: u64) -> Result<Out> {
    let mut c = tokio::process::Command::new(prog);
    c.args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GH_PROMPT_DISABLED", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if std::env::var_os("GIT_SSH_COMMAND").is_none() {
        c.env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes -o ConnectTimeout=20");
    }
    if let Some(d) = dir {
        c.current_dir(d);
    }
    let fut = c.output();
    let o = tokio::time::timeout(Duration::from_secs(secs), fut)
        .await
        .map_err(|_| anyhow!("`{prog} {}` timed out after {secs}s", args.join(" ")))?
        .with_context(|| format!("spawn {prog}"))?;
    Ok(Out {
        ok: o.status.success(),
        code: o.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&o.stdout).trim().to_string(),
        stderr: String::from_utf8_lossy(&o.stderr).trim().to_string(),
    })
}

async fn git(dir: &Path, args: &[&str]) -> Result<String> {
    git_t(dir, args, GIT_TIMEOUT).await
}
async fn git_t(dir: &Path, args: &[&str], secs: u64) -> Result<String> {
    let o = exec(Some(dir), "git", args, secs).await?;
    if !o.ok {
        bail!("git {} failed ({}): {}", args.join(" "), o.code, if o.stderr.is_empty() { &o.stdout } else { &o.stderr });
    }
    Ok(o.stdout)
}

// ---------- remote parsing ----------

/// (owner, name) from `git@github.com:o/n.git`, `ssh://git@github.com/o/n`, `https://github.com/o/n(.git)`,
/// `github.com/o/n` or `o/n`.
pub fn parse_remote(remote: &str) -> Option<(String, String)> {
    let s = remote.trim().trim_end_matches('/');
    let path = if let Some(r) = s.strip_prefix("git@github.com:") {
        r.to_string()
    } else {
        let mut t = s;
        for p in ["ssh://", "https://", "http://", "git://"] {
            if let Some(r) = t.strip_prefix(p) {
                t = r;
                break;
            }
        }
        let t = t.strip_prefix("git@").unwrap_or(t);
        if let Some(r) = t.strip_prefix("github.com/").or_else(|| t.strip_prefix("github.com:")) {
            r.to_string()
        } else if t.len() != s.len() || t.contains(':') || t.starts_with('/') || t.starts_with('.') {
            return None; // some other host / local path
        } else {
            t.to_string()
        }
    };
    let path = path.trim_end_matches(".git");
    let mut it = path.split('/');
    let (o, n) = (it.next()?, it.next()?);
    if it.next().is_some() || o.is_empty() || n.is_empty() {
        return None;
    }
    let ok = |x: &str| x.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
    if !ok(o) || !ok(n) {
        return None;
    }
    Some((o.into(), n.into()))
}

fn clone_url(remote: &str) -> String {
    match parse_remote(remote) {
        Some((o, n)) if !remote.contains("://") && !remote.starts_with("git@") => format!("https://github.com/{o}/{n}.git"),
        _ => remote.trim().to_string(),
    }
}

fn is_local_remote(remote: &str) -> bool {
    remote.starts_with("file://") || remote.starts_with('/')
}

fn cache_name(remote: &str) -> String {
    if let Some((o, n)) = parse_remote(remote) {
        return format!("{o}__{n}.git");
    }
    let trimmed = remote.trim().trim_end_matches('/').trim_end_matches(".git");
    let parts: Vec<&str> = trimmed.rsplit('/').take(2).collect();
    let base: String = format!("{}__{}", parts.get(1).unwrap_or(&"local"), parts.first().unwrap_or(&"repo"))
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
        .collect();
    format!("{base}-{}.git", &store::sha256_hex(remote.as_bytes())[..8])
}

/// True if the GitHub repo is private (or internal). Errors if the remote isn't a GitHub repo or `gh` fails.
pub async fn is_private(remote: &str) -> Result<bool> {
    let (o, n) = parse_remote(remote).ok_or_else(|| anyhow!("cannot verify privacy: '{remote}' is not a GitHub repo"))?;
    let slug = format!("{o}/{n}");
    let out = exec(None, "gh", &["repo", "view", &slug, "--json", "visibility"], 60).await?;
    if !out.ok {
        bail!("gh repo view {slug} failed: {}", out.stderr);
    }
    let v: serde_json::Value = serde_json::from_str(&out.stdout).context("parse gh output")?;
    let vis = v.get("visibility").and_then(|x| x.as_str()).unwrap_or("").to_ascii_uppercase();
    Ok(vis == "PRIVATE" || vis == "INTERNAL")
}

async fn require_private(remote: &str) -> Result<()> {
    // G20: a local bare repository (`file://…` or an absolute path) never leaves the machine.
    if is_local_remote(remote) {
        return Ok(());
    }
    if !is_private(remote).await? {
        bail!("refusing: {remote} is not a private repository");
    }
    Ok(())
}

// ---------- link ----------

const GITIGNORE: &str = "# written by the kaggle harness\ndata/\npreds/\nlogs/\n";

pub async fn link(ws: &Ws, remote: &str) -> Result<String> {
    link_inner(ws, remote, true, &hk_home()).await
}

async fn link_inner(ws: &Ws, remote: &str, check_private: bool, home: &Path) -> Result<String> {
    if check_private {
        require_private(remote).await?;
    }
    let cfg = GitCfg::new(&clone_url(remote));
    let cache = home.join("git").join(cache_name(remote));
    ensure_parent(&cache)?;
    if !cache.join("HEAD").exists() {
        std::fs::create_dir_all(&cache)?;
        git(&cache, &["init", "--bare", "-q"]).await?;
        git(&cache, &["remote", "add", "origin", &cfg.remote]).await?;
        git(&cache, &["config", "remote.origin.fetch", "+refs/heads/*:refs/remotes/origin/*"]).await?;
    } else {
        git(&cache, &["remote", "set-url", "origin", &cfg.remote]).await?;
    }
    let mut fetch = vec!["fetch", "-q", "--prune", "origin"];
    if !is_local_remote(&cfg.remote) {
        fetch.push("--filter=blob:limit=5m");
    }
    git_t(&cache, &fetch, PUSH_TIMEOUT).await?;

    let rd = repo_dir(ws);
    let branch = cfg.branch.clone();
    let remote_branch = format!("refs/remotes/origin/{branch}");
    let has_remote_branch = exec(Some(&cache), "git", &["rev-parse", "--verify", "--quiet", &remote_branch], 30).await?.ok;
    let mut summary = String::new();
    if rd.join(".git").exists() {
        summary.push_str(&format!("worktree already present at {}\n", rd.display()));
    } else {
        if rd.exists() && std::fs::read_dir(&rd)?.next().is_some() {
            bail!("{} exists and is not empty", rd.display());
        }
        let _ = git(&cache, &["worktree", "prune"]).await;
        let rdp = rd.to_string_lossy().to_string();
        if has_remote_branch {
            git(&cache, &["worktree", "add", "-q", "-B", &branch, &rdp, &remote_branch]).await?;
            summary.push_str(&format!("tracking existing origin/{branch}\n"));
        } else if remote_is_empty(&cache).await? {
            // A brand-new repository with no commits: the harness branch starts as an orphan
            // (its first push creates it; the default branch stays the user's to create).
            git(&cache, &["worktree", "add", "-q", "--orphan", "-b", &branch, &rdp]).await?;
            summary.push_str(&format!("empty remote: started {branch} as a new branch\n"));
        } else {
            let def = default_branch(&cache).await?;
            let start = format!("refs/remotes/origin/{def}");
            git(&cache, &["worktree", "add", "-q", "--no-track", "-B", &branch, &rdp, &start]).await?;
            summary.push_str(&format!("created branch {branch} from origin/{def}\n"));
        }
    }
    save(ws, &cfg)?;
    let ignore = rd.join(&cfg.prefix).join(".gitignore");
    ensure_parent(&ignore)?;
    if !ignore.exists() {
        std::fs::write(&ignore, GITIGNORE)?;
    }
    summary.push_str(&format!("linked {} -> {} (branch {branch}, prefix {}/)", cfg.remote, rd.display(), cfg.prefix));
    Ok(summary)
}

/// The remote has no branches at all (a repository created without a README).
async fn remote_is_empty(cache: &Path) -> Result<bool> {
    let o = exec(Some(cache), "git", &["ls-remote", "--heads", "origin"], GIT_TIMEOUT).await?;
    Ok(o.ok && o.stdout.trim().is_empty())
}

async fn default_branch(cache: &Path) -> Result<String> {
    let o = exec(Some(cache), "git", &["ls-remote", "--symref", "origin", "HEAD"], GIT_TIMEOUT).await?;
    for line in o.stdout.lines() {
        if let Some(r) = line.strip_prefix("ref: refs/heads/") {
            if let Some(b) = r.split_whitespace().next() {
                return Ok(b.to_string());
            }
        }
    }
    for b in ["main", "master"] {
        if exec(Some(cache), "git", &["rev-parse", "--verify", "--quiet", &format!("refs/remotes/origin/{b}")], 30).await?.ok {
            return Ok(b.into());
        }
    }
    bail!("remote has no default branch (empty repo? push an initial commit to it first)")
}

// ---------- sync ----------

fn put(dest: &Path, bytes: &[u8], rel: &str, changed: &mut Vec<String>) -> Result<()> {
    if std::fs::read(dest).map(|b| b == bytes).unwrap_or(false) {
        return Ok(());
    }
    ensure_parent(dest)?;
    std::fs::write(dest, bytes).with_context(|| format!("write {}", dest.display()))?;
    changed.push(rel.to_string());
    Ok(())
}

fn put_file(src: &Path, dest: &Path, rel: &str, changed: &mut Vec<String>) -> Result<()> {
    if !src.is_file() {
        return Ok(());
    }
    put(dest, &std::fs::read(src)?, rel, changed)
}

/// Markdown summary: champion, LB history, last 20 ledger rows. Deterministic (no timestamps of "now").
pub fn readme(slug: &str, state: Option<&State>, rows: &[LedgerRow]) -> String {
    let mut s = format!("# Kaggle harness: {slug}\n\nGenerated by the harness. Do not edit; it is overwritten on every commit.\n\n## Champion\n\n");
    match state.and_then(|st| st.champion.as_ref()) {
        Some(c) => s.push_str(&format!(
            "`{}` holdout {:.5}{}\n",
            c.exp,
            c.holdout,
            c.lb.map(|l| format!(", public LB {l:.5}")).unwrap_or_default()
        )),
        None => s.push_str("none yet\n"),
    }
    s.push_str("\n## Leaderboard history\n\n");
    let transfer: &[TransferPoint] = state.map(|st| st.transfer.as_slice()).unwrap_or(&[]);
    if transfer.is_empty() {
        s.push_str("no submissions scored yet\n");
    } else {
        s.push_str("| exp | holdout | public LB | date |\n|---|---|---|---|\n");
        for t in transfer {
            s.push_str(&format!("| {} | {:.5} | {:.5} | {} |\n", t.exp, t.holdout, t.lb, t.ts.format("%Y-%m-%d")));
        }
    }
    s.push_str("\n## Latest experiments\n\n");
    if rows.is_empty() {
        s.push_str("none yet\n");
    } else {
        s.push_str("| exp | idea | status | holdout | champion |\n|---|---|---|---|---|\n");
        for r in rows.iter().rev().take(20) {
            s.push_str(&format!(
                "| {} | {} | {:?} | {} | {} |\n",
                r.exp,
                r.idea,
                r.status,
                r.holdout.map(|h| format!("{h:.5}")).unwrap_or_else(|| "-".into()),
                if r.champion { "yes" } else { "" }
            ));
        }
    }
    s
}

pub async fn sync_tree(ws: &Ws) -> Result<Vec<String>> {
    let cfg = load(ws)?.ok_or_else(|| anyhow!("git not linked for {}", ws.slug))?;
    let rd = repo_dir(ws);
    if !rd.join(".git").exists() {
        bail!("{} is not a git worktree; run link first", rd.display());
    }
    let pre = cfg.prefix.clone();
    let base = rd.join(&pre);
    let mut changed = vec![];
    put(&base.join(".gitignore"), GITIGNORE.as_bytes(), &format!("{pre}/.gitignore"), &mut changed)?;

    if let Ok(rd_) = std::fs::read_dir(ws.work_dir()) {
        let mut exps: Vec<_> = rd_.flatten().filter(|e| e.path().is_dir()).collect();
        exps.sort_by_key(|e| e.file_name());
        for e in exps {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with('_') || name.starts_with('.') {
                continue;
            }
            put_file(
                &e.path().join("solution.py"),
                &base.join("experiments").join(&name).join("solution.py"),
                &format!("{pre}/experiments/{name}/solution.py"),
                &mut changed,
            )?;
        }
    }
    if let Ok(rd_) = std::fs::read_dir(ws.cards_dir()) {
        let mut cards: Vec<_> = rd_.flatten().filter(|e| e.path().extension().map(|x| x == "json").unwrap_or(false)).collect();
        cards.sort_by_key(|e| e.file_name());
        for e in cards {
            let name = e.file_name().to_string_lossy().to_string();
            put_file(&e.path(), &base.join("cards").join(&name), &format!("{pre}/cards/{name}"), &mut changed)?;
        }
    }
    for (src, name) in [
        (ws.ledger(), "ledger.jsonl"),
        (ws.root.join("ideas.jsonl"), "ideas.jsonl"),
        (ws.root.join("tombstones.jsonl"), "tombstones.jsonl"),
        (ws.root.join("audits.jsonl"), "audits.jsonl"),
        (ws.plan_json(), "plan.json"),
        (ws.mission_md(), "mission.md"),
    ] {
        put_file(&src, &base.join(name), &format!("{pre}/{name}"), &mut changed)?;
    }
    put(&base.join("kit/hk_kit.py"), crate::kernel::KIT_SRC.as_bytes(), &format!("{pre}/kit/hk_kit.py"), &mut changed)?;
    put(&base.join("kit/score_cell.py"), crate::kernel::SCORE_CELL.as_bytes(), &format!("{pre}/kit/score_cell.py"), &mut changed)?;

    let state: Option<State> = if ws.state_json().exists() { store::load_json(&ws.state_json()).ok() } else { None };
    let rows: Vec<LedgerRow> = store::read_jsonl(&ws.ledger()).unwrap_or_default();
    put(&base.join("README.md"), readme(&ws.slug, state.as_ref(), &rows).as_bytes(), &format!("{pre}/README.md"), &mut changed)?;
    Ok(changed)
}

// ---------- scanner ----------

fn name_matches(pat: &str, name: &str) -> bool {
    if let Some(p) = pat.strip_suffix('*') {
        name.starts_with(p)
    } else if let Some(p) = pat.strip_prefix('*') {
        name.ends_with(p)
    } else {
        name == pat
    }
}

/// `files` are paths relative to `repo_dir`. Returns human-readable violations (empty = clean).
pub fn scan_staged(repo_dir: &Path, files: &[String]) -> Vec<String> {
    let pats: Vec<(&str, regex::Regex)> =
        SECRET_PATTERNS.iter().filter_map(|(l, p)| regex::Regex::new(p).ok().map(|r| (*l, r))).collect();
    let mut out = vec![];
    for f in files {
        let p = repo_dir.join(f);
        let lower = f.to_ascii_lowercase();
        let name = lower.rsplit('/').next().unwrap_or(&lower).to_string();
        if lower.split('/').any(|c| c == SPLIT_DIR) {
            out.push(format!("{f}: under {SPLIT_DIR}/ (holdout data)"));
        }
        if let Some(ext) = name.rsplit_once('.').map(|x| x.1) {
            if BAD_EXTENSIONS.contains(&ext) {
                out.push(format!("{f}: data/model extension .{ext}"));
            }
        }
        if BAD_NAMES.iter().any(|b| name_matches(b, &name)) {
            out.push(format!("{f}: credential-like file name"));
        }
        let Ok(md) = std::fs::metadata(&p) else { continue };
        if !md.is_file() {
            continue;
        }
        if md.len() > MAX_FILE_BYTES {
            out.push(format!("{f}: {} bytes exceeds {} byte limit", md.len(), MAX_FILE_BYTES));
            continue;
        }
        let Ok(bytes) = std::fs::read(&p) else { continue };
        let text = String::from_utf8_lossy(&bytes);
        if text.contains(HOLDOUT_MARKER) {
            out.push(format!("{f}: mentions {HOLDOUT_MARKER}"));
        }
        for (label, re) in &pats {
            if re.is_match(&text) {
                out.push(format!("{f}: contains {label}"));
            }
        }
    }
    out
}

// ---------- commit / tag ----------

pub async fn commit(ws: &Ws, message: &str, trailers: &[(&str, &str)]) -> Result<Option<String>> {
    let cfg = load(ws)?.ok_or_else(|| anyhow!("git not linked for {}", ws.slug))?;
    sync_tree(ws).await?;
    let rd = repo_dir(ws);
    let pre = cfg.prefix.as_str();
    git(&rd, &["add", "-A", "--", pre]).await?;
    let names = git(&rd, &["diff", "--cached", "--name-only", "-z"]).await?;
    let files: Vec<String> = names.split('\0').filter(|s| !s.is_empty()).map(String::from).collect();
    if files.is_empty() {
        return Ok(None);
    }
    let viol = scan_staged(&rd, &files);
    if !viol.is_empty() {
        let _ = git(&rd, &["reset", "-q", "--", pre]).await;
        bail!("commit blocked by scanner:\n{}", viol.join("\n"));
    }
    let mut msg = message.trim().to_string();
    if !trailers.is_empty() {
        msg.push_str("\n\n");
        msg.push_str(&trailers.iter().map(|(k, v)| format!("{k}: {v}")).collect::<Vec<_>>().join("\n"));
    }
    git(&rd, &["commit", "-q", "-m", &msg]).await?;
    let sha = git(&rd, &["rev-parse", "HEAD"]).await?;
    let exp = trailers.iter().find(|(k, _)| k.eq_ignore_ascii_case("Hk-Exp")).map(|(_, v)| v.to_string());
    store::append_jsonl(
        &commits_path(ws),
        &json!({"ts": chrono::Utc::now(), "sha": sha, "message": message.lines().next().unwrap_or(""), "exp": exp}),
    )?;
    Ok(Some(sha))
}

/// Latest commit recorded for an experiment.
pub fn exp_commit(ws: &Ws, exp: &str) -> Option<String> {
    let rows: Vec<serde_json::Value> = store::read_jsonl(&commits_path(ws)).ok()?;
    rows.iter().rev().find(|r| r.get("exp").and_then(|e| e.as_str()) == Some(exp)).and_then(|r| r.get("sha")?.as_str().map(String::from))
}

/// Tag `<prefix>/<name>` at `sha` (annotated). Existing tags are left alone (published tags are immutable).
pub async fn tag(ws: &Ws, name: &str, sha: &str) -> Result<()> {
    let cfg = load(ws)?.ok_or_else(|| anyhow!("git not linked for {}", ws.slug))?;
    let clean: String = name
        .trim_matches('/')
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || "-_./".contains(c) { c } else { '-' })
        .collect();
    let clean = clean.strip_prefix(&format!("{}/", cfg.prefix)).unwrap_or(&clean).to_string();
    if clean.is_empty() || clean.contains("..") {
        bail!("bad tag name '{name}'");
    }
    let full = format!("{}/{}", cfg.prefix, clean);
    let rd = repo_dir(ws);
    if exec(Some(&rd), "git", &["rev-parse", "--verify", "--quiet", &format!("refs/tags/{full}")], 30).await?.ok {
        return Ok(());
    }
    git(&rd, &["tag", "-a", "-m", &full, &full, sha]).await?;
    Ok(())
}

// ---------- push ----------

pub async fn push(ws: &Ws, reason: &str) -> Result<String> {
    push_inner(ws, reason, true).await
}

async fn push_inner(ws: &Ws, reason: &str, check_private: bool) -> Result<String> {
    // G21: after a failure, no retry until the backoff ends (5 min doubling to 60 min); the
    // commits wait locally and go with the next successful push.
    if let Some(t) = push_backing_off(ws, chrono::Utc::now()) {
        bail!("push backing off after a failure until {}", t.format("%H:%M UTC"));
    }
    // A new orphan branch (empty remote) has nothing to push until its first commit.
    if !exec(Some(&repo_dir(ws)), "git", &["rev-parse", "--verify", "--quiet", "HEAD"], 30).await?.ok {
        return Ok("nothing to push yet (no commit on the branch)".into());
    }
    let r = push_checked(ws, reason, check_private).await;
    match &r {
        Err(e) => {
            let first = record_push_fail(ws, &e.to_string(), chrono::Utc::now());
            let f = push_fail(ws).unwrap_or_default();
            let _ = crate::ops::event(ws, "git_push_refused", json!({"reason": reason, "error": e.to_string(), "streak": f.streak, "next_at": f.next_at}));
            if first && !cfg!(test) {
                crate::ops::notify("hk: git push refused", &format!("{}: {e}\nRetrying with backoff (5 min, doubling to 60 min); no more messages until it works again.", ws.slug));
            }
        }
        Ok(_) => {
            if let Some(f) = push_fail(ws) {
                let _ = std::fs::remove_file(push_fail_path(ws));
                let _ = crate::ops::event(ws, "git_push_recovered", json!({"failed": f.streak, "since": f.first}));
                if !cfg!(test) {
                    crate::ops::notify_level(crate::slackfmt::Level::Thread, &format!("hk {}: git push works again", ws.slug), &format!("after {} failed attempt(s)", f.streak));
                }
            }
        }
    }
    r
}

async fn push_checked(ws: &Ws, reason: &str, check_private: bool) -> Result<String> {
    let cfg = load(ws)?.ok_or_else(|| anyhow!("git not linked for {}", ws.slug))?;
    let rd = repo_dir(ws);
    if check_private {
        require_private(&cfg.remote).await?;
    }
    git(&rd, &["fetch", "-q", "origin"]).await?;
    let rb = format!("refs/remotes/origin/{}", cfg.branch);
    if exec(Some(&rd), "git", &["rev-parse", "--verify", "--quiet", &rb], 30).await?.ok {
        let a = exec(Some(&rd), "git", &["merge-base", "--is-ancestor", &rb, "HEAD"], 30).await?;
        if !a.ok {
            bail!("remote {} has commits not in local HEAD (diverged); refusing to push", cfg.branch);
        }
    }
    let refspec = format!("HEAD:refs/heads/{}", cfg.branch);
    git_t(&rd, &["push", "-q", "origin", &refspec], PUSH_TIMEOUT).await?;
    let tagspec = format!("refs/tags/{p}/*:refs/tags/{p}/*", p = cfg.prefix);
    let tags_note = match git_t(&rd, &["push", "-q", "origin", &tagspec], PUSH_TIMEOUT).await {
        Ok(_) => "tags pushed".to_string(),
        Err(e) => format!("tag push failed: {e}"),
    };
    let sha = git(&rd, &["rev-parse", "HEAD"]).await?;
    store::save_json(&push_state_path(ws), &json!({"ts": chrono::Utc::now(), "sha": sha, "reason": reason}))?;
    let _ = crate::ops::event(ws, "git_push", json!({"reason": reason, "sha": sha}));
    Ok(format!("pushed {} to {} ({reason}); {tags_note}", &sha[..sha.len().min(10)], cfg.branch))
}

/// True if linked and the last push is older than `push_every_min` (or there was none).
pub fn push_due(ws: &Ws) -> bool {
    let Ok(Some(cfg)) = load(ws) else { return false };
    if push_backing_off(ws, chrono::Utc::now()).is_some() {
        return false;
    }
    let last = store::load_json::<serde_json::Value>(&push_state_path(ws))
        .ok()
        .and_then(|v| v.get("ts")?.as_str().and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()))
        .map(|d| d.with_timezone(&chrono::Utc));
    match last {
        None => true,
        Some(t) => chrono::Utc::now() - t >= chrono::Duration::minutes(cfg.push_every_min as i64),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::*;

    fn sh(dir: &Path, args: &[&str]) -> String {
        let o = std::process::Command::new("git").args(args).current_dir(dir).output().unwrap();
        assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    }

    fn ident() {
        for (k, v) in [
            ("GIT_AUTHOR_NAME", "Test"),
            ("GIT_AUTHOR_EMAIL", "t@example.com"),
            ("GIT_COMMITTER_NAME", "Test"),
            ("GIT_COMMITTER_EMAIL", "t@example.com"),
        ] {
            std::env::set_var(k, v);
        }
    }

    struct Fx {
        _td: tempfile::TempDir,
        ws: Ws,
        remote_url: String,
        bare: PathBuf,
        home: PathBuf,
    }

    fn fixture() -> Fx {
        ident();
        let td = tempfile::tempdir().unwrap();
        let p = td.path();
        let bare = p.join("remote.git");
        std::fs::create_dir_all(&bare).unwrap();
        sh(&bare, &["init", "-q", "--bare", "-b", "main"]);
        let seed = p.join("seed");
        std::fs::create_dir_all(&seed).unwrap();
        sh(&seed, &["init", "-q", "-b", "main"]);
        std::fs::write(seed.join("README.md"), "user readme\n").unwrap();
        sh(&seed, &["add", "."]);
        sh(&seed, &["commit", "-q", "-m", "user commit"]);
        sh(&seed, &["push", "-q", &format!("file://{}", bare.display()), "main"]);
        let root = p.join("ws");
        std::fs::create_dir_all(root.join("work/exp-001")).unwrap();
        std::fs::create_dir_all(root.join("work/_sample")).unwrap();
        std::fs::create_dir_all(root.join("cards")).unwrap();
        std::fs::create_dir_all(root.join("split")).unwrap();
        std::fs::write(root.join("work/exp-001/solution.py"), "print('hi')\n").unwrap();
        std::fs::write(root.join("work/exp-001/preds.csv"), "id,p\n1,0\n").unwrap();
        std::fs::write(root.join("work/_sample/train.csv"), "a\n").unwrap();
        std::fs::write(root.join("split/holdout_ids.json"), "[1]").unwrap();
        std::fs::write(root.join("cards/exp-001.json"), "{}").unwrap();
        std::fs::write(root.join("mission.md"), "# m\n").unwrap();
        std::fs::write(root.join("ledger.jsonl"), "").unwrap();
        let home = p.join("home");
        Fx { remote_url: format!("file://{}", bare.display()), ws: Ws { slug: "t".into(), root }, bare, home, _td: td }
    }

    #[test]
    fn scanner_flags_each_kind() {
        let td = tempfile::tempdir().unwrap();
        let d = td.path();
        let w = |n: &str, c: &str| {
            let p = d.join(n);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, c).unwrap();
            n.to_string()
        };
        let aws = format!("k = AKIA{}", "ABCDEFGHIJKLMNOP");
        let bad = vec![
            w("a.csv", "x"),
            w("m.PKL", "x"),
            w("w.safetensors", "x"),
            w("kaggle.json", "{}"),
            w(".env", "A=1"),
            w("k.pem", "x"),
            w("id_rsa.pub", "x"),
            w("credentials.txt", "x"),
            w("t1.py", &format!("t = '{}{}'", "ghp_", "a".repeat(36))),
            w("t2.py", &format!("t = '{}{}'", "github_pat_", "A1".repeat(20))),
            w("t3.py", &format!("t = '{}{}'", "xoxb-", "1234567890-abcdef")),
            w("t4.py", &format!("t = '{}{}'", "KGAT_", "0123456789abcdef")),
            w("t5.py", &aws),
            w("t6.py", &format!("{} RSA PRIVATE KEY{}", "-----BEGIN", "-----")),
            w("split/ids.json", "[]"),
            w("n.py", "open('holdout_labels.csv')"),
        ];
        for f in &bad {
            assert_eq!(scan_staged(d, std::slice::from_ref(f)).len().min(1), 1, "{f} should be flagged");
        }
        std::fs::write(d.join("big.txt"), vec![b'a'; (MAX_FILE_BYTES + 1) as usize]).unwrap();
        assert!(!scan_staged(d, &["big.txt".into()]).is_empty());
        let ok = vec![w("hk/solution.py", "print(1)"), w("hk/README.md", "# x"), w("hk/ledger.jsonl", "{}"), w("hk/plan.json", "{}")];
        assert!(scan_staged(d, &ok).is_empty());
    }

    #[test]
    fn remote_parsing() {
        let want = Some(("o".to_string(), "n".to_string()));
        for s in [
            "git@github.com:o/n.git",
            "git@github.com:o/n",
            "ssh://git@github.com/o/n.git",
            "https://github.com/o/n",
            "https://github.com/o/n.git/",
            "github.com/o/n",
            "o/n",
        ] {
            assert_eq!(parse_remote(s), want, "{s}");
        }
        assert_eq!(parse_remote("file:///tmp/x.git"), None);
        assert_eq!(parse_remote("https://gitlab.com/o/n"), None);
        assert_eq!(parse_remote("/tmp/o/n"), None);
        assert_eq!(parse_remote("justname"), None);
        assert_eq!(clone_url("o/n"), "https://github.com/o/n.git");
        assert_eq!(clone_url("git@github.com:o/n.git"), "git@github.com:o/n.git");
        assert_eq!(cache_name("o/n"), "o__n.git");
    }

    #[test]
    fn readme_content() {
        let mut st = State::default();
        st.champion = Some(Champion { exp: "exp-003".into(), holdout: 0.9, lb: Some(0.88) });
        st.transfer.push(TransferPoint { exp: "exp-003".into(), holdout: 0.9, lb: 0.88, ts: chrono::Utc::now() });
        let r = readme("titanic", Some(&st), &[]);
        assert!(r.contains("exp-003") && r.contains("0.88000") && r.contains("titanic"));
        let r0 = readme("x", None, &[]);
        assert!(r0.contains("none yet"));
    }

    #[test]
    fn push_due_logic() {
        let fx = fixture();
        assert!(!push_due(&fx.ws)); // not linked
        save(&fx.ws, &GitCfg::new("o/n")).unwrap();
        assert!(push_due(&fx.ws)); // never pushed
        let ts = |m: i64| json!({"ts": chrono::Utc::now() - chrono::Duration::minutes(m)});
        store::save_json(&push_state_path(&fx.ws), &ts(5)).unwrap();
        assert!(!push_due(&fx.ws));
        store::save_json(&push_state_path(&fx.ws), &ts(61)).unwrap();
        assert!(push_due(&fx.ws));
    }

    #[tokio::test]
    async fn end_to_end_local() {
        let fx = fixture();
        let s = link_inner(&fx.ws, &fx.remote_url, false, &fx.home).await.unwrap();
        assert!(s.contains("created branch harness from origin/main"), "{s}");
        let rd = repo_dir(&fx.ws);
        assert_eq!(sh(&rd, &["rev-parse", "--abbrev-ref", "HEAD"]), "harness");
        assert!(rd.join("README.md").exists());

        let sha = commit(&fx.ws, "exp-001 scored", &[("Hk-Exp", "exp-001"), ("Hk-Idea", "idea-1")]).await.unwrap().unwrap();
        assert_eq!(exp_commit(&fx.ws, "exp-001"), Some(sha.clone()));
        let files = sh(&rd, &["ls-tree", "-r", "--name-only", "HEAD"]);
        for f in files.lines() {
            assert!(f == "README.md" || f.starts_with("hk/"), "unexpected path {f}");
        }
        assert!(files.contains("hk/experiments/exp-001/solution.py"));
        assert!(files.contains("hk/cards/exp-001.json"));
        assert!(files.contains("hk/kit/hk_kit.py"));
        assert!(!files.contains(".csv") && !files.contains("split"));
        assert_eq!(std::fs::read_to_string(rd.join("README.md")).unwrap(), "user readme\n");
        assert!(sh(&rd, &["log", "-1", "--format=%B"]).contains("Hk-Exp: exp-001"));
        // unchanged -> no commit
        assert!(commit(&fx.ws, "again", &[]).await.unwrap().is_none());

        // scanner blocks csv and token
        std::fs::write(rd.join("hk/oops.csv"), "a,b\n").unwrap();
        let e = commit(&fx.ws, "bad", &[]).await.unwrap_err().to_string();
        assert!(e.contains("oops.csv"), "{e}");
        assert!(sh(&rd, &["diff", "--cached", "--name-only"]).is_empty());
        std::fs::remove_file(rd.join("hk/oops.csv")).unwrap();
        std::fs::write(rd.join("hk/notes.md"), format!("{}{}", "ghp_", "a".repeat(36))).unwrap();
        assert!(commit(&fx.ws, "bad2", &[]).await.is_err());
        std::fs::remove_file(rd.join("hk/notes.md")).unwrap();

        // tags
        tag(&fx.ws, "champion/exp-001", &sha).await.unwrap();
        tag(&fx.ws, "hk/lb/exp-001-0.88", &sha).await.unwrap();
        tag(&fx.ws, "champion/exp-001", &sha).await.unwrap(); // idempotent
        let tags = sh(&rd, &["tag", "-l"]);
        assert!(tags.contains("hk/champion/exp-001") && tags.contains("hk/lb/exp-001-0.88"), "{tags}");

        // push
        let msg = push_inner(&fx.ws, "test", false).await.unwrap();
        assert!(msg.contains("pushed"), "{msg}");
        assert_eq!(sh(&fx.bare, &["rev-parse", "harness"]), sha);
        assert!(sh(&fx.bare, &["tag", "-l"]).contains("hk/champion/exp-001"));
        assert_eq!(sh(&fx.bare, &["log", "-1", "--format=%s", "main"]), "user commit");
        assert!(!push_due(&fx.ws));

        // new commit fast-forwards
        std::fs::write(fx.ws.root.join("mission.md"), "# changed\n").unwrap();
        let sha2 = commit(&fx.ws, "plan", &[]).await.unwrap().unwrap();
        push_inner(&fx.ws, "ff", false).await.unwrap();
        assert_eq!(sh(&fx.bare, &["rev-parse", "harness"]), sha2);

        // diverge the remote
        let other = fx._td.path().join("other");
        sh(fx._td.path(), &["clone", "-q", &fx.remote_url, other.to_str().unwrap()]);
        sh(&other, &["checkout", "-q", "harness"]);
        std::fs::write(other.join("x.txt"), "x").unwrap();
        sh(&other, &["add", "."]);
        sh(&other, &["commit", "-q", "-m", "someone else"]);
        sh(&other, &["push", "-q", "origin", "harness"]);
        std::fs::write(fx.ws.root.join("mission.md"), "# changed again\n").unwrap();
        commit(&fx.ws, "plan2", &[]).await.unwrap().unwrap();
        let e = push_inner(&fx.ws, "div", false).await.unwrap_err().to_string();
        assert!(e.contains("diverged"), "{e}");
    }

    /// A repository created without a README (no branches): the harness branch starts as an
    /// orphan, commits, and its first push creates it on the remote.
    #[tokio::test]
    async fn link_to_an_empty_remote() {
        let fx = fixture();
        let empty = fx._td.path().join("empty.git");
        std::fs::create_dir_all(&empty).unwrap();
        sh(&empty, &["init", "-q", "--bare", "-b", "main"]);
        let url = format!("file://{}", empty.display());
        let s = link_inner(&fx.ws, &url, false, &fx.home).await.unwrap();
        assert!(s.contains("empty remote"), "{s}");
        // Before the first commit there is nothing to push, and that is not a failure.
        assert!(push_inner(&fx.ws, "early", false).await.unwrap().contains("nothing to push"));
        assert!(push_fail(&fx.ws).is_none());
        let sha = commit(&fx.ws, "exp-001 scored", &[]).await.unwrap().unwrap();
        push_inner(&fx.ws, "first", false).await.unwrap();
        assert_eq!(sh(&empty, &["rev-parse", "harness"]), sha);
        assert!(sh(&empty, &["branch", "--list"]).trim().ends_with("harness"), "only the harness branch exists");
    }

    #[tokio::test]
    async fn link_tracks_existing_remote_branch() {
        let fx = fixture();
        let other = fx._td.path().join("other");
        sh(fx._td.path(), &["clone", "-q", &fx.remote_url, other.to_str().unwrap()]);
        sh(&other, &["checkout", "-q", "-b", "harness"]);
        sh(&other, &["commit", "-q", "--allow-empty", "-m", "prior harness"]);
        sh(&other, &["push", "-q", "origin", "harness"]);
        let s = link_inner(&fx.ws, &fx.remote_url, false, &fx.home).await.unwrap();
        assert!(s.contains("tracking existing"), "{s}");
        assert_eq!(sh(&repo_dir(&fx.ws), &["log", "-1", "--format=%s"]), "prior harness");
        // relink is idempotent
        link_inner(&fx.ws, &fx.remote_url, false, &fx.home).await.unwrap();
    }

    #[tokio::test]
    async fn link_refuses_unverifiable_privacy() {
        let fx = fixture();
        // G20: a local bare repository never leaves the machine: the privacy check passes.
        assert!(link_inner(&fx.ws, &fx.remote_url, true, &fx.home).await.is_ok());
        // Anything else that isn't a verifiable private GitHub repo is refused.
        assert!(require_private("https://gitlab.com/someone/thing.git").await.is_err());
    }

    #[test]
    fn push_backoff_and_one_notice_per_streak() {
        // G21: 5, 10, 20, 40, then 60 min at most.
        let m: Vec<i64> = (1..=7).map(|n| push_backoff(n).num_minutes()).collect();
        assert_eq!(m, vec![5, 10, 20, 40, 60, 60, 60]);
        let fx = fixture();
        let t0 = chrono::Utc::now();
        assert!(record_push_fail(&fx.ws, "diverged", t0), "the first failure of a streak notifies");
        assert!(!record_push_fail(&fx.ws, "diverged", t0), "later ones don't");
        assert!(push_backing_off(&fx.ws, t0 + chrono::Duration::minutes(9)).is_some());
        assert!(push_backing_off(&fx.ws, t0 + chrono::Duration::minutes(11)).is_none());
    }

    #[tokio::test]
    async fn real_is_private() {
        if !crate::testenv::gh_logged_in() {
            return crate::testenv::skip("real_is_private", "gh is not logged in");
        }
        assert!(is_private("Ashok-19/Kaggle-harness").await.unwrap());
        assert!(is_private("git@github.com:Ashok-19/Kaggle-harness.git").await.unwrap());
    }
}
