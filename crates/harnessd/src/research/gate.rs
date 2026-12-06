//! The idea gate for `Research` ideas (docs/research-lane.md "From method to experiment"), the
//! Research dispatch share by phase, and the licence user gate.

use super::guards::{self, LicenceClass};
use super::memory::{self, IdeaMeta, LEVERS};
use crate::model::{IdeaDraft, IdeaSource, IdeaStatus};
use crate::paths::Ws;
use regex::Regex;
use std::sync::OnceLock;

/// Dispatch share of Research ideas by phase (the post-close sweep is not dispatched at all).
/// `early` = onboarding / early explore (fewer than `EARLY_EXPS` experiments or no champion).
pub fn dispatch_share(phase: &str, early: bool) -> f64 {
    match phase {
        "explore" if early => 0.25,
        "explore" => 0.15,
        "exploit" => 0.10,
        // converge starts at T-7d; ensemble, endgame and closed follow.
        "converge" | "ensemble" | "endgame" | "closed" => 0.0,
        _ if early => 0.25,
        _ => 0.15,
    }
}

/// Researcher runs per day by phase (the post-close sweep is exempt).
pub fn runs_per_day(phase: &str) -> u32 {
    match phase {
        "explore" => 3,
        "exploit" => 1,
        "converge" | "ensemble" | "endgame" | "closed" => 0,
        _ => 3,
    }
}

pub const EARLY_EXPS: usize = 10;
/// Window over which the share is counted.
pub const SHARE_WINDOW: usize = 20;

/// Is a Research idea due now? `r` research ideas among the last `n` dispatched (n ≤ window).
/// Due when research lags its share, and taking one keeps it within the share of the window.
pub fn research_due(r: usize, n: usize, share: f64) -> bool {
    share > 0.0 && (r as f64) < share * (n + 1) as f64 && (r + 1) as f64 <= share * SHARE_WINDOW as f64 + 1e-9
}

fn sigma_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"(?i)(σ|\bsigma\b|seed[- ]?(sd|std|s\.d\.|standard deviation|noise|spread))").unwrap())
}

/// The pre-registered test is stated in seed σ (a multiple of the seed-to-seed standard deviation).
pub fn test_in_sigma(test: &str) -> bool {
    sigma_re().is_match(test) && test.bytes().any(|b| b.is_ascii_digit())
}

/// Parse the research fields of an idea object (researcher's `idea_propose`).
pub fn parse_meta(v: &serde_json::Value) -> IdeaMeta {
    let s = |k: &str| v.get(k).and_then(|x| x.as_str()).map(|x| x.trim().to_string()).filter(|x| !x.is_empty());
    IdeaMeta {
        question: None,
        paper: s("paper").and_then(|p| guards::parse_pid(&p).ok().map(|p| p.key()).or(Some(p))),
        repo: s("repo"),
        lever: s("lever").unwrap_or_default().to_uppercase(),
        gpu_hours: v.get("gpu_hours").and_then(|x| x.as_f64()).unwrap_or(f64::NAN),
        ablation: guards::model_text(&s("ablation").unwrap_or_default(), 600),
        changes: s("changes").unwrap_or_default().to_lowercase(),
        changed_condition: s("changed_condition").map(|c| guards::model_text(&c, 300)),
        external: v.get("external").and_then(|x| x.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).take(5).collect()).unwrap_or_default(),
        licence_gate: None,
        retry_of: None,
    }
}

/// Licence class of the repo an idea uses (None = no repo).
pub fn repo_licence(ws: &Ws, m: &IdeaMeta) -> Option<(String, LicenceClass)> {
    let r = m.repo.as_ref()?;
    let id = r.split('@').next().unwrap_or(r).to_lowercase();
    let card = super::code::card_get(&super::store::global_root(ws), &id)?;
    Some((card.spdx.clone(), guards::classify_licence(&card.spdx)))
}

/// Gate checks for a Research idea. Err(reason, evidence) = refused.
pub fn check(ws: &Ws, d: &IdeaDraft) -> Result<(), (String, Vec<String>)> {
    let Some(m) = d.research.as_ref() else {
        return Err(("a research idea needs its research fields: lever, gpu_hours, ablation, changes (and paper/repo when it uses one)".into(), vec![]));
    };
    let mut missing = vec![];
    let refs_ok = d.refs.iter().any(|r| memory::verified_ref(ws, r)) || m.paper.as_deref().map(|p| memory::verified_ref(ws, p)).unwrap_or(false);
    if !refs_ok {
        missing.push("a verified ref (a paper recorded with research_record, a Kaggle discussion read with kaggle_read as kaggle:<topic id>, or a pinned repo gh:owner/repo)".to_string());
    }
    if let Some(p) = &m.paper {
        if !memory::papers(ws).iter().any(|r| &r.id == p) {
            missing.push(format!("paper {} recorded first (research_record kind=paper)", guards::cut(p, 40)));
        }
    }
    if !LEVERS.contains(&m.lever.as_str()) {
        missing.push(format!("lever (one of {})", LEVERS.join(", ")));
    }
    if !m.gpu_hours.is_finite() || !(0.0..=9.0).contains(&m.gpu_hours) {
        missing.push("gpu_hours (an estimate between 0 and 9; 0 for CPU)".into());
    }
    if m.ablation.chars().count() < 20 {
        missing.push("ablation (the plan that isolates the method's effect, at least 20 characters)".into());
    }
    if !test_in_sigma(&d.test) {
        missing.push("a pre-registered test stated in seed σ (e.g. \"holdout gain ≥ 2σ of the seed-to-seed spread over 3 seeds\")".into());
    }
    if !["lever", "family", "none"].contains(&m.changes.as_str()) {
        missing.push("changes (lever | family | none: what it changes relative to the champion)".into());
    }
    if !missing.is_empty() {
        return Err((format!("research idea incomplete: {}", missing.join("; ")), vec![]));
    }
    // Rules: external sources must be allowed for the competition.
    if !m.external.is_empty() {
        let comp = crate::ops::load_comp(ws).ok();
        let allowed: Vec<String> = comp.map(|c| c.allowed_sources.iter().map(|a| a.reference.clone()).collect()).unwrap_or_default();
        let bad: Vec<&String> = m.external.iter().filter(|e| !allowed.contains(e)).collect();
        if !bad.is_empty() {
            return Err((
                format!("external source(s) {} are not on this competition's allowed sources: only the user adds them, in the app (the competition's Sources tab); for internet-off reruns weights are attached as a dataset", bad.iter().map(|b| guards::cut(b, 60)).collect::<Vec<_>>().join(", ")),
                vec![],
            ));
        }
    }
    // Code: pinned and licensed.
    if let Some(r) = &m.repo {
        let (o, rp) = guards::parse_repo(r.split('@').next().unwrap_or(r)).map_err(|e| (e, vec![]))?;
        let id = format!("gh:{}/{}", o.to_lowercase(), rp.to_lowercase());
        let Some(card) = super::code::card_get(&super::store::global_root(ws), &id) else {
            return Err((format!("repo {id} is not pinned: open it with code_search {{repo}} first"), vec![]));
        };
        let sha = r.split('@').nth(1).unwrap_or("");
        if sha.len() < 7 || !card.sha.starts_with(sha) {
            return Err((format!("repo must be pinned as {} (the sha code_search reported)", card.pinned()), vec![]));
        }
        if guards::classify_licence(&card.spdx) == LicenceClass::Refused {
            return Err((format!("{id} has licence {} which is not usable (allowed: MIT, Apache-2.0, BSD, CC-BY, CC0); implement the method ourselves instead", if card.spdx.is_empty() { "none" } else { &card.spdx }), vec![]));
        }
    }
    // Explore phase: at least half of research ideas change a lever or the family.
    let phase = crate::context::load_state(ws).ok().and_then(|s| s.deadline_phase).unwrap_or_else(|| "explore".into());
    if phase == "explore" && m.changes == "none" {
        let ideas = crate::ideas::list(ws).unwrap_or_default();
        let res: Vec<&crate::model::Idea> = ideas.iter().filter(|i| i.source == IdeaSource::Research && i.status != IdeaStatus::Rejected).collect();
        let none = res.iter().filter(|i| i.draft.research.as_ref().map(|r| r.changes == "none").unwrap_or(false)).count();
        if (none + 1) * 2 > res.len() + 1 {
            return Err((format!("explore phase: at least half of research ideas must change a lever or the family ({none} of {} already change neither)", res.len()), vec![]));
        }
    }
    Ok(())
}

/// After a research idea passed the gate: open the user gate when its licence needs one.
pub fn licence_gate(ws: &Ws, idea_id: &str, m: &IdeaMeta) -> Option<String> {
    let (spdx, class) = repo_licence(ws, m)?;
    if class != LicenceClass::Gate {
        return None;
    }
    crate::ops::open_gate(
        ws,
        "research_licence",
        &format!("Licence {spdx} for {} (idea {idea_id}): allow its use?", m.repo.as_deref().unwrap_or("?")),
        serde_json::json!({"idea": idea_id, "repo": m.repo, "licence": spdx}),
    )
    .ok()
}

/// Is a research idea waiting on an undecided licence gate?
pub fn blocked_by_gate(ws: &Ws, m: &IdeaMeta) -> bool {
    let Some(g) = &m.licence_gate else { return false };
    crate::ops::gates(ws).ok().and_then(|gs| gs.get(g).map(|g| g.status != crate::model::GateStatus::Approved)).unwrap_or(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dispatch_share_by_phase() {
        assert_eq!(dispatch_share("explore", true), 0.25);
        assert_eq!(dispatch_share("explore", false), 0.15);
        assert_eq!(dispatch_share("exploit", false), 0.10);
        for p in ["converge", "ensemble", "endgame", "closed"] {
            assert_eq!(dispatch_share(p, false), 0.0);
            assert_eq!(runs_per_day(p), 0);
        }
        assert_eq!(runs_per_day("explore"), 3);
        assert_eq!(runs_per_day("exploit"), 1);
    }

    /// Simulate dispatching with a research idea always queued: the realised share matches.
    fn simulate(share: f64, steps: usize) -> usize {
        let mut hist: Vec<bool> = vec![];
        for _ in 0..steps {
            let w = &hist[hist.len().saturating_sub(SHARE_WINDOW)..];
            let r = w.iter().filter(|x| **x).count();
            hist.push(research_due(r, w.len(), share));
        }
        hist.iter().filter(|x| **x).count()
    }

    #[test]
    fn research_share_is_honoured_and_capped() {
        assert_eq!(simulate(0.25, 40), 10);
        assert_eq!(simulate(0.15, 40), 6);
        assert_eq!(simulate(0.10, 40), 4);
        assert_eq!(simulate(0.0, 40), 0);
        // Spread out, not front-loaded: with 25% the first research comes first, the next after 3 others.
        assert!(research_due(0, 0, 0.25));
        assert!(!research_due(1, 1, 0.25) && !research_due(1, 3, 0.25) && research_due(1, 4, 0.25));
    }

    #[test]
    fn sigma_tests() {
        assert!(test_in_sigma("holdout gain >= 2σ of the seed spread over 3 seeds"));
        assert!(test_in_sigma("gain above 2 sigma (seed std)"));
        assert!(test_in_sigma("beats parent by 1.5 seed-std"));
        assert!(!test_in_sigma("holdout gain above noise"));
        assert!(!test_in_sigma("gain of two sigma"));
    }
}
