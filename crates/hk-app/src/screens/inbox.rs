//! The inbox: every open gate across competitions, with its recap and evidence, Approve /
//! Reject (irreversible kinds are held 60 s by the service: the card shows the countdown and
//! Undo, Ctrl+Z works anywhere), plan diffs with their countdown ring and Veto / Apply now,
//! and final picks side by side. J/K move, A/R or Enter decide; badges follow the events.

use super::gates_model::{self as gm, GateVm};
use super::{g, GMsg, Got};
use crate::app::{App, Msg, OnOk, Pane, Route};
use crate::fmt;
use crate::theme;
use crate::ui::*;
use hk_proto::methods as m;
use iced::widget::{column, container, row};
use iced::{Alignment, Color, Length, Task};
use serde_json::json;

pub fn update(app: &mut App, msg: GMsg) -> Task<Msg> {
    match msg {
        GMsg::Decide(slug, id, approve) => super::decide(app, &slug, &id, approve),
        GMsg::Cursor(i) => app.cursor = Some(i),
        GMsg::Plan(slug, gate, apply) => {
            let key = (slug.clone(), gate.clone());
            if app.sx.deciding.contains(&key) {
                return Task::none();
            }
            app.sx.deciding.insert(key);
            let (method, verb) = if apply { (m::PLAN_APPLY, "Applied") } else { (m::PLAN_VETO, "Vetoed") };
            app.call(method, json!({"slug": slug, "gate": gate}), format!("{verb} {gate}"), OnOk::Screen(Got::Decided(slug.clone(), gate.clone(), format!("{verb} the plan change {gate} of {slug}"))));
        }
    }
    Task::none()
}

pub fn view(app: &App) -> El<'_> {
    let tk = &app.tk;
    let gates = gm::inbox_order(&app.vm.gates);
    let sub = if gates.is_empty() { "Gates from every competition land here.".to_string() } else { format!("{} waiting", plural(gates.len(), "gate", "gates")) };
    let mut head = column![heading(tk, "Inbox"), small(tk, sub)].spacing(4);
    if !app.vm.can_write() {
        head = head.push(vgap(8.0));
        head = head.push(callout(tk, tk.muted, txt(tk, if app.vm.service.mock { "Read-only: this is the mock server, so decisions are disabled." } else { "Not connected: decisions are disabled until the service is back." })));
    }
    let body: El<'_> = if gates.is_empty() {
        if app.vm.conn != crate::model::Conn::Connected {
            crate::ui::screens::service_empty(app)
        } else {
            container(column![section(tk, "Nothing is waiting for you"), small(tk, "Gates from every competition land here."), vgap(6.0), primary_btn(tk, "Open the overview", Some(Msg::Nav(Route::Overview)))].spacing(6).align_x(Alignment::Center)).padding(40).center_x(Length::Fill).into()
        }
    } else {
        let mut col = column![].spacing(12);
        let cur = app.cursor.map(|c| c.min(gates.len() - 1));
        for (i, gv) in gates.iter().enumerate() {
            col = col.push(gate_card(app, &gm::gate_vm(gv), cur == Some(i), Some(i), true));
        }
        col.into()
    };
    column_page(tk, column![head, body].spacing(24))
}

/// The gates pane: this competition's open gates.
pub fn pane(app: &App, slug: &str) -> El<'static> {
    let tk = &app.tk;
    let gates: Vec<_> = gm::inbox_order(&app.vm.gates).into_iter().filter(|x| x.slug == slug).collect();
    if gates.is_empty() {
        return small(tk, "No open gates for this competition.").into();
    }
    let mut col = column![].spacing(10);
    for gv in gates {
        col = col.push(gate_card(app, &gm::gate_vm(gv), false, None, false));
    }
    col.into()
}

pub fn gate_card(app: &App, v: &GateVm, cursor: bool, idx: Option<usize>, show_slug: bool) -> El<'static> {
    let tk = &app.tk;
    let prec = app.settings.data.score_precision.clone();
    let name = app.vm.comp(&v.slug).map(|c| c.name.clone()).unwrap_or_else(|| v.slug.clone());
    // One muted meta line: "Plan change · titanic · 13h ago". The gate id goes in the tooltip.
    let mut line = vec![v.head.clone()];
    if show_slug {
        line.push(name);
    }
    line.push(fmt::ago(&v.ts, app.now));
    let mut head = row![tip(tk, meta(tk, line.join(" · ")), format!("Gate {} · {}", v.id, v.slug), iced::widget::tooltip::Position::Bottom)].spacing(10).align_y(Alignment::Center);
    if v.irreversible {
        head = head.push(tip(tk, tag(tk, "Irreversible", tk.warn), "Approving is held for 60 s, then it happens: undo within the window".into(), iced::widget::tooltip::Position::Bottom));
    }
    if v.never_auto {
        head = head.push(meta(tk, "Never applies by itself"));
    }
    head = head.push(spacer());
    // The veto / decision countdown: "Applies in 3h 11m".
    if let Some(d) = v.due.as_deref() {
        if let Some(cd) = fmt::countdown(d, app.now) {
            let what = if v.kind == "plan_diff" { "Applies by itself" } else { "Applies if you don't decide" };
            let text_s = if cd == "due" { if v.kind == "plan_diff" { "Applies now".to_string() } else { "Decides itself now".to_string() } } else if v.kind == "plan_diff" { format!("Applies in {cd}") } else { format!("Decides itself in {cd}") };
            head = head.push(tip(tk, row![icon_c(Icon::Clock, 14.0, tk.muted), num(tk, text_s).size(tk.small).color(tk.muted)].spacing(6).align_y(Alignment::Center), format!("{what} at {}", fmt::clock(d, app.settings.general.clock == "12h")), iced::widget::tooltip::Position::Bottom));
        }
    }
    let mut col = column![head].spacing(10);
    for (i, line) in v.recap.iter().enumerate() {
        col = col.push(txt(tk, line.clone()).color(if i == 0 { tk.text } else { tk.text2 }));
    }
    if !v.picks.is_empty() {
        let dir = app.vm.comp(&v.slug).map(|c| c.direction.clone()).unwrap_or_default();
        let mut cols = row![].spacing(0);
        for (i, p) in v.picks.iter().enumerate() {
            let rc = app.sx.store.exp(&v.slug, &p.exp).map(|d| super::comp_model::result_card(d, &dir, &prec));
            let kv = |l: &str, val: String| -> El<'static> { column![hairline(tk), container(row![small(tk, l.to_string()).width(96), num(tk, val).size(tk.small)].spacing(6)).padding([6, 0])].into() };
            let mut pc = column![row![label(tk, format!("Pick {}", i + 1)), num(tk, p.exp.clone()), spacer(), text_btn(tk, "Detail ›", Some(super::c(super::CMsg::OpenExp(v.slug.clone(), p.exp.clone()))))].spacing(8).align_y(Alignment::Center)].spacing(4);
            pc = pc.push(kv("Holdout", p.holdout.map(|h| fmt::score(h, &prec)).unwrap_or_else(|| "—".into())));
            pc = pc.push(kv("LB (sanity)", p.lb.map(|h| fmt::score(h, &prec)).unwrap_or_else(|| "—".into())));
            if let Some(rc) = &rc {
                for (l, val, _) in rc.fields.iter().filter(|f| matches!(f.0.as_str(), "Family" | "Audit" | "P(better)" | "Split epoch")) {
                    pc = pc.push(kv(l, val.clone()));
                }
                pc = pc.push(column![hairline(tk), container(small(tk, super::clip(&rc.idea, 90))).padding([6, 0])]);
            }
            if i > 0 {
                cols = cols.push(container(vline(tk)).padding([0, 12]));
            }
            cols = cols.push(container(pc).width(Length::FillPortion(1)));
        }
        col = col.push(cols);
    }
    if !v.evidence.is_empty() {
        let mut ev = column![label(tk, "Evidence")].spacing(3);
        for e in v.evidence.iter().take(8) {
            ev = ev.push(small(tk, e.clone()));
        }
        col = col.push(ev);
    }
    if !v.exps.is_empty() && v.picks.is_empty() {
        let mut r = row![].spacing(6);
        for e in &v.exps {
            r = r.push(link(tk, format!("{e} ›"), Some(super::c(super::CMsg::OpenExp(v.slug.clone(), e.clone())))));
        }
        col = col.push(r);
    }
    // Actions, or the held decision with its undo.
    let can = app.vm.can_write();
    let busy = app.sx.deciding.contains(&(v.slug.clone(), v.id.clone()));
    if let Some((dec, until, deferred)) = &v.pending {
        let secs = fmt::secs_until(until, app.now).unwrap_or(0).max(0);
        let word = if dec == "approve" { "Approved" } else { "Rejected" };
        let line = if *deferred { format!("{word}: happens in {secs} s unless you undo") } else { format!("{word}: undo for {secs} s") };
        col = col.push(row![icon_c(Icon::Clock, 14.0, tk.muted), small(tk, line).color(tk.text), spacer(), tip(tk, secondary_btn(tk, "Undo", Some(Msg::Act("undo".into()))), "Undo · Ctrl+Z".into(), iced::widget::tooltip::Position::Top)].spacing(8).align_y(Alignment::Center));
    } else {
        let (approve, reject) = if v.kind == "plan_diff" { (g(GMsg::Plan(v.slug.clone(), v.id.clone(), true)), g(GMsg::Plan(v.slug.clone(), v.id.clone(), false))) } else { (g(GMsg::Decide(v.slug.clone(), v.id.clone(), true)), g(GMsg::Decide(v.slug.clone(), v.id.clone(), false))) };
        let top = iced::widget::tooltip::Position::Top;
        let mut actions = row![
            tip(tk, primary_btn(tk, if busy { "Sending…".to_string() } else { v.approve.to_string() }, (can && !busy).then_some(approve)), format!("{} · A or Enter", v.approve), top),
            tip(tk, secondary_btn(tk, v.reject, (can && !busy).then_some(reject)), format!("{} · R", v.reject), top),
        ]
        .spacing(8)
        .align_y(Alignment::Center);
        if v.kind == "plan_diff" {
            actions = actions.push(text_btn(tk, "Open the plan ›", Some(Msg::TogglePane(Pane::Plan))));
        }
        if let Some(via) = &v.decided_via {
            actions = actions.push(small(tk, via.clone()));
        }
        col = col.push(actions);
    }
    let border = if cursor { tk.line_strong } else { tk.hairline };
    let inner = container(col.padding(16)).width(Length::Fill).style(theme::panel(Color::TRANSPARENT, border, theme::radius::CARD));
    match idx {
        Some(i) => iced::widget::mouse_area(inner).on_press(g(GMsg::Cursor(i))).into(),
        None => inner.into(),
    }
}
