//! Why a competition waits, in plain words, and what (if anything) the user must do. One place
//! that reads everything the app already has: the pause and its reason, open gates, approval,
//! the service hold, the overage stop, usage pacing, a resource it waits for (occupancy
//! `wanting`), and the loop's last `idle` reason. Used by the competition header, the Actions
//! and ⋯ menus, and the Overview's idle alert. Pure and tested.

use crate::compute::{self, Pace};
use crate::model::Vm;
use chrono::{DateTime, Utc};
use hk_proto as p;

/// An occupancy answer older than this is not trusted for "waiting for a slot".
pub const OCC_FRESH_S: f64 = 120.0;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Waiting {
    /// Why it waits, most important first (one sentence each).
    pub lines: Vec<String>,
    /// The user has to act (a gate, a resume, an approval, a Kaggle step).
    pub you: bool,
    /// The gate waiting for the user: (slug, gate id), to open it.
    pub gate: Option<(String, String)>,
    /// Paused for an expired login: which one ("claude" | "kaggle"; "" when the service did
    /// not say). The action is the login button.
    pub auth: Option<String>,
}

impl Waiting {
    /// One line: the reasons joined.
    pub fn text(&self) -> String {
        self.lines.join(" · ")
    }
}

/// Why a pause happened, as a sentence: (text, the user must act). `which` is the login an
/// auth pause waits for (`CompSummary::auth_which`); the service resumes it by itself once the
/// login works again (serve.rs auth_task).
pub fn pause_text(reason: Option<&str>, which: Option<&str>) -> (String, bool) {
    match reason {
        Some("user") | None => ("Paused by you: nothing new starts until you resume".into(), true),
        Some("auth") => (
            match which {
                Some("kaggle") => "Paused: Kaggle needs you to log in again (Setup › Kaggle); it resumes by itself once the login works".into(),
                Some("claude") => "Paused: Claude needs you to log in again; it resumes by itself once the login works".into(),
                _ => "Paused: a login expired (Claude or Kaggle); log in again and it resumes by itself".into(),
            },
            true,
        ),
        Some("overage") => ("Paused: extra usage was billed on your Claude plan; check your usage, then resume".into(), true),
        Some("adapter_rejected") => ("Paused: you chose to leave the adapter stopped after its drafts failed; resume to let the harness draft it again".into(), true),
        Some("data_kernel_rejected") => ("Paused: you chose to leave the label-isolation data kernel stopped; resume to give it a new round of tries".into(), true),
        Some("loop_error") => ("Paused: you paused it after the same loop error kept coming back; resume to try again".into(), true),
        Some("kernel_private") => ("Paused: a kernel came back public on Kaggle; make it private on kaggle.com, then resume (the next push checks again)".into(), true),
        Some(r) => (format!("Paused: {}", crate::fmt::plain(r)), true),
    }
}

/// "a Claude slot" for "Claude slots".
fn one_of(label: &str) -> String {
    let l = label.trim();
    let single = l.strip_suffix("ions").map(|s| format!("{s}ion")).or_else(|| l.strip_suffix('s').map(String::from)).unwrap_or_else(|| l.to_string());
    let lower = single.to_string();
    let art = if lower.starts_with(['A', 'E', 'I', 'O', 'U', 'a', 'e', 'i', 'o', 'u']) { "an" } else { "a" };
    format!("{art} {lower}")
}

/// Why `slug` waits now, or None when it is working (or closed, archived, broken: those say so
/// elsewhere). `occ` is the last occupancy answer and when it came (unix seconds).
pub fn why_waiting(vm: &Vm, occ: Option<(&p::Occupancy, f64)>, slug: &str, now: DateTime<Utc>) -> Option<Waiting> {
    let c = vm.comp(slug)?;
    if c.meta.archived || c.activity == "closed" || c.activity == "broken" || c.broken.is_some() {
        return None;
    }
    let mut w = Waiting::default();
    // Gates first: they always wait for the user.
    let gates: Vec<&p::GateView> = crate::screens::gates_model::inbox_order(&vm.gates).into_iter().filter(|g| g.slug == slug && g.status == "open").collect();
    if let Some(g) = gates.first() {
        let head = crate::screens::gates_model::gate_vm(g).head;
        let more = if gates.len() > 1 { format!(" (and {} more)", gates.len() - 1) } else { String::new() };
        w.lines.push(format!("Waiting for you: {head}{more}"));
        w.you = true;
        w.gate = Some((g.slug.clone(), g.id.clone()));
    }
    if c.activity == "paused" {
        let (t, _) = pause_text(c.pause_reason.as_deref(), c.auth_which.as_deref());
        w.lines.push(t);
        if c.pause_reason.as_deref() == Some("auth") {
            w.auth = Some(c.auth_which.clone().unwrap_or_default());
        }
        w.you = true;
        return Some(w);
    }
    if c.activity == "not_approved" || !c.approved {
        w.lines.push("Waiting for your approval to start (kickoff)".into());
        w.you = true;
        return Some(w);
    }
    if vm.service.held {
        w.lines.push("The service is on hold: nothing is dispatched until you release it (service menu › Start dispatching)".into());
        w.you = true;
    }
    if vm.usage.as_ref().is_some_and(|u| u.overage_stop.is_some()) {
        w.lines.push("Stopped: extra usage was billed on your Claude plan; clear the stop in Compute › Usage".into());
        w.you = true;
    }
    // `running` only says the loop is up; a loop held by pacing or a slot is up too. Only a live
    // run (a worker, a kernel) counts as working.
    let live = vm.activity.get(slug).is_some_and(|a| a.live);
    if live {
        return (!w.lines.is_empty()).then_some(w);
    }
    if let Some(u) = &vm.usage {
        if let Pace::Wait { secs, why } = compute::pace(u, now) {
            w.lines.push(format!("Waiting for Claude usage, about {}: {why}", crate::fmt::span(secs)));
        }
    }
    if let Some((o, at)) = occ {
        if now.timestamp() as f64 - at <= OCC_FRESH_S {
            for r in o.resources.iter().filter(|r| r.wanting.iter().any(|s| s == slug)) {
                w.lines.push(format!("Waiting for {}: all {} are in use", one_of(&r.label), r.cap));
            }
        }
    }
    if let Some(why) = vm.idle.get(slug) {
        // The pacing line above already says it with numbers.
        if !(why.starts_with("usage pacing") && w.lines.iter().any(|l| l.starts_with("Waiting for Claude usage"))) {
            let you = why.starts_with("not entered on Kaggle");
            w.you |= you;
            w.lines.push(crate::fmt::cap(why));
        }
    }
    (!w.lines.is_empty()).then_some(w)
}

/// Held by Claude usage limits rather than working: no live run, and the overage stop, usage
/// pacing, or the loop's own idle reason says usage. The sidebar's limits dot.
pub fn limit_waiting(vm: &Vm, slug: &str, now: DateTime<Utc>) -> bool {
    if vm.activity.get(slug).is_some_and(|a| a.live) {
        return false;
    }
    let usage = vm.usage.as_ref().is_some_and(|u| u.overage_stop.is_some() || matches!(compute::pace(u, now), Pace::Wait { .. }));
    usage || vm.idle.get(slug).is_some_and(|w| w.starts_with("usage pacing"))
}

/// [`why_waiting`] with what the app has (the last occupancy answer, if any).
pub fn for_app(app: &crate::app::App, slug: &str) -> Option<Waiting> {
    let occ = (app.r.occ.read_at > 0.0).then_some((&app.r.occ.last, app.r.occ.read_at));
    why_waiting(&app.vm, occ, slug, app.now)
}

/// The one action for a wait, if the user has one: (button word, message).
pub fn action(w: &Waiting, slug: &str, paused_by_user: bool) -> Option<(&'static str, crate::app::Msg)> {
    use crate::app::Msg;
    if let Some((s, id)) = &w.gate {
        return Some(("Open the gate", crate::screens::g(crate::screens::GMsg::Review(s.clone(), id.clone()))));
    }
    if paused_by_user {
        return Some(("Resume", Msg::Pause(slug.to_string(), false)));
    }
    match w.auth.as_deref() {
        Some("kaggle") => Some(("Kaggle setup", Msg::Nav(crate::app::Route::Setup))),
        Some("claude") => Some(("Log in to Claude", Msg::ClaudeLogin)),
        Some(_) => Some(("Open setup", Msg::Nav(crate::app::Route::Setup))),
        None => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Activity;

    fn vm() -> Vm {
        let mut vm = Vm::default();
        vm.comps = vec![p::CompSummary { slug: "t".into(), name: "Titanic".into(), activity: "active".into(), approved: true, ..Default::default() }];
        vm
    }

    fn now() -> DateTime<Utc> {
        crate::fmt::parse_ts("2026-11-29T00:00:00Z").unwrap()
    }

    #[test]
    fn working_is_not_waiting() {
        let mut v = vm();
        assert_eq!(why_waiting(&v, None, "t", now()), None);
        v.activity.insert("t".into(), Activity { text: "x".into(), ts: String::new(), live: true });
        v.idle.insert("t".into(), "no ideas queued".into());
        assert_eq!(why_waiting(&v, None, "t", now()), None, "a live run is not waiting");
        assert_eq!(why_waiting(&v, None, "nope", now()), None);
        // The loop is up but held: that is waiting, not working.
        let mut v = vm();
        v.comps.iter_mut().for_each(|c| c.running = true);
        v.idle.insert("t".into(), "usage pacing: seven-day usage 80% reached the harness's share 80%".into());
        assert!(why_waiting(&v, None, "t", now()).is_some(), "a held loop says why");
    }

    #[test]
    fn idle_reason_and_slot() {
        let mut v = vm();
        v.idle.insert("t".into(), "no ideas queued; the strategist adds more on its next turn".into());
        let occ = p::Occupancy { resources: vec![p::OccResource { kind: "claude".into(), label: "Claude slots".into(), cap: 3, wanting: vec!["t".into()], ..Default::default() }, p::OccResource { kind: "kaggle_gpu".into(), label: "Kaggle GPU sessions".into(), cap: 2, wanting: vec!["other".into()], ..Default::default() }], ..Default::default() };
        let w = why_waiting(&v, Some((&occ, now().timestamp() as f64 - 10.0)), "t", now()).unwrap();
        assert_eq!(w.lines, vec!["Waiting for a Claude slot: all 3 are in use".to_string(), "No ideas queued; the strategist adds more on its next turn".to_string()]);
        assert!(!w.you && w.gate.is_none());
        // An old occupancy answer is not used.
        let w = why_waiting(&v, Some((&occ, now().timestamp() as f64 - 600.0)), "t", now()).unwrap();
        assert_eq!(w.lines.len(), 1);
        assert_eq!(one_of("Kaggle GPU sessions"), "a Kaggle GPU session");
        assert_eq!(one_of("Colab VMs"), "a Colab VM");
    }

    #[test]
    fn gates_and_pauses_need_you() {
        let mut v = vm();
        v.gates = vec![p::GateView { slug: "t".into(), id: "g1".into(), kind: "submit".into(), status: "open".into(), ..Default::default() }];
        v.comps[0].activity = "paused".into();
        v.comps[0].pause_reason = Some("auth".into());
        let w = why_waiting(&v, None, "t", now()).unwrap();
        assert!(w.you);
        assert_eq!(w.gate, Some(("t".into(), "g1".into())));
        assert_eq!(w.lines[0], "Waiting for you: LB probe");
        assert!(w.lines[1].starts_with("Paused: a login expired"), "{}", w.lines[1]);
        assert_eq!(w.auth.as_deref(), Some(""));
        assert_eq!(pause_text(Some("user"), None).0, "Paused by you: nothing new starts until you resume");
        assert!(pause_text(Some("overage"), None).0.contains("extra usage"));
        assert_eq!(pause_text(Some("disk_full"), None).0, "Paused: disk full");
        assert!(pause_text(Some("adapter_rejected"), None).0.contains("resume to let the harness draft it again"));
        assert!(pause_text(Some("loop_error"), None).0.contains("resume"));
    }

    #[test]
    fn auth_pause_names_the_login() {
        let mut v = vm();
        v.comps[0].activity = "paused".into();
        v.comps[0].pause_reason = Some("auth".into());
        for (which, head, button) in [("claude", "Paused: Claude needs you to log in again", "Log in to Claude"), ("kaggle", "Paused: Kaggle needs you to log in again", "Kaggle setup")] {
            v.comps[0].auth_which = Some(which.into());
            let w = why_waiting(&v, None, "t", now()).unwrap();
            assert!(w.lines[0].starts_with(head), "{}", w.lines[0]);
            assert!(w.lines[0].contains("resumes by itself"));
            assert!(!w.lines[0].contains('`'), "no CLI instructions: {}", w.lines[0]);
            assert_eq!(action(&w, "t", false).map(|a| a.0), Some(button));
        }
        // A user pause is not a login pause.
        v.comps[0].pause_reason = Some("user".into());
        let w = why_waiting(&v, None, "t", now()).unwrap();
        assert!(w.auth.is_none());
        assert_eq!(action(&w, "t", true).map(|a| a.0), Some("Resume"));
    }

    #[test]
    fn limits_dot_follows_the_wait() {
        let mut v = vm();
        assert!(!limit_waiting(&v, "t", now()));
        v.idle.insert("t".into(), "usage pacing: seven-day usage 80% reached the harness's share 80%".into());
        assert!(limit_waiting(&v, "t", now()));
        assert_eq!(v.dot_at(&v.comps[0].clone(), now()), crate::model::Dot::LimitPaused);
        v.activity.insert("t".into(), Activity { text: "x".into(), ts: String::new(), live: true });
        assert!(!limit_waiting(&v, "t", now()), "a live run is working");
    }

    #[test]
    fn pacing_and_not_entered() {
        let mut v = vm();
        let n = now();
        v.usage = Some(p::UsageView { cfg: p::UsageCfg { seven_day_share: 0.5, five_hour_cap: 0.9, floor: 0.0, windows: vec![] }, reading: Some(p::UsageReading { five_hour: Some(0.95), resets_at: Some(n.timestamp() + 1800), ..Default::default() }), ..Default::default() });
        v.idle.insert("t".into(), "usage pacing: x".into());
        let w = why_waiting(&v, None, "t", n).unwrap();
        assert_eq!(w.lines.len(), 1, "{:?}", w.lines);
        assert!(w.lines[0].starts_with("Waiting for Claude usage, about 30m: Claude's 5-hour use (95%)"), "{}", w.lines[0]);
        v.usage = None;
        v.idle.insert("t".into(), "not entered on Kaggle: join the competition and accept its rules on kaggle.com".into());
        let w = why_waiting(&v, None, "t", n).unwrap();
        assert!(w.you);
        assert!(w.text().starts_with("Not entered on Kaggle"));
    }
}
