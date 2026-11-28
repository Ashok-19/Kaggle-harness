//! Kernel script assembly and result parsing. OWNER: worker agent A.
//! Layout: HK_CONFIG, then kit source, then agent solution, then score cell.

use crate::model::Comp;
use anyhow::Result;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use serde::{Deserialize, Serialize};

pub const KIT_SRC: &str = include_str!("../../../kit/hk_kit.py");
pub const SCORE_CELL: &str = include_str!("../../../kit/score_cell.py");
pub const SPLIT_JOB: &str = include_str!("../../../kit/split_job.py");
pub const RUN_LOCAL: &str = include_str!("../../../kit/run_local.py");

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Smoke,
    Full,
}

/// Parsed `HK_RESULT {json}` line printed by the score cell.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HkResult {
    pub exp: String,
    pub mode: Mode,
    pub ok: bool,
    pub error: Option<String>,
    pub holdout_score: Option<f64>,
    pub pred_hash: Option<String>,
    pub n_holdout: Option<u64>,
    pub n_test: Option<u64>,
    pub runtime_s: Option<f64>,
    pub kit_sha: Option<String>,
}

/// The split as stored in `split/split.json` (ids as strings).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Split {
    pub holdout_ids: Vec<String>,
    /// fold index per non-holdout id
    pub folds: std::collections::BTreeMap<String, u32>,
    pub seed: u64,
}

/// Wall-clock budget handed to `hk.time_left()` (Kaggle kernels stop at 9h).
pub const TIME_BUDGET_S: u64 = 30_000;

pub fn kit_sha() -> String {
    let mut h = Sha256::new();
    h.update(KIT_SRC.as_bytes());
    h.update(SCORE_CELL.as_bytes());
    hex::encode(h.finalize())
}

fn split_b64(split: &Split) -> Result<String> {
    use base64::Engine;
    use flate2::{write::GzEncoder, Compression};
    use std::io::Write;
    let mut enc = GzEncoder::new(Vec::new(), Compression::default());
    enc.write_all(&serde_json::to_vec(split)?)?;
    Ok(base64::engine::general_purpose::STANDARD.encode(enc.finish()?))
}

fn config_value(comp: &Comp, split: &Split, exp: &str, mode: &str) -> Result<Value> {
    Ok(json!({
        "competition": comp.competition,
        "slug": comp.slug,
        "metric": comp.metric,
        "direction": comp.direction,
        "task": comp.task,
        "id_col": comp.id_col,
        "target_cols": comp.target_cols,
        "train_file": comp.train_file,
        "test_file": comp.test_file,
        "sample_submission": comp.sample_submission,
        "exp": exp,
        "mode": mode,
        "seed": comp.seed,
        "smoke_rows": comp.smoke_rows,
        "kit_sha": kit_sha(),
        "time_budget_s": TIME_BUDGET_S,
        "split_b64": split_b64(split)?,
    }))
}

/// Config for local runs (`work/_sample/hk_config.json`). MODE is "local"; holdout ids are withheld.
pub fn local_config_json(comp: &Comp, split: &Split) -> String {
    let s = Split { holdout_ids: vec![], folds: split.folds.clone(), seed: split.seed };
    config_value(comp, &s, "local", "local").map(|v| v.to_string()).unwrap_or_default()
}

/// A Python string literal for `s` (a JSON string is a valid Python literal).
fn py_str(s: &str) -> String {
    serde_json::to_string(s).expect("string serializes")
}

pub fn assemble_experiment(comp: &Comp, split: &Split, exp: &str, mode: Mode, solution: &str) -> Result<String> {
    let mode_s = match mode {
        Mode::Smoke => "smoke",
        Mode::Full => "full",
    };
    let cfg = config_value(comp, split, exp, mode_s)?.to_string();
    let sha = kit_sha();
    Ok(format!(
        r#"# === hk config ===
import json, sys, time, traceback, types, linecache
HK_CONFIG = json.loads({cfg})
# === hk_kit {sha} ===
_HK_KIT_SRC = {kit}
hk = types.ModuleType("hk")
hk.__file__ = "hk_kit.py"
hk._HK_CONFIG = HK_CONFIG
sys.modules["hk"] = hk
exec(compile(_HK_KIT_SRC, "hk_kit.py", "exec"), hk.__dict__)
# === hk score cell: prepared before agent code so config and libraries are captured first ===
_HK_SCORE_SRC = {score}
_hk_sc = {{"__name__": "hk_score_cell", "HK_CONFIG": HK_CONFIG}}
exec(compile(_HK_SCORE_SRC, "score_cell.py", "exec"), _hk_sc)
_hk_main = _hk_sc.pop("main")
# === agent solution ===
_HK_SOLUTION_SRC = {sol}
_hk_load_err = None
_hk_sol = types.ModuleType("solution")
_hk_sol.__file__ = "solution.py"
sys.modules["solution"] = _hk_sol
linecache.cache["solution.py"] = (len(_HK_SOLUTION_SRC), None, _HK_SOLUTION_SRC.splitlines(True), "solution.py")
try:
    exec(compile(_HK_SOLUTION_SRC, "solution.py", "exec"), _hk_sol.__dict__)
except BaseException:
    _hk_load_err = traceback.format_exc()
# === hk score cell: run ===
_hk_main(_hk_sol, _hk_load_err)
"#,
        cfg = py_str(&cfg),
        kit = py_str(KIT_SRC),
        score = py_str(SCORE_CELL),
        sol = py_str(solution),
    ))
}

/// Script for the harness-owned split kernel.
pub fn assemble_split(comp: &Comp) -> Result<String> {
    let cfg = json!({
        "competition": comp.competition,
        "slug": comp.slug,
        "task": comp.task,
        "id_col": comp.id_col,
        "target_cols": comp.target_cols,
        "train_file": comp.train_file,
        "test_file": comp.test_file,
        "holdout_frac": comp.holdout_frac,
        "n_folds": comp.n_folds,
        "seed": comp.seed,
    })
    .to_string();
    Ok(format!("# === hk split config ===\nimport json\nHK_CONFIG = json.loads({})\n# === hk split job ===\n{}\n", py_str(&cfg), SPLIT_JOB))
}

/// Find the last parseable `HK_RESULT {json}` in a log (tolerates line prefixes).
pub fn parse_result(log: &str) -> Option<HkResult> {
    parse_marker(log, "HK_RESULT ")
}

/// Find the last parseable `HK_PROFILE {json}` in a log.
pub fn parse_profile(log: &str) -> Option<Value> {
    parse_marker(log, "HK_PROFILE ")
}

fn parse_marker<T: serde::de::DeserializeOwned>(log: &str, marker: &str) -> Option<T> {
    let mut end = log.len();
    while let Some(pos) = log[..end].rfind(marker) {
        let rest = &log[pos + marker.len()..];
        if let Some(Ok(v)) = serde_json::Deserializer::from_str(rest).into_iter::<T>().next() {
            return Some(v);
        }
        end = pos;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Direction, Roles, ScorerType, Task};
    use std::path::Path;
    use std::process::Command;

    fn comp() -> Comp {
        Comp {
            slug: "titanic".into(),
            competition: "titanic".into(),
            metric: "accuracy".into(),
            direction: Direction::Max,
            scorer: ScorerType::Holdout,
            task: Task::Binary,
            id_col: "PassengerId".into(),
            target_cols: vec!["Survived".into()],
            train_file: "train.csv".into(),
            test_file: "test.csv".into(),
            sample_submission: "gender_submission.csv".into(),
            holdout_frac: 0.2,
            n_folds: 5,
            seed: 42,
            smoke_rows: 200,
            daily_submission_cap: 5,
            target: "top 10%".into(),
            deadline: None,
            out_of_scope: vec![],
            roles: Roles::default(),
            approved: false,
        }
    }

    const GEN_DATA: &str = r#"
import numpy as np, pandas as pd, os, sys
d = sys.argv[1]; os.makedirs(d, exist_ok=True)
rng = np.random.RandomState(0)
n = 1300
sex = rng.choice(["male", "female"], n); pc = rng.choice([1, 2, 3], n)
age = rng.normal(30, 12, n).clip(1, 80); age[rng.rand(n) < 0.15] = np.nan
fare = rng.gamma(2, 15, n); emb = rng.choice(["S", "C", "Q"], n)
logit = 1.5 * (sex == "female") - 0.8 * (pc - 2) + rng.normal(0, 0.8, n)
y = (logit > 0.5).astype(int)
df = pd.DataFrame({"PassengerId": np.arange(1, n + 1), "Pclass": pc, "Sex": sex, "Age": age, "Fare": fare, "Embarked": emb})
df.iloc[:900].assign(Survived=y[:900]).to_csv(d + "/train.csv", index=False)
df.iloc[900:].to_csv(d + "/test.csv", index=False)
pd.DataFrame({"PassengerId": df.PassengerId[900:], "Survived": 0}).to_csv(d + "/gender_submission.csv", index=False)
"#;

    const SOLUTION: &str = r#"
import hk
import numpy as np
from sklearn.ensemble import HistGradientBoostingClassifier

def prep(df):
    X = df.drop(columns=[hk.ID_COL] + hk.TARGET_COLS, errors="ignore").copy()
    X["Sex"] = (X["Sex"] == "male").astype(int)
    X["Embarked"] = X["Embarked"].map({"S": 0, "C": 1, "Q": 2})
    return X

def fit(train, unlabeled):
    hk.seed_everything()
    f = hk.folds(train)
    hk.report(n_train=len(train), n_folds_seen=int(len(set(f))), time_left_ok=hk.time_left() > 0, mode=hk.MODE)
    m = HistGradientBoostingClassifier(max_iter=60, random_state=hk.SEED)
    return m.fit(prep(train), train[hk.TARGET_COLS[0]])

def predict(model, features):
    return model.predict(prep(features))
"#;

    fn run_py(args: &[&str], cwd: &Path, input: &Path, work: &Path) -> String {
        let out = Command::new("python3")
            .args(args)
            .current_dir(cwd)
            .env("HK_INPUT_DIR", input)
            .env("HK_WORK_DIR", work)
            .output()
            .expect("python3");
        format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
    }

    #[test]
    fn sha_and_parse() {
        assert_eq!(kit_sha().len(), 64);
        let log = "noise\nHK_RESULT {\"exp\":\"a\",\"mode\":\"smoke\",\"ok\":false,\"error\":\"x\",\"holdout_score\":null,\"pred_hash\":null,\"n_holdout\":null,\"n_test\":null,\"runtime_s\":1.0,\"kit_sha\":null}\nHK_RESULT {\"exp\":\"b\",\"mode\":\"full\",\"ok\":true,\"error\":null,\"holdout_score\":0.8,\"pred_hash\":\"h\",\"n_holdout\":3,\"n_test\":4,\"runtime_s\":2.0,\"kit_sha\":\"s\"}\ntail";
        let r = parse_result(log).unwrap();
        assert_eq!((r.exp.as_str(), r.ok, r.holdout_score), ("b", true, Some(0.8)));
        assert!(parse_result("HK_RESULT garbage").is_none());
        let p = parse_profile("x\n[t] HK_PROFILE {\"n_train\": 5}\n").unwrap();
        assert_eq!(p["n_train"], 5);
    }

    #[test]
    fn e2e_local_kit() {
        if Command::new("python3").arg("-c").arg("import sklearn, pandas").status().map(|s| !s.success()).unwrap_or(true) {
            eprintln!("skipping: python3 with sklearn/pandas unavailable");
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let t = tmp.path();
        let (input, work) = (t.join("input"), t.join("work"));
        let data = input.join("titanic");
        std::fs::create_dir_all(&work).unwrap();
        let gen = t.join("gen.py");
        std::fs::write(&gen, GEN_DATA).unwrap();
        run_py(&[gen.to_str().unwrap(), data.to_str().unwrap()], t, &input, &work);
        let c = comp();

        // split job
        let sp = t.join("split_kernel.py");
        std::fs::write(&sp, assemble_split(&c).unwrap()).unwrap();
        let log = run_py(&[sp.to_str().unwrap()], t, &input, &work);
        let prof = parse_profile(&log).unwrap_or_else(|| panic!("no profile: {log}"));
        assert_eq!(prof["n_train"], 900);
        let split: Split = serde_json::from_slice(&std::fs::read(work.join("hk_split.json")).unwrap()).unwrap();
        assert_eq!(split.holdout_ids.len(), 180);
        assert_eq!(split.folds.len(), 720);
        for f in ["hk_holdout_labels.csv", "hk_sample_train.csv", "hk_sample_test.csv"] {
            assert!(work.join(f).exists(), "{f}");
        }

        // experiments
        let runs = [(Mode::Smoke, SOLUTION, true), (Mode::Full, SOLUTION, true)];
        let mut hashes = vec![];
        for (mode, sol, ok) in runs {
            let s = assemble_experiment(&c, &split, "exp-001", mode, sol).unwrap();
            let script = t.join("kernel.py");
            std::fs::write(&script, s).unwrap();
            let log = run_py(&[script.to_str().unwrap()], t, &input, &work);
            let r = parse_result(&log).unwrap_or_else(|| panic!("no result: {log}"));
            println!("{mode:?}: {r:?}");
            assert_eq!(r.ok, ok, "{log}");
            assert!(r.holdout_score.unwrap() > 0.7, "{r:?}");
            assert_eq!(r.kit_sha.as_deref(), Some(kit_sha().as_str()));
            assert!(log.contains("HK_REPORT"));
            assert_eq!(log.matches("HK_RESULT ").count(), 1);
            hashes.push(r.pred_hash.clone());
            if mode == Mode::Full {
                assert_eq!(r.n_holdout, Some(180));
                assert_eq!(r.n_test, Some(400));
                let sub = std::fs::read_to_string(work.join("submission.csv")).unwrap();
                assert_eq!(sub.lines().count(), 401);
                assert_eq!(sub.lines().next().unwrap(), "PassengerId,Survived");
                // Integer labels, like the sample submission (float "0.0" scores 0 on Kaggle).
                for l in sub.lines().skip(1) {
                    let v = l.split(',').nth(1).unwrap();
                    assert!(v == "0" || v == "1", "non-integer label {v:?} in submission");
                }
            } else {
                assert_eq!(r.n_holdout, Some(180));
                assert_eq!(r.n_test, Some(200));
            }
        }

        // failing solution
        let bad = "def fit(train, unlabeled):\n    raise ValueError('boom')\ndef predict(m, f):\n    return []\n";
        let script = t.join("bad.py");
        std::fs::write(&script, assemble_experiment(&c, &split, "exp-002", Mode::Smoke, bad).unwrap()).unwrap();
        let log = run_py(&[script.to_str().unwrap()], t, &input, &work);
        let r = parse_result(&log).unwrap();
        assert!(!r.ok && r.error.as_deref().unwrap().contains("boom"), "{r:?}");
        assert!(r.error.unwrap().len() <= 3000);
        // import-time failure
        let bad = "import not_a_module\ndef fit(t,u): pass\ndef predict(m,f): pass\n";
        std::fs::write(&script, assemble_experiment(&c, &split, "exp-003", Mode::Smoke, bad).unwrap()).unwrap();
        let r = parse_result(&run_py(&[script.to_str().unwrap()], t, &input, &work)).unwrap();
        assert!(!r.ok && r.error.unwrap().contains("not_a_module"));
        // wrong shape
        let bad = "def fit(t,u): return 0\ndef predict(m,f): return [1,2,3]\n";
        std::fs::write(&script, assemble_experiment(&c, &split, "exp-004", Mode::Smoke, bad).unwrap()).unwrap();
        let r = parse_result(&run_py(&[script.to_str().unwrap()], t, &input, &work)).unwrap();
        assert!(!r.ok && r.error.unwrap().contains("shape"));

        // local run
        let sample = work.join("_sample");
        std::fs::create_dir_all(&sample).unwrap();
        std::fs::write(sample.join("hk.py"), KIT_SRC).unwrap();
        std::fs::write(sample.join("hk_config.json"), local_config_json(&c, &split)).unwrap();
        std::fs::write(sample.join("run_local.py"), RUN_LOCAL).unwrap();
        std::fs::copy(work.join("hk_sample_train.csv"), sample.join("train.csv")).unwrap();
        std::fs::copy(work.join("hk_sample_test.csv"), sample.join("test.csv")).unwrap();
        std::fs::create_dir_all(work.join("exp-001")).unwrap();
        std::fs::write(work.join("exp-001/solution.py"), SOLUTION.replace("mode=hk.MODE", "mode=hk.MODE, x=1")).unwrap();
        let log = run_py(&["_sample/run_local.py", "exp-001/solution.py"], &work, &input, &work);
        println!("{log}");
        assert!(log.contains("LOCAL_CHECK ok") && log.contains("\"mode\": \"local\""), "{log}");
        assert!(log.contains("(400, )") || log.contains("shape (400,)"), "{log}");
    }
}
