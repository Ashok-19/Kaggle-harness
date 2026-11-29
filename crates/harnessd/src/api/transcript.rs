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
                    "thinking" => {
                        let t = b["thinking"].as_str().unwrap_or("");
                        if !t.trim().is_empty() {
                            out.push(mk(i, p::ItemBody::Thinking { text: clip(t, MAX_TEXT) }));
                        }
                    }
                    "tool_use" => {
                        let name = b["name"].as_str().unwrap_or("tool").to_string();
                        let short = name.strip_prefix("mcp__hk__").unwrap_or(&name).to_string();
                        out.push(mk(i, p::ItemBody::ToolCall { tool_use_id: b["id"].as_str().unwrap_or("").into(), summary: tool_summary(&name, &b["input"]), name: short }));
                    }
                    "tool_result" => {
                        let t = result_text(&b["content"]);
                        out.push(mk(i, p::ItemBody::ToolResult { tool_use_id: b["tool_use_id"].as_str().unwrap_or("").into(), is_error: b["is_error"].as_bool().unwrap_or(false), summary: first_lines(&t, 4), bytes: t.len() as u64 }));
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
    Ok(r)
}

fn read_at(tp: &p::TranscriptParams, path: &Path) -> R<p::TranscriptPage> {
    let tp = tp.clone();
    let limit = tp.limit.unwrap_or(500).clamp(1, 5000);
    let io = |e: std::io::Error| super::ApiErr::new(hk_proto::codes::FAILED, format!("read {}: {e}", tp.run));
    if let Some(before) = tp.before {
        let (items, first) = read_backward(path, before, limit).map_err(io)?;
        let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        return Ok(p::TranscriptPage { slug: tp.slug, run: tp.run, items, next_offset: before.min(size), prev_offset: Some(first), size, eof: false });
    }
    let off = tp.offset.unwrap_or(0);
    let (items, next, size) = read_forward(path, off, limit).map_err(io)?;
    Ok(p::TranscriptPage { slug: tp.slug, run: tp.run, items, next_offset: next, prev_offset: Some(off), size, eof: next >= size })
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
            let mut items = items;
            fill_ts(&mut items, None);
            if items.iter().any(|i| i.ts.is_none()) {
                let now = super::now_s();
                for i in items.iter_mut().filter(|i| i.ts.is_none()) {
                    i.ts = Some(now.clone());
                }
            }
            if !items.is_empty() {
                let data = serde_json::to_value(p::TranscriptEvent { run: run.clone(), next_offset: next, items }).unwrap_or_default();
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
