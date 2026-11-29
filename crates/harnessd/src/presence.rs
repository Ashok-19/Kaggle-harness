//! "Slack only when away" (G47).
//!
//! The app reports focus with `app.presence {focused}` on every change and every 60 s while
//! focused (the older `app.focus` counts too). While the app was focused within the last
//! `AWAY_AFTER` (10 min), non-urgent Slack posts are held here instead of sent. When the window
//! lapses, held posts the user has not seen in the app since (`comp.seen`) go out; seen ones are
//! dropped. Urgent kinds always go at once. With no presence report at all (app closed),
//! everything goes to Slack as before. The `notify.away_only` setting (default on) turns it off.

use crate::slackfmt::{Level, Msg};
use crate::slackout::Item;
use chrono::{DateTime, Duration, Utc};
use std::sync::Mutex;

pub const AWAY_AFTER_MIN: i64 = 10;

#[derive(Default)]
struct State {
    /// Last time the app said it was focused (or lost focus: focus ended then).
    last_focused: Option<DateTime<Utc>>,
    focused: bool,
    /// The `notify.away_only` setting.
    away_only: Option<bool>,
}

static S: Mutex<State> = Mutex::new(State { last_focused: None, focused: false, away_only: None });

fn st() -> std::sync::MutexGuard<'static, State> {
    S.lock().unwrap_or_else(|e| e.into_inner())
}

/// `app.presence` / `app.focus`.
pub fn report(focused: bool) {
    report_at(focused, Utc::now());
}

pub fn report_at(focused: bool, now: DateTime<Utc>) {
    apply_report(&mut st(), focused, now);
}

fn apply_report(s: &mut State, focused: bool, now: DateTime<Utc>) {
    // Losing focus also counts as "the user was here just now".
    if focused || s.focused {
        s.last_focused = Some(now);
    }
    s.focused = focused;
}

pub fn set_away_only(on: bool) {
    st().away_only = Some(on);
}

pub fn away_only() -> bool {
    st().away_only.unwrap_or(true)
}

pub fn last_focused() -> Option<DateTime<Utc>> {
    st().last_focused
}

/// Pure: hold non-urgent posts now?
pub fn holding_at(away_only: bool, last_focused: Option<DateTime<Utc>>, now: DateTime<Utc>) -> bool {
    away_only && last_focused.map(|t| now - t < Duration::minutes(AWAY_AFTER_MIN)).unwrap_or(false)
}

pub fn holding() -> bool {
    let s = st();
    holding_at(s.away_only.unwrap_or(true), s.last_focused, Utc::now())
}

/// Urgent messages always go to Slack at once: pings (gates, final picks, deadlines), and
/// failures and stops (kernel or run failures, auth or usage stops, overage). Pure.
pub fn urgent(m: &Msg) -> bool {
    if m.level == Level::Ping {
        return true;
    }
    let h = m.head.to_lowercase();
    const KEYS: &[&str] = &["failed", "failure", "error", "stopped", "overage", "login expired", "usage limit", "deadline", "final pick", "finals", "worker killed", "not entered", "crash"];
    KEYS.iter().any(|k| h.contains(k))
}

/// Held posts to send once the away window lapsed: those whose competition the user hasn't
/// seen in the app since the post was queued. `seen_at(slug)` is the app's `comp.seen` time.
/// Messages without a competition always go. Pure.
pub fn unread(items: Vec<Item>, seen_at: impl Fn(&str) -> Option<DateTime<Utc>>) -> Vec<Item> {
    items
        .into_iter()
        .filter(|it| match it.msg.slug.as_deref() {
            Some(s) => seen_at(s).map(|t| t < it.at).unwrap_or(true),
            None => true,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(slug: Option<&str>, level: Level, head: &str) -> Msg {
        Msg::new(slug, level, head.to_string())
    }

    #[test]
    fn holds_only_while_recently_focused() {
        let t0 = Utc::now();
        assert!(!holding_at(true, None, t0), "no presence report at all: everything goes to Slack");
        assert!(holding_at(true, Some(t0 - Duration::minutes(9)), t0));
        assert!(!holding_at(true, Some(t0 - Duration::minutes(11)), t0), "the away window lapsed");
        assert!(!holding_at(false, Some(t0), t0), "notify.away_only off");
    }

    #[test]
    fn urgent_kinds_always_go() {
        assert!(urgent(&msg(Some("t"), Level::Ping, "final picks need you")));
        assert!(urgent(&msg(Some("t"), Level::Post, "kernel run failed for e0003")));
        assert!(urgent(&msg(None, Level::Post, "STOPPED — extra usage (overage) is being billed")));
        assert!(!urgent(&msg(Some("t"), Level::Post, "new champion e0004 (holdout 0.84)")));
        assert!(!urgent(&msg(Some("t"), Level::Thread, "idle")));
    }

    #[test]
    fn seen_posts_are_dropped_unread_ones_go() {
        let t0 = Utc::now();
        let items = vec![
            Item { at: t0 - Duration::minutes(5), msg: msg(Some("a"), Level::Post, "a1") },
            Item { at: t0 - Duration::minutes(5), msg: msg(Some("b"), Level::Post, "b1") },
            Item { at: t0 - Duration::minutes(1), msg: msg(Some("a"), Level::Post, "a2") },
            Item { at: t0, msg: msg(None, Level::Post, "service") },
        ];
        // The user looked at `a` 3 min ago (after a1, before a2) and never at `b`.
        let seen = |s: &str| (s == "a").then(|| t0 - Duration::minutes(3));
        let heads: Vec<String> = unread(items, seen).into_iter().map(|i| i.msg.head).collect();
        assert_eq!(heads, vec!["b1", "a2", "service"]);
    }

    #[test]
    fn losing_focus_starts_the_window() {
        let t0 = Utc::now();
        let mut s = State::default();
        apply_report(&mut s, true, t0 - Duration::minutes(30));
        apply_report(&mut s, false, t0 - Duration::minutes(2));
        assert!(holding_at(true, s.last_focused, t0));
        apply_report(&mut s, false, t0 - Duration::minutes(1));
        assert_eq!(s.last_focused, Some(t0 - Duration::minutes(2)), "an unfocused app reports no presence");
    }
}
