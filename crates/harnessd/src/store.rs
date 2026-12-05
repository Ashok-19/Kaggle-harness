//! JSONL and JSON persistence. JSONL files are append-only and are the source of truth.

use anyhow::{Context, Result};
use serde::{de::DeserializeOwned, Serialize};
use std::io::{BufRead, Write};
use std::path::Path;

/// Append one row under the file's lock (`<path>.lock`), so concurrent writers never interleave
/// a row with another's torn-line guard. A caller that already holds that lock uses
/// `append_jsonl_held` (flock does not nest: taking it again would block forever).
pub fn append_jsonl<T: Serialize>(path: &Path, row: &T) -> Result<()> {
    let l = lock_exclusive(path)?;
    append_jsonl_held(&l, path, row)
}

/// `append_jsonl` for a caller that holds `lock_exclusive(path)`.
pub fn append_jsonl_held<T: Serialize>(_held: &FileLock, path: &Path, row: &T) -> Result<()> {
    let mut line = serde_json::to_string(row)?;
    line.push('\n');
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(path)
        .with_context(|| format!("open {}", path.display()))?;
    // Torn-line guard (G32): a crash mid-write can leave the last row without its newline;
    // the next row must not join onto it (that would lose both).
    if needs_newline(&mut f)? {
        line.insert(0, '\n');
    }
    f.write_all(line.as_bytes())?;
    // Durable before the caller acts on it (gates, ledger, submissions are the source of truth).
    if fsync_enabled() {
        f.sync_data()?;
    }
    Ok(())
}

/// True when the file is non-empty and does not end with a newline.
fn needs_newline(f: &mut std::fs::File) -> Result<bool> {
    use std::io::{Read, Seek, SeekFrom};
    let len = f.metadata()?.len();
    if len == 0 {
        return Ok(false);
    }
    f.seek(SeekFrom::Start(len - 1))?;
    let mut b = [0u8; 1];
    f.read_exact(&mut b)?;
    Ok(b[0] != b'\n')
}

/// fsync is on unless `HK_NO_FSYNC` is set (tests on slow disks).
fn fsync_enabled() -> bool {
    std::env::var_os("HK_NO_FSYNC").is_none()
}

fn sync_dir(path: &Path) {
    if !fsync_enabled() {
        return;
    }
    if let Some(d) = path.parent() {
        if let Ok(f) = std::fs::File::open(if d.as_os_str().is_empty() { Path::new(".") } else { d }) {
            let _ = f.sync_all();
        }
    }
}

/// An exclusive advisory lock on `<path>.lock` (flock), released on drop. Serialises
/// read-modify-write cycles across tasks and processes (state.json, gate ids).
pub struct FileLock {
    _f: std::fs::File,
}

pub fn lock_exclusive(path: &Path) -> Result<FileLock> {
    let mut lp = path.as_os_str().to_owned();
    lp.push(".lock");
    let lp = std::path::PathBuf::from(lp);
    if let Some(d) = lp.parent() {
        std::fs::create_dir_all(d).ok();
    }
    let f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lp)
        .with_context(|| format!("open {}", lp.display()))?;
    f.lock().with_context(|| format!("lock {}", lp.display()))?;
    Ok(FileLock { _f: f })
}

/// Files whose rows are the source of truth for decisions (experiments, gates, banked
/// candidates): a malformed row there is a lost record, so it is also reported as an event.
const CRITICAL: &[&str] = &["ledger.jsonl", "gates.jsonl", "bank.jsonl", "bank_tasks.jsonl"];

/// Rows already reported as events (path, line): each is reported once per process.
static REPORTED: std::sync::Mutex<Option<std::collections::BTreeSet<(std::path::PathBuf, usize)>>> = std::sync::Mutex::new(None);

/// A malformed row: stderr always; for a critical file also a `malformed_row` event in the
/// workspace's `events.jsonl` (once per row). The events lock is a leaf here: nothing reads a
/// critical file while holding it.
fn report_malformed(path: &Path, line_no: usize, err: &serde_json::Error) {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let critical = CRITICAL.contains(&name);
    eprintln!("{}: {}:{line_no}: skipped malformed row: {err}", if critical { "ERROR" } else { "warning" }, path.display());
    if !critical {
        return;
    }
    let Some(root) = path.parent().filter(|d| d.join("comp.json").exists() || d.join("events.jsonl").exists()) else { return };
    {
        let mut g = REPORTED.lock().unwrap_or_else(|e| e.into_inner());
        if !g.get_or_insert_with(Default::default).insert((path.to_path_buf(), line_no)) {
            return;
        }
    }
    let slug = root.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ws = crate::paths::Ws { slug, root: root.to_path_buf() };
    if let Err(e) = crate::ops::event(&ws, "malformed_row", serde_json::json!({"file": name, "line": line_no, "error": err.to_string()})) {
        eprintln!("warning: could not record malformed_row for {}: {e:#}", path.display());
    }
}

/// Reads every row; malformed lines are skipped rather than fatal (a crash can tear the last
/// row). Each is reported on stderr, and for critical files also as an event.
pub fn read_jsonl<T: DeserializeOwned>(path: &Path) -> Result<Vec<T>> {
    if !path.exists() {
        return Ok(vec![]);
    }
    let f = std::fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut out = vec![];
    for (i, line) in std::io::BufReader::new(f).lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str(&line) {
            Ok(v) => out.push(v),
            Err(e) => report_malformed(path, i + 1, &e),
        }
    }
    Ok(out)
}

pub fn load_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let s = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    serde_json::from_str(&s).with_context(|| format!("parse {}", path.display()))
}

/// Write-then-rename so readers never see a half-written file; fsync on file and dir.
pub fn save_json<T: Serialize>(path: &Path, v: &T) -> Result<()> {
    write_atomic(path, (serde_json::to_string_pretty(v)? + "\n").as_bytes())
}

/// A temp name no other writer (thread or process) shares: `<path>.tmp.<pid>.<seq>`. With one
/// fixed name, two writers truncated and renamed each other's half-written file.
fn tmp_path(path: &Path) -> std::path::PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".tmp.{}.{}", std::process::id(), SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    std::path::PathBuf::from(tmp)
}

pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = tmp_path(path);
    let r = write_synced(&tmp, bytes).and_then(|_| std::fs::rename(&tmp, path).with_context(|| format!("rename into {}", path.display())));
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r?;
    sync_dir(path);
    Ok(())
}

fn write_synced(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut f = std::fs::File::create(path).with_context(|| format!("write {}", path.display()))?;
    f.write_all(bytes).with_context(|| format!("write {}", path.display()))?;
    if fsync_enabled() {
        f.sync_all()?;
    }
    Ok(())
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(bytes))
}

/// Last `max_bytes` of a string, cut at a line boundary.
pub fn tail(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut start = s.len() - max_bytes;
    while !s.is_char_boundary(start) {
        start += 1;
    }
    let cut = &s[start..];
    match cut.find('\n') {
        Some(i) => cut[i + 1..].to_string(),
        None => cut.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn torn_last_line_does_not_swallow_the_next_row() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("x.jsonl");
        append_jsonl(&p, &serde_json::json!({"a": 1})).unwrap();
        // A crash mid-write: half a row, no newline.
        let mut f = std::fs::OpenOptions::new().append(true).open(&p).unwrap();
        f.write_all(b"{\"a\": 2, \"tr").unwrap();
        drop(f);
        append_jsonl(&p, &serde_json::json!({"a": 3})).unwrap();
        let rows: Vec<serde_json::Value> = read_jsonl(&p).unwrap();
        assert_eq!(rows, vec![serde_json::json!({"a": 1}), serde_json::json!({"a": 3})]);
    }

    #[test]
    fn file_lock_serialises_writers() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("n.json");
        save_json(&p, &0u64).unwrap();
        let hs: Vec<_> = (0..8)
            .map(|_| {
                let p = p.clone();
                std::thread::spawn(move || {
                    for _ in 0..25 {
                        let _l = lock_exclusive(&p).unwrap();
                        let n: u64 = load_json(&p).unwrap();
                        save_json(&p, &(n + 1)).unwrap();
                    }
                })
            })
            .collect();
        for h in hs {
            h.join().unwrap();
        }
        assert_eq!(load_json::<u64>(&p).unwrap(), 200);
    }

    /// B3: 16 threads append large rows and save JSON to one shared file at once. Every row
    /// parses and is present exactly once, every saved file is whole, no temp file is left.
    #[test]
    fn concurrent_appends_and_saves_keep_rows_whole() {
        let d = tempfile::tempdir().unwrap();
        let (jl, js) = (d.path().join("rows.jsonl"), d.path().join("doc.json"));
        const THREADS: usize = 16;
        const ROWS: usize = 50;
        // Rows well over PIPE_BUF (4 KiB), so an unlocked append could interleave.
        let pad = "x".repeat(16 * 1024);
        let hs: Vec<_> = (0..THREADS)
            .map(|t| {
                let (jl, js, pad) = (jl.clone(), js.clone(), pad.clone());
                std::thread::spawn(move || {
                    for i in 0..ROWS {
                        append_jsonl(&jl, &serde_json::json!({"t": t, "i": i, "pad": pad})).unwrap();
                        save_json(&js, &serde_json::json!({"t": t, "i": i, "pad": pad})).unwrap();
                        let v: serde_json::Value = load_json(&js).unwrap();
                        assert_eq!(v["pad"].as_str().map(str::len), Some(pad.len()), "a torn doc.json");
                    }
                })
            })
            .collect();
        for h in hs {
            h.join().unwrap();
        }
        let text = std::fs::read_to_string(&jl).unwrap();
        let mut seen = std::collections::BTreeSet::new();
        for line in text.lines() {
            let v: serde_json::Value = serde_json::from_str(line).expect("every line is one whole row");
            assert_eq!(v["pad"].as_str().map(str::len), Some(pad.len()));
            assert!(seen.insert((v["t"].as_u64().unwrap(), v["i"].as_u64().unwrap())), "a duplicated row");
        }
        assert_eq!(seen.len(), THREADS * ROWS, "a lost row");
        assert_eq!(read_jsonl::<serde_json::Value>(&jl).unwrap().len(), THREADS * ROWS);
        let left: Vec<_> = std::fs::read_dir(d.path()).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).filter(|n| n.contains(".tmp")).collect();
        assert!(left.is_empty(), "temp files left: {left:?}");
    }

    /// B3: each writer gets its own temp name (a fixed `.tmp` was shared by every writer).
    #[test]
    fn temp_names_are_unique() {
        let p = Path::new("/x/state.json");
        let (a, b) = (tmp_path(p), tmp_path(p));
        assert_ne!(a, b);
        assert!(a.to_string_lossy().starts_with(&format!("/x/state.json.tmp.{}.", std::process::id())));
    }

    /// B3: a malformed row in a critical file is reported as an event (once), not only skipped.
    #[test]
    fn malformed_critical_row_is_an_event() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("comps").join("b3");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("comp.json"), "{}").unwrap();
        let ledger = root.join("ledger.jsonl");
        std::fs::write(&ledger, "{\"a\": 1}\nnot json\n{\"a\": 2}\n").unwrap();
        for _ in 0..2 {
            assert_eq!(read_jsonl::<serde_json::Value>(&ledger).unwrap().len(), 2, "good rows still read");
        }
        let ws = crate::paths::Ws { slug: "b3".into(), root: root.clone() };
        let evs: Vec<_> = crate::events::read_all::<crate::model::Event>(&ws).into_iter().filter(|e| e.kind == "malformed_row").collect();
        assert_eq!(evs.len(), 1, "reported once");
        assert_eq!(evs[0].data["file"], "ledger.jsonl");
        assert_eq!(evs[0].data["line"], 2);
        // A non-critical file: stderr only.
        let other = root.join("notes.jsonl");
        std::fs::write(&other, "oops\n").unwrap();
        assert!(read_jsonl::<serde_json::Value>(&other).unwrap().is_empty());
        assert_eq!(crate::events::read_all::<crate::model::Event>(&ws).iter().filter(|e| e.kind == "malformed_row").count(), 1);
    }

    /// A caller holding the file lock appends with `append_jsonl_held` (no self-deadlock).
    #[test]
    fn held_append_does_not_relock() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("g.jsonl");
        let l = lock_exclusive(&p).unwrap();
        append_jsonl_held(&l, &p, &serde_json::json!({"a": 1})).unwrap();
        drop(l);
        append_jsonl(&p, &serde_json::json!({"a": 2})).unwrap();
        assert_eq!(read_jsonl::<serde_json::Value>(&p).unwrap().len(), 2);
    }
}
