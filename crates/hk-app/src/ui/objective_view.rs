//! The Objective pane for exact-objective competitions (docs/quantum-integration.md): the
//! per-task bank and champions (geomean computed on read by the service), each artifact's
//! source, licence and attribution, and the assemble / probe / ingest / drift-check / reverify
//! buttons with their live op progress.

use super::*;
use crate::data::{Got, Key, RMsg};
use crate::fmt;
use hk_proto::methods as m;
use iced::widget::{column, text_input};
use iced::Alignment;

fn r(x: RMsg) -> Msg {
    Msg::R(x)
}

/// Running and recent objective ops for `slug`, newest first.
pub fn ops<'a>(app: &'a App, slug: &str) -> Vec<&'a hk_proto::OpInfo> {
    let mut v: Vec<&hk_proto::OpInfo> = app
        .vm
        .ops
        .values()
        .filter(|o| o.method.starts_with("objective.") && o.slug.as_deref() == Some(slug))
        .collect();
    v.sort_by(|a, b| b.started.cmp(&a.started));
    v
}

pub fn pane(app: &App) -> El<'_> {
    let tk = &app.tk;
    let Some(slug) = crate::data::pane_slug(app) else {
        return small(tk, "Pick a competition.").into();
    };
    let comp = app.vm.comp(&slug);
    if comp.map(|c| c.scorer != "exact_objective").unwrap_or(false) {
        return column![txt(tk, "Not an exact-objective competition").size(tk.size), small(tk, format!("{slug} is scored on a holdout. The per-task bank, assembly and probes apply to exact-objective competitions such as Quantum."))].spacing(8).into();
    }
    let can = app.vm.can_dispatch();
    let prec = app.settings.data.score_precision.as_str();
    let mut col = column![].spacing(14);
    // Status: the goal block and what is in flight.
    let sk = Key::ObjStatus(slug.clone());
    match app.r.got.get(&sk) {
        Some(Got::ObjStatus(st)) => {
            if !st.in_flight.is_empty() {
                let mut f = column![label(tk, "In flight")].spacing(3);
                for x in &st.in_flight {
                    let g = |k: &str| x.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
                    f = f.push(
                        small(tk, format!("{} · {} · {}", g("exp"), g("task"), g("stage")))
                            .color(tk.text),
                    );
                }
                col = col.push(f);
            }
        }
        _ => {
            if let Some(l) =
                super::ledger_view::status_line(tk, app.r.status(&sk), "the objective status")
            {
                col = col.push(l);
            }
        }
    }
    // The bank.
    let bk = Key::ObjBank(slug.clone());
    match app.r.got.get(&bk) {
        Some(Got::ObjBank(b)) => {
            col = col.push(
                row![
                    label(tk, "Overall (geomean of the per-task champions)"),
                    num(tk, fmt::score(b.overall, prec)).size(tk.section),
                    spacer(),
                    icon_btn(
                        tk,
                        crate::icons::Icon::Refresh,
                        "Reload the bank".into(),
                        Some(r(RMsg::Refresh(bk.clone()))),
                        false
                    )
                ]
                .spacing(10)
                .align_y(Alignment::Center),
            );
            let mut tasks: Vec<&str> = b.rows.iter().map(|x| x.task.as_str()).collect();
            tasks.dedup();
            let mut seen = std::collections::BTreeSet::new();
            for task in tasks.into_iter().filter(|t| seen.insert(*t)) {
                let rows: Vec<&hk_proto::BankRow> =
                    b.rows.iter().filter(|x| x.task == task).collect();
                let champ = rows.iter().find(|x| x.champion);
                let mut tc = column![row![
                    txt(tk, task.to_string()).font(iced::Font {
                        weight: iced::font::Weight::Semibold,
                        ..tk.ui
                    }),
                    small(
                        tk,
                        champ
                            .map(|c| format!(
                                "champion: cost {} · ratio {} · {}/{} salts",
                                fmt::score(c.cost_score, prec),
                                c.ratio
                                    .map(|x| fmt::score(x, prec))
                                    .unwrap_or_else(|| "—".into()),
                                c.salts_passed,
                                c.salts_total
                            ))
                            .unwrap_or_else(|| "no champion yet".into())
                    )
                    .color(tk.text),
                    spacer(),
                    secondary_btn(
                        tk,
                        "Reverify",
                        can.then(|| r(RMsg::ObjOp(m::OBJECTIVE_REVERIFY, Some(task.to_string()))))
                    ),
                    secondary_btn(
                        tk,
                        "Probe",
                        can.then(|| r(RMsg::ObjOp(m::OBJECTIVE_PROBE, Some(task.to_string()))))
                    ),
                ]
                .spacing(10)
                .align_y(Alignment::Center)]
                .spacing(4);
                tc = tc.push(
                    row![
                        label(tk, "").width(14),
                        label(tk, "SHA").width(84),
                        label(tk, "Cost").width(80).align_x(iced::alignment::Horizontal::Right),
                        label(tk, "Worst salt").width(84).align_x(iced::alignment::Horizontal::Right),
                        label(tk, "Salts").width(56).align_x(iced::alignment::Horizontal::Right),
                        label(tk, "Status").width(84),
                        label(tk, "Source · licence")
                    ]
                    .spacing(8),
                );
                for x in rows.iter().take(40) {

                    let lic_ok = matches!(
                        x.licence.to_lowercase().as_str(),
                        "apache-2.0" | "apache 2.0" | "apache2" | "mit" | "own" | "cc0" | ""
                    );
                    tc = tc.push(hairline(tk));
                    tc = tc.push(
                        row![
                            container(if x.champion { tip(tk, icon_c(Icon::Crown, 12.0, tk.muted), "Champion for this task".into(), iced::widget::tooltip::Position::Right) } else { Space::new().into() }).width(14),
                            tip(
                                tk,
                                button(
                                    mono(tk, crate::fmt::mid_hash(&x.sha256))
                                        .size(tk.label)
                                )
                                .padding(0)
                                .style(theme::ghost(tk, false))
                                .on_press(Msg::Copy(x.sha256.clone())),
                                format!("{} · click to copy", x.sha256),
                                iced::widget::tooltip::Position::Bottom
                            ),
                            num(tk, fmt::score(x.cost_score, prec))
                                .size(tk.small)
                                .width(80)
                                .align_x(iced::alignment::Horizontal::Right),
                            num(
                                tk,
                                x.cost_audit_worst
                                    .map(|c| fmt::score(c, prec))
                                    .unwrap_or_else(|| "—".into())
                            )
                            .size(tk.small)
                            .width(84)
                            .align_x(iced::alignment::Horizontal::Right),
                            num(tk, format!("{}/{}", x.salts_passed, x.salts_total))
                                .size(tk.small)
                                .color(if x.salts_passed < x.salts_total {
                                    tk.warn
                                } else {
                                    tk.text
                                })
                                .width(56)
                                .align_x(iced::alignment::Horizontal::Right),
                            small(tk, crate::fmt::cap(&x.status)).width(84),
                            if lic_ok { Space::new().width(0).into() } else { El::from(tip(tk, icon_c(Icon::CircleAlert, 14.0, tk.red), "Not usable: the licence forbids commercial use or is unknown".into(), iced::widget::tooltip::Position::Left)) },
                            small(
                                tk,
                                format!(
                                    "{} · {}",
                                    x.source,
                                    if x.licence.is_empty() {
                                        "own work"
                                    } else {
                                        &x.licence
                                    }
                                )
                            )
                            .color(if lic_ok {
                                tk.text
                            } else {
                                tk.red
                            }),
                        ]
                        .spacing(8)
                        .align_y(Alignment::Center),
                    );
                }
                col = col.push(container(tc).padding([8, 0]));
            }
            if b.rows.is_empty() {
                col = col.push(small(
                    tk,
                    "The bank is empty: ingest public artifacts or run an experiment.",
                ));
            }
            let credits: Vec<String> = b
                .rows
                .iter()
                .filter(|x| !x.source.starts_with('e') && x.status != "void")
                .map(|x| format!("{} ({})", x.source, x.licence))
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect();
            if !credits.is_empty() {
                col = col.push(
                    column![
                        label(tk, "Attribution (for the writeup)"),
                        small(tk, credits.join(" · ")).color(tk.text),
                        secondary_btn(tk, "Copy credits", Some(Msg::Copy(credits.join("\n"))))
                    ]
                    .spacing(4),
                );
            }
        }
        _ => {
            if let Some(l) = super::ledger_view::status_line(tk, app.r.status(&bk), "the bank") {
                col = col.push(l);
            }
        }
    }
    // Actions with live progress.
    let refs = text_input(
        "public notebook refs (owner/slug, comma separated; empty: the top ones)",
        &app.r.obj_refs,
    )
    .on_input(|v| r(RMsg::ObjRefs(v)))
    .font(tk.ui)
    .size(tk.size)
    .padding([5, 10])
    .style(theme::input(tk));
    col = col.push(
        column![
            label(tk, "Operations"),
            row![
                primary_btn(
                    tk,
                    "Assemble zip",
                    can.then(|| r(RMsg::ObjOp(m::OBJECTIVE_ASSEMBLE, None)))
                ),
                secondary_btn(
                    tk,
                    "Drift check",
                    can.then(|| r(RMsg::ObjOp(m::OBJECTIVE_DRIFT_CHECK, None)))
                ),
                secondary_btn(
                    tk,
                    "Reverify all",
                    can.then(|| r(RMsg::ObjOp(m::OBJECTIVE_REVERIFY, None)))
                ),
            ]
            .spacing(8),
            row![
                refs,
                secondary_btn(
                    tk,
                    "Ingest",
                    can.then(|| r(RMsg::ObjOp(m::OBJECTIVE_INGEST, None)))
                ),
                tip(
                    tk,
                    secondary_btn(
                        tk,
                        "Collect",
                        can.then(|| r(RMsg::ObjOp(m::OBJECTIVE_INGEST_COLLECT, None)))
                    ),
                    "Collect the ingest kernels that finished on Kaggle".into(),
                    iced::widget::tooltip::Position::Top
                ),
                tip(
                    tk,
                    secondary_btn(
                        tk,
                        "Mirror data",
                        can.then(|| r(RMsg::ObjOp(m::OBJECTIVE_MIRROR, None)))
                    ),
                    "Download the competition data again and check it for drift (reads only)".into(),
                    iced::widget::tooltip::Position::Top
                ),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        ]
        .spacing(8),
    );
    if !can {
        col = col.push(small(
            tk,
            format!(
                "Operations start Kaggle and verification work: {}.",
                app.ro_reason()
            ),
        ));
    }
    for o in ops(app, &slug).into_iter().take(8) {
        let st = match o.state {
            hk_proto::OpState::Running => ("Running", tk.accent),
            hk_proto::OpState::Done => ("Done", tk.good),
            hk_proto::OpState::Failed => ("Failed", tk.red),
            hk_proto::OpState::Cancelled => ("Cancelled", tk.muted),
        };
        let mut oc = column![row![
            text(st.0).font(tk.ui).size(tk.small).color(st.1).width(72),
            small(
                tk,
                o.method.trim_start_matches("objective.").replace('_', " ")
            )
            .color(tk.text),
            spacer(),
            small(tk, fmt::ago(&o.started, app.now))
        ]
        .spacing(8)
        .align_y(Alignment::Center)]
        .spacing(2);
        for line in o
            .progress
            .iter()
            .rev()
            .take(if o.state == hk_proto::OpState::Running {
                4
            } else {
                1
            })
            .rev()
        {
            oc = oc.push(
                text(line.clone())
                    .font(tk.mono)
                    .size(tk.label)
                    .color(tk.muted),
            );
        }
        if let Some(e) = &o.error {
            oc = oc.push(small(tk, e.clone()).color(tk.red));
        }
        col = col.push(hairline(tk));
        col = col.push(container(oc).padding([8, 0]));
    }
    col.into()
}
