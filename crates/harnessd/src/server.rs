//! Tool server: answers worker tool calls over a Unix socket, authorized by role. OWNER: worker agent D.

use crate::model::{Comp, LedgerRow};
use crate::paths::Ws;
use crate::{context, lint, store};
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};

pub struct ServerCtx {
    pub ws: Ws,
    pub comp: Comp,
    pub role: String,
    pub exp: String,
    /// Set by a successful `experiment_submit`: the worker's notes.
    pub submitted: Mutex<Option<String>>,
    /// Set by `verdict_submit` (auditor).
    pub verdict: Mutex<Option<crate::model::Verdict>>,
    /// Set by `plan_diff_propose` (strategist); the caller opens the gate.
    pub plan_diff: Mutex<Option<crate::model::PlanDiff>>,
    /// Ids of ideas accepted through `idea_propose` during this worker's run.
    pub proposed: Mutex<Vec<String>>,
}

impl ServerCtx {
    pub fn new(ws: Ws, comp: Comp, role: &str, exp: &str) -> Self {
        ServerCtx {
            ws,
            comp,
            role: role.into(),
            exp: exp.into(),
            submitted: Mutex::new(None),
            verdict: Mutex::new(None),
            plan_diff: Mutex::new(None),
            proposed: Mutex::new(vec![]),
        }
    }
}

const MAX_REQUEST_BYTES: u64 = 1 << 20;
const MAX_NOTES_CHARS: usize = 2000;
const MAX_CARD_BYTES: usize = 4096;

/// Tools listed to MCP for a role.
fn listed_tools(role: &str) -> &'static [&'static str] {
    match role {
        "experimenter" => &["goal_show", "plan_show", "ledger_query", "result_card", "experiment_submit"],
        "strategist" => &[
            "goal_show",
            "plan_show",
            "ledger_query",
            "result_card",
            "ideas_list",
            "tombstones_list",
            "profile_show",
            "idea_propose",
            "plan_diff_propose",
            "kaggle_read",
        ],
        "auditor" => &["goal_show", "plan_show", "ledger_query", "result_card", "ideas_list", "tombstones_list", "verdict_submit"],
        _ => &[],
    }
}

/// Internal tools (hooks) allowed for every role but not listed.
const INTERNAL_TOOLS: &[&str] = &["goal_line", "goal_block"];

fn authorized(role: &str, tool: &str) -> bool {
    INTERNAL_TOOLS.contains(&tool) || listed_tools(role).contains(&tool)
}

fn all_defs() -> Vec<Value> {
    vec![
        json!({
            "name": "goal_show",
            "description": "Show the competition goal: objective, current champion, frontier, gap and phase.",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false}
        }),
        json!({
            "name": "plan_show",
            "description": "Show the live plan: current bet, champion family, kill criterion.",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false}
        }),
        json!({
            "name": "ledger_query",
            "description": "List past experiments, newest first: status, holdout score, idea, notes.",
            "inputSchema": {"type": "object", "properties": {
                "limit": {"type": "integer", "minimum": 1, "maximum": 50, "default": 10, "description": "Rows to return (max 50)."},
                "offset": {"type": "integer", "minimum": 0, "default": 0, "description": "Rows to skip."},
                "status": {"type": "string", "description": "Only rows with this status, e.g. scored, lint_failed, run_failed."}
            }, "additionalProperties": false}
        }),
        json!({
            "name": "result_card",
            "description": "Full result card of one finished experiment (metrics, diagnostics).",
            "inputSchema": {"type": "object", "properties": {
                "exp": {"type": "string", "pattern": "^e\\d{4}$", "description": "Experiment id, e.g. e0007."}
            }, "required": ["exp"], "additionalProperties": false}
        }),
        json!({
            "name": "experiment_submit",
            "description": "Submit your finished solution.py for this experiment. The harness lints it, then runs a smoke kernel and the full run. Returns lint problems to fix if rejected.",
            "inputSchema": {"type": "object", "properties": {
                "notes": {"type": "string", "maxLength": 2000, "description": "Your observations, surprises and what you would try next."}
            }, "required": ["notes"], "additionalProperties": false}
        }),
        json!({
            "name": "ideas_list",
            "description": "List ideas in the queue (one line each: id, source, priority, status, family, text).",
            "inputSchema": {"type": "object", "properties": {
                "status": {"type": "string", "enum": ["queued", "running", "done", "rejected", "all"], "default": "queued", "description": "Which ideas to list."},
                "limit": {"type": "integer", "minimum": 1, "maximum": 50, "default": 20, "description": "Rows to return (max 50)."}
            }, "additionalProperties": false}
        }),
        json!({
            "name": "tombstones_list",
            "description": "List tombstones: claims that were falsified, with the reason and evidence. Proposals matching one are refused.",
            "inputSchema": {"type": "object", "properties": {
                "limit": {"type": "integer", "minimum": 1, "maximum": 50, "default": 20, "description": "Rows to return (max 50)."}
            }, "additionalProperties": false}
        }),
        json!({
            "name": "profile_show",
            "description": "Show the data profile of the competition (columns, types, missingness, target balance; no holdout information).",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false}
        }),
        json!({
            "name": "idea_propose",
            "description": "Propose 1-8 experiment ideas. The harness refuses ideas that match a tombstone or an existing idea (and shows the evidence), and ideas without a mechanism and a pre-registered test.",
            "inputSchema": {"type": "object", "properties": {
                "ideas": {"type": "array", "minItems": 1, "maxItems": 8, "items": idea_draft_schema()}
            }, "required": ["ideas"], "additionalProperties": false}
        }),
        json!({
            "name": "plan_diff_propose",
            "description": "Propose a replacement for the live plan. The harness opens a plan_diff gate that applies after a 6 h veto window unless the user rejects it. A later call in the same run replaces this one.",
            "inputSchema": {"type": "object", "properties": {
                "bet": {"type": "string", "minLength": 20, "description": "The bet: what we are trying and why it should close the gap."},
                "champion_family": {"type": "string", "description": "Model family of the current champion."},
                "kill_criterion": {"type": "string", "description": "When to abandon the bet; must contain a number or a date."},
                "review_at": {"type": "string", "description": "Optional review date, e.g. 2026-12-01."},
                "rationale": {"type": "string", "description": "Why change the plan now."},
                "expected_gain": {"type": "string", "description": "Expected gain and how it will be measured."},
                "evidence": {"type": "array", "minItems": 1, "items": {"type": "string"}, "description": "Experiment ids, result facts or source references."}
            }, "required": ["bet", "champion_family", "kill_criterion", "rationale", "expected_gain", "evidence"], "additionalProperties": false}
        }),
        json!({
            "name": "verdict_submit",
            "description": "Submit the audit verdict for this experiment, in the fixed schema. The harness applies it (tombstone, extracted ideas, unbanking on fail or confirmed leakage).",
            "inputSchema": {"type": "object", "properties": {
                "verdict": {"type": "string", "enum": ["pass", "flag", "fail"]},
                "leakage": {"type": "string", "enum": ["none", "suspected", "confirmed"]},
                "claims_ok": {"type": "boolean", "description": "Do the worker's claims match the harness evidence?"},
                "notes": {"type": "string", "maxLength": 2000, "description": "Findings with evidence."},
                "tombstone": {"type": "object", "properties": {
                    "claim": {"type": "string"}, "reason": {"type": "string"}
                }, "required": ["claim", "reason"], "additionalProperties": false, "description": "A falsified claim, only with evidence."},
                "ideas": {"type": "array", "maxItems": 5, "items": idea_draft_schema()}
            }, "required": ["verdict", "leakage", "claims_ok", "notes"], "additionalProperties": false}
        }),
        json!({
            "name": "kaggle_read",
            "description": "Read-only Kaggle access for this competition. kind: topics (discussion list), topic (one discussion with comments), pages (rules/description pages), leaderboard (top teams), kernels (public notebooks), kernel (a notebook's code), search (Kaggle-wide discussion/notebook search). Results are cached for 10 minutes.",
            "inputSchema": {"type": "object", "properties": {
                "kind": {"type": "string", "enum": ["topics", "topic", "pages", "leaderboard", "kernels", "kernel", "search"]},
                "sort": {"type": "string", "description": "topics: hot|recent|top. kernels: voteCount|dateRun|scoreDescending."},
                "page": {"type": "integer", "minimum": 1, "default": 1, "description": "topics, kernels: page number."},
                "id": {"type": "integer", "minimum": 1, "description": "topic: discussion topic id."},
                "name": {"type": "string", "description": "pages: page name, e.g. rules. Omit to list the page names."},
                "n": {"type": "integer", "minimum": 1, "maximum": 50, "default": 10, "description": "leaderboard: number of teams."},
                "ref": {"type": "string", "description": "kernel: notebook ref owner/slug."},
                "query": {"type": "string", "maxLength": 200, "description": "search: terms."},
                "type": {"type": "string", "enum": ["discussion", "notebook"], "default": "discussion", "description": "search: what to search."}
            }, "required": ["kind"], "additionalProperties": false}
        }),
    ]
}

fn idea_draft_schema() -> Value {
    json!({"type": "object", "properties": {
        "text": {"type": "string", "description": "The idea in one or two sentences."},
        "mechanism": {"type": "string", "description": "Why it should work on this data."},
        "test": {"type": "string", "description": "Pre-registered test: which result confirms or refutes it."},
        "family": {"type": "string", "description": "Model/approach family."},
        "parent": {"type": "string", "pattern": "^e\\d{4}$", "description": "Experiment to build on."},
        "priority": {"type": "integer", "minimum": 1, "maximum": 5, "description": "1 highest, default 3."},
        "refs": {"type": "array", "items": {"type": "string"}, "description": "Papers, writeups, experiment ids."}
    }, "required": ["text", "mechanism", "test"], "additionalProperties": false})
}

/// MCP tool definitions (name, description, inputSchema) for a role.
pub fn tool_defs(role: &str) -> Vec<Value> {
    let allowed = listed_tools(role);
    all_defs()
        .into_iter()
        .filter(|d| d["name"].as_str().map_or(false, |n| allowed.contains(&n)))
        .collect()
}

/// Bind `socket` and serve until the returned handle is aborted.
pub async fn serve(socket: PathBuf, ctx: Arc<ServerCtx>) -> Result<tokio::task::JoinHandle<()>> {
    if let Some(dir) = socket.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    }
    let _ = std::fs::remove_file(&socket);
    let listener = UnixListener::bind(&socket).with_context(|| format!("bind {}", socket.display()))?;
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((stream, _)) => {
                    let ctx = ctx.clone();
                    tokio::spawn(async move {
                        let _ = handle_conn(stream, ctx).await;
                    });
                }
                Err(e) => {
                    eprintln!("hk server: accept failed: {e}");
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                }
            }
        }
    }))
}

async fn handle_conn(stream: UnixStream, ctx: Arc<ServerCtx>) -> Result<()> {
    let (rd, mut wr) = stream.into_split();
    let mut line = String::new();
    let mut rd = BufReader::new(rd.take(MAX_REQUEST_BYTES));
    let read = tokio::time::timeout(std::time::Duration::from_secs(30), rd.read_line(&mut line)).await;
    let resp = match read {
        Ok(Ok(n)) if n > 0 => match serde_json::from_str::<Value>(line.trim()) {
            Ok(req) => {
                let tool = req.get("tool").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let args = req.get("args").cloned().unwrap_or_else(|| json!({}));
                // Run in its own task so a panic in a handler becomes an error reply.
                let c = ctx.clone();
                let (ok, text) = dispatch_async(c, tool, args).await;
                json!({"ok": ok, "text": text})
            }
            Err(e) => json!({"ok": false, "text": format!("bad request: invalid JSON ({e})")}),
        },
        _ => json!({"ok": false, "text": "bad request: no request line received"}),
    };
    let mut out = resp.to_string();
    out.push('\n');
    wr.write_all(out.as_bytes()).await?;
    wr.shutdown().await.ok();
    Ok(())
}

/// Unknown tool or wrong role.
fn precheck(ctx: &ServerCtx, tool: &str) -> Option<(bool, String)> {
    if !all_defs().iter().any(|d| d["name"] == tool) && !INTERNAL_TOOLS.contains(&tool) {
        return Some((false, format!("unknown tool '{tool}'")));
    }
    if !authorized(&ctx.role, tool) {
        return Some((false, format!("tool '{tool}' is not available to role '{}'", ctx.role)));
    }
    None
}

/// Async entry used by the socket server: `kaggle_read` runs on the runtime, everything else in
/// a blocking task. A panic in either becomes an error reply.
pub async fn dispatch_async(ctx: Arc<ServerCtx>, tool: String, args: Value) -> (bool, String) {
    if tool == "kaggle_read" {
        if let Some(r) = precheck(&ctx, &tool) {
            return r;
        }
        let joined = tokio::spawn(async move { kaggle_read(&ctx, &args).await }).await;
        return match joined {
            Ok(r) => r,
            Err(e) => (false, format!("internal error: handler panicked ({e})")),
        };
    }
    match tokio::task::spawn_blocking(move || dispatch(&ctx, &tool, &args)).await {
        Ok(r) => r,
        Err(e) => (false, format!("internal error: handler panicked ({e})")),
    }
}

/// Authorize and run one synchronous tool call. Never panics out: errors become ok=false.
/// (`kaggle_read` is async: use `dispatch_async`.)
pub fn dispatch(ctx: &ServerCtx, tool: &str, args: &Value) -> (bool, String) {
    if let Some(r) = precheck(ctx, tool) {
        return r;
    }
    if tool == "kaggle_read" {
        return (false, "kaggle_read is only available through the async server".into());
    }
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_tool(ctx, tool, args)));
    match r {
        Ok(Ok(t)) => t,
        Ok(Err(e)) => (false, format!("internal error: {e:#}")),
        Err(p) => {
            let msg = p
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| p.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "panic".into());
            (false, format!("internal error: {msg}"))
        }
    }
}

fn run_tool(ctx: &ServerCtx, tool: &str, args: &Value) -> Result<(bool, String)> {
    match tool {
        "goal_show" | "goal_block" => Ok((true, context::goal_block(&ctx.ws, &ctx.comp)?)),
        "goal_line" => Ok((true, context::goal_line(&ctx.ws, &ctx.comp)?)),
        "plan_show" => Ok((true, context::plan_text(&ctx.ws)?)),
        "ledger_query" => ledger_query(ctx, args),
        "result_card" => result_card(ctx, args),
        "experiment_submit" => experiment_submit(ctx, args),
        "ideas_list" => ideas_list(ctx, args),
        "tombstones_list" => tombstones_list(ctx, args),
        "profile_show" => profile_show(ctx),
        "idea_propose" => idea_propose(ctx, args),
        "plan_diff_propose" => plan_diff_propose(ctx, args),
        "verdict_submit" => verdict_submit(ctx, args),
        _ => bail!("unhandled tool {tool}"),
    }
}

fn trunc(s: &str, max: usize) -> String {
    let flat: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        return flat;
    }
    let mut t: String = flat.chars().take(max.saturating_sub(1)).collect();
    t.push('…');
    t
}

fn int_arg(args: &Value, key: &str, default: i64) -> Result<i64> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => v.as_i64().ok_or_else(|| anyhow!("'{key}' must be an integer")),
    }
}

fn ledger_query(ctx: &ServerCtx, args: &Value) -> Result<(bool, String)> {
    let limit = int_arg(args, "limit", 10)?;
    let offset = int_arg(args, "offset", 0)?;
    if limit < 1 || offset < 0 {
        return Ok((false, "limit must be >= 1 and offset >= 0".into()));
    }
    let limit = limit.min(50) as usize;
    let offset = offset as usize;
    let status = args.get("status").and_then(|v| v.as_str()).filter(|s| !s.is_empty());

    let mut rows: Vec<LedgerRow> = store::read_jsonl(&ctx.ws.ledger())?;
    if let Some(st) = status {
        rows.retain(|r| {
            serde_json::to_value(r.status).ok().and_then(|v| v.as_str().map(|s| s == st)).unwrap_or(false)
        });
    }
    rows.reverse();
    let total = rows.len();
    if total == 0 {
        return Ok((true, "ledger: no experiments".to_string() + if status.is_some() { " with that status" } else { "" }));
    }
    if offset >= total {
        return Ok((true, format!("ledger: offset {offset} is past the end ({total} rows)")));
    }
    let page: Vec<&LedgerRow> = rows.iter().skip(offset).take(limit).collect();
    let mut out = format!("ledger: showing {}-{} of {}, newest first\n", offset + 1, offset + page.len(), total);
    for r in page {
        let st = serde_json::to_value(r.status).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default();
        let ho = r.holdout.map_or("-".to_string(), |h| format!("{h:.4}"));
        let mut flags = vec![];
        if r.champion {
            flags.push("champion");
        }
        if r.banked {
            flags.push("banked");
        }
        let flags = if flags.is_empty() { "-".to_string() } else { flags.join(",") };
        out.push_str(&format!(
            "{} | {} | holdout {} | {} | idea: {} | notes: {}\n",
            r.exp,
            st,
            ho,
            flags,
            trunc(&r.idea, 80),
            trunc(&r.notes, 120)
        ));
    }
    Ok((true, out.trim_end().to_string()))
}

fn valid_exp_id(s: &str) -> bool {
    s.len() == 5 && s.starts_with('e') && s[1..].bytes().all(|b| b.is_ascii_digit())
}

fn result_card(ctx: &ServerCtx, args: &Value) -> Result<(bool, String)> {
    let exp = args.get("exp").and_then(|v| v.as_str()).unwrap_or("");
    if !valid_exp_id(exp) {
        return Ok((false, "invalid exp id: expected the form e0007".into()));
    }
    let path = ctx.ws.cards_dir().join(format!("{exp}.json"));
    if !path.exists() {
        return Ok((false, format!("no result card for {exp} (not finished or unknown)")));
    }
    let v: Value = store::load_json(&path)?;
    let mut s = serde_json::to_string(&v)?;
    if s.len() > MAX_CARD_BYTES {
        let mut cut = MAX_CARD_BYTES;
        while !s.is_char_boundary(cut) {
            cut -= 1;
        }
        s.truncate(cut);
        s.push_str(" …[truncated]");
    }
    Ok((true, s))
}

fn experiment_submit(ctx: &ServerCtx, args: &Value) -> Result<(bool, String)> {
    let notes = match args.get("notes").and_then(|v| v.as_str()) {
        Some(n) => n,
        None => return Ok((false, "missing required argument 'notes' (string)".into())),
    };
    let notes: String = notes.chars().take(MAX_NOTES_CHARS).collect();
    if !valid_exp_id(&ctx.exp) {
        return Ok((false, "no experiment is active for this worker".into()));
    }
    let report = lint::lint_solution(&ctx.ws.exp_dir(&ctx.exp).join("solution.py"));
    if !report.ok {
        let mut out = String::from("rejected: fix these problems and call experiment_submit again:");
        for p in &report.problems {
            out.push_str("\n- ");
            out.push_str(&trunc(p, 300));
        }
        return Ok((false, out));
    }
    *ctx.submitted.lock().unwrap_or_else(|e| e.into_inner()) = Some(notes);
    Ok((true, "accepted: the harness will run a smoke kernel, then the full run. You can stop now.".into()))
}

// ---------------------------------------------------------------------------------------------
// S2 tools
// ---------------------------------------------------------------------------------------------

fn enum_str<T: serde::Serialize>(v: &T) -> String {
    serde_json::to_value(v).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default()
}

fn ideas_list(ctx: &ServerCtx, args: &Value) -> Result<(bool, String)> {
    let status = args.get("status").and_then(|v| v.as_str()).unwrap_or("queued");
    if !["queued", "running", "done", "rejected", "all"].contains(&status) {
        return Ok((false, "'status' must be one of queued, running, done, rejected, all".into()));
    }
    let limit = int_arg(args, "limit", 20)?;
    if limit < 1 {
        return Ok((false, "limit must be >= 1".into()));
    }
    let limit = limit.min(50) as usize;
    let mut ideas = crate::ideas::list(&ctx.ws)?;
    if status != "all" {
        ideas.retain(|i| enum_str(&i.status) == status);
    }
    let total = ideas.len();
    if total == 0 {
        return Ok((true, format!("ideas: none with status {status}")));
    }
    if status == "queued" {
        ideas.sort_by(|a, b| a.draft.priority.unwrap_or(3).cmp(&b.draft.priority.unwrap_or(3)).then(a.ts.cmp(&b.ts)));
    } else {
        ideas.reverse();
    }
    let mut out = format!("ideas ({status}): showing {} of {total}\n", total.min(limit));
    for i in ideas.iter().take(limit) {
        let mut extra = String::new();
        if let Some(e) = &i.exp {
            extra.push_str(&format!(" | exp {e}"));
        }
        if let Some(r) = i.reason.as_deref().filter(|r| !r.is_empty()) {
            extra.push_str(&format!(" | reason: {}", trunc(r, 80)));
        }
        out.push_str(&format!(
            "{} | {} | p{} | {} | {} | {}{}\n",
            i.id,
            enum_str(&i.source),
            i.draft.priority.unwrap_or(3),
            enum_str(&i.status),
            i.draft.family.as_deref().unwrap_or("-"),
            trunc(&i.draft.text, 100),
            extra
        ));
    }
    Ok((true, out.trim_end().to_string()))
}

fn tombstones_list(ctx: &ServerCtx, args: &Value) -> Result<(bool, String)> {
    let limit = int_arg(args, "limit", 20)?;
    if limit < 1 {
        return Ok((false, "limit must be >= 1".into()));
    }
    let limit = limit.min(50) as usize;
    let mut ts = crate::ideas::tombstones(&ctx.ws)?;
    if ts.is_empty() {
        return Ok((true, "tombstones: none".into()));
    }
    ts.reverse();
    let mut out = format!("tombstones: showing {} of {}, newest first\n", ts.len().min(limit), ts.len());
    for t in ts.iter().take(limit) {
        out.push_str(&format!(
            "{} | claim: {} | reason: {} | evidence: {}\n",
            t.id,
            trunc(&t.claim, 100),
            trunc(&t.reason, 160),
            if t.evidence.is_empty() { "-".to_string() } else { t.evidence.iter().map(|e| trunc(e, 40)).collect::<Vec<_>>().join(", ") }
        ));
    }
    Ok((true, out.trim_end().to_string()))
}

const MAX_PROFILE_BYTES: usize = 4096;

fn profile_show(ctx: &ServerCtx) -> Result<(bool, String)> {
    let path = ctx.ws.split_dir().join("profile.json");
    if !path.exists() {
        return Ok((false, "no data profile yet (it is written when the split is made)".into()));
    }
    let v: Value = store::load_json(&path)?;
    let mut s = serde_json::to_string(&v)?;
    if s.len() > MAX_PROFILE_BYTES {
        let mut cut = MAX_PROFILE_BYTES;
        while !s.is_char_boundary(cut) {
            cut -= 1;
        }
        s.truncate(cut);
        s.push_str(" …[truncated]");
    }
    Ok((true, s))
}

fn parse_drafts(args: &Value, key: &str, min: usize, max: usize) -> std::result::Result<Vec<crate::model::IdeaDraft>, String> {
    let arr = match args.get(key) {
        None | Some(Value::Null) if min == 0 => return Ok(vec![]),
        Some(Value::Array(a)) => a,
        _ => return Err(format!("'{key}' must be an array of idea objects")),
    };
    if arr.len() < min || arr.len() > max {
        return Err(format!("'{key}' must have {min}..={max} items, got {}", arr.len()));
    }
    let mut out = vec![];
    for (i, v) in arr.iter().enumerate() {
        let d: crate::model::IdeaDraft = serde_json::from_value(v.clone()).map_err(|e| format!("{key}[{i}]: {e}"))?;
        out.push(d);
    }
    Ok(out)
}

fn check_draft(ws: &Ws, d: &crate::model::IdeaDraft) -> std::result::Result<(), String> {
    if d.text.trim().is_empty() {
        return Err("'text' is empty".into());
    }
    if d.text.chars().count() > 1000 || d.mechanism.chars().count() > 2000 || d.test.chars().count() > 2000 {
        return Err("text/mechanism/test too long (1000/2000/2000 chars)".into());
    }
    if let Some(p) = d.priority {
        if !(1..=5).contains(&p) {
            return Err("'priority' must be 1..=5".into());
        }
    }
    if let Some(parent) = d.parent.as_deref().filter(|p| !p.is_empty()) {
        if !valid_exp_id(parent) {
            return Err(format!("'parent' must look like e0007, got '{}'", trunc(parent, 40)));
        }
        if !ws.exp_dir(parent).join("solution.py").exists() {
            return Err(format!("parent {parent} has no solution.py"));
        }
    }
    Ok(())
}

fn idea_propose(ctx: &ServerCtx, args: &Value) -> Result<(bool, String)> {
    let drafts = match parse_drafts(args, "ideas", 1, 8) {
        Ok(d) => d,
        Err(e) => return Ok((false, e)),
    };
    let source = if ctx.role == "auditor" { crate::model::IdeaSource::Auditor } else { crate::model::IdeaSource::Strategist };
    let mut lines = vec![];
    let mut accepted = 0;
    for (n, mut d) in drafts.into_iter().enumerate() {
        if d.parent.as_deref() == Some("") {
            d.parent = None;
        }
        if let Err(e) = check_draft(&ctx.ws, &d) {
            lines.push(format!("idea {}: refused: {e}", n + 1));
            continue;
        }
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| crate::ideas::add(&ctx.ws, d, source)));
        match r {
            Ok(Ok(Ok(idea))) => {
                accepted += 1;
                ctx.proposed.lock().unwrap_or_else(|e| e.into_inner()).push(idea.id.clone());
                lines.push(format!("idea {}: accepted {}", n + 1, idea.id));
            }
            Ok(Ok(Err(rej))) => {
                let ev = if rej.evidence.is_empty() { "-".to_string() } else { rej.evidence.iter().map(|e| trunc(e, 120)).collect::<Vec<_>>().join("; ") };
                lines.push(format!("idea {}: refused: {} (evidence: {ev})", n + 1, trunc(&rej.reason, 300)));
            }
            Ok(Err(e)) => lines.push(format!("idea {}: error: {}", n + 1, trunc(&format!("{e:#}"), 200))),
            Err(_) => lines.push(format!("idea {}: error: idea queue unavailable", n + 1)),
        }
    }
    Ok((accepted > 0, lines.join("\n")))
}

fn req_str<'a>(args: &'a Value, key: &str) -> std::result::Result<&'a str, String> {
    match args.get(key) {
        Some(Value::String(s)) if !s.trim().is_empty() => Ok(s.trim()),
        Some(Value::String(_)) => Err(format!("'{key}' must not be empty")),
        _ => Err(format!("missing required argument '{key}' (string)")),
    }
}

fn plan_diff_propose(ctx: &ServerCtx, args: &Value) -> Result<(bool, String)> {
    fn inner(args: &Value) -> std::result::Result<crate::model::PlanDiff, String> {
        let bet = req_str(args, "bet")?;
        if bet.chars().count() < 20 {
            return Err("'bet' must be at least 20 characters: say what you will try and why".into());
        }
        let family = req_str(args, "champion_family")?;
        let kill = req_str(args, "kill_criterion")?;
        if !kill.bytes().any(|b| b.is_ascii_digit()) {
            return Err("'kill_criterion' must contain a number or a date (e.g. 'no gain >= 0.003 after 3 experiments')".into());
        }
        let rationale = req_str(args, "rationale")?;
        let gain = req_str(args, "expected_gain")?;
        let review_at = match args.get("review_at") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if s.trim().is_empty() => None,
            Some(Value::String(s)) if s.bytes().any(|b| b.is_ascii_digit()) => Some(s.trim().to_string()),
            _ => return Err("'review_at' must be a date such as 2026-12-01".into()),
        };
        let evidence: Vec<String> = match args.get("evidence") {
            Some(Value::Array(a)) => {
                let mut v = vec![];
                for e in a {
                    match e.as_str() {
                        Some(s) if !s.trim().is_empty() => v.push(s.trim().to_string()),
                        _ => return Err("'evidence' must be an array of non-empty strings".into()),
                    }
                }
                v
            }
            _ => return Err("missing required argument 'evidence' (array of strings)".into()),
        };
        if evidence.is_empty() {
            return Err("'evidence' needs at least one item (experiment ids, result facts, sources)".into());
        }
        let cap = |s: &str| s.chars().take(2000).collect::<String>();
        Ok(crate::model::PlanDiff {
            proposed: crate::model::Plan {
                bet: cap(bet),
                champion_family: cap(family),
                kill_criterion: cap(kill),
                review_at,
            },
            rationale: cap(rationale),
            expected_gain: cap(gain),
            evidence: evidence.iter().take(20).map(|e| cap(e)).collect(),
        })
    }
    match inner(args) {
        Ok(d) => {
            *ctx.plan_diff.lock().unwrap_or_else(|e| e.into_inner()) = Some(d);
            Ok((true, "recorded; the harness opens a plan_diff gate with a 6 h veto window".into()))
        }
        Err(e) => Ok((false, e)),
    }
}

fn verdict_submit(ctx: &ServerCtx, args: &Value) -> Result<(bool, String)> {
    if !valid_exp_id(&ctx.exp) {
        return Ok((false, "no experiment is being audited by this worker".into()));
    }
    fn inner(exp: &str, args: &Value) -> std::result::Result<crate::model::Verdict, String> {
        let verdict: crate::model::VerdictKind = match args.get("verdict") {
            Some(v) => serde_json::from_value(v.clone()).map_err(|_| "'verdict' must be one of pass, flag, fail".to_string())?,
            None => return Err("missing required argument 'verdict' (pass|flag|fail)".into()),
        };
        let leakage: crate::model::Leakage = match args.get("leakage") {
            Some(v) => serde_json::from_value(v.clone()).map_err(|_| "'leakage' must be one of none, suspected, confirmed".to_string())?,
            None => return Err("missing required argument 'leakage' (none|suspected|confirmed)".into()),
        };
        let claims_ok = match args.get("claims_ok") {
            Some(Value::Bool(b)) => *b,
            _ => return Err("missing required argument 'claims_ok' (boolean)".into()),
        };
        let notes = match args.get("notes") {
            Some(Value::String(s)) => s.chars().take(MAX_NOTES_CHARS).collect::<String>(),
            _ => return Err("missing required argument 'notes' (string)".into()),
        };
        let tombstone = match args.get("tombstone") {
            None | Some(Value::Null) => None,
            Some(v) => {
                let claim = req_str(v, "claim").map_err(|e| format!("tombstone: {e}"))?;
                let reason = req_str(v, "reason").map_err(|e| format!("tombstone: {e}"))?;
                Some(crate::model::TombstoneDraft { claim: claim.into(), reason: reason.into() })
            }
        };
        let ideas = parse_drafts(args, "ideas", 0, 5)?;
        Ok(crate::model::Verdict { exp: exp.into(), verdict, leakage, claims_ok, notes, tombstone, ideas })
    }
    match inner(&ctx.exp, args) {
        Ok(v) => {
            *ctx.verdict.lock().unwrap_or_else(|e| e.into_inner()) = Some(v);
            Ok((true, "recorded".into()))
        }
        Err(e) => Ok((false, e)),
    }
}

// ---------------------------------------------------------------------------------------------
// kaggle_read
// ---------------------------------------------------------------------------------------------

/// A validated `kaggle_read` request.
#[derive(Debug, Clone, PartialEq)]
pub enum KRead {
    Topics { sort: String, page: u32 },
    Topic { id: u64 },
    Pages { name: Option<String> },
    Leaderboard { n: usize },
    Kernels { sort: String, page: u32 },
    Kernel { kref: String },
    Search { query: String, doc_type: String },
}

pub fn parse_kaggle_read(args: &Value) -> std::result::Result<KRead, String> {
    let kind = args.get("kind").and_then(|v| v.as_str()).ok_or("missing required argument 'kind'")?;
    let page = match args.get("page") {
        None | Some(Value::Null) => 1,
        Some(v) => v.as_u64().filter(|p| (1..=1000).contains(p)).ok_or("'page' must be an integer >= 1")? as u32,
    };
    let opt_str = |k: &str| -> std::result::Result<Option<String>, String> {
        match args.get(k) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) if !s.trim().is_empty() => Ok(Some(s.trim().to_string())),
            Some(Value::String(_)) => Ok(None),
            _ => Err(format!("'{k}' must be a string")),
        }
    };
    match kind {
        "topics" => {
            let sort = opt_str("sort")?.unwrap_or_else(|| "hot".into());
            if !["hot", "recent", "top"].contains(&sort.as_str()) {
                return Err("'sort' for topics must be hot, recent or top".into());
            }
            Ok(KRead::Topics { sort, page })
        }
        "topic" => {
            let id = args.get("id").and_then(|v| v.as_u64()).filter(|i| *i > 0).ok_or("'id' (positive integer topic id) is required for kind=topic")?;
            Ok(KRead::Topic { id })
        }
        "pages" => {
            let name = opt_str("name")?;
            if let Some(n) = &name {
                if n.len() > 64 || !n.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b' ' | b'-' | b'_')) {
                    return Err("'name' must be a page name such as rules".into());
                }
            }
            Ok(KRead::Pages { name })
        }
        "leaderboard" => {
            let n = int_arg(args, "n", 10).map_err(|e| e.to_string())?;
            if n < 1 {
                return Err("'n' must be >= 1".into());
            }
            Ok(KRead::Leaderboard { n: n.min(50) as usize })
        }
        "kernels" => {
            let sort = opt_str("sort")?.unwrap_or_else(|| "voteCount".into());
            if !["voteCount", "dateRun", "scoreDescending"].contains(&sort.as_str()) {
                return Err("'sort' for kernels must be voteCount, dateRun or scoreDescending".into());
            }
            Ok(KRead::Kernels { sort, page })
        }
        "kernel" => {
            let kref = opt_str("ref")?.ok_or("'ref' (owner/slug) is required for kind=kernel")?;
            if !crate::kjobs::valid_kernel_ref(&kref) {
                return Err("'ref' must look like owner/slug".into());
            }
            Ok(KRead::Kernel { kref })
        }
        "search" => {
            let query = opt_str("query")?.ok_or("'query' is required for kind=search")?;
            if query.chars().count() > 200 || query.starts_with('-') {
                return Err("'query' must be at most 200 characters and not start with '-'".into());
            }
            let doc_type = opt_str("type")?.unwrap_or_else(|| "discussion".into());
            if !["discussion", "notebook"].contains(&doc_type.as_str()) {
                return Err("'type' must be discussion or notebook".into());
            }
            Ok(KRead::Search { query, doc_type })
        }
        other => Err(format!("unknown kind '{other}': use topics, topic, pages, leaderboard, kernels, kernel or search")),
    }
}

const KREAD_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(600);
const KREAD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(150);

type KCache = Mutex<std::collections::HashMap<String, (std::time::Instant, String)>>;

fn kread_cache() -> &'static KCache {
    static C: std::sync::OnceLock<KCache> = std::sync::OnceLock::new();
    C.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

fn kread_client() -> Arc<crate::kjobs::Kaggle> {
    static K: std::sync::OnceLock<Arc<crate::kjobs::Kaggle>> = std::sync::OnceLock::new();
    K.get_or_init(|| Arc::new(crate::kjobs::Kaggle::reader())).clone()
}

async fn kaggle_read(ctx: &ServerCtx, args: &Value) -> (bool, String) {
    let req = match parse_kaggle_read(args) {
        Ok(r) => r,
        Err(e) => return (false, e),
    };
    let comp = ctx.comp.competition.clone();
    let key = format!("{comp}|{req:?}");
    {
        let mut c = kread_cache().lock().unwrap_or_else(|e| e.into_inner());
        c.retain(|_, (t, _)| t.elapsed() < KREAD_CACHE_TTL);
        if let Some((_, text)) = c.get(&key) {
            return (true, text.clone());
        }
    }
    let k = kread_client();
    let fut = async {
        match &req {
            KRead::Topics { sort, page } => k.topics_list(&comp, sort, *page).await,
            KRead::Topic { id } => k.topic_show(&comp, *id).await,
            KRead::Pages { name } => k.pages(&comp, name.as_deref()).await,
            KRead::Leaderboard { n } => k.leaderboard(&comp, *n).await,
            KRead::Kernels { sort, page } => k.kernels_list(&comp, sort, *page).await,
            KRead::Kernel { kref } => k.kernel_pull_source(kref).await,
            KRead::Search { query, doc_type } => k.search(query, doc_type).await,
        }
    };
    match tokio::time::timeout(KREAD_TIMEOUT, fut).await {
        Ok(Ok(text)) => {
            let mut c = kread_cache().lock().unwrap_or_else(|e| e.into_inner());
            if c.len() >= 64 {
                c.clear();
            }
            c.insert(key, (std::time::Instant::now(), text.clone()));
            (true, text)
        }
        Ok(Err(e)) => (false, format!("kaggle_read failed: {}", trunc(&format!("{e:#}"), 500))),
        Err(_) => (false, "kaggle_read timed out; try again later".into()),
    }
}

/// Client side: one request/response over the socket. Returns (ok, text).
pub async fn call(socket: &std::path::Path, tool: &str, args: Value) -> Result<(bool, String)> {
    let mut s = UnixStream::connect(socket).await.with_context(|| format!("connect {}", socket.display()))?;
    let mut req = json!({"tool": tool, "args": args}).to_string();
    req.push('\n');
    s.write_all(req.as_bytes()).await?;
    let mut buf = String::new();
    let mut rd = BufReader::new(s);
    tokio::time::timeout(std::time::Duration::from_secs(600), rd.read_line(&mut buf))
        .await
        .map_err(|_| anyhow!("timed out waiting for harness reply"))??;
    let v: Value = serde_json::from_str(buf.trim()).context("bad reply from harness")?;
    Ok((v["ok"].as_bool().unwrap_or(false), v["text"].as_str().unwrap_or("").to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::*;

    fn comp() -> Comp {
        Comp {
            slug: "t".into(),
            competition: "titanic".into(),
            metric: "accuracy".into(),
            direction: Direction::Max,
            scorer: ScorerType::Holdout,
            task: Task::Binary,
            id_col: "id".into(),
            target_cols: vec!["y".into()],
            train_file: "train.csv".into(),
            test_file: "test.csv".into(),
            sample_submission: "s.csv".into(),
            holdout_frac: 0.2,
            n_folds: 5,
            seed: 1,
            smoke_rows: 100,
            daily_submission_cap: 5,
            target: "top 10%".into(),
            deadline: None,
            out_of_scope: vec![],
            roles: Roles::default(),
            approved: true,
        }
    }

    fn row(n: u32, status: ExpStatus, holdout: Option<f64>, champion: bool) -> LedgerRow {
        LedgerRow {
            exp: format!("e{n:04}"),
            ts: now(),
            idea: format!("idea number {n} {}", "x".repeat(200)),
            parent: None,
            status,
            holdout,
            pred_hash: None,
            runtime_s: None,
            kernel_ref: None,
            failure: None,
            notes: format!("note {n}"),
            usage: Usage::default(),
            debug_rounds: 0,
            spot_check: None,
            banked: false,
            champion,
            kit_sha: None,
        }
    }

    #[test]
    fn tool_defs_by_role() {
        let d = tool_defs("experimenter");
        let names: Vec<_> = d.iter().map(|v| v["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["goal_show", "plan_show", "ledger_query", "result_card", "experiment_submit"]);
        for t in &d {
            assert!(t["description"].as_str().unwrap().len() > 10);
            assert_eq!(t["inputSchema"]["type"], "object");
        }
        assert!(tool_defs("nobody").is_empty());
    }

    // TODO: once context::* and lint::lint_solution land, test goal_show/goal_line/plan_show
    // content and experiment_submit accept/reject. Until then they must fail soft.
    #[tokio::test]
    async fn server_end_to_end() {
        let home = tempfile::tempdir().unwrap();
        std::env::set_var("HK_HOME", home.path());
        let ws = Ws::create("t").unwrap();
        store::save_json(&ws.comp_json(), &comp()).unwrap();
        store::append_jsonl(&ws.ledger(), &row(1, ExpStatus::Scored, Some(0.81234), false)).unwrap();
        store::append_jsonl(&ws.ledger(), &row(2, ExpStatus::LintFailed, None, false)).unwrap();
        store::append_jsonl(&ws.ledger(), &row(3, ExpStatus::Scored, Some(0.9), true)).unwrap();
        std::fs::write(ws.cards_dir().join("e0001.json"), r#"{"exp":"e0001","holdout":0.81234}"#).unwrap();
        std::fs::write(home.path().join("x.json"), "{}").unwrap();

        let ctx = Arc::new(ServerCtx::new(ws.clone(), comp(), "experimenter", "e0004"));
        let sock = home.path().join("run").join("s.sock");
        let h = serve(sock.clone(), ctx.clone()).await.unwrap();
        // stale socket is replaced
        h.abort();
        let _ = h.await;
        let h = serve(sock.clone(), ctx.clone()).await.unwrap();

        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&sock).unwrap().permissions().mode() & 0o777, 0o600);

        let (ok, t) = call(&sock, "ledger_query", json!({})).await.unwrap();
        assert!(ok, "{t}");
        assert!(t.contains("showing 1-3 of 3"), "{t}");
        let lines: Vec<_> = t.lines().collect();
        assert!(lines[1].starts_with("e0003") && lines[1].contains("champion") && lines[1].contains("0.9000"), "{t}");
        assert!(lines[2].contains("lint_failed") && lines[2].contains("holdout -"), "{t}");
        assert!(lines[3].contains("0.8123"), "{t}");
        assert!(lines[3].contains('…'), "idea truncated: {t}");

        let (ok, t) = call(&sock, "ledger_query", json!({"limit": 1, "offset": 1})).await.unwrap();
        assert!(ok && t.contains("showing 2-2 of 3") && t.contains("e0002"), "{t}");
        let (ok, t) = call(&sock, "ledger_query", json!({"status": "scored"})).await.unwrap();
        assert!(ok && t.contains("of 2") && !t.contains("e0002"), "{t}");
        let (ok, _) = call(&sock, "ledger_query", json!({"limit": "x"})).await.unwrap();
        assert!(!ok);

        let (ok, t) = call(&sock, "result_card", json!({"exp": "e0001"})).await.unwrap();
        assert!(ok && t.contains("0.81234"), "{t}");
        for bad in ["../x", "../../x", "e0001/../../x", "e1", "/etc/passwd", ""] {
            let (ok, t) = call(&sock, "result_card", json!({"exp": bad})).await.unwrap();
            assert!(!ok && t.contains("invalid exp id"), "{bad}: {t}");
        }
        let (ok, t) = call(&sock, "result_card", json!({"exp": "e0099"})).await.unwrap();
        assert!(!ok && t.contains("no result card"), "{t}");

        let (ok, t) = call(&sock, "nonexistent_tool", json!({})).await.unwrap();
        assert!(!ok && t.contains("unknown tool"), "{t}");
        let (ok, t) = call(&sock, "verdict_submit", json!({})).await.unwrap();
        assert!(!ok && t.contains("not available to role 'experimenter'"), "{t}");
        let (ok, t) = call(&sock, "kaggle_read", json!({"kind": "topics"})).await.unwrap();
        assert!(!ok && t.contains("not available to role 'experimenter'"), "{t}");

        // Unauthorized: a role with no tools may still call internal ones, but not listed ones.
        let ctx2 = Arc::new(ServerCtx::new(ws.clone(), comp(), "auditor", "e0004"));
        let sock2 = home.path().join("run").join("s2.sock");
        let h2 = serve(sock2.clone(), ctx2).await.unwrap();
        let (ok, t) = call(&sock2, "experiment_submit", json!({"notes": "n"})).await.unwrap();
        assert!(!ok && t.contains("not available to role 'auditor'"), "{t}");
        h2.abort();

        // todo!() stubs must not kill the server (skip once implemented: then ok may be true).
        for tool in ["goal_show", "goal_block", "goal_line", "plan_show"] {
            let (ok, t) = call(&sock, tool, json!({})).await.unwrap();
            assert!(ok || t.starts_with("internal error"), "{tool}: {t}");
        }
        let (ok, t) = call(&sock, "experiment_submit", json!({"notes": "n"})).await.unwrap();
        assert!(ok || !t.is_empty());
        let (ok, t) = call(&sock, "experiment_submit", json!({})).await.unwrap();
        assert!(!ok && t.contains("notes"), "{t}");

        // server still alive after panics
        let (ok, _) = call(&sock, "ledger_query", json!({})).await.unwrap();
        assert!(ok);

        // garbage request
        let mut s = UnixStream::connect(&sock).await.unwrap();
        s.write_all(b"not json\n").await.unwrap();
        let mut buf = String::new();
        BufReader::new(s).read_line(&mut buf).await.unwrap();
        assert!(buf.contains("\"ok\":false"));

        h.abort();
    }

    // ---- S2 tools ----

    fn names(role: &str) -> Vec<String> {
        tool_defs(role).iter().map(|v| v["name"].as_str().unwrap().to_string()).collect()
    }

    fn ctx_for(role: &str, exp: &str) -> (tempfile::TempDir, ServerCtx) {
        let home = tempfile::tempdir().unwrap();
        let ws = Ws { slug: "t".into(), root: home.path().join("ws") };
        for d in [ws.split_dir(), ws.work_dir(), ws.cards_dir()] {
            std::fs::create_dir_all(d).unwrap();
        }
        (home, ServerCtx::new(ws, comp(), role, exp))
    }

    #[test]
    fn tool_defs_s2_roles() {
        assert_eq!(
            names("strategist"),
            ["goal_show", "plan_show", "ledger_query", "result_card", "ideas_list", "tombstones_list", "profile_show", "idea_propose", "plan_diff_propose", "kaggle_read"]
        );
        assert_eq!(
            names("auditor"),
            ["goal_show", "plan_show", "ledger_query", "result_card", "ideas_list", "tombstones_list", "verdict_submit"]
        );
        for role in ["experimenter", "strategist", "auditor"] {
            for t in tool_defs(role) {
                let sch = &t["inputSchema"];
                assert_eq!(sch["type"], "object", "{t}");
                assert!(sch["properties"].is_object(), "{t}");
                assert_eq!(sch["additionalProperties"], false);
                if let Some(req) = sch["required"].as_array() {
                    for r in req {
                        assert!(sch["properties"].get(r.as_str().unwrap()).is_some(), "{t}: required {r} not a property");
                    }
                }
                assert!(!names(role).iter().any(|n| n == "goal_line" || n == "goal_block"));
            }
        }
    }

    #[test]
    fn unauthorized_s2_calls_refused() {
        let (_h, ex) = ctx_for("experimenter", "e0001");
        for t in ["ideas_list", "idea_propose", "plan_diff_propose", "verdict_submit", "profile_show", "tombstones_list"] {
            let (ok, m) = dispatch(&ex, t, &json!({}));
            assert!(!ok && m.contains("not available to role"), "{t}: {m}");
        }
        let (_h, st) = ctx_for("strategist", "");
        let (ok, m) = dispatch(&st, "verdict_submit", &json!({}));
        assert!(!ok && m.contains("not available"), "{m}");
        let (_h, au) = ctx_for("auditor", "e0001");
        for t in ["idea_propose", "plan_diff_propose", "profile_show", "kaggle_read", "experiment_submit"] {
            let (ok, m) = dispatch(&au, t, &json!({}));
            assert!(!ok && m.contains("not available"), "{t}: {m}");
        }
    }

    #[test]
    fn plan_diff_validation_and_store() {
        let (_h, st) = ctx_for("strategist", "");
        let good = json!({
            "bet": "Switch to gradient boosting with target encoding on tickets",
            "champion_family": "gbdt",
            "kill_criterion": "no gain >= 0.003 after 3 experiments",
            "review_at": "2026-12-05",
            "rationale": "Linear models plateaued at 0.80",
            "expected_gain": "+0.01 holdout accuracy",
            "evidence": ["e0003", "e0005 plateau"]
        });
        for (key, bad, needle) in [
            ("bet", json!("short"), "bet"),
            ("kill_criterion", json!("when it stops working"), "kill_criterion"),
            ("evidence", json!([]), "evidence"),
            ("evidence", json!(["", "x"]), "evidence"),
            ("rationale", json!(""), "rationale"),
            ("champion_family", json!(null), "champion_family"),
            ("review_at", json!("soon"), "review_at"),
        ] {
            let mut a = good.clone();
            a[key] = bad;
            let (ok, m) = dispatch(&st, "plan_diff_propose", &a);
            assert!(!ok && m.contains(needle), "{key}: {m}");
        }
        assert!(st.plan_diff.lock().unwrap().is_none());
        let (ok, m) = dispatch(&st, "plan_diff_propose", &good);
        assert!(ok && m.contains("6 h veto"), "{m}");
        let d = st.plan_diff.lock().unwrap().clone().unwrap();
        assert_eq!(d.proposed.champion_family, "gbdt");
        assert_eq!(d.proposed.review_at.as_deref(), Some("2026-12-05"));
        assert_eq!(d.evidence.len(), 2);
        // a second call replaces
        let mut g2 = good.clone();
        g2["champion_family"] = json!("nn");
        assert!(dispatch(&st, "plan_diff_propose", &g2).0);
        assert_eq!(st.plan_diff.lock().unwrap().clone().unwrap().proposed.champion_family, "nn");
    }

    #[test]
    fn verdict_validation_and_store() {
        let (_h, au) = ctx_for("auditor", "e0004");
        let good = json!({"verdict": "flag", "leakage": "suspected", "claims_ok": false, "notes": "n".repeat(3000),
            "tombstone": {"claim": "ticket prefix helps", "reason": "e0004 shows none"},
            "ideas": [{"text": "x", "mechanism": "m", "test": "t"}]});
        for (key, bad, needle) in [
            ("verdict", json!("maybe"), "verdict"),
            ("leakage", json!("lots"), "leakage"),
            ("claims_ok", json!("yes"), "claims_ok"),
            ("notes", json!(5), "notes"),
            ("tombstone", json!({"claim": "x"}), "tombstone"),
            ("ideas", json!([{}, {}, {}, {}, {}, {}]), "ideas"),
            ("ideas", json!([{"mechanism": "no text"}]), "ideas[0]"),
        ] {
            let mut a = good.clone();
            a[key] = bad;
            let (ok, m) = dispatch(&au, "verdict_submit", &a);
            assert!(!ok && m.contains(needle), "{key}: {m}");
        }
        let mut a = good.clone();
        a.as_object_mut().unwrap().remove("claims_ok");
        assert!(!dispatch(&au, "verdict_submit", &a).0);
        assert!(au.verdict.lock().unwrap().is_none());
        let (ok, m) = dispatch(&au, "verdict_submit", &good);
        assert!(ok && m == "recorded", "{m}");
        let v = au.verdict.lock().unwrap().clone().unwrap();
        assert_eq!(v.exp, "e0004");
        assert_eq!(v.verdict, VerdictKind::Flag);
        assert_eq!(v.leakage, Leakage::Suspected);
        assert!(!v.claims_ok);
        assert_eq!(v.notes.chars().count(), 2000);
        assert_eq!(v.tombstone.unwrap().claim, "ticket prefix helps");
        assert_eq!(v.ideas.len(), 1);
        // no active experiment
        let (_h2, au2) = ctx_for("auditor", "");
        let (ok, m) = dispatch(&au2, "verdict_submit", &good);
        assert!(!ok && m.contains("no experiment"), "{m}");
    }

    #[test]
    fn idea_propose_validation() {
        let (_h, st) = ctx_for("strategist", "");
        for (a, needle) in [
            (json!({}), "ideas"),
            (json!({"ideas": []}), "1..=8"),
            (json!({"ideas": vec![json!({"text": "t"}); 9]}), "1..=8"),
            (json!({"ideas": [{"mechanism": "m"}]}), "ideas[0]"),
            (json!({"ideas": "x"}), "array"),
            (json!({"ideas": [{"text": "t", "priority": 9}]}), "priority"),
            (json!({"ideas": [{"text": "t", "parent": "../x"}]}), "parent"),
            (json!({"ideas": [{"text": "t", "parent": "e0009"}]}), "no solution.py"),
        ] {
            let (ok, m) = dispatch(&st, "idea_propose", &a);
            assert!(!ok && m.contains(needle), "{a}: {m}");
        }
        assert!(st.proposed.lock().unwrap().is_empty());
    }

    #[test]
    fn idea_propose_calls_ideas_module() {
        let (_h, st) = ctx_for("strategist", "");
        let (ok, m) = dispatch(&st, "idea_propose", &json!({"ideas": [{"text": "try catboost with ticket features", "mechanism": "native categoricals", "test": "holdout +0.005 over e0001"}]}));
        // Soft-fail while ideas.rs is a stub; otherwise accepted or refused with a reason.
        assert!(m.starts_with("idea 1: "), "{m}");
        if ok {
            assert!(m.contains("accepted i"), "{m}");
            assert_eq!(st.proposed.lock().unwrap().len(), 1);
        } else {
            assert!(m.contains("refused") || m.contains("error"), "{m}");
        }
    }

    #[test]
    fn ideas_lists_and_profile() {
        let (_h, st) = ctx_for("strategist", "");
        let (ok, m) = dispatch(&st, "ideas_list", &json!({"status": "bogus"}));
        assert!(!ok && m.contains("status"), "{m}");
        let (ok, _) = dispatch(&st, "ideas_list", &json!({"limit": "x"}));
        assert!(!ok);
        // Stubbed or real: never an uncaught panic.
        let (ok, m) = dispatch(&st, "ideas_list", &json!({}));
        assert!(ok || m.starts_with("internal error"), "{m}");
        let (ok, m) = dispatch(&st, "tombstones_list", &json!({}));
        assert!(ok || m.starts_with("internal error"), "{m}");

        let (ok, m) = dispatch(&st, "profile_show", &json!({}));
        assert!(!ok && m.contains("no data profile"), "{m}");
        let rows: Vec<Value> = (0..400).map(|i| json!({"col": format!("c{i}"), "missing": 0.1})).collect();
        std::fs::write(st.ws.split_dir().join("profile.json"), json!({"cols": rows}).to_string()).unwrap();
        let (ok, m) = dispatch(&st, "profile_show", &json!({}));
        assert!(ok && m.len() < 4200 && m.ends_with("…[truncated]"), "{}", m.len());
        std::fs::write(st.ws.split_dir().join("profile.json"), r#"{"n": 891}"#).unwrap();
        assert_eq!(dispatch(&st, "profile_show", &json!({})), (true, r#"{"n":891}"#.to_string()));
    }

    #[test]
    fn kaggle_read_arg_validation() {
        assert_eq!(parse_kaggle_read(&json!({"kind": "topics"})), Ok(KRead::Topics { sort: "hot".into(), page: 1 }));
        assert_eq!(parse_kaggle_read(&json!({"kind": "topic", "id": 6240})), Ok(KRead::Topic { id: 6240 }));
        assert_eq!(parse_kaggle_read(&json!({"kind": "leaderboard", "n": 500})), Ok(KRead::Leaderboard { n: 50 }));
        assert_eq!(parse_kaggle_read(&json!({"kind": "pages", "name": "rules"})), Ok(KRead::Pages { name: Some("rules".into()) }));
        assert!(matches!(parse_kaggle_read(&json!({"kind": "kernel", "ref": "a/b-c"})), Ok(KRead::Kernel { .. })));
        for bad in [
            json!({}),
            json!({"kind": "delete"}),
            json!({"kind": "topics", "sort": "weird"}),
            json!({"kind": "topics", "page": 0}),
            json!({"kind": "topic"}),
            json!({"kind": "topic", "id": "abc"}),
            json!({"kind": "pages", "name": "../x"}),
            json!({"kind": "kernels", "sort": "hot"}),
            json!({"kind": "kernel", "ref": "no-slash"}),
            json!({"kind": "kernel", "ref": "../a/b"}),
            json!({"kind": "kernel", "ref": "-x/y"}),
            json!({"kind": "search"}),
            json!({"kind": "search", "query": "--public"}),
            json!({"kind": "search", "query": "x", "type": "model"}),
        ] {
            assert!(parse_kaggle_read(&bad).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn kaggle_read_via_socket_validates_and_refuses() {
        let (_h, st) = ctx_for("strategist", "");
        let (ok, m) = dispatch_async(Arc::new(st), "kaggle_read".into(), json!({"kind": "topic"})).await;
        assert!(!ok && m.contains("'id'"), "{m}");
        let (_h, au) = ctx_for("auditor", "e0001");
        let (ok, m) = dispatch_async(Arc::new(au), "kaggle_read".into(), json!({"kind": "topics"})).await;
        assert!(!ok && m.contains("not available"), "{m}");
    }

    // ---- real read-only Kaggle (cargo test -p harnessd -- --ignored kaggle_read) ----

    async fn real(args: Value) -> String {
        let (_h, mut st) = ctx_for("strategist", "");
        st.comp.competition = "titanic".into();
        let (ok, m) = dispatch_async(Arc::new(st), "kaggle_read".into(), args).await;
        assert!(ok, "{m}");
        m
    }

    #[tokio::test]
    #[ignore]
    async fn kaggle_read_real_topics_and_topic() {
        let m = real(json!({"kind": "topics", "sort": "top"})).await;
        assert!(m.contains("id | title | votes"), "{m}");
        assert!(m.lines().count() > 3, "{m}");
        let m = real(json!({"kind": "topics", "sort": "recent", "page": 2})).await;
        assert!(m.lines().count() > 3, "{m}");
        let m = real(json!({"kind": "topic", "id": 6240})).await;
        assert!(m.starts_with("topic 6240 | Rolling Leaderboards"), "{m}");
        assert!(m.contains("---") && !m.contains("<p>") && m.len() <= 8300, "{}", m.len());
    }

    #[tokio::test]
    #[ignore]
    async fn kaggle_read_real_pages_leaderboard() {
        let m = real(json!({"kind": "pages"})).await;
        assert!(m.contains("titanic") && m.to_lowercase().contains("rules") && m.to_lowercase().contains("evaluation"), "{m}");
        let m = real(json!({"kind": "pages", "name": "Evaluation"})).await;
        assert!(m.to_lowercase().contains("accuracy"), "wrong competition? {m}");
        let m = real(json!({"kind": "leaderboard", "n": 5})).await;
        assert!(m.lines().count() == 6, "{m}");
    }

    #[tokio::test]
    #[ignore]
    async fn kaggle_read_real_kernels_and_pull() {
        let m = real(json!({"kind": "kernels", "sort": "voteCount"})).await;
        assert!(m.contains("alexisbcook/titanic-tutorial"), "{m}");
        let m = real(json!({"kind": "kernel", "ref": "alexisbcook/titanic-tutorial"})).await;
        assert!(m.contains("import pandas") && m.contains("# --- cell 1 ---") && m.len() <= 12400, "{m}");
        assert!(!m.contains("\"outputs\""), "{m}");
        // cached second call returns the same text
        assert_eq!(real(json!({"kind": "kernel", "ref": "alexisbcook/titanic-tutorial"})).await, m);
        let m = real(json!({"kind": "search", "query": "titanic feature engineering"})).await;
        assert!(m.contains("discussion"), "{m}");
    }
}
