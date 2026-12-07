//! Calls that change things or start work: service control, pause/resume, kickoff, ideas and
//! directions, the competition Actions menu (step, rerun, strategist, audit, reconcile, split,
//! submit, LB, frontier), objective, git, doctor, limits test, Slack test. Each mirrors its CLI
//! command (main.rs) and runs as a long op where the CLI blocks.

use super::{bad, check_rev, confirm_tier, conv, not_found, Api, ApiErr, R};
use crate::model::*;
use crate::paths::Ws;
use hk_proto::{self as p, kinds, methods as m, topics};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

fn wrap<T: serde::Serialize>(r: anyhow::Result<T>) -> anyhow::Result<Value> {
    r.and_then(|t| Ok(serde_json::to_value(t)?))
}

// ---------- service ----------

pub async fn doctor(api: &Arc<Api>, dp: p::DoctorParams) -> R<Value> {
    let a = api.clone();
    let home = api.home.clone();
    api.ops
        .start(api, m::DOCTOR_RUN, None, dp.long.wait, Box::pin(async move {
            let need_py = crate::serve::discover(&home, chrono::Utc::now())
                .iter()
                .filter(|(_, x)| **x == crate::serve::Activity::Active)
                .any(|(s, _)| crate::store::load_json::<Comp>(&home.join("comps").join(s).join("comp.json")).map(|c| c.scorer == ScorerType::ExactObjective).unwrap_or(false));
            let mut env = crate::doctor::DoctorEnv::real(home, need_py);
            env.repin = dp.repin;
            let checks = crate::doctor::run(&env).await;
            *a.sup.doctor.lock().unwrap() = checks.clone();
            let ok = !checks.iter().any(|c| c.level == crate::doctor::Lvl::Fail);
            wrap(Ok(p::DoctorResult { text: crate::doctor::render(&checks), checks: conv(&checks).unwrap_or_default(), ok }))
        }))
        .await
}

pub async fn drain(api: &Arc<Api>, dp: p::DrainParams) -> R<Value> {
    if dp.cancel {
        api.sup.undrain();
        return Ok(json!({"drained": false}));
    }
    Ok(api.sup.drain(Duration::from_secs(dp.grace_s.unwrap_or(600))).await)
}

pub fn hold(api: &Arc<Api>, _mu: p::Mutation) -> R<Value> {
    api.sup.set_hold(true);
    api.publish(topics::SERVICE, kinds::HOLD, None, json!({"held": true}));
    Ok(json!({"held": true}))
}

/// Leave hold ("Start" after "Start paused"): loops start for every active competition.
pub fn release(api: &Arc<Api>, mu: p::Mutation) -> R<Value> {
    if !api.sup.held() {
        return Ok(json!({"held": false}));
    }
    let active = api.sup.active_slugs();
    confirm_tier(&mu, (!active.is_empty()).then(|| (format!("Start dispatching? {} competition loop(s) start spending Claude usage and Kaggle quota: {}", active.len(), active.join(", ")), json!({"held": true}), json!({"held": false, "loops": active}))))?;
    api.sup.set_hold(false);
    // G26: kickoffs left mid-round while held resume now.
    for s in api.slugs() {
        if let Ok(ws) = api.ws(&s) {
            let _ = crate::kickoff::recover(&ws, true);
        }
    }
    api.publish(topics::SERVICE, kinds::RELEASE, None, json!({"held": false}));
    Ok(json!({"held": false}))
}

pub fn pause(api: &Arc<Api>, pp: p::PauseParams, paused: bool) -> R<p::PauseResult> {
    let slugs: Vec<String> = match (&pp.slug, pp.all) {
        (Some(s), false) => vec![s.clone()],
        (None, true) => api.slugs().into_iter().filter(|s| !api.meta.get(s).archived).collect(),
        _ => return Err(bad("give a slug or all: true")),
    };
    if !paused && pp.all {
        // Resume all asks first (it starts spending again everywhere), as in Slack.
        let want: Vec<String> = slugs.iter().filter(|s| api.ws(s).ok().and_then(|w| crate::context::load_state(&w).ok()).map(|st| st.paused).unwrap_or(false)).cloned().collect();
        confirm_tier(&pp.m, (!want.is_empty()).then(|| (format!("Resume every paused competition ({})? Each one starts spending Claude usage and Kaggle quota again.", want.join(", ")), json!({"paused": want}), json!({"paused": []}))))?;
    }
    let mut done = vec![];
    for s in &slugs {
        // All: only those that change. An auth pause stays an auth pause (it resumes by itself
        // after login), and the result lists exactly what an undo has to reverse.
        if pp.all && api.ws(s).ok().and_then(|w| crate::context::load_state(&w).ok()).is_some_and(|st| st.paused == paused) {
            continue;
        }
        let ws = if paused { api.ws(s)? } else { api.ws_mut(s)? };
        crate::ops::set_paused(&ws, paused).map_err(ApiErr::from)?;
        let _ = crate::ops::event(&ws, "pause_via", json!({"via": "app", "paused": paused}));
        api.publish(topics::COMP, kinds::COMP_CHANGED, Some(s), json!({"paused": paused}));
        done.push(s.clone());
    }
    api.sup.poke();
    Ok(p::PauseResult { ok: true, paused, slugs: done })
}

/// `comp.create`: `hk comp new` (holdout or exact_objective).
pub async fn comp_create(api: &Arc<Api>, cp: p::CompCreateParams) -> R<Value> {
    crate::paths::validate_slug(&cp.slug).map_err(|e| bad(format!("{e:#}")))?;
    let objective = match cp.scorer.as_str() {
        "holdout" => false,
        "exact_objective" | "exact-objective" => true,
        other => return Err(bad(format!("unsupported scorer {other} (holdout | exact_objective)"))),
    };
    if !objective && (cp.metric.is_none() || cp.direction.is_none() || cp.task.is_none() || cp.id_col.is_none() || cp.target_cols.is_empty()) {
        return Err(bad("the holdout scorer needs metric, direction, task, id_col and target_cols"));
    }
    if objective && cp.evaluator.is_none() {
        return Err(bad("exact_objective needs an evaluator (e.g. quantum)"));
    }
    // The CLI defaults, then the caller's fields.
    let mut v = json!({
        "slug": cp.slug, "competition": cp.competition, "metric": cp.metric.clone().unwrap_or_else(|| "geomean_ratio".into()),
        "direction": cp.direction.clone().unwrap_or_else(|| "max".into()), "scorer": if objective { "exact_objective" } else { "holdout" },
        "task": cp.task.clone().unwrap_or_else(|| "regression".into()), "id_col": cp.id_col.clone().unwrap_or_default(), "target_cols": cp.target_cols,
        "train_file": "train.csv", "test_file": "test.csv", "sample_submission": "sample_submission.csv", "holdout_frac": 0.2, "n_folds": 5, "seed": 42,
        "smoke_rows": 2000, "daily_submission_cap": 5, "target": "top-3 on the private leaderboard", "deadline": null, "out_of_scope": [],
        "approved": false, "workspace_cap_gb": 2.0,
    });
    for (k, x) in &cp.extra {
        if matches!(k.as_str(), "approved" | "objective" | "slug") {
            continue;
        }
        v[k] = x.clone();
    }
    let comp: Comp = serde_json::from_value(v).map_err(|e| bad(format!("invalid contract: {e}")))?;
    if api.home.join("comps").join(&cp.slug).join("comp.json").exists() {
        return Err(bad(format!("workspace '{}' already exists", cp.slug)));
    }
    let (evaluator, metric_kernel) = (cp.evaluator.clone(), cp.metric_kernel.clone());
    let a = api.clone();
    let slug = cp.slug.clone();
    api.ops
        .start(api, m::COMP_CREATE, Some(&slug), cp.wait, Box::pin(async move {
            let ws = crate::ops::comp_new(comp)?;
            let mut notes = vec![];
            if objective {
                let kg = crate::kjobs::Kaggle::new().ok();
                let ev = evaluator.unwrap_or_default();
                let default_metric = (ev == "quantum").then(|| "metric/google-quantum-ai-metric".to_string());
                let ob = crate::objective::Onboard { evaluator: ev, metric_kernel: metric_kernel.or(default_metric), mirror_from: None, no_mirror: false, build_lanes: None };
                notes = crate::objective::onboard(&ws, kg.as_ref(), &ob).await?;
            }
            a.sup.poke();
            Ok(json!({"slug": ws.slug, "notes": notes, "next": "approve the mission gate"}))
        }))
        .await
}

// ---------- kickoff (the flow lives in kickoff.rs) ----------

pub async fn kickoff(api: &Arc<Api>, method: &str, params: Value) -> R<Value> {
    let rpc = match method {
        m::KICKOFF_START => "kickoff.start",
        m::KICKOFF_ANSWER => "kickoff.answer",
        m::KICKOFF_EDIT => "kickoff.edit",
        m::KICKOFF_APPROVE => "kickoff.approve",
        m::KICKOFF_CANCEL => "kickoff.reject",
        other => return Err(bad(format!("not a kickoff method: {other}"))),
    };
    if method != m::KICKOFF_START {
        let slug = params.get("slug").and_then(|s| s.as_str()).ok_or_else(|| bad("missing 'slug'"))?.to_string();
        let mu: p::Mutation = serde_json::from_value(params.clone()).unwrap_or_default();
        if let Ok(cur) = super::views::kickoff_get(api, p::Slug { slug: slug.clone() }) {
            check_rev(&mu, &cur.rev)?;
        }
    }
    if method == m::KICKOFF_APPROVE {
        return kickoff_approve(api, params).await;
    }
    let gate_before = params.get("slug").and_then(|s| s.as_str()).and_then(|s| api.ws(s).ok()).and_then(|ws| crate::kickoff::load_state(&ws).ok().flatten().and_then(|k| k.gate.map(|g| (ws, g))));
    let v = crate::kickoff::rpc(rpc, params).await.map_err(ApiErr::from)?;
    if method == m::KICKOFF_CANCEL {
        if let Some((ws, g)) = gate_before {
            super::gates::record_via(&ws, &g, "via app", "rejected");
        }
    }
    api.sup.poke();
    let slug = v.get("slug").and_then(|s| s.as_str()).map(String::from);
    api.publish(topics::KICKOFF, "kickoff.state", slug.as_deref(), json!({"stage": v.get("stage"), "running": v.get("running")}));
    let mut v = v;
    if let (Some(s), Some(o)) = (slug, v.as_object_mut()) {
        let ws = Ws { root: api.home.join("comps").join(&s), slug: s };
        if let Ok(Some(st)) = crate::kickoff::load_state(&ws) {
            o.insert("rev".into(), json!(super::rev_value(&st)));
        }
    }
    Ok(v)
}

/// `kickoff.approve`: edits and checks first, then the kickoff gate is decided through the
/// held-gate path, so the approval waits out the undo window and `gate.undo` cancels it.
/// The answer is the kickoff view plus `undo_token`, `undo_until` and `deferred`.
async fn kickoff_approve(api: &Arc<Api>, params: Value) -> R<Value> {
    let slug = params.get("slug").and_then(|s| s.as_str()).ok_or_else(|| bad("missing 'slug'"))?.to_string();
    let gate = crate::kickoff::prepare_approve(&slug, &params).map_err(ApiErr::from)?;
    let via = params.get("via").and_then(|v| v.as_str()).map(String::from);
    let d = super::gates::decide(api, p::GateDecideParams { slug: slug.clone(), id: gate, via, m: p::Mutation::default() }, true).await?;
    let mut v = crate::kickoff::rpc("kickoff.state", json!({"slug": slug})).await.map_err(ApiErr::from)?;
    api.publish(topics::KICKOFF, "kickoff.state", Some(&slug), json!({"stage": v.get("stage"), "running": v.get("running"), "pending": d.deferred}));
    if let Some(o) = v.as_object_mut() {
        let ws = Ws { root: api.home.join("comps").join(&slug), slug: slug.clone() };
        if let Ok(Some(st)) = crate::kickoff::load_state(&ws) {
            o.insert("rev".into(), json!(super::rev_value(&st)));
        }
        o.insert("undo_token".into(), json!(d.undo_token));
        o.insert("undo_until".into(), json!(d.undo_until));
        o.insert("deferred".into(), json!(d.deferred));
        o.insert("gate".into(), serde_json::to_value(&d.gate).unwrap_or_default());
    }
    Ok(v)
}

// ---------- ideas ----------

pub fn idea_add(api: &Arc<Api>, ip: p::IdeaAddParams) -> R<p::IdeaAdded> {
    let ws = api.ws_mut(&ip.slug)?;
    let draft = IdeaDraft { text: ip.text.clone(), parent: ip.parent.clone(), priority: Some(ip.priority.unwrap_or(2)), ..Default::default() };
    let out = match crate::ideas::add(&ws, draft, IdeaSource::User).map_err(ApiErr::from)? {
        Ok(i) => {
            api.sup.wake(&ws.slug);
            p::IdeaAdded { added: Some(super::views::idea_view(&i)?), refused: None }
        }
        Err(r) => p::IdeaAdded { added: None, refused: Some(p::Refusal { reason: r.reason, evidence: r.evidence }) },
    };
    api.publish(topics::IDEA, kinds::IDEA_CHANGED, Some(&ws.slug), json!({"added": out.added.as_ref().map(|i| i.id.clone())}));
    Ok(out)
}

/// The caller holds `ideas::lock` from before this read until its append, so a dispatch that
/// starts the idea meanwhile is never undone by the edit.
fn idea_for_change(api: &Arc<Api>, slug: &str, id: &str, mu: &p::Mutation) -> R<(Ws, Idea)> {
    let ws = api.ws_mut(slug)?;
    let i = crate::ideas::get(&ws, id).map_err(ApiErr::from)?.ok_or_else(|| not_found(format!("{slug} has no idea {id}")))?;
    check_rev(mu, &super::rev_value(&i))?;
    if i.status != IdeaStatus::Queued {
        return Err(bad(format!("{id} is {:?}; only queued ideas can change", i.status).to_lowercase()));
    }
    Ok((ws, i))
}

pub fn idea_edit(api: &Arc<Api>, ep: p::IdeaEditParams) -> R<p::IdeaResult> {
    let l = crate::ideas::lock(&api.ws_mut(&ep.slug)?).map_err(ApiErr::from)?;
    let (ws, mut i) = idea_for_change(api, &ep.slug, &ep.id, &ep.m)?;
    if i.source != IdeaSource::User {
        return Err(bad(format!("{} is a {:?} idea; only your own ideas can be edited (withdraw it instead)", ep.id, i.source).to_lowercase()));
    }
    if let Some(t) = &ep.text {
        if t.trim().chars().count() < crate::ideas::MIN_TEXT_CHARS {
            return Err(bad(format!("an idea needs at least {} characters", crate::ideas::MIN_TEXT_CHARS)));
        }
        i.draft.text = t.trim().to_string();
    }
    if let Some(pr) = ep.priority {
        i.draft.priority = Some(pr.clamp(1, 5));
    }
    if let Some(par) = &ep.parent {
        i.draft.parent = (!par.is_empty()).then(|| par.clone());
    }
    crate::store::append_jsonl_held(&l, &crate::ideas::ideas_path(&ws), &i).map_err(ApiErr::from)?;
    let _ = crate::ops::event(&ws, "idea_edited", json!({"id": i.id, "via": "app"}));
    api.publish(topics::IDEA, kinds::IDEA_CHANGED, Some(&ws.slug), json!({"edited": i.id}));
    Ok(p::IdeaResult { idea: super::views::idea_view(&i)? })
}

pub fn idea_withdraw(api: &Arc<Api>, wp: p::IdeaWithdrawParams) -> R<p::IdeaResult> {
    let _l = crate::ideas::lock(&api.ws_mut(&wp.slug)?).map_err(ApiErr::from)?;
    let (ws, i) = idea_for_change(api, &wp.slug, &wp.id, &wp.m)?;
    let why = format!("withdrawn by the user (app){}", wp.reason.as_deref().map(|r| format!(": {r}")).unwrap_or_default());
    crate::ideas::set_status_held(&_l, &ws, &i.id, IdeaStatus::Rejected, None, Some(&why)).map_err(ApiErr::from)?;
    let _ = crate::ops::event(&ws, "idea_withdrawn", json!({"id": i.id, "via": "app"}));
    api.publish(topics::IDEA, kinds::IDEA_CHANGED, Some(&ws.slug), json!({"withdrawn": i.id}));
    let now = crate::ideas::get(&ws, &i.id).map_err(ApiErr::from)?.ok_or_else(|| not_found("idea vanished"))?;
    Ok(p::IdeaResult { idea: super::views::idea_view(&now)? })
}

// ---------- directions ----------

fn class_of(s: &Option<String>) -> R<Option<DirClass>> {
    s.as_deref().map(|c| DirClass::parse(c).ok_or_else(|| bad(format!("unknown class '{c}' (constraint | avoid | idea | preference)")))).transpose()
}

fn dir_changed(api: &Arc<Api>, ws: &Ws, d: &UserDirection) -> R<p::DirectionResult> {
    api.publish(topics::DIRECTION, kinds::DIRECTION_CHANGED, Some(&ws.slug), json!({"id": d.id, "status": d.status}));
    api.sup.poke();
    Ok(p::DirectionResult { direction: super::views::direction_view(d)?, rev: super::rev_file(&crate::directions::path(ws)) })
}

pub async fn direction_add(api: &Arc<Api>, dp: p::DirectionAddParams) -> R<p::DirectionResult> {
    let ws = api.ws_mut(&dp.slug)?;
    check_rev(&dp.m, &super::rev_file(&crate::directions::path(&ws)))?;
    let d = match class_of(&dp.class)? {
        Some(c) => crate::directions::add(&ws, &dp.text, c, dp.compiled.clone().unwrap_or(Value::Null), "app").map_err(|e| bad(format!("{e:#}")))?,
        None => {
            // Classified by the model (no tools), through the kickoff flow.
            if api.home != crate::paths::hk_home() {
                return Err(bad("give a class (constraint | avoid | idea | preference)"));
            }
            let v = crate::kickoff::rpc("directions.add", json!({"slug": dp.slug, "text": dp.text, "source": "app"})).await.map_err(ApiErr::from)?;
            serde_json::from_value(v["direction"].clone())?
        }
    };
    dir_changed(api, &ws, &d)
}

fn direction(ws: &Ws, id: &str) -> R<UserDirection> {
    crate::directions::list(ws).map_err(ApiErr::from)?.into_iter().find(|d| d.id == id).ok_or_else(|| not_found(format!("{} has no direction {id}", ws.slug)))
}

/// Retiring or loosening an enforced direction raises autonomy.
fn loosens(d: &UserDirection, new_class: Option<DirClass>) -> bool {
    matches!(d.class, DirClass::Constraint | DirClass::Avoid) && new_class.map(|c| c != d.class).unwrap_or(true)
}

pub async fn direction_edit(api: &Arc<Api>, dp: p::DirectionEditParams) -> R<p::DirectionResult> {
    let ws = api.ws_mut(&dp.slug)?;
    let old = direction(&ws, &dp.id)?;
    check_rev(&dp.m, &super::rev_value(&old))?;
    let class = class_of(&dp.class)?;
    if class.is_some() && loosens(&old, class) {
        confirm_tier(&dp.m, Some((format!("Loosen {} ({} → {})? The harness stops enforcing it as a {}.", old.id, old.class.as_str(), class.map(|c| c.as_str()).unwrap_or("?"), old.class.as_str()), json!({"class": old.class.as_str(), "text": old.text}), json!({"class": class.map(|c| c.as_str()), "text": dp.text}))))?;
    }
    let d = crate::directions::edit(&ws, &dp.id, &dp.text, class, dp.compiled.clone().unwrap_or(Value::Null)).map_err(|e| bad(format!("{e:#}")))?;
    dir_changed(api, &ws, &d)
}

pub fn direction_retire(api: &Arc<Api>, dp: p::DirectionRetireParams) -> R<p::DirectionResult> {
    let ws = api.ws_mut(&dp.slug)?;
    let old = direction(&ws, &dp.id)?;
    check_rev(&dp.m, &super::rev_value(&old))?;
    if old.status == "active" && loosens(&old, None) {
        confirm_tier(&dp.m, Some((format!("Retire {}? \"{}\" is enforced ({}); retiring it lets agents do it again.", old.id, old.text, old.enforcement), json!({"status": "active", "class": old.class.as_str()}), json!({"status": "retired"}))))?;
    }
    let d = crate::directions::retire(&ws, &dp.id).map_err(|e| bad(format!("{e:#}")))?;
    dir_changed(api, &ws, &d)
}

// ---------- digest, Slack ----------

fn slack_client(api: &Api) -> R<crate::notify::Client> {
    let cfg = crate::notify::load_cfg_in(&api.home).ok_or_else(|| bad("Slack is not set up: add the bot token, channel and user in Settings → Slack"))?;
    Ok(crate::notify::Client { home: api.home.clone(), curl: "curl".into(), cfg })
}

pub async fn digest_send(api: &Arc<Api>, s: p::Slug) -> R<Value> {
    let ws = api.ws(&s.slug)?;
    let c = slack_client(api)?;
    let m = crate::digest::build_msg(&ws, chrono::Utc::now()).map_err(ApiErr::from)?;
    c.post_msg(&m, None).await.map_err(ApiErr::from)?;
    crate::digest::mark_sent(&ws).map_err(ApiErr::from)?;
    Ok(json!({"sent": true}))
}

pub async fn slack_test(api: &Arc<Api>, lo: p::LongOpts) -> R<Value> {
    let c = slack_client(api)?;
    api.ops
        .start(api, m::SLACK_TEST, None, lo.wait, Box::pin(async move {
            let mode = if c.cfg.socket_ready() { "Socket Mode" } else { "polling (no app token yet)" };
            let who = c.call("auth.test", &[]).await.map_err(|e| anyhow::anyhow!("auth.test failed (is the bot token right?): {e:#}"))?;
            let m = crate::slackfmt::Msg::new(None, crate::slackfmt::Level::Post, "Test message from the Kaggle harness (sent from the app)").ctx(format!("{mode} · {}", crate::slackfmt::when(chrono::Utc::now())));
            c.post_msg(&m, None).await?;
            Ok(json!({"sent": true, "mode": mode, "bot": who["user"], "team": who["team"]}))
        }))
        .await
}

pub fn ping_gate(api: &Arc<Api>, s: p::Slug) -> R<Value> {
    let ws = api.ws_mut(&s.slug)?;
    let id = crate::ops::open_gate(&ws, "ping", "Test gate: react 👍 or 👎, or tap a button (does nothing)", json!({})).map_err(ApiErr::from)?;
    Ok(json!({"gate": id}))
}

// ---------- the Actions menu ----------

fn find_row(ws: &Ws, exp: &str) -> anyhow::Result<LedgerRow> {
    let rows: Vec<LedgerRow> = crate::store::read_jsonl(&ws.ledger())?;
    rows.into_iter().rev().find(|r| r.exp == exp).ok_or_else(|| anyhow::anyhow!("{exp} not in the ledger"))
}

pub async fn act(api: &Arc<Api>, method: &str, ap: p::ActParams) -> R<Value> {
    let ws = api.ws_mut(&ap.slug)?;
    // G05: actions that run workers or kernels refuse a paused competition unless forced.
    if matches!(method, m::ACT_STEP | m::ACT_RERUN | m::ACT_STRATEGIST | m::ACT_AUDIT | m::ACT_RECONCILE | m::ACT_SPLIT) {
        crate::ops::refuse_if_paused(&ws, ap.force).map_err(|e| super::not_allowed(format!("{e:#}")))?;
    }
    let need_exp = || ap.exp.clone().ok_or_else(|| bad("missing 'exp'"));
    let spends = |what: &str| (format!("{what} now? It spends Claude usage and Kaggle quota."), json!(null), json!({"action": method, "slug": ap.slug}));
    let slug = ws.slug.clone();
    let wait = ap.long.wait;
    let a = api.clone();
    let fut: futures_util::future::BoxFuture<'static, anyhow::Result<Value>> = match method {
        m::ACT_STEP => {
            let idea = ap.idea.clone().filter(|i| !i.trim().is_empty()).ok_or_else(|| bad("missing 'idea'"))?;
            confirm_tier(&ap.m, Some(spends("Run one experiment")))?;
            let (parent, task) = (ap.parent.clone(), ap.task.clone());
            Box::pin(async move {
                let c = crate::step::step_idea_task(&ws, &idea, parent.as_deref(), None, task.as_deref()).await?;
                Ok(json!({"row": c.row}))
            })
        }
        m::ACT_RERUN => {
            let exp = need_exp()?;
            let reason = ap.reason.clone().unwrap_or_else(|| "rerun from the app".into());
            confirm_tier(&ap.m, Some(spends(&format!("Re-run {exp}"))))?;
            // A GPU notebook's reproduction goes to the lanes (GPU); this path runs on CPU only.
            match crate::step::rerun_gpu_notebook(&ws, &exp) {
                Some(nb) => Box::pin(async move { wrap(crate::step::queue_rerun(&ws, &exp, &reason, None).map(|id| json!({"queued": id, "gpu_notebook": nb}))) }),
                None => Box::pin(async move { wrap(crate::step::rerun(&ws, &exp, &reason).await.map(|row| json!({"row": row}))) }),
            }
        }
        m::ACT_STRATEGIST => {
            let reason = ap.reason.clone().or(ap.idea.clone()).unwrap_or_else(|| "manual run (app)".into());
            confirm_tier(&ap.m, Some(spends("Run the strategist")))?;
            let diverge = ap.diverge;
            Box::pin(async move { wrap(crate::daemon::run_strategist(&ws, &reason, diverge).await.map(|n| json!({"ideas_accepted": n}))) })
        }
        m::ACT_AUDIT => {
            let exp = need_exp()?;
            confirm_tier(&ap.m, Some(spends(&format!("Audit {exp}"))))?;
            Box::pin(async move {
                let row = find_row(&ws, &exp)?;
                wrap(crate::daemon::run_auditor(&ws, &row).await.map(|v| json!({"verdict": v})))
            })
        }
        m::ACT_RECONCILE => Box::pin(async move { wrap(crate::daemon::reconcile_cmd(&ws).await.map(|_| json!({"ok": true}))) }),
        m::ACT_SPLIT => {
            confirm_tier(&ap.m, Some(spends("Run the split kernel")))?;
            Box::pin(async move { wrap(crate::step::split(&ws).await.map(|_| json!({"ok": true}))) })
        }
        m::ACT_SUBMIT => {
            // Opens a submit gate (the decision is the user's, with the undo window).
            let exp = need_exp()?;
            let id = crate::ops::submit_request(&ws, &exp).map_err(|e| bad(format!("{e:#}")))?;
            return Ok(json!({"gate": id}));
        }
        m::ACT_LB => {
            let exp = need_exp()?;
            Box::pin(async move {
                crate::ops::lb_fetch(&ws, &exp).await?;
                let st = crate::context::load_state(&ws)?;
                Ok(json!({"lb": st.transfer.iter().rev().find(|t| t.exp == exp).map(|t| t.lb)}))
            })
        }
        m::ACT_FRONTIER => Box::pin(async move {
            crate::ops::frontier(&ws).await?;
            let st = crate::context::load_state(&ws)?;
            Ok(json!({"top3_lb": st.frontier.top3_lb}))
        }),
        other => return Err(bad(format!("not an action: {other}"))),
    };
    let a2 = a.clone();
    let s2 = slug.clone();
    let fut = Box::pin(async move {
        let r = fut.await;
        a2.sup.wake(&s2);
        r
    });
    api.ops.start(api, method, Some(&slug), wait, fut).await
}

/// How long a `kaggle quota` answer is served while the service is held (never over 10 min).
const QUOTA_CACHE: Duration = Duration::from_secs(5 * 60);

/// The mock's quota: `<fixture>/quota.json` if present, else a plausible fixed one.
fn quota_fixture(api: &Api) -> Value {
    crate::store::load_json(&api.home.join("quota.json")).unwrap_or_else(|_| {
        json!([
            {"resource": "GPU", "total": "30h", "used": "7.5h", "remaining": "22.5h", "refreshAt": "2099-01-01T00:00:00Z"},
            {"resource": "TPU", "total": "20h", "used": "0h", "remaining": "20h", "refreshAt": "2099-01-01T00:00:00Z"}
        ])
    })
}

/// `quota.get`: a read, so it answers while the service is held (dispatch is what hold blocks),
/// from a short cache there. The mock answers its fixture and never calls Kaggle.
pub async fn quota(api: &Arc<Api>, _s: p::SlugOpt) -> R<p::Quota> {
    if api.mode == super::Mode::Mock {
        return Ok(p::Quota { quota: quota_fixture(api), sessions: json!({"gpu": 0, "gpu_cap": 2, "cpu": 0, "cpu_cap": 4}) });
    }
    let cached = api.quota_cache.lock().unwrap().as_ref().filter(|(at, _)| api.sup.held() && at.elapsed() < QUOTA_CACHE).map(|(_, v)| v.clone());
    let q = match cached {
        Some(v) => v,
        None => {
            let v = tokio::time::timeout(Duration::from_secs(60), async { crate::kjobs::Kaggle::new()?.quota().await }).await.map_err(|_| ApiErr::new(hk_proto::codes::FAILED, "kaggle quota timed out"))?.map_err(ApiErr::from)?;
            *api.quota_cache.lock().unwrap() = Some((std::time::Instant::now(), v.clone()));
            v
        }
    };
    let g = crate::kjobs::governor();
    let (gpu, cpu) = g.in_use();
    Ok(p::Quota { quota: q, sessions: json!({"gpu": gpu, "gpu_cap": g.gpu_cap, "cpu": cpu, "cpu_cap": g.cpu_cap}) })
}

// ---------- objective ----------

pub async fn objective(api: &Arc<Api>, method: &str, op: p::ObjectiveParams) -> R<Value> {
    let ws = api.ws_mut(&op.slug)?;
    let comp = crate::ops::load_comp(&ws).map_err(ApiErr::from)?;
    if !crate::objective::is_objective(&comp) {
        return Err(bad(format!("{} is not an exact_objective competition", op.slug)));
    }
    let spends = |what: &str| (format!("{what}? It runs Kaggle kernels."), json!(null), json!({"action": method, "slug": op.slug}));
    let slug = ws.slug.clone();
    let fut: futures_util::future::BoxFuture<'static, anyhow::Result<Value>> = match method {
        m::OBJECTIVE_RUN => {
            let task = op.task.clone().ok_or_else(|| bad("missing 'task'"))?;
            let src = op.solution.clone().ok_or_else(|| bad("missing 'solution' (the source)"))?;
            let idea = op.idea.clone().unwrap_or_else(|| "harness-run solution".into());
            confirm_tier(&op.m, Some(spends(&format!("Run a {task} solution"))))?;
            Box::pin(async move {
                let kg = crate::kjobs::Kaggle::new()?;
                let (exp, early) = crate::objstep::dispatch_solution(&ws, &comp, &kg, &idea, &task, &src).await?;
                let c = match early {
                    Some(c) => c,
                    None => crate::objstep::finish_blocking(&ws, &comp, &kg, &exp).await?,
                };
                Ok(json!({"row": c.row}))
            })
        }
        m::OBJECTIVE_FINISH => {
            let exp = op.exp.clone().ok_or_else(|| bad("missing 'exp'"))?;
            Box::pin(async move {
                let kg = crate::kjobs::Kaggle::new()?;
                let c = crate::objstep::finish_blocking(&ws, &comp, &kg, &exp).await?;
                Ok(json!({"row": c.row}))
            })
        }
        m::OBJECTIVE_INGEST => {
            // Local is light: ingest always runs in a Kaggle ingest kernel (`kaggle` is ignored).
            confirm_tier(&op.m, Some(spends("Ingest public artifacts with a Kaggle kernel")))?;
            let (refs, top, tasks) = (op.refs.clone(), op.top.unwrap_or(5), op.tasks.clone());
            Box::pin(async move {
                let kg = crate::kjobs::Kaggle::new()?;
                wrap(crate::objective::ingest(&ws, &comp, &kg, &refs, top, &tasks).await)
            })
        }
        m::OBJECTIVE_INGEST_COLLECT => Box::pin(async move {
            let kg = crate::kjobs::Kaggle::new()?;
            let mut out = serde_json::Map::new();
            for pr in crate::step::pending_latest(&ws)?.into_iter().filter(|x| x.mode == "ingest" && x.status == PendingStatus::Pending) {
                let name = pr.exp.trim_start_matches("_ingest/").to_string();
                let rep = crate::objective::collect_ingest(&ws, &comp, &kg, &name, true).await?;
                out.insert(name, serde_json::to_value(rep)?);
            }
            Ok(Value::Object(out))
        }),
        m::OBJECTIVE_ASSEMBLE => Box::pin(async move {
            let kg = crate::kjobs::Kaggle::new()?;
            let mut picks = std::collections::BTreeMap::new();
            for t in &comp.objective.as_ref().unwrap().tasks {
                picks.insert(t.clone(), crate::objective::champion(&ws, t)?.filter(|r| r.status == TaskBankStatus::Verified));
            }
            wrap(crate::objective::assemble_zip(&ws, &comp, &kg, &picks).await)
        }),
        m::OBJECTIVE_PROBE => Box::pin(async move {
            // The same per-competition probe lock as the automatic probe (audit #12).
            let _turn = crate::daemon::probe_lock(&ws.slug).lock_owned().await;
            let kg = crate::kjobs::Kaggle::new()?;
            Ok(match crate::objective::probe(&ws, &comp, &kg).await? {
                crate::objective::ProbeOutcome::Gate { gate, summary } => json!({"gate": gate, "summary": summary}),
                crate::objective::ProbeOutcome::Nothing(why) => json!({"gate": null, "why": why}),
            })
        }),
        m::OBJECTIVE_MIRROR => {
            let from = op.from.clone().map(std::path::PathBuf::from);
            Box::pin(async move {
                let kg = crate::kjobs::Kaggle::reader();
                let text = crate::objective::mirror(&ws, &comp, &kg, from.as_deref()).await?;
                let sha = crate::objective::local_data_sha(&ws, &comp).await?;
                let drift = crate::objective::observe_data_sha(&ws, &crate::ops::load_comp(&ws)?, &sha, "desktop mirror")?;
                Ok(json!({"text": text, "data_sha": sha, "drift": drift}))
            })
        }
        m::OBJECTIVE_DRIFT_CHECK => Box::pin(async move {
            let kg = crate::kjobs::Kaggle::new()?;
            Ok(json!({"changed": crate::objective::check_drift(&ws, &comp, &kg).await?}))
        }),
        m::OBJECTIVE_REVERIFY => {
            confirm_tier(&op.m, Some(spends("Re-verify the bank")))?;
            Box::pin(async move {
                let kg = crate::kjobs::Kaggle::new().ok();
                Ok(json!({"text": crate::objective::reverify_bank(&ws, &comp, kg.as_ref()).await?}))
            })
        }
        other => return Err(super::ApiErr::new(hk_proto::codes::METHOD_NOT_FOUND, format!("method not found: {other}"))),
    };
    api.ops.start(api, method, Some(&slug), op.long.wait, fut).await
}

// ---------- git ----------

pub async fn git_link(api: &Arc<Api>, gp: p::GitLinkParams) -> R<Value> {
    let ws = api.ws_mut(&gp.slug)?;
    let remote = gp.remote.clone();
    api.ops.start(api, m::GIT_LINK, Some(&gp.slug), gp.long.wait, Box::pin(async move { Ok(json!({"text": crate::gitsync::link(&ws, &remote).await?})) })).await
}

pub async fn git_push(api: &Arc<Api>, ap: p::ActParams) -> R<Value> {
    let ws = api.ws_mut(&ap.slug)?;
    api.ops
        .start(api, m::GIT_PUSH, Some(&ap.slug), ap.long.wait, Box::pin(async move {
            let sha = crate::gitsync::commit(&ws, "manual sync", &[]).await?;
            let text = crate::gitsync::push(&ws, "manual (app)").await?;
            Ok(json!({"committed": sha, "text": text}))
        }))
        .await
}

// ---------- limits test and live meters, Python ----------

pub async fn limits_test(api: &Arc<Api>, lo: p::LongOpts) -> R<Value> {
    let c = super::config::load_limits(&api.home)?;
    let (name, l) = crate::limits::active_now(&c);
    api.ops.start(api, m::LIMITS_TEST, None, lo.wait, Box::pin(async move { Ok(json!({"profile": name, "limits": crate::limits::describe(&l), "text": crate::limits::canary(&l).await?})) })).await
}

pub async fn limits_status() -> p::LimitsStatus {
    let out = tokio::process::Command::new("systemctl").args(["--user", "list-units", "--type=scope", "--no-legend", "--plain", &crate::paths::scope_glob()]).output().await;
    let mut scopes = vec![];
    if let Ok(o) = out {
        for line in String::from_utf8_lossy(&o.stdout).lines() {
            let unit = line.split_whitespace().next().unwrap_or("").to_string();
            if !crate::paths::is_my_scope(&unit) {
                continue;
            }
            if let Some(cg) = crate::limits::scope_cgroup(&unit).await {
                let (cpu, mem) = crate::limits::scope_usage(&cg);
                scopes.push(p::ScopeUsage { procs: crate::limits::scope_pids(&cg).len() as u32, unit, cpu_s: cpu as f64 / 1e6, memory_gb: mem as f64 / 1e9 });
            }
        }
    }
    let home = crate::paths::hk_home();
    let home_bytes = tokio::task::spawn_blocking(move || crate::limits::dir_size(&home)).await.unwrap_or(0);
    let disk_free_bytes = crate::limits::fs_space(&crate::paths::hk_home()).map(|f| f.0).unwrap_or(0);
    p::LimitsStatus { scopes, adaptive: crate::adaptive::status(), home_bytes, disk_free_bytes }
}

pub async fn py_setup(api: &Arc<Api>, pp: p::PySetupParams) -> R<Value> {
    let from = pp.from.clone().map(std::path::PathBuf::from);
    api.ops
        .start(api, m::PY_SETUP, None, pp.long.wait, Box::pin(async move {
            let text = tokio::task::spawn_blocking(move || crate::py::setup(from.as_deref())).await??;
            Ok(json!({"text": text}))
        }))
        .await
}
