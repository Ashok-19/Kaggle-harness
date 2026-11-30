//! Polish lane (research item 8): free Kaggle CPU turned into score with no Claude tokens.
//!
//! An experiment whose build searched (`hk.anytime`) and was verified is a *program*. Re-running
//! it seeded with the current champion (`hk.seed_artifact`) and a new seed often finds a little
//! more: the anytime pattern (AlphaEvolve's chain of heuristics, Santa-style polishing). Each
//! polish run is a harness-run experiment (`dispatch_solution`) through the normal build, verify
//! and audit path, so a polish result is accepted by exactly the same rules as any other.
//!
//! Limits, in code:
//! - at most one polish run in flight per competition, and it never counts against the worker
//!   build lanes (`objstep::builds_in_flight` skips `polish:` ideas);
//! - it starts only while at least 2 Kaggle CPU sessions are free, so one stays for workers;
//! - a program retires after `RETIRE_AFTER` runs without a promotion.

use crate::kjobs::Kaggle;
use crate::model::Comp;
use crate::paths::Ws;
use crate::store;
use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const PREFIX: &str = "polish:";
const RETIRE_AFTER: u32 = 3;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Program {
    pub task: String,
    pub runs: u32,
    pub promotions: u32,
    /// Runs since the last promotion (retirement counter).
    pub dry: u32,
    pub retired: bool,
    pub last_run: Option<DateTime<Utc>>,
    /// Polish experiments already counted.
    #[serde(default)]
    pub counted: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct State {
    pub programs: BTreeMap<String, Program>,
}

fn path(ws: &Ws) -> std::path::PathBuf {
    ws.root.join("polish.json")
}

fn update<T>(ws: &Ws, f: impl FnOnce(&mut State) -> T) -> Result<T> {
    let _l = store::lock_exclusive(&path(ws))?;
    let mut st: State = store::load_json(&path(ws)).unwrap_or_default();
    let r = f(&mut st);
    store::save_json(&path(ws), &st)?;
    Ok(r)
}

/// Is this experiment a polish run (its idea)?
pub fn is_polish(idea: &str) -> bool {
    idea.starts_with(PREFIX)
}

/// The source program of a polish idea `polish:<exp>:<n>`. Pure.
pub fn source_of(idea: &str) -> Option<&str> {
    idea.strip_prefix(PREFIX)?.split(':').next()
}

/// The polish solution: the program's own source with a new seed set before it runs. Pure.
pub fn seeded(solution: &str, seed: u64) -> String {
    format!("import hk as _hk_polish\n_hk_polish.SEED = {seed}\nHK_POLISH = True\n{solution}")
}

/// Choose the next program: not retired, fewest runs, then most promotions. Pure.
pub fn pick(programs: &BTreeMap<String, Program>) -> Option<(String, Program)> {
    programs.iter().filter(|(_, p)| !p.retired).min_by_key(|(_, p)| (p.runs, std::cmp::Reverse(p.promotions))).map(|(k, p)| (k.clone(), p.clone()))
}

/// Count finished polish runs into their programs (promotion resets the dry counter). Pure over
/// the ledger rows: (exp, idea, champion).
pub fn settle(st: &mut State, rows: &[(String, String, bool)]) {
    for (exp, idea, champion) in rows {
        let Some(src) = source_of(idea) else { continue };
        let Some(p) = st.programs.get_mut(src) else { continue };
        if p.counted.contains(exp) {
            continue;
        }
        p.counted.push(exp.clone());
        if *champion {
            p.promotions += 1;
            p.dry = 0;
        } else {
            p.dry += 1;
            if p.dry >= RETIRE_AFTER {
                p.retired = true;
            }
        }
    }
}

/// One polish step from the objective tick: settle finished runs, register new programs, and
/// start one polish run when nothing is polishing and 2 CPU sessions are free.
pub async fn step(ws: &Ws, comp: &Comp, kg: &Kaggle) -> Result<Option<String>> {
    // Programs: verified experiments whose build searched.
    let rows: Vec<crate::model::LedgerRow> = store::read_jsonl(&ws.ledger())?;
    let mut fresh: Vec<(String, String)> = vec![];
    for r in &rows {
        if is_polish(&r.idea) || r.status != crate::model::ExpStatus::Scored {
            continue;
        }
        if let Ok(m) = crate::step::load_meta(ws, &r.exp) {
            if let Some(o) = m.obj.as_ref() {
                if o.anytime.is_some() {
                    fresh.push((r.exp.clone(), o.task.clone()));
                }
            }
        }
    }
    let settled: Vec<(String, String, bool)> = rows.iter().filter(|r| is_polish(&r.idea)).map(|r| (r.exp.clone(), r.idea.clone(), r.champion)).collect();
    update(ws, |st| {
        for (exp, task) in &fresh {
            st.programs.entry(exp.clone()).or_insert_with(|| Program { task: task.clone(), ..Default::default() });
        }
        settle(st, &settled);
    })?;
    if crate::objstep::in_flight(ws)?.iter().any(|m| is_polish(&m.idea)) {
        return Ok(None);
    }
    let (_, used) = kg.gov().in_use();
    if used + 2 > kg.gov().effective_cap(crate::sessions::Kind::Cpu, Utc::now()) {
        return Ok(None);
    }
    let st: State = store::load_json(&path(ws)).unwrap_or_default();
    let Some((src, prog)) = pick(&st.programs) else { return Ok(None) };
    let Ok(sol) = std::fs::read_to_string(ws.exp_dir(&src).join("solution.py")) else {
        update(ws, |st| {
            if let Some(p) = st.programs.get_mut(&src) {
                p.retired = true;
            }
        })?;
        return Ok(None);
    };
    let n = prog.runs + 1;
    let seed = comp.seed.wrapping_add(1_000 * n as u64 + store::sha256_hex(src.as_bytes()).bytes().take(4).map(|b| b as u64).sum::<u64>());
    let idea = format!("{PREFIX}{src}:{n}");
    let (exp, done) = crate::objstep::dispatch_solution(ws, comp, kg, &idea, &prog.task, &seeded(&sol, seed)).await?;
    update(ws, |st| {
        if let Some(p) = st.programs.get_mut(&src) {
            p.runs += 1;
            p.last_run = Some(Utc::now());
        }
    })?;
    crate::ops::event(ws, "polish_start", serde_json::json!({"exp": exp, "program": src, "run": n, "seed": seed, "task": prog.task}))?;
    Ok(Some(format!("polish: {exp} re-runs {src} (run {n}, seed {seed}){}", if done.is_some() { ", ended early" } else { "" })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_are_picked_fairly_and_retired_when_dry() {
        let mut st = State::default();
        st.programs.insert("e1".into(), Program { task: "t".into(), runs: 2, ..Default::default() });
        st.programs.insert("e2".into(), Program { task: "t".into(), runs: 0, ..Default::default() });
        assert_eq!(pick(&st.programs).unwrap().0, "e2", "fewest runs first");
        settle(&mut st, &[("e9".into(), "polish:e1:1".into(), false), ("e10".into(), "polish:e1:2".into(), false)]);
        assert!(!st.programs["e1"].retired);
        settle(&mut st, &[("e9".into(), "polish:e1:1".into(), false)]);
        assert_eq!(st.programs["e1"].dry, 2, "a row is counted once");
        settle(&mut st, &[("e11".into(), "polish:e1:3".into(), true), ("e12".into(), "polish:e1:4".into(), false)]);
        assert_eq!((st.programs["e1"].promotions, st.programs["e1"].dry), (1, 1), "a promotion resets the dry counter");
        settle(&mut st, &[("e13".into(), "polish:e1:5".into(), false), ("e14".into(), "polish:e1:6".into(), false)]);
        assert!(st.programs["e1"].retired);
        assert_eq!(source_of("polish:e0042:3"), Some("e0042"));
        assert!(seeded("def build(o, t): pass\n", 7).starts_with("import hk as _hk_polish\n_hk_polish.SEED = 7\n"));
    }
}
