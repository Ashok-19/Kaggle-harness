//! The Ledger & chart pane (results), the experiment detail and the Jobs & quota pane.

use super::*;
use crate::chart::Range;
use crate::data::{DetailTab, Got, Key, RMsg, Status};
use crate::fmt;
use crate::ledger::{self, Preset};
use iced::widget::{column, opaque, scrollable, text_input};
use iced::{Alignment, Length};

fn r(m: RMsg) -> Msg {
    Msg::R(m)
}

pub const FILTER_ID: &str = "ledger-filter";

/// A segmented toggle button (a segment without the track: tabs inside panes).
pub fn seg<'a>(tk: &Tokens, label_s: impl text::IntoFragment<'a>, on: bool, msg: Msg) -> El<'a> {
    button(text(label_s).font(medium(tk.ui)).size(tk.small).color(if on { tk.text } else { tk.muted }).wrapping(text::Wrapping::None)).padding([4, 10]).style(theme::seg_item(tk, on)).on_press(msg).into()
}

/// A menu row with a check mark when on.
fn check_item<'a>(tk: &Tokens, on: bool, l: String, msg: Msg) -> El<'a> {
    button(row![container(if on { icon_c(Icon::Check, 14.0, tk.text) } else { icon_c(Icon::Check, 14.0, iced::Color::TRANSPARENT) }).width(16), text(l).font(tk.ui).size(tk.size).color(tk.text)].spacing(8).align_y(Alignment::Center)).width(Length::Fill).padding([6, 10]).style(theme::ghost(tk, false)).on_press(msg).into()
}

/// A small inline popover panel (opened from a toolbar button, in the flow under it).
fn popover<'a>(tk: &Tokens, items: iced::widget::Column<'a, Msg>, w: f32) -> El<'a> {
    container(container(items.spacing(0)).padding(4).width(w).style(theme::floating(tk))).align_right(Length::Fill).into()
}

/// A toolbar button that opens an inline menu: label (or icon) and a chevron.
fn menu_btn<'a>(tk: &Tokens, i: Option<Icon>, l: &'a str, open: bool, msg: Msg) -> El<'a> {
    let mut r = row![].spacing(6).align_y(Alignment::Center);
    if let Some(i) = i {
        r = r.push(icon_c(i, 14.0, tk.muted));
    }
    if !l.is_empty() {
        r = r.push(text(l).font(medium(tk.ui)).size(tk.small).color(tk.text2));
    }
    r = r.push(icon_c(Icon::ChevronDown, 12.0, tk.muted));
    button(container(r).center_y(Length::Fill)).height(28).padding([0, 8]).style(theme::ghost(tk, open)).on_press(msg).into()
}

/// A muted inline error with one Retry (G40): what failed, then the single fix.
pub fn error_line<'a>(tk: &Tokens, what: String, retry: Option<Msg>) -> El<'a> {
    let mut r = row![icon_c(Icon::CircleAlert, 14.0, tk.red), small(tk, what).color(tk.text2)].spacing(8).align_y(Alignment::Center);
    if let Some(m) = retry {
        r = r.push(link(tk, "Retry", Some(m)));
    }
    r.wrap().into()
}

pub fn status_line<'a>(tk: &Tokens, st: Status<'_>, what: &str) -> Option<El<'a>> {
    match st {
        Status::Ready(_) => None,
        Status::Loading | Status::Missing => Some(tip(tk, skeleton(tk), format!("Loading {what}…"), iced::widget::tooltip::Position::Top)),
        Status::Offline => Some(small(tk, format!("Not connected: {what} has not been read yet. It loads when the service is back.")).color(tk.muted).into()),
        Status::Failed(e, k) => Some(error_line(tk, format!("Could not read {what}: {e}"), Some(r(RMsg::Refresh(k))))),
    }
}

fn need_comp(tk: &Tokens) -> El<'static> {
    empty_state(tk, Icon::Flag, "This pane shows one competition: open one first.", Some(("Open the overview", Msg::Nav(crate::app::Route::Overview))))
}

/// "Where experiments stop" (docs/app-visual.md (b), M7): one cell per stage, a bar as long as
/// the share of tracked experiments that reached it, its stopped part in the failed colour, and
/// the numbers in words; the hover lists the most common reasons.
pub fn funnel_header<'a>(app: &'a App, slug: &str) -> El<'a> {
    let tk = &app.tk;
    let Some(f) = app.r.funnel(slug) else { return Space::new().into() };
    if f.stages.is_empty() {
        return small(tk, "Where experiments stop: no stage timelines recorded yet.").into();
    }
    let vs = crate::theme::viz_style(tk);
    let max = f.stages.iter().map(|s| s.reached).max().unwrap_or(1).max(1) as f32;
    let fail = hk_ui::viz::c(vs.rgb(hk_ui::viz::Status::Failed));
    let mut cells = row![].spacing(6).align_y(Alignment::Start);
    for (i, s) in f.stages.iter().enumerate() {
        if i > 0 {
            cells = cells.push(container(icon_c(Icon::ChevronRight, 12.0, tk.faint)).padding(pad(18.0, 0.0, 0.0, 0.0)));
        }
        let w = (110.0 * s.reached as f32 / max).max(4.0);
        let stop_w = if s.reached == 0 { 0.0 } else { (w * s.stopped as f32 / s.reached as f32).round() };
        let bar = row![
            container(Space::new()).width(w - stop_w).height(8).style(theme::panel(tk.line_strong, tk.line_strong, 2.0)),
            container(Space::new()).width(stop_w).height(8).style(theme::panel(fail, fail, 2.0)),
        ];
        let mut words = format!("{} reached", s.reached);
        if s.stopped > 0 {
            words.push_str(&format!(" · {} stopped", s.stopped));
        }
        if s.running > 0 {
            words.push_str(&format!(" · {} now", s.running));
        }
        let cell = column![small(tk, s.label.clone()).color(tk.text), container(bar).width(110), num(tk, words.clone()).size(tk.label).color(tk.muted)].spacing(3);
        let tipt = if s.reasons.is_empty() { format!("{}: {words}", s.label) } else { format!("{}: {words}. Stopped by: {}", s.label, s.reasons.iter().map(|(r, n)| format!("{r} ({n})")).collect::<Vec<_>>().join("; ")) };
        cells = cells.push(tip(tk, cell, tipt, iced::widget::tooltip::Position::Bottom));
    }
    let untracked = f.experiments.saturating_sub(f.tracked);
    let sub = if untracked > 0 { format!("{} experiments with a stage timeline ({untracked} older ones have none)", f.tracked) } else { format!("{} experiments", f.tracked) };
    column![row![section(tk, "Where experiments stop").size(tk.size), small(tk, sub)].spacing(10).align_y(Alignment::Center), cells.wrap()].spacing(8).into()
}

/// The chart block: options row, legend and the chart.
pub fn chart_block<'a>(app: &'a App, slug: &str, height: f32) -> El<'a> {
    let tk = &app.tk;
    let o = app.r.opts(&app.settings);
    let range = super::shell::segmented(tk, Range::ALL.iter().map(|rg| (crate::fmt::cap(rg.key()), o.range == *rg, Some(r(RMsg::Range(*rg))))).collect());
    let display_open = app.r.menu == Some("display");
    let opts = row![range, menu_btn(tk, None, "Display", display_open, r(RMsg::Menu(Some("display"))))].spacing(8).align_y(Alignment::Center);
    let body: El<'a> = match app.r.series(slug) {
        Some(d) if !d.points.is_empty() || !d.lb.is_empty() => {
            super::chart_view::chart(d, o, tk, slug, &app.settings.data.score_precision, height)
                .into()
        }
        Some(_) => container(small(tk, "No experiments to chart yet."))
            .height(height)
            .center_y(height)
            .into(),
        None => container(
            status_line(tk, app.r.status(&Key::Series(slug.into())), "chart")
                .unwrap_or_else(|| small(tk, "").into()),
        )
        .height(height)
        .center_y(height)
        .into(),
    };
    let metric = app
        .r
        .series(slug)
        .map(|d| {
            format!(
                "{} · {}",
                d.metric,
                if d.direction == "min" {
                    "lower is better"
                } else {
                    "higher is better"
                }
            )
        })
        .unwrap_or_default();
    let mut col = column![row![section(tk, "CV vs LB").size(tk.size), small(tk, metric), spacer(), opts].spacing(10).align_y(Alignment::Center)].spacing(8);
    if display_open {
        col = col.push(popover(
            tk,
            column![
                check_item(tk, o.log, "Log scale".into(), r(RMsg::ToggleLog)),
                check_item(tk, o.lb, "LB scores".into(), r(RMsg::ToggleLb)),
                check_item(tk, o.gap, "CV to LB gap band".into(), r(RMsg::ToggleGap)),
            ],
            220.0,
        ));
    }
    col = col.push(body);
    let (has_frontier, target) = app.r.series(slug).map(|d| (!d.frontier.is_empty() || d.top3.is_some(), d.target)).unwrap_or((false, None));
    let mut legend = row![super::chart_view::legend(tk, o.lb)].spacing(16).align_y(Alignment::Center);
    // Reference lines, in words (the frontier dashed, the target dotted in the promoted colour).
    if has_frontier {
        legend = legend.push(small(tk, "- - public top 3"));
    }
    if let Some(tv) = target {
        let vs = crate::theme::viz_style(tk);
        legend = legend.push(small(tk, format!("···· target {}", crate::fmt::score(tv, &app.settings.data.score_precision))).color(hk_ui::viz::c(vs.success)));
    }
    col = col.push(legend.wrap());
    // Exact-objective: one small chart per task (its champion over time, up is better).
    if let Some(d) = app.r.series(slug).filter(|d| !d.tasks.is_empty()) {
        let vs = crate::theme::viz_style(tk);
        let mut multiples = row![].spacing(16);
        for (task, pts) in &d.tasks {
            let spark = hk_ui::viz::strip::Spark { values: pts.clone(), refs: vec![], style: vs, color: vs.blue, width: 150.0, height: 36.0, minimize: false };
            let last = pts.last().map(|p| format!("{:.3}", p.1)).unwrap_or_default();
            multiples = multiples.push(column![row![small(tk, task.clone()).color(tk.text), spacer(), num(tk, last).size(tk.label).color(tk.muted)].width(150), spark].spacing(2));
        }
        col = col.push(column![label(tk, "Per task: champion log ratio vs the reference (up is better)"), multiples.wrap()].spacing(6));
    }
    col.into()
}

fn toolbar<'a>(app: &'a App, slug: &str, t: Option<&ledger::Table>) -> El<'a> {
    let tk = &app.tk;
    let v = app.r.view(slug);
    let shown = app.r.visible(slug).len();
    let total = t.map(|t| t.len()).unwrap_or(0);
    let filter = text_input("Filter: exp, idea, notes, family…", &v.filter)
        .id(FILTER_ID)
        .on_input(|q| r(RMsg::Filter(q)))
        .font(tk.ui)
        .size(tk.size)
        .padding([5, 10])
        .width(Length::Fixed(260.0))
        .style(theme::input(tk));
    // Presets live in the Filter menu; the active one shows as a removable token.
    let mut presets: Vec<Preset> = vec![Preset::Champions, Preset::Failed, Preset::Last24h, Preset::AuditFlagged];
    if let Some(t) = t {
        presets.extend(t.families.iter().take(6).map(|f| Preset::Family(f.clone())));
    }
    let more_open = app.r.menu == Some("more");
    let filter_open = app.r.menu == Some("filter");
    let actions = row![
        menu_btn(tk, Some(Icon::Filter), "Filter", filter_open, r(RMsg::Menu(Some("filter")))),
        icon_btn(tk, Icon::Columns, "Columns: choose and reorder (drag a header edge to resize)".into(), Some(r(RMsg::ColumnsMenu(!app.r.columns_menu))), app.r.columns_menu),
        icon_btn(tk, Icon::Ellipsis, app.keymap.tip("More: copy, export", "ledger.export"), Some(r(RMsg::Menu(Some("more")))), more_open),
        icon_btn(tk, Icon::Refresh, "Reload the ledger".into(), Some(r(RMsg::Refresh(Key::Ledger(slug.into())))), false),
    ]
    .spacing(2)
    .align_y(Alignment::Center);
    let count = num(tk, if shown == total { plural(total, "row", "rows") } else { format!("{shown} of {total}") }).size(tk.small).color(tk.muted);
    let mut head = row![filter, count].spacing(10).align_y(Alignment::Center);
    if v.preset != Preset::All {
        let token = button(row![text(v.preset.label()).font(medium(tk.ui)).size(tk.small).color(tk.text), icon_c(Icon::X, 12.0, tk.muted)].spacing(6).align_y(Alignment::Center)).padding([3, 8]).style(theme::secondary(tk)).on_press(r(RMsg::Preset(Preset::All)));
        head = head.push(tip(tk, token, "Remove this filter".into(), iced::widget::tooltip::Position::Bottom));
    }
    head = head.push(spacer());
    head = head.push(actions);
    let mut col = column![head].spacing(6);
    if filter_open {
        let mut items = column![check_item(tk, v.preset == Preset::All, "All experiments".into(), r(RMsg::Preset(Preset::All)))];
        for p in presets {
            items = items.push(check_item(tk, v.preset == p, p.label(), r(RMsg::Preset(p.clone()))));
        }
        col = col.push(popover(tk, items, 240.0));
    }
    if more_open {
        col = col.push(popover(
            tk,
            column![
                super::overlays::menu_item(tk, "Copy rows as TSV".into(), Some("Ctrl+C: the selected row".into()), t.map(|_| r(RMsg::CopyVisible))),
                super::overlays::menu_item(tk, "Export CSV…".into(), app.keymap.hint("ledger.export"), t.map(|_| r(RMsg::ExportCsv))),
                container(small(tk, format!("Exports to {}", app.settings.data.export_dir))).padding([4, 10]),
            ],
            280.0,
        ));
    }
    col.into()
}

fn columns_menu<'a>(app: &'a App, slug: &str) -> El<'a> {
    let tk = &app.tk;
    let v = app.r.view(slug);
    let mut col = column![row![
        label(tk, "Columns"),
        spacer(),
        text_btn(tk, "Reset", Some(r(RMsg::ResetView)))
    ]
    .align_y(Alignment::Center)]
    .spacing(2);
    // Shown columns in order (with ← →), then the hidden ones.
    let mut keys: Vec<&str> = v.columns.iter().map(|s| s.as_str()).collect();
    keys.extend(
        ledger::COLUMNS
            .iter()
            .map(|c| c.key)
            .filter(|k| !v.shown(k)),
    );
    for k in keys {
        let c = ledger::col(k).unwrap();
        let on = v.shown(k);
        let check = button(
            row![
                icon_c(if on { Icon::SquareCheck } else { Icon::Square }, 16.0, if on { tk.text } else { tk.muted }),
                text(c.label).font(tk.ui).size(tk.size).color(tk.text)
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        )
        .padding([2, 6])
        .style(theme::ghost(tk, false))
        .on_press_maybe((k != "exp").then(|| r(RMsg::ColToggle(k.into()))));
        let mut line = row![].align_y(Alignment::Center).spacing(2);
        if on && k != "exp" {
            // The grip: move the column up or down the order.
            line = line.push(icon_c(Icon::Grip, 14.0, tk.faint));
        } else {
            line = line.push(gap(14.0));
        }
        line = line.push(check);
        line = line.push(spacer());
        if on && k != "exp" {
            line = line.push(icon_btn_sm(tk, Icon::ChevronUp, "Move earlier".into(), Some(r(RMsg::ColMove(k.into(), -1)))));
            line = line.push(icon_btn_sm(tk, Icon::ChevronDown, "Move later".into(), Some(r(RMsg::ColMove(k.into(), 1)))));
        }
        col = col.push(line);
    }
    container(scroll(tk, col.width(250).padding(pad(0.0, 10.0, 0.0, 0.0))).height(Length::Fill))
        .padding(10)
        .width(290)
        .height(Length::Fill)
        .style(theme::floating(tk))
        .into()
}

/// The ledger pane: toolbar, chart, virtual table; or the experiment detail.
pub fn ledger_pane(app: &App) -> El<'_> {
    let tk = &app.tk;
    let Some(slug) = crate::data::pane_slug(app) else {
        return need_comp(tk);
    };
    let t = app.r.table(&slug);
    let chart_h = if app.comp_tab() == Some(crate::app::CompTab::Progress) {
        300.0
    } else {
        220.0
    };
    let mut col = column![
        funnel_header(app, &slug),
        chart_block(app, &slug, chart_h),
        hairline(tk),
        toolbar(app, &slug, t.map(|t| &**t))
    ]
    .spacing(12);
    let body: El<'_> = match (&t, app.r.status(&Key::Ledger(slug.clone()))) {
        (Some(t), _) => {
            let vis = app.r.vis.get(&slug).map(|v| v.as_slice()).unwrap_or(&[]);
            let view = app.r.views.get(&slug);
            match view {
                Some(view) => super::table::ledger_table(
                    t,
                    view,
                    vis,
                    app.r.selected.get(&slug).map(|s| s.as_str()),
                    tk,
                    &app.settings.data.score_precision,
                    app.now,
                )
                .autoscroll(crate::bench::mode() == "scroll")
                .into(),
                None => small(tk, "…").into(),
            }
        }
        (None, st) => status_line(tk, st, "the ledger").unwrap_or_else(|| small(tk, "").into()),
    };
    let sel = app.r.selected.get(&slug).cloned();
    let foot = row![spacer()].push(sel.map(|e| -> El<'_> { row![secondary_btn(tk, "Copy row", Some(r(RMsg::CopyRow(e.clone())))), primary_btn(tk, format!("Open {e}"), Some(r(RMsg::OpenExp(slug.clone(), e))))].spacing(8).into() })).spacing(8).align_y(Alignment::Center);
    let table = container(body).height(Length::Fill).width(Length::Fill);
    // The columns menu sits beside the table, so the table stays in view while you choose.
    col = col.push(if app.r.columns_menu {
        row![columns_menu(app, &slug), table]
            .spacing(10)
            .height(Length::Fill)
    } else {
        row![table].height(Length::Fill)
    });
    if app.r.selected.contains_key(&slug) {
        col = col.push(foot);
    }
    col.height(Length::Fill).into()
}

fn kv<'a>(tk: &Tokens, k: &'a str, v: String) -> El<'a> {
    row![label(tk, k).width(110), small(tk, v).color(tk.text)]
        .spacing(10)
        .align_y(Alignment::Center)
        .into()
}

/// The diff, one line per row: tinted added and removed lines, muted hunk headers.
pub fn diff_lines<'a>(tk: &Tokens, diff: &str, max: usize) -> El<'a> {
    let mut col = column![].spacing(0);
    for (i, l) in diff.lines().enumerate() {
        if i >= max {
            col = col.push(container(small(tk, format!("{} more lines", diff.lines().count() - max))).padding([4, 8]));
            break;
        }
        let (c, bg) = if l.starts_with("+++") || l.starts_with("---") || l.starts_with("diff ") || l.starts_with("index ") {
            (tk.muted, None)
        } else if l.starts_with('+') {
            (tk.text, Some(theme::alpha(tk.diff_add, 0.10)))
        } else if l.starts_with('-') {
            (tk.text, Some(theme::alpha(tk.diff_del, 0.10)))
        } else if l.starts_with("@@") {
            (tk.muted, None)
        } else {
            (tk.text2, None)
        };
        let line = container(text(l.to_string()).font(tk.mono).size(tk.mono_size).color(c).wrapping(iced::widget::text::Wrapping::None)).padding([0, 8]).width(Length::Fill);
        col = col.push(match bg {
            Some(b) => line.style(theme::bg(b)),
            None => line,
        });
    }
    crate::ui::scroll(tk, col).direction(scrollable::Direction::Horizontal(theme::scrollbar())).style(theme::scroll(tk)).into()
}

/// The experiment drawer: the detail of one experiment over whatever screen is open (the
/// ledger, Live's rail and result cards, Needs you, the palette). Esc or Ctrl+W closes it.
pub fn detail_drawer(app: &App) -> Option<El<'_>> {
    let tk = &app.tk;
    let (slug, exp) = app.r.detail.as_ref()?;
    let w = if app.detail_wide { Length::Fill } else { Length::Fixed(720.0f32.min((app.size.width - 120.0).max(360.0))) };
    let panel = container(detail(app, slug, exp)).padding(18).width(w).height(Length::Fill).style(theme::floating(tk));
    // `opaque` so hover and clicks stop at the drawer (no tooltips or row selection behind it).
    let scrim = opaque(iced::widget::mouse_area(container(Space::new()).width(Length::Fill).height(Length::Fill)).on_press(r(RMsg::CloseDetail)));
    let row_: El<'_> = if app.detail_wide { row![opaque(panel)].into() } else { row![scrim, opaque(panel)].into() };
    Some(container(row_).width(Length::Fill).height(Length::Fill).padding(pad(theme::space::TITLE_BAR + 1.0, 0.0, 0.0, 0.0)).style(theme::bg(theme::alpha(tk.scrim, 0.5))).into())
}

fn detail<'a>(app: &'a App, slug: &'a str, exp: &'a str) -> El<'a> {
    let tk = &app.tk;
    let prec = app.settings.data.score_precision.as_str();
    let ek = Key::Exp(slug.into(), exp.into());
    let tabs = super::shell::segmented(
        tk,
        vec![
            ("Summary".into(), app.r.detail_tab == DetailTab::Summary, Some(r(RMsg::DetailTab(DetailTab::Summary)))),
            ("Diff vs parent".into(), app.r.detail_tab == DetailTab::Diff, Some(r(RMsg::DetailTab(DetailTab::Diff)))),
            ("solution.py".into(), app.r.detail_tab == DetailTab::Solution, Some(r(RMsg::DetailTab(DetailTab::Solution)))),
        ],
    );
    let km = &app.keymap;
    let name = app.vm.comp(slug).map(|c| c.name.clone()).unwrap_or_else(|| slug.to_string());
    // A running experiment can be stopped from here (the service confirms first).
    let running = matches!(app.r.got.get(&ek), Some(Got::Exp(d)) if d.row.status.as_deref() == Some("running"));
    let stop: El<'_> = if running { crate::screens::comp::stop_exp_btn(app, slug, exp) } else { Space::new().into() };
    let head = row![
        section(tk, exp),
        // Fill and clip: a long competition name must not push the controls off the header.
        container(small(tk, format!("· {name}")).wrapping(iced::widget::text::Wrapping::None)).width(Length::Fill).clip(true),
        tabs,
        stop,
        text_btn(tk, "Transcript ›", Some(crate::screens::c(crate::screens::CMsg::ShowRun(slug.to_string(), exp.to_string())))),
        icon_btn(tk, Icon::Refresh, "Reload".into(), Some(r(RMsg::Refresh(ek.clone()))), false),
        icon_btn(tk, if app.detail_wide { Icon::Minimize } else { Icon::Maximize }, km.tip(if app.detail_wide { "Narrow the drawer" } else { "Widen the drawer" }, "pane.expand"), Some(Msg::PaneExpand), app.detail_wide),
        icon_btn(tk, Icon::X, km.tip("Close", "pane.close"), Some(r(RMsg::CloseDetail)), false),
    ]
    .spacing(8)
    .align_y(Alignment::Center);
    let Some(Got::Exp(d)) = app.r.got.get(&ek) else {
        return column![
            head,
            status_line(tk, app.r.status(&ek), "the experiment")
                .unwrap_or_else(|| small(tk, "").into())
        ]
        .spacing(12)
        .into();
    };
    let row_ = &d.row;
    let t = app.r.table(slug);
    let mut body = column![].spacing(10);
    match app.r.detail_tab {
        DetailTab::Summary => {
            let score = row_
                .holdout
                .map(|h| fmt::score(h, prec))
                .unwrap_or_else(|| "—".into());
            let delta = t
                .map(|t| t.cell(row_, "delta", prec, app.now))
                .unwrap_or_default();
            let mut stats = row![
                column![label(tk, "Holdout"), metric(tk, score)].spacing(2),
                column![label(tk, "Vs champion"), metric(tk, delta)].spacing(2),
                column![
                    label(tk, "LB"),
                    num(
                        tk,
                        row_.lb
                            .map(|v| fmt::score(v, prec))
                            .unwrap_or_else(|| "—".into())
                    )
                    .size(tk.metric)
                    .font(medium(tk.num_font))
                ]
                .spacing(2),
                column![
                    label(tk, "Status"),
                    txt(tk, crate::fmt::cap(&row_.status.clone().unwrap_or_default())).color(
                        if ledger::is_failed(row_) {
                            tk.red
                        } else {
                            tk.text
                        }
                    )
                ]
                .spacing(2),
            ]
            .spacing(32)
            .align_y(Alignment::End);
            if let Some(a) = &row_.audit {
                let flagged = ledger::is_flagged(row_);
                let c = if flagged { tk.warn } else { tk.good };
                stats = stats.push(column![label(tk, "Audit"), row![icon_c(if flagged { Icon::Alert } else { Icon::Check }, 14.0, c), txt(tk, crate::fmt::cap(a)).color(c)].spacing(6).align_y(Alignment::Center)].spacing(2));
            }
            body = body.push(stats);
            if !d.checks.is_empty() {
                body = body.push(super::stop_view::stop_diagram(app, &d.checks));
            }
            let commit = d.commit.clone().or(row_.commit.clone());
            let mut meta = column![].spacing(4);
            meta = meta.push(kv(
                tk,
                "Parent",
                row_.parent.clone().unwrap_or_else(|| "—".into()),
            ));
            meta = meta.push(kv(
                tk,
                "Family",
                row_.family.clone().unwrap_or_else(|| "—".into()),
            ));
            meta = meta.push(kv(
                tk,
                "When",
                row_.ts
                    .as_deref()
                    .map(|ts| {
                        format!(
                            "{} ({})",
                            ledger::short_time(ts, app.now),
                            fmt::ago(ts, app.now)
                        )
                    })
                    .unwrap_or_default(),
            ));
            meta = meta.push(kv(
                tk,
                "Runtime",
                row_.runtime_s
                    .map(|s| fmt::span(s.round() as i64))
                    .unwrap_or_else(|| "—".into()),
            ));
            meta = meta.push(kv(
                tk,
                "Cost",
                row_.cost_usd
                    .map(|c| {
                        format!(
                            "${c:.3} · {} output tokens",
                            row_.output_tokens.unwrap_or(0)
                        )
                    })
                    .unwrap_or_else(|| "—".into()),
            ));
            meta = meta.push(
                row![
                    label(tk, "Kernel").width(110),
                    path_text(tk, row_.kernel_ref.as_deref().unwrap_or("—"), 48)
                ]
                .spacing(10)
                .align_y(Alignment::Center),
            );
            let commit_row: El<'_> = match commit {
                Some(c) => row![
                    label(tk, "Commit").width(110),
                    tip(
                        tk,
                        button(mono(tk, fmt::mid_hash(&c)).size(tk.small))
                            .padding(0)
                            .style(theme::ghost(tk, false))
                            .on_press(Msg::Copy(c.clone())),
                        format!("{c} · click to copy"),
                        iced::widget::tooltip::Position::Bottom
                    )
                ]
                .spacing(10)
                .align_y(Alignment::Center)
                .into(),
                None => kv(tk, "Commit", "not committed (git not linked)".into()),
            };
            meta = meta.push(commit_row);
            body = body.push(meta);
            if let Some(i) = &row_.idea {
                body = body.push(
                    column![label(tk, "Idea"), small(tk, i.clone()).color(tk.text)].spacing(4),
                );
            }
            if let Some(n) = &row_.notes {
                body = body.push(
                    column![
                        label(tk, "Worker notes"),
                        small(tk, n.clone()).color(tk.text)
                    ]
                    .spacing(4),
                );
            }
            if let Some(f) = &row_.failure {
                body = body.push(
                    column![label(tk, "Failure"), small(tk, f.clone()).color(tk.red)].spacing(4),
                );
            }
            if let Some(acc) = d.card.as_ref().and_then(|c| c.get("acceptance")) {
                if let Some(det) = acc.get("detail").and_then(|x| x.as_str()) {
                    body = body.push(
                        column![
                            label(tk, "Acceptance"),
                            small(tk, det.to_string()).color(tk.text)
                        ]
                        .spacing(4),
                    );
                }
            }
            for a in d.audits.iter().take(3) {
                let v = a.get("verdict").unwrap_or(a);
                body = body.push(
                    column![
                        label(tk, "Audit verdict"),
                        small(
                            tk,
                            format!(
                                "{} · claims ok: {} · {}",
                                v.get("verdict").and_then(|x| x.as_str()).unwrap_or("?"),
                                v.get("claims_ok")
                                    .map(|x| x.to_string())
                                    .unwrap_or_default(),
                                v.get("notes").and_then(|x| x.as_str()).unwrap_or("")
                            )
                        )
                        .color(tk.text)
                    ]
                    .spacing(4),
                );
            }
            if !d.jobs.is_empty() {
                let mut jc = column![label(tk, "Kaggle jobs")].spacing(3);
                for j in d.jobs.iter().take(6) {
                    jc = jc.push(job_line(app, j));
                }
                body = body.push(jc);
            }
            if !d.runs.is_empty() {
                body = body.push(
                    column![
                        label(tk, "Runs"),
                        small(
                            tk,
                            d.runs
                                .iter()
                                .map(|r| crate::screens::comp_model::run_who(&r.run, &r.role))
                                .collect::<Vec<_>>()
                                .join(" · ")
                        )
                        .color(tk.text)
                    ]
                    .spacing(4),
                );
            }
            body = body.push(
                row![
                    secondary_btn(tk, "Copy row as TSV", Some(r(RMsg::CopyRow(exp.into())))),
                    secondary_btn(
                        tk,
                        "Copy score",
                        row_.holdout.map(|h| Msg::Copy(format!("{h}")))
                    ),
                    secondary_btn(
                        tk,
                        "Inspect next prompt",
                        Some(r(RMsg::Drawer(Some((slug.into(), "experimenter".into())))))
                    )
                ]
                .spacing(6),
            );
        }
        DetailTab::Diff => {
            let dk = Key::Diff(slug.into(), exp.into());
            match app.r.got.get(&dk) {
                Some(Got::Diff(df)) => {
                    let against = df
                        .against
                        .clone()
                        .unwrap_or_else(|| "no parent (whole file)".into());
                    let (sa, sb) = (df.against_commit.as_deref().unwrap_or("—"), df.commit.as_deref().unwrap_or("—"));
                    let shas = format!("{} → {}", fmt::mid_hash(sa), fmt::mid_hash(sb));
                    let shas_tip = format!("Parent commit {sa} → this commit {sb}");
                    body = body.push(
                        row![
                            small(tk, format!("against {against}")).color(tk.text),
                            num(tk, format!("+{}", df.added))
                                .size(tk.small)
                                .color(tk.good),
                            num(tk, format!("\u{2212}{}", df.removed))
                                .size(tk.small)
                                .color(tk.red),
                            spacer(),
                            // The commits line only when there are commits to show.
                            if df.against_commit.is_some() || df.commit.is_some() { tip(tk, mono(tk, shas).color(tk.muted).size(tk.label), shas_tip, iced::widget::tooltip::Position::Bottom) } else { Space::new().into() },
                            icon_btn(tk, Icon::Copy, "Copy diff".into(), Some(Msg::Copy(df.diff.clone())), false)
                        ]
                        .spacing(10)
                        .align_y(Alignment::Center),
                    );
                    body = body.push(if df.diff.is_empty() {
                        small(tk, "Identical to the parent.").into()
                    } else {
                        diff_lines(tk, &df.diff, 1500)
                    });
                }
                _ => {
                    body = body.push(
                        status_line(tk, app.r.status(&dk), "the diff")
                            .unwrap_or_else(|| small(tk, "").into()),
                    )
                }
            }
        }
        DetailTab::Solution => match &d.solution {
            Some(sol) => {
                body = body.push(
                    row![
                        small(tk, format!("{} lines", sol.lines().count())),
                        spacer(),
                        icon_btn(tk, Icon::Copy, "Copy solution.py".into(), Some(Msg::Copy(sol.clone())), false)
                    ]
                    .align_y(Alignment::Center),
                );
                body = body.push(
                    crate::ui::scroll(tk, 
                        text(sol.clone())
                            .font(tk.mono)
                            .size(tk.mono_size)
                            .color(tk.text)
                            .wrapping(iced::widget::text::Wrapping::None),
                    )
                    .direction(scrollable::Direction::Horizontal(theme::scrollbar()))
                    .style(theme::scroll(tk)),
                );
            }
            None => body = body.push(small(tk, "solution.py was not kept for this experiment.")),
        },
    }
    column![
        head,
        hairline(tk),
        // Prose at the 760 page column (the diff and the code keep the width).
        crate::ui::scroll(tk, if app.r.detail_tab == DetailTab::Summary { container(body.padding(pad(4.0, 14.0, 20.0, 2.0))).max_width(theme::space::COLUMN + 40.0) } else { container(body.padding(pad(4.0, 14.0, 20.0, 2.0))) }).height(Length::Fill)
    ]
    .spacing(10)
    .height(Length::Fill)
    .into()
}

fn js<'a>(v: &'a serde_json::Value, k: &str) -> &'a str {
    v.get(k).and_then(|x| x.as_str()).unwrap_or("")
}

fn job_line<'a>(app: &'a App, j: &serde_json::Value) -> El<'a> {
    let tk = &app.tk;
    let status = js(j, "status").to_string();
    let c = match status.to_lowercase().as_str() {
        // Colour only running and failed rows.
        "error" | "failed" | "cancelacknowledged" => tk.red,
        "running" => tk.accent,
        _ => tk.muted,
    };
    let elapsed = j
        .get("elapsed_s")
        .and_then(|x| x.as_f64())
        .map(|s| fmt::span(s.round() as i64))
        .unwrap_or_default();
    let ts = j
        .get("ts")
        .and_then(|x| x.as_str())
        .map(|t| ledger::short_time(t, app.now))
        .unwrap_or_default();
    row![
        num(tk, ts).size(tk.label).color(tk.muted).width(92),
        num(tk, js(j, "exp").to_string()).size(tk.small).width(58),
        small(tk, js(j, "kind").to_string())
            .color(tk.text)
            .width(64),
        small(tk, js(j, "accel").to_string()).width(56),
        text(status).font(tk.ui).size(tk.small).color(c).width(84),
        num(tk, elapsed)
            .size(tk.label)
            .color(tk.muted)
            .width(64),
        path_text(tk, js(j, "kernel_ref"), 40),
    ]
    .spacing(8)
    .align_y(Alignment::Center)
    .into()
}

fn meter_bar<'a>(tk: &Tokens, frac: f64, warn: f64, w: f32) -> El<'a> {
    let f = frac.clamp(0.0, 1.0) as f32;
    let c = if frac >= warn { tk.amber } else { tk.good };
    container(
        container(Space::new())
            .width(w * f)
            .height(8)
            .style(theme::panel(c, c, 4.0)),
    )
    .width(w)
    .height(8)
    .style(theme::panel(tk.composer, tk.composer, 4.0))
    .into()
}

/// `kaggle quota` JSON: (used, total) GPU hours when known. Reads the CLI's list form
/// (`[{"resource": "GPU", "used": "7.5h", "total": "30h"}, ...]`) and flat objects.
pub fn quota_hours(q: &serde_json::Value) -> (Option<f64>, Option<f64>) {
    fn hours(v: Option<&serde_json::Value>) -> Option<f64> {
        let v = v?;
        v.as_f64().or_else(|| v.as_str().and_then(|s| s.trim().trim_end_matches(['h', 'H']).trim().parse().ok()))
    }
    if let Some(gpu) = q.as_array().and_then(|a| a.iter().find(|r| r.get("resource").and_then(|x| x.as_str()).is_some_and(|x| x.eq_ignore_ascii_case("gpu")))) {
        return (hours(gpu.get("used")), hours(gpu.get("total")));
    }
    let find = |keys: &[&str]| keys.iter().find_map(|k| hours(q.get(*k)));
    (find(&["gpu_used_hours", "gpuUsedHours", "used_hours", "gpu_hours_used"]), find(&["gpu_quota_hours", "gpuQuotaHours", "quota_hours", "gpu_hours_total"]))
}

/// The GPU ledger: the weekly pool, each competition's cap, use, open reservations and
/// pacing line, the learned billing multipliers and this week's rows.
fn gpu_ledger(app: &App) -> El<'_> {
    let tk = &app.tk;
    let k = Key::Gpu;
    let mut col = column![row![label(tk, "GPU ledger"), spacer(), icon_btn(tk, crate::icons::Icon::Refresh, "Reload the GPU ledger".into(), Some(r(RMsg::GpuRead)), false)].align_y(Alignment::Center)].spacing(6);
    let Some(Got::Gpu(g)) = app.r.got.get(&k) else {
        if let Some(l) = status_line(tk, app.r.status(&k), "the GPU ledger") {
            col = col.push(l);
        }
        return col.into();
    };
    let twelve = app.settings.general.clock == "12h";
    let mut pool = vec![];
    if let Some(p) = g.pool_h {
        pool.push(format!("pool {p:.1} h"));
    }
    if let Some(p) = g.pool_remaining_h {
        pool.push(format!("{p:.1} h left after open reservations"));
    }
    if g.user_reserve_h > 0.0 {
        pool.push(format!("{:.1} h kept for you", g.user_reserve_h));
    }
    if let Some(r0) = &g.resets_at {
        pool.push(format!("resets {}", fmt::clock(r0, twelve)));
    }
    if !pool.is_empty() {
        col = col.push(small(tk, pool.join(" · ")).color(tk.text));
    }
    if let Some(w) = g.share_elapsed {
        col = col.push(small(tk, format!("{:.0}% of the week gone: pacing allows cap × min(1, 1.5 × {:.2})", w * 100.0, w)));
    }
    let h = |s: &'static str, w: f32| label(tk, s).width(w);
    let mut t = column![row![h("Competition", 110.0), h("Used / cap", 120.0), h("Open", 50.0), h("Pace", 50.0), h("Left", 50.0)].spacing(6)].spacing(4);
    for c in &g.comps {
        let cap = c.effective_cap_h.max(0.0);
        let over_pace = c.pace_allowed_h.is_some_and(|p| c.used_h + c.open_h > p + 1e-9);
        let over_cap = cap > 0.0 && c.used_h + c.open_h > cap;
        t = t.push(
            row![
                small(tk, app.vm.comp(&c.slug).map(|x| x.name.clone()).unwrap_or_else(|| c.slug.clone())).color(tk.text).width(110),
                num(tk, format!("{:.1} / {:.1} h", c.used_h, cap)).size(tk.label).color(if over_cap { tk.red } else { tk.text }).width(120),
                num(tk, format!("{:.1}", c.open_h)).size(tk.label).width(50),
                num(tk, c.pace_allowed_h.map(|p| format!("{p:.1}")).unwrap_or_else(|| "—".into())).size(tk.label).color(if over_pace { tk.amber } else { tk.muted }).width(50),
                num(tk, format!("{:.1}", c.remaining_h)).size(tk.label).width(50),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        );
        let mut notes = vec![];
        if (c.effective_cap_h - c.cap_h).abs() > 0.05 {
            notes.push(format!("asked {:.1} h, scaled to the pool", c.cap_h));
        }
        if let Some(r0) = c.package_reserve_h {
            notes.push(format!("package rehearsals {:.1} of {r0:.1} h reserved", c.package_h));
        }
        if !notes.is_empty() {
            t = t.push(small(tk, notes.join(" · ")).color(tk.faint));
        }
    }
    if g.comps.is_empty() {
        t = t.push(small(tk, "No competition has a GPU cap."));
    }
    col = col.push(t);
    if !g.multipliers.is_empty() {
        col = col.push(small(tk, format!("Billed hours per wall-clock hour: {}", g.multipliers.iter().map(|m| format!("{} ×{:.2} ({} samples)", m.accel, m.multiplier, m.samples)).collect::<Vec<_>>().join(" · "))));
    }
    if g.rows.is_empty() {
        col = col.push(small(tk, "No GPU reservations this week."));
    } else {
        col = col.push(label(tk, "This week"));
        for x in g.rows.iter().rev().take(40) {
            let used = x.used_h.map(|u| format!(" · used {u:.2} h")).unwrap_or_default();
            col = col.push(small(tk, format!("{} · {} · {} {} · {} · reserved {:.2} h{used}{}", fmt::clock(&x.ts, twelve), x.kind, x.comp, x.exp, x.accel, x.reserved_h, if x.purpose == "package" { " · package" } else { "" })).color(tk.text));
        }
    }
    if let Some(at) = &g.quota_at {
        col = col.push(small(tk, format!("Quota as read {} (the ledger never calls Kaggle)", fmt::ago(at, app.now))).color(tk.faint));
    }
    col.into()
}

/// The Jobs & quota pane.
pub fn jobs_pane(app: &App) -> El<'_> {
    let tk = &app.tk;
    let Some(slug) = crate::data::pane_slug(app) else {
        return need_comp(tk);
    };
    let mut col = column![].spacing(14);
    // Quota and pacing.
    let mut q = column![row![
        label(tk, "Kaggle GPU quota"),
        spacer(),
        secondary_btn(
            tk,
            "Read quota",
            (app.vm.conn == crate::model::Conn::Connected).then(|| r(RMsg::QuotaRead))
        )
    ]
    .align_y(Alignment::Center)]
    .spacing(6);
    match app
        .r
        .got
        .get(&Key::Quota)
        .and_then(|g| if let Got::Quota(q) = g { Some(q) } else { None })
        .or(app.vm.quota.as_ref())
    {
        Some(qq) => {
            let (used, total) = quota_hours(&qq.quota);
            match (used, total) {
                (Some(u), Some(t)) if t > 0.0 => {
                    // The weekly pacing line (mechanics.md): use so far ≤ cap × min(1, 1.5 × week share elapsed).
                    let ledger_week = match app.r.got.get(&Key::Gpu) {
                        Some(Got::Gpu(g)) => g.share_elapsed,
                        _ => None,
                    };
                    // Kaggle's week, from the GPU ledger only (Claude's usage week is another
                    // clock).
                    let week = ledger_week;
                    q = q.push(
                        row![
                            meter_bar(tk, u / t, 0.9, 220.0),
                            num(tk, format!("{u:.1} / {t:.0} h this week")).size(tk.small)
                        ]
                        .spacing(10)
                        .align_y(Alignment::Center),
                    );
                    if let Some(w) = week {
                        q = q.push(small(
                            tk,
                            format!(
                                "Pacing allows {:.1} h by now (1.5 × {:.0}% of the week elapsed)",
                                (t * (1.5 * w).min(1.0)).min(t),
                                w * 100.0
                            ),
                        ));
                    } else {
                        q = q.push(small(tk, "Pacing: the GPU ledger has not said where Kaggle's week is yet.").color(tk.muted));
                    }
                }
                _ => q = q.push(small(tk, "Kaggle answered, but its reply has no GPU hours this app can read.").color(tk.text2)),
            }
        }
        None => {
            let why = match app.r.status(&Key::Quota) {
                Status::Failed(e, _) => format!("Could not read the quota: {}", fmt::first_line(e)),
                Status::Offline => "Not connected: the quota has not been read yet.".into(),
                Status::Loading => "Reading the quota…".into(),
                _ => "Not read yet: Read quota asks Kaggle.".into(),
            };
            q = q.push(small(tk, why));
        }
    }
    // A failed refresh while older numbers are on screen (either copy).
    let stale = app.r.err.get(&Key::Quota).filter(|_| app.r.got.contains_key(&Key::Quota)).or_else(|| app.vm.fetch_err.get(&crate::model::Fetch::Quota));
    if let Some(e) = stale {
        q = q.push(error_line(tk, format!("Could not refresh the Kaggle quota: {} · the numbers above are older", fmt::first_line(e)), (app.vm.conn == crate::model::Conn::Connected).then(|| r(RMsg::QuotaRead))));
    }
    col = col.push(q);
    // Sessions and slots (the governors).
    if let Some(st) = &app.vm.status {
        let ks = &st.kaggle_sessions;
        let n = |k: &str| ks.get(k).and_then(|x| x.as_u64()).unwrap_or(0);
        let cs = &st.claude_slots;
        let mut g = column![label(tk, "Sessions in use")].spacing(6);
        g = g.push(
            row![
                small(tk, "Kaggle GPU").width(100),
                meter_bar(tk, n("gpu") as f64 / n("gpu_cap").max(1) as f64, 1.0, 120.0),
                num(tk, format!("{} / {}", n("gpu"), n("gpu_cap"))).size(tk.small)
            ]
            .spacing(10)
            .align_y(Alignment::Center),
        );
        g = g.push(
            row![
                small(tk, "Kaggle CPU").width(100),
                meter_bar(tk, n("cpu") as f64 / n("cpu_cap").max(1) as f64, 1.0, 120.0),
                num(tk, format!("{} / {}", n("cpu"), n("cpu_cap"))).size(tk.small)
            ]
            .spacing(10)
            .align_y(Alignment::Center),
        );
        let (cu, cc) = (
            cs.get("in_use").and_then(|x| x.as_u64()).unwrap_or(0),
            cs.get("cap").and_then(|x| x.as_u64()).unwrap_or(0),
        );
        g = g.push(
            row![
                small(tk, "Claude slots").width(100),
                meter_bar(tk, cu as f64 / cc.max(1) as f64, 1.0, 120.0),
                num(tk, format!("{cu} / {cc}")).size(tk.small)
            ]
            .spacing(10)
            .align_y(Alignment::Center),
        );
        col = col.push(g);
    }
    col = col.push(gpu_ledger(app));
    // Jobs.
    let jk = Key::Jobs(slug.clone());
    let mut jc = column![row![
        label(tk, "Kaggle jobs"),
        spacer(),
        icon_btn(
            tk,
            crate::icons::Icon::Refresh,
            "Reload jobs".into(),
            Some(r(RMsg::Refresh(jk.clone()))),
            false
        )
    ]
    .align_y(Alignment::Center)]
    .spacing(4);
    match app.r.got.get(&jk) {
        Some(Got::Jobs(j)) => {
            if !j.pending.is_empty() {
                jc = jc.push(
                    small(tk, format!("Waiting on {} kernel(s):", j.pending.len())).color(tk.amber),
                );
                for p in j.pending.iter().take(10) {
                    jc = jc.push(
                        row![
                            small(tk, format!("{} · {} ·", js(p, "exp"), js(p, "mode"))).color(tk.text),
                            path_text(tk, js(p, "kernel_ref"), 48)
                        ]
                        .spacing(4),
                    );
                }
            }
            if j.jobs.is_empty() {
                jc = jc.push(small(tk, "No Kaggle jobs yet."));
            }
            for x in j.jobs.iter().take(200) {
                jc = jc.push(job_line(app, x));
            }
        }
        _ => {
            jc = jc.push(
                status_line(tk, app.r.status(&jk), "jobs").unwrap_or_else(|| small(tk, "").into()),
            )
        }
    }
    col = col.push(jc);
    col.into()
}
