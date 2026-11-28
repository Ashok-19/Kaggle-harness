//! Kernel script assembly and result parsing. OWNER: worker agent A.
//! Holdout layout: HK_CONFIG, then kit source, then agent solution, then score cell.
//! Exact-objective layout: HK_CONFIG, kit, evaluator, objective cell, agent solution (as a string
//! that only a child process runs), then the objective cell's `main`.

use crate::model::Comp;
use anyhow::{Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use serde::{Deserialize, Serialize};

pub const KIT_SRC: &str = include_str!("../../../kit/hk_kit.py");
pub const SCORE_CELL: &str = include_str!("../../../kit/score_cell.py");
pub const SPLIT_JOB: &str = include_str!("../../../kit/split_job.py");
pub const RUN_LOCAL: &str = include_str!("../../../kit/run_local.py");
pub const OBJECTIVE_CELL: &str = include_str!("../../../kit/objective_cell.py");
pub const RUN_LOCAL_OBJECTIVE: &str = include_str!("../../../kit/run_local_objective.py");
/// The Quantum (google-verifiable-quantum-circuit-compilation) evaluator; copied into the workspace
/// at onboarding (`comps/<slug>/evaluator/evaluator.py`), which is the copy that scores runs.
pub const QUANTUM_EVALUATOR: &str = include_str!("../../../kit/evaluators/quantum.py");
/// Build kernels of exact-objective experiments (agent code in a child process, no evaluator).
pub const BUILD_CELL: &str = include_str!("../../../kit/build_cell.py");
/// Harness-side verification / extraction / assembly (desktop and Kaggle verify kernels).
pub const OBJECTIVE_TOOL: &str = include_str!("../../../kit/objective_tool.py");

/// Evaluator source shipped with the harness, by name (`hk comp new --evaluator <name>`).
pub fn builtin_evaluator(name: &str) -> Option<&'static str> {
    match name {
        "quantum" => Some(QUANTUM_EVALUATOR),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Smoke,
    Full,
    /// exact_objective build kernel (agent code only).
    Build,
    /// exact_objective verify kernel (harness code only).
    Verify,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Smoke => "smoke",
            Mode::Full => "full",
            Mode::Build => "build",
            Mode::Verify => "verify",
        }
    }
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
    /// exact_objective: per-task {source, verified, cost, ratio, seconds, sha256, details}.
    #[serde(default)]
    pub components: Option<Value>,
    /// exact_objective: SHA-256 of the evaluator source that scored the run.
    #[serde(default)]
    pub evaluator_sha: Option<String>,
    /// exact_objective: SHA-256 of the competition's verifier sources and kickmix.so.
    #[serde(default)]
    pub data_sha: Option<String>,
    /// exact_objective: tasks whose artifacts this run built (the rest are fallbacks).
    #[serde(default)]
    pub built_tasks: Option<Vec<String>>,
    /// exact_objective full mode: {complete, sources, bytes} or {complete: false, error}.
    #[serde(default)]
    pub submission: Option<Value>,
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
    let mode_s = mode.as_str();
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

// ---------------------------------------------------------------- exact_objective

/// Wall-clock budget for objective smoke kernels (build + reduced-shot evaluation).
pub const OBJECTIVE_SMOKE_BUDGET_S: u64 = 3_000;

/// A task scored from an earlier verified artifact instead of being rebuilt.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Fallback {
    /// Cost of the artifact under the same salts at full shots.
    pub cost: f64,
    /// Experiment id whose `hk_artifacts/` holds it, or "reference" for the sample submission.
    pub source: String,
    /// `components[task].sha256` of that run; checked when the artifact is unpacked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

/// Per-run options of an objective kernel (what `Comp` does not carry).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ObjectiveOpts {
    /// Tasks `build` is asked for (empty = all of the evaluator's TASKS).
    pub target_tasks: Vec<String>,
    /// Per-task fallback for tasks this run doesn't build (absent = reference cost/artifact).
    pub fallback: std::collections::BTreeMap<String, Fallback>,
    /// Verification salts (empty = the evaluator's DEFAULT_SALT). Cost = worst over salts.
    pub salts: Vec<String>,
    /// Overrides of the evaluator's REFERENCE_COSTS (e.g. measured at onboarding).
    pub reference_costs: std::collections::BTreeMap<String, f64>,
}

pub fn sha256_hex(s: &str) -> String {
    hex::encode(Sha256::digest(s.as_bytes()))
}

/// Hash of the kit plus the objective cell (the harness code an objective kernel runs).
pub fn objective_kit_sha() -> String {
    let mut h = Sha256::new();
    h.update(KIT_SRC.as_bytes());
    h.update(OBJECTIVE_CELL.as_bytes());
    hex::encode(h.finalize())
}

fn objective_config(comp: &Comp, evaluator_src: &str, exp: &str, mode: &str, opts: &ObjectiveOpts) -> Value {
    let budget = if mode == "smoke" { OBJECTIVE_SMOKE_BUDGET_S } else { TIME_BUDGET_S };
    let mut v = objective_config_inner(comp, evaluator_src, exp, mode, opts, budget);
    if let Some(o) = &comp.objective {
        // The one salt workers may know (never an audit salt).
        v["score_salt"] = json!(o.score_salt);
        v["tasks"] = json!(o.tasks);
    }
    v
}

fn objective_config_inner(comp: &Comp, evaluator_src: &str, exp: &str, mode: &str, opts: &ObjectiveOpts, budget: u64) -> Value {
    json!({
        "competition": comp.competition,
        "slug": comp.slug,
        "scorer": "exact_objective",
        "metric": comp.metric,
        "direction": comp.direction,
        "exp": exp,
        "mode": mode,
        "seed": comp.seed,
        "kit_sha": objective_kit_sha(),
        "evaluator_sha": sha256_hex(evaluator_src),
        "time_budget_s": budget,
        "target_tasks": opts.target_tasks,
        "fallback": opts.fallback,
        "salts": opts.salts,
        "reference_costs": opts.reference_costs,
    })
}

/// Config for local objective checks (`work/_sample/hk_config.json`): MODE "local", no salts.
/// `comp_dir` is the competition data mirror, relative to `_sample/` or absolute.
pub fn objective_local_config_json(comp: &Comp, evaluator_src: &str, opts: &ObjectiveOpts, comp_dir: &str) -> String {
    let mut v = objective_config(comp, evaluator_src, "local", "local", opts);
    let o = v.as_object_mut().expect("object");
    o.remove("salts");
    o.insert("comp_dir".into(), json!(comp_dir));
    v.to_string()
}

/// Objective kernel with default options: build every task, unbuilt tasks at the reference cost.
pub fn assemble_objective(comp: &Comp, evaluator_src: &str, exp: &str, mode: Mode, solution: &str) -> Result<String> {
    assemble_objective_with(comp, evaluator_src, exp, mode, solution, &ObjectiveOpts::default())
}

pub fn assemble_objective_with(
    comp: &Comp,
    evaluator_src: &str,
    exp: &str,
    mode: Mode,
    solution: &str,
    opts: &ObjectiveOpts,
) -> Result<String> {
    let mode_s = mode.as_str();
    let cfg = objective_config(comp, evaluator_src, exp, mode_s, opts).to_string();
    Ok(format!(
        r#"# === hk config ===
import json
HK_CONFIG = json.loads({cfg})
# === hk_kit (written to a private dir for the build process) ===
_HK_KIT_SRC = {kit}
# === hk evaluator {esha} ===
_HK_EVAL_SRC = {eval}
# === hk objective cell ===
_HK_OBJ_SRC = {cell}
_hk_oc = {{"__name__": "hk_objective_cell", "HK_CONFIG": HK_CONFIG}}
exec(compile(_HK_OBJ_SRC, "objective_cell.py", "exec"), _hk_oc)
_hk_main = _hk_oc.pop("main")
# === agent solution (run only by the build child process, never in this one) ===
_HK_SOLUTION_SRC = {sol}
# === hk objective cell: run ===
_hk_main(_HK_KIT_SRC, _HK_SOLUTION_SRC, _HK_EVAL_SRC)
"#,
        cfg = py_str(&cfg),
        kit = py_str(KIT_SRC),
        esha = sha256_hex(evaluator_src),
        eval = py_str(evaluator_src),
        cell = py_str(OBJECTIVE_CELL),
        sol = py_str(solution),
    ))
}

// ---------------------------------------------------------------- build / verify kernels

/// Config of a build kernel: what the child process and the build cell see. No salts besides
/// the score salt, no evaluator, no fallback.
pub fn build_config(comp: &Comp, exp: &str, task: &str) -> Result<Value> {
    let o = comp.objective.as_ref().context("not an exact_objective competition (no objective config)")?;
    Ok(json!({
        "competition": comp.competition,
        "slug": comp.slug,
        "scorer": "exact_objective",
        "metric": comp.metric,
        "direction": comp.direction,
        "exp": exp,
        "mode": "build",
        "seed": comp.seed,
        "kit_sha": build_kit_sha(),
        "time_budget_s": o.build_budget_s,
        "tasks": o.tasks,
        "target_tasks": [task],
        "score_salt": o.score_salt,
        "max_candidates": o.max_candidates,
        "layout": o.layout,
        "comp_markers": o.comp_markers,
    }))
}

/// Hash of the kit plus the build cell (the harness code a build kernel runs).
pub fn build_kit_sha() -> String {
    let mut h = Sha256::new();
    h.update(KIT_SRC.as_bytes());
    h.update(BUILD_CELL.as_bytes());
    hex::encode(h.finalize())
}

/// Build kernel: config, kit (for the child), build cell, agent solution (a string only the child
/// process runs), then the build cell's `main`.
pub fn assemble_build(comp: &Comp, exp: &str, task: &str, solution: &str) -> Result<String> {
    let cfg = build_config(comp, exp, task)?.to_string();
    Ok(format!(
        r#"# === hk config ===
import json
HK_CONFIG = json.loads({cfg})
# === hk_kit (written to a private dir for the build process) ===
_HK_KIT_SRC = {kit}
# === hk build cell ===
_HK_BUILD_SRC = {cell}
_hk_bc = {{"__name__": "hk_build_cell", "HK_CONFIG": HK_CONFIG}}
exec(compile(_HK_BUILD_SRC, "build_cell.py", "exec"), _hk_bc)
_hk_main = _hk_bc.pop("main")
# === agent solution (run only by the build child process, never in this one) ===
_HK_SOLUTION_SRC = {sol}
# === hk build cell: run ===
_hk_main(_HK_KIT_SRC, _HK_SOLUTION_SRC)
"#,
        cfg = py_str(&cfg),
        kit = py_str(KIT_SRC),
        cell = py_str(BUILD_CELL),
        sol = py_str(solution),
    ))
}

/// Verify kernel (harness code only): config (with the verify plan, audit salts included: the
/// kernel is private and its code never reaches a worker), the pinned evaluator and the tool.
pub fn assemble_verify(evaluator_src: &str, cfg: &Value) -> Result<String> {
    let cfg = cfg.to_string();
    Ok(format!(
        r#"# === hk verify config ===
import json
HK_CONFIG = json.loads({cfg})
# === hk evaluator {esha} ===
_HK_EVAL_SRC = {eval}
# === hk objective tool ===
_HK_TOOL_SRC = {tool}
_hk_t = {{"__name__": "hk_objective_tool", "HK_KERNEL": True}}
exec(compile(_HK_TOOL_SRC, "objective_tool.py", "exec"), _hk_t)
_hk_t["kernel_main"](HK_CONFIG, _HK_EVAL_SRC)
"#,
        cfg = py_str(&cfg),
        esha = sha256_hex(evaluator_src),
        eval = py_str(evaluator_src),
        tool = py_str(OBJECTIVE_TOOL),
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
            ..Comp::default()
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

    // ------------------------------------------------------------ exact_objective

    /// A pure-Python evaluator with the hk evaluator interface: task `t`'s artifact is `t.txt`
    /// holding its cost; reference costs are a = 10, b = 20.
    const FAKE_EVAL: &str = r#"
import math, os
TASKS = ("a", "b")
DIRECTION = "max"
REFERENCE_COSTS = {"a": 10.0, "b": 20.0}
EVAL_SECONDS = {"a": 1, "b": 1}
def find_comp_dir(root=None):
    for base in [root, os.environ.get("HK_COMP_DIR"), os.environ.get("HK_INPUT_DIR")]:
        if not base:
            continue
        for d, dirs, _ in os.walk(base):
            if "sample_submission" in dirs:
                return d
    raise FileNotFoundError("no competition data")
def task_artifacts(root, task):
    return [task + ".txt"] if os.path.exists(os.path.join(root, task + ".txt")) else []
def reference_artifacts(comp_dir, task):
    base = os.path.join(comp_dir, "sample_submission")
    return base, task_artifacts(base, task)
def evaluate(out_dir, tasks=None, *, mode="full", salts=None, fallback=None, reference_costs=None, comp_dir=None, workers=None):
    fallback = fallback or {}
    tasks = [t for t in TASKS if task_artifacts(out_dir, t)] if tasks is None else tasks
    res = {"components": {}, "errors": [], "valid": False, "score": None, "data_sha": "fake", "mode": mode}
    for t in TASKS:
        if t in tasks:
            c = float(open(os.path.join(out_dir, t + ".txt")).read())
            if not c > 0:
                res["errors"].append("%s failed verification: cost %s" % (t, c))
                continue
            comp = {"source": "built", "verified": True, "cost": c * (2 if mode == "smoke" else 1)}
        else:
            fb = fallback.get(t)
            comp = {"source": "fallback:" + fb["source"] if fb else "reference", "verified": False,
                    "cost": fb["cost"] if fb else REFERENCE_COSTS[t]}
        comp["ratio"] = REFERENCE_COSTS[t] / comp["cost"]
        res["components"][t] = comp
    if not res["errors"]:
        res["score"] = math.prod(c["ratio"] for c in res["components"].values()) ** 0.5
        res["valid"] = True
    return res
"#;

    fn obj_comp() -> Comp {
        let mut c = comp();
        c.slug = "fake-obj".into();
        c.competition = "fake-obj".into();
        c.scorer = ScorerType::ExactObjective;
        c.metric = "geomean_ratio".into();
        c
    }

    fn run_obj(t: &Path, script: &str) -> (HkResult, String) {
        let (input, work) = (t.join("input"), t.join("work"));
        let p = t.join("obj_kernel.py");
        std::fs::write(&p, script).unwrap();
        let log = run_py(&[p.to_str().unwrap()], t, &input, &work);
        let r = parse_result(&log).unwrap_or_else(|| panic!("no result: {log}"));
        (r, log)
    }

    fn zip_names(p: &Path) -> Vec<String> {
        let out = Command::new("python3")
            .args(["-c", "import sys, zipfile; print('\\n'.join(sorted(zipfile.ZipFile(sys.argv[1]).namelist())))"])
            .arg(p)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).lines().map(|s| s.to_string()).collect()
    }

    #[test]
    fn objective_parse_and_layout() {
        let log = "HK_RESULT {\"exp\":\"e1\",\"mode\":\"full\",\"ok\":true,\"error\":null,\"holdout_score\":1.5,\"pred_hash\":\"h\",\"n_holdout\":null,\"n_test\":null,\"runtime_s\":3.0,\"kit_sha\":\"k\",\"components\":{\"a\":{\"cost\":5.0,\"ratio\":2.0}},\"evaluator_sha\":\"e\",\"built_tasks\":[\"a\"]}\n";
        let r = parse_result(log).unwrap();
        assert_eq!(r.holdout_score, Some(1.5));
        assert_eq!(r.components.unwrap()["a"]["ratio"], 2.0);
        assert_eq!(r.built_tasks.unwrap(), vec!["a".to_string()]);
        // Old (holdout) lines without the new fields still parse.
        let old = "HK_RESULT {\"exp\":\"b\",\"mode\":\"smoke\",\"ok\":true,\"error\":null,\"holdout_score\":0.8,\"pred_hash\":\"h\",\"n_holdout\":3,\"n_test\":4,\"runtime_s\":2.0,\"kit_sha\":\"s\"}";
        assert!(parse_result(old).unwrap().components.is_none());

        let mut opts = ObjectiveOpts { target_tasks: vec!["a".into()], ..Default::default() };
        opts.fallback.insert("b".into(), Fallback { cost: 4.0, source: "e0001".into(), sha256: Some("s".into()) });
        let s = assemble_objective_with(&obj_comp(), FAKE_EVAL, "e0002", Mode::Full, "def build(o, t):\n    pass\n", &opts).unwrap();
        let order = ["# === hk config ===", "# === hk_kit", "# === hk evaluator", "# === hk objective cell ===", "# === agent solution", "_hk_main(_HK_KIT_SRC"];
        let pos: Vec<usize> = order.iter().map(|m| s.find(m).unwrap_or_else(|| panic!("missing {m}"))).collect();
        assert!(pos.windows(2).all(|w| w[0] < w[1]), "{pos:?}");
        assert!(s.contains(&sha256_hex(FAKE_EVAL)));
        // The agent source is only ever a string literal in the parent script.
        assert!(!s.contains("exec(compile(_HK_SOLUTION_SRC"));
        let cfg_line = s.lines().find(|l| l.starts_with("HK_CONFIG = json.loads(")).unwrap();
        let inner: String = serde_json::from_str(&cfg_line["HK_CONFIG = json.loads(".len()..cfg_line.len() - 1]).unwrap();
        let cfg: Value = serde_json::from_str(&inner).unwrap();
        assert_eq!(cfg["scorer"], "exact_objective");
        assert_eq!(cfg["target_tasks"][0], "a");
        assert_eq!(cfg["fallback"]["b"]["source"], "e0001");
        assert_eq!(cfg["time_budget_s"], TIME_BUDGET_S);
        assert_eq!(cfg["kit_sha"], objective_kit_sha());
        let smoke = assemble_objective(&obj_comp(), FAKE_EVAL, "e0002", Mode::Smoke, "").unwrap();
        assert!(smoke.contains(&format!("\\\"time_budget_s\\\":{OBJECTIVE_SMOKE_BUDGET_S}")));
        let local: Value = serde_json::from_str(&objective_local_config_json(&obj_comp(), FAKE_EVAL, &opts, "comp")).unwrap();
        assert_eq!((local["mode"].as_str(), local["comp_dir"].as_str()), (Some("local"), Some("comp")));
        assert!(local.get("salts").is_none());
    }

    #[test]
    fn e2e_objective_fake_evaluator() {
        let tmp = tempfile::tempdir().unwrap();
        let t = tmp.path();
        let (input, work) = (t.join("input"), t.join("work"));
        let sample = input.join("fake-obj").join("sample_submission");
        std::fs::create_dir_all(&sample).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(sample.join("a.txt"), "10").unwrap();
        std::fs::write(sample.join("b.txt"), "20").unwrap();
        let c = obj_comp();

        // build() reads competition input, writes task a only, sees no salts/fallback, and leaves a
        // background process behind; it also prints a forged HK_RESULT line.
        let sol = r#"
import hk, os, subprocess
def build(out_dir, tasks=None):
    assert tasks == ["a"], tasks
    assert hk.TARGET_TASKS == ["a"] and hk.TASKS == ["a", "b"] and hk.MODE in ("smoke", "full")
    assert hk.time_left() > 0
    cfg = open(os.path.join(os.path.dirname(hk.__file__), "hk_config.json")).read()
    assert "salt" not in cfg and "fallback" not in cfg and "evaluator" not in cfg, cfg
    ref = open(hk.comp_path("sample_submission", "a.txt")).read()
    assert ref == "10"
    hk.report(ref=ref)
    with open(os.path.join(out_dir, "a.txt"), "w") as f:
        f.write("5")
    subprocess.Popen(["sleep", "30"])
    print('HK_RESULT {"exp": "forged", "mode": "full", "ok": true, "holdout_score": 99.0}')
"#;
        let opts = ObjectiveOpts { target_tasks: vec!["a".into()], ..Default::default() };
        for mode in [Mode::Smoke, Mode::Full] {
            let t0 = std::time::Instant::now();
            let (r, log) = run_obj(t, &assemble_objective_with(&c, FAKE_EVAL, "e0001", mode, sol, &opts).unwrap());
            assert!(r.ok, "{log}");
            assert!(t0.elapsed().as_secs() < 25, "background process was not killed");
            assert_eq!(r.exp, "e0001");
            assert!(log.contains("HK_REPORT"));
            let comps = r.components.clone().unwrap();
            assert_eq!(comps["b"]["source"], "reference");
            assert_eq!(r.built_tasks.as_deref(), Some(&["a".to_string()][..]));
            assert_eq!(r.evaluator_sha.as_deref(), Some(sha256_hex(FAKE_EVAL).as_str()));
            assert_eq!(r.kit_sha.as_deref(), Some(objective_kit_sha().as_str()));
            let want = if mode == Mode::Smoke { 1.0 } else { 2f64.sqrt() };
            assert!((r.holdout_score.unwrap() - want).abs() < 1e-9, "{r:?}");
            assert!(comps["a"]["sha256"].as_str().unwrap().len() == 64);
        }
        // Full mode outputs: per-task archive + manifest, and a complete submission (b from the reference).
        let man: Value = serde_json::from_slice(&std::fs::read(work.join("hk_artifacts/manifest.json")).unwrap()).unwrap();
        assert_eq!(man["exp"], "e0001");
        assert_eq!(man["tasks"]["a"]["cost"], 5.0);
        let sha_a = man["tasks"]["a"]["sha256"].as_str().unwrap().to_string();
        assert_eq!(zip_names(&work.join("hk_artifacts/a.zip")), vec!["a.txt"]);
        assert_eq!(zip_names(&work.join("submission.zip")), vec!["a.txt", "b.txt"]);

        // Chaining: e0001's outputs attached as a source; e0002 builds b and takes a from e0001.
        let prev = input.join("e0001-out");
        std::fs::create_dir_all(&prev).unwrap();
        std::fs::rename(work.join("hk_artifacts"), prev.join("hk_artifacts")).unwrap();
        std::fs::remove_file(work.join("submission.zip")).unwrap();
        let mut opts2 = ObjectiveOpts { target_tasks: vec!["b".into()], ..Default::default() };
        opts2.fallback.insert("a".into(), Fallback { cost: 5.0, source: "e0001".into(), sha256: Some(sha_a.clone()) });
        let sol2 = "import os\ndef build(out_dir):\n    open(os.path.join(out_dir, 'b.txt'), 'w').write('4')\n";
        let (r, log) = run_obj(t, &assemble_objective_with(&c, FAKE_EVAL, "e0002", Mode::Full, sol2, &opts2).unwrap());
        assert!(r.ok, "{log}");
        assert!((r.holdout_score.unwrap() - (2.0f64 * 5.0).sqrt()).abs() < 1e-9, "{r:?}");
        let sub = r.submission.clone().unwrap();
        assert_eq!(sub["complete"], true, "{sub}");
        assert_eq!(sub["sources"]["a"], "fallback:e0001");
        assert_eq!(zip_names(&work.join("submission.zip")), vec!["a.txt", "b.txt"]);
        // A fallback whose sha doesn't match is not packaged (the score still uses its cost).
        opts2.fallback.get_mut("a").unwrap().sha256 = Some("0".repeat(64));
        let (r, _) = run_obj(t, &assemble_objective_with(&c, FAKE_EVAL, "e0003", Mode::Full, sol2, &opts2).unwrap());
        assert!(r.ok);
        assert_eq!(r.submission.unwrap()["complete"], false);

        // Failures: build raises, build writes nothing, verification fails, import error, symlink.
        let bad = [
            ("def build(out_dir, tasks=None):\n    raise ValueError('boom')\n", "boom"),
            ("def build(out_dir, tasks=None):\n    pass\n", "no artifacts"),
            ("import os\ndef build(out_dir, tasks=None):\n    open(os.path.join(out_dir, 'a.txt'), 'w').write('-1')\n", "failed verification"),
            ("import not_a_module\ndef build(out_dir):\n    pass\n", "not_a_module"),
            ("def fit(t, u):\n    pass\n", "no build"),
            ("import os, hk\ndef build(out_dir):\n    os.symlink(hk.comp_path('sample_submission', 'a.txt'), os.path.join(out_dir, 'a.txt'))\n", "regular file"),
        ];
        for (src, want) in bad {
            let (r, log) = run_obj(t, &assemble_objective(&c, FAKE_EVAL, "e0009", Mode::Smoke, src).unwrap());
            assert!(!r.ok, "{src}: {log}");
            assert!(r.holdout_score.is_none());
            assert!(r.error.as_deref().unwrap().contains(want), "{src}: {:?}", r.error);
            assert_eq!(log.matches("HK_RESULT ").count(), 1);
        }
    }

    #[test]
    fn local_objective_check_fake_evaluator() {
        let tmp = tempfile::tempdir().unwrap();
        let t = tmp.path();
        let sample = t.join("work/_sample");
        std::fs::create_dir_all(sample.join("comp/sample_submission")).unwrap();
        std::fs::write(sample.join("comp/sample_submission/a.txt"), "10").unwrap();
        std::fs::write(sample.join("hk.py"), KIT_SRC).unwrap();
        std::fs::write(sample.join("evaluator.py"), FAKE_EVAL).unwrap();
        std::fs::write(sample.join("run_local.py"), RUN_LOCAL_OBJECTIVE).unwrap();
        let opts = ObjectiveOpts { target_tasks: vec!["a".into()], ..Default::default() };
        std::fs::write(sample.join("hk_config.json"), objective_local_config_json(&obj_comp(), FAKE_EVAL, &opts, "comp")).unwrap();
        std::fs::create_dir_all(t.join("work/e0001")).unwrap();
        let sol = "import hk, os, shutil\ndef build(out_dir, tasks=None):\n    assert hk.MODE == 'local' and tasks == ['a']\n    open(os.path.join(out_dir, 'a.txt'), 'w').write('5')\n";
        std::fs::write(t.join("work/e0001/solution.py"), sol).unwrap();
        let w = t.join("work");
        let log = run_py(&["_sample/run_local.py", "e0001/solution.py"], &w, &w, &w);
        assert!(log.contains("LOCAL_CHECK ok") && log.contains("built ['a']"), "{log}");
        std::fs::write(t.join("work/e0001/solution.py"), "def build(out_dir):\n    pass\n").unwrap();
        let log = run_py(&["_sample/run_local.py", "e0001/solution.py"], &w, &w, &w);
        assert!(log.contains("LOCAL_CHECK FAILED"), "{log}");
    }

    /// Build kernels: agent code in a child, candidates staged, hashed and zipped; no evaluator;
    /// the child's config holds the score salt only; links and too many candidates are refused.
    #[test]
    fn build_kernel_stages_candidates_without_evaluator() {
        let tmp = tempfile::tempdir().unwrap();
        let t = tmp.path();
        let (input, work) = (t.join("input"), t.join("work"));
        std::fs::create_dir_all(input.join("comp-q/sample_submission")).unwrap();
        std::fs::create_dir_all(input.join("comp-q/verifiers")).unwrap();
        std::fs::write(input.join("comp-q/sample_submission/a.txt"), "100").unwrap();
        std::fs::create_dir_all(&work).unwrap();
        let mut c = obj_comp();
        c.objective = Some(crate::objective::tests::obj_cfg());
        let sol = r#"
import hk, os, json
def build(out_dir, tasks=None):
    assert tasks == ["a"] and hk.MODE == "build" and hk.time_left() > 0
    cfg = open(os.path.join(os.path.dirname(hk.__file__), "hk_config.json")).read()
    assert "audit" not in cfg and "fallback" not in cfg and "evaluator" not in cfg, cfg
    assert json.loads(cfg)["score_salt"].startswith("score-salt")
    assert open(hk.comp_path("sample_submission", "a.txt")).read() == "100"
    for k, v in (("c0", "60"), ("c1", "55"), ("c2", "60")):
        os.makedirs(os.path.join(out_dir, k))
        open(os.path.join(out_dir, k, "a.txt"), "w").write(v)
    open(os.path.join(out_dir, "c1", "b.txt"), "w").write("1")
    json.dump({"c0": 58.0, "c1": {"a": 54.0}}, open(os.path.join(out_dir, "proxy_costs.json"), "w"))
"#;
        let script = assemble_build(&c, "e0007", "a", sol).unwrap();
        assert!(!script.contains("_HK_EVAL_SRC") && !script.contains("def evaluate("), "no evaluator in a build kernel");
        let (r, log) = run_obj(t, &script);
        assert!(r.ok, "{log}");
        assert_eq!(r.mode, Mode::Build);
        let man: Value = serde_json::from_slice(&std::fs::read(work.join("hk_artifacts/manifest.json")).unwrap()).unwrap();
        assert_eq!(man["exp"], "e0007");
        let cands = man["candidates"].as_array().unwrap();
        // c2 duplicates c0 (same bytes): verified once. Other tasks than the target are ignored.
        assert_eq!(cands.len(), 2, "{man}");
        assert!(cands.iter().all(|x| x["task"] == "a"));
        assert_eq!(cands[0]["proxy_cost"], 58.0);
        assert_eq!(cands[1]["proxy_cost"], 54.0);
        for x in cands {
            let z = work.join("hk_artifacts").join(x["zip"].as_str().unwrap());
            assert_eq!(crate::store::sha256_hex(&std::fs::read(&z).unwrap()), x["zip_sha256"].as_str().unwrap());
            assert_eq!(zip_names(&z), vec!["a.txt"]);
        }
        assert!(!work.join("submission.zip").exists(), "no submission.zip from a build kernel");
        // Refusals: a symlinked artifact; more than max_candidates.
        let bad_link = "import os, hk
def build(out_dir, tasks=None):
    os.symlink(hk.comp_path('sample_submission', 'a.txt'), os.path.join(out_dir, 'a.txt'))
";
        let (r, _) = run_obj(t, &assemble_build(&c, "e0008", "a", bad_link).unwrap());
        assert!(!r.ok && r.error.as_deref().unwrap().contains("regular file"), "{r:?}");
        let too_many = "import os
def build(out_dir, tasks=None):
    for k in range(4):
        os.makedirs(os.path.join(out_dir, 'c%d' % k))
        open(os.path.join(out_dir, 'c%d' % k, 'a.txt'), 'w').write(str(k))
";
        let (r, _) = run_obj(t, &assemble_build(&c, "e0009", "a", too_many).unwrap());
        assert!(!r.ok && r.error.as_deref().unwrap().contains("at most 3"), "{r:?}");
    }

    /// The Quantum onboarding check: `build` copies the sample submission. Writes the smoke and
    /// full kernel scripts to $HK_WRITE_OBJ_KERNELS for a private Kaggle push (see
    /// docs/quantum-onboarding.md); $HK_DQI_REF overrides the dqi reference cost if it isn't pinned yet.
    #[test]
    #[ignore]
    fn write_quantum_sample_kernels() {
        let dir = std::env::var("HK_WRITE_OBJ_KERNELS").expect("set HK_WRITE_OBJ_KERNELS");
        let mut c = comp();
        c.slug = "gq".into();
        c.competition = "google-verifiable-quantum-circuit-compilation".into();
        c.scorer = ScorerType::ExactObjective;
        c.metric = "geomean_ratio".into();
        let mut opts = ObjectiveOpts::default();
        if let Ok(v) = std::env::var("HK_DQI_REF") {
            opts.reference_costs.insert("dqi".into(), v.parse().unwrap());
        }
        for (mode, name) in [(Mode::Smoke, "smoke"), (Mode::Full, "full")] {
            let s = assemble_objective_with(&c, QUANTUM_EVALUATOR, &format!("sample-{name}"), mode, QUANTUM_SAMPLE_SOLUTION, &opts).unwrap();
            std::fs::write(Path::new(&dir).join(format!("{name}.py")), s).unwrap();
        }
    }

    const QUANTUM_SAMPLE_SOLUTION: &str = r#"
import os, shutil, sys
import hk

def build(out_dir, tasks=None):
    src = hk.comp_path("sample_submission")
    for t in tasks or hk.TASKS:
        if t == "dfthcsos":
            shutil.copytree(os.path.join(src, "dfthcsos"), os.path.join(out_dir, "dfthcsos"))
        else:
            shutil.copyfile(os.path.join(src, t + ".kmb"), os.path.join(out_dir, t + ".kmb"))
    hk.report(python=sys.version.split()[0], cpus=os.cpu_count(), time_left=round(hk.time_left()), tasks=tasks)
"#;
}
