//! How Slack messages look (docs/slack.md, "Message style"). Pure: nothing here touches the
//! network, and the disk only through `Ctx::load`.
//!
//! * The first line names the competition, what changed and the number that matters as a delta.
//!   It is also the `text` fallback (what a phone notification shows).
//! * At most 2 more lines, plus one grey context line.
//! * Experiments are written as their id plus a 3-6 word idea label.
//! * Scores use the metric's precision; times are local via `<!date^…>`.
//! * No "hk " prefixes and no brackets. Agent text is escaped, capped at 200 chars and placed
//!   under a label. Buttons only ever come from harness code.

use crate::context;
use crate::model::*;
use crate::ops::Happening;
use crate::paths::Ws;
use crate::store;
use chrono::{DateTime, Local, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;

/// Ping: @-mention, ignores quiet hours. Post: top-level, held and batched in quiet hours.
/// Thread: a reply under the competition's daily parent post (also held in quiet hours).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Ping,
    Post,
    Thread,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Confirm {
    pub title: String,
    pub text: String,
    pub confirm: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Button {
    pub text: String,
    pub action_id: String,
    pub value: String,
    /// "primary" | "danger"
    #[serde(default)]
    pub style: Option<String>,
    #[serde(default)]
    pub confirm: Option<Confirm>,
}

impl Button {
    pub fn new(text: &str, action_id: &str, value: &str) -> Button {
        Button { text: text.into(), action_id: action_id.into(), value: value.into(), style: None, confirm: None }
    }
    pub fn style(mut self, s: &str) -> Button {
        self.style = Some(s.into());
        self
    }
    pub fn confirm(mut self, title: &str, text: &str, ok: &str) -> Button {
        self.confirm = Some(Confirm { title: title.into(), text: text.into(), confirm: ok.into() });
        self
    }
}

/// One message before rendering.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Msg {
    pub slug: Option<String>,
    pub level: Level,
    /// mrkdwn, without the competition name (added by `render`).
    pub head: String,
    /// At most 2 more lines.
    #[serde(default)]
    pub lines: Vec<String>,
    #[serde(default)]
    pub context: Option<String>,
    #[serde(default)]
    pub buttons: Vec<Button>,
    /// Merge order inside a batch: lower first.
    #[serde(default)]
    pub rank: u8,
}

impl Msg {
    pub fn new(slug: Option<&str>, level: Level, head: impl Into<String>) -> Msg {
        Msg { slug: slug.map(String::from), level, head: head.into(), lines: vec![], context: None, buttons: vec![], rank: 5 }
    }
    pub fn line(mut self, l: impl Into<String>) -> Msg {
        let l = l.into();
        if !l.is_empty() {
            self.lines.push(l);
        }
        self
    }
    pub fn ctx(mut self, c: impl Into<String>) -> Msg {
        self.context = Some(c.into());
        self
    }
    pub fn rank(mut self, r: u8) -> Msg {
        self.rank = r;
        self
    }
    pub fn button(mut self, b: Button) -> Msg {
        self.buttons.push(b);
        self
    }
}

// ---------- text helpers ----------

/// Escape Slack's three control characters.
pub fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// Cap at `n` chars (with an ellipsis) after collapsing whitespace.
pub fn cap(s: &str, n: usize) -> String {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() <= n {
        s
    } else {
        format!("{}…", s.chars().take(n.saturating_sub(1)).collect::<String>())
    }
}

/// Text written by an agent: capped at 200 chars, escaped, under a label.
pub fn agent(label: &str, s: &str) -> String {
    format!("_{label}:_ {}", esc(&cap(s, 200)))
}

/// A 3-6 word label for an idea text (escaped).
pub fn idea_label(text: &str) -> String {
    let words: Vec<&str> = text
        .split(|c: char| c.is_whitespace() || c == ',' || c == ';' || c == ':' || c == '(' || c == ')' || c == '[' || c == ']')
        .filter(|w| !w.is_empty())
        .collect();
    let mut out: Vec<&str> = vec![];
    for w in &words {
        out.push(w);
        let chars: usize = out.iter().map(|x| x.len() + 1).sum();
        if out.len() >= 6 || (out.len() >= 3 && chars > 32) {
            break;
        }
    }
    esc(&cap(&out.join(" ").trim_end_matches('.').to_string(), 48))
}

/// Decimals to show for a metric.
pub fn precision(metric: &str) -> usize {
    match metric.to_ascii_lowercase().as_str() {
        "accuracy" | "auc" | "roc_auc" | "f1" | "macro_f1" | "micro_f1" | "map" | "map@k" | "kappa" | "qwk" | "r2" => 4,
        _ => 5,
    }
}

pub fn score(metric: &str, x: f64) -> String {
    format!("{x:.*}", precision(metric))
}

/// Signed gain (positive = better) at the metric's precision.
pub fn delta(metric: &str, dir: Direction, new: f64, old: f64) -> String {
    let g = dir.gain(new, old);
    let p = precision(metric);
    if g.abs() < 0.5 * 10f64.powi(-(p as i32)) {
        "±0".into()
    } else {
        format!("{g:+.p$}")
    }
}

/// A local time Slack renders in the reader's zone, with a local fallback.
pub fn when(t: DateTime<Utc>) -> String {
    let l = t.with_timezone(&Local);
    let today = Local::now().date_naive() == l.date_naive();
    let fallback = if today { l.format("%H:%M").to_string() } else { l.format("%a %d %b %H:%M").to_string() };
    let fmt = if today { "{time}" } else { "{date_short_pretty} {time}" };
    format!("<!date^{}^{fmt}|{fallback}>", t.timestamp())
}

/// The fallback text of a rendered message: plain, no mrkdwn markers or Slack tokens.
pub fn plain(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find("<!date^") {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        match (tail.find('|'), tail.find('>')) {
            (Some(p), Some(e)) if p < e => {
                out.push_str(&tail[p + 1..e]);
                rest = &tail[e + 1..];
            }
            _ => {
                out.push_str(tail);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out.replace('*', "").replace('_', " ").replace('`', "").split_whitespace().collect::<Vec<_>>().join(" ")
}

fn button_json(b: &Button) -> Value {
    let mut v = json!({
        "type": "button",
        "text": {"type": "plain_text", "text": b.text, "emoji": true},
        "action_id": b.action_id,
        "value": b.value,
    });
    if let Some(s) = &b.style {
        v["style"] = json!(s);
    }
    if let Some(c) = &b.confirm {
        v["confirm"] = json!({
            "title": {"type": "plain_text", "text": c.title},
            "text": {"type": "mrkdwn", "text": c.text},
            "confirm": {"type": "plain_text", "text": c.confirm},
            "deny": {"type": "plain_text", "text": "Cancel"},
            "style": "danger",
        });
    }
    v
}

/// Slack allows unique action ids per actions block: suffix duplicates.
fn actions_block(buttons: &[Button]) -> Value {
    let mut seen: HashMap<String, usize> = HashMap::new();
    let els: Vec<Value> = buttons
        .iter()
        .take(25)
        .map(|b| {
            let n = seen.entry(b.action_id.clone()).or_default();
            let mut v = button_json(b);
            if *n > 0 {
                v["action_id"] = json!(format!("{}#{}", b.action_id, n));
            }
            *n += 1;
            v
        })
        .collect();
    json!({"type": "actions", "elements": els})
}

/// The headline line with the competition name (and the mention for pings).
pub fn headline(m: &Msg, user: &str) -> String {
    let mention = if m.level == Level::Ping && !user.is_empty() { format!("<@{user}> ") } else { String::new() };
    match &m.slug {
        Some(s) => format!("{mention}*{s}* {}", m.head),
        None => format!("{mention}{}", m.head),
    }
}

/// (text fallback, blocks).
pub fn render(m: &Msg, user: &str) -> (String, Value) {
    let head = headline(m, user);
    let mention = if m.level == Level::Ping && !user.is_empty() { format!("<@{user}> ") } else { String::new() };
    let text = format!("{mention}{}", plain(&match &m.slug {
        Some(s) => format!("{s}: {}", m.head),
        None => m.head.clone(),
    }));
    let mut body = vec![head];
    body.extend(m.lines.iter().take(2).cloned());
    let mut blocks = vec![json!({"type": "section", "text": {"type": "mrkdwn", "text": cap_block(&body.join("\n"))}})];
    if !m.buttons.is_empty() {
        blocks.push(actions_block(&m.buttons));
    }
    if let Some(c) = &m.context {
        blocks.push(json!({"type": "context", "elements": [{"type": "mrkdwn", "text": cap_block(c)}]}));
    }
    (cap_block(&text), Value::Array(blocks))
}

/// Section text is limited to 3000 chars.
fn cap_block(s: &str) -> String {
    if s.chars().count() <= 2900 {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(2899).collect::<String>())
    }
}

/// Several messages of one competition and level within the batching window, as one message:
/// the most important headline first, the others as lines.
pub fn merge(mut ms: Vec<Msg>) -> Option<Msg> {
    if ms.is_empty() {
        return None;
    }
    if ms.len() == 1 {
        return ms.pop();
    }
    ms.sort_by_key(|m| m.rank);
    let first = ms[0].clone();
    let mut out = Msg { lines: vec![], buttons: vec![], ..first.clone() };
    let mut rest: Vec<String> = first.lines.iter().take(1).cloned().collect();
    let mut ctxs: Vec<String> = first.context.iter().cloned().collect();
    for m in &ms[1..] {
        rest.push(m.head.clone());
        if let Some(c) = &m.context {
            if !ctxs.contains(c) {
                ctxs.push(c.clone());
            }
        }
    }
    let n = rest.len();
    // Two lines at most: the second carries "and N more" when it has to.
    if n > 2 {
        let shown: Vec<String> = rest.iter().take(1).cloned().collect();
        let others: Vec<String> = rest[1..].to_vec();
        out.lines = shown;
        out.lines.push(others.join(" · "));
    } else {
        out.lines = rest;
    }
    for m in &ms {
        out.buttons.extend(m.buttons.iter().cloned());
    }
    out.context = if ctxs.is_empty() { None } else { Some(ctxs.join(" · ")) };
    Some(out)
}

// ---------- level classification for free-form notifications ----------

/// `hk <slug>: <rest>` → (slug, rest).
pub fn split_title(title: &str) -> (Option<String>, String) {
    let t = title.trim();
    if let Some(r) = t.strip_prefix("hk: ") {
        return (None, r.to_string());
    }
    let t2 = t.strip_prefix("hk ").unwrap_or(t);
    if let Some((a, b)) = t2.split_once(": ") {
        if crate::paths::validate_slug(a).is_ok() {
            return (Some(a.to_string()), b.to_string());
        }
    }
    (None, t2.trim_start_matches("hk: ").to_string())
}

/// The level of an untyped `ops::notify(title, body)`: things that need the user are pings,
/// routine housekeeping goes to the thread, the rest is a post.
pub fn classify_title(rest: &str) -> Level {
    let r = rest.to_lowercase();
    const PING: &[&str] = &["final submission", "final picks", "choose your 2 final", "worker killed", "competition not entered", "competition data changed", "data changed"];
    const THREAD: &[&str] = &["pausing", "idle", "git push refused", "git commit refused", "workspace over cap", "block lifted", "minor-gain trap", "waits for you", "loop error"];
    if PING.iter().any(|k| r.contains(k)) {
        Level::Ping
    } else if THREAD.iter().any(|k| r.contains(k)) {
        Level::Thread
    } else {
        Level::Post
    }
}

/// A free-form notification as a message. The body may contain agent text: escaped and capped.
pub fn from_notify(level: Level, title: &str, body: &str) -> Msg {
    let (slug, rest) = split_title(title);
    let head = esc(&cap(&rest.replace(['[', ']'], ""), 150));
    let mut m = Msg::new(slug.as_deref(), level, head).rank(match level {
        Level::Ping => 0,
        Level::Post => 4,
        Level::Thread => 8,
    });
    if !body.trim().is_empty() {
        // Pings carry instructions the user needs (links, names): a little more room.
        m = m.line(esc(&cap(body, if level == Level::Ping { 300 } else { 200 })));
    }
    m
}

// ---------- event messages ----------

/// What the formatter needs to know about a competition.
#[derive(Clone, Debug, Default)]
pub struct Ctx {
    pub slug: String,
    pub metric: String,
    pub direction: Option<Direction>,
    /// exp → idea text.
    pub ideas: HashMap<String, String>,
    /// exp → holdout.
    pub holdouts: HashMap<String, f64>,
    pub transfer: Vec<TransferPoint>,
    pub plan_bet: String,
    pub final_deadline: Option<DateTime<Utc>>,
}

impl Ctx {
    pub fn load(ws: &Ws) -> Ctx {
        let comp = crate::ops::load_comp(ws).ok();
        let st = context::load_state(ws).unwrap_or_default();
        let rows: Vec<LedgerRow> = store::read_jsonl(&ws.ledger()).unwrap_or_default();
        let mut ideas = HashMap::new();
        let mut holdouts = HashMap::new();
        for r in rows {
            if let Some(h) = r.holdout {
                holdouts.insert(r.exp.clone(), h);
            }
            ideas.insert(r.exp, r.idea);
        }
        let fd = comp.as_ref().and_then(|c| c.final_deadline.as_deref().or(c.deadline.as_deref()).and_then(parse_dt));
        Ctx {
            slug: ws.slug.clone(),
            metric: comp.as_ref().map(|c| c.metric.clone()).unwrap_or_default(),
            direction: comp.as_ref().map(|c| c.direction),
            ideas,
            holdouts,
            transfer: st.transfer,
            plan_bet: context::load_plan(ws).map(|p| p.bet).unwrap_or_default(),
            final_deadline: fd,
        }
    }

    fn dir(&self) -> Direction {
        self.direction.unwrap_or(Direction::Max)
    }

    /// "e0042 lgbm with target encoding"
    pub fn exp(&self, exp: &str) -> String {
        match self.ideas.get(exp) {
            Some(t) if !t.trim().is_empty() => format!("{exp} {}", idea_label(t)),
            _ => exp.to_string(),
        }
    }

    pub fn sc(&self, x: f64) -> String {
        score(&self.metric, x)
    }
}

fn parse_dt(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .map(|d| d.with_timezone(&Utc))
        .ok()
        .or_else(|| chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S").ok().map(|n| n.and_utc()))
        .or_else(|| chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S").ok().map(|n| n.and_utc()))
        .or_else(|| chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").ok().and_then(|d| d.and_hms_opt(23, 59, 0)).map(|n| n.and_utc()))
}

/// The CV→LB transfer band of an LB probe against the earlier probes: (line, warn).
pub fn transfer_band(metric: &str, earlier: &[TransferPoint], holdout: f64, lb: f64) -> (String, bool) {
    let gap = lb - holdout;
    let p = precision(metric);
    if earlier.len() < 2 {
        return (format!("CV→LB gap {gap:+.p$} (no band yet: {} earlier probe{})", earlier.len(), if earlier.len() == 1 { "" } else { "s" }), false);
    }
    let d: Vec<f64> = earlier.iter().map(|t| t.lb - t.holdout).collect();
    let m = d.iter().sum::<f64>() / d.len() as f64;
    let sd = (d.iter().map(|x| (x - m).powi(2)).sum::<f64>() / (d.len() - 1) as f64).sqrt().max(1e-4);
    let z = (gap - m) / sd;
    let warn = z.abs() > 2.0;
    let mut s = format!("CV→LB gap {gap:+.p$}, usual {m:+.p$} ± {sd:.p$} over {} probes", d.len());
    if warn {
        s = format!(":warning: {s}: {:.1}σ off, the holdout may not transfer", z.abs());
    }
    (s, warn)
}

/// The message for one happening (None: nothing to say, or it is said elsewhere).
/// Gates are handled by `gate_msg` / `gate_decided_msg`.
pub fn happening(c: &Ctx, h: &Happening) -> Option<Msg> {
    let s = Some(c.slug.as_str());
    match h {
        Happening::NewChampion { exp, holdout, previous } => {
            let d = previous.as_ref().and_then(|p| c.holdouts.get(p)).map(|p| format!(" ({})", delta(&c.metric, c.dir(), *holdout, *p))).unwrap_or_default();
            let mut m = Msg::new(s, Level::Post, format!("new champion {} holdout {}{d}", c.exp(exp), c.sc(*holdout))).rank(1);
            if let Some(p) = previous {
                m = m.ctx(format!("was {} · {}", c.exp(p), when(Utc::now())));
            } else {
                m = m.ctx(format!("first champion · {}", when(Utc::now())));
            }
            Some(m)
        }
        Happening::LbScore { exp, holdout, lb } => {
            let earlier: Vec<TransferPoint> = c.transfer.iter().filter(|t| &t.exp != exp || t.lb != *lb).cloned().collect();
            let best_before = earlier.iter().map(|t| t.lb).fold(None::<f64>, |b, x| match b {
                Some(y) if !c.dir().better(x, y) => Some(y),
                _ => Some(x),
            });
            let d = best_before.map(|b| format!(" ({} vs best LB)", delta(&c.metric, c.dir(), *lb, b))).unwrap_or_default();
            let mut m = Msg::new(s, Level::Post, format!("LB {}{d} for {}", c.sc(*lb), c.exp(exp))).rank(2);
            if let Some(ho) = holdout {
                let (band, _) = transfer_band(&c.metric, &earlier, *ho, *lb);
                m = m.line(band);
            }
            Some(m.ctx(format!("holdout {} · {}", holdout.map(|h| c.sc(h)).unwrap_or_else(|| "-".into()), when(Utc::now()))))
        }
        Happening::Submitted { exp, via, .. } => {
            let how = match via.as_str() {
                "auto" => "automatic LB probe",
                "user" => "approved by you",
                "final_default" => "final pick, default",
                "final_user" => "final pick, approved by you",
                _ => via.as_str(),
            };
            Some(Msg::new(s, Level::Thread, format!("submitted {}", c.exp(exp))).ctx(format!("{} · {}", esc(how), when(Utc::now()))).rank(6))
        }
        Happening::PlanApplied { via, .. } => {
            let what = if via == "first plan" { "first plan set".to_string() } else { format!("plan applied, {}", esc(via)) };
            let mut m = Msg::new(s, Level::Post, what).rank(3);
            if !c.plan_bet.is_empty() {
                m = m.line(agent("Bet", &c.plan_bet));
            }
            Some(m)
        }
        Happening::PhaseChanged { from, to } => {
            if from.is_none() && to == "explore" {
                return None;
            }
            let mut m = Msg::new(s, Level::Post, format!("phase *{}*{}", esc(to), from.as_ref().map(|f| format!(", was {}", esc(f))).unwrap_or_default())).rank(3);
            m = m.ctx(match c.final_deadline {
                Some(d) => format!("final deadline {}", when(d)),
                None => "final deadline not set".into(),
            });
            Some(m)
        }
        Happening::BankPruned { exps, freed_bytes } => {
            if exps.is_empty() && *freed_bytes == 0 {
                return None;
            }
            Some(Msg::new(s, Level::Thread, format!("bank pruned: {} run{}, {:.2} GB freed", exps.len(), if exps.len() == 1 { "" } else { "s" }, *freed_bytes as f64 / 1e9)).rank(9))
        }
        // Said by the audit notification (with the auditor's notes) or by the gate message.
        Happening::ChampionRevoked { .. } | Happening::FinalPicks { .. } | Happening::LedgerRow { .. } => None,
        Happening::GateOpened { .. } | Happening::GateDecided { .. } => None,
    }
}

// ---------- gates ----------

/// Gates whose approval cannot be undone: a 👍 waits 60 s.
pub fn irreversible(kind: &str) -> bool {
    matches!(kind, "submit" | "final_pick" | "mission" | "kickoff")
}

pub fn gate_value(slug: &str, gate: &str) -> String {
    format!("{slug} {gate}")
}

fn gate_due(g: &Gate) -> Option<DateTime<Utc>> {
    g.data.get("due").and_then(|d| serde_json::from_value(d.clone()).ok())
}

/// The ping for an open gate, with buttons.
pub fn gate_msg(c: &Ctx, g: &Gate) -> Msg {
    let s = Some(c.slug.as_str());
    let v = gate_value(&c.slug, &g.id);
    let summary = esc(&cap(&g.summary.replace(['[', ']'], ""), 140));
    let (head, mut lines, approve, reject): (String, Vec<String>, &str, &str) = match g.kind.as_str() {
        "submit" => {
            let exp = g.data["exp"].as_str().unwrap_or("?");
            let ho = g.data["holdout"].as_f64().map(|h| format!(" holdout {}", c.sc(h))).unwrap_or_default();
            (format!("LB probe {}{ho} needs you", c.exp(exp)), vec!["Submits to Kaggle. 👍 waits 60 s, so you can undo it by removing the reaction.".into()], "Submit", "Reject")
        }
        "plan_diff" => {
            let bet = g.data.pointer("/diff/proposed/bet").and_then(|b| b.as_str()).unwrap_or("");
            let mut l = vec![];
            if !bet.is_empty() {
                l.push(agent("Proposed bet", bet));
            }
            if let Some(d) = gate_due(g) {
                l.push(format!("Applies {} unless you veto.", when(d)));
            }
            ("plan change proposed".to_string(), l, "Apply now", "Veto")
        }
        "final_pick" => {
            let picks: Vec<String> = g.data.get("picks").and_then(|p| p.as_array()).map(|a| a.iter().filter_map(|x| x.as_str()).map(|e| c.exp(e)).collect()).unwrap_or_default();
            let mut l = vec![format!("Picks: {}", picks.join(" + "))];
            if let Some(d) = gate_due(g) {
                // Finals never apply by themselves (daemon::final_pick, finals_expired): `due` is
                // only Kaggle's deadline.
                l.push(format!("Deadline {}. Nothing is submitted unless you approve; then tick both on the Kaggle website.", when(d)));
            }
            ("choose your 2 final submissions".to_string(), l, "Submit finals", "Reject")
        }
        "mission" => ("approve the objective contract".to_string(), vec![summary.clone()], "Approve", "Reject"),
        "kickoff" => ("approve the kickoff draft".to_string(), vec![summary.clone(), "Approving writes your directions and seed ideas and starts the loop. 👍 waits 60 s.".into()], "Approve", "Reject"),
        "audit_review" => ("audit failed, review needed".to_string(), vec![agent("Claim", g.data["claim"].as_str().unwrap_or(&g.summary)), agent("Reason", g.data["reason"].as_str().unwrap_or(""))], "Acknowledge", "Reject"),
        _ => (format!("gate {} needs you", g.id), vec![summary.clone()], "Approve", "Reject"),
    };
    lines.truncate(2);
    let mut m = Msg::new(s, Level::Ping, head).rank(0);
    m.lines = lines;
    m.buttons = vec![Button::new(approve, "gate_approve", &v).style("primary"), Button::new(reject, "gate_reject", &v).style("danger")];
    m.ctx(format!("{} · {} · react 👍 or 👎 · {}", g.id, esc(&g.kind), when(g.ts)))
}

/// A gate message after its decision: no buttons, the decision in the headline.
pub fn gate_decided_msg(c: &Ctx, g: &Gate, status: GateStatus, at: DateTime<Utc>, via: &str) -> Msg {
    let mut m = gate_msg(c, g);
    let word = match status {
        GateStatus::Approved => "✓ Approved",
        GateStatus::Rejected => "✗ Rejected",
        GateStatus::Open => "Open",
    };
    m.level = Level::Post;
    m.buttons.clear();
    m.lines.truncate(1);
    let base = m.head.trim_end_matches(" needs you").to_string();
    m.head = format!("{base} · {word} {} {}", when(at), esc(via));
    m
}

/// The gate message while a 👍 waits out its 60 s.
pub fn gate_pending_msg(c: &Ctx, g: &Gate, until: DateTime<Utc>) -> Msg {
    let mut m = gate_msg(c, g);
    m.level = Level::Post;
    m.head = format!("{} · 👍 pending", m.head.trim_end_matches(" needs you"));
    m.lines = vec![format!("👍 received: goes ahead {} unless you remove the reaction.", when(until))];
    m.buttons.retain(|b| b.action_id == "gate_reject");
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> Ctx {
        let mut c = Ctx { slug: "titanic".into(), metric: "accuracy".into(), direction: Some(Direction::Max), ..Default::default() };
        c.ideas.insert("e0042".into(), "LightGBM with target encoding of cabin deck, 5 seeds".into());
        c.ideas.insert("e0040".into(), "baseline logistic regression".into());
        c.holdouts.insert("e0040".into(), 0.8300);
        c
    }

    fn tp(exp: &str, h: f64, lb: f64) -> TransferPoint {
        TransferPoint { exp: exp.into(), holdout: h, lb, ts: Utc::now() }
    }

    #[test]
    fn escaping_capping_labels() {
        assert_eq!(esc("a<b>&c"), "a&lt;b&gt;&amp;c");
        let long = "x ".repeat(300);
        let a = agent("Notes", &long);
        assert!(a.starts_with("_Notes:_ ") && a.chars().count() <= 210, "{a}");
        assert!(agent("N", "<@U123> do it").contains("&lt;@U123&gt;"));
        assert_eq!(idea_label("LightGBM with target encoding of cabin deck, 5 seeds"), "LightGBM with target encoding of");
        assert_eq!(idea_label("ridge"), "ridge");
        assert_eq!(idea_label("try <script> now"), "try &lt;script&gt; now");
        let n = idea_label("one two three four five six seven eight").split(' ').count();
        assert!((3..=6).contains(&n));
    }

    #[test]
    fn precision_and_delta() {
        assert_eq!(score("accuracy", 0.842105), "0.8421");
        assert_eq!(score("logloss", 0.4321234), "0.43212");
        assert_eq!(delta("accuracy", Direction::Max, 0.8431, 0.8419), "+0.0012");
        assert_eq!(delta("rmse", Direction::Min, 1.0, 1.1), "+0.10000");
        assert_eq!(delta("accuracy", Direction::Max, 0.8, 0.8), "±0");
    }

    #[test]
    fn dates_are_slack_tokens_with_fallback() {
        let t = Utc::now();
        let w = when(t);
        assert!(w.starts_with(&format!("<!date^{}^", t.timestamp())) && w.ends_with('>'));
        let p = plain(&format!("LB *0.8* at {w} for `e1`"));
        assert!(!p.contains("<!date") && !p.contains('*') && !p.contains('`'), "{p}");
    }

    #[test]
    fn champion_message_shape() {
        let c = ctx();
        let m = happening(&c, &Happening::NewChampion { exp: "e0042".into(), holdout: 0.8431, previous: Some("e0040".into()) }).unwrap();
        assert_eq!(m.level, Level::Post);
        let (text, blocks) = render(&m, "U1");
        assert_eq!(text, "titanic: new champion e0042 LightGBM with target encoding of holdout 0.8431 (+0.0131)");
        let sec = blocks[0]["text"]["text"].as_str().unwrap();
        assert!(sec.starts_with("*titanic* new champion e0042"), "{sec}");
        assert!(!sec.contains("<@U1>"), "posts do not mention");
        assert!(!text.contains("hk ") && !text.contains('['));
        assert!(blocks[1]["elements"][0]["text"].as_str().unwrap().starts_with("was e0040 baseline logistic regression"));
    }

    #[test]
    fn lb_message_with_transfer_band() {
        let mut c = ctx();
        c.transfer = vec![tp("e1", 0.80, 0.79), tp("e2", 0.81, 0.80), tp("e3", 0.82, 0.811)];
        let m = happening(&c, &Happening::LbScore { exp: "e0042".into(), holdout: Some(0.84), lb: 0.83 }).unwrap();
        let (text, blocks) = render(&m, "U1");
        assert!(text.starts_with("titanic: LB 0.8300 (+0.0190 vs best LB) for e0042"), "{text}");
        let sec = blocks[0]["text"]["text"].as_str().unwrap();
        assert!(sec.contains("CV→LB gap -0.0100, usual -0.0097 ± 0.0006 over 3 probes"), "{sec}");
        assert!(!sec.contains(":warning:"));
        // A big gap warns.
        let m = happening(&c, &Happening::LbScore { exp: "e0042".into(), holdout: Some(0.88), lb: 0.80 }).unwrap();
        assert!(render(&m, "U1").1[0]["text"]["text"].as_str().unwrap().contains(":warning:"));
        let (l, w) = transfer_band("accuracy", &[], 0.8, 0.79);
        assert!(!w && l.contains("no band yet"));
    }

    #[test]
    fn levels_of_events() {
        let c = ctx();
        let sub = happening(&c, &Happening::Submitted { exp: "e0042".into(), gate: "g1".into(), via: "auto".into(), message: "m".into() }).unwrap();
        assert_eq!(sub.level, Level::Thread);
        assert!(happening(&c, &Happening::PhaseChanged { from: None, to: "explore".into() }).is_none());
        let ph = happening(&c, &Happening::PhaseChanged { from: Some("explore".into()), to: "exploit".into() }).unwrap();
        assert_eq!((ph.level, render(&ph, "U").0.as_str()), (Level::Post, "titanic: phase exploit, was explore"));
        assert!(happening(&c, &Happening::FinalPicks { gate: "g".into(), picks: vec![], due: Utc::now() }).is_none());
        assert!(happening(&c, &Happening::ChampionRevoked { exp: "e".into(), restored: None }).is_none());
        let mut c2 = c.clone();
        c2.plan_bet = "Stack <GBMs> & NNs".into();
        let p = happening(&c2, &Happening::PlanApplied { gate: None, via: "first plan".into() }).unwrap();
        let sec = render(&p, "U").1[0]["text"]["text"].as_str().unwrap().to_string();
        assert!(sec.contains("first plan set") && sec.contains("_Bet:_ Stack &lt;GBMs&gt; &amp; NNs"), "{sec}");
    }

    #[test]
    fn notify_classification() {
        assert_eq!(split_title("hk titanic: worker killed"), (Some("titanic".into()), "worker killed".into()));
        assert_eq!(split_title("hk: git push refused"), (None, "git push refused".into()));
        assert_eq!(classify_title("worker killed"), Level::Ping);
        assert_eq!(classify_title("SELECT YOUR FINAL SUBMISSIONS"), Level::Ping);
        assert_eq!(classify_title("competition not entered"), Level::Ping);
        assert_eq!(classify_title("competition data changed"), Level::Ping);
        assert_eq!(classify_title("pausing"), Level::Thread);
        assert_eq!(classify_title("idle"), Level::Thread);
        assert_eq!(classify_title("git push refused"), Level::Thread);
        assert_eq!(classify_title("champion e1 revoked"), Level::Post);
        let m = from_notify(Level::Ping, "hk titanic: worker killed", "strategist failed <the> check");
        let (text, blocks) = render(&m, "U9");
        assert_eq!(text, "<@U9> titanic: worker killed");
        assert!(blocks[0]["text"]["text"].as_str().unwrap().starts_with("<@U9> *titanic* worker killed\nstrategist failed &lt;the&gt; check"));
    }

    #[test]
    fn gate_messages() {
        let c = ctx();
        let g = Gate { id: "g003".into(), kind: "submit".into(), status: GateStatus::Open, ts: Utc::now(), summary: "LB probe e0042 (holdout 0.84) [auto]".into(), data: json!({"exp": "e0042", "holdout": 0.8431}) };
        let m = gate_msg(&c, &g);
        let (text, blocks) = render(&m, "U1");
        assert_eq!(text, "<@U1> titanic: LB probe e0042 LightGBM with target encoding of holdout 0.8431 needs you");
        let acts = &blocks[1]["elements"];
        assert_eq!(acts[0]["action_id"], "gate_approve");
        assert_eq!(acts[0]["value"], "titanic g003");
        assert_eq!(acts[1]["style"], "danger");
        let d = gate_decided_msg(&c, &g, GateStatus::Approved, Utc::now(), "via 👍");
        let (t2, b2) = render(&d, "U1");
        assert!(t2.contains("✓ Approved") && t2.contains("via 👍") && !t2.contains("<@U1>"), "{t2}");
        assert!(b2.as_array().unwrap().iter().all(|b| b["type"] != "actions"));
        let pend = gate_pending_msg(&c, &g, Utc::now());
        assert!(render(&pend, "U1").1[0]["text"]["text"].as_str().unwrap().contains("unless you remove the reaction"));
        assert!(irreversible("submit") && irreversible("mission") && irreversible("final_pick") && !irreversible("plan_diff"));
    }

    #[test]
    fn final_picks_never_say_they_apply_by_themselves() {
        let c = ctx();
        let g = Gate { id: "g009".into(), kind: "final_pick".into(), status: GateStatus::Open, ts: Utc::now(), summary: "Final picks".into(), data: json!({"picks": ["e0004", "e0006"], "due": "2026-12-08T23:59:00Z"}) };
        let m = gate_msg(&c, &g);
        let all = format!("{} {}", m.head, m.lines.join(" "));
        assert!(all.contains("Deadline") && all.contains("Nothing is submitted unless you approve"), "{all}");
        assert!(!all.contains("Applied") && !all.contains("if you don't decide"), "{all}");
    }

    #[test]
    fn merging_batches() {
        let c = ctx();
        let a = happening(&c, &Happening::LbScore { exp: "e0042".into(), holdout: None, lb: 0.83 }).unwrap();
        let b = happening(&c, &Happening::NewChampion { exp: "e0042".into(), holdout: 0.8431, previous: None }).unwrap();
        let p = happening(&c, &Happening::PhaseChanged { from: Some("explore".into()), to: "exploit".into() }).unwrap();
        let m = merge(vec![a, b, p]).unwrap();
        assert!(m.head.starts_with("new champion"), "champion first: {}", m.head);
        assert!(m.lines.len() <= 2);
        let (_, blocks) = render(&m, "U");
        let sec = blocks[0]["text"]["text"].as_str().unwrap();
        assert!(sec.contains("LB 0.8300") && sec.contains("phase *exploit*"), "{sec}");
        assert!(merge(vec![]).is_none());
    }

    #[test]
    fn confirm_buttons_render_danger_dialogs() {
        let m = Msg::new(None, Level::Post, "raise?").button(Button::new("Raise", "run_cmd", "usage share 0.8").style("danger").confirm("Raise share", "More Claude use", "Raise"));
        let (_, b) = render(&m, "U");
        assert_eq!(b[1]["elements"][0]["confirm"]["style"], "danger");
        assert_eq!(b[1]["elements"][0]["value"], "usage share 0.8");
    }
}
