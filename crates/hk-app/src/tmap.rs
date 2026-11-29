//! Transcript items from the socket ([`hk_proto::TranscriptItem`]) → hk-ui transcript items.
//!
//! Assistant text streams into one tail item (`stream_append`, batched to ~10 updates/s by the
//! backend's `StreamBatcher`); a tool call ends the stream and shows as one muted line whose
//! detail is filled in when its result arrives; a run's end is a result card.

use hk_proto::ItemBody;
use hk_ui::{Card, ItemContent, Tone, Transcript};
use std::collections::HashMap;

/// What one socket item does to the transcript.
#[derive(Clone, Debug, PartialEq)]
pub enum TOp {
    /// Append markdown to the streaming tail (start one if none is open).
    Stream(String),
    /// Close the streaming tail (if any).
    EndStream,
    Push(ItemContent),
    /// A tool line keyed by its tool_use_id.
    Tool { id: String, summary: String },
    /// The result of a tool line (fills its detail).
    ToolResult { id: String, summary: String, is_error: bool },
    /// When the next items were written (`TranscriptItem.ts`): items started after it carry it
    /// (the "since you last looked" divider is placed by time, not by count).
    Ts(String),
}

pub fn ops(body: &ItemBody) -> Vec<TOp> {
    match body {
        ItemBody::Text { role, text } if role == "user" => vec![TOp::EndStream, TOp::Push(ItemContent::User(text.clone()))],
        ItemBody::Text { text, .. } => {
            if text.trim().is_empty() {
                vec![]
            } else {
                vec![TOp::Stream(text.clone())]
            }
        }
        ItemBody::Thinking { .. } => vec![],
        ItemBody::Init { model, tools } => vec![TOp::EndStream, TOp::Push(ItemContent::Divider(format!("Session · {model} · {tools} tools")))],
        ItemBody::ToolCall { tool_use_id, name, summary } => vec![TOp::EndStream, TOp::Tool { id: tool_use_id.clone(), summary: if summary.is_empty() { name.clone() } else { format!("{name} · {summary}") } }],
        ItemBody::ToolResult { tool_use_id, is_error, summary, .. } => vec![TOp::ToolResult { id: tool_use_id.clone(), summary: summary.clone(), is_error: *is_error }],
        ItemBody::Result { subtype, is_error, turns, cost_usd, duration_ms, .. } => {
            // One boxless muted line: "Run finished · 4 turns · $0.09 · 21s".
            let mut line = vec![(if *is_error { "Run failed".to_string() } else { "Run finished".to_string() }, if *is_error { Tone::Bad } else { Tone::Muted })];
            if subtype != "success" && !subtype.is_empty() {
                line.push((subtype.replace('_', " "), Tone::Muted));
            }
            if let Some(t) = turns {
                line.push((crate::ui::plural(*t as usize, "turn", "turns"), Tone::Muted));
            }
            if let Some(c) = cost_usd {
                line.push((format!("${c:.2}"), Tone::Muted));
            }
            if let Some(d) = duration_ms {
                line.push((crate::fmt::span((*d / 1000) as i64), Tone::Muted));
            }
            vec![TOp::EndStream, TOp::Push(ItemContent::Card(Card { line, fields: vec![] }))]
        }
        ItemBody::Note { text } => vec![TOp::EndStream, TOp::Push(ItemContent::Tool { summary: text.clone(), detail: String::new() })],
    }
}

#[derive(Debug, Clone)]
struct Call {
    /// "Bash · python train.py"
    summary: String,
    result: Option<String>,
    failed: bool,
}

/// Consecutive tool calls shown as one muted line ("Read 1 file, ran 2 commands").
#[derive(Debug, Clone)]
struct Group {
    idx: usize,
    calls: Vec<Call>,
}

impl Group {
    fn item(&self) -> ItemContent {
        if let [c] = self.calls.as_slice() {
            let summary = if c.failed { format!("{} · failed", c.summary) } else { c.summary.clone() };
            return ItemContent::Tool { summary, detail: c.result.clone().unwrap_or_default() };
        }
        let names: Vec<&str> = self.calls.iter().map(|c| c.summary.split(" · ").next().unwrap_or("")).collect();
        let mut summary = group_summary(&names);
        let failed = self.calls.iter().filter(|c| c.failed).count();
        if failed > 0 {
            summary.push_str(&format!(" · {failed} failed"));
        }
        // Expanded: each call's arguments, then its result.
        let detail = self
            .calls
            .iter()
            .map(|c| match &c.result {
                Some(r) if !r.is_empty() => format!("{}\n  {}", c.summary, r.lines().take(6).collect::<Vec<_>>().join("\n  ")),
                _ => c.summary.clone(),
            })
            .collect::<Vec<_>>()
            .join("\n");
        ItemContent::Tool { summary, detail }
    }
}

/// "Read 1 file, ran 2 commands" from tool names, in first-seen order.
pub fn group_summary(names: &[&str]) -> String {
    let mut parts: Vec<(&str, &str, &str, usize)> = vec![];
    for n in names {
        let (verb, one, many) = match *n {
            "Read" => ("read", "file", "files"),
            "Bash" => ("ran", "command", "commands"),
            "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => ("edited", "file", "files"),
            "Grep" | "Glob" => ("searched", "pattern", "patterns"),
            "WebFetch" | "WebSearch" => ("fetched", "page", "pages"),
            "Task" | "Agent" => ("ran", "agent", "agents"),
            _ => ("used", "tool", "tools"),
        };
        match parts.iter_mut().find(|p| p.0 == verb && p.1 == one) {
            Some(p) => p.3 += 1,
            None => parts.push((verb, one, many, 1)),
        }
    }
    let s = parts.iter().map(|(v, one, many, n)| format!("{v} {}", crate::ui::plural(*n, one, many))).collect::<Vec<_>>().join(", ");
    crate::fmt::cap(&s)
}

/// Applies [`TOp`]s to an hk-ui [`Transcript`].
#[derive(Debug, Default)]
pub struct Applier {
    stream: Option<usize>,
    /// tool_use_id → (item index, position in its group).
    tools: HashMap<String, (usize, usize)>,
    /// The tool group at the end of the transcript: consecutive calls share one line.
    group: Option<Group>,
    /// The time of the items being applied ([`TOp::Ts`]).
    ts: Option<chrono::DateTime<chrono::Utc>>,
    /// (first item index, time) each time the time moved, in order.
    marks: Vec<(usize, chrono::DateTime<chrono::Utc>)>,
}

impl Applier {
    pub fn reset(&mut self) {
        self.stream = None;
        self.tools.clear();
        self.group = None;
        self.ts = None;
        self.marks.clear();
    }

    /// The first item written after `t` (None: nothing is, or no item carries a time).
    pub fn first_after(&self, t: chrono::DateTime<chrono::Utc>) -> Option<usize> {
        self.marks.iter().find(|(_, ts)| *ts > t).map(|(i, _)| *i)
    }

    fn mark(&mut self, index: usize) {
        if let Some(ts) = self.ts {
            if self.marks.last().is_none_or(|(_, last)| *last != ts) {
                self.marks.push((index, ts));
            }
        }
    }

    pub fn apply(&mut self, t: &mut Transcript, ops: Vec<TOp>) {
        for op in ops {
            match op {
                TOp::Stream(text) => {
                    let i = match self.stream {
                        Some(i) if i < t.len() => {
                            t.stream_append(i, "\n\n");
                            i
                        }
                        _ => {
                            let i = t.stream_push();
                            self.stream = Some(i);
                            self.mark(i);
                            i
                        }
                    };
                    t.stream_append(i, &text);
                }
                TOp::EndStream => {
                    if let Some(i) = self.stream.take() {
                        if i < t.len() {
                            t.stream_end(i);
                        }
                    }
                }
                TOp::Push(c) => {
                    self.group = None;
                    self.mark(t.len());
                    t.push(c);
                }
                TOp::Tool { id, summary } => {
                    let call = Call { summary, result: None, failed: false };
                    let (len, closed) = (t.len(), self.stream.is_none());
                    match self.group.as_mut().filter(|g| g.idx + 1 == len && closed) {
                        Some(g) => {
                            g.calls.push(call);
                            self.tools.insert(id, (g.idx, g.calls.len() - 1));
                            t.replace(g.idx, g.item());
                        }
                        None => {
                            self.mark(t.len());
                            let g = Group { idx: t.len(), calls: vec![call] };
                            t.push(g.item());
                            self.tools.insert(id, (g.idx, 0));
                            self.group = Some(g);
                        }
                    }
                }
                TOp::Ts(ts) => {
                    if let Some(x) = crate::fmt::parse_ts(&ts) {
                        self.ts = Some(x);
                    }
                }
                TOp::ToolResult { id, summary, is_error } => {
                    let detail = if is_error { format!("error: {summary}") } else { summary };
                    match (self.tools.remove(&id), self.group.as_mut()) {
                        (Some((i, k)), Some(g)) if g.idx == i && i < t.len() && k < g.calls.len() => {
                            g.calls[k].result = Some(detail);
                            g.calls[k].failed = is_error;
                            t.replace(i, g.item());
                        }
                        (Some((i, _)), _) if i < t.len() => {
                            // A result for a closed group: update that line on its own.
                            if let Some(ItemContent::Tool { summary: s, .. }) = t.content(i).as_deref() {
                                let s = if is_error && !s.ends_with("failed") { format!("{s} · failed") } else { s.clone() };
                                t.replace(i, ItemContent::Tool { summary: s, detail });
                            }
                        }
                        _ => {
                            t.push(ItemContent::Tool { summary: "Tool result".into(), detail });
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mapping() {
        let txt = |r: &str, t: &str| ItemBody::Text { role: r.into(), text: t.into() };
        assert_eq!(ops(&txt("assistant", "hello")), vec![TOp::Stream("hello".into())]);
        assert!(ops(&txt("assistant", "  ")).is_empty());
        assert!(matches!(&ops(&txt("user", "hi"))[1], TOp::Push(ItemContent::User(_))));
        let call = ItemBody::ToolCall { tool_use_id: "t1".into(), name: "Bash".into(), summary: "python train.py".into() };
        assert_eq!(ops(&call), vec![TOp::EndStream, TOp::Tool { id: "t1".into(), summary: "Bash · python train.py".into() }]);
        let res = ItemBody::Result { subtype: "success".into(), is_error: false, turns: Some(12), cost_usd: Some(0.4), duration_ms: Some(65000), text: String::new() };
        let o = ops(&res);
        let TOp::Push(ItemContent::Card(c)) = &o[1] else { panic!() };
        let line: Vec<&str> = c.line.iter().map(|l| l.0.as_str()).collect();
        assert_eq!(line, ["Run finished", "12 turns", "$0.40", "1m"]);
        assert!(c.fields.is_empty() && c.line.iter().all(|l| l.1 == Tone::Muted), "boxless, muted, no green word");
    }

    #[test]
    fn consecutive_tools_group() {
        assert_eq!(group_summary(&["Read", "Bash", "Bash"]), "Read 1 file, ran 2 commands");
        let mut t = Transcript::new(hk_ui::Style::default());
        let mut a = Applier::default();
        let tool = |id: &str, s: &str| TOp::Tool { id: id.into(), summary: s.into() };
        let res = |id: &str, s: &str, e: bool| TOp::ToolResult { id: id.into(), summary: s.into(), is_error: e };
        a.apply(&mut t, vec![tool("1", "Read · a.py"), res("1", "40 lines", false), tool("2", "Bash · ls"), tool("3", "Bash · pytest"), res("3", "boom", true), res("2", "x", false)]);
        assert_eq!(t.len(), 1, "one line for the group");
        let Some(ItemContent::Tool { summary, detail }) = t.content(0).as_deref().cloned() else { panic!() };
        assert_eq!(summary, "Read 1 file, ran 2 commands · 1 failed");
        assert!(detail.contains("Bash · pytest\n  error: boom"), "{detail}");
        // Text ends the group; the next call starts a new line.
        a.apply(&mut t, vec![TOp::Stream("thinking".into()), TOp::EndStream, tool("4", "Grep · foo")]);
        assert_eq!(t.len(), 3);
        let Some(ItemContent::Tool { summary, .. }) = t.content(2).as_deref().cloned() else { panic!() };
        assert_eq!(summary, "Grep · foo");
    }

    #[test]
    fn items_carry_their_time() {
        let mut t = Transcript::new(hk_ui::Style::default());
        let mut a = Applier::default();
        let md = |s: &str| TOp::Push(ItemContent::Markdown(s.into()));
        a.apply(&mut t, vec![md("run"), TOp::Ts("2026-11-28T09:25:16.940Z".into()), md("a"), TOp::Ts("2026-11-28T09:30:00Z".into()), TOp::Stream("b".into()), TOp::EndStream, TOp::Ts("2026-11-28T09:30:00Z".into()), md("c")]);
        assert_eq!(t.len(), 4);
        let at = |s: &str| crate::fmt::parse_ts(s).unwrap();
        assert_eq!(a.first_after(at("2026-11-28T09:00:00Z")), Some(1));
        assert_eq!(a.first_after(at("2026-11-28T09:26:00Z")), Some(2), "the streamed item, not the count");
        assert_eq!(a.first_after(at("2026-11-28T10:00:00Z")), None);
        a.reset();
        assert_eq!(a.first_after(at("2026-11-28T09:00:00Z")), None);
    }

    #[test]
    fn fixture_items_map() {
        // Every transcript item in the recorded replay maps without panicking, and text streams.
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/titanic/replay.jsonl");
        let mut streamed = 0;
        let mut tools = 0;
        for l in std::fs::read_to_string(path).unwrap().lines() {
            let v: serde_json::Value = serde_json::from_str(l).unwrap();
            if v["kind"] != "transcript.item" {
                continue;
            }
            let te: hk_proto::TranscriptEvent = serde_json::from_value(v["data"].clone()).unwrap();
            for it in te.items {
                for op in ops(&it.body) {
                    match op {
                        TOp::Stream(_) => streamed += 1,
                        TOp::Tool { .. } => tools += 1,
                        _ => {}
                    }
                }
            }
        }
        assert!(streamed + tools > 0);
    }
}
