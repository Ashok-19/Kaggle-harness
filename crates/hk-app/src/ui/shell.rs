//! The shell (docs/ui-ia-plan.md §2): a quiet title bar (palette, sidebar, back and forward,
//! the competition title with its actions, Pause all, window controls) and the sidebar (Needs
//! you, Overview, the competitions, New competition; the footer with the service pill, the
//! usage meters that open the Activity sheet, and Settings), around one main screen. Detail
//! opens in the experiment drawer; there are no side panes.

use super::*;
use crate::app::{Drag, Menu, Route};
use crate::fmt::{self, ChipTone};
use crate::model::{Conn, Dot, ServiceState};
use iced::widget::{column, mouse_area, opaque, text_input};
use iced::{Alignment, Length};

/// Below this window width the sidebar floats over the main area instead of pushing it.
pub const SIDEBAR_OVERLAY_BELOW: f32 = 1100.0;

fn narrow(app: &App) -> bool {
    app.size.width > 0.0 && app.size.width < SIDEBAR_OVERLAY_BELOW
}

/// The main area's width in logical pixels (the window minus the inline sidebar and, on Live,
/// the Recent results rail), for layouts that must reflow before they clip.
pub fn main_width(app: &App) -> f32 {
    let side = if side_drawn(app) && !narrow(app) { app.layout.sidebar_width + 7.0 } else { 0.0 };
    let rail = if app.live_shown() && app.sx.comp.rail { 241.0 } else { 0.0 };
    app.size.width - side - rail
}

/// The sidebar is drawn (shown, or sliding out).
fn side_drawn(app: &App) -> bool {
    app.layout.sidebar_visible || app.motion.closing_sidebar
}

/// The sidebar, sliding in or out from the left while it animates.
fn sidebar_slide(app: &App) -> El<'_> {
    let p = app.motion.value(&crate::motion::Key::Sidebar, 1.0);
    hk_ui::motion::slide(sidebar(app), p, hk_ui::motion::Edge::Left).into()
}


pub fn shell(app: &App) -> El<'_> {
    let tk = &app.tk;
    let overlay_sidebar = narrow(app);
    let body: El<'_> = {
        let main = super::screens::main_view(app);
        let mut parts: Vec<El<'_>> = vec![];
        let side_inline = side_drawn(app) && !overlay_sidebar;
        if side_inline {
            parts.push(sidebar_slide(app));
            parts.push(handle(tk, Drag::Sidebar));
        }
        parts.push(container(main).width(Length::Fill).height(Length::Fill).into());
        let r: El<'_> = row(parts).height(Length::Fill).into();
        if overlay_sidebar && side_drawn(app) {
            let close = mouse_area(container(Space::new()).width(Length::Fill).height(Length::Fill).style(theme::bg(tk.scrim))).on_press(Msg::Act("sidebar.toggle".into()));
            let side = hk_ui::motion::slide(container(sidebar(app)).style(theme::floating(tk)), app.motion.value(&crate::motion::Key::Sidebar, 1.0), hk_ui::motion::Edge::Left);
            stack![r, opaque(close), opaque(side)].into()
        } else {
            r
        }
    };
    column![titlebar(app), hairline(tk), body].into()
}

fn handle<'a>(tk: &Tokens, d: Drag) -> El<'a> {
    let line = container(Space::new()).width(tk.hair).height(Length::Fill).style(theme::bg(tk.hairline));
    mouse_area(container(line).center_x(7).height(Length::Fill)).on_press(Msg::DragStart(d)).interaction(iced::mouse::Interaction::ResizingHorizontally).into()
}

// ---------- title bar ----------

fn titlebar(app: &App) -> El<'_> {
    let tk = &app.tk;
    let km = &app.keymap;
    let left = row![
        icon_btn(tk, Icon::Command, km.tip("Command palette", "palette.open"), Some(Msg::PaletteOpen(crate::app::PaletteMode::All)), false),
        icon_btn(tk, Icon::PanelLeft, km.tip("Sidebar", "sidebar.toggle"), Some(Msg::Act("sidebar.toggle".into())), app.layout.sidebar_visible),
        icon_btn(tk, Icon::ChevronLeft, km.tip("Back", "nav.back"), (!app.back.is_empty()).then_some(Msg::Back), false),
        icon_btn(tk, Icon::ChevronRight, km.tip("Forward", "nav.forward"), (!app.fwd.is_empty()).then_some(Msg::Forward), false),
    ]
    .spacing(2)
    .align_y(Alignment::Center);
    let inline_side = side_drawn(app) && !narrow(app);
    let left: El<'_> = if inline_side { container(left).width(app.layout.sidebar_width + 7.0).into() } else { container(left).padding(pad(0.0, 12.0, 0.0, 0.0)).into() };

    // Title: "titanic · Explore ⌄" (the competition actions menu).
    let title: El<'_> = match app.current_slug().and_then(|s| app.vm.comp(&s)) {
        Some(c) => {
            let mut r = row![text(&c.name).font(semibold(tk.ui)).size(tk.size).color(tk.text).wrapping(text::Wrapping::None)].spacing(6).align_y(Alignment::Center);
            if !c.phase.is_empty() {
                r = r.push(text(format!("· {}", fmt::cap(&c.phase))).font(tk.ui).size(tk.size).color(tk.muted).wrapping(text::Wrapping::None));
            }
            if c.activity == "paused" {
                r = r.push(text("· Paused").font(tk.ui).size(tk.size).color(tk.warn).wrapping(text::Wrapping::None));
            }
            if c.meta.archived {
                r = r.push(text("· Archived, read-only").font(tk.ui).size(tk.size).color(tk.muted).wrapping(text::Wrapping::None));
            }
            r = r.push(icon_c(Icon::ChevronDown, 12.0, tk.muted));
            tip(tk, button(container(r).center_y(Length::Fill)).height(32).padding([0, 10]).style(theme::ghost(tk, app.menu == Some(Menu::Actions))).on_press(Msg::Menu(Some(Menu::Actions))), "Competition actions".into(), iced::widget::tooltip::Position::Bottom)
        }
        None => container(text(app.route.title()).font(semibold(tk.ui)).size(tk.size).color(tk.text)).padding([5, 10]).into(),
    };

    // "All paused" only when there is something to pause: at least one approved competition.
    let mut live = app.vm.comps.iter().filter(|c| !c.meta.archived && c.approved).peekable();
    let all_paused = live.peek().is_some() && live.all(|c| c.activity == "paused");
    let can_pause = app.vm.can_write();
    let armed = app.pause_armed.is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(PAUSE_ARM_S));
    let pb = pause_all_btn(all_paused, armed);
    let pause_fg = if !can_pause { theme::alpha(tk.muted, 0.4) } else if pb == PauseAllBtn::Confirm { tk.warn } else { tk.muted };
    let label_fg = if !can_pause { theme::alpha(tk.text, 0.4) } else if pb == PauseAllBtn::Confirm { tk.warn } else { tk.text };
    let pause_btn = not_allowed(
        button(container({
            // Narrow windows (and high zoom): icon only, so the window controls never clip
            // (armed, the words show anyway: the second click must be a choice).
            let mut r = row![icon_c(pb.icon(), 16.0, pause_fg)].spacing(6).align_y(Alignment::Center);
            if !narrow(app) || pb == PauseAllBtn::Confirm {
                r = r.push(text(pb.label()).font(medium(tk.ui)).size(tk.size).color(label_fg));
            }
            r
        }).center_y(Length::Fill))
            .height(32)
            .padding([0, if narrow(app) { 8 } else { 10 }])
            .style(theme::ghost(tk, false))
            .on_press_maybe(can_pause.then(|| pb.msg())),
        can_pause,
    );
    // Leaving the button disarms it.
    let pause_btn: El<'_> = if armed { mouse_area(pause_btn).on_exit(Msg::PauseAllArm(false)).into() } else { pause_btn };
    let pause_all = tip(
        tk,
        pause_btn,
        if !can_pause {
            "Pause all · needs the service (read-only now)".into()
        } else {
            match pb {
                PauseAllBtn::Resume => "Every competition is paused · resume them all (undo for a few seconds)".to_string(),
                PauseAllBtn::Arm => km.tip("Pause every competition (click twice: the first click asks to confirm)", "pause.all"),
                PauseAllBtn::Confirm => "Click again to pause every competition (undo for a few seconds)".to_string(),
            }
        },
        iced::widget::tooltip::Position::Bottom,
    );
    let wc = |i: Icon, t: &str, m: Msg, close: bool| -> El<'_> {
        let b = button(container(icon_c(i, 16.0, tk.muted)).center(Length::Fill)).width(36).height(32).padding(0).on_press(m);
        let b = if close { b.style(theme::close_btn(tk)) } else { b.style(theme::ghost(tk, false)) };
        tip(tk, b, t.to_string(), iced::widget::tooltip::Position::Bottom)
    };
    let maxed = app.layout.window.maximized;
    let bar = row![
        left,
        // Fill and clip (not title + spacer): a long name with its phase/Paused/Archived marks
        // gives way to Pause all and the window controls instead of pushing them to 0 px. The
        // empty part still drags the window (the container has no cursor).
        container(title).width(Length::Fill).clip(true),
        pause_all,
        // Well away from the window controls: a near miss must not pause everything.
        gap(24.0),
        wc(Icon::Minus, "Minimize", Msg::Minimize, false),
        wc(if maxed { Icon::Copy } else { Icon::Square }, if maxed { "Restore" } else { "Maximize" }, Msg::Maximize, false),
        wc(Icon::X, "Close", Msg::CloseRequested, true)
    ]
    .spacing(2)
    .padding(pad(0.0, 8.0, 0.0, 10.0))
    .height(theme::space::TITLE_BAR)
    .align_y(Alignment::Center);
    mouse_area(container(bar).width(Length::Fill).style(theme::bg(tk.bg))).on_press(Msg::DragWindow).on_double_click(Msg::Maximize).into()
}

/// A segmented control: track = sidebar colour, 28 high, radius 8.
pub fn segmented<'a>(tk: &Tokens, items: Vec<(String, bool, Option<Msg>)>) -> El<'a> {
    let mut r = row![].spacing(2);
    for (l, on, m) in items {
        let enabled = m.is_some();
        let fg = if !enabled { theme::alpha(tk.muted, 0.4) } else if on { tk.text } else { tk.muted };
        r = r.push(not_allowed(button(container(text(l).font(medium(tk.ui)).size(tk.small).color(fg).wrapping(text::Wrapping::None)).center_y(Length::Fill)).height(24).padding([0, 10]).style(theme::seg_item(tk, on)).on_press_maybe(m), enabled));
    }
    container(r).padding(2).height(theme::space::CONTROL).style(theme::seg_track(tk)).into()
}

pub fn dot_color(tk: &Tokens, d: Dot) -> iced::Color {
    match d {
        Dot::Running => tk.accent,
        Dot::Gate => tk.info,
        Dot::LimitPaused => tk.warn,
        Dot::Broken => tk.red,
        Dot::Paused | Dot::Closed => tk.muted,
        Dot::NotApproved | Dot::Idle => tk.faint,
    }
}

/// The 6 px info-blue "needs you" dot, centred in a 16 px box.
pub fn needs_you<'a>(tk: &Tokens) -> El<'a> {
    container(container(Space::new()).width(6).height(6).style(theme::panel(tk.info, tk.info, 3.0))).center(16).into()
}

/// A competition's status icon (16 px box): a spinner while running, the blue dot for a gate.
pub fn status_icon<'a>(app: &App, d: Dot) -> El<'a> {
    let tk = &app.tk;
    match d {
        Dot::Gate => needs_you(tk),
        Dot::Running => container(spinner(app, 14.0, dot_color(tk, d))).center(16).into(),
        _ => container(icon_c(d.icon(), 14.0, dot_color(tk, d))).center(16).into(),
    }
}

// ---------- sidebar ----------

fn push_group<'a>(app: &'a App, order: &[String], list: iced::widget::Column<'a, Msg>, name: &'static str, comps: Vec<&'a hk_proto::CompSummary>) -> iced::widget::Column<'a, Msg> {
    let tk = &app.tk;
    if comps.is_empty() {
        return list;
    }
    let collapsed = app.layout.collapsed.iter().any(|g| g == name);
    // The chevron turns from right (collapsed) to down (open) over 150 ms.
    let open = app.motion.value(&crate::motion::Key::Group(name.into()), if collapsed { 0.0 } else { 1.0 });
    let head = button(row![label(tk, name), chevron(app, open * 90.0, 12.0, tk.faint)].spacing(4).align_y(Alignment::Center)).padding(pad(16.0, 8.0, 6.0, 12.0)).style(theme::ghost(tk, false)).on_press(Msg::ToggleGroup(name.into()));
    let mut l = list.push(head);
    if !collapsed {
        for c in comps {
            let idx = order.iter().position(|s| *s == c.slug);
            l = l.push(comp_row(app, c, idx));
        }
    }
    l
}

fn sidebar(app: &App) -> El<'_> {
    let tk = &app.tk;
    let km = &app.keymap;
    let nav_h = (tk.row - 8.0).max(30.0);
    let nav_row = |i: Icon, label_s: &'static str, r: Route, badge: Option<usize>, act: &str| -> El<'_> {
        let sel = app.route == r;
        let mut content = row![icon_c(i, 16.0, if sel { tk.text } else { tk.muted }), text(label_s).font(tk.ui).size(tk.size).color(tk.text)].spacing(10).align_y(Alignment::Center);
        content = content.push(spacer());
        if let Some(n) = badge.filter(|n| *n > 0) {
            content = content.push(num(tk, n.to_string()).size(tk.small).color(tk.muted));
        }
        let b = button(container(content).center_y(Length::Fill)).width(Length::Fill).height(nav_h).padding([0, 10]).style(theme::row_style(tk, sel, false)).on_press(Msg::Nav(r));
        tip(tk, b, km.tip(label_s, act), iced::widget::tooltip::Position::Right)
    };
    // Decisions, alerts and kickoffs waiting (screens::needs::count).
    let needs = crate::screens::needs::count(app);
    let nav = column![
        nav_row(Icon::Inbox, "Needs you", Route::NeedsYou, Some(needs), "nav.inbox"),
        nav_row(Icon::Dashboard, "Overview", Route::Overview, None, "nav.overview"),
    ]
    .spacing(2);

    let mut list = column![].spacing(2);
    let active = app.vm.sorted(false);
    let pinned: Vec<_> = active.iter().filter(|c| c.meta.pinned).collect();
    let running: Vec<_> = active.iter().filter(|c| !c.meta.pinned && c.activity != "closed").collect();
    let finished: Vec<_> = active.iter().filter(|c| !c.meta.pinned && c.activity == "closed").collect();
    let archived = app.vm.sorted(true);
    let order = app.sidebar_slugs();
    list = push_group(app, &order, list, "Pinned", pinned.into_iter().copied().collect());
    list = push_group(app, &order, list, "Competitions", running.into_iter().copied().collect());
    list = push_group(app, &order, list, "Finished", finished.into_iter().copied().collect());
    list = push_group(app, &order, list, "Archived", archived);
    if app.vm.comps.is_empty() {
        let msg = match app.vm.conn {
            Conn::Connected => "No competitions yet.",
            _ => "Competitions appear when the service is running.",
        };
        list = list.push(container(small(tk, msg)).padding(pad(16.0, 12.0, 0.0, 12.0)));
    }
    // Kickoffs waiting on you (kickoff.list: also those not in comp.list yet).
    let kwait = app.vm.kickoffs.iter().filter(|k| k.waiting_on_user).count();
    let mut nc = row![icon_c(Icon::Plus, 16.0, tk.muted), text("New competition").font(tk.ui).size(tk.size).color(tk.muted)].spacing(10).align_y(Alignment::Center);
    if kwait > 0 {
        nc = nc.push(spacer());
        nc = nc.push(tip(tk, row![needs_you(tk), num(tk, kwait.to_string()).size(tk.small).color(tk.muted)].spacing(2).align_y(Alignment::Center), format!("{} waiting on you", plural(kwait, "kickoff", "kickoffs")), iced::widget::tooltip::Position::Right));
    }
    let new_comp = button(container(nc).center_y(Length::Fill)).width(Length::Fill).height(nav_h).padding([0, 10]).style(theme::row_style(tk, app.route == Route::Kickoff, false)).on_press(Msg::Nav(Route::Kickoff));
    let top = column![nav, list, vgap(8.0), new_comp].spacing(0).padding(pad(8.0, 8.0, 12.0, 8.0));
    let content = column![scroll(tk, top).height(Length::Fill), hairline(tk), account_row(app)];
    container(content).width(app.layout.sidebar_width).height(Length::Fill).style(theme::bg(tk.sidebar)).into()
}

fn comp_row<'a>(app: &'a App, c: &'a hk_proto::CompSummary, idx: Option<usize>) -> El<'a> {
    let tk = &app.tk;
    let sel = app.current_slug().as_deref() == Some(c.slug.as_str());
    let cursor = matches!(app.route, Route::Overview | Route::Comp(_) | Route::Kickoff | Route::Setup) && idx.is_some() && app.cursor == idx;
    let dot = app.vm.dot(c);
    let now = app.now.max(chrono::Utc::now() - chrono::Duration::seconds(2));
    let menu_open = app.menu == Some(Menu::Comp(c.slug.clone()));
    let name: El<'_> = match &app.rename {
        Some((s, v)) if *s == c.slug => text_input("display name", v).id(crate::app::RENAME_ID).on_input(Msg::RenameInput).on_submit(Msg::RenameCommit).font(tk.ui).size(tk.size).padding([3, 6]).style(theme::input(tk)).into(),
        _ => container(text(&c.name).font(tk.ui).size(tk.size).color(if c.meta.archived { tk.muted } else { tk.text }).wrapping(text::Wrapping::None)).width(Length::Fill).clip(true).into(),
    };
    // The row's tooltip sits on the name only: the status icon and the marks have their own
    // tooltips, and one hover target never holds two.
    let hint = idx.filter(|i| *i < 9).and_then(|i| app.keymap.hint(&format!("comp.{}", i + 1)));
    let mut t = c.competition.clone();
    if let Some(ch) = &c.champion {
        t.push_str(&format!(" · champion {} ({}) · {}", ch.holdout, ch.exp, plural(c.experiments as usize, "experiment", "experiments")));
    } else {
        t.push_str(&format!(" · {}", plural(c.experiments as usize, "experiment", "experiments")));
    }
    if let Some(h) = hint {
        t.push_str(&format!(" · {h}"));
    }
    t.push_str(" · Alt+↑/↓ move · F2 rename");
    let name = tip(tk, name, t, iced::widget::tooltip::Position::Right);
    let mut line = row![tip(tk, status_icon(app, dot), dot.label().to_string(), iced::widget::tooltip::Position::Right), name].spacing(10).align_y(Alignment::Center);
    // Quiet marks, then the score right-aligned in muted tabular figures.
    if let Some(cd) = c.veto_due.as_deref().and_then(|d| fmt::countdown(d, now)).filter(|s| s != "due") {
        line = line.push(tip(tk, row![icon_c(Icon::Clock, 12.0, tk.muted), num(tk, cd).size(tk.label).color(tk.muted)].spacing(3).align_y(Alignment::Center), "A plan change applies when this runs out: veto it in Needs you or the Ideas & Plan tab".into(), iced::widget::tooltip::Position::Bottom));
    }
    if let Some((lbl, tone)) = c.deadline.as_deref().and_then(|d| fmt::deadline_chip(d, now)) {
        let (fg, t) = match tone {
            ChipTone::Red => (tk.red, "Deadline in under 48 h: make your final picks"),
            ChipTone::Amber => (tk.warn, "Deadline within 7 days"),
            ChipTone::Past => (tk.faint, "Ended"),
            ChipTone::Normal => (tk.faint, "Time to the deadline"),
        };
        if tone != ChipTone::Normal || sel {
            line = line.push(tip(tk, num(tk, lbl).size(tk.label).color(fg), t.into(), iced::widget::tooltip::Position::Bottom));
        }
    }
    if crate::screens::kickoff_model::waits(&app.vm.kickoffs, &c.slug) && !c.approved && dot != Dot::Gate {
        line = line.push(tip(tk, needs_you(tk), "Kickoff waiting on you (entry, interview or approval)".into(), iced::widget::tooltip::Position::Bottom));
    }
    if c.meta.muted {
        line = line.push(tip(tk, icon_c(Icon::BellOff, 12.0, tk.faint), "Muted".into(), iced::widget::tooltip::Position::Bottom));
    } else if c.meta.snooze_until.as_deref().and_then(|u| fmt::secs_until(u, now)).is_some_and(|s| s > 0) {
        line = line.push(tip(tk, icon_c(Icon::BellOff, 12.0, tk.faint), format!("Snoozed until {}", fmt::clock(c.meta.snooze_until.as_deref().unwrap_or(""), app.settings.general.clock == "12h")), iced::widget::tooltip::Position::Bottom));
    }
    let gates = app.vm.open_gates(&c.slug);
    if gates > 0 {
        line = line.push(tip(tk, num(tk, gates.to_string()).size(tk.small).color(tk.muted), format!("{} open", plural(gates, "gate", "gates")), iced::widget::tooltip::Position::Bottom));
    }
    if c.errors_24h > 0 || c.broken.is_some() {
        let n = c.errors_24h.max(1) as usize;
        line = line.push(tip(tk, container(text(n.to_string()).font(medium(tk.num_font)).size(tk.label).color(iced::Color::WHITE)).padding([0, 5]).style(theme::panel(tk.red, tk.red, 8.0)), format!("{} in 24 h", plural(n, "error", "errors")), iced::widget::tooltip::Position::Bottom));
    }
    if let Some(ch) = &c.champion {
        line = line.push(num(tk, fmt::score(ch.holdout, &app.settings.data.score_precision)).size(tk.small).color(tk.muted));
    }
    if sel || menu_open {
        let more = button(container(icon_c(Icon::Ellipsis, 16.0, tk.muted)).center(Length::Fill)).width(24).height(24).padding(0).style(theme::ghost(tk, menu_open)).on_press(Msg::Menu(Some(Menu::Comp(c.slug.clone()))));
        line = line.push(tip(tk, more, "More · right-click".into(), iced::widget::tooltip::Position::Bottom));
    }
    let mut col = column![container(line.spacing(8)).height(tk.row - 4.0).center_y(tk.row - 4.0)];
    if menu_open {
        col = col.push(container(super::overlays::comp_menu(app, &c.slug)).padding(pad(4.0, 0.0, 6.0, 12.0)));
    }
    mouse_area(button(col).width(Length::Fill).padding([0, 10]).style(theme::row_style(tk, sel, cursor)).on_press(Msg::Nav(Route::Comp(c.slug.clone())))).on_right_press(Msg::Menu(Some(Menu::Comp(c.slug.clone())))).on_double_click(Msg::RenameStart(c.slug.clone())).into()
}

// ---------- account row ----------

fn meter<'a>(tk: &Tokens, label_s: &'a str, v: Option<f64>) -> El<'a> {
    let w = 96.0;
    let x = v.unwrap_or(0.0);
    let frac = x.clamp(0.0, 1.0) as f32;
    // Neutral; warning from 80 %, error from 95 %.
    let col = if x >= 0.95 {
        tk.red
    } else if x >= 0.80 {
        tk.warn
    } else {
        tk.muted
    };
    let bar = container(container(Space::new()).width(w * frac).height(4).style(theme::panel(col, col, 2.0))).width(w).height(4).style(theme::panel(tk.hover, tk.hover, 2.0));
    row![small(tk, label_s).width(22), bar, num(tk, v.map(|x| format!("{:.0}%", x * 100.0)).unwrap_or_else(|| "—".into())).size(tk.label).color(tk.muted).width(34).align_x(iced::alignment::Horizontal::Right)].spacing(8).align_y(Alignment::Center).into()
}

pub fn pill_color(tk: &Tokens, s: ServiceState, held: bool) -> iced::Color {
    pill_color_mock(tk, s, held, false)
}

pub fn pill_color_mock(tk: &Tokens, s: ServiceState, held: bool, mock: bool) -> iced::Color {
    match s {
        ServiceState::Running if mock => tk.info,
        ServiceState::Running if held => tk.warn,
        ServiceState::Running => tk.good,
        ServiceState::Starting | ServiceState::Draining | ServiceState::Unknown => tk.warn,
        ServiceState::Failed | ServiceState::VersionMismatch => tk.red,
        ServiceState::NotInstalled | ServiceState::Stopped | ServiceState::Unreachable => tk.muted,
    }
}

pub fn pill_label(app: &App) -> String {
    let s = &app.vm.service;
    match s.state {
        ServiceState::Running if s.mock => "Mock service".into(),
        ServiceState::Running if s.held => "Running, held".into(),
        st => st.label().into(),
    }
}

fn account_row(app: &App) -> El<'_> {
    let tk = &app.tk;
    let s = &app.vm.service;
    let c = pill_color_mock(tk, s.state, s.held, s.mock);
    let i = match s.state {
        ServiceState::Running => Icon::CircleDot,
        ServiceState::Failed | ServiceState::VersionMismatch => Icon::CircleX,
        ServiceState::Starting | ServiceState::Draining | ServiceState::Unknown => Icon::Hourglass,
        _ => Icon::Circle,
    };
    let pill = button(row![icon_c(i, 14.0, c), text(pill_label(app)).font(medium(tk.ui)).size(tk.small).color(tk.text), icon_c(Icon::ChevronDown, 12.0, tk.muted)].spacing(6).align_y(Alignment::Center))
        .padding([4, 8])
        .style(theme::row_style(tk, app.menu == Some(Menu::Service), false))
        .on_press(Msg::Menu(Some(Menu::Service)));
    let pill = tip(tk, pill, if s.detail.is_empty() { crate::service::unit() } else { s.detail.clone() }, iced::widget::tooltip::Position::Top);
    // Settings: a gear beside the pill (it left the nav rows).
    let gear = icon_btn(tk, Icon::Settings, app.keymap.tip("Settings", "nav.settings"), Some(Msg::Nav(Route::Settings)), app.route == Route::Settings);
    let pill: El<'_> = row![pill, spacer(), gear].align_y(Alignment::Center).into();
    let usage = app.vm.usage.as_ref().and_then(|u| u.reading.as_ref());
    let meters = column![meter(tk, "5h", usage.and_then(|r| r.five_hour)), meter(tk, "7d", usage.and_then(|r| r.seven_day))].spacing(4);
    let quota_text = app.vm.quota.as_ref().and_then(|q| quota_line(&q.quota)).unwrap_or_else(|| "—".into());
    let quota_tip = if app.vm.quota.is_some() { format!("Kaggle GPU quota this week{}", if app.vm.service.mock { " (the mock's fixture)" } else { "" }) } else { "Kaggle GPU quota: not read yet".into() };
    let quota = row![small(tk, "Kaggle GPU").width(76), num(tk, quota_text).size(tk.small).color(tk.muted)].spacing(8).align_y(Alignment::Center);
    let claude = row![small(tk, "Claude").width(76), meters].spacing(8).align_y(Alignment::Center);
    let claude_tip = usage.map(|r| format!("Claude 5-hour and 7-day usage · {}", r.status)).unwrap_or_else(|| "Claude usage".into());
    // The meters open the Activity sheet (live workers, occupancy, usage, tokens). One
    // tooltip for the whole button: both readings, then the action and its key.
    let usage_btn = button(column![claude, quota].spacing(8)).width(Length::Fill).padding([2, 0]).style(theme::ghost(tk, app.activity_open())).on_press(Msg::Activity(!app.activity_open()));
    let usage_tip = format!("{claude_tip}\n{quota_tip}\n{}", app.keymap.tip("Activity: what runs now and what it costs", "nav.compute"));
    let usage_btn = tip(tk, usage_btn, usage_tip, iced::widget::tooltip::Position::Top);
    let mut col = column![pill, usage_btn].spacing(8);
    // The adaptive controller's state ("Throttled: you're busy"), static text updated by
    // `limits.adaptive` events: no timer, no frames while idle.
    if let Some(a) = super::compute_view::adaptive(app) {
        if let Some(short) = crate::compute::adaptive_short(&a.line) {
            let l = button(text(short).font(tk.ui).size(tk.small).color(tk.warn)).padding([2, 0]).style(theme::ghost(tk, false)).on_press(Msg::Activity(true));
            col = col.push(tip(tk, l, a.line.clone(), iced::widget::tooltip::Position::Top));
        }
    }
    // Long ops (G27), also those already running when the app connected: the service menu
    // lists them with Cancel.
    let running = app.vm.running_ops().count();
    if running > 0 {
        let l = row![spinner(app, 14.0, tk.accent), small(tk, format!("{} running", plural(running, "operation", "operations"))).color(tk.text2), icon_c(Icon::ChevronRight, 12.0, tk.muted)].spacing(6).align_y(Alignment::Center);
        col = col.push(button(l).padding([2, 0]).style(theme::ghost(tk, false)).on_press(Msg::Menu(Some(Menu::Service))));
    }
    // Slack posts held while you are here (G47).
    if let Some(pr) = app.vm.presence.as_ref().filter(|p| p.held > 0) {
        col = col.push(tip(tk, small(tk, format!("Slack held while you're here ({})", pr.held)), "Non-urgent Slack posts wait while you use the app; what you have not seen here goes out once you are away (Settings › Notifications)".into(), iced::widget::tooltip::Position::Top));
    }
    if app.vm.usage.as_ref().is_some_and(|u| u.overage_stop.is_some()) {
        col = col.push(row![icon_c(Icon::CircleAlert, 14.0, tk.red), button(small(tk, "Stopped: extra usage would be billed").color(tk.red)).padding(0).style(theme::link_btn(tk)).on_press(Msg::Nav(Route::Overview))].spacing(6).align_y(Alignment::Center));
    }
    // A background read that failed (G40): muted, with Retry.
    if let Some((f, e)) = app.vm.fetch_err.iter().next() {
        col = col.push(super::ledger_view::error_line(tk, format!("Could not refresh {}: {}", f.what(), crate::ledger::one_line(e, 60)), Some(Msg::RetryFetch(f.clone()))));
    }
    if s.state == ServiceState::Failed && !s.log_tail.is_empty() {
        let mut lines = column![].spacing(1);
        for l in s.log_tail.iter().rev().take(5).rev() {
            lines = lines.push(text(l.chars().take(70).collect::<String>()).font(tk.mono).size(tk.label).color(tk.muted));
        }
        col = col.push(container(lines).padding(8).width(Length::Fill).style(theme::card(tk)));
        col = col.push(row![secondary_btn(tk, "Copy diagnostics", Some(Msg::CopyDiagnostics)), secondary_btn(tk, "Restart", Some(Msg::Service(crate::service::Action::Restart)))].spacing(8));
    }
    if s.state == ServiceState::VersionMismatch {
        col = col.push(row![small(tk, "Read-only until upgraded"), spacer(), primary_btn(tk, "Upgrade", (!s.custom_socket).then_some(Msg::Service(crate::service::Action::Upgrade)))].align_y(Alignment::Center));
    }
    container(col).padding(pad(10.0, 12.0, 12.0, 12.0)).width(Length::Fill).into()
}

/// `kaggle quota` JSON → "7.5 / 30 h".
fn quota_line(q: &serde_json::Value) -> Option<String> {
    match super::ledger_view::quota_hours(q) {
        (Some(u), Some(t)) => Some(format!("{u:.1} / {t:.0} h")),
        (None, Some(t)) => Some(format!("{t:.0} h")),
        _ => None,
    }
}

/// "Copy diagnostics": service state, versions, last log lines, connection counters.
pub fn diagnostics(app: &App) -> String {
    let s = &app.vm.service;
    let mut t = format!(
        "hk-app {} · service: {} ({}) · {}\nsocket mock={} held={} other_build={} custom_socket={}\nconn={:?} seq={} events={} resyncs={}\n",
        env!("CARGO_PKG_VERSION"),
        s.state.label(),
        s.detail,
        s.version.as_deref().unwrap_or("?"),
        s.mock,
        s.held,
        s.other_build,
        s.custom_socket,
        app.vm.conn,
        app.vm.seq,
        app.vm.events,
        app.vm.resyncs
    );
    if let Some(st) = &app.vm.status {
        t.push_str(&format!("pid {} since {} · loops {} · ops running {}\n", st.pid, st.started.as_deref().unwrap_or("?"), st.loops.len(), st.ops_running));
        for d in &st.doctor {
            t.push_str(&format!("doctor {} {}: {}\n", d.level, d.name, d.detail));
        }
    }
    if !s.log_tail.is_empty() {
        t.push_str("--- last journal lines ---\n");
        for l in &s.log_tail {
            t.push_str(l);
            t.push('\n');
        }
    }
    t
}

/// How long the first click of Pause all stays armed (seconds).
pub const PAUSE_ARM_S: u64 = 4;

/// What the title bar's Pause all button does now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PauseAllBtn {
    /// Every competition is paused: resume them all.
    Resume,
    /// First click: arm (nothing is paused yet).
    Arm,
    /// Armed: this click pauses every competition.
    Confirm,
}

pub fn pause_all_btn(all_paused: bool, armed: bool) -> PauseAllBtn {
    if all_paused {
        PauseAllBtn::Resume
    } else if armed {
        PauseAllBtn::Confirm
    } else {
        PauseAllBtn::Arm
    }
}

impl PauseAllBtn {
    pub fn label(self) -> &'static str {
        match self {
            PauseAllBtn::Resume => "Resume all",
            PauseAllBtn::Arm => "Pause all",
            PauseAllBtn::Confirm => "Click again to pause all",
        }
    }

    pub fn icon(self) -> Icon {
        match self {
            PauseAllBtn::Resume => Icon::CirclePlay,
            _ => Icon::CirclePause,
        }
    }

    pub fn msg(self) -> Msg {
        match self {
            PauseAllBtn::Resume => Msg::ResumeAll,
            PauseAllBtn::Arm => Msg::PauseAllArm(true),
            PauseAllBtn::Confirm => Msg::PauseAll,
        }
    }
}

#[cfg(test)]
mod pause_all_tests {
    use super::*;

    #[test]
    fn pause_all_takes_two_clicks_and_resumes_when_all_paused() {
        let b = pause_all_btn(true, false);
        assert_eq!((b, b.label()), (PauseAllBtn::Resume, "Resume all"));
        assert!(matches!(b.msg(), Msg::ResumeAll));
        assert_eq!(pause_all_btn(true, true), PauseAllBtn::Resume, "all paused: never pauses again");
        let b = pause_all_btn(false, false);
        assert_eq!(b.label(), "Pause all");
        assert!(matches!(b.msg(), Msg::PauseAllArm(true)), "the first click only arms");
        let b = pause_all_btn(false, true);
        assert_eq!(b.label(), "Click again to pause all");
        assert!(matches!(b.msg(), Msg::PauseAll));
    }
}
