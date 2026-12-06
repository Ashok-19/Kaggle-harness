//! `hk mock-serve --fixture <dir>`: the control-socket protocol served from a recorded
//! fixture, for app development. Read-only (app metadata is kept in memory), no Kaggle or
//! Claude calls, no loops. `replay.jsonl` is pushed to subscribers over time.
//!
//! A fixture is an HK_HOME-shaped directory (`comps/<slug>/...`, optional `limits.json` and
//! `usage.json`) plus `replay.jsonl`: one `{at_ms, topic, kind, slug, data}` per line.
//! `hk mock-record --slug titanic --out <dir>` makes one from a real workspace: the files the
//! API reads (never secrets, data or split files), home paths replaced by `/home/user`.

use super::{Api, ApiCfg, Mode};
use crate::serve::{SupCfg, Supervisor};
use anyhow::{Context, Result};
use hk_proto::{kinds, topics};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ReplayLine {
    pub at_ms: u64,
    pub topic: String,
    pub kind: String,
    #[serde(default)]
    pub slug: Option<String>,
    #[serde(default)]
    pub data: Value,
}

pub fn mock_socket_path() -> PathBuf {
    crate::paths::runtime_dir().join("mock.sock")
}

/// The supervisor half of a mock: held, never reconciled, fixture home.
pub fn mock_api(fixture: &Path) -> Arc<Api> {
    let cfg = SupCfg {
        home: fixture.to_path_buf(),
        rescan_every: Duration::from_secs(3600),
        housekeeping: Duration::from_secs(3600),
        backoff: vec![Duration::from_secs(3600)],
        panic_ping_at: 99,
        panic_reset_after: Duration::from_secs(3600),
        stall_after: Duration::from_secs(1 << 30),
        global_stop: false,
    };
    let runner: crate::serve::Runner = Arc::new(|_ws, _ctl| Box::pin(async { Ok(()) }));
    let sup = Supervisor::new(cfg, runner, Arc::new(|_: &str, _: &str| {}), Arc::new(crate::serve::SysClock));
    sup.set_hold(true);
    // Never the real ~/.kaggle: the mock serves fixture values only.
    Api::new(sup, Mode::Mock, ApiCfg { tail: false, kaggle_dir: fixture.join("kaggle"), ..ApiCfg::real() })
}

pub fn load_replay(fixture: &Path) -> Vec<ReplayLine> {
    crate::store::read_jsonl(&fixture.join("replay.jsonl")).unwrap_or_default()
}

/// Push the replay to the bus (scaled by `speed`), once or forever.
pub async fn replay(api: Arc<Api>, lines: Vec<ReplayLine>, speed: f64, looped: bool) {
    let speed = if speed > 0.0 { speed } else { 1.0 };
    loop {
        let mut last = 0u64;
        for l in &lines {
            let wait = l.at_ms.saturating_sub(last);
            last = l.at_ms;
            tokio::time::sleep(Duration::from_millis((wait as f64 / speed) as u64)).await;
            api.publish(&l.topic, &l.kind, l.slug.as_deref(), l.data.clone());
        }
        if !looped {
            api.publish(topics::SERVICE, "replay_done", None, json!({"lines": lines.len()}));
            return;
        }
        api.publish(topics::STREAM, kinds::RESYNC_REQUIRED, None, json!({"reason": "replay restarted", "last_seq": api.bus.seq()}));
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

pub async fn main_cli(fixture: PathBuf, socket: Option<PathBuf>, speed: f64, looped: bool) -> Result<()> {
    anyhow::ensure!(fixture.join("comps").is_dir(), "{} is not a fixture (no comps/)", fixture.display());
    let api = mock_api(&fixture);
    api.start();
    let path = socket.unwrap_or_else(mock_socket_path);
    let h = crate::ctl::serve_api(&path, api.clone(), crate::ctl::proc_cgroup_reader()).await?;
    let lines = load_replay(&fixture);
    eprintln!("hk mock-serve: {} on {} ({} replay events, speed {speed}x{})", fixture.display(), path.display(), lines.len(), if looped { ", looping" } else { "" });
    let r = tokio::spawn(replay(api.clone(), lines, speed, looped));
    tokio::signal::ctrl_c().await?;
    r.abort();
    h.abort();
    let _ = std::fs::remove_file(&path);
    Ok(())
}

// ---------- recording ----------

const WS_FILES: &[&str] = &[
    "comp.json", "state.json", "plan.json", "mission.md", "ledger.jsonl", "gates.jsonl", "ideas.jsonl", "tombstones.jsonl", "directions.jsonl", "events.jsonl", "jobs.jsonl", "audits.jsonl", "analysis.jsonl",
    "facts.jsonl", "commits.jsonl", "git.json", "git_push.json", "pending.jsonl", "submissions.jsonl", "digest_state.json", "bank_tasks.jsonl", "champions.json", "ledger_tasks.jsonl",
    // exp.stages, package.status, cv.status
    "stages.jsonl", "code_state.json", "split_epochs.jsonl", "split/epoch.json",
];

fn sanitize(s: &str, home: &str) -> String {
    if home.len() > 1 { s.replace(home, "/home/user") } else { s.to_string() }
}

fn copy_text(src: &Path, dst: &Path, home: &str) -> Result<bool> {
    if !src.is_file() {
        return Ok(false);
    }
    let t = std::fs::read_to_string(src).with_context(|| format!("read {}", src.display()))?;
    if let Some(d) = dst.parent() {
        std::fs::create_dir_all(d)?;
    }
    std::fs::write(dst, sanitize(&t, home))?;
    Ok(true)
}

fn ts_of(v: &Value) -> Option<chrono::DateTime<chrono::Utc>> {
    v.get("ts").and_then(|t| t.as_str()).and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok()).map(|t| t.with_timezone(&chrono::Utc))
}

/// Copy a workspace into a fixture and build its replay. Returns a summary line.
pub fn record(from_home: &Path, slug: &str, out: &Path) -> Result<String> {
    crate::paths::validate_slug(slug)?;
    let src = from_home.join("comps").join(slug);
    anyhow::ensure!(src.join("comp.json").exists(), "no workspace {}", src.display());
    let home_s = crate::paths::home_dir().display().to_string();
    let dst = out.join("comps").join(slug);
    std::fs::create_dir_all(&dst)?;
    let mut n = 0;
    for f in WS_FILES {
        n += copy_text(&src.join(f), &dst.join(f), &home_s)? as usize;
    }
    // gpu.ledger: the shared ledger, learned multipliers and the user's reserve (no secrets).
    for f in ["limits.json", "usage.json", "gpu_ledger.jsonl", "gpu_state.json", "gpu.json"] {
        copy_text(&from_home.join(f), &out.join(f), &home_s)?;
    }
    // kickoff.list: other kickoffs still in progress (their kickoff/ directory only).
    for e in std::fs::read_dir(from_home.join("comps")).into_iter().flatten().flatten() {
        let other = e.file_name().to_string_lossy().to_string();
        if other == slug || crate::paths::validate_slug(&other).is_err() || e.path().join("comp.json").exists() {
            continue;
        }
        for k in std::fs::read_dir(e.path().join("kickoff")).into_iter().flatten().flatten() {
            let name = k.file_name().to_string_lossy().to_string();
            if name.ends_with(".json") || name.ends_with(".jsonl") || name.ends_with(".toml") {
                n += copy_text(&k.path(), &out.join("comps").join(&other).join("kickoff").join(&name), &home_s)? as usize;
            }
        }
    }
    // Package jobs (package.status).
    for e in std::fs::read_dir(src.join("jobs")).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if crate::paths::validate_slug(&name).is_ok() {
            n += copy_text(&e.path().join("package.json"), &dst.join("jobs").join(&name).join("package.json"), &home_s)? as usize;
        }
    }
    for d in ["cards", "kickoff", "research"] {
        for e in std::fs::read_dir(src.join(d)).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.ends_with(".json") || name.ends_with(".jsonl") || name.ends_with(".toml") || name.ends_with(".md") {
                n += copy_text(&e.path(), &dst.join(d).join(&name), &home_s)? as usize;
            }
        }
    }
    // Solutions (for exp.diff).
    for e in std::fs::read_dir(src.join("work")).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if crate::paths::validate_slug(&name).is_ok() && name.starts_with('e') {
            n += copy_text(&e.path().join("solution.py"), &dst.join("work").join(&name).join("solution.py"), &home_s)? as usize;
        }
    }
    // Transcripts.
    let ws = crate::paths::Ws { slug: slug.into(), root: src.clone() };
    let mut largest: Option<(u64, String, PathBuf)> = None;
    for (run, path) in crate::tokens::transcripts(&ws) {
        n += copy_text(&path, &dst.join("runs").join(&run).join("transcript.jsonl"), &home_s)? as usize;
        // What the Live tab's run panel reads beside it.
        for f in ["run.json", "limits.txt"] {
            if let Some(dir) = path.parent() {
                n += copy_text(&dir.join(f), &dst.join("runs").join(&run).join(f), &home_s)? as usize;
            }
        }
        let len = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        if run.starts_with('e') && largest.as_ref().map(|l| len > l.0).unwrap_or(true) {
            largest = Some((len, run, path));
        }
    }
    // The replay: events, ledger rows and gates in time order, gaps squeezed to <= 1.5 s,
    // then one experimenter transcript streamed line by line.
    let mut tl: Vec<(chrono::DateTime<chrono::Utc>, ReplayLine)> = vec![];
    let line = |topic: &str, kind: &str, data: Value| ReplayLine { at_ms: 0, topic: topic.into(), kind: kind.into(), slug: Some(slug.into()), data };
    for e in super::views::read_values(&dst.join("events.jsonl")) {
        if let Some(t) = ts_of(&e) {
            tl.push((t, line(topics::LOG, e["kind"].as_str().unwrap_or("event"), json!({"ts": e["ts"], "data": e["data"]}))));
        }
    }
    for r in super::views::read_values(&dst.join("ledger.jsonl")) {
        if let Some(t) = ts_of(&r) {
            tl.push((t, line(topics::LEDGER, kinds::LEDGER_ROW, json!({"happening": "ledger_row", "exp": r["exp"], "status": r["status"], "holdout": r["holdout"], "champion": r["champion"]}))));
        }
    }
    // Experiment stages (recorded, else reconstructed from the logs).
    let ws_dst = crate::paths::Ws { slug: slug.into(), root: dst.clone() };
    let mut exps: Vec<String> = super::views::read_values(&dst.join("ledger.jsonl")).iter().filter_map(|r| r["exp"].as_str().map(String::from)).collect();
    exps.dedup();
    for exp in exps {
        for r in crate::stages::timeline(&ws_dst, &exp) {
            if let Some(t) = chrono::DateTime::parse_from_rfc3339(&r.ts).ok().map(|t| t.with_timezone(&chrono::Utc)) {
                tl.push((t, line(topics::EXP, kinds::EXP_STAGE, serde_json::to_value(&r)?)));
            }
        }
    }
    // Kickoff progress lines.
    for r in crate::kickoff::progress(&ws_dst) {
        if let Some(t) = chrono::DateTime::parse_from_rfc3339(&r.ts).ok().map(|t| t.with_timezone(&chrono::Utc)) {
            tl.push((t, line(topics::KICKOFF, kinds::KICKOFF_PROGRESS, serde_json::to_value(&r)?)));
        }
    }
    for g in super::views::read_values(&dst.join("gates.jsonl")) {
        if let Some(t) = ts_of(&g) {
            let open = g["status"] == "open";
            tl.push((t, line(topics::GATE, if open { kinds::GATE_OPENED } else { kinds::GATE_DECIDED }, json!({"id": g["id"], "kind": g["kind"], "status": g["status"], "summary": g["summary"]}))));
        }
    }
    tl.sort_by_key(|x| x.0);
    let mut out_lines = vec![];
    let mut at = 0u64;
    let mut prev: Option<chrono::DateTime<chrono::Utc>> = None;
    for (t, mut l) in tl {
        let gap = prev.map(|p| (t - p).num_milliseconds().max(0) as u64).unwrap_or(0);
        at += gap.clamp(50, 1500);
        prev = Some(t);
        l.at_ms = at;
        out_lines.push(l);
    }
    if let Some((_, run, path)) = largest {
        let text = sanitize(&std::fs::read_to_string(&path)?, &home_s);
        let mut off = 0u64;
        let mut last_ts = super::transcript::run_times(&run, &path).0;
        for l in text.split_inclusive('\n') {
            let mut items = super::transcript::normalize(l.trim_end_matches('\n'), off);
            super::transcript::fill_ts(&mut items, last_ts.as_deref());
            if let Some(t) = items.iter().rev().find_map(|i| i.ts.clone()) {
                last_ts = Some(t);
            }
            off += l.len() as u64;
            if items.is_empty() {
                continue;
            }
            at += 400;
            out_lines.push(ReplayLine { at_ms: at, topic: topics::TRANSCRIPT.into(), kind: kinds::TRANSCRIPT_ITEM.into(), slug: Some(slug.into()), data: serde_json::to_value(hk_proto::TranscriptEvent { run: run.clone(), next_offset: off, items, stats: None })? });
        }
    }
    let mut f = String::new();
    for l in &out_lines {
        f.push_str(&serde_json::to_string(l)?);
        f.push('\n');
    }
    std::fs::write(out.join("replay.jsonl"), f)?;
    std::fs::write(out.join("fixture.json"), serde_json::to_string_pretty(&json!({"slug": slug, "recorded": super::now_s(), "files": n, "replay_events": out_lines.len(), "note": "hk mock-record; home paths replaced by /home/user"}))? + "\n")?;
    Ok(format!("recorded {slug}: {n} files, {} replay events → {}", out_lines.len(), out.display()))
}
