//! Worker transcripts (`runs/<run>/transcript.jsonl`, stream-json from `claude -p`) as
//! normalized items: worker text, thinking, a collapsed tool call and result, the run result.
//! Byte offsets of lines are the cursors: `transcript.read` pages forward from an offset or
//! backward from one, and the live tail pushes `transcript.item` events carrying
//! `next_offset`, so a client resumes exactly where it stopped.
//!
//! The tail also follows every competition's `events.jsonl` and pushes each new line as a
//! `log` event.

use super::{bad, not_found, Api, R};
use crate::paths::Ws;
use hk_proto::{self as p, kinds, topics};
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const SUMMARY: usize = 240;
const MAX_TEXT: usize = 64 * 1024;
/// Tool inputs and results in pages: at most this many lines and bytes ("Show more" fetches
/// the rest with `transcript.line`).
const CAP_LINES: usize = 30;
const CAP_BYTES: usize = 2048;
/// `transcript.line` returns at most this much.
const LINE_MAX: usize = 1 << 20;
/// A single read returns at most this much of the file.
const MAX_CHUNK: u64 = 4 * 1024 * 1024;

fn clip(s: &str, n: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= n {
        return s.to_string();
    }
    let mut out: String = s.chars().take(n).collect();
    out.push('…');
    out
}

fn first_lines(s: &str, lines: usize) -> String {
    clip(&s.lines().take(lines).collect::<Vec<_>>().join("\n"), SUMMARY)
}

/// One line of a tool call: the command, the file, the pattern, ...
fn tool_summary(name: &str, input: &Value) -> String {
    let pick = |k: &str| input.get(k).and_then(|v| v.as_str()).map(String::from);
    let s = match name {
        "Bash" => pick("command"),
        "Read" | "Write" | "Edit" | "NotebookEdit" => pick("file_path"),
        "Grep" | "Glob" => pick("pattern").map(|p| format!("{p}{}", pick("path").map(|x| format!(" in {x}")).unwrap_or_default())),
        "WebFetch" => pick("url"),
        "WebSearch" => pick("query"),
        "TodoWrite" => Some("update todos".into()),
        "hk_script" => pick("code").map(|c| c.lines().find(|l| !l.trim().is_empty()).unwrap_or("").to_string()),
        _ => None,
    };
    let s = s.unwrap_or_else(|| {
        let t = input.to_string();
        if t == "{}" || t == "null" { String::new() } else { t }
    });
    clip(&s.replace('\n', " ⏎ "), SUMMARY)
}

fn result_text(c: &Value) -> String {
    match c {
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().filter_map(|x| x.get("text").and_then(|t| t.as_str())).collect::<Vec<_>>().join("\n"),
        _ => String::new(),
    }
}

/// At most `lines` lines and `bytes` bytes of `s` (cut on a char boundary), and whether it
/// was cut.
pub fn cap(s: &str, lines: usize, bytes: usize) -> (String, bool) {
    let s = s.trim_end();
    let mut end = s.len();
    if let Some((i, _)) = s.match_indices('\n').nth(lines.saturating_sub(1)) {
        end = i;
    }
    if end > bytes {
        end = bytes;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
    }
    (s[..end].to_string(), end < s.len())
}

/// A tool call's input as a person reads it: the command, the file and the edit, the code;
/// anything else as indented JSON.
pub fn fmt_input(name: &str, input: &Value) -> String {
    let st = |k: &str| input.get(k).and_then(|v| v.as_str());
    let num = |k: &str| input.get(k).and_then(|v| v.as_u64());
    match name {
        "Bash" => {
            let mut t = st("command").unwrap_or("").to_string();
            if let Some(d) = st("description") {
                t = format!("# {d}\n{t}");
            }
            t
        }
        "Read" => {
            let mut t = st("file_path").unwrap_or("").to_string();
            match (num("offset"), num("limit")) {
                (Some(o), Some(l)) => t.push_str(&format!("  (lines {o}–{})", o + l.saturating_sub(1))),
                (Some(o), None) => t.push_str(&format!("  (from line {o})")),
                (None, Some(l)) => t.push_str(&format!("  (first {l} lines)")),
                _ => {}
            }
            t
        }
        "Write" => format!("{}\n{}", st("file_path").unwrap_or(""), st("content").unwrap_or("")),
        "Edit" => {
            let pre = |p: &str, x: &str| x.lines().map(|l| format!("{p}{l}")).collect::<Vec<_>>().join("\n");
            format!("{}\n{}\n{}", st("file_path").unwrap_or(""), pre("- ", st("old_string").unwrap_or("")), pre("+ ", st("new_string").unwrap_or("")))
        }
        "hk_script" => st("code").unwrap_or("").to_string(),
        _ => match input {
            Value::Null => String::new(),
            Value::Object(o) if o.is_empty() => String::new(),
            v => serde_json::to_string_pretty(v).unwrap_or_default(),
        },
    }
}

/// The items of one stream-json line at byte `offset`.
pub fn normalize(line: &str, offset: u64) -> Vec<p::TranscriptItem> {
    let Ok(v) = serde_json::from_str::<Value>(line) else { return vec![] };
    let ts = v.get("timestamp").and_then(|t| t.as_str()).map(String::from);
    let mk = |i: usize, body: p::ItemBody| p::TranscriptItem { id: format!("{offset}:{i}"), offset, ts: ts.clone(), body };
    let ty = v.get("type").and_then(|t| t.as_str()).unwrap_or("");
    match ty {
        "system" => match v.get("subtype").and_then(|s| s.as_str()).unwrap_or("") {
            "init" => vec![mk(0, p::ItemBody::Init { model: v["model"].as_str().unwrap_or("").into(), tools: v["tools"].as_array().map(|a| a.len() as u32).unwrap_or(0) })],
            "compact_boundary" => vec![mk(0, p::ItemBody::Note { text: "context compacted".into() })],
            // The own engine: the server cleared old tool results.
            "clear" => vec![mk(0, p::ItemBody::Note { text: format!("older tool results cleared (context {} → {} tokens)", v["from"].as_u64().unwrap_or(0), v["to"].as_u64().unwrap_or(0)) })],
            "api_error" | "error" => vec![mk(0, p::ItemBody::Note { text: clip(&v.to_string(), SUMMARY) })],
            _ => vec![],
        },
        "assistant" | "user" => {
            let role = v["message"]["role"].as_str().unwrap_or(ty).to_string();
            let content = &v["message"]["content"];
            let blocks: Vec<Value> = match content {
                Value::String(s) => vec![serde_json::json!({"type": "text", "text": s})],
                Value::Array(a) => a.clone(),
                _ => vec![],
            };
            let mut out = vec![];
            for (i, b) in blocks.iter().enumerate() {
                match b["type"].as_str().unwrap_or("") {
                    "text" => {
                        let t = b["text"].as_str().unwrap_or("");
                        if !t.trim().is_empty() {
                            out.push(mk(i, p::ItemBody::Text { role: role.clone(), text: clip(t, MAX_TEXT) }));
                        }
                    }
                    "thinking" | "redacted_thinking" => {
                        // Hidden thinking (empty text, a signature) still shows as "Thought for 41s".
                        let t = b["thinking"].as_str().unwrap_or("");
                        let ms = v["thinking_duration_ms"].as_u64();
                        if !t.trim().is_empty() || ms.is_some() || b["type"] == "redacted_thinking" {
                            out.push(mk(i, p::ItemBody::Thinking { text: clip(t, MAX_TEXT), ms }));
                        }
                    }
                    "tool_use" => {
                        let name = b["name"].as_str().unwrap_or("tool").to_string();
                        let short = name.strip_prefix("mcp__hk__").unwrap_or(&name).to_string();
                        let (input, input_more) = cap(&fmt_input(&short, &b["input"]), CAP_LINES, CAP_BYTES);
                        out.push(mk(i, p::ItemBody::ToolCall { tool_use_id: b["id"].as_str().unwrap_or("").into(), summary: tool_summary(&short, &b["input"]), name: short, input, input_more }));
                    }
                    "tool_result" => {
                        let t = result_text(&b["content"]);
                        let (text, more) = cap(&t, CAP_LINES, CAP_BYTES);
                        out.push(mk(i, p::ItemBody::ToolResult { tool_use_id: b["tool_use_id"].as_str().unwrap_or("").into(), is_error: b["is_error"].as_bool().unwrap_or(false), summary: first_lines(&t, 4), bytes: t.len() as u64, text, more }));
                    }
                    _ => {}
                }
            }
            out
        }
        "result" => vec![mk(
            0,
            p::ItemBody::Result {
                subtype: v["subtype"].as_str().unwrap_or("").into(),
                is_error: v["is_error"].as_bool().unwrap_or(false),
                turns: v["num_turns"].as_u64().map(|n| n as u32),
                cost_usd: v["total_cost_usd"].as_f64(),
                duration_ms: v["duration_ms"].as_u64(),
                text: clip(v["result"].as_str().unwrap_or(""), MAX_TEXT),
            },
        )],
        "rate_limit_event" => {
            let st = v["rate_limit_info"]["status"].as_str().unwrap_or("");
            if st == "allowed" || st.is_empty() { vec![] } else { vec![mk(0, p::ItemBody::Note { text: format!("rate limit: {st}") })] }
        }
        _ => vec![],
    }
}

/// `runs/<run>/transcript.jsonl`, refusing anything outside `runs/`.
pub fn run_path(ws: &Ws, run: &str) -> R<PathBuf> {
    let ok = !run.is_empty() && run.len() <= 120 && run.split('/').count() <= 2 && run.split('/').all(|s| !s.is_empty() && s != "." && s != ".." && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.'));
    if !ok {
        return Err(bad(format!("'{run}' is not a run name")));
    }
    let p = ws.runs_dir().join(run).join("transcript.jsonl");
    if !p.exists() {
        return Err(not_found(format!("{} has no run {run}", ws.slug)));
    }
    Ok(p)
}

/// Complete lines in `[start, end)` with their offsets. Returns the offset after the last
/// complete line.
fn lines_in(path: &Path, start: u64, end: u64) -> std::io::Result<(Vec<(u64, String)>, u64)> {
    let mut f = std::fs::File::open(path)?;
    f.seek(SeekFrom::Start(start))?;
    let mut buf = vec![0u8; (end - start) as usize];
    f.read_exact(&mut buf)?;
    let mut out = vec![];
    let mut pos = 0usize;
    while let Some(nl) = buf[pos..].iter().position(|b| *b == b'\n') {
        let line = String::from_utf8_lossy(&buf[pos..pos + nl]).to_string();
        out.push((start + pos as u64, line));
        pos += nl + 1;
    }
    Ok((out, start + pos as u64))
}

/// Items from `offset` (a line start) forward: at most `limit` items.
pub fn read_forward(path: &Path, offset: u64, limit: usize) -> std::io::Result<(Vec<p::TranscriptItem>, u64, u64)> {
    let size = std::fs::metadata(path)?.len();
    if offset >= size {
        return Ok((vec![], offset.min(size), size));
    }
    let end = (offset + MAX_CHUNK).min(size);
    let (lines, after) = lines_in(path, offset, end)?;
    let mut items = vec![];
    let mut next = offset;
    for (i, (off, l)) in lines.iter().enumerate() {
        let its = normalize(l, *off);
        if !items.is_empty() && items.len() + its.len() > limit {
            break;
        }
        items.extend(its);
        next = lines.get(i + 1).map(|x| x.0).unwrap_or(after);
    }
    if items.is_empty() {
        next = after;
    }
    Ok((items, next, size))
}

/// The last `limit` items that end before `before`. Returns (items, offset of the first line
/// read).
pub fn read_backward(path: &Path, before: u64, limit: usize) -> std::io::Result<(Vec<p::TranscriptItem>, u64)> {
    let size = std::fs::metadata(path)?.len();
    let before = before.min(size);
    // Grow the window backwards until there are enough items or the file start.
    let mut window = 256 * 1024u64;
    loop {
        let start = before.saturating_sub(window);
        let (mut lines, _) = lines_in(path, start, before)?;
        if start > 0 && !lines.is_empty() {
            lines.remove(0); // partial
        }
        let mut all: Vec<p::TranscriptItem> = vec![];
        for (off, l) in &lines {
            all.extend(normalize(l, *off));
        }
        if all.len() >= limit || start == 0 || window >= MAX_CHUNK {
            let k = all.len().saturating_sub(limit);
            let first = all.get(k).map(|it| it.offset).unwrap_or_else(|| lines.first().map(|l| l.0).unwrap_or(before));
            // Never split a line's items.
            let items = all.into_iter().filter(|it| it.offset >= first).collect();
            return Ok((items, first));
        }
        window *= 4;
    }
}

/// Items without a timestamp (init, result, notes) take the nearest earlier one, else the next
/// one, else `fallback` (the run's start).
pub fn fill_ts(items: &mut [p::TranscriptItem], fallback: Option<&str>) {
    let mut last: Option<String> = None;
    for it in items.iter_mut() {
        match &it.ts {
            Some(t) => last = Some(t.clone()),
            None => it.ts = last.clone(),
        }
    }
    let first = items.iter().find_map(|i| i.ts.clone()).or_else(|| fallback.map(String::from));
    for it in items.iter_mut() {
        if it.ts.is_some() {
            break;
        }
        it.ts = first.clone();
    }
}

fn ts_of_t(t: std::time::SystemTime) -> String {
    super::ts_s(&chrono::DateTime::<chrono::Utc>::from(t))
}

/// (started, ended) of a run: the first `timestamp` in the transcript (else the run name's
/// time, else the file's birth); ended = the file's last write when its last line is the
/// `result` (else None).
pub fn run_times(run: &str, path: &Path) -> (Option<String>, Option<String>) {
    let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let head = lines_in(path, 0, size.min(256 * 1024)).map(|x| x.0).unwrap_or_default();
    let mut started = head.iter().find_map(|(_, l)| serde_json::from_str::<Value>(l).ok().and_then(|v| v.get("timestamp").and_then(|t| t.as_str()).map(String::from)));
    if started.is_none() {
        // `strategist-20261128-060812`
        let name = run.split('/').next().unwrap_or(run);
        let tail: String = name.rsplitn(3, '-').take(2).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("-");
        started = chrono::NaiveDateTime::parse_from_str(&tail, "%Y%m%d-%H%M%S").ok().map(|t| super::ts_s(&t.and_utc()));
    }
    if started.is_none() {
        started = std::fs::metadata(path).ok().and_then(|m| m.created().ok()).map(ts_of_t);
    }
    let start = size.saturating_sub(64 * 1024);
    let (tail, _) = lines_in(path, start, size).unwrap_or_default();
    let done = tail.iter().rev().find_map(|(_, l)| serde_json::from_str::<Value>(l).ok()).map(|v| v["type"] == "result").unwrap_or(false);
    let ended = if done { std::fs::metadata(path).ok().and_then(|m| m.modified().ok()).map(ts_of_t) } else { None };
    (started, ended)
}

/// Resolve the `run` selector: a run name, or empty / `latest` = the newest run matching the
/// `exp` and `role` filters.
pub fn resolve_run(ws: &Ws, tp: &p::TranscriptParams) -> R<String> {
    if !tp.run.is_empty() && tp.run != "latest" {
        return Ok(tp.run.clone());
    }
    if tp.exp.is_none() && tp.role.is_none() && tp.run.is_empty() {
        return Err(bad("give a run, or select one with exp / role (run: \"latest\" = the newest run)"));
    }
    let mut runs = super::views::runs_of(ws);
    runs.retain(|r| tp.exp.as_ref().map(|e| r.exp.as_ref() == Some(e)).unwrap_or(true) && tp.role.as_ref().map(|x| &r.role == x).unwrap_or(true));
    runs.sort_by(|a, b| a.started.cmp(&b.started).then(a.modified.cmp(&b.modified)).then(a.run.cmp(&b.run)));
    runs.pop().map(|r| r.run).ok_or_else(|| not_found(format!("{} has no run matching exp {:?} role {:?}", ws.slug, tp.exp, tp.role)))
}

pub fn read(api: &Arc<Api>, tp: p::TranscriptParams) -> R<p::TranscriptPage> {
    let ws = api.ws(&tp.slug)?;
    let run = resolve_run(&ws, &tp)?;
    let tp = p::TranscriptParams { run, ..tp };
    let path = run_path(&ws, &tp.run)?;
    let (started, _) = run_times(&tp.run, &path);
    let r = read_at(&tp, &path)?;
    let mut r = r;
    fill_ts(&mut r.items, started.as_deref());
    r.stats = Some(stats_for(&tp.run, &path, true).map(|x| x.0).unwrap_or_default());
    Ok(r)
}

/// `transcript.line`: the full input of a tool call or the full text of a result.
pub fn line(api: &Arc<Api>, lp: p::TranscriptLineParams) -> R<p::TranscriptLine> {
    let ws = api.ws(&lp.slug)?;
    let path = run_path(&ws, &lp.run)?;
    let size = size_of(&path);
    if lp.offset >= size {
        return Err(bad(format!("offset {} is past the end of {}", lp.offset, lp.run)));
    }
    let io = |e: std::io::Error| super::ApiErr::new(hk_proto::codes::FAILED, format!("read {}: {e}", lp.run));
    // One line, up to 64 MB.
    let (lines, _) = lines_in(&path, lp.offset, size.min(lp.offset + 64 * 1024 * 1024)).map_err(io)?;
    let line = lines.first().filter(|(o, _)| *o == lp.offset).map(|x| x.1.clone()).ok_or_else(|| bad("no complete line at that offset"))?;
    let v: Value = serde_json::from_str(&line).map_err(|_| bad("not a JSON line"))?;
    let blocks = v["message"]["content"].as_array().cloned().unwrap_or_default();
    let full = blocks.iter().find_map(|b| match b["type"].as_str() {
        Some("tool_use") if b["id"] == lp.tool_use_id.as_str() => {
            let name = b["name"].as_str().unwrap_or("");
            Some(fmt_input(name.strip_prefix("mcp__hk__").unwrap_or(name), &b["input"]))
        }
        Some("tool_result") if b["tool_use_id"] == lp.tool_use_id.as_str() => Some(result_text(&b["content"])),
        _ => None,
    });
    let full = full.ok_or_else(|| not_found(format!("no tool call or result {} on that line", lp.tool_use_id)))?;
    let (text, truncated) = cap(&full, usize::MAX, LINE_MAX);
    Ok(p::TranscriptLine { tool_use_id: lp.tool_use_id, text, truncated })
}

// ---------- run stats (the usage panel) ----------

/// Usage accumulated over a transcript's complete lines.
#[derive(Default, Clone)]
struct Acc {
    model: String,
    last_msg: String,
    input: u64,
    cache_read: u64,
    cache_write: u64,
    context: u64,
    /// Output tokens on the message-start lines (stream-json repeats the start usage).
    start_out: u64,
    /// Thinking estimates: finished messages, and the one in progress.
    est_done: u64,
    est_cur: u64,
    /// Own engine: message id → final output tokens (`system/usage`).
    exact_out: BTreeMap<String, u64>,
    turns: u32,
    calls: u32,
    errors: u32,
    pulse: Option<p::Pulse>,
    /// The `result` line: (input, output, cache read, cache write, turns, cost, window).
    result: Option<(u64, u64, u64, u64, Option<u32>, Option<f64>, Option<u64>)>,
    duration_ms: Option<u64>,
    started: std::sync::OnceLock<Option<String>>,
}

impl Acc {
    fn feed(&mut self, v: &Value) {
        let u = |x: &Value, k: &str| x.get(k).and_then(Value::as_u64).unwrap_or(0);
        match (v["type"].as_str().unwrap_or(""), v["subtype"].as_str().unwrap_or("")) {
            ("system", "init") => {
                if let Some(m) = v["model"].as_str() {
                    self.model = m.to_string();
                }
            }
            ("system", "thinking_tokens") => {
                let e = u(v, "estimated_tokens");
                if e < self.est_cur {
                    self.est_done += self.est_cur;
                }
                self.est_cur = e;
                self.pulse = Some(p::Pulse { kind: "thinking".into(), tokens: Some(e / 1000 * 1000), ..Default::default() });
            }
            ("system", "usage") => {
                let id = v["message_id"].as_str().unwrap_or("").to_string();
                self.exact_out.insert(id, u(v, "output_tokens"));
            }
            ("tool_progress", _) => {
                self.pulse = Some(p::Pulse { kind: "tool".into(), tool: v["tool_name"].as_str().map(|t| t.strip_prefix("mcp__hk__").unwrap_or(t).to_string()), secs: v["elapsed_time_seconds"].as_f64().map(|s| s as u64), ..Default::default() });
            }
            ("assistant", _) => {
                let m = &v["message"];
                if m["model"] == "<synthetic>" {
                    return;
                }
                let id = m["id"].as_str().unwrap_or("").to_string();
                if id != self.last_msg || id.is_empty() {
                    self.last_msg = id;
                    self.turns += 1;
                    let us = &m["usage"];
                    let (i, r, w) = (u(us, "input_tokens"), u(us, "cache_read_input_tokens"), u(us, "cache_creation_input_tokens"));
                    self.input += i;
                    self.cache_read += r;
                    self.cache_write += w;
                    if i + r + w > 0 {
                        self.context = i + r + w;
                    }
                    self.start_out += u(us, "output_tokens");
                }
                self.calls += m["content"].as_array().map(|a| a.iter().filter(|b| b["type"] == "tool_use").count() as u32).unwrap_or(0);
                self.pulse = None;
            }
            ("user", _) => {
                self.errors += v["message"]["content"].as_array().map(|a| a.iter().filter(|b| b["type"] == "tool_result" && b["is_error"] == true).count() as u32).unwrap_or(0);
                self.pulse = None;
            }
            ("result", _) => {
                let us = &v["usage"];
                let window = v["modelUsage"].as_object().and_then(|o| o.values().find_map(|m| m["contextWindow"].as_u64()));
                self.duration_ms = v["duration_ms"].as_u64();
                self.result = Some((u(us, "input_tokens"), u(us, "output_tokens"), u(us, "cache_read_input_tokens"), u(us, "cache_creation_input_tokens"), v["num_turns"].as_u64().map(|n| n as u32), v["total_cost_usd"].as_f64(), window));
                self.pulse = None;
            }
            _ => {}
        }
    }

    fn stats(&self, run: &str, path: &Path) -> p::RunStats {
        let dir = path.parent().unwrap_or(Path::new("."));
        let rj: Value = std::fs::read_to_string(dir.join("run.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
        let (role, _) = crate::tokens::role_of(run);
        let role = rj["role"].as_str().map(String::from).unwrap_or(role);
        // Runs from before run.json: the own engine's mcp.json runs the tool bridge.
        let engine = rj["engine"].as_str().map(String::from).or_else(|| std::fs::read_to_string(dir.join("mcp.json")).ok().map(|t| if t.contains("tool-bridge") { "own".to_string() } else { "claude".to_string() }));
        let mut limits = std::fs::read_to_string(dir.join("limits.txt")).unwrap_or_default();
        if limits.len() > 4096 {
            limits = cap(&limits, usize::MAX, 4096).0;
        }
        // The start once; the end only once the result line is in.
        let started = self.started.get_or_init(|| run_times(run, path).0).clone();
        let ended = if self.result.is_some() { run_times(run, path).1 } else { None };
        let model = if self.model.is_empty() { rj["model"].as_str().unwrap_or("").to_string() } else { self.model.clone() };
        let mut s = p::RunStats {
            model,
            effort: rj["effort"].as_str().map(String::from),
            engine,
            context_ceiling: crate::checkpoint::ceiling(&role),
            role,
            context_window: 1_000_000,
            context_tokens: self.context,
            input_tokens: self.input,
            cache_read: self.cache_read,
            cache_write: self.cache_write,
            turns: self.turns,
            tool_calls: self.calls,
            tool_errors: self.errors,
            started,
            limits,
            pulse: self.pulse.clone(),
            ..Default::default()
        };
        if !self.exact_out.is_empty() {
            s.output_tokens = self.exact_out.values().sum::<u64>() + self.est_cur * self.pulse.as_ref().is_some_and(|p| p.kind == "thinking") as u64;
            s.output_estimated = self.pulse.is_some();
        } else {
            s.output_tokens = self.start_out + self.est_done + self.est_cur;
            s.output_estimated = true;
        }
        if let Some((i, o, r, w, turns, cost, window)) = self.result {
            (s.input_tokens, s.output_tokens, s.cache_read, s.cache_write) = (i, o, r, w);
            s.output_estimated = false;
            s.final_totals = true;
            s.turns = turns.unwrap_or(s.turns);
            s.cost_usd = cost;
            s.duration_ms = self.duration_ms;
            s.context_window = window.unwrap_or(s.context_window);
            s.ended = ended;
            s.pulse = None;
        }
        s
    }
}

struct Cached {
    ino: u64,
    off: u64,
    acc: Acc,
    used: std::time::Instant,
    /// The last stats the tail published (to send only changes people can see).
    published: Option<p::RunStats>,
}

fn stats_cache() -> &'static std::sync::Mutex<BTreeMap<PathBuf, Cached>> {
    static C: std::sync::OnceLock<std::sync::Mutex<BTreeMap<PathBuf, Cached>>> = std::sync::OnceLock::new();
    C.get_or_init(Default::default)
}

const STATS_KEEP: usize = 32;
/// One step reads at most this much (a first read of a large run takes several steps).
const STATS_STEP: u64 = 8 * 1024 * 1024;

#[cfg(unix)]
fn ino_of(p: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(p).map(|m| m.ino()).unwrap_or(0)
}
#[cfg(not(unix))]
fn ino_of(_: &Path) -> u64 {
    0
}

/// The run's stats, brought up to the last complete line. `seed`: start a cache entry when
/// there is none (a read); otherwise only runs already cached are advanced (the tail).
/// Returns (stats, changed since the last `mark_published`).
fn stats_for(run: &str, path: &Path, seed: bool) -> Option<(p::RunStats, bool)> {
    let mut map = stats_cache().lock().unwrap_or_else(|e| e.into_inner());
    let ino = ino_of(path);
    let size = size_of(path);
    let stale = map.get(path).is_some_and(|c| c.ino != ino || size < c.off);
    if stale {
        map.remove(path);
    }
    if !map.contains_key(path) {
        if !seed {
            return None;
        }
        if map.len() >= STATS_KEEP {
            if let Some(k) = map.iter().min_by_key(|(_, c)| c.used).map(|(k, _)| k.clone()) {
                map.remove(&k);
            }
        }
        map.insert(path.to_path_buf(), Cached { ino, off: 0, acc: Acc::default(), used: std::time::Instant::now(), published: None });
    }
    let c = map.get_mut(path)?;
    c.used = std::time::Instant::now();
    while c.off < size {
        let end = size.min(c.off + STATS_STEP);
        let Ok((lines, after)) = lines_in(path, c.off, end) else { break };
        if after == c.off {
            // A line longer than a step, or a writer mid-line.
            if end == size {
                break;
            }
            c.off = end; // skip an oversized line rather than stall
            continue;
        }
        for (_, l) in &lines {
            if let Ok(v) = serde_json::from_str::<Value>(l) {
                c.acc.feed(&v);
            }
        }
        c.off = after;
    }
    let st = c.acc.stats(run, path);
    let changed = c.published.as_ref().map(|p| visible(p) != visible(&st)).unwrap_or(true);
    Some((st, changed))
}

/// What the panel shows, at the precision it shows it.
fn visible(s: &p::RunStats) -> (u64, u64, u64, u64, u64, u32, u32, u32, bool, Option<p::Pulse>, Option<String>) {
    let k = |x: u64| x / 1000;
    let pulse = s.pulse.clone().map(|mut p| {
        p.secs = p.secs.map(|x| x / 10 * 10);
        p
    });
    (k(s.context_tokens), k(s.input_tokens), k(s.output_tokens), k(s.cache_read), k(s.cache_write), s.turns, s.tool_calls, s.tool_errors, s.final_totals, pulse, s.ended.clone())
}

fn mark_published(path: &Path, st: &p::RunStats) {
    let mut map = stats_cache().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(c) = map.get_mut(path) {
        c.published = Some(st.clone());
    }
}

fn read_at(tp: &p::TranscriptParams, path: &Path) -> R<p::TranscriptPage> {
    let tp = tp.clone();
    let limit = tp.limit.unwrap_or(500).clamp(1, 5000);
    let io = |e: std::io::Error| super::ApiErr::new(hk_proto::codes::FAILED, format!("read {}: {e}", tp.run));
    if let Some(before) = tp.before {
        let (items, first) = read_backward(path, before, limit).map_err(io)?;
        let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        return Ok(p::TranscriptPage { slug: tp.slug, run: tp.run, items, next_offset: before.min(size), prev_offset: Some(first), size, eof: false, stats: None });
    }
    let off = tp.offset.unwrap_or(0);
    let (items, next, size) = read_forward(path, off, limit).map_err(io)?;
    Ok(p::TranscriptPage { slug: tp.slug, run: tp.run, items, next_offset: next, prev_offset: Some(off), size, eof: next >= size, stats: None })
}

// ---------- the live tail ----------

#[derive(Default)]
struct Tail {
    /// (slug, run) → (path, offset).
    runs: BTreeMap<(String, String), (PathBuf, u64)>,
    /// slug → events.jsonl offset.
    logs: BTreeMap<String, u64>,
}

fn size_of(p: &Path) -> u64 {
    std::fs::metadata(p).map(|m| m.len()).unwrap_or(0)
}

/// The offset just after the last complete line (a writer may be mid-line).
fn complete_end(p: &Path) -> u64 {
    let size = size_of(p);
    let start = size.saturating_sub(1 << 20);
    match lines_in(p, start, size) {
        Ok((_, after)) if after > start || start == 0 => after,
        _ => size,
    }
}

fn recent(p: &Path, secs: u64) -> bool {
    std::fs::metadata(p).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).map(|e| e.as_secs() < secs).unwrap_or(false)
}

impl Tail {
    /// Discover runs and logs. First discovery starts at the end (history is read with
    /// `transcript.read`); runs that appear later start at 0.
    fn scan(&mut self, api: &Api, first: bool) {
        for slug in api.slugs() {
            let Ok(ws) = api.ws(&slug) else { continue };
            self.logs.entry(slug.clone()).or_insert_with(|| complete_end(&ws.events()));
            for (run, path) in crate::tokens::transcripts(&ws) {
                let key = (slug.clone(), run);
                if self.runs.contains_key(&key) {
                    continue;
                }
                if !first && !recent(&path, 3600) {
                    continue;
                }
                let off = if first { complete_end(&path) } else { 0 };
                self.runs.insert(key, (path, off));
            }
        }
        // Forget runs idle for a day.
        self.runs.retain(|_, (p, _)| recent(p, 86400));
    }

    fn poll(&mut self, api: &Api) {
        let want_t = api.bus.has_listener(topics::TRANSCRIPT);
        for ((slug, run), (path, off)) in self.runs.iter_mut() {
            let size = size_of(path);
            if size < *off {
                *off = 0; // truncated or replaced
            }
            if size == *off {
                continue;
            }
            if !want_t {
                *off = size;
                continue;
            }
            let Ok((items, next, _)) = read_forward(path, *off, 2000) else { continue };
            if next == *off {
                continue;
            }
            *off = next;
            // Stats for runs someone has opened (a read seeded them): sent with the items, or
            // alone when only what the panel shows changed (thinking, a tool's heartbeat).
            let stats = stats_for(run, path, false).filter(|(_, ch)| *ch || !items.is_empty()).map(|(st, _)| st);
            let mut items = items;
            fill_ts(&mut items, None);
            if items.iter().any(|i| i.ts.is_none()) {
                let now = super::now_s();
                for i in items.iter_mut().filter(|i| i.ts.is_none()) {
                    i.ts = Some(now.clone());
                }
            }
            if !items.is_empty() || stats.is_some() {
                if let Some(st) = &stats {
                    mark_published(path, st);
                }
                let data = serde_json::to_value(p::TranscriptEvent { run: run.clone(), next_offset: next, items, stats }).unwrap_or_default();
                api.publish(topics::TRANSCRIPT, kinds::TRANSCRIPT_ITEM, Some(slug), data);
            }
        }
        let want_l = api.bus.has_listener(topics::LOG);
        for (slug, off) in self.logs.iter_mut() {
            let path = api.home.join("comps").join(slug.as_str()).join("events.jsonl");
            let size = size_of(&path);
            if size < *off {
                *off = 0;
            }
            if size == *off {
                continue;
            }
            if !want_l {
                *off = size;
                continue;
            }
            let Ok((lines, after)) = lines_in(&path, *off, size.min(*off + MAX_CHUNK)) else { continue };
            *off = after;
            for (_, l) in lines {
                if let Ok(v) = serde_json::from_str::<Value>(&l) {
                    let kind = v["kind"].as_str().unwrap_or("event").to_string();
                    api.publish(topics::LOG, &kind, Some(slug), serde_json::json!({"ts": v["ts"], "data": v["data"]}));
                }
            }
        }
    }
}

pub async fn tail_loop(api: Arc<Api>) {
    let mut t = Tail::default();
    t.scan(&api, true);
    let mut tick: u64 = 0;
    loop {
        tokio::time::sleep(api.cfg.tail_every).await;
        tick += 1;
        if tick % 10 == 0 {
            t.scan(&api, false);
        }
        t.poll(&api);
    }
}

/// For tests: one scan + poll pass.
#[cfg(test)]
pub struct TestTail(Tail);

#[cfg(test)]
impl TestTail {
    pub fn new(api: &Api) -> TestTail {
        let mut t = Tail::default();
        t.scan(api, true);
        TestTail(t)
    }
    pub fn tick(&mut self, api: &Api) {
        self.0.scan(api, false);
        self.0.poll(api);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn acc(lines: &[Value]) -> Acc {
        let mut a = Acc::default();
        for l in lines {
            a.feed(l);
        }
        a
    }

    fn asst(id: &str, blocks: Value, usage: Value) -> Value {
        json!({"type": "assistant", "message": {"id": id, "role": "assistant", "content": blocks, "usage": usage}})
    }

    #[test]
    fn cap_cuts_lines_and_bytes() {
        assert_eq!(cap("a\nb\nc\n", 2, 100), ("a\nb".into(), true));
        assert_eq!(cap("a\nb", 2, 100), ("a\nb".into(), false));
        let (t, more) = cap(&"é".repeat(10), 30, 5);
        assert_eq!((t.as_str(), more), ("éé", true), "cut on a char boundary");
    }

    #[test]
    fn inputs_read_like_the_call() {
        assert_eq!(fmt_input("Bash", &json!({"command": "ls -la", "description": "List"})), "# List\nls -la");
        assert_eq!(fmt_input("Edit", &json!({"file_path": "a.py", "old_string": "x = 1", "new_string": "x = 2\ny = 3"})), "a.py\n- x = 1\n+ x = 2\n+ y = 3");
        assert_eq!(fmt_input("Read", &json!({"file_path": "a.py", "offset": 10, "limit": 5})), "a.py  (lines 10–14)");
        assert_eq!(fmt_input("goal_show", &json!({})), "");
        assert!(fmt_input("ledger_query", &json!({"exp": "e1"})).contains("\"exp\": \"e1\""));
    }

    /// Claude Code (Opus 5.5): hidden thinking, a failed call, heartbeats, the result.
    #[test]
    fn claude_engine_lines() {
        let think = json!({"type": "assistant", "thinking_duration_ms": 41000, "message": {"id": "m1", "role": "assistant", "content": [{"type": "thinking", "thinking": "", "signature": "x"}], "usage": {}}});
        let it = normalize(&think.to_string(), 0);
        assert_eq!(it.len(), 1);
        assert_eq!(it[0].body, p::ItemBody::Thinking { text: String::new(), ms: Some(41000) });
        let long: String = (1..=50).map(|i| format!("row {i}\n")).collect();
        let res = json!({"type": "user", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "is_error": true, "content": [{"type": "text", "text": long}]}]}});
        let p::ItemBody::ToolResult { text, more, is_error, .. } = &normalize(&res.to_string(), 0)[0].body else { panic!() };
        assert!(*is_error && *more && text.lines().count() == 30);
        // Thinking estimates, two messages, a heartbeat, a failed call.
        let tt = |e: u64| json!({"type": "system", "subtype": "thinking_tokens", "estimated_tokens": e});
        let u1 = json!({"input_tokens": 2, "cache_creation_input_tokens": 7000, "cache_read_input_tokens": 0, "output_tokens": 8});
        let u2 = json!({"input_tokens": 3, "cache_creation_input_tokens": 500, "cache_read_input_tokens": 7000, "output_tokens": 5});
        let call = json!([{"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "x"}}]);
        let mut a = acc(&[
            json!({"type": "system", "subtype": "init", "model": "claude-opus-5-5"}),
            tt(1000),
            tt(2500),
            asst("m1", json!([{"type": "thinking", "thinking": ""}]), u1.clone()),
            asst("m1", call.clone(), u1),
            json!({"type": "tool_progress", "tool_name": "Bash", "elapsed_time_seconds": 31.2}),
        ]);
        let path = Path::new("/nonexistent/adapter_author-20261206-090715/transcript.jsonl");
        let s = a.stats("adapter_author-20261206-090715", path);
        assert_eq!((s.turns, s.tool_calls, s.context_tokens, s.cache_write), (1, 1, 7002, 7000), "one message counted once");
        assert_eq!(s.pulse, Some(p::Pulse { kind: "tool".into(), tool: Some("Bash".into()), secs: Some(31), tokens: None }));
        assert_eq!((s.output_tokens, s.output_estimated), (8 + 2500, true));
        assert_eq!(s.context_ceiling, crate::checkpoint::ceiling("adapter_author"));
        a.feed(&res);
        a.feed(&tt(400)); // a new message's thinking: the last estimate is kept
        let s = a.stats("adapter_author-20261206-090715", path);
        assert_eq!(s.tool_errors, 1);
        assert_eq!(s.pulse.as_ref().and_then(|p| p.tokens), Some(0));
        assert_eq!(s.output_tokens, 8 + 2500 + 400);
        a.feed(&asst("m2", json!([{"type": "text", "text": "done"}]), u2));
        let s = a.stats("adapter_author-20261206-090715", path);
        assert_eq!((s.turns, s.context_tokens, s.input_tokens, s.cache_read, s.pulse), (2, 7503, 5, 7000, None));
        a.feed(&json!({"type": "result", "subtype": "success", "num_turns": 2, "total_cost_usd": 0.5, "duration_ms": 31000, "usage": {"input_tokens": 5, "output_tokens": 3100, "cache_read_input_tokens": 7000, "cache_creation_input_tokens": 7500}, "modelUsage": {"claude-opus-5-5": {"contextWindow": 1000000}}}));
        let s = a.stats("adapter_author-20261206-090715", path);
        assert_eq!((s.output_tokens, s.output_estimated, s.final_totals, s.cache_write, s.cost_usd), (3100, false, true, 7500, Some(0.5)));
        assert_eq!(s.duration_ms, Some(31000));
    }

    /// The own engine: plain built-in names, hk tools without the prefix, exact output from
    /// `system/usage`, cleared tool results as a note.
    #[test]
    fn own_engine_lines() {
        let l = asst("m1", json!([{"type": "tool_use", "id": "a", "name": "Bash", "input": {"command": "ls"}}, {"type": "tool_use", "id": "b", "name": "mcp__hk__goal_show", "input": {}}]), json!({"input_tokens": 10}));
        let it = normalize(&l.to_string(), 0);
        let names: Vec<&str> = it.iter().map(|i| match &i.body { p::ItemBody::ToolCall { name, .. } => name.as_str(), _ => "" }).collect();
        assert_eq!(names, ["Bash", "goal_show"]);
        let clear = json!({"type": "system", "subtype": "clear", "from": 120000, "to": 30000});
        assert!(matches!(&normalize(&clear.to_string(), 0)[0].body, p::ItemBody::Note { text } if text.contains("120000 → 30000")));
        let a = acc(&[l, json!({"type": "system", "subtype": "usage", "message_id": "m1", "output_tokens": 640})]);
        let s = a.stats("strategist-20261206-090000", Path::new("/nonexistent/x/transcript.jsonl"));
        assert_eq!((s.output_tokens, s.output_estimated, s.tool_calls), (640, false, 2));
    }

    /// The cache read in steps (a writer mid-line, more lines later) equals one full read, and
    /// a replaced file starts over.
    #[test]
    fn stats_cache_is_incremental() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("auditor-20261206-100000");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("limits.txt"), "profile default: 4 cores\n").unwrap();
        std::fs::write(dir.join("run.json"), r#"{"role":"auditor","model":"claude-sonnet-5-5","effort":"high","engine":"own"}"#).unwrap();
        let path = dir.join("transcript.jsonl");
        let lines: Vec<String> = vec![
            json!({"type": "system", "subtype": "init", "model": "claude-sonnet-5-5"}).to_string(),
            asst("m1", json!([{"type": "tool_use", "id": "a", "name": "Read", "input": {"file_path": "x"}}]), json!({"input_tokens": 100, "cache_read_input_tokens": 900})).to_string(),
            json!({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "a", "content": "ok"}]}}).to_string(),
            asst("m2", json!([{"type": "text", "text": "fine"}]), json!({"input_tokens": 50, "cache_read_input_tokens": 1000})).to_string(),
        ];
        let all = lines.join("\n") + "\n";
        let cut = all.len() - 20; // mid-way through the last line
        std::fs::write(&path, &all[..cut]).unwrap();
        let run = "auditor-20261206-100000";
        assert!(stats_for(run, &path, false).is_none(), "the tail never seeds");
        let (s1, changed) = stats_for(run, &path, true).unwrap();
        assert!(changed);
        assert_eq!((s1.turns, s1.tool_calls), (1, 1), "the partial line is not counted");
        assert_eq!((s1.effort.as_deref(), s1.engine.as_deref(), s1.limits.as_str()), (Some("high"), Some("own"), "profile default: 4 cores\n"));
        mark_published(&path, &s1);
        assert!(!stats_for(run, &path, false).unwrap().1, "nothing new: unchanged");
        std::fs::write(&path, &all).unwrap(); // same inode, longer
        let (s2, changed) = stats_for(run, &path, false).unwrap();
        assert!(changed);
        let full = acc(&lines.iter().map(|l| serde_json::from_str::<Value>(l).unwrap()).collect::<Vec<_>>()).stats(run, &path);
        assert_eq!(s2, full);
        assert_eq!((s2.turns, s2.context_tokens, s2.input_tokens), (2, 1050, 150));
        // Replaced by a shorter file: start over.
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, format!("{}\n", lines[0])).unwrap();
        let (s3, _) = stats_for(run, &path, true).unwrap();
        assert_eq!((s3.turns, s3.model.as_str()), (0, "claude-sonnet-5-5"));
    }
}
