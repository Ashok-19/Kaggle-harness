//! Typed facts store `<ws>/facts.jsonl` (docs/token-efficiency.md P0 §3): what stops re-deriving.
//!
//! - A fact has a kind (data, cv, metric, transfer, env, method), a key, a claim, a value and
//!   evidence (`{exp, key}` pairs). The harness accepts a proposed fact only if its number (or
//!   text) appears in the cited evidence: result-card JSON fields, `HK_REPORT` lines in
//!   `jobs/<exp>/*/log.txt`, the acceptance output, the data profile (`exp: "profile"`), the
//!   CV→LB transfer points (`exp: <exp>, key: "lb"`) or the environment probe (`exp: "env"`).
//! - Supersession is explicit and done here: an accepted fact with the same kind+key as an
//!   active one supersedes it (the old row gets `superseded_by`).
//! - Pre-registered tests close mechanically (`close_preregistered`) when the numbers decide them.
//!
//! The file is append-only; the last row of an id wins (like `ideas.jsonl`).

use crate::paths::Ws;
use crate::store;
use anyhow::Result;
use chrono::{DateTime, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum FactKind {
    Data,
    Cv,
    Metric,
    Transfer,
    Env,
    Method,
}

impl FactKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            FactKind::Data => "data",
            FactKind::Cv => "cv",
            FactKind::Metric => "metric",
            FactKind::Transfer => "transfer",
            FactKind::Env => "env",
            FactKind::Method => "method",
        }
    }
    #[allow(dead_code)]
    pub const ALL: [FactKind; 6] = [FactKind::Data, FactKind::Cv, FactKind::Metric, FactKind::Transfer, FactKind::Env, FactKind::Method];
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FactStatus {
    Active,
    Superseded,
    Rejected,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Evidence {
    pub exp: String,
    pub key: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Fact {
    pub id: String,
    pub ts: DateTime<Utc>,
    pub kind: FactKind,
    pub key: String,
    pub claim: String,
    pub value: Value,
    pub evidence: Vec<Evidence>,
    pub status: FactStatus,
    #[serde(default)]
    pub superseded_by: Option<String>,
    #[serde(default)]
    pub supersedes: Option<String>,
    /// "auditor", "harness", "strategist".
    pub source: String,
    /// What the harness found in the evidence.
    #[serde(default)]
    pub verified: String,
    /// The signed result the fact rests on (method/metric facts that state a direction, or any
    /// fact given one); None on older rows and on facts without a direction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding: Option<Binding>,
}

/// A signed (exp, metric, delta): the experiment, the card field the delta comes from (or the
/// metric's name), and the card's gain (positive = better).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Binding {
    pub exp: String,
    #[serde(default)]
    pub metric: String,
    pub delta: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FactDraft {
    pub kind: FactKind,
    #[serde(default)]
    pub key: Option<String>,
    pub claim: String,
    pub value: Value,
    pub evidence: Vec<Evidence>,
    #[serde(default)]
    pub binding: Option<Binding>,
}

#[derive(Debug)]
pub enum Proposal {
    Accepted(Fact),
    Rejected(String),
}

pub const MAX_FACTS_PER_VERDICT: usize = 15;

pub fn facts_path(ws: &Ws) -> PathBuf {
    ws.root.join("facts.jsonl")
}

pub fn prereg_path(ws: &Ws) -> PathBuf {
    ws.root.join("prereg.jsonl")
}

/// All facts, last row per id, in first-seen order.
pub fn all(ws: &Ws) -> Result<Vec<Fact>> {
    let rows: Vec<Fact> = store::read_jsonl(&facts_path(ws))?;
    let mut order: Vec<String> = vec![];
    let mut map = std::collections::HashMap::new();
    for r in rows {
        if !map.contains_key(&r.id) {
            order.push(r.id.clone());
        }
        map.insert(r.id.clone(), r);
    }
    Ok(order.into_iter().filter_map(|id| map.remove(&id)).collect())
}

/// Active facts of the given kinds (all kinds when empty), oldest first.
pub fn active(ws: &Ws, kinds: &[FactKind]) -> Result<Vec<Fact>> {
    Ok(all(ws)?
        .into_iter()
        .filter(|f| f.status == FactStatus::Active && (kinds.is_empty() || kinds.contains(&f.kind)))
        .collect())
}

/// Brief section: the newest `max` active facts of these kinds, one line each.
pub fn brief_section(ws: &Ws, kinds: &[FactKind], max: usize) -> String {
    let fs = active(ws, kinds).unwrap_or_default();
    if fs.is_empty() {
        return "FACTS (harness-verified): none yet.".into();
    }
    let skip = fs.len().saturating_sub(max);
    let mut out = format!(
        "FACTS (harness-verified against the cited evidence; newer facts supersede older ones; do not re-derive these){}:\n",
        if skip > 0 { format!(", newest {max} of {}", fs.len()) } else { String::new() }
    );
    for f in fs.iter().skip(skip) {
        let mut ev: Vec<String> = f.evidence.iter().map(|e| format!("{}:{}", e.exp, e.key)).collect();
        if let Some(b) = &f.binding {
            ev.push(format!("{} {} {:+}", b.exp, b.metric, b.delta));
        }
        out.push_str(&format!(
            "- {} [{}] {} = {} ({})\n",
            f.id,
            f.kind.as_str(),
            crate::cards::cut_head(&f.claim.split_whitespace().collect::<Vec<_>>().join(" "), 200),
            crate::cards::num(&f.value),
            ev.join(", ")
        ));
    }
    out.trim_end().to_string()
}

/// Priority of a fact kind in the strategist brief (T3): data, CV and transfer facts are what a
/// plan rests on; method facts ("X helped once") come last. Lower = kept first.
pub fn kind_rank(k: FactKind) -> u8 {
    match k {
        FactKind::Data => 0,
        FactKind::Cv => 1,
        FactKind::Transfer => 2,
        FactKind::Metric => 3,
        FactKind::Env => 4,
        FactKind::Method => 5,
    }
}

/// Strategist brief section (T3): at most `max` active facts, chosen by kind priority
/// (data, cv, transfer, metric, env, method) and then newest first; listed in that order.
pub fn brief_section_ranked(ws: &Ws, max: usize) -> String {
    ranked_section(active(ws, &[]).unwrap_or_default(), max)
}

/// [`brief_section_ranked`] over given facts. Pure.
pub fn ranked_section(mut fs: Vec<Fact>, max: usize) -> String {
    if fs.is_empty() {
        return "FACTS (harness-verified): none yet.".into();
    }
    let total = fs.len();
    fs.sort_by(|a, b| kind_rank(a.kind).cmp(&kind_rank(b.kind)).then(b.ts.cmp(&a.ts)).then(b.id.cmp(&a.id)));
    fs.truncate(max);
    let mut out = format!(
        "FACTS (harness-verified against the cited evidence; newer facts supersede older ones; do not re-derive these; data/cv/transfer first){}:\n",
        if total > max { format!(", {max} of {total}") } else { String::new() }
    );
    for f in &fs {
        let mut ev: Vec<String> = f.evidence.iter().map(|e| format!("{}:{}", e.exp, e.key)).collect();
        if let Some(b) = &f.binding {
            ev.push(format!("{} {} {:+}", b.exp, b.metric, b.delta));
        }
        out.push_str(&format!(
            "- {} [{}] {} = {} ({})\n",
            f.id,
            f.kind.as_str(),
            crate::cards::cut_head(&f.claim.split_whitespace().collect::<Vec<_>>().join(" "), 200),
            crate::cards::num(&f.value),
            ev.join(", ")
        ));
    }
    out.trim_end().to_string()
}

// ---------------------------------------------------------------------------------------------
// Evidence lookup
// ---------------------------------------------------------------------------------------------

fn valid_exp(s: &str) -> bool {
    s.len() == 5 && s.starts_with('e') && s[1..].bytes().all(|b| b.is_ascii_digit())
}

fn dot_get<'a>(v: &'a Value, path: &str) -> Option<&'a Value> {
    let mut cur = v;
    for part in path.split('.') {
        cur = match cur {
            Value::Object(m) => m.get(part)?,
            Value::Array(a) => a.get(part.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(cur)
}

/// `HK_REPORT {...}` objects in a log text.
pub fn hk_reports(log: &str) -> Vec<Value> {
    log.lines()
        .filter_map(|l| l.find("HK_REPORT ").map(|i| &l[i + 10..]))
        .filter_map(|j| serde_json::from_str::<Value>(j.trim()).ok())
        .filter(|v| v.is_object())
        .collect()
}

/// All `HK_REPORT` objects of an experiment: card `reports` plus every `jobs/<exp>/*/log.txt`.
pub fn exp_reports(ws: &Ws, exp: &str) -> Vec<Value> {
    let mut out = vec![];
    if let Some(card) = load_card(ws, exp) {
        if let Some(a) = card.get("reports").and_then(|r| r.as_array()) {
            out.extend(a.iter().cloned());
        }
    }
    let mut logs: Vec<PathBuf> = std::fs::read_dir(ws.jobs_dir().join(exp))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path().join("log.txt"))
        .filter(|p| p.exists())
        .collect();
    // full before smoke: the full run's numbers are the evidence of record.
    logs.sort_by_key(|p| !p.to_string_lossy().contains("/full/"));
    for p in logs {
        if let Ok(t) = std::fs::read_to_string(&p) {
            out.extend(hk_reports(&t));
        }
    }
    out
}

pub fn load_card(ws: &Ws, exp: &str) -> Option<Value> {
    if !valid_exp(exp) {
        return None;
    }
    std::fs::read_to_string(ws.cards_dir().join(format!("{exp}.json"))).ok().and_then(|t| serde_json::from_str(&t).ok())
}

fn numbers_in(text: &str) -> Vec<f64> {
    static R: OnceLock<Regex> = OnceLock::new();
    let r = R.get_or_init(|| Regex::new(r"[+-]?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?").unwrap());
    r.find_iter(text).filter_map(|m| m.as_str().parse().ok()).collect()
}

/// Values found for one evidence pointer, each with a short description of where it came from.
pub fn lookup(ws: &Ws, ev: &Evidence) -> Vec<(String, Value)> {
    let mut out = vec![];
    let key = ev.key.trim();
    if key.is_empty() {
        return out;
    }
    match ev.exp.as_str() {
        "profile" | "data" => {
            if let Ok(t) = std::fs::read_to_string(ws.split_dir().join("profile.json")) {
                if let Ok(p) = serde_json::from_str::<Value>(&t) {
                    if let Some(v) = dot_get(&p, key) {
                        out.push((format!("profile.{key}"), v.clone()));
                    }
                }
            }
        }
        "env" => {
            let line = crate::context::env_line();
            if line.to_lowercase().contains(&key.to_lowercase()) {
                out.push(("environment probe".into(), Value::String(line)));
            }
        }
        exp if valid_exp(exp) => {
            if let Some(card) = load_card(ws, exp) {
                if let Some(v) = dot_get(&card, key) {
                    out.push((format!("card {exp}.{key}"), v.clone()));
                }
                if key == "acceptance" || key == "acceptance.detail" {
                    if let Some(d) = card.pointer("/acceptance/detail").and_then(|x| x.as_str()) {
                        for n in numbers_in(d) {
                            out.push((format!("card {exp} acceptance detail"), json!(n)));
                        }
                    }
                }
            }
            for (i, r) in exp_reports(ws, exp).iter().enumerate() {
                if let Some(v) = r.get(key) {
                    out.push((format!("HK_REPORT {exp} #{}.{key}", i + 1), v.clone()));
                }
            }
            if matches!(key, "lb" | "transfer.lb" | "transfer.holdout") {
                if let Ok(st) = crate::context::load_state(ws) {
                    for t in st.transfer.iter().filter(|t| t.exp == exp) {
                        let v = if key == "transfer.holdout" { t.holdout } else { t.lb };
                        out.push((format!("transfer {exp}"), json!(v)));
                    }
                }
            }
        }
        _ => {}
    }
    out
}

/// Number of decimals written in a numeric literal (for the rounding tolerance).
fn decimals(v: f64) -> u32 {
    let s = format!("{v}");
    if s.contains('e') || s.contains('E') {
        return 6;
    }
    s.split('.').nth(1).map(|d| d.len() as u32).unwrap_or(0)
}

/// Claimed `v` matches actual `a` up to the claim's stated precision (a claim of 0.028 matches
/// 0.02809; 0.03 matches 0.0281: it rounds to 0.03). An integer claim matches only that integer
/// (687 is not 686.6; 1 is not 0.51): counts are exact, and a rounded value is written with
/// its decimals.
pub fn matches_number(v: f64, a: f64) -> bool {
    let d = decimals(v).min(9);
    if d == 0 {
        return (v - a).abs() <= 1e-12 + 1e-9 * a.abs();
    }
    let tol = 0.5 * 10f64.powi(-(d as i32)) + 1e-12 + 1e-9 * a.abs();
    (v - a).abs() <= tol
}

fn as_number(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().trim_start_matches('+').parse().ok(),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    }
}

/// Check a draft against its evidence, then (method and metric facts) its direction against
/// the result card. Ok(description) or Err(reason).
#[allow(dead_code)]
pub fn verify(ws: &Ws, d: &FactDraft) -> std::result::Result<String, String> {
    verify_bound(ws, d).map(|(s, _)| s)
}

/// `verify` plus the binding the fact rests on (given by the draft or derived from the card).
fn verify_bound(ws: &Ws, d: &FactDraft) -> std::result::Result<(String, Option<Binding>), String> {
    let found = verify_value(ws, d)?;
    match bind(ws, d)? {
        Some(b) => {
            let desc = format!("{found}; bound to {} {} {:+}", b.exp, b.metric, b.delta);
            Ok((desc, Some(b)))
        }
        None => Ok((found, None)),
    }
}

/// The card's signed improvement over the champion of its time (positive = better, whatever the
/// metric's direction): `gain_vs_champion`, else `acceptance.gain`.
pub fn card_delta(card: &Value) -> Option<(f64, &'static str)> {
    card.get("gain_vs_champion")
        .and_then(|x| x.as_f64())
        .map(|g| (g, "gain_vs_champion"))
        .or_else(|| card.pointer("/acceptance/gain").and_then(|x| x.as_f64()).map(|g| (g, "acceptance.gain")))
}

/// Direction a claim asserts with evaluative words: +1 (improves, better, beats,
/// outperforms, helps), −1 (worse, hurts, degrades, regresses, underperforms), None when it
/// says neither, both, or negates ("does not improve"). Raw-metric words (increase, decrease,
/// lower, drop) are left out: a lower RMSE is an improvement, and the card's gain is oriented.
/// "gain" is left out too: it names the quantity ("a gain of -0.02") as often as a direction.
pub fn claim_direction(claim: &str) -> Option<f64> {
    static P: OnceLock<Regex> = OnceLock::new();
    static POS: OnceLock<Regex> = OnceLock::new();
    static NEG: OnceLock<Regex> = OnceLock::new();
    static NOT: OnceLock<Regex> = OnceLock::new();
    let pb = P.get_or_init(|| Regex::new(r"(?i)\bp\s*\(\s*better\s*\)").unwrap());
    let pos = POS.get_or_init(|| Regex::new(r"(?i)\b(improv(e|es|ed|ing|ement|ements)|better|beats?|outperform(s|ed)?|helps?|helped)\b").unwrap());
    let neg = NEG.get_or_init(|| Regex::new(r"(?i)\b(worse|worsen(s|ed)?|hurts?|degrad(e|es|ed|ation)|regress(es|ed|ion)?|underperform(s|ed)?)\b").unwrap());
    let not = NOT.get_or_init(|| Regex::new(r"(?i)\b(not|no|never|without|fails?|failed|cannot)\b|n't\b").unwrap());
    let c = pb.replace_all(claim, " ");
    if not.is_match(&c) {
        return None;
    }
    match (pos.is_match(&c), neg.is_match(&c)) {
        (true, false) => Some(1.0),
        (false, true) => Some(-1.0),
        _ => None,
    }
}

/// Bind a fact to a signed (exp, metric, delta). An explicit `binding` (any kind) must agree in
/// sign and value with the card's gain. A method or metric fact whose claim states a direction
/// is bound to the first cited experiment whose card has a gain, and refused when the card's
/// gain has the other sign. Facts without a direction or without a card gain stay unbound.
fn bind(ws: &Ws, d: &FactDraft) -> std::result::Result<Option<Binding>, String> {
    let dir = claim_direction(&d.claim);
    let sign_word = |s: f64| if s > 0.0 { "an improvement" } else { "a loss" };
    if let Some(b) = &d.binding {
        if !valid_exp(&b.exp) {
            return Err(format!("binding exp '{}' is not an experiment id (e0007)", b.exp));
        }
        let card = load_card(ws, &b.exp).ok_or_else(|| format!("binding: {} has no result card", b.exp))?;
        let (gain, field) = card_delta(&card).ok_or_else(|| format!("binding: card {} has no gain_vs_champion or acceptance.gain", b.exp))?;
        if b.delta != 0.0 && gain != 0.0 && b.delta.signum() != gain.signum() {
            return Err(format!("binding delta {:+} has the wrong sign: card {}.{field} = {gain:+}", b.delta, b.exp));
        }
        if !matches_number(b.delta, gain) {
            return Err(format!("binding delta {:+} does not match card {}.{field} = {gain:+}", b.delta, b.exp));
        }
        if let Some(s) = dir {
            if gain != 0.0 && gain.signum() != s {
                return Err(format!("the claim states {} but card {}.{field} = {gain:+}", sign_word(s), b.exp));
            }
        }
        let metric = if b.metric.trim().is_empty() { field.to_string() } else { b.metric.trim().chars().take(60).collect() };
        return Ok(Some(Binding { exp: b.exp.clone(), metric, delta: gain }));
    }
    if !matches!(d.kind, FactKind::Method | FactKind::Metric) {
        return Ok(None);
    }
    let Some(s) = dir else { return Ok(None) };
    for e in d.evidence.iter().filter(|e| valid_exp(&e.exp)) {
        let Some((gain, field)) = load_card(ws, &e.exp).as_ref().and_then(card_delta) else { continue };
        if gain != 0.0 && gain.signum() != s {
            return Err(format!("the claim states {} but card {}.{field} = {gain:+}: state the sign the card shows", sign_word(s), e.exp));
        }
        return Ok(Some(Binding { exp: e.exp.clone(), metric: field.into(), delta: gain }));
    }
    Ok(None)
}

/// Check a draft's value against its evidence. Ok(description) or Err(reason).
fn verify_value(ws: &Ws, d: &FactDraft) -> std::result::Result<String, String> {
    if d.evidence.is_empty() {
        return Err("no evidence cited: give at least one {exp, key}".into());
    }
    let mut found: Vec<Vec<(String, Value)>> = vec![];
    for e in &d.evidence {
        let vals = lookup(ws, e);
        if vals.is_empty() {
            return Err(format!("evidence {}:{} not found (card field, HK_REPORT key, acceptance, profile, lb or env)", e.exp, e.key));
        }
        found.push(vals);
    }
    let claimed = match &d.value {
        Value::Number(_) => as_number(&d.value),
        Value::String(s) => s.trim().trim_end_matches('%').trim_end().trim_start_matches('+').parse::<f64>().ok(),
        _ => None,
    };
    // A fraction in the evidence may be claimed as a percentage only when the claim says '%'.
    let pct = d.claim.contains('%') || matches!(&d.value, Value::String(s) if s.contains('%'));
    match claimed {
        Some(v) => {
            for vals in &found {
                for (src, a) in vals {
                    if let Some(a) = as_number(a) {
                        if matches_number(v, a) || (pct && matches_number(v, a * 100.0)) {
                            return Ok(format!("{src} = {}", crate::cards::num(&json!(a))));
                        }
                    }
                    if let Value::String(t) = a {
                        if numbers_in(t).iter().any(|a| matches_number(v, *a)) {
                            return Ok(format!("{src} contains {v}"));
                        }
                    }
                }
            }
            // A derived difference of the first two cited values (a − b).
            if found.len() >= 2 {
                for (sa, a) in &found[0] {
                    for (sb, b) in &found[1] {
                        if let (Some(a), Some(b)) = (as_number(a), as_number(b)) {
                            if matches_number(v, a - b) {
                                return Ok(format!("{sa} − {sb} = {}", crate::cards::num(&json!(a - b))));
                            }
                        }
                    }
                }
            }
            let seen: Vec<String> = found
                .iter()
                .flatten()
                .take(6)
                .map(|(s, a)| format!("{s} = {}", crate::cards::cut_head(&crate::cards::num(a), 60)))
                .collect();
            Err(format!("value {v} does not appear in the cited evidence (found: {})", seen.join("; ")))
        }
        None => {
            let want = match &d.value {
                Value::String(s) => s.trim().to_lowercase(),
                Value::Bool(b) => b.to_string(),
                other => other.to_string().to_lowercase(),
            };
            if want.is_empty() {
                return Err("value is empty".into());
            }
            for vals in &found {
                for (src, a) in vals {
                    let text = match a {
                        Value::String(s) => s.to_lowercase(),
                        other => other.to_string().to_lowercase(),
                    };
                    if text.contains(&want) {
                        return Ok(format!("{src} contains \"{want}\""));
                    }
                }
            }
            Err(format!("value \"{want}\" does not appear in the cited evidence"))
        }
    }
}

fn next_id(existing: &[Fact]) -> String {
    let max = existing.iter().filter_map(|f| f.id.strip_prefix('f').and_then(|n| n.parse::<u32>().ok())).max().unwrap_or(0);
    format!("f{:04}", max + 1)
}

fn norm_key(d: &FactDraft) -> String {
    let raw = match d.key.as_deref().map(str::trim).filter(|k| !k.is_empty()) {
        Some(k) => k.to_string(),
        None => d.evidence.iter().map(|e| e.key.clone()).collect::<Vec<_>>().join("-"),
    };
    raw.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | ':' | '-' | '_') { c } else { '_' }).take(80).collect()
}

/// Propose a fact: verified against its evidence, then appended; an active fact with the same
/// kind+key is superseded (recorded on both rows). Rejections are not stored.
pub fn propose(ws: &Ws, d: FactDraft, source: &str) -> Result<Proposal> {
    if d.claim.trim().is_empty() {
        return Ok(Proposal::Rejected("claim is empty".into()));
    }
    if d.claim.chars().count() > 400 {
        return Ok(Proposal::Rejected("claim too long (400 chars max)".into()));
    }
    if d.evidence.len() > 6 {
        return Ok(Proposal::Rejected("at most 6 evidence pointers".into()));
    }
    let (verified, binding) = match verify_bound(ws, &d) {
        Ok(v) => v,
        Err(e) => return Ok(Proposal::Rejected(e)),
    };
    let existing = all(ws)?;
    let key = norm_key(&d);
    // An identical active fact (same kind, key and value) is not re-added.
    if let Some(f) = existing.iter().find(|f| f.status == FactStatus::Active && f.kind == d.kind && f.key == key && f.value == d.value) {
        return Ok(Proposal::Accepted(f.clone()));
    }
    let id = next_id(&existing);
    let old = existing.iter().find(|f| f.status == FactStatus::Active && f.kind == d.kind && f.key == key).cloned();
    let fact = Fact {
        id: id.clone(),
        ts: Utc::now(),
        kind: d.kind,
        key,
        claim: d.claim.trim().to_string(),
        value: d.value,
        evidence: d.evidence,
        status: FactStatus::Active,
        superseded_by: None,
        supersedes: old.as_ref().map(|o| o.id.clone()),
        source: source.into(),
        verified,
        binding,
    };
    store::append_jsonl(&facts_path(ws), &fact)?;
    if let Some(mut o) = old {
        o.status = FactStatus::Superseded;
        o.superseded_by = Some(id);
        o.ts = Utc::now();
        store::append_jsonl(&facts_path(ws), &o)?;
    }
    Ok(Proposal::Accepted(fact))
}

/// Parse fact drafts from a tool argument (array of objects), at most `max`.
pub fn parse_drafts(v: Option<&Value>, max: usize) -> std::result::Result<Vec<FactDraft>, String> {
    let arr = match v {
        None | Some(Value::Null) => return Ok(vec![]),
        Some(Value::Array(a)) => a,
        _ => return Err("'facts' must be an array of fact objects".into()),
    };
    if arr.len() > max {
        return Err(format!("'facts' has at most {max} items, got {}", arr.len()));
    }
    arr.iter()
        .enumerate()
        .map(|(i, x)| serde_json::from_value::<FactDraft>(x.clone()).map_err(|e| format!("facts[{i}]: {e}")))
        .collect()
}

/// JSON schema of one fact draft (for tool definitions; static text only).
pub fn draft_schema() -> Value {
    json!({"type": "object", "properties": {
        "kind": {"type": "string", "enum": ["data", "cv", "metric", "transfer", "env", "method"]},
        "key": {"type": "string", "description": "Stable name; a later fact with the same kind and key supersedes this one."},
        "claim": {"type": "string", "description": "The fact in one sentence."},
        "value": {"description": "The number (or short text) the claim rests on; it must appear in the evidence."},
        "evidence": {"type": "array", "minItems": 1, "maxItems": 6, "items": {"type": "object", "properties": {
            "exp": {"type": "string", "description": "Experiment id (e0007), or profile, or env."},
            "key": {"type": "string", "description": "Card field (holdout, acceptance.p_better), HK_REPORT key, profile path, lb, or package name."}
        }, "required": ["exp", "key"], "additionalProperties": false}},
        "binding": {"type": "object", "description": "Optional, for a claimed improvement or loss: the experiment, the metric and the signed delta (positive = better). It must match the result card's gain_vs_champion in sign and value; a method or metric claim that says improves/better/worse is bound to its cited experiment's card even without it.", "properties": {
            "exp": {"type": "string"},
            "metric": {"type": "string"},
            "delta": {"type": "number"}
        }, "required": ["exp", "delta"], "additionalProperties": false}
    }, "required": ["kind", "claim", "value", "evidence"], "additionalProperties": false})
}

// ---------------------------------------------------------------------------------------------
// Pre-registered tests
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TestStatus {
    Confirmed,
    Refuted,
    Open,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Closing {
    pub ts: DateTime<Utc>,
    pub idea: String,
    pub exp: String,
    pub status: TestStatus,
    pub detail: String,
    /// Set when this closing was carried over from an auditor follow-up idea.
    #[serde(default)]
    pub via: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Op {
    Gt,
    Ge,
    Lt,
    Le,
}

impl Op {
    fn eval(&self, a: f64, b: f64) -> bool {
        match self {
            Op::Gt => a > b,
            Op::Ge => a >= b,
            Op::Lt => a < b,
            Op::Le => a <= b,
        }
    }
    fn sym(&self) -> &'static str {
        match self {
            Op::Gt => ">",
            Op::Ge => "≥",
            Op::Lt => "<",
            Op::Le => "≤",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Term {
    One(String),
    Diff(String, String),
}

#[derive(Clone, Debug, PartialEq)]
struct Cond {
    term: Term,
    op: Op,
    rhs: f64,
}

const OP_RE: &str = r"(?:>=|≥|=>|>|<=|≤|<|is greater than or equal to|is greater than|greater than|is at least|of at least|at least|is above|above|exceeds|is below|below|is less than|less than|at most)";

fn parse_op(s: &str) -> Option<Op> {
    let s = s.trim();
    Some(match s {
        ">=" | "≥" | "=>" | "is greater than or equal to" | "is at least" | "of at least" | "at least" => Op::Ge,
        ">" | "is greater than" | "greater than" | "is above" | "above" | "exceeds" => Op::Gt,
        "<=" | "≤" | "at most" => Op::Le,
        "<" | "is below" | "below" | "is less than" | "less than" => Op::Lt,
        _ => return None,
    })
}

fn re_cmp() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        // TERM (minus|−|- TERM)? OP NUMBER ; TERM = 1-4 words (letters, digits, _, parentheses).
        let word = r"[A-Za-z][\w()]*";
        Regex::new(&format!(
            r"(?i)(?P<a>{word}(?:\s+{word}){{0,3}}?)\s*(?:(?:\s+minus\s+|\s*[−–-]\s+|\s+[−–]\s*)(?P<b>{word}(?:\s+{word}){{0,3}}?))?\s*(?P<op>{OP_RE})\s*(?P<n>[+-]?\d*\.?\d+)"
        ))
        .unwrap()
    })
}

fn re_cmp_word() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(&format!(r"(?i)(?:{OP_RE})\s*[+-]?\d|\bbeats?\b|\bby\s+[≥>]")).unwrap())
}

const STOP: &[&str] = &["the", "a", "an", "is", "if", "and", "with", "of", "its", "our", "on", "in", "than", "that", "paired", "bootstrap", "confirm", "refute", "probe", "score", "mean", "value", "only", "also", "both"];

fn term_tokens(t: &str) -> Vec<String> {
    t.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty() && !STOP.contains(w))
        .map(|w| w.to_string())
        .collect()
}

/// Map a test term to a number for `exp`: HK_REPORT keys (all term tokens in the key's tokens),
/// `holdout`, `P(better)`/`P` (HK_REPORT p_better, else acceptance), `LB` (transfer point).
fn resolve(ws: &Ws, exp: &str, card: &Option<Value>, reports: &[Value], term: &str) -> Option<(f64, String)> {
    let toks = term_tokens(term);
    if toks.is_empty() {
        return None;
    }
    let is = |w: &[&str]| toks.len() == w.len() && toks.iter().zip(w).all(|(a, b)| a == b);
    let p_like = is(&["p"]) || is(&["p", "better"]) || is(&["p(better)"]) || (toks.len() <= 2 && toks[0] == "p" && toks.get(1).map_or(true, |t| t == "better"));
    if p_like {
        for r in reports {
            if let Some(v) = r.get("p_better").and_then(|x| x.as_f64()) {
                return Some((v, "p_better".into()));
            }
        }
        return card.as_ref().and_then(|c| c.pointer("/acceptance/p_better")).and_then(|x| x.as_f64()).map(|v| (v, "acceptance.p_better".into()));
    }
    if is(&["holdout"]) {
        return card.as_ref().and_then(|c| c.get("holdout")).and_then(|x| x.as_f64()).map(|v| (v, "holdout".into()));
    }
    if is(&["lb"]) || is(&["leaderboard"]) || is(&["public", "lb"]) {
        let st = crate::context::load_state(ws).ok()?;
        return st.transfer.iter().rev().find(|t| t.exp == exp).map(|t| (t.lb, "lb".into()));
    }
    // HK_REPORT key whose '_'-tokens contain every term token; a unique key wins.
    let mut hits: Vec<(String, f64)> = vec![];
    for r in reports {
        if let Some(o) = r.as_object() {
            for (k, v) in o {
                let kt: Vec<String> = k.to_lowercase().split('_').map(String::from).collect();
                if toks.iter().all(|t| kt.contains(t)) && kt.len() <= toks.len() + 1 {
                    if let Some(x) = v.as_f64() {
                        if !hits.iter().any(|(hk, _)| hk == k) {
                            hits.push((k.clone(), x));
                        }
                    }
                }
            }
        }
    }
    if hits.len() == 1 {
        let (k, v) = hits.remove(0);
        return Some((v, k));
    }
    // Exact-token-set match breaks ties.
    hits.into_iter().find(|(k, _)| {
        let kt: Vec<String> = k.to_lowercase().split('_').map(String::from).collect();
        kt.len() == toks.len()
    })
    .map(|(k, v)| (v, k))
}

fn sentences(t: &str) -> Vec<String> {
    // Split on ". " / ";" but not inside decimals.
    let mut out = vec![];
    let mut cur = String::new();
    let chars: Vec<char> = t.chars().collect();
    for (i, c) in chars.iter().enumerate() {
        let next = chars.get(i + 1).copied().unwrap_or(' ');
        if (*c == '.' && (next.is_whitespace() || i + 1 == chars.len())) || *c == ';' || *c == '\n' {
            if !cur.trim().is_empty() {
                out.push(cur.trim().to_string());
            }
            cur.clear();
        } else {
            cur.push(*c);
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim().to_string());
    }
    out
}

/// Evaluate one sentence's conditions. None = it has comparisons we cannot resolve.
fn eval_sentence(ws: &Ws, exp: &str, card: &Option<Value>, reports: &[Value], s: &str) -> Option<Vec<(bool, String)>> {
    // Drop parentheticals such as "(above 0.7933)".
    static P: OnceLock<Regex> = OnceLock::new();
    let paren = P.get_or_init(|| Regex::new(r"\([^()]*\d[^()]*\)").unwrap());
    let s = paren.replace_all(s, "").to_string();
    let mut res = vec![];
    let mut covered = 0usize;
    for m in re_cmp().captures_iter(&s) {
        let a = m.name("a").map(|x| x.as_str()).unwrap_or("");
        let b = m.name("b").map(|x| x.as_str());
        let op = parse_op(&m["op"].to_lowercase())?;
        let rhs: f64 = m["n"].parse().ok()?;
        // The term is the last words before the operator: strip leading filler ("Confirm if ...").
        let a = strip_lead(a);
        let term = match b {
            Some(b) => Term::Diff(a.to_string(), strip_lead(b).to_string()),
            None => Term::One(a.to_string()),
        };
        let (val, desc) = match &term {
            Term::One(t) => {
                let (v, k) = resolve(ws, exp, card, reports, t)?;
                (v, format!("{k} = {}", crate::cards::num(&json!(v))))
            }
            Term::Diff(x, y) => {
                let (vx, kx) = resolve(ws, exp, card, reports, x)?;
                let (vy, ky) = resolve(ws, exp, card, reports, y)?;
                (vx - vy, format!("{kx} − {ky} = {}", crate::cards::num(&json!(vx - vy))))
            }
        };
        let c = Cond { term, op, rhs };
        let ok = c.op.eval(val, c.rhs);
        res.push((ok, format!("{desc} {} {} → {}", c.op.sym(), c.rhs, if ok { "true" } else { "false" })));
        covered += 1;
    }
    // Every comparison-looking phrase must have been parsed.
    let cmp_words = re_cmp_word().find_iter(&s).count();
    if cmp_words > covered {
        return None;
    }
    Some(res)
}

fn strip_lead(t: &str) -> &str {
    let mut t = t.trim();
    for lead in ["confirm if ", "confirmed if ", "refute if ", "refuted if ", "if ", "and ", "with a ", "with ", "the ", "a "] {
        loop {
            let lower = t.to_lowercase();
            if lower.starts_with(lead) {
                t = t[lead.len()..].trim_start();
            } else {
                break;
            }
        }
    }
    t
}

/// Decide a pre-registered test text on an experiment's numbers.
pub fn decide(ws: &Ws, exp: &str, test: &str) -> (TestStatus, String) {
    let card = load_card(ws, exp);
    let reports = exp_reports(ws, exp);
    let mut confirm: Vec<String> = vec![];
    let mut refute: Vec<String> = vec![];
    let mut other: Vec<String> = vec![];
    let mut refute_otherwise = false;
    for s in sentences(test) {
        let l = s.to_lowercase();
        if l.starts_with("confirm") {
            confirm.push(s);
        } else if l.starts_with("refute") {
            if l.contains("otherwise") && !re_cmp_word().is_match(&s) {
                refute_otherwise = true;
            } else {
                refute.push(s);
            }
        } else {
            other.push(s);
        }
    }
    if confirm.is_empty() {
        return (TestStatus::Open, "no 'Confirm if …' clause to evaluate".into());
    }
    // Other sentences with comparisons are extra requirements; they must be resolvable too.
    let mut details = vec![];
    let mut all_true = true;
    for s in confirm.iter().chain(other.iter()) {
        match eval_sentence(ws, exp, &card, &reports, s) {
            Some(rs) => {
                for (ok, d) in rs {
                    all_true &= ok;
                    details.push(d);
                }
            }
            None => return (TestStatus::Open, format!("cannot evaluate \"{}\" mechanically; left to the auditor", crate::cards::cut_head(s, 120))),
        }
    }
    if details.is_empty() {
        return (TestStatus::Open, "no comparison found in the test".into());
    }
    let mut refuted_by = vec![];
    for s in &refute {
        match eval_sentence(ws, exp, &card, &reports, s) {
            Some(rs) => {
                for (ok, d) in rs {
                    if ok {
                        refuted_by.push(d);
                    }
                }
            }
            None => return (TestStatus::Open, format!("cannot evaluate \"{}\" mechanically; left to the auditor", crate::cards::cut_head(s, 120))),
        }
    }
    let detail = details.join("; ");
    if !refuted_by.is_empty() {
        return (TestStatus::Refuted, format!("refute clause holds: {}", refuted_by.join("; ")));
    }
    if all_true {
        (TestStatus::Confirmed, detail)
    } else if refute_otherwise || !refute.is_empty() {
        (TestStatus::Refuted, detail)
    } else {
        (TestStatus::Refuted, detail)
    }
}

pub fn closings(ws: &Ws) -> Result<Vec<Closing>> {
    store::read_jsonl(&prereg_path(ws))
}

#[allow(dead_code)]
fn latest_ideas(ws: &Ws) -> Vec<crate::model::Idea> {
    crate::ideas::list(ws).unwrap_or_default()
}

#[allow(dead_code)]
fn idea_of_exp(ws: &Ws, ideas: &[crate::model::Idea], exp: &str) -> Option<crate::model::Idea> {
    if let Some(id) = load_card(ws, exp).and_then(|c| c.get("idea_id").and_then(|x| x.as_str()).map(String::from)) {
        if let Some(i) = ideas.iter().find(|i| i.id == id) {
            return Some(i.clone());
        }
    }
    ideas.iter().rev().find(|i| i.exp.as_deref() == Some(exp)).cloned()
}

/// Close the pre-registered test of the idea `exp` ran, when its numbers decide it. A decided
/// closing of an auditor follow-up idea (one that builds on exp P) is carried over to P's idea
/// when that one is still open: the auditor proposes such follow-ups precisely to finish a test.
/// Decided closings are also written as a `method` fact. Returns the new closings.
#[allow(dead_code)] // integration: called by step/daemon after a run is scored
pub fn close_preregistered(ws: &Ws, exp: &str) -> Result<Vec<Closing>> {
    let ideas = latest_ideas(ws);
    let Some(idea) = idea_of_exp(ws, &ideas, exp) else {
        return Ok(vec![]);
    };
    let prior = closings(ws)?;
    let decided = |id: &str| prior.iter().any(|c| c.idea == id && c.status != TestStatus::Open);
    if decided(&idea.id) || idea.draft.test.trim().is_empty() {
        return Ok(vec![]);
    }
    let (status, detail) = decide(ws, exp, &idea.draft.test);
    let mut out = vec![Closing { ts: Utc::now(), idea: idea.id.clone(), exp: exp.into(), status, detail: detail.clone(), via: None }];
    if status != TestStatus::Open && idea.source == crate::model::IdeaSource::Auditor {
        if let Some(pexp) = idea.draft.parent.as_deref() {
            if let Some(pidea) = idea_of_exp(ws, &ideas, pexp) {
                if pidea.id != idea.id && !decided(&pidea.id) {
                    out.push(Closing {
                        ts: Utc::now(),
                        idea: pidea.id.clone(),
                        exp: exp.into(),
                        status,
                        detail: format!("via {} (auditor follow-up to finish this test on {pexp}): {detail}", idea.id),
                        via: Some(idea.id.clone()),
                    });
                }
            }
        }
    }
    for c in &out {
        store::append_jsonl(&prereg_path(ws), c)?;
    }
    if status != TestStatus::Open {
        // Mechanical fact: the first numeric comparison of the decision.
        let mut ev = vec![];
        let mut val = Value::Null;
        if let Some(first) = detail.split(';').next() {
            // "cv_wcg − cv_gender = 0.02809 > 0.01 → true" or "holdout = 0.84 ≥ 0.8 → true"
            let lhs = first.split(" = ").next().unwrap_or("");
            let keys: Vec<&str> = lhs.split(" − ").map(str::trim).collect();
            let num_s = first.split(" = ").nth(1).and_then(|r| r.split_whitespace().next()).unwrap_or("");
            if let Ok(n) = num_s.parse::<f64>() {
                val = json!(n);
                for k in keys {
                    ev.push(Evidence { exp: exp.into(), key: k.into() });
                }
                // The detail text is rounded; take the exact value from the cited evidence when
                // it resolves to one number close to it (integers must match exactly in verify).
                if let Some(e0) = ev.first() {
                    let exact: Vec<f64> = lookup(ws, e0).into_iter().filter_map(|(_, v)| v.as_f64()).filter(|x| (x - n).abs() <= 0.5 * n.abs().max(1e-6) + 1e-6).collect();
                    if exact.len() == 1 {
                        val = json!(exact[0]);
                    }
                }
            }
        }
        if !ev.is_empty() {
            let ids: Vec<&str> = out.iter().map(|c| c.idea.as_str()).collect();
            let claim = format!(
                "pre-registered test of {} {} by {exp}: {}",
                ids.join(" and "),
                if status == TestStatus::Confirmed { "confirmed" } else { "refuted" },
                crate::cards::cut_head(&detail, 220)
            );
            let _ = propose(ws, FactDraft { kind: FactKind::Method, key: Some(format!("prereg:{}", idea.id)), claim, value: val, evidence: ev, binding: None }, "harness")?;
        }
    }
    Ok(out)
}

/// Brief lines for pre-registered tests: decided ones and the ones left open for the auditor.
pub fn prereg_section(ws: &Ws, max: usize) -> String {
    let cs = closings(ws).unwrap_or_default();
    if cs.is_empty() {
        return String::new();
    }
    let skip = cs.len().saturating_sub(max);
    let mut out = String::from("PRE-REGISTERED TESTS (closed by the harness from HK_REPORT/acceptance numbers):\n");
    for c in cs.iter().skip(skip) {
        out.push_str(&format!(
            "- {} {} by {}: {}\n",
            c.idea,
            match c.status {
                TestStatus::Confirmed => "CONFIRMED",
                TestStatus::Refuted => "REFUTED",
                TestStatus::Open => "open (auditor)",
            },
            c.exp,
            crate::cards::cut_head(&c.detail, 200)
        ));
    }
    out.trim_end().to_string()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn tmp_ws() -> (tempfile::TempDir, Ws) {
        let d = tempfile::tempdir().unwrap();
        let ws = Ws { slug: "t".into(), root: d.path().join("ws") };
        for p in [ws.split_dir(), ws.work_dir(), ws.cards_dir(), ws.jobs_dir(), ws.runs_dir()] {
            std::fs::create_dir_all(p).unwrap();
        }
        (d, ws)
    }

    pub fn real_root() -> PathBuf {
        crate::paths::home_dir().join(".local/share/kaggle-harness/comps/titanic")
    }

    /// Copy the real titanic e0004/e0005 evidence into a temp workspace (None when absent).
    pub fn real_ws() -> Option<(tempfile::TempDir, Ws)> {
        let r = real_root();
        if !r.join("cards/e0005.json").exists() || !r.join("jobs/e0005/full/log.txt").exists() {
            return None;
        }
        let (d, ws) = tmp_ws();
        for f in ["ideas.jsonl", "state.json", "ledger.jsonl", "tombstones.jsonl", "plan.json", "comp.json"] {
            let _ = std::fs::copy(r.join(f), ws.root.join(f));
        }
        for e in std::fs::read_dir(r.join("cards")).unwrap().flatten() {
            std::fs::copy(e.path(), ws.cards_dir().join(e.file_name())).unwrap();
        }
        for exp in ["e0004", "e0005"] {
            for stage in ["full", "smoke"] {
                let src = r.join(format!("jobs/{exp}/{stage}/log.txt"));
                if src.exists() {
                    let dst = ws.jobs_dir().join(exp).join(stage);
                    std::fs::create_dir_all(&dst).unwrap();
                    std::fs::copy(&src, dst.join("log.txt")).unwrap();
                }
            }
        }
        let _ = std::fs::copy(r.join("split/profile.json"), ws.split_dir().join("profile.json"));
        Some((d, ws))
    }

    fn ev(exp: &str, key: &str) -> Evidence {
        Evidence { exp: exp.into(), key: key.into() }
    }

    #[test]
    fn number_matching_tolerance() {
        assert!(matches_number(0.028, 0.028089887640449437));
        assert!(matches_number(0.0281, 0.028089887640449437));
        assert!(!matches_number(0.029, 0.028089887640449437));
        assert!(matches_number(0.998, 0.998));
        assert!(!matches_number(0.85, 0.8435754189944135));
        assert!(matches_number(0.8436, 0.8435754189944135));
    }

    #[test]
    fn integers_match_exactly_and_percent_needs_a_percent_sign() {
        assert!(!matches_number(1.0, 0.51), "an integer claim is not a rounded fraction");
        assert!(!matches_number(687.0, 686.6));
        assert!(matches_number(687.0, 687.0));
        assert!(matches_number(0.5, 0.51), "one decimal: rounding tolerance");
        let (_d, ws) = tmp_ws();
        std::fs::write(ws.cards_dir().join("e0001.json"), r#"{"exp":"e0001","holdout":0.8123,"reports":[{"acc":0.123,"n":0.51}]}"#).unwrap();
        let mk = |claim: &str, value: Value, key: &str| FactDraft { kind: FactKind::Metric, key: None, claim: claim.into(), value, evidence: vec![ev("e0001", key)], binding: None };
        assert!(verify(&ws, &mk("accuracy is 12.3", json!(12.3), "acc")).is_err(), "×100 without a % sign");
        assert!(verify(&ws, &mk("accuracy is 12.3%", json!(12.3), "acc")).is_ok());
        assert!(verify(&ws, &mk("accuracy", json!("12.3%"), "acc")).is_ok());
        assert!(verify(&ws, &mk("accuracy is 0.123", json!(0.123), "acc")).is_ok());
        assert!(verify(&ws, &mk("n is 1", json!(1), "n")).is_err(), "1 is not 0.51");
    }

    #[test]
    fn method_facts_bind_to_the_cards_signed_gain() {
        let (_d, ws) = tmp_ws();
        std::fs::write(ws.cards_dir().join("e0007.json"), r#"{"exp":"e0007","holdout":0.80,"gain_vs_champion":-0.02,"reports":[{"lr":0.02}]}"#).unwrap();
        std::fs::write(ws.cards_dir().join("e0008.json"), r#"{"exp":"e0008","holdout":0.84,"gain_vs_champion":0.02,"reports":[{"lr":0.02}]}"#).unwrap();
        let d = |exp: &str, claim: &str, key: &str, binding: Option<Binding>| FactDraft { kind: FactKind::Method, key: Some("te".into()), claim: claim.into(), value: json!(0.02), evidence: vec![ev(exp, key)], binding };
        let b = |exp: &str, delta: f64| Some(Binding { exp: exp.into(), metric: "holdout".into(), delta });
        // 0.02 appears in the evidence (lr), but the card says the run lost 0.02.
        let r = verify(&ws, &d("e0007", "target encoding improves holdout by +0.02", "lr", None)).unwrap_err();
        assert!(r.contains("gain_vs_champion = -0.02"), "{r}");
        assert!(verify(&ws, &d("e0007", "target encoding is better by 0.02", "lr", None)).is_err());
        // An explicit binding with the wrong sign, or bound to another value.
        let r = verify(&ws, &d("e0007", "target encoding changes holdout", "lr", b("e0007", 0.02))).unwrap_err();
        assert!(r.contains("wrong sign"), "{r}");
        assert!(verify(&ws, &d("e0007", "target encoding changes holdout", "lr", b("e0007", -0.05))).is_err());
        assert!(verify(&ws, &d("e0007", "target encoding changes holdout", "lr", b("e0099", -0.02))).is_err(), "no card");
        // True statements pass and record the binding.
        let ok = match propose(&ws, d("e0008", "target encoding improves holdout by +0.02", "gain_vs_champion", None), "auditor").unwrap() {
            Proposal::Accepted(f) => f,
            Proposal::Rejected(r) => panic!("{r}"),
        };
        assert_eq!(ok.binding, Some(Binding { exp: "e0008".into(), metric: "gain_vs_champion".into(), delta: 0.02 }));
        assert!(brief_section(&ws, &[FactKind::Method], 5).contains("e0008 gain_vs_champion +0.02"));
        assert!(verify(&ws, &d("e0007", "target encoding hurts holdout", "lr", b("e0007", -0.02))).is_ok());
        assert!(verify(&ws, &d("e0007", "target encoding does not improve holdout", "lr", None)).is_ok(), "negated: no direction");
        // Other kinds and claims without a direction stay unbound, as before.
        let mut cv = d("e0007", "target encoding improves holdout", "lr", None);
        cv.kind = FactKind::Cv;
        assert!(verify(&ws, &cv).is_ok());
        assert_eq!(claim_direction("e0005 acceptance P(better) 0.5"), None);
        assert_eq!(claim_direction("a gain of -0.02 on holdout"), None);
        // Rows written before bindings existed still load, and new rows round-trip.
        let (_d2, ws2) = tmp_ws();
        let old = r#"{"id":"f0001","ts":"2026-01-01T00:00:00Z","kind":"method","key":"k","claim":"c","value":1,"evidence":[{"exp":"e0007","key":"lr"}],"status":"active","source":"auditor"}"#;
        std::fs::write(facts_path(&ws2), format!("{old}\n")).unwrap();
        let rows = all(&ws2).unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].binding.is_none());
        assert!(!serde_json::to_string(&rows[0]).unwrap().contains("binding"));
        assert_eq!(all(&ws).unwrap().iter().find(|f| f.id == ok.id).unwrap().binding, ok.binding);
    }

    #[test]
    fn real_e0005_verification_supersession_and_prereg() {
        let Some((_d, ws)) = real_ws() else {
            eprintln!("skip: real titanic workspace not present");
            return;
        };
        // A true derived fact: WCG − gender CV = +0.028, cited as the two HK_REPORT keys.
        let good = FactDraft {
            kind: FactKind::Cv,
            key: Some("wcg_vs_gender_cv".into()),
            claim: "WCG beats the gender-only rule by +0.028 in 5-fold CV on the 712 non-holdout rows".into(),
            value: json!(0.028),
            evidence: vec![ev("e0005", "cv_wcg"), ev("e0005", "cv_gender")],
            binding: None,
        };
        let f1 = match propose(&ws, good.clone(), "auditor").unwrap() {
            Proposal::Accepted(f) => f,
            Proposal::Rejected(r) => panic!("{r}"),
        };
        assert_eq!(f1.status, FactStatus::Active);
        assert!(f1.verified.contains("cv_wcg") && f1.verified.contains("cv_gender"), "{}", f1.verified);
        // A false number is refused with what was found.
        let mut bad = good.clone();
        bad.value = json!(0.05);
        match propose(&ws, bad, "auditor").unwrap() {
            Proposal::Rejected(r) => assert!(r.contains("does not appear") && r.contains("0.8174"), "{r}"),
            Proposal::Accepted(f) => panic!("accepted a false fact {f:?}"),
        }
        // Missing evidence is refused.
        let mut miss = good.clone();
        miss.evidence = vec![ev("e0005", "cv_nonexistent")];
        assert!(matches!(propose(&ws, miss, "auditor").unwrap(), Proposal::Rejected(r) if r.contains("not found")));
        // Card fields and acceptance output count as evidence.
        let p = FactDraft { kind: FactKind::Metric, key: Some("e0005_accept_p".into()), claim: "e0005 acceptance P(better) 0.5".into(), value: json!(0.5), evidence: vec![ev("e0005", "acceptance.p_better")], binding: None };
        assert!(matches!(propose(&ws, p, "auditor").unwrap(), Proposal::Accepted(_)));
        let h = FactDraft { kind: FactKind::Metric, key: Some("champ_holdout".into()), claim: "e0004 holdout".into(), value: json!(0.8436), evidence: vec![ev("e0004", "holdout")], binding: None };
        assert!(matches!(propose(&ws, h, "auditor").unwrap(), Proposal::Accepted(_)));
        // Data profile evidence.
        let dp = FactDraft { kind: FactKind::Data, key: Some("cabin_nulls".into()), claim: "Cabin is null in 687 of 891 train rows".into(), value: json!(687), evidence: vec![ev("profile", "null_counts_train.Cabin")], binding: None };
        assert!(matches!(propose(&ws, dp, "auditor").unwrap(), Proposal::Accepted(_)));

        // Supersession: same kind+key, newer value → the old fact is superseded, both rows say so.
        let newer = FactDraft { value: json!(0.0281), claim: "WCG − gender CV is +0.0281 (rounded)".into(), ..good.clone() };
        let f2 = match propose(&ws, newer, "auditor").unwrap() {
            Proposal::Accepted(f) => f,
            Proposal::Rejected(r) => panic!("{r}"),
        };
        assert_eq!(f2.supersedes.as_deref(), Some(f1.id.as_str()));
        let all_f = all(&ws).unwrap();
        let old = all_f.iter().find(|f| f.id == f1.id).unwrap();
        assert_eq!(old.status, FactStatus::Superseded);
        assert_eq!(old.superseded_by.as_deref(), Some(f2.id.as_str()));
        let act = active(&ws, &[FactKind::Cv]).unwrap();
        assert_eq!(act.len(), 1);
        assert_eq!(act[0].id, f2.id);
        assert!(brief_section(&ws, &[FactKind::Cv], 5).contains(&f2.id));

        // Pre-registered test: e0005 ran i0006 ("WCG CV minus gender CV > 0.01 with P(better) ≥ 0.8"),
        // the auditor's follow-up finishing i0003's test on e0004 → both confirmed.
        let cs = close_preregistered(&ws, "e0005").unwrap();
        let st: Vec<(String, TestStatus)> = cs.iter().map(|c| (c.idea.clone(), c.status)).collect();
        assert!(st.contains(&("i0006".into(), TestStatus::Confirmed)), "{cs:?}");
        assert!(st.contains(&("i0003".into(), TestStatus::Confirmed)), "{cs:?}");
        let d = &cs[0].detail;
        assert!(d.contains("cv_wcg − cv_gender = 0.02809 > 0.01 → true") && d.contains("p_better = 0.998 ≥ 0.8 → true"), "{d}");
        // Idempotent.
        assert!(close_preregistered(&ws, "e0005").unwrap().is_empty());
        // The decision became a method fact.
        let m = active(&ws, &[FactKind::Method]).unwrap();
        assert!(m.iter().any(|f| f.key == "prereg:i0006" && f.claim.contains("confirmed")), "{m:?}");
        assert!(prereg_section(&ws, 5).contains("i0003 CONFIRMED by e0005"));
    }

    #[test]
    fn prereg_parsing_cases() {
        let Some((_d, ws)) = real_ws() else {
            eprintln!("skip: real titanic workspace not present");
            return;
        };
        let t = "Confirm if WCG CV minus gender CV is greater than 0.01 with a paired bootstrap P(better) of at least 0.8. Refute otherwise.";
        assert_eq!(decide(&ws, "e0005", t).0, TestStatus::Confirmed);
        let t2 = "Confirm if WCG CV − gender CV > 0.05 with P ≥ 0.8. Refute otherwise.";
        assert_eq!(decide(&ws, "e0005", t2).0, TestStatus::Refuted, "{:?}", decide(&ws, "e0005", t2));
        // i0003's own test has a clause that cannot be evaluated mechanically → open.
        let t3 = "Confirm if holdout ≥ 0.80 (above 0.7933) and the LB probe ≥ 0.80. Public reference is about 0.816 LB. Refute if LB < 0.78. Also report the plain gender model's holdout in the same run as a control. WCG should beat it on holdout by ≥ 1 row-equivalent and on LB.";
        assert_eq!(decide(&ws, "e0004", t3).0, TestStatus::Open, "{:?}", decide(&ws, "e0004", t3));
        assert_eq!(decide(&ws, "e0005", "Compare CV accuracy across the variants.").0, TestStatus::Open);
        assert_eq!(decide(&ws, "e0005", "Confirm if holdout ≥ 0.84.").0, TestStatus::Confirmed);
        assert_eq!(decide(&ws, "e0005", "Confirm if holdout ≥ 0.85. Refute otherwise.").0, TestStatus::Refuted);
        assert_eq!(decide(&ws, "e0005", "Confirm if the zebra score > 0.5.").0, TestStatus::Open);
    }

    #[test]
    fn synthetic_store_without_real_data() {
        let (_d, ws) = tmp_ws();
        std::fs::write(ws.cards_dir().join("e0001.json"), r#"{"exp":"e0001","holdout":0.81234,"reports":[{"cv_mean":0.8}]}"#).unwrap();
        let d = FactDraft { kind: FactKind::Cv, key: None, claim: "cv".into(), value: json!("0.80"), evidence: vec![ev("e0001", "cv_mean")], binding: None };
        let f = match propose(&ws, d.clone(), "auditor").unwrap() {
            Proposal::Accepted(f) => f,
            Proposal::Rejected(r) => panic!("{r}"),
        };
        assert_eq!(f.key, "cv_mean");
        // Re-proposing the identical fact does not duplicate it.
        let again = match propose(&ws, d, "auditor").unwrap() {
            Proposal::Accepted(f) => f,
            _ => panic!(),
        };
        assert_eq!(again.id, f.id);
        assert_eq!(all(&ws).unwrap().len(), 1);
        assert!(parse_drafts(Some(&json!([{"kind": "cv"}])), 5).is_err());
        assert!(parse_drafts(Some(&json!(vec![json!({}); 6])), 5).unwrap_err().contains("at most 5"));
        assert!(matches!(propose(&ws, FactDraft { kind: FactKind::Cv, key: None, claim: "x".into(), value: json!(1), evidence: vec![], binding: None }, "a").unwrap(), Proposal::Rejected(_)));
    }
}
