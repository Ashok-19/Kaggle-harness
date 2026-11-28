//! Shared data types. Every persisted file in a workspace has a type here.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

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
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RoleCfg {
    pub model: String,
    pub effort: String,
    pub max_turns: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Roles {
    pub experimenter: RoleCfg,
}

impl Default for Roles {
    fn default() -> Self {
        Roles {
            experimenter: RoleCfg { model: "sonnet".into(), effort: "medium".into(), max_turns: 40 },
        }
    }
}

/// Machine-readable objective contract. `mission.md` is its human-readable twin.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Comp {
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
    /// Unix seconds.
    pub resets_at: Option<i64>,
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
