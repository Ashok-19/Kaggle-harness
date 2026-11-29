//! Ideas & directions: the board (queued / running / done / rejected; user, strategist,
//! research and auditor sources; priority, family), add / edit / withdraw, the tombstones,
//! the directions editor (class, how it is enforced; add, edit, retire — loosening asks first,
//! through the service's confirmation) and the research lane: its questions (Ask, on/off),
//! papers, claims, ideas and payoff report.

use super::ideas_model::{self as im};
use super::widgets::{card, seg, title};
use super::{i, DKey, Got, IMsg, ITab, RTab};
use crate::app::{App, Msg, OnOk, Route};
use crate::fmt;
use crate::theme::{self, Tokens};
use crate::ui::*;
use hk_proto::{self as p, methods as m};
use iced::widget::{button, column, container, row, text_input};
use iced::{Alignment, Length, Task};
use serde_json::json;

fn slug(app: &App) -> Option<String> {
    match &app.route {
        Route::Ideas => super::ideas_slug(app),
        _ => app.current_slug().or_else(|| app.tslug.clone()),
    }
}

pub fn update(app: &mut App, msg: IMsg) -> Task<Msg> {
    let s = slug(app);
    let ui = &mut app.sx.ideas;
    match msg {
        IMsg::Comp(x) => {
            ui.slug = Some(x);
            ui.edit = None;
            ui.dir_edit = None;
        }
        IMsg::Tab(t) => ui.tab = t,
        IMsg::Source(x) => ui.source = x,
        IMsg::NewText(t) => ui.new_text = t,
        IMsg::NewPri(p) => ui.new_pri = p,
        IMsg::Add => {
            let Some(s) = s else { return Task::none() };
            let t = ui.new_text.trim().to_string();
            if t.chars().count() < 8 {
                app.toast("An idea needs a sentence", crate::app::Tone::Info);
                return Task::none();
            }
            let pr = ui.new_pri.clamp(1, 5);
            ui.new_text.clear();
            app.call(m::IDEA_ADD, json!({"slug": s, "text": t, "priority": pr}), "Add idea", OnOk::Screen(Got::IdeaAdded(s)));
        }
        IMsg::Edit(e) => ui.edit = e,
        IMsg::EditText(t) => {
            if let Some(e) = &mut ui.edit {
                e.1 = t;
            }
        }
        IMsg::EditPri(p) => {
            if let Some(e) = &mut ui.edit {
                e.2 = p;
            }
        }
        IMsg::EditSave => {
            let (Some(s), Some((id, t, pr))) = (s, ui.edit.take()) else { return Task::none() };
            let rev = app.sx.store.ideas(&s).and_then(|l| l.iter().find(|x| x.id == id).map(|x| x.rev.clone())).unwrap_or_default();
            let mut params = json!({"slug": s, "id": id, "text": t, "priority": pr});
            if !rev.is_empty() {
                params["expect_rev"] = json!(rev);
            }
            app.call(m::IDEA_EDIT, params, format!("Edit {id}"), OnOk::Screen(Got::Wrote(format!("{id} saved"), vec![DKey::Ideas(s)])));
        }
        IMsg::Withdraw(s2, id) => {
            let rev = app.sx.store.ideas(&s2).and_then(|l| l.iter().find(|x| x.id == id).map(|x| x.rev.clone())).unwrap_or_default();
            let mut params = json!({"slug": s2, "id": id, "reason": "withdrawn in the app"});
            if !rev.is_empty() {
                params["expect_rev"] = json!(rev);
            }
            app.call(m::IDEA_WITHDRAW, params, format!("Withdraw {id}"), OnOk::Screen(Got::Wrote(format!("{id} withdrawn"), vec![DKey::Ideas(s2.clone()), DKey::Tombstones(s2)])));
        }
        IMsg::DirText(t) => ui.dir_text = t,
        IMsg::DirClass(c) => ui.dir_class = c,
        IMsg::DirAdd => {
            let Some(s) = s else { return Task::none() };
            let t = ui.dir_text.trim().to_string();
            if t.is_empty() {
                return Task::none();
            }
            let mut params = json!({"slug": s, "text": t});
            if let Some(c) = &ui.dir_class {
                params["class"] = json!(c);
            }
            ui.dir_text.clear();
            // The directions file's revision: a direction added elsewhere meanwhile is a stale write.
            if let Some(rev) = app.sx.store.directions(&s).map(|l| l.rev.clone()).filter(|r| !r.is_empty()) {
                params["expect_rev"] = json!(rev);
            }
            app.call(m::DIRECTIONS_ADD, params, "Add direction", OnOk::Screen(Got::Wrote("Direction added (enforced from the next run)".into(), vec![DKey::Directions(s.clone()), DKey::Tombstones(s)])));
        }
        IMsg::DirEdit(e) => ui.dir_edit = e,
        IMsg::DirEditText(t) => {
            if let Some(e) = &mut ui.dir_edit {
                e.1 = t;
            }
        }
        IMsg::DirEditClass(c) => {
            if let Some(e) = &mut ui.dir_edit {
                e.2 = c;
            }
        }
        IMsg::DirSave => {
            let (Some(s), Some((id, t, cl))) = (s, ui.dir_edit.take()) else { return Task::none() };
            let old = app.sx.store.directions(&s).and_then(|l| l.directions.iter().find(|d| d.id == id).cloned());
            let mut params = json!({"slug": s, "id": id, "text": t});
            if old.as_ref().map(|o| o.class != cl).unwrap_or(true) {
                params["class"] = json!(cl);
            }
            if let Some(rev) = old.as_ref().map(|o| o.rev.clone()).filter(|r| !r.is_empty()) {
                params["expect_rev"] = json!(rev);
            }
            // Loosening is confirmed by the service (needs_confirmation with before/after).
            app.call(m::DIRECTIONS_EDIT, params, format!("Edit {id}"), OnOk::Screen(Got::Wrote(format!("{id} saved"), vec![DKey::Directions(s.clone()), DKey::Tombstones(s)])));
        }
        IMsg::RTab(t) => ui.r_tab = t,
        IMsg::AskQ(t) => ui.ask_q = t,
        IMsg::AskHook(t) => ui.ask_hook = t,
        IMsg::AskKill(t) => ui.ask_kill = t,
        IMsg::Ask => {
            let Some(s) = s else { return Task::none() };
            let q = ui.ask_q.trim().to_string();
            if q.chars().count() < 12 {
                app.toast("A research question needs a sentence", crate::app::Tone::Info);
                return Task::none();
            }
            let hook = if ui.ask_hook.trim().is_empty() { "plan".to_string() } else { ui.ask_hook.trim().to_string() };
            let mut params = json!({"slug": s, "question": q, "decision_hook": hook});
            if !ui.ask_kill.trim().is_empty() {
                params["kill_by"] = json!(ui.ask_kill.trim());
            }
            ui.ask_q.clear();
            // The service applies the strategist's caps: at most 3 open, no near-duplicates,
            // kill_by within 14 days; its refusal is shown as is.
            app.call(m::RESEARCH_ASK, params, "Ask the research lane", OnOk::Screen(Got::Wrote("Question queued for the research lane".into(), vec![DKey::RQuestions(s.clone()), DKey::RReport(s)])));
        }
        IMsg::RToggle(on) => {
            let Some(s) = s else { return Task::none() };
            let label = if on { "Research lane on" } else { "Research lane off" };
            app.call(m::RESEARCH_TOGGLE, json!({"slug": s, "on": on}), label, OnOk::Screen(Got::Wrote(format!("{s}: {}", label.to_lowercase()), vec![DKey::RQuestions(s.clone()), DKey::RReport(s)])));
        }
        IMsg::DirRetire(id) => {
            let Some(s) = s else { return Task::none() };
            let mut params = json!({"slug": s, "id": id});
            if let Some(rev) = app.sx.store.directions(&s).and_then(|l| l.directions.iter().find(|d| d.id == id)).map(|d| d.rev.clone()).filter(|r| !r.is_empty()) {
                params["expect_rev"] = json!(rev);
            }
            app.call(m::DIRECTIONS_RETIRE, params, format!("Retire {id}"), OnOk::Screen(Got::Wrote(format!("{id} retired"), vec![DKey::Directions(s.clone()), DKey::Tombstones(s)])));
        }
    }
    Task::none()
}

// ---------- views ----------

/// The Ideas route: pick a competition, then the tabs.
pub fn view(app: &App) -> El<'_> {
    let tk = &app.tk;
    let comps = app.vm.sorted(false);
    if comps.is_empty() {
        let body: El<'_> = if app.vm.conn == crate::model::Conn::Connected {
            container(column![txt(tk, "No competitions yet").size(tk.section), small(tk, "Ideas belong to a competition."), vgap(6.0), primary_btn(tk, "New competition", Some(Msg::Nav(Route::Kickoff)))].spacing(6).align_x(Alignment::Center)).padding(40).center_x(Length::Fill).into()
        } else {
            crate::ui::screens::service_empty(app)
        };
        return column_page(tk, column![heading(tk, "Ideas"), body].spacing(20));
    }
    let sel = super::ideas_slug(app);
    // The competition: a header dropdown.
    let mut opts: Vec<(String, String)> = vec![];
    for c in comps {
        let n = app.sx.store.ideas(&c.slug).map(|l| l.iter().filter(|x| x.status == "queued").count());
        let lbl = match n {
            Some(n) => format!("{} · {n} queued", c.name),
            None => c.name.clone(),
        };
        opts.push((lbl, c.slug.clone()));
    }
    let cur = sel.as_deref().and_then(|s| opts.iter().find(|(_, x)| x == s)).map(|(l, _)| l.clone());
    let labels: Vec<String> = opts.iter().map(|(l, _)| l.clone()).collect();
    let chooser = dropdown(tk, labels, cur, "Competition", 260, move |l| opts.iter().find(|(x, _)| *x == l).map(|(_, s)| i(IMsg::Comp(s.clone()))).unwrap_or(Msg::Menu(None)));
    let tab = app.sx.ideas.tab;
    let tabs = seg(tk, vec![("Board".into(), tab == ITab::Board, i(IMsg::Tab(ITab::Board))), ("Directions".into(), tab == ITab::Directions, i(IMsg::Tab(ITab::Directions))), ("Research".into(), tab == ITab::Research, i(IMsg::Tab(ITab::Research))), ("Tombstones".into(), tab == ITab::Tombstones, i(IMsg::Tab(ITab::Tombstones)))]);
    let head = column![row![heading(tk, "Ideas & directions"), spacer(), chooser].align_y(Alignment::Center), small(tk, "What the loop will try, what it must not, and how your directions are enforced."), vgap(8.0), tabs].spacing(4);
    let body: El<'_> = match &sel {
        None => small(tk, "Pick a competition.").into(),
        Some(s) => match tab {
            ITab::Board => board(app, s, false),
            ITab::Directions => directions(app, s),
            ITab::Research => research(app, s),
            ITab::Tombstones => tombstones(app, s),
        },
    };
    // The kanban needs the width: a wider column than the 760 page.
    let w = if tab == ITab::Board { 1280.0 } else { theme::space::COLUMN };
    scroll(tk, container(column![head, body].spacing(20).max_width(w)).padding(pad(32.0, 24.0, 48.0, 24.0)).center_x(Length::Fill)).height(Length::Fill).into()
}

/// The ideas pane (one competition): the board stacked, then directions and tombstones.
pub fn pane(app: &App, slug: &str) -> El<'static> {
    let tk = &app.tk;
    let tab = app.sx.ideas.tab;
    let tabs = seg(tk, vec![("Board".into(), tab == ITab::Board, i(IMsg::Tab(ITab::Board))), ("Directions".into(), tab == ITab::Directions, i(IMsg::Tab(ITab::Directions))), ("Research".into(), tab == ITab::Research, i(IMsg::Tab(ITab::Research))), ("Tombstones".into(), tab == ITab::Tombstones, i(IMsg::Tab(ITab::Tombstones)))]);
    let body = match tab {
        ITab::Board => board(app, slug, true),
        ITab::Directions => directions(app, slug),
        ITab::Research => research(app, slug),
        ITab::Tombstones => tombstones(app, slug),
    };
    column![tabs, body].spacing(14).into()
}


fn board(app: &App, slug: &str, stacked: bool) -> El<'static> {
    let tk = &app.tk;
    let ui = &app.sx.ideas;
    let can = app.vm.can_write();
    // Add.
    let add = row![
        text_input("A new idea for the queue (what to change, and why it should help)…", &ui.new_text).on_input(|t| i(IMsg::NewText(t))).on_submit(i(IMsg::Add)).font(tk.ui).size(tk.size).padding([7, 12]).style(theme::input(tk)),
        priority_pick(tk, ui.new_pri, IMsg::NewPri),
        primary_btn(tk, "Add", (can && ui.new_text.trim().chars().count() >= 8).then(|| i(IMsg::Add))),
    ]
    .spacing(8)
    .align_y(Alignment::Center);
    let Some(ideas) = app.sx.store.ideas(slug) else {
        return column![add, small(tk, app.sx.store.error(&DKey::Ideas(slug.into())).map(|e| format!("Could not read the ideas: {e}")).unwrap_or_else(|| "Loading ideas…".into()))].spacing(12).into();
    };
    let srcs = ["user", "strategist", "research", "auditor", "worker", "harness"];
    let mut filt: Vec<String> = vec!["All sources".into()];
    for s in srcs.iter().filter(|s| ideas.iter().any(|x| x.source == **s)) {
        filt.push(crate::fmt::cap(s));
    }
    let cur_src = ui.source.as_deref().map(crate::fmt::cap).unwrap_or_else(|| "All sources".into());
    let src_pick = dropdown(tk, filt, Some(cur_src), "Source", 160, |l| i(IMsg::Source(if l == "All sources" { None } else { Some(l.to_lowercase()) })));
    let cols = im::board(ideas, ui.source.as_deref());
    let mut grid = row![].spacing(12);
    let mut stack_col = column![].spacing(14);
    for (label_s, list) in cols {
        let mut c = column![row![label(tk, label_s), num(tk, list.len().to_string()).size(tk.label).color(tk.faint)].spacing(6)].spacing(8);
        for it in list.iter().take(if label_s == "Done" || label_s == "Rejected" { 25 } else { 60 }) {
            c = c.push(idea_card(app, slug, it));
        }
        if list.is_empty() {
            c = c.push(small(tk, "None").color(tk.faint));
        }
        if stacked {
            stack_col = stack_col.push(c);
        } else {
            grid = grid.push(container(c).width(Length::FillPortion(1)));
        }
    }
    let body: El<'_> = if stacked { stack_col.into() } else { grid.into() };
    column![add, row![src_pick].spacing(8).align_y(Alignment::Center), body].spacing(12).into()
}

fn idea_card(app: &App, slug: &str, it: &p::Idea) -> El<'static> {
    let tk = &app.tk;
    let ui = &app.sx.ideas;
    let can = app.vm.can_write();
    // "i0010 · strategist · P1", muted; the family on its own muted line.
    let mut m = format!("{} · {}", it.id, it.source);
    if let Some(p) = it.draft.priority {
        m.push_str(&format!(" · P{p}"));
    }
    let mut head = row![container(meta(tk, m)).width(Length::Fill).clip(true)].spacing(6).align_y(Alignment::Center);
    if let Some(e) = &it.exp {
        head = head.push(link(tk, format!("{e} ›"), Some(super::c(super::CMsg::OpenExp(slug.to_string(), e.clone())))));
    }
    let mut col = column![head].spacing(4);
    if let Some(f) = &it.draft.family {
        col = col.push(tip(tk, container(meta(tk, f.clone())).clip(true), format!("Family: {f}"), iced::widget::tooltip::Position::Bottom));
    }
    match &ui.edit {
        Some((id, t, pr)) if *id == it.id => {
            col = col.push(text_input("The idea", t).on_input(|x| i(IMsg::EditText(x))).on_submit(i(IMsg::EditSave)).font(tk.ui).size(tk.size).padding([6, 8]).style(theme::input(tk)));
            col = col.push(row![priority_pick(tk, *pr, IMsg::EditPri), spacer(), secondary_btn(tk, "Cancel", Some(i(IMsg::Edit(None)))), primary_btn(tk, "Save", can.then(|| i(IMsg::EditSave)))].spacing(6).align_y(Alignment::Center));
        }
        _ => {
            col = col.push(txt(tk, super::clip(&it.draft.text, 220)).size(tk.small).color(tk.text));
            if !it.draft.mechanism.is_empty() {
                col = col.push(small(tk, format!("Why: {}", super::clip(&it.draft.mechanism, 140))));
            }
            if let Some(r) = &it.reason {
                col = col.push(small(tk, format!("Reason: {}", super::clip(r, 140))).color(tk.faint));
            }
            let mut acts = row![tip(tk, small(tk, fmt::ago(&it.ts, app.now)).color(tk.faint), fmt::utc(&it.ts), iced::widget::tooltip::Position::Bottom), spacer()].spacing(2).align_y(Alignment::Center);
            if im::editable(it) {
                acts = acts.push(text_btn(tk, "Edit", can.then(|| i(IMsg::Edit(Some((it.id.clone(), it.draft.text.clone(), it.draft.priority.unwrap_or(2))))))));
            }
            if im::withdrawable(it) {
                acts = acts.push(text_btn(tk, "Withdraw", can.then(|| i(IMsg::Withdraw(slug.to_string(), it.id.clone())))));
            }
            col = col.push(acts);
        }
    }
    container(col).padding([10, 12]).width(Length::Fill).style(theme::card(tk)).into()
}

fn directions(app: &App, slug: &str) -> El<'static> {
    let tk = &app.tk;
    let ui = &app.sx.ideas;
    let can = app.vm.can_write();
    let mut classes: Vec<(String, bool, Msg)> = vec![("Auto".into(), ui.dir_class.is_none(), i(IMsg::DirClass(None)))];
    for c in super::kickoff_model::DIR_CLASSES {
        classes.push((crate::fmt::cap(c), ui.dir_class.as_deref() == Some(*c), i(IMsg::DirClass(Some(c.to_string())))));
    }
    let add = column![
        row![text_input("A direction in your words (kept verbatim), e.g. \"No pseudo-labelling.\"", &ui.dir_text).on_input(|t| i(IMsg::DirText(t))).on_submit(i(IMsg::DirAdd)).font(tk.ui).size(tk.size).padding([7, 12]).style(theme::input(tk)), primary_btn(tk, "Add", (can && !ui.dir_text.trim().is_empty()).then(|| i(IMsg::DirAdd)))].spacing(8).align_y(Alignment::Center),
        row![seg(tk, classes), small(tk, ui.dir_class.as_deref().map(im::class_meaning).unwrap_or("Auto: the service classifies it (Sonnet, no tools)"))].spacing(8).align_y(Alignment::Center),
    ]
    .spacing(6);
    let Some(list) = app.sx.store.directions(slug) else {
        return column![add, small(tk, app.sx.store.error(&DKey::Directions(slug.into())).map(|e| format!("Could not read the directions: {e}")).unwrap_or_else(|| "Loading directions…".into()))].spacing(12).into();
    };
    let active: Vec<&p::Direction> = list.directions.iter().filter(|d| d.status == "active").collect();
    let retired: Vec<&p::Direction> = list.directions.iter().filter(|d| d.status != "active").collect();
    let mut col = column![add, vgap(8.0), row![label(tk, "Active"), num(tk, format!("{}/12", active.len())).size(tk.label).color(tk.faint), small(tk, "Agents never write these; plan diffs can't touch them.")].spacing(8).align_y(Alignment::Center), hairline(tk)].spacing(8);
    for d in &active {
        col = col.push(direction_row(app, d, can));
    }
    if active.is_empty() {
        col = col.push(small(tk, "No active directions."));
    }
    if !retired.is_empty() {
        col = col.push(label(tk, "Retired"));
        for d in retired.iter().rev().take(20) {
            col = col.push(row![num(tk, d.id.clone()).size(tk.small).color(tk.faint).width(44), meta(tk, crate::fmt::cap(&d.class)).color(tk.faint).width(80), small(tk, d.text.clone())].spacing(8).align_y(Alignment::Center));
        }
    }
    col.into()
}

fn direction_row(app: &App, d: &p::Direction, can: bool) -> El<'static> {
    let tk = &app.tk;
    let ui = &app.sx.ideas;
    let mut col = column![].spacing(6);
    match &ui.dir_edit {
        Some((id, t, cl)) if *id == d.id => {
            let classes: Vec<(String, bool, Msg)> = super::kickoff_model::DIR_CLASSES.iter().map(|c| (crate::fmt::cap(c), cl == c, i(IMsg::DirEditClass(c.to_string())))).collect();
            let warn = im::loosens(d, Some(t), Some(cl), false);
            col = col.push(row![num(tk, d.id.clone()).size(tk.small).color(tk.muted).width(44), text_input("Your words", t).on_input(|x| i(IMsg::DirEditText(x))).on_submit(i(IMsg::DirSave)).font(tk.ui).size(tk.size).padding([6, 8]).style(theme::input(tk))].spacing(8).align_y(Alignment::Center));
            col = col.push(row![gap(52.0), seg(tk, classes), spacer(), secondary_btn(tk, "Cancel", Some(i(IMsg::DirEdit(None)))), primary_btn(tk, if warn.is_some() { "Save…" } else { "Save" }, can.then(|| i(IMsg::DirSave)))].spacing(6).align_y(Alignment::Center));
            if let Some(w) = warn {
                col = col.push(row![gap(52.0), small(tk, format!("Loosens: {w} The service asks you to confirm.")).color(tk.warn)].spacing(0));
            }
        }
        _ => {
            let mut head = row![num(tk, d.id.clone()).size(tk.small).color(tk.muted).width(44), meta(tk, crate::fmt::cap(&d.class)).width(80), txt(tk, format!("“{}”", d.text)).width(Length::Fill)].spacing(8).align_y(Alignment::Center);
            if d.escalated {
                head = head.push(tip(tk, tag(tk, "Stale", tk.warn), "A preference with no linked idea or experiment after 7 days".into(), iced::widget::tooltip::Position::Bottom));
            }
            let retire_warn = im::loosens(d, None, None, true);
            head = head.push(text_btn(tk, "Edit", can.then(|| i(IMsg::DirEdit(Some((d.id.clone(), d.text.clone(), d.class.clone())))))));
            head = head.push(tip(tk, text_btn(tk, if retire_warn.is_some() { "Retire…" } else { "Retire" }, can.then(|| i(IMsg::DirRetire(d.id.clone())))), retire_warn.unwrap_or_else(|| "Advice only: retiring it is one click".into()), iced::widget::tooltip::Position::Left));
            col = col.push(head);
            let how = if d.enforcement.is_empty() { im::class_meaning(&d.class).to_string() } else { d.enforcement.clone() };
            col = col.push(row![gap(132.0), small(tk, format!("Enforced: {how}"))].spacing(0));
            if let Some(l) = &d.link {
                col = col.push(row![gap(132.0), small(tk, format!("Linked: {l}")).color(tk.faint)].spacing(0));
            }
        }
    }
    column![container(col).padding([10, 0]).width(Length::Fill), hairline(tk)].into()
}

fn tombstones(app: &App, slug: &str) -> El<'static> {
    let tk = &app.tk;
    let list = app.sx.store.tombstones(slug);
    if list.is_empty() {
        return small(tk, app.sx.store.error(&DKey::Tombstones(slug.into())).map(|e| format!("Could not read the tombstones: {e}")).unwrap_or_else(|| "No tombstones: nothing has been ruled out yet.".into())).into();
    }
    let mut col = column![small(tk, "Claims ruled out by evidence (or by your avoid directions). Ideas that match one are refused at the idea gate unless they name what changed.")].spacing(8);
    let mut v: Vec<&p::Tombstone> = list.iter().collect();
    v.sort_by(|a, b| a.retired.cmp(&b.retired).then(b.ts.cmp(&a.ts)));
    for t in v.into_iter().take(80) {
        let mut head = row![meta(tk, format!("{} · {}{}", t.id, if t.source.is_empty() { "harness" } else { t.source.as_str() }, if t.retired { " · retired" } else { "" }))].spacing(8).align_y(Alignment::Center);
        head = head.push(spacer());
        head = head.push(small(tk, fmt::ago(&t.ts, app.now)).color(tk.faint));
        let mut c = column![head, txt(tk, t.claim.clone()).color(if t.retired { tk.muted } else { tk.text }), small(tk, format!("Why: {}", t.reason))].spacing(4);
        if !t.evidence.is_empty() {
            c = c.push(small(tk, format!("Evidence: {}", t.evidence.join(", "))).color(tk.faint));
        }
        col = col.push(hairline(tk));
        col = col.push(container(c).padding([10, 0]).width(Length::Fill));
    }
    col.into()
}

fn research(app: &App, slug: &str) -> El<'static> {
    let tk = &app.tk;
    let ui = &app.sx.ideas;
    let can = app.vm.can_write() && !app.vm.comp(slug).is_some_and(|c| c.meta.archived);
    let qs = app.sx.store.r_questions(slug);
    // The lane: on/off (turning it on spends: the service confirms), open questions.
    let mut head = row![title(tk, "Research lane")].spacing(10).align_y(Alignment::Center);
    match qs {
        Some(q) => {
            let (fg, w) = if q.enabled { (tk.good, "On") } else { (tk.muted, "Off") };
            head = head.push(word(tk, w, fg));
            head = head.push(small(tk, format!("{}/{} open questions", q.open, q.max_open)));
            head = head.push(spacer());
            let why = if can { if q.enabled { "One click: the lane stops starting runs (kept for the A/B report)" } else { "Starts research runs again (Claude usage): the service asks to confirm" } } else if app.vm.service.mock { "read-only: the mock server" } else { "needs the service" };
            head = head.push(tip(tk, secondary_btn(tk, if q.enabled { "Turn off" } else { "Turn on…" }, can.then(|| i(IMsg::RToggle(!q.enabled)))), why.into(), iced::widget::tooltip::Position::Left));
        }
        None => {
            head = head.push(small(tk, app.sx.store.error(&DKey::RQuestions(slug.into())).map(|e| format!("Could not read the lane: {e}")).unwrap_or_else(|| "Loading…".into())));
        }
    }
    // Ask: the user's own question, with a decision hook (the strategist's caps apply).
    let full = qs.is_some_and(|q| q.open >= q.max_open);
    let mut hooks: Vec<(String, bool, Msg)> = vec![("plan".into(), ui.ask_hook.is_empty() || ui.ask_hook == "plan", i(IMsg::AskHook("plan".into())))];
    if let Some(ideas) = app.sx.store.ideas(slug) {
        for it in im::board(ideas, None).into_iter().find(|(l, _)| *l == "Queued").map(|x| x.1).unwrap_or_default().into_iter().take(4) {
            hooks.push((it.id.clone(), ui.ask_hook == it.id, i(IMsg::AskHook(it.id.clone()))));
        }
    }
    let ask_ok = can && !full && ui.ask_q.trim().chars().count() >= 12;
    let ask = column![
        row![
            text_input("Your research question: what would change a decision?", &ui.ask_q).on_input(|t| i(IMsg::AskQ(t))).on_submit(i(IMsg::Ask)).font(tk.ui).padding([9, 12]).style(theme::input(tk)),
            primary_btn(tk, "Ask", ask_ok.then(|| i(IMsg::Ask))),
        ]
        .spacing(8)
        .align_y(Alignment::Center),
        row![
            small(tk, "decides"),
            seg(tk, hooks),
            small(tk, "kill by"),
            text_input("YYYY-MM-DD", &ui.ask_kill).on_input(|t| i(IMsg::AskKill(t))).font(tk.mono).size(tk.mono_size).padding([5, 8]).width(150).style(theme::input(tk)),
            small(tk, if full { "3 questions are open: one must close first" } else { "at most 3 open; near-duplicates are refused" }),
        ]
        .spacing(8)
        .align_y(Alignment::Center),
    ]
    .spacing(6);
    let rt = ui.r_tab;
    let n = |k: &DKey| match app.sx.store.get(k) {
        Some(super::DVal::RQuestions(q)) => format!(" · {}", q.questions.len()),
        Some(super::DVal::RPapers(v)) => format!(" · {}", v.len()),
        Some(super::DVal::RClaims(v)) => format!(" · {}", v.len()),
        _ => String::new(),
    };
    let tabs = seg(tk, vec![
        (format!("Questions{}", n(&DKey::RQuestions(slug.into()))), rt == RTab::Questions, i(IMsg::RTab(RTab::Questions))),
        (format!("Papers{}", n(&DKey::RPapers(slug.into()))), rt == RTab::Papers, i(IMsg::RTab(RTab::Papers))),
        (format!("Claims{}", n(&DKey::RClaims(slug.into()))), rt == RTab::Claims, i(IMsg::RTab(RTab::Claims))),
        ("Ideas".into(), rt == RTab::Ideas, i(IMsg::RTab(RTab::Ideas))),
        ("Payoff".into(), rt == RTab::Payoff, i(IMsg::RTab(RTab::Payoff))),
    ]);
    let body = match rt {
        RTab::Questions => r_questions(app, slug),
        RTab::Papers => r_papers(app, slug),
        RTab::Claims => r_claims(app, slug),
        RTab::Ideas => research_ideas(app, slug),
        RTab::Payoff => r_payoff(app, slug),
    };
    column![head, ask, tabs, body].spacing(12).into()
}

fn loading(app: &App, k: DKey, what: &str) -> El<'static> {
    let tk = &app.tk;
    small(tk, app.sx.store.error(&k).map(|e| format!("Could not read the {what}: {e}")).unwrap_or_else(|| "Loading…".into())).into()
}

fn r_questions(app: &App, slug: &str) -> El<'static> {
    let tk = &app.tk;
    let Some(q) = app.sx.store.r_questions(slug) else { return loading(app, DKey::RQuestions(slug.into()), "questions") };
    if q.questions.is_empty() {
        return small(tk, "No questions yet. The lane asks at onboarding (priors), when the strategist needs a decision answered, and on a stall; you can ask one above.").into();
    }
    let mut col = column![].spacing(8);
    let mut v: Vec<&p::ResearchQuestion> = q.questions.iter().collect();
    v.sort_by(|a, b| (a.status != "open").cmp(&(b.status != "open")).then(b.ts.cmp(&a.ts)));
    for x in v {
        let sc = match x.status.as_str() {
            "open" => tk.text2,
            "answered" => tk.good,
            _ => tk.faint,
        };
        let mut head = row![num(tk, x.id.clone()).size(tk.small).color(tk.muted), word(tk, x.status.clone(), sc), word(tk, x.trigger.clone(), tk.muted)].spacing(6).align_y(Alignment::Center);
        if !x.asked_by.is_empty() {
            head = head.push(small(tk, format!("asked by {}", x.asked_by)));
        }
        head = head.push(spacer());
        head = head.push(small(tk, fmt::ago(&x.ts, app.now)).color(tk.faint));
        let mut c = column![head, txt(tk, x.question.clone())].spacing(4);
        let mut meta = format!("decides: {}", x.hook);
        if let Some(k) = &x.kill_by {
            meta.push_str(&format!(" · kill by {}", fmt::clock(k, app.settings.general.clock == "12h")));
        }
        meta.push_str(&format!(" · {} run(s)", x.runs));
        if x.empties > 0 {
            meta.push_str(&format!(" · {} empty", x.empties));
        }
        c = c.push(small(tk, meta));
        if !x.outcome.is_empty() {
            c = c.push(small(tk, format!("→ {}", x.outcome.join(" · "))).color(tk.text));
        }
        col = col.push(container(c).padding([10, 12]).width(Length::Fill).style(theme::card(tk)));
    }
    col.into()
}

fn paper_url(id: &str) -> Option<String> {
    let (kind, rest) = id.split_once(':')?;
    im::ref_link(&format!("{}:{rest}", kind.to_lowercase())).2
}

fn vs(v: &serde_json::Value, k: &str) -> String {
    match v.get(k) {
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(serde_json::Value::Null) | None => String::new(),
        Some(o) => o.to_string(),
    }
}

fn r_papers(app: &App, slug: &str) -> El<'static> {
    let tk = &app.tk;
    let Some(list) = app.sx.store.r_papers(slug) else { return loading(app, DKey::RPapers(slug.into()), "papers") };
    if list.is_empty() {
        return small(tk, "No papers recorded yet. Each paper the lane keeps is checked to exist, with its claim quoted from the cached section.").into();
    }
    let mut col = column![].spacing(10);
    let mut v: Vec<&p::ResearchPaper> = list.iter().collect();
    v.sort_by(|a, b| b.ts.cmp(&a.ts));
    for x in v.into_iter().take(100) {
        let st = if x.effective_status.is_empty() { x.status.clone() } else { x.effective_status.clone() };
        let sc = match st.as_str() {
            "adopted" => tk.good,
            "rejected" | "tombstoned" => tk.faint,
            _ => tk.muted,
        };
        let id_el: El<'static> = match paper_url(&x.id) {
            Some(u) => button(num(tk, x.id.clone()).size(tk.small).color(tk.link)).padding([0, 4]).style(theme::ghost(tk, false)).on_press(Msg::Link(hk_ui::Link::Url(u))).into(),
            None => num(tk, x.id.clone()).size(tk.small).color(tk.muted).into(),
        };
        let mut head = row![id_el, word(tk, st.clone(), sc)].spacing(6).align_y(Alignment::Center);
        if !x.strength.is_empty() {
            head = head.push(tip(tk, word(tk, format!("strength {}", x.strength), tk.text), "A: our setting, a strong baseline … D: anecdotal".into(), iced::widget::tooltip::Position::Bottom));
        }
        if st != x.status && !x.status.is_empty() {
            head = head.push(small(tk, format!("recorded {}", x.status)).color(tk.faint));
        }
        head = head.push(spacer());
        head = head.push(small(tk, fmt::ago(&x.ts, app.now)).color(tk.faint));
        let mut c = column![head].spacing(4);
        if !x.title.is_empty() {
            c = c.push(title(tk, super::clip(&x.title, 160)));
        }
        if !x.method.is_empty() {
            c = c.push(row![label(tk, "Method").width(90), small(tk, super::clip(&x.method, 260)).color(tk.text)].spacing(8));
        }
        if x.claim.is_object() {
            let gain = [vs(&x.claim, "gain"), vs(&x.claim, "metric"), vs(&x.claim, "setting")].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
            if !gain.is_empty() {
                c = c.push(row![label(tk, "Claim").width(90), small(tk, gain).color(tk.text)].spacing(8));
            }
            let q = vs(&x.claim, "quote");
            if !q.is_empty() {
                let sec = vs(&x.claim, "section");
                c = c.push(row![gap(98.0), small(tk, format!("“{}”{}", super::clip(&q, 240), if sec.is_empty() { String::new() } else { format!(" ({sec})") })).color(tk.muted)].spacing(0));
            }
        }
        if let Some(m) = &x.measured {
            c = c.push(row![label(tk, "Measured").width(90), num(tk, m.clone()).size(tk.small).color(tk.good)].spacing(8));
        }
        if x.applicability.is_object() {
            let a: Vec<String> = x.applicability.as_object().into_iter().flatten().map(|(k, v)| format!("{k}: {}", v.as_str().map(String::from).unwrap_or_else(|| v.to_string()))).collect();
            if !a.is_empty() {
                c = c.push(row![label(tk, "Fits").width(90), small(tk, super::clip(&a.join(" · "), 260))].spacing(8));
            }
        }
        if !x.reason.is_empty() {
            c = c.push(small(tk, format!("reason: {}", super::clip(&x.reason, 200))).color(tk.faint));
        }
        let mut links = row![].spacing(8).align_y(Alignment::Center);
        if let Some(q) = &x.question {
            links = links.push(small(tk, format!("from {q}")).color(tk.faint));
        }
        if let Some(code) = x.code.clone().filter(|c| c.starts_with("http")) {
            links = links.push(button(small(tk, "code ›").color(tk.link)).padding([0, 4]).style(theme::ghost(tk, false)).on_press(Msg::Link(hk_ui::Link::Url(code))));
        }
        c = c.push(links);
        col = col.push(card(tk, None, c.into()));
    }
    col.into()
}

fn r_claims(app: &App, slug: &str) -> El<'static> {
    let tk = &app.tk;
    let Some(list) = app.sx.store.r_claims(slug) else { return loading(app, DKey::RClaims(slug.into()), "claims") };
    if list.is_empty() {
        return small(tk, "No claims yet: observations quoted from papers, and inferences that name what they derive from.").into();
    }
    let mut col = column![].spacing(6);
    let mut v: Vec<&p::ResearchClaim> = list.iter().collect();
    v.sort_by(|a, b| b.ts.cmp(&a.ts));
    for x in v.into_iter().take(200) {
        let kc = tk.muted;
        let mut head = row![num(tk, x.id.clone()).size(tk.small).color(tk.muted).width(60), word(tk, x.kind.clone(), kc), txt(tk, super::clip(&x.text, 240)).width(Length::Fill)].spacing(8).align_y(Alignment::Center);
        if let Some(e) = &x.exp {
            head = head.push(button(num(tk, format!("{e} ›")).size(tk.small).color(tk.link)).padding([0, 4]).style(theme::ghost(tk, false)).on_press(super::c(super::CMsg::OpenExp(slug.to_string(), e.clone()))));
        }
        let mut c = column![head].spacing(2);
        let mut src = vec![];
        if let Some(pp) = &x.paper {
            src.push(format!("{pp}{}", x.section.as_deref().map(|s| format!(" §{s}")).unwrap_or_default()));
        }
        if !x.derives_from.is_empty() {
            src.push(format!("from {}", x.derives_from.join(", ")));
        }
        if let Some(q) = &x.question {
            src.push(q.clone());
        }
        if !src.is_empty() {
            c = c.push(row![gap(68.0), small(tk, src.join(" · ")).color(tk.faint)].spacing(0));
        }
        if let Some(q) = &x.quote {
            c = c.push(row![gap(68.0), small(tk, format!("“{}”", super::clip(q, 220))).color(tk.muted)].spacing(0));
        }
        col = col.push(container(c).padding([8, 12]).width(Length::Fill).style(theme::card(tk)));
    }
    col.into()
}

/// The payoff report: research versus the other idea sources, the lane on/off A/B, cost.
pub fn r_payoff(app: &App, slug: &str) -> El<'static> {
    let Some(rp) = app.sx.store.r_report(slug) else { return loading(app, DKey::RReport(slug.into()), "payoff report") };
    payoff_view(app, rp)
}

pub fn payoff_view(app: &App, rp: &p::ResearchReport) -> El<'static> {
    let tk = &app.tk;
    let stat = |l: &'static str, v: String| -> El<'static> { column![label(tk, l), num(tk, v)].spacing(2).into() };
    let outcomes = rp.runs_by_outcome.iter().map(|(k, v)| format!("{k} {v}")).collect::<Vec<_>>().join(", ");
    let top = row![
        stat("Runs", if outcomes.is_empty() { rp.runs.to_string() } else { format!("{} ({outcomes})", rp.runs) }),
        stat("Cost", format!("${:.3}", rp.cost_usd)),
        stat("Tokens", format!("{} in · {} out", fmt::kilo(rp.tokens_in), fmt::kilo(rp.tokens_out))),
        stat("5-HOUR WINDOW", format!("{:.0}%", rp.five_hour_used * 100.0)),
        stat("Memory", format!("{} papers · {} claims", rp.papers, rp.claims)),
    ]
    .spacing(28);
    let table = |rows: &[p::ResearchSourceStats]| -> El<'static> {
        let h = |s: &'static str, w: f32| label(tk, s).width(w);
        let mut c = column![row![h("Source", 110.0), h("Ideas", 60.0), h("Exps", 60.0), h("Scored", 70.0), h("Promoted", 80.0), h("Hit rate", 80.0), h("Accepted Δ", 100.0)].spacing(8)].spacing(4);
        for r in rows {
            let hr = r.hit_rate.map(|h| format!("{:.0}%", h * 100.0)).unwrap_or_else(|| "—".into());
            let n = |v: String, w: f32| num(tk, v).size(tk.small).width(w);
            c = c.push(row![small(tk, r.source.clone()).color(tk.text).width(110), n(r.ideas.to_string(), 60.0), n(r.experiments.to_string(), 60.0), n(r.scored.to_string(), 70.0), n(r.promoted.to_string(), 80.0), n(hr, 80.0), n(format!("{:+.4}", r.accepted_delta), 100.0)].spacing(8));
        }
        c.into()
    };
    let mut col = column![top, label(tk, "By source"), table(&rp.by_source)].spacing(10);
    if !rp.ab.is_empty() {
        col = col.push(row![label(tk, "Lane on vs off"), small(tk, "experiments dispatched while the lane was on or off")].spacing(8).align_y(Alignment::Center));
        col = col.push(table(&rp.ab));
    }
    if !rp.attribution.is_empty() {
        col = col.push(label(tk, "Question → ideas → experiments → Δ"));
        for a in rp.attribution.iter().take(20) {
            col = col.push(small(tk, a.clone()).color(tk.text));
        }
    }
    if !rp.toggles.is_empty() {
        let t: Vec<String> = rp.toggles.iter().map(|(ts, on)| format!("{} {}", if *on { "on" } else { "off" }, fmt::ago(ts, app.now))).collect();
        col = col.push(small(tk, format!("switched: {}", t.join(" · "))));
    }
    col = col.push(row![spacer(), secondary_btn(tk, "Copy the report", Some(Msg::Copy(rp.text.clone())))]);
    col.into()
}

fn research_ideas(app: &App, slug: &str) -> El<'static> {
    let tk = &app.tk;
    let intro = small(tk, "The research lane's ideas, each with its verified references and the pre-registered test.");
    let Some(ideas) = app.sx.store.ideas(slug) else { return column![intro, small(tk, "Loading…")].spacing(10).into() };
    let rs = im::research_ideas(ideas);
    let mut col = column![intro].spacing(10);
    if rs.is_empty() {
        col = col.push(small(tk, "No research ideas yet. The lane runs once at onboarding (priors), when the strategist asks a question with a decision hook, and on a stall."));
    }
    for it in rs {
        let mut c = column![row![num(tk, it.id.clone()).size(tk.small).color(tk.muted), word(tk, it.status.clone(), tk.muted), spacer(), small(tk, fmt::ago(&it.ts, app.now)).color(tk.faint)].spacing(8).align_y(Alignment::Center), title(tk, super::clip(&it.draft.text, 160))].spacing(6);
        if !it.draft.mechanism.is_empty() {
            c = c.push(row![label(tk, "Method").width(90), small(tk, super::clip(&it.draft.mechanism, 260)).color(tk.text)].spacing(8));
        }
        if !it.draft.test.is_empty() {
            c = c.push(row![label(tk, "Test").width(90), small(tk, super::clip(&it.draft.test, 260)).color(tk.text)].spacing(8));
        }
        let mut refs = row![label(tk, "Refs").width(90)].spacing(6).align_y(Alignment::Center);
        for r in &it.draft.refs {
            let (kind, id, url) = im::ref_link(r);
            let lbl = format!("{kind}:{}", super::clip(&id, 40));
            let el: El<'static> = match url {
                Some(u) => button(num(tk, lbl).size(tk.small).color(tk.link)).padding([1, 4]).style(theme::ghost(tk, false)).on_press(Msg::Link(hk_ui::Link::Url(u))).into(),
                None => num(tk, lbl).size(tk.small).color(tk.muted).into(),
            };
            refs = refs.push(el);
        }
        if it.draft.refs.is_empty() {
            refs = refs.push(small(tk, "none"));
        }
        c = c.push(refs);
        if let Some(e) = &it.exp {
            c = c.push(row![label(tk, "Result").width(90), button(num(tk, format!("{e} ›")).size(tk.small).color(tk.link)).padding([0, 4]).style(theme::ghost(tk, false)).on_press(super::c(super::CMsg::OpenExp(slug.to_string(), e.clone())))].spacing(8).align_y(Alignment::Center));
        }
        col = col.push(card(tk, None, c.into()));
    }
    col.into()
}

/// The priority picker (P1 most urgent … P5).
fn priority_pick<'a>(tk: &Tokens, cur: u8, on: fn(u8) -> IMsg) -> El<'a> {
    let opts: Vec<String> = (1..=5).map(|p| format!("P{p}")).collect();
    dropdown(tk, opts, Some(format!("P{cur}")), "Priority", 80, move |l| i(on(l.trim_start_matches('P').parse().unwrap_or(2))))
}
