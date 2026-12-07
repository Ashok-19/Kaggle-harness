//! Self-audit: every `EVERY_H` hours the daemon checks its own recent work for the failure
//! patterns it knows, without Claude and without Kaggle calls:
//! - fallbacks among scored rows the live check never judged (`fallback::judge` from the card,
//!   the lane and the ledger). Past rows are recorded in `fallbacks.jsonl`, which takes
//!   invalid ones out of the family counts; they are never re-labelled or demoted here.
//! - ideas starved by the queue order (`ideas::starved_ids`; the order already moves them up).
//! - full kernels in flight whose pushed metadata contradicts their experiment: a GPU
//!   notebook's reproduction pushed without a GPU (not `cpu_ok`).
//!
//! Each run appends to `selfaudit.jsonl`; one notification lists what is new since the last
//! report, and nothing is sent when nothing is new.

use crate::fallback::{self, Ev, Rec};
use crate::model::{Comp, ExpStatus, LedgerRow};
use crate::ops;
use crate::paths::Ws;
use crate::store;
use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;

pub const EVERY_H: i64 = 6;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AuditState {
    #[serde(default)]
    pub last: Option<DateTime<Utc>>,
    /// Ledger rows already judged (live or here).
    #[serde(default)]
    pub checked: BTreeSet<String>,
    /// Findings already reported (never notified twice).
    #[serde(default)]
    pub reported: BTreeSet<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub fallbacks: Vec<String>,
    pub starved: Vec<String>,
    pub pushes: Vec<String>,
}

impl Report {
    fn lines(&self) -> Vec<(String, String)> {
        let mut v = vec![];
        v.extend(self.fallbacks.iter().map(|f| (format!("fallback:{}", f.split(':').next().unwrap_or(f)), format!("Fallback: {f}"))));
        v.extend(self.starved.iter().map(|s| (format!("starved:{s}"), format!("Starved idea {s}: moved to the front of the queue"))));
        v.extend(self.pushes.iter().map(|p| (format!("push:{}", p.split(':').next().unwrap_or(p)), format!("Wrong settings in flight: {p}"))));
        v
    }
}

fn state_path(ws: &Ws) -> std::path::PathBuf {
    ws.root.join("selfaudit_state.json")
}

pub fn load_state(ws: &Ws) -> AuditState {
    store::load_json(&state_path(ws)).unwrap_or_default()
}

pub fn due(ws: &Ws, now: DateTime<Utc>) -> bool {
    load_state(ws).last.map(|t| now - t >= Duration::hours(EVERY_H)).unwrap_or(true)
}

/// Judge one past scored row from its card, lane and meta.
fn judge_row(ws: &Ws, comp: &Comp, row: &LedgerRow) -> Option<fallback::Verdict> {
    let meta = crate::step::load_meta(ws, &row.exp).ok()?;
    let card: Value = store::load_json(&ws.cards_dir().join(format!("{}.json", row.exp))).unwrap_or_default();
    let lane = crate::lanes::load(ws, &row.exp).ok();
    let source = lane.as_ref().and_then(|l| l.rerun_of().map(String::from).or_else(|| l.reseed_of().map(|(s, _)| s.to_string())));
    let ev = Ev {
        notebook: fallback::notebook_of(&meta),
        gpu_notebook: crate::nbinputs::needs_gpu(ws, &meta).is_some(),
        on_gpu: card["compute"]["accel"].as_str().map(|a| !a.is_empty() && a != "Cpu").unwrap_or(false),
        timeout_s: lane.as_ref().and_then(|l| l.full.as_ref().map(|p| p.timeout_s)),
        elapsed_s: card["compute"]["kernel_s"].as_f64().unwrap_or(0.0),
        max_timeout_s: crate::kernel::full_timeout_for(comp, Some(fallback::NOTEBOOK_LIMIT_H)),
        identical_to: None,
    };
    ev.notebook.as_ref()?;
    let ident = fallback::identical_to(ws, &row.exp, row.pred_hash.as_deref(), card["split_sha"].as_str(), source.as_deref());
    fallback::judge(&Ev { identical_to: ident, ..ev })
}

/// One pass. Returns the report (also appended to `selfaudit.jsonl`).
pub fn run(ws: &Ws, comp: &Comp, now: DateTime<Utc>) -> Result<Report> {
    let mut st = load_state(ws);
    let mut rep = Report::default();
    // Fallbacks: scored rows not judged yet.
    let rows: Vec<LedgerRow> = store::read_jsonl(&ws.ledger()).unwrap_or_default();
    let known = fallback::all(ws);
    let todo: Vec<&LedgerRow> = rows.iter().filter(|r| r.status == ExpStatus::Scored && !st.checked.contains(&r.exp)).collect();
    for r in todo {
        st.checked.insert(r.exp.clone());
        if known.contains_key(&r.exp) {
            continue;
        }
        if let Some(v) = judge_row(ws, comp, r) {
            let note = "self-audit: a past row, recorded (no re-label, no correction)".to_string();
            store::append_jsonl(&ws.root.join("fallbacks.jsonl"), &Rec { ts: now, exp: r.exp.clone(), notebook: v.notebook.clone(), cause: v.cause, identical_to: v.identical_to.clone(), evidence: v.evidence.clone(), correction: None, note })?;
            rep.fallbacks.push(format!("{}: {}", r.exp, v.evidence));
        }
    }
    // Starved ideas.
    rep.starved = crate::ideas::starved_ids(&crate::ideas::list(ws).unwrap_or_default(), now).into_iter().collect();
    // Full kernels in flight with settings their experiment contradicts.
    for l in crate::lanes::in_flight(ws).unwrap_or_default() {
        let Some(p) = l.full.as_ref() else { continue };
        let Ok(meta) = crate::step::load_meta(ws, &l.exp) else { continue };
        if p.accel == "Cpu" && !l.gpu_need.cpu_ok {
            if let Some(nb) = crate::nbinputs::needs_gpu(ws, &meta) {
                rep.pushes.push(format!("{}: reproduces the GPU notebook {nb} but runs on CPU", l.exp));
            }
        }
    }
    let new: Vec<(String, String)> = rep.lines().into_iter().filter(|(k, _)| !st.reported.contains(k)).collect();
    if !new.is_empty() {
        ops::notify(&format!("hk {}: self-audit", ws.slug), &new.iter().map(|(_, l)| format!("- {l}")).collect::<Vec<_>>().join("\n"));
        st.reported.extend(new.iter().map(|(k, _)| k.clone()));
    }
    st.last = Some(now);
    store::save_json(&state_path(ws), &st)?;
    store::append_jsonl(&ws.root.join("selfaudit.jsonl"), &json!({"ts": now, "report": rep, "new": new.len()}))?;
    ops::event(ws, "self_audit", json!({"fallbacks": rep.fallbacks.len(), "starved": rep.starved.len(), "pushes": rep.pushes.len(), "new": new.len()}))?;
    Ok(rep)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ExpMeta, PublicInput, SourceKind};

    #[test]
    fn a_past_fallback_is_found_once_and_reported_once() {
        let d = tempfile::tempdir().unwrap();
        let ws = Ws { slug: "sa".into(), root: d.path().to_path_buf() };
        std::fs::create_dir_all(ws.jobs_dir()).unwrap();
        std::fs::create_dir_all(ws.cards_dir()).unwrap();
        let comp = Comp::default();
        let nb = crate::corpus::CorpusEntry { kref: "bob/nb".into(), first_seen: Utc::now(), enable_gpu: Some(true), ..Default::default() };
        crate::corpus::save_index(&ws, &[nb]).unwrap();
        for (exp, h, reproduces) in [("e0004", "h1", false), ("e0007", "h1", true), ("e0009", "h9", false)] {
            let pi = if reproduces { vec![PublicInput { reference: "x/pool".into(), kind: SourceKind::Dataset, notebook: "bob/nb".into() }] } else { vec![] };
            std::fs::create_dir_all(ws.exp_dir(exp)).unwrap();
            crate::step::save_meta_pub(&ws, &ExpMeta { exp: exp.into(), public_inputs: pi, ..Default::default() }).unwrap();
            let mut r = crate::step::base_row_pub(&ExpMeta { exp: exp.into(), ..Default::default() }, ExpStatus::Scored, None);
            r.pred_hash = Some(h.into());
            store::append_jsonl(&ws.ledger(), &r).unwrap();
            store::save_json(&ws.cards_dir().join(format!("{exp}.json")), &json!({"split_sha": "s1", "compute": {"accel": "Cpu", "kernel_s": 900.0}})).unwrap();
        }
        let now = Utc::now();
        assert!(due(&ws, now));
        let rep = run(&ws, &comp, now).unwrap();
        assert_eq!(rep.fallbacks.len(), 1, "{rep:?}");
        assert!(rep.fallbacks[0].starts_with("e0007") && rep.fallbacks[0].contains("e0004"));
        assert!(fallback::all(&ws)["e0007"].identical_to.is_some());
        assert!(!due(&ws, now + Duration::hours(1)) && due(&ws, now + Duration::hours(EVERY_H)));
        // The next pass judges nothing twice and reports nothing new.
        let again = run(&ws, &comp, now + Duration::hours(EVERY_H)).unwrap();
        assert!(again.fallbacks.is_empty());
        let st = load_state(&ws);
        assert!(st.reported.contains("fallback:e0007") && st.checked.contains("e0009"));
        // Invalid past rows leave the family counts.
        assert!(crate::famkey::excluded(&ws).contains("e0007"));
    }
}
