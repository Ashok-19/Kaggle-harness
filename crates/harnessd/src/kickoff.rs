//! `hk new <competition URL|slug>`: kickoff (docs/serve-kickoff.md B, P0 + P1).
//!
//! Flow: the user's goals text → onboarding facts (onboard.rs) → an interview of at most
//! [`MAX_ROUNDS`] rounds × [`MAX_QUESTIONS`] multiple-choice questions (Opus, no tools, one fresh
//! `claude -p` per round, transcript kept by the harness) → the approval draft (contract, CV
//! scheme, plan v1, directions, seed ideas) → one `kickoff` gate. Approval writes the directions
//! and seed ideas; the supervisor then starts the loop, without a first strategist run.
//!
//! Code owns the coverage checklist, the question filters, the caps, the plan v1 checks and the
//! direction caps. The model drafts candidates and questions and classifies the user's words; it
//! never rewrites them. All state is in `<ws>/kickoff/` so a kickoff survives restarts.
//!
//! [`rpc`] is the control-socket entry point (`kickoff.*`, `directions.*`).

use crate::model::*;
use crate::onboard::{self, Facts, Field, Tag};
use crate::paths::{self, Ws};
use crate::store;
use anyhow::{bail, Context, Result};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::time::Duration;

pub const MAX_ROUNDS: u32 = 5;
pub const MAX_QUESTIONS: usize = 4;
pub const MAX_SEED_IDEAS: usize = 5;
pub const BET_MAX_WORDS: usize = 120;
pub const REVIEW_MAX_DAYS: i64 = 7;
pub const INTERVIEWER_SYSTEM: &str = include_str!("../../../prompts/interviewer.md");

/// The coverage checklist (owned by code). `cv` applies only when the probe flags time/group ambiguity.
pub const COVERAGE: &[(&str, &str)] = &[
    ("ambition", "what result the user is after (target)"),
    ("gpu_budget", "Kaggle GPU hours per week this competition may use"),
    ("autonomy_risk", "automatic LB probes, submission reserve, risk appetite"),
    ("external_data", "external data and pretrained models"),
    ("public_code", "how public notebooks may be used"),
    ("cv", "validation scheme (the probe flagged time or group structure)"),
    ("hidden_test", "hidden test row count (code competitions whose pages don't say; the package rehearsal projects runtime from it)"),
    ("hypotheses", "the user's own hypotheses to test"),
    ("no_gos", "hard no-gos"),
];

/// Values on the approval screen the user always confirms.
pub const ALWAYS_CONFIRM: &[&str] = &["metric", "direction", "cv", "external_data", "public_code", "auto_lb_probe", "max_probes_per_day", "submission_reserve", "gpu_hours_week", "target", "hidden_rows", "exclude_features"];

/// Exclusion questions code may add (docs/ontology.md): at most this many, only for a column that
/// alone separates train from test (adversarial AUC and share below) with no page quote settling it.
pub const MAX_EXCLUSION_QUESTIONS: usize = 2;
const EXCL_ADV_AUC: f64 = 0.8;
const EXCL_TOP_SHARE: f64 = 0.25;

/// Code-made exclusion questions for round 1: "keep it" is recommended, so an unanswered question
/// changes nothing. Pure.
pub fn exclusion_questions(facts: &Facts) -> Vec<Question> {
    let Some(adv) = facts.probe.as_ref().and_then(|p| p.get("adversarial")) else { return vec![] };
    let auc = adv.get("auc").and_then(|x| x.as_f64()).unwrap_or(0.0);
    if auc < EXCL_ADV_AUC {
        return vec![];
    }
    let settled: Vec<String> = facts.get("exclude_features").and_then(|f| f.value.as_array().cloned()).unwrap_or_default().iter().filter_map(|e| e["column"].as_str().map(String::from)).collect();
    let mut skip: Vec<String> = vec![facts.s("id_col"), facts.s("cv_time_col"), facts.s("cv_group_col")];
    // Time and group columns separate train from test by design (test comes later, other groups):
    // not a question. The probe's candidates, and names that read as a time index.
    if let Some(p) = facts.probe.as_ref() {
        for c in p.pointer("/train/time_cols").and_then(|x| x.as_array()).into_iter().flatten().chain(p.get("group_candidates").and_then(|x| x.as_array()).into_iter().flatten()) {
            if let Some(n) = c["col"].as_str() {
                skip.push(n.to_string());
            }
        }
    }
    let timeish = |c: &str| {
        let l = c.to_lowercase();
        l.split(|ch: char| !ch.is_alphanumeric()).any(|w| matches!(w, "date" | "time" | "timestamp" | "ts" | "week" | "weekofyear" | "month" | "day" | "year" | "period" | "step" | "epoch" | "hour" | "quarter"))
    };
    skip.extend(facts.get("target_cols").and_then(|f| f.value.as_array().cloned()).unwrap_or_default().iter().filter_map(|v| v.as_str().map(String::from)));
    let meaning = |col: &str| -> Option<String> {
        facts.get("data_dictionary").and_then(|f| f.value.as_array().cloned()).unwrap_or_default().iter().find(|e| e["name"] == col).and_then(|e| e["meaning"].as_str().map(String::from))
    };
    let mut out = vec![];
    for t in adv.get("top").and_then(|x| x.as_array()).into_iter().flatten() {
        let (Some(col), Some(share)) = (t.get(0).and_then(|x| x.as_str()), t.get(1).and_then(|x| x.as_f64())) else { continue };
        if share < EXCL_TOP_SHARE || col.is_empty() || timeish(col) || skip.iter().any(|s| s == col) || settled.iter().any(|s| s == col) || !valid_param("exclude_feature", col) {
            continue;
        }
        let what = meaning(col).map(|m| format!(" The pages describe it as: {}.", clip(&m, 100))).unwrap_or_default();
        out.push(Question {
            id: format!("r1x{}", out.len() + 1),
            coverage: format!("exclusion:{col}"),
            text: format!("`{col}` alone separates train from test (train-vs-test AUC {auc:.2}, {:.0}% of the signal).{what} Is it known at the moment you'd predict?", share * 100.0),
            options: vec![
                Opt { key: "a".into(), label: "Yes, known when predicting: keep it".into(), selects: format!("param:keep_feature={col}") },
                Opt { key: "b".into(), label: "No, recorded later or not available: exclude it".into(), selects: format!("param:exclude_feature={col}") },
            ],
            recommended: "a".into(),
        });
        if out.len() >= MAX_EXCLUSION_QUESTIONS {
            break;
        }
    }
    out
}

pub fn clip(s: &str, n: usize) -> String {
    let flat = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= n {
        flat
    } else {
        format!("{}…", flat.chars().take(n.saturating_sub(1)).collect::<String>())
    }
}

// ---------------------------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Opt {
    pub key: String,
    pub label: String,
    pub selects: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Question {
    pub id: String,
    pub coverage: String,
    pub text: String,
    pub options: Vec<Opt>,
    pub recommended: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Candidate {
    pub id: String,
    pub bet: String,
    #[serde(default)]
    pub family: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Answer {
    pub qid: String,
    pub coverage: String,
    /// The option key, or the user's own words.
    pub value: String,
    /// The chosen option's `selects`; None for a free-text answer.
    #[serde(default)]
    pub selects: Option<String>,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub recommended: bool,
    /// The user's note on this question (their words, verbatim).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Onboarding,
    NeedsEntry,
    Interview,
    Drafting,
    Draft,
    Approved,
    Rejected,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Cov {
    /// open | resolved | n/a
    pub status: String,
    #[serde(default)]
    pub by: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct KState {
    pub slug: String,
    pub competition: String,
    pub user_text: String,
    pub stage: Stage,
    pub round: u32,
    #[serde(default = "max_rounds_default")]
    pub max_rounds: u32,
    /// Open questions of the current round.
    #[serde(default)]
    pub questions: Vec<Question>,
    #[serde(default)]
    pub answers: Vec<Answer>,
    #[serde(default)]
    pub candidates: Vec<Candidate>,
    #[serde(default)]
    pub coverage: BTreeMap<String, Cov>,
    #[serde(default)]
    pub converged: bool,
    #[serde(default)]
    pub go: bool,
    /// Why the interview ended.
    #[serde(default)]
    pub stop_reason: Option<String>,
    #[serde(default)]
    pub gate: Option<String>,
    /// Token usage by role (interviewer rounds, draft, extractor).
    #[serde(default)]
    pub usage: BTreeMap<String, Usage>,
    #[serde(default)]
    pub notes: Vec<String>,
    #[serde(default)]
    pub error: Option<String>,
    pub updated: chrono::DateTime<chrono::Utc>,
}

fn max_rounds_default() -> u32 {
    MAX_ROUNDS
}

#[cfg(test)]
thread_local! {
    /// Tests: the harness home for this thread (HK_HOME is process-wide and tests run in parallel).
    pub static TEST_HOME: std::cell::RefCell<Option<PathBuf>> = std::cell::RefCell::new(None);
}

pub fn ws_for(slug: &str) -> Result<Ws> {
    paths::validate_slug(slug)?;
    #[cfg(test)]
    if let Some(h) = TEST_HOME.with(|t| t.borrow().clone()) {
        return Ok(Ws { slug: slug.to_string(), root: h.join("comps").join(slug) });
    }
    Ok(Ws { slug: slug.to_string(), root: Ws::path_for(slug) })
}

/// An existing (contract-bearing) workspace.
fn ws_open(slug: &str) -> Result<Ws> {
    let ws = ws_for(slug)?;
    if !ws.comp_json().exists() {
        bail!("no competition workspace '{slug}'");
    }
    Ok(ws)
}

pub fn dir(ws: &Ws) -> PathBuf {
    onboard::kickoff_dir(ws)
}
fn state_path(ws: &Ws) -> PathBuf {
    dir(ws).join("state.json")
}
pub fn transcript_path(ws: &Ws) -> PathBuf {
    dir(ws).join("transcript.jsonl")
}
pub fn draft_path(ws: &Ws) -> PathBuf {
    dir(ws).join("draft.json")
}
pub fn toml_path(ws: &Ws) -> PathBuf {
    dir(ws).join("kickoff.toml")
}
/// Onboarding progress lines (`kickoff.progress`), kept so they survive a restart.
pub fn progress_path(ws: &Ws) -> PathBuf {
    dir(ws).join("progress.jsonl")
}

fn tag_key(t: Tag) -> &'static str {
    match t {
        Tag::Fact => "fact",
        Tag::Inferred => "inferred",
        Tag::Answer => "answer",
        Tag::Default => "default",
        Tag::Ask => "ask",
    }
}

/// A progress line as data: onboarding formats contract items as `key: value [tag; evidence]`.
pub fn progress_record(key: &str, line: &str) -> hk_proto::KickoffProgress {
    let mut r = hk_proto::KickoffProgress { ts: now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true), key: key.into(), line: line.into(), ..Default::default() };
    if let (Some(body), true) = (line.strip_prefix(&format!("{key}: ")), line.ends_with(']')) {
        for t in [Tag::Fact, Tag::Inferred, Tag::Answer, Tag::Default, Tag::Ask] {
            let pat = format!(" [{}; ", t.word());
            if let Some(i) = body.rfind(&pat) {
                r.value = Some(body[..i].to_string());
                r.tag = Some(tag_key(t).into());
                r.evidence = Some(body[i + pat.len()..body.len() - 1].to_string());
                break;
            }
        }
    }
    r
}

/// Stored progress lines, oldest first.
pub fn progress(ws: &Ws) -> Vec<hk_proto::KickoffProgress> {
    let rows: Vec<hk_proto::KickoffProgress> = store::read_jsonl(&progress_path(ws)).unwrap_or_default();
    rows.into_iter()
        .map(|r| if r.tag.is_some() { r } else { hk_proto::KickoffProgress { ts: r.ts.clone(), ..progress_record(&r.key, &r.line) } })
        .collect()
}

pub fn load_state(ws: &Ws) -> Result<Option<KState>> {
    let p = state_path(ws);
    if !p.exists() {
        return Ok(None);
    }
    Ok(Some(store::load_json(&p)?))
}

pub fn save_state(ws: &Ws, st: &mut KState) -> Result<()> {
    st.updated = now();
    paths::ensure_dir(&dir(ws))?;
    store::save_json(&state_path(ws), st)
}

fn log_transcript(ws: &Ws, row: Value) -> Result<()> {
    paths::ensure_dir(&dir(ws))?;
    let mut row = row;
    row["ts"] = json!(now());
    store::append_jsonl(&transcript_path(ws), &row)
}

// ---------------------------------------------------------------------------------------------
// Push events (kickoff.progress / kickoff.questions / kickoff.draft) for the app and the CLI
// ---------------------------------------------------------------------------------------------

pub type Sink = Box<dyn Fn(&str, &str, &Value) + Send + Sync>;
static SINKS: std::sync::Mutex<Vec<Sink>> = std::sync::Mutex::new(Vec::new());

/// Register a listener for `(slug, kind, data)` push events.
pub fn subscribe(f: Sink) {
    SINKS.lock().unwrap_or_else(|e| e.into_inner()).push(f);
}

fn push(ws: &Ws, kind: &str, data: Value) {
    let mut data = data;
    if kind == "kickoff.progress" {
        let r = progress_record(data["key"].as_str().unwrap_or(""), data["line"].as_str().unwrap_or(""));
        let _ = paths::ensure_dir(&dir(ws)).and_then(|_| store::append_jsonl(&progress_path(ws), &r));
        data = serde_json::to_value(&r).unwrap_or(data);
    }
    for f in SINKS.lock().unwrap_or_else(|e| e.into_inner()).iter() {
        f(&ws.slug, kind, &data);
    }
    let _ = crate::ops::event(ws, kind, data);
}

// ---------------------------------------------------------------------------------------------
// No-tool model calls (interviewer, extractor): JSON out
// ---------------------------------------------------------------------------------------------

/// The first JSON object in a reply (code fences and surrounding prose tolerated).
pub fn extract_json(text: &str) -> Option<Value> {
    let t = text.trim();
    if let Ok(v @ Value::Object(_)) = serde_json::from_str::<Value>(t) {
        return Some(v);
    }
    let b = t.as_bytes();
    let mut start = None;
    let (mut depth, mut in_str, mut esc) = (0i32, false, false);
    for (i, &c) in b.iter().enumerate() {
        if in_str {
            match c {
                _ if esc => esc = false,
                b'\\' => esc = true,
                b'"' => in_str = false,
                _ => {}
            }
            continue;
        }
        match c {
            b'"' if start.is_some() => in_str = true,
            b'{' => {
                if start.is_none() {
                    start = Some(i);
                }
                depth += 1;
            }
            b'}' if start.is_some() => {
                depth -= 1;
                if depth == 0 {
                    if let Ok(v @ Value::Object(_)) = serde_json::from_str::<Value>(&t[start.unwrap()..=i]) {
                        return Some(v);
                    }
                    start = None;
                }
            }
            _ => {}
        }
    }
    None
}

#[cfg(test)]
thread_local! {
    /// Tests: canned replies by role instead of `claude -p`.
    pub static MOCK: std::cell::RefCell<Option<Box<dyn FnMut(&str, &str) -> String>>> = std::cell::RefCell::new(None);
}

/// Answers every hook call of a no-tool worker with a one-line reminder (no harness state).
async fn stub_socket(socket: PathBuf) -> Result<tokio::task::JoinHandle<()>> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    if let Some(d) = socket.parent() {
        paths::ensure_dir(d)?;
    }
    let _ = std::fs::remove_file(&socket);
    let l = tokio::net::UnixListener::bind(&socket).with_context(|| format!("bind {}", socket.display()))?;
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(tokio::spawn(async move {
        while let Ok((s, _)) = l.accept().await {
            tokio::spawn(async move {
                let (rd, mut wr) = s.into_split();
                let mut line = String::new();
                let _ = tokio::time::timeout(Duration::from_secs(10), tokio::io::BufReader::new(rd).read_line(&mut line)).await;
                let r = json!({"ok": true, "text": "KICKOFF: reply with the single JSON object the brief asks for, nothing else."}).to_string() + "\n";
                let _ = wr.write_all(r.as_bytes()).await;
            });
        }
    }))
}

/// One `claude -p` with no tools and no MCP tools inside the worker jail; the reply's JSON
/// object (the result's `structured_output` if present, else strict JSON-in-text). A reply
/// without JSON gets one retry; then None.
pub async fn ask_json(ws: &Ws, role: &str, system: &str, prompt: &str) -> Result<(Option<Value>, Usage)> {
    #[cfg(test)]
    {
        let r = MOCK.with(|m| m.borrow_mut().as_mut().map(|f| f(role, prompt)));
        if let Some(text) = r {
            let mut v = extract_json(&text);
            if v.is_none() {
                let again = MOCK.with(|m| m.borrow_mut().as_mut().map(|f| f(role, prompt))).unwrap_or_default();
                v = extract_json(&again);
            }
            return Ok((v, Usage { input_tokens: 100, output_tokens: 50, turns: 1, ..Default::default() }));
        }
    }
    let mut total = Usage::default();
    let mut p = prompt.to_string();
    // Kickoff runs before the competition exists: global defaults only (roles.rs).
    let rc = crate::roles::resolve(crate::roles::kickoff_role(role), None).cfg;
    for attempt in 0..2 {
        let o = run_no_tool(ws, role, &rc.model, &rc.effort, system, &p).await?;
        total.add(&o.usage);
        if let Some(v) = structured_output(&o.transcript).or_else(|| extract_json(&o.result_text)) {
            return Ok((Some(v), total));
        }
        if attempt == 0 {
            p = format!("{prompt}\n\nYour previous reply was not one valid JSON object. Reply with the JSON object only.");
        }
    }
    Ok((None, total))
}

fn structured_output(transcript: &std::path::Path) -> Option<Value> {
    let t = std::fs::read_to_string(transcript).ok()?;
    t.lines().rev().filter_map(|l| serde_json::from_str::<Value>(l).ok()).find(|v| v["type"] == "result").and_then(|v| v.get("structured_output").cloned()).filter(|v| v.is_object())
}

async fn run_no_tool(ws: &Ws, role: &str, model: &str, effort: &str, system: &str, prompt: &str) -> Result<crate::engine::WorkerOutcome> {
    let tag = format!("{role}-{}", now().format("%Y%m%d-%H%M%S%3f"));
    let run_dir = ws.runs_dir().join(&tag);
    paths::ensure_dir(&run_dir)?;
    let socket = paths::runtime_dir().join(format!("{}-{tag}.sock", ws.slug));
    let handle = stub_socket(socket.clone()).await?;
    let spec = crate::engine::WorkerSpec {
        role: role.into(),
        model: model.into(),
        effort: effort.into(),
        system_prompt: system.to_string(),
        prompt: prompt.to_string(),
        tools: vec![],
        mcp_tools: vec![],
        max_turns: 2,
        cwd: run_dir.clone(),
        writable: vec![],
        readonly: paths::home_ro_allowlist(),
        hidden: vec![paths::home_dir()],
        socket: socket.clone(),
        resume: None,
        run_dir,
        timeout: Duration::from_secs(10 * 60),
        hook_exe: crate::engine::hook_exe()?,
        limits: None,
    };
    // G24: kickoff calls go through the usage governor like every other Claude call (the
    // reading they produce is saved account-wide by the engine).
    if let Some((secs, why)) = crate::usage::claude_wait() {
        handle.abort();
        let _ = std::fs::remove_file(&socket);
        bail!("the usage governor holds Claude calls ({why}); the kickoff continues in about {} min (press Resume or wait for the service to retry)", secs.div_ceil(60));
    }
    let _slot = crate::daemon::acquire_slot(&ws.slug, "kickoff").await?;
    let r = crate::engine::run_worker(&spec).await;
    handle.abort();
    let _ = std::fs::remove_file(&socket);
    let o = r?;
    if let Some(v) = &o.init_violation {
        bail!("{role} failed the fail-closed init check: {v}");
    }
    if let Some(p) = &o.preempted {
        bail!("{role} was paused so your apps had memory ({p}); the kickoff continues on retry (press Resume or wait for the service)");
    }
    if o.is_error && o.result_text.trim().is_empty() {
        bail!("{role} ended with {} and no reply", o.subtype);
    }
    store::append_jsonl(&dir(ws).join("usage.jsonl"), &json!({"ts": now(), "role": role, "model": model, "usage": o.usage, "subtype": o.subtype}))?;
    Ok(o)
}

// ---------------------------------------------------------------------------------------------
// Coverage and question filters (code-owned)
// ---------------------------------------------------------------------------------------------

pub fn init_coverage(facts: &Facts) -> BTreeMap<String, Cov> {
    COVERAGE
        .iter()
        .map(|(k, _)| {
            let code = facts.get("code_competition").map(|x| x.value == json!(true)).unwrap_or(false);
            let hidden_known = facts.get("hidden_rows").map(|x| x.tag != Tag::Ask && x.value.as_u64().unwrap_or(0) > 0).unwrap_or(false);
            let c = if *k == "cv" && facts.cv_flags.is_empty() && facts.get("cv").map(|x| x.tag != Tag::Ask).unwrap_or(true) {
                Cov { status: "n/a".into(), by: "the probe found no time or group ambiguity".into() }
            } else if *k == "hidden_test" && (!code || hidden_known) {
                Cov { status: "n/a".into(), by: if code { "the pages give the hidden test size".into() } else { "not a code competition".into() } }
            } else {
                Cov { status: "open".into(), by: String::new() }
            };
            (k.to_string(), c)
        })
        .collect()
}

/// Known plan parameters (`param:<key>=<value>`) and their checks.
pub fn valid_param(key: &str, val: &str) -> bool {
    let v = val.trim();
    match key {
        "target" | "hypotheses" | "no_go" => !v.is_empty() && v.chars().count() <= 120,
        "gpu_hours_week" => v.parse::<f64>().map(|x| (0.0..=60.0).contains(&x)).unwrap_or(false),
        "auto_lb_probe" => matches!(v, "true" | "false"),
        "submission_reserve" => v.parse::<u32>().map(|x| x <= 10).unwrap_or(false),
        "external_data" => matches!(v, "none" | "allowlist"),
        "public_code" => matches!(v, "ideas_only" | "ensemble_allowed"),
        "cv" => crate::cv::Scheme::parse(v).is_some(),
        "cv_time_col" | "cv_group_col" | "exclude_feature" | "keep_feature" => !v.is_empty() && v.chars().count() <= 80,
        "hidden_rows" => v.replace(',', "").parse::<u64>().map(|x| (1..=1_000_000_000).contains(&x)).unwrap_or(false),
        "risk" => matches!(v, "conservative" | "balanced" | "bold"),
        _ => false,
    }
}

/// Is `selects` well formed: `cand:<id>` of a known candidate, or a valid `param:<k>=<v>`.
pub fn valid_selects(s: &str, cands: &[Candidate]) -> bool {
    if let Some(c) = s.strip_prefix("cand:") {
        return cands.iter().any(|x| x.id == c.trim());
    }
    if let Some(p) = s.strip_prefix("param:") {
        if let Some((k, v)) = p.split_once('=') {
            return valid_param(k.trim(), v);
        }
    }
    false
}

fn endgame(t: &str) -> bool {
    let l = t.to_lowercase();
    ["final submission", "final pick", "final two", "final 2", "endgame", "end game", "shake-up", "shakeup", "shake up", "last week", "private leaderboard pick", "final ensemble"].iter().any(|k| l.contains(k))
}

fn compound(t: &str) -> bool {
    let q = t.matches('?').count();
    q > 1 || t.to_lowercase().contains(" and/or ")
}

/// Parse and filter the interviewer's questions. Drops: options that select nothing known,
/// questions whose options all lead to the same plan, settled coverage items, compound
/// questions, the endgame; caps at [`MAX_QUESTIONS`]. Returns (kept, dropped reasons).
pub fn filter_questions(raw: &Value, round: u32, cov: &BTreeMap<String, Cov>, cands: &[Candidate]) -> (Vec<Question>, Vec<String>) {
    let mut kept: Vec<Question> = vec![];
    let mut dropped = vec![];
    let mut seen_cov: HashSet<String> = HashSet::new();
    for (i, q) in raw.as_array().cloned().unwrap_or_default().iter().enumerate() {
        let text = q.get("text").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
        let coverage = q.get("coverage").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
        let short = clip(&text, 60);
        if text.is_empty() {
            dropped.push(format!("#{}: no text", i + 1));
            continue;
        }
        if coverage != "candidate" && !cov.contains_key(&coverage) {
            dropped.push(format!("\"{short}\": unknown coverage item '{coverage}'"));
            continue;
        }
        if let Some(c) = cov.get(&coverage) {
            if c.status != "open" {
                dropped.push(format!("\"{short}\": '{coverage}' is already {} ({})", c.status, clip(&c.by, 60)));
                continue;
            }
        }
        if coverage == "candidate" && cands.len() < 2 {
            dropped.push(format!("\"{short}\": only one candidate left"));
            continue;
        }
        if compound(&text) {
            dropped.push(format!("\"{short}\": compound question"));
            continue;
        }
        if endgame(&text) {
            dropped.push(format!("\"{short}\": about the endgame"));
            continue;
        }
        if coverage != "candidate" && !seen_cov.insert(coverage.clone()) {
            dropped.push(format!("\"{short}\": a second question on '{coverage}' this round"));
            continue;
        }
        let mut opts: Vec<Opt> = vec![];
        for (j, o) in q.get("options").and_then(|x| x.as_array()).cloned().unwrap_or_default().iter().enumerate() {
            let label = o.get("label").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
            let selects = o.get("selects").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
            if label.is_empty() || !valid_selects(&selects, cands) {
                continue;
            }
            let key = ((b'a' + j as u8) as char).to_string();
            opts.push(Opt { key: o.get("key").and_then(|x| x.as_str()).filter(|k| k.len() == 1).map(String::from).unwrap_or(key), label, selects });
        }
        // Re-key a..d so keys are unique and typeable.
        let old_keys: Vec<String> = opts.iter().map(|o| o.key.clone()).collect();
        for (j, o) in opts.iter_mut().enumerate() {
            o.key = ((b'a' + j as u8) as char).to_string();
        }
        opts.truncate(4);
        let distinct: HashSet<String> = opts.iter().map(|o| o.selects.replace(' ', "").to_lowercase()).collect();
        if opts.len() < 2 || distinct.len() < 2 {
            dropped.push(format!("\"{short}\": all options lead to the same plan"));
            continue;
        }
        if distinct.len() < opts.len() {
            // Keep the first option per distinct plan.
            let mut s = HashSet::new();
            opts.retain(|o| s.insert(o.selects.replace(' ', "").to_lowercase()));
            for (j, o) in opts.iter_mut().enumerate() {
                o.key = ((b'a' + j as u8) as char).to_string();
            }
        }
        let rec_raw = q.get("recommended").and_then(|x| x.as_str()).unwrap_or("");
        let rec = old_keys.iter().position(|k| k == rec_raw).and_then(|p| opts.get(p)).map(|o| o.key.clone()).or_else(|| opts.iter().find(|o| o.key == rec_raw).map(|o| o.key.clone())).unwrap_or_else(|| opts[0].key.clone());
        if kept.len() >= MAX_QUESTIONS {
            dropped.push(format!("\"{short}\": over the {MAX_QUESTIONS}-question cap"));
            continue;
        }
        kept.push(Question { id: format!("r{round}q{}", kept.len() + 1), coverage, text, options: opts, recommended: rec });
    }
    (kept, dropped)
}

fn parse_candidates(v: &Value) -> Vec<Candidate> {
    let mut out: Vec<Candidate> = vec![];
    for c in v.get("candidates").and_then(|x| x.as_array()).cloned().unwrap_or_default() {
        let id = c.get("id").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
        let bet = c.get("bet").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
        if id.is_empty() || bet.is_empty() || out.iter().any(|x| x.id == id) {
            continue;
        }
        out.push(Candidate { id, bet: clip(&bet, 1200), family: c.get("family").and_then(|x| x.as_str()).unwrap_or("").to_string() });
        if out.len() == 3 {
            break;
        }
    }
    out
}

/// Stop conditions, checked by code after every round.
pub fn stop_reason(st: &KState) -> Option<String> {
    if st.go {
        return Some("you said go".into());
    }
    if st.coverage.values().all(|c| c.status != "open") {
        return Some("every checklist item is resolved".into());
    }
    if st.converged {
        return Some("the candidates converged".into());
    }
    if st.round >= st.max_rounds {
        return Some(format!("the {}-round cap", st.max_rounds));
    }
    None
}

// ---------------------------------------------------------------------------------------------
// The interview
// ---------------------------------------------------------------------------------------------

fn transcript_text(st: &KState) -> String {
    if st.answers.is_empty() {
        return "(none yet)".into();
    }
    st.answers
        .iter()
        .map(|a| {
            let note = a.note.as_deref().map(|n| format!("; user's note: \"{n}\"")).unwrap_or_default();
            match &a.selects {
                Some(s) => format!("- {} [{}] → \"{}\" ({s}){}{note}", a.qid, a.coverage, a.label, if a.recommended { " (recommended)" } else { "" }),
                None => format!("- {} [{}] → user wrote: \"{}\"{note}", a.qid, a.coverage, a.value),
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn brief(st: &KState, facts: &Facts, mode: &str, extra: &str) -> String {
    let cov: Vec<String> = COVERAGE
        .iter()
        .map(|(k, what)| {
            let c = &st.coverage[*k];
            format!("- {k} ({what}): {}{}", c.status, if c.by.is_empty() { String::new() } else { format!(" — {}", clip(&c.by, 100)) })
        })
        .collect();
    let cands = if st.candidates.is_empty() {
        "(none yet)".to_string()
    } else {
        st.candidates.iter().map(|c| format!("- {} [{}]: {}", c.id, c.family, c.bet)).collect::<Vec<_>>().join("\n")
    };
    format!(
        "MODE: {mode}. Round {r} of at most {max}. Today: {today}.\n\n{card}\n\nUSER TEXT (verbatim):\n\"\"\"\n{text}\n\"\"\"\n\nCOVERAGE CHECKLIST:\n{cov}\n\
         More params: cv=random|stratified|group|stratified_group|time|group_time (with cv_time_col=<column> / cv_group_col=<column>); \
         hidden_rows=<integer> (coverage `hidden_test`: the hidden test row count of a code competition).\n\nCANDIDATES SO FAR:\n{cands}\n\nTRANSCRIPT:\n{tr}\n{extra}",
        r = st.round + if mode == "round" { 1 } else { 0 },
        max = st.max_rounds,
        today = now().format("%Y-%m-%d"),
        card = onboard::card_text(facts),
        text = if st.user_text.trim().is_empty() { "(nothing)" } else { st.user_text.trim() },
        cov = cov.join("\n"),
        tr = transcript_text(st),
    )
}

/// One interview round: candidates + filtered questions. Ends the interview when no question
/// survives the filters or a stop condition holds.
async fn interview_round(ws: &Ws, st: &mut KState, facts: &Facts) -> Result<()> {
    let b = brief(st, facts, "round", "");
    let (v, u) = ask_json(ws, "interviewer", INTERVIEWER_SYSTEM, &b).await?;
    st.usage.entry(format!("interviewer_r{}", st.round + 1)).or_default().add(&u);
    st.round += 1;
    let v = v.unwrap_or_else(|| {
        st.notes.push(format!("round {}: the interviewer gave no JSON twice; defaults apply", st.round));
        json!({})
    });
    let c = parse_candidates(&v);
    if !c.is_empty() {
        st.candidates = c;
    }
    // Items the user's text already settles, by exact quote.
    for s in v.get("settled_by_text").and_then(|x| x.as_array()).cloned().unwrap_or_default() {
        let item = s.get("item").and_then(|x| x.as_str()).unwrap_or("");
        let quote = s.get("quote").and_then(|x| x.as_str()).unwrap_or("").trim();
        let ok = quote.chars().count() >= 4 && st.user_text.to_lowercase().split_whitespace().collect::<Vec<_>>().join(" ").contains(&quote.to_lowercase().split_whitespace().collect::<Vec<_>>().join(" "));
        if let Some(c) = st.coverage.get_mut(item) {
            if c.status == "open" && ok {
                *c = Cov { status: "resolved".into(), by: format!("your text: \"{}\"", clip(quote, 80)) };
                // An ambition stated in the user's own words becomes the contract target, so it
                // is not silently left at the harness default (seen in the titanic dry run).
                if item == "ambition" && quote.chars().count() <= 120 {
                    st.answers.push(Answer {
                        qid: "text:ambition".into(),
                        coverage: "ambition".into(),
                        value: quote.to_string(),
                        selects: Some(format!("param:target={quote}")),
                        label: "your text".into(),
                        recommended: false,
                        note: None,
                    });
                }
            }
        }
    }
    st.converged = v.get("converged").and_then(|x| x.as_bool()).unwrap_or(false) && st.round >= 1;
    let (mut qs, dropped) = filter_questions(v.get("questions").unwrap_or(&Value::Null), st.round, &st.coverage, &st.candidates);
    // Round 1 also carries code's exclusion questions (usually none), within the same cap.
    if st.round == 1 {
        let extra = exclusion_questions(facts);
        if !extra.is_empty() {
            qs.truncate(MAX_QUESTIONS.saturating_sub(extra.len()));
            qs.extend(extra);
        }
    }
    log_transcript(ws, json!({"kind": "round", "round": st.round, "candidates": st.candidates, "questions": qs, "dropped": dropped, "converged": st.converged}))?;
    if !dropped.is_empty() {
        st.notes.push(format!("round {}: dropped {}", st.round, dropped.join("; ")));
    }
    st.questions = qs;
    if st.questions.is_empty() {
        st.stop_reason = Some(stop_reason(st).unwrap_or_else(|| "no question left after the filters".into()));
    }
    Ok(())
}

/// Record answers for the open questions. `answers` maps a qid or 1-based position to an option
/// key or free text; unanswered questions take the recommendation.
pub fn record_answers(st: &mut KState, answers: &BTreeMap<String, String>, notes: &BTreeMap<String, String>) -> Vec<Answer> {
    let mut out = vec![];
    for (i, q) in st.questions.iter().enumerate() {
        let pick = |m: &BTreeMap<String, String>| m.get(&q.id).or_else(|| m.get(&(i + 1).to_string())).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        let given = pick(answers);
        let note = pick(notes);
        let mut a = match given {
            None => {
                let o = q.options.iter().find(|o| o.key == q.recommended).unwrap_or(&q.options[0]);
                Answer { qid: q.id.clone(), coverage: q.coverage.clone(), value: o.key.clone(), selects: Some(o.selects.clone()), label: o.label.clone(), recommended: true, note: None }
            }
            Some(v) => match q.options.iter().find(|o| o.key.eq_ignore_ascii_case(&v)) {
                Some(o) => Answer { qid: q.id.clone(), coverage: q.coverage.clone(), value: o.key.clone(), selects: Some(o.selects.clone()), label: o.label.clone(), recommended: o.key == q.recommended, note: None },
                None => Answer { qid: q.id.clone(), coverage: q.coverage.clone(), value: v.clone(), selects: None, label: String::new(), recommended: false, note: None },
            },
        };
        a.note = note;
        if let Some(c) = st.coverage.get_mut(&q.coverage) {
            *c = Cov { status: "resolved".into(), by: format!("answer {}", q.id) };
        }
        // A candidate choice keeps only the chosen candidate.
        if let Some(cid) = a.selects.as_deref().and_then(|s| s.strip_prefix("cand:")) {
            st.candidates.retain(|c| c.id == cid);
        }
        out.push(a);
    }
    st.answers.extend(out.clone());
    st.questions.clear();
    out
}

// ---------------------------------------------------------------------------------------------
// Draft: contract, CV, plan v1, directions, seed ideas
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct DraftDirection {
    pub text: String,
    pub class: DirClass,
    #[serde(default)]
    pub compiled: Value,
    #[serde(default)]
    pub enforcement: String,
}

impl Default for DirClass {
    fn default() -> Self {
        DirClass::Preference
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Draft {
    pub slug: String,
    pub competition: String,
    pub contract: BTreeMap<String, Field>,
    pub plan: Plan,
    pub phase: String,
    pub directions: Vec<DraftDirection>,
    pub seed_ideas: Vec<IdeaDraft>,
    #[serde(default)]
    pub plan_errors: Vec<String>,
    #[serde(default)]
    pub warnings: Vec<String>,
    /// Approval is refused while any of these hold (unsupported scorer, a required field unknown).
    #[serde(default)]
    pub blockers: Vec<String>,
}

/// The user's text split into directions, verbatim (lines, then sentences; bullets dropped).
pub fn split_directions(text: &str) -> Vec<String> {
    let bullet = regex::Regex::new(r"^\s*(?:[-*•]+|\d+[.)])\s*").unwrap();
    let mut out = vec![];
    for line in text.lines() {
        let l = bullet.replace(line, "").to_string();
        for s in crate::metrics::sentences(&l) {
            let s = s.trim();
            if s.chars().filter(|c| c.is_alphanumeric()).count() >= 3 {
                out.push(s.to_string());
            }
        }
    }
    out
}

/// Plan v1 checks: bet ≤ 120 words; kill criterion = metric + threshold + date; review date
/// ≤ 7 days out; phase Baseline or Explore.
pub fn check_plan(p: &Plan, phase: &str, metric: &str, today: NaiveDate) -> Vec<String> {
    let mut e = vec![];
    let words = p.bet.split_whitespace().count();
    if words == 0 {
        e.push("the bet is empty".into());
    } else if words > BET_MAX_WORDS {
        e.push(format!("the bet has {words} words (max {BET_MAX_WORDS})"));
    }
    let kc = p.kill_criterion.to_lowercase();
    let date_re = regex::Regex::new(r"\d{4}-\d{2}-\d{2}").unwrap();
    let names: Vec<String> = std::iter::once(metric.to_lowercase()).chain(crate::metrics::by_name(metric).map(|m| m.aliases.iter().map(|a| a.to_string()).collect::<Vec<_>>()).unwrap_or_default()).collect();
    // An adapter competition's metric is named by its adapter later: no name to require yet.
    if !metric.is_empty() && !names.iter().any(|n| !n.is_empty() && kc.contains(n.as_str())) {
        e.push(format!("the kill criterion must name the metric ({metric})"));
    }
    let without_dates = date_re.replace_all(&kc, " ");
    if !regex::Regex::new(r"\d+(\.\d+)?").unwrap().is_match(&without_dates) {
        e.push("the kill criterion needs a numeric threshold".into());
    }
    if !date_re.is_match(&kc) {
        e.push("the kill criterion needs a date (YYYY-MM-DD)".into());
    }
    match p.review_at.as_deref().and_then(|d| NaiveDate::parse_from_str(d.get(..10).unwrap_or(d), "%Y-%m-%d").ok()) {
        None => e.push("review_at must be a date YYYY-MM-DD".into()),
        Some(d) => {
            let days = (d - today).num_days();
            if !(0..=REVIEW_MAX_DAYS).contains(&days) {
                e.push(format!("the review date {d} is {days} days out (must be 0..{REVIEW_MAX_DAYS})"));
            }
        }
    }
    if !matches!(phase.to_lowercase().as_str(), "baseline" | "explore") {
        e.push(format!("phase '{phase}' is not allowed for plan v1 (baseline or explore)"));
    }
    e
}

fn default_plan(facts: &Facts, today: NaiveDate) -> (Plan, String) {
    let metric = facts.s("metric");
    let review = (today + chrono::Duration::days(REVIEW_MAX_DAYS)).format("%Y-%m-%d").to_string();
    let task = facts.s("task");
    let cv = facts.s("cv");
    (
        Plan {
            bet: format!("Baseline: a {task} gradient-boosted tree model (LightGBM) on the raw columns with simple categorical encodings, validated on the harness {cv} holdout; establish the first holdout score and one CV/LB transfer point, then explore other families."),
            champion_family: "gbdt".into(),
            kill_criterion: format!("holdout {metric} gain below 0.002 over the first baseline by {review}"),
            review_at: Some(review),
        },
        "baseline".into(),
    )
}

fn apply_param(contract: &mut BTreeMap<String, Field>, sel: &str, qid: &str, label: &str) {
    let Some((k, v)) = sel.strip_prefix("param:").and_then(|p| p.split_once('=')) else { return };
    let (k, v) = (k.trim(), v.trim());
    if matches!(k, "exclude_feature" | "keep_feature") {
        // Handled as a list in `build_contract`.
        return;
    }
    let value = match k {
        "gpu_hours_week" => v.parse::<f64>().map(|x| json!(x)).unwrap_or(json!(v)),
        "auto_lb_probe" => json!(v == "true"),
        "submission_reserve" => v.parse::<u64>().map(|x| json!(x)).unwrap_or(json!(v)),
        "hidden_rows" => v.replace(',', "").parse::<u64>().map(|x| json!(x)).unwrap_or(json!(v)),
        "no_go" => json!(v),
        _ => json!(v),
    };
    let key = if k == "no_go" { "no_gos" } else { k };
    contract.insert(key.to_string(), Field::new(value, Tag::Answer, format!("{qid}: \"{}\"", clip(label, 80))));
}

/// The contract fields, each tagged fact / inferred / your answer / default.
pub fn build_contract(facts: &Facts, st: &KState) -> BTreeMap<String, Field> {
    let mut c: BTreeMap<String, Field> = BTreeMap::new();
    let fact = |k: &str| facts.get(k).cloned();
    c.insert("competition".into(), Field::new(json!(facts.competition), Tag::Fact, "the competition you named"));
    for k in [
        "metric", "direction", "task", "scorer", "id_col", "target_cols", "train_file", "test_file", "sample_submission", "daily_submission_cap", "entry_deadline", "merger_deadline", "public_code", "cv", "code_competition", "internet",
        // docs/mechanics.md: the CV scheme's columns and mimic score, the Code Requirements contract.
        "cv_time_col", "cv_group_col", "cv_mimic", "cv_offered", "adversarial_auc", "code_cpu_limit_h", "code_gpu_limit_h", "code_internet", "code_output_file", "code_gateway", "hidden_rows",
        // V2 (lbtrust.rs): the public LB's share of the test data, only when a page quotes it.
        "public_share",
    ] {
        if let Some(f) = fact(k) {
            c.insert(k.into(), f);
        }
    }
    match fact("final_deadline").or_else(|| fact("deadline")) {
        Some(f) => c.insert("final_deadline".into(), f),
        None => c.insert("final_deadline".into(), Field::new(Value::Null, Tag::Ask, "no deadline found")),
    };
    let d = |v: Value, why: &str| Field::new(v, Tag::Default, why);
    c.insert("holdout_frac".into(), d(json!(0.2), "harness default"));
    c.insert("n_folds".into(), d(json!(5), "harness default"));
    c.insert("submission_reserve".into(), d(json!(1), "harness default: 1 submission a day stays yours"));
    c.insert("auto_lb_probe".into(), d(json!(true), "harness default: audited new champions are probed within the budget"));
    c.insert("target".into(), d(json!("top-3 on the private leaderboard"), "harness default"));
    let tabular = facts.s("modality") == "tabular";
    c.insert("gpu_hours_week".into(), if tabular { d(json!(0.0), "tabular data: CPU kernels only") } else { Field::new(json!(10.0), Tag::Default, "non-tabular data: a third of the weekly Kaggle GPU quota") });
    // Code competitions: an unknown hidden test size is asked at kickoff (user decision 2026-11-29).
    if facts.get("code_competition").map(|x| x.value == json!(true)).unwrap_or(false) && !c.get("hidden_rows").map(|f| f.value.as_u64().unwrap_or(0) > 0).unwrap_or(false) {
        c.insert("hidden_rows".into(), Field::new(Value::Null, Tag::Ask, "the pages don't say how many rows the hidden test has: answer the kickoff question or fill it in on the kickoff screen"));
    }
    let ext_default = match facts.s("external_data_rules").as_str() {
        "not_allowed" => Field::new(json!("none"), Tag::Fact, facts.get("external_data_rules").map(|f| f.evidence.clone()).unwrap_or_default()),
        _ => d(json!("none"), "no external data or models until you allow a source (the competition's Sources tab in the app)"),
    };
    c.insert("external_data".into(), ext_default);
    c.insert("risk".into(), d(json!("balanced"), "harness default"));
    for a in &st.answers {
        if let Some(s) = &a.selects {
            apply_param(&mut c, s, &a.qid, &a.label);
        }
    }
    // Excluded columns (docs/ontology.md): quoted rules from the pages, then the user's answers.
    let mut excl: Vec<Value> = fact("exclude_features").and_then(|f| f.value.as_array().cloned()).unwrap_or_default();
    let mut answered = false;
    for a in &st.answers {
        let Some(sel) = a.selects.as_deref() else { continue };
        if let Some(col) = sel.strip_prefix("param:exclude_feature=").map(str::trim) {
            if !excl.iter().any(|e| e["column"] == col) {
                excl.push(json!({"column": col, "reason": "your answer: not known when predicting", "tag": "answer", "quote": format!("{}: \"{}\"", a.qid, clip(&a.label, 80))}));
            }
            answered = true;
        } else if let Some(col) = sel.strip_prefix("param:keep_feature=").map(str::trim) {
            excl.retain(|e| e["column"] != col);
        }
    }
    if !excl.is_empty() {
        let names: Vec<&str> = excl.iter().filter_map(|e| e["column"].as_str()).collect();
        let tag = if answered { Tag::Answer } else { Tag::Fact };
        c.insert("exclude_features".into(), Field::new(json!(excl), tag, format!("removed before any solution code runs: {}", names.join(", "))));
    }
    c
}

fn field_str(c: &BTreeMap<String, Field>, k: &str) -> String {
    c.get(k).map(|f| f.str()).unwrap_or_default()
}

/// Directions from the user's text plus free-text answers (verbatim), capped.
pub fn direction_texts(st: &KState) -> (Vec<String>, Vec<String>) {
    let mut texts = split_directions(&st.user_text);
    for a in &st.answers {
        if a.selects.is_none() {
            texts.push(a.value.trim().to_string());
        }
        // A note is the user's own words too: a direction candidate, verbatim.
        if let Some(n) = a.note.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
            texts.push(n.to_string());
        }
    }
    let mut warn = vec![];
    if texts.len() > crate::directions::MAX_ACTIVE {
        warn.push(format!("{} directions given; only the first {} are kept (remove some on the kickoff screen to choose)", texts.len(), crate::directions::MAX_ACTIVE));
        texts.truncate(crate::directions::MAX_ACTIVE);
    }
    let mut toks = 0;
    let mut keep = vec![];
    for t in texts {
        toks += crate::directions::approx_tokens(&t);
        if toks > crate::directions::MAX_TOKENS {
            warn.push(format!("directions over {} tokens; \"{}\" and later ones dropped", crate::directions::MAX_TOKENS, clip(&t, 40)));
            break;
        }
        keep.push(t);
    }
    (keep, warn)
}

/// Enforcement preview (the same code approval runs).
fn enforcement_preview(d: &mut DraftDirection, comp: &Comp) {
    d.enforcement = match d.class {
        DirClass::Constraint => {
            let mut c = comp.clone();
            match crate::directions::compile_constraint(&d.compiled, &mut c) {
                Ok(e) => e,
                Err(why) => {
                    d.class = DirClass::Preference;
                    format!("advisory (could not compile into a setting: {why})")
                }
            }
        }
        DirClass::Avoid => {
            let terms: Vec<String> = d.compiled.get("terms").and_then(|t| serde_json::from_value(t.clone()).ok()).unwrap_or_default();
            format!("user tombstone on approval; ideas containing {} are refused", crate::directions::avoid_terms(&d.text, &terms).iter().map(|t| format!("\"{t}\"")).collect::<Vec<_>>().join(" or "))
        }
        DirClass::Idea => "user idea on approval (reserved share, 48 h deadline)".into(),
        DirClass::Preference => "advisory text for the strategist, fresh-eyes strategist and auditor".into(),
    };
}

pub fn comp_from_draft(d: &Draft) -> Result<Comp> {
    let c = &d.contract;
    let s = |k: &str| field_str(c, k);
    let parse_task = |v: &Value| serde_json::from_value::<Task>(v.clone()).ok();
    let task = c.get("task").and_then(|f| parse_task(&f.value)).unwrap_or(Task::Binary);
    let direction = match s("direction").as_str() {
        "min" => Direction::Min,
        _ => Direction::Max,
    };
    let scorer: ScorerType = c.get("scorer").and_then(|f| serde_json::from_value(f.value.clone()).ok()).unwrap_or(ScorerType::Holdout);
    let num = |k: &str, dflt: f64| c.get(k).and_then(|f| f.value.as_f64().or_else(|| f.str().parse().ok())).unwrap_or(dflt);
    let policy = match s("public_code").as_str() {
        "ensemble_allowed" => PublicCodePolicy::EnsembleAllowed,
        _ => PublicCodePolicy::IdeasOnly,
    };
    let date = |k: &str| c.get(k).filter(|f| !f.value.is_null()).map(|f| f.str());
    let mut comp = Comp {
        slug: d.slug.clone(),
        competition: d.competition.clone(),
        metric: s("metric"),
        direction,
        scorer,
        task,
        id_col: s("id_col"),
        target_cols: c.get("target_cols").and_then(|f| serde_json::from_value(f.value.clone()).ok()).unwrap_or_default(),
        train_file: Some(s("train_file")).filter(|x| !x.is_empty()).unwrap_or_else(|| "train.csv".into()),
        test_file: Some(s("test_file")).filter(|x| !x.is_empty()).unwrap_or_else(|| "test.csv".into()),
        sample_submission: Some(s("sample_submission")).filter(|x| !x.is_empty()).unwrap_or_else(|| "sample_submission.csv".into()),
        holdout_frac: num("holdout_frac", 0.2),
        n_folds: num("n_folds", 5.0) as u32,
        daily_submission_cap: num("daily_submission_cap", 5.0) as u32,
        target: s("target"),
        deadline: date("final_deadline"),
        final_deadline: date("final_deadline"),
        entry_deadline: date("entry_deadline"),
        merger_deadline: date("merger_deadline"),
        out_of_scope: c.get("no_gos").map(|f| vec![f.str()]).unwrap_or_default(),
        autonomy: Autonomy { auto_lb_probe: c.get("auto_lb_probe").and_then(|f| f.value.as_bool()).unwrap_or(true), submission_reserve: num("submission_reserve", 1.0) as u32, max_probes_per_day: c.get("max_probes_per_day").and_then(|f| f.value.as_u64()).map(|n| n as u32), reserve_opens_utc_hour: None },
        public_code_policy: Some(policy),
        gpu_hours_week: num("gpu_hours_week", 0.0).max(0.0),
        cv: cv_from_contract(c),
        code: code_from_contract(c),
        exclude_features: c.get("exclude_features").and_then(|f| serde_json::from_value(f.value.clone()).ok()).unwrap_or_default(),
        public_share: c.get("public_share").and_then(|f| f.value.as_f64()).filter(|s| *s > 0.0 && *s <= 1.0),
        ..Default::default()
    };
    if comp.metric.is_empty() {
        comp.metric = "unknown".into();
    }
    // Constraints compile into the contract now, so the approval screen shows what is enforced.
    for dd in d.directions.iter().filter(|x| x.class == DirClass::Constraint) {
        let _ = crate::directions::compile_constraint(&dd.compiled, &mut comp);
    }
    Ok(comp)
}

/// The CV scheme of the contract (`cv`, `cv_time_col`, `cv_group_col`).
pub fn cv_from_contract(c: &BTreeMap<String, Field>) -> Option<crate::cv::CvSpec> {
    let scheme = crate::cv::Scheme::parse(&field_str(c, "cv"))?;
    let col = |k: &str| c.get(k).filter(|f| !f.value.is_null()).map(|f| f.str()).filter(|s| !s.is_empty());
    let adversarial = field_str(c, "cv_offered") == "adversarial" && c.get("cv_offered").map(|f| f.tag == Tag::Answer).unwrap_or(false);
    Some(crate::cv::CvSpec {
        scheme,
        time_col: col("cv_time_col").filter(|_| scheme.is_time()),
        group_col: col("cv_group_col").filter(|_| scheme.is_group()),
        adversarial: adversarial && !scheme.structured(),
        why: c.get("cv").map(|f| f.evidence.clone()).unwrap_or_default(),
        ..Default::default()
    })
}

/// The quote inside a field's evidence (`page: "quote"`).
fn quote_of(f: &Field) -> Option<String> {
    let e = &f.evidence;
    let a = e.find('"')?;
    let b = e.rfind('"')?;
    (b > a + 1).then(|| e[a + 1..b].to_string())
}

/// The Code Requirements contract (`Comp.code`) of a code competition, each value with its quote.
pub fn code_from_contract(c: &BTreeMap<String, Field>) -> Option<crate::package::CodeCfg> {
    if c.get("code_competition").map(|f| f.value != json!(true)).unwrap_or(true) {
        return None;
    }
    let mut cfg = crate::package::CodeCfg::default();
    let mut quote = |k: &str, f: &Field| {
        if let Some(q) = quote_of(f) {
            cfg.quotes.insert(k.into(), q);
        }
    };
    if let Some(f) = c.get("code_cpu_limit_h") {
        cfg.cpu_limit_h = f.value.as_f64().unwrap_or(cfg.cpu_limit_h);
        quote("cpu_limit_h", f);
    }
    if let Some(f) = c.get("code_gpu_limit_h") {
        cfg.gpu_limit_h = f.value.as_f64().unwrap_or(cfg.gpu_limit_h);
        quote("gpu_limit_h", f);
    }
    if let Some(f) = c.get("code_internet").or_else(|| c.get("internet")) {
        cfg.internet = f.value.as_bool().unwrap_or(false);
        quote("internet", f);
    }
    if let Some(f) = c.get("code_output_file") {
        cfg.output_file = f.str();
        quote("output_file", f);
        quote("mode", f);
    }
    if let Some(f) = c.get("code_gateway") {
        cfg.mode = crate::package::CodeMode::Gateway;
        let m = f.str();
        if m.contains('.') {
            let last = m.rsplit('.').next().unwrap_or("");
            cfg.gateway_class = Some(last.split('_').map(|w| { let mut ch = w.chars(); ch.next().map(|x| x.to_uppercase().collect::<String>() + ch.as_str()).unwrap_or_default() }).collect());
            cfg.gateway_module = Some(m);
        }
        cfg.output_file = "submission.parquet".into();
        quote("mode", f);
    }
    cfg.hidden_rows = c.get("hidden_rows").and_then(|f| f.value.as_u64()).filter(|n| *n > 0);
    Some(cfg)
}

/// Required fields still unknown, and unsupported scorers: approval is refused while any hold.
pub fn blockers(d: &Draft, facts: &Facts) -> Vec<String> {
    let mut b = vec![];
    if let Some(u) = &facts.unsupported {
        b.push(u.clone());
    }
    // Exact-objective and adapter competitions define metric, units and labels in their own
    // pinned code; only holdout (tabular) competitions need these fields here.
    let holdout = !matches!(field_str(&d.contract, "scorer").as_str(), "exact_objective" | "adapter");
    let req: &[&str] = if holdout { &["metric", "direction", "task", "id_col", "target_cols"] } else { &[] };
    for k in req {
        match d.contract.get(*k) {
            Some(f) if f.tag != Tag::Ask && !f.value.is_null() => {}
            _ => b.push(format!("{k} is unknown: fill it in on the kickoff screen")),
        }
    }
    // A task the loop can't run must stop here, never fall back to binary in comp_from_draft.
    if holdout {
        if let Some(f) = d.contract.get("task").filter(|f| f.tag != Tag::Ask && !f.value.is_null()) {
            if serde_json::from_value::<Task>(f.value.clone()).is_err() {
                b.push(format!("task \"{}\" is not one the loop runs (binary, multiclass or regression): fix it on the kickoff screen", f.str()));
            }
        }
    }
    // Code competitions: the contract must quote the pages, and the hidden test size is known.
    if let Some(code) = code_from_contract(&d.contract) {
        let pages: Vec<(String, String)> = d.contract.values().filter_map(quote_of).map(|q| ("contract".to_string(), q)).collect();
        for p in code.problems(&pages) {
            if !p.starts_with("code.gpu_limit_h") || code.uses_gpu() {
                b.push(p);
            }
        }
    }
    if let Some(cv) = cv_from_contract(&d.contract) {
        if let Err(e) = cv.check() {
            b.push(format!("cv: {e} (set the time or group column on the kickoff screen)"));
        }
    }
    if holdout {
        if let Some(m) = crate::metrics::by_name(&field_str(&d.contract, "metric")) {
            if !m.supported {
                b.push(format!("metric {} is not implemented by the kit (unsupported in M1)", m.name));
            }
        }
    }
    b
}

async fn make_draft(ws: &Ws, st: &mut KState, facts: &Facts) -> Result<Draft> {
    let today = now().date_naive();
    let (texts, mut warnings) = direction_texts(st);
    let numbered = if texts.is_empty() { "(none)".to_string() } else { texts.iter().enumerate().map(|(i, t)| format!("{}. \"{t}\"", i + 1)).collect::<Vec<_>>().join("\n") };
    let extra = format!("\nUSER DIRECTIONS (numbered, verbatim; classify each by n):\n{numbered}\n");
    let mut b = brief(st, facts, "draft", &extra);
    let metric = facts.s("metric");
    let mut v = Value::Null;
    let mut plan_errors = vec![];
    for attempt in 0..2 {
        let (r, u) = ask_json(ws, "interviewer", INTERVIEWER_SYSTEM, &b).await?;
        st.usage.entry("draft".into()).or_default().add(&u);
        v = r.unwrap_or(Value::Null);
        let plan: Plan = v.get("plan").and_then(|p| serde_json::from_value(p.clone()).ok()).unwrap_or_default();
        let phase = v.pointer("/plan/phase").and_then(|x| x.as_str()).unwrap_or("").to_string();
        plan_errors = check_plan(&plan, &phase, &metric, today);
        if plan_errors.is_empty() || attempt == 1 {
            break;
        }
        b = format!("{b}\n\nYour plan failed the harness checks: {}. Reply with the corrected draft JSON only.", plan_errors.join("; "));
    }
    let mut plan: Plan = v.get("plan").and_then(|p| serde_json::from_value(p.clone()).ok()).unwrap_or_default();
    let mut phase = v.pointer("/plan/phase").and_then(|x| x.as_str()).unwrap_or("baseline").to_lowercase();
    if !plan_errors.is_empty() {
        warnings.push(format!("the drafted plan failed the checks ({}); the harness default plan is used", plan_errors.join("; ")));
        let (p, ph) = default_plan(facts, today);
        plan = p;
        phase = ph;
        plan_errors = check_plan(&plan, &phase, &metric, today);
    }
    // Directions: the model only classifies; the text is the user's.
    let mut dirs: Vec<DraftDirection> = texts.iter().map(|t| DraftDirection { text: t.clone(), class: DirClass::Preference, compiled: Value::Null, enforcement: String::new() }).collect();
    for c in v.get("directions").and_then(|x| x.as_array()).cloned().unwrap_or_default() {
        let Some(n) = c.get("n").and_then(|x| x.as_u64()).map(|n| n as usize) else { continue };
        if n == 0 || n > dirs.len() {
            continue;
        }
        let d = &mut dirs[n - 1];
        if let Some(cl) = c.get("class").and_then(|x| x.as_str()).and_then(DirClass::parse) {
            d.class = cl;
        }
        d.compiled = match d.class {
            DirClass::Constraint => c.get("compile").cloned().unwrap_or(Value::Null),
            DirClass::Avoid => json!({"terms": c.get("terms").cloned().unwrap_or(json!([]))}),
            _ => Value::Null,
        };
    }
    let mut seeds: Vec<IdeaDraft> = v.get("seed_ideas").and_then(|x| serde_json::from_value(x.clone()).ok()).unwrap_or_default();
    seeds.retain(|s| !s.text.trim().is_empty());
    if seeds.len() > MAX_SEED_IDEAS {
        warnings.push(format!("{} seed ideas drafted; the first {MAX_SEED_IDEAS} are kept", seeds.len()));
        seeds.truncate(MAX_SEED_IDEAS);
    }
    for s in seeds.iter_mut() {
        s.refs.push("kickoff".into());
    }
    let mut d = Draft { slug: st.slug.clone(), competition: st.competition.clone(), contract: build_contract(facts, st), plan, phase, directions: dirs, seed_ideas: seeds, plan_errors, warnings, blockers: vec![] };
    finish_draft(&mut d, facts)?;
    Ok(d)
}

/// Recompute enforcement previews, checks and blockers (after drafting or an edit).
fn finish_draft(d: &mut Draft, facts: &Facts) -> Result<()> {
    let base = comp_from_draft(&Draft { directions: vec![], ..d.clone() })?;
    for dd in d.directions.iter_mut() {
        enforcement_preview(dd, &base);
    }
    // Constraint directions override contract fields: show the enforced value and why.
    for (i, dd) in d.directions.iter().enumerate() {
        if dd.class != DirClass::Constraint {
            continue;
        }
        for (k, v) in dd.compiled.as_object().cloned().unwrap_or_default() {
            let key = match k.as_str() {
                "public_code_policy" => "public_code",
                "auto_lb_probe" | "max_probes_per_day" | "submission_reserve" | "daily_submission_cap" | "external_data" => k.as_str(),
                _ => continue,
            };
            d.contract.insert(key.to_string(), Field::new(v, Tag::Answer, format!("your direction D{}: \"{}\"", i + 1, clip(&dd.text, 60))));
        }
    }
    d.plan_errors = check_plan(&d.plan, &d.phase, &field_str(&d.contract, "metric"), now().date_naive());
    d.blockers = blockers(d, facts);
    if !d.plan_errors.is_empty() {
        d.blockers.push(format!("plan v1 fails the checks: {}", d.plan_errors.join("; ")));
    }
    d.warnings.retain(|w| !w.starts_with("cv "));
    Ok(())
}

/// Write the contract (comp.json, mission.md, plan.json v1, state.json) and open the `kickoff`
/// gate if none is open. The comp stays unapproved until the gate is approved.
fn write_contract(ws: &Ws, d: &Draft) -> Result<String> {
    let comp = comp_from_draft(d)?;
    let mut mission = crate::ops::mission_md(&comp);
    mission.push_str(&format!(
        "\n## Kickoff\n\n| Field | Value | Source |\n|---|---|---|\n{}\n\nCV: {} ({})\n\n## Directions (verbatim)\n\n{}\n",
        d.contract.iter().map(|(k, f)| format!("| {k} | {} | {} |", clip(&f.str(), 60).replace('|', "/"), f.tag.word())).collect::<Vec<_>>().join("\n"),
        field_str(&d.contract, "cv"),
        d.contract.get("cv").map(|f| clip(&f.evidence, 120)).unwrap_or_default(),
        if d.directions.is_empty() { "- none".to_string() } else { d.directions.iter().enumerate().map(|(i, x)| format!("- D{} [{}] \"{}\" — {}", i + 1, x.class.as_str(), x.text, x.enforcement)).collect::<Vec<_>>().join("\n") }
    ));
    crate::ops::kickoff_contract(ws, &comp, &mission, &d.plan, &format!("Approve the kickoff of {}", d.competition))
}

// ---------------------------------------------------------------------------------------------
// The approval screen and kickoff.toml
// ---------------------------------------------------------------------------------------------

pub fn render_screen(d: &Draft, st: &KState) -> String {
    let mut s = format!("KICKOFF DRAFT  {}  (Kaggle: {})\n\nCONTRACT  (value · source · evidence; * = you confirm it here)\n", d.slug, d.competition);
    for (k, f) in &d.contract {
        let conf = if ALWAYS_CONFIRM.contains(&k.as_str()) { "*" } else { " " };
        s.push_str(&format!("{conf} {k:<21} {:<28} {:<19} {}\n", clip(&f.str(), 28), f.tag.word(), clip(&f.evidence, 70)));
    }
    s.push_str(&format!("\nCV SCHEME  {} {:.0}% holdout + {} folds ({})\n", field_str(&d.contract, "cv"), d.contract.get("holdout_frac").and_then(|f| f.value.as_f64()).unwrap_or(0.2) * 100.0, field_str(&d.contract, "n_folds"), clip(&d.contract.get("cv").map(|f| f.evidence.clone()).unwrap_or_default(), 110)));
    for k in ["cv_time_col", "cv_group_col"] {
        if let Some(f) = d.contract.get(k) {
            s.push_str(&format!("  {k}: {}\n", f.str()));
        }
    }
    if let Some(m) = d.contract.get("cv_mimic") {
        s.push_str(&format!("  {}\n", m.str()));
    }
    if let Some(o) = d.contract.get("cv_offered") {
        s.push_str(&format!("  option (not the default): {} holdout — {}\n", o.str(), clip(&o.evidence, 90)));
    }
    if let Some(code) = code_from_contract(&d.contract) {
        s.push_str(&format!(
            "\nCODE COMPETITION  {:?} mode, output {}, CPU {} h / GPU {} h, rerun on {}, internet {}, hidden test {} rows\n",
            code.mode, code.output_file, code.cpu_limit_h, code.gpu_limit_h, code.rerun_accel, if code.internet { "ON (refused)" } else { "off" },
            code.hidden_rows.map(|n| n.to_string()).unwrap_or("UNKNOWN".into())
        ));
    }
    s.push_str(&format!(
        "\nPLAN v1  ({})\n  bet: {}\n  family: {} | phase: {} | review: {}\n  kill: {}\n",
        if d.plan_errors.is_empty() { "checks pass".to_string() } else { format!("FAILS: {}", d.plan_errors.join("; ")) },
        d.plan.bet,
        d.plan.champion_family,
        d.phase,
        d.plan.review_at.as_deref().unwrap_or("-"),
        d.plan.kill_criterion
    ));
    s.push_str("\nDIRECTIONS  (your words; how each is enforced)\n");
    if d.directions.is_empty() {
        s.push_str("  none\n");
    }
    for (i, x) in d.directions.iter().enumerate() {
        s.push_str(&format!("  D{} [{}] \"{}\"\n       → {}\n", i + 1, x.class.as_str(), x.text, x.enforcement));
    }
    s.push_str("\nSEED IDEAS  (through the normal idea gate on approval)\n");
    if d.seed_ideas.is_empty() {
        s.push_str("  none\n");
    }
    for (i, x) in d.seed_ideas.iter().enumerate() {
        s.push_str(&format!("  {}. {} [{} p{}]\n", i + 1, clip(&x.text, 150), x.family.as_deref().unwrap_or("-"), x.priority.unwrap_or(3)));
    }
    for w in &d.warnings {
        s.push_str(&format!("\nwarning: {w}"));
    }
    for b in &d.blockers {
        s.push_str(&format!("\nBLOCKED: {b}"));
    }
    let mut u = Usage::default();
    for x in st.usage.values() {
        u.add(x);
    }
    s.push_str(&format!(
        "\n\nINTERVIEW  {} round(s), {} answer(s); stopped: {}\nTOKENS  input {} + cache read {} + cache write {}, output {} (${:.3} if metered)\n",
        st.round,
        st.answers.len(),
        st.stop_reason.as_deref().unwrap_or("-"),
        u.input_tokens,
        u.cache_read_tokens,
        u.cache_creation_tokens,
        u.output_tokens,
        u.cost_usd
    ));
    s
}

fn toml_str(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n"))
}

fn toml_val(v: &Value) -> String {
    match v {
        Value::String(s) => toml_str(s),
        Value::Array(a) => format!("[{}]", a.iter().map(toml_val).collect::<Vec<_>>().join(", ")),
        Value::Null => "\"\"".into(),
        other => other.to_string(),
    }
}

pub fn render_toml(d: &Draft) -> String {
    let mut s = format!("# hk kickoff draft: {} (Kaggle: {}). Edit, save and quit; `#` starts a comment.\n# An edited contract value becomes \"your answer\". Directions are your words: edit them freely.\n# class = constraint | avoid | idea | preference\n\n[contract]\n", d.slug, d.competition);
    for (k, f) in &d.contract {
        s.push_str(&format!("{k} = {}  # {}: {}\n", toml_val(&f.value), f.tag.word(), clip(&f.evidence, 90).replace('\n', " ")));
    }
    s.push_str(&format!(
        "\n[plan]\nbet = {}\nchampion_family = {}\nkill_criterion = {}\nreview_at = {}\nphase = {}\n",
        toml_str(&d.plan.bet),
        toml_str(&d.plan.champion_family),
        toml_str(&d.plan.kill_criterion),
        toml_str(d.plan.review_at.as_deref().unwrap_or("")),
        toml_str(&d.phase)
    ));
    for x in &d.directions {
        s.push_str(&format!("\n[[directions]]\ntext = {}\nclass = {}\n", toml_str(&x.text), toml_str(x.class.as_str())));
        if !x.compiled.is_null() {
            s.push_str(&format!("compiled = '{}'\n", x.compiled));
        }
    }
    for x in &d.seed_ideas {
        s.push_str(&format!("\n[[seed_ideas]]\ntext = {}\nmechanism = {}\ntest = {}\nfamily = {}\npriority = {}\n", toml_str(&x.text), toml_str(&x.mechanism), toml_str(&x.test), toml_str(x.family.as_deref().unwrap_or("")), x.priority.unwrap_or(3)));
    }
    s
}

#[derive(Debug, Default, PartialEq)]
pub struct Toml {
    pub tables: BTreeMap<String, BTreeMap<String, Value>>,
    pub arrays: BTreeMap<String, Vec<BTreeMap<String, Value>>>,
}

fn parse_toml_value(s: &str) -> std::result::Result<(Value, &str), String> {
    let s = s.trim_start();
    if let Some(r) = s.strip_prefix('"') {
        let mut out = String::new();
        let mut it = r.char_indices();
        while let Some((i, c)) = it.next() {
            match c {
                '"' => return Ok((json!(out), &r[i + 1..])),
                '\\' => match it.next().map(|x| x.1) {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    other => return Err(format!("bad escape \\{}", other.unwrap_or(' '))),
                },
                c => out.push(c),
            }
        }
        return Err("unterminated string".into());
    }
    if let Some(r) = s.strip_prefix('\'') {
        let end = r.find('\'').ok_or("unterminated literal string")?;
        return Ok((json!(&r[..end]), &r[end + 1..]));
    }
    if let Some(mut r) = s.strip_prefix('[') {
        let mut arr = vec![];
        loop {
            r = r.trim_start();
            if let Some(x) = r.strip_prefix(']') {
                return Ok((Value::Array(arr), x));
            }
            let (v, rest) = parse_toml_value(r)?;
            arr.push(v);
            r = rest.trim_start();
            r = r.strip_prefix(',').unwrap_or(r);
        }
    }
    let end = s.find(|c: char| c.is_whitespace() || c == '#' || c == ',' || c == ']').unwrap_or(s.len());
    let tok = &s[..end];
    let v = match tok {
        "true" => json!(true),
        "false" => json!(false),
        t => {
            if let Ok(i) = t.parse::<i64>() {
                json!(i)
            } else if let Ok(f) = t.parse::<f64>() {
                json!(f)
            } else {
                return Err(format!("cannot read value '{t}' (strings need quotes)"));
            }
        }
    };
    Ok((v, &s[end..]))
}

/// The TOML subset kickoff.toml uses: `[table]`, `[[array]]`, `key = value` with strings,
/// numbers, booleans and lists; `#` comments.
pub fn parse_toml(text: &str) -> std::result::Result<Toml, String> {
    let mut t = Toml::default();
    enum Cur {
        None,
        Table(String),
        Arr(String),
    }
    let mut cur = Cur::None;
    for (n, line) in text.lines().enumerate() {
        let l = line.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        let err = |e: String| format!("kickoff.toml line {}: {e}", n + 1);
        if let Some(name) = l.strip_prefix("[[").and_then(|x| x.split("]]").next()) {
            t.arrays.entry(name.trim().to_string()).or_default().push(BTreeMap::new());
            cur = Cur::Arr(name.trim().to_string());
            continue;
        }
        if let Some(name) = l.strip_prefix('[').and_then(|x| x.split(']').next()) {
            t.tables.entry(name.trim().to_string()).or_default();
            cur = Cur::Table(name.trim().to_string());
            continue;
        }
        let (k, rest) = l.split_once('=').ok_or_else(|| err("expected key = value".into()))?;
        let (v, after) = parse_toml_value(rest).map_err(err)?;
        let after = after.trim();
        if !after.is_empty() && !after.starts_with('#') {
            return Err(err(format!("unexpected text after the value: {after}")));
        }
        let k = k.trim().to_string();
        match &cur {
            Cur::None => return Err(err("key outside a table".into())),
            Cur::Table(name) => {
                t.tables.get_mut(name).unwrap().insert(k, v);
            }
            Cur::Arr(name) => {
                t.arrays.get_mut(name).unwrap().last_mut().unwrap().insert(k, v);
            }
        }
    }
    Ok(t)
}

/// Apply an edited kickoff.toml to a draft: changed contract values become "your answer".
pub fn apply_toml(d: &mut Draft, text: &str) -> std::result::Result<Vec<String>, String> {
    let t = parse_toml(text)?;
    let mut changed = vec![];
    if let Some(c) = t.tables.get("contract") {
        for (k, v) in c {
            let Some(f) = d.contract.get_mut(k) else {
                return Err(format!("unknown contract field '{k}'"));
            };
            let same = match (&f.value, v) {
                (Value::Null, Value::String(s)) => s.is_empty(),
                (a, b) if a.is_number() && b.is_number() => a.as_f64() == b.as_f64(),
                (a, b) => a == b,
            };
            if !same {
                *f = Field::new(v.clone(), Tag::Answer, "edited in kickoff.toml");
                changed.push(k.clone());
            }
        }
    }
    if let Some(p) = t.tables.get("plan") {
        let g = |k: &str| p.get(k).and_then(|x| x.as_str()).map(String::from);
        let np = Plan { bet: g("bet").unwrap_or_default(), champion_family: g("champion_family").unwrap_or_default(), kill_criterion: g("kill_criterion").unwrap_or_default(), review_at: g("review_at").filter(|x| !x.is_empty()) };
        let phase = g("phase").unwrap_or_else(|| d.phase.clone());
        if np.bet != d.plan.bet || np.kill_criterion != d.plan.kill_criterion || np.review_at != d.plan.review_at || np.champion_family != d.plan.champion_family || phase != d.phase {
            changed.push("plan".into());
        }
        d.plan = np;
        d.phase = phase;
    }
    let mut dirs = vec![];
    for x in t.arrays.get("directions").cloned().unwrap_or_default() {
        let text = x.get("text").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
        if text.is_empty() {
            continue;
        }
        let class = x.get("class").and_then(|v| v.as_str()).and_then(DirClass::parse).ok_or_else(|| format!("direction \"{}\": class must be constraint, avoid, idea or preference", clip(&text, 40)))?;
        let compiled = match x.get("compiled").and_then(|v| v.as_str()) {
            Some(j) if !j.trim().is_empty() => serde_json::from_str(j).map_err(|e| format!("direction \"{}\": compiled is not JSON: {e}", clip(&text, 40)))?,
            _ => Value::Null,
        };
        dirs.push(DraftDirection { text, class, compiled, enforcement: String::new() });
    }
    if dirs != d.directions.iter().map(|x| DraftDirection { enforcement: String::new(), ..x.clone() }).collect::<Vec<_>>() {
        changed.push("directions".into());
    }
    d.directions = dirs;
    let mut seeds = vec![];
    for x in t.arrays.get("seed_ideas").cloned().unwrap_or_default() {
        let g = |k: &str| x.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
        if g("text").trim().is_empty() {
            continue;
        }
        seeds.push(IdeaDraft { text: g("text"), mechanism: g("mechanism"), test: g("test"), family: Some(g("family")).filter(|f| !f.is_empty()), priority: x.get("priority").and_then(|p| p.as_u64()).map(|p| p as u8), refs: vec!["kickoff".into()], parent: None, research: None, runtime_h: x.get("runtime_h").and_then(|h| h.as_f64()).filter(|h| *h > 0.0 && *h <= 12.0) });
    }
    if seeds.len() > MAX_SEED_IDEAS {
        return Err(format!("at most {MAX_SEED_IDEAS} seed ideas"));
    }
    d.seed_ideas = seeds;
    let total: usize = d.directions.iter().map(|x| crate::directions::approx_tokens(&x.text)).sum();
    if d.directions.len() > crate::directions::MAX_ACTIVE || total > crate::directions::MAX_TOKENS {
        return Err(format!("at most {} directions and {} tokens (now {} and about {total})", crate::directions::MAX_ACTIVE, crate::directions::MAX_TOKENS, d.directions.len()));
    }
    Ok(changed)
}

pub fn load_draft(ws: &Ws) -> Result<Draft> {
    store::load_json(&draft_path(ws)).context("no kickoff draft yet")
}

fn save_draft(ws: &Ws, d: &Draft) -> Result<()> {
    store::save_json(&draft_path(ws), d)?;
    store::write_atomic(&toml_path(ws), render_toml(d).as_bytes())?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Driving the kickoff
// ---------------------------------------------------------------------------------------------

static RUNNING: std::sync::Mutex<Option<HashSet<String>>> = std::sync::Mutex::new(None);

struct RunGuard(String);
impl Drop for RunGuard {
    fn drop(&mut self) {
        if let Some(s) = RUNNING.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            s.remove(&self.0);
        }
    }
}

fn try_run(slug: &str) -> Option<RunGuard> {
    let mut g = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
    let s = g.get_or_insert_with(HashSet::new);
    if s.insert(slug.to_string()) {
        Some(RunGuard(slug.to_string()))
    } else {
        None
    }
}

pub fn is_running(slug: &str) -> bool {
    RUNNING.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|s| s.contains(slug)).unwrap_or(false)
}

/// Advance the kickoff as far as it goes without the user: onboarding, then interview rounds
/// until questions are open, then the draft. Idempotent; resumes from the saved state.
pub async fn advance(ws: &Ws) -> Result<KState> {
    let _guard = try_run(&ws.slug).context("this kickoff is already running")?;
    // Any stage's error is recorded, so the kickoff shows it and retries by itself
    // (`auto_step`); a step that works clears it.
    match advance_inner(ws).await {
        Ok(mut st) => {
            if st.error.is_some() {
                st.error = None;
                save_state(ws, &mut st)?;
            }
            Ok(st)
        }
        Err(e) => {
            if let Ok(Some(mut st)) = load_state(ws) {
                if st.error.is_none() && !matches!(st.stage, Stage::Approved | Stage::Rejected) {
                    st.error = Some(format!("{e:#}"));
                    let _ = save_state(ws, &mut st);
                }
            }
            Err(e)
        }
    }
}

async fn advance_inner(ws: &Ws) -> Result<KState> {
    let mut st = load_state(ws)?.context("no kickoff state")?;
    loop {
        match st.stage {
            Stage::Onboarding | Stage::NeedsEntry => {
                let w = ws.clone();
                let progress = move |k: &str, line: &str| push(&w, "kickoff.progress", json!({"key": k, "line": line}));
                match onboard::run(ws, &st.competition, &progress).await {
                    Ok(onboard::Outcome::NeedsEntry(_)) => {
                        st.stage = Stage::NeedsEntry;
                        st.error = None;
                        save_state(ws, &mut st)?;
                        push(ws, "kickoff.progress", json!({"key": "entry", "line": format!("not entered: open https://www.kaggle.com/competitions/{}/rules, Join and accept the rules (the harness never does this), then continue", st.competition)}));
                        return Ok(st);
                    }
                    Ok(onboard::Outcome::Ready(f)) => {
                        st.usage.insert("extractor".into(), f.usage.clone());
                        st.coverage = init_coverage(&f);
                        st.stage = Stage::Interview;
                        st.error = None;
                        save_state(ws, &mut st)?;
                    }
                    Err(e) => {
                        st.error = Some(format!("{e:#}"));
                        save_state(ws, &mut st)?;
                        return Err(e);
                    }
                }
            }
            Stage::Interview => {
                if !st.questions.is_empty() {
                    push(ws, "kickoff.questions", json!({"round": st.round, "questions": st.questions}));
                    return Ok(st);
                }
                let facts = onboard::load_facts(ws)?.context("facts missing")?;
                if st.stop_reason.is_none() {
                    st.stop_reason = stop_reason(&st);
                }
                if st.stop_reason.is_some() {
                    st.stage = Stage::Drafting;
                    save_state(ws, &mut st)?;
                    continue;
                }
                interview_round(ws, &mut st, &facts).await?;
                save_state(ws, &mut st)?;
            }
            Stage::Drafting => {
                let facts = onboard::load_facts(ws)?.context("facts missing")?;
                let d = make_draft(ws, &mut st, &facts).await?;
                save_draft(ws, &d)?;
                st.gate = Some(write_contract(ws, &d)?);
                st.stage = Stage::Draft;
                save_state(ws, &mut st)?;
                log_transcript(ws, json!({"kind": "draft", "gate": st.gate}))?;
                push(ws, "kickoff.draft", json!({"gate": st.gate, "screen": render_screen(&d, &st)}));
                return Ok(st);
            }
            Stage::Draft | Stage::Approved | Stage::Rejected => return Ok(st),
        }
    }
}

/// Start (or resume) a kickoff.
pub async fn start(comp_ref: &str, slug: Option<&str>, text: &str, max_rounds: Option<u32>, wait: bool) -> Result<KState> {
    let comp = onboard::parse_comp_ref(comp_ref)?;
    let slug = slug.map(String::from).unwrap_or_else(|| onboard::ws_slug_for(&comp));
    let ws = ws_for(&slug)?;
    let st = match load_state(&ws)? {
        Some(st) if st.stage == Stage::Rejected => {
            if st.competition != comp {
                bail!("workspace '{slug}' is a kickoff of '{}', not '{comp}'", st.competition);
            }
            // Start again after a reject: the old interview and draft are archived, the
            // onboarding facts and pages stay (onboarding resumes from them at no cost).
            archive_rejected(&ws)?;
            let mut st = new_state(&slug, &comp, text, max_rounds);
            save_state(&ws, &mut st)?;
            log_transcript(&ws, json!({"kind": "user_text", "text": st.user_text, "restart_after_reject": true}))?;
            st
        }
        Some(st) => {
            if st.competition != comp {
                bail!("workspace '{slug}' is a kickoff of '{}', not '{comp}'", st.competition);
            }
            st
        }
        None => {
            if ws.comp_json().exists() {
                bail!("workspace '{slug}' already exists (created without a kickoff); pick another --slug");
            }
            let ws = Ws::create(&slug)?;
            let mut st = KState {
                slug: slug.clone(),
                competition: comp.clone(),
                user_text: text.trim().to_string(),
                stage: Stage::Onboarding,
                round: 0,
                max_rounds: max_rounds.unwrap_or(MAX_ROUNDS).clamp(1, MAX_ROUNDS),
                questions: vec![],
                answers: vec![],
                candidates: vec![],
                coverage: BTreeMap::new(),
                converged: false,
                go: false,
                stop_reason: None,
                gate: None,
                usage: BTreeMap::new(),
                notes: vec![],
                error: None,
                updated: now(),
            };
            save_state(&ws, &mut st)?;
            log_transcript(&ws, json!({"kind": "user_text", "text": st.user_text}))?;
            st
        }
    };
    drive(&ws, st, wait).await
}

fn new_state(slug: &str, comp: &str, text: &str, max_rounds: Option<u32>) -> KState {
    KState {
        slug: slug.to_string(),
        competition: comp.to_string(),
        user_text: text.trim().to_string(),
        stage: Stage::Onboarding,
        round: 0,
        max_rounds: max_rounds.unwrap_or(MAX_ROUNDS).clamp(1, MAX_ROUNDS),
        questions: vec![],
        answers: vec![],
        candidates: vec![],
        coverage: BTreeMap::new(),
        converged: false,
        go: false,
        stop_reason: None,
        gate: None,
        usage: BTreeMap::new(),
        notes: vec![],
        error: None,
        updated: now(),
    }
}

/// Move a rejected kickoff's interview files to `kickoff/rejected-<ts>/` (kept for the record).
/// facts.json, pages and progress stay where onboarding reads them.
fn archive_rejected(ws: &Ws) -> Result<()> {
    let d = dir(ws);
    let to = d.join(format!("rejected-{}", now().format("%Y%m%dT%H%M%S")));
    paths::ensure_dir(&to)?;
    for f in ["state.json", "draft.json", "kickoff.toml", "transcript.jsonl", "confirmed.json", "usage.jsonl"] {
        let from = d.join(f);
        if from.exists() {
            std::fs::rename(&from, to.join(f))?;
        }
    }
    Ok(())
}

async fn drive(ws: &Ws, st: KState, wait: bool) -> Result<KState> {
    if wait {
        return advance(ws).await;
    }
    if !is_running(&ws.slug) {
        let w = ws.clone();
        tokio::spawn(async move {
            if let Err(e) = advance(&w).await {
                push(&w, "kickoff.progress", json!({"key": "error", "line": format!("{e:#}")}));
            }
        });
    }
    Ok(st)
}

/// Answer the open questions (`go` ends the interview after them), then advance.
pub async fn answer(slug: &str, answers: &BTreeMap<String, String>, notes: &BTreeMap<String, String>, go: bool, wait: bool) -> Result<KState> {
    let ws = ws_for(slug)?;
    if is_running(slug) {
        bail!("the kickoff is busy (a round is running); try again when its questions arrive");
    }
    let mut st = load_state(&ws)?.context("no kickoff for this slug")?;
    if st.stage != Stage::Interview || st.questions.is_empty() {
        if go && st.stage == Stage::Interview {
            st.go = true;
            st.stop_reason = Some("you said go".into());
            save_state(&ws, &mut st)?;
            return drive(&ws, st, wait).await;
        }
        bail!("no open questions (stage {:?})", st.stage);
    }
    let rec = record_answers(&mut st, answers, notes);
    log_transcript(&ws, json!({"kind": "answers", "round": st.round, "answers": rec, "go": go}))?;
    if go {
        st.go = true;
    }
    st.stop_reason = stop_reason(&st);
    save_state(&ws, &mut st)?;
    drive(&ws, st, wait).await
}

/// Replace the draft with an edited kickoff.toml (the `e` key / the app's editor).
pub fn edit(slug: &str, toml_text: &str) -> Result<(Draft, Vec<String>)> {
    let ws = ws_for(slug)?;
    let mut st = load_state(&ws)?.context("no kickoff for this slug")?;
    if st.stage != Stage::Draft {
        bail!("nothing to edit (stage {:?})", st.stage);
    }
    let facts = onboard::load_facts(&ws)?.context("facts missing")?;
    let mut d = load_draft(&ws)?;
    let changed = apply_toml(&mut d, toml_text).map_err(|e| anyhow::anyhow!(e))?;
    finish_draft(&mut d, &facts)?;
    save_draft(&ws, &d)?;
    st.gate = Some(write_contract(&ws, &d)?);
    save_state(&ws, &mut st)?;
    log_transcript(&ws, json!({"kind": "edit", "changed": changed}))?;
    push(&ws, "kickoff.draft", json!({"gate": st.gate, "screen": render_screen(&d, &st)}));
    Ok((d, changed))
}

/// Replace the draft with an edited structured draft (`kickoff.edit {draft}`): merged into the
/// current draft and applied through the same checks as an edited kickoff.toml.
pub fn edit_draft(slug: &str, e: &hk_proto::KickoffDraft) -> Result<(Draft, Vec<String>)> {
    let ws = ws_for(slug)?;
    let d = load_draft(&ws)?;
    let merged = merge_draft(&d, e).map_err(|x| anyhow::anyhow!(x))?;
    edit(slug, &render_toml(&merged))
}

/// The current draft with a structured edit's values (fields not listed keep their value).
pub fn merge_draft(d: &Draft, e: &hk_proto::KickoffDraft) -> std::result::Result<Draft, String> {
    let mut m = d.clone();
    for f in &e.fields {
        let Some(cur) = m.contract.get_mut(&f.key) else { return Err(format!("unknown contract field '{}'", f.key)) };
        cur.value = f.value.clone();
    }
    m.plan = Plan { bet: e.plan.bet.clone(), champion_family: e.plan.champion_family.clone(), kill_criterion: e.plan.kill_criterion.clone(), review_at: e.plan.review_at.clone().filter(|x| !x.is_empty()) };
    if !e.plan.phase.is_empty() {
        m.phase = e.plan.phase.clone();
    }
    m.directions = e
        .directions
        .iter()
        .map(|x| Ok(DraftDirection { text: x.text.clone(), class: DirClass::parse(&x.class).ok_or_else(|| format!("direction \"{}\": class must be constraint, avoid, idea or preference", clip(&x.text, 40)))?, compiled: x.compiled.clone(), enforcement: String::new() }))
        .collect::<std::result::Result<_, String>>()?;
    m.seed_ideas = serde_json::from_value(serde_json::to_value(&e.seed_ideas).map_err(|x| x.to_string())?).map_err(|x| format!("seed_ideas: {x}"))?;
    Ok(m)
}

/// The draft as data for the app (no kickoff.toml parsing client-side).
pub fn draft_view(d: &Draft) -> hk_proto::KickoffDraft {
    hk_proto::KickoffDraft {
        fields: d.contract.iter().map(|(k, f)| hk_proto::DraftField { key: k.clone(), value: f.value.clone(), tag: tag_key(f.tag).into(), evidence: f.evidence.clone(), must_confirm: ALWAYS_CONFIRM.contains(&k.as_str()) }).collect(),
        plan: hk_proto::DraftPlan { bet: d.plan.bet.clone(), champion_family: d.plan.champion_family.clone(), kill_criterion: d.plan.kill_criterion.clone(), review_at: d.plan.review_at.clone(), phase: d.phase.clone() },
        plan_errors: d.plan_errors.clone(),
        directions: d.directions.iter().map(|x| hk_proto::DraftDirection { text: x.text.clone(), class: x.class.as_str().into(), enforcement: x.enforcement.clone(), compiled: x.compiled.clone() }).collect(),
        seed_ideas: serde_json::from_value(serde_json::to_value(&d.seed_ideas).unwrap_or_default()).unwrap_or_default(),
        warnings: d.warnings.clone(),
        blockers: d.blockers.clone(),
    }
}

/// The contract keys the user ticks before approving. A daily submission cap the page scan
/// didn't find (G11: the harness default), or one a direction lowered, is one of them.
pub fn must_confirm(d: &Draft) -> Vec<String> {
    d.contract
        .iter()
        .filter(|(k, f)| ALWAYS_CONFIRM.contains(&k.as_str()) || (k.as_str() == "daily_submission_cap" && matches!(f.tag, Tag::Default | Tag::Answer)))
        .map(|(k, _)| k.clone())
        .collect()
}

fn confirmation_path(ws: &Ws) -> PathBuf {
    dir(ws).join("confirmed.json")
}

/// The must-confirm values as they stand (key → value), hashed so a later edit voids an old
/// confirmation.
fn confirm_digest(d: &Draft) -> String {
    let m: BTreeMap<String, Value> = must_confirm(d).into_iter().filter_map(|k| d.contract.get(&k).map(|f| (k, f.value.clone()))).collect();
    store::sha256_hex(serde_json::to_string(&m).unwrap_or_default().as_bytes())
}

/// The user confirmed every must-confirm field of this draft (the app's form, or `hk new`
/// which shows them). Stored so every approval path can check it (G09).
pub fn record_confirmation(ws: &Ws, d: &Draft, keys: &[String], via: &str) -> Result<()> {
    let missing: Vec<String> = must_confirm(d).into_iter().filter(|k| !keys.contains(k)).collect();
    if !missing.is_empty() {
        bail!("confirm these values first: {}", missing.join(", "));
    }
    store::save_json(&confirmation_path(ws), &json!({"ts": now(), "via": via, "keys": keys, "digest": confirm_digest(d)}))
}

/// G09: a kickoff gate may be approved (on any path: app, Slack, `hk gate approve`) only if
/// the current draft's must-confirm fields were confirmed through the app's form or `hk new`.
pub fn confirmation_ok(ws: &Ws) -> Result<()> {
    let d = load_draft(ws)?;
    let c: Option<Value> = store::load_json(&confirmation_path(ws)).ok();
    let ok = c.as_ref().and_then(|c| c["digest"].as_str()).map(|x| x == confirm_digest(&d)).unwrap_or(false);
    if !ok {
        let keys = must_confirm(&d);
        bail!(
            "the kickoff of {} can only be approved where its must-confirm fields are shown: open the app's kickoff screen (or run `hk new`) and confirm {}",
            ws.slug,
            keys.join(", ")
        );
    }
    Ok(())
}

/// Does the kickoff wait on the user (answers, joining on Kaggle, approval, an error)?
pub fn waiting_for(st: &KState, running: bool) -> Option<&'static str> {
    if running {
        return None;
    }
    match st.stage {
        Stage::NeedsEntry => Some("entry"),
        Stage::Interview if !st.questions.is_empty() => Some("answers"),
        Stage::Draft => Some("approval"),
        Stage::Approved | Stage::Rejected => None,
        _ if st.error.is_some() => Some("error"),
        _ => None,
    }
}

fn open_kickoff_gate(ws: &Ws) -> Result<Option<Gate>> {
    Ok(crate::ops::gates(ws)?.into_values().find(|g| g.kind == "kickoff" && g.status == GateStatus::Open))
}

/// The checks before an approval: apply the edited draft, refuse unticked must-confirm keys
/// and a blocked draft. Returns the open kickoff gate's id. The app's `kickoff.approve` then
/// decides that gate through the held-gate path (60 s undo), like any irreversible gate.
pub fn prepare_approve(slug: &str, params: &Value) -> Result<String> {
    apply_edit(slug, params)?;
    let ws = ws_for(slug)?;
    let d = load_draft(&ws)?;
    if let Some(c) = params.get("confirmed").filter(|c| !c.is_null()) {
        let c: Vec<String> = serde_json::from_value(c.clone()).context("confirmed")?;
        let missing: Vec<String> = must_confirm(&d).into_iter().filter(|k| !c.contains(k)).collect();
        if !missing.is_empty() {
            bail!("confirm these values first: {}", missing.join(", "));
        }
        record_confirmation(&ws, &d, &c, params.get("via").and_then(|v| v.as_str()).unwrap_or("app"))?;
    }
    if !d.blockers.is_empty() {
        bail!("the kickoff draft is blocked: {}", d.blockers.join("; "));
    }
    Ok(open_kickoff_gate(&ws)?.context("no open kickoff gate")?.id)
}

/// `y`: approve through the gate (Slack's 👍 on the gate ends up in the same place).
pub async fn approve(slug: &str) -> Result<KState> {
    let ws = ws_for(slug)?;
    let g = open_kickoff_gate(&ws)?.context("no open kickoff gate")?;
    crate::ops::gate_decide(&ws, &g.id, true).await?;
    load_state(&ws)?.context("kickoff state vanished")
}

pub async fn reject(slug: &str) -> Result<KState> {
    let ws = ws_for(slug)?;
    let g = open_kickoff_gate(&ws)?.context("no open kickoff gate")?;
    crate::ops::gate_decide(&ws, &g.id, false).await?;
    let mut st = load_state(&ws)?.context("kickoff state vanished")?;
    st.stage = Stage::Rejected;
    save_state(&ws, &mut st)?;
    Ok(st)
}

/// Called by `ops::gate_decide` for an approved `kickoff` gate, before the decision row.
/// Writes the directions and seed ideas, marks the contract approved and skips the first
/// strategist run (plan v1 exists).
pub async fn apply_approval(ws: &Ws) -> Result<String> {
    let d = load_draft(ws)?;
    if !d.blockers.is_empty() {
        bail!("the kickoff draft is blocked: {}", d.blockers.join("; "));
    }
    let comp = crate::ops::load_comp(ws)?;
    let scorer_exact = comp.scorer == ScorerType::ExactObjective;
    if scorer_exact && comp.objective.is_none() {
        let (_, ev, mk) = onboard::EXACT_OBJECTIVE.iter().find(|(c, _, _)| *c == comp.competition).context("no built-in evaluator for this competition")?;
        let kg = crate::kjobs::Kaggle::new().ok();
        let ob = crate::objective::Onboard { evaluator: ev.to_string(), metric_kernel: Some(mk.to_string()), mirror_from: None, no_mirror: false, build_lanes: None };
        crate::objective::onboard(ws, kg.as_ref(), &ob).await?;
    }
    // Directions (idempotent: a crash halfway does not duplicate them).
    let already = crate::directions::list(ws)?.iter().any(|x| x.source == "kickoff");
    let mut lines = vec![];
    if !already {
        for x in &d.directions {
            let r = crate::directions::add(ws, &x.text, x.class, x.compiled.clone(), "kickoff")?;
            lines.push(format!("{} [{}] {}", r.id, r.class.as_str(), r.enforcement));
        }
    }
    let seeded = crate::ideas::list(ws)?.iter().any(|i| i.draft.refs.iter().any(|r| r == "kickoff") && i.source == IdeaSource::Strategist);
    let mut n_seed = 0;
    if !seeded {
        for s in &d.seed_ideas {
            match crate::ideas::add(ws, s.clone(), IdeaSource::Strategist)? {
                Ok(i) => {
                    n_seed += 1;
                    lines.push(format!("seed idea {}: {}", i.id, clip(&i.draft.text, 80)));
                }
                Err(r) => lines.push(format!("seed idea refused by the idea gate: {}", r.reason)),
            }
        }
    }
    crate::context::update_state(ws, |s| {
        if s.strategist_runs == 0 {
            // Plan v1 exists: the loop's first look ("onboarding" strategist run) is skipped.
            s.strategist_runs = 1;
            s.last_strategist = Some(now());
            s.last_proposals = n_seed;
        }
    })?;
    log_transcript(ws, json!({"kind": "approved", "applied": lines}))?;
    crate::ops::event(ws, "kickoff_approved", json!({"directions": d.directions.len(), "seed_ideas": n_seed}))?;
    Ok(lines.join("\n"))
}

/// The last step of a kickoff approval (G33): the contract is approved and the loop may start.
pub fn mark_approved(ws: &Ws) -> Result<()> {
    let mut comp = crate::ops::load_comp(ws)?;
    if !comp.approved {
        comp.approved = true;
        store::save_json(&ws.comp_json(), &comp)?;
    }
    if let Some(mut st) = load_state(ws)? {
        if st.stage != Stage::Approved {
            st.stage = Stage::Approved;
            save_state(ws, &mut st)?;
        }
    }
    Ok(())
}

/// At service start (G26, G33): finish an approval a crash interrupted, and resume kickoffs
/// left in a working stage (a round or the draft was being generated). Returns what it did.
pub fn recover(ws: &Ws, resume: bool) -> Result<Option<&'static str>> {
    let Some(st) = load_state(ws)? else { return Ok(None) };
    let gate_approved = st.gate.as_ref().and_then(|g| crate::ops::gates(ws).ok()?.get(g).cloned()).map(|g| g.status == GateStatus::Approved).unwrap_or(false);
    if gate_approved && st.stage != Stage::Approved {
        mark_approved(ws)?;
        return Ok(Some("approval finished"));
    }
    if !resume || is_running(&ws.slug) || resume_kind(&st).is_none() {
        return Ok(None);
    }
    let w = ws.clone();
    tokio::spawn(async move {
        if let Err(e) = advance(&w).await {
            push(&w, "kickoff.progress", json!({"key": "error", "line": format!("{e:#}")}));
        }
    });
    Ok(Some("resumed"))
}

/// A kickoff in a working stage nobody is driving (pure): onboarding, an interview round with no
/// questions yet, or the draft.
pub fn resume_kind(st: &KState) -> Option<&'static str> {
    match st.stage {
        Stage::Onboarding => Some("onboarding"),
        Stage::Interview if st.questions.is_empty() => Some("interview round"),
        Stage::Drafting => Some("draft"),
        _ => None,
    }
}

// ---------------------------------------------------------------------------------------------
// Automatic retries (the supervisor's upkeep): a kickoff never waits on a Retry press
// ---------------------------------------------------------------------------------------------

/// Minutes after the error before each automatic retry; after the last, the `kickoff_help` gate.
pub const AUTO_RETRY_MIN: [i64; 3] = [10, 30, 120];
/// A kickoff waiting on Kaggle entry re-checks it this often.
pub const ENTRY_POLL_MIN: i64 = 60;

#[derive(Debug, PartialEq)]
pub enum AutoRetry {
    Wait,
    Retry,
    Ask,
}

/// What to do about a kickoff stopped by an error at `since`, after `n` automatic retries. Pure.
pub fn auto_retry(n: u32, since: chrono::DateTime<chrono::Utc>, now: chrono::DateTime<chrono::Utc>) -> AutoRetry {
    match AUTO_RETRY_MIN.get(n as usize) {
        None => AutoRetry::Ask,
        Some(m) if now - since >= chrono::Duration::minutes(*m) => AutoRetry::Retry,
        Some(_) => AutoRetry::Wait,
    }
}

fn auto_path(ws: &Ws) -> PathBuf {
    dir(ws).join("auto_retry.json")
}

fn spawn_advance(ws: &Ws) {
    let w = ws.clone();
    tokio::spawn(async move {
        if let Err(e) = advance(&w).await {
            push(&w, "kickoff.progress", json!({"key": "error", "line": format!("{e:#}")}));
        }
    });
}

/// One upkeep step for this kickoff (the supervisor calls it every minute; `resume` is false
/// while the supervisor is held): retry a kickoff stopped by an error after 10 min, 30 min and
/// 2 h, then ask once (`kickoff_help` gate, app + Slack); re-check entry hourly for a kickoff
/// waiting on Kaggle entry. Returns what it did.
pub fn auto_step(ws: &Ws, resume: bool) -> Result<Option<String>> {
    let Some(st) = load_state(ws)? else { return Ok(None) };
    let running = is_running(&ws.slug);
    let path = auto_path(ws);
    let mut rec: Value = store::load_json(&path).unwrap_or_else(|_| json!({}));
    let t = |k: &str, r: &Value| r[k].as_str().and_then(|x| chrono::DateTime::parse_from_rfc3339(x).ok()).map(|x| x.with_timezone(&chrono::Utc));
    match waiting_for(&st, running) {
        Some("error") => {
            let n = rec["n"].as_u64().unwrap_or(0) as u32;
            match auto_retry(n, st.updated, now()) {
                AutoRetry::Wait => Ok(None),
                AutoRetry::Retry if resume => {
                    rec["n"] = json!(n + 1);
                    store::save_json(&path, &rec)?;
                    crate::ops::event(ws, "kickoff_auto_retry", json!({"try": n + 1, "error": st.error}))?;
                    spawn_advance(ws);
                    Ok(Some(format!("automatic retry {} of {}", n + 1, AUTO_RETRY_MIN.len())))
                }
                AutoRetry::Retry => Ok(None),
                AutoRetry::Ask => {
                    let stamp = st.updated.to_rfc3339();
                    if rec["asked"].as_str() == Some(stamp.as_str()) || crate::streaks::open_gate_of(ws, "kickoff_help").is_some() {
                        return Ok(None);
                    }
                    let summary = format!(
                        "The kickoff of {} failed {} automatic retries (10 min, 30 min, 2 h apart). Last error: {}. Approve to retry it again; reject to leave it stopped.",
                        ws.slug,
                        AUTO_RETRY_MIN.len(),
                        clip(st.error.as_deref().unwrap_or("?"), 500)
                    );
                    let id = crate::ops::open_gate(ws, "kickoff_help", &summary, json!({"error": st.error, "since": stamp}))?;
                    rec["asked"] = json!(stamp);
                    store::save_json(&path, &rec)?;
                    Ok(Some(format!("retries used up: asked you in gate {id}")))
                }
            }
        }
        Some("entry") => {
            if let Some(o) = rec.as_object_mut() {
                o.remove("n");
                o.remove("asked");
            }
            let last = t("entry_poll", &rec).unwrap_or(st.updated).max(st.updated);
            if !resume || now() - last < chrono::Duration::minutes(ENTRY_POLL_MIN) {
                return Ok(None);
            }
            rec["entry_poll"] = json!(now());
            store::save_json(&path, &rec)?;
            spawn_advance(ws);
            Ok(Some("re-checking Kaggle entry".into()))
        }
        _ if !running && path.exists() => {
            let _ = std::fs::remove_file(&path);
            Ok(None)
        }
        _ => Ok(None),
    }
}

/// The `kickoff_help` gate was approved: a new series of automatic retries, the first now.
pub fn retry_now(ws: &Ws) -> Result<()> {
    let _ = std::fs::remove_file(auto_path(ws));
    if !is_running(&ws.slug) {
        spawn_advance(ws);
    }
    Ok(())
}

/// GPU hours a week the user gave this competition at kickoff (None = no kickoff).
#[allow(dead_code)] // for the supervisor's shared Kaggle client (GPU session cap)
pub fn gpu_hours_week(ws: &Ws) -> Option<f64> {
    load_draft(ws).ok()?.contract.get("gpu_hours_week")?.value.as_f64()
}

// ---------------------------------------------------------------------------------------------
// Control-socket routing
// ---------------------------------------------------------------------------------------------

fn p_str<'a>(p: &'a Value, k: &str) -> Result<&'a str> {
    p.get(k).and_then(|v| v.as_str()).with_context(|| format!("missing string param '{k}'"))
}

pub fn state_view(ws: &Ws, st: &KState) -> Value {
    let mut v = serde_json::to_value(st).unwrap_or(Value::Null);
    let running = is_running(&st.slug);
    v["running"] = json!(running);
    v["progress"] = json!(progress(ws));
    v["waiting_on_user"] = json!(waiting_for(st, running).is_some());
    v["waiting_for"] = json!(waiting_for(st, running));
    if st.stage == Stage::Draft || st.stage == Stage::Approved {
        if let Ok(d) = load_draft(ws) {
            v["screen"] = json!(render_screen(&d, st));
            v["toml"] = json!(render_toml(&d));
            v["blockers"] = json!(d.blockers);
            v["draft"] = json!(draft_view(&d));
            v["must_confirm"] = json!(must_confirm(&d));
        }
    }
    v
}

fn str_map(v: Option<&Value>) -> BTreeMap<String, String> {
    match v {
        Some(Value::Object(m)) => m.iter().map(|(k, v)| (k.clone(), v.as_str().map(String::from).unwrap_or_else(|| v.to_string()))).collect(),
        _ => BTreeMap::new(),
    }
}

/// `kickoff.edit|approve` edits: a structured `draft`, else a `toml`.
fn apply_edit(slug: &str, params: &Value) -> Result<Option<Vec<String>>> {
    if let Some(d) = params.get("draft").filter(|d| !d.is_null()) {
        let d: hk_proto::KickoffDraft = serde_json::from_value(d.clone()).context("draft")?;
        return Ok(Some(edit_draft(slug, &d)?.1));
    }
    match params.get("toml").and_then(|v| v.as_str()).filter(|t| !t.is_empty()) {
        Some(t) => Ok(Some(edit(slug, t)?.1)),
        None => Ok(None),
    }
}

/// `kickoff.start|answer|approve|reject|edit|state` and `directions.list|add|retire|edit`.
pub async fn rpc(method: &str, params: Value) -> Result<Value> {
    let wait = params.get("wait").and_then(|v| v.as_bool()).unwrap_or(false);
    match method {
        "kickoff.start" => {
            let comp = p_str(&params, "comp").or_else(|_| p_str(&params, "url"))?;
            let text = params.get("text").and_then(|v| v.as_str()).unwrap_or("");
            let max_rounds = params.get("max_rounds").and_then(|v| v.as_u64()).map(|n| n as u32);
            let st = start(comp, params.get("slug").and_then(|v| v.as_str()), text, max_rounds, wait).await?;
            Ok(state_view(&ws_for(&st.slug)?, &st))
        }
        "kickoff.answer" => {
            let slug = p_str(&params, "slug")?;
            let answers = str_map(params.get("answers"));
            let notes = str_map(params.get("notes"));
            let go = params.get("go").and_then(|v| v.as_bool()).unwrap_or(false);
            let st = answer(slug, &answers, &notes, go, wait).await?;
            Ok(state_view(&ws_for(slug)?, &st))
        }
        "kickoff.edit" => {
            let slug = p_str(&params, "slug")?;
            let changed = apply_edit(slug, &params)?.context("kickoff.edit needs 'draft' or 'toml'")?;
            let ws = ws_for(slug)?;
            let st = load_state(&ws)?.context("no kickoff")?;
            let mut v = state_view(&ws, &st);
            v["changed"] = json!(changed);
            Ok(v)
        }
        "kickoff.approve" => {
            let slug = p_str(&params, "slug")?;
            prepare_approve(slug, &params)?;
            let st = approve(slug).await?;
            Ok(state_view(&ws_for(slug)?, &st))
        }
        "kickoff.reject" => {
            let slug = p_str(&params, "slug")?;
            let st = reject(slug).await?;
            Ok(state_view(&ws_for(slug)?, &st))
        }
        "kickoff.state" => {
            let slug = p_str(&params, "slug")?;
            let ws = ws_for(slug)?;
            let st = load_state(&ws)?.with_context(|| format!("no kickoff for '{slug}'"))?;
            Ok(state_view(&ws, &st))
        }
        "directions.list" => {
            let ws = ws_open(p_str(&params, "slug")?)?;
            Ok(json!({"directions": crate::directions::list(&ws)?}))
        }
        "directions.add" => {
            let ws = ws_open(p_str(&params, "slug")?)?;
            let text = p_str(&params, "text")?;
            let source = params.get("source").and_then(|v| v.as_str()).unwrap_or("app");
            let (class, compiled) = class_for(&ws, text, &params).await?;
            Ok(json!({"direction": crate::directions::add(&ws, text, class, compiled, source)?}))
        }
        "directions.retire" => {
            let ws = ws_open(p_str(&params, "slug")?)?;
            Ok(json!({"direction": crate::directions::retire(&ws, p_str(&params, "id")?)?}))
        }
        "directions.edit" => {
            let ws = ws_open(p_str(&params, "slug")?)?;
            let text = p_str(&params, "text")?;
            let (class, compiled) = if params.get("class").is_some() || params.get("classify").and_then(|v| v.as_bool()).unwrap_or(false) { class_for(&ws, text, &params).await.map(|(c, v)| (Some(c), v))? } else { (None, params.get("compiled").cloned().unwrap_or(Value::Null)) };
            Ok(json!({"direction": crate::directions::edit(&ws, p_str(&params, "id")?, text, class, compiled)?}))
        }
        other => bail!("unknown method {other}"),
    }
}

/// The class of a new direction: given by the caller, else classified by Sonnet (no tools).
async fn class_for(ws: &Ws, text: &str, params: &Value) -> Result<(DirClass, Value)> {
    let compiled = params.get("compiled").cloned().unwrap_or(Value::Null);
    if let Some(c) = params.get("class").and_then(|v| v.as_str()) {
        return Ok((DirClass::parse(c).with_context(|| format!("unknown class '{c}' (constraint|avoid|idea|preference)"))?, compiled));
    }
    let comp = crate::ops::load_comp(ws)?;
    let prompt = format!(
        "MODE: draft (classification only). Competition `{}`, metric {}. Classify this ONE user direction; reply with {{\"directions\": [{{\"n\": 1, \"class\": ..., \"terms\"|\"compile\": ...}}]}} only.\n\nUSER DIRECTIONS (numbered, verbatim):\n1. \"{}\"",
        comp.competition, comp.metric, text
    );
    let (v, _) = ask_json(ws, "classifier", INTERVIEWER_SYSTEM, &prompt).await?;
    let d = v.as_ref().and_then(|v| v.pointer("/directions/0")).cloned().unwrap_or(Value::Null);
    let class = d.get("class").and_then(|x| x.as_str()).and_then(DirClass::parse).unwrap_or(DirClass::Preference);
    let compiled = match class {
        DirClass::Constraint => d.get("compile").cloned().unwrap_or(compiled),
        DirClass::Avoid => json!({"terms": d.get("terms").cloned().unwrap_or(json!([]))}),
        _ => Value::Null,
    };
    Ok((class, compiled))
}

// ---------------------------------------------------------------------------------------------
// `hk new`: the terminal experience
// ---------------------------------------------------------------------------------------------

/// `--answers <file>` (tests / scripted runs): `{"text": "...", "rounds": [{"1": "b", "go": true} | "accept"], "approve": false}`.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct Script {
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub rounds: Vec<Value>,
    #[serde(default)]
    pub approve: bool,
    #[serde(default)]
    pub max_rounds: Option<u32>,
}

/// One line from the terminal. With no terminal input (stdin closed: a background run or a
/// pipe), the kickoff stops here instead of re-prompting forever (30 Nov 2026: a background
/// `hk new` wrote a 20 GB log). Its state is saved; it continues in the app or with `hk new`.
fn read_line() -> String {
    let mut s = String::new();
    match std::io::stdin().read_line(&mut s) {
        Ok(0) | Err(_) => {
            println!("\nno terminal input: the kickoff is saved and waits; answer it in the app, or run `hk new` again in a terminal");
            std::process::exit(3);
        }
        Ok(_) => s.trim_end_matches(['\n', '\r']).to_string(),
    }
}

fn print_questions(st: &KState) {
    println!("\nINTERVIEW round {} of at most {} (Enter = recommended, a letter, your own words, or g = enough, go)", st.round, st.max_rounds);
    for (i, q) in st.questions.iter().enumerate() {
        println!("\n {}. {}  [{}]", i + 1, q.text, q.coverage);
        for o in &q.options {
            println!("    {}{}) {}", if o.key == q.recommended { "*" } else { " " }, o.key, o.label);
        }
    }
}

pub async fn cli_new(target: &str, slug: Option<String>, text: Option<String>, script_file: Option<PathBuf>) -> Result<()> {
    let script: Option<Script> = match &script_file {
        Some(p) => Some(serde_json::from_str(&std::fs::read_to_string(p)?).with_context(|| format!("parse {}", p.display()))?),
        None => None,
    };
    subscribe(Box::new(|_slug, kind, data| match kind {
        "kickoff.progress" => println!("  · {}", data["line"].as_str().unwrap_or("")),
        _ => {}
    }));
    let comp = onboard::parse_comp_ref(target)?;
    let slug = slug.unwrap_or_else(|| onboard::ws_slug_for(&comp));
    let ws = ws_for(&slug)?;
    let resuming = load_state(&ws)?.is_some();
    let text = if resuming {
        String::new()
    } else if let Some(t) = text.or_else(|| script.as_ref().and_then(|s| s.text.clone())) {
        t
    } else {
        println!("Your goals and directions for {comp} (free text; a blank line ends it):");
        let mut lines = vec![];
        loop {
            let l = read_line();
            if l.trim().is_empty() {
                break;
            }
            lines.push(l);
        }
        lines.join("\n")
    };
    println!("{} kickoff of {comp} into workspace {slug}\nONBOARDING", if resuming { "resuming the" } else { "starting the" });
    let mut st = start(&comp, Some(&slug), &text, script.as_ref().and_then(|s| s.max_rounds), true).await?;
    let mut round_ix = 0usize;
    loop {
        match st.stage {
            Stage::NeedsEntry => {
                if script.is_some() {
                    println!("not entered: join https://www.kaggle.com/competitions/{comp}/rules and run again");
                    return Ok(());
                }
                println!("\nOpen https://www.kaggle.com/competitions/{comp}/rules, Join and accept the rules (the harness never does this), then press Enter.");
                read_line();
                st = advance(&ws).await?;
            }
            Stage::Interview => {
                print_questions(&st);
                let mut answers = BTreeMap::new();
                let mut go = false;
                match &script {
                    Some(s) => {
                        let r = s.rounds.get(round_ix).cloned().unwrap_or(json!("accept"));
                        round_ix += 1;
                        if let Value::Object(m) = &r {
                            for (k, v) in m {
                                if k == "go" {
                                    go = v.as_bool().unwrap_or(false);
                                } else if let Some(v) = v.as_str() {
                                    answers.insert(k.clone(), v.to_string());
                                }
                            }
                        }
                        println!("\n  (scripted answers: {}{})", if answers.is_empty() { "all recommended".to_string() } else { answers.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(" ") }, if go { ", then go" } else { "" });
                    }
                    None => {
                        for (i, q) in st.questions.iter().enumerate() {
                            print!("  {}> ", i + 1);
                            use std::io::Write;
                            let _ = std::io::stdout().flush();
                            let a = read_line();
                            if a.trim() == "g" {
                                go = true;
                                break;
                            }
                            if !a.trim().is_empty() {
                                answers.insert(q.id.clone(), a.trim().to_string());
                            }
                        }
                    }
                }
                println!("\n  ... thinking");
                st = answer(&slug, &answers, &BTreeMap::new(), go, true).await?;
            }
            Stage::Draft => {
                let d = load_draft(&ws)?;
                println!("\n{}", render_screen(&d, &st));
                if let Some(s) = &script {
                    if s.approve {
                        // The screen above showed every must-confirm field; the script approves.
                        record_confirmation(&ws, &d, &must_confirm(&d), "hk new (script)")?;
                        st = approve(&slug).await?;
                        continue;
                    }
                    println!("approval pending (scripted run: not approved). Edit {} and approve with `hk new {comp} --slug {slug}` or `hk gate approve {slug} {}`.", toml_path(&ws).display(), st.gate.clone().unwrap_or_default());
                    return Ok(());
                }
                println!("[y] approve (confirms the fields marked must-confirm: {})  [n] reject  [e] edit kickoff.toml", must_confirm(&d).join(", "));
                match read_line().trim() {
                    "y" => {
                        record_confirmation(&ws, &d, &must_confirm(&d), "hk new")?;
                        st = approve(&slug).await?;
                    }
                    "n" => {
                        reject(&slug).await?;
                        println!("kickoff rejected; the workspace stays for reference");
                        return Ok(());
                    }
                    "e" => {
                        let editor = std::env::var("VISUAL").or_else(|_| std::env::var("EDITOR")).unwrap_or_else(|_| "vi".into());
                        let p = toml_path(&ws);
                        let before = std::fs::read_to_string(&p)?;
                        std::process::Command::new(&editor).arg(&p).status().with_context(|| format!("run {editor}"))?;
                        let after = std::fs::read_to_string(&p)?;
                        if after != before {
                            match edit(&slug, &after) {
                                Ok((_, ch)) => println!("updated: {}", if ch.is_empty() { "nothing changed".into() } else { ch.join(", ") }),
                                Err(e) => {
                                    println!("kickoff.toml not applied: {e:#}");
                                    std::fs::write(&p, &before)?;
                                }
                            }
                        }
                        st = load_state(&ws)?.context("state")?;
                    }
                    _ => {}
                }
            }
            Stage::Approved => {
                println!("approved. The supervisor (`hk start`) picks {slug} up and starts the loop; plan v1 is in place, so the first strategist run is skipped.");
                return Ok(());
            }
            Stage::Rejected => {
                println!("this kickoff was rejected");
                return Ok(());
            }
            Stage::Onboarding | Stage::Drafting => st = advance(&ws).await?,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_kickoff_retries_with_backoff_then_asks() {
        let t0 = chrono::Utc::now();
        let at = |m: i64| t0 + chrono::Duration::minutes(m);
        assert_eq!(auto_retry(0, t0, at(5)), AutoRetry::Wait);
        assert_eq!(auto_retry(0, t0, at(10)), AutoRetry::Retry);
        assert_eq!(auto_retry(1, t0, at(29)), AutoRetry::Wait);
        assert_eq!(auto_retry(1, t0, at(30)), AutoRetry::Retry);
        assert_eq!(auto_retry(2, t0, at(119)), AutoRetry::Wait);
        assert_eq!(auto_retry(2, t0, at(120)), AutoRetry::Retry);
        assert_eq!(auto_retry(3, t0, at(0)), AutoRetry::Ask, "every retry used");
    }

    fn facts() -> Facts {
        let mut f = Facts { competition: "titanic".into(), ..Default::default() };
        let fact = |v: Value, e: &str| Field::new(v, Tag::Fact, e);
        f.set("metric", fact(json!("accuracy"), "Evaluation: \"This is known as accuracy.\""));
        f.set("direction", fact(json!("max"), "metric registry"));
        f.set("task", Field::new(json!("binary"), Tag::Inferred, "target int64 2 values"));
        f.set("scorer", Field::new(json!("holdout"), Tag::Inferred, "labelled train"));
        f.set("id_col", fact(json!("PassengerId"), "header"));
        f.set("target_cols", fact(json!(["Survived"]), "header"));
        f.set("train_file", fact(json!("train.csv"), "files"));
        f.set("test_file", fact(json!("test.csv"), "files"));
        f.set("sample_submission", fact(json!("gender_submission.csv"), "files"));
        f.set("daily_submission_cap", fact(json!(10), "rules: maximum of 10 entries per day"));
        f.set("deadline", fact(json!("2030-01-01"), "list"));
        f.set("modality", Field::new(json!("tabular"), Tag::Inferred, "ext"));
        f.set("public_code", Field::new(json!("ideas_only"), Tag::Default, "holdout default"));
        f.set("cv", Field::new(json!("stratified"), Tag::Inferred, "no flags"));
        f
    }

    #[test]
    fn exclusion_questions_only_on_a_strong_split_and_answers_reach_the_contract() {
        let mut f = facts();
        // No probe, or a weak train/test split: no question.
        assert!(exclusion_questions(&f).is_empty());
        f.probe = Some(json!({"adversarial": {"auc": 0.7, "top": [["exit_code", 0.9]]}}));
        assert!(exclusion_questions(&f).is_empty());
        f.probe = Some(json!({"adversarial": {"auc": 0.95, "top": [["exit_code", 0.6], ["PassengerId", 0.2], ["Fare", 0.3], ["Age", 0.26], ["Sex", 0.1]]}}));
        let qs = exclusion_questions(&f);
        assert_eq!(qs.iter().map(|q| q.coverage.as_str()).collect::<Vec<_>>(), vec!["exclusion:exit_code", "exclusion:Fare"], "the id is never asked; at most 2");
        assert!(qs.iter().all(|q| q.recommended == "a" && q.options[0].selects.starts_with("param:keep_feature=")));
        assert!(qs.iter().all(|q| q.options.iter().all(|o| valid_selects(&o.selects, &[]))));
        // Time columns separate train from test by design: never asked.
        let mut g = facts();
        g.probe = Some(json!({"adversarial": {"auc": 0.99, "top": [["week", 0.9], ["sale_date", 0.5]]}}));
        assert!(exclusion_questions(&g).is_empty());
        // A column the pages already exclude is not asked again.
        f.set("exclude_features", Field::new(json!([{"column": "exit_code", "reason": "rules", "tag": "fact", "quote": "rules: \"x\""}]), Tag::Fact, "pages"));
        assert_eq!(exclusion_questions(&f).len(), 2);
        assert!(exclusion_questions(&f).iter().all(|q| q.coverage != "exclusion:exit_code"));
        // Answers: exclude Fare, keep Age; the quoted exit_code stays. Unanswered = keep.
        let mut st = kstate("");
        st.answers.push(Answer { qid: "r1x1".into(), coverage: "exclusion:Fare".into(), value: "b".into(), selects: Some("param:exclude_feature=Fare".into()), label: "exclude it".into(), recommended: false, note: None });
        st.answers.push(Answer { qid: "r1x2".into(), coverage: "exclusion:Age".into(), value: "a".into(), selects: Some("param:keep_feature=Age".into()), label: "keep it".into(), recommended: true, note: None });
        let c = build_contract(&f, &st);
        let ex = c.get("exclude_features").unwrap();
        assert_eq!(ex.tag, Tag::Answer);
        assert_eq!(ex.value.as_array().unwrap().iter().filter_map(|e| e["column"].as_str()).collect::<Vec<_>>(), vec!["exit_code", "Fare"]);
        assert!(!c.contains_key("exclude_feature") && !c.contains_key("keep_feature"), "no stray param keys");
        let d = Draft { contract: c, ..Default::default() };
        assert!(must_confirm(&d).contains(&"exclude_features".to_string()));
        let comp = comp_from_draft(&d).unwrap();
        assert_eq!(comp.exclude_features.iter().map(|e| (e.column.as_str(), e.tag.as_str())).collect::<Vec<_>>(), vec![("exit_code", "fact"), ("Fare", "answer")]);
        // Keeping the quoted column overrides the page (the user decides).
        st.answers.push(Answer { qid: "r1x3".into(), coverage: "exclusion:exit_code".into(), value: "a".into(), selects: Some("param:keep_feature=exit_code".into()), label: "keep it".into(), recommended: true, note: None });
        let c = build_contract(&f, &st);
        assert_eq!(c["exclude_features"].value.as_array().unwrap().len(), 1);
        // Nothing to exclude: no field, nothing extra to confirm.
        assert!(!build_contract(&facts(), &kstate("")).contains_key("exclude_features"));
    }

    fn kstate(text: &str) -> KState {
        KState {
            slug: "tk".into(),
            competition: "titanic".into(),
            user_text: text.into(),
            stage: Stage::Interview,
            round: 0,
            max_rounds: MAX_ROUNDS,
            questions: vec![],
            answers: vec![],
            candidates: vec![],
            coverage: init_coverage(&facts()),
            converged: false,
            go: false,
            stop_reason: None,
            gate: None,
            usage: BTreeMap::new(),
            notes: vec![],
            error: None,
            updated: now(),
        }
    }

    fn cands() -> Vec<Candidate> {
        vec![Candidate { id: "A".into(), bet: "gbdt".into(), family: "gbdt".into() }, Candidate { id: "B".into(), bet: "linear".into(), family: "linear".into() }]
    }

    #[test]
    fn json_extraction() {
        assert_eq!(extract_json("{\"a\": 1}").unwrap()["a"], 1);
        assert_eq!(extract_json("Sure!\n```json\n{\"a\": {\"b\": \"}\"}}\n```\nthanks").unwrap()["a"]["b"], "}");
        assert!(extract_json("no json here").is_none());
        assert!(extract_json("[1,2]").is_none());
        assert_eq!(extract_json("{bad} then {\"ok\": true}").unwrap()["ok"], true);
    }

    /// docs/mechanics.md: the hidden test size is asked at kickoff; CV columns, GPU hours and the
    /// Code Requirements contract move from the draft into `Comp`.
    #[test]
    fn mechanics_contract_fields() {
        let mut f = facts();
        assert_eq!(init_coverage(&f)["hidden_test"].status, "n/a", "not a code competition");
        f.set("code_competition", Field::new(json!(true), Tag::Fact, "overview: \"This is a Code Competition\""));
        for (k, v, q) in [("code_cpu_limit_h", json!(9.0), "CPU Notebook <= 9 hours run-time"), ("code_gpu_limit_h", json!(9.0), "GPU Notebook <= 9 hours run-time"), ("code_internet", json!(false), "Internet access disabled"), ("code_output_file", json!("submission.csv"), "must be named submission.csv")] {
            f.set(k, Field::new(v, Tag::Fact, format!("code-requirements: \"{q}\"")));
        }
        let mut st = kstate("I want a medal");
        st.coverage = init_coverage(&f);
        assert_eq!(st.coverage["hidden_test"].status, "open", "unknown hidden test size: asked");
        let c = build_contract(&f, &st);
        assert_eq!(c["hidden_rows"].tag, Tag::Ask);
        let d = Draft { slug: "t".into(), competition: "titanic".into(), contract: c, plan: Plan::default(), phase: "baseline".into(), directions: vec![], seed_ideas: vec![], plan_errors: vec![], warnings: vec![], blockers: vec![] };
        assert!(blockers(&d, &f).iter().any(|b| b.contains("hidden_rows")), "{:?}", blockers(&d, &f));
        st.answers.push(Answer { qid: "r1q1".into(), coverage: "hidden_test".into(), value: "a".into(), selects: Some("param:hidden_rows=50,000".into()), label: "about 50k".into(), recommended: true, note: None });
        st.answers.push(Answer { qid: "r1q2".into(), coverage: "gpu_budget".into(), value: "b".into(), selects: Some("param:gpu_hours_week=12".into()), label: "12 h".into(), recommended: true, note: None });
        assert!(valid_param("hidden_rows", "50,000") && valid_param("cv", "group_time") && !valid_param("cv", "kfold"));
        let mut d = Draft { contract: build_contract(&f, &st), ..d };
        assert!(!blockers(&d, &f).iter().any(|b| b.contains("code.")), "{:?}", blockers(&d, &f));
        let comp = comp_from_draft(&d).unwrap();
        let code = comp.code.unwrap();
        assert_eq!((code.hidden_rows, code.output_file.as_str(), code.internet), (Some(50_000), "submission.csv", false));
        assert_eq!(comp.gpu_hours_week, 12.0);
        assert_eq!(comp.cv.unwrap().scheme, crate::cv::Scheme::Stratified);
        // A time scheme needs its column.
        d.contract.insert("cv".into(), Field::new(json!("time"), Tag::Answer, "r2q1"));
        assert!(blockers(&d, &f).iter().any(|b| b.starts_with("cv:")));
        d.contract.insert("cv_time_col".into(), Field::new(json!("date"), Tag::Answer, "r2q2"));
        assert!(!blockers(&d, &f).iter().any(|b| b.starts_with("cv:")));
        assert_eq!(comp_from_draft(&d).unwrap().cv.unwrap().time_col.as_deref(), Some("date"));
        // A task the loop can't run blocks the approval (never a silent binary).
        d.contract.insert("task".into(), Field::new(json!("multilabel"), Tag::Answer, "r2q3"));
        assert!(blockers(&d, &f).iter().any(|b| b.starts_with("task \"multilabel\"")), "{:?}", blockers(&d, &f));
    }

    #[test]
    fn coverage_and_question_filters() {
        let cov = init_coverage(&facts());
        assert_eq!(cov["cv"].status, "n/a", "no probe flags: CV is not asked");
        let mut f2 = facts();
        f2.cv_flags.push("time: ...".into());
        assert_eq!(init_coverage(&f2)["cv"].status, "open");
        let mut cov2 = cov.clone();
        cov2.get_mut("public_code").unwrap().status = "resolved".into();
        let raw = json!([
            {"coverage": "gpu_budget", "text": "How many GPU hours a week may this use?", "options": [
                {"key": "a", "label": "None", "selects": "param:gpu_hours_week=0"},
                {"key": "b", "label": "Ten", "selects": "param:gpu_hours_week=10"}], "recommended": "a"},
            {"coverage": "ambition", "text": "Which target?", "options": [
                {"key": "a", "label": "Top 3", "selects": "param:target=top-3"},
                {"key": "b", "label": "Also top 3", "selects": "param:target=top-3"}], "recommended": "a"},
            {"coverage": "public_code", "text": "May we fork notebooks?", "options": [
                {"label": "no", "selects": "param:public_code=ideas_only"}, {"label": "yes", "selects": "param:public_code=ensemble_allowed"}]},
            {"coverage": "autonomy_risk", "text": "Auto probes? And what reserve?", "options": [
                {"label": "x", "selects": "param:auto_lb_probe=true"}, {"label": "y", "selects": "param:auto_lb_probe=false"}]},
            {"coverage": "candidate", "text": "Which final submissions should we pick?", "options": [
                {"label": "A", "selects": "cand:A"}, {"label": "B", "selects": "cand:B"}]},
            {"coverage": "candidate", "text": "Which first bet?", "options": [
                {"label": "A", "selects": "cand:A"}, {"label": "B", "selects": "cand:B"}, {"label": "Z", "selects": "cand:Z"}, {"label": "bad", "selects": "param:wat=1"}], "recommended": "b"},
            {"coverage": "external_data", "text": "External data?", "options": [
                {"label": "none", "selects": "param:external_data=none"}, {"label": "allow", "selects": "param:external_data=allowlist"}]},
            {"coverage": "hypotheses", "text": "Test the cabin-deck idea?", "options": [
                {"label": "yes", "selects": "param:hypotheses=cabin deck"}, {"label": "no", "selects": "param:risk=conservative"}]},
            {"coverage": "no_gos", "text": "Any hard no-go?", "options": [
                {"label": "no NNs", "selects": "param:no_go=neural nets"}, {"label": "none", "selects": "param:risk=balanced"}]},
            {"coverage": "weird", "text": "Favourite colour?", "options": []}
        ]);
        let (kept, dropped) = filter_questions(&raw, 1, &cov2, &cands());
        let texts: Vec<&str> = kept.iter().map(|q| q.text.as_str()).collect();
        assert_eq!(texts, vec!["How many GPU hours a week may this use?", "Which first bet?", "External data?", "Test the cabin-deck idea?"], "{dropped:?}");
        assert!(dropped.iter().any(|d| d.contains("same plan")));
        assert!(dropped.iter().any(|d| d.contains("already resolved")));
        assert!(dropped.iter().any(|d| d.contains("compound")));
        assert!(dropped.iter().any(|d| d.contains("endgame")));
        assert!(dropped.iter().any(|d| d.contains("cap")));
        assert!(dropped.iter().any(|d| d.contains("unknown coverage")));
        // Invalid options dropped; recommendation kept by position; ids by round.
        let bet = &kept[1];
        assert_eq!(bet.options.len(), 2);
        assert_eq!(bet.recommended, "b");
        assert_eq!(bet.id, "r1q2");
        assert!(valid_selects("param:gpu_hours_week=12.5", &[]) && !valid_selects("param:gpu_hours_week=999", &[]) && !valid_selects("cand:A", &[]));
    }

    #[test]
    fn answers_caps_and_stop() {
        let mut st = kstate("I want a medal. No neural networks.");
        st.candidates = cands();
        st.questions = filter_questions(
            &json!([
                {"coverage": "candidate", "text": "Which first bet?", "options": [{"label": "A", "selects": "cand:A"}, {"label": "B", "selects": "cand:B"}], "recommended": "a"},
                {"coverage": "gpu_budget", "text": "GPU hours?", "options": [{"label": "0", "selects": "param:gpu_hours_week=0"}, {"label": "10", "selects": "param:gpu_hours_week=10"}], "recommended": "b"},
                {"coverage": "hypotheses", "text": "Your hypothesis?", "options": [{"label": "none", "selects": "param:hypotheses=none"}, {"label": "deck", "selects": "param:hypotheses=deck"}]}
            ]),
            1,
            &st.coverage,
            &st.candidates,
        )
        .0;
        st.round = 1;
        let mut a = BTreeMap::new();
        a.insert("1".to_string(), "b".to_string());
        a.insert("r1q3".to_string(), "Families travelling together share fate".to_string());
        let rec = record_answers(&mut st, &a, &BTreeMap::new());
        assert_eq!(rec[0].selects.as_deref(), Some("cand:B"));
        assert_eq!(st.candidates.len(), 1, "a candidate choice keeps only that candidate");
        assert!(rec[1].recommended && rec[1].selects.as_deref() == Some("param:gpu_hours_week=10"), "unanswered = recommended");
        assert!(rec[2].selects.is_none(), "free text recorded verbatim");
        assert_eq!(st.coverage["gpu_budget"].status, "resolved");
        assert!(st.questions.is_empty());
        assert!(stop_reason(&st).is_none());
        st.round = MAX_ROUNDS;
        assert!(stop_reason(&st).unwrap().contains("5-round cap"));
        st.round = 1;
        st.go = true;
        assert_eq!(stop_reason(&st).unwrap(), "you said go");
        st.go = false;
        for c in st.coverage.values_mut() {
            c.status = "resolved".into();
        }
        assert!(stop_reason(&st).unwrap().contains("resolved"));
        // Contract: answers become "your answer"; free text becomes a direction.
        let c = build_contract(&facts(), &st);
        assert_eq!(c["gpu_hours_week"].tag, Tag::Answer);
        assert_eq!(c["gpu_hours_week"].value, json!(10.0));
        assert_eq!(c["metric"].tag, Tag::Fact);
        assert_eq!(c["auto_lb_probe"].tag, Tag::Default);
        let (texts, warn) = direction_texts(&st);
        assert_eq!(texts, vec!["I want a medal.", "No neural networks.", "Families travelling together share fate"]);
        assert!(warn.is_empty());
        let many = kstate(&(1..=15).map(|i| format!("- direction number {i}")).collect::<Vec<_>>().join("\n"));
        let (t, w) = direction_texts(&many);
        assert_eq!(t.len(), 12);
        assert!(w[0].contains("first 12"));
        assert_eq!(split_directions("1. Trees only\n* No NNs; ok\n\n2) Use the Cabin deck. Also titles!"), vec!["Trees only", "No NNs; ok", "Use the Cabin deck.", "Also titles!"]);
    }

    #[test]
    fn plan_v1_checks() {
        let today = NaiveDate::from_ymd_opt(2026, 11, 28).unwrap();
        let ok = Plan { bet: "LightGBM baseline.".into(), champion_family: "gbdt".into(), kill_criterion: "holdout accuracy below 0.80 by 2026-12-05".into(), review_at: Some("2026-12-05".into()) };
        assert!(check_plan(&ok, "baseline", "accuracy", today).is_empty());
        assert!(check_plan(&ok, "Explore", "accuracy", today).is_empty());
        assert!(check_plan(&ok, "exploit", "accuracy", today)[0].contains("phase"));
        let long = Plan { bet: "word ".repeat(121), ..ok.clone() };
        assert!(check_plan(&long, "baseline", "accuracy", today)[0].contains("121 words"));
        let no_num = Plan { kill_criterion: "accuracy stalls by 2026-12-05".into(), ..ok.clone() };
        assert!(check_plan(&no_num, "baseline", "accuracy", today).iter().any(|e| e.contains("threshold")));
        let no_metric = Plan { kill_criterion: "score below 0.8 by 2026-12-05".into(), ..ok.clone() };
        assert!(check_plan(&no_metric, "baseline", "accuracy", today).iter().any(|e| e.contains("metric")));
        let no_date = Plan { kill_criterion: "accuracy below 0.8 next week".into(), ..ok.clone() };
        assert!(check_plan(&no_date, "baseline", "accuracy", today).iter().any(|e| e.contains("date")));
        let far = Plan { review_at: Some("2026-12-09".into()), ..ok.clone() };
        assert!(check_plan(&far, "baseline", "accuracy", today).iter().any(|e| e.contains("11 days")));
        let (dp, ph) = default_plan(&facts(), today);
        assert!(check_plan(&dp, &ph, "accuracy", today).is_empty(), "{:?}", check_plan(&dp, &ph, "accuracy", today));
        // Aliases count as the metric name.
        let auc = Plan { kill_criterion: "ROC AUC below 0.7 by 2026-12-01".into(), ..ok };
        assert!(check_plan(&auc, "baseline", "auc", today).is_empty());
    }

    #[test]
    fn toml_round_trip_and_edits() {
        let st = kstate("No neural networks.");
        let mut d = Draft {
            slug: "tk".into(),
            competition: "titanic".into(),
            contract: build_contract(&facts(), &st),
            plan: Plan { bet: "LightGBM \"baseline\"\nwith folds".into(), champion_family: "gbdt".into(), kill_criterion: "holdout accuracy below 0.8 by 2026-12-01".into(), review_at: Some("2026-12-01".into()) },
            phase: "baseline".into(),
            directions: vec![DraftDirection { text: "No neural networks.".into(), class: DirClass::Avoid, compiled: json!({"terms": ["neural network"]}), enforcement: "x".into() }],
            seed_ideas: vec![IdeaDraft { text: "Title from Name".into(), mechanism: "titles encode age and status".into(), test: "holdout gain > 0.005".into(), family: Some("gbdt".into()), priority: Some(2), refs: vec!["kickoff".into()], parent: None, research: None, runtime_h: None }],
            ..Default::default()
        };
        let t = render_toml(&d);
        let parsed = parse_toml(&t).unwrap();
        assert_eq!(parsed.tables["contract"]["metric"], json!("accuracy"));
        assert_eq!(parsed.tables["contract"]["target_cols"], json!(["Survived"]));
        assert_eq!(parsed.tables["plan"]["bet"], json!("LightGBM \"baseline\"\nwith folds"));
        let unchanged = apply_toml(&mut d.clone(), &t).unwrap();
        assert!(unchanged.is_empty(), "{unchanged:?}");
        let edited = t.replace("auto_lb_probe = true", "auto_lb_probe = false").replace("class = \"avoid\"", "class = \"preference\"") + "\n[[directions]]\ntext = \"Keep it simple\"\nclass = \"preference\"\n";
        let ch = apply_toml(&mut d, &edited).unwrap();
        assert!(ch.contains(&"auto_lb_probe".to_string()) && ch.contains(&"directions".to_string()));
        assert_eq!(d.contract["auto_lb_probe"].tag, Tag::Answer);
        assert_eq!(d.directions.len(), 2);
        assert_eq!(d.directions[0].class, DirClass::Preference);
        assert!(apply_toml(&mut d.clone(), &t.replace("[contract]", "[contract]\nbogus = 1")).unwrap_err().contains("bogus"));
        assert!(apply_toml(&mut d.clone(), &t.replace("class = \"avoid\"", "class = \"maybe\"")).is_err());
        assert!(parse_toml("[a]\nx = unquoted").is_err());
        assert!(parse_toml("x = 1").is_err());
        let c = comp_from_draft(&d).unwrap();
        assert!(!c.autonomy.auto_lb_probe);
        assert_eq!((c.metric.as_str(), c.direction, c.task, c.daily_submission_cap), ("accuracy", Direction::Max, Task::Binary, 10));
        assert_eq!(c.final_deadline.as_deref(), Some("2030-01-01"));
    }

    fn mock(f: impl FnMut(&str, &str) -> String + 'static) {
        MOCK.with(|m| *m.borrow_mut() = Some(Box::new(f)));
    }

    fn seed_ws(home: &std::path::Path, slug: &str) -> Ws {
        TEST_HOME.with(|t| *t.borrow_mut() = Some(home.to_path_buf()));
        let ws = ws_for(slug).unwrap();
        std::fs::create_dir_all(dir(&ws)).unwrap();
        let mut f = facts();
        f.done = vec!["meta".into(), "files".into(), "pages".into(), "extract".into(), "probe".into(), "derive".into()];
        f.set("entered", Field::new(json!(true), Tag::Fact, "list"));
        onboard::save_facts(&ws, &f).unwrap();
        ws
    }

    /// The whole flow with a mocked model: start (resume from saved facts) → questions →
    /// answers → draft + kickoff gate → state survives a "restart" → approve → directions,
    /// tombstone, ideas, skipped first strategist run.
    #[tokio::test]
    async fn approval_flow_and_resume() {
        let home = tempfile::tempdir().unwrap();
        let slug = "tk-flow";
        let ws = seed_ws(home.path(), slug);
        // Pre-create the state as `start` would, then let the onboarding resume from facts.json.
        let mut st = kstate("No neural networks. Never submit without asking me. Try the cabin deck letter.");
        st.slug = slug.into();
        st.stage = Stage::Onboarding;
        st.coverage = BTreeMap::new();
        save_state(&ws, &mut st).unwrap();
        let calls = std::rc::Rc::new(std::cell::Cell::new(0));
        let c2 = calls.clone();
        mock(move |role, prompt| {
            c2.set(c2.get() + 1);
            assert_eq!(role, "interviewer");
            if prompt.starts_with("MODE: round") {
                json!({"candidates": [{"id": "A", "bet": "LightGBM on engineered titles", "family": "gbdt"}, {"id": "B", "bet": "logistic regression", "family": "linear"}],
                       "questions": [
                         {"coverage": "candidate", "text": "Which first bet?", "options": [{"label": "GBDT", "selects": "cand:A"}, {"label": "Linear", "selects": "cand:B"}], "recommended": "a"},
                         {"coverage": "gpu_budget", "text": "GPU hours a week?", "options": [{"label": "none", "selects": "param:gpu_hours_week=0"}, {"label": "5", "selects": "param:gpu_hours_week=5"}], "recommended": "a"},
                         {"coverage": "no_gos", "text": "Anything never to try?", "options": [{"label": "NNs", "selects": "param:no_go=neural nets"}, {"label": "nothing", "selects": "param:risk=balanced"}]}],
                       "settled_by_text": [{"item": "no_gos", "quote": "No neural networks."}, {"item": "ambition", "quote": "a quote that is not there"}],
                       "converged": false}).to_string()
            } else {
                assert!(prompt.contains("1. \"No neural networks.\""));
                json!({"plan": {"bet": "LightGBM with title and family-size features.", "champion_family": "gbdt", "kill_criterion": "holdout accuracy below 0.80 by 2026-12-01", "review_at": (now() + chrono::Duration::days(3)).format("%Y-%m-%d").to_string(), "phase": "baseline"},
                       "seed_ideas": [{"text": "Extract the title from Name", "mechanism": "titles encode age, sex and status", "test": "holdout accuracy gain > 0.005", "family": "gbdt", "priority": 2},
                                      {"text": "Train a small neural network on one-hot features", "mechanism": "nonlinear interactions between class and sex", "test": "holdout gain > 0.005", "family": "nn-tabular", "priority": 4}],
                       "directions": [{"n": 1, "class": "avoid", "terms": ["neural network"]}, {"n": 2, "class": "constraint", "compile": {"auto_lb_probe": false}}, {"n": 3, "class": "idea"}]}).to_string()
            }
        });
        let st = advance(&ws).await.unwrap();
        assert_eq!(st.stage, Stage::Interview);
        assert_eq!(st.round, 1);
        let qs: Vec<&str> = st.questions.iter().map(|q| q.coverage.as_str()).collect();
        assert_eq!(qs, vec!["candidate", "gpu_budget"], "no_gos was settled by the user's own text");
        assert_eq!(st.coverage["no_gos"].status, "resolved");
        assert_eq!(st.coverage["ambition"].status, "open", "an invented quote settles nothing");
        // Resume: the open questions come back without another model call.
        let n = calls.get();
        let again = advance(&ws).await.unwrap();
        assert_eq!((again.round, calls.get()), (1, n));
        // Answer and go → draft + gate.
        let st = answer(slug, &BTreeMap::new(), &BTreeMap::new(), true, true).await.unwrap();
        assert_eq!(st.stage, Stage::Draft, "{:?}", st.error);
        let gate = st.gate.clone().unwrap();
        let d = load_draft(&ws).unwrap();
        assert!(d.blockers.is_empty(), "{:?}", d.blockers);
        assert_eq!(d.directions.iter().map(|x| x.class).collect::<Vec<_>>(), vec![DirClass::Avoid, DirClass::Constraint, DirClass::Idea]);
        assert!(d.directions[1].enforcement.contains("LB probes off"));
        assert_eq!(d.contract["auto_lb_probe"].value, json!(false), "the contract shows what the direction enforces");
        assert!(d.contract["auto_lb_probe"].evidence.contains("direction D2"));
        assert_eq!(d.contract["gpu_hours_week"].tag, Tag::Answer);
        let comp = crate::ops::load_comp(&ws).unwrap();
        assert!(!comp.approved && !comp.autonomy.auto_lb_probe);
        assert_eq!(crate::context::load_plan(&ws).unwrap().champion_family, "gbdt");
        let gates = crate::ops::gates(&ws).unwrap();
        assert_eq!(gates[&gate].kind, "kickoff");
        assert!(!gates.values().any(|g| g.kind == "mission"), "the kickoff gate replaces the mission gate");
        let screen = render_screen(&d, &st);
        assert!(screen.contains("PLAN v1  (checks pass)") && screen.contains("D1 [avoid] \"No neural networks.\"") && screen.contains("* metric"));
        assert!(std::fs::read_to_string(toml_path(&ws)).unwrap().contains("[[directions]]"));
        // rpc routing: state, edit, unknown method.
        let v = rpc("kickoff.state", json!({"slug": slug})).await.unwrap();
        assert_eq!(v["stage"], "draft");
        assert!(v["screen"].as_str().unwrap().contains("KICKOFF DRAFT"));
        let edited = v["toml"].as_str().unwrap().replace("target = \"top-3 on the private leaderboard\"", "target = \"a gold medal\"");
        let v = rpc("kickoff.edit", json!({"slug": slug, "toml": edited})).await.unwrap();
        assert_eq!(v["changed"], json!(["target"]));
        assert_eq!(crate::ops::load_comp(&ws).unwrap().target, "a gold medal");
        assert!(rpc("kickoff.nope", json!({})).await.is_err());
        assert!(rpc("kickoff.answer", json!({"slug": slug})).await.is_err(), "no open questions in the draft stage");
        // The structured draft: the same data as kickoff.toml, editable without parsing TOML.
        let v = rpc("kickoff.state", json!({"slug": slug})).await.unwrap();
        let mut dr: hk_proto::KickoffDraft = serde_json::from_value(v["draft"].clone()).unwrap();
        let metric = dr.fields.iter().find(|f| f.key == "metric").unwrap();
        assert!(metric.must_confirm && metric.tag == "fact");
        assert_eq!(dr.directions[0].class, "avoid");
        assert!(!dr.directions[1].enforcement.is_empty());
        let mc: Vec<String> = serde_json::from_value(v["must_confirm"].clone()).unwrap();
        assert!(mc.contains(&"metric".to_string()) && !mc.contains(&"target_cols".to_string()));
        for f in dr.fields.iter_mut().filter(|f| f.key == "target") {
            f.value = json!("top 5%");
        }
        let v = rpc("kickoff.edit", json!({"slug": slug, "draft": dr})).await.unwrap();
        assert_eq!(v["changed"], json!(["target"]));
        assert_eq!(v["draft"]["fields"].as_array().unwrap().iter().find(|f| f["key"] == "target").unwrap()["tag"], "answer");
        let mut bad = dr.clone();
        bad.directions[0].class = "maybe".into();
        assert!(rpc("kickoff.edit", json!({"slug": slug, "draft": bad})).await.is_err());
        // Approval with ticks must cover every must-confirm field.
        let e = rpc("kickoff.approve", json!({"slug": slug, "confirmed": ["metric"]})).await.unwrap_err();
        assert!(format!("{e:#}").contains("confirm these values first"), "{e:#}");
        // G09: no other path approves a kickoff whose must-confirm fields were never confirmed:
        // `hk gate approve` / Slack (both end in ops::gate_decide), and `kickoff.approve` without
        // `confirmed`. The refusal is recorded.
        let e = crate::ops::gate_decide(&ws, &gate, true).await.unwrap_err();
        assert!(format!("{e:#}").contains("must-confirm"), "{e:#}");
        assert!(rpc("kickoff.approve", json!({"slug": slug})).await.is_err());
        assert!(!crate::ops::load_comp(&ws).unwrap().approved);
        assert_eq!(crate::ops::gates(&ws).unwrap()[&gate].status, GateStatus::Open);
        assert!(crate::store::read_jsonl::<crate::model::Event>(&ws.events()).unwrap().iter().any(|e| e.kind == "approval_refused"));
        // A confirmation is for the values confirmed: an edit afterwards voids it.
        record_confirmation(&ws, &load_draft(&ws).unwrap(), &mc, "test").unwrap();
        assert!(confirmation_ok(&ws).is_ok());
        let mut dr2: hk_proto::KickoffDraft = serde_json::from_value(rpc("kickoff.state", json!({"slug": slug})).await.unwrap()["draft"].clone()).unwrap();
        let before = dr2.fields.iter().find(|f| f.key == "submission_reserve").unwrap().value.clone();
        for f in dr2.fields.iter_mut().filter(|f| f.key == "submission_reserve") {
            f.value = json!(2);
        }
        rpc("kickoff.edit", json!({"slug": slug, "draft": dr2})).await.unwrap();
        assert!(confirmation_ok(&ws).is_err(), "submission_reserve changed after it was confirmed");
        for f in dr2.fields.iter_mut().filter(|f| f.key == "submission_reserve") {
            f.value = before.clone();
        }
        rpc("kickoff.edit", json!({"slug": slug, "draft": dr2})).await.unwrap();
        // Approve through the app's API: held for the undo window like any irreversible gate.
        use crate::serve::tests::{idle_runner, test_cfg, FakeClock};
        let sup = crate::serve::Supervisor::new(test_cfg(home.path()), idle_runner(Default::default()), std::sync::Arc::new(|_: &str, _: &str| {}), FakeClock::new());
        let window = std::time::Duration::from_millis(200);
        let api = crate::api::Api::new(sup, crate::api::Mode::Live, crate::api::ApiCfg { undo_window: window, kaggle_dir: home.path().join("kaggle"), ring: 64, queue: 8, tail: false, tail_every: window, signal: std::sync::Arc::new(|_: &str| Err("none".to_string())) });
        let _ = std::fs::remove_file(dir(&ws).join("confirmed.json"));
        let e = api.dispatch("gate.approve", json!({"slug": slug, "id": gate})).await.unwrap_err();
        assert!(format!("{e:?}").contains("must-confirm"), "the app's plain gate.approve is refused too: {e:?}");
        let v = api.dispatch("kickoff.approve", json!({"slug": slug, "confirmed": mc})).await.unwrap();
        assert_eq!(v["deferred"], json!(true), "{v}");
        assert_eq!(v["stage"], "draft", "nothing happens inside the window");
        let tok = v["undo_token"].as_str().unwrap().to_string();
        assert!(api.dispatch("kickoff.approve", json!({"slug": slug, "confirmed": mc})).await.is_err(), "one decision at a time");
        api.dispatch("gate.undo", json!({"token": tok})).await.unwrap();
        assert!(!crate::ops::load_comp(&ws).unwrap().approved, "undone: nothing applied");
        assert_eq!(crate::ops::gates(&ws).unwrap()[&gate].status, GateStatus::Open);
        let v = api.dispatch("kickoff.approve", json!({"slug": slug, "confirmed": mc})).await.unwrap();
        assert_eq!(v["deferred"], json!(true));
        tokio::time::sleep(window * 4).await;
        let v = rpc("kickoff.state", json!({"slug": slug})).await.unwrap();
        assert_eq!(v["stage"], "approved");
        let comp = crate::ops::load_comp(&ws).unwrap();
        assert!(comp.approved);
        let dirs = crate::directions::list(&ws).unwrap();
        assert_eq!(dirs.len(), 3);
        assert_eq!(dirs[0].text, "No neural networks.", "verbatim");
        let tomb = crate::ideas::tombstones(&ws).unwrap();
        assert_eq!(tomb.len(), 1);
        assert_eq!(tomb[0].source, "user");
        let ideas = crate::ideas::list(&ws).unwrap();
        // Idea direction → user idea; seed 1 accepted; seed 2 (a neural network) refused by the user's avoid.
        assert!(ideas.iter().any(|i| i.source == IdeaSource::User && i.draft.text == "Try the cabin deck letter."));
        assert!(ideas.iter().any(|i| i.source == IdeaSource::Strategist && i.draft.text.contains("title")));
        assert!(!ideas.iter().any(|i| i.draft.text.contains("neural")));
        let s = crate::context::load_state(&ws).unwrap();
        assert_eq!(s.strategist_runs, 1, "plan v1 exists: the first strategist run is skipped");
        assert_eq!(crate::ops::gates(&ws).unwrap()[&gate].status, GateStatus::Approved);
        // Directions are in every role's system prompt, the experimenter's included (wave 2, T2).
        let sp = crate::context::system_prompt(&ws, &comp, "strategist");
        assert!(sp.contains("USER DIRECTIONS") && sp.contains("\"No neural networks.\""));
        assert!(crate::context::system_prompt(&ws, &comp, "auditor").contains("verdict_submit"));
        assert!(crate::context::system_prompt(&ws, &comp, "experimenter").contains("USER DIRECTIONS"));
        // directions.* over rpc.
        let v = rpc("directions.add", json!({"slug": slug, "text": "Prefer explainable models", "class": "preference", "source": "cli"})).await.unwrap();
        assert_eq!(v["direction"]["id"], "D4");
        let v = rpc("directions.retire", json!({"slug": slug, "id": "D1"})).await.unwrap();
        assert_eq!(v["direction"]["status"], "retired");
        let v = rpc("directions.list", json!({"slug": slug})).await.unwrap();
        assert_eq!(v["directions"].as_array().unwrap().len(), 4);
        assert!(rpc("directions.add", json!({"slug": slug, "text": "x", "class": "bogus"})).await.is_err());
        MOCK.with(|m| *m.borrow_mut() = None);
    }

    #[test]
    fn notes_reach_the_transcript_and_the_directions() {
        let mut st = kstate("Aim high.");
        st.questions = vec![Question { id: "q1".into(), coverage: "gpu_budget".into(), text: "GPU?".into(), options: vec![Opt { key: "a".into(), label: "none".into(), selects: "param:gpu_hours_week=0".into() }], recommended: "a".into() }];
        let notes: BTreeMap<String, String> = [("1".to_string(), "Keep GPU for the image comp".to_string())].into_iter().collect();
        let rec = record_answers(&mut st, &BTreeMap::new(), &notes);
        assert_eq!(rec[0].note.as_deref(), Some("Keep GPU for the image comp"));
        assert!(transcript_text(&st).contains("user's note: \"Keep GPU for the image comp\""));
        let (dirs, _) = direction_texts(&st);
        assert!(dirs.contains(&"Keep GPU for the image comp".to_string()), "a note is a direction candidate, verbatim");
    }

    #[test]
    fn progress_lines_are_stored_with_their_evidence() {
        let home = tempfile::tempdir().unwrap();
        let ws = seed_ws(home.path(), "tk-prog");
        push(&ws, "kickoff.progress", json!({"key": "metric", "line": "metric: accuracy [fact; evaluation: \"accuracy; higher\"]"}));
        push(&ws, "kickoff.progress", json!({"key": "direction", "line": "direction: max [default (not asked); harness]"}));
        push(&ws, "kickoff.progress", json!({"key": "probe", "line": "probe kernel: pushing ..."}));
        let p = progress(&ws);
        assert_eq!(p.len(), 3);
        assert_eq!((p[0].value.as_deref(), p[0].tag.as_deref(), p[0].evidence.as_deref()), (Some("accuracy"), Some("fact"), Some("evaluation: \"accuracy; higher\"")));
        assert_eq!(p[1].tag.as_deref(), Some("default"));
        assert!(p[2].tag.is_none() && p[2].line.starts_with("probe kernel"));
        let mut st = kstate("");
        st.slug = "tk-prog".into();
        st.stage = Stage::Onboarding;
        let v = state_view(&ws, &st);
        assert_eq!(v["progress"].as_array().unwrap().len(), 3, "kickoff.get carries them after a restart");
    }

    /// Starting again after a reject begins a fresh kickoff: the old interview and draft are
    /// archived, the onboarding facts stay.
    #[tokio::test]
    async fn restart_after_reject() {
        let home = tempfile::tempdir().unwrap();
        let slug = "tk-again";
        let ws = seed_ws(home.path(), slug);
        let mut st = kstate("old goals");
        st.slug = slug.into();
        st.stage = Stage::Rejected;
        save_state(&ws, &mut st).unwrap();
        std::fs::write(dir(&ws).join("draft.json"), "{}").unwrap();
        mock(|_, _| "not json".to_string());
        let st = start("titanic", Some(slug), "new goals", None, false).await.unwrap();
        assert_ne!(st.stage, Stage::Rejected, "a fresh kickoff, not the rejected one");
        assert_eq!(st.user_text, "new goals");
        assert!(onboard::load_facts(&ws).unwrap().is_some(), "the onboarding facts stay");
        let archived: Vec<_> = std::fs::read_dir(dir(&ws)).unwrap().filter_map(|e| e.ok()).filter(|e| e.file_name().to_string_lossy().starts_with("rejected-")).collect();
        assert_eq!(archived.len(), 1);
        assert!(archived[0].path().join("draft.json").exists() && archived[0].path().join("state.json").exists());
        // A kickoff that is still going is resumed, not restarted.
        let again = start("titanic", Some(slug), "other goals", None, false).await.unwrap();
        assert_eq!(again.user_text, "new goals");
    }

    #[tokio::test]
    async fn defaults_when_the_model_fails() {
        let home = tempfile::tempdir().unwrap();
        let slug = "tk-fail";
        let ws = seed_ws(home.path(), slug);
        let mut st = kstate("");
        st.slug = slug.into();
        st.stage = Stage::Onboarding;
        save_state(&ws, &mut st).unwrap();
        mock(|_, _| "I cannot produce JSON today".to_string());
        let st = advance(&ws).await.unwrap();
        // No questions survive → interview ends → default plan draft.
        assert_eq!(st.stage, Stage::Draft);
        assert!(st.notes.iter().any(|n| n.contains("no JSON")));
        let d = load_draft(&ws).unwrap();
        assert!(d.plan_errors.is_empty() && d.blockers.is_empty(), "{:?} {:?}", d.plan_errors, d.blockers);
        assert!(d.warnings.iter().any(|w| w.contains("default plan")));
        assert_eq!(d.plan.champion_family, "gbdt");
        MOCK.with(|m| *m.borrow_mut() = None);
    }
}
