//! Shared tooling library (docs/persistence.md): analysis and construction code a worker wants
//! kept (a .kmb circuit parser, a Toffoli census, a simulator) is shared once and reused by
//! every later worker, instead of each one starting from zero within its turns.
//!
//! - `experiment_submit(share=[{path, about}])` hands modules from the experiment folder over;
//!   the harness reads them through `paths::worker_file` (no symlinks), compile-checks the bytes
//!   (local limits), refuses harness plumbing, and copies them to `<ws>/shared/lib/<name>.py`:
//!   harness-owned, outside `work/`, read-only inside the sandbox. Their sha256 is recorded in
//!   `<ws>/lib.json`; `shared/lib/INDEX.md` and the next briefs list them.
//! - Locally `from lib import <name>` works (PYTHONPATH has `<ws>/shared`).
//! - Kernels: a build or analysis whose code imports `lib` gets the used modules (and the lib
//!   modules they import) bundled into its script, each checked against its recorded sha.

use crate::paths::Ws;
use crate::store;
use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

pub const MAX_SHARE: usize = 10;
pub const MAX_MODULE_BYTES: usize = 100_000;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct LibEntry {
    pub name: String,
    pub about: String,
    pub exp: String,
    pub sha256: String,
    pub ts: DateTime<Utc>,
}

pub fn lib_dir(ws: &Ws) -> PathBuf {
    ws.shared_dir().join("lib")
}
/// Entries listed in a brief (the rest: shared/lib/INDEX.md).
pub const BRIEF_ENTRIES: usize = 10;
/// Harness plumbing a shared module must not touch.
const FORBIDDEN: &[&str] = &["HK_RESULT", "sys.modules", "__builtins__", "_HK_", "hk_verify"];
fn manifest_path(ws: &Ws) -> PathBuf {
    ws.root.join("lib.json")
}

pub fn load(ws: &Ws) -> BTreeMap<String, LibEntry> {
    store::load_json(&manifest_path(ws)).unwrap_or_default()
}

/// A module name from a file stem: lowercase identifier. Pure.
pub fn module_name(stem: &str) -> Option<String> {
    let n: String = stem.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
    let n = n.trim_matches('_').to_string();
    (!n.is_empty() && n.chars().next().map(|c| c.is_ascii_alphabetic()).unwrap_or(false) && n.len() <= 40).then_some(n)
}

/// Share one module from the experiment folder. Returns the name it is importable under.
pub fn share(ws: &Ws, exp: &str, rel: &str, about: &str) -> Result<String> {
    let rel = rel.trim();
    if rel.contains("..") || rel.starts_with('/') || !rel.ends_with(".py") {
        bail!("{rel}: a .py path inside your experiment folder, e.g. {exp}/kmb.py");
    }
    let real = crate::paths::worker_file(ws, exp, &ws.work_dir().join(rel)).with_context(|| rel.to_string())?;
    let src = crate::paths::read_worker_file(ws, exp, &real, MAX_MODULE_BYTES as u64).with_context(|| format!("read {rel}"))?;
    // One plain line (it goes into an index file and into briefs).
    let about: String = about.chars().map(|c| if c.is_control() { ' ' } else { c }).collect::<String>().split_whitespace().collect::<Vec<_>>().join(" ");
    if about.chars().count() < 10 {
        bail!("{rel}: `about` must say what it does (one line)");
    }
    if let Some(f) = FORBIDDEN.iter().find(|f| src.contains(*f)) {
        bail!("{rel}: shared modules must not touch harness plumbing ({f})");
    }
    // Syntax check of the bytes read (never the path), under the local limits, no bytecode.
    let mut cmd = crate::limits::job_command(crate::limits::JobClass::Ast, "python3", &["-I".into(), "-B".into(), "-c".into(), "import sys; compile(sys.stdin.read(), 'module', 'exec')".into()])?;
    cmd.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn()?;
    {
        use std::io::Write;
        child.stdin.take().context("stdin")?.write_all(src.as_bytes())?;
    }
    let out = child.wait_with_output()?;
    if !out.status.success() {
        bail!("{rel} does not compile: {}", store::tail(&String::from_utf8_lossy(&out.stderr), 300));
    }
    let stem = real.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let base = module_name(stem).with_context(|| format!("{rel}: not a usable module name"))?;
    // Parallel worker rounds share modules: name choice and manifest write are one locked
    // read-modify-write (audit #11).
    let _l = store::lock_exclusive(&manifest_path(ws))?;
    let mut man = load(ws);
    let sha = store::sha256_hex(src.as_bytes());
    if let Some(e) = man.values().find(|e| e.sha256 == sha) {
        return Ok(e.name.clone());
    }
    // A shared name never changes under its users: a taken name gets a fresh suffix.
    let mut name = base.clone();
    let mut k = 1;
    while man.contains_key(&name) {
        name = format!("{base}_{exp}{}", if k > 1 { format!("_{k}") } else { String::new() });
        k += 1;
    }
    let dir = lib_dir(ws);
    crate::paths::ensure_dir(&dir)?;
    let init = dir.join("__init__.py");
    if !init.exists() {
        std::fs::write(&init, "")?;
    }
    let dest = dir.join(format!("{name}.py"));
    std::fs::write(&dest, &src)?;
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o444))?;
    man.insert(name.clone(), LibEntry { name: name.clone(), about: about.chars().take(160).collect(), exp: exp.into(), sha256: sha, ts: Utc::now() });
    store::save_json(&manifest_path(ws), &man)?;
    std::fs::write(dir.join("INDEX.md"), index_text(&man, usize::MAX))?;
    crate::ops::event(ws, "lib_shared", serde_json::json!({"exp": exp, "name": name}))?;
    Ok(name)
}

/// The library index (for INDEX.md and the brief). Pure.
pub fn index_text(man: &BTreeMap<String, LibEntry>, max: usize) -> String {
    if man.is_empty() {
        return String::new();
    }
    let mut s = String::from("Shared tools (`from lib import <name>`; read-only; kernels get them automatically):\n");
    let mut v: Vec<&LibEntry> = man.values().collect();
    v.sort_by(|a, b| b.ts.cmp(&a.ts));
    for e in v.iter().take(max) {
        s.push_str(&format!("- {}: {} (from {})\n", e.name, e.about, e.exp));
    }
    if v.len() > max {
        s.push_str(&format!("- ... {} more in the shared lib's INDEX.md\n", v.len() - max));
    }
    s
}

/// The lib modules a piece of code imports (`from lib import a, b`, `import lib.a`,
/// `from lib.a import x`). Pure.
pub fn imports(code: &str) -> Vec<String> {
    let mut out = vec![];
    for line in code.lines() {
        let l = line.trim();
        if let Some(rest) = l.strip_prefix("from lib import ") {
            for n in rest.trim_matches(|c| c == '(' || c == ')').split(',') {
                let n = n.split_whitespace().next().unwrap_or("").trim();
                if !n.is_empty() {
                    out.push(n.to_string());
                }
            }
        } else if let Some(rest) = l.strip_prefix("import lib.") {
            out.push(rest.split(|c: char| !c.is_alphanumeric() && c != '_').next().unwrap_or("").to_string());
        } else if let Some(rest) = l.strip_prefix("from lib.") {
            out.push(rest.split(|c: char| !c.is_alphanumeric() && c != '_').next().unwrap_or("").to_string());
        }
    }
    out.retain(|n| !n.is_empty());
    out.sort();
    out.dedup();
    out
}

/// `code` with the lib modules it uses (transitively) bundled in front, each checked against
/// its recorded sha. Code that imports no lib module is returned unchanged.
pub fn bundle(ws: &Ws, code: &str) -> Result<String> {
    let man = load(ws);
    let mut want: Vec<String> = imports(code);
    if want.is_empty() {
        return Ok(code.to_string());
    }
    let mut mods: BTreeMap<String, String> = BTreeMap::new();
    while let Some(n) = want.pop() {
        if mods.contains_key(&n) {
            continue;
        }
        let e = man.get(&n).with_context(|| format!("lib.{n} is not a shared module (see work/lib/INDEX.md)"))?;
        let src = std::fs::read_to_string(lib_dir(ws).join(format!("{n}.py")))?;
        if store::sha256_hex(src.as_bytes()) != e.sha256 {
            bail!("lib/{n}.py does not match its recorded sha256 (changed after it was shared)");
        }
        want.extend(imports(&src));
        mods.insert(n, src);
    }
    let table = serde_json::to_string(&mods)?;
    Ok(format!(
        "import json as _hkj, os as _hko, sys as _hks, tempfile as _hkt\n_HK_LIB = _hkj.loads({})\n_hkd = _hkt.mkdtemp(prefix=\"hk_lib_\")\n_hko.makedirs(_hko.path.join(_hkd, \"lib\"), exist_ok=True)\nopen(_hko.path.join(_hkd, \"lib\", \"__init__.py\"), \"w\").close()\nfor _n, _s in _HK_LIB.items():\n    with open(_hko.path.join(_hkd, \"lib\", _n + \".py\"), \"w\") as _f:\n        _f.write(_s)\n_hks.path.insert(0, _hkd)\n# ---- end of the shared-library bundle\n{code}",
        serde_json::to_string(&table)?
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn share_bundle_and_integrity() {
        let d = tempfile::tempdir().unwrap();
        let ws = Ws { slug: "gq".into(), root: d.path().join("ws") };
        std::fs::create_dir_all(ws.exp_dir("e0001")).unwrap();
        std::fs::write(ws.exp_dir("e0001").join("kmb.py"), "from lib import util\n\ndef parse(b):\n    return util.n(b)\n").unwrap();
        std::fs::write(ws.exp_dir("e0001").join("util.py"), "def n(b):\n    return len(b)\n").unwrap();
        std::fs::write(ws.exp_dir("e0001").join("bad.py"), "def (:\n").unwrap();
        assert_eq!(share(&ws, "e0001", "e0001/util.py", "byte helpers for parsers").unwrap(), "util");
        assert_eq!(share(&ws, "e0001", "e0001/kmb.py", "parse .kmb circuit files").unwrap(), "kmb");
        assert_eq!(share(&ws, "e0001", "e0001/util.py", "same bytes again").unwrap(), "util", "same content: same module");
        assert!(share(&ws, "e0001", "e0001/bad.py", "does not compile at all").is_err());
        assert!(share(&ws, "e0001", "../x.py", "outside the experiment").is_err());
        assert!(std::fs::read_to_string(lib_dir(&ws).join("INDEX.md")).unwrap().contains("kmb: parse .kmb circuit files"));
        assert!(lib_dir(&ws).starts_with(ws.shared_dir()), "outside work/: workers can't write it");
        // A symlink (e.g. to the secrets store) is never read.
        std::os::unix::fs::symlink(d.path().join("secret.txt"), ws.exp_dir("e0001").join("s.py")).unwrap();
        std::fs::write(d.path().join("secret.txt"), "x = 1\n").unwrap();
        assert!(share(&ws, "e0001", "e0001/s.py", "a symlinked module here").unwrap_err().to_string().contains("e0001/s.py"));
        // Plumbing is refused; a description stays one line.
        std::fs::write(ws.exp_dir("e0001").join("p.py"), "print('HK_RESULT {}')\n").unwrap();
        assert!(format!("{:#}", share(&ws, "e0001", "e0001/p.py", "prints a result line").unwrap_err()).contains("plumbing"));
        std::fs::write(ws.exp_dir("e0001").join("q.py"), "y = 2\n").unwrap();
        share(&ws, "e0001", "e0001/q.py", "line one\n- injected line").unwrap();
        assert!(!std::fs::read_to_string(lib_dir(&ws).join("INDEX.md")).unwrap().contains("\n- injected"));
        assert_eq!(imports("import os\nfrom lib import kmb, util as u\nimport lib.x\nfrom lib.y import z\n"), vec!["kmb", "util", "x", "y"]);
        // Bundled code runs with the modules on its path (transitive util included).
        let code = "from lib import kmb\nprint(kmb.parse(b'abc'))\n";
        let b = bundle(&ws, code).unwrap();
        let out = std::process::Command::new("python3").args(["-I", "-c", &b]).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "3", "{}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(bundle(&ws, "print(1)\n").unwrap(), "print(1)\n", "no lib import: unchanged");
        // A changed module is refused.
        let p = lib_dir(&ws).join("util.py");
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::fs::write(&p, "def n(b):\n    return 0\n").unwrap();
        assert!(bundle(&ws, code).unwrap_err().to_string().contains("does not match"));
    }
}
