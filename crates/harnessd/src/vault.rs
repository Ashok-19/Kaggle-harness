//! The sealed vault (docs/adaptive-validation.md, step 5): a slice of the holdout that no
//! experiment is ever scored on, read only to confirm final picks.
//!
//! At a new split, 20% of the holdout (whole blocks or groups when the split has them; chosen
//! by a hash of the split and the key, so it is stable) is sealed:
//! - tabular: the rows move out of `holdout_labels.csv` into `vault_labels.csv`;
//! - adapter competitions: the labels are opaque, so the vault is a uid list
//!   (`vault_uids.json`, next to `holdout_labels.json`) that the metric step
//!   (`kit/adapter_metric.py`) leaves out of every score unless asked for the vault.
//!
//! Every scorer, the acceptance bootstrap and blends read only the open part, so nothing tunes
//! on the vault; workers never see a vault number. At the final-pick gate each pick is compared
//! on the vault with the runner-up (the best banked candidate that isn't a pick), paired: a pick
//! that beat the runner-up on the open holdout but loses to it on the vault with P >= 0.8 is
//! flagged as holdout overfitting, and a pick whose gain merely changes sign is flagged as such.
//! Splits made before this have no vault and work as before.

use crate::accept::{self, Acceptance};
use crate::model::{BankStatus, Comp, Direction, ScorerType};
use crate::paths::Ws;
use crate::store;
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

pub const SHARE: f64 = 0.2;
/// Vault rows below this: no vault (too few to say anything; the holdout keeps them).
const MIN_ROWS: usize = 50;
/// Fixed resamples for a non-decomposable adapter metric (acceptance and the vault check).
pub const ADAPTER_RESAMPLES: usize = 500;

pub fn labels_path(ws: &Ws) -> std::path::PathBuf {
    ws.split_dir().join("vault_labels.csv")
}

/// Adapter competitions: the sealed uids (read by `kit/adapter_metric.py` from the labels' dir).
pub fn uids_path(ws: &Ws) -> std::path::PathBuf {
    ws.split_dir().join("vault_uids.json")
}

/// Does the current split have a vault?
pub fn exists(ws: &Ws) -> bool {
    labels_path(ws).exists() || uids_path(ws).exists()
}

/// Is this key in the vault? Deterministic in (split sha, key). Pure.
pub fn in_vault(split_sha: &str, key: &str) -> bool {
    let h = store::sha256_hex(format!("vault|{split_sha}|{key}").as_bytes());
    let v = u32::from_str_radix(&h[..8], 16).unwrap_or(u32::MAX);
    (v as f64) / (u32::MAX as f64) < SHARE
}

/// Carve the vault out of a freshly installed tabular split: rewrite `holdout_labels.csv` with
/// the open rows and write the vault rows apart. The id is read from the `id_col` column (by
/// name). `blocks`: id -> block (whole blocks go together).
pub fn carve(ws: &Ws, split_sha: &str, full_labels: &Path, id_col: &str, blocks: Option<&HashMap<String, String>>) -> Result<Value> {
    let _ = std::fs::remove_file(uids_path(ws));
    let text = std::fs::read_to_string(full_labels).context("read the holdout labels")?;
    let mut lines = text.lines();
    let header = lines.next().context("empty labels file")?.to_string();
    let ic = header
        .split(',')
        .position(|h| h.trim().trim_matches('"') == id_col)
        .with_context(|| format!("id column '{id_col}' not in the holdout labels header"))?;
    let rows: Vec<&str> = lines.filter(|l| !l.trim().is_empty()).collect();
    let id_of = |l: &str| crate::rescore::id_key(l.split(',').nth(ic).unwrap_or("").trim().trim_matches('"'));
    let key_of = |id: &str| blocks.and_then(|b| b.get(id).cloned()).unwrap_or_else(|| id.to_string());
    let (vault, open): (Vec<&str>, Vec<&str>) = rows.iter().partition(|l| in_vault(split_sha, &key_of(&id_of(l))));
    if vault.len() < MIN_ROWS || open.len() < MIN_ROWS {
        let _ = std::fs::remove_file(labels_path(ws));
        return Ok(json!({"vault": 0, "open": rows.len(), "why": "too few holdout rows for a vault"}));
    }
    let write = |p: std::path::PathBuf, v: &[&str]| std::fs::write(p, format!("{header}\n{}\n", v.join("\n")));
    write(labels_path(ws), &vault)?;
    write(ws.split_dir().join("holdout_labels.csv"), &open)?;
    let info = json!({"split_sha": split_sha, "vault": vault.len(), "open": open.len(), "share": SHARE, "by_block": blocks.is_some()});
    store::save_json(&ws.split_dir().join("vault.json"), &info)?;
    Ok(info)
}

/// The vault uids of an adapter split: whole groups (`groups`: uid -> group; a uid without one
/// is its own group). Pure.
pub fn vault_units(split_sha: &str, uids: &[String], groups: Option<&HashMap<String, String>>) -> Vec<String> {
    uids.iter().filter(|u| in_vault(split_sha, &groups.and_then(|g| g.get(*u).cloned()).unwrap_or_else(|| (*u).clone()))).cloned().collect()
}

/// Carve the vault of an adapter split. The labels file stays whole (its structure is the
/// adapter's); `vault_uids.json` lists the sealed uids, which the metric step leaves out.
pub fn carve_units(ws: &Ws, split_sha: &str, uids: &[String], groups: Option<&HashMap<String, String>>) -> Result<Value> {
    let _ = std::fs::remove_file(labels_path(ws));
    let vault = vault_units(split_sha, uids, groups);
    let open = uids.len() - vault.len();
    if vault.len() < MIN_ROWS || open < MIN_ROWS {
        let _ = std::fs::remove_file(uids_path(ws));
        return Ok(json!({"vault": 0, "open": uids.len(), "why": "too few holdout units for a vault"}));
    }
    store::save_json(&uids_path(ws), &json!({"split_sha": split_sha, "uids": vault}))?;
    let info = json!({"split_sha": split_sha, "vault": vault.len(), "open": open, "share": SHARE, "by_block": groups.is_some(), "adapter": true});
    store::save_json(&ws.split_dir().join("vault.json"), &info)?;
    Ok(info)
}

// ---------- the adapter metric step with options ----------

/// The fixed-resample options for a non-decomposable adapter metric: B half-samples of the
/// holdout groups (without replacement, so no unit repeats; a half-sample's spread matches the
/// bootstrap's), seeded per split epoch so every run of the epoch is scored on the same sets.
pub fn resample_opts(ws: &Ws, comp: &Comp, scope: &str) -> Value {
    let sha = crate::context::load_state(ws).ok().and_then(|s| s.split_sha).unwrap_or_default();
    let epoch = u64::from_str_radix(sha.get(..15).unwrap_or("0"), 16).unwrap_or(0);
    let groups: Value = crate::step::load_split(ws).ok().and_then(|s| s.extra.get("holdout_groups").cloned()).unwrap_or(json!({}));
    json!({"scope": scope, "resamples": {"b": ADAPTER_RESAMPLES, "seed": comp.seed ^ epoch, "groups": groups}})
}

/// Run the pinned adapter's metric step (`kit/adapter_metric.py`) on `preds` with options
/// (`{"scope": "open" | "vault", "resamples": {...}}`), locally under the analysis limits, as
/// `adapter::score_preds` does. Returns its JSON line.
pub fn adapter_metric(ws: &Ws, comp: &Comp, preds: &Path, opts: &Value) -> Result<Value> {
    let src = crate::adapter::pinned(ws, comp)?;
    let labels = ws.split_dir().join("holdout_labels.json");
    if !labels.exists() {
        bail!("no holdout labels for the adapter split");
    }
    let tag = &store::sha256_hex(format!("{}|{opts}", preds.display()).as_bytes())[..12];
    let d = crate::adapter::dir(ws);
    let script = d.join(format!("metric_job_{tag}.py"));
    let optf = d.join(format!("metric_opts_{tag}.json"));
    std::fs::write(&script, format!("ADAPTER_SRC = {}\n{}", serde_json::to_string(&src)?, crate::adapter::METRIC))?;
    std::fs::write(&optf, opts.to_string())?;
    let args = ["-I".to_string(), "-B".into(), script.display().to_string(), labels.display().to_string(), preds.display().to_string(), optf.display().to_string()];
    let t0 = std::time::Instant::now();
    let out = crate::limits::job_command(crate::limits::JobClass::Analysis, "python3", &args)?.output();
    let _ = std::fs::remove_file(&script);
    let _ = std::fs::remove_file(&optf);
    let out = out?;
    crate::limits::check_job(crate::limits::JobClass::Analysis, "adapter metric", &out.status, t0.elapsed())?;
    if !out.status.success() {
        bail!("the adapter metric failed: {}", store::tail(&String::from_utf8_lossy(&out.stderr), 800));
    }
    let v: Value = String::from_utf8_lossy(&out.stdout).lines().rev().find_map(|l| serde_json::from_str(l).ok()).context("the adapter metric printed no result")?;
    if !v["score"].as_f64().map(|x| x.is_finite()).unwrap_or(false) {
        bail!("the adapter metric gave no finite score");
    }
    Ok(v)
}

/// Paired acceptance of two adapter metric outputs: unit scores when both have them (grouped
/// bootstrap), else their fixed resamples (same resample key required). `min_p`: the bar.
pub fn adapter_paired(ws: &Ws, comp: &Comp, cand: &Value, champ: &Value, min_effect: f64, min_p: f64) -> Result<Acceptance> {
    let units = |v: &Value| -> Option<BTreeMap<String, f64>> { v["units"].as_object().map(|m| m.iter().filter_map(|(k, x)| Some((k.clone(), x.as_f64()?))).collect()) };
    if let (Some(cu), Some(hu)) = (units(cand), units(champ)) {
        let groups: Option<HashMap<String, String>> = crate::step::load_split(ws).ok().and_then(|s| s.extra.get("holdout_groups").and_then(|g| serde_json::from_value(g.clone()).ok()));
        return accept::paired_bootstrap_units(&cu, &hu, groups.as_ref(), comp.direction, min_effect, min_p, accept::BOOTSTRAP_B, comp.seed);
    }
    paired_from_resamples(cand, champ, comp.direction, min_effect, min_p)
}

/// The fixed-resample comparison of two metric outputs. Pure.
pub fn paired_from_resamples(cand: &Value, champ: &Value, direction: Direction, min_effect: f64, min_p: f64) -> Result<Acceptance> {
    let rs = |v: &Value| -> Option<Vec<f64>> { v["resamples"].as_array().map(|a| a.iter().map(|x| x.as_f64().unwrap_or(f64::NAN)).collect()) };
    let (Some(c), Some(h)) = (rs(cand), rs(champ)) else { bail!("no fixed-resample scores") };
    if cand["resample_key"] != champ["resample_key"] || cand["resample_key"].is_null() {
        bail!("the two runs were not resampled on the same units");
    }
    let n_units = cand["resample_units"].as_u64().unwrap_or(0) as usize;
    accept::paired_resamples(cand["score"].as_f64().unwrap_or(f64::NAN), champ["score"].as_f64().unwrap_or(f64::NAN), &c, &h, n_units, direction, min_effect, min_p)
}

// ---------- the final-pick check ----------

/// The verdict on one pick: `open_gain` is its gain over the runner-up on the open holdout,
/// `vault` the paired comparison with the runner-up on the vault. Pure.
pub fn verdict(open_gain: Option<f64>, vault: &Acceptance) -> String {
    let Some(g) = open_gain else { return "no open holdout score to compare".into() };
    if g <= 0.0 {
        return "consistent (the pick was not ahead of the runner-up on the open holdout)".into();
    }
    if vault.p_better <= 1.0 - accept::MIN_P_BETTER {
        format!("vault contradicts the holdout: the runner-up is better on the vault (P(pick better) {:.3}): likely holdout overfitting", vault.p_better)
    } else if vault.gain < 0.0 {
        format!("the sign of the gain flipped on the vault ({:+.6} vs {g:+.6} open; P(pick better) {:.3}, not significant)", vault.gain, vault.p_better)
    } else {
        "consistent".into()
    }
}

/// The best banked candidate of this epoch that isn't a pick (open holdout score).
fn runner_up(ws: &Ws, comp: &Comp, picks: &[(String, Option<f64>)]) -> Option<(String, f64)> {
    let bank = crate::bank::latest(ws).ok()?;
    bank.into_values()
        .filter(|b| b.status == BankStatus::Kept && !b.holdout.is_nan() && !picks.iter().any(|(p, _)| p == &b.exp))
        .filter(|b| Path::new(&b.holdout_preds).exists() && !crate::twins::is_twin(ws, &b.exp) && crate::cv::in_current_epoch(ws, &b.exp))
        .fold(None::<(String, f64)>, |acc, b| match acc {
            Some(a) if !comp.direction.better(b.holdout, a.1) => Some(a),
            _ => Some((b.exp, b.holdout)),
        })
}

fn preds_of(ws: &Ws, exp: &str) -> std::path::PathBuf {
    ws.jobs_dir().join(exp).join("full").join("out").join("hk_holdout_preds.csv")
}

/// The vault check of final picks: per pick, its open holdout score, its vault score, and the
/// paired comparison with the runner-up on the vault (`verdict`).
pub fn check_picks(ws: &Ws, comp: &Comp, picks: &[(String, Option<f64>)]) -> Vec<Value> {
    if !exists(ws) {
        return vec![];
    }
    let reference = runner_up(ws, comp, picks);
    let adapter = comp.scorer == ScorerType::Adapter;
    let blocks = if crate::cv::spec_of(comp).scheme.structured() { crate::step::holdout_blocks(ws) } else { None };
    let ref_vault: Option<Result<Value>> = match (&reference, adapter) {
        (Some((r, _)), true) => Some(adapter_metric(ws, comp, &preds_of(ws, r), &resample_opts(ws, comp, "vault"))),
        _ => None,
    };
    picks
        .iter()
        .map(|(exp, open)| {
            let preds = preds_of(ws, exp);
            let (score, paired): (Result<f64>, Option<Result<Acceptance>>) = if adapter {
                let mine = adapter_metric(ws, comp, &preds, &resample_opts(ws, comp, "vault"));
                let paired = match (&mine, &ref_vault) {
                    (Ok(m), Some(Ok(r))) => Some(adapter_paired(ws, comp, m, r, 0.0, accept::MIN_P_BETTER)),
                    (_, Some(Err(e))) => Some(Err(anyhow::anyhow!("runner-up vault score unavailable: {e:#}"))),
                    _ => None,
                };
                (mine.map(|v| v["score"].as_f64().unwrap_or(f64::NAN)), paired)
            } else {
                let s = crate::rescore::score_holdout(&comp.metric, &comp.id_col, &comp.target_cols, &preds, &labels_path(ws), false);
                let paired = reference.as_ref().map(|(r, _)| {
                    accept::paired_bootstrap_blocks(&comp.metric, &comp.id_col, &comp.target_cols, &preds, &preds_of(ws, r), &labels_path(ws), comp.direction, 0.0, accept::MIN_P_BETTER, accept::BOOTSTRAP_B, comp.seed, blocks.as_ref())
                });
                (s, paired)
            };
            let open_gain = match (open, &reference) {
                (Some(o), Some((_, r))) => Some(comp.direction.gain(*o, *r)),
                _ => None,
            };
            match score {
                Ok(v) => {
                    let (flag, cmp) = match (&reference, paired) {
                        (None, _) => ("no runner-up to compare with on the vault".to_string(), Value::Null),
                        (Some(_), Some(Ok(a))) => (verdict(open_gain, &a), json!({"gain": a.gain, "p_better": a.p_better, "ci": [a.ci_low, a.ci_high], "detail": a.detail})),
                        (Some(_), Some(Err(e))) => (format!("paired vault comparison unavailable: {e:#}"), Value::Null),
                        (Some(_), None) => ("paired vault comparison unavailable".to_string(), Value::Null),
                    };
                    json!({"exp": exp, "open": open, "vault": v, "runner_up": reference.as_ref().map(|r| &r.0), "open_gain_vs_runner_up": open_gain, "vault_vs_runner_up": cmp, "flag": flag})
                }
                Err(e) => json!({"exp": exp, "open": open, "vault": null, "flag": format!("vault score unavailable: {e:#}")}),
            }
        })
        .collect()
}

// ---------------------------------------------------------------- endgame refit (E2)

/// A refit is not recommended when it loses to its as-is pick on the vault with P ≥ this.
pub const REFIT_LOSE_P: f64 = 0.8;
/// Test predictions of a sound refit agree with its as-is pick at least this much (Pearson, or
/// label agreement for label metrics); below it the refit is treated as broken.
pub const REFIT_MIN_CORR: f64 = 0.95;

/// The vault ids (raw id text, as the split and train hold them), in file order; the id is read
/// from the `id_col` column by name.
pub fn vault_ids(ws: &Ws, id_col: &str) -> Result<Vec<String>> {
    let (h, rows) = crate::rescore::read_csv(&labels_path(ws))?;
    let ic = crate::rescore::col(&h, id_col)?;
    Ok(rows.into_iter().filter_map(|r| r.into_iter().nth(ic)).collect())
}

/// The refit recommendation from the vault check. Pure.
pub fn refit_verdict(p_lose: f64, test_corr: f64) -> (&'static str, String) {
    if test_corr < REFIT_MIN_CORR {
        ("asis", format!("refit test predictions agree only {test_corr:.3} with the as-is pick (< {REFIT_MIN_CORR}): treated as broken"))
    } else if p_lose >= REFIT_LOSE_P {
        ("asis", format!("refit loses to the as-is pick on the vault with P {p_lose:.2} (>= {REFIT_LOSE_P})"))
    } else {
        ("refit", format!("refit does not clearly lose on the vault (P(loses) {p_lose:.2}) and agrees {test_corr:.3} with the as-is pick on test"))
    }
}

/// Agreement of two submission files (first column the id, the rest predictions), aligned by id:
/// Pearson over all prediction cells when every value is numeric and `labels` is false, else
/// the share of equal cells. Pure (reads the files).
pub fn test_agreement(a: &std::path::Path, b: &std::path::Path, labels: bool) -> Result<f64> {
    let (ha, ra) = crate::rescore::read_csv(a)?;
    let (hb, rb) = crate::rescore::read_csv(b)?;
    anyhow::ensure!(ha.len() == hb.len() && ha.len() >= 2, "the two submissions have different columns");
    let bm: HashMap<String, &Vec<String>> = rb.iter().map(|r| (crate::rescore::id_key(&r[0]), r)).collect();
    let (mut x, mut y, mut sx, mut sy) = (vec![], vec![], vec![], vec![]);
    for r in &ra {
        let o = bm.get(&crate::rescore::id_key(&r[0])).with_context(|| format!("id {} missing from {}", r[0], b.display()))?;
        for j in 1..ha.len() {
            let (u, v) = (r.get(j).cloned().unwrap_or_default(), o.get(j).cloned().unwrap_or_default());
            if let (Ok(p), Ok(q)) = (crate::rescore::num(&u), crate::rescore::num(&v)) {
                x.push(p);
                y.push(q);
            }
            sx.push(u);
            sy.push(v);
        }
    }
    anyhow::ensure!(ra.len() == rb.len() && !sx.is_empty(), "the two submissions cover different rows");
    if !labels && x.len() == sx.len() {
        let c = crate::bank::pearson(&x, &y);
        // Two constant files that are equal agree fully.
        return Ok(if c.is_nan() { if x == y { 1.0 } else { 0.0 } } else { c });
    }
    Ok(sx.iter().zip(&sy).filter(|(u, v)| crate::rescore::id_key(u) == crate::rescore::id_key(v)).count() as f64 / sx.len() as f64)
}

/// The vault check of an endgame refit (E2): the as-is pick and its refit, both predicting the
/// vault rows, compared by paired (block) bootstrap; the refit is recommended unless it loses
/// with P ≥ `REFIT_LOSE_P` or its test predictions agree below `REFIT_MIN_CORR` with the as-is
/// pick. The vault is read here and in `check_picks` only, at the final-pick gate.
pub fn check_refit(ws: &Ws, comp: &crate::model::Comp, asis_vault: &std::path::Path, refit_vault: &std::path::Path, asis_test: &std::path::Path, refit_test: &std::path::Path) -> Result<Value> {
    let labels = labels_path(ws);
    let score = |p: &std::path::Path| crate::rescore::score_holdout(&comp.metric, &comp.id_col, &comp.target_cols, p, &labels, false);
    let (a, r) = (score(asis_vault).context("as-is vault score")?, score(refit_vault).context("refit vault score")?);
    let blocks = crate::step::holdout_blocks(ws);
    let acc = crate::accept::paired_bootstrap_blocks(&comp.metric, &comp.id_col, &comp.target_cols, refit_vault, asis_vault, &labels, comp.direction, 0.0, 0.0, crate::accept::BOOTSTRAP_B, 17, blocks.as_ref())?;
    let p_lose = 1.0 - acc.p_better;
    let corr = test_agreement(asis_test, refit_test, matches!(comp.metric.as_str(), "accuracy" | "f1"))?;
    let (rec, why) = refit_verdict(p_lose, corr);
    Ok(json!({"asis_vault": a, "refit_vault": r, "p_refit_loses": p_lose, "test_corr": corr, "recommend": rec, "why": why, "detail": acc.detail}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refit_verdicts() {
        assert_eq!(refit_verdict(0.5, 0.99).0, "refit");
        assert_eq!(refit_verdict(0.79, 0.95).0, "refit");
        assert_eq!(refit_verdict(0.8, 0.99).0, "asis", "loses with P >= 0.8");
        assert_eq!(refit_verdict(0.1, 0.94).0, "asis", "a broken refit");
    }

    #[test]
    fn the_vault_takes_a_stable_fifth_and_scorers_skip_it() {
        let d = tempfile::tempdir().unwrap();
        let ws = Ws { slug: "v".into(), root: d.path().to_path_buf() };
        std::fs::create_dir_all(ws.split_dir()).unwrap();
        let full = d.path().join("full.csv");
        let mut t = String::from("id,y\n");
        let mut p = String::from("id,y\n");
        for i in 0..1000 {
            t.push_str(&format!("{i},{}\n", i % 2));
            p.push_str(&format!("{i},{}\n", i % 2));
        }
        std::fs::write(&full, t).unwrap();
        let info = carve(&ws, "sha1", &full, "id", None).unwrap();
        let n = info["vault"].as_u64().unwrap();
        assert!((150..=250).contains(&n), "about a fifth: {n}");
        assert_eq!(n + info["open"].as_u64().unwrap(), 1000);
        assert_eq!(carve(&ws, "sha1", &full, "id", None).unwrap()["vault"], n, "stable");
        // Predictions over the whole holdout score on the open rows only, and on the vault apart.
        let preds = d.path().join("p.csv");
        std::fs::write(&preds, p).unwrap();
        let open = crate::rescore::score_holdout("accuracy", "id", &["y".to_string()], &preds, &ws.split_dir().join("holdout_labels.csv"), false).unwrap();
        let vault = crate::rescore::score_holdout("accuracy", "id", &["y".to_string()], &preds, &labels_path(&ws), false).unwrap();
        assert_eq!((open, vault), (1.0, 1.0));
        // The acceptance bootstrap takes predictions over the whole holdout too (vault rows are
        // skipped, every open label must be predicted).
        let a = accept::paired_bootstrap("accuracy", "id", &["y".to_string()], &preds, &preds, &ws.split_dir().join("holdout_labels.csv"), Direction::Max, 0.0, 0.8, 100, 1).unwrap();
        assert_eq!(a.gain, 0.0);
        // Whole blocks go together.
        let blocks: HashMap<String, String> = (0..1000).map(|i| (i.to_string(), format!("b{}", i / 10))).collect();
        std::fs::write(&full, (0..1000).fold(String::from("id,y\n"), |s, i| s + &format!("{i},1\n"))).unwrap();
        carve(&ws, "sha2", &full, "id", Some(&blocks)).unwrap();
        let v = std::fs::read_to_string(labels_path(&ws)).unwrap();
        let ids: std::collections::HashSet<usize> = v.lines().skip(1).map(|l| l.split(',').next().unwrap().parse().unwrap()).collect();
        assert!(ids.iter().all(|i| (i / 10 * 10..i / 10 * 10 + 10).all(|j| ids.contains(&j))), "blocks are whole");
    }

    /// B6c: the id is found by name, not assumed to be the first column.
    #[test]
    fn carve_reads_the_id_column_by_name() {
        let d = tempfile::tempdir().unwrap();
        let ws = Ws { slug: "v".into(), root: d.path().to_path_buf() };
        std::fs::create_dir_all(ws.split_dir()).unwrap();
        let full = d.path().join("full.csv");
        // The first column is the target (constant): keyed on it, everything would land on one side.
        std::fs::write(&full, (0..1000).fold(String::from("y,PassengerId\n"), |s, i| s + &format!("1,{i}\n"))).unwrap();
        let info = carve(&ws, "sha1", &full, "PassengerId", None).unwrap();
        let n = info["vault"].as_u64().unwrap();
        assert!((150..=250).contains(&n), "about a fifth: {info}");
        assert!(carve(&ws, "sha1", &full, "id", None).is_err(), "unknown id column");
    }

    /// B6c: adapter splits get a vault too, by whole group, as a uid list.
    #[test]
    fn adapter_vault_is_a_uid_list_by_group() {
        let d = tempfile::tempdir().unwrap();
        let ws = Ws { slug: "v".into(), root: d.path().to_path_buf() };
        std::fs::create_dir_all(ws.split_dir()).unwrap();
        let uids: Vec<String> = (0..2000).map(|i| format!("u{i}")).collect();
        let groups: HashMap<String, String> = uids.iter().enumerate().map(|(i, u)| (u.clone(), format!("g{}", i / 20))).collect();
        let info = carve_units(&ws, "sha", &uids, Some(&groups)).unwrap();
        let n = info["vault"].as_u64().unwrap();
        assert!((200..=600).contains(&n) && n % 20 == 0, "whole groups, about a fifth: {info}");
        let v: Value = store::load_json(&uids_path(&ws)).unwrap();
        let vu: std::collections::HashSet<String> = serde_json::from_value(v["uids"].clone()).unwrap();
        assert_eq!(vu.len() as u64, n);
        for g in 0..100 {
            let inside = (g * 20..g * 20 + 20).filter(|i| vu.contains(&format!("u{i}"))).count();
            assert!(inside == 0 || inside == 20, "group {g} split");
        }
        assert!(exists(&ws));
        // Too few units: no vault, and no stale list.
        let info = carve_units(&ws, "sha", &uids[..100], None).unwrap();
        assert_eq!(info["vault"], 0);
        assert!(!uids_path(&ws).exists());
    }

    #[test]
    fn verdict_flags_overfitting_and_sign_flips() {
        let a = |gain: f64, p: f64| Acceptance { accept: false, gain, p_better: p, ci_low: gain, ci_high: gain, detail: String::new() };
        assert_eq!(verdict(Some(0.01), &a(0.004, 0.7)), "consistent");
        assert!(verdict(Some(0.01), &a(-0.002, 0.35)).starts_with("the sign of the gain flipped"));
        assert!(verdict(Some(0.01), &a(-0.02, 0.1)).contains("likely holdout overfitting"));
        // Behind the runner-up on the open holdout already: being behind on the vault is consistent.
        assert!(verdict(Some(-0.01), &a(-0.02, 0.05)).starts_with("consistent"));
        assert!(verdict(None, &a(0.0, 0.5)).starts_with("no open"));
    }

    #[test]
    fn resample_comparison_needs_the_same_units() {
        let c = json!({"score": 0.6, "resamples": [0.61, 0.62, 0.59, 0.6], "resample_units": 40, "resample_key": "k"});
        let h = json!({"score": 0.5, "resamples": [0.5, 0.52, 0.49, 0.51], "resample_units": 40, "resample_key": "k"});
        let a = paired_from_resamples(&c, &h, Direction::Max, 0.0, 0.8).unwrap();
        assert!(a.accept && a.p_better == 1.0, "{}", a.detail);
        let mut h2 = h.clone();
        h2["resample_key"] = json!("other");
        assert!(paired_from_resamples(&c, &h2, Direction::Max, 0.0, 0.8).is_err());
        // A failed resample (null) is dropped, not counted as a tie.
        let c3 = json!({"score": 0.6, "resamples": [0.61, null, 0.59, 0.6], "resample_units": 40, "resample_key": "k"});
        let a = paired_from_resamples(&c3, &h, Direction::Max, 0.0, 0.8).unwrap();
        assert!(a.detail.contains("over 3 paired resamples"), "{}", a.detail);
    }
}
