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
    if let Some((t, b)) = &app.report {
        v.push(modal(app, report(app, t, b), Msg::CloseReport));
    }
    if app.drain.is_some() {
        v.push(drain_panel(app));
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
    let mut col = column![].spacing(0);
    if let Some(w) = crate::waiting::for_app(app, slug) {
        col = col.push(container(small(tk, w.text()).color(tk.text2)).padding([6, 10]).width(Length::Fill));
        if let Some((s2, id)) = &w.gate {
            col = col.push(menu_item(tk, "Open the gate ›".into(), None, Some(crate::screens::g(crate::screens::GMsg::Review(s2.clone(), id.clone())))));
        }
        col = col.push(sep(tk));
    }
    if !can {
        col = col.push(container(small(tk, if app.vm.service.mock { "Read-only (mock server): pause, archive and settings saves are off" } else { "Not connected to the service: greyed items need it" }).color(tk.muted)).padding([6, 10]).width(Length::Fill));
    }
    let col = col.push(column![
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
    .spacing(0));
    let mut col = col;
    if c.meta.snooze_until.is_some() {
        col = col.push(menu_item(tk, "End snooze".into(), None, meta_ok.then(|| Msg::Snooze(s.clone(), Snooze::Off))));
    }
    col = col.push(sep(tk));
    // The settings read works everywhere; saving needs a writable service (the editor says why).
    col = col.push(menu_item(tk, "Competition settings…".into(), None, (app.vm.conn == crate::model::Conn::Connected).then(|| Msg::R(crate::data::RMsg::CsOpen(s.clone())))));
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
        if !s.held && s.state == ServiceState::Running {
            col = col.push(menu_item(tk, "Hold dispatch".into(), None, app.vm.can_write().then_some(Msg::Hold)));
        }
        for a in Action::for_state(s.state, s.held) {
            let busy = a == Action::DrainStop && app.drain.is_some();
            col = col.push(menu_item(tk, a.label().into(), None, (!busy).then_some(Msg::Service(a))));
        }
        if s.stale_build() && s.state == ServiceState::Running {
            col = col.push(menu_item(tk, "Service is older than this app · Upgrade".into(), None, Some(Msg::Service(Action::Upgrade))));
        } else if s.other_build && s.state == ServiceState::Running {
            col = col.push(menu_item(tk, "Upgrade (the service runs another build)".into(), None, Some(Msg::Service(Action::Upgrade))));
        }
        col = col.push(sep(tk));
        col = col.push(menu_item(tk, "Logs…".into(), None, Some(Msg::ShowLogs)));
    }
    if app.vm.conn == crate::model::Conn::Connected {
        col = col.push(menu_item(tk, "Run checks".into(), None, app.vm.can_dispatch().then_some(Msg::Doctor)));
        col = col.push(menu_item(tk, "Rescan competitions".into(), None, Some(Msg::Rescan)));
    }
    let ops = op_rows(app, 6);
    if !ops.is_empty() {
        col = col.push(sep(tk));
        col = col.push(container(label(tk, "Operations")).padding(pad(4.0, 10.0, 2.0, 10.0)));
        for o in ops {
            col = col.push(o);
        }
    }
    col = col.push(menu_item(tk, "Copy diagnostics".into(), None, Some(Msg::CopyDiagnostics)));
    col = col.push(menu_item(tk, "Reconnect".into(), None, (app.vm.conn != crate::model::Conn::Connected).then_some(Msg::Reconnect)));
    container(col).padding(4).width(300).style(theme::floating(tk)).into()
}

/// What a long op is, for people: "Service checks", "Python 3.13 setup", or the method.
pub fn op_label(app: &App, o: &hk_proto::OpInfo) -> String {
    if let Some(l) = app.my_ops.get(&o.op_id) {
        return l.clone();
    }
    let what = match o.method.as_str() {
        "doctor.run" => "Service checks".to_string(),
        "py.setup" => "Python 3.13 setup".into(),
        "limits.test" => "Limits test".into(),
        "git.link" => "Git link".into(),
        "git.push" => "Git push".into(),
        "digest.send" => "Digest to Slack".into(),
        "slack.test" => "Slack test".into(),
        m => crate::fmt::cap(&m.replace(['.', '_'], " ")),
    };
    match &o.slug {
        Some(s) => format!("{what} · {}", app.vm.comp(s).map(|c| c.name.clone()).unwrap_or_else(|| s.clone())),
        None => what,
    }
}

/// An op's state as a word ("Running", "Done", "Failed", "Cancelled").
pub fn op_state_word(s: hk_proto::OpState) -> &'static str {
    match s {
        hk_proto::OpState::Running => "Running",
        hk_proto::OpState::Done => "Done",
        hk_proto::OpState::Failed => "Failed",
        hk_proto::OpState::Cancelled => "Cancelled",
    }
}

/// Long ops (G27): running ones first (with Cancel), then the latest finished, at most `max`.
/// Ops that were already running when the app connected come from `op.list`.
pub fn op_rows<'a>(app: &'a App, max: usize) -> Vec<El<'a>> {
    let tk = &app.tk;
    let mut ops: Vec<&hk_proto::OpInfo> = app.vm.ops.values().collect();
    ops.sort_by(|a, b| (b.state == hk_proto::OpState::Running).cmp(&(a.state == hk_proto::OpState::Running)).then(b.started.cmp(&a.started)));
    let mut v = vec![];
    for o in ops.into_iter().filter(|o| o.state == hk_proto::OpState::Running || o.finished.as_deref().and_then(|f| crate::fmt::secs_until(f, app.now)).is_some_and(|s| s > -3600)).take(max) {
        let (lead, status): (El<'a>, String) = match o.state {
            hk_proto::OpState::Running => {
                let age = crate::fmt::secs_until(&o.started, app.now).map(|s| -s).unwrap_or(0);
                (spinner(app, 14.0, tk.accent), crate::fmt::timer(age.max(0)))
            }
            hk_proto::OpState::Done => (icon_c(Icon::Check, 14.0, tk.muted).into(), op_state_word(o.state).into()),
            hk_proto::OpState::Failed => (icon_c(Icon::CircleX, 14.0, tk.red).into(), op_state_word(o.state).into()),
            hk_proto::OpState::Cancelled => (icon_c(Icon::CircleDashed, 14.0, tk.faint).into(), op_state_word(o.state).into()),
        };
        let detail = o.error.clone().or_else(|| o.progress.last().cloned()).unwrap_or_default();
        // The label carries the op's tooltip; the detail line (cut) and Cancel have their own,
        // so the row as a whole has none (one tooltip per hover target).
        let full = format!("{} · started {}", op_label(app, o), crate::fmt::utc(&o.started));
        let label_el = tip(tk, txt(tk, op_label(app, o)).wrapping(text::Wrapping::None), full, iced::widget::tooltip::Position::Right);
        // Fill and clip: a long op name in the 300 px menu stops before the timer.
        let mut text_col = column![row![container(label_el).width(Length::Fill).clip(true), num(tk, status).size(tk.small).color(tk.muted)].spacing(8).align_y(Alignment::Center)].spacing(1).width(Length::Fill);
        if !detail.is_empty() {
            text_col = text_col.push(cut(tk, &detail, crate::ledger::one_line(&detail, 34), |s| small(tk, s)));
        }
        let mut r = row![container(lead).width(18), text_col].spacing(8).align_y(Alignment::Center);
        if o.state == hk_proto::OpState::Running {
            r = r.push(icon_btn_sm(tk, Icon::X, format!("Cancel {}", op_label(app, o)), app.vm.can_write().then(|| Msg::OpCancel(o.op_id.clone()))));
        }
        v.push(container(r).padding([5, 10]).width(Length::Fill).into());
    }
    v
}

/// "Drain and stop" as a long op (G42): elapsed time and what still runs, Stop now; a drain
/// error says so and offers to stop anyway.
fn drain_panel(app: &App) -> El<'_> {
    let tk = &app.tk;
    let Some(d) = &app.drain else { return Space::new().into() };
    let body: El<'_> = match (&d.error, d.stopping) {
        (Some(e), _) => column![
            row![icon_c(Icon::CircleAlert, 16.0, tk.red), txt(tk, "Drain failed").font(medium(tk.ui))].spacing(8).align_y(Alignment::Center),
            small(tk, format!("{e}. The service is still running; nothing was stopped.")).color(tk.text2),
            row![spacer(), secondary_btn(tk, "Keep running", Some(Msg::DrainDismiss)), primary_btn(tk, "Stop anyway", Some(Msg::Service(Action::Stop)))].spacing(8),
        ]
        .spacing(8)
        .into(),
        (None, Some(aborted)) => row![spinner(app, 16.0, tk.accent), txt(tk, if aborted > 0 { format!("Drained ({} stopped at the grace limit) · stopping the unit…", plural(aborted as usize, "worker", "workers")) } else { "Drained · stopping the unit…".into() })].spacing(8).align_y(Alignment::Center).into(),
        (None, None) => {
            let el = d.started.elapsed().as_secs() as i64;
            let running = app.vm.status.as_ref().map(|s| s.ops_running as usize).unwrap_or(0);
            let workers = app.vm.comps.iter().filter(|c| c.running).count();
            let what = match (workers, running) {
                (0, 0) => "nothing new starts; waiting for the loops to settle".to_string(),
                (w, 0) => format!("waiting for {} to finish", plural(w, "running worker", "running workers")),
                (w, o) => format!("waiting for {} and {}", plural(w, "worker", "workers"), plural(o, "operation", "operations")),
            };
            column![
                row![spinner(app, 16.0, tk.accent), txt(tk, "Draining").font(medium(tk.ui)), spacer(), num(tk, crate::fmt::timer(el)).size(tk.small).color(tk.muted)].spacing(8).align_y(Alignment::Center),
                small(tk, format!("{what} (at most 10 min), then the unit stops.")).color(tk.text2),
                row![spacer(), primary_btn(tk, "Stop now", Some(Msg::Service(Action::Stop)))],
            ]
            .spacing(8)
            .into()
        }
    };
    let panel = opaque(container(body).padding([12, 14]).width(360).style(theme::floating(tk)));
    container(panel).width(Length::Fill).height(Length::Fill).align_bottom(Length::Fill).align_right(Length::Fill).padding(pad(0.0, 20.0, 20.0 + 64.0 * app.toasts.len().min(MAX_TOASTS) as f32, 0.0)).into()
}

fn report<'a>(app: &'a App, title: &'a str, body: &'a str) -> El<'a> {
    let tk = &app.tk;
    let text_el = scroll(tk, container(text(body).font(tk.mono).size(tk.mono_size).color(tk.text2)).padding(12).width(Length::Fill)).height(Length::Shrink);
    let panel = column![
        row![section(tk, title), spacer(), icon_btn(tk, Icon::Copy, "Copy".into(), Some(Msg::Copy(body.to_string())), false), icon_btn(tk, Icon::X, "Close · Esc".into(), Some(Msg::CloseReport), false)].spacing(4).align_y(Alignment::Center),
        container(container(text_el).max_height(520.0)).style(theme::panel(tk.raised, tk.hairline, theme::radius::BTN))
    ]
    .spacing(12);
    container(panel).padding(20).width(860).style(theme::floating(tk)).into()
}

fn menu<'a>(app: &'a App, m: &'a Menu) -> El<'a> {
    // `opaque` (close layer and each menu, not its full-size placing container, which would
    // swallow the clicks outside): hover outside an open menu must not open tooltips of things
    // behind it (they would draw above the menu).
    let close = opaque(mouse_area(container(Space::new()).width(Length::Fill).height(Length::Fill)).on_press(Msg::Menu(None)).on_right_press(Msg::Menu(None)));
    let inline_side = app.layout.sidebar_visible && app.size.width >= super::shell::SIDEBAR_OVERLAY_BELOW;
    let sb = if inline_side { app.layout.sidebar_width + 7.0 } else { 0.0 };
    let placed: El<'a> = match m {
        // Under the title (which starts after the sidebar).
        Menu::Actions => container(opaque(crate::screens::comp::actions_menu(app))).padding(pad(48.0, 0.0, 0.0, sb + 8.0)).into(),
        // Above the composer, at the left edge of the column.
        Menu::Slash => {
            // Live's Recent results rail takes the right edge.
            let pane = if app.live_shown() && app.sx.comp.rail { 241.0 } else { 0.0 };
            let menu_c = container(row![opaque(crate::screens::comp::actions_menu(app)), spacer()]).max_width(app.settings.transcript_column());
            container(container(menu_c).padding([0.0, theme::space::GUTTER]).center_x(Length::Fill)).padding(pad(0.0, pane, 112.0, sb)).align_bottom(Length::Fill).into()
        }
        Menu::Service => container(opaque(service_menu(app))).padding(pad(0.0, 0.0, 120.0, 10.0)).align_bottom(Length::Fill).into(),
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
        // Title and detail share the row 3:2 (clipped): a long idea title can't push the detail
        // to 0 px. The title is cut to 60 chars, full in the tooltip.
        let title = cut(tk, &it.title, crate::ledger::one_line(&it.title, 60), |s| text(s).font(tk.ui).size(tk.size).color(tk.text));
        let mut r = row![icon_c(kind_icon(it.kind), 16.0, tk.muted), container(title).width(Length::FillPortion(3)).clip(true)].spacing(10).align_y(Alignment::Center);
        if !it.detail.is_empty() {
            r = r.push(container(meta(tk, it.detail.chars().take(110).collect::<String>())).width(Length::FillPortion(2)).clip(true));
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
