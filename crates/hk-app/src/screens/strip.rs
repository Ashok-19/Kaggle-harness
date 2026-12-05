//! Decision strips (docs/ui-ia-plan.md §R.2 #1, #2, #8): the Overview's "Needs your
//! decision" rows and a competition's one-line strip.
//!
//! - Ordered like Needs you (held decisions, then by due time, then newest).
//! - No one-click Apply anywhere here: a plan change gets Veto (it reduces autonomy) and
//!   "Review ›" (Needs you, with the bet, gain, why and evidence); irreversible kinds get only
//!   "Review ›". A held decision shows "Approved · applies in N s" with Undo.
//! - A due time already passed or under an hour away is drawn in the warning colour.

use super::gates_model::{self as gm, GateVm};
use super::{c, g, CMsg, GMsg};
use crate::app::{App, Msg};
use crate::fmt;
use crate::theme;
use crate::ui::*;
use iced::widget::{button, column, container, row, text};
use iced::{Alignment, Length};

/// How many decisions the Overview lists before "See all".
pub const OVERVIEW_ROWS: usize = 3;

fn due_color(app: &App, v: &GateVm) -> iced::Color {
    match v.due.as_deref().and_then(|d| fmt::secs_until(d, app.now)) {
        Some(s) if s < 3600 => app.tk.warn,
        _ => app.tk.muted,
    }
}

/// "applies in 3h 11m" / "deadline in 2d 19h" (short, for one-line strips).
pub fn due_short(app: &App, v: &GateVm) -> Option<String> {
    let cd = fmt::countdown(v.due.as_deref()?, app.now)?;
    Some(match (v.auto_apply, cd == "due") {
        (true, true) => "applies now".into(),
        (true, false) => format!("applies in {cd}"),
        (false, true) => "deadline passed".into(),
        (false, false) => format!("deadline in {cd}"),
    })
}

/// The buttons of a strip row: the held state with Undo, Veto + Review for plan changes,
/// Review alone otherwise.
fn actions<'a>(app: &'a App, v: &GateVm) -> El<'a> {
    let tk = &app.tk;
    if let Some((dec, until, _)) = &v.pending {
        let secs = fmt::secs_until(until, app.now).unwrap_or(0).max(0);
        let word = if dec == "approve" { "Approved" } else { "Rejected" };
        return row![small(tk, format!("{word} · applies in {secs} s")).color(tk.text2), secondary_btn(tk, "Undo", Some(Msg::Act("undo".into())))].spacing(8).align_y(Alignment::Center).into();
    }
    let mut r = row![].spacing(8).align_y(Alignment::Center);
    let busy = app.sx.deciding.contains(&(v.slug.clone(), v.id.clone()));
    if v.kind == "plan_diff" && !v.irreversible {
        let can = app.vm.can_write() && !busy;
        r = r.push(tip(tk, secondary_btn(tk, "Veto", can.then(|| g(GMsg::Plan(v.slug.clone(), v.id.clone(), false)))), "Veto: the plan stays as it is".into(), iced::widget::tooltip::Position::Top));
    }
    r = r.push(tip(tk, text_btn(tk, "Review ›", Some(g(GMsg::Review(v.slug.clone(), v.id.clone())))), "Open it in Needs you: the whole case, then decide".into(), iced::widget::tooltip::Position::Top));
    r.into()
}

/// One strip row: "Plan change · titanic · applies in 3h 11m      [Veto] Review ›".
fn strip_row<'a>(app: &'a App, v: GateVm, show_slug: bool) -> El<'a> {
    let tk = &app.tk;
    let mut left = row![txt(tk, v.head.clone()).font(medium(tk.ui))].spacing(6).align_y(Alignment::Center);
    if show_slug {
        let name = app.vm.comp(&v.slug).map(|c| c.name.clone()).unwrap_or_else(|| v.slug.clone());
        left = left.push(small(tk, format!("· {name}")));
    }
    if let Some(d) = due_short(app, &v) {
        left = left.push(num(tk, format!("· {d}")).size(tk.small).color(due_color(app, &v)));
    }
    if v.irreversible {
        left = left.push(tag(tk, "Irreversible", tk.warn));
    }
    container(row![container(left).width(Length::Fill).clip(true), actions(app, &v)].spacing(12).align_y(Alignment::Center)).padding([6, 12]).width(Length::Fill).into()
}

/// The Overview's "Needs your decision" card (None when nothing waits).
pub fn overview(app: &App) -> Option<El<'_>> {
    let tk = &app.tk;
    let gates = super::needs::gates(app, None);
    if gates.is_empty() {
        return None;
    }
    let mut col = column![container(row![label(tk, "Needs your decision"), num(tk, gates.len().to_string()).size(tk.label).color(tk.muted)].spacing(6)).padding(pad(10.0, 12.0, 2.0, 12.0))].spacing(0);
    for gv in gates.iter().take(OVERVIEW_ROWS) {
        col = col.push(strip_row(app, gm::gate_vm(gv), true));
    }
    if gates.len() > OVERVIEW_ROWS {
        col = col.push(container(row![spacer(), text_btn(tk, format!("See all {} in Needs you ›", gates.len()), Some(Msg::Nav(crate::app::Route::NeedsYou)))]).padding(pad(0.0, 8.0, 6.0, 8.0)));
    }
    Some(container(col.padding(pad(0.0, 0.0, 6.0, 0.0))).width(Length::Fill).style(theme::card(tk)).into())
}

/// "All clear · next deadline titanic in 12d" (Overview, when nothing waits).
pub fn all_clear(app: &App) -> El<'_> {
    let tk = &app.tk;
    let next = app.vm.comps.iter().filter(|c| !c.meta.archived).filter_map(|c| c.deadline.as_deref().and_then(|d| fmt::secs_until(d, app.now)).filter(|s| *s > 0).map(|s| (s, c))).min_by_key(|x| x.0);
    let line = match next {
        Some((s, c)) => format!("All clear · next deadline {} in {}", c.name, fmt::span(s)),
        None => "All clear".to_string(),
    };
    row![icon_c(Icon::CircleCheck, 16.0, tk.good), small(tk, line).color(tk.text2)].spacing(8).align_y(Alignment::Center).into()
}

/// A competition's strip off Live: one line ("7 decisions · next: Plan change, applies in
/// 3h ›") that expands on click to the next decision's box. None when nothing waits.
pub fn comp_line<'a>(app: &'a App, slug: &str) -> Option<El<'a>> {
    let tk = &app.tk;
    let gates = super::needs::gates(app, Some(slug));
    let first = gm::gate_vm(gates.first()?);
    if app.sx.comp.strip_open {
        let boxed = super::comp::gate_box(app, &first, gates.len().saturating_sub(1));
        return Some(column![boxed, row![spacer(), text_btn(tk, "Collapse", Some(c(CMsg::Strip)))]].spacing(2).into());
    }
    let n = plural(gates.len(), "decision", "decisions");
    let next = match due_short(app, &first) {
        Some(d) => format!("next: {}, {d}", first.head),
        None => format!("next: {}", first.head),
    };
    let fg = due_color(app, &first);
    let r = row![icon_c(Icon::Inbox, 14.0, tk.info), text(n).font(medium(tk.ui)).size(tk.small).color(tk.text), text(format!("· {next}")).font(tk.ui).size(tk.small).color(if fg == tk.warn { fg } else { tk.text2 }), spacer(), icon_c(Icon::ChevronDown, 12.0, tk.muted)].spacing(8).align_y(Alignment::Center);
    Some(button(container(r).center_y(Length::Fill)).width(Length::Fill).height(32).padding([0, 12]).style(theme::row_style(tk, false, false)).on_press(c(CMsg::Strip)).into())
}
