//! The reducer: socket events and fetch results in, a view model ([`Vm`]) out.
//!
//! The backend owns one [`Model`]. Each event updates what it can directly (gate counts, op
//! states, usage readings, the activity line) and names the reads that refresh the rest
//! ([`Fetch`]); the backend coalesces those, runs them, and feeds the results back through
//! [`Model::apply_fetch`]. The UI only ever sees an `Arc<Vm>` snapshot, so it never parses
//! protocol data itself.

use hk_proto::{self as p, kinds, topics};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ServiceState {
    /// Not probed yet.
    #[default]
    Unknown,
    NotInstalled,
    Stopped,
    Starting,
    Running,
    Draining,
    Failed,
    /// `hello` refused the protocol version: read-only, Upgrade.
    VersionMismatch,
    /// `--socket` given and nothing answers there (the mock is not running).
    Unreachable,
}

impl ServiceState {
    pub fn label(self) -> &'static str {
        match self {
            ServiceState::Unknown => "Checking…",
            ServiceState::NotInstalled => "Not installed",
            ServiceState::Stopped => "Stopped",
            ServiceState::Starting => "Starting",
            ServiceState::Running => "Running",
            ServiceState::Draining => "Draining",
            ServiceState::Failed => "Failed",
            ServiceState::VersionMismatch => "Version mismatch",
            ServiceState::Unreachable => "Not reachable",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ServiceVm {
    pub state: ServiceState,
    /// One line of detail (unit sub-state, error, version text).
    pub detail: String,
    /// The last journal lines (Failed).
    pub log_tail: Vec<String>,
    pub mock: bool,
    pub held: bool,
    /// `--socket` was given: no systemd control from the app.
    pub custom_socket: bool,
    pub version: Option<String>,
    /// The service runs a different build (Upgrade offered; still usable).
    pub other_build: bool,
    pub pid: Option<u32>,
    /// `hello.build` of the running service ("<sha>[-dirty] <UTC build time>").
    pub build: Option<String>,
    /// `hk service build-id` of the installed binary (None: not read, or the mock).
    pub installed_build: Option<String>,
    /// `hello.home`: the harness home the service runs on.
    pub home: Option<String>,
}

impl ServiceVm {
    /// The running service is another build than the installed one (Upgrade restarts it on the
    /// installed binary).
    pub fn stale_build(&self) -> bool {
        matches!((&self.build, &self.installed_build), (Some(a), Some(b)) if !a.is_empty() && !b.is_empty() && a.trim() != b.trim())
    }
}

/// What a competition row in the sidebar needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dot {
    Running,
    Gate,
    Paused,
    LimitPaused,
    NotApproved,
    Broken,
    Closed,
    Idle,
}

impl Dot {
    /// A shape as well as a colour (status is never colour alone).
    /// The sidebar status icon (Gate is drawn as the blue "needs you" dot instead).
    pub fn icon(self) -> crate::icons::Icon {
        use crate::icons::Icon;
        match self {
            Dot::Running => Icon::Loader,
            Dot::Gate => Icon::Circle,
            Dot::Paused => Icon::CirclePause,
            Dot::LimitPaused => Icon::Hourglass,
            Dot::NotApproved => Icon::CircleDashed,
            Dot::Broken => Icon::CircleX,
            Dot::Closed => Icon::Check,
            Dot::Idle => Icon::Circle,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Dot::Running => "Running",
            Dot::Gate => "Needs you: a gate is open",
            Dot::Paused => "Paused",
            Dot::LimitPaused => "Paused by limits",
            Dot::NotApproved => "Not approved yet",
            Dot::Broken => "Broken",
            Dot::Closed => "Closed",
            Dot::Idle => "Idle",
        }
    }
}

/// The live activity line of a competition (from its event log).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Activity {
    pub text: String,
    pub ts: String,
    /// Something is running (the line shows a timer).
    pub live: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ExpRef {
    pub exp: String,
    pub holdout: Option<f64>,
    pub status: String,
    pub idea: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct IdeaRef {
    pub id: String,
    pub text: String,
    pub status: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Conn {
    #[default]
    Connecting,
    Connected,
    Down,
}

/// The view model. Cheap to clone behind an `Arc`.
#[derive(Clone, Debug, Default)]
pub struct Vm {
    pub conn: Conn,
    pub service: ServiceVm,
    pub hello: Option<p::Hello>,
    pub status: Option<p::ServiceStatus>,
    /// Every competition, archived included (the sidebar splits them).
    pub comps: Vec<p::CompSummary>,
    /// Open (and pending-undo) gates across all competitions: the inbox.
    pub gates: Vec<p::GateView>,
    pub usage: Option<p::UsageView>,
    pub quota: Option<p::Quota>,
    pub limits: Option<p::LimitsView>,
    pub secrets: Option<p::SecretsStatus>,
    pub ops: BTreeMap<String, p::OpInfo>,
    pub activity: BTreeMap<String, Activity>,
    /// Why the loop last said it waits, per competition (`idle` and `governor_pause` events),
    /// in plain words; cleared when work starts again.
    pub idle: BTreeMap<String, String>,
    /// Palette data, per competition (fetched when a competition is opened).
    pub exps: BTreeMap<String, Vec<ExpRef>>,
    pub ideas: BTreeMap<String, Vec<IdeaRef>>,
    pub git: BTreeMap<String, p::GitStatus>,
    /// The last event seq applied.
    pub seq: u64,
    pub events: u64,
    pub resyncs: u32,
    /// The seq of the last event per `topic|slug` (`topic|` without a slug): the screens
    /// re-read what is on screen when one of its topics moved (crate::screens::data).
    pub stamps: BTreeMap<String, u64>,
    /// Kickoff progress lines pushed live, per slug (shown until `kickoff.get`, which stores
    /// them, is read again).
    pub kickoff_lines: BTreeMap<String, Vec<p::KickoffProgress>>,
    /// Every kickoff in progress (`kickoff.list`): also those without a comp.json yet.
    pub kickoffs: Vec<p::KickoffSummary>,
    /// The revision of the whole sidebar order (`comp.order.set` `expect_rev`).
    pub order_rev: String,
    /// The last `exp.stage` event per competition: which experiment moves now.
    pub exp_stage: BTreeMap<String, p::ExpStage>,
    /// Background reads whose last try failed (G40): the error, shown muted with Retry on the
    /// view that uses the read; cleared when it succeeds again.
    pub fetch_err: BTreeMap<Fetch, String>,
    /// `app.presence` (G47): Slack posts held while the app is in use.
    pub presence: Option<p::Presence>,
    /// The adaptive controller (docs/adaptive-compute.md): from `limits.get` on connect, then
    /// `limits.adaptive` events (transitions only) and `limits.status` reads. No polling.
    pub adaptive: Option<p::AdaptiveStatus>,
}

impl Vm {
    /// The seq of the last `topic` event for `slug` (or without a slug, which concerns all).
    pub fn stamp(&self, topic: &str, slug: &str) -> u64 {
        let a = self.stamps.get(&format!("{topic}|{slug}")).copied().unwrap_or(0);
        let b = self.stamps.get(&format!("{topic}|")).copied().unwrap_or(0);
        a.max(b)
    }

    pub fn comp(&self, slug: &str) -> Option<&p::CompSummary> {
        self.comps.iter().find(|c| c.slug == slug)
    }

    pub fn open_gates(&self, slug: &str) -> usize {
        self.gates.iter().filter(|g| g.slug == slug && g.status == "open").count()
    }

    pub fn total_open_gates(&self) -> usize {
        self.gates.iter().filter(|g| g.status == "open" && !self.comp(&g.slug).map(|c| c.meta.archived).unwrap_or(false)).count()
    }

    /// The status dot of a competition.
    pub fn dot(&self, c: &p::CompSummary) -> Dot {
        self.dot_at(c, chrono::Utc::now())
    }

    /// [`Vm::dot`] at `now`. The loop states never say "limit": the limits dot comes from the
    /// same reading as the "why it waits" line (`waiting::limit_waiting`).
    pub fn dot_at(&self, c: &p::CompSummary, now: chrono::DateTime<chrono::Utc>) -> Dot {
        if c.broken.is_some() || c.activity == "broken" {
            return Dot::Broken;
        }
        match c.activity.as_str() {
            "closed" => return Dot::Closed,
            "not_approved" => return Dot::NotApproved,
            "paused" => return Dot::Paused,
            _ => {}
        }
        if self.open_gates(&c.slug) > 0 {
            return Dot::Gate;
        }
        if crate::waiting::limit_waiting(self, &c.slug, now) {
            return Dot::LimitPaused;
        }
        if c.running || self.activity.get(&c.slug).map(|a| a.live).unwrap_or(false) {
            Dot::Running
        } else {
            Dot::Idle
        }
    }

    /// Sidebar order: pinned first, then `order`, then slug (the service sorts the same way;
    /// re-sorted here so local changes stay stable).
    pub fn sorted(&self, archived: bool) -> Vec<&p::CompSummary> {
        let mut v: Vec<&p::CompSummary> = self.comps.iter().filter(|c| c.meta.archived == archived).collect();
        v.sort_by(|a, b| b.meta.pinned.cmp(&a.meta.pinned).then(a.meta.order.unwrap_or(i64::MAX).cmp(&b.meta.order.unwrap_or(i64::MAX))).then(a.slug.cmp(&b.slug)));
        v
    }

    pub fn running_ops(&self) -> impl Iterator<Item = &p::OpInfo> {
        self.ops.values().filter(|o| o.state == p::OpState::Running)
    }

    pub fn can_write(&self) -> bool {
        self.conn == Conn::Connected && !self.service.mock && self.service.state != ServiceState::VersionMismatch
    }

    pub fn can_dispatch(&self) -> bool {
        self.can_write() && !self.service.held
    }
}

/// Reads that refresh part of the model.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Fetch {
    Status,
    CompList,
    Gates,
    Usage,
    Limits,
    Secrets,
    Quota,
    Kickoffs,
    /// `op.list`: long operations already running when the app connected (G27).
    Ops,
    Exps(String),
    Ideas(String),
    Git(String),
}

impl Fetch {
    pub fn method(&self) -> (&'static str, Value) {
        use hk_proto::methods as m;
        use serde_json::json;
        match self {
            Fetch::Status => (m::STATUS, json!({})),
            Fetch::CompList => (m::COMP_LIST, json!({"include_archived": true})),
            Fetch::Gates => (m::GATE_LIST, json!({})),
            Fetch::Usage => (m::USAGE_GET, json!({})),
            Fetch::Limits => (m::LIMITS_GET, json!({})),
            Fetch::Secrets => (m::SECRETS_STATUS, json!({})),
            Fetch::Quota => (m::QUOTA_GET, json!({})),
            Fetch::Kickoffs => (m::KICKOFF_LIST, json!({})),
            Fetch::Ops => (m::OP_LIST, json!({})),
            Fetch::Exps(s) => (m::LEDGER_QUERY, json!({"slug": s, "columns": ["exp", "holdout", "status", "idea"], "limit": 2000})),
            Fetch::Ideas(s) => (m::IDEAS_LIST, json!({"slug": s})),
            Fetch::Git(s) => (m::GIT_STATUS, json!({"slug": s})),
        }
    }

    /// Everything a fresh connection (or a resync) reads.
    pub fn all() -> Vec<Fetch> {
        vec![Fetch::Status, Fetch::CompList, Fetch::Gates, Fetch::Usage, Fetch::Limits, Fetch::Secrets, Fetch::Kickoffs, Fetch::Ops]
    }

    /// What the read is, for "Could not refresh …".
    pub fn what(&self) -> &'static str {
        match self {
            Fetch::Status => "the service status",
            Fetch::CompList => "the competitions",
            Fetch::Gates => "the gates",
            Fetch::Usage => "the usage readings",
            Fetch::Limits => "the limits",
            Fetch::Secrets => "the secrets status",
            Fetch::Quota => "the Kaggle quota",
            Fetch::Kickoffs => "the kickoffs",
            Fetch::Ops => "the operations",
            Fetch::Exps(_) => "the experiments",
            Fetch::Ideas(_) => "the ideas",
            Fetch::Git(_) => "the git status",
        }
    }
}

/// Things the UI reacts to once (not state).
#[derive(Clone, Debug, PartialEq)]
pub enum Notice {
    /// A gate opened: urgency hint and badge (the service sends the desktop notification).
    Ping { slug: String, gate: String, summary: String },
    OpDone { op_id: String, method: String, ok: bool, text: String, result: Option<Value> },
    NewChampion { slug: String, exp: String },
    /// A held approval was applied and failed (`gate.failed`): the gate is open again.
    GateFailed { slug: String, gate: String, error: String },
    Resynced,
}

#[derive(Debug, Default)]
pub struct Reaction {
    pub fetch: BTreeSet<Fetch>,
    pub notices: Vec<Notice>,
    pub changed: bool,
    /// Re-subscribe from scratch (resync_required).
    pub resubscribe: bool,
}

#[derive(Debug, Default)]
pub struct Model {
    pub vm: Vm,
    /// Competitions whose palette data is wanted (opened in the app).
    pub watched: BTreeSet<String>,
}

/// The service line under the status pill.
fn service_detail(mock: bool, held: bool, version: &str) -> String {
    match (mock, held) {
        (true, _) => format!("mock server {version} (read-only)"),
        (false, true) => format!("hk {version} · held: nothing is dispatched"),
        (false, false) => format!("hk {version}"),
    }
}

/// The activity line of an `idle` event.
pub fn idle_text(why: &str) -> String {
    format!("waiting: {}", idle_why(why))
}

/// An `idle` reason in plain words ("queue empty" → what that means for the user).
pub fn idle_why(why: &str) -> String {
    match why.trim() {
        "" => "nothing to run right now".into(),
        "queue empty" => "no ideas queued; the strategist adds more on its next turn".into(),
        w => crate::fmt::plain(w),
    }
}

fn first_line(s: &str) -> String {
    crate::fmt::first_line(s)
}

fn s(v: &Value, k: &str) -> String {
    v.get(k).and_then(|x| x.as_str()).unwrap_or_default().to_string()
}

impl Model {
    pub fn new() -> Model {
        Model::default()
    }

    pub fn snapshot(&self) -> Arc<Vm> {
        Arc::new(self.vm.clone())
    }

    /// Apply one pushed event.
    pub fn apply_event(&mut self, e: &p::Event) -> Reaction {
        let mut r = Reaction { changed: true, ..Default::default() };
        if e.topic != topics::STREAM {
            self.vm.seq = self.vm.seq.max(e.seq);
        }
        self.vm.events += 1;
        if e.topic != topics::STREAM {
            self.vm.stamps.insert(format!("{}|{}", e.topic, e.slug.as_deref().unwrap_or("")), e.seq);
        }
        let slug = e.slug.clone().unwrap_or_default();
        let d = &e.data;
        match e.topic.as_str() {
            topics::STREAM if e.kind == kinds::RESYNC_REQUIRED => {
                self.vm.resyncs += 1;
                r.resubscribe = true;
                r.fetch.extend(Fetch::all());
                r.notices.push(Notice::Resynced);
            }
            topics::SERVICE => {
                match e.kind.as_str() {
                    kinds::HOLD => self.vm.service.held = true,
                    kinds::RELEASE => self.vm.service.held = false,
                    _ => {}
                }
                if matches!(e.kind.as_str(), kinds::HOLD | kinds::RELEASE) {
                    // The detail line follows hold/release, not only the hello it came with.
                    let v = self.vm.service.version.clone().unwrap_or_default();
                    self.vm.service.detail = service_detail(self.vm.service.mock, self.vm.service.held, &v);
                }
                if let Some(st) = self.vm.status.as_mut() {
                    st.held = self.vm.service.held;
                }
                r.fetch.insert(Fetch::Status);
                if e.slug.is_some() {
                    r.fetch.insert(Fetch::CompList);
                }
            }
            topics::KICKOFF if e.kind == kinds::KICKOFF_PROGRESS => {
                if let Ok(mut pr) = serde_json::from_value::<p::KickoffProgress>(d.clone()) {
                    if pr.ts.is_empty() {
                        pr.ts = e.ts.clone();
                    }
                    let l = self.vm.kickoff_lines.entry(slug.clone()).or_default();
                    l.push(pr);
                    if l.len() > 200 {
                        l.remove(0);
                    }
                }
            }
            topics::EXP => {
                if e.kind == kinds::EXP_STAGE {
                    if let Ok(st) = serde_json::from_value::<p::ExpStage>(d.clone()) {
                        self.vm.exp_stage.insert(slug.clone(), st);
                    }
                }
            }
            topics::COMP | topics::PLAN | topics::KICKOFF => {
                if e.topic == topics::KICKOFF {
                    r.fetch.insert(Fetch::Kickoffs);
                }
                if e.kind == kinds::META_CHANGED {
                    if let (Some(c), Ok(m)) = (self.vm.comps.iter_mut().find(|c| c.slug == slug), serde_json::from_value::<p::CompMeta>(d.clone())) {
                        c.meta = m;
                    }
                }
                if e.kind == kinds::COMP_CHANGED {
                    if let (Some(c), Some(pz)) = (self.vm.comps.iter_mut().find(|c| c.slug == slug), d.get("paused").and_then(|b| b.as_bool())) {
                        c.activity = if pz { "paused".into() } else { "active".into() };
                    }
                }
                r.fetch.insert(Fetch::CompList);
            }
            topics::GATE => {
                let id = s(d, "id");
                match e.kind.as_str() {
                    kinds::GATE_OPENED => {
                        let g = p::GateView { slug: slug.clone(), id: id.clone(), kind: s(d, "kind"), status: "open".into(), ts: e.ts.clone(), summary: s(d, "summary"), data: Value::Null, irreversible: false, due: None, decided_via: None, pending: None, rev: String::new() };
                        self.vm.gates.retain(|x| !(x.slug == slug && x.id == id));
                        self.vm.gates.push(g);
                        let quiet = self.vm.comp(&slug).map(|c| c.meta.muted || c.meta.archived).unwrap_or(false);
                        if !quiet {
                            r.notices.push(Notice::Ping { slug: slug.clone(), gate: id, summary: s(d, "summary") });
                        }
                    }
                    kinds::GATE_DECIDED => {
                        self.vm.gates.retain(|x| !(x.slug == slug && x.id == id));
                    }
                    kinds::GATE_UNDONE if s(d, "how") == "reopened" => {}
                    kinds::GATE_FAILED => {
                        if let Some(g) = self.vm.gates.iter_mut().find(|x| x.slug == slug && x.id == id) {
                            g.pending = None;
                        }
                        r.notices.push(Notice::GateFailed { slug: slug.clone(), gate: id, error: s(d, "error") });
                    }
                    kinds::GATE_PENDING => {
                        if let Some(g) = self.vm.gates.iter_mut().find(|x| x.slug == slug && x.id == id) {
                            g.pending = Some(p::PendingUndo { token: String::new(), until: s(d, "until"), decision: s(d, "decision"), deferred: true });
                        }
                    }
                    _ => {}
                }
                r.fetch.insert(Fetch::Gates);
                r.fetch.insert(Fetch::CompList);
            }
            topics::LEDGER => {
                if e.kind == kinds::CHAMPION_NEW {
                    r.notices.push(Notice::NewChampion { slug: slug.clone(), exp: s(d, "exp") });
                }
                if e.kind == kinds::LEDGER_ROW {
                    if let Some(c) = self.vm.comps.iter_mut().find(|c| c.slug == slug) {
                        let exp = s(d, "exp");
                        if let Some(list) = self.vm.exps.get_mut(&slug) {
                            if !list.iter().any(|x| x.exp == exp) {
                                list.push(ExpRef { exp, holdout: d.get("holdout").and_then(|h| h.as_f64()), status: s(d, "status"), idea: String::new() });
                                c.experiments = c.experiments.max(list.len() as u32);
                            }
                        }
                    }
                    if self.watched.contains(&slug) {
                        r.fetch.insert(Fetch::Exps(slug.clone()));
                    }
                }
                r.fetch.insert(Fetch::CompList);
            }
            topics::IDEA | topics::DIRECTION => {
                if self.watched.contains(&slug) {
                    r.fetch.insert(Fetch::Ideas(slug.clone()));
                }
            }
            topics::LOG => self.apply_log(&slug, &e.kind, d, &e.ts),
            topics::OP => {
                let op_id = s(d, "op_id");
                match e.kind.as_str() {
                    kinds::OP_STARTED => {
                        self.vm.ops.insert(op_id.clone(), p::OpInfo { op_id, method: s(d, "method"), slug: e.slug.clone(), state: p::OpState::Running, started: e.ts.clone(), ..Default::default() });
                    }
                    kinds::OP_PROGRESS => {
                        if let Some(o) = self.vm.ops.get_mut(&op_id) {
                            o.progress.push(s(d, "message"));
                            if o.progress.len() > 50 {
                                o.progress.remove(0);
                            }
                        }
                    }
                    kinds::OP_DONE | kinds::OP_FAILED | kinds::OP_CANCELLED => {
                        if let Ok(info) = serde_json::from_value::<p::OpInfo>(d.clone()) {
                            let ok = info.state == p::OpState::Done;
                            let text = match (&info.error, info.state) {
                                (Some(err), _) => err.clone(),
                                (None, p::OpState::Cancelled) => "cancelled".into(),
                                _ => info.progress.last().cloned().unwrap_or_else(|| "done".into()),
                            };
                            r.notices.push(Notice::OpDone { op_id: info.op_id.clone(), method: info.method.clone(), ok, text, result: info.result.clone() });
                            self.vm.ops.insert(info.op_id.clone(), info);
                        }
                        self.trim_ops();
                    }
                    _ => {}
                }
            }
            topics::LIMITS if e.kind == kinds::LIMITS_ADAPTIVE => {
                // The controller's state rides on the event itself: no fetch, no timer.
                if let Ok(a) = serde_json::from_value::<p::AdaptiveStatus>(d.clone()) {
                    self.vm.adaptive = Some(a);
                }
            }
            topics::LIMITS => {
                r.fetch.insert(Fetch::Limits);
            }
            topics::USAGE => {
                r.fetch.insert(Fetch::Usage);
            }
            topics::SECRETS => {
                r.fetch.insert(Fetch::Secrets);
            }
            topics::TRANSCRIPT => {
                // Delivered to the transcript by the backend; the model only marks activity.
                if let Some(a) = self.vm.activity.get_mut(&slug) {
                    a.live = true;
                }
                r.changed = false;
            }
            _ => r.changed = false,
        }
        r
    }

    /// Keep the last 30 finished ops (oldest start first out).
    fn trim_ops(&mut self) {
        let mut finished: Vec<(String, String)> = self.vm.ops.values().filter(|o| o.state != p::OpState::Running).map(|o| (o.started.clone(), o.op_id.clone())).collect();
        finished.sort();
        for (_, id) in finished.iter().take(finished.len().saturating_sub(30)) {
            self.vm.ops.remove(id);
        }
    }

    /// A background read failed (G40): kept until it succeeds.
    pub fn fetch_failed(&mut self, f: &Fetch, err: String) {
        self.vm.fetch_err.insert(f.clone(), err);
    }

    /// A line of a competition's events.jsonl (`data: {ts, data}`).
    fn apply_log(&mut self, slug: &str, kind: &str, d: &Value, ts: &str) {
        let inner = d.get("data").unwrap_or(&Value::Null);
        let ts = d.get("ts").and_then(|t| t.as_str()).unwrap_or(ts).to_string();
        if kind == "rate_limit" {
            let u = self.vm.usage.get_or_insert_with(Default::default);
            let rd = u.reading.get_or_insert_with(Default::default);
            if let Some(v) = inner.get("five_hour").and_then(|x| x.as_f64()) {
                rd.five_hour = Some(v);
            }
            if let Some(v) = inner.get("seven_day").and_then(|x| x.as_f64()) {
                rd.seven_day = Some(v);
            }
            if let Some(v) = inner.get("resets_at").and_then(|x| x.as_i64()) {
                rd.resets_at = Some(v);
            }
            if let Some(v) = inner.get("seven_day_resets_at").and_then(|x| x.as_i64()) {
                rd.seven_day_resets_at = Some(v);
            }
            if let Some(v) = inner.get("status").and_then(|x| x.as_str()) {
                rd.status = v.into();
            }
            // A fresh reading: dated now, and no longer out of date.
            u.reading_ts = Some(ts);
            u.stale = false;
            return;
        }
        let exp = s(inner, "exp");
        let (text, live) = match kind {
            "step_start" => (format!("experimenter on {exp} · {}", s(inner, "idea")), true),
            "rerun_start" => (format!("rerunning {exp}"), true),
            "step_done" => (format!("{exp} finished{}", inner.get("holdout").and_then(|h| h.as_f64()).map(|h| format!(" · holdout {h:.5}")).unwrap_or_default()), false),
            "strategist_start" => ("strategist thinking".into(), true),
            "strategist_done" => ("strategist done".into(), false),
            "audit_start" => (format!("auditor on {exp}"), true),
            "audit_done" => (format!("audit of {exp} done"), false),
            "kernel_push" | "smoke_start" => (format!("smoke kernel on Kaggle · {exp}"), true),
            "submitted" => (format!("submitted {exp}"), false),
            "exp_stopped" => (format!("{exp} stopped by you{}", if inner.get("requeued").and_then(|x| x.as_bool()).unwrap_or(false) { "; its idea is back in the queue" } else { "" }), false),
            "lb_score" => (format!("LB score for {exp}: {}", inner.get("lb").and_then(|x| x.as_f64()).map(|x| format!("{x:.5}")).unwrap_or_default()), false),
            "discussions_synced" => {
                let n = |k: &str| inner.get(k).and_then(|x| x.as_u64()).unwrap_or(0);
                let tail = match inner.get("stopped").and_then(|x| x.as_str()) {
                    Some(w) if !w.is_empty() => format!(" · {} waiting: {w}", n("pending")),
                    _ => " · knowledge base up to date".into(),
                };
                (format!("forum synced: {} topics, {} comments ({} new or changed, {} digested){tail}", n("topics"), n("comments"), n("fetched"), n("digested")), false)
            }
            "discussions_digested" => (format!("forum: {} topic(s) digested", inner.get("topics").and_then(|x| x.as_array()).map(|a| a.len()).unwrap_or(0)), false),
            "xdata_proposed" => (format!("external data {} proposed: waiting for you", s(inner, "name")), false),
            "xdata_fetch_pushed" => (format!("fetching external data · {}", s(inner, "kref")), true),
            "xdata_ready" => (format!("external data {} ready ({:.2} GB)", s(inner, "name"), inner.get("bytes").and_then(|x| x.as_f64()).unwrap_or(0.0) / 1e9), false),
            "xdata_failed" => (format!("external data {} failed: {}", s(inner, "name"), first_line(&s(inner, "error"))), false),
            "paused" => ("paused".into(), false),
            "resumed" => ("resumed".into(), false),
            "governor_pause" => ("waiting: usage pacing".into(), false),
            "gate_open" if s(inner, "kind") == "adapter" => ("waiting for your approval of the adapter".into(), false),
            "gate_open" => (format!("waiting for you: {} gate opened", crate::fmt::plain(&s(inner, "kind"))), false),
            "gate_decided" => (format!("gate {} {}", s(inner, "kind"), s(inner, "status")), false),
            "daemon_start" => ("loop started".into(), false),
            "idle" => (idle_text(&s(inner, "why")), false),
            "not_entered" => ("not entered on Kaggle: join and accept the rules".into(), false),
            "tick_error" => (format!("loop error: {}", first_line(&s(inner, "error"))), false),
            "adapter_selftest" => (if inner.get("ok").and_then(|x| x.as_bool()).unwrap_or(false) { "adapter self-test passed".into() } else { "adapter self-test failed".into() }, false),
            "adapter_author_error" => (format!("adapter draft failed: {}", first_line(&s(inner, "error"))), false),
            other => match inner.get("error").and_then(|x| x.as_str()) {
                Some(err) if !err.is_empty() => (format!("{}: {}", crate::fmt::plain(other), first_line(err)), false),
                _ => (crate::fmt::plain(other), false),
            },
        };
        match kind {
            "idle" => {
                self.vm.idle.insert(slug.to_string(), idle_why(&s(inner, "why")));
            }
            "governor_pause" => {
                let why = s(inner, "why");
                self.vm.idle.insert(slug.to_string(), if why.is_empty() { "usage pacing: Claude usage is near its limit".into() } else { format!("usage pacing: {}", crate::fmt::plain(&why)) });
            }
            "not_entered" => {
                self.vm.idle.insert(slug.to_string(), "not entered on Kaggle: join the competition and accept its rules on kaggle.com".into());
            }
            _ if live || kind == "resumed" || kind == "daemon_start" => {
                self.vm.idle.remove(slug);
            }
            _ => {}
        }
        self.vm.activity.insert(slug.to_string(), Activity { text, ts, live });
        if kind == "paused" || kind == "resumed" {
            if let Some(c) = self.vm.comps.iter_mut().find(|c| c.slug == slug) {
                c.activity = if kind == "paused" { "paused".into() } else { "active".into() };
            }
        }
    }

    /// Apply the result of a [`Fetch`]. Errors leave the old data (a mock refuses `quota.get`).
    pub fn apply_fetch(&mut self, f: &Fetch, v: Value) -> bool {
        fn de<T: serde::de::DeserializeOwned>(v: Value) -> Option<T> {
            serde_json::from_value(v).ok()
        }
        match f {
            Fetch::Status => {
                let Some(st) = de::<p::ServiceStatus>(v) else { return false };
                self.vm.service.held = st.held;
                self.vm.service.mock = st.mode == p::ServiceMode::Mock;
                self.vm.service.pid = Some(st.pid);
                if self.vm.service.state == ServiceState::Running || self.vm.service.state == ServiceState::Draining {
                    self.vm.service.state = if st.draining || st.stopping { ServiceState::Draining } else { ServiceState::Running };
                }
                self.vm.status = Some(st);
            }
            Fetch::CompList => {
                let Some(l) = de::<p::CompList>(v) else { return false };
                self.vm.comps = l.comps;
                self.vm.order_rev = l.order_rev;
            }
            Fetch::Gates => {
                let Some(l) = de::<p::GateList>(v) else { return false };
                self.vm.gates = l.gates;
            }
            Fetch::Usage => {
                let Some(u) = de::<p::UsageView>(v) else { return false };
                self.vm.usage = Some(u);
            }
            Fetch::Limits => {
                let Some(l) = de::<p::LimitsView>(v) else { return false };
                if l.adaptive.is_some() {
                    self.vm.adaptive = l.adaptive.clone();
                }
                self.vm.limits = Some(l);
            }
            Fetch::Secrets => {
                let Some(x) = de::<p::SecretsStatus>(v) else { return false };
                self.vm.secrets = Some(x);
            }
            Fetch::Quota => {
                let Some(q) = de::<p::Quota>(v) else { return false };
                self.vm.quota = Some(q);
            }
            Fetch::Ops => {
                let Some(l) = de::<p::OpList>(v) else { return false };
                // The service's list is the truth for its ops; ops it no longer keeps stay.
                for o in l.ops {
                    self.vm.ops.insert(o.op_id.clone(), o);
                }
                self.trim_ops();
            }
            Fetch::Kickoffs => {
                let Some(l) = de::<p::KickoffList>(v) else { return false };
                // A kickoff.get read since replaces the live lines (it stores them).
                self.vm.kickoffs = l.kickoffs;
            }
            Fetch::Exps(slug) => {
                let Some(pg) = de::<p::LedgerPage>(v) else { return false };
                let list = pg.rows.into_iter().map(|r| ExpRef { exp: r.exp, holdout: r.holdout, status: r.status.unwrap_or_default(), idea: r.idea.unwrap_or_default() }).collect();
                self.vm.exps.insert(slug.clone(), list);
            }
            Fetch::Ideas(slug) => {
                let Some(l) = de::<p::IdeasList>(v) else { return false };
                let list = l.ideas.into_iter().map(|i| IdeaRef { id: i.id, text: i.draft.text, status: i.status }).collect();
                self.vm.ideas.insert(slug.clone(), list);
            }
            Fetch::Git(slug) => {
                let Some(g) = de::<p::GitStatus>(v) else { return false };
                self.vm.git.insert(slug.clone(), g);
            }
        }
        self.vm.fetch_err.remove(f);
        true
    }

    /// The handshake answered.
    pub fn connected(&mut self, hello: p::Hello) {
        // Another service process numbers its events again from 1.
        if self.vm.service.pid != Some(hello.pid) {
            self.vm.stamps.clear();
        }
        self.vm.conn = Conn::Connected;
        self.vm.service.state = ServiceState::Running;
        self.vm.service.mock = hello.mode == p::ServiceMode::Mock;
        self.vm.service.held = hello.held;
        self.vm.service.version = Some(hello.version.clone());
        self.vm.service.other_build = !hello.same_build;
        self.vm.service.pid = Some(hello.pid);
        self.vm.service.build = hello.build.clone();
        self.vm.service.home = hello.home.clone();
        self.vm.service.detail = service_detail(self.vm.service.mock, hello.held, &hello.version);
        self.vm.service.log_tail.clear();
        self.vm.hello = Some(hello);
    }

    /// The socket went away (or never answered).
    pub fn disconnected(&mut self) {
        self.vm.conn = Conn::Down;
        self.vm.hello = None;
        for o in self.vm.ops.values_mut().filter(|o| o.state == p::OpState::Running) {
            o.state = p::OpState::Failed;
            o.error = Some("the service went away".into());
        }
    }

    pub fn set_service(&mut self, state: ServiceState, detail: String, log_tail: Vec<String>) {
        if self.vm.conn == Conn::Connected && state != ServiceState::VersionMismatch {
            return;
        }
        self.vm.service.state = state;
        self.vm.service.detail = detail;
        self.vm.service.log_tail = log_tail;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The recorded Titanic replay (fixtures/titanic/replay.jsonl) as events.
    fn replay() -> Vec<p::Event> {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/titanic/replay.jsonl");
        let text = std::fs::read_to_string(path).expect("fixture");
        text.lines()
            .enumerate()
            .map(|(i, l)| {
                let v: Value = serde_json::from_str(l).unwrap();
                p::Event { seq: i as u64 + 1, ts: "2026-11-28T05:40:00Z".into(), topic: s(&v, "topic"), kind: s(&v, "kind"), slug: v.get("slug").and_then(|x| x.as_str()).map(String::from), data: v["data"].clone() }
            })
            .collect()
    }

    fn titanic() -> p::CompSummary {
        p::CompSummary { slug: "titanic".into(), name: "titanic".into(), activity: "active".into(), approved: true, direction: "max".into(), ..Default::default() }
    }

    #[test]
    fn replay_reduces() {
        let mut m = Model::new();
        m.vm.comps = vec![titanic()];
        let evs = replay();
        let mut pings = 0;
        let mut fetches = BTreeSet::new();
        for e in &evs {
            let r = m.apply_event(e);
            pings += r.notices.iter().filter(|n| matches!(n, Notice::Ping { .. })).count();
            fetches.extend(r.fetch);
        }
        assert_eq!(m.vm.seq, evs.len() as u64);
        // 6 gates opened, 5 decided: one stays open (the plan diff), as gate.list says.
        assert_eq!(pings, 6);
        assert_eq!(m.vm.open_gates("titanic"), 1);
        assert_eq!(m.vm.total_open_gates(), 1);
        assert_eq!(m.vm.dot(&m.vm.comps[0]), Dot::Gate);
        // rate_limit lines update the usage meters without a fetch.
        let rd = m.vm.usage.as_ref().unwrap().reading.as_ref().unwrap();
        assert!(rd.five_hour.is_some() && rd.seven_day.is_some());
        // The activity line follows the log, and transcript events mark it live.
        assert!(m.vm.activity.contains_key("titanic"));
        assert!(fetches.contains(&Fetch::CompList) && fetches.contains(&Fetch::Gates));
        // Nothing asked for palette data of an unwatched competition.
        assert!(!fetches.iter().any(|f| matches!(f, Fetch::Exps(_))));
    }

    #[test]
    fn watched_comp_refreshes_palette_data() {
        let mut m = Model::new();
        m.vm.comps = vec![titanic()];
        m.watched.insert("titanic".into());
        m.vm.exps.insert("titanic".into(), vec![]);
        let e = p::Event { seq: 1, ts: "x".into(), topic: topics::LEDGER.into(), kind: kinds::LEDGER_ROW.into(), slug: Some("titanic".into()), data: json!({"exp": "e0009", "status": "scored", "holdout": 0.8}) };
        let r = m.apply_event(&e);
        assert!(r.fetch.contains(&Fetch::Exps("titanic".into())));
        assert_eq!(m.vm.exps["titanic"][0].exp, "e0009");
        assert_eq!(m.vm.comps[0].experiments, 1);
    }

    /// The adaptive line rides on `limits.adaptive` events (transitions only): no fetch, no
    /// timer; other limits events still re-read the profiles.
    #[test]
    fn adaptive_event_sets_the_line_without_a_fetch() {
        let mut m = Model::new();
        let a = p::AdaptiveStatus { enabled: true, active: true, cpu_level: "C1 busy".into(), mem_level: "M0 normal".into(), line: "Throttled: you're busy. Workers yield CPU (you: 9.1 of 16 cores; harness 2 of 4).".into(), ..Default::default() };
        let e = p::Event { seq: 3, ts: "x".into(), topic: topics::LIMITS.into(), kind: kinds::LIMITS_ADAPTIVE.into(), slug: None, data: serde_json::to_value(&a).unwrap() };
        let r = m.apply_event(&e);
        assert!(r.fetch.is_empty(), "{:?}", r.fetch);
        assert_eq!(m.vm.adaptive.as_ref().unwrap().cpu_level, "C1 busy");
        assert_eq!(crate::compute::adaptive_short(&m.vm.adaptive.as_ref().unwrap().line), Some("Throttled: you're busy"));
        let e = p::Event { seq: 4, ts: "x".into(), topic: topics::LIMITS.into(), kind: kinds::LIMITS_CHANGED.into(), slug: None, data: json!({}) };
        assert!(m.apply_event(&e).fetch.contains(&Fetch::Limits));
    }

    #[test]
    fn resync_refetches_everything() {
        let mut m = Model::new();
        let e = p::Event { seq: 99, ts: "x".into(), topic: topics::STREAM.into(), kind: kinds::RESYNC_REQUIRED.into(), slug: None, data: json!({"reason": "queue overflow", "last_seq": 98}) };
        let r = m.apply_event(&e);
        assert!(r.resubscribe);
        for f in Fetch::all() {
            assert!(r.fetch.contains(&f), "{f:?}");
        }
        assert_eq!(m.vm.seq, 0, "a resync event does not advance the cursor");
        assert_eq!(m.vm.resyncs, 1);
    }

    #[test]
    fn ops_lifecycle() {
        let mut m = Model::new();
        let ev = |kind: &str, data: Value| p::Event { seq: 1, ts: "2026-11-29T00:00:00Z".into(), topic: topics::OP.into(), kind: kind.into(), slug: None, data };
        m.apply_event(&ev(kinds::OP_STARTED, json!({"op_id": "op1", "method": "limits.test"})));
        assert_eq!(m.vm.running_ops().count(), 1);
        m.apply_event(&ev(kinds::OP_PROGRESS, json!({"op_id": "op1", "message": "probing"})));
        assert_eq!(m.vm.ops["op1"].progress, vec!["probing"]);
        let r = m.apply_event(&ev(kinds::OP_DONE, json!({"op_id": "op1", "method": "limits.test", "state": "done", "started": "x", "progress": ["probing", "ok"]})));
        assert_eq!(m.vm.running_ops().count(), 0);
        assert!(matches!(&r.notices[0], Notice::OpDone { ok: true, text, .. } if text == "ok"));
        m.apply_event(&ev(kinds::OP_STARTED, json!({"op_id": "op2", "method": "py.setup"})));
        m.disconnected();
        assert_eq!(m.vm.ops["op2"].state, p::OpState::Failed);
    }

    #[test]
    fn op_list_merges_running_ops() {
        let mut m = Model::new();
        assert!(Fetch::all().contains(&Fetch::Ops), "the connect batch reads op.list");
        assert_eq!(Fetch::Ops.method().0, hk_proto::methods::OP_LIST);
        let ok = m.apply_fetch(&Fetch::Ops, json!({"ops": [{"op_id": "op-1", "method": "doctor.run", "state": "running", "started": "2026-11-29T00:00:00Z", "progress": ["bwrap"]}, {"op_id": "op-0", "method": "py.setup", "state": "done", "started": "2026-11-28T00:00:00Z"}]}));
        assert!(ok);
        assert_eq!(m.vm.running_ops().count(), 1);
        assert_eq!(m.vm.ops["op-1"].progress, vec!["bwrap"]);
        // A failed read is kept for the view, and cleared by the next good one.
        m.fetch_failed(&Fetch::Gates, "timed out".into());
        assert_eq!(m.vm.fetch_err.get(&Fetch::Gates).map(String::as_str), Some("timed out"));
        assert!(m.apply_fetch(&Fetch::Gates, json!({"gates": []})));
        assert!(m.vm.fetch_err.is_empty());
    }

    #[test]
    fn meta_and_hold_events() {
        let mut m = Model::new();
        m.vm.comps = vec![titanic()];
        let e = p::Event { seq: 3, ts: "x".into(), topic: topics::COMP.into(), kind: kinds::META_CHANGED.into(), slug: Some("titanic".into()), data: json!({"pinned": true, "display_name": "Titanic"}) };
        m.apply_event(&e);
        assert!(m.vm.comps[0].meta.pinned);
        assert_eq!(m.vm.comps[0].meta.display_name.as_deref(), Some("Titanic"));
        let e = p::Event { seq: 4, ts: "x".into(), topic: topics::SERVICE.into(), kind: kinds::HOLD.into(), slug: None, data: json!({"held": true}) };
        m.vm.conn = Conn::Connected;
        m.apply_event(&e);
        assert!(m.vm.service.held);
        assert!(!m.vm.can_dispatch());
        // Muted competitions do not ping.
        m.vm.comps[0].meta.muted = true;
        let e = p::Event { seq: 5, ts: "x".into(), topic: topics::GATE.into(), kind: kinds::GATE_OPENED.into(), slug: Some("titanic".into()), data: json!({"id": "g9", "kind": "submit", "summary": "Submit e0004"}) };
        assert!(m.apply_event(&e).notices.is_empty());
        assert_eq!(m.vm.open_gates("titanic"), 1);
    }

    #[test]
    fn sidebar_order() {
        let mut m = Model::new();
        let mk = |slug: &str, pinned: bool, order: Option<i64>, archived: bool| {
            let mut c = titanic();
            c.slug = slug.into();
            c.meta.pinned = pinned;
            c.meta.order = order;
            c.meta.archived = archived;
            c
        };
        m.vm.comps = vec![mk("b", false, None, false), mk("a", false, None, false), mk("z", true, None, false), mk("c", false, Some(1), false), mk("old", false, None, true)];
        let order: Vec<&str> = m.vm.sorted(false).iter().map(|c| c.slug.as_str()).collect();
        assert_eq!(order, vec!["z", "c", "a", "b"]);
        assert_eq!(m.vm.sorted(true).len(), 1);
    }

    #[test]
    fn fetch_results_apply() {
        let mut m = Model::new();
        m.vm.service.state = ServiceState::Running;
        assert!(m.apply_fetch(&Fetch::Status, json!({"version": "0.1.0", "pid": 7, "held": true, "mode": "mock", "draining": true})));
        assert!(m.vm.service.mock && m.vm.service.held);
        assert_eq!(m.vm.service.state, ServiceState::Draining);
        assert!(!m.apply_fetch(&Fetch::Quota, json!("nonsense")));
        assert!(m.apply_fetch(&Fetch::Exps("t".into()), json!({"rows": [{"exp": "e0001", "holdout": 0.8}], "total": 1, "columns": [], "direction": "max", "rev": "r"})));
        assert_eq!(m.vm.exps["t"][0].exp, "e0001");
    }

    /// The service line follows hold and release events (it was left at "started paused").
    #[test]
    fn detail_follows_hold_and_release() {
        let mut m = Model::new();
        m.vm.service.version = Some("0.1.0".into());
        let ev = |kind: &str| p::Event { seq: 1, ts: "x".into(), topic: topics::SERVICE.into(), kind: kind.into(), slug: None, data: json!({}) };
        m.apply_event(&ev(kinds::HOLD));
        assert!(m.vm.service.held && m.vm.service.detail.contains("held"));
        m.apply_event(&ev(kinds::RELEASE));
        assert!(!m.vm.service.held);
        assert_eq!(m.vm.service.detail, "hk 0.1.0");
    }

    #[test]
    fn log_events_read_in_plain_words() {
        let mut m = Model::new();
        m.vm.comps = vec![titanic()];
        let mut seq = 0;
        let mut log = |m: &mut Model, kind: &str, data: Value| {
            seq += 1;
            let e = p::Event { seq, ts: "2026-11-29T00:00:00Z".into(), topic: topics::LOG.into(), kind: kind.into(), slug: Some("titanic".into()), data: json!({"ts": "2026-11-29T00:00:00Z", "data": data}) };
            m.apply_event(&e);
            m.vm.activity["titanic"].text.clone()
        };
        assert_eq!(log(&mut m, "idle", json!({"why": "queue empty"})), "waiting: no ideas queued; the strategist adds more on its next turn");
        assert!(m.vm.idle.contains_key("titanic"));
        assert_eq!(log(&mut m, "not_entered", json!({"error": "403"})), "not entered on Kaggle: join and accept the rules");
        assert_eq!(log(&mut m, "tick_error", json!({"error": "boom\ntrace"})), "loop error: boom");
        assert_eq!(log(&mut m, "adapter_selftest", json!({"ok": true})), "adapter self-test passed");
        assert_eq!(log(&mut m, "adapter_selftest", json!({"ok": false})), "adapter self-test failed");
        assert_eq!(log(&mut m, "adapter_author_error", json!({"error": "no files"})), "adapter draft failed: no files");
        assert_eq!(log(&mut m, "gate_open", json!({"kind": "adapter", "id": "g1"})), "waiting for your approval of the adapter");
        assert_eq!(log(&mut m, "corpus_error", json!({"error": "disk full"})), "corpus error: disk full");
        assert_eq!(log(&mut m, "some_new_kind", json!({})), "some new kind");
        log(&mut m, "step_start", json!({"exp": "e0001", "idea": "x"}));
        assert!(!m.vm.idle.contains_key("titanic"), "work started: no longer waiting");
        // rate_limit dates the reading and clears the out-of-date flag.
        m.vm.usage = Some(p::UsageView { stale: true, ..Default::default() });
        log(&mut m, "rate_limit", json!({"status": "allowed", "five_hour": 0.2, "seven_day": 0.4, "resets_at": 10, "seven_day_resets_at": 20}));
        let u = m.vm.usage.as_ref().unwrap();
        assert!(!u.stale);
        assert_eq!(u.reading_ts.as_deref(), Some("2026-11-29T00:00:00Z"));
        assert_eq!(u.reading.as_ref().unwrap().seven_day_resets_at, Some(20));
    }
}
