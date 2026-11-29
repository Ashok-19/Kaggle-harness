//! Research memory (docs/research-lane.md "Research memory"): three append-only files per
//! competition, fed into briefs by code. No store is queried by the model.
//!
//! - `research/papers.jsonl`: verified paper records (latest row per id wins; a newer arXiv
//!   version supersedes an older one; our measured Δ supersedes the claimed gain in briefs);
//! - `research/claims.jsonl`: observations (with a quote, a topic id or an exp id) and inferences
//!   (with the observation ids they derive from);
//! - `research/questions.jsonl`: questions with their hook and status; outcomes (ideas → their
//!   experiments → Δ) are joined in at report time: the attribution chain.
//!
//! Plus `research/nofit.jsonl` (no-fit records), `research/missed.jsonl` (post-close sweep) and
//! `research/runs.jsonl` (one row per researcher run, with the contract result).

use super::guards;
use super::store as gstore;
use crate::model::{Idea, IdeaSource, IdeaStatus, LedgerRow};
use crate::paths::Ws;
use crate::store;
use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::PathBuf;

/// Append one JSON line, creating the directory first.
pub fn append<T: Serialize>(path: &std::path::Path, v: &T) -> Result<()> {
    if let Some(d) = path.parent() {
        crate::paths::ensure_dir(d)?;
    }
    store::append_jsonl(path, v)
}

pub fn dir(ws: &Ws) -> PathBuf {
    ws.root.join("research")
}
fn file(ws: &Ws, name: &str) -> PathBuf {
    dir(ws).join(name)
}

/// Lever categories of the priors library (research/02).
pub const LEVERS: &[&str] = &["ARCH", "PL", "EXT", "DI", "PP", "CV", "ENS"];

/// Extra fields every `Research` idea carries (checked by the idea gate).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct IdeaMeta {
    /// The question it answers.
    #[serde(default)]
    pub question: Option<String>,
    /// The paper it transfers (canonical key), when it comes from a paper.
    #[serde(default)]
    pub paper: Option<String>,
    /// `gh:owner/repo@sha` of the code it uses, when any.
    #[serde(default)]
    pub repo: Option<String>,
    /// ARCH | PL | EXT | DI | PP | CV | ENS.
    #[serde(default)]
    pub lever: String,
    #[serde(default)]
    pub gpu_hours: f64,
    #[serde(default)]
    pub ablation: String,
    /// lever | family | none: what it changes relative to the champion (explore-phase rule).
    #[serde(default)]
    pub changes: String,
    /// Required to re-propose a tombstoned method: the condition that has changed.
    #[serde(default)]
    pub changed_condition: Option<String>,
    /// External datasets/models it needs (Kaggle refs); must be on `allowed_sources`.
    #[serde(default)]
    pub external: Vec<String>,
    /// An open `research_licence` gate this idea waits on.
    #[serde(default)]
    pub licence_gate: Option<String>,
    /// A retry (after debug-failed) of this idea id.
    #[serde(default)]
    pub retry_of: Option<String>,
}

/// Scope of a tombstone from a failed method (docs/research-lane.md "Tombstones").
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct TombScope {
    #[serde(default)]
    pub paper: Option<String>,
    #[serde(default)]
    pub delta: Option<f64>,
    #[serde(default)]
    pub ci: Option<(f64, f64)>,
    #[serde(default)]
    pub family: Option<String>,
    #[serde(default)]
    pub setting: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Claimed {
    pub gain: String,
    pub metric: String,
    pub setting: String,
    pub quote: String,
    pub section: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Applicability {
    /// Harness-computed: fits | too_big | unknown.
    pub compute: String,
    /// Harness-computed: ok | gate (<licence>) | refused (<why>) | unknown.
    pub rules: String,
    /// A fact id supporting data fit (else "unverified").
    pub data: String,
    pub metric: String,
    /// Champion family and phase when this was assessed (stale when either changes).
    pub family: Option<String>,
    pub phase: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct PaperRec {
    pub id: String,
    pub version: Option<u32>,
    pub title: String,
    pub method: String,
    pub claim: Claimed,
    /// A | B | C | D (capped by the harness).
    pub strength: String,
    pub applicability: Applicability,
    /// candidate | adopted | rejected | tombstoned
    pub status: String,
    #[serde(default)]
    pub reason: String,
    pub question: Option<String>,
    #[serde(default)]
    pub code: Option<String>,
    pub ts: DateTime<Utc>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ClaimRec {
    pub id: String,
    /// observation | inference
    pub kind: String,
    pub text: String,
    #[serde(default)]
    pub paper: Option<String>,
    #[serde(default)]
    pub section: Option<String>,
    #[serde(default)]
    pub quote: Option<String>,
    #[serde(default)]
    pub topic: Option<u64>,
    #[serde(default)]
    pub exp: Option<String>,
    #[serde(default)]
    pub derives_from: Vec<String>,
    pub question: Option<String>,
    pub ts: DateTime<Utc>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Question {
    pub id: String,
    pub ts: DateTime<Utc>,
    pub question: String,
    /// The queued idea id or "plan" (the plan bet) it informs.
    pub hook: String,
    /// When it is dropped if unanswered.
    pub kill_by: Option<DateTime<Utc>>,
    /// onboarding | ask | trap | sweep
    pub trigger: String,
    /// open | answered | closed | expired
    pub status: String,
    #[serde(default)]
    pub empties: u32,
    #[serde(default)]
    pub runs: u32,
    #[serde(default)]
    pub outcome: Vec<String>,
    /// Who asked: "user" (the app's `research.ask`, `hk research ask`), else the trigger's
    /// owner (strategist for `ask`, harness for the rest).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub by: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct NoFit {
    pub id: String,
    pub question: Option<String>,
    /// (candidate id, the fact/claim/exp id that rules it out, reason)
    pub candidates: Vec<(String, String, String)>,
    pub ts: DateTime<Utc>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RunRec {
    pub ts: DateTime<Utc>,
    pub question: String,
    pub trigger: String,
    pub model: String,
    /// idea | tombstone | no_fit | research_empty | skipped
    pub outcome: String,
    pub ideas: Vec<String>,
    #[serde(default)]
    pub records: Vec<String>,
    pub usage: crate::model::Usage,
    /// Five-hour window used by this run (fraction), measured or estimated.
    pub five_hour: f64,
    #[serde(default)]
    pub estimated: bool,
    #[serde(default)]
    pub subtype: String,
}

/// Latest row per id, in first-seen order.
fn latest<T: Clone + for<'de> Deserialize<'de>>(path: &PathBuf, id: impl Fn(&T) -> String) -> Vec<T> {
    let rows: Vec<T> = store::read_jsonl(path).unwrap_or_default();
    let mut order: Vec<String> = vec![];
    let mut m: BTreeMap<String, T> = BTreeMap::new();
    for r in rows {
        let k = id(&r);
        if !m.contains_key(&k) {
            order.push(k.clone());
        }
        m.insert(k, r);
    }
    order.into_iter().filter_map(|k| m.remove(&k)).collect()
}

pub fn papers(ws: &Ws) -> Vec<PaperRec> {
    latest(&file(ws, "papers.jsonl"), |p: &PaperRec| p.id.clone())
}
pub fn claims(ws: &Ws) -> Vec<ClaimRec> {
    latest(&file(ws, "claims.jsonl"), |c: &ClaimRec| c.id.clone())
}
pub fn questions(ws: &Ws) -> Vec<Question> {
    latest(&file(ws, "questions.jsonl"), |q: &Question| q.id.clone())
}
pub fn nofits(ws: &Ws) -> Vec<NoFit> {
    latest(&file(ws, "nofit.jsonl"), |n: &NoFit| n.id.clone())
}
pub fn runs(ws: &Ws) -> Vec<RunRec> {
    store::read_jsonl(&file(ws, "runs.jsonl")).unwrap_or_default()
}
pub fn put_paper(ws: &Ws, p: &PaperRec) -> Result<()> {
    append(&file(ws, "papers.jsonl"), p)
}
pub fn put_question(ws: &Ws, q: &Question) -> Result<()> {
    append(&file(ws, "questions.jsonl"), q)
}
pub fn put_run(ws: &Ws, r: &RunRec) -> Result<()> {
    append(&file(ws, "runs.jsonl"), r)
}
pub fn put_missed(ws: &Ws, v: &Value) -> Result<()> {
    append(&file(ws, "missed.jsonl"), v)
}
pub fn missed(ws: &Ws) -> Vec<Value> {
    store::read_jsonl(&file(ws, "missed.jsonl")).unwrap_or_default()
}

pub fn question(ws: &Ws, id: &str) -> Option<Question> {
    questions(ws).into_iter().find(|q| q.id == id)
}

pub fn open_questions(ws: &Ws) -> Vec<Question> {
    questions(ws).into_iter().filter(|q| q.status == "open").collect()
}

pub fn new_question(ws: &Ws, text: &str, hook: &str, kill_by: Option<DateTime<Utc>>, trigger: &str) -> Result<Question> {
    new_question_by(ws, text, hook, kill_by, trigger, "")
}

pub fn new_question_by(ws: &Ws, text: &str, hook: &str, kill_by: Option<DateTime<Utc>>, trigger: &str, by: &str) -> Result<Question> {
    let n = questions(ws).len() + 1;
    let q = Question { id: format!("q{n:04}"), ts: Utc::now(), question: guards::model_text(text, 600), hook: hook.into(), kill_by, trigger: trigger.into(), status: "open".into(), by: by.into(), ..Default::default() };
    put_question(ws, &q)?;
    Ok(q)
}

// ---------------------------------------------------------------------------------------------
// Verified refs (the idea gate)
// ---------------------------------------------------------------------------------------------

/// A ref that the harness verified: a recorded paper (existence checked at record time), a
/// cached Kaggle discussion read (`kaggle:<topic id>`, `topic:<id>`), a pinned repo card, or an
/// experiment id.
pub fn verified_ref(ws: &Ws, r: &str) -> bool {
    let r = r.trim();
    if let Ok(pid) = guards::parse_pid(r) {
        return papers(ws).iter().any(|p| p.id == pid.key());
    }
    let t = r.strip_prefix("kaggle:").or_else(|| r.strip_prefix("topic:")).unwrap_or("").trim().trim_start_matches("topic/");
    if !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit()) {
        return crate::reads::get(ws, "topic", t).is_some();
    }
    if r.starts_with("gh:") {
        let id = r.split('@').next().unwrap_or(r).to_lowercase();
        return super::code::card_get(&gstore::global_root(ws), &id).is_some();
    }
    false
}

// ---------------------------------------------------------------------------------------------
// research_record
// ---------------------------------------------------------------------------------------------

fn str_arg<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(|x| x.as_str()).unwrap_or("").trim()
}

/// Strength the harness allows: A needs a podium topic or our replication, B needs linked code.
pub fn cap_strength(asked: &str, podium_or_replicated: bool, has_code: bool) -> (String, Option<String>) {
    let asked = asked.trim().to_uppercase();
    let want = if ["A", "B", "C", "D"].contains(&asked.as_str()) { asked } else { "C".to_string() };
    match want.as_str() {
        "A" if !podium_or_replicated => {
            let to = if has_code { "B" } else { "C" };
            (to.into(), Some(format!("strength A needs a podium writeup (a read topic id) or our replication; recorded as {to}")))
        }
        "B" if !has_code => ("C".into(), Some("strength B needs linked code (paper → repo); recorded as C".into())),
        w => (w.to_string(), None),
    }
}

/// Harness-computed compute fit from the stated GPU hours (Kaggle session ≤ 9 h, weekly quota).
pub fn compute_fit(gpu_hours: Option<f64>, weekly: f64) -> String {
    match gpu_hours {
        None => "unknown".into(),
        Some(h) if h <= 9.0 && h <= weekly => "fits".into(),
        Some(h) => format!("too_big ({h:.1} GPU-h)"),
    }
}

/// Record a verified paper. `resolved` is the existence check result for the id.
pub fn record_paper(ws: &Ws, args: &Value, resolved: Option<&super::search::Hit>, question: Option<&str>, champion_family: Option<String>, phase: Option<String>) -> std::result::Result<String, String> {
    let pid = guards::parse_pid(str_arg(args, "id"))?;
    let Some(hit) = resolved else {
        return Err(format!("{} could not be resolved on Semantic Scholar or arXiv: an id that does not exist is never recorded", pid.key()));
    };
    let g = gstore::global_root(ws);
    let method = guards::model_text(str_arg(args, "method"), 400);
    if method.chars().count() < 10 {
        return Err("'method' must say what the method does (at least 10 characters)".into());
    }
    let c = args.get("claim").cloned().unwrap_or(Value::Null);
    let claim = Claimed {
        gain: guards::model_text(str_arg(&c, "gain"), 120),
        metric: guards::model_text(str_arg(&c, "metric"), 80),
        setting: guards::model_text(str_arg(&c, "setting"), 200),
        quote: str_arg(&c, "quote").to_string(),
        section: str_arg(&c, "section").to_string(),
    };
    if claim.quote.is_empty() || claim.section.is_empty() {
        return Err("'claim' needs a verbatim 'quote' (≤ 300 chars) and the 'section' it comes from".into());
    }
    let version = gstore::quote_source(&g, &pid.key(), &claim.section, &claim.quote)?;
    if claim.gain.is_empty() {
        return Err("'claim.gain' must state the claimed gain as the quote gives it (e.g. \"+1.2 AUC points\")".into());
    }
    guards::numbers_match(&claim.gain, &claim.quote)?;
    let podium = args.get("podium_topic").and_then(|t| t.as_u64()).map(|t| crate::reads::get(ws, "topic", &t.to_string()).is_some()).unwrap_or(false);
    let replicated = args.get("replicated_exp").and_then(|e| e.as_str()).map(|e| ws.cards_dir().join(format!("{e}.json")).exists()).unwrap_or(false);
    let code = hit.code.clone().or_else(|| gstore::hf_meta_get(&g, pid.arxiv().unwrap_or("")).and_then(|m| m.0));
    let (strength, note) = cap_strength(str_arg(args, "strength"), podium || replicated, code.is_some());
    let fact_ok = |k: &str| -> String {
        let f = str_arg(args, k);
        if f.is_empty() {
            return "unverified".into();
        }
        match crate::facts::all(ws).unwrap_or_default().iter().find(|x| x.id == f && x.status == crate::facts::FactStatus::Active) {
            Some(x) => x.id.clone(),
            None => format!("unverified (no active fact {})", guards::cut(f, 20)),
        }
    };
    let rules = match &code {
        Some(c) => match super::code::card_get(&g, c) {
            Some(card) => match guards::classify_licence(&card.spdx) {
                guards::LicenceClass::Allowed => format!("ok ({})", card.spdx),
                guards::LicenceClass::Gate => format!("gate ({})", card.spdx),
                guards::LicenceClass::Refused => format!("refused ({})", if card.spdx.is_empty() { "no licence" } else { &card.spdx }),
            },
            None => "unknown (code licence not read: code_search the repo)".into(),
        },
        None => "ok (method only: we implement it ourselves)".into(),
    };
    let status = match str_arg(args, "status") {
        "" => "candidate".to_string(),
        s if ["candidate", "adopted", "rejected"].contains(&s) => s.to_string(),
        s => return Err(format!("'status' must be candidate, adopted or rejected (got '{}'); tombstones come from experiments", guards::cut(s, 20))),
    };
    let rec = PaperRec {
        id: pid.key(),
        version: version.or(hit.version),
        title: hit.title.clone(),
        method,
        claim,
        strength,
        applicability: Applicability {
            compute: compute_fit(args.get("gpu_hours").and_then(|h| h.as_f64()), 30.0),
            rules,
            data: fact_ok("data_fact"),
            metric: fact_ok("metric_fact"),
            family: champion_family,
            phase,
        },
        status,
        reason: guards::model_text(str_arg(args, "reason"), 300),
        question: question.map(String::from),
        code,
        ts: Utc::now(),
    };
    put_paper(ws, &rec).map_err(|e| e.to_string())?;
    Ok(format!(
        "paper {}{} recorded ({}, strength {}){}",
        rec.id,
        rec.version.map(|v| format!("v{v}")).unwrap_or_default(),
        rec.status,
        rec.strength,
        note.map(|n| format!("; note: {n}")).unwrap_or_default()
    ))
}

/// Record an observation or inference.
pub fn record_claim(ws: &Ws, args: &Value, question: Option<&str>) -> std::result::Result<String, String> {
    let kind = str_arg(args, "claim_kind");
    let text = guards::model_text(str_arg(args, "text"), 500);
    if text.chars().count() < 10 {
        return Err("'text' must state the claim (at least 10 characters)".into());
    }
    let n = claims(ws).len() + 1;
    let mut c = ClaimRec { id: format!("c{n:04}"), kind: kind.into(), text, question: question.map(String::from), ts: Utc::now(), ..Default::default() };
    match kind {
        "observation" => {
            let quote = str_arg(args, "quote");
            let topic = args.get("topic").and_then(|t| t.as_u64());
            let exp = str_arg(args, "exp");
            if !quote.is_empty() {
                let pid = guards::parse_pid(str_arg(args, "paper"))?;
                let section = str_arg(args, "section");
                gstore::quote_source(&gstore::global_root(ws), &pid.key(), section, quote)?;
                guards::numbers_match(&c.text, quote).or_else(|_| Err("an observation's numbers must appear in its quote".to_string()))?;
                c.paper = Some(pid.key());
                c.section = Some(section.into());
                c.quote = Some(quote.into());
            } else if let Some(t) = topic {
                if crate::reads::get(ws, "topic", &t.to_string()).is_none() {
                    return Err(format!("topic {t} was not read: read it with kaggle_read first"));
                }
                c.topic = Some(t);
            } else if !exp.is_empty() {
                if !ws.cards_dir().join(format!("{exp}.json")).exists() {
                    return Err(format!("no result card for {}", guards::cut(exp, 12)));
                }
                c.exp = Some(exp.into());
            } else {
                return Err("an observation needs a quote (with paper and section), a topic id or an exp id".into());
            }
        }
        "inference" => {
            let from: Vec<String> = args.get("derives_from").and_then(|d| d.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
            if from.is_empty() {
                return Err("an inference must list the observation ids it derives from ('derives_from')".into());
            }
            let all = claims(ws);
            for f in &from {
                match all.iter().find(|x| &x.id == f) {
                    Some(x) if x.kind == "observation" => {}
                    Some(_) => return Err(format!("{f} is not an observation")),
                    None => return Err(format!("no claim {}", guards::cut(f, 12))),
                }
            }
            c.derives_from = from;
        }
        _ => return Err("'claim_kind' must be observation or inference".into()),
    }
    append(&file(ws, "claims.jsonl"), &c).map_err(|e| e.to_string())?;
    Ok(format!("claim {} recorded ({kind})", c.id))
}

/// A known evidence id: a fact, a claim, an exp card or a paper record.
fn known_evidence(ws: &Ws, id: &str) -> bool {
    let id = id.trim();
    (id.starts_with('f') && crate::facts::all(ws).unwrap_or_default().iter().any(|f| f.id == id))
        || (id.starts_with('c') && claims(ws).iter().any(|c| c.id == id))
        || (id.starts_with('e') && id.len() == 5 && ws.cards_dir().join(format!("{id}.json")).exists())
        || guards::parse_pid(id).map(|p| papers(ws).iter().any(|r| r.id == p.key())).unwrap_or(false)
}

/// A no-fit record: at least 2 candidates, each with the fact that rules it out.
pub fn record_nofit(ws: &Ws, args: &Value, question: Option<&str>) -> std::result::Result<String, String> {
    let arr = args.get("candidates").and_then(|c| c.as_array()).cloned().unwrap_or_default();
    if arr.len() < 2 {
        return Err("a no_fit record names at least 2 candidates, each with the fact that rules it out".into());
    }
    let mut cands = vec![];
    for (i, c) in arr.iter().take(8).enumerate() {
        let id = str_arg(c, "id");
        let by = str_arg(c, "ruled_out_by");
        let why = guards::model_text(str_arg(c, "reason"), 240);
        if id.is_empty() || why.chars().count() < 8 {
            return Err(format!("candidate {}: needs 'id' and a 'reason'", i + 1));
        }
        if guards::parse_pid(id).is_err() && !id.starts_with("gh:") && !id.starts_with("kaggle:") {
            return Err(format!("candidate {}: '{}' must be a paper id, gh:owner/repo or kaggle:<topic id>", i + 1, guards::cut(id, 40)));
        }
        if !known_evidence(ws, by) {
            return Err(format!("candidate {}: 'ruled_out_by' must be an existing fact (f…), claim (c…), exp (e…) or recorded paper id; got '{}'", i + 1, guards::cut(by, 30)));
        }
        cands.push((id.to_string(), by.to_string(), why));
    }
    let n = nofits(ws).len() + 1;
    let r = NoFit { id: format!("n{n:04}"), question: question.map(String::from), candidates: cands, ts: Utc::now() };
    append(&file(ws, "nofit.jsonl"), &r).map_err(|e| e.to_string())?;
    Ok(format!("no_fit {} recorded ({} candidates)", r.id, r.candidates.len()))
}

// ---------------------------------------------------------------------------------------------
// Attribution, hit rates, briefs
// ---------------------------------------------------------------------------------------------

/// One dispatched experiment, joined to its idea.
#[derive(Clone, Debug)]
pub struct Attributed {
    pub exp: String,
    pub idea: String,
    pub source: IdeaSource,
    pub scored: bool,
    pub promoted: bool,
    pub gain: Option<f64>,
    pub ci: Option<(f64, f64)>,
    pub paper: Option<String>,
    #[allow(dead_code)]
    pub question: Option<String>,
    pub failure: Option<String>,
}

pub fn card_acceptance(ws: &Ws, exp: &str) -> (Option<f64>, Option<(f64, f64)>) {
    let Some(c) = crate::facts::load_card(ws, exp) else { return (None, None) };
    let a = &c["acceptance"];
    let ci = a["ci"].as_array().and_then(|x| Some((x.first()?.as_f64()?, x.get(1)?.as_f64()?)));
    (a["gain"].as_f64().or_else(|| c["gain_vs_champion"].as_f64()), ci)
}

pub fn attributed(ws: &Ws) -> Vec<Attributed> {
    let ideas: Vec<Idea> = crate::ideas::list(ws).unwrap_or_default();
    let rows: Vec<LedgerRow> = store::read_jsonl(&ws.ledger()).unwrap_or_default();
    let mut out = vec![];
    for r in &rows {
        let card_idea = crate::facts::load_card(ws, &r.exp).and_then(|c| c["idea_id"].as_str().map(String::from));
        let idea = card_idea.and_then(|id| ideas.iter().find(|i| i.id == id)).or_else(|| ideas.iter().find(|i| i.exp.as_deref() == Some(r.exp.as_str())));
        let Some(i) = idea else { continue };
        let (gain, ci) = card_acceptance(ws, &r.exp);
        let meta = i.draft.research.clone().unwrap_or_default();
        out.push(Attributed {
            exp: r.exp.clone(),
            idea: i.id.clone(),
            source: i.source,
            scored: r.status == crate::model::ExpStatus::Scored,
            promoted: r.champion,
            gain,
            ci,
            paper: meta.paper,
            question: meta.question,
            failure: r.failure.clone(),
        });
    }
    out
}

/// (promoted, scored) for one idea source.
pub fn hit_rate(att: &[Attributed], src: IdeaSource) -> (u32, u32) {
    let s: Vec<&Attributed> = att.iter().filter(|a| a.source == src && a.scored).collect();
    (s.iter().filter(|a| a.promoted).count() as u32, s.len() as u32)
}

fn pct(h: u32, n: u32) -> String {
    if n == 0 {
        "n/a".into()
    } else {
        format!("{:.0}%", 100.0 * h as f64 / n as f64)
    }
}

/// Status of a paper as the harness sees it: tombstoned / adopted override the record.
pub fn effective_status(ws: &Ws, p: &PaperRec) -> String {
    let tombed = crate::ideas::tombstones(ws).unwrap_or_default().iter().any(|t| t.scope.as_ref().and_then(|s| s.paper.as_deref()) == Some(p.id.as_str()));
    if tombed {
        return "tombstoned".into();
    }
    let adopted = crate::ideas::list(ws).unwrap_or_default().iter().any(|i| i.status != IdeaStatus::Rejected && i.draft.research.as_ref().and_then(|m| m.paper.as_deref()) == Some(p.id.as_str()));
    if adopted && p.status == "candidate" {
        return "adopted".into();
    }
    p.status.clone()
}

/// Our measured Δ for a paper (latest scored experiment of an idea that transfers it).
pub fn measured(att: &[Attributed], paper: &str) -> Option<(String, f64)> {
    att.iter().rev().find(|a| a.paper.as_deref() == Some(paper) && a.scored).and_then(|a| a.gain.map(|g| (a.exp.clone(), g)))
}

/// The strategist brief's RESEARCH section: at most `MAX_SECTION` chars (~800 tokens), built
/// deterministically from the files.
pub const MAX_SECTION: usize = 3200;

pub fn brief_section(ws: &Ws, champion_family: Option<&str>, phase: Option<&str>) -> String {
    let qs = questions(ws);
    let ps = papers(ws);
    let att = attributed(ws);
    let mut out = String::from("RESEARCH (harness-kept: ids verified to exist, quotes checked against the cached source; our measured Δ replaces a paper's claim):\n");
    let open: Vec<&Question> = qs.iter().filter(|q| q.status == "open").collect();
    if open.is_empty() {
        out.push_str("Open questions: none.\n");
    } else {
        out.push_str("Open questions:\n");
        for q in open.iter().take(3) {
            out.push_str(&format!(
                "- {} \"{}\" (hook {}{}{})\n",
                q.id,
                guards::cut(&q.question, 140),
                q.hook,
                q.kill_by.map(|k| format!(", kill by {}", k.format("%Y-%m-%d"))).unwrap_or_default(),
                if q.empties > 0 { format!(", {} empty run", q.empties) } else { String::new() }
            ));
        }
    }
    let mut live: Vec<(String, &PaperRec)> = ps.iter().map(|p| (effective_status(ws, p), p)).filter(|(s, _)| s == "adopted" || s == "candidate").collect();
    live.sort_by(|a, b| a.1.strength.cmp(&b.1.strength).then((a.0 != "adopted").cmp(&(b.0 != "adopted"))).then(a.1.id.cmp(&b.1.id)));
    if !live.is_empty() {
        out.push_str("Adopted and candidate papers (by strength):\n");
    }
    for (st, p) in live.iter().take(8) {
        let stale = match (&p.applicability.family, champion_family, &p.applicability.phase, phase) {
            (Some(a), Some(b), _, _) if a != b => " | applicability stale: family changed",
            (_, _, Some(a), Some(b)) if a != b => " | applicability stale: phase changed",
            _ => "",
        };
        // A newer arXiv version supersedes the recorded one.
        let newer = gstore::index_get(&gstore::global_root(ws), &p.id).and_then(|h| h.version).filter(|v| p.version.map(|r| *v > r).unwrap_or(false));
        let stale = match newer {
            Some(v) => format!("{stale} | superseded by v{v}: re-read before relying on it"),
            None => stale.to_string(),
        };
        let claim = match measured(&att, &p.id) {
            Some((e, g)) => format!("measured Δ {g:+.5} ({e}) [claimed {}]", guards::cut(&p.claim.gain, 40)),
            None => format!("claims {} {} ({})", guards::cut(&p.claim.gain, 40), guards::cut(&p.claim.metric, 24), guards::cut(&p.claim.setting, 50)),
        };
        let line = format!(
            "- {} {}{} [{st}] {} — {claim} | compute {}, rules {}, data {}{stale}\n",
            p.strength,
            p.id,
            p.version.map(|v| format!("v{v}")).unwrap_or_default(),
            guards::cut(&p.method, 90),
            p.applicability.compute,
            guards::cut(&p.applicability.rules, 30),
            p.applicability.data
        );
        if out.len() + line.len() > MAX_SECTION - 400 {
            break;
        }
        out.push_str(&line);
    }
    let dead: Vec<(String, &PaperRec)> = ps.iter().map(|p| (effective_status(ws, p), p)).filter(|(s, _)| s == "rejected" || s == "tombstoned").collect();
    if !dead.is_empty() {
        out.push_str("Rejected or tombstoned:\n");
        for (st, p) in dead.iter().take(6) {
            let line = format!("- {} [{st}] {}\n", p.id, guards::cut(if p.reason.is_empty() { &p.method } else { &p.reason }, 100));
            if out.len() + line.len() > MAX_SECTION - 250 {
                break;
            }
            out.push_str(&line);
        }
    }
    let (rh, rn) = hit_rate(&att, IdeaSource::Research);
    let (sh, sn) = hit_rate(&att, IdeaSource::Strategist);
    out.push_str(&format!("Hit rate (promotions / scored): research {rh}/{rn} ({}), strategist {sh}/{sn} ({}).\n", pct(rh, rn), pct(sh, sn)));
    out.push_str("Ask the researcher with research_ask {question, decision_hook (a queued idea id or \"plan\"), kill_by}: at most 1 per run, 3 open.");
    guards::cut_lines(&out, MAX_SECTION)
}

/// The paper card an experimenter (and the auditor) gets for a research idea. Never the paper.
pub fn paper_card(ws: &Ws, idea: &Idea) -> Option<String> {
    let m = idea.draft.research.as_ref()?;
    let paper = m.paper.as_ref().and_then(|k| papers(ws).into_iter().find(|p| &p.id == k));
    let mut s = format!("PAPER CARD ({}, from the research lane; you get this card, never the paper):\n", idea.id);
    match &paper {
        Some(p) => {
            s.push_str(&format!("Method: {}\n", guards::cut(&p.method, 300)));
            s.push_str(&format!("Quote ({}{} §{}): \"{}\"\n", p.id, p.version.map(|v| format!("v{v}")).unwrap_or_default(), guards::cut(&p.claim.section, 40), guards::cut(&p.claim.quote, 300)));
            s.push_str(&format!("Claimed: {} {} ({})\n", guards::cut(&p.claim.gain, 60), guards::cut(&p.claim.metric, 30), guards::cut(&p.claim.setting, 80)));
        }
        None => s.push_str("Method: see the idea text (no paper record; refs carry the source).\n"),
    }
    let code = m.repo.clone().map(|r| {
        let id = r.split('@').next().unwrap_or(&r).to_string();
        let lic = super::code::card_get(&gstore::global_root(ws), &id).map(|c| c.spdx).unwrap_or_else(|| "licence unknown".into());
        format!("{r} ({lic})")
    });
    s.push_str(&format!("Code: {}\n", code.unwrap_or_else(|| "none: implement the method in our pipeline".into())));
    s.push_str(&format!("Lever {} | GPU estimate {:.2} h\n", m.lever, m.gpu_hours));
    s.push_str(&format!("Minimal-test target: {}\n", guards::cut(&m.ablation, 300)));
    s.push_str("Reproduce first: a single-change transfer test on the parent (smoke, then full), with official code/weights where they exist. Never try to replicate the paper's headline number.");
    Some(s)
}

/// The paper card of the research idea an experimenter brief is for (matched by idea text).
pub fn card_for_idea_text(ws: &Ws, idea_text: &str) -> Option<String> {
    let ideas = crate::ideas::list(ws).ok()?;
    let i = ideas.iter().filter(|i| i.source == IdeaSource::Research && matches!(i.status, IdeaStatus::Running | IdeaStatus::Queued)).find(|i| !i.draft.text.is_empty() && idea_text.starts_with(i.draft.text.trim()))?;
    paper_card(ws, i)
}

/// The paper card of the research idea an experiment ran (auditor).
pub fn card_for_exp(ws: &Ws, exp: &str) -> Option<String> {
    let id = crate::facts::load_card(ws, exp).and_then(|c| c["idea_id"].as_str().map(String::from));
    let ideas = crate::ideas::list(ws).ok()?;
    let i = match id {
        Some(id) => ideas.into_iter().find(|i| i.id == id),
        None => ideas.into_iter().find(|i| i.exp.as_deref() == Some(exp)),
    }?;
    (i.source == IdeaSource::Research).then(|| paper_card(ws, &i)).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strength_caps_and_compute_fit() {
        assert_eq!(cap_strength("A", false, true).0, "B");
        assert_eq!(cap_strength("A", false, false).0, "C");
        assert_eq!(cap_strength("a", true, false), ("A".into(), None));
        assert_eq!(cap_strength("B", false, false).0, "C");
        assert_eq!(cap_strength("B", false, true), ("B".into(), None));
        assert_eq!(cap_strength("Z", false, false).0, "C");
        assert_eq!(compute_fit(Some(2.0), 30.0), "fits");
        assert!(compute_fit(Some(12.0), 30.0).starts_with("too_big"));
        assert_eq!(compute_fit(None, 30.0), "unknown");
    }
}
