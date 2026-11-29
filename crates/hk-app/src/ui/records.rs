//! The Records & digest pane (docs/app-plan.md "Other panes"): the digest (copy as markdown,
//! send to Slack), a searchable event log (`events.query`), facts, audits, git (link, push,
//! status), the sources allowlist of the competition's settings, and the CV scheme with its
//! split epochs (`cv.status`) and a code competition's package state (`package.status`). Plus
//! the "Inspect prompt"
//! drawer (`debug.context`): exactly what the next worker would be sent.

use super::*;
use crate::data::{Got, Key, RMsg, Tab};
use crate::fmt;
use iced::widget::{column, text_input};
use iced::{Alignment, Length};
use serde_json::Value;

fn r(x: RMsg) -> Msg {
    Msg::R(x)
}

fn vs(v: &Value, k: &str) -> String {
    match v.get(k) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(o) => o.to_string(),
    }
}

/// One event's data as a short line (`k=v` pairs, long values cut).
pub fn event_line(d: &Value) -> String {
    match d {
        Value::Object(o) => o
            .iter()
            .filter(|(_, v)| !v.is_null())
            .map(|(k, v)| {
                let s = match v {
                    Value::String(s) => s.clone(),
                    o => o.to_string(),
                };
                format!("{k}={}", crate::ledger::one_line(&s, 80))
            })
            .collect::<Vec<_>>()
            .join("  "),
        Value::Null => String::new(),
        o => o.to_string(),
    }
}

fn digest<'a>(app: &'a App, slug: &str) -> El<'a> {
    let tk = &app.tk;
    let k = Key::Digest(slug.into());
    let can = app.vm.can_dispatch();
    match app.r.got.get(&k) {
        Some(Got::Digest(d)) => {
            let send = secondary_btn(tk, "Send to Slack", can.then(|| r(RMsg::SendDigest)));
            let send = if can {
                send
            } else {
                tip(
                    tk,
                    send,
                    format!("Posting to Slack: {}", app.ro_reason()),
                    iced::widget::tooltip::Position::Bottom,
                )
            };
            column![
                row![
                    secondary_btn(tk, "Copy as markdown", Some(r(RMsg::CopyDigest))),
                    send,
                    spacer(),
                    icon_btn(
                        tk,
                        crate::icons::Icon::Refresh,
                        "Reload".into(),
                        Some(r(RMsg::Refresh(k.clone()))),
                        false
                    )
                ]
                .spacing(8)
                .align_y(Alignment::Center),
                container(
                    text(d.markdown.clone())
                        .font(tk.mono)
                        .size(tk.mono_size)
                        .color(tk.text)
                )
                .padding(14)
                .width(Length::Fill)
                .style(theme::panel(tk.raised, iced::Color::TRANSPARENT, theme::radius::BTN)),
                small(
                    tk,
                    "The same digest the service posts to Slack each day (Slack markdown)."
                ),
            ]
            .spacing(10)
            .into()
        }
        _ => super::ledger_view::status_line(tk, app.r.status(&k), "the digest")
            .unwrap_or_else(|| small(tk, "").into()),
    }
}

fn events<'a>(app: &'a App, slug: &str) -> El<'a> {
    let tk = &app.tk;
    let k = Key::Events(slug.into());
    let search = text_input(
        "Search kinds and data (e.g. lb_score, gate, e0004)…",
        &app.r.events_q,
    )
    .on_input(|q| r(RMsg::EventsQuery(q)))
    .on_submit(r(RMsg::EventsSearch))
    .icon(iced::widget::text_input::Icon { font: crate::icons::FONT, code_point: Icon::Search.char(), size: Some(14.0.into()), spacing: 8.0, side: iced::widget::text_input::Side::Left })
    .font(tk.ui)
    .size(tk.size)
    .padding([6, 10])
    .style(theme::input(tk));
    let mut col = column![search].spacing(8);
    let page = match app.r.got.get(&k) {
        Some(Got::Events(p)) => Some(p),
        _ => None,
    };
    let list = app.r.events.get(slug);
    match (list, page) {
        (Some(l), p) => {
            col = col.push(small(
                tk,
                format!(
                    "{} of {} events{}",
                    l.len(),
                    p.map(|p| p.total).unwrap_or(l.len()),
                    if app.r.events_q.trim().is_empty() {
                        String::new()
                    } else {
                        format!(" matching “{}”", app.r.events_q.trim())
                    }
                ),
            ));
            let mut lines = column![].spacing(3);
            for e in l {
                let kc = if e.kind.contains("fail")
                    || e.kind.contains("error")
                    || e.kind.contains("panic")
                {
                    tk.red
                } else {
                    tk.text
                };
                lines = lines.push(
                    row![
                        tip(tk, num(tk, crate::ledger::short_time(&e.ts, app.now))
                            .size(tk.small)
                            .color(tk.muted)
                            .width(92), fmt::utc(&e.ts), iced::widget::tooltip::Position::Right),
                        text(e.kind.clone())
                            .font(tk.mono)
                            .size(tk.mono_size)
                            .color(kc)
                            .width(160),
                        small(tk, event_line(&e.data)).color(tk.muted)
                    ]
                    .spacing(8)
                    .align_y(Alignment::Start),
                );
            }
            col = col.push(lines);
            if p.and_then(|p| p.next_cursor.as_ref()).is_some() {
                col = col.push(secondary_btn(tk, "Load older", Some(r(RMsg::EventsMore))));
            }
        }
        (None, _) => {
            if let Some(l) = super::ledger_view::status_line(tk, app.r.status(&k), "the event log")
            {
                col = col.push(l);
            }
        }
    }
    col.into()
}

fn facts<'a>(app: &'a App, slug: &str) -> El<'a> {
    let tk = &app.tk;
    let k = Key::Facts(slug.into());
    match app.r.got.get(&k) {
        Some(Got::Facts(f)) if f.facts.is_empty() => small(tk, "No facts recorded yet. Workers and the auditor record verified facts about the data and the metric here.").into(),
        Some(Got::Facts(f)) => {
            let mut col = column![].spacing(8);
            for x in &f.facts {
                let status = vs(x, "status");
                let c = match status.as_str() {
                    "refuted" => tk.red,
                    "superseded" => tk.faint,
                    _ => tk.text,
                };
                let claim = [vs(x, "claim"), vs(x, "key")].into_iter().find(|s| !s.is_empty()).unwrap_or_default();
                let mut fc = column![row![num(tk, vs(x, "id")).size(tk.label).color(tk.muted), word(tk, vs(x, "kind"), tk.muted), small(tk, status.clone()).color(c)].spacing(8).align_y(Alignment::Center), small(tk, claim).color(c)].spacing(3);
                let val = vs(x, "value");
                if !val.is_empty() {
                    fc = fc.push(row![label(tk, "Value"), mono(tk, val).size(tk.small)].spacing(8));
                }
                let ev = vs(x, "evidence");
                if !ev.is_empty() {
                    fc = fc.push(small(tk, format!("Evidence: {}", crate::ledger::one_line(&ev, 200))).color(tk.faint));
                }
                col = col.push(fc);
            }
            col.into()
        }
        _ => super::ledger_view::status_line(tk, app.r.status(&k), "facts").unwrap_or_else(|| small(tk, "").into()),
    }
}

fn audits<'a>(app: &'a App, slug: &str) -> El<'a> {
    let tk = &app.tk;
    let k = Key::Audits(slug.into());
    match app.r.got.get(&k) {
        Some(Got::Audits(a)) if a.audits.is_empty() => small(tk, "No audits yet.").into(),
        Some(Got::Audits(a)) => {
            let mut col = column![].spacing(10);
            for x in &a.audits {
                let v = x.get("verdict").unwrap_or(x);
                let verdict = vs(v, "verdict");
                let leak = v.get("leakage").and_then(|l| l.as_bool()).unwrap_or(false);
                let pass = verdict == "ok" && !leak;
                let c = if pass { tk.good } else { tk.warn };
                let exp = vs(v, "exp");
                let mut ac = column![row![
                    button(num(tk, exp.clone()).size(tk.small).color(tk.link))
                        .padding(0)
                        .style(theme::ghost(tk, false))
                        .on_press(r(RMsg::OpenExp(slug.to_string(), exp.clone()))),
                    icon_c(if pass { Icon::Check } else { Icon::Alert }, 14.0, c),
                    text(if verdict.is_empty() {
                        "Unknown".to_string()
                    } else {
                        crate::fmt::cap(&verdict)
                    })
                    .font(medium(tk.ui))
                    .size(tk.small)
                    .color(c),
                    small(
                        tk,
                        if leak {
                            "Leakage suspected".to_string()
                        } else {
                            String::new()
                        }
                    )
                    .color(tk.red),
                    small(tk, format!("Claims ok: {}", vs(v, "claims_ok"))),
                    spacer(),
                    tip(tk, small(tk, fmt::when(&vs(x, "ts"), app.now, false)), fmt::utc(&vs(x, "ts")), iced::widget::tooltip::Position::Left),
                ]
                .spacing(10)
                .align_y(Alignment::Center)]
                .spacing(3);
                let notes = vs(v, "notes");
                if !notes.is_empty() {
                    ac = ac.push(small(tk, notes).color(tk.text));
                }
                if let Some(ideas) = v.get("ideas").and_then(|i| i.as_array()) {
                    for i in ideas.iter().take(4) {
                        ac = ac.push(small(
                            tk,
                            format!("→ {}", crate::ledger::one_line(&vs(i, "text"), 160)),
                        ));
                    }
                }
                col = col.push(hairline(tk));
                col = col.push(container(ac).padding([8, 0]).width(Length::Fill));
            }
            col.into()
        }
        _ => super::ledger_view::status_line(tk, app.r.status(&k), "audits")
            .unwrap_or_else(|| small(tk, "").into()),
    }
}

fn git<'a>(app: &'a App, slug: &str) -> El<'a> {
    let tk = &app.tk;
    let can = app.vm.can_dispatch();
    let Some(g) = app.vm.git.get(slug) else {
        return small(tk, "Reading git status…").into();
    };
    let mut col = column![].spacing(10);
    if g.linked {
        col = col.push(
            row![
                word(tk, "linked", tk.good),
                small(
                    tk,
                    format!(
                        "{} · branch {}{}",
                        g.remote.clone().unwrap_or_default(),
                        g.branch.clone().unwrap_or_else(|| "harness".into()),
                        g.prefix
                            .as_ref()
                            .map(|p| format!(" · {p}/"))
                            .unwrap_or_default()
                    )
                )
                .color(tk.text),
                spacer(),
                secondary_btn(tk, "Push now", can.then(|| r(RMsg::GitPush)))
            ]
            .spacing(10)
            .align_y(Alignment::Center),
        );
        let last = g
            .last_push
            .as_ref()
            .map(|p| format!("last push {} · {}", vs(p, "ts"), vs(p, "status")))
            .unwrap_or_else(|| "never pushed".into());
        col = col.push(small(
            tk,
            format!(
                "{last}{}",
                g.push_every_min
                    .map(|m| format!(" · pushes every {m} min"))
                    .unwrap_or_default()
            ),
        ));
    } else {
        let input = text_input("owner/name of a private GitHub repo", &app.r.git_remote)
            .on_input(|v| r(RMsg::GitRemote(v)))
            .on_submit(r(RMsg::GitLink))
            .font(tk.ui)
            .size(tk.size)
            .padding([5, 10])
            .style(theme::input(tk));
        col = col.push(small(tk, "Not linked: the harness commits to a local repo only. Linking pushes a `harness` branch to a private GitHub repo (privacy-checked, never data or secrets)."));
        col = col.push(
            row![
                input,
                primary_btn(
                    tk,
                    "Link",
                    (can && !app.r.git_remote.trim().is_empty()).then(|| r(RMsg::GitLink))
                )
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        );
        if !can {
            col = col.push(small(tk, format!("Linking runs gh: {}.", app.ro_reason())));
        }
    }
    if g.commits.is_empty() {
        col = col.push(small(tk, "No harness commits yet."));
    } else {
        let mut cc = column![label(tk, "Commits")].spacing(3);
        for c in g.commits.iter().take(100) {
            let sha = vs(c, "sha");
            let exp = vs(c, "exp");
            let mut line = row![tip(
                tk,
                button(
                    num(tk, sha.chars().take(8).collect::<String>())
                        .size(tk.label)
                        .color(tk.link)
                )
                .padding(0)
                .style(theme::ghost(tk, false))
                .on_press(Msg::Copy(sha.clone())),
                "Copy the sha".into(),
                iced::widget::tooltip::Position::Bottom
            )]
            .spacing(8)
            .align_y(Alignment::Center);
            if !exp.is_empty() {
                line = line.push(
                    button(num(tk, exp.clone()).size(tk.label))
                        .padding(0)
                        .style(theme::ghost(tk, false))
                        .on_press(r(RMsg::OpenExp(slug.to_string(), exp))),
                );
            }
            line = line
                .push(small(tk, crate::ledger::one_line(&vs(c, "message"), 120)).color(tk.text));
            cc = cc.push(line);
        }
        col = col.push(cc);
    }
    col.into()
}

fn sources<'a>(app: &'a App, slug: &str) -> El<'a> {
    let tk = &app.tk;
    let k = Key::CompSettings(slug.into());
    let can = app.vm.can_write();
    let mut col = column![small(tk, "Public datasets, models and notebooks workers may use (competition settings). Removing one is immediate; adding one is checked by the service.")].spacing(10);
    match app.r.got.get(&k) {
        Some(Got::CompSettings(sv)) => {
            if sv.allowed_sources.is_empty() {
                col = col.push(small(
                    tk,
                    "Nothing allowed beyond the competition's own data.",
                ));
            }
            for s in &sv.allowed_sources {
                col = col.push(
                    row![
                        num(tk, s.reference.clone()).size(tk.small),
                        word(tk, s.kind.clone(), tk.muted),
                        small(tk, s.licence.clone()).color(tk.text),
                        small(tk, s.note.clone()),
                        spacer(),
                        button(text("Remove").font(tk.ui).size(tk.small).color(tk.red))
                            .padding([3, 8])
                            .style(theme::ghost(tk, false))
                            .on_press_maybe(can.then(|| r(RMsg::SrcRemove(s.clone()))))
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                );
            }
            if let Some(pol) = &sv.settings.public_code_policy {
                col = col.push(small(tk, format!("Public code policy: {pol}")));
            }
        }
        _ => {
            if let Some(l) = super::ledger_view::status_line(tk, app.r.status(&k), "the settings") {
                col = col.push(l);
            }
        }
    }
    let f = |i: usize, ph: &'static str, w: f32| -> El<'a> {
        text_input(ph, &app.r.src[i])
            .on_input(move |v| r(RMsg::SrcEdit(i, v)))
            .font(tk.ui)
            .size(tk.size)
            .padding([5, 8])
            .width(Length::Fixed(w))
            .style(theme::input(tk))
            .into()
    };
    col = col.push(
        row![
            f(0, "owner/name", 200.0),
            f(1, "dataset | model | kernel", 150.0),
            f(2, "licence", 110.0),
            f(3, "note", 160.0),
            primary_btn(
                tk,
                "Allow",
                (can && !app.r.src[0].trim().is_empty()).then(|| r(RMsg::SrcAdd))
            )
        ]
        .spacing(6)
        .align_y(Alignment::Center)
        .wrap(),
    );
    if !can {
        col = col.push(small(tk, format!("Changes are off: {}.", app.ro_reason())));
    }
    col.into()
}

fn short_sha(s: &str) -> String {
    s.chars().take(10).collect()
}

/// The CV scheme in force, its split epochs and any pending change; then, for a code
/// competition, its package jobs, the rehearsal gate and the submission governor.
fn cv_package<'a>(app: &'a App, slug: &str) -> El<'a> {
    let tk = &app.tk;
    let twelve = app.settings.general.clock == "12h";
    let mut col = column![].spacing(12);
    let ck = Key::Cv(slug.into());
    let mut cv = column![row![label(tk, "CV scheme"), spacer(), icon_btn(tk, crate::icons::Icon::Refresh, "Reload".into(), Some(r(RMsg::Refresh(ck.clone()))), false)].align_y(Alignment::Center)].spacing(6);
    match app.r.got.get(&ck) {
        Some(Got::Cv(c)) => {
            let scheme = vs(&c.scheme, "scheme");
            let mut line = row![txt(tk, if scheme.is_empty() { "—".to_string() } else { scheme }).size(tk.size), word(tk, if c.explicit { "set at kickoff" } else { "the default for the task" }, tk.muted)].spacing(8).align_y(Alignment::Center);
            for k in ["time_col", "group_col", "gap", "horizon"] {
                let v = vs(&c.scheme, k);
                if !v.is_empty() && v != "0" && v != "0.0" {
                    line = line.push(small(tk, format!("{k} {v}")));
                }
            }
            cv = cv.push(line);
            let why = vs(&c.scheme, "why");
            if !why.is_empty() {
                cv = cv.push(small(tk, format!("why: {why}")));
            }
            if let Some(a) = c.adversarial_auc {
                cv = cv.push(small(tk, format!("adversarial validation AUC (train vs test): {a:.3}{}", if a > 0.6 { " · the test set differs from train" } else { "" })).color(if a > 0.6 { tk.amber } else { tk.text }));
            }
            if !c.mimic.is_empty() {
                cv = cv.push(small(tk, format!("mimic scores: {}", c.mimic.iter().map(|(k, v)| format!("{k} {v:.3}")).collect::<Vec<_>>().join(" · "))));
            }
            if let Some(pp) = &c.proposed {
                cv = cv.push(container(small(tk, format!("Proposed change ({}): {} → {} · {}  (never auto-applies: decide it in the inbox)", vs(pp, "id"), vs(&pp["from"], "scheme"), vs(&pp["to"], "scheme"), vs(pp, "why"))).color(tk.text)).padding([8, 12]).width(Length::Fill).style(theme::panel(tint(tk.accent, tk), tk.accent, 10.0)));
            }
            if c.pending.is_some() || c.draining {
                cv = cv.push(small(tk, format!("An approved change{} waits for the lanes to drain{}", c.pending_gate.as_deref().map(|g| format!(" ({g})")).unwrap_or_default(), if c.draining { ": draining now" } else { "" })).color(tk.amber));
            }
            let h = |s: &'static str, w: f32| label(tk, s).width(w);
            let mut ep = column![row![h("Epoch", 50.0), h("Scheme", 100.0), h("Split", 90.0), h("Rows", 50.0), h("Exps", 40.0)].spacing(8)].spacing(4);
            for e in c.epochs.iter().rev() {
                let made = e.ts.as_deref().map(|t| format!("split made {}", fmt::clock(t, twelve))).unwrap_or_else(|| "split time unknown".into());
                let mut r0 = row![tip(tk, num(tk, e.epoch.to_string()).size(tk.small).width(50), made, iced::widget::tooltip::Position::Top), small(tk, e.scheme.clone().unwrap_or_default()).color(tk.text).width(100), num(tk, e.split_sha.as_deref().map(short_sha).unwrap_or_default()).size(tk.small).color(tk.muted).width(90), num(tk, e.holdout_rows.map(|n| n.to_string()).unwrap_or_default()).size(tk.small).width(50), num(tk, e.experiments.to_string()).size(tk.small).width(40)].spacing(8).align_y(Alignment::Center);
                if e.current {
                    r0 = r0.push(word(tk, "in force", tk.good));
                }
                ep = ep.push(r0);
            }
            cv = cv.push(label(tk, "Split epochs"));
            cv = cv.push(ep);
            cv = cv.push(small(tk, "A new epoch starts when an approved CV change lands: the champion and the top banked runs are rerun under it, and scores compare only within an epoch."));
        }
        _ => {
            if let Some(l) = super::ledger_view::status_line(tk, app.r.status(&ck), "the CV status") {
                cv = cv.push(l);
            }
        }
    }
    col = col.push(cv);
    col = col.push(hairline(tk));
    let pk = Key::Package(slug.into());
    let mut pc = column![row![label(tk, "Code-competition package"), spacer(), icon_btn(tk, crate::icons::Icon::Refresh, "Reload".into(), Some(r(RMsg::Refresh(pk.clone()))), false)].align_y(Alignment::Center)].spacing(6);
    match app.r.got.get(&pk) {
        Some(Got::Package(ps)) => match &ps.code {
            None => {
                pc = pc.push(small(tk, "Not a code competition: submissions are CSV files, no package is built."));
            }
            Some(code) => {
                let mut facts = vec![];
                for k in ["runtime_limit_s", "internet", "gpu", "hidden_rows", "accelerator"] {
                    let v = vs(code, k);
                    if !v.is_empty() {
                        facts.push(format!("{k} {v}"));
                    }
                }
                if !facts.is_empty() {
                    pc = pc.push(small(tk, format!("Code Requirements: {}", facts.join(" · "))).color(tk.text));
                }
                for pr in &ps.problems {
                    pc = pc.push(row![icon_c(Icon::Alert, 14.0, tk.warn), small(tk, pr.to_string()).color(tk.warn)].spacing(6));
                }
                let g = &ps.governor;
                pc = pc.push(small(tk, format!("Governor: {} submitted · {} failed · {} scored · runtime ×{:.2}{}", g.submitted, g.failed, g.scored, g.runtime_scale, g.pending.as_deref().map(|p| format!(" · pending {}", short_sha(p))).unwrap_or_default())));
                if ps.jobs.is_empty() {
                    pc = pc.push(small(tk, "No package jobs yet."));
                }
                for j in ps.jobs.iter().take(20) {
                    let sc = match j.stage.as_str() {
                        "done" => tk.good,
                        "failed" => tk.red,
                        _ => tk.muted,
                    };
                    let mut line = row![num(tk, j.exp.clone()).size(tk.small), word(tk, j.stage.clone(), sc)].spacing(8).align_y(Alignment::Center);
                    if !j.members.is_empty() {
                        line = line.push(small(tk, j.members.iter().map(|m| format!("{} ×{:.2}", m.exp, m.weight)).collect::<Vec<_>>().join(" + ")));
                    }
                    if let (Some(p), Some(l)) = (j.projected_s, j.limit_s) {
                        line = line.push(num(tk, format!("{} / {}", fmt::span(p as i64), fmt::span(l as i64))).size(tk.small).color(if p > l * 0.8 { tk.amber } else { tk.muted }));
                    }
                    if let (Some(p), Some(l)) = (j.peak_ram_mb, j.ram_limit_mb) {
                        line = line.push(num(tk, format!("{:.0} / {:.0} MB", p, l)).size(tk.small).color(tk.muted));
                    }
                    if let Some(lb) = j.lb {
                        line = line.push(num(tk, format!("LB {}", fmt::score(lb, &app.settings.data.score_precision))).size(tk.small).color(tk.good));
                    }
                    let mut jc = column![line].spacing(2);
                    for gr in &j.gate {
                        jc = jc.push(small(tk, format!("rehearsal gate: {gr}")).color(tk.red));
                    }
                    let bad: Vec<String> = j.messy.iter().filter(|(_, v)| v.as_str() != "ok").map(|(k, v)| format!("{k}: {v}")).collect();
                    if !bad.is_empty() {
                        jc = jc.push(small(tk, format!("messy inputs: {}", bad.join(" · "))).color(tk.amber));
                    }
                    if let Some(f) = &j.failure {
                        jc = jc.push(small(tk, format!("failed{}: {f}", j.failure_class.as_deref().map(|c| format!(" ({c})")).unwrap_or_default())).color(tk.red));
                    }
                    pc = pc.push(container(jc).padding([6, 0]).width(Length::Fill));
                }
                for sb in ps.submissions.iter().take(10) {
                    pc = pc.push(small(tk, format!("{} · {} · {} submitted, {} failed{}{}", short_sha(&sb.sha), sb.exp, sb.submitted, sb.failures, sb.scored.map(|x| format!(" · scored {x}")).unwrap_or_default(), if sb.tombstoned { " · tombstoned" } else { "" })));
                }
            }
        },
        _ => {
            if let Some(l) = super::ledger_view::status_line(tk, app.r.status(&pk), "the package status") {
                pc = pc.push(l);
            }
        }
    }
    col = col.push(pc);
    col.into()
}

pub fn pane(app: &App) -> El<'_> {
    let tk = &app.tk;
    let Some(slug) = crate::data::pane_slug(app) else {
        return small(tk, "Pick a competition.").into();
    };
    let mut tabs = row![].spacing(2);
    for t in Tab::ALL {
        tabs = tabs.push(super::ledger_view::seg(
            tk,
            t.label(),
            app.r.tab == t,
            r(RMsg::Tab(t)),
        ));
    }
    let inspect = secondary_btn(
        tk,
        "Inspect prompt",
        Some(r(RMsg::Drawer(Some((slug.clone(), "experimenter".into()))))),
    );
    let body = match app.r.tab {
        Tab::Digest => digest(app, &slug),
        Tab::Events => events(app, &slug),
        Tab::Facts => facts(app, &slug),
        Tab::Audits => audits(app, &slug),
        Tab::Git => git(app, &slug),
        Tab::Sources => sources(app, &slug),
        Tab::Cv => cv_package(app, &slug),
    };
    column![
        row![tabs.wrap(), spacer(), inspect]
            .spacing(8)
            .align_y(Alignment::Center),
        hairline(tk),
        body
    ]
    .spacing(12)
    .into()
}

/// The Inspect-prompt drawer (an overlay from the right edge).
pub fn drawer(app: &App) -> Option<El<'_>> {
    let tk = &app.tk;
    let (slug, role) = app.r.drawer.clone()?;
    let k = Key::Debug(slug.clone(), role.clone());
    let mut roles = row![].spacing(2);
    for rl in ["experimenter", "strategist", "auditor", "researcher"] {
        roles = roles.push(super::ledger_view::seg(
            tk,
            rl,
            role == rl,
            r(RMsg::Drawer(Some((slug.clone(), rl.into())))),
        ));
    }
    let head = row![
        txt(tk, format!("Inspect prompt · {slug}")).font(iced::Font {
            weight: iced::font::Weight::Semibold,
            ..tk.ui
        }),
        spacer(),
        roles,
        icon_btn(
            tk,
            crate::icons::Icon::X,
            "Close (Esc)".into(),
            Some(r(RMsg::Drawer(None))),
            false
        )
    ]
    .spacing(10)
    .align_y(Alignment::Center);
    let body: El<'_> = match app.r.got.get(&k) {
        Some(Got::Debug(d)) => {
            let block = |title: &'static str, s: &str| -> El<'_> {
                column![
                    label(tk, title),
                    container(
                        text(s.to_string())
                            .font(tk.mono)
                            .size(tk.mono_size)
                            .color(tk.text)
                    )
                    .padding(12)
                    .width(Length::Fill)
                    .style(theme::panel(tk.raised, tk.hairline, 8.0))
                ]
                .spacing(6)
                .into()
            };
            crate::ui::scroll(tk, 
                column![
                    row![
                        small(
                            tk,
                            format!(
                                "≈ {} tokens · what the next {role} would be sent; nothing is run",
                                d.approx_tokens
                            )
                        ),
                        spacer(),
                        secondary_btn(tk, "Copy all", Some(r(RMsg::CopyPrompt)))
                    ]
                    .align_y(Alignment::Center),
                    block("Brief", &d.brief),
                    block("System prompt", &d.system_prompt),
                    block("Command", &d.command)
                ]
                .spacing(14)
                .padding(pad(0.0, 12.0, 0.0, 0.0)),
            )
            .height(Length::Fill)
            .into()
        }
        _ => super::ledger_view::status_line(tk, app.r.status(&k), "the prompt")
            .unwrap_or_else(|| small(tk, "").into()),
    };
    let panel = container(column![head, hairline(tk), body].spacing(12))
        .padding(18)
        .width(Length::Fixed(760.0))
        .height(Length::Fill)
        .style(theme::floating(tk));
    Some(
        container(row![
            iced::widget::mouse_area(
                container(Space::new())
                    .width(Length::Fill)
                    .height(Length::Fill)
            )
            .on_press(r(RMsg::Drawer(None))),
            panel
        ])
        .width(Length::Fill)
        .height(Length::Fill)
        .padding(pad(52.0, 0.0, 0.0, 0.0))
        .style(theme::bg(tk.scrim))
        .into(),
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn event_lines_are_short() {
        let l = super::event_line(
            &serde_json::json!({"exp": "e0004", "holdout": 0.84, "none": null, "idea": "x".repeat(200)}),
        );
        assert!(l.starts_with("exp=e0004  holdout=0.84  idea=xxx"));
        assert!(!l.contains("none"));
        assert!(l.len() < 120);
    }
}
