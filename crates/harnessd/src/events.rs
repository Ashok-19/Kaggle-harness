//! A workspace's `events.jsonl`, rotated monthly with a day → byte-offset index (G35).
//!
//! - New rows go to `events.jsonl`. When its first row is from an earlier month than the row
//!   being written, the file is renamed to `events-YYYYMM.jsonl` (the month of its first row)
//!   and a new one starts. Old months are never rewritten.
//! - `events.idx.json` maps each day (YYYY-MM-DD) of the current file to the byte offset of its
//!   first row, so readers that want the last day or week seek instead of parsing weeks.
//! - `read_all` returns every month in order (attributions, plan history, timelines);
//!   `read_since(t)` skips whole months before `t` and seeks inside the current file.

use crate::model::Event;
use crate::paths::Ws;
use crate::store;
use anyhow::Result;
use chrono::{DateTime, Datelike, Utc};
use serde::de::DeserializeOwned;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

fn idx_path(ws: &Ws) -> PathBuf {
    ws.root.join("events.idx.json")
}

fn month_of(t: DateTime<Utc>) -> String {
    format!("{:04}{:02}", t.year(), t.month())
}

/// Archived months, oldest first: (YYYYMM, path).
pub fn archives(ws: &Ws) -> Vec<(String, PathBuf)> {
    let mut v: Vec<(String, PathBuf)> = std::fs::read_dir(&ws.root)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let n = e.file_name().to_string_lossy().to_string();
            let m = n.strip_prefix("events-")?.strip_suffix(".jsonl")?.to_string();
            (m.len() == 6 && m.chars().all(|c| c.is_ascii_digit())).then(|| (m, e.path()))
        })
        .collect();
    v.sort();
    v
}

/// Month of the current file's first row (cached per path; reset on rotation).
static FIRST: Mutex<Option<HashMap<PathBuf, String>>> = Mutex::new(None);

fn first_month(p: &Path) -> Option<String> {
    let mut g = FIRST.lock().unwrap_or_else(|e| e.into_inner());
    let m = g.get_or_insert_with(HashMap::new);
    if let Some(x) = m.get(p) {
        if p.exists() {
            return Some(x.clone());
        }
    }
    use std::io::BufRead;
    let f = std::fs::File::open(p).ok()?;
    let mut line = String::new();
    std::io::BufReader::new(f).read_line(&mut line).ok()?;
    let v: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
    let t: DateTime<Utc> = serde_json::from_value(v.get("ts")?.clone()).ok()?;
    let mo = month_of(t);
    m.insert(p.to_path_buf(), mo.clone());
    Some(mo)
}

fn forget_first(p: &Path) {
    if let Some(m) = FIRST.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        m.remove(p);
    }
}

/// Rotate `events.jsonl` if its first row is from an earlier month than `now`.
pub fn maybe_rotate(ws: &Ws, now: DateTime<Utc>) -> Result<bool> {
    let p = ws.events();
    let Some(first) = first_month(&p) else { return Ok(false) };
    if first >= month_of(now) {
        return Ok(false);
    }
    let mut dest = ws.root.join(format!("events-{first}.jsonl"));
    let mut n = 1;
    while dest.exists() {
        dest = ws.root.join(format!("events-{first}.{n}.jsonl"));
        n += 1;
    }
    std::fs::rename(&p, &dest)?;
    forget_first(&p);
    let _ = std::fs::remove_file(idx_path(ws));
    Ok(true)
}

/// Append one event (rotation and the day index included).
pub fn append(ws: &Ws, e: &Event) -> Result<()> {
    let l = store::lock_exclusive(&ws.events())?;
    maybe_rotate(ws, e.ts)?;
    let p = ws.events();
    let off = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
    store::append_jsonl_held(&l, &p, e)?;
    let day = e.ts.format("%Y-%m-%d").to_string();
    let mut idx: BTreeMap<String, u64> = store::load_json(&idx_path(ws)).unwrap_or_default();
    if !idx.contains_key(&day) {
        // Rows other writers appended since the last indexed day may already be of this day:
        // the entry is the first row of the day found from there (one day's rows at most).
        let from = idx.values().copied().max().unwrap_or(0);
        let at = first_of_day(&p, from, &day).unwrap_or(off).min(off);
        idx.insert(day, at);
        let _ = store::save_json(&idx_path(ws), &idx);
    }
    Ok(())
}

/// Offset of the first row at or after `from` whose day is `day` or later.
fn first_of_day(p: &Path, from: u64, day: &str) -> Option<u64> {
    use std::io::{BufRead, Seek, SeekFrom};
    let mut f = std::fs::File::open(p).ok()?;
    f.seek(SeekFrom::Start(from)).ok()?;
    let mut r = std::io::BufReader::new(f);
    let mut pos = from;
    let mut line = String::new();
    loop {
        line.clear();
        let n = r.read_line(&mut line).ok()?;
        if n == 0 {
            return None;
        }
        let d = serde_json::from_str::<serde_json::Value>(line.trim()).ok().and_then(|v| v["ts"].as_str().map(|t| t.get(..10).unwrap_or("").to_string()));
        if d.as_deref().map(|d| d >= day).unwrap_or(false) {
            return Some(pos);
        }
        pos += n as u64;
    }
}

fn read_file<T: DeserializeOwned>(p: &Path, from: u64) -> Vec<T> {
    if from == 0 {
        return store::read_jsonl(p).unwrap_or_default();
    }
    use std::io::{BufRead, Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(p) else { return vec![] };
    if f.seek(SeekFrom::Start(from)).is_err() {
        return vec![];
    }
    std::io::BufReader::new(f).lines().map_while(|l| l.ok()).filter(|l| !l.trim().is_empty()).filter_map(|l| serde_json::from_str(&l).ok()).collect()
}

/// Every event, oldest first, across the archived months and the current file.
pub fn read_all<T: DeserializeOwned>(ws: &Ws) -> Vec<T> {
    let mut out = vec![];
    for (_, p) in archives(ws) {
        out.extend(read_file::<T>(&p, 0));
    }
    out.extend(read_file::<T>(&ws.events(), 0));
    out
}

/// Events from `since` on (possibly a little earlier: whole days), oldest first.
pub fn read_since<T: DeserializeOwned>(ws: &Ws, since: DateTime<Utc>) -> Vec<T> {
    let m = month_of(since);
    let mut out = vec![];
    for (mo, p) in archives(ws) {
        if mo >= m {
            out.extend(read_file::<T>(&p, 0));
        }
    }
    let day = since.format("%Y-%m-%d").to_string();
    let idx: BTreeMap<String, u64> = store::load_json(&idx_path(ws)).unwrap_or_default();
    // The offset of the first indexed day at or after `since`, only when the index reaches back
    // to `since`. An index that starts later (rows written before it, or by a writer that
    // doesn't index) would skip those rows, so the file is read from the start.
    let covered = idx.range(..=day.clone()).next_back().is_some();
    let off = if out.is_empty() && covered { idx.range(day..).next().map(|(_, o)| *o).unwrap_or(0) } else { 0 };
    let len = std::fs::metadata(ws.events()).map(|m| m.len()).unwrap_or(0);
    out.extend(read_file::<T>(&ws.events(), if off <= len { off } else { 0 }));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn ws() -> (tempfile::TempDir, Ws) {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("comps").join("ev");
        std::fs::create_dir_all(&root).unwrap();
        (d, Ws { slug: "ev".into(), root })
    }

    fn ev(t: DateTime<Utc>, k: &str) -> Event {
        Event { ts: t, kind: k.into(), data: serde_json::json!({}) }
    }

    #[test]
    fn rotates_monthly_and_reads_back_in_order() {
        let (_d, ws) = ws();
        let oct = Utc.with_ymd_and_hms(2026, 10, 30, 12, 0, 0).unwrap();
        let nov1 = Utc.with_ymd_and_hms(2026, 11, 1, 0, 5, 0).unwrap();
        let nov3 = Utc.with_ymd_and_hms(2026, 11, 3, 9, 0, 0).unwrap();
        append(&ws, &ev(oct, "a")).unwrap();
        append(&ws, &ev(oct + chrono::Duration::hours(1), "b")).unwrap();
        append(&ws, &ev(nov1, "c")).unwrap();
        append(&ws, &ev(nov3, "d")).unwrap();
        assert_eq!(archives(&ws).len(), 1);
        assert!(ws.root.join("events-202610.jsonl").exists());
        let all: Vec<Event> = read_all(&ws);
        assert_eq!(all.iter().map(|e| e.kind.as_str()).collect::<Vec<_>>(), vec!["a", "b", "c", "d"]);
        // Since Nov 2: the archive is skipped and the index seeks past Nov 1.
        let recent: Vec<Event> = read_since(&ws, Utc.with_ymd_and_hms(2026, 11, 2, 0, 0, 0).unwrap());
        assert_eq!(recent.iter().map(|e| e.kind.as_str()).collect::<Vec<_>>(), vec!["d"]);
        // Since late October: the archive is read too.
        let wide: Vec<Event> = read_since(&ws, oct);
        assert_eq!(wide.len(), 4);
    }

    /// An index that starts after `since` (rows written before it, or without it) doesn't skip
    /// those rows. The digest test failed before 07:00 UTC because of this.
    #[test]
    fn index_starting_after_since_reads_the_earlier_rows() {
        let (_d, ws) = ws();
        let nov2 = Utc.with_ymd_and_hms(2026, 11, 2, 20, 0, 0).unwrap();
        let nov3 = Utc.with_ymd_and_hms(2026, 11, 3, 2, 0, 0).unwrap();
        store::append_jsonl(&ws.events(), &ev(nov2, "raw")).unwrap();
        append(&ws, &ev(nov3, "indexed")).unwrap();
        let got: Vec<Event> = read_since(&ws, Utc.with_ymd_and_hms(2026, 11, 2, 6, 0, 0).unwrap());
        assert_eq!(got.iter().map(|e| e.kind.as_str()).collect::<Vec<_>>(), vec!["raw", "indexed"]);
    }
}
