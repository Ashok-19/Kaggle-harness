//! Transcript items from the socket ([`hk_proto::TranscriptItem`]) → hk-ui transcript items.
//!
//! Assistant text streams into one tail item (`stream_append`, batched to ~10 updates/s by the
//! backend's `StreamBatcher`). Each tool call is its own chat line ("Bash  python train.py"),
//! like Claude desktop: it opens to its input and, once the result arrives, the result; a failed
//! call is marked and opened. Long inputs and results come capped from the service with a
//! "Show more" link (`transcript.line` fetches the rest, [`TOp::Full`]). Thinking is a line of
//! its own ("Thought for 41s"); a run's end is a result card.

use hk_proto::ItemBody;
use hk_ui::{Call, Card, ItemContent, Section, Tone, Transcript};
use std::collections::HashMap;

/// What one socket item does to the transcript.
#[derive(Clone, Debug, PartialEq)]
pub enum TOp {
    /// Append markdown to the streaming tail (start one if none is open).
    Stream(String),
    /// Close the streaming tail (if any).
    EndStream,
    Push(ItemContent),
    /// A tool call: its own line, keyed by tool_use_id. `offset`: its transcript line.
    Call { id: String, name: String, summary: String, input: String, input_more: bool, offset: u64 },
    /// The result of a call (fills its line).
    CallResult { id: String, text: String, more: bool, bytes: u64, is_error: bool, offset: u64 },
    /// "Show more" answered: the full input (`out` false) or result of a call.
    Full { id: String, out: bool, text: String },
    /// When the next items were written (`TranscriptItem.ts`): items started after it carry it
    /// (the "since you last looked" divider is placed by time, not by count).
    Ts(String),
}

/// The ops of one item (the line offset is what "Show more" asks for).
pub fn item_ops(it: &hk_proto::TranscriptItem) -> Vec<TOp> {
    ops_at(&it.body, it.offset)
}

pub fn ops(body: &ItemBody) -> Vec<TOp> {
    ops_at(body, 0)
}

/// "for 41s", "for 2m 5s".
fn took(ms: u64) -> String {
    let s = (ms + 500) / 1000;
    if s < 60 {
        format!("for {s}s")
    } else {
        format!("for {}m {}s", s / 60, s % 60)
    }
}

fn ops_at(body: &ItemBody, offset: u64) -> Vec<TOp> {
    match body {
        ItemBody::Text { role, text } if role == "user" => vec![TOp::EndStream, TOp::Push(ItemContent::User(text.clone()))],
        ItemBody::Text { text, .. } => {
            if text.trim().is_empty() {
                vec![]
            } else {
                vec![TOp::Stream(text.clone())]
            }
        }
        ItemBody::Thinking { text, ms } => {
            // Hidden thinking (Opus under Claude Code) is a plain line: nothing to open.
            let shown = !text.trim().is_empty();
            let summary = match (ms, shown) {
                (Some(ms), _) => took(*ms),
                (None, true) => crate::fmt::clip(text.lines().find(|l| !l.trim().is_empty()).unwrap_or(""), 90),
                (None, false) => String::new(),
            };
            let sections = if shown { vec![Section { label: "Thinking".into(), text: text.clone(), more: None }] } else { vec![] };
            let name = if ms.is_some() || !shown { "Thought" } else { "Thinking" };
            vec![TOp::EndStream, TOp::Push(ItemContent::Call(Call { name: name.into(), summary, note: (!shown).then(|| ("not shown".to_string(), Tone::Muted)), sections }))]
        }
        ItemBody::Init { model, tools } => vec![TOp::EndStream, TOp::Push(ItemContent::Divider(format!("Session · {model} · {tools} tools")))],
        ItemBody::ToolCall { tool_use_id, name, summary, input, input_more } => vec![TOp::EndStream, TOp::Call { id: tool_use_id.clone(), name: name.clone(), summary: summary.clone(), input: input.clone(), input_more: *input_more, offset }],
        ItemBody::ToolResult { tool_use_id, is_error, summary, bytes, text, more } => {
            // An older service sends only the first lines.
            let (text, more) = if text.is_empty() && !summary.is_empty() { (summary.clone(), *bytes as usize > summary.len()) } else { (text.clone(), *more) };
            vec![TOp::CallResult { id: tool_use_id.clone(), text, more, bytes: *bytes, is_error: *is_error, offset }]
        }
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
        ItemBody::Unknown => vec![],
    }
}

/// "12.4 KB"
fn size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

/// The "Show more" key: `more:<in|out>:<line offset>:<tool_use_id>`.
pub fn more_key(out: bool, offset: u64, id: &str) -> String {
    format!("more:{}:{offset}:{id}", if out { "out" } else { "in" })
}

/// (out, offset, tool_use_id) of a "Show more" key.
pub fn parse_more(key: &str) -> Option<(bool, u64, String)> {
    let mut it = key.splitn(4, ':');
    (it.next()? == "more").then_some(())?;
    let out = match it.next()? {
        "out" => true,
        "in" => false,
        _ => return None,
    };
    Some((out, it.next()?.parse().ok()?, it.next()?.to_string()))
}

#[derive(Debug, Clone, Default)]
struct CallSt {
    idx: usize,
    name: String,
    summary: String,
    input: String,
    input_more: bool,
    in_off: u64,
    /// (text, more, bytes, failed, line offset)
    result: Option<(String, bool, u64, bool, u64)>,
}

impl CallSt {
    fn item(&self, id: &str) -> ItemContent {
        let mut sections = vec![];
        if !self.input.is_empty() {
            sections.push(Section { label: "Input".into(), text: self.input.clone(), more: self.input_more.then(|| ("Show the full input".to_string(), more_key(false, self.in_off, id))) });
        }
        let mut note = None;
        if let Some((text, more, bytes, failed, off)) = &self.result {
            if *failed {
                note = Some(("failed".to_string(), Tone::Bad));
            }
            let label = if *failed { "Error" } else { "Result" };
            let text = if text.trim().is_empty() { "(no output)".to_string() } else { text.clone() };
            sections.push(Section { label: label.into(), text, more: more.then(|| (format!("Show all · {}", size(*bytes)), more_key(true, *off, id))) });
        }
        ItemContent::Call(Call { name: self.name.clone(), summary: self.summary.clone(), note, sections })
    }
}

/// Applies [`TOp`]s to an hk-ui [`Transcript`].
#[derive(Debug, Default)]
pub struct Applier {
    stream: Option<usize>,
    /// tool_use_id → the call's line.
    calls: HashMap<String, CallSt>,
    /// The time of the items being applied ([`TOp::Ts`]).
    ts: Option<chrono::DateTime<chrono::Utc>>,
    /// (first item index, time) each time the time moved, in order.
    marks: Vec<(usize, chrono::DateTime<chrono::Utc>)>,
}

impl Applier {
    pub fn reset(&mut self) {
        self.stream = None;
        self.calls.clear();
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

    fn end_stream(&mut self, t: &mut Transcript) {
        if let Some(i) = self.stream.take() {
            if i < t.len() {
                t.stream_end(i);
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
                TOp::EndStream => self.end_stream(t),
                TOp::Push(c) => {
                    self.end_stream(t);
                    self.mark(t.len());
                    t.push(c);
                }
                TOp::Call { id, name, summary, input, input_more, offset } => {
                    self.end_stream(t);
                    self.mark(t.len());
                    let st = CallSt { idx: t.len(), name, summary, input, input_more, in_off: offset, result: None };
                    t.push(st.item(&id));
                    self.calls.insert(id, st);
                }
                TOp::Ts(ts) => {
                    if let Some(x) = crate::fmt::parse_ts(&ts) {
                        self.ts = Some(x);
                    }
                }
                TOp::CallResult { id, text, more, bytes, is_error, offset } => {
                    let res = Some((text, more, bytes, is_error, offset));
                    match self.calls.get_mut(&id).filter(|c| c.idx < t.len()) {
                        Some(c) => {
                            c.result = res;
                            t.replace(c.idx, c.item(&id));
                            if is_error {
                                t.set_expanded(c.idx, true);
                            }
                        }
                        None => {
                            // Its call is before the page start: a line of its own.
                            self.end_stream(t);
                            let st = CallSt { idx: t.len(), name: "Result".into(), result: res, ..Default::default() };
                            t.push(st.item(&id));
                            if is_error {
                                t.set_expanded(st.idx, true);
                            }
                            self.calls.insert(id, st);
                        }
                    }
                }
                TOp::Full { id, out, text } => {
                    if let Some(c) = self.calls.get_mut(&id).filter(|c| c.idx < t.len()) {
                        if out {
                            if let Some(r) = c.result.as_mut() {
                                r.0 = text;
                                r.1 = false;
                            }
                        } else {
                            c.input = text;
                            c.input_more = false;
                        }
                        t.replace(c.idx, c.item(&id));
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
        let call = ItemBody::ToolCall { tool_use_id: "t1".into(), name: "Bash".into(), summary: "python train.py".into(), input: "python train.py".into(), input_more: false };
        assert_eq!(ops(&call), vec![TOp::EndStream, TOp::Call { id: "t1".into(), name: "Bash".into(), summary: "python train.py".into(), input: "python train.py".into(), input_more: false, offset: 0 }]);
        // Hidden thinking: one line, nothing to open.
        let TOp::Push(ItemContent::Call(c)) = &ops(&ItemBody::Thinking { text: String::new(), ms: Some(41_400) })[1] else { panic!() };
        assert_eq!((c.name.as_str(), c.summary.as_str(), c.sections.len()), ("Thought", "for 41s", 0));
        let TOp::Push(ItemContent::Call(c)) = &ops(&ItemBody::Thinking { text: "Check the metric first.\nThen...".into(), ms: None })[1] else { panic!() };
        assert_eq!((c.name.as_str(), c.summary.as_str(), c.sections.len()), ("Thinking", "Check the metric first.", 1));
        assert!(ops(&ItemBody::Unknown).is_empty());
        // An older service: the result's first lines stand in for its text.
        let old = ItemBody::ToolResult { tool_use_id: "t1".into(), is_error: false, summary: "a\nb".into(), bytes: 900, text: String::new(), more: false };
        assert!(matches!(&ops(&old)[0], TOp::CallResult { text, more: true, .. } if text == "a\nb"));
        let res = ItemBody::Result { subtype: "success".into(), is_error: false, turns: Some(12), cost_usd: Some(0.4), duration_ms: Some(65000), text: String::new() };
        let o = ops(&res);
        let TOp::Push(ItemContent::Card(c)) = &o[1] else { panic!() };
        let line: Vec<&str> = c.line.iter().map(|l| l.0.as_str()).collect();
        assert_eq!(line, ["Run finished", "12 turns", "$0.40", "1m"]);
        assert!(c.fields.is_empty() && c.line.iter().all(|l| l.1 == Tone::Muted), "boxless, muted, no green word");
    }

    #[test]
    fn one_line_per_call() {
        let mut t = Transcript::new(hk_ui::Style::default());
        let mut a = Applier::default();
        let call = |id: &str, n: &str, s: &str, more: bool| TOp::Call { id: id.into(), name: n.into(), summary: s.into(), input: s.into(), input_more: more, offset: 10 };
        let res = |id: &str, s: &str, e: bool| TOp::CallResult { id: id.into(), text: s.into(), more: s.len() > 3, bytes: 5000, is_error: e, offset: 20 };
        a.apply(&mut t, vec![call("1", "Read", "a.py", false), res("1", "40 lines", false), call("2", "Bash", "ls", false), call("3", "Bash", "pytest", true), res("3", "boom", true), res("2", "x", false)]);
        assert_eq!(t.len(), 3, "a line per call");
        let get = |t: &Transcript, i: usize| match t.content(i).as_deref().cloned() {
            Some(ItemContent::Call(c)) => c,
            x => panic!("{x:?}"),
        };
        let c = get(&t, 2);
        assert_eq!((c.name.as_str(), c.summary.as_str(), c.note.clone()), ("Bash", "pytest", Some(("failed".to_string(), Tone::Bad))));
        assert_eq!(c.sections.iter().map(|s| s.label.as_str()).collect::<Vec<_>>(), ["Input", "Error"]);
        assert_eq!(c.sections[0].more.as_ref().map(|m| m.1.as_str()), Some("more:in:10:3"));
        assert_eq!(c.sections[1].more.as_ref().map(|m| m.0.as_str()), Some("Show all · 4.9 KB"));
        let ok = get(&t, 1);
        assert!(ok.note.is_none() && ok.sections[1].text == "x" && ok.sections[1].more.is_none());
        // "Show more" answered: the full text, no link.
        a.apply(&mut t, vec![TOp::Full { id: "3".into(), out: true, text: "boom\nmore".into() }, TOp::Full { id: "3".into(), out: false, text: "pytest -x tests/".into() }]);
        let c = get(&t, 2);
        assert_eq!((c.sections[0].text.as_str(), c.sections[1].text.as_str()), ("pytest -x tests/", "boom\nmore"));
        assert!(c.sections.iter().all(|s| s.more.is_none()));
        // A result whose call is before the page: a line of its own. Text then a call: two items.
        a.apply(&mut t, vec![res("9", "orphan", false), TOp::Stream("thinking".into()), call("4", "Grep", "foo", false)]);
        assert_eq!(t.len(), 6);
        assert_eq!(get(&t, 3).name, "Result");
        assert_eq!(parse_more(&more_key(true, 77, "toolu_a:b")), Some((true, 77, "toolu_a:b".to_string())));
        assert_eq!(parse_more("more:x:1:a"), None);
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
                for op in item_ops(&it) {
                    match op {
                        TOp::Stream(_) => streamed += 1,
                        TOp::Call { .. } => tools += 1,
                        _ => {}
                    }
                }
            }
        }
        assert!(streamed + tools > 0);
    }
}
