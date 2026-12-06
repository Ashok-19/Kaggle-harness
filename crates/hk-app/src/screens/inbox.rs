//! Needs you (was the inbox): alerts (service, idle or failing competitions, GPU quota, the
//! overage stop), kickoffs waiting on you, and every open gate across competitions with its
//! recap and evidence, Approve / Reject (irreversible kinds are held 60 s by the service: the
//! card shows the countdown and Undo, Ctrl+Z works anywhere), plan diffs with their countdown
//! and Veto / Apply now, and final picks side by side. A competition filter; J/K move, A/R or
//! Enter decide; badges follow the events.

use super::gates_model::{self as gm, GateVm};
use super::{g, GMsg, Got};
use crate::app::{App, CompTab, Msg, OnOk, Route};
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
        GMsg::Review(slug, id) => {
            app.sx.needs_filter = None;
            app.go(Route::NeedsYou, true);
            app.cursor = super::needs::gates(app, None).iter().position(|g| g.slug == slug && g.id == id);
        }
        GMsg::Open(slug, tab) => {
            if app.current_slug().as_deref() != Some(slug.as_str()) {
                app.go(Route::Comp(slug), true);
            }
            app.set_tab(tab);
        }
        GMsg::Filter(f) => {
            app.sx.needs_filter = f;
            app.cursor = None;
        }
        GMsg::Choose(slug, id, exp, choice) => {
            let key = (slug.clone(), id.clone());
            if app.sx.deciding.contains(&key) {
                return Task::none();
            }
            if !app.vm.can_write() {
                app.toast(if app.vm.service.mock { "Read-only: the mock server does not decide gates" } else { "Not connected to the service" }, crate::app::Tone::Info);
                return Task::none();
            }
            let Some(gv) = app.vm.gates.iter().find(|g| g.slug == slug && g.id == id).cloned() else { return Task::none() };
            let vm = gm::gate_vm(&gv);
            let Some(pick) = vm.picks.iter().find(|p| p.exp == exp) else { return Task::none() };
            if choice == "refit" && !pick.can_refit() {
                app.toast(format!("{exp}: the refit is not finished, so only the original can be submitted"), crate::app::Tone::Info);
                return Task::none();
            }
            if pick.choice == choice {
                return Task::none();
            }
            app.sx.deciding.insert(key);
            let mut params = json!({"slug": slug, "id": id, "exp": exp, "choice": choice});
            if !gv.rev.is_empty() {
                params["expect_rev"] = json!(gv.rev);
            }
            let what = if choice == "refit" { "its refit (train + holdout)" } else { "the original" };
            app.call(m::GATE_CHOOSE, params, format!("{exp}: choose {choice}"), OnOk::Screen(Got::Chose(slug.clone(), id.clone(), format!("{exp} will be submitted as {what} if you approve"))));
        }
        GMsg::Card(slug) => {
            if !app.sx.overview_open.remove(&slug) {
                app.sx.overview_open.insert(slug);
            }
        }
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
    let filter = app.sx.needs_filter.clone();
    let gates = super::needs::gates(app, filter.as_deref());
    let alerts: Vec<_> = super::needs::alerts(app).into_iter().filter(|a| filter.is_none() || a.slug.is_none() || a.slug == filter).collect();
    let kicks: Vec<_> = super::needs::kickoffs_waiting(app).into_iter().filter(|k| filter.as_deref().is_none_or(|f| k.slug == f)).collect();
    let n = gates.len() + alerts.len() + kicks.len();
    let sub = if n == 0 { "Decisions, alerts and kickoffs from every competition land here.".to_string() } else { format!("{} waiting", n) };
    // The competition filter.
    let mut opts: Vec<(String, Option<String>)> = vec![("All competitions".into(), None)];
    for c in app.vm.sorted(false) {
        opts.push((c.name.clone(), Some(c.slug.clone())));
    }
    let cur = opts.iter().find(|o| o.1 == filter).map(|o| o.0.clone());
    let labels: Vec<String> = opts.iter().map(|o| o.0.clone()).collect();
    let pick = dropdown(tk, labels, cur, "All competitions", 220, move |l| g(GMsg::Filter(opts.iter().find(|o| o.0 == l).and_then(|o| o.1.clone()))));
    let mut head = column![row![column![heading(tk, "Needs you"), small(tk, sub)].spacing(4), spacer(), pick].align_y(Alignment::Center)].spacing(4);
    if !app.vm.can_write() {
        head = head.push(vgap(8.0));
        head = head.push(callout(tk, tk.muted, txt(tk, if app.vm.service.mock { "Read-only: this is the mock server, so decisions are disabled." } else { "Not connected: decisions are disabled until the service is back." })));
    }
    let mut col = column![head].spacing(20);
    if let Some(c) = overage_callout(app) {
        col = col.push(c);
    }
    if !alerts.is_empty() {
        let mut a = column![label(tk, "Alerts")].spacing(6);
        for al in alerts {
            let mut r = row![icon_c(if al.severe { Icon::CircleX } else { Icon::CircleAlert }, 16.0, if al.severe { tk.red } else { tk.warn }), column![txt(tk, al.text.clone()), small(tk, al.detail.clone())].spacing(2).width(Length::Fill)].spacing(10).align_y(Alignment::Center);
            if let Some((w, m)) = al.action.clone() {
                r = r.push(secondary_btn(tk, w, Some(m)));
            }
            a = a.push(container(r).padding([10, 14]).width(Length::Fill).style(theme::panel(Color::TRANSPARENT, tk.hairline, theme::radius::CARD)));
        }
        col = col.push(a);
    }
    if !kicks.is_empty() {
        let mut a = column![label(tk, "Kickoffs waiting on you")].spacing(6);
        for k in kicks {
            let name = app.vm.comp(&k.slug).map(|c| c.name.clone()).unwrap_or_else(|| k.slug.clone());
            let r = row![column![txt(tk, name), small(tk, super::needs::kickoff_todo(k))].spacing(2).width(Length::Fill), secondary_btn(tk, "Open", Some(Msg::Nav(Route::Comp(k.slug.clone()))))].spacing(10).align_y(Alignment::Center);
            a = a.push(container(r).padding([10, 14]).width(Length::Fill).style(theme::panel(Color::TRANSPARENT, tk.hairline, theme::radius::CARD)));
        }
        col = col.push(a);
    }
    if gates.is_empty() {
        if n == 0 {
            if app.vm.conn != crate::model::Conn::Connected {
                col = col.push(crate::ui::screens::service_empty(app));
            } else {
                col = col.push(container(column![section(tk, "Nothing is waiting for you"), vgap(6.0), primary_btn(tk, "Open the overview", Some(Msg::Nav(Route::Overview)))].spacing(6).align_x(Alignment::Center)).padding(40).center_x(Length::Fill));
            }
        }
    } else {
        let mut d = column![label(tk, "Decisions")].spacing(12);
        let cur = app.cursor.map(|c| c.min(gates.len() - 1));
        for (i, gv) in gates.iter().enumerate() {
            d = d.push(gate_card(app, &gm::gate_vm_prec(gv, &app.settings.data.score_precision), cur == Some(i), Some(i), filter.is_none()));
        }
        col = col.push(d);
    }
    column_page(tk, col)
}

/// A final pick's refit (status, the vault as-is vs refit, the recommendation) and the
/// two-way choice Original / Refit (Refit only once the refit is done).
fn refit_block(app: &App, v: &GateVm, p: &gm::Pick, prec: &str) -> El<'static> {
    let tk = &app.tk;
    let mut c = column![hairline(tk)].spacing(6);
    match &p.refit {
        None => c = c.push(container(row![small(tk, "Refit".to_string()).width(96), small(tk, "not planned: submitted as is").color(tk.text2)].spacing(6)).padding([6, 0])),
        Some(r) => {
            let (word_s, col) = match r.status.as_str() {
                "done" => ("Done", tk.good),
                "running" => ("Running", tk.info),
                "failed" => ("Failed", tk.red),
                _ => ("As-is only", tk.muted),
            };
            let mut line = row![small(tk, "Refit".to_string()).width(96), word(tk, word_s, col)].spacing(6).align_y(Alignment::Center);
            if r.status != "done" && !r.why.is_empty() {
                line = line.push(small(tk, r.why.clone()));
            }
            c = c.push(container(line).padding([6, 0]));
            if r.status == "done" {
                let sc = |x: Option<f64>| x.map(|x| fmt::score(x, prec)).unwrap_or_else(|| "—".into());
                let rec = match r.recommend.as_deref() {
                    Some("refit") => "recommends the refit",
                    Some(_) => "recommends the original",
                    None => "no recommendation",
                };
                c = c.push(row![small(tk, "Vault".to_string()).width(96), num(tk, format!("as-is {} · refit {}", sc(r.asis_vault), sc(r.refit_vault))).size(tk.small)].spacing(6).align_y(Alignment::Center));
                // The recommendation on its own line: beside the scores it wrapped into a sliver.
                c = c.push(row![gap(102.0), small(tk, fmt::cap(rec)).color(tk.text2)]);
                let mut why = r.why.clone();
                if let Some(pl) = r.p_refit_loses {
                    why = format!("{why}{}P(refit loses) {pl:.2}", if why.is_empty() { "" } else { " · " });
                }
                if !why.is_empty() {
                    c = c.push(row![gap(102.0), small(tk, why).color(tk.faint)]);
                }
            }
        }
    }
    let busy = app.sx.deciding.contains(&(v.slug.clone(), v.id.clone()));
    let can = app.vm.can_write() && !busy && v.pending.is_none();
    let choose = |ch: &str| g(GMsg::Choose(v.slug.clone(), v.id.clone(), p.exp.clone(), ch.to_string()));
    let refit_ok = p.can_refit();
    let opts = vec![("Original".to_string(), p.choice != "refit", can.then(|| choose("asis"))), ("Refit".to_string(), p.choice == "refit", (can && refit_ok).then(|| choose("refit")))];
    let why = if refit_ok { "What approving submits for this pick" } else { "Refit is available once the refit has finished and passed the vault check" };
    c = c.push(row![small(tk, "Submit".to_string()).width(96), tip(tk, crate::ui::shell::segmented(tk, opts), why.into(), iced::widget::tooltip::Position::Top)].spacing(6).align_y(Alignment::Center));
    c.into()
}

/// A held decision's Undo: that gate's own token; without one (only an event announced the
/// hold so far) the newest undo toast.
pub fn undo_msg(v: &GateVm) -> Msg {
    if v.undo_token.is_empty() {
        Msg::Act("undo".into())
    } else {
        Msg::GateUndo(v.slug.clone(), v.id.clone(), v.undo_token.clone())
    }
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
    // The veto countdown ("Applies in 3h 11m") or, for final picks, the deadline: they never
    // decide themselves (gates_model::due_line).
    if let Some((text_s, tip_s)) = super::gates_model::due_line(v, app.now, app.settings.general.clock == "12h") {
        head = head.push(tip(tk, row![icon_c(Icon::Clock, 14.0, tk.muted), num(tk, text_s).size(tk.small).color(tk.muted)].spacing(6).align_y(Alignment::Center), tip_s, iced::widget::tooltip::Position::Bottom));
    }
    let mut col = column![head].spacing(10);
    if let Some((_, _, note)) = app.sx.gate_note.as_ref().filter(|(s0, id0, _)| *s0 == v.slug && *id0 == v.id) {
        col = col.push(row![icon_c(Icon::Info, 14.0, tk.info), small(tk, note.clone()).color(tk.text)].spacing(6).align_y(Alignment::Center));
    }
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
            pc = pc.push(refit_block(app, v, p, &prec));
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
        let line = super::gates_model::pending_text(dec, *deferred, secs);
        col = col.push(row![icon_c(Icon::Clock, 14.0, tk.muted), small(tk, line).color(tk.text), spacer(), tip(tk, secondary_btn(tk, "Undo", Some(undo_msg(v))), "Undo this decision".into(), iced::widget::tooltip::Position::Top)].spacing(8).align_y(Alignment::Center));
    } else {
        let (approve, reject) = if v.kind == "plan_diff" { (g(GMsg::Plan(v.slug.clone(), v.id.clone(), true)), g(GMsg::Plan(v.slug.clone(), v.id.clone(), false))) } else { (g(GMsg::Decide(v.slug.clone(), v.id.clone(), true)), g(GMsg::Decide(v.slug.clone(), v.id.clone(), false))) };
        let top = iced::widget::tooltip::Position::Top;
        let blocked = gm::approve_blocked(v, app.now);
        let approve_tip = blocked.map(String::from).unwrap_or_else(|| format!("{} · A or Enter", v.approve));
        let mut actions = row![tip(tk, primary_btn(tk, if busy { "Sending…".to_string() } else { v.approve.to_string() }, (can && !busy && blocked.is_none()).then_some(approve)), approve_tip, top)].spacing(8).align_y(Alignment::Center);
        // Acknowledgements have no reject (it would do the same as acknowledging).
        if !v.reject.is_empty() {
            actions = actions.push(tip(tk, secondary_btn(tk, v.reject, (can && !busy).then_some(reject)), format!("{} · R", v.reject), top));
        }
        if v.kind == "plan_diff" {
            actions = actions.push(text_btn(tk, "Open the plan ›", Some(g(GMsg::Open(v.slug.clone(), CompTab::Ideas)))));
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
