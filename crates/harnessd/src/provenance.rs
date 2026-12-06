//! Code provenance: the backstop that keeps experiments from being forks of public notebooks
//! (docs/m1-s3.md "Public work and local optima"). The hard gate is prediction twins
//! (`twins.rs`): text comparison is easy to dodge, so this only catches plain copies.
//!
//! - **Normalisation** (python3 `tokenize` + `ast`, never executing the code): comments and
//!   strings are stripped; identifiers become `ID` except keywords, builtins, imported library
//!   names (aliases resolved: `lgb` → `lightgbm`), attribute names after `.` and keyword-argument
//!   names (library API such as `n_estimators=`); numbers become `NUM`. Code is cut into
//!   `K`-token shingles.
//! - **Rare shingles only.** A shingle counts if it appears in at most `RARE_MAX_DF` corpus
//!   notebooks, is not in the kit template, and (per notebook) is not in one of our own
//!   experiments from before the harness first cached that notebook (prior art).
//! - **Refusal triggers** (any one, against a single notebook):
//!   A. ≥ `CONTAIN_FRAC` of the solution's rare shingles match it, with ≥ `CONTAIN_MIN` shared;
//!   B. the solution reproduces ≥ `COVER_FRAC` of the notebook's rare shingles (≥ `COVER_MIN`
//!      shared, so a tiny notebook can't trip it), which catches a copy padded with extra code;
//!   C. ≥ `CONST_MIN` shared rare non-round constants (tuned hyperparameters, regexes).
//! - Every file the experiment ships is checked: `solution.py` and the local modules it imports.
//! - Refusal messages name matched functions / line ranges, never a percentage, so a worker
//!   can't paraphrase to sit just under a threshold.
//! - After `MAX_REFUSALS` refusals the experiment is dropped and its idea is rejected as
//!   `public_derived` (step.rs / daemon.rs).
//! - Idea texts are checked too (`check_idea_text`, wired into `ideas::gate_check`): ≥ 3
//!   consecutive code lines, or ≥ `IDEA_RARE_MIN` rare shingles, from one corpus notebook.
//!
//! Under `EnsembleAllowed` (deterministic scorers) the same match is only an attribution note.

use crate::corpus;
use crate::model::{Comp, ScorerType};
use crate::paths::Ws;
use crate::store;
use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Tokens per shingle.
pub const K: usize = 10;
/// A shingle is rare if at most this many corpus notebooks contain it.
pub const RARE_MAX_DF: u32 = 2;
/// Trigger A: share of the solution's rare shingles found in one notebook…
pub const CONTAIN_FRAC: f64 = 0.30;
/// …with at least this many shared.
pub const CONTAIN_MIN: usize = 60;
/// Trigger B: share of one notebook's rare shingles the solution reproduces…
pub const COVER_FRAC: f64 = 0.40;
/// …with at least this many shared (not in the spec: keeps tiny notebooks from tripping B).
pub const COVER_MIN: usize = 25;
/// Trigger C: shared rare non-round constants.
pub const CONST_MIN: usize = 5;
/// Idea texts: rare shingles from one notebook.
pub const IDEA_RARE_MIN: usize = 5;
/// Idea texts: consecutive code lines from one notebook.
pub const IDEA_LINES: usize = 3;
/// Provenance refusals per experiment before it is dropped.
pub const MAX_REFUSALS: u32 = 2;
/// Failure prefix of a dropped experiment; its idea is rejected with this reason.
pub const PUBLIC_DERIVED: &str = "public_derived";
/// After the `n`th refusal of one experiment: Some(ledger failure text) when it is dropped
/// (its idea is then rejected as `public_derived`), None while the worker may still rewrite. Pure.
pub fn refusal_outcome(n: u32, message: &str) -> Option<String> {
    (n >= MAX_REFUSALS).then(|| format!("{PUBLIC_DERIVED}: refused {n} times: {message}"))
}

pub fn is_public_derived(failure: Option<&str>) -> bool {
    failure.map(|f| f.starts_with(PUBLIC_DERIVED)).unwrap_or(false)
}

/// Bump when the normaliser changes (invalidates the cache).
const NORM_VERSION: u32 = 1;

/// True when public code may be used only as a source of ideas.
pub fn ideas_only(comp: &Comp) -> bool {
    match comp.public_code_policy {
        Some(p) => p == crate::model::PublicCodePolicy::IdeasOnly,
        None => matches!(comp.scorer, ScorerType::Holdout | ScorerType::LbOnly | ScorerType::Simulator),
    }
}

/// Cache a pulled public notebook's code (called by the `kaggle_read` kernel handler).
pub fn record_public(ws: &Ws, kernel_ref: &str, code: &str) -> Result<()> {
    corpus::record_code(ws, kernel_ref, code, "kaggle_read").map(|_| ())
}

/// Prefix for public-notebook text shown to the strategist under the IdeasOnly policy.
pub const PUBLIC_NOTE: &str = "[public notebook — mine it for ideas, data insights and pitfalls. Its public-LB score is \
mostly tuned to the public split (noise, overfitting); it is not a target and its code is not a base. \
Solutions that copy it are refused.]\n";

// ---------------------------------------------------------------------------------------------
// Normalisation (python3, AST/tokenize only; the code is never executed)
// ---------------------------------------------------------------------------------------------

const NORM_PY: &str = r#"
import ast, builtins, io, json, keyword, re, sys, tokenize
BUILTINS = set(dir(builtins))
SKIP = {tokenize.COMMENT, tokenize.NL, tokenize.NEWLINE, tokenize.INDENT, tokenize.DEDENT, tokenize.ENCODING, tokenize.ENDMARKER}
FS_START = getattr(tokenize, "FSTRING_START", -1); FS_END = getattr(tokenize, "FSTRING_END", -2)
COMMON_INT = {128, 256, 512, 1024, 2048, 4096, 8192, 16384, 32768, 65536, 365, 999, 9999, 99999}
def sig_digits(s):
    s = s.lower().replace("_", "")
    m = s.split("e")[0].lstrip("+-").replace(".", "").lstrip("0").rstrip("0")
    return len(m)
def const_num(s):
    t = s.lower().replace("_", "")
    if t.startswith(("0x", "0o", "0b")) or t.endswith("j"): return None
    try: v = float(t)
    except ValueError: return None
    if v == int(v) and abs(v) < 1e15:
        iv = abs(int(v))
        if iv in COMMON_INT or 1900 <= iv <= 2100 or sig_digits(str(iv)) <= 2: return None
        return "n:%d" % int(v)
    if sig_digits(t) <= 2: return None
    return "n:%r" % v
def is_regex(v):
    return len(v) >= 6 and sum(v.count(c) for c in "\\[]()+*?^$|{}") >= 3 and ("\\" in v or "[" in v or "(?" in v)
def clean(src):
    out = []
    for l in src.splitlines(True):
        s = l.lstrip()
        out.append("\n" if s.startswith(("!", "%")) else l)
    return "".join(out)
def imports_and_funcs(src):
    imp, funcs = {}, []
    libs = set()
    try:
        tree = ast.parse(src)
    except Exception:
        tree = None
    if tree is not None:
        for n in ast.walk(tree):
            if isinstance(n, ast.Import):
                for a in n.names:
                    root = a.name.split(".")[0]
                    imp[a.asname or root] = a.name if a.asname else root
                    libs.update(a.name.split("."))
            elif isinstance(n, ast.ImportFrom):
                libs.update((n.module or "").split("."))
                for a in n.names:
                    imp[a.asname or a.name] = a.name
                    libs.add(a.name)
            elif isinstance(n, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
                funcs.append([n.name, n.lineno, getattr(n, "end_lineno", n.lineno) or n.lineno])
    else:
        for m in re.finditer(r"^\s*import\s+([\w.]+)(?:\s+as\s+(\w+))?", src, re.M):
            imp[m.group(2) or m.group(1).split(".")[0]] = m.group(1) if m.group(2) else m.group(1).split(".")[0]
            libs.update(m.group(1).split("."))
        for m in re.finditer(r"^\s*from\s+[\w.]+\s+import\s+\(?([\w ,]+)", src, re.M):
            for part in m.group(1).split(","):
                p = part.split()
                if p: imp[p[-1]] = p[0]; libs.add(p[0])
        for m in re.finditer(r"^[ \t]*(?:async\s+)?(?:def|class)\s+(\w+)", src, re.M):
            ln = src.count("\n", 0, m.start()) + 1
            funcs.append([m.group(1), ln, ln])
    libs.discard("")
    return imp, libs, funcs
def raw_tokens(src):
    out = []
    try:
        for t in tokenize.generate_tokens(io.StringIO(src).readline):
            out.append(t)
    except (tokenize.TokenError, IndentationError, SyntaxError):
        pass
    return out
def norm(src, per_line=False):
    src = clean(src)
    if per_line: src = src.replace("`", " ")
    imp, libs, funcs = imports_and_funcs(src)
    if per_line:
        raw = []
        for i, l in enumerate(src.splitlines(True)):
            for t in raw_tokens(l):
                raw.append(t._replace(start=(i + 1, t.start[1]), end=(i + 1, t.end[1])))
    else:
        raw = raw_tokens(src)
    sig = [t for t in raw if t.type not in SKIP]
    toks, consts = [], []
    depth, fs = 0, 0
    for i, t in enumerate(sig):
        line = t.start[0]
        if t.type == FS_START:
            if fs == 0: toks.append(["STR", line])
            fs += 1; continue
        if t.type == FS_END:
            fs = max(0, fs - 1); continue
        if fs: continue
        prev = sig[i - 1].string if i > 0 else ""
        nxt = sig[i + 1].string if i + 1 < len(sig) else ""
        if t.type == tokenize.STRING:
            try:
                v = ast.literal_eval(t.string)
            except Exception:
                v = None
            if isinstance(v, str) and is_regex(v): consts.append(["s:" + v, line])
            toks.append(["STR", line])
        elif t.type == tokenize.NUMBER:
            c = const_num(t.string)
            if c: consts.append([c, line])
            toks.append(["NUM", line])
        elif t.type == tokenize.NAME:
            s = t.string
            if keyword.iskeyword(s) or s in BUILTINS or prev == ".": toks.append([s, line])
            elif s in imp: toks.append([imp[s], line])
            elif s in libs: toks.append([s, line])
            elif depth > 0 and nxt == "=" and prev in ("(", ","): toks.append([s, line])
            else: toks.append(["ID", line])
        else:
            if t.string in "([{": depth += 1
            elif t.string in ")]}": depth = max(0, depth - 1)
            toks.append([t.string, line])
    return {"toks": toks, "funcs": funcs, "consts": consts}
mode = sys.argv[1]
res = []
for p in sys.argv[2:]:
    try:
        src = open(p, encoding="utf-8", errors="replace").read()
        res.append(norm(src, per_line=(mode == "lines")))
    except Exception as e:
        res.append({"toks": [], "funcs": [], "consts": [], "error": str(e)})
print(json.dumps(res))
"#;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Norm {
    /// (normalised token, source line).
    pub toks: Vec<(String, u32)>,
    /// (name, first line, last line) of functions and classes.
    pub funcs: Vec<(String, u32, u32)>,
    /// (rare-candidate constant, line): non-round numbers "n:…" and regex strings "s:…".
    pub consts: Vec<(String, u32)>,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct NormCache {
    version: u32,
    norm: Norm,
}

fn norm_cache_dir(ws: &Ws) -> PathBuf {
    corpus::intel_dir(ws).join("norm")
}

fn run_python(mode: &str, paths: &[PathBuf]) -> Result<Vec<Norm>> {
    if paths.is_empty() {
        return Ok(vec![]);
    }
    let mut args: Vec<String> = vec!["-I".into(), "-c".into(), NORM_PY.into(), mode.into()];
    args.extend(paths.iter().map(|p| p.to_string_lossy().to_string()));
    let t0 = std::time::Instant::now();
    let out = crate::limits::job_command(crate::limits::JobClass::Ast, "python3", &args)?.output().context("run python3 for provenance normalisation")?;
    crate::limits::check_job(crate::limits::JobClass::Ast, "provenance normalisation", &out.status, t0.elapsed())?;
    if !out.status.success() {
        bail!("normaliser failed: {}", store::tail(&String::from_utf8_lossy(&out.stderr), 500));
    }
    let v: Vec<Norm> = serde_json::from_slice(&out.stdout).context("normaliser output")?;
    if v.len() != paths.len() {
        bail!("normaliser returned {} results for {} files", v.len(), paths.len());
    }
    Ok(v)
}

/// Normalise files, content-addressed cache under `intel/norm/` (one python call for all misses).
pub fn normalize_files(ws: Option<&Ws>, files: &[PathBuf]) -> Result<Vec<Norm>> {
    let mut out: Vec<Option<Norm>> = vec![None; files.len()];
    let mut miss: Vec<(usize, PathBuf, Option<PathBuf>)> = vec![];
    for (i, f) in files.iter().enumerate() {
        let bytes = std::fs::read(f).with_context(|| format!("read {}", f.display()))?;
        let cache = ws.map(|w| norm_cache_dir(w).join(format!("{}.json", &store::sha256_hex(&bytes)[..32])));
        if let Some(c) = &cache {
            if let Ok(nc) = store::load_json::<NormCache>(c) {
                if nc.version == NORM_VERSION {
                    out[i] = Some(nc.norm);
                    continue;
                }
            }
        }
        miss.push((i, f.clone(), cache));
    }
    let paths: Vec<PathBuf> = miss.iter().map(|m| m.1.clone()).collect();
    for ((i, _, cache), n) in miss.into_iter().zip(run_python("file", &paths)?) {
        if let Some(c) = cache {
            if n.error.is_none() {
                let _ = crate::paths::ensure_dir(c.parent().unwrap());
                let _ = store::save_json(&c, &NormCache { version: NORM_VERSION, norm: n.clone() });
            }
        }
        out[i] = Some(n);
    }
    Ok(out.into_iter().map(|n| n.unwrap_or_default()).collect())
}

/// Normalise a source string (no cache).
pub fn normalize_str(src: &str, per_line: bool) -> Result<Norm> {
    let dir = std::env::temp_dir().join(format!("hk-norm-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir)?;
    let p = dir.join("src.txt");
    std::fs::write(&p, src)?;
    let r = run_python(if per_line { "lines" } else { "file" }, &[p]);
    let _ = std::fs::remove_dir_all(&dir);
    Ok(r?.into_iter().next().unwrap_or_default())
}

/// FNV-1a over the shingle's tokens (stable across builds, unlike DefaultHasher).
fn hash_tokens(ts: &[(String, u32)]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for (t, _) in ts {
        for b in t.as_bytes().iter().chain(std::iter::once(&0x1f)) {
            h ^= *b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
    }
    h
}

/// Shingles with the line span they cover: hash → (first line, last line) of its first occurrence.
pub fn shingles(n: &Norm) -> HashMap<u64, (u32, u32)> {
    let mut m = HashMap::new();
    if n.toks.len() < K {
        return m;
    }
    for w in n.toks.windows(K) {
        m.entry(hash_tokens(w)).or_insert((w[0].1, w[K - 1].1));
    }
    m
}

fn const_set(n: &Norm) -> HashSet<String> {
    n.consts.iter().map(|c| c.0.clone()).collect()
}

// ---------------------------------------------------------------------------------------------
// The corpus view used by checks
// ---------------------------------------------------------------------------------------------

/// Kit template: shingles here are never evidence of copying.
pub const TEMPLATE_SOLUTION: &str = r#"
import hk
import numpy as np
import pandas as pd

def fit(train, unlabeled):
    X = train.drop(columns=hk.TARGET_COLS)
    y = train[hk.TARGET_COLS[0]]
    folds = hk.folds(train)
    hk.seed_everything()
    model = None
    hk.report(cv_mean=0.0, cv_std=0.0)
    return model

def predict(model, features):
    return model.predict(features)
"#;

struct Nb {
    kref: String,
    first_seen: DateTime<Utc>,
    sh: HashMap<u64, (u32, u32)>,
    consts: HashSet<String>,
    lines: Vec<String>,
}

/// Our own earlier experiments (prior art), with the time they started.
struct Own {
    exp: String,
    started: DateTime<Utc>,
    sh: HashSet<u64>,
    consts: HashSet<String>,
}

pub struct CorpusView {
    nbs: Vec<Nb>,
    df: HashMap<u64, u32>,
    const_df: HashMap<String, u32>,
    template: HashSet<u64>,
    template_consts: HashSet<String>,
    own: Vec<Own>,
    line_df: HashMap<String, u32>,
    /// Notebooks whose huge embedded string blobs were cut out before normalising.
    pub blobs: Vec<String>,
}

/// A whitespace-free run at least this long is an embedded blob (base64/base85, compressed bytes).
pub const BLOB_RUN: usize = 4096;

/// Whether a source holds an embedded blob. Pure.
pub fn has_blob(src: &str) -> bool {
    src.split(char::is_whitespace).any(|w| w.len() >= BLOB_RUN)
}

/// The source with every blob run replaced by `BLOB` (lines kept, so line numbers hold). Pure.
pub fn strip_blobs(src: &str) -> String {
    let mut out = String::with_capacity(src.len().min(1 << 20));
    let mut run = String::new();
    let flush = |run: &mut String, out: &mut String| {
        if run.len() >= BLOB_RUN {
            out.push_str("BLOB");
        } else {
            out.push_str(run);
        }
        run.clear();
    };
    for ch in src.chars() {
        if ch.is_whitespace() {
            flush(&mut run, &mut out);
            out.push(ch);
        } else {
            run.push(ch);
        }
    }
    flush(&mut run, &mut out);
    out
}

/// `normalize_files` that never fails the whole view: a failed batch is retried file by file,
/// and a file that still fails counts as empty (no shingles).
fn normalize_lenient(ws: &Ws, paths: &[PathBuf]) -> Vec<Norm> {
    match normalize_files(Some(ws), paths) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("provenance: normalising {} notebooks failed ({e:#}); retrying one by one", paths.len());
            paths
                .iter()
                .map(|p| {
                    normalize_files(Some(ws), std::slice::from_ref(p)).ok().and_then(|v| v.into_iter().next()).unwrap_or_else(|| Norm { error: Some(format!("normaliser failed on {}", p.display())), ..Default::default() })
                })
                .collect()
        }
    }
}

fn template_texts() -> Vec<&'static str> {
    vec![TEMPLATE_SOLUTION, crate::kernel::KIT_SRC, crate::kernel::RUN_LOCAL]
}

/// Normalised significant code line (whitespace collapsed, trailing comment dropped). Pure.
/// The code-like parts of an idea text: fenced blocks, backtick spans, and lines with code
/// syntax (a call or subscript without a space before the bracket, or a statement keyword).
pub fn code_segments(text: &str) -> String {
    let mut out = String::new();
    let mut in_fence = false;
    let stmt = regex::Regex::new(r"^\s*(def|class|import|from\s+\S+\s+import|for\s+\w+\s+in|while|return|lambda)\b").unwrap();
    let callish = regex::Regex::new(r"\w[\(\[]|\)\.\w|\]\.\w|\w\.\w+\(").unwrap();
    let ticks = regex::Regex::new(r"`([^`\n]{12,})`").unwrap();
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence || stmt.is_match(line) || callish.is_match(line) {
            out.push_str(line);
            out.push('\n');
            continue;
        }
        for c in ticks.captures_iter(line) {
            out.push_str(&c[1]);
            out.push('\n');
        }
    }
    out
}

pub fn code_line(l: &str) -> Option<String> {
    let mut s = String::new();
    let (mut q, mut esc) = (None::<char>, false);
    for c in l.chars() {
        if let Some(qc) = q {
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == qc {
                q = None;
            }
        } else if c == '#' {
            break;
        } else if c == '"' || c == '\'' {
            q = Some(c);
        }
        s.push(c);
    }
    let t = s.split_whitespace().collect::<Vec<_>>().join(" ");
    (t.chars().count() >= 8).then_some(t)
}

fn is_import_line(l: &str) -> bool {
    l.starts_with("import ") || l.starts_with("from ")
}

fn line_windows(lines: &[String]) -> Vec<String> {
    lines
        .windows(IDEA_LINES)
        .filter(|w| !w.iter().all(|l| is_import_line(l)))
        .map(|w| w.join("\n"))
        .collect()
}

impl CorpusView {
    /// Load the corpus (and our own experiments as prior art, except `exclude`).
    pub fn load(ws: &Ws, exclude: Option<&str>) -> Result<Option<CorpusView>> {
        let nbs = corpus::notebooks(ws)?;
        if nbs.is_empty() {
            return Ok(None);
        }
        // Huge embedded blobs (base64/base85 wheels, compressed models in a string) are cut out
        // before normalising (a stripped copy) and the notebook is flagged.
        let mut blobs = vec![];
        let mut srcs = vec![];
        let mut paths: Vec<PathBuf> = vec![];
        for nb in &nbs {
            let src = std::fs::read_to_string(&nb.path).unwrap_or_default();
            if has_blob(&src) {
                let stripped = strip_blobs(&src);
                let d = norm_cache_dir(ws).join("stripped");
                crate::paths::ensure_dir(&d)?;
                let p = d.join(format!("{}.py", nb.name));
                std::fs::write(&p, &stripped)?;
                blobs.push(nb.kref.clone());
                paths.push(p);
                srcs.push(stripped);
            } else {
                paths.push(nb.path.clone());
                srcs.push(src);
            }
        }
        if !blobs.is_empty() {
            eprintln!("provenance: embedded blob(s) cut out of {}", blobs.join(", "));
        }
        let norms = normalize_lenient(ws, &paths);
        let mut v = CorpusView {
            nbs: vec![],
            df: HashMap::new(),
            const_df: HashMap::new(),
            template: HashSet::new(),
            template_consts: HashSet::new(),
            own: vec![],
            line_df: HashMap::new(),
            blobs,
        };
        // Document frequency counts each distinct code once: identical forks are one document.
        let mut seen_sha: HashSet<String> = HashSet::new();
        for ((nb, n), src) in nbs.into_iter().zip(norms).zip(srcs) {
            let sh = shingles(&n);
            let consts = const_set(&n);
            let lines: Vec<String> = src.lines().filter_map(code_line).collect();
            if seen_sha.insert(store::sha256_hex(src.as_bytes())) {
                for h in sh.keys() {
                    *v.df.entry(*h).or_insert(0) += 1;
                }
                for c in &consts {
                    *v.const_df.entry(c.clone()).or_insert(0) += 1;
                }
                let wins: HashSet<String> = line_windows(&lines).into_iter().collect();
                for w in wins {
                    *v.line_df.entry(w).or_insert(0) += 1;
                }
            }
            v.nbs.push(Nb { kref: nb.kref, first_seen: nb.first_seen, sh, consts, lines });
        }
        // Templates are written once to stable files so their normalisation is cached too.
        let tdir = norm_cache_dir(ws).join("templates");
        crate::paths::ensure_dir(&tdir)?;
        let mut tfiles = vec![];
        for (i, t) in template_texts().iter().enumerate() {
            let p = tdir.join(format!("template-{i}.py"));
            if std::fs::read_to_string(&p).ok().as_deref() != Some(*t) {
                std::fs::write(&p, t)?;
            }
            tfiles.push(p);
        }
        for (t, n) in template_texts().into_iter().zip(normalize_files(Some(ws), &tfiles)?) {
            v.template.extend(shingles(&n).into_keys());
            v.template_consts.extend(const_set(&n));
            for w in line_windows(&t.lines().filter_map(code_line).collect::<Vec<_>>()) {
                v.line_df.insert(w, u32::MAX);
            }
        }
        // Prior art: our experiments' solutions, dated by when they started.
        let mut own_files = vec![];
        let mut own_meta = vec![];
        if let Ok(rd) = std::fs::read_dir(ws.work_dir()) {
            for e in rd.flatten() {
                let exp = e.file_name().to_string_lossy().to_string();
                if !exp.starts_with('e') || Some(exp.as_str()) == exclude {
                    continue;
                }
                let sol = e.path().join("solution.py");
                if !sol.exists() {
                    continue;
                }
                let started = crate::step::load_meta(ws, &exp)
                    .ok()
                    .and_then(|m| m.started)
                    .or_else(|| std::fs::metadata(&sol).ok().and_then(|m| m.modified().ok()).map(DateTime::<Utc>::from))
                    .unwrap_or_else(Utc::now);
                own_files.push(sol);
                own_meta.push((exp, started));
            }
        }
        for ((exp, started), n) in own_meta.into_iter().zip(normalize_files(Some(ws), &own_files)?) {
            v.own.push(Own { exp, started, sh: shingles(&n).into_keys().collect(), consts: const_set(&n) });
        }
        Ok(Some(v))
    }

    fn rare(&self, h: &u64) -> bool {
        self.df.get(h).copied().unwrap_or(0) <= RARE_MAX_DF && !self.template.contains(h)
    }

    fn rare_const(&self, c: &str) -> bool {
        self.const_df.get(c).copied().unwrap_or(0) <= RARE_MAX_DF && !self.template_consts.contains(c)
    }

    /// Prior art for notebook `i`: shingles and constants of our experiments started before it was first seen.
    fn prior(&self, i: usize) -> (HashSet<u64>, HashSet<String>) {
        let t = self.nbs[i].first_seen;
        let mut s = HashSet::new();
        let mut c = HashSet::new();
        for o in self.own.iter().filter(|o| o.started < t) {
            s.extend(o.sh.iter().copied());
            c.extend(o.consts.iter().cloned());
        }
        (s, c)
    }

    /// Notebook `i`'s rare shingles (prior art removed).
    fn nb_rare(&self, i: usize, prior: &HashSet<u64>) -> HashSet<u64> {
        self.nbs[i].sh.keys().filter(|h| self.rare(h) && !prior.contains(h)).copied().collect()
    }

    #[allow(dead_code)]
    pub fn own_exps(&self) -> Vec<String> {
        self.own.iter().map(|o| o.exp.clone()).collect()
    }
}

/// Which trigger fired.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Trigger {
    Containment,
    Coverage,
    Constants,
}

/// One refusal, with the evidence (kept for tests and the event log; the message has no numbers).
#[derive(Clone, Debug)]
pub struct Refusal {
    pub notebook: String,
    pub triggers: Vec<Trigger>,
    pub shared: usize,
    pub sol_rare: usize,
    pub nb_rare: usize,
    pub shared_consts: usize,
    pub message: String,
}

/// Merge lines into ranges and name the functions they fall in. Pure.
pub fn describe_lines(file: &str, lines: &HashSet<u32>, funcs: &[(String, u32, u32)]) -> String {
    let mut v: Vec<u32> = lines.iter().copied().collect();
    v.sort();
    let mut ranges: Vec<(u32, u32)> = vec![];
    for l in v {
        match ranges.last_mut() {
            Some(r) if l <= r.1 + 1 => r.1 = l,
            _ => ranges.push((l, l)),
        }
    }
    let mut parts: Vec<String> = vec![];
    for (a, b) in ranges {
        let lr = if a == b { format!("line {a}") } else { format!("lines {a}-{b}") };
        let names: Vec<String> = funcs.iter().filter(|f| f.1 <= b && a <= f.2.max(f.1)).take(3).map(|f| format!("`{}`", f.0)).collect();
        parts.push(if names.is_empty() { lr } else { format!("{lr} ({})", names.join(", ")) });
        if parts.len() >= 8 {
            parts.push("…".into());
            break;
        }
    }
    format!("{file}: {}", parts.join(", "))
}

/// Files the experiment ships: `solution.py` plus local modules it imports from its folder.
pub fn shipped_files(solution: &Path) -> Vec<PathBuf> {
    let mut out = vec![solution.to_path_buf()];
    let Some(dir) = solution.parent() else { return out };
    let src = std::fs::read_to_string(solution).unwrap_or_default();
    let re = regex::Regex::new(r"(?m)^\s*(?:from\s+([A-Za-z_]\w*)|import\s+([A-Za-z_][\w, ]*))").unwrap();
    for c in re.captures_iter(&src) {
        let names: Vec<String> = match (c.get(1), c.get(2)) {
            (Some(m), _) => vec![m.as_str().to_string()],
            (_, Some(m)) => m.as_str().split(',').filter_map(|p| p.split_whitespace().next().map(String::from)).collect(),
            _ => vec![],
        };
        for n in names {
            let p = dir.join(format!("{n}.py"));
            if n != "hk" && p.exists() && !out.contains(&p) {
                out.push(p);
            }
        }
    }
    out
}

/// Check files against a loaded corpus. Returns the worst refusal, if any. Pure given the view.
pub fn check_against(view: &CorpusView, files: &[(String, Norm)]) -> Option<Refusal> {
    // Per-file shingles and the union.
    let per: Vec<(String, HashMap<u64, (u32, u32)>, &Norm)> = files.iter().map(|(f, n)| (f.clone(), shingles(n), n)).collect();
    let mut union_rare: HashSet<u64> = HashSet::new();
    let mut sol_consts: HashMap<String, (String, u32)> = HashMap::new();
    for (f, sh, n) in &per {
        union_rare.extend(sh.keys().filter(|h| view.rare(h)).copied());
        for (c, l) in &n.consts {
            sol_consts.entry(c.clone()).or_insert((f.clone(), *l));
        }
    }
    let mut best: Option<(usize, Refusal)> = None;
    for i in 0..view.nbs.len() {
        let (prior, prior_c) = view.prior(i);
        let r_n = view.nb_rare(i, &prior);
        let shared: HashSet<u64> = union_rare.intersection(&r_n).copied().collect();
        let mut triggers = vec![];
        // A: on the union and on each file alone.
        let contain = |s: usize, of: usize| of > 0 && s >= CONTAIN_MIN && s as f64 >= CONTAIN_FRAC * of as f64;
        if contain(shared.len(), union_rare.len())
            || per.iter().any(|(_, sh, _)| {
                let fr: Vec<&u64> = sh.keys().filter(|h| view.rare(h)).collect();
                let s = fr.iter().filter(|h| r_n.contains(h)).count();
                contain(s, fr.len())
            })
        {
            triggers.push(Trigger::Containment);
        }
        if !r_n.is_empty() && shared.len() >= COVER_MIN && shared.len() as f64 >= COVER_FRAC * r_n.len() as f64 {
            triggers.push(Trigger::Coverage);
        }
        let nb = &view.nbs[i];
        let shared_c: Vec<(&String, &(String, u32))> =
            sol_consts.iter().filter(|(c, _)| nb.consts.contains(*c) && view.rare_const(c) && !prior_c.contains(*c)).collect();
        if shared_c.len() >= CONST_MIN {
            triggers.push(Trigger::Constants);
        }
        if triggers.is_empty() {
            continue;
        }
        // Evidence: lines of each file covered by shared shingles; constant lines.
        let mut where_: Vec<String> = vec![];
        for (f, sh, n) in &per {
            let mut lines = HashSet::new();
            for (h, (a, b)) in sh {
                if shared.contains(h) {
                    lines.extend(*a..=*b);
                }
            }
            if !lines.is_empty() && triggers.iter().any(|t| *t != Trigger::Constants) {
                where_.push(describe_lines(f, &lines, &n.funcs));
            }
        }
        if triggers.contains(&Trigger::Constants) {
            let mut by_file: HashMap<&str, HashSet<u32>> = HashMap::new();
            for (_, (f, l)) in &shared_c {
                by_file.entry(f.as_str()).or_default().insert(*l);
            }
            for (f, ls) in by_file {
                let funcs = per.iter().find(|p| p.0 == f).map(|p| p.2.funcs.clone()).unwrap_or_default();
                where_.push(format!("tuned constants or regexes identical to the notebook's at {}", describe_lines(f, &ls, &funcs)));
            }
        }
        let message = format!(
            "this experiment reproduces public notebook `{}` in {}. Public notebooks are a source of ideas, not a \
             codebase: their public-LB scores are mostly tuned to noise. Rewrite those parts from the underlying idea, \
             in your own structure, with values you chose and validated yourself. A second provenance refusal drops \
             this experiment.",
            nb.kref,
            where_.join("; ")
        );
        let score = shared.len() + 20 * shared_c.len();
        let r = Refusal { notebook: nb.kref.clone(), triggers, shared: shared.len(), sol_rare: union_rare.len(), nb_rare: r_n.len(), shared_consts: shared_c.len(), message };
        if best.as_ref().map(|b| score > b.0).unwrap_or(true) {
            best = Some((score, r));
        }
    }
    best.map(|b| b.1)
}

/// Compare an experiment's shipped files with the corpus. The caller decides by policy: refusal
/// (IdeasOnly) or attribution note (EnsembleAllowed).
pub fn check_detail(ws: &Ws, solution: &Path) -> Result<Option<Refusal>> {
    let exp = solution.parent().and_then(|p| p.file_name()).map(|s| s.to_string_lossy().to_string());
    let Some(view) = CorpusView::load(ws, exp.as_deref())? else { return Ok(None) };
    let files = shipped_files(solution);
    let norms = normalize_files(None, &files)?;
    let named: Vec<(String, Norm)> = files
        .iter()
        .zip(norms)
        .map(|(f, n)| (f.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default(), n))
        .collect();
    Ok(check_against(&view, &named))
}

/// Idea text check: ≥ IDEA_LINES consecutive code lines, or ≥ IDEA_RARE_MIN rare shingles, from
/// one corpus notebook. Returns the refusal reason.
pub fn check_idea_text(ws: &Ws, text: &str) -> Result<Option<String>> {
    let Some(view) = CorpusView::load(ws, None)? else { return Ok(None) };
    Ok(idea_against(&view, text)?)
}

pub fn idea_against(view: &CorpusView, text: &str) -> Result<Option<String>> {
    let ilines: Vec<String> = text.lines().filter_map(code_line).collect();
    let iwins: Vec<String> = line_windows(&ilines);
    for nb in &view.nbs {
        let nwins: HashSet<String> = line_windows(&nb.lines).into_iter().collect();
        if let Some(w) = iwins.iter().find(|w| nwins.contains(*w) && view.line_df.get(*w).copied().unwrap_or(0) <= RARE_MAX_DF) {
            let first = w.lines().next().unwrap_or("");
            return Ok(Some(format!(
                "the idea pastes {IDEA_LINES}+ consecutive code lines from public notebook `{}` (starting `{}`): describe the \
                 mechanism in words; ideas never carry public code",
                nb.kref,
                first.chars().take(60).collect::<String>()
            )));
        }
    }
    // Shingle check on code-like segments only: prose pushed through the code normaliser turns
    // into ID/NUM runs that spuriously match notebooks (seen live: feature lists in prose).
    let code = code_segments(text);
    if code.trim().is_empty() {
        return Ok(None);
    }
    let n = normalize_str(&code, true)?;
    let sh: HashSet<u64> = shingles(&n).into_keys().filter(|h| view.rare(h)).collect();
    if sh.is_empty() {
        return Ok(None);
    }
    for i in 0..view.nbs.len() {
        let r_n = view.nb_rare(i, &HashSet::new());
        if sh.intersection(&r_n).count() >= IDEA_RARE_MIN {
            return Ok(Some(format!(
                "the idea reproduces code from public notebook `{}`: describe the mechanism in words; ideas never carry public code",
                view.nbs[i].kref
            )));
        }
    }
    Ok(None)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A distinctive public notebook (feature engineering + tuned params + regex).
    pub const PUBLIC: &str = r#"
import pandas as pd, numpy as np
import lightgbm as lgb
from sklearn.model_selection import StratifiedKFold

def add_features(df):
    df['Title'] = df['Name'].str.extract(r' ([A-Za-z]+)\.', expand=False)
    df['Title'] = df['Title'].replace(['Lady', 'Countess', 'Capt', 'Col', 'Don', 'Dr', 'Major', 'Rev', 'Sir'], 'Rare')
    df['FamilySize'] = df['SibSp'] + df['Parch'] + 1
    df['IsAlone'] = (df['FamilySize'] == 1).astype(int)
    df['Fare'] = df['Fare'].fillna(df['Fare'].median())
    df['FarePerPerson'] = df['Fare'] / df['FamilySize']
    df['Age'] = df.groupby(['Pclass', 'Title'])['Age'].transform(lambda s: s.fillna(s.median()))
    df['AgeBin'] = pd.cut(df['Age'], bins=[0, 12, 20, 40, 120], labels=False)
    df['Deck'] = df['Cabin'].fillna('U').str[0]
    df['TicketPrefix'] = df['Ticket'].str.replace(r'[\./]', '', regex=True).str.extract(r'^([A-Za-z]+)', expand=False).fillna('NONE')
    df['TicketFreq'] = df.groupby('Ticket')['Ticket'].transform('count')
    df['NameLen'] = df['Name'].str.len()
    for c in ['Sex', 'Embarked', 'Title', 'Deck', 'TicketPrefix']:
        df[c] = df[c].astype('category').cat.codes
    return df

PARAMS = {'objective': 'binary', 'learning_rate': 0.0137, 'num_leaves': 23, 'max_depth': 7,
          'feature_fraction': 0.6731, 'bagging_fraction': 0.8193, 'bagging_freq': 3,
          'min_child_samples': 17, 'lambda_l1': 0.4127, 'lambda_l2': 1.9341, 'verbose': -1}

def train_cv(train, feats, target, n_splits=5):
    skf = StratifiedKFold(n_splits=n_splits, shuffle=True, random_state=2021)
    oof = np.zeros(len(train))
    models = []
    for tr, va in skf.split(train, train[target]):
        dtr = lgb.Dataset(train.iloc[tr][feats], train.iloc[tr][target])
        dva = lgb.Dataset(train.iloc[va][feats], train.iloc[va][target])
        m = lgb.train(PARAMS, dtr, num_boost_round=3172, valid_sets=[dva], callbacks=[lgb.early_stopping(211, verbose=False)])
        oof[va] = m.predict(train.iloc[va][feats], num_iteration=m.best_iteration)
        models.append(m)
    return models, oof

train = pd.read_csv('../input/titanic/train.csv')
test = pd.read_csv('../input/titanic/test.csv')
train = add_features(train)
test = add_features(test)
FEATS = ['Pclass', 'Sex', 'Age', 'Fare', 'Embarked', 'Title', 'FamilySize', 'IsAlone', 'FarePerPerson', 'AgeBin', 'Deck', 'TicketPrefix', 'TicketFreq', 'NameLen']
models, oof = train_cv(train, FEATS, 'Survived')
pred = np.mean([m.predict(test[FEATS]) for m in models], axis=0)
pd.DataFrame({'PassengerId': test['PassengerId'], 'Survived': (pred > 0.5).astype(int)}).to_csv('submission.csv', index=False)
"#;

    /// Another, unrelated public notebook (so df counts mean something).
    pub const PUBLIC2: &str = r#"
import pandas as pd
from sklearn.ensemble import RandomForestClassifier
train = pd.read_csv('../input/titanic/train.csv')
test = pd.read_csv('../input/titanic/test.csv')
y = train['Survived']
features = ['Pclass', 'Sex', 'SibSp', 'Parch']
X = pd.get_dummies(train[features])
X_test = pd.get_dummies(test[features])
model = RandomForestClassifier(n_estimators=100, max_depth=5, random_state=1)
model.fit(X, y)
predictions = model.predict(X_test)
output = pd.DataFrame({'PassengerId': test.PassengerId, 'Survived': predictions})
output.to_csv('submission.csv', index=False)
"#;

    /// The copy: renamed variables, comments added, wrapped in fit/predict.
    pub fn copied_solution() -> String {
        let body = PUBLIC
            .split("train = pd.read_csv")
            .next()
            .unwrap()
            .replace("df", "frame")
            .replace("add_features", "make_feats")
            .replace("oof", "out_of_fold")
            .replace("models", "boosters")
            .replace("def train_cv", "# cross-validated training\ndef run_folds");
        format!(
            "import hk\n{body}\nFEATS = ['Pclass', 'Sex', 'Age', 'Fare', 'Embarked', 'Title', 'FamilySize', 'IsAlone', 'FarePerPerson', 'AgeBin', 'Deck', 'TicketPrefix', 'TicketFreq', 'NameLen']\n\
             def fit(train, unlabeled):\n    tr = make_feats(train.copy())\n    boosters, _ = run_folds(tr, FEATS, hk.TARGET_COLS[0])\n    return boosters\n\
             def predict(boosters, X):\n    X = make_feats(X.copy())\n    return (np.mean([b.predict(X[FEATS]) for b in boosters], axis=0) > 0.5).astype(int)\n"
        )
    }

    pub const ORIGINAL: &str = r#"
import hk
import numpy as np
import pandas as pd
from sklearn.linear_model import LogisticRegression

def _prep(frame):
    out = pd.DataFrame(index=frame.index)
    out["female"] = (frame["Sex"] == "female").astype(float)
    out["child"] = frame["Name"].str.contains("Master").astype(float)
    out["group"] = frame["Ticket"].map(frame["Ticket"].value_counts()).fillna(1)
    out["cls"] = frame["Pclass"].astype(float)
    out["logfare"] = np.log1p(frame["Fare"].fillna(0))
    return out

def fit(train, unlabeled):
    X = _prep(train)
    m = LogisticRegression(C=0.3, max_iter=500)
    return m.fit(X, train[hk.TARGET_COLS[0]])

def predict(model, features):
    return model.predict(_prep(features))
"#;

    pub fn fake_corpus(ws: &Ws, first_seen: DateTime<Utc>) {
        let mut idx = vec![];
        std::fs::create_dir_all(corpus::kernels_dir(ws)).unwrap();
        let p3 = PUBLIC2.replace("RandomForestClassifier", "ExtraTreesClassifier");
        let p4 = PUBLIC2.replace("RandomForestClassifier", "GradientBoostingClassifier").replace("max_depth=5", "max_depth=3");
        for (r, code) in [("pub/titanic-lgbm-top", PUBLIC), ("pub2/titanic-rf", PUBLIC2), ("pub3/titanic-et", p3.as_str()), ("pub4/titanic-gb", p4.as_str())] {
            let name = corpus::name_for(r);
            std::fs::write(corpus::kernels_dir(ws).join(format!("{name}.txt")), code).unwrap();
            idx.push(corpus::CorpusEntry { kref: r.into(), name, first_seen, ..Default::default() });
        }
        store::save_json(&corpus::kernels_dir(ws).join("index.json"), &idx).unwrap();
    }

    fn ws() -> (tempfile::TempDir, Ws) {
        let d = tempfile::tempdir().unwrap();
        let ws = Ws { slug: "p".into(), root: d.path().to_path_buf() };
        std::fs::create_dir_all(ws.work_dir()).unwrap();
        std::fs::create_dir_all(ws.jobs_dir()).unwrap();
        (d, ws)
    }

    fn write_exp(ws: &Ws, exp: &str, code: &str) -> PathBuf {
        let d = ws.exp_dir(exp);
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("solution.py");
        std::fs::write(&p, code).unwrap();
        p
    }

    #[test]
    fn normalisation_strips_and_keeps_library_names() {
        let n = normalize_str("import lightgbm as lgb\n# comment lgb.train\nx = lgb.train({'a': 0.0137}, d, num_boost_round=3172)  # tail\ns = \"hello\"\n", false).unwrap();
        let toks: Vec<&str> = n.toks.iter().map(|t| t.0.as_str()).collect();
        assert_eq!(
            toks,
            vec!["import", "lightgbm", "as", "lightgbm", "ID", "=", "lightgbm", ".", "train", "(", "{", "STR", ":", "NUM", "}", ",", "ID", ",", "num_boost_round", "=", "NUM", ")", "ID", "=", "STR"]
        );
        let c: Vec<&str> = n.consts.iter().map(|c| c.0.as_str()).collect();
        assert_eq!(c, vec!["n:0.0137", "n:3172"]);
        // Round numbers and seeds are not "tuned constants"; regexes are.
        let n = normalize_str("a = [0.05, 31, 1000, 0.8, 2021, 1024, 5]\nb = r'^([A-Za-z]+)\\.'\nc = 'Survived'\n", false).unwrap();
        let c: Vec<&str> = n.consts.iter().map(|c| c.0.as_str()).collect();
        assert_eq!(c, vec!["s:^([A-Za-z]+)\\."]);
        // Renaming a variable does not change the normalised stream.
        let a = normalize_str("def f(df):\n    df['x'] = df['y'] + 1\n    return df\n", false).unwrap();
        let b = normalize_str("def g(frame):\n    frame['x'] = frame['y'] + 1\n    return frame\n", false).unwrap();
        assert_eq!(a.toks.iter().map(|t| &t.0).collect::<Vec<_>>(), b.toks.iter().map(|t| &t.0).collect::<Vec<_>>());
        assert_eq!(a.funcs[0].0, "f");
        assert_eq!(shingles(&a).len(), a.toks.len() - K + 1);
        // Notebook magics and broken code don't crash it.
        let n = normalize_str("!pip install x\n%matplotlib inline\nx = (1,\n", false).unwrap();
        assert!(n.error.is_none());
    }

    #[test]
    fn copy_refused_original_accepted() {
        let (_d, ws) = ws();
        fake_corpus(&ws, Utc::now());
        let p = write_exp(&ws, "e0002", &copied_solution());
        let r = check_detail(&ws, &p).unwrap().expect("copy refused");
        assert_eq!(r.notebook, "pub/titanic-lgbm-top");
        assert!(r.triggers.contains(&Trigger::Containment), "{r:?}");
        assert!(r.triggers.contains(&Trigger::Coverage), "{r:?}");
        assert!(r.triggers.contains(&Trigger::Constants), "{r:?}");
        // The message names functions / lines, never a percentage or a count.
        assert!(r.message.contains("`make_feats`") && r.message.contains("lines"), "{}", r.message);
        assert!(!r.message.contains('%'), "{}", r.message);
        let p = write_exp(&ws, "e0003", ORIGINAL);
        assert!(check_detail(&ws, &p).unwrap().is_none());
    }

    #[test]
    fn padded_copy_caught_by_coverage() {
        let (_d, ws) = ws();
        fake_corpus(&ws, Utc::now());
        // Copy plus a lot of original padding: containment drops, coverage still catches it.
        let fs = ["sqrt", "log1p", "exp", "abs", "sign", "tanh", "cumsum", "diff", "sort", "argsort", "median", "mean", "std", "var", "max", "min", "ptp", "round", "floor", "ceil"];
        let mut pad = String::from("def _pad(a, b):\n    out = {}\n");
        let ops = ["*", "+", "-", "/"];
        let mut n = 0;
        'outer: for (i, f1) in fs.iter().enumerate() {
            for (j, f2) in fs.iter().enumerate().skip(i + 1) {
                for f3 in fs.iter().skip(j + 1).step_by(3) {
                    let (o1, o2) = (ops[n % 4], ops[(n / 4) % 4]);
                    pad.push_str(&format!("    out['{f1}_{f2}_{f3}'] = np.{f1}(a) {o1} np.{f2}(b) {o2} np.{f3}(a)\n"));
                    n += 1;
                    if n >= 400 {
                        break 'outer;
                    }
                }
            }
        }
        pad.push_str("    return out\n");
        let p = write_exp(&ws, "e0002", &format!("{}\n{pad}", copied_solution()));
        let r = check_detail(&ws, &p).unwrap().expect("padded copy refused");
        assert!(r.triggers.contains(&Trigger::Coverage), "{r:?}");
        assert!(!r.triggers.contains(&Trigger::Containment), "padding should dilute containment: {r:?}");
    }

    #[test]
    fn constants_trigger_alone() {
        let (_d, ws) = ws();
        fake_corpus(&ws, Utc::now());
        let own = "import hk\nimport lightgbm as lgb\n\ndef fit(train, unlabeled):\n    cfg = dict(objective='binary', learning_rate=0.0137, num_leaves=23,\n               feature_fraction=0.6731, bagging_fraction=0.8193, lambda_l1=0.4127, lambda_l2=1.9341)\n    X = train.drop(columns=hk.TARGET_COLS)\n    return lgb.train(cfg, lgb.Dataset(X, train[hk.TARGET_COLS[0]]), 500)\n\ndef predict(model, features):\n    return model.predict(features)\n";
        let p = write_exp(&ws, "e0002", own);
        let r = check_detail(&ws, &p).unwrap().expect("tuned constants refused");
        assert_eq!(r.triggers, vec![Trigger::Constants], "{r:?}");
        assert!(r.message.contains("tuned constants") && r.message.contains("line"), "{}", r.message);
    }

    #[test]
    fn false_positives_boilerplate_standard_params_short_trick() {
        let (_d, ws) = ws();
        fake_corpus(&ws, Utc::now());
        // Boilerplate shared by both notebooks + standard LightGBM params + the well-known
        // Title-extraction trick (one line): none of it is a copy.
        let sol = r#"
import hk
import numpy as np
import pandas as pd
import lightgbm as lgb

def _feats(t):
    o = pd.DataFrame(index=t.index)
    o["title"] = t["Name"].str.extract(r' ([A-Za-z]+)\.', expand=False).fillna("none").astype("category").cat.codes
    o["sex"] = (t["Sex"] == "male").astype(int)
    o["fam"] = t["SibSp"] + t["Parch"] + 1
    o["fare"] = t["Fare"].fillna(0)
    return o

def fit(train, unlabeled):
    params = {'objective': 'binary', 'learning_rate': 0.05, 'num_leaves': 31, 'feature_fraction': 0.8,
              'bagging_fraction': 0.8, 'bagging_freq': 5, 'min_child_samples': 20, 'verbose': -1}
    y = train[hk.TARGET_COLS[0]]
    return lgb.train(params, lgb.Dataset(_feats(train), y), num_boost_round=400)

def predict(model, features):
    return (model.predict(_feats(features)) > 0.5).astype(int)
"#;
        let p = write_exp(&ws, "e0002", sol);
        assert!(check_detail(&ws, &p).unwrap().is_none());
        // Pure template code is never evidence.
        let p = write_exp(&ws, "e0003", TEMPLATE_SOLUTION);
        assert!(check_detail(&ws, &p).unwrap().is_none());
    }

    #[test]
    fn prior_art_excludes_our_older_code() {
        let (_d, ws) = ws();
        // Our e0001 had this code before the notebook was first seen (the notebook copied us,
        // or we got there first): a child of e0001 is not refused.
        write_exp(&ws, "e0001", &copied_solution());
        let meta = |t: DateTime<Utc>| {
            std::fs::create_dir_all(ws.jobs_dir().join("e0001")).unwrap();
            store::save_json(&ws.jobs_dir().join("e0001").join("meta.json"), &crate::model::ExpMeta { exp: "e0001".into(), started: Some(t), ..Default::default() }).unwrap();
        };
        meta(Utc::now() - chrono::Duration::days(3));
        fake_corpus(&ws, Utc::now() - chrono::Duration::days(1));
        let p = write_exp(&ws, "e0005", &copied_solution());
        assert!(check_detail(&ws, &p).unwrap().is_none(), "prior art must not count");
        // If e0001 had started after the notebook was cached, the same code is refused.
        meta(Utc::now());
        assert!(check_detail(&ws, &p).unwrap().is_some());
    }

    #[test]
    fn shipped_files_include_local_modules() {
        let (_d, ws) = ws();
        fake_corpus(&ws, Utc::now());
        let d = ws.exp_dir("e0002");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("feats.py"), copied_solution()).unwrap();
        let p = d.join("solution.py");
        std::fs::write(&p, "import hk\nimport feats\nfrom feats import make_feats\n\ndef fit(train, unlabeled):\n    return feats.fit(train, unlabeled)\n\ndef predict(m, X):\n    return feats.predict(m, X)\n").unwrap();
        assert_eq!(shipped_files(&p).len(), 2);
        let r = check_detail(&ws, &p).unwrap().expect("copy hidden in a helper module is refused");
        assert!(r.message.contains("feats.py"), "{}", r.message);
    }

    #[test]
    fn idea_prose_is_not_code() {
        let prose = "Rescue rule for adult males: fit an L2 logistic regression on males only (non-Master). Inputs are Pclass, Age, Fare per person, cabin-known, and the survival rate of labeled adult males on the same ticket (leave-self-out). Flip to 'live' only when p > a threshold picked in inner CV (search range 0.5-0.7).";
        assert_eq!(code_segments(prose).trim(), "");
        let mixed = "Use this:\n```\ndf['Title'] = df['Name'].str.extract(r' ([A-Za-z]+)')\n```\nand `df.groupby('Ticket')['Ticket'].transform('count')` too";
        let c = code_segments(mixed);
        assert!(c.contains("df['Title']") && c.contains("transform('count')"), "{c}");
    }

    #[test]
    fn idea_text_check() {
        let (_d, ws) = ws();
        fake_corpus(&ws, Utc::now());
        let pasted = "Port this feature block:\n    df['FarePerPerson'] = df['Fare'] / df['FamilySize']\n    df['Age'] = df.groupby(['Pclass', 'Title'])['Age'].transform(lambda s: s.fillna(s.median()))\n    df['AgeBin'] = pd.cut(df['Age'], bins=[0, 12, 20, 40, 120], labels=False)\n";
        let r = check_idea_text(&ws, pasted).unwrap().expect("3 consecutive lines refused");
        assert!(r.contains("pub/titanic-lgbm-top"), "{r}");
        // Rare shingles inline (not 3 whole lines): renamed but structurally the same code.
        let inline = "Use `x['TicketPrefix'] = x['Ticket'].str.replace(r'[\\./]', '', regex=True).str.extract(r'^([A-Za-z]+)', expand=False).fillna('NONE')` and tune.";
        let r = check_idea_text(&ws, inline).unwrap().expect("rare shingles refused");
        assert!(r.contains("pub/titanic-lgbm-top"), "{r}");
        // Plain-language ideas pass, including ones naming the same mechanism.
        let ok = "Extract the honorific title from the passenger name, group rare titles, and impute age by class and title; the mechanism is that titles encode age and status.";
        assert!(check_idea_text(&ws, ok).unwrap().is_none());
        // Boilerplate lines shared by many notebooks are not a paste.
        let boiler = "train = pd.read_csv('../input/titanic/train.csv')\ntest = pd.read_csv('../input/titanic/test.csv')\ny = train['Survived']\n";
        assert!(check_idea_text(&ws, boiler).unwrap().is_none());
    }

    #[test]
    fn refusal_limit_drops_on_the_second() {
        assert_eq!(refusal_outcome(1, "m"), None);
        let f = refusal_outcome(2, "m").unwrap();
        assert!(is_public_derived(Some(&f)) && f.ends_with(": m"));
        assert!(!is_public_derived(Some("lint: x")) && !is_public_derived(None));
    }

    #[test]
    fn blobs_flagged_and_cut_keeping_lines() {
        let blob = "A".repeat(BLOB_RUN + 10);
        let src = format!("import base64\nw = b'{blob}'\nx = 1\n");
        assert!(has_blob(&src));
        assert!(!has_blob(PUBLIC));
        let s = strip_blobs(&src);
        assert_eq!(s, "import base64\nw = BLOB\nx = 1\n");
        assert_eq!(s.lines().count(), src.lines().count());
        assert_eq!(strip_blobs("a  b\n\tc"), "a  b\n\tc");
    }

    #[test]
    fn identical_forks_count_once_in_document_frequency() {
        let (_d, ws) = ws();
        std::fs::create_dir_all(corpus::kernels_dir(&ws)).unwrap();
        let mut idx = vec![];
        for r in ["pub/a-orig", "fork1/a-copy", "fork2/a-copy"] {
            let name = corpus::name_for(r);
            std::fs::write(corpus::kernels_dir(&ws).join(format!("{name}.txt")), PUBLIC).unwrap();
            idx.push(corpus::CorpusEntry { kref: r.into(), name, first_seen: Utc::now(), ..Default::default() });
        }
        store::save_json(&corpus::kernels_dir(&ws).join("index.json"), &idx).unwrap();
        let v = CorpusView::load(&ws, None).unwrap().unwrap();
        assert_eq!(v.nbs.len(), 3);
        assert!(!v.df.is_empty() && v.df.values().all(|&n| n == 1), "three identical copies are one document");
        assert!(v.blobs.is_empty());
    }

    #[test]
    fn describe_lines_merges_ranges() {
        let f = vec![("feat".to_string(), 3u32, 9u32)];
        let s: HashSet<u32> = [4, 5, 6, 12, 13].into_iter().collect();
        assert_eq!(describe_lines("solution.py", &s, &f), "solution.py: lines 4-6 (`feat`), lines 12-13");
    }
}
