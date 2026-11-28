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
}

const MAX_REQUEST_BYTES: u64 = 1 << 20;
const MAX_NOTES_CHARS: usize = 2000;
const MAX_CARD_BYTES: usize = 4096;

/// Tools listed to MCP for a role.
fn listed_tools(role: &str) -> &'static [&'static str] {
    match role {
        "experimenter" => &["goal_show", "plan_show", "ledger_query", "result_card", "experiment_submit"],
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
    ]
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
                let joined = tokio::task::spawn_blocking(move || dispatch(&c, &tool, &args)).await;
                match joined {
                    Ok((ok, text)) => json!({"ok": ok, "text": text}),
                    Err(e) => json!({"ok": false, "text": format!("internal error: handler panicked ({e})")}),
                }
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

/// Authorize and run one tool call. Never panics out: errors become ok=false.
pub fn dispatch(ctx: &ServerCtx, tool: &str, args: &Value) -> (bool, String) {
    if !all_defs().iter().any(|d| d["name"] == tool) && !INTERNAL_TOOLS.contains(&tool) {
        return (false, format!("unknown tool '{tool}'"));
    }
    if !authorized(&ctx.role, tool) {
        return (false, format!("tool '{tool}' is not available to role '{}'", ctx.role));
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

        let ctx = Arc::new(ServerCtx {
            ws: ws.clone(),
            comp: comp(),
            role: "experimenter".into(),
            exp: "e0004".into(),
            submitted: Mutex::new(None),
        });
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
        assert!(!ok && t.contains("unknown tool"), "{t}");

        // Unauthorized: a role with no tools may still call internal ones, but not listed ones.
        let ctx2 = Arc::new(ServerCtx {
            ws: ws.clone(),
            comp: comp(),
            role: "auditor".into(),
            exp: "e0004".into(),
            submitted: Mutex::new(None),
        });
        let sock2 = home.path().join("run").join("s2.sock");
        let h2 = serve(sock2.clone(), ctx2).await.unwrap();
        let (ok, t) = call(&sock2, "ledger_query", json!({})).await.unwrap();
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
}
