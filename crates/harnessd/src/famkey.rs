//! Idea families in code (docs/idea-selection.md, revised after review).
//!
//! The strategist labels families freely ("new compiler (in-place register-overlap invsqrt)"),
//! and on gq 72 ideas carried 72 labels, so nothing about a family could be learned. Here:
//! - a canonical key: the task plus the label's head (bracketed parts and stop words out); a new
//!   label joins an existing key of the same task when their word sets overlap >= 0.6;
//! - informative runs: harness faults (restarts, harness errors, context ceiling, limits) don't
//!   count against a family;
//! - a dead family: >= 4 informative runs, no promotion, no near-miss. `ideas::gate_check`
//!   refuses new ideas for it unless the idea cites one of its experiments;
//! - `pick_next` orders strategist ideas by fewest informative runs on their key, then priority.

use crate::model::{Comp, Idea, LedgerRow, ScorerType};
use crate::paths::Ws;
use std::collections::{BTreeMap, HashMap, HashSet};

const STOP: &[&str] = &["a", "an", "the", "of", "for", "and", "with", "to", "in", "on", "via", "by", "new"];
pub const DEAD_RUNS: u32 = 4;
const MERGE_JACCARD: f64 = 0.6;
/// A banked candidate within this relative cost of its task champion is a near-miss.
const NEAR_REL: f64 = 1e-3;

/// The words of a label's head: lower case, bracketed parts and stop words out. Pure.
pub fn head_words(label: &str) -> Vec<String> {
    let mut depth = 0i32;
    let mut s = String::new();
    for ch in label.chars() {
        match ch {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            _ if depth <= 0 => s.push(ch),
            _ => {}
        }
    }
    s.split(|c: char| !c.is_alphanumeric()).map(|w| w.to_lowercase()).filter(|w| !w.is_empty() && !STOP.contains(&w.as_str())).collect()
}

fn jaccard(a: &[String], b: &[String]) -> f64 {
    let (x, y): (HashSet<&String>, HashSet<&String>) = (a.iter().collect(), b.iter().collect());
    if x.is_empty() || y.is_empty() {
        return 0.0;
    }
    x.intersection(&y).count() as f64 / x.union(&y).count() as f64
}

/// The task of an idea or row text (`task: ...`), or "" (tabular). Pure.
pub fn task_of(text: &str) -> String {
    match text.split_once(':') {
        Some((t, _)) if !t.trim().is_empty() && t.trim().len() <= 24 && !t.trim().contains(' ') => t.trim().to_string(),
        _ => String::new(),
    }
}

/// Canonical keys for a sequence of (task, label): each joins the most similar earlier key of
/// its task when similar enough, else founds one. Pure; deterministic in input order.
pub fn canonical_keys(items: &[(String, String)]) -> Vec<String> {
    let mut keys: Vec<(String, Vec<String>, String)> = vec![];
    let mut out = vec![];
    for (task, label) in items {
        let w = head_words(label);
        let best = keys.iter().filter(|(t, _, _)| t == task).map(|(_, kw, k)| (jaccard(&w, kw), k)).filter(|(j, _)| *j >= MERGE_JACCARD).max_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal)).map(|(_, k)| k.clone());
        let key = match best {
            Some(k) => k,
            None => {
                let k = format!("{task}: {}", if w.is_empty() { "unlabelled".to_string() } else { w.join(" ") });
                keys.push((task.clone(), w, k.clone()));
                k
            }
        };
        out.push(key);
    }
    out
}

/// A failure that says nothing about the idea. Pure.
pub fn harness_fault(failure: &str) -> bool {
    let f = failure.to_lowercase();
    ["interrupted by a harness restart", "harness error", "context_ceiling", "limit_exceeded", "usage limit", "preempt", "no_result", crate::fallback::FAILURE_PREFIX, crate::step::PUSH_REFUSED, crate::step::WORKER_BLOCKED, crate::lanes::STOPPED_ON_KAGGLE].iter().any(|p| f.contains(p))
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Stats {
    pub informative: u32,
    /// Results and dead ends of imported prior work (prior_work.rs) in this family: they rank
    /// it behind families the old work never tried, but never close it.
    pub prior_runs: u32,
    pub promotions: u32,
    pub near_misses: u32,
    pub exps: Vec<String>,
}

impl Stats {
    pub fn dead(&self) -> bool {
        self.informative >= DEAD_RUNS && self.promotions == 0 && self.near_misses == 0
    }
}

/// The family label of an idea: its family when set (non-blank), else the first two words of its
/// text's first line after the task prefix (only when there is one: a colon later in a tabular
/// sentence, or in a "Mechanism: ..." line, is not a prefix). One rule for the ledger (via the
/// row's originating idea), the dead-family gate and the dispatch order, so an idea and the rows
/// it produces land on the same key. Pure.
pub fn label_of(family: Option<&str>, text: &str) -> String {
    match family.map(str::trim).filter(|f| !f.is_empty()) {
        Some(f) => f.to_string(),
        None => {
            let line = text.lines().next().unwrap_or("");
            let body = if task_of(line).is_empty() { line } else { line.split_once(':').map(|x| x.1).unwrap_or(line) };
            body.split_whitespace().take(2).collect::<Vec<_>>().join(" ")
        }
    }
}

/// The canonical key an idea (text and optional family label) joins. Pure.
pub fn idea_key(seen: &[(String, String, String)], text: &str, family: Option<&str>) -> String {
    key_for(seen, &task_of(text), &label_of(family, text))
}

/// A harness-computed code family (`bucket/rephash`, family.rs), not a strategist label. Pure.
pub fn is_code_family(f: &str) -> bool {
    match f.trim().split_once('/') {
        Some((b, h)) => !b.is_empty() && !b.contains(char::is_whitespace) && h.len() >= 6 && h.chars().all(|c| c.is_ascii_hexdigit()),
        None => false,
    }
}

/// Experiment -> originating idea (latest row): the exp's meta `idea_id` first, else any
/// ideas.jsonl row that carried the exp (a requeued idea's latest row no longer does).
pub fn exp_ideas(ws: &Ws) -> HashMap<String, Idea> {
    let rows: Vec<Idea> = crate::store::read_jsonl(&crate::ideas::ideas_path(ws)).unwrap_or_default();
    let mut by_exp: HashMap<String, String> = HashMap::new();
    for r in &rows {
        if let Some(e) = r.exp.as_deref().filter(|e| !e.is_empty()) {
            by_exp.insert(e.to_string(), r.id.clone());
        }
    }
    let latest: HashMap<String, Idea> = rows.into_iter().map(|i| (i.id.clone(), i)).collect();
    if let Ok(rd) = std::fs::read_dir(ws.jobs_dir()) {
        for e in rd.flatten() {
            let exp = e.file_name().to_string_lossy().to_string();
            if let Ok(m) = crate::store::load_json::<crate::model::ExpMeta>(&e.path().join("meta.json")) {
                if let Some(id) = m.idea_id.filter(|id| latest.contains_key(id)) {
                    by_exp.insert(exp, id);
                }
            }
        }
    }
    by_exp.into_iter().filter_map(|(e, id)| latest.get(&id).map(|i| (e, i.clone()))).collect()
}

/// The (task, label) of a ledger row: its originating idea's own (`label_of` of the idea's
/// family and text), so rows and ideas share keys. Without a known idea: a strategist family
/// stored on the row (objective lane), never a computed code family, else the head of the row
/// text's first line (never its mechanism). Pure.
pub fn row_task_label(r: &LedgerRow, idea: Option<&Idea>) -> (String, String) {
    if let Some(i) = idea {
        return (task_of(&i.draft.text), label_of(i.draft.family.as_deref(), &i.draft.text));
    }
    let fam = r.family.as_deref().filter(|f| !is_code_family(f));
    (task_of(&r.idea), label_of(fam, &r.idea))
}

/// Per canonical key: informative runs, promotions, near-misses (exact-objective: a banked own
/// candidate within 0.1% of its task champion's cost, not the champion's bytes; tabular: a banked
/// row). Also returns the key of every (task, label) seen, for new ideas to join.
/// Rows the fallback record marks invalid (identical predictions: measured nothing), live or
/// found by the self-audit: not a family attempt.
pub fn excluded(ws: &Ws) -> HashSet<String> {
    crate::fallback::all(ws).into_values().filter(|r| r.identical_to.is_some()).map(|r| r.exp).collect()
}

pub fn stats(ws: &Ws, comp: &Comp) -> (BTreeMap<String, Stats>, Vec<(String, String, String)>) {
    let rows: Vec<LedgerRow> = crate::store::read_jsonl(&ws.ledger()).unwrap_or_default();
    let rows: Vec<LedgerRow> = rows.into_iter().filter(|r| !crate::polish::is_polish(&r.idea) && !r.idea.starts_with("harness-run")).collect();
    let ideas = exp_ideas(ws);
    let items: Vec<(String, String)> = rows.iter().map(|r| row_task_label(r, ideas.get(&r.exp))).collect();
    let keys = canonical_keys(&items);
    let near: HashSet<String> = if comp.scorer == ScorerType::ExactObjective { objective_near_misses(ws) } else { rows.iter().filter(|r| r.banked && !r.champion).map(|r| r.exp.clone()).collect() };
    let mut m: BTreeMap<String, Stats> = BTreeMap::new();
    let excluded = excluded(ws);
    for (r, k) in rows.iter().zip(&keys) {
        let s = m.entry(k.clone()).or_default();
        s.exps.push(r.exp.clone());
        if r.failure.as_deref().map(harness_fault).unwrap_or(false) || excluded.contains(&r.exp) {
            continue;
        }
        s.informative += 1;
        if r.champion {
            s.promotions += 1;
        } else if near.contains(&r.exp) {
            s.near_misses += 1;
        }
    }
    let mut seen: Vec<(String, String, String)> = items.into_iter().zip(keys).map(|((t, l), k)| (t, l, k)).collect();
    // Prior work: the old families count as explored (ordering only, never the dead gate).
    for (task, label) in crate::prior_work::explored(ws) {
        let k = key_for(&seen, &task, &label);
        m.entry(k.clone()).or_default().prior_runs += 1;
        seen.push((task, label, k));
    }
    (m, seen)
}

fn objective_near_misses(ws: &Ws) -> HashSet<String> {
    let Ok(bank) = crate::objective::bank_latest(ws) else { return HashSet::new() };
    let mut champ: BTreeMap<String, (f64, String)> = BTreeMap::new();
    for t in bank.iter().map(|r| r.task.clone()).collect::<HashSet<_>>() {
        if let Ok(Some(c)) = crate::objective::champion(ws, &t) {
            champ.insert(t, (c.cost_score, c.sha256));
        }
    }
    bank.iter()
        .filter(|r| r.source.kind == "exp")
        .filter(|r| champ.get(&r.task).map(|(c, sha)| *sha != r.sha256 && r.cost_score <= c * (1.0 + NEAR_REL)).unwrap_or(false))
        .filter_map(|r| r.source.exp.clone())
        .collect()
}

/// The key a new idea joins (same rules as the ledger's).
pub fn key_for(seen: &[(String, String, String)], task: &str, label: &str) -> String {
    let w = head_words(label);
    seen.iter()
        .filter(|(t, _, _)| t == task)
        .map(|(_, l, k)| (jaccard(&w, &head_words(l)), k))
        .filter(|(j, _)| *j >= MERGE_JACCARD)
        .max_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal))
        .map(|(_, k)| k.clone())
        .unwrap_or_else(|| format!("{task}: {}", if w.is_empty() { "unlabelled".into() } else { w.join(" ") }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Live gq data, read-only (ignored: run by hand).
    #[test]
    #[ignore]
    fn report_live_gq_families() {
        let home = std::path::PathBuf::from(std::env::var("HOME").unwrap()).join(".local/share/kaggle-harness/comps/gq");
        let ws = crate::paths::Ws { slug: "gq".into(), root: home };
        let comp = crate::ops::load_comp(&ws).unwrap();
        let (m, seen) = stats(&ws, &comp);
        println!("{} rows, {} keys", seen.len(), m.len());
        for (k, s) in &m {
            if s.informative >= 2 {
                println!("{k}: informative {} promotions {} near {} {}", s.informative, s.promotions, s.near_misses, if s.dead() { "DEAD" } else { "" });
            }
        }
    }

    #[test]
    fn labels_collapse_to_keys_per_task() {
        assert_eq!(head_words("new compiler (in-place register-overlap invsqrt)"), vec!["compiler"]);
        let items: Vec<(String, String)> = [
            ("dqi", "approximate decoding"),
            ("dqi", "approximate decoding (cutoff 18)"),
            ("dqi", "decoding approximate"),
            ("invsqrt", "approximate decoding"),
            ("dqi", "local-search block recompiler"),
            ("dqi", "block recompiler local search"),
        ]
        .iter()
        .map(|(t, l)| (t.to_string(), l.to_string()))
        .collect();
        let k = canonical_keys(&items);
        assert_eq!(k[0], k[1]);
        assert_eq!(k[0], k[2]);
        assert_ne!(k[0], k[3], "another task is another family");
        assert_eq!(k[4], k[5]);
        assert_eq!(task_of("dqi: Ω-free error evaluation"), "dqi");
        assert_eq!(task_of("Use a GBDT: depth 6"), "");
    }

    #[test]
    fn harness_faults_do_not_count_and_dead_needs_four_informative_runs() {
        assert!(harness_fault("interrupted by a harness restart during the worker phase"));
        assert!(harness_fault("worker ended (context_ceiling) without an accepted submit"));
        assert!(!harness_fault("refuted: lowering brot below 7 breaks the budget"));
        let s = Stats { informative: 4, ..Default::default() };
        assert!(s.dead());
        assert!(!Stats { informative: 4, near_misses: 1, ..Default::default() }.dead());
        assert!(!Stats { informative: 3, ..Default::default() }.dead());
    }

    #[test]
    fn rows_take_their_originating_ideas_family_not_code_family_or_mechanism() {
        use crate::model::{IdeaDraft, IdeaSource, IdeaStatus};
        assert!(is_code_family("gbdt/7454fdc0"));
        assert!(!is_code_family("new compiler (boundary-word choice + dead-branch don't-care XAG)"));
        assert!(!is_code_family("rule-based family groups (WCG)"));
        let idea = Idea { id: "i3".into(), ts: chrono::Utc::now(), source: IdeaSource::Strategist, draft: IdeaDraft { text: "Replace the GBM with the WCG rule model".into(), family: Some("rule-based family groups (WCG)".into()), ..Default::default() }, status: IdeaStatus::Done, deadline: None, exp: Some("e0004".into()), reason: None };
        let meta = crate::model::ExpMeta { exp: "e0004".into(), idea: "Replace the GBM with the WCG rule model.\nMechanism (why it should work): about 80% of the rows".into(), ..Default::default() };
        let mut row = crate::step::base_row_pub(&meta, crate::model::ExpStatus::Scored, None);
        row.family = Some("gbdt/7454fdc0".into());
        let (t, l) = row_task_label(&row, Some(&idea));
        assert_eq!((t.as_str(), l.as_str()), ("", "rule-based family groups (WCG)"));
        assert_eq!(key_for(&[], &t, &l), idea_key(&[], &idea.draft.text, idea.draft.family.as_deref()), "row and idea share a key");
        // No idea known: never the code family, never text after the mechanism's colon.
        let (_, l) = row_task_label(&row, None);
        assert_eq!(l, "Replace the");
        // gq: a strategist family stored on the row, and the task prefix.
        row.idea = "dqi: compiler tweak\nMechanism: x".into();
        row.family = Some("new compiler (variant)".into());
        assert_eq!(row_task_label(&row, None), ("dqi".to_string(), "new compiler (variant)".to_string()));
        assert_eq!(label_of(None, "Use a GBDT: depth 6"), "Use a");
    }

    #[test]
    fn ideas_without_a_family_join_the_key_of_their_ledger_rows() {
        assert_eq!(label_of(None, "dqi: compiler tweak with a twist"), "compiler tweak");
        assert_eq!(label_of(Some("  "), "dqi: compiler tweak with a twist"), "compiler tweak");
        assert_eq!(label_of(Some("register reuse"), "dqi: compiler tweak"), "register reuse");
        // Ledger rows of family-less ideas, then a new family-less idea of the same kind.
        let items: Vec<(String, String)> = ["dqi: compiler tweak one", "dqi: compiler tweak two"].iter().map(|t| (task_of(t), label_of(None, t))).collect();
        let keys = canonical_keys(&items);
        let seen: Vec<(String, String, String)> = items.into_iter().zip(keys.clone()).map(|((t, l), k)| (t, l, k)).collect();
        let k = idea_key(&seen, "dqi: compiler tweak three", None);
        assert_eq!(k, keys[0]);
        assert_ne!(k, "dqi: unlabelled");
        assert_eq!(idea_key(&seen, "dqi: compiler tweak three", Some("")), k, "a blank family is no family");
    }
}
