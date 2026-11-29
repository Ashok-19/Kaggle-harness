//! The `/hk` command (docs/slack.md, "Commands"): one parser for `/hk …` slash commands and
//! plain-text `hk …` messages, the confirmation rule, and what each command does.
//!
//! Queries answer only the user (ephemeral). Actions leave a receipt in the channel. An action
//! that increases spend, compute limits or autonomy asks first (a Block Kit confirm dialog with
//! `style: danger`); one that reduces them takes one tap.

use crate::context;
use crate::ideas;
use crate::limits;
use crate::model::*;
use crate::notify::ws_in;
use crate::ops;
use crate::paths;
use crate::slackfmt::{self as f, Button, Level, Msg};
use crate::store;
use crate::usage;
use chrono::{DateTime, Duration, Local, NaiveTime, Utc};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Mutex;

#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    All,
    One(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Expiry {
    For(Duration),
    Until(NaiveTime),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Cmd {
    Status(Option<String>),
    Gates,
    Idea { slug: String, text: String },
    Ideas(String),
    Plan(String),
    Pause(Target),
    Resume(Target),
    Ledger { slug: String, n: usize },
    Digest(Option<String>),
    /// `usage` shows; `usage share X` sets the seven-day share.
    Usage(Option<f64>),
    /// `limits` shows; `limits <profile> [for 2h|until 18:00]` sets a temporary override.
    Limits { profile: Option<String>, expiry: Option<Expiry> },
    LimitsClear,
    Approve { slug: String, gate: String },
    Reject { slug: String, gate: String },
    Help,
    /// Not understood (the text is kept for the reply).
    Unknown(String),
}

pub const IDEA_MAX: usize = 1000;
pub const LEDGER_MAX: usize = 15;
pub const DEFAULT_OVERRIDE_H: i64 = 2;

pub const HELP: &str = "*/hk commands* (also as plain messages: `hk status`)\n\
`/hk` or `/hk status [slug]`: state of every competition, or one\n\
`/hk gates`: open gates with buttons\n\
`/hk idea <slug> <text>` · `/hk ideas <slug>` · `/hk plan <slug>`\n\
`/hk pause|resume <slug|all>` · `/hk ledger <slug> [n]` · `/hk digest [slug]`\n\
`/hk usage [share 0.5]` · `/hk limits [profile] [for 2h|until 18:00]` · `/hk limits clear`\n\
React 👍 or 👎 on a gate message, or tap its buttons.";

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
}

/// "3" and "g3" become "g003"; "g003" stays.
pub fn norm_gate(g: &str) -> Option<String> {
    let d = g.trim().trim_start_matches(|c| c == 'g' || c == 'G');
    if d.is_empty() || d.len() > 6 || !d.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some(format!("g{:0>3}", d))
}

fn slug_ok(s: &str) -> bool {
    paths::validate_slug(s).is_ok()
}

fn parse_share(s: &str) -> Option<f64> {
    let t = s.trim().trim_end_matches('%');
    let x: f64 = t.parse().ok()?;
    let x = if s.trim().ends_with('%') || x > 1.0 { x / 100.0 } else { x };
    (x > 0.0 && x <= 1.0).then_some(x)
}

fn parse_duration(s: &str) -> Option<Duration> {
    let s = s.trim().to_lowercase();
    let (num, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(s.len()));
    let n: f64 = num.parse().ok()?;
    let mins = match unit.trim() {
        "m" | "min" | "mins" | "minutes" => n,
        "h" | "hr" | "hrs" | "hour" | "hours" | "" => n * 60.0,
        "d" | "day" | "days" => n * 1440.0,
        _ => return None,
    };
    (mins >= 1.0 && mins <= 7.0 * 1440.0).then(|| Duration::minutes(mins.round() as i64))
}

/// Parse one command. Accepts `/hk …`, `hk …` and the bare verb. Never fails: anything else is
/// `Unknown`, and bad input never becomes an action.
pub fn parse(text: &str) -> Cmd {
    let t = unescape(text.trim());
    let t = t.trim_matches(|c| c == '`' || c == '*').trim();
    let after_word = |s: &'_ str| -> String { s.trim().splitn(2, char::is_whitespace).nth(1).unwrap_or("").trim().to_string() };
    let mut body = t.to_string();
    if t.split_whitespace().next().map_or(false, |w| w.eq_ignore_ascii_case("/hk") || w.eq_ignore_ascii_case("hk")) {
        body = after_word(t);
    }
    let words: Vec<&str> = body.split_whitespace().collect();
    let unknown = || Cmd::Unknown(text.trim().chars().take(80).collect());
    let verb = words.first().map(|w| w.to_lowercase()).unwrap_or_default();
    let args = if words.is_empty() { &[][..] } else { &words[1..] };
    let one_slug = |a: &[&str]| -> Option<String> { (a.len() == 1 && slug_ok(a[0])).then(|| a[0].to_string()) };
    let target = |a: &[&str]| -> Option<Target> {
        match a {
            [x] if x.eq_ignore_ascii_case("all") => Some(Target::All),
            [x] if slug_ok(x) => Some(Target::One(x.to_string())),
            _ => None,
        }
    };
    match verb.as_str() {
        "" => Cmd::Status(None),
        "help" | "?" => Cmd::Help,
        "status" => match args {
            [] => Cmd::Status(None),
            _ => one_slug(args).map(|s| Cmd::Status(Some(s))).unwrap_or_else(unknown),
        },
        "gates" => {
            if args.is_empty() {
                Cmd::Gates
            } else {
                unknown()
            }
        }
        "idea" => {
            // Keep the user's own spacing in the text.
            let rest = after_word(&body);
            let mut p = rest.splitn(2, char::is_whitespace);
            let slug = p.next().unwrap_or("").to_string();
            let body: String = p.next().unwrap_or("").trim().chars().take(IDEA_MAX).collect();
            if slug_ok(&slug) && !body.is_empty() {
                Cmd::Idea { slug, text: body }
            } else {
                unknown()
            }
        }
        "ideas" => one_slug(args).map(Cmd::Ideas).unwrap_or_else(unknown),
        "plan" => one_slug(args).map(Cmd::Plan).unwrap_or_else(unknown),
        "pause" => target(args).map(Cmd::Pause).unwrap_or_else(unknown),
        "resume" => target(args).map(Cmd::Resume).unwrap_or_else(unknown),
        "ledger" => match args {
            [s] if slug_ok(s) => Cmd::Ledger { slug: s.to_string(), n: 5 },
            [s, n] if slug_ok(s) => match n.parse::<usize>() {
                Ok(n) if n >= 1 => Cmd::Ledger { slug: s.to_string(), n: n.min(LEDGER_MAX) },
                _ => unknown(),
            },
            _ => unknown(),
        },
        "digest" => match args {
            [] => Cmd::Digest(None),
            _ => one_slug(args).map(|s| Cmd::Digest(Some(s))).unwrap_or_else(unknown),
        },
        "usage" => match args {
            [] => Cmd::Usage(None),
            [k, x] if k.eq_ignore_ascii_case("share") => parse_share(x).map(|x| Cmd::Usage(Some(x))).unwrap_or_else(unknown),
            _ => unknown(),
        },
        "limits" => match args {
            [] => Cmd::Limits { profile: None, expiry: None },
            [x] if matches!(x.to_lowercase().as_str(), "clear" | "off" | "reset") => Cmd::LimitsClear,
            [p, rest @ ..] if p.len() <= 40 && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') => {
                let expiry = match rest {
                    [] => None,
                    [k, d] if k.eq_ignore_ascii_case("for") => match parse_duration(d) {
                        Some(d) => Some(Expiry::For(d)),
                        None => return unknown(),
                    },
                    [k, d] if k.eq_ignore_ascii_case("until") => match NaiveTime::parse_from_str(d, "%H:%M") {
                        Ok(t) => Some(Expiry::Until(t)),
                        Err(_) => return unknown(),
                    },
                    _ => return unknown(),
                };
                Cmd::Limits { profile: Some(p.to_string()), expiry }
            }
            _ => unknown(),
        },
        "approve" | "reject" => {
            let (Some(slug), Some(gate), None) = (args.first(), args.get(1), args.get(2)) else { return unknown() };
            let (Some(gate), true) = (norm_gate(gate), slug_ok(slug)) else { return unknown() };
            if verb == "approve" {
                Cmd::Approve { slug: slug.to_string(), gate }
            } else {
                Cmd::Reject { slug: slug.to_string(), gate }
            }
        }
        _ => unknown(),
    }
}

/// The command as text the parser reads back (a confirm button's value).
pub fn canonical(c: &Cmd) -> String {
    let tg = |t: &Target| match t {
        Target::All => "all".to_string(),
        Target::One(s) => s.clone(),
    };
    match c {
        Cmd::Status(s) => format!("status {}", s.as_deref().unwrap_or("")).trim().to_string(),
        Cmd::Gates => "gates".into(),
        Cmd::Idea { slug, text } => format!("idea {slug} {text}"),
        Cmd::Ideas(s) => format!("ideas {s}"),
        Cmd::Plan(s) => format!("plan {s}"),
        Cmd::Pause(t) => format!("pause {}", tg(t)),
        Cmd::Resume(t) => format!("resume {}", tg(t)),
        Cmd::Ledger { slug, n } => format!("ledger {slug} {n}"),
        Cmd::Digest(s) => format!("digest {}", s.as_deref().unwrap_or("")).trim().to_string(),
        Cmd::Usage(None) => "usage".into(),
        Cmd::Usage(Some(x)) => format!("usage share {x}"),
        Cmd::Limits { profile: None, .. } => "limits".into(),
        Cmd::Limits { profile: Some(p), expiry } => match expiry {
            None => format!("limits {p}"),
            Some(Expiry::For(d)) => format!("limits {p} for {}m", d.num_minutes()),
            Some(Expiry::Until(t)) => format!("limits {p} until {}", t.format("%H:%M")),
        },
        Cmd::LimitsClear => "limits clear".into(),
        Cmd::Approve { slug, gate } => format!("approve {slug} {gate}"),
        Cmd::Reject { slug, gate } => format!("reject {slug} {gate}"),
        Cmd::Help => "help".into(),
        Cmd::Unknown(t) => t.clone(),
    }
}

/// Queries answer only you; actions change something and leave a receipt.
#[allow(dead_code)]
pub fn is_query(c: &Cmd) -> bool {
    matches!(
        c,
        Cmd::Status(_) | Cmd::Gates | Cmd::Ideas(_) | Cmd::Plan(_) | Cmd::Ledger { .. } | Cmd::Digest(_) | Cmd::Usage(None) | Cmd::Limits { profile: None, .. } | Cmd::Help | Cmd::Unknown(_)
    )
}

/// Slow commands are answered after the ack (gate decisions may submit to Kaggle; a digest of
/// every competition reads whole event logs).
pub fn is_slow(c: &Cmd) -> bool {
    matches!(c, Cmd::Approve { .. } | Cmd::Digest(_))
}

/// What the confirmation rule needs to know.
#[derive(Clone, Debug)]
pub struct Env {
    pub share: f64,
    pub limits: limits::LimitsCfg,
    pub now: DateTime<Utc>,
}

impl Env {
    pub fn load() -> Env {
        Env { share: usage::load_cfg().map(|c| c.seven_day_share).unwrap_or(0.65), limits: limits::load().unwrap_or_default(), now: Utc::now() }
    }
}

/// Some(why) when the command increases spend, compute limits or autonomy: ask first.
pub fn needs_confirm(c: &Cmd, env: &Env) -> Option<String> {
    match c {
        Cmd::Resume(Target::All) => Some("Resume every paused competition? Each one starts spending Claude usage and Kaggle quota again.".into()),
        Cmd::Usage(Some(x)) if *x > env.share + 1e-9 => Some(format!("Raise the harness's share of your seven-day Claude usage from {:.0}% to {:.0}%?", env.share * 100.0, x * 100.0)),
        Cmd::Limits { profile: Some(p), .. } => {
            let now = limits::active_at_time(&env.limits, env.now).1;
            match limits::profile(&env.limits, p) {
                Some(new) if limits::is_raise(&now, &new) => Some(format!("Raise local compute limits to profile '{}' ({})?", f::esc(p), limits::describe(&new))),
                _ => None,
            }
        }
        Cmd::LimitsClear => {
            let now = limits::active_at_time(&env.limits, env.now).1;
            let without = limits::LimitsCfg { override_: None, ..env.limits.clone() };
            let after = limits::active_at_time(&without, env.now).1;
            limits::is_raise(&now, &after).then(|| format!("End the override and go back to {}?", limits::describe(&after)))
        }
        _ => None,
    }
}

/// The ephemeral "are you sure" with a danger button carrying a confirm dialog.
pub fn confirm_prompt(c: &Cmd, why: &str) -> Reply {
    let label = match c {
        Cmd::Resume(_) => "Resume all",
        Cmd::Usage(_) => "Raise share",
        _ => "Raise limits",
    };
    let m = Msg::new(None, Level::Post, why.to_string())
        .button(Button::new(label, "run_cmd", &canonical(c)).style("danger").confirm("Are you sure?", why, label))
        .ctx("This increases spend or autonomy, so it asks first.");
    Reply::from_msg(&m)
}

// ---------- replies ----------

/// An answer: fallback text plus blocks.
#[derive(Clone, Debug, PartialEq)]
pub struct Reply {
    pub text: String,
    pub blocks: Value,
}

impl Reply {
    pub fn text(s: impl Into<String>) -> Reply {
        let s = s.into();
        Reply { blocks: json!([{"type": "section", "text": {"type": "mrkdwn", "text": s}}]), text: f::plain(s.lines().next().unwrap_or("")) }
    }

    /// A list: a headline, many lines, optional buttons (not limited to 3 lines: it was asked).
    pub fn list(head: &str, lines: &[String], buttons: &[Button]) -> Reply {
        let mut body = vec![head.to_string()];
        body.extend(lines.iter().cloned());
        let mut blocks = vec![];
        // Section text max 3000 chars: chunk.
        let mut cur = String::new();
        for l in body {
            if cur.len() + l.len() > 2800 {
                blocks.push(json!({"type": "section", "text": {"type": "mrkdwn", "text": cur}}));
                cur = String::new();
            }
            if !cur.is_empty() {
                cur.push('\n');
            }
            cur.push_str(&l);
        }
        if !cur.is_empty() {
            blocks.push(json!({"type": "section", "text": {"type": "mrkdwn", "text": cur}}));
        }
        for chunk in buttons.chunks(20) {
            let m = Msg { buttons: chunk.to_vec(), ..Msg::new(None, Level::Post, "") };
            if let Some(a) = f::render(&m, "").1.as_array().and_then(|a| a.iter().find(|b| b["type"] == "actions").cloned()) {
                blocks.push(a);
            }
        }
        Reply { text: f::plain(head), blocks: Value::Array(blocks) }
    }

    pub fn from_msg(m: &Msg) -> Reply {
        let (text, blocks) = f::render(m, "");
        Reply { text, blocks }
    }

    /// As an ack / response_url payload.
    pub fn ephemeral_json(&self, replace_original: bool) -> Value {
        json!({"response_type": "ephemeral", "text": self.text, "blocks": self.blocks, "replace_original": replace_original})
    }
}

/// What a command produced: an answer for the user and/or a receipt for the channel.
#[derive(Clone, Debug, Default)]
pub struct Out {
    pub reply: Option<Reply>,
    pub receipt: Option<Msg>,
}

impl Out {
    fn reply(r: Reply) -> Out {
        Out { reply: Some(r), receipt: None }
    }
    fn receipt(slug: Option<&str>, head: String) -> Out {
        Out { reply: None, receipt: Some(Msg::new(slug, Level::Post, head).rank(5)) }
    }
}

// ---------- how a gate was decided (for the edited gate message) ----------

static VIA: Mutex<Vec<((String, String), String)>> = Mutex::new(Vec::new());

/// Remember how a gate is about to be decided ("via 👍", "via button").
pub fn note_via(slug: &str, gate: &str, via: &str) {
    let mut v = VIA.lock().unwrap();
    v.retain(|(k, _)| k != &(slug.to_string(), gate.to_string()));
    v.push(((slug.into(), gate.into()), via.into()));
    if v.len() > 100 {
        v.remove(0);
    }
}

pub fn take_via(slug: &str, gate: &str) -> Option<String> {
    let mut v = VIA.lock().unwrap();
    let i = v.iter().position(|(k, _)| k == &(slug.to_string(), gate.to_string()))?;
    Some(v.remove(i).1)
}

// ---------- execution ----------

pub fn slugs(home: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(home.join("comps"))
        .map(|rd| rd.flatten().filter(|e| e.path().join("comp.json").exists()).map(|e| e.file_name().to_string_lossy().to_string()).collect())
        .unwrap_or_default();
    v.sort();
    v
}

fn ws_checked(home: &Path, slug: &str) -> anyhow::Result<paths::Ws> {
    let ws = ws_in(home, slug);
    anyhow::ensure!(ws.comp_json().exists(), "no competition '{slug}'");
    Ok(ws)
}

fn submissions_today(ws: &paths::Ws) -> usize {
    let today = Utc::now().date_naive();
    let logged: Vec<Value> = store::read_jsonl(&ws.root.join("submissions.jsonl")).unwrap_or_default();
    logged
        .iter()
        .filter(|v| v.get("ts").and_then(|t| serde_json::from_value::<DateTime<Utc>>(t.clone()).ok()).map_or(false, |t| t.date_naive() == today))
        .count()
}

fn gpu_hours_7d(ws: &paths::Ws, now: DateTime<Utc>) -> f64 {
    let jobs: Vec<JobRecord> = store::read_jsonl(&ws.jobs()).unwrap_or_default();
    jobs.iter().filter(|j| j.ts > now - Duration::days(7) && j.accel.to_lowercase().contains("gpu")).filter_map(|j| j.elapsed_s).fold(0.0, |a, b| a + b) / 3600.0
}

/// One status line for a competition.
pub fn status_line(ws: &paths::Ws, now: DateTime<Utc>) -> anyhow::Result<String> {
    let comp = ops::load_comp(ws)?;
    let st = context::load_state(ws)?;
    let c = f::Ctx::load(ws);
    let mut parts = vec![format!("*{}* {}{}", ws.slug, f::esc(&st.phase), if st.paused { " · *paused*" } else { "" })];
    match &st.champion {
        Some(ch) => {
            let lb = ch.lb.map(|l| format!(" / LB {}", c.sc(l))).unwrap_or_else(|| " / no LB yet".into());
            parts.push(format!("champion {} {}{lb}", ch.exp, c.sc(ch.holdout)));
            if let (Some(lb), Some(top)) = (ch.lb, st.frontier.top3_lb) {
                let g = comp.direction.gain(top, lb);
                parts.push(if g > 0.0 { format!("{} behind top 3", c.sc(g)) } else { format!("{} ahead of top 3", c.sc(-g)) });
            }
        }
        None => parts.push("no champion yet".into()),
    }
    let open = ops::gates(ws)?.values().filter(|g| g.status == GateStatus::Open).count();
    if open > 0 {
        parts.push(format!("{open} open gate{}", if open == 1 { "" } else { "s" }));
    }
    let running = crate::objstep::in_flight(ws).map(|v| v.len()).unwrap_or(0);
    if running > 0 {
        parts.push(format!("{running} Kaggle job{} running", if running == 1 { "" } else { "s" }));
    }
    parts.push(format!("GPU {:.1}h/7d", gpu_hours_7d(ws, now)));
    let left = (comp.daily_submission_cap as usize).saturating_sub(submissions_today(ws));
    parts.push(format!("{left} submission{} left today", if left == 1 { "" } else { "s" }));
    Ok(parts.join(" · "))
}

fn status(home: &Path, slug: Option<&str>) -> Reply {
    let now = Utc::now();
    let list = match slug {
        Some(s) => vec![s.to_string()],
        None => slugs(home),
    };
    if list.is_empty() {
        return Reply::text("No competitions yet.");
    }
    let mut lines = vec![];
    for s in &list {
        match ws_checked(home, s).and_then(|ws| status_line(&ws, now)) {
            Ok(l) => lines.push(l),
            Err(e) => lines.push(format!("*{s}* {}", f::esc(&format!("{e:#}")))),
        }
    }
    if let Some(s) = slug {
        if let Ok(ws) = ws_checked(home, s) {
            let st = context::load_state(&ws).unwrap_or_default();
            let c = f::Ctx::load(&ws);
            let probes: Vec<&TransferPoint> = st.transfer.iter().rev().take(3).collect();
            if probes.is_empty() {
                lines.push("No LB probes yet.".into());
            } else {
                lines.push("_Last LB probes:_".into());
                for t in probes {
                    lines.push(format!("• {} LB {} holdout {} gap {:+.*} · {}", c.exp(&t.exp), c.sc(t.lb), c.sc(t.holdout), f::precision(&c.metric), t.lb - t.holdout, f::when(t.ts)));
                }
            }
        }
    }
    let head = lines.remove(0);
    Reply::list(&head, &lines, &[])
}

fn gate_buttons(slug: &str, g: &Gate) -> Vec<Button> {
    let v = f::gate_value(slug, &g.id);
    let (a, r) = if g.kind == "plan_diff" { ("Apply now", "Veto") } else { ("Approve", "Reject") };
    vec![Button::new(&format!("{a} {}", g.id), "gate_approve", &v).style("primary"), Button::new(&format!("{r} {}", g.id), "gate_reject", &v).style("danger")]
}

/// Gates shown with their own buttons in one `/hk gates` reply (Slack allows 50 blocks).
const GATES_SHOWN: usize = 20;

/// One section per open gate with its own Approve/Reject row right under it, so a button can
/// never be mistaken for another gate's.
fn gates(home: &Path) -> Reply {
    gates_with(home, None)
}

/// The `/hk gates` list, optionally led by a note (what a tap on the list just did). A tap on
/// the list replaces it with this, so decided gates drop out and their buttons with them.
pub fn gates_with(home: &Path, note: Option<&str>) -> Reply {
    let mut open = vec![];
    for s in slugs(home) {
        let ws = ws_in(home, &s);
        for g in ops::gates(&ws).unwrap_or_default().values().filter(|g| g.status == GateStatus::Open) {
            open.push((s.clone(), g.clone()));
        }
    }
    let lead: Vec<Value> = note.map(|n| json!({"type": "context", "elements": [{"type": "mrkdwn", "text": n}]})).into_iter().collect();
    if open.is_empty() {
        let mut r = Reply::text("No open gates.");
        if !lead.is_empty() {
            let mut b = lead;
            b.extend(r.blocks.as_array().cloned().unwrap_or_default());
            r.blocks = Value::Array(b);
        }
        return r;
    }
    let head = format!("{} open gate{}", open.len(), if open.len() == 1 { "" } else { "s" });
    let mut blocks = lead;
    blocks.push(json!({"type": "section", "text": {"type": "mrkdwn", "text": head}}));
    for (s, g) in open.iter().take(GATES_SHOWN) {
        let line = format!("*{s}* {} · {}\n{} · opened {}", g.id, f::esc(&g.kind), f::esc(&f::cap(&g.summary.replace(['[', ']'], ""), 160)), f::when(g.ts));
        blocks.push(json!({"type": "section", "text": {"type": "mrkdwn", "text": line}}));
        let m = Msg { buttons: gate_buttons(s, g), ..Msg::new(None, Level::Post, "") };
        if let Some(a) = f::render(&m, "").1.as_array().and_then(|a| a.iter().find(|b| b["type"] == "actions").cloned()) {
            blocks.push(a);
        }
    }
    if open.len() > GATES_SHOWN {
        blocks.push(json!({"type": "context", "elements": [{"type": "mrkdwn", "text": format!("+{} more in the app's Inbox", open.len() - GATES_SHOWN)}]}));
    }
    Reply { text: f::plain(&head), blocks: Value::Array(blocks) }
}

fn ideas_list(home: &Path, slug: &str) -> anyhow::Result<Reply> {
    let ws = ws_checked(home, slug)?;
    let mut q: Vec<Idea> = ideas::list(&ws)?.into_iter().filter(|i| i.status == IdeaStatus::Queued).collect();
    let total = q.len();
    q.sort_by(|a, b| a.draft.priority.unwrap_or(3).cmp(&b.draft.priority.unwrap_or(3)).then(a.ts.cmp(&b.ts)));
    let mut lines: Vec<String> = q
        .iter()
        .take(5)
        .map(|i| format!("• {} p{} {}: {}", i.id, i.draft.priority.unwrap_or(3), format!("{:?}", i.source).to_lowercase(), f::esc(&f::cap(&i.draft.text, 120))))
        .collect();
    let overdue = ideas::overdue_user_ideas(&ws, Utc::now())?;
    if !overdue.is_empty() {
        lines.push(format!(":warning: {} of your ideas overdue:", overdue.len()));
        for i in overdue.iter().take(5) {
            lines.push(format!("• {} due {}: {}", i.id, i.deadline.map(f::when).unwrap_or_default(), f::esc(&f::cap(&i.draft.text, 120))));
        }
    }
    Ok(Reply::list(&format!("*{slug}* {total} queued idea{}", if total == 1 { "" } else { "s" }), &lines, &[]))
}

fn plan(home: &Path, slug: &str) -> anyhow::Result<Reply> {
    let ws = ws_checked(home, slug)?;
    let p = context::load_plan(&ws)?;
    let mut lines = vec![];
    if p.bet.is_empty() {
        lines.push("No plan set yet.".into());
    } else {
        lines.push(f::agent("Bet", &p.bet));
        if !p.champion_family.is_empty() {
            lines.push(f::agent("Family", &p.champion_family));
        }
        if !p.kill_criterion.is_empty() {
            lines.push(f::agent("Kill criterion", &p.kill_criterion));
        }
    }
    let mut buttons = vec![];
    for g in ops::gates(&ws)?.values().filter(|g| g.kind == "plan_diff" && g.status == GateStatus::Open) {
        let bet = g.data.pointer("/diff/proposed/bet").and_then(|b| b.as_str()).unwrap_or("");
        let due = g.data.get("due").and_then(|d| serde_json::from_value::<DateTime<Utc>>(d.clone()).ok());
        lines.push(format!("Pending change {}{}: {}", g.id, due.map(|d| format!(", applies {}", f::when(d))).unwrap_or_default(), f::agent("Proposed bet", bet)));
        buttons.extend(gate_buttons(slug, g));
    }
    Ok(Reply::list(&format!("*{slug}* plan"), &lines, &buttons))
}

fn ledger(home: &Path, slug: &str, n: usize) -> anyhow::Result<Reply> {
    let ws = ws_checked(home, slug)?;
    let rows: Vec<LedgerRow> = store::read_jsonl(&ws.ledger())?;
    let c = f::Ctx::load(&ws);
    let lines: Vec<String> = rows
        .iter()
        .rev()
        .take(n.min(LEDGER_MAX))
        .map(|r| {
            format!(
                "• {} {} · {}{}{} · {}",
                r.exp,
                f::idea_label(&r.idea),
                r.holdout.map(|h| c.sc(h)).unwrap_or_else(|| "-".into()),
                if r.champion { " · champion" } else { "" },
                if r.status == ExpStatus::Scored { String::new() } else { format!(" · {:?}", r.status) },
                f::when(r.ts)
            )
        })
        .collect();
    if lines.is_empty() {
        return Ok(Reply::text(format!("*{slug}* the ledger is empty.")));
    }
    Ok(Reply::list(&format!("*{slug}* last {} run{}", lines.len(), if lines.len() == 1 { "" } else { "s" }), &lines, &[]))
}

fn latest_rate(home: &Path) -> Option<RateLimit> {
    slugs(home).into_iter().filter_map(|s| context::load_state(&ws_in(home, &s)).ok()?.last_rate).last()
}

fn usage_show(home: &Path) -> Reply {
    let cfg = usage::load_cfg().unwrap_or_default();
    match latest_rate(home) {
        Some(rl) => Reply::text(f::esc(&usage::describe(&usage::Windows::from_rate_limit(&rl), &cfg, Utc::now()))),
        None => Reply::text(format!("Share {:.0}% of the seven-day window, five-hour cap {:.0}%. No usage reading yet.", cfg.seven_day_share * 100.0, cfg.five_hour_cap * 100.0)),
    }
}

fn limits_show() -> Reply {
    let c = limits::load().unwrap_or_default();
    let (name, l) = limits::active_now(&c);
    let mut lines = vec![];
    if let Some(o) = c.override_.as_ref().filter(|o| o.expires_at > Utc::now()) {
        lines.push(format!("Override until {} (set via {})", f::when(o.expires_at), f::esc(&o.set_via)));
    }
    let profiles: Vec<String> = std::iter::once("default".to_string()).chain(c.windows.iter().map(|w| w.name.clone())).collect();
    lines.push(format!("Profiles: {}", f::esc(&profiles.join(", "))));
    lines.push(f::esc(&crate::adaptive::summary_line()));
    Reply::list(&format!("Limits now: {} ({})", f::esc(&name), f::esc(&limits::describe(&l))), &lines, &[])
}

/// When an override with this expiry ends.
pub fn expiry_at(e: Option<&Expiry>, now: DateTime<Utc>) -> DateTime<Utc> {
    match e {
        None => now + Duration::hours(DEFAULT_OVERRIDE_H),
        Some(Expiry::For(d)) => now + *d,
        Some(Expiry::Until(t)) => {
            let l = now.with_timezone(&Local);
            let mut day = l.date_naive();
            if l.time() >= *t {
                day = day.succ_opt().unwrap_or(day);
            }
            day.and_time(*t).and_local_timezone(Local).earliest().map(|d| d.with_timezone(&Utc)).unwrap_or(now + Duration::hours(DEFAULT_OVERRIDE_H))
        }
    }
}

fn targets(home: &Path, t: &Target) -> Vec<String> {
    match t {
        Target::All => slugs(home),
        Target::One(s) => vec![s.clone()],
    }
}

fn set_paused(home: &Path, t: &Target, paused: bool) -> Out {
    let mut done = vec![];
    let mut errs = vec![];
    for s in targets(home, t) {
        match ws_checked(home, &s).and_then(|ws| ops::set_paused(&ws, paused)) {
            Ok(()) => done.push(s),
            Err(e) => errs.push(format!("{s}: {e:#}")),
        }
    }
    let word = if paused { "paused" } else { "resumed" };
    let mut out = if done.is_empty() { Out::default() } else { Out::receipt(None, format!("{} {word} by you", done.join(", "))) };
    if !errs.is_empty() {
        out.reply = Some(Reply::text(f::esc(&errs.join("; "))));
    } else if done.is_empty() {
        out.reply = Some(Reply::text("No competitions."));
    }
    out
}

/// Run one command. `confirmed`: the user already said yes to a confirm dialog. `via` says how
/// it arrived ("slash", "message", "button").
pub async fn exec(cmd: &Cmd, home: &Path, confirmed: bool, via: &str) -> Out {
    // Only commands that can raise anything read the usage/limits config.
    let may_raise = matches!(cmd, Cmd::Resume(Target::All) | Cmd::Usage(Some(_)) | Cmd::Limits { profile: Some(_), .. } | Cmd::LimitsClear);
    if !confirmed && may_raise {
        if let Some(why) = needs_confirm(cmd, &Env::load()) {
            return Out::reply(confirm_prompt(cmd, &why));
        }
    }
    let err = |e: anyhow::Error| Out::reply(Reply::text(f::esc(&format!("{e:#}"))));
    match cmd {
        Cmd::Help => Out::reply(Reply::text(HELP)),
        Cmd::Unknown(t) => Out::reply(Reply::text(format!("Did not understand `{}`. Try `/hk help`.", f::esc(&t.replace('`', "'"))))),
        Cmd::Status(s) => Out::reply(status(home, s.as_deref())),
        Cmd::Gates => Out::reply(gates(home)),
        Cmd::Ideas(s) => ideas_list(home, s).map(Out::reply).unwrap_or_else(err),
        Cmd::Plan(s) => plan(home, s).map(Out::reply).unwrap_or_else(err),
        Cmd::Ledger { slug, n } => ledger(home, slug, *n).map(Out::reply).unwrap_or_else(err),
        Cmd::Digest(s) => {
            let list = match s {
                Some(s) => vec![s.clone()],
                None => slugs(home),
            };
            let mut blocks = vec![];
            let mut text = vec![];
            for s in list {
                match ws_checked(home, &s).and_then(|ws| crate::digest::build_msg(&ws, Utc::now())) {
                    Ok(m) => {
                        let (t, b) = f::render(&m, "");
                        text.push(t);
                        blocks.extend(b.as_array().cloned().unwrap_or_default());
                        blocks.push(json!({"type": "divider"}));
                    }
                    Err(e) => text.push(format!("{s}: {e:#}")),
                }
            }
            blocks.pop();
            if blocks.is_empty() {
                return Out::reply(Reply::text(f::esc(&if text.is_empty() { "No competitions.".to_string() } else { text.join("\n") })));
            }
            Out::reply(Reply { text: text.join(" · "), blocks: Value::Array(blocks) })
        }
        Cmd::Usage(None) => Out::reply(usage_show(home)),
        Cmd::Usage(Some(x)) => match usage::set_share(*x) {
            Ok(before) => Out::receipt(None, format!("Claude usage share {:.0}% → {:.0}% (by you)", before * 100.0, x * 100.0)),
            Err(e) => err(e),
        },
        Cmd::Limits { profile: None, .. } => Out::reply(limits_show()),
        Cmd::Limits { profile: Some(p), expiry } => {
            let c = match limits::load() {
                Ok(c) => c,
                Err(e) => return err(e),
            };
            let Some(l) = limits::profile(&c, p) else {
                let names: Vec<String> = std::iter::once("default".to_string()).chain(c.windows.iter().map(|w| w.name.clone())).collect();
                return Out::reply(Reply::text(format!("No limits profile '{}'. Profiles: {}", f::esc(p), f::esc(&names.join(", ")))));
            };
            let until = expiry_at(expiry.as_ref(), Utc::now());
            match limits::set_override(Some(limits::Override { profile: Some(p.clone()), limits: l, expires_at: until, set_via: format!("slack {via}") })) {
                Ok((_, (_, after))) => Out::receipt(None, format!("Limits set to '{}' until {}: {}", f::esc(p), f::when(until), f::esc(&limits::describe(&after)))),
                Err(e) => err(e),
            }
        }
        Cmd::LimitsClear => match limits::set_override(None) {
            Ok((_, (name, l))) => Out::receipt(None, format!("Limits override ended; now '{}': {}", f::esc(&name), f::esc(&limits::describe(&l)))),
            Err(e) => err(e),
        },
        Cmd::Pause(t) => set_paused(home, t, true),
        Cmd::Resume(t) => set_paused(home, t, false),
        Cmd::Idea { slug, text } => {
            let ws = match ws_checked(home, slug) {
                Ok(w) => w,
                Err(e) => return err(e),
            };
            let draft = IdeaDraft { text: text.clone(), priority: Some(2), ..Default::default() };
            match ideas::add(&ws, draft, IdeaSource::User) {
                Ok(Ok(i)) => Out::receipt(
                    Some(slug),
                    format!("idea {} queued: {}{}", i.id, f::idea_label(text), i.deadline.map(|d| format!(" · due {}", f::when(d))).unwrap_or_default()),
                ),
                Ok(Err(r)) => Out::reply(Reply::text(format!("*{slug}* idea refused: {}", f::esc(&f::cap(&r.reason, 300))))),
                Err(e) => err(e),
            }
        }
        Cmd::Approve { slug, gate } | Cmd::Reject { slug, gate } => {
            let approve = matches!(cmd, Cmd::Approve { .. });
            decide(home, slug, gate, approve, via).await
        }
    }
}

/// Decide a gate, re-reading its status first (a stale button answers "already decided").
pub async fn decide(home: &Path, slug: &str, gate: &str, approve: bool, via: &str) -> Out {
    let ws = match ws_checked(home, slug) {
        Ok(w) => w,
        Err(e) => return Out::reply(Reply::text(f::esc(&format!("{e:#}")))),
    };
    match ops::gates(&ws).ok().and_then(|m| m.get(gate).cloned()) {
        None => return Out::reply(Reply::text(format!("*{slug}* has no gate {gate}."))),
        Some(g) if g.status != GateStatus::Open => {
            return Out::reply(Reply::text(format!("*{slug}* {gate} was already {} at {}.", format!("{:?}", g.status).to_lowercase(), f::when(g.ts))));
        }
        Some(_) => {}
    }
    note_via(slug, gate, via);
    match ops::gate_decide(&ws, gate, approve).await {
        // The gate message itself is edited in place (wire.rs, GateDecided).
        Ok(()) => {
            crate::api::gates::record_via(&ws, gate, &format!("Slack {via}"), if approve { "approved" } else { "rejected" });
            Out::default()
        }
        Err(e) => {
            take_via(slug, gate);
            Out::receipt(Some(slug), format!("{gate} could not be {}: {}", if approve { "approved" } else { "rejected" }, f::esc(&f::cap(&format!("{e:#}"), 200))))
        }
    }
}

/// Text answers are cached per message ts so a catch-up poll never re-runs a command.
#[derive(Default)]
pub struct Seen {
    order: std::collections::VecDeque<String>,
    set: std::collections::HashSet<String>,
    cap: usize,
}

impl Seen {
    pub fn new(cap: usize) -> Seen {
        Seen { cap, ..Default::default() }
    }
    /// True the first time a key is seen.
    pub fn first(&mut self, key: &str) -> bool {
        if key.is_empty() {
            return true;
        }
        if self.set.contains(key) {
            return false;
        }
        self.set.insert(key.to_string());
        self.order.push_back(key.to_string());
        while self.order.len() > self.cap.max(1) {
            if let Some(k) = self.order.pop_front() {
                self.set.remove(&k);
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Cmd::*;

    /// `/hk gates`: every gate has its own section with its own two buttons right under it.
    #[test]
    fn gates_reply_pairs_buttons_with_their_gate() {
        let d = tempfile::tempdir().unwrap();
        let ws = ws_in(d.path(), "c1");
        std::fs::create_dir_all(&ws.root).unwrap();
        crate::store::save_json(&ws.comp_json(), &Comp { slug: "c1".into(), competition: "c1".into(), ..Default::default() }).unwrap();
        ops::open_gate(&ws, "submit", "LB probe e0015 (holdout 0.81) [auto]", json!({})).unwrap();
        ops::open_gate(&ws, "submit", "LB probe e0016 (holdout 0.79)", json!({})).unwrap();
        let r = gates(d.path());
        let b = r.blocks.as_array().unwrap();
        assert_eq!(b.len(), 1 + 2 * 2, "head + (section, actions) per gate");
        for (i, id) in [(1, "g001"), (3, "g002")] {
            assert!(b[i]["text"]["text"].as_str().unwrap().contains(id));
            let ids: Vec<&str> = b[i + 1]["elements"].as_array().unwrap().iter().map(|e| e["text"]["text"].as_str().unwrap()).collect();
            assert!(ids.iter().all(|t| t.ends_with(id)), "{ids:?}");
        }
        assert!(!b[1]["text"]["text"].as_str().unwrap().contains("[auto]"));
    }

    #[test]
    fn parses_slash_and_plain_text_the_same() {
        for prefix in ["", "hk ", "/hk ", "HK "] {
            let p = |s: &str| parse(&format!("{prefix}{s}"));
            assert_eq!(p("status"), Status(None));
            assert_eq!(p("status titanic"), Status(Some("titanic".into())));
            assert_eq!(p("gates"), Gates);
            assert_eq!(p("pause titanic"), Pause(Target::One("titanic".into())));
            assert_eq!(p("resume all"), Resume(Target::All));
            assert_eq!(p("ideas titanic"), Ideas("titanic".into()));
            assert_eq!(p("plan titanic"), Plan("titanic".into()));
            assert_eq!(p("ledger titanic"), Ledger { slug: "titanic".into(), n: 5 });
            assert_eq!(p("ledger titanic 40"), Ledger { slug: "titanic".into(), n: 15 });
            assert_eq!(p("digest"), Digest(None));
            assert_eq!(p("usage"), Usage(None));
            assert_eq!(p("usage share 0.5"), Usage(Some(0.5)));
            assert_eq!(p("usage share 80%"), Usage(Some(0.8)));
            assert_eq!(p("limits"), Limits { profile: None, expiry: None });
            assert_eq!(p("limits night for 2h"), Limits { profile: Some("night".into()), expiry: Some(Expiry::For(Duration::hours(2))) });
            assert_eq!(p("limits night for 90m"), Limits { profile: Some("night".into()), expiry: Some(Expiry::For(Duration::minutes(90))) });
            assert_eq!(p("limits default until 18:00"), Limits { profile: Some("default".into()), expiry: Some(Expiry::Until(NaiveTime::from_hms_opt(18, 0, 0).unwrap())) });
            assert_eq!(p("limits clear"), LimitsClear);
            assert_eq!(p("approve titanic 3"), Approve { slug: "titanic".into(), gate: "g003".into() });
            assert_eq!(p("reject titanic g12"), Reject { slug: "titanic".into(), gate: "g012".into() });
            assert_eq!(p("idea titanic try a ridge stack &amp; blend <3"), Cmd::Idea { slug: "titanic".into(), text: "try a ridge stack & blend <3".into() });
            assert_eq!(p("help"), Help);
        }
        assert_eq!(parse(""), Status(None));
        assert_eq!(parse("/hk"), Status(None));
        assert_eq!(parse("`approve titanic g12`"), Approve { slug: "titanic".into(), gate: "g012".into() });
        // Ideas are capped at 1000 characters.
        let long = format!("idea titanic {}", "x".repeat(5000));
        assert!(matches!(parse(&long), Cmd::Idea { text, .. } if text.len() == IDEA_MAX));
        // Bad input never panics and never becomes an action.
        for bad in ["pause", "pause Bad Slug", "pause ../x", "idea titanic", "approve titanic", "approve titanic gX", "approve a b c d", "rm -rf /", "status Bad_Slug", "usage share 700", "usage share -1", "limits x for ever", "limits x until 25:00", "ledger titanic 0", "gates now", "limits ../etc"] {
            assert!(matches!(parse(bad), Unknown(_)), "{bad}: {:?}", parse(bad));
        }
    }

    #[test]
    fn canonical_round_trips() {
        for c in [
            Resume(Target::All),
            Usage(Some(0.8)),
            Limits { profile: Some("night".into()), expiry: Some(Expiry::For(Duration::minutes(150))) },
            Limits { profile: Some("night".into()), expiry: Some(Expiry::Until(NaiveTime::from_hms_opt(18, 30, 0).unwrap())) },
            LimitsClear,
            Pause(Target::One("titanic".into())),
            Ledger { slug: "t".into(), n: 7 },
            Approve { slug: "t".into(), gate: "g001".into() },
        ] {
            assert_eq!(parse(&canonical(&c)), c, "{}", canonical(&c));
        }
    }

    #[test]
    fn confirm_classification() {
        let hi = limits::Limits::default();
        let lo = limits::Limits { cpus: 1.0, gpu: false, ..hi.clone() };
        let cfg = limits::LimitsCfg {
            default: lo.clone(),
            windows: vec![limits::Window { name: "big".into(), days: vec![], start: "00:00".into(), end: "00:01".into(), limits: hi.clone() }],
            override_: None,
            ..Default::default()
        };
        let env = Env { share: 0.5, limits: cfg.clone(), now: Utc::now() };
        // Raising needs a yes; lowering is one tap.
        assert!(needs_confirm(&Usage(Some(0.8)), &env).is_some());
        assert!(needs_confirm(&Usage(Some(0.3)), &env).is_none());
        assert!(needs_confirm(&Usage(Some(0.5)), &env).is_none());
        assert!(needs_confirm(&Resume(Target::All), &env).is_some());
        assert!(needs_confirm(&Resume(Target::One("t".into())), &env).is_none());
        assert!(needs_confirm(&Pause(Target::All), &env).is_none());
        let at_noon = Env { now: Local::now().date_naive().and_hms_opt(12, 0, 0).unwrap().and_local_timezone(Local).unwrap().with_timezone(&Utc), ..env.clone() };
        assert!(needs_confirm(&Limits { profile: Some("big".into()), expiry: None }, &at_noon).is_some());
        assert!(needs_confirm(&Limits { profile: Some("default".into()), expiry: None }, &at_noon).is_none());
        assert!(needs_confirm(&Limits { profile: None, expiry: None }, &at_noon).is_none());
        // Ending a lowering override raises the limits again: ask.
        let mut low_now = at_noon.clone();
        low_now.limits.default = hi.clone();
        low_now.limits.override_ = Some(limits::Override { profile: None, limits: lo.clone(), expires_at: low_now.now + Duration::hours(1), set_via: "t".into() });
        assert!(needs_confirm(&LimitsClear, &low_now).is_some());
        low_now.limits.override_ = Some(limits::Override { profile: None, limits: hi.clone(), expires_at: low_now.now + Duration::hours(1), set_via: "t".into() });
        low_now.limits.default = lo;
        assert!(needs_confirm(&LimitsClear, &low_now).is_none());
        // The prompt is a danger button with a confirm dialog that runs the same command.
        let r = confirm_prompt(&Usage(Some(0.8)), "Raise?");
        let b = r.blocks.as_array().unwrap().iter().find(|b| b["type"] == "actions").unwrap();
        assert_eq!(b["elements"][0]["style"], "danger");
        assert_eq!(b["elements"][0]["confirm"]["style"], "danger");
        assert_eq!(parse(b["elements"][0]["value"].as_str().unwrap()), Usage(Some(0.8)));
        assert!(is_query(&Status(None)) && !is_query(&Pause(Target::All)) && is_slow(&Approve { slug: "t".into(), gate: "g001".into() }));
    }

    #[test]
    fn override_expiry() {
        let now = Utc::now();
        assert_eq!(expiry_at(None, now), now + Duration::hours(2));
        assert_eq!(expiry_at(Some(&Expiry::For(Duration::minutes(30))), now), now + Duration::minutes(30));
        let t = expiry_at(Some(&Expiry::Until(NaiveTime::from_hms_opt(18, 0, 0).unwrap())), now);
        assert!(t > now && t <= now + Duration::hours(24) + Duration::minutes(61));
        assert_eq!(t.with_timezone(&Local).format("%H:%M").to_string(), "18:00");
    }

    #[test]
    fn seen_dedupes_with_a_cap() {
        let mut s = Seen::new(2);
        assert!(s.first("a") && !s.first("a") && s.first("b") && s.first("c"));
        assert!(s.first("a"), "evicted after the cap");
    }

    #[tokio::test]
    async fn commands_against_a_workspace() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let ws = paths::Ws { slug: "titanic".into(), root: home.join("comps").join("titanic") };
        std::fs::create_dir_all(&ws.root).unwrap();
        let comp: Comp = serde_json::from_value(json!({
            "slug": "titanic", "competition": "titanic", "metric": "accuracy", "direction": "max",
            "scorer": "holdout", "task": "binary", "id_col": "PassengerId", "target_cols": ["Survived"],
            "train_file": "train.csv", "test_file": "test.csv", "sample_submission": "gender_submission.csv",
            "holdout_frac": 0.2, "n_folds": 5, "seed": 1, "smoke_rows": 100, "daily_submission_cap": 5,
            "target": "top 10%", "deadline": null, "out_of_scope": [], "approved": true
        }))
        .unwrap();
        store::save_json(&ws.comp_json(), &comp).unwrap();
        let st = State {
            phase: "explore".into(),
            champion: Some(Champion { exp: "e0004".into(), holdout: 0.8421, lb: Some(0.7799) }),
            frontier: Frontier { top3_lb: Some(0.81), ..Default::default() },
            transfer: vec![TransferPoint { exp: "e0004".into(), holdout: 0.8421, lb: 0.7799, ts: Utc::now() }],
            ..Default::default()
        };
        store::save_json(&ws.state_json(), &st).unwrap();
        ops::open_gate(&ws, "ping", "test gate", json!({})).unwrap();
        let line = status_line(&ws, Utc::now()).unwrap();
        assert!(line.starts_with("*titanic* explore · champion e0004 0.8421 / LB 0.7799 · 0.0301 behind top 3 · 1 open gate · GPU 0.0h/7d · 5 submissions left today"), "{line}");
        let r = exec(&Status(Some("titanic".into())), home, false, "slash").await.reply.unwrap();
        let txt = r.blocks.to_string();
        assert!(txt.contains("Last LB probes") && txt.contains("gap -0.0622"), "{txt}");
        let g = exec(&Gates, home, false, "slash").await.reply.unwrap();
        assert!(g.blocks.to_string().contains("\"value\":\"titanic g001\""));
        // Pause leaves a receipt; status shows it.
        let o = exec(&Pause(Target::One("titanic".into())), home, false, "slash").await;
        assert!(o.receipt.unwrap().head.contains("titanic paused by you"));
        assert!(context::load_state(&ws).unwrap().paused);
        // Gates: decide once, then a stale click answers "already".
        let o = decide(home, "titanic", "g001", true, "via button").await;
        assert!(o.reply.is_none(), "{:?}", o.reply);
        let o = decide(home, "titanic", "g001", true, "via button").await;
        assert!(o.reply.unwrap().text.contains("already approved"));
        assert!(decide(home, "titanic", "g999", true, "x").await.reply.unwrap().text.contains("no gate"));
        // Unknown slug is an answer, not a panic.
        assert!(exec(&Ledger { slug: "nope".into(), n: 3 }, home, false, "slash").await.reply.unwrap().text.contains("no competition"));
        assert!(exec(&Ledger { slug: "titanic".into(), n: 3 }, home, false, "slash").await.reply.unwrap().text.contains("empty"));
        assert!(exec(&Unknown("blah".into()), home, false, "message").await.reply.unwrap().text.contains("Did not understand"));
    }
}
