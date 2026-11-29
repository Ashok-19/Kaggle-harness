//! The kickoff screen (docs/serve-kickoff.md B): the URL and goals composer, onboarding progress
//! with evidence, the not-entered card (Open rules + Recheck; the app never accepts terms),
//! interview round cards (recommended option preselected, Enter sends, G = enough, go, notes),
//! and the approval form (badges, the must-confirm ticks the service asks for, editable plan,
//! directions and seed ideas; Ctrl+Enter sends `kickoff.approve` with the edited draft and the
//! ticked keys, and the service refuses it unless every must-confirm key is ticked).

use super::kickoff_model::{self as km, Approval, KVm, Pick, Progress, Stage};
use super::widgets::{alert, card, radio_row, seg, tag_badge, tag_word, tick, title};
use crate::icons::Icon;
use super::{k, DKey, Got, KMsg};
use crate::app::{App, Msg, OnOk, Route, Tone};
use crate::theme;
use crate::ui::*;
use hk_proto::methods as m;
use iced::widget::{column, container, row, text, text_editor, text_input, Space};
use iced::{Alignment, Length, Task};
use serde_json::json;

/// The kickoff on screen, if any (the kickoff route, or a competition that is still in kickoff).
pub fn on_screen(app: &App) -> Option<String> {
    match &app.route {
        Route::Kickoff => app.sx.kick.sel.clone(),
        Route::Comp(s) if in_kickoff(app, s) => Some(s.clone()),
        _ => None,
    }
}

/// A competition still in kickoff (draft not approved).
pub fn in_kickoff(app: &App, slug: &str) -> bool {
    app.vm.comp(slug).is_some_and(|c| c.kickoff_stage.as_deref().is_some_and(|s| s != "approved") && !c.approved)
}

/// Every kickoff in progress (`kickoff.list`, also those without a comp.json yet), plus the
/// one on screen (it may have just been approved or rejected).
pub fn kickoffs(app: &App) -> Vec<(String, Option<KVm>)> {
    let mut v: Vec<String> = app.vm.kickoffs.iter().map(|k| k.slug.clone()).collect();
    if let Some(s) = &app.sx.kick.sel {
        if !v.contains(s) {
            v.push(s.clone());
        }
    }
    v.into_iter().map(|s| { let kv = app.sx.store.kickoff(&s).map(KVm::from_view); (s, kv) }).collect()
}

fn persist(app: &mut App, key: &str, v: String) {
    if v.is_empty() {
        app.layout.drafts.remove(key);
    } else {
        app.layout.drafts.insert(key.into(), v);
    }
    app.save_layout();
}

fn kvm(app: &App, slug: &str) -> Option<KVm> {
    app.sx.store.kickoff(slug).map(KVm::from_view)
}

fn approval<'a>(app: &'a mut App, slug: &str) -> &'a mut Approval {
    app.sx.kick.approval.entry(slug.to_string()).or_default()
}

pub fn update(app: &mut App, msg: KMsg) -> Task<Msg> {
    match msg {
        KMsg::Url(v) => {
            app.sx.kick.url = v.clone();
            persist(app, "kickoff.url", v);
        }
        KMsg::Slug(v) => {
            let v: String = v.to_lowercase().chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').collect();
            app.sx.kick.slug = v.clone();
            persist(app, "kickoff.slug", v);
        }
        KMsg::Goals(a) => {
            let edit = a.is_edit();
            app.sx.kick.goals.perform(a);
            if edit {
                let t = app.sx.kick.goals.text();
                persist(app, "kickoff.goals", t.trim_end().to_string());
            }
        }
        KMsg::Start => {
            let url = app.sx.kick.url.trim().to_string();
            if url.is_empty() || app.sx.kick.busy.is_some() {
                return Task::none();
            }
            let mut p = json!({"comp": url, "text": app.sx.kick.goals.text().trim()});
            if !app.sx.kick.slug.trim().is_empty() {
                p["slug"] = json!(app.sx.kick.slug.trim());
            }
            app.sx.kick.busy = Some("starting".into());
            app.call(m::KICKOFF_START, p, "Start kickoff", OnOk::Screen(Got::KickStarted));
        }
        KMsg::Select(s) => {
            app.sx.kick.sel = s.clone();
            persist(app, "kickoff.sel", s.unwrap_or_default());
            if app.route != Route::Kickoff {
                app.go(Route::Kickoff, true);
            }
        }
        KMsg::OpenRules(url) => {
            crate::service::xdg_open(&url);
            app.toast("Join and accept the rules on Kaggle, then press Recheck", Tone::Info);
        }
        KMsg::Recheck(slug) => {
            // kickoff.start on an existing kickoff resumes it: onboarding re-checks the entry.
            let Some(kv) = kvm(app, &slug) else { return Task::none() };
            app.sx.kick.busy = Some("rechecking".into());
            app.call(m::KICKOFF_START, json!({"comp": kv.competition, "slug": slug, "text": kv.user_text}), "Recheck entry", OnOk::Screen(Got::KickState(slug)));
        }
        KMsg::Pick(slug, q, key) => {
            app.sx.kick.answers.entry(slug).or_default().picks.insert(q, Pick::Key(key));
        }
        KMsg::Own(slug, q, t) => {
            app.sx.kick.answers.entry(slug).or_default().picks.insert(q, Pick::Own(t));
        }
        KMsg::Note(slug, q, t) => {
            app.sx.kick.answers.entry(slug).or_default().notes.insert(q, t);
        }
        KMsg::ToggleNote(slug, q) => {
            let a = app.sx.kick.answers.entry(slug).or_default();
            if !a.open_notes.remove(&q) {
                a.open_notes.insert(q);
            }
        }
        KMsg::Send(slug, accept_all, go) => {
            let Some(kv) = kvm(app, &slug) else { return Task::none() };
            if app.sx.kick.busy.is_some() || kv.running {
                return Task::none();
            }
            if kv.stage != Stage::Interview {
                return Task::none();
            }
            let a = app.sx.kick.answers.entry(slug.clone()).or_default();
            a.sync(kv.round, &kv.questions);
            let p = if kv.questions.is_empty() { json!({"slug": slug, "go": true}) } else { a.params(&slug, &kv.questions, &kv.rev, accept_all, go) };
            app.sx.kick.busy = Some(if go { "go".into() } else { "answering".into() });
            let label = if go { "Enough, go" } else { "Send answers" };
            app.call(m::KICKOFF_ANSWER, p, label, OnOk::Screen(Got::KickState(slug)));
        }
        KMsg::Field(slug, key, v) => approval(app, &slug).set_field(&key, v),
        KMsg::Tick(slug, key) => {
            let a = approval(app, &slug);
            if !a.ticked.remove(&key) {
                a.ticked.insert(key);
            }
        }
        KMsg::TickAll(slug) => {
            let a = approval(app, &slug);
            let keys: Vec<String> = a.form.must_keys().into_iter().map(String::from).collect();
            a.ticked.extend(keys);
        }
        KMsg::Plan(slug, f, v) => {
            let p = &mut approval(app, &slug).form.plan;
            match f {
                "bet" => p.bet = v,
                "family" => p.champion_family = v,
                "kill" => p.kill_criterion = v,
                "review" => p.review_at = v,
                _ => p.phase = v,
            }
        }
        KMsg::DirText(slug, i, v) => {
            if let Some(d) = approval(app, &slug).form.directions.get_mut(i) {
                d.text = v;
            }
        }
        KMsg::DirClass(slug, i, c) => {
            if let Some(d) = approval(app, &slug).form.directions.get_mut(i) {
                if d.class != c {
                    d.class = c.into();
                    // Compiled settings belong to the old class: the service compiles again.
                    d.compiled = serde_json::Value::Null;
                    d.enforcement.clear();
                }
            }
        }
        KMsg::DirAdd(slug) => approval(app, &slug).form.directions.push(km::DirForm { class: "preference".into(), ..Default::default() }),
        KMsg::DirRm(slug, i) => {
            let f = &mut approval(app, &slug).form;
            if i < f.directions.len() {
                f.directions.remove(i);
            }
        }
        KMsg::Seed(slug, i, f, v) => {
            if let Some(s) = approval(app, &slug).form.seeds.get_mut(i) {
                match f {
                    "text" => s.text = v,
                    "family" => s.family = v,
                    "priority" => s.priority = v.chars().filter(|c| c.is_ascii_digit()).take(1).collect(),
                    "mechanism" => s.mechanism = v,
                    _ => s.test = v,
                }
            }
        }
        KMsg::SeedAdd(slug) => {
            let f = &mut approval(app, &slug).form;
            if f.seeds.len() < 5 {
                f.seeds.push(km::SeedForm { priority: "3".into(), ..Default::default() });
            }
        }
        KMsg::SeedRm(slug, i) => {
            let f = &mut approval(app, &slug).form;
            if i < f.seeds.len() {
                f.seeds.remove(i);
            }
        }
        KMsg::Save(slug) => {
            let Some(kv) = kvm(app, &slug) else { return Task::none() };
            let draft = approval(app, &slug).form.to_draft();
            app.sx.kick.busy = Some("saving".into());
            app.call(m::KICKOFF_EDIT, json!({"slug": slug, "draft": draft, "expect_rev": kv.rev}), "Save the draft", OnOk::Screen(Got::KickEdited(slug)));
        }
        KMsg::Reset(slug) => approval(app, &slug).reset(),
        KMsg::Approve(slug) => {
            let Some(kv) = kvm(app, &slug) else { return Task::none() };
            let a = approval(app, &slug);
            let why = a.approve_blockers(&kv.blockers);
            if !why.is_empty() {
                app.toast(format!("Not yet: {}", why.join("; ")), Tone::Info);
                return Task::none();
            }
            if kv.gate.is_none() {
                app.toast("This draft has no kickoff gate yet (still drafting?)", Tone::Info);
                return Task::none();
            }
            // One call: the edits (if any), then approval. The service refuses it unless every
            // must-confirm key is in `confirmed`.
            let mut p = json!({"slug": slug, "confirmed": a.confirmed(), "expect_rev": kv.rev});
            if a.dirty() {
                p["draft"] = serde_json::to_value(a.form.to_draft()).unwrap_or_default();
            }
            app.sx.kick.busy = Some("approving".into());
            app.call(m::KICKOFF_APPROVE, p, "Approve the kickoff", OnOk::Screen(Got::KickApproved(slug)));
        }
        KMsg::Reject(slug) => {
            // kickoff.cancel rejects the kickoff gate, records "via app" and ends the kickoff.
            let Some(kv) = kvm(app, &slug) else { return Task::none() };
            app.sx.kick.busy = Some("rejecting".into());
            app.call(m::KICKOFF_CANCEL, json!({"slug": slug, "expect_rev": kv.rev}), "Reject the kickoff", OnOk::Screen(Got::KickState(slug)));
        }
        KMsg::ToggleScreen => app.sx.kick.show_screen = !app.sx.kick.show_screen,
        KMsg::Forget(slug) => {
            // The kickoff stays on the service (kickoff.list shows it while in progress).
            if app.sx.kick.sel.as_deref() == Some(&slug) {
                app.sx.kick.sel = None;
                app.layout.drafts.remove("kickoff.sel");
            }
            app.save_layout();
        }
    }
    Task::none()
}

// ---------- views ----------

fn page<'a>(app: &App, head: El<'a>, body: El<'a>) -> El<'a> {
    // The approval form's contract table needs more room than the 760 page column.
    let w = if app.sx.kick.sel.is_some() { 1040.0 } else { theme::space::COLUMN };
    scroll(&app.tk, container(column![head, body].spacing(24).max_width(w)).padding(pad(32.0, 24.0, 48.0, 24.0)).center_x(Length::Fill)).height(Length::Fill).into()
}

/// The kickoff route: tabs of kickoffs in progress, then the selected one or the composer.
pub fn view(app: &App) -> El<'_> {
    let tk = &app.tk;
    let list = kickoffs(app);
    // Kickoffs in progress: a dropdown, not tabs (it never overflows).
    const NEW: &str = "New kickoff";
    let mut options = vec![NEW.to_string()];
    let mut by_label: Vec<(String, String)> = vec![];
    for (s, kv) in &list {
        let stage = kv.as_ref().map(|k| match k.stage {
            Stage::Interview => format!("interview {}/{}", k.round.max(1), k.max_rounds),
            st => st.label().to_string(),
        });
        let waits = kv.as_ref().map(|k| k.waits_on_user()).unwrap_or_else(|| km::waits(&app.vm.kickoffs, s));
        let mut l = s.clone();
        if let Some(st) = stage {
            l = format!("{l} · {}", crate::fmt::cap(&st));
        }
        if waits {
            l.push_str(" · needs you");
        }
        options.push(l.clone());
        by_label.push((l, s.clone()));
    }
    let selected = match &app.sx.kick.sel {
        None => NEW.to_string(),
        Some(s) => by_label.iter().find(|(_, x)| x == s).map(|(l, _)| l.clone()).unwrap_or_else(|| s.clone()),
    };
    let pick = dropdown(tk, options, Some(selected), NEW, 320, move |l| k(KMsg::Select(by_label.iter().find(|(x, _)| *x == l).map(|(_, s)| s.clone()))));
    let head = column![heading(tk, "New competition"), small(tk, "A Kaggle URL plus your goals: onboarding with evidence, a short interview, then an approval form."), vgap(8.0), if list.is_empty() { Space::new().into() } else { pick }].spacing(4);
    let body = match &app.sx.kick.sel {
        None => composer(app),
        Some(s) => flow(app, s),
    };
    page(app, head.into(), body)
}

fn composer(app: &App) -> El<'_> {
    let tk = &app.tk;
    let ku = &app.sx.kick;
    let can = app.vm.can_dispatch();
    let why: Option<String> = if app.vm.conn != crate::model::Conn::Connected {
        Some("Not connected to the service.".into())
    } else if app.vm.service.mock {
        Some("The mock server is read-only: kickoff needs the real service.".into())
    } else if app.vm.service.held {
        Some("The service was started paused: kickoff dispatches Claude and Kaggle work.".into())
    } else {
        None
    };
    let url = text_input("https://www.kaggle.com/competitions/…  or a slug like playground-series-s5e3", &ku.url).on_input(|v| k(KMsg::Url(v))).on_submit(k(KMsg::Start)).font(tk.ui).size(tk.size).padding([10, 12]).style(theme::input(tk));
    let slug = text_input("Workspace slug (optional)", &ku.slug).on_input(|v| k(KMsg::Slug(v))).font(tk.ui).size(tk.size).padding([8, 12]).width(260).style(theme::input(tk));
    let goals = text_editor(&ku.goals)
        .placeholder("Your goals and directions, in your words. One per line, e.g.\nAim for the top 10%.\nNo external data.\nTry TabPFN early.\nGPU: at most 6 hours a week.")
        .on_action(|a| k(KMsg::Goals(a)))
        .font(tk.ui)
        .size(tk.size)
        .height(180)
        .padding(12)
        .style(super::widgets::editor_style(tk));
    let start_ok = can && !ku.url.trim().is_empty() && ku.busy.is_none();
    let mut foot = row![primary_btn(tk, if ku.busy.is_some() { "Starting…" } else { "Start kickoff" }, start_ok.then(|| k(KMsg::Start)))].spacing(12).align_y(Alignment::Center);
    if let Some(w) = &why {
        foot = foot.push(small(tk, w.clone()));
    } else {
        foot = foot.push(small(tk, "Onboarding takes 3–6 minutes; nothing is entered or accepted for you."));
    }
    let body = column![
        label(tk, "Competition"),
        url,
        row![slug, small(tk, "Defaults to the competition's name.")].spacing(12).align_y(Alignment::Center),
        vgap(4.0),
        label(tk, "Goals and directions"),
        goals,
        small(tk, "Each line becomes a direction, kept verbatim. The harness classifies it (constraint, avoid, idea, preference) and shows how it is enforced on the approval form. Drafts are kept until you start."),
        vgap(4.0),
        foot,
    ]
    .spacing(8);
    body.into()
}

/// One kickoff, by stage. Also shown inline in the competition view before approval.
pub fn flow<'a>(app: &'a App, slug: &'a str) -> El<'a> {
    let tk = &app.tk;
    let Some(kv) = kvm(app, slug) else {
        let mut col = column![super::read_line(app, &DKey::Kickoff(slug.into()), "the kickoff", "Loading the kickoff…")].spacing(10);
        if app.sx.store.error(&DKey::Kickoff(slug.into())).is_some() {
            col = col.push(secondary_btn(tk, "Forget this kickoff", Some(k(KMsg::Forget(slug.into())))));
        }
        return col.into();
    };
    let mut progress = Progress::from_view(app.sx.store.kickoff(slug).map(|k| k.progress.as_slice()).unwrap_or(&[]));
    // Lines pushed since the read (it is read again after each one; these show meanwhile).
    let newest = progress.items.iter().map(|i| i.ts.clone()).max().unwrap_or_default();
    for pr in app.vm.kickoff_lines.get(slug).into_iter().flatten().filter(|pr| pr.ts > newest) {
        progress.push(pr);
    }
    let mut col = column![status_line(app, &kv)].spacing(16);
    if let Some(e) = &kv.error {
        col = col.push(alert(tk, tk.red, column![title(tk, "The last step failed"), small(tk, e.clone()).color(tk.text), row![secondary_btn(tk, "Retry", (app.vm.can_dispatch() && app.sx.kick.busy.is_none()).then(|| k(KMsg::Recheck(slug.into()))))]].spacing(8).into()));
    }
    match kv.stage {
        Stage::Onboarding | Stage::Unknown => col = col.push(progress_card(app, &kv, &progress, true)),
        Stage::NeedsEntry => {
            col = col.push(entry_card(app, &kv));
            col = col.push(progress_card(app, &kv, &progress, false));
        }
        Stage::Interview => {
            col = col.push(interview(app, &kv));
            col = col.push(progress_card(app, &kv, &progress, false));
        }
        Stage::Drafting => {
            col = col.push(card(tk, Some(title(tk, "Drafting").into()), small(tk, "Writing the contract, plan v1, the directions and up to 5 seed ideas from the facts and your answers…").into()));
        }
        Stage::Draft => col = col.push(approval_form(app, &kv)),
        Stage::Approved => {
            col = col.push(alert(tk, tk.good, column![title(tk, "Approved"), small(tk, "The directions and seed ideas are written and the loop starts (the first strategist run is skipped: plan v1 exists).").color(tk.text), row![primary_btn(tk, "Open the competition", Some(Msg::Nav(Route::Comp(slug.into()))))]].spacing(8).into()));
        }
        Stage::Rejected => {
            col = col.push(alert(tk, tk.muted, column![title(tk, "Rejected"), small(tk, "Nothing was started. Start again from the composer with other goals, or forget it here.").color(tk.text), row![secondary_btn(tk, "Forget this kickoff", Some(k(KMsg::Forget(slug.into()))))]].spacing(8).into()));
        }
    }
    col.into()
}

fn status_line<'a>(app: &'a App, kv: &KVm) -> El<'a> {
    let tk = &app.tk;
    let stages = [Stage::Onboarding, Stage::Interview, Stage::Draft, Stage::Approved];
    let idx = match kv.stage {
        Stage::Onboarding | Stage::NeedsEntry | Stage::Unknown => 0,
        Stage::Interview => 1,
        Stage::Drafting | Stage::Draft => 2,
        Stage::Approved | Stage::Rejected => 3,
    };
    let head = row![title(tk, kv.slug.clone()), meta(tk, format!("Kaggle: {}", kv.competition))].spacing(12).align_y(Alignment::Center);
    let mut r = row![].align_y(Alignment::Center);
    for (i, st) in stages.iter().enumerate() {
        let name = match st {
            Stage::Onboarding => "Onboarding",
            Stage::Interview => "Interview",
            Stage::Draft => "Approval",
            _ => "Loop",
        };
        let step: El<'_> = if i < idx {
            row![icon_c(Icon::Check, 14.0, tk.muted), meta(tk, name)].spacing(4).align_y(Alignment::Center).into()
        } else if i == idx {
            txt(tk, name).font(semibold(tk.ui)).size(tk.small).into()
        } else {
            row![icon_c(Icon::CircleDashed, 14.0, tk.faint), meta(tk, name).color(tk.faint)].spacing(4).align_y(Alignment::Center).into()
        };
        r = r.push(step);
    }
    if kv.running {
        r = r.push(spacer());
        r = r.push(row![crate::ui::spinner(app, 14.0, tk.accent), meta(tk, "Working")].spacing(4).align_y(Alignment::Center));
    }
    column![head, r.spacing(16)].spacing(8).into()
}

fn progress_card<'a>(app: &'a App, kv: &KVm, pr: &Progress, live: bool) -> El<'a> {
    let tk = &app.tk;
    let mut col = column![].spacing(6);
    for (lbl, items) in pr.checklist() {
        let done = !items.is_empty();
        let mark = if done { icon_c(Icon::Check, 14.0, tk.muted) } else { icon_c(Icon::CircleDashed, 14.0, tk.faint) };
        let mut line = row![container(mark).width(18), small(tk, lbl).color(tk.text).width(250)].spacing(8).align_y(Alignment::Start);
        let mut detail = column![].spacing(2);
        for it in items {
            let mut r = row![mono(tk, clipped(&it.value, 60)).size(tk.small)].spacing(8).align_y(Alignment::Center);
            if !it.tag.is_empty() {
                r = r.push(tag_word(tk, &it.tag));
            }
            detail = detail.push(r);
            if !it.evidence.is_empty() {
                detail = detail.push(small(tk, format!("Evidence: {}", it.evidence)).color(tk.faint));
            }
        }
        line = line.push(detail);
        col = col.push(line);
    }
    let known: Vec<&str> = km::CHECKLIST.iter().flat_map(|(_, ks)| ks.iter().copied()).collect();
    let extra: Vec<_> = pr.items.iter().filter(|it| !known.iter().any(|k| it.key.contains(k))).collect();
    if !extra.is_empty() {
        col = col.push(hairline(tk));
        for it in extra {
            col = col.push(row![small(tk, it.key.clone()).width(268), small(tk, clipped(&it.value, 110)).color(tk.text)].spacing(8));
        }
    }
    if let Some(u) = pr.unsupported() {
        col = col.push(alert(tk, tk.red, small(tk, u.value.clone()).color(tk.text).into()));
    }
    let head = row![title(tk, if live { "Onboarding" } else { "What onboarding found" }), small(tk, if live { "3 to 6 minutes, each item with its evidence" } else { "each item with its evidence" }), spacer(), small(tk, format!("{} of {} items", pr.checklist().iter().filter(|(_, v)| !v.is_empty()).count(), km::CHECKLIST.len()))].spacing(10).align_y(Alignment::Center);
    let _ = kv;
    card(tk, Some(head.into()), col.into())
}

fn clipped(s: &str, n: usize) -> String {
    super::clip(s, n)
}

fn entry_card<'a>(app: &'a App, kv: &KVm) -> El<'a> {
    let tk = &app.tk;
    let url = kv.rules_url();
    let busy = app.sx.kick.busy.is_some();
    let body = column![
        title(tk, format!("You have not joined {}", kv.competition)),
        small(tk, "Open the rules page, press Join Competition and accept the rules. The harness never accepts terms for you.").color(tk.text),
        row![primary_btn(tk, "Open rules", Some(k(KMsg::OpenRules(url.clone())))), secondary_btn(tk, if busy { "Rechecking…" } else { "Recheck" }, (app.vm.can_dispatch() && !busy && !kv.running).then(|| k(KMsg::Recheck(kv.slug.clone())))), small(tk, url)].spacing(10).align_y(Alignment::Center),
    ]
    .spacing(8);
    alert(tk, tk.warn, body.into())
}

fn interview<'a>(app: &'a App, kv: &KVm) -> El<'a> {
    let tk = &app.tk;
    let slug = kv.slug.clone();
    let busy = app.sx.kick.busy.is_some();
    if kv.questions.is_empty() || kv.running {
        let t = if kv.running { format!("The interviewer is preparing round {}…", kv.round + 1) } else { "No open questions.".to_string() };
        let mut col = column![row![crate::ui::spinner(app, 16.0, tk.accent), small(tk, t).color(tk.text)].spacing(8)].spacing(8);
        if !kv.running {
            col = col.push(row![secondary_btn(tk, "Enough, go to the draft", (!busy && app.vm.can_dispatch()).then(|| k(KMsg::Send(slug.clone(), false, true))))]);
        }
        return card(tk, Some(title(tk, format!("Interview · round {}/{}", kv.round, kv.max_rounds)).into()), col.into());
    }
    let empty = km::Answers::default();
    let ans = app.sx.kick.answers.get(&slug).unwrap_or(&empty);
    let mut col = column![].spacing(18);
    for (n, q) in kv.questions.iter().enumerate() {
        let pick = ans.pick(&q.id).cloned().unwrap_or(Pick::Key(q.recommended.clone()));
        let mut qc = column![row![num(tk, format!("{}.", n + 1)).color(tk.muted), txt(tk, q.text.clone()).size(tk.size), spacer(), meta(tk, crate::fmt::cap(&q.coverage))].spacing(8).align_y(Alignment::Center)].spacing(4);
        for o in &q.options {
            let sel = pick == Pick::Key(o.key.clone());
            qc = qc.push(radio_row(tk, sel, format!("{}  {}", o.key, o.label), o.key == q.recommended, k(KMsg::Pick(slug.clone(), q.id.clone(), o.key.clone()))));
        }
        let own = matches!(pick, Pick::Own(_));
        qc = qc.push(radio_row(tk, own, "Other, in your words".into(), false, k(KMsg::Own(slug.clone(), q.id.clone(), match &pick { Pick::Own(t) => t.clone(), _ => String::new() }))));
        if let Pick::Own(t) = &pick {
            let (s2, q2) = (slug.clone(), q.id.clone());
            qc = qc.push(container(text_input("Your answer", t).on_input(move |v| k(KMsg::Own(s2.clone(), q2.clone(), v))).font(tk.ui).size(tk.size).padding([7, 10]).style(theme::input(tk))).padding(pad(0.0, 0.0, 0.0, 34.0)));
        }
        let open = ans.open_notes.contains(&q.id) || ans.notes.get(&q.id).is_some_and(|n| !n.is_empty());
        if open {
            let (s2, q2) = (slug.clone(), q.id.clone());
            let note = ans.notes.get(&q.id).cloned().unwrap_or_default();
            qc = qc.push(container(text_input("A note for the interviewer (optional)", &note).on_input(move |v| k(KMsg::Note(s2.clone(), q2.clone(), v))).font(tk.ui).size(tk.size).padding([6, 10]).style(theme::input(tk))).padding(pad(0.0, 0.0, 0.0, 34.0)));
        } else {
            qc = qc.push(container(text_btn(tk, "Add a note", Some(k(KMsg::ToggleNote(slug.clone(), q.id.clone()))))).padding(pad(0.0, 0.0, 0.0, 30.0)));
        }
        col = col.push(qc);
    }
    let changed = ans.changed(&kv.questions);
    let can = app.vm.can_dispatch() && !busy;
    let foot = row![
        tip(tk, primary_btn(tk, if changed == 0 { "Accept all".to_string() } else { format!("Send answers · {changed} changed") }, can.then(|| k(KMsg::Send(slug.clone(), false, false)))), "Enter".into(), iced::widget::tooltip::Position::Top),
        tip(tk, secondary_btn(tk, "Enough, go to the draft", can.then(|| k(KMsg::Send(slug.clone(), false, true)))), "G".into(), iced::widget::tooltip::Position::Top),
        secondary_btn(tk, "Send the recommendations", (changed > 0 && can).then(|| k(KMsg::Send(slug.clone(), true, false)))),
        spacer(),
        small(tk, if !app.vm.can_dispatch() { "Read-only: answering needs the real service".to_string() } else if kv.answered == 0 { String::new() } else { format!("{} from earlier rounds", crate::ui::plural(kv.answered, "answer", "answers")) }),
    ]
    .spacing(10)
    .align_y(Alignment::Center);
    let mut cov = row![small(tk, "Coverage")].spacing(12).align_y(Alignment::Center);
    for (c, st) in &kv.coverage {
        let (i, col_c) = match st.as_str() {
            "resolved" => (Icon::Check, tk.muted),
            "n/a" => (Icon::Minus, tk.faint),
            _ => (Icon::CircleDashed, tk.faint),
        };
        cov = cov.push(row![icon_c(i, 14.0, col_c), meta(tk, coverage_label(c))].spacing(4).align_y(Alignment::Center));
    }
    let head = column![row![title(tk, format!("Interview · round {}/{}", kv.round.max(1), kv.max_rounds)), small(tk, format!("{} · the recommended option is preselected", crate::ui::plural(kv.questions.len(), "question", "questions")))].spacing(10).align_y(Alignment::Center), container(cov).clip(true)].spacing(6);
    card(tk, Some(head.into()), column![col, hairline(tk), foot].spacing(14).into())
}

/// Interview coverage items as words: "CV", "GPU budget", "No-gos".
pub fn coverage_label(c: &str) -> String {
    match c {
        "cv" => "CV".into(),
        "gpu_budget" => "GPU budget".into(),
        "no_gos" => "No-gos".into(),
        "autonomy_risk" => "Autonomy and risk".into(),
        "lb_probes" => "LB probes".into(),
        other => crate::fmt::cap(other)
            .split(' ')
            .map(|w| match w.to_ascii_lowercase().as_str() {
                "cv" | "gpu" | "lb" | "id" => w.to_ascii_uppercase(),
                _ => w.to_string(),
            })
            .collect::<Vec<_>>()
            .join(" "),
    }
}

fn approval_form<'a>(app: &'a App, kv: &KVm) -> El<'a> {
    let tk = &app.tk;
    let slug = kv.slug.clone();
    let empty = Approval::default();
    let a = app.sx.kick.approval.get(&slug).unwrap_or(&empty);
    let f = &a.form;
    let mut col = column![].spacing(16);
    if a.changed_elsewhere {
        col = col.push(alert(tk, tk.warn, row![small(tk, "The service sent a newer draft while you were editing. Your edits are kept.").color(tk.text), spacer(), secondary_btn(tk, "Take the new draft", Some(k(KMsg::Reset(slug.clone()))))].spacing(10).align_y(Alignment::Center).into()));
    }
    for b in &kv.blockers {
        col = col.push(alert(tk, tk.red, small(tk, format!("Blocked: {b}")).color(tk.text).into()));
    }
    for e in &a.plan_errors {
        col = col.push(alert(tk, tk.red, small(tk, format!("Plan v1: {e}")).color(tk.text).into()));
    }
    for w in &a.warnings {
        col = col.push(alert(tk, tk.warn, small(tk, w.clone()).color(tk.text).into()));
    }
    // Contract.
    let mut ct = column![row![label(tk, "Field").width(190), label(tk, "Value").width(Length::FillPortion(3)), label(tk, "Source").width(110), label(tk, "Evidence").width(Length::FillPortion(4)), label(tk, "Confirm").width(100)].spacing(10)].spacing(6);
    for c in &f.contract {
        ct = ct.push(hairline(tk));
        let (s2, k2) = (slug.clone(), c.key.clone());
        let input = text_input(if c.tag == km::Tag::Ask { "You say" } else { "" }, &c.value).on_input(move |v| k(KMsg::Field(s2.clone(), k2.clone(), v))).font(tk.mono).size(tk.mono_size).padding([5, 8]).style(theme::input(tk)).width(Length::FillPortion(3));
        let conf: El<'_> = if c.must { tick(tk, a.ticked.contains(&c.key), "Confirm".into(), Some(k(KMsg::Tick(slug.clone(), c.key.clone())))) } else { small(tk, "").into() };
        let name = mono(tk, c.key.clone()).width(190);
        ct = ct.push(row![name, input, container(tag_badge(tk, c.tag)).width(110), small(tk, clipped(&c.evidence, 160)).width(Length::FillPortion(4)), container(conf).width(100)].spacing(10).align_y(Alignment::Center));
    }
    let must = f.must_keys().len();
    let ticked = f.must_keys().iter().filter(|k| a.ticked.contains(**k)).count();
    let ch = row![title(tk, "Contract"), small(tk, "You confirm the fields with a checkbox"), spacer(), small(tk, format!("{ticked} of {must} confirmed")), secondary_btn(tk, "Confirm all", (ticked < must).then(|| k(KMsg::TickAll(slug.clone()))))].spacing(10).align_y(Alignment::Center);
    col = col.push(card(tk, Some(ch.into()), ct.into()));
    // Plan v1.
    let pf = |lbl: &'a str, field: &'static str, v: &str, mono: bool| -> El<'a> {
        let s2 = slug.clone();
        row![small(tk, lbl).width(150), text_input("", v).on_input(move |x| k(KMsg::Plan(s2.clone(), field, x))).font(if mono { tk.mono } else { tk.ui }).size(if mono { tk.mono_size } else { tk.size }).padding([6, 8]).style(theme::input(tk))].spacing(10).align_y(Alignment::Center).into()
    };
    let words = f.plan.bet.split_whitespace().count();
    let plan = column![
        pf("Bet", "bet", &f.plan.bet, false),
        row![gap(160.0), small(tk, format!("{words}/120 words")).color(if words > 120 { tk.red } else { tk.faint })].spacing(0),
        pf("Champion family", "family", &f.plan.champion_family, false),
        pf("Kill criterion", "kill", &f.plan.kill_criterion, false),
        pf("Review date", "review", &f.plan.review_at, true),
        pf("Phase", "phase", &f.plan.phase, true),
    ]
    .spacing(6);
    col = col.push(card(tk, Some(row![title(tk, "Plan v1"), small(tk, "Checked by code: a bet of at most 120 words, a kill criterion with metric, threshold and date, a review within 7 days")].spacing(10).align_y(Alignment::Center).into()), plan.into()));
    // Directions.
    let mut dc = column![].spacing(10);
    for (i, d) in f.directions.iter().enumerate() {
        let s2 = slug.clone();
        let classes: Vec<(String, bool, Msg)> = km::DIR_CLASSES.iter().map(|c| (crate::fmt::cap(c), d.class == *c, k(KMsg::DirClass(slug.clone(), i, c)))).collect();
        let enforced = if d.enforcement.is_empty() { super::ideas_model::class_meaning(&d.class).to_string() } else { d.enforcement.clone() };
        dc = dc.push(column![
            row![num(tk, format!("D{}", i + 1)).color(tk.muted).width(34), text_input("Your words", &d.text).on_input(move |v| k(KMsg::DirText(s2.clone(), i, v))).font(tk.ui).size(tk.size).padding([6, 8]).style(theme::input(tk)), seg(tk, classes), icon_btn(tk, crate::icons::Icon::X, "Remove this direction".into(), Some(k(KMsg::DirRm(slug.clone(), i))), false)].spacing(8).align_y(Alignment::Center),
            row![gap(42.0), small(tk, format!("Enforced as: {enforced}"))].spacing(0),
        ]
        .spacing(2));
    }
    dc = dc.push(row![secondary_btn(tk, "Add direction", (f.directions.len() < 12).then(|| k(KMsg::DirAdd(slug.clone())))), small(tk, format!("{} of 12 · your words stay verbatim; agents never edit them", f.directions.len()))].spacing(10).align_y(Alignment::Center));
    col = col.push(card(tk, Some(row![title(tk, "Directions"), small(tk, "The class decides how each is enforced")].spacing(10).align_y(Alignment::Center).into()), dc.into()));
    // Seed ideas.
    let mut sc = column![].spacing(12);
    for (i, s) in f.seeds.iter().enumerate() {
        let inp = |ph: &'static str, v: &str, field: &'static str, w: Length| -> El<'a> {
            let s2 = slug.clone();
            text_input(ph, v).on_input(move |x| k(KMsg::Seed(s2.clone(), i, field, x))).font(tk.ui).size(tk.size).padding([6, 8]).style(theme::input(tk)).width(w).into()
        };
        sc = sc.push(column![
            row![num(tk, format!("{}.", i + 1)).color(tk.muted).width(24), inp("The idea", &s.text, "text", Length::Fill), inp("Family", &s.family, "family", Length::Fixed(140.0)), inp("P", &s.priority, "priority", Length::Fixed(44.0)), icon_btn(tk, crate::icons::Icon::X, "Remove this seed idea".into(), Some(k(KMsg::SeedRm(slug.clone(), i))), false)].spacing(8).align_y(Alignment::Center),
            row![gap(32.0), inp("Mechanism: why it should work", &s.mechanism, "mechanism", Length::Fill), inp("Pre-registered test", &s.test, "test", Length::Fill)].spacing(8),
        ]
        .spacing(4));
    }
    sc = sc.push(row![secondary_btn(tk, "Add seed idea", (f.seeds.len() < 5).then(|| k(KMsg::SeedAdd(slug.clone())))), small(tk, format!("{} of 5 · they pass the normal idea gate on approval", f.seeds.len()))].spacing(10).align_y(Alignment::Center));
    col = col.push(card(tk, Some(title(tk, "Seed ideas").into()), sc.into()));
    // Footer.
    let why = a.approve_blockers(&kv.blockers);
    let busy = app.sx.kick.busy.is_some();
    let can_w = app.vm.can_write() && !busy;
    let deciding = kv.gate.as_ref().is_some_and(|g| app.sx.deciding.contains(&(slug.clone(), g.clone())));
    let held = kv.gate.as_ref().and_then(|g| app.vm.gates.iter().find(|x| x.slug == slug && x.id == *g)).and_then(|g| g.pending.clone());
    let mut foot = row![
        secondary_btn(tk, "Reject", (can_w && !deciding).then(|| k(KMsg::Reject(slug.clone())))),
        secondary_btn(tk, "Reset edits", a.dirty().then(|| k(KMsg::Reset(slug.clone())))),
        secondary_btn(tk, "Save edits", (a.dirty() && can_w).then(|| k(KMsg::Save(slug.clone())))),
        spacer(),
    ]
    .spacing(10)
    .align_y(Alignment::Center);
    if let Some(pu) = held {
        let secs = crate::fmt::secs_until(&pu.until, app.now).unwrap_or(0).max(0);
        foot = foot.push(row![super::widgets::ring(tk, secs as f32 / 60.0, 18.0), small(tk, format!("Approved: applies in {secs} s")).color(tk.text2), tip(tk, secondary_btn(tk, "Undo", Some(Msg::Act("undo".into()))), "Undo · Ctrl+Z".into(), iced::widget::tooltip::Position::Top)].spacing(8).align_y(Alignment::Center));
    } else {
        foot = foot.push(tip(tk, primary_btn(tk, if deciding || busy { "Approving…".to_string() } else { "Approve".to_string() }, (why.is_empty() && can_w && !deciding).then(|| k(KMsg::Approve(slug.clone())))), "Approve · Ctrl+Enter".into(), iced::widget::tooltip::Position::Top));
    }
    let mut fc = column![foot].spacing(6);
    if !why.is_empty() {
        fc = fc.push(small(tk, format!("Before approving: {}", why.join(" · "))));
    } else if !app.vm.can_write() {
        fc = fc.push(small(tk, "Read-only: approving needs the real service"));
    } else {
        fc = fc.push(small(tk, "Approving saves your edits, writes the contract, your directions and the seed ideas, then starts the loop. The service checks every confirmed value first."));
    }
    fc = fc.push(row![text_btn(tk, if app.sx.kick.show_screen { "Hide the service's summary" } else { "Show the service's summary (as in `hk new`) ›" }, Some(k(KMsg::ToggleScreen)))]);
    if app.sx.kick.show_screen {
        if let Some(s) = &kv.screen {
            fc = fc.push(container(text(s.clone()).font(tk.mono).size(tk.mono_size).color(tk.text2)).padding(12).width(Length::Fill).style(theme::panel(tk.raised, iced::Color::TRANSPARENT, theme::radius::BTN)));
        }
    }
    col = col.push(column![hairline(tk), fc].spacing(12));
    col.into()
}
