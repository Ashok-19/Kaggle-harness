//! Wire types for the `hk serve` control socket (`$XDG_RUNTIME_DIR/hk/ctl.sock`).
//!
//! One JSON-RPC 2.0 request per line, one response per line. `events.subscribe` turns the
//! connection into a stream of `{"jsonrpc":"2.0","method":"event","params":Event}` lines.
//! Used by `harnessd` (server, CLI) and the desktop app (client). Plain serde, no runtime deps.
//!
//! Conventions:
//! - Timestamps are RFC 3339 strings (UTC).
//! - Mutating calls accept `expect_rev` (refused with [`codes::STALE_REV`] when the resource
//!   changed since the caller read it) and `confirm` (an action that raises spend, compute or
//!   autonomy answers [`codes::NEEDS_CONFIRMATION`] with a before/after [`Confirmation`] unless
//!   `confirm: true`).
//! - Long-running calls answer `{op_id}` ([`OpStarted`]) and report through `op` events; pass
//!   `wait: true` to block until they finish (tests, scripts).
//! - Workspace records (comp.json, state.json, gate data, ...) are carried as typed views with
//!   the fields the app needs plus `extra` for everything else, so new harness fields never
//!   break an older client.

pub mod methods;
pub mod models;
pub use methods::{class_of, MethodClass, METHODS};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

/// Bumped when the wire format changes incompatibly. 1: M1 socket. 2: the app API.
pub const PROTO: u32 = 2;

/// Fields a typed view does not name.
pub type Extra = Map<String, Value>;

// =============================================================================================
// Envelope
// =============================================================================================

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Request {
    #[serde(default = "v2")]
    pub jsonrpc: String,
    #[serde(default)]
    pub id: Value,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

fn v2() -> String {
    "2.0".into()
}

impl Request {
    pub fn new(id: u64, method: &str, params: impl Serialize) -> Request {
        Request { jsonrpc: v2(), id: Value::from(id), method: method.into(), params: serde_json::to_value(params).unwrap_or(Value::Null) }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Response {
    #[serde(default = "v2")]
    pub jsonrpc: String,
    #[serde(default)]
    pub id: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

/// A server push (`method: "event"`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Notification {
    #[serde(default = "v2")]
    pub jsonrpc: String,
    pub method: String,
    pub params: Event,
}

/// JSON-RPC error codes. Standard ones, then hk's (`-320xx`).
pub mod codes {
    pub const PARSE_ERROR: i64 = -32700;
    pub const INVALID_REQUEST: i64 = -32600;
    pub const METHOD_NOT_FOUND: i64 = -32601;
    pub const INVALID_PARAMS: i64 = -32602;
    /// Anything else that failed (message says what).
    pub const FAILED: i64 = -32000;
    /// The peer may not use the socket (other uid, agent worker cgroup).
    pub const REFUSED: i64 = -32001;
    /// `expect_rev` is not the current revision; `data: {current_rev}`.
    pub const STALE_REV: i64 = -32010;
    /// Raises spend, compute or autonomy; resend with `confirm: true`. `data`: [`super::Confirmation`].
    pub const NEEDS_CONFIRMATION: i64 = -32011;
    /// Not allowed in this mode (held service, mock server, archived competition).
    pub const NOT_ALLOWED: i64 = -32012;
    pub const NOT_FOUND: i64 = -32013;
    /// Client and service speak different `PROTO` versions.
    pub const PROTO_MISMATCH: i64 = -32014;
    /// Something conflicting is already running (an op on the same target).
    pub const BUSY: i64 = -32015;
}

/// `data` of a [`codes::NEEDS_CONFIRMATION`] error: what the change does, before and after.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Confirmation {
    pub summary: String,
    #[serde(default)]
    pub before: Value,
    #[serde(default)]
    pub after: Value,
}

/// `data` of a [`codes::STALE_REV`] error.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct StaleRev {
    pub current_rev: String,
}

/// The common fields of a mutating call (flattened into its params).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Mutation {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect_rev: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub confirm: bool,
}

/// Common fields of a long-running call.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LongOpts {
    /// Block until the op finishes and answer its result (tests, scripts).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub wait: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Ok_ {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rev: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Slug {
    pub slug: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SlugOpt {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
}

// =============================================================================================
// Events
// =============================================================================================

/// One pushed event. `seq` is per service process and strictly increasing; a reconnecting
/// client passes the last one it saw as `since_seq`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub seq: u64,
    pub ts: String,
    pub topic: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    #[serde(default)]
    pub data: Value,
}

/// Event topics (subscribe to any subset; empty = all).
pub mod topics {
    /// Supervisor: loops started/stopped/panicked, drain, hold, suspend/resume, online/offline.
    pub const SERVICE: &str = "service";
    /// Competition state and app metadata changed (pause, settings, rename, pin, archive, ...).
    pub const COMP: &str = "comp";
    /// gate.opened, gate.decided, gate.pending (undo window), gate.undone, gate.failed.
    pub const GATE: &str = "gate";
    /// ledger.row, champion.new, champion.revoked, lb.score, submitted.
    pub const LEDGER: &str = "ledger";
    /// plan.applied, phase.changed, final.picks.
    pub const PLAN: &str = "plan";
    pub const IDEA: &str = "idea";
    pub const DIRECTION: &str = "direction";
    /// kickoff.progress, kickoff.questions, kickoff.draft, ... (from the kickoff flow).
    pub const KICKOFF: &str = "kickoff";
    /// transcript.item: a normalized item tailed from a live `transcript.jsonl`.
    pub const TRANSCRIPT: &str = "transcript";
    /// Every new line of a competition's `events.jsonl` (`kind` = the line's kind).
    pub const LOG: &str = "log";
    /// op.started, op.progress, op.done, op.failed, op.cancelled.
    pub const OP: &str = "op";
    pub const LIMITS: &str = "limits";
    pub const USAGE: &str = "usage";
    pub const SECRETS: &str = "secrets";
    /// exp.stage: an experiment moved through worker → lint → smoke → full → score → audit →
    /// applied (both lanes); worker.stopped.
    pub const EXP: &str = "exp";
    /// research.changed: a question asked, the lane toggled.
    pub const RESEARCH: &str = "research";
    /// Control: `resync_required` (the client's queue overflowed or `since_seq` is too old).
    pub const STREAM: &str = "stream";
    pub const ALL: &[&str] = &[SERVICE, COMP, GATE, LEDGER, PLAN, IDEA, DIRECTION, KICKOFF, TRANSCRIPT, LOG, OP, LIMITS, USAGE, SECRETS, EXP, RESEARCH, STREAM];
}

/// Event kinds the service emits (besides the raw `log` kinds and supervisor kinds).
pub mod kinds {
    pub const RESYNC_REQUIRED: &str = "resync_required";
    pub const TRANSCRIPT_ITEM: &str = "transcript.item";
    pub const OP_STARTED: &str = "op.started";
    pub const OP_PROGRESS: &str = "op.progress";
    pub const OP_DONE: &str = "op.done";
    pub const OP_FAILED: &str = "op.failed";
    pub const OP_CANCELLED: &str = "op.cancelled";
    pub const GATE_OPENED: &str = "gate.opened";
    pub const GATE_DECIDED: &str = "gate.decided";
    pub const GATE_PENDING: &str = "gate.pending";
    pub const GATE_UNDONE: &str = "gate.undone";
    pub const GATE_FAILED: &str = "gate.failed";
    /// An open gate's data changed (final-pick refit results, the user's choice).
    pub const GATE_UPDATED: &str = "gate.updated";
    pub const LEDGER_ROW: &str = "ledger.row";
    pub const CHAMPION_NEW: &str = "champion.new";
    pub const CHAMPION_REVOKED: &str = "champion.revoked";
    pub const LB_SCORE: &str = "lb.score";
    pub const SUBMITTED: &str = "submitted";
    pub const PLAN_APPLIED: &str = "plan.applied";
    pub const PHASE_CHANGED: &str = "phase.changed";
    pub const FINAL_PICKS: &str = "final.picks";
    pub const BANK_PRUNED: &str = "bank.pruned";
    pub const COMP_CHANGED: &str = "comp.changed";
    pub const META_CHANGED: &str = "meta.changed";
    pub const IDEA_CHANGED: &str = "idea.changed";
    pub const DIRECTION_CHANGED: &str = "direction.changed";
    pub const LIMITS_CHANGED: &str = "limits.changed";
    /// `data`: [`super::AdaptiveStatus`] (topic `limits`), on controller transitions only.
    pub const LIMITS_ADAPTIVE: &str = "limits.adaptive";
    pub const USAGE_CHANGED: &str = "usage.changed";
    pub const SECRETS_CHANGED: &str = "secrets.changed";
    pub const HOLD: &str = "hold";
    /// `data`: [`super::ExpStage`].
    pub const EXP_STAGE: &str = "exp.stage";
    /// `data`: [`super::WorkerStopped`].
    pub const WORKER_STOPPED: &str = "worker.stopped";
    /// `data`: [`super::ExpStopped`] (only when something was stopped).
    pub const EXP_STOPPED: &str = "exp.stopped";
    pub const RESEARCH_CHANGED: &str = "research.changed";
    /// `data`: [`super::KickoffProgress`] (topic `kickoff`).
    pub const KICKOFF_PROGRESS: &str = "kickoff.progress";
    pub const RELEASE: &str = "release";
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SubscribeParams {
    /// Topics to receive (empty = all).
    #[serde(default)]
    pub topics: Vec<String>,
    /// Only these competitions (empty = all; events without a slug always pass).
    #[serde(default)]
    pub slugs: Vec<String>,
    /// Replay buffered events after this seq first. Older than the buffer → resync_required.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_seq: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Subscribed {
    pub subscribed: bool,
    /// The newest seq at subscription time.
    pub seq: u64,
    /// Events replayed from `since_seq` before live ones.
    #[serde(default)]
    pub replayed: u64,
    /// Bounded per-client queue length; on overflow the service sends `resync_required` and
    /// ends the stream.
    pub queue: usize,
}

/// `data` of a `resync_required` event.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Resync {
    pub reason: String,
    /// The last seq delivered to this client.
    pub last_seq: u64,
}

// =============================================================================================
// Handshake, service, health
// =============================================================================================

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct HelloParams {
    pub proto: u32,
    #[serde(default)]
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exe: Option<String>,
    /// "cli" | "app" | ...
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceMode {
    /// The real supervisor.
    #[default]
    Live,
    /// `hk mock-serve`: a recorded fixture, read-only.
    Mock,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Hello {
    pub proto: u32,
    pub version: String,
    #[serde(default)]
    pub exe: Option<String>,
    pub pid: u32,
    pub same_build: bool,
    #[serde(default)]
    pub mode: ServiceMode,
    /// `hk serve --hold`: socket and reads only, nothing dispatched.
    #[serde(default)]
    pub held: bool,
    /// Every method this service answers.
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// Build id of the running binary: "<git sha>[-dirty] <UTC build time>" (G13). Compare it
    /// with the installed `hk --build-id` to tell a stale service even when `proto` matches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<String>,
    /// Instance name (G50): None or "" for the default `hk.service`, else e.g. "e2e"
    /// (unit `hk-e2e.service`, its own harness home and socket).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance: Option<String>,
    /// The harness home this service runs on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<String>,
}

/// `app.presence` (G47): the app calls it on every focus change and every 60 s while focused.
/// While the app was focused within the last 10 min, non-urgent Slack posts are held; held posts
/// you haven't seen in the app (`comp.seen`) go out when that window lapses.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PresenceParams {
    pub focused: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Presence {
    /// Slack posts are being held because the app is (recently) focused.
    pub holding: bool,
    /// Posts waiting for the away window.
    #[serde(default)]
    pub held: u32,
    /// RFC 3339; when the app last reported focus.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_focused: Option<String>,
    /// The `notify.away_only` setting.
    #[serde(default)]
    pub away_only: bool,
}

/// `logs.tail` (G14): the service's own log file (`<home>/logs/hk.log`, rotated 10 MB × 5),
/// for when journalctl has nothing.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LogsTailParams {
    /// Lines (default 200, at most 5000).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<u32>,
    /// Only lines containing this text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grep: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LogsTail {
    pub path: String,
    pub lines: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LoopStatus {
    pub slug: String,
    pub state: String,
    #[serde(default)]
    pub starts: u32,
    #[serde(default)]
    pub panics: u32,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub idle_s: Option<i64>,
    #[serde(default)]
    pub restart_in_s: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DoctorCheck {
    pub name: String,
    /// ok | warn | fail
    pub level: String,
    pub detail: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ServiceStatus {
    pub version: String,
    pub pid: u32,
    #[serde(default)]
    pub started: Option<String>,
    #[serde(default)]
    pub hook_exe: Option<String>,
    #[serde(default)]
    pub draining: bool,
    #[serde(default)]
    pub stopping: bool,
    #[serde(default)]
    pub held: bool,
    #[serde(default)]
    pub mode: ServiceMode,
    #[serde(default)]
    pub loops: Vec<LoopStatus>,
    /// slug → activity (active | paused | not_approved | closed | {broken: why}).
    #[serde(default)]
    pub comps: BTreeMap<String, Value>,
    #[serde(default)]
    pub claude_slots: Value,
    #[serde(default)]
    pub kaggle_sessions: Value,
    #[serde(default)]
    pub slack_owner: bool,
    #[serde(default)]
    pub slack_mode: Option<String>,
    #[serde(default)]
    pub suspended: Value,
    #[serde(default)]
    pub offline_since: Option<String>,
    #[serde(default)]
    pub doctor: Vec<DoctorCheck>,
    #[serde(default)]
    pub ops_running: u32,
    #[serde(default)]
    pub subscribers: u32,
    #[serde(default)]
    pub last_seq: u64,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DrainParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grace_s: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cancel: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DoctorParams {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub repin: bool,
    #[serde(flatten)]
    pub long: LongOpts,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DoctorResult {
    pub checks: Vec<DoctorCheck>,
    pub ok: bool,
    pub text: String,
}

/// `app.focus`: the app has focus (the service skips desktop notifications meanwhile).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FocusParams {
    pub focused: bool,
}

// =============================================================================================
// Long operations
// =============================================================================================

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpState {
    #[default]
    Running,
    Done,
    Failed,
    Cancelled,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OpStarted {
    pub op_id: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OpInfo {
    pub op_id: String,
    pub method: String,
    #[serde(default)]
    pub slug: Option<String>,
    pub state: OpState,
    pub started: String,
    #[serde(default)]
    pub finished: Option<String>,
    #[serde(default)]
    pub progress: Vec<String>,
    #[serde(default)]
    pub result: Option<Value>,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OpId {
    pub op_id: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OpList {
    pub ops: Vec<OpInfo>,
}

// =============================================================================================
// Competitions
// =============================================================================================

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ChampionView {
    pub exp: String,
    pub holdout: f64,
    #[serde(default)]
    pub lb: Option<f64>,
}

/// "Since you last looked".
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SinceSeen {
    #[serde(default)]
    pub seen_at: Option<String>,
    pub runs: u32,
    #[serde(default)]
    pub cv_delta: Option<f64>,
    pub gates_waiting: u32,
    pub errors: u32,
    /// e.g. "3 runs · +0.0041 CV · 1 gate waiting".
    pub line: String,
}

/// App-side metadata kept by the service (`<hk_home>/app/meta.json`). The slug never changes.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CompMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<i64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub muted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snooze_until: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub notes: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<LastSeen>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LastSeen {
    pub ts: String,
    #[serde(default)]
    pub seq: u64,
    /// Ledger rows at that moment.
    #[serde(default)]
    pub ledger_len: u32,
    #[serde(default)]
    pub best: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CompSummary {
    pub slug: String,
    /// The display name (or the slug).
    pub name: String,
    pub competition: String,
    /// active | paused | not_approved | closed | broken
    pub activity: String,
    #[serde(default)]
    pub broken: Option<String>,
    pub running: bool,
    pub approved: bool,
    pub phase: String,
    pub metric: String,
    /// max | min
    pub direction: String,
    #[serde(default)]
    pub scorer: String,
    #[serde(default)]
    pub deadline: Option<String>,
    #[serde(default)]
    pub champion: Option<ChampionView>,
    #[serde(default)]
    pub top3_lb: Option<f64>,
    pub experiments: u32,
    pub open_gates: u32,
    #[serde(default)]
    pub errors_24h: u32,
    /// Earliest auto-apply time of a pending plan diff (the veto countdown).
    #[serde(default)]
    pub veto_due: Option<String>,
    #[serde(default)]
    pub kickoff_stage: Option<String>,
    pub meta: CompMeta,
    pub since: SinceSeen,
    pub rev: String,
    /// When the oldest open gate opened (RFC 3339; G38: show its age).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oldest_gate: Option<String>,
    /// Why it is paused: "user" | "auth" | "overage" (None when running or an old pause).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause_reason: Option<String>,
    /// An "auth" pause: which login failed ("claude" | "kaggle"; None when unknown).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_which: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CompListParams {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub include_archived: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CompList {
    /// Pinned first, then by order, then by slug.
    pub comps: Vec<CompSummary>,
    /// Old (M1) shape: slug → activity.
    #[serde(default)]
    pub activity: BTreeMap<String, Value>,
    #[serde(default)]
    pub running: Vec<String>,
    /// Revision of the whole order (`comp.order.set` `expect_rev`), over every competition.
    #[serde(default)]
    pub order_rev: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Revs {
    pub comp: String,
    pub state: String,
    pub plan: String,
    pub meta: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CompDetail {
    pub summary: CompSummary,
    /// comp.json as stored.
    pub comp: Value,
    /// state.json as stored.
    pub state: Value,
    pub plan: Plan,
    pub mission_md: String,
    /// The goal block every worker sees.
    pub goal_block: String,
    pub revs: Revs,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PauseParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    /// Every competition (resume all asks for confirmation).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub all: bool,
    #[serde(flatten)]
    pub m: Mutation,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PauseResult {
    pub ok: bool,
    pub paused: bool,
    pub slugs: Vec<String>,
}

/// Editable contract fields (`comp.settings.set`). Unset fields are left alone.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CompSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily_submission_cap: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submission_reserve: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_lb_probe: Option<bool>,
    /// At most this many automatic LB probes a day. On `set`, 0 removes the limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_probes_per_day: Option<u32>,
    /// From this UTC hour (0–23) until the daily reset the reserve opens to automatic probes.
    /// On `set`, 24 removes it (the reserve stays yours all day).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reserve_opens_utc_hour: Option<u32>,
    /// Kaggle GPU hours a week this competition may use (0 = CPU only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_hours_week: Option<f64>,
    /// ideas_only | ensemble_allowed
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_code_policy: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_cap_gb: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_deadline: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_deadline: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merger_deadline: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub out_of_scope: Option<Vec<String>>,
    /// role (any per-competition role of [`models::ROLES`]) → model / effort / max_turns, as in
    /// force (resolved). On `set`: the fields to change.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub roles: BTreeMap<String, RolePatch>,
    /// Experiment lanes (1–4, at most the Kaggle CPU sessions − 1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lanes: Option<u32>,
    /// Rows a smoke run uses (100–200,000).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub smoke_rows: Option<u32>,
    /// The numeric target. Display-only in this release: `set` refuses it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_score: Option<f64>,
    /// Exact-objective competitions only. The view is built field by field: the pinned
    /// evaluator is shown, the score salt never.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub objective: Option<ObjectiveSettings>,
    /// Code competitions only (the Code Requirements contract).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<CodeSettings>,
}

/// The editable part of an exact-objective contract, plus what is pinned (read-only). Raising
/// lanes, candidates, salts or the build budget spends Kaggle time and asks to confirm; so does
/// loosening acceptance (a lower `min_rel_gain`, a higher `smoke_gate`, fewer `audit_salts`).
/// `audit_salts` and `audit_shards` apply to the next candidate: one already verifying keeps
/// the plan it started with.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ObjectiveSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_lanes: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_lanes: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_candidates: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audit_salts: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audit_shards: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_rel_gain: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub smoke_gate: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_budget_s: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop_artifact_cap_mb: Option<u64>,
    /// Best known cost per task (the strategist's headroom figure).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub targets: Option<BTreeMap<String, f64>>,
    /// Pinned at onboarding (read-only; `set` refuses them): evaluator name, its sha (short),
    /// the tasks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evaluator: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evaluator_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tasks: Vec<String>,
}

/// The editable part of a code competition's contract, plus the rest read-only. `internet`
/// is shown and never editable (it must stay off).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CodeSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden_rows: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_noise_s: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package_reserve_h: Option<f64>,
    /// Read-only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub internet: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_limit_h: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_limit_h: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rerun_accel: Option<String>,
}

/// `concurrency.get|set`: how many Claude workers and Kaggle sessions the harness runs at once,
/// across every competition (`<hk_home>/concurrency.json`). Read at service start: a change
/// applies at the next start. Floors: 2 Claude slots, 2 Kaggle CPU sessions.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ConcurrencyView {
    pub claude_slots: u32,
    pub kaggle_cpu_sessions: u32,
    pub kaggle_gpu_sessions: u32,
    /// What the running service uses now (differs until the next start).
    pub in_force: [u32; 3],
    /// (min, max) per field, in the order above.
    pub ranges: [(u32, u32); 3],
    pub rev: String,
}

/// `compute.occupancy`: who holds each Claude slot, Kaggle session and Colab VM now
/// (docs/app-visual.md (d), M8). Pass the last `rev` as `since_rev`: when nothing changed the
/// reply is just `{rev, unchanged: true}`, so polling it every 2 s costs almost nothing.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OccupancyParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_rev: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Occupancy {
    pub rev: String,
    #[serde(default)]
    pub unchanged: bool,
    #[serde(default)]
    pub resources: Vec<OccResource>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OccResource {
    /// claude | kaggle_cpu | kaggle_gpu | colab
    pub kind: String,
    pub label: String,
    /// Slots of this kind (the lanes drawn).
    pub cap: u32,
    pub holds: Vec<OccHold>,
    /// Competitions waiting for one now (slugs).
    #[serde(default)]
    pub wanting: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OccHold {
    /// Lane index (0-based).
    pub slot: u32,
    /// The competition's slug ("" when unknown: a slot file from an older build).
    pub slug: String,
    #[serde(default)]
    pub exp: Option<String>,
    /// What runs: the kernel, the machine and phase, the Claude role.
    #[serde(default)]
    pub what: String,
    /// When it was taken (RFC 3339), if known.
    #[serde(default)]
    pub since: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ConcurrencySetParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_slots: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kaggle_cpu_sessions: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kaggle_gpu_sessions: Option<u32>,
    #[serde(flatten)]
    pub m: Mutation,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RolePatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_turns: Option<u32>,
    /// Clear this scope's override of the role first (a competition then follows the global
    /// default; a global default follows the built-in one). Set fields apply after.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub inherit: bool,
    /// Fast mode: always refused in this release ([`models::FAST_LOCKED`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SettingsSetParams {
    pub slug: String,
    pub settings: CompSettings,
    #[serde(flatten)]
    pub m: Mutation,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SettingsView {
    pub slug: String,
    pub settings: CompSettings,
    /// Every per-competition role with where each value comes from (the picker's source tags).
    #[serde(default)]
    pub role_rows: Vec<models::RoleRow>,
    #[serde(default)]
    pub allowed_sources: Vec<AllowedSource>,
    pub rev: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AllowedSource {
    #[serde(rename = "ref")]
    pub reference: String,
    /// dataset | model | competition | kernel
    pub kind: String,
    pub licence: String,
    #[serde(default)]
    pub note: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AllowParams {
    pub slug: String,
    #[serde(flatten)]
    pub source: AllowedSource,
    /// Remove this ref instead of adding it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub remove: bool,
    #[serde(flatten)]
    pub m: Mutation,
}

/// `comp.rename|pin|order|archive|mute|snooze|notes.set|seen`: one field each.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MetaParams {
    pub slug: String,
    /// rename: the new display name (empty = back to the slug). notes.set: the notes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// pin / archive / mute.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on: Option<bool>,
    /// order: the new position (lower first).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<i64>,
    /// snooze: RFC 3339 end, or None to end the snooze.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<String>,
    /// snooze: seconds from now (alternative to `until`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub for_s: Option<u64>,
    /// seen: the event seq the user has seen up to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
    #[serde(flatten)]
    pub m: Mutation,
}

/// `comp.order.set`: the whole order at once (first = top). Competitions not listed follow, in
/// their current order. `expect_rev` is `CompList.order_rev` / `CompOrder.rev`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CompOrderSetParams {
    pub slugs: Vec<String>,
    #[serde(flatten)]
    pub m: Mutation,
}

/// The order after `comp.order.set`: every competition, first = top.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CompOrder {
    pub slugs: Vec<String>,
    pub rev: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MetaView {
    pub slug: String,
    pub meta: CompMeta,
    pub rev: String,
}

/// `comp.create`: the `hk comp new` contract (holdout or exact_objective). Kickoff (`kickoff.*`)
/// is the normal way; this mirrors the CLI for completeness.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CompCreateParams {
    pub slug: String,
    pub competition: String,
    /// holdout | exact_objective
    #[serde(default = "d_holdout")]
    pub scorer: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evaluator: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metric_kernel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metric: Option<String>,
    /// max | min
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction: Option<String>,
    /// binary | multiclass | regression
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id_col: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub target_cols: Vec<String>,
    /// Any other `hk comp new` flag by its comp.json name (train_file, holdout_frac, n_folds,
    /// seed, smoke_rows, daily_submission_cap, target, deadline, ...).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub wait: bool,
    #[serde(default, flatten)]
    pub extra: Extra,
}

fn d_holdout() -> String {
    "holdout".into()
}

// =============================================================================================
// Gates, plan
// =============================================================================================

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PendingUndo {
    pub token: String,
    /// When the decision is applied (irreversible kinds) or the undo expires.
    pub until: String,
    /// approve | reject
    pub decision: String,
    /// The decision is held until `until` (irreversible kinds) rather than already applied.
    pub deferred: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GateView {
    pub slug: String,
    pub id: String,
    pub kind: String,
    /// open | approved | rejected | expired
    pub status: String,
    pub ts: String,
    pub summary: String,
    #[serde(default)]
    pub data: Value,
    /// Approving cannot be undone after the fact (submit, final_pick, mission, kickoff): the
    /// app's approval waits 60 s.
    pub irreversible: bool,
    /// A time on the gate. For `plan_diff` it is when the diff applies by itself (the veto
    /// window); for `final_pick` it is only Kaggle's final deadline: finals never apply or
    /// submit by themselves.
    #[serde(default)]
    pub due: Option<String>,
    /// How it was decided: "via app", "via 👍", "via button", "via cli", "veto window passed".
    #[serde(default)]
    pub decided_via: Option<String>,
    #[serde(default)]
    pub pending: Option<PendingUndo>,
    pub rev: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GateListParams {
    /// One competition, or every one (the inbox).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    /// Decided gates too.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub all: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GateList {
    pub gates: Vec<GateView>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GateDecideParams {
    pub slug: String,
    pub id: String,
    /// Attribution (default "app").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
    #[serde(flatten)]
    pub m: Mutation,
}

/// `gate.choose`: on an open final-pick gate, submit `exp` as-is or as its finished refit when
/// the gate is approved. Submits nothing by itself.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GateChooseParams {
    pub slug: String,
    pub id: String,
    pub exp: String,
    /// "asis" | "refit"
    pub choice: String,
    #[serde(flatten)]
    pub m: Mutation,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GateDecided {
    pub ok: bool,
    pub gate: GateView,
    /// Pass to `gate.undo` until `undo_until`.
    #[serde(default)]
    pub undo_token: Option<String>,
    #[serde(default)]
    pub undo_until: Option<String>,
    /// True when the decision is held for the undo window (irreversible kinds).
    #[serde(default)]
    pub deferred: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct UndoParams {
    pub token: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Undone {
    pub ok: bool,
    pub slug: String,
    pub gate: String,
    /// cancelled (a held decision never happened) | reopened (the gate is open again).
    pub how: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Plan {
    #[serde(default)]
    pub bet: String,
    #[serde(default)]
    pub champion_family: String,
    #[serde(default)]
    pub kill_criterion: String,
    #[serde(default)]
    pub review_at: Option<String>,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PlanDiffView {
    pub gate: String,
    #[serde(default)]
    pub due: Option<String>,
    pub proposed: Plan,
    #[serde(default)]
    pub rationale: String,
    #[serde(default)]
    pub expected_gain: String,
    #[serde(default)]
    pub evidence: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PlanView {
    pub slug: String,
    pub plan: Plan,
    pub pending: Vec<PlanDiffView>,
    pub rev: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PlanDecideParams {
    pub slug: String,
    /// The plan_diff gate (default: the only pending one).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate: Option<String>,
    #[serde(flatten)]
    pub m: Mutation,
}

/// `plan.history`: one applied plan version.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PlanVersion {
    /// 1 = the first plan.
    pub version: u32,
    pub ts: String,
    /// kickoff | strategist (first plan) | plan_diff | undo | outside the loop
    pub how: String,
    /// Who decided: "you (app)", "you (Slack)", "you (terminal)", "auto (veto window passed)",
    /// "harness (first plan)", ...
    pub who: String,
    /// The proposal's rationale (or what happened).
    #[serde(default)]
    pub why: String,
    #[serde(default)]
    pub gate: Option<String>,
    #[serde(default)]
    pub expected_gain: String,
    #[serde(default)]
    pub evidence: Vec<String>,
    pub plan: Plan,
    /// Field changes against the previous version (every set field for version 1).
    #[serde(default)]
    pub changes: Vec<PlanChange>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PlanChange {
    pub field: String,
    #[serde(default)]
    pub before: Value,
    #[serde(default)]
    pub after: Value,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PlanHistory {
    pub slug: String,
    /// Oldest first; the last one is the current plan.
    pub versions: Vec<PlanVersion>,
    /// plan.json's revision (as `plan.get`).
    pub rev: String,
}

// =============================================================================================
// Kickoff (routed to the kickoff flow; its state is passed through)
// =============================================================================================

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct KickoffStartParams {
    /// Competition URL or ref.
    pub comp: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    /// The user's goals and directions.
    #[serde(default)]
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rounds: Option<u32>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub wait: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct KickoffAnswerParams {
    pub slug: String,
    /// question number → option key or the user's own words.
    #[serde(default)]
    pub answers: BTreeMap<String, String>,
    /// question id (or 1-based number) → the user's note on it. Stored in the interview
    /// transcript as the user's words (the interviewer sees it) and, like a free-text answer,
    /// kept verbatim as a direction candidate.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub notes: BTreeMap<String, String>,
    /// "Enough, go".
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub go: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub wait: bool,
    #[serde(flatten)]
    pub m: Mutation,
}

/// `kickoff.edit`: either the whole kickoff.toml (`toml`) or the structured draft (`draft`, the
/// shape `kickoff.get` returns; `tag`, `evidence`, `must_confirm`, `enforcement`, `plan_errors`,
/// `warnings` and `blockers` are ignored). A changed contract value becomes "your answer".
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct KickoffEditParams {
    pub slug: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub toml: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft: Option<KickoffDraft>,
    #[serde(flatten)]
    pub m: Mutation,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct KickoffApproveParams {
    pub slug: String,
    /// Edits to apply first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toml: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft: Option<KickoffDraft>,
    /// The must-confirm fields the user ticked. When given, approval is refused unless it covers
    /// every key of `KickoffView.must_confirm` (the CLI and Slack omit it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmed: Option<Vec<String>>,
    #[serde(flatten)]
    pub m: Mutation,
}

/// `kickoff.list`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct KickoffListParams {
    /// Approved and rejected kickoffs too (default: only those in progress).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub all: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct KickoffSummary {
    pub slug: String,
    #[serde(default)]
    pub competition: String,
    /// onboarding | needs_entry | interview | drafting | draft | approved | rejected
    pub stage: String,
    #[serde(default)]
    pub round: u32,
    #[serde(default)]
    pub max_rounds: u32,
    /// The flow is working (onboarding, a round, the draft) right now.
    #[serde(default)]
    pub running: bool,
    /// Nothing moves until the user acts.
    #[serde(default)]
    pub waiting_on_user: bool,
    /// answers | entry (join the competition on Kaggle) | approval | error, when waiting.
    #[serde(default)]
    pub waiting_for: Option<String>,
    #[serde(default)]
    pub open_questions: u32,
    /// comp.json exists (written with the draft; unapproved until the kickoff gate is).
    #[serde(default)]
    pub has_contract: bool,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub updated: String,
    #[serde(default)]
    pub rev: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct KickoffList {
    pub kickoffs: Vec<KickoffSummary>,
}

/// One onboarding progress line, as pushed (`kickoff.progress`) and as stored
/// (`kickoff/progress.jsonl`). `value`/`tag`/`evidence` are set for contract items.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct KickoffProgress {
    pub ts: String,
    pub key: String,
    pub line: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// fact | inferred | answer | default | ask
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
}

/// One contract value of the draft.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DraftField {
    pub key: String,
    #[serde(default)]
    pub value: Value,
    /// fact | inferred | answer | default | ask
    #[serde(default)]
    pub tag: String,
    #[serde(default)]
    pub evidence: String,
    /// The user confirms this value on the approval form.
    #[serde(default)]
    pub must_confirm: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DraftPlan {
    #[serde(default)]
    pub bet: String,
    #[serde(default)]
    pub champion_family: String,
    #[serde(default)]
    pub kill_criterion: String,
    #[serde(default)]
    pub review_at: Option<String>,
    /// baseline | explore
    #[serde(default)]
    pub phase: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DraftDirection {
    /// The user's words, verbatim.
    pub text: String,
    /// constraint | avoid | idea | preference
    pub class: String,
    /// How approval enforces it (computed by the service).
    #[serde(default)]
    pub enforcement: String,
    /// constraint: the settings it compiles to; avoid: `{terms}`.
    #[serde(default)]
    pub compiled: Value,
}

/// The kickoff draft as data (the approval form), so a client never parses kickoff.toml.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct KickoffDraft {
    /// Contract values, in key order.
    #[serde(default)]
    pub fields: Vec<DraftField>,
    #[serde(default)]
    pub plan: DraftPlan,
    #[serde(default)]
    pub plan_errors: Vec<String>,
    #[serde(default)]
    pub directions: Vec<DraftDirection>,
    #[serde(default)]
    pub seed_ideas: Vec<IdeaDraft>,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default)]
    pub blockers: Vec<String>,
}

/// The kickoff state as the flow keeps it (stage, round, questions, coverage, ...) plus
/// `running`, and once drafted `screen`, `toml` and `blockers`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct KickoffView {
    pub slug: String,
    #[serde(default)]
    pub stage: String,
    #[serde(default)]
    pub round: u32,
    #[serde(default)]
    pub running: bool,
    #[serde(default)]
    pub questions: Vec<Value>,
    #[serde(default)]
    pub screen: Option<String>,
    #[serde(default)]
    pub toml: Option<String>,
    #[serde(default)]
    pub blockers: Vec<String>,
    /// Onboarding progress lines, oldest first (stored, so they survive a restart).
    #[serde(default)]
    pub progress: Vec<KickoffProgress>,
    /// The draft as data (stages draft and approved).
    #[serde(default)]
    pub draft: Option<KickoffDraft>,
    /// Contract keys the user must tick before approving (decided by the service).
    #[serde(default)]
    pub must_confirm: Vec<String>,
    #[serde(default)]
    pub waiting_on_user: bool,
    #[serde(default)]
    pub rev: String,
    #[serde(flatten)]
    pub extra: Extra,
}

// =============================================================================================
// Ideas, tombstones, directions
// =============================================================================================

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct IdeaDraft {
    pub text: String,
    #[serde(default)]
    pub mechanism: String,
    #[serde(default)]
    pub test: String,
    #[serde(default)]
    pub family: Option<String>,
    #[serde(default)]
    pub parent: Option<String>,
    #[serde(default)]
    pub priority: Option<u8>,
    #[serde(default)]
    pub refs: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Idea {
    pub id: String,
    pub ts: String,
    /// user | worker | strategist | research | auditor | harness
    pub source: String,
    pub draft: IdeaDraft,
    /// queued | running | done | rejected
    pub status: String,
    #[serde(default)]
    pub deadline: Option<String>,
    #[serde(default)]
    pub exp: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub rev: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct IdeasListParams {
    pub slug: String,
    /// Every idea (default: queued and running).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub all: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct IdeasList {
    pub ideas: Vec<Idea>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct IdeaAddParams {
    pub slug: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<u8>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Refusal {
    pub reason: String,
    #[serde(default)]
    pub evidence: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct IdeaAdded {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added: Option<Idea>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused: Option<Refusal>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct IdeaEditParams {
    pub slug: String,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<u8>,
    /// Some("") clears the parent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(flatten)]
    pub m: Mutation,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct IdeaWithdrawParams {
    pub slug: String,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(flatten)]
    pub m: Mutation,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct IdeaResult {
    pub idea: Idea,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Tombstone {
    pub id: String,
    pub ts: String,
    pub claim: String,
    pub reason: String,
    #[serde(default)]
    pub evidence: Vec<String>,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub retired: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TombstonesParams {
    pub slug: String,
    /// Retired ones too.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub all: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TombstoneList {
    pub tombstones: Vec<Tombstone>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Direction {
    pub id: String,
    pub ts: String,
    pub text: String,
    /// constraint | avoid | idea | preference
    pub class: String,
    /// active | retired
    pub status: String,
    /// How the harness enforces it, in words.
    #[serde(default)]
    pub enforcement: String,
    #[serde(default)]
    pub compiled: Value,
    #[serde(default)]
    pub link: Option<String>,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub escalated: bool,
    /// This direction's revision: `expect_rev` for `directions.edit|retire`.
    #[serde(default)]
    pub rev: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DirectionsList {
    pub directions: Vec<Direction>,
    #[serde(default)]
    pub rev: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DirectionAddParams {
    pub slug: String,
    pub text: String,
    /// constraint | avoid | idea | preference (default: classified by the model).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compiled: Option<Value>,
    #[serde(flatten)]
    pub m: Mutation,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DirectionEditParams {
    pub slug: String,
    pub id: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compiled: Option<Value>,
    #[serde(flatten)]
    pub m: Mutation,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DirectionRetireParams {
    pub slug: String,
    pub id: String,
    #[serde(flatten)]
    pub m: Mutation,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DirectionResult {
    pub direction: Direction,
    /// The directions file's revision after the change: `expect_rev` for the next
    /// `directions.add` (the direction's own revision is `direction.rev`).
    #[serde(default)]
    pub rev: String,
}

// =============================================================================================
// Results: ledger, chart, experiments, facts, audits, digest
// =============================================================================================

/// A ledger row with the joins the table shows. `ledger.query` sends rows as objects holding
/// only the selected columns; every field here is optional for that reason.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LedgerRow {
    #[serde(default)]
    pub exp: String,
    #[serde(default)]
    pub ts: Option<String>,
    #[serde(default)]
    pub idea: Option<String>,
    #[serde(default)]
    pub parent: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub holdout: Option<f64>,
    #[serde(default)]
    pub lb: Option<f64>,
    #[serde(default)]
    pub runtime_s: Option<f64>,
    #[serde(default)]
    pub kernel_ref: Option<String>,
    #[serde(default)]
    pub failure: Option<String>,
    #[serde(default)]
    pub notes: Option<String>,
    #[serde(default)]
    pub debug_rounds: Option<u32>,
    #[serde(default)]
    pub spot_check: Option<bool>,
    #[serde(default)]
    pub banked: Option<bool>,
    #[serde(default)]
    pub champion: Option<bool>,
    #[serde(default)]
    pub family: Option<String>,
    #[serde(default)]
    pub cost_usd: Option<f64>,
    #[serde(default)]
    pub output_tokens: Option<u64>,
    /// The auditor's verdict (ok | suspect | invalid ...), when audited.
    #[serde(default)]
    pub audit: Option<String>,
    #[serde(default)]
    pub commit: Option<String>,
    #[serde(flatten)]
    pub extra: Extra,
}

/// Columns `ledger.query` and `ledger.export` know.
pub const LEDGER_COLUMNS: &[&str] = &[
    "exp", "ts", "idea", "parent", "status", "holdout", "lb", "runtime_s", "kernel_ref", "failure", "notes", "debug_rounds", "spot_check", "banked", "champion", "family", "cost_usd",
    "output_tokens", "audit", "commit",
];

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LedgerFilter {
    /// scored | lint_failed | ... (any of).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub status: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub champions: bool,
    /// Not scored (any failure status).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub failed: bool,
    /// The auditor flagged it (verdict other than ok, or leakage).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub audit_flagged: bool,
    /// Only rows newer than this many hours.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hours: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub family: Option<String>,
    /// Case-insensitive substring of exp, idea, notes or failure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LedgerSort {
    pub column: String,
    #[serde(default)]
    pub desc: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LedgerQueryParams {
    pub slug: String,
    #[serde(default)]
    pub filter: LedgerFilter,
    /// Default: ts descending (newest first).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort: Option<LedgerSort>,
    /// Columns to return (default: all of [`LEDGER_COLUMNS`]); `exp` is always included.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub columns: Vec<String>,
    /// From a previous page's `next_cursor`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LedgerPage {
    pub rows: Vec<LedgerRow>,
    /// Rows matching the filter.
    pub total: usize,
    #[serde(default)]
    pub next_cursor: Option<String>,
    pub columns: Vec<String>,
    /// max | min (for ▲/▼ against the champion).
    pub direction: String,
    #[serde(default)]
    pub champion: Option<ChampionView>,
    pub rev: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LedgerExportParams {
    pub slug: String,
    #[serde(default)]
    pub filter: LedgerFilter,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort: Option<LedgerSort>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub columns: Vec<String>,
    /// csv (default) | tsv
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LedgerExport {
    pub text: String,
    pub rows: usize,
    pub filename: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SeriesParams {
    pub slug: String,
    /// 24h | 7d | all (default all)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SeriesPoint {
    pub exp: String,
    pub ts: String,
    #[serde(default)]
    pub holdout: Option<f64>,
    pub status: String,
    #[serde(default)]
    pub champion: bool,
    #[serde(default)]
    pub family: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct StepPoint {
    pub ts: String,
    pub value: f64,
    pub exp: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LbPoint {
    pub exp: String,
    pub ts: String,
    pub lb: f64,
    #[serde(default)]
    pub holdout: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Span {
    pub start: String,
    /// None: still going.
    #[serde(default)]
    pub end: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Marker {
    pub ts: String,
    pub kind: String,
    #[serde(default)]
    pub label: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Series {
    pub slug: String,
    pub direction: String,
    pub metric: String,
    /// Every experiment (scatter).
    pub points: Vec<SeriesPoint>,
    /// Best-so-far holdout (step line).
    pub best: Vec<StepPoint>,
    pub lb: Vec<LbPoint>,
    /// Paused spans (shaded).
    pub paused: Vec<Span>,
    /// Suspended (laptop asleep) spans.
    #[serde(default)]
    pub suspended: Vec<Span>,
    /// Plan changes, phase changes, new champions.
    pub markers: Vec<Marker>,
    #[serde(default)]
    pub top3_lb: Option<f64>,
    /// The public top-3 LB over time (each `frontier` refresh; `exp` empty).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub frontier: Vec<StepPoint>,
    /// Exact-objective: the best score claimed by a public notebook title over time.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub public_claims: Vec<StepPoint>,
    /// The numeric target (`Comp.target_score`), when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<f64>,
    /// Exact-objective: each task's champion over time (log ratio vs the reference cost, so up
    /// is better for every task).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tasks: BTreeMap<String, Vec<StepPoint>>,
}

/// One competition's glance row on the Overview (`overview.glance`): the best-so-far line, the
/// last experiments as outcomes, the champion, the frontier and the target. Served from a cache
/// the service refreshes only when one of the competition's files changes (length or mtime).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GlanceRow {
    pub slug: String,
    /// max | min
    pub direction: String,
    #[serde(default)]
    pub metric: String,
    /// Best-so-far holdout, one point per improvement (the last 60).
    #[serde(default)]
    pub best: Vec<StepPoint>,
    /// The last 30 experiments, oldest first: exp and outcome (promoted | banked | no_gain |
    /// refuted | blocked | failed | stopped).
    #[serde(default)]
    pub last: Vec<GlanceExp>,
    #[serde(default)]
    pub champion: Option<ChampionView>,
    /// The public top-3 LB now, when known.
    #[serde(default)]
    pub frontier: Option<f64>,
    #[serde(default)]
    pub target: Option<f64>,
    pub experiments: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GlanceExp {
    pub exp: String,
    pub outcome: String,
    #[serde(default)]
    pub holdout: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OverviewGlance {
    pub comps: Vec<GlanceRow>,
}

/// `exp.tree`: the trajectory tree (docs/app-visual.md (a)): the goal, idea families (the
/// canonical keys of `famkey.rs`), every experiment with its parent, pivots and debug rounds as
/// waypoints, and its outcome. Served from a cache keyed on the ledger, events and ideas files.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ExpTree {
    pub slug: String,
    /// The target in words (`Comp.target`).
    #[serde(default)]
    pub goal: String,
    #[serde(default)]
    pub target: Option<f64>,
    /// max | min
    pub direction: String,
    #[serde(default)]
    pub metric: String,
    #[serde(default)]
    pub champion: Option<String>,
    /// The current champion's ancestry, root first (its parents in the ledger).
    #[serde(default)]
    pub champion_path: Vec<String>,
    /// In order of their first experiment.
    #[serde(default)]
    pub families: Vec<TreeFamily>,
    /// Every experiment, oldest first (running ones last, by their start).
    #[serde(default)]
    pub nodes: Vec<TreeNode>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TreeFamily {
    /// The canonical key ("a: register overlap"), or "polish" / "harness".
    pub key: String,
    /// Runs that say something about the idea (harness faults excluded).
    #[serde(default)]
    pub informative: u32,
    #[serde(default)]
    pub promotions: u32,
    #[serde(default)]
    pub near_misses: u32,
    /// No promotion and no near-miss after enough informative runs (`famkey::Stats::dead`).
    #[serde(default)]
    pub dead: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TreeNode {
    pub exp: String,
    pub ts: String,
    pub family: String,
    #[serde(default)]
    pub parent: Option<String>,
    /// The idea, one line, clipped.
    #[serde(default)]
    pub idea: String,
    /// promoted | banked | no_gain | refuted | blocked | failed | stopped | running | polish
    pub outcome: String,
    #[serde(default)]
    pub holdout: Option<f64>,
    #[serde(default)]
    pub lb: Option<f64>,
    /// Pivots (refuted, blocked) in time order, then debug rounds.
    #[serde(default)]
    pub waypoints: Vec<Waypoint>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Waypoint {
    /// refuted | blocked | debug
    pub kind: String,
    /// The claim (refuted), the evidence (blocked), "debug round N".
    #[serde(default)]
    pub text: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ExpParams {
    pub slug: String,
    pub exp: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ExpDetail {
    pub row: LedgerRow,
    /// The experiment card (harness-written summary), when present.
    #[serde(default)]
    pub card: Option<Value>,
    #[serde(default)]
    pub idea: Option<Idea>,
    #[serde(default)]
    pub audits: Vec<Value>,
    #[serde(default)]
    pub analysis: Option<Value>,
    #[serde(default)]
    pub jobs: Vec<Value>,
    #[serde(default)]
    pub runs: Vec<RunInfo>,
    #[serde(default)]
    pub commit: Option<String>,
    /// solution.py, when kept.
    #[serde(default)]
    pub solution: Option<String>,
    /// "Where did it stop?": the experiment's checks in order, local → Kaggle → decision
    /// (docs/app-visual.md (e)). Built by the service (`checks.rs`), never parsed from text.
    #[serde(default)]
    pub checks: Vec<Check>,
}

/// One check of an experiment's path. The first `fail` is where it stopped.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Check {
    /// worker | lint | smoke | full | build | score | salts | audit | gain | p_better | accept | promoted | probe
    pub stage: String,
    pub label: String,
    /// local | kaggle | decision
    pub band: String,
    /// pass | fail | skip | pending | running
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threshold: Option<f64>,
    /// How value compares to threshold to pass: "<=" | "<" | ">=" | ">" | "=".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cmp: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    /// One sentence in words (the failing check's reason).
    #[serde(default)]
    pub detail: String,
    /// The champion's number at the same check (the parallel path), when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub champion_value: Option<f64>,
    /// Salts: their index and pass/fail only (never a salt id or a per-salt cost).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<CheckItem>,
    /// Exact-objective competitions: the task this check is about.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CheckItem {
    pub index: u32,
    pub ok: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ExpDiffParams {
    pub slug: String,
    pub exp: String,
    /// Default: the experiment's parent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub against: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ExpDiff {
    pub exp: String,
    #[serde(default)]
    pub against: Option<String>,
    /// Unified diff of solution.py (empty when identical; the whole file when no parent).
    pub diff: String,
    pub added: u32,
    pub removed: u32,
    #[serde(default)]
    pub commit: Option<String>,
    #[serde(default)]
    pub against_commit: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FactsParams {
    pub slug: String,
    /// Superseded and refuted facts too.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub all: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FactsList {
    /// Facts as the harness keeps them (id, kind, key, claim, value, evidence, status, ...).
    pub facts: Vec<Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AuditsParams {
    pub slug: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exp: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AuditsList {
    /// `{ts, verdict: {exp, verdict, leakage, claims_ok, notes, ...}}`, newest first.
    pub audits: Vec<Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Digest {
    pub slug: String,
    /// The digest as markdown (copyable).
    pub markdown: String,
}

// =============================================================================================
// Experiment stages, stopping a worker
// =============================================================================================

/// Stage names of [`ExpStage`] (both lanes; the objective lane's build kernel is `full`, its
/// verification `score`).
pub mod stages {
    pub const WORKER: &str = "worker";
    pub const LINT: &str = "lint";
    pub const SMOKE: &str = "smoke";
    pub const FULL: &str = "full";
    pub const SCORE: &str = "score";
    pub const AUDIT: &str = "audit";
    pub const APPLIED: &str = "applied";
    pub const ALL: &[&str] = &[WORKER, LINT, SMOKE, FULL, SCORE, AUDIT, APPLIED];
    pub const STARTED: &str = "started";
    pub const DONE: &str = "done";
    pub const FAILED: &str = "failed";
}

/// One stage transition (`exp.stage` event data, one row of `exp.stages`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ExpStage {
    #[serde(default)]
    pub slug: String,
    pub exp: String,
    /// worker | lint | smoke | full | score | audit | applied
    pub stage: String,
    /// started | done | failed
    pub status: String,
    pub ts: String,
    /// A short note: the holdout, the failure, "debug round 2", "stopped by you", ...
    #[serde(default)]
    pub detail: String,
    /// holdout | objective
    #[serde(default)]
    pub lane: String,
    /// Reconstructed from the event log (experiments from before stage events were kept).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub derived: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ExpStages {
    pub slug: String,
    pub exp: String,
    /// Oldest first.
    pub stages: Vec<ExpStage>,
    /// The stage started and not yet done or failed, if any.
    #[serde(default)]
    pub current: Option<String>,
}

/// `stages.funnel`: how many experiments reached each stage and where they stopped
/// (docs/app-visual.md (b), M7), from `stages.jsonl`. Cached on that file.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Funnel {
    pub slug: String,
    /// Experiments with a recorded timeline (older ones have none: `experiments` minus this).
    pub tracked: u32,
    pub experiments: u32,
    /// In pipeline order.
    pub stages: Vec<FunnelStage>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FunnelStage {
    /// The stage name of [`stages`].
    pub stage: String,
    /// The label for this competition ("Build" for an exact-objective `full`).
    pub label: String,
    /// Experiments that started this stage.
    pub reached: u32,
    /// Of those, the ones that failed here (their last failure).
    pub stopped: u32,
    /// In this stage right now.
    pub running: u32,
    /// The most common stop details, with counts (at most 3).
    #[serde(default)]
    pub reasons: Vec<(String, u32)>,
}

/// `worker.stop`: SIGINT a running loop worker. `exp` stops an experiment's worker (the
/// experiment is recorded as stopped by the user; its idea is requeued when `requeue`, else
/// dropped); `role` stops the newest live run of a role (strategist, auditor, researcher).
/// Needs `confirm: true` (answers needs_confirmation first).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WorkerStopParams {
    pub slug: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exp: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub requeue: bool,
    #[serde(flatten)]
    pub m: Mutation,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WorkerStopped {
    pub ok: bool,
    pub slug: String,
    /// The run that was signalled (`e0007/r1`, `strategist-…`).
    pub run: String,
    /// The worker's systemd scope.
    pub unit: String,
    pub role: String,
    #[serde(default)]
    pub exp: Option<String>,
    #[serde(default)]
    pub idea: Option<String>,
    #[serde(default)]
    pub requeue: bool,
}

/// `exp.stop`: stop a running experiment at any stage. Its worker is stopped, its open kernel
/// rows are closed, its lane is freed, no ledger row is written and its idea is requeued (never
/// counted against it). Needs `confirm: true` (answers needs_confirmation first). An experiment
/// that is not running is a no-op: `stopped: false` and `message` says why (no confirmation).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ExpStopParams {
    pub slug: String,
    pub exp: String,
    #[serde(flatten)]
    pub m: Mutation,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ExpStopped {
    pub ok: bool,
    pub slug: String,
    pub exp: String,
    /// False when there was nothing to stop.
    pub stopped: bool,
    /// The stage it was in ("worker", "smoke", "full", "build", "verify", …).
    #[serde(default)]
    pub stage: Option<String>,
    #[serde(default)]
    pub idea: Option<String>,
    /// The idea went back to the queue.
    #[serde(default)]
    pub requeued: bool,
    /// One plain line for the user.
    #[serde(default)]
    pub message: String,
}

// =============================================================================================
// Research lane
// =============================================================================================

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ResearchParams {
    pub slug: String,
    /// questions: closed and expired ones too. papers/claims: ignored.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub all: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ResearchQuestion {
    pub id: String,
    pub ts: String,
    pub question: String,
    /// The queued idea id or "plan" it informs.
    pub hook: String,
    #[serde(default)]
    pub kill_by: Option<String>,
    /// onboarding | ask | trap | sweep
    pub trigger: String,
    /// open | answered | closed | expired
    pub status: String,
    /// user | strategist | harness
    #[serde(default)]
    pub asked_by: String,
    #[serde(default)]
    pub empties: u32,
    #[serde(default)]
    pub runs: u32,
    /// Ideas it produced and `outcome:<contract result>` lines.
    #[serde(default)]
    pub outcome: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ResearchQuestions {
    pub questions: Vec<ResearchQuestion>,
    pub open: u32,
    /// Open questions allowed at once.
    pub max_open: u32,
    pub enabled: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ResearchPaper {
    /// Canonical id (`arXiv:2106.01342`, ...); existence verified when recorded.
    pub id: String,
    #[serde(default)]
    pub version: Option<u32>,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub method: String,
    /// `{gain, metric, setting, quote, section}` (the quote is a substring of the cached section).
    #[serde(default)]
    pub claim: Value,
    /// A | B | C | D
    #[serde(default)]
    pub strength: String,
    /// `{compute, rules, data, metric, family, phase}`.
    #[serde(default)]
    pub applicability: Value,
    /// candidate | adopted | rejected | tombstoned (as recorded).
    pub status: String,
    /// As briefs see it now (stale applicability, superseded versions).
    #[serde(default)]
    pub effective_status: String,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub question: Option<String>,
    #[serde(default)]
    pub code: Option<String>,
    /// Our measured Δ for this paper (supersedes the claimed gain): `e0012 Δ +0.004`.
    #[serde(default)]
    pub measured: Option<String>,
    pub ts: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ResearchPapers {
    pub papers: Vec<ResearchPaper>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ResearchClaim {
    pub id: String,
    /// observation | inference
    pub kind: String,
    pub text: String,
    #[serde(default)]
    pub paper: Option<String>,
    #[serde(default)]
    pub section: Option<String>,
    #[serde(default)]
    pub quote: Option<String>,
    #[serde(default)]
    pub topic: Option<u64>,
    #[serde(default)]
    pub exp: Option<String>,
    #[serde(default)]
    pub derives_from: Vec<String>,
    #[serde(default)]
    pub question: Option<String>,
    pub ts: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ResearchClaims {
    pub claims: Vec<ResearchClaim>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ResearchSourceStats {
    pub source: String,
    pub ideas: u32,
    pub experiments: u32,
    pub scored: u32,
    pub promoted: u32,
    /// promoted / scored (None when nothing scored).
    #[serde(default)]
    pub hit_rate: Option<f64>,
    pub accepted_delta: f64,
}

/// `research.report`: the payoff report (`hk research <slug>`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ResearchReport {
    pub slug: String,
    pub enabled: bool,
    pub runs: u32,
    #[serde(default)]
    pub runs_by_outcome: BTreeMap<String, u32>,
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub cost_usd: f64,
    /// Fraction of the five-hour window research runs used.
    pub five_hour_used: f64,
    pub questions_open: u32,
    pub questions_closed: u32,
    pub papers: u32,
    pub claims: u32,
    /// research, strategist, auditor, user, harness.
    pub by_source: Vec<ResearchSourceStats>,
    /// "lane on" / "lane off": experiments dispatched while the lane was on or off.
    pub ab: Vec<ResearchSourceStats>,
    /// question → ideas → experiments → Δ, one line per question.
    pub attribution: Vec<String>,
    /// When the lane was switched on or off: (ts, on).
    #[serde(default)]
    pub toggles: Vec<(String, bool)>,
    /// The report as text (copyable).
    pub text: String,
}

/// `research.ask`: the user's own research question. Same caps as the strategist's
/// `research_ask`: a decision hook (a queued idea id or "plan"), at most 3 open questions, no
/// near-duplicates, `kill_by` within 14 days (default 3 days).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ResearchAskParams {
    pub slug: String,
    pub question: String,
    pub decision_hook: String,
    /// RFC 3339 or YYYY-MM-DD.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kill_by: Option<String>,
    #[serde(flatten)]
    pub m: Mutation,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ResearchAsked {
    pub question: ResearchQuestion,
}

/// `research.toggle`: the lane on or off for one competition (kept for the A/B report).
/// Turning it on raises spend: needs `confirm: true`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ResearchToggleParams {
    pub slug: String,
    pub on: bool,
    #[serde(flatten)]
    pub m: Mutation,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ResearchToggled {
    pub slug: String,
    pub enabled: bool,
    /// The lane state's revision.
    pub rev: String,
}

// =============================================================================================
// GPU ledger, code-competition packages, CV scheme
// =============================================================================================

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GpuQuotaView {
    pub total_h: f64,
    pub used_h: f64,
    pub remaining_h: f64,
    pub refresh_at: String,
}

/// One competition's GPU week.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GpuCompUse {
    pub slug: String,
    /// The kickoff number (`gpu_hours_week`).
    pub cap_h: f64,
    /// After scaling every cap to the pool (ensemble/endgame competitions count double).
    pub effective_cap_h: f64,
    /// Settled (billed) hours this week.
    pub used_h: f64,
    /// Open reservations (pushed, not yet settled).
    pub open_h: f64,
    /// Of `used_h`, package rehearsals (code competitions).
    #[serde(default)]
    pub package_h: f64,
    /// Code competitions: the weekly package reserve.
    #[serde(default)]
    pub package_reserve_h: Option<f64>,
    /// What the pacing line allows by now: cap × min(1, 1.5 × share of the week gone).
    #[serde(default)]
    pub pace_allowed_h: Option<f64>,
    /// effective cap − used − open.
    pub remaining_h: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GpuMultiplier {
    pub accel: String,
    /// Billed hours per wall-clock hour (learned from `kaggle quota`; 1.0 until learned).
    pub multiplier: f64,
    pub samples: u32,
}

/// One row of `gpu_ledger.jsonl` (reserve | settle | cancel).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GpuLedgerRow {
    pub ts: String,
    pub kind: String,
    pub comp: String,
    pub exp: String,
    #[serde(default)]
    pub kref: Option<String>,
    pub accel: String,
    #[serde(default)]
    pub reserved_h: f64,
    #[serde(default)]
    pub used_h: Option<f64>,
    #[serde(default)]
    pub elapsed_h: Option<f64>,
    /// train | package
    #[serde(default)]
    pub purpose: String,
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GpuLedgerParams {
    /// One competition (default: every one).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
}

/// `gpu.ledger`: the weekly GPU ledger shared by every competition. Quota numbers are the last
/// `kaggle quota` the service read (never fetched by this call).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GpuLedger {
    #[serde(default)]
    pub quota: Option<GpuQuotaView>,
    /// When `quota` was read.
    #[serde(default)]
    pub quota_at: Option<String>,
    /// The week resets at the quota's refresh time.
    #[serde(default)]
    pub week_start: Option<String>,
    #[serde(default)]
    pub resets_at: Option<String>,
    /// Share of the week gone (0..1).
    #[serde(default)]
    pub share_elapsed: Option<f64>,
    /// Weekly hours left to the user (`gpu.json`).
    pub user_reserve_h: f64,
    /// Kaggle's weekly total − the user's reserve.
    #[serde(default)]
    pub pool_h: Option<f64>,
    /// Kaggle's remaining hours − every open reservation.
    #[serde(default)]
    pub pool_remaining_h: Option<f64>,
    pub comps: Vec<GpuCompUse>,
    pub multipliers: Vec<GpuMultiplier>,
    /// This week's rows (of `slug` when given), oldest first.
    pub rows: Vec<GpuLedgerRow>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PackageMember {
    pub exp: String,
    pub weight: f64,
}

/// One package job (`jobs/<exp>/package.json`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PackageJob {
    pub exp: String,
    /// wheels | push | rehearse | submit | poll | done | failed
    pub stage: String,
    /// The training experiments it ships (a blend: several, with weights).
    #[serde(default)]
    pub members: Vec<PackageMember>,
    #[serde(default)]
    pub blend: String,
    #[serde(default)]
    pub via: String,
    #[serde(default)]
    pub package_sha: Option<String>,
    #[serde(default)]
    pub kref: Option<String>,
    #[serde(default)]
    pub version: Option<u32>,
    #[serde(default)]
    pub wheels: Vec<String>,
    /// The rehearsal report (`HK_PACKAGE`: projected_s, peak_ram_mb, output_valid, messy, errors).
    #[serde(default)]
    pub rehearsal: Option<Value>,
    /// Why the rehearsal gate refused it (empty = passed or not rehearsed yet).
    #[serde(default)]
    pub gate: Vec<String>,
    /// Projected runtime (s, scaled) and the rerun hardware's limit (s).
    #[serde(default)]
    pub projected_s: Option<f64>,
    #[serde(default)]
    pub limit_s: Option<f64>,
    #[serde(default)]
    pub peak_ram_mb: Option<f64>,
    #[serde(default)]
    pub ram_limit_mb: Option<f64>,
    /// Messy-input checks: name → "ok" or the problem.
    #[serde(default)]
    pub messy: BTreeMap<String, String>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub submitted_at: Option<String>,
    #[serde(default)]
    pub lb: Option<f64>,
    #[serde(default)]
    pub failure: Option<String>,
    /// timeout | exceeded_compute | threw_exception | scoring_error | other
    #[serde(default)]
    pub failure_class: Option<String>,
    #[serde(default)]
    pub started: Option<String>,
}

/// The governor's record of one package hash.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PackageSubmission {
    pub sha: String,
    pub exp: String,
    pub submitted: u32,
    pub failures: u32,
    pub classes: Vec<String>,
    #[serde(default)]
    pub scored: Option<f64>,
    #[serde(default)]
    pub projected_s: Option<f64>,
    #[serde(default)]
    pub blocked_projected_s: Option<f64>,
    #[serde(default)]
    pub tombstoned: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PackageGovernor {
    /// Runtime projections are scaled by this (×1.25 per timeout).
    pub runtime_scale: f64,
    /// The one pending code submission (package hash).
    #[serde(default)]
    pub pending: Option<String>,
    pub submitted: u32,
    pub failed: u32,
    pub scored: u32,
    /// Messy-input harshness per experiment (raised after an exception).
    #[serde(default)]
    pub harsh: BTreeMap<String, u32>,
}

/// `package.status`: a code competition's package state (`code: None` for other competitions).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PackageStatus {
    pub slug: String,
    /// The Code Requirements contract (`Comp.code`, with `quotes`).
    #[serde(default)]
    pub code: Option<Value>,
    /// Contract problems (missing quotes, internet on, unknown hidden rows, ...).
    #[serde(default)]
    pub problems: Vec<String>,
    /// Newest first.
    pub jobs: Vec<PackageJob>,
    pub submissions: Vec<PackageSubmission>,
    pub governor: PackageGovernor,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CvEpoch {
    pub epoch: u32,
    #[serde(default)]
    pub split_sha: Option<String>,
    #[serde(default)]
    pub scheme: Option<String>,
    /// When its split was made.
    #[serde(default)]
    pub ts: Option<String>,
    #[serde(default)]
    pub holdout_rows: Option<u64>,
    #[serde(default)]
    pub experiments: u32,
    #[serde(default)]
    pub current: bool,
}

/// `cv.status`: the CV scheme in force, its split epochs and any pending change.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CvStatus {
    pub slug: String,
    /// The scheme spec (`Comp.cv`, else the default): scheme, time_col, group_col, gap, ...
    pub scheme: Value,
    /// Whether `scheme` was set explicitly (else the default for the task).
    pub explicit: bool,
    pub epoch: u32,
    pub epochs: Vec<CvEpoch>,
    /// Probe's adversarial validation AUC (train vs test) and the mimic scores per candidate.
    #[serde(default)]
    pub adversarial_auc: Option<f64>,
    #[serde(default)]
    pub mimic: BTreeMap<String, f64>,
    /// An approved change waiting for the lanes to drain.
    #[serde(default)]
    pub pending: Option<Value>,
    #[serde(default)]
    pub pending_gate: Option<String>,
    /// An open `cv_change` gate (never auto-applies): `{id, summary, from, to, why, by}`.
    #[serde(default)]
    pub proposed: Option<Value>,
    pub draining: bool,
}

// =============================================================================================
// Transcripts, runs, events log
// =============================================================================================

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RunInfo {
    /// `e0004/r0`, `strategist-20261128-060812`, ...
    pub run: String,
    /// experimenter | strategist | auditor | ...
    pub role: String,
    #[serde(default)]
    pub exp: Option<String>,
    pub bytes: u64,
    pub modified: String,
    /// Written to within the last minute.
    pub live: bool,
    /// The first timestamp in the transcript (else the run directory's time).
    #[serde(default)]
    pub started: Option<String>,
    /// When the run ended (its `result` line was written); None while it runs or if it died
    /// without one (then `modified` is the last sign of life).
    #[serde(default)]
    pub ended: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RunsList {
    pub runs: Vec<RunInfo>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TranscriptParams {
    pub slug: String,
    /// The run (`e0004/r1`, `strategist-…`). Empty or `latest`: the newest run matching `exp`
    /// and/or `role`.
    #[serde(default)]
    pub run: String,
    /// Run selector: the newest run of this experiment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exp: Option<String>,
    /// Run selector: the newest run of this role (experimenter | strategist | auditor | ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// Read forward from this byte offset (default 0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u64>,
    /// Read backward: the items that end before this byte offset (older items on demand).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

/// One normalized transcript item. `id` is `<line byte offset>:<block index>`, stable for the
/// life of the file.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TranscriptItem {
    pub id: String,
    /// Byte offset of the line it came from.
    pub offset: u64,
    /// When it was written: the stream-json line's `timestamp`; lines without one (init,
    /// result, ...) take the nearest earlier one (else the next one, else the run's start).
    #[serde(default)]
    pub ts: Option<String>,
    #[serde(flatten)]
    pub body: ItemBody,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ItemBody {
    /// Session start: model, tools.
    Init { model: String, #[serde(default)] tools: u32 },
    /// The worker's prose (markdown).
    Text { role: String, text: String },
    /// Thinking. `text` is empty when the model's thinking is not shown (Opus 5.5 under Claude
    /// Code); `ms` is how long it thought, when the line says.
    Thinking { text: String, #[serde(default, skip_serializing_if = "Option::is_none")] ms: Option<u64> },
    /// A tool call: one line (`summary`) and its input, capped (`input`, ≤ 30 lines / 2 KB;
    /// `input_more`: there is more, see `transcript.line`).
    ToolCall {
        tool_use_id: String,
        name: String,
        summary: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        input: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        input_more: bool,
    },
    /// Its result: first lines (`summary`), the text capped like the input (`text`, `more`) and
    /// the full size.
    ToolResult {
        tool_use_id: String,
        is_error: bool,
        summary: String,
        bytes: u64,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        text: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        more: bool,
    },
    /// The run's end.
    Result { subtype: String, is_error: bool, #[serde(default)] turns: Option<u32>, #[serde(default)] cost_usd: Option<f64>, #[serde(default)] duration_ms: Option<u64>, #[serde(default)] text: String },
    /// Anything else worth a line (errors, compaction, rate limit rejections).
    Note { text: String },
    /// A kind this client does not know (a newer service): skipped.
    #[serde(other)]
    Unknown,
}

impl Default for ItemBody {
    fn default() -> Self {
        ItemBody::Note { text: String::new() }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TranscriptPage {
    pub slug: String,
    pub run: String,
    pub items: Vec<TranscriptItem>,
    /// Byte offset just after the last complete line read (resume cursor; equals `before`'s
    /// start for a backward read).
    pub next_offset: u64,
    /// For backward reads: the offset of the first line returned (pass as `before` again).
    #[serde(default)]
    pub prev_offset: Option<u64>,
    /// Current file size.
    pub size: u64,
    pub eof: bool,
    /// The run's usage and status (None from older services).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stats: Option<RunStats>,
}

/// What the run is doing between items: thinking (Claude Code's running estimate of the
/// thinking tokens), or waiting on a tool (its heartbeat).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Pulse {
    /// "thinking" | "tool"
    pub kind: String,
    /// Thinking: estimated tokens so far in this message, rounded to 1,000.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<u64>,
    /// Tool: its name and seconds running (from the heartbeat).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secs: Option<u64>,
}

/// A run's model, engine, context and token usage, from its transcript (and `run.json`,
/// `limits.txt` in the run directory). Live figures are the latest message's; once the run's
/// `result` line is written, totals are the result's (`final_totals`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RunStats {
    #[serde(default)]
    pub model: String,
    /// low | medium | high ... (None for runs started before run.json existed)
    #[serde(default)]
    pub effort: Option<String>,
    /// "own" | "claude"
    #[serde(default)]
    pub engine: Option<String>,
    #[serde(default)]
    pub role: String,
    /// The model's context window (the result's, else run.json's, else 1M).
    #[serde(default)]
    pub context_window: u64,
    /// The harness's session ceiling for the role (a fresh session starts past it).
    #[serde(default)]
    pub context_ceiling: u64,
    /// Input + cache tokens of the newest request: the context in use.
    #[serde(default)]
    pub context_tokens: u64,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    /// `output_tokens` is an estimate (a running run: thinking estimates + message starts).
    #[serde(default)]
    pub output_estimated: bool,
    #[serde(default)]
    pub cache_read: u64,
    #[serde(default)]
    pub cache_write: u64,
    /// Model requests (assistant messages), or the result's `num_turns`.
    #[serde(default)]
    pub turns: u32,
    #[serde(default)]
    pub tool_calls: u32,
    #[serde(default)]
    pub tool_errors: u32,
    #[serde(default)]
    pub started: Option<String>,
    /// When the result line was written (None while running or if it died without one).
    #[serde(default)]
    pub ended: Option<String>,
    #[serde(default)]
    pub final_totals: bool,
    #[serde(default)]
    pub cost_usd: Option<f64>,
    /// The run's duration from its result line.
    #[serde(default)]
    pub duration_ms: Option<u64>,
    /// `limits.txt`, as written (the jail's limits; the own engine's closing line).
    #[serde(default)]
    pub limits: String,
    /// What it is doing now (None: an item came last, or the run ended).
    #[serde(default)]
    pub pulse: Option<Pulse>,
}

/// `transcript.line`: the full input or result of one tool call ("Show more").
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TranscriptLineParams {
    pub slug: String,
    pub run: String,
    /// The item's line offset (`TranscriptItem.offset`).
    pub offset: u64,
    /// The tool_use_id of the call or result on that line.
    pub tool_use_id: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TranscriptLine {
    pub tool_use_id: String,
    /// The call's input (formatted) or the result's text, up to 1 MB.
    pub text: String,
    /// Cut at 1 MB.
    #[serde(default)]
    pub truncated: bool,
}

/// `data` of a `transcript.item` event.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TranscriptEvent {
    pub run: String,
    pub next_offset: u64,
    pub items: Vec<TranscriptItem>,
    /// The run's stats after these lines (sent when they changed; items may then be empty).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stats: Option<RunStats>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EventsQueryParams {
    /// One competition (default: every one).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    /// Any of these kinds.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kinds: Vec<String>,
    /// Case-insensitive substring of the kind or the data.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LogEvent {
    pub slug: String,
    pub ts: String,
    pub kind: String,
    #[serde(default)]
    pub data: Value,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EventsPage {
    /// Newest first.
    pub events: Vec<LogEvent>,
    pub total: usize,
    #[serde(default)]
    pub next_cursor: Option<String>,
}

// =============================================================================================
// Actions (the competition view's Actions menu): long ops
// =============================================================================================

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ActParams {
    pub slug: String,
    /// step: the idea text. strategist: the reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idea: Option<String>,
    /// rerun / audit / submit / lb: the experiment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exp: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// exact_objective step: the target task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// strategist: diverge.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub diverge: bool,
    /// Run even though the competition is paused (step, rerun, strategist, audit, reconcile,
    /// split refuse a paused competition otherwise).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub force: bool,
    #[serde(flatten)]
    pub m: Mutation,
    #[serde(flatten)]
    pub long: LongOpts,
}

// =============================================================================================
// Kaggle: jobs, quota, objective
// =============================================================================================

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct JobsParams {
    pub slug: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exp: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct JobsList {
    /// Newest first: `{ts, exp, kind, kernel_ref, status, elapsed_s, accel}`.
    pub jobs: Vec<Value>,
    /// Pending kernels the harness is waiting on.
    #[serde(default)]
    pub pending: Vec<Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Quota {
    /// As `kaggle quota --format json` reports it.
    pub quota: Value,
    /// GPU hours/week the competition is allowed (kickoff), when known.
    #[serde(default)]
    pub sessions: Value,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ObjectiveParams {
    pub slug: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// run: the solution source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub solution: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idea: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exp: Option<String>,
    /// ingest: public notebook refs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top: Option<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tasks: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub kaggle: bool,
    /// mirror: copy from this directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(flatten)]
    pub m: Mutation,
    #[serde(flatten)]
    pub long: LongOpts,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ObjectiveStatus {
    pub goal_block: String,
    /// `{exp, task, stage}`.
    pub in_flight: Vec<Value>,
    /// Shared tools (`<ws>/lib.json`), by name.
    #[serde(default)]
    pub lib: Vec<LibTool>,
    /// Recent dead ends: active worker tombstones, newest first.
    #[serde(default)]
    pub dead_ends: Vec<DeadEnd>,
    /// Claude spend so far (`<ws>/tokens_rollup.json`), one line; None before the first charge.
    #[serde(default)]
    pub spend: Option<String>,
}

/// A shared module workers import (`from lib import <name>`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LibTool {
    pub name: String,
    pub about: String,
    /// The experiment that shared it.
    pub exp: String,
}

/// A claim a worker ruled out (a tombstone with source "worker").
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DeadEnd {
    pub claim: String,
    /// The experiment that measured it (the tombstone's first evidence entry).
    #[serde(default)]
    pub exp: String,
    pub ts: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BankRow {
    pub task: String,
    pub sha256: String,
    pub cost_score: f64,
    #[serde(default)]
    pub ratio: Option<f64>,
    #[serde(default)]
    pub cost_audit_worst: Option<f64>,
    pub salts_passed: u32,
    pub salts_total: u32,
    pub status: String,
    pub source: String,
    pub licence: String,
    pub champion: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Bank {
    pub rows: Vec<BankRow>,
    pub overall: f64,
}

// =============================================================================================
// Git
// =============================================================================================

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GitStatus {
    pub linked: bool,
    #[serde(default)]
    pub remote: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub prefix: Option<String>,
    #[serde(default)]
    pub push_every_min: Option<u32>,
    #[serde(default)]
    pub last_push: Option<Value>,
    /// Newest first: `{sha, message, exp?, ts?}`.
    #[serde(default)]
    pub commits: Vec<Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GitLinkParams {
    pub slug: String,
    /// owner/name or URL of a private GitHub repo.
    pub remote: String,
    #[serde(flatten)]
    pub m: Mutation,
    #[serde(flatten)]
    pub long: LongOpts,
}

// =============================================================================================
// Limits, usage, tokens
// =============================================================================================

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Limits {
    pub cpus: f64,
    pub memory_gb: f64,
    pub gpu: bool,
    #[serde(default)]
    pub gpu_mem_mb: Option<u64>,
    pub tasks: u32,
    pub work_disk_gb: f64,
    pub tmp_mb: u64,
}

/// A partial [`Limits`] (unset fields keep their value).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LimitsPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpus: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_gb: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu: Option<bool>,
    /// Some(None) (JSON null) = no VRAM cap.
    #[serde(default, deserialize_with = "double_opt", skip_serializing_if = "Option::is_none")]
    pub gpu_mem_mb: Option<Option<u64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tasks: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_disk_gb: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tmp_mb: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LimitsWindow {
    pub name: String,
    /// mon..sun; empty = every day.
    #[serde(default)]
    pub days: Vec<String>,
    /// Local HH:MM (may cross midnight).
    pub start: String,
    pub end: String,
    pub limits: Limits,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LimitsOverride {
    #[serde(default)]
    pub profile: Option<String>,
    pub limits: Limits,
    pub expires_at: String,
    pub set_via: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LimitsView {
    pub default: Limits,
    pub windows: Vec<LimitsWindow>,
    #[serde(default)]
    pub override_: Option<LimitsOverride>,
    /// The on-battery profile (derived when not set); None when off.
    #[serde(default)]
    pub battery: Option<Limits>,
    pub battery_derived: bool,
    pub battery_off: bool,
    pub on_battery: bool,
    /// The profile in force now and its limits.
    pub active_name: String,
    pub active: Limits,
    /// One-line description of `active`.
    pub active_text: String,
    pub rev: String,
    /// The adaptive controller now (the app's "Throttled: you're busy" line on connect;
    /// `limits.adaptive` events keep it current). None from older services.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adaptive: Option<AdaptiveStatus>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LimitsSetParams {
    pub limits: LimitsPatch,
    #[serde(flatten)]
    pub m: Mutation,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WindowUpsertParams {
    pub name: String,
    /// "mon-fri", "sat,sun", "all", or the list form.
    #[serde(default)]
    pub days: Vec<String>,
    pub start: String,
    pub end: String,
    /// Unset fields inherit the default profile.
    #[serde(default)]
    pub limits: LimitsPatch,
    #[serde(flatten)]
    pub m: Mutation,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WindowRmParams {
    pub name: String,
    #[serde(flatten)]
    pub m: Mutation,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OverrideParams {
    /// Copy this profile ("default" or a window name) ...
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// ... or these limits over the active ones.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<LimitsPatch>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    /// Alternative to `expires_at` (default 2 h).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub for_s: Option<u64>,
    /// End the override instead.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub clear: bool,
    #[serde(flatten)]
    pub m: Mutation,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BatteryParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<LimitsPatch>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub off: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub derived: bool,
    #[serde(flatten)]
    pub m: Mutation,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ScopeUsage {
    pub unit: String,
    pub cpu_s: f64,
    pub memory_gb: f64,
    pub procs: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LimitsStatus {
    pub scopes: Vec<ScopeUsage>,
    /// The adaptive controller (docs/adaptive-compute.md Part B). None from older services.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adaptive: Option<AdaptiveStatus>,
    /// Harness home size and free disk on its filesystem, bytes.
    #[serde(default)]
    pub home_bytes: u64,
    #[serde(default)]
    pub disk_free_bytes: u64,
}

/// What the adaptive controller is doing: levels, why, and the effective caps (≤ the profile).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AdaptiveStatus {
    pub enabled: bool,
    /// Local workers run or wait (the controller samples only then).
    pub active: bool,
    /// "C0 normal" .. "C3 saturated".
    pub cpu_level: String,
    /// "M0 normal" .. "M3 emergency".
    pub mem_level: String,
    /// New local runs start without the GPU (the user is using it).
    pub gpu_held: bool,
    pub reason: String,
    /// RFC 3339, when the current levels began.
    #[serde(default)]
    pub since: Option<String>,
    /// The caps in force now for the whole harness (≤ the ceiling on every axis).
    pub effective: Limits,
    /// The profile that is the ceiling.
    pub ceiling_name: String,
    /// Non-harness logical CPUs in use.
    pub user_cores: f64,
    pub mem_avail_gb: f64,
    /// Share of time the user's apps stalled on memory, percent.
    pub user_mem_psi: f64,
    pub held_admissions: u32,
    pub evictions_1h: u32,
    /// Scopes being evicted right now (frozen for milliseconds, then stopped).
    #[serde(default)]
    pub frozen: Vec<String>,
    /// The banner line ("Throttled: you're busy. ..."), empty when there is nothing to say.
    #[serde(default)]
    pub line: String,
    #[serde(default)]
    pub local_jobs: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageCfg {
    pub seven_day_share: f64,
    pub five_hour_cap: f64,
    #[serde(default)]
    pub floor: f64,
    #[serde(default)]
    pub windows: Vec<Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageReading {
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub five_hour: Option<f64>,
    #[serde(default)]
    pub seven_day: Option<f64>,
    #[serde(default)]
    pub resets_at: Option<i64>,
    #[serde(default)]
    pub seven_day_resets_at: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageView {
    pub cfg: UsageCfg,
    #[serde(default)]
    pub reading: Option<UsageReading>,
    /// The pacing decision in words.
    #[serde(default)]
    pub decision: Option<String>,
    pub rev: String,
    /// When the account-wide reading was taken (RFC 3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reading_ts: Option<String>,
    /// Set while dispatch is stopped because extra usage (overage) was billed (G07): when it
    /// happened. Cleared by `usage.set {clear_overage: true}`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overage_stop: Option<String>,
    /// The reading describes a window that has already reset: its numbers are out of date.
    #[serde(default)]
    pub stale: bool,
    /// Where the reading came from: "get_usage" (a live check) or the role whose run reported it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// The last live check's error, if it failed (the older reading stays).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageSetParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seven_day_share: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub five_hour_cap: Option<f64>,
    /// Clear the overage stop (G07) after turning extra usage off in the Claude account.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub clear_overage: bool,
    #[serde(flatten)]
    pub m: Mutation,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TokensParams {
    pub slug: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub save_baseline: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub check: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TokensReport {
    /// Per role and per run, as `hk tokens --json` prints it.
    pub report: Value,
    pub text: String,
    #[serde(default)]
    pub baseline_saved: bool,
    /// check: None = not asked; Some([]) = ok; else the regressions.
    #[serde(default)]
    pub regressions: Option<Vec<String>>,
}

// =============================================================================================
// Colab
// =============================================================================================

/// `colab.status`: the Colab lane's config, this month's compute units and the harness VMs.
/// Read from files only (never `colab usage`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ColabStatus {
    pub enabled: bool,
    pub monthly_cap_cu: f64,
    pub user_reserve_cu: f64,
    /// Settled charges plus open reservations, this calendar month (UTC).
    pub month_used_cu: f64,
    pub max_vms: usize,
    pub max_accel_vms: usize,
    /// CU per hour by machine key (the user's overrides of the built-in table).
    #[serde(default)]
    pub rates: std::collections::BTreeMap<String, f64>,
    /// Why the lane is blocked (`colab/blocked.json`), if it is.
    #[serde(default)]
    pub blocked: Option<String>,
    /// Harness VMs reserved, starting or running.
    #[serde(default)]
    pub jobs: Vec<ColabJob>,
    /// Revision of colab.json (`expect_rev` of `colab.set_enabled`).
    #[serde(default)]
    pub rev: String,
}

/// A harness VM on Colab.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ColabJob {
    pub session: String,
    #[serde(default)]
    pub slug: String,
    pub exp: String,
    /// "cpu-hm", "T4", "A100-hm", ...
    pub machine: String,
    /// reserved | assigning | assigned | launched
    pub phase: String,
    pub reserve_cu: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ColabSetParams {
    pub enabled: bool,
    #[serde(flatten)]
    pub m: Mutation,
}

// =============================================================================================
// Slack and secrets
// =============================================================================================

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SecretInfo {
    pub set: bool,
    /// First 8 hex chars of sha256(secret).
    #[serde(default)]
    pub fingerprint: Option<String>,
    /// "…abcd"
    #[serde(default)]
    pub last4: Option<String>,
    #[serde(default)]
    pub detail: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SlackSettings {
    #[serde(default)]
    pub channel: String,
    #[serde(default)]
    pub user: String,
    #[serde(default)]
    pub team_id: Option<String>,
    #[serde(default)]
    pub app_id: Option<String>,
    /// "22:00-07:00"
    #[serde(default)]
    pub quiet: Option<String>,
    #[serde(default)]
    pub digest_time: String,
    #[serde(default)]
    pub socket_ready: bool,
    #[serde(default)]
    pub configured: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SecretsStatus {
    pub slack_bot: SecretInfo,
    pub slack_app: SecretInfo,
    /// kaggle.json; `detail` holds the username.
    pub kaggle: SecretInfo,
    pub slack: SlackSettings,
    /// Optional Semantic Scholar API key (research lane); unset = the shared unauthenticated pool.
    #[serde(default)]
    pub semantic_scholar: SecretInfo,
}

/// Names `secrets.set` takes.
pub mod secret_names {
    /// xoxb-...
    pub const SLACK_BOT: &str = "slack_bot";
    /// xapp-...
    pub const SLACK_APP: &str = "slack_app";
    /// The contents of kaggle.json (`{"username": ..., "key": ...}`).
    pub const KAGGLE_JSON: &str = "kaggle_json";
    /// A Semantic Scholar API key (optional; empty clears it).
    pub const SEMANTIC_SCHOLAR: &str = "semantic_scholar";
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SecretSetParams {
    pub name: String,
    /// The secret. Never echoed; empty clears it (Slack app token only).
    pub value: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SlackConfigParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    /// "22:00-07:00", or "none".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest_time: Option<String>,
}

/// Desktop notification level (`notify.settings.*`). Slack keeps its own levels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DesktopNotify {
    /// Only what needs you.
    #[serde(rename = "pings")]
    Pings,
    /// Pings and posts (champion, leaderboard score, plan applied, phase change).
    #[default]
    #[serde(rename = "pings+posts")]
    PingsPosts,
    #[serde(rename = "off")]
    Off,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum NotifySound {
    #[serde(rename = "off")]
    Off,
    #[default]
    #[serde(rename = "soft")]
    Soft,
}

/// `notify.settings.get|set`. Quiet hours are shared with Slack: posts are held (Slack) or
/// dropped (desktop) inside them; pings always get through.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NotifySettings {
    pub desktop: DesktopNotify,
    pub sound: NotifySound,
    /// "22:00-07:00"; None = no quiet hours.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet: Option<String>,
    pub rev: String,
    /// `notify.away_only` (G47): hold non-urgent Slack posts while the app is in use.
    #[serde(default = "yes")]
    pub away_only: bool,
}

fn yes() -> bool {
    true
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NotifySettingsSetParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop: Option<DesktopNotify>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sound: Option<NotifySound>,
    /// "22:00-07:00", or "none" / "" to clear.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub away_only: Option<bool>,
    #[serde(flatten)]
    pub m: Mutation,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    /// The Slack app manifest (YAML) to paste at api.slack.com/apps.
    pub manifest: String,
}

// =============================================================================================
// Misc
// =============================================================================================

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DebugContextParams {
    pub slug: String,
    /// experimenter
    #[serde(default = "d_role")]
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idea: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
}

fn d_role() -> String {
    "experimenter".into()
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DebugContext {
    pub system_prompt: String,
    pub brief: String,
    pub command: String,
    pub approx_tokens: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PyInfo {
    #[serde(default)]
    pub python: Option<String>,
    #[serde(default)]
    pub binds: Vec<(String, String)>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PySetupParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(flatten)]
    pub long: LongOpts,
}

/// A field that is absent (None), null (Some(None)) or set (Some(Some(v))).
fn double_opt<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Option<Option<T>>, D::Error> {
    Ok(Some(Option::deserialize(d)?))
}

/// Helpers for clients.
impl Response {
    pub fn ok(id: Value, result: Value) -> Response {
        Response { jsonrpc: v2(), id, result: Some(result), error: None }
    }
    pub fn err(id: Value, code: i64, message: impl Into<String>, data: Option<Value>) -> Response {
        Response { jsonrpc: v2(), id, result: None, error: Some(RpcError { code, message: message.into(), data }) }
    }
}

#[cfg(test)]
mod tests;
