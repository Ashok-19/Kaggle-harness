//! The model / effort / fast-mode picker per role (docs/app-visual.md §4), shaped like Claude
//! Code's: the four featured models, "More models", an Effort list and the fast-mode switch.
//! Fast mode is LOCKED in this release ("not allowed: zero extra spend"): the switch is shown,
//! disabled, and nothing can send it.
//!
//! One list serves both scopes: a competition's settings tab (scope = its slug, edits in
//! `cs_edit`) and Settings › Models (scope = "", the global defaults, edits in `roles_edit`).
//! The service checks every choice again (`roles::validate`).

use super::*;
use crate::compset::{self as cs, shown};
use crate::data::RMsg;
use hk_proto::models::{self as cat, RoleRow};
use iced::widget::{column, text_input};
use iced::{Alignment, Length};
use std::collections::BTreeMap;

fn r(x: RMsg) -> Msg {
    Msg::R(x)
}

pub fn effort_word(e: &str) -> &'static str {
    match e {
        "low" => "Low",
        "medium" => "Medium",
        "high" => "High",
        "xhigh" => "Extra high",
        "max" => "Max",
        _ => "—",
    }
}

/// The rows of `scope`: each role's model and effort (a button opening the picker), its turns,
/// where the values come from, and Reset.
pub fn roles_list<'a>(app: &'a App, scope: &str, rows: &'a [RoleRow], settings: &p::CompSettings, edits: &BTreeMap<String, String>, can: bool) -> El<'a> {
    let tk = &app.tk;
    let h = |s: &'static str, w: Length| label(tk, s).width(w);
    let mut col = column![row![h("Role", Length::FillPortion(5)), h("Model and effort", Length::FillPortion(6)), h("Max turns", Length::FillPortion(2)), h("From", Length::FillPortion(3))].spacing(8)].spacing(8);
    for row_ in rows {
        let role = row_.role.as_str();
        let key = |f: &str| format!("{role}.{f}");
        let changed = |f: &str| edits.get(&key(f)).is_some_and(|v| v.trim() != cs::current(settings, &key(f)).trim());
        let any = ["model", "effort", "max_turns", "inherit"].iter().any(|f| changed(f));
        let model = shown(settings, edits, &key("model"));
        let effort = shown(settings, edits, &key("effort"));
        let reset = edits.get(&key("inherit")).is_some_and(|v| v == "true");
        let name = txt(tk, row_.label.clone()).size(tk.size).color(if any { tk.text } else { tk.text2 });
        let name = if any { name.font(medium(tk.ui)) } else { name };
        let left = column![name, small(tk, row_.help.clone())].spacing(1).width(Length::FillPortion(5));
        let open = app.r.role_pick.as_ref().is_some_and(|(s, rl)| s == scope && rl == role);
        let btn_label = if reset { "Default (on save)".to_string() } else { format!("{} · {}", cat::display(&model), effort_word(&effort)) };
        let chev = if open { Icon::ChevronUp } else { Icon::ChevronDown };
        let pick_msg = can.then(|| r(RMsg::RolePick(if open { None } else { Some((scope.to_string(), role.to_string())) })));
        let pick = button(row![container(txt(tk, btn_label).size(tk.size).wrapping(text::Wrapping::None)).width(Length::Fill).clip(true), icon_c(chev, 12.0, tk.muted)].spacing(6).align_y(Alignment::Center))
            .width(Length::Fill)
            .padding([4, 10])
            .style(theme::ghost(tk, open))
            .on_press_maybe(pick_msg);
        let turns: El<'a> = match row_.max_turns {
            None => small(tk, "—").into(),
            Some(t) if row_.fixed_turns => small(tk, format!("{t} (fixed)")).into(),
            Some(_) => {
                let v = shown(settings, edits, &key("max_turns"));
                let sc = scope.to_string();
                let k = key("max_turns");
                text_input("40", &v).on_input_maybe(can.then(|| move |x: String| r(RMsg::RoleEdit(sc.clone(), k.clone(), x)))).font(tk.num_font).size(tk.size).padding([5, 8]).width(72).style(theme::input(tk)).into()
            }
        };
        // "From": where the model comes from; Reset drops this scope's override.
        let src = row_.source.get("model").cloned().unwrap_or_default();
        let mine = if scope.is_empty() { "global" } else { "comp" };
        let overridden = row_.source.values().any(|s| s == mine);
        let mut from = column![small(tk, cs::source_word(&src))].spacing(2);
        if overridden && can && !reset {
            from = from.push(link(tk, if scope.is_empty() { "Reset to built-in" } else { "Reset to global" }, Some(r(RMsg::RoleEdit(scope.to_string(), key("inherit"), "true".into())))));
        }
        col = col.push(row![left, container(pick).width(Length::FillPortion(6)), container(turns).width(Length::FillPortion(2)), container(from).width(Length::FillPortion(3))].spacing(8).align_y(Alignment::Center));
        if open {
            col = col.push(container(panel(app, scope, role, &model, &effort)).padding(pad(0.0, 0.0, 4.0, 0.0)));
        }
    }
    col.into()
}

/// The picker itself (shown under its row).
fn panel<'a>(app: &'a App, scope: &str, role: &str, model: &str, effort: &str) -> El<'a> {
    let tk = &app.tk;
    let def = cat::role(role).map(|d| d.model).unwrap_or("");
    let cur = cat::lookup(model).map(|m| m.id);
    let def_id = cat::lookup(def).map(|m| m.id);
    let item = |m: &'static cat::Model| -> El<'a> {
        let on = cur == Some(m.id);
        let l = if def_id == Some(m.id) { format!("{} (default)", m.label) } else { m.label.to_string() };
        let check: El<'a> = if on { icon_c(Icon::Check, 14.0, tk.text).into() } else { Space::new().into() };
        let msg = r(RMsg::RoleChoose(scope.to_string(), role.to_string(), Some(m.id.to_string()), None));
        button(row![txt(tk, l).size(tk.size), spacer(), container(check).width(16)].align_y(Alignment::Center)).width(Length::Fill).padding([6, 10]).style(theme::ghost(tk, false)).on_press(msg).into()
    };
    let mut col = column![].spacing(0);
    for m in cat::MODELS.iter().filter(|m| m.featured) {
        col = col.push(item(m));
    }
    let more = app.r.role_pick_more;
    col = col.push(button(row![txt(tk, "More models").size(tk.size), spacer(), icon_c(if more { Icon::ChevronDown } else { Icon::ChevronRight }, 12.0, tk.muted)].align_y(Alignment::Center)).width(Length::Fill).padding([6, 10]).style(theme::ghost(tk, more)).on_press(r(RMsg::RolePickMore(!more))));
    if more {
        let mut sub = column![].spacing(0);
        for m in cat::MODELS.iter().filter(|m| !m.featured) {
            sub = sub.push(item(m));
        }
        col = col.push(container(sub).padding(pad(0.0, 0.0, 0.0, 16.0)));
    }
    col = col.push(container(hairline(tk)).padding([4, 0]));
    let eo = app.r.role_pick_effort;
    col = col.push(button(row![txt(tk, "Effort").size(tk.size), spacer(), small(tk, effort_word(effort)), icon_c(if eo { Icon::ChevronDown } else { Icon::ChevronRight }, 12.0, tk.muted)].spacing(6).align_y(Alignment::Center)).width(Length::Fill).padding([6, 10]).style(theme::ghost(tk, eo)).on_press(r(RMsg::RolePickEffort(!eo))));
    if eo {
        let items = cat::EFFORTS
            .iter()
            .map(|e| {
                let ok = cat::effort_ok(model, e);
                (effort_word(e).to_string(), *e == effort, ok.then(|| r(RMsg::RoleChoose(scope.to_string(), role.to_string(), None, Some(e.to_string())))))
            })
            .collect();
        let mut eff = column![super::shell::segmented(tk, items)].spacing(4);
        if cat::EFFORTS.iter().any(|e| !cat::effort_ok(model, e)) {
            eff = eff.push(small(tk, format!("{} doesn't take Extra high.", cat::display(model))));
        }
        eff = eff.push(small(tk, "Thinking follows effort on current models."));
        col = col.push(container(eff).padding(pad(2.0, 10.0, 6.0, 10.0)));
    }
    col = col.push(container(hairline(tk)).padding([4, 0]));
    // Fast mode: shown, locked. Nothing in the app or the service can turn it on.
    let supported = cat::lookup(model).is_some_and(|m| m.fast);
    let fast = super::shell::segmented(tk, vec![("Off".into(), true, None), ("On".into(), false, None)]);
    let locked = crate::fmt::cap(cat::FAST_LOCKED);
    let why = if supported { format!("{locked}. Fast mode bills usage credits.") } else { format!("{locked}. {} has no fast mode.", cat::display(model)) };
    col = col.push(container(row![column![txt(tk, "Enable fast mode").size(tk.size), small(tk, why)].spacing(1).width(Length::Fill), fast].spacing(8).align_y(Alignment::Center)).padding([6, 10]));
    container(col).padding(6).width(Length::Fill).max_width(420).style(theme::floating(tk)).into()
}

use hk_proto as p;
