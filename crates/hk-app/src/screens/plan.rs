//! The plan pane: the current plan, pending plan diffs (field-by-field against the current
//! plan, rationale and evidence, a countdown ring, Veto / Apply now with undo) and the history
//! plan's version history (`plan.history`: who decided each version, how, why and what changed).

use super::gates_model as gm;
use super::widgets::ring;
use super::{g, DKey, GMsg};
use crate::app::App;
use crate::fmt;
use crate::theme;
use crate::ui::*;
use crate::icons::Icon;
use iced::widget::{column, container, row, text};
use iced::{Alignment, Length};

fn field<'a>(tk: &crate::theme::Tokens, l: &'a str, v: String) -> El<'a> {
    column![label(tk, l), txt(tk, if v.is_empty() { "—".to_string() } else { v })].spacing(2).into()
}

pub fn pane(app: &App, slug: &str) -> El<'static> {
    let tk = &app.tk;
    let Some(pv) = app.sx.store.plan(slug) else {
        return super::read_line(app, &DKey::Plan(slug.into()), "the plan", "Loading the plan…");
    };
    let p = &pv.plan;
    let mut col = column![].spacing(16);
    // Pending diffs first: they are what needs you.
    for d in &pv.pending {
        let gate = app.vm.gates.iter().find(|x| x.slug == slug && x.id == d.gate);
        let opened = gate.map(|g| g.ts.clone()).unwrap_or_default();
        let pending = gate.and_then(|g| g.pending.clone());
        let mut head = row![meta(tk, format!("Plan change · {}", d.gate)), spacer()].spacing(8).align_y(Alignment::Center);
        if let Some(due) = d.due.as_deref() {
            if let Some(cd) = fmt::countdown(due, app.now) {
                head = head.push(ring(tk, gm::window_left(&opened, due, app.now).unwrap_or(0.0), 16.0));
                head = head.push(tip(tk, num(tk, if cd == "due" { "Overdue: applies when the loop runs".to_string() } else { format!("Applies in {cd}") }).size(tk.small).color(tk.muted), format!("Applies by itself at {} unless vetoed", fmt::utc(due)), iced::widget::tooltip::Position::Left));
            }
        }
        let mut dc = column![head].spacing(10);
        let pairs = [("Bet", p.bet.clone(), d.proposed.bet.clone()), ("Champion family", p.champion_family.clone(), d.proposed.champion_family.clone()), ("Kill criterion", p.kill_criterion.clone(), d.proposed.kill_criterion.clone()), ("Review", p.review_at.clone().unwrap_or_default(), d.proposed.review_at.clone().unwrap_or_default())];
        for (l, old, new) in pairs {
            if old == new || new.is_empty() {
                continue;
            }
            dc = dc.push(column![
                label(tk, l),
                diff_line(tk, false, if old.is_empty() { "—".into() } else { old }),
                diff_line(tk, true, new),
            ]
            .spacing(2));
        }
        if !d.rationale.is_empty() {
            dc = dc.push(field(tk, "Why", d.rationale.clone()));
        }
        if !d.expected_gain.is_empty() {
            dc = dc.push(field(tk, "Expected gain", d.expected_gain.clone()));
        }
        if !d.evidence.is_empty() {
            let mut ev = column![label(tk, "Evidence")].spacing(2);
            for e in &d.evidence {
                ev = ev.push(small(tk, e.clone()));
            }
            dc = dc.push(ev);
        }
        let can = app.vm.can_write() && !app.sx.deciding.contains(&(slug.to_string(), d.gate.clone()));
        if let Some(pu) = pending {
            let secs = fmt::secs_until(&pu.until, app.now).unwrap_or(0).max(0);
            dc = dc.push(row![icon_c(Icon::Clock, 14.0, tk.muted), small(tk, format!("{} · undo for {secs} s", if pu.decision == "approve" { "Applied" } else { "Vetoed" })).color(tk.text2), spacer(), tip(tk, secondary_btn(tk, "Undo", Some(crate::app::Msg::Act("undo".into()))), "Undo · Ctrl+Z".into(), iced::widget::tooltip::Position::Top)].spacing(8).align_y(Alignment::Center));
        } else {
            let why = if app.vm.can_write() { "Veto is one click; both can be undone for 60 s" } else if app.vm.service.mock { "Read-only: the mock server does not decide gates" } else { "Needs the service" };
            dc = dc.push(row![txt(tk, "Apply this plan change now, or veto it?").font(medium(tk.ui)), spacer(), tip(tk, secondary_btn(tk, "Veto", can.then(|| g(GMsg::Plan(slug.to_string(), d.gate.clone(), false)))), why.into(), iced::widget::tooltip::Position::Top), tip(tk, primary_btn(tk, "Apply now", can.then(|| g(GMsg::Plan(slug.to_string(), d.gate.clone(), true)))), why.into(), iced::widget::tooltip::Position::Top)].spacing(8).align_y(Alignment::Center));
        }
        col = col.push(container(dc).padding([14, 16]).width(Length::Fill).style(theme::card(tk)));
    }
    // The current plan.
    let mut cur = column![section(tk, "Current plan")].spacing(10);
    cur = cur.push(field(tk, "Bet", p.bet.clone()));
    cur = cur.push(row![container(field(tk, "Champion family", p.champion_family.clone())).width(Length::Fill), container(field(tk, "Review", p.review_at.clone().unwrap_or_default())).width(140)].spacing(12));
    cur = cur.push(field(tk, "Kill criterion", p.kill_criterion.clone()));
    for (k, v) in &p.extra {
        let s = match v {
            serde_json::Value::String(s) => s.clone(),
            o => o.to_string(),
        };
        cur = cur.push(row![mono(tk, k.clone()).color(tk.muted).width(140), small(tk, super::clip(&s, 140)).color(tk.text)].spacing(8));
    }
    if pv.pending.is_empty() {
        cur = cur.push(small(tk, "No pending change. The strategist proposes changes as plan diffs; each auto-applies after its veto window unless you veto it."));
    }
    col = col.push(cur);
    // History: every applied version (plan.history), newest first.
    match app.sx.store.plan_history(slug) {
        Some(ph) if !ph.versions.is_empty() => {
            let mut h = column![hairline(tk), row![section(tk, "History"), small(tk, plural(ph.versions.len(), "version", "versions"))].spacing(10).align_y(Alignment::Center)].spacing(10);
            for v in ph.versions.iter().rev().take(30) {
                h = h.push(version(app, v));
            }
            col = col.push(h);
        }
        Some(_) => col = col.push(column![hairline(tk), section(tk, "History"), small(tk, "No applied versions yet: plan v1 lands when the kickoff is approved.")].spacing(10)),
        None => {
            if let Some(e) = app.sx.store.error(&DKey::PlanHistory(slug.into())) {
                let _ = e;
                col = col.push(super::read_line(app, &DKey::PlanHistory(slug.into()), "the plan history", ""));
            }
        }
    }
    col.into()
}

fn show(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::Null => "—".into(),
        serde_json::Value::String(s) if s.is_empty() => "—".into(),
        serde_json::Value::String(s) => s.clone(),
        o => o.to_string(),
    }
}

/// One plan version: who decided it and how, why, and what changed against the one before.
fn version(app: &App, v: &hk_proto::PlanVersion) -> El<'static> {
    let tk = &app.tk;
    let how = match v.how.as_str() {
        "plan_diff" => "Plan change",
        "strategist" => "First plan (strategist)",
        "kickoff" => "Plan v1 (kickoff)",
        "undo" => "Undone",
        o => o,
    };
    let mut head = row![num(tk, format!("v{}", v.version)).size(tk.small).font(medium(tk.num_font)), small(tk, how.to_string()).color(tk.text), small(tk, v.who.clone())].spacing(8).align_y(Alignment::Center);
    if let Some(g) = &v.gate {
        head = head.push(num(tk, g.clone()).size(tk.small).color(tk.faint));
    }
    head = head.push(spacer());
    head = head.push(tip(tk, small(tk, fmt::when(&v.ts, app.now, app.settings.general.clock == "12h")), fmt::utc(&v.ts), iced::widget::tooltip::Position::Left));
    let mut c = column![head].spacing(4);
    for ch in v.changes.iter().take(8) {
        let field = match ch.field.as_str() {
            "bet" => "Bet",
            "champion_family" => "Champion family",
            "kill_criterion" => "Kill criterion",
            "review_at" => "Review",
            o => o,
        };
        let mut fc = column![label(tk, field.to_string())].spacing(1);
        if !ch.before.is_null() {
            fc = fc.push(diff_line(tk, false, super::clip(&show(&ch.before), 220)));
        }
        fc = fc.push(diff_line(tk, true, super::clip(&show(&ch.after), 220)));
        c = c.push(fc);
    }
    if !v.why.is_empty() {
        c = c.push(small(tk, format!("Why: {}", super::clip(&v.why, 240))));
    }
    if !v.expected_gain.is_empty() {
        c = c.push(small(tk, format!("Expected: {}", super::clip(&v.expected_gain, 160))).color(tk.faint));
    }
    column![container(c).padding([10, 0]).width(Length::Fill), hairline(tk)].into()
}

/// A removed (−) or added (+) value: a tinted line, a sign in the diff colour.
fn diff_line<'a>(tk: &crate::theme::Tokens, add: bool, s: String) -> El<'a> {
    let c = if add { tk.diff_add } else { tk.diff_del };
    let sign = if add { "+" } else { "\u{2212}" };
    container(row![text(sign).font(tk.mono).size(tk.small).color(c).width(12), small(tk, s).color(if add { tk.text } else { tk.text2 })].spacing(6)).padding([2, 6]).width(Length::Fill).style(theme::bg(theme::alpha(c, 0.10))).into()
}
