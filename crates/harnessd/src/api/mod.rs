//! The app API over the control socket (docs/app-plan.md, "Architecture"). `ctl.rs` owns the
//! socket, framing and auth; this module answers every method in `hk_proto::METHODS`.
//!
//! - Reads come from the workspace files under the supervisor's home (`sup.cfg.home`), never
//!   from `paths::hk_home()`, so tests run against a temp home and the mock server against a
//!   fixture.
//! - Mutations take `expect_rev` (checked against the resource they change) and `confirm`
//!   (actions that raise spend, compute or autonomy answer `needs_confirmation` first, the same
//!   rule as Slack's `/hk`).
//! - Long work runs as an op (`longop.rs`): `{op_id}` now, `op.*` events, `op.cancel`.
//! - A held service (`hk serve --hold`) refuses `Dispatch` methods; the mock server refuses
//!   everything that writes except the app metadata (kept in memory there).

pub mod actions;
pub mod bus;
pub mod colab_api;
pub mod config;
pub mod gates;
pub mod funnel;
pub mod glance;
pub mod longop;
pub mod meta;
pub mod mock;
pub mod more;
pub mod notifyset;
pub mod occupancy;
pub mod transcript;
pub mod tree;
pub mod views;

#[cfg(test)]
mod tests;

use crate::paths::Ws;
use crate::serve::Supervisor;
use hk_proto::{self as p, codes, methods as m, MethodClass};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

// ---------- errors ----------

#[derive(Debug, Clone)]
pub struct ApiErr {
    pub code: i64,
    pub msg: String,
    pub data: Option<Value>,
}

pub type R<T> = std::result::Result<T, ApiErr>;

impl ApiErr {
    pub fn new(code: i64, msg: impl Into<String>) -> ApiErr {
        ApiErr { code, msg: msg.into(), data: None }
    }
}

impl From<anyhow::Error> for ApiErr {
    fn from(e: anyhow::Error) -> ApiErr {
        ApiErr::new(codes::FAILED, format!("{e:#}"))
    }
}

impl From<serde_json::Error> for ApiErr {
    fn from(e: serde_json::Error) -> ApiErr {
        ApiErr::new(codes::FAILED, format!("{e}"))
    }
}

impl std::fmt::Display for ApiErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.msg)
    }
}

pub fn bad(msg: impl Into<String>) -> ApiErr {
    ApiErr::new(codes::INVALID_PARAMS, msg)
}
pub fn not_found(msg: impl Into<String>) -> ApiErr {
    ApiErr::new(codes::NOT_FOUND, msg)
}
pub fn not_allowed(msg: impl Into<String>) -> ApiErr {
    ApiErr::new(codes::NOT_ALLOWED, msg)
}
pub fn busy(msg: impl Into<String>) -> ApiErr {
    ApiErr::new(codes::BUSY, msg)
}

/// Refuse when `expect_rev` is given and differs from the current revision.
pub fn check_rev(mu: &p::Mutation, current: &str) -> R<()> {
    match &mu.expect_rev {
        Some(r) if r != current => Err(ApiErr {
            code: codes::STALE_REV,
            msg: "changed elsewhere since you read it; reload".into(),
            data: Some(serde_json::to_value(p::StaleRev { current_rev: current.into() }).unwrap_or(Value::Null)),
        }),
        _ => Ok(()),
    }
}

/// The confirmation tier: a raise needs `confirm: true`.
pub fn confirm_tier(mu: &p::Mutation, raise: Option<(String, Value, Value)>) -> R<()> {
    match raise {
        Some((summary, before, after)) if !mu.confirm => Err(ApiErr {
            code: codes::NEEDS_CONFIRMATION,
            msg: summary.clone(),
            data: Some(serde_json::to_value(p::Confirmation { summary, before, after }).unwrap_or(Value::Null)),
        }),
        _ => Ok(()),
    }
}

// ---------- revisions ----------

/// A short content hash: the revision of a file or a record ("0" when missing).
pub fn rev_bytes(b: &[u8]) -> String {
    crate::store::sha256_hex(b)[..12].to_string()
}

pub fn rev_file(p: &Path) -> String {
    std::fs::read(p).map(|b| rev_bytes(&b)).unwrap_or_else(|_| "0".into())
}

pub fn rev_value<T: serde::Serialize>(v: &T) -> String {
    rev_bytes(serde_json::to_string(v).unwrap_or_default().as_bytes())
}

// ---------- the API ----------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Live,
    Mock,
}

#[derive(Clone)]
pub struct ApiCfg {
    /// The undo window for gate decisions made in the app.
    pub undo_window: Duration,
    /// Where kaggle.json lives (`$KAGGLE_CONFIG_DIR` or `~/.kaggle`).
    pub kaggle_dir: PathBuf,
    /// Events kept for `since_seq` replay.
    pub ring: usize,
    /// Per-client queue; overflow → resync_required.
    pub queue: usize,
    /// Tail transcripts and events.jsonl (off in unit tests that do not need it).
    pub tail: bool,
    pub tail_every: Duration,
    /// `worker.stop`: SIGINT a worker's scope (tests plug in a fake).
    pub signal: more::Signaller,
}

impl ApiCfg {
    pub fn real() -> ApiCfg {
        let kaggle_dir = std::env::var("KAGGLE_CONFIG_DIR").map(PathBuf::from).unwrap_or_else(|_| crate::paths::home_dir().join(".kaggle"));
        ApiCfg { undo_window: crate::socket::GRACE, kaggle_dir, ring: 4096, queue: 1024, tail: true, tail_every: Duration::from_millis(500), signal: more::systemd_sigint() }
    }
}

pub struct Api {
    pub sup: Arc<Supervisor>,
    pub home: PathBuf,
    pub mode: Mode,
    pub cfg: ApiCfg,
    pub bus: Arc<bus::Bus>,
    pub ops: longop::Ops,
    pub undo: gates::Undo,
    pub meta: meta::MetaStore,
    /// Notification settings in the mock (in memory; the live service keeps them in files).
    pub notify_mock: Mutex<(p::DesktopNotify, p::NotifySound, Option<String>)>,
    /// The last `kaggle quota` answer (served while the service is held).
    pub quota_cache: Mutex<Option<(std::time::Instant, Value)>>,
    /// Serializes read-modify-write of shared config files (limits, usage, slack, comp.json).
    pub cfg_lock: tokio::sync::Mutex<()>,
    pub tails: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

/// The app has focus: the service skips desktop notifications (they still go to Slack).
pub static APP_FOCUSED: AtomicBool = AtomicBool::new(false);

/// Should a desktop notification with this title be skipped? (app focused, or its
/// competition muted or snoozed in the app).
pub fn desktop_suppressed(title: &str) -> bool {
    if APP_FOCUSED.load(Ordering::SeqCst) {
        return true;
    }
    let (slug, _) = crate::slackfmt::split_title(title);
    slug.map(|s| meta::quiet_now(&s)).unwrap_or(false)
}

impl Api {
    pub fn new(sup: Arc<Supervisor>, mode: Mode, cfg: ApiCfg) -> Arc<Api> {
        let home = sup.cfg.home.clone();
        let bus = bus::Bus::new(cfg.ring, cfg.queue);
        let api = Arc::new(Api {
            meta: meta::MetaStore::open(&home, mode == Mode::Live),
            notify_mock: Mutex::new(Default::default()),
            quota_cache: Mutex::new(None),
            home,
            mode,
            bus: bus.clone(),
            ops: longop::Ops::default(),
            undo: gates::Undo::default(),
            cfg_lock: tokio::sync::Mutex::new(()),
            tails: Mutex::new(vec![]),
            cfg,
            sup,
        });
        bus::register_global(&bus);
        if mode == Mode::Live {
            notifyset::load_active(&api.home);
        }
        api
    }

    /// Start the background feeds: supervisor events, and (live) the events.jsonl and
    /// transcript tails.
    pub fn start(self: &Arc<Self>) {
        let mut t = self.tails.lock().unwrap();
        t.push(tokio::spawn(bus::forward_supervisor(self.sup.events.subscribe(), self.bus.clone())));
        if self.mode == Mode::Live && self.cfg.tail {
            t.push(tokio::spawn(transcript::tail_loop(self.clone())));
        }
    }

    #[allow(dead_code)]
    pub fn stop(&self) {
        for h in self.tails.lock().unwrap().drain(..) {
            h.abort();
        }
    }

    pub fn ws(&self, slug: &str) -> R<Ws> {
        crate::paths::validate_slug(slug).map_err(|e| bad(format!("{e:#}")))?;
        let root = self.home.join("comps").join(slug);
        if !root.join("comp.json").exists() {
            return Err(not_found(format!("no competition workspace '{slug}'")));
        }
        Ok(Ws { slug: slug.to_string(), root })
    }

    /// A workspace that may be changed (not archived in the app).
    pub fn ws_mut(&self, slug: &str) -> R<Ws> {
        let ws = self.ws(slug)?;
        if self.meta.get(slug).archived {
            return Err(not_allowed(format!("{slug} is archived (read-only); unarchive it first")));
        }
        Ok(ws)
    }

    pub fn slugs(&self) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(self.home.join("comps"))
            .map(|rd| rd.flatten().filter(|e| e.path().join("comp.json").exists()).map(|e| e.file_name().to_string_lossy().to_string()).filter(|s| crate::paths::validate_slug(s).is_ok()).collect())
            .unwrap_or_default();
        v.sort();
        v
    }

    pub fn publish(&self, topic: &str, kind: &str, slug: Option<&str>, data: Value) -> u64 {
        self.bus.publish(topic, kind, slug, data)
    }

    fn gate(&self, method: &str) -> R<()> {
        let class = p::class_of(method).ok_or_else(|| ApiErr::new(codes::METHOD_NOT_FOUND, format!("method not found: {method}")))?;
        let meta_write = matches!(method, m::COMP_RENAME | m::COMP_PIN | m::COMP_ORDER | m::COMP_ORDER_SET | m::COMP_ARCHIVE | m::COMP_MUTE | m::COMP_SNOOZE | m::COMP_NOTES_SET | m::COMP_SEEN | m::APP_FOCUS | m::NOTIFY_SETTINGS_SET);
        match (self.mode, class) {
            (Mode::Mock, MethodClass::Write | MethodClass::Dispatch) if !meta_write => Err(not_allowed("the mock server is read-only")),
            (Mode::Live, MethodClass::Dispatch) if self.sup.held() => Err(not_allowed("the service is held (started paused): nothing is dispatched until you start it (service.release)")),
            _ => Ok(()),
        }
    }

    /// Answer one request. The mock server's answers are scrubbed of the real home directory
    /// (and so the real user name) as a last line of defence; it serves fixture values only.
    pub async fn dispatch(self: &Arc<Self>, method: &str, params: Value) -> R<Value> {
        let r = self.dispatch_inner(method, params).await;
        if self.mode != Mode::Mock {
            return r;
        }
        let home = crate::paths::home_dir().display().to_string();
        let scrub = |s: String| if home.len() > 1 { s.replace(&home, "/home/user") } else { s };
        match r {
            Ok(v) => Ok(serde_json::from_str(&scrub(v.to_string())).unwrap_or(Value::Null)),
            Err(mut e) => {
                e.msg = scrub(e.msg);
                e.data = e.data.and_then(|d| serde_json::from_str(&scrub(d.to_string())).ok());
                Err(e)
            }
        }
    }

    async fn dispatch_inner(self: &Arc<Self>, method: &str, params: Value) -> R<Value> {
        let method = m::canonical(method);
        self.gate(method)?;
        let api = self;
        macro_rules! with {
            ($t:ty, $f:expr) => {{
                let pp: $t = parse(params)?;
                to_v($f(api, pp).await?)
            }};
        }
        macro_rules! sync {
            ($t:ty, $f:expr) => {{
                let pp: $t = parse(params)?;
                to_v($f(api, pp)?)
            }};
        }
        match method {
            m::HELLO => sync!(p::HelloParams, views::hello),
            m::STATUS => Ok(views::status(api)),
            m::DOCTOR_RUN => with!(p::DoctorParams, actions::doctor),
            m::DRAIN => with!(p::DrainParams, actions::drain),
            m::SERVICE_HOLD => sync!(p::Mutation, actions::hold),
            m::SERVICE_RELEASE => sync!(p::Mutation, actions::release),
            m::APP_FOCUS => {
                let f: p::FocusParams = parse(params)?;
                APP_FOCUSED.store(f.focused, Ordering::SeqCst);
                if api.mode == Mode::Live {
                    crate::presence::report(f.focused);
                }
                Ok(json!({"ok": true}))
            }
            m::APP_PRESENCE => {
                let f: p::PresenceParams = parse(params)?;
                APP_FOCUSED.store(f.focused, Ordering::SeqCst);
                if api.mode == Mode::Live {
                    crate::presence::report(f.focused);
                }
                to_v(p::Presence {
                    holding: crate::presence::holding(),
                    held: crate::wire::away_held() as u32,
                    last_focused: crate::presence::last_focused().map(|t| ts_s(&t)),
                    away_only: crate::presence::away_only(),
                })
            }
            m::LOGS_TAIL => {
                let lp: p::LogsTailParams = parse(params)?;
                let n = lp.lines.unwrap_or(200).clamp(1, 5000) as usize;
                to_v(p::LogsTail { path: crate::logfile::path_in(&api.home).display().to_string(), lines: crate::logfile::tail(&api.home, n, lp.grep.as_deref()) })
            }
            m::OP_LIST => Ok(to_v(p::OpList { ops: api.ops.list() })?),
            m::OP_GET => {
                let o: p::OpId = parse(params)?;
                to_v(api.ops.get(&o.op_id).ok_or_else(|| not_found(format!("no op {}", o.op_id)))?)
            }
            m::OP_CANCEL => {
                let o: p::OpId = parse(params)?;
                to_v(api.ops.cancel(api, &o.op_id)?)
            }
            m::COMP_LIST => sync!(p::CompListParams, views::comp_list),
            m::COMP_GET => sync!(p::Slug, views::comp_get),
            m::COMP_RESCAN => {
                api.sup.poke();
                Ok(json!({"ok": true}))
            }
            m::COMP_PAUSE | m::COMP_RESUME => {
                let pp: p::PauseParams = parse(params)?;
                to_v(actions::pause(api, pp, method == m::COMP_PAUSE)?)
            }
            m::COMP_SETTINGS_GET => sync!(p::Slug, config::settings_get),
            m::COMP_SETTINGS_SET => with!(p::SettingsSetParams, config::settings_set),
            m::ROLES_GET => sync!(hk_proto::models::RolesGetParams, config::roles_get),
            m::ROLES_SET => with!(hk_proto::models::RolesSetParams, config::roles_set),
            m::CONCURRENCY_GET => sync!(Value, config::concurrency_get),
            m::CONCURRENCY_SET => with!(p::ConcurrencySetParams, config::concurrency_set),
            m::COMPUTE_OCCUPANCY => sync!(p::OccupancyParams, occupancy::compute_occupancy),
            m::COMP_ALLOW => with!(p::AllowParams, config::allow),
            m::COMP_RENAME | m::COMP_PIN | m::COMP_ORDER | m::COMP_ARCHIVE | m::COMP_MUTE | m::COMP_SNOOZE | m::COMP_NOTES_SET | m::COMP_SEEN => {
                let pp: p::MetaParams = parse(params)?;
                to_v(meta::apply(api, method, pp)?)
            }
            m::COMP_ORDER_SET => {
                let pp: p::CompOrderSetParams = parse(params)?;
                to_v(meta::order_set(api, pp)?)
            }
            m::NOTIFY_SETTINGS_GET => to_v(notifyset::get(api)?),
            m::NOTIFY_SETTINGS_SET => with!(p::NotifySettingsSetParams, notifyset::set),
            m::COMP_NOTES_GET => {
                let s: p::Slug = parse(params)?;
                api.ws(&s.slug)?;
                Ok(json!({"slug": s.slug, "notes": api.meta.get(&s.slug).notes, "rev": api.meta.rev(&s.slug)}))
            }
            m::COMP_CREATE => with!(p::CompCreateParams, actions::comp_create),
            m::KICKOFF_GET => sync!(p::Slug, views::kickoff_get),
            m::KICKOFF_LIST => sync!(p::KickoffListParams, more::kickoff_list),
            m::KICKOFF_START | m::KICKOFF_ANSWER | m::KICKOFF_EDIT | m::KICKOFF_APPROVE | m::KICKOFF_CANCEL => actions::kickoff(api, method, params).await,
            m::GATE_LIST => sync!(p::GateListParams, views::gate_list),
            m::GATE_APPROVE | m::GATE_REJECT => {
                let pp: p::GateDecideParams = parse(params)?;
                to_v(gates::decide(api, pp, method == m::GATE_APPROVE).await?)
            }
            m::GATE_UNDO => with!(p::UndoParams, gates::undo),
            m::GATE_CHOOSE => sync!(p::GateChooseParams, gates::choose),
            m::PLAN_GET => sync!(p::Slug, views::plan_get),
            m::PLAN_HISTORY => sync!(p::Slug, more::plan_history),
            m::PLAN_VETO | m::PLAN_APPLY => {
                let pp: p::PlanDecideParams = parse(params)?;
                to_v(gates::plan_decide(api, pp, method == m::PLAN_APPLY).await?)
            }
            m::IDEA_ADD => sync!(p::IdeaAddParams, actions::idea_add),
            m::IDEA_EDIT => sync!(p::IdeaEditParams, actions::idea_edit),
            m::IDEA_WITHDRAW => sync!(p::IdeaWithdrawParams, actions::idea_withdraw),
            m::IDEAS_LIST => sync!(p::IdeasListParams, views::ideas_list),
            m::TOMBSTONES_LIST => sync!(p::TombstonesParams, views::tombstones_list),
            m::DIRECTIONS_LIST => sync!(p::Slug, views::directions_list),
            m::DIRECTIONS_ADD => with!(p::DirectionAddParams, actions::direction_add),
            m::DIRECTIONS_EDIT => with!(p::DirectionEditParams, actions::direction_edit),
            m::DIRECTIONS_RETIRE => sync!(p::DirectionRetireParams, actions::direction_retire),
            m::LEDGER_QUERY => sync!(p::LedgerQueryParams, views::ledger_query),
            m::LEDGER_SERIES => sync!(p::SeriesParams, views::ledger_series),
            m::OVERVIEW_GLANCE => sync!(Value, glance::overview_glance),
            m::EXP_TREE => sync!(p::Slug, tree::exp_tree),
            m::STAGES_FUNNEL => sync!(p::Slug, funnel::stages_funnel),
            m::LEDGER_EXPORT => sync!(p::LedgerExportParams, views::ledger_export),
            m::EXP_GET => sync!(p::ExpParams, views::exp_get),
            m::EXP_DIFF => sync!(p::ExpDiffParams, views::exp_diff),
            m::EXP_STAGES => sync!(p::ExpParams, more::exp_stages),
            m::WORKER_STOP => sync!(p::WorkerStopParams, more::worker_stop),
            m::EXP_STOP => sync!(p::ExpStopParams, more::exp_stop),
            m::RESEARCH_QUESTIONS => sync!(p::ResearchParams, more::research_questions),
            m::RESEARCH_PAPERS => sync!(p::ResearchParams, more::research_papers),
            m::RESEARCH_CLAIMS => sync!(p::ResearchParams, more::research_claims),
            m::RESEARCH_REPORT => sync!(p::ResearchParams, more::research_report),
            m::RESEARCH_ASK => sync!(p::ResearchAskParams, more::research_ask),
            m::RESEARCH_TOGGLE => sync!(p::ResearchToggleParams, more::research_toggle),
            m::GPU_LEDGER => sync!(p::GpuLedgerParams, more::gpu_ledger),
            m::PACKAGE_STATUS => sync!(p::Slug, more::package_status),
            m::CV_STATUS => sync!(p::Slug, more::cv_status),
            m::FACTS_LIST => sync!(p::FactsParams, views::facts_list),
            m::AUDITS_LIST => sync!(p::AuditsParams, views::audits_list),
            m::DIGEST_GET => sync!(p::Slug, views::digest_get),
            m::DIGEST_SEND => with!(p::Slug, actions::digest_send),
            m::ACT_STEP | m::ACT_RERUN | m::ACT_STRATEGIST | m::ACT_AUDIT | m::ACT_RECONCILE | m::ACT_SPLIT | m::ACT_SUBMIT | m::ACT_LB | m::ACT_FRONTIER => {
                let pp: p::ActParams = parse(params)?;
                actions::act(api, method, pp).await
            }
            m::JOBS_LIST => sync!(p::JobsParams, views::jobs_list),
            m::QUOTA_GET => with!(p::SlugOpt, actions::quota),
            m::OBJECTIVE_STATUS => sync!(p::Slug, views::objective_status),
            m::OBJECTIVE_BANK => sync!(p::ObjectiveParams, views::objective_bank),
            _ if method.starts_with("objective.") => {
                let pp: p::ObjectiveParams = parse(params)?;
                actions::objective(api, method, pp).await
            }
            m::GIT_STATUS => sync!(p::Slug, views::git_status),
            m::GIT_LINK => {
                let pp: p::GitLinkParams = parse(params)?;
                actions::git_link(api, pp).await
            }
            m::GIT_PUSH => {
                let pp: p::ActParams = parse(params)?;
                actions::git_push(api, pp).await
            }
            m::LIMITS_GET => Ok(to_v(config::limits_get(api)?)?),
            m::LIMITS_SET => with!(p::LimitsSetParams, config::limits_set),
            m::LIMITS_WINDOW_UPSERT => with!(p::WindowUpsertParams, config::window_upsert),
            m::LIMITS_WINDOW_RM => with!(p::WindowRmParams, config::window_rm),
            m::LIMITS_OVERRIDE => with!(p::OverrideParams, config::limits_override),
            m::LIMITS_BATTERY => with!(p::BatteryParams, config::limits_battery),
            m::LIMITS_TEST => {
                let pp: p::LongOpts = parse(params)?;
                actions::limits_test(api, pp).await
            }
            m::LIMITS_STATUS if self.mode == Mode::Mock => to_v(p::LimitsStatus::default()),
            m::LIMITS_STATUS => to_v(actions::limits_status().await),
            m::USAGE_GET => Ok(to_v(config::usage_get(api)?)?),
            m::USAGE_REFRESH => Ok(to_v(config::usage_refresh(api).await?)?),
            m::USAGE_SET => with!(p::UsageSetParams, config::usage_set),
            m::TOKENS_REPORT => sync!(p::TokensParams, views::tokens_report),
            m::COLAB_STATUS => to_v(colab_api::status(api)?),
            m::COLAB_SET_ENABLED => with!(p::ColabSetParams, colab_api::set_enabled),
            m::SLACK_TEST => {
                let pp: p::LongOpts = parse(params)?;
                actions::slack_test(api, pp).await
            }
            m::SLACK_MANIFEST => Ok(to_v(p::Manifest { manifest: crate::notify::manifest() })?),
            m::SLACK_PING_GATE => sync!(p::Slug, actions::ping_gate),
            m::SLACK_CONFIG_SET => with!(p::SlackConfigParams, config::slack_config_set),
            m::SECRETS_SET => with!(p::SecretSetParams, config::secret_set),
            m::SECRETS_STATUS => Ok(to_v(config::secrets_status(api))?),
            m::RUNS_LIST => sync!(p::Slug, views::runs_list),
            m::TRANSCRIPT_READ => sync!(p::TranscriptParams, transcript::read),
            m::TRANSCRIPT_LINE => sync!(p::TranscriptLineParams, transcript::line),
            m::EVENTS_QUERY => sync!(p::EventsQueryParams, views::events_query),
            m::EVENTS_SUBSCRIBE => Err(bad("events.subscribe is a stream: send it on its own connection")),
            m::DEBUG_CONTEXT => sync!(p::DebugContextParams, views::debug_context),
            m::PY_SHOW if self.mode == Mode::Mock => to_v(p::PyInfo::default()),
            m::PY_SHOW => Ok(to_v(views::py_show())?),
            m::PY_SETUP => {
                let pp: p::PySetupParams = parse(params)?;
                actions::py_setup(api, pp).await
            }
            other => Err(ApiErr::new(codes::METHOD_NOT_FOUND, format!("method not found: {other}"))),
        }
    }
}

pub fn parse<T: DeserializeOwned>(v: Value) -> R<T> {
    let v = if v.is_null() { json!({}) } else { v };
    serde_json::from_value(v).map_err(|e| bad(format!("invalid params: {e}")))
}

pub fn to_v<T: serde::Serialize>(t: T) -> R<Value> {
    serde_json::to_value(t).map_err(|e| ApiErr::new(codes::FAILED, e.to_string()))
}

/// RFC 3339 now.
pub fn now_s() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

pub fn ts_s(t: &chrono::DateTime<chrono::Utc>) -> String {
    t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// A harness record as a proto view (same field names; unknown ones are kept or dropped).
pub fn conv<A: serde::Serialize, B: DeserializeOwned>(a: &A) -> R<B> {
    Ok(serde_json::from_value(serde_json::to_value(a)?)?)
}
