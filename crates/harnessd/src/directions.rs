//! User directions (docs/serve-kickoff.md B, "What the kickoff produces").
//!
//! `directions.jsonl` keeps the user's words verbatim; a model only classifies each one, and code
//! enforces it by class:
//! - constraint → compiled into enforced settings in `comp.json` (autonomy, policy, sources);
//! - avoid → a user tombstone, refused at the server-side idea gate;
//! - idea → a user idea in the reserved share;
//! - preference → advisory text.
//!
//! At most [`MAX_ACTIVE`] active directions and [`MAX_TOKENS`] tokens. They go into the
//! cache-stable system suffix of the strategist, the fresh-eyes strategist and the auditor.
//! Agents never write them (no MCP tool touches this file) and plan diffs can't change them.

use crate::model::*;
use crate::paths::Ws;
use crate::store;
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;

pub const MAX_ACTIVE: usize = 12;
pub const MAX_TOKENS: usize = 600;
/// A preference with no linked idea or experiment after this many days escalates.
pub const STALE_DAYS: i64 = 7;

pub fn path(ws: &Ws) -> PathBuf {
    ws.root.join("directions.jsonl")
}

pub fn checks_path(ws: &Ws) -> PathBuf {
    ws.root.join("directions_checks.jsonl")
}

fn num(id: &str) -> u32 {
    id.trim_start_matches('D').parse().unwrap_or(0)
}

/// Latest row per id, ordered by number.
pub fn list(ws: &Ws) -> Result<Vec<UserDirection>> {
    let rows: Vec<UserDirection> = store::read_jsonl(&path(ws))?;
    let mut m: BTreeMap<u32, UserDirection> = BTreeMap::new();
    for r in rows {
        m.insert(num(&r.id), r);
    }
    Ok(m.into_values().collect())
}

pub fn active(ws: &Ws) -> Result<Vec<UserDirection>> {
    Ok(list(ws)?.into_iter().filter(|d| d.status == "active").collect())
}

/// Rough token count (about 4 characters per token).
pub fn approx_tokens(s: &str) -> usize {
    s.chars().count().div_ceil(4)
}

/// Caps on the active set after adding `text` (replacing `replacing`, for an edit).
pub fn check_caps(active: &[UserDirection], text: &str, replacing: Option<&str>) -> std::result::Result<(), String> {
    let rest: Vec<&UserDirection> = active.iter().filter(|d| Some(d.id.as_str()) != replacing).collect();
    if text.trim().is_empty() {
        return Err("a direction needs text".into());
    }
    if rest.len() + 1 > MAX_ACTIVE {
        return Err(format!("at most {MAX_ACTIVE} active directions; retire one first"));
    }
    let toks: usize = rest.iter().map(|d| approx_tokens(&d.text)).sum::<usize>() + approx_tokens(text);
    if toks > MAX_TOKENS {
        return Err(format!("directions would total about {toks} tokens (cap {MAX_TOKENS}); shorten or retire one"));
    }
    Ok(())
}

/// Keys a constraint may compile to. Anything else is not enforceable per competition.
pub const COMPILE_KEYS: &[&str] = &["auto_lb_probe", "max_probes_per_day", "submission_reserve", "daily_submission_cap", "public_code_policy", "external_data", "allowed_sources"];

/// Validate a constraint's compiled settings and apply them to `comp`. Returns the enforcement
/// text. Err = not compilable (the caller downgrades the direction to a preference).
pub fn compile_constraint(compiled: &Value, comp: &mut Comp) -> std::result::Result<String, String> {
    let obj = compiled.as_object().filter(|o| !o.is_empty()).ok_or("no compiled settings")?;
    let mut said = vec![];
    let mut next = comp.clone();
    for (k, v) in obj {
        match k.as_str() {
            "auto_lb_probe" => {
                let b = v.as_bool().ok_or("auto_lb_probe must be true or false")?;
                next.autonomy.auto_lb_probe = b;
                said.push(format!("automatic LB probes {}", if b { "on" } else { "off" }));
            }
            "max_probes_per_day" => {
                let n = v.as_u64().ok_or("max_probes_per_day must be a whole number")? as u32;
                next.autonomy.max_probes_per_day = Some(n);
                if n == 0 {
                    next.autonomy.auto_lb_probe = false;
                    said.push("automatic LB probes off (0 a day)".into());
                } else {
                    said.push(format!("at most {n} automatic LB probe{} a day", if n == 1 { "" } else { "s" }));
                }
            }
            "submission_reserve" => {
                let n = v.as_u64().ok_or("submission_reserve must be a whole number")? as u32;
                next.autonomy.submission_reserve = n;
                said.push(format!("submission reserve {n}/day"));
            }
            "daily_submission_cap" => {
                let n = v.as_u64().ok_or("daily_submission_cap must be a whole number")? as u32;
                if n == 0 || n > comp.daily_submission_cap {
                    return Err(format!("daily_submission_cap can only lower the rules' cap ({})", comp.daily_submission_cap));
                }
                next.daily_submission_cap = n;
                said.push(format!("daily submission cap {n}"));
            }
            "public_code_policy" => {
                let p = match v.as_str() {
                    Some("ideas_only") => PublicCodePolicy::IdeasOnly,
                    Some("ensemble_allowed") => PublicCodePolicy::EnsembleAllowed,
                    _ => return Err("public_code_policy must be ideas_only or ensemble_allowed".into()),
                };
                next.public_code_policy = Some(p);
                said.push(format!("public code {}", v.as_str().unwrap_or("")));
            }
            "external_data" => match v.as_str() {
                Some("none") => {
                    next.allowed_sources.clear();
                    said.push("no external data or models (kernels may attach only the competition)".into());
                }
                Some("allowlist") => said.push("external sources only from the allowlist".into()),
                _ => return Err("external_data must be none or allowlist".into()),
            },
            "allowed_sources" => {
                let arr = v.as_array().ok_or("allowed_sources must be a list")?;
                for a in arr {
                    let src: AllowedSource = serde_json::from_value(a.clone()).map_err(|e| format!("allowed source: {e}"))?;
                    if src.reference.trim().is_empty() || src.licence.trim().is_empty() {
                        return Err("an allowed source needs a ref and a licence".into());
                    }
                    next.allowed_sources.retain(|x| x.reference != src.reference);
                    said.push(format!("allow {:?} {} ({})", src.kind, src.reference, src.licence));
                    next.allowed_sources.push(src);
                }
            }
            other => return Err(format!("'{other}' is not a per-competition setting (known: {})", COMPILE_KEYS.join(", "))),
        }
    }
    *comp = next;
    Ok(format!("enforced: {}", said.join("; ")))
}

const NEGATIONS: &[&str] = &["no", "not", "don", "dont", "t", "avoid", "never", "without", "stop", "skip", "please", "i", "want", "do", "any", "don't", "me", "my"];

/// Match terms of an avoid direction: the classifier's terms, else the text minus negations.
pub fn avoid_terms(text: &str, terms: &[String]) -> Vec<String> {
    let t: Vec<String> = terms.iter().map(|s| s.trim().to_string()).filter(|s| !crate::ideas::tokens(s).is_empty()).collect();
    if !t.is_empty() {
        return t;
    }
    let toks: Vec<String> = text
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty() && !NEGATIONS.contains(w))
        .map(String::from)
        .collect();
    vec![toks.join(" ")]
}

fn next_id(ws: &Ws) -> Result<String> {
    let n = list(ws)?.iter().map(|d| num(&d.id)).max().unwrap_or(0) + 1;
    Ok(format!("D{n}"))
}

/// Add a direction and enforce it. Needs `comp.json` (constraints change it).
pub fn add(ws: &Ws, text: &str, class: DirClass, compiled: Value, source: &str) -> Result<UserDirection> {
    let act = active(ws)?;
    if let Err(e) = check_caps(&act, text, None) {
        bail!("{e}");
    }
    let id = next_id(ws)?;
    enforce(ws, &id, text, class, compiled, source)
}

fn enforce(ws: &Ws, id: &str, text: &str, class: DirClass, compiled: Value, source: &str) -> Result<UserDirection> {
    let text = text.trim().to_string();
    let mut class = class;
    let mut compiled = compiled;
    let mut link = None;
    let enforcement = match class {
        DirClass::Constraint => {
            let mut comp = crate::ops::load_comp(ws)?;
            match compile_constraint(&compiled, &mut comp) {
                Ok(e) => {
                    store::save_json(&ws.comp_json(), &comp)?;
                    std::fs::write(ws.mission_md(), crate::ops::mission_md(&comp))?;
                    e
                }
                Err(why) => {
                    class = DirClass::Preference;
                    format!("advisory (could not compile into a setting: {why})")
                }
            }
        }
        DirClass::Avoid => {
            let terms: Vec<String> = compiled.get("terms").and_then(|t| serde_json::from_value(t.clone()).ok()).unwrap_or_default();
            let terms = avoid_terms(&text, &terms);
            let ev: Vec<String> = terms.iter().map(|t| format!("term:{t}")).collect();
            let t = crate::ideas::add_tombstone(ws, &text, &format!("user direction {id}: avoid"), ev, "user")?;
            compiled = json!({"terms": terms});
            link = Some(t.id.clone());
            format!("ideas matching it are refused at the idea gate (user tombstone {})", t.id)
        }
        DirClass::Idea => {
            let d = IdeaDraft { text: text.clone(), refs: vec![id.to_string()], ..Default::default() };
            match crate::ideas::add(ws, d, IdeaSource::User)? {
                Ok(i) => {
                    link = Some(i.id.clone());
                    format!("user idea {} (reserved share, 48 h deadline)", i.id)
                }
                Err(r) => format!("user idea not queued: {}", r.reason),
            }
        }
        DirClass::Preference => "advisory: every role (experimenter, strategists, auditor) sees it verbatim".to_string(),
    };
    let d = UserDirection { id: id.to_string(), ts: now(), text, class, status: "active".into(), enforcement, compiled, link, source: source.to_string(), escalated: false };
    store::append_jsonl(&path(ws), &d)?;
    crate::ops::event(ws, "direction", json!({"id": d.id, "class": d.class, "status": d.status, "source": source}))?;
    Ok(d)
}

fn undo_enforcement(ws: &Ws, d: &UserDirection) -> Result<()> {
    match (d.class, d.link.as_deref()) {
        (DirClass::Avoid, Some(t)) => {
            if let Some(mut tb) = crate::ideas::tombstones_all(ws)?.into_iter().find(|x| x.id == t) {
                tb.retired = true;
                store::append_jsonl(&crate::ideas::tombstones_path(ws), &tb)?;
            }
        }
        (DirClass::Idea, Some(i)) => {
            if let Some(idea) = crate::ideas::get(ws, i)? {
                if idea.status == IdeaStatus::Queued {
                    crate::ideas::set_status(ws, i, IdeaStatus::Rejected, None, Some(&format!("user retired direction {}", d.id)))?;
                }
            }
        }
        // Constraint settings stay as they are (the contract changed; the user edits it there).
        _ => {}
    }
    Ok(())
}

pub fn retire(ws: &Ws, id: &str) -> Result<UserDirection> {
    let mut d = list(ws)?.into_iter().find(|d| d.id == id).with_context(|| format!("no direction {id}"))?;
    if d.status != "active" {
        bail!("{id} is already {}", d.status);
    }
    undo_enforcement(ws, &d)?;
    d.status = "retired".into();
    d.ts = now();
    store::append_jsonl(&path(ws), &d)?;
    crate::ops::event(ws, "direction", json!({"id": d.id, "status": "retired"}))?;
    Ok(d)
}

/// New text (and class) for an existing id: the old enforcement is undone, the new one applied.
pub fn edit(ws: &Ws, id: &str, text: &str, class: Option<DirClass>, compiled: Value) -> Result<UserDirection> {
    let old = list(ws)?.into_iter().find(|d| d.id == id).with_context(|| format!("no direction {id}"))?;
    if old.status != "active" {
        bail!("{id} is {}; add a new direction instead", old.status);
    }
    if let Err(e) = check_caps(&active(ws)?, text, Some(id)) {
        bail!("{e}");
    }
    undo_enforcement(ws, &old)?;
    enforce(ws, id, text, class.unwrap_or(old.class), compiled, &old.source)
}

/// The block injected into the cache-stable system suffix (strategist, fresh-eyes, auditor).
/// Empty when there are no active directions.
pub fn prompt_block(ws: &Ws, role: &str) -> String {
    let act = active(ws).unwrap_or_default();
    if act.is_empty() {
        return String::new();
    }
    let mut s = String::from("USER DIRECTIONS (the user's own words, verbatim. Set by the user only: no agent or plan diff can change them. Constraint and avoid are enforced by the harness; follow every one.)\n");
    for d in &act {
        s.push_str(&format!("- {} [{}] \"{}\" ({})\n", d.id, d.class.as_str(), d.text.replace('\n', " "), d.enforcement));
    }
    if role == "auditor" {
        s.push_str("In verdict_submit add `directions`: one entry per id above, status honoured | violated | n/a, with an evidence id (exp id, file:line or card field). A violation pings the user.\n");
    }
    s.trim_end().to_string()
}

/// Apply the auditor's per-direction drift check. Violations open a `direction_drift` gate and
/// ping the user. Returns one line per check (for the tool reply).
pub fn record_checks(ws: &Ws, exp: &str, checks: &[DirectionCheck]) -> Result<Vec<String>> {
    let act = active(ws)?;
    let prior: Vec<Value> = store::read_jsonl(&checks_path(ws))?;
    let mut lines = vec![];
    for c in checks {
        let Some(d) = act.iter().find(|d| d.id == c.id) else {
            lines.push(format!("{}: unknown or retired direction, ignored", c.id));
            continue;
        };
        if !matches!(c.status.as_str(), "honoured" | "violated" | "n/a") {
            lines.push(format!("{}: status must be honoured, violated or n/a", c.id));
            continue;
        }
        if c.status != "n/a" && c.evidence.trim().is_empty() {
            lines.push(format!("{}: {} needs an evidence id; ignored", c.id, c.status));
            continue;
        }
        store::append_jsonl(&checks_path(ws), &json!({"ts": now(), "exp": exp, "id": c.id, "status": c.status, "evidence": c.evidence}))?;
        if c.status == "violated" {
            let dup = prior.iter().any(|p| p["exp"] == exp && p["id"] == c.id.as_str() && p["status"] == "violated");
            if !dup {
                let g = crate::ops::open_gate(
                    ws,
                    "direction_drift",
                    &format!("{exp} violates your direction {}", d.id),
                    json!({"exp": exp, "direction": d.id, "text": d.text, "evidence": c.evidence}),
                )?;
                crate::ops::notify_level(
                    crate::slackfmt::Level::Ping,
                    &format!("hk {}: direction {} violated", ws.slug, d.id),
                    &format!("The auditor says {exp} violates \"{}\" (evidence: {}). Gate {g}.", d.text, c.evidence),
                );
            }
        }
        lines.push(format!("{}: {} recorded", c.id, c.status));
    }
    Ok(lines)
}

/// Active preferences older than [`STALE_DAYS`] with no linked idea or experiment, not yet escalated.
pub fn stale_preferences(ws: &Ws, at: chrono::DateTime<chrono::Utc>) -> Result<Vec<UserDirection>> {
    let checks: Vec<Value> = store::read_jsonl(&checks_path(ws))?;
    let ideas = crate::ideas::list(ws)?;
    Ok(active(ws)?
        .into_iter()
        .filter(|d| d.class == DirClass::Preference && !d.escalated && at - d.ts > chrono::Duration::days(STALE_DAYS))
        .filter(|d| {
            let honoured = checks.iter().any(|c| c["id"] == d.id.as_str() && c["status"] == "honoured");
            let linked = ideas.iter().any(|i| i.draft.refs.iter().any(|r| r == &d.id) || i.draft.text.contains(&format!("({})", d.id)) || i.draft.text.contains(&format!("[{}]", d.id)));
            !honoured && !linked
        })
        .collect())
}

/// Escalate stale preferences once each (ping + event). For the supervisor's timer loop.
pub fn escalate_stale(ws: &Ws) -> Result<usize> {
    let st = stale_preferences(ws, now())?;
    for d in &st {
        let mut e = d.clone();
        e.escalated = true;
        store::append_jsonl(&path(ws), &e)?;
        crate::ops::event(ws, "direction_stale", json!({"id": d.id}))?;
        // A gate (app + Slack, which notifies): Retire or Keep, no command to type.
        crate::ops::open_gate(
            ws,
            "direction_retire",
            &format!("Nothing has used your preference {} \"{}\" for {STALE_DAYS} days. Retire it, or keep it (you can also turn it into an idea or a constraint in the app).", d.id, d.text),
            json!({"id": d.id, "text": d.text, "days": STALE_DAYS}),
        )?;
    }
    Ok(st.len())
}

pub fn render(ds: &[UserDirection]) -> String {
    if ds.is_empty() {
        return "no directions".into();
    }
    ds.iter()
        .map(|d| format!("{} {:<10} {:<7} \"{}\"\n     {}", d.id, d.class.as_str(), d.status, d.text, d.enforcement))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn ws_in(dir: &std::path::Path, slug: &str) -> Ws {
        let ws = Ws { slug: slug.into(), root: dir.join(slug) };
        for d in [ws.split_dir(), ws.work_dir(), ws.raw_dir(), ws.jobs_dir(), ws.cards_dir(), ws.runs_dir()] {
            std::fs::create_dir_all(d).unwrap();
        }
        let comp = Comp { slug: slug.into(), competition: "comp-x".into(), metric: "auc".into(), id_col: "id".into(), target_cols: vec!["y".into()], ..Default::default() };
        store::save_json(&ws.comp_json(), &comp).unwrap();
        ws
    }

    fn draft(text: &str) -> IdeaDraft {
        IdeaDraft { text: text.into(), mechanism: "because the data has this property here".into(), test: "holdout gain above noise".into(), ..Default::default() }
    }

    #[test]
    fn classes_compile_and_enforce() {
        let d = tempfile::tempdir().unwrap();
        let ws = ws_in(d.path(), "dirs");
        // Constraint → compiled settings in comp.json.
        let c = add(&ws, "Never submit to the leaderboard without asking me.", DirClass::Constraint, json!({"auto_lb_probe": false}), "kickoff").unwrap();
        assert_eq!(c.class, DirClass::Constraint);
        assert!(c.enforcement.contains("automatic LB probes off"), "{}", c.enforcement);
        assert!(!crate::ops::load_comp(&ws).unwrap().autonomy.auto_lb_probe);
        let e = add(&ws, "No external datasets at all.", DirClass::Constraint, json!({"external_data": "none", "submission_reserve": 2}), "kickoff").unwrap();
        assert!(e.enforcement.contains("no external data") && e.enforcement.contains("reserve 2"));
        assert_eq!(crate::ops::load_comp(&ws).unwrap().autonomy.submission_reserve, 2);
        // Not compilable → preference, said so.
        let p = add(&ws, "Keep GPU use under 10 hours a week.", DirClass::Constraint, json!({"gpu_hours": 10}), "kickoff").unwrap();
        assert_eq!(p.class, DirClass::Preference);
        assert!(p.enforcement.contains("could not compile"));
        // Cannot raise the rules' daily cap.
        let mut comp = crate::ops::load_comp(&ws).unwrap();
        assert!(compile_constraint(&json!({"daily_submission_cap": 99}), &mut comp).is_err());
        assert!(compile_constraint(&json!({}), &mut comp).is_err());
        // A probe limit is its own setting: the daily cap is untouched.
        let cap = comp.daily_submission_cap;
        let said = compile_constraint(&json!({"auto_lb_probe": true, "max_probes_per_day": 1}), &mut comp).unwrap();
        assert!(said.contains("at most 1 automatic LB probe a day"), "{said}");
        assert_eq!((comp.autonomy.max_probes_per_day, comp.daily_submission_cap), (Some(1), cap));
        // Idea → user idea in the reserved share.
        let i = add(&ws, "Try target encoding of the ticket prefix.", DirClass::Idea, Value::Null, "kickoff").unwrap();
        let idea = crate::ideas::get(&ws, i.link.as_deref().unwrap()).unwrap().unwrap();
        assert_eq!(idea.source, IdeaSource::User);
        assert_eq!(idea.draft.refs, vec![i.id.clone()]);
        // Avoid → user tombstone refused at the gate for agents (not for the user).
        let a = add(&ws, "No neural networks, please.", DirClass::Avoid, json!({"terms": ["neural network", "deep learning"]}), "kickoff").unwrap();
        let t = a.link.clone().unwrap();
        let r = crate::ideas::add(&ws, draft("train a small neural network on the numeric columns"), IdeaSource::Strategist).unwrap().unwrap_err();
        assert!(r.reason.contains(&t) && r.reason.contains("user direction"), "{}", r.reason);
        let r = crate::ideas::add(&ws, draft("a deep learning model with embeddings for categoricals"), IdeaSource::Worker).unwrap().unwrap_err();
        assert!(r.reason.contains("user direction"));
        assert!(crate::ideas::add(&ws, draft("gradient boosted trees with monotone constraints"), IdeaSource::Strategist).unwrap().is_ok());
        let u = crate::ideas::add(&ws, IdeaDraft { text: "maybe a neural network after all".into(), ..Default::default() }, IdeaSource::User).unwrap().unwrap();
        assert!(u.reason.unwrap_or_default().contains(&t), "user ideas only get a warning");
        // Retire → tombstone retired, gate no longer refuses.
        retire(&ws, &a.id).unwrap();
        assert!(crate::ideas::add(&ws, draft("train a small neural network on raw pixels"), IdeaSource::Strategist).unwrap().is_ok());
        assert!(retire(&ws, &a.id).is_err());
        // Edit keeps the id, re-enforces.
        let e2 = edit(&ws, &i.id, "Try frequency encoding of the ticket prefix.", None, Value::Null).unwrap();
        assert_eq!(e2.id, i.id);
        assert_eq!(crate::ideas::get(&ws, i.link.as_deref().unwrap()).unwrap().unwrap().status, IdeaStatus::Rejected);
        assert_ne!(e2.link, i.link);
        let ids: Vec<String> = active(&ws).unwrap().iter().map(|d| d.id.clone()).collect();
        assert_eq!(ids, vec!["D1", "D2", "D3", "D4"]);
    }

    #[test]
    fn caps_and_terms() {
        let mk = |i: usize, t: &str| UserDirection { id: format!("D{i}"), ts: now(), text: t.into(), class: DirClass::Preference, status: "active".into(), enforcement: String::new(), compiled: Value::Null, link: None, source: String::new(), escalated: false };
        let twelve: Vec<UserDirection> = (1..=12).map(|i| mk(i, "short one")).collect();
        assert!(check_caps(&twelve, "one more", None).unwrap_err().contains("12"));
        assert!(check_caps(&twelve, "replace", Some("D3")).is_ok());
        let long = "x".repeat(2300);
        assert!(check_caps(&[mk(1, &long)], &"y".repeat(200), None).unwrap_err().contains("tokens"));
        assert!(check_caps(&[], "  ", None).is_err());
        assert_eq!(avoid_terms("Don't use neural nets", &[]), vec!["use neural nets".to_string()]);
        assert_eq!(avoid_terms("No NNs", &["neural network".into()]), vec!["neural network".to_string()]);
    }

    #[test]
    fn prompt_block_and_drift_and_stale() {
        let d = tempfile::tempdir().unwrap();
        let ws = ws_in(d.path(), "drift");
        assert_eq!(prompt_block(&ws, "strategist"), "");
        add(&ws, "Prefer simple, explainable models.", DirClass::Preference, Value::Null, "kickoff").unwrap();
        add(&ws, "No neural networks.", DirClass::Avoid, Value::Null, "kickoff").unwrap();
        let s = prompt_block(&ws, "strategist");
        assert!(s.contains("D1 [preference] \"Prefer simple, explainable models.\"") && s.contains("D2 [avoid]"));
        assert!(!s.contains("verdict_submit"));
        assert!(prompt_block(&ws, "auditor").contains("verdict_submit"));
        // Drift: a violation opens one gate per (exp, id).
        let checks = vec![
            DirectionCheck { id: "D2".into(), status: "violated".into(), evidence: "e0003 solution.py:12 MLPClassifier".into() },
            DirectionCheck { id: "D1".into(), status: "honoured".into(), evidence: "e0003 lightgbm".into() },
            DirectionCheck { id: "D1".into(), status: "honoured".into(), evidence: "".into() },
            DirectionCheck { id: "D9".into(), status: "n/a".into(), evidence: "".into() },
        ];
        let lines = record_checks(&ws, "e0003", &checks).unwrap();
        assert!(lines[0].contains("violated recorded") && lines[2].contains("needs an evidence") && lines[3].contains("unknown"));
        record_checks(&ws, "e0003", &checks[..1]).unwrap();
        let gates = crate::ops::gates(&ws).unwrap();
        assert_eq!(gates.values().filter(|g| g.kind == "direction_drift").count(), 1);
        // Stale: D1 was honoured, so not stale; a new unlinked preference is, after 7 days.
        add(&ws, "Look at the cabin deck letter.", DirClass::Preference, Value::Null, "cli").unwrap();
        let later = now() + chrono::Duration::days(8);
        let st = stale_preferences(&ws, later).unwrap();
        assert_eq!(st.iter().map(|d| d.id.as_str()).collect::<Vec<_>>(), vec!["D3"]);
        assert!(stale_preferences(&ws, now()).unwrap().is_empty());
    }
}
