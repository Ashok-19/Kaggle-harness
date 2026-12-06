//! Gate cards for the inbox, the gates pane and the competition view: a recap and evidence per
//! gate kind, the button words, the veto or decision countdown, and the held-decision state.

use hk_proto as p;
use serde_json::Value;

#[derive(Clone, Debug, PartialEq)]
pub struct GateVm {
    pub slug: String,
    pub id: String,
    pub kind: String,
    /// A short headline ("LB probe", "Plan change", "Final picks").
    pub head: String,
    /// The one question the buttons answer ("Apply this plan change now?").
    pub question: String,
    pub recap: Vec<String>,
    pub evidence: Vec<String>,
    pub approve: &'static str,
    /// Empty: no reject button (an acknowledgement, see [`acknowledgement`]).
    pub reject: &'static str,
    /// Approving cannot be taken back once applied (held 60 s by the service).
    pub irreversible: bool,
    /// A time on the gate: when it applies by itself (plan diffs, see `auto_apply`), or only
    /// a deadline (final picks: they never decide themselves, `daemon::final_pick`).
    pub due: Option<String>,
    /// `due` is when the gate applies by itself (plan diffs only). Otherwise it is a deadline
    /// and nothing happens without you.
    pub auto_apply: bool,
    /// A decision is waiting out its undo window: (decision, until, deferred).
    pub pending: Option<(String, String, bool)>,
    /// The held decision's undo token (empty when only an event announced it: then the
    /// newest undo toast is used).
    pub undo_token: String,
    pub decided_via: Option<String>,
    /// Final picks: the experiment ids, side by side.
    pub picks: Vec<Pick>,
    /// The experiments the gate is about (for links and detail).
    pub exps: Vec<String>,
    pub ts: String,
    pub rev: String,
    /// Never applies by itself (cv_change).
    pub never_auto: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Pick {
    pub exp: String,
    pub holdout: Option<f64>,
    pub lb: Option<f64>,
    /// The endgame refit of this pick (`refits.<exp>`, harnessd refit.rs), once planned.
    pub refit: Option<Refit>,
    /// What approving submits for it: "asis" (the default) or "refit" (`choices.<exp>`).
    pub choice: String,
}

/// A pick's refit on train + holdout: its status and, when done, the vault comparison.
#[derive(Clone, Debug, PartialEq)]
pub struct Refit {
    /// "running" | "done" | "failed" | "as-is only"
    pub status: String,
    pub asis_vault: Option<f64>,
    pub refit_vault: Option<f64>,
    /// "refit" | "asis"
    pub recommend: Option<String>,
    pub why: String,
    pub p_refit_loses: Option<f64>,
}

impl Pick {
    /// The refit can be chosen: it finished and passed through the vault check.
    pub fn can_refit(&self) -> bool {
        self.refit.as_ref().is_some_and(|r| r.status == "done")
    }
}

fn refit_of(d: &Value, exp: &str) -> Option<Refit> {
    let r = d.get("refits")?.get(exp)?;
    if !r.is_object() {
        return None;
    }
    let f = |k: &str| r.get(k).and_then(|x| x.as_f64()).filter(|x| x.is_finite());
    Some(Refit { status: s(r, "status"), asis_vault: f("asis_vault"), refit_vault: f("refit_vault"), recommend: r.get("recommend").and_then(|x| x.as_str()).map(String::from), why: s(r, "why"), p_refit_loses: f("p_refit_loses") })
}

fn s(v: &Value, k: &str) -> String {
    match v.get(k) {
        Some(Value::String(x)) => x.clone(),
        Some(Value::Null) | None => String::new(),
        Some(o) => o.to_string(),
    }
}

fn strs(v: &Value) -> Vec<String> {
    v.as_array().map(|a| a.iter().map(|x| x.as_str().map(String::from).unwrap_or_else(|| x.to_string())).collect()).unwrap_or_default()
}

/// Gate kinds that are only acknowledged: approving and rejecting do the same (nothing is
/// undone either way), so the card has one button, "Acknowledge".
pub fn acknowledgement(kind: &str) -> bool {
    matches!(kind, "direction_drift" | "audit_review" | "local_only_drift")
}

/// Approve cannot be pressed: final picks past their deadline (the service closes the gate at
/// the deadline; Kaggle picks by its own rule). The reason, for the button's tooltip.
pub fn approve_blocked(v: &GateVm, now: chrono::DateTime<chrono::Utc>) -> Option<&'static str> {
    let past = v.due.as_deref().and_then(|d| crate::fmt::secs_until(d, now)).is_some_and(|s| s <= 0);
    (v.kind == "final_pick" && past).then_some("The deadline has passed: final picks can no longer be submitted")
}

/// [`gate_vm_prec`] with the metric's own precision.
pub fn gate_vm(g: &p::GateView) -> GateVm {
    gate_vm_prec(g, "auto")
}

/// The card for a gate; scores at `prec` digits (the score-precision setting).
pub fn gate_vm_prec(g: &p::GateView, prec: &str) -> GateVm {
    let d = &g.data;
    let mut recap = vec![];
    let mut evidence = vec![];
    let mut picks = vec![];
    let mut exps = vec![];
    let mut never_auto = false;
    let (head, approve, reject) = match g.kind.as_str() {
        "submit" => {
            let e = s(d, "exp");
            if let Some(h) = d.get("holdout").and_then(|h| h.as_f64()) {
                recap.push(format!("Submits {e} (holdout {}) to Kaggle: one of today's submissions.", crate::fmt::score(h, prec)));
            }
            if !s(d, "sha256").is_empty() {
                evidence.push(format!("submission.csv sha256 {}", &s(d, "sha256")[..12.min(s(d, "sha256").len())]));
            }
            exps.push(e);
            ("LB probe", "Approve", "Reject")
        }
        "plan_diff" => {
            let diff = d.get("diff").cloned().unwrap_or(Value::Null);
            let bet = diff.pointer("/proposed/bet").and_then(|b| b.as_str()).unwrap_or_default();
            if !bet.is_empty() {
                recap.push(format!("Proposed bet: {bet}"));
            }
            let gain = s(&diff, "expected_gain");
            if !gain.is_empty() {
                recap.push(format!("Expected gain: {gain}"));
            }
            let why = s(&diff, "rationale");
            if !why.is_empty() {
                recap.push(format!("Why: {why}"));
            }
            evidence = strs(&diff["evidence"]);
            ("Plan change", "Apply now", "Veto")
        }
        "final_pick" => {
            let info = d.get("info").and_then(|i| i.as_array()).cloned().unwrap_or_default();
            for e in strs(&d["picks"]) {
                let row = info.iter().find(|r| r["exp"].as_str() == Some(e.as_str()));
                let choice = d.pointer(&format!("/choices/{e}")).and_then(|c| c.as_str()).unwrap_or("asis").to_string();
                picks.push(Pick { exp: e.clone(), holdout: row.and_then(|r| r["holdout"].as_f64()), lb: row.and_then(|r| r["lb_sanity"].as_f64()), refit: refit_of(d, &e), choice });
                exps.push(e);
            }
            let rule = s(d, "rule");
            if !rule.is_empty() {
                recap.push(format!("Rule: {rule}"));
            }
            // E2: endgame refits (compute only; the user's choice per pick decides the file).
            if let Some(rf) = d.get("refits").and_then(|r| r.as_object()) {
                for (e, r) in rf {
                    let choice = match d.pointer(&format!("/choices/{e}")).and_then(|c| c.as_str()) {
                        Some("refit") => "the refit",
                        _ => "the original",
                    };
                    let why = s(r, "why");
                    recap.push(match s(r, "status").as_str() {
                        "done" => {
                            let v = |k: &str| r.get(k).and_then(|x| x.as_f64()).map(|x| crate::fmt::score(x, prec)).unwrap_or_else(|| "—".into());
                            format!("{e}: refit vault {} vs as-is {}, recommends {} ({why}); submitting {choice}", v("refit_vault"), v("asis_vault"), if s(r, "recommend") == "refit" { "the refit" } else { "the original" })
                        }
                        st => format!("{e}: refit {}{}; submitting {choice}", crate::fmt::plain(st), if why.is_empty() { String::new() } else { format!(" ({why})") }),
                    });
                }
            }
            recap.push("Nothing is submitted unless you approve. Approving submits each pick as you chose it (original or refit); then tick both on the Kaggle website.".into());
            ("Final picks", "Approve", "Reject")
        }
        "mission" => ("Objective contract", "Approve", "Reject"),
        "adapter" => ("Competition adapter", "Approve and start", "Reject"),
        "adapter_help" => ("Adapter drafts failed", "Try again", "Leave it stopped"),
        "prior_work" => {
            recap.push(format!("{} claims were read from your earlier work ({}). They are marked old: the harness verifies before relying on them, and tries families the old work never touched first.", d.get("claims").and_then(|x| x.as_u64()).unwrap_or(0), s(d, "source")));
            ("Earlier work", "Use it", "Discard")
        }
        "kernel_private" => {
            never_auto = true;
            recap.push(format!("Kaggle says {} is not private. No experiment kernel is pushed until you answer.", s(d, "kref")));
            recap.push("Make it private (or delete it) on kaggle.com, then approve: the next push checks the visibility again. Reject pauses the competition.".into());
            ("Kernel not private", "Re-check", "Pause")
        }
        "data_kernel_help" => {
            recap.push(format!("Every automatic round of the label-isolation data kernel failed; no experiment runs without it. Last error: {}", s(d, "error")));
            ("Data kernel failed", "Try again", "Pause")
        }
        "loop_error" => {
            recap.push(format!("The same error stopped the loop three times in a row: {}", s(d, "error")));
            recap.push("It keeps retrying every 5 min either way; approving retries now, rejecting pauses the competition.".into());
            ("Loop keeps failing", "Retry now", "Pause")
        }
        "kickoff_help" => {
            recap.push(format!("The kickoff failed three automatic retries. Last error: {}", s(d, "error")));
            ("Kickoff failed", "Retry", "Leave it stopped")
        }
        "direction_retire" => {
            recap.push(format!("Nothing has used your preference {} \"{}\" for {} days.", s(d, "id"), s(d, "text"), s(d, "days")));
            ("Unused preference", "Retire", "Keep")
        }
        "kickoff" => {
            recap.push("Approving writes your directions and seed ideas and starts the loop.".into());
            ("Kickoff draft", "Approve", "Reject")
        }
        "direction_drift" => {
            let e = s(d, "exp");
            recap.push(format!("The auditor says {e} violates {}: \"{}\".", s(d, "direction"), s(d, "text")));
            recap.push("The experiment stays in the ledger; acknowledging closes this notice.".into());
            let ev = s(d, "evidence");
            if !ev.is_empty() {
                evidence.push(ev);
            }
            exps.push(e);
            ("Direction violated", "Acknowledge", "")
        }
        "research_licence" => {
            recap.push(format!("{} is under {}: allow the research idea {} to use it?", s(d, "repo"), s(d, "licence"), s(d, "idea")));
            ("Licence", "Approve", "Reject")
        }
        "priors_diff" => {
            let rows = d.get("rows").and_then(|r| r.as_array()).cloned().unwrap_or_default();
            recap.push(format!("{} for the {} priors library (text about techniques only).", crate::ui::plural(rows.len(), "technique row", "technique rows"), crate::fmt::plain(&s(d, "domain"))));
            for r in rows.iter().take(6) {
                evidence.push(format!("{} · Δ {}", s(r, "technique"), s(r, "delta")));
            }
            ("Priors update", "Approve", "Reject")
        }
        "cv_change" => {
            never_auto = true;
            let from = d.pointer("/from/scheme").and_then(|x| x.as_str()).unwrap_or("?");
            let to = d.pointer("/to/scheme").and_then(|x| x.as_str()).unwrap_or("?");
            recap.push(format!("CV {from} → {to}, proposed by {}: {}", s(d, "by"), s(d, "why")));
            recap.push("Approving starts a new split epoch once the lanes drain: the champion and the top banked runs are rerun under it.".into());
            ("CV change", "Approve", "Reject")
        }
        "audit_review" => {
            recap.push(format!("Claim: {}", s(d, "claim")));
            recap.push(format!("Reason: {}", s(d, "reason")));
            recap.push("The revocation already happened; acknowledging closes this notice.".into());
            ("Audit review", "Acknowledge", "")
        }
        // lanes.rs try_colab: a Colab run past the auto-approve rule waits for you.
        "colab_run" => {
            let hours = d.get("hours").and_then(|x| x.as_f64());
            let cu = d.get("cu").and_then(|x| x.as_f64());
            let machine = d.get("machine").map(|m| m.as_str().map(String::from).unwrap_or_else(|| s(m, "accel"))).map(|a| if a == "NONE" { "CPU".to_string() } else { a }).unwrap_or_default();
            let mut line = format!("Run {} on Colab", s(d, "exp"));
            if !machine.is_empty() {
                line.push_str(&format!(" ({machine})"));
            }
            if let (Some(h), Some(c)) = (hours, cu) {
                line.push_str(&format!(": about {h:.1} h, up to {c:.1} compute units"));
            }
            recap.push(line);
            let why = s(d, "why");
            if !why.is_empty() {
                recap.push(format!("Why: {why}"));
            }
            recap.push("Rejecting keeps it on Kaggle. Unanswered for 6 h, or once Kaggle can run it, the run goes to Kaggle and this card closes.".into());
            exps.push(s(d, "exp"));
            ("Colab run", "Run on Colab", "Not on Colab")
        }
        // objective.rs: banked rows held only on this machine after a data change.
        "local_only_drift" => {
            let n = d.get("shas").and_then(|x| x.as_array()).map(|a| a.len()).unwrap_or(0);
            recap.push(format!("{}: {} held only on this machine cannot be re-verified on Kaggle after the data change, so they stay void.", s(d, "task"), crate::ui::plural(n, "banked artifact", "banked artifacts")));
            ("Local-only results void", "Acknowledge", "")
        }
        // harnessd nbinputs.rs: a public notebook's datasets, notebook outputs or models.
        "notebook_inputs" => {
            let ins = d.get("inputs").and_then(|x| x.as_array()).cloned().unwrap_or_default();
            recap.push(format!(
                "Ideas that reproduce the public notebook {} need {} it reads. Allow adds {} to this competition's allowed sources, and those experiments get {} attached.",
                s(d, "notebook"),
                crate::ui::plural(ins.len(), "public input", "public inputs"),
                if ins.len() == 1 { "it" } else { "them" },
                if ins.len() == 1 { "it" } else { "them" }
            ));
            recap.push("Run without: those ideas run on the competition data alone. They wait for your answer; other ideas keep running.".into());
            if d.get("holdout").and_then(|x| x.as_bool()).unwrap_or(false) {
                recap.push("A public input can contain the competition's own labels; then holdout scores of these experiments look better than they are.".into());
            }
            for i in &ins {
                let kind = s(i, "kind_word");
                evidence.push(format!("{} · {}", s(i, "ref"), if kind.is_empty() { s(i, "kind") } else { kind }));
            }
            ("Notebook inputs", "Allow", "Run without")
        }
        "external_data" => {
            recap.push(format!(
                "An agent ({}) proposes fetching \"{}\" ({}) from outside Kaggle: {}",
                s(d, "by"),
                s(d, "name"),
                s(d, "kind").replace('_', " "),
                s(d, "what")
            ));
            recap.push(format!("Why: {}", s(d, "why")));
            let note = s(d, "licence_note");
            recap.push(format!("Licence: {}{}. Check it against the competition's external-data rules.", s(d, "licence"), if note.is_empty() { String::new() } else { format!(" ({note})") }));
            recap.push(format!(
                "Fetch: a private Kaggle CPU kernel with internet on downloads about {:.1} GB, and its output goes on the allowed sources. Only ideas that name it use it. Don't fetch: those ideas run without it.",
                d.get("est_gb").and_then(|x| x.as_f64()).unwrap_or(0.0)
            ));
            for u in d.get("urls").and_then(|x| x.as_array()).into_iter().flatten() {
                evidence.push(s_val(u));
            }
            for k in ["licence_url", "code_url", "data_url"] {
                let v = s(d, k);
                if !v.is_empty() {
                    evidence.push(format!("{}: {v}", k.replace('_', " ")));
                }
            }
            ("External data", "Fetch", "Don't fetch")
        }
        "prior_datasets" => {
            recap.push(format!("The earlier work stored its heavy artefacts as your own private Kaggle datasets ({:.1} GB in all). Its claims cite the ones below.", d.get("gb").and_then(|x| x.as_f64()).unwrap_or(0.0)));
            recap.push("Allow: they go on this competition's allowed sources, and ideas that name one get it attached. Don't allow: ideas run without them.".into());
            for i in d.get("inputs").and_then(|x| x.as_array()).into_iter().flatten() {
                evidence.push(format!("{} · {:.2} GB · {}", s(i, "ref"), i.get("gb").and_then(|x| x.as_f64()).unwrap_or(0.0), s(i, "title")));
            }
            ("Earlier-work datasets", "Allow", "Don't allow")
        }
        _ => ("Gate", "Approve", "Reject"),
    };
    if recap.is_empty() {
        recap.push(g.summary.clone());
    }
    let e0 = exps.first().cloned().unwrap_or_default();
    let question = match g.kind.as_str() {
        "submit" => format!("Submit {} to Kaggle?", if e0.is_empty() { "it" } else { e0.as_str() }),
        "plan_diff" => "Apply this plan change now, or veto it?".to_string(),
        "final_pick" => "Submit these as your final picks?".into(),
        "mission" => "Approve this objective contract?".into(),
        "kickoff" => "Approve the kickoff draft and start the loop?".into(),
        "direction_drift" => format!("Acknowledge the drift in {}?", if e0.is_empty() { "the experiment" } else { e0.as_str() }),
        "research_licence" => "Allow the idea to use it?".into(),
        "priors_diff" => "Write these rows to the priors library?".into(),
        "cv_change" => "Change the CV scheme?".into(),
        "audit_review" => "Acknowledge the audit finding?".into(),
        "colab_run" => "Spend Colab compute units on this run?".into(),
        "local_only_drift" => "Acknowledge that these results stay void?".into(),
        "adapter" => "Approve this adapter (data loading, holdout units and the metric) and start experimenting?".into(),
        "adapter_help" => "Let the harness draft the adapter again?".into(),
        "prior_work" => "Use these claims from your earlier work?".into(),
        "kernel_private" => "Made it private? Check the visibility again?".into(),
        "data_kernel_help" => "Give the data kernel a new round of tries?".into(),
        "loop_error" => "Retry the loop now?".into(),
        "kickoff_help" => "Retry the kickoff?".into(),
        "direction_retire" => "Retire this preference?".into(),
        "notebook_inputs" => "Allow these public inputs for this competition?".into(),
        "external_data" => "Fetch this external data and allow it for this competition?".into(),
        "prior_datasets" => "Allow your earlier-work datasets for this competition?".into(),
        _ => "Approve?".into(),
    };
    GateVm {
        question,
        slug: g.slug.clone(),
        id: g.id.clone(),
        kind: g.kind.clone(),
        head: head.into(),
        recap,
        evidence,
        approve,
        reject,
        irreversible: g.irreversible,
        due: g.due.clone(),
        auto_apply: auto_applies(&g.kind),
        pending: g.pending.as_ref().map(|pu| (pu.decision.clone(), pu.until.clone(), pu.deferred)),
        undo_token: g.pending.as_ref().map(|pu| pu.token.clone()).unwrap_or_default(),
        decided_via: g.decided_via.clone(),
        picks,
        exps: exps.into_iter().filter(|e| !e.is_empty()).collect(),
        ts: g.ts.clone(),
        rev: g.rev.clone(),
        never_auto,
    }
}

/// Gate kinds whose `due` is an auto-apply time: only plan diffs (`daemon::apply_due_plan_diffs`).
/// Final picks carry Kaggle's deadline in `due`, and are rejected unanswered when it passes
/// (`daemon::finals_expired`): nothing is ever submitted for you.
pub fn auto_applies(kind: &str) -> bool {
    kind == "plan_diff"
}

/// The countdown line for a gate and its tooltip: ("Applies in 3h 11m", "Applies by itself at
/// 14:00 unless you veto it") or ("Deadline in 2d 19h · nothing is submitted unless you
/// approve", "…"). The one place this wording lives (inbox cards, the gate box, the strips).
pub fn due_line(v: &GateVm, now: chrono::DateTime<chrono::Utc>, twelve: bool) -> Option<(String, String)> {
    let d = v.due.as_deref()?;
    let cd = crate::fmt::countdown(d, now)?;
    let at = crate::fmt::clock(d, twelve);
    let submits = matches!(v.kind.as_str(), "submit" | "final_pick");
    Some(if v.auto_apply {
        if cd == "due" {
            ("Overdue: applies when the loop runs".to_string(), format!("Was due at {at}: it applies the next time the loop runs, unless you veto it first"))
        } else {
            (format!("Applies in {cd}"), format!("Applies by itself at {at} unless you veto it"))
        }
    } else if submits {
        (
            if cd == "due" { "Deadline passed · nothing was submitted".to_string() } else { format!("Deadline in {cd} · nothing is submitted unless you approve") },
            format!("Deadline at {at}. Nothing is submitted unless you approve; unanswered, the gate closes at the deadline and Kaggle picks by its own rule."),
        )
    } else {
        (
            if cd == "due" { "Deadline passed".to_string() } else { format!("Deadline in {cd}") },
            format!("Deadline at {at}. Nothing happens unless you decide."),
        )
    })
}

/// A decision waiting out its undo window: "Approved: undo for 42 s", or, when the service
/// holds it until the loop picks it up (deferred), "Approved: happens in 42 s unless you undo".
pub fn pending_text(decision: &str, deferred: bool, secs: i64) -> String {
    let word = if decision == "approve" { "Approved" } else { "Rejected" };
    if deferred {
        format!("{word}: happens in {secs} s unless you undo")
    } else {
        format!("{word}: undo for {secs} s")
    }
}

/// Fraction of a veto window left (1 → 0), for the countdown ring. The window starts when the
/// gate opened.
pub fn window_left(opened: &str, due: &str, now: chrono::DateTime<chrono::Utc>) -> Option<f32> {
    let a = crate::fmt::parse_ts(opened)?;
    let b = crate::fmt::parse_ts(due)?;
    let total = (b - a).num_seconds().max(1) as f32;
    let left = (b - now).num_seconds() as f32;
    Some((left / total).clamp(0.0, 1.0))
}

/// The inbox order: held decisions first (they are about to happen), then by due time, then
/// newest. Mirrors what J/K walk through.
pub fn inbox_order(gates: &[p::GateView]) -> Vec<&p::GateView> {
    let mut v: Vec<&p::GateView> = gates.iter().filter(|g| g.status == "open").collect();
    v.sort_by(|a, b| b.pending.is_some().cmp(&a.pending.is_some()).then(a.due.is_none().cmp(&b.due.is_none())).then(a.due.cmp(&b.due)).then(b.ts.cmp(&a.ts)));
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn g(kind: &str, data: Value) -> p::GateView {
        p::GateView { slug: "t".into(), id: "g9".into(), kind: kind.into(), status: "open".into(), ts: "2026-11-29T00:00:00Z".into(), summary: "sum".into(), data, irreversible: kind == "submit" || kind == "final_pick", due: None, decided_via: None, pending: None, rev: "r".into() }
    }

    #[test]
    fn notebook_inputs_card() {
        let v = gate_vm(&g("notebook_inputs", json!({"notebook": "bob/casmi-top", "inputs": [{"ref": "x/pool", "kind": "dataset", "kind_word": "dataset"}, {"ref": "y/out", "kind": "kernel", "kind_word": "notebook output"}], "holdout": false})));
        assert_eq!((v.head.as_str(), v.approve, v.reject), ("Notebook inputs", "Allow", "Run without"));
        assert_eq!(v.question, "Allow these public inputs for this competition?");
        assert!(v.recap[0].contains("bob/casmi-top") && v.recap[0].contains("2 public inputs"), "{:?}", v.recap);
        assert_eq!(v.evidence, ["x/pool · dataset", "y/out · notebook output"]);
        assert!(!v.recap.iter().any(|r| r.contains("labels")));
    }

    #[test]
    fn kinds() {
        let v = gate_vm(&g("final_pick", json!({"picks": ["e0004", "e0009"], "info": [{"exp": "e0004", "holdout": 0.84, "lb_sanity": 0.79}], "rule": "best holdout"})));
        assert_eq!((v.approve, v.picks.len()), ("Approve", 2));
        assert_eq!(v.question, "Submit these as your final picks?");
        assert_eq!(v.picks[0].lb, Some(0.79));
        assert_eq!(v.picks[1].holdout, None);
        assert!(v.irreversible);
        let v = gate_vm(&g("plan_diff", json!({"diff": {"proposed": {"bet": "WCG"}, "rationale": "gap", "expected_gain": "+0.05", "evidence": ["e0001 cv", "e0003 lb"]}})));
        assert_eq!((v.approve, v.reject), ("Apply now", "Veto"));
        assert_eq!(v.evidence.len(), 2);
        assert!(v.recap[0].contains("WCG"));
        let v = gate_vm(&g("cv_change", json!({"from": {"scheme": "stratified"}, "to": {"scheme": "time"}, "by": "auditor", "why": "transfer break"})));
        assert!(v.never_auto && v.recap[0].contains("stratified → time"));
        for k in ["kickoff", "direction_drift", "research_licence", "priors_diff", "submit", "mission", "audit_review", "colab_run", "local_only_drift", "whatever"] {
            let v = gate_vm(&g(k, json!({})));
            assert!(!v.recap.is_empty(), "{k}");
        }
    }

    #[test]
    fn colab_drift_and_acknowledgements() {
        let v = gate_vm(&g("colab_run", json!({"exp": "e0007", "machine": "A100", "hours": 2.0, "cu": 26.0, "why": "GPU-bound"})));
        assert_eq!((v.head.as_str(), v.approve, v.reject), ("Colab run", "Run on Colab", "Not on Colab"));
        assert!(v.recap[0].contains("e0007") && v.recap[0].contains("A100") && v.recap[0].contains("26.0 compute units"), "{:?}", v.recap);
        assert_eq!(v.exps, vec!["e0007"]);
        let v = gate_vm(&g("local_only_drift", json!({"task": "t1", "shas": ["a", "b"]})));
        assert!(v.recap[0].contains("2 banked artifacts"), "{:?}", v.recap);
        for k in ["direction_drift", "audit_review", "local_only_drift"] {
            let v = gate_vm(&g(k, json!({})));
            assert!(acknowledgement(k));
            assert_eq!((v.approve, v.reject), ("Acknowledge", ""), "{k}: one button, no reject promise");
            assert!(!v.recap.iter().any(|r| r.contains("Reject")), "{k}");
        }
        assert!(!acknowledgement("submit") && !acknowledgement("colab_run"));
    }

    #[test]
    fn scores_follow_precision_and_late_picks_block() {
        let v = gate_vm_prec(&g("submit", json!({"exp": "e1", "holdout": 0.8312345})), "3");
        assert!(v.recap[0].contains("holdout 0.831)"), "{}", v.recap[0]);
        let now = crate::fmt::parse_ts("2026-11-29T00:00:00Z").unwrap();
        let mut f = g("final_pick", json!({"picks": ["e1"]}));
        assert!(approve_blocked(&gate_vm(&f), now).is_none(), "no deadline");
        f.due = Some("2026-11-30T00:00:00Z".into());
        assert!(approve_blocked(&gate_vm(&f), now).is_none());
        f.due = Some("2026-11-28T00:00:00Z".into());
        assert!(approve_blocked(&gate_vm(&f), now).is_some());
        let mut c = g("cv_change", json!({}));
        c.due = Some("2026-11-28T00:00:00Z".into());
        assert!(approve_blocked(&gate_vm(&c), now).is_none(), "only final picks");
        let mut h = g("submit", json!({}));
        h.pending = Some(p::PendingUndo { token: "u-1".into(), until: "x".into(), decision: "approve".into(), deferred: true });
        assert_eq!(gate_vm(&h).undo_token, "u-1");
    }

    #[test]
    fn final_picks_never_decide_themselves() {
        let now = crate::fmt::parse_ts("2026-11-29T00:00:00Z").unwrap();
        let mut f = g("final_pick", json!({"picks": ["e0004", "e0006"]}));
        f.due = Some("2026-12-01T19:00:00Z".into());
        let v = gate_vm(&f);
        assert!(!v.auto_apply);
        let (line, tip) = due_line(&v, now, false).unwrap();
        assert!(line.starts_with("Deadline in ") && line.contains("nothing is submitted unless you approve"), "{line}");
        for bad in ["itself", "Applies", "Decides"] {
            assert!(!line.contains(bad) && !tip.contains(bad), "{line} / {tip}");
        }
        let mut pd = g("plan_diff", json!({}));
        pd.due = Some("2026-11-29T03:11:00Z".into());
        let v = gate_vm(&pd);
        assert!(v.auto_apply);
        assert!(due_line(&v, now, false).unwrap().0.starts_with("Applies in "));
        assert!(due_line(&gate_vm(&g("submit", json!({}))), now, false).is_none());
        // Under an hour: minutes and seconds in words.
        pd.due = Some("2026-11-29T00:04:12Z".into());
        assert_eq!(due_line(&gate_vm(&pd), now, false).unwrap().0, "Applies in 4m 12s");
        // Overdue: it waits for the loop.
        pd.due = Some("2026-11-28T23:00:00Z".into());
        assert_eq!(due_line(&gate_vm(&pd), now, false).unwrap().0, "Overdue: applies when the loop runs");
        // Only submitting kinds say "nothing is submitted".
        let mut cv = g("cv_change", json!({}));
        cv.due = Some("2026-11-30T00:00:00Z".into());
        assert_eq!(due_line(&gate_vm(&cv), now, false).unwrap().0, "Deadline in 1d");
    }

    #[test]
    fn plain_wording() {
        assert_eq!(pending_text("approve", false, 42), "Approved: undo for 42 s");
        assert_eq!(pending_text("reject", false, 5), "Rejected: undo for 5 s");
        assert_eq!(pending_text("approve", true, 9), "Approved: happens in 9 s unless you undo");
        let v = gate_vm(&g("priors_diff", json!({"rows": [{"technique": "x"}], "domain": "tabular_ml"})));
        assert!(v.recap[0].starts_with("1 technique row for the tabular ml priors"), "{}", v.recap[0]);
        let v = gate_vm(&g("final_pick", json!({"picks": ["e1"], "refits": {"e1": {"status": "done", "asis_vault": 0.81, "refit_vault": 0.8312345, "recommend": "refit", "why": "w"}}})));
        assert!(v.recap.iter().any(|r| r.contains("refit vault 0.8312 vs as-is 0.8100")), "{:?}", v.recap);
    }

    #[test]
    fn final_pick_refits_and_choices() {
        let mut gv = g("final_pick", json!({"picks": ["e1", "e2", "e3"], "choices": {"e1": "refit"},
            "refits": {"e1": {"status": "done", "asis_vault": 0.81, "refit_vault": 0.83, "recommend": "refit", "why": "refit wins", "p_refit_loses": 0.04},
                       "e2": {"status": "running", "members": {"e2": "queued"}},
                       "e3": {"status": "as-is only", "why": "not tabular"}}}));
        gv.rev = "r7".into();
        let v = gate_vm(&gv);
        let p = |e: &str| v.picks.iter().find(|x| x.exp == e).unwrap().clone();
        assert_eq!(p("e1").choice, "refit");
        assert_eq!(p("e2").choice, "asis", "as-is by default");
        assert!(p("e1").can_refit() && !p("e2").can_refit() && !p("e3").can_refit());
        assert_eq!(p("e1").refit.unwrap().refit_vault, Some(0.83));
        assert!(v.recap.iter().any(|r| r.contains("Nothing is submitted unless you approve")));
        // A gate from before refits existed: no refit, as-is.
        let old = gate_vm(&g("final_pick", json!({"picks": ["e1"]})));
        assert!(old.picks[0].refit.is_none() && old.picks[0].choice == "asis");
    }

    #[test]
    fn order_ring_history() {
        let mut a = g("submit", json!({}));
        a.id = "a".into();
        a.ts = "2026-11-29T01:00:00Z".into();
        let mut b = g("plan_diff", json!({}));
        b.id = "b".into();
        b.due = Some("2026-11-29T05:00:00Z".into());
        let mut c = g("final_pick", json!({}));
        c.id = "c".into();
        c.pending = Some(p::PendingUndo { token: "u".into(), until: "x".into(), decision: "approve".into(), deferred: true });
        let mut d = g("plan_diff", json!({"diff": {"proposed": {"bet": "old bet"}}}));
        d.id = "d".into();
        d.status = "approved".into();
        d.decided_via = Some("via app".into());
        let all = vec![a, b, c, d];
        let ids: Vec<&str> = inbox_order(&all).iter().map(|g| g.id.as_str()).collect();
        assert_eq!(ids, vec!["c", "b", "a"]);
        let now = crate::fmt::parse_ts("2026-11-29T03:00:00Z").unwrap();
        let f = window_left("2026-11-29T01:00:00Z", "2026-11-29T05:00:00Z", now).unwrap();
        assert!((f - 0.5).abs() < 1e-3);
        assert_eq!(window_left("2026-11-29T01:00:00Z", "2026-11-29T02:00:00Z", now), Some(0.0));
    }
}

/// A JSON string value as plain text (anything else as its JSON). Pure.
fn s_val(v: &serde_json::Value) -> String {
    v.as_str().map(String::from).unwrap_or_else(|| v.to_string())
}
