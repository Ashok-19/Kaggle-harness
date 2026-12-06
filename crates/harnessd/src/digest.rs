//! Daily digest: one compact Slack-mrkdwn message per competition, built from the workspace
//! files for the last 24 hours. State of "already sent today" lives in `<ws>/digest_state.json`.

use crate::context;
use crate::ideas;
use crate::model::*;
use crate::ops;
use crate::paths::Ws;
use crate::slackfmt::{self, Button, Level, Msg};
use crate::store;
use crate::usage;
use anyhow::Result;
use chrono::{DateTime, Duration, Local, NaiveDateTime, NaiveTime, Utc};
use serde::{Deserialize, Serialize};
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

/// " (2d old)" for gates open a day or more, else "". Pure.
pub fn gate_age(d: Duration) -> String {
    if d >= Duration::hours(24) {
        format!(" ({}d old)", d.num_days())
    } else {
        String::new()
    }
}

pub fn mark_sent(ws: &Ws) -> Result<()> {
    store::save_json(&state_path(ws), &DigestState { last_sent: Some(Utc::now()) })
}

/// The digest for the 24 hours before now, as text (`hk digest`).
pub fn build(ws: &Ws) -> Result<String> {
    build_at(ws, Utc::now())
}

pub fn build_at(ws: &Ws, now: DateTime<Utc>) -> Result<String> {
    let m = build_msg(ws, now)?;
    let mut l = vec![slackfmt::headline(&m, "")];
    l.extend(m.lines.iter().cloned());
    l.extend(m.context.iter().cloned());
    Ok(l.join("\n"))
}

/// Four lines (docs/slack.md, "Digest"):
/// 1. champion, LB, gap; 2. runs, promotions, failures with causes; 3. what needs you, with
/// buttons; 4. Claude usage against pace, and GPU hours.
pub fn build_msg(ws: &Ws, now: DateTime<Utc>) -> Result<Msg> {
    let since = now - Duration::hours(24);
    let inwin = |t: DateTime<Utc>| t > since && t <= now;
    let comp = ops::load_comp(ws)?;
    let st = context::load_state(ws)?;
    let c = slackfmt::Ctx::load(ws);
    let ledger: Vec<LedgerRow> = store::read_jsonl(&ws.ledger())?;
    let events: Vec<Event> = crate::events::read_since(ws, since);
    let jobs: Vec<JobRecord> = store::read_jsonl(&ws.jobs())?;
    let rows: Vec<&LedgerRow> = ledger.iter().filter(|r| inwin(r.ts)).collect();
    let evs: Vec<&Event> = events.iter().filter(|e| inwin(e.ts)).collect();
    let n_ev = |k: &str| evs.iter().filter(|e| e.kind == k).count();

    // 1. Headline.
    let head = match &st.champion {
        Some(ch) => {
            let before = ledger.iter().filter(|r| r.champion && r.ts <= since).filter_map(|r| r.holdout).last();
            let d = before.filter(|b| (b - ch.holdout).abs() > 0.0).map(|b| format!(" ({} today)", slackfmt::delta(&c.metric, comp.direction, ch.holdout, b))).unwrap_or_default();
            let lb = ch.lb.map(|l| format!(" · LB {}", c.sc(l))).unwrap_or_else(|| " · no LB probe yet".into());
            let gap = match (ch.lb, st.frontier.top3_lb) {
                (Some(lb), Some(top)) => {
                    let g = comp.direction.gain(top, lb);
                    if g > 0.0 { format!(" · {} behind top 3", c.sc(g)) } else { format!(" · {} ahead of top 3", c.sc(-g)) }
                }
                _ => String::new(),
            };
            format!("digest: champion {} {}{d}{lb}{gap}", c.exp(&ch.exp), c.sc(ch.holdout))
        }
        None => "digest: no champion yet".into(),
    };
    let mut m = Msg::new(Some(&ws.slug), Level::Post, format!("{head}{}", if st.paused { " · *paused*" } else { "" })).rank(4);

    // 2. Runs, promotions, failures with their causes.
    let scored = rows.iter().filter(|r| r.status == ExpStatus::Scored).count();
    let mut failed: BTreeMap<String, (usize, Option<String>)> = BTreeMap::new();
    for r in rows.iter().filter(|r| r.status != ExpStatus::Scored) {
        let e = failed.entry(format!("{:?}", r.status)).or_default();
        e.0 += 1;
        if e.1.is_none() {
            e.1 = r.failure.as_deref().map(|f| slackfmt::esc(&slackfmt::cap(f.lines().next().unwrap_or(f), 60)));
        }
    }
    let failed_n: usize = failed.values().map(|v| v.0).sum();
    let promoted: Vec<&str> = rows.iter().filter(|r| r.champion).map(|r| r.exp.as_str()).collect();
    let revoked = n_ev("champion_revoked");
    let probes = n_ev("lb_score");
    let mut l2 = format!("24h: {} run{}, {scored} scored", rows.len(), if rows.len() == 1 { "" } else { "s" });
    l2.push_str(&format!(", {} promotion{}{}", promoted.len(), if promoted.len() == 1 { "" } else { "s" }, if promoted.is_empty() { String::new() } else { format!(" ({})", promoted.join(", ")) }));
    if revoked > 0 {
        l2.push_str(&format!(", {revoked} revoked by audit"));
    }
    if probes > 0 {
        l2.push_str(&format!(", {probes} LB probe{}", if probes == 1 { "" } else { "s" }));
    }
    if failed_n > 0 {
        let causes: Vec<String> = failed.iter().map(|(k, (n, why))| format!("{k} {n}{}", why.as_ref().map(|w| format!(": {w}")).unwrap_or_default())).collect();
        l2.push_str(&format!(", {failed_n} failed ({})", causes.join("; ")));
    }
    m = m.line(l2);

    // 3. What needs you.
    let open: Vec<Gate> = ops::gates(ws)?.into_values().filter(|g| g.status == GateStatus::Open).collect();
    let overdue = ideas::overdue_user_ideas(ws, now)?;
    let mut needs = vec![];
    if !open.is_empty() {
        let ids: Vec<String> = open.iter().map(|g| format!("{} {}{}", g.id, slackfmt::esc(&g.kind), gate_age(now - g.ts))).collect();
        needs.push(format!("{} open gate{} ({})", open.len(), if open.len() == 1 { "" } else { "s" }, ids.join(", ")));
    }
    // G38: a gate open for a day or more re-pings you once a day, here.
    if open.iter().any(|g| now - g.ts >= Duration::hours(24)) {
        m.level = Level::Ping;
    }
    if !overdue.is_empty() {
        let ids: Vec<&str> = overdue.iter().take(3).map(|i| i.id.as_str()).collect();
        needs.push(format!("{} overdue idea{} of yours ({})", overdue.len(), if overdue.len() == 1 { "" } else { "s" }, ids.join(", ")));
    }
    m = m.line(if needs.is_empty() { "Needs you: nothing".to_string() } else { format!(":raised_hand: Needs you: {}", needs.join(", ")) });
    for g in open.iter().take(3) {
        let v = slackfmt::gate_value(&ws.slug, &g.id);
        let (a, r) = if g.kind == "plan_diff" { ("Apply now", "Veto") } else { ("Approve", "Reject") };
        m = m.button(Button::new(&format!("{a} {}", g.id), "gate_approve", &v).style("primary"));
        m = m.button(Button::new(&format!("{r} {}", g.id), "gate_reject", &v).style("danger"));
    }

    // 4. Claude usage against pace, GPU hours.
    let mut l4 = vec![];
    if let Some(rl) = &st.last_rate {
        let cfg = usage::load_cfg_or_default();
        let (seven, share) = usage::pace(rl, &cfg, now);
        let pct = |x: Option<f64>| x.map(|v| format!("{:.0}%", v * 100.0)).unwrap_or_else(|| "?".into());
        l4.push(format!("Claude 7d {} of the {:.0}% share · 5h {}", pct(seven), share * 100.0, pct(rl.five_hour)));
    } else {
        l4.push("Claude usage: no reading yet".into());
    }
    let gpu: f64 = jobs.iter().filter(|j| inwin(j.ts) && j.accel.to_lowercase().contains("gpu")).filter_map(|j| j.elapsed_s).fold(0.0, |a, b| a + b) / 3600.0;
    let all: f64 = jobs.iter().filter(|j| inwin(j.ts)).filter_map(|j| j.elapsed_s).fold(0.0, |a, b| a + b) / 3600.0;
    l4.push(format!("GPU {gpu:.1}h ({all:.1}h Kaggle in all)"));
    let gov: f64 = evs.iter().filter(|e| e.kind == "governor_pause").map(|e| e.data["seconds"].as_f64().unwrap_or(0.0)).fold(0.0, |a, b| a + b) / 3600.0;
    if gov > 0.0 {
        l4.push(format!("paced {gov:.1}h"));
    }
    let errs = n_ev("step_error") + n_ev("tick_error");
    if errs > 0 {
        l4.push(format!("{errs} loop error{}", if errs == 1 { "" } else { "s" }));
    }
    Ok(m.ctx(l4.join(" · ")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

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
            public_inputs: vec![],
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
        let m = build_msg(&ws, now).unwrap();
        let d = build_at(&ws, now).unwrap();
        println!("{d}");
        assert_eq!(d.lines().count(), 4, "four lines:\n{d}");
        let l: Vec<&str> = d.lines().collect();
        assert!(l[0].starts_with("*titanic* digest: champion e0004 an idea 0.8421 (+0.0421 today) · LB 0.7799 · 0.0301 behind top 3"), "{}", l[0]);
        assert!(l[1].starts_with("24h: 4 runs, 2 scored, 1 promotion (e0004), 1 revoked by audit, 1 LB probe, 2 failed (LintFailed 1; RunFailed 1)"), "{}", l[1]);
        assert!(l[2].contains("Needs you: 1 open gate (g001 submit), 1 overdue idea of yours (i0002)"), "{}", l[2]);
        assert!(l[3].starts_with("Claude 7d 49% of the") && l[3].contains("5h 47%") && l[3].contains("GPU 1.0h") && l[3].contains("paced 1.5h"), "{}", l[3]);
        // Buttons for what needs the user, from harness code only.
        assert_eq!(m.buttons.len(), 2);
        assert_eq!(m.buttons[0].value, "titanic g001");
        let (text, blocks) = slackfmt::render(&m, "U1");
        assert!(text.starts_with("titanic: digest: champion e0004"), "{text}");
        assert!(blocks.as_array().unwrap().iter().any(|b| b["type"] == "actions"));
        assert!(!d.contains("hk digest") && !d.contains('['));
    }

    #[test]
    fn failure_causes_are_escaped_and_short() {
        let now = Utc::now();
        let (_t, ws) = synth(now);
        let mut r = ledger_row("e0009", now - Duration::minutes(5), ExpStatus::SmokeFailed, None, false);
        r.failure = Some(format!("<script> {}", "boom ".repeat(50)));
        store::append_jsonl(&ws.ledger(), &r).unwrap();
        let d = build_at(&ws, now).unwrap();
        let l1 = d.lines().nth(1).unwrap();
        assert!(l1.contains("SmokeFailed 1: &lt;script&gt; boom") && !l1.contains("<script>"), "{l1}");
        assert!(l1.len() < 400);
    }

    #[test]
    fn digest_on_an_empty_workspace_does_not_fail() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = Ws { slug: "empty".into(), root: tmp.path().to_path_buf() };
        let (_t, ws0) = synth(Utc::now());
        std::fs::copy(ws0.comp_json(), ws.comp_json()).unwrap();
        let d = build_at(&ws, Utc::now()).unwrap();
        assert!(d.contains("no champion yet") && d.contains("24h: 0 runs") && d.contains("Needs you: nothing") && d.contains("no reading yet"), "{d}");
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
