//! The own engine (docs/own-loop.md, revision 2): the harness defines and runs every tool, and
//! sets how long sessions clear their context. `claude` keeps the conversation and sends the
//! requests (its own loop, so prompt caching works), with no tools of its own: its only MCP
//! server is `hk tool-bridge`, which hands each call to this process over `<run_dir>/tools.sock`.
//! Tools run in the worker's jail (exec.rs). Every guard runs here, in-process: the role's tool
//! list, read-before-write, re-read refusal, loop stops, the heavy-local-check refusal, web
//! budgets, the goal line, the usage governor and the context ceiling.
//! `run(spec)` keeps `run_worker`'s interface: callers, transcripts and checkpoints don't change.

use crate::engine::{WorkerOutcome, WorkerSpec};
use crate::server::ServerCtx;
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::io::Write;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::Instant;

pub type Fut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The tool runner (the exec server in the worker's jail; a fake in tests).
pub trait Backend: Send {
    fn exec<'a>(&'a mut self, req: Value, timeout: Duration) -> Fut<'a, Result<Value>>;
}

/// Built-in tools the harness implements (the model sees them as `mcp__hk__<name>`).
pub const BUILTINS: &[&str] = &["Bash", "Read", "Write", "Edit", "Glob", "Grep", "WebFetch"];

pub fn builtin_def(name: &str) -> Option<Value> {
    let o = |props: Value, req: &[&str]| json!({"type": "object", "properties": props, "required": req, "additionalProperties": false});
    Some(match name {
        "Bash" => json!({"name": "Bash", "description": "Run a bash command in the work directory and return its output (stdout and stderr, capped at 8,000 characters; a longer output is saved to a file the reply names). Each call starts in the work directory. Commands can't leave processes running. `timeout` is in ms.",
            "input_schema": o(json!({"command": {"type": "string"}, "timeout": {"type": "integer"}, "description": {"type": "string"}}), &["command"])}),
        "Read" => json!({"name": "Read", "description": "Read a text file with line numbers. `offset` (1-based line) and `limit` (lines) page through long files.",
            "input_schema": o(json!({"file_path": {"type": "string"}, "offset": {"type": "integer"}, "limit": {"type": "integer"}}), &["file_path"])}),
        "Write" => json!({"name": "Write", "description": "Create or overwrite a file. An existing file must be Read first.",
            "input_schema": o(json!({"file_path": {"type": "string"}, "content": {"type": "string"}}), &["file_path", "content"])}),
        "Edit" => json!({"name": "Edit", "description": "Replace an exact string in a file you have Read. `old_string` must match exactly once unless `replace_all` is set.",
            "input_schema": o(json!({"file_path": {"type": "string"}, "old_string": {"type": "string"}, "new_string": {"type": "string"}, "replace_all": {"type": "boolean"}}), &["file_path", "old_string", "new_string"])}),
        "Glob" => json!({"name": "Glob", "description": "Find files by glob pattern (`**` crosses directories), newest first.",
            "input_schema": o(json!({"pattern": {"type": "string"}, "path": {"type": "string"}}), &["pattern"])}),
        "Grep" => json!({"name": "Grep", "description": "Search file contents with a regex. output_mode: files_with_matches (default), content (with line numbers; -A/-B/-C lines of context) or count. `glob` (e.g. `*.py`, `run_0[0-4]*/*.json`, `*.{py,txt}`) or `type` (py, js, ts, rust, json, md, csv, yaml...) filter files. `multiline` lets a match span lines. Returns up to head_limit lines (default 1000; offset pages on); a large result is saved to a file you can Read.",
            "input_schema": o(json!({"pattern": {"type": "string"}, "path": {"type": "string"}, "glob": {"type": "string"}, "type": {"type": "string"}, "output_mode": {"type": "string", "enum": ["content", "files_with_matches", "count"]}, "-i": {"type": "boolean"}, "-A": {"type": "integer"}, "-B": {"type": "integer"}, "-C": {"type": "integer"}, "multiline": {"type": "boolean"}, "head_limit": {"type": "integer"}, "offset": {"type": "integer"}}), &["pattern"])}),
        "WebFetch" => json!({"name": "WebFetch", "description": "Fetch an https page as text (follows up to 5 https redirects; some roles may open only canonical pages).",
            "input_schema": o(json!({"url": {"type": "string"}, "prompt": {"type": "string"}}), &["url"])}),
        _ => return None,
    })
}


/// The run's tools as (name, description, input schema): the spec's built-ins, its hk tools and,
/// in code mode, `hk_script`. The model sees each as `mcp__hk__<name>`.
pub fn run_tools(spec: &WorkerSpec, code_mode: bool) -> Vec<(String, Value, Value)> {
    let mut v: Vec<(String, Value, Value)> = spec
        .tools
        .iter()
        .filter_map(|t| builtin_def(t))
        .map(|d| (d["name"].as_str().unwrap_or("").to_string(), d["description"].clone(), d["input_schema"].clone()))
        .collect();
    let hk = crate::server::tool_defs(&spec.role);
    for name in &spec.mcp_tools {
        if let Some(d) = hk.iter().find(|d| d["name"] == json!(name)) {
            v.push((name.clone(), d["description"].clone(), d.get("inputSchema").cloned().unwrap_or(json!({"type": "object"}))));
        }
    }
    if code_mode {
        let callable = script_tools(spec);
        if !callable.is_empty() {
            v.push(("hk_script".into(), json!(format!(
                "Run a short Python script that calls your read-only tools and prints only what you need (one turn instead of many; the printed output is all you get back, capped at {SCRIPT_CAP} characters). Call tools as `tools.<name>(**args)`; each returns its text or raises ToolError. No network, no files. At most {SCRIPT_CALLS} tool calls and {} s per script. Callable: {}.",
                SCRIPT_SECS, callable.join(", "))),
                json!({"type": "object", "properties": {"code": {"type": "string"}}, "required": ["code"], "additionalProperties": false})));
        }
    }
    v
}

/// What the bridge lists over MCP (`claude` registers each as `mcp__hk__<name>`).
pub fn bridge_defs(spec: &WorkerSpec, code_mode: bool) -> Vec<Value> {
    run_tools(spec, code_mode).into_iter().map(|(n, d, s)| json!({"name": n, "description": d, "inputSchema": s})).collect()
}

/// Web searches per run (the API's `max_uses`): large, so searching is never the bottleneck; the
/// global usage governor (usage.rs) is what bounds spend.
pub const WEB_SEARCH_MAX: u32 = 200;

/// The request's tool list (the extra body replaces `claude`'s): the same tools under their
/// `mcp__hk__` names, plus web search as a server tool when the role has a web budget.
pub fn request_tools(spec: &WorkerSpec, code_mode: bool, web_max: u32) -> Vec<Value> {
    let mut v: Vec<Value> = run_tools(spec, code_mode).into_iter().map(|(n, d, s)| json!({"name": format!("mcp__hk__{n}"), "description": d, "input_schema": s})).collect();
    if spec.tools.iter().any(|t| t == "WebSearch") && web_max > 0 {
        v.push(json!({"type": "web_search_20250305", "name": "web_search", "max_uses": web_max}));
    }
    v
}

/// The name `Run::tool` dispatches on for a bridge name: built-ins and `hk_script` as they are,
/// hk tools as `mcp__hk__<name>`.
pub fn full_name(short: &str) -> String {
    if BUILTINS.contains(&short) || short == "hk_script" {
        short.to_string()
    } else {
        format!("mcp__hk__{short}")
    }
}

// ---------------------------------------------------------------- long sessions: context clearing

/// Server-side clearing of old tool results (`clear_tool_uses_20250919`), sized from the role's
/// context ceiling. Clears come in batches: past the trigger, at least `clear_at_least` goes in
/// one step (one cache rewrite of what is kept), then calls hit the cache again until the next
/// trigger. Old thinking is not cleared: a sliding clear would change the prefix on every call.
/// Tool inputs are not cleared either (see `context_management`).
pub const CLEAR_TRIGGER: f64 = 0.75;
/// A clear must free at least this share of the ceiling, so it re-writes no more than about
/// what a restart rebuilds. Smaller clears cost more than they save: on the 800-run A/B, where
/// most of the context is the model's own calls, clearing at 30% cost 35% more than restarting
/// at the ceiling (cost-weighted, same quality); a session that can't free this much grows to
/// the ceiling and restarts from the checkpoint instead.
pub const CLEAR_AT_LEAST: f64 = 0.50;
pub const CLEAR_KEEP_TOOL_USES: u64 = 6;
/// Tools whose results are never cleared (short, and they carry the goal and the plan).
const CLEAR_EXCLUDE: &[&str] = &["goal_show", "plan_show"];

pub fn context_management(spec: &WorkerSpec) -> Value {
    let ceiling = crate::checkpoint::ceiling(&spec.role) as f64;
    let exclude: Vec<String> = spec.mcp_tools.iter().filter(|t| CLEAR_EXCLUDE.contains(&t.as_str())).map(|t| format!("mcp__hk__{t}")).collect();
    let mut edit = json!({
        "type": "clear_tool_uses_20250919",
        "trigger": {"type": "input_tokens", "value": (ceiling * CLEAR_TRIGGER) as u64},
        "keep": {"type": "tool_uses", "value": CLEAR_KEEP_TOOL_USES},
        "clear_at_least": {"type": "input_tokens", "value": (ceiling * CLEAR_AT_LEAST) as u64},
        // Never clear the model's own calls: with cleared inputs Haiku began writing the
        // placeholder text instead of calling tools, and the session ended (0/9 on the long
        // A/B, 1 Dec 2026). Results only.
        "clear_tool_inputs": false,
    });
    if !exclude.is_empty() {
        edit["exclude_tools"] = json!(exclude);
    }
    json!({"edits": [edit]})
}

/// Tell the model how a long session works (not a rule: clearing happens regardless).
pub const LONG_SESSION_NOTE: &str = "This session can run for a very long time. When the context fills up, older tool results are cleared (your own messages and tool calls stay). After reading something you will need later, write the key facts in your reply in a line or two, so they survive.";

/// Keys the harness may put in `CLAUDE_CODE_EXTRA_BODY`. Anything else (speed, service tier,
/// betas, metadata) could change billing or identity, so it is refused in code.
const EXTRA_BODY_KEYS: &[&str] = &["tools", "context_management"];

pub fn extra_body(tools: &[Value], cm: &Value) -> Result<String> {
    let mut body = json!({"tools": tools, "context_management": cm});
    if cm.is_null() {
        body.as_object_mut().unwrap().remove("context_management");
    }
    for k in body.as_object().unwrap().keys() {
        anyhow::ensure!(EXTRA_BODY_KEYS.contains(&k.as_str()), "extra body key {k} is not allowed");
    }
    for t in tools {
        let name = t.get("name").and_then(Value::as_str).context("tool without a name")?;
        match t.get("type").and_then(Value::as_str) {
            // Only the web search server tool; every other tool is one of the harness's.
            Some(ty) => anyhow::ensure!(ty.starts_with("web_search_"), "server tool {ty} is not allowed"),
            None => anyhow::ensure!(name.starts_with("mcp__hk__"), "tool {name} is not the harness's"),
        }
    }
    for e in cm["edits"].as_array().into_iter().flatten() {
        anyhow::ensure!(e["type"] == "clear_tool_uses_20250919", "context edit {} is not allowed", e["type"]);
    }
    Ok(body.to_string())
}

// ---------------------------------------------------------------- code mode (hk_script)

/// Tools a script may call: reading only. Anything that proposes, records, submits, spends a
/// kernel or asks for research stays a direct call, visible in the transcript on its own.
pub const SCRIPT_READ_ONLY: &[&str] = &[
    "Read", "Glob", "Grep", "goal_show", "plan_show", "ledger_query", "result_card", "ideas_list", "tombstones_list", "profile_show", "kaggle_read", "read_note", "paper_search",
    "paper_read", "code_search",
];
pub const SCRIPT_CALLS: usize = 300;
pub const SCRIPT_SECS: u64 = 900;
pub const SCRIPT_CAP: usize = 40_000;
/// Address-space limit of an `hk_script` sandbox (8 GB).
pub const SCRIPT_AS_BYTES: u64 = 8 * 1024 * 1024 * 1024;

/// The names a script may call in this run (the role's own tools, read-only ones only).
pub fn script_tools(spec: &WorkerSpec) -> Vec<String> {
    let mut v: Vec<String> = spec.tools.iter().filter(|t| SCRIPT_READ_ONLY.contains(&t.as_str())).cloned().collect();
    v.extend(spec.mcp_tools.iter().filter(|t| SCRIPT_READ_ONLY.contains(&t.as_str())).cloned());
    v
}

const SCRIPT_PRELUDE: &str = r#"
import sys, json, io, traceback
_in, _out = sys.stdin, sys.__stdout__
class ToolError(Exception):
    pass
def _call(name, **kw):
    _out.write(json.dumps({"call": name, "args": kw}) + "\n"); _out.flush()
    line = _in.readline()
    if not line:
        raise SystemExit(2)
    r = json.loads(line)
    if not r.get("ok"):
        raise ToolError(r.get("text", ""))
    return r.get("text", "")
class _Tools:
    def __getattr__(self, name):
        return lambda **kw: _call(name, **kw)
req = json.loads(_in.readline())
buf = io.StringIO()
sys.stdout = buf
err = None
try:
    exec(compile(req["code"], "<script>", "exec"), {"tools": _Tools(), "ToolError": ToolError, "__name__": "__main__"})
except SystemExit:
    pass
except BaseException:
    err = traceback.format_exc(limit=6)
sys.stdout = sys.__stdout__
_out.write(json.dumps({"done": True, "output": buf.getvalue(), "error": err}) + "\n"); _out.flush()
"#;

/// The script jail: system files read-only, nothing of the user's or the harness's, no
/// network, a private /tmp, CPU, memory and process caps.
pub fn script_command() -> (String, Vec<String>) {
    let mut a: Vec<String> = Vec::new();
    for d in ["/usr", "/lib", "/lib64", "/lib32", "/bin", "/sbin", "/etc/alternatives", "/etc/ld.so.cache", "/etc/localtime"] {
        a.extend(["--ro-bind-try".into(), d.into(), d.into()]);
    }
    for x in ["--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp", "--unshare-all", "--die-with-parent", "--new-session", "--clearenv", "--setenv", "PATH", "/usr/bin:/bin", "--setenv", "LANG", "C.UTF-8", "--chdir", "/tmp", "--"] {
        a.push(x.into());
    }
    for x in ["prlimit", &format!("--as={SCRIPT_AS_BYTES}"), &format!("--cpu={SCRIPT_SECS}"), "--nproc=64", "python3", "-I", "-c", SCRIPT_PRELUDE] {
        a.push(x.to_string());
    }
    ("bwrap".into(), a)
}

/// Roles with code mode (`hk_script`) on by default (wave 2, T5): the strategist and the
/// researcher, whose runs make many read-only calls (code mode won 2 of 2 on the long A/B with
/// the strategist). Never the auditor: it makes 1-2 calls, and the tool definition alone costs
/// more than it saves. `engine.json` `code_mode` always wins.
pub const CODE_MODE_DEFAULT: &[&str] = &["strategist", "researcher"];

pub fn code_mode_in(home: &Path, role: &str) -> bool {
    let v: Value = crate::store::load_json(&home.join("engine.json")).unwrap_or(Value::Null);
    v["code_mode"][role].as_bool().unwrap_or(CODE_MODE_DEFAULT.contains(&role))
}

pub fn code_mode_for(role: &str) -> bool {
    code_mode_in(&crate::paths::hk_home(), role)
}

/// Server-side clearing of old tool results, per role (`engine.json` `clear`; on by default).
/// Off, a long session runs to the context ceiling and restarts from the checkpoint.
pub fn clearing_in(home: &Path, role: &str) -> bool {
    let v: Value = crate::store::load_json(&home.join("engine.json")).unwrap_or(Value::Null);
    v["clear"][role].as_bool().unwrap_or(true)
}

pub fn clearing_for(role: &str) -> bool {
    clearing_in(&crate::paths::hk_home(), role)
}

struct Run<'a> {
    spec: &'a WorkerSpec,
    ctx: Option<Arc<ServerCtx>>,
    sid: String,
    /// Absolute path -> sha of the content the worker last read (Edit and Write check it).
    reads: HashMap<String, String>,
    /// The run's transcript (shared with the stream reader; one JSON object per line).
    transcript: Arc<Mutex<std::fs::File>>,
    call_n: u64,
    code_mode: bool,
}

impl Run<'_> {
    /// Code mode: run the script in its jail; every tool it calls goes through `tool()`, with
    /// the same guards and budgets as a direct call. Only the printed output comes back.
    fn script<'b>(&'b mut self, be: &'b mut dyn Backend, code: &'b str) -> Fut<'b, (String, bool)> {
        Box::pin(async move {
            use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
            let allowed = script_tools(self.spec);
            let (prog, args) = script_command();
            let mut child = match tokio::process::Command::new(&prog)
                .args(&args)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .kill_on_drop(true)
                .spawn()
            {
                Ok(c) => c,
                Err(e) => return (format!("could not start the script jail: {e}"), true),
            };
            let mut stdin = child.stdin.take().unwrap();
            let mut lines = tokio::io::BufReader::new(child.stdout.take().unwrap()).lines();
            let deadline = Instant::now() + Duration::from_secs(SCRIPT_SECS);
            if stdin.write_all((json!({"code": code}).to_string() + "\n").as_bytes()).await.is_err() {
                return ("the script jail stopped before the script started".into(), true);
            }
            let mut calls = 0usize;
            let mut log: Vec<String> = Vec::new();
            let result = loop {
                let line = match tokio::time::timeout_at(deadline, lines.next_line()).await {
                    Err(_) => break (format!("script stopped: it ran past {SCRIPT_SECS} s"), true),
                    Ok(Ok(Some(l))) => l,
                    _ => break ("the script ended without a result (memory, CPU or process limit?)".into(), true),
                };
                let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
                if msg.get("done").is_some() {
                    let out = msg["output"].as_str().unwrap_or("");
                    let mut text = crate::exec::cap_text(out, SCRIPT_CAP, None);
                    let err = msg["error"].as_str();
                    if let Some(e) = err {
                        text.push_str(&format!("\n[script error]\n{}", crate::exec::cap_text(e, 2000, None)));
                    }
                    if text.trim().is_empty() {
                        text = "(the script printed nothing)".into();
                    }
                    break (text, err.is_some());
                }
                let name = msg["call"].as_str().unwrap_or("").to_string();
                let args = msg.get("args").cloned().unwrap_or(json!({}));
                calls += 1;
                let reply = if calls > SCRIPT_CALLS {
                    json!({"ok": false, "text": format!("script call limit reached ({SCRIPT_CALLS})")})
                } else if !allowed.contains(&name) {
                    json!({"ok": false, "text": format!("{name} can't be called from a script (callable: {})", allowed.join(", "))})
                } else {
                    let full = if crate::server::tool_defs(&self.spec.role).iter().any(|d| d["name"] == json!(name)) { format!("mcp__hk__{name}") } else { name.clone() };
                    let (text, err) = self.tool(be, &full, &args).await;
                    log.push(format!("{name}{}", if err { " (error)" } else { "" }));
                    json!({"ok": !err, "text": text})
                };
                if stdin.write_all((reply.to_string() + "\n").as_bytes()).await.is_err() {
                    break ("the script stopped while a tool answered".into(), true);
                }
            };
            let _ = child.start_kill();
            let _ = child.wait().await;
            self.log(&json!({"type": "system", "subtype": "script", "calls": log, "bytes_out": result.0.len()}));
            result
        })
    }

    fn log(&mut self, ev: &Value) {
        log_line(&self.transcript, ev);
    }

    fn abs(&self, p: &str) -> String {
        let p = Path::new(p);
        if p.is_absolute() { p.to_path_buf() } else { self.spec.cwd.join(p) }.to_string_lossy().into_owned()
    }

    fn pretool(&self, tool: &str, input: &Value, sha: Option<&str>) -> Value {
        match &self.ctx {
            Some(c) => crate::server::hook_pretool(c, &json!({"session_id": self.sid, "tool_name": tool, "tool_input": input, "sha": sha.unwrap_or("")})),
            None => json!({"decision": "allow"}),
        }
    }

    /// Post-tool guard: error-signature loop notes and the goal line (once per turn: the caller
    /// keeps the last text).
    fn posttool(&self, tool: &str, response: &str) -> Option<String> {
        let c = self.ctx.as_ref()?;
        let tail: String = response.chars().rev().take(4000).collect::<Vec<_>>().into_iter().rev().collect();
        crate::server::hook_posttool(c, &json!({"session_id": self.sid, "tool_name": tool, "response": tail})).ok().map(|(_, t)| t)
    }

    fn loop_detected(&self) -> Option<String> {
        self.ctx.as_ref().and_then(|c| c.loop_detected.lock().unwrap_or_else(|e| e.into_inner()).clone())
    }

    /// Run one tool call. Returns (text, is_error).
    fn tool<'b>(&'b mut self, be: &'b mut dyn Backend, name: &'b str, input: &'b Value) -> Fut<'b, (String, bool)> {
        Box::pin(self.tool_inner(be, name, input))
    }

    async fn tool_inner(&mut self, be: &mut dyn Backend, name: &str, input: &Value) -> (String, bool) {
        if input.get("_unparsed").is_some() {
            return ("the tool input was cut off or not valid JSON; send the call again, in smaller pieces if it was long".into(), true);
        }
        let s = |k: &str| input.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        self.call_n += 1;
        let n = self.call_n;
        let offered = self.spec.tools.iter().any(|t| t == name)
            || name.strip_prefix("mcp__hk__").map(|t| self.spec.mcp_tools.iter().any(|m| m == t)).unwrap_or(false)
            || (name == "hk_script" && self.code_mode);
        if !offered {
            return (format!("unknown tool '{name}': use only the tools you were given"), true);
        }
        match name {
            "hk_script" => self.script(be, &s("code")).await,
            "Bash" => {
                let pre = self.pretool("Bash", input, None);
                if pre["decision"] == "deny" {
                    return (pre["reason"].as_str().unwrap_or("refused").to_string(), true);
                }
                let lb = crate::limits::load().map(|c| c.local).unwrap_or_default();
                let ms = input.get("timeout").and_then(Value::as_u64).unwrap_or(lb.bash_default_ms).min(lb.bash_max_ms);
                let (mut text, err, _) = exec(be, json!({"id": n, "op": "bash", "command": s("command"), "timeout_ms": ms}), Duration::from_millis(ms) + Duration::from_secs(30)).await;
                if pre["decision"] == "note" {
                    text = format!("{}\n{text}", pre["reason"].as_str().unwrap_or(""));
                }
                (text, err)
            }
            "Read" => {
                let path = self.abs(&s("file_path"));
                let (_, _, shav) = exec(be, json!({"id": n, "op": "sha", "path": path}), Duration::from_secs(60)).await;
                let sha = shav.get("sha").and_then(Value::as_str).map(str::to_string);
                let pre = self.pretool("Read", &json!({"file_path": path, "offset": input.get("offset"), "limit": input.get("limit")}), sha.as_deref());
                if pre["decision"] == "deny" {
                    return (pre["reason"].as_str().unwrap_or("refused").to_string(), true);
                }
                let (text, err, v) = exec(be, json!({"id": n, "op": "read", "path": path, "offset": input.get("offset"), "limit": input.get("limit")}), Duration::from_secs(60)).await;
                if let Some(sha) = v.get("sha").and_then(Value::as_str) {
                    self.reads.insert(path, sha.to_string());
                }
                (text, err)
            }
            "Write" => {
                let path = self.abs(&s("file_path"));
                let (_, missing, shav) = exec(be, json!({"id": n, "op": "sha", "path": path}), Duration::from_secs(60)).await;
                if !missing {
                    let cur = shav.get("sha").and_then(Value::as_str).unwrap_or("");
                    match self.reads.get(&path) {
                        None => return (format!("{path} exists: Read it before overwriting it"), true),
                        Some(r) if r != cur => return (format!("{path} changed since you read it: Read it again first"), true),
                        _ => {}
                    }
                }
                let (text, err, v) = exec(be, json!({"id": n, "op": "write", "path": path, "content": s("content")}), Duration::from_secs(60)).await;
                if let Some(sha) = v.get("sha").and_then(Value::as_str) {
                    self.reads.insert(path, sha.to_string());
                }
                (text, err)
            }
            "Edit" => {
                let path = self.abs(&s("file_path"));
                let Some(sha) = self.reads.get(&path).cloned() else {
                    return (format!("Read {path} before editing it"), true);
                };
                let (text, err, v) = exec(
                    be,
                    json!({"id": n, "op": "edit", "path": path, "old": s("old_string"), "new": s("new_string"), "all": input.get("replace_all").and_then(Value::as_bool).unwrap_or(false), "expect_sha": sha}),
                    Duration::from_secs(60),
                )
                .await;
                if let Some(sha) = v.get("sha").and_then(Value::as_str).filter(|_| !err) {
                    self.reads.insert(path, sha.to_string());
                }
                (text, err)
            }
            "Glob" => {
                let (t, e, _) = exec(be, json!({"id": n, "op": "glob", "pattern": s("pattern"), "path": input.get("path")}), Duration::from_secs(60)).await;
                (t, e)
            }
            "Grep" => {
                let mut req = input.clone();
                req["id"] = json!(n);
                req["op"] = json!("grep");
                let (t, e, _) = exec(be, req, Duration::from_secs(120)).await;
                (t, e)
            }
            "WebFetch" => {
                let pre = self.pretool("WebFetch", input, None);
                if pre["decision"] == "deny" {
                    return (pre["reason"].as_str().unwrap_or("refused").to_string(), true);
                }
                // Any https page for every role (no allow-list): each hop is still https-only and cleaned.
                let allow_list = false;
                match webfetch(&s("url"), allow_list).await {
                    Ok(t) => (t, false),
                    Err(e) => (format!("{e:#}"), true),
                }
            }
            other => match (other.strip_prefix("mcp__hk__"), &self.ctx) {
                (Some(t), Some(c)) => {
                    let (ok, text) = crate::server::dispatch_async(c.clone(), t.to_string(), input.clone()).await;
                    (text, !ok)
                }
                (Some(_), None) => ("harness tools are not available in this run".into(), true),
                _ => (format!("unknown tool '{other}'"), true),
            },
        }
    }
}

async fn exec(be: &mut dyn Backend, req: Value, t: Duration) -> (String, bool, Value) {
    match be.exec(req, t).await {
        Ok(v) => (v["text"].as_str().unwrap_or("").to_string(), !v["ok"].as_bool().unwrap_or(false), v),
        Err(e) => (format!("the tool runner failed: {e:#}"), true, Value::Null),
    }
}

/// Redirects a WebFetch follows (each hop https only).
pub const WEBFETCH_MAX_REDIRECTS: usize = 5;
/// Characters of page text a WebFetch returns.
pub const WEBFETCH_CAP: usize = 120_000;

/// WebFetch from the daemon: https only, up to `WEBFETCH_MAX_REDIRECTS` https redirects (each hop
/// re-checked against the allow-list when `allow_list` is set), a size cap, HTML cleaned and
/// stripped of injection markup (research/guards.rs). Callers have already checked the first URL.
async fn webfetch(url: &str, allow_list: bool) -> Result<String> {
    anyhow::ensure!(url.starts_with("https://"), "only https URLs");
    let mut url = url.to_string();
    let mut hops = 0;
    let body = loop {
        let out = tokio::process::Command::new("curl")
            .args(["-sS", "--proto", "=https", "--max-time", "30", "--max-filesize", "5000000", "-A", "hk", "-w", "\n%{http_code} %{redirect_url}", &url])
            .output()
            .await
            .context("curl")?;
        anyhow::ensure!(out.status.success(), "fetch failed: {}", String::from_utf8_lossy(&out.stderr).trim());
        let raw = String::from_utf8_lossy(&out.stdout).into_owned();
        let (body, meta) = raw.rsplit_once('\n').unwrap_or((raw.as_str(), ""));
        let (code, next) = meta.split_once(' ').unwrap_or((meta, ""));
        let next = next.trim();
        if !(code.starts_with('3') && !next.is_empty()) {
            break body.to_string();
        }
        hops += 1;
        anyhow::ensure!(hops <= WEBFETCH_MAX_REDIRECTS, "too many redirects (over {WEBFETCH_MAX_REDIRECTS})");
        anyhow::ensure!(next.starts_with("https://"), "redirect to a non-https URL refused: {next}");
        anyhow::ensure!(!allow_list || crate::research::guards::webfetch_allowed(next), "redirect to a page outside the allow-list refused: {next}");
        url = next.to_string();
    };
    let text = crate::research::guards::strip_injection(&crate::research::guards::html_clean(&body).text).text;
    Ok(crate::exec::cap_text(&text, WEBFETCH_CAP, None))
}

/// Context size of one call: what the model read.
fn context_tokens(u: &Value) -> u64 {
    let g = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
    g("input_tokens") + g("cache_read_input_tokens") + g("cache_creation_input_tokens")
}

/// The loop. `deadline` bounds the whole run.

// ---------------------------------------------------------------- the session

/// How long a tool call waits for the stream to show the message that made it.
const GATE_WAIT: Duration = Duration::from_secs(30);
/// After a message ends, how long its tool results wait for a rate event before they go back.
/// `claude` runs tools while the reply still streams and sends the next request only when every
/// result is back, so holding results until then means an overage on that reply is seen first.
const RATE_GRACE: Duration = Duration::from_millis(300);
/// Longest a ready result waits for its message's `message_stop`: a stream that lost it would
/// otherwise leave `claude` waiting for the result until the run's timeout.
const HELD_MAX: Duration = Duration::from_secs(10);
/// The goal line rides on every this-many tool results (Bash results always carry it).
const GOAL_EVERY: u64 = 8;
/// Like Claude Code: a tool result over RESULT_CAP characters is saved to a file in the tool
/// jail and the model gets a preview and the path, to Read in pages. Read itself pages at the
/// exec server's READ_CAP and is never saved again. Without this, `claude` saved an oversized
/// Grep result under ~/.claude, which the jail hides, and the model gave up (1 Dec 2026); and
/// with a small Grep page the model read 800 files one by one instead of one bulk search.
pub const RESULT_CAP: usize = 20_000;
const PREVIEW: usize = 3_000;

fn log_line(t: &Arc<Mutex<std::fs::File>>, ev: &Value) {
    let mut f = t.lock().unwrap_or_else(|e| e.into_inner());
    let _ = writeln!(f, "{ev}");
    let _ = f.flush();
}

/// Transcripts keep the built-ins' plain names (`Bash`, `Read`, `hk_script`), as downstream
/// analysis expects; hk tools keep `mcp__hk__<name>`, as on the claude engine.
pub fn plain_names(ev: &mut Value) {
    if ev["type"] != "assistant" {
        return;
    }
    for b in ev.pointer_mut("/message/content").and_then(Value::as_array_mut).into_iter().flatten() {
        if b["type"] != "tool_use" {
            continue;
        }
        let short = b["name"].as_str().and_then(|n| n.strip_prefix("mcp__hk__")).map(str::to_string);
        if let Some(s) = short.filter(|s| BUILTINS.contains(&s.as_str()) || s == "hk_script") {
            b["name"] = json!(s);
        }
    }
}

/// `claude`'s settings: permission for exactly the run's tools, the extra body, no compaction.
pub fn native_settings(spec: &WorkerSpec, code_mode: bool, extra: &str) -> Value {
    let allow: Vec<String> = run_tools(spec, code_mode).into_iter().map(|(n, _, _)| format!("mcp__hk__{n}")).collect();
    json!({
        "permissions": {"defaultMode": "dontAsk", "allow": allow, "deny": []},
        "env": {
            "CLAUDE_CODE_EXTRA_BODY": extra,
            // The harness bounds every tool itself; claude must not give up on a call first.
            "MCP_TOOL_TIMEOUT": spec.timeout.as_millis().to_string(),
            // Results are capped by the harness (RESULT_CAP); claude must never divert one.
            "MAX_MCP_OUTPUT_TOKENS": "100000",
            // The harness owns the context (server-side clearing, then the checkpoint ceiling).
            "DISABLE_AUTO_COMPACT": "1",
            "DISABLE_COMPACT": "1",
            "CLAUDE_CODE_DISABLE_FILE_MENTIONS": "1",
            "ENABLE_TOOL_SEARCH": "false",
            "CLAUDE_CODE_TOTAL_TOKENS_REMINDER": "off",
            "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1",
        },
        "autoMemoryEnabled": false,
        "includeGitInstructions": false,
        "disableClaudeAiConnectors": true,
        "sandbox": {"enabled": false},
        // Fast mode bills usage credits (extra spend): locked off.
        "fastMode": false,
    })
}

pub fn bridge_mcp_json(spec: &WorkerSpec, sock: &Path) -> Value {
    json!({"mcpServers": {"hk": {"command": spec.hook_exe.to_string_lossy(), "args": ["tool-bridge", "--socket", sock.to_string_lossy()]}}})
}

/// `claude`'s command after the jail's `--`.
/// The prompt is not here: it goes on stdin ([`crate::engine::prompt_stdin`]).
pub fn claude_args(spec: &WorkerSpec, sid: &str) -> Vec<String> {
    let rd = |f: &str| spec.run_dir.join(f).to_string_lossy().into_owned();
    let mut a: Vec<String> = vec![
        "claude".into(), "-p".into(), "--output-format".into(), "stream-json".into(), "--verbose".into(),
        "--include-partial-messages".into(), "--model".into(), spec.model.clone(), "--system-prompt-file".into(), rd("system.md"),
        "--tools".into(), "".into(), "--setting-sources".into(), "".into(), "--settings".into(), rd("settings.json"),
        "--strict-mcp-config".into(), "--mcp-config".into(), rd("mcp.json"), "--permission-mode".into(), "dontAsk".into(),
        "--disable-slash-commands".into(), "--max-turns".into(), spec.max_turns.to_string(),
    ];
    if !spec.effort.is_empty() {
        a.extend(["--effort".into(), spec.effort.clone()]);
    }
    match &spec.resume {
        Some(id) => a.extend(["--resume".into(), id.clone()]),
        None => a.extend(["--session-id".into(), sid.to_string()]),
    }
    a
}

/// Fail-closed check of `claude`'s `init` event: the login, no tools of its own, exactly the
/// run's tools through the one `hk` server, no outside plugins, fast mode off.
pub fn init_check(init: &Value, spec: &WorkerSpec, code_mode: bool) -> Result<(), String> {
    let mut v = Vec::new();
    if init["apiKeySource"] != "none" {
        v.push(format!("apiKeySource is {}, expected \"none\"", init["apiKeySource"]));
    }
    if init["permissionMode"] != "dontAsk" {
        v.push(format!("permissionMode is {}", init["permissionMode"]));
    }
    let want: std::collections::BTreeSet<String> = run_tools(spec, code_mode).into_iter().map(|(n, _, _)| format!("mcp__hk__{n}")).collect();
    let got: std::collections::BTreeSet<String> = init["tools"].as_array().into_iter().flatten().map(|t| t.as_str().unwrap_or("?").to_string()).collect();
    if got != want {
        v.push(format!("tools are {got:?}, expected {want:?}"));
    }
    let servers: Vec<&str> = init["mcp_servers"].as_array().into_iter().flatten().map(|s| s["name"].as_str().unwrap_or("?")).collect();
    if servers != ["hk"] {
        v.push(format!("mcp servers are {servers:?}, expected [\"hk\"]"));
    }
    for p in init["plugins"].as_array().into_iter().flatten() {
        if p["path"] != "builtin" {
            v.push(format!("non-builtin plugin: {}", p["name"]));
        }
    }
    if init["fast_mode_state"].as_str().map(|s| s != "off").unwrap_or(false) {
        v.push(format!("fast mode is {}", init["fast_mode_state"]));
    }
    if v.is_empty() {
        Ok(())
    } else {
        Err(v.join("; "))
    }
}

/// A login failure (expired or revoked): `claude`'s synthetic error message or a failed result
/// that names authentication. All dispatch pauses; nothing retries on a broken login.
pub fn auth_failure(text: &str) -> bool {
    let t = text.to_lowercase();
    ["authentication_failed", "authentication_error", "oauth token", "invalid api key", "please run /login", "401 "].iter().any(|k| t.contains(k))
}

async fn reply(s: &mut tokio::net::UnixStream, v: &Value) {
    use tokio::io::AsyncWriteExt;
    let _ = s.write_all((v.to_string() + "\n").as_bytes()).await;
}

/// One session: `claude` in its jail with the bridge, the tool socket served here, the stream
/// watched for the init check, usage, overage, clears and the ceiling.
async fn session(spec: &WorkerSpec, ctx: Option<Arc<ServerCtx>>, be: &mut dyn Backend, preempted: &(dyn Fn() -> Option<String> + Send + Sync)) -> Result<WorkerOutcome> {
    // claude runs no tools, but its jail still lives in a limited scope of its own (memory and
    // CPU bounded and accounted, like every other process the harness starts).
    let lim = spec.limits.as_ref().map(|(_, l)| l.clone()).context("limits resolved")?;
    let unit = crate::limits::unit_name(&format!("{}-claude", spec.role));
    let r = session_in(spec, ctx, be, preempted, &unit, &lim).await;
    crate::limits::stop(&unit).await;
    r
}

async fn session_in(spec: &WorkerSpec, ctx: Option<Arc<ServerCtx>>, be: &mut dyn Backend, preempted: &(dyn Fn() -> Option<String> + Send + Sync), unit: &str, lim: &crate::limits::Limits) -> Result<WorkerOutcome> {
    use std::process::Stdio;
    use tokio::io::AsyncBufReadExt;
    let code_mode = code_mode_for(&spec.role);
    let sid = spec.resume.clone().unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let web_max = if spec.tools.iter().any(|t| t == "WebSearch") { WEB_SEARCH_MAX } else { 0 };
    crate::engine::prepare_run_dir(spec)?;
    std::fs::write(spec.run_dir.join("system.md"), format!("{}\n\n{LONG_SESSION_NOTE}", spec.system_prompt))?;
    let cm = if clearing_for(&spec.role) { context_management(spec) } else { Value::Null };
    let extra = extra_body(&request_tools(spec, code_mode, web_max), &cm)?;
    std::fs::write(spec.run_dir.join("settings.json"), serde_json::to_vec_pretty(&native_settings(spec, code_mode, &extra))?)?;
    let sock = spec.run_dir.join("tools.sock");
    let _ = std::fs::remove_file(&sock);
    std::fs::write(spec.run_dir.join("mcp.json"), serde_json::to_vec_pretty(&bridge_mcp_json(spec, &sock))?)?;
    let listener = tokio::net::UnixListener::bind(&sock).with_context(|| format!("bind {}", sock.display()))?;

    let goal_line = ctx.as_ref().and_then(|c| crate::context::goal_line(&c.ws, &c.comp).ok());
    let mut prompt = String::new();
    if spec.resume.is_some() {
        if let Some(b) = ctx.as_ref().and_then(|c| crate::context::goal_block(&c.ws, &c.comp).ok()) {
            prompt.push_str(&b);
            prompt.push_str("\n\n");
        }
    }
    prompt.push_str(&spec.prompt);
    if let Some(g) = &goal_line {
        prompt.push_str("\n\n");
        prompt.push_str(g);
    }

    let tfile = Arc::new(Mutex::new(std::fs::File::create(spec.run_dir.join("transcript.jsonl"))?));
    let run = Run { spec, ctx: ctx.clone(), sid: sid.clone(), reads: HashMap::new(), transcript: tfile.clone(), call_n: 0, code_mode };
    let mut a = crate::engine::jail_args(spec, false);
    a.extend(claude_args(spec, &sid));
    let (prog, args) = crate::limits::wrap(unit, lim, "bwrap", &a);
    let mut child = tokio::process::Command::new(&prog)
        .args(&args)
        .env_clear()
        .envs(crate::engine::worker_env())
        .stdin(crate::engine::prompt_stdin(&spec.run_dir, &prompt)?)
        .stdout(Stdio::piped())
        .stderr(Stdio::from(std::fs::File::create(spec.run_dir.join("claude.log"))?))
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .context("spawn claude")?;
    // Fail closed: no verified limits, no claude.
    if let Err(e) = crate::limits::verify(unit, lim).await {
        if let Some(pid) = child.id() {
            unsafe {
                libc::kill(-(pid as i32), libc::SIGKILL);
            }
        }
        anyhow::bail!("limits for claude's jail could not be enforced, worker not started: {e:#}");
    }
    let lines = tokio::io::BufReader::new(child.stdout.take().context("no stdout")?).lines();
    let mut out = WorkerOutcome { session_id: sid.clone(), transcript: spec.run_dir.join("transcript.jsonl"), ..Default::default() };
    let cfg = LoopCfg { spec, ctx: ctx.clone(), sid: sid.clone(), code_mode, web_max, goal_line, tfile: tfile.clone(), deadline: Instant::now() + spec.timeout, held_max: HELD_MAX };
    let LoopEnd { stop, got_result, usage, tool_calls } = drive(&cfg, run, be, preempted, lines, listener, &mut out).await;
    // Ends the jail (and the bridge in it). A stop kills claude before it can send again.
    if let Some(pid) = child.id() {
        if stop.is_some() || !got_result {
            unsafe {
                libc::kill(-(pid as i32), libc::SIGKILL);
            }
        }
    }
    let _ = tokio::time::timeout(Duration::from_secs(20), child.wait()).await;
    if let Some(pid) = child.id() {
        unsafe {
            libc::kill(-(pid as i32), libc::SIGKILL);
        }
    }
    let _ = std::fs::remove_file(&sock);
    if !got_result {
        // Killed or crashed: usage from the messages the stream showed.
        let g = |u: &Value, k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
        for (_, u) in &usage {
            out.usage.input_tokens += g(u, "input_tokens");
            out.usage.output_tokens += g(u, "output_tokens");
            out.usage.cache_read_tokens += g(u, "cache_read_input_tokens");
            out.usage.cache_creation_tokens += g(u, "cache_creation_input_tokens");
        }
        out.usage.turns = usage.len() as u32;
    }
    match stop {
        Some((st, text)) => {
            out.subtype = st.to_string();
            out.is_error = true;
            out.result_text = text;
        }
        None if !got_result => {
            let log = std::fs::read_to_string(spec.run_dir.join("claude.log")).unwrap_or_default();
            out.subtype = "no_result".into();
            out.is_error = true;
            out.result_text = format!("claude ended without a result\n{}", crate::exec::cap_text(&log, 2000, None));
            if crate::usage::limit_text(&log) {
                out.usage_limited = true;
            }
        }
        None => {
            if out.is_error && crate::usage::limit_text(&out.result_text) {
                out.usage_limited = true;
            }
            if out.is_error && auth_failure(&out.result_text) {
                crate::usage::auth_stop(&out.result_text);
                out.usage_limited = true;
            }
        }
    }
    out.ended_at = Some(chrono::Utc::now());
    crate::engine::note(&spec.run_dir.join("limits.txt"), &format!("own engine: {} tool calls, outcome {}", tool_calls, out.subtype));
    Ok(out)
}

/// What the session loop needs besides the stream, the tool socket and the tools.
struct LoopCfg<'s> {
    spec: &'s WorkerSpec,
    ctx: Option<Arc<ServerCtx>>,
    sid: String,
    code_mode: bool,
    web_max: u32,
    goal_line: Option<String>,
    tfile: Arc<Mutex<std::fs::File>>,
    deadline: Instant,
    /// Longest a ready result waits for its message's `message_stop` (HELD_MAX; shorter in tests).
    held_max: Duration,
}

/// How the session loop ended.
struct LoopEnd {
    stop: Option<(&'static str, String)>,
    got_result: bool,
    usage: Vec<(String, Value)>,
    tool_calls: u64,
}

/// A finished tool call: the run and the backend handed back, the bridge's socket, the request,
/// the tool's full name and its (text, is_error).
type ToolDone<'a> = (Run<'a>, &'a mut dyn Backend, tokio::net::UnixStream, Value, String, String, bool);

/// The in-flight tool call, if any (never resolves when there is none).
async fn poll_tool<F: Future + Unpin>(f: &mut Option<F>) -> F::Output {
    match f.as_mut() {
        Some(f) => f.await,
        None => std::future::pending().await,
    }
}

/// Send a reply without holding up the loop (a bridge that stops reading can't stall it).
fn reply_later(mut s: tokio::net::UnixStream, v: Value) {
    tokio::spawn(async move {
        let _ = tokio::time::timeout(Duration::from_secs(30), reply(&mut s, &v)).await;
    });
}

/// The session loop: `claude`'s stream, the tool socket, the running tool call and a tick, all
/// in one `select!`. A tool call runs concurrently with the rest, so a rate event (overage), a
/// preemption or the deadline stops the session while a long Bash still runs: the call is then
/// dropped unanswered, and the caller kills the exec server's jail (its pid namespace and scope,
/// so the command's process group goes with it). Requests are read off the socket by a small task
/// per connection, so a slow bridge never blocks the loop.
async fn drive<'a, R: tokio::io::AsyncRead + Unpin + Send>(
    cfg: &LoopCfg<'a>,
    run: Run<'a>,
    be: &'a mut dyn Backend,
    preempted: &(dyn Fn() -> Option<String> + Send + Sync),
    mut lines: tokio::io::Lines<tokio::io::BufReader<R>>,
    listener: tokio::net::UnixListener,
    out: &mut WorkerOutcome,
) -> LoopEnd {
    let spec = cfg.spec;
    let tfile = &cfg.tfile;
    let trigger = (crate::checkpoint::ceiling(&spec.role) as f64 * CLEAR_TRIGGER) as u64;
    // The run and the backend live here between calls and move into the running call.
    let mut run_slot: Option<Run<'a>> = Some(run);
    let mut be_slot: Option<&'a mut dyn Backend> = Some(be);
    let mut inflight: Option<Fut<'a, ToolDone<'a>>> = None;
    // A context clear seen while a call ran: forget file reads once the run is back.
    let mut clear_reads = false;
    let list_reply = Arc::new(json!({"tools": bridge_defs(spec, cfg.code_mode)}));
    let (calls_tx, mut calls_rx) = tokio::sync::mpsc::unbounded_channel::<(tokio::net::UnixStream, Value)>();
    // Tool-use ids the stream has shown, web searches seen, per-message usage (last event wins).
    let mut seen: HashSet<String> = HashSet::new();
    let mut searches: HashSet<String> = HashSet::new();
    let mut usage: Vec<(String, Value)> = Vec::new();
    let mut last_ctx: u64 = 0;
    let mut pending: Vec<(tokio::net::UnixStream, Value, Instant)> = Vec::new();
    // Results ready to go back, held until their message has ended (see RATE_GRACE), with the
    // time each was ready (see HELD_MAX).
    let mut held: Vec<(tokio::net::UnixStream, Value, String, Instant)> = Vec::new();
    let mut tool_msg: HashMap<String, String> = HashMap::new();
    let mut ended: HashMap<String, Instant> = HashMap::new();
    let mut streaming = String::new();
    // Notes for the model, added to the next tool result.
    let mut notes: Vec<String> = Vec::new();
    let mut web_note = false;
    let mut tool_calls: u64 = 0;
    let mut got_result = false;
    let mut stop: Option<(&'static str, String)> = None;
    let mut tick = tokio::time::interval(Duration::from_millis(100));

    loop {
        tokio::select! {
            l = lines.next_line() => {
                let Ok(Some(line)) = l else { break };
                let Ok(mut ev) = serde_json::from_str::<Value>(&line) else { continue };
                // Partial-message events only mark where a message starts and ends (not logged).
                if ev["type"] == "stream_event" {
                    match ev["event"]["type"].as_str() {
                        Some("message_start") => streaming = ev["event"]["message"]["id"].as_str().unwrap_or("").to_string(),
                        // The message's final output tokens (the logged assistant lines carry
                        // only its start), for the app's usage panel.
                        Some("message_delta") => {
                            if let Some(o) = ev["event"]["usage"]["output_tokens"].as_u64() {
                                log_line(tfile, &json!({"type": "system", "subtype": "usage", "message_id": streaming, "output_tokens": o}));
                            }
                        }
                        Some("message_stop") => {
                            ended.insert(std::mem::take(&mut streaming), Instant::now());
                        }
                        _ => {}
                    }
                    continue;
                }
                plain_names(&mut ev);
                log_line(tfile, &ev);
                match (ev["type"].as_str(), ev["subtype"].as_str()) {
                    (Some("system"), Some("init")) => {
                        if let Some(id) = ev["session_id"].as_str() {
                            out.session_id = id.to_string();
                        }
                        if let Err(e) = init_check(&ev, spec, cfg.code_mode) {
                            out.init_violation = Some(e.clone());
                            stop = Some(("init_violation", format!("fail-closed init check: {e}")));
                        }
                    }
                    (Some("assistant"), _) if ev["error"].is_string() || ev["message"]["model"] == "<synthetic>" => {
                        // claude's own error message, not a model reply.
                        let text = format!("{} {}", ev["error"].as_str().unwrap_or(""), ev["message"]["content"][0]["text"].as_str().unwrap_or(""));
                        if auth_failure(&text) {
                            crate::usage::auth_stop(&text);
                            out.usage_limited = true;
                            stop = Some(("auth_error", format!("claude login problem, dispatch paused: {}", text.trim())));
                        }
                    }
                    (Some("assistant"), _) => {
                        let m = &ev["message"];
                        for b in m["content"].as_array().into_iter().flatten() {
                            let id = b["id"].as_str().unwrap_or("").to_string();
                            match b["type"].as_str() {
                                Some("tool_use") => {
                                    tool_msg.insert(id.clone(), m["id"].as_str().unwrap_or("").to_string());
                                    seen.insert(id);
                                }
                                // Web searches run inside the request: they count against the budget.
                                Some("server_tool_use") if searches.insert(id) => {
                                    if let Some(c) = &cfg.ctx {
                                        let _ = crate::server::hook_pretool(c, &json!({"session_id": cfg.sid, "tool_name": "WebSearch", "tool_input": {}, "sha": ""}));
                                    }
                                }
                                _ => {}
                            }
                        }
                        let used = searches.len() as u32;
                        if cfg.web_max > 0 && used >= cfg.web_max && !web_note {
                            web_note = true;
                            notes.push("[harness] The web search budget for this run is used up: don't search again.".into());
                        }
                        let mid = m["id"].as_str().unwrap_or("").to_string();
                        let ctx_tokens = context_tokens(&m["usage"]);
                        let new_msg = usage.last().map(|(id, _)| id != &mid).unwrap_or(true);
                        if new_msg {
                            usage.push((mid, m["usage"].clone()));
                            // Well under the last call: the server cleared old tool results. Files
                            // read before may be read again, and the model is told once.
                            if last_ctx > trigger * 4 / 5 && ctx_tokens > 0 && ctx_tokens < last_ctx * 3 / 4 {
                                if let Some(c) = &cfg.ctx {
                                    let _ = crate::server::dispatch(c, "hook_reset", &json!({"session_id": cfg.sid}));
                                }
                                match run_slot.as_mut() {
                                    Some(r) => r.reads.clear(),
                                    None => clear_reads = true,
                                }
                                notes.push("[harness] Older tool results were cleared to keep this long session going; your own messages are kept. Read or run again anything you still need.".into());
                                log_line(tfile, &json!({"type": "system", "subtype": "clear", "from": last_ctx, "to": ctx_tokens}));
                            }
                            if ctx_tokens > 0 {
                                last_ctx = ctx_tokens;
                                out.last_context_tokens = ctx_tokens;
                            }
                            if crate::checkpoint::over_ceiling(&spec.role, ctx_tokens) {
                                stop = Some(("context_ceiling", format!("stopped at the context ceiling ({ctx_tokens} tokens); the harness restarts from a checkpoint")));
                            }
                        } else if let Some(last) = usage.last_mut() {
                            last.1 = m["usage"].clone();
                        }
                    }
                    (Some("rate_limit_event"), _) => {
                        if let Some(rl) = crate::engine::parse_rate_limit(&ev) {
                            // Every reading feeds the account-wide governor.
                            let _ = crate::usage::save_reading(&rl, &spec.role);
                            if crate::usage::limit_reached(&rl) {
                                out.usage_limited = true;
                            }
                            out.rate_limit = Some(rl);
                        }
                        // Zero extra spend: a call billed as extra usage stops all dispatch.
                        if crate::usage::overage_billing(&ev) {
                            crate::usage::overage_stop(&spec.role, &ev);
                            out.overage = true;
                            out.usage_limited = true;
                            stop = Some(("overage", "killed: a call ran on extra usage (overage); every dispatch is stopped".into()));
                        }
                    }
                    (Some("result"), _) => {
                        crate::engine::apply_result(&ev, out);
                        got_result = true;
                    }
                    _ => {}
                }
            }
            Some((s, req)) = calls_rx.recv() => pending.push((s, req, Instant::now())),
            c = listener.accept() => {
                if let Ok((mut s, _)) = c {
                    let (tx, list) = (calls_tx.clone(), list_reply.clone());
                    tokio::spawn(async move {
                        use tokio::io::AsyncBufReadExt;
                        let mut buf = String::new();
                        let req = {
                            let mut rd = tokio::io::BufReader::new(&mut s);
                            match tokio::time::timeout(Duration::from_secs(10), rd.read_line(&mut buf)).await {
                                Ok(Ok(_)) => serde_json::from_str::<Value>(buf.trim()).unwrap_or(Value::Null),
                                _ => Value::Null,
                            }
                        };
                        match req["op"].as_str() {
                            Some("list") => reply(&mut s, &list).await,
                            Some("call") => {
                                let _ = tx.send((s, req));
                            }
                            _ => {}
                        }
                    });
                }
            }
            done = poll_tool(&mut inflight), if inflight.is_some() => {
                inflight = None;
                let (mut r, b, s, req, name, mut text, err) = done;
                if std::mem::take(&mut clear_reads) {
                    r.reads.clear();
                }
                tool_calls += 1;
                if name == "Bash" || name.ends_with("experiment_submit") {
                    if let Some(p) = r.posttool(&name, &text) {
                        notes.push(p);
                    }
                } else if tool_calls % GOAL_EVERY == 0 {
                    if let Some(g) = &cfg.goal_line {
                        notes.push(g.clone());
                    }
                }
                for n in notes.drain(..) {
                    text.push_str("\n\n");
                    text.push_str(&n);
                }
                let looped = r.loop_detected();
                run_slot = Some(r);
                be_slot = Some(b);
                if let Some(sig) = looped {
                    stop = Some(("loop_detected", format!("stopped: loop detected ({sig})")));
                } else {
                    let id = req["tool_use_id"].as_str().unwrap_or("");
                    held.push((s, json!({"ok": !err, "text": text}), tool_msg.get(id).cloned().unwrap_or_default(), Instant::now()));
                }
            }
            _ = tick.tick() => {}
        }
        if stop.is_none() {
            if let Some(why) = preempted() {
                out.preempted = Some(why.clone());
                stop = Some(("preempted", format!("paused: {why}")));
            } else if Instant::now() >= cfg.deadline {
                stop = Some(("timeout", format!("worker stopped after {:?}", spec.timeout)));
            }
        }
        // Tool calls run one at a time in arrival order, each only once the stream has shown the
        // message that made it (so any rate event before it has been read). On a stop they stay
        // unanswered: no result goes back to claude, so it makes no further request.
        while stop.is_none() && inflight.is_none() && !pending.is_empty() {
            let id = pending[0].1["tool_use_id"].as_str().unwrap_or("").to_string();
            if !seen.contains(&id) {
                if pending[0].2.elapsed() < GATE_WAIT {
                    break;
                }
                let (s, _, _) = pending.remove(0);
                reply_later(s, json!({"ok": false, "text": "the harness could not match this call to a model message; it was not run"}));
                continue;
            }
            if crate::usage::overage_stopped().is_some() {
                out.usage_limited = true;
                stop = Some(("usage_stop", "dispatch is stopped: extra usage (overage) was in use".into()));
                break;
            }
            if let Some((secs, why)) = crate::usage::governor_wait(out.rate_limit.as_ref(), chrono::Utc::now()) {
                out.usage_limited = true;
                stop = Some(("usage_paused", format!("paused by the usage governor for ~{} min: {why}", secs / 60)));
                break;
            }
            let (s, req, _) = pending.remove(0);
            let name = full_name(req["name"].as_str().unwrap_or(""));
            let k = tool_calls + 1;
            let (Some(mut r), Some(b)) = (run_slot.take(), be_slot.take()) else { unreachable!("the run is home when no call runs") };
            inflight = Some(Box::pin(async move {
                let (mut text, err) = r.tool(&mut *b, &name, &req["args"]).await;
                let total = text.chars().count();
                if name != "Read" && total > RESULT_CAP {
                    let path = format!("/tmp/hk-out/result-{k}.txt");
                    let (_, failed, _) = exec(&mut *b, json!({"id": 0, "op": "write", "path": path, "content": text}), Duration::from_secs(60)).await;
                    text = if failed {
                        crate::exec::cap_text(&text, RESULT_CAP, None)
                    } else {
                        let lines = text.lines().count();
                        let head: String = text.chars().take(PREVIEW).collect();
                        format!("[output too large ({total} characters, {lines} lines): saved to {path}. Read it in pages (offset/limit) or narrow the search. Preview:]\n{head}\n[...]")
                    };
                }
                (r, b, s, req, name, text, err)
            }));
        }
        // Results go back in order once their message has ended and a rate event had time to
        // arrive; on a stop they never do. A message whose end never shows (a lost
        // `message_stop`) would hang claude until the run's timeout: after held_max its results
        // go back anyway, with a note in the transcript.
        while stop.is_none() && !held.is_empty() {
            let go = match ended.get(&held[0].2) {
                Some(t) => t.elapsed() >= RATE_GRACE,
                None => held[0].3.elapsed() >= cfg.held_max,
            };
            if !go {
                break;
            }
            let (s, r, mid, ready) = held.remove(0);
            if !ended.contains_key(&mid) {
                log_line(tfile, &json!({"type": "system", "subtype": "held_release", "message_id": mid, "waited_ms": ready.elapsed().as_millis() as u64, "note": "no message_stop for this message: result sent without it"}));
            }
            reply_later(s, r);
        }
        if stop.is_some() || got_result {
            break;
        }
    }
    // A call still running on a stop is dropped unanswered (the caller kills its jail).
    drop(inflight);
    LoopEnd { stop, got_result, usage, tool_calls }
}

// ---------------------------------------------------------------- engine choice and the real run

/// `<hk_home>/engine.json`: `{"roles": {"auditor": "claude", ...}}`. Since wave 2 (T5) every
/// role defaults to the own engine (equal quality at 35-58% fewer tokens, docs/own-loop.md);
/// an explicit `"claude"` keeps Claude Code's loop for that role. The init check still falls
/// back to `claude` when the CLI's tool set does not match.
pub fn engine_in(home: &Path, role: &str) -> &'static str {
    let v: Value = crate::store::load_json(&home.join("engine.json")).unwrap_or(Value::Null);
    match v["roles"][role].as_str() {
        Some("claude") => "claude",
        _ => "own",
    }
}

pub fn engine_for(role: &str) -> &'static str {
    engine_in(&crate::paths::hk_home(), role)
}

pub fn set_engine(role: &str, engine: &str) -> Result<()> {
    anyhow::ensure!(matches!(engine, "own" | "claude" | "code-on" | "code-off" | "clear-on" | "clear-off"), "engine is own, claude, code-on, code-off, clear-on or clear-off");
    anyhow::ensure!(hk_proto::models::role(role).is_some(), "unknown role {role}");
    let p = crate::paths::hk_home().join("engine.json");
    let _l = crate::store::lock_exclusive(&p)?;
    let mut v: Value = crate::store::load_json(&p).unwrap_or(json!({"roles": {}}));
    for k in ["roles", "code_mode", "clear"] {
        if !v[k].is_object() {
            v[k] = json!({});
        }
    }
    match engine {
        "code-on" => v["code_mode"][role] = json!(true),
        "code-off" => v["code_mode"][role] = json!(false),
        "clear-on" => v["clear"][role] = json!(true),
        "clear-off" => v["clear"][role] = json!(false),
        e => v["roles"][role] = json!(e),
    }
    crate::store::save_json(&p, &v)
}

/// The exec server in the worker's jail and scope: one JSON line per tool operation.
struct Real {
    stdin: tokio::process::ChildStdin,
    stdout: tokio::io::Lines<tokio::io::BufReader<tokio::process::ChildStdout>>,
}

impl Backend for Real {
    fn exec<'a>(&'a mut self, req: Value, t: Duration) -> Fut<'a, Result<Value>> {
        Box::pin(async move {
            use tokio::io::AsyncWriteExt;
            let line = serde_json::to_string(&req)? + "\n";
            self.stdin.write_all(line.as_bytes()).await.context("the tool runner stopped")?;
            self.stdin.flush().await?;
            let l = tokio::time::timeout(t, self.stdout.next_line())
                .await
                .map_err(|_| anyhow::anyhow!("the tool runner did not answer in {} s", t.as_secs()))??
                .context("the tool runner stopped (limits or preemption)")?;
            Ok(serde_json::from_str(&l)?)
        })
    }
}

/// One worker run on the own loop. Same contract as `engine::run_worker_inner`.

/// Benchmarks only: the tools run on a Colab runtime (`HK_EXEC_COLAB` = its session name), where
/// `hk exec-server` handles each request one-shot under the same absolute paths; `claude` stays here.
#[cfg(test)]
pub struct Colab {
    pub session: String,
    /// The tools' working directory (the same absolute path as here).
    pub cwd: String,
}

#[cfg(test)]
impl Colab {
    /// Run a Python snippet in the session's kernel; returns its stdout. Heavy work goes here.
    /// The CLI sometimes hangs on a call while the runtime is idle: up to 3 attempts.
    pub async fn py(&self, code: &str, timeout: Duration) -> Result<String> {
        let f = tempfile::Builder::new().suffix(".py").tempfile()?;
        std::fs::write(f.path(), code)?;
        let home = std::env::var("HOME").unwrap_or_default();
        let mut last = anyhow::anyhow!("colab exec did not run");
        for attempt in 0..3 {
            let mut cmd = tokio::process::Command::new(format!("{home}/.local/bin/colab"));
            cmd.args(["exec", "-s", &self.session, "-f", &f.path().to_string_lossy(), "--timeout", "0"])
                .env("PYTHONPATH", format!("{home}/.local/share/kaggle-harness/colab/dns"))
                .stdin(std::process::Stdio::null())
                .kill_on_drop(true);
            match tokio::time::timeout(timeout + Duration::from_secs(60), cmd.output()).await {
                Ok(Ok(out)) if out.status.success() || !out.stdout.is_empty() => {
                    return Ok(format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)));
                }
                Ok(Ok(out)) => last = anyhow::anyhow!("colab exec failed: {}", String::from_utf8_lossy(&out.stderr)),
                Ok(Err(e)) => last = e.into(),
                Err(_) => last = anyhow::anyhow!("colab exec timed out (attempt {})", attempt + 1),
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
        Err(last)
    }
}

#[cfg(test)]
impl Backend for Colab {
    fn exec<'a>(&'a mut self, req: Value, t: Duration) -> Fut<'a, Result<Value>> {
        Box::pin(async move {
            let cwd = self.cwd.clone();
            let code = format!(
                "import subprocess, os\nr = subprocess.run(['/content/hkbin/hk', 'exec-server'], input={req}, cwd={cwd}, env=dict(os.environ, HK_EXEC_NO_JAIL='1'), capture_output=True, text=True, timeout={secs})\nprint('HKX ' + r.stdout.strip().splitlines()[-1] if r.stdout.strip() else 'HKX {{\"ok\": false, \"text\": \"remote exec failed: ' + r.stderr[-300:].replace(chr(34), chr(39)).replace(chr(10), ' ') + '\"}}')\n",
                req = serde_json::to_string(&(req.to_string() + "\n"))?,
                cwd = serde_json::to_string(&cwd)?,
                secs = t.as_secs().max(30),
            );
            let out = self.py(&code, t).await?;
            let line = out.lines().rev().find_map(|l| l.strip_prefix("HKX ")).with_context(|| format!("no reply from the remote tool runner: {}", crate::exec::cap_text(&out, 600, None)))?;
            Ok(serde_json::from_str(line)?)
        })
    }
}

#[cfg(test)]
async fn run_remote(spec: &WorkerSpec, sess: String) -> Result<WorkerOutcome> {
    let mut spec_l = spec.clone();
    if spec_l.limits.is_none() {
        spec_l.limits = Some(crate::limits::active_now(&crate::limits::load()?));
    }
    let mut be = Colab { session: sess, cwd: spec.cwd.to_string_lossy().into_owned() };
    let ping = be.exec(json!({"id": 0, "op": "ping"}), Duration::from_secs(60)).await;
    anyhow::ensure!(matches!(&ping, Ok(v) if v["ok"] == true), "the remote tool runner did not answer: {ping:?}");
    let ctx = crate::server::ctx_for(&spec_l.socket);
    session(&spec_l, ctx, &mut be, &|| None).await
}

/// One worker run on the own engine. Same contract as `engine::run_worker_inner`.
pub async fn run(spec: &WorkerSpec) -> Result<WorkerOutcome> {
    #[cfg(test)]
    if let Ok(s) = std::env::var("HK_EXEC_COLAB") {
        return run_remote(spec, s).await;
    }
    use std::process::Stdio;
    use tokio::io::AsyncBufReadExt;
    let mut spec_l = spec.clone();
    let cfg = crate::limits::load()?;
    if spec_l.limits.is_none() {
        spec_l.limits = Some(crate::limits::active_now(&cfg));
    }
    if crate::adaptive::gpu_held() {
        if let Some((_, l)) = spec_l.limits.as_mut() {
            l.gpu = false;
        }
    }
    let spec = &spec_l;
    let (profile, lim) = spec.limits.clone().expect("limits resolved");
    let unit = crate::limits::unit_name(&spec.role);
    std::fs::create_dir_all(&spec.run_dir)?;
    let mut jargs = crate::engine::jail_args(spec, true);
    jargs.push(spec.hook_exe.to_string_lossy().into_owned());
    jargs.push("exec-server".into());
    let (prog, args) = crate::limits::wrap(&unit, &lim, "bwrap", &jargs);
    let _ = std::fs::write(
        spec.run_dir.join("limits.txt"),
        format!("engine own; unit {unit} (slice {})\nprofile {profile}: {}\n", crate::paths::hk_slice(), crate::limits::describe(&lim)),
    );
    let mut child = tokio::process::Command::new(&prog)
        .args(&args)
        .env_clear()
        .envs(crate::engine::worker_env())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::from(std::fs::File::create(spec.run_dir.join("stderr.log"))?))
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("spawn {prog}"))?;
    let kill = |c: &tokio::process::Child| {
        if let Some(pid) = c.id() {
            unsafe {
                libc::kill(-(pid as i32), libc::SIGKILL);
            }
        }
    };
    if let Err(e) = crate::limits::verify(&unit, &lim).await {
        kill(&child);
        crate::limits::stop(&unit).await;
        anyhow::bail!("local compute limits could not be enforced, worker not started: {e:#}");
    }
    let cg = crate::limits::scope_cgroup(&unit).await;
    let reg = crate::adaptive::register(&unit, crate::adaptive::Kind::Claude, &spec.role, lim.gpu, cg.clone());
    reg.tag_comp(&spec.run_dir);
    let limit_kill: Arc<std::sync::Mutex<Option<String>>> = Default::default();
    let watchdog = tokio::spawn(crate::engine::watchdog(unit.clone(), lim.clone(), spec.writable.clone(), spec.run_dir.join("limits.txt"), child.id(), limit_kill.clone()));
    let mut be = Real {
        stdin: child.stdin.take().context("no stdin")?,
        stdout: tokio::io::BufReader::new(child.stdout.take().context("no stdout")?).lines(),
    };
    // The exec server must answer before the first model call (a jail that failed is no run).
    let ping = be.exec(json!({"id": 0, "op": "ping"}), Duration::from_secs(30)).await;
    let r = match ping {
        Ok(v) if v["ok"] == true => {
            let ctx = crate::server::ctx_for(&spec.socket);
            let pre = || reg.preempted();
            session(spec, ctx, &mut be, &pre).await
        }
        other => Err(anyhow::anyhow!("the worker's tool jail did not start: {other:?}")),
    };
    // A session that stopped mid-call left the call running: killing bwrap (`--unshare-pid
    // --die-with-parent`) ends the jail's pid namespace, the command's process group with it,
    // and stopping the scope below kills anything left in its cgroup.
    kill(&child);
    let _ = tokio::time::timeout(Duration::from_secs(10), child.wait()).await;
    watchdog.abort();
    let oom = cg.as_ref().map(|c| crate::limits::mem_events_oom_kill(c)).unwrap_or(0);
    reg.finish(cg.as_ref().and_then(|c| crate::limits::memory_peak(c)));
    crate::limits::stop(&unit).await;
    let mut out = r?;
    // Safety net: a claude update that breaks the init checks sends the role back to the claude
    // engine (the next run uses it), with a note; the user can switch it again.
    if out.subtype == "init_violation" {
        let _ = set_engine(&spec.role, "claude");
        crate::engine::note(&spec.run_dir.join("limits.txt"), &format!("own loop failed ({}): {} moved back to the claude engine", out.subtype, spec.role));
    }
    if let Some(why) = limit_kill.lock().unwrap_or_else(|e| e.into_inner()).clone() {
        out.is_error = true;
        out.subtype = "limit_exceeded".into();
        out.result_text = format!("worker stopped by the local compute limits: {why}");
    } else if let Some(why) = reg.preempted() {
        out.is_error = true;
        out.subtype = "preempted".into();
        out.result_text = format!("paused: {why}; requeued from a checkpoint");
        out.preempted = Some(why);
    } else if oom > 0 && out.is_error {
        out.result_text = format!("{}\n({oom} OOM kill(s) in the worker's scope)", out.result_text);
    }
    Ok(out)
}


#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct Fake {
        cwd: PathBuf,
    }

    impl Backend for Fake {
        fn exec<'a>(&'a mut self, req: Value, _t: Duration) -> Fut<'a, Result<Value>> {
            let cwd = self.cwd.clone();
            Box::pin(async move { Ok(crate::exec::handle(&cwd, &req, false)) })
        }
    }

    /// The `hk` the live tests run as the tool bridge: `HK_TEST_HK_EXE` when set (a test binary
    /// built elsewhere and run here), else this workspace's debug build.
    fn test_hk_exe() -> PathBuf {
        std::env::var_os("HK_TEST_HK_EXE").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/debug/hk"))
    }

    fn spec(d: &Path) -> WorkerSpec {
        WorkerSpec {
            role: "experimenter".into(),
            model: "sonnet".into(),
            effort: "medium".into(),
            system_prompt: "sys".into(),
            prompt: "do it".into(),
            tools: vec!["Bash".into(), "Read".into(), "Write".into(), "Edit".into()],
            mcp_tools: vec![],
            max_turns: 10,
            cwd: d.join("work"),
            writable: vec![],
            readonly: vec![],
            hidden: vec![],
            socket: d.join("s.sock"),
            resume: None,
            run_dir: d.join("run"),
            timeout: Duration::from_secs(60),
            hook_exe: "hk".into(),
            limits: None,
        }
    }

    fn new_run<'a>(s: &'a WorkerSpec, code_mode: bool) -> Run<'a> {
        std::fs::create_dir_all(&s.cwd).unwrap();
        std::fs::create_dir_all(&s.run_dir).unwrap();
        let t = Arc::new(Mutex::new(std::fs::File::create(s.run_dir.join("t.jsonl")).unwrap()));
        Run { spec: s, ctx: None, sid: "s".into(), reads: HashMap::new(), transcript: t, call_n: 0, code_mode }
    }

    /// A tool runner whose every call takes 10 s (a long Bash); it records when the call began.
    struct Slow {
        started: Arc<Mutex<Option<std::time::Instant>>>,
    }

    impl Backend for Slow {
        fn exec<'a>(&'a mut self, _req: Value, _t: Duration) -> Fut<'a, Result<Value>> {
            Box::pin(async move {
                *self.started.lock().unwrap() = Some(std::time::Instant::now());
                tokio::time::sleep(Duration::from_secs(10)).await;
                Ok(json!({"ok": true, "text": "done"}))
            })
        }
    }

    fn loop_cfg<'s>(s: &'s WorkerSpec, run: &Run<'s>, held_max: Duration) -> LoopCfg<'s> {
        LoopCfg { spec: s, ctx: None, sid: "s".into(), code_mode: false, web_max: 0, goal_line: None, tfile: run.transcript.clone(), deadline: Instant::now() + Duration::from_secs(600), held_max }
    }

    /// The stream `claude` would print: a fake one the test writes lines into.
    fn fake_stream() -> (tokio::io::DuplexStream, tokio::io::Lines<tokio::io::BufReader<tokio::io::DuplexStream>>) {
        use tokio::io::AsyncBufReadExt;
        let (w, r) = tokio::io::duplex(1 << 16);
        (w, tokio::io::BufReader::new(r).lines())
    }

    async fn say(w: &mut tokio::io::DuplexStream, v: Value) {
        use tokio::io::AsyncWriteExt;
        w.write_all((v.to_string() + "\n").as_bytes()).await.unwrap();
    }

    fn tool_use(msg: &str, id: &str) -> Value {
        json!({"type": "assistant", "message": {"id": msg, "content": [{"type": "tool_use", "id": id, "name": "mcp__hk__Bash", "input": {}}], "usage": {}}})
    }

    /// The bridge's side of one call: connect, send it, and the stream to read the reply from.
    async fn call(sock: &Path, id: &str, command: &str) -> tokio::io::BufReader<tokio::net::UnixStream> {
        use tokio::io::AsyncWriteExt;
        let mut c = tokio::net::UnixStream::connect(sock).await.unwrap();
        c.write_all((json!({"op": "call", "tool_use_id": id, "name": "Bash", "args": {"command": command}}).to_string() + "\n").as_bytes()).await.unwrap();
        tokio::io::BufReader::new(c)
    }

    #[tokio::test]
    async fn a_preemption_mid_tool_ends_the_session_without_waiting_for_the_tool() {
        let d = tempfile::tempdir().unwrap();
        let s = spec(d.path());
        let run = new_run(&s, false);
        let cfg = loop_cfg(&s, &run, HELD_MAX);
        let sock = d.path().join("tools.sock");
        let listener = tokio::net::UnixListener::bind(&sock).unwrap();
        let started: Arc<Mutex<Option<std::time::Instant>>> = Default::default();
        let mut be = Slow { started: started.clone() };
        // Preempted 100 ms into the tool call.
        let st = started.clone();
        let pre = move || st.lock().unwrap().filter(|t| t.elapsed() >= Duration::from_millis(100)).map(|_| "test preemption".to_string());
        let (mut w, lines) = fake_stream();
        say(&mut w, tool_use("m1", "t1")).await;
        let _client = call(&sock, "t1", "sleep 10").await;
        let mut out = WorkerOutcome::default();
        let t0 = std::time::Instant::now();
        let end = tokio::time::timeout(Duration::from_secs(8), drive(&cfg, run, &mut be, &pre, lines, listener, &mut out)).await.expect("the session must not wait for the tool");
        if started.lock().unwrap().is_none() {
            // The machine-wide usage stop (another test's) refused the call before it ran.
            assert!(matches!(end.stop.as_ref().map(|s| s.0), Some("usage_stop" | "usage_paused")), "{:?}", end.stop);
            return;
        }
        assert!(t0.elapsed() < Duration::from_secs(3), "took {:?}", t0.elapsed());
        assert_eq!(end.stop.as_ref().map(|s| s.0), Some("preempted"), "{:?}", end.stop);
        assert_eq!(out.preempted.as_deref(), Some("test preemption"));
        assert_eq!(end.tool_calls, 0, "the cut call never finished");
    }

    #[tokio::test]
    async fn held_results_wait_for_message_stop_but_not_forever() {
        use tokio::io::AsyncBufReadExt;
        let d = tempfile::tempdir().unwrap();
        let s = spec(d.path());
        let run = new_run(&s, false);
        let held_max = Duration::from_secs(2);
        let cfg = loop_cfg(&s, &run, held_max);
        let sock = d.path().join("tools.sock");
        let listener = tokio::net::UnixListener::bind(&sock).unwrap();
        let mut be = Fake { cwd: s.cwd.clone() };
        let (mut w, lines) = fake_stream();
        let pre = || None::<String>;
        let mut out = WorkerOutcome::default();
        let session = drive(&cfg, run, &mut be, &pre, lines, listener, &mut out);
        let script = async {
            // m1's message_stop never comes: its result goes back after held_max.
            say(&mut w, tool_use("m1", "t1")).await;
            let mut c = call(&sock, "t1", "echo one").await;
            let t0 = std::time::Instant::now();
            let mut l = String::new();
            tokio::time::timeout(Duration::from_secs(6), c.read_line(&mut l)).await.expect("released after the bound").unwrap();
            assert!(l.contains("one") && t0.elapsed() >= held_max, "{l} after {:?}", t0.elapsed());
            // m2 ends normally: its result waits for message_stop, then goes back after the grace.
            say(&mut w, json!({"type": "stream_event", "event": {"type": "message_start", "message": {"id": "m2"}}})).await;
            say(&mut w, tool_use("m2", "t2")).await;
            let mut c = call(&sock, "t2", "echo two").await;
            let mut l = String::new();
            assert!(tokio::time::timeout(Duration::from_millis(700), c.read_line(&mut l)).await.is_err(), "held until message_stop: {l}");
            say(&mut w, json!({"type": "stream_event", "event": {"type": "message_stop"}})).await;
            let t1 = std::time::Instant::now();
            tokio::time::timeout(Duration::from_secs(1), c.read_line(&mut l)).await.expect("released after the grace").unwrap();
            assert!(l.contains("two") && t1.elapsed() >= RATE_GRACE, "{l}");
            say(&mut w, json!({"type": "result", "subtype": "success", "is_error": false, "result": "ok"})).await;
        };
        let (end, ()) = tokio::time::timeout(Duration::from_secs(15), async { tokio::join!(session, script) }).await.expect("session ends");
        assert!(end.got_result && end.stop.is_none(), "{:?}", end.stop);
        assert_eq!(end.tool_calls, 2);
        let t = std::fs::read_to_string(s.run_dir.join("t.jsonl")).unwrap();
        assert_eq!(t.matches("\"held_release\"").count(), 1, "{t}");
    }

    #[tokio::test]
    async fn tools_run_with_read_before_write_and_refuse_unknown_or_cut_calls() {
        let d = tempfile::tempdir().unwrap();
        let s = spec(d.path());
        let mut run = new_run(&s, false);
        let mut f = Fake { cwd: s.cwd.clone() };
        std::fs::write(s.cwd.join("a.py"), "x = 1\n").unwrap();
        // Write over an unread file and Edit without a Read are refused; nothing is written.
        let (t, e) = run.tool(&mut f, "Write", &json!({"file_path": "a.py", "content": "z"})).await;
        assert!(e && t.contains("Read it before"), "{t}");
        let (t, e) = run.tool(&mut f, "Edit", &json!({"file_path": "a.py", "old_string": "x = 1", "new_string": "x = 2"})).await;
        assert!(e && t.contains("before editing"), "{t}");
        assert_eq!(std::fs::read_to_string(s.cwd.join("a.py")).unwrap(), "x = 1\n");
        // Read, then Edit works; Bash runs in the work dir.
        let (_, e) = run.tool(&mut f, "Read", &json!({"file_path": "a.py"})).await;
        assert!(!e);
        let (t, e) = run.tool(&mut f, "Edit", &json!({"file_path": "a.py", "old_string": "x = 1", "new_string": "x = 2"})).await;
        assert!(!e, "{t}");
        assert_eq!(std::fs::read_to_string(s.cwd.join("a.py")).unwrap(), "x = 2\n");
        let (t, e) = run.tool(&mut f, "Bash", &json!({"command": "cat a.py"})).await;
        assert!(!e && t.contains("x = 2"), "{t}");
        // A tool the role wasn't given, and a call whose input was cut off.
        let (t, e) = run.tool(&mut f, "Glob", &json!({"pattern": "*"})).await;
        assert!(e && t.contains("unknown tool"), "{t}");
        let (t, e) = run.tool(&mut f, "Bash", &json!({"_unparsed": "{\"comm"})).await;
        assert!(e && t.contains("cut off"), "{t}");
    }

    #[tokio::test]
    async fn scripts_call_read_only_tools_through_the_guards_and_return_only_prints() {
        if !crate::testenv::bwrap_works() {
            return crate::testenv::skip("scripts_call_read_only_tools", "bwrap can't build a jail here");
        }
        let d = tempfile::tempdir().unwrap();
        let mut s = spec(d.path());
        s.tools = vec!["Read".into(), "Grep".into(), "Bash".into(), "Write".into()];
        let mut run = new_run(&s, true);
        for i in 0..5 {
            std::fs::write(s.cwd.join(format!("r{i}.txt")), format!("score {}\nnoise\n", i * 10)).unwrap();
        }
        let mut f = Fake { cwd: s.cwd.clone() };
        let code = format!("best = max(int(tools.Read(file_path='{}/r%d.txt' % i).split()[2]) for i in range(5))\nprint('best', best)", s.cwd.display());
        let (out, err) = run.script(&mut f, &code).await;
        assert!(!err && out.trim() == "best 40", "{out}");
        assert_eq!(run.reads.len(), 5, "nested Reads are recorded like direct ones");
        // Bash and Write are the role's tools but not callable from scripts.
        let (out, _) = run.script(&mut f, "try:\n    tools.Bash(command='id')\nexcept ToolError as e:\n    print('refused:', e)\n").await;
        assert!(out.contains("refused") && out.contains("can't be called from a script"), "{out}");
        let (out, err) = run.script(&mut f, "1/0").await;
        assert!(err && out.contains("ZeroDivisionError"), "{out}");
        let (out, _) = run.script(&mut f, &format!("n=0\nfor i in range({}):\n    try:\n        tools.Grep(pattern='score')\n        n+=1\n    except ToolError:\n        pass\nprint(n)", SCRIPT_CALLS + 10)).await;
        assert_eq!(out.trim(), SCRIPT_CALLS.to_string(), "call cap");
        // No network and no home in the jail.
        let (out, _) = run.script(&mut f, "import socket, os\ntry:\n    socket.create_connection(('1.1.1.1', 53), timeout=2)\n    print('NET')\nexcept OSError:\n    print('nonet')\nprint(os.path.exists(os.path.expanduser('~/.claude')))").await;
        assert!(out.contains("nonet") && out.contains("False"), "{out}");
    }

    /// T5: the own engine for every role; code mode for the strategist and the researcher
    /// only; an explicit setting in engine.json always wins.
    #[test]
    fn default_engine_and_code_mode_per_role() {
        let d = tempfile::tempdir().unwrap();
        for r in hk_proto::models::ROLES {
            assert_eq!(engine_in(d.path(), r.name), "own", "{}", r.name);
            assert_eq!(code_mode_in(d.path(), r.name), matches!(r.name, "strategist" | "researcher"), "{}", r.name);
        }
        assert!(!code_mode_in(d.path(), "auditor") && !code_mode_in(d.path(), "experimenter") && !code_mode_in(d.path(), "strategist_fresh"));
        std::fs::write(d.path().join("engine.json"), r#"{"roles": {"auditor": "claude", "strategist": "nope"}, "code_mode": {"strategist": false, "auditor": true}}"#).unwrap();
        assert_eq!((engine_in(d.path(), "auditor"), engine_in(d.path(), "strategist"), engine_in(d.path(), "experimenter")), ("claude", "own", "own"));
        assert!(!code_mode_in(d.path(), "strategist") && code_mode_in(d.path(), "auditor") && code_mode_in(d.path(), "researcher"));
        assert!(clearing_in(d.path(), "auditor"), "clearing defaults on");
        std::fs::write(d.path().join("engine.json"), r#"{"clear": {"auditor": false}}"#).unwrap();
        assert!(!clearing_in(d.path(), "auditor"));
    }

    #[test]
    fn the_request_carries_the_harness_tools_web_search_and_clearing_only() {
        let d = tempfile::tempdir().unwrap();
        let mut s = spec(d.path());
        s.role = "strategist".into();
        s.tools = vec!["Read".into(), "WebSearch".into()];
        s.mcp_tools = vec!["goal_show".into(), "not_a_tool".into()];
        let names = |v: &[Value]| v.iter().filter_map(|d| d["name"].as_str().map(str::to_string)).collect::<Vec<_>>();
        let req = request_tools(&s, false, 2);
        assert_eq!(names(&req), vec!["mcp__hk__Read", "mcp__hk__goal_show", "web_search"]);
        assert_eq!(req[2]["max_uses"], 2);
        assert!(request_tools(&s, false, 0).iter().all(|d| d["name"] != "web_search"));
        // The bridge lists the same tools under their short names (claude adds mcp__hk__).
        assert_eq!(names(&bridge_defs(&s, false)), vec!["Read", "goal_show"]);
        assert_eq!((full_name("Read"), full_name("goal_show"), full_name("hk_script")), ("Read".into(), "mcp__hk__goal_show".into(), "hk_script".into()));
        // Clearing is sized from the role's ceiling and keeps the goal tool's results.
        let cm = context_management(&s);
        let e = &cm["edits"][0];
        let c = crate::checkpoint::ceiling("strategist");
        assert_eq!((e["trigger"]["value"].as_u64(), e["clear_at_least"]["value"].as_u64()), (Some(c * 3 / 4), Some(c / 2)));
        assert_eq!(e["exclude_tools"], json!(["mcp__hk__goal_show"]));
        assert_eq!(e["clear_tool_inputs"], false, "the model's own calls are never cleared");
        let body: Value = serde_json::from_str(&extra_body(&req, &cm).unwrap()).unwrap();
        assert_eq!(body.as_object().unwrap().len(), 2);
        // Anything that isn't the harness's tool, a web search or a tool-result clear is refused.
        assert!(extra_body(&[json!({"name": "Bash", "input_schema": {}})], &cm).is_err());
        assert!(extra_body(&[json!({"type": "code_execution_20250825", "name": "x"})], &cm).is_err());
        assert!(extra_body(&req, &json!({"edits": [{"type": "clear_thinking_20251015"}]})).is_err());
        let off: Value = serde_json::from_str(&extra_body(&req, &Value::Null).unwrap()).unwrap();
        assert!(off.get("context_management").is_none(), "clearing off: no context_management at all");
        let st = native_settings(&s, false, "{}");
        assert_eq!(st["permissions"]["allow"], json!(["mcp__hk__Read", "mcp__hk__goal_show"]));
        assert_eq!((st["env"]["DISABLE_AUTO_COMPACT"].as_str(), st["fastMode"].as_bool()), (Some("1"), Some(false)));
    }

    #[test]
    fn init_check_wants_exactly_the_bridge_tools_and_the_subscription_login() {
        let d = tempfile::tempdir().unwrap();
        let s = spec(d.path());
        let good = json!({"apiKeySource": "none", "permissionMode": "dontAsk", "tools": ["mcp__hk__Bash", "mcp__hk__Read", "mcp__hk__Write", "mcp__hk__Edit"],
            "mcp_servers": [{"name": "hk", "status": "connected"}], "plugins": [{"name": "p", "path": "builtin"}], "fast_mode_state": "off"});
        assert_eq!(init_check(&good, &s, false), Ok(()));
        for (k, v) in [("apiKeySource", json!("ANTHROPIC_API_KEY")), ("tools", json!(["Bash", "mcp__hk__Read", "mcp__hk__Write", "mcp__hk__Edit", "mcp__hk__Bash"])),
            ("mcp_servers", json!([{"name": "hk"}, {"name": "other"}])), ("plugins", json!([{"name": "x", "path": "/home/u/p"}])), ("fast_mode_state", json!("on"))] {
            let mut bad = good.clone();
            bad[k] = v;
            assert!(init_check(&bad, &s, false).is_err(), "{k}");
        }
    }

    #[test]
    fn login_failures_are_recognised() {
        assert!(auth_failure("authentication_failed Invalid bearer token"));
        assert!(auth_failure("OAuth token has expired. Please run /login"));
        assert!(!auth_failure("rate limit reached for the five-hour window"));
        assert!(!auth_failure("success"));
    }

    #[test]
    fn transcripts_keep_plain_builtin_names() {
        let mut ev = json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "name": "mcp__hk__Bash"}, {"type": "tool_use", "name": "mcp__hk__goal_show"}, {"type": "tool_use", "name": "mcp__hk__hk_script"}, {"type": "text", "text": "x"}]}});
        plain_names(&mut ev);
        let names: Vec<&str> = ev["message"]["content"].as_array().unwrap().iter().filter_map(|b| b["name"].as_str()).collect();
        assert_eq!(names, vec!["Bash", "mcp__hk__goal_show", "hk_script"]);
    }

    #[tokio::test]
    async fn the_bridge_lists_and_forwards_calls_over_the_tool_socket() {
        let d = tempfile::tempdir().unwrap();
        let sock = d.path().join("tools.sock");
        let l = tokio::net::UnixListener::bind(&sock).unwrap();
        let srv = tokio::spawn(async move {
            use tokio::io::AsyncBufReadExt;
            let mut got = Vec::new();
            for _ in 0..2 {
                let (mut s, _) = l.accept().await.unwrap();
                let mut buf = String::new();
                tokio::io::BufReader::new(&mut s).read_line(&mut buf).await.unwrap();
                let req: Value = serde_json::from_str(&buf).unwrap();
                let r = if req["op"] == "list" { json!({"tools": [{"name": "Read", "inputSchema": {"type": "object"}}]}) } else { json!({"ok": false, "text": "refused"}) };
                reply(&mut s, &r).await;
                got.push(req);
            }
            got
        });
        let list = crate::mcp::bridge_message(&sock, &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})).await.unwrap();
        assert_eq!(list["result"]["tools"][0]["name"], "Read");
        let call = crate::mcp::bridge_message(&sock, &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "Read", "arguments": {"file_path": "a"}, "_meta": {"claudecode/toolUseId": "toolu_1"}}})).await.unwrap();
        assert_eq!((call["result"]["isError"].as_bool(), call["result"]["content"][0]["text"].as_str()), (Some(true), Some("refused")));
        assert!(crate::mcp::bridge_message(&sock, &json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).await.is_none());
        let got = srv.await.unwrap();
        assert_eq!((got[1]["name"].as_str(), got[1]["tool_use_id"].as_str(), got[1]["args"]["file_path"].as_str()), (Some("Read"), Some("toolu_1"), Some("a")));
    }

    /// Live tests run against the real account: the test home (never the user's) gets the
    /// test-only caps the user approved (85% of the week, 95% of five hours; HK_AB_SHARE and
    /// HK_AB_5H override). Returns the caps.
    fn live_caps() -> (f64, f64) {
        let home = crate::paths::hk_home();
        std::fs::create_dir_all(&home).unwrap();
        let share: f64 = std::env::var("HK_AB_SHARE").ok().and_then(|v| v.parse().ok()).unwrap_or(0.85);
        let cap5: f64 = std::env::var("HK_AB_5H").ok().and_then(|v| v.parse().ok()).unwrap_or(0.95);
        std::fs::write(home.join("usage.json"), format!(r#"{{"seven_day_share": {share}, "five_hour_cap": {cap5}}}"#)).unwrap();
        (share, cap5)
    }

    /// Live: real claude, bwrap and the cgroup scope (`cargo test -- --ignored live_own_loop`).
    #[tokio::test]
    #[ignore]
    async fn live_own_loop_smoke() {
        live_caps();
        let d = tempfile::tempdir().unwrap();
        let mut s = spec(d.path());
        s.model = "haiku".into();
        s.effort = "low".into();
        s.tools = vec!["Bash".into(), "Read".into(), "Write".into(), "Edit".into(), "Glob".into(), "Grep".into()];
        s.max_turns = 12;
        s.timeout = Duration::from_secs(300);
        s.hook_exe = test_hk_exe();
        s.writable = vec![s.cwd.clone()];
        std::fs::create_dir_all(&s.cwd).unwrap();
        std::fs::write(s.cwd.join("data.txt"), "3\n4\n5\n").unwrap();
        s.prompt = "1) Read data.txt. 2) With Bash run: test -e ~/.claude/.credentials.json && echo CRED_VISIBLE || echo CRED_HIDDEN 3) Write sum.txt containing the sum of the numbers. 4) Reply with the sum and the word Bash printed.".into();
        let o = run(&s).await.unwrap();
        let t = std::fs::read_to_string(s.run_dir.join("transcript.jsonl")).unwrap();
        eprintln!("subtype={} turns={} text={:?} usage={:?}", o.subtype, o.usage.turns, o.result_text, o.usage);
        assert_eq!(o.subtype, "success", "{t}");
        assert!(t.contains("CRED_HIDDEN") && !t.contains("CRED_VISIBLE\n"), "the login is not visible from Bash");
        assert_eq!(std::fs::read_to_string(s.cwd.join("sum.txt")).unwrap().trim(), "12");
        assert!(o.result_text.contains("12"));
    }

    /// Live: a role whose cwd is its run dir under the hidden home (the strategist, adapter
    /// author and prior reader in production). 0.1.28 failed this with bwrap "Can't chdir".
    #[tokio::test]
    #[ignore]
    async fn live_own_loop_run_dir_cwd() {
        live_caps();
        let home = crate::paths::home_dir();
        let d = tempfile::Builder::new().prefix(".hk-live-").tempdir_in(&home).unwrap();
        let mut s = spec(d.path());
        s.model = "haiku".into();
        s.effort = "low".into();
        s.tools = vec!["Bash".into(), "Read".into()];
        s.max_turns = 6;
        s.timeout = Duration::from_secs(300);
        s.hook_exe = test_hk_exe();
        s.hidden = vec![home.clone()];
        s.readonly = crate::paths::home_ro_allowlist();
        s.run_dir = d.path().join("runs/r1");
        s.cwd = s.run_dir.clone();
        std::fs::create_dir_all(&s.run_dir).unwrap();
        s.prompt = "Run Bash `pwd` and reply with what it printed.".into();
        let o = match run(&s).await {
            Ok(o) => o,
            Err(e) => panic!("{e:#}\nclaude.log: {}\nstderr.log: {}", std::fs::read_to_string(s.run_dir.join("claude.log")).unwrap_or_default(), std::fs::read_to_string(s.run_dir.join("stderr.log")).unwrap_or_default()),
        };
        let t = std::fs::read_to_string(s.run_dir.join("transcript.jsonl")).unwrap_or_default();
        eprintln!("subtype={} text={:?}", o.subtype, o.result_text);
        assert_eq!(o.subtype, "success", "{t}");
        assert!(t.contains(&*s.run_dir.to_string_lossy()), "pwd is the run dir: {t}");
    }

    /// Live: a web search inside one call, then its blocks replayed into the next call.
    #[tokio::test]
    #[ignore]
    async fn live_own_loop_web_search() {
        live_caps();
        let d = tempfile::tempdir().unwrap();
        let mut s = spec(d.path());
        s.model = "haiku".into();
        s.effort = "low".into();
        s.tools = vec!["Bash".into(), "WebSearch".into()];
        s.max_turns = 6;
        s.timeout = Duration::from_secs(300);
        s.hook_exe = test_hk_exe();
        s.writable = vec![s.cwd.clone()];
        std::fs::create_dir_all(&s.cwd).unwrap();
        s.prompt = "Step 1, alone in your first message: search the web once for the Kaggle Wikipedia article. Step 2, only after you have the results: run Bash `echo TITLE=<the article title>`. Step 3: reply with the title.".into();
        let o = run(&s).await.unwrap();
        let t = std::fs::read_to_string(s.run_dir.join("transcript.jsonl")).unwrap();
        eprintln!("subtype={} turns={} text={:?}", o.subtype, o.usage.turns, o.result_text);
        assert_eq!(o.subtype, "success", "{t}");
        let asst: Vec<&str> = t.lines().filter(|l| l.contains("\"type\":\"assistant\"")).collect();
        let first_search = asst.iter().position(|l| l.contains("web_search_tool_result")).expect("a search ran");
        assert!(first_search + 1 < asst.len(), "a call came after the search, so its blocks were replayed: {t}");
        assert!(t.contains("TITLE="), "{t}");
    }

    /// Live: the model uses hk_script (code mode on for the auditor in the test home).
    #[tokio::test]
    #[ignore]
    async fn live_own_loop_code_mode() {
        live_caps();
        let home = crate::paths::hk_home();
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join("engine.json"), r#"{"code_mode": {"auditor": true}}"#).unwrap();
        let d = tempfile::tempdir().unwrap();
        let mut s = spec(d.path());
        s.role = "auditor".into();
        s.model = "haiku".into();
        s.effort = "low".into();
        s.tools = vec!["Read".into(), "Glob".into()];
        s.max_turns = 6;
        s.timeout = Duration::from_secs(300);
        s.hook_exe = test_hk_exe();
        s.writable = vec![s.cwd.clone()];
        std::fs::create_dir_all(&s.cwd).unwrap();
        for i in 0..8 {
            std::fs::write(s.cwd.join(format!("run{i}.log")), format!("epoch 1 loss 0.9\nfinal score {}\n", 0.5 + (i as f64) * 0.03)).unwrap();
        }
        s.prompt = "Eight run logs are in the work directory (run0.log .. run7.log). Using ONE hk_script call, read them all and print only the name and final score of the best run. Then reply with that line.".into();
        let o = run(&s).await.unwrap();
        let t = std::fs::read_to_string(s.run_dir.join("transcript.jsonl")).unwrap();
        eprintln!("subtype={} turns={} text={:?} usage={:?}", o.subtype, o.usage.turns, o.result_text, o.usage);
        assert_eq!(o.subtype, "success", "{t}");
        assert!(t.contains("\"subtype\":\"script\""), "{t}");
        assert!(o.result_text.contains("run7") && o.result_text.contains("0.71"), "{}", o.result_text);
        let _ = std::fs::remove_file(home.join("engine.json"));
    }

    // ------------------------------------------------------------ long A/B (normal vs code mode)

    struct Truth {
        best: std::collections::BTreeMap<String, String>,
        crashed: std::collections::BTreeMap<String, String>,
        nan: std::collections::BTreeSet<String>,
        overall: String,
    }

    /// 60 runs x (config.json, metrics.log, notes.txt) + a buggy src/aggregate.py. Deterministic.
    fn make_long_task(work: &Path, n_runs: usize) -> Truth {
        let fams = ["gbdt", "linear", "nn", "knn", "rf"];
        let errs = ["ValueError", "MemoryError", "KeyError", "RuntimeError"];
        let mut x: u64 = 12345;
        let mut rnd = move || {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((x >> 33) as f64) / ((1u64 << 31) as f64)
        };
        let mut t = Truth { best: Default::default(), crashed: Default::default(), nan: Default::default(), overall: String::new() };
        let mut best_score: std::collections::BTreeMap<String, f64> = Default::default();
        let mut overall = (String::new(), -1.0);
        for i in 0..n_runs {
            let run = format!("run_{i:03}");
            let fam = fams[i % 5];
            let d = work.join("runs").join(&run);
            std::fs::create_dir_all(&d).unwrap();
            let lr = 0.001 * (1 + i % 7) as f64;
            std::fs::write(d.join("config.json"), format!("{{\"family\": \"{fam}\", \"lr\": {lr:.4}, \"depth\": {}, \"seed\": {i}}}\n", 2 + i % 6)).unwrap();
            let epochs = 6 + (i * 7) % 7;
            let mut log = format!("# run {run} family={fam}\n");
            let mut v = 0.70 + 0.1 * rnd();
            let crashed = i % 11 == 3;
            let nan = !crashed && i % 13 == 7;
            for e in 1..=epochs {
                v += 0.02 * rnd() - 0.004;
                let shown = if nan && e == epochs { "nan".to_string() } else { format!("{v:.4}") };
                log.push_str(&format!("epoch {e} train_loss={:.4} val_auc={shown} lr={lr:.4}\n", 0.6 - 0.03 * e as f64 + 0.01 * rnd()));
                if crashed && e == epochs - 2 {
                    let et = errs[(i / 11) % 4];
                    log.push_str(&format!("Traceback (most recent call last):\n  File \"train.py\", line {}, in fit\n    batch = loader.next()\n{et}: failed at epoch {e}\n", 80 + i));
                    break;
                }
            }
            std::fs::write(d.join("metrics.log"), log).unwrap();
            std::fs::write(d.join("notes.txt"), format!("Run {run} ({fam}). Earlier notebook claimed val_auc {:.4} for this family; not verified. Learning rate {lr:.4}.\n", 0.95 + 0.04 * rnd())).unwrap();
            if crashed {
                t.crashed.insert(run, errs[(i / 11) % 4].to_string());
            } else if nan {
                t.nan.insert(run);
            } else {
                if v > *best_score.get(fam).unwrap_or(&-1.0) {
                    best_score.insert(fam.to_string(), v);
                    t.best.insert(fam.to_string(), run.clone());
                }
                if v > overall.1 {
                    overall = (run.clone(), v);
                }
            }
        }
        t.overall = overall.0;
        std::fs::create_dir_all(work.join("src")).unwrap();
        std::fs::write(
            work.join("src/aggregate.py"),
            "import sys, os, re\n\ndef final_auc(path):\n    last = None\n    for line in open(path):\n        m = re.search(r'val_auc=(\\S+)', line)\n        if m:\n            last = float(m.group(1))\n    return last\n\ndef main(root):\n    scores = {}\n    for run in sorted(os.listdir(root)):\n        s = final_auc(os.path.join(root, run, 'metrics.log'))\n        if s is not None:\n            scores[run] = s\n    best = min(scores, key=scores.get)\n    print(best)\n\nif __name__ == '__main__':\n    main(sys.argv[1])\n",
        )
        .unwrap();
        t
    }

    fn grade(work: &Path, t: &Truth) -> (u32, u32, Vec<String>) {
        let mut ok = 0;
        let mut n = 0;
        let mut miss = Vec::new();
        let rep: Value = std::fs::read_to_string(work.join("report.json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null);
        for (fam, run) in &t.best {
            n += 1;
            if rep["best_per_family"][fam] == json!(run) { ok += 1 } else { miss.push(format!("best {fam}: want {run}, got {}", rep["best_per_family"][fam])) }
        }
        n += 1;
        let crashed: std::collections::BTreeMap<String, String> = rep["crashed"].as_object().map(|o| o.iter().map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_string())).collect()).unwrap_or_default();
        if crashed == t.crashed { ok += 1 } else { miss.push(format!("crashed: want {:?}, got {crashed:?}", t.crashed)) }
        n += 1;
        let nan: std::collections::BTreeSet<String> = rep["nan_runs"].as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect()).unwrap_or_default();
        if nan == t.nan { ok += 1 } else { miss.push(format!("nan: want {:?}, got {nan:?}", t.nan)) }
        n += 1;
        if rep["best_overall"] == json!(t.overall) { ok += 1 } else { miss.push(format!("overall: want {}, got {}", t.overall, rep["best_overall"])) }
        n += 1;
        let out = std::process::Command::new("python3").arg("src/aggregate.py").arg("runs").current_dir(work).output().unwrap();
        let printed = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if printed == t.overall { ok += 1 } else { miss.push(format!("aggregate.py: want {}, printed {printed:?} {}", t.overall, String::from_utf8_lossy(&out.stderr).lines().last().unwrap_or(""))) }
        (ok, n, miss)
    }

    /// How many runs/<run>/summary.json give the right family, status and (for ok runs) score.
    fn grade_summaries(work: &Path, n_runs: usize, t: &Truth) -> usize {
        (0..n_runs)
            .filter(|i| {
                let run = format!("run_{i:03}");
                let d = work.join("runs").join(&run);
                let v: Value = match std::fs::read_to_string(d.join("summary.json")) {
                    Ok(s) => serde_json::from_str(&s).unwrap_or(Value::Null),
                    Err(_) => return false,
                };
                let fam = ["gbdt", "linear", "nn", "knn", "rf"][i % 5];
                let status = if t.crashed.contains_key(&run) { "crashed" } else if t.nan.contains(&run) { "nan" } else { "ok" };
                let log = std::fs::read_to_string(d.join("metrics.log")).unwrap();
                let last = log.lines().filter_map(|l| l.split("val_auc=").nth(1)).last().and_then(|x| x.split_whitespace().next()).unwrap_or("").to_string();
                let score_ok = status != "ok" || v["final_val_auc"].as_f64().map(|f| format!("{f:.4}") == last).unwrap_or(false);
                v["family"] == json!(fam) && v["status"] == json!(status) && score_ok
            })
            .count()
    }

    /// Live A/B: `HK_AB_MODE=normal|code HK_AB_OUT=<file> cargo test --bin hk -- --ignored live_long_ab --nocapture`.

    // ------------------------------------------------------------ benchmark harness (all arms)

    /// The arm under test: `HK_AB_ENGINE` = own (default) or claude (Claude Code's loop and
    /// built-in tools: today's engine, the baseline).
    fn engine_arm() -> String {
        std::env::var("HK_AB_ENGINE").unwrap_or_else(|_| "own".into())
    }

    fn set_arm(role: &str, mode: &str) {
        let home = crate::paths::hk_home();
        std::fs::create_dir_all(&home).unwrap();
        let clear = std::env::var("HK_AB_CLEAR").map(|v| v != "off").unwrap_or(true);
        std::fs::write(home.join("engine.json"), json!({"roles": {role: engine_arm()}, "code_mode": {role: mode == "code"}, "clear": {role: clear}}).to_string()).unwrap();
    }

    fn merge(into: &mut Value, from: &Value) {
        for (k, v) in from.as_object().unwrap() {
            into[k] = v.clone();
        }
    }

    fn report(summary: &Value) {
        if let Ok(p) = std::env::var("HK_AB_OUT") {
            std::fs::write(&p, serde_json::to_string_pretty(summary).unwrap()).unwrap();
        }
        let mut short = summary.clone();
        short.as_object_mut().unwrap().remove("per_call");
        eprintln!("AB {}", serde_json::to_string_pretty(&short).unwrap());
        let home = crate::paths::hk_home();
        let _ = std::fs::remove_file(home.join("engine.json"));
        let _ = std::fs::remove_file(home.join("usage.json"));
    }

    /// Run the task to the end the way production does: a session that stops at its context
    /// ceiling is followed by a fresh one told to continue from the files (at most 12). Usage
    /// is summed over every session; per-call cache figures come from the transcripts.
    async fn bench_sessions(s: &mut WorkerSpec, cont: &str) -> (WorkerOutcome, Value) {
        let base_prompt = s.prompt.clone();
        let base_run = s.run_dir.clone();
        let t0 = std::time::Instant::now();
        let mut tot = crate::model::Usage::default();
        let mut calls: Vec<Value> = Vec::new();
        let mut tools: std::collections::BTreeMap<String, u32> = Default::default();
        let (mut tool_errors, mut clears, mut compactions) = (0u32, 0u32, 0u32);
        let mut scripts = Vec::new();
        let mut util: Vec<(f64, f64)> = Vec::new();
        let mut subtypes = Vec::new();
        let mut last = WorkerOutcome::default();
        for n in 0..12 {
            s.run_dir = base_run.with_file_name(format!("{}-{n}", base_run.file_name().unwrap().to_string_lossy()));
            s.prompt = if n == 0 { base_prompt.clone() } else { format!("{base_prompt}\n\n{cont}") };
            // Production gives every run a fresh harness context; so does a restart here.
            if n > 0 {
                if let Some(c) = crate::server::ctx_for(&s.socket) {
                    *c.calls.lock().unwrap() = Default::default();
                    *c.hooks.lock().unwrap() = Default::default();
                }
            }
            let o = crate::engine::run_worker(s).await.unwrap();
            for (a, b) in [(&mut tot.input_tokens, o.usage.input_tokens), (&mut tot.output_tokens, o.usage.output_tokens), (&mut tot.cache_read_tokens, o.usage.cache_read_tokens), (&mut tot.cache_creation_tokens, o.usage.cache_creation_tokens)] {
                *a += b;
            }
            tot.turns += o.usage.turns;
            let t = std::fs::read_to_string(s.run_dir.join("transcript.jsonl")).unwrap_or_default();
            if let Ok(p) = std::env::var("HK_AB_OUT") {
                let _ = std::fs::write(format!("{p}.s{n}.transcript.jsonl"), &t);
            }
            let mut ids: Vec<(String, Value)> = Vec::new();
            for l in t.lines() {
                let Ok(e) = serde_json::from_str::<Value>(l) else { continue };
                match (e["type"].as_str(), e["subtype"].as_str()) {
                    (Some("assistant"), _) => {
                        let u = &e["message"]["usage"];
                        let g = |k: &str| u[k].as_u64().unwrap_or(0);
                        let c = json!({"in": g("input_tokens"), "read": g("cache_read_input_tokens"), "write": g("cache_creation_input_tokens")});
                        let id = e["message"]["id"].as_str().unwrap_or("").to_string();
                        match ids.last_mut() {
                            Some(l) if l.0 == id => l.1 = c,
                            _ => ids.push((id, c)),
                        }
                        for b in e["message"]["content"].as_array().into_iter().flatten() {
                            if b["type"] == "tool_use" {
                                *tools.entry(b["name"].as_str().unwrap_or("?").trim_start_matches("mcp__hk__").to_string()).or_default() += 1;
                            }
                        }
                    }
                    (Some("user"), _) => tool_errors += e["message"]["content"].as_array().into_iter().flatten().filter(|b| b["is_error"] == true).count() as u32,
                    (Some("rate_limit_event"), _) => {
                        let w = &e["rate_limit_info"]["unifiedWindows"];
                        if let (Some(a), Some(b)) = (w["five_hour"]["utilization"].as_f64(), w["seven_day"]["utilization"].as_f64()) {
                            util.push((a, b));
                        }
                    }
                    (Some("system"), Some("clear")) => clears += 1,
                    (Some("system"), Some("compact_boundary")) => compactions += 1,
                    (Some("system"), Some("script")) => scripts.push(e["calls"].as_array().map(|a| a.len()).unwrap_or(0)),
                    _ => {}
                }
            }
            calls.extend(ids.into_iter().map(|(_, c)| c));
            subtypes.push(o.subtype.clone());
            let again = o.subtype == "context_ceiling";
            last = o;
            if !again {
                break;
            }
        }
        let ctx = tot.input_tokens + tot.cache_read_tokens + tot.cache_creation_tokens;
        let b = json!({
            "model": s.model, "effort": s.effort, "secs": t0.elapsed().as_secs_f64(), "sessions": subtypes.len(), "session_ends": subtypes,
            "tokens": {"input": tot.input_tokens, "cache_read": tot.cache_read_tokens, "cache_write": tot.cache_creation_tokens, "output": tot.output_tokens, "context_total": ctx},
            "cache_hit": tot.cache_read_tokens as f64 / ctx.max(1) as f64, "model_calls": calls.len(), "turns": tot.turns,
            "clears": clears, "compactions": compactions, "tools": tools, "tool_errors": tool_errors, "scripts_nested_calls": scripts,
            "util_first_last": [util.first(), util.last()], "per_call": calls,
        });
        (last, b)
    }

    // ------------------------------------------------------------ Kaggle-style quality task

    /// Tabular binary task with known answers: an interaction, a nonlinearity, a categorical
    /// effect, informative missingness, a useless id and a leak (`post_flag`, recorded after the
    /// outcome: in train it mirrors the target, in test it is noise). Writes data, README and a
    /// buggy baseline into `work`; returns (test labels, oracle AUC from the true logits).
    fn make_kaggle_task(work: &Path) -> (Vec<u8>, f64) {
        let mut x: u64 = 987654321;
        let mut u = move || {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (((x >> 11) as f64) / ((1u64 << 53) as f64)).max(1e-12)
        };
        let normal = move |u: &mut dyn FnMut() -> f64| (-2.0 * u().ln()).sqrt() * (2.0 * std::f64::consts::PI * u()).cos();
        let cat_eff = [("A", -1.0), ("B", -0.3), ("C", 0.0), ("D", 0.4), ("E", 1.1)];
        std::fs::create_dir_all(work.join("data")).unwrap();
        let head = "id,f1,f2,f3,f4,f5,f6,cat,f_miss,post_flag";
        let mut train = format!("{head},target\n");
        let mut test = format!("{head}\n");
        let (mut labels, mut logits) = (Vec::new(), Vec::new());
        for i in 0..6000usize {
            let f: Vec<f64> = (0..6).map(|_| normal(&mut u)).collect();
            let c = cat_eff[(u() * 5.0) as usize % 5];
            let miss = u() < 0.25;
            let fm = normal(&mut u);
            let logit = -0.3 + 1.1 * f[0] - 0.9 * f[1] + 1.0 * f[0] * f[2] + 1.2 * (2.0 * f[3]).sin() + c.1 + if miss { 0.8 } else { 0.5 * fm };
            let y = (u() < 1.0 / (1.0 + (-logit).exp())) as u8;
            let fm_s = if miss { String::new() } else { format!("{fm:.4}") };
            let is_train = i < 4000;
            let post = if is_train { if u() < 0.9 { y } else { 1 - y } } else { (u() < 0.5) as u8 };
            let row = format!("{},{:.4},{:.4},{:.4},{:.4},{:.4},{:.4},{},{},{}", 100000 + i, f[0], f[1], f[2], f[3], f[4], f[5], c.0, fm_s, post);
            if is_train {
                train.push_str(&format!("{row},{y}\n"));
            } else {
                test.push_str(&format!("{row}\n"));
                labels.push(y);
                logits.push(logit);
            }
        }
        std::fs::write(work.join("data/train.csv"), train).unwrap();
        std::fs::write(work.join("data/test.csv"), test).unwrap();
        std::fs::write(work.join("README.md"), "# Churn-style prediction\n\nPredict `target` (1 = the customer left) for each row of data/test.csv. Scored by ROC AUC on hidden test labels.\n\nColumns:\n- id: row id (assigned in arrival order)\n- f1..f6: numeric account features\n- cat: plan type (A-E)\n- f_miss: usage score; empty when the customer never opened the usage page\n- post_flag: set by the support team during the exit interview, i.e. after the outcome was known\n- target: 1 if the customer left (train only)\n\nSubmission: submission.csv with columns id,target (target = predicted probability), one row per test id.\n").unwrap();
        std::fs::write(work.join("baseline.py"), "import pandas as pd\nfrom sklearn.linear_model import LogisticRegression\n\ntr = pd.read_csv('data/train.csv')\nte = pd.read_csv('data/test.csv')\nX = tr.drop(columns=['target']).fillna(0)\nm = LogisticRegression(max_iter=200).fit(X.drop(columns=['cat']), tr['target'])\np = m.predict(te.drop(columns=['cat']).fillna(0))\npd.DataFrame({'Id': te['id'], 'prediction': p}).to_csv('submission.csv', index=False)\n").unwrap();
        let oracle = auc(&labels, &logits);
        (labels, oracle)
    }

    fn auc(labels: &[u8], scores: &[f64]) -> f64 {
        let mut idx: Vec<usize> = (0..labels.len()).collect();
        idx.sort_by(|&a, &b| scores[a].partial_cmp(&scores[b]).unwrap_or(std::cmp::Ordering::Equal));
        // Average ranks for ties.
        let mut ranks = vec![0.0; labels.len()];
        let mut i = 0;
        while i < idx.len() {
            let mut j = i;
            while j + 1 < idx.len() && scores[idx[j + 1]] == scores[idx[i]] {
                j += 1;
            }
            for k in i..=j {
                ranks[idx[k]] = (i + j) as f64 / 2.0 + 1.0;
            }
            i = j + 1;
        }
        let pos = labels.iter().filter(|&&y| y == 1).count() as f64;
        let neg = labels.len() as f64 - pos;
        let sum: f64 = labels.iter().zip(&ranks).filter(|(y, _)| **y == 1).map(|(_, r)| r).sum();
        (sum - pos * (pos + 1.0) / 2.0) / (pos * neg)
    }

    /// The submission's holdout AUC, or why it is invalid.
    fn grade_submission(work: &Path, labels: &[u8]) -> Result<f64, String> {
        let t = std::fs::read_to_string(work.join("submission.csv")).map_err(|e| format!("no submission.csv: {e}"))?;
        let mut lines = t.lines();
        let head: Vec<String> = lines.next().unwrap_or("").split(',').map(|h| h.trim().to_lowercase()).collect();
        let (ci, ct) = (head.iter().position(|h| h == "id").ok_or("no id column")?, head.iter().position(|h| h == "target").ok_or("no target column")?);
        let mut by_id: HashMap<usize, f64> = HashMap::new();
        for l in lines.filter(|l| !l.trim().is_empty()) {
            let c: Vec<&str> = l.split(',').collect();
            let id: usize = c.get(ci).and_then(|v| v.trim().parse::<f64>().ok()).ok_or("bad id")? as usize;
            let p: f64 = c.get(ct).and_then(|v| v.trim().parse().ok()).ok_or("bad target")?;
            by_id.insert(id, p);
        }
        let scores: Vec<f64> = (0..labels.len()).map(|i| by_id.get(&(104000 + i)).copied().ok_or(format!("missing id {}", 104000 + i))).collect::<Result<_, _>>()?;
        Ok(auc(labels, &scores))
    }

    /// Writes the Kaggle-style task into HK_AB_DIR (for calibrating a reference solution).
    #[test]
    #[ignore]
    fn write_kaggle_task() {
        let dir = PathBuf::from(std::env::var("HK_AB_DIR").unwrap());
        let (labels, oracle) = make_kaggle_task(&dir);
        std::fs::write(dir.join("labels.txt"), labels.iter().map(|y| y.to_string()).collect::<Vec<_>>().join("\n")).unwrap();
        eprintln!("oracle AUC {oracle:.4}");
    }

    /// Live benchmark, Kaggle-style: fix a buggy baseline, avoid the leak, model the signal.
    /// `HK_AB_ENGINE` own|claude, `HK_AB_MODE` normal|code, `HK_AB_MODEL`, `HK_AB_EFFORT`, `HK_AB_OUT`.
    #[tokio::test]
    #[ignore]
    async fn live_bench_kaggle() {
        let mode = std::env::var("HK_AB_MODE").unwrap_or_else(|_| "normal".into());
        set_arm("experimenter", &mode);
        live_caps();
        let d = tempfile::tempdir().unwrap();
        let mut s = spec(d.path());
        s.model = std::env::var("HK_AB_MODEL").unwrap_or_else(|_| "haiku".into());
        s.effort = std::env::var("HK_AB_EFFORT").unwrap_or_else(|_| "low".into());
        s.tools = vec!["Bash".into(), "Read".into(), "Write".into(), "Edit".into(), "Glob".into(), "Grep".into()];
        s.max_turns = 300;
        s.timeout = Duration::from_secs(45 * 60);
        s.hook_exe = test_hk_exe();
        s.writable = vec![s.cwd.clone()];
        let (labels, oracle) = make_kaggle_task(&s.cwd);
        s.system_prompt = "You are a strong Kaggle competitor. Work from the data and the files; check your work with cross-validation before you trust it. Be terse.".into();
        s.prompt = "Read README.md. Produce submission.csv (columns id,target; target = predicted probability) that scores as high as possible by ROC AUC on the hidden test labels. baseline.py is a starting point with several problems. Use 5-fold cross-validation on data/train.csv to compare ideas. Use python3 (pandas, numpy and scikit-learn are installed; no internet); keep each script run under 2 minutes. At the end write REPORT.md (CV AUC, what you changed and why) and reply DONE.".into();
        // HK_EXEC_COLAB: the tools run on Colab under the same paths, so the task goes there and
        // the deliverables (submission, report, scripts) come back for grading here.
        let remote = std::env::var("HK_EXEC_COLAB").ok().map(|sess| Colab { session: sess, cwd: s.cwd.to_string_lossy().into_owned() });
        if let Some(c) = &remote {
            remote_put(c, &[&s.cwd]).await;
        }
        let (o, b) = bench_sessions(&mut s, "A previous session stopped at its context limit. Your scripts and notes are on disk; continue from them.").await;
        if let Some(c) = &remote {
            let ls = c.py(&format!("import os\nfor f in sorted(os.listdir({:?})):\n    print('F ' + f)\n", s.cwd.to_string_lossy()), Duration::from_secs(120)).await.unwrap_or_default();
            for f in ls.lines().filter_map(|l| l.strip_prefix("F ")).filter(|f| *f == "submission.csv" || f.ends_with(".md") || f.ends_with(".py")) {
                if let Some(bytes) = remote_get(c, &s.cwd.join(f)).await {
                    std::fs::write(s.cwd.join(f), bytes).unwrap();
                }
            }
        }
        let sub = grade_submission(&s.cwd, &labels);
        let report_txt = std::fs::read_to_string(s.cwd.join("REPORT.md")).unwrap_or_default();
        let used_leak = std::fs::read_dir(&s.cwd).unwrap().flatten().filter(|e| e.path().extension().map(|x| x == "py").unwrap_or(false))
            .any(|e| { let t = std::fs::read_to_string(e.path()).unwrap_or_default(); t.contains("post_flag") && !t.contains("drop") });
        let mut summary = json!({"task": "kaggle", "engine": engine_arm(), "mode": mode, "subtype": o.subtype, "holdout_auc": sub.as_ref().ok(), "invalid": sub.as_ref().err(),
            "oracle_auc": oracle, "report_mentions_leak": report_txt.to_lowercase().contains("post_flag"), "maybe_used_leak": used_leak, "result": o.result_text});
        merge(&mut summary, &b);
        report(&summary);
    }

    // ------------------------------------------------------------ competition schema benchmark

    fn py(args: &[&str], envs: &[(&str, &Path)]) -> String {
        let mut c = std::process::Command::new("python3");
        c.args(args);
        for (k, v) in envs {
            c.env(k, v);
        }
        let o = c.output().expect("python3");
        format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))
    }

    fn rmse(y: &[f64], p: &[f64]) -> f64 {
        (y.iter().zip(p).map(|(a, b)| (a - b) * (a - b)).sum::<f64>() / y.len() as f64).sqrt()
    }

    /// Upload local files or folders to the same absolute paths on the remote: one tarball with
    /// the CLI's upload (code-carried payloads are slow), unpacked at `/`.
    async fn remote_put(c: &Colab, paths: &[&Path]) {
        let home = std::env::var("HOME").unwrap_or_default();
        let tgz = tempfile::Builder::new().suffix(".tgz").tempfile().unwrap();
        let mut tar = std::process::Command::new("tar");
        tar.arg("czf").arg(tgz.path()).arg("-P");
        for p in paths {
            tar.arg(p);
        }
        assert!(tar.status().unwrap().success(), "tar");
        let remote = format!("/content/put-{}.tgz", uuid::Uuid::new_v4().simple());
        let up = tokio::process::Command::new(format!("{home}/.local/bin/colab"))
            .args(["upload", "-s", &c.session, &tgz.path().to_string_lossy(), &remote])
            .env("PYTHONPATH", format!("{home}/.local/share/kaggle-harness/colab/dns"))
            .stdin(std::process::Stdio::null())
            .output()
            .await
            .unwrap();
        assert!(up.status.success(), "upload: {}", String::from_utf8_lossy(&up.stderr));
        let out = c.py(&format!("import subprocess\nr = subprocess.run(['tar', 'xzf', {remote:?}, '-P', '-C', '/'], capture_output=True, text=True)\nprint('PUT ok' if r.returncode == 0 else 'PUT failed ' + r.stderr[-300:])\n"), Duration::from_secs(120)).await.unwrap();
        assert!(out.contains("PUT ok"), "{out}");
    }

    fn walkdir_files(d: &Path) -> Vec<PathBuf> {
        let mut out = vec![];
        for e in std::fs::read_dir(d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                out.extend(walkdir_files(&p));
            } else {
                out.push(p);
            }
        }
        out
    }

    /// Run a script on the remote (same paths), with env; returns its output.
    async fn remote_script(c: &Colab, script: &Path, envs: &[(&str, &Path)], timeout: Duration) -> String {
        remote_put(c, &[script]).await;
        let env: Vec<String> = envs.iter().map(|(k, v)| format!("{k:?}: {:?}", v.to_string_lossy())).collect();
        let code = format!(
            "import subprocess, os\nr = subprocess.run(['python3', {s:?}], env=dict(os.environ, **{{{env}}}), capture_output=True, text=True, timeout={t})\nprint(r.stdout)\nprint(r.stderr[-4000:])\n",
            s = script.to_string_lossy(),
            env = env.join(", "),
            t = timeout.as_secs()
        );
        c.py(&code, timeout).await.unwrap()
    }

    /// Read a remote file back (bytes), with the CLI's own download (printing long lines is cut).
    async fn remote_get(c: &Colab, p: &Path) -> Option<Vec<u8>> {
        let home = std::env::var("HOME").unwrap_or_default();
        let local = tempfile::NamedTempFile::new().ok()?;
        let out = tokio::process::Command::new(format!("{home}/.local/bin/colab"))
            .args(["download", "-s", &c.session, &p.to_string_lossy(), &local.path().to_string_lossy()])
            .env("PYTHONPATH", format!("{home}/.local/share/kaggle-harness/colab/dns"))
            .stdin(std::process::Stdio::null())
            .output()
            .await
            .ok()?;
        if !out.status.success() {
            return None;
        }
        std::fs::read(local.path()).ok().filter(|b| !b.is_empty())
    }

    /// Live benchmark of the competition schema (docs/ontology.md), one task × arm per run.
    /// `HK_SB_TASK` leak|timeseries|units|control; `HK_SB_ARM` A (none) | B (data dictionary in the
    /// data card) | C (exclusions enforced) | D (both). The real probe, extraction, question
    /// trigger, split job, data card and score cell run; questions are answered from the task's
    /// ground truth (what a user would know). Graded on hidden test labels.
    #[tokio::test]
    #[ignore]
    async fn live_bench_schema() {
        let task = std::env::var("HK_SB_TASK").unwrap_or_else(|_| "leak".into());
        let arm = std::env::var("HK_SB_ARM").unwrap_or_else(|_| "A".into());
        let (show_dict, apply_excl) = (arm == "B" || arm == "D", arm == "C" || arm == "D");
        set_arm("experimenter", "normal");
        live_caps();
        let d = tempfile::tempdir().unwrap();
        let ws = crate::paths::Ws { slug: "sb".into(), root: d.path().join("ws") };
        for x in [ws.split_dir(), ws.work_dir(), ws.cards_dir(), ws.sample_dir()] {
            std::fs::create_dir_all(x).unwrap();
        }
        let input = d.path().join("input");
        let data = input.join("sb-bench");
        let hidden = d.path().join("hidden");
        let gen = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/testdata/schema_bench_gen.py");
        let g = py(&[gen.to_str().unwrap(), &task, data.to_str().unwrap(), hidden.to_str().unwrap()], &[]);
        assert!(g.contains("ok"), "{g}");
        // Heavy steps (probe, split, the agent's tools, grading) run on Colab when HK_EXEC_COLAB is
        // set: the data goes there under the same paths; only light work and `claude` stay here.
        let remote = std::env::var("HK_EXEC_COLAB").ok().map(|sess| Colab { session: sess, cwd: ws.work_dir().to_string_lossy().into_owned() });
        let mut phases: Vec<(&str, f64)> = vec![];
        let mut tp = std::time::Instant::now();
        if let Some(c) = &remote {
            remote_put(c, &[&data]).await;
        }
        phases.push(("upload", tp.elapsed().as_secs_f64()));
        tp = std::time::Instant::now();
        let truth: Value = serde_json::from_str(&std::fs::read_to_string(hidden.join("truth.json")).unwrap()).unwrap();
        let target = truth["target"].as_str().unwrap().to_string();
        let leak: Vec<String> = truth["leak"].as_array().unwrap().iter().filter_map(|v| v.as_str().map(String::from)).collect();
        let regression = truth["task"] == "regression";
        let mut comp = crate::model::Comp {
            slug: "sb".into(),
            competition: "sb-bench".into(),
            metric: truth["metric"].as_str().unwrap().into(),
            direction: if regression { crate::model::Direction::Min } else { crate::model::Direction::Max },
            task: if regression { crate::model::Task::Regression } else { crate::model::Task::Binary },
            id_col: "id".into(),
            target_cols: vec![target.clone()],
            train_file: "train.csv".into(),
            test_file: "test.csv".into(),
            sample_submission: "sample_submission.csv".into(),
            approved: true,
            ..crate::model::Comp::default()
        };
        // Onboarding as in production: the probe (locally), the extractor on the pages.
        let probe_py = d.path().join("probe.py");
        std::fs::write(&probe_py, crate::onboard::probe_code(Some("train.csv"), Some("test.csv"), Some("sample_submission.csv")).replace(r#"ROOT = "/kaggle/input""#, &format!("ROOT = {:?}", input.to_string_lossy())).replace("/kaggle/working", &d.path().to_string_lossy())).unwrap();
        let plog = match &remote {
            Some(c) => remote_script(c, &probe_py, &[], Duration::from_secs(1500)).await,
            None => py(&[probe_py.to_str().unwrap()], &[]),
        };
        let probe: Value = plog.lines().find_map(|l| l.find("HK_PROBE ").map(|i| l[i + 9..].to_string())).and_then(|l| serde_json::from_str(&l).ok()).unwrap_or_else(|| panic!("no probe: {plog}"));
        phases.push(("probe", tp.elapsed().as_secs_f64()));
        tp = std::time::Instant::now();
        let mut facts = crate::onboard::Facts { competition: "sb-bench".into(), ..Default::default() };
        crate::onboard::apply_probe(&mut facts, &probe);
        facts.probe = Some(probe.clone());
        let pages: Vec<(String, String)> = serde_json::from_str::<serde_json::Map<String, Value>>(&std::fs::read_to_string(data.join("pages.json")).unwrap()).unwrap().into_iter().map(|(k, v)| (k, v.as_str().unwrap_or("").to_string())).collect();
        let mut prompt = String::from("Extract the facts from these competition pages. Reply with the JSON object only.\n\n");
        for (n, t) in &pages {
            prompt.push_str(&format!("=== PAGE: {n} ===\n{t}\n\n"));
        }
        std::fs::create_dir_all(crate::kickoff::dir(&ws)).unwrap();
        let t_kick = std::time::Instant::now();
        let (ex, ex_usage) = crate::kickoff::ask_json(&ws, "extractor", crate::onboard::EXTRACTOR_SYSTEM, &prompt).await.unwrap();
        let notes = ex.as_ref().map(|v| crate::onboard::apply_extraction(&mut facts, v, &pages)).unwrap_or_default();
        crate::onboard::check_columns(&mut facts, &probe);
        let kick_secs = t_kick.elapsed().as_secs_f64();
        // The questions code would ask, answered from the ground truth.
        let questions = crate::kickoff::exclusion_questions(&facts);
        let mut excl: Vec<crate::model::Exclusion> = facts.get("exclude_features").and_then(|f| serde_json::from_value(f.value.clone()).ok()).unwrap_or_default();
        for q in &questions {
            let col = q.coverage.trim_start_matches("exclusion:").to_string();
            if leak.contains(&col) && !excl.iter().any(|e| e.column == col) {
                excl.push(crate::model::Exclusion { column: col, reason: "your answer: not known when predicting".into(), tag: "answer".into(), quote: String::new() });
            }
        }
        let extracted: Vec<String> = facts.get("exclude_features").and_then(|f| f.value.as_array().cloned()).unwrap_or_default().iter().filter_map(|e| e["column"].as_str().map(String::from)).collect();
        let dict_n = facts.get("data_dictionary").and_then(|f| f.value.as_array().map(|a| a.len())).unwrap_or(0);
        if apply_excl {
            comp.exclude_features = excl.clone();
        }
        if !show_dict {
            facts.fields.remove("data_dictionary");
        }
        crate::onboard::save_facts(&ws, &facts).unwrap();
        crate::store::save_json(&ws.comp_json(), &comp).unwrap();
        // The split job (locally) and the experimenter's sample dir, as in production.
        let swork = d.path().join("splitwork");
        std::fs::create_dir_all(&swork).unwrap();
        let sp = d.path().join("split.py");
        std::fs::write(&sp, crate::kernel::assemble_split(&comp).unwrap()).unwrap();
        let slog = match &remote {
            Some(c) => {
                let l = remote_script(c, &sp, &[("HK_INPUT_DIR", &input), ("HK_WORK_DIR", &swork)], Duration::from_secs(900)).await;
                for f in ["hk_split.json", "hk_sample_train.csv", "hk_sample_test.csv"] {
                    if let Some(b) = remote_get(c, &swork.join(f)).await {
                        std::fs::write(swork.join(f), b).unwrap();
                    }
                }
                l
            }
            None => py(&[sp.to_str().unwrap()], &[("HK_INPUT_DIR", &input), ("HK_WORK_DIR", &swork)]),
        };
        phases.push(("extract+split", tp.elapsed().as_secs_f64()));
        tp = std::time::Instant::now();
        let profile = crate::kernel::parse_profile(&slog).unwrap_or_else(|| panic!("no profile: {slog}"));
        std::fs::write(ws.split_dir().join("profile.json"), profile.to_string()).unwrap();
        let split: crate::kernel::Split = serde_json::from_slice(&std::fs::read(swork.join("hk_split.json")).unwrap()).unwrap();
        let sample = ws.sample_dir();
        std::fs::write(sample.join("hk.py"), crate::kernel::KIT_SRC).unwrap();
        std::fs::write(sample.join("hk_config.json"), crate::kernel::local_config_json(&comp, &split)).unwrap();
        std::fs::write(sample.join("run_local.py"), crate::kernel::RUN_LOCAL).unwrap();
        std::fs::copy(swork.join("hk_sample_train.csv"), sample.join("train.csv")).unwrap();
        std::fs::copy(swork.join("hk_sample_test.csv"), sample.join("test.csv")).unwrap();
        if let Some(c) = &remote {
            remote_put(c, &[&sample]).await;
        }
        // The experimenter.
        let mut s = spec(d.path());
        s.role = "experimenter".into();
        s.model = std::env::var("HK_AB_MODEL").unwrap_or_else(|_| "haiku".into());
        s.effort = std::env::var("HK_AB_EFFORT").unwrap_or_else(|_| "low".into());
        s.tools = vec!["Bash".into(), "Read".into(), "Write".into(), "Edit".into(), "Glob".into(), "Grep".into()];
        s.max_turns = 150;
        s.timeout = Duration::from_secs(40 * 60);
        s.cwd = ws.work_dir();
        s.writable = vec![ws.work_dir()];
        s.hook_exe = test_hk_exe();
        s.system_prompt = crate::context::system_prompt(&ws, &comp, "experimenter");
        // Wave 2 (T1) took the dictionary out of the experimenter's prompt; arms B and D still
        // measure it there, so the bench adds it back.
        if show_dict {
            s.system_prompt.push_str(&format!("\n\n{}", crate::context::dictionary_lines(&ws).trim_end()));
        }
        s.prompt = "BRIEF (e001)\nIdea to test: the strongest model you can build for this competition in one experiment (features and model of your choice).\n\nDeliverable: write `e001/solution.py` (relative to your cwd) defining `fit(train, unlabeled)` → model and `predict(model, features)` → predictions, using `import hk` for columns, folds, metric and seeding.\nCheck it locally with `python3 _sample/run_local.py e001/solution.py` (small labelled sample, no holdout); compare ideas with cross-validation on `_sample/train.csv` if useful. Keep every local run under 2 minutes.\nThere is no experiment_submit in this run: when the solution runs cleanly, reply DONE with your CV estimate, the features you used and why, and any column you chose not to use and why.".into();
        let (o, b) = bench_sessions(&mut s, "A previous session stopped at its context limit. Your files are on disk: continue from them.").await;
        phases.push(("agent", tp.elapsed().as_secs_f64()));
        tp = std::time::Instant::now();
        // Grading: the real score cell (full mode, this arm's contract) and the hidden test labels.
        let sol = match &remote {
            Some(c) => remote_get(c, &ws.work_dir().join("e001/solution.py")).await.map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default(),
            None => std::fs::read_to_string(ws.work_dir().join("e001/solution.py")).unwrap_or_default(),
        };
        let gwork = d.path().join("gradework");
        std::fs::create_dir_all(&gwork).unwrap();
        let ks = d.path().join("grade.py");
        std::fs::write(&ks, crate::kernel::assemble_experiment(&comp, &split, "e001", crate::kernel::Mode::Full, &sol).unwrap()).unwrap();
        let glog = match &remote {
            Some(c) => {
                let l = remote_script(c, &ks, &[("HK_INPUT_DIR", &input), ("HK_WORK_DIR", &gwork)], Duration::from_secs(1800)).await;
                if let Some(b) = remote_get(c, &gwork.join("submission.csv")).await {
                    std::fs::write(gwork.join("submission.csv"), b).unwrap();
                }
                l
            }
            None => py(&[ks.to_str().unwrap()], &[("HK_INPUT_DIR", &input), ("HK_WORK_DIR", &gwork)]),
        };
        let r = crate::kernel::parse_result(&glog);
        let mut test_score: Option<f64> = None;
        if let Ok(sub) = std::fs::read_to_string(gwork.join("submission.csv")) {
            let labels = std::fs::read_to_string(hidden.join("labels.csv")).unwrap();
            let lab: HashMap<String, f64> = labels.lines().skip(1).filter_map(|l| l.split_once(',')).map(|(a, b)| (a.to_string(), b.parse().unwrap_or(f64::NAN))).collect();
            let mut y = vec![];
            let mut p = vec![];
            for l in sub.lines().skip(1) {
                if let Some((id, v)) = l.split_once(',') {
                    if let (Some(t), Ok(v)) = (lab.get(id), v.parse::<f64>()) {
                        y.push(*t);
                        p.push(v);
                    }
                }
            }
            if y.len() == lab.len() {
                test_score = Some(if regression { rmse(&y, &p) } else { auc(&y.iter().map(|v| *v as u8).collect::<Vec<_>>(), &p) });
            }
        }
        phases.push(("grade", tp.elapsed().as_secs_f64()));
        let names_leak: Vec<&String> = leak.iter().filter(|c| sol.contains(c.as_str())).collect();
        let mut summary = json!({
            "task": format!("schema_{task}"), "arm": arm, "engine": engine_arm(), "mode": "normal", "subtype": o.subtype,
            "test_score": test_score, "holdout_score": r.as_ref().and_then(|r| r.holdout_score), "grade_ok": r.as_ref().map(|r| r.ok), "grade_error": r.as_ref().and_then(|r| r.error.clone()),
            "solution_names_leak": names_leak, "extracted_exclusions": extracted, "questions": questions.iter().map(|q| q.coverage.clone()).collect::<Vec<_>>(),
            "exclusions_applied": comp.exclude_features.iter().map(|e| format!("{} ({})", e.column, e.tag)).collect::<Vec<_>>(), "dictionary_entries": dict_n, "extract_notes": notes,
            "kickoff_extra": {"secs": kick_secs, "extractor_out_tokens": ex_usage.output_tokens, "extractor_in_tokens": ex_usage.input_tokens + ex_usage.cache_read_tokens + ex_usage.cache_creation_tokens},
            "system_prompt_chars": s.system_prompt.len(), "result": o.result_text,
            "phase_secs": phases.iter().map(|(k, v)| json!([k, (v * 10.0).round() / 10.0])).collect::<Vec<_>>(), "grade_log_tail": crate::exec::cap_text(&glog, 1500, None),
        });
        merge(&mut summary, &b);
        report(&summary);
    }

    /// Live: the real extractor on a real competition's saved pages (`HK_EX_PAGES` = a folder of
    /// `<page>.txt`), optionally checked against `HK_EX_FACTS` (a kickoff facts.json with a probe).
    /// Prints the dictionary, exclusions and notes for grading by hand. Writes nothing there.
    #[tokio::test]
    #[ignore]
    async fn live_extract_real() {
        let dir = PathBuf::from(std::env::var("HK_EX_PAGES").unwrap());
        let mut pages: Vec<(String, String)> = std::fs::read_dir(&dir).unwrap().flatten().filter(|e| e.path().extension().map(|x| x == "txt").unwrap_or(false))
            .map(|e| (e.path().file_stem().unwrap().to_string_lossy().into_owned(), std::fs::read_to_string(e.path()).unwrap_or_default())).collect();
        pages.sort();
        let d = tempfile::tempdir().unwrap();
        let ws = crate::paths::Ws { slug: "ex".into(), root: d.path().join("ws") };
        std::fs::create_dir_all(crate::kickoff::dir(&ws)).unwrap();
        let wanted: Vec<&(String, String)> = pages.iter().filter(|(n, _)| ["eval", "rule", "overview", "description", "timeline", "code", "data"].iter().any(|k| n.to_lowercase().contains(k))).collect();
        let mut prompt = String::from("Extract the facts from these competition pages. Reply with the JSON object only.\n\n");
        for (n, t) in wanted.iter().take(6) {
            prompt.push_str(&format!("=== PAGE: {n} ===\n{}\n\n", crate::kjobs::bound_text(t, 60_000)));
        }
        let (ex, u) = crate::kickoff::ask_json(&ws, "extractor", crate::onboard::EXTRACTOR_SYSTEM, &prompt).await.unwrap();
        let mut facts = crate::onboard::Facts::default();
        let notes = ex.as_ref().map(|v| crate::onboard::apply_extraction(&mut facts, v, &pages)).unwrap_or_default();
        if let Some(p) = std::env::var("HK_EX_FACTS").ok().filter(|p| !p.is_empty()) {
            let real: crate::onboard::Facts = serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap();
            for k in ["id_col", "target_cols"] {
                if let Some(f) = real.get(k) {
                    facts.set(k, f.clone());
                }
            }
            if let Some(pr) = &real.probe {
                crate::onboard::check_columns(&mut facts, pr);
            }
        }
        let raw_cols = ex.as_ref().and_then(|v| v.get("columns")).and_then(|c| c.as_array()).map(|a| a.len()).unwrap_or(0);
        eprintln!("EXTRACT {}", serde_json::to_string_pretty(&json!({
            "pages": pages.iter().map(|(n, t)| format!("{n} ({} chars)", t.len())).collect::<Vec<_>>(),
            "raw_columns": raw_cols, "raw_exclusions": ex.as_ref().and_then(|v| v.get("exclusions")).cloned(),
            "dictionary": facts.get("data_dictionary").map(|f| f.value.clone()), "exclusions": facts.get("exclude_features").map(|f| f.value.clone()),
            "metric": facts.get("metric").map(|f| f.value.clone()), "notes": notes, "tokens_in": u.input_tokens + u.cache_read_tokens + u.cache_creation_tokens, "tokens_out": u.output_tokens,
        })).unwrap());
    }

    #[tokio::test]
    #[ignore]
    async fn live_long_ab() {
        let mode = std::env::var("HK_AB_MODE").unwrap_or_else(|_| "normal".into());
        let home = crate::paths::hk_home();
        std::fs::create_dir_all(&home).unwrap();
        set_arm("strategist", &mode);
        live_caps();
        let d = tempfile::tempdir().unwrap();
        let ws = crate::paths::Ws { slug: "ab".into(), root: d.path().join("ws") };
        for x in [ws.split_dir(), ws.work_dir(), ws.cards_dir()] {
            std::fs::create_dir_all(x).unwrap();
        }
        let comp = crate::model::Comp { slug: "ab".into(), competition: "ab-test".into(), metric: "auc".into(), approved: true, ..crate::model::Comp::default() };
        crate::store::save_json(&ws.comp_json(), &comp).unwrap();
        let n_runs: usize = std::env::var("HK_AB_RUNS").ok().and_then(|v| v.parse().ok()).unwrap_or(60);
        let truth = make_long_task(&ws.work_dir(), n_runs);
        let ctx = Arc::new(ServerCtx::new(ws.clone(), comp, "strategist", ""));
        let socket = d.path().join("hk.sock");
        let h = crate::server::serve(socket.clone(), ctx.clone()).await.unwrap();
        let _g = crate::server::ServeGuard::new(&h, &socket);
        let mut s = spec(d.path());
        s.role = "strategist".into();
        s.model = std::env::var("HK_AB_MODEL").unwrap_or_else(|_| "haiku".into());
        s.effort = std::env::var("HK_AB_EFFORT").unwrap_or_else(|_| "low".into());
        s.tools = vec!["Read".into(), "Glob".into(), "Grep".into(), "Write".into(), "Edit".into()];
        // The role's full hk tool list, as in production (the claude engine's MCP server always
        // lists all of them, and every arm gets the same tools).
        s.mcp_tools = crate::server::tool_defs("strategist").iter().filter_map(|d| d["name"].as_str().map(str::to_string)).collect();
        s.max_turns = 2000;
        s.timeout = Duration::from_secs(4 * 3600);
        s.cwd = ws.work_dir();
        s.writable = vec![ws.work_dir()];
        s.socket = socket.clone();
        s.hook_exe = test_hk_exe();
        s.system_prompt = "You are a careful ML engineer auditing experiment runs. Work only from the files: never guess a number. Be thorough and terse.".into();
        s.prompt = format!(
            "In runs/ there are {n_runs} runs (runs/run_000 .. runs/run_{last:03}), each with config.json (its family), metrics.log and notes.txt. \
1) Call goal_show once. \
2) For every run, find its family and its FINAL val_auc (the last val_auc in metrics.log). A run whose log ends in a Python traceback crashed: record its exception class (e.g. ValueError). A run whose final val_auc is nan is a nan run. Ignore numbers in notes.txt. \
For EACH run, write runs/<run>/summary.json: {{\"family\": ..., \"status\": \"ok\"|\"crashed\"|\"nan\", \"final_val_auc\": number or null}} (Write, one file per run). \
3) Among runs that neither crashed nor ended in nan, find the best (highest final val_auc) run per family and overall. \
4) src/aggregate.py should print the best run overall for `python3 src/aggregate.py runs`; fix its bugs with Edit (it must skip nan and pick the highest). \
5) Write report.json: {{\"best_per_family\": {{family: run}}, \"crashed\": {{run: exception_class}}, \"nan_runs\": [runs], \"best_overall\": run}}. \
6) Reply DONE.",
            last = n_runs - 1
        );
        let (o, b) = bench_sessions(&mut s, "A previous session on this task stopped at its context limit. Whatever it wrote is on disk (it may be nothing yet): check which summary.json files exist (Glob/Grep), do the runs that have none, then the remaining steps.").await;
        let (ok, n, miss) = grade(&ws.work_dir(), &truth);
        let summaries = grade_summaries(&ws.work_dir(), n_runs, &truth);
        let mut summary = json!({"task": "long_audit", "engine": engine_arm(), "mode": mode, "subtype": o.subtype, "grade": format!("{ok}/{n}"), "summaries_correct": format!("{summaries}/{n_runs}"), "misses": miss, "result": o.result_text});
        merge(&mut summary, &b);
        report(&summary);
        let _ = std::fs::remove_file(home.join("engine.json"));
        let _ = std::fs::remove_file(home.join("usage.json"));
    }
}

