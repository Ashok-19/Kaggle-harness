//! The Overview: every competition at a glance (docs/ui-ia-plan.md §R.2 #7, #8). On top, the
//! decisions waiting ("Needs your decision", no one-click Apply) or "All clear · next
//! deadline …". Then one line per healthy competition (status, phase, days left, champion
//! LB, the gap to the top 3 with an arrow against your last look, running or idle); an
//! unhealthy one, or one opened by hand, shows the full card: champion holdout and LB, the
//! gap, a best-so-far sparkline, experiments in the last 24 h, the phase timeline bar and
//! the "since you last looked" strip.

use super::*;
use crate::app::Route;
use crate::fmt;
use crate::model::Conn;
use iced::widget::column;
use iced::{Alignment, Length};

/// The deadline schedule (docs/m1-s3.md): explore → exploit at T-21d → converge at T-7d →
/// ensemble at T-5d → endgame at T-72h.
pub const PHASES: [(&str, i64); 5] = [
    ("explore", i64::MAX),
    ("exploit", 21 * 86400),
    ("converge", 7 * 86400),
    ("ensemble", 5 * 86400),
    ("endgame", 3 * 86400),
];

/// Phase segments between `start` and `deadline` (unix seconds): (name, from, to).
pub fn phase_segments(start: i64, deadline: i64) -> Vec<(&'static str, i64, i64)> {
    let mut v = vec![];
    for (i, (name, before)) in PHASES.iter().enumerate() {
        let from = if *before == i64::MAX {
            start
        } else {
            (deadline - before).max(start)
        };
        let to = PHASES
            .get(i + 1)
            .map(|(_, b)| (deadline - b).max(start))
            .unwrap_or(deadline);
        if to > from {
            v.push((*name, from, to));
        }
    }
    v
}

fn stat<'a>(tk: &Tokens, label_s: &'a str, value: String, tip_s: Option<String>) -> El<'a> {
    let c = column![label(tk, label_s), num(tk, value).size(tk.section)].spacing(2);
    match tip_s {
        Some(t) => tip(tk, c, t, iced::widget::tooltip::Position::Bottom),
        None => c.into(),
    }
}

/// Which segment labels fit under the bar without colliding: the current phase always; the
/// others only where their share of the width holds the word.
pub fn labels_fit(segs: &[(&str, i64, i64)], total: f64, width: f32, current: &str) -> Vec<bool> {
    let char_w = 6.5_f32;
    segs.iter()
        .map(|(name, from, to)| {
            let w = ((*to - *from) as f64 / total) as f32 * width;
            *name == current || w >= name.len() as f32 * char_w + 12.0
        })
        .collect()
}

/// The phase timeline: muted segments (elapsed in the secondary text colour), a thin "now"
/// tick, labels that never collide.
fn timeline<'a>(app: &'a App, c: &'a hk_proto::CompSummary, start: Option<i64>) -> El<'a> {
    let tk = &app.tk;
    let now = app.now.timestamp();
    let Some(deadline) = c.deadline.as_deref().and_then(fmt::parse_ts).map(|t| t.timestamp()) else {
        return small(tk, format!("{} · no deadline set: phases follow the plan", fmt::cap(&c.phase))).into();
    };
    let start = start.unwrap_or(now).min(now).min(deadline - 3600);
    let segs = phase_segments(start, deadline);
    let total = (deadline - start).max(1) as f64;
    let wp = |a: i64, b: i64| (((b - a) as f64 / total) * 1000.0).round().max(1.0) as u16;
    let mut bar = row![].spacing(2).height(4);
    for (_, from, to) in &segs {
        let seg = |w: u16, col: iced::Color| -> El<'a> { container(Space::new()).width(Length::FillPortion(w)).height(4).style(theme::panel(col, col, 2.0)).into() };
        if now > *from && now < *to {
            bar = bar.push(seg(wp(*from, now), tk.muted));
            bar = bar.push(container(Space::new()).width(2).height(4).style(theme::bg(tk.text)));
            bar = bar.push(seg(wp(now, *to), tk.hover));
        } else if now >= *to {
            bar = bar.push(seg(wp(*from, *to), tk.muted));
        } else {
            bar = bar.push(seg(wp(*from, *to), tk.hover));
        }
    }
    let fit = labels_fit(&segs, total, theme::space::COLUMN - 32.0, &c.phase);
    let mut labels = row![].spacing(2);
    for ((name, from, to), show) in segs.iter().zip(fit) {
        let cur = *name == c.phase;
        let t: El<'a> = if show { text(fmt::cap(name)).font(if cur { medium(tk.ui) } else { tk.ui }).size(tk.label).color(if cur { tk.text } else { tk.faint }).wrapping(text::Wrapping::None).into() } else { Space::new().into() };
        labels = labels.push(container(t).width(Length::FillPortion(wp(*from, *to))).clip(true));
    }
    let left = fmt::secs_until(c.deadline.as_deref().unwrap_or(""), app.now).unwrap_or(0);
    let tail = if left > 0 { format!("{} to the deadline", fmt::span(left)) } else { "Ended".into() };
    column![bar, row![labels.width(Length::Fill), tip(tk, small(tk, tail).color(tk.faint), c.deadline.as_deref().map(fmt::utc).unwrap_or_default(), iced::widget::tooltip::Position::Bottom)].spacing(12)].spacing(6).into()
}

/// The Overview's glance outcome name → the shared status table.
pub fn status_of(outcome: &str) -> hk_ui::viz::Status {
    use hk_ui::viz::Status;
    match outcome {
        "promoted" => Status::Promoted,
        "banked" => Status::Banked,
        "no_gain" => Status::NoGain,
        "refuted" => Status::Refuted,
        "blocked" => Status::Blocked,
        "stopped" => Status::Stopped,
        "running" => Status::Running,
        "polish" => Status::Polish,
        _ => Status::Failed,
    }
}

/// "3 promoted · 20 no gain · 5 failed" for a strip (the text twin of the glyphs).
pub fn outcome_counts(g: &hk_proto::GlanceRow) -> String {
    let mut counts: Vec<(hk_ui::viz::Status, usize)> = vec![];
    for e in &g.last {
        let s = status_of(&e.outcome);
        match counts.iter_mut().find(|x| x.0 == s) {
            Some(x) => x.1 += 1,
            None => counts.push((s, 1)),
        }
    }
    counts.sort_by_key(|x| x.0);
    counts.iter().map(|(s, n)| format!("{n} {}", s.word().to_lowercase())).collect::<Vec<_>>().join(" · ")
}

/// The glance row: the best-so-far line against the public top 3 (dashed) and the target
/// (dotted, the promoted colour), the last experiments as glyphs (hover: the experiment in
/// words; click: open it), and the champion.
fn glance_row<'a>(app: &'a App, g: &'a hk_proto::GlanceRow) -> El<'a> {
    let tk = &app.tk;
    let vs = theme::viz_style(tk);
    let prec = app.settings.data.score_precision.as_str();
    let ts = |s: &str| fmt::parse_ts(s).map(|t| t.timestamp() as f64);
    let values: Vec<(f64, f64)> = g.best.iter().filter_map(|b| Some((ts(&b.ts)?, b.value))).collect();
    let mut refs = vec![];
    if let Some(f) = g.frontier {
        refs.push((f, vs.muted));
    }
    if let Some(t) = g.target {
        refs.push((t, vs.success));
    }
    let spark: El<'a> = if values.is_empty() {
        small(tk, "No scores yet").into()
    } else {
        hk_ui::viz::strip::Spark { values, refs, style: vs, color: vs.blue, width: 160.0, height: 30.0, minimize: g.direction == "min" }.into()
    };
    let items: Vec<hk_ui::viz::Status> = g.last.iter().map(|e| status_of(&e.outcome)).collect();
    let slug = g.slug.clone();
    let slug2 = g.slug.clone();
    let strip = hk_ui::viz::strip::glyph_strip(items, vs)
        .on_hover(move |i| Msg::R(crate::data::RMsg::GlanceHover(slug.clone(), i)))
        .on_press({
            let exps: Vec<String> = g.last.iter().map(|e| e.exp.clone()).collect();
            move |i| Msg::R(crate::data::RMsg::OpenExp(slug2.clone(), exps.get(i).cloned().unwrap_or_default()))
        });
    let hover = app.r.glance_hover.as_ref().filter(|(s, _)| *s == g.slug).and_then(|(_, i)| g.last.get(*i));
    let caption = match hover {
        Some(e) => format!("{} · {}{}", e.exp, status_of(&e.outcome).word(), e.holdout.map(|h| format!(" · {}", fmt::score(h, prec))).unwrap_or_default()),
        None if g.last.is_empty() => "No experiments yet".into(),
        None => format!("Last {}: {}", g.last.len(), outcome_counts(g)),
    };
    let refs_txt = [g.frontier.map(|f| format!("top 3 {}", fmt::score(f, prec))), g.target.map(|t| format!("target {}", fmt::score(t, prec)))].into_iter().flatten().collect::<Vec<_>>().join(" · ");
    let left: El<'a> = if g.best.is_empty() { spark } else { column![spark, small(tk, if refs_txt.is_empty() { "best so far".to_string() } else { format!("best so far · {refs_txt}") })].spacing(2).into() };
    let right = column![strip, small(tk, caption).color(if hover.is_some() { tk.text } else { tk.muted })].spacing(2);
    row![left, right].spacing(24).align_y(Alignment::Start).into()
}

/// The gap to beat, in the metric's direction: to the public top 3, or (when the top 3 is
/// degenerate, e.g. a leaked 1.0000) to your target; None when neither is known.
pub fn gap(app: &App, c: &hk_proto::CompSummary) -> Option<(f64, &'static str)> {
    let ch = c.champion.as_ref()?;
    let mine = ch.lb.unwrap_or(ch.holdout);
    let max = c.direction != "min";
    let degenerate = |t: f64| if max { t >= 0.9999 } else { t <= 1e-9 };
    let d = |t: f64| if max { t - mine } else { mine - t };
    match c.top3_lb.filter(|t| !degenerate(*t)) {
        Some(t3) => Some((d(t3), "to top 3")),
        None => app.r.glance(&c.slug).and_then(|g| g.target).map(|t| (d(t), "to target")),
    }
}

/// Something about it wants a look: the full card shows by itself.
pub fn unhealthy(app: &App, c: &hk_proto::CompSummary) -> bool {
    c.broken.is_some() || c.errors_24h > 0 || (c.activity == "paused" && c.pause_reason.as_deref().is_some_and(|r| r != "user")) || crate::screens::needs::idle_alert(app, c).is_some() || app.vm.open_gates(&c.slug) > 0
}

/// The one line: status, name, phase, days left, champion LB, gap with its arrow, running or
/// idle, and the chevron that opens the card.
fn line<'a>(app: &'a App, c: &'a hk_proto::CompSummary, open: bool) -> El<'a> {
    let tk = &app.tk;
    let prec = app.settings.data.score_precision.as_str();
    let dot = app.vm.dot(c);
    let mut r = row![tip(tk, super::shell::status_icon(app, dot), dot.label().to_string(), iced::widget::tooltip::Position::Bottom), section(tk, c.name.clone()), small(tk, format!("· {}", fmt::cap(&c.phase)))].spacing(8).align_y(Alignment::Center);
    if let Some((lbl, tone)) = c.deadline.as_deref().and_then(|d| fmt::deadline_chip(d, app.now)) {
        let fg = match tone {
            fmt::ChipTone::Red => tk.red,
            fmt::ChipTone::Amber => tk.warn,
            _ => tk.muted,
        };
        r = r.push(num(tk, if lbl == "ended" { "· ended".to_string() } else { format!("· {lbl} left") }).size(tk.small).color(fg));
    }
    if let Some(ch) = &c.champion {
        let (k, v) = match ch.lb {
            Some(lb) => ("LB", lb),
            None => ("holdout", ch.holdout),
        };
        r = r.push(tip(tk, row![small(tk, k), num(tk, fmt::score(v, prec)).size(tk.small)].spacing(4).align_y(Alignment::Center), format!("Champion {} · holdout {}", ch.exp, fmt::score(ch.holdout, prec)), iced::widget::tooltip::Position::Bottom));
    }
    if let Some((g, what)) = gap(app, c) {
        let seen = app.layout.comps.get(&c.slug).and_then(|v| v.gap_seen);
        let mut gr = row![small(tk, what), num(tk, fmt::score(g, prec)).size(tk.small)].spacing(4).align_y(Alignment::Center);
        let mut why = format!("Gap {what}: {} (positive: still behind)", fmt::score(g, prec));
        if let Some(s0) = seen {
            let d = g - s0;
            if d.abs() > 1e-9 {
                // A smaller gap is progress.
                let (arrow, col) = if d < 0.0 { ("▼", tk.good) } else { ("▲", tk.red) };
                gr = gr.push(text(arrow).font(tk.ui).size(tk.label).color(col));
                why.push_str(&format!(" · {}{} since your last look", if d < 0.0 { "−" } else { "+" }, fmt::score(d.abs(), prec)));
            }
        }
        r = r.push(tip(tk, gr, why, iced::widget::tooltip::Position::Bottom));
    }
    // A loop that is up but held (pacing, a gate, a slot) says why instead of "running".
    let live = app.vm.activity.get(&c.slug).is_some_and(|a| a.live);
    let wait = (!live).then(|| crate::waiting::for_app(app, &c.slug)).flatten();
    let (state, warn) = if live {
        ("running".to_string(), false)
    } else if let Some(w) = &wait {
        (crate::screens::clip(w.lines.first().map(|l| l.as_str()).unwrap_or("waiting"), 70), w.you)
    } else if c.running {
        ("running".to_string(), false)
    } else {
        (crate::screens::needs::idle_secs(app, &c.slug).map(|s| format!("idle {}", fmt::span(s))).unwrap_or_default(), crate::screens::needs::idle_alert(app, c).is_some())
    };
    // The state takes what is left (it replaces the spacer), one line and clipped, so a long
    // waiting reason never squeezes the fold chevron out of the row.
    r = r.push(container(small(tk, state).color(if warn { tk.warn } else { tk.muted }).wrapping(text::Wrapping::None)).align_right(Length::Fill).clip(true));
    let chev = button(container(chevron(app, if open { 90.0 } else { 0.0 }, 12.0, tk.muted)).center(Length::Fill)).width(24).height(24).padding(0).style(theme::ghost(tk, false)).on_press(crate::screens::g(crate::screens::GMsg::Card(c.slug.clone())));
    r.push(tip(tk, chev, if open { "Fold to one line".into() } else { "Show the whole card".into() }, iced::widget::tooltip::Position::Bottom)).into()
}

fn card<'a>(app: &'a App, c: &'a hk_proto::CompSummary) -> El<'a> {
    let tk = &app.tk;
    let prec = app.settings.data.score_precision.as_str();
    let open = unhealthy(app, c) || app.sx.overview_open.contains(&c.slug);
    let head = line(app, c, open);
    if !open {
        return button(container(head).padding([10, 12])).width(Length::Fill).padding(0).style(theme::row_style(tk, false, false)).on_press(Msg::Nav(Route::Comp(c.slug.clone()))).into();
    }
    let series = app.r.series(&c.slug);
    let now = app.now.timestamp_millis() as f64 / 1000.0;
    let champ = c.champion.as_ref();
    let per_day = series.map(|d| d.count_since(now, 86400.0));
    let g = gap(app, c);
    let stats = row![
        stat(tk, "Champion", champ.map(|ch| fmt::score(ch.holdout, prec)).unwrap_or_else(|| "—".into()), champ.map(|ch| format!("{} · holdout {}", ch.exp, fmt::score(ch.holdout, prec)))),
        stat(tk, "LB", champ.and_then(|ch| ch.lb).map(|v| fmt::score(v, prec)).unwrap_or_else(|| "—".into()), None),
        stat(tk, if g.is_some_and(|x| x.1 == "to target") { "Gap to target" } else { "Gap to top 3" }, g.map(|x| fmt::score(x.0, prec)).unwrap_or_else(|| "—".into()), Some("In the metric's direction; when the public top 3 is degenerate (e.g. 1.0000), the gap to your target".into())),
        stat(tk, "Experiments", c.experiments.to_string(), None),
        stat(tk, "Last 24 h", per_day.map(|n| n.to_string()).unwrap_or_else(|| "—".into()), Some("Experiments started in the last 24 hours".into())),
    ]
    .spacing(24)
    .align_y(Alignment::End);
    let start = series.and_then(|d| d.points.first()).map(|p| p.t as i64);
    let mut col = column![head, small(tk, format!("{} · {}", c.metric, if c.direction == "min" { "lower is better" } else { "higher is better" })), stats].spacing(12);
    if let Some(b) = &c.broken {
        col = col.push(row![icon_c(Icon::CircleX, 14.0, tk.red), small(tk, format!("Broken: {b}")).color(tk.text)].spacing(6).align_y(Alignment::Center));
    } else if c.errors_24h > 0 {
        col = col.push(small(tk, format!("{} in 24 h", plural(c.errors_24h as usize, "error", "errors"))).color(tk.warn));
    }
    if let Some(gl) = app.r.glance(&c.slug) {
        col = col.push(glance_row(app, gl));
    }
    col = col.push(timeline(app, c, start));
    if !c.since.line.is_empty() {
        col = col.push(meta(tk, format!("Since you last looked: {}", c.since.line)));
    }
    if let Some(a) = super::screens::activity_line(app, &c.slug) {
        col = col.push(a);
    }
    button(container(col).padding([14, 12])).width(Length::Fill).padding(0).style(theme::row_style(tk, false, false)).on_press(Msg::Nav(Route::Comp(c.slug.clone()))).into()
}

pub fn view(app: &App) -> El<'_> {
    let tk = &app.tk;
    let comps = app.vm.sorted(false);
    let body: El<'_> = if app.vm.conn != Conn::Connected && app.vm.comps.is_empty() {
        column![heading(tk, "Overview"), super::screens::service_empty(app)].spacing(24).into()
    } else if comps.is_empty() {
        column![heading(tk, "Overview"), empty_state(tk, Icon::Flag, "No competitions yet. Start one from a Kaggle URL and your goals.", Some(("New competition", Msg::Nav(Route::Kickoff))))].spacing(24).into()
    } else {
        // Only a live run counts as working; a loop held by pacing or a slot is waiting.
        let working = app.vm.comps.iter().filter(|c| app.vm.activity.get(&c.slug).is_some_and(|a| a.live)).count();
        let waiting = app.vm.comps.iter().filter(|c| !app.vm.activity.get(&c.slug).is_some_and(|a| a.live) && crate::waiting::for_app(app, &c.slug).is_some()).count();
        let sub = format!("{} · {} working{}", plural(comps.len(), "competition", "competitions"), working, if waiting > 0 { format!(" · {waiting} waiting") } else { String::new() });
        let mut col = column![column![heading(tk, "Overview"), small(tk, sub)].spacing(4), vgap(12.0)].spacing(0);
        if app.vm.conn != Conn::Connected {
            col = col.push(callout(tk, tk.warn, txt(tk, "Not connected to the service: these are the last values read.")));
            col = col.push(vgap(12.0));
        }
        if let Some(c) = overage_callout(app) {
            col = col.push(c);
            col = col.push(vgap(12.0));
        }
        // "All clear" only when the Needs-you badge is zero too (alerts, kickoffs, gates).
        match crate::screens::strip::overview(app) {
            Some(st) => col = col.push(st),
            None if crate::screens::needs::count(app) == 0 => col = col.push(crate::screens::strip::all_clear(app)),
            None => {}
        }
        col = col.push(vgap(16.0));
        col = col.push(hairline(tk));
        for c in comps {
            col = col.push(card(app, c));
            col = col.push(hairline(tk));
        }
        col.into()
    };
    column_page(tk, body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase_segments_follow_the_schedule() {
        let d = 100 * 86400;
        let s = phase_segments(0, d);
        let names: Vec<&str> = s.iter().map(|x| x.0).collect();
        assert_eq!(
            names,
            ["explore", "exploit", "converge", "ensemble", "endgame"]
        );
        assert_eq!(s[1].1, d - 21 * 86400);
        assert_eq!(s[4], ("endgame", d - 3 * 86400, d));
        // A competition started 6 days before its deadline skips explore and exploit.
        let late = phase_segments(d - 6 * 86400, d);
        assert_eq!(
            late.iter().map(|x| x.0).collect::<Vec<_>>(),
            ["converge", "ensemble", "endgame"]
        );
        assert_eq!(late[0].1, d - 6 * 86400);
    }

    #[test]
    fn glance_outcomes_in_words() {
        let e = |o: &str| hk_proto::GlanceExp { exp: "e".into(), outcome: o.into(), holdout: None };
        let g = hk_proto::GlanceRow { last: vec![e("no_gain"), e("promoted"), e("failed"), e("no_gain"), e("refuted")], ..Default::default() };
        assert_eq!(outcome_counts(&g), "1 promoted · 2 no gain · 1 refuted · 1 failed");
        assert_eq!(status_of("blocked"), hk_ui::viz::Status::Blocked);
        assert_eq!(status_of("anything else"), hk_ui::viz::Status::Failed);
    }

    #[test]
    fn timeline_labels_never_collide() {
        let d = 100 * 86400;
        let segs = phase_segments(0, d);
        let fit = labels_fit(&segs, d as f64, 728.0, "explore");
        // explore is wide; ensemble (2 days of 100) is not, so it hides; the current always shows.
        assert_eq!(fit, vec![true, true, false, false, false]);
        assert!(labels_fit(&segs, d as f64, 728.0, "ensemble")[3]);
    }
}
