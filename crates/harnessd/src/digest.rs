//! Daily digest: one compact Slack-mrkdwn message per competition, built from the workspace
//! files for the last 24 hours. State of "already sent today" lives in `<ws>/digest_state.json`.

use crate::context;
use crate::ideas;
use crate::model::*;
use crate::ops;
use crate::paths::Ws;
use crate::store;
use anyhow::Result;
use chrono::{DateTime, Duration, Local, NaiveDateTime, NaiveTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Default, Serialize, Deserialize)]
struct DigestState {
    last_sent: Option<DateTime<Utc>>,
}

fn state_path(ws: &Ws) -> std::path::PathBuf {
    ws.root.join("digest_state.json")
}

/// Is the digest due? Once per local day, at or after the configured time (default 08:30).
pub fn due(ws: &Ws, now_local: DateTime<Local>) -> bool {
    due_with(ws, now_local.naive_local(), crate::notify::digest_time(), |u| u.with_timezone(&Local).naive_local())
}

fn due_with(ws: &Ws, now: NaiveDateTime, at: NaiveTime, to_local: impl Fn(DateTime<Utc>) -> NaiveDateTime) -> bool {
    if now.time() < at {
        return false;
    }
    let st: DigestState = store::load_json(&state_path(ws)).unwrap_or_default();
    match st.last_sent {
        Some(t) => to_local(t).date() < now.date(),
        None => true,
    }
}

pub fn mark_sent(ws: &Ws) -> Result<()> {
    store::save_json(&state_path(ws), &DigestState { last_sent: Some(Utc::now()) })
}

fn tok(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1e6)
    } else if n >= 1000 {
        format!("{:.0}k", n as f64 / 1e3)
    } else {
        n.to_string()
    }
}

fn hours(secs: f64) -> String {
    format!("{:.1}h", secs / 3600.0)
}

fn usage_from_value(v: &Value) -> Usage {
    let g = |k: &str| v.get(k).and_then(|x| x.as_u64()).unwrap_or(0);
    Usage {
        input_tokens: g("input_tokens"),
        output_tokens: g("output_tokens"),
        cache_read_tokens: g("cache_read_tokens"),
        cache_creation_tokens: g("cache_creation_tokens"),
        cost_usd: v.get("cost_usd").and_then(|x| x.as_f64()).unwrap_or(0.0),
        turns: g("turns") as u32,
    }
}

fn usage_line(role: &str, u: &Usage, runs: usize) -> Option<String> {
    if runs == 0 {
        return None;
    }
    Some(format!(
        "{role} x{runs}: in {} (+{} cached) out {} ~${:.2}",
        tok(u.input_tokens + u.cache_creation_tokens),
        tok(u.cache_read_tokens),
        tok(u.output_tokens),
        u.cost_usd
    ))
}

fn fmt_score(x: f64) -> String {
    format!("{x:.5}")
}

/// The digest for the 24 hours before now.
pub fn build(ws: &Ws) -> Result<String> {
    build_at(ws, Utc::now())
}

pub fn build_at(ws: &Ws, now: DateTime<Utc>) -> Result<String> {
    let since = now - Duration::hours(24);
    let inwin = |t: DateTime<Utc>| t > since && t <= now;
    let comp = ops::load_comp(ws)?;
    let st = context::load_state(ws)?;
    let ledger: Vec<LedgerRow> = store::read_jsonl(&ws.ledger())?;
    let events: Vec<Event> = store::read_jsonl(&ws.events())?;
    let jobs: Vec<JobRecord> = store::read_jsonl(&ws.jobs())?;
    let idea_list = ideas::list(ws)?;
    let rows: Vec<&LedgerRow> = ledger.iter().filter(|r| inwin(r.ts)).collect();
    let evs: Vec<&Event> = events.iter().filter(|e| inwin(e.ts)).collect();
    let n_ev = |k: &str| evs.iter().filter(|e| e.kind == k).count();

    let mut l: Vec<String> = vec![];
    l.push(format!(
        "*hk digest: {}* ({}, {} {}) to {}",
        ws.slug,
        comp.competition,
        comp.metric,
        if comp.direction == Direction::Max { "higher is better" } else { "lower is better" },
        now.with_timezone(&Local).format("%a %H:%M")
    ));

    // Champion and gap to the frontier.
    let champ = match &st.champion {
        Some(c) => {
            let lb = c.lb.map(|x| format!(", LB {}", fmt_score(x))).unwrap_or_else(|| ", no LB probe yet".into());
            format!("champion *{}* holdout {}{lb}", c.exp, fmt_score(c.holdout))
        }
        None => "no champion yet".into(),
    };
    let mut fr = vec![];
    if let Some(x) = st.frontier.top3_lb {
        fr.push(format!("top-3 LB {}", fmt_score(x)));
    }
    if let Some(x) = st.frontier.best_public {
        fr.push(format!("best public {}", fmt_score(x)));
    }
    let gap = match (&st.champion, st.frontier.top3_lb) {
        (Some(c), Some(f)) => match c.lb {
            Some(lb) => format!(", gap to top-3 {:+.5} ({})", comp.direction.gain(f, lb), if comp.direction.better(f, lb) { "behind" } else { "ahead" }),
            None => format!(", holdout vs top-3 LB {:+.5} (not comparable until probed)", comp.direction.gain(f, c.holdout)),
        },
        _ => String::new(),
    };
    l.push(format!("{champ}{}{gap}", if fr.is_empty() { String::new() } else { format!(" | {}", fr.join(", ")) }));
    l.push(format!("phase {}{}", st.phase, if st.paused { " | *PAUSED*" } else { "" }));

    // Experiments.
    let scored = rows.iter().filter(|r| r.status == ExpStatus::Scored).count();
    let mut failed: BTreeMap<String, usize> = BTreeMap::new();
    for r in rows.iter().filter(|r| r.status != ExpStatus::Scored) {
        *failed.entry(format!("{:?}", r.status)).or_default() += 1;
    }
    let failed_n: usize = failed.values().sum();
    let best = rows
        .iter()
        .filter(|r| r.status == ExpStatus::Scored)
        .filter_map(|r| r.holdout.map(|h| (r.exp.as_str(), h)))
        .fold(None::<(&str, f64)>, |b, (e, h)| match b {
            Some((_, bh)) if !comp.direction.better(h, bh) => b,
            _ => Some((e, h)),
        });
    l.push(format!(
        "experiments {}: {} scored, {} failed{}{}",
        rows.len(),
        scored,
        failed_n,
        if failed.is_empty() { String::new() } else { format!(" ({})", failed.iter().map(|(k, v)| format!("{k} {v}")).collect::<Vec<_>>().join(", ")) },
        best.map(|(e, h)| format!(" | best {e} {}", fmt_score(h))).unwrap_or_default()
    ));
    let promoted: Vec<&str> = rows.iter().filter(|r| r.champion).map(|r| r.exp.as_str()).collect();
    let revoked = n_ev("champion_revoked");
    l.push(format!(
        "promotions {}{}{}",
        promoted.len(),
        if promoted.is_empty() { String::new() } else { format!(" ({})", promoted.join(", ")) },
        if revoked > 0 { format!(", {revoked} revoked by audit") } else { String::new() }
    ));
    let probes: Vec<String> = evs
        .iter()
        .filter(|e| e.kind == "lb_score")
        .map(|e| format!("{} {}", e.data["exp"].as_str().unwrap_or("?"), e.data["lb"].as_f64().map(fmt_score).unwrap_or_else(|| "?".into())))
        .collect();
    let spot_fail = n_ev("spot_check_failed");
    l.push(format!(
        "LB probes {}{}{}",
        probes.len(),
        if probes.is_empty() { String::new() } else { format!(" ({})", probes.join(", ")) },
        if spot_fail > 0 { format!(" | spot-check failures {spot_fail}") } else { String::new() }
    ));

    // Ideas.
    let added: Vec<&Idea> = idea_list.iter().filter(|i| inwin(i.ts)).collect();
    let mut by_src: BTreeMap<String, usize> = BTreeMap::new();
    for i in &added {
        *by_src.entry(format!("{:?}", i.source).to_lowercase()).or_default() += 1;
    }
    let ran = n_ev("step_start");
    let refused = idea_list.iter().filter(|i| i.status == IdeaStatus::Rejected && inwin(i.ts)).count();
    let queued = idea_list.iter().filter(|i| i.status == IdeaStatus::Queued).count();
    l.push(format!(
        "ideas: +{} added{}, {} run, {} rejected, {} queued",
        added.len(),
        if by_src.is_empty() { String::new() } else { format!(" ({})", by_src.iter().map(|(k, v)| format!("{k} {v}")).collect::<Vec<_>>().join(", ")) },
        ran,
        refused,
        queued
    ));
    let overdue = ideas::overdue_user_ideas(ws, now)?;
    if !overdue.is_empty() {
        let list: Vec<String> = overdue.iter().take(3).map(|i| format!("{} \"{}\"", i.id, i.draft.text.chars().take(50).collect::<String>())).collect();
        l.push(format!(":warning: *{} overdue user idea(s)*: {}", overdue.len(), list.join("; ")));
    }
    let open_gates = ops::gates(ws)?.values().filter(|g| g.status == GateStatus::Open).count();
    if open_gates > 0 {
        l.push(format!(":raised_hand: {open_gates} open gate(s): `hk gate-list {}`", ws.slug));
    }

    // Idle and governor.
    let idle = n_ev("idle");
    let gov: Vec<f64> = evs.iter().filter(|e| e.kind == "governor_pause").map(|e| e.data["seconds"].as_f64().unwrap_or(0.0)).collect();
    // Each idle tick sleeps about 10 minutes.
    l.push(format!(
        "idle {} events (~{}) | governor pauses {} (~{}) | step errors {}",
        idle,
        hours(idle as f64 * 600.0),
        gov.len(),
        hours(gov.iter().sum()),
        n_ev("step_error") + n_ev("tick_error")
    ));

    // Claude usage by role.
    let mut exp_u = Usage::default();
    for r in &rows {
        exp_u.add(&r.usage);
    }
    let mut role_u: BTreeMap<String, (Usage, usize)> = BTreeMap::new();
    for e in &evs {
        let Some(role) = e.kind.strip_suffix("_done").filter(|r| *r != "step" && *r != "split") else { continue };
        if let Some(u) = e.data.get("usage").filter(|u| u.is_object()) {
            let ent = role_u.entry(role.to_string()).or_default();
            ent.0.add(&usage_from_value(u));
            ent.1 += 1;
        }
    }
    let mut total = exp_u.cost_usd;
    let mut ul = vec![];
    ul.extend(usage_line("experimenter", &exp_u, rows.len()));
    for (role, (u, n)) in &role_u {
        total += u.cost_usd;
        ul.extend(usage_line(role, u, *n));
    }
    if ul.is_empty() {
        l.push("claude: no runs".into());
    } else {
        l.push(format!("claude (est. cost if metered ${total:.2}):"));
        for x in ul {
            l.push(format!("  {x}"));
        }
    }
    if let Some(rl) = &st.last_rate {
        let f = |x: Option<f64>| x.map(|v| format!("{:.0}%", v * 100.0)).unwrap_or_else(|| "?".into());
        l.push(format!("claude window: 5h {} | 7d {}", f(rl.five_hour), f(rl.seven_day)));
    }

    // Kaggle jobs.
    let js: Vec<&JobRecord> = jobs.iter().filter(|j| inwin(j.ts)).collect();
    let el: f64 = js.iter().filter_map(|j| j.elapsed_s).sum();
    let jf = js.iter().filter(|j| !matches!(j.status.as_str(), "complete" | "COMPLETE" | "ok" | "done")).count();
    l.push(format!("kaggle jobs {} ({} not complete), {} elapsed", js.len(), jf, hours(el)));

    Ok(l.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ledger_row(exp: &str, ts: DateTime<Utc>, status: ExpStatus, holdout: Option<f64>, champion: bool) -> LedgerRow {
        LedgerRow {
            exp: exp.into(),
            ts,
            idea: "an idea".into(),
            parent: None,
            status,
            holdout,
            pred_hash: None,
            runtime_s: Some(10.0),
            kernel_ref: None,
            failure: None,
            notes: String::new(),
            usage: Usage { input_tokens: 1000, output_tokens: 2000, cache_read_tokens: 50_000, cache_creation_tokens: 4000, cost_usd: 0.5, turns: 5 },
            debug_rounds: 0,
            spot_check: None,
            banked: false,
            champion,
            kit_sha: None,
            family: None,
        }
    }

    fn ev(ts: DateTime<Utc>, kind: &str, data: Value) -> Event {
        Event { ts, kind: kind.into(), data }
    }

    /// Env-free: the workspace is a temp dir.
    fn synth(now: DateTime<Utc>) -> (tempfile::TempDir, Ws) {
        let tmp = tempfile::tempdir().unwrap();
        let ws = Ws { slug: "titanic".into(), root: tmp.path().to_path_buf() };
        let comp: Comp = serde_json::from_value(json!({
            "slug": "titanic", "competition": "titanic", "metric": "accuracy", "direction": "max",
            "scorer": "holdout", "task": "binary", "id_col": "PassengerId", "target_cols": ["Survived"],
            "train_file": "train.csv", "test_file": "test.csv", "sample_submission": "gender_submission.csv",
            "holdout_frac": 0.2, "n_folds": 5, "seed": 1, "smoke_rows": 100, "daily_submission_cap": 10,
            "target": "top 10%", "deadline": null, "out_of_scope": [], "approved": true
        }))
        .unwrap();
        store::save_json(&ws.comp_json(), &comp).unwrap();
        let state = State {
            phase: "explore".into(),
            champion: Some(Champion { exp: "e0004".into(), holdout: 0.8421, lb: Some(0.7799) }),
            frontier: Frontier { top3_lb: Some(0.8100), best_public: Some(0.8000), updated: None },
            last_rate: Some(RateLimit { status: "allowed".into(), five_hour: Some(0.47), seven_day: Some(0.49), resets_at: None, seven_day_resets_at: None }),
            ..Default::default()
        };
        store::save_json(&ws.state_json(), &state).unwrap();
        let h = |n: i64| now - Duration::hours(n);
        for r in [
            ledger_row("e0001", h(30), ExpStatus::Scored, Some(0.80), true), // outside the window
            ledger_row("e0003", h(10), ExpStatus::Scored, Some(0.83), false),
            ledger_row("e0004", h(5), ExpStatus::Scored, Some(0.8421), true),
            ledger_row("e0005", h(2), ExpStatus::RunFailed, None, false),
            ledger_row("e0006", h(1), ExpStatus::LintFailed, None, false),
        ] {
            store::append_jsonl(&ws.ledger(), &r).unwrap();
        }
        let evs = [
            ev(h(40), "idle", json!({})),
            ev(h(9), "idle", json!({"why": "queue empty"})),
            ev(h(8), "idle", json!({"why": "queue empty"})),
            ev(h(7), "governor_pause", json!({"seconds": 5400, "why": "x"})),
            ev(h(6), "step_start", json!({"exp": "e0003"})),
            ev(h(5), "step_start", json!({"exp": "e0004"})),
            ev(h(4), "lb_score", json!({"exp": "e0004", "holdout": 0.8421, "lb": 0.7799})),
            ev(h(3), "champion_revoked", json!({"exp": "e0002"})),
            ev(h(3), "strategist_done", json!({"proposed": 3, "usage": {"input_tokens": 10, "output_tokens": 9000, "cache_read_tokens": 200000, "cache_creation_tokens": 30000, "cost_usd": 1.25, "turns": 9}})),
            ev(h(2), "audit_done", json!({"exp": "e0004", "usage": {"input_tokens": 5, "output_tokens": 500, "cost_usd": 0.1}})),
            ev(h(1), "step_done", json!({"exp": "e0006", "usage": {"output_tokens": 99999}})),
        ];
        for e in &evs {
            store::append_jsonl(&ws.events(), e).unwrap();
        }
        let mk_idea = |id: &str, ts, source, status, text: &str, deadline| Idea {
            id: id.into(),
            ts,
            source,
            draft: IdeaDraft { text: text.into(), ..Default::default() },
            status,
            deadline,
            exp: None,
            reason: None,
        };
        for i in [
            mk_idea("i0001", h(50), IdeaSource::Strategist, IdeaStatus::Done, "old", None),
            mk_idea("i0002", h(12), IdeaSource::User, IdeaStatus::Queued, "stack with catboost please", Some(h(1))),
            mk_idea("i0003", h(6), IdeaSource::Strategist, IdeaStatus::Rejected, "dup", None),
            mk_idea("i0004", h(5), IdeaSource::Worker, IdeaStatus::Queued, "fresh", None),
        ] {
            store::append_jsonl(&ideas::ideas_path(&ws), &i).unwrap();
        }
        let job = |ts, status: &str, el| JobRecord { ts, exp: Some("e0004".into()), kind: "run".into(), kernel_ref: "u/k".into(), status: status.into(), elapsed_s: Some(el), accel: "gpu".into() };
        for j in [job(h(60), "complete", 100.0), job(h(5), "complete", 1800.0), job(h(2), "error", 1800.0)] {
            store::append_jsonl(&ws.jobs(), &j).unwrap();
        }
        ops::open_gate(&ws, "submit", "LB probe e0004", json!({})).unwrap();
        (tmp, ws)
    }

    #[test]
    fn digest_on_a_synthetic_workspace() {
        let now = Utc::now();
        let (_t, ws) = synth(now);
        let d = build_at(&ws, now).unwrap();
        println!("{d}");
        assert!(d.lines().count() <= 25, "{} lines", d.lines().count());
        assert!(d.contains("*hk digest: titanic*"));
        assert!(d.contains("champion *e0004* holdout 0.84210, LB 0.77990"));
        assert!(d.contains("top-3 LB 0.81000") && d.contains("best public 0.80000"));
        assert!(d.contains("gap to top-3 +0.03010 (behind)"), "{d}");
        assert!(d.contains("experiments 4: 2 scored, 2 failed (LintFailed 1, RunFailed 1) | best e0004 0.84210"), "{d}");
        assert!(d.contains("promotions 1 (e0004), 1 revoked by audit"), "{d}");
        assert!(d.contains("LB probes 1 (e0004 0.77990)"));
        assert!(d.contains("ideas: +3 added (strategist 1, user 1, worker 1), 2 run, 1 rejected, 2 queued"), "{d}");
        assert!(d.contains("1 overdue user idea(s)") && d.contains("stack with catboost"));
        assert!(d.contains("1 open gate"));
        assert!(d.contains("idle 2 events (~0.3h)") && d.contains("governor pauses 1 (~1.5h)"), "{d}");
        // Usage: experimenter rows (4 x 0.5) + strategist 1.25 + audit 0.1; step_done is not a role.
        assert!(d.contains("est. cost if metered $3.35"), "{d}");
        assert!(d.contains("experimenter x4") && d.contains("strategist x1") && d.contains("audit x1"));
        assert!(!d.contains("99999") && !d.contains("100k"));
        assert!(d.contains("claude window: 5h 47% | 7d 49%"));
        assert!(d.contains("kaggle jobs 2 (1 not complete), 1.0h elapsed"), "{d}");
    }

    #[test]
    fn digest_on_an_empty_workspace_does_not_fail() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = Ws { slug: "empty".into(), root: tmp.path().to_path_buf() };
        let (_t, ws0) = synth(Utc::now());
        std::fs::copy(ws0.comp_json(), ws.comp_json()).unwrap();
        let d = build_at(&ws, Utc::now()).unwrap();
        assert!(d.contains("no champion yet") && d.contains("experiments 0") && d.contains("claude: no runs"), "{d}");
    }

    #[test]
    fn due_once_per_local_day_after_the_time() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = Ws { slug: "x".into(), root: tmp.path().to_path_buf() };
        let at = NaiveTime::from_hms_opt(8, 30, 0).unwrap();
        let day = |d: u32, h: u32, m: u32| chrono::NaiveDate::from_ymd_opt(2026, 11, d).unwrap().and_hms_opt(h, m, 0).unwrap();
        let id = |u: DateTime<Utc>| u.naive_utc(); // treat local as UTC in the test
        assert!(!due_with(&ws, day(10, 8, 29), at, id), "before the time");
        assert!(due_with(&ws, day(10, 8, 30), at, id), "never sent");
        store::save_json(&state_path(&ws), &DigestState { last_sent: Some(day(10, 8, 31).and_utc()) }).unwrap();
        assert!(!due_with(&ws, day(10, 23, 0), at, id), "already sent today");
        assert!(!due_with(&ws, day(11, 7, 0), at, id), "next day, too early");
        assert!(due_with(&ws, day(11, 8, 30), at, id), "next day");
        mark_sent(&ws).unwrap();
        let st: DigestState = store::load_json(&state_path(&ws)).unwrap();
        assert!(st.last_sent.unwrap() > day(10, 8, 31).and_utc());
    }
}
