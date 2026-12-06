//! Kickoff onboarding (docs/serve-kickoff.md B, step 2): the facts card.
//!
//! Code, deterministic: entry, deadlines, limits, files, sample-submission columns, the probe
//! kernel, task type, metric → direction (registry), scorer type, feasibility, public-code and
//! CV defaults. Sonnet (no tools) only extracts metric / code-competition / internet /
//! external-data / timeline facts from page text, and every value must quote the page or it
//! falls back to "ask the user".
//!
//! Every step's result is saved in `kickoff/facts.json`, so a restarted kickoff resumes.

use crate::kjobs::{self, Kaggle};
use crate::metrics;
use crate::model::*;
use crate::paths::Ws;
use crate::store;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

/// Where a contract value came from (shown on the approval screen).
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Tag {
    /// Straight from the Kaggle CLI, a file, the probe kernel, or a verified page quote.
    Fact,
    /// Derived by code from facts (task type from the target dtype, CV default).
    Inferred,
    /// The user's answer.
    Answer,
    /// Not asked: the harness default.
    Default,
    /// Unknown: the user must say.
    Ask,
}

impl Tag {
    pub fn word(self) -> &'static str {
        match self {
            Tag::Fact => "fact",
            Tag::Inferred => "inferred",
            Tag::Answer => "your answer",
            Tag::Default => "default (not asked)",
            Tag::Ask => "ASK",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Field {
    pub value: Value,
    pub tag: Tag,
    #[serde(default)]
    pub evidence: String,
}

impl Field {
    pub fn new(value: Value, tag: Tag, evidence: impl Into<String>) -> Field {
        Field { value, tag, evidence: evidence.into() }
    }
    pub fn str(&self) -> String {
        match &self.value {
            Value::String(s) => s.clone(),
            Value::Null => String::new(),
            v => v.to_string(),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Facts {
    pub competition: String,
    pub fields: BTreeMap<String, Field>,
    /// Steps finished (resume skips them): meta, files, pages, extract, probe, derive.
    #[serde(default)]
    pub done: Vec<String>,
    /// Probe flags that make CV a question: "time: ...", "group: ...".
    #[serde(default)]
    pub cv_flags: Vec<String>,
    #[serde(default)]
    pub feasibility: Vec<String>,
    /// Set when the scorer is not supported in M1 (LB-only, simulator).
    #[serde(default)]
    pub unsupported: Option<String>,
    #[serde(default)]
    pub probe: Option<Value>,
    /// Extractor token usage.
    #[serde(default)]
    pub usage: Usage,
}

impl Facts {
    pub fn get(&self, k: &str) -> Option<&Field> {
        self.fields.get(k)
    }
    pub fn s(&self, k: &str) -> String {
        self.get(k).map(|f| f.str()).unwrap_or_default()
    }
    pub fn set(&mut self, k: &str, f: Field) {
        self.fields.insert(k.to_string(), f);
    }
    /// Set only if the key is missing or still "ask".
    pub fn fill(&mut self, k: &str, f: Field) {
        if self.get(k).map_or(true, |x| x.tag == Tag::Ask) {
            self.set(k, f);
        }
    }
    pub fn is_done(&self, step: &str) -> bool {
        self.done.iter().any(|d| d == step)
    }
}

pub fn kickoff_dir(ws: &Ws) -> PathBuf {
    ws.root.join("kickoff")
}

pub fn facts_path(ws: &Ws) -> PathBuf {
    kickoff_dir(ws).join("facts.json")
}

pub fn load_facts(ws: &Ws) -> Result<Option<Facts>> {
    let p = facts_path(ws);
    if !p.exists() {
        return Ok(None);
    }
    Ok(Some(store::load_json(&p)?))
}

pub fn save_facts(ws: &Ws, f: &Facts) -> Result<()> {
    crate::paths::ensure_dir(&kickoff_dir(ws))?;
    store::save_json(&facts_path(ws), f)
}

/// `https://www.kaggle.com/competitions/<c>/...`, `kaggle.com/c/<c>`, or a bare slug → `<c>`.
pub fn parse_comp_ref(s: &str) -> Result<String> {
    let t = s.trim().trim_end_matches('/');
    let slug = if t.contains("kaggle.com") {
        let after = t.split("kaggle.com/").nth(1).unwrap_or("");
        let mut parts = after.split('/');
        match parts.next() {
            Some("competitions") | Some("c") => parts.next().unwrap_or("").to_string(),
            _ => bail!("not a Kaggle competition URL: {s}"),
        }
    } else {
        t.to_string()
    };
    // Kept as written: competition refs can carry capitals (enveda-CASMI26-...). The listing
    // match is case-insensitive and onboarding adopts Kaggle's spelling.
    let slug = slug.split(['?', '#']).next().unwrap_or("").to_string();
    if slug.is_empty() || slug.len() > 100 || !slug.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        bail!("cannot read a competition slug from {s:?}");
    }
    Ok(slug)
}

/// A workspace slug (≤ 40 chars, lowercase, digits, '-') from a competition slug.
pub fn ws_slug_for(comp: &str) -> String {
    let s: String = comp.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let mut s = s.trim_matches('-').to_string();
    if s.len() > 40 {
        s.truncate(40);
        s = s.trim_end_matches('-').to_string();
    }
    s
}

// ---------------------------------------------------------------------------------------------
// Read-only Kaggle CLI calls not wrapped by kjobs (allowlist still enforced)
// ---------------------------------------------------------------------------------------------

async fn kaggle_ro(args: &[&str]) -> Result<String> {
    kjobs::check_allowed(args)?;
    let bin = std::env::var("HK_KAGGLE_BIN").unwrap_or_else(|_| "kaggle".to_string());
    let mut last = String::new();
    for attempt in 0..3 {
        let out = tokio::time::timeout(Duration::from_secs(180), tokio::process::Command::new(&bin).args(args).stdin(std::process::Stdio::null()).kill_on_drop(true).output()).await;
        match out {
            Ok(Ok(o)) if o.status.success() => return Ok(String::from_utf8_lossy(&o.stdout).to_string()),
            Ok(Ok(o)) => {
                last = format!("{}\n{}", String::from_utf8_lossy(&o.stderr).trim(), String::from_utf8_lossy(&o.stdout).trim());
                if kjobs::classify_failure(&last) == kjobs::FailClass::Permanent {
                    break;
                }
            }
            Ok(Err(e)) => bail!("cannot run kaggle: {e}"),
            Err(_) => last = "timed out".into(),
        }
        tokio::time::sleep(Duration::from_secs(5 * (attempt + 1))).await;
    }
    bail!("kaggle {}: {}", args.join(" "), kjobs::tail(last.trim(), 400))
}

/// The `competitions list -s` row whose ref is exactly this competition.
pub fn pick_listing(rows: &[Value], comp: &str) -> Option<Value> {
    rows.iter().find(|r| r.get("ref").and_then(|x| x.as_str()).and_then(|x| x.trim_end_matches('/').rsplit('/').next()).map(|x| x.eq_ignore_ascii_case(comp)).unwrap_or(false)).cloned()
}

/// Kaggle's own spelling of the competition ref from a listing row.
fn listing_ref(row: &Value) -> Option<String> {
    row.get("ref").and_then(|x| x.as_str()).and_then(|x| x.trim_end_matches('/').rsplit('/').next()).map(String::from)
}

/// All pages with content in ONE call. CLI quirk: only the trailing positional is honoured, so
/// the competition goes in twice (`pages <c> list <c>`).
async fn fetch_pages(comp: &str) -> Result<Vec<(String, String)>> {
    let out = kaggle_ro(&["competitions", "pages", comp, "list", comp, "--format", "json", "--content"]).await?;
    let v = kjobs::parse_json_output(&out)?.context("pages: no JSON in CLI output")?;
    let arr = v.as_array().cloned().unwrap_or_default();
    Ok(arr
        .iter()
        .filter_map(|p| {
            let name = p.get("name")?.as_str()?.to_string();
            let html = p.get("content").and_then(|c| c.as_str()).unwrap_or("");
            Some((name, kjobs::html_to_text(html)))
        })
        .collect())
}

/// About 6k tokens per page.
pub const PAGE_MAX_BYTES: usize = 24 * 1024;

fn page_file(name: &str) -> String {
    let s: String = name.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
    format!("{}.txt", s.trim_matches('_'))
}

pub fn load_pages(ws: &Ws) -> Vec<(String, String)> {
    let p: Option<Vec<(String, String)>> = std::fs::read_to_string(kickoff_dir(ws).join("pages.json")).ok().and_then(|t| serde_json::from_str(&t).ok());
    p.unwrap_or_default()
}

// ---------------------------------------------------------------------------------------------
// Quotes
// ---------------------------------------------------------------------------------------------

fn norm(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// Is `quote` (≥ 8 chars after normalisation) a substring of one of the pages? Returns the page name.
pub fn quote_in_pages<'a>(quote: &str, pages: &'a [(String, String)]) -> Option<&'a str> {
    let q = norm(quote.trim().trim_matches('"').trim_end_matches('…').trim_end_matches("..."));
    if q.chars().count() < 8 {
        return None;
    }
    pages.iter().find(|(_, t)| norm(t).contains(&q)).map(|(n, _)| n.as_str())
}

/// Does the page line(s) holding `quote` also name `name`? (A data page writes "- col: what it
/// is"; a quote of the description alone still belongs to that column.)
pub fn quote_names<'a>(quote: &str, name: &str, pages: &'a [(String, String)]) -> Option<&'a str> {
    let q = norm(quote.trim().trim_matches('"').trim_end_matches('…').trim_end_matches("..."));
    if q.chars().count() < 8 || name.is_empty() {
        return None;
    }
    for (n, t) in pages {
        for line in t.lines() {
            let l = norm(line);
            if l.contains(&q) && line.to_lowercase().contains(&name.to_lowercase()) {
                return Some(n.as_str());
            }
        }
        // A quote across lines: fall back to the whole quote naming the column.
        if norm(t).contains(&q) && quote.to_lowercase().contains(&name.to_lowercase()) {
            return Some(n.as_str());
        }
    }
    None
}

/// Dates the rules and timeline use, to YYYY-MM-DD.
pub fn parse_date(s: &str) -> Option<String> {
    let t = s.trim().trim_end_matches(['.', ',']);
    for f in ["%B %d, %Y", "%b %d, %Y", "%m/%d/%Y", "%Y-%m-%d", "%d %B %Y"] {
        if let Ok(d) = chrono::NaiveDate::parse_from_str(t, f) {
            return Some(d.format("%Y-%m-%d").to_string());
        }
    }
    let head: String = t.chars().take(10).collect();
    chrono::NaiveDate::parse_from_str(&head, "%Y-%m-%d").ok().map(|d| d.format("%Y-%m-%d").to_string())
}

/// Facts code can read straight off the pages, each with its quote.
pub fn regex_facts(pages: &[(String, String)]) -> Vec<(String, Field)> {
    let mut out = vec![];
    let res: Vec<(&str, regex::Regex)> = vec![
        ("daily_submission_cap", regex::Regex::new(r"(?i)(?:maximum|up to|at most)\s+(?:of\s+)?(\d+)\s+(?:entries|submissions)\s+per\s+day").unwrap()),
        ("final_picks", regex::Regex::new(r"(?i)select\s+up\s+to\s+(\d+)\s+final\s+submissions?").unwrap()),
        ("code_competition", regex::Regex::new(r"(?i)(this is a code competition|submissions to this competition must be made through notebooks)").unwrap()),
        ("internet", regex::Regex::new(r"(?i)internet access\s+(?:is\s+)?(disabled|enabled|not allowed|allowed)").unwrap()),
        ("runtime_limit", regex::Regex::new(r"(?i)(CPU|GPU) Notebook\s*<=\s*(\d+)\s*hours run-?time").unwrap()),
        // V2 (lbtrust.rs): Kaggle's leaderboard note, "calculated with approximately 20% of the test data".
        ("public_share", regex::Regex::new(r"(?i)approximately\s+(\d{1,2}(?:\.\d+)?)\s*%\s+of\s+the\s+test\s+data").unwrap()),
    ];
    let date_re = regex::Regex::new(r"(?i)(entry deadline|team merger deadline|final submission deadline)\s*[:\-–]?\s*([A-Z][a-z]+\.? \d{1,2}, \d{4}|\d{1,2}/\d{1,2}/\d{4}|\d{4}-\d{2}-\d{2})").unwrap();
    for (name, text) in pages {
        for (key, re) in &res {
            if out.iter().any(|(k, _): &(String, Field)| k == key) {
                continue;
            }
            if let Some(c) = re.captures(text) {
                let quote = c.get(0).unwrap().as_str().to_string();
                let value = match *key {
                    "daily_submission_cap" | "final_picks" => json!(c[1].parse::<u64>().unwrap_or(0)),
                    "code_competition" => json!(true),
                    "internet" => json!(matches!(c[1].to_lowercase().as_str(), "enabled" | "allowed")),
                    "runtime_limit" => json!(format!("{} {} h", &c[1], &c[2])),
                    "public_share" => c[1].parse::<f64>().ok().filter(|p| *p > 0.0 && *p < 100.0).map(|p| json!(p / 100.0)).unwrap_or(Value::Null),
                    _ => Value::Null,
                };
                out.push((key.to_string(), Field::new(value, Tag::Fact, format!("{name}: \"{quote}\""))));
            }
        }
        for c in date_re.captures_iter(text) {
            let key = match c[1].to_lowercase().as_str() {
                "entry deadline" => "entry_deadline",
                "team merger deadline" => "merger_deadline",
                _ => "final_deadline",
            };
            if out.iter().any(|(k, _)| k == key) {
                continue;
            }
            if let Some(d) = parse_date(&c[2]) {
                out.push((key.to_string(), Field::new(json!(d), Tag::Fact, format!("{name}: \"{}\"", &c[0]))));
            }
        }
    }
    out
}

/// Apply the Sonnet extractor's output: keep only values whose quote is in a page.
pub fn apply_extraction(facts: &mut Facts, ex: &Value, pages: &[(String, String)]) -> Vec<String> {
    let mut notes = vec![];
    let q = |v: &Value| v.get("quote").and_then(|x| x.as_str()).unwrap_or("").to_string();
    // Metric: the quote is matched against the registry by code; the model's name is ignored.
    if let Some(m) = ex.get("metric") {
        let quote = q(m);
        match (quote_in_pages(&quote, pages), metrics::match_quote(&quote)) {
            (Some(page), Some(spec)) => {
                facts.fill("metric", Field::new(json!(spec.name), Tag::Fact, format!("{page}: \"{}\"", quote.trim())));
            }
            (None, _) if !quote.is_empty() => notes.push(format!("metric quote not found on any page: \"{}\"", crate::kickoff::clip(&quote, 80))),
            _ => {}
        }
    }
    for key in ["code_competition", "internet"] {
        if let Some(v) = ex.get(key) {
            let quote = q(v);
            match (quote_in_pages(&quote, pages), v.get("value").and_then(|x| x.as_bool())) {
                (Some(page), Some(b)) => facts.fill(key, Field::new(json!(b), Tag::Fact, format!("{page}: \"{}\"", quote.trim()))),
                (None, Some(_)) if !quote.is_empty() => notes.push(format!("{key}: quote not on any page; ask")),
                _ => {}
            }
        }
    }
    if let Some(v) = ex.get("external_data") {
        let quote = q(v);
        let val = v.get("value").and_then(|x| x.as_str()).unwrap_or("");
        if matches!(val, "allowed" | "not_allowed" | "allowed_with_conditions") {
            match quote_in_pages(&quote, pages) {
                Some(page) => facts.fill("external_data_rules", Field::new(json!(val), Tag::Fact, format!("{page}: \"{}\"", quote.trim()))),
                None => notes.push("external data: quote not on any page; ask".into()),
            }
        }
    }
    // The data dictionary and stated exclusions (docs/ontology.md): quote-verified here, column
    // names checked against the probe's columns once it has run (`check_columns`).
    let mut dict = vec![];
    for c in ex.get("columns").and_then(|c| c.as_array()).into_iter().flatten().take(60) {
        let name = c.get("name").and_then(|x| x.as_str()).unwrap_or("").trim();
        let meaning = c.get("meaning").and_then(|x| x.as_str()).unwrap_or("").trim();
        if name.is_empty() || meaning.is_empty() || name.chars().count() > 80 {
            continue;
        }
        if let Some(page) = quote_names(&q(c), name, pages) {
            dict.push(json!({"name": name, "meaning": crate::kickoff::clip(meaning, 120), "page": page}));
        }
    }
    if !dict.is_empty() {
        facts.fill("data_dictionary", Field::new(json!(dict), Tag::Fact, "column meanings quoted from the competition pages"));
    }
    let mut excl = vec![];
    for e in ex.get("exclusions").and_then(|c| c.as_array()).into_iter().flatten().take(10) {
        let col = e.get("column").and_then(|x| x.as_str()).unwrap_or("").trim();
        let quote = q(e);
        match quote_names(&quote, col, pages) {
            Some(page) => excl.push(json!({"column": col, "reason": crate::kickoff::clip(e.get("reason").and_then(|x| x.as_str()).unwrap_or(""), 120), "tag": "fact", "quote": format!("{page}: \"{}\"", quote.trim())})),
            None if !col.is_empty() => notes.push(format!("exclusion of `{col}`: no page line with the quote names it; not applied")),
            None => {}
        }
    }
    if !excl.is_empty() {
        facts.fill("exclude_features", Field::new(json!(excl), Tag::Fact, "the competition pages say these columns must not be used"));
    }
    if let Some(arr) = ex.get("timeline").and_then(|t| t.as_array()) {
        for t in arr {
            let quote = q(t);
            let key = match t.get("event").and_then(|e| e.as_str()).unwrap_or("") {
                "entry_deadline" => "entry_deadline",
                "merger_deadline" => "merger_deadline",
                "final_deadline" => "final_deadline",
                _ => continue,
            };
            let date = t.get("date").and_then(|d| d.as_str()).and_then(parse_date);
            if let (Some(page), Some(d)) = (quote_in_pages(&quote, pages), date) {
                facts.fill(key, Field::new(json!(d), Tag::Fact, format!("{page}: \"{}\"", quote.trim())));
            }
        }
    }
    notes
}

// ---------------------------------------------------------------------------------------------
// Files
// ---------------------------------------------------------------------------------------------

/// Modality from file extensions (by bytes).
pub fn modality(files: &[(String, u64)]) -> &'static str {
    let mut by: BTreeMap<&'static str, u64> = BTreeMap::new();
    for (n, b) in files {
        let ext = n.rsplit('.').next().unwrap_or("").to_lowercase();
        let k = match ext.as_str() {
            "csv" | "parquet" | "feather" | "tsv" | "xlsx" => "tabular",
            "jpg" | "jpeg" | "png" | "tif" | "tiff" | "dcm" | "bmp" | "webp" => "image",
            "wav" | "mp3" | "ogg" | "flac" => "audio",
            "mp4" | "avi" | "mov" => "video",
            "txt" | "json" | "jsonl" => "text",
            "npy" | "npz" | "h5" | "hdf5" | "pkl" => "arrays",
            "zip" | "gz" | "7z" | "tar" => "archive",
            _ => "other",
        };
        *by.entry(k).or_default() += b.max(&1);
    }
    by.into_iter().max_by_key(|(_, b)| *b).map(|(k, _)| k).unwrap_or("unknown")
}

/// Train / test / sample-submission names guessed from the file list.
pub fn guess_files(names: &[String]) -> (Option<String>, Option<String>, Option<String>) {
    let tab = |n: &&String| {
        let l = n.to_lowercase();
        l.ends_with(".csv") || l.ends_with(".parquet")
    };
    let base = |n: &String| n.rsplit('/').next().unwrap_or(n).to_lowercase();
    let sample = names.iter().filter(tab).find(|n| base(n).contains("sample_submission") || base(n).contains("sample-submission"))
        .or_else(|| names.iter().filter(tab).find(|n| base(n).contains("submission")))
        .cloned();
    let train = names.iter().filter(tab).find(|n| base(n) == "train.csv" || base(n) == "train.parquet").or_else(|| names.iter().filter(tab).find(|n| base(n).contains("train"))).cloned();
    let test = names.iter().filter(tab).find(|n| base(n) == "test.csv" || base(n) == "test.parquet").or_else(|| names.iter().filter(tab).find(|n| base(n).contains("test") && Some(*n) != sample.as_ref())).cloned();
    let b = |o: Option<String>| o.map(|n| n.rsplit('/').next().unwrap_or(&n).to_string());
    (b(train), b(test), b(sample))
}

// ---------------------------------------------------------------------------------------------
// Probe kernel (harness-written, run before approval as a private CPU kernel)
// ---------------------------------------------------------------------------------------------

pub const PROBE_PY: &str = r#####"
import json, os
import numpy as np
import pandas as pd
ROOT = "/kaggle/input"
cfg = HK_CONFIG
files = []
for d, _ds, fs in os.walk(ROOT):
    for f in fs:
        files.append(os.path.join(d, f))
def find(name):
    if not name:
        return None
    for p in files:
        if os.path.basename(p) == name:
            return p
    return None
def nrows(p):
    if p.endswith(".parquet"):
        import pyarrow.parquet as pq
        return pq.ParquetFile(p).metadata.num_rows
    with open(p, "rb") as f:
        return max(sum(1 for _ in f) - 1, 0)
def load(p, n=None):
    if p.endswith(".parquet"):
        df = pd.read_parquet(p)
        return df if n is None else df.head(n)
    return pd.read_csv(p, nrows=n, low_memory=False)
def hashable(df):
    # Array-valued cells (peak lists, embeddings) are unhashable: nunique, value_counts and isin
    # fail on them. Probe them as tuples (dicts as text); return the names of those columns.
    arr = []
    for c in df.columns:
        if df[c].dtype != object:
            continue
        nn = df[c].dropna()
        if nn.empty:
            continue
        v = nn.iloc[0]
        if isinstance(v, (list, tuple, np.ndarray)):
            df[c] = df[c].map(lambda x: tuple(np.asarray(x).ravel().tolist()) if isinstance(x, (list, tuple, np.ndarray)) else x)
            arr.append(str(c))
        elif isinstance(v, (dict, set)):
            df[c] = df[c].map(lambda x: str(x) if isinstance(x, (dict, set)) else x)
            arr.append(str(c))
    return arr
out = {"n_files": len(files), "files": [{"path": os.path.relpath(p, ROOT), "bytes": os.path.getsize(p)} for p in files[:300]]}
frames = {}
for role in ["train", "test", "sample_submission"]:
    p = find(cfg.get(role))
    if not p:
        out[role] = None
        continue
    big = os.path.getsize(p) > 400e6
    df = load(p, 300000 if big else None)
    arr = hashable(df)
    frames[role] = df
    r = {"path": os.path.relpath(p, ROOT), "bytes": os.path.getsize(p), "rows": nrows(p), "sampled": bool(big), "array_cols": arr}
    r["columns"] = [{"name": str(c), "dtype": str(df[c].dtype), "nunique": int(df[c].nunique()), "nulls": int(df[c].isna().sum())} for c in df.columns[:300]]
    r["n_columns"] = int(df.shape[1])
    r["head"] = [[str(x)[:40] for x in row] for row in df.head(3).values.tolist()]
    times = []
    for c in df.columns[:300]:
        lc = str(c).lower()
        if any(k in lc for k in ["date", "time", "timestamp"]) or lc in ("ts", "dt"):
            try:
                t = pd.to_datetime(df[c], errors="coerce")
                if t.notna().mean() > 0.9:
                    times.append({"col": str(c), "min": str(t.min()), "max": str(t.max())})
            except Exception:
                pass
    r["time_cols"] = times
    out[role] = r
ss = frames.get("sample_submission")
tr = frames.get("train")
te = frames.get("test")
if ss is not None:
    cols = [str(c) for c in ss.columns]
    out["sample_header"] = cols
    out["sample_rows"] = int(len(ss))
    if tr is not None:
        tg = {}
        for c in cols[1:]:
            if c in tr.columns:
                s = tr[c]
                vc = s.value_counts().head(10)
                tg[c] = {"dtype": str(s.dtype), "nunique": int(s.nunique()), "nulls": int(s.isna().sum()),
                         "top": {str(k): int(v) for k, v in vc.items()} if s.nunique() <= 50 else None,
                         "min": float(s.min()) if s.dtype.kind in "if" else None, "max": float(s.max()) if s.dtype.kind in "if" else None}
        out["targets"] = tg
        idc = cols[0]
        out["id_in_train"] = idc in tr.columns
        out["id_in_test"] = te is not None and idc in te.columns
if tr is not None and te is not None:
    order = []
    for c in (out.get("train") or {}).get("time_cols", []):
        if c["col"] in te.columns:
            a = pd.to_datetime(tr[c["col"]], errors="coerce"); b = pd.to_datetime(te[c["col"]], errors="coerce")
            order.append({"col": c["col"], "train_max": str(a.max()), "test_min": str(b.min()), "test_after_train": bool(b.min() >= a.max())})
    out["time_order"] = order
    idc = out.get("sample_header", [None])[0]
    groups = []
    keys = ["id", "group", "user", "patient", "session", "customer", "store", "site", "subject", "player", "device", "building"]
    for c in tr.columns[:300]:
        lc = str(c).lower()
        if c == idc or c not in te.columns or not any(k in lc for k in keys):
            continue
        nu = tr[c].nunique()
        if 1 < nu < 0.5 * len(tr):
            overlap = float(te[c].isin(set(tr[c].dropna().unique())).mean())
            groups.append({"col": str(c), "nunique": int(nu), "rows_per_group": round(len(tr) / max(nu, 1), 2), "test_overlap": round(overlap, 3)})
    out["group_candidates"] = groups[:10]
    # Adversarial validation (docs/mechanics.md §3): a GBDT separating train from test, 5 folds,
    # at most 200k rows, ID excluded; then the mimic AUC of candidate holdouts vs test.
    try:
        import numpy as np
        from sklearn.ensemble import HistGradientBoostingClassifier
        from sklearn.metrics import roc_auc_score
        from sklearn.model_selection import StratifiedKFold
        rng = np.random.RandomState(0)
        targets = (out.get("sample_header") or [None])[1:]
        drop = set([idc] + list(targets))
        cols = [c for c in tr.columns if c in te.columns and c not in drop][:200]
        def enc(df, use=None):
            o = {}
            for c in (use or cols):
                s = df[c]
                if s.dtype.kind in "iufb":
                    o[c] = s.astype(float).to_numpy()
                else:
                    t = pd.to_datetime(s, errors="coerce") if any(k in str(c).lower() for k in ["date", "time"]) else None
                    if t is not None and t.notna().mean() > 0.9:
                        o[c] = (t - pd.Timestamp("1970-01-01")).dt.total_seconds().to_numpy()
                    else:
                        o[c] = s.astype(str).map(pd.concat([tr[c], te[c]]).astype(str).value_counts()).to_numpy().astype(float)
            return pd.DataFrame(o)
        def auc_of(a, b, k=5, imp=False, excl=()):
            use = [c for c in cols if c not in excl] or cols
            n = min(len(a) + len(b), 200000)
            fa = max(int(n * len(a) / (len(a) + len(b))), 1)
            a = a.iloc[rng.choice(len(a), min(fa, len(a)), replace=False)]
            b = b.iloc[rng.choice(len(b), min(n - fa, len(b)), replace=False)]
            X = pd.concat([enc(a, use), enc(b, use)], ignore_index=True)
            y = np.r_[np.zeros(len(a)), np.ones(len(b))]
            oof = np.zeros(len(y))
            for tri, vai in StratifiedKFold(k, shuffle=True, random_state=0).split(X, y):
                m = HistGradientBoostingClassifier(max_iter=100, random_state=0).fit(X.iloc[tri], y[tri])
                oof[vai] = m.predict_proba(X.iloc[vai])[:, 1]
            top = []
            if imp:
                m = HistGradientBoostingClassifier(max_iter=100, random_state=0).fit(X, y)
                ix = rng.choice(len(y), min(20000, len(y)), replace=False)
                Xs, ys = X.iloc[ix].copy(), y[ix]
                p0 = roc_auc_score(ys, m.predict_proba(Xs)[:, 1])
                vals = []
                for c in X.columns[:60]:
                    keep = Xs[c].to_numpy().copy()
                    Xs[c] = rng.permutation(keep)
                    vals.append((str(c), max(p0 - roc_auc_score(ys, m.predict_proba(Xs)[:, 1]), 0.0)))
                    Xs[c] = keep
                tot = sum(v for _, v in vals) or 1.0
                top = sorted([(c, v / tot) for c, v in vals if v > 0], key=lambda x: -x[1])[:8]
            return float(roc_auc_score(y, oof)), oof, top
        if cols and len(tr) >= 20 and len(te) >= 20:
            auc, oof, top = auc_of(tr, te, 5, True)
            adv = {"auc": auc, "top": top, "n_train": int(len(tr)), "n_test": int(len(te)), "mimic": {}}
            h = max(int(0.2 * len(tr)), 1)
            cand = {"random": tr.sample(n=h, random_state=0)}
            for c in (out.get("train") or {}).get("time_cols", [])[:2]:
                t = pd.to_datetime(tr[c["col"]], errors="coerce")
                cand["time:" + c["col"]] = tr.loc[t.sort_values().index[-h:]]
            for g in groups[:2]:
                gs = tr[g["col"]].dropna().unique()
                pick = set(rng.choice(gs, max(int(0.2 * len(gs)), 1), replace=False))
                cand["group:" + g["col"]] = tr[tr[g["col"]].isin(pick)]
            if auc >= 0.7:
                m = HistGradientBoostingClassifier(max_iter=100, random_state=0).fit(pd.concat([enc(tr), enc(te)], ignore_index=True), np.r_[np.zeros(len(tr)), np.ones(len(te))])
                p = m.predict_proba(enc(tr))[:, 1]
                cand["adversarial"] = tr.iloc[np.argsort(-p)[:h]]
            # Mimic: separate each candidate holdout from test without the time and group columns
            # (they would separate any time-based holdout trivially).
            excl = [c["col"] for c in (out.get("train") or {}).get("time_cols", [])] + [g["col"] for g in groups]
            for k, hold in cand.items():
                if len(hold) >= 10:
                    adv["mimic"][k] = auc_of(hold, te, 3, False, excl)[0]
            out["adversarial"] = adv
    except Exception as e:
        out["adversarial_error"] = str(e)[:300]
with open("/kaggle/working/hk_probe.json", "w") as f:
    json.dump(out, f)
print("HK_PROBE " + json.dumps(out), flush=True)
"#####;

pub fn probe_code(train: Option<&str>, test: Option<&str>, sample: Option<&str>) -> String {
    let cfg = json!({"train": train, "test": test, "sample_submission": sample}).to_string();
    format!("# === hk probe config ===\nimport json\nHK_CONFIG = json.loads({cfg:?})\n# === hk probe ===\n{PROBE_PY}")
}

/// Fields the probe settles: id and target columns (sample-submission header), rows, task
/// type (target dtype), CV flags (time order, group structure) and the CV default.
/// Keep only dictionary entries and exclusions whose column exists in the data (the probe's
/// train and test columns); exclusions never name the id or a target.
pub fn check_columns(facts: &mut Facts, p: &Value) {
    let mut cols: std::collections::HashSet<String> = std::collections::HashSet::new();
    for side in ["train", "test"] {
        for c in p.pointer(&format!("/{side}/columns")).and_then(|c| c.as_array()).into_iter().flatten() {
            if let Some(n) = c.get("name").and_then(|x| x.as_str()) {
                cols.insert(n.to_string());
            }
        }
    }
    if cols.is_empty() {
        return;
    }
    let protected: Vec<String> = std::iter::once(facts.s("id_col")).chain(facts.get("target_cols").and_then(|f| f.value.as_array().cloned()).unwrap_or_default().iter().filter_map(|v| v.as_str().map(String::from))).collect();
    // Pages often write a column in another case (`pclass` for `Pclass`): take the data's spelling.
    let real = |n: &str| -> Option<String> {
        if cols.contains(n) {
            return Some(n.to_string());
        }
        let hits: Vec<&String> = cols.iter().filter(|c| c.eq_ignore_ascii_case(n)).collect();
        (hits.len() == 1).then(|| hits[0].clone())
    };
    for (key, name_key) in [("data_dictionary", "name"), ("exclude_features", "column")] {
        if let Some(f) = facts.fields.get_mut(key) {
            if let Some(arr) = f.value.as_array_mut() {
                for e in arr.iter_mut() {
                    if let Some(r) = e[name_key].as_str().and_then(&real) {
                        e[name_key] = json!(r);
                    }
                }
                arr.retain(|e| e[name_key].as_str().map(|n| cols.contains(n) && (key == "data_dictionary" || !protected.iter().any(|p| p == n))).unwrap_or(false));
                if arr.is_empty() {
                    facts.fields.remove(key);
                }
            }
        }
    }
}

pub fn apply_probe(facts: &mut Facts, p: &Value) {
    let ss_name = facts.s("sample_submission");
    if let Some(h) = p.get("sample_header").and_then(|h| h.as_array()) {
        let cols: Vec<String> = h.iter().filter_map(|x| x.as_str().map(String::from)).collect();
        if let Some((id, rest)) = cols.split_first() {
            let ev = format!("{ss_name} header: {}", cols.join(","));
            facts.set("id_col", Field::new(json!(id), Tag::Fact, ev.clone()));
            facts.set("target_cols", Field::new(json!(rest), Tag::Fact, ev));
        }
    }
    for (role, key) in [("train", "rows_train"), ("test", "rows_test")] {
        if let Some(n) = p.pointer(&format!("/{role}/rows")).and_then(|x| x.as_u64()) {
            facts.set(key, Field::new(json!(n), Tag::Fact, format!("probe kernel: {} rows", n)));
        }
    }
    let metric = metrics::by_name(&facts.s("metric"));
    if let Some(tg) = p.get("targets").and_then(|t| t.as_object()) {
        if let Some((name, t)) = tg.iter().next() {
            let dtype = t.get("dtype").and_then(|x| x.as_str()).unwrap_or("?");
            let nu = t.get("nunique").and_then(|x| x.as_u64()).unwrap_or(0);
            let task = metrics::task_from_target(dtype, nu, metric);
            let tasks = if tg.len() > 1 && task == Task::Regression { " (several targets)" } else { "" };
            facts.set("task", Field::new(json!(task), Tag::Inferred, format!("target `{name}` {dtype}, {nu} distinct values{tasks}")));
        }
    } else if facts.get("target_cols").is_some() {
        facts.set("task", Field::new(Value::Null, Tag::Ask, "target columns not in train (LB-only?)"));
    }
    facts.cv_flags.clear();
    for o in p.get("time_order").and_then(|x| x.as_array()).cloned().unwrap_or_default() {
        if o.get("test_after_train").and_then(|x| x.as_bool()) == Some(true) {
            facts.cv_flags.push(format!(
                "time: test starts after train ends on `{}` (train max {}, test min {})",
                o["col"].as_str().unwrap_or("?"),
                o["train_max"].as_str().unwrap_or("?"),
                o["test_min"].as_str().unwrap_or("?")
            ));
        }
    }
    for g in p.get("group_candidates").and_then(|x| x.as_array()).cloned().unwrap_or_default() {
        let rpg = g.get("rows_per_group").and_then(|x| x.as_f64()).unwrap_or(1.0);
        let ov = g.get("test_overlap").and_then(|x| x.as_f64()).unwrap_or(1.0);
        if rpg >= 2.0 && ov < 0.5 {
            facts.cv_flags.push(format!("group: `{}` repeats ({rpg} rows per value) and {:.0}% of test values are unseen in train", g["col"].as_str().unwrap_or("?"), (1.0 - ov) * 100.0));
        }
    }
    let strat = matches!(facts.get("task").and_then(|f| serde_json::from_value::<Task>(f.value.clone()).ok()), Some(Task::Binary | Task::Multiclass));
    // The choice table (docs/mechanics.md §3): adversarial validation plus the time/group flags.
    let adv: Option<crate::cv::Adversarial> = p.get("adversarial").and_then(|a| serde_json::from_value(a.clone()).ok());
    let time_cols: Vec<String> = p.pointer("/train/time_cols").and_then(|x| x.as_array()).map(|a| a.iter().filter_map(|c| c["col"].as_str().map(String::from)).collect()).unwrap_or_default();
    let group_cols: Vec<String> = p.get("group_candidates").and_then(|x| x.as_array()).map(|a| a.iter().filter_map(|c| c["col"].as_str().map(String::from)).collect()).unwrap_or_default();
    let choice = crate::cv::choose_scheme(adv.as_ref(), &crate::cv::parse_flags(&facts.cv_flags), strat, &time_cols, &group_cols);
    let cv = choice.spec.scheme.as_str();
    let tag = if choice.ask { Tag::Ask } else { Tag::Inferred };
    facts.set("cv", Field::new(json!(cv), tag, format!("{}; {}% holdout + 5 folds", choice.why, 20)));
    for (k, v) in [("cv_time_col", choice.spec.time_col.clone()), ("cv_group_col", choice.spec.group_col.clone())] {
        match v {
            Some(c) => facts.set(k, Field::new(json!(c), Tag::Inferred, "the CV scheme's column (probe)")),
            None => {
                facts.fields.remove(k);
            }
        }
    }
    if let Some(a) = &adv {
        facts.set("adversarial_auc", Field::new(json!((a.auc * 1000.0).round() / 1000.0), Tag::Fact, format!("probe: GBDT train-vs-test AUC over 5 folds; top features {}", a.top.iter().take(3).map(|t| format!("{} {:.0}%", t.0, t.1 * 100.0)).collect::<Vec<_>>().join(", "))));
        if let Some(m) = crate::cv::mimic_line(a, &choice.spec) {
            facts.set("cv_mimic", Field::new(json!(m), Tag::Fact, "probe: candidate holdouts separated from test"));
        }
    }
    match &choice.offered {
        Some(o) => facts.set("cv_offered", Field::new(json!(if o.adversarial { "adversarial" } else { o.scheme.as_str() }), Tag::Inferred, "AUC ≥ 0.7 with no structure: a holdout of the most test-like train rows is offered (option only)")),
        None => {
            facts.fields.remove("cv_offered");
        }
    }
    facts.probe = Some(p.clone());
}

/// The Code Requirements contract read off the pages (docs/mechanics.md §2): each value with the
/// quote it came from. Deterministic (regex), so every value quotes a page by construction.
pub fn code_facts(pages: &[(String, String)]) -> Vec<(String, Field)> {
    let mut out: Vec<(String, Field)> = vec![];
    let res: Vec<(&str, regex::Regex)> = vec![
        ("code_cpu_limit_h", regex::Regex::new(r"(?i)CPU Notebook\s*(?:<=|≤|less than or equal to)\s*(\d+(?:\.\d+)?)\s*hours?(?:\s*run-?time)?").unwrap()),
        ("code_gpu_limit_h", regex::Regex::new(r"(?i)GPU Notebook\s*(?:<=|≤|less than or equal to)\s*(\d+(?:\.\d+)?)\s*hours?(?:\s*run-?time)?").unwrap()),
        ("code_internet", regex::Regex::new(r"(?i)internet access\s+(?:is\s+)?(disabled|not allowed|enabled|allowed)").unwrap()),
        ("code_output_file", regex::Regex::new(r#"(?i)(?:must be named|be named|named)\s+[`'"]?(submission\.(?:csv|parquet|zip|json))"#).unwrap()),
        ("code_gateway", regex::Regex::new(r"(?i)kaggle_evaluation(?:\.([a-z0-9_]+))?").unwrap()),
        ("hidden_rows", regex::Regex::new(r"(?i)(?:approximately|about|roughly|around|~)\s*([\d,]{3,})\s*(?:rows|samples|images|records|examples|instances)\b[^.\n]{0,40}?\b(?:hidden\s+)?test").unwrap()),
    ];
    for (name, text) in pages {
        for (key, re) in &res {
            if out.iter().any(|(k, _)| k == key) {
                continue;
            }
            if let Some(c) = re.captures(text) {
                let quote = c.get(0).unwrap().as_str().to_string();
                let value = match *key {
                    "code_cpu_limit_h" | "code_gpu_limit_h" => json!(c[1].parse::<f64>().unwrap_or(9.0)),
                    "code_internet" => json!(matches!(c[1].to_lowercase().as_str(), "enabled" | "allowed")),
                    "code_output_file" => json!(c[1].to_string()),
                    "code_gateway" => json!(c.get(1).map(|m| format!("kaggle_evaluation.{}", m.as_str())).unwrap_or_else(|| "kaggle_evaluation".into())),
                    "hidden_rows" => json!(c[1].replace(',', "").parse::<u64>().unwrap_or(0)),
                    _ => Value::Null,
                };
                out.push((key.to_string(), Field::new(value, Tag::Fact, format!("{name}: \"{quote}\""))));
            }
        }
    }
    out
}

/// Known exact-objective competitions (built-in evaluators) → (evaluator, metric kernel).
pub const EXACT_OBJECTIVE: &[(&str, &str, &str)] = &[("google-verifiable-quantum-circuit-compilation", "quantum", "metric/google-quantum-ai-metric")];

/// Scorer type: exact_objective with a built-in evaluator, else holdout; LB-only and simulator
/// competitions are "unsupported in M1".
pub fn scorer_for(comp: &str, category: &str, has_train_targets: Option<bool>) -> (ScorerType, String, Option<String>) {
    if let Some((_, ev, _)) = EXACT_OBJECTIVE.iter().find(|(c, _, _)| *c == comp) {
        return (ScorerType::ExactObjective, format!("built-in evaluator `{ev}`"), None);
    }
    if category.to_lowercase().contains("simulation") {
        return (ScorerType::Simulator, format!("category {category}"), Some("simulator competitions are unsupported in M1".into()));
    }
    if has_train_targets == Some(false) {
        return (ScorerType::LbOnly, "the sample-submission targets are not in train".into(), Some("LB-only competitions are unsupported in M1".into()));
    }
    (ScorerType::Holdout, "labelled train file: harness-scored holdout".into(), None)
}

// ---------------------------------------------------------------------------------------------
// The pipeline
// ---------------------------------------------------------------------------------------------

#[allow(dead_code)]
pub enum Outcome {
    Ready(Facts),
    /// The user has not joined the competition / accepted its rules.
    NeedsEntry(Facts),
}

pub const EXTRACTOR_SYSTEM: &str = include_str!("../../../prompts/extractor.md");

/// Run (or resume) onboarding. `progress(key, line)` is called once per finished item.
pub async fn run(ws: &Ws, comp: &str, progress: &(dyn Fn(&str, &str) + Send + Sync)) -> Result<Outcome> {
    let mut f = load_facts(ws)?.unwrap_or_else(|| Facts { competition: comp.to_string(), ..Default::default() });
    let say = |k: &str, f: &Facts| {
        if let Some(x) = f.get(k) {
            progress(k, &format!("{k}: {} [{}; {}]", x.str(), x.tag.word(), crate::kickoff::clip(&x.evidence, 140)));
        }
    };
    // 1. Entry status and deadline (re-checked on every resume until entered).
    if !f.is_done("meta") || f.get("entered").map(|e| e.value != json!(true)).unwrap_or(true) {
        let out = kaggle_ro(&["competitions", "list", "-s", comp, "--format", "json"]).await?;
        let rows = kjobs::parse_json_output(&out)?.and_then(|v| v.as_array().cloned()).unwrap_or_default();
        let row = pick_listing(&rows, comp).with_context(|| format!("competition '{comp}' not found by `kaggle competitions list -s {comp}`"))?;
        if let Some(r) = listing_ref(&row) {
            f.competition = r;
        }
        let entered = row.get("userHasEntered").and_then(|x| x.as_bool()).unwrap_or(false);
        f.set("entered", Field::new(json!(entered), Tag::Fact, format!("kaggle competitions list: userHasEntered={entered}")));
        for (k, j) in [("deadline", "deadline"), ("category", "category"), ("reward", "reward"), ("teams", "teamCount")] {
            if let Some(v) = row.get(j).filter(|v| !v.is_null()) {
                let v = if k == "deadline" { json!(v.as_str().map(|s| s.chars().take(10).collect::<String>()).unwrap_or_default()) } else { v.clone() };
                f.set(k, Field::new(v.clone(), Tag::Fact, format!("kaggle competitions list: {j}={v}")));
            }
        }
        if !f.is_done("meta") {
            f.done.push("meta".into());
        }
        save_facts(ws, &f)?;
        for k in ["entered", "deadline", "category"] {
            say(k, &f);
        }
        if !entered {
            return Ok(Outcome::NeedsEntry(f));
        }
    }
    // Every later call uses Kaggle's spelling (refs are case-sensitive for the API).
    let canonical = f.competition.clone();
    let comp: &str = if canonical.eq_ignore_ascii_case(comp) { &canonical } else { comp };
    let kg = Kaggle::reader();
    // 2. Files, sizes, modality.
    if !f.is_done("files") {
        let files = kg.comp_files(comp).await?;
        let pairs: Vec<(String, u64)> = files.iter().map(|(n, b, _)| (n.clone(), *b)).collect();
        let total: u64 = pairs.iter().map(|(_, b)| b).sum();
        let names: Vec<String> = pairs.iter().map(|(n, _)| n.clone()).collect();
        let listed = names.iter().take(12).cloned().collect::<Vec<_>>().join(", ");
        f.set("files", Field::new(json!(names), Tag::Fact, format!("kaggle competitions files: {} files{}", names.len(), if names.len() > 12 { format!(", first: {listed}") } else { format!(": {listed}") })));
        f.set("data_mb", Field::new(json!((total as f64 / 1e6 * 10.0).round() / 10.0), Tag::Fact, format!("sum of {} file sizes (first page of the listing)", names.len())));
        f.set("modality", Field::new(json!(modality(&pairs)), Tag::Inferred, "largest share of bytes by file extension"));
        let (tr, te, ss) = guess_files(&names);
        for (k, v) in [("train_file", tr), ("test_file", te), ("sample_submission", ss)] {
            match v {
                Some(n) => f.set(k, Field::new(json!(n), Tag::Fact, "file listing")),
                None => f.set(k, Field::new(Value::Null, Tag::Ask, "no such file in the listing")),
            }
        }
        f.done.push("files".into());
        save_facts(ws, &f)?;
        for k in ["files", "data_mb", "modality", "train_file", "test_file", "sample_submission"] {
            say(k, &f);
        }
    }
    // 3. Pages (one CLI call), stored for quotes; deterministic regex facts.
    let mut pages = load_pages(ws);
    if !f.is_done("pages") {
        pages = fetch_pages(comp).await?.into_iter().map(|(n, t)| (n, kjobs::bound_text(&t, PAGE_MAX_BYTES))).collect();
        let dir = kickoff_dir(ws).join("pages");
        crate::paths::ensure_dir(&dir)?;
        for (n, t) in &pages {
            std::fs::write(dir.join(page_file(n)), t)?;
        }
        store::save_json(&kickoff_dir(ws).join("pages.json"), &pages)?;
        for (k, v) in regex_facts(&pages) {
            f.set(&k, v);
        }
        // Code competitions: the Code Requirements contract, each value quoted.
        if f.get("code_competition").map(|x| x.value == json!(true)).unwrap_or(false) || pages.iter().any(|(n, _)| n.to_lowercase().contains("code")) {
            for (k, v) in code_facts(&pages) {
                f.set(&k, v);
            }
        }
        f.done.push("pages".into());
        save_facts(ws, &f)?;
        progress("pages", &format!("pages: {} ({} KB of text)", pages.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>().join(", "), pages.iter().map(|(_, t)| t.len()).sum::<usize>() / 1024));
        for k in ["daily_submission_cap", "final_picks", "code_competition", "internet", "runtime_limit", "entry_deadline", "final_deadline"] {
            say(k, &f);
        }
    }
    // 4. Sonnet extraction with quotes (metric, code competition, internet, external data, timeline).
    if !f.is_done("extract") {
        let wanted: Vec<&(String, String)> = pages.iter().filter(|(n, _)| {
            let l = n.to_lowercase();
            ["eval", "rule", "overview", "description", "timeline", "code", "data"].iter().any(|k| l.contains(k))
        }).collect();
        let mut prompt = String::from("Extract the facts from these competition pages. Reply with the JSON object only.\n\n");
        for (n, t) in wanted.iter().take(6) {
            prompt.push_str(&format!("=== PAGE: {n} ===\n{}\n\n", kjobs::bound_text(t, PAGE_MAX_BYTES)));
        }
        match crate::kickoff::ask_json(ws, "extractor", EXTRACTOR_SYSTEM, &prompt).await {
            Ok((Some(v), u)) => {
                f.usage.add(&u);
                for n in apply_extraction(&mut f, &v, &pages) {
                    progress("extract", &n);
                }
            }
            Ok((None, u)) => {
                f.usage.add(&u);
                progress("extract", "extractor gave no JSON; falling back to the page scan");
            }
            Err(e) => progress("extract", &format!("extractor failed ({e:#}); falling back to the page scan")),
        }
        // Deterministic fallback for the metric: scan the Evaluation page against the registry.
        if f.get("metric").is_none() {
            if let Some((page, text)) = pages.iter().find(|(n, _)| n.to_lowercase().contains("eval")) {
                if let Some((m, sent)) = metrics::scan_page(text) {
                    f.set("metric", Field::new(json!(m.name), Tag::Fact, format!("{page}: \"{sent}\"")));
                }
            }
        }
        match f.get("metric").cloned() {
            Some(m) => {
                let spec = metrics::by_name(&m.str());
                if let Some(spec) = spec {
                    let d = match spec.direction {
                        Direction::Max => "max",
                        Direction::Min => "min",
                    };
                    f.set("direction", Field::new(json!(d), Tag::Fact, format!("metric registry: {} is {}", spec.name, if d == "max" { "higher-is-better" } else { "lower-is-better" })));
                    if !spec.supported {
                        f.set("metric", Field::new(m.value.clone(), Tag::Ask, format!("{} — the kit does not implement {} yet (unsupported in M1)", m.evidence, spec.name)));
                    }
                }
            }
            None => {
                f.set("metric", Field::new(Value::Null, Tag::Ask, "no page quote names a metric the registry knows"));
                f.set("direction", Field::new(Value::Null, Tag::Ask, "follows the metric"));
            }
        }
        f.done.push("extract".into());
        save_facts(ws, &f)?;
        for k in ["metric", "direction", "external_data_rules"] {
            say(k, &f);
        }
    }
    // 5. Probe kernel: rows, dtypes, time span, train/test time order → CV default.
    if !f.is_done("probe") {
        let tr = f.get("train_file").filter(|x| x.tag != Tag::Ask).map(|x| x.str());
        let te = f.get("test_file").filter(|x| x.tag != Tag::Ask).map(|x| x.str());
        let ss = f.get("sample_submission").filter(|x| x.tag != Tag::Ask).map(|x| x.str());
        progress("probe", "probe kernel: pushing a private CPU kernel (rows, dtypes, time span, sample-submission header) ...");
        match run_probe(ws, comp, tr.as_deref(), te.as_deref(), ss.as_deref()).await {
            Ok(p) => {
                apply_probe(&mut f, &p);
                check_columns(&mut f, &p);
                f.done.push("probe".into());
                save_facts(ws, &f)?;
                for k in ["id_col", "target_cols", "rows_train", "rows_test", "task", "cv"] {
                    say(k, &f);
                }
            }
            Err(e) => {
                progress("probe", &format!("probe kernel failed: {e:#} (id/target/task become interview questions you answer in the app)"));
                for k in ["id_col", "target_cols", "task"] {
                    f.fill(k, Field::new(Value::Null, Tag::Ask, "probe kernel failed"));
                }
                save_facts(ws, &f)?;
            }
        }
    }
    // 6. Scorer, feasibility, public-code and CV defaults (always recomputed: cheap).
    let has_targets = f.probe.as_ref().and_then(|p| p.get("targets")).and_then(|t| t.as_object()).map(|o| !o.is_empty());
    let (mut scorer, mut why, unsupported) = scorer_for(comp, &f.s("category"), has_targets);
    // Competitions the built-in tabular path can't score (no train/test tables, or a metric the
    // registry doesn't implement) go to an adapter (adapter.rs): competition-specific code,
    // drafted, self-tested and approved after the kickoff.
    if scorer == ScorerType::Holdout {
        let files_missing = f.get("train_file").map(|x| x.tag == Tag::Ask || x.value.is_null()).unwrap_or(true) || f.get("test_file").map(|x| x.tag == Tag::Ask || x.value.is_null()).unwrap_or(true);
        let metric_unknown = crate::metrics::by_name(&f.s("metric")).map(|m| !m.supported).unwrap_or(true);
        let not_tabular = !matches!(f.s("modality").as_str(), "tabular" | "");
        if files_missing || metric_unknown || not_tabular {
            scorer = ScorerType::Adapter;
            why = format!(
                "the built-in tabular path can't score it ({}): an adapter (competition-specific code, self-tested, your approval) defines units, metric and submission",
                [(files_missing, "no train/test tables"), (metric_unknown, "metric not in the built-in registry"), (not_tabular, "not tabular data")].iter().filter(|(b, _)| *b).map(|(_, w)| *w).collect::<Vec<_>>().join(", ")
            );
        }
    }
    f.set("scorer", Field::new(json!(scorer), Tag::Inferred, why));
    f.unsupported = unsupported;
    let policy = if scorer == ScorerType::ExactObjective { "ensemble_allowed" } else { "ideas_only" };
    f.set("public_code", Field::new(json!(policy), Tag::Default, format!("{scorer:?} scorer default (docs/m1-s3.md)")));
    f.feasibility = feasibility(&f, &kg).await;
    f.fill("daily_submission_cap", Field::new(json!(5), Tag::Ask, "no submission limit found on the pages"));
    if !f.is_done("derive") {
        f.done.push("derive".into());
    }
    save_facts(ws, &f)?;
    say("scorer", &f);
    say("public_code", &f);
    for l in &f.feasibility {
        progress("feasibility", &format!("feasibility: {l}"));
    }
    if let Some(u) = &f.unsupported {
        progress("scorer", &format!("UNSUPPORTED: {u}"));
    }
    Ok(Outcome::Ready(f))
}

async fn run_probe(ws: &Ws, comp: &str, tr: Option<&str>, te: Option<&str>, ss: Option<&str>) -> Result<Value> {
    let kg = Kaggle::new()?;
    let c = Comp { slug: ws.slug.clone(), competition: comp.to_string(), ..Default::default() };
    let spec = crate::step::job_spec(ws, &c, "probe", probe_code(tr, te, ss))?;
    let dir = ws.jobs_dir().join("probe");
    let (build, out) = (dir.join("build"), dir.join("out"));
    crate::paths::ensure_dir(&build)?;
    crate::paths::ensure_dir(&out)?;
    let o = kg.run(&spec, &build, &out, Duration::from_secs(25 * 60), &["hk_probe.json"]).await?;
    std::fs::write(ws.raw_dir().join("probe.log"), store::tail(&o.log_text, 100_000))?;
    store::append_jsonl(&ws.jobs(), &JobRecord { ts: now(), exp: None, kind: "probe".into(), kernel_ref: o.kernel_ref.clone(), status: format!("{:?}", o.status), elapsed_s: Some(o.elapsed_s), accel: "Cpu".into() })?;
    if o.status != kjobs::KStatus::Complete {
        bail!("probe kernel ended {:?}: {}", o.status, kjobs::tail(&o.log_tail, 600));
    }
    if let Ok(t) = std::fs::read_to_string(out.join("hk_probe.json")) {
        if let Ok(v) = serde_json::from_str(&t) {
            return Ok(v);
        }
    }
    let line = o.log_text.lines().rev().find_map(|l| l.find("HK_PROBE ").map(|i| l[i + 9..].to_string())).context("probe kernel printed no HK_PROBE line")?;
    Ok(serde_json::from_str(&line)?)
}

/// Feasibility against the Kaggle quota and local limits (one line each).
async fn feasibility(f: &Facts, kg: &Kaggle) -> Vec<String> {
    let mut out = vec![];
    let mb = f.get("data_mb").and_then(|x| x.value.as_f64()).unwrap_or(0.0);
    let modality = f.s("modality");
    let heavy = matches!(modality.as_str(), "image" | "audio" | "video") || mb > 20_000.0;
    out.push(format!(
        "data {mb:.1} MB, {modality}: {}",
        if heavy { "GPU likely needed; check the Kaggle GPU quota below" } else if mb < 5_000.0 { "CPU-feasible on Kaggle kernels" } else { "large but CPU-feasible with care" }
    ));
    match kg.quota().await {
        Ok(q) => {
            let rows = q.as_array().cloned().unwrap_or_default();
            let parts: Vec<String> = rows
                .iter()
                .map(|r| format!("{} {} left of {}", r.get("resource").and_then(|x| x.as_str()).unwrap_or("?"), r.get("remaining").map(|x| x.as_str().map(String::from).unwrap_or_else(|| x.to_string())).unwrap_or_default(), r.get("total").map(|x| x.as_str().map(String::from).unwrap_or_else(|| x.to_string())).unwrap_or_default()))
                .collect();
            out.push(format!("Kaggle quota: {}", if parts.is_empty() { q.to_string() } else { parts.join(", ") }));
        }
        Err(e) => out.push(format!("Kaggle quota unavailable: {}", crate::kickoff::clip(&format!("{e:#}"), 120))),
    }
    if let Ok(cfg) = crate::limits::load() {
        let (name, l) = crate::limits::active_now(&cfg);
        out.push(format!("local worker limits ({name}): {}", crate::limits::describe(&l)));
    }
    if let Some(r) = f.get("runtime_limit") {
        out.push(format!("code competition runtime: {}", r.str()));
    }
    out
}

/// The compact facts card for prompts (about 1k tokens).
pub fn card_text(f: &Facts) -> String {
    let mut s = format!("FACTS CARD for Kaggle competition `{}` (tag: fact = from Kaggle/page quote/probe; inferred = derived by code; ask = unknown)\n", f.competition);
    for (k, v) in &f.fields {
        if k == "files" {
            continue;
        }
        s.push_str(&format!("- {k}: {} [{}] {}\n", crate::kickoff::clip(&v.str(), 120), v.tag.word(), crate::kickoff::clip(&v.evidence, 140)));
    }
    if !f.cv_flags.is_empty() {
        s.push_str(&format!("- CV flags from the probe: {}\n", f.cv_flags.join("; ")));
    }
    for l in &f.feasibility {
        s.push_str(&format!("- feasibility: {l}\n"));
    }
    if let Some(u) = &f.unsupported {
        s.push_str(&format!("- UNSUPPORTED: {u}\n"));
    }
    if let Some(p) = &f.probe {
        if let Some(cols) = p.pointer("/train/columns").and_then(|c| c.as_array()) {
            let c: Vec<String> = cols.iter().take(60).map(|c| format!("{} {} {}", c["name"].as_str().unwrap_or("?"), c["dtype"].as_str().unwrap_or("?"), c["nunique"])).collect();
            s.push_str(&format!("- train columns (name dtype nunique): {}{}\n", c.join(" | "), if cols.len() > 60 { format!(" … {} more", cols.len() - 60) } else { String::new() }));
        }
        if let Some(t) = p.get("targets") {
            s.push_str(&format!("- target stats: {}\n", crate::kickoff::clip(&t.to_string(), 400)));
        }
    }
    s.trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The probe survives array-valued columns (CASMI's peak lists crashed `nunique`) and names
    /// them. Skipped where python3 lacks pandas and pyarrow.
    #[test]
    fn probe_handles_array_columns() {
        if !std::process::Command::new("python3").args(["-c", "import pandas, pyarrow"]).status().map(|s| s.success()).unwrap_or(false) {
            eprintln!("skipped: python3 without pandas/pyarrow");
            return;
        }
        let d = tempfile::tempdir().unwrap();
        let inp = d.path().join("in/comp");
        std::fs::create_dir_all(&inp).unwrap();
        let mk = format!(
            "import pandas as pd, numpy as np\nr = np.random.default_rng(0)\nfor name, n, lab in [('train', 120, True), ('test', 30, False)]:\n    df = pd.DataFrame({{'molecule_id': [f'm{{i % 20}}' for i in range(n)], 'ms2_mzs': [r.random(int(r.integers(2, 6))) for _ in range(n)], 'ce': [[20, 40]] * n, 'meta': [{{'a': 1}}] * n, 'mz': r.random(n)}})\n    if lab:\n        df['smiles'] = r.choice(['CCO', 'CC'], n)\n    df.to_parquet({p:?} + '/' + name + '.parquet')\npd.DataFrame({{'molecule_id': ['m0'], 'smiles': ['CCO']}}).to_csv({p:?} + '/sample_submission.csv', index=False)\n",
            p = inp.to_string_lossy()
        );
        assert!(std::process::Command::new("python3").args(["-c", &mk]).status().unwrap().success());
        let code = probe_code(Some("train.parquet"), Some("test.parquet"), Some("sample_submission.csv"))
            .replace("/kaggle/input", &d.path().join("in").to_string_lossy())
            .replace("/kaggle/working/", &format!("{}/", d.path().to_string_lossy()));
        let o = std::process::Command::new("python3").args(["-c", &code]).output().unwrap();
        let out = String::from_utf8_lossy(&o.stdout);
        let line = out.lines().find_map(|l| l.strip_prefix("HK_PROBE ")).unwrap_or_else(|| panic!("no probe output: {}", String::from_utf8_lossy(&o.stderr)));
        let v: Value = serde_json::from_str(line).unwrap();
        assert_eq!(v["train"]["array_cols"], json!(["ms2_mzs", "ce", "meta"]));
        let nu = |c: &str| v["train"]["columns"].as_array().unwrap().iter().find(|x| x["name"] == c).unwrap()["nunique"].as_u64().unwrap();
        assert_eq!(nu("ce"), 1);
        assert_eq!(nu("molecule_id"), 20);
    }

    fn pages() -> Vec<(String, String)> {
        vec![
            ("Evaluation".into(), "Goal\nIt is your job to predict if a passenger survived.\nMetric\nYour score is the percentage of passengers you correctly predict. This is known as accuracy.".into()),
            ("rules".into(), "### Submission Limits\n\nYou may submit a maximum of 10 entries per day.\n\nYou may select up to 5 final submissions for judging.\nEntry Deadline: January 13, 2027\nFinal Submission Deadline: 1/20/2027\nInternet access disabled\nExternal data: You may use data other than the Competition Data, provided it is publicly available.".into()),
        ]
    }

    #[test]
    fn comp_refs_and_slugs() {
        assert_eq!(parse_comp_ref("https://www.kaggle.com/competitions/titanic/overview").unwrap(), "titanic");
        assert_eq!(parse_comp_ref("kaggle.com/c/titanic").unwrap(), "titanic");
        assert_eq!(parse_comp_ref("titanic").unwrap(), "titanic");
        assert_eq!(parse_comp_ref("https://www.kaggle.com/competitions/playground-series-s5e1?tab=x").unwrap(), "playground-series-s5e1");
        assert!(parse_comp_ref("https://www.kaggle.com/datasets/x/y").is_err());
        assert!(parse_comp_ref("bad slug!").is_err());
        assert_eq!(ws_slug_for("google-verifiable-quantum-circuit-compilation"), "google-verifiable-quantum-circuit-compil");
        let rows = vec![json!({"ref": "https://www.kaggle.com/competitions/spaceship-titanic", "userHasEntered": false}), json!({"ref": "https://www.kaggle.com/competitions/titanic", "userHasEntered": true})];
        assert_eq!(pick_listing(&rows, "titanic").unwrap()["userHasEntered"], json!(true));
        assert!(pick_listing(&rows, "tita").is_none());
    }

    #[test]
    fn regex_facts_carry_their_quotes() {
        let p = pages();
        let f: BTreeMap<String, Field> = regex_facts(&p).into_iter().collect();
        assert_eq!(f["daily_submission_cap"].value, json!(10));
        assert!(f["daily_submission_cap"].evidence.contains("maximum of 10 entries per day"));
        assert_eq!(f["final_picks"].value, json!(5));
        assert_eq!(f["entry_deadline"].value, json!("2027-01-13"));
        assert_eq!(f["final_deadline"].value, json!("2027-01-20"));
        assert_eq!(f["internet"].value, json!(false));
        assert!(!f.contains_key("code_competition"));
        for v in f.values() {
            assert_eq!(v.tag, Tag::Fact);
        }
    }

    /// V2: the public LB share, from Kaggle's leaderboard note, with its quote.
    #[test]
    fn regex_facts_read_the_public_share() {
        let p = vec![("leaderboard".to_string(), "This leaderboard is calculated with approximately 20% of the test data. The final results will be based on the other 80%.".to_string())];
        let f: BTreeMap<String, Field> = regex_facts(&p).into_iter().collect();
        assert_eq!(f["public_share"].value, json!(0.2));
        assert!(f["public_share"].evidence.contains("approximately 20% of the test data"));
        let none = vec![("overview".to_string(), "Predict survival.".to_string())];
        assert!(!regex_facts(&none).iter().any(|(k, _)| k == "public_share"), "unquoted: None");
    }

    #[test]
    fn dictionary_and_exclusions_need_quotes_and_real_columns() {
        let mut p = pages();
        p.push(("data".into(), "Data fields\nPclass - ticket class, a proxy for socio-economic status\nExitNote - written by staff after the voyage; do not use ExitNote as a feature\nSurvived - the target".into()));
        let mut f = Facts::default();
        f.set("id_col", Field::new(json!("PassengerId"), Tag::Fact, "h"));
        f.set("target_cols", Field::new(json!(["Survived"]), Tag::Fact, "h"));
        let ex = json!({
            "columns": [{"name": "Pclass", "meaning": "ticket class", "quote": "Pclass - ticket class, a proxy for socio-economic status"},
                        {"name": "Ghost", "meaning": "made up", "quote": "Ghost - not on any page"},
                        {"name": "NotInData", "meaning": "described but absent", "quote": "Survived - the target"}],
            "exclusions": [{"column": "ExitNote", "reason": "written after the voyage", "quote": "written by staff after the voyage"},
                           {"column": "Fare", "reason": "invented", "quote": "do not use ExitNote as a feature"},
                           {"column": "Survived", "reason": "target", "quote": "Survived - the target"}]
        });
        let notes = apply_extraction(&mut f, &ex, &p);
        let dict = f.get("data_dictionary").unwrap().value.as_array().unwrap().clone();
        assert_eq!(dict.len(), 1, "unquoted entries, and quotes whose line names another column, are dropped: {dict:?}");
        let excl = f.get("exclude_features").unwrap().value.as_array().unwrap().clone();
        assert_eq!(excl.iter().filter_map(|e| e["column"].as_str()).collect::<Vec<_>>(), vec!["ExitNote", "Survived"], "the quote must name the column");
        assert!(notes.iter().any(|n| n.contains("`Fare`")));
        // After the probe: only real columns, and never the id or a target.
        let probe = json!({"train": {"columns": [{"name": "PassengerId"}, {"name": "pclass"}, {"name": "ExitNote"}, {"name": "Survived"}]}, "test": {"columns": [{"name": "PassengerId"}, {"name": "pclass"}, {"name": "ExitNote"}]}});
        check_columns(&mut f, &probe);
        let dict = f.get("data_dictionary").unwrap().value.as_array().unwrap().clone();
        assert_eq!(dict.iter().filter_map(|e| e["name"].as_str()).collect::<Vec<_>>(), vec!["pclass"], "renamed to the data's spelling");
        let excl = f.get("exclude_features").unwrap().value.as_array().unwrap().clone();
        assert_eq!(excl.iter().filter_map(|e| e["column"].as_str()).collect::<Vec<_>>(), vec!["ExitNote"]);
    }

    #[test]
    fn extraction_requires_quotes_on_the_page() {
        let p = pages();
        let mut f = Facts::default();
        let ex = json!({
            "metric": {"value": "accuracy", "quote": "This is known as accuracy."},
            "code_competition": {"value": true, "quote": "This is a code competition with a hidden test set"},
            "internet": {"value": false, "quote": "Internet access   disabled"},
            "external_data": {"value": "allowed", "quote": "You may use data other than the Competition Data, provided it is publicly available"},
            "timeline": [{"event": "entry_deadline", "date": "2027-01-13", "quote": "Entry Deadline: January 13, 2027"}, {"event": "final_deadline", "date": "2027-01-20", "quote": "made up deadline text"}]
        });
        let notes = apply_extraction(&mut f, &ex, &p);
        assert_eq!(f.s("metric"), "accuracy");
        assert!(f.get("metric").unwrap().evidence.starts_with("Evaluation:"));
        assert!(f.get("code_competition").is_none(), "invented quote must not become a fact");
        assert!(notes.iter().any(|n| n.contains("code_competition")));
        assert_eq!(f.get("internet").unwrap().value, json!(false), "whitespace-normalised quote matches");
        assert_eq!(f.s("external_data_rules"), "allowed");
        assert_eq!(f.s("entry_deadline"), "2027-01-13");
        assert!(f.get("final_deadline").is_none());
        // The metric comes from the quote via the registry, never from the model's name.
        let mut g = Facts::default();
        apply_extraction(&mut g, &json!({"metric": {"value": "auc", "quote": "This is known as accuracy."}}), &p);
        assert_eq!(g.s("metric"), "accuracy");
        let mut h = Facts::default();
        apply_extraction(&mut h, &json!({"metric": {"value": "auc", "quote": "short"}}), &p);
        assert!(h.get("metric").is_none());
        assert!(quote_in_pages("accuracy", &p).is_some() && quote_in_pages("acc", &p).is_none());
    }

    #[test]
    fn files_modality_and_probe() {
        let names: Vec<String> = ["gender_submission.csv", "test.csv", "train.csv"].iter().map(|s| s.to_string()).collect();
        assert_eq!(guess_files(&names), (Some("train.csv".into()), Some("test.csv".into()), Some("gender_submission.csv".into())));
        assert_eq!(modality(&[("a.csv".into(), 10), ("b.png".into(), 5)]), "tabular");
        assert_eq!(modality(&[("a.csv".into(), 10), ("img/1.jpg".into(), 500)]), "image");
        let mut f = Facts::default();
        f.set("metric", Field::new(json!("accuracy"), Tag::Fact, "q"));
        f.set("sample_submission", Field::new(json!("gender_submission.csv"), Tag::Fact, "file listing"));
        let probe = json!({
            "sample_header": ["PassengerId", "Survived"],
            "train": {"rows": 891}, "test": {"rows": 418},
            "targets": {"Survived": {"dtype": "int64", "nunique": 2}},
            "time_order": [], "group_candidates": [{"col": "Ticket", "rows_per_group": 1.3, "test_overlap": 0.2}]
        });
        apply_probe(&mut f, &probe);
        assert_eq!(f.s("id_col"), "PassengerId");
        assert_eq!(f.get("target_cols").unwrap().value, json!(["Survived"]));
        assert_eq!(f.get("task").unwrap().value, json!("binary"));
        assert_eq!(f.get("task").unwrap().tag, Tag::Inferred);
        assert!(f.cv_flags.is_empty(), "1.3 rows per group is not group structure");
        assert_eq!(f.s("cv"), "stratified");
        assert_eq!(f.get("cv").unwrap().tag, Tag::Inferred);
        // Time order and group structure flag CV as a question.
        let probe2 = json!({"sample_header": ["id", "y"], "targets": {"y": {"dtype": "float64", "nunique": 900}},
            "time_order": [{"col": "date", "train_max": "2020-01-01", "test_min": "2020-02-01", "test_after_train": true}],
            "group_candidates": [{"col": "user_id", "rows_per_group": 12.0, "test_overlap": 0.0}]});
        let mut g = Facts::default();
        apply_probe(&mut g, &probe2);
        assert_eq!(g.cv_flags.len(), 2);
        // Flags pick the scheme (docs/mechanics.md §3); the interview still confirms it (coverage open).
        assert_eq!(g.s("cv"), "group_time");
        assert_eq!((g.s("cv_time_col").as_str(), g.s("cv_group_col").as_str()), ("date", "user_id"));
        assert_eq!(crate::kickoff::init_coverage(&g)["cv"].status, "open");
        assert!(card_text(&g).contains("CV flags"));
        // Adversarial validation: AUC ≥ 0.7, no structure → stratified, the most-test-like holdout offered.
        let mut h = Facts::default();
        h.set("metric", Field::new(json!("accuracy"), Tag::Fact, "q"));
        let probe3 = json!({"sample_header": ["id", "y"], "targets": {"y": {"dtype": "int64", "nunique": 2}}, "time_order": [], "group_candidates": [],
            "adversarial": {"auc": 0.81, "top": [["x3", 0.6]], "n_train": 5000, "n_test": 4000, "mimic": {"random": 0.8, "adversarial": 0.62}}});
        apply_probe(&mut h, &probe3);
        assert_eq!(h.s("cv"), "stratified");
        assert_eq!(h.s("cv_offered"), "adversarial");
        assert!(h.s("adversarial_auc").starts_with("0.81"));
        assert!(h.s("cv_mimic").contains("0.800"), "{}", h.s("cv_mimic"));
        // A tiny visible test: its statistics are ignored and the scheme is a question.
        let probe4 = json!({"sample_header": ["id", "y"], "targets": {"y": {"dtype": "int64", "nunique": 2}}, "time_order": [], "group_candidates": [],
            "adversarial": {"auc": 0.95, "top": [["x3", 0.6]], "n_train": 5000, "n_test": 300, "mimic": {}}});
        let mut k = Facts::default();
        apply_probe(&mut k, &probe4);
        assert_eq!(k.get("cv").unwrap().tag, Tag::Ask);
        assert_eq!(crate::kickoff::init_coverage(&k)["cv"].status, "open");
        assert!(probe_code(Some("train.csv"), None, Some("s.csv")).contains("HK_PROBE"));
    }

    #[test]
    fn code_requirements_are_quoted() {
        let pages = vec![("code-requirements".to_string(), "This is a Code Competition. Submissions must be made through Notebooks.\n- CPU Notebook <= 9 hours run-time\n- GPU Notebook <= 4 hours run-time\n- Internet access disabled\n- Submission file must be named submission.parquet\nYour notebook uses the kaggle_evaluation.foo_bar_inference_server API.\nThe hidden test set has approximately 1,250,000 rows in the test.".to_string())];
        let f: std::collections::BTreeMap<String, Field> = code_facts(&pages).into_iter().collect();
        assert_eq!(f["code_cpu_limit_h"].value, json!(9.0));
        assert_eq!(f["code_gpu_limit_h"].value, json!(4.0));
        assert_eq!(f["code_internet"].value, json!(false));
        assert_eq!(f["code_output_file"].value, json!("submission.parquet"));
        assert_eq!(f["code_gateway"].value, json!("kaggle_evaluation.foo_bar_inference_server"));
        assert_eq!(f["hidden_rows"].value, json!(1_250_000));
        assert!(f.values().all(|x| x.tag == Tag::Fact && x.evidence.contains('"')));
        let mut c = f.clone();
        c.insert("code_competition".into(), Field::new(json!(true), Tag::Fact, "p: \"This is a Code Competition\""));
        let cfg = crate::kickoff::code_from_contract(&c).unwrap();
        assert_eq!(cfg.mode, crate::package::CodeMode::Gateway);
        assert_eq!(cfg.gateway_class.as_deref(), Some("FooBarInferenceServer"));
        assert_eq!(cfg.hidden_rows, Some(1_250_000));
        assert!(cfg.problems(&pages).is_empty(), "{:?}", cfg.problems(&pages));
        // No hidden size on the page: asked at kickoff.
        c.remove("hidden_rows");
        assert!(crate::kickoff::code_from_contract(&c).unwrap().problems(&pages).iter().any(|p| p.contains("hidden_rows")));
    }

    #[test]
    fn scorer_types() {
        assert_eq!(scorer_for("titanic", "Getting Started", Some(true)).0, ScorerType::Holdout);
        let (s, _, u) = scorer_for("google-verifiable-quantum-circuit-compilation", "Featured", None);
        assert!(s == ScorerType::ExactObjective && u.is_none());
        assert!(scorer_for("lux-ai", "Simulations", None).2.unwrap().contains("unsupported"));
        assert_eq!(scorer_for("x", "Featured", Some(false)).0, ScorerType::LbOnly);
        assert_eq!(parse_date("September 28, 2012").as_deref(), Some("2012-09-28"));
        assert_eq!(parse_date("2030-01-01T00:00:00").as_deref(), Some("2030-01-01"));
    }
}
