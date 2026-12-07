//! Persistent read cache for `kaggle_read` (docs/token-efficiency.md P0 §8).
//!
//! `<ws>/intel/reads/<kind>/<key>.json`, keyed by kind + ref + version:
//! - notebooks (`kernel`): version = the notebook's `lastRunTime` as last seen by the harness
//!   corpus (`intel/kernels/index.json`); unknown versions stay valid for `CONTENT_TTL_H`;
//! - discussions (`topic`): version = the comment count, as last seen in a cached topics list;
//! - lists (topics, kernels, leaderboard, pages, search): plain TTL (`LIST_TTL_H`).
//!
//! A repeat read of a notebook or discussion returns a digest (the first `DIGEST_CHARS` chars plus
//! the adopt/reject notes recorded with `read_note`) unless `full=true`. Failed refs are remembered
//! for `FAILED_TTL_H` and refused with the earlier error. Everything here is harness-side state:
//! workers never see the files.

use crate::paths::Ws;
use crate::store;
use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub const DIGEST_CHARS: usize = 4000;
pub const CONTENT_TTL_H: i64 = 24 * 7;
pub const LIST_TTL_H: i64 = 6;
/// Hours a non-transient failed ref is refused (short: a retry is cheap, a lost read is not).
pub const FAILED_TTL_H: i64 = 1;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReadNote {
    pub ts: DateTime<Utc>,
    /// adopt | reject | later
    pub verdict: String,
    pub note: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReadEntry {
    /// kernel | topic | list
    pub kind: String,
    #[serde(rename = "ref")]
    pub rref: String,
    pub version: Option<String>,
    pub fetched: DateTime<Utc>,
    pub text: String,
    #[serde(default)]
    pub notes: Vec<ReadNote>,
    #[serde(default)]
    pub reads: u32,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Failures {
    #[serde(default)]
    by_key: std::collections::BTreeMap<String, (DateTime<Utc>, String)>,
}

pub fn dir(ws: &Ws) -> PathBuf {
    ws.root.join("intel").join("reads")
}

fn safe(s: &str) -> String {
    let t: String = s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '.' { c } else { '_' }).take(100).collect();
    if t == s {
        t
    } else {
        format!("{t}-{}", &store::sha256_hex(s.as_bytes())[..8])
    }
}

fn path(ws: &Ws, kind: &str, rref: &str) -> PathBuf {
    dir(ws).join(kind).join(format!("{}.json", safe(rref)))
}

pub fn get(ws: &Ws, kind: &str, rref: &str) -> Option<ReadEntry> {
    let p = path(ws, kind, rref);
    std::fs::read_to_string(p).ok().and_then(|t| serde_json::from_str(&t).ok())
}

pub fn put(ws: &Ws, e: &ReadEntry) -> Result<()> {
    let p = path(ws, &e.kind, &e.rref);
    crate::paths::ensure_dir(p.parent().unwrap())?;
    store::save_json(&p, e)
}

/// Every cached content read (kernels and topics), newest first.
pub fn content_entries(ws: &Ws) -> Vec<ReadEntry> {
    let mut out = vec![];
    for kind in ["kernel", "topic"] {
        for f in std::fs::read_dir(dir(ws).join(kind)).into_iter().flatten().flatten() {
            if let Some(e) = std::fs::read_to_string(f.path()).ok().and_then(|t| serde_json::from_str::<ReadEntry>(&t).ok()) {
                out.push(e);
            }
        }
    }
    out.sort_by(|a, b| b.fetched.cmp(&a.fetched).then(a.rref.cmp(&b.rref)));
    out
}

/// The version marker the harness currently knows for a content ref (None = unknown).
pub fn current_version(ws: &Ws, kind: &str, rref: &str) -> Option<String> {
    match kind {
        "kernel" => crate::corpus::index(ws).ok()?.into_iter().find(|e| e.kref == rref).and_then(|e| e.last_run),
        "topic" => {
            // Newest cached topics list that mentions this id: "id | title | votes | comments | date".
            let mut lists: Vec<ReadEntry> = std::fs::read_dir(dir(ws).join("list"))
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|f| std::fs::read_to_string(f.path()).ok().and_then(|t| serde_json::from_str::<ReadEntry>(&t).ok()))
                .filter(|e| e.rref.starts_with("topics|"))
                .collect();
            lists.sort_by(|a, b| b.fetched.cmp(&a.fetched));
            for l in lists {
                for line in l.text.lines() {
                    let cols: Vec<&str> = line.split(" | ").collect();
                    if cols.len() >= 5 && cols[0].trim() == rref {
                        return Some(format!("comments={}", cols[cols.len() - 2].trim()));
                    }
                }
            }
            None
        }
        _ => None,
    }
}

/// Version marker of a freshly fetched topic text ("topic N | title | V votes | C comments | ...").
pub fn topic_version_of(text: &str) -> Option<String> {
    let first = text.lines().next()?;
    first.split(" | ").find_map(|c| c.trim().strip_suffix(" comments").map(|n| format!("comments={}", n.trim())))
}

/// Is the cached entry still valid?
pub fn fresh(ws: &Ws, e: &ReadEntry, now: DateTime<Utc>) -> bool {
    match e.kind.as_str() {
        "list" => now - e.fetched < Duration::hours(LIST_TTL_H),
        kind => match (current_version(ws, kind, &e.rref), &e.version) {
            (Some(cur), Some(have)) => cur == *have,
            (Some(_), None) => false,
            (None, _) => now - e.fetched < Duration::hours(CONTENT_TTL_H),
        },
    }
}

pub fn notes_text(e: &ReadEntry) -> String {
    if e.notes.is_empty() {
        return "NOTES: none yet (record one with read_note: adopt, reject or later).".into();
    }
    let mut s = String::from("NOTES:");
    for n in &e.notes {
        s.push_str(&format!("\n- {} {}: {}", n.ts.format("%Y-%m-%d"), n.verdict, n.note));
    }
    s
}

/// The digest returned on a repeat read.
pub fn digest(e: &ReadEntry) -> String {
    let n = e.text.chars().count();
    let head: String = e.text.chars().take(DIGEST_CHARS).collect();
    let more = if n > DIGEST_CHARS { format!("\n…[digest: {} more chars; call again with full=true for the whole text]", n - DIGEST_CHARS) } else { String::new() };
    format!(
        "[already read: {} {} (fetched {}, version {}); this is the stored digest]\n{head}{more}\n{}",
        e.kind,
        e.rref,
        e.fetched.format("%Y-%m-%d %H:%M"),
        e.version.as_deref().unwrap_or("unknown"),
        notes_text(e)
    )
}

fn failures_path(ws: &Ws) -> PathBuf {
    dir(ws).join("failed.json")
}

fn load_failures(ws: &Ws) -> Failures {
    std::fs::read_to_string(failures_path(ws)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

/// The earlier error for a ref that failed within `FAILED_TTL_H`.
pub fn failed(ws: &Ws, key: &str, now: DateTime<Utc>) -> Option<(DateTime<Utc>, String)> {
    load_failures(ws).by_key.get(key).filter(|(t, _)| now - *t < Duration::hours(FAILED_TTL_H)).cloned()
}

pub fn record_failure(ws: &Ws, key: &str, error: &str, now: DateTime<Utc>) -> Result<()> {
    let mut f = load_failures(ws);
    f.by_key.retain(|_, (t, _)| now - *t < Duration::hours(FAILED_TTL_H));
    f.by_key.insert(key.into(), (now, error.chars().take(300).collect()));
    crate::paths::ensure_dir(&dir(ws))?;
    store::save_json(&failures_path(ws), &f)
}

/// Normalise a note ref: "owner/slug" → (kernel, ref); "123" or "topic 123" → (topic, "123").
pub fn parse_ref(r: &str) -> Option<(&'static str, String)> {
    let r = r.trim();
    let r = r.strip_prefix("kernel:").or_else(|| r.strip_prefix("notebook:")).unwrap_or(r);
    let t = r.strip_prefix("topic:").or_else(|| r.strip_prefix("topic ")).unwrap_or(r).trim();
    if !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit()) {
        return Some(("topic", t.to_string()));
    }
    if crate::kjobs::valid_kernel_ref(r) {
        return Some(("kernel", r.to_string()));
    }
    None
}

/// Record an adopt/reject/later note on a cached read. Err(msg) for a user error.
pub fn add_note(ws: &Ws, rref: &str, verdict: &str, note: &str, now: DateTime<Utc>) -> Result<std::result::Result<String, String>> {
    if !["adopt", "reject", "later"].contains(&verdict) {
        return Ok(Err("'verdict' must be adopt, reject or later".into()));
    }
    let note = note.split_whitespace().collect::<Vec<_>>().join(" ");
    if note.is_empty() || note.chars().count() > 2000 {
        return Ok(Err("'note' must be 1-2000 characters".into()));
    }
    let Some((kind, r)) = parse_ref(rref) else {
        return Ok(Err("'ref' must be a notebook ref owner/slug or a discussion topic id".into()));
    };
    let Some(mut e) = get(ws, kind, &r) else {
        return Ok(Err(format!("no cached read of {kind} {r}: read it with kaggle_read first")));
    };
    e.notes.push(ReadNote { ts: now, verdict: verdict.into(), note });
    if e.notes.len() > 10 {
        e.notes.remove(0);
    }
    put(ws, &e)?;
    Ok(Ok(format!("noted on {kind} {r} ({} notes); later reads show it", e.notes.len())))
}

/// Strategist brief section: earlier content reads with their notes (research digests).
pub fn brief_section(ws: &Ws, max: usize) -> String {
    let es = content_entries(ws);
    if es.is_empty() {
        return "EARLIER READS: none (kaggle_read results are cached; a repeat read returns a digest).".into();
    }
    let mut out = format!(
        "EARLIER READS (cached; a repeat kaggle_read returns a {DIGEST_CHARS}-char digest, full=true for the text){}:\n",
        if es.len() > max { format!(", newest {max} of {}", es.len()) } else { String::new() }
    );
    for e in es.iter().take(max) {
        let notes = if e.notes.is_empty() {
            "no note".to_string()
        } else {
            e.notes.iter().map(|n| format!("{}: {}", n.verdict, crate::cards::cut_head(&n.note, 160))).collect::<Vec<_>>().join(" / ")
        };
        out.push_str(&format!("- {} {} ({}, {} chars): {notes}\n", e.kind, e.rref, e.fetched.format("%Y-%m-%d"), e.text.chars().count()));
    }
    out.trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digest_notes_failures_versions() {
        let (_d, ws) = crate::facts::tests::tmp_ws();
        let now = Utc::now();
        let e = ReadEntry { kind: "kernel".into(), rref: "a/b-c".into(), version: None, fetched: now, text: "x".repeat(6000), notes: vec![], reads: 1 };
        put(&ws, &e).unwrap();
        assert!(fresh(&ws, &get(&ws, "kernel", "a/b-c").unwrap(), now));
        assert!(!fresh(&ws, &e, now + Duration::hours(CONTENT_TTL_H + 1)));
        let d = digest(&e);
        assert!(d.len() < 4300 && d.contains("2000 more chars") && d.contains("full=true"), "{d}");
        assert_eq!(add_note(&ws, "a/b-c", "adopt", "family groups via surname+ticket", now).unwrap(), Ok("noted on kernel a/b-c (1 notes); later reads show it".into()));
        assert!(add_note(&ws, "x/y", "adopt", "n", now).unwrap().unwrap_err().contains("no cached read"));
        assert!(add_note(&ws, "a/b-c", "maybe", "n", now).unwrap().is_err());
        assert!(digest(&get(&ws, "kernel", "a/b-c").unwrap()).contains("adopt: family groups"));
        assert!(brief_section(&ws, 5).contains("kernel a/b-c") && brief_section(&ws, 5).contains("adopt: family groups"));

        record_failure(&ws, "kernel|a/b", "pull produced no source file", now).unwrap();
        assert_eq!(failed(&ws, "kernel|a/b", now + Duration::minutes(30)).unwrap().1, "pull produced no source file");
        assert!(failed(&ws, "kernel|a/b", now + Duration::hours(2)).is_none(), "refused for FAILED_TTL_H (1 h) only");

        // Topic versions from a cached topics list.
        let list = ReadEntry { kind: "list".into(), rref: "topics|hot|1".into(), version: None, fetched: now, text: "topics (hot, page 1): id | title | votes | comments | date\n6240 | Rolling | 50 | 12 | 2020-01-01".into(), notes: vec![], reads: 1 };
        put(&ws, &list).unwrap();
        assert_eq!(current_version(&ws, "topic", "6240").as_deref(), Some("comments=12"));
        let t = ReadEntry { kind: "topic".into(), rref: "6240".into(), version: Some("comments=11".into()), fetched: now, text: "t".into(), notes: vec![], reads: 1 };
        assert!(!fresh(&ws, &t, now), "a new comment invalidates the cache");
        assert!(fresh(&ws, &ReadEntry { version: Some("comments=12".into()), ..t }, now));
        assert_eq!(topic_version_of("topic 6240 | Rolling | 50 votes | 12 comments | 2020-01-01 | by x").as_deref(), Some("comments=12"));
        assert_eq!(parse_ref("topic 6240"), Some(("topic", "6240".into())));
        assert_eq!(parse_ref("mviola/titanic-wcg"), Some(("kernel", "mviola/titanic-wcg".into())));
    }
}
