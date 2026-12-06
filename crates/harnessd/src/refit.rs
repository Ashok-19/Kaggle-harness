//! Endgame refit (wave-2 E2; docs/mechanics.md §6).
//!
//! When the final-pick gate opens (T-72h), each pick (each member of a pick that is a harness
//! blend; at most `REFIT_MAX_KERNELS` kernels in all) is retrained on Kaggle on fit + open
//! holdout (the canary, when the split has one, is part of the open holdout here): the full
//! run's exact kernel solution, with its `hk.freeze` values, predicting the sealed vault rows and
//! test. The vault stays sealed: a refit data kernel cuts the labelled rows and the vault's
//! features without labels, so no vault label is ever on a refit kernel's machine.
//!
//! Leak rules (docs/wave2-critique.md §5):
//! - Under a time scheme the vault's blocks sit between open holdout blocks (`vault::carve`
//!   hashes whole blocks). A refit trained on later open blocks would see the vault's future,
//!   and its vault check would be optimistic. So under a time scheme the refit adds only open
//!   holdout rows earlier than the first vault row minus the purge (`refit_rows`); the vault
//!   check then compares models that see no later blocks.
//! - `hk.cv_splits` drops rows without a fold, so the added rows get fold ids (`refit_split`).
//!
//! Refits are compute only. Each finished pick's vault check is written into the open gate
//! (`ops::update_open_gate`; the gate's rev changes). Nothing here submits: the user chooses per
//! pick (`hk gate choose`, `gate.choose`), and approving the gate submits the chosen files
//! (`ops::submit_finals` / `ops::final_files`). Refits not finished at approval: as-is.

use crate::kernel::{self, Split};
use crate::kjobs::{Accel, JobSpec, KStatus, Kaggle};
use crate::model::{Comp, GateStatus, JobRecord, ScorerType};
use crate::paths::Ws;
use crate::{ops, store, vault};
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// At most this many refit kernels per competition (members of blends count one each).
pub const REFIT_MAX_KERNELS: usize = 6;
const DATA_TIMEOUT: Duration = Duration::from_secs(3600);
/// Infrastructure failures (no result line, a Kaggle error) are retried once; a solution that
/// reports a failure is not.
const MAX_FAILURES: u32 = 2;

/// One harness kernel of the refit (the data kernel, or one member's refit).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Job {
    #[serde(default)]
    pub kref: String,
    /// "" (to push) | "pending" | "done" | "failed"
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub failures: u32,
    #[serde(default)]
    pub pushed_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub error: Option<String>,
}

impl Job {
    fn terminal(&self) -> bool {
        matches!(self.status.as_str(), "done" | "failed")
    }
}

/// One final pick's refit plan.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct PickPlan {
    pub exp: String,
    /// (member exp, weight): a single pick is itself × 1; a harness blend its members.
    pub members: Vec<(String, f64)>,
    /// The blend averages ranks (AUC).
    #[serde(default)]
    pub rank: bool,
    pub eligible: bool,
    #[serde(default)]
    pub why: Option<String>,
    /// Its final status ("as-is only", "failed" or "done") is in the gate.
    #[serde(default)]
    pub reported: bool,
}

/// `split/refit.json`: the refits of one final-pick gate.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Refit {
    pub gate: String,
    pub split_sha: String,
    pub picks: Vec<PickPlan>,
    #[serde(default)]
    pub n_added: usize,
    #[serde(default)]
    pub n_excluded: usize,
    #[serde(default)]
    pub leak_note: Option<String>,
    #[serde(default)]
    pub data: Job,
    /// member exp -> its refit kernel.
    #[serde(default)]
    pub jobs: BTreeMap<String, Job>,
    /// member exp -> the full run's `hk.freeze` values.
    #[serde(default)]
    pub frozen: BTreeMap<String, Value>,
}

fn path(ws: &Ws) -> PathBuf {
    ws.split_dir().join("refit.json")
}

pub fn load(ws: &Ws) -> Option<Refit> {
    store::load_json(&path(ws)).ok()
}

fn save(ws: &Ws, r: &Refit) -> Result<()> {
    store::save_json(&path(ws), r)
}

/// Where a member's refit kernel output goes (`jobs/<exp>/refit/out`).
pub fn out_dir(ws: &Ws, exp: &str) -> PathBuf {
    ws.jobs_dir().join(exp).join("refit").join("out")
}

fn full_out(ws: &Ws, exp: &str) -> PathBuf {
    ws.jobs_dir().join(exp).join("full").join("out")
}

/// A pick's refit entry in the final-pick gate's data (`refits.<exp>`), if any.
pub fn pick_refit(data: &Value, exp: &str) -> Option<Value> {
    data.get("refits").and_then(|r| r.get(exp)).cloned()
}

// ---------------------------------------------------------------- pure rules

/// The open holdout ids the refit adds to training, how many open rows it leaves out, and why.
/// Every open holdout row (canary included) under a non-time scheme. Under a time scheme only
/// rows whose time key is before the first vault row's minus the purge, so the refit never sees
/// the vault's future and its vault check stays honest; rows without a time key are left out.
/// Pure.
pub fn refit_rows(split: &Split, vault: &HashSet<String>) -> (Vec<String>, usize, Option<String>) {
    let open: Vec<&String> = split.holdout_ids.iter().filter(|i| !vault.contains(*i)).collect();
    if !split.scheme().is_time() {
        return (open.into_iter().cloned().collect(), 0, None);
    }
    let keys = split.extra.get("keys").and_then(|k| k.as_object());
    let key = |id: &str| keys.and_then(|k| k.get(id)).and_then(|v| v.as_f64());
    let purge = split.extra.get("purge").and_then(|p| p.as_f64()).unwrap_or(0.0).max(0.0);
    let Some(first) = vault.iter().filter_map(|v| key(v)).reduce(f64::min) else {
        return (vec![], open.len(), Some("time scheme without time keys for the vault rows: no open row can be shown to precede the vault".into()));
    };
    let cut = first - purge;
    let added: Vec<String> = open.iter().filter(|i| key(i).map(|t| t < cut).unwrap_or(false)).map(|i| (*i).clone()).collect();
    let excluded = open.len() - added.len();
    let note = (excluded > 0).then(|| format!("time scheme: {excluded} open holdout rows at or after the first vault block (minus the purge {purge}) are left out, so the refit never sees the vault's future"));
    (added, excluded, note)
}

/// The refit kernel's split: the vault rows are its holdout (predicted, never labelled), and the
/// added rows get fold ids so `hk.cv_splits` / `hk.folds` keep them. Time schemes: one new last
/// block (fold max + 1; the added rows are later than the fit side). Otherwise a stable hash of
/// the row's block (its group, so a group stays in one fold) or id onto the existing folds.
/// Pure.
pub fn refit_split(split: &Split, vault: &[String], added: &[String], blocks: Option<&HashMap<String, String>>) -> Split {
    let mut folds = split.folds.clone();
    let ks: Vec<i32> = folds.values().copied().filter(|f| *f >= 0).collect::<BTreeSet<i32>>().into_iter().collect();
    if split.scheme().is_time() {
        let next = ks.last().map(|k| k + 1).unwrap_or(0);
        for a in added {
            folds.insert(a.clone(), next);
        }
    } else {
        let ks = if ks.is_empty() { vec![0] } else { ks };
        for a in added {
            let key = blocks.and_then(|b| b.get(a)).cloned().unwrap_or_else(|| a.clone());
            let h = store::sha256_hex(format!("refit|{}|{key}", split.seed).as_bytes());
            let v = u32::from_str_radix(&h[..8], 16).unwrap_or(0) as usize;
            folds.insert(a.clone(), ks[v % ks.len()]);
        }
    }
    Split { holdout_ids: vault.to_vec(), folds, seed: split.seed, extra: split.extra.clone() }
}

/// The refit data kernel's script: the original split (holdout and gap rows), the vault ids and
/// the rows to add, then `kit/isolate_job.py` in refit mode.
pub fn assemble_data(comp: &Comp, split: &Split, vault: &[String], added: &[String]) -> Result<String> {
    let cfg = json!({
        "competition": comp.competition, "slug": comp.slug, "task": comp.task, "id_col": comp.id_col,
        "target_cols": comp.target_cols, "train_file": comp.train_file, "test_file": comp.test_file,
        "sample_submission": comp.sample_submission, "mode": "refit",
        "split_b64": kernel::split_b64_pub(split)?,
        "vault_b64": kernel::ids_b64(vault)?, "add_b64": kernel::ids_b64(added)?,
    })
    .to_string();
    Ok(format!("# === hk refit data config ===\nimport json\nHK_CONFIG = json.loads({})\n# === hk data job ===\n{}\n", serde_json::to_string(&cfg)?, crate::isolate::ISOLATE_JOB))
}

/// Members and weights of a harness blend (its `blend` event), else None.
fn blend_members(ws: &Ws, exp: &str) -> Option<Vec<(String, f64)>> {
    let evs: Vec<crate::model::Event> = crate::events::read_all(ws);
    let e = evs.iter().rev().find(|e| e.kind == "blend" && e.data["exp"].as_str() == Some(exp))?;
    serde_json::from_value(e.data["weights"].clone()).ok()
}

/// Why a member can't be refitted, if it can't. Records its frozen values.
fn member_problem(ws: &Ws, m: &str, frozen: &mut BTreeMap<String, Value>) -> Option<String> {
    let sol = ws.jobs_dir().join(m).join("kernel_solution.py");
    let Ok(src) = std::fs::read_to_string(&sol) else { return Some(format!("as-is only: {m} has no kernel solution on disk")) };
    if !full_out(ws, m).join("hk_holdout_preds.csv").exists() || !full_out(ws, m).join("submission.csv").exists() {
        return Some(format!("as-is only: {m}'s full-run predictions are missing"));
    }
    let lint = crate::lint::refit_eligible(&src);
    if !lint.ok {
        let more = if lint.problems.len() > 1 { format!(" (+{} more)", lint.problems.len() - 1) } else { String::new() };
        return Some(format!("as-is only: {m}: {}{more}", lint.problems.first().cloned().unwrap_or_default()));
    }
    let res = std::fs::read_to_string(ws.jobs_dir().join(m).join("full").join("log.txt")).ok().and_then(|l| kernel::parse_result(&l));
    let fz = res.and_then(|r| r.frozen).filter(|f| f.as_object().map(|o| !o.is_empty()).unwrap_or(false));
    match fz {
        Some(f) => {
            frozen.insert(m.to_string(), f);
        }
        None if src.contains("freeze(") => return Some(format!("as-is only: {m}'s full run recorded no hk.freeze values (rerun it with the current kit)")),
        None => {}
    }
    None
}

/// Plan the refits of the gate's picks: eligibility in code, the kernel cap, the time-scheme
/// rule. Local and light (one AST lint per member).
pub fn plan(ws: &Ws, comp: &Comp, gate: &str, picks: &[String]) -> Result<Refit> {
    let mut r = Refit { gate: gate.to_string(), ..Default::default() };
    let mut global = if comp.scorer != ScorerType::Holdout {
        Some(format!("as-is only: refits cover tabular holdout competitions (this one is {:?})", comp.scorer))
    } else if comp.code.is_some() {
        Some("as-is only: a code competition's refit needs a new package rehearsal".to_string())
    } else if !vault::labels_path(ws).exists() {
        Some("as-is only: this split has no vault to check a refit on".to_string())
    } else {
        None
    };
    if global.is_none() {
        match crate::step::load_split(ws) {
            Ok(split) => {
                r.split_sha = crate::isolate::split_sha(&split);
                let v: HashSet<String> = vault::vault_ids(ws, &comp.id_col)?.into_iter().collect();
                let (added, excluded, note) = refit_rows(&split, &v);
                r.n_added = added.len();
                r.n_excluded = excluded;
                r.leak_note = note.clone();
                if added.is_empty() {
                    global = Some(format!("as-is only: {}", note.unwrap_or_else(|| "no open holdout rows to add".into())));
                }
            }
            Err(e) => global = Some(format!("as-is only: {e:#}")),
        }
    }
    let mut taken: Vec<String> = vec![];
    for exp in picks {
        let members = blend_members(ws, exp).unwrap_or_else(|| vec![(exp.clone(), 1.0)]);
        let mut why = global.clone();
        if why.is_none() {
            why = members.iter().find_map(|(m, _)| member_problem(ws, m, &mut r.frozen));
        }
        let new: Vec<String> = members.iter().map(|(m, _)| m.clone()).filter(|m| !taken.contains(m)).collect();
        if why.is_none() && taken.len() + new.len() > REFIT_MAX_KERNELS {
            why = Some(format!("as-is only: {} more refit kernels would pass the cap of {REFIT_MAX_KERNELS}", new.len()));
        }
        if why.is_none() {
            for m in new {
                r.jobs.entry(m.clone()).or_default();
                taken.push(m);
            }
        }
        r.picks.push(PickPlan { exp: exp.clone(), members, rank: comp.metric == "auc", eligible: why.is_none(), why, reported: false });
    }
    Ok(r)
}

// ---------------------------------------------------------------- the loop

/// One step of the gate's refits (called by `daemon::final_pick` each tick while the gate is
/// open): plan once, push or poll the Kaggle kernels, then write finished picks into the gate.
/// Never submits anything.
pub async fn advance(ws: &Ws, comp: &Comp, gate: &str) -> Result<()> {
    let Some(g) = ops::gates(ws)?.get(gate).cloned() else { return Ok(()) };
    if g.status != GateStatus::Open || g.kind != "final_pick" {
        return Ok(());
    }
    let mut r = match load(ws).filter(|r| r.gate == gate) {
        Some(r) => r,
        None => {
            let picks: Vec<String> = g.data.get("picks").and_then(|p| serde_json::from_value(p.clone()).ok()).unwrap_or_default();
            let r = plan(ws, comp, gate, &picks)?;
            save(ws, &r)?;
            ops::event(ws, "refit_planned", json!({"gate": gate, "kernels": r.jobs.len(), "added": r.n_added, "excluded": r.n_excluded,
                "picks": r.picks.iter().map(|p| json!({"exp": p.exp, "eligible": p.eligible, "why": p.why})).collect::<Vec<_>>()}))?;
            r
        }
    };
    if r.jobs.values().any(|j| !j.terminal()) {
        let kg = Kaggle::new()?;
        let res = step_kaggle(ws, comp, &kg, &mut r).await;
        save(ws, &r)?;
        res?;
    }
    report(ws, comp, &mut r)?;
    save(ws, &r)
}

fn fail_all(r: &mut Refit, why: &str) {
    for j in r.jobs.values_mut().filter(|j| !j.terminal()) {
        j.status = "failed".into();
        j.error = Some(why.to_string());
    }
}

/// A failed attempt: retried once (status "" = push again) unless `final_`.
fn failed(j: &mut Job, why: String, final_: bool) {
    j.failures += 1;
    j.error = Some(store::tail(&why, 400));
    j.status = if final_ || j.failures >= MAX_FAILURES { "failed".into() } else { String::new() };
}

/// Poll a pending kernel. Some(status) once terminal.
async fn poll(kg: &Kaggle, j: &mut Job) -> Result<Option<KStatus>> {
    let s = match kg.status(&j.kref).await {
        Ok(s) => s,
        Err(e) if crate::kjobs::is_transient_err(&e) => return Ok(None),
        Err(e) => return Err(e),
    };
    if s.is_terminal() {
        return Ok(Some(s));
    }
    if let KStatus::Unknown(t) = &s {
        if j.pushed_at.map(|t0| Utc::now() - t0 > chrono::Duration::minutes(20)).unwrap_or(true) {
            failed(j, format!("unknown to Kaggle: {t}"), false);
        }
    }
    Ok(None)
}

async fn step_kaggle(ws: &Ws, comp: &Comp, kg: &Kaggle, r: &mut Refit) -> Result<()> {
    let split = crate::step::load_split(ws)?;
    if crate::isolate::split_sha(&split) != r.split_sha {
        fail_all(r, "the split changed after the final-pick gate opened");
        return Ok(());
    }
    let vault = vault::vault_ids(ws, &comp.id_col)?;
    let vset: HashSet<String> = vault.iter().cloned().collect();
    let (added, _, _) = refit_rows(&split, &vset);
    // 1. The refit data kernel (fit + open holdout labelled; vault features only).
    match r.data.status.as_str() {
        "done" => {}
        "failed" => {
            let why = format!("the refit data kernel failed: {}", r.data.error.clone().unwrap_or_default());
            fail_all(r, &why);
            return Ok(());
        }
        "pending" => {
            let Some(s) = poll(kg, &mut r.data).await? else { return Ok(()) };
            let out = ws.split_dir().join("refit_data_out");
            let _ = std::fs::remove_dir_all(&out);
            crate::paths::ensure_dir(&out)?;
            let jo = kg.collect(&r.data.kref, &out, DATA_TIMEOUT, &["hk_data_meta.json"]).await?;
            let res = crate::isolate::data_result(&jo.log_text);
            let n = |k: &str| res.as_ref().and_then(|x| x[k].as_u64());
            let ok = s == KStatus::Complete && res.as_ref().and_then(|x| x["ok"].as_bool()).unwrap_or(false) && n("n_vault") == Some(vault.len() as u64) && n("n_added") == Some(added.len() as u64);
            if ok {
                r.data.status = "done".into();
                r.data.error = None;
                ops::event(ws, "refit_data_ready", json!({"kref": r.data.kref, "added": added.len(), "vault": vault.len()}))?;
            } else {
                let why = res.as_ref().and_then(|x| x["error"].as_str().map(String::from)).unwrap_or_else(|| format!("status {s:?}, vault rows {:?} of {}, added {:?} of {}", n("n_vault"), vault.len(), n("n_added"), added.len()));
                failed(&mut r.data, why, false);
                ops::event(ws, "refit_data_failed", json!({"kref": r.data.kref, "failures": r.data.failures, "error": r.data.error}))?;
            }
            return Ok(());
        }
        _ => {
            let code = assemble_data(comp, &split, &vault, &added)?;
            let slug = crate::objective::kernel_slug(ws, &format!("refitdata-{}", &r.split_sha[..8.min(r.split_sha.len())]));
            let spec = JobSpec { slug: slug.clone(), title: slug, code, competition_sources: vec![comp.competition.clone()], dataset_sources: vec![], kernel_sources: vec![], model_sources: vec![], accel: Accel::Cpu, internet: false, docker_image: None };
            let dir = ws.split_dir().join("refit_data_push");
            crate::paths::ensure_dir(&dir)?;
            if let Some(k) = crate::kjobs::with_comp_key(&comp.competition, kg.try_push_timed(&spec, &dir, DATA_TIMEOUT)).await? {
                r.data = Job { kref: k.clone(), status: "pending".into(), pushed_at: Some(Utc::now()), ..r.data.clone() };
                ops::event(ws, "refit_data_pushed", json!({"kref": k}))?;
            }
            return Ok(());
        }
    }
    // 2. One refit kernel per member: the full run's kernel solution, refit mode, CPU.
    let rsplit = refit_split(&split, &vault, &added, crate::step::holdout_blocks(ws).as_ref());
    let members: Vec<String> = r.jobs.iter().filter(|(_, j)| !j.terminal()).map(|(m, _)| m.clone()).collect();
    for m in members {
        let mut j = r.jobs[&m].clone();
        if j.status == "pending" {
            if let Some(s) = poll(kg, &mut j).await? {
                collect_member(ws, kg, &m, &mut j, s, vault.len()).await?;
            }
        } else {
            let sol = std::fs::read_to_string(ws.jobs_dir().join(&m).join("kernel_solution.py")).with_context(|| format!("{m}: kernel solution"))?;
            let code = kernel::assemble_refit(comp, &rsplit, &m, &sol, r.frozen.get(&m).cloned())?;
            let slug = crate::objective::kernel_slug(ws, &format!("{m}-refit"));
            let mut spec = JobSpec { slug: slug.clone(), title: slug, code, competition_sources: vec![], dataset_sources: vec![], kernel_sources: vec![r.data.kref.clone()], model_sources: vec![], accel: Accel::Cpu, internet: false, docker_image: None };
            // The member's public notebook inputs (nbinputs.rs), still on the allowlist.
            crate::nbinputs::attach(&mut spec, &crate::nbinputs::of_exps(ws, comp, &[m.as_str()]));
            let build = ws.jobs_dir().join(&m).join("refit").join("build");
            crate::paths::ensure_dir(&build)?;
            match crate::kjobs::with_comp_key(&comp.competition, kg.try_push_timed(&spec, &build, Duration::from_secs(kernel::REFIT_TIMEOUT_S))).await? {
                Some(k) => {
                    j = Job { kref: k.clone(), status: "pending".into(), pushed_at: Some(Utc::now()), ..j };
                    ops::event(ws, "refit_pushed", json!({"exp": m, "kref": k}))?;
                }
                None => {
                    r.jobs.insert(m, j);
                    break; // no free Kaggle session: the rest wait too
                }
            }
        }
        r.jobs.insert(m, j);
    }
    Ok(())
}

async fn collect_member(ws: &Ws, kg: &Kaggle, m: &str, j: &mut Job, s: KStatus, n_vault: usize) -> Result<()> {
    let out = out_dir(ws, m);
    let _ = std::fs::remove_dir_all(&out);
    crate::paths::ensure_dir(&out)?;
    let jo = kg.collect(&j.kref, &out, Duration::from_secs(kernel::REFIT_TIMEOUT_S), &["hk_holdout_preds.csv", "submission.csv"]).await?;
    std::fs::write(out.parent().unwrap_or(&out).join("log.txt"), store::tail(&jo.log_text, 200_000))?;
    let res = kernel::parse_result(&jo.log_text);
    let files = out.join("hk_holdout_preds.csv").exists() && out.join("submission.csv").exists();
    let good = s == KStatus::Complete && res.as_ref().map(|x| x.ok && x.mode == kernel::Mode::Refit && x.n_holdout == Some(n_vault as u64)).unwrap_or(false) && files;
    store::append_jsonl(&ws.jobs(), &JobRecord { ts: Utc::now(), exp: Some(m.to_string()), kind: "refit".into(), kernel_ref: j.kref.clone(), status: if good { "Complete".into() } else { "Error".into() }, elapsed_s: Some(jo.elapsed_s), accel: "cpu".into() })?;
    if good {
        j.status = "done".into();
        j.error = None;
    } else {
        // The solution itself failed (e.g. an hk.freeze name the full run never recorded): final.
        let reported = res.as_ref().map(|x| !x.ok).unwrap_or(false);
        let why = res.and_then(|x| x.error).unwrap_or_else(|| format!("status {s:?}; no usable result (vault rows {n_vault}, files {files})"));
        failed(j, why, reported);
    }
    ops::event(ws, "refit_collected", json!({"exp": m, "kref": j.kref, "status": j.status, "error": j.error}))?;
    Ok(())
}

// ---------------------------------------------------------------- results into the gate

/// Weighted (or rank-averaged) single-target files, aligned on the first file's ids (restricted to
/// `keep` when given), written to `out` with the first file's header. A single member is copied
/// through. Pure apart from the files.
fn weigh(files: &[(PathBuf, f64)], rank: bool, keep: Option<&HashSet<String>>, out: &Path) -> Result<()> {
    use crate::rescore::{id_key, num, read_csv};
    let (h, rows) = read_csv(&files[0].0)?;
    anyhow::ensure!(h.len() == 2, "{}: a blend refit needs one prediction column", files[0].0.display());
    let ids: Vec<String> = rows.iter().map(|r| r[0].clone()).filter(|i| keep.map(|k| k.contains(&id_key(i))).unwrap_or(true)).collect();
    let mut cols: Vec<Vec<f64>> = vec![];
    for (f, _) in files {
        let (_, rs) = read_csv(f)?;
        let m: HashMap<String, &String> = rs.iter().filter(|r| r.len() >= 2).map(|r| (id_key(&r[0]), &r[1])).collect();
        let v: Vec<f64> = ids.iter().map(|i| m.get(&id_key(i)).with_context(|| format!("{}: missing id {i}", f.display())).and_then(|x| num(x))).collect::<Result<_>>()?;
        cols.push(if rank { crate::bank::ranks(&v) } else { v });
    }
    let tot: f64 = files.iter().map(|f| f.1).sum();
    let mut s = format!("{},{}\n", h[0], h[1]);
    for (k, id) in ids.iter().enumerate() {
        let v: f64 = cols.iter().zip(files).map(|(c, f)| c[k] * f.1).sum::<f64>() / tot;
        s.push_str(&format!("{id},{v}\n"));
    }
    if let Some(p) = out.parent() {
        crate::paths::ensure_dir(p)?;
    }
    std::fs::write(out, s)?;
    Ok(())
}

/// A finished eligible pick: its as-is and refit files (blends weighted with the same weights),
/// then the vault check. Returns the gate entry.
fn outcome(ws: &Ws, comp: &Comp, p: &PickPlan) -> Result<Value> {
    let (asis_vault, refit_vault, refit_test) = if p.members.len() == 1 && p.members[0].0 == p.exp {
        let o = out_dir(ws, &p.exp);
        (full_out(ws, &p.exp).join("hk_holdout_preds.csv"), o.join("hk_holdout_preds.csv"), o.join("submission.csv"))
    } else {
        let keep: HashSet<String> = vault::vault_ids(ws, &comp.id_col)?.iter().map(|i| crate::rescore::id_key(i)).collect();
        let dir = ws.jobs_dir().join(&p.exp).join("refit");
        let of = |f: &dyn Fn(&str) -> PathBuf| p.members.iter().map(|(m, w)| (f(m), *w)).collect::<Vec<_>>();
        weigh(&of(&|m| full_out(ws, m).join("hk_holdout_preds.csv")), p.rank, Some(&keep), &dir.join("asis_vault_preds.csv"))?;
        weigh(&of(&|m| out_dir(ws, m).join("hk_holdout_preds.csv")), p.rank, Some(&keep), &dir.join("out").join("hk_holdout_preds.csv"))?;
        weigh(&of(&|m| out_dir(ws, m).join("submission.csv")), p.rank, None, &dir.join("out").join("submission.csv"))?;
        (dir.join("asis_vault_preds.csv"), dir.join("out").join("hk_holdout_preds.csv"), dir.join("out").join("submission.csv"))
    };
    let asis_test = full_out(ws, &p.exp).join("submission.csv");
    let mut v = vault::check_refit(ws, comp, &asis_vault, &refit_vault, &asis_test, &refit_test)?;
    let bytes = std::fs::read(&refit_test)?;
    v["status"] = json!("done");
    v["eligible"] = json!(true);
    v["file"] = json!(refit_test.display().to_string());
    v["sha256"] = json!(store::sha256_hex(&bytes));
    v["members"] = json!(p.members);
    Ok(v)
}

/// Write every pick's refit state into the open gate: "as-is only" with the reason, "running",
/// "failed", or "done" with the vault check and recommendation. Initialises `choices` to as-is
/// (only the user changes them). Never submits. Local and light.
pub fn report(ws: &Ws, comp: &Comp, r: &mut Refit) -> Result<()> {
    let mut entries: BTreeMap<String, Value> = BTreeMap::new();
    let mut newly: Vec<(String, Value)> = vec![];
    for p in r.picks.iter_mut() {
        let e = if !p.eligible {
            json!({"status": "as-is only", "eligible": false, "why": p.why})
        } else {
            let js: Vec<(&String, Option<&Job>)> = p.members.iter().map(|(m, _)| (m, r.jobs.get(m))).collect();
            if let Some((m, j)) = js.iter().find(|(_, j)| j.map(|j| j.status == "failed").unwrap_or(true)) {
                json!({"status": "failed", "eligible": true, "why": format!("refit of {m} failed: {}", j.and_then(|j| j.error.clone()).unwrap_or_else(|| "no job".into())), "recommend": "asis"})
            } else if js.iter().all(|(_, j)| j.map(|j| j.status == "done").unwrap_or(false)) {
                match outcome(ws, comp, p) {
                    Ok(v) => v,
                    Err(e) => json!({"status": "failed", "eligible": true, "why": format!("vault check failed: {e:#}"), "recommend": "asis"}),
                }
            } else {
                let st: BTreeMap<String, String> = js.iter().map(|(m, j)| ((*m).clone(), j.map(|j| if j.status.is_empty() { "queued".to_string() } else { j.status.clone() }).unwrap_or_default())).collect();
                json!({"status": "running", "eligible": true, "members": st, "data_kernel": if r.data.status.is_empty() { "queued" } else { r.data.status.as_str() }})
            }
        };
        let fin = matches!(e["status"].as_str(), Some("done" | "failed" | "as-is only"));
        if fin && !p.reported {
            p.reported = true;
            if p.eligible {
                newly.push((p.exp.clone(), e.clone()));
            }
        }
        entries.insert(p.exp.clone(), e);
    }
    let plan = json!({"kernels": r.jobs.len(), "added_rows": r.n_added, "excluded_rows": r.n_excluded, "leak_note": r.leak_note,
        "submissions_needed": r.picks.len(),
        "note": "refits are only compute: choose per pick (as-is or refit); approving submits the chosen files, one daily submission each"});
    let picks: Vec<String> = r.picks.iter().map(|p| p.exp.clone()).collect();
    let changed = ops::update_open_gate(ws, &r.gate, |d| {
        for (k, v) in &entries {
            d["refits"][k] = v.clone();
        }
        d["refit_plan"] = plan.clone();
        for e in &picks {
            if d.pointer(&format!("/choices/{e}")).is_none() {
                d["choices"][e] = json!("asis");
            }
        }
    })?;
    if changed {
        ops::event(ws, "final_gate_updated", json!({"gate": r.gate, "refits": entries}))?;
    }
    for (e, v) in newly {
        let (title, body) = match v["status"].as_str() {
            Some("done") => (
                format!("hk {}: refit of final pick {e} is ready", ws.slug),
                format!(
                    "Vault: as-is {} vs refit {} (P refit loses {:.2}, test agreement {:.3}). Recommendation: {} ({}). Nothing is submitted until you approve gate {}; to submit the refit instead, choose 'refit' on that gate in the app ({} · {} · {e}).",
                    v["asis_vault"].as_f64().map(|x| format!("{x:.5}")).unwrap_or_else(|| "n/a".into()), v["refit_vault"].as_f64().map(|x| format!("{x:.5}")).unwrap_or_else(|| "n/a".into()), v["p_refit_loses"].as_f64().unwrap_or(f64::NAN), v["test_corr"].as_f64().unwrap_or(f64::NAN),
                    v["recommend"].as_str().unwrap_or("asis"), v["why"].as_str().unwrap_or(""), r.gate, ws.slug, r.gate
                ),
            ),
            _ => (format!("hk {}: refit of final pick {e} failed", ws.slug), format!("{} The pick stays as-is in gate {}.", v["why"].as_str().unwrap_or(""), r.gate)),
        };
        ops::notify_level(crate::slackfmt::Level::Post, &title, &body);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::*;

    fn split(scheme: &str, n_fit: usize, hold: std::ops::Range<usize>) -> Split {
        let mut folds = std::collections::BTreeMap::new();
        for i in 0..n_fit {
            folds.insert(i.to_string(), (i % 5) as i32);
        }
        let mut extra = serde_json::Map::new();
        extra.insert("scheme".into(), json!(scheme));
        if scheme == "time" {
            let keys: serde_json::Map<String, Value> = (0..hold.end).map(|i| (i.to_string(), json!(i as f64))).collect();
            extra.insert("keys".into(), Value::Object(keys));
            extra.insert("purge".into(), json!(5.0));
            // Time folds are contiguous blocks.
            for i in 0..n_fit {
                folds.insert(i.to_string(), (i * 5 / n_fit) as i32);
            }
        }
        Split { holdout_ids: hold.map(|i| i.to_string()).collect(), folds, seed: 7, extra }
    }

    #[test]
    fn refit_fold_assignment() {
        // Random scheme: every added row gets one of the existing folds, the vault none.
        let s = split("random", 500, 500..700);
        let vault: Vec<String> = (600..650).map(|i| i.to_string()).collect();
        let vs: HashSet<String> = vault.iter().cloned().collect();
        let (added, ex, note) = refit_rows(&s, &vs);
        assert_eq!((added.len(), ex, note), (150, 0, None));
        let r = refit_split(&s, &vault, &added, None);
        assert!(added.iter().all(|a| (0..5).contains(&r.folds[a])), "added rows carry an existing fold");
        assert!(vault.iter().all(|v| !r.folds.contains_key(v)), "vault rows have no fold");
        assert_eq!(r.holdout_ids, vault, "the refit predicts the vault rows");
        let per: BTreeMap<i32, usize> = added.iter().fold(BTreeMap::new(), |mut m, a| {
            *m.entry(r.folds[a]).or_default() += 1;
            m
        });
        assert_eq!(per.len(), 5, "spread over the folds: {per:?}");
        assert_eq!(refit_split(&s, &vault, &added, None).folds, r.folds, "stable");
        // Group scheme: rows of one group (block) share a fold.
        let mut g = split("group", 500, 500..700);
        g.extra.insert("scheme".into(), json!("group"));
        let blocks: HashMap<String, String> = (500..700).map(|i| (i.to_string(), format!("g{}", i / 10))).collect();
        let r = refit_split(&g, &vault, &added, Some(&blocks));
        for a in &added {
            let i: usize = a.parse().unwrap();
            let mate = (i / 10 * 10).to_string();
            if r.folds.contains_key(&mate) {
                assert_eq!(r.folds[a], r.folds[&mate], "group {} split across folds", i / 10);
            }
        }
        // Time scheme: added rows are one new, last block.
        let t = split("time", 500, 500..700);
        let tv: Vec<String> = (650..700).map(|i| i.to_string()).collect();
        let (added, _, _) = refit_rows(&t, &tv.iter().cloned().collect());
        let r = refit_split(&t, &tv, &added, None);
        assert!(!added.is_empty() && added.iter().all(|a| r.folds[a] == 5), "fold max + 1");
    }

    #[test]
    fn time_scheme_vault_leak_excluded() {
        // Holdout 500..700 in time order; vault blocks hashed between open blocks: 560..580 and 640..660.
        let t = split("time", 500, 500..700);
        let vault: HashSet<String> = (560..580).chain(640..660).map(|i| i.to_string()).collect();
        let (added, excluded, note) = refit_rows(&t, &vault);
        let key = |i: &String| i.parse::<f64>().unwrap();
        assert!(added.iter().all(|a| key(a) < 560.0 - 5.0), "nothing at or after the first vault row minus the purge");
        assert_eq!(added.len(), 55, "500..555");
        assert_eq!(added.len() + excluded, 200 - vault.len());
        assert!(note.unwrap().contains("future"));
        assert!(added.iter().all(|a| !vault.contains(a)));
        // Without time keys nothing can be shown to precede the vault: nothing is added.
        let mut nk = t.clone();
        nk.extra.remove("keys");
        let (a, _, n) = refit_rows(&nk, &vault);
        assert!(a.is_empty() && n.is_some());
        // A random scheme has no time order: every open row is added.
        let r = split("random", 500, 500..700);
        assert_eq!(refit_rows(&r, &vault).0.len(), 160);
    }

    fn ws_with_gate(d: &Path) -> (Ws, Comp, String) {
        let ws = Ws { slug: "rf".into(), root: d.join("comps").join("rf") };
        for p in [ws.split_dir(), ws.jobs_dir()] {
            std::fs::create_dir_all(p).unwrap();
        }
        let comp = Comp { slug: "rf".into(), competition: "comp-rf".into(), metric: "rmse".into(), direction: Direction::Min, id_col: "id".into(), target_cols: vec!["y".into()], approved: true, ..Default::default() };
        store::save_json(&ws.comp_json(), &comp).unwrap();
        store::save_json(&ws.state_json(), &State { phase: "endgame".into(), ..Default::default() }).unwrap();
        // Vault labels: 200 rows, y = i.
        let mut v = String::from("id,y\n");
        for i in 0..200 {
            v.push_str(&format!("{i},{i}\n"));
        }
        std::fs::write(vault::labels_path(&ws), v).unwrap();
        // e0001 as-is: noisy on the vault; its refit: closer. Test files agree closely.
        let full = full_out(&ws, "e0001");
        let refit = out_dir(&ws, "e0001");
        std::fs::create_dir_all(&full).unwrap();
        std::fs::create_dir_all(&refit).unwrap();
        let (mut a, mut b, mut ta, mut tb) = (String::from("id,y\n"), String::from("id,y\n"), String::from("id,y\n"), String::from("id,y\n"));
        for i in 0..200 {
            let n = if i % 2 == 0 { 3.0 } else { -3.0 };
            a.push_str(&format!("{i},{}\n", i as f64 + n));
            b.push_str(&format!("{i},{}\n", i as f64 + n / 3.0));
        }
        for i in 1000..1100 {
            ta.push_str(&format!("{i},{}\n", i as f64));
            tb.push_str(&format!("{i},{}\n", i as f64 + 0.5));
        }
        std::fs::write(full.join("hk_holdout_preds.csv"), a).unwrap();
        std::fs::write(full.join("submission.csv"), ta).unwrap();
        std::fs::write(refit.join("hk_holdout_preds.csv"), b).unwrap();
        std::fs::write(refit.join("submission.csv"), tb).unwrap();
        let g = ops::open_gate(&ws, "final_pick", "finals", json!({"picks": ["e0001", "e0002"], "info": []})).unwrap();
        (ws, comp, g)
    }

    fn refit_state(gate: &str, status: &str) -> Refit {
        let mut jobs = BTreeMap::new();
        jobs.insert("e0001".to_string(), Job { kref: "u/hk-rf-e0001-refit".into(), status: status.into(), ..Default::default() });
        Refit {
            gate: gate.into(),
            split_sha: "s".into(),
            picks: vec![
                PickPlan { exp: "e0001".into(), members: vec![("e0001".into(), 1.0)], eligible: true, ..Default::default() },
                PickPlan { exp: "e0002".into(), members: vec![("e0002".into(), 1.0)], eligible: false, why: Some("as-is only: e0002: early_stopping(...) in fit() without hk.freeze".into()), ..Default::default() },
            ],
            data: Job { status: "done".into(), ..Default::default() },
            jobs,
            ..Default::default()
        }
    }

    #[test]
    fn gate_data_updated_after_refits() {
        let d = tempfile::tempdir().unwrap();
        let (ws, comp, g) = ws_with_gate(d.path());
        let rev0 = crate::api::gates::gate_rev(&ops::gates(&ws).unwrap()[&g]);
        // While the refit runs: the gate says so, choices start as-is.
        let mut r = refit_state(&g, "pending");
        report(&ws, &comp, &mut r).unwrap();
        let g1 = ops::gates(&ws).unwrap()[&g].clone();
        assert_eq!(g1.status, GateStatus::Open);
        assert_eq!(g1.data["refits"]["e0001"]["status"], "running");
        assert_eq!(g1.data["refits"]["e0002"]["status"], "as-is only");
        assert_eq!(g1.data["choices"], json!({"e0001": "asis", "e0002": "asis"}));
        assert_eq!(g1.data["picks"], json!(["e0001", "e0002"]), "the original data is kept");
        let rev1 = crate::api::gates::gate_rev(&g1);
        assert_ne!(rev0, rev1, "an app approval of the older view is refused as stale");
        // Nothing changed: no new row.
        let rows = |ws: &Ws| store::read_jsonl::<Gate>(&ws.gates()).unwrap().len();
        let n = rows(&ws);
        report(&ws, &comp, &mut r).unwrap();
        assert_eq!(rows(&ws), n, "an unchanged report writes nothing");
        // The refit finishes: the vault check lands in the gate.
        r.jobs.get_mut("e0001").unwrap().status = "done".into();
        report(&ws, &comp, &mut r).unwrap();
        let g2 = ops::gates(&ws).unwrap()[&g].clone();
        let e = &g2.data["refits"]["e0001"];
        assert_eq!(e["status"], "done", "{e}");
        assert!(e["refit_vault"].as_f64().unwrap() < e["asis_vault"].as_f64().unwrap());
        assert_eq!(e["recommend"], "refit", "{e}");
        assert!(e["sha256"].as_str().is_some() && e["file"].as_str().unwrap().ends_with("refit/out/submission.csv"));
        assert_eq!(g2.data["choices"]["e0001"], "asis", "the harness never chooses for the user");
        assert!(r.picks.iter().all(|p| p.reported));
        assert!(crate::events::read_all::<Event>(&ws).iter().any(|e| e.kind == "final_gate_updated"));
        // A decided gate is never rewritten.
        ops::decide(&ws, &g2, GateStatus::Rejected, g2.data.clone()).unwrap();
        assert!(!ops::update_open_gate(&ws, &g, |d| d["x"] = json!(1)).unwrap());
    }

    #[test]
    fn nothing_submitted_without_approval() {
        let d = tempfile::tempdir().unwrap();
        let (ws, comp, g) = ws_with_gate(d.path());
        let mut r = refit_state(&g, "pending");
        report(&ws, &comp, &mut r).unwrap();
        // A refit can't be chosen before it finished, nor for a pick that is as-is only.
        assert!(ops::set_final_choice(&ws, &g, "e0001", "refit").is_err());
        assert!(ops::set_final_choice(&ws, &g, "e0002", "refit").is_err());
        assert!(ops::set_final_choice(&ws, &g, "e0009", "asis").is_err(), "not a pick");
        r.jobs.get_mut("e0001").unwrap().status = "done".into();
        report(&ws, &comp, &mut r).unwrap();
        ops::set_final_choice(&ws, &g, "e0001", "refit").unwrap();
        let gd = ops::gates(&ws).unwrap()[&g].clone();
        assert_eq!(gd.data["choices"]["e0001"], "refit");
        assert_eq!(gd.data["chosen_by"]["e0001"], "user");
        // Reports after the user's choice keep it.
        report(&ws, &comp, &mut r).unwrap();
        assert_eq!(ops::gates(&ws).unwrap()[&g].data["choices"]["e0001"], "refit");
        // Planning, reporting and choosing never submit: the gate is open, nothing reached Kaggle.
        assert_eq!(ops::gates(&ws).unwrap()[&g].status, GateStatus::Open);
        assert!(!ws.root.join("submissions.jsonl").exists());
        assert!(!crate::events::read_all::<Event>(&ws).iter().any(|e| e.kind == "submitted"));
        // The files approval would submit: the chosen refit for e0001, as-is for e0002.
        let f = ops::final_files(&ws, &ops::gates(&ws).unwrap()[&g].data, &["e0001".into(), "e0002".into()]);
        assert_eq!((f[0].variant, f[1].variant), ("refit", "asis"));
        assert!(f[0].file.ends_with("e0001/refit/out/submission.csv") && f[1].file.ends_with("e0002/full/out/submission.csv"));
        assert_ne!(f[0].tag("rf"), ops::FinalFile { variant: "asis", ..f[0].clone() }.tag("rf"), "the two variants are told apart on Kaggle");
    }

    #[test]
    fn gate_submits_only_the_chosen_file_and_late_refits_fall_back_as_is() {
        let d = tempfile::tempdir().unwrap();
        let (ws, comp, g) = ws_with_gate(d.path());
        let mut r = refit_state(&g, "done");
        report(&ws, &comp, &mut r).unwrap();
        let data = ops::gates(&ws).unwrap()[&g].data.clone();
        let picks = vec!["e0001".to_string()];
        // Not chosen: as-is, even though the refit is recommended.
        assert_eq!(ops::final_files(&ws, &data, &picks)[0].variant, "asis");
        // Chosen but the refit file changed since the gate showed it: as-is, with a note.
        let mut chosen = data.clone();
        chosen["choices"]["e0001"] = json!("refit");
        std::fs::write(out_dir(&ws, "e0001").join("submission.csv"), "id,y\n1000,0\n").unwrap();
        let f = ops::final_files(&ws, &chosen, &picks);
        assert_eq!(f[0].variant, "asis");
        assert!(f[0].note.as_deref().unwrap().contains("changed"));
        // Chosen while still running (an approval before the refit finished): as-is, told.
        let mut late = chosen.clone();
        late["refits"]["e0001"] = json!({"status": "running"});
        let f = ops::final_files(&ws, &late, &picks);
        assert_eq!(f[0].variant, "asis");
        assert!(f[0].note.as_deref().unwrap().contains("not finished"));
        // Approved as-is while the refit still runs: as-is, and the user is told.
        let mut running = late.clone();
        running["choices"]["e0001"] = json!("asis");
        let f = ops::final_files(&ws, &running, &picks);
        assert_eq!(f[0].variant, "asis");
        assert!(f[0].note.as_deref().unwrap().contains("still running"));
    }

    #[test]
    fn plan_without_a_vault_is_as_is_only_and_pushes_nothing() {
        let d = tempfile::tempdir().unwrap();
        let (ws, comp, g) = ws_with_gate(d.path());
        std::fs::remove_file(vault::labels_path(&ws)).unwrap();
        let r = plan(&ws, &comp, &g, &["e0001".into()]).unwrap();
        assert!(!r.picks[0].eligible && r.jobs.is_empty());
        assert!(r.picks[0].why.as_deref().unwrap().contains("no vault"));
        let code = Comp { code: Some(Default::default()), ..comp.clone() };
        assert!(plan(&ws, &code, &g, &["e0001".into()]).unwrap().picks[0].why.as_deref().unwrap().contains("code competition"));
    }

    /// `hk.freeze`: full mode records and returns the value; refit mode replays the recorded one
    /// (× 1.0, ints stay ints) and refuses a name the full run never recorded.
    #[test]
    fn freeze_roundtrip() {
        use std::process::Command;
        if Command::new("python3").arg("-c").arg("import numpy").status().map(|s| !s.success()).unwrap_or(true) {
            eprintln!("skipping: python3 with numpy unavailable");
            return;
        }
        let py = format!(
            "import types, numpy as np\nsrc = {kit}\ndef kit(cfg):\n    m = types.ModuleType('hk'); m._HK_CONFIG = cfg\n    exec(compile(src, 'hk_kit.py', 'exec'), m.__dict__)\n    return m\nbase = {{'direction': 'min', 'seed': 1, 'id_col': 'id'}}\nf = kit(dict(base, mode='full'))\nassert f.freeze('n', np.int64(120)) == 120 and f._FROZEN == {{'n': 120}}, f._FROZEN\ntry:\n    f.freeze('m'); raise SystemExit('a value is required outside a refit')\nexcept ValueError: pass\nr = kit(dict(base, mode='refit', frozen=f._FROZEN))\nv = r.freeze('n', 5)\nassert v == 120 and isinstance(v, int), v\ntry:\n    r.freeze('other', 3); raise SystemExit('unknown name must fail')\nexcept KeyError: pass\nprint('OK')\n",
            kit = serde_json::to_string(kernel::KIT_SRC).unwrap()
        );
        let o = Command::new("python3").arg("-c").arg(&py).output().unwrap();
        assert!(String::from_utf8_lossy(&o.stdout).contains("OK"), "{}", String::from_utf8_lossy(&o.stderr));
    }

    /// The refit data kernel and a refit kernel, run locally: no vault label reaches the refit
    /// kernel's input, the added rows carry folds (`hk.cv_splits` keeps them), and `hk.freeze`
    /// replays the full run's value.
    #[test]
    fn e2e_refit_isolation() {
        use std::process::Command;
        if Command::new("python3").arg("-c").arg("import pandas, pyarrow, numpy").status().map(|s| !s.success()).unwrap_or(true) {
            eprintln!("skipping: python3 with pandas/pyarrow unavailable");
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let t = tmp.path();
        let input = t.join("input").join("c");
        std::fs::create_dir_all(&input).unwrap();
        // 300 train rows (y = 1000 + id, easy to spot), 50 test rows.
        let mut tr = String::from("id,x,y\n");
        for i in 0..300 {
            tr.push_str(&format!("{i},{},{}\n", i % 7, 1000 + i));
        }
        let mut te = String::from("id,x\n");
        let mut ss = String::from("id,y\n");
        for i in 300..350 {
            te.push_str(&format!("{i},{}\n", i % 7));
            ss.push_str(&format!("{i},0.5\n"));
        }
        std::fs::write(input.join("train.csv"), tr).unwrap();
        std::fs::write(input.join("test.csv"), te).unwrap();
        std::fs::write(input.join("sample.csv"), ss).unwrap();
        let comp = Comp { slug: "rf".into(), competition: "c".into(), metric: "rmse".into(), direction: Direction::Min, task: Task::Regression, id_col: "id".into(), target_cols: vec!["y".into()], train_file: "train.csv".into(), test_file: "test.csv".into(), sample_submission: "sample.csv".into(), ..Default::default() };
        let mut s = split("random", 0, 200..300);
        for i in 0..200 {
            s.folds.insert(i.to_string(), (i % 5) as i32);
        }
        let vault: Vec<String> = (250..300).map(|i| i.to_string()).collect();
        let (added, _, _) = refit_rows(&s, &vault.iter().cloned().collect());
        let run = |script: &Path, input: &Path, work: &Path| {
            let o = Command::new("python3").arg(script).current_dir(t).env("HK_INPUT_DIR", input).env("HK_WORK_DIR", work).output().unwrap();
            format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))
        };
        let dwork = t.join("refit-data");
        std::fs::create_dir_all(&dwork).unwrap();
        let dk = t.join("refit_data.py");
        std::fs::write(&dk, assemble_data(&comp, &s, &vault, &added).unwrap()).unwrap();
        let log = run(&dk, &t.join("input"), &dwork);
        let res = crate::isolate::data_result(&log).unwrap_or_else(|| panic!("{log}"));
        assert_eq!((res["ok"].as_bool(), res["n_vault"].as_u64(), res["n_added"].as_u64()), (Some(true), Some(50), Some(50)), "{log}");
        // What a refit kernel attaching it would see: no vault label anywhere.
        let check = format!(
            "import pandas as pd, sys\nd = sys.argv[1]\nr = pd.read_parquet(d + '/hk_data_refit.parquet'); v = pd.read_parquet(d + '/hk_data_vault_x.parquet')\nassert 'y' not in v.columns, v.columns\nassert not set(r['id'].astype(str)) & set({vault:?}), 'vault rows in the refit data'\nassert len(r) == 250 and len(v) == 50\nfor f in ['hk_data_refit.parquet', 'hk_data_vault_x.parquet', 'hk_data_test.parquet']:\n    x = pd.read_parquet(d + '/' + f)\n    if 'y' in x.columns:\n        assert not (x['y'] >= 1250).any(), f\nprint('CLEAN')\n"
        );
        let o = Command::new("python3").arg("-c").arg(&check).arg(&dwork).output().unwrap();
        assert!(String::from_utf8_lossy(&o.stdout).contains("CLEAN"), "{}", String::from_utf8_lossy(&o.stderr));
        // The refit kernel: a solution that early-stops through hk.freeze and checks its folds.
        let sol = "import hk\nimport numpy as np\ndef fit(train, unlabeled):\n    sp = hk.cv_splits(train)\n    seen = set(int(i) for _, va in sp for i in va)\n    hk.report(n_train=len(train), covered=len(seen))\n    assert len(seen) == len(train), 'rows without a fold'\n    n = hk.freeze('n_rounds', 999)\n    assert n == 37, n\n    return float(train['y'].mean())\ndef predict(m, f):\n    return np.full(len(f), m)\n";
        let rs = refit_split(&s, &vault, &added, None);
        let mut frozen = serde_json::Map::new();
        frozen.insert("n_rounds".into(), json!(37));
        let k = t.join("refit_kernel.py");
        std::fs::write(&k, kernel::assemble_refit(&comp, &rs, "e0001", sol, Some(Value::Object(frozen))).unwrap()).unwrap();
        let kin = t.join("kin").join("refit-data");
        std::fs::create_dir_all(&kin).unwrap();
        for e in std::fs::read_dir(&dwork).unwrap().flatten() {
            std::fs::copy(e.path(), kin.join(e.file_name())).unwrap();
        }
        let kwork = t.join("kwork");
        std::fs::create_dir_all(&kwork).unwrap();
        let log = run(&k, &t.join("kin"), &kwork);
        let r = kernel::parse_result(&log).unwrap_or_else(|| panic!("{log}"));
        assert!(r.ok, "{log}");
        assert_eq!((r.mode, r.n_holdout), (kernel::Mode::Refit, Some(50)));
        assert_eq!(r.frozen.unwrap()["n_rounds"], 37);
        assert!(log.contains("\"covered\": 250"), "{log}");
        let preds = std::fs::read_to_string(kwork.join("hk_holdout_preds.csv")).unwrap();
        assert_eq!(preds.lines().count(), 51, "vault rows only");
        assert!(kwork.join("submission.csv").exists());
    }
}
