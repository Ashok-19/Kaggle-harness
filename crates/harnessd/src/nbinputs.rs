//! Public notebook inputs: an idea that reproduces (or builds on) a public notebook of the corpus
//! gets that notebook's declared inputs (datasets, notebook outputs, models, other competitions)
//! attached to its experiment kernels, once the user allows them.
//!
//! - `resolve` finds the corpus notebooks an idea refers to (an explicit ref, a Kaggle URL, the
//!   corpus code file, or "the strongest / top N public notebook(s)").
//! - `prepare` (each loop tick, before selection) reads the declared sources of notebooks whose
//!   index row predates them, and opens ONE `notebook_inputs` gate per notebook and input set
//!   that is not on `Comp.allowed_sources` yet. Never twice for the same notebook + set.
//! - `held` keeps such an idea out of dispatch while its gate is open or not opened yet
//!   (`ideas::dispatchable`); other ideas keep dispatching.
//! - Approve adds the inputs to `allowed_sources` (`approve`); reject lets the idea run without
//!   them, and its brief says so (`on_rejected`, `assess`).
//! - `step::new_exp` stores the attached inputs in the experiment's meta (`ExpMeta.public_inputs`,
//!   inherited by children, reruns and reseeds); every experiment, refit and package kernel of
//!   that experiment attaches them (`attach`), and the ledger row lists them.

use crate::corpus::{self, CorpusEntry};
use crate::kjobs::JobSpec;
use crate::model::*;
use crate::ops;
use crate::paths::Ws;
use anyhow::{Context, Result};
use regex::Regex;
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub const GATE_KIND: &str = "notebook_inputs";
/// Notebooks one idea can pull inputs from.
pub const MAX_NOTEBOOKS: usize = 4;
/// Reads of an unknown notebook's sources before the idea runs without them.
pub const MAX_SOURCE_TRIES: u32 = 3;
/// `kernels pull` calls per tick for unknown sources (local is light).
pub const MAX_PULLS_PER_TICK: usize = 3;

/// A notebook's ref as written in an idea: `owner/slug`, `kaggle:owner/slug`, a kaggle.com/code
/// URL. Lower case, trailing punctuation removed. Pure.
fn norm_token(raw: &str) -> String {
    let t = raw.trim_matches(|c: char| matches!(c, '.' | ',' | ';' | ':' | '!' | '?' | '`' | '*' | '"' | '\'' | '(' | ')' | '[' | ']' | '<' | '>')).to_lowercase();
    let mut t = t.as_str();
    for p in ["https://", "http://", "www.", "kaggle.com/code/", "kaggle.com/", "kaggle:"] {
        t = t.strip_prefix(p).unwrap_or(t);
    }
    // owner/slug/notebook, owner/slug?scriptVersionId=...
    let t = t.split(['?', '#']).next().unwrap_or("");
    let mut parts = t.split('/').filter(|p| !p.is_empty());
    match (parts.next(), parts.next()) {
        (Some(a), Some(b)) => format!("{a}/{b}"),
        _ => t.to_string(),
    }
}

/// How many "strongest / top N public notebooks" an idea speaks of, when it names none. Pure.
pub fn generic_count(text: &str) -> Option<usize> {
    let t = text.to_lowercase();
    let range = Regex::new(r"\btop\s+(\d+)(?:\s*(?:-|–|to)\s*(\d+))?\s+(?:[a-z]+\s+){0,2}public\s+(?:notebooks|kernels)").expect("regex");
    if let Some(c) = range.captures(&t) {
        let n = c.get(2).or_else(|| c.get(1)).and_then(|m| m.as_str().parse::<usize>().ok()).unwrap_or(1);
        return Some(n.clamp(1, MAX_NOTEBOOKS));
    }
    let one = Regex::new(r"\b(?:strongest|best|top|leading|highest[- ]scoring|top[- ]scoring)\s+(?:[a-z0-9.+-]+\s+){0,3}public\s+(?:notebook|kernel)").expect("regex");
    one.is_match(&t).then_some(1)
}

/// The strongest `n` notebooks of the corpus: by the list's score rank, else by votes. Identical
/// forks are skipped. Pure.
fn strongest(idx: &[CorpusEntry], n: usize) -> Vec<CorpusEntry> {
    let mut by_score: Vec<&CorpusEntry> = idx.iter().filter(|e| e.score_rank.is_some() && e.fork_of.is_none()).collect();
    by_score.sort_by_key(|e| e.score_rank);
    if by_score.is_empty() {
        by_score = idx.iter().filter(|e| e.vote_rank.is_some() && e.fork_of.is_none()).collect();
        by_score.sort_by_key(|e| e.vote_rank);
    }
    by_score.into_iter().take(n).cloned().collect()
}

/// The corpus notebooks an idea refers to: refs (`kaggle:owner/slug`, `owner/slug`, URLs) and
/// notebook refs or corpus code files (`intel/kernels/<name>.txt`) in its text; with none, "the
/// strongest public notebook" / "the top N public notebooks" by the corpus' score rank. At most
/// `MAX_NOTEBOOKS`, in the order named. Pure.
pub fn resolve(d: &IdeaDraft, idx: &[CorpusEntry]) -> Vec<CorpusEntry> {
    if idx.is_empty() {
        return vec![];
    }
    let mut out: Vec<CorpusEntry> = vec![];
    let text = format!("{}\n{}", d.text, d.mechanism);
    let words = d.refs.iter().map(String::as_str).chain(text.split(|c: char| c.is_whitespace()));
    for w in words {
        let tok = norm_token(w);
        let file = w.rsplit('/').next().unwrap_or("").trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-' && c != '.');
        let stem = file.strip_suffix(".txt");
        let hit = idx.iter().find(|e| e.kref.to_lowercase() == tok || (w.contains("kernels/") && stem == Some(e.name.as_str())));
        if let Some(e) = hit {
            if !out.iter().any(|o| o.kref == e.kref) {
                out.push(e.clone());
            }
        }
    }
    if out.is_empty() {
        if let Some(n) = generic_count(&text) {
            out = strongest(idx, n);
        }
    }
    out.truncate(MAX_NOTEBOOKS);
    out
}

/// A notebook's declared inputs with their kind; the competition itself is left out. Pure.
pub fn declared_inputs(e: &CorpusEntry, competition: &str) -> Vec<(String, SourceKind)> {
    let mut v: Vec<(String, SourceKind)> = vec![];
    let mut add = |r: &String, k: SourceKind| {
        if !r.is_empty() && !v.iter().any(|(x, _)| x == r) {
            v.push((r.clone(), k));
        }
    };
    e.dataset_sources.iter().for_each(|r| add(r, SourceKind::Dataset));
    e.kernel_sources.iter().for_each(|r| add(r, SourceKind::Kernel));
    e.model_sources.iter().for_each(|r| add(r, SourceKind::Model));
    e.competition_sources.iter().filter(|c| c.as_str() != competition).for_each(|r| add(r, SourceKind::Competition));
    v
}

/// The plain word for a source kind (gate cards, briefs).
/// The `kind:` prefix `parse_ref` reads back. Pure.
pub fn kind_tag(k: SourceKind) -> &'static str {
    match k {
        SourceKind::Dataset => "dataset",
        SourceKind::Kernel => "kernel",
        SourceKind::Model => "model",
        SourceKind::Competition => "competition",
    }
}

pub fn kind_word(k: SourceKind) -> &'static str {
    match k {
        SourceKind::Dataset => "dataset",
        SourceKind::Kernel => "notebook output",
        SourceKind::Model => "model",
        SourceKind::Competition => "competition data",
    }
}

/// The dedup key of a gate: the notebook and its sorted input set. Pure.
pub fn gate_key(notebook: &str, inputs: &[(String, SourceKind)]) -> String {
    let mut v: Vec<String> = inputs.iter().map(|(r, k)| format!("{}:{r}", kind_word(*k))).collect();
    v.sort();
    format!("{notebook}|{}", v.join(","))
}

/// Is `r` of kind `k` on the allowlist (a dataset ref may be listed as a model, as in
/// `kjobs::check_sources`)? Pure.
fn allowed(comp: &Comp, r: &str, k: SourceKind) -> bool {
    comp.allowed_sources.iter().any(|a| a.reference == r && (a.kind == k || (k == SourceKind::Dataset && a.kind == SourceKind::Model)))
}

/// A gate the harness must open: a notebook's inputs that are not allowed yet.
#[derive(Clone, Debug, PartialEq)]
pub struct Need {
    pub notebook: String,
    pub title: String,
    pub name: String,
    pub missing: Vec<(String, SourceKind)>,
    pub key: String,
}

/// Where an idea stands with its notebooks' inputs.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Assessment {
    /// Notebooks the idea refers to.
    pub notebooks: Vec<String>,
    /// Inputs to attach now (on the allowlist).
    pub inputs: Vec<PublicInput>,
    /// Declared inputs that will not be attached, and why (for the brief).
    pub without: Vec<String>,
    /// Gates to open.
    pub needs: Vec<Need>,
    /// Why the idea must wait (an open gate, sources being read, a gate to open).
    pub waiting: Vec<String>,
    /// Notebooks whose sources must be read first.
    pub unknown: Vec<String>,
}

/// Assess an idea against the corpus, the allowlist and the gates. Pure.
pub fn assess(d: &IdeaDraft, comp: &Comp, idx: &[CorpusEntry], gates: &BTreeMap<String, Gate>) -> Assessment {
    let mut a = Assessment::default();
    for e in resolve(d, idx) {
        a.notebooks.push(e.kref.clone());
        // Read before its GPU flag was kept: read the metadata again (the inputs still count).
        if e.sources_at.is_some() && e.enable_gpu.is_none() && e.sources_tries < MAX_SOURCE_TRIES && !a.unknown.contains(&e.kref) {
            a.unknown.push(e.kref.clone());
        }
        if e.sources_at.is_none() {
            if e.sources_tries < MAX_SOURCE_TRIES {
                a.unknown.push(e.kref.clone());
                a.waiting.push(format!("reading the inputs of {}", e.kref));
            } else {
                a.without.push(format!("the inputs of {} could not be read from Kaggle", e.kref));
            }
            continue;
        }
        let decl = declared_inputs(&e, &comp.competition);
        let (ok, missing): (Vec<_>, Vec<_>) = decl.into_iter().partition(|(r, k)| allowed(comp, r, *k));
        for (r, k) in ok {
            if !a.inputs.iter().any(|i| i.reference == r) {
                a.inputs.push(PublicInput { reference: r, kind: k, notebook: e.kref.clone() });
            }
        }
        if missing.is_empty() {
            continue;
        }
        // Inputs already asked about for this notebook keep that answer (an open gate waits;
        // "Run without" or an allow taken back later are not asked again). Only inputs never
        // asked about open a new gate.
        let asked = |r: &str| -> Option<(String, GateStatus)> {
            let mut gs: Vec<&Gate> = gates.values().filter(|g| g.kind == GATE_KIND && !is_superseded(g) && g.data["notebook"].as_str() == Some(e.kref.as_str()) && gate_inputs(g).iter().any(|(x, _)| x == r)).collect();
            gs.sort_by_key(|g| (g.status != GateStatus::Open, std::cmp::Reverse(g.ts)));
            gs.first().map(|g| (g.id.clone(), g.status))
        };
        let mut fresh: Vec<(String, SourceKind)> = vec![];
        let mut by_gate: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
        for (r, k) in missing {
            match asked(&r) {
                Some((id, st)) => by_gate.entry((id, format!("{st:?}"))).or_default().push(format!("{r} ({})", kind_word(k))),
                None => fresh.push((r, k)),
            }
        }
        for ((id, st), list) in by_gate {
            let list = list.join(", ");
            match st.as_str() {
                "Open" => a.waiting.push(format!("waiting for your answer on {id} (inputs of {})", e.kref)),
                "Rejected" => a.without.push(format!("you chose to run without the inputs of {} on {id}: {list}", e.kref)),
                _ => a.without.push(format!("allowed on {id} but no longer on the allowed sources: {list}")),
            }
        }
        if !fresh.is_empty() {
            let key = gate_key(&e.kref, &fresh);
            a.waiting.push(format!("the inputs of {} need your answer", e.kref));
            a.needs.push(Need { notebook: e.kref.clone(), title: e.title.clone(), name: e.name.clone(), missing: fresh, key });
        }
    }
    a
}

fn load(ws: &Ws) -> Option<(Comp, Vec<CorpusEntry>, BTreeMap<String, Gate>)> {
    let idx = corpus::index(ws).ok()?;
    if idx.is_empty() {
        return None;
    }
    Some((ops::load_comp(ws).ok()?, idx, ops::gates(ws).ok()?))
}

/// Why a queued idea may not dispatch yet: its notebook's inputs wait for a gate (open, or not
/// opened yet) or for their sources to be read. None: it can run.
pub fn held(ws: &Ws, i: &Idea) -> Option<String> {
    let (comp, idx, gates) = load(ws)?;
    let a = assess(&i.draft, &comp, &idx, &gates);
    (!a.waiting.is_empty()).then(|| a.waiting.join("; "))
}

/// What a new experiment for this idea attaches, and the brief's note on what it does without.
pub fn for_idea(ws: &Ws, d: &IdeaDraft) -> (Vec<PublicInput>, Option<String>) {
    let Some((comp, idx, gates)) = load(ws) else { return (vec![], None) };
    let a = assess(d, &comp, &idx, &gates);
    let mut without = a.without;
    without.extend(a.waiting.iter().map(|w| format!("not attached ({w})")));
    (a.inputs, (!without.is_empty()).then(|| without.join("; ")))
}

/// The public inputs of earlier experiments (a parent, a rerun or reseed source, package
/// members) that are still on the allowlist, without duplicates.
pub fn of_exps(ws: &Ws, comp: &Comp, exps: &[&str]) -> Vec<PublicInput> {
    let mut out: Vec<PublicInput> = vec![];
    for e in exps {
        if let Ok(m) = crate::step::load_meta(ws, e) {
            merge(&mut out, m.public_inputs.into_iter().filter(|i| allowed(comp, &i.reference, i.kind)).collect());
        }
    }
    out
}

/// Append inputs not already in `into` (by ref). Pure.
pub fn merge(into: &mut Vec<PublicInput>, more: Vec<PublicInput>) {
    for i in more {
        if !into.iter().any(|x| x.reference == i.reference) {
            into.push(i);
        }
    }
}

/// Add public inputs to a kernel spec, each under its kind's metadata key. Pure.
pub fn attach(spec: &mut JobSpec, inputs: &[PublicInput]) {
    for i in inputs {
        let list = match i.kind {
            SourceKind::Dataset => &mut spec.dataset_sources,
            SourceKind::Kernel => &mut spec.kernel_sources,
            SourceKind::Model => &mut spec.model_sources,
            SourceKind::Competition => &mut spec.competition_sources,
        };
        if !list.contains(&i.reference) {
            list.push(i.reference.clone());
        }
    }
}

/// `kind:ref` labels for the ledger row. Pure.
pub fn labels(inputs: &[PublicInput]) -> Vec<String> {
    inputs.iter().map(|i| format!("{}:{}", kind_word(i.kind).replace(' ', "_"), i.reference)).collect()
}

/// Where Kaggle mounts an input in a kernel: the owner-qualified layout first (verified on a real
/// kernel, 6 Dec 2026: all 23 datasets at `/kaggle/input/datasets/<owner>/<slug>`, the notebook
/// output at `/kaggle/input/notebooks/<owner>/<slug>`, none at `/kaggle/input/<slug>`), then
/// the classic path older images use. Models add `<framework>/<variation>/<version>`. Pure.
pub fn mount_paths(i: &PublicInput) -> Vec<String> {
    let parts: Vec<&str> = i.reference.split('/').collect();
    let (owner, slug) = match parts.as_slice() {
        [o, s, ..] => (*o, *s),
        [s] => ("", *s),
        [] => ("", ""),
    };
    match i.kind {
        SourceKind::Dataset => vec![format!("/kaggle/input/datasets/{owner}/{slug}"), format!("/kaggle/input/{slug}")],
        SourceKind::Kernel => vec![format!("/kaggle/input/notebooks/{owner}/{slug}"), format!("/kaggle/input/{slug}")],
        SourceKind::Model => {
            let rest = parts.get(2..).map(|r| r.join("/")).unwrap_or_default();
            let tail = if rest.is_empty() { String::new() } else { format!("/{rest}") };
            vec![format!("/kaggle/input/models/{owner}/{slug}{tail}"), format!("/kaggle/input/{slug}{tail}")]
        }
        SourceKind::Competition => vec![format!("/kaggle/input/{}", i.reference), format!("/kaggle/input/competitions/{}", i.reference)],
    }
}

/// Path prefixes a solution may read for these inputs (the lint allows exactly these). Pure.
pub fn lint_prefixes(inputs: &[PublicInput]) -> Vec<String> {
    let mut v: Vec<String> = vec![];
    for i in inputs {
        // A model's prefix is its model dir (framework/variation/version below it).
        let base = if i.kind == SourceKind::Model { PublicInput { reference: i.reference.split('/').take(2).collect::<Vec<_>>().join("/"), ..i.clone() } } else { i.clone() };
        for p in mount_paths(&base) {
            if !v.contains(&p) {
                v.push(p);
            }
        }
    }
    v
}

/// `kind:owner/slug` or `owner/slug` (a worker's declared input). Pure.
pub fn parse_ref(s: &str) -> (Option<SourceKind>, String) {
    let s = s.trim().trim_end_matches('/');
    let s = s.strip_prefix("https://www.kaggle.com/").unwrap_or(s);
    let (k, r) = match s.split_once(':') {
        Some((k, r)) => (k.trim().to_ascii_lowercase(), r.trim()),
        None => (String::new(), s),
    };
    let kind = match k.as_str() {
        "dataset" | "datasets" => Some(SourceKind::Dataset),
        "model" | "models" => Some(SourceKind::Model),
        "kernel" | "notebook" | "code" => Some(SourceKind::Kernel),
        "competition" | "competitions" => Some(SourceKind::Competition),
        _ => None,
    };
    let r = r.strip_prefix("datasets/").or_else(|| r.strip_prefix("models/")).or_else(|| r.strip_prefix("code/")).unwrap_or(r);
    (kind, r.to_string())
}

/// A worker's declared inputs (experiment_submit `inputs`): each must be one the user allowed
/// (`Comp.allowed_sources`, any competition). Allowed ones join the experiment's
/// `public_inputs` (mounted on every kernel, allowed by the lint, scanned by the leak guard).
/// Err names the ones not allowed. Pure.
pub fn declare(comp: &Comp, meta: &mut ExpMeta, refs: &[String]) -> std::result::Result<Vec<String>, String> {
    let mut add: Vec<PublicInput> = vec![];
    let mut bad: Vec<String> = vec![];
    for r in refs {
        let (kind, name) = parse_ref(r);
        let hit = comp.allowed_sources.iter().find(|a| a.reference.eq_ignore_ascii_case(&name) && kind.map(|k| k == a.kind).unwrap_or(true));
        match hit {
            Some(a) => add.push(PublicInput { reference: a.reference.clone(), kind: a.kind, notebook: String::new() }),
            None => bad.push(r.clone()),
        }
    }
    if !bad.is_empty() {
        return Err(format!(
            "not on the competition's allowed sources (only the user can allow new ones): {}. Allowed: {}",
            bad.join(", "),
            if comp.allowed_sources.is_empty() { "none yet".to_string() } else { comp.allowed_sources.iter().map(|a| format!("{}:{}", kind_tag(a.kind), a.reference)).collect::<Vec<_>>().join(", ") }
        ));
    }
    let mut added = vec![];
    for i in add {
        if !meta.public_inputs.iter().any(|o| o.reference == i.reference && o.kind == i.kind) {
            added.push(i.reference.clone());
            meta.public_inputs.push(i);
        }
    }
    Ok(added)
}

/// The brief's list of allowed public inputs not attached yet: the worker may use any of them by
/// listing it in experiment_submit `inputs`. Pure.
pub fn allowed_section(comp: &Comp, meta: &ExpMeta) -> String {
    let free: Vec<&crate::model::AllowedSource> = comp.allowed_sources.iter().filter(|a| !meta.public_inputs.iter().any(|i| i.reference == a.reference && i.kind == a.kind)).collect();
    if free.is_empty() {
        return String::new();
    }
    let mut s = String::from("\nALLOWED PUBLIC INPUTS (not attached yet)\nThe user allowed these for this competition. To use any of them, read it at its mount path below and list it in experiment_submit `inputs` (e.g. \"dataset:owner/slug\"): the harness then attaches it to your smoke and full kernels and the lint accepts its paths. The local `_sample` does not contain them: guard the reads. The leak guard scans every input you use; a run on an unscanned or train-derived input stays provisional.\n");
    for a in free.iter().take(40) {
        let p = mount_paths(&PublicInput { reference: a.reference.clone(), kind: a.kind, notebook: String::new() });
        s.push_str(&format!("- {}:{} → `{}/` (older images: `{}/`)\n", kind_tag(a.kind), a.reference, p[0], p.get(1).cloned().unwrap_or_default()));
    }
    if free.len() > 40 {
        s.push_str(&format!("- … and {} more (ask with the full ref)\n", free.len() - 40));
    }
    s
}

/// The worker brief's section on mounted public inputs (empty when there are none and nothing
/// was declined). Pure but for the corpus path.
pub fn brief_section(ws: &Ws, meta: &ExpMeta) -> String {
    if meta.public_inputs.is_empty() && meta.public_inputs_note.is_none() {
        return String::new();
    }
    let mut s = String::from("\nPUBLIC INPUTS\n");
    if !meta.public_inputs.is_empty() {
        let mut nbs: Vec<&str> = meta.public_inputs.iter().map(|i| i.notebook.as_str()).filter(|n| !n.is_empty()).collect();
        nbs.dedup();
        s.push_str("Your smoke and full kernels (and the package) attach these public inputs");
        if !nbs.is_empty() {
            let files: Vec<String> = nbs.iter().map(|n| format!("{n} (code: {})", corpus::kernels_dir(ws).join(format!("{}.txt", corpus::name_for(n))).display())).collect();
            s.push_str(&format!(" of {}", files.join(", ")));
        }
        s.push_str(":\n");
        for i in &meta.public_inputs {
            let p = mount_paths(i);
            s.push_str(&format!("- {} {} → `{}/` (older Kaggle images: `{}/`)\n", kind_word(i.kind), i.reference, p[0], p[1]));
        }
        s.push_str(
            "Read them with these literal paths (check which of the two exists with os.path.isdir); the lint allows exactly these paths and nothing else under /kaggle/input.\n\
             The local `_sample` does NOT contain them: guard every read so a local run without them still works, and rely on the smoke kernel to test the real thing.\n\
             Keep the notebook's logic faithful: the same candidate pools, trained weights, features and steps, wrapped in fit/predict. Do not replace an input you have with a weaker substitute.\n",
        );
    }
    if let Some(n) = &meta.public_inputs_note {
        s.push_str(&format!("Not attached: {n}. Build the strongest version without those, and say in your notes what is missing.\n"));
    }
    s
}

/// Open the gates ideas need, after reading unknown sources (each loop tick, before selection).
pub async fn prepare(ws: &Ws) -> Result<()> {
    let Some((comp, idx, gates)) = load(ws) else { return Ok(()) };
    let queued: Vec<Idea> = crate::ideas::list(ws)?.into_iter().filter(|i| i.status == IdeaStatus::Queued).collect();
    let mut unknown: Vec<String> = vec![];
    for i in &queued {
        for k in assess(&i.draft, &comp, &idx, &gates).unknown {
            if !unknown.contains(&k) {
                unknown.push(k);
            }
        }
    }
    if !unknown.is_empty() {
        let kg = crate::kjobs::Kaggle::reader();
        read_sources(ws, &kg, &unknown).await;
    }
    open_gates(ws, &queued)
}

/// Does an experiment reproduce a public notebook that runs on a GPU (its metadata says so)?
pub fn needs_gpu(ws: &Ws, meta: &crate::model::ExpMeta) -> Option<String> {
    let idx = corpus::index(ws).ok()?;
    meta.public_inputs.iter().filter(|i| !i.notebook.is_empty()).find_map(|i| idx.iter().find(|e| e.kref == i.notebook && e.enable_gpu == Some(true)).map(|e| e.kref.clone()))
}

/// Read the declared sources of notebooks whose index row predates them (bounded per call).
pub async fn read_sources(ws: &Ws, kg: &crate::kjobs::Kaggle, krefs: &[String]) {
    for k in krefs.iter().take(MAX_PULLS_PER_TICK) {
        let r = match kg.kernel_pull_code(k).await {
            Ok((_, m)) => corpus::record_sources(ws, k, &m).map(|e| e.sources_at.is_some()),
            Err(e) => {
                let _ = ops::event(ws, "notebook_sources_failed", json!({"ref": k, "error": crate::store::tail(&format!("{e:#}"), 300)}));
                corpus::note_sources_failed(ws, k).map(|_| false)
            }
        };
        if let Ok(true) = r {
            let _ = ops::event(ws, "notebook_sources_read", json!({"ref": k}));
        }
    }
}

/// Open one `notebook_inputs` gate per notebook and input set the queued ideas need; never
/// twice for the same set (an existing gate of any status is reused).
pub fn open_gates(ws: &Ws, queued: &[Idea]) -> Result<()> {
    let Some((comp, idx, mut gates)) = load(ws) else { return Ok(()) };
    let mut by_key: BTreeMap<String, (Need, Vec<String>)> = BTreeMap::new();
    for i in queued.iter().filter(|i| i.status == IdeaStatus::Queued) {
        for n in assess(&i.draft, &comp, &idx, &gates).needs {
            by_key.entry(n.key.clone()).or_insert_with(|| (n, vec![])).1.push(i.id.clone());
        }
    }
    for (key, (n, ideas)) in by_key {
        // Opened meanwhile (the API or another pass): never a second gate for the same set.
        if gates.values().any(|g| g.kind == GATE_KIND && !is_superseded(g) && g.data["key"].as_str() == Some(key.as_str())) {
            continue;
        }
        let list = n.missing.iter().map(|(r, k)| format!("{r} ({})", kind_word(*k))).collect::<Vec<_>>().join(", ");
        let summary = format!("Experiments reproducing {} need {} public input{}: {list}", n.notebook, n.missing.len(), if n.missing.len() == 1 { "" } else { "s" });
        let data = json!({
            "notebook": n.notebook,
            "title": n.title,
            "key": key,
            "inputs": n.missing.iter().map(|(r, k)| json!({"ref": r, "kind": k, "kind_word": kind_word(*k)})).collect::<Vec<Value>>(),
            "ideas": ideas,
            "code": corpus::kernels_dir(ws).join(format!("{}.txt", n.name)).display().to_string(),
            "holdout": comp.scorer != ScorerType::LbOnly,
        });
        ops::open_gate(ws, GATE_KIND, &summary, data)?;
        gates = ops::gates(ws)?;
    }
    Ok(())
}

/// The gate's inputs as (ref, kind). Pure.
pub fn gate_inputs(g: &Gate) -> Vec<(String, SourceKind)> {
    g.data["inputs"]
        .as_array()
        .map(|a| a.iter().filter_map(|x| Some((x["ref"].as_str()?.to_string(), serde_json::from_value::<SourceKind>(x["kind"].clone()).ok()?))).collect())
        .unwrap_or_default()
}

/// Approve: every input of the gate goes on the allowlist with its kind.
pub fn approve(ws: &Ws, g: &Gate) -> Result<()> {
    let nb = g.data["notebook"].as_str().context("gate without a notebook")?.to_string();
    let inputs = gate_inputs(g);
    if inputs.is_empty() {
        anyhow::bail!("gate {} lists no inputs", g.id);
    }
    for (r, k) in inputs {
        ops::allow_source(ws, AllowedSource { reference: r, kind: k, licence: format!("public input of {nb}"), note: format!("public input of {nb}, allowed on {}", g.id) })?;
    }
    Ok(())
}

/// Closed by the harness, not answered by the user (`supersede_covered`). Pure.
fn is_superseded(g: &Gate) -> bool {
    g.data.get("superseded").is_some_and(|v| !v.is_null())
}

/// After `approved` put its inputs on the allowlist: every other open `notebook_inputs` gate
/// that lists an input now allowed is closed as superseded, so no input is asked about twice.
/// Inputs of a closed gate that are still not allowed are asked about again on the next
/// `open_gates`, in a smaller card. Returns the closed gate ids.
pub fn supersede_covered(ws: &Ws, approved: &str) -> Result<Vec<String>> {
    let comp = ops::load_comp(ws)?;
    let mut closed = vec![];
    for g in ops::gates(ws)?.into_values().filter(|g| g.kind == GATE_KIND && g.status == GateStatus::Open && g.id != approved) {
        let inputs = gate_inputs(&g);
        let covered = inputs.iter().filter(|(r, k)| allowed(&comp, r, *k)).count();
        if covered == 0 {
            continue;
        }
        let why = if covered == inputs.len() {
            format!("covered by {approved}: all its inputs are allowed")
        } else {
            format!("covered in part by {approved}: the {} input(s) still not allowed are asked about in a new card", inputs.len() - covered)
        };
        let mut data = g.data.clone();
        data["superseded"] = json!(why);
        data["by"] = json!("harness");
        ops::decide(ws, &g, GateStatus::Rejected, data)?;
        closed.push(g.id.clone());
    }
    if !closed.is_empty() {
        ops::event(ws, "notebook_inputs_superseded", json!({"by": approved, "gates": closed}))?;
    }
    Ok(closed)
}

/// Reject: the waiting ideas run without the inputs; each idea records it (its brief says so
/// through `for_idea`).
pub fn on_rejected(ws: &Ws, g: &Gate) -> Result<()> {
    let nb = g.data["notebook"].as_str().unwrap_or("?");
    let why = format!("runs without the public inputs of {nb} (you chose Run without on {})", g.id);
    for id in g.data["ideas"].as_array().into_iter().flatten().filter_map(|v| v.as_str()) {
        if let Some(i) = crate::ideas::get(ws, id)? {
            if i.status == IdeaStatus::Queued {
                crate::ideas::set_status(ws, id, IdeaStatus::Queued, None, Some(&why))?;
            }
        }
    }
    ops::event(ws, "notebook_inputs_declined", json!({"gate": g.id, "notebook": nb}))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    fn entry(kref: &str, score_rank: Option<u32>) -> CorpusEntry {
        CorpusEntry { kref: kref.into(), name: corpus::name_for(kref), first_seen: Utc::now(), score_rank, ..Default::default() }
    }

    fn with_sources(mut e: CorpusEntry, ds: &[&str], ks: &[&str], ms: &[&str], cs: &[&str]) -> CorpusEntry {
        e.dataset_sources = ds.iter().map(|s| s.to_string()).collect();
        e.kernel_sources = ks.iter().map(|s| s.to_string()).collect();
        e.model_sources = ms.iter().map(|s| s.to_string()).collect();
        e.competition_sources = cs.iter().map(|s| s.to_string()).collect();
        e.sources_at = Some(Utc::now());
        e
    }

    fn draft(text: &str, refs: &[&str]) -> IdeaDraft {
        IdeaDraft { text: text.into(), refs: refs.iter().map(|s| s.to_string()).collect(), ..Default::default() }
    }

    #[test]
    fn a_gpu_notebook_marks_its_reproduction_and_old_rows_are_reread() {
        let d = tempfile::tempdir().unwrap();
        let ws = Ws { slug: "g".into(), root: d.path().to_path_buf() };
        std::fs::create_dir_all(ws.jobs_dir()).unwrap();
        let mut gpu_nb = with_sources(entry("bob/casmi-0-524", Some(1)), &["x/pool"], &[], &[], &[]);
        gpu_nb.enable_gpu = Some(true);
        let old = with_sources(entry("carol/casmi-old", Some(2)), &[], &[], &[], &[]);
        corpus::save_index(&ws, &[gpu_nb, old.clone()]).unwrap();
        let meta = |nb: &str| crate::model::ExpMeta { public_inputs: vec![PublicInput { reference: "x/pool".into(), kind: SourceKind::Dataset, notebook: nb.into() }], ..Default::default() };
        assert_eq!(needs_gpu(&ws, &meta("bob/casmi-0-524")).as_deref(), Some("bob/casmi-0-524"));
        assert!(needs_gpu(&ws, &meta("carol/casmi-old")).is_none());
        // `hk rerun` of a GPU notebook's reproduction is queued for the lanes (GPU), not run
        // on the CLI's CPU path; a CPU notebook's reproduction is not.
        for (exp, nb) in [("e0001", "bob/casmi-0-524"), ("e0002", "carol/casmi-old")] {
            std::fs::create_dir_all(ws.exp_dir(exp)).unwrap();
            std::fs::write(ws.exp_dir(exp).join("solution.py"), "x=1\n").unwrap();
            crate::step::save_meta_pub(&ws, &crate::model::ExpMeta { exp: exp.into(), ..meta(nb) }).unwrap();
        }
        assert_eq!(crate::step::rerun_gpu_notebook(&ws, "e0001").as_deref(), Some("bob/casmi-0-524"));
        assert!(crate::step::rerun_gpu_notebook(&ws, "e0002").is_none());
        let id = crate::step::queue_rerun(&ws, "e0001", "gpu copy", None).unwrap();
        let i = crate::ideas::list(&ws).unwrap().into_iter().find(|i| i.id == id).unwrap();
        assert_eq!(i.draft.refs, vec!["rerun:e0001".to_string()]);
        let comp = Comp::default();
        let a = assess(&draft("reproduce carol/casmi-old", &["carol/casmi-old"]), &comp, &[old], &BTreeMap::new());
        assert_eq!(a.unknown, vec!["carol/casmi-old".to_string()], "a row read before the GPU flag is read again");
    }

    #[test]
    fn resolver_finds_named_and_generic_notebooks() {
        let idx = vec![entry("alice/casmi-fast-baseline", Some(3)), entry("bob/casmi-0-524-fusion", Some(1)), entry("carol/casmi-eda", None), entry("dan/casmi-blend", Some(2))];
        // Explicit refs, URLs and the corpus code file.
        let r = resolve(&draft("Port the pipeline", &["kaggle:alice/casmi-fast-baseline"]), &idx);
        assert_eq!(r.iter().map(|e| e.kref.as_str()).collect::<Vec<_>>(), ["alice/casmi-fast-baseline"]);
        let r = resolve(&draft("Reproduce https://www.kaggle.com/code/Carol/casmi-eda/notebook, then bob/casmi-0-524-fusion.", &[]), &idx);
        assert_eq!(r.iter().map(|e| e.kref.as_str()).collect::<Vec<_>>(), ["carol/casmi-eda", "bob/casmi-0-524-fusion"]);
        let r = resolve(&draft("Start from intel/kernels/dan_casmi-blend.txt", &[]), &idx);
        assert_eq!(r[0].kref, "dan/casmi-blend");
        // "The strongest public notebook": the best score rank.
        let r = resolve(&draft("Reproduce the strongest current public notebook as the base champion inside the adapter, with its pinned datasets", &["kickoff"]), &idx);
        assert_eq!(r.iter().map(|e| e.kref.as_str()).collect::<Vec<_>>(), ["bob/casmi-0-524-fusion"]);
        let r = resolve(&draft("Reciprocal-rank fusion of the ranked candidate lists from the top 2-4 public notebooks, per molecule", &[]), &idx);
        assert_eq!(r.len(), 3, "only three are score-ranked");
        assert_eq!(r[0].kref, "bob/casmi-0-524-fusion");
        // Nothing named, nothing generic.
        assert!(resolve(&draft("Add a formula consistency filter", &["kickoff"]), &idx).is_empty());
        assert!(resolve(&draft("Reproduce the strongest public notebook", &[]), &[]).is_empty());
        assert_eq!(generic_count("blend the top 3 public notebooks"), Some(3));
        assert_eq!(generic_count("the best scoring public kernel"), Some(1));
        assert_eq!(generic_count("public notebooks are noisy"), None);
    }

    #[test]
    fn declared_inputs_skip_the_competition_and_keep_kinds() {
        let e = with_sources(entry("a/nb-one", None), &["x/pool"], &["y/train-out"], &["g/model/pytorch/base/1"], &["comp-x", "other-comp"]);
        let d = declared_inputs(&e, "comp-x");
        assert_eq!(d, vec![("x/pool".into(), SourceKind::Dataset), ("y/train-out".into(), SourceKind::Kernel), ("g/model/pytorch/base/1".into(), SourceKind::Model), ("other-comp".into(), SourceKind::Competition)]);
        assert_eq!(gate_key("a/nb-one", &d), gate_key("a/nb-one", &d.iter().rev().cloned().collect::<Vec<_>>()), "order-free");
        let p = mount_paths(&PublicInput { reference: "g/model/pytorch/base/1".into(), kind: SourceKind::Model, notebook: String::new() });
        assert_eq!(p[0], "/kaggle/input/models/g/model/pytorch/base/1");
        let p = mount_paths(&PublicInput { reference: "x/pool".into(), kind: SourceKind::Dataset, notebook: String::new() });
        assert_eq!(p, ["/kaggle/input/datasets/x/pool", "/kaggle/input/pool"]);
    }

    fn ws_with(dir: &std::path::Path, idx: &[CorpusEntry]) -> Ws {
        let ws = Ws { slug: "nb".into(), root: dir.to_path_buf() };
        std::fs::create_dir_all(ws.jobs_dir()).unwrap();
        crate::store::save_json(&ws.comp_json(), &Comp { slug: "nb".into(), competition: "comp-x".into(), approved: true, ..Default::default() }).unwrap();
        std::fs::create_dir_all(corpus::kernels_dir(&ws)).unwrap();
        crate::store::save_json(&corpus::kernels_dir(&ws).join("index.json"), &idx).unwrap();
        ws
    }

    fn idea(id: &str, text: &str) -> Idea {
        Idea { id: id.into(), ts: Utc::now(), source: IdeaSource::Strategist, draft: draft(text, &[]), status: IdeaStatus::Queued, deadline: None, exp: None, reason: None }
    }

    fn nb_gates(ws: &Ws) -> Vec<Gate> {
        ops::gates(ws).unwrap().into_values().filter(|g| g.kind == GATE_KIND).collect()
    }

    #[test]
    fn gate_opens_once_and_holds_the_idea_until_answered() {
        let d = tempfile::tempdir().unwrap();
        let idx = vec![with_sources(entry("bob/casmi-top", Some(1)), &["x/pool"], &["y/ranker-out"], &[], &["comp-x"]), entry("eve/other-nb", Some(2))];
        let ws = ws_with(d.path(), &idx);
        let a = idea("i0001", "Reproduce the strongest public notebook as the base champion");
        let b = idea("i0002", "Port bob/casmi-top to fit/predict");
        let c = idea("i0003", "Add a formula filter");
        for i in [&a, &b, &c] {
            crate::store::append_jsonl(&crate::ideas::ideas_path(&ws), i).unwrap();
        }
        // Before the gate opens the idea is already held; others dispatch.
        assert!(held(&ws, &a).is_some());
        assert!(!crate::ideas::dispatchable(&ws, &a) && crate::ideas::dispatchable(&ws, &c));
        open_gates(&ws, &[a.clone(), b.clone(), c.clone()]).unwrap();
        open_gates(&ws, &[a.clone(), b.clone(), c.clone()]).unwrap();
        let gs = nb_gates(&ws);
        assert_eq!(gs.len(), 1, "one gate per notebook and input set, never twice");
        let g = &gs[0];
        assert_eq!(g.summary, "Experiments reproducing bob/casmi-top need 2 public inputs: x/pool (dataset), y/ranker-out (notebook output)");
        assert_eq!(g.data["ideas"], json!(["i0001", "i0002"]));
        assert!(held(&ws, &a).unwrap().contains(&g.id) && held(&ws, &b).is_some());
        assert!(crate::ideas::dispatch_order(&ws).unwrap().iter().all(|i| i.id == "i0003"));
        // The same set answered: still never reopened.
        ops::decide(&ws, g, GateStatus::Rejected, g.data.clone()).unwrap();
        open_gates(&ws, &[a.clone()]).unwrap();
        assert_eq!(nb_gates(&ws).len(), 1);
        // The notebook gains an input: only the new one is asked about.
        let mut idx2 = idx.clone();
        idx2[0].dataset_sources.push("z/new".into());
        crate::store::save_json(&corpus::kernels_dir(&ws).join("index.json"), &idx2).unwrap();
        open_gates(&ws, &[a.clone()]).unwrap();
        let gs = nb_gates(&ws);
        assert_eq!(gs.len(), 2);
        let g2 = gs.iter().find(|x| x.id != g.id).unwrap();
        assert_eq!(gate_inputs(g2), vec![("z/new".to_string(), SourceKind::Dataset)]);
    }

    #[tokio::test]
    async fn approve_allows_inputs_and_the_job_spec_attaches_them() {
        let d = tempfile::tempdir().unwrap();
        let idx = vec![with_sources(entry("bob/casmi-top", Some(1)), &["x/pool"], &["y/ranker-out"], &["g/m/pytorch/v/1"], &["comp-x"])];
        let ws = ws_with(d.path(), &idx);
        let a = idea("i0001", "Reproduce the strongest public notebook");
        crate::store::append_jsonl(&crate::ideas::ideas_path(&ws), &a).unwrap();
        open_gates(&ws, &[a.clone()]).unwrap();
        let g = nb_gates(&ws).remove(0);
        ops::gate_decide(&ws, &g.id, true).await.unwrap();
        let comp = ops::load_comp(&ws).unwrap();
        assert_eq!(comp.allowed_sources.len(), 3);
        let pool = comp.allowed_sources.iter().find(|s| s.reference == "x/pool").unwrap();
        assert_eq!((pool.kind, pool.licence.as_str()), (SourceKind::Dataset, "public input of bob/casmi-top"));
        assert!(comp.allowed_sources.iter().any(|s| s.reference == "g/m/pytorch/v/1" && s.kind == SourceKind::Model));
        assert!(held(&ws, &a).is_none() && crate::ideas::dispatchable(&ws, &a));
        // The new experiment records them; its kernels attach them; the ledger row lists them.
        let meta = crate::step::new_exp(&ws, &a.draft.text, None, Some(&a.id)).unwrap();
        assert_eq!(meta.public_inputs.len(), 3);
        assert!(meta.public_inputs_note.is_none());
        let reloaded = crate::step::load_meta(&ws, &meta.exp).unwrap();
        assert_eq!(reloaded.public_inputs, meta.public_inputs, "persisted in meta.json");
        let spec = crate::step::exp_job_spec(&ws, &comp, &meta.exp, crate::kernel::Mode::Smoke, "print(1)".into(), crate::kjobs::Accel::Cpu, &meta.public_inputs).unwrap();
        assert_eq!((spec.dataset_sources.clone(), spec.kernel_sources.clone(), spec.model_sources.clone()), (vec!["x/pool".to_string()], vec!["y/ranker-out".to_string()], vec!["g/m/pytorch/v/1".to_string()]));
        let m = crate::kjobs::build_metadata("u", &spec);
        assert_eq!(m["model_sources"][0], "g/m/pytorch/v/1");
        let row = crate::step::base_row_pub(&reloaded, ExpStatus::Scored, None);
        assert_eq!(row.public_inputs, ["dataset:x/pool", "notebook_output:y/ranker-out", "model:g/m/pytorch/v/1"]);
        // A child (and a reseed or rerun, which start from it) inherits them.
        std::fs::create_dir_all(ws.exp_dir(&meta.exp)).unwrap();
        std::fs::write(ws.exp_dir(&meta.exp).join("solution.py"), "def fit(t, u):\n    return 1\ndef predict(m, x):\n    return x\n").unwrap();
        let child = crate::step::new_exp(&ws, "rerun", Some(&meta.exp), None).unwrap();
        assert_eq!(child.public_inputs, meta.public_inputs);
        // The brief tells the worker where they are mounted.
        let b = brief_section(&ws, &child);
        assert!(b.contains("/kaggle/input/pool/") && b.contains("/kaggle/input/ranker-out/") && b.contains("_sample` does NOT contain them"), "{b}");
        // Removed from the allowlist later: no longer attached, and the gate is not reopened.
        let mut c = ops::load_comp(&ws).unwrap();
        c.allowed_sources.retain(|s| s.reference != "x/pool");
        crate::store::save_json(&ws.comp_json(), &c).unwrap();
        let (inputs, note) = for_idea(&ws, &a.draft);
        assert_eq!(inputs.len(), 2);
        assert!(note.unwrap().contains("no longer on the allowed sources"));
    }

    #[tokio::test]
    async fn approving_one_card_closes_the_others_it_covers_and_reasks_only_the_rest() {
        let d = tempfile::tempdir().unwrap();
        let idx = vec![
            with_sources(entry("bob/top", Some(1)), &["x/pool", "x/extra"], &[], &[], &[]),
            with_sources(entry("eve/second", Some(2)), &["x/pool"], &[], &[], &[]),
            with_sources(entry("ann/third", Some(3)), &["x/pool", "z/own"], &[], &[], &[]),
        ];
        let ws = ws_with(d.path(), &idx);
        let a = idea("i0001", "Port bob/top");
        let b = idea("i0002", "Port eve/second");
        let c = idea("i0003", "Port ann/third");
        for i in [&a, &b, &c] {
            crate::store::append_jsonl(&crate::ideas::ideas_path(&ws), i).unwrap();
        }
        open_gates(&ws, &[a.clone(), b.clone(), c.clone()]).unwrap();
        assert_eq!(nb_gates(&ws).len(), 3);
        let top = nb_gates(&ws).into_iter().find(|g| g.data["notebook"] == "bob/top").unwrap();
        ops::gate_decide(&ws, &top.id, true).await.unwrap();
        let gs = nb_gates(&ws);
        let open: Vec<&Gate> = gs.iter().filter(|g| g.status == GateStatus::Open).collect();
        assert!(open.is_empty(), "both other cards listed x/pool, now allowed: closed");
        assert!(gs.iter().filter(|g| g.id != top.id).all(|g| is_superseded(g) && g.data["by"] == "harness"));
        // Fully covered: the idea runs, and its brief does not say "you chose to run without".
        assert!(held(&ws, &b).is_none());
        let (inputs, note) = for_idea(&ws, &b.draft);
        assert_eq!(inputs.len(), 1);
        assert!(note.is_none(), "{note:?}");
        // Partly covered: only the input still not allowed is asked again, in a new card.
        assert!(held(&ws, &c).is_some());
        open_gates(&ws, &[a.clone(), b.clone(), c.clone()]).unwrap();
        let open: Vec<Gate> = nb_gates(&ws).into_iter().filter(|g| g.status == GateStatus::Open).collect();
        assert_eq!(open.len(), 1);
        assert_eq!(gate_inputs(&open[0]), vec![("z/own".to_string(), SourceKind::Dataset)]);
        assert_eq!(open[0].data["notebook"], "ann/third");
        // A superseded card never runs its ideas "without": nothing was declined.
        assert!(crate::ideas::get(&ws, "i0002").unwrap().unwrap().reason.unwrap_or_default().is_empty());
    }

    #[tokio::test]
    async fn reject_runs_without_and_says_so() {
        let d = tempfile::tempdir().unwrap();
        let idx = vec![with_sources(entry("bob/casmi-top", Some(1)), &["x/pool"], &[], &[], &[])];
        let ws = ws_with(d.path(), &idx);
        let a = idea("i0001", "Reproduce the strongest public notebook");
        crate::store::append_jsonl(&crate::ideas::ideas_path(&ws), &a).unwrap();
        open_gates(&ws, &[a.clone()]).unwrap();
        let g = nb_gates(&ws).remove(0);
        ops::gate_decide(&ws, &g.id, false).await.unwrap();
        assert!(ops::load_comp(&ws).unwrap().allowed_sources.is_empty());
        let now = crate::ideas::get(&ws, "i0001").unwrap().unwrap();
        assert_eq!(now.status, IdeaStatus::Queued);
        assert!(now.reason.as_deref().unwrap_or("").contains("Run without"));
        assert!(held(&ws, &now).is_none() && crate::ideas::dispatchable(&ws, &now));
        let meta = crate::step::new_exp(&ws, &a.draft.text, None, Some(&a.id)).unwrap();
        assert!(meta.public_inputs.is_empty());
        let note = meta.public_inputs_note.clone().unwrap();
        assert!(note.contains("you chose to run without the inputs of bob/casmi-top") && note.contains("x/pool"), "{note}");
        assert!(brief_section(&ws, &meta).contains("Not attached"));
        let comp = ops::load_comp(&ws).unwrap();
        let spec = crate::step::exp_job_spec(&ws, &comp, &meta.exp, crate::kernel::Mode::Full, "print(1)".into(), crate::kjobs::Accel::Cpu, &meta.public_inputs).unwrap();
        assert!(spec.dataset_sources.is_empty());
    }

    #[tokio::test]
    async fn unknown_sources_are_read_once_then_the_gate_opens() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let ws = ws_with(&d.path().join("ws"), &[entry("bob/casmi-top", Some(1))]);
        let a = idea("i0001", "Reproduce the strongest public notebook");
        crate::store::append_jsonl(&crate::ideas::ideas_path(&ws), &a).unwrap();
        let comp = ops::load_comp(&ws).unwrap();
        let (_, idx, gates) = load(&ws).unwrap();
        assert_eq!(assess(&a.draft, &comp, &idx, &gates).unknown, ["bob/casmi-top"]);
        assert!(held(&ws, &a).unwrap().contains("reading the inputs"));
        let fx = d.path().join("fx");
        std::fs::create_dir_all(&fx).unwrap();
        std::fs::write(fx.join("nb.ipynb"), json!({"cells": [{"cell_type": "code", "source": ["x = 1\n"]}]}).to_string()).unwrap();
        std::fs::write(fx.join("kernel-metadata.json"), json!({"id": "bob/casmi-top", "dataset_sources": ["x/pool"], "competition_sources": ["comp-x"]}).to_string()).unwrap();
        let script = d.path().join("fake-kaggle");
        std::fs::write(&script, format!("#!/bin/sh\ncp {f}/nb.ipynb {f}/kernel-metadata.json \"$5/\"\n", f = fx.display())).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let kg = crate::kjobs::Kaggle::with_bin("u", script.to_str().unwrap());
        read_sources(&ws, &kg, &["bob/casmi-top".to_string()]).await;
        let e = corpus::index(&ws).unwrap().remove(0);
        assert!(e.sources_at.is_some() && e.dataset_sources == ["x/pool"], "{e:?}");
        open_gates(&ws, &[a.clone()]).unwrap();
        assert_eq!(nb_gates(&ws).len(), 1);
    }

    #[test]
    fn workers_declare_any_allowed_input_and_nothing_else() {
        let mut c = Comp::default();
        c.allowed_sources = vec![
            AllowedSource { reference: "alice/extlib".into(), kind: SourceKind::Dataset, licence: String::new(), note: String::new() },
            AllowedSource { reference: "bob/weights".into(), kind: SourceKind::Model, licence: String::new(), note: String::new() },
        ];
        let mut m = ExpMeta::default();
        assert_eq!(parse_ref("dataset:alice/extlib"), (Some(SourceKind::Dataset), "alice/extlib".into()));
        assert_eq!(parse_ref("https://www.kaggle.com/datasets/alice/extlib"), (None, "alice/extlib".into()));
        let added = declare(&c, &mut m, &["alice/extlib".into(), "model:bob/weights".into()]).unwrap();
        assert_eq!(added, vec!["alice/extlib", "bob/weights"]);
        assert_eq!(m.public_inputs.len(), 2);
        // Declaring again adds nothing; the lint now allows their mount paths.
        assert!(declare(&c, &mut m, &["alice/extlib".into()]).unwrap().is_empty());
        assert!(lint_prefixes(&m.public_inputs).iter().any(|p| p.contains("extlib")));
        // Not allowed by the user (or the wrong kind): refused, with the allowed list, nothing added.
        let e = declare(&c, &mut m, &["eve/leak".into(), "model:alice/extlib".into()]).unwrap_err();
        assert!(e.contains("eve/leak") && e.contains("dataset:alice/extlib"), "{e}");
        assert_eq!(m.public_inputs.len(), 2);
        // The brief lists what's allowed but not attached yet.
        let mut fresh = ExpMeta::default();
        assert!(allowed_section(&c, &fresh).contains("dataset:alice/extlib"));
        declare(&c, &mut fresh, &["alice/extlib".into(), "bob/weights".into()]).unwrap();
        assert!(allowed_section(&c, &fresh).is_empty());
    }

}
