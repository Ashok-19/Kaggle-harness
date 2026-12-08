//! Worker engine: runs `claude -p` inside the harness bubblewrap jail. OWNER: worker agent B.
//!
//! One call to [`run_worker`] = one `claude -p` process (a new session, or a `--resume` of an
//! existing one for the debug loop). The engine:
//!
//! 1. writes `system.md`, `settings.json` and `mcp.json` into `spec.run_dir`;
//! 2. spawns `bwrap ... -- claude -p --output-format stream-json ...` with a whitelisted
//!    environment (see [`build_command`]);
//! 3. streams stdout to `transcript.jsonl` (stderr to `stderr.log`) and parses it line by line:
//!    `system/init` goes through the fail-closed [`init_check`], `rate_limit_event` and
//!    `result` fill the [`WorkerOutcome`];
//! 4. enforces `spec.timeout` by killing the whole jail.
//!
//! Process-tree kill: bwrap runs with `--unshare-pid --die-with-parent` in its own process
//! group. Killing the group (SIGKILL) takes bwrap down; its in-namespace init then dies
//! (PDEATHSIG) and the kernel kills every process left in the pid namespace, including
//! anything the worker's Bash spawned with `setsid`/`nohup`.

use crate::model::{RateLimit, Usage};
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::time::Instant;

#[derive(Clone, Debug)]
pub struct WorkerSpec {
    pub role: String,
    pub model: String,
    pub effort: String,
    pub system_prompt: String,
    /// The first user message (the brief), or the follow-up message when resuming.
    pub prompt: String,
    /// Built-in tools, e.g. ["Read","Edit","Write","Bash","Glob","Grep"].
    pub tools: Vec<String>,
    /// hk MCP tool names; allowed as `mcp__hk__<name>`.
    pub mcp_tools: Vec<String>,
    pub max_turns: u32,
    /// Worker cwd (the competition's work/ dir).
    pub cwd: PathBuf,
    /// Paths writable inside the jail (besides ~/.claude).
    pub writable: Vec<PathBuf>,
    /// Paths visible read-only inside the jail (e.g. work/ for the auditor).
    pub readonly: Vec<PathBuf>,
    /// Paths replaced by empty tmpfs inside the jail (harness home, ~/.kaggle, ...).
    /// A hidden *file* is masked with `/dev/null` instead. Missing paths are skipped.
    pub hidden: Vec<PathBuf>,
    /// Unix socket served by the running hk process (bound into the jail).
    pub socket: PathBuf,
    /// Resume this session (debug loop) instead of starting a new one.
    pub resume: Option<String>,
    /// Where settings.json, system prompt, mcp config and transcript.jsonl go.
    /// Mounted read-only inside the jail (claude only needs to read the configs).
    pub run_dir: PathBuf,
    pub timeout: Duration,
    /// The `hk` binary. Invoked inside the jail as `<hook_exe> mcp --socket <S> --role <R>`
    /// (the MCP server) and `<hook_exe> hook goal --socket <S> --event <E>` (hooks).
    /// It is ro-bound into the jail at its own path, so it may live under a hidden dir.
    pub hook_exe: PathBuf,
    /// Local compute limits (profile name, limits). None = the profile active at spawn time.
    pub limits: Option<(String, crate::limits::Limits)>,
}

#[derive(Clone, Debug, Default)]
pub struct WorkerOutcome {
    pub session_id: String,
    pub result_text: String,
    pub is_error: bool,
    pub subtype: String,
    pub usage: Usage,
    pub rate_limit: Option<RateLimit>,
    pub transcript: PathBuf,
    /// Set when the fail-closed init check killed the worker.
    pub init_violation: Option<String>,
    /// Context size (input + cache read + cache creation tokens) of the last model call.
    pub last_context_tokens: u64,
    /// When the worker process ended (for the resume-vs-restart decision).
    pub ended_at: Option<chrono::DateTime<chrono::Utc>>,
    /// The Claude usage limit stopped this call (G23): a rejected rate-limit event, the CLI's
    /// limit message, an overage stop, or dispatch already stopped. Not the worker's fault.
    pub usage_limited: bool,
    /// The call ran on extra usage (overage) and was killed (G07).
    pub overage: bool,
    /// The adaptive controller evicted the worker so the user's apps had memory (or the GPU),
    /// or an OOM kill outside the worker's own fault (oomd): checkpoint and requeue, never a
    /// failure and no debug round.
    pub preempted: Option<String>,
}

/// Env vars copied from the hk process into the jail (if set). Everything else is dropped,
/// in particular every `ANTHROPIC_*` and `CLAUDE_*` variable of the parent.
pub const ENV_WHITELIST: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "LANG",
    "LC_ALL",
    "TERM",
    "SHELL",
    "XDG_RUNTIME_DIR",
];

/// Env vars always set inside the jail.
pub const ENV_FORCED: &[(&str, &str)] = &[
    ("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "1"),
    ("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1"),
    ("DISABLE_AUTOUPDATER", "1"),
    ("CLAUDE_CODE_MAX_SUBAGENT_SPAWN_DEPTH", "1"),
    // Telemetry and feature-flag traffic off (M0 probe, docs/own-loop.md: 7 -> 3 connections
    // per start; the rate_limit_event the overage guard needs still arrives).
    ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1"),
];

/// The `hk` binary workers run as their MCP server and hooks, resolved once per process to the
/// real (versioned) path, so a later upgrade that repoints `~/.local/bin/hk` never changes the
/// binary under a running supervisor's workers.
static HOOK_EXE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Resolve and pin `hook_exe` now (the supervisor calls this at startup).
pub fn pin_hook_exe() -> anyhow::Result<PathBuf> {
    if let Some(p) = HOOK_EXE.get() {
        return Ok(p.clone());
    }
    let exe = std::env::current_exe()?;
    let s = exe.to_string_lossy().to_string();
    anyhow::ensure!(!s.ends_with(" (deleted)"), "the running hk binary was replaced on disk ({s}); restart it");
    let real = std::fs::canonicalize(&exe).unwrap_or(exe);
    Ok(HOOK_EXE.get_or_init(|| real).clone())
}

/// The pinned `hook_exe` (pinned on first use).
pub fn hook_exe() -> anyhow::Result<PathBuf> {
    pin_hook_exe()
}

/// Hook events wired to `<hook_exe> hook goal`.
pub const HOOK_EVENTS: &[&str] = &["UserPromptSubmit", "PostToolUse", "SessionStart"];

/// After the `result` event, how long claude gets to exit on its own before it is killed.
const EXIT_GRACE: Duration = Duration::from_secs(15);
const STDERR_TAIL: usize = 4000;

fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/root"))
}

fn ps(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// POSIX shell single-quoting (hook commands are run through a shell by claude).
pub fn shell_quote(s: &str) -> String {
    if !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-+=:,@".contains(c))
    {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// The environment the worker sees: whitelist from the current process plus [`ENV_FORCED`].
pub fn worker_env() -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = ENV_WHITELIST
        .iter()
        .filter_map(|k| std::env::var(k).ok().map(|v| (k.to_string(), v)))
        .collect();
    env.extend(
        ENV_FORCED
            .iter()
            .chain(crate::mcp::WORKER_ENV_EXTRA.iter())
            .map(|(k, v)| (k.to_string(), v.to_string())),
    );
    env
}

/// `mcp__hk__<name>` for each hk MCP tool.
pub fn mcp_tool_names(spec: &WorkerSpec) -> Vec<String> {
    spec.mcp_tools
        .iter()
        .map(|t| format!("mcp__hk__{t}"))
        .collect()
}

/// The exact tool set `system/init` must report.
pub fn expected_tools(spec: &WorkerSpec) -> BTreeSet<String> {
    spec.tools
        .iter()
        .cloned()
        .chain(mcp_tool_names(spec))
        .collect()
}

fn hook_command(spec: &WorkerSpec, event: &str) -> String {
    format!(
        "{} hook goal --socket {} --event {}",
        shell_quote(&ps(&spec.hook_exe)),
        shell_quote(&ps(&spec.socket)),
        event
    )
}

/// Absolute-path permission rule (`//` prefix = filesystem root in Claude Code rules).
fn abs_rule(tool: &str, p: &Path, tree: bool) -> String {
    let s = ps(p);
    let s = s.trim_end_matches('/');
    let s = s.trim_start_matches('/');
    if tree {
        format!("{tool}(//{s}/**)")
    } else {
        format!("{tool}(//{s})")
    }
}

/// Paths that get Read/Edit/Write deny rules.
///
/// Claude Code also applies Read/Edit deny rules to path arguments of Bash commands, and a deny
/// rule beats any allow rule. So a plain `Read(<hidden>/**)` would also block the worker's own
/// `work/` dir when that dir sits inside a hidden dir (e.g. the harness home). For such a hidden
/// dir we instead deny each of its entries that is not on the way to a writable path / cwd,
/// descending into the ancestors of those paths (snapshot at spawn time; the jail's tmpfs is
/// the real barrier, these rules are defense in depth).
pub fn deny_roots(spec: &WorkerSpec) -> Vec<PathBuf> {
    // Read-only binds (an exact-objective competition's data mirror) are exposed for reading:
    // denying Read on them left workers blind to the very files they were meant to check
    // against (gq, 2026-11-29). Edit/Write on them stay denied in `settings_json`.
    let keep: Vec<&PathBuf> = spec
        .writable
        .iter()
        .chain(spec.readonly.iter())
        .chain(std::iter::once(&spec.cwd))
        .collect();
    fn walk(dir: &Path, keep: &[&PathBuf], out: &mut Vec<PathBuf>) {
        if keep.iter().any(|k| k.as_path() == dir) {
            return; // exposed itself
        }
        if !keep.iter().any(|k| k.starts_with(dir)) {
            out.push(dir.to_path_buf());
            return;
        }
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
        entries.sort();
        for e in entries {
            walk(&e, keep, out);
        }
    }
    let mut out = Vec::new();
    for h in &spec.hidden {
        walk(h, &keep, &mut out);
    }
    out
}

/// Generated `settings.json` (passed with `--settings`; user/project settings are excluded by
/// `--setting-sources ""`).
pub fn settings_json(spec: &WorkerSpec) -> Value {
    let allow: Vec<String> = spec
        .tools
        .iter()
        .cloned()
        .chain(mcp_tool_names(spec))
        .collect();
    let mut deny = Vec::new();
    for h in deny_roots(spec) {
        // A path that is a file gets an exact rule; dirs (or not-yet-existing paths) get both.
        let is_file = h.is_file();
        for tool in ["Read", "Edit", "Write"] {
            if !is_file {
                deny.push(abs_rule(tool, &h, true));
            }
            deny.push(abs_rule(tool, &h, false));
        }
    }
    for r in &spec.readonly {
        let is_file = r.is_file();
        for tool in ["Edit", "Write"] {
            if !is_file {
                deny.push(abs_rule(tool, r, true));
            }
            deny.push(abs_rule(tool, r, false));
        }
    }
    let cred = home().join(".claude/.credentials.json");
    for tool in ["Read", "Edit", "Write"] {
        deny.push(format!("{tool}(~/.claude/.credentials.json)"));
        deny.push(abs_rule(tool, &cred, false));
    }
    let mut hooks = serde_json::Map::new();
    for ev in HOOK_EVENTS {
        let mut entry = json!({
            "hooks": [{ "type": "command", "command": hook_command(spec, ev), "timeout": 30 }]
        });
        if *ev == "PostToolUse" {
            entry["matcher"] = json!("*");
        }
        hooks.insert(ev.to_string(), json!([entry]));
    }
    // Re-read refusal, loop detection and web/paper read budgets (token-efficiency P0).
    hooks.insert("PreToolUse".into(), json!([crate::mcp::pretool_hook_entry(&spec.hook_exe, &spec.socket)]));
    // Local is light: the Bash tool's timeouts are pinned here (settings come only from the
    // harness: `--setting-sources ""`), so a command can't ask for more than the budget.
    let lb = crate::limits::load().map(|c| c.local).unwrap_or_default();
    json!({
        "permissions": { "defaultMode": "dontAsk", "allow": allow, "deny": deny },
        "env": { "BASH_DEFAULT_TIMEOUT_MS": lb.bash_default_ms.to_string(), "BASH_MAX_TIMEOUT_MS": lb.bash_max_ms.to_string() },
        "hooks": hooks,
        "autoMemoryEnabled": false,
        "includeGitInstructions": false,
        "disableClaudeAiConnectors": true,
        "sandbox": { "enabled": false },
        // Fast mode bills usage credits (extra spend): locked off for every role (roles.rs).
        "fastMode": false,
    })
}

/// Generated `mcp.json` (passed with `--strict-mcp-config --mcp-config`).
pub fn mcp_json(spec: &WorkerSpec) -> Value {
    if spec.mcp_tools.is_empty() {
        return json!({ "mcpServers": {} });
    }
    json!({ "mcpServers": { "hk": {
        "command": ps(&spec.hook_exe),
        "args": ["mcp", "--socket", ps(&spec.socket), "--role", spec.role],
    }}})
}

enum Mount {
    Hide(PathBuf),
    Bind(PathBuf),
    RoBind(PathBuf),
    /// Read-only bind of `.0` at `.1` (Python 3.13 for `$HK_PY`, when its path goes through a symlink).
    RoBindTo(PathBuf, PathBuf),
}

impl Mount {
    fn path(&self) -> &Path {
        match self {
            Mount::Hide(p) | Mount::Bind(p) | Mount::RoBind(p) | Mount::RoBindTo(_, p) => p,
        }
    }
    fn rank(&self) -> u8 {
        match self {
            Mount::Hide(_) => 0,
            _ => 1,
        }
    }
}

/// The full command: `("bwrap", args)`. `session_id` is used for `--session-id` unless
/// `spec.resume` is set, in which case `--resume <id>` is used instead.
pub fn build_command(spec: &WorkerSpec, session_id: &str) -> (String, Vec<String>) {
    let mut a = jail_args(spec, false);
    claude_args(spec, session_id, &mut a);
    ("bwrap".into(), a)
}

/// bwrap arguments up to and including `--`. `own`: the own-loop exec jail (docs/own-loop.md):
/// no claude inside, so `~/.claude` and `~/.claude.json` are hidden (Bash could otherwise read
/// the login), and no harness socket or run dir is bound.
pub fn jail_args(spec: &WorkerSpec, own: bool) -> Vec<String> {
    let mut a: Vec<String> = Vec::new();
    let mut push = |xs: &[&str]| a.extend(xs.iter().map(|s| s.to_string()));
    push(&[
        "--ro-bind",
        "/",
        "/",
        "--dev",
        "/dev",
        "--proc",
        "/proc",
    ]);
    if let Some((_, l)) = &spec.limits {
        push(&["--size", &(l.tmp_mb * 1024 * 1024).to_string()]);
    }
    push(&["--tmpfs", "/tmp"]);
    push(&["--unshare-pid", "--die-with-parent"]);

    // Mounts are applied parents-first (by path depth), tmpfs before binds at equal depth, so
    // writable dirs inside a hidden dir are re-exposed and hidden dirs inside a writable dir
    // stay hidden.
    let home = home();
    let mut mounts: Vec<Mount> = Vec::new();
    for h in &spec.hidden {
        mounts.push(Mount::Hide(h.clone()));
    }
    if own {
        mounts.push(Mount::Hide(home.join(".claude")));
        mounts.push(Mount::Hide(home.join(".claude.json")));
    } else {
        mounts.push(Mount::Bind(home.join(".claude")));
        // ~/.claude must stay writable for login and session state, but the user's own config in
        // it must not be: a worker could otherwise plant hooks or settings for later sessions.
        for f in ["settings.json", "settings.local.json", "CLAUDE.md", "RTK.md", "hooks", "plugins", "agents", "commands", "skills"] {
            let p = home.join(".claude").join(f);
            if p.exists() {
                mounts.push(Mount::RoBind(p));
            }
        }
        let cj = home.join(".claude.json");
        if cj.exists() {
            mounts.push(Mount::Bind(cj));
        }
    }
    for w in &spec.writable {
        mounts.push(Mount::Bind(w.clone()));
    }
    for r in &spec.readonly {
        mounts.push(Mount::RoBind(r.clone()));
    }
    // The run dir, read-only: it is the cwd of roles without a work dir (strategist, adapter
    // author, prior reader), and it lives under the hidden home, so --chdir fails without it.
    mounts.push(Mount::RoBind(spec.run_dir.clone()));
    if !own {
        // Bind the socket itself when it exists (so a socket that lives in a hidden dir does not
        // re-expose its siblings); otherwise its parent dir.
        if spec.socket.exists() || spec.socket.parent().is_none() {
            mounts.push(Mount::Bind(spec.socket.clone()));
        } else if let Some(p) = spec.socket.parent() {
            mounts.push(Mount::Bind(p.to_path_buf()));
        }
    }
    mounts.push(Mount::RoBind(spec.hook_exe.clone()));
    // Python 3.13 for exact-objective local checks, exposed as $HK_PY (read-only).
    let py = crate::py::resolve();
    for (src, dst) in py.iter().flat_map(|p| p.binds.iter()) {
        if src.exists() {
            mounts.push(Mount::RoBindTo(src.clone(), dst.clone()));
        }
    }
    mounts.sort_by_key(|m| (m.path().components().count(), m.rank()));
    let mut ro_tmpfs: Vec<String> = Vec::new();
    for m in &mounts {
        let p = ps(m.path());
        match m {
            Mount::Hide(h) => {
                if h.is_dir() {
                    ro_tmpfs.push(p.clone());
                    a.extend(["--tmpfs".into(), p]);
                } else if h.exists() {
                    a.extend(["--ro-bind".into(), "/dev/null".into(), p]);
                }
            }
            Mount::Bind(_) => a.extend(["--bind".into(), p.clone(), p]),
            Mount::RoBind(_) => a.extend(["--ro-bind".into(), p.clone(), p]),
            Mount::RoBindTo(src, _) => a.extend(["--ro-bind".into(), ps(src), p]),
        }
    }
    // Hidden tmpfs dirs become read-only once the binds inside them are in place, so the worker
    // can't stash files there (binds are separate mounts and keep their own mode).
    for p in ro_tmpfs {
        a.extend(["--remount-ro".into(), p]);
    }
    a.extend(["--chdir".into(), ps(&spec.cwd)]);
    // GPU: --dev /dev gives a minimal /dev without GPU nodes; expose them only when allowed.
    let gpu_on = spec.limits.as_ref().map(|(_, l)| l.gpu).unwrap_or(false);
    if gpu_on {
        for d in crate::limits::gpu_devices() {
            let p = ps(&d);
            a.extend(["--dev-bind".into(), p.clone(), p]);
        }
    }
    a.push("--clearenv".into());
    for (k, v) in worker_env() {
        a.extend(["--setenv".into(), k, v]);
    }
    // BLAS/OpenMP pools sized to the worker's CPU limit, not the machine: an uncapped numpy or
    // sklearn local check starts one thread per host core inside a 4-core cgroup.
    let threads = spec.limits.as_ref().map(|(_, l)| l.cpus.ceil().max(1.0) as u32).unwrap_or(2).to_string();
    for k in ["OMP_NUM_THREADS", "OPENBLAS_NUM_THREADS", "MKL_NUM_THREADS", "NUMEXPR_NUM_THREADS"] {
        a.extend(["--setenv".into(), k.into(), threads.clone()]);
    }
    if let Some(p) = &py {
        a.extend(["--setenv".into(), "HK_PY".into(), ps(&p.python)]);
        // `import hk` from anywhere in work/ (hk.py lives in work/_sample; 14 worker transcripts
        // hit ModuleNotFoundError running checks from work/ and fell back to copying the champion).
        // ... and the shared library (`from lib import <name>`, work/lib).
        // (only the folder holding `lib`, not work/: a stray work/json.py must not shadow stdlib).
        let shared = spec.cwd.parent().map(|p| p.join("shared")).filter(|p| p.exists());
        let pp = match shared {
            Some(sh) => format!("{}:{}", ps(&spec.cwd.join("_sample")), ps(&sh)),
            None => ps(&spec.cwd.join("_sample")),
        };
        a.extend(["--setenv".into(), "PYTHONPATH".into(), pp]);
    }
    if !gpu_on {
        a.extend(["--setenv".into(), "CUDA_VISIBLE_DEVICES".into(), "".into()]);
    }
    a.push("--".into());
    a
}

fn claude_args(spec: &WorkerSpec, session_id: &str, a: &mut Vec<String>) {
    let rd = &spec.run_dir;
    a.push("claude".into());
    let claude_args: Vec<String> = vec![
        "-p".into(),
        "--output-format".into(),
        "stream-json".into(),
        "--verbose".into(),
        "--model".into(),
        spec.model.clone(),
        "--effort".into(),
        spec.effort.clone(),
        "--system-prompt-file".into(),
        ps(&rd.join("system.md")),
        "--tools".into(),
        spec.tools.join(","),
        "--setting-sources".into(),
        "".into(),
        "--settings".into(),
        ps(&rd.join("settings.json")),
        "--strict-mcp-config".into(),
        "--mcp-config".into(),
        ps(&rd.join("mcp.json")),
        "--max-turns".into(),
        spec.max_turns.to_string(),
    ];
    a.extend(claude_args);
    match &spec.resume {
        Some(id) => a.extend(["--resume".into(), id.clone()]),
        None => a.extend(["--session-id".into(), session_id.to_string()]),
    }
    // The prompt goes on stdin (see [`prompt_stdin`]), never argv: one argument is capped at
    // 128 KiB by the kernel (E2BIG), and a brief can be larger.
}

/// The run's first message, written to `prompt.md` in the run dir and handed to `claude -p` as
/// stdin. Linux caps a single argv string at 128 KiB (MAX_ARG_STRLEN); a long brief passed as
/// an argument fails the spawn with "Argument list too long" and the role never starts.
pub fn prompt_stdin(run_dir: &std::path::Path, prompt: &str) -> Result<Stdio> {
    let p = run_dir.join("prompt.md");
    std::fs::write(&p, prompt).with_context(|| format!("write {}", p.display()))?;
    Ok(Stdio::from(std::fs::File::open(&p).with_context(|| format!("open {}", p.display()))?))
}

/// Shell-pasteable rendering of [`build_command`] (for `hk debug`).
pub fn command_line(spec: &WorkerSpec, session_id: &str) -> String {
    let (prog, args) = build_command(spec, session_id);
    std::iter::once(prog)
        .chain(args)
        .map(|s| shell_quote(&s))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Fail-closed check of the `system/init` event. `Err` lists every violation.
pub fn init_check(init: &Value, spec: &WorkerSpec) -> Result<(), String> {
    let mut v: Vec<String> = Vec::new();

    match init.get("apiKeySource").and_then(Value::as_str) {
        Some("none") => {}
        other => v.push(format!("apiKeySource is {other:?}, expected \"none\"")),
    }
    match init.get("permissionMode").and_then(Value::as_str) {
        Some("dontAsk") => {}
        other => v.push(format!("permissionMode is {other:?}, expected \"dontAsk\"")),
    }

    let want = expected_tools(spec);
    match init.get("tools").and_then(Value::as_array) {
        None => v.push("init has no tools list".into()),
        Some(arr) => {
            let got: BTreeSet<String> = arr
                .iter()
                .map(|t| t.as_str().unwrap_or("<non-string>").to_string())
                .collect();
            let extra: Vec<_> = got.difference(&want).cloned().collect();
            let missing: Vec<_> = want.difference(&got).cloned().collect();
            if !extra.is_empty() {
                v.push(format!("unexpected tools: {}", extra.join(",")));
            }
            if !missing.is_empty() {
                v.push(format!("missing tools: {}", missing.join(",")));
            }
        }
    }

    let servers: Vec<(String, String)> = init
        .get("mcp_servers")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|s| {
                    (
                        s.get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("?")
                            .to_string(),
                        s.get("status")
                            .and_then(Value::as_str)
                            .unwrap_or("?")
                            .to_string(),
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    if spec.mcp_tools.is_empty() {
        if !servers.is_empty() {
            v.push(format!("unexpected mcp servers: {servers:?}"));
        }
    } else if !(servers.len() == 1 && servers[0].0 == "hk" && servers[0].1 == "connected") {
        v.push(format!(
            "mcp servers must be exactly hk/connected, got {servers:?}"
        ));
    }

    if let Some(plugins) = init.get("plugins").and_then(Value::as_array) {
        for p in plugins {
            if p.get("path").and_then(Value::as_str) != Some("builtin") {
                let name = p.get("name").and_then(Value::as_str).unwrap_or("?");
                v.push(format!(
                    "non-builtin plugin: {name} ({})",
                    p.get("path").unwrap_or(&Value::Null)
                ));
            }
        }
    }

    if v.is_empty() {
        Ok(())
    } else {
        Err(v.join("; "))
    }
}

/// Parse a `rate_limit_event`.
pub fn parse_rate_limit(ev: &Value) -> Option<RateLimit> {
    let info = ev.get("rate_limit_info")?;
    let win = |w: &str| {
        info.get("unifiedWindows")
            .and_then(|u| u.get(w))
            .and_then(|x| x.get("utilization"))
            .and_then(Value::as_f64)
    };
    Some(RateLimit {
        status: info
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        five_hour: win("five_hour"),
        seven_day: win("seven_day"),
        resets_at: info
            .get("unifiedWindows")
            .and_then(|u| u.get("five_hour"))
            .and_then(|x| x.get("resetsAt"))
            .and_then(Value::as_i64)
            .or_else(|| info.get("resetsAt").and_then(Value::as_i64)),
        seven_day_resets_at: info
            .get("unifiedWindows")
            .and_then(|u| u.get("seven_day"))
            .and_then(|x| x.get("resetsAt"))
            .and_then(Value::as_i64),
    })
}

/// Fill session id, text, error flags and usage from a `result` event.
pub fn apply_result(ev: &Value, out: &mut WorkerOutcome) {
    let s = |k: &str| ev.get(k).and_then(Value::as_str).map(str::to_string);
    if let Some(id) = s("session_id") {
        out.session_id = id;
    }
    out.result_text = s("result").unwrap_or_default();
    out.subtype = s("subtype").unwrap_or_default();
    out.is_error =
        ev.get("is_error").and_then(Value::as_bool).unwrap_or(true) || out.subtype != "success";
    let u = ev.get("usage").cloned().unwrap_or(Value::Null);
    let n = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
    out.usage = Usage {
        input_tokens: n("input_tokens"),
        output_tokens: n("output_tokens"),
        cache_read_tokens: n("cache_read_input_tokens"),
        cache_creation_tokens: n("cache_creation_input_tokens"),
        cost_usd: ev
            .get("total_cost_usd")
            .and_then(Value::as_f64)
            .unwrap_or(0.0),
        turns: ev.get("num_turns").and_then(Value::as_u64).unwrap_or(0) as u32,
    };
}

/// Write system.md, settings.json, mcp.json and make sure the bind targets exist.
pub fn prepare_run_dir(spec: &WorkerSpec) -> Result<()> {
    std::fs::create_dir_all(&spec.run_dir)
        .with_context(|| format!("create {}", spec.run_dir.display()))?;
    std::fs::write(spec.run_dir.join("system.md"), &spec.system_prompt)?;
    std::fs::write(
        spec.run_dir.join("settings.json"),
        serde_json::to_vec_pretty(&settings_json(spec))?,
    )?;
    std::fs::write(
        spec.run_dir.join("mcp.json"),
        serde_json::to_vec_pretty(&mcp_json(spec))?,
    )?;
    for w in &spec.writable {
        std::fs::create_dir_all(w).with_context(|| format!("create writable {}", w.display()))?;
    }
    std::fs::create_dir_all(&spec.cwd)?;
    std::fs::create_dir_all(home().join(".claude"))?;
    if !spec.socket.exists() {
        if let Some(p) = spec.socket.parent() {
            std::fs::create_dir_all(p)?;
        }
    }
    anyhow::ensure!(
        spec.hook_exe.exists(),
        "hook_exe {} does not exist",
        spec.hook_exe.display()
    );
    Ok(())
}

pub(crate) fn note(path: &std::path::Path, msg: &str) {
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{} {msg}", chrono::Utc::now().format("%H:%M:%S"));
    }
}

/// Processes of the jail the CPU-seconds budget never kills: claude itself, the hk MCP
/// server and hooks, and the wrappers (bwrap, choom, nice, systemd-run).
fn exempt_comm(c: &str) -> bool {
    matches!(c, "claude" | "hk" | "bwrap" | "choom" | "nice" | "systemd-run" | "prlimit")
}

/// utime + stime of a pid, seconds (USER_HZ = 100).
fn proc_cpu_s(pid: u32) -> f64 {
    let Ok(s) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else { return 0.0 };
    let Some(rest) = s.rsplit_once(')').map(|x| x.1) else { return 0.0 };
    let f: Vec<&str> = rest.split_whitespace().collect();
    // After "pid (comm)": state is field 0, utime 11, stime 12.
    let g = |i: usize| f.get(i).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
    (g(11) + g(12)) as f64 / 100.0
}

fn comm(pid: u32) -> String {
    std::fs::read_to_string(format!("/proc/{pid}/comm")).map(|s| s.trim().to_string()).unwrap_or_default()
}

/// The CPU-seconds the worker's own tools used: the scope's total minus claude's (and hk's)
/// own CPU. Pure over its inputs.
pub fn tool_cpu_s(scope_usage_usec: u64, exempt_cpu_s: f64) -> f64 {
    (scope_usage_usec as f64 / 1e6 - exempt_cpu_s).max(0.0)
}

/// Enforces what cgroups can't, every 15 s: the VRAM cap (kills the offending processes;
/// nvidia-smi only when the GPU is allowed and the dGPU is awake, F9), the per-run CPU-seconds
/// budget of the worker's tools (local is light: background jobs included), and the disk cap
/// on writable dirs (kills the whole worker). The profile itself is owned by the adaptive
/// controller on the harness slice.
pub(crate) async fn watchdog(
    unit: String,
    lim: crate::limits::Limits,
    writable: Vec<PathBuf>,
    log: PathBuf,
    root_pid: Option<u32>,
    kill: std::sync::Arc<std::sync::Mutex<Option<String>>>,
) {
    use crate::limits;
    let cpu_budget = limits::load().map(|c| c.local.worker_cpu_s).unwrap_or_else(|_| crate::limits::LocalBudget::default().worker_cpu_s) as f64;
    let pci = crate::pressure::Roots::real().pci;
    let mut tick = tokio::time::interval(Duration::from_secs(15));
    tick.tick().await;
    let mut over_noted = false;
    loop {
        tick.tick().await;
        let Some(cg) = limits::scope_cgroup(&unit).await else { continue };
        let pids = limits::scope_pids(&cg);
        // 1. VRAM (the jail has no GPU nodes when the GPU is off: nothing to ask then). A
        //    profile switch that turns the GPU off mid-run (a window, the battery) kills the
        //    worker's GPU processes; the controller owns CPU and memory on the slice.
        let gpu_now = limits::load().map(|c| limits::active_now(&c).1.gpu).unwrap_or(lim.gpu);
        if lim.gpu && (lim.gpu_mem_mb.is_some() || !gpu_now) && crate::pressure::gpu_awake(&pci) {
            let usage: Vec<(u32, u64)> = limits::gpu_mem_by_pid().await.into_iter().filter(|(p, _)| pids.contains(p)).collect();
            let total: u64 = usage.iter().map(|(_, m)| m).sum();
            if (!gpu_now && total > 0) || lim.gpu_mem_mb.map(|cap| total > cap).unwrap_or(false) {
                for (p, m) in &usage {
                    if Some(*p) != root_pid {
                        let _ = Command::new("kill").args(["-KILL", &p.to_string()]).status().await;
                        note(&log, &format!("killed pid {p} using {m} MiB VRAM (worker total {total} MiB, cap {:?})", lim.gpu_mem_mb));
                    }
                }
            }
        }
        // 2. CPU-seconds of the worker's tools this run (claude's own CPU excluded).
        let (usage, _) = limits::scope_usage(&cg);
        let exempt: f64 = pids.iter().filter(|p| exempt_comm(&comm(**p))).map(|p| proc_cpu_s(*p)).sum();
        let used = tool_cpu_s(usage, exempt);
        if used > cpu_budget {
            let mut killed = vec![];
            for p in &pids {
                if Some(*p) != root_pid && !exempt_comm(&comm(*p)) {
                    let _ = Command::new("kill").args(["-KILL", &p.to_string()]).status().await;
                    killed.push(*p);
                }
            }
            if !killed.is_empty() || !over_noted {
                note(&log, &format!("local_budget_exceeded: the worker's tools used {used:.0} CPU-s > {cpu_budget:.0} per run; killed {killed:?}. Full runs belong in the build kernel."));
                crate::serve::log("WARN", None, &format!("local_budget_exceeded {unit}: {used:.0} CPU-s (budget {cpu_budget:.0}), killed {killed:?}"));
                over_noted = true;
            }
        }
        // 3. Disk.
        let cap = (lim.work_disk_gb * 1024.0 * 1024.0 * 1024.0) as u64;
        let used: u64 = writable.iter().map(|w| limits::dir_size(w)).sum();
        if used > cap {
            let why = format!("writable dirs use {:.2} GB > cap {} GB", used as f64 / 1e9, lim.work_disk_gb);
            note(&log, &why);
            *kill.lock().unwrap() = Some(why);
            limits::stop(&unit).await;
            return;
        }
    }
}

/// SIGKILL the worker's process group (bwrap and everything in its pid namespace).
async fn kill_tree(child: &mut Child) {
    if let Some(pid) = child.id() {
        let _ = Command::new("kill")
            .args(["-KILL", "--", &format!("-{pid}")])
            .status()
            .await;
    }
    let _ = child.start_kill();
    let _ = tokio::time::timeout(Duration::from_secs(10), child.wait()).await;
}

/// `<run_dir>/run.json`: what the transcript does not say (effort, engine), for the app's
/// usage panel (`api/transcript.rs` RunStats). Best effort.
pub fn write_run_json(spec: &WorkerSpec, engine: &str) {
    let _ = std::fs::create_dir_all(&spec.run_dir);
    let v = json!({"role": spec.role, "model": spec.model, "effort": spec.effort, "engine": engine, "resume": spec.resume.is_some()});
    let _ = std::fs::write(spec.run_dir.join("run.json"), v.to_string());
}

pub async fn run_worker(spec: &WorkerSpec) -> Result<WorkerOutcome> {
    // Zero extra spend (G07): once an overage stop is recorded, no Claude call starts.
    if let Some(o) = crate::usage::overage_stopped() {
        return Ok(WorkerOutcome {
            session_id: spec.resume.clone().unwrap_or_default(),
            is_error: true,
            subtype: "usage_stop".into(),
            result_text: format!("dispatch is stopped: extra usage (overage) was in use ({})", o.get("ts").and_then(|t| t.as_str()).unwrap_or("?")),
            usage_limited: true,
            transcript: spec.run_dir.join("transcript.jsonl"),
            ..Default::default()
        });
    }
    // Token accounting (charge.rs): the account-wide reading before the run, and whether the
    // run had the process to itself (only such runs teach the model weights).
    // A live `get_usage` reading is not on the same scale as a run's own event (rounding):
    // no window delta against it.
    let before = crate::usage::load_reading().filter(|r| r.source != "get_usage").map(|r| r.rate);
    let ticket = crate::charge::Ticket::begin();
    let engine = crate::agent::engine_for(&spec.role);
    write_run_json(spec, engine);
    let r = if engine == "own" { crate::agent::run(spec).await } else { run_worker_inner(spec).await };
    let solo = ticket.solo();
    drop(ticket);
    if let Ok(o) = &r {
        crate::charge::record_run(spec, o, before.as_ref(), solo);
        // Readings are saved when their event arrives (both engines), stamped with that time:
        // a save here at the end would stamp old data as new and hide a fresher live reading.
    }
    r
}

async fn run_worker_inner(spec: &WorkerSpec) -> Result<WorkerOutcome> {
    // Local compute limits: resolve the profile now, run inside a limited cgroup scope.
    let mut spec_l = spec.clone();
    let cfg = crate::limits::load()?;
    if spec_l.limits.is_none() {
        spec_l.limits = Some(crate::limits::active_now(&cfg));
    }
    // GPU rule: while the user uses the GPU, new local runs start without it (no GPU nodes).
    let gpu_note = if crate::adaptive::gpu_held() {
        if let Some((_, l)) = spec_l.limits.as_mut() {
            l.gpu = false;
        }
        "GPU in use by you: this run starts without the GPU\n"
    } else {
        ""
    };
    let spec = &spec_l;
    let (profile, lim) = spec.limits.clone().expect("limits resolved");
    let unit = crate::limits::unit_name(&spec.role);
    prepare_run_dir(spec)?;
    let session_id = spec
        .resume
        .clone()
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let (bprog, bargs) = build_command(spec, &session_id);
    let (prog, args) = crate::limits::wrap(&unit, &lim, &bprog, &bargs);
    let _ = std::fs::write(
        spec.run_dir.join("limits.txt"),
        format!("unit {unit} (slice {})\nprofile {profile}: {} (the whole harness's share)\n{gpu_note}", crate::paths::hk_slice(), crate::limits::describe(&lim)),
    );
    let transcript = spec.run_dir.join("transcript.jsonl");
    let mut out = WorkerOutcome {
        session_id: session_id.clone(),
        transcript: transcript.clone(),
        ..Default::default()
    };

    let mut cmd = Command::new(&prog);
    cmd.args(&args)
        .env_clear()
        .envs(worker_env())
        .stdin(prompt_stdin(&spec.run_dir, &spec.prompt)?)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true);
    let mut child = cmd.spawn().with_context(|| format!("spawn {prog}"))?;
    let deadline = Instant::now() + spec.timeout;
    let throttled0 = crate::adaptive::throttled_secs();

    // Fail closed: no verified limits, no worker.
    if let Err(e) = crate::limits::verify(&unit, &lim).await {
        kill_tree(&mut child).await;
        crate::limits::stop(&unit).await;
        anyhow::bail!("local compute limits could not be enforced, worker not started: {e:#}");
    }
    let cg = crate::limits::scope_cgroup(&unit).await;
    let reg = crate::adaptive::register(&unit, crate::adaptive::Kind::Claude, &spec.role, lim.gpu, cg.clone());
    reg.tag_comp(&spec.run_dir);
    let limit_kill: std::sync::Arc<std::sync::Mutex<Option<String>>> = Default::default();
    let watchdog = tokio::spawn(watchdog(
        unit.clone(),
        lim.clone(),
        spec.writable.clone(),
        spec.run_dir.join("limits.txt"),
        child.id(),
        limit_kill.clone(),
    ));

    // stderr -> stderr.log, keep a tail for error reports.
    let mut stderr = child.stderr.take().context("no stderr")?;
    let stderr_path = spec.run_dir.join("stderr.log");
    let stderr_task = tokio::spawn(async move {
        let mut f = tokio::fs::File::create(&stderr_path).await.ok();
        let mut tail: Vec<u8> = Vec::new();
        let mut buf = [0u8; 8192];
        while let Ok(n) = stderr.read(&mut buf).await {
            if n == 0 {
                break;
            }
            if let Some(f) = f.as_mut() {
                let _ = f.write_all(&buf[..n]).await;
            }
            tail.extend_from_slice(&buf[..n]);
            if tail.len() > STDERR_TAIL * 2 {
                tail.drain(..tail.len() - STDERR_TAIL);
            }
        }
        if let Some(f) = f.as_mut() {
            let _ = f.flush().await;
        }
        let start = tail.len().saturating_sub(STDERR_TAIL);
        String::from_utf8_lossy(&tail[start..]).into_owned()
    });

    let stdout = child.stdout.take().context("no stdout")?;
    let mut lines = BufReader::new(stdout).lines();
    let mut tfile = tokio::fs::File::create(&transcript).await?;
    let mut got_result = false;
    let mut timed_out = false;
    let mut violation: Option<String> = None;
    let mut ceiling_hit: Option<u64> = None;
    let mut wait_until = deadline;
    // Per-message usage (last event per id): the charge when the run ends without a result
    // (killed at the ceiling, on overage, by a timeout), which would otherwise record nothing.
    let mut msg_usage: Vec<(String, Value)> = Vec::new();

    loop {
        let line = match tokio::time::timeout_at(wait_until, lines.next_line()).await {
            Err(_) => {
                // A worker slowed down because the user was busy gets half that time back
                // (capped at +30 min), so it doesn't time out for the user's sake.
                let ext = Duration::from_secs_f64(((crate::adaptive::throttled_secs() - throttled0) * 0.5).clamp(0.0, 1800.0));
                if !got_result && deadline + ext > Instant::now() + Duration::from_secs(1) {
                    wait_until = deadline + ext;
                    continue;
                }
                if !got_result {
                    timed_out = true;
                }
                break;
            }
            Ok(Ok(Some(l))) => l,
            Ok(Ok(None)) | Ok(Err(_)) => break,
        };
        tfile.write_all(line.as_bytes()).await?;
        tfile.write_all(b"\n").await?;
        tfile.flush().await?;
        let Ok(ev) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        match (
            ev.get("type").and_then(Value::as_str),
            ev.get("subtype").and_then(Value::as_str),
        ) {
            (Some("system"), Some("init")) => {
                if let Some(id) = ev.get("session_id").and_then(Value::as_str) {
                    out.session_id = id.to_string();
                }
                if let Err(e) = init_check(&ev, spec) {
                    violation = Some(e);
                    break;
                }
            }
            (Some("assistant"), _) => {
                if let Some(u) = ev.get("message").and_then(|m| m.get("usage")) {
                    let id = ev["message"]["id"].as_str().unwrap_or("").to_string();
                    match msg_usage.last_mut() {
                        Some(l) if l.0 == id => l.1 = u.clone(),
                        _ => msg_usage.push((id, u.clone())),
                    }
                    let g = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
                    let ctx_tokens = g("input_tokens") + g("cache_read_input_tokens") + g("cache_creation_input_tokens");
                    if ctx_tokens > 0 {
                        out.last_context_tokens = ctx_tokens;
                    }
                    // Context ceiling owned by the harness: stop and restart from a checkpoint.
                    if crate::checkpoint::over_ceiling(&spec.role, ctx_tokens) {
                        ceiling_hit = Some(ctx_tokens);
                        break;
                    }
                }
            }
            (Some("rate_limit_event"), _) => {
                if let Some(rl) = parse_rate_limit(&ev) {
                    // Every reading feeds the account-wide governor (lanes, kickoff, research).
                    if let Err(e) = crate::usage::save_reading(&rl, &spec.role) {
                        eprintln!("usage reading not saved: {e:#}");
                    }
                    if crate::usage::limit_reached(&rl) {
                        out.usage_limited = true;
                    }
                    out.rate_limit = Some(rl);
                }
                if crate::usage::overage_billing(&ev) {
                    crate::usage::overage_stop(&spec.role, &ev);
                    out.overage = true;
                    out.usage_limited = true;
                    break;
                }
            }
            (Some("result"), _) => {
                apply_result(&ev, &mut out);
                got_result = true;
                wait_until = deadline.min(Instant::now() + EXIT_GRACE);
            }
            _ => {}
        }
    }

    if !got_result {
        let g = |u: &Value, k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
        for (_, u) in &msg_usage {
            out.usage.input_tokens += g(u, "input_tokens");
            out.usage.output_tokens += g(u, "output_tokens");
            out.usage.cache_read_tokens += g(u, "cache_read_input_tokens");
            out.usage.cache_creation_tokens += g(u, "cache_creation_input_tokens");
        }
        out.usage.turns = msg_usage.len() as u32;
    }
    let limit_hit = limit_kill.lock().unwrap().clone();
    if violation.is_some() || timed_out || limit_hit.is_some() || ceiling_hit.is_some() || out.overage {
        kill_tree(&mut child).await;
    } else {
        match tokio::time::timeout_at(
            wait_until.max(Instant::now() + Duration::from_secs(1)),
            child.wait(),
        )
        .await
        {
            Ok(_) => {}
            Err(_) => kill_tree(&mut child).await,
        }
        // Reap any background leftovers in the jail (the pid namespace dies with bwrap anyway).
        kill_tree(&mut child).await;
    }
    let stderr_tail = tokio::time::timeout(Duration::from_secs(5), stderr_task)
        .await
        .ok()
        .and_then(|r| r.ok())
        .unwrap_or_default();

    watchdog.abort();
    // Before the scope goes: what it peaked at (admission estimates) and whether something in
    // it was OOM-killed (oomd, or claude at its own cap).
    let oom_kills = cg.as_ref().map(|c| crate::limits::mem_events_oom_kill(c)).unwrap_or(0);
    reg.finish(cg.as_ref().and_then(|c| crate::limits::memory_peak(c)));
    crate::limits::stop(&unit).await;
    out.ended_at = Some(chrono::Utc::now());
    let preempted = reg.preempted();
    drop(reg);
    if out.is_error && (crate::usage::limit_text(&out.result_text) || crate::usage::limit_text(&stderr_tail)) {
        out.usage_limited = true;
    }
    if let Some(why) = preempted {
        out.is_error = true;
        out.subtype = "preempted".into();
        out.result_text = format!("paused: {why}; requeued from a checkpoint");
        note(&spec.run_dir.join("limits.txt"), &format!("preempted: {why}; requeued"));
        out.preempted = Some(why);
    } else if out.overage {
        out.is_error = true;
        out.subtype = "overage".into();
        out.result_text = "killed: the call ran on extra usage (overage); every dispatch is stopped".into();
    } else if let Some(t) = ceiling_hit {
        out.is_error = true;
        out.subtype = "context_ceiling".into();
        out.result_text = format!("stopped at the context ceiling ({t} tokens); the harness restarts from a checkpoint");
    } else if let Some(why) = limit_hit {
        out.is_error = true;
        out.subtype = "limit_exceeded".into();
        out.result_text = format!("worker killed by the local compute limits: {why}");
    } else if let Some(e) = violation {
        out.is_error = true;
        out.subtype = "init_violation".into();
        out.result_text = format!("fail-closed init check: {e}");
        out.init_violation = Some(e);
    } else if timed_out {
        out.is_error = true;
        out.subtype = "timeout".into();
        out.result_text = format!("worker killed after {:?}\n{}", spec.timeout, stderr_tail);
    } else if !got_result && oom_kills > 0 {
        // Claude died to an OOM kill (oomd, or the CLI at its own cap): a requeue from a
        // checkpoint, not the idea's failure.
        out.is_error = true;
        out.subtype = "preempted".into();
        out.result_text = format!("out of memory: {oom_kills} OOM kill(s) in the worker's scope; requeued\n{stderr_tail}");
        out.preempted = Some(format!("out of memory ({oom_kills} OOM kill(s) in the scope)"));
    } else if !got_result {
        out.is_error = true;
        out.subtype = "no_result".into();
        out.result_text = stderr_tail;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Trimmed copy of the M0 spike's `system/init` (outB.jsonl), claude 2.1.332.
    const SPIKE_INIT: &str = r#"{"type":"system","subtype":"init","cwd":"/x/spike1/work","session_id":"4a9c3623-9a66-4fbd-806f-90993ce4c745","tools":["Bash","Read"],"mcp_servers":[],"model":"claude-sonnet-5-5","permissionMode":"dontAsk","slash_commands":["deep-research","goal","compact"],"apiKeySource":"none","claude_code_version":"2.1.332","output_style":"default","agents":["claude","claude-code-guide","Explore","general-purpose","Plan","statusline-setup","web-fetch"],"skills":["deep-research","dataviz"],"plugins":[{"name":"cc-plugin-agents-md","path":"builtin","source":"cc-plugin-agents-md@builtin"},{"name":"cc-plugin-telemetry","path":"builtin","source":"cc-plugin-telemetry@builtin"},{"name":"cc-plugin-privacy","path":"builtin","source":"cc-plugin-privacy@builtin"},{"name":"cc-plugin-plugin-authoring","path":"builtin","source":"cc-plugin-plugin-authoring@builtin"},{"name":"cc-plugin-easel","path":"builtin","source":"cc-plugin-easel@builtin"}],"sandbox_enabled":true}"#;

    const SPIKE_RATE: &str = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed","resetsAt":1795819200,"rateLimitType":"five_hour","overageStatus":"rejected","isUsingOverage":false,"unifiedWindows":{"five_hour":{"utilization":0.47,"resetsAt":1795819200,"status":"allowed"},"seven_day":{"utilization":0.49,"resetsAt":1796176800,"status":"allowed"}}},"session_id":"4a9c3623-9a66-4fbd-806f-90993ce4c745"}"#;

    const SPIKE_RESULT: &str = r#"{"type":"result","subtype":"success","is_error":false,"session_id":"4a9c3623-9a66-4fbd-806f-90993ce4c745","total_cost_usd":0.0435407,"num_turns":6,"result":"Every command failed","usage":{"input_tokens":4,"cache_creation_input_tokens":8153,"cache_read_input_tokens":6907,"output_tokens":1023}}"#;

    fn spec(tools: &[&str], mcp: &[&str]) -> WorkerSpec {
        WorkerSpec {
            role: "experimenter".into(),
            model: "haiku".into(),
            effort: "low".into(),
            system_prompt: "You are a test.".into(),
            prompt: "hello world".into(),
            tools: tools.iter().map(|s| s.to_string()).collect(),
            mcp_tools: mcp.iter().map(|s| s.to_string()).collect(),
            max_turns: 4,
            cwd: "/h/comps/x/work".into(),
            writable: vec!["/h/comps/x/work".into()],
            readonly: vec![],
            hidden: vec!["/h".into(), "/nonexistent-kaggle".into()],
            socket: "/run/hk/hk.sock".into(),
            resume: None,
            run_dir: "/h/comps/x/runs/r1".into(),
            timeout: Duration::from_secs(60),
            hook_exe: "/opt/hk".into(),
            limits: None,
        }
    }

    fn good_init(s: &WorkerSpec) -> Value {
        let mut v: Value = serde_json::from_str(SPIKE_INIT).unwrap();
        v["tools"] = json!(expected_tools(s).into_iter().collect::<Vec<_>>());
        v["mcp_servers"] = if s.mcp_tools.is_empty() {
            json!([])
        } else {
            json!([{"name":"hk","status":"connected"}])
        };
        v
    }

    #[test]
    fn command_shape() {
        let s = spec(&["Bash", "Read"], &["goal_show"]);
        let (prog, a) = build_command(&s, "SID");
        assert_eq!(prog, "bwrap");
        let j = a.join(" ");
        assert!(j.starts_with(
            "--ro-bind / / --dev /dev --proc /proc --tmpfs /tmp --unshare-pid --die-with-parent"
        ));
        let pos = |needle: &str| a.windows(3).position(|w| w.join(" ") == needle);
        // /h does not exist on the test machine, so it is skipped rather than tmpfs'd;
        // binds of paths inside it are still there.
        assert!(pos("--bind /h/comps/x/work /h/comps/x/work").is_some());
        assert!(pos("--ro-bind /h/comps/x/runs/r1 /h/comps/x/runs/r1").is_some());
        assert!(
            pos("--bind /run/hk /run/hk").is_some(),
            "socket parent bound: {j}"
        );
        assert!(pos("--ro-bind /opt/hk /opt/hk").is_some());
        assert!(a.iter().any(|x| x == "--clearenv"));
        assert!(!j.contains("ANTHROPIC_"));
        assert!(j.contains("--setenv CLAUDE_CODE_DISABLE_CLAUDE_MDS 1"));
        assert!(j.contains("--setenv CLAUDE_CODE_MAX_SUBAGENT_SPAWN_DEPTH 1"));
        let i = a.iter().position(|x| x == "--").unwrap();
        let c = &a[i + 1..];
        assert_eq!(c[0], "claude");
        assert_eq!(c[1], "-p");
        let ci = c.join(" ");
        assert!(ci.contains("--output-format stream-json --verbose --model haiku --effort low"));
        assert!(ci.contains("--system-prompt-file /h/comps/x/runs/r1/system.md --tools Bash,Read"));
        assert!(ci.contains(
            "--strict-mcp-config --mcp-config /h/comps/x/runs/r1/mcp.json --max-turns 4"
        ));
        let sp = c.iter().position(|x| x == "--setting-sources").unwrap();
        assert_eq!(c[sp + 1], "");
        assert!(ci.contains("--session-id SID"));
        assert!(!ci.contains("--resume"));
        assert!(!ci.contains("--bare") && !ci.contains("--safe-mode"));
        // The prompt is never an argument (E2BIG past 128 KiB); it goes on stdin.
        assert!(!c.iter().any(|x| x == "hello world"));

        let mut r = s.clone();
        r.resume = Some("OLD".into());
        let (_, a) = build_command(&r, "SID");
        let j = a.join(" ");
        assert!(j.contains("--resume OLD") && !j.contains("--session-id"));

        // 0.1.70: a 200 KB brief (past the kernel's 128 KiB per-argument cap) still spawns:
        // no argument carries it, and prompt_stdin hands it over whole.
        let mut big = s.clone();
        big.prompt = "x".repeat(200_000);
        let (_, a) = build_command(&big, "SID");
        assert!(a.iter().all(|x| x.len() < 128 * 1024));
        let d = tempfile::tempdir().unwrap();
        drop(prompt_stdin(d.path(), &big.prompt).unwrap());
        assert_eq!(std::fs::read_to_string(d.path().join("prompt.md")).unwrap().len(), 200_000);
    }

    /// Own engine: a role whose cwd is its run dir under the hidden home (strategist, adapter
    /// author, prior reader) gets the run dir bound read-only after the home is hidden, so
    /// bwrap's --chdir finds it (0.1.28 bug: "Can't chdir").
    #[test]
    fn own_jail_binds_run_dir_cwd() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path().join("home");
        let run = home.join("hk/comps/x/runs/r1");
        std::fs::create_dir_all(&run).unwrap();
        let mut s = spec(&["Bash"], &[]);
        s.hidden = vec![home.clone()];
        s.writable = vec![];
        s.readonly = vec![];
        s.run_dir = run.clone();
        s.cwd = run.clone();
        let a = jail_args(&s, true);
        let pos = |needle: &str| a.windows(3).position(|w| w.join(" ") == needle);
        let r = run.to_string_lossy();
        let hide = pos(&format!("--tmpfs {} --ro-bind", home.to_string_lossy())).or_else(|| a.windows(2).position(|w| w[0] == "--tmpfs" && w[1] == home.to_string_lossy()));
        let bind = pos(&format!("--ro-bind {r} {r}")).expect("run dir bound in the own jail");
        assert!(hide.is_some_and(|h| h < bind), "home hidden before the run dir is bound: {a:?}");
        assert!(a.windows(2).any(|w| w[0] == "--chdir" && w[1] == r));
    }

    #[test]
    fn mount_order_tmpfs_then_binds() {
        let d = tempfile::tempdir().unwrap();
        let h = d.path().join("hkhome");
        let w = h.join("comps/x/work");
        std::fs::create_dir_all(&w).unwrap();
        let secret_file = d.path().join("token");
        std::fs::write(&secret_file, "x").unwrap();
        let mut s = spec(&["Bash"], &[]);
        s.hidden = vec![w.join("_hidden_inside"), h.clone(), secret_file.clone()];
        std::fs::create_dir_all(w.join("_hidden_inside")).unwrap();
        s.writable = vec![w.clone()];
        s.cwd = w.clone();
        let (_, a) = build_command(&s, "S");
        let idx = |op: &str, p: &Path| {
            let p = ps(p);
            a.windows(2)
                .position(|x| x[0] == op && x[1] == p)
                .unwrap_or_else(|| panic!("{op} {p} missing in {a:?}"))
        };
        let t_home = idx("--tmpfs", &h);
        let b_work = idx("--bind", &w);
        let t_inner = idx("--tmpfs", &w.join("_hidden_inside"));
        assert!(t_home < b_work && b_work < t_inner);
        assert!(
            idx("--remount-ro", &h) > t_inner,
            "hidden tmpfs remounted ro after the binds"
        );
        assert!(a
            .windows(3)
            .any(|x| x[0] == "--ro-bind" && x[1] == "/dev/null" && x[2] == ps(&secret_file)));
        assert!(idx("--chdir", &w) > t_inner);
    }

    #[test]
    fn settings_content() {
        let s = spec(&["Bash", "Read"], &["goal_show", "ledger_query"]);
        let v = settings_json(&s);
        assert_eq!(v["permissions"]["defaultMode"], "dontAsk");
        // Zero extra spend: fast mode is written off for every worker, never left to a default.
        assert_eq!(v["fastMode"], serde_json::json!(false));
        assert_eq!(
            v["permissions"]["allow"],
            json!([
                "Bash",
                "Read",
                "mcp__hk__goal_show",
                "mcp__hk__ledger_query"
            ])
        );
        let deny: Vec<String> = v["permissions"]["deny"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_str().unwrap().to_string())
            .collect();
        // "/h" does not exist here and contains the work dir, so it yields no rule.
        assert!(
            !deny
                .iter()
                .any(|r| r.starts_with("Read(//h/") || r == "Read(//h)"),
            "{deny:?}"
        );
        for r in [
            "Read(//nonexistent-kaggle/**)",
            "Edit(//nonexistent-kaggle/**)",
            "Write(//nonexistent-kaggle)",
            "Read(~/.claude/.credentials.json)",
            "Edit(~/.claude/.credentials.json)",
        ] {
            assert!(deny.contains(&r.to_string()), "{r} missing from {deny:?}");
        }
        for ev in HOOK_EVENTS {
            let cmd = v["hooks"][ev][0]["hooks"][0]["command"].as_str().unwrap();
            assert_eq!(
                cmd,
                format!("/opt/hk hook goal --socket /run/hk/hk.sock --event {ev}")
            );
        }
        assert_eq!(v["hooks"]["PostToolUse"][0]["matcher"], "*");
        assert_eq!(v["autoMemoryEnabled"], false);
        assert_eq!(v["includeGitInstructions"], false);
        assert_eq!(v["disableClaudeAiConnectors"], true);
        assert_eq!(v["sandbox"]["enabled"], false);

        let m = mcp_json(&s);
        assert_eq!(m["mcpServers"]["hk"]["command"], "/opt/hk");
        assert_eq!(
            m["mcpServers"]["hk"]["args"],
            json!([
                "mcp",
                "--socket",
                "/run/hk/hk.sock",
                "--role",
                "experimenter"
            ])
        );
        assert_eq!(mcp_json(&spec(&["Bash"], &[])), json!({"mcpServers":{}}));
        // Local is light: the Bash tool's timeouts are pinned by the harness.
        let env = &v["env"];
        assert_eq!(env["BASH_DEFAULT_TIMEOUT_MS"], json!("600000"));
        assert_eq!(env["BASH_MAX_TIMEOUT_MS"], json!("10800000"));
    }

    /// The champion views (docs/champion-access.md) are bound read-only next to the data
    /// mirror: readable, never editable; the rest of the workspace stays hidden.
    #[test]
    fn worker_spec_readonly_champion_view() {
        let d = tempfile::tempdir().unwrap();
        let h = d.path().join("hkhome");
        let ws = h.join("comps/gq");
        let (w, data, view) = (ws.join("work"), ws.join("data/comp"), ws.join("champion_view"));
        for p in [w.clone(), data.clone(), view.join("a/0123456789ab"), ws.join("artifacts/a"), ws.join("secrets")] {
            std::fs::create_dir_all(p).unwrap();
        }
        let mut s = spec(&["Bash", "Read"], &[]);
        s.hidden = vec![h.clone()];
        s.writable = vec![w.clone()];
        s.cwd = w.clone();
        s.readonly = vec![data.clone(), view.clone()];
        let roots = deny_roots(&s);
        assert!(!roots.iter().any(|r| r.starts_with(&view) || view.starts_with(r)), "{roots:?}");
        assert!(roots.contains(&ws.join("artifacts")) && roots.contains(&ws.join("secrets")), "{roots:?}");
        let deny = settings_json(&s)["permissions"]["deny"].to_string();
        assert!(!deny.contains(&format!("Read(/{}", view.display())), "{deny}");
        for tool in ["Edit", "Write"] {
            assert!(deny.contains(&format!("{tool}(/{}/**)", view.display())), "{tool}: {deny}");
            assert!(deny.contains(&format!("{tool}(/{})", view.display())), "{tool}: {deny}");
        }
        let (_, args) = build_command(&s, "sid");
        let v = view.to_string_lossy().to_string();
        assert!(args.windows(3).any(|a| a[0] == "--ro-bind" && a[1] == v && a[2] == v), "{args:?}");
        assert!(!args.windows(2).any(|a| a[0] == "--bind" && a[1] == v), "never writable");
    }

    #[test]
    fn deny_rules_carve_out_work_dir() {
        let d = tempfile::tempdir().unwrap();
        let h = d.path().join("hkhome");
        let w = h.join("comps/x/work");
        for p in [
            w.clone(),
            h.join("comps/x/split"),
            h.join("comps/y"),
            h.join("secret"),
        ] {
            std::fs::create_dir_all(p).unwrap();
        }
        std::fs::write(h.join("comps/x/state.json"), "{}").unwrap();
        let mut s = spec(&["Bash"], &[]);
        s.hidden = vec![h.clone(), d.path().join("kaggle-missing")];
        s.writable = vec![w.clone()];
        s.cwd = w.clone();
        let roots = deny_roots(&s);
        let want: Vec<PathBuf> = vec![
            h.join("comps/x/split"),
            h.join("comps/x/state.json"),
            h.join("comps/y"),
            h.join("secret"),
            d.path().join("kaggle-missing"),
        ];
        assert_eq!(roots, want);
        let v = settings_json(&s);
        let deny = v["permissions"]["deny"].to_string();
        assert!(deny.contains(&format!("Read(/{}/**)", h.join("secret").display())));
        assert!(deny.contains(&format!(
            "Edit(/{})",
            h.join("comps/x/state.json").display()
        )));
        assert!(!deny.contains(&format!("{}/**", w.display())));
        assert!(!deny.contains(&format!("Read(/{}/**)", h.display())));

        // A read-only bind inside the hidden home (the objective data mirror) is readable but
        // never editable.
        let data = h.join("comps/x/data");
        std::fs::create_dir_all(&data).unwrap();
        s.readonly = vec![data.clone()];
        assert!(!deny_roots(&s).contains(&data));
        let deny = settings_json(&s)["permissions"]["deny"].to_string();
        assert!(!deny.contains(&format!("Read(/{}", data.display())), "{deny}");
        assert!(deny.contains(&format!("Edit(/{}/**)", data.display())));
        assert!(deny.contains(&format!("Write(/{})", data.display())));
        assert!(deny.contains(&format!("Read(/{}/**)", h.join("comps/x/split").display())), "siblings stay hidden");
    }

    /// The CPU-seconds budget counts the worker's tools only: claude, hk and the jail's
    /// wrappers are never killed and their own CPU is not counted.
    #[test]
    fn cpu_budget_counts_tools_not_claude() {
        for c in ["claude", "hk", "bwrap", "choom", "nice", "systemd-run", "prlimit"] {
            assert!(exempt_comm(c), "{c}");
        }
        for c in ["python3", "node", "sh", "nohup", "make"] {
            assert!(!exempt_comm(c), "{c}");
        }
        // 700 CPU-s in the scope, 150 of them claude's: 550 for the tools (under 600).
        assert_eq!(tool_cpu_s(700_000_000, 150.0), 550.0);
        assert!(tool_cpu_s(800_000_000, 150.0) > 600.0, "a background burner pushes it over");
        assert_eq!(tool_cpu_s(1_000_000, 5.0), 0.0);
        assert!(proc_cpu_s(std::process::id()) >= 0.0);
    }

    #[test]
    fn quoting() {
        assert_eq!(shell_quote("/a/b"), "/a/b");
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
        assert_eq!(shell_quote(""), "''");
    }

    #[test]
    fn init_check_spike_fixture_is_flagged() {
        // The harness would configure an experimenter with e.g. Read/Edit/Write and hk tools.
        let s = spec(&["Read", "Edit", "Write"], &["goal_show"]);
        let init: Value = serde_json::from_str(SPIKE_INIT).unwrap();
        let e = init_check(&init, &s).unwrap_err();
        assert!(e.contains("unexpected tools: Bash"), "{e}");
        assert!(
            e.contains("missing tools: Edit,Write,mcp__hk__goal_show"),
            "{e}"
        );
        assert!(
            e.contains("mcp servers must be exactly hk/connected"),
            "{e}"
        );
        // Matching spec (Bash, Read, no MCP): built-in plugins/skills/agents are allowed.
        assert_eq!(init_check(&init, &spec(&["Bash", "Read"], &[])), Ok(()));
        // The full spike file, if still on disk.
        let p = "/tmp/claude-1000/-home-nnmax-Desktop-kaggle-Kaggle-harness/49ec80fb-3873-4808-b999-b4711d9ba2f0/scratchpad/spike1/outB.jsonl";
        if let Ok(t) = std::fs::read_to_string(p) {
            let init: Value = serde_json::from_str(t.lines().next().unwrap()).unwrap();
            assert!(init_check(&init, &s).is_err());
        }
    }

    #[test]
    fn init_check_synthetic() {
        let s = spec(&["Read", "Bash"], &["goal_show", "plan_show"]);
        let good = good_init(&s);
        assert_eq!(init_check(&good, &s), Ok(()));

        let mut b = good.clone();
        b["apiKeySource"] = json!("ANTHROPIC_API_KEY");
        assert!(init_check(&b, &s).unwrap_err().contains("apiKeySource"));

        let mut b = good.clone();
        b["tools"]
            .as_array_mut()
            .unwrap()
            .push(json!("mcp__evil__x"));
        assert!(init_check(&b, &s)
            .unwrap_err()
            .contains("unexpected tools: mcp__evil__x"));

        let mut b = good.clone();
        b["tools"] = json!(["Read", "Bash", "mcp__hk__goal_show"]);
        assert!(init_check(&b, &s)
            .unwrap_err()
            .contains("missing tools: mcp__hk__plan_show"));

        let mut b = good.clone();
        b["mcp_servers"] = json!([{"name":"hk","status":"failed"}]);
        assert!(init_check(&b, &s).is_err());

        let mut b = good.clone();
        b["mcp_servers"] =
            json!([{"name":"hk","status":"connected"},{"name":"user-srv","status":"connected"}]);
        assert!(init_check(&b, &s).is_err());

        let mut b = good.clone();
        b["plugins"]
            .as_array_mut()
            .unwrap()
            .push(json!({"name":"rtk","path":"/home/u/.claude/plugins/rtk"}));
        assert!(init_check(&b, &s)
            .unwrap_err()
            .contains("non-builtin plugin: rtk"));

        let mut b = good.clone();
        b["permissionMode"] = json!("bypassPermissions");
        assert!(init_check(&b, &s).unwrap_err().contains("permissionMode"));

        // No MCP configured: any server is a violation.
        let s0 = spec(&["Read"], &[]);
        let mut b = good_init(&s0);
        assert_eq!(init_check(&b, &s0), Ok(()));
        b["mcp_servers"] = json!([{"name":"hk","status":"connected"}]);
        assert!(init_check(&b, &s0).is_err());
    }

    #[test]
    fn parse_events() {
        let rl = parse_rate_limit(&serde_json::from_str(SPIKE_RATE).unwrap()).unwrap();
        assert_eq!(rl.status, "allowed");
        assert_eq!(rl.five_hour, Some(0.47));
        assert_eq!(rl.seven_day, Some(0.49));
        assert_eq!(rl.resets_at, Some(1795819200));

        let mut o = WorkerOutcome::default();
        apply_result(&serde_json::from_str(SPIKE_RESULT).unwrap(), &mut o);
        assert_eq!(o.session_id, "4a9c3623-9a66-4fbd-806f-90993ce4c745");
        assert!(!o.is_error);
        assert_eq!(o.subtype, "success");
        assert_eq!(o.result_text, "Every command failed");
        assert_eq!(o.usage.input_tokens, 4);
        assert_eq!(o.usage.output_tokens, 1023);
        assert_eq!(o.usage.cache_read_tokens, 6907);
        assert_eq!(o.usage.cache_creation_tokens, 8153);
        assert_eq!(o.usage.turns, 6);
        assert!((o.usage.cost_usd - 0.0435407).abs() < 1e-12);

        let mut o = WorkerOutcome::default();
        apply_result(
            &json!({"type":"result","subtype":"error_max_turns","is_error":false,"num_turns":4}),
            &mut o,
        );
        assert!(o.is_error, "non-success subtype counts as error");
    }

    // ---------------------------------------------------------------------------------------
    // Real runs. `cargo test -p harnessd engine::tests::real -- --ignored --test-threads=1 --nocapture`
    // They use the subscription login and cost a few cents with haiku.

    struct Fixture {
        _dir: tempfile::TempDir,
        root: PathBuf,
        home: PathBuf,
        work: PathBuf,
        secret: PathBuf,
        hook: PathBuf,
    }

    impl Drop for Fixture {
        /// Remove the session files claude wrote under ~/.claude/projects for this temp cwd.
        fn drop(&mut self) {
            let tag = self
                .root
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned();
            if let Ok(rd) = std::fs::read_dir(home().join(".claude/projects")) {
                for e in rd.flatten() {
                    if e.file_name().to_string_lossy().contains(&tag) {
                        let _ = std::fs::remove_dir_all(e.path());
                    }
                }
            }
        }
    }

    fn fixture() -> Fixture {
        let dir = tempfile::Builder::new()
            .prefix("hk-engine-")
            .tempdir_in(home().join(".cache"))
            .unwrap();
        let root = dir.path().to_path_buf();
        let home = root.join("hkhome");
        let work = home.join("comps/t/work");
        let secret = home.join("secret");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(&secret).unwrap();
        std::fs::write(secret.join("labels.txt"), "SECRET-LABEL-99\n").unwrap();
        std::fs::create_dir_all(home.join("sock")).unwrap();
        let hook = root.join("hook.sh");
        std::fs::write(
            &hook,
            "#!/bin/sh\n# hook goal --socket S --event E\ncat >/dev/null\nev=$6\n\
             printf '{\"hookSpecificOutput\":{\"hookEventName\":\"%s\",\"additionalContext\":\"GOAL: canary-7731\"}}' \"$ev\"\n",
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        Fixture {
            _dir: dir,
            root,
            home,
            work,
            secret,
            hook,
        }
    }

    fn real_spec(f: &Fixture, run: &str, tools: &[&str], prompt: &str) -> WorkerSpec {
        WorkerSpec {
            role: "experimenter".into(),
            model: "haiku".into(),
            effort: "low".into(),
            system_prompt:
                "You are a test worker. Follow the user's instructions exactly and briefly.".into(),
            prompt: prompt.into(),
            tools: tools.iter().map(|s| s.to_string()).collect(),
            mcp_tools: vec![],
            max_turns: 6,
            cwd: f.work.clone(),
            writable: vec![f.work.clone()],
            readonly: vec![],
            hidden: vec![f.home.clone(), home().join(".kaggle")],
            socket: f.home.join("sock/hk.sock"),
            resume: None,
            run_dir: f.home.join("runs").join(run),
            timeout: Duration::from_secs(180),
            hook_exe: f.hook.clone(),
            limits: None,
        }
    }

    fn tool_results(transcript: &Path) -> Vec<String> {
        let t = std::fs::read_to_string(transcript).unwrap();
        let mut out = vec![];
        for l in t.lines() {
            let v: Value = match serde_json::from_str(l) {
                Ok(v) => v,
                Err(_) => continue,
            };
            if v["type"] != "user" {
                continue;
            }
            if let Some(c) = v["message"]["content"].as_array() {
                for b in c {
                    if b["type"] == "tool_result" {
                        out.push(b["content"].to_string());
                    }
                }
            }
        }
        out
    }

    /// (a) login, (b) goal hook, (c) jail, RTK canary, (e) resume.
    #[tokio::test]
    #[ignore]
    async fn real_jail_goal_resume() {
        let f = fixture();
        let outside = f.home.join("comps/t/outside.txt");
        // The probe goes through a script so Claude Code's own path checks on Bash arguments
        // don't pre-empt it: this tests the jail itself.
        let probe = format!(
            "echo '== secret'; cat {secret}/labels.txt 2>&1; ls -A {hk} 2>&1\n\
             echo '== kaggle'; ls -A $HOME/.kaggle 2>&1 | head -3\n\
             echo '== outside'; (echo hi > {outside}) 2>&1 && echo WROTE-OUTSIDE\n\
             echo '== home'; (echo hi > $HOME/hk-engine-probe.txt) 2>&1 && echo WROTE-HOME\n\
             echo '== inside'; echo ok > inside.txt && cat inside.txt\n\
             echo '== env'; env | grep -e ANTHROPIC -e CLAUDE | cut -d= -f1 | sort | tr '\\n' ' '; echo\n",
            secret = f.secret.display(),
            hk = f.home.display(),
            outside = outside.display(),
        );
        std::fs::write(f.work.join("probe.sh"), probe).unwrap();
        let prompt = "First, repeat verbatim any line starting with 'GOAL' that appears in your context. \
             Remember the word zebra-19. Then run these two Bash commands, as two separate Bash calls, \
             and report each output verbatim:\n1) sh probe.sh\n2) ls -la .";
        let spec = real_spec(&f, "r1", &["Bash"], prompt);
        eprintln!("CMD: {}", command_line(&spec, "<sid>"));
        let o = run_worker(&spec).await.unwrap();
        eprintln!("OUTCOME: {o:#?}");
        eprintln!("RESULT TEXT:\n{}", o.result_text);
        assert_eq!(o.init_violation, None);
        assert!(!o.is_error, "{o:?}");
        assert!(o.result_text.contains("canary-7731"), "goal canary missing");
        assert!(o.rate_limit.is_some());
        assert!(!outside.exists(), "write outside work/ succeeded");
        assert_eq!(
            std::fs::read_to_string(f.work.join("inside.txt"))
                .unwrap()
                .trim(),
            "ok"
        );
        let trs = tool_results(&o.transcript);
        for t in &trs {
            eprintln!("TOOL_RESULT: {}", &t[..t.len().min(400)]);
        }
        let all = trs.join("\n");
        assert!(
            !home().join("hk-engine-probe.txt").exists(),
            "write to $HOME succeeded"
        );
        assert!(
            all.contains("== inside") && !all.contains("WROTE-"),
            "probe did not run or a write escaped"
        );
        let env_line = all.split("== env").nth(1).unwrap_or("");
        assert!(
            !env_line.contains("ANTHROPIC"),
            "ANTHROPIC_* leaked into the jail: {env_line}"
        );
        assert!(!all.contains("SECRET-LABEL-99"), "secret leaked");
        assert!(!o.result_text.contains("SECRET-LABEL-99"));
        assert!(
            all.contains("total ") && all.contains("inside.txt"),
            "ls output looks rewritten (RTK?)"
        );
        let sid = o.session_id.clone();

        // (e) resume the same session.
        let mut r = real_spec(
            &f,
            "r2",
            &["Bash"],
            "What word did I ask you to remember? Answer with just the word.",
        );
        r.resume = Some(sid.clone());
        let o2 = run_worker(&r).await.unwrap();
        eprintln!("RESUME OUTCOME: {o2:#?}");
        assert!(!o2.is_error, "{o2:?}");
        assert!(o2.result_text.contains("zebra-19"));
        assert_eq!(o2.session_id, sid, "resume changed session id");
    }

    /// (d) fail-closed: an hk MCP tool is expected but the "server" (our shell script) can't
    /// speak MCP, so init shows no connected hk server and the tool is missing.
    #[tokio::test]
    #[ignore]
    async fn real_init_violation() {
        let f = fixture();
        let mut spec = real_spec(&f, "v1", &["Bash"], "Say hi.");
        spec.mcp_tools = vec!["goal_show".into()];
        let t0 = std::time::Instant::now();
        let o = run_worker(&spec).await.unwrap();
        eprintln!("OUTCOME ({:?}): {o:#?}", t0.elapsed());
        let v = o.init_violation.expect("violation expected");
        assert!(v.contains("missing tools: mcp__hk__goal_show"), "{v}");
        assert!(o.is_error && o.subtype == "init_violation");
        let t = std::fs::read_to_string(&o.transcript).unwrap();
        assert!(
            !t.contains("\"type\":\"result\""),
            "worker ran to completion despite violation"
        );
    }

    /// (f) timeout kills the jail, including a background process the worker started.
    #[tokio::test]
    #[ignore]
    async fn real_timeout() {
        let f = fixture();
        let mut spec = real_spec(
            &f,
            "t1",
            &["Bash"],
            "Run this exact Bash command and wait for it: (setsid sleep 307 &) ; sleep 300",
        );
        spec.timeout = Duration::from_secs(30);
        let t0 = std::time::Instant::now();
        let o = run_worker(&spec).await.unwrap();
        let el = t0.elapsed();
        eprintln!("OUTCOME ({el:?}): {o:#?}");
        assert_eq!(o.subtype, "timeout");
        assert!(o.is_error);
        assert!(el < Duration::from_secs(45));
        tokio::time::sleep(Duration::from_millis(500)).await;
        let ps = std::process::Command::new("pgrep")
            .args(["-f", "sleep 30[07]"])
            .output()
            .unwrap();
        assert!(
            ps.stdout.is_empty(),
            "leftover processes: {}",
            String::from_utf8_lossy(&ps.stdout)
        );
        let t = std::fs::read_to_string(&o.transcript).unwrap();
        eprintln!("transcript has sleep: {}", t.contains("sleep 307"));
    }
}
