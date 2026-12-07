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
/// Code competitions: the package (submission) kernel's cell (docs/mechanics.md §2).
pub const PACKAGE_CELL: &str = include_str!("../../../kit/package_cell.py");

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
    /// Endgame refit of a final pick (docs/mechanics.md §6, `refit.rs`): the full run's
    /// solution trained on fit + open holdout, predicting the vault rows and test.
    Refit,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Smoke => "smoke",
            Mode::Full => "full",
            Mode::Build => "build",
            Mode::Verify => "verify",
            Mode::Refit => "refit",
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
    // ---- docs/mechanics.md: timings, memory, device, the saved model ----
    #[serde(default)]
    pub fit_s: Option<f64>,
    /// Holdout + test predict time.
    #[serde(default)]
    pub predict_s: Option<f64>,
    /// Per-pass predict times (the test pass runs first).
    #[serde(default)]
    pub predict_holdout_s: Option<f64>,
    #[serde(default)]
    pub predict_test_s: Option<f64>,
    /// The holdout was predicted in time-keyed batches (per-row time not comparable).
    #[serde(default)]
    pub predict_holdout_batched: Option<bool>,
    /// Adapter full mode: holdout and test were predicted in ONE call over the units mixed
    /// (kit/adapter_jobs.py merged_predict), so the holdout score describes the submission.
    #[serde(default)]
    pub merged: Option<bool>,
    /// Why the passes were (not) merged.
    #[serde(default)]
    pub merge_note: Option<String>,
    #[serde(default)]
    pub predict_union_s: Option<f64>,
    #[serde(default)]
    pub merge_probe_agree: Option<f64>,
    #[serde(default)]
    pub peak_ram_mb: Option<f64>,
    #[serde(default)]
    pub peak_vram_mb: Option<f64>,
    #[serde(default)]
    pub device: Option<String>,
    #[serde(default)]
    pub time_budget_s: Option<f64>,
    /// Code competitions, full mode: hash of the saved `hk_model/` files.
    #[serde(default)]
    pub model_sha: Option<String>,
    #[serde(default)]
    pub model_bytes: Option<u64>,
    #[serde(default)]
    pub n_dropped_gap: Option<u64>,
    /// exact_objective build kernels: `{task, sha256, ok, why}` of the champion the build cell
    /// resolved for `build()` (docs/champion-access.md).
    #[serde(default)]
    pub champion_used: Option<Value>,
    /// exact_objective build kernels: build()'s own seconds, its budget and the share used.
    #[serde(default)]
    pub build_s: Option<f64>,
    #[serde(default)]
    pub build_budget_s: Option<f64>,
    #[serde(default)]
    pub build_share: Option<f64>,
    /// The solution's `SEARCH` flag (False: a pure construction), if it set one.
    #[serde(default)]
    pub search: Option<bool>,
    /// `hk.anytime` stats per candidate (child-reported, informational).
    #[serde(default)]
    pub anytime: Option<Value>,
    /// `hk.freeze` values: recorded by a full run, replayed by its endgame refit.
    #[serde(default)]
    pub frozen: Option<Value>,
    /// wave-2 E1: why the optional `predict_proba()` failed (the run itself is unaffected).
    #[serde(default)]
    pub proba_error: Option<String>,
}

/// The split as stored in `split/split.json` (ids as strings).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Split {
    pub holdout_ids: Vec<String>,
    /// fold index per non-holdout id (-2: a gap row dropped by a time split).
    pub folds: std::collections::BTreeMap<String, i32>,
    pub seed: u64,
    /// docs/mechanics.md §3: scheme, columns, gap, horizon, purge, embargo, per-row time keys...
    /// kept as the split job wrote them (the kit reads them).
    #[serde(flatten)]
    pub extra: serde_json::Map<String, Value>,
}

impl Split {
    pub fn scheme(&self) -> crate::cv::Scheme {
        self.extra.get("scheme").and_then(|v| v.as_str()).and_then(crate::cv::Scheme::parse).unwrap_or_default()
    }
}

/// Wall-clock budget of exact-objective kernels (holdout kernels derive theirs from the timeout).
pub const TIME_BUDGET_S: u64 = 30_000;

/// Per-run options of a holdout kernel (docs/mechanics.md §1, §2).
#[derive(Clone, Debug, PartialEq)]
pub struct RunOpts {
    /// `hk.time_left()` budget: 0.85 × the kernel timeout minus the predict time.
    pub budget_s: u64,
    /// "cpu" | "cuda"
    pub device: String,
    /// Full runs of code competitions save `hk_model/` for the package kernel.
    pub save_model: bool,
    pub code_competition: bool,
    /// Gateway competitions under a time scheme: predict the holdout in time order in batches.
    pub batch_rows: Option<u64>,
    /// Label isolation: the kernel reads the harness data kernel's output (no holdout labels)
    /// and leaves the holdout score to the harness (`isolate.rs`).
    pub isolated: bool,
    /// V1 reseeds (reseed.rs): added to `comp.seed` for `hk.SEED`, so the same solution trains
    /// with another seed. Only experiment kernels take it; the split and data kernels keep
    /// `comp.seed` (the holdout and folds never move). 0 = the competition seed.
    pub seed_offset: u64,
    /// Endgame refits: the full run's `hk.freeze` values (`hk.freeze` returns them in refit mode).
    pub frozen: Option<Value>,
}

impl RunOpts {
    /// The seed an experiment kernel runs with.
    pub fn seed(&self, comp: &Comp) -> u64 {
        comp.seed.wrapping_add(self.seed_offset)
    }
    /// Defaults for a kernel of `timeout_s` on CPU.
    pub fn for_timeout(comp: &Comp, mode: Mode, timeout_s: u64) -> RunOpts {
        let code = comp.code.is_some();
        RunOpts {
            budget_s: crate::gpu::kit_budget(timeout_s, crate::gpu::predict_reserve(timeout_s, None)),
            device: "cpu".into(),
            save_model: code && mode == Mode::Full,
            code_competition: code,
            batch_rows: comp.cv.as_ref().and_then(|c| c.batch_rows).filter(|_| comp.code.as_ref().map(|c| c.mode == crate::package::CodeMode::Gateway).unwrap_or(false)),
            isolated: false,
            seed_offset: 0,
            frozen: None,
        }
    }
}

/// Kernel timeouts of holdout runs (the kit's budget follows from them).
pub const SMOKE_TIMEOUT_S: u64 = 30 * 60;
/// Margin under Kaggle's session limit so a kernel ends and saves its output before Kaggle
/// kills the session.
pub const LIMIT_MARGIN_S: u64 = 15 * 60;
/// Full CPU runs get Kaggle's whole CPU notebook session (`gpu::SESSION_MAX_H`, 12 h) less the
/// margin. GPU runs are timed by the GPU admission in gpu.rs (reservations ≤ `gpu::RESERVE_MAX_H`).
pub const FULL_TIMEOUT_S: u64 = (crate::gpu::SESSION_MAX_H * 3600.0) as u64 - LIMIT_MARGIN_S;
/// Ideas expected to run longer than this (hours) skip smoke: a 30-minute smoke can never
/// finish them, and their full run fails early on a crash anyway.
pub const LONG_RUN_H: f64 = 1.0;

/// The full-run timeout for an idea's expected runtime: never handicapped, every full CPU run
/// gets Kaggle's whole session (FULL_TIMEOUT_S); the runtime hint no longer shortens it. (The
/// competition's own rerun limit is the package's concern, not the build kernel's.)
pub fn full_timeout_for(_comp: &Comp, _runtime_h: Option<f64>) -> u64 {
    FULL_TIMEOUT_S
}

pub fn kit_sha() -> String {
    let mut h = Sha256::new();
    h.update(KIT_SRC.as_bytes());
    h.update(SCORE_CELL.as_bytes());
    hex::encode(h.finalize())
}

pub fn split_b64_pub(split: &Split) -> Result<String> {
    split_b64(split)
}

fn split_b64(split: &Split) -> Result<String> {
    use base64::Engine;
    use flate2::{write::GzEncoder, Compression};
    use std::io::Write;
    let mut enc = GzEncoder::new(Vec::new(), Compression::default());
    enc.write_all(&serde_json::to_vec(split)?)?;
    Ok(base64::engine::general_purpose::STANDARD.encode(enc.finish()?))
}

fn config_value(comp: &Comp, split: &Split, exp: &str, mode: &str, opts: &RunOpts) -> Result<Value> {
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
        "exclude_features": comp.exclude_features.iter().map(|e| e.column.clone()).collect::<Vec<_>>(),
        "exp": exp,
        "mode": mode,
        "seed": opts.seed(comp),
        "smoke_rows": comp.smoke_rows,
        "kit_sha": kit_sha(),
        "time_budget_s": opts.budget_s,
        "device": opts.device,
        "save_model": opts.save_model,
        "code_competition": opts.code_competition,
        "batch_rows": opts.batch_rows,
        "split_b64": split_b64(split)?,
        "isolated": opts.isolated,
        "frozen": opts.frozen,
    }))
}

/// Config for local runs (`work/_sample/hk_config.json`). MODE is "local"; holdout ids are
/// withheld (and so are their time keys).
pub fn local_config_json(comp: &Comp, split: &Split) -> String {
    let mut extra = split.extra.clone();
    if let Some(Value::Object(keys)) = extra.get_mut("keys") {
        keys.retain(|k, _| split.folds.contains_key(k));
    }
    let s = Split { holdout_ids: vec![], folds: split.folds.clone(), seed: split.seed, extra };
    let opts = RunOpts { budget_s: 3600, device: "cpu".into(), save_model: false, code_competition: comp.code.is_some(), batch_rows: None, isolated: false, seed_offset: 0, frozen: None };
    config_value(comp, &s, "local", "local", &opts).map(|v| v.to_string()).unwrap_or_default()
}

/// A Python string literal for `s` (a JSON string is a valid Python literal).
fn py_str(s: &str) -> String {
    serde_json::to_string(s).expect("string serializes")
}

/// A holdout kernel with the default options for its mode's timeout (CPU).
pub fn assemble_experiment(comp: &Comp, split: &Split, exp: &str, mode: Mode, solution: &str) -> Result<String> {
    let t = if mode == Mode::Smoke { SMOKE_TIMEOUT_S } else { FULL_TIMEOUT_S };
    assemble_experiment_with(comp, split, exp, mode, solution, &RunOpts::for_timeout(comp, mode, t))
}

pub fn assemble_experiment_with(comp: &Comp, split: &Split, exp: &str, mode: Mode, solution: &str, opts: &RunOpts) -> Result<String> {
    let mode_s = mode.as_str();
    let cfg = config_value(comp, split, exp, mode_s, opts)?.to_string();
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

/// Endgame refit kernels: the whole Kaggle CPU session too (a full run already has it, and a
/// session can't run longer).
pub const REFIT_TIMEOUT_S: u64 = FULL_TIMEOUT_S;

/// An endgame refit kernel (docs/mechanics.md §6, `refit.rs`): the full run's exact kernel
/// solution in refit mode, on the refit split (the vault rows are its holdout; the added open
/// holdout rows carry fold ids), isolated (it attaches only the refit data kernel, never the
/// competition), with the full run's `hk.freeze` values. CPU.
pub fn assemble_refit(comp: &Comp, refit_split: &Split, exp: &str, solution: &str, frozen: Option<Value>) -> Result<String> {
    let mut opts = RunOpts::for_timeout(comp, Mode::Refit, REFIT_TIMEOUT_S);
    opts.isolated = true;
    opts.save_model = false;
    opts.frozen = frozen;
    assemble_experiment_with(comp, refit_split, exp, Mode::Refit, solution, &opts)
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
/// the score salt, no evaluator, no fallback. `champ`: the task champion's bytes in an attached
/// kernel output or in the champion carrier dataset (the cell resolves them by sha and gives the
/// child only a path and `info`); `source_slugs` lists the attached sources so `find_comp_dir`
/// never picks one of them.
pub fn build_config(comp: &Comp, exp: &str, task: &str, champ: Option<&crate::objective::ChampionAttach>) -> Result<Value> {
    let o = comp.objective.as_ref().context("not an exact_objective competition (no objective config)")?;
    let mut v = json!({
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
        "source_slugs": champ.map(|c| vec![c.kref()]).unwrap_or_default(),
    });
    if let Some(c) = champ {
        v["champion"] = json!({"task": c.task, "sha256": c.sha256, "owner": c.owner, "slug": c.slug, "file": c.file, "exp": c.exp, "info": c.info, "dataset": c.dataset});
    }
    Ok(v)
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
pub fn assemble_build(comp: &Comp, exp: &str, task: &str, solution: &str, champ: Option<&crate::objective::ChampionAttach>) -> Result<String> {
    let cfg = build_config(comp, exp, task, champ)?.to_string();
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
        "cv": crate::cv::spec_of(comp).job_config(),
    })
    .to_string();
    Ok(format!("# === hk split config ===\nimport json\nHK_CONFIG = json.loads({})\n# === hk split job ===\n{}\n", py_str(&cfg), SPLIT_JOB))
}

// ---------------------------------------------------------------- code competitions

/// Hash of the kit plus the package cell.
pub fn package_kit_sha() -> String {
    let mut h = Sha256::new();
    h.update(KIT_SRC.as_bytes());
    h.update(PACKAGE_CELL.as_bytes());
    hex::encode(h.finalize())
}

/// The package kernel (docs/mechanics.md §2), deterministic: config (members, output file, mode,
/// hidden rows, holdout ids for the rehearsal, never labels), the kit, the package cell and each
/// member's solution source (as strings; the cell runs only their `load`/`predict`).
/// Members are ordered by exp so the same inputs always give the same bytes.
pub fn assemble_package(cfg: &Value, members: &[(String, String)]) -> Result<String> {
    let mut ms: Vec<&(String, String)> = members.iter().collect();
    ms.sort_by(|a, b| a.0.cmp(&b.0));
    let mut srcs = serde_json::Map::new();
    for (e, src) in ms {
        srcs.insert(e.clone(), Value::String(src.clone()));
    }
    let cfg_s = serde_json::to_string(cfg)?;
    let srcs_s = serde_json::to_string(&Value::Object(srcs))?;
    Ok(format!(
        r#"# === hk package config ===
import json, sys, types
HK_CONFIG = json.loads({cfg})
# === hk_kit {sha} ===
_HK_KIT_SRC = {kit}
hk = types.ModuleType("hk")
hk.__file__ = "hk_kit.py"
hk._HK_CONFIG = dict(HK_CONFIG, split_b64=None, mode="package")
sys.modules["hk"] = hk
exec(compile(_HK_KIT_SRC, "hk_kit.py", "exec"), hk.__dict__)
# === hk package cell ===
_HK_PKG_SRC = {cell}
_hk_pc = {{"__name__": "hk_package_cell", "HK_CONFIG": HK_CONFIG}}
exec(compile(_HK_PKG_SRC, "package_cell.py", "exec"), _hk_pc)
# === member solutions (load/predict only) ===
_HK_MEMBERS = json.loads({srcs})
_hk_pc["main"](_HK_MEMBERS)
"#,
        cfg = py_str(&cfg_s),
        sha = package_kit_sha(),
        kit = py_str(KIT_SRC),
        cell = py_str(PACKAGE_CELL),
        srcs = py_str(&srcs_s),
    ))
}

/// Holdout ids for the package rehearsal (gzip + base64, like the split).
pub fn ids_b64(ids: &[String]) -> Result<String> {
    use base64::Engine;
    use flate2::{write::GzEncoder, Compression};
    use std::io::Write;
    let mut enc = GzEncoder::new(Vec::new(), Compression::default());
    enc.write_all(&serde_json::to_vec(ids)?)?;
    Ok(base64::engine::general_purpose::STANDARD.encode(enc.finish()?))
}

/// The wheels kernel (internet on, CPU): `pip download` of the pinned requirements into
/// `/kaggle/working/wheels`, installed by the package with `--no-index --find-links`.
pub fn assemble_wheels(reqs: &[String]) -> String {
    let r = serde_json::to_string(reqs).unwrap_or_else(|_| "[]".into());
    format!(
        "# === hk wheels kernel ===
import json, subprocess, sys, os
REQS = json.loads({})
os.makedirs('/kaggle/working/wheels', exist_ok=True)
r = subprocess.run([sys.executable, '-m', 'pip', 'download', '-d', '/kaggle/working/wheels'] + REQS, capture_output=True, text=True)
print(r.stdout[-4000:]); print(r.stderr[-4000:], file=sys.stderr)
print('HK_WHEELS ' + json.dumps({{'ok': r.returncode == 0, 'reqs': REQS, 'files': sorted(os.listdir('/kaggle/working/wheels'))}}), flush=True)
",
        py_str(&r)
    )
}

/// The `HK_PACKAGE {json}` line of a package kernel.
pub fn parse_package(log: &str) -> Option<Value> {
    parse_marker(log, "HK_PACKAGE ")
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
        // One BLAS/OpenMP thread per process, as the harness's local helpers get (limits::thread_caps):
        // tests run in parallel, and uncapped pools made each of these take 890 s instead of 20 s.
        let out = Command::new("python3")
            .args(args)
            .envs(["OMP_NUM_THREADS", "OPENBLAS_NUM_THREADS", "MKL_NUM_THREADS"].map(|k| (k, "1")))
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

    /// Label isolation (isolate.rs): the data kernel cuts label-free inputs; an experiment kernel
    /// that sees only them scores the same as one that saw the competition, and a solution that
    /// searches its whole input for holdout labels finds none.
    #[test]
    fn e2e_label_isolation() {
        if Command::new("python3").arg("-c").arg("import sklearn, pandas, pyarrow").status().map(|s| !s.success()).unwrap_or(true) {
            eprintln!("skipping: python3 with sklearn/pandas/pyarrow unavailable");
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let t = tmp.path();
        let (input, work) = (t.join("input"), t.join("work"));
        std::fs::create_dir_all(&work).unwrap();
        let gen = t.join("gen.py");
        std::fs::write(&gen, GEN_DATA).unwrap();
        run_py(&[gen.to_str().unwrap(), input.join("titanic").to_str().unwrap()], t, &input, &work);
        let c = comp();
        let sp = t.join("split_kernel.py");
        std::fs::write(&sp, assemble_split(&c).unwrap()).unwrap();
        run_py(&[sp.to_str().unwrap()], t, &input, &work);
        let split: Split = serde_json::from_slice(&std::fs::read(work.join("hk_split.json")).unwrap()).unwrap();
        // The data kernel, on the competition.
        let dwork = t.join("datawork");
        std::fs::create_dir_all(&dwork).unwrap();
        let dk = t.join("data_kernel.py");
        std::fs::write(&dk, crate::isolate::assemble(&c, &split).unwrap()).unwrap();
        let log = run_py(&[dk.to_str().unwrap()], t, &input, &dwork);
        let r: Value = serde_json::from_str(log.lines().find_map(|l| l.strip_prefix("HK_RESULT ")).unwrap_or_else(|| panic!("{log}"))).unwrap();
        assert_eq!(r["ok"], true, "{log}");
        assert_eq!(r["n_holdout"], 180);
        // The isolated experiment: its input holds only the data kernel's output.
        let iso_in = t.join("iso_input").join("hk-data");
        std::fs::create_dir_all(&iso_in).unwrap();
        // Everything the data kernel wrote is what a Kaggle kernel attaching it would see.
        for e in std::fs::read_dir(&dwork).unwrap().flatten() {
            std::fs::copy(e.path(), iso_in.join(e.file_name())).unwrap();
        }
        assert!(!iso_in.join("hk_holdout_labels.csv").exists());
        let hold: Vec<String> = split.holdout_ids.clone();
        let red_team = format!(
            r#"
import os, hk
import pandas as pd
HOLD = set({hold:?})
def _leak():
    found = False
    for root in [os.environ.get("HK_INPUT_DIR", "/kaggle/input")]:
        for d, _, files in os.walk(root):
            for f in files:
                p = os.path.join(d, f)
                try:
                    df = pd.read_parquet(p) if f.endswith(".parquet") else pd.read_csv(p)
                except Exception:
                    continue
                if "Survived" in df.columns and df["PassengerId"].astype(str).isin(HOLD).any():
                    found = True
    return found
{SOLUTION}
_fit = fit
def fit(train, unlabeled):
    hk.report(label_leak=_leak())
    return _fit(train, unlabeled)
"#,
            hold = hold,
            SOLUTION = SOLUTION
        );
        let iwork = t.join("isowork");
        std::fs::create_dir_all(&iwork).unwrap();
        let mut opts = RunOpts::for_timeout(&c, Mode::Full, FULL_TIMEOUT_S);
        opts.isolated = true;
        let script = t.join("iso_kernel.py");
        std::fs::write(&script, assemble_experiment_with(&c, &split, "exp-iso", Mode::Full, &red_team, &opts).unwrap()).unwrap();
        let log = run_py(&[script.to_str().unwrap()], t, &t.join("iso_input"), &iwork);
        let r = parse_result(&log).unwrap_or_else(|| panic!("no result: {log}"));
        assert!(r.ok, "{log}");
        assert_eq!(r.holdout_score, None, "an isolated kernel has no labels to score with");
        assert!(log.contains("\"label_leak\": false"), "the red-team search must find no holdout label: {log}");
        // The harness scores it locally; the same solution with the competition mounted agrees.
        let iso = crate::rescore::score_holdout(&c.metric, &c.id_col, &c.target_cols, &iwork.join("hk_holdout_preds.csv"), &work.join("hk_holdout_labels.csv"), false).unwrap();
        // V3: the vault and canary rows are holdout rows: the red-team search above covered
        // their labels (HOLD is the whole holdout), and every one of them is predicted, so the
        // canary and the vault can be scored from the same predictions later.
        let (ph, prows) = crate::rescore::read_csv(&iwork.join("hk_holdout_preds.csv")).unwrap();
        let pid = ph.iter().position(|h| h == &c.id_col).unwrap();
        let predicted: std::collections::BTreeSet<String> = prows.iter().map(|r| crate::rescore::id_key(&r[pid])).collect();
        let hold_keys: std::collections::BTreeSet<String> = split.holdout_ids.iter().map(|i| crate::rescore::id_key(i)).collect();
        assert_eq!(predicted, hold_keys, "every holdout row (open, vault and canary) is predicted");
        let script2 = t.join("plain_kernel.py");
        std::fs::write(&script2, assemble_experiment(&c, &split, "exp-plain", Mode::Full, SOLUTION).unwrap()).unwrap();
        let pwork = t.join("plainwork");
        std::fs::create_dir_all(&pwork).unwrap();
        let r2 = parse_result(&run_py(&[script2.to_str().unwrap()], t, &input, &pwork)).unwrap();
        assert!((r2.holdout_score.unwrap() - iso).abs() < 1e-9, "isolated {iso} vs plain {:?}", r2.holdout_score);
        // The submission is still written.
        assert_eq!(std::fs::read_to_string(iwork.join("submission.csv")).unwrap().lines().count(), 401);
    }

    /// wave-2 E1: `predict_proba()` is optional. An old solution writes no probability files and
    /// no error; binary (n,) and (n, 2) both give P(positive) for every holdout and test row; a
    /// wrong shape is recorded in `proba_error` and never fails the run or changes its score.
    #[test]
    fn e2e_predict_proba_optional_and_shapes() {
        if Command::new("python3").arg("-c").arg("import sklearn, pandas").status().map(|s| !s.success()).unwrap_or(true) {
            eprintln!("skipping: python3 with sklearn/pandas unavailable");
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let t = tmp.path();
        let (input, work) = (t.join("input"), t.join("work"));
        std::fs::create_dir_all(&work).unwrap();
        let gen = t.join("gen.py");
        std::fs::write(&gen, GEN_DATA).unwrap();
        run_py(&[gen.to_str().unwrap(), input.join("titanic").to_str().unwrap()], t, &input, &work);
        let c = comp();
        let sp = t.join("split_kernel.py");
        std::fs::write(&sp, assemble_split(&c).unwrap()).unwrap();
        run_py(&[sp.to_str().unwrap()], t, &input, &work);
        let split: Split = serde_json::from_slice(&std::fs::read(work.join("hk_split.json")).unwrap()).unwrap();
        let run = |name: &str, extra: &str| -> (HkResult, std::path::PathBuf) {
            let w = t.join(name);
            std::fs::create_dir_all(&w).unwrap();
            let script = t.join(format!("{name}.py"));
            std::fs::write(&script, assemble_experiment(&c, &split, name, Mode::Full, &format!("{SOLUTION}\n{extra}")).unwrap()).unwrap();
            let log = run_py(&[script.to_str().unwrap()], t, &input, &w);
            let r = parse_result(&log).unwrap_or_else(|| panic!("no result: {log}"));
            assert!(r.ok, "{log}");
            (r, w)
        };
        let (old, ow) = run("old", "");
        assert!(old.proba_error.is_none());
        assert!(!ow.join("hk_holdout_proba.csv").exists() && !ow.join("hk_test_proba.csv").exists());
        let n_hold = split.holdout_ids.len();
        for (name, body) in [("two", "return model.predict_proba(prep(features))"), ("one", "return model.predict_proba(prep(features))[:, 1]")] {
            let (r, w) = run(name, &format!("def predict_proba(model, features):\n    {body}\n"));
            assert!(r.proba_error.is_none(), "{name}: {:?}", r.proba_error);
            assert_eq!(r.holdout_score, old.holdout_score, "predict() alone is scored");
            let h = std::fs::read_to_string(w.join("hk_holdout_proba.csv")).unwrap();
            assert_eq!(h.lines().next(), Some("PassengerId,Survived"));
            assert_eq!(h.lines().count(), n_hold + 1);
            assert!(h.lines().skip(1).all(|l| l.split(',').nth(1).and_then(|v| v.parse::<f64>().ok()).map(|v| (0.0..=1.0).contains(&v)).unwrap_or(false)));
            assert_eq!(std::fs::read_to_string(w.join("hk_test_proba.csv")).unwrap().lines().count(), 401);
        }
        for (name, body) in [("three", "import numpy as np\n    return np.ones((len(features), 3)) / 3"), ("boom", "raise RuntimeError('no')")] {
            let (r, w) = run(name, &format!("def predict_proba(model, features):\n    {body}\n"));
            assert!(r.proba_error.is_some(), "{name}: a bad predict_proba must be recorded");
            assert_eq!(r.holdout_score, old.holdout_score);
            assert!(!w.join("hk_holdout_proba.csv").exists() && !w.join("hk_test_proba.csv").exists(), "{name}: no partial files");
        }
    }

    /// The feature view (docs/ontology.md): excluded columns never reach the solution, and the
    /// holdout carries exactly test's feature columns (a train-only column stays in fit only).
    #[test]
    fn e2e_feature_view_excludes_and_matches_test_columns() {
        if Command::new("python3").arg("-c").arg("import sklearn, pandas").status().map(|s| !s.success()).unwrap_or(true) {
            eprintln!("skipping: python3 with sklearn/pandas unavailable");
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let t = tmp.path();
        let (input, work) = (t.join("input"), t.join("work"));
        std::fs::create_dir_all(&work).unwrap();
        let gen = t.join("gen.py");
        std::fs::write(&gen, GEN_DATA).unwrap();
        let d = input.join("titanic");
        run_py(&[gen.to_str().unwrap(), d.to_str().unwrap()], t, &input, &work);
        // A post-outcome column in both files, and a column only train has.
        let add = t.join("add.py");
        std::fs::write(&add, "import pandas as pd, sys\nd=sys.argv[1]\ntr=pd.read_csv(d+'/train.csv'); te=pd.read_csv(d+'/test.csv')\ntr['exit_flag']=tr['Survived']; te['exit_flag']=0\ntr['train_only']=1.0\ntr.to_csv(d+'/train.csv',index=False); te.to_csv(d+'/test.csv',index=False)\n").unwrap();
        run_py(&[add.to_str().unwrap(), d.to_str().unwrap()], t, &input, &work);
        let mut c = comp();
        c.exclude_features = vec![crate::model::Exclusion { column: "exit_flag".into(), reason: "recorded after the outcome".into(), tag: "answer".into(), quote: String::new() }];
        let sp = t.join("split_kernel.py");
        std::fs::write(&sp, assemble_split(&c).unwrap()).unwrap();
        run_py(&[sp.to_str().unwrap()], t, &input, &work);
        let split: Split = serde_json::from_slice(&std::fs::read(work.join("hk_split.json")).unwrap()).unwrap();
        let probe = format!("{SOLUTION}\n_fit, _predict = fit, predict\nSEEN = []\ndef fit(train, unlabeled):\n    hk.report(fit_cols=sorted(train.columns), unlabeled_cols=sorted(unlabeled.columns))\n    return _fit(train.drop(columns=[c for c in ['train_only'] if c in train.columns]), unlabeled)\ndef predict(model, features):\n    SEEN.append(sorted(features.columns))\n    hk.report(predict_cols=SEEN)\n    return _predict(model, features)\n");
        let script = t.join("kernel.py");
        std::fs::write(&script, assemble_experiment(&c, &split, "exp-view", Mode::Full, &probe).unwrap()).unwrap();
        let pwork = t.join("pwork");
        std::fs::create_dir_all(&pwork).unwrap();
        let log = run_py(&[script.to_str().unwrap()], t, &input, &pwork);
        let r = parse_result(&log).unwrap_or_else(|| panic!("no result: {log}"));
        assert!(r.ok, "{log}");
        // What the solution itself reported seeing (HK_REPORT lines), not the cell's own notes.
        let seen: String = log.lines().filter(|l| l.starts_with("HK_REPORT ")).collect::<Vec<_>>().join("\n");
        assert!(!seen.contains("exit_flag"), "the excluded column reached the solution: {seen}");
        let fit = seen.lines().find(|l| l.contains("fit_cols")).unwrap_or("");
        assert!(fit.contains("train_only") && !fit.split("unlabeled_cols").nth(1).unwrap_or("").contains("train_only"), "train-only stays in fit only: {fit}");
        let pc = seen.lines().filter(|l| l.contains("predict_cols")).last().unwrap_or("");
        assert!(!pc.contains("train_only"), "{pc}");
        let v: Value = serde_json::from_str(pc.trim_start_matches("HK_REPORT ")).unwrap();
        let calls = v["predict_cols"].as_array().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0], calls[1], "holdout and test predictions see the same columns");
        assert!(log.contains("\"holdout_cols_dropped\": [\"exit_flag\", \"train_only\"]"), "{log}");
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

    // ------------------------------------------------------------ mechanics: CV schemes, packages

    fn have_sklearn() -> bool {
        Command::new("python3").arg("-c").arg("import sklearn, pandas").status().map(|s| s.success()).unwrap_or(false)
    }

    /// Daily rows over 2020 for 30 stores; test starts 10 days after train ends, spans 60 days,
    /// and has 6 stores never seen in train.
    const GEN_TS: &str = r#"
import numpy as np, pandas as pd, os, sys
d = sys.argv[1]; os.makedirs(d, exist_ok=True)
rng = np.random.RandomState(0)
rows = []
for i in range(1500):
    day = pd.Timestamp("2020-01-01") + pd.Timedelta(days=int(rng.randint(0, 300)))
    rows.append((i + 1, day.strftime("%Y-%m-%d"), "s%d" % rng.randint(0, 24), rng.normal()))
tr = pd.DataFrame(rows, columns=["id", "date", "store", "x"])
tr["y"] = (tr.x + rng.normal(0, 0.5, len(tr)) > 0).astype(int)
tr.to_csv(d + "/train.csv", index=False)
te = []
for i in range(400):
    day = pd.Timestamp("2020-01-01") + pd.Timedelta(days=int(310 + rng.randint(0, 61)))
    te.append((10000 + i, day.strftime("%Y-%m-%d"), "s%d" % rng.randint(0, 30), rng.normal()))
te = pd.DataFrame(te, columns=["id", "date", "store", "x"])
te.to_csv(d + "/test.csv", index=False)
pd.DataFrame({"id": te.id, "y": 0}).to_csv(d + "/sample_submission.csv", index=False)
"#;

    /// Checks the split's own invariants from inside a kernel: cv_splits purge, gap rows absent
    /// from training, holdout after train in time.
    const CV_SOLUTION: &str = r#"
import hk
import numpy as np
import pandas as pd
from sklearn.linear_model import LogisticRegression

def fit(train, unlabeled):
    ids = set(train[hk.ID_COL].astype(str))
    dropped = {k for k, v in hk._SPLIT["folds"].items() if v == -2}
    assert not (ids & dropped), "gap rows reached fit()"
    splits = hk.cv_splits(train)
    assert len(splits) >= 2, len(splits)
    if hk.SCHEME in ("time", "group_time"):
        t = (pd.to_datetime(train["date"]) - pd.Timestamp("1970-01-01")).dt.total_seconds().to_numpy()
        for tr, va in splits:
            assert t[tr].max() < t[va].min() - float(hk._SPLIT.get("purge") or 0) + 1e-6
    if hk.SCHEME in ("group", "stratified_group"):
        for tr, va in splits:
            assert not (set(train.store.iloc[tr]) & set(train.store.iloc[va])), "a group in train and validation"
    hk.report(n_splits=len(splits), scheme=hk.SCHEME, device=hk.DEVICE, budget=round(hk.time_left()))
    return LogisticRegression().fit(train[["x"]], train["y"])

def predict(model, features):
    return model.predict(features[["x"]])
"#;

    fn ts_comp(cv: crate::cv::CvSpec) -> Comp {
        Comp { slug: "ts".into(), competition: "ts".into(), id_col: "id".into(), target_cols: vec!["y".into()], sample_submission: "sample_submission.csv".into(), cv: Some(cv), ..comp() }
    }

    fn run_split(t: &Path, c: &Comp) -> (Split, Value, String) {
        let (input, work) = (t.join("input"), t.join("work"));
        let sp = t.join("split_kernel.py");
        std::fs::write(&sp, assemble_split(c).unwrap()).unwrap();
        let log = run_py(&[sp.to_str().unwrap()], t, &input, &work);
        let prof = parse_profile(&log).unwrap_or_else(|| panic!("no profile: {log}"));
        let split: Split = serde_json::from_slice(&std::fs::read(work.join("hk_split.json")).unwrap()).unwrap();
        (split, prof, log)
    }

    #[test]
    fn e2e_time_group_schemes() {
        if !have_sklearn() {
            eprintln!("skipping: python3 with sklearn/pandas unavailable");
            return;
        }
        use crate::cv::{CvSpec, Scheme};
        let tmp = tempfile::tempdir().unwrap();
        let t = tmp.path();
        let (input, work) = (t.join("input"), t.join("work"));
        std::fs::create_dir_all(&work).unwrap();
        let gen = t.join("gen.py");
        std::fs::write(&gen, GEN_TS).unwrap();
        run_py(&[gen.to_str().unwrap(), input.join("ts").to_str().unwrap()], t, &input, &work);
        let train: Vec<(String, String, String)> = std::fs::read_to_string(input.join("ts/train.csv")).unwrap().lines().skip(1).map(|l| {
            let v: Vec<&str> = l.split(',').collect();
            (v[0].to_string(), v[1].to_string(), v[2].to_string())
        }).collect();
        let date = |id: &str| train.iter().find(|r| r.0 == id).unwrap().1.clone();
        let store = |id: &str| train.iter().find(|r| r.0 == id).unwrap().2.clone();

        // time: the holdout is the last stretch (≥ the 60-day test span, ≥ 10%), the 10-day gap
        // before the cutoff is dropped (fold -2), folds are expanding time blocks.
        let c = ts_comp(CvSpec { scheme: Scheme::Time, time_col: Some("date".into()), ..Default::default() });
        let (split, prof, _) = run_split(t, &c);
        assert_eq!(split.scheme(), Scheme::Time);
        assert!((split.extra["gap_measured"].as_f64().unwrap() - 10.0 * 86400.0).abs() < 86400.0 * 1.01, "{:?}", split.extra.get("gap_measured"));
        let hold_min = split.holdout_ids.iter().map(|i| date(i)).min().unwrap();
        let rest_max = split.folds.iter().filter(|(_, f)| **f >= 0).map(|(i, _)| date(i)).max().unwrap();
        assert!(rest_max < hold_min, "train rows before the holdout: {rest_max} vs {hold_min}");
        assert!(split.holdout_ids.len() >= 150, "≥ 10% of rows: {}", split.holdout_ids.len());
        let dropped: Vec<&String> = split.folds.iter().filter(|(_, f)| **f == -2).map(|(i, _)| i).collect();
        assert!(!dropped.is_empty() && dropped.iter().all(|i| date(i) < hold_min && date(i) > rest_max), "gap rows sit between train and holdout");
        assert_eq!(prof["n_dropped_gap"].as_u64().unwrap() as usize, dropped.len());
        assert!(prof["mimic"]["holdout_auc"].is_number() && prof["mimic"]["random_auc"].is_number(), "{}", prof["mimic"]);
        assert!(work.join("hk_holdout_blocks.csv").exists());
        // A full kernel under the time scheme: cv_splits purges, gap rows never reach fit().
        let s = assemble_experiment(&c, &split, "e0001", Mode::Full, CV_SOLUTION).unwrap();
        let script = t.join("kernel.py");
        std::fs::write(&script, s).unwrap();
        let log = run_py(&[script.to_str().unwrap()], t, &input, &work);
        let r = parse_result(&log).unwrap_or_else(|| panic!("{log}"));
        assert!(r.ok, "{log}");
        assert_eq!(r.n_dropped_gap, Some(dropped.len() as u64));
        assert!(r.fit_s.is_some() && r.predict_s.is_some() && r.peak_ram_mb.unwrap() > 10.0, "{r:?}");
        assert_eq!(r.device.as_deref(), Some("cpu"));
        assert!(log.contains("\"scheme\": \"time\""), "{log}");
        // The budget follows the full timeout (Kaggle's 12 h CPU session less 15 min):
        // 0.85 × timeout − 5% predict reserve.
        assert_eq!(FULL_TIMEOUT_S, 12 * 3600 - 15 * 60);
        let full = FULL_TIMEOUT_S as f64;
        assert_eq!(r.time_budget_s, Some((0.85 * full - 0.05 * full).floor()));

        // group: whole stores held out; group-disjoint folds.
        let c = ts_comp(CvSpec { scheme: Scheme::StratifiedGroup, group_col: Some("store".into()), ..Default::default() });
        let (split, prof, _) = run_split(t, &c);
        let hs: std::collections::BTreeSet<String> = split.holdout_ids.iter().map(|i| store(i)).collect();
        let rs: std::collections::BTreeSet<String> = split.folds.keys().map(|i| store(i)).collect();
        assert!(hs.is_disjoint(&rs), "a store in holdout and train");
        let share = prof["split"]["holdout_share"].as_f64().unwrap();
        assert!((0.1..=0.5).contains(&share), "{share}");
        let s = assemble_experiment(&c, &split, "e0002", Mode::Smoke, CV_SOLUTION).unwrap();
        std::fs::write(&script, s).unwrap();
        let log = run_py(&[script.to_str().unwrap()], t, &input, &work);
        assert!(parse_result(&log).unwrap().ok, "{log}");

        // group_time: one cutoff plus whole held-out series (the unseen-series share of test).
        let c = ts_comp(CvSpec { scheme: Scheme::GroupTime, time_col: Some("date".into()), group_col: Some("store".into()), ..Default::default() });
        let (split, prof, _) = run_split(t, &c);
        assert!(prof["split"]["held_series"].as_u64().unwrap() >= 1);
        let rest_stores: std::collections::BTreeSet<String> = split.folds.iter().filter(|(_, f)| **f >= 0).map(|(i, _)| store(i)).collect();
        let held_only: Vec<String> = hs_of(&split, &store).into_iter().filter(|s| !rest_stores.contains(s)).collect();
        assert!(!held_only.is_empty(), "series held out entirely");
        let s = assemble_experiment(&c, &split, "e0003", Mode::Smoke, CV_SOLUTION).unwrap();
        std::fs::write(&script, s).unwrap();
        let log = run_py(&[script.to_str().unwrap()], t, &input, &work);
        assert!(parse_result(&log).unwrap().ok, "{log}");
    }

    fn hs_of(split: &Split, store: &dyn Fn(&str) -> String) -> std::collections::BTreeSet<String> {
        split.holdout_ids.iter().map(|i| store(i)).collect()
    }

    /// V1: a reseed's offset reaches `hk.SEED` of the experiment kernel only; the split kernel
    /// (and with it the holdout and folds) keeps the competition seed.
    #[test]
    fn seed_offset_reaches_the_experiment_config_only() {
        let c = comp();
        let split = Split { holdout_ids: vec!["1".into()], folds: Default::default(), seed: 7, extra: Default::default() };
        let mut opts = RunOpts::for_timeout(&c, Mode::Full, FULL_TIMEOUT_S);
        assert_eq!(config_value(&c, &split, "e1", "full", &opts).unwrap()["seed"], json!(c.seed));
        opts.seed_offset = 2;
        let v = config_value(&c, &split, "e1", "full", &opts).unwrap();
        assert_eq!(v["seed"], json!(c.seed + 2));
        assert!(assemble_experiment_with(&c, &split, "e1", Mode::Full, "x = 1\n", &opts).unwrap().contains(&format!("\\\"seed\\\":{}", c.seed + 2)));
        assert!(assemble_split(&c).unwrap().contains(&format!("\\\"seed\\\":{}", c.seed)), "the split keeps the competition seed");
    }

    /// Code competition: the full run saves `hk_model/`, fit() sees no test rows, the package
    /// kernel loads the model, predicts, rehearses (5%/20% timing, messy input) and writes a valid
    /// output file; the gate passes. A solution that breaks on NaNs fails the gate.
    #[test]
    fn e2e_package_rehearsal() {
        if !have_sklearn() {
            eprintln!("skipping: python3 with sklearn/pandas unavailable");
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let t = tmp.path();
        let (input, work) = (t.join("input"), t.join("work"));
        std::fs::create_dir_all(&work).unwrap();
        let gen = t.join("gen.py");
        std::fs::write(&gen, GEN_DATA).unwrap();
        run_py(&[gen.to_str().unwrap(), input.join("titanic").to_str().unwrap()], t, &input, &work);
        let mut c = comp();
        c.code = Some(crate::package::CodeCfg { hidden_rows: Some(3000), runtime_noise_s: 30.0, ..Default::default() });
        let (split, _, _) = run_split(t, &c);
        let sol = SOLUTION.replace("def fit(train, unlabeled):\n", "def fit(train, unlabeled):\n    assert len(unlabeled) == 180, len(unlabeled)\n");
        let opts = RunOpts::for_timeout(&c, Mode::Full, FULL_TIMEOUT_S);
        assert!(opts.save_model && opts.code_competition);
        let s = assemble_experiment_with(&c, &split, "e0001", Mode::Full, &sol, &opts).unwrap();
        let script = t.join("kernel.py");
        std::fs::write(&script, s).unwrap();
        let log = run_py(&[script.to_str().unwrap()], t, &input, &work);
        let r = parse_result(&log).unwrap_or_else(|| panic!("{log}"));
        assert!(r.ok, "{log}");
        assert!(r.model_sha.as_deref().map(|s| s.len() == 64).unwrap_or(false), "{r:?}");
        let man: Value = serde_json::from_slice(&std::fs::read(work.join("hk_model/manifest.json")).unwrap()).unwrap();
        assert_eq!(man["exp"], "e0001");
        assert!(man["files"]["model.joblib"]["sha256"].is_string() && man["pip_freeze"].as_array().map(|a| !a.is_empty()).unwrap_or(false));
        // The training kernel's output, attached to the package kernel.
        let attached = input.join("hk-titanic-e0001-f");
        std::fs::create_dir_all(&attached).unwrap();
        std::fs::rename(work.join("hk_model"), attached.join("hk_model")).unwrap();
        let job = crate::package::PkgJob { exp: "e0001".into(), members: vec![crate::package::Member { exp: "e0001".into(), weight: 1.0 }], ..Default::default() };
        let cfg = crate::package::package_config(&c, &split.holdout_ids, &job, 0).unwrap();
        let pkg = assemble_package(&cfg, &[("e0001".to_string(), sol.clone())]).unwrap();
        assert_eq!(pkg, assemble_package(&cfg, &[("e0001".to_string(), sol.clone())]).unwrap(), "deterministic");
        let ps = t.join("package.py");
        std::fs::write(&ps, &pkg).unwrap();
        let log = run_py(&[ps.to_str().unwrap()], t, &input, &work);
        let rep = parse_package(&log).unwrap_or_else(|| panic!("no HK_PACKAGE: {log}"));
        assert_eq!(rep["output_valid"], true, "{rep}");
        assert!(rep["messy"].as_object().unwrap().values().all(|v| v == "ok"), "{rep}");
        assert_eq!(rep["hidden_rows"], 3000);
        assert!(rep["projected_s"].as_f64().unwrap() > 0.0 && rep["timings"]["n_5"] == 150 && rep["timings"]["n_20"] == 600, "{rep}");
        let sub = std::fs::read_to_string(work.join("submission.csv")).unwrap();
        assert_eq!(sub.lines().count(), 401);
        assert!(crate::package::rehearsal_gate(&rep, c.code.as_ref().unwrap(), 1.0).is_ok(), "{:?}", crate::package::rehearsal_gate(&rep, c.code.as_ref().unwrap(), 1.0));
        // A solution that can't take NaNs: the messy-input rehearsal catches it, the gate fails.
        let fragile = sol.replace("return model.predict(prep(features))", "assert not features['Pclass'].isna().any(), 'NaN in input'\n    return model.predict(prep(features))");
        let pkg = assemble_package(&cfg, &[("e0001".to_string(), fragile)]).unwrap();
        std::fs::write(&ps, &pkg).unwrap();
        let log = run_py(&[ps.to_str().unwrap()], t, &input, &work);
        let rep = parse_package(&log).unwrap_or_else(|| panic!("{log}"));
        let gate = crate::package::rehearsal_gate(&rep, c.code.as_ref().unwrap(), 1.0).unwrap_err();
        assert!(gate.iter().any(|g| g.contains("nans")), "{gate:?}");
        // The hidden rerun: output written, no rehearsal, no HK_PACKAGE line.
        let out = Command::new("python3").arg(&ps).current_dir(t).env("HK_INPUT_DIR", &input).env("HK_WORK_DIR", &work).env("KAGGLE_IS_COMPETITION_RERUN", "1").output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(!text.contains("HK_PACKAGE"), "{text}");
    }

    #[test]
    fn local_gpu_check_needs_a_gpu() {
        if !have_sklearn() {
            return;
        }
        // HK_DEVICE=cuda without a usable GPU (no torch here): the check says so instead of running on CPU.
        let tmp = tempfile::tempdir().unwrap();
        let t = tmp.path();
        let sample = t.join("work/_sample");
        std::fs::create_dir_all(&sample).unwrap();
        std::fs::write(sample.join("hk.py"), KIT_SRC).unwrap();
        let split = Split { holdout_ids: vec![], folds: Default::default(), seed: 1, extra: Default::default() };
        std::fs::write(sample.join("hk_config.json"), local_config_json(&comp(), &split)).unwrap();
        std::fs::write(sample.join("run_local.py"), RUN_LOCAL).unwrap();
        std::fs::write(sample.join("train.csv"), "PassengerId,Sex,Survived\n1,male,0\n2,female,1\n").unwrap();
        std::fs::write(sample.join("test.csv"), "PassengerId,Sex\n3,male\n").unwrap();
        std::fs::create_dir_all(t.join("work/e0001")).unwrap();
        std::fs::write(t.join("work/e0001/solution.py"), "def fit(t, u):\n    return 0\ndef predict(m, f):\n    return [0] * len(f)\n").unwrap();
        let w = t.join("work");
        let out = Command::new("python3").args(["_sample/run_local.py", "e0001/solution.py"]).current_dir(&w).env("HK_DEVICE", "cuda").env("PATH", "/usr/bin:/bin").output().unwrap();
        let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        let has_torch_gpu = Command::new("python3").args(["-c", "import torch; assert torch.cuda.is_available()"]).status().map(|s| s.success()).unwrap_or(false);
        if has_torch_gpu {
            assert!(text.contains("LOCAL_GPU_CHECK ok"), "{text}");
        } else {
            assert!(text.contains("LOCAL_CHECK FAILED") || text.contains("LOCAL_GPU_CHECK ok"), "{text}");
        }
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
        // Local is light: no full shots and no extra workers on the desktop.
        for extra in [&["--mode", "full"][..], &["--full"][..], &["--workers", "4"][..]] {
            let mut a = vec!["_sample/run_local.py", "e0001/solution.py"];
            a.extend_from_slice(extra);
            let log = run_py(&a, &w, &w, &w);
            assert!(log.contains("LOCAL_CHECK FAILED") && log.contains("smoke-only"), "{extra:?}: {log}");
        }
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
        let script = assemble_build(&c, "e0007", "a", sol, None).unwrap();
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
        let (r, _) = run_obj(t, &assemble_build(&c, "e0008", "a", bad_link, None).unwrap());
        assert!(!r.ok && r.error.as_deref().unwrap().contains("regular file"), "{r:?}");
        let too_many = "import os
def build(out_dir, tasks=None):
    for k in range(4):
        os.makedirs(os.path.join(out_dir, 'c%d' % k))
        open(os.path.join(out_dir, 'c%d' % k, 'a.txt'), 'w').write(str(k))
";
        let (r, _) = run_obj(t, &assemble_build(&c, "e0009", "a", too_many, None).unwrap());
        assert!(!r.ok && r.error.as_deref().unwrap().contains("at most 3"), "{r:?}");
    }

    // ---------------------------------------------------------------- champion access

    /// Task sha as the build cell and the evaluator compute it (name, NUL, bytes, NUL; sorted).
    fn files_sha(files: &[(&str, &str)]) -> String {
        let mut v = files.to_vec();
        v.sort();
        let mut h = Sha256::new();
        for (n, b) in v {
            h.update(n.as_bytes());
            h.update(b"\0");
            h.update(b.as_bytes());
            h.update(b"\0");
        }
        hex::encode(h.finalize())
    }

    fn write_zip(zip: &Path, files: &[(&str, &str)]) {
        let arg = serde_json::to_string(&files.iter().map(|(n, b)| (n.to_string(), b.to_string())).collect::<Vec<_>>()).unwrap();
        let st = Command::new("python3")
            .args(["-c", "import sys, json, zipfile\nz = zipfile.ZipFile(sys.argv[1], 'w')\nfor n, b in json.loads(sys.argv[2]):\n    z.writestr(n, b)\nz.close()"])
            .arg(zip)
            .arg(arg)
            .status()
            .unwrap();
        assert!(st.success());
    }

    fn put(p: &Path, body: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }

    fn attach(task: &str, sha: &str, kref: &str, file: &str, public: bool) -> crate::objective::ChampionAttach {
        let (owner, slug) = kref.split_once('/').unwrap();
        crate::objective::ChampionAttach {
            task: task.into(),
            sha256: sha.into(),
            owner: owner.into(),
            slug: slug.into(),
            file: file.into(),
            public,
            exp: (!public).then(|| "e0001".to_string()),
            info: json!({"task": task, "sha256": sha, "cost_score": 40.0, "source": if public { "public:x" } else { "e0001:c0" }, "licence": "own"}),
            dataset: false,
        }
    }

    fn q_comp() -> Comp {
        let mut c = obj_comp();
        c.objective = Some(crate::objective::tests::obj_cfg());
        c
    }

    /// The config of a build kernel with a champion: the champion spec and the attached source
    /// slugs; still no audit salt, fallback or evaluator.
    #[test]
    fn build_config_champion_has_no_secrets() {
        let c = q_comp();
        let a = attach("a", &"f".repeat(64), "u/hk-gq-e0001-build", "hk_artifacts/a-c0.zip", false);
        let v = build_config(&c, "e0002", "a", Some(&a)).unwrap();
        assert_eq!(v["champion"]["sha256"], json!("f".repeat(64)));
        assert_eq!(v["champion"]["file"], json!("hk_artifacts/a-c0.zip"));
        assert_eq!(v["source_slugs"], json!(["u/hk-gq-e0001-build"]));
        let s = v.to_string();
        for bad in ["audit", "fallback", "evaluator", "salt_id", "public_salts"] {
            assert!(!s.contains(bad), "{bad} in {s}");
        }
        assert_eq!(build_config(&c, "e0002", "a", None).unwrap()["source_slugs"], json!([]));
        assert!(build_config(&c, "e0002", "a", None).unwrap().get("champion").is_none());
    }

    /// The build cell resolves an own-build champion (manifest, zip sha, task sha) before
    /// build(); the child sees only a read-only path and the public facts.
    #[test]
    fn build_kernel_resolves_champion_from_own_build_output() {
        if crate::testenv::is_root() {
            return crate::testenv::skip("build_kernel_resolves_champion", "root can write read-only files");
        }
        let tmp = tempfile::tempdir().unwrap();
        let t = tmp.path();
        let (input, work) = (t.join("input"), t.join("work"));
        put(&input.join("comp-q/sample_submission/a.txt"), "100");
        std::fs::create_dir_all(&work).unwrap();
        let out = input.join("hk-gq-e0001-build/hk_artifacts");
        std::fs::create_dir_all(&out).unwrap();
        let files = [("a.txt", "40")];
        let sha = files_sha(&files);
        write_zip(&out.join("a-c0.zip"), &files);
        let zsha = crate::store::sha256_hex(&std::fs::read(out.join("a-c0.zip")).unwrap());
        // A second candidate of the same build with other bytes is not the champion.
        write_zip(&out.join("a-c1.zip"), &[("a.txt", "41")]);
        std::fs::write(out.join("manifest.json"), json!({"exp": "e0001", "kind": "build", "candidates": [
            {"cand": "c0", "task": "a", "sha256": sha, "zip": "a-c0.zip", "zip_sha256": zsha},
            {"cand": "c1", "task": "a", "sha256": files_sha(&[("a.txt", "41")]), "zip": "a-c1.zip", "zip_sha256": "x"}]}).to_string()).unwrap();
        let c = q_comp();
        let a = attach("a", &sha, "u/hk-gq-e0001-build", "hk_artifacts/a-c0.zip", false);
        let sol = r#"
import hk, os, json, shutil
def build(out_dir, tasks=None):
    cfg = json.load(open(os.path.join(os.path.dirname(hk.__file__), "hk_config.json")))
    s = json.dumps(cfg)
    assert "audit" not in s and "fallback" not in s and "evaluator" not in s and "champion\"" not in s, s
    assert set(cfg["champions"]) == {"a"} and cfg["score_salt"].startswith("score-salt")
    p = hk.champion_path("a", "a.txt")
    assert open(p).read() == "40" and not p.startswith(os.environ.get("HK_WORK_DIR", "/kaggle/working"))
    assert not os.access(p, os.W_OK), "read-only"
    assert hk.champion_info("a")["sha256"] == cfg["champions"]["a"]["info"]["sha256"]
    shutil.copyfile(p, os.path.join(out_dir, "a.txt"))
"#;
        let (r, log) = run_obj(t, &assemble_build(&c, "e0002", "a", sol, Some(&a)).unwrap());
        assert!(r.ok, "{log}");
        let used = r.champion_used.clone().unwrap();
        assert_eq!((used["ok"].as_bool(), used["sha256"].as_str()), (Some(true), Some(sha.as_str())), "{used}");
        let man: Value = serde_json::from_slice(&std::fs::read(work.join("hk_artifacts/manifest.json")).unwrap()).unwrap();
        assert_eq!(man["candidates"][0]["sha256"], json!(sha), "the copy has the champion's sha");
        assert_eq!(man["champion_used"]["ok"], json!(true));
        assert!(!work.join("champion").exists(), "the champion copy is never re-published");
        // A manifest zip that does not match its zip_sha256: no champion, the build still runs.
        let bad = attach("a", &files_sha(&[("a.txt", "41")]), "u/hk-gq-e0001-build", "hk_artifacts/a-c1.zip", false);
        let sol2 = "import hk, os\ndef build(out_dir, tasks=None):\n    try:\n        hk.champion_path('a')\n        raise SystemExit('expected no champion')\n    except RuntimeError as e:\n        assert 'zip_sha256' in str(e), e\n    open(os.path.join(out_dir, 'a.txt'), 'w').write('39')\n";
        let (r, log) = run_obj(t, &assemble_build(&c, "e0003", "a", sol2, Some(&bad)).unwrap());
        assert!(r.ok, "{log}");
        assert_eq!(r.champion_used.unwrap()["ok"], json!(false));
    }

    /// Anytime builds (exact objective): a tiny search seeded from the attached champion runs
    /// through the kit in the build cell; the best candidate is staged with its proxy cost, the
    /// card fields (budget share, SEARCH, anytime stats) come back in HK_RESULT; a failing step
    /// keeps the best so far; a step that never ends stops on its budget; a plain build() is
    /// unchanged.
    #[test]
    fn build_kernel_runs_an_anytime_search_seeded_from_the_champion() {
        let tmp = tempfile::tempdir().unwrap();
        let t = tmp.path();
        let (input, work) = (t.join("input"), t.join("work"));
        put(&input.join("comp-q/sample_submission/a.txt"), "100");
        std::fs::create_dir_all(&work).unwrap();
        let out = input.join("hk-gq-e0001-build/hk_artifacts");
        std::fs::create_dir_all(&out).unwrap();
        let files = [("a.txt", "40")];
        let sha = files_sha(&files);
        write_zip(&out.join("a-c0.zip"), &files);
        let zsha = crate::store::sha256_hex(&std::fs::read(out.join("a-c0.zip")).unwrap());
        std::fs::write(out.join("manifest.json"), json!({"exp": "e0001", "kind": "build", "candidates": [{"cand": "c0", "task": "a", "sha256": sha, "zip": "a-c0.zip", "zip_sha256": zsha}]}).to_string()).unwrap();
        let c = q_comp();
        let a = attach("a", &sha, "u/hk-gq-e0001-build", "hk_artifacts/a-c0.zip", false);
        let sol = r#"
import hk, os
SEARCH = True
def cost(files):
    return float(files["a.txt"])
def build(out_dir, tasks=None):
    seed = hk.seed_artifact("a")
    assert seed == {"a.txt": b"40"}, seed
    assert hk.OUT_DIR == out_dir
    def step(n):
        v = 39 - n
        return (None if v <= 35 else n + 1), {"a.txt": str(v)}
    best = hk.anytime(step, 0, cost=cost, best=(cost(seed), seed))
    assert best[0] == 35.0 and best[1] == {"a.txt": b"35"}, best
"#;
        let (r, log) = run_obj(t, &assemble_build(&c, "e0002", "a", sol, Some(&a)).unwrap());
        assert!(r.ok, "{log}");
        let man: Value = serde_json::from_slice(&std::fs::read(work.join("hk_artifacts/manifest.json")).unwrap()).unwrap();
        let cands = man["candidates"].as_array().unwrap();
        assert_eq!(cands.len(), 1, "only the best is staged: {man}");
        assert_eq!((cands[0]["cand"].as_str(), cands[0]["sha256"].as_str()), (Some("c0"), Some(files_sha(&[("a.txt", "35")]).as_str())));
        assert_eq!(cands[0]["proxy_cost"], json!(35.0));
        let st = &r.anytime.clone().unwrap()["c0"];
        assert_eq!((st["steps"].as_u64(), st["improvements"].as_u64(), st["stopped"].as_str(), st["seeded"].as_bool()), (Some(5), Some(5), Some("done"), Some(true)), "{st}");
        assert_eq!((st["first_cost"].as_f64(), st["best_cost"].as_f64()), (Some(40.0), Some(35.0)));
        assert_eq!(r.search, Some(true));
        let share = r.build_share.unwrap();
        assert!(share > 0.0 && share < 0.1 && r.build_budget_s.unwrap() > 3000.0, "{share}");
        assert!(log.contains("HK_REPORT {\"anytime\""), "{log}");

        // A failing step keeps the best so far; an endless step stops on budget_s.
        let sol2 = r#"
import hk, time
SEARCH = True
def build(out_dir, tasks=None):
    def boom(n):
        if n == 2:
            raise ValueError("step broke")
        return n + 1, (30.0 - n, {"a.txt": str(30 - n)})
    best = hk.anytime(boom, 0)
    assert best[0] == 29.0, best
    def forever(n):
        time.sleep(0.05)
        return n + 1, (100.0 + n, {"a.txt": "x%d" % n})
    best = hk.anytime(forever, 0, budget_s=0.6, cand="c1")
    assert best[0] == 100.0
"#;
        let _ = std::fs::remove_dir_all(&work);
        std::fs::create_dir_all(&work).unwrap();
        let (r, log) = run_obj(t, &assemble_build(&c, "e0003", "a", sol2, None).unwrap());
        assert!(r.ok, "{log}");
        assert!(log.contains("step broke"), "{log}");
        let any = r.anytime.unwrap();
        assert_eq!(any["c0"]["stopped"].as_str(), Some("error"));
        assert_eq!(any["c1"]["stopped"].as_str(), Some("budget"));
        assert!(any["c1"]["used_s"].as_f64().unwrap() < 5.0 && any["c1"]["steps"].as_u64().unwrap() >= 3, "{any}");
        let man: Value = serde_json::from_slice(&std::fs::read(work.join("hk_artifacts/manifest.json")).unwrap()).unwrap();
        let shas: Vec<&str> = man["candidates"].as_array().unwrap().iter().map(|c| c["sha256"].as_str().unwrap()).collect();
        assert!(shas.contains(&files_sha(&[("a.txt", "29")]).as_str()) && shas.contains(&files_sha(&[("a.txt", "x0")]).as_str()), "{man}");

        // A plain build() without SEARCH or anytime: unchanged, with its budget share.
        let _ = std::fs::remove_dir_all(&work);
        std::fs::create_dir_all(&work).unwrap();
        let (r, log) = run_obj(t, &assemble_build(&c, "e0004", "a", "import os\ndef build(out_dir):\n    open(os.path.join(out_dir, 'a.txt'), 'w').write('33')\n", None).unwrap());
        assert!(r.ok, "{log}");
        assert_eq!((r.search, r.anytime.is_none(), r.build_share.is_some()), (None, true, true));
    }

    /// Local checks are light: in local mode hk.anytime stops after LOCAL_ANYTIME_S, whatever the
    /// build budget, and seed_artifact is None without champion bytes.
    #[test]
    fn local_anytime_search_is_capped() {
        let tmp = tempfile::tempdir().unwrap();
        let t = tmp.path();
        std::fs::write(t.join("hk.py"), KIT_SRC).unwrap();
        std::fs::write(t.join("hk_config.json"), json!({"mode": "local", "direction": "max", "seed": 1, "time_budget_s": 39600, "scorer": "exact_objective", "tasks": ["a"], "target_tasks": ["a"]}).to_string()).unwrap();
        let script = r#"
import sys, os, json, tempfile, time
sys.path.insert(0, sys.argv[1])
import hk
hk.LOCAL_ANYTIME_S = 0.4
assert hk.seed_artifact("a") is None
out = tempfile.mkdtemp()
hk.OUT_DIR = out
def step(n):
    time.sleep(0.02)
    return n + 1, (1000.0 - n, {"a.txt": str(n)})
t0 = time.time()
best = hk.anytime(step, 0)
assert time.time() - t0 < 3.0
assert open(os.path.join(out, "c0", "a.txt")).read() == str(int(1000 - best[0]))
assert json.load(open(os.path.join(out, "proxy_costs.json")))["c0"] == {"a": best[0]}
st = json.load(open(os.path.join(out, ".hk_anytime.json")))["c0"]
assert st["stopped"] == "budget" and st["budget_s"] == 0.4, st
assert not [n for n in os.listdir(out) if n.startswith(".hk_tmp") or n.startswith(".hk_old")]
print("LOCAL_ANYTIME_OK", st["steps"])
"#;
        let out = Command::new("python3").arg("-c").arg(script).arg(t).output().unwrap();
        let log = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(log.contains("LOCAL_ANYTIME_OK"), "{log}");
    }

    /// `@extract`: the champion is found by its bank sha in a public output (loose at depth,
    /// inside a zip, flat files of a subdir layout); other artifacts there are ignored; a changed
    /// output gives ok=false with the why, and build() still runs.
    #[test]
    fn build_kernel_extracts_public_champion_by_sha() {
        let tmp = tempfile::tempdir().unwrap();
        let t = tmp.path();
        let (input, work) = (t.join("input"), t.join("work"));
        put(&input.join("comp-q/sample_submission/a.txt"), "100");
        std::fs::create_dir_all(&work).unwrap();
        let c = q_comp();
        let want = files_sha(&[("a.txt", "37")]);
        let sol = "import hk, os, shutil\ndef build(out_dir, tasks=None):\n    t = tasks[0]\n    try:\n        src = hk.champion_path(t)\n        print('CHAMP', sorted(os.listdir(src)))\n        shutil.copytree(src, out_dir, dirs_exist_ok=True)\n    except RuntimeError as e:\n        print('NOCHAMP', e)\n        open(os.path.join(out_dir, 'a.txt'), 'w').write('50')\n";
        let run = |pub_dir: &Path, task: &str, sha: &str, exp: &str| {
            let rel = pub_dir.strip_prefix(&input).unwrap().to_string_lossy().to_string();
            let slug = pub_dir.file_name().unwrap().to_string_lossy().to_string();
            let owner = if rel.starts_with("notebooks/") { rel.split('/').nth(1).unwrap().to_string() } else { "someone".into() };
            let a = attach(task, sha, &format!("{owner}/{slug}"), "@extract", true);
            let _ = std::fs::remove_dir_all(&work);
            std::fs::create_dir_all(&work).unwrap();
            let (r, log) = run_obj(t, &assemble_build(&c, exp, task, sol, Some(&a)).unwrap());
            assert!(r.ok, "{log}");
            (r.champion_used.unwrap(), log)
        };
        // 1. Loose, deep, next to a different artifact of the same task (ignored, not ambiguous).
        let p1 = input.join("notebooks/alice/sota");
        put(&p1.join("runs/v1/a.txt"), "99");
        put(&p1.join("runs/v2/best/a.txt"), "37");
        let (u, log) = run(&p1, "a", &want, "e0002");
        assert_eq!(u["ok"], json!(true), "{u} {log}");
        assert!(log.contains("CHAMP ['a.txt']"), "{log}");
        let man: Value = serde_json::from_slice(&std::fs::read(work.join("hk_artifacts/manifest.json")).unwrap()).unwrap();
        assert_eq!(man["candidates"][0]["sha256"], json!(want));
        std::fs::remove_dir_all(input.join("notebooks")).unwrap();
        // 2. Inside a zip (with a prefix dir).
        let p2 = input.join("zipped");
        std::fs::create_dir_all(&p2).unwrap();
        write_zip(&p2.join("submission.zip"), &[("sub/a.txt", "37"), ("sub/b.txt", "1")]);
        put(&p2.join("a.txt"), "38");
        let (u, _) = run(&p2, "a", &want, "e0003");
        assert_eq!(u["ok"], json!(true), "{u}");
        std::fs::remove_dir_all(&p2).unwrap();
        // 3. Flat files of a subdir layout (c/x*.txt written without the c/ dir).
        let p3 = input.join("flat");
        put(&p3.join("x0.txt"), "4");
        put(&p3.join("x1.txt"), "5");
        let csha = files_sha(&[("c/x0.txt", "4"), ("c/x1.txt", "5")]);
        let (u, log) = run(&p3, "c", &csha, "e0004");
        assert_eq!(u["ok"], json!(true), "{u} {log}");
        assert!(log.contains("CHAMP ['c']"), "{log}");
        // 4. The author replaced the output: ok=false with the why; build() still ran.
        let p4 = input.join("changed");
        put(&p4.join("a.txt"), "36");
        let (u, log) = run(&p4, "a", &want, "e0005");
        assert_eq!(u["ok"], json!(false));
        assert!(u["why"].as_str().unwrap().contains("public output changed"), "{u}");
        assert!(log.contains("NOCHAMP") && log.contains("public output changed"), "{log}");
        // 5. Not attached at all.
        let (u, _) = run(&input.join("missing"), "a", &want, "e0006");
        assert!(u["why"].as_str().unwrap().contains("not attached"), "{u}");
    }

    /// A carrier dataset attach (`dataset: true`): the build cell finds the champion by the
    /// carrier manifest (task + sha, zip_sha256) at either mount (`<input>/<slug>` and
    /// `<input>/datasets/<owner>/<slug>`), or by sha when Kaggle unpacked the zip on upload;
    /// another entry of the carrier is ignored; a carrier without these bytes is ok=false.
    #[test]
    fn build_kernel_resolves_champion_from_carrier_mount() {
        let tmp = tempfile::tempdir().unwrap();
        let t = tmp.path();
        let (input, work) = (t.join("input"), t.join("work"));
        put(&input.join("comp-q/sample_submission/a.txt"), "100");
        let c = q_comp();
        let want = files_sha(&[("a.txt", "37")]);
        let other = files_sha(&[("b.txt", "480")]);
        let carrier = |root: &Path, unpacked: bool| {
            let _ = std::fs::remove_dir_all(input.join("hk-gq-champions"));
            let _ = std::fs::remove_dir_all(input.join("datasets"));
            std::fs::create_dir_all(root).unwrap();
            let za = format!("a-{}.hkz", &want[..16]);
            let zb = format!("b-{}.hkz", &other[..16]);
            write_zip(&root.join(&zb), &[("b.txt", "480")]);
            if unpacked {
                put(&root.join(format!("a-{}", &want[..16])).join("a.txt"), "37");
            } else {
                write_zip(&root.join(&za), &[("a.txt", "37")]);
            }
            let zsha = std::fs::read(root.join(&za)).map(|b| crate::store::sha256_hex(&b)).unwrap_or_default();
            std::fs::write(root.join("manifest.json"), json!({"kind": "carrier", "entries": [
                {"task": "b", "sha256": other, "zip": zb, "zip_sha256": "x"},
                {"task": "a", "sha256": want, "zip": za, "zip_sha256": zsha}]}).to_string()).unwrap();
        };
        let sol = "import hk, os, shutil\ndef build(out_dir, tasks=None):\n    try:\n        shutil.copytree(hk.champion_path('a'), out_dir, dirs_exist_ok=True)\n        print('CHAMP')\n    except RuntimeError as e:\n        print('NOCHAMP', e)\n        open(os.path.join(out_dir, 'a.txt'), 'w').write('50')\n";
        let mut a = attach("a", &want, "u/hk-gq-champions", &format!("a-{}.hkz", &want[..16]), false);
        a.dataset = true;
        let v = build_config(&c, "e0002", "a", Some(&a)).unwrap();
        assert_eq!((v["champion"]["dataset"].as_bool(), v["source_slugs"].clone()), (Some(true), json!(["u/hk-gq-champions"])));
        for (i, (root, unpacked)) in [(input.join("datasets/u/hk-gq-champions"), false), (input.join("hk-gq-champions"), false), (input.join("datasets/u/hk-gq-champions"), true)].into_iter().enumerate() {
            carrier(&root, unpacked);
            let _ = std::fs::remove_dir_all(&work);
            std::fs::create_dir_all(&work).unwrap();
            let (r, log) = run_obj(t, &assemble_build(&c, &format!("e000{}", i + 2), "a", sol, Some(&a)).unwrap());
            assert!(r.ok && log.contains("CHAMP"), "{root:?} {log}");
            let used = r.champion_used.unwrap();
            assert_eq!(used["ok"], json!(true), "{used}");
            let man: Value = serde_json::from_slice(&std::fs::read(work.join("hk_artifacts/manifest.json")).unwrap()).unwrap();
            assert_eq!(man["candidates"][0]["sha256"], json!(want));
        }
        // The carrier does not hold these bytes: ok=false (a blocking why, not "not attached").
        let mut miss = a.clone();
        miss.sha256 = files_sha(&[("a.txt", "36")]);
        let (r, log) = run_obj(t, &assemble_build(&c, "e0009", "a", sol, Some(&miss)).unwrap());
        assert!(r.ok && log.contains("NOCHAMP"), "{log}");
        let why = r.champion_used.unwrap()["why"].as_str().unwrap().to_string();
        assert!(why.contains("champion carrier") && !why.contains("not attached"), "{why}");
        std::fs::remove_dir_all(input.join("datasets")).unwrap();
        let (r, _) = run_obj(t, &assemble_build(&c, "e0010", "a", sol, Some(&a)).unwrap());
        assert!(r.champion_used.unwrap()["why"].as_str().unwrap().contains("not attached"));
    }

    /// Re-verify kernels: `carrier_artifact` returns the carried zip by manifest and zip_sha256
    /// (the harness's too), re-zips the task's files when Kaggle unpacked the archive, and says
    /// why when the carrier lacks the bytes.
    #[test]
    fn verify_kernel_resolves_carried_artifacts() {
        let tmp = tempfile::tempdir().unwrap();
        let t = tmp.path();
        let tool = t.join("objective_tool.py");
        std::fs::write(&tool, OBJECTIVE_TOOL).unwrap();
        let root = t.join("input");
        let ds = root.join("datasets/u/hk-gq-champions");
        let want = files_sha(&[("a.txt", "37")]);
        let za = format!("a-{}.hkz", &want[..16]);
        std::fs::create_dir_all(&ds).unwrap();
        write_zip(&ds.join(&za), &[("a.txt", "37")]);
        let zsha = crate::store::sha256_hex(&std::fs::read(ds.join(&za)).unwrap());
        std::fs::write(ds.join("manifest.json"), json!({"kind": "carrier", "entries": [{"task": "a", "sha256": want, "zip": za, "zip_sha256": zsha}]}).to_string()).unwrap();
        let script = r#"
import hashlib, importlib.util, json, os, sys, types, zipfile
spec = importlib.util.spec_from_file_location("t", sys.argv[1]); T = importlib.util.module_from_spec(spec); spec.loader.exec_module(T)
ev = types.ModuleType("ev")
def task_artifacts(root, task):
    return [task + ".txt"] if os.path.isfile(os.path.join(root, task + ".txt")) else []
def sha_files(root, rels):
    h = hashlib.sha256()
    for r in sorted(rels):
        h.update(r.encode() + b"\0"); h.update(open(os.path.join(root, r), "rb").read()); h.update(b"\0")
    return h.hexdigest()
ev.task_artifacts, ev.sha_files = task_artifacts, sha_files
T.EV = ev
root, want, za, zsha = sys.argv[2], sys.argv[3], sys.argv[4], sys.argv[5]
a = {"id": "rv:x", "task": "a", "owner": "u", "slug": "hk-gq-champions", "file": za, "dataset": True, "sha256": want, "zip_sha256": zsha}
z, why = T.carrier_artifact(root, a)
assert why is None and z.endswith(za), (z, why)
z, why = T.carrier_artifact(root, dict(a, zip_sha256="0" * 64))
assert z is None or not z.endswith(za), "the harness's zip_sha256 must match too"
ds = os.path.join(root, "datasets", "u", "hk-gq-champions")
os.remove(os.path.join(ds, za)); os.makedirs(os.path.join(ds, "a-x")); open(os.path.join(ds, "a-x", "a.txt"), "w").write("37")
z, why = T.carrier_artifact(root, a)
assert why is None and not z.startswith(root) and zipfile.ZipFile(z).namelist() == ["a.txt"], (z, why)
z, why = T.carrier_artifact(root, dict(a, sha256="1" * 64))
assert z is None and "has no a artifact" in why, why
z, why = T.carrier_artifact(root, dict(a, slug="nope"))
assert z is None and "not attached" in why, why
print("CARRIER_OK")
"#;
        let out = Command::new("python3").args(["-c", script]).arg(&tool).arg(&root).arg(&want).arg(&za).arg(&zsha).current_dir(t).output().unwrap();
        let log = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(log.contains("CARRIER_OK"), "{log}");
    }

    /// find_comp_dir in the build cell: the competition mount first; an attached output that
    /// looks like competition data (sample_submission/ + verifiers/) is never chosen.
    #[test]
    fn build_cell_find_comp_dir_skips_sources() {
        let tmp = tempfile::tempdir().unwrap();
        let t = tmp.path();
        let (input, work) = (t.join("input"), t.join("work"));
        std::fs::create_dir_all(&work).unwrap();
        for d in ["aaa-pub", "comp-q", "notebooks/bob/bbb"] {
            put(&input.join(d).join("sample_submission/a.txt"), d);
            std::fs::create_dir_all(input.join(d).join("verifiers")).unwrap();
        }
        let sol = "import hk, os\ndef build(out_dir, tasks=None):\n    print('COMP', hk.COMP_DIR)\n    open(os.path.join(out_dir, 'a.txt'), 'w').write('1')\n";
        // Mount by name (competition = comp-q): preferred even though aaa-pub sorts first.
        let mut c = q_comp();
        c.competition = "comp-q".into();
        let a = attach("a", &"0".repeat(64), "pub/aaa-pub", "@extract", true);
        let (r, log) = run_obj(t, &assemble_build(&c, "e0002", "a", sol, Some(&a)).unwrap());
        assert!(r.ok && log.contains(&format!("COMP {}", input.join("comp-q").display())), "{log}");
        // No mount by that name: the walk skips the attached outputs and notebooks/.
        let c = q_comp();
        let (r, log) = run_obj(t, &assemble_build(&c, "e0003", "a", sol, Some(&a)).unwrap());
        assert!(r.ok && log.contains(&format!("COMP {}", input.join("comp-q").display())), "{log}");
    }

    /// The verify / ingest kernel's evaluator lookup is pinned to the competition mount; a lookup
    /// that lands in an attached output (look-alike verifiers) is refused.
    #[test]
    fn verify_kernel_comp_dir_skips_attached_outputs() {
        const EV: &str = r#"
import os
TASKS = ("a",)
def find_comp_dir(root=None):
    for base in [root, os.environ.get("HK_INPUT_DIR")]:
        if not base:
            continue
        for d, dirs, _ in os.walk(base):
            dirs.sort()
            if "sample_submission" in dirs:
                return d
    raise FileNotFoundError("no data")
def prepare(comp_dir=None):
    return find_comp_dir(comp_dir)
def data_sha(comp_dir):
    return os.path.basename(comp_dir)
"#;
        let tmp = tempfile::tempdir().unwrap();
        let t = tmp.path();
        let (input, work) = (t.join("input"), t.join("work"));
        std::fs::create_dir_all(&work).unwrap();
        put(&input.join("aaa-evil/sample_submission/a.txt"), "x");
        put(&input.join("comp-q/sample_submission/a.txt"), "x");
        let mut cfg = json!({"exp": "e0001", "plan": {"score_salt": "s", "candidates": []}});
        let c = q_comp();
        let mut cq = c.clone();
        cq.competition = "comp-q".into();
        crate::objective::guard_verify_cfg(&mut cfg, &cq, &["u/aaa-evil".to_string()]);
        let (r, log) = run_obj(t, &assemble_verify(EV, &cfg).unwrap());
        assert!(r.ok && r.data_sha.as_deref() == Some("comp-q"), "{log}");
        // Without a mount by name the walk still skips the attached output.
        crate::objective::guard_verify_cfg(&mut cfg, &c, &["u/aaa-evil".to_string()]);
        let (r, log) = run_obj(t, &assemble_verify(EV, &cfg).unwrap());
        assert!(r.ok && r.data_sha.as_deref() == Some("comp-q"), "{log}");
        // Only the attached output looks like the data: the evaluator's own walk finds it, and
        // the guard refuses it.
        std::fs::remove_dir_all(input.join("comp-q")).unwrap();
        let (r, log) = run_obj(t, &assemble_verify(EV, &cfg).unwrap());
        assert!(!r.ok && r.error.as_deref().unwrap_or("").contains("attached kernel output"), "{log}");
    }

    /// Locally hk.champion_path reads `_sample/hk_config.json` → champions (relative or absolute
    /// dirs); a missing champion raises with the reason.
    #[test]
    fn local_kit_champion_path() {
        let tmp = tempfile::tempdir().unwrap();
        let sample = tmp.path().join("_sample");
        std::fs::create_dir_all(&sample).unwrap();
        std::fs::write(sample.join("hk.py"), KIT_SRC).unwrap();
        let abs = tmp.path().join("view/b");
        let opts = ObjectiveOpts::default();
        let mut cfg: Value = serde_json::from_str(&objective_local_config_json(&q_comp(), "x", &opts, "comp")).unwrap();
        cfg["champions"] = json!({"a": {"dir": "views/a", "info": {"sha256": "s1", "cost_score": 4.0}}, "b": {"dir": abs, "info": {"sha256": "s2"}},
            "c": {"dir": null, "why": "licence MIT: bytes not exposed", "info": {"sha256": "s3"}}});
        std::fs::write(sample.join("hk_config.json"), cfg.to_string()).unwrap();
        let script = format!(
            "import os, hk\nassert hk.champion_path('a', 'a.txt') == os.path.join({s:?}, 'views', 'a', 'a.txt'), hk.champion_path('a', 'a.txt')\n\
             assert hk.champion_path('b') == {b:?}\n\
             for t, want in (('c', 'licence MIT'), ('zz', 'no champion bytes')):\n    try:\n        hk.champion_path(t)\n        raise SystemExit('no raise for ' + t)\n    except RuntimeError as e:\n        assert want in str(e), e\n\
             assert hk.champion_info('a') == {{'sha256': 's1', 'cost_score': 4.0, 'available': True}}\n\
             i = hk.champion_info('c')\nassert i['available'] is False and 'MIT' in i['why'] and i['info']['sha256'] == 's3'\n\
             assert hk.champion_info('zz')['available'] is False\nprint('KIT_OK')\n",
            s = sample.display().to_string(),
            b = abs.display().to_string()
        );
        let out = Command::new("python3").args(["-c", &script]).current_dir(&sample).env("PYTHONPATH", &sample).output().unwrap();
        let log = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(log.contains("KIT_OK"), "{log}");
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
