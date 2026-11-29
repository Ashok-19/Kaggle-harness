//! The setup wizard (first run, and Settings › Setup): service install, the doctor-style checks
//! with Recheck buttons, kaggle.json import, Python 3.13, the limits test, the Slack step and a
//! GitHub link per competition. Secrets go to the service (`secrets.set`) and are never shown:
//! only the fingerprint and last 4 characters come back.

use super::*;
use crate::checks::{Check, Level};
use crate::model::{Conn, ServiceState};
use crate::service::Action;
use iced::widget::{column, text_input};
use iced::{Alignment, Length};

/// A wizard section: a hairline above, the title and a muted line, then the body.
fn step<'a>(tk: &Tokens, n: &'a str, title: &'a str, sub: &'a str, body: El<'a>) -> El<'a> {
    let head = column![super::section(tk, format!("{n}. {title}")), small(tk, sub)].spacing(2);
    column![hairline(tk), container(column![head, body].spacing(14)).padding(pad(20.0, 0.0, 24.0, 0.0)).width(Length::Fill)].into()
}

/// A check's result as an icon.
fn level_glyph(app: &App, l: Option<Level>) -> El<'static> {
    let tk = &app.tk;
    let (i, c, t) = match l {
        Some(Level::Ok) => (Icon::CircleCheck, tk.good, "Passed"),
        Some(Level::Warn) => (Icon::Alert, tk.warn, "Warning"),
        Some(Level::Fail) => (Icon::CircleX, tk.red, "Failed"),
        Some(Level::Running) => (Icon::Loader, tk.accent, "Checking"),
        None => (Icon::CircleDashed, tk.faint, "Not checked"),
    };
    let g: El<'static> = if l == Some(Level::Running) { spinner(app, 16.0, c) } else { icon_c(i, 16.0, c).into() };
    tip(tk, container(g).width(22), t.into(), iced::widget::tooltip::Position::Right)
}

fn check_row<'a>(app: &'a App, c: Check, extra: Option<El<'a>>) -> El<'a> {
    let tk = &app.tk;
    let r = app.wizard.checks.get(&c);
    let detail = r.map(|r| r.detail.clone()).unwrap_or_else(|| "not checked".into());
    let mut line = row![level_glyph(app, r.map(|r| r.level)), column![txt(tk, c.label()), small(tk, crate::fmt::cap(&detail))].spacing(1).width(Length::Fill)].spacing(10).align_y(Alignment::Center);
    if let Some(e) = extra {
        line = line.push(e);
    }
    line = line.push(icon_btn(tk, Icon::Refresh, format!("Recheck {}", c.label()), (r.map(|r| r.level) != Some(Level::Running)).then_some(Msg::Recheck(c)), false));
    line.into()
}

fn secret_line(tk: &Tokens, s: Option<&hk_proto::SecretInfo>) -> El<'static> {
    match s {
        Some(i) if i.set => small(tk, format!("Stored · {}{}", i.fingerprint.clone().map(|f| format!("sha {f}")).unwrap_or_default(), i.last4.clone().map(|l| format!(" · {l}")).unwrap_or_default())).into(),
        Some(_) => small(tk, "Not set").into(),
        None => small(tk, "Unknown (service not connected)").into(),
    }
}

pub fn view<'a>(app: &'a App) -> El<'a> {
    let tk = &app.tk;
    let vm = &app.vm;
    let s = &vm.service;
    let connected = vm.conn == Conn::Connected;
    let writable = vm.can_write();
    let dispatch = vm.can_dispatch();
    let why_not = if s.mock { "read-only (mock)" } else if !connected { "start the service first" } else if s.held { "the service is held (started paused)" } else { "" };
    let svc_icon = match s.state {
        ServiceState::Running => Icon::CircleDot,
        ServiceState::Failed | ServiceState::VersionMismatch => Icon::CircleX,
        _ => Icon::Circle,
    };

    // 1. Service.
    let mut svc = row![icon_c(svc_icon, 16.0, super::shell::pill_color_mock(tk, s.state, s.held, s.mock)), txt(tk, super::shell::pill_label(app)).font(medium(tk.ui)), small(tk, s.detail.clone()), spacer()].spacing(10).align_y(Alignment::Center);
    if !s.custom_socket {
        for a in Action::for_state(s.state, s.held).into_iter().take(2) {
            svc = svc.push(if matches!(a, Action::Install | Action::Start) { primary_btn(tk, a.label(), Some(Msg::Service(a))) } else { secondary_btn(tk, a.label(), Some(Msg::Service(a))) });
        }
    }
    let svc = column![svc, small(tk, format!("`hk service install` writes the systemd user unit ({}) and never enables it: nothing starts at login.", crate::service::unit()))].spacing(6);

    // 2. Checks.
    let kaggle_info: El<'_> = match vm.secrets.as_ref().map(|x| &x.kaggle) {
        Some(k) if k.set => small(tk, format!("The service has {}{}", k.detail.clone().unwrap_or_else(|| "a key".into()), k.last4.clone().map(|l| format!(" · {l}")).unwrap_or_default())).into(),
        _ => Space::new().into(),
    };
    let py_ok = app.wizard.checks.get(&Check::Python).map(|r| r.level == Level::Ok).unwrap_or(false);
    let checks = column![
        check_row(app, Check::ClaudeLogin, Some(secondary_btn(tk, "Log in", Some(Msg::ClaudeLogin)))),
        check_row(app, Check::Kaggle, Some(row![kaggle_info, secondary_btn(tk, "Import kaggle.json…", writable.then_some(Msg::ImportKaggle))].spacing(8).align_y(Alignment::Center).into())),
        check_row(app, Check::Gh, None),
        check_row(app, Check::Bwrap, None),
        check_row(app, Check::Python, Some(secondary_btn(tk, if py_ok { "Reinstall" } else { "Set up" }, dispatch.then_some(Msg::PySetup)))),
        row![
            level_glyph(app, app.wizard.limits.as_ref().map(|l| if l.starts_with("passed") { Level::Ok } else if l.starts_with("running") { Level::Running } else { Level::Fail })),
            column![txt(tk, "Limits test").size(tk.size), small(tk, app.wizard.limits.clone().unwrap_or_else(|| "Starts a tiny systemd canary under the active limits profile".into()))].spacing(1).width(Length::Fill),
            secondary_btn(tk, "Run test", dispatch.then_some(Msg::LimitsTest)),
        ]
        .spacing(10)
        .align_y(Alignment::Center),
        row![small(tk, if dispatch { String::new() } else { format!("Import, setup and the limits test need the service: {why_not}.") }), spacer(), secondary_btn(tk, "Recheck all", Some(Msg::RecheckAll))].spacing(10).align_y(Alignment::Center),
    ]
    .spacing(12);

    // 3. Slack.
    let sec = vm.secrets.as_ref();
    let token = |label_s: &'static str, key: &'static str, val: &'a str, info: Option<&hk_proto::SecretInfo>, ph: &'static str| -> El<'a> {
        row![
            column![txt(tk, label_s).size(tk.size), secret_line(tk, info)].spacing(1).width(220),
            text_input(ph, val).secure(true).on_input_maybe(writable.then_some(move |v| Msg::SlackEdit(key, v))).on_submit(Msg::SlackSave(key)).font(tk.mono).size(tk.size).padding([6, 8]).width(Length::Fill).style(theme::input(tk)),
            secondary_btn(tk, "Save", (writable && !val.is_empty()).then_some(Msg::SlackSave(key))),
        ]
        .spacing(10)
        .align_y(Alignment::Center)
        .into()
    };
    let slack_cfg = sec.map(|x| &x.slack);
    let channel_ph = slack_cfg.map(|c| c.channel.clone()).filter(|c| !c.is_empty()).unwrap_or_else(|| "channel id (C0123…)".into());
    let user_ph = slack_cfg.map(|c| c.user.clone()).filter(|c| !c.is_empty()).unwrap_or_else(|| "your user id (U0123…)".into());
    let team_ph = slack_cfg.and_then(|c| c.team_id.clone()).filter(|c| !c.is_empty()).unwrap_or_else(|| "team id (T0123…)".into());
    let appid_ph = slack_cfg.and_then(|c| c.app_id.clone()).filter(|c| !c.is_empty()).unwrap_or_else(|| "app id (A0123…)".into());
    let digest_ph = slack_cfg.map(|c| c.digest_time.clone()).filter(|c| !c.is_empty()).unwrap_or_else(|| "08:00".into());
    let slack = column![
        row![small(tk, "1. Create the app from the manifest, 2. install it to your workspace, 3. paste both tokens.").width(Length::Fill), secondary_btn(tk, "Copy manifest", connected.then_some(Msg::CopyManifest))].spacing(10).align_y(Alignment::Center),
        token("Bot token", "bot", &app.wizard.slack_bot, sec.map(|x| &x.slack_bot), "xoxb-…"),
        token("App token (Socket Mode)", "app", &app.wizard.slack_app, sec.map(|x| &x.slack_app), "xapp-…"),
        row![
            column![txt(tk, "Channel and user").size(tk.size), small(tk, if slack_cfg.map(|c| c.configured).unwrap_or(false) { "Configured" } else { "Where pings go, and who to mention" })].spacing(1).width(220),
            text_input(&channel_ph, &app.wizard.slack_channel).on_input_maybe(writable.then_some(|v| Msg::SlackEdit("channel", v))).font(tk.mono).size(tk.size).padding([6, 8]).style(theme::input(tk)),
            text_input(&user_ph, &app.wizard.slack_user).on_input_maybe(writable.then_some(|v| Msg::SlackEdit("user", v))).font(tk.mono).size(tk.size).padding([6, 8]).style(theme::input(tk)),
            secondary_btn(tk, "Save", (writable && !(app.wizard.slack_channel.trim().is_empty() && app.wizard.slack_user.trim().is_empty())).then_some(Msg::SlackSave("cfg"))),
        ]
        .spacing(10)
        .align_y(Alignment::Center),
        row![
            column![txt(tk, "Team and app id").size(tk.size), small(tk, "Slash commands are accepted only from these")].spacing(1).width(220),
            text_input(&team_ph, &app.wizard.slack_team).on_input_maybe(writable.then_some(|v| Msg::SlackEdit("team", v))).on_submit(Msg::SlackSave("ids")).font(tk.mono).size(tk.size).padding([6, 8]).style(theme::input(tk)),
            text_input(&appid_ph, &app.wizard.slack_app_id).on_input_maybe(writable.then_some(|v| Msg::SlackEdit("app_id", v))).on_submit(Msg::SlackSave("ids")).font(tk.mono).size(tk.size).padding([6, 8]).style(theme::input(tk)),
            secondary_btn(tk, "Save", (writable && !(app.wizard.slack_team.trim().is_empty() && app.wizard.slack_app_id.trim().is_empty())).then_some(Msg::SlackSave("ids"))),
        ]
        .spacing(10)
        .align_y(Alignment::Center),
        row![
            column![txt(tk, "Daily digest").size(tk.size), small(tk, "Local time the digest is posted (HH:MM)")].spacing(1).width(220),
            text_input(&digest_ph, &app.wizard.slack_digest).on_input_maybe(writable.then_some(|v| Msg::SlackEdit("digest", v))).on_submit(Msg::SlackSave("digest")).font(tk.num_font).size(tk.size).padding([6, 8]).width(120).style(theme::input(tk)),
            spacer(),
            secondary_btn(tk, "Save", (writable && !app.wizard.slack_digest.trim().is_empty()).then_some(Msg::SlackSave("digest"))),
        ]
        .spacing(10)
        .align_y(Alignment::Center),
        row![spacer(), small(tk, if dispatch { "" } else { why_not }), secondary_btn(tk, "Send test", dispatch.then_some(Msg::SlackTest)), secondary_btn(tk, "Ping a gate", writable.then_some(Msg::SlackPing))].spacing(10).align_y(Alignment::Center),
    ]
    .spacing(12);

    // 4. GitHub per competition.
    let mut git = column![].spacing(10);
    let comps = vm.sorted(false);
    if comps.is_empty() {
        git = git.push(small(tk, "No competitions yet: link each one to a private GitHub repo after its kickoff."));
    }
    for c in comps {
        let st = vm.git.get(&c.slug);
        let mut r = row![txt(tk, &c.name).size(tk.size).width(180)].spacing(10).align_y(Alignment::Center);
        match st {
            Some(g) if g.linked => {
                r = r.push(row![icon_c(Icon::Check, 14.0, tk.good), small(tk, format!("Linked to {}{}", g.remote.clone().unwrap_or_default(), g.branch.clone().map(|b| format!(" ({b})")).unwrap_or_default())).color(tk.text2)].spacing(6).align_y(Alignment::Center).width(Length::Fill));
            }
            _ => {
                let v = app.wizard.git_remote.get(&c.slug).map(|s| s.as_str()).unwrap_or("");
                let slug = c.slug.clone();
                r = r.push(text_input("owner/name of a private repo", v).on_input_maybe(dispatch.then_some(move |t| Msg::GitEdit(slug.clone(), t))).on_submit(Msg::GitLink(c.slug.clone())).font(tk.mono).size(tk.size).padding([6, 8]).width(Length::Fill).style(theme::input(tk)));
                r = r.push(secondary_btn(tk, "Link", (dispatch && !v.trim().is_empty()).then(|| Msg::GitLink(c.slug.clone()))));
            }
        }
        git = git.push(r);
    }

    let done = row![spacer(), secondary_btn(tk, "Skip for now", Some(Msg::SetupDone)), primary_btn(tk, "Done", Some(Msg::SetupDone))].spacing(10);
    let body = column![
        heading(tk, "Set up hk"),
        small(tk, "Everything the harness needs before the first competition. Each step can be rechecked; nothing here starts a competition."),
        vgap(8.0),
        step(tk, "1", "Service", "The supervisor that runs competitions", svc.into()),
        step(tk, "2", "Checks", "The same checks `hk doctor` runs", checks.into()),
        step(tk, "3", "Slack", "Pings and buttons on your phone (optional)", slack.into()),
        step(tk, "4", "GitHub", "A private repo per competition (optional)", git.into()),
        hairline(tk),
        done,
    ]
    .spacing(8);
    column_page(tk, body)
}
