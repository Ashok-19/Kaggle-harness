//! JSONL and JSON persistence. JSONL files are append-only and are the source of truth.

use anyhow::{Context, Result};
use serde::{de::DeserializeOwned, Serialize};
use std::io::{BufRead, Write};
use std::path::Path;

pub fn append_jsonl<T: Serialize>(path: &Path, row: &T) -> Result<()> {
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

/// Reads every row; malformed lines are skipped (and reported on stderr) rather than fatal.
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
            Err(e) => eprintln!("warning: {}:{}: skipped malformed row: {e}", path.display(), i + 1),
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
    let tmp = path.with_extension("json.tmp");
    write_synced(&tmp, (serde_json::to_string_pretty(v)? + "\n").as_bytes())?;
    std::fs::rename(&tmp, path).with_context(|| format!("rename into {}", path.display()))?;
    sync_dir(path);
    Ok(())
}

pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = std::path::PathBuf::from(tmp);
    write_synced(&tmp, bytes)?;
    std::fs::rename(&tmp, path).with_context(|| format!("rename into {}", path.display()))?;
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
}
