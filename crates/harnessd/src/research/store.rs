//! The global research cache, shared across competitions (`<hk_home>/global/`):
//! - `papers/index/<key>.json`: every id the harness resolved (search, batch, id_list, title);
//! - `papers/hf/<arxiv>.json`: Hugging Face code/weights links per paper;
//! - `papers/<key>v<N>/paper.json`: table of contents, abstract and sections of one version;
//! - `code/<owner>__<repo>@<sha>.json`: a pinned repository card.
//!
//! Workers never see these files: tools return bounded slices of them.

use super::search::Hit;
use crate::paths::Ws;
use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// `<hk_home>/global` for a real workspace (`<hk_home>/comps/<slug>`); `<ws>/_global` otherwise
/// (tests use temporary workspaces).
pub fn global_root(ws: &Ws) -> PathBuf {
    match ws.root.parent() {
        Some(p) if p.file_name().map(|n| n == "comps").unwrap_or(false) => p.parent().map(|h| h.join("global")).unwrap_or_else(|| ws.root.join("_global")),
        _ => ws.root.join("_global"),
    }
}

pub fn safe(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-') { c } else { '_' }).take(120).collect()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct IndexRow {
    hit: Hit,
    via: String,
    ts: DateTime<Utc>,
}

fn index_path(g: &Path, key: &str) -> PathBuf {
    g.join("papers").join("index").join(format!("{}.json", safe(key)))
}

pub fn index_put(g: &Path, h: &Hit, via: &str) -> Result<()> {
    let p = index_path(g, &h.key);
    crate::paths::ensure_dir(p.parent().unwrap())?;
    let mut hit = h.clone();
    if let Some(old) = index_get(g, &h.key) {
        // Keep the newest version and any link already known.
        hit.version = hit.version.max(old.version);
        hit.code = hit.code.or(old.code);
        hit.weights = hit.weights.max(old.weights);
        hit.infl = hit.infl.max(old.infl);
        if hit.title.is_empty() {
            hit.title = old.title;
        }
    }
    crate::store::save_json(&p, &IndexRow { hit, via: via.into(), ts: Utc::now() })
}

/// A resolved id (existence verified by the harness).
pub fn index_get(g: &Path, key: &str) -> Option<Hit> {
    let t = std::fs::read_to_string(index_path(g, key)).ok()?;
    serde_json::from_str::<IndexRow>(&t).ok().map(|r| r.hit)
}

pub fn hf_meta_get(g: &Path, arxiv: &str) -> Option<(Option<String>, Option<u32>)> {
    let t = std::fs::read_to_string(g.join("papers").join("hf").join(format!("{}.json", safe(arxiv)))).ok()?;
    let v: serde_json::Value = serde_json::from_str(&t).ok()?;
    Some((v["code"].as_str().map(String::from), v["models"].as_u64().map(|n| n as u32)))
}

pub fn hf_meta_put(g: &Path, arxiv: &str, code: Option<String>, models: Option<u32>) -> Result<()> {
    let p = g.join("papers").join("hf").join(format!("{}.json", safe(arxiv)));
    crate::paths::ensure_dir(p.parent().unwrap())?;
    crate::store::save_json(&p, &serde_json::json!({"code": code, "models": models, "ts": Utc::now()}))
}

/// One paper version as the harness extracted it.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct PaperDoc {
    pub key: String,
    pub version: Option<u32>,
    pub title: String,
    /// arxiv_html | pdftotext (| grobid: docs cached before wave 2)
    pub source: String,
    pub abstract_text: String,
    /// (name, text), in document order. Names are what the worker passes to read one.
    pub sections: Vec<(String, String)>,
    /// Lines dropped by the injection filter, over the whole document.
    #[serde(default)]
    pub dropped: u32,
    pub fetched: Option<DateTime<Utc>>,
}

impl PaperDoc {
    pub fn section(&self, name: &str) -> Option<&(String, String)> {
        let want = name.trim().to_lowercase();
        let num = want.split_whitespace().next().unwrap_or("").trim_end_matches('.').to_string();
        // "4", "4.1" or an appendix letter "a" names a section by its number.
        let numeric = num.chars().next().map(|c| c.is_ascii_digit()).unwrap_or(false) || (num.len() == 1 && num.chars().all(|c| c.is_ascii_alphabetic()));
        let first = |n: &str| n.to_lowercase().split_whitespace().next().unwrap_or("").trim_end_matches('.').to_string();
        self.sections
            .iter()
            .find(|(n, _)| n.to_lowercase() == want)
            .or_else(|| if numeric { self.sections.iter().find(|(n, _)| first(n) == num) } else { None })
            .or_else(|| self.sections.iter().find(|(n, _)| n.to_lowercase().contains(&want) && want.len() >= 4))
    }
    /// Text of a section by name, or the abstract.
    pub fn text_of(&self, name: &str) -> Option<String> {
        if name.trim().eq_ignore_ascii_case("abstract") {
            return Some(self.abstract_text.clone());
        }
        self.section(name).map(|(_, t)| t.clone())
    }
}

pub fn paper_dir(g: &Path, key: &str, version: Option<u32>) -> PathBuf {
    let v = version.map(|v| format!("v{v}")).unwrap_or_default();
    g.join("papers").join(format!("{}{v}", safe(key)))
}

pub fn doc_put(g: &Path, d: &PaperDoc) -> Result<()> {
    let dir = paper_dir(g, &d.key, d.version);
    crate::paths::ensure_dir(&dir)?;
    crate::store::save_json(&dir.join("paper.json"), d)
}

pub fn doc_get(g: &Path, key: &str, version: Option<u32>) -> Option<PaperDoc> {
    let t = std::fs::read_to_string(paper_dir(g, key, version).join("paper.json")).ok()?;
    serde_json::from_str(&t).ok()
}

/// The newest cached version of a paper (any version), if any.
pub fn doc_latest(g: &Path, key: &str) -> Option<PaperDoc> {
    let base = safe(key);
    let mut best: Option<PaperDoc> = None;
    for e in std::fs::read_dir(g.join("papers")).into_iter().flatten().flatten() {
        let n = e.file_name().to_string_lossy().to_string();
        let rest = match n.strip_prefix(&base) {
            Some(r) => r,
            None => continue,
        };
        if !(rest.is_empty() || (rest.starts_with('v') && rest[1..].bytes().all(|b| b.is_ascii_digit()))) {
            continue;
        }
        if let Some(d) = std::fs::read_to_string(e.path().join("paper.json")).ok().and_then(|t| serde_json::from_str::<PaperDoc>(&t).ok()) {
            if best.as_ref().map(|b| d.version > b.version).unwrap_or(true) {
                best = Some(d);
            }
        }
    }
    best
}

/// Is `quote` in the cached `section` of any cached version of `key`? Returns the version that
/// holds it.
pub fn quote_source(g: &Path, key: &str, section: &str, quote: &str) -> std::result::Result<Option<u32>, String> {
    let base = safe(key);
    let mut tried = 0;
    let mut last_err = format!("{key} has no cached text: read the section with paper_read first");
    for e in std::fs::read_dir(g.join("papers")).into_iter().flatten().flatten() {
        let n = e.file_name().to_string_lossy().to_string();
        let Some(rest) = n.strip_prefix(&base) else { continue };
        if !(rest.is_empty() || (rest.starts_with('v') && rest[1..].bytes().all(|b| b.is_ascii_digit()))) {
            continue;
        }
        let Some(d) = std::fs::read_to_string(e.path().join("paper.json")).ok().and_then(|t| serde_json::from_str::<PaperDoc>(&t).ok()) else { continue };
        tried += 1;
        match d.text_of(section) {
            Some(t) => match super::guards::quote_in(quote, &t) {
                Ok(()) => return Ok(d.version),
                Err(e) => last_err = e,
            },
            None => last_err = format!("section '{section}' is not in the cached text of {key} (sections: {})", d.sections.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>().join("; ")),
        }
    }
    let _ = tried;
    Err(last_err)
}
