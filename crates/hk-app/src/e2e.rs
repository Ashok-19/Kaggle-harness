//! The test-only automation hook (G51, docs/readiness-audit.md §3.4), behind the cargo feature
//! `e2e`: never in the release binary or the .deb.
//!
//! `hk-app --script FILE [--state-out FILE]` reads one step per line and feeds each into
//! [`App::update`] as the ordinary [`Msg`]s a click or a key would send, so the real reducer,
//! backend calls, confirmation dialogs and undo timers run; only hit-testing and drawing are
//! skipped (`shot` covers those). After every step it writes a JSON snapshot of the app
//! ([`state`]) to the state-out file. A failed `wait` or `assert` stops the run with exit code 1;
//! the last snapshot says why. The vocabulary is in `crates/hk-app/scripts/e2e/README.md`.
//!
//! It refuses to run against the user's real service ([`guard`]): only with an instance
//! (`--instance e2e` / `HK_INSTANCE=e2e`: unit `hk-e2e.service`, socket
//! `$XDG_RUNTIME_DIR/hk-e2e/ctl.sock`) or an explicit `--socket` with an `e2e` path component
//! (service control is off then), and never on the default instance's socket.

use crate::app::{App, Msg, Pane, Route};
use crate::data::RMsg;
use crate::model::{Conn, ServiceState};
use crate::screens::{CMsg, GMsg, IMsg, KMsg, SMsg};
use iced::Task;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How often the runner looks at the app (only while a script runs).
pub const POLL: Duration = Duration::from_millis(50);
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Debug)]
pub enum EMsg {
    Poll,
    Shot(String, iced::window::Screenshot),
}

// ---------- the script ----------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Eq,
    Ne,
    /// `~=`: the text contains the value (any element, for a list).
    Has,
    /// `!~`: no element contains the value.
    HasNot,
    Ge,
    Le,
    Gt,
    Lt,
    /// The value differs from what it was when the wait started.
    Changed,
    Exists,
    Missing,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Pred {
    pub path: String,
    pub op: Op,
    pub value: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    Nav(String),
    Select(String),
    Pane(String),
    Tab(String),
    Action(String),
    Key(String),
    Type { field: String, text: String },
    Press { name: String, args: Vec<String> },
    Gate { verb: String, slug: Option<String>, id: Option<String> },
    Tick(u32),
    Wait { pred: Pred, timeout: Duration },
    Assert(Pred),
    Sleep(Duration),
    Shot(String),
    Dump(String),
    Log(String),
    Exit,
}

/// `press` names (checked when the script is read, so a typo fails before anything runs).
pub const BUTTONS: &[&str] = &[
    "kickoff.start", "kickoff.send", "kickoff.accept", "kickoff.go", "kickoff.pick", "kickoff.tick", "kickoff.tickall", "kickoff.save", "kickoff.approve", "kickoff.reject", "kickoff.select",
    "composer.send", "confirm", "cancel", "palette", "palette.submit", "palette.close",
    "service", "release", "hold", "rescan", "doctor", "drain.stop", "drain.dismiss", "logs", "report.close",
    "pause", "resume", "pause.all", "settings.open", "settings.save", "settings.reset", "notes.save",
    "slack.save", "slack.test", "slack.ping", "git.link", "op.cancel", "undo", "toast.close", "reconnect", "menu", "escape",
    "recheck", "retry", "limits.test", "py.setup", "setup.done", "idea.add", "worker.stop",
];

/// `type` fields (a `:` suffix carries an argument: `kickoff.note:1`, `settings:daily_submission_cap`).
pub const FIELDS: &[&str] = &[
    "kickoff.url", "kickoff.slug", "kickoff.goals", "kickoff.note:", "kickoff.field:", "kickoff.own:", "composer", "palette", "settings.search", "rename", "events", "notes", "settings:", "slack.bot", "slack.app",
    "slack.channel", "slack.user", "slack.team", "slack.app_id", "slack.digest", "git:", "idea.new", "ask",
];

/// Split a line into words; "double quotes" keep spaces, `\"` and `\\` escape.
pub fn words(line: &str) -> Result<Vec<String>, String> {
    let mut out = vec![];
    let mut cur = String::new();
    let mut quoted = false;
    let mut any = false;
    let mut it = line.chars();
    while let Some(c) = it.next() {
        match c {
            '\\' if quoted => match it.next() {
                Some('n') => cur.push('\n'),
                Some(x) => cur.push(x),
                None => return Err("a line ends in \\".into()),
            },
            '"' => {
                quoted = !quoted;
                any = true;
            }
            c if c.is_whitespace() && !quoted => {
                if any || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            c => cur.push(c),
        }
    }
    if quoted {
        return Err("unclosed quote".into());
    }
    if any || !cur.is_empty() {
        out.push(cur);
    }
    Ok(out)
}

fn duration(s: &str) -> Result<Duration, String> {
    let s = s.trim();
    let (n, unit) = match s.find(|c: char| !c.is_ascii_digit() && c != '.') {
        Some(i) => (&s[..i], &s[i..]),
        None => (s, "ms"),
    };
    let n: f64 = n.parse().map_err(|_| format!("'{s}' is not a duration (500ms, 2s)"))?;
    Ok(Duration::from_secs_f64(match unit {
        "ms" => n / 1000.0,
        "s" => n,
        "m" => n * 60.0,
        _ => return Err(format!("'{s}': units are ms, s, m")),
    }))
}

const OPS: [(&str, Op); 8] = [("==", Op::Eq), ("!=", Op::Ne), ("~=", Op::Has), ("!~", Op::HasNot), (">=", Op::Ge), ("<=", Op::Le), (">", Op::Gt), ("<", Op::Lt)];

/// `path op value` (three words, or one: `toasts~=Saved`), or `path changed|exists|missing`.
pub fn parse_pred(w: &[String]) -> Result<Pred, String> {
    let unary = |path: &str, op: Op| Pred { path: path.to_string(), op, value: String::new() };
    match w {
        [p, u] if u == "changed" => Ok(unary(p, Op::Changed)),
        [p, u] if u == "exists" => Ok(unary(p, Op::Exists)),
        [p, u] if u == "missing" => Ok(unary(p, Op::Missing)),
        [p, o, v] => {
            let op = OPS.iter().find(|(s, _)| s == o).map(|x| x.1).ok_or_else(|| format!("unknown operator '{o}' (== != ~= !~ >= <= > < changed exists missing)"))?;
            Ok(Pred { path: p.clone(), op, value: v.clone() })
        }
        [one] => {
            for (s, op) in OPS {
                if let Some(i) = one.find(s) {
                    if i > 0 {
                        return Ok(Pred { path: one[..i].to_string(), op, value: one[i + s.len()..].to_string() });
                    }
                }
            }
            Err(format!("'{one}' is not a condition (path op value)"))
        }
        _ => Err("a condition is: path op value, or path changed|exists|missing".into()),
    }
}

/// One line → a step (None: blank or a `#` comment).
pub fn parse_line(line: &str) -> Result<Option<Step>, String> {
    let t = line.trim();
    if t.is_empty() || t.starts_with('#') {
        return Ok(None);
    }
    let w = words(t)?;
    let (verb, rest) = w.split_first().ok_or("empty line")?;
    let one = |what: &str| -> Result<String, String> {
        match rest {
            [x] => Ok(x.clone()),
            _ => Err(format!("{verb} takes one {what}")),
        }
    };
    let step = match verb.as_str() {
        "nav" | "open" => Step::Nav(one("route")?),
        "select" => Step::Select(one("competition slug")?),
        "pane" => {
            let p = one("pane")?;
            if p != "close" && Pane::parse(&p).is_none() {
                return Err(format!("unknown pane '{p}'"));
            }
            Step::Pane(p)
        }
        "tab" => Step::Tab(one("tab")?),
        "action" | "act" => {
            let a = one("action id")?;
            let known = crate::keymap::ACTIONS.iter().any(|(id, _, _)| *id == a) || matches!(a.as_str(), "ledger.export" | "records.open" | "inspect.prompt" | "undo");
            if !known {
                return Err(format!("unknown action '{a}' (see keymap::ACTIONS)"));
            }
            Step::Action(a)
        }
        "key" => {
            let k = one("key")?;
            crate::keymap::Combo::parse(&k)?;
            Step::Key(k)
        }
        "type" => {
            let (f, text) = match rest {
                [f, text @ ..] if !text.is_empty() => (f.clone(), text.join(" ")),
                [f] => (f.clone(), String::new()),
                _ => return Err("type FIELD TEXT".into()),
            };
            let ok = FIELDS.iter().any(|x| if let Some(pre) = x.strip_suffix(':') { f.starts_with(&format!("{pre}:")) && f.len() > pre.len() + 1 } else { f == *x });
            if !ok {
                return Err(format!("unknown field '{f}'"));
            }
            Step::Type { field: f, text }
        }
        "press" | "click" => {
            let (n, args) = rest.split_first().ok_or("press NAME [ARGS]")?;
            if !BUTTONS.contains(&n.as_str()) {
                return Err(format!("unknown button '{n}'"));
            }
            Step::Press { name: n.clone(), args: args.to_vec() }
        }
        "confirm" | "cancel" => Step::Press { name: verb.clone(), args: vec![] },
        "gate" => {
            let (v, args) = rest.split_first().ok_or("gate approve|reject|undo [SLUG [ID]]")?;
            if !matches!(v.as_str(), "approve" | "reject" | "undo") {
                return Err(format!("gate {v}: approve, reject or undo"));
            }
            Step::Gate { verb: v.clone(), slug: args.first().cloned(), id: args.get(1).cloned() }
        }
        "tick" => Step::Tick(match rest {
            [] => 1,
            [n] => n.parse().map_err(|_| format!("tick N, not {n}"))?,
            _ => return Err("tick [N]".into()),
        }),
        "wait" | "assert" => {
            let mut w2 = rest.to_vec();
            let mut timeout = DEFAULT_TIMEOUT;
            if let Some(last) = w2.last() {
                if let Some(t) = last.strip_prefix("timeout=").or_else(|| last.strip_prefix("within=")) {
                    let t = if t.chars().all(|c| c.is_ascii_digit() || c == '.') { format!("{t}s") } else { t.to_string() };
                    timeout = duration(&t)?;
                    w2.pop();
                }
            }
            let pred = parse_pred(&w2)?;
            if verb == "wait" {
                Step::Wait { pred, timeout }
            } else {
                Step::Assert(pred)
            }
        }
        "sleep" => Step::Sleep(duration(&one("duration")?)?),
        "shot" | "screenshot" => Step::Shot(one("name")?),
        "dump" => Step::Dump(one("name")?),
        "log" | "echo" => Step::Log(rest.join(" ")),
        "exit" => Step::Exit,
        v => return Err(format!("unknown step '{v}'")),
    };
    Ok(Some(step))
}

/// A whole script: every line checked before anything runs.
pub fn parse_script(text: &str) -> Result<Vec<(usize, Step)>, String> {
    let mut v = vec![];
    for (i, l) in text.lines().enumerate() {
        match parse_line(l) {
            Ok(Some(s)) => v.push((i + 1, s)),
            Ok(None) => {}
            Err(e) => return Err(format!("line {}: {e}", i + 1)),
        }
    }
    Ok(v)
}

// ---------- the refusal rule ----------

fn norm(p: &Path) -> PathBuf {
    match (p.parent().and_then(|d| d.canonicalize().ok()), p.file_name()) {
        (Some(d), Some(f)) => d.join(f),
        _ => p.to_path_buf(),
    }
}

/// May a script drive the app at `socket`? Never the default instance's socket; otherwise only
/// with an instance (its own unit, home and socket), or an explicit `--socket` with an `e2e`
/// path component (service control is off for a custom socket).
pub fn guard(instance: Option<&str>, socket: &Path, custom_socket: bool, default_socket: &Path) -> Result<(), String> {
    if norm(socket) == norm(default_socket) {
        return Err(format!("refusing to run a script against the default service socket {} (hk.service): use --instance e2e", socket.display()));
    }
    if instance.is_some_and(|i| !i.is_empty() && i != "default") {
        return Ok(());
    }
    let e2e_dir = socket.components().any(|c| c.as_os_str().to_string_lossy().contains("e2e"));
    if custom_socket && e2e_dir {
        return Ok(());
    }
    Err(format!(
        "refusing to run a script: give --instance e2e (or HK_INSTANCE=e2e), or --socket with an 'e2e' path component (got {}{})",
        socket.display(),
        if custom_socket { "" } else { ", the default instance" }
    ))
}

// ---------- the snapshot ----------

fn svc(s: ServiceState) -> &'static str {
    match s {
        ServiceState::Unknown => "unknown",
        ServiceState::NotInstalled => "not_installed",
        ServiceState::Stopped => "stopped",
        ServiceState::Starting => "starting",
        ServiceState::Running => "running",
        ServiceState::Draining => "draining",
        ServiceState::Failed => "failed",
        ServiceState::VersionMismatch => "version_mismatch",
        ServiceState::Unreachable => "unreachable",
    }
}

/// `CompSettings("titanic")` → `CompSettings:titanic` (a path segment without dots).
fn key_name(k: &impl std::fmt::Debug) -> String {
    format!("{k:?}").replace("(\"", ":").replace("\", \"", ":").replace("\")", "").replace('"', "").replace('.', "_")
}

/// The app as JSON: what a script waits on and what `--state-out` holds.
pub fn state(app: &App) -> Value {
    let vm = &app.vm;
    let s = &vm.service;
    let tone = |t: crate::app::Tone| match t {
        crate::app::Tone::Info => "info",
        crate::app::Tone::Ok => "ok",
        crate::app::Tone::Err => "err",
    };
    let errors: Vec<&str> = app.toasts.iter().filter(|t| t.tone == crate::app::Tone::Err).map(|t| t.text.as_str()).collect();
    let mut data = serde_json::Map::new();
    for k in app.r.got.keys() {
        data.insert(key_name(k), json!(if app.r.dirty.contains(k) { "stale" } else { "ready" }));
    }
    for (k, e) in &app.r.err {
        data.insert(key_name(k), json!(format!("error: {e}")));
    }
    for k in &app.r.loading {
        data.entry(key_name(k)).or_insert(json!("loading"));
    }
    for (k, e) in &app.sx.store.vals {
        let v = match &e.val {
            crate::screens::data::DVal::Err(x) => format!("error: {x}"),
            _ => "ready".into(),
        };
        data.insert(key_name(k), json!(v));
    }
    for k in app.sx.store.inflight.keys() {
        data.entry(key_name(k)).or_insert(json!("loading"));
    }
    let sel = app.sx.kick.sel.clone();
    let kv = sel.as_deref().and_then(|s| app.sx.store.kickoff(s));
    let ksum = sel.as_deref().and_then(|s| vm.kickoffs.iter().find(|k| k.slug == s));
    let comps: serde_json::Map<String, Value> = vm.comps.iter().map(|c| (c.slug.clone(), json!({"activity": c.activity, "phase": c.phase, "running": c.running, "open_gates": vm.open_gates(&c.slug), "paused": c.activity == "paused", "approved": c.approved, "kickoff_stage": c.kickoff_stage}))).collect();
    let kickoffs: serde_json::Map<String, Value> = vm.kickoffs.iter().map(|k| (k.slug.clone(), json!(k.stage))).collect();
    let fetch_errors: serde_json::Map<String, Value> = vm.fetch_err.iter().map(|(f, e)| (key_name(f), json!(e))).collect();
    json!({
        "route": app.route.key(),
        "selection": app.current_slug(),
        "pane": app.shown_panes().first().map(|p| p.key()),
        "comp_tab": app.comp_tab().map(|t| t.key()),
        "tab": app.r.tab.label(),
        "settings_page": app.sui.page,
        "connection": match vm.conn { Conn::Connected => "connected", Conn::Connecting => "connecting", Conn::Down => "down" },
        "unit": crate::service::unit(),
        "instance": crate::paths::instance(),
        "service": {"state": svc(s.state), "held": s.held, "mock": s.mock, "detail": s.detail, "pid": s.pid, "version": s.version, "custom_socket": s.custom_socket, "can_write": vm.can_write(), "can_dispatch": vm.can_dispatch()},
        "drain": app.drain.as_ref().map(|d| json!({"error": d.error, "stopping": d.stopping})),
        "toasts": app.toasts.iter().map(|t| t.text.clone()).collect::<Vec<_>>(),
        "toast_tones": app.toasts.iter().map(|t| tone(t.tone)).collect::<Vec<_>>(),
        "errors": errors,
        "last_error": errors.last().copied().unwrap_or(""),
        "confirm": app.confirm.as_ref().map(|c| c.summary.clone()),
        "confirm_method": app.confirm.as_ref().map(|c| c.method.clone()),
        "report": app.report.as_ref().map(|r| r.0.clone()),
        "logs": app.logs.is_some(),
        "menu": app.menu.as_ref().map(|m| format!("{m:?}").to_lowercase()),
        "palette": app.palette.as_ref().map(|p| p.query.clone()),
        "gates": vm.gates.iter().map(|g| json!({"slug": g.slug, "id": g.id, "kind": g.kind, "status": g.status, "pending": g.pending.is_some()})).collect::<Vec<_>>(),
        "gates_open": vm.total_open_gates(),
        "kickoff": {"sel": sel, "stage": kv.map(|k| k.stage.clone()).or_else(|| ksum.map(|k| k.stage.clone())), "round": kv.map(|k| k.round), "running": kv.map(|k| k.running), "waiting_on_user": kv.map(|k| k.waiting_on_user), "busy": app.sx.kick.busy},
        "kickoffs": kickoffs,
        "comps": comps,
        "ops": vm.ops.values().map(|o| json!({"op_id": o.op_id, "method": o.method, "state": format!("{:?}", o.state).to_lowercase(), "slug": o.slug, "error": o.error})).collect::<Vec<_>>(),
        "ops_running": vm.running_ops().count(),
        "seq": vm.seq,
        "events": vm.events,
        "resyncs": vm.resyncs,
        "stamps": vm.stamps,
        "data": data,
        "fetch_errors": fetch_errors,
        "settings_edit": app.r.cs_edit,
        "composer": app.current_slug().map(|s| crate::screens::comp::draft(app, &s)),
    })
}

/// The value at a dot path (`comps.titanic.activity`, `toasts.0`, `toasts.len`).
pub fn lookup<'a>(v: &'a Value, path: &str) -> Option<std::borrow::Cow<'a, Value>> {
    let mut cur = std::borrow::Cow::Borrowed(v);
    for seg in path.split('.').filter(|s| !s.is_empty()) {
        let next = match &*cur {
            Value::Array(a) if seg == "len" => Value::from(a.len()),
            Value::Object(o) if seg == "len" && !o.contains_key("len") => Value::from(o.len()),
            Value::Array(a) => a.get(seg.parse::<usize>().ok()?)?.clone(),
            Value::Object(o) => o.get(seg)?.clone(),
            _ => return None,
        };
        cur = std::borrow::Cow::Owned(next);
    }
    Some(cur)
}

fn text_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "null".into(),
        o => o.to_string(),
    }
}

impl Pred {
    /// Does the snapshot satisfy it? `base` is the value when the wait began (`changed`).
    pub fn check(&self, st: &Value, base: Option<&Value>) -> bool {
        let got = lookup(st, &self.path);
        let num = |v: &Value| v.as_f64().or_else(|| text_of(v).parse().ok());
        match self.op {
            Op::Exists => got.is_some_and(|v| !v.is_null()),
            Op::Missing => got.is_none_or(|v| v.is_null()),
            Op::Changed => got.as_deref() != base,
            Op::Eq => got.as_deref().is_some_and(|v| text_of(v) == self.value) || (self.value == "null" && got.is_none()),
            Op::Ne => !got.as_deref().is_some_and(|v| text_of(v) == self.value),
            Op::Has | Op::HasNot => {
                let any = match got.as_deref() {
                    Some(Value::Array(a)) => a.iter().any(|x| text_of(x).contains(&self.value)),
                    Some(v) if !v.is_null() => text_of(v).contains(&self.value),
                    _ => false,
                };
                any == (self.op == Op::Has)
            }
            Op::Ge | Op::Le | Op::Gt | Op::Lt => {
                let (Some(a), Ok(b)) = (got.as_deref().and_then(num), self.value.parse::<f64>()) else { return false };
                match self.op {
                    Op::Ge => a >= b,
                    Op::Le => a <= b,
                    Op::Gt => a > b,
                    _ => a < b,
                }
            }
        }
    }
}

impl std::fmt::Display for Pred {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let op = match self.op {
            Op::Changed => return write!(f, "{} changed", self.path),
            Op::Exists => return write!(f, "{} exists", self.path),
            Op::Missing => return write!(f, "{} missing", self.path),
            o => OPS.iter().find(|x| x.1 == o).map(|x| x.0).unwrap_or("?"),
        };
        write!(f, "{} {op} {:?}", self.path, self.value)
    }
}

// ---------- steps → messages ----------

fn kick_sel(app: &App) -> Result<String, String> {
    app.sx.kick.sel.clone().ok_or_else(|| "no kickoff is selected (press kickoff.select SLUG, or start one)".into())
}

fn slug_arg(app: &App, args: &[String]) -> Result<String, String> {
    args.first().cloned().or_else(|| app.current_slug()).ok_or_else(|| "no competition: give a slug or select one".into())
}

fn paste(text: &str) -> Vec<iced::widget::text_editor::Action> {
    use iced::widget::text_editor::{Action, Edit};
    vec![Action::SelectAll, Action::Edit(Edit::Paste(Arc::new(text.to_string())))]
}

/// The messages a step sends (the same ones its button, field or key sends).
pub fn messages(app: &App, step: &Step) -> Result<Vec<Msg>, String> {
    let s = |m: SMsg| Msg::S(m);
    Ok(match step {
        Step::Nav(r) => vec![Msg::Nav(Route::parse(r))],
        Step::Select(slug) => {
            if app.vm.comp(slug).is_none() {
                return Err(format!("no competition '{slug}'"));
            }
            vec![Msg::Nav(Route::Comp(slug.clone()))]
        }
        Step::Pane(p) if p == "close" => vec![Msg::PaneClose],
        Step::Pane(p) => {
            let p = Pane::parse(p).ok_or("unknown pane")?;
            if app.shown_panes().contains(&p) {
                vec![]
            } else {
                vec![Msg::TogglePane(p)]
            }
        }
        Step::Tab(t) => {
            let tl = t.to_lowercase();
            if app.route == Route::Settings {
                let page = crate::settings::PAGES.iter().find(|p| p.to_lowercase() == tl).ok_or_else(|| format!("no settings page '{t}'"))?;
                vec![Msg::SettingsPage(page)]
            } else if app.comp_tab() == Some(crate::app::CompTab::Ideas) && crate::screens::ideas_model::IdeaFilter::parse(&tl).is_some() {
                vec![s(SMsg::I(IMsg::Filter(crate::screens::ideas_model::IdeaFilter::parse(&tl).unwrap_or_default())))]
            } else if app.comp_tab() == Some(crate::app::CompTab::Ideas) && matches!(tl.as_str(), "directions" | "research") {
                vec![s(SMsg::I(if tl == "research" { IMsg::Research(true) } else { IMsg::Directions(true) }))]
            } else if let (Route::Comp(_), Some(ct)) = (&app.route, crate::app::CompTab::parse(&tl)) {
                vec![Msg::Tab(ct)]
            } else {
                // A records section: shown in the competition's More tab.
                let tab = crate::data::Tab::ALL.into_iter().find(|x| x.label().to_lowercase().starts_with(&tl)).ok_or_else(|| format!("no records tab '{t}'"))?;
                vec![s(SMsg::C(crate::screens::CMsg::More(Some(tab))))]
            }
        }
        Step::Action(a) => vec![Msg::Act(a.clone())],
        Step::Key(k) => {
            let c = crate::keymap::Combo::parse(k)?;
            let named = match c.key.as_str() {
                "escape" => Some("escape"),
                "enter" => Some("enter"),
                "up" => Some("up"),
                "down" => Some("down"),
                _ => None,
            };
            vec![Msg::Key { cands: vec![c], named, typing: false }]
        }
        Step::Type { field, text } => {
            let (f, arg) = field.split_once(':').map(|(a, b)| (a, Some(b.to_string()))).unwrap_or((field.as_str(), None));
            let t = text.clone();
            match f {
                "kickoff.url" => vec![s(SMsg::K(KMsg::Url(t)))],
                "kickoff.slug" => vec![s(SMsg::K(KMsg::Slug(t)))],
                "kickoff.goals" => paste(&t).into_iter().map(|a| s(SMsg::K(KMsg::Goals(a)))).collect(),
                "kickoff.note" => vec![s(SMsg::K(KMsg::Note(kick_sel(app)?, arg.unwrap_or_default(), t)))],
                "kickoff.own" => vec![s(SMsg::K(KMsg::Own(kick_sel(app)?, arg.unwrap_or_default(), t)))],
                "kickoff.field" => vec![s(SMsg::K(KMsg::Field(kick_sel(app)?, arg.unwrap_or_default(), t)))],
                "composer" => vec![s(SMsg::C(CMsg::Compose(t)))],
                "palette" => vec![Msg::PaletteInput(t)],
                "settings.search" => vec![Msg::SettingsSearch(t)],
                "rename" => vec![Msg::RenameInput(t)],
                "events" => vec![Msg::R(RMsg::EventsQuery(t))],
                "notes" => {
                    let slug = crate::data::pane_slug(app).ok_or("no competition")?;
                    if !app.r.notes_edit.contains_key(&slug) {
                        return Err("the notes are not loaded (open the Settings tab of the records pane)".into());
                    }
                    paste(&t).into_iter().map(|a| Msg::R(RMsg::NotesEdit(a))).collect()
                }
                "settings" => vec![Msg::R(RMsg::CsEdit(arg.unwrap_or_default(), t))],
                "slack.bot" => vec![Msg::SlackEdit("bot", t)],
                "slack.app" => vec![Msg::SlackEdit("app", t)],
                "slack.channel" => vec![Msg::SlackEdit("channel", t)],
                "slack.user" => vec![Msg::SlackEdit("user", t)],
                "slack.team" => vec![Msg::SlackEdit("team", t)],
                "slack.app_id" => vec![Msg::SlackEdit("app_id", t)],
                "slack.digest" => vec![Msg::SlackEdit("digest", t)],
                "git" => vec![Msg::GitEdit(arg.unwrap_or_default(), t)],
                "idea.new" => vec![s(SMsg::I(IMsg::NewText(t)))],
                "ask" => vec![s(SMsg::C(CMsg::AskInput(t)))],
                o => return Err(format!("unknown field '{o}'")),
            }
        }
        Step::Press { name, args } => press(app, name, args)?,
        Step::Gate { verb, slug, id } => {
            if verb == "undo" {
                vec![Msg::Act("undo".into())]
            } else {
                let g = app.vm.gates.iter().filter(|g| g.status == "open").find(|g| slug.as_ref().is_none_or(|s| *s == g.slug) && id.as_ref().is_none_or(|i| *i == g.id)).ok_or_else(|| format!("no open gate{}{}", slug.as_ref().map(|s| format!(" in {s}")).unwrap_or_default(), id.as_ref().map(|i| format!(" with id {i}")).unwrap_or_default()))?;
                let approve = verb == "approve";
                if g.kind == "plan_diff" {
                    vec![s(SMsg::G(GMsg::Plan(g.slug.clone(), g.id.clone(), approve)))]
                } else {
                    vec![s(SMsg::G(GMsg::Decide(g.slug.clone(), g.id.clone(), approve)))]
                }
            }
        }
        Step::Tick(n) => (0..*n).map(|_| Msg::Tick).collect(),
        _ => vec![],
    })
}

fn press(app: &App, name: &str, args: &[String]) -> Result<Vec<Msg>, String> {
    use crate::service::Action;
    let k = |m: KMsg| Msg::S(SMsg::K(m));
    let a0 = || args.first().cloned().ok_or_else(|| format!("press {name} needs an argument"));
    Ok(match name {
        "kickoff.start" => vec![k(KMsg::Start)],
        "kickoff.send" => vec![k(KMsg::Send(kick_sel(app)?, false, false))],
        "kickoff.accept" => vec![k(KMsg::Send(kick_sel(app)?, true, false))],
        "kickoff.go" => vec![k(KMsg::Send(kick_sel(app)?, false, true))],
        "kickoff.pick" => match args {
            [q, key] => vec![k(KMsg::Pick(kick_sel(app)?, q.clone(), key.clone()))],
            _ => return Err("press kickoff.pick QUESTION OPTION".into()),
        },
        "kickoff.tick" => vec![k(KMsg::Tick(kick_sel(app)?, a0()?))],
        "kickoff.tickall" => vec![k(KMsg::TickAll(kick_sel(app)?))],
        "kickoff.save" => vec![k(KMsg::Save(kick_sel(app)?))],
        "kickoff.approve" => vec![k(KMsg::Approve(kick_sel(app)?))],
        "kickoff.reject" => vec![k(KMsg::Reject(kick_sel(app)?))],
        "kickoff.select" => vec![k(KMsg::Select(args.first().filter(|a| *a != "new").cloned()))],
        "composer.send" => vec![Msg::S(SMsg::C(CMsg::Send))],
        // The worker strip's Stop… button: `press worker.stop RUN [SLUG]` (RUN like e0012/r0).
        "worker.stop" => {
            let run = a0()?;
            let slug = slug_arg(app, &args[1..])?;
            vec![Msg::S(SMsg::C(CMsg::StopWorker(slug, run)))]
        }
        "confirm" => {
            if app.confirm.is_none() {
                return Err("no confirmation dialog is open".into());
            }
            vec![Msg::Confirm(true)]
        }
        "cancel" => vec![Msg::Confirm(false)],
        "palette" => vec![Msg::PaletteOpen(crate::app::PaletteMode::All)],
        "palette.submit" => vec![Msg::PaletteSubmit],
        "palette.close" => vec![Msg::PaletteClose],
        "service" => {
            let a = match a0()?.as_str() {
                "install" => Action::Install,
                "start" => Action::Start,
                "start-paused" | "start_paused" => Action::StartPaused,
                "stop" => Action::Stop,
                "drain" | "drain-stop" => Action::DrainStop,
                "restart" => Action::Restart,
                "upgrade" => Action::Upgrade,
                o => return Err(format!("service {o}: install, start, start-paused, stop, drain, restart, upgrade")),
            };
            vec![Msg::Service(a)]
        }
        "release" => vec![Msg::Release],
        "hold" => vec![Msg::Hold],
        "rescan" => vec![Msg::Rescan],
        "doctor" => vec![Msg::Doctor],
        "drain.stop" => vec![Msg::Service(Action::Stop)],
        "drain.dismiss" => vec![Msg::DrainDismiss],
        "logs" => vec![Msg::ShowLogs],
        "report.close" => vec![Msg::CloseReport],
        "pause" => vec![Msg::Pause(slug_arg(app, args)?, true)],
        "resume" => vec![Msg::Pause(slug_arg(app, args)?, false)],
        "pause.all" => vec![Msg::PauseAll],
        "settings.open" => vec![Msg::R(RMsg::CsOpen(slug_arg(app, args)?))],
        "settings.save" => vec![Msg::R(RMsg::CsSave)],
        "settings.reset" => vec![Msg::R(RMsg::CsReset)],
        "notes.save" => vec![Msg::R(RMsg::NotesSave)],
        "slack.save" => {
            let w = a0()?;
            let f: &'static str = match w.as_str() {
                "bot" => "bot",
                "app" => "app",
                "cfg" | "channel" | "user" => "cfg",
                "ids" => "ids",
                "digest" => "digest",
                o => return Err(format!("slack.save {o}: bot, app, cfg, ids, digest")),
            };
            vec![Msg::SlackSave(f)]
        }
        "slack.test" => vec![Msg::SlackTest],
        "slack.ping" => vec![Msg::SlackPing],
        "git.link" => vec![Msg::GitLink(slug_arg(app, args)?)],
        "op.cancel" => match args.first().map(String::as_str) {
            Some("all") | None => app.vm.running_ops().map(|o| Msg::OpCancel(o.op_id.clone())).collect(),
            Some(id) => vec![Msg::OpCancel(id.to_string())],
        },
        "undo" => vec![Msg::Act("undo".into())],
        "toast.close" => app.toasts.iter().map(|t| Msg::ToastClose(t.id)).collect(),
        "reconnect" => vec![Msg::Reconnect],
        "menu" => {
            let m = match a0()?.as_str() {
                "none" => None,
                "service" => Some(crate::app::Menu::Service),
                "actions" => Some(crate::app::Menu::Actions),
                "slash" => Some(crate::app::Menu::Slash),
                o if o.starts_with("comp:") => Some(crate::app::Menu::Comp(o[5..].to_string())),
                o => return Err(format!("menu {o}: none, service, actions, slash, comp:SLUG")),
            };
            vec![Msg::Menu(m)]
        }
        "escape" => vec![Msg::Key { cands: vec![crate::keymap::Combo::plain("escape")], named: Some("escape"), typing: false }],
        "recheck" => vec![Msg::RecheckAll],
        "retry" => {
            let mut v: Vec<Msg> = app.vm.fetch_err.keys().map(|f| Msg::RetryFetch(f.clone())).collect();
            v.extend(app.r.err.keys().map(|k| Msg::R(RMsg::Refresh(k.clone()))));
            v
        }
        "limits.test" => vec![Msg::LimitsTest],
        "py.setup" => vec![Msg::PySetup],
        "setup.done" => vec![Msg::SetupDone],
        "idea.add" => vec![Msg::S(SMsg::I(IMsg::Add))],
        o => return Err(format!("unknown button '{o}'")),
    })
}

// ---------- the runner ----------

#[derive(Debug)]
pub struct Runner {
    pub steps: Vec<(usize, Step)>,
    pub pos: usize,
    started: Option<Instant>,
    base: Option<Option<Value>>,
    pub state_out: Option<PathBuf>,
    pub out_dir: PathBuf,
    /// Exit the process when the script ends (the app; false in tests).
    pub exit: bool,
    pub result: Option<Result<(), String>>,
    /// Screenshots asked for and not saved yet (the run exits only once they are).
    pub shots_pending: usize,
}

static CONFIGURED: Mutex<Option<Runner>> = Mutex::new(None);

/// main: the runner the app picks up in `App::new`.
pub fn configure(r: Runner) {
    *CONFIGURED.lock().unwrap() = Some(r);
}

pub fn take_configured() -> Option<Runner> {
    CONFIGURED.lock().ok()?.take()
}

impl Runner {
    pub fn new(steps: Vec<(usize, Step)>, state_out: Option<PathBuf>, out_dir: PathBuf) -> Runner {
        Runner { steps, pos: 0, started: None, base: None, state_out, out_dir, exit: false, result: None, shots_pending: 0 }
    }

    pub fn active(&self) -> bool {
        self.result.is_none()
    }

    fn write_state(&self, app: &App, step: Option<&(usize, Step)>) {
        let Some(path) = &self.state_out else { return };
        let mut st = state(app);
        st["step"] = json!(self.pos);
        st["steps"] = json!(self.steps.len());
        if let Some((line, s)) = step {
            st["line"] = json!(line);
            st["last_step"] = json!(format!("{s:?}"));
        }
        st["result"] = match &self.result {
            None => json!("running"),
            Some(Ok(())) => json!("passed"),
            Some(Err(e)) => json!(format!("failed: {e}")),
        };
        let _ = crate::paths::write_atomic(path, serde_json::to_string_pretty(&st).unwrap_or_default().as_bytes());
    }

    fn next(&mut self) {
        self.pos += 1;
        self.started = None;
        self.base = None;
    }

    fn fail(&mut self, app: &App, line: usize, e: String) {
        self.result = Some(Err(format!("line {line}: {e}")));
        let step = self.steps.get(self.pos).cloned();
        self.write_state(app, step.as_ref());
    }

    /// Advance: waits and sleeps are looked at, and at most one action is sent per poll (its
    /// tasks run, and the backend answers, before the next). Returns the tasks to run.
    pub fn poll(&mut self, app: &mut App, now: Instant) -> Vec<Task<Msg>> {
        let mut tasks = vec![];
        while self.result.is_none() {
            let Some((line, step)) = self.steps.get(self.pos).cloned() else {
                self.result = Some(Ok(()));
                self.write_state(app, None);
                break;
            };
            match &step {
                Step::Wait { pred, timeout } => {
                    let st = state(app);
                    if self.started.is_none() {
                        self.started = Some(now);
                        self.base = Some(lookup(&st, &pred.path).map(|c| c.into_owned()));
                    }
                    let base = self.base.clone().flatten();
                    if pred.check(&st, base.as_ref()) {
                        self.next();
                        self.write_state(app, Some(&(line, step)));
                        continue;
                    }
                    if now.duration_since(self.started.unwrap_or(now)) >= *timeout {
                        let is = lookup(&st, &pred.path).map(|v| text_of(&v)).unwrap_or_else(|| "absent".into());
                        self.fail(app, line, format!("timed out after {:.1}s waiting for {pred} (it is {is})", timeout.as_secs_f64()));
                    }
                    break;
                }
                Step::Sleep(d) => {
                    let t0 = *self.started.get_or_insert(now);
                    if now.duration_since(t0) >= *d {
                        self.next();
                        continue;
                    }
                    break;
                }
                Step::Assert(pred) => {
                    let st = state(app);
                    if pred.check(&st, None) {
                        self.next();
                        self.write_state(app, Some(&(line, step)));
                        continue;
                    }
                    let is = lookup(&st, &pred.path).map(|v| text_of(&v)).unwrap_or_else(|| "absent".into());
                    self.fail(app, line, format!("assert {pred} failed (it is {is})"));
                    break;
                }
                Step::Shot(name) if std::env::var("HK_E2E_SHOT").as_deref() == Ok("external") => {
                    // The driver captures the real window (xwd) and deletes the request file:
                    // iced's own screenshot can miss text uploaded in the same frame.
                    let req = self.out_dir.join(format!("{name}.shot-request"));
                    if self.started.is_none() {
                        self.started = Some(now);
                        let _ = crate::paths::write_atomic(&req, name.as_bytes());
                        eprintln!("e2e: shot-request {name}");
                    }
                    if !req.exists() {
                        self.next();
                        continue;
                    }
                    if now.duration_since(self.started.unwrap_or(now)) > Duration::from_secs(20) {
                        self.fail(app, line, format!("nobody took shot {name} (HK_E2E_SHOT=external)"));
                    }
                    break;
                }
                Step::Shot(name) => {
                    if let Some(id) = app.win {
                        let n = name.clone();
                        tasks.push(iced::window::screenshot(id).map(move |s| Msg::E2e(EMsg::Shot(n.clone(), s))));
                        self.shots_pending += 1;
                    } else {
                        eprintln!("e2e: line {line}: no window yet, shot {name} skipped");
                    }
                    self.next();
                    break;
                }
                Step::Dump(name) => {
                    let p = self.out_dir.join(format!("{name}.json"));
                    let _ = crate::paths::write_atomic(&p, serde_json::to_string_pretty(&state(app)).unwrap_or_default().as_bytes());
                    self.next();
                }
                Step::Log(t) => {
                    eprintln!("e2e: {t}");
                    self.next();
                }
                Step::Exit => {
                    self.result = Some(Ok(()));
                    self.write_state(app, Some(&(line, step)));
                    break;
                }
                _ => {
                    match messages(app, &step) {
                        Err(e) => self.fail(app, line, e),
                        Ok(ms) => {
                            for m in ms {
                                tasks.push(app.update(m));
                            }
                            self.next();
                            self.write_state(app, Some(&(line, step)));
                        }
                    }
                    break;
                }
            }
        }
        tasks
    }
}

/// `Msg::E2e`: poll the runner, save screenshots, exit at the end.
pub fn update(app: &mut App, m: EMsg) -> Task<Msg> {
    match m {
        EMsg::Shot(name, s) => {
            if let Some(r) = app.e2e.as_mut() {
                r.shots_pending = r.shots_pending.saturating_sub(1);
            }
            let dir = app.e2e.as_ref().map(|r| r.out_dir.clone()).unwrap_or_else(std::env::temp_dir);
            match write_ppm(&dir.join(format!("{name}.ppm")), &s) {
                Ok(()) => eprintln!("e2e: shot {name}"),
                Err(e) => eprintln!("e2e: shot {name}: {e}"),
            }
            Task::none()
        }
        EMsg::Poll => {
            let Some(mut r) = app.e2e.take() else { return Task::none() };
            let tasks = r.poll(app, Instant::now());
            let done = r.result.clone();
            let exit = r.exit && r.shots_pending == 0;
            app.e2e = Some(r);
            if let (Some(res), true) = (done, exit) {
                match res {
                    Ok(()) => {
                        eprintln!("e2e: passed");
                        std::process::exit(0);
                    }
                    Err(e) => {
                        eprintln!("e2e: FAILED {e}");
                        std::process::exit(1);
                    }
                }
            }
            Task::batch(tasks)
        }
    }
}

/// RGBA → binary PPM (no image crate; ffmpeg or any viewer reads it).
fn write_ppm(path: &Path, s: &iced::window::Screenshot) -> std::io::Result<()> {
    let (w, h) = (s.size.width as usize, s.size.height as usize);
    let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
    out.reserve(w * h * 3);
    for px in s.rgba.chunks_exact(4).take(w * h) {
        out.extend_from_slice(&px[..3]);
    }
    crate::paths::write_atomic(path, &out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_and_quotes() {
        assert_eq!(words(r#"type kickoff.url "playground series" x"#).unwrap(), vec!["type", "kickoff.url", "playground series", "x"]);
        assert_eq!(words(r#"wait toasts ~= "say \"hi\"""#).unwrap(), vec!["wait", "toasts", "~=", "say \"hi\""]);
        assert_eq!(words(r#"type composer """#).unwrap(), vec!["type", "composer", ""]);
        assert!(words(r#"log "open"#).is_err());
    }

    #[test]
    fn script_parses_every_kind_of_step() {
        let text = r#"
# a comment
nav comp:titanic
select titanic
pane records
tab settings
action nav.inbox
key ctrl+k
type kickoff.goals "Top 10%.\nNo external data."
type settings:daily_submission_cap 5
press settings.save
confirm
gate approve titanic g001
tick 3
wait connection == connected timeout=5
wait toasts~=refused
wait data.CompSettings:titanic changed within=2s
assert service.mock == true
sleep 250ms
shot after-save
dump state1
log done
exit
"#;
        let s = parse_script(text).unwrap();
        assert_eq!(s.len(), 21);
        assert_eq!(s[0], (3, Step::Nav("comp:titanic".into())));
        assert!(matches!(&s[6], (_, Step::Type { field, text }) if field == "kickoff.goals" && text == "Top 10%.\nNo external data."));
        assert!(matches!(&s[12], (_, Step::Wait { pred, timeout }) if pred.op == Op::Eq && pred.value == "connected" && *timeout == Duration::from_secs(5)));
        assert!(matches!(&s[13], (_, Step::Wait { pred, .. }) if pred.path == "toasts" && pred.op == Op::Has && pred.value == "refused"));
        assert!(matches!(&s[14], (_, Step::Wait { pred, timeout }) if pred.op == Op::Changed && *timeout == Duration::from_secs(2)));
        assert_eq!(s[16].1, Step::Sleep(Duration::from_millis(250)));
    }

    #[test]
    fn typos_fail_before_anything_runs() {
        for (bad, why) in [("press setings.save", "unknown button"), ("type kickof.url x", "unknown field"), ("frobnicate", "unknown step"), ("pane nope", "unknown pane"), ("action nav.nowhere", "unknown action"), ("wait toasts ?= x", "unknown operator"), ("key ctrl+nope", "unknown key"), ("sleep soon", "not a duration"), ("gate maybe", "approve, reject or undo")] {
            let e = parse_script(&format!("nav overview\n{bad}\n")).unwrap_err();
            assert!(e.starts_with("line 2:") && e.contains(why), "{bad}: {e}");
        }
    }

    #[test]
    fn predicates_over_the_snapshot() {
        let st = json!({"route": "comp:titanic", "toasts": ["Saved", "Pause titanic: the mock server is read-only"], "gates_open": 2, "comps": {"titanic": {"activity": "paused"}}, "confirm": null});
        let p = |s: &str| parse_pred(&words(s).unwrap()).unwrap();
        assert!(p("route == comp:titanic").check(&st, None));
        assert!(p("toasts ~= read-only").check(&st, None));
        assert!(p("toasts !~ Undone").check(&st, None));
        assert!(p("toasts.len == 2").check(&st, None));
        assert!(p("gates_open >= 2").check(&st, None) && !p("gates_open > 2").check(&st, None));
        assert!(p("comps.titanic.activity == paused").check(&st, None));
        assert!(p("confirm missing").check(&st, None) && p("confirm == null").check(&st, None));
        assert!(p("nothing.here missing").check(&st, None));
        let base = json!("comp:titanic");
        assert!(!p("route changed").check(&st, Some(&base)));
        assert!(p("route changed").check(&st, Some(&json!("overview"))));
        assert_eq!(p("toasts.0==Saved").to_string(), "toasts.0 == \"Saved\"");
    }

    #[test]
    fn refuses_the_real_service() {
        let real = Path::new("/run/user/1000/hk/ctl.sock");
        // The default instance, whatever the flags.
        assert!(guard(None, real, false, real).is_err());
        assert!(guard(Some("e2e"), real, true, real).is_err(), "an instance never drives the default socket");
        // A custom socket needs an e2e path component.
        assert!(guard(None, Path::new("/tmp/mock/s.sock"), true, real).is_err());
        assert!(guard(None, Path::new("/tmp/hk-e2e-smoke/mock.sock"), true, real).is_ok());
        // Without --socket, only an instance.
        assert!(guard(None, Path::new("/run/user/1000/hk-e2e/ctl.sock"), false, real).is_err());
        assert!(guard(Some("e2e"), Path::new("/run/user/1000/hk-e2e/ctl.sock"), false, real).is_ok());
        assert!(guard(Some("default"), Path::new("/run/user/1000/hk-x/ctl.sock"), false, real).is_err());
    }

    #[test]
    fn key_names_are_path_segments() {
        assert_eq!(key_name(&crate::data::Key::CompSettings("titanic".into())), "CompSettings:titanic");
        assert_eq!(key_name(&crate::data::Key::Exp("t".into(), "e0001".into())), "Exp:t:e0001");
        assert_eq!(key_name(&crate::data::Key::Quota), "Quota");
    }
}
