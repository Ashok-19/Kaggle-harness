//! What "Needs you" counts besides gates (docs/ui-ia-plan.md §R.2 #5): the service down or on
//! another version, a competition idle for hours, repeated failures, the Kaggle GPU quota used
//! up, the overage stop, kickoffs waiting on you. All from data the app already has (no
//! protocol change), so the sidebar badge, the Overview strip and Needs you agree.

use crate::app::{App, Msg, Route};
use crate::model::ServiceState;
use hk_proto as p;

/// A competition that should be running but has done nothing for this long is an alert.
pub const IDLE_ALERT_H: i64 = 6;
/// This many errors in 24 h is "repeated failures" (the summary has no per-kernel count).
pub const ERRORS_ALERT: u32 = 3;

#[derive(Clone, Debug)]
pub struct Alert {
    /// The competition it is about (None: the service or the account).
    pub slug: Option<String>,
    pub text: String,
    pub detail: String,
    /// The one action: (button word, message).
    pub action: Option<(&'static str, Msg)>,
    /// Red (broken, failed) rather than warning.
    pub severe: bool,
}

/// Seconds since the competition last did anything (its activity line), if known.
pub fn idle_secs(app: &App, slug: &str) -> Option<i64> {
    let a = app.vm.activity.get(slug)?;
    if a.live {
        return Some(0);
    }
    crate::fmt::secs_until(&a.ts, app.now).map(|s| -s)
}

/// It should be working: approved, active (not paused, closed or archived), not running.
fn should_run(c: &p::CompSummary) -> bool {
    c.approved && c.activity == "active" && !c.running && !c.meta.archived
}

pub fn idle_alert(app: &App, c: &p::CompSummary) -> Option<i64> {
    if !should_run(c) || app.vm.activity.get(&c.slug).is_some_and(|a| a.live) {
        return None;
    }
    idle_secs(app, &c.slug).filter(|s| *s > IDLE_ALERT_H * 3600)
}

pub fn alerts(app: &App) -> Vec<Alert> {
    let mut v = vec![];
    let s = &app.vm.service;
    match s.state {
        ServiceState::Failed => v.push(Alert { slug: None, text: "The service failed".into(), detail: if s.detail.is_empty() { "Nothing runs until it is restarted.".into() } else { s.detail.clone() }, action: Some(("Show logs", Msg::ShowLogs)), severe: true }),
        ServiceState::VersionMismatch => v.push(Alert { slug: None, text: "The service runs another version".into(), detail: "Read-only until it is upgraded.".into(), action: (!s.custom_socket).then_some(("Upgrade", Msg::Service(crate::service::Action::Upgrade))), severe: true }),
        _ => {}
    }
    for c in app.vm.comps.iter().filter(|c| !c.meta.archived) {
        let open = Some(("Open", Msg::Nav(Route::Comp(c.slug.clone()))));
        if let Some(b) = &c.broken {
            v.push(Alert { slug: Some(c.slug.clone()), text: format!("{}: broken", c.name), detail: b.clone(), action: open.clone(), severe: true });
        } else if c.errors_24h >= ERRORS_ALERT {
            v.push(Alert { slug: Some(c.slug.clone()), text: format!("{}: {} errors in 24 h", c.name, c.errors_24h), detail: "Repeated failures: the event log and the jobs say which.".into(), action: open.clone(), severe: false });
        }
        if let Some(a) = loop_alert(app.vm.status.as_ref(), c) {
            v.push(Alert { action: open.clone(), ..a });
        }
        if let Some(idle) = idle_alert(app, c) {
            // Why it waits, when the app knows; the gate to open when one waits for you.
            let w = crate::waiting::for_app(app, &c.slug);
            let detail = w.as_ref().map(|w| w.text()).unwrap_or_else(|| "Active and approved, but nothing has run and the loop gave no reason. Check the limits, the queue and the Activity sheet.".into());
            let action = w.as_ref().and_then(|w| crate::waiting::action(w, &c.slug, false)).or(open);
            v.push(Alert { slug: Some(c.slug.clone()), text: format!("{}: idle {}", c.name, crate::fmt::span(idle)), detail, action, severe: false });
        }
    }
    if let Some(q) = &app.vm.quota {
        if let (Some(used), Some(total)) = crate::ui::ledger_view::quota_hours(&q.quota) {
            if total > 0.0 && used >= total {
                v.push(Alert { slug: None, text: "Kaggle GPU quota used up this week".into(), detail: format!("{used:.1} of {total:.0} h: GPU jobs wait for the weekly reset."), action: None, severe: false });
            }
        }
    }
    v
}

/// The competition's loop is failing (`error`) or waiting out a restart after a crash
/// (`backoff`): its last error, and when it retries.
pub fn loop_alert(status: Option<&p::ServiceStatus>, c: &p::CompSummary) -> Option<Alert> {
    let l = status?.loops.iter().find(|l| l.slug == c.slug && matches!(l.state.as_str(), "error" | "backoff"))?;
    let what = if l.state == "error" { "the loop is failing" } else { "the loop crashed and waits to restart" };
    let mut detail = l.last_error.as_deref().map(crate::fmt::first_line).filter(|e| !e.trim().is_empty()).unwrap_or_else(|| "No error text was recorded.".into());
    if let Some(s) = l.restart_in_s {
        detail = format!("{detail} · retries in {}", crate::fmt::span(s as i64));
    }
    Some(Alert { slug: Some(c.slug.clone()), text: format!("{}: {what}", c.name), detail, action: None, severe: true })
}

/// What a kickoff waiting on you needs, as one instruction (from `waiting_for`).
pub fn kickoff_todo(k: &p::KickoffSummary) -> String {
    match k.waiting_for.as_deref() {
        Some("answers") => match k.open_questions {
            0 => "Answer the interview questions, then continue".into(),
            n => format!("Answer {} in the interview, then continue", crate::ui::plural(n as usize, "question", "questions")),
        },
        Some("entry") => "Join the competition on kaggle.com and accept its rules, then continue here".into(),
        Some("approval") => "Review the kickoff draft and approve it to start the loop".into(),
        Some("error") => match k.error.as_deref().filter(|e| !e.trim().is_empty()) {
            Some(e) => format!("The kickoff stopped: {}. Open it to retry", crate::fmt::first_line(e)),
            None => "The kickoff stopped on an error. Open it to retry".into(),
        },
        Some(other) => format!("Waiting for you: {}", crate::fmt::plain(other)),
        None => format!("Waiting for you at the {} step", crate::fmt::plain(&k.stage)),
    }
}

/// Kickoffs waiting on you (interview, entry, approval).
pub fn kickoffs_waiting(app: &App) -> Vec<&p::KickoffSummary> {
    app.vm.kickoffs.iter().filter(|k| k.waiting_on_user).collect()
}

/// The open gates, in the inbox order, for one competition or all.
pub fn gates<'a>(app: &'a App, filter: Option<&str>) -> Vec<&'a p::GateView> {
    super::gates_model::inbox_order(&app.vm.gates).into_iter().filter(|g| filter.is_none_or(|f| g.slug == f)).collect()
}

/// The sidebar badge: every decision, alert and waiting kickoff, and the overage stop.
pub fn count(app: &App) -> usize {
    let overage = app.vm.usage.as_ref().is_some_and(|u| u.overage_stop.is_some()) as usize;
    app.vm.total_open_gates() + alerts(app).len() + kickoffs_waiting(app).len() + overage
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failing_loops_are_alerts() {
        let c = p::CompSummary { slug: "t".into(), name: "Titanic".into(), ..Default::default() };
        let mut st = p::ServiceStatus { loops: vec![p::LoopStatus { slug: "t".into(), state: "running".into(), ..Default::default() }], ..Default::default() };
        assert!(loop_alert(Some(&st), &c).is_none());
        st.loops[0].state = "backoff".into();
        st.loops[0].last_error = Some("kaggle push: 500\ntrace".into());
        st.loops[0].restart_in_s = Some(120);
        let a = loop_alert(Some(&st), &c).unwrap();
        assert!(a.severe && a.text.contains("crashed"));
        assert_eq!(a.detail, "kaggle push: 500 · retries in 2m");
        st.loops[0].state = "error".into();
        st.loops[0].last_error = None;
        st.loops[0].restart_in_s = None;
        assert_eq!(loop_alert(Some(&st), &c).unwrap().detail, "No error text was recorded.");
        assert!(loop_alert(None, &c).is_none());
    }

    #[test]
    fn kickoff_todo_says_what_to_do() {
        let mut k = p::KickoffSummary { slug: "t".into(), stage: "interview".into(), waiting_on_user: true, ..Default::default() };
        assert_eq!(kickoff_todo(&k), "Waiting for you at the interview step");
        k.waiting_for = Some("answers".into());
        k.open_questions = 2;
        assert_eq!(kickoff_todo(&k), "Answer 2 questions in the interview, then continue");
        k.waiting_for = Some("entry".into());
        assert!(kickoff_todo(&k).starts_with("Join the competition on kaggle.com"));
        k.waiting_for = Some("error".into());
        k.error = Some("kaggle: 403 forbidden\ntrace".into());
        assert_eq!(kickoff_todo(&k), "The kickoff stopped: kaggle: 403 forbidden. Open it to retry");
    }
}
