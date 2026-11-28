//! `hk mcp`: stdio MCP server inside the jail, forwarding to the tool socket. Also `hk hook goal`.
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

fn hook_output(event: &str, text: &str) -> String {
    json!({"hookSpecificOutput": {"hookEventName": event, "additionalContext": text}}).to_string()
}

/// Claude Code hook: reads hook JSON on stdin, prints `hookSpecificOutput.additionalContext`
/// with the one-line goal reminder (or the full goal block for SessionStart).
pub async fn hook_main(socket: PathBuf, event: String) -> Result<()> {
    // Hook input is informational only; tolerate anything (bounded read).
    let mut buf = Vec::new();
    let _ = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        tokio::io::stdin().take(1 << 20).read_to_end(&mut buf),
    )
    .await;
    let _ = serde_json::from_slice::<Value>(&buf);

    let tool = if event == "SessionStart" { "goal_block" } else { "goal_line" };
    let text = match tokio::time::timeout(std::time::Duration::from_secs(10), server::call(&socket, tool, json!({}))).await {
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
        assert_eq!(r["result"]["tools"].as_array().unwrap().len(), 5);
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
    fn hook_shape() {
        let v: Value = serde_json::from_str(&hook_output("SessionStart", "hi")).unwrap();
        assert_eq!(v["hookSpecificOutput"]["hookEventName"], "SessionStart");
        assert_eq!(v["hookSpecificOutput"]["additionalContext"], "hi");
    }
}
