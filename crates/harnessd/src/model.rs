//! Shared data types. Every persisted file in a workspace has a type here.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Schema of state.json and comp.json written by this build (G37). A file with a newer schema
/// came from a newer build: this one refuses it instead of silently dropping fields.
pub const STATE_SCHEMA: u32 = 1;
pub const COMP_SCHEMA: u32 = 1;

pub fn now() -> DateTime<Utc> {
    Utc::now()
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Max,
    Min,
}

impl Direction {
    /// True if `a` is strictly better than `b`.
    pub fn better(self, a: f64, b: f64) -> bool {
        match self {
            Direction::Max => a > b,
            Direction::Min => a < b,
        }
    }
    /// Signed gain of `a` over `b` (positive = better).
    pub fn gain(self, a: f64, b: f64) -> f64 {
        match self {
            Direction::Max => a - b,
            Direction::Min => b - a,
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Task {
    Binary,
    Multiclass,
    Regression,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ScorerType {
    Holdout,
    LbOnly,
    Simulator,
    ExactObjective,
    /// Any other competition type: the competition-specific code is a pinned adapter
    /// (docs/adaptive-validation.md, `adapter.rs`).
    Adapter,
}

/// The approved adapter of an `Adapter` competition (pinned by sha256).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct AdapterCfg {
    pub sha: String,
    pub approved_at: Option<DateTime<Utc>>,
    pub gate: Option<String>,
    /// "max" or "min", from the adapter.
    pub direction: String,
    pub has_labels: bool,
    pub decomposable: bool,
}

/// A role's settings in force (`roles::resolve`).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct RoleCfg {
    pub model: String,
    pub effort: String,
    pub max_turns: u32,
}

/// One scope's override of a role (a competition's `roles`, or `<hk_home>/roles.json`): unset
/// fields follow the next scope (docs/app-visual.md §4.3).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct RoleOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_turns: Option<u32>,
}

impl RoleOverride {
    pub fn is_empty(&self) -> bool {
        self == &RoleOverride::default()
    }
}

/// A competition's role overrides, by role name. comp.json files from before 0.1.18 hold
/// `{"experimenter": {"model", "effort", "max_turns"}, ...}`: the same shape, so they load as
/// full overrides and run exactly as before. Read it only through `roles::resolve`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(transparent)]
pub struct Roles(pub std::collections::BTreeMap<String, RoleOverride>);

/// A column kept from the solution, and why (docs/ontology.md).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Exclusion {
    pub column: String,
    pub reason: String,
    /// "fact" (a rule quote verified against the competition pages) or "answer" (the user's).
    pub tag: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub quote: String,
}

/// Machine-readable objective contract. `mission.md` is its human-readable twin.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Comp {
    /// comp.json schema (G37).
    #[serde(default)]
    pub schema: u32,
    pub slug: String,
    /// Kaggle competition ref, e.g. "titanic".
    pub competition: String,
    /// Metric name understood by hk_kit (accuracy, auc, logloss, rmse, mae, f1, rmsle, mcrmse...).
    pub metric: String,
    pub direction: Direction,
    pub scorer: ScorerType,
    pub task: Task,
    pub id_col: String,
    /// One or more target columns (comma-separated on the CLI).
    pub target_cols: Vec<String>,
    pub train_file: String,
    pub test_file: String,
    pub sample_submission: String,
    pub holdout_frac: f64,
    pub n_folds: u32,
    pub seed: u64,
    /// Rows used by smoke runs (subsample of train).
    pub smoke_rows: u32,
    pub daily_submission_cap: u32,
    pub target: String,
    pub deadline: Option<String>,
    pub out_of_scope: Vec<String>,
    #[serde(default)]
    pub roles: Roles,
    /// Set when the `mission` gate is approved.
    #[serde(default)]
    pub approved: bool,
    // ---- S3: loop reliability and Kaggle mechanics ----
    /// What the harness may do on its own (LB probes).
    #[serde(default)]
    pub autonomy: Autonomy,
    /// Last day to accept the rules / join (RFC3339 or YYYY-MM-DD, UTC).
    #[serde(default)]
    pub entry_deadline: Option<String>,
    /// Team merger deadline.
    #[serde(default)]
    pub merger_deadline: Option<String>,
    /// Competition end (final submission deadline). Falls back to `deadline`.
    #[serde(default)]
    pub final_deadline: Option<String>,
    /// Workspace size cap in GB; banked predictions of the weakest candidates go first.
    #[serde(default = "default_cap_gb")]
    pub workspace_cap_gb: f64,
    /// External sources kernels may attach. The competition itself is always allowed.
    #[serde(default)]
    pub allowed_sources: Vec<AllowedSource>,
    /// None = derived from the scorer (see `provenance::ideas_only`).
    #[serde(default)]
    pub public_code_policy: Option<PublicCodePolicy>,
    /// exact_objective competitions: the pinned evaluator, tasks and verification settings.
    #[serde(default)]
    pub objective: Option<ObjectiveCfg>,
    /// Adapter competitions: the approved, pinned adapter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter: Option<AdapterCfg>,
    // ---- docs/mechanics.md (GPU runs, code competitions, time/group CV, lanes) ----
    /// The CV scheme, confirmed at kickoff; changed only through a `cv_change` gate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cv: Option<crate::cv::CvSpec>,
    /// Columns the solution never sees (docs/ontology.md): each from a verified rule quote or
    /// the user's answer, confirmed at kickoff. Enforced by the score, local and package cells,
    /// which drop them before the solution's code runs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude_features: Vec<Exclusion>,
    /// Kaggle GPU hours a week this competition may use (0 = CPU only).
    #[serde(default)]
    pub gpu_hours_week: f64,
    /// Code competitions: the Code Requirements contract.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<crate::package::CodeCfg>,
    /// Experiment lanes (at most 1 of them on GPU).
    #[serde(default = "default_lanes")]
    pub lanes: u32,
    /// The numeric target (display-only in the app for now; `target` is the words).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_score: Option<f64>,
    // wave2-A
    /// V2: the share of the test set the public LB scores (0..1), quoted from the pages at
    /// kickoff ("approximately 20% of the test data") or set with `hk comp set`. None: the LB
    /// trust model is off (lbtrust.rs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_share: Option<f64>,
}

fn default_lanes() -> u32 {
    2
}

/// Pinned at onboarding (`hk comp new --scorer exact_objective --evaluator <name>`).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ObjectiveCfg {
    /// Evaluator name (kit/evaluators/<name>.py), copied to `<ws>/evaluator/evaluator.py`.
    pub evaluator: String,
    pub evaluator_sha: String,
    /// SHA-256 of the competition's verifier sources and simulator (the evaluator's `data_sha`).
    #[serde(default)]
    pub data_sha: Option<String>,
    /// Hash of the competition file listing (names, sizes, dates): a cheap drift tripwire.
    #[serde(default)]
    pub files_fingerprint: Option<String>,
    pub tasks: Vec<String>,
    /// Reference (sample submission) cost per task under `score_salt` at full shots.
    pub reference_costs: std::collections::BTreeMap<String, f64>,
    /// The one salt workers may know; every score and ratio is under it.
    pub score_salt: String,
    /// Task files in the submission layout (globs relative to the submission root).
    #[serde(default)]
    pub layout: std::collections::BTreeMap<String, Vec<String>>,
    /// Names the competition data root holds (how kernels find it).
    #[serde(default)]
    pub comp_markers: Vec<String>,
    /// Docker image of the official metric kernel (digest form); every objective kernel pins it.
    #[serde(default)]
    pub docker_image: Option<String>,
    /// Legacy (local is light): every task is verified in a Kaggle CPU kernel. Old workspaces
    /// listing tasks here are migrated to `[]` at serve start (`objective::migrate_local_is_light`).
    #[serde(default)]
    pub desktop_tasks: Vec<String>,
    /// Verify, ingest and re-verify kernels at once (Kaggle CPU sessions; the session governor
    /// still bounds the total with the build lanes).
    #[serde(default = "two")]
    pub verify_lanes: u32,
    /// Concurrent build kernels (one more Kaggle session is reserved for verification).
    #[serde(default = "two")]
    pub build_lanes: u32,
    #[serde(default = "three")]
    pub max_candidates: u32,
    /// Hidden audit salts per improving candidate (drawn fresh each time, >= 8).
    #[serde(default = "eight")]
    pub audit_salts: u32,
    /// Worst-salt cost must beat the champion by more than this, relative. Scores are exact and
    /// deterministic, so any real gain is LB progress: the default only absorbs float rounding,
    /// and the salt-spread rule (`accept_task`) guards salt-dependent tasks.
    #[serde(default = "min_rel_default")]
    pub min_rel_gain: f64,
    /// Shard kernels per audit (the audit salts split across them; 0 = audit inside the verify
    /// kernel, as before). docs/speed-2.md.
    #[serde(default = "audit_shards_default")]
    pub audit_shards: u32,
    /// Full verification only if the smoke cost is below this times the champion's smoke cost.
    #[serde(default = "smoke_gate_default")]
    pub smoke_gate: f64,
    /// Build kernel timeout and `hk.time_left()` budget, seconds (Kaggle's session cap is 12 h).
    #[serde(default = "build_budget_default")]
    pub build_budget_s: u64,
    /// Legacy: verification never runs on the desktop any more (kept so old files load).
    #[serde(default)]
    pub desktop_workers: Option<u32>,
    /// Largest artifact zip the desktop may download (MB). Larger ones stay on Kaggle. The
    /// download gate also applies `limits.json` → `local.artifact_mb` (the lower one wins).
    #[serde(default = "desktop_cap_default")]
    pub desktop_artifact_cap_mb: u64,
    /// Best known cost per task beyond our bank (public tables, the frontier, rough lower
    /// bounds), for the strategist's headroom figure. Set by the user.
    #[serde(default)]
    pub targets: std::collections::BTreeMap<String, f64>,
}

fn two() -> u32 {
    2
}
fn three() -> u32 {
    3
}
fn eight() -> u32 {
    8
}
fn audit_shards_default() -> u32 {
    2
}
fn min_rel_default() -> f64 {
    1e-9
}
fn smoke_gate_default() -> f64 {
    1.02
}
fn build_budget_default() -> u64 {
    11 * 3600
}
fn desktop_cap_default() -> u64 {
    100
}

fn default_cap_gb() -> f64 {
    2.0
}

impl Default for Comp {
    fn default() -> Self {
        Comp {
            schema: COMP_SCHEMA,
            slug: String::new(),
            competition: String::new(),
            metric: String::new(),
            direction: Direction::Max,
            scorer: ScorerType::Holdout,
            task: Task::Binary,
            id_col: String::new(),
            target_cols: vec![],
            train_file: "train.csv".into(),
            test_file: "test.csv".into(),
            sample_submission: "sample_submission.csv".into(),
            holdout_frac: 0.2,
            n_folds: 5,
            seed: 42,
            smoke_rows: 2000,
            daily_submission_cap: 5,
            target: String::new(),
            deadline: None,
            out_of_scope: vec![],
            roles: Roles::default(),
            approved: false,
            autonomy: Autonomy::default(),
            entry_deadline: None,
            merger_deadline: None,
            final_deadline: None,
            workspace_cap_gb: default_cap_gb(),
            allowed_sources: vec![],
            public_code_policy: None,
            objective: None,
            adapter: None,
            cv: None,
            exclude_features: vec![],
            gpu_hours_week: 0.0,
            code: None,
            lanes: default_lanes(),
            target_score: None,
            public_share: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PublicCodePolicy {
    /// Public notebooks are a source of ideas, never a codebase (holdout / LB-only scorers).
    IdeasOnly,
    /// Deterministic scorers: public solutions may be ingested and ensembled.
    EnsembleAllowed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Autonomy {
    /// Submit audited new champions automatically within (daily cap - reserve).
    #[serde(default = "yes")]
    pub auto_lb_probe: bool,
    /// Daily submissions the harness never uses on its own.
    #[serde(default = "one")]
    pub submission_reserve: u32,
    /// At most this many automatic LB probes a day (on top of cap - reserve). None = no extra limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_probes_per_day: Option<u32>,
    /// From this UTC hour until Kaggle's daily reset (00:00 UTC) the reserve opens to automatic
    /// probes, so held-back slots are not wasted at the reset. None = the reserve stays the
    /// user's all day.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reserve_opens_utc_hour: Option<u32>,
}

fn yes() -> bool {
    true
}
fn one() -> u32 {
    1
}

impl Default for Autonomy {
    fn default() -> Self {
        Autonomy { auto_lb_probe: true, submission_reserve: 1, max_probes_per_day: None, reserve_opens_utc_hour: None }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    Dataset,
    Model,
    Competition,
    Kernel,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AllowedSource {
    #[serde(rename = "ref")]
    pub reference: String,
    pub kind: SourceKind,
    #[serde(default)]
    pub licence: String,
    #[serde(default)]
    pub note: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Champion {
    pub exp: String,
    pub holdout: f64,
    pub lb: Option<f64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Frontier {
    pub top3_lb: Option<f64>,
    pub best_public: Option<f64>,
    pub updated: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TransferPoint {
    pub exp: String,
    pub holdout: f64,
    pub lb: f64,
    pub ts: DateTime<Utc>,
}

/// Orchestrator-owned state. Workers never write it.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct State {
    pub phase: String,
    pub champion: Option<Champion>,
    #[serde(default)]
    pub frontier: Frontier,
    pub next_exp_seq: u32,
    pub split_sha: Option<String>,
    #[serde(default)]
    pub transfer: Vec<TransferPoint>,
    #[serde(default)]
    pub paused: bool,
    /// Why it is paused: "user" (or None: an old manual pause), "auth" (the login watcher may
    /// resume it), "overage". Written only by `context::set_pause`.
    #[serde(default)]
    pub pause_reason: Option<String>,
    /// state.json schema (G37); a newer one than this build knows refuses to load.
    #[serde(default)]
    pub schema: u32,
    /// Last governor-pause notification (one per 6 h, not one per tick).
    #[serde(default)]
    pub last_governor_notify: Option<DateTime<Utc>>,
    /// Final-pick escalation pings already sent (G02).
    #[serde(default)]
    pub final_pings: Vec<DateTime<Utc>>,
    // ---- S2 loop bookkeeping ----
    /// Champion before the latest promotion (restored if an audit fails it).
    #[serde(default)]
    pub prev_champion: Option<Champion>,
    #[serde(default)]
    pub strategist_runs: u32,
    #[serde(default)]
    pub last_strategist: Option<DateTime<Utc>>,
    /// Ideas the last strategist run got accepted.
    #[serde(default)]
    pub last_proposals: u32,
    #[serde(default)]
    pub exps_since_strategist: u32,
    /// Consecutive scored experiments without a champion promotion.
    #[serde(default)]
    pub stall: u32,
    /// A promotion happened since the strategist last ran.
    #[serde(default)]
    pub champion_changed: bool,
    /// You decided a data-source card (notebook inputs, external data, earlier work) since the
    /// strategist last ran: it re-plans with what is now allowed.
    #[serde(default)]
    pub sources_changed: bool,
    /// Experiments dispatched since the last user idea ran.
    #[serde(default)]
    pub since_user: u32,
    /// User ideas already escalated as overdue.
    #[serde(default)]
    pub escalated: Vec<String>,
    #[serde(default)]
    pub last_rate: Option<RateLimit>,
    // ---- S3 ----
    /// Deadline phase last applied (explore | exploit | ensemble | endgame | closed).
    #[serde(default)]
    pub deadline_phase: Option<String>,
    /// A phase change whose strategist run has not happened yet (retried while slots are busy).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase_strategist: Option<String>,
    /// Last automatic blend attempt.
    #[serde(default)]
    pub last_blend: Option<DateTime<Utc>>,
    /// The final-pick gate, once opened.
    #[serde(default)]
    pub final_gate: Option<String>,
    /// Entry check passed (submissions list readable).
    #[serde(default)]
    pub entry_ok: Option<DateTime<Utc>>,
    /// Last `idle` notification (throttled to one per 6 h).
    #[serde(default)]
    pub last_idle_notify: Option<DateTime<Utc>>,
    /// Deadline reminders already sent ("entry", "merger", "closed").
    #[serde(default)]
    pub reminded: Vec<String>,
    /// Dispatches since the last experiment from a family other than the champion's.
    #[serde(default)]
    pub same_family_run: u32,
    /// Last 3 promotions were within noise; same-family ideas are blocked until a
    /// different-family experiment has run.
    #[serde(default)]
    pub minor_gain_trap: bool,
    /// Latest promotion already examined by the minor-gain trap detector.
    #[serde(default)]
    pub trap_checked: Option<String>,
    /// Last strategist run triggered by the family reserve (avoids a tight loop).
    #[serde(default)]
    pub last_reserve_strategist: Option<DateTime<Utc>>,
    // ---- public work and local optima (family.rs, twins.rs, daemon.rs) ----
    /// When the minor-gain trap last fired (other-family runs are counted from here).
    #[serde(default)]
    pub trap_fired_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub trap_fires: u32,
    /// Trap fires since the last fresh-eyes strategist (2 → run it).
    #[serde(default)]
    pub trap_fires_since_fresh: u32,
    #[serde(default)]
    pub last_fresh_eyes: Option<DateTime<Utc>>,
    /// Runs relabelled by mislabel detection; at 2, strategist family labels are ignored.
    #[serde(default)]
    pub mislabels: u32,
    #[serde(default)]
    pub ignore_family_labels: bool,
    /// The public floor has beaten our LB by more than 2x LB noise since this time.
    #[serde(default)]
    pub gap_since: Option<DateTime<Utc>>,
    #[serde(default)]
    pub last_gap_strategist: Option<DateTime<Utc>>,
    /// Day (YYYY-MM-DD) gap mode last logged itself dormant.
    #[serde(default)]
    pub gap_dormant_logged: Option<String>,
    /// Champions that already got their ablation-first idea.
    #[serde(default)]
    pub ablated: Vec<String>,
    // wave2-A (validation: reseeds, LB trust, canary)
    /// V1: reseeds waiting for a free lane, as "<champion exp>:<k>" (reseed.rs).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reseed_queue: Vec<String>,
    /// V3: the split (sha) whose canary was read; the canary is read once per split.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canary_read: Option<String>,
    /// V3: the split (sha) the canary found optimistic: the acceptance bar is floored at
    /// `vault::SUSPECT_P` for the rest of that split epoch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holdout_suspect: Option<String>,
    // wave2-C (docs/wave2-design.md N1, D1)
    /// Scored dispatched runs counted at the last drift check (drift.rs).
    #[serde(default)]
    pub drift_at_scored: u32,
    /// A drift check raised 2 or more flags: the fresh-eyes strategist runs with this reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drift_fresh: Option<String>,
    /// Scored dispatched runs counted when the last no-parent restart was queued.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restart_at_scored: Option<u32>,
}

/// The single live plan.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Plan {
    pub bet: String,
    pub champion_family: String,
    pub kill_criterion: String,
    pub review_at: Option<String>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExpStatus {
    Scored,
    WorkerFailed,
    LintFailed,
    SmokeFailed,
    RunFailed,
    ScoreMismatch,
    /// Reproduced a public notebook but measured its fallback (fallback.rs): not a result.
    Fallback,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
    pub cost_usd: f64,
    pub turns: u32,
}

impl Usage {
    pub fn add(&mut self, o: &Usage) {
        self.input_tokens += o.input_tokens;
        self.output_tokens += o.output_tokens;
        self.cache_read_tokens += o.cache_read_tokens;
        self.cache_creation_tokens += o.cache_creation_tokens;
        self.cost_usd += o.cost_usd;
        self.turns += o.turns;
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RateLimit {
    pub status: String,
    pub five_hour: Option<f64>,
    pub seven_day: Option<f64>,
    /// Unix seconds (five-hour window).
    pub resets_at: Option<i64>,
    /// Unix seconds (seven-day window).
    #[serde(default)]
    pub seven_day_resets_at: Option<i64>,
}

/// One experiment. Scores are written only by harness scoring.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LedgerRow {
    pub exp: String,
    pub ts: DateTime<Utc>,
    pub idea: String,
    pub parent: Option<String>,
    pub status: ExpStatus,
    pub holdout: Option<f64>,
    pub pred_hash: Option<String>,
    pub runtime_s: Option<f64>,
    pub kernel_ref: Option<String>,
    pub failure: Option<String>,
    /// Worker's own observations and surprises (free text, bounded).
    pub notes: String,
    pub usage: Usage,
    pub debug_rounds: u32,
    pub spot_check: Option<bool>,
    pub banked: bool,
    pub champion: bool,
    pub kit_sha: Option<String>,
    /// Harness-computed family (`bucket/rephash`, family.rs). None for failed or harness rows.
    #[serde(default)]
    pub family: Option<String>,
    /// Public inputs the experiment's kernels attached (`kind:ref`, nbinputs.rs).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub public_inputs: Vec<String>,
}

/// exact_objective: `ledger_tasks.jsonl`, the ledger's per-task extension (one row per exp,
/// written with the ledger row). `LedgerRow.holdout` of such an exp is the overall geomean with
/// the experiment's best verified candidate in its task.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct LedgerTaskRow {
    pub exp: String,
    pub ts: DateTime<Utc>,
    pub task: String,
    /// ln(reference cost / cost) of the experiment's best full-verified candidate, per task.
    pub log_ratios: std::collections::BTreeMap<String, f64>,
    /// ln(champion cost / candidate cost) at the time (positive = better), if both exist.
    #[serde(default)]
    pub log_gain: Option<f64>,
    pub promoted: bool,
    /// Candidates and how far each got (smoke | full | audit), with costs.
    #[serde(default)]
    pub candidates: Vec<Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Event {
    pub ts: DateTime<Utc>,
    pub kind: String,
    pub data: Value,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GateStatus {
    Open,
    Approved,
    Rejected,
}

/// Gates are append-only: a decision is a new row with the same id.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Gate {
    pub id: String,
    pub kind: String,
    pub status: GateStatus,
    pub ts: DateTime<Utc>,
    pub summary: String,
    pub data: Value,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct JobRecord {
    pub ts: DateTime<Utc>,
    pub exp: Option<String>,
    pub kind: String,
    pub kernel_ref: String,
    pub status: String,
    pub elapsed_s: Option<f64>,
    pub accel: String,
}

// ---------- S2: ideas, tombstones, verdicts, plan diffs ----------

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum IdeaSource {
    User,
    Worker,
    Strategist,
    Research,
    Auditor,
    /// Generated by the harness itself (ablation-first).
    Harness,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum IdeaStatus {
    Queued,
    Running,
    Done,
    Rejected,
}

/// What a proposer supplies; the harness assigns id, source, status and deadline.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct IdeaDraft {
    pub text: String,
    /// Why it should work here. Required except for user ideas.
    #[serde(default)]
    pub mechanism: String,
    /// Pre-registered test: what result would confirm or refute it.
    #[serde(default)]
    pub test: String,
    #[serde(default)]
    pub family: Option<String>,
    /// Experiment to build on.
    #[serde(default)]
    pub parent: Option<String>,
    /// 1 (highest) .. 5. Default 3.
    #[serde(default)]
    pub priority: Option<u8>,
    /// Source references (paper, writeup, exp id).
    #[serde(default)]
    pub refs: Vec<String>,
    /// Research-lane fields of a `Research` idea (lever, GPU hours, ablation plan, paper...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub research: Option<crate::research::IdeaMeta>,
    /// Expected CPU hours of one full run (e.g. reproducing a public notebook that runs 8 h).
    /// Above `kernel::LONG_RUN_H` the run skips smoke and gets a timeout that fits it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_h: Option<f64>,
}

/// Append-only; the latest row per id wins.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Idea {
    pub id: String,
    pub ts: DateTime<Utc>,
    pub source: IdeaSource,
    pub draft: IdeaDraft,
    pub status: IdeaStatus,
    /// User ideas must run or be rejected with evidence by this time.
    pub deadline: Option<DateTime<Utc>>,
    pub exp: Option<String>,
    pub reason: Option<String>,
}

/// A falsified path. Enforced server-side at `idea_propose`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Tombstone {
    pub id: String,
    pub ts: DateTime<Utc>,
    pub claim: String,
    pub reason: String,
    pub evidence: Vec<String>,
    pub source: String,
    /// Retired (a user `avoid` direction that was retired or edited). Ignored by the gate.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub retired: bool,
    /// Research lane: the failed method's paper, measured Δ with CI, and its scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<crate::research::TombScope>,
    // wave2-C (D2): filled at creation; derived lazily for older tombstones.
    /// Canonical family key of the claim (`famkey::idea_key`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub family_key: Option<String>,
    /// Exp ids, kernel refs and arXiv ids in the claim, reason and evidence.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refs: Vec<String>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum VerdictKind {
    Pass,
    Flag,
    Fail,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Leakage {
    None,
    Suspected,
    Confirmed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TombstoneDraft {
    pub claim: String,
    pub reason: String,
}

/// Auditor output, fixed schema.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Verdict {
    pub exp: String,
    pub verdict: VerdictKind,
    pub leakage: Leakage,
    /// Do the worker's claims match the harness evidence?
    pub claims_ok: bool,
    pub notes: String,
    #[serde(default)]
    pub tombstone: Option<TombstoneDraft>,
    #[serde(default)]
    pub ideas: Vec<IdeaDraft>,
    /// Per-direction drift check (P1): honoured | violated | n/a, each with an evidence id.
    #[serde(default)]
    pub directions: Vec<DirectionCheck>,
}

/// A proposed change to the single live plan. Applied after the veto timeout unless rejected.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PlanDiff {
    pub proposed: Plan,
    pub rationale: String,
    pub expected_gain: String,
    pub evidence: Vec<String>,
}

// ---------- S3: crash recovery, banked predictions ----------

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PendingStatus {
    /// Pushed; outcome not yet collected.
    Pending,
    /// Kernel ran and its output was collected (ok or not: see `ok`).
    Done,
    /// Kernel errored, vanished or was superseded; nothing to collect.
    Failed,
}

/// `pending.jsonl`: one row at push time, one more when resolved. Latest row per (exp, mode) wins.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PendingRec {
    pub ts: DateTime<Utc>,
    pub exp: String,
    /// "smoke" | "full"
    pub mode: String,
    pub kernel_ref: String,
    #[serde(default)]
    pub idea_id: Option<String>,
    pub status: PendingStatus,
    #[serde(default)]
    pub ok: Option<bool>,
    #[serde(default)]
    pub score: Option<f64>,
    #[serde(default)]
    pub note: Option<String>,
    /// docs/mechanics.md: the accelerator ("Cpu", "T4x2", "pool:<flag>") and kernel timeout, so a
    /// restarted harness can rebuild the session governor's held sessions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_s: Option<u64>,
}

/// Harness-side facts about an experiment in progress (`jobs/<exp>/meta.json`), so a restarted
/// harness can finish it without the worker.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ExpMeta {
    pub exp: String,
    pub idea: String,
    #[serde(default)]
    pub idea_id: Option<String>,
    #[serde(default)]
    pub parent: Option<String>,
    pub started: Option<DateTime<Utc>>,
    /// Filled once the worker's submit is accepted.
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub usage: Usage,
    #[serde(default)]
    pub debug_rounds: u32,
    #[serde(default)]
    pub smoke_score: Option<f64>,
    #[serde(default)]
    pub provenance_note: Option<String>,
    /// exact_objective experiments: build/verify progress (so a restart can finish them).
    #[serde(default)]
    pub obj: Option<ObjMeta>,
    /// Public inputs (datasets, notebook outputs, models) of a reproduced public notebook that
    /// this experiment's kernels attach (nbinputs.rs). Kept for reruns, reseeds, debug rounds
    /// and the package.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub public_inputs: Vec<PublicInput>,
    /// Why some declared inputs of a referenced notebook are not attached (the user chose
    /// "Run without"), for the brief.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_inputs_note: Option<String>,
}

/// One public input of a public notebook, attached to an experiment kernel (nbinputs.rs).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PublicInput {
    #[serde(rename = "ref")]
    pub reference: String,
    pub kind: SourceKind,
    /// The public notebook that declared it.
    #[serde(default)]
    pub notebook: String,
}

/// One build candidate, from the build kernel's manifest.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct BuildCand {
    pub cand: String,
    pub task: String,
    pub sha256: String,
    pub zip: String,
    pub zip_sha256: String,
    #[serde(default)]
    pub zip_bytes: u64,
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub bytes: u64,
    #[serde(default)]
    pub proxy_cost: Option<f64>,
}

/// A running verification job: on the desktop (a child process in a limits scope) or on Kaggle.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct VerifyJob {
    /// "desktop" | "kaggle"
    pub kind: String,
    #[serde(default)]
    pub kernel_ref: Option<String>,
    #[serde(default)]
    pub pid: Option<u32>,
    #[serde(default)]
    pub unit: Option<String>,
    /// The verify tool's output JSON (desktop).
    #[serde(default)]
    pub out: Option<String>,
    pub started: Option<DateTime<Utc>>,
    /// Audit salt ids handed to this job (the salts themselves stay in the secrets store).
    #[serde(default)]
    pub salt_ids: Vec<String>,
    #[serde(default)]
    pub attempts: u32,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ObjMeta {
    pub task: String,
    /// "worker" | "build" | "verify" | "done" | "failed"
    pub stage: String,
    #[serde(default)]
    pub build_kref: Option<String>,
    #[serde(default)]
    pub candidates: Vec<BuildCand>,
    /// Verification jobs, one per place (desktop and/or kaggle).
    #[serde(default)]
    pub verify: Vec<VerifyJob>,
    /// Worker session, for debug rounds after a failed build.
    #[serde(default)]
    pub session: Option<String>,
    /// The session's last context size and when its last call ended: a session that is big or
    /// cold is restarted fresh from a checkpoint instead of resumed (as in the scored loop).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_ended: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default)]
    pub build_seconds: Option<f64>,
    /// The share of build()'s time budget the build used, the solution's SEARCH flag and
    /// hk.anytime stats, for the result card (docs/persistence.md "Anytime builds").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_share: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anytime: Option<Value>,
    #[serde(default)]
    pub verify_seconds: Option<f64>,
    #[serde(default)]
    pub note: Option<String>,
    /// The task champion this experiment was shown and built on (docs/champion-access.md):
    /// `{task, sha256, label, public, derived, local_view, kernel_ref, ok, why}`. Set when the
    /// worker starts (local view), re-set at the build push, confirmed from the build's
    /// `champion_used` at collection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub champion_base: Option<Value>,
    /// sha256 of the `solution.py` the last build ran (the champion view's `solution_matches_build`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub solution_sha: Option<String>,
    /// Build candidates whose bytes were already banked (or are the champion): never verified.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub known: Vec<BuildCand>,
    /// Builds that reproduced only banked bytes (the first one gets a debug round).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub no_change_rounds: u32,
    /// A worker round run as a background task (docs/speed-2.md B): its prompt, what to do
    /// when it ends ({"kind": "dispatch" | "no_change" | "debug", ...}) and a failure row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_ctx: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_failed: Option<serde_json::Value>,
    /// Pivots after a refutation or a block in this experiment (persistence, docs/persistence.md).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub pivots: u32,
    /// Worker rounds resumed after a harness restart cut them off (at most `MAX_RESTART_RESUMES`).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub restarts: u32,
    /// Audit salts split across shard kernels, per task (docs/speed-2.md).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub audits: std::collections::BTreeMap<String, AuditRun>,
}

/// One candidate's audit, its salts split across shard kernels.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct AuditRun {
    /// The candidate id ("c0:invsqrt") being audited.
    pub cand: String,
    pub sha256: String,
    pub cost_score: f64,
    pub shards: Vec<AuditShard>,
    /// Candidates of this task already audited and failed (or re-gated out).
    #[serde(default)]
    pub tried: Vec<String>,
    /// The merged result once every shard is settled.
    #[serde(default)]
    pub merged: Option<serde_json::Value>,
    /// Every salt passed.
    #[serde(default)]
    pub passed: bool,
    /// Nothing (left) to audit for this task.
    #[serde(default)]
    pub done: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct AuditShard {
    /// Salts this shard runs.
    pub n: u32,
    #[serde(default)]
    pub kernel_ref: Option<String>,
    #[serde(default)]
    pub salt_ids: Vec<String>,
    #[serde(default)]
    pub attempts: u32,
    /// The shard's audit entries ({id, cost, error}) once collected.
    #[serde(default)]
    pub result: Option<Vec<serde_json::Value>>,
    #[serde(default)]
    pub failed: Option<String>,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

// ---------- exact_objective: per-task bank and champions ----------

/// Where a banked artifact came from.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct TaskSource {
    /// "exp" | "public" | "reference"
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exp: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cand: Option<String>,
    /// Our kernel that holds the artifact (build or verify kernel output).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kernel_ref: Option<String>,
    /// Public notebook ref, version marker and author.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
}

impl TaskSource {
    pub fn label(&self) -> String {
        match self.kind.as_str() {
            "exp" => format!("{}{}", self.exp.clone().unwrap_or_default(), self.cand.as_ref().map(|c| format!(":{c}")).unwrap_or_default()),
            "public" => format!("public:{}", self.public_ref.clone().unwrap_or_default()),
            k => k.to_string(),
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TaskBankStatus {
    Verified,
    /// Voided by a data_sha change until re-verified.
    Void,
}

/// `bank_tasks.jsonl`: one row per verified artifact (latest row per (task, sha256) wins).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct TaskBankRec {
    pub ts: DateTime<Utc>,
    pub task: String,
    pub source: TaskSource,
    pub sha256: String,
    /// Full-shot cost under the score salt.
    pub cost_score: f64,
    #[serde(default)]
    pub cost_smoke: Option<f64>,
    /// Worst cost over the score salt and every audit salt (None = audit salts not run or failed).
    #[serde(default)]
    pub cost_audit_worst: Option<f64>,
    #[serde(default)]
    pub salts_passed: u32,
    #[serde(default)]
    pub salts_total: u32,
    /// (max - min) / min over the salts that ran.
    #[serde(default)]
    pub spread: Option<f64>,
    pub licence: String,
    /// Local per-task zip, or `kaggle:<user>/<slug>:<file>` for artifacts kept on Kaggle.
    pub path: String,
    #[serde(default)]
    pub bytes: u64,
    #[serde(default)]
    pub data_sha: Option<String>,
    pub evaluator_sha: String,
    pub status: TaskBankStatus,
    #[serde(default)]
    pub note: Option<String>,
    /// Public sources: ref, version, author, licence, code snapshot sha (for the writeup).
    #[serde(default)]
    pub attribution: Option<Value>,
    /// Held only on the desktop: no Kaggle kernel serves these exact bytes any more (a public
    /// author replaced the output). Kept for zip assembly; never re-verified locally (a drift
    /// re-verify raises a user gate instead).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub local_only: bool,
    /// `kaggle-dataset:<user>/hk-<slug>-champions:<file>`: the workspace's private champion
    /// carrier holds these bytes (`carrier.rs`; the carrier's own state is the source of truth,
    /// this field records it on the row).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub carrier: Option<String>,
    /// Why `path` no longer serves these bytes (a public notebook deleted, made private or
    /// replaced): it is never attached or fetched again; the carrier re-homes the row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_dead: Option<String>,
}

/// `champions.json`: per task, a pointer into the bank (the overall score is computed on read).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct TaskChampion {
    pub sha256: String,
    pub since: DateTime<Utc>,
    /// Source label at promotion (for logs; the bank row is the record).
    pub label: String,
    #[serde(default)]
    pub previous: Option<String>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BankStatus {
    Kept,
    Pruned,
}

/// `bank.jsonl`: banked candidates' prediction files. Latest row per exp wins.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BankRec {
    pub ts: DateTime<Utc>,
    pub exp: String,
    pub holdout: f64,
    pub holdout_preds: String,
    pub test_preds: String,
    pub holdout_bytes: u64,
    pub test_bytes: u64,
    pub holdout_sha: String,
    pub test_sha: String,
    pub status: BankStatus,
    #[serde(default)]
    pub note: Option<String>,
    // wave2-B: the optional `predict_proba()` output (accuracy/F1 blends need it).
    /// `hk_holdout_proba.csv`: P(positive) (binary) or one column per class, every holdout row.
    #[serde(default)]
    pub holdout_proba: Option<String>,
    /// `hk_test_proba.csv`: the same for test.
    #[serde(default)]
    pub test_proba: Option<String>,
}

// ---------- public work and local optima (family.rs, twins.rs) ----------

/// A candidate's test predictions compared with public submissions (twins.rs).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct TwinCheck {
    /// Highest similarity over the public submissions.
    pub sim: f64,
    /// The public notebook it came from.
    #[serde(rename = "ref")]
    pub kref: String,
    /// "rank" (Spearman) or "agreement" (label agreement).
    pub measure: String,
    /// "twin" (>= 0.995), "near" (0.98..0.995) or "clear".
    pub class: String,
}

/// Harness analysis of one scored experiment (`analysis.jsonl`, latest row per exp wins).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ExpAnalysis {
    pub exp: String,
    pub ts: DateTime<Utc>,
    /// `bucket/rephash`.
    #[serde(default)]
    pub family: Option<String>,
    #[serde(default)]
    pub bucket: Option<String>,
    /// Engineered column names (representation).
    #[serde(default)]
    pub columns: Vec<String>,
    /// Target / loss transforms (representation).
    #[serde(default)]
    pub transforms: Vec<String>,
    /// The idea's strategist label.
    #[serde(default)]
    pub claimed_family: Option<String>,
    #[serde(default)]
    pub claimed_different: bool,
    /// Mislabel detection relabelled this run into the champion's family.
    #[serde(default)]
    pub relabelled: bool,
    /// Champion it was compared against, its family and bucket.
    #[serde(default)]
    pub champ_exp: Option<String>,
    #[serde(default)]
    pub champ_family: Option<String>,
    #[serde(default)]
    pub champ_bucket: Option<String>,
    /// Rank correlation of holdout predictions with the champion's.
    #[serde(default)]
    pub champ_corr: Option<f64>,
    /// Same family as the champion it was compared against (after relabelling).
    #[serde(default)]
    pub in_champion_family: bool,
    #[serde(default)]
    pub twin: Option<TwinCheck>,
    /// Fixed 50/50 blend with the champion: bootstrap P(better than the champion).
    #[serde(default)]
    pub blend_p: Option<f64>,
    #[serde(default)]
    pub blend_ok: Option<bool>,
    /// Acceptance threshold used and the family attempt count it came from.
    #[serde(default)]
    pub required_p: Option<f64>,
    #[serde(default)]
    pub family_attempts: u32,
    /// Completed a full run (scored).
    #[serde(default)]
    pub full_run: bool,
    // wave2-C (N1, D1)
    /// Pearson correlation of holdout residuals (pred - y; one-hot for labels) with the
    /// champion's, over the open rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resid_corr: Option<f64>,
    /// Share of holdout labels that differ from the champion's (label or 0/1 predictions).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disagree: Option<f64>,
    /// 1 - resid_corr.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub novelty: Option<f64>,
    /// The champion `resid_corr` and `disagree` were computed against.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resid_vs: Option<String>,
    /// Estimator keyword literals (`LGBMClassifier.num_leaves=63`), for the drift check.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub model_kwargs: Vec<String>,
}

// ---------- kickoff: user directions (directions.jsonl) ----------

/// How a user direction is enforced (docs/serve-kickoff.md "What the kickoff produces").
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum DirClass {
    /// Compiled into enforced settings (allowed sources, autonomy, policy).
    Constraint,
    /// A user tombstone, refused at the server-side idea gate.
    Avoid,
    /// A user idea in the reserved share.
    Idea,
    /// Advisory text.
    Preference,
}

impl DirClass {
    pub fn parse(s: &str) -> Option<DirClass> {
        match s.trim().to_lowercase().as_str() {
            "constraint" => Some(DirClass::Constraint),
            "avoid" => Some(DirClass::Avoid),
            "idea" => Some(DirClass::Idea),
            "preference" => Some(DirClass::Preference),
            _ => None,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            DirClass::Constraint => "constraint",
            DirClass::Avoid => "avoid",
            DirClass::Idea => "idea",
            DirClass::Preference => "preference",
        }
    }
}

/// One user direction. `text` is the user's words, verbatim; the model only classifies it.
/// Append-only; the latest row per id wins. Agents never write this file.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct UserDirection {
    /// "D1", "D2", ...
    pub id: String,
    pub ts: DateTime<Utc>,
    pub text: String,
    pub class: DirClass,
    /// active | retired
    pub status: String,
    /// How it is enforced, in words (shown on the approval screen and in prompts).
    pub enforcement: String,
    /// Constraint: the compiled settings. Avoid: `{"terms": [...]}` used for matching.
    #[serde(default)]
    pub compiled: Value,
    /// Avoid: the user tombstone id. Idea: the user idea id.
    #[serde(default)]
    pub link: Option<String>,
    /// kickoff | cli | slack | app
    #[serde(default)]
    pub source: String,
    /// Preference escalated as stale (no linked idea or experiment after 7 days).
    #[serde(default)]
    pub escalated: bool,
}

/// Auditor drift check for one direction.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct DirectionCheck {
    pub id: String,
    /// honoured | violated | n/a
    pub status: String,
    #[serde(default)]
    pub evidence: String,
}
