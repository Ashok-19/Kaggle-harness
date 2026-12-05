//! The main-area router, and the shared service empty state and activity line.

use super::*;
use crate::app::Route;
use crate::fmt;
use crate::model::ServiceState;
use iced::widget::column;
use iced::{Alignment, Length};

pub fn main_view(app: &App) -> El<'_> {
    match &app.route {
        Route::Overview => super::overview::view(app),
        Route::Comp(s) => crate::screens::comp::view(app, s),
        Route::NeedsYou => crate::screens::inbox::view(app),
        Route::Settings => super::settings_view::view(app),
        Route::Kickoff => crate::screens::kickoff::view(app),
        Route::Setup => super::wizard::view(app),
    }
}

/// An empty state: an icon, one sentence (with the detail), exactly one action.
fn empty<'a>(tk: &Tokens, title: &'a str, detail: String, action: &'a str, msg: Option<Msg>) -> El<'a> {
    let mut c = column![icon_c(Icon::CircleAlert, 24.0, tk.muted), txt(tk, title).color(tk.text2), small(tk, detail)].spacing(8).align_x(Alignment::Center);
    if let Some(m) = msg {
        c = c.push(vgap(4.0));
        c = c.push(secondary_btn(tk, action, Some(m)));
    }
    container(c).padding(40).center_x(Length::Fill).into()
}

/// The empty state when the service does not answer: its one action follows the pill.
pub fn service_empty(app: &App) -> El<'_> {
    let tk = &app.tk;
    let s = &app.vm.service;
    let (title, action, msg) = match s.state {
        ServiceState::NotInstalled => ("The service is not installed", "Open setup", Some(Msg::Nav(Route::Setup))),
        ServiceState::Stopped => ("The service is stopped", "Start the service", Some(Msg::Service(crate::service::Action::Start))),
        ServiceState::Failed => ("The service failed", "Show logs", Some(Msg::ShowLogs)),
        ServiceState::VersionMismatch => ("The service runs another version", "Upgrade", Some(Msg::Service(crate::service::Action::Upgrade))),
        ServiceState::Unreachable => ("Nothing answers on the socket", "Try again", Some(Msg::Reconnect)),
        _ => ("Connecting to the service…", "Try again", Some(Msg::Reconnect)),
    };
    empty(tk, title, if s.detail.is_empty() { "The app is a client of `hk serve`.".into() } else { s.detail.clone() }, action, msg)
}

/// The live activity line: accent dots, primary text, a muted timer (only while live);
/// otherwise a muted "last activity" line.
pub fn activity_line(app: &App, slug: &str) -> Option<El<'static>> {
    let tk = &app.tk;
    let a = app.vm.activity.get(slug)?;
    let age = fmt::secs_until(&a.ts, app.now).map(|s| -s).unwrap_or(i64::MAX);
    let live = a.live && (0..7200).contains(&age);
    let r = if live {
        let motion = !app.transcript.reduce_motion();
        row![live_dots(tk, app.now.timestamp() as u32, motion), txt(tk, a.text.clone()), num(tk, fmt::timer(age)).size(tk.small).color(tk.muted)].spacing(8).align_y(Alignment::Center)
    } else {
        let mut r = row![small(tk, a.text.clone())].spacing(8).align_y(Alignment::Center);
        if !a.ts.is_empty() {
            r = r.push(tip(tk, small(tk, fmt::ago(&a.ts, app.now)).color(tk.faint), fmt::utc(&a.ts), iced::widget::tooltip::Position::Bottom));
        }
        r
    };
    Some(r.into())
}
