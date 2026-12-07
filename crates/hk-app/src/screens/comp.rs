//! The competition view: a tab bar (Progress · Ideas & Plan · Live · More, docs/ui-ia-plan.md
//! §R) over one tab. Live is the run: header strip, task-stage card with the activity timer,
//! recent result cards and the "Recent results" rail, the worker strip (stop, expand), the
//! hk-ui transcript with its toolbar (role filter, tools collapse/expand, find, F8, copy), the
//! open gates of this competition, the composer (an idea or a message to the strategist; slash
//! commands; drafts kept). Progress hosts the ledger, the trajectory tree and the objective;
//! Ideas & Plan the plan, ideas, directions and research; More jobs and the records.

use super::comp_model::{self as cm, Mode, St};
use super::widgets::title;
use super::{c, g, run_exp, Ask, CMsg, DKey, GMsg, Got};
use crate::app::{App, CompTab, Msg, OnOk, Pane, ProgressMode, Route, Tone, Undo};
use crate::fmt;
use crate::theme;
use crate::ui::*;
use hk_proto::methods as m;
use iced::widget::{button, column, container, mouse_area, opaque, row, stack, text, text_input, Space};
use iced::{Alignment, Length, Task};
use serde_json::json;

pub const FIND_ID: &str = "transcript-find";
pub const COMPOSER_ID: &str = "comp-composer";
pub const ASK_ID: &str = "ask-input";

fn draft_key(slug: &str) -> String {
    format!("compose:{slug}")
}

pub fn draft(app: &App, slug: &str) -> String {
    app.layout.drafts.get(&draft_key(slug)).cloned().unwrap_or_default()
}

/// The experiment an exp-taking action defaults to: the one in focus, the transcript's, the
/// latest finished, else the champion.
pub fn default_exp(app: &App, slug: &str) -> Option<String> {
    app.focus_exp
        .clone()
        .or_else(|| app.sx.comp.run.as_deref().and_then(run_exp).filter(|_| app.tslug.as_deref() == Some(slug)))
        .or_else(|| cm::recent_results(app.sx.store.log(&DKey::Log(slug.into())), 1).first().map(|r| r.0.clone()))
        .or_else(|| app.vm.comp(slug).and_then(|c| c.champion.as_ref().map(|c| c.exp.clone())))
}

/// The experiment the task-stage card follows: the one the last `exp.stage` event was about,
/// else the live experimenter run's, else the latest started in the log, else the newest run's.
pub fn stage_exp(app: &App, slug: &str) -> Option<String> {
    let runs = app.sx.store.runs(slug);
    let newest = |live: bool| runs.iter().filter(|r| r.role == "experimenter" && (!live || r.live)).max_by_key(|r| r.started.clone().unwrap_or_default()).and_then(|r| r.exp.clone());
    app.vm
        .exp_stage
        .get(slug)
        .map(|s| s.exp.clone())
        .or_else(|| newest(true))
        .or_else(|| cm::latest_started(app.sx.store.log(&DKey::Log(slug.into()))).map(|x| x.0))
        .or_else(|| newest(false))
}

/// The task-stage card's model (from `exp.stages`).
pub fn stage_vm(app: &App, slug: &str) -> Option<cm::StageVm> {
    let exp = stage_exp(app, slug)?;
    let st = app.sx.store.stages(slug, &exp)?;
    if st.stages.is_empty() {
        return None;
    }
    let idea = cm::latest_started(app.sx.store.log(&DKey::Log(slug.into()))).filter(|x| x.0 == exp).map(|x| x.1).unwrap_or_default();
    Some(cm::StageVm::from_stages(st, idea))
}

/// Send one composer / Actions-menu call.
/// Manual runs on a paused competition (`ActParams.force`): asked first, then sent with
/// `force: true` (and `confirm`, since the user has just confirmed the spend).
const FORCEABLE: [&str; 6] = [m::ACT_STEP, m::ACT_RERUN, m::ACT_STRATEGIST, m::ACT_AUDIT, m::ACT_RECONCILE, m::ACT_SPLIT];

pub fn send_call(app: &mut App, slug: &str, call: cm::Call) {
    let mut call = call;
    if FORCEABLE.contains(&call.method) && app.vm.comp(slug).is_some_and(|c| c.activity == "paused") && call.params.get("force").is_none() {
        call.params["force"] = json!(true);
        let on_ok = OnOk::Toast(format!("{}: done", call.label));
        app.confirm = Some(crate::app::Confirm {
            summary: format!("{slug} is paused. Run “{}” anyway? It spends Claude usage and Kaggle quota; the competition stays paused.", call.label),
            rows: crate::app::diff_rows(&json!({"paused": true, "run": null}), &json!({"paused": true, "run": call.method})),
            method: call.method.into(),
            params: call.params,
            pending: crate::app::Pending { label: call.label, on_ok },
        });
        return;
    }
    let keys = match call.method {
        m::IDEA_WITHDRAW => vec![DKey::Ideas(slug.into())],
        m::DIRECTIONS_ADD => vec![DKey::Directions(slug.into()), DKey::Tombstones(slug.into())],
        m::PLAN_VETO | m::PLAN_APPLY => vec![DKey::Plan(slug.into()), DKey::PlanHistory(slug.into())],
        _ => vec![],
    };
    let on_ok = match call.method {
        m::IDEA_ADD => OnOk::Screen(Got::IdeaAdded(slug.into())),
        m::GATE_APPROVE | m::GATE_REJECT | m::PLAN_VETO | m::PLAN_APPLY => OnOk::Screen(Got::Decided(slug.into(), call.params["id"].as_str().or(call.params["gate"].as_str()).unwrap_or("").into(), format!("{} done", call.label))),
        _ => match call.undo {
            Some((um, up)) => OnOk::Undoable(format!("{} done", call.label), Undo::Call { method: um.into(), params: up, label: call.label.clone() }),
            None if keys.is_empty() => OnOk::Toast(format!("{}: done", call.label)),
            None => OnOk::Screen(Got::Wrote(format!("{}: done", call.label), keys)),
        },
    };
    app.call(call.method, call.params, call.label, on_ok);
}

pub fn update(app: &mut App, msg: CMsg) -> Task<Msg> {
    let slug = app.current_slug();
    match msg {
        CMsg::Hide(bit) => {
            app.sx.comp.hide ^= bit;
            app.transcript.set_role_filter(!app.sx.comp.hide & 31);
        }
        CMsg::ViewMenu(o) => app.sx.comp.view_menu = o,
        CMsg::ToolsOpen(o) => {
            app.sx.comp.tools_open = o;
            app.transcript.set_all_tools_expanded(o);
        }
        CMsg::FindOpen => {
            app.sx.comp.find_open = true;
            return Task::batch([iced::widget::operation::focus(FIND_ID), iced::widget::operation::select_all(FIND_ID)]);
        }
        CMsg::FindClose => {
            app.sx.comp.find_open = false;
            app.sx.comp.find = None;
            app.transcript.find_clear();
        }
        CMsg::FindInput(q) => {
            app.sx.comp.find_q = q.clone();
            if q.trim().is_empty() {
                app.transcript.find_clear();
                app.sx.comp.find = None;
            } else {
                let n = app.transcript.find(&q);
                app.sx.comp.find = if n == 0 { Some((0, 0)) } else { app.transcript.find_next() };
            }
        }
        CMsg::FindNext => app.sx.comp.find = app.transcript.find_next().or(app.sx.comp.find),
        CMsg::FindPrev => app.sx.comp.find = app.transcript.find_prev().or(app.sx.comp.find),
        CMsg::NextStop => {
            let t = &app.transcript;
            let n = t.len();
            let st = t.scroll_state();
            let from = t.index_of(st.item).unwrap_or(0);
            let target = cm::next_stop(n, from, |i| t.content(i).map(|c| cm::is_stop(&c)).unwrap_or(false));
            match target {
                Some(i) => app.transcript.scroll_to_item(i),
                None => app.toast("No experiment, gate or error in this transcript", Tone::Info),
            }
        }
        CMsg::Focus => app.sx.comp.focus = !app.sx.comp.focus,
        CMsg::Bottom => app.transcript.jump_to_bottom(),
        CMsg::PickRun(label) => {
            if let Some(s) = &slug {
                let opts = run_picker_options(app, s);
                if let Some((_, pick)) = opts.into_iter().find(|o| o.0 == label) {
                    if pick != app.sx.comp.pick {
                        app.sx.comp.pick = pick.clone();
                        app.send(crate::backend::Cmd::WatchRun(pick));
                    }
                }
            }
        }
        CMsg::Compose(t) => {
            if let Some(s) = &slug {
                app.sx.comp.note = None;
                if t.is_empty() {
                    app.layout.drafts.remove(&draft_key(s));
                } else {
                    app.layout.drafts.insert(draft_key(s), t);
                }
                app.save_layout();
            }
        }
        CMsg::Mode(md) => app.sx.comp.mode = md,
        CMsg::Send => {
            let Some(s) = slug else { return Task::none() };
            let text_s = draft(app, &s);
            match cm::compose(&s, app.sx.comp.mode, &text_s) {
                Ok(call) => {
                    app.layout.drafts.remove(&draft_key(&s));
                    app.save_layout();
                    app.sx.comp.note = None;
                    send_call(app, &s, call);
                }
                Err(e) if e.is_empty() => {}
                Err(e) => app.sx.comp.note = Some(e),
            }
        }
        CMsg::Act(id, arg) => {
            app.menu = None;
            let Some(s) = slug else { return Task::none() };
            if id == "step" && arg.trim().is_empty() {
                let top = app.sx.store.ideas(&s).and_then(|l| super::ideas_model::top_queued(l).map(|i| i.draft.text.clone()));
                let top = top.or_else(|| app.vm.ideas.get(&s).and_then(|l| l.iter().find(|i| i.status == "queued").map(|i| i.text.clone())));
                app.sx.ask = Some(Ask { slug: s, action: "step".into(), title: "Run one experiment".into(), body: "The idea the worker implements now (the top queued idea by default). The service then asks to confirm: it spends Claude usage and Kaggle quota.".into(), input: top.unwrap_or_default() });
                return iced::widget::operation::focus(ASK_ID);
            }
            match cm::action_call(&s, &id, &arg) {
                Ok(call) => send_call(app, &s, call),
                Err(e) => app.toast(e, Tone::Info),
            }
        }
        CMsg::AskInput(t) => {
            if let Some(a) = &mut app.sx.ask {
                a.input = t;
            }
        }
        CMsg::AskSend => {
            if let Some(a) = app.sx.ask.take() {
                match cm::action_call(&a.slug, &a.action, &a.input) {
                    Ok(call) => send_call(app, &a.slug, call),
                    Err(e) => {
                        app.toast(e, Tone::Info);
                        app.sx.ask = Some(a);
                    }
                }
            }
        }
        CMsg::AskCancel => app.sx.ask = None,
        CMsg::StopOp(op) => app.call(m::OP_CANCEL, json!({"op_id": op}), "Stop", OnOk::Toast("Stop requested".into())),
        CMsg::StopWorker(s, run) => {
            // The service confirms first (needs_confirmation: what is lost, requeue or drop);
            // the shared dialog shows it and resends with confirm: true.
            let mut p = json!({"slug": s});
            match (run_exp(&run), app.sx.store.runs(&s).iter().find(|r| r.run == run)) {
                (Some(e), _) => {
                    p["exp"] = json!(e);
                    p["requeue"] = json!(true);
                }
                (None, Some(r)) => p["role"] = json!(r.role),
                (None, None) => return Task::none(),
            }
            app.call(m::WORKER_STOP, p, format!("Stop {run}"), OnOk::Screen(Got::Wrote(format!("{run}: stop sent"), vec![DKey::Runs(s.clone())])));
        }
        CMsg::StopExp(s, e) => {
            // The service confirms first (what is lost, the idea requeued); the shared dialog
            // shows it and resends with confirm: true. A finished experiment is a no-op.
            app.call(m::EXP_STOP, json!({"slug": s, "exp": e}), format!("Stop {e}"), OnOk::Screen(Got::ExpStopped(s.clone(), e.clone())));
        }
        CMsg::CopyLast => {
            let t = &app.transcript;
            let last = (0..t.len()).rev().find(|i| matches!(t.content(*i).as_deref(), Some(hk_ui::ItemContent::Markdown(_))));
            if let Some(txt) = last.and_then(|i| t.item_text(i, hk_ui::CopyFormat::Markdown)) {
                app.toast("Copied the last message", Tone::Ok);
                return iced::clipboard::write(txt);
            }
        }
        CMsg::OpenExp(s, e) => {
            app.sx.comp.view_menu = false;
            app.open_exp(&s, &e)
        }
        CMsg::OpenPane(p) => {
            app.sx.comp.view_menu = false;
            app.show_in_tab(p);
        }
        CMsg::Rail => {
            app.sx.comp.rail = !app.sx.comp.rail;
            app.sx.comp.view_menu = false;
            if let Some(s) = app.current_slug() {
                app.layout.comps.entry(s).or_default().panel_closed = !app.sx.comp.rail;
                app.save_layout();
            }
            super::refresh(app);
        }
        CMsg::Progress(m) => app.set_progress(m),
        CMsg::Strip => app.sx.comp.strip_open = !app.sx.comp.strip_open,
        CMsg::ShowRun(s, e) => {
            app.r.detail = None;
            if app.current_slug().as_deref() != Some(s.as_str()) {
                app.go(Route::Comp(s.clone()), true);
            }
            app.set_tab(CompTab::Live);
            let pick = crate::backend::RunPick::Exp(e);
            if app.sx.comp.pick != pick {
                app.sx.comp.pick = pick.clone();
                app.send(crate::backend::Cmd::WatchRun(pick));
            }
        }
        CMsg::More(t) => {
            match t {
                None => app.sx.comp.more_jobs = true,
                Some(t) => {
                    app.sx.comp.more_jobs = false;
                    app.r.tab = t;
                }
            }
            app.set_tab(CompTab::More);
        }
    }
    Task::none()
}

/// The result card of an experiment run, appended once to its transcript.
pub fn card_into_transcript(app: &mut App, slug: &str, exp: &str) {
    if app.tslug.as_deref() != Some(slug) || app.sx.comp.run.as_deref().and_then(run_exp).as_deref() != Some(exp) {
        return;
    }
    let run = app.sx.comp.run.clone();
    if app.sx.comp.carded == run {
        return;
    }
    let Some(d) = app.sx.store.exp(slug, exp) else { return };
    // Only a finished experiment has a result.
    let scored = d.card.is_some() || d.row.holdout.is_some() || d.row.status.as_deref().is_some_and(|s| s != "running");
    if !scored {
        return;
    }
    let dir = app.vm.comp(slug).map(|c| c.direction.clone()).unwrap_or_else(|| "max".into());
    let rc = cm::result_card(d, &dir, &app.settings.data.score_precision);
    app.transcript.push(cm::card_item(&rc));
    app.sx.comp.carded = run;
}

/// After a transcript reload: the "since you last looked" divider (before the first item
/// written after you last looked, by the items' timestamps) and the saved scroll.
pub fn divider_and_scroll(app: &mut App, slug: &str, _run: &str) {
    let len = app.transcript.len();
    let local = app.layout.comps.get(slug).and_then(|v| v.seen_at.clone());
    let service = app.vm.comp(slug).and_then(|c| c.since.seen_at.clone());
    let seen = [local, service].into_iter().flatten().filter_map(|t| crate::fmt::parse_ts(&t)).max();
    let line = app.vm.comp(slug).map(|c| c.since.line.clone()).unwrap_or_default();
    let label = if line.is_empty() { "since you last looked".to_string() } else { format!("since you last looked · {line}") };
    if let Some(i) = seen.and_then(|t| app.tapply_first_after(t)) {
        if i > 1 && i < len {
            app.transcript.set_divider(i, label);
        }
    }
    if app.sx.comp.restored.as_deref() != Some(slug) {
        app.sx.comp.restored = Some(slug.to_string());
        if let Some((i, off)) = app.layout.comps.get(slug).and_then(|v| v.scroll) {
            if let Some(id) = app.transcript.id(i.min(len.saturating_sub(1))) {
                app.transcript.restore_scroll(hk_ui::ScrollState { follow: false, item: id, offset: off });
            }
        }
    }
}

/// Leaving a competition: where the transcript was (only when not following) and when you
/// last looked.
pub fn remember(app: &mut App, slug: &str) {
    if app.tslug.as_deref() != Some(slug) {
        return;
    }
    let st = app.transcript.scroll_state();
    let idx = app.transcript.index_of(st.item);
    let v = app.layout.comps.entry(slug.to_string()).or_default();
    v.scroll = match (st.follow, idx) {
        (false, Some(i)) => Some((i, st.offset)),
        _ => None,
    };
    v.seen_at = Some(chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
    app.sx.comp.restored = None;
    app.save_layout();
}

// ---------- views ----------

/// The width everything in this screen lines up with: the transcript's text column.
fn col_w(app: &App) -> f32 {
    app.settings.transcript_column()
}

/// `e` centred in the transcript column, with the 24 px gutters.
fn in_column<'a>(app: &App, e: impl Into<El<'a>>) -> El<'a> {
    container(container(e).max_width(col_w(app))).padding([0.0, theme::space::GUTTER]).center_x(Length::Fill).into()
}

pub fn view<'a>(app: &'a App, slug: &'a str) -> El<'a> {
    let tk = &app.tk;
    let Some(cp) = app.vm.comp(slug) else {
        if app.vm.conn != crate::model::Conn::Connected {
            return crate::ui::screens::service_empty(app);
        }
        return empty_state(tk, Icon::Search, format!("'{slug}' is not in the service's list."), Some(("Open the overview", Msg::Nav(Route::Overview))));
    };
    if super::kickoff::in_kickoff(app, slug) {
        let body = super::kickoff::flow(app, slug);
        return column_page(tk, column![heading(tk, cp.name.clone()), small(tk, "Kickoff in progress: the loop starts when you approve the draft."), body].spacing(16));
    }
    let body: El<'a> = match app.sx.comp.tab {
        CompTab::Live => live(app, slug, cp),
        CompTab::Progress => progress(app, slug, cp),
        CompTab::Ideas => ideas_plan(app, slug),
        CompTab::More => more(app, slug),
    };
    let mut col = column![tab_bar(app, cp), hairline(tk)];
    // Off Live, the decisions of this competition in one line (Live keeps the next-step box
    // above the composer).
    if app.sx.comp.tab != CompTab::Live {
        if let Some(l) = super::strip::comp_line(app, slug) {
            col = col.push(container(l).padding(pad(8.0, theme::space::GUTTER, 0.0, theme::space::GUTTER)));
        }
    }
    let main: El<'a> = col.push(container(body).width(Length::Fill).height(Length::Fill)).into();
    match &app.sx.ask {
        Some(a) if a.slug == slug => stack![main, ask_dialog(app, a)].into(),
        _ => main,
    }
}

/// The tabs, then (off Live) the one-line status: champion, LB, experiments, paused; an
/// archived competition says so in one muted line.
fn tab_bar<'a>(app: &'a App, cs: &'a hk_proto::CompSummary) -> El<'a> {
    let tk = &app.tk;
    let cur = app.sx.comp.tab;
    let mut tabs = row![].spacing(4).align_y(Alignment::End);
    for t in CompTab::ALL {
        let on = t == cur;
        let mut lbl = row![text(t.label()).font(if on { semibold(tk.ui) } else { medium(tk.ui) }).size(tk.size).color(if on { tk.text } else { tk.muted }).wrapping(iced::widget::text::Wrapping::None)].spacing(6).align_y(Alignment::Center);
        // A live run: the accent dot on the Live tab (static; the clock does not tick for it).
        if t == CompTab::Live && app.vm.activity.get(&cs.slug).is_some_and(|a| a.live) {
            lbl = lbl.push(container(Space::new()).width(6).height(6).style(theme::panel(tk.accent, tk.accent, 3.0)));
        }
        let underline = container(Space::new()).width(Length::Fill).height(2).style(theme::bg(if on { tk.text } else { iced::Color::TRANSPARENT }));
        let b = button(column![container(lbl).padding([6, 10]), underline].width(Length::Shrink)).padding(0).style(theme::ghost(tk, false)).on_press(Msg::Tab(t));
        tabs = tabs.push(b);
    }
    let mut r = row![tabs].spacing(16).align_y(Alignment::Center);
    if cur != CompTab::Live {
        let prec = app.settings.data.score_precision.as_str();
        let mut parts: Vec<String> = vec![];
        if let Some(ch) = &cs.champion {
            parts.push(format!("Champion {} ({})", fmt::score(ch.holdout, prec), ch.exp));
            if let Some(lb) = ch.lb {
                parts.push(format!("LB {}", fmt::score(lb, prec)));
            }
        }
        parts.push(plural(cs.experiments as usize, "experiment", "experiments"));
        if cs.activity == "paused" {
            parts.push(if matches!(cs.pause_reason.as_deref(), Some("user") | None) { "Paused by you".into() } else { "Paused".into() });
        }
        r = r.push(spacer());
        r = r.push(container(meta(tk, parts.join(" · "))).clip(true));
    }
    let mut col = column![r].spacing(2);
    if app.vm.conn != crate::model::Conn::Connected {
        let s = &app.vm.service;
        col = col.push(row![icon_c(Icon::CircleAlert, 14.0, tk.warn), small(tk, format!("{}: showing what was last read.", if s.state == crate::model::ServiceState::Running { "Not connected" } else { s.state.label() })).color(tk.text2), link(tk, "Service ›", Some(Msg::Menu(Some(crate::app::Menu::Service))))].spacing(6).align_y(Alignment::Center));
    }
    if app.vm.conn == crate::model::Conn::Connected {
        // Data on screen whose last refresh failed: say so (it is older than it looks), with Retry.
        for (k, e) in app.r_stale(Some(&cs.slug)).into_iter().take(3) {
            let what = k.what();
            col = col.push(crate::ui::ledger_view::error_line(tk, format!("Could not refresh {what}: {} · showing what was last read", fmt::first_line(&e)), Some(Msg::R(crate::data::RMsg::Refresh(k)))));
        }
        for (f, e) in app.vm.fetch_err.iter().filter(|(f, _)| matches!(f, crate::model::Fetch::CompList | crate::model::Fetch::Gates) || matches!(f, crate::model::Fetch::Exps(s) | crate::model::Fetch::Ideas(s) | crate::model::Fetch::Git(s) if *s == cs.slug)).take(2) {
            col = col.push(crate::ui::ledger_view::error_line(tk, format!("Could not refresh {}: {} · showing what was last read", f.what(), fmt::first_line(e)), Some(Msg::RetryFetch(f.clone()))));
        }
    }
    if cs.meta.archived {
        col = col.push(meta(tk, "Archived: read-only. Unarchive it from the ⋯ menu to make changes."));
    }
    container(col).padding(pad(6.0, theme::space::GUTTER, 0.0, theme::space::GUTTER)).width(Length::Fill).into()
}

/// Progress: the ledger and chart, the trajectory tree, or (exact-objective) the objective.
fn progress<'a>(app: &'a App, slug: &'a str, cs: &'a hk_proto::CompSummary) -> El<'a> {
    let tk = &app.tk;
    let exact = cs.scorer == "exact_objective";
    let mut mode = app.sx.comp.progress;
    if mode == ProgressMode::Objective && !exact {
        mode = ProgressMode::Ledger;
    }
    let mut items = vec![("Ledger & chart".to_string(), mode == ProgressMode::Ledger, Some(c(CMsg::Progress(ProgressMode::Ledger)))), ("Trajectories".to_string(), mode == ProgressMode::Tree, Some(c(CMsg::Progress(ProgressMode::Tree))))];
    if exact {
        items.push(("Objective".to_string(), mode == ProgressMode::Objective, Some(c(CMsg::Progress(ProgressMode::Objective)))));
    }
    let seg = crate::ui::shell::segmented(tk, items);
    let body: El<'a> = match mode {
        ProgressMode::Ledger => crate::ui::ledger_view::ledger_pane(app),
        ProgressMode::Tree => scroll(tk, crate::ui::tree_view::pane(app, slug)).height(Length::Fill).into(),
        ProgressMode::Objective => scroll(tk, crate::ui::objective_view::pane(app)).height(Length::Fill).into(),
    };
    column![row![seg].align_y(Alignment::Center), container(body).width(Length::Fill).height(Length::Fill)].spacing(12).padding(pad(12.0, theme::space::GUTTER, 12.0, theme::space::GUTTER)).height(Length::Fill).into()
}

/// Ideas & Plan: the plan (pending changes with Veto / Apply), then ideas, directions,
/// research and dead ends.
fn ideas_plan<'a>(app: &'a App, slug: &'a str) -> El<'a> {
    let tk = &app.tk;
    let body = column![section(tk, "Plan"), super::plan::pane(app, slug), hairline(tk), section(tk, "Ideas"), super::ideas::pane(app, slug)].spacing(14);
    scroll(tk, container(container(body).max_width(1100)).padding(pad(16.0, theme::space::GUTTER, 48.0, theme::space::GUTTER)).center_x(Length::Fill)).height(Length::Fill).into()
}

/// More: jobs and quota, and the records (digest, event log, facts, audits, git, sources,
/// CV & package, competition settings), with the prompt inspector.
fn more<'a>(app: &'a App, slug: &'a str) -> El<'a> {
    let tk = &app.tk;
    let jobs = app.sx.comp.more_jobs;
    let item = |l: &'static str, on: bool, m: Msg| -> El<'a> {
        button(container(text(l).font(tk.ui).size(tk.size).color(if on { tk.text } else { tk.muted })).center_y(Length::Fill)).width(Length::Fill).height(32).padding([0, 10]).style(theme::row_style(tk, on, false)).on_press(m).into()
    };
    let mut nav = column![item("Jobs & quota", jobs, c(CMsg::More(None)))].spacing(2);
    for t in crate::data::Tab::ALL {
        nav = nav.push(item(t.label(), !jobs && app.r.tab == t, c(CMsg::More(Some(t)))));
    }
    nav = nav.push(container(hairline(tk)).padding([6, 0]));
    nav = nav.push(item("Inspect prompt", false, Msg::R(crate::data::RMsg::Drawer(Some((slug.to_string(), "experimenter".into()))))));
    let body: El<'a> = if jobs { crate::ui::ledger_view::jobs_pane(app) } else { crate::ui::records::body(app, slug) };
    let body = scroll(tk, container(container(body).max_width(theme::space::COLUMN + 160.0)).padding(pad(16.0, theme::space::GUTTER, 48.0, theme::space::GUTTER))).height(Length::Fill).width(Length::Fill);
    row![container(nav).width(190).padding(pad(16.0, 0.0, 0.0, 12.0)), vline(tk), body].height(Length::Fill).into()
}

/// Live: the run's transcript, its stage card and activity, the gate box and the composer;
/// the "Recent results" rail on the right when it is on.
fn live<'a>(app: &'a App, slug: &'a str, cp: &'a hk_proto::CompSummary) -> El<'a> {
    let tk = &app.tk;
    let top = column![header(app, cp)].spacing(6);
    let head = container(in_column(app, top)).padding(pad(10.0, 0.0, 6.0, 0.0)).width(Length::Fill);
    let has_t = app.tslug.as_deref() == Some(slug) && !app.transcript.is_empty();
    let body: El<'_> = if has_t {
        let tv = hk_ui::transcript_view(&app.transcript).on_link(Msg::Link);
        let tv: El<'_> = if crate::bench::mode() == "tscroll" { crate::bench::autoscroll(tv).into() } else { tv.into() };
        // Scrolled up: a floating "Jump to latest" (the transcript draws its own "N new" pill
        // when new items arrived below, so this one shows only when nothing is new).
        if app.transcript.is_following() || app.transcript.new_below() > 0 {
            tv
        } else {
            // A floating "Jump to latest", only while scrolled up.
            let n = app.transcript.new_below();
            let jump = button(row![icon_c(Icon::ArrowDown, 14.0, tk.text), text(if n > 0 { format!("{n} new") } else { "Jump to latest".into() }).font(medium(tk.ui)).size(tk.small).color(tk.text)].spacing(6).align_y(Alignment::Center))
                .padding([6, 12])
                .style(|_: &iced::Theme, st| {
                    let mut b = theme::ghost(&app.tk, false)(&iced::Theme::Dark, st);
                    if b.background.is_none() {
                        b.background = Some(iced::Background::Color(app.tk.popover));
                    }
                    b.border = iced::Border { color: app.tk.popover_line, width: 1.0, radius: theme::radius::FULL.into() };
                    b.shadow = iced::Shadow { color: app.tk.shadow, offset: iced::Vector::new(0.0, 4.0), blur_radius: 12.0 };
                    b
                })
                .on_press(c(CMsg::Bottom));
            stack![tv, container(jump).align_bottom(Length::Fill).center_x(Length::Fill).padding(pad(0.0, 0.0, 12.0, 0.0))].into()
        }
    } else if app.vm.conn == crate::model::Conn::Connected {
        empty_state(tk, Icon::Message, "The live transcript appears here once a worker runs.", Some(("Open Progress", Msg::Tab(CompTab::Progress))))
    } else {
        crate::ui::screens::service_empty(app)
    };
    let mut col = column![head, container(body).width(Length::Fill).height(Length::Fill)];
    // Under the latest item: the task-stage card, then the live activity line and workers.
    let mut live = column![].spacing(6);
    // What the shown run is doing between items (thinking, a tool running).
    if let Some(pl) = app.tstats.as_ref().filter(|_| app.tslug.as_deref() == Some(slug)).and_then(cm::pulse_line) {
        live = live.push(row![icon_c(Icon::CircleDot, 12.0, tk.accent), small(tk, pl).color(tk.muted)].spacing(6).align_y(Alignment::Center));
    }
    if !app.sx.comp.focus {
        if let Some(st) = stage_vm(app, slug) {
            live = live.push(stage_card(app, slug, &st));
            if let Some(l) = stage_line(app, slug, &st) {
                live = live.push(l);
            }
        } else if let Some(a) = crate::ui::screens::activity_line(app, slug) {
            live = live.push(a);
        }
        if let Some(w) = workers(app, slug) {
            live = live.push(w);
        }
    }
    col = col.push(container(in_column(app, live)).padding(pad(4.0, 0.0, 0.0, 0.0)));
    if let Some(gd) = gates_dock(app, slug) {
        col = col.push(gd);
    }
    col = col.push(composer(app, slug));
    let main: El<'_> = col.into();
    // The main column gets only the width left of the panel and is clipped to it: its one-line
    // (`Wrapping::None`) texts would otherwise draw on past its edge, under the panel.
    let main: El<'_> = if app.sx.comp.rail { row![container(main).width(Length::Fill).height(Length::Fill).clip(true), vline(tk), rail(app, slug)].into() } else { main };
    if app.sx.comp.view_menu {
        stack![main, view_menu(app, slug)].into()
    } else {
        main
    }
}

/// Live's right panel: the shown run (model, effort, engine, context against its limit,
/// tokens, turns, tool calls, times, the jail's limits), then the recent results (a click
/// opens the detail). Redrawn only when the run's stats change: no clock of its own.
fn rail<'a>(app: &'a App, slug: &'a str) -> El<'a> {
    let tk = &app.tk;
    let mut col = column![row![label(tk, "Run"), spacer(), icon_btn_sm(tk, Icon::X, "Hide the panel".into(), Some(c(CMsg::Rail)))].align_y(Alignment::Center)].spacing(4);
    let kv = |k: &'a str, v: String, t: String| -> El<'a> { tip(tk, row![small(tk, k).color(tk.muted), spacer(), num(tk, v).size(tk.small).color(tk.text)].align_y(Alignment::Center), t, iced::widget::tooltip::Position::Left) };
    match app.tstats.as_ref().filter(|_| app.tslug.as_deref() == Some(slug)) {
        None => col = col.push(small(tk, "Pick a run to see its usage.").color(tk.faint)),
        Some(st) => {
            let who = cm::run_who(&app.trun, &st.role);
            let state = match (&st.ended, &st.pulse) {
                (Some(e), _) => format!("finished {}", fmt::clock(e, app.settings.general.clock == "12h")),
                (None, _) if app.vm.activity.get(slug).is_some_and(|a| a.live) || st.pulse.is_some() => "running".to_string(),
                _ => "not running".to_string(),
            };
            col = col.push(text(format!("{who} · {state}")).font(medium(tk.ui)).size(tk.size).color(tk.text));
            let mut sub = vec![if st.model.is_empty() { "model unknown".to_string() } else { cm::pretty_model(&st.model) }];
            if let Some(e) = &st.effort {
                sub.push(format!("effort {e}"));
            }
            sub.push(cm::engine_label(st.engine.as_deref()));
            col = col.push(small(tk, sub.join(" · ")).color(tk.muted));
            // Context.
            let (frac, line) = cm::context_line(st);
            let w = 216.0f32;
            let f = frac.clamp(0.0, 1.0) as f32;
            let bar_c = if frac >= 0.9 { tk.red } else if frac >= 0.7 { tk.amber } else { tk.accent };
            let bar = container(container(Space::new()).width(w * f).height(6).style(theme::panel(bar_c, bar_c, 3.0))).width(w).height(6).style(theme::panel(tk.composer, tk.composer, 3.0));
            col = col.push(Space::new().height(6));
            col = col.push(row![label(tk, "Context"), spacer(), num(tk, format!("{}%", (frac * 100.0).round() as i64)).size(tk.small).color(tk.muted)].align_y(Alignment::Center));
            col = col.push(tip(tk, bar, "Input + cache tokens of the latest request. Past the session limit the harness starts a fresh session from a checkpoint.".into(), iced::widget::tooltip::Position::Left));
            col = col.push(small(tk, line).color(tk.muted));
            if st.context_ceiling > 0 && st.context_ceiling < st.context_window {
                col = col.push(small(tk, format!("model window {}", cm::tok(st.context_window))).color(tk.faint));
            }
            // Tokens.
            col = col.push(Space::new().height(6));
            col = col.push(label(tk, if st.final_totals { "Tokens" } else { "Tokens so far" }));
            for (k, v, t) in cm::token_rows(st) {
                col = col.push(kv(k, v, t));
            }
            // Activity.
            col = col.push(Space::new().height(6));
            col = col.push(label(tk, "Activity"));
            col = col.push(kv("Turns", st.turns.to_string(), "Model requests".into()));
            let calls = if st.tool_errors > 0 { format!("{} · {} failed", st.tool_calls, st.tool_errors) } else { st.tool_calls.to_string() };
            col = col.push(kv("Tool calls", calls, "Tool calls and how many returned an error".into()));
            if let Some(s0) = &st.started {
                let tw = app.settings.general.clock == "12h";
                let end = st.ended.as_deref().and_then(fmt::parse_ts).unwrap_or(app.now);
                let took = match st.duration_ms {
                    Some(ms) => fmt::span((ms / 1000) as i64),
                    None => fmt::parse_ts(s0).map(|a| fmt::span((end - a).num_seconds())).unwrap_or_default(),
                };
                col = col.push(kv("Started", fmt::clock(s0, tw), fmt::utc(s0)));
                col = col.push(kv(if st.ended.is_some() { "Took" } else { "Elapsed" }, took, "Updated when the run writes".into()));
            }
            if let Some(cost) = st.cost_usd {
                col = col.push(kv("Cost", format!("${cost:.2}"), "API-equivalent cost Claude Code reports (the subscription covers it)".into()));
            }
            if !st.limits.trim().is_empty() {
                col = col.push(Space::new().height(6));
                col = col.push(label(tk, "Limits"));
                col = col.push(small(tk, st.limits.trim().to_string()).color(tk.muted));
            }
        }
    }
    // Recent results.
    let prec = &app.settings.data.score_precision;
    let rows = cm::recent_results(app.sx.store.log(&DKey::Log(slug.into())), 10);
    col = col.push(Space::new().height(10));
    col = col.push(hairline(tk));
    col = col.push(Space::new().height(4));
    col = col.push(label(tk, "Recent results"));
    if rows.is_empty() {
        col = col.push(small(tk, "No results yet."));
    }
    for (exp, h, champ, status, ts) in rows {
        let v = h.map(|h| fmt::score(h, prec)).unwrap_or_else(|| fmt::cap(&status));
        let mut r = row![num(tk, exp.clone()).size(tk.small)].spacing(6).align_y(Alignment::Center);
        if champ {
            r = r.push(icon_c(Icon::Crown, 12.0, tk.warn));
        }
        r = r.push(spacer());
        r = r.push(num(tk, v).size(tk.small).color(if champ { tk.text } else { tk.muted }));
        let line = column![r, small(tk, format!("{} · {}", fmt::cap(&status), fmt::ago(&ts, app.now))).color(tk.faint)].spacing(0);
        col = col.push(button(line).width(Length::Fill).padding([5, 8]).style(theme::row_style(tk, false, false)).on_press(c(CMsg::OpenExp(slug.to_string(), exp))));
    }
    container(scroll(tk, col.padding(pad(12.0, 12.0, 12.0, 12.0))).height(Length::Fill)).width(256).height(Length::Fill).clip(true).style(theme::bg(tk.bg)).into()
}

/// One muted metadata line ("Champion 0.8436 (e0004) · LB 0.8014 · 6 experiments · resumed
/// 3h 54m ago") with the transcript tools on the right; "since you last looked" under it.
fn header<'a>(app: &'a App, cs: &'a hk_proto::CompSummary) -> El<'a> {
    let tk = &app.tk;
    let km = &app.keymap;
    let prec = app.settings.data.score_precision.as_str();
    let mut parts: Vec<String> = vec![];
    if let Some(ch) = &cs.champion {
        parts.push(format!("Champion {} ({})", fmt::score(ch.holdout, prec), ch.exp));
        if let Some(lb) = ch.lb {
            parts.push(format!("LB {}", fmt::score(lb, prec)));
        }
    }
    parts.push(plural(cs.experiments as usize, "experiment", "experiments"));
    // A gate waiting more than a day (G38).
    if let Some(age) = cs.oldest_gate.as_deref().and_then(|t| fmt::secs_until(t, app.now)).map(|s| -s).filter(|a| *a > 86400) {
        parts.push(format!("oldest gate waiting {}", fmt::span(age)));
    }
    if let Some(a) = app.vm.activity.get(&cs.slug).filter(|a| !a.live && !a.ts.is_empty()) {
        parts.push(format!("last activity {}", fmt::ago(&a.ts, app.now)));
    }
    let line: El<'_> = match &cs.champion {
        Some(ch) => tip(tk, button(meta(tk, parts.join(" · "))).padding(0).style(theme::link_btn(tk)).on_press(Msg::Copy(format!("{} · {} · {}", ch.exp, cs.name, ch.holdout))), format!("Champion holdout {} · click to copy", ch.holdout), iced::widget::tooltip::Position::Bottom),
        None => meta(tk, parts.join(" · ")).into(),
    };
    // A narrow column (a side pane, a high zoom): the line gets its own row under the tools
    // instead of being clipped away.
    let narrow = crate::ui::shell::main_width(app) < 1000.0;
    let (mut r, below) = if narrow { (row![spacer()].spacing(2).align_y(Alignment::Center), Some(line)) } else { (row![container(line).width(Length::Fill).clip(true), Space::new().width(12)].spacing(2).align_y(Alignment::Center), None) };
    // The run picker (live or a past run, read-only), find, the view menu, copy, F8.
    let opts = run_picker_options(app, &cs.slug);
    let cur = cm::run_label(&opts, &app.sx.comp.pick);
    let pinned = app.sx.comp.pick != crate::backend::RunPick::Live;
    let picker_tip = if pinned { format!("Showing {} (read-only) · pick Live to follow the running work", app.sx.comp.run.as_deref().unwrap_or("a past run")) } else { "Transcript: the live run, or a past experiment or role run (read-only)".to_string() };
    r = r.push(tip(tk, crate::ui::dropdown(tk, opts.into_iter().map(|o| o.0).collect(), Some(cur), "Live", 260, |l| c(CMsg::PickRun(l))), picker_tip, iced::widget::tooltip::Position::Bottom));
    if app.sx.comp.find_open {
        let status = match app.sx.comp.find {
            Some((_, 0)) => "No match".to_string(),
            Some((cur, n)) => format!("{}/{n}", cur + 1),
            None => String::new(),
        };
        r = r.push(text_input("Find in the transcript", &app.sx.comp.find_q).id(FIND_ID).on_input(|q| c(CMsg::FindInput(q))).on_submit(c(CMsg::FindNext)).font(tk.ui).size(tk.size).padding([4, 10]).width(220).style(theme::input(tk)));
        r = r.push(num(tk, status).size(tk.small).color(tk.muted));
        r = r.push(icon_btn(tk, Icon::ChevronUp, "Previous match · Shift+Enter".into(), Some(c(CMsg::FindPrev)), false));
        r = r.push(icon_btn(tk, Icon::ChevronDown, "Next match · Enter".into(), Some(c(CMsg::FindNext)), false));
        r = r.push(icon_btn(tk, Icon::X, "Close find · Esc".into(), Some(c(CMsg::FindClose)), false));
    } else {
        r = r.push(icon_btn(tk, Icon::Search, km.tip("Find", "transcript.find"), Some(c(CMsg::FindOpen)), false));
    }
    r = r.push(icon_btn(tk, Icon::ArrowDown, km.tip("Next experiment, gate or error", "transcript.next"), Some(c(CMsg::NextStop)), false));
    r = r.push(icon_btn(tk, Icon::Copy, "Copy the last message · select text and Ctrl+C for more".into(), Some(c(CMsg::CopyLast)), false));
    r = r.push(icon_btn(tk, Icon::PanelRight, "Run panel: context, tokens, limits, recent results".into(), Some(c(CMsg::Rail)), app.sx.comp.rail));
    let verbose = app.sx.comp.tools_open;
    r = r.push(tip(tk, button(container(row![text(if verbose { "Verbose" } else { "Normal" }).font(medium(tk.ui)).size(tk.small).color(tk.muted), icon_c(Icon::ChevronDown, 12.0, tk.muted)].spacing(4).align_y(Alignment::Center)).center_y(Length::Fill)).height(28).padding([0, 8]).style(theme::ghost(tk, app.sx.comp.view_menu)).on_press(c(CMsg::ViewMenu(!app.sx.comp.view_menu))), "View: tool detail, what to show, recent results".into(), iced::widget::tooltip::Position::Bottom));
    let mut col = column![r].spacing(2);
    if let Some(l) = below {
        col = col.push(container(l).width(Length::Fill).clip(true));
    }
    if let Some(st) = status_line(app, cs) {
        col = col.push(st);
    }
    if !cs.since.line.is_empty() {
        col = col.push(tip(tk, container(meta(tk, format!("Since you last looked: {}", cs.since.line))).width(Length::Fill).clip(true), cs.since.seen_at.as_deref().map(|s| format!("Last looked {} · {}", fmt::ago(s, app.now), fmt::utc(s))).unwrap_or_else(|| "Since you last opened it".into()), iced::widget::tooltip::Position::Bottom));
    }
    col.into()
}

/// What the competition is doing or why it waits, with the one action when the user has one
/// (open the gate, resume): the header's second line, also at the top of the Actions menu.
fn status_line<'a>(app: &'a App, cs: &hk_proto::CompSummary) -> Option<El<'a>> {
    let tk = &app.tk;
    if let Some(w) = crate::waiting::for_app(app, &cs.slug) {
        let by_user = cs.activity == "paused" && matches!(cs.pause_reason.as_deref(), Some("user") | None);
        let mut r = row![icon_c(if w.you { Icon::CircleAlert } else { Icon::Hourglass }, 14.0, if w.you { tk.warn } else { tk.muted }), container(small(tk, w.text()).color(tk.text2)).clip(true)].spacing(8).align_y(Alignment::Center);
        if let Some((word, msg)) = crate::waiting::action(&w, &cs.slug, by_user) {
            let ok = app.vm.can_write() || w.gate.is_some();
            let b = text_btn(tk, word, ok.then_some(msg));
            r = r.push(if ok { b } else { tip(tk, b, app.ro_reason().to_string(), iced::widget::tooltip::Position::Bottom) });
        }
        return Some(r.into());
    }
    let a = app.vm.activity.get(&cs.slug).filter(|a| !a.text.is_empty())?;
    let when = if a.ts.is_empty() { String::new() } else { format!(" · {}", fmt::ago(&a.ts, app.now)) };
    // One line (the activity can be a whole idea: its text, then "Mechanism …", "Pre-registered
    // test …" lines), clipped to the column; the full text in the tooltip.
    let full = a.text.trim();
    let first = full.lines().next().unwrap_or("").trim();
    let more = if first.len() < full.len() { " …" } else { "" };
    let line = container(meta(tk, format!("Now: {first}{more}{when}"))).width(Length::Fill).clip(true);
    Some(tip(tk, line, full.to_string(), iced::widget::tooltip::Position::Bottom))
}

/// One line for the top of the Actions menu: why it waits, else what it does.
fn status_text(app: &App, slug: &str) -> Option<String> {
    if let Some(w) = crate::waiting::for_app(app, slug) {
        return Some(w.text());
    }
    app.vm.activity.get(slug).filter(|a| !a.text.is_empty()).map(|a| format!("Now: {}", a.text))
}

/// The run picker's options from what the app already has: the runs list (`runs.list`) and
/// the ledger's recent results.
fn run_picker_options(app: &App, slug: &str) -> Vec<(String, crate::backend::RunPick)> {
    let exps: Vec<String> = cm::recent_results(app.sx.store.log(&DKey::Log(slug.into())), 200).into_iter().map(|r| r.0).filter(|e| !e.is_empty()).collect();
    cm::run_options(app.sx.store.runs(slug), &exps)
}

/// The view menu: Normal / Verbose, what to show, focus, recent results (opens their detail).
fn view_menu<'a>(app: &'a App, slug: &str) -> El<'a> {
    let tk = &app.tk;
    let item = |i: Option<Icon>, l: String, hint: Option<String>, m: Msg| -> El<'a> {
        let mut r = row![container(i.map(|i| -> El<'a> { icon_c(i, 14.0, tk.text).into() }).unwrap_or_else(|| Space::new().into())).width(16), text(l).font(tk.ui).size(tk.size).color(tk.text)].spacing(8).align_y(Alignment::Center);
        if let Some(h) = hint {
            r = r.push(spacer());
            r = r.push(num(tk, h).size(tk.small).color(tk.muted));
        }
        button(r).width(Length::Fill).padding([6, 10]).style(theme::ghost(tk, false)).on_press(m).into()
    };
    let verbose = app.sx.comp.tools_open;
    let hide = app.sx.comp.hide;
    let on = |b: u32| if hide & b == 0 { Some(Icon::Check) } else { None };
    let mut col = column![
        container(label(tk, "Tool activity")).padding(pad(4.0, 10.0, 2.0, 10.0)),
        item((!verbose).then_some(Icon::Check), "Normal: a line per call, failures open".into(), None, c(CMsg::ToolsOpen(false))),
        item(verbose.then_some(Icon::Check), "Verbose: every call expanded".into(), None, c(CMsg::ToolsOpen(true))),
        container(hairline(tk)).padding([4, 0]),
        container(label(tk, "Show")).padding(pad(4.0, 10.0, 2.0, 10.0)),
        item(on(hk_ui::Role::Assistant as u32), "Assistant text".into(), None, c(CMsg::Hide(hk_ui::Role::Assistant as u32))),
        item(on(hk_ui::Role::User as u32), "Your messages".into(), None, c(CMsg::Hide(hk_ui::Role::User as u32))),
        item(on(hk_ui::Role::Tool as u32), "Tool lines".into(), None, c(CMsg::Hide(hk_ui::Role::Tool as u32))),
        item(on(hk_ui::Role::Card as u32), "Result cards".into(), None, c(CMsg::Hide(hk_ui::Role::Card as u32))),
        item((!app.sx.comp.focus).then_some(Icon::Check), "Task card and activity".into(), None, c(CMsg::Focus)),
        item(app.sx.comp.rail.then_some(Icon::Check), "Run panel and recent results".into(), None, c(CMsg::Rail)),
    ]
    .spacing(0);
    // Exact-objective competitions: the objective (goal, bank, dead ends, shared tools).
    if app.vm.comp(slug).is_some_and(|c| c.scorer == "exact_objective") {
        col = col.push(container(hairline(tk)).padding([4, 0]));
        col = col.push(item(Some(Pane::Objective.icon()), "Objective: goal, bank, dead ends, tools".into(), None, c(CMsg::Progress(ProgressMode::Objective))));
    }
    let rows = cm::recent_results(app.sx.store.log(&DKey::Log(slug.into())), 4);
    if !rows.is_empty() {
        col = col.push(container(hairline(tk)).padding([4, 0]));
        col = col.push(container(label(tk, "Recent results")).padding(pad(4.0, 10.0, 2.0, 10.0)));
        let prec = &app.settings.data.score_precision;
        for (exp, h, champ, status, _) in rows {
            let v = h.map(|h| fmt::score(h, prec)).unwrap_or_else(|| fmt::cap(&status));
            col = col.push(item(champ.then_some(Icon::Crown), format!("{exp}{}", if champ { " · champion" } else { "" }), Some(v), c(CMsg::OpenExp(slug.into(), exp.clone()))));
        }
    }
    let panel = container(col).padding(6).width(300).style(theme::floating(tk));
    // `opaque`: hover outside the open menu must not open tooltips of things behind it.
    let close = opaque(mouse_area(container(Space::new()).width(Length::Fill).height(Length::Fill)).on_press(c(CMsg::ViewMenu(false))));
    let pr = if app.sx.comp.rail { 248.0 } else { theme::space::GUTTER };
    stack![close, container(opaque(panel)).align_right(Length::Fill).padding(pad(44.0, pr, 0.0, 0.0))].into()
}

fn stage_card<'a>(app: &'a App, slug: &str, st: &cm::StageVm) -> El<'a> {
    let tk = &app.tk;
    let mut steps = row![].spacing(16).align_y(Alignment::Center);
    for (i, name) in cm::STEPS.iter().enumerate() {
        let (ic, col, fg) = match st.steps[i] {
            St::Done => (Icon::Check, tk.muted, tk.muted),
            St::Running => (Icon::Loader, tk.accent, tk.text),
            St::Failed => (Icon::CircleX, tk.red, tk.text),
            St::Pending => (Icon::CircleDashed, tk.faint, tk.muted),
        };
        let name_t = text(fmt::cap(name)).font(if st.steps[i] == St::Running { medium(tk.ui) } else { tk.ui }).size(tk.small).color(fg);
        let glyph: El<'_> = if st.steps[i] == St::Running { crate::ui::spinner(app, 14.0, col) } else { icon_c(ic, 14.0, col).into() };
        steps = steps.push(row![glyph, name_t].spacing(6).align_y(Alignment::Center));
    }
    let open = (!st.exp.is_empty()).then(|| c(CMsg::OpenExp(slug.into(), st.exp.clone())));
    let mut body = column![row![steps, spacer(), text_btn(tk, "Detail ›", open)].align_y(Alignment::Center)].spacing(4);
    if !st.idea.is_empty() {
        body = body.push(container(meta(tk, format!("{} · {}", st.exp, super::clip(&st.idea, 120)))).clip(true));
    }
    container(body).padding([10, 16]).width(Length::Fill).style(theme::card(tk)).into()
}

/// The live line under the task card: accent dots, primary text, muted timer, `›`.
fn stage_line<'a>(app: &'a App, slug: &str, st: &cm::StageVm) -> Option<El<'a>> {
    let tk = &app.tk;
    let age = fmt::secs_until(&st.started, app.now).map(|s| -s).unwrap_or(0);
    let quiet = fmt::secs_until(&st.step_ts, app.now).map(|s| -s > 6 * 3600).unwrap_or(false);
    let open = (!st.exp.is_empty()).then(|| c(CMsg::OpenExp(slug.into(), st.exp.clone())));
    let r: El<'_> = if st.live() && quiet {
        row![icon_c(Icon::Clock, 14.0, tk.warn), small(tk, format!("{} at the {} step; no news since {}", st.exp, st.current().map(|i| cm::STEPS[i]).unwrap_or(""), fmt::ago(&st.step_ts, app.now))).color(tk.text2)].spacing(8).align_y(Alignment::Center).into()
    } else if st.live() {
        let cur = st.current().map(|i| cm::STEPS[i]).unwrap_or("");
        let what = match cur {
            "worker" => "Worker writing the solution",
            "lint" => "Lint and local check",
            "smoke" => "Smoke kernel on Kaggle",
            "full" => "Full run on Kaggle",
            "score" => "Scoring",
            _ => "Auditor checking the result",
        };
        let motion = !app.transcript.reduce_motion();
        let line = button(row![live_dots(tk, app.now.timestamp() as u32, motion), txt(tk, format!("{what} · {}", st.exp)), num(tk, fmt::timer(age)).size(tk.small).color(tk.muted), text("›").font(tk.ui).size(tk.size).color(tk.muted)].spacing(8).align_y(Alignment::Center)).padding([2, 0]).style(theme::link_btn(tk)).on_press_maybe(open);
        row![line, stop_exp_btn(app, slug, &st.exp)].spacing(8).align_y(Alignment::Center).into()
    } else if st.error.as_deref().is_some_and(|e| e.contains("stopped by you")) {
        // A stop the user asked for is not a failure: neutral, and it says where the idea went.
        row![icon_c(Icon::CircleX, 14.0, tk.muted), small(tk, format!("{} stopped by you; its idea is back in the queue", st.exp)).color(tk.text2)].spacing(8).align_y(Alignment::Center).into()
    } else if let Some(e) = &st.error {
        row![icon_c(Icon::CircleX, 14.0, tk.red), small(tk, format!("{} failed: {}", st.exp, super::clip(e, 120))).color(tk.text2)].spacing(8).align_y(Alignment::Center).into()
    } else {
        let champ = if st.champion { " · new champion" } else { "" };
        let t = format!("{} finished{}{champ}", st.exp, st.holdout.map(|h| format!(" · holdout {}", fmt::score(h, &app.settings.data.score_precision))).unwrap_or_default());
        row![icon_c(if st.champion { Icon::Crown } else { Icon::Check }, 14.0, if st.champion { tk.good } else { tk.muted }), small(tk, t).color(if st.champion { tk.good } else { tk.muted }), small(tk, fmt::ago(&st.step_ts, app.now)).color(tk.faint)].spacing(8).align_y(Alignment::Center).into()
    };
    Some(container(r).padding(pad(2.0, 0.0, 2.0, 4.0)).into())
}

/// "Stop…" for a running experiment (any stage): `exp.stop`, which the service confirms first.
pub fn stop_exp_btn<'a>(app: &'a App, slug: &str, exp: &str) -> El<'a> {
    let tk = &app.tk;
    let can = app.vm.can_write() && !app.vm.comp(slug).is_some_and(|c| c.meta.archived);
    let why = if can {
        "Stop this experiment: you are asked to confirm. Its work so far is lost, no result is recorded and its idea goes back to the queue.".to_string()
    } else if app.vm.service.mock {
        "Read-only: the mock server does not stop experiments".into()
    } else {
        "Needs the service".into()
    };
    tip(tk, text_btn(tk, "Stop…", can.then(|| c(CMsg::StopExp(slug.to_string(), exp.to_string())))), why, iced::widget::tooltip::Position::Bottom)
}

/// Live workers and running operations: one muted line each, with Stop.
fn workers<'a>(app: &'a App, slug: &str) -> Option<El<'a>> {
    let tk = &app.tk;
    let runs: Vec<_> = app.sx.store.runs(slug).iter().filter(|r| r.live && r.ended.is_none()).collect();
    let ops: Vec<_> = app.vm.running_ops().filter(|o| o.slug.as_deref() == Some(slug)).collect();
    if runs.is_empty() && ops.is_empty() {
        return None;
    }
    let can = app.vm.can_write() && !app.vm.comp(slug).is_some_and(|c| c.meta.archived);
    let mut col = column![].spacing(2);
    for run in runs {
        let shown = app.sx.comp.run.as_deref() == Some(run.run.as_str());
        // How long it has run (from its first transcript line), and the last sign of life.
        let age = run.started.as_deref().and_then(|t| fmt::secs_until(t, app.now)).map(|s| fmt::span(-s)).unwrap_or_default();
        let mut w = row![crate::ui::spinner(app, 14.0, tk.accent), small(tk, format!("{}{}{}", cm::run_who(&run.run, &run.role), run.started.as_deref().map(|t| format!(" · started {}", fmt::clock(t, app.settings.general.clock == "12h"))).unwrap_or_default(), if shown { " · in the transcript" } else { "" })).color(tk.text2)].spacing(8).align_y(Alignment::Center);
        if !age.is_empty() {
            w = w.push(tip(tk, num(tk, age).size(tk.small).color(tk.muted), format!("Running since {}; last output {}", run.started.as_deref().map(|t| fmt::clock(t, app.settings.general.clock == "12h")).unwrap_or_default(), fmt::ago(&run.modified, app.now)), iced::widget::tooltip::Position::Bottom));
        }
        let what = if run_exp(&run.run).is_some() { "Stop this worker: the service asks to confirm (its work so far is lost; the idea is requeued)" } else { "Stop this run: the service asks to confirm" };
        let why = if can { what.to_string() } else if app.vm.service.mock { "Read-only: the mock server does not stop workers".into() } else { "Needs the service".into() };
        w = w.push(tip(tk, text_btn(tk, "Stop…", can.then(|| c(CMsg::StopWorker(slug.to_string(), run.run.clone())))), why, iced::widget::tooltip::Position::Bottom));
        col = col.push(w);
    }
    for o in ops {
        let last = o.progress.last().map(|p| format!(" · {p}")).unwrap_or_default();
        let stop = text_btn(tk, "Stop", app.vm.can_write().then(|| c(CMsg::StopOp(o.op_id.clone()))));
        let stop = if app.vm.can_write() { stop } else { tip(tk, stop, app.ro_reason().to_string(), iced::widget::tooltip::Position::Bottom) };
        col = col.push(row![crate::ui::spinner(app, 14.0, tk.accent), small(tk, format!("{}{last}", crate::ui::overlays::op_label(app, o))).color(tk.text2), stop].spacing(8).align_y(Alignment::Center));
    }
    Some(container(col).padding(pad(0.0, 0.0, 0.0, 4.0)).into())
}

/// The first open gate as Claude's next-step box: a recap, one question, a neutral primary
/// and a ghost secondary, the countdown; then "+N more in Inbox ›".
fn gates_dock<'a>(app: &'a App, slug: &str) -> Option<El<'a>> {
    let _tk = &app.tk;
    let gates: Vec<_> = super::gates_model::inbox_order(&app.vm.gates).into_iter().filter(|g| g.slug == slug).collect();
    let gv = gates.first()?;
    let v = super::gates_model::gate_vm(gv);
    Some(container(in_column(app, gate_box(app, &v, gates.len().saturating_sub(1)))).padding(pad(8.0, 0.0, 0.0, 0.0)).into())
}

/// A gate in the next-step style (also used by the inbox and the gates pane).
pub fn gate_box<'a>(app: &'a App, v: &super::gates_model::GateVm, more: usize) -> El<'a> {
    let tk = &app.tk;
    let can = app.vm.can_write() && !app.sx.deciding.contains(&(v.slug.clone(), v.id.clone()));
    let recap = v.recap.iter().take(3).cloned().collect::<Vec<_>>().join(" ");
    let mut col = column![meta(tk, format!("{} · {}", v.head, fmt::ago(&v.ts, app.now))), txt(tk, super::clip(&recap, 360)).color(tk.text2), txt(tk, v.question.clone()).font(medium(tk.ui))].spacing(6);
    let mut r = row![].spacing(8).align_y(Alignment::Center);
    if let Some((dec, until, deferred)) = &v.pending {
        let secs = fmt::secs_until(until, app.now).unwrap_or(0).max(0);
        r = r.push(icon_c(Icon::Clock, 14.0, tk.muted));
        r = r.push(small(tk, super::gates_model::pending_text(dec, *deferred, secs)).color(tk.text2));
        r = r.push(spacer());
        r = r.push(secondary_btn(tk, "Undo", Some(super::inbox::undo_msg(v))));
    } else {
        if let Some((t, tip_s)) = super::gates_model::due_line(v, app.now, app.settings.general.clock == "12h") {
            r = r.push(tip(tk, row![icon_c(Icon::Clock, 14.0, tk.muted), num(tk, t).size(tk.small).color(tk.muted)].spacing(6).align_y(Alignment::Center), tip_s, iced::widget::tooltip::Position::Top));
        }
        r = r.push(spacer());
        let why = if app.vm.service.mock { "Read-only: the mock server does not decide gates" } else { "Needs the service" };
        let (yes, no) = if v.kind == "plan_diff" { (g(GMsg::Plan(v.slug.clone(), v.id.clone(), true)), g(GMsg::Plan(v.slug.clone(), v.id.clone(), false))) } else { (g(GMsg::Decide(v.slug.clone(), v.id.clone(), true)), g(GMsg::Decide(v.slug.clone(), v.id.clone(), false))) };
        let busy = app.sx.deciding.contains(&(v.slug.clone(), v.id.clone()));
        let no_b = secondary_btn(tk, v.reject, can.then_some(no));
        let yes_b = primary_btn(tk, if busy { "Sending…" } else { v.approve }, (can && super::gates_model::approve_blocked(v, app.now).is_none()).then_some(yes));
        if v.irreversible {
            // Final picks and LB submits are reviewed in full in Needs you (refits, choices,
            // the vault): never one click from a strip.
            r = r.push(text_btn(tk, "Review ›", Some(g(GMsg::Review(v.slug.clone(), v.id.clone())))));
        } else if can {
            if !v.reject.is_empty() {
                r = r.push(no_b);
            }
            r = r.push(yes_b);
        } else {
            if !v.reject.is_empty() {
                r = r.push(tip(tk, no_b, why.into(), iced::widget::tooltip::Position::Top));
            }
            r = r.push(tip(tk, yes_b, why.into(), iced::widget::tooltip::Position::Top));
        }
    }
    col = col.push(r);
    let mut outer = column![container(col).padding([14, 16]).width(Length::Fill).style(theme::card(tk))].spacing(4);
    if more > 0 {
        outer = outer.push(container(text_btn(tk, format!("+{more} more in Needs you ›"), Some(Msg::Nav(Route::NeedsYou)))).padding(pad(0.0, 0.0, 0.0, 4.0)));
    }
    outer.into()
}

fn composer<'a>(app: &'a App, slug: &str) -> El<'a> {
    let tk = &app.tk;
    let d = draft(app, slug);
    let md = app.sx.comp.mode;
    let ph = match md {
        Mode::Idea => "An idea for the queue…  / for commands",
        Mode::Strategist => "A message to the strategist: what it should rethink…",
    };
    let can = app.vm.can_write() && !app.vm.comp(slug).is_some_and(|c| c.meta.archived);
    let can_send = can && !d.trim().is_empty();
    let input = text_input(ph, &d).id(COMPOSER_ID).on_input(|t| c(CMsg::Compose(t))).on_submit(c(CMsg::Send)).font(tk.ui).size(tk.body).padding([10, 4]).style(theme::bare_input(tk));
    let plus = tip(tk, button(container(icon_c(Icon::Plus, 20.0, tk.muted)).center(Length::Fill)).width(32).height(32).padding(0).style(theme::ghost(tk, app.menu == Some(crate::app::Menu::Slash))).on_press(Msg::Menu(Some(crate::app::Menu::Slash))), "Actions: step, submit, research… (or type /)".into(), iced::widget::tooltip::Position::Top);
    let send_why = if !app.vm.can_write() {
        if app.vm.service.mock { "Read-only (mock server): nothing is sent" } else { "Not connected" }
    } else if d.trim().is_empty() {
        "Type something to send"
    } else {
        "Send · Enter"
    };
    let send = tip(tk, not_allowed(button(container(icon_c(Icon::ArrowUp, 18.0, if can_send { tk.on_accent } else { tk.muted })).center(Length::Fill)).width(32).height(32).padding(0).style(theme::send(tk)).on_press_maybe(can_send.then(|| c(CMsg::Send))), can_send), send_why.into(), iced::widget::tooltip::Position::Top);
    let field = container(row![plus, input, send].spacing(4).align_y(Alignment::Center)).padding([6, 8]).style(theme::panel(tk.composer, iced::Color::TRANSPARENT, theme::radius::COMPOSER));
    // The pickers under it: muted text with a chevron.
    let picker = |l: &'static str, on: bool, m: Mode| -> El<'a> { button(text(l).font(if on { medium(tk.ui) } else { tk.ui }).size(tk.small).color(if on { tk.text2 } else { tk.muted })).padding([3, 8]).style(theme::ghost(tk, false)).on_press(c(CMsg::Mode(m))).into() };
    let status = if !app.vm.can_write() {
        if app.vm.service.mock { "Read-only (mock server): nothing is sent" } else { "Not connected" }
    } else if md == Mode::Strategist {
        "Starts a strategist run with this as the reason; the service asks to confirm"
    } else {
        "The idea gate checks it; the draft is kept until sent"
    };
    let hint = row![picker("Idea", md == Mode::Idea, Mode::Idea), picker("Message strategist", md == Mode::Strategist, Mode::Strategist), container(meta(tk, status)).padding([0, 8]).clip(true)].spacing(2).align_y(Alignment::Center);
    let mut col = column![field, hint].spacing(4);
    if let Some(n) = &app.sx.comp.note {
        col = col.push(container(text(n.clone()).font(tk.mono).size(tk.mono_size).color(tk.text2)).padding([8, 12]).width(Length::Fill).style(theme::card(tk)));
    }
    container(in_column(app, col)).padding(pad(8.0, 0.0, 12.0, 0.0)).width(Length::Fill).into()
}

fn ask_dialog<'a>(app: &'a App, a: &'a Ask) -> El<'a> {
    let tk = &app.tk;
    let panel = column![
        title(tk, a.title.clone()),
        small(tk, a.body.clone()).color(tk.text),
        text_input("the idea", &a.input).id(ASK_ID).on_input(|t| c(CMsg::AskInput(t))).on_submit(c(CMsg::AskSend)).font(tk.ui).size(tk.size).padding([10, 12]).style(theme::input(tk)),
        row![spacer(), tip(tk, secondary_btn(tk, "Cancel", Some(c(CMsg::AskCancel))), "Cancel · Esc".into(), iced::widget::tooltip::Position::Top), tip(tk, primary_btn(tk, "Continue", (!a.input.trim().is_empty()).then(|| c(CMsg::AskSend))), "Continue · Enter".into(), iced::widget::tooltip::Position::Top)].spacing(10),
    ]
    .spacing(12);
    let p = container(panel).padding(22).width(560).style(theme::floating(tk));
    stack![opaque(mouse_area(container(crate::ui::vgap(0.0)).width(Length::Fill).height(Length::Fill).style(theme::bg(tk.scrim))).on_press(c(CMsg::AskCancel))), container(opaque(p)).center(Length::Fill)].into()
}

/// The Actions menu (title dropdown): every action, with the experiment it would use.
pub fn actions_menu(app: &App) -> El<'_> {
    let tk = &app.tk;
    let Some(slug) = app.current_slug() else { return crate::ui::vgap(0.0) };
    let Some(cp) = app.vm.comp(&slug) else { return crate::ui::vgap(0.0) };
    let d = app.vm.can_dispatch() && !cp.meta.archived;
    let w = app.vm.can_write() && !cp.meta.archived;
    let exp = default_exp(app, &slug);
    let item = |l: String, hint: Option<String>, msg: Option<Msg>| -> El<'_> {
        let fg = if msg.is_some() { tk.text } else { tk.faint };
        let mut r = row![text(l).font(tk.ui).size(tk.size).color(fg)].spacing(12).align_y(Alignment::Center);
        if let Some(h) = hint {
            r = r.push(spacer());
            r = r.push(num(tk, h).size(tk.label).color(tk.faint));
        }
        button(r).width(Length::Fill).padding([7, 12]).style(theme::ghost(tk, false)).on_press_maybe(msg).into()
    };
    let paused = cp.activity == "paused";
    let mut col = column![].spacing(0);
    if let Some(st) = status_text(app, &slug) {
        col = col.push(container(small(tk, st).color(tk.text2)).padding([6, 12]).width(Length::Fill));
        if let Some((word, msg)) = crate::waiting::for_app(app, &slug).and_then(|wt| crate::waiting::action(&wt, &slug, paused && matches!(cp.pause_reason.as_deref(), Some("user") | None))) {
            if word == "Open the gate" {
                col = col.push(item(format!("{word} ›"), None, Some(msg)));
            }
        }
        col = col.push(crate::ui::hairline(tk));
    }
    col = col.push(item(if paused { "Resume".into() } else { "Pause".into() }, app.keymap.hint("comp.pause"), w.then(|| Msg::Pause(slug.clone(), !paused))));
    col = col.push(crate::ui::hairline(tk));
    for (id, lbl, needs) in cm::ACTIONS {
        let (l, arg) = match (needs, &exp) {
            (true, Some(e)) => (format!("{lbl}: {e}"), e.clone()),
            (true, None) => (format!("{lbl} (no experiment yet)"), String::new()),
            _ => (lbl.to_string(), String::new()),
        };
        let ok = if *needs { exp.is_some() } else { true };
        let allowed = if matches!(*id, "submit") { w } else { d };
        let cmd = format!("/{id}");
        col = col.push(item(l, Some(cmd), (ok && allowed).then(|| c(CMsg::Act(id.to_string(), arg)))));
    }
    col = col.push(crate::ui::hairline(tk));
    // Every greyed item says why, once, here.
    let why = if cp.meta.archived {
        Some("Archived: read-only. Unarchive it (⋯ menu) to act on it")
    } else if app.vm.service.mock {
        Some("Read-only: the mock server refuses actions")
    } else if app.vm.conn != crate::model::Conn::Connected {
        Some("Not connected to the service: actions are off")
    } else if app.vm.service.held {
        Some("The service is on hold: actions that start work are off until you release it (service menu)")
    } else if exp.is_none() {
        Some("Actions on an experiment wait for the first experiment")
    } else {
        None
    };
    if let Some(wy) = why {
        col = col.push(container(small(tk, wy)).padding([6, 12]));
    }
    col = col.push(item("Open on Kaggle".into(), None, Some(Msg::Link(hk_ui::Link::Url(format!("https://www.kaggle.com/competitions/{}", cp.competition))))));
    if app.vm.git.get(&slug).and_then(|g| g.remote.clone()).is_none() {
        col = col.push(container(small(tk, "No git remote linked yet: Records › Git links one")).padding([6, 12]));
    }
    col = col.push(item("Open the git repo".into(), None, app.vm.git.get(&slug).and_then(|g| g.remote.clone()).map(|r| Msg::Link(hk_ui::Link::Url(if r.starts_with("http") { r } else { format!("https://github.com/{r}") })))));
    col = col.push(item("Copy slug".into(), None, Some(Msg::Copy(slug.clone()))));
    container(col).padding(6).width(380).style(theme::floating(tk)).into()
}
