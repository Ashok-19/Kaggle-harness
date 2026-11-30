//! Public frontier tracker for exact-objective competitions (docs/public-frontier.md).
//!
//! Every `PUBLIC_TRACK_HOURS` the daemon tick lists the competition's public notebooks
//! (metadata only), reads the score each title claims, and sends new notebook versions that may
//! beat us to one Kaggle ingest kernel. That kernel verifies every task under our hidden salts;
//! the claim only orders the work and is never banked. Attempts are rows in
//! `<ws>/public_track.jsonl`, keyed by (ref, lastRunTime): `collect_ingest` writes each
//! source's outcome, failed ones are retried, a new version is a new candidate.
//!
//! The tick never waits: no ingest is pushed while one is in flight, while it would take the
//! last verify lane, or while no Kaggle session is free (`try_push_salted`). Deferrals are
//! logged with their reason, and a run of them notifies.

use crate::model::{Comp, Direction};
use crate::store;
use crate::paths::Ws;
use anyhow::Result;
use chrono::{DateTime, Duration as CDuration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// Cadence of a full pass.
pub const PUBLIC_TRACK_HOURS: i64 = 3;
/// A deferred pass is tried again after this long.
pub const DEFER_RETRY_MIN: i64 = 10;
/// Sources per ingest kernel (each is verified on every task under every audit salt).
pub const MAX_BATCH: usize = 6;
/// Harness-side failures of one version are retried this many times in all ...
pub const MAX_ATTEMPTS: u32 = 3;
/// ... at least this far apart.
pub const RETRY_GAP_MIN: i64 = 60;
/// Claims within this relative distance below ours are still tried (a notebook worse overall
/// can beat us on one task), after every claim above ours.
pub const BELOW_BAND: f64 = 0.005;
/// Consecutive deferred passes before the user is notified.
pub const DEFER_NOTIFY: u32 = 6;
/// Ingest kernels in flight at once (each verifies a batch staged: duplicates once, the
/// smoke/full gate, then the 8 audit salts only for the best candidate per task).
pub const MAX_INGESTS: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// In an ingest kernel that hasn't been collected yet.
    Pending,
    /// At least one task was promoted from it.
    Banked,
    /// Verified (or already known), nothing promoted.
    NoGain,
    /// The kernel found no output of it.
    NoOutput,
    /// The licence gate refused it.
    Refused,
    /// Harness-side failure (push, kernel, collection): retried.
    Failed,
}

impl Outcome {
    pub fn terminal(self) -> bool {
        !matches!(self, Outcome::Pending | Outcome::Failed)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct TrackRow {
    pub ts: DateTime<Utc>,
    #[serde(rename = "ref")]
    pub kref: String,
    /// lastRunTime of the version (None if the listing had none).
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub claim: Option<f64>,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub kernel: Option<String>,
    pub outcome: Outcome,
    #[serde(default)]
    pub attempts: u32,
    #[serde(default)]
    pub note: Option<String>,
    /// The task this row is about (one ingest kernel per task); None = every task (older rows).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
}

pub fn path(ws: &Ws) -> std::path::PathBuf {
    ws.root.join("public_track.jsonl")
}

pub fn key(kref: &str, version: Option<&str>) -> String {
    format!("{kref}@{}", version.unwrap_or(""))
}

/// The key of a per-task row ("ref@version#task"); without a task, the plain key. Pure.
pub fn key_t(kref: &str, version: Option<&str>, task: Option<&str>) -> String {
    match task {
        Some(t) => format!("{}#{t}", key(kref, version)),
        None => key(kref, version),
    }
}

pub fn record(ws: &Ws, row: &TrackRow) -> Result<()> {
    store::append_jsonl(&path(ws), row)
}

/// Latest row per (ref, version).
pub fn latest(ws: &Ws) -> Result<BTreeMap<String, TrackRow>> {
    let rows: Vec<TrackRow> = if path(ws).exists() { store::read_jsonl(&path(ws))? } else { vec![] };
    Ok(latest_of(rows))
}

pub fn latest_of(rows: Vec<TrackRow>) -> BTreeMap<String, TrackRow> {
    let mut m = BTreeMap::new();
    for r in rows {
        m.insert(key_t(&r.kref, r.version.as_deref(), r.task.as_deref()), r);
    }
    m
}

/// Record an outcome for every source of an ingest kernel still pending in it (a kernel-level
/// failure or a timeout). Rows already settled by the collection are left alone.
pub fn settle_kernel(ws: &Ws, kernel: &str, outcome: Outcome, note: &str) -> Result<()> {
    for r in latest(ws)?.into_values().filter(|r| r.kernel.as_deref() == Some(kernel) && r.outcome == Outcome::Pending) {
        record(ws, &TrackRow { ts: Utc::now(), outcome, note: Some(store::tail(note, 300)), ..r })?;
    }
    Ok(())
}

/// The score a title claims, near our own (`ours`): numbers with at least two decimals (a comma
/// is a decimal point, and thousands separators like "60,566" fall outside the band), within
/// 0.8–1.5× of ours (inverted for `Min`); the best one in the metric's direction. Pure.
pub fn parse_claim(title: &str, ours: f64, dir: Direction) -> Option<f64> {
    if !ours.is_finite() || ours <= 0.0 {
        return None;
    }
    let (lo, hi) = match dir {
        Direction::Max => (ours * 0.8, ours * 1.5),
        Direction::Min => (ours / 1.5, ours / 0.8),
    };
    let b = title.as_bytes();
    let mut out: Vec<f64> = vec![];
    let mut i = 0;
    while i < b.len() {
        if b[i].is_ascii_digit() && (i == 0 || !(b[i - 1].is_ascii_digit() || b[i - 1] == b'.' || b[i - 1] == b',')) {
            let s = i;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
            if i + 2 < b.len() && (b[i] == b'.' || b[i] == b',') && b[i + 1].is_ascii_digit() && b[i + 2].is_ascii_digit() {
                let int = &title[s..i];
                let mut j = i + 1;
                while j < b.len() && b[j].is_ascii_digit() {
                    j += 1;
                }
                // "1.234.5" or "33.3.1" is not a number.
                let tail_ok = !(j < b.len() && (b[j] == b'.' || b[j] == b',') && j + 1 < b.len() && b[j + 1].is_ascii_digit());
                if tail_ok {
                    if let Ok(v) = format!("{int}.{}", &title[i + 1..j]).parse::<f64>() {
                        if v >= lo && v <= hi {
                            out.push(v);
                        }
                    }
                }
                i = j;
                continue;
            }
            continue;
        }
        i += 1;
    }
    match dir {
        Direction::Max => out.into_iter().reduce(f64::max),
        Direction::Min => out.into_iter().reduce(f64::min),
    }
}

/// A notebook version to ingest.
#[derive(Clone, Debug, PartialEq)]
pub struct Cand {
    pub kref: String,
    pub version: Option<String>,
    pub author: String,
    pub title: String,
    pub claim: f64,
    /// 0: claims to beat us; 1: just below (may still win a task).
    pub tier: u8,
    /// Attempts so far (a retry of a failed version has ≥ 1).
    pub attempts: u32,
    pub row: Value,
}

fn s(v: &Value, k: &str) -> String {
    v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string()
}

/// Pick what to ingest from the list rows. Pure over its inputs.
/// - a version already settled (banked, no gain, no output, refused) or pending is skipped;
/// - a failed one is retried after `RETRY_GAP_MIN`, up to `MAX_ATTEMPTS`;
/// - a ref with 2 no-gain versions needs a claim above its best earlier one;
/// - tier 0 (beats ours by more than `min_rel_gain`) first, then tier 1, each by claim, then
///   newest; one per author; at most `max`.
pub fn select(rows: &[Value], track: &BTreeMap<String, TrackRow>, ours: f64, dir: Direction, min_rel_gain: f64, now: DateTime<Utc>, max: usize, task: Option<&str>) -> Vec<Cand> {
    let better = |a: f64, b: f64| match dir {
        Direction::Max => a > b,
        Direction::Min => a < b,
    };
    let beat = match dir {
        Direction::Max => ours * (1.0 + min_rel_gain),
        Direction::Min => ours * (1.0 - min_rel_gain),
    };
    let floor = match dir {
        Direction::Max => ours * (1.0 - BELOW_BAND),
        Direction::Min => ours * (1.0 + BELOW_BAND),
    };
    let mut seen = std::collections::BTreeSet::new();
    let mut cands = vec![];
    for r in rows {
        let kref = s(r, "ref");
        if kref.is_empty() || !seen.insert(kref.clone()) {
            continue;
        }
        let Some(claim) = parse_claim(&s(r, "title"), ours, dir) else { continue };
        let tier = if better(claim, beat) {
            0
        } else if !better(floor, claim) {
            1
        } else {
            continue;
        };
        let version = Some(s(r, "lastRunTime")).filter(|v| !v.is_empty());
        // A row for this task, else an older all-task row (which covers every task).
        let prev = track.get(&key_t(&kref, version.as_deref(), task)).or_else(|| track.get(&key(&kref, version.as_deref())));
        let attempts = match prev {
            Some(p) if p.outcome.terminal() || p.outcome == Outcome::Pending => continue,
            Some(p) if p.attempts >= MAX_ATTEMPTS || now - p.ts < CDuration::minutes(RETRY_GAP_MIN) => continue,
            Some(p) => p.attempts,
            None => 0,
        };
        // Repeated empty claims: two no-gain versions need a higher claim than any before.
        let olds: Vec<&TrackRow> = track.values().filter(|t| t.kref == kref && t.outcome == Outcome::NoGain && (t.task.is_none() || t.task.as_deref() == task)).collect();
        if olds.len() >= 2 {
            let best_old = olds.iter().filter_map(|t| t.claim).fold(None, |a: Option<f64>, c| Some(a.map_or(c, |a| if better(c, a) { c } else { a })));
            if best_old.map(|b| !better(claim, b)).unwrap_or(false) {
                continue;
            }
        }
        cands.push(Cand { kref, version, author: s(r, "author"), title: s(r, "title"), claim, tier, attempts, row: r.clone() });
    }
    cands.sort_by(|a, b| {
        a.tier.cmp(&b.tier).then_with(|| {
            let c = b.claim.partial_cmp(&a.claim).unwrap_or(std::cmp::Ordering::Equal);
            let c = if dir == Direction::Min { c.reverse() } else { c };
            c.then_with(|| b.version.cmp(&a.version))
        })
    });
    let mut authors = std::collections::BTreeSet::new();
    cands.into_iter().filter(|c| c.author.is_empty() || authors.insert(c.author.clone())).take(max).collect()
}

/// The frontier line for the goal block, digest and app: best claim vs ours. Pure.
pub fn frontier_line(best: Option<&(f64, String)>, ours: f64, dir: Direction) -> Option<String> {
    let (c, r) = best?;
    let ahead = match dir {
        Direction::Max => *c > ours,
        Direction::Min => *c < ours,
    };
    Some(format!("Public best claim {c} ({r}) vs ours {ours:.5}{}", if ahead { "" } else { " (we're at or ahead of every claim)" }))
}

/// Why a pass can't push now (None = it can). `pending_ingest`: an ingest kernel in flight;
/// `busy`/`lanes`: verify-lane use; `builds`: builds in flight. Pure.
pub fn gate(ingests: usize, ours: usize, lanes: usize, free_sessions: usize) -> Option<String> {
    if ingests >= MAX_INGESTS {
        return Some(format!("{ingests} ingest kernel(s) already in flight (max {MAX_INGESTS})"));
    }
    // Our own verifies come first: an ingest takes a session only while one more stays free,
    // and never the last verify lane our experiments need.
    if free_sessions < 2 {
        return Some(format!("only {free_sessions} free Kaggle CPU session(s); one stays for our own kernels"));
    }
    if ours >= lanes {
        return Some(format!("our verify lanes are full ({ours} of {lanes})"));
    }
    None
}

/// Write back only the tracker's own fields: the pass holds its copy across minutes of Kaggle
/// calls, and the probe or the ingest collector may write other fields meanwhile (audit #3).
fn save_public(ws: &Ws, st: &crate::objective::ObjState) -> Result<()> {
    crate::objective::update_state(ws, |cur| {
        cur.public_next = st.public_next;
        cur.public_defers = st.public_defers;
        cur.public_best = st.public_best.clone();
    })
}

/// One tracker pass (called from the daemon tick of an exact-objective workspace).
pub async fn pass(ws: &Ws, comp: &Comp, kg: &crate::kjobs::Kaggle) -> Result<()> {
    let now = Utc::now();
    let mut st = crate::objective::load_state(ws)?;
    if st.public_next.map(|t| now < t).unwrap_or(false) {
        return Ok(());
    }
    if crate::daemon::final_deadline(comp).map(|d| now > d).unwrap_or(false) {
        return Ok(());
    }
    let o = crate::objective::cfg(comp)?;
    let (ours, _) = crate::objective::overall(ws, comp)?;
    let mut rows: Vec<Value> = vec![];
    for sort in ["dateRun", "scoreDescending", "voteCount"] {
        match kg.kernels_list_json(&comp.competition, sort, 100).await {
            Ok(v) => rows.extend(v),
            Err(e) => println!("public tracker: list {sort}: {e:#}"),
        }
    }
    if rows.is_empty() {
        st.public_next = Some(now + CDuration::minutes(DEFER_RETRY_MIN * 3));
        save_public(ws, &st)?;
        return Ok(());
    }
    // Telemetry first: it runs under an ideas-only policy too.
    let best = rows
        .iter()
        .filter_map(|r| parse_claim(&s(r, "title"), ours, comp.direction).map(|c| (c, s(r, "ref"))))
        .reduce(|a, b| if (comp.direction == Direction::Max && b.0 > a.0) || (comp.direction == Direction::Min && b.0 < a.0) { b } else { a });
    st.public_best = best.clone();
    let track = latest(ws)?;
    // One ingest kernel per task (all candidate notebooks for that task): the quick tasks bank
    // while a slow one still verifies, and the tasks run side by side.
    let per_task: Vec<(String, Vec<Cand>)> = o.tasks.iter().map(|t| (t.clone(), select(&rows, &track, ours, comp.direction, o.min_rel_gain, now, MAX_BATCH, Some(t)))).filter(|(_, c)| !c.is_empty()).collect();
    let n_cands: usize = per_task.iter().map(|(_, c)| c.len()).sum();
    let mut ev = json!({"best_claim": best.as_ref().map(|b| b.0), "best_ref": best.as_ref().map(|b| b.1.clone()), "ours": ours,
        "candidates": per_task.iter().map(|(t, c)| json!({"task": t, "refs": c.iter().map(|c| json!({"ref": c.kref, "claim": c.claim, "tier": c.tier, "attempt": c.attempts + 1})).collect::<Vec<_>>()})).collect::<Vec<_>>()});
    let mut deferred: Option<String> = None;
    let mut pushed: Vec<String> = vec![];
    let mut refused: Vec<String> = vec![];
    if crate::provenance::ideas_only(comp) {
        ev["skipped"] = json!("ideas-only policy: public artifacts are never ingested");
    } else {
        for (task, cands) in &per_task {
            let pend = crate::step::pending_latest(ws)?;
            let ingests = pend.iter().filter(|p| p.mode == "ingest" && p.status == crate::model::PendingStatus::Pending).count();
            let ours = pend.iter().filter(|p| p.mode == "verify" && p.status == crate::model::PendingStatus::Pending).count();
            let (_, cpu_used) = kg.gov().in_use();
            let free = kg.gov().effective_cap(crate::sessions::Kind::Cpu, now).saturating_sub(cpu_used);
            if let Some(why) = gate(ingests, ours, o.verify_lanes.max(1) as usize, free) {
                deferred = Some(why);
                break;
            }
            let rep = crate::objective::ingest_candidates(ws, comp, kg, cands, Some(task)).await?;
            refused.extend(rep.refused);
            match rep.kaggle_verify {
                Some(k) => pushed.push(k),
                None if rep.notes.iter().any(|n| n.starts_with("deferred")) => {
                    deferred = Some("no free Kaggle CPU session".into());
                    break;
                }
                None => {}
            }
        }
        ev["refused"] = json!(refused);
    }
    let cands_len = n_cands;
    ev["pushed"] = json!(pushed);
    let pushed: Option<String> = (!pushed.is_empty()).then(|| pushed.join(", "));
    ev["deferred"] = json!(deferred);
    crate::ops::event(ws, "public_frontier", ev)?;
    match &deferred {
        Some(why) => {
            st.public_defers += 1;
            st.public_next = Some(now + CDuration::minutes(DEFER_RETRY_MIN));
            println!("public tracker: deferred ({why}); {cands_len} candidate(s)");
            if st.public_defers == DEFER_NOTIFY {
                crate::ops::notify(&format!("hk {}: public frontier ingest keeps waiting", ws.slug), &format!("{} pass(es) in a row deferred: {why}", st.public_defers));
            }
        }
        None => {
            st.public_defers = 0;
            st.public_next = Some(now + CDuration::hours(PUBLIC_TRACK_HOURS));
            if let Some(k) = &pushed {
                println!("public tracker: {cands_len} candidate(s) in {k}");
            }
        }
    }
    save_public(ws, &st)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claims_parse_near_our_score() {
        let d = Direction::Max;
        assert_eq!(parse_claim("QCC 33.328 | 36-qubit invsqrt at 60,566", 33.29, d), Some(33.328));
        assert_eq!(parse_claim("Google Quantum AI VQCC 33.31441 SOTA Apex", 33.29, d), Some(33.31441));
        assert_eq!(parse_claim("33.31 LB | Which Circuits Survive Private Salt?", 33.29, d), Some(33.31));
        assert_eq!(parse_claim("QCC | Best-per-task merge | LB 33,31051", 33.29, d), Some(33.31051), "comma decimal");
        assert_eq!(parse_claim("v35 assemble 33.29024 then 33.30 later", 33.29, d), Some(33.30), "best of several");
        assert_eq!(parse_claim("EDA of the dataset", 33.29, d), None);
        assert_eq!(parse_claim("score 3.5 vs 333.25", 33.29, d), None, "out of band or one decimal");
        assert_eq!(parse_claim("version 33.3.1", 33.29, d), None, "a version, not a score");
        assert_eq!(parse_claim("rmse 0.123 down from 0.130", 0.125, Direction::Min), Some(0.123));
    }

    fn row(r: &str, author: &str, title: &str, ver: &str) -> Value {
        json!({"ref": r, "author": author, "title": title, "lastRunTime": ver})
    }

    fn tr(r: &str, ver: &str, outcome: Outcome, attempts: u32, ts: DateTime<Utc>, claim: f64) -> TrackRow {
        TrackRow { ts, kref: r.into(), version: Some(ver.into()), claim: Some(claim), label: None, kernel: None, outcome, attempts, note: None, task: None }
    }

    #[test]
    fn selection_orders_dedupes_and_retries() {
        let now = Utc::now();
        let rows = vec![
            row("a/x", "a", "QCC 33.328", "v2"),
            row("b/y", "b", "VQCC 33.31441", "v1"),
            row("b/z", "b", "fork 33.31441", "v1"), // same author: one per pass
            row("c/w", "c", "repro 33.29012", "v1"), // tier 1: just below ours
            row("d/old", "d", "33.00", "v1"),       // below the band
            row("e/done", "e", "33.40", "v1"),      // already settled
            row("f/fail", "f", "33.35", "v1"),      // failed recently: wait
            row("g/fail", "g", "33.34", "v1"),      // failed an hour+ ago: retry
            row("h/max", "h", "33.36", "v1"),       // failed 3 times: give up
            row("a/x", "a", "QCC 33.328", "v2"),    // listed twice (two sorts)
        ];
        let track = latest_of(vec![
            tr("e/done", "v1", Outcome::NoGain, 1, now, 33.40),
            tr("f/fail", "v1", Outcome::Failed, 1, now - CDuration::minutes(10), 33.35),
            tr("g/fail", "v1", Outcome::Failed, 1, now - CDuration::minutes(90), 33.34),
            tr("h/max", "v1", Outcome::Failed, 3, now - CDuration::hours(5), 33.36),
        ]);
        let c = select(&rows, &track, 33.29013, Direction::Max, 0.0001, now, 6, None);
        let refs: Vec<&str> = c.iter().map(|c| c.kref.as_str()).collect();
        assert_eq!(refs, ["g/fail", "a/x", "b/y", "c/w"]);
        assert_eq!(c[0].attempts, 1);
        assert_eq!(c[3].tier, 1);
        assert_eq!(select(&rows, &track, 33.29013, Direction::Max, 0.0001, now, 2, None).len(), 2);
        // A new version of a settled ref is a new candidate.
        let rows2 = vec![row("e/done", "e", "33.40", "v2")];
        assert_eq!(select(&rows2, &track, 33.29013, Direction::Max, 0.0001, now, 6, None).len(), 1);
    }

    #[test]
    fn repeated_empty_claims_need_a_higher_claim() {
        let now = Utc::now();
        let track = latest_of(vec![tr("t/r", "v1", Outcome::NoGain, 1, now, 33.5), tr("t/r", "v2", Outcome::NoGain, 1, now, 33.6)]);
        assert!(select(&[row("t/r", "t", "33.55", "v3")], &track, 33.29, Direction::Max, 0.0001, now, 6, None).is_empty());
        assert_eq!(select(&[row("t/r", "t", "33.70", "v3")], &track, 33.29, Direction::Max, 0.0001, now, 6, None).len(), 1);
    }

    #[test]
    fn gate_leaves_our_verifies_a_lane() {
        assert!(gate(3, 0, 2, 4).unwrap().contains("in flight"));
        assert_eq!(gate(2, 0, 2, 2), None, "a third ingest (one per task) beside two");
        assert!(gate(0, 0, 2, 1).unwrap().contains("one stays"), "the last free session stays ours");
        assert!(gate(0, 2, 2, 3).unwrap().contains("verify lanes are full"));
        assert_eq!(gate(0, 1, 2, 2), None);
    }

    #[test]
    fn frontier_line_says_where_we_stand() {
        assert_eq!(frontier_line(Some(&(33.328, "a/x".into())), 33.29013, Direction::Max).unwrap(), "Public best claim 33.328 (a/x) vs ours 33.29013");
        assert!(frontier_line(Some(&(33.2, "a/x".into())), 33.29013, Direction::Max).unwrap().contains("ahead"));
        assert_eq!(frontier_line(None, 33.29, Direction::Max), None);
    }
}
