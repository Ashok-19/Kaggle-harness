//! Pure pieces of the competition view: the task-stage card from `exp.stages`, experiment result
//! cards from `exp.get`, F8 targets in the transcript, and the composer's slash commands and
//! the Actions menu as socket calls. Calls that spend quota (step, rerun, strategist, audit,
//! split) are confirmed by the service itself (`needs_confirmation` with before/after), so the
//! app shows that dialog once instead of asking twice.

use hk_proto::{self as p, methods as m};
use serde_json::{json, Value};

// ---------- the task-stage card ----------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum St {
    Pending,
    Running,
    Done,
    Failed,
}

pub const STEPS: [&str; 6] = ["worker", "lint", "smoke", "full", "score", "audit"];

#[derive(Clone, Debug, PartialEq)]
pub struct StageVm {
    pub exp: String,
    pub idea: String,
    pub steps: [St; 6],
    /// When the experiment started (the timer).
    pub started: String,
    /// When the current step started.
    pub step_ts: String,
    pub error: Option<String>,
    pub holdout: Option<f64>,
    pub champion: bool,
}

impl StageVm {
    /// The card from the service's stage timeline (`exp.stages`, live `exp.stage` events).
    pub fn from_stages(st: &p::ExpStages, idea: String) -> StageVm {
        let first = st.stages.first().map(|x| x.ts.clone()).unwrap_or_default();
        let mut v = StageVm { exp: st.exp.clone(), idea, steps: [St::Pending; 6], started: first.clone(), step_ts: first, error: None, holdout: None, champion: false };
        for x in &st.stages {
            v.step_ts = x.ts.clone();
            if x.stage == p::stages::APPLIED {
                // Applied: every step ran (or was skipped by the lane).
                for s in v.steps.iter_mut() {
                    if *s != St::Failed {
                        *s = St::Done;
                    }
                }
                v.champion = x.detail.contains("champion");
                continue;
            }
            let Some(i) = STEPS.iter().position(|n| *n == x.stage) else { continue };
            // A later step means the earlier ones are behind us (the objective lane skips some).
            for s in v.steps.iter_mut().take(i) {
                if *s == St::Pending || *s == St::Running {
                    *s = St::Done;
                }
            }
            v.steps[i] = match x.status.as_str() {
                p::stages::STARTED => St::Running,
                p::stages::FAILED => St::Failed,
                _ => St::Done,
            };
            if x.status == p::stages::FAILED {
                v.error = Some(if x.detail.is_empty() { format!("{} failed", x.stage) } else { x.detail.clone() });
            } else if x.status == p::stages::STARTED {
                v.error = None;
            }
            if x.stage == p::stages::SCORE {
                v.holdout = x.detail.split_whitespace().find_map(|w| w.parse::<f64>().ok()).or(v.holdout);
            }
        }
        // The service's "current" wins (a stage started and not yet done or failed).
        if let Some(i) = st.current.as_deref().and_then(|c| STEPS.iter().position(|n| *n == c)) {
            if v.steps[i] != St::Failed {
                v.steps[i] = St::Running;
            }
        }
        v
    }

    pub fn current(&self) -> Option<usize> {
        self.steps.iter().position(|s| *s == St::Running)
    }

    pub fn live(&self) -> bool {
        self.current().is_some() && self.error.is_none()
    }
}

fn s(v: &Value, k: &str) -> String {
    v.get(k).and_then(|x| x.as_str()).unwrap_or_default().to_string()
}

/// The latest experiment started in the log rows (newest first), with its idea text.
pub fn latest_started(rows: &[p::LogEvent]) -> Option<(String, String)> {
    rows.iter().find(|e| matches!(e.kind.as_str(), "step_start" | "rerun_start") && !s(&e.data, "exp").is_empty()).map(|e| (s(&e.data, "exp"), s(&e.data, "idea")))
}

/// Finished experiments in the log, newest first: (exp, holdout, champion, status, ts).
pub fn recent_results(rows: &[p::LogEvent], n: usize) -> Vec<(String, Option<f64>, bool, String, String)> {
    rows.iter()
        .filter(|e| e.kind == "step_done")
        .map(|e| (s(&e.data, "exp"), e.data.get("holdout").and_then(|h| h.as_f64()), e.data.get("champion").and_then(|b| b.as_bool()).unwrap_or(false), s(&e.data, "status"), e.ts.clone()))
        .take(n)
        .collect()
}

// ---------- experiment result cards ----------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Normal,
    Muted,
    Good,
    Bad,
    Accent,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ResultCard {
    pub exp: String,
    /// The one-line summary: "e0006 · Not accepted · holdout 0.8436 · ±0 vs champion · P(better) 0.50".
    pub line: Vec<(String, Tone)>,
    /// (text, tone): "New champion", "Accepted", "Not accepted", "Debug failed".
    pub badge: Option<(String, Tone)>,
    pub fields: Vec<(String, String, Tone)>,
    /// Flags shown as chips (twin, near, provenance, audit failed).
    pub flags: Vec<(String, Tone)>,
    pub commit: Option<String>,
    pub idea: String,
}

fn num(v: f64, prec: &str) -> String {
    crate::fmt::score(v, prec)
}

/// The result card of one experiment. `direction` is the metric's (max | min).
pub fn result_card(d: &p::ExpDetail, direction: &str, prec: &str) -> ResultCard {
    let c = d.card.clone().unwrap_or(Value::Null);
    let r = &d.row;
    let holdout = c.get("holdout").and_then(|h| h.as_f64()).or(r.holdout);
    let mut f: Vec<(String, String, Tone)> = vec![];
    if let Some(h) = holdout {
        f.push(("Holdout".into(), num(h, prec), Tone::Normal));
    }
    if let Some(g) = c.get("gain_vs_champion").and_then(|g| g.as_f64()) {
        let better = if direction == "min" { g < 0.0 } else { g > 0.0 };
        f.push(("Change vs champion".into(), crate::fmt::signed(g, prec.parse::<usize>().unwrap_or(4)), if better { Tone::Good } else if g == 0.0 { Tone::Muted } else { Tone::Normal }));
    }
    let acc = c.get("acceptance").filter(|a| !a.is_null());
    if let Some(ci) = acc.and_then(|a| a.get("ci")).and_then(|x| x.as_array()).filter(|a| a.len() == 2) {
        if let (Some(lo), Some(hi)) = (ci[0].as_f64(), ci[1].as_f64()) {
            f.push(("90% CI".into(), format!("{} to {}", crate::fmt::signed(lo, 4), crate::fmt::signed(hi, 4)), Tone::Muted));
        }
    }
    if let Some(pb) = acc.and_then(|a| a.get("p_better")).and_then(|x| x.as_f64()) {
        let need = c.get("required_p_better").and_then(|x| x.as_f64()).unwrap_or(0.8);
        f.push(("P(better)".into(), format!("{pb:.3}"), if pb >= need { Tone::Good } else { Tone::Muted }));
    }
    let spot = c.get("spot_check").cloned().unwrap_or(Value::Null);
    match (&spot, r.spot_check) {
        (Value::String(t), _) if !t.is_empty() => f.push(("Spot check".into(), crate::screens::clip(t, 40), if t.to_lowercase().contains("fail") { Tone::Bad } else { Tone::Normal })),
        (_, Some(ok)) => f.push(("Spot check".into(), if ok { "passed".into() } else { "failed".into() }, if ok { Tone::Good } else { Tone::Bad })),
        _ => {}
    }
    let audit = c.get("audit").and_then(|a| a.as_str()).map(String::from).or_else(|| r.audit.clone()).or_else(|| d.audits.first().and_then(|a| a.pointer("/verdict/verdict")).and_then(|v| v.as_str()).map(String::from));
    if let Some(a) = &audit {
        let bad = a.to_lowercase().contains("fail") || a.contains("invalid") || a.contains("suspect");
        f.push(("Audit".into(), crate::screens::clip(a, 40), if bad { Tone::Bad } else { Tone::Good }));
    }
    if let Some(fam) = c.get("family").and_then(|x| x.as_str()).map(String::from).or_else(|| r.family.clone()) {
        f.push(("Family".into(), fam, Tone::Normal));
    }
    let comp = c.get("compute").cloned().unwrap_or(Value::Null);
    let accel = comp.get("accel").and_then(|x| x.as_str()).unwrap_or("");
    if let Some(h) = comp.get("gpu_reserved_h").and_then(|x| x.as_f64()).filter(|h| *h > 0.0) {
        let used = comp.get("kernel_s").and_then(|x| x.as_f64()).map(|k| format!("{:.2} h used of ", k / 3600.0)).unwrap_or_default();
        f.push(("GPU hours".into(), format!("{used}{h:.2} h{}", if accel.is_empty() { String::new() } else { format!(" · {accel}") }), Tone::Normal));
    } else if !accel.is_empty() {
        f.push(("Compute".into(), accel.to_lowercase(), Tone::Muted));
    }
    if let Some(ep) = c.get("split_epoch").and_then(|x| x.as_u64()) {
        let scheme = c.get("cv_scheme").and_then(|x| x.as_str()).unwrap_or("");
        f.push(("Split epoch".into(), format!("{ep}{}", if scheme.is_empty() { String::new() } else { format!(" · {scheme}") }), Tone::Muted));
    }
    if let Some(rt) = c.get("runtime_s").and_then(|x| x.as_f64()).or(r.runtime_s) {
        f.push(("Runtime".into(), crate::fmt::span(rt as i64), Tone::Muted));
    }
    let mut flags = vec![];
    if let Some(t) = c.get("public_twin").filter(|t| !t.is_null()) {
        let class = s(t, "class");
        if class == "twin" || class == "near" {
            flags.push((if class == "twin" { "public twin".to_string() } else { "near a public notebook".to_string() }, if class == "twin" { Tone::Bad } else { Tone::Accent }));
        }
    }
    if c.get("provenance_note").and_then(|x| x.as_str()).is_some_and(|x| !x.is_empty()) {
        flags.push(("provenance note".into(), Tone::Accent));
    }
    if c.get("family_detail").and_then(|x| x.get("relabelled")).and_then(|x| x.as_bool()) == Some(true) {
        flags.push(("family relabelled".into(), Tone::Muted));
    }
    let status = c.get("status").and_then(|x| x.as_str()).map(String::from).or_else(|| r.status.clone()).unwrap_or_default();
    let champion = c.get("champion").and_then(|x| x.as_bool()).or(r.champion).unwrap_or(false);
    let accepted = acc.and_then(|a| a.get("accept")).and_then(|x| x.as_bool());
    let badge = if champion {
        Some(("New champion".to_string(), Tone::Good))
    } else if status.contains("fail") || status == "debug_failed" {
        Some((crate::fmt::cap(&status), Tone::Bad))
    } else {
        match accepted {
            Some(true) => Some(("Accepted".into(), Tone::Muted)),
            Some(false) => Some(("Not accepted".into(), Tone::Muted)),
            None if !status.is_empty() => Some((crate::fmt::cap(&status), Tone::Muted)),
            None => None,
        }
    };
    let idea = c.get("idea").and_then(|x| x.as_str()).map(String::from).or_else(|| r.idea.clone()).unwrap_or_default();
    let mut line = vec![(r.exp.clone(), Tone::Muted)];
    if let Some((b, t)) = &badge {
        line.push((b.clone(), *t));
    }
    if let Some(h) = holdout {
        line.push((format!("holdout {}", num(h, prec)), Tone::Muted));
    }
    if let Some(g) = c.get("gain_vs_champion").and_then(|g| g.as_f64()) {
        line.push((format!("{} vs champion", crate::fmt::signed(g, prec.parse::<usize>().unwrap_or(4))), Tone::Muted));
    }
    if let Some(pb) = acc.and_then(|a| a.get("p_better")).and_then(|x| x.as_f64()) {
        line.push((format!("P(better) {pb:.2}"), Tone::Muted));
    }
    ResultCard { exp: r.exp.clone(), line, badge, fields: f, flags, commit: d.commit.clone().or_else(|| r.commit.clone()), idea }
}

/// The card as an hk-ui transcript item (fixed-width digits).
pub fn card_item(rc: &ResultCard) -> hk_ui::ItemContent {
    let tone = |t: Tone| match t {
        Tone::Normal => hk_ui::Tone::Normal,
        Tone::Muted => hk_ui::Tone::Muted,
        Tone::Good => hk_ui::Tone::Good,
        Tone::Bad => hk_ui::Tone::Bad,
        Tone::Accent => hk_ui::Tone::Accent,
    };
    let mut fields: Vec<hk_ui::Field> = Vec::new();
    if !rc.idea.is_empty() {
        fields.push(hk_ui::Field { label: "Idea".into(), value: crate::screens::clip(rc.idea.lines().next().unwrap_or(""), 90), tone: hk_ui::Tone::Normal });
    }
    fields.extend(rc.fields.iter().map(|(l, v, t)| hk_ui::Field { label: l.clone(), value: v.clone(), tone: tone(*t) }));
    for (fl, t) in &rc.flags {
        fields.push(hk_ui::Field { label: "Flag".into(), value: fl.clone(), tone: tone(*t) });
    }
    hk_ui::ItemContent::Card(hk_ui::Card { line: rc.line.iter().map(|(t, k)| (t.clone(), tone(*k))).collect(), fields })
}

// ---------- F8: next experiment, gate or error ----------

/// What an F8 stop is: a result card, a run divider, or a tool line that failed.
pub fn is_stop(c: &hk_ui::ItemContent) -> bool {
    match c {
        hk_ui::ItemContent::Card(_) => true,
        hk_ui::ItemContent::Divider(d) => d.starts_with("run ") || d.contains("gate") || d.starts_with("since you last looked"),
        hk_ui::ItemContent::Tool { summary, detail } => {
            let t = format!("{summary} {detail}").to_lowercase();
            t.contains("error") || t.contains("failed") || t.contains("traceback")
        }
        _ => false,
    }
}

/// The next stop after `from` (wrapping), among `n` items.
pub fn next_stop(n: usize, from: usize, stop: impl Fn(usize) -> bool) -> Option<usize> {
    (1..=n).map(|d| (from + d) % n).find(|&i| stop(i))
}

// ---------- composer: slash commands and the Actions menu ----------

/// One socket call the composer or the Actions menu makes.
#[derive(Clone, Debug, PartialEq)]
pub struct Call {
    pub method: &'static str,
    pub params: Value,
    pub label: String,
    /// Pausing lowers autonomy: undoable with this call.
    pub undo: Option<(&'static str, Value)>,
}

impl Call {
    fn new(method: &'static str, params: Value, label: impl Into<String>) -> Call {
        Call { method, params, label: label.into(), undo: None }
    }
}

/// The Actions menu entries: (id, label, needs an experiment id).
pub const ACTIONS: &[(&str, &str, bool)] = &[
    ("step", "Step: run one experiment", false),
    ("rerun", "Rerun an experiment", true),
    ("strategist", "Strategist: rethink the plan", false),
    ("audit", "Audit an experiment", true),
    ("reconcile", "Reconcile with Kaggle", false),
    ("split", "Rebuild the split", false),
    ("submit", "Submit (opens a submit gate)", true),
    ("lb", "Fetch the LB score", true),
    ("frontier", "Refresh the frontier", false),
];

/// An Actions-menu entry (or slash command) as a call. `arg`: the experiment, idea or reason.
pub fn action_call(slug: &str, id: &str, arg: &str) -> Result<Call, String> {
    let arg = arg.trim();
    let exp = || -> Result<String, String> { crate::palette::exp_id(arg.split_whitespace().next().unwrap_or("")).ok_or_else(|| format!("/{id} needs an experiment id, e.g. /{id} e0004")) };
    Ok(match id {
        "step" => {
            // The service needs the idea text (it asks to confirm: it spends quota).
            if arg.chars().count() < 8 {
                return Err("/step needs the idea to run, e.g. /step LightGBM with target-encoded ticket prefix".into());
            }
            Call::new(m::ACT_STEP, json!({"slug": slug, "idea": arg}), format!("Step {slug}"))
        }
        "rerun" => {
            let e = exp()?;
            Call::new(m::ACT_RERUN, json!({"slug": slug, "exp": e}), format!("Rerun {e}"))
        }
        "strategist" | "diverge" => {
            let mut p = json!({"slug": slug});
            if !arg.is_empty() {
                p["reason"] = json!(arg);
            }
            if id == "diverge" {
                p["diverge"] = json!(true);
            }
            Call::new(m::ACT_STRATEGIST, p, format!("Strategist {slug}"))
        }
        "audit" => {
            let e = exp()?;
            Call::new(m::ACT_AUDIT, json!({"slug": slug, "exp": e}), format!("Audit {e}"))
        }
        "reconcile" => Call::new(m::ACT_RECONCILE, json!({"slug": slug}), format!("Reconcile {slug}")),
        "split" => Call::new(m::ACT_SPLIT, json!({"slug": slug}), format!("Split {slug}")),
        "submit" => {
            let e = exp()?;
            Call::new(m::ACT_SUBMIT, json!({"slug": slug, "exp": e}), format!("Submit {e} (opens a submit gate)"))
        }
        "lb" => {
            let e = exp()?;
            Call::new(m::ACT_LB, json!({"slug": slug, "exp": e}), format!("Fetch the LB score of {e}"))
        }
        "frontier" => Call::new(m::ACT_FRONTIER, json!({"slug": slug}), format!("Frontier {slug}")),
        "pause" => {
            let mut c = Call::new(m::COMP_PAUSE, json!({"slug": slug}), format!("Pause {slug}"));
            c.undo = Some((m::COMP_RESUME, json!({"slug": slug})));
            c
        }
        "resume" => Call::new(m::COMP_RESUME, json!({"slug": slug}), format!("Resume {slug}")),
        "idea" => {
            if arg.chars().count() < 8 {
                return Err("/idea needs the idea in a sentence".into());
            }
            Call::new(m::IDEA_ADD, json!({"slug": slug, "text": arg}), "Add idea")
        }
        "direction" => {
            if arg.is_empty() {
                return Err("/direction needs your words".into());
            }
            Call::new(m::DIRECTIONS_ADD, json!({"slug": slug, "text": arg}), "Add direction")
        }
        "withdraw" => {
            let i = arg.split_whitespace().next().filter(|w| w.starts_with('i')).ok_or("/withdraw needs an idea id, e.g. /withdraw i0007")?;
            Call::new(m::IDEA_WITHDRAW, json!({"slug": slug, "id": i}), format!("Withdraw {i}"))
        }
        "veto" => Call::new(m::PLAN_VETO, json!({"slug": slug}), "Veto the plan change"),
        "apply" => Call::new(m::PLAN_APPLY, json!({"slug": slug}), "Apply the plan change"),
        "approve" | "reject" => {
            let g = arg.split_whitespace().next().filter(|w| w.starts_with('g')).ok_or(format!("/{id} needs a gate id, e.g. /{id} g007"))?;
            Call::new(if id == "approve" { m::GATE_APPROVE } else { m::GATE_REJECT }, json!({"slug": slug, "id": g, "via": "app"}), format!("{} {g}", if id == "approve" { "Approve" } else { "Reject" }))
        }
        other => return Err(format!("unknown command /{other} (try /help)")),
    })
}

/// The slash commands, for the composer's hint and `/help` (they mirror `hk` subcommands).
pub const SLASH: &[(&str, &str)] = &[
    ("/idea <text>", "queue an idea (the idea gate checks it)"),
    ("/step <idea>", "run one experiment on this idea now"),
    ("/rerun <exp>", "rerun an experiment"),
    ("/strategist [why]", "start a strategist run"),
    ("/diverge [why]", "a strategist run that must change family"),
    ("/audit <exp>", "audit an experiment"),
    ("/submit <exp>", "open a submit gate (60 s undo once approved)"),
    ("/lb <exp>", "fetch the LB score"),
    ("/reconcile", "reconcile with Kaggle"),
    ("/split", "rebuild the split"),
    ("/frontier", "refresh the frontier"),
    ("/direction <text>", "add a direction (classified by the service)"),
    ("/withdraw <idea>", "withdraw a queued idea"),
    ("/veto", "veto the pending plan change"),
    ("/apply", "apply the pending plan change now"),
    ("/approve <gate>", "approve a gate"),
    ("/reject <gate>", "reject a gate"),
    ("/pause", "pause this competition"),
    ("/resume", "resume it"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Queue an idea.
    Idea,
    /// Start a strategist run with this as the reason.
    Strategist,
}

/// What the composer sends for `text` in `mode`.
pub fn compose(slug: &str, mode: Mode, text: &str) -> Result<Call, String> {
    let t = text.trim();
    if t.is_empty() {
        return Err(String::new());
    }
    if let Some(rest) = t.strip_prefix('/') {
        let (cmd, arg) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        if cmd == "help" || cmd.is_empty() {
            return Err(SLASH.iter().map(|(c, h)| format!("{c}: {h}")).collect::<Vec<_>>().join("\n"));
        }
        return action_call(slug, cmd, arg);
    }
    match mode {
        Mode::Idea => action_call(slug, "idea", t),
        Mode::Strategist => action_call(slug, "strategist", t),
    }
}

// ---------- the transcript's run picker ----------

/// The run picker's options: Live; each running run; then every role run newest first (adapter
/// author, prior reader, strategist, auditor, researcher …, by start time); then experiment
/// workers. Labels are unique (a picked label maps back to its run). At most ~60.
pub fn run_options(runs: &[p::RunInfo], ledger_exps: &[String]) -> Vec<(String, crate::backend::RunPick)> {
    use crate::backend::RunPick;
    let mut v = vec![("Live".to_string(), RunPick::Live)];
    let start = |r: &p::RunInfo| r.started.clone().unwrap_or_else(|| r.modified.clone());
    let mut sorted: Vec<&p::RunInfo> = runs.iter().collect();
    sorted.sort_by_key(|r| std::cmp::Reverse(start(r)));
    let when = |r: &p::RunInfo| {
        crate::fmt::parse_ts(&start(r)).map(|t| t.with_timezone(&chrono::Local).format("%-d %b %H:%M").to_string()).unwrap_or_else(|| r.run.clone())
    };
    let who = |r: &p::RunInfo| match &r.exp {
        Some(e) => format!("{e} · worker"),
        None => crate::fmt::cap(&r.role),
    };
    let push = |label: String, pick: RunPick, v: &mut Vec<(String, RunPick)>| {
        // Two runs in the same minute: the second shows its name.
        let label = if v.iter().any(|o| o.0 == label) { format!("{label} ({})", match &pick { RunPick::Run(r) => r.as_str(), _ => "" }) } else { label };
        if !v.iter().any(|o| o.1 == pick) {
            v.push((label, pick));
        }
    };
    for r in sorted.iter().filter(|r| r.live && r.ended.is_none()) {
        push(format!("{} · running since {}", who(r), when(r)), RunPick::Run(r.run.clone()), &mut v);
    }
    for r in sorted.iter().filter(|r| r.exp.is_none() && r.role != "experimenter" && !r.role.is_empty()).take(40) {
        push(format!("{} · {}", who(r), when(r)), RunPick::Run(r.run.clone()), &mut v);
    }
    let mut exps: Vec<String> = vec![];
    for e in sorted.iter().filter_map(|r| r.exp.clone()).chain(ledger_exps.iter().cloned()) {
        if !exps.contains(&e) {
            exps.push(e);
        }
    }
    // Newest first by id (e0012 before e0004) where the runs list did not order them.
    exps.sort_by(|a, b| b.cmp(a));
    for e in exps.into_iter().take(20) {
        push(format!("{e} · worker"), RunPick::Exp(e), &mut v);
    }
    v
}

// ---------- the run panel (Live) ----------

/// "claude-opus-5-5" → "Opus 5.5", "claude-sonnet-5-5[1m]" → "Sonnet 5.5 (1M)", "haiku" → "Haiku".
pub fn pretty_model(m: &str) -> String {
    let (base, big) = match m.strip_suffix("[1m]") {
        Some(b) => (b, true),
        None => (m, false),
    };
    let base = base.strip_prefix("claude-").unwrap_or(base);
    let mut words: Vec<String> = vec![];
    let mut nums: Vec<&str> = vec![];
    for part in base.split('-') {
        if part.chars().all(|c| c.is_ascii_digit()) && part.len() <= 2 {
            nums.push(part);
        } else if part.chars().all(|c| c.is_ascii_digit()) {
            // a date suffix (20250929): not shown
        } else {
            words.push(crate::fmt::cap(part));
        }
    }
    let mut out = words.join(" ");
    if !nums.is_empty() {
        out = format!("{out} {}", nums.join("."));
    }
    if big {
        out.push_str(" (1M)");
    }
    out.trim().to_string()
}

/// Token counts the way Claude desktop shows them: 812, 21.5k, 312k, 1M.
pub fn tok(n: u64) -> String {
    let trim = |s: String| s.strip_suffix(".0").map(String::from).unwrap_or(s);
    match n {
        0..=999 => n.to_string(),
        1000..=99_999 => format!("{}k", trim(format!("{:.1}", n as f64 / 1e3))),
        100_000..=999_499 => format!("{}k", (n as f64 / 1e3).round()),
        _ => format!("{}M", trim(format!("{:.1}", n as f64 / 1e6))),
    }
}

/// "Adapter author" for `adapter_author-20261206-090715`, "e0004 worker" for `e0004/r1`.
pub fn run_who(run: &str, role: &str) -> String {
    match run.split_once('/') {
        Some((exp, _)) if exp.starts_with('e') => format!("{exp} worker"),
        _ if !role.is_empty() => crate::fmt::cap(role),
        _ => run.to_string(),
    }
}

pub fn engine_label(e: Option<&str>) -> String {
    match e {
        Some("own") => "own engine".into(),
        Some("claude") => "Claude Code".into(),
        Some(x) => x.replace('-', " "),
        None => "engine unknown".into(),
    }
}

/// What the run is doing between items: "Thinking · ~21k tokens", "Running Bash · 40s".
pub fn pulse_line(st: &p::RunStats) -> Option<String> {
    let pl = st.pulse.as_ref()?;
    match pl.kind.as_str() {
        "thinking" => Some(match pl.tokens {
            Some(t) if t >= 1000 => format!("Thinking · ~{}k tokens", t / 1000),
            _ => "Thinking…".into(),
        }),
        "tool" => {
            let mut s = format!("Running {}", pl.tool.as_deref().unwrap_or("a tool"));
            if let Some(x) = pl.secs.filter(|x| *x > 0) {
                s.push_str(&format!(" · {}", crate::fmt::span(x as i64)));
            }
            Some(s)
        }
        _ => None,
    }
}

/// The context in use against the session limit (a fresh session starts past it), else
/// against the model's window: (fraction, "27k of 150k session limit").
pub fn context_line(st: &p::RunStats) -> (f64, String) {
    let k = tok;
    if st.context_ceiling > 0 && st.context_ceiling < st.context_window.max(1) {
        (st.context_tokens as f64 / st.context_ceiling as f64, format!("{} of {} session limit", k(st.context_tokens), k(st.context_ceiling)))
    } else {
        let w = st.context_window.max(1);
        (st.context_tokens as f64 / w as f64, format!("{} of {} window", k(st.context_tokens), k(w)))
    }
}

/// The token rows: (label, value, tooltip).
pub fn token_rows(st: &p::RunStats) -> Vec<(&'static str, String, String)> {
    let k = tok;
    let out = if st.output_estimated { format!("≈{}", k(st.output_tokens)) } else { k(st.output_tokens) };
    let out_tip = if st.output_estimated { "Estimated while the run is going (thinking estimates; the exact figure comes with the run's result)".to_string() } else { "Output tokens".to_string() };
    vec![
        ("In", k(st.input_tokens), "Uncached input tokens".into()),
        ("Out", out, out_tip),
        ("Cache read", k(st.cache_read), "Input read from the prompt cache".into()),
        ("Cache write", k(st.cache_write), "Input written to the prompt cache".into()),
    ]
}

/// The option label for the current pick ("Live" when the pick is not in the list).
pub fn run_label(opts: &[(String, crate::backend::RunPick)], pick: &crate::backend::RunPick) -> String {
    opts.iter().find(|o| &o.1 == pick).map(|o| o.0.clone()).unwrap_or_else(|| "Live".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(kind: &str, data: Value, ts: &str) -> p::LogEvent {
        p::LogEvent { slug: "t".into(), ts: ts.into(), kind: kind.into(), data }
    }

    #[test]
    fn stage_card_from_stages() {
        let row = |stage: &str, status: &str, detail: &str, ts: &str| p::ExpStage { slug: "t".into(), exp: "e0007".into(), stage: stage.into(), status: status.into(), ts: ts.into(), detail: detail.into(), lane: "holdout".into(), derived: false };
        let mut st = p::ExpStages { slug: "t".into(), exp: "e0007".into(), stages: vec![row("worker", "started", "", "1")], current: Some("worker".into()) };
        let v = StageVm::from_stages(&st, "wcg".into());
        assert_eq!(v.steps, [St::Running, St::Pending, St::Pending, St::Pending, St::Pending, St::Pending]);
        assert!(v.live() && v.idea == "wcg" && v.started == "1");
        // Smoke started: worker done, lint skipped over (done), smoke running.
        st.stages.extend([row("worker", "done", "", "2"), row("smoke", "started", "", "3")]);
        st.current = Some("smoke".into());
        let v = StageVm::from_stages(&st, String::new());
        assert_eq!(v.current(), Some(2));
        assert_eq!((v.steps[0], v.steps[1]), (St::Done, St::Done));
        assert_eq!(v.step_ts, "3");
        // Scored and applied.
        st.stages.extend([row("smoke", "done", "", "4"), row("full", "done", "", "5"), row("score", "done", "holdout 0.84358", "6"), row("applied", "done", "new champion", "7")]);
        st.current = None;
        let v = StageVm::from_stages(&st, String::new());
        assert_eq!(v.current(), None);
        assert!(v.steps.iter().all(|s| *s == St::Done));
        assert_eq!(v.holdout, Some(0.84358));
        assert!(v.champion && !v.live());
        // A failure marks its stage and stops the timer.
        let st2 = p::ExpStages { slug: "t".into(), exp: "e0009".into(), stages: vec![row("worker", "done", "", "1"), row("lint", "failed", "KFold under a time scheme", "2")], current: None };
        let v = StageVm::from_stages(&st2, String::new());
        assert_eq!(v.steps[1], St::Failed);
        assert_eq!(v.error.as_deref(), Some("KFold under a time scheme"));
        assert!(!v.live());
        // The latest experiment in the log.
        let rows3 = vec![ev("step_start", json!({"exp": "e0010", "idea": "x"}), "9"), ev("step_done", json!({"exp": "e0009", "status": "scored", "holdout": 0.8}), "8")];
        assert_eq!(latest_started(&rows3), Some(("e0010".into(), "x".into())));
        assert!(latest_started(&[]).is_none());
        let rr = recent_results(&rows3, 5);
        assert_eq!(rr.len(), 1);
        assert_eq!(rr[0].0, "e0009");
    }

    #[test]
    fn result_cards() {
        let card = json!({"exp": "e0004", "holdout": 0.8435754, "gain_vs_champion": 0.050279, "acceptance": {"accept": true, "ci": [0.0111, 0.0893], "p_better": 0.979}, "champion": true, "spot_check": null,
            "family": "rules", "audit": "passed before acceptance", "split_epoch": 2, "cv_scheme": "stratified", "compute": {"accel": "GpuT4x2", "gpu_reserved_h": 1.5, "kernel_s": 2700.0},
            "public_twin": {"class": "near", "similarity": 0.8}, "idea": "WCG + gender\nmore"});
        let d = p::ExpDetail { row: p::LedgerRow { exp: "e0004".into(), spot_check: Some(true), ..Default::default() }, card: Some(card), commit: Some("abc1234".into()), ..Default::default() };
        let rc = result_card(&d, "max", "auto");
        let get = |l: &str| rc.fields.iter().find(|f| f.0 == l).map(|f| (f.1.clone(), f.2));
        assert_eq!(get("Holdout").unwrap().0, "0.8436");
        assert_eq!(get("Change vs champion").unwrap(), ("+0.0503".into(), Tone::Good));
        assert_eq!(get("90% CI").unwrap().0, "+0.0111 to +0.0893");
        assert_eq!(get("P(better)").unwrap(), ("0.979".into(), Tone::Good));
        assert_eq!(get("Spot check").unwrap(), ("passed".into(), Tone::Good));
        assert_eq!(get("Audit").unwrap().1, Tone::Good);
        assert_eq!(get("GPU hours").unwrap().0, "0.75 h used of 1.50 h · GpuT4x2");
        assert_eq!(get("Split epoch").unwrap().0, "2 · stratified");
        assert_eq!(rc.badge, Some(("New champion".into(), Tone::Good)));
        assert_eq!(rc.flags, vec![("near a public notebook".into(), Tone::Accent)]);
        assert_eq!(rc.line.iter().map(|l| l.0.as_str()).collect::<Vec<_>>(), ["e0004", "New champion", "holdout 0.8436", "+0.0503 vs champion", "P(better) 0.98"]);
        assert_eq!(rc.line.iter().filter(|l| l.1 == Tone::Good).count(), 1, "only the champion is green");
        assert_eq!(rc.idea, "WCG + gender\nmore");
        assert_eq!(rc.commit.as_deref(), Some("abc1234"));
        // Lower is better: a negative gain is an improvement.
        let d2 = p::ExpDetail { row: p::LedgerRow { exp: "e1".into(), ..Default::default() }, card: Some(json!({"gain_vs_champion": -0.01, "status": "debug_failed"})), ..Default::default() };
        let rc2 = result_card(&d2, "min", "4");
        assert_eq!(rc2.fields[0].2, Tone::Good);
        assert_eq!(rc2.badge.unwrap().1, Tone::Bad);
        assert!(matches!(card_item(&rc), hk_ui::ItemContent::Card(_)));
    }

    #[test]
    fn f8_stops() {
        let items = [hk_ui::ItemContent::Divider("run e0004/r0".into()), hk_ui::ItemContent::Markdown("x".into()), hk_ui::ItemContent::Tool { summary: "Bash · pytest".into(), detail: "Traceback (most recent call last)".into() }, hk_ui::ItemContent::Markdown("y".into())];
        let stop = |i: usize| is_stop(&items[i]);
        assert_eq!(next_stop(items.len(), 0, stop), Some(2));
        assert_eq!(next_stop(items.len(), 2, stop), Some(0), "wraps");
        assert_eq!(next_stop(0, 0, |_| true), None);
    }

    #[test]
    fn slash_commands_and_actions() {
        let c = compose("titanic", Mode::Idea, "Try target encoding of ticket prefix").unwrap();
        assert_eq!((c.method, c.params["text"].as_str()), (m::IDEA_ADD, Some("Try target encoding of ticket prefix")));
        let c = compose("titanic", Mode::Strategist, "the LB gap is too big").unwrap();
        assert_eq!(c.method, m::ACT_STRATEGIST);
        assert_eq!(c.params["reason"], "the LB gap is too big");
        let c = compose("titanic", Mode::Idea, "/submit E-4").unwrap();
        assert_eq!((c.method, c.params["exp"].as_str()), (m::ACT_SUBMIT, Some("e0004")));
        assert!(c.label.contains("gate"));
        assert_eq!(compose("titanic", Mode::Idea, "/rerun").unwrap_err(), "/rerun needs an experiment id, e.g. /rerun e0004");
        assert_eq!(compose("t", Mode::Idea, "/diverge stuck").unwrap().params["diverge"], true);
        assert!(compose("t", Mode::Idea, "/help").unwrap_err().contains("/lb <exp>"));
        assert!(compose("t", Mode::Idea, "/bogus").unwrap_err().contains("unknown command"));
        assert_eq!(compose("t", Mode::Idea, "  ").unwrap_err(), "");
        let p = compose("t", Mode::Idea, "/pause").unwrap();
        assert_eq!(p.undo.unwrap().0, m::COMP_RESUME);
        assert_eq!(compose("t", Mode::Idea, "/approve g012").unwrap().params["id"], "g012");
        assert_eq!(compose("t", Mode::Idea, "/withdraw i0003 dup").unwrap().params["id"], "i0003");
        assert!(compose("t", Mode::Idea, "/idea short").is_err());
        for (id, _, needs) in ACTIONS {
            let r = action_call("t", id, if *needs { "e0001" } else if *id == "step" { "an idea long enough" } else { "" });
            assert!(r.is_ok(), "{id}: {r:?}");
        }
        assert!(action_call("t", "step", "").unwrap_err().contains("needs the idea"));
        assert_eq!(action_call("t", "step", "WCG rules on the residual males").unwrap().params["idea"], "WCG rules on the residual males");
    }
    #[test]
    fn run_panel_lines() {
        assert_eq!(pretty_model("claude-opus-5-5"), "Opus 5.5");
        assert_eq!(pretty_model("claude-sonnet-5-5[1m]"), "Sonnet 5.5 (1M)");
        assert_eq!(pretty_model("claude-haiku-4-5-20251001"), "Haiku 4.5");
        assert_eq!(pretty_model("haiku"), "Haiku");
        assert_eq!((engine_label(Some("own")).as_str(), engine_label(Some("claude")).as_str()), ("own engine", "Claude Code"));
        let mut st = p::RunStats { context_tokens: 27_000, context_ceiling: 150_000, context_window: 1_000_000, output_tokens: 21_500, output_estimated: true, ..Default::default() };
        let (f, l) = context_line(&st);
        assert!((f - 0.18).abs() < 1e-9);
        assert_eq!(l, "27k of 150k session limit");
        assert_eq!([tok(812), tok(21_540), tok(312_400), tok(1_000_000), tok(1_260_000)], ["812", "21.5k", "312k", "1M", "1.3M"]);
        assert_eq!(token_rows(&st)[1].1, "≈21.5k");
        assert_eq!(pulse_line(&st), None);
        st.pulse = Some(p::Pulse { kind: "thinking".into(), tokens: Some(21_000), ..Default::default() });
        assert_eq!(pulse_line(&st).as_deref(), Some("Thinking · ~21k tokens"));
        st.pulse = Some(p::Pulse { kind: "thinking".into(), tokens: Some(0), ..Default::default() });
        assert_eq!(pulse_line(&st).as_deref(), Some("Thinking…"));
        st.pulse = Some(p::Pulse { kind: "tool".into(), tool: Some("Bash".into()), secs: Some(40), ..Default::default() });
        assert_eq!(pulse_line(&st).as_deref(), Some("Running Bash · 40s"));
        st.context_ceiling = 0;
        assert_eq!(context_line(&st).1, "27k of 1M window");
    }

    #[test]
    fn run_picker_options() {
        use crate::backend::RunPick;
        let run = |run: &str, role: &str, exp: Option<&str>, started: &str| p::RunInfo { run: run.into(), role: role.into(), exp: exp.map(String::from), bytes: 10, modified: started.into(), live: false, started: Some(started.into()), ended: None };
        let runs = vec![
            run("e0004/r0", "experimenter", Some("e0004"), "2026-11-28T06:00:00Z"),
            run("auditor-20261128-070000", "auditor", None, "2026-11-28T07:00:00Z"),
            run("strategist-20261128-060812", "strategist", None, "2026-11-28T06:08:12Z"),
            run("strategist-20261128-090000", "strategist", None, "2026-11-28T09:00:00Z"),
            run("e0006/r1", "experimenter", Some("e0006"), "2026-11-28T08:00:00Z"),
        ];
        let mut runs = runs;
        runs.push(p::RunInfo { live: true, ..run("adapter_author-20261128-100000", "adapter_author", None, "2026-11-28T10:00:00Z") });
        runs.push(run("prior_reader-20261128-095900", "prior_reader", None, "2026-11-28T09:59:00Z"));
        runs.push(run("prior_reader-20261128-095930", "prior_reader", None, "2026-11-28T09:59:30Z"));
        let o = run_options(&runs, &["e0005".into(), "e0006".into()]);
        let at = |ts: &str| crate::fmt::parse_ts(ts).unwrap().with_timezone(&chrono::Local).format("%-d %b %H:%M").to_string();
        let labels: Vec<String> = o.iter().map(|x| x.0.clone()).collect();
        assert_eq!(
            labels,
            [
                "Live".to_string(),
                format!("Adapter author · running since {}", at("2026-11-28T10:00:00Z")),
                format!("Prior reader · {}", at("2026-11-28T09:59:30Z")),
                format!("Prior reader · {} (prior_reader-20261128-095900)", at("2026-11-28T09:59:00Z")),
                format!("Strategist · {}", at("2026-11-28T09:00:00Z")),
                format!("Auditor · {}", at("2026-11-28T07:00:00Z")),
                format!("Strategist · {}", at("2026-11-28T06:08:12Z")),
                "e0006 · worker".into(),
                "e0005 · worker".into(),
                "e0004 · worker".into(),
            ]
        );
        assert_eq!(o[1].1, RunPick::Run("adapter_author-20261128-100000".into()));
        assert_eq!(o[7].1, RunPick::Exp("e0006".into()));
        assert_eq!(run_label(&o, &RunPick::Exp("e0005".into())), "e0005 · worker");
        let p = RunPick::Run("strategist-20261128-090000".into()).read_params("titanic").unwrap();
        assert_eq!((p["run"].as_str(), p.get("role")), (Some("strategist-20261128-090000"), None));
        assert_eq!(run_label(&o, &RunPick::Exp("e9999".into())), "Live");
        // The selector params: a backward read from the end of the newest matching run.
        let p = RunPick::Role("auditor".into()).read_params("titanic").unwrap();
        assert_eq!((p["role"].as_str(), p["run"].as_str(), p["limit"].as_u64()), (Some("auditor"), Some(""), Some(400)));
        assert!(p.get("exp").is_none() && p["before"].as_u64().is_some());
        assert!(RunPick::Live.read_params("titanic").is_none());
        // Nothing known yet: just Live.
        assert_eq!(run_options(&[], &[]).len(), 1);
    }
}
