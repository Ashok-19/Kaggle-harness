//! Methods the app screens needed beyond the first API cut: kickoff list, experiment stages,
//! stopping a worker, plan history, the research lane, the GPU ledger, code-competition
//! packages and the CV scheme. Reads come from `api.home` (never `paths::hk_home()`), so the mock
//! serves them from its fixture.

use super::{bad, check_rev, confirm_tier, not_found, ts_s, Api, ApiErr, R};
use crate::model::*;
use crate::paths::Ws;
use hk_proto::{self as p, kinds, topics};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::Arc;

fn t_s(t: &chrono::DateTime<chrono::Utc>) -> String {
    ts_s(t)
}

// ---------- kickoff.list ----------

pub fn kickoff_list(api: &Arc<Api>, lp: p::KickoffListParams) -> R<p::KickoffList> {
    let mut out = vec![];
    for e in std::fs::read_dir(api.home.join("comps")).into_iter().flatten().flatten() {
        let slug = e.file_name().to_string_lossy().to_string();
        if crate::paths::validate_slug(&slug).is_err() {
            continue;
        }
        let ws = Ws { slug: slug.clone(), root: e.path() };
        let Ok(Some(st)) = crate::kickoff::load_state(&ws) else { continue };
        if !lp.all && matches!(st.stage, crate::kickoff::Stage::Approved | crate::kickoff::Stage::Rejected) {
            continue;
        }
        let running = crate::kickoff::is_running(&slug);
        let wf = crate::kickoff::waiting_for(&st, running);
        out.push(p::KickoffSummary {
            slug,
            competition: st.competition.clone(),
            stage: serde_json::to_value(st.stage)?.as_str().unwrap_or("").to_string(),
            round: st.round,
            max_rounds: st.max_rounds,
            running,
            waiting_on_user: wf.is_some(),
            waiting_for: wf.map(String::from),
            open_questions: st.questions.len() as u32,
            has_contract: ws.comp_json().exists(),
            error: st.error.clone(),
            updated: t_s(&st.updated),
            rev: super::rev_value(&st),
        });
    }
    out.sort_by(|a, b| b.waiting_on_user.cmp(&a.waiting_on_user).then(b.updated.cmp(&a.updated)));
    Ok(p::KickoffList { kickoffs: out })
}

// ---------- exp.stages ----------

pub fn exp_stages(api: &Arc<Api>, ep: p::ExpParams) -> R<p::ExpStages> {
    let ws = api.ws(&ep.slug)?;
    crate::paths::validate_slug(&ep.exp).map_err(|e| bad(format!("{e:#}")))?;
    let stages = crate::stages::timeline(&ws, &ep.exp);
    if stages.is_empty() && !ws.jobs_dir().join(&ep.exp).exists() && !super::views::ledger_rows(&ws).iter().any(|r| r.exp == ep.exp) {
        return Err(not_found(format!("{} has no experiment {}", ws.slug, ep.exp)));
    }
    let current = crate::stages::current(&stages);
    Ok(p::ExpStages { slug: ws.slug, exp: ep.exp, stages, current })
}

// ---------- worker.stop ----------

/// Signals a worker's systemd scope (`systemctl --user kill --signal=SIGINT <unit>`). Pluggable
/// so tests stop a fake scope.
pub type Signaller = Arc<dyn Fn(&str) -> std::result::Result<(), String> + Send + Sync>;

pub fn systemd_sigint() -> Signaller {
    Arc::new(|unit: &str| {
        let st = std::process::Command::new("systemctl").args(["--user", "kill", "--signal=SIGINT", "--kill-whom=all", unit]).stderr(std::process::Stdio::null()).status().map_err(|e| format!("systemctl: {e}"))?;
        if st.success() {
            Ok(())
        } else {
            Err(format!("systemctl --user kill {unit} failed ({st})"))
        }
    })
}

/// The scope unit a run was started in (`limits.txt`: `unit <name>`).
fn unit_of(run_dir: &std::path::Path) -> Option<String> {
    let t = std::fs::read_to_string(run_dir.join("limits.txt")).ok()?;
    t.lines().find_map(|l| l.strip_prefix("unit ")).map(|u| u.trim().to_string()).filter(|u| crate::paths::is_any_worker_scope(u) && u.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')))
}

/// The newest live run (no `result` line yet) among `runs`, with its unit.
fn live_run(ws: &Ws, runs: Vec<p::RunInfo>) -> Option<(String, String)> {
    let mut runs: Vec<p::RunInfo> = runs.into_iter().filter(|r| r.ended.is_none()).collect();
    runs.sort_by(|a, b| a.started.cmp(&b.started).then(a.run.cmp(&b.run)));
    runs.into_iter().rev().find_map(|r| unit_of(&ws.runs_dir().join(&r.run)).map(|u| (r.run, u)))
}

pub fn worker_stop(api: &Arc<Api>, wp: p::WorkerStopParams) -> R<p::WorkerStopped> {
    let ws = api.ws_mut(&wp.slug)?;
    let runs = super::views::runs_of(&ws);
    let (role, exp, idea, run, unit) = match (&wp.exp, &wp.role) {
        (Some(exp), _) => {
            crate::paths::validate_slug(exp).map_err(|e| bad(format!("{e:#}")))?;
            let in_worker = if crate::lanes::is_lane(&ws, exp) {
                crate::lanes::load(&ws, exp).map(|l| l.stage == crate::lanes::Stage::Worker).unwrap_or(false)
            } else {
                crate::step::load_meta(&ws, exp).ok().and_then(|m| m.obj).map(|o| o.stage == "worker").unwrap_or(false)
            };
            if !in_worker {
                return Err(bad(format!("{exp} is not in a worker phase (only a running worker can be stopped)")));
            }
            let idea = crate::step::load_meta(&ws, exp).ok().and_then(|m| m.idea_id);
            let (run, unit) = live_run(&ws, runs.into_iter().filter(|r| r.exp.as_deref() == Some(exp.as_str())).collect()).ok_or_else(|| not_found(format!("{exp} has no live worker run")))?;
            ("experimenter".to_string(), Some(exp.clone()), idea, run, unit)
        }
        (None, Some(role)) => {
            let (run, unit) = live_run(&ws, runs.into_iter().filter(|r| &r.role == role).collect()).ok_or_else(|| not_found(format!("{} has no live {role} run", ws.slug)))?;
            (role.clone(), None, None, run, unit)
        }
        (None, None) => return Err(bad("say which worker: exp or role")),
    };
    let what = match &exp {
        Some(e) => format!("Stop the worker of {e}? Its work so far is lost; the idea is {}.", if wp.requeue { "requeued" } else { "dropped" }),
        None => format!("Stop the running {role} ({run})?"),
    };
    confirm_tier(&wp.m, Some((what, json!({"run": run, "state": "running"}), json!({"run": run, "state": "stopped", "requeue": wp.requeue}))))?;
    if let Some(e) = &exp {
        crate::stages::request_stop(&ws, e, &crate::stages::StopReq { ts: chrono::Utc::now(), requeue: wp.requeue, via: "via app".into(), run: run.clone() }).map_err(ApiErr::from)?;
    }
    (api.cfg.signal)(&unit).map_err(|e| ApiErr::new(hk_proto::codes::FAILED, format!("could not stop {run}: {e}")))?;
    let _ = crate::ops::event(&ws, "worker_stop_requested", json!({"run": run, "unit": unit, "exp": exp, "role": role, "requeue": wp.requeue, "via": "app"}));
    let out = p::WorkerStopped { ok: true, slug: ws.slug.clone(), run, unit, role, exp, idea, requeue: wp.requeue };
    api.publish(topics::EXP, kinds::WORKER_STOPPED, Some(&ws.slug), serde_json::to_value(&out)?);
    Ok(out)
}

// ---------- exp.stop ----------

/// Stop a running experiment at any stage (expstop.rs). Not running: a no-op that says why.
pub fn exp_stop(api: &Arc<Api>, sp: p::ExpStopParams) -> R<p::ExpStopped> {
    let ws = api.ws_mut(&sp.slug)?;
    crate::paths::validate_slug(&sp.exp).map_err(|e| bad(format!("{e:#}")))?;
    let exp = sp.exp.clone();
    let base = p::ExpStopped { ok: true, slug: ws.slug.clone(), exp: exp.clone(), ..Default::default() };
    let stage = match crate::expstop::running_stage(&ws, &exp).map_err(ApiErr::from)? {
        Ok(s) => s,
        Err(why) => return Ok(p::ExpStopped { message: why, ..base }),
    };
    let idea = crate::step::load_meta(&ws, &exp).ok().and_then(|m| m.idea_id);
    let what = format!(
        "Stop {exp}? It is at the {stage} step. Its work so far is lost and no result is recorded; {}.",
        if idea.is_some() { "its idea goes back to the queue" } else { "it has no idea to requeue" }
    );
    confirm_tier(&sp.m, Some((what, json!({"exp": exp, "state": "running", "stage": stage}), json!({"exp": exp, "state": "stopped", "requeue": idea.is_some()}))))?;
    // The worker's scope, if one is live (found before the stop closes the experiment).
    let live = live_run(&ws, super::views::runs_of(&ws).into_iter().filter(|r| r.exp.as_deref() == Some(exp.as_str())).collect());
    let s = match crate::expstop::stop(&ws, &exp, "via app").map_err(ApiErr::from)? {
        crate::expstop::Outcome::NotRunning(why) => return Ok(p::ExpStopped { message: why, ..base }),
        crate::expstop::Outcome::Stopped(s) => s,
    };
    if let Some((run, unit)) = &live {
        if let Err(e) = (api.cfg.signal)(unit) {
            // The aborted task already killed it, or it ended meanwhile: the stop stands.
            println!("{exp}: stop signal for {run}: {e}");
        }
    }
    if !s.colab.is_empty() {
        if let Ok(h) = tokio::runtime::Handle::try_current() {
            h.spawn(crate::expstop::stop_colab(s.colab.clone()));
        }
    }
    let message = format!("Stopped {exp}. {}", if s.requeued { "Its idea is back in the queue." } else { "No result was recorded." });
    let out = p::ExpStopped { stopped: true, stage: Some(s.stage.clone()), idea: s.idea.clone(), requeued: s.requeued, message, ..base };
    api.publish(topics::EXP, kinds::EXP_STOPPED, Some(&ws.slug), serde_json::to_value(&out)?);
    Ok(out)
}

// ---------- plan.history ----------

fn plan_v(pl: &Plan) -> p::Plan {
    p::Plan { bet: pl.bet.clone(), champion_family: pl.champion_family.clone(), kill_criterion: pl.kill_criterion.clone(), review_at: pl.review_at.clone(), extra: Default::default() }
}

fn changes(before: Option<&p::Plan>, after: &p::Plan) -> Vec<p::PlanChange> {
    let f = |pl: &p::Plan| -> Vec<(&'static str, Value)> { vec![("bet", json!(pl.bet)), ("champion_family", json!(pl.champion_family)), ("kill_criterion", json!(pl.kill_criterion)), ("review_at", json!(pl.review_at))] };
    let a = f(after);
    let b = before.map(f);
    a.into_iter()
        .enumerate()
        .filter_map(|(i, (k, v))| {
            let old = b.as_ref().map(|b| b[i].1.clone()).unwrap_or(Value::Null);
            let empty = |x: &Value| x.is_null() || x.as_str() == Some("");
            (old != v && !(empty(&old) && empty(&v))).then(|| p::PlanChange { field: k.into(), before: old, after: v })
        })
        .collect()
}

fn who_of(via: &str) -> String {
    let l = via.to_lowercase();
    if l.contains("veto window") {
        "auto (the veto window passed)".into()
    } else if l.contains("first plan") {
        "harness (first plan, nothing to drift from)".into()
    } else if l.contains("slack") {
        "you (Slack)".into()
    } else if l.contains("app") {
        "you (app)".into()
    } else if l.contains("user") || l.contains("terminal") || l.contains("cli") {
        "you (terminal)".into()
    } else {
        via.to_string()
    }
}

pub fn plan_history(api: &Arc<Api>, s: p::Slug) -> R<p::PlanHistory> {
    let ws = api.ws(&s.slug)?;
    let gates = crate::ops::gates(&ws).map_err(ApiErr::from)?;
    let via = super::gates::attributions(&ws);
    let events: Vec<Event> = crate::events::read_all(&ws);
    let mut vs: Vec<p::PlanVersion> = vec![];
    let push = |vs: &mut Vec<p::PlanVersion>, mut v: p::PlanVersion| {
        v.changes = changes(vs.last().map(|x| &x.plan), &v.plan);
        v.version = vs.len() as u32 + 1;
        vs.push(v);
    };
    for e in &events {
        match e.kind.as_str() {
            "kickoff_approved" => {
                let d = crate::kickoff::load_draft(&ws).ok();
                if let Some(d) = d {
                    let g = gates.values().find(|g| g.kind == "kickoff").map(|g| g.id.clone());
                    let who = g.as_ref().and_then(|g| via.get(g)).map(|v| who_of(v)).unwrap_or_else(|| "you (kickoff approval)".into());
                    push(&mut vs, p::PlanVersion { ts: t_s(&e.ts), how: "kickoff".into(), who, why: "plan v1, approved with the kickoff".into(), gate: g, plan: plan_v(&d.plan), ..Default::default() });
                }
            }
            "plan_applied" => {
                let gid = e.data["gate"].as_str().map(String::from);
                let ev_via = e.data["via"].as_str().unwrap_or("").to_string();
                let (diff, how) = match gid.as_ref().and_then(|g| gates.get(g)) {
                    Some(g) => (g.data["diff"].clone(), "plan_diff"),
                    None => (e.data["diff"].clone(), "strategist"),
                };
                let Ok(pl) = serde_json::from_value::<p::Plan>(diff["proposed"].clone()) else { continue };
                let who = gid.as_ref().and_then(|g| via.get(g)).filter(|v| v.contains("via")).map(|v| who_of(v)).unwrap_or_else(|| who_of(&ev_via));
                push(
                    &mut vs,
                    p::PlanVersion {
                        ts: t_s(&e.ts),
                        how: how.into(),
                        who,
                        why: diff["rationale"].as_str().unwrap_or("").into(),
                        gate: gid,
                        expected_gain: diff["expected_gain"].as_str().unwrap_or("").into(),
                        evidence: serde_json::from_value(diff["evidence"].clone()).unwrap_or_default(),
                        plan: pl,
                        ..Default::default()
                    },
                );
            }
            "plan_restored" => {
                // Undo: back to the version before the one this gate applied.
                let gid = e.data["gate"].as_str().map(String::from);
                let idx = vs.iter().rposition(|v| v.gate.is_some() && v.gate == gid);
                if let Some(i) = idx.filter(|i| *i > 0) {
                    let plan = vs[i - 1].plan.clone();
                    push(&mut vs, p::PlanVersion { ts: t_s(&e.ts), how: "undo".into(), who: "you (app, undo)".into(), why: format!("undid {}", gid.clone().unwrap_or_default()), gate: gid, plan, ..Default::default() });
                }
            }
            _ => {}
        }
    }
    // A plan.json that matches no recorded version was edited outside the loop.
    if let Ok(cur) = crate::store::load_json::<p::Plan>(&ws.plan_json()) {
        let same = vs.last().map(|v| changes(Some(&v.plan), &cur).is_empty()).unwrap_or(cur.bet.is_empty());
        if !same {
            let ts = std::fs::metadata(ws.plan_json()).and_then(|m| m.modified()).map(|t| t_s(&chrono::DateTime::<chrono::Utc>::from(t))).unwrap_or_default();
            push(&mut vs, p::PlanVersion { ts, how: "outside the loop".into(), who: "unknown".into(), why: "plan.json differs from every applied version".into(), plan: cur, ..Default::default() });
        }
    }
    Ok(p::PlanHistory { slug: ws.slug.clone(), versions: vs, rev: super::rev_file(&ws.plan_json()) })
}

// ---------- research ----------

fn question_v(q: &crate::research::memory::Question) -> p::ResearchQuestion {
    let asked_by = if !q.by.is_empty() {
        q.by.clone()
    } else if q.trigger == "ask" {
        "strategist".into()
    } else {
        "harness".into()
    };
    p::ResearchQuestion { id: q.id.clone(), ts: t_s(&q.ts), question: q.question.clone(), hook: q.hook.clone(), kill_by: q.kill_by.as_ref().map(t_s), trigger: q.trigger.clone(), status: q.status.clone(), asked_by, empties: q.empties, runs: q.runs, outcome: q.outcome.clone() }
}

pub fn research_questions(api: &Arc<Api>, rp: p::ResearchParams) -> R<p::ResearchQuestions> {
    let ws = api.ws(&rp.slug)?;
    let qs = crate::research::memory::questions(&ws);
    let open = qs.iter().filter(|q| q.status == "open").count() as u32;
    let mut questions: Vec<p::ResearchQuestion> = qs.iter().filter(|q| rp.all || matches!(q.status.as_str(), "open" | "answered")).map(question_v).collect();
    questions.reverse();
    Ok(p::ResearchQuestions { questions, open, max_open: crate::research::lane::MAX_OPEN as u32, enabled: crate::research::lane::load(&ws).enabled })
}

pub fn research_papers(api: &Arc<Api>, rp: p::ResearchParams) -> R<p::ResearchPapers> {
    let ws = api.ws(&rp.slug)?;
    let att = crate::research::memory::attributed(&ws);
    let papers = crate::research::memory::papers(&ws)
        .iter()
        .map(|x| p::ResearchPaper {
            id: x.id.clone(),
            version: x.version,
            title: x.title.clone(),
            method: x.method.clone(),
            claim: serde_json::to_value(&x.claim).unwrap_or_default(),
            strength: x.strength.clone(),
            applicability: serde_json::to_value(&x.applicability).unwrap_or_default(),
            status: x.status.clone(),
            effective_status: crate::research::memory::effective_status(&ws, x),
            reason: x.reason.clone(),
            question: x.question.clone(),
            code: x.code.clone(),
            measured: crate::research::memory::measured(&att, &x.id).map(|(e, d)| format!("{e} Δ {d:+.5}")),
            ts: t_s(&x.ts),
        })
        .collect();
    Ok(p::ResearchPapers { papers })
}

pub fn research_claims(api: &Arc<Api>, rp: p::ResearchParams) -> R<p::ResearchClaims> {
    let ws = api.ws(&rp.slug)?;
    let claims = crate::research::memory::claims(&ws)
        .into_iter()
        .map(|c| p::ResearchClaim { id: c.id, kind: c.kind, text: c.text, paper: c.paper, section: c.section, quote: c.quote, topic: c.topic, exp: c.exp, derives_from: c.derives_from, question: c.question, ts: t_s(&c.ts) })
        .collect();
    Ok(p::ResearchClaims { claims })
}

fn stats_v(s: &crate::research::SourceStats) -> p::ResearchSourceStats {
    p::ResearchSourceStats { source: s.source.clone(), ideas: s.ideas, experiments: s.experiments, scored: s.scored, promoted: s.promoted, hit_rate: (s.scored > 0).then(|| s.promoted as f64 / s.scored as f64), accepted_delta: s.accepted_delta }
}

pub fn research_report(api: &Arc<Api>, rp: p::ResearchParams) -> R<p::ResearchReport> {
    let ws = api.ws(&rp.slug)?;
    let r = crate::research::report(&ws);
    let ls = crate::research::lane::load(&ws);
    Ok(p::ResearchReport {
        slug: ws.slug.clone(),
        enabled: ls.enabled,
        runs: r.runs,
        runs_by_outcome: r.runs_by_outcome.clone(),
        tokens_in: r.tokens_in,
        tokens_out: r.tokens_out,
        cost_usd: r.cost_usd,
        five_hour_used: r.five_hour_used,
        questions_open: r.questions_open,
        questions_closed: r.questions_closed,
        papers: r.papers,
        claims: r.claims,
        by_source: r.by_source.iter().map(stats_v).collect(),
        ab: r.ab.iter().map(stats_v).collect(),
        attribution: r.attribution.clone(),
        toggles: ls.toggles.iter().map(|(t, on)| (t_s(t), *on)).collect(),
        text: crate::research::render_report(&ws.slug, &r),
    })
}

fn parse_kill_by(s: &str) -> R<chrono::DateTime<chrono::Utc>> {
    if let Ok(t) = chrono::DateTime::parse_from_rfc3339(s) {
        return Ok(t.with_timezone(&chrono::Utc));
    }
    chrono::NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d").map(|d| d.and_hms_opt(23, 59, 0).unwrap().and_utc()).map_err(|_| bad(format!("kill_by '{s}' is not RFC 3339 or YYYY-MM-DD")))
}

fn lane_rev(ws: &Ws) -> String {
    super::rev_file(&crate::research::memory::dir(ws).join("state.json"))
}

pub fn research_ask(api: &Arc<Api>, ap: p::ResearchAskParams) -> R<p::ResearchAsked> {
    let ws = api.ws_mut(&ap.slug)?;
    let kill_by = ap.kill_by.as_deref().map(parse_kill_by).transpose()?;
    let q = crate::research::lane::ask_user(&ws, &ap.question, &ap.decision_hook, kill_by).map_err(bad)?;
    api.publish(topics::RESEARCH, kinds::RESEARCH_CHANGED, Some(&ws.slug), json!({"asked": q.id}));
    api.sup.wake(&ws.slug);
    Ok(p::ResearchAsked { question: question_v(&q) })
}

pub fn research_toggle(api: &Arc<Api>, tp: p::ResearchToggleParams) -> R<p::ResearchToggled> {
    let ws = api.ws_mut(&tp.slug)?;
    check_rev(&tp.m, &lane_rev(&ws))?;
    let cur = crate::research::lane::load(&ws).enabled;
    if tp.on && !cur {
        confirm_tier(&tp.m, Some((format!("Turn the research lane on for {}? Research runs use up to {:.0}% of the five-hour window and a dispatch share.", ws.slug, crate::research::lane::FIVE_HOUR_SHARE * 100.0), json!({"enabled": false}), json!({"enabled": true}))))?;
    }
    crate::research::lane::set_enabled(&ws, tp.on).map_err(ApiErr::from)?;
    let _ = crate::ops::event(&ws, "research_toggled", json!({"on": tp.on, "via": "app"}));
    api.publish(topics::RESEARCH, kinds::RESEARCH_CHANGED, Some(&ws.slug), json!({"enabled": tp.on}));
    Ok(p::ResearchToggled { slug: ws.slug.clone(), enabled: tp.on, rev: lane_rev(&ws) })
}

// ---------- gpu.ledger ----------

pub fn gpu_ledger(api: &Arc<Api>, gp: p::GpuLedgerParams) -> R<p::GpuLedger> {
    use crate::gpu;
    if let Some(s) = &gp.slug {
        api.ws(s)?;
    }
    let cfg: gpu::GpuCfg = crate::store::load_json(&api.home.join("gpu.json")).unwrap_or_default();
    let st: gpu::GpuState = crate::store::load_json(&api.home.join("gpu_state.json")).unwrap_or_default();
    let rows = gpu::load_ledger_at(&api.home.join("gpu_ledger.jsonl"));
    // The last `kaggle quota` read: the GPU state's, else the API's quota cache (never fetched here).
    let cached = api.quota_cache.lock().unwrap().as_ref().and_then(|(_, v)| gpu::parse_quota(v));
    let q = st.last_quota.clone().or(cached);
    let now = chrono::Utc::now();
    let week = q.as_ref().map(|q| gpu::week_start(q.refresh_at)).unwrap_or(now - chrono::Duration::days(7));
    let used = gpu::usage(&rows, week);
    let pool = q.as_ref().map(|q| (q.total_h - cfg.user_reserve_h).max(0.0));
    let share = q.as_ref().map(|q| gpu::share_elapsed(q.refresh_at, now));
    let mut caps: Vec<(String, f64, bool)> = vec![];
    let mut code_reserve: BTreeMap<String, f64> = BTreeMap::new();
    for s in api.slugs() {
        let Ok(ws) = api.ws(&s) else { continue };
        let Ok(c) = crate::ops::load_comp(&ws) else { continue };
        if let Some(code) = &c.code {
            code_reserve.insert(s.clone(), code.package_reserve_h);
        }
        if !c.approved {
            continue;
        }
        let late = crate::context::load_state(&ws).map(|st| matches!(st.deadline_phase.as_deref(), Some("ensemble" | "endgame"))).unwrap_or(false);
        caps.push((s, c.gpu_hours_week.max(0.0), late));
    }
    let eff = gpu::effective_caps(&caps, pool.unwrap_or(f64::INFINITY));
    let all_open: f64 = used.values().map(|u| u.open_h).sum();
    let comps = caps
        .iter()
        .filter(|c| gp.slug.as_ref().map(|s| s == &c.0).unwrap_or(true))
        .map(|(s, cap, _)| {
            let u = used.get(s).cloned().unwrap_or_default();
            let e = eff.get(s).copied().unwrap_or(*cap);
            p::GpuCompUse { slug: s.clone(), cap_h: *cap, effective_cap_h: e, used_h: u.used_h, open_h: u.open_h, package_h: u.package_h, package_reserve_h: code_reserve.get(s).copied(), pace_allowed_h: share.map(|sh| gpu::pace_limit(e, sh)), remaining_h: (e - u.used_h - u.open_h).max(0.0) }
        })
        .collect();
    let mut accels: Vec<String> = st.multipliers.keys().cloned().collect();
    for r in &rows {
        if r.accel != "Cpu" && !accels.contains(&r.accel) {
            accels.push(r.accel.clone());
        }
    }
    let multipliers = accels.into_iter().map(|a| p::GpuMultiplier { multiplier: gpu::multiplier(&st, &a), samples: st.samples.get(&a).copied().unwrap_or(0), accel: a }).collect();
    let rows = rows
        .into_iter()
        .filter(|r| r.ts >= week && gp.slug.as_ref().map(|s| s == &r.comp).unwrap_or(true))
        .map(|r| p::GpuLedgerRow { ts: t_s(&r.ts), kind: r.kind, comp: r.comp, exp: r.exp, kref: r.kref, accel: r.accel, reserved_h: r.reserved_h, used_h: r.used_h, elapsed_h: r.elapsed_h, purpose: r.purpose, note: r.note })
        .collect();
    Ok(p::GpuLedger {
        quota: q.as_ref().map(|q| p::GpuQuotaView { total_h: q.total_h, used_h: q.used_h, remaining_h: q.remaining_h, refresh_at: t_s(&q.refresh_at) }),
        quota_at: st.last_quota_at.as_ref().map(t_s),
        week_start: q.as_ref().map(|_| t_s(&week)),
        resets_at: q.as_ref().map(|q| t_s(&q.refresh_at)),
        share_elapsed: share,
        user_reserve_h: cfg.user_reserve_h,
        pool_h: pool,
        pool_remaining_h: q.as_ref().map(|q| (q.remaining_h - all_open).max(0.0)),
        comps,
        multipliers,
        rows,
    })
}

// ---------- package.status ----------

pub fn package_status(api: &Arc<Api>, s: p::Slug) -> R<p::PackageStatus> {
    let ws = api.ws(&s.slug)?;
    let comp = crate::ops::load_comp(&ws).map_err(ApiErr::from)?;
    let gst = crate::package::load_state(&ws);
    let mut jobs = vec![];
    for e in std::fs::read_dir(ws.jobs_dir()).into_iter().flatten().flatten() {
        let Ok(j) = crate::store::load_json::<crate::package::PkgJob>(&e.path().join("package.json")) else { continue };
        let rep = j.rehearsal.clone().unwrap_or(Value::Null);
        let fclass = j.failure.as_deref().map(|f| serde_json::to_value(crate::package::classify(f)).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default());
        jobs.push(p::PackageJob {
            exp: j.exp.clone(),
            stage: j.stage.clone(),
            members: j.members.iter().map(|m| p::PackageMember { exp: m.exp.clone(), weight: m.weight }).collect(),
            blend: j.blend.clone(),
            via: j.via.clone(),
            package_sha: j.package_sha.clone(),
            kref: j.kref.clone(),
            version: j.version,
            wheels: j.wheels.clone(),
            gate: j.gate.clone(),
            projected_s: j.projected_s.or(rep["projected_s"].as_f64()),
            limit_s: comp.code.as_ref().map(|c| c.limit_s()),
            peak_ram_mb: rep["peak_ram_mb"].as_f64(),
            ram_limit_mb: comp.code.as_ref().map(|c| c.ram_gb * 1024.0),
            messy: rep["messy"].as_object().map(|o| o.iter().map(|(k, v)| (k.clone(), v.as_str().map(String::from).unwrap_or_else(|| v.to_string()))).collect()).unwrap_or_default(),
            rehearsal: j.rehearsal.clone(),
            message: j.message.clone(),
            submitted_at: j.submitted_at.as_ref().map(t_s),
            lb: j.lb,
            failure: j.failure.clone(),
            failure_class: fclass,
            started: j.started.as_ref().map(t_s),
        });
    }
    jobs.sort_by(|a, b| b.started.cmp(&a.started).then(b.exp.cmp(&a.exp)));
    let cls = |c: &crate::package::FailClass| serde_json::to_value(c).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default();
    let submissions: Vec<p::PackageSubmission> = gst
        .packages
        .iter()
        .map(|(sha, r)| p::PackageSubmission { sha: sha.clone(), exp: r.exp.clone(), submitted: r.submitted, failures: r.failures, classes: r.classes.iter().map(cls).collect(), scored: r.scored, projected_s: r.projected_s, blocked_projected_s: r.blocked_projected_s, tombstoned: r.tombstoned })
        .collect();
    let governor = p::PackageGovernor {
        runtime_scale: gst.runtime_scale,
        pending: gst.pending.clone(),
        submitted: gst.packages.values().map(|r| r.submitted).sum(),
        failed: gst.packages.values().map(|r| r.failures).sum(),
        scored: gst.packages.values().filter(|r| r.scored.is_some()).count() as u32,
        harsh: gst.harsh.clone(),
    };
    // Quotes were checked against the pages at kickoff; here only the structural problems.
    let problems = comp.code.as_ref().map(|c| c.problems(&[("contract".to_string(), c.quotes.values().cloned().collect::<Vec<_>>().join("\n"))])).unwrap_or_default();
    Ok(p::PackageStatus { slug: ws.slug.clone(), code: comp.code.as_ref().map(serde_json::to_value).transpose()?, problems, jobs, submissions, governor })
}

// ---------- cv.status ----------

pub fn cv_status(api: &Arc<Api>, s: p::Slug) -> R<p::CvStatus> {
    let ws = api.ws(&s.slug)?;
    let comp = crate::ops::load_comp(&ws).map_err(ApiErr::from)?;
    let spec = crate::cv::spec_of(&comp);
    let ep = crate::cv::load_epoch(&ws).map_err(ApiErr::from)?;
    let counts = crate::cv::exp_epochs(&ws).unwrap_or_default();
    let n_in = |e: u32| counts.values().filter(|x| **x == e).count() as u32;
    let mut epochs: BTreeMap<u32, p::CvEpoch> = BTreeMap::new();
    let events: Vec<Event> = crate::events::read_all(&ws);
    for e in events.iter().filter(|e| e.kind == "split_done") {
        let n = e.data["epoch"].as_u64().unwrap_or(0) as u32;
        epochs.insert(n, p::CvEpoch { epoch: n, split_sha: e.data["sha"].as_str().map(String::from), scheme: e.data["scheme"].as_str().map(String::from), ts: Some(t_s(&e.ts)), holdout_rows: e.data["holdout"].as_u64(), experiments: n_in(n), current: false });
    }
    let cur = epochs.entry(ep.epoch).or_insert_with(|| p::CvEpoch { epoch: ep.epoch, ts: ep.started.as_ref().map(t_s), experiments: n_in(ep.epoch), ..Default::default() });
    cur.current = true;
    if cur.split_sha.is_none() {
        cur.split_sha = ep.split_sha.clone().or_else(|| crate::context::load_state(&ws).ok().and_then(|s| s.split_sha));
    }
    if cur.scheme.is_none() {
        cur.scheme = ep.scheme.as_ref().map(|s| s.scheme.as_str().to_string()).or(Some(spec.scheme.as_str().to_string()));
    }
    let adv: Option<crate::cv::Adversarial> = crate::onboard::load_facts(&ws).ok().flatten().and_then(|f| f.probe).and_then(|p| serde_json::from_value(p["adversarial"].clone()).ok());
    let proposed = crate::ops::gates(&ws).map_err(ApiErr::from)?.values().find(|g| g.kind == "cv_change" && g.status == GateStatus::Open).map(|g| json!({"id": g.id, "summary": g.summary, "from": g.data["from"], "to": g.data["to"], "why": g.data["why"], "by": g.data["by"], "ts": t_s(&g.ts)}));
    Ok(p::CvStatus {
        slug: ws.slug.clone(),
        scheme: serde_json::to_value(&spec)?,
        explicit: comp.cv.is_some(),
        epoch: ep.epoch,
        epochs: epochs.into_values().collect(),
        adversarial_auc: adv.as_ref().map(|a| a.auc),
        mimic: adv.map(|a| a.mimic).unwrap_or_default(),
        draining: ep.pending.is_some(),
        pending: ep.pending.as_ref().map(serde_json::to_value).transpose()?,
        pending_gate: ep.pending_gate.clone(),
        proposed,
    })
}
