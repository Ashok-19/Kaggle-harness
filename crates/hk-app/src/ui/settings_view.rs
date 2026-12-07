//! Settings: two panes (pages | rows), a search over every row (shared with the palette),
//! scroll-to and a highlight (link tint at 15 %, held 1.5 s, then a 150 ms fade). Every change
//! is applied live and saved to app.toml.

use super::*;
use crate::settings::{Kind, Row, PAGES, SCHEMA};
use iced::widget::{column, operation, text_input, toggler};
use iced::{Alignment, Length, Task};
use std::time::Duration;

const ROW_H: f32 = 68.0;
const ROW_GAP: f32 = 0.0;

/// The search-hit tint: held, then faded out over 150 ms (no fade with reduce-motion).
pub const HIT_HOLD: Duration = Duration::from_millis(1500);
pub const HIT_FADE_END: Duration = Duration::from_millis(1650);

/// The hit tint's alpha at `age` (0.15 → 0).
pub fn hit_alpha(age: Duration) -> f32 {
    if age <= HIT_HOLD {
        0.15
    } else if age >= HIT_FADE_END {
        0.0
    } else {
        let t = (age - HIT_HOLD).as_secs_f32() / (HIT_FADE_END - HIT_HOLD).as_secs_f32();
        // ease-out
        0.15 * (1.0 - t) * (1.0 - t)
    }
}

pub fn visible_rows(app: &App) -> Vec<&'static Row> {
    let q = app.sui.search.trim();
    if q.is_empty() {
        return SCHEMA.iter().filter(|r| r.page == app.sui.page).collect();
    }
    let mut v: Vec<(i64, &'static Row)> = SCHEMA.iter().filter_map(|r| crate::palette::fuzzy(q, r.label).map(|s| s + 100).or_else(|| crate::palette::fuzzy(q, r.help)).or_else(|| crate::palette::fuzzy(q, r.key).map(|s| s / 2)).map(|s| (s, r))).collect();
    v.sort_by(|a, b| b.0.cmp(&a.0));
    v.into_iter().map(|x| x.1).collect()
}

/// Scroll the rows pane so `key` is in view.
pub fn scroll_to(app: &App, key: &str) -> Task<Msg> {
    let rows = visible_rows(app);
    let i = rows.iter().position(|r| r.key == key).unwrap_or(0);
    operation::scroll_to(SETTINGS_SCROLL_ID, iced::widget::operation::AbsoluteOffset { x: None, y: Some((i as f32 * (ROW_H + ROW_GAP) - 80.0).max(0.0)) })
}

const SETTINGS_SCROLL_ID: &str = crate::app::SETTINGS_SCROLL;

fn control<'a>(app: &'a App, r: &'static Row) -> El<'a> {
    let tk = &app.tk;
    let cur = app.settings.get(r.key).unwrap_or_default();
    match r.kind {
        Kind::Bool => {
            let (on_c, off_c, knob) = (tk.text, tk.line_strong, tk.bg);
            toggler(cur == "true")
                .on_toggle(move |b| Msg::Set(r.key, b.to_string()))
                .size(18)
                .style(move |_, st| {
                    let on = matches!(st, iced::widget::toggler::Status::Active { is_toggled: true } | iced::widget::toggler::Status::Hovered { is_toggled: true });
                    iced::widget::toggler::Style {
                        background: iced::Background::Color(if on { on_c } else { off_c }),
                        background_border_width: 0.0,
                        background_border_color: iced::Color::TRANSPARENT,
                        foreground: iced::Background::Color(knob),
                        foreground_border_width: 0.0,
                        foreground_border_color: iced::Color::TRANSPARENT,
                        text_color: None,
                        border_radius: None,
                        padding_ratio: 0.1,
                    }
                })
                .into()
        }
        Kind::Choice(opts) => super::shell::segmented(tk, opts.iter().map(|o| (crate::fmt::cap(o), cur == *o, Some(Msg::Set(r.key, o.to_string())))).collect()),
        Kind::Int(lo, hi, step) => {
            let v: i64 = cur.parse().unwrap_or(lo);
            let shown = app.sui.edits.get(r.key).cloned().unwrap_or_else(|| cur.clone());
            row![
                icon_btn_sm(tk, Icon::Minus, format!("Decrease (min {lo})"), (v > lo).then(|| Msg::Set(r.key, (v - step).max(lo).to_string()))),
                text_input("", &shown).on_input(move |s| Msg::Edit(r.key, s)).on_submit(Msg::Commit(r.key)).font(tk.num_font).size(tk.size).width(64).padding([4, 8]).align_x(iced::alignment::Horizontal::Right).style(theme::input(tk)),
                icon_btn_sm(tk, Icon::Plus, format!("Increase (max {hi})"), (v < hi).then(|| Msg::Set(r.key, (v + step).min(hi).to_string()))),
            ]
            .spacing(4)
            .align_y(Alignment::Center)
            .into()
        }
        Kind::Text | Kind::Color => {
            let shown = app.sui.edits.get(r.key).cloned().unwrap_or_else(|| cur.clone());
            let mut rr = row![text_input("", &shown).on_input(move |s| Msg::Edit(r.key, s)).on_submit(Msg::Commit(r.key)).font(if r.kind == Kind::Color { tk.mono } else { tk.ui }).size(tk.size).width(200).padding([4, 8]).style(theme::input(tk))].spacing(8).align_y(Alignment::Center);
            if r.kind == Kind::Color {
                let c = crate::settings::parse_hex(&shown).map(|(r, g, b)| iced::Color::from_rgb8(r, g, b)).unwrap_or(tk.accent);
                rr = rr.push(container(Space::new()).width(20).height(20).style(theme::panel(c, tk.line_strong, theme::radius::KBD)));
            }
            if app.sui.edits.contains_key(r.key) {
                rr = rr.push(secondary_btn(tk, "Apply", Some(Msg::Commit(r.key))));
            }
            rr.into()
        }
        Kind::Service if r.key == "service.notify_away_only" => {
            let ns = match app.r.got.get(&crate::data::Key::Notify) {
                Some(crate::data::Got::Notify(n)) => n,
                _ => return small(tk, if app.vm.conn == crate::model::Conn::Connected { "Loading…" } else { "Needs the service" }).into(),
            };
            let can = app.vm.can_write() || app.vm.service.mock;
            let on = ns.away_only;
            let mut rr = row![super::shell::segmented(tk, vec![("On".into(), on, (can && !on).then_some(Msg::R(crate::data::RMsg::NotifyAway(true)))), ("Off".into(), !on, (can && on).then_some(Msg::R(crate::data::RMsg::NotifyAway(false))))])].spacing(8).align_y(Alignment::Center);
            if let Some(pr) = app.vm.presence.as_ref().filter(|p| p.held > 0) {
                rr = rr.push(small(tk, format!("{} held now", plural(pr.held as usize, "post", "posts"))));
            }
            rr.into()
        }
        Kind::Service if r.key == "service.notify_desktop" || r.key == "service.notify_sound" => {
            // Kept by the service (`notify.settings`): it sends the notifications, app or not.
            let ns = match app.r.got.get(&crate::data::Key::Notify) {
                Some(crate::data::Got::Notify(n)) => Some(n),
                _ => None,
            };
            let Some(ns) = ns else {
                let why = match app.r.err.get(&crate::data::Key::Notify) {
                    Some(e) => e.clone(),
                    None if app.vm.conn == crate::model::Conn::Connected => "Loading…".into(),
                    None => "Needs the service".into(),
                };
                return small(tk, why).into();
            };
            let desktop = r.key == "service.notify_desktop";
            let cur = if desktop { serde_json::to_value(ns.desktop) } else { serde_json::to_value(ns.sound) }.ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default();
            let opts: &[&str] = if desktop { &["pings", "pings+posts", "off"] } else { &["off", "soft"] };
            let can = app.vm.can_write();
            let items = opts
                .iter()
                .map(|o| {
                    let on = cur == *o;
                    let msg = if desktop { crate::data::RMsg::NotifyDesktop(o.to_string()) } else { crate::data::RMsg::NotifySound(o.to_string()) };
                    (crate::fmt::cap(&o.replace('+', " + ")), on, (can && !on).then_some(Msg::R(msg)))
                })
                .collect();
            let mut rr = row![super::shell::segmented(tk, items)].spacing(8).align_y(Alignment::Center);
            if !can {
                rr = rr.push(small(tk, if app.vm.service.mock { "Read-only (mock)" } else { "Needs the service" }));
            }
            rr.into()
        }
        Kind::Service => {
            let notify_quiet = match app.r.got.get(&crate::data::Key::Notify) {
                Some(crate::data::Got::Notify(n)) => Some(n.quiet.clone().unwrap_or_default()),
                _ => None,
            };
            let cur = notify_quiet.or_else(|| app.vm.secrets.as_ref().and_then(|s| s.slack.quiet.clone())).unwrap_or_default();
            let shown = app.sui.quiet.clone().unwrap_or(cur);
            let can = app.vm.can_write();
            let mut rr = row![text_input("22:00-07:00", &shown).on_input_maybe(can.then_some(Msg::QuietEdit as fn(String) -> Msg)).on_submit(Msg::QuietCommit).font(tk.num_font).size(tk.size).width(160).padding([4, 8]).style(theme::input(tk))].spacing(8).align_y(Alignment::Center);
            if app.sui.quiet.is_some() {
                rr = rr.push(secondary_btn(tk, "Save", Some(Msg::QuietCommit)));
            }
            if !can {
                rr = rr.push(small(tk, if app.vm.service.mock { "Read-only (mock)" } else { "Needs the service" }));
            }
            rr.into()
        }
    }
}

fn row_view<'a>(app: &'a App, r: &'static Row, show_page: bool, cursor: bool) -> El<'a> {
    let tk = &app.tk;
    let a = app.sui.highlight.filter(|(k, _)| *k == r.key).map(|(_, t)| hit_alpha(t.elapsed())).unwrap_or(0.0);
    let mut lab = column![txt(tk, r.label)].spacing(2);
    // Rows have a fixed height (scroll_to depends on it): the help is one clipped line, the
    // full text in a tooltip when it may not fit.
    let help_s = if show_page { format!("{} · {}", r.page, r.help) } else { r.help.to_string() };
    let help = container(small(tk, help_s.clone()).wrapping(iced::widget::text::Wrapping::None)).width(Length::Fill).clip(true);
    lab = lab.push(if help_s.chars().count() > 60 { tip(tk, help, help_s, iced::widget::tooltip::Position::Bottom) } else { help.into() });
    let line = row![lab.width(Length::Fill), control(app, r)].spacing(16).align_y(Alignment::Center);
    let bgc = theme::alpha(tk.link, a);
    let bc = if cursor { tk.focus } else { iced::Color::TRANSPARENT };
    let body = container(line).padding([0, 12]).height(ROW_H - 1.0).width(Length::Fill).align_y(Alignment::Center).clip(true).style(move |_| iced::widget::container::Style { background: Some(iced::Background::Color(bgc)), border: iced::Border { color: bc, width: if cursor { 2.0 } else { 0.0 }, radius: theme::radius::BTN.into() }, ..Default::default() });
    column![body, hairline(tk)].into()
}

fn extra(app: &App) -> Option<El<'_>> {
    let tk = &app.tk;
    if !app.sui.search.trim().is_empty() {
        return None;
    }
    match app.sui.page {
        "Compute" => Some(super::compute_view::config(app)),
        "Keyboard" => {
            let km = &app.keymap;
            let mut col = column![row![section(tk, "Bindings"), spacer(), link(tk, "Open keymap.toml", Some(Msg::OpenPath(crate::paths::keymap_file()))), gap(12.0), secondary_btn(tk, "Reload", Some(Msg::ReloadKeymap))].spacing(8).align_y(Alignment::Center)].spacing(0);
            for p in &km.problems {
                col = col.push(small(tk, p.clone()).color(tk.red));
            }
            for c in km.conflicts() {
                col = col.push(small(tk, format!("Conflict: {c}")).color(tk.red));
            }
            for (id, lbl, group) in crate::keymap::ACTIONS {
                let keys = km.keys_for(id);
                col = col.push(hairline(tk));
                let k: El<'_> = if keys.is_empty() { small(tk, "—").into() } else { super::keys(tk, &keys.join(" · ")) };
                col = col.push(container(row![small(tk, *group).width(110), txt(tk, *lbl).width(Length::Fill), k].spacing(10).align_y(Alignment::Center)).padding([7, 0]));
            }
            Some(col.into())
        }
        "Service" => {
            let s = &app.vm.service;
            let mut col = column![
                row![label(tk, "State"), txt(tk, super::shell::pill_label(app)).font(medium(tk.ui)).color(super::shell::pill_color_mock(tk, s.state, s.held, s.mock))].spacing(10).align_y(Alignment::Center),
                small(tk, s.detail.clone()),
                small(tk, format!("Control socket: {}", if app.custom_socket { "custom (--socket); service control is off" } else { "$XDG_RUNTIME_DIR/hk/ctl.sock" })),
            ]
            .spacing(6);
            let mut actions = row![].spacing(8);
            if !s.custom_socket {
                for a in crate::service::Action::for_state(s.state, s.held) {
                    actions = actions.push(secondary_btn(tk, a.label(), Some(Msg::Service(a))));
                }
                if s.held && s.state == crate::model::ServiceState::Running {
                    actions = actions.push(primary_btn(tk, "Start dispatching", Some(Msg::Release)));
                }
            }
            actions = actions.push(secondary_btn(tk, "Logs", (!s.custom_socket).then_some(Msg::ShowLogs)));
            actions = actions.push(secondary_btn(tk, "Copy diagnostics", Some(Msg::CopyDiagnostics)));
            col = col.push(actions);
            col = col.push(small(tk, "The unit is never enabled: nothing starts at login or boot."));
            Some(col.into())
        }
        "Models" => {
            use crate::data::{Got, Key, RMsg};
            let can = app.vm.can_write();
            let mut col = column![
                section(tk, "Role defaults"),
                small(tk, "Model, effort and turns each role runs with, for every competition that doesn't set its own (a competition's Settings tab). Kept by the service in roles.json; raising a model, effort or turns asks to confirm."),
            ]
            .spacing(10);
            match app.r.got.get(&Key::Roles) {
                Some(Got::Roles(v)) => {
                    let s = crate::compset::settings_of_roles(&v.roles);
                    col = col.push(super::role_picker::roles_list(app, "", &v.roles, &s, &app.r.roles_edit, can));
                    let n = app.r.roles_edit.iter().filter(|(k, val)| val.trim() != crate::compset::current(&s, k).trim()).count();
                    let msg = |m: RMsg| Some(Msg::R(m));
                    col = col.push(row![if can { small(tk, if n == 0 { "No changes".to_string() } else { plural(n, "change", "changes") }) } else { small(tk, format!("Changes are off: {}.", app.ro_reason())) }, spacer(), secondary_btn(tk, "Reset", if n > 0 { msg(RMsg::RolesReset) } else { None }), primary_btn(tk, "Save", if can && n > 0 { msg(RMsg::RolesSave) } else { None })].spacing(8).align_y(Alignment::Center));
                }
                _ => col = col.push(small(tk, match app.r.err.get(&Key::Roles) {
                    Some(e) => format!("The role defaults could not be read: {e}"),
                    None => "Reading the role defaults…".to_string(),
                })),
            }
            Some(col.into())
        }
        "Setup" => Some(column![small(tk, "Checks for Claude, Kaggle, gh, bwrap and Python 3.13; Slack; GitHub per competition."), primary_btn(tk, "Open the setup wizard", Some(Msg::Nav(crate::app::Route::Setup)))].spacing(10).into()),
        "Appearance" => Some(column![row![link(tk, "Open the themes folder", Some(Msg::OpenPath(crate::paths::themes_dir()))), home_path(tk, &crate::paths::themes_dir(), 44)].spacing(10).align_y(Alignment::Center), small(tk, "themes/<theme>.toml may override any colour token.")].spacing(4).into()),
        _ => None,
    }
}

pub fn view(app: &App) -> El<'_> {
    let tk = &app.tk;
    let search = text_input("Search settings", &app.sui.search).id(crate::app::SEARCH_ID).on_input(Msg::SettingsSearch).icon(iced::widget::text_input::Icon { font: crate::icons::FONT, code_point: Icon::Search.char(), size: Some(14.0.into()), spacing: 8.0, side: iced::widget::text_input::Side::Left }).font(tk.ui).size(tk.size).padding([6, 10]).style(theme::input(tk));
    let mut pages = column![search, vgap(8.0)].spacing(2);
    for p in PAGES {
        let on = app.sui.search.trim().is_empty() && app.sui.page == *p;
        pages = pages.push(button(container(text(*p).font(tk.ui).size(tk.size).color(tk.text)).center_y(Length::Fill)).width(Length::Fill).height(theme::space::NAV_ROW - 4.0).padding([0, 10]).style(theme::row_style(tk, on, false)).on_press(Msg::SettingsPage(p)));
    }
    let left = container(pages).width(230).padding(pad(24.0, 12.0, 12.0, 16.0)).height(Length::Fill);

    let rows = visible_rows(app);
    let searching = !app.sui.search.trim().is_empty();
    let title = if searching { plural(rows.len(), "result", "results") } else { app.sui.page.to_string() };
    let mut col = column![heading(app_tk(app), title), vgap(12.0), hairline(tk)].spacing(ROW_GAP);
    for (i, r) in rows.iter().enumerate() {
        col = col.push(row_view(app, r, searching, app.cursor == Some(i)));
    }
    if rows.is_empty() && searching {
        col = col.push(empty_state(tk, Icon::Search, "No setting matches.", None));
    }
    if let Some(e) = extra(app) {
        col = col.push(vgap(24.0));
        col = col.push(e);
    }
    // The file itself: a link at the foot of the list.
    col = col.push(vgap(24.0));
    col = col.push(row![link(tk, "Open app.toml", Some(Msg::OpenPath(crate::paths::settings_file()))), home_path(tk, &crate::paths::settings_file(), 44)].spacing(10).align_y(Alignment::Center));
    col = col.push(small(tk, "Every setting lives there; edits apply live."));
    let right = scroll(tk, container(col.max_width(theme::space::COLUMN)).padding(pad(32.0, 24.0, 48.0, 24.0))).id(SETTINGS_SCROLL_ID).height(Length::Fill).width(Length::Fill);
    row![left, vline(tk), right].height(Length::Fill).into()
}

fn app_tk(app: &App) -> &Tokens {
    &app.tk
}
