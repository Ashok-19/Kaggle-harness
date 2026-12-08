//! Holdout leaks through public inputs. The holdout is carved from the competition's train set;
//! a public dataset, model or notebook output built from the full train set contains the
//! holdout's answers, so a run that mounts it can score high on the holdout by lookup and win
//! acceptance on memorised data. This module decides that in code:
//!
//! - **Scan** (`advance`, every active tick): every public input any experiment mounts is scanned
//!   once per split epoch by a harness CPU kernel (`kit/leakscan.py`). The kernel searches the
//!   input's files for the holdout's ids, answer keys unique to one unit, and (in any table that
//!   shares the competition's feature columns) the holdout's and the test's rows.
//! - **Provenance**: a notebook output whose producer kernel mounted this competition saw its
//!   train set.
//! - **Verdict** (`judge`, pure), the same on every competition: the test set is the control. A
//!   public source shared with the competition (an open library or dataset) holds test rows as
//!   often as holdout rows; an input built from the train set holds the holdout's and not the
//!   test's. Tainted when the producer used the competition, or the input holds the holdout's
//!   rows (feature fingerprints on the shared columns) or ids clearly more often than the test's
//!   (rate gap > 5 points and over twice the test's). Unknown when no hit and over half its bytes
//!   are model weights, or it could not be read. Clean otherwise.
//! - **Run** (`for_exps`): the holdout units a tainted, readable input contains are masked out of
//!   acceptance (candidate and champion alike). A run with a tainted input that can't be masked,
//!   an unknown input, a pending scan, or too few clean units left is **provisional**: scored and
//!   banked, never champion, never a final pick, until one LB probe (your submit gate) shows its
//!   holdout transfers like clean runs' (`on_lb`). A failed probe marks the run leaked and its
//!   inputs tainted.

use crate::kjobs::{Accel, JobSpec, KStatus, Kaggle};
use crate::model::{Direction, ExpMeta, PublicInput, SourceKind};
use crate::ops;
use crate::paths::Ws;
use crate::store;
use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

pub const PY: &str = include_str!("../../../kit/leakscan.py");
/// Results of an older scan script are redone (2: rows and ids against the test set).
pub const SCAN_VERSION: u32 = 2;
pub const SCAN_TIMEOUT: Duration = Duration::from_secs(5 * 3600);
/// Inputs one scan kernel mounts: few, so one large input delays few others.
pub const MAX_PER_KERNEL: usize = 4;
/// Scan kernels at once (each push still keeps one Kaggle session free for builds and runs).
pub const MAX_SCAN_KERNELS: usize = 2;

/// Time limit of a scan kernel: a batch gets `SCAN_TIMEOUT`; an input scanned alone (it failed
/// or timed out in a batch) gets the whole Kaggle session. Pure.
pub fn scan_timeout(n_inputs: usize) -> Duration {
    if n_inputs <= 1 { Duration::from_secs(crate::kernel::FULL_TIMEOUT_S) } else { SCAN_TIMEOUT }
}

/// The next batch from the queued records: an input that already failed once is scanned alone
/// (a slow one never holds the rest back again); otherwise up to `MAX_PER_KERNEL` fresh ones.
/// Retries go first. Pure.
pub fn next_batch(queued: &[Rec]) -> Vec<Rec> {
    let mut q: Vec<&Rec> = queued.iter().filter(|r| r.status == "queued").collect();
    q.sort_by(|a, b| b.tries.min(1).cmp(&a.tries.min(1)).then(a.reference.cmp(&b.reference)));
    match q.first() {
        None => vec![],
        Some(r) if r.tries > 0 => vec![(*r).clone()],
        Some(_) => q.into_iter().take(MAX_PER_KERNEL).cloned().collect(),
    }
}
pub const MAX_TRIES: u32 = 3;
/// Share of the holdout's own ids, or of its non-public units' answers, that taints an input.
pub const TAINT_RATE: f64 = 0.05;
/// Share of an input's bytes in model-weight files above which "no hit" proves nothing.
pub const OPAQUE_SHARE: f64 = 0.5;
/// A masked acceptance needs this many clean holdout units, and this share of the holdout.
pub const MIN_CLEAN_UNITS: usize = 300;
pub const MIN_CLEAN_SHARE: f64 = 0.4;
/// A probed provisional run passes when its LB/holdout transfer is at least this share of the
/// worst clean run's (memorisation raises the holdout and not the LB).
pub const RATIO_FLOOR: f64 = 0.8;
/// A label value is an answer key only if at least this share of the units' values are distinct.
const KEY_DISTINCT: f64 = 0.95;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Clean,
    Tainted,
    Unknown,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Rec {
    pub reference: String,
    pub kind: SourceKind,
    /// queued | scanning | done | failed
    pub status: String,
    #[serde(default)]
    pub kref: String,
    #[serde(default)]
    pub pushed_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub tries: u32,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub verdict: Option<Verdict>,
    #[serde(default)]
    pub why: String,
    /// Holdout units whose answer key the input contains.
    #[serde(default)]
    pub hits: Vec<String>,
    #[serde(default)]
    pub opaque_share: f64,
    #[serde(default)]
    pub split_sha: Option<String>,
    /// A notebook output's producer mounted this competition (Some(why)); checked once.
    #[serde(default)]
    pub provenance: Option<String>,
    #[serde(default)]
    pub provenance_checked: bool,
    /// The scan script version that produced (or is producing) this record.
    #[serde(default)]
    pub version: u32,
}

/// One input's scan result, as the kernel wrote it.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ScanOut {
    #[serde(default)]
    pub files: u64,
    #[serde(default)]
    pub bytes: u64,
    #[serde(default)]
    pub read_bytes: u64,
    #[serde(default)]
    pub opaque_bytes: u64,
    #[serde(default)]
    pub hits: Vec<String>,
    #[serde(default)]
    pub id_hits: Vec<String>,
    /// Test ids found (the control for `id_hits`).
    #[serde(default)]
    pub test_id_hits: u64,
    /// Holdout units whose feature row a table in the input holds.
    #[serde(default)]
    pub row_hits: Vec<String>,
    /// Test rows a table in the input holds (the control for `row_hits`).
    #[serde(default)]
    pub row_test_hits: u64,
    #[serde(default)]
    pub row_files: u64,
    #[serde(default)]
    pub errors: Vec<String>,
    #[serde(default)]
    pub missing: bool,
}

/// Competition-level counts the scan kernel measured (the controls' denominators).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CompOut {
    #[serde(default)]
    pub n_holdout_rows: u64,
    #[serde(default)]
    pub n_test_rows: u64,
    #[serde(default)]
    pub n_test_ids: u64,
    #[serde(default)]
    pub error: Option<String>,
}

/// The holdout's units and their answer keys (token -> units).
#[derive(Clone, Debug, Default)]
pub struct Keys {
    pub uids: Vec<String>,
    pub keys: BTreeMap<String, Vec<String>>,
}

fn path(ws: &Ws) -> std::path::PathBuf {
    ws.root.join("leakscan.json")
}

fn prov_path(ws: &Ws) -> std::path::PathBuf {
    ws.root.join("provisional.jsonl")
}

pub fn records(ws: &Ws) -> BTreeMap<String, Rec> {
    store::load_json(&path(ws)).unwrap_or_default()
}

fn update<F: FnOnce(&mut BTreeMap<String, Rec>)>(ws: &Ws, f: F) -> Result<()> {
    let mut m = records(ws);
    f(&mut m);
    store::save_json(&path(ws), &m)
}

fn is_token(s: &str) -> bool {
    s.len() >= 8 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Answer keys from the adapter's holdout labels (`unit -> {field: value | [values]}`): the
/// unit id, and string values of fields whose values are near-unique across units (an
/// identifier, not a class or formula). Pure.
pub fn keys_from_labels(labels: &serde_json::Map<String, Value>) -> Keys {
    let mut k = Keys::default();
    let mut by_field: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    for (u, l) in labels {
        k.uids.push(u.clone());
        if is_token(u) {
            k.keys.entry(u.clone()).or_default().push(u.clone());
        }
        let Some(o) = l.as_object() else { continue };
        for (f, v) in o {
            let vals: Vec<&str> = match v {
                Value::String(s) => vec![s.as_str()],
                Value::Array(a) => a.iter().filter_map(|x| x.as_str()).collect(),
                _ => vec![],
            };
            for s in vals {
                // An InChIKey's first block, or any whole token.
                let t = s.split('-').next().unwrap_or(s);
                if is_token(t) {
                    by_field.entry(f.clone()).or_default().push((u.clone(), t.to_string()));
                }
            }
        }
    }
    for vals in by_field.values() {
        let distinct: BTreeSet<&String> = vals.iter().map(|(_, t)| t).collect();
        let units: BTreeSet<&String> = vals.iter().map(|(u, _)| u).collect();
        if units.len() < 2 || (distinct.len() as f64) < KEY_DISTINCT * vals.len() as f64 {
            continue;
        }
        for (u, t) in vals {
            let e = k.keys.entry(t.clone()).or_default();
            if !e.contains(u) {
                e.push(u.clone());
            }
        }
    }
    k
}

/// The holdout's units (the split's holdout ids) and extra answer keys from unit labels when the
/// competition's adapter writes them. The scan kernel adds the ids themselves.
pub fn holdout_keys(ws: &Ws) -> Option<Keys> {
    let split = crate::step::load_split(ws).ok()?;
    let mut k = store::load_json::<serde_json::Map<String, Value>>(&ws.split_dir().join("holdout_labels.json")).map(|l| keys_from_labels(&l)).unwrap_or_default();
    k.uids = split.holdout_ids;
    Some(k)
}

/// Holds the holdout's rows or ids clearly more often than the test's? Pure.
pub fn contrast(h: f64, t: f64) -> bool {
    h - t > TAINT_RATE && h > 2.0 * t
}

/// The verdict on one scanned input (`c`: the competition-level counts). Pure.
pub fn judge(out: &ScanOut, n_uids: usize, c: &CompOut, provenance: Option<&str>) -> (Verdict, String) {
    let rate = |n: usize, d: u64| if d > 0 { n as f64 / d as f64 } else { 0.0 };
    let opaque = if out.bytes > 0 { out.opaque_bytes as f64 / out.bytes as f64 } else { 0.0 };
    let (id_h, id_t) = (rate(out.id_hits.len(), n_uids as u64), rate(out.test_id_hits as usize, c.n_test_ids));
    let (row_h, row_t) = (rate(out.row_hits.len(), c.n_holdout_rows), rate(out.row_test_hits as usize, c.n_test_rows));
    if let Some(p) = provenance {
        return (Verdict::Tainted, p.to_string());
    }
    if contrast(row_h, row_t) {
        return (Verdict::Tainted, format!("holds {:.0}% of the holdout's rows and {:.0}% of the test's: built from the train set", row_h * 100.0, row_t * 100.0));
    }
    if contrast(id_h, id_t) {
        return (Verdict::Tainted, format!("holds {:.0}% of the holdout's ids and {:.0}% of the test's: built from the train set", id_h * 100.0, id_t * 100.0));
    }
    if out.missing {
        return (Verdict::Unknown, "not found where Kaggle mounts it".into());
    }
    let unread = out.bytes.saturating_sub(out.read_bytes);
    if out.bytes > 0 && unread as f64 > 0.5 * out.bytes as f64 {
        return (Verdict::Unknown, format!("{:.0}% of its bytes could not be read", unread as f64 / out.bytes as f64 * 100.0));
    }
    if opaque > OPAQUE_SHARE && out.hits.is_empty() && out.row_hits.is_empty() {
        return (Verdict::Unknown, format!("{:.0}% of its bytes are model weights: a model trained on the holdout leaves nothing to find", opaque * 100.0));
    }
    (Verdict::Clean, format!("holdout rows {:.0}% vs test {:.0}%, holdout ids {:.0}% vs test {:.0}%: no sign it saw the train set", row_h * 100.0, row_t * 100.0, id_h * 100.0, id_t * 100.0))
}

/// Inputs any experiment mounts (datasets, models, notebook outputs).
fn used_inputs(ws: &Ws) -> Vec<PublicInput> {
    let mut out: Vec<PublicInput> = vec![];
    let Ok(rd) = std::fs::read_dir(ws.jobs_dir()) else { return out };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let Ok(m) = crate::step::load_meta(ws, &name) else { continue };
        for i in m.public_inputs {
            if i.kind != SourceKind::Competition && !out.iter().any(|o| o.reference == i.reference) {
                out.push(i);
            }
        }
    }
    out
}

/// A record scanned, or being scanned, under another split or older scan rules. An outdated scan
/// still running is dropped at once (its result is ignored when it lands) so it can't hold the
/// one scan slot for hours before being redone anyway.
pub(crate) fn stale(r: &Rec, split: &Option<String>) -> bool {
    &r.split_sha != split || r.version != SCAN_VERSION
}

/// Queue every used input not scanned under the current split and rules.
pub fn enqueue(ws: &Ws) -> Result<usize> {
    let split = crate::context::load_state(ws).ok().and_then(|s| s.split_sha);
    let recs = records(ws);
    let todo: Vec<PublicInput> = used_inputs(ws).into_iter().filter(|i| recs.get(&i.reference).map(|r| stale(r, &split)).unwrap_or(true)).collect();
    if todo.is_empty() {
        return Ok(0);
    }
    update(ws, |m| {
        for i in &todo {
            let prev = m.get(&i.reference);
            let rec = Rec {
                reference: i.reference.clone(),
                kind: i.kind,
                status: "queued".into(),
                kref: String::new(),
                pushed_at: None,
                tries: 0,
                error: None,
                verdict: None,
                why: String::new(),
                hits: vec![],
                opaque_share: 0.0,
                split_sha: split.clone(),
                provenance: prev.and_then(|p| p.provenance.clone()),
                provenance_checked: prev.map(|p| p.provenance_checked).unwrap_or(false),
                version: SCAN_VERSION,
            };
            m.insert(i.reference.clone(), rec);
        }
    })?;
    Ok(todo.len())
}

/// The scan kernel's code for these inputs. Pure.
pub fn scan_code(inputs: &[PublicInput], k: &Keys, comp: &crate::model::Comp) -> String {
    let mounts: BTreeMap<&str, Vec<String>> = inputs.iter().map(|i| (i.reference.as_str(), crate::nbinputs::mount_paths(i))).collect();
    let cm = crate::nbinputs::mount_paths(&PublicInput { reference: comp.competition.clone(), kind: SourceKind::Competition, notebook: String::new() });
    let cfg = json!({"mounts": mounts, "comp_mounts": cm, "train_file": comp.train_file, "test_file": comp.test_file, "id_col": comp.id_col, "target_cols": comp.target_cols, "holdout_ids": k.uids, "keys": k.keys, "max_file_bytes": 4u64 << 30});
    // JSON's true/false/null are not Python: the config holds none.
    format!("HK_LEAK = {cfg}\n{PY}")
}

/// The scan kernel's slug: its inputs, the split and the scan rules. A rescan under new rules or a
/// new split gets its own kernel, so an outdated scan still running never blocks the push.
fn slug_for(ws: &Ws, refs: &[String]) -> String {
    let split = crate::context::load_state(ws).ok().and_then(|s| s.split_sha).unwrap_or_default();
    crate::objective::kernel_slug(ws, &format!("leak-{}", slug_hash(refs, &split)))
}

fn slug_hash(refs: &[String], split: &str) -> String {
    let h = store::sha256_hex(format!("{}\nsplit {split}\nrules {SCAN_VERSION}", refs.join("\n")).as_bytes());
    h[..8].to_string()
}

/// Provenance, scans, and probes of provisional runs. Called from the active tick.
pub async fn advance(ws: &Ws, kg: &Kaggle) -> Result<()> {
    let comp = ops::load_comp(ws)?;
    // Only holdout-judged competitions have a holdout to leak.
    if !matches!(comp.scorer, crate::model::ScorerType::Holdout | crate::model::ScorerType::Adapter) {
        return Ok(());
    }
    enqueue(ws)?;
    // Provenance of notebook outputs: one pull each, once.
    for r in records(ws).into_values().filter(|r| r.kind == SourceKind::Kernel && !r.provenance_checked).take(3) {
        if let Ok((_, m)) = kg.kernel_pull_code(&r.reference).await {
            let uses = crate::corpus::meta_sources(&m, "competition_sources").iter().any(|c| c == &comp.competition);
            let why = uses.then(|| format!("its producer kernel {} mounted this competition's data", r.reference));
            update(ws, |x| {
                if let Some(e) = x.get_mut(&r.reference) {
                    e.provenance = why.clone();
                    e.provenance_checked = true;
                }
            })?;
        }
    }
    let krefs: BTreeSet<String> = records(ws).values().filter(|r| r.status == "scanning").map(|r| r.kref.clone()).collect();
    for k in &krefs {
        poll(ws, kg, k).await?;
    }
    // Up to MAX_SCAN_KERNELS at once; stop at the first push that finds no free session.
    loop {
        let recs = records(ws);
        let running = recs.values().filter(|r| r.status == "scanning").map(|r| r.kref.as_str()).collect::<BTreeSet<&str>>().len();
        if running >= MAX_SCAN_KERNELS {
            break;
        }
        let queued: Vec<Rec> = recs.values().cloned().collect();
        let batch = next_batch(&queued);
        if batch.is_empty() || !push(ws, kg, &batch).await? {
            break;
        }
    }
    recheck_waiting(ws, &comp)?;
    request_probes(ws, &comp)?;
    Ok(())
}

/// Push one scan kernel. True when it was pushed.
async fn push(ws: &Ws, kg: &Kaggle, batch: &[Rec]) -> Result<bool> {
    let Some(keys) = holdout_keys(ws) else { return Ok(false) };
    let comp = ops::load_comp(ws)?;
    let inputs: Vec<PublicInput> = batch.iter().map(|r| PublicInput { reference: r.reference.clone(), kind: r.kind, notebook: String::new() }).collect();
    let refs: Vec<String> = batch.iter().map(|r| r.reference.clone()).collect();
    let slug = slug_for(ws, &refs);
    let mut spec = JobSpec { slug: slug.clone(), title: slug.clone(), code: scan_code(&inputs, &keys, &comp), competition_sources: vec![comp.competition.clone()], dataset_sources: vec![], kernel_sources: vec![], model_sources: vec![], accel: Accel::Cpu, internet: false, docker_image: None };
    crate::nbinputs::attach(&mut spec, &inputs);
    let d = ws.root.join("leakscan").join("push").join(&slug);
    crate::paths::ensure_dir(&d)?;
    match kg.try_push_timed_keeping(&spec, &d, scan_timeout(refs.len()), 1).await {
        Ok(Some(k)) => {
            update(ws, |m| {
                for r in &refs {
                    if let Some(x) = m.get_mut(r) {
                        x.status = "scanning".into();
                        x.kref = k.clone();
                        x.pushed_at = Some(Utc::now());
                        x.tries += 1;
                        // An earlier refused push's error is history once this one is running.
                        x.error = None;
                    }
                }
            })?;
            ops::event(ws, "leakscan_pushed", json!({"kref": k, "inputs": refs}))?;
            Ok(true)
        }
        Ok(None) => Ok(false),
        Err(e) if crate::kjobs::is_transient_err(&e) => Ok(false),
        Err(e) => {
            // A refused push counts as a try, so a push that can never succeed ends (verdict
            // unknown) instead of retrying every tick.
            update(ws, |m| {
                for r in &refs {
                    if let Some(x) = m.get_mut(r) {
                        x.tries += 1;
                    }
                }
            })?;
            fail(ws, &refs, &store::tail(&format!("{e:#}"), 300))?;
            Ok(false)
        }
    }
}

async fn poll(ws: &Ws, kg: &Kaggle, kref: &str) -> Result<()> {
    let refs: Vec<String> = records(ws).values().filter(|r| r.status == "scanning" && r.kref == kref).map(|r| r.reference.clone()).collect();
    let s = match kg.status(kref).await {
        Ok(s) => s,
        Err(e) if crate::kjobs::is_transient_err(&e) => return Ok(()),
        Err(e) => return fail(ws, &refs, &store::tail(&format!("{e:#}"), 300)),
    };
    if !s.is_terminal() {
        let pushed = records(ws).get(refs.first().map(String::as_str).unwrap_or("")).and_then(|r| r.pushed_at);
        if pushed.map(|t| Utc::now() - t > chrono::Duration::from_std(scan_timeout(refs.len())).unwrap_or_default() + chrono::Duration::hours(1)).unwrap_or(false) {
            return fail(ws, &refs, "the scan kernel ran past its time limit");
        }
        return Ok(());
    }
    let out = ws.root.join("leakscan").join("out").join(kref.replace('/', "_"));
    let _ = std::fs::remove_dir_all(&out);
    let res: Option<BTreeMap<String, Value>> = match kg.output_matching(kref, &out, r"^hk_leakscan\.json$").await {
        Ok(_) => store::load_json(&out.join("hk_leakscan.json")).ok(),
        Err(e) if crate::kjobs::is_transient_err(&e) => return Ok(()),
        Err(_) => None,
    };
    let Some(res) = res.filter(|_| s == KStatus::Complete) else {
        return fail(ws, &refs, &format!("the scan kernel ended {s:?} without a result"));
    };
    let keys = holdout_keys(ws).unwrap_or_default();
    let cinfo: CompOut = res.get("_comp").and_then(|v| serde_json::from_value(v.clone()).ok()).unwrap_or_default();
    let recs = records(ws);
    let mut tainted = vec![];
    update(ws, |m| {
        for r in &refs {
            let Some(x) = m.get_mut(r) else { continue };
            let o: ScanOut = res.get(r).and_then(|v| serde_json::from_value(v.clone()).ok()).unwrap_or(ScanOut { missing: true, ..Default::default() });
            let (v, why) = judge(&o, keys.uids.len(), &cinfo, recs.get(r).and_then(|p| p.provenance.as_deref()));
            x.status = "done".into();
            x.verdict = Some(v);
            x.why = why;
            // Every holdout unit the input holds in any form: masked when it is tainted.
            x.hits = o.hits.iter().chain(o.id_hits.iter()).chain(o.row_hits.iter()).cloned().collect::<BTreeSet<String>>().into_iter().collect();
            x.opaque_share = if o.bytes > 0 { o.opaque_bytes as f64 / o.bytes as f64 } else { 0.0 };
            x.error = None;
            if v == Verdict::Tainted {
                tainted.push(format!("{r}: {}", x.why));
            }
        }
    })?;
    ops::event(ws, "leakscan_done", json!({"kref": kref, "inputs": refs, "tainted": tainted.len()}))?;
    if !tainted.is_empty() {
        ops::notify(
            &format!("hk {}: {} public input(s) saw the holdout", ws.slug, tainted.len()),
            &format!("{}\nThe holdout units they contain are masked out of acceptance; runs that can't be masked are provisional until an LB probe.", tainted.join("\n")),
        );
    }
    Ok(())
}

fn fail(ws: &Ws, refs: &[String], why: &str) -> Result<()> {
    update(ws, |m| {
        for r in refs {
            if let Some(x) = m.get_mut(r) {
                let again = x.tries < MAX_TRIES;
                x.status = if again { "queued".into() } else { "failed".into() };
                x.error = Some(why.to_string());
                if !again {
                    x.verdict = Some(Verdict::Unknown);
                    x.why = format!("could not be scanned: {why}");
                }
            }
        }
    })?;
    ops::event(ws, "leakscan_failed", json!({"inputs": refs, "error": why}))
}

/// What the inputs of these experiments mean for a run's acceptance.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RunLeak {
    /// Holdout units to leave out of acceptance (contained in a tainted, readable input).
    pub masked: BTreeSet<String>,
    /// Why the run can't be judged on the holdout at all.
    pub provisional: Option<String>,
    /// `ref: verdict` lines for the card.
    pub inputs: Vec<String>,
}

/// The leak status of runs mounting these inputs. Pure.
pub fn run_leak(inputs: &[PublicInput], recs: &BTreeMap<String, Rec>) -> RunLeak {
    let mut r = RunLeak::default();
    let mut why: Vec<String> = vec![];
    for i in inputs.iter().filter(|i| i.kind != SourceKind::Competition) {
        match recs.get(&i.reference) {
            None => why.push(format!("{} is not scanned yet", i.reference)),
            Some(x) if matches!(x.status.as_str(), "queued" | "scanning") => why.push(format!("the scan of {} is pending", i.reference)),
            Some(x) => {
                r.inputs.push(format!("{}: {:?}: {}", i.reference, x.verdict.unwrap_or(Verdict::Unknown), x.why));
                match x.verdict.unwrap_or(Verdict::Unknown) {
                    Verdict::Clean => {}
                    Verdict::Unknown => why.push(format!("{} can't be checked ({})", i.reference, x.why)),
                    Verdict::Tainted => {
                        if x.hits.is_empty() || x.opaque_share > OPAQUE_SHARE {
                            why.push(format!("{} saw the competition's train set and its use can't be masked ({})", i.reference, x.why));
                        } else {
                            r.masked.extend(x.hits.iter().cloned());
                        }
                    }
                }
            }
        }
    }
    if !why.is_empty() {
        r.provisional = Some(why.join("; "));
    }
    r
}

/// Public inputs an analysis kernel may mount on a holdout competition: only those whose scan
/// under the current split and rules came back Clean. An analysis prints whatever it reads, so
/// the masking that guards experiment scores can't cover it. Returns (attach, held: why).
pub fn clean_inputs(ws: &Ws, inputs: &[PublicInput]) -> (Vec<PublicInput>, Vec<String>) {
    let split = crate::context::load_state(ws).ok().and_then(|s| s.split_sha);
    clean_of(inputs, &records(ws), &split)
}

/// `clean_inputs` on given records. Pure.
pub fn clean_of(inputs: &[PublicInput], recs: &BTreeMap<String, Rec>, split: &Option<String>) -> (Vec<PublicInput>, Vec<String>) {
    let (mut ok, mut held) = (vec![], vec![]);
    for i in inputs {
        if i.kind == SourceKind::Competition {
            ok.push(i.clone());
            continue;
        }
        match recs.get(&i.reference) {
            Some(r) if r.status == "done" && !stale(r, split) && r.verdict == Some(Verdict::Clean) => ok.push(i.clone()),
            Some(r) if r.status == "done" && !stale(r, split) => held.push(format!("{} (leak scan: {:?})", i.reference, r.verdict.unwrap_or(Verdict::Unknown))),
            _ => held.push(format!("{} (leak scan not finished)", i.reference)),
        }
    }
    (ok, held)
}

/// The leak status of one experiment (its meta's public inputs). Fast when it mounts none.
pub fn for_exp(ws: &Ws, exp: &str) -> RunLeak {
    let inputs = crate::step::load_meta(ws, exp).map(|m: ExpMeta| m.public_inputs).unwrap_or_default();
    if inputs.iter().all(|i| i.kind == SourceKind::Competition) {
        return RunLeak::default();
    }
    run_leak(&inputs, &records(ws))
}

/// Copy a CSV without the rows whose `id_col` is in `drop`. Returns (data rows, rows kept).
pub fn filter_csv(src: &std::path::Path, dst: &std::path::Path, id_col: &str, drop: &BTreeSet<String>) -> Result<(usize, usize)> {
    let text = std::fs::read_to_string(src)?;
    let mut lines = text.lines().filter(|l| !l.trim().is_empty());
    let head = lines.next().unwrap_or_default();
    let idx = head.split(',').position(|h| h.trim().trim_matches('"') == id_col).ok_or_else(|| anyhow::anyhow!("{} has no {id_col} column", src.display()))?;
    let (mut total, mut kept) = (0, 0);
    let mut out = String::with_capacity(text.len());
    out.push_str(head);
    out.push('\n');
    for l in lines {
        total += 1;
        let id = l.split(',').nth(idx).map(|c| c.trim().trim_matches('"')).unwrap_or("");
        if !drop.contains(id) {
            kept += 1;
            out.push_str(l);
            out.push('\n');
        }
    }
    std::fs::write(dst, out)?;
    Ok((total, kept))
}

/// Too few clean units left after masking? Pure.
pub fn too_few_clean(total: usize, masked_in_holdout: usize) -> bool {
    let left = total.saturating_sub(masked_in_holdout);
    left < MIN_CLEAN_UNITS || (left as f64) < MIN_CLEAN_SHARE * total as f64
}

// ------------------------------------------------------------------ provisional runs

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Provisional {
    pub ts: DateTime<Utc>,
    pub exp: String,
    pub reason: String,
    /// The champion its acceptance compared it with (None: there was none).
    #[serde(default)]
    pub compared_with: Option<String>,
    /// Its acceptance would have promoted it.
    #[serde(default)]
    pub would_promote: bool,
    /// waiting | probe_requested | passed | leaked | undecided | cleared
    pub state: String,
    #[serde(default)]
    pub note: String,
}

pub fn provisional_all(ws: &Ws) -> BTreeMap<String, Provisional> {
    let rows: Vec<Provisional> = store::read_jsonl(&prov_path(ws)).unwrap_or_default();
    rows.into_iter().map(|p| (p.exp.clone(), p)).collect()
}

pub fn record_provisional(ws: &Ws, p: &Provisional) -> Result<()> {
    store::append_jsonl(&prov_path(ws), p)
}

/// Kept out of final picks: provisional and not cleared by an LB probe.
pub fn blocks_final(ws: &Ws, exp: &str) -> bool {
    provisional_all(ws).get(exp).map(|p| p.state != "passed").unwrap_or(false)
}

/// Open the LB probe of each provisional run that would have been promoted: always your submit
/// gate (a probe is a submission). Code competitions go through a package job (rehearsed first).
/// What a waiting provisional run's inputs say now that more scans have finished. Pure.
#[derive(Debug, PartialEq)]
pub enum Recheck {
    /// Every input scanned clean, nothing to mask: the holdout can be trusted as it is.
    Cleared,
    /// Still unjudgeable (a scan pending, an unknown input, unmaskable taint); the new reason.
    Still(String),
    /// Scans finished but some holdout units must be masked: the LB probe still decides.
    Masked,
}

pub fn recheck(leak: &RunLeak) -> Recheck {
    match (&leak.provisional, leak.masked.is_empty()) {
        (Some(why), _) => Recheck::Still(why.clone()),
        (None, true) => Recheck::Cleared,
        (None, false) => Recheck::Masked,
    }
}

/// Waiting provisional runs whose scans have since finished clean are cleared without an LB
/// probe (no submit, no gate); one that would have promoted is promoted on the same terms as a
/// passed probe (the champion it was compared with still holds, and it scores better).
fn recheck_waiting(ws: &Ws, comp: &crate::model::Comp) -> Result<()> {
    let waiting: Vec<Provisional> = provisional_all(ws).into_values().filter(|p| p.state == "waiting").collect();
    if waiting.is_empty() {
        return Ok(());
    }
    let rows: BTreeMap<String, crate::model::LedgerRow> = store::read_jsonl::<crate::model::LedgerRow>(&ws.ledger()).unwrap_or_default().into_iter().map(|r| (r.exp.clone(), r)).collect();
    for p in waiting {
        match recheck(&for_exp(ws, &p.exp)) {
            Recheck::Still(why) if why != p.reason => record_provisional(ws, &Provisional { ts: Utc::now(), reason: why, ..p.clone() })?,
            Recheck::Still(_) | Recheck::Masked => {}
            Recheck::Cleared => {
                let holdout = rows.get(&p.exp).and_then(|r| r.holdout);
                let promoted = match holdout.filter(|_| p.would_promote) {
                    Some(h) => crate::context::update_state(ws, |s| {
                        let same = s.champion.as_ref().map(|c| c.exp.clone()) == p.compared_with;
                        let better = s.champion.as_ref().map(|c| comp.direction.better(h, c.holdout)).unwrap_or(true);
                        if same && better {
                            s.prev_champion = s.champion.clone();
                            s.champion = Some(crate::model::Champion { exp: p.exp.clone(), holdout: h, lb: None });
                            s.champion_changed = true;
                            s.stall = 0;
                            true
                        } else {
                            false
                        }
                    })?,
                    None => false,
                };
                record_provisional(ws, &Provisional { ts: Utc::now(), state: "cleared".into(), note: format!("every input scanned clean{}", if promoted { "; promoted" } else { "" }), ..p.clone() })?;
                ops::event(ws, "provisional_cleared", json!({"exp": p.exp, "promoted": promoted}))?;
            }
        }
    }
    Ok(())
}

fn request_probes(ws: &Ws, comp: &crate::model::Comp) -> Result<()> {
    for p in provisional_all(ws).into_values().filter(|p| p.state == "waiting" && p.would_promote) {
        let opened = if comp.code.is_some() {
            match crate::package::start(ws, comp, &p.exp, "leak") {
                Ok(_) => Some("package job (your submit gate)".to_string()),
                Err(_) => None, // another package job runs: next tick
            }
        } else {
            let (summary, data) = ops::submit_gate_data(ws, &p.exp)?;
            Some(ops::open_gate(ws, "submit", &format!("{summary} [leak check]"), data)?)
        };
        if let Some(g) = opened {
            record_provisional(ws, &Provisional { ts: Utc::now(), state: "probe_requested".into(), note: format!("LB probe requested: {g}"), ..p.clone() })?;
            ops::notify(
                &format!("hk {}: {} needs an LB probe before it can count", ws.slug, p.exp),
                &format!("{}\nIts holdout can't be trusted: {}. Approve the probe to settle it.", p.exp, p.reason),
            );
        }
    }
    Ok(())
}

/// Transfer efficiency: how much of a holdout score shows on the LB. Pure.
pub fn efficiency(holdout: f64, lb: f64, dir: Direction) -> Option<f64> {
    let e = if dir == Direction::Max { lb / holdout } else { holdout / lb };
    e.is_finite().then_some(e)
}

/// Settle a probed provisional run: pass (and promote if the champion it was compared with is
/// still champion and it scores better) or mark it leaked. Pure decision.
pub fn settle(eff: f64, clean: &[f64]) -> Option<bool> {
    let floor = clean.iter().cloned().fold(f64::INFINITY, f64::min);
    floor.is_finite().then(|| eff >= RATIO_FLOOR * floor)
}

/// After an LB score (ops::record_lb).
pub fn on_lb(ws: &Ws, exp: &str, holdout: f64, lb: f64) -> Result<()> {
    let all = provisional_all(ws);
    let Some(p) = all.get(exp).filter(|p| matches!(p.state.as_str(), "waiting" | "probe_requested" | "undecided")) else { return Ok(()) };
    let comp = ops::load_comp(ws)?;
    let st = crate::context::load_state(ws)?;
    let Some(eff) = efficiency(holdout, lb, comp.direction) else { return Ok(()) };
    let clean: Vec<f64> = st.transfer.iter().filter(|t| t.exp != exp && !all.contains_key(&t.exp)).filter_map(|t| efficiency(t.holdout, t.lb, comp.direction)).collect();
    match settle(eff, &clean) {
        None => {
            record_provisional(ws, &Provisional { ts: Utc::now(), state: "undecided".into(), note: format!("LB {lb:.5}: no clean run has an LB probe to compare with"), ..p.clone() })?;
            ops::notify(&format!("hk {}: {exp}'s probe can't be judged yet", ws.slug), "No clean run has an LB probe in this split: probe the champion, then this settles.");
        }
        Some(true) => {
            let promoted = crate::context::update_state(ws, |s| {
                let same = s.champion.as_ref().map(|c| c.exp.clone()) == p.compared_with;
                let better = s.champion.as_ref().map(|c| comp.direction.better(holdout, c.holdout)).unwrap_or(true);
                if same && better && p.would_promote {
                    s.prev_champion = s.champion.clone();
                    s.champion = Some(crate::model::Champion { exp: exp.into(), holdout, lb: Some(lb) });
                    s.champion_changed = true;
                    s.stall = 0;
                    true
                } else {
                    false
                }
            })?;
            record_provisional(ws, &Provisional { ts: Utc::now(), state: "passed".into(), note: format!("LB {lb:.5}: transfer {eff:.3} vs clean floor {:.3}{}", clean.iter().cloned().fold(f64::INFINITY, f64::min), if promoted { "; promoted" } else { "" }), ..p.clone() })?;
            ops::event(ws, "provisional_passed", json!({"exp": exp, "lb": lb, "eff": eff, "promoted": promoted}))?;
        }
        Some(false) => {
            record_provisional(ws, &Provisional { ts: Utc::now(), state: "leaked".into(), note: format!("LB {lb:.5}: transfer {eff:.3} is below {RATIO_FLOOR} of the clean floor"), ..p.clone() })?;
            // Its inputs that weren't already tainted are now.
            let inputs = crate::step::load_meta(ws, exp).map(|m| m.public_inputs).unwrap_or_default();
            update(ws, |m| {
                for i in &inputs {
                    if let Some(x) = m.get_mut(&i.reference) {
                        if x.verdict != Some(Verdict::Tainted) {
                            x.verdict = Some(Verdict::Tainted);
                            x.hits.clear();
                            x.why = format!("{exp} used it and its LB probe did not transfer like clean runs (efficiency {eff:.3})");
                        }
                    }
                }
            })?;
            ops::event(ws, "provisional_leaked", json!({"exp": exp, "lb": lb, "eff": eff}))?;
            ops::notify(&format!("hk {}: {exp} leaked", ws.slug), &format!("Its LB {lb:.5} does not transfer like clean runs' (efficiency {eff:.3}). It never counts; its unverified inputs are now marked tainted."));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels() -> serde_json::Map<String, Value> {
        let mut m = serde_json::Map::new();
        for i in 0..20 {
            let nov = if i < 10 { "library" } else { "unseen" };
            m.insert(format!("m_unit{i:04}"), json!({"ik14": [format!("IKEY{i:010}")], "formula": if i % 2 == 0 { "C10H12O2" } else { "C9H10O3X" }, "novelty": nov, "smiles": ["CC(=O)O"]}));
        }
        m
    }

    #[test]
    fn a_rescan_under_new_rules_or_split_gets_its_own_kernel() {
        let refs = vec!["a/b".to_string(), "c/d".to_string()];
        assert_eq!(slug_hash(&refs, "s1"), slug_hash(&refs, "s1"));
        assert_ne!(slug_hash(&refs, "s1"), slug_hash(&refs, "s2"));
        // The 0.1.56 slug hashed the refs alone: the current rules must not reuse it.
        let old = store::sha256_hex(refs.join("\n").as_bytes());
        assert_ne!(slug_hash(&refs, "s1"), old[..8]);
    }

    #[test]
    fn outdated_scans_are_requeued_even_while_running() {
        let split = Some("s1".to_string());
        let mk = |status: &str, version: u32, sp: Option<&str>| Rec { reference: "a/b".into(), kind: SourceKind::Dataset, status: status.into(), kref: "k".into(), pushed_at: None, tries: 1, error: None, verdict: None, why: String::new(), hits: vec![], opaque_share: 0.0, split_sha: sp.map(String::from), provenance: None, provenance_checked: false, version };
        assert!(stale(&mk("scanning", 0, Some("s1")), &split), "old rules, still running");
        assert!(stale(&mk("scanning", SCAN_VERSION, Some("s0")), &split), "old split, still running");
        assert!(!stale(&mk("scanning", SCAN_VERSION, Some("s1")), &split), "current scan keeps running");
        assert!(!stale(&mk("done", SCAN_VERSION, Some("s1")), &split));
        assert!(stale(&mk("done", 1, Some("s1")), &split));
    }

    #[test]
    fn keys_are_unit_ids_and_unique_label_tokens() {
        let k = keys_from_labels(&labels());
        assert_eq!(k.uids.len(), 20);
        assert!(k.keys.contains_key("m_unit0003") && k.keys.contains_key("IKEY0000000003"));
        assert!(!k.keys.contains_key("C10H12O2"), "a repeated formula is no key");
    }

    #[test]
    fn verdicts_use_the_test_set_as_control() {
        let c = CompOut { n_holdout_rows: 100, n_test_rows: 400, n_test_ids: 400, error: None };
        let o = |row_h: usize, row_t: u64, id_h: usize, id_t: u64, opaque: u64| ScanOut {
            files: 3, bytes: 100, read_bytes: 100, opaque_bytes: opaque,
            row_hits: (0..row_h).map(|i| format!("r{i}")).collect(), row_test_hits: row_t,
            id_hits: (0..id_h).map(|i| format!("u{i}")).collect(), test_id_hits: id_t, ..Default::default()
        };
        // A public source shared with the competition: holdout and test rows alike.
        assert_eq!(judge(&o(30, 120, 0, 0, 0), 100, &c, None).0, Verdict::Clean);
        // Built from the train set: holdout rows, no test rows.
        assert_eq!(judge(&o(30, 2, 0, 0, 0), 100, &c, None).0, Verdict::Tainted);
        // Train ids, not test ids.
        assert_eq!(judge(&o(0, 0, 20, 0, 0), 100, &c, None).0, Verdict::Tainted);
        // Every id of the competition (an id-keyed feature table for train and test): clean.
        assert_eq!(judge(&o(0, 0, 90, 360, 0), 100, &c, None).0, Verdict::Clean);
        // Model weights with nothing found: can't tell.
        assert_eq!(judge(&o(0, 0, 0, 0, 90), 100, &c, None).0, Verdict::Unknown);
        // The producer mounted the competition.
        assert_eq!(judge(&o(0, 0, 0, 0, 90), 100, &c, Some("producer used it")).0, Verdict::Tainted);
        // No control measured (no test file): a holdout-only hit rate above 5% still taints.
        assert!(contrast(0.3, 0.0) && !contrast(0.04, 0.0) && !contrast(0.3, 0.2));
    }

    #[test]
    fn runs_are_masked_or_provisional() {
        let pi = |r: &str| PublicInput { reference: r.into(), kind: SourceKind::Dataset, notebook: String::new() };
        let rec = |r: &str, v: Verdict, hits: &[&str], opaque: f64, status: &str| Rec { reference: r.into(), kind: SourceKind::Dataset, status: status.into(), kref: String::new(), pushed_at: None, tries: 1, error: None, verdict: Some(v), why: "w".into(), hits: hits.iter().map(|s| s.to_string()).collect(), opaque_share: opaque, split_sha: None, provenance: None, provenance_checked: false, version: SCAN_VERSION };
        let mut recs = BTreeMap::new();
        recs.insert("a/lib".to_string(), rec("a/lib", Verdict::Clean, &["u1"], 0.0, "done"));
        recs.insert("b/train".to_string(), rec("b/train", Verdict::Tainted, &["u2", "u3"], 0.0, "done"));
        recs.insert("c/model".to_string(), rec("c/model", Verdict::Tainted, &[], 0.9, "done"));
        recs.insert("d/new".to_string(), rec("d/new", Verdict::Clean, &[], 0.0, "scanning"));
        let r = run_leak(&[pi("a/lib"), pi("b/train")], &recs);
        assert_eq!(r.masked, BTreeSet::from(["u2".to_string(), "u3".to_string()]));
        assert!(r.provisional.is_none());
        assert!(run_leak(&[pi("c/model")], &recs).provisional.unwrap().contains("can't be masked"));
        assert!(run_leak(&[pi("d/new")], &recs).provisional.unwrap().contains("pending"));
        assert!(run_leak(&[pi("e/unseen")], &recs).provisional.is_some());
        assert_eq!(run_leak(&[], &recs), RunLeak::default());
        assert!(too_few_clean(911, 700) && !too_few_clean(911, 300));
    }

    #[test]
    fn filter_csv_drops_masked_rows() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("p.csv"), "id,y\n1,0.2\n2,0.9\n\"3\",0.4\n").unwrap();
        let drop: BTreeSet<String> = ["2".to_string(), "3".to_string()].into();
        assert_eq!(filter_csv(&d.path().join("p.csv"), &d.path().join("q.csv"), "id", &drop).unwrap(), (3, 1));
        assert_eq!(std::fs::read_to_string(d.path().join("q.csv")).unwrap(), "id,y\n1,0.2\n");
    }

    #[test]
    fn probes_settle_by_transfer_efficiency() {
        // Clean runs: 0.147/0.382 and 0.157/0.407 (≈0.385).
        let clean = vec![efficiency(0.382, 0.147, Direction::Max).unwrap(), efficiency(0.407, 0.157, Direction::Max).unwrap()];
        assert_eq!(settle(efficiency(0.45, 0.17, Direction::Max).unwrap(), &clean), Some(true));
        assert_eq!(settle(efficiency(0.60, 0.15, Direction::Max).unwrap(), &clean), Some(false), "holdout up, LB flat: memorised");
        assert_eq!(settle(0.3, &[]), None);
    }

    #[test]
    fn scan_code_carries_mounts_and_keys() {
        let k = keys_from_labels(&labels());
        let comp = crate::model::Comp { competition: "comp-x".into(), train_file: "train.csv".into(), test_file: "test.csv".into(), id_col: "id".into(), target_cols: vec!["y".into()], ..Default::default() };
        let c = scan_code(&[PublicInput { reference: "bob/lib".into(), kind: SourceKind::Dataset, notebook: String::new() }], &k, &comp);
        assert!(c.starts_with("HK_LEAK = {") && c.contains("/kaggle/input/datasets/bob/lib") && c.contains("IKEY0000000003") && c.contains("hk_leakscan.json"));
        assert!(c.contains("\"comp_mounts\"") && c.contains("comp-x") && c.contains("\"train_file\":\"train.csv\""));
    }

    #[test]
    fn analyses_mount_only_inputs_scanned_clean_under_the_current_split() {
        let split = Some("s1".to_string());
        let rec = |status: &str, v: Option<Verdict>, sp: &str| Rec { reference: String::new(), kind: SourceKind::Dataset, status: status.into(), kref: String::new(), pushed_at: None, tries: 1, error: None, verdict: v, why: String::new(), hits: vec![], opaque_share: 0.0, split_sha: Some(sp.into()), provenance: None, provenance_checked: false, version: SCAN_VERSION };
        let mut recs = BTreeMap::new();
        recs.insert("a/clean".to_string(), rec("done", Some(Verdict::Clean), "s1"));
        recs.insert("a/old".to_string(), rec("done", Some(Verdict::Clean), "s0"));
        recs.insert("a/taint".to_string(), rec("done", Some(Verdict::Tainted), "s1"));
        recs.insert("a/run".to_string(), rec("scanning", None, "s1"));
        let inp = |r: &str, k: SourceKind| PublicInput { reference: r.into(), kind: k, notebook: String::new() };
        let all = vec![inp("a/clean", SourceKind::Dataset), inp("a/old", SourceKind::Dataset), inp("a/taint", SourceKind::Kernel), inp("a/run", SourceKind::Dataset), inp("a/none", SourceKind::Dataset), inp("other-comp", SourceKind::Competition)];
        let (ok, held) = clean_of(&all, &recs, &split);
        let names: Vec<&str> = ok.iter().map(|i| i.reference.as_str()).collect();
        assert_eq!(names, ["a/clean", "other-comp"]);
        assert_eq!(held.len(), 4, "{held:?}");
        assert!(held.iter().any(|h| h.contains("a/taint") && h.contains("Tainted")));
    }

    #[test]
    fn scans_run_in_small_batches_and_a_failed_input_alone() {
        let rec = |r: &str, tries: u32| Rec { reference: r.into(), kind: SourceKind::Dataset, status: "queued".into(), kref: String::new(), pushed_at: None, tries, error: None, verdict: None, why: String::new(), hits: vec![], opaque_share: 0.0, split_sha: None, provenance: None, provenance_checked: false, version: SCAN_VERSION };
        let fresh: Vec<Rec> = (0..10).map(|i| rec(&format!("a/d{i}"), 0)).collect();
        assert_eq!(next_batch(&fresh).len(), MAX_PER_KERNEL);
        let mut mixed = fresh.clone();
        mixed.push(rec("z/huge", 1));
        let b = next_batch(&mixed);
        assert_eq!(b.len(), 1, "a retry goes first, alone");
        assert_eq!(b[0].reference, "z/huge");
        assert_eq!(scan_timeout(1), Duration::from_secs(crate::kernel::FULL_TIMEOUT_S));
        assert_eq!(scan_timeout(4), SCAN_TIMEOUT);
        assert!(next_batch(&[]).is_empty());
    }

    #[test]
    fn a_run_waiting_on_scans_that_come_back_clean_needs_no_probe() {
        let rec = |r: &str, status: &str, v: Option<Verdict>, hits: &[&str]| Rec { reference: r.into(), kind: SourceKind::Dataset, status: status.into(), kref: String::new(), pushed_at: None, tries: 1, error: None, verdict: v, why: "w".into(), hits: hits.iter().map(|s| s.to_string()).collect(), opaque_share: 0.0, split_sha: None, provenance: None, provenance_checked: false, version: SCAN_VERSION };
        let inp = |r: &str| PublicInput { reference: r.into(), kind: SourceKind::Dataset, notebook: String::new() };
        let ins = vec![inp("a/wheel"), inp("a/lib")];
        let mut recs = BTreeMap::new();
        recs.insert("a/wheel".to_string(), rec("a/wheel", "scanning", None, &[]));
        recs.insert("a/lib".to_string(), rec("a/lib", "done", Some(Verdict::Clean), &[]));
        assert!(matches!(recheck(&run_leak(&ins, &recs)), Recheck::Still(w) if w.contains("pending")));
        recs.insert("a/wheel".to_string(), rec("a/wheel", "done", Some(Verdict::Clean), &[]));
        assert_eq!(recheck(&run_leak(&ins, &recs)), Recheck::Cleared);
        recs.insert("a/wheel".to_string(), rec("a/wheel", "done", Some(Verdict::Tainted), &["m1"]));
        assert_eq!(recheck(&run_leak(&ins, &recs)), Recheck::Masked, "masking needs the probe");
        recs.insert("a/wheel".to_string(), rec("a/wheel", "done", Some(Verdict::Unknown), &[]));
        assert!(matches!(recheck(&run_leak(&ins, &recs)), Recheck::Still(_)), "unknown stays provisional");
    }
}
