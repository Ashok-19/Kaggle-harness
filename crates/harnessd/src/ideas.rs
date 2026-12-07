//! Idea queue and tombstones (architecture §5.5, §7). OWNER: S2 worker agent 1.
//! ideas.jsonl and tombstones.jsonl are append-only; the latest row per id wins.

use crate::model::{Idea, IdeaDraft, IdeaSource, IdeaStatus, Tombstone};
use crate::paths::Ws;
use crate::store;
use anyhow::{bail, Result};
use chrono::{DateTime, Duration, Utc};
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

/// Why a proposal was refused, with the evidence shown to the proposer.
#[derive(Clone, Debug)]
pub struct Rejection {
    pub reason: String,
    pub evidence: Vec<String>,
}

/// Hours a user idea may wait before it must run or be rejected with evidence.
pub const USER_IDEA_DEADLINE_H: i64 = 48;
/// Reserved share: at least one user idea every N dispatched experiments when any is queued.
pub const USER_SHARE_EVERY: u32 = 4;
/// A user idea whose deadline is within this many hours jumps the queue.
pub const USER_URGENT_H: i64 = 12;
/// Jaccard similarity at or above which a proposal matches a tombstone.
pub const TOMBSTONE_SIM: f64 = 0.6;
/// wave2-C D2: bigram Jaccard (stemmed tokens, stop words out) at or above which a proposal
/// matches a tombstone: a paraphrase keeps phrases ("target encoding", "pseudo label").
pub const TOMB_BIGRAM: f64 = 0.35;
/// wave2-C D2: word Jaccard that suffices when the proposal has the tombstone's family key.
pub const TOMB_UNI_SAME_KEY: f64 = 0.40;
/// Jaccard similarity at or above which a proposal duplicates a queued/running/done idea.
pub const DUPLICATE_SIM: f64 = 0.75;
pub const MIN_TEXT_CHARS: usize = 10;
pub const MIN_MECHANISM_CHARS: usize = 15;
pub const MIN_TEST_CHARS: usize = 10;

pub fn ideas_path(ws: &Ws) -> PathBuf {
    ws.root.join("ideas.jsonl")
}
pub fn tombstones_path(ws: &Ws) -> PathBuf {
    ws.root.join("tombstones.jsonl")
}

/// The ideas lock: held around every read-modify-append of `ideas.jsonl`.
pub fn lock(ws: &Ws) -> Result<store::FileLock> {
    store::lock_exclusive(&ideas_path(ws))
}

/// Latest row per idea id, ordered by id.
pub fn list(ws: &Ws) -> Result<Vec<Idea>> {
    let rows: Vec<Idea> = store::read_jsonl(&ideas_path(ws))?;
    let mut m: BTreeMap<String, Idea> = BTreeMap::new();
    for r in rows {
        m.insert(r.id.clone(), r);
    }
    Ok(m.into_values().collect())
}

pub fn get(ws: &Ws, id: &str) -> Result<Option<Idea>> {
    Ok(list(ws)?.into_iter().find(|i| i.id == id))
}

const STOP: &[&str] = &[
    "a", "an", "the", "and", "or", "of", "to", "in", "on", "for", "with", "by", "is", "are", "be", "it", "its",
    "this", "that", "as", "at", "from", "we", "use", "using", "try", "add", "than", "then", "so", "can", "will",
];

fn stem(w: &str) -> String {
    let n = w.chars().count();
    if n > 5 && w.ends_with("ing") {
        w[..w.len() - 3].to_string()
    } else if n > 4 && w.ends_with("ed") {
        w[..w.len() - 2].to_string()
    } else if n > 3 && w.ends_with('s') && !w.ends_with("ss") {
        w[..w.len() - 1].to_string()
    } else {
        w.to_string()
    }
}

/// Normalized token set: lowercase, punctuation stripped, stopwords dropped, light stemming.
pub fn tokens(s: &str) -> HashSet<String> {
    token_seq(s).into_iter().collect()
}

/// `tokens` in text order (for bigrams).
pub fn token_seq(s: &str) -> Vec<String> {
    let cleaned: String = s.to_lowercase().chars().map(|c| if c.is_alphanumeric() { c } else { ' ' }).collect();
    cleaned.split_whitespace().filter(|w| !STOP.contains(w)).map(stem).collect()
}

/// Adjacent token pairs of `token_seq`. Pure.
pub fn bigrams(s: &str) -> HashSet<String> {
    token_seq(s).windows(2).map(|w| format!("{} {}", w[0], w[1])).collect()
}

/// References in a text: experiment ids (`e0042`), arXiv ids (`2310.01234`, `arxiv:...`) and
/// Kaggle refs (`owner/kernel-slug`, `kaggle:123`). Lower case. Pure.
pub fn ref_ids(s: &str) -> HashSet<String> {
    let mut out = HashSet::new();
    for raw in s.split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '(' | ')' | '[' | ']' | '"' | '\'' | '<' | '>')) {
        let t = raw.trim_matches(|c: char| matches!(c, '.' | ':' | '!' | '?')).to_lowercase();
        let t = t.strip_prefix("arxiv:").or_else(|| t.strip_prefix("arxiv.org/abs/")).map(String::from).unwrap_or(t);
        let digits = |x: &str| !x.is_empty() && x.chars().all(|c| c.is_ascii_digit());
        let is_exp = t.len() >= 5 && t.starts_with('e') && digits(&t[1..]);
        let arxiv = {
            let core = t.split('v').next().unwrap_or("");
            match core.split_once('.') {
                Some((a, b)) => a.len() == 4 && digits(a) && (4..=5).contains(&b.len()) && digits(b),
                None => false,
            }
        };
        let kaggle = t.strip_prefix("kaggle:").map(digits).unwrap_or(false);
        let kernel = match t.split_once('/') {
            Some((a, b)) => {
                let ok = |x: &str| !x.is_empty() && x.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
                ok(a) && ok(b) && b.contains('-') && !t.contains("//")
            }
            None => false,
        };
        if is_exp || kaggle || kernel {
            out.insert(t);
        } else if arxiv {
            out.insert(t.split('v').next().unwrap_or("").to_string());
        }
    }
    out
}

/// Which tombstone rule a draft meets (wave2-C D2), with the similarity shown to the proposer:
/// (d) word Jaccard >= `TOMBSTONE_SIM`; (a) bigram Jaccard >= `TOMB_BIGRAM`; (b) the same family
/// key and word Jaccard >= `TOMB_UNI_SAME_KEY`; (c) a shared reference and the same family key.
/// Keys that say nothing (`unlabelled`) never match by key. Pure.
pub fn tomb_rule(d_text: &str, d_key: &str, d_refs: &HashSet<String>, t_text: &str, t_key: &str, t_refs: &HashSet<String>) -> Option<(f64, String)> {
    let uni = jaccard(&tokens(d_text), &tokens(t_text));
    if uni >= TOMBSTONE_SIM {
        return Some((uni, format!("word overlap {uni:.2}")));
    }
    let bi = jaccard(&bigrams(d_text), &bigrams(t_text));
    if bi >= TOMB_BIGRAM {
        return Some((bi, format!("phrase (bigram) overlap {bi:.2}")));
    }
    let same_key = !d_key.is_empty() && d_key == t_key && !d_key.ends_with("unlabelled");
    if same_key && uni >= TOMB_UNI_SAME_KEY {
        return Some((uni, format!("same family `{d_key}`, word overlap {uni:.2}")));
    }
    if same_key {
        if let Some(r) = d_refs.intersection(t_refs).min() {
            return Some((1.0, format!("same family `{d_key}` and the same reference {r}")));
        }
    }
    None
}

/// A tombstone's family key and references (wave2-C D2). The key is the family of the idea behind
/// an experiment the tombstone cites (derived now: keys move as the ledger grows), else none ("":
/// never matches by key). The claim's own words are never a key.
fn tomb_key_refs(t: &Tombstone, seen: &[(String, String, String)], ideas: &std::collections::HashMap<String, Idea>) -> (String, HashSet<String>) {
    let refs: HashSet<String> = if t.refs.is_empty() { ref_ids(&format!("{} {} {}", t.claim, t.reason, t.evidence.join(" "))) } else { t.refs.iter().map(|r| r.to_lowercase()).collect() };
    let key = cited_family_key(&refs, seen, ideas).unwrap_or_default();
    (key, refs)
}

/// The family key of the first cited experiment (in id order) whose originating idea is known. Pure.
pub fn cited_family_key(refs: &HashSet<String>, seen: &[(String, String, String)], ideas: &std::collections::HashMap<String, Idea>) -> Option<String> {
    let mut exps: Vec<&String> = refs.iter().filter(|r| r.len() >= 5 && r.starts_with('e') && r[1..].chars().all(|c| c.is_ascii_digit())).collect();
    exps.sort();
    exps.into_iter().find_map(|e| ideas.get(e.as_str())).map(|i| crate::famkey::idea_key(seen, &i.draft.text, i.draft.family.as_deref()))
}

/// A run that never tested its idea: the worker ended without a submit or a refutation, or a
/// harness fault (restart, harness error, context ceiling, limit kill). Pure.
pub fn untested_run(status: crate::model::ExpStatus, failure: Option<&str>) -> bool {
    let f = failure.unwrap_or("").trim_start();
    crate::famkey::harness_fault(f) || (status == crate::model::ExpStatus::WorkerFailed && !f.starts_with("refuted"))
}

/// `untested_run` from a Done idea's outcome text alone (`step::outcome_text`). Pure.
pub fn untested_outcome(reason: &str) -> bool {
    let r = reason.trim_start();
    crate::famkey::harness_fault(r) || (r.starts_with("WorkerFailed") && !r.contains("refuted"))
}

/// Family keys seen in the ledger (empty without a comp.json).
fn seen_keys(ws: &Ws) -> Vec<(String, String, String)> {
    crate::ops::load_comp(ws).map(|c| crate::famkey::stats(ws, &c).1).unwrap_or_default()
}

pub fn jaccard(a: &HashSet<String>, b: &HashSet<String>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let inter = a.intersection(b).count() as f64;
    inter / (a.union(b).count() as f64)
}

fn draft_tokens(d: &IdeaDraft) -> HashSet<String> {
    tokens(&format!("{} {}", d.text, d.mechanism))
}

fn short(s: &str, n: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= n {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(n).collect::<String>())
    }
}

/// Tombstones matching a draft (`tomb_rule`): (tombstone, similarity, rule).
fn tombstone_matches(ws: &Ws, draft: &IdeaDraft) -> Result<Vec<(Tombstone, f64, String)>> {
    let seen = seen_keys(ws);
    let text = format!("{} {}", draft.text, draft.mechanism);
    let key = crate::famkey::idea_key(&seen, &draft.text, draft.family.as_deref());
    let refs = ref_ids(&format!("{} {}", draft.refs.join(" "), text));
    let ideas = crate::famkey::exp_ideas(ws);
    let mut out = vec![];
    for t in tombstones(ws)? {
        let (tk, tr) = tomb_key_refs(&t, &seen, &ideas);
        if let Some((sim, rule)) = tomb_rule(&text, &key, &refs, &format!("{} {}", t.claim, t.reason), &tk, &tr) {
            out.push((t, sim, rule));
        }
    }
    Ok(out)
}

/// The closest prior-work dead end a draft repeats (id, claim, rule), unless the draft cites it.
fn prior_dead_end_match(ws: &Ws, draft: &IdeaDraft) -> Option<(String, String, String)> {
    let dead = crate::prior_work::dead_ends(ws);
    if dead.is_empty() {
        return None;
    }
    let seen = seen_keys(ws);
    let text = format!("{} {}", draft.text, draft.mechanism);
    let cited = format!("{} {} {}", text, draft.test, draft.refs.join(" ")).to_lowercase();
    let key = crate::famkey::idea_key(&seen, &draft.text, draft.family.as_deref());
    let none = HashSet::new();
    dead.into_iter()
        .filter(|(id, _, _)| !cited.contains(&id.to_lowercase()))
        .filter_map(|(id, claim, fam)| {
            let tk = crate::famkey::idea_key(&seen, &claim, fam.as_deref());
            tomb_rule(&text, &key, &none, &claim, &tk, &none).map(|(sim, rule)| (sim, id, claim, rule))
        })
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, id, claim, rule)| (id, claim, rule))
}

/// Tombstone and near-duplicate check, without adding. User ideas are never refused for matching
/// (see `add`, which records the matches as a warning), but still need enough text.
pub fn gate_check(ws: &Ws, draft: &IdeaDraft, source: IdeaSource) -> Result<Option<Rejection>> {
    let mut missing = vec![];
    if draft.text.trim().chars().count() < MIN_TEXT_CHARS {
        missing.push(format!("text (>= {MIN_TEXT_CHARS} chars)"));
    }
    if source != IdeaSource::User {
        if draft.mechanism.trim().chars().count() < MIN_MECHANISM_CHARS {
            missing.push(format!("mechanism (>= {MIN_MECHANISM_CHARS} chars: why it should work on this data)"));
        }
        if draft.test.trim().chars().count() < MIN_TEST_CHARS {
            missing.push(format!("test (>= {MIN_TEST_CHARS} chars: the pre-registered result that confirms or refutes it)"));
        }
    }
    if !missing.is_empty() {
        return Ok(Some(Rejection {
            reason: format!("proposal incomplete: missing or too short: {}", missing.join(", ")),
            evidence: vec![],
        }));
    }
    // Dead families (famkey.rs): 6+ informative runs (famkey::DEAD_RUNS), no promotion, no near-miss. A new idea there
    // must cite one of the family's experiments (what it learned from them).
    if source == IdeaSource::Strategist {
        if let Ok(comp) = crate::ops::load_comp(ws) {
            let (stats, seen) = crate::famkey::stats(ws, &comp);
            let key = crate::famkey::idea_key(&seen, &draft.text, draft.family.as_deref());
            if let Some(st) = stats.get(&key).filter(|s| s.dead()) {
                let body = format!("{} {}", draft.text, draft.mechanism);
                if !st.exps.iter().any(|e| body.contains(e.as_str())) {
                    return Ok(Some(Rejection {
                        reason: format!(
                            "family `{key}` is dead here: {} informative runs, no promotion, no near-miss ({}). Propose another family, or cite the experiment(s) this idea learns from and say what is different.",
                            st.informative,
                            st.exps.iter().rev().take(6).cloned().collect::<Vec<_>>().join(", ")
                        ),
                        evidence: st.exps.iter().rev().take(6).cloned().collect(),
                    }));
                }
            }
        }
    }
    // Research ideas (docs/research-lane.md): verified ref, lever, GPU hours, ablation plan,
    // seed-σ test, rules and licence.
    if source == IdeaSource::Research {
        if let Err((reason, evidence)) = crate::research::gate::check(ws, draft) {
            return Ok(Some(Rejection { reason, evidence }));
        }
    }
    // Public work (docs/m1-s3.md): a public twin is never a parent; ideas never carry public code.
    let ideas_only = crate::ops::load_comp(ws).map(|c| crate::provenance::ideas_only(&c)).unwrap_or(true);
    if let Some(p) = draft.parent.as_deref().filter(|p| !p.is_empty()) {
        if ideas_only && crate::twins::is_twin(ws, p) {
            return Ok(Some(Rejection {
                reason: format!("parent {p} is a public twin (its predictions match a public submission): it can't be a parent; build from our own work"),
                evidence: vec![format!("{p}: see its result card, `public_twin`")],
            }));
        }
    }
    if ideas_only && !matches!(source, IdeaSource::User | IdeaSource::Harness) {
        let all = format!("{}\n{}\n{}", draft.text, draft.mechanism, draft.test);
        if let Some(r) = crate::provenance::check_idea_text(ws, &all)? {
            return Ok(Some(Rejection { reason: format!("public code: {r}"), evidence: vec![] }));
        }
    }
    // The user's own `avoid` directions: refused for every proposer but the user.
    if source != IdeaSource::User {
        if let Some((t, term)) = user_avoid_match(ws, draft)? {
            return Ok(Some(Rejection {
                reason: format!("refused by the user's direction (user direction {}, tombstone {}: \"{}\"): matches \"{term}\"", t.reason.trim_start_matches("user direction ").trim_end_matches(": avoid"), t.id, short(&t.claim, 120)),
                evidence: vec![format!("{}: {}", t.id, t.claim)],
            }));
        }
    }
    // Harness ideas (ablation-first) are generated per champion; similarity checks don't apply.
    if source == IdeaSource::Harness {
        return Ok(None);
    }
    // User ideas are never refused by tombstones (add() attaches a warning instead), but an
    // exact repeat of a queued or finished idea is still a duplicate.
    // Scoped tombstones: a method whose paper was tombstoned may come back only by naming the
    // condition that has changed; then its own tombstones no longer block the text match.
    let paper = draft.research.as_ref().and_then(|m| m.paper.clone());
    let changed = draft.research.as_ref().and_then(|m| m.changed_condition.clone()).filter(|c| c.trim().chars().count() >= 15);
    if source != IdeaSource::User {
        if let Some(p) = &paper {
            if let Some(t) = tombstones(ws)?.into_iter().find(|t| t.scope.as_ref().and_then(|s| s.paper.as_deref()) == Some(p.as_str())) {
                if changed.is_none() {
                    let sc = t.scope.clone().unwrap_or_default();
                    return Ok(Some(Rejection {
                        reason: format!(
                            "{p} was tombstoned ({}: measured Δ {}{}, scope {}): re-propose it only with `changed_condition` naming what is different now",
                            t.id,
                            sc.delta.map(|d| format!("{d:+.5}")).unwrap_or_else(|| "n/a".into()),
                            sc.ci.map(|(a, b)| format!(", CI {a:+.5}..{b:+.5}")).unwrap_or_default(),
                            [sc.family.clone(), sc.setting.clone()].into_iter().flatten().collect::<Vec<_>>().join(", ")
                        ),
                        evidence: vec![format!("{}: claim: {} | reason: {}", t.id, t.claim, t.reason)],
                    }));
                }
            }
        }
    }
    if source != IdeaSource::User {
        let same_paper = |t: &Tombstone| paper.is_some() && changed.is_some() && t.scope.as_ref().and_then(|s| s.paper.as_ref()) == paper.as_ref();
        if let Some((t, _, rule)) = tombstone_matches(ws, draft)?.into_iter().filter(|(t, _, _)| !same_paper(t)).max_by(|a, b| a.1.total_cmp(&b.1)) {
            let mut evidence = vec![format!("{}: claim: {} | reason: {}", t.id, t.claim, t.reason)];
            evidence.extend(t.evidence.iter().cloned());
            return Ok(Some(Rejection {
                reason: format!("matches tombstone {} ({rule}): this path was already falsified", t.id),
                evidence,
            }));
        }
    }
    // Dead ends from the imported earlier work (prior_work.rs) gate like tombstones; an idea may
    // still revisit one if it cites the record id (pNNN) and so says what is different.
    if source != IdeaSource::User {
        if let Some((id, claim, rule)) = prior_dead_end_match(ws, draft) {
            return Ok(Some(Rejection {
                reason: format!("matches dead end {id} from the earlier work ({rule}): that path was already measured to fail here. Propose something else, or cite {id} and say what is different."),
                evidence: vec![format!("{id}: {claim}")],
            }));
        }
    }
    let dt = draft_tokens(draft);
    let mut best: Option<(Idea, f64)> = None;
    let ledger: std::collections::HashMap<String, crate::model::LedgerRow> = store::read_jsonl::<crate::model::LedgerRow>(&ws.ledger()).unwrap_or_default().into_iter().map(|r| (r.exp.clone(), r)).collect();
    for i in list(ws)? {
        if i.status == IdeaStatus::Rejected {
            continue;
        }
        // Closed after a run that never tested it (worker failed without a refutation, harness
        // fault): not a duplicate, it may be proposed again.
        if i.status == IdeaStatus::Done {
            let untested = match i.exp.as_deref().and_then(|e| ledger.get(e)) {
                Some(r) => untested_run(r.status, r.failure.as_deref()),
                None => i.reason.as_deref().map(untested_outcome).unwrap_or(false),
            };
            if untested {
                continue;
            }
        }
        // A tombstoned method re-proposed under a named changed condition is not a duplicate of
        // its own earlier, finished run.
        if changed.is_some() && i.status == IdeaStatus::Done && paper.is_some() && i.draft.research.as_ref().and_then(|m| m.paper.as_ref()) == paper.as_ref() {
            continue;
        }
        let sim = jaccard(&dt, &draft_tokens(&i.draft));
        if sim >= DUPLICATE_SIM && best.as_ref().map_or(true, |b| sim > b.1) {
            best = Some((i, sim));
        }
    }
    if let Some((i, sim)) = best {
        let state = match (&i.exp, i.status) {
            (Some(e), s) => format!("{s:?} as {e}"),
            (None, s) => format!("{s:?}"),
        };
        let mut evidence = vec![format!("{}: {} [{}]", i.id, short(&i.draft.text, 160), state)];
        if let Some(r) = &i.reason {
            evidence.push(format!("outcome: {r}"));
        }
        return Ok(Some(Rejection {
            reason: format!("duplicate of idea {} (similarity {sim:.2}, {state})", i.id),
            evidence,
        }));
    }
    Ok(None)
}

/// Server-side gate + append. Ok(Err(..)) = refused proposal (not an error).
pub fn add(ws: &Ws, draft: IdeaDraft, source: IdeaSource) -> Result<std::result::Result<Idea, Rejection>> {
    // The strategist, worker tools, Slack and the CLI add concurrently: the duplicate check and
    // the id are taken under the ideas lock (audit #10). Nothing below writes ideas again.
    let l = store::lock_exclusive(&ideas_path(ws))?;
    if let Some(r) = gate_check(ws, &draft, source)? {
        return Ok(Err(r));
    }
    let ts = Utc::now();
    let n = list(ws)?.len() + 1;
    let mut reason = None;
    let mut deadline = None;
    if source == IdeaSource::User {
        deadline = Some(ts + Duration::hours(USER_IDEA_DEADLINE_H));
        let mut m: Vec<(Tombstone, f64)> = tombstone_matches(ws, &draft)?.into_iter().map(|(t, s, _)| (t, s)).collect();
        if let Some((t, _)) = user_avoid_match(ws, &draft)? {
            if !m.iter().any(|(x, _)| x.id == t.id) {
                m.push((t, 1.0));
            }
        }
        if !m.is_empty() {
            let parts: Vec<String> = m.iter().map(|(t, _)| format!("matches {}: {}", t.id, short(&t.claim, 120))).collect();
            reason = Some(format!("warning: {}", parts.join("; ")));
        }
    }
    let mut draft = draft;
    draft.priority = Some(draft.priority.unwrap_or(3).clamp(1, 5));
    let mut idea = Idea { id: format!("i{n:04}"), ts, source, draft, status: IdeaStatus::Queued, deadline, exp: None, reason };
    // OpenRAIL, Llama/Gemma and non-commercial licences wait on a user gate before dispatch.
    if source == IdeaSource::Research {
        if let Some(m) = idea.draft.research.clone() {
            if let Some(g) = crate::research::gate::licence_gate(ws, &idea.id, &m) {
                idea.draft.research.as_mut().unwrap().licence_gate = Some(g.clone());
                idea.reason = Some(format!("waiting on licence gate {g}"));
            }
        }
    }
    store::append_jsonl_held(&l, &ideas_path(ws), &idea)?;
    Ok(Ok(idea))
}

/// Research lane: one retry of a research idea whose experiment ended `debug-failed` (no gate:
/// the original already passed it; the duplicate check would refuse the copy).
pub fn add_retry(ws: &Ws, from: &Idea) -> Result<Idea> {
    let l = store::lock_exclusive(&ideas_path(ws))?;
    let n = list(ws)?.len() + 1;
    let mut draft = from.draft.clone();
    draft.priority = Some(1);
    if let Some(m) = draft.research.as_mut() {
        m.retry_of = Some(from.id.clone());
    }
    let idea = Idea {
        id: format!("i{n:04}"),
        ts: Utc::now(),
        source: from.source,
        draft,
        status: IdeaStatus::Queued,
        deadline: None,
        exp: None,
        reason: Some(format!("retry of {} after debug-failed (one retry, then the tombstone \"infeasible in budget\")", from.id)),
    };
    store::append_jsonl_held(&l, &ideas_path(ws), &idea)?;
    Ok(idea)
}

pub fn set_status(ws: &Ws, id: &str, status: IdeaStatus, exp: Option<&str>, reason: Option<&str>) -> Result<()> {
    let l = lock(ws)?;
    set_status_held(&l, ws, id, status, exp, reason)
}

/// `set_status` for a caller that already holds the ideas lock (taking it again would block).
pub fn set_status_held(held: &store::FileLock, ws: &Ws, id: &str, status: IdeaStatus, exp: Option<&str>, reason: Option<&str>) -> Result<()> {
    let Some(mut i) = get(ws, id)? else { bail!("unknown idea '{id}'") };
    i.status = status;
    if let Some(e) = exp {
        i.exp = Some(e.to_string());
    } else if status == IdeaStatus::Queued {
        // Requeued: the old experiment is history (the ledger and exp meta keep the link).
        i.exp = None;
    }
    if let Some(r) = reason {
        i.reason = Some(r.to_string());
    }
    store::append_jsonl_held(held, &ideas_path(ws), &i)
}

fn prio(i: &Idea) -> u8 {
    i.draft.priority.unwrap_or(3)
}

/// Next idea to run. `since_user` = experiments dispatched since the last user idea ran.
pub fn pick_next(ws: &Ws, since_user: u32, now: DateTime<Utc>) -> Result<Option<Idea>> {
    let mut queued: Vec<Idea> = list(ws)?.into_iter().filter(|i| i.status == IdeaStatus::Queued).collect();
    queued.sort_by(|a, b| a.ts.cmp(&b.ts).then(a.id.cmp(&b.id)));
    if let Some(u) = queued.iter().find(|i| i.source == IdeaSource::User && dispatchable(ws, i)) {
        let urgent = u.deadline.map_or(false, |d| d - now <= Duration::hours(USER_URGENT_H));
        if since_user + 1 >= USER_SHARE_EVERY || urgent {
            return Ok(Some(u.clone()));
        }
    }
    // Research ideas: never while a licence gate is undecided. Their phase share is a reserved
    // floor (docs/research-lane.md "Slot shares"), never a cap: otherwise the best research idea
    // and the best other idea compete on priority (ties go to the other), and research ideas run
    // whenever nothing else is queued.
    queued.retain(|i| dispatchable(ws, i));
    let (share, r, n) = research_window(ws)?;
    let (research, others) = ordered_parts(ws, queued);
    if !research.is_empty() && crate::research::gate::research_due(r, n, share) {
        return Ok(research.into_iter().next());
    }
    Ok(match (research.into_iter().next(), others.into_iter().next()) {
        (Some(rs), Some(o)) => Some(if prio(&rs) < prio(&o) { rs } else { o }),
        (rs, o) => o.or(rs),
    })
}

/// Can this queued idea be dispatched at all? A research idea waits while its licence gate is
/// undecided; an idea that reproduces a public notebook waits while the notebook's inputs wait
/// for the user's answer (`nbinputs::held`). Every picker (pick_next and the fallbacks in
/// lanes::select / daemon quota) and the "queue low" count use this, so an idea that can't run
/// never counts as work in hand.
pub fn dispatchable(ws: &Ws, i: &Idea) -> bool {
    i.status == IdeaStatus::Queued
        && (i.source != IdeaSource::Research || !i.draft.research.as_ref().map(|m| crate::research::gate::blocked_by_gate(ws, m)).unwrap_or(false))
        && crate::nbinputs::held(ws, i).is_none()
        && crate::xdata::held(ws, i).is_none()
}

/// Queued ideas that can be dispatched, in pick order (pick_next's order without the user
/// share and research share choice): non-research first by family runs, priority, cost, age;
/// then research by priority. Fallback pickers walk this list for the first idea they can use.
pub fn dispatch_order(ws: &Ws) -> Result<Vec<Idea>> {
    let mut queued: Vec<Idea> = list(ws)?.into_iter().filter(|i| dispatchable(ws, i)).collect();
    queued.sort_by(|a, b| a.ts.cmp(&b.ts).then(a.id.cmp(&b.id)));
    let (research, mut others) = ordered_parts(ws, queued);
    others.extend(research);
    Ok(others)
}

/// Split queued ideas (oldest first) into (research, others), each in pick order.
fn ordered_parts(ws: &Ws, queued: Vec<Idea>) -> (Vec<Idea>, Vec<Idea>) {
    let (mut research, mut others): (Vec<Idea>, Vec<Idea>) = queued.into_iter().partition(|i| i.source == IdeaSource::Research);
    research.sort_by_key(prio);
    // Stable sort: fewest informative runs on the idea's family first (famkey.rs: every family
    // gets tried before any gets a second run), then priority; ties keep oldest-first order.
    // Prior work (prior_work.rs): while ideas outside the old work's families are queued, at
    // most 30% of recent strategist dispatches may go to its families.
    if crate::prior_work::enabled(ws) {
        let prior = prior_family_flags(ws, &others);
        let recent = recent_prior_share(ws);
        if recent >= crate::prior_work::MAX_PRIOR_SHARE && others.iter().any(|i| !prior.contains(&i.id)) {
            others.retain(|i| !prior.contains(&i.id));
        }
    }
    // Then, on equal runs and priority, the cheaper idea (wave2-C E3b, `est_cost`).
    let runs = family_runs(ws, &others);
    let cost = est_costs(ws, &others);
    let starved: HashSet<String> = starved_ids(&list(ws).unwrap_or_default(), Utc::now());
    others.sort_by(|a, b| {
        // Harness reruns (`rerun:<exp>`: a GPU notebook's reproduction on its GPU, reruns
        // after a CV change) correct a measurement rather than explore a family: they go first,
        // or a family whose runs were CPU fallbacks never gets its real measurement.
        let k = |i: &Idea| {
            let rerun = i.source == IdeaSource::Harness && i.draft.refs.iter().any(|r| r.starts_with("rerun:"));
            (!rerun, !starved.contains(&i.id), runs.get(&i.id).copied().unwrap_or(0), prio(i))
        };
        let c = |i: &Idea| cost.get(&i.id).copied().unwrap_or_default();
        k(a).cmp(&k(b)).then_with(|| cost_cmp(c(a), c(b)))
    });
    (research, others)
}

/// Hours a queued idea may wait while newer ideas run before it goes first.
pub const STARVE_H: i64 = 12;
/// Newer ideas dispatched meanwhile that make a waiting idea starved.
pub const STARVE_OVERTAKEN: usize = 2;

/// Requeue reasons that are not the idea's own failure: a user stop, a pause or usage limit,
/// a harness restart before or during its worker, a harness error.
const NO_FAULT_REQUEUE: [&str; 6] = ["stopped by the user", "interrupted", "restarted before", "harness error", "paused", "usage"];

/// An idea requeued after its own run failed (its wait is its own failures, not the order).
pub fn requeued_after_own_failure(reason: Option<&str>) -> bool {
    let r = reason.unwrap_or("").to_lowercase();
    r.contains("requeued") && !NO_FAULT_REQUEUE.iter().any(|m| r.contains(m))
}

/// Queued ideas starved by the ordering: waiting `STARVE_H` or more while `STARVE_OVERTAKEN`
/// newer ideas were dispatched. Ideas requeued after their own failure are excluded; ideas
/// requeued for reasons not theirs (user stop, pause, restart, harness error) are not. Pure.
pub fn starved_ids(all: &[Idea], now: DateTime<Utc>) -> HashSet<String> {
    all.iter()
        .filter(|i| i.status == IdeaStatus::Queued && now - i.ts >= Duration::hours(STARVE_H))
        .filter(|i| !requeued_after_own_failure(i.reason.as_deref()))
        .filter(|i| all.iter().filter(|o| o.ts > i.ts && o.exp.is_some()).count() >= STARVE_OVERTAKEN)
        .map(|i| i.id.clone())
        .collect()
}

/// Ideas whose family key is one the imported prior work explored.
fn prior_family_flags(ws: &Ws, ideas: &[Idea]) -> HashSet<String> {
    let Ok(comp) = crate::ops::load_comp(ws) else { return HashSet::new() };
    let (stats, seen) = crate::famkey::stats(ws, &comp);
    ideas
        .iter()
        .filter(|i| {
            let k = crate::famkey::idea_key(&seen, &i.draft.text, i.draft.family.as_deref());
            stats.get(&k).map(|s| s.prior_runs > 0).unwrap_or(false)
        })
        .map(|i| i.id.clone())
        .collect()
}

/// Share of the last `SHARE_WINDOW` dispatched strategist ideas that went to prior families.
fn recent_prior_share(ws: &Ws) -> f64 {
    let mut disp: Vec<Idea> = list(ws).unwrap_or_default().into_iter().filter(|i| i.exp.is_some() && i.source == IdeaSource::Strategist).collect();
    disp.sort_by(|a, b| a.exp.cmp(&b.exp));
    let w: Vec<Idea> = disp.into_iter().rev().take(crate::prior_work::SHARE_WINDOW).collect();
    if w.is_empty() {
        return 0.0;
    }
    let flags = prior_family_flags(ws, &w);
    flags.len() as f64 / w.len() as f64
}

/// Informative runs on each idea's family key (famkey.rs).
fn family_runs(ws: &Ws, ideas: &[Idea]) -> std::collections::HashMap<String, u32> {
    let Ok(comp) = crate::ops::load_comp(ws) else { return Default::default() };
    let (stats, seen) = crate::famkey::stats(ws, &comp);
    ideas
        .iter()
        .map(|i| {
            let k = crate::famkey::idea_key(&seen, &i.draft.text, i.draft.family.as_deref());
            (i.id.clone(), stats.get(&k).map(|s| s.informative + s.prior_runs).unwrap_or(0))
        })
        .collect()
}

/// Estimated cost of an idea for the tie-break (wave2-C E3b): (GPU hours, the family's mean
/// weighted Claude tokens per experiment). GPU hours come from the research fields or the
/// `gpu:<h>` tag (0 for CPU); the token mean from `charge.rs`'s per-experiment rollup, once the
/// family has 2 or more charged experiments (else 0). Compared GPU first: the weekly GPU quota is
/// the scarcer resource.
pub type EstCost = (f64, f64);

/// Order two `EstCost`s (lexicographic, NaN as 0). Pure.
pub fn cost_cmp(a: EstCost, b: EstCost) -> std::cmp::Ordering {
    let z = |x: f64| if x.is_finite() { x } else { 0.0 };
    z(a.0).total_cmp(&z(b.0)).then(z(a.1).total_cmp(&z(b.1)))
}

/// GPU hours an idea asks for: research `gpu_hours`, else the `gpu:<h>` tag, else 0. Pure.
pub fn gpu_hours_est(d: &IdeaDraft) -> f64 {
    if let Some(h) = d.research.as_ref().map(|m| m.gpu_hours).filter(|h| h.is_finite()) {
        return h.max(0.0);
    }
    let n = crate::gpu::need_of(d);
    if n.gpu { n.hours } else { 0.0 }
}

/// Mean weighted tokens per charged experiment of each family key, for keys with >= 2. Pure.
pub fn family_token_means(stats: &BTreeMap<String, crate::famkey::Stats>, by_exp: &BTreeMap<String, crate::charge::Tot>) -> BTreeMap<String, f64> {
    stats
        .iter()
        .filter_map(|(k, s)| {
            let w: Vec<f64> = s.exps.iter().filter_map(|e| by_exp.get(e)).map(|t| t.weighted).collect();
            (w.len() >= 2).then(|| (k.clone(), w.iter().sum::<f64>() / w.len() as f64))
        })
        .collect()
}

fn est_costs(ws: &Ws, ideas: &[Idea]) -> std::collections::HashMap<String, EstCost> {
    let Ok(comp) = crate::ops::load_comp(ws) else { return Default::default() };
    let (stats, seen) = crate::famkey::stats(ws, &comp);
    let means = family_token_means(&stats, &crate::charge::load_rollup(&ws.root).by_exp);
    ideas
        .iter()
        .map(|i| {
            let k = crate::famkey::idea_key(&seen, &i.draft.text, i.draft.family.as_deref());
            (i.id.clone(), (gpu_hours_est(&i.draft), means.get(&k).copied().unwrap_or(0.0)))
        })
        .collect()
}

/// (research share now, research ideas among the last dispatched, dispatched counted).
fn research_window(ws: &Ws) -> Result<(f64, usize, usize)> {
    let st = crate::context::load_state(ws).unwrap_or_default();
    let phase = st.deadline_phase.clone().unwrap_or_else(|| "explore".into());
    let mut disp: Vec<Idea> = list(ws)?.into_iter().filter(|i| i.exp.is_some() && i.source != IdeaSource::Harness).collect();
    disp.sort_by(|a, b| a.exp.cmp(&b.exp));
    let early = st.champion.is_none() || disp.len() < crate::research::gate::EARLY_EXPS;
    let share = crate::research::gate::dispatch_share(&phase, early);
    let w = &disp[disp.len().saturating_sub(crate::research::gate::SHARE_WINDOW)..];
    let r = w.iter().filter(|i| i.source == IdeaSource::Research).count();
    Ok((share, r, w.len()))
}

/// Queued user ideas past their deadline (to escalate).
pub fn overdue_user_ideas(ws: &Ws, now: DateTime<Utc>) -> Result<Vec<Idea>> {
    Ok(list(ws)?
        .into_iter()
        .filter(|i| i.source == IdeaSource::User && i.status == IdeaStatus::Queued && i.deadline.map_or(false, |d| d < now))
        .collect())
}

/// Active tombstones (latest row per id; retired ones left out).
pub fn tombstones(ws: &Ws) -> Result<Vec<Tombstone>> {
    Ok(tombstones_all(ws)?.into_iter().filter(|t| !t.retired).collect())
}

/// Every tombstone, retired ones included (latest row per id).
pub fn tombstones_all(ws: &Ws) -> Result<Vec<Tombstone>> {
    let rows: Vec<Tombstone> = store::read_jsonl(&tombstones_path(ws))?;
    let mut m: BTreeMap<String, Tombstone> = BTreeMap::new();
    for r in rows {
        m.insert(r.id.clone(), r);
    }
    Ok(m.into_values().collect())
}

/// A user `avoid` tombstone (source "user") whose match term is wholly contained in the draft's
/// text or mechanism: (tombstone, term). Terms are stored as `term:<phrase>` evidence entries.
pub fn user_avoid_match(ws: &Ws, draft: &IdeaDraft) -> Result<Option<(Tombstone, String)>> {
    let dt = draft_tokens(draft);
    for t in tombstones(ws)?.into_iter().filter(|t| t.source == "user") {
        let terms: Vec<String> = t.evidence.iter().filter_map(|e| e.strip_prefix("term:")).map(String::from).collect();
        for term in terms {
            let tt = tokens(&term);
            if !tt.is_empty() && tt.is_subset(&dt) {
                return Ok(Some((t, term)));
            }
        }
    }
    Ok(None)
}

pub fn add_tombstone(ws: &Ws, claim: &str, reason: &str, evidence: Vec<String>, source: &str) -> Result<Tombstone> {
    // A tombstone on an experiment of a research idea carries the paper, Δ with CI and scope.
    let scope = evidence.iter().find_map(|e| crate::research::tomb_scope_for_exp(ws, e));
    add_tombstone_scoped(ws, claim, reason, evidence, source, scope)
}

pub fn add_tombstone_scoped(ws: &Ws, claim: &str, reason: &str, evidence: Vec<String>, source: &str, scope: Option<crate::research::TombScope>) -> Result<Tombstone> {
    // Workers refute in parallel (background rounds): the id is taken under a lock.
    let lockf = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(ws.root.join("tombstones.lock"))?;
    lockf.lock()?;
    let n = tombstones_all(ws)?.len() + 1;
    // wave2-C D2: the family key and references, for the matching rules.
    // The key is the cited experiment's idea family (none without one), never the claim's words.
    let ref_set = ref_ids(&format!("{claim} {reason} {}", evidence.join(" ")));
    let family_key = cited_family_key(&ref_set, &seen_keys(ws), &crate::famkey::exp_ideas(ws));
    let mut refs: Vec<String> = ref_set.into_iter().collect();
    refs.sort();
    let t = Tombstone {
        id: format!("t{n:04}"),
        ts: Utc::now(),
        claim: claim.to_string(),
        reason: reason.to_string(),
        evidence,
        source: source.to_string(),
        retired: false,
        scope,
        family_key,
        refs,
    };
    store::append_jsonl(&tombstones_path(ws), &t)?;
    Ok(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prior_work_families_rank_behind_new_ones() {
        let d = tempfile::tempdir().unwrap();
        let ws = Ws { slug: "pw".into(), root: d.path().to_path_buf() };
        std::fs::create_dir_all(ws.jobs_dir()).unwrap();
        crate::store::save_json(&ws.comp_json(), &crate::model::Comp { slug: "pw".into(), competition: "c".into(), ..Default::default() }).unwrap();
        // Approved prior work that explored "fingerprint mlp".
        let src = crate::prior_work::src_dir(&ws).join("part0");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("STATE.md"), "fingerprint MLP reached 0.36 on LB").unwrap();
        crate::store::save_json(&crate::prior_work::dir(&ws).join("meta.json"), &crate::prior_work::Meta { source: "/b".into(), ..Default::default() }).unwrap();
        crate::prior_work::record(&ws, &serde_json::json!({"records": [{"kind": "fact", "claim": "fingerprint MLP reached 0.36 on the LB", "evidence": "part0/STATE.md", "quote": "fingerprint MLP reached 0.36 on LB", "family": "fingerprint mlp", "measured_on": "public_lb"}]})).unwrap().unwrap();
        crate::prior_work::approve(&ws).unwrap();
        let draft = |text: &str, fam: &str| IdeaDraft { text: text.into(), mechanism: "a mechanism long enough to pass the length check".into(), test: "a pre-registered test long enough to pass".into(), family: Some(fam.into()), priority: Some(1), ..Default::default() };
        let old = add(&ws, draft("revisit the fingerprint mlp with better bins", "fingerprint MLP"), IdeaSource::Strategist).unwrap().unwrap();
        let new = add(&ws, draft("contrastive retrieval against a molecule encoder", "contrastive retrieval"), IdeaSource::Strategist).unwrap().unwrap();
        let pick = pick_next(&ws, 0, Utc::now()).unwrap().unwrap();
        assert_eq!(pick.id, new.id, "the family the old work never tried goes first (old: {})", old.id);
    }

    #[test]
    fn earlier_work_dead_ends_refuse_repeats_unless_cited() {
        let d = tempfile::tempdir().unwrap();
        let ws = Ws { slug: "pd".into(), root: d.path().to_path_buf() };
        std::fs::create_dir_all(ws.jobs_dir()).unwrap();
        crate::store::save_json(&ws.comp_json(), &crate::model::Comp { slug: "pd".into(), competition: "c".into(), ..Default::default() }).unwrap();
        let src = crate::prior_work::src_dir(&ws).join("part0");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("STATE.md"), "inserting pubchem candidates into the library hurt MRR").unwrap();
        crate::store::save_json(&crate::prior_work::dir(&ws).join("meta.json"), &crate::prior_work::Meta { source: "/b".into(), ..Default::default() }).unwrap();
        crate::prior_work::record(&ws, &serde_json::json!({"records": [{"kind": "dead_end", "claim": "inserting pubchem candidates into the retrieval library hurt MRR", "evidence": "part0/STATE.md", "quote": "inserting pubchem candidates into the library hurt MRR", "family": "pubchem insert"}]})).unwrap().unwrap();
        crate::prior_work::approve(&ws).unwrap();
        let id = crate::prior_work::dead_ends(&ws)[0].0.clone();
        let draft = |text: &str| IdeaDraft { text: text.into(), mechanism: "a mechanism long enough to pass the length check".into(), test: "a pre-registered test long enough to pass".into(), family: Some("pubchem insert".into()), ..Default::default() };
        let r = gate_check(&ws, &draft("insert pubchem candidates into the retrieval library"), IdeaSource::Strategist).unwrap().expect("repeat refused");
        assert!(r.reason.contains(&id), "{}", r.reason);
        assert!(gate_check(&ws, &draft(&format!("unlike {id}, insert pubchem candidates only for class 3 into the retrieval library")), IdeaSource::Strategist).unwrap().is_none(), "a citation passes");
        assert!(gate_check(&ws, &draft("insert pubchem candidates into the retrieval library"), IdeaSource::User).unwrap().is_none(), "user ideas are never blocked");
        let brief = crate::prior_work::rules_section(&ws);
        assert!(brief.contains("DEAD ENDS") && brief.contains("pubchem"), "{brief}");
    }

    #[test]
    fn a_dead_family_refuses_new_ideas_unless_they_cite_it() {
        let d = tempfile::tempdir().unwrap();
        let ws = Ws { slug: "df".into(), root: d.path().to_path_buf() };
        std::fs::create_dir_all(ws.jobs_dir()).unwrap();
        crate::store::save_json(&ws.comp_json(), &crate::model::Comp { slug: "df".into(), competition: "c".into(), ..Default::default() }).unwrap();
        for (i, fail) in ["no gain", "refuted: no headroom", "no gain", "refuted: worse", "no gain", "refuted: still worse", "interrupted by a harness restart during the worker phase"].iter().enumerate() {
            let meta = crate::model::ExpMeta { exp: format!("e{:04}", i + 1), idea: "dqi: compiler tweak".into(), ..Default::default() };
            let mut row = crate::step::base_row_pub(&meta, crate::model::ExpStatus::WorkerFailed, Some(fail.to_string()));
            row.family = Some("new compiler (variant)".into());
            crate::store::append_jsonl(&ws.ledger(), &row).unwrap();
        }
        let draft = |text: &str| IdeaDraft { text: text.into(), mechanism: "a mechanism long enough to pass the length check".into(), test: "a pre-registered test long enough to pass".into(), family: Some("compiler (register reuse)".into()), ..Default::default() };
        let r = gate_check(&ws, &draft("dqi: yet another compiler variant with a twist"), IdeaSource::Strategist).unwrap().expect("dead family refused");
        assert!(r.reason.contains("dead") && r.reason.contains("6 informative runs"), "{}", r.reason);
        assert!(gate_check(&ws, &draft("dqi: unlike e0002, keep the THC rank and reuse registers"), IdeaSource::Strategist).unwrap().is_none(), "a citation passes");
        assert!(gate_check(&ws, &draft("dqi: compiler variant"), IdeaSource::User).unwrap().is_none(), "user ideas are never blocked");
    }

    #[test]
    fn family_key_is_the_same_in_the_gate_and_the_dispatch_order() {
        let d = tempfile::tempdir().unwrap();
        let ws = Ws { slug: "fk".into(), root: d.path().to_path_buf() };
        std::fs::create_dir_all(ws.jobs_dir()).unwrap();
        crate::store::save_json(&ws.comp_json(), &crate::model::Comp { slug: "fk".into(), competition: "c".into(), ..Default::default() }).unwrap();
        for (i, fail) in ["no gain", "refuted: no headroom", "no gain", "refuted: worse", "no gain", "refuted: still worse"].iter().enumerate() {
            let meta = crate::model::ExpMeta { exp: format!("e{:04}", i + 1), idea: "dqi: compiler tweak".into(), ..Default::default() };
            let mut row = crate::step::base_row_pub(&meta, crate::model::ExpStatus::WorkerFailed, Some(fail.to_string()));
            row.family = None;
            crate::store::append_jsonl(&ws.ledger(), &row).unwrap();
        }
        // No family label: the gate and the dispatch order both fall back to the text's head.
        let draft = IdeaDraft { text: "dqi: compiler tweak, once more".into(), mechanism: "a mechanism long enough to pass the length check".into(), test: "a pre-registered test long enough to pass".into(), ..Default::default() };
        let r = gate_check(&ws, &draft, IdeaSource::Strategist).unwrap().expect("dead family refused");
        assert!(r.reason.contains("dqi: compiler tweak"), "{}", r.reason);
        let idea = add(&ws, draft, IdeaSource::Worker).unwrap().unwrap();
        assert_eq!(family_runs(&ws, std::slice::from_ref(&idea)).get(&idea.id).copied(), Some(6), "same key as the gate, not 'unlabelled'");
    }

    #[test]
    fn fallbacks_and_counts_skip_ideas_that_cannot_dispatch() {
        let d = tempfile::tempdir().unwrap();
        let ws = Ws { slug: "dq".into(), root: d.path().to_path_buf() };
        std::fs::create_dir_all(ws.jobs_dir()).unwrap();
        crate::store::save_json(&ws.comp_json(), &crate::model::Comp { slug: "dq".into(), competition: "c".into(), ..Default::default() }).unwrap();
        let mk = |id: &str, source: IdeaSource, gate: Option<&str>, prio: u8| Idea {
            id: id.into(),
            ts: Utc::now(),
            source,
            draft: IdeaDraft { text: format!("idea {id}"), priority: Some(prio), research: gate.map(|g| crate::research::memory::IdeaMeta { licence_gate: Some(g.into()), ..Default::default() }), ..Default::default() },
            status: IdeaStatus::Queued,
            deadline: None,
            exp: None,
            reason: None,
        };
        // A research idea behind an undecided licence gate, with the best priority.
        for i in [mk("i1", IdeaSource::Research, Some("g404"), 1), mk("i2", IdeaSource::Strategist, None, 3), mk("i3", IdeaSource::Strategist, None, 2)] {
            crate::store::append_jsonl(&ideas_path(&ws), &i).unwrap();
        }
        let all = list(&ws).unwrap();
        assert!(!dispatchable(&ws, &all[0]) && dispatchable(&ws, &all[1]));
        let order: Vec<String> = dispatch_order(&ws).unwrap().into_iter().map(|i| i.id).collect();
        assert_eq!(order, ["i3", "i2"], "gated research idea left out; priority before age");
        assert_eq!(pick_next(&ws, 0, Utc::now()).unwrap().map(|i| i.id).as_deref(), Some(order[0].as_str()), "same first pick as pick_next");
    }

    fn d(text: &str, mech: &str, test: &str) -> IdeaDraft {
        IdeaDraft { text: text.into(), mechanism: mech.into(), test: test.into(), ..Default::default() }
    }

    #[test]
    fn idea_queue() {
        let home = tempfile::tempdir().unwrap();
        std::env::set_var("HK_HOME", home.path());
        let ws = Ws::create("t-ideas").unwrap();

        // Missing mechanism / test.
        let r = add(&ws, d("train a gradient boosted model on tabular data", "", ""), IdeaSource::Worker).unwrap().unwrap_err();
        assert!(r.reason.contains("mechanism") && r.reason.contains("test"), "{}", r.reason);
        let r = add(&ws, d("short", "x", "y"), IdeaSource::Strategist).unwrap().unwrap_err();
        assert!(r.reason.contains("text"));

        // Clear idea passes, priority default and clamp, ids.
        let a = add(
            &ws,
            d("target encode high cardinality categorical columns", "categoricals carry signal that one hot loses", "holdout gain above noise"),
            IdeaSource::Strategist,
        )
        .unwrap()
        .unwrap();
        assert_eq!(a.id, "i0001");
        assert_eq!(a.draft.priority, Some(3));
        assert_eq!(a.status, IdeaStatus::Queued);
        assert!(a.deadline.is_none());
        let mut p = d("tune learning rate schedule for the booster", "lower rate with more trees reduces variance", "cv improves");
        p.priority = Some(9);
        let b = add(&ws, p, IdeaSource::Worker).unwrap().unwrap();
        assert_eq!(b.draft.priority, Some(5));

        // Near-duplicate refused with id and evidence.
        let dup = add(
            &ws,
            d("target encoding of high cardinality categorical columns", "categoricals carry signal that one hot loses", "gain on holdout"),
            IdeaSource::Worker,
        )
        .unwrap()
        .unwrap_err();
        assert!(dup.reason.contains("i0001"), "{}", dup.reason);
        assert!(dup.evidence[0].contains("i0001"));

        // Clearly different idea passes.
        let c = add(
            &ws,
            d("blend predictions of two different model families", "errors are weakly correlated across families", "blend beats best single"),
            IdeaSource::Auditor,
        )
        .unwrap()
        .unwrap();
        assert_eq!(c.id, "i0003");

        // Tombstone match refusal with evidence.
        let t = add_tombstone(&ws, "pseudo labeling the test set improves holdout", "leaked test rows inflate the score", vec!["exp e0007 gain vanished on LB".into()], "auditor").unwrap();
        assert_eq!(t.id, "t0001");
        let r = add(
            &ws,
            d("pseudo labeling the test set to improve holdout", "leaked test rows inflate the score nicely", "holdout rises"),
            IdeaSource::Strategist,
        )
        .unwrap()
        .unwrap_err();
        assert!(r.reason.contains("t0001"));
        assert!(r.evidence.iter().any(|e| e.contains("pseudo") ) && r.evidence.iter().any(|e| e.contains("e0007")));

        // User idea: warning, not refusal; deadline set; no mechanism needed.
        let u = add(&ws, d("try pseudo labeling the test set to improve holdout", "", ""), IdeaSource::User).unwrap().unwrap();
        assert_eq!(u.source, IdeaSource::User);
        let dl = u.deadline.unwrap();
        assert_eq!((dl - u.ts).num_hours(), USER_IDEA_DEADLINE_H);
        assert!(u.reason.as_deref().unwrap().contains("t0001"));

        // set_status latest wins.
        set_status(&ws, "i0001", IdeaStatus::Running, Some("e0001"), None).unwrap();
        set_status(&ws, "i0001", IdeaStatus::Done, None, Some("gain 0.01")).unwrap();
        let g = get(&ws, "i0001").unwrap().unwrap();
        assert_eq!(g.status, IdeaStatus::Done);
        assert_eq!(g.exp.as_deref(), Some("e0001"));
        assert_eq!(g.reason.as_deref(), Some("gain 0.01"));
        assert_eq!(list(&ws).unwrap().len(), 4);
        assert!(set_status(&ws, "i9999", IdeaStatus::Done, None, None).is_err());
        // Done ideas still block duplicates, with outcome.
        let dup = add(
            &ws,
            d("target encode high cardinality categorical columns", "categoricals carry signal that one hot loses", "holdout gain above noise"),
            IdeaSource::Worker,
        )
        .unwrap()
        .unwrap_err();
        assert!(dup.evidence.iter().any(|e| e.contains("gain 0.01")));

        // Priority ordering: i0002 (prio 5) vs i0003 (prio 3), user i0004 (prio 3, newest). since_user=0.
        let now = Utc::now();
        assert_eq!(pick_next(&ws, 0, now).unwrap().unwrap().id, "i0003");
        // Reserved share: after 3 dispatched without a user idea, the user idea goes.
        assert_eq!(pick_next(&ws, 2, now).unwrap().unwrap().id, "i0003");
        assert_eq!(pick_next(&ws, 3, now).unwrap().unwrap().id, "i0004");
        // Deadline within 12h forces the user idea.
        assert_eq!(pick_next(&ws, 0, dl - Duration::hours(11)).unwrap().unwrap().id, "i0004");
        assert_eq!(pick_next(&ws, 0, dl - Duration::hours(13)).unwrap().unwrap().id, "i0003");

        // Overdue.
        assert!(overdue_user_ideas(&ws, dl - Duration::hours(1)).unwrap().is_empty());
        assert_eq!(overdue_user_ideas(&ws, dl + Duration::hours(1)).unwrap()[0].id, "i0004");
        set_status(&ws, "i0004", IdeaStatus::Running, Some("e0002"), None).unwrap();
        assert!(overdue_user_ideas(&ws, dl + Duration::hours(1)).unwrap().is_empty());

        // Sequence: with a user idea queued, the share is honoured every USER_SHARE_EVERY picks.
        let u2 = add(&ws, d("sweep the batch size of the neural network", "", ""), IdeaSource::User).unwrap().unwrap();
        let mut since = 0u32;
        let mut picks = vec![];
        for _ in 0..3 {
            let p = pick_next(&ws, since, now).unwrap().unwrap();
            if p.source == IdeaSource::User {
                since = 0;
            } else {
                since += 1;
            }
            picks.push(p.id.clone());
            set_status(&ws, &p.id, IdeaStatus::Done, None, None).unwrap();
        }
        assert_eq!(picks, vec!["i0003".to_string(), u2.id.clone(), "i0002".to_string()]);
        assert!(pick_next(&ws, 0, now).unwrap().is_none());
    }

    #[test]
    fn paraphrase_caught_by_bigrams() {
        let tomb = "pseudo labeling the test set improves holdout leaked test rows inflate the score";
        let d = "Pseudo labeling the test set improves holdout once confidence is calibrated. Leaked test rows inflate the score only without calibration; isotonic calibration on folds fixes it";
        assert!(jaccard(&tokens(d), &tokens(tomb)) < TOMBSTONE_SIM, "the old word rule misses it");
        let none = HashSet::new();
        let (_, rule) = tomb_rule(d, ": pseudo labeling", &none, tomb, ": other key", &none).expect("caught by phrases");
        assert!(rule.starts_with("phrase (bigram) overlap"), "{rule}");
    }

    #[test]
    fn same_key_lower_bar() {
        let claim = "target encoding of city does not beat one-hot";
        let tomb = format!("{claim} no holdout gain at 3 seeds");
        let d = "target encoding city with smoothing beats one-hot on holdout rare cities shrink";
        let none = HashSet::new();
        // Same canonical key (famkey::idea_key: the label's head, here the first two words).
        let tk = crate::famkey::idea_key(&[], claim, None);
        let dk = crate::famkey::idea_key(&[], d, None);
        assert_eq!(tk, dk);
        let (sim, rule) = tomb_rule(d, &dk, &none, &tomb, &tk, &none).expect("same key, lower word bar");
        assert!((TOMB_UNI_SAME_KEY..TOMBSTONE_SIM).contains(&sim) && rule.starts_with("same family"), "{sim} {rule}");
        // Another key: the same words are not enough.
        let other = crate::famkey::idea_key(&[], d, Some("smoothing"));
        assert!(tomb_rule(d, &other, &none, &tomb, &tk, &none).is_none());
        // "unlabelled" keys never match by key.
        assert!(tomb_rule(d, ": unlabelled", &none, &tomb, ": unlabelled", &none).is_none());
    }

    #[test]
    fn ref_overlap() {
        let tomb = "lag features of sales do not help no gain on the holdout";
        let d = "lag features over 7 and 28 days weekly cycles in demand";
        let k = crate::famkey::idea_key(&[], tomb, None);
        assert_eq!(k, crate::famkey::idea_key(&[], d, None));
        let tr = ref_ids("see e0007 and 2310.01234v2, kaggle:4567, owner/lag-features-nb");
        assert_eq!(tr, ["e0007", "2310.01234", "kaggle:4567", "owner/lag-features-nb"].iter().map(|s| s.to_string()).collect::<HashSet<_>>());
        assert!(ref_ids("solution.py:12 and e2e tests, 0.85 AUC, 1/2 rows").is_empty());
        let (_, rule) = tomb_rule(d, &k, &ref_ids("builds on e0007"), tomb, &k, &tr).expect("shared ref, same key");
        assert!(rule.contains("e0007"), "{rule}");
        assert!(tomb_rule(d, &k, &ref_ids("builds on e0009"), tomb, &k, &tr).is_none(), "no shared ref");
        assert!(tomb_rule(d, ": other", &ref_ids("e0007"), tomb, &k, &tr).is_none(), "a shared ref needs the same key");
    }

    #[test]
    fn untested_done_ideas_are_not_duplicates_and_requeue_clears_exp() {
        use crate::model::ExpStatus;
        assert!(untested_run(ExpStatus::WorkerFailed, Some("worker ended (success) without an accepted submit")));
        assert!(untested_run(ExpStatus::WorkerFailed, Some("harness error in the worker phase: e0064")));
        assert!(untested_run(ExpStatus::RunFailed, Some("worker ended (limit_exceeded) without an accepted submit")));
        assert!(!untested_run(ExpStatus::WorkerFailed, Some("refuted: no headroom")));
        assert!(!untested_run(ExpStatus::SmokeFailed, Some("every candidate failed verification")));
        assert!(untested_outcome("WorkerFailed"));
        assert!(untested_outcome("WorkerFailed: worker ended (context_ceiling) without an accepted submit"));
        assert!(!untested_outcome("WorkerFailed: refuted: worse"));
        assert!(!untested_outcome("Scored holdout 0.84358"));

        let d0 = tempfile::tempdir().unwrap();
        let ws = Ws { slug: "ut".into(), root: d0.path().to_path_buf() };
        std::fs::create_dir_all(ws.jobs_dir()).unwrap();
        crate::store::save_json(&ws.comp_json(), &crate::model::Comp { slug: "ut".into(), competition: "c".into(), ..Default::default() }).unwrap();
        let draft = || d("target encode high cardinality categorical columns", "categoricals carry signal that one hot loses", "holdout gain above noise");
        let a = add(&ws, draft(), IdeaSource::Strategist).unwrap().unwrap();
        set_status(&ws, &a.id, IdeaStatus::Running, Some("e0001"), None).unwrap();
        let meta = crate::model::ExpMeta { exp: "e0001".into(), idea: a.draft.text.clone(), idea_id: Some(a.id.clone()), ..Default::default() };
        let row = crate::step::base_row_pub(&meta, ExpStatus::WorkerFailed, Some("worker ended (context_ceiling) without an accepted submit".into()));
        crate::store::append_jsonl(&ws.ledger(), &row).unwrap();
        set_status(&ws, &a.id, IdeaStatus::Done, Some("e0001"), Some("WorkerFailed")).unwrap();
        let b = add(&ws, draft(), IdeaSource::Strategist).unwrap().expect("an untested idea may come back");
        // A requeue drops the old exp.
        set_status(&ws, &b.id, IdeaStatus::Running, Some("e0002"), None).unwrap();
        set_status(&ws, &b.id, IdeaStatus::Queued, None, Some("requeued: e0002 was interrupted")).unwrap();
        assert_eq!(get(&ws, &b.id).unwrap().unwrap().exp, None);
        // The queued one is still a duplicate.
        assert!(add(&ws, draft(), IdeaSource::Strategist).unwrap().is_err());
    }

    #[test]
    fn tombstone_key_is_the_cited_experiments_idea_family() {
        let d0 = tempfile::tempdir().unwrap();
        let ws = Ws { slug: "tk".into(), root: d0.path().to_path_buf() };
        std::fs::create_dir_all(ws.jobs_dir()).unwrap();
        crate::store::save_json(&ws.comp_json(), &crate::model::Comp { slug: "tk".into(), competition: "c".into(), ..Default::default() }).unwrap();
        let mut dr = d("Replace the GBM with the WCG rule model", "group survival carries signal beyond gender", "holdout gain above noise");
        dr.family = Some("rule-based family groups (WCG)".into());
        let a = add(&ws, dr, IdeaSource::Strategist).unwrap().unwrap();
        set_status(&ws, &a.id, IdeaStatus::Done, Some("e0004"), Some("Scored holdout 0.84")).unwrap();
        let t = add_tombstone(&ws, "P3-female residual rules add nothing", "net CV -5 rows", vec!["e0004".into()], "worker").unwrap();
        let want = crate::famkey::idea_key(&[], &a.draft.text, a.draft.family.as_deref());
        assert_eq!(want, ": rule based family groups");
        assert_eq!(t.family_key.as_deref(), Some(want.as_str()));
        let (k, _) = tomb_key_refs(&Tombstone { family_key: None, ..t.clone() }, &[], &crate::famkey::exp_ideas(&ws));
        assert_eq!(k, want);
    }

    #[test]
    fn unrelated_not_matched() {
        let tomb = "pseudo labeling the test set improves holdout leaked test rows inflate the score";
        let d = "Ridge stacking of fold predictions with a monotone constraint. stacking weights are stable across folds";
        let r = ref_ids("e0003");
        assert!(tomb_rule(d, ": ridge stacking", &r, tomb, ": pseudo labeling", &r).is_none());
    }

    #[test]
    fn rephrased_dead_idea_is_refused_at_the_gate() {
        let d = tempfile::tempdir().unwrap();
        let ws = Ws { slug: "tb".into(), root: d.path().to_path_buf() };
        std::fs::create_dir_all(ws.jobs_dir()).unwrap();
        crate::store::save_json(&ws.comp_json(), &crate::model::Comp { slug: "tb".into(), competition: "c".into(), ..Default::default() }).unwrap();
        let t = add_tombstone(&ws, "pseudo labeling the test set improves holdout", "leaked test rows inflate the score", vec!["e0007".into()], "auditor").unwrap();
        assert_eq!(t.family_key, None, "e0007 has no known idea: no key, not the claim's first words");
        assert_eq!(t.refs, vec!["e0007".to_string()]);
        let draft = IdeaDraft {
            text: "Pseudo labeling the test set improves holdout once confidence is calibrated".into(),
            mechanism: "Leaked test rows inflate the score only without calibration; isotonic calibration on folds fixes it".into(),
            test: "holdout gain above noise at 3 seeds".into(),
            ..Default::default()
        };
        let r = gate_check(&ws, &draft, IdeaSource::Strategist).unwrap().expect("refused");
        assert!(r.reason.contains(&t.id) && r.reason.contains("bigram"), "{}", r.reason);
        // An old tombstone (no key, no refs stored) is matched the same way: derived lazily.
        let old = Tombstone { family_key: None, refs: vec![], ..t.clone() };
        let (k, refs) = tomb_key_refs(&old, &[], &Default::default());
        assert_eq!((k.as_str(), refs.contains("e0007")), ("", true));
        // An unrelated idea passes.
        let ok = IdeaDraft { text: "ridge stacking of fold predictions".into(), mechanism: "errors of the families are weakly correlated".into(), test: "stack beats the best single".into(), ..Default::default() };
        assert!(gate_check(&ws, &ok, IdeaSource::Strategist).unwrap().is_none());
    }

    #[test]
    fn an_idea_overtaken_for_hours_is_starved_unless_it_was_requeued() {
        let now = Utc::now();
        let idea = |id: &str, h: i64, status: IdeaStatus, exp: Option<&str>, reason: Option<&str>| Idea { id: id.into(), ts: now - Duration::hours(h), source: IdeaSource::Strategist, draft: IdeaDraft { text: id.into(), ..Default::default() }, status, deadline: None, exp: exp.map(String::from), reason: reason.map(String::from) };
        let mut all = vec![
            idea("old", 13, IdeaStatus::Queued, None, None),
            idea("failing", 13, IdeaStatus::Queued, None, Some("requeued after restart: e0003 RunFailed")),
            idea("young", 2, IdeaStatus::Queued, None, None),
            idea("n1", 5, IdeaStatus::Done, Some("e0005"), None),
        ];
        assert!(starved_ids(&all, now).is_empty(), "one newer dispatch is not starvation");
        all.push(idea("n2", 4, IdeaStatus::Running, Some("e0006"), None));
        assert_eq!(starved_ids(&all, now), HashSet::from(["old".to_string()]));
        // Requeued for reasons not its own (user stop, harness error): still starved.
        all.push(idea("stopped", 13, IdeaStatus::Queued, None, Some("requeued: e0004 was stopped by the user")));
        all.push(idea("herr", 13, IdeaStatus::Queued, None, Some("harness error 1 of 3, requeued: kaggle 500")));
        assert_eq!(starved_ids(&all, now), HashSet::from(["old".to_string(), "stopped".to_string(), "herr".to_string()]));
        assert!(requeued_after_own_failure(Some("requeued after restart: e0003 kernel version was overwritten")));
        assert!(!requeued_after_own_failure(Some("requeued: e0003 was interrupted by a harness restart")));
    }

    #[test]
    fn cheaper_idea_wins_tie() {
        let d = tempfile::tempdir().unwrap();
        let ws = Ws { slug: "ct".into(), root: d.path().to_path_buf() };
        std::fs::create_dir_all(ws.jobs_dir()).unwrap();
        crate::store::save_json(&ws.comp_json(), &crate::model::Comp { slug: "ct".into(), competition: "c".into(), ..Default::default() }).unwrap();
        let draft = |text: &str, fam: &str, refs: &[&str], prio: u8| IdeaDraft {
            text: text.into(),
            mechanism: "a mechanism long enough to pass the length check".into(),
            test: "a pre-registered test long enough to pass".into(),
            family: Some(fam.into()),
            priority: Some(prio),
            refs: refs.iter().map(|r| r.to_string()).collect(),
            ..Default::default()
        };
        // Older, same runs (0) and priority, but a 3 h GPU run: the CPU idea goes first.
        let gpu = add(&ws, draft("fine-tune a sequence transformer on the event logs", "transformer", &["gpu:3"], 2), IdeaSource::Strategist).unwrap().unwrap();
        let cpu = add(&ws, draft("gradient boosting on aggregated event counts", "count gbdt", &[], 2), IdeaSource::Strategist).unwrap().unwrap();
        assert_eq!(pick_next(&ws, 0, Utc::now()).unwrap().unwrap().id, cpu.id, "gpu idea {} is costlier", gpu.id);
        // Priority still beats cost: the tie-break only breaks ties.
        let urgent = add(&ws, draft("a GPU tabular net with embeddings for every category", "embedding mlp", &["gpu:2"], 1), IdeaSource::Strategist).unwrap().unwrap();
        assert_eq!(pick_next(&ws, 0, Utc::now()).unwrap().unwrap().id, urgent.id);
        // A harness rerun corrects a measurement: it goes before new ideas, even lower priority.
        let rerun = add(&ws, draft("rerun of e0010 on its notebook's GPU", "notebook trunk", &["rerun:e0010"], 3), IdeaSource::Harness).unwrap().unwrap();
        assert_eq!(pick_next(&ws, 0, Utc::now()).unwrap().unwrap().id, rerun.id);
        // Token means: a family with 2 charged experiments has a mean; one with 1 has none.
        let mut stats = BTreeMap::new();
        stats.insert("a".to_string(), crate::famkey::Stats { exps: vec!["e1".into(), "e2".into()], ..Default::default() });
        stats.insert("b".to_string(), crate::famkey::Stats { exps: vec!["e3".into()], ..Default::default() });
        let mut by_exp = BTreeMap::new();
        for (e, w) in [("e1", 1000.0), ("e2", 3000.0), ("e3", 50.0)] {
            by_exp.insert(e.to_string(), crate::charge::Tot { runs: 1, cost_usd: 0.0, weighted: w });
        }
        let m = family_token_means(&stats, &by_exp);
        assert_eq!(m.get("a"), Some(&2000.0));
        assert!(!m.contains_key("b"));
        assert_eq!(cost_cmp((0.0, 2000.0), (0.0, 50.0)), std::cmp::Ordering::Greater);
        assert_eq!(cost_cmp((0.0, 9e9), (1.0, 0.0)), std::cmp::Ordering::Less, "GPU hours first");
    }

}
