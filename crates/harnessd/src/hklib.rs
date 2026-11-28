//! Component library (docs/token-efficiency.md P1): champion modules frozen for reuse.
//!
//! On promotion the harness copies the champion's Python modules to `work/hklib/<exp>_<name>.py`
//! (sibling imports rewritten to `hklib.<exp>_<name>`), makes them read-only (0444) and records
//! their sha256 in a harness-only manifest `<ws>/hklib.json` (outside `work/`, invisible to
//! workers). `work/` itself is writable by workers, so the shas, not file modes, are the guard:
//! `verify_used` must be run by lint/provenance on every solution that imports `hklib`.
//!
//! Shipping (integration, not done here): a kernel whose solution imports `hklib.X` must carry
//! the frozen file(s) — add `work/hklib/__init__.py` and each used `work/hklib/X.py` to the
//! kernel's shipped files (as `provenance::shipped_files` does for sibling modules) and put the
//! kernel's working dir on `sys.path`; locally, `run_local.py` must add `work/` to `sys.path`.

#![allow(dead_code)] // wired by step.rs/engine.rs (see the integration notes in the module doc)

use crate::paths::Ws;
use crate::store;
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Frozen {
    pub exp: String,
    /// Module name inside the package, e.g. `e0004_solution`.
    pub module: String,
    pub sha: String,
    /// "name(args) L5-20" for each top-level function.
    pub functions: Vec<String>,
    pub ts: DateTime<Utc>,
}

pub fn lib_dir(ws: &Ws) -> PathBuf {
    ws.work_dir().join("hklib")
}

pub fn manifest_path(ws: &Ws) -> PathBuf {
    ws.root.join("hklib.json")
}

pub fn manifest(ws: &Ws) -> Vec<Frozen> {
    std::fs::read_to_string(manifest_path(ws)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

fn rewrite_sibling_imports(src: &str, exp: &str, siblings: &[String]) -> String {
    let re = Regex::new(r"(?m)^(\s*)(from|import)\s+([A-Za-z_]\w*)\b").unwrap();
    re.replace_all(src, |c: &regex::Captures| {
        let m = &c[3];
        if siblings.iter().any(|s| s == m) {
            if &c[2] == "from" {
                format!("{}from hklib.{exp}_{m}", &c[1])
            } else {
                format!("{}import hklib.{exp}_{m} as {m}", &c[1])
            }
        } else {
            c[0].to_string()
        }
    })
    .to_string()
}

/// Freeze the champion `exp`'s modules (every `*.py` directly in `work/<exp>/`). Idempotent:
/// an already-frozen exp is returned unchanged.
pub fn freeze(ws: &Ws, exp: &str) -> Result<Vec<Frozen>> {
    let mut man = manifest(ws);
    if man.iter().any(|f| f.exp == exp) {
        return Ok(man.into_iter().filter(|f| f.exp == exp).collect());
    }
    let src_dir = ws.exp_dir(exp);
    let mut mods: Vec<PathBuf> = std::fs::read_dir(&src_dir)
        .with_context(|| format!("read {}", src_dir.display()))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|x| x.to_str()) == Some("py") && p.file_stem().map_or(false, |s| s != "__init__"))
        .collect();
    mods.sort();
    anyhow::ensure!(!mods.is_empty(), "{exp} has no Python modules to freeze");
    let siblings: Vec<String> = mods.iter().filter_map(|p| p.file_stem().map(|s| s.to_string_lossy().to_string())).collect();
    let dir = lib_dir(ws);
    crate::paths::ensure_dir(&dir)?;
    let init = dir.join("__init__.py");
    if !init.exists() {
        std::fs::write(&init, "# Frozen champion modules (harness-owned, sha-pinned). Import, never edit.\n")?;
    }
    let mut out = vec![];
    for (p, stem) in mods.iter().zip(&siblings) {
        let src = std::fs::read_to_string(p)?;
        let body = rewrite_sibling_imports(&src, exp, &siblings);
        let module = format!("{exp}_{stem}");
        let dst = dir.join(format!("{module}.py"));
        if dst.exists() {
            set_mode(&dst, 0o644);
        }
        std::fs::write(&dst, &body)?;
        set_mode(&dst, 0o444);
        let functions = crate::context::py_outline(&dst).map(|o| o.function_lines()).unwrap_or_default();
        out.push(Frozen { exp: exp.into(), module, sha: store::sha256_hex(body.as_bytes()), functions, ts: Utc::now() });
    }
    man.extend(out.iter().cloned());
    store::save_json(&manifest_path(ws), &man)?;
    Ok(out)
}

fn set_mode(p: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode));
}

/// Problems with every frozen module (missing or changed).
pub fn verify(ws: &Ws) -> Vec<String> {
    manifest(ws).iter().filter_map(|f| check_one(ws, f)).collect()
}

fn check_one(ws: &Ws, f: &Frozen) -> Option<String> {
    let p = lib_dir(ws).join(format!("{}.py", f.module));
    match std::fs::read(&p) {
        Ok(b) if store::sha256_hex(&b) == f.sha => None,
        Ok(_) => Some(format!("hklib/{}.py was modified (sha differs from the frozen copy); frozen modules are import-only", f.module)),
        Err(_) => Some(format!("hklib/{}.py is missing", f.module)),
    }
}

/// `hklib` modules a solution imports.
pub fn used_by(src: &str) -> Vec<String> {
    let re = Regex::new(r"(?m)^\s*(?:from\s+hklib\.(\w+)\s+import|import\s+hklib\.(\w+)|from\s+hklib\s+import\s+([\w, ]+))").unwrap();
    let mut out = vec![];
    for c in re.captures_iter(src) {
        if let Some(m) = c.get(1).or(c.get(2)) {
            out.push(m.as_str().to_string());
        } else if let Some(list) = c.get(3) {
            out.extend(list.as_str().split(',').map(|s| s.split_whitespace().next().unwrap_or("").to_string()).filter(|s| !s.is_empty()));
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Problems for the frozen modules a solution file uses (unknown or modified modules).
pub fn verify_used(ws: &Ws, solution: &Path) -> Vec<String> {
    let src = std::fs::read_to_string(solution).unwrap_or_default();
    let man = manifest(ws);
    used_by(&src)
        .into_iter()
        .filter_map(|m| match man.iter().find(|f| f.module == m) {
            Some(f) => check_one(ws, f),
            None => Some(format!("hklib.{m} is not a frozen harness module")),
        })
        .collect()
}

/// Brief section listing importable functions (newest champions first, bounded).
pub fn brief_section(ws: &Ws, max_modules: usize) -> String {
    let mut man = manifest(ws);
    if man.is_empty() {
        return String::new();
    }
    man.reverse();
    let mut out = String::from(
        "COMPONENT LIBRARY (frozen champion modules; import instead of rewriting, e.g. `from hklib.e0004_solution import _prep`; never edit them, the harness checks their shas):\n",
    );
    for f in man.iter().take(max_modules) {
        out.push_str(&format!("- hklib/{}.py: {}\n", f.module, if f.functions.is_empty() { "(no functions)".into() } else { f.functions.join(", ") }));
    }
    out.trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kernel_preamble_imports_transitively() {
        let (_d, ws) = crate::facts::tests::tmp_ws();
        let e = ws.exp_dir("e0004");
        std::fs::create_dir_all(&e).unwrap();
        std::fs::write(e.join("solution.py"), "from feats import add\n\ndef fit(train, unlabeled):\n    return add(train)\n\ndef predict(model, features):\n    return 1\n").unwrap();
        std::fs::write(e.join("feats.py"), "def add(x):\n    return x + 41\n").unwrap();
        freeze(&ws, "e0004").unwrap();
        let child = "from hklib.e0004_solution import fit\nprint('HKLIB', fit(1, None))\n";
        let pre = kernel_preamble(&ws, child).unwrap();
        assert!(pre.contains("hklib.e0004_feats") && pre.contains("hklib.e0004_solution"), "transitive modules embedded");
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("k.py");
        std::fs::write(&script, format!("{pre}{child}")).unwrap();
        // Run from an empty dir so nothing but the embedded sources can satisfy the import.
        let out = std::process::Command::new("python3").arg("-I").arg(&script).current_dir(dir.path()).output().unwrap();
        let so = String::from_utf8_lossy(&out.stdout);
        assert!(so.contains("HKLIB 42"), "stdout {so} stderr {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(kernel_preamble(&ws, "import numpy\n").unwrap(), "");
    }

    #[test]
    fn freeze_verify_and_brief() {
        let (_d, ws) = crate::facts::tests::tmp_ws();
        let e = ws.exp_dir("e0004");
        std::fs::create_dir_all(&e).unwrap();
        std::fs::write(e.join("solution.py"), "import pandas as pd\nfrom feats import add\n\ndef fit(train, unlabeled):\n    return add(train)\n\ndef predict(model, features):\n    return 1\n").unwrap();
        std::fs::write(e.join("feats.py"), "def add(df):\n    df['fam'] = 1\n    return df\n").unwrap();
        let fz = freeze(&ws, "e0004").unwrap();
        assert_eq!(fz.len(), 2);
        let sol = std::fs::read_to_string(lib_dir(&ws).join("e0004_solution.py")).unwrap();
        assert!(sol.contains("from hklib.e0004_feats import add") && sol.contains("import pandas as pd"), "{sol}");
        assert!(lib_dir(&ws).join("__init__.py").exists());
        assert!(verify(&ws).is_empty());
        let b = brief_section(&ws, 5);
        assert!(b.contains("hklib/e0004_solution.py: fit(train, unlabeled) L4-5"), "{b}");
        // idempotent
        assert_eq!(freeze(&ws, "e0004").unwrap().len(), 2);
        assert_eq!(manifest(&ws).len(), 2);

        let user = ws.exp_dir("e0006");
        std::fs::create_dir_all(&user).unwrap();
        std::fs::write(user.join("solution.py"), "from hklib.e0004_feats import add\nimport hklib.e9999_x\n").unwrap();
        let p = verify_used(&ws, &user.join("solution.py"));
        assert_eq!(p, vec!["hklib.e9999_x is not a frozen harness module".to_string()]);
        // Tampering is caught even though work/ is writable.
        let f = lib_dir(&ws).join("e0004_feats.py");
        set_mode(&f, 0o644);
        std::fs::write(&f, "def add(df):\n    return df  # changed\n").unwrap();
        assert!(verify_used(&ws, &user.join("solution.py")).iter().any(|m| m.contains("was modified")));
        assert_eq!(used_by("from hklib import a, b\nfrom hklib.c import d\n"), vec!["a", "b", "c"]);
    }
}

/// Python preamble that makes the frozen `hklib` modules a solution uses (transitively)
/// importable inside a Kaggle kernel, where only the solution source is shipped. A meta-path
/// importer serves the embedded sources, so import order is handled by Python itself.
/// Returns an empty string when the solution doesn't use `hklib`.
pub fn kernel_preamble(ws: &Ws, solution_src: &str) -> Result<String> {
    let dir = lib_dir(ws);
    let mut todo: Vec<String> = used_by(solution_src);
    let mut srcs: std::collections::BTreeMap<String, String> = Default::default();
    while let Some(m) = todo.pop() {
        if srcs.contains_key(&m) {
            continue;
        }
        let p = dir.join(format!("{m}.py"));
        let src = std::fs::read_to_string(&p).with_context(|| format!("hklib module {m} not found at {}", p.display()))?;
        todo.extend(used_by(&src));
        srcs.insert(m, src);
    }
    if srcs.is_empty() {
        return Ok(String::new());
    }
    let mut table = String::from("{\n");
    for (m, src) in &srcs {
        table.push_str(&format!("    \"hklib.{m}\": {},\n", serde_json::to_string(src)?));
    }
    table.push('}');
    Ok(format!(
        r#"# --- hk component library (harness-embedded, sha-pinned) ---
import sys as _hk_sys, importlib.abc as _hk_abc, importlib.util as _hk_util
_HK_LIB_SRC = {table}
class _HkLibImporter(_hk_abc.MetaPathFinder, _hk_abc.Loader):
    def find_spec(self, name, path, target=None):
        if name == "hklib" or name in _HK_LIB_SRC:
            return _hk_util.spec_from_loader(name, self, is_package=(name == "hklib"))
        return None
    def create_module(self, spec):
        return None
    def exec_module(self, module):
        if module.__name__ == "hklib":
            module.__path__ = []
            return
        code = compile(_HK_LIB_SRC[module.__name__], module.__name__.replace(".", "/") + ".py", "exec")
        exec(code, module.__dict__)
_hk_sys.meta_path.insert(0, _HkLibImporter())
# --- end hk component library ---
"#
    ))
}
