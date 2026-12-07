//! The worker's tools, run inside its jail (docs/own-loop.md).
//!
//! `hk exec-server` runs as the jail's long-lived process for one run. The daemon sends one
//! JSON request per line on stdin and reads one reply per line on stdout. Running the file tools
//! here (not in the daemon) makes the jail's mounts the policy: hidden paths are empty tmpfs, the
//! read-only binds refuse writes, and `~/.claude` is not visible at all. The daemon does the
//! guards (role list, re-read refusal, loop stops, budgets); this side only executes.
//!
//! Requests: `{"id", "op": "bash"|"read"|"write"|"edit"|"glob"|"grep"|"sha", ...}`.
//! Replies: `{"id", "ok": bool, "text": "...", "sha"?: "...", "exit"?: n}`.

use serde_json::{json, Value};
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Bash output kept in the context (the same 30,000 characters as mcp::WORKER_ENV_EXTRA's
/// BASH_MAX_OUTPUT_LENGTH); the rest spills to a file under SPILL_DIR.
pub const BASH_CAP: usize = 30_000;
/// Read: lines per call when no limit is given, characters per line, characters per reply.
pub const READ_LINES: usize = 2000;
pub const READ_LINE_CHARS: usize = 2000;
pub const READ_CAP: usize = 60_000;
/// Glob/Grep: entries per reply.
pub const LIST_CAP: usize = 1000;
pub const GREP_DEFAULT: usize = 1000;
pub const GREP_MAX: usize = 20_000;
/// Where full outputs go when the reply is cut (the jail's own /tmp, kept for the run).
pub const SPILL_DIR: &str = "/tmp/hk-out";

pub fn sha_hex(b: &[u8]) -> String {
    crate::store::sha256_hex(b)
}

/// Keep the head and tail of a long text, with a note naming the file that holds all of it.
pub fn cap_text(text: &str, cap: usize, spill: Option<&Path>) -> String {
    if text.chars().count() <= cap {
        return text.to_string();
    }
    let head: String = text.chars().take(cap * 3 / 8).collect();
    let tail_n = cap * 5 / 8;
    let total = text.chars().count();
    let tail: String = text.chars().skip(total - tail_n).collect();
    let note = match spill {
        Some(p) => format!("\n[... {} characters cut; the full output is in {} ...]\n", total - head.chars().count() - tail_n, p.display()),
        None => format!("\n[... {} characters cut ...]\n", total - head.chars().count() - tail_n),
    };
    format!("{head}{note}{tail}")
}

fn spill(n: u64, text: &str) -> Option<PathBuf> {
    let d = Path::new(SPILL_DIR);
    std::fs::create_dir_all(d).ok()?;
    let p = d.join(format!("out-{n}.txt"));
    std::fs::write(&p, text).ok()?;
    Some(p)
}

fn abs(cwd: &Path, p: &str) -> PathBuf {
    let p = Path::new(p);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        cwd.join(p)
    }
}

/// Kill every process in the jail's pid namespace except this server and the namespace's init
/// (background jobs never outlive the call that started them).
fn reap_strays() -> usize {
    let me = std::process::id() as i32;
    let mut n = 0;
    if let Ok(rd) = std::fs::read_dir("/proc") {
        for e in rd.flatten() {
            let Ok(pid) = e.file_name().to_string_lossy().parse::<i32>() else { continue };
            if pid <= 1 || pid == me {
                continue;
            }
            // Only our own descendants' namespace: in a jail with --unshare-pid that is everything.
            unsafe {
                if libc::kill(pid, libc::SIGKILL) == 0 {
                    n += 1;
                }
            }
        }
    }
    n
}

/// Bash output held in RAM; past it the output streams to the spill file.
pub const BASH_MEM_CAP: usize = 2 << 20;
/// The spill file's cap; output past it is still read (so the command never blocks) and dropped.
pub const BASH_SPILL_CAP: u64 = 16 << 20;
/// The end of an output past BASH_MEM_CAP, kept in RAM for the reply's tail.
const BASH_TAIL_KEEP: usize = 64 << 10;

/// A command's output, bounded in RAM: all of it up to BASH_MEM_CAP; past that the first
/// BASH_MEM_CAP bytes and a rolling tail, with the stream (up to BASH_SPILL_CAP) on disk.
struct Collected {
    head: Vec<u8>,
    tail: Vec<u8>,
    total: u64,
    spilled: Option<PathBuf>,
    spill_bytes: u64,
}

fn collect_output(mut out: impl Read, n: u64) -> Collected {
    let mut c = Collected { head: Vec::new(), tail: Vec::new(), total: 0, spilled: None, spill_bytes: 0 };
    let mut file: Option<std::fs::File> = None;
    let mut overflow = false;
    let mut chunk = vec![0u8; 64 << 10];
    loop {
        let k = match out.read(&mut chunk) {
            Ok(0) => break,
            Ok(k) => k,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        let b = &chunk[..k];
        c.total += k as u64;
        if !overflow && c.head.len() + k <= BASH_MEM_CAP {
            c.head.extend_from_slice(b);
            continue;
        }
        if !overflow {
            overflow = true;
            c.tail.extend_from_slice(&c.head[c.head.len().saturating_sub(BASH_TAIL_KEEP)..]);
            // Everything so far goes to the spill file first; the rest of the stream follows.
            let d = Path::new(SPILL_DIR);
            let p = d.join(format!("out-{n}.txt"));
            if let Ok(mut f) = std::fs::create_dir_all(d).and_then(|_| std::fs::File::create(&p)) {
                if f.write_all(&c.head).is_ok() {
                    c.spilled = Some(p);
                    c.spill_bytes = c.head.len() as u64;
                    file = Some(f);
                }
            }
        }
        if let Some(f) = file.as_mut() {
            let w = (BASH_SPILL_CAP.saturating_sub(c.spill_bytes) as usize).min(k);
            if w > 0 && f.write_all(&b[..w]).is_ok() {
                c.spill_bytes += w as u64;
            }
        }
        c.tail.extend_from_slice(b);
        if c.tail.len() > 2 * BASH_TAIL_KEEP {
            c.tail.drain(..c.tail.len() - BASH_TAIL_KEEP);
        }
    }
    if let Some(f) = file.as_mut() {
        if c.total > c.spill_bytes {
            let _ = f.write_all(format!("\n[... output cut here: {} more bytes were dropped ...]\n", c.total - c.spill_bytes).as_bytes());
        }
    }
    c
}

impl Collected {
    /// The reply text: the whole output, or its head and tail capped at BASH_CAP characters with
    /// a note naming the spill file.
    fn body(&self, n: u64) -> String {
        if self.total <= self.head.len() as u64 {
            let text = String::from_utf8_lossy(&self.head).into_owned();
            let sp = if text.chars().count() > BASH_CAP { spill(n, &text) } else { None };
            return cap_text(&text, BASH_CAP, sp.as_deref());
        }
        let head: String = String::from_utf8_lossy(&self.head).chars().take(BASH_CAP * 3 / 8).collect();
        let t = String::from_utf8_lossy(&self.tail);
        let tn = t.chars().count();
        let tail: String = t.chars().skip(tn.saturating_sub(BASH_CAP * 5 / 8)).collect();
        let note = match &self.spilled {
            Some(p) if self.total > self.spill_bytes => format!("\n[... {} bytes of output in all, characters cut; the first {} MB are in {}, the rest was dropped ...]\n", self.total, BASH_SPILL_CAP >> 20, p.display()),
            Some(p) => format!("\n[... {} bytes of output in all, characters cut; the full output is in {} ...]\n", self.total, p.display()),
            None => format!("\n[... {} bytes of output in all, characters cut ...]\n", self.total),
        };
        format!("{head}{note}{tail}")
    }
}

/// sha256 of a file, streamed (no whole-file buffer).
pub fn file_sha(p: &Path) -> std::io::Result<String> {
    use sha2::{Digest, Sha256};
    let mut f = std::fs::File::open(p)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 64 << 10];
    loop {
        let k = match f.read(&mut buf) {
            Ok(k) => k,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if k == 0 {
            break;
        }
        h.update(&buf[..k]);
    }
    Ok(hex::encode(h.finalize()))
}

pub fn bash(cwd: &Path, cmd: &str, timeout: Duration, n: u64, in_jail: bool) -> Value {
    let started = Instant::now();
    let mut child = match Command::new("bash")
        .arg("-c")
        .arg(format!("exec 2>&1\n{cmd}"))
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
    {
        Ok(c) => c,
        Err(e) => return json!({"ok": false, "text": format!("could not start bash: {e}")}),
    };
    let out = child.stdout.take().unwrap();
    let pid = child.id() as i32;
    let reader = std::thread::spawn(move || collect_output(out, n));
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if started.elapsed() >= timeout => {
                timed_out = true;
                unsafe {
                    libc::kill(-pid, libc::SIGKILL);
                }
                break child.wait().ok();
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(_) => break None,
        }
    };
    // The command's process group, then anything it left in the jail.
    unsafe {
        libc::kill(-pid, libc::SIGKILL);
    }
    let strays = if in_jail { reap_strays() } else { 0 };
    let collected = reader.join().unwrap_or_else(|_| Collected { head: Vec::new(), tail: Vec::new(), total: 0, spilled: None, spill_bytes: 0 });
    let exit = status.and_then(|s| s.code()).unwrap_or(-1);
    let mut body = collected.body(n);
    if timed_out {
        body.push_str(&format!("\n[killed: the command ran past its {} s timeout]", timeout.as_secs()));
    }
    if strays > 0 {
        body.push_str(&format!("\n[{strays} background process(es) stopped: commands can't leave processes running]"));
    }
    if exit != 0 && !timed_out {
        body.push_str(&format!("\n[exit code {exit}]"));
    }
    json!({"ok": exit == 0 && !timed_out, "text": body, "exit": exit})
}

pub fn read(cwd: &Path, path: &str, offset: Option<usize>, limit: Option<usize>) -> Value {
    use sha2::{Digest, Sha256};
    let p = abs(cwd, path);
    if p.is_dir() {
        return json!({"ok": false, "text": format!("{} is a directory; use Glob or Bash ls", p.display())});
    }
    let cant = |e: std::io::Error| json!({"ok": false, "text": format!("cannot read {}: {e}", p.display())});
    let len = match std::fs::metadata(&p) {
        Ok(m) => m.len(),
        Err(e) => return cant(e),
    };
    let lower = p.to_string_lossy().to_lowercase();
    if [".png", ".jpg", ".jpeg", ".gif", ".webp", ".pdf"].iter().any(|e| lower.ends_with(e)) {
        let sha = file_sha(&p).unwrap_or_default();
        return json!({"ok": false, "text": "images and PDFs can't be read here; describe or convert them with Bash (python) instead", "sha": sha});
    }
    let mut f = match std::fs::File::open(&p) {
        Ok(f) => f,
        Err(e) => return cant(e),
    };
    // Sniff the first 8 KB for binary before reading on.
    let mut sniff = vec![0u8; 8000];
    let mut got = 0;
    while got < sniff.len() {
        match f.read(&mut sniff[got..]) {
            Ok(0) => break,
            Ok(k) => got += k,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return cant(e),
        }
    }
    sniff.truncate(got);
    if sniff.contains(&0) {
        let sha = file_sha(&p).unwrap_or_default();
        return json!({"ok": false, "text": format!("{} looks binary ({len} bytes); inspect it with Bash (python)", p.display()), "sha": sha});
    }
    // One streamed pass: the sha and the line count cover the whole file (Write and Edit check
    // the sha); only the requested lines are kept, each capped, the reply capped at READ_CAP.
    let start = offset.unwrap_or(1).max(1);
    let lim = limit.unwrap_or(READ_LINES).max(1);
    let line_bytes = READ_LINE_CHARS * 4;
    let mut h = Sha256::new();
    let mut rd = std::io::BufReader::with_capacity(64 << 10, std::io::Cursor::new(sniff).chain(f));
    let mut out = String::new();
    let mut shown = 0usize;
    let mut cut = false;
    // Lines seen so far; the current line's kept bytes, whether bytes were dropped, its length.
    let mut total = 0usize;
    let mut cur: Vec<u8> = Vec::new();
    let mut cur_dropped = false;
    let mut cur_len = 0usize;
    let emit = |idx: usize, bytes: &[u8], dropped: bool, out: &mut String, shown: &mut usize, cut: &mut bool| {
        if idx + 1 < start || *shown >= lim || *cut {
            return;
        }
        let line = String::from_utf8_lossy(bytes);
        let l: String = if dropped || line.chars().count() > READ_LINE_CHARS { line.chars().take(READ_LINE_CHARS).collect::<String>() + " [line cut]" } else { line.into_owned() };
        out.push_str(&format!("{:>6}\t{l}\n", idx + 1));
        *shown += 1;
        if out.len() > READ_CAP {
            out.push_str(&format!("[... cut at {READ_CAP} characters: read on with offset={} ...]\n", idx + 2));
            *cut = true;
        }
    };
    loop {
        let buf = match rd.fill_buf() {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return cant(e),
        };
        if buf.is_empty() {
            break;
        }
        h.update(buf);
        let k = buf.len();
        let mut rest = buf;
        while !rest.is_empty() {
            let (piece, nl) = match rest.iter().position(|b| *b == b'\n') {
                Some(i) => (&rest[..i], true),
                None => (rest, false),
            };
            cur_len += piece.len();
            if total + 1 >= start && shown < lim && !cut {
                let room = line_bytes.saturating_sub(cur.len());
                cur.extend_from_slice(&piece[..room.min(piece.len())]);
                cur_dropped |= piece.len() > room;
            }
            rest = &rest[piece.len() + nl as usize..];
            if nl {
                let l: &[u8] = if !cur_dropped && cur.last() == Some(&b'\r') { &cur[..cur.len() - 1] } else { &cur };
                emit(total, l, cur_dropped, &mut out, &mut shown, &mut cut);
                total += 1;
                cur.clear();
                cur_dropped = false;
                cur_len = 0;
            }
        }
        rd.consume(k);
    }
    if cur_len > 0 {
        emit(total, &cur, cur_dropped, &mut out, &mut shown, &mut cut);
        total += 1;
    }
    let sha = hex::encode(h.finalize());
    if total == 0 {
        out = "(empty file)\n".into();
    } else if !cut && start - 1 + shown < total {
        out.push_str(&format!("[{} more lines: read on with offset={}]\n", total - (start - 1 + shown), start + shown));
    }
    json!({"ok": true, "text": out, "sha": sha})
}

pub fn write(cwd: &Path, path: &str, content: &str) -> Value {
    let p = abs(cwd, path);
    if let Some(d) = p.parent() {
        if let Err(e) = std::fs::create_dir_all(d) {
            return json!({"ok": false, "text": format!("cannot create {}: {e}", d.display())});
        }
    }
    match std::fs::write(&p, content) {
        Ok(()) => json!({"ok": true, "text": format!("wrote {} ({} bytes)", p.display(), content.len()), "sha": sha_hex(content.as_bytes())}),
        Err(e) => json!({"ok": false, "text": format!("cannot write {}: {e}", p.display())}),
    }
}

/// Exact-string replace. `expect_sha`: the file must still be what the worker last read.
pub fn edit(cwd: &Path, path: &str, old: &str, new: &str, all: bool, expect_sha: Option<&str>) -> Value {
    let p = abs(cwd, path);
    let Ok(bytes) = std::fs::read(&p) else {
        return json!({"ok": false, "text": format!("cannot read {}; to create a file use Write", p.display())});
    };
    let sha = sha_hex(&bytes);
    if let Some(e) = expect_sha {
        if e != sha {
            return json!({"ok": false, "text": format!("{} changed since you last read it; Read it again before editing", p.display()), "sha": sha});
        }
    }
    let text = String::from_utf8_lossy(&bytes).into_owned();
    if old.is_empty() || old == new {
        return json!({"ok": false, "text": "old_string must be non-empty and differ from new_string"});
    }
    let count = text.matches(old).count();
    if count == 0 {
        return json!({"ok": false, "text": "old_string not found in the file (it must match exactly, whitespace included)"});
    }
    if count > 1 && !all {
        return json!({"ok": false, "text": format!("old_string occurs {count} times; add context to make it unique or set replace_all")});
    }
    let out = if all { text.replace(old, new) } else { text.replacen(old, new, 1) };
    match std::fs::write(&p, &out) {
        Ok(()) => json!({"ok": true, "text": format!("edited {} ({} replacement{})", p.display(), if all { count } else { 1 }, if all && count != 1 { "s" } else { "" }), "sha": sha_hex(out.as_bytes())}),
        Err(e) => json!({"ok": false, "text": format!("cannot write {}: {e}", p.display())}),
    }
}

/// Glob pattern -> regex over a path relative to the search root (`**` crosses directories).
pub fn glob_regex(pat: &str) -> regex::Regex {
    let mut r = String::from("^");
    let mut chars = pat.chars().peekable();
    let mut braces = 0usize;
    while let Some(c) = chars.next() {
        match c {
            '*' if chars.peek() == Some(&'*') => {
                chars.next();
                if chars.peek() == Some(&'/') {
                    chars.next();
                    r.push_str("(?:.*/)?");
                } else {
                    r.push_str(".*");
                }
            }
            '*' => r.push_str("[^/]*"),
            '?' => r.push_str("[^/]"),
            '{' => {
                braces += 1;
                r.push_str("(?:");
            }
            '}' if braces > 0 => {
                braces -= 1;
                r.push(')');
            }
            ',' if braces > 0 => r.push('|'),
            // A character class, as in shells and ripgrep: [0-4], [!x] / [^x].
            '[' => {
                let mut class = String::new();
                let mut closed = false;
                while let Some(&d) = chars.peek() {
                    chars.next();
                    if d == ']' && !class.is_empty() {
                        closed = true;
                        break;
                    }
                    class.push(d);
                }
                if closed {
                    let (neg, body) = match class.strip_prefix('!').or_else(|| class.strip_prefix('^')) {
                        Some(b) => (true, b.to_string()),
                        None => (false, class),
                    };
                    let body: String = body.chars().map(|ch| if ch == '\\' || ch == '[' || ch == ']' { format!("\\{ch}") } else { ch.to_string() }).collect();
                    r.push_str(&format!("[{}{}]", if neg { "^" } else { "" }, body));
                } else {
                    r.push_str(&regex::escape(&format!("[{class}")));
                }
            }
            c => r.push_str(&regex::escape(&c.to_string())),
        }
    }
    r.push('$');
    regex::Regex::new(&r).unwrap_or_else(|_| regex::Regex::new("^$").unwrap())
}

fn walk(root: &Path, out: &mut Vec<PathBuf>, budget: &mut usize) {
    let Ok(rd) = std::fs::read_dir(root) else { return };
    let mut es: Vec<_> = rd.flatten().collect();
    es.sort_by_key(|e| e.file_name());
    for e in es {
        if *budget == 0 {
            return;
        }
        *budget -= 1;
        let name = e.file_name();
        let n = name.to_string_lossy();
        if n == ".git" || n == "__pycache__" || n == "node_modules" || n == ".venv" {
            continue;
        }
        let p = e.path();
        match e.file_type() {
            Ok(t) if t.is_dir() => walk(&p, out, budget),
            Ok(t) if t.is_file() => out.push(p),
            _ => {}
        }
    }
}

pub fn glob(cwd: &Path, pattern: &str, path: Option<&str>) -> Value {
    let root = path.map(|p| abs(cwd, p)).unwrap_or_else(|| cwd.to_path_buf());
    let re = glob_regex(pattern.trim_start_matches("./"));
    let mut files = Vec::new();
    let mut budget = 200_000;
    walk(&root, &mut files, &mut budget);
    let mut hits: Vec<(std::time::SystemTime, PathBuf)> = files
        .into_iter()
        .filter(|f| f.strip_prefix(&root).map(|r| re.is_match(&r.to_string_lossy())).unwrap_or(false))
        .map(|f| (std::fs::metadata(&f).and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH), f))
        .collect();
    hits.sort_by(|a, b| b.0.cmp(&a.0));
    let n = hits.len();
    let mut text: String = hits.iter().take(LIST_CAP).map(|(_, p)| format!("{}\n", p.display())).collect();
    if n > LIST_CAP {
        text.push_str(&format!("[{} more; narrow the pattern]\n", n - LIST_CAP));
    }
    if n == 0 {
        text = "no files match\n".into();
    }
    json!({"ok": true, "text": text})
}

pub fn grep(cwd: &Path, a: &Value) -> Value {
    let pat = a.get("pattern").and_then(Value::as_str).unwrap_or("");
    let ci = a.get("-i").and_then(Value::as_bool).unwrap_or(false);
    let multiline = a.get("multiline").and_then(Value::as_bool).unwrap_or(false);
    let re = match regex::RegexBuilder::new(pat).case_insensitive(ci).multi_line(multiline).dot_matches_new_line(multiline).build() {
        Ok(r) => r,
        Err(e) => return json!({"ok": false, "text": format!("bad regex: {e}")}),
    };
    let root = a.get("path").and_then(Value::as_str).map(|p| abs(cwd, p)).unwrap_or_else(|| cwd.to_path_buf());
    let filt = a.get("glob").and_then(Value::as_str).map(glob_regex);
    let mode = a.get("output_mode").and_then(Value::as_str).unwrap_or("files_with_matches");
    // Like Claude Code's Grep: a bulk search returns everything it found (the harness saves a
    // large result to a file the model can Read); paging is there for the very large ones.
    let head = a.get("head_limit").and_then(Value::as_u64).map(|n| n as usize).unwrap_or(GREP_DEFAULT).min(GREP_MAX);
    let ctx_n = a.get("-C").or_else(|| a.get("context")).and_then(Value::as_u64).unwrap_or(0) as usize;
    let before = a.get("-B").and_then(Value::as_u64).map(|n| n as usize).unwrap_or(ctx_n);
    let after = a.get("-A").and_then(Value::as_u64).map(|n| n as usize).unwrap_or(ctx_n);
    let skip = a.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
    // ripgrep-style file types (the common ones).
    let exts: Option<Vec<&str>> = a.get("type").and_then(Value::as_str).map(|t| match t {
        "py" | "python" => vec!["py", "pyi"],
        "js" => vec!["js", "mjs", "cjs", "jsx"],
        "ts" => vec!["ts", "tsx"],
        "rust" | "rs" => vec!["rs"],
        "md" | "markdown" => vec!["md", "markdown"],
        "yaml" | "yml" => vec!["yaml", "yml"],
        "cpp" | "c++" => vec!["cpp", "cc", "cxx", "hpp", "h"],
        "sh" | "bash" => vec!["sh", "bash"],
        other => vec![other],
    });
    let mut files = Vec::new();
    if root.is_file() {
        files.push(root.clone());
    } else {
        let mut budget = 200_000;
        walk(&root, &mut files, &mut budget);
    }
    let mut out: Vec<String> = Vec::new();
    let mut total = 0usize;
    for f in files {
        if let Some(g) = &filt {
            let name = f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let rel = f.strip_prefix(&root).map(|r| r.to_string_lossy().into_owned()).unwrap_or_default();
            if !g.is_match(&name) && !g.is_match(&rel) {
                continue;
            }
        }
        if let Some(ex) = &exts {
            let e = f.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
            if !ex.contains(&e.as_str()) {
                continue;
            }
        }
        let Ok(bytes) = std::fs::read(&f) else { continue };
        if bytes.len() > 20_000_000 || bytes.iter().take(8000).any(|b| *b == 0) {
            continue;
        }
        let text = String::from_utf8_lossy(&bytes);
        let lines: Vec<&str> = text.lines().collect();
        let hits: Vec<usize> = if multiline {
            // Matches may span lines: report the line each match starts on.
            let mut starts: Vec<usize> = re.find_iter(&text).map(|m| text[..m.start()].matches('\n').count()).collect();
            starts.dedup();
            starts
        } else {
            lines.iter().enumerate().filter(|(_, l)| re.is_match(l)).map(|(i, _)| i).collect()
        };
        if hits.is_empty() {
            continue;
        }
        total += hits.len();
        match mode {
            "count" => out.push(format!("{}:{}", f.display(), hits.len())),
            "content" => {
                let mut last: Option<usize> = None;
                for &h in &hits {
                    let lo = h.saturating_sub(before);
                    let hi = (h + after).min(lines.len().saturating_sub(1));
                    for i in lo..=hi {
                        if last.map(|l| i <= l).unwrap_or(false) {
                            continue;
                        }
                        let l: String = lines[i].chars().take(500).collect();
                        out.push(format!("{}:{}{}{l}", f.display(), i + 1, if i == h { ":" } else { "-" }));
                        last = Some(i);
                    }
                }
            }
            _ => out.push(f.display().to_string()),
        }
        if out.len() >= head + skip {
            break;
        }
    }
    let mut out: Vec<String> = out.into_iter().skip(skip).collect();
    let more = out.len() > head;
    out.truncate(head);
    let mut text = out.join("\n");
    if text.is_empty() {
        text = "no matches".into();
    } else if more || out.len() == head {
        text.push_str(&format!("\n[showing {head} from offset {skip}; narrow the search, or page on with offset={}]", skip + head));
    }
    // Not capped here: the harness saves a large result to a file and returns a preview.
    json!({"ok": true, "text": text, "matches": total})
}

/// One request (pure dispatch; `in_jail` turns on the stray-process reaper).
pub fn handle(cwd: &Path, req: &Value, in_jail: bool) -> Value {
    let s = |k: &str| req.get(k).and_then(Value::as_str);
    let n = req.get("id").and_then(Value::as_u64).unwrap_or(0);
    let mut r = match s("op").unwrap_or("") {
        "bash" => {
            let ms = req.get("timeout_ms").and_then(Value::as_u64).unwrap_or(120_000);
            bash(cwd, s("command").unwrap_or(""), Duration::from_millis(ms), n, in_jail)
        }
        "read" => read(cwd, s("path").unwrap_or(""), req.get("offset").and_then(Value::as_u64).map(|v| v as usize), req.get("limit").and_then(Value::as_u64).map(|v| v as usize)),
        "write" => write(cwd, s("path").unwrap_or(""), s("content").unwrap_or("")),
        "edit" => edit(cwd, s("path").unwrap_or(""), s("old").unwrap_or(""), s("new").unwrap_or(""), req.get("all").and_then(Value::as_bool).unwrap_or(false), s("expect_sha")),
        "glob" => glob(cwd, s("pattern").unwrap_or("*"), s("path")),
        "grep" => grep(cwd, req),
        "sha" => match file_sha(&abs(cwd, s("path").unwrap_or(""))) {
            Ok(sha) => json!({"ok": true, "text": "", "sha": sha}),
            Err(e) => json!({"ok": false, "text": e.to_string()}),
        },
        "ping" => json!({"ok": true, "text": "pong"}),
        other => json!({"ok": false, "text": format!("unknown op {other}")}),
    };
    r["id"] = json!(n);
    r
}

/// `hk exec-server`: the loop inside the jail.
pub fn serve_stdio() -> anyhow::Result<()> {
    let cwd = std::env::current_dir()?;
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => json!({"op": "bad", "error": e.to_string()}),
        };
        // HK_EXEC_NO_JAIL: a remote benchmark runner (Colab), where reaping "strays" would kill the
        // notebook kernel. Workers can't set it: the harness starts this server with env_clear.
        let r = handle(&cwd, &req, std::env::var_os("HK_EXEC_NO_JAIL").is_none());
        writeln!(stdout, "{}", serde_json::to_string(&r)?)?;
        stdout.flush()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {

    #[test]
    fn grep_has_context_types_offset_and_multiline() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.py"), "x = 1\ndef f():\n    return 2\nend\n").unwrap();
        std::fs::write(d.path().join("b.txt"), "def f():\n").unwrap();
        let g = |a: Value| grep(d.path(), &a)["text"].as_str().unwrap().to_string();
        let t = g(json!({"pattern": "def", "type": "py", "output_mode": "content", "-A": 1}));
        assert!(t.contains("a.py:2:def") && t.contains("a.py:3-") && !t.contains("b.txt") && !t.contains("a.py:1"), "{t}");
        let t = g(json!({"pattern": "def", "output_mode": "content", "-B": 1, "type": "py"}));
        assert!(t.contains("a.py:1-x = 1"), "{t}");
        let t = g(json!({"pattern": "f\\(\\):\\s+return", "multiline": true, "output_mode": "content"}));
        assert!(t.contains("a.py:2:"), "{t}");
        let all = g(json!({"pattern": "def", "output_mode": "files_with_matches"}));
        let rest = g(json!({"pattern": "def", "output_mode": "files_with_matches", "offset": 1}));
        assert_eq!(all.lines().filter(|l| !l.starts_with('[')).count(), 2);
        assert_eq!(rest.lines().filter(|l| !l.starts_with('[')).count(), 1);
    }

    #[test]
    fn globs_support_classes_braces_and_literal_commas() {
        let m = |p: &str, t: &str| glob_regex(p).is_match(t);
        assert!(m("run_0[0-4]*/config.json", "run_031/config.json"));
        assert!(!m("run_0[0-4]*/config.json", "run_051/config.json"));
        assert!(m("run_[!0]*", "run_7") && !m("run_[!0]*", "run_0"));
        assert!(m("*.{py,txt}", "a.py") && m("*.{py,txt}", "a.txt") && !m("*.{py,txt}", "a.md"));
        assert!(m("a,b.txt", "a,b.txt") && !m("a,b.txt", "a"));
        assert!(m("**/metrics.log", "runs/run_000/metrics.log"));
        assert!(m("x[", "x["), "an unclosed bracket is literal");
    }
    use super::*;

    #[test]
    fn read_numbers_lines_pages_and_reports_the_sha() {
        let d = tempfile::tempdir().unwrap();
        let body: String = (1..=10).map(|i| format!("line {i}\n")).collect();
        std::fs::write(d.path().join("a.txt"), &body).unwrap();
        let r = read(d.path(), "a.txt", Some(3), Some(2));
        assert_eq!(r["ok"], true);
        let t = r["text"].as_str().unwrap();
        assert!(t.contains("     3\tline 3\n     4\tline 4\n"), "{t}");
        assert!(t.contains("6 more lines: read on with offset=5"), "{t}");
        assert_eq!(r["sha"], sha_hex(body.as_bytes()));
        assert_eq!(read(d.path(), ".", None, None)["ok"], false);
        assert_eq!(read(d.path(), "missing", None, None)["ok"], false);
        std::fs::write(d.path().join("p.png"), b"\x89PNG").unwrap();
        assert!(read(d.path(), "p.png", None, None)["text"].as_str().unwrap().contains("images"));
    }

    #[test]
    fn edit_needs_a_unique_match_and_an_unchanged_file() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("f.py");
        std::fs::write(&p, "a = 1\nb = 1\n").unwrap();
        let sha = sha_hex(b"a = 1\nb = 1\n");
        assert!(edit(d.path(), "f.py", "= 1", "= 2", false, Some(&sha))["text"].as_str().unwrap().contains("2 times"));
        assert!(edit(d.path(), "f.py", "zzz", "y", false, Some(&sha))["text"].as_str().unwrap().contains("not found"));
        assert_eq!(edit(d.path(), "f.py", "a = 1", "a = 3", false, Some("stale"))["ok"], false);
        let r = edit(d.path(), "f.py", "a = 1", "a = 3", false, Some(&sha));
        assert_eq!(r["ok"], true);
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "a = 3\nb = 1\n");
        assert_eq!(edit(d.path(), "f.py", "= ", "== ", true, None)["ok"], true);
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "a == 3\nb == 1\n");
        assert_eq!(write(d.path(), "new/dir/x.txt", "hi")["ok"], true);
    }

    #[test]
    fn bash_caps_output_reports_exit_codes_and_times_out() {
        let d = tempfile::tempdir().unwrap();
        let r = bash(d.path(), "echo hi; echo err >&2; exit 3", Duration::from_secs(5), 1, false);
        assert_eq!(r["ok"], false);
        let t = r["text"].as_str().unwrap();
        assert!(t.contains("hi") && t.contains("err") && t.contains("exit code 3"), "{t}");
        let r = bash(d.path(), "python3 -c 'print(\"x\"*80000)'", Duration::from_secs(10), 2, false);
        let t = r["text"].as_str().unwrap();
        assert!(t.chars().count() < BASH_CAP + 200 && t.contains("characters cut"), "{}", t.len());
        let t0 = Instant::now();
        let r = bash(d.path(), "sleep 30", Duration::from_millis(300), 3, false);
        assert!(t0.elapsed() < Duration::from_secs(5));
        assert!(r["text"].as_str().unwrap().contains("timeout"));
        assert_eq!(bash(d.path(), "pwd", Duration::from_secs(5), 4, false)["text"].as_str().unwrap().trim(), d.path().canonicalize().unwrap().display().to_string());
    }

    #[test]
    fn glob_and_grep_find_files_and_lines() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("src/sub")).unwrap();
        std::fs::write(d.path().join("src/a.py"), "import os\nx = 1\n").unwrap();
        std::fs::write(d.path().join("src/sub/b.py"), "def f():\n    return os.getcwd()\n").unwrap();
        std::fs::write(d.path().join("notes.md"), "os is a module\n").unwrap();
        let g = glob(d.path(), "**/*.py", None);
        let t = g["text"].as_str().unwrap();
        assert!(t.contains("a.py") && t.contains("b.py") && !t.contains("notes.md"), "{t}");
        assert!(glob(d.path(), "src/*.py", None)["text"].as_str().unwrap().contains("a.py"));
        assert!(!glob(d.path(), "src/*.py", None)["text"].as_str().unwrap().contains("b.py"));
        let r = grep(d.path(), &json!({"pattern": "os\\.", "output_mode": "content", "glob": "*.py"}));
        let t = r["text"].as_str().unwrap();
        assert!(t.contains("b.py:2:") && !t.contains("notes.md"), "{t}");
        let r = grep(d.path(), &json!({"pattern": "^OS", "-i": true}));
        assert!(r["text"].as_str().unwrap().contains("notes.md"));
        assert_eq!(grep(d.path(), &json!({"pattern": "("}))["ok"], false);
    }

    #[test]
    fn handle_routes_ops_and_keeps_the_id() {
        let d = tempfile::tempdir().unwrap();
        let r = handle(d.path(), &json!({"id": 7, "op": "write", "path": "x", "content": "y"}), false);
        assert_eq!((r["id"].as_u64(), r["ok"].as_bool()), (Some(7), Some(true)));
        assert_eq!(handle(d.path(), &json!({"id": 8, "op": "sha", "path": "x"}), false)["sha"], sha_hex(b"y"));
        assert_eq!(handle(d.path(), &json!({"id": 9, "op": "nope"}), false)["ok"], false);
    }

    #[test]
    fn bash_output_stays_bounded_in_ram_and_on_disk() {
        let d = tempfile::tempdir().unwrap();
        let n = 9_000_000 + std::process::id() as u64;
        // 50 MB of output, then a last line the reply's tail must keep.
        let r = bash(d.path(), "head -c 52428800 /dev/zero | tr '\\0' 'a'; echo; echo THE-END", Duration::from_secs(60), n, false);
        let t = r["text"].as_str().unwrap();
        assert!(t.len() < BASH_CAP * 4 + 500, "reply {} bytes", t.len());
        assert!(t.contains("52428809 bytes of output") && t.contains("the rest was dropped") && t.trim_end().ends_with("THE-END"), "{}", &t[t.len().saturating_sub(400)..]);
        let sp = Path::new(SPILL_DIR).join(format!("out-{n}.txt"));
        let size = std::fs::metadata(&sp).unwrap().len();
        let _ = std::fs::remove_file(&sp);
        assert!(size >= BASH_SPILL_CAP && size < BASH_SPILL_CAP + 200, "spill file {size} bytes");
        // Output between the reply cap and the RAM cap is kept whole on disk, as before.
        let r = bash(d.path(), "head -c 100000 /dev/zero | tr '\\0' 'b'", Duration::from_secs(10), n + 1, false);
        assert!(r["text"].as_str().unwrap().contains("characters cut"));
        let sp = Path::new(SPILL_DIR).join(format!("out-{}.txt", n + 1));
        assert_eq!(std::fs::metadata(&sp).unwrap().len(), 100_000);
        let _ = std::fs::remove_file(&sp);
    }

    #[test]
    fn read_streams_large_files_and_caps_the_reply() {
        let d = tempfile::tempdir().unwrap();
        // ~50 MB in 500k lines of 100 bytes.
        let line = format!("{}\n", "x".repeat(99));
        {
            let mut f = std::io::BufWriter::new(std::fs::File::create(d.path().join("big.txt")).unwrap());
            for _ in 0..500_000 {
                f.write_all(line.as_bytes()).unwrap();
            }
        }
        let sha = file_sha(&d.path().join("big.txt")).unwrap();
        let r = read(d.path(), "big.txt", None, None);
        let t = r["text"].as_str().unwrap();
        assert_eq!(r["sha"], sha.as_str(), "the sha covers the whole file");
        assert!(t.len() <= READ_CAP + 500 && t.contains(&format!("cut at {READ_CAP} characters")), "{}", &t[t.len().saturating_sub(200)..]);
        let t = read(d.path(), "big.txt", None, Some(10))["text"].as_str().unwrap().to_string();
        assert!(t.contains("499990 more lines: read on with offset=11"), "{t}");
        let r = read(d.path(), "big.txt", Some(499_999), Some(10));
        let t = r["text"].as_str().unwrap();
        assert!(t.contains("499999\t") && t.contains("500000\t") && !t.contains("more lines"), "{t}");
        // One 50 MB line with no newline: cut per line, the reply stays small.
        {
            let mut f = std::io::BufWriter::new(std::fs::File::create(d.path().join("one.txt")).unwrap());
            for _ in 0..500_000 {
                f.write_all(&line.as_bytes()[..99]).unwrap();
                f.write_all(b"y").unwrap();
            }
        }
        let r = read(d.path(), "one.txt", None, None);
        let t = r["text"].as_str().unwrap();
        assert!(r["ok"] == true && t.len() < READ_LINE_CHARS + 100 && t.contains("[line cut]"), "{} bytes", t.len());
        assert_eq!(r["sha"], file_sha(&d.path().join("one.txt")).unwrap().as_str());
        // Binary is sniffed from the head; CRLF and a last line without a newline read as before.
        std::fs::write(d.path().join("b.bin"), b"ab\0cd").unwrap();
        assert!(read(d.path(), "b.bin", None, None)["text"].as_str().unwrap().contains("looks binary (5 bytes)"));
        std::fs::write(d.path().join("c.txt"), "a\r\nb").unwrap();
        assert_eq!(read(d.path(), "c.txt", None, None)["text"], "     1\ta\n     2\tb\n");
        std::fs::write(d.path().join("e.txt"), "").unwrap();
        assert_eq!(read(d.path(), "e.txt", None, None)["text"], "(empty file)\n");
    }
}
