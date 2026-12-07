//! Deterministic restart checkpoints (docs/token-efficiency.md P0 §5-6).
//!
//! When a worker's context passes the role ceiling, or a resume is too old or too big, the engine
//! stops at a tool boundary and a fresh session continues from a checkpoint the harness writes
//! itself — never an LLM summary. The checkpoint holds the experiment's files with shas, the
//! submit/lint history, local `HK_REPORT` lines, the debug chain (error signature → diff stat of
//! the attempted fix), the budgets left and the model's last text block verbatim.

#![allow(dead_code)] // wired by step.rs/engine.rs (see the integration notes in the module doc)

use crate::paths::Ws;
use crate::store;
use anyhow::Result;
use chrono::{DateTime, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

/// Context ceilings (tokens of the last call's full input) per role. One ceiling for every role:
/// 900k (the user's call, Dec 2026: agents are never cut short; server-side clearing scales with
/// it). The models' windows are 1M, so this leaves room for the restart itself.
pub const CONTEXT_CEILING: u64 = 900_000;
pub const EXPERIMENTER_CEILING: u64 = CONTEXT_CEILING;
pub const STRATEGIST_CEILING: u64 = CONTEXT_CEILING;
pub const AUDITOR_CEILING: u64 = CONTEXT_CEILING;
pub const RESEARCHER_CEILING: u64 = CONTEXT_CEILING;
/// Resume only below both limits; otherwise restart fresh from a checkpoint.
pub const RESUME_MAX_AGE: Duration = Duration::from_secs(6 * 3600);
pub const RESUME_MAX_CONTEXT: u64 = 400_000;

pub const READER_CEILING: u64 = CONTEXT_CEILING;

pub fn ceiling(role: &str) -> u64 {
    match role {
        "strategist" | "strategist_fresh" => STRATEGIST_CEILING,
        "auditor" => AUDITOR_CEILING,
        "researcher" => RESEARCHER_CEILING,
        // One-off readers of a lot of text (prior work, an adapter's data probes): no
        // checkpoint restart, and they save their results as they go.
        "prior_reader" | "adapter_author" => READER_CEILING,
        _ => EXPERIMENTER_CEILING,
    }
}

pub fn over_ceiling(role: &str, context_tokens: u64) -> bool {
    context_tokens > ceiling(role)
}

/// `--resume` only if the last call was < 6 h ago and the context is < 400k tokens; otherwise a
/// fresh session from the checkpoint.
pub fn should_resume(last_call_age: Duration, context_tokens: u64) -> bool {
    last_call_age < RESUME_MAX_AGE && context_tokens < RESUME_MAX_CONTEXT
}

/// What the caller (step/engine) knows that the transcript does not.
#[derive(Clone, Debug, Default)]
pub struct OutcomeInfo {
    /// Why the session is being restarted (ceiling, stale resume, timeout...).
    pub reason: String,
    /// The worker transcript (stream-json) to mine; None = harness-side facts only.
    pub transcript: Option<PathBuf>,
    /// Harness-side submit/lint/kernel history lines, in order (e.g. "lint rejected: ...").
    pub history: Vec<String>,
    /// Kernel failures: (stage, error text).
    pub kernel_errors: Vec<(String, String)>,
    /// Remaining budgets, e.g. ("debug rounds", 2), ("ledger/card reads", 3).
    pub budgets_left: Vec<(String, i64)>,
    /// Input tokens of the last call.
    pub context_tokens: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct FileState {
    pub path: String,
    pub sha: String,
    pub lines: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct DebugStep {
    pub signature: String,
    /// Diff stats of the edits made after this error, e.g. "Edit e0007/solution.py -2 +5".
    pub fixes: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Checkpoint {
    pub exp: String,
    pub round: u32,
    pub ts: DateTime<Utc>,
    pub reason: String,
    pub files: Vec<FileState>,
    pub history: Vec<String>,
    pub hk_reports: Vec<String>,
    pub debug_chain: Vec<DebugStep>,
    pub budgets_left: Vec<(String, i64)>,
    pub last_text: String,
    pub context_tokens: u64,
}

/// Normalised error signature of a tool result or kernel error: the last `XxxError: msg` /
/// `XxxException` line (digits → N, quoted paths → '…'), or None when there is no error.
pub fn error_signature(text: &str) -> Option<String> {
    static R: OnceLock<(Regex, Regex, Regex)> = OnceLock::new();
    let (err, digits, quoted) = R.get_or_init(|| {
        (
            Regex::new(r"^\s*([A-Za-z_][\w.]*(?:Error|Exception|Interrupt|Exit)\b.*)$").unwrap(),
            Regex::new(r"\d+").unwrap(),
            Regex::new(r#"'[^']*/[^']*'|"[^"]*/[^"]*""#).unwrap(),
        )
    });
    let line = text.lines().rev().find(|l| err.is_match(l))?;
    let l = err.captures(line)?.get(1)?.as_str().trim();
    let l = quoted.replace_all(l, "'…'");
    let l = digits.replace_all(&l, "N");
    Some(l.chars().take(160).collect())
}

fn result_text(c: &Value) -> String {
    match c.get("content") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(a)) => a.iter().filter_map(|x| x.get("text").and_then(|t| t.as_str())).collect::<Vec<_>>().join(""),
        _ => String::new(),
    }
}

fn edit_stat(name: &str, input: &Value, exp: &str) -> Option<String> {
    let file = input.get("file_path").and_then(|v| v.as_str())?;
    let short = file.rfind(&format!("/{exp}/")).map(|i| file[i + 1..].to_string()).unwrap_or_else(|| file.rsplit('/').next().unwrap_or(file).to_string());
    let lines = |k: &str| input.get(k).and_then(|v| v.as_str()).map(|s| s.lines().count()).unwrap_or(0);
    match name {
        "Edit" => Some(format!("Edit {short} -{} +{}", lines("old_string"), lines("new_string"))),
        "Write" => Some(format!("Write {short} ({} lines)", lines("content"))),
        "MultiEdit" => {
            let edits = input.get("edits").and_then(|e| e.as_array()).map(|a| a.len()).unwrap_or(0);
            Some(format!("MultiEdit {short} ({edits} edits)"))
        }
        _ => None,
    }
}

/// Mine a transcript: (last assistant text, HK_REPORT lines, submit results, debug chain).
pub fn mine_transcript(path: &Path, exp: &str) -> (String, Vec<String>, Vec<String>, Vec<DebugStep>) {
    let mut last_text = String::new();
    let mut reports: Vec<String> = vec![];
    let mut submits = vec![];
    let mut chain: Vec<DebugStep> = vec![];
    let mut names: std::collections::HashMap<String, (String, Value)> = Default::default();
    let Ok(t) = std::fs::read_to_string(path) else {
        return (last_text, reports, submits, chain);
    };
    for line in t.lines() {
        let Ok(d) = serde_json::from_str::<Value>(line) else { continue };
        match d.get("type").and_then(|x| x.as_str()) {
            Some("assistant") => {
                for c in d.pointer("/message/content").and_then(|c| c.as_array()).into_iter().flatten() {
                    match c.get("type").and_then(|x| x.as_str()) {
                        Some("text") => {
                            if let Some(s) = c.get("text").and_then(|x| x.as_str()).filter(|s| !s.trim().is_empty()) {
                                last_text = s.to_string();
                            }
                        }
                        Some("tool_use") => {
                            let name = c.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string();
                            let input = c.get("input").cloned().unwrap_or(Value::Null);
                            if let Some(stat) = edit_stat(&name, &input, exp) {
                                if let Some(last) = chain.last_mut() {
                                    last.fixes.push(stat);
                                }
                            }
                            if let Some(id) = c.get("id").and_then(|x| x.as_str()) {
                                names.insert(id.to_string(), (name, input));
                            }
                        }
                        _ => {}
                    }
                }
            }
            Some("user") => {
                for c in d.pointer("/message/content").and_then(|c| c.as_array()).into_iter().flatten() {
                    if c.get("type").and_then(|x| x.as_str()) != Some("tool_result") {
                        continue;
                    }
                    let id = c.get("tool_use_id").and_then(|x| x.as_str()).unwrap_or("");
                    let text = result_text(c);
                    let name = names.get(id).map(|n| n.0.clone()).unwrap_or_default();
                    for l in text.lines().filter(|l| l.contains("HK_REPORT ")) {
                        let l = l.trim().to_string();
                        if !reports.contains(&l) {
                            reports.push(l);
                        }
                    }
                    if name.ends_with("experiment_submit") {
                        let first = text.lines().next().unwrap_or("").to_string();
                        let rest: Vec<&str> = text.lines().skip(1).take(4).collect();
                        submits.push(crate::cards::cut_head(&format!("submit: {first}{}", if rest.is_empty() { String::new() } else { format!(" {}", rest.join(" ")) }), 400));
                    } else if name == "Bash" || c.get("is_error").and_then(|x| x.as_bool()) == Some(true) {
                        if let Some(sig) = error_signature(&text) {
                            chain.push(DebugStep { signature: format!("{}: {sig}", if name.is_empty() { "tool" } else { &name }), fixes: vec![] });
                        }
                    }
                }
            }
            _ => {}
        }
    }
    (last_text, reports, submits, chain)
}

/// Files directly under `work/<exp>/` (and one level of subdirs), with sha and line count.
pub fn file_states(ws: &Ws, exp: &str) -> Vec<FileState> {
    let root = ws.exp_dir(exp);
    let mut out = vec![];
    let mut stack = vec![(root.clone(), 0)];
    while let Some((d, depth)) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || name == "__pycache__" {
                continue;
            }
            if p.is_dir() && depth < 1 {
                stack.push((p, depth + 1));
            } else if p.is_file() {
                if let Ok(b) = std::fs::read(&p) {
                    let rel = p.strip_prefix(ws.work_dir()).unwrap_or(&p).to_string_lossy().to_string();
                    out.push(FileState { path: rel, sha: store::sha256_hex(&b)[..12].to_string(), lines: b.iter().filter(|c| **c == b'\n').count() });
                }
            }
        }
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

/// Build the checkpoint (no side effects).
pub fn build(ws: &Ws, exp: &str, round: u32, info: &OutcomeInfo) -> Checkpoint {
    let (last_text, hk_reports, submits, mut chain) = match &info.transcript {
        Some(p) => mine_transcript(p, exp),
        None => Default::default(),
    };
    for (stage, err) in &info.kernel_errors {
        let sig = error_signature(err).unwrap_or_else(|| crate::cards::cut_head(err.lines().last().unwrap_or(""), 160));
        chain.push(DebugStep { signature: format!("{stage} kernel: {sig}"), fixes: vec![] });
    }
    let mut history = submits;
    history.extend(info.history.iter().cloned());
    Checkpoint {
        exp: exp.into(),
        round,
        ts: Utc::now(),
        reason: info.reason.clone(),
        files: file_states(ws, exp),
        history,
        hk_reports,
        debug_chain: chain,
        budgets_left: info.budgets_left.clone(),
        last_text,
        context_tokens: info.context_tokens,
    }
}

pub fn path_for(ws: &Ws, exp: &str, round: u32) -> PathBuf {
    ws.runs_dir().join(exp).join(format!("checkpoint-r{round}.json"))
}

/// Build and save the checkpoint at `runs/<exp>/checkpoint-r<round>.json`.
pub fn write(ws: &Ws, exp: &str, round: u32, info: &OutcomeInfo) -> Result<PathBuf> {
    let cp = build(ws, exp, round, info);
    let p = path_for(ws, exp, round);
    crate::paths::ensure_dir(p.parent().unwrap())?;
    store::save_json(&p, &cp)?;
    Ok(p)
}

pub fn load(path: &Path) -> Result<Checkpoint> {
    store::load_json(path)
}

/// The first message of the fresh session that continues from `cp`.
pub fn brief(cp: &Checkpoint) -> String {
    let exp = &cp.exp;
    let mut s = format!(
        "RESTART CHECKPOINT ({exp}, after round {}). A fresh session continues an earlier one; the harness wrote this \
         from the files and the transcript (no summary). Reason: {}.\n\n",
        cp.round,
        if cp.reason.is_empty() { "context management" } else { &cp.reason }
    );
    s.push_str("FILES (current on disk; read only what you need to change):\n");
    if cp.files.is_empty() {
        s.push_str("- none yet\n");
    }
    for f in &cp.files {
        s.push_str(&format!("- {} sha {} ({} lines)\n", f.path, f.sha, f.lines));
    }
    let list = |title: &str, items: &[String]| -> String {
        if items.is_empty() {
            format!("{title}: none\n")
        } else {
            format!("{title}:\n{}\n", items.iter().map(|i| format!("- {}", crate::cards::cut_head(i, 400))).collect::<Vec<_>>().join("\n"))
        }
    };
    s.push('\n');
    s.push_str(&list("SUBMIT / LINT / KERNEL HISTORY", &cp.history));
    s.push_str(&list("LOCAL HK_REPORT LINES", &cp.hk_reports));
    s.push_str("DEBUG CHAIN (error signature → attempted fixes):\n");
    if cp.debug_chain.is_empty() {
        s.push_str("- none\n");
    }
    for (i, d) in cp.debug_chain.iter().enumerate() {
        s.push_str(&format!("{}. {} → {}\n", i + 1, d.signature, if d.fixes.is_empty() { "no fix attempted yet".into() } else { d.fixes.join("; ") }));
    }
    if !cp.budgets_left.is_empty() {
        s.push_str(&format!("BUDGETS LEFT: {}\n", cp.budgets_left.iter().map(|(k, v)| format!("{k} {v}")).collect::<Vec<_>>().join(", ")));
    }
    s.push_str("\nYOUR LAST MESSAGE BEFORE THE RESTART (verbatim):\n");
    s.push_str(if cp.last_text.trim().is_empty() { "(none)" } else { cp.last_text.trim() });
    s.push_str(&format!(
        "\n\nContinue from here: do not repeat a fix listed in the debug chain; finish `{exp}/solution.py`, check it locally, and call `experiment_submit`."
    ));
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resume_policy_and_ceilings() {
        assert!(should_resume(Duration::from_secs(10 * 60), 20_000));
        assert!(should_resume(Duration::from_secs(55 * 60), 200_000));
        assert!(!should_resume(Duration::from_secs(6 * 3600 + 60), 20_000));
        assert!(!should_resume(Duration::from_secs(60), 400_001));
        assert!(over_ceiling("experimenter", 900_001) && !over_ceiling("experimenter", 890_000) && !over_ceiling("strategist", 899_000) && over_ceiling("prior_reader", 900_001));
    }

    #[test]
    fn signatures() {
        let tb = "Traceback (most recent call last):\n  File \"/w/e0001/solution.py\", line 12, in fit\nKeyError: 'Title_7'\n";
        assert_eq!(error_signature(tb).as_deref(), Some("KeyError: 'Title_N'"));
        assert_eq!(error_signature("FileNotFoundError: [Errno 2] No such file or directory: 'e0001/solution.py'").as_deref(), Some("FileNotFoundError: [Errno N] No such file or directory: '…'"));
        assert!(error_signature("all good\nHK_REPORT {}").is_none());
    }

    #[test]
    fn checkpoint_from_synthetic_transcript() {
        let (_d, ws) = crate::facts::tests::tmp_ws();
        let e = ws.exp_dir("e0007");
        std::fs::create_dir_all(&e).unwrap();
        std::fs::write(e.join("solution.py"), "a\nb\nc\n").unwrap();
        let tr = ws.root.join("t.jsonl");
        let lines = [
            r#"{"type":"assistant","message":{"id":"m1","content":[{"type":"text","text":"Let me check."},{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"python3 _sample/run_local.py e0007/solution.py"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"Traceback (most recent call last):\nValueError: shapes (3,) and (4,) not aligned"}]}}"#,
            r#"{"type":"assistant","message":{"id":"m2","content":[{"type":"tool_use","id":"t2","name":"Edit","input":{"file_path":"/w/work/e0007/solution.py","old_string":"x\ny","new_string":"x\ny\nz"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t2","content":"ok"}]}}"#,
            r#"{"type":"assistant","message":{"id":"m3","content":[{"type":"tool_use","id":"t3","name":"Bash","input":{"command":"python3 _sample/run_local.py e0007/solution.py"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t3","content":"HK_REPORT {\"cv_mean\": 0.81}\nLOCAL_CHECK ok"}]}}"#,
            r#"{"type":"assistant","message":{"id":"m4","content":[{"type":"tool_use","id":"t4","name":"mcp__hk__experiment_submit","input":{"notes":"n"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t4","content":"rejected: fix these problems and call experiment_submit again:\n- reads /kaggle/input"}]}}"#,
            r#"{"type":"assistant","message":{"id":"m5","content":[{"type":"text","text":"The lint flags the direct read; I will route it through fit()."}]}}"#,
        ];
        std::fs::write(&tr, lines.join("\n")).unwrap();
        let info = OutcomeInfo {
            reason: "context 85k > ceiling 80k".into(),
            transcript: Some(tr),
            history: vec!["smoke kernel failed: KeyError".into()],
            kernel_errors: vec![("smoke".into(), "Traceback\nKeyError: 'Deck'".into())],
            budgets_left: vec![("debug rounds".into(), 2)],
            context_tokens: 85_000,
        };
        let p = write(&ws, "e0007", 1, &info).unwrap();
        let cp = load(&p).unwrap();
        assert_eq!(cp.files, vec![FileState { path: "e0007/solution.py".into(), sha: cp.files[0].sha.clone(), lines: 3 }]);
        assert_eq!(cp.hk_reports, vec![r#"HK_REPORT {"cv_mean": 0.81}"#.to_string()]);
        assert_eq!(cp.debug_chain[0].signature, "Bash: ValueError: shapes (N,) and (N,) not aligned");
        assert_eq!(cp.debug_chain[0].fixes, vec!["Edit e0007/solution.py -2 +3".to_string()]);
        assert_eq!(cp.debug_chain[1].signature, "smoke kernel: KeyError: 'Deck'");
        assert!(cp.history[0].starts_with("submit: rejected: fix these problems") && cp.history[0].contains("/kaggle/input"));
        assert_eq!(cp.last_text, "The lint flags the direct read; I will route it through fit().");
        let b = brief(&cp);
        for want in ["RESTART CHECKPOINT (e0007, after round 1)", "context 85k > ceiling 80k", "e0007/solution.py sha", "1. Bash: ValueError", "→ Edit e0007/solution.py -2 +3", "BUDGETS LEFT: debug rounds 2", "(verbatim):\nThe lint flags the direct read"] {
            assert!(b.contains(want), "missing {want}:\n{b}");
        }
    }
}
