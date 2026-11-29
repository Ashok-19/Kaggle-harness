//! The research lane (docs/research-lane.md): a cheap, question-driven researcher role whose
//! output is verified in code and measured. Past solutions and released code first, papers
//! second.
//!
//! - `guards`: canonical ids, injection stripping, licences, quote/number checks;
//! - `net`: polite HTTP (per-backend token buckets), fixtures for tests;
//! - `search`: `paper_search` (Semantic Scholar, arXiv, Hugging Face Papers, pwc-archive) and
//!   existence checks; `read`: `paper_read` (arXiv HTML → GROBID → pdftotext);
//!   `code`: `code_search` (GitHub + paper links, SPDX licence, pinned file reads);
//! - `store`: the global cache; `memory`: per-competition research memory, briefs, cards;
//! - `gate`: the Research idea gate and dispatch share; `lane`: triggers, budgets, the contract;
//! - `priors`: the priors library and L3 priors; `analysis`: `analysis_run` on our sample.

pub mod analysis;
pub mod code;
pub mod gate;
pub mod guards;
pub mod lane;
pub mod memory;
pub mod net;
pub mod priors;
pub mod read;
pub mod search;
pub mod store;

pub use memory::{IdeaMeta, TombScope};

use crate::model::IdeaSource;
use crate::paths::Ws;

/// Scope of a tombstone written on experiment `exp` when it ran a research idea with a paper:
/// paper id, measured Δ with its CI, family and setting.
pub fn tomb_scope_for_exp(ws: &Ws, exp: &str) -> Option<TombScope> {
    if !(exp.len() == 5 && exp.starts_with('e')) {
        return None;
    }
    let a = memory::attributed(ws).into_iter().find(|a| a.exp == exp)?;
    if a.source != IdeaSource::Research {
        return None;
    }
    let rows: Vec<crate::model::LedgerRow> = crate::store::read_jsonl(&ws.ledger()).ok()?;
    let row = rows.iter().rev().find(|r| r.exp == exp);
    let family = row.and_then(|r| r.family.clone()).or_else(|| crate::facts::load_card(ws, exp).and_then(|c| c["family"].as_str().map(String::from)));
    let setting = row.and_then(|r| r.parent.clone()).map(|p| format!("single change on {p}")).or(Some("no parent".into()));
    Some(TombScope { paper: a.paper.clone(), delta: a.gain, ci: a.ci, family, setting })
}

// ---------------------------------------------------------------------------------------------
// `hk research <slug>`: the payoff report (and the lane on/off A/B split)
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct SourceStats {
    pub source: String,
    pub ideas: u32,
    pub experiments: u32,
    pub scored: u32,
    pub promoted: u32,
    pub accepted_delta: f64,
}

#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct Report {
    pub runs: u32,
    pub runs_by_outcome: std::collections::BTreeMap<String, u32>,
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub cost_usd: f64,
    pub five_hour_used: f64,
    pub questions_open: u32,
    pub questions_closed: u32,
    pub papers: u32,
    pub claims: u32,
    pub by_source: Vec<SourceStats>,
    /// Lane on vs off (experiments dispatched while the lane was on / off).
    pub ab: Vec<SourceStats>,
    pub attribution: Vec<String>,
}

fn lane_on_at(toggles: &[(chrono::DateTime<chrono::Utc>, bool)], t: chrono::DateTime<chrono::Utc>) -> bool {
    let mut on = true;
    for (ts, v) in toggles {
        if *ts <= t {
            on = *v;
        }
    }
    on
}

pub fn report(ws: &Ws) -> Report {
    let runs = memory::runs(ws);
    let mut r = Report { runs: runs.len() as u32, ..Default::default() };
    for x in &runs {
        *r.runs_by_outcome.entry(x.outcome.clone()).or_default() += 1;
        r.tokens_in += x.usage.input_tokens + x.usage.cache_read_tokens + x.usage.cache_creation_tokens;
        r.tokens_out += x.usage.output_tokens;
        r.cost_usd += x.usage.cost_usd;
        r.five_hour_used += x.five_hour;
    }
    let qs = memory::questions(ws);
    r.questions_open = qs.iter().filter(|q| q.status == "open").count() as u32;
    r.questions_closed = qs.iter().filter(|q| q.status == "closed").count() as u32;
    r.papers = memory::papers(ws).len() as u32;
    r.claims = memory::claims(ws).len() as u32;
    let ideas = crate::ideas::list(ws).unwrap_or_default();
    let att = memory::attributed(ws);
    let rows: Vec<crate::model::LedgerRow> = crate::store::read_jsonl(&ws.ledger()).unwrap_or_default();
    let ts_of = |e: &str| rows.iter().find(|r| r.exp == e).map(|r| r.ts);
    let stats = |name: &str, f: &dyn Fn(&memory::Attributed) -> bool, n_ideas: u32| {
        let xs: Vec<&memory::Attributed> = att.iter().filter(|a| f(a)).collect();
        SourceStats {
            source: name.into(),
            ideas: n_ideas,
            experiments: xs.len() as u32,
            scored: xs.iter().filter(|a| a.scored).count() as u32,
            promoted: xs.iter().filter(|a| a.promoted).count() as u32,
            accepted_delta: xs.iter().filter(|a| a.promoted).filter_map(|a| a.gain).sum::<f64>() + 0.0,
        }
    };
    for (name, src) in [("research", IdeaSource::Research), ("strategist", IdeaSource::Strategist), ("auditor", IdeaSource::Auditor), ("user", IdeaSource::User), ("harness", IdeaSource::Harness)] {
        let n = ideas.iter().filter(|i| i.source == src).count() as u32;
        r.by_source.push(stats(name, &|a: &memory::Attributed| a.source == src, n));
    }
    let toggles = lane::load(ws).toggles;
    r.ab.push(stats("lane on", &|a: &memory::Attributed| ts_of(&a.exp).map(|t| lane_on_at(&toggles, t)).unwrap_or(true), 0));
    r.ab.push(stats("lane off", &|a: &memory::Attributed| ts_of(&a.exp).map(|t| !lane_on_at(&toggles, t)).unwrap_or(false), 0));
    for q in &qs {
        let qi: Vec<&crate::model::Idea> = ideas.iter().filter(|i| i.draft.research.as_ref().and_then(|m| m.question.as_deref()) == Some(q.id.as_str())).collect();
        let mut chain = vec![];
        for i in &qi {
            match att.iter().find(|a| a.idea == i.id) {
                Some(a) => chain.push(format!("{} → {} {}", i.id, a.exp, a.gain.map(|g| format!("Δ {g:+.5}{}", if a.promoted { " promoted" } else { "" })).unwrap_or_else(|| a.failure.clone().map(|f| guards::cut(&f, 40)).unwrap_or_else(|| "unscored".into())))),
                None => chain.push(format!("{} ({:?})", i.id, i.status).to_lowercase()),
            }
        }
        r.attribution.push(format!("{} [{} {}] {}: {}", q.id, q.trigger, q.status, guards::cut(&q.question, 70), if chain.is_empty() { "no ideas".to_string() } else { chain.join("; ") }));
    }
    r
}

pub fn render_report(slug: &str, r: &Report) -> String {
    let mut s = format!("research lane: {slug}\n");
    s.push_str(&format!(
        "runs {} ({}) | tokens in {} out {} | ${:.3} | five-hour window used {:.0}%\n",
        r.runs,
        r.runs_by_outcome.iter().map(|(k, v)| format!("{k} {v}")).collect::<Vec<_>>().join(", "),
        r.tokens_in,
        r.tokens_out,
        r.cost_usd,
        r.five_hour_used * 100.0
    ));
    s.push_str(&format!("questions open {} closed {} | papers {} | claims {}\n", r.questions_open, r.questions_closed, r.papers, r.claims));
    s.push_str("source       ideas  exps  scored  promoted  hit rate  accepted Δ\n");
    for x in r.by_source.iter().chain(r.ab.iter()) {
        let hr = if x.scored > 0 { format!("{:.0}%", 100.0 * x.promoted as f64 / x.scored as f64) } else { "n/a".into() };
        s.push_str(&format!("{:<12} {:>5} {:>5} {:>7} {:>9} {:>9}  {:+.5}\n", x.source, x.ideas, x.experiments, x.scored, x.promoted, hr, x.accepted_delta));
    }
    if !r.attribution.is_empty() {
        s.push_str("attribution (question → ideas → experiments → Δ):\n");
        for a in &r.attribution {
            s.push_str(&format!("  {a}\n"));
        }
    }
    s.trim_end().to_string()
}

#[cfg(test)]
pub fn test_comp() -> crate::model::Comp {
    use crate::model::*;
    Comp {
        slug: "t".into(),
        competition: "titanic".into(),
        metric: "accuracy".into(),
        direction: Direction::Max,
        scorer: ScorerType::Holdout,
        task: Task::Binary,
        id_col: "PassengerId".into(),
        target_cols: vec!["Survived".into()],
        train_file: "train.csv".into(),
        test_file: "test.csv".into(),
        sample_submission: "s.csv".into(),
        holdout_frac: 0.2,
        n_folds: 5,
        seed: 1,
        smoke_rows: 100,
        daily_submission_cap: 5,
        target: "top 10%".into(),
        approved: true,
        ..Comp::default()
    }
}

#[cfg(test)]
mod tests;
