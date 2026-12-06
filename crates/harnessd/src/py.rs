//! The Python 3.13 the exact-objective tools need (kickmix.so is a CPython 3.13 extension).
//!
//! Resolution order:
//! 1. `$HK_PY313`: an explicit interpreter path ("none" disables it);
//! 2. `<hk_home>/py313/bin/python`: the harness venv with numpy and scipy (`hk py setup`);
//! 3. uv's managed `cpython-3.13.*` under `~/.local/share/uv/python` (no numpy: local checks fail
//!    with a clear message until `hk py setup` ran).
//!
//! Workers see it as `$HK_PY` inside the jail; its directories are bound read-only (the home
//! directory is otherwise hidden). The harness uses the same interpreter for desktop verification.

use crate::paths;
use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq)]
pub struct Py {
    /// Interpreter path as used inside and outside the jail.
    pub python: PathBuf,
    /// Read-only binds (source, destination) that make `python` work inside the jail.
    pub binds: Vec<(PathBuf, PathBuf)>,
}

pub fn venv_dir() -> PathBuf {
    paths::hk_home().join("py313")
}

fn uv_root() -> PathBuf {
    paths::home_dir().join(".local/share/uv/python")
}

/// uv's newest installed CPython 3.13 directory (a real directory, not the minor-version link).
pub fn uv_cpython313() -> Option<PathBuf> {
    let mut best: Option<(Vec<u32>, PathBuf)> = None;
    for e in std::fs::read_dir(uv_root()).ok()?.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let Some(rest) = name.strip_prefix("cpython-3.13.") else { continue };
        if e.path().is_symlink() || !rest.contains("linux") {
            continue;
        }
        let ver: Vec<u32> = rest.split(|c: char| !c.is_ascii_digit()).take(1).filter_map(|x| x.parse().ok()).collect();
        if !e.path().join("bin/python3.13").exists() {
            continue;
        }
        if best.as_ref().map(|b| ver > b.0).unwrap_or(true) {
            best = Some((ver, e.path()));
        }
    }
    best.map(|b| b.1)
}

/// The `home` of a venv (pyvenv.cfg), as written.
fn venv_home(venv: &Path) -> Option<PathBuf> {
    let cfg = std::fs::read_to_string(venv.join("pyvenv.cfg")).ok()?;
    cfg.lines().find_map(|l| {
        let (k, v) = l.split_once('=')?;
        (k.trim() == "home").then(|| PathBuf::from(v.trim()))
    })
}

/// A dir bound at its own path, plus (when the path as written goes through a symlink) the
/// canonical dir bound at the written path too.
fn bind_both(p: &Path, out: &mut Vec<(PathBuf, PathBuf)>) {
    let canon = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let mut add = |s: PathBuf, d: PathBuf| {
        if !out.iter().any(|(_, x)| *x == d) {
            out.push((s, d));
        }
    };
    add(canon.clone(), canon.clone());
    if canon != p {
        add(canon, p.to_path_buf());
    }
}

pub fn resolve() -> Option<Py> {
    resolve_with(std::env::var("HK_PY313").ok())
}

pub fn resolve_with(explicit: Option<String>) -> Option<Py> {
    if let Some(p) = explicit {
        if p == "none" || p.is_empty() {
            return None;
        }
        let python = PathBuf::from(&p);
        let mut binds = vec![];
        // <prefix>/bin/python -> bind <prefix> (and a venv's base interpreter).
        if let Some(prefix) = python.parent().and_then(|b| b.parent()) {
            bind_both(prefix, &mut binds);
            if let Some(home) = venv_home(prefix) {
                if let Some(base) = home.parent() {
                    bind_both(base, &mut binds);
                }
            }
        }
        return Some(Py { python, binds });
    }
    let venv = venv_dir();
    if venv.join("bin/python").exists() {
        let mut binds = vec![];
        bind_both(&venv, &mut binds);
        if let Some(base) = venv_home(&venv).and_then(|h| h.parent().map(Path::to_path_buf)) {
            bind_both(&base, &mut binds);
        }
        return Some(Py { python: venv.join("bin/python"), binds });
    }
    let base = uv_cpython313()?;
    let mut binds = vec![];
    bind_both(&base, &mut binds);
    Some(Py { python: base.join("bin/python3.13"), binds })
}

/// The interpreter for harness-side objective tools; an error says how to set it up.
pub fn python() -> Result<PathBuf> {
    match resolve() {
        Some(p) => Ok(p.python),
        None => bail!("no CPython 3.13 found (install one with `uv python install 3.13`, then `hk py setup`)"),
    }
}

/// What harness-side data jobs import (the adapter metric, vault checks, workers' local checks):
/// the adapter template allows pandas, numpy and pyarrow.
pub const DATA_PKGS: &[&str] = &["numpy", "scipy", "pandas", "pyarrow"];

/// The interpreter for harness-side data jobs, with `DATA_PKGS` importable: the harness venv,
/// created or topped up automatically (pip, once per process) instead of failing on the system
/// python3, which has none of them.
pub fn data_python() -> Result<PathBuf> {
    static OK: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);
    let mut g = OK.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(p) = g.as_ref() {
        return Ok(p.clone());
    }
    let missing = |py: &Path| -> Vec<&'static str> {
        DATA_PKGS
            .iter()
            .copied()
            .filter(|m| !std::process::Command::new(py).args(["-I", "-c", &format!("import {m}")]).output().map(|o| o.status.success()).unwrap_or(false))
            .collect()
    };
    if !venv_dir().join("bin/python").exists() {
        setup(None)?;
    }
    let py = venv_dir().join("bin/python");
    let need = missing(&py);
    if !need.is_empty() {
        let has_pip = std::process::Command::new(&py).args(["-m", "pip", "--version"]).output().map(|o| o.status.success()).unwrap_or(false);
        if !has_pip {
            let _ = std::process::Command::new(&py).args(["-m", "ensurepip", "--default-pip"]).output();
        }
        // pip when the venv has it, else uv (a venv made by copying has no pip).
        let mut out = std::process::Command::new(&py).args(["-m", "pip", "install", "--quiet"]).args(&need).output()?;
        if !out.status.success() {
            let uv = paths::home_dir().join(".local/bin/uv");
            let uv = if uv.exists() { uv } else { PathBuf::from("uv") };
            if let Ok(o) = std::process::Command::new(uv).args(["pip", "install", "--quiet", "--python"]).arg(&py).args(&need).output() {
                out = o;
            }
        }
        if !out.status.success() {
            bail!("could not install {} into the harness venv: {}", need.join(" "), crate::store::tail(&String::from_utf8_lossy(&out.stderr), 400));
        }
        let still = missing(&py);
        if !still.is_empty() {
            bail!("the harness venv still cannot import {}", still.join(" "));
        }
    }
    *g = Some(py.clone());
    Ok(py)
}

/// `hk py setup [--from VENV]`: create `<hk_home>/py313` from uv's CPython 3.13 and give it numpy
/// and scipy, either copied from an existing 3.13 venv (no network) or installed with pip.
pub fn setup(from: Option<&Path>) -> Result<String> {
    let base = uv_cpython313().context("uv's CPython 3.13 is not installed (`uv python install 3.13`)")?;
    let py = base.join("bin/python3.13");
    let venv = venv_dir();
    if !venv.join("bin/python").exists() {
        paths::ensure_dir(&paths::hk_home())?;
        let st = std::process::Command::new(&py).args(["-m", "venv", "--without-pip"]).arg(&venv).status()?;
        if !st.success() {
            bail!("python -m venv failed");
        }
    }
    let site = venv.join("lib/python3.13/site-packages");
    match from {
        Some(src) => {
            let src_site = src.join("lib/python3.13/site-packages");
            if !src_site.is_dir() {
                bail!("{} has no lib/python3.13/site-packages", src.display());
            }
            let st = std::process::Command::new("cp").arg("-a").arg(format!("{}/.", src_site.display())).arg(&site).status()?;
            if !st.success() {
                bail!("copying site-packages failed");
            }
        }
        None => {
            let st = std::process::Command::new(venv.join("bin/python")).args(["-m", "ensurepip", "--default-pip"]).status()?;
            if !st.success() {
                bail!("ensurepip failed");
            }
            let st = std::process::Command::new(venv.join("bin/python")).args(["-m", "pip", "install", "--quiet"]).args(DATA_PKGS).status()?;
            if !st.success() {
                bail!("pip install {} failed", DATA_PKGS.join(" "));
            }
        }
    }
    let out = std::process::Command::new(venv.join("bin/python"))
        .args(["-c", "import sys, numpy, scipy; print(sys.version.split()[0], numpy.__version__, scipy.__version__)"])
        .output()?;
    if !out.status.success() {
        bail!("the venv cannot import numpy/scipy: {}", String::from_utf8_lossy(&out.stderr));
    }
    Ok(format!("{} ready: python {}", venv.display(), String::from_utf8_lossy(&out.stdout).trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_python_binds_prefix_and_venv_base() {
        let d = tempfile::tempdir().unwrap();
        let base = d.path().join("cpython-3.13.9-linux");
        std::fs::create_dir_all(base.join("bin")).unwrap();
        let link = d.path().join("cpython-3.13-linux");
        std::os::unix::fs::symlink(&base, &link).unwrap();
        let venv = d.path().join("venv");
        std::fs::create_dir_all(venv.join("bin")).unwrap();
        std::fs::write(venv.join("pyvenv.cfg"), format!("home = {}/bin\nversion = 3.13\n", link.display())).unwrap();
        let p = resolve_with(Some(venv.join("bin/python").to_string_lossy().into())).unwrap();
        let canon_base = std::fs::canonicalize(&base).unwrap();
        assert_eq!(p.python, venv.join("bin/python"));
        assert!(p.binds.iter().any(|(s, d)| *d == std::fs::canonicalize(&venv).unwrap() && s == d), "{p:?}");
        // The venv's home goes through a symlink: the real dir is bound at both paths.
        assert!(p.binds.iter().any(|(s, d)| *s == canon_base && *d == link), "{p:?}");
        assert!(p.binds.iter().any(|(s, d)| *s == canon_base && *d == canon_base), "{p:?}");
    }
}
