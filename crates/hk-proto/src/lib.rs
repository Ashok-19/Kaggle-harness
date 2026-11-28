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
    /// Control: `resync_required` (the client's queue overflowed or `since_seq` is too old).
    pub const STREAM: &str = "stream";
    pub const ALL: &[&str] = &[SERVICE, COMP, GATE, LEDGER, PLAN, IDEA, DIRECTION, KICKOFF, TRANSCRIPT, LOG, OP, LIMITS, USAGE, SECRETS, STREAM];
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
    pub const USAGE_CHANGED: &str = "usage.changed";
    pub const SECRETS_CHANGED: &str = "secrets.changed";
    pub const HOLD: &str = "hold";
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
    /// role (experimenter | strategist | auditor) → model / effort / max_turns.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub roles: BTreeMap<String, RolePatch>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RolePatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_turns: Option<u32>,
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
    /// Auto-apply / deadline time (plan_diff veto window, final picks).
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
    /// "Enough, go".
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub go: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub wait: bool,
    #[serde(flatten)]
    pub m: Mutation,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct KickoffEditParams {
    pub slug: String,
    pub toml: String,
    #[serde(flatten)]
    pub m: Mutation,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct KickoffApproveParams {
    pub slug: String,
    /// Edits to apply first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toml: Option<String>,
    #[serde(flatten)]
    pub m: Mutation,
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
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RunsList {
    pub runs: Vec<RunInfo>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TranscriptParams {
    pub slug: String,
    pub run: String,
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
    Thinking { text: String },
    /// A tool call, collapsed to one line.
    ToolCall { tool_use_id: String, name: String, summary: String },
    /// Its result, collapsed (first lines), with the full size.
    ToolResult { tool_use_id: String, is_error: bool, summary: String, bytes: u64 },
    /// The run's end.
    Result { subtype: String, is_error: bool, #[serde(default)] turns: Option<u32>, #[serde(default)] cost_usd: Option<f64>, #[serde(default)] duration_ms: Option<u64>, #[serde(default)] text: String },
    /// Anything else worth a line (errors, compaction, rate limit rejections).
    Note { text: String },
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
}

/// `data` of a `transcript.item` event.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TranscriptEvent {
    pub run: String,
    pub next_offset: u64,
    pub items: Vec<TranscriptItem>,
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
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageSetParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seven_day_share: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub five_hour_cap: Option<f64>,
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
}

/// Names `secrets.set` takes.
pub mod secret_names {
    /// xoxb-...
    pub const SLACK_BOT: &str = "slack_bot";
    /// xapp-...
    pub const SLACK_APP: &str = "slack_app";
    /// The contents of kaggle.json (`{"username": ..., "key": ...}`).
    pub const KAGGLE_JSON: &str = "kaggle_json";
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
