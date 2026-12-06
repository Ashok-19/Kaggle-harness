//! Read-only views: competitions, gates, plan, ideas, directions, the ledger (query, chart
//! series, CSV), experiments (detail, diff), facts, audits, digest, jobs, objective, git,
//! tokens, runs, the event log, the prompt inspector.

use super::{bad, conv, not_found, ts_s, Api, ApiErr, R};
use crate::model::{Comp, Direction, ExpStatus, GateStatus, LedgerRow};
use crate::paths::Ws;
use hk_proto::{self as p};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

// ---------- small readers ----------

/// Every JSON line of a file (malformed lines skipped).
pub fn read_values(path: &Path) -> Vec<Value> {
    crate::store::read_jsonl(path).unwrap_or_default()
}

/// The JSON lines in the last `max_bytes` of a file (the first, partial line is dropped).
pub fn tail_values(path: &Path, max_bytes: u64) -> Vec<Value> {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(path) else { return vec![] };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let start = len.saturating_sub(max_bytes);
    if f.seek(SeekFrom::Start(start)).is_err() {
        return vec![];
    }
    let mut buf = Vec::new();
    let _ = f.read_to_end(&mut buf);
    let text = String::from_utf8_lossy(&buf);
    let mut lines: Vec<&str> = text.lines().collect();
    if start > 0 && !lines.is_empty() {
        lines.remove(0);
    }
    lines.into_iter().filter_map(|l| serde_json::from_str(l).ok()).collect()
}

fn parse_t(s: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    chrono::DateTime::parse_from_rfc3339(s).ok().map(|t| t.with_timezone(&chrono::Utc))
}

/// Ledger rows, the last row per experiment, in first-seen order.
pub fn ledger_rows(ws: &Ws) -> Vec<LedgerRow> {
    let rows: Vec<LedgerRow> = crate::store::read_jsonl(&ws.ledger()).unwrap_or_default();
    let mut order: Vec<String> = vec![];
    let mut m: BTreeMap<String, LedgerRow> = BTreeMap::new();
    for r in rows {
        if !m.contains_key(&r.exp) {
            order.push(r.exp.clone());
        }
        m.insert(r.exp.clone(), r);
    }
    order.into_iter().filter_map(|e| m.remove(&e)).collect()
}

fn better(dir: Direction, a: f64, b: f64) -> bool {
    match dir {
        Direction::Max => a > b,
        Direction::Min => a < b,
    }
}

/// The best scored holdout.
pub fn best_of(rows: &[LedgerRow], c: &Comp) -> Option<f64> {
    rows.iter().filter(|r| r.status == ExpStatus::Scored).filter_map(|r| r.holdout).filter(|h| h.is_finite()).fold(None, |acc, h| match acc {
        Some(b) if !better(c.direction, h, b) => Some(b),
        _ => Some(h),
    })
}

fn dir_s(d: Direction) -> String {
    format!("{d:?}").to_lowercase()
}

pub(super) fn snake<T: serde::Serialize>(v: &T) -> String {
    serde_json::to_value(v).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_else(|| "unknown".into())
}

fn is_error_kind(k: &str) -> bool {
    k.ends_with("_error") || k.ends_with("_failed") || k == "loop_panic" || k == "tick_error"
}

// ---------- service ----------

pub fn hello(api: &Arc<Api>, hp: p::HelloParams) -> R<p::Hello> {
    if hp.proto != p::PROTO {
        return Err(ApiErr::new(hk_proto::codes::PROTO_MISMATCH, format!("protocol mismatch: client {}, supervisor {}; run `hk service upgrade`", hp.proto, p::PROTO)));
    }
    let exe = api.sup.hook_exe.lock().unwrap().clone();
    let same = hp.version == env!("CARGO_PKG_VERSION")
        && match (&hp.exe, &exe) {
            (Some(c), Some(e)) => Path::new(c) == e.as_path(),
            _ => true,
        };
    Ok(p::Hello {
        proto: p::PROTO,
        version: env!("CARGO_PKG_VERSION").into(),
        exe: exe.map(|e| e.display().to_string()),
        pid: std::process::id(),
        same_build: same,
        mode: if api.mode == super::Mode::Mock { p::ServiceMode::Mock } else { p::ServiceMode::Live },
        held: api.sup.held(),
        capabilities: p::METHODS.iter().map(|(m, _)| m.to_string()).collect(),
        build: Some(crate::build_id()),
        instance: crate::paths::instance(),
        home: Some(api.home.display().to_string()),
    })
}

pub fn status(api: &Arc<Api>) -> Value {
    let mut v = api.sup.status();
    v["held"] = json!(api.sup.held());
    v["mode"] = json!(if api.mode == super::Mode::Mock { "mock" } else { "live" });
    v["ops_running"] = json!(api.ops.running());
    v["subscribers"] = json!(api.bus.subscribers());
    v["last_seq"] = json!(api.bus.seq());
    v
}

// ---------- competitions ----------

fn activity(api: &Api) -> BTreeMap<String, crate::serve::Activity> {
    crate::serve::discover(&api.home, chrono::Utc::now())
}

fn activity_s(a: Option<&crate::serve::Activity>) -> (String, Option<String>) {
    match a {
        Some(crate::serve::Activity::Broken(why)) => ("broken".into(), Some(why.clone())),
        Some(a) => (snake(a), None),
        None => ("unknown".into(), None),
    }
}

/// "Since you last looked".
pub fn since(ws: &Ws, c: &Comp, rows: &[LedgerRow], open_gates: u32, meta: &p::CompMeta) -> p::SinceSeen {
    let Some(seen) = &meta.last_seen else {
        return p::SinceSeen { seen_at: None, runs: 0, cv_delta: None, gates_waiting: open_gates, errors: 0, line: if open_gates > 0 { format!("{open_gates} gate{} waiting", if open_gates == 1 { "" } else { "s" }) } else { String::new() } };
    };
    let t = parse_t(&seen.ts);
    let runs = rows.iter().filter(|r| t.map(|t| r.ts > t).unwrap_or(false)).count() as u32;
    let best_now = best_of(rows, c);
    let cv_delta = match (best_now, seen.best) {
        (Some(n), Some(o)) => Some(match c.direction {
            Direction::Max => n - o,
            Direction::Min => o - n,
        }),
        (Some(_), None) => None,
        _ => None,
    };
    let errors = tail_values(&ws.events(), 256 * 1024).iter().filter(|e| e["kind"].as_str().map(is_error_kind).unwrap_or(false)).filter(|e| e["ts"].as_str().and_then(parse_t).zip(t).map(|(a, b)| a > b).unwrap_or(false)).count() as u32;
    let mut parts = vec![];
    if runs > 0 {
        parts.push(format!("{runs} run{}", if runs == 1 { "" } else { "s" }));
    }
    if let Some(d) = cv_delta.filter(|d| d.abs() > 0.0) {
        parts.push(format!("{}{:.4} CV", if d > 0.0 { "+" } else { "" }, d));
    }
    if open_gates > 0 {
        parts.push(format!("{open_gates} gate{} waiting", if open_gates == 1 { "" } else { "s" }));
    }
    if errors > 0 {
        parts.push(format!("{errors} error{}", if errors == 1 { "" } else { "s" }));
    }
    p::SinceSeen { seen_at: Some(seen.ts.clone()), runs, cv_delta, gates_waiting: open_gates, errors, line: parts.join(" · ") }
}

pub fn comp_summary(api: &Api, slug: &str, acts: &BTreeMap<String, crate::serve::Activity>, running: &[String]) -> R<p::CompSummary> {
    let ws = api.ws(slug)?;
    let c = crate::ops::load_comp(&ws).map_err(ApiErr::from)?;
    let st = crate::context::load_state(&ws).unwrap_or_default();
    let rows = ledger_rows(&ws);
    let gates = crate::ops::gates(&ws).unwrap_or_default();
    let open: Vec<&crate::model::Gate> = gates.values().filter(|g| g.status == GateStatus::Open).collect();
    let veto_due = open.iter().filter(|g| g.kind == "plan_diff").filter_map(|g| g.data["due"].as_str().map(String::from)).min();
    let meta = api.meta.get(slug);
    let (act, broken) = activity_s(acts.get(slug));
    let day_ago = chrono::Utc::now() - chrono::Duration::hours(24);
    let tail = tail_values(&ws.events(), 256 * 1024);
    let errors_24h = tail.iter().filter(|e| e["kind"].as_str().map(is_error_kind).unwrap_or(false) && e["ts"].as_str().and_then(parse_t).map(|t| t > day_ago).unwrap_or(false)).count() as u32;
    let kickoff_stage = crate::kickoff::load_state(&ws).ok().flatten().map(|k| snake(&k.stage));
    let rev = super::rev_bytes(format!("{}{}{}{}{}", super::rev_file(&ws.comp_json()), super::rev_file(&ws.state_json()), super::rev_file(&ws.plan_json()), super::rev_file(&ws.gates()), api.meta.rev(slug)).as_bytes());
    Ok(p::CompSummary {
        slug: slug.into(),
        name: meta.display_name.clone().unwrap_or_else(|| slug.to_string()),
        competition: c.competition.clone(),
        activity: act,
        broken,
        running: running.iter().any(|s| s == slug),
        approved: c.approved,
        phase: st.phase.clone(),
        metric: c.metric.clone(),
        direction: dir_s(c.direction),
        scorer: snake(&c.scorer),
        deadline: c.final_deadline.clone().or_else(|| c.deadline.clone()),
        champion: st.champion.as_ref().map(|ch| p::ChampionView { exp: ch.exp.clone(), holdout: ch.holdout, lb: ch.lb }),
        top3_lb: st.frontier.top3_lb,
        experiments: rows.len() as u32,
        open_gates: open.len() as u32,
        errors_24h,
        veto_due,
        kickoff_stage,
        since: since(&ws, &c, &rows, open.len() as u32, &meta),
        oldest_gate: open.iter().map(|g| g.ts).min().map(|t| super::ts_s(&t)),
        pause_reason: st.paused.then(|| st.pause_reason.clone()).flatten(),
        // Which login an auth pause waits for: the last `auth_paused` event (serve::auth_pause).
        auth_which: (st.paused && st.pause_reason.as_deref() == Some("auth")).then(|| tail.iter().rev().find(|e| e["kind"] == "auth_paused").and_then(|e| e["data"]["which"].as_str().map(String::from))).flatten(),
        meta,
        rev,
    })
}

pub fn comp_list(api: &Arc<Api>, lp: p::CompListParams) -> R<p::CompList> {
    let acts = activity(api);
    let running = api.sup.running_slugs();
    let mut comps = vec![];
    for s in api.slugs() {
        match comp_summary(api, &s, &acts, &running) {
            Ok(c) if lp.include_archived || !c.meta.archived => comps.push(c),
            Ok(_) => {}
            Err(e) => comps.push(p::CompSummary { slug: s.clone(), name: s.clone(), activity: "broken".into(), broken: Some(e.msg), ..Default::default() }),
        }
    }
    comps.sort_by(|a, b| b.meta.pinned.cmp(&a.meta.pinned).then(a.meta.order.unwrap_or(i64::MAX).cmp(&b.meta.order.unwrap_or(i64::MAX))).then(a.slug.cmp(&b.slug)));
    Ok(p::CompList { comps, activity: acts.iter().map(|(k, v)| (k.clone(), serde_json::to_value(v).unwrap_or_default())).collect(), running, order_rev: api.meta.order_rev(&api.slugs()) })
}

pub fn comp_get(api: &Arc<Api>, s: p::Slug) -> R<p::CompDetail> {
    let ws = api.ws(&s.slug)?;
    let summary = comp_summary(api, &s.slug, &activity(api), &api.sup.running_slugs())?;
    let c = crate::ops::load_comp(&ws).map_err(ApiErr::from)?;
    let goal_block = if crate::objective::is_objective(&c) { crate::objective::goal_block(&ws, &c) } else { crate::context::goal_block(&ws, &c) }.unwrap_or_else(|e| format!("(goal block unavailable: {e:#})"));
    Ok(p::CompDetail {
        summary,
        // The score salt never leaves the service (workers may know it; clients never need it).
        comp: {
            let mut c: Value = crate::store::load_json(&ws.comp_json()).unwrap_or(Value::Null);
            if let Some(o) = c.get_mut("objective").and_then(Value::as_object_mut) {
                o.remove("score_salt");
            }
            c
        },
        state: crate::store::load_json(&ws.state_json()).unwrap_or(json!({})),
        plan: crate::store::load_json(&ws.plan_json()).unwrap_or_default(),
        mission_md: std::fs::read_to_string(ws.mission_md()).unwrap_or_default(),
        goal_block,
        revs: p::Revs { comp: super::rev_file(&ws.comp_json()), state: super::rev_file(&ws.state_json()), plan: super::rev_file(&ws.plan_json()), meta: api.meta.rev(&s.slug) },
    })
}

pub fn kickoff_get(api: &Arc<Api>, s: p::Slug) -> R<p::KickoffView> {
    crate::paths::validate_slug(&s.slug).map_err(|e| bad(format!("{e:#}")))?;
    let ws = Ws { slug: s.slug.clone(), root: api.home.join("comps").join(&s.slug) };
    let st = crate::kickoff::load_state(&ws).map_err(ApiErr::from)?.ok_or_else(|| not_found(format!("no kickoff for '{}'", s.slug)))?;
    let mut v: p::KickoffView = serde_json::from_value(crate::kickoff::state_view(&ws, &st))?;
    v.rev = super::rev_value(&st);
    Ok(v)
}

// ---------- gates, plan ----------

pub fn gate_list(api: &Arc<Api>, gp: p::GateListParams) -> R<p::GateList> {
    let slugs = match &gp.slug {
        Some(s) => vec![s.clone()],
        None => api.slugs().into_iter().filter(|s| !api.meta.get(s).archived).collect(),
    };
    let mut out = vec![];
    for s in slugs {
        let ws = api.ws(&s)?;
        let via = super::gates::attributions(&ws);
        for g in crate::ops::gates(&ws).map_err(ApiErr::from)?.values() {
            if gp.all || g.status == GateStatus::Open {
                out.push(super::gates::view(api, &ws, g, &via));
            }
        }
    }
    out.sort_by(|a, b| (a.status != "open").cmp(&(b.status != "open")).then(b.ts.cmp(&a.ts)));
    Ok(p::GateList { gates: out })
}

pub fn plan_get(api: &Arc<Api>, s: p::Slug) -> R<p::PlanView> {
    let ws = api.ws(&s.slug)?;
    let plan: p::Plan = crate::store::load_json(&ws.plan_json()).unwrap_or_default();
    let pending = crate::ops::gates(&ws)
        .map_err(ApiErr::from)?
        .values()
        .filter(|g| g.kind == "plan_diff" && g.status == GateStatus::Open)
        .map(|g| {
            let d = &g.data["diff"];
            p::PlanDiffView {
                gate: g.id.clone(),
                due: g.data["due"].as_str().map(String::from),
                proposed: serde_json::from_value(d["proposed"].clone()).unwrap_or_default(),
                rationale: d["rationale"].as_str().unwrap_or("").into(),
                expected_gain: d["expected_gain"].as_str().unwrap_or("").into(),
                evidence: serde_json::from_value(d["evidence"].clone()).unwrap_or_default(),
            }
        })
        .collect();
    Ok(p::PlanView { slug: s.slug, plan, pending, rev: super::rev_file(&ws.plan_json()) })
}

// ---------- ideas, tombstones, directions ----------

pub fn idea_view(i: &crate::model::Idea) -> R<p::Idea> {
    let mut v: p::Idea = conv(i)?;
    v.rev = super::rev_value(i);
    Ok(v)
}

pub fn ideas_list(api: &Arc<Api>, ip: p::IdeasListParams) -> R<p::IdeasList> {
    let ws = api.ws(&ip.slug)?;
    let ideas = crate::ideas::list(&ws).map_err(ApiErr::from)?;
    let ideas = ideas.iter().filter(|i| ip.all || matches!(i.status, crate::model::IdeaStatus::Queued | crate::model::IdeaStatus::Running)).map(idea_view).collect::<R<Vec<_>>>()?;
    Ok(p::IdeasList { ideas })
}

pub fn tombstones_list(api: &Arc<Api>, tp: p::TombstonesParams) -> R<p::TombstoneList> {
    let ws = api.ws(&tp.slug)?;
    let t = if tp.all { crate::ideas::tombstones_all(&ws) } else { crate::ideas::tombstones(&ws) }.map_err(ApiErr::from)?;
    Ok(p::TombstoneList { tombstones: conv(&t)? })
}

pub fn directions_list(api: &Arc<Api>, s: p::Slug) -> R<p::DirectionsList> {
    let ws = api.ws(&s.slug)?;
    let d = crate::directions::list(&ws).map_err(ApiErr::from)?;
    Ok(p::DirectionsList { directions: d.iter().map(direction_view).collect::<R<_>>()?, rev: super::rev_file(&crate::directions::path(&ws)) })
}

/// A direction with its own revision (`expect_rev` of `directions.edit|retire`).
pub fn direction_view(d: &crate::model::UserDirection) -> R<p::Direction> {
    let mut v: p::Direction = conv(d)?;
    v.rev = super::rev_value(d);
    Ok(v)
}

// ---------- the ledger ----------

struct Joins {
    lb: BTreeMap<String, f64>,
    audit: BTreeMap<String, (String, bool)>,
    family: BTreeMap<String, String>,
    commit: BTreeMap<String, String>,
}

fn joins(ws: &Ws) -> Joins {
    let st = crate::context::load_state(ws).unwrap_or_default();
    let mut lb: BTreeMap<String, f64> = st.transfer.iter().map(|t| (t.exp.clone(), t.lb)).collect();
    if let Some(c) = &st.champion {
        if let Some(l) = c.lb {
            lb.entry(c.exp.clone()).or_insert(l);
        }
    }
    let mut audit = BTreeMap::new();
    for a in read_values(&ws.root.join("audits.jsonl")) {
        let v = &a["verdict"];
        if let Some(e) = v["exp"].as_str() {
            let verdict = v["verdict"].as_str().unwrap_or("?").to_string();
            let leak = v["leakage"].as_str().map(|l| l != "none").unwrap_or(false);
            let claims_bad = v["claims_ok"].as_bool() == Some(false);
            let flagged = leak || claims_bad || !matches!(verdict.as_str(), "ok" | "valid" | "confirmed" | "accept" | "pass");
            audit.insert(e.to_string(), (verdict, flagged));
        }
    }
    let family = read_values(&ws.root.join("analysis.jsonl")).into_iter().filter_map(|a| Some((a["exp"].as_str()?.to_string(), a["family"].as_str()?.to_string()))).collect();
    let commit = read_values(&ws.root.join("commits.jsonl")).into_iter().filter_map(|c| Some((c["exp"].as_str()?.to_string(), c["sha"].as_str()?.to_string()))).collect();
    Joins { lb, audit, family, commit }
}

fn row_value(r: &LedgerRow, j: &Joins) -> Value {
    let mut v = serde_json::to_value(r).unwrap_or(json!({}));
    let o = v.as_object_mut().unwrap();
    o.insert("ts".into(), json!(ts_s(&r.ts)));
    o.insert("lb".into(), json!(j.lb.get(&r.exp)));
    o.insert("audit".into(), json!(j.audit.get(&r.exp).map(|a| a.0.clone())));
    o.insert("audit_flagged".into(), json!(j.audit.get(&r.exp).map(|a| a.1).unwrap_or(false)));
    o.insert("commit".into(), json!(j.commit.get(&r.exp)));
    if r.family.is_none() {
        o.insert("family".into(), json!(j.family.get(&r.exp)));
    }
    o.insert("cost_usd".into(), json!(r.usage.cost_usd));
    o.insert("output_tokens".into(), json!(r.usage.output_tokens));
    v
}

fn matches(v: &Value, f: &p::LedgerFilter, now: chrono::DateTime<chrono::Utc>) -> bool {
    let status = v["status"].as_str().unwrap_or("");
    if !f.status.is_empty() && !f.status.iter().any(|s| s == status) {
        return false;
    }
    if f.champions && v["champion"] != json!(true) {
        return false;
    }
    if f.failed && status == "scored" {
        return false;
    }
    if f.audit_flagged && v["audit_flagged"] != json!(true) {
        return false;
    }
    if let Some(h) = f.hours {
        let t = v["ts"].as_str().and_then(parse_t);
        if t.map(|t| (now - t).num_seconds() as f64 > h * 3600.0).unwrap_or(true) {
            return false;
        }
    }
    if let Some(fam) = &f.family {
        if !v["family"].as_str().map(|x| x == fam || x.starts_with(&format!("{fam}/"))).unwrap_or(false) {
            return false;
        }
    }
    if let Some(t) = &f.text {
        let t = t.to_lowercase();
        if !["exp", "idea", "notes", "failure"].iter().any(|k| v[*k].as_str().map(|s| s.to_lowercase().contains(&t)).unwrap_or(false)) {
            return false;
        }
    }
    true
}

fn cmp_values(a: &Value, b: &Value) -> std::cmp::Ordering {
    use std::cmp::Ordering::*;
    match (a, b) {
        (Value::Null, Value::Null) => Equal,
        (Value::Null, _) => Greater,
        (_, Value::Null) => Less,
        (Value::Number(x), Value::Number(y)) => x.as_f64().unwrap_or(0.0).partial_cmp(&y.as_f64().unwrap_or(0.0)).unwrap_or(Equal),
        (Value::Bool(x), Value::Bool(y)) => x.cmp(y),
        _ => a.as_str().unwrap_or("").cmp(b.as_str().unwrap_or("")),
    }
}

fn columns(want: &[String]) -> R<Vec<String>> {
    if want.is_empty() {
        return Ok(p::LEDGER_COLUMNS.iter().map(|s| s.to_string()).collect());
    }
    let mut cols = vec!["exp".to_string()];
    for c in want {
        if !p::LEDGER_COLUMNS.contains(&c.as_str()) {
            return Err(bad(format!("unknown ledger column '{c}'")));
        }
        if !cols.contains(c) {
            cols.push(c.clone());
        }
    }
    Ok(cols)
}

/// Filtered and sorted rows (full values).
fn query_rows(ws: &Ws, f: &p::LedgerFilter, sort: &Option<p::LedgerSort>) -> R<Vec<Value>> {
    let j = joins(ws);
    let now = chrono::Utc::now();
    let mut rows: Vec<Value> = ledger_rows(ws).iter().map(|r| row_value(r, &j)).filter(|v| matches(v, f, now)).collect();
    match sort {
        Some(s) => {
            if !p::LEDGER_COLUMNS.contains(&s.column.as_str()) {
                return Err(bad(format!("unknown ledger column '{}'", s.column)));
            }
            rows.sort_by(|a, b| {
                let o = cmp_values(&a[&s.column], &b[&s.column]);
                // Nulls stay last either way.
                if s.desc && !a[&s.column].is_null() && !b[&s.column].is_null() { o.reverse() } else { o }
            });
        }
        None => rows.reverse(),
    }
    Ok(rows)
}

fn project(v: &Value, cols: &[String]) -> Map<String, Value> {
    cols.iter().map(|c| (c.clone(), v.get(c).cloned().unwrap_or(Value::Null))).collect()
}

fn cursor_of(s: &Option<String>) -> R<usize> {
    match s {
        None => Ok(0),
        Some(c) => c.strip_prefix("o:").and_then(|n| n.parse().ok()).ok_or_else(|| bad(format!("bad cursor '{c}'"))),
    }
}

pub fn ledger_query(api: &Arc<Api>, q: p::LedgerQueryParams) -> R<p::LedgerPage> {
    let ws = api.ws(&q.slug)?;
    let c = crate::ops::load_comp(&ws).map_err(ApiErr::from)?;
    let cols = columns(&q.columns)?;
    let rows = query_rows(&ws, &q.filter, &q.sort)?;
    let start = cursor_of(&q.cursor)?;
    let limit = q.limit.unwrap_or(200).clamp(1, 5000);
    let total = rows.len();
    let page: Vec<p::LedgerRow> = rows.iter().skip(start).take(limit).map(|v| serde_json::from_value(Value::Object(project(v, &cols))).unwrap_or_default()).collect();
    let next = (start + page.len() < total).then(|| format!("o:{}", start + page.len()));
    let st = crate::context::load_state(&ws).unwrap_or_default();
    Ok(p::LedgerPage { rows: page, total, next_cursor: next, columns: cols, direction: dir_s(c.direction), champion: st.champion.map(|ch| p::ChampionView { exp: ch.exp, holdout: ch.holdout, lb: ch.lb }), rev: super::rev_file(&ws.ledger()) })
}

fn csv_cell(v: &Value, sep: char) -> String {
    let s = match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    };
    if sep == '\t' {
        return s.replace(['\t', '\n', '\r'], " ");
    }
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s
    }
}

pub fn ledger_export(api: &Arc<Api>, q: p::LedgerExportParams) -> R<p::LedgerExport> {
    let ws = api.ws(&q.slug)?;
    let cols = columns(&q.columns)?;
    let sep = match q.format.as_deref().unwrap_or("csv") {
        "csv" => ',',
        "tsv" => '\t',
        other => return Err(bad(format!("format: csv | tsv, not {other}"))),
    };
    let rows = query_rows(&ws, &q.filter, &q.sort)?;
    let mut out = cols.join(&sep.to_string());
    out.push('\n');
    for r in &rows {
        out.push_str(&cols.iter().map(|c| csv_cell(&r[c], sep)).collect::<Vec<_>>().join(&sep.to_string()));
        out.push('\n');
    }
    Ok(p::LedgerExport { text: out, rows: rows.len(), filename: format!("{}-ledger.{}", ws.slug, if sep == ',' { "csv" } else { "tsv" }) })
}

pub fn ledger_series(api: &Arc<Api>, sp: p::SeriesParams) -> R<p::Series> {
    let ws = api.ws(&sp.slug)?;
    let c = crate::ops::load_comp(&ws).map_err(ApiErr::from)?;
    let st = crate::context::load_state(&ws).unwrap_or_default();
    let since = match sp.range.as_deref().unwrap_or("all") {
        "24h" => Some(chrono::Utc::now() - chrono::Duration::hours(24)),
        "7d" => Some(chrono::Utc::now() - chrono::Duration::days(7)),
        "all" => None,
        other => return Err(bad(format!("range: 24h | 7d | all, not {other}"))),
    };
    let inr = |t: &chrono::DateTime<chrono::Utc>| since.map(|s| *t >= s).unwrap_or(true);
    let j = joins(&ws);
    let rows = ledger_rows(&ws);
    let points = rows.iter().filter(|r| inr(&r.ts)).map(|r| p::SeriesPoint { exp: r.exp.clone(), ts: ts_s(&r.ts), holdout: r.holdout, status: snake(&r.status), champion: r.champion, family: r.family.clone().or_else(|| j.family.get(&r.exp).cloned()) }).collect();
    // Best so far over scored rows, as a step line (a point only where it improves).
    let mut best: Vec<p::StepPoint> = vec![];
    let mut cur: Option<f64> = None;
    let mut sorted: Vec<&LedgerRow> = rows.iter().filter(|r| r.status == ExpStatus::Scored && r.holdout.map(|h| h.is_finite()).unwrap_or(false)).collect();
    sorted.sort_by_key(|r| r.ts);
    for r in sorted {
        let h = r.holdout.unwrap();
        if cur.map(|b| better(c.direction, h, b)).unwrap_or(true) {
            cur = Some(h);
            if inr(&r.ts) {
                best.push(p::StepPoint { ts: ts_s(&r.ts), value: h, exp: r.exp.clone() });
            }
        }
    }
    let lb = st.transfer.iter().filter(|t| inr(&t.ts)).map(|t| p::LbPoint { exp: t.exp.clone(), ts: ts_s(&t.ts), lb: t.lb, holdout: Some(t.holdout) }).collect();
    // The events log: scanned once per change of its files (super::glance), not per call.
    let ev = super::glance::events_digest(&ws);
    let markers = ev.markers.iter().filter(|(t, _)| t.map(|t| inr(&t)).unwrap_or(true)).map(|(_, m)| m.clone()).collect();
    let steps = |v: &[(chrono::DateTime<chrono::Utc>, f64)]| -> Vec<p::StepPoint> {
        // The value in force at the window's start, then every change inside it.
        let mut out: Vec<p::StepPoint> = vec![];
        let mut before: Option<&(chrono::DateTime<chrono::Utc>, f64)> = None;
        for x in v {
            if inr(&x.0) {
                if out.is_empty() {
                    if let Some(b) = before {
                        out.push(p::StepPoint { ts: ts_s(&since.unwrap_or(b.0)), value: b.1, exp: String::new() });
                    }
                }
                if out.last().map(|l| l.value) != Some(x.1) {
                    out.push(p::StepPoint { ts: ts_s(&x.0), value: x.1, exp: String::new() });
                }
            } else {
                before = Some(x);
            }
        }
        if out.is_empty() {
            if let Some(b) = before {
                out.push(p::StepPoint { ts: ts_s(&since.unwrap_or(b.0)), value: b.1, exp: String::new() });
            }
        }
        out
    };
    let tasks = if c.objective.is_some() { super::glance::task_steps(&ws) } else { BTreeMap::new() };
    Ok(p::Series {
        slug: sp.slug,
        direction: dir_s(c.direction),
        metric: c.metric.clone(),
        points,
        best,
        lb,
        paused: ev.paused.clone(),
        suspended: ev.suspended.clone(),
        markers,
        top3_lb: st.frontier.top3_lb,
        frontier: steps(&ev.frontier),
        public_claims: steps(&ev.claims),
        target: c.target_score,
        tasks,
    })
}

// ---------- experiments ----------

fn solution_of(ws: &Ws, exp: &str) -> Option<String> {
    crate::paths::validate_slug(exp).ok()?;
    let p = ws.exp_dir(exp).join("solution.py");
    let meta = std::fs::metadata(&p).ok()?;
    if meta.len() > 512 * 1024 {
        return Some(format!("(solution.py is {} bytes; not shown)", meta.len()));
    }
    std::fs::read_to_string(p).ok()
}

fn exp_ok(exp: &str) -> R<()> {
    crate::paths::validate_slug(exp).map_err(|_| bad(format!("'{exp}' is not an experiment id")))
}

pub fn exp_get(api: &Arc<Api>, ep: p::ExpParams) -> R<p::ExpDetail> {
    let ws = api.ws(&ep.slug)?;
    exp_ok(&ep.exp)?;
    let j = joins(&ws);
    let rows = ledger_rows(&ws);
    let r = rows.iter().find(|r| r.exp == ep.exp).ok_or_else(|| not_found(format!("{} not in the ledger", ep.exp)))?;
    let row: p::LedgerRow = serde_json::from_value(row_value(r, &j))?;
    let ideas = crate::ideas::list(&ws).unwrap_or_default();
    let idea = ideas.iter().find(|i| i.exp.as_deref() == Some(&ep.exp)).map(super::views::idea_view).transpose()?;
    let audits = read_values(&ws.root.join("audits.jsonl")).into_iter().filter(|a| a["verdict"]["exp"].as_str() == Some(&ep.exp)).collect();
    let analysis = read_values(&ws.root.join("analysis.jsonl")).into_iter().rev().find(|a| a["exp"].as_str() == Some(&ep.exp));
    let jobs = read_values(&ws.jobs()).into_iter().filter(|j| j["exp"].as_str() == Some(&ep.exp)).collect();
    let runs = runs_of(&ws).into_iter().filter(|r| r.exp.as_deref() == Some(&ep.exp)).collect();
    let card = crate::store::load_json::<Value>(&ws.cards_dir().join(format!("{}.json", ep.exp))).ok();
    let checks = crate::ops::load_comp(&ws).map(|c| crate::checks::for_exp(&ws, &c, &row, card.as_ref())).unwrap_or_default();
    Ok(p::ExpDetail { commit: j.commit.get(&ep.exp).cloned(), row, card, idea, audits, analysis, jobs, runs, solution: solution_of(&ws, &ep.exp), checks })
}

/// A unified diff (LCS; 3 lines of context). Files over 4000 lines each are shown whole.
pub fn unified_diff(a: &str, b: &str, name_a: &str, name_b: &str) -> (String, u32, u32) {
    let x: Vec<&str> = a.lines().collect();
    let y: Vec<&str> = b.lines().collect();
    let (n, m) = (x.len(), y.len());
    // ops: (tag, line) with tag ' ', '-', '+'
    let mut ops: Vec<(char, &str)> = vec![];
    if n * m > 16_000_000 {
        ops.extend(x.iter().map(|l| ('-', *l)));
        ops.extend(y.iter().map(|l| ('+', *l)));
    } else {
        let mut dp = vec![vec![0u32; m + 1]; n + 1];
        for i in (0..n).rev() {
            for k in (0..m).rev() {
                dp[i][k] = if x[i] == y[k] { dp[i + 1][k + 1] + 1 } else { dp[i + 1][k].max(dp[i][k + 1]) };
            }
        }
        let (mut i, mut k) = (0, 0);
        while i < n && k < m {
            if x[i] == y[k] {
                ops.push((' ', x[i]));
                i += 1;
                k += 1;
            } else if dp[i + 1][k] >= dp[i][k + 1] {
                ops.push(('-', x[i]));
                i += 1;
            } else {
                ops.push(('+', y[k]));
                k += 1;
            }
        }
        ops.extend(x[i..].iter().map(|l| ('-', *l)));
        ops.extend(y[k..].iter().map(|l| ('+', *l)));
    }
    let added = ops.iter().filter(|o| o.0 == '+').count() as u32;
    let removed = ops.iter().filter(|o| o.0 == '-').count() as u32;
    if added == 0 && removed == 0 {
        return (String::new(), 0, 0);
    }
    // Hunks with 3 lines of context.
    const C: usize = 3;
    let changed: Vec<usize> = ops.iter().enumerate().filter(|(_, o)| o.0 != ' ').map(|(i, _)| i).collect();
    let mut out = format!("--- {name_a}\n+++ {name_b}\n");
    let mut idx = 0;
    while idx < changed.len() {
        let start = changed[idx].saturating_sub(C);
        let mut end = (changed[idx] + C + 1).min(ops.len());
        idx += 1;
        while idx < changed.len() && changed[idx] <= end + C {
            end = (changed[idx] + C + 1).min(ops.len());
            idx += 1;
        }
        let a0 = ops[..start].iter().filter(|o| o.0 != '+').count();
        let b0 = ops[..start].iter().filter(|o| o.0 != '-').count();
        let al = ops[start..end].iter().filter(|o| o.0 != '+').count();
        let bl = ops[start..end].iter().filter(|o| o.0 != '-').count();
        out.push_str(&format!("@@ -{},{} +{},{} @@\n", a0 + 1, al, b0 + 1, bl));
        for (t, l) in &ops[start..end] {
            out.push(*t);
            out.push_str(l);
            out.push('\n');
        }
    }
    (out, added, removed)
}

pub fn exp_diff(api: &Arc<Api>, dp: p::ExpDiffParams) -> R<p::ExpDiff> {
    let ws = api.ws(&dp.slug)?;
    exp_ok(&dp.exp)?;
    let rows = ledger_rows(&ws);
    let against = match &dp.against {
        Some(a) => Some(a.clone()),
        None => rows.iter().find(|r| r.exp == dp.exp).ok_or_else(|| not_found(format!("{} not in the ledger", dp.exp)))?.parent.clone(),
    };
    if let Some(a) = &against {
        exp_ok(a)?;
    }
    let b = solution_of(&ws, &dp.exp).ok_or_else(|| not_found(format!("no solution.py kept for {}", dp.exp)))?;
    let a = against.as_ref().and_then(|a| solution_of(&ws, a)).unwrap_or_default();
    let name_a = against.as_ref().map(|a| format!("{a}/solution.py")).unwrap_or_else(|| "/dev/null".into());
    let (diff, added, removed) = unified_diff(&a, &b, &name_a, &format!("{}/solution.py", dp.exp));
    let j = joins(&ws);
    Ok(p::ExpDiff { exp: dp.exp.clone(), commit: j.commit.get(&dp.exp).cloned(), against_commit: against.as_ref().and_then(|a| j.commit.get(a).cloned()), against, diff, added, removed })
}

// ---------- facts, audits, digest ----------

pub fn facts_list(api: &Arc<Api>, fp: p::FactsParams) -> R<p::FactsList> {
    let ws = api.ws(&fp.slug)?;
    let facts = crate::facts::all(&ws).map_err(ApiErr::from)?;
    let facts = facts.iter().filter(|f| fp.all || f.status == crate::facts::FactStatus::Active).map(|f| serde_json::to_value(f).unwrap_or_default()).collect();
    Ok(p::FactsList { facts })
}

pub fn audits_list(api: &Arc<Api>, ap: p::AuditsParams) -> R<p::AuditsList> {
    let ws = api.ws(&ap.slug)?;
    let mut audits: Vec<Value> = read_values(&ws.root.join("audits.jsonl")).into_iter().filter(|a| ap.exp.as_ref().map(|e| a["verdict"]["exp"].as_str() == Some(e)).unwrap_or(true)).collect();
    audits.reverse();
    Ok(p::AuditsList { audits })
}

pub fn digest_get(api: &Arc<Api>, s: p::Slug) -> R<p::Digest> {
    let ws = api.ws(&s.slug)?;
    Ok(p::Digest { slug: s.slug, markdown: crate::digest::build(&ws).map_err(ApiErr::from)? })
}

// ---------- Kaggle ----------

pub fn jobs_list(api: &Arc<Api>, jp: p::JobsParams) -> R<p::JobsList> {
    let ws = api.ws(&jp.slug)?;
    let mut jobs: Vec<Value> = read_values(&ws.jobs()).into_iter().filter(|j| jp.exp.as_ref().map(|e| j["exp"].as_str() == Some(e)).unwrap_or(true)).collect();
    jobs.reverse();
    jobs.truncate(jp.limit.unwrap_or(200));
    let pending = crate::step::pending_latest(&ws).unwrap_or_default().into_iter().filter(|p| p.status == crate::model::PendingStatus::Pending).map(|p| serde_json::to_value(p).unwrap_or_default()).collect();
    Ok(p::JobsList { jobs, pending })
}

fn objective_ws(api: &Api, slug: &str) -> R<(Ws, Comp)> {
    let ws = api.ws(slug)?;
    let c = crate::ops::load_comp(&ws).map_err(ApiErr::from)?;
    if !crate::objective::is_objective(&c) {
        return Err(bad(format!("{slug} is not an exact_objective competition")));
    }
    Ok((ws, c))
}

pub fn objective_status(api: &Arc<Api>, s: p::Slug) -> R<p::ObjectiveStatus> {
    let (ws, c) = objective_ws(api, &s.slug)?;
    let fl = crate::objstep::in_flight(&ws).map_err(ApiErr::from)?;
    Ok(p::ObjectiveStatus {
        goal_block: crate::objective::goal_block(&ws, &c).map_err(ApiErr::from)?,
        in_flight: fl.iter().map(|m| json!({"exp": m.exp, "task": m.obj.as_ref().map(|o| o.task.clone()), "stage": m.obj.as_ref().map(|o| o.stage.clone())})).collect(),
        lib: crate::toolib::load(&ws).into_values().map(|e| p::LibTool { name: e.name, about: e.about, exp: e.exp }).collect(),
        dead_ends: dead_ends(&ws)?,
        spend: Some(crate::charge::load_rollup(&ws.root)).filter(|r| r.total.runs > 0).map(|r| r.line()),
    })
}

/// Dead ends shown with the objective status (the rest: the tombstones list).
const DEAD_ENDS: usize = 12;

/// Active worker tombstones, newest first.
fn dead_ends(ws: &Ws) -> R<Vec<p::DeadEnd>> {
    let mut t: Vec<_> = crate::ideas::tombstones(ws).map_err(ApiErr::from)?.into_iter().filter(|t| t.source == "worker").collect();
    t.sort_by(|a, b| b.ts.cmp(&a.ts));
    Ok(t.into_iter().take(DEAD_ENDS).map(|t| p::DeadEnd { exp: t.evidence.first().cloned().unwrap_or_default(), claim: t.claim, ts: ts_s(&t.ts) }).collect())
}

pub fn objective_bank(api: &Arc<Api>, op: p::ObjectiveParams) -> R<p::Bank> {
    let (ws, c) = objective_ws(api, &op.slug)?;
    let champs = crate::objective::champions(&ws).map_err(ApiErr::from)?;
    let refs = c.objective.as_ref().map(|o| o.reference_costs.clone()).unwrap_or_default();
    let rows = crate::objective::bank_latest(&ws)
        .map_err(ApiErr::from)?
        .into_iter()
        .filter(|r| op.task.as_ref().map(|t| *t == r.task).unwrap_or(true))
        .map(|r| p::BankRow {
            champion: champs.get(&r.task).map(|c| c.sha256 == r.sha256).unwrap_or(false),
            ratio: refs.get(&r.task).map(|re| re / r.cost_score),
            task: r.task.clone(),
            sha256: r.sha256.clone(),
            cost_score: r.cost_score,
            cost_audit_worst: r.cost_audit_worst,
            salts_passed: r.salts_passed,
            salts_total: r.salts_total,
            status: snake(&r.status),
            source: r.source.label(),
            licence: r.licence.clone(),
        })
        .collect();
    let (overall, _) = crate::objective::overall(&ws, &c).map_err(ApiErr::from)?;
    Ok(p::Bank { rows, overall })
}

// ---------- git, tokens ----------

pub fn git_status(api: &Arc<Api>, s: p::Slug) -> R<p::GitStatus> {
    let ws = api.ws(&s.slug)?;
    let mut commits = read_values(&ws.root.join("commits.jsonl"));
    commits.reverse();
    commits.truncate(20);
    let last_push = crate::store::load_json::<Value>(&ws.root.join("git_push.json")).ok();
    Ok(match crate::gitsync::load(&ws).map_err(ApiErr::from)? {
        None => p::GitStatus { linked: false, commits, last_push, ..Default::default() },
        Some(c) => p::GitStatus { linked: true, remote: Some(c.remote), branch: Some(c.branch), prefix: Some(c.prefix), push_every_min: Some(c.push_every_min), last_push, commits },
    })
}

pub fn tokens_report(api: &Arc<Api>, tp: p::TokensParams) -> R<p::TokensReport> {
    let ws = api.ws(&tp.slug)?;
    let rep = crate::tokens::collect(&ws).map_err(ApiErr::from)?;
    // Spend vs gain (charge.rs); the weight samples live in the harness home above `comps/`.
    let home = ws.root.parent().and_then(|p| p.parent()).map(|p| p.to_path_buf()).unwrap_or_else(crate::paths::hk_home);
    let spend = crate::charge::report(&ws, &home, &rep.runs).map_err(ApiErr::from)?;
    let mut report = serde_json::to_value(&rep)?;
    report["spend"] = serde_json::to_value(&spend)?;
    let text = format!("{}\n\n{}", crate::tokens::render(&rep), crate::charge::render(&spend));
    let mut out = p::TokensReport { report, text, baseline_saved: false, regressions: None };
    if tp.save_baseline {
        if api.mode == super::Mode::Mock {
            return Err(super::not_allowed("the mock server is read-only"));
        }
        let b = crate::tokens::baseline_of(&rep).ok_or_else(|| bad("no scored experiments: nothing to baseline"))?;
        crate::store::save_json(&crate::tokens::baseline_path(&ws), &b).map_err(ApiErr::from)?;
        out.baseline_saved = true;
    }
    if tp.check {
        let b: crate::tokens::Baseline = crate::store::load_json(&crate::tokens::baseline_path(&ws)).map_err(|_| not_found("no token baseline saved"))?;
        out.regressions = Some(crate::tokens::check_regression(&rep, &b).err().unwrap_or_default());
    }
    Ok(out)
}

// ---------- runs, the event log ----------

pub fn runs_of(ws: &Ws) -> Vec<p::RunInfo> {
    let now = std::time::SystemTime::now();
    crate::tokens::transcripts(ws)
        .into_iter()
        .filter_map(|(run, path)| {
            let md = std::fs::metadata(&path).ok()?;
            let modified = md.modified().ok()?;
            let (role, exp) = crate::tokens::role_of(&run);
            let (started, ended) = super::transcript::run_times(&run, &path);
            Some(p::RunInfo { started, ended, bytes: md.len(), modified: ts_s(&chrono::DateTime::<chrono::Utc>::from(modified)), live: now.duration_since(modified).map(|d| d.as_secs() < 60).unwrap_or(true), run, role, exp })
        })
        .collect()
}

pub fn runs_list(api: &Arc<Api>, s: p::Slug) -> R<p::RunsList> {
    let ws = api.ws(&s.slug)?;
    let mut runs = runs_of(&ws);
    runs.sort_by(|a, b| b.modified.cmp(&a.modified));
    Ok(p::RunsList { runs })
}

pub fn events_query(api: &Arc<Api>, q: p::EventsQueryParams) -> R<p::EventsPage> {
    let slugs = match &q.slug {
        Some(s) => {
            api.ws(s)?;
            vec![s.clone()]
        }
        None => api.slugs(),
    };
    let since = q.since.as_deref().map(|s| parse_t(s).ok_or_else(|| bad(format!("'{s}' is not an RFC 3339 time")))).transpose()?;
    let until = q.until.as_deref().map(|s| parse_t(s).ok_or_else(|| bad(format!("'{s}' is not an RFC 3339 time")))).transpose()?;
    let text = q.text.as_ref().map(|t| t.to_lowercase());
    let mut all: Vec<(chrono::DateTime<chrono::Utc>, p::LogEvent)> = vec![];
    for s in slugs {
        let ws = api.ws(&s)?;
        let evs: Vec<Value> = match since {
            Some(t) => crate::events::read_since(&ws, t),
            None => crate::events::read_all(&ws),
        };
        for e in evs {
            let Some(t) = e["ts"].as_str().and_then(parse_t) else { continue };
            let kind = e["kind"].as_str().unwrap_or("").to_string();
            if !q.kinds.is_empty() && !q.kinds.contains(&kind) {
                continue;
            }
            if since.map(|x| t < x).unwrap_or(false) || until.map(|x| t > x).unwrap_or(false) {
                continue;
            }
            if let Some(tx) = &text {
                if !kind.to_lowercase().contains(tx) && !e["data"].to_string().to_lowercase().contains(tx) {
                    continue;
                }
            }
            all.push((t, p::LogEvent { slug: s.clone(), ts: e["ts"].as_str().unwrap_or("").into(), kind, data: e["data"].clone() }));
        }
    }
    all.sort_by(|a, b| b.0.cmp(&a.0));
    let start = cursor_of(&q.cursor)?;
    let limit = q.limit.unwrap_or(200).clamp(1, 5000);
    let total = all.len();
    let events: Vec<p::LogEvent> = all.into_iter().skip(start).take(limit).map(|x| x.1).collect();
    let next = (start + events.len() < total).then(|| format!("o:{}", start + events.len()));
    Ok(p::EventsPage { events, total, next_cursor: next })
}

// ---------- the prompt inspector, Python ----------

pub fn debug_context(api: &Arc<Api>, dp: p::DebugContextParams) -> R<p::DebugContext> {
    if dp.role != "experimenter" {
        return Err(bad("only the experimenter role can be inspected"));
    }
    let ws = api.ws(&dp.slug)?;
    let comp = crate::ops::load_comp(&ws).map_err(ApiErr::from)?;
    let exp = "e9999";
    let idea = dp.idea.unwrap_or_else(|| "baseline: a simple, robust model".into());
    let brief = crate::context::experimenter_brief(&ws, &comp, exp, &idea, dp.parent.as_deref()).map_err(ApiErr::from)?;
    let sock = crate::paths::runtime_dir().join(format!("{}-{exp}.sock", ws.slug));
    let spec = crate::step::worker_spec(&ws, &comp, exp, brief.clone(), &sock, 0).map_err(ApiErr::from)?;
    let (prog, args) = crate::engine::build_command(&spec, "<session-uuid>");
    Ok(p::DebugContext { approx_tokens: (spec.system_prompt.len() + brief.len()) / 4, system_prompt: spec.system_prompt.clone(), brief, command: format!("{prog} {}", args.join(" ")) })
}

pub fn py_show() -> p::PyInfo {
    match crate::py::resolve() {
        Some(py) => p::PyInfo { python: Some(py.python.display().to_string()), binds: py.binds.iter().map(|(a, b)| (a.display().to_string(), b.display().to_string())).collect() },
        None => p::PyInfo::default(),
    }
}
