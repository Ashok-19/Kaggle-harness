//! Holdout leaks through public inputs. The holdout is carved from the competition's train set;
//! a public dataset, model or notebook output built from the full train set contains the
//! holdout's answers, so a run that mounts it can score high on the holdout by lookup and win
//! acceptance on memorised data. This module decides that in code:
//!
//! - **Scan** (`advance`, every active tick): every public input any experiment mounts is scanned
//!   once per split epoch by a harness CPU kernel (`kit/leakscan.py`). The kernel searches the
//!   input's files (raw bytes; gz, zip and parquet unpacked) for the holdout units' answer keys:
//!   their unit ids and the label strings unique to one unit (adapter labels such as InChIKey14).
//! - **Provenance**: a notebook output whose producer kernel mounted this competition saw its
//!   train set.
//! - **Verdict** (`judge`, pure): Tainted when the producer used the competition, or the input
//!   holds ≥ 5% of the holdout's own unit ids, or ≥ 5% of the answers of the holdout units the
//!   adapter labels as in no public library (`novelty: unseen`): neither can be there unless the
//!   input saw the competition's train set. Unknown when no hit and over half its bytes are
//!   model weights (no lookup to find), or it could not be scanned. Clean otherwise: hits on
//!   public-library molecules are legitimate lookup the test also offers.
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
pub const SCAN_TIMEOUT: Duration = Duration::from_secs(5 * 3600);
/// Inputs one scan kernel mounts.
pub const MAX_PER_KERNEL: usize = 20;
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
    #[serde(default)]
    pub errors: Vec<String>,
    #[serde(default)]
    pub missing: bool,
}

/// The holdout's answer keys: units, token -> units, and each unit's stratum (adapter labels).
#[derive(Clone, Debug, Default)]
pub struct Keys {
    pub uids: Vec<String>,
    pub keys: BTreeMap<String, Vec<String>>,
    pub strata: BTreeMap<String, String>,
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
        if let Some(s) = l.get("novelty").or_else(|| l.get("strata")).and_then(|x| x.as_str()) {
            k.strata.insert(u.clone(), s.to_string());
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

/// The holdout's keys: adapter labels when present, else the holdout ids that are tokens.
pub fn holdout_keys(ws: &Ws) -> Option<Keys> {
    if let Ok(l) = store::load_json::<serde_json::Map<String, Value>>(&ws.split_dir().join("holdout_labels.json")) {
        return Some(keys_from_labels(&l));
    }
    let split = crate::step::load_split(ws).ok()?;
    let mut k = Keys::default();
    for u in split.holdout_ids {
        if is_token(&u) {
            k.keys.insert(u.clone(), vec![u.clone()]);
        }
        k.uids.push(u);
    }
    Some(k)
}

/// The verdict on one scanned input. `unseen`: holdout units in no public library. Pure.
pub fn judge(out: &ScanOut, n_uids: usize, unseen: &BTreeSet<String>, provenance: Option<&str>) -> (Verdict, String) {
    let opaque = if out.bytes > 0 { out.opaque_bytes as f64 / out.bytes as f64 } else { 0.0 };
    let id_rate = if n_uids > 0 { out.id_hits.len() as f64 / n_uids as f64 } else { 0.0 };
    let unseen_hits = out.hits.iter().filter(|u| unseen.contains(*u)).count();
    let unseen_rate = if unseen.is_empty() { 0.0 } else { unseen_hits as f64 / unseen.len() as f64 };
    if let Some(p) = provenance {
        return (Verdict::Tainted, p.to_string());
    }
    if id_rate >= TAINT_RATE {
        return (Verdict::Tainted, format!("contains {} of the {n_uids} holdout unit ids ({:.0}%): built from the competition's train set", out.id_hits.len(), id_rate * 100.0));
    }
    if unseen_rate >= TAINT_RATE {
        return (Verdict::Tainted, format!("contains the answers of {unseen_hits} of {} holdout units that are in no public library ({:.0}%): built from the competition's train set", unseen.len(), unseen_rate * 100.0));
    }
    if out.missing {
        return (Verdict::Unknown, "not found where Kaggle mounts it".into());
    }
    let unread = out.bytes.saturating_sub(out.read_bytes);
    if out.bytes > 0 && unread as f64 > 0.5 * out.bytes as f64 {
        return (Verdict::Unknown, format!("{:.0}% of its bytes could not be read", unread as f64 / out.bytes as f64 * 100.0));
    }
    if opaque > OPAQUE_SHARE {
        return (Verdict::Unknown, format!("{:.0}% of its bytes are model weights: a model trained on the holdout leaves no key to find", opaque * 100.0));
    }
    (Verdict::Clean, format!("{} holdout answers found ({} of them public-library units), no sign it saw the competition's train set", out.hits.len(), out.hits.len() - unseen_hits))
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

/// Queue every used input not scanned under the current split.
pub fn enqueue(ws: &Ws) -> Result<usize> {
    let split = crate::context::load_state(ws).ok().and_then(|s| s.split_sha);
    let recs = records(ws);
    let todo: Vec<PublicInput> = used_inputs(ws).into_iter().filter(|i| recs.get(&i.reference).map(|r| r.split_sha != split && r.status != "scanning").unwrap_or(true)).collect();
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
            };
            m.insert(i.reference.clone(), rec);
        }
    })?;
    Ok(todo.len())
}

/// The scan kernel's code for these inputs. Pure.
pub fn scan_code(inputs: &[PublicInput], k: &Keys) -> String {
    let mounts: BTreeMap<&str, Vec<String>> = inputs.iter().map(|i| (i.reference.as_str(), crate::nbinputs::mount_paths(i))).collect();
    let cfg = json!({"mounts": mounts, "keys": k.keys, "uids": k.uids, "max_file_bytes": 4u64 << 30});
    format!("HK_LEAK = {cfg}\n{PY}")
}

fn slug_for(ws: &Ws, refs: &[String]) -> String {
    let h = store::sha256_hex(refs.join("\n").as_bytes());
    crate::objective::kernel_slug(ws, &format!("leak-{}", &h[..8]))
}

/// Provenance, scans, and probes of provisional runs. Called from the active tick.
pub async fn advance(ws: &Ws, kg: &Kaggle) -> Result<()> {
    enqueue(ws)?;
    let comp = ops::load_comp(ws)?;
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
    let recs = records(ws);
    let scanning: Vec<Rec> = recs.values().filter(|r| r.status == "scanning").cloned().collect();
    if let Some(r) = scanning.first() {
        poll(ws, kg, &r.kref).await?;
    } else {
        let batch: Vec<Rec> = recs.values().filter(|r| r.status == "queued").take(MAX_PER_KERNEL).cloned().collect();
        if !batch.is_empty() {
            push(ws, kg, &batch).await?;
        }
    }
    request_probes(ws, &comp)?;
    Ok(())
}

async fn push(ws: &Ws, kg: &Kaggle, batch: &[Rec]) -> Result<()> {
    let Some(keys) = holdout_keys(ws) else { return Ok(()) };
    let inputs: Vec<PublicInput> = batch.iter().map(|r| PublicInput { reference: r.reference.clone(), kind: r.kind, notebook: String::new() }).collect();
    let refs: Vec<String> = batch.iter().map(|r| r.reference.clone()).collect();
    let slug = slug_for(ws, &refs);
    let mut spec = JobSpec { slug: slug.clone(), title: slug.clone(), code: scan_code(&inputs, &keys), competition_sources: vec![], dataset_sources: vec![], kernel_sources: vec![], model_sources: vec![], accel: Accel::Cpu, internet: false, docker_image: None };
    crate::nbinputs::attach(&mut spec, &inputs);
    let d = ws.root.join("leakscan").join("push").join(&slug);
    crate::paths::ensure_dir(&d)?;
    match kg.try_push_timed(&spec, &d, SCAN_TIMEOUT).await {
        Ok(Some(k)) => {
            update(ws, |m| {
                for r in &refs {
                    if let Some(x) = m.get_mut(r) {
                        x.status = "scanning".into();
                        x.kref = k.clone();
                        x.pushed_at = Some(Utc::now());
                        x.tries += 1;
                    }
                }
            })?;
            ops::event(ws, "leakscan_pushed", json!({"kref": k, "inputs": refs}))?;
        }
        Ok(None) => {}
        Err(e) if crate::kjobs::is_transient_err(&e) => {}
        Err(e) => fail(ws, &refs, &store::tail(&format!("{e:#}"), 300))?,
    }
    Ok(())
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
        if pushed.map(|t| Utc::now() - t > chrono::Duration::from_std(SCAN_TIMEOUT).unwrap_or_default() + chrono::Duration::hours(1)).unwrap_or(false) {
            return fail(ws, &refs, "the scan kernel ran past its time limit");
        }
        return Ok(());
    }
    let out = ws.root.join("leakscan").join("out").join(kref.replace('/', "_"));
    let _ = std::fs::remove_dir_all(&out);
    let res: Option<BTreeMap<String, ScanOut>> = match kg.output_matching(kref, &out, r"^hk_leakscan\.json$").await {
        Ok(_) => store::load_json(&out.join("hk_leakscan.json")).ok(),
        Err(e) if crate::kjobs::is_transient_err(&e) => return Ok(()),
        Err(_) => None,
    };
    let Some(res) = res.filter(|_| s == KStatus::Complete) else {
        return fail(ws, &refs, &format!("the scan kernel ended {s:?} without a result"));
    };
    let keys = holdout_keys(ws).unwrap_or_default();
    let unseen: BTreeSet<String> = keys.strata.iter().filter(|(_, s)| s.as_str() == "unseen").map(|(u, _)| u.clone()).collect();
    let recs = records(ws);
    let mut tainted = vec![];
    update(ws, |m| {
        for r in &refs {
            let Some(x) = m.get_mut(r) else { continue };
            let o = res.get(r).cloned().unwrap_or(ScanOut { missing: true, ..Default::default() });
            let (v, why) = judge(&o, keys.uids.len(), &unseen, recs.get(r).and_then(|p| p.provenance.as_deref()));
            x.status = "done".into();
            x.verdict = Some(v);
            x.why = why;
            x.hits = o.hits.clone();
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

/// The leak status of one experiment (its meta's public inputs). Fast when it mounts none.
pub fn for_exp(ws: &Ws, exp: &str) -> RunLeak {
    let inputs = crate::step::load_meta(ws, exp).map(|m: ExpMeta| m.public_inputs).unwrap_or_default();
    if inputs.iter().all(|i| i.kind == SourceKind::Competition) {
        return RunLeak::default();
    }
    run_leak(&inputs, &records(ws))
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
    /// waiting | probe_requested | passed | leaked | undecided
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
    fn keys_are_unit_ids_and_unique_label_tokens() {
        let k = keys_from_labels(&labels());
        assert_eq!(k.uids.len(), 20);
        assert!(k.keys.contains_key("m_unit0003") && k.keys.contains_key("IKEY0000000003"));
        assert!(!k.keys.contains_key("C10H12O2"), "a repeated formula is no key");
        assert_eq!(k.strata["m_unit0015"], "unseen");
    }

    #[test]
    fn verdicts() {
        let unseen: BTreeSet<String> = (10..20).map(|i| format!("m_unit{i:04}")).collect();
        let o = |hits: Vec<usize>, ids: Vec<usize>, opaque: u64| ScanOut { files: 3, bytes: 100, read_bytes: 100, opaque_bytes: opaque, hits: hits.iter().map(|i| format!("m_unit{i:04}")).collect(), id_hits: ids.iter().map(|i| format!("m_unit{i:04}")).collect(), ..Default::default() };
        // A public library: library molecules only.
        assert_eq!(judge(&o(vec![0, 1, 2, 3], vec![], 0), 20, &unseen, None).0, Verdict::Clean);
        // Contains answers only the competition has.
        assert_eq!(judge(&o(vec![0, 12], vec![], 0), 20, &unseen, None).0, Verdict::Tainted);
        // Contains the competition's own unit ids.
        assert_eq!(judge(&o(vec![1], vec![1], 0), 20, &unseen, None).0, Verdict::Tainted);
        // Model weights with no key: can't tell.
        assert_eq!(judge(&o(vec![], vec![], 90), 20, &unseen, None).0, Verdict::Unknown);
        // The producer mounted the competition.
        assert_eq!(judge(&o(vec![], vec![], 90), 20, &unseen, Some("producer used it")).0, Verdict::Tainted);
    }

    #[test]
    fn runs_are_masked_or_provisional() {
        let pi = |r: &str| PublicInput { reference: r.into(), kind: SourceKind::Dataset, notebook: String::new() };
        let rec = |r: &str, v: Verdict, hits: &[&str], opaque: f64, status: &str| Rec { reference: r.into(), kind: SourceKind::Dataset, status: status.into(), kref: String::new(), pushed_at: None, tries: 1, error: None, verdict: Some(v), why: "w".into(), hits: hits.iter().map(|s| s.to_string()).collect(), opaque_share: opaque, split_sha: None, provenance: None, provenance_checked: false };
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
        let c = scan_code(&[PublicInput { reference: "bob/lib".into(), kind: SourceKind::Dataset, notebook: String::new() }], &k);
        assert!(c.starts_with("HK_LEAK = {") && c.contains("/kaggle/input/datasets/bob/lib") && c.contains("IKEY0000000003") && c.contains("hk_leakscan.json"));
    }
}
