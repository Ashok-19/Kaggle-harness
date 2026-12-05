//! The "untapped signal" block (wave2-C S1, docs/wave2-design.md): what the data offers that our
//! code has not touched, from the split profile (`kit/split_job.py`) and a scan of our solutions.
//! At most 6 lines, about 300 tokens, in the strategist brief and the restart brief:
//! - train-only columns (absent from test: auxiliary targets, train-time features);
//! - competition files that no solution names (the profile's file listing minus files any
//!   `work/e*/*.py` mentions by name);
//! - the train-vs-test adversarial check: AUC and the features that separate train from test;
//! - columns that no champion-lineage source names (they enter, if at all, as raw inputs).
//!
//! Deterministic and local (no model call, no kernel): the heavy part (the adversarial GBDT) ran
//! once in the split kernel.

use crate::model::{Comp, LedgerRow};
use crate::paths::Ws;
use crate::store;
use serde_json::Value;
use std::collections::{HashMap, HashSet};

/// Names listed per line before "… n more".
pub const UNTAPPED_NAMES_MAX: usize = 12;

fn cut_list(names: &[String], max: usize) -> String {
    let mut s = names.iter().take(max).cloned().collect::<Vec<_>>().join(", ");
    if names.len() > max {
        s.push_str(&format!(" … {} more", names.len() - max));
    }
    s
}

fn quoted(src: &str, name: &str) -> bool {
    src.contains(&format!("\"{name}\"")) || src.contains(&format!("'{name}'"))
}

fn size_text(b: u64) -> String {
    if b >= 1 << 20 {
        format!("{:.1} MB", b as f64 / (1u64 << 20) as f64)
    } else if b >= 1 << 10 {
        format!("{:.0} kB", b as f64 / 1024.0)
    } else {
        format!("{b} B")
    }
}

/// The block from a split profile, every solution source, and the champion lineage's sources.
/// Empty when there is nothing to say. Pure.
pub fn untapped_text(p: &Value, comp: &Comp, all_src: &[String], lineage_src: &[String]) -> String {
    let mut lines: Vec<String> = vec![];
    let excluded: HashSet<&str> = comp.exclude_features.iter().map(|e| e.column.as_str()).collect();
    let train_only: Vec<String> = p["test_cols_missing_vs_train"].as_array().map(|a| a.iter().filter_map(|v| v.as_str()).filter(|c| !excluded.contains(c)).map(String::from).collect()).unwrap_or_default();
    if !train_only.is_empty() {
        lines.push(format!("- Train-only columns (absent from test: auxiliary targets or train-time features): {}", cut_list(&train_only, UNTAPPED_NAMES_MAX)));
    }
    if let Some(files) = p["files"].as_array() {
        let known: HashSet<&str> = [comp.train_file.as_str(), comp.test_file.as_str(), comp.sample_submission.as_str()].into_iter().filter(|s| !s.is_empty()).collect();
        let unused: Vec<String> = files
            .iter()
            .filter_map(|f| Some((f["name"].as_str()?, f["bytes"].as_u64().unwrap_or(0))))
            .filter(|(n, _)| {
                let base = n.rsplit('/').next().unwrap_or(n);
                !known.contains(base) && !known.contains(n) && !all_src.iter().any(|s| s.contains(base))
            })
            .map(|(n, b)| format!("{n} ({})", size_text(b)))
            .collect();
        if !unused.is_empty() {
            lines.push(format!("- Competition files no solution has opened: {}", cut_list(&unused, UNTAPPED_NAMES_MAX)));
        }
    }
    if let Some(auc) = p["shift"]["auc"].as_f64() {
        let top: Vec<String> = p["shift"]["top"].as_array().map(|a| a.iter().filter_map(|t| Some(format!("{} ({:.0}%)", t[0].as_str()?, 100.0 * t[1].as_f64()?))).collect()).unwrap_or_default();
        let note = if auc >= 0.7 { "strong shift" } else if auc >= 0.6 { "mild shift" } else { "little shift" };
        lines.push(format!(
            "- Train vs test (adversarial AUC {auc:.3}, {note}){}",
            if top.is_empty() { String::new() } else { format!(": separating features {}", cut_list(&top, 6)) }
        ));
    }
    if !lineage_src.is_empty() {
        let mut cols: Vec<String> = p["columns"].as_array().map(|a| a.iter().filter_map(|c| c["name"].as_str().map(String::from)).collect()).unwrap_or_default();
        cols.extend(p["columns_more"]["top_nunique"].as_array().map(|a| a.iter().filter_map(|c| c.as_str().map(String::from)).collect::<Vec<_>>()).unwrap_or_default());
        let skip: HashSet<&str> = comp.target_cols.iter().map(String::as_str).chain([comp.id_col.as_str()]).chain(excluded.iter().copied()).chain(train_only.iter().map(String::as_str)).collect();
        let mut seen = HashSet::new();
        let unused: Vec<String> = cols.into_iter().filter(|c| !skip.contains(c.as_str()) && seen.insert(c.clone())).filter(|c| !lineage_src.iter().any(|s| quoted(s, c))).collect();
        if !unused.is_empty() {
            lines.push(format!("- Columns no champion-lineage code names (raw inputs at most, never engineered): {}", cut_list(&unused, UNTAPPED_NAMES_MAX)));
        }
    }
    if lines.is_empty() {
        return String::new();
    }
    format!("UNTAPPED SIGNAL (harness scan of the data against our code; leads, not facts):\n{}", lines.join("\n"))
}

/// Every `.py` source under `work/<exp>/` of the given experiments (all when `exps` is None).
fn sources(ws: &Ws, exps: Option<&[String]>) -> Vec<String> {
    let dirs: Vec<std::path::PathBuf> = match exps {
        Some(e) => e.iter().map(|x| ws.exp_dir(x)).collect(),
        None => std::fs::read_dir(ws.work_dir())
            .map(|rd| rd.flatten().map(|e| e.path()).filter(|p| p.is_dir() && p.file_name().and_then(|n| n.to_str()).map(|n| n.starts_with('e')).unwrap_or(false)).collect())
            .unwrap_or_default(),
    };
    let mut out = vec![];
    for d in dirs {
        for f in std::fs::read_dir(&d).map(|rd| rd.flatten().map(|e| e.path()).collect::<Vec<_>>()).unwrap_or_default() {
            if f.extension().and_then(|x| x.to_str()) == Some("py") {
                if let Ok(t) = std::fs::read_to_string(&f) {
                    out.push(t);
                }
            }
        }
    }
    out
}

/// The champion and its ancestors (ledger parents), newest first. Pure.
pub fn lineage(rows: &[LedgerRow], champion: &str) -> Vec<String> {
    let parent: HashMap<&str, Option<&str>> = rows.iter().map(|r| (r.exp.as_str(), r.parent.as_deref())).collect();
    let mut out = vec![champion.to_string()];
    let mut cur = champion;
    while let Some(Some(p)) = parent.get(cur) {
        if out.iter().any(|e| e == p) || out.len() > 200 {
            break;
        }
        out.push(p.to_string());
        cur = p;
    }
    out
}

/// The block for a workspace (empty before the split profile exists).
pub fn untapped(ws: &Ws, comp: &Comp) -> String {
    let Ok(p) = store::load_json::<Value>(&ws.split_dir().join("profile.json")) else { return String::new() };
    let rows: Vec<LedgerRow> = store::read_jsonl(&ws.ledger()).unwrap_or_default();
    let champ = crate::context::load_state(ws).ok().and_then(|s| s.champion).map(|c| c.exp);
    let lin = champ.map(|c| lineage(&rows, &c)).unwrap_or_default();
    let lineage_src = if lin.is_empty() { vec![] } else { sources(ws, Some(&lin)) };
    untapped_text(&p, comp, &sources(ws, None), &lineage_src)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn comp() -> Comp {
        Comp { id_col: "id".into(), target_cols: vec!["y".into()], train_file: "train.csv".into(), test_file: "test.csv".into(), sample_submission: "sample_submission.csv".into(), ..Default::default() }
    }

    fn profile() -> Value {
        json!({
            "columns": [{"name": "id"}, {"name": "age"}, {"name": "fare"}, {"name": "cabin"}, {"name": "y"}, {"name": "leak_aux"}],
            "columns_more": {"n": 3, "top_nunique": ["sensor_17"]},
            "test_cols_missing_vs_train": ["leak_aux"],
            "files": [{"name": "train.csv", "bytes": 1000}, {"name": "test.csv", "bytes": 900}, {"name": "sample_submission.csv", "bytes": 10},
                      {"name": "weather.csv", "bytes": 3 << 20}, {"name": "extra/stations.parquet", "bytes": 4096}],
            "shift": {"auc": 0.81, "top": [["fare", 0.62], ["age", 0.2]]},
        })
    }

    #[test]
    fn untapped_lists_unused_files() {
        // One solution reads stations.parquet; nothing reads weather.csv.
        let all = vec!["import pandas as pd\ns = pd.read_parquet(hk.INPUT / 'extra' / 'stations.parquet')\n".to_string()];
        let lineage_src = vec!["X['fare_log'] = np.log1p(X['fare'])\nX = X.drop(columns=['cabin'])\n".to_string()];
        let t = untapped_text(&profile(), &comp(), &all, &lineage_src);
        assert!(t.starts_with("UNTAPPED SIGNAL"), "{t}");
        assert!(t.lines().count() <= 15);
        assert!(t.contains("Train-only columns") && t.contains("leak_aux"), "{t}");
        let files = t.lines().find(|l| l.contains("files no solution")).expect("files line");
        assert!(files.contains("weather.csv (3.0 MB)"), "{files}");
        assert!(!files.contains("stations") && !files.contains("train.csv") && !files.contains("sample_submission"), "{files}");
        assert!(t.contains("adversarial AUC 0.810, strong shift") && t.contains("fare (62%)"), "{t}");
        let cols = t.lines().find(|l| l.contains("champion-lineage")).expect("columns line");
        assert!(cols.contains("age") && cols.contains("sensor_17"), "{cols}");
        assert!(!cols.contains("fare") && !cols.contains("cabin") && !cols.contains("id,") && !cols.contains("leak_aux"), "named, id or train-only: {cols}");
        // Nothing to say without a lineage, files or shift: no block at all.
        assert_eq!(untapped_text(&json!({"columns": []}), &comp(), &[], &[]), "");
    }

    /// kit/split_job.py's profile on a 122-column frame: 80 columns listed, the rest summarised;
    /// and the data card's line for them. Needs python3 with pandas (skipped without).
    #[test]
    fn profile_summarises_past_80() {
        let d = tempfile::tempdir().unwrap();
        let job = d.path().join("split_job.py");
        std::fs::write(&job, crate::kernel::SPLIT_JOB).unwrap();
        let cfg = d.path().join("cfg.json");
        std::fs::write(&cfg, r#"{"id_col": "id", "task": "binary", "target_cols": ["y"]}"#).unwrap();
        let py = r#"
import importlib.util, json, sys
import numpy as np, pandas as pd
spec = importlib.util.spec_from_file_location("split_job", sys.argv[1])
m = importlib.util.module_from_spec(spec); spec.loader.exec_module(m)
rng = np.random.RandomState(0)
cols = {"id": np.arange(300), "y": rng.randint(0, 2, 300)}
for i in range(100):
    cols["sensor_%d" % i] = rng.rand(300) if i % 2 else rng.randint(0, 5 + i, 300)
for i in range(20):
    cols["cat%d" % i] = rng.choice(list("abc"), 300)
tr = pd.DataFrame(cols)
print(json.dumps(m.profile(tr, tr.drop(columns=["y"]).head(100), ["y"])))
"#;
        let out = std::process::Command::new("python3").arg("-c").arg(py).arg(&job).env("HK_CONFIG_FILE", &cfg).env("HK_SPLIT_IMPORT_ONLY", "1").output().unwrap();
        if !out.status.success() && String::from_utf8_lossy(&out.stderr).contains("No module named") {
            eprintln!("skipped: {}", String::from_utf8_lossy(&out.stderr));
            return;
        }
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let p: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(p["columns"].as_array().unwrap().len(), 80);
        let more = &p["columns_more"];
        assert_eq!(more["n"], 42);
        assert_eq!(more["top_nunique"].as_array().unwrap().len(), 20);
        assert_eq!(more["prefixes"]["cat"], 20, "{more}");
        let line = crate::context::columns_more_line(more);
        assert!(line.contains("42 more") && line.contains("cat 20") && line.contains("sensor_"), "{line}");
    }

    #[test]
    fn lineage_follows_parents() {
        let row = |e: &str, p: Option<&str>| {
            let meta = crate::model::ExpMeta { exp: e.into(), parent: p.map(String::from), ..Default::default() };
            crate::step::base_row_pub(&meta, crate::model::ExpStatus::Scored, None)
        };
        let rows = vec![row("e0001", None), row("e0002", Some("e0001")), row("e0003", Some("e0001")), row("e0004", Some("e0002"))];
        assert_eq!(lineage(&rows, "e0004"), vec!["e0004", "e0002", "e0001"]);
    }
}
