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
        if let Some(idle) = idle_alert(app, c) {
            v.push(Alert { slug: Some(c.slug.clone()), text: format!("{}: idle {}", c.name, crate::fmt::span(idle)), detail: "Active and approved, but nothing has run. Check the limits, the queue and the Activity sheet.".into(), action: open, severe: false });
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
