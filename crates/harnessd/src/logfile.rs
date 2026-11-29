//! The service's own log file (G14): every `serve::log` line also goes to
//! `$HK_HOME/logs/hk.log`, rotated by size (10 MB × 5 kept: hk.log, hk.log.1 … hk.log.4), so the
//! history survives a volatile journal and a reboot. `logs.tail` reads it back for the app.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const MAX_BYTES: u64 = 10 * 1024 * 1024;
pub const KEEP: usize = 5;

pub fn dir_in(home: &Path) -> PathBuf {
    home.join("logs")
}

pub fn path_in(home: &Path) -> PathBuf {
    dir_in(home).join("hk.log")
}

struct Sink {
    path: PathBuf,
    max: u64,
    keep: usize,
}

static SINK: Mutex<Option<Sink>> = Mutex::new(None);

/// Start writing to `<home>/logs/hk.log` (the supervisor calls this once).
pub fn init(home: &Path) {
    init_with(home, MAX_BYTES, KEEP);
}

pub fn init_with(home: &Path, max: u64, keep: usize) {
    let _ = std::fs::create_dir_all(dir_in(home));
    *SINK.lock().unwrap_or_else(|e| e.into_inner()) = Some(Sink { path: path_in(home), max, keep: keep.max(1) });
}

/// Rename hk.log → hk.log.1 → … keeping `keep` files in all.
pub fn rotate(path: &Path, keep: usize) {
    let name = |i: usize| if i == 0 { path.to_path_buf() } else { PathBuf::from(format!("{}.{i}", path.display())) };
    let _ = std::fs::remove_file(name(keep - 1));
    for i in (0..keep - 1).rev() {
        let _ = std::fs::rename(name(i), name(i + 1));
    }
}

static CAPTURED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// True once `capture_stdio` routes the process's stdout/stderr into the file.
pub fn captured() -> bool {
    CAPTURED.load(std::sync::atomic::Ordering::SeqCst)
}

/// Route everything the service prints (stdout and stderr: the loop's progress lines, errors,
/// panics) into the rotating file too, not only to the journal. Some machines keep no user
/// journal at all ("No journal files were found"), and then those lines were lost. Each line
/// still goes to the original stdout (journald under systemd) unchanged.
pub fn capture_stdio() -> std::io::Result<()> {
    use std::io::{BufRead, Write as _};
    use std::os::fd::{AsRawFd, FromRawFd};
    extern "C" {
        fn dup(fd: i32) -> i32;
        fn dup2(old: i32, new: i32) -> i32;
    }
    let (reader, writer) = std::io::pipe()?;
    let _ = std::io::stdout().flush();
    // SAFETY: plain fd duplication on fds this process owns; failures are checked.
    let orig = unsafe { dup(1) };
    if orig < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let w = writer.as_raw_fd();
    if unsafe { dup2(w, 1) } < 0 || unsafe { dup2(w, 2) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    drop(writer);
    CAPTURED.store(true, std::sync::atomic::Ordering::SeqCst);
    // SAFETY: `orig` is a fresh fd from dup() owned only by this thread from here on.
    let mut out = unsafe { std::fs::File::from_raw_fd(orig) };
    std::thread::Builder::new().name("hk-log".into()).spawn(move || {
        for line in std::io::BufReader::new(reader).lines() {
            let Ok(line) = line else { break };
            let _ = writeln!(out, "{line}");
            // The journal priority prefix (`<6>`) is for journald only.
            let text = match line.strip_prefix('<') {
                Some(r) if r.len() > 2 && r.as_bytes()[1] == b'>' && r.as_bytes()[0].is_ascii_digit() => &r[2..],
                _ => line.as_str(),
            };
            write_line(text);
        }
    })?;
    Ok(())
}

/// Append one line (best effort; logging never fails the caller).
pub fn write_line(line: &str) {
    let g = SINK.lock().unwrap_or_else(|e| e.into_inner());
    let Some(s) = g.as_ref() else { return };
    let len = std::fs::metadata(&s.path).map(|m| m.len()).unwrap_or(0);
    if len + line.len() as u64 + 1 > s.max && len > 0 {
        rotate(&s.path, s.keep);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&s.path) {
        let _ = writeln!(f, "{} {line}", chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ"));
    }
}

/// The last `n` lines (newest last) across the current file and its rotations, optionally only
/// lines containing `grep`.
pub fn tail(home: &Path, n: usize, grep: Option<&str>) -> Vec<String> {
    let p = path_in(home);
    let mut out: Vec<String> = vec![];
    for i in 0..KEEP {
        let f = if i == 0 { p.clone() } else { PathBuf::from(format!("{}.{i}", p.display())) };
        let Ok(text) = std::fs::read_to_string(&f) else { continue };
        let mut lines: Vec<String> = text.lines().filter(|l| grep.map(|g| l.contains(g)).unwrap_or(true)).map(String::from).collect();
        lines.append(&mut out);
        out = lines;
        if out.len() >= n {
            break;
        }
    }
    let skip = out.len().saturating_sub(n);
    out.split_off(skip)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotates_by_size_and_tails_across_files() {
        let d = tempfile::tempdir().unwrap();
        let p = path_in(d.path());
        std::fs::create_dir_all(dir_in(d.path())).unwrap();
        // Drive the sink directly (the global one may be in use by other tests).
        let s = Sink { path: p.clone(), max: 200, keep: 3 };
        for i in 0..40 {
            let line = format!("line {i:02} ........................");
            let len = std::fs::metadata(&s.path).map(|m| m.len()).unwrap_or(0);
            if len + line.len() as u64 + 1 > s.max && len > 0 {
                rotate(&s.path, s.keep);
            }
            let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&s.path).unwrap();
            writeln!(f, "{line}").unwrap();
        }
        assert!(std::fs::metadata(&p).unwrap().len() <= 200);
        assert!(PathBuf::from(format!("{}.2", p.display())).exists());
        assert!(!PathBuf::from(format!("{}.3", p.display())).exists(), "keeps 3 files in all");
        let t = tail(d.path(), 5, None);
        assert_eq!(t.len(), 5);
        assert!(t.last().unwrap().starts_with("line 39"));
        assert!(tail(d.path(), 100, Some("line 3")).iter().all(|l| l.contains("line 3")));
    }
}
