//! The sealed vault (docs/adaptive-validation.md, step 5): a slice of the holdout that no
//! experiment is ever scored on, read only to confirm final picks.
//!
//! At a new tabular split, 20% of the holdout (whole blocks when the split has blocks; chosen
//! by a hash of the split and the id, so it is stable) moves out of `holdout_labels.csv` into
//! `vault_labels.csv`. Every scorer, the acceptance bootstrap and blends read only the open
//! labels, so nothing tunes on the vault; workers never see a vault number. At the final-pick
//! gate each pick is scored on the vault next to its open holdout score, and a pick whose vault
//! score is clearly worse is flagged (holdout overfitting). Splits made before this have no
//! vault and work as before.

use crate::paths::Ws;
use crate::store;
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::collections::HashMap;

pub const SHARE: f64 = 0.2;
/// Vault rows below this: no vault (too few to say anything; the holdout keeps them).
const MIN_ROWS: usize = 50;

pub fn labels_path(ws: &Ws) -> std::path::PathBuf {
    ws.split_dir().join("vault_labels.csv")
}

/// Is this key in the vault? Deterministic in (split sha, key). Pure.
pub fn in_vault(split_sha: &str, key: &str) -> bool {
    let h = store::sha256_hex(format!("vault|{split_sha}|{key}").as_bytes());
    let v = u32::from_str_radix(&h[..8], 16).unwrap_or(u32::MAX);
    (v as f64) / (u32::MAX as f64) < SHARE
}

/// Carve the vault out of a freshly installed split: rewrite `holdout_labels.csv` with the open
/// rows and write the vault rows apart. `blocks`: id -> block (whole blocks go together).
pub fn carve(ws: &Ws, split_sha: &str, full_labels: &std::path::Path, blocks: Option<&HashMap<String, String>>) -> Result<Value> {
    let text = std::fs::read_to_string(full_labels).context("read the holdout labels")?;
    let mut lines = text.lines();
    let header = lines.next().context("empty labels file")?.to_string();
    let rows: Vec<&str> = lines.filter(|l| !l.trim().is_empty()).collect();
    let id_of = |l: &str| crate::rescore::id_key(l.split(',').next().unwrap_or(""));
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

/// The vault check of final picks: per pick, its open holdout score, its vault score and a flag
/// when the vault is clearly worse (> 2% relative, or the sign of the gain flips).
pub fn check_picks(ws: &Ws, comp: &crate::model::Comp, picks: &[(String, Option<f64>)]) -> Vec<Value> {
    if !labels_path(ws).exists() {
        return vec![];
    }
    picks
        .iter()
        .map(|(exp, open)| {
            let preds = ws.jobs_dir().join(exp).join("full").join("out").join("hk_holdout_preds.csv");
            match crate::rescore::score_holdout(&comp.metric, &comp.id_col, &comp.target_cols, &preds, &labels_path(ws), false) {
                Ok(v) => {
                    let worse = open.map(|o| comp.direction.gain(v, o) < -(0.02 * o.abs()).max(1e-12)).unwrap_or(false);
                    json!({"exp": exp, "open": open, "vault": v, "flag": if worse { "vault clearly worse than the holdout: likely holdout overfitting" } else { "consistent" }})
                }
                Err(e) => json!({"exp": exp, "open": open, "vault": null, "flag": format!("vault score unavailable: {e}")}),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let info = carve(&ws, "sha1", &full, None).unwrap();
        let n = info["vault"].as_u64().unwrap();
        assert!((150..=250).contains(&n), "about a fifth: {n}");
        assert_eq!(n + info["open"].as_u64().unwrap(), 1000);
        assert_eq!(carve(&ws, "sha1", &full, None).unwrap()["vault"], n, "stable");
        // Predictions over the whole holdout score on the open rows only, and on the vault apart.
        let preds = d.path().join("p.csv");
        std::fs::write(&preds, p).unwrap();
        let open = crate::rescore::score_holdout("accuracy", "id", &["y".to_string()], &preds, &ws.split_dir().join("holdout_labels.csv"), false).unwrap();
        let vault = crate::rescore::score_holdout("accuracy", "id", &["y".to_string()], &preds, &labels_path(&ws), false).unwrap();
        assert_eq!((open, vault), (1.0, 1.0));
        // Whole blocks go together.
        let blocks: HashMap<String, String> = (0..1000).map(|i| (i.to_string(), format!("b{}", i / 10))).collect();
        std::fs::write(&full, (0..1000).fold(String::from("id,y\n"), |s, i| s + &format!("{i},1\n"))).unwrap();
        carve(&ws, "sha2", &full, Some(&blocks)).unwrap();
        let v = std::fs::read_to_string(labels_path(&ws)).unwrap();
        let ids: std::collections::HashSet<usize> = v.lines().skip(1).map(|l| l.split(',').next().unwrap().parse().unwrap()).collect();
        assert!(ids.iter().all(|i| (i / 10 * 10..i / 10 * 10 + 10).all(|j| ids.contains(&j))), "blocks are whole");
    }
}
