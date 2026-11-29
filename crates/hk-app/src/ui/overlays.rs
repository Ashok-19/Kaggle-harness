//! Overlays above the shell: menus, the palette, the `?` cheat sheet, confirmation dialogs
//! (before/after), the logs dialog and toasts with undo.

use super::*;
use crate::app::{Menu, Snooze, Tone};
use crate::model::ServiceState;
use crate::palette::Kind;
use crate::service::Action;
use iced::widget::{center, column, mouse_area, opaque, text_input};
use iced::{Alignment, Length};

/// Toasts shown at once (the newest).
pub const MAX_TOASTS: usize = 3;

pub fn layers(app: &App) -> Vec<El<'_>> {
    let mut v = vec![];
    if let Some(m) = &app.menu {
        v.push(menu(app, m));
    }
    if !app.toasts.is_empty() {
        v.push(toasts(app));
    }
    if app.cheatsheet {
        v.push(modal(app, cheatsheet(app), Msg::Cheatsheet(false)));
    }
    if let Some(l) = &app.logs {
        v.push(modal(app, logs(app, l), Msg::CloseLogs));
    }
    if app.confirm.is_some() {
        v.push(modal(app, confirm(app), Msg::Confirm(false)));
    }
    if app.palette.is_some() {
        v.push(palette(app));
    }
    v
}

fn scrim<'a>(app: &App, close: Msg) -> El<'a> {
    let c = app.tk.scrim;
    opaque(mouse_area(container(Space::new()).width(Length::Fill).height(Length::Fill).style(theme::bg(c))).on_press(close))
}

fn modal<'a>(app: &'a App, panel: El<'a>, close: Msg) -> El<'a> {
    stack![scrim(app, close), center(opaque(panel))].into()
}

pub fn menu_item<'a>(tk: &Tokens, label_s: String, hint: Option<String>, msg: Option<Msg>) -> El<'a> {
    let enabled = msg.is_some();
    let fg = if enabled { tk.text } else { theme::alpha(tk.text, 0.4) };
    let mut r = row![text(label_s).font(tk.ui).size(tk.size).color(fg).wrapping(text::Wrapping::None)].spacing(12).align_y(Alignment::Center);
    if let Some(h) = hint {
        r = r.push(spacer());
        r = r.push(small(tk, h).color(tk.muted));
    }
    not_allowed(button(r).width(Length::Fill).padding([6, 10]).style(theme::ghost(tk, false)).on_press_maybe(msg), enabled)
}

fn sep<'a>(tk: &Tokens) -> El<'a> {
    container(hairline(tk)).padding([4, 4]).into()
}

/// The ⋯ menu of a competition (also used inline by the sidebar).
pub fn comp_menu<'a>(app: &'a App, slug: &str) -> El<'a> {
    let tk = &app.tk;
    let km = &app.keymap;
    let Some(c) = app.vm.comp(slug) else { return Space::new().into() };
    let s = c.slug.clone();
    let can = app.vm.can_write();
    let meta_ok = can || app.vm.service.mock; // app metadata works on the mock too
    let paused = c.activity == "paused";
    let mut col = column![
        menu_item(tk, if paused { "Resume".into() } else { "Pause".into() }, km.hint("comp.pause"), can.then(|| Msg::Pause(s.clone(), !paused))),
        menu_item(tk, "Rename…".into(), km.hint("comp.rename"), meta_ok.then(|| Msg::RenameStart(s.clone()))),
        menu_item(tk, if c.meta.pinned { "Unpin".into() } else { "Pin".into() }, None, meta_ok.then(|| Msg::Pin(s.clone(), !c.meta.pinned))),
        menu_item(tk, "Move up".into(), km.hint("comp.move_up"), meta_ok.then(|| Msg::MoveComp(s.clone(), -1))),
        menu_item(tk, "Move down".into(), km.hint("comp.move_down"), meta_ok.then(|| Msg::MoveComp(s.clone(), 1))),
        sep(tk),
        menu_item(tk, if c.meta.muted { "Unmute".into() } else { "Mute".into() }, None, meta_ok.then(|| Msg::Mute(s.clone(), !c.meta.muted))),
        menu_item(tk, "Snooze 1 hour".into(), None, meta_ok.then(|| Msg::Snooze(s.clone(), Snooze::Hour))),
        menu_item(tk, "Snooze until morning".into(), None, meta_ok.then(|| Msg::Snooze(s.clone(), Snooze::Morning))),
    ]
    .spacing(0);
    if c.meta.snooze_until.is_some() {
        col = col.push(menu_item(tk, "End snooze".into(), None, meta_ok.then(|| Msg::Snooze(s.clone(), Snooze::Off))));
    }
    col = col.push(sep(tk));
    col = col.push(menu_item(tk, if c.meta.archived { "Unarchive".into() } else { "Archive (read-only)".into() }, None, meta_ok.then(|| Msg::Archive(s.clone(), !c.meta.archived))));
    col = col.push(menu_item(tk, "Copy slug".into(), None, Some(Msg::Copy(s.clone()))));
    container(col).padding(4).width(250).style(theme::floating(tk)).into()
}

fn service_menu(app: &App) -> El<'_> {
    let tk = &app.tk;
    let s = &app.vm.service;
    let mut col = column![container(column![txt(tk, super::shell::pill_label(app)).font(medium(tk.ui)), small(tk, s.detail.clone())].spacing(2)).padding([6, 10])].spacing(0);
    col = col.push(sep(tk));
    if s.custom_socket {
        col = col.push(container(small(tk, "Custom socket (--socket): service control is off.")).padding([6, 10]));
    } else {
        if s.held && s.state == ServiceState::Running {
            col = col.push(menu_item(tk, "Start dispatching (release hold)".into(), None, Some(Msg::Release)));
        }
        for a in Action::for_state(s.state, s.held) {
            col = col.push(menu_item(tk, a.label().into(), None, Some(Msg::Service(a))));
        }
        if s.other_build && s.state == ServiceState::Running {
            col = col.push(menu_item(tk, "Upgrade (the service runs another build)".into(), None, Some(Msg::Service(Action::Upgrade))));
        }
        col = col.push(sep(tk));
        col = col.push(menu_item(tk, "Logs…".into(), None, Some(Msg::ShowLogs)));
    }
    col = col.push(menu_item(tk, "Copy diagnostics".into(), None, Some(Msg::CopyDiagnostics)));
    col = col.push(menu_item(tk, "Reconnect".into(), None, (app.vm.conn != crate::model::Conn::Connected).then_some(Msg::Reconnect)));
    container(col).padding(4).width(300).style(theme::floating(tk)).into()
}

fn menu<'a>(app: &'a App, m: &'a Menu) -> El<'a> {
    let close = mouse_area(container(Space::new()).width(Length::Fill).height(Length::Fill)).on_press(Msg::Menu(None)).on_right_press(Msg::Menu(None));
    let inline_side = app.layout.sidebar_visible && !app.layout.right_expanded && app.size.width >= super::shell::SIDEBAR_OVERLAY_BELOW;
    let sb = if inline_side { app.layout.sidebar_width + 7.0 } else { 0.0 };
    let placed: El<'a> = match m {
        // Under the title (which starts after the sidebar).
        Menu::Actions => container(crate::screens::comp::actions_menu(app)).padding(pad(48.0, 0.0, 0.0, sb + 8.0)).into(),
        // Above the composer, at the left edge of the column.
        Menu::Slash => {
            let pane = match app.right_pane() {
                Some(_) if !app.layout.right_expanded => app.layout.right_width.max(super::shell::PANE_MIN) + 7.0,
                _ => 0.0,
            };
            let menu_c = container(row![crate::screens::comp::actions_menu(app), spacer()]).max_width(app.settings.transcript_column());
            container(container(menu_c).padding([0.0, theme::space::GUTTER]).center_x(Length::Fill)).padding(pad(0.0, pane, 112.0, sb)).align_bottom(Length::Fill).into()
        }
        Menu::Service => container(service_menu(app)).padding(pad(0.0, 0.0, 120.0, 10.0)).align_bottom(Length::Fill).into(),
        // Competition menus open inline under their sidebar row (see shell::comp_row).
        Menu::Comp(_) | Menu::Snooze(_) => return Space::new().into(),
    };
    stack![close, placed].into()
}

fn kind_icon(k: Kind) -> Icon {
    match k {
        Kind::Competition => Icon::Flag,
        Kind::Action => Icon::Command,
        Kind::Setting => Icon::Settings,
        Kind::Experiment => Icon::Flask,
        Kind::Idea => Icon::Lightbulb,
        Kind::Screen => Icon::ChevronRight,
    }
}

fn kind_group(k: Kind) -> &'static str {
    match k {
        Kind::Competition => "Competitions",
        Kind::Action => "Actions",
        Kind::Setting => "Settings",
        Kind::Experiment => "Experiments",
        Kind::Idea => "Ideas",
        Kind::Screen => "Go to",
    }
}

fn palette(app: &App) -> El<'_> {
    let tk = &app.tk;
    let Some(p) = &app.palette else { return Space::new().into() };
    let ph = match p.mode {
        crate::app::PaletteMode::All => "Search competitions, actions, settings, experiments, ideas…",
        crate::app::PaletteMode::Experiments => "Go to experiment (e42, E-142, e0042)…",
    };
    let input = text_input(ph, &p.query).id(crate::app::PALETTE_ID).on_input(Msg::PaletteInput).on_submit(Msg::PaletteSubmit).font(tk.ui).size(tk.body).padding([12, 14]).style(theme::bare_input(tk));
    let head = row![icon_c(Icon::Search, 16.0, tk.muted), input].spacing(4).align_y(Alignment::Center).padding(pad(0.0, 4.0, 0.0, 12.0));
    let results = app.palette_results();
    let cur = p.cursor.min(results.len().saturating_sub(1));
    let mut list = column![].spacing(0);
    let mut last: Option<Kind> = None;
    for (i, it) in results.iter().enumerate().take(40) {
        // Group headings where the kind changes (the order stays the ranking, so ↑/↓ match).
        if last != Some(it.kind) {
            list = list.push(container(label(tk, if p.query.is_empty() && i == 0 && !app.layout.recent.is_empty() { "Recent" } else { kind_group(it.kind) })).padding(pad(if i == 0 { 4.0 } else { 10.0 }, 10.0, 4.0, 10.0)));
            last = Some(it.kind);
        }
        let on = i == cur;
        let mut r = row![icon_c(kind_icon(it.kind), 16.0, tk.muted), text(it.title.clone()).font(tk.ui).size(tk.size).color(tk.text).wrapping(text::Wrapping::None)].spacing(10).align_y(Alignment::Center);
        if !it.detail.is_empty() {
            r = r.push(container(meta(tk, it.detail.chars().take(110).collect::<String>())).width(Length::Fill).clip(true));
        } else {
            r = r.push(spacer());
        }
        if let Some(h) = &it.hint {
            r = r.push(keys(tk, h));
        }
        list = list.push(button(r).width(Length::Fill).padding([7, 10]).style(theme::row_style(tk, on, false)).on_press(Msg::PalettePick(i)));
    }
    if results.is_empty() {
        let hint = if crate::palette::exp_id(&p.query).is_some() { "Enter jumps to that experiment" } else { "Nothing matches" };
        list = list.push(container(small(tk, hint)).padding(12));
    }
    let foot = row![small(tk, "↑↓ to move · Enter to open · Esc to close")].padding([8, 12]);
    let panel = container(column![head, hairline(tk), container(scroll(tk, list).height(Length::Shrink)).max_height(420.0).padding(6), hairline(tk), foot]).width(640).style(theme::floating(tk));
    stack![scrim(app, Msg::PaletteClose), container(opaque(panel)).center_x(Length::Fill).padding(pad(96.0, 0.0, 0.0, 0.0))].into()
}

fn cheatsheet(app: &App) -> El<'_> {
    let tk = &app.tk;
    let km = &app.keymap;
    let mut groups: Vec<(&str, Vec<(&str, String)>)> = vec![];
    for (id, lbl, g) in crate::keymap::ACTIONS {
        let keys_v = km.keys_for(id);
        if keys_v.is_empty() || (id.starts_with("comp.") && id.len() == 6 && *id != "comp.1") {
            continue;
        }
        let label_s: &str = if *id == "comp.1" { "Competition 1…9" } else { lbl };
        let k = if *id == "comp.1" { "Ctrl+1…9".to_string() } else { keys_v.join(" · ") };
        match groups.iter_mut().find(|x| x.0 == *g) {
            Some(x) => x.1.push((label_s, k)),
            None => groups.push((g, vec![(label_s, k)])),
        }
    }
    let mut cols = row![].spacing(32);
    let mut col = column![].spacing(20);
    let mut n = 0;
    for (g, items) in groups {
        let mut gc = column![label(tk, g)].spacing(6);
        for (l, k) in items {
            gc = gc.push(row![text(l).font(tk.ui).size(tk.size).color(tk.text).width(230), keys(tk, &k)].spacing(10).align_y(Alignment::Center));
        }
        col = col.push(gc);
        n += 1;
        if n % 3 == 0 {
            cols = cols.push(col);
            col = column![].spacing(20);
        }
    }
    cols = cols.push(col);
    let panel = column![row![section(tk, "Keyboard shortcuts"), spacer(), small(tk, "Edit in keymap.toml · Esc closes")].align_y(Alignment::Center), hairline(tk), cols].spacing(16);
    container(scroll(tk, panel)).padding(24).max_width(1300).max_height(820.0).style(theme::floating(tk)).into()
}

fn confirm(app: &App) -> El<'_> {
    let tk = &app.tk;
    let Some(c) = &app.confirm else { return Space::new().into() };
    let mut table = column![row![label(tk, "Setting").width(200), label(tk, "Before").width(220), label(tk, "After")].spacing(12)].spacing(0);
    for (k, b, a, changed) in &c.rows {
        table = table.push(hairline(tk));
        let after = if *changed { mono(tk, a.clone()).color(tk.text) } else { mono(tk, a.clone()).color(tk.muted) };
        let key = if *changed { mono(tk, k.clone()).font(medium(tk.mono)).color(tk.text) } else { mono(tk, k.clone()).color(tk.muted) };
        table = table.push(container(row![key.width(200), mono(tk, b.clone()).color(tk.muted).width(220), after].spacing(12)).padding([6, 0]));
    }
    let panel = column![
        section(tk, "Confirm"),
        txt(tk, c.summary.clone()),
        small(tk, "This raises spend, compute or autonomy, so it asks first. Lowering never does."),
        table,
        row![spacer(), secondary_btn(tk, "Cancel", Some(Msg::Confirm(false))), tip(tk, primary_btn(tk, "Confirm", Some(Msg::Confirm(true))), "Confirm · Enter".into(), iced::widget::tooltip::Position::Top)].spacing(8),
    ]
    .spacing(12);
    container(panel).padding(24).width(720).style(theme::floating(tk)).into()
}

fn logs<'a>(app: &'a App, l: &'a str) -> El<'a> {
    let tk = &app.tk;
    let body = scroll(tk, container(text(l).font(tk.mono).size(tk.mono_size).color(tk.text2)).padding(12).width(Length::Fill)).height(560).anchor_bottom();
    let panel = column![
        row![section(tk, "Service logs"), spacer(), icon_btn(tk, Icon::Copy, "Copy".into(), Some(Msg::Copy(l.to_string())), false), icon_btn(tk, Icon::Refresh, "Refresh".into(), Some(Msg::ShowLogs), false), icon_btn(tk, Icon::X, "Close · Esc".into(), Some(Msg::CloseLogs), false)].spacing(4).align_y(Alignment::Center),
        container(body).style(theme::panel(tk.raised, tk.hairline, theme::radius::BTN))
    ]
    .spacing(12);
    container(panel).padding(20).width(1100).style(theme::floating(tk)).into()
}

/// Toasts: bottom-right, 360 px, popover style, at most three.
fn toasts(app: &App) -> El<'_> {
    let tk = &app.tk;
    let mut col = column![].spacing(8).align_x(Alignment::End);
    let skip = app.toasts.len().saturating_sub(MAX_TOASTS);
    for t in app.toasts.iter().skip(skip) {
        let (i, c) = match t.tone {
            Tone::Ok => (Icon::CircleCheck, tk.good),
            Tone::Err => (Icon::CircleAlert, tk.red),
            Tone::Info => (Icon::Info, tk.muted),
        };
        let mut r = row![icon_c(i, 16.0, c), container(text(t.text.clone()).font(tk.ui).size(tk.size).color(tk.text)).width(Length::Fill)].spacing(10).align_y(Alignment::Center);
        if t.undo.is_some() {
            let left = t.until.saturating_duration_since(std::time::Instant::now()).as_secs();
            let undo_tip = app.keymap.hint("undo").map(|h| format!("Undo · {h}")).unwrap_or_else(|| "Undo".into());
            r = r.push(tip(tk, button(text("Undo").font(medium(tk.ui)).size(tk.size).color(tk.link)).padding([2, 6]).style(theme::ghost(tk, false)).on_press(Msg::ToastUndo(t.id)), undo_tip, iced::widget::tooltip::Position::Top));
            if left > 9 {
                r = r.push(num(tk, format!("{left}s")).size(tk.small).color(tk.faint));
            }
        }
        r = r.push(icon_btn_sm(tk, Icon::X, "Dismiss".into(), Some(Msg::ToastClose(t.id))));
        col = col.push(opaque(mouse_area(container(r).padding([10, 12]).width(360).style(theme::floating(tk))).on_enter(Msg::ToastHover(t.id, true)).on_exit(Msg::ToastHover(t.id, false))));
    }
    container(col).width(Length::Fill).height(Length::Fill).align_bottom(Length::Fill).align_right(Length::Fill).padding(pad(0.0, 20.0, 20.0, 0.0)).into()
}
