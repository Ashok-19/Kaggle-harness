//! Token telemetry: `hk tokens <slug>` (docs/token-efficiency.md P1 "Telemetry and regression check").
//!
//! Parses every worker transcript under `<ws>/runs/` (stream-json from `claude -p`) into per-run
//! metrics, rolls them up per role, and relates cost to the ledger (cost per scored experiment
//! and per promotion). Wasted calls are classified deterministically, each call at most once, in
//! this order: identical repeat > errored > re-read > orientation.

use crate::model::LedgerRow;
use crate::paths::Ws;
use crate::store;
use anyhow::Result;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Wasted {
    pub repeat: u32,
    pub errored: u32,
    pub reread: u32,
    pub orientation: u32,
}

impl Wasted {
    pub fn total(&self) -> u32 {
        self.repeat + self.errored + self.reread + self.orientation
    }
    fn add(&mut self, o: &Wasted) {
        self.repeat += o.repeat;
        self.errored += o.errored;
        self.reread += o.reread;
        self.orientation += o.orientation;
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RunMetrics {
    /// Run dir relative to `runs/`, e.g. `e0005/r0` or `strategist-20261128-060812`.
    pub run: String,
    pub role: String,
    pub exp: Option<String>,
    pub model: String,
    pub cost_usd: f64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub uncached: u64,
    pub output: u64,
    pub peak_context: u64,
    pub api_calls: u32,
    pub tool_calls: u32,
    pub tool_result_chars: u64,
    pub wasted: Wasted,
    /// Human-readable list of the wasted calls.
    pub wasted_detail: Vec<String>,
    pub resumed: bool,
}

impl RunMetrics {
    pub fn input_total(&self) -> u64 {
        self.cache_read + self.cache_write + self.uncached
    }
    pub fn cache_share(&self) -> f64 {
        let t = self.input_total();
        if t == 0 { 0.0 } else { self.cache_read as f64 / t as f64 }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RoleMetrics {
    pub runs: u32,
    pub cost_usd: f64,
    pub cache_read: u64,
    pub input_total: u64,
    pub cache_share: f64,
    pub output: u64,
    pub peak_context: u64,
    pub tool_calls: u32,
    pub wasted: Wasted,
    pub wasted_share: f64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Report {
    pub slug: String,
    pub runs: Vec<RunMetrics>,
    pub by_role: BTreeMap<String, RoleMetrics>,
    pub total_cost_usd: f64,
    pub scored: u32,
    pub promotions: u32,
    pub cost_per_scored: Option<f64>,
    pub experimenter_cost_per_scored: Option<f64>,
    pub cost_per_promotion: Option<f64>,
    pub cache_share: f64,
    /// Debug resumes (round > 0 run dirs) and checkpoint restarts.
    pub resumes: u32,
    pub restarts: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Baseline {
    pub cost_per_scored: f64,
    pub cache_share: f64,
}

pub fn role_of(run: &str) -> (String, Option<String>) {
    let first = run.split('/').next().unwrap_or(run);
    if first.len() == 5 && first.starts_with('e') && first[1..].bytes().all(|b| b.is_ascii_digit()) {
        return ("experimenter".into(), Some(first.to_string()));
    }
    for r in ["strategist_fresh", "strategist", "auditor", "researcher"] {
        if first.starts_with(&format!("{r}-")) {
            return (r.into(), None);
        }
    }
    // Any other role run: `<role>-<YYYYMMDD>-…` (adapter_author, prior_reader, interviewer…).
    if let Some((r, rest)) = first.split_once('-') {
        let date = rest.split('-').next().unwrap_or("");
        if !r.is_empty() && r.bytes().all(|b| b.is_ascii_lowercase() || b == b'_') && date.len() == 8 && date.bytes().all(|b| b.is_ascii_digit()) {
            return (r.into(), None);
        }
    }
    ("other".into(), None)
}

fn result_text(c: &Value) -> String {
    match c.get("content") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(a)) => a.iter().filter_map(|x| x.get("text").and_then(|t| t.as_str())).collect::<Vec<_>>().join(""),
        _ => String::new(),
    }
}

struct Pats {
    sample_inspect: Regex,
    run_local: Regex,
    failed: Regex,
    exp_path: Regex,
}

fn pats() -> &'static Pats {
    static P: OnceLock<Pats> = OnceLock::new();
    P.get_or_init(|| Pats {
        sample_inspect: Regex::new(r"\b(?:head|ls|cat|sed|wc|less|tail|file|du|awk)\b[^|;&]*_sample|_sample\S*\s*\|\s*head|read_csv\([^)]*_sample[^)]*\)\.(?:head|info|describe|dtypes)").unwrap(),
        run_local: Regex::new(r"python3?\s+\S*run_local\.py").unwrap(),
        failed: Regex::new(r"Traceback \(most recent call last\)|No such file or directory|command not found|SyntaxError:").unwrap(),
        exp_path: Regex::new(r"/work/(e\d{4})/").unwrap(),
    })
}

/// MCP tools whose job is to fetch state the role's brief already carries.
fn orientation_mcp(role: &str) -> &'static [&'static str] {
    match role {
        "experimenter" => &["goal_show", "plan_show", "ledger_query", "result_card", "profile_show"],
        "strategist" | "strategist_fresh" => &["goal_show", "plan_show", "ledger_query", "result_card", "ideas_list", "tombstones_list", "profile_show"],
        "auditor" => &["goal_show", "plan_show", "ledger_query", "result_card"],
        _ => &[],
    }
}

/// Parse one transcript.
pub fn parse_transcript(path: &Path, run: &str) -> Result<RunMetrics> {
    let (role, exp) = role_of(run);
    let mut m = RunMetrics { run: run.into(), role: role.clone(), exp: exp.clone(), ..Default::default() };
    let text = std::fs::read_to_string(path)?;
    let mut msgs: Vec<(String, Value)> = vec![];
    let mut seen_msg: HashSet<String> = HashSet::new();
    let mut calls: Vec<(String, String, Value)> = vec![]; // (id, name, input)
    let mut results: HashMap<String, (String, bool)> = HashMap::new();
    let mut result_ev: Option<Value> = None;
    for line in text.lines() {
        let Ok(d) = serde_json::from_str::<Value>(line) else { continue };
        match d.get("type").and_then(|x| x.as_str()) {
            Some("system") if d.get("subtype").and_then(|x| x.as_str()) == Some("init") => {
                if let Some(md) = d.get("model").and_then(|x| x.as_str()) {
                    m.model = md.into();
                }
                if d.get("session_id").is_some() && line.contains("\"resume\"") {
                    m.resumed = true;
                }
            }
            Some("assistant") => {
                let msg = d.get("message").cloned().unwrap_or(Value::Null);
                let id = msg.get("id").and_then(|x| x.as_str()).unwrap_or("").to_string();
                if seen_msg.insert(id.clone()) {
                    msgs.push((id, msg.get("usage").cloned().unwrap_or(Value::Null)));
                }
                for c in msg.get("content").and_then(|c| c.as_array()).into_iter().flatten() {
                    if c.get("type").and_then(|x| x.as_str()) == Some("tool_use") {
                        calls.push((
                            c.get("id").and_then(|x| x.as_str()).unwrap_or("").into(),
                            c.get("name").and_then(|x| x.as_str()).unwrap_or("").into(),
                            c.get("input").cloned().unwrap_or(Value::Null),
                        ));
                    }
                }
            }
            Some("user") => {
                if let Some(arr) = d.pointer("/message/content").and_then(|c| c.as_array()) {
                    for x in arr {
                        if x.get("type").and_then(|t| t.as_str()) == Some("tool_result") {
                            let id = x.get("tool_use_id").and_then(|t| t.as_str()).unwrap_or("").to_string();
                            results.insert(id, (result_text(x), x.get("is_error").and_then(|b| b.as_bool()).unwrap_or(false)));
                        }
                    }
                }
            }
            Some("result") => result_ev = Some(d),
            _ => {}
        }
    }
    let u = |v: &Value, k: &str| v.get(k).and_then(|x| x.as_u64()).unwrap_or(0);
    if let Some(r) = &result_ev {
        let us = r.get("usage").cloned().unwrap_or(Value::Null);
        m.cache_read = u(&us, "cache_read_input_tokens");
        m.cache_write = u(&us, "cache_creation_input_tokens");
        m.uncached = u(&us, "input_tokens");
        m.output = u(&us, "output_tokens");
        m.cost_usd = r.get("total_cost_usd").and_then(|x| x.as_f64()).unwrap_or(0.0);
        if m.model.is_empty() {
            if let Some(o) = r.get("modelUsage").and_then(|x| x.as_object()) {
                m.model = o.keys().cloned().collect::<Vec<_>>().join(",");
            }
        }
    } else {
        for (_, us) in &msgs {
            m.cache_read += u(us, "cache_read_input_tokens");
            m.cache_write += u(us, "cache_creation_input_tokens");
            m.uncached += u(us, "input_tokens");
            m.output += u(us, "output_tokens");
        }
    }
    m.api_calls = msgs.len() as u32;
    m.peak_context = msgs.iter().map(|(_, us)| u(us, "cache_read_input_tokens") + u(us, "cache_creation_input_tokens") + u(us, "input_tokens")).max().unwrap_or(0);
    m.tool_calls = calls.len() as u32;

    let p = pats();
    let mut seen_calls: HashSet<(String, String)> = HashSet::new();
    let mut read_files: HashSet<String> = HashSet::new();
    let orient = orientation_mcp(&role);
    for (id, name, input) in &calls {
        let (res, is_err) = results.get(id).cloned().unwrap_or_default();
        m.tool_result_chars += res.chars().count() as u64;
        let key = (name.clone(), serde_json::to_string(input).unwrap_or_default());
        let short = crate::cards::cut_head(&key.1, 90);
        let mcp = name.strip_prefix("mcp__hk__").unwrap_or("");
        let cmd = input.get("command").and_then(|x| x.as_str()).unwrap_or("");
        let mut why: Option<&str> = None;
        if !seen_calls.insert(key.clone()) {
            m.wasted.repeat += 1;
            why = Some("repeat");
        } else if is_err || (name == "Bash" && p.failed.is_match(&res)) {
            m.wasted.errored += 1;
            why = Some("errored");
        } else if name == "Read" {
            let fp = input.get("file_path").and_then(|x| x.as_str()).unwrap_or("").to_string();
            let other_exp = p.exp_path.captures(&fp).map(|c| c[1].to_string()).filter(|e| Some(e) != exp.as_ref());
            if !read_files.insert(fp) || (role == "experimenter" && other_exp.is_some()) {
                m.wasted.reread += 1;
                why = Some("re-read");
            }
        } else if (!mcp.is_empty() && orient.contains(&mcp)) || (name == "Bash" && p.sample_inspect.is_match(cmd) && !p.run_local.is_match(cmd)) {
            m.wasted.orientation += 1;
            why = Some("orientation");
        }
        if let Some(w) = why {
            m.wasted_detail.push(format!("{w}: {name} {short}"));
        }
    }
    Ok(m)
}

/// Every transcript under `runs/`: `runs/<dir>/transcript.jsonl` and `runs/<exp>/r<k>/transcript.jsonl`.
pub fn transcripts(ws: &Ws) -> Vec<(String, PathBuf)> {
    let base = ws.runs_dir();
    let mut out = vec![];
    for e in std::fs::read_dir(&base).into_iter().flatten().flatten() {
        let p = e.path();
        let name = e.file_name().to_string_lossy().to_string();
        if p.join("transcript.jsonl").exists() {
            out.push((name.clone(), p.join("transcript.jsonl")));
        }
        for s in std::fs::read_dir(&p).into_iter().flatten().flatten() {
            let t = s.path().join("transcript.jsonl");
            if t.exists() {
                out.push((format!("{name}/{}", s.file_name().to_string_lossy()), t));
            }
        }
    }
    out.sort();
    out
}

pub fn collect(ws: &Ws) -> Result<Report> {
    let mut rep = Report { slug: ws.slug.clone(), ..Default::default() };
    for (run, path) in transcripts(ws) {
        match parse_transcript(&path, &run) {
            Ok(m) => rep.runs.push(m),
            Err(e) => eprintln!("tokens: skip {run}: {e:#}"),
        }
    }
    let mut cr = 0u64;
    let mut it = 0u64;
    for r in &rep.runs {
        let e = rep.by_role.entry(r.role.clone()).or_default();
        e.runs += 1;
        e.cost_usd += r.cost_usd;
        e.cache_read += r.cache_read;
        e.input_total += r.input_total();
        e.output += r.output;
        e.peak_context = e.peak_context.max(r.peak_context);
        e.tool_calls += r.tool_calls;
        e.wasted.add(&r.wasted);
        rep.total_cost_usd += r.cost_usd;
        cr += r.cache_read;
        it += r.input_total();
        if r.run.contains("/r") && !r.run.ends_with("/r0") {
            rep.resumes += 1;
        }
    }
    for e in rep.by_role.values_mut() {
        e.cache_share = if e.input_total == 0 { 0.0 } else { e.cache_read as f64 / e.input_total as f64 };
        e.wasted_share = if e.tool_calls == 0 { 0.0 } else { e.wasted.total() as f64 / e.tool_calls as f64 };
    }
    rep.cache_share = if it == 0 { 0.0 } else { cr as f64 / it as f64 };
    let rows: Vec<LedgerRow> = store::read_jsonl(&ws.ledger())?;
    rep.scored = rows.iter().filter(|r| r.status == crate::model::ExpStatus::Scored).count() as u32;
    rep.promotions = rows.iter().filter(|r| r.champion).count() as u32;
    let exp_cost: f64 = rep.by_role.get("experimenter").map(|e| e.cost_usd).unwrap_or(0.0);
    if rep.scored > 0 {
        rep.cost_per_scored = Some(rep.total_cost_usd / rep.scored as f64);
        rep.experimenter_cost_per_scored = Some(exp_cost / rep.scored as f64);
    }
    if rep.promotions > 0 {
        rep.cost_per_promotion = Some(rep.total_cost_usd / rep.promotions as f64);
    }
    rep.restarts = std::fs::read_dir(ws.runs_dir())
        .into_iter()
        .flatten()
        .flatten()
        .flat_map(|e| std::fs::read_dir(e.path()).into_iter().flatten().flatten())
        .filter(|f| f.file_name().to_string_lossy().starts_with("checkpoint-"))
        .count() as u32;
    Ok(rep)
}

fn usd(v: Option<f64>) -> String {
    v.map(|x| format!("${x:.3}")).unwrap_or_else(|| "-".into())
}

/// Compact text report.
pub fn render(rep: &Report) -> String {
    let mut s = format!(
        "tokens for {}: {} runs, ${:.3} total | scored {} → {} per scored exp (experimenter only {}) | promotions {} → {} each | cache-read share {:.0}% | resumes {}, restarts {}\n",
        rep.slug,
        rep.runs.len(),
        rep.total_cost_usd,
        rep.scored,
        usd(rep.cost_per_scored),
        usd(rep.experimenter_cost_per_scored),
        rep.promotions,
        usd(rep.cost_per_promotion),
        rep.cache_share * 100.0,
        rep.resumes,
        rep.restarts
    );
    s.push_str("role          runs  cost     cache%  peak-ctx  calls  wasted (rep/err/reread/orient)\n");
    for (role, e) in &rep.by_role {
        s.push_str(&format!(
            "{role:<13} {:>4}  ${:<7.3} {:>5.0}%  {:>8}  {:>5}  {} = {:.0}% ({}/{}/{}/{})\n",
            e.runs,
            e.cost_usd,
            e.cache_share * 100.0,
            e.peak_context,
            e.tool_calls,
            e.wasted.total(),
            e.wasted_share * 100.0,
            e.wasted.repeat,
            e.wasted.errored,
            e.wasted.reread,
            e.wasted.orientation
        ));
    }
    s.push_str("runs:\n");
    for r in &rep.runs {
        s.push_str(&format!(
            "- {:<28} {:<12} ${:.3} in {} ({:.0}% cached) out {} peak {} calls {} wasted {}\n",
            r.run,
            r.role,
            r.cost_usd,
            r.input_total(),
            r.cache_share() * 100.0,
            r.output,
            r.peak_context,
            r.tool_calls,
            r.wasted.total()
        ));
        for w in &r.wasted_detail {
            s.push_str(&format!("    {w}\n"));
        }
    }
    s.trim_end().to_string()
}

pub fn baseline_path(ws: &Ws) -> PathBuf {
    ws.root.join("tokens_baseline.json")
}

pub fn baseline_of(rep: &Report) -> Option<Baseline> {
    Some(Baseline { cost_per_scored: rep.cost_per_scored?, cache_share: rep.cache_share })
}

/// Regression check: fails if cost per scored experiment rose > 20% or the cache-read share
/// fell > 5 points against the baseline.
pub fn check_regression(rep: &Report, base: &Baseline) -> std::result::Result<(), Vec<String>> {
    let mut v = vec![];
    match rep.cost_per_scored {
        Some(c) if c > base.cost_per_scored * 1.2 => v.push(format!("cost per scored experiment ${c:.3} is more than 20% above the baseline ${:.3}", base.cost_per_scored)),
        None => v.push("no scored experiments to measure".into()),
        _ => {}
    }
    if rep.cache_share < base.cache_share - 0.05 {
        v.push(format!("cache-read share {:.1}% fell more than 5 points below the baseline {:.1}%", rep.cache_share * 100.0, base.cache_share * 100.0));
    }
    if v.is_empty() { Ok(()) } else { Err(v) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_transcripts_reproduce_the_measurements() {
        // The baseline runs measured in docs/token-efficiency.md. Later runs in the live
        // workspace are ignored, so the test doesn't break as the workspace grows.
        const BASELINE: &[&str] = &["e0001/r0", "e0002/r0", "e0004/r0", "e0005/r0", "strategist-20261128-060812", "auditor-20261128-061052"];
        let root = crate::facts::tests::real_root();
        if !root.join("runs").exists() {
            eprintln!("skip: no real titanic runs");
            return;
        }
        let ws = Ws { slug: "titanic".into(), root };
        let rep = collect(&ws).unwrap();
        let runs: Vec<&RunMetrics> = rep.runs.iter().filter(|r| BASELINE.contains(&r.run.as_str())).collect();
        if runs.len() != BASELINE.len() {
            eprintln!("skip: baseline runs not all present ({} of {})", runs.len(), BASELINE.len());
            return;
        }
        let ex: Vec<&&RunMetrics> = runs.iter().filter(|r| r.role == "experimenter").collect();
        // docs/token-efficiency.md: experimenters 72-87% cache-read, strategist 81%, auditor 47%.
        for r in &ex {
            assert!((0.70..=0.88).contains(&r.cache_share()), "{}: {}", r.run, r.cache_share());
            assert!((0.04..=0.085).contains(&r.cost_usd) && (10_000..=15_500).contains(&r.peak_context), "{}", r.run);
        }
        let st = runs.iter().find(|r| r.role == "strategist").unwrap();
        let au = runs.iter().find(|r| r.role == "auditor").unwrap();
        assert!((st.cache_share() - 0.81).abs() < 0.01 && (st.cost_usd - 0.295).abs() < 0.002 && st.peak_context > 21_000 && st.peak_context < 23_000);
        assert!((au.cache_share() - 0.47).abs() < 0.01 && (au.cost_usd - 0.058).abs() < 0.002);
        // 38% of experimenter calls wasted (5 of 13); strategist 5 orientation calls + 2 errored of 11.
        let calls: u32 = ex.iter().map(|r| r.tool_calls).sum();
        let wasted: u32 = ex.iter().map(|r| r.wasted.total()).sum();
        assert_eq!((calls, wasted), (13, 5));
        assert_eq!(ex.iter().map(|r| r.wasted.reread).sum::<u32>(), 2, "two parent re-reads");
        assert_eq!((st.tool_calls, st.wasted.orientation, st.wasted.errored), (11, 5, 2));
        let txt = render(&rep);
        assert!(txt.contains("per scored exp") && txt.contains("strategist"));
        // Regression check against its own baseline passes; a worse run fails.
        let base = baseline_of(&rep).unwrap();
        assert!(check_regression(&rep, &base).is_ok());
        let mut worse = rep.clone();
        worse.cost_per_scored = Some(base.cost_per_scored * 1.25);
        worse.cache_share = base.cache_share - 0.06;
        assert_eq!(check_regression(&worse, &base).unwrap_err().len(), 2);
    }

    #[test]
    fn roles_from_run_dirs() {
        assert_eq!(role_of("e0005/r0"), ("experimenter".into(), Some("e0005".into())));
        assert_eq!(role_of("strategist-20261128-060812").0, "strategist");
        assert_eq!(role_of("strategist_fresh-20261128-060812").0, "strategist_fresh");
        assert_eq!(role_of("auditor-1").0, "auditor");
        assert_eq!(role_of("adapter_author-20261206-090715").0, "adapter_author");
        assert_eq!(role_of("interviewer-20261130-171514768").0, "interviewer");
        assert_eq!(role_of("kickoff").0, "other");
        assert_eq!(role_of("x-y").0, "other");
    }
}
