//! `hk mcp`: stdio MCP server inside the jail, forwarding to the tool socket. Also `hk hook goal`
//! and `hk hook pretool`.
//! OWNER: worker agent D.

use crate::server;
use anyhow::Result;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

const DEFAULT_PROTOCOL: &str = "2025-06-18";
const UNREACHABLE_GOAL: &str = "GOAL: harness unreachable — re-read the brief's goal section";

fn ok_reply(id: &Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn err_reply(id: &Value, code: i64, msg: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": msg}})
}

/// Handle one JSON-RPC message. Returns the reply, or None for notifications.
pub async fn handle_message(socket: &Path, role: &str, msg: &Value) -> Option<Value> {
    let method = msg.get("method").and_then(|m| m.as_str());
    let id = msg.get("id").cloned();
    let (method, id) = match (method, id) {
        (Some(m), Some(id)) if !id.is_null() => (m, id),
        // Notifications, or responses from the client: never reply.
        (Some(_), _) => return None,
        (None, Some(id)) if msg.get("result").is_none() && msg.get("error").is_none() => {
            return Some(err_reply(&id, -32600, "invalid request"));
        }
        _ => return None,
    };
    let params = msg.get("params").cloned().unwrap_or(Value::Null);
    Some(match method {
        "initialize" => {
            let pv = params.get("protocolVersion").and_then(|v| v.as_str()).unwrap_or(DEFAULT_PROTOCOL);
            ok_reply(
                &id,
                json!({
                    "protocolVersion": pv,
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "hk", "version": env!("CARGO_PKG_VERSION")}
                }),
            )
        }
        "ping" => ok_reply(&id, json!({})),
        "tools/list" => ok_reply(&id, json!({"tools": server::tool_defs(role)})),
        "tools/call" => {
            let name = match params.get("name").and_then(|v| v.as_str()) {
                Some(n) => n,
                None => return Some(err_reply(&id, -32602, "tools/call: missing 'name'")),
            };
            let args = match params.get("arguments") {
                Some(a) if a.is_object() => a.clone(),
                _ => json!({}),
            };
            let (ok, text) = match server::call(socket, name, args).await {
                Ok(r) => r,
                Err(e) => (false, format!("harness unreachable: {e:#}")),
            };
            ok_reply(&id, json!({"content": [{"type": "text", "text": text}], "isError": !ok}))
        }
        other => err_reply(&id, -32601, &format!("method not found: {other}")),
    })
}

pub async fn mcp_main(socket: PathBuf, role: String) -> Result<()> {
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut out = tokio::io::stdout();
    while let Some(line) = lines.next_line().await? {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(line) {
            Ok(msg) if msg.is_object() => handle_message(&socket, &role, &msg).await,
            Ok(_) => Some(err_reply(&Value::Null, -32600, "invalid request")),
            Err(e) => {
                eprintln!("hk mcp: bad JSON on stdin: {e}");
                Some(err_reply(&Value::Null, -32700, "parse error"))
            }
        };
        if let Some(r) = reply {
            let mut s = r.to_string();
            s.push('\n');
            out.write_all(s.as_bytes()).await?;
            out.flush().await?;
        }
    }
    Ok(())
}

/// One request to the own loop's tool socket (`<run_dir>/tools.sock`): a JSON line out, a JSON
/// line back. No timeout here: the harness bounds every tool itself.
pub async fn tool_socket_request(socket: &Path, req: &Value) -> Result<Value> {
    let mut s = tokio::net::UnixStream::connect(socket).await?;
    let mut line = req.to_string();
    line.push('\n');
    s.write_all(line.as_bytes()).await?;
    let mut buf = String::new();
    BufReader::new(s).read_line(&mut buf).await?;
    Ok(serde_json::from_str(buf.trim())?)
}

/// The bridge's answer to one JSON-RPC message (None for notifications).
pub async fn bridge_message(socket: &Path, msg: &Value) -> Option<Value> {
    let method = msg.get("method").and_then(|m| m.as_str())?;
    let id = msg.get("id").cloned().filter(|i| !i.is_null())?;
    let params = msg.get("params").cloned().unwrap_or(Value::Null);
    Some(match method {
        "initialize" => {
            let pv = params.get("protocolVersion").and_then(|v| v.as_str()).unwrap_or(DEFAULT_PROTOCOL);
            ok_reply(&id, json!({"protocolVersion": pv, "capabilities": {"tools": {}}, "serverInfo": {"name": "hk", "version": env!("CARGO_PKG_VERSION")}}))
        }
        "ping" => ok_reply(&id, json!({})),
        "tools/list" => match tool_socket_request(socket, &json!({"op": "list"})).await {
            Ok(v) => ok_reply(&id, json!({"tools": v.get("tools").cloned().unwrap_or(json!([]))})),
            Err(e) => err_reply(&id, -32603, &format!("harness unreachable: {e:#}")),
        },
        "tools/call" => {
            let Some(name) = params.get("name").and_then(|v| v.as_str()) else {
                return Some(err_reply(&id, -32602, "tools/call: missing 'name'"));
            };
            let args = params.get("arguments").filter(|a| a.is_object()).cloned().unwrap_or(json!({}));
            let tuid = params.pointer("/_meta/claudecode~1toolUseId").cloned().unwrap_or(Value::Null);
            let (ok, text) = match tool_socket_request(socket, &json!({"op": "call", "name": name, "args": args, "tool_use_id": tuid})).await {
                Ok(v) => (v["ok"].as_bool().unwrap_or(false), v["text"].as_str().unwrap_or("").to_string()),
                Err(e) => (false, format!("harness unreachable: {e:#}")),
            };
            ok_reply(&id, json!({"content": [{"type": "text", "text": text}], "isError": !ok}))
        }
        other => err_reply(&id, -32601, &format!("method not found: {other}")),
    })
}

/// `hk tool-bridge`: the own loop's MCP server, inside `claude`'s jail. It holds no tools: it
/// lists the run's tools and forwards each call to the harness, which runs it (docs/own-loop.md).
pub async fn bridge_main(socket: PathBuf) -> Result<()> {
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut out = tokio::io::stdout();
    while let Some(line) = lines.next_line().await? {
        let Ok(msg) = serde_json::from_str::<Value>(line.trim()) else { continue };
        if let Some(r) = bridge_message(&socket, &msg).await {
            let mut s = r.to_string();
            s.push('\n');
            out.write_all(s.as_bytes()).await?;
            out.flush().await?;
        }
    }
    Ok(())
}

fn hook_output(event: &str, text: &str) -> String {
    json!({"hookSpecificOutput": {"hookEventName": event, "additionalContext": text}}).to_string()
}

async fn read_hook_input() -> Value {
    let mut buf = Vec::new();
    let _ = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        tokio::io::stdin().take(1 << 20).read_to_end(&mut buf),
    )
    .await;
    serde_json::from_slice::<Value>(&buf).unwrap_or(Value::Null)
}

/// What the goal hook does for an event and its input. None = print nothing.
/// SessionStart injects the full goal block only on `resume`/`compact`/`clear` (the brief already
/// carries it at `startup`); PostToolUse goes through `hook_posttool` (goal line + error-loop note).
pub fn goal_hook_plan(event: &str, input: &Value) -> Option<(&'static str, Value)> {
    let sid = input.get("session_id").cloned().unwrap_or(Value::Null);
    match event {
        "SessionStart" => match input.get("source").and_then(|v| v.as_str()).unwrap_or("startup") {
            "startup" => None,
            _ => Some(("goal_block", json!({}))),
        },
        "PostToolUse" => {
            let resp = input.get("tool_response").map(|r| match r {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            });
            let resp: String = resp.unwrap_or_default().chars().rev().take(4000).collect::<Vec<_>>().into_iter().rev().collect();
            Some(("hook_posttool", json!({"session_id": sid, "tool_name": input.get("tool_name").cloned().unwrap_or(Value::Null), "response": resp})))
        }
        _ => Some(("goal_line", json!({}))),
    }
}

/// Claude Code hook: reads hook JSON on stdin, prints `hookSpecificOutput.additionalContext`
/// with the one-line goal reminder (or the full goal block on SessionStart resume/compact).
pub async fn hook_main(socket: PathBuf, event: String) -> Result<()> {
    let input = read_hook_input().await;
    if event == "SessionStart" && input.get("source").and_then(|v| v.as_str()) == Some("compact") {
        // After a compaction earlier file reads may be gone from the context: forget them.
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            server::call(&socket, "hook_reset", json!({"session_id": input.get("session_id").cloned().unwrap_or(Value::Null)})),
        )
        .await;
    }
    let Some((tool, args)) = goal_hook_plan(&event, &input) else {
        return Ok(());
    };
    let text = match tokio::time::timeout(std::time::Duration::from_secs(10), server::call(&socket, tool, args)).await {
        Ok(Ok((true, t))) if !t.trim().is_empty() => t,
        Ok(Ok((_, t))) => {
            eprintln!("hk hook: goal unavailable: {t}");
            UNREACHABLE_GOAL.to_string()
        }
        Ok(Err(e)) => {
            eprintln!("hk hook: {e:#}");
            UNREACHABLE_GOAL.to_string()
        }
        Err(_) => UNREACHABLE_GOAL.to_string(),
    };
    println!("{}", hook_output(&event, &text));
    Ok(())
}

/// Tools the PreToolUse hook watches (Read re-reads, Bash loops, paper/web read budgets).
#[allow(dead_code)] // integration: engine.rs settings_json / ENV_FORCED
pub const PRETOOL_MATCHER: &str = "Read|Bash|WebFetch|WebSearch";

/// Extra env for the worker jail: Claude Code caps Bash output at this many chars.
#[allow(dead_code)] // integration: engine.rs settings_json / ENV_FORCED
pub const WORKER_ENV_EXTRA: &[(&str, &str)] = &[("BASH_MAX_OUTPUT_LENGTH", "30000")];

/// The `hooks.PreToolUse` entry for a worker's settings.json. Integration (engine.rs
/// `settings_json`): `hooks.insert("PreToolUse".into(), json!([crate::mcp::pretool_hook_entry(&spec.hook_exe, &spec.socket)]));`
/// and add [`WORKER_ENV_EXTRA`] to `ENV_FORCED`. Resulting JSON:
/// `{"matcher": "Read|Bash|WebFetch|WebSearch", "hooks": [{"type": "command", "command": "'<hk>' hook pretool --socket '<sock>'", "timeout": 15}]}`
#[allow(dead_code)] // integration: engine.rs settings_json / ENV_FORCED
pub fn pretool_hook_entry(hook_exe: &Path, socket: &Path) -> Value {
    let cmd = format!(
        "{} hook pretool --socket {}",
        crate::engine::shell_quote(&hook_exe.to_string_lossy()),
        crate::engine::shell_quote(&socket.to_string_lossy())
    );
    json!({"matcher": PRETOOL_MATCHER, "hooks": [{"type": "command", "command": cmd, "timeout": 15}]})
}

/// sha256 of a file the worker is about to Read (None if unreadable or > 64 MB).
fn file_sha(path: &str) -> Option<String> {
    let md = std::fs::metadata(path).ok()?;
    if !md.is_file() || md.len() > 64 << 20 {
        return None;
    }
    std::fs::read(path).ok().map(|b| crate::store::sha256_hex(&b))
}

/// Hook stdout for a server decision {"decision": allow|deny|note, "reason"}. None = no output.
pub fn pretool_output(decision: &Value) -> Option<String> {
    let reason = decision.get("reason").and_then(|v| v.as_str()).unwrap_or("");
    match decision.get("decision").and_then(|v| v.as_str()) {
        Some("deny") => Some(
            json!({"hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": reason}})
                .to_string(),
        ),
        // No permissionDecision: the normal permission rules still apply; only context is added.
        Some("note") if !reason.is_empty() => Some(json!({"hookSpecificOutput": {"hookEventName": "PreToolUse", "additionalContext": reason}}).to_string()),
        _ => None,
    }
}

/// `hk hook pretool --socket S`: PreToolUse hook. Refuses re-reads of unchanged files and
/// identical command loops, notes repeats. Fails open (prints nothing) if the harness is unreachable:
/// it is a token optimisation, not a security control.
pub async fn pretool_main(socket: PathBuf) -> Result<()> {
    let input = read_hook_input().await;
    let tool = input.get("tool_name").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let tin = input.get("tool_input").cloned().unwrap_or(Value::Null);
    let sha = if tool == "Read" { tin.get("file_path").and_then(|v| v.as_str()).and_then(file_sha) } else { None };
    let args = json!({
        "session_id": input.get("session_id").cloned().unwrap_or(Value::Null),
        "tool_name": tool,
        "tool_input": tin,
        "sha": sha,
    });
    if let Ok(Ok((true, t))) = tokio::time::timeout(std::time::Duration::from_secs(10), server::call(&socket, "hook_pretool", args)).await {
        if let Some(out) = serde_json::from_str::<Value>(&t).ok().as_ref().and_then(pretool_output) {
            println!("{out}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sock() -> PathBuf {
        PathBuf::from("/nonexistent/hk.sock")
    }

    #[tokio::test]
    async fn initialize_echoes_protocol() {
        let r = handle_message(&sock(), "experimenter", &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}})).await.unwrap();
        assert_eq!(r["id"], 1);
        assert_eq!(r["result"]["protocolVersion"], "2024-11-05");
        assert_eq!(r["result"]["serverInfo"]["name"], "hk");
        assert!(r["result"]["capabilities"]["tools"].is_object());
        let r = handle_message(&sock(), "experimenter", &json!({"jsonrpc":"2.0","id":"a","method":"initialize"})).await.unwrap();
        assert_eq!(r["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(r["id"], "a");
    }

    #[tokio::test]
    async fn tools_list_ping_unknown_notification() {
        let r = handle_message(&sock(), "experimenter", &json!({"jsonrpc":"2.0","id":2,"method":"tools/list"})).await.unwrap();
        assert_eq!(r["result"]["tools"].as_array().unwrap().len(), crate::server::listed_tools("experimenter").len(), "every listed experimenter tool");
        let r = handle_message(&sock(), "x", &json!({"jsonrpc":"2.0","id":2,"method":"tools/list"})).await.unwrap();
        assert!(r["result"]["tools"].as_array().unwrap().is_empty());
        let r = handle_message(&sock(), "experimenter", &json!({"jsonrpc":"2.0","id":3,"method":"ping"})).await.unwrap();
        assert_eq!(r["result"], json!({}));
        let r = handle_message(&sock(), "experimenter", &json!({"jsonrpc":"2.0","id":4,"method":"resources/list"})).await.unwrap();
        assert_eq!(r["error"]["code"], -32601);
        assert!(handle_message(&sock(), "experimenter", &json!({"jsonrpc":"2.0","method":"notifications/initialized"})).await.is_none());
        assert!(handle_message(&sock(), "experimenter", &json!({"jsonrpc":"2.0","method":"whatever/else"})).await.is_none());
    }

    #[tokio::test]
    async fn tools_call_socket_failure_is_error_result() {
        let r = handle_message(&sock(), "experimenter", &json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"goal_show","arguments":{}}})).await.unwrap();
        assert_eq!(r["result"]["isError"], true);
        assert!(r["result"]["content"][0]["text"].as_str().unwrap().contains("unreachable"));
        let r = handle_message(&sock(), "experimenter", &json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{}})).await.unwrap();
        assert_eq!(r["error"]["code"], -32602);
    }

    #[test]
    fn goal_hook_only_on_resume_or_compact() {
        assert!(goal_hook_plan("SessionStart", &json!({"source": "startup", "session_id": "s"})).is_none());
        assert!(goal_hook_plan("SessionStart", &json!({})).is_none(), "missing source = startup");
        for src in ["resume", "compact", "clear"] {
            assert_eq!(goal_hook_plan("SessionStart", &json!({"source": src})).unwrap().0, "goal_block");
        }
        assert_eq!(goal_hook_plan("UserPromptSubmit", &json!({})).unwrap().0, "goal_line");
        let (t, a) = goal_hook_plan("PostToolUse", &json!({"session_id": "s", "tool_name": "Bash", "tool_response": {"stdout": "x"}})).unwrap();
        assert_eq!(t, "hook_posttool");
        assert_eq!(a["tool_name"], "Bash");
        assert!(a["response"].as_str().unwrap().contains("stdout"));
    }

    #[test]
    fn pretool_settings_entry() {
        let e = pretool_hook_entry(Path::new("/opt/hk"), Path::new("/run/hk/a b.sock"));
        assert_eq!(e["matcher"], "Read|Bash|WebFetch|WebSearch");
        assert_eq!(e["hooks"][0]["command"], "/opt/hk hook pretool --socket '/run/hk/a b.sock'");
        assert_eq!(WORKER_ENV_EXTRA, &[("BASH_MAX_OUTPUT_LENGTH", "30000")]);
    }

    #[test]
    fn pretool_output_shapes() {
        let d: Value = serde_json::from_str(&pretool_output(&json!({"decision": "deny", "reason": "r"})).unwrap()).unwrap();
        assert_eq!(d["hookSpecificOutput"]["permissionDecision"], "deny");
        assert_eq!(d["hookSpecificOutput"]["permissionDecisionReason"], "r");
        let n: Value = serde_json::from_str(&pretool_output(&json!({"decision": "note", "reason": "n"})).unwrap()).unwrap();
        assert!(n["hookSpecificOutput"].get("permissionDecision").is_none(), "a note must never grant permission");
        assert_eq!(n["hookSpecificOutput"]["additionalContext"], "n");
        assert!(pretool_output(&json!({"decision": "allow"})).is_none());
    }

    #[test]
    fn hook_shape() {
        let v: Value = serde_json::from_str(&hook_output("SessionStart", "hi")).unwrap();
        assert_eq!(v["hookSpecificOutput"]["hookEventName"], "SessionStart");
        assert_eq!(v["hookSpecificOutput"]["additionalContext"], "hi");
    }
}
