//! Formatting: relative times, countdowns, deadline chips, scores.

use chrono::{DateTime, Utc};

pub fn parse_ts(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s).ok().map(|t| t.with_timezone(&Utc))
}

/// "12s", "4m", "3h", "2d" ago.
pub fn ago(ts: &str, now: DateTime<Utc>) -> String {
    match parse_ts(ts) {
        None => String::new(),
        Some(t) => {
            let s = (now - t).num_seconds().max(0);
            if s < 5 {
                return "just now".into();
            }
            format!("{} ago", span(s))
        }
    }
}

/// A duration in seconds, at most two units: "45s", "12m", "3h 11m", "2d 4h".
pub fn span(s: i64) -> String {
    let s = s.max(0);
    if s < 60 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{}m", s / 60)
    } else if s < 86400 {
        let m = (s % 3600) / 60;
        if m == 0 { format!("{}h", s / 3600) } else { format!("{}h {m}m", s / 3600) }
    } else {
        let h = (s % 86400) / 3600;
        if h == 0 { format!("{}d", s / 86400) } else { format!("{}d {h}h", s / 86400) }
    }
}

/// A live timer: "45s", "1m 1s", "12m 4s", then two units as `span`.
pub fn timer(s: i64) -> String {
    let s = s.max(0);
    if (60..3600).contains(&s) {
        format!("{}m {}s", s / 60, s % 60)
    } else {
        span(s)
    }
}

/// A date for lists: relative under 24 h ("3h ago"), "Sat 14:57" within 7 days, "28 Nov 15:22"
/// after that. Local time (UTC goes in tooltips: [`utc`]).
pub fn when(ts: &str, now: DateTime<Utc>, twelve: bool) -> String {
    let Some(t) = parse_ts(ts) else { return String::new() };
    let age = (now - t).num_seconds();
    if (0..5).contains(&age) {
        return "just now".into();
    }
    if (0..86400).contains(&age) {
        return format!("{} ago", span(age));
    }
    let l = t.with_timezone(&chrono::Local);
    let hm = if twelve { "%-I:%M %P" } else { "%H:%M" };
    if (0..7 * 86400).contains(&age) {
        l.format(&format!("%a {hm}")).to_string()
    } else {
        l.format(&format!("%-d %b {hm}")).to_string()
    }
}

/// The UTC time for a tooltip: "2026-11-28 15:22 UTC".
pub fn utc(ts: &str) -> String {
    parse_ts(ts).map(|t| t.format("%Y-%m-%d %H:%M UTC").to_string()).unwrap_or_default()
}

/// At most `n` characters of `s`, with "…" when cut.
pub fn clip(s: &str, n: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= n {
        return s.to_string();
    }
    let mut out: String = s.chars().take(n.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Sentence case for an internal word: "plan_diff" → "Plan diff", "explore" → "Explore".
pub fn cap(s: &str) -> String {
    let s = s.replace('_', " ");
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

/// An internal word in plain text: "plan_diff" → "plan diff".
pub fn plain(s: &str) -> String {
    s.trim().replace('_', " ")
}

/// The first cause of an error text, on one line: the first line of an `anyhow` `{:#}` chain
/// ("reading x: permission denied (os error 13)" keeps both parts only when short), at most
/// 160 characters.
pub fn first_line(s: &str) -> String {
    let line = s.trim().lines().next().unwrap_or("").trim();
    // `{:#}` joins causes with ": "; keep the outermost context and its direct cause.
    let parts: Vec<&str> = line.split(": ").collect();
    let short = if parts.len() > 2 && line.chars().count() > 100 { format!("{}: {}", parts[0], parts[1]) } else { line.to_string() };
    clip(&short, 160)
}

/// A service error for a toast or an inline line: known codes and texts in the app's words,
/// anything else clipped to its first cause ([`first_line`]).
pub fn service_error(code: i64, msg: &str) -> String {
    use hk_proto::codes;
    let m = msg.to_lowercase();
    let first = first_line(msg);
    if m.contains("connection refused") || m.contains("broken pipe") || m.contains("not connected") || m.contains("no such file or directory (os error 2)") && m.contains("sock") {
        return "Not connected to the service. Start it from the service menu, then try again.".into();
    }
    if m.contains("timed out") || m.contains("timeout") {
        return "The service did not answer in time. It may be busy: try again in a moment.".into();
    }
    match code {
        codes::REFUSED => "The service refused this app (it runs as another user, or this is a worker sandbox).".into(),
        codes::METHOD_NOT_FOUND => "The service does not know this request: it is an older build. Upgrade it from the service menu.".into(),
        codes::PROTO_MISMATCH => "The service speaks another protocol version. Upgrade it from the service menu.".into(),
        codes::INVALID_PARAMS => format!("The service did not accept the request: {first}"),
        codes::NOT_FOUND => format!("Not found: {first}"),
        codes::BUSY => format!("Already running: {first}"),
        codes::NOT_ALLOWED if first.is_empty() => "Not allowed right now (the service is on hold, the mock server, or an archived competition).".into(),
        _ if first.is_empty() => "Failed (the service gave no reason).".into(),
        _ => first,
    }
}

/// A signed number with a real minus (U+2212) and an explicit "+"; "±0" for zero.
pub fn signed(v: f64, p: usize) -> String {
    let s = format!("{:.p$}", v.abs());
    if s.trim_start_matches(['0', '.']).is_empty() {
        "±0".into()
    } else if v < 0.0 {
        format!("\u{2212}{s}")
    } else {
        format!("+{s}")
    }
}

/// A countdown to `due`: "4m 12s" under an hour (ticks each second), "2h 5m" after.
pub fn countdown(due: &str, now: DateTime<Utc>) -> Option<String> {
    let t = parse_ts(due)?;
    let s = (t - now).num_seconds();
    if s <= 0 {
        return Some("due".into());
    }
    Some(timer(s))
}

/// Seconds until `due` (negative: past).
pub fn secs_until(due: &str, now: DateTime<Utc>) -> Option<i64> {
    parse_ts(due).map(|t| (t - now).num_seconds())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChipTone {
    Normal,
    Amber,
    Red,
    Past,
}

/// The deadline chip: amber at 7 days, red at 48 h (app-polish.md "Competitions").
pub fn deadline_chip(deadline: &str, now: DateTime<Utc>) -> Option<(String, ChipTone)> {
    let s = secs_until(deadline, now)?;
    if s <= 0 {
        return Some(("ended".into(), ChipTone::Past));
    }
    let tone = if s <= 48 * 3600 {
        ChipTone::Red
    } else if s <= 7 * 86400 {
        ChipTone::Amber
    } else {
        ChipTone::Normal
    };
    let label = if s < 86400 { format!("{}h", (s + 3599) / 3600) } else { format!("{}d", s / 86400) };
    Some((label, tone))
}

/// A score at `precision` digits ("auto" → 4, or 5 for values under 0.1).
pub fn score(v: f64, precision: &str) -> String {
    let p: usize = precision.parse().unwrap_or(if v.abs() < 0.1 && v != 0.0 { 5 } else { 4 });
    format!("{v:.p$}")
}

/// The change against the champion, signed ("+0.0041", "−0.0012", "±0"), at the champion's
/// precision so it lines up with the scores.
pub fn delta(v: f64, champion: f64, precision: &str) -> String {
    let p = if precision == "auto" { if champion.abs() < 0.1 && champion != 0.0 { 5 } else { 4 } } else { precision.parse().unwrap_or(4) };
    signed(v - champion, p)
}

/// Whether `v` beats `champion` in the metric's direction (None: equal).
pub fn better(v: f64, champion: f64, direction: &str) -> Option<bool> {
    let d = v - champion;
    if d == 0.0 {
        None
    } else {
        Some(if direction == "min" { d < 0.0 } else { d > 0.0 })
    }
}

/// Local clock time "14:02" (or "2:02 pm").
/// 58333 → "58.3k", 1_200_000 → "1.2M".
pub fn kilo(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1000..=999_999 => format!("{:.1}k", n as f64 / 1e3),
        _ => format!("{:.1}M", n as f64 / 1e6),
    }
}

pub fn clock(ts: &str, twelve: bool) -> String {
    let Some(t) = parse_ts(ts) else { return String::new() };
    let l = t.with_timezone(&chrono::Local);
    if twelve {
        l.format("%-I:%M %P").to_string()
    } else {
        l.format("%H:%M").to_string()
    }
}

/// The next local 08:00 as RFC 3339 ("snooze until morning").
pub fn next_morning(now: DateTime<Utc>) -> String {
    use chrono::{Duration, Local, TimeZone};
    let l = now.with_timezone(&Local);
    let mut day = l.date_naive();
    if l.time() >= chrono::NaiveTime::from_hms_opt(8, 0, 0).unwrap() {
        day += Duration::days(1);
    }
    let at = day.and_hms_opt(8, 0, 0).unwrap();
    let t = Local.from_local_datetime(&at).earliest().map(|t| t.with_timezone(&Utc)).unwrap_or(now + Duration::hours(12));
    t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

// ---------- middle truncation (paths and hashes; numbers never) ----------

fn is_number(s: &str) -> bool {
    let t = s.trim().trim_start_matches(['+', '-', '\u{2212}', '±', '$']).trim_end_matches(['%', 's', 'h']).replace([',', '_'], "");
    !t.is_empty() && t.parse::<f64>().is_ok()
}

/// Cut the middle of `s` to at most `max` characters: "abcdefghij" → "abcd…hij". Numbers
/// are never cut.
pub fn mid(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max || max < 3 || is_number(s) {
        return s.to_string();
    }
    let keep = max - 1;
    let tail = keep / 2;
    let head = keep - tail;
    let c: Vec<char> = s.chars().collect();
    format!("{}…{}", c[..head].iter().collect::<String>(), c[n - tail..].iter().collect::<String>())
}

/// A path cut in the middle at its separators: "crates/hk-ui/src/widget.rs" →
/// "crates/…/widget.rs" (the first component, as many trailing ones as fit). Falls back to
/// [`mid`] when even the first and last components do not fit.
pub fn mid_path(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let parts: Vec<&str> = s.split('/').collect();
    if parts.len() < 3 {
        return mid(s, max);
    }
    let len = |v: &[&str]| v.iter().map(|p| p.chars().count()).sum::<usize>() + v.len();
    let mut tail: Vec<&str> = vec![parts[parts.len() - 1]];
    for p in parts[1..parts.len() - 1].iter().rev() {
        let mut t = vec![*p];
        t.extend(tail.iter().copied());
        if parts[0].chars().count() + 2 + len(&t) > max {
            break;
        }
        tail = t;
    }
    let out = format!("{}/…/{}", parts[0], tail.join("/"));
    if out.chars().count() > max {
        mid(s, max)
    } else {
        out
    }
}

/// A hash shortened to its first 5 and last 4 characters: "7454f…dfc0" (10 chars or fewer
/// stay whole).
pub fn mid_hash(s: &str) -> String {
    let n = s.chars().count();
    if n <= 10 {
        return s.to_string();
    }
    let c: Vec<char> = s.chars().collect();
    format!("{}…{}", c[..5].iter().collect::<String>(), c[n - 4..].iter().collect::<String>())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> DateTime<Utc> {
        parse_ts(s).unwrap()
    }

    #[test]
    fn spans_and_countdowns() {
        assert_eq!(span(5), "5s");
        assert_eq!(span(125), "2m");
        assert_eq!(span(3 * 3600 + 300), "3h 5m");
        assert_eq!(span(3 * 3600), "3h");
        assert_eq!(timer(61), "1m 1s");
        assert_eq!(timer(3 * 3600 + 660), "3h 11m");
        assert_eq!(span(2 * 86400 + 4 * 3600), "2d 4h");
        let now = t("2026-11-29T10:00:00Z");
        assert_eq!(countdown("2026-11-29T10:04:12Z", now).as_deref(), Some("4m 12s"));
        assert_eq!(countdown("2026-11-29T12:05:00Z", now).as_deref(), Some("2h 5m"));
        assert_eq!(countdown("2026-11-29T09:00:00Z", now).as_deref(), Some("due"));
        assert_eq!(ago("2026-11-29T09:57:00Z", now), "3m ago");
    }

    #[test]
    fn chips() {
        let now = t("2026-11-29T10:00:00Z");
        assert_eq!(deadline_chip("2026-12-20T10:00:00Z", now), Some(("21d".into(), ChipTone::Normal)));
        assert_eq!(deadline_chip("2026-12-04T10:00:00Z", now), Some(("5d".into(), ChipTone::Amber)));
        assert_eq!(deadline_chip("2026-11-30T20:00:00Z", now).unwrap().1, ChipTone::Red);
        assert_eq!(deadline_chip("2026-11-29T15:30:00Z", now), Some(("6h".into(), ChipTone::Red)));
        assert_eq!(deadline_chip("2026-11-01T00:00:00Z", now).unwrap().1, ChipTone::Past);
        assert_eq!(deadline_chip("garbage", now), None);
    }

    #[test]
    fn scores() {
        assert_eq!(score(0.812345, "auto"), "0.8123");
        assert_eq!(score(0.012345, "auto"), "0.01235");
        assert_eq!(score(0.812345, "3"), "0.812");
        assert_eq!(delta(0.8141, 0.8100, "auto"), "+0.0041");
        assert_eq!(delta(0.8059, 0.8100, "auto"), "\u{2212}0.0041");
        assert_eq!(delta(0.8100, 0.8100, "auto"), "±0");
        assert_eq!(better(0.8141, 0.8100, "max"), Some(true));
        assert_eq!(better(0.8141, 0.8100, "min"), Some(false));
        assert_eq!(better(0.81, 0.81, "min"), None);
        assert_eq!(signed(-0.5, 2), "\u{2212}0.50");
        assert_eq!(cap("plan_diff"), "Plan diff");
        assert_eq!(plain("not_entered"), "not entered");
    }

    #[test]
    fn service_errors_in_app_words() {
        use hk_proto::codes;
        assert!(service_error(codes::FAILED, "io error: Connection refused (os error 111)").starts_with("Not connected to the service"));
        assert!(service_error(codes::METHOD_NOT_FOUND, "method not found: x.y").contains("older build"));
        assert_eq!(service_error(codes::BUSY, "git push on titanic"), "Already running: git push on titanic");
        assert_eq!(service_error(codes::FAILED, "boom\nat line 3"), "boom");
        assert_eq!(service_error(codes::FAILED, ""), "Failed (the service gave no reason).");
        assert!(service_error(codes::FAILED, "request timed out after 30s").contains("did not answer in time"));
    }

    #[test]
    fn first_lines() {
        assert_eq!(first_line("boom\nstack line"), "boom");
        assert_eq!(first_line("  short: cause  "), "short: cause");
        let long = format!("reading the ledger: opening file: {}", "x".repeat(120));
        assert_eq!(first_line(&long), "reading the ledger: opening file");
        assert!(first_line(&"y".repeat(300)).chars().count() <= 160);
    }

    #[test]
    fn dates() {
        let now = t("2026-11-29T10:00:00Z");
        assert_eq!(when("2026-11-29T07:00:00Z", now, false), "3h ago");
        let w = when("2026-11-27T10:00:00Z", now, false);
        assert!(w.len() <= 9 && w.contains(':'), "{w}");
        let d = when("2026-11-01T10:00:00Z", now, false);
        assert!(d.contains("Nov") || d.contains("Oct"), "{d}");
        assert_eq!(utc("2026-11-28T15:22:00Z"), "2026-11-28 15:22 UTC");
    }

    #[test]
    fn morning_is_future() {
        let now = Utc::now();
        let m = parse_ts(&next_morning(now)).unwrap();
        assert!(m > now && m - now <= chrono::Duration::hours(25));
    }
    #[test]
    fn middle_truncation() {
        assert_eq!(mid_path("crates/hk-ui/src/widget.rs", 18), "crates/…/widget.rs");
        assert_eq!(mid_path("crates/hk-ui/src/widget.rs", 22), "crates/…/src/widget.rs");
        assert_eq!(mid_path("crates/hk-ui/src/widget.rs", 40), "crates/hk-ui/src/widget.rs");
        assert_eq!(mid_path("/home/me/.config/hk/app.toml", 20), "/…/hk/app.toml");
        assert_eq!(mid_hash("7454f0c1a2b3c4d5e6f7a8b9c0d1e2f3a4b5dfc0"), "7454f…dfc0");
        assert_eq!(mid_hash("7454f0c1"), "7454f0c1");
        assert_eq!(mid("abcdefghijkl", 8), "abcd…jkl");
        assert_eq!(mid("abcdefghijkl", 8).chars().count(), 8);
        // Numbers are never cut.
        for n in ["0.843612345678901", "\u{2212}0.00412345678", "123456789012345", "+12.5%"] {
            assert_eq!(mid(n, 6), n);
        }
    }
}
