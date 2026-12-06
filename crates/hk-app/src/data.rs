//! State and messages of the results, Kaggle, compute, objective and records screens
//! (docs/app-plan.md milestones 8–10).
//!
//! These screens read bigger or rarer data than the reducer keeps (the whole ledger, the chart
//! series, an experiment's detail, jobs, tokens, the event log, ...). They ask for it with
//! [`App::call`] and `OnOk::Data(key)`: the reply lands in [`RState::got`] (or
//! [`RState::err`]). It is fetched when a screen first shows it and again when the view model
//! says that competition changed ([`App::r_on_vm`]): event-driven, no timers. The only poll is
//! `limits.status` (live worker meters) every 2 s while a compute view is on screen.
//!
//! Everything the user can change goes through [`RMsg`] and [`App::r_update`]. Writes carry
//! `expect_rev` where the protocol has one; the shared call handling does confirmation, stale
//! revisions and op progress.

use crate::app::{App, Msg, OnOk, Pane, Route, Tone, Undo};
use crate::chart;
use crate::compute::{self, Brush};
use crate::ledger::{self, Preset, Table, View};
use hk_proto::{self as p, methods as m};
use iced::Task;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Instant;

/// One piece of fetched data.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Key {
    Ledger(String),
    Series(String),
    Exp(String, String),
    Diff(String, String),
    Jobs(String),
    Quota,
    Facts(String),
    Audits(String),
    Digest(String),
    Tokens(String),
    Events(String),
    Debug(String, String),
    CompSettings(String),
    ObjStatus(String),
    ObjBank(String),
    LimitsStatus,
    /// `gpu.ledger` (every competition: the weekly pool).
    Gpu,
    /// `package.status` (code competitions).
    Package(String),
    /// `cv.status`: the scheme in force and its split epochs.
    Cv(String),
    /// `notify.settings.get`.
    Notify,
    /// `comp.notes.get`: the competition's free-text notes (G45).
    Notes(String),
    /// `colab.status`: the Colab lane (files only, no network).
    Colab,
    /// `roles.get` without a slug: the global role defaults (Settings › Models).
    Roles,
    /// `concurrency.get`: Claude slots and Kaggle sessions across competitions.
    Concurrency,
    /// `overview.glance`: every competition's glance row (one cached call for the Overview).
    Glance,
    /// `exp.tree`: the trajectory tree of a competition.
    Tree(String),
    /// `stages.funnel`: where a competition's experiments stop.
    Funnel(String),
    /// `compute.occupancy`: who holds each slot now (polled with `since_rev`).
    Occupancy,
    /// A write: on success toast `label` and refetch `then`.
    Wrote(String, Option<Box<Key>>),
    /// `then` of a usage write (`usage.set`: `true`; `usage.refresh`: `false`): on success the
    /// usage view is read again and the pacing edits (saved) are cleared.
    Usage(bool),
}

impl Key {
    /// What the read is, for "Could not refresh …" ("the ledger").
    pub fn what(&self) -> &'static str {
        match self {
            Key::Ledger(_) => "the ledger",
            Key::Series(_) => "the chart",
            Key::Exp(..) => "the experiment",
            Key::Diff(..) => "the diff",
            Key::Jobs(_) => "the jobs",
            Key::Quota => "the Kaggle quota",
            Key::Facts(_) => "the facts",
            Key::Audits(_) => "the audits",
            Key::Digest(_) => "the digest",
            Key::Tokens(_) => "the tokens report",
            Key::Events(_) => "the event log",
            Key::Debug(..) => "the prompt",
            Key::CompSettings(_) => "the settings",
            Key::ObjStatus(_) => "the objective status",
            Key::ObjBank(_) => "the bank",
            Key::LimitsStatus => "the worker scopes",
            Key::Gpu => "the GPU ledger",
            Key::Package(_) => "the package status",
            Key::Cv(_) => "the CV status",
            Key::Notify => "the notification settings",
            Key::Notes(_) => "the notes",
            Key::Colab => "the Colab lane",
            Key::Roles => "the model roles",
            Key::Concurrency => "the slots and sessions",
            Key::Glance => "the overview",
            Key::Tree(_) => "the trajectory tree",
            Key::Funnel(_) => "the stage funnel",
            Key::Occupancy => "the occupancy",
            Key::Wrote(..) | Key::Usage(_) => "the change",
        }
    }

    pub fn slug(&self) -> Option<&str> {
        match self {
            Key::Ledger(s)
            | Key::Series(s)
            | Key::Exp(s, _)
            | Key::Diff(s, _)
            | Key::Jobs(s)
            | Key::Facts(s)
            | Key::Audits(s)
            | Key::Digest(s)
            | Key::Tokens(s)
            | Key::Events(s)
            | Key::Debug(s, _)
            | Key::CompSettings(s)
            | Key::ObjStatus(s)
            | Key::ObjBank(s)
            | Key::Package(s)
            | Key::Notes(s)
            | Key::Tree(s)
            | Key::Funnel(s)
            | Key::Cv(s) => Some(s),
            _ => None,
        }
    }
}

/// Fetched data, typed.
#[derive(Clone, Debug)]
pub enum Got {
    Ledger(Arc<Table>),
    Series(Arc<chart::Data>),
    Exp(Box<p::ExpDetail>),
    Diff(p::ExpDiff),
    Jobs(p::JobsList),
    Quota(p::Quota),
    Facts(p::FactsList),
    Audits(p::AuditsList),
    Digest(p::Digest),
    Tokens(p::TokensReport),
    Events(p::EventsPage),
    Debug(p::DebugContext),
    CompSettings(p::SettingsView),
    ObjStatus(p::ObjectiveStatus),
    ObjBank(p::Bank),
    LimitsStatus(p::LimitsStatus),
    Gpu(Box<p::GpuLedger>),
    Package(Box<p::PackageStatus>),
    Cv(Box<p::CvStatus>),
    Notify(p::NotifySettings),
    Notes(NotesView),
    Colab(p::ColabStatus),
    Roles(Box<p::models::RolesView>),
    Concurrency(p::ConcurrencyView),
    Glance(Arc<p::OverviewGlance>),
    Tree(Arc<p::ExpTree>),
    Funnel(Arc<p::Funnel>),
    Occupancy(p::Occupancy),
}

/// `comp.notes.get` (the proto has no type for it): the notes and the meta revision.
#[derive(Clone, Debug, Default, PartialEq, serde::Deserialize)]
pub struct NotesView {
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub rev: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DetailTab {
    #[default]
    Summary,
    Diff,
    Solution,
}

/// The records pane's tabs (docs/app-plan.md "Other panes").
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    Digest,
    Events,
    Facts,
    Audits,
    Git,
    Sources,
    Cv,
    /// The competition settings editor and notes (G15, G45).
    Settings,
}

impl Tab {
    pub const ALL: [Tab; 8] = [
        Tab::Digest,
        Tab::Events,
        Tab::Facts,
        Tab::Audits,
        Tab::Git,
        Tab::Sources,
        Tab::Cv,
        Tab::Settings,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Tab::Digest => "Digest",
            Tab::Events => "Event log",
            Tab::Facts => "Facts",
            Tab::Audits => "Audits",
            Tab::Git => "Git",
            Tab::Sources => "Sources",
            Tab::Cv => "CV & package",
            Tab::Settings => "Settings",
        }
    }
}

/// What a sidebar row's competition looked like last time (refetch when it changes).
#[derive(Clone, Debug, Default, PartialEq)]
struct Sig {
    experiments: u32,
    champion: Option<String>,
    rev: String,
    exps: usize,
    activity: String,
}

#[derive(Debug, Default)]
pub struct RState {
    pub got: BTreeMap<Key, Got>,
    pub err: BTreeMap<Key, String>,
    pub loading: BTreeSet<Key>,
    /// Ledger views by slug (mirrors `layout.comps.<slug>.ledger`).
    pub views: BTreeMap<String, View>,
    /// Visible row indices by slug (recomputed when the table or the view changes).
    pub vis: BTreeMap<String, Arc<Vec<u32>>>,
    /// The selected ledger row (exp) by slug.
    pub selected: BTreeMap<String, String>,
    /// The experiment detail on screen in the ledger pane.
    pub detail: Option<(String, String)>,
    pub detail_tab: DetailTab,
    pub columns_menu: bool,
    /// An inline menu of the ledger pane: "filter", "more" (copy / export), "display".
    pub menu: Option<&'static str>,
    pub chart: Option<chart::Opts>,
    pub tab: Tab,
    pub events_q: String,
    /// The accumulated event log pages by slug.
    pub events: BTreeMap<String, Vec<p::LogEvent>>,
    /// The Inspect-prompt drawer: (slug, role).
    pub drawer: Option<(String, String)>,
    // compute
    pub limits_edit: BTreeMap<&'static str, String>,
    pub battery_edit: BTreeMap<&'static str, String>,
    pub brush: Option<Brush>,
    pub brushing: bool,
    pub window_name: String,
    pub window_sel: Option<String>,
    pub window_edit: BTreeMap<&'static str, String>,
    pub until: String,
    pub usage_edit: BTreeMap<&'static str, String>,
    /// A usage reload (`usage.refresh`, a live check through `claude`) is in flight.
    pub usage_busy: bool,
    /// The service is not connected (set with each view model): unread data says so instead
    /// of "Loading…".
    pub offline: bool,
    pub status_prev: Option<(Vec<p::ScopeUsage>, f64)>,
    pub status_cur: Option<(Vec<p::ScopeUsage>, f64)>,
    pub tokens_slug: Option<String>,
    // records
    pub git_remote: String,
    pub src: [String; 4],
    // objective
    pub obj_refs: String,
    /// Event-log slugs whose next page is on its way (append instead of replace).
    pub pending_more: BTreeSet<String>,
    sigs: BTreeMap<String, Sig>,
    /// Competition settings typed but not saved: slug → field → text (crate::compset).
    pub cs_edit: BTreeMap<String, BTreeMap<String, String>>,
    /// Global role defaults typed but not saved: `role.field` → text (Settings › Models).
    pub roles_edit: BTreeMap<String, String>,
    /// The open model picker: (scope: a slug, or "" for the global defaults; role).
    pub role_pick: Option<(String, String)>,
    /// The picker's "More models" and "Effort" lists are open.
    pub role_pick_more: bool,
    pub role_pick_effort: bool,
    /// Concurrency typed but not saved (Compute screen).
    pub conc_edit: BTreeMap<&'static str, String>,
    /// The Overview glyph strip item under the pointer: (slug, index).
    pub glance_hover: Option<(String, usize)>,
    /// Live occupancy, built from `compute.occupancy` answers (crate::occupancy).
    pub occ: crate::occupancy::History,
    /// The occupancy lane item under the pointer, in words.
    pub occ_hover: Option<String>,
    /// The trajectory tree's view per competition (docs/app-visual.md (a)).
    pub tree_ui: BTreeMap<String, TreeUi>,
    /// The notes editors, per slug (filled when `comp.notes.get` lands).
    pub notes_edit: BTreeMap<String, iced::widget::text_editor::Content>,
    /// The service process the caches were filled from (G43).
    pub pid: Option<u32>,
    /// Cached data to read again when next shown (a new service process); it stays on screen
    /// until the new read lands.
    pub dirty: BTreeSet<Key>,
}

/// One competition's trajectory tree view: families the user expanded (true) or collapsed
/// (false), Graph or Table, the zoom, and the row under the pointer.
#[derive(Clone, Debug)]
pub struct TreeUi {
    pub user: BTreeMap<String, bool>,
    pub table: bool,
    pub zoom: f32,
    pub hover: Option<String>,
}

impl Default for TreeUi {
    fn default() -> Self {
        TreeUi { user: BTreeMap::new(), table: false, zoom: 1.0, hover: None }
    }
}

/// Messages of these screens.
#[derive(Clone, Debug)]
pub enum RMsg {
    Refresh(Key),
    // ledger
    Sort(String),
    Filter(String),
    Preset(Preset),
    ColumnsMenu(bool),
    /// Open (Some) or close an inline ledger menu.
    Menu(Option<&'static str>),
    ColToggle(String),
    ColMove(String, i32),
    ColResize(String, f32),
    ResetView,
    Select(String),
    OpenExp(String, String),
    CloseDetail,
    DetailTab(DetailTab),
    CopyRow(String),
    CopyVisible,
    ExportCsv,
    // chart
    Range(chart::Range),
    ToggleLog,
    ToggleLb,
    ToggleGap,
    // jobs
    QuotaRead,
    // records
    Tab(Tab),
    EventsQuery(String),
    EventsSearch,
    EventsMore,
    CopyDigest,
    SendDigest,
    GitPush,
    GitRemote(String),
    GitLink,
    SrcEdit(usize, String),
    SrcAdd,
    SrcRemove(p::AllowedSource),
    Drawer(Option<(String, String)>),
    CopyPrompt,
    // compute
    LimitEdit(&'static str, String),
    LimitsSave,
    LimitsReset,
    WindowSel(Option<String>),
    WindowEdit(&'static str, String),
    WindowSave,
    WindowRm(String),
    GridPress(usize, u32),
    GridEnter(usize, u32),
    GridRelease,
    WindowName(String),
    WindowAdd,
    BrushClear,
    OverrideFor(u64),
    UntilEdit(String),
    OverrideUntil,
    OverrideProfile(String),
    OverrideClear,
    BatteryOff,
    BatteryDerived,
    BatteryEdit(&'static str, String),
    BatterySave,
    LimitsTest,
    Poll,
    UsageEdit(&'static str, String),
    UsageSave,
    /// `usage.refresh`: a live check of Claude usage now.
    UsageReload,
    TokensSlug(String),
    /// `colab.set_enabled`: turn the Colab lane on or off.
    ColabEnable(bool),
    GpuRead,
    // notifications (kept by the service: desktop and Slack share quiet hours)
    NotifyDesktop(String),
    NotifySound(String),
    /// `notify.away_only`: Slack only while away from the app (G47).
    NotifyAway(bool),
    // objective
    ObjRefs(String),
    ObjOp(&'static str, Option<String>),
    // competition settings (G15) and notes (G45)
    /// Open the settings editor of a competition (its ⋯ menu).
    CsOpen(String),
    CsEdit(String, String),
    CsReset,
    CsSave,
    // roles: the model/effort picker (docs/app-visual.md §4)
    /// Open (Some((scope, role))) or close the picker; scope is a slug or "" (global).
    RolePick(Option<(String, String)>),
    RolePickMore(bool),
    RolePickEffort(bool),
    /// A picker choice: (scope, role, model, effort).
    RoleChoose(String, String, Option<String>, Option<String>),
    /// A role field typed on a page: (scope, `role.field`, text).
    RoleEdit(String, String, String),
    RolesSave,
    RolesReset,
    /// Concurrency (Compute screen): a field typed, save.
    ConcEdit(&'static str, String),
    ConcSave,
    /// The occupancy lane item under the pointer, in words.
    OccHover(Option<String>),
    /// The pointer over an Overview glyph strip item (or off it).
    GlanceHover(String, Option<usize>),
    /// The trajectory tree: (slug, family, expand: true to open, false to collapse).
    TreeToggle(String, String, bool),
    TreeTable(String, bool),
    TreeZoom(String, f32),
    /// The row under the pointer: an exp id, "family:<key>", or None.
    TreeHover(String, Option<String>),
    NotesEdit(iced::widget::text_editor::Action),
    NotesSave,
}

pub fn method_of(k: &Key) -> (&'static str, Value) {
    match k {
        Key::Ledger(s) => (m::LEDGER_QUERY, json!({"slug": s, "limit": 1_000_000})),
        Key::Series(s) => (m::LEDGER_SERIES, json!({"slug": s, "range": "all"})),
        Key::Exp(s, e) => (m::EXP_GET, json!({"slug": s, "exp": e})),
        Key::Diff(s, e) => (m::EXP_DIFF, json!({"slug": s, "exp": e})),
        Key::Jobs(s) => (m::JOBS_LIST, json!({"slug": s, "limit": 300})),
        Key::Quota => (m::QUOTA_GET, json!({})),
        Key::Facts(s) => (m::FACTS_LIST, json!({"slug": s, "all": true})),
        Key::Audits(s) => (m::AUDITS_LIST, json!({"slug": s})),
        Key::Digest(s) => (m::DIGEST_GET, json!({"slug": s})),
        Key::Tokens(s) => (m::TOKENS_REPORT, json!({"slug": s})),
        Key::Events(s) => (m::EVENTS_QUERY, json!({"slug": s, "limit": 200})),
        Key::Debug(s, r) => (m::DEBUG_CONTEXT, json!({"slug": s, "role": r})),
        Key::CompSettings(s) => (m::COMP_SETTINGS_GET, json!({"slug": s})),
        Key::ObjStatus(s) => (m::OBJECTIVE_STATUS, json!({"slug": s})),
        Key::ObjBank(s) => (m::OBJECTIVE_BANK, json!({"slug": s})),
        Key::LimitsStatus => (m::LIMITS_STATUS, json!({})),
        Key::Gpu => (m::GPU_LEDGER, json!({})),
        Key::Package(s) => (m::PACKAGE_STATUS, json!({"slug": s})),
        Key::Cv(s) => (m::CV_STATUS, json!({"slug": s})),
        Key::Notify => (m::NOTIFY_SETTINGS_GET, json!({})),
        Key::Notes(s) => (m::COMP_NOTES_GET, json!({"slug": s})),
        Key::Colab => (m::COLAB_STATUS, json!({})),
        Key::Roles => (m::ROLES_GET, json!({})),
        Key::Concurrency => (m::CONCURRENCY_GET, json!({})),
        Key::Glance => (m::OVERVIEW_GLANCE, json!({})),
        Key::Tree(s) => (m::EXP_TREE, json!({"slug": s})),
        Key::Funnel(s) => (m::STAGES_FUNNEL, json!({"slug": s})),
        Key::Occupancy => (m::COMPUTE_OCCUPANCY, json!({})),
        Key::Wrote(..) => ("", Value::Null),
        Key::Usage(_) => (m::USAGE_GET, json!({})),
    }
}

/// Decode a reply for `k`.
pub fn decode(k: &Key, v: Value) -> Result<Got, String> {
    fn de<T: serde::de::DeserializeOwned>(v: Value) -> Result<T, String> {
        serde_json::from_value(v).map_err(|e| format!("unexpected reply: {e}"))
    }
    Ok(match k {
        Key::Ledger(_) => Got::Ledger(Arc::new(Table::new(de(v)?))),
        Key::Series(_) => Got::Series(Arc::new(chart::Data::from_series(&de(v)?))),
        Key::Exp(..) => Got::Exp(Box::new(de(v)?)),
        Key::Diff(..) => Got::Diff(de(v)?),
        Key::Jobs(_) => Got::Jobs(de(v)?),
        Key::Quota => Got::Quota(de(v)?),
        Key::Facts(_) => Got::Facts(de(v)?),
        Key::Audits(_) => Got::Audits(de(v)?),
        Key::Digest(_) => Got::Digest(de(v)?),
        Key::Tokens(_) => Got::Tokens(de(v)?),
        Key::Events(_) => Got::Events(de(v)?),
        Key::Debug(..) => Got::Debug(de(v)?),
        Key::CompSettings(_) => Got::CompSettings(de(v)?),
        Key::ObjStatus(_) => Got::ObjStatus(de(v)?),
        Key::ObjBank(_) => Got::ObjBank(de(v)?),
        Key::LimitsStatus => Got::LimitsStatus(de(v)?),
        Key::Gpu => Got::Gpu(Box::new(de(v)?)),
        Key::Package(_) => Got::Package(Box::new(de(v)?)),
        Key::Cv(_) => Got::Cv(Box::new(de(v)?)),
        Key::Notify => Got::Notify(de(v)?),
        Key::Notes(_) => Got::Notes(de(v)?),
        Key::Colab => Got::Colab(de(v)?),
        Key::Roles => Got::Roles(Box::new(de(v)?)),
        Key::Concurrency => Got::Concurrency(de(v)?),
        Key::Glance => Got::Glance(Arc::new(de(v)?)),
        Key::Tree(_) => Got::Tree(Arc::new(de(v)?)),
        Key::Funnel(_) => Got::Funnel(Arc::new(de(v)?)),
        Key::Occupancy => Got::Occupancy(de(v)?),
        Key::Wrote(..) | Key::Usage(_) => return Err("not data".into()),
    })
}

impl RState {
    pub fn table(&self, slug: &str) -> Option<&Arc<Table>> {
        match self.got.get(&Key::Ledger(slug.into())) {
            Some(Got::Ledger(t)) => Some(t),
            _ => None,
        }
    }

    pub fn series(&self, slug: &str) -> Option<&Arc<chart::Data>> {
        match self.got.get(&Key::Series(slug.into())) {
            Some(Got::Series(s)) => Some(s),
            _ => None,
        }
    }

    pub fn funnel(&self, slug: &str) -> Option<&Arc<p::Funnel>> {
        match self.got.get(&Key::Funnel(slug.into())) {
            Some(Got::Funnel(f)) => Some(f),
            _ => None,
        }
    }

    pub fn tree(&self, slug: &str) -> Option<&Arc<p::ExpTree>> {
        match self.got.get(&Key::Tree(slug.into())) {
            Some(Got::Tree(t)) => Some(t),
            _ => None,
        }
    }

    /// A competition's Overview glance row (`overview.glance`).
    pub fn glance(&self, slug: &str) -> Option<&p::GlanceRow> {
        match self.got.get(&Key::Glance) {
            Some(Got::Glance(g)) => g.comps.iter().find(|r| r.slug == slug),
            _ => None,
        }
    }

    pub fn status(&self, k: &Key) -> Status<'_> {
        match (self.got.get(k), self.err.get(k), self.loading.contains(k)) {
            (Some(g), _, _) => Status::Ready(g),
            (None, Some(e), _) => Status::Failed(e, k.clone()),
            (None, None, true) => Status::Loading,
            _ if self.offline => Status::Offline,
            _ => Status::Missing,
        }
    }

    /// The ledger view of `slug` (from layout.json, else the defaults from settings).
    pub fn view(&self, slug: &str) -> View {
        self.views.get(slug).cloned().unwrap_or_default()
    }

    pub fn visible(&self, slug: &str) -> Arc<Vec<u32>> {
        self.vis.get(slug).cloned().unwrap_or_default()
    }

    pub fn opts(&self, s: &crate::settings::Settings) -> chart::Opts {
        self.chart.unwrap_or(chart::Opts {
            range: chart::Range::parse(&s.data.chart_range),
            log: s.data.chart_log,
            lb: s.data.chart_lb,
            gap: s.data.chart_gap,
        })
    }

    fn refilter(&mut self, slug: &str) {
        let v = self.view(slug);
        if let Some(t) = self.table(slug).cloned() {
            self.vis.insert(
                slug.to_string(),
                Arc::new(t.visible(&v, chrono::Utc::now())),
            );
        }
    }
}

pub enum Status<'a> {
    Missing,
    /// Never read, and the service is not connected: nothing will come until it is.
    Offline,
    Loading,
    Ready(&'a Got),
    /// The read failed: the error and the key to read again (Retry).
    Failed(&'a String, Key),
}

/// Which competition a pane shows: the one on screen, else the last opened, else the first.
pub fn pane_slug(app: &App) -> Option<String> {
    app.current_slug()
        .or_else(|| app.tslug.clone())
        .or_else(|| app.sidebar_slugs().first().cloned())
}

/// The tokens report's competition: the one picked, else the one on screen, else the one with
/// the most experiments.
pub fn tokens_slug(app: &App) -> Option<String> {
    app.r.tokens_slug.clone().or_else(|| app.current_slug()).or_else(|| app.tslug.clone()).or_else(|| app.vm.comps.iter().max_by_key(|c| c.experiments).map(|c| c.slug.clone()))
}

fn ro_reason(app: &App) -> &'static str {
    if app.vm.service.mock {
        "read-only: the mock server"
    } else if app.vm.service.held {
        "the service was started paused (nothing is dispatched)"
    } else {
        "not connected"
    }
}

impl App {
    /// Fetch `k` unless it is already in flight.
    pub fn want(&mut self, k: Key) {
        if self.r.loading.contains(&k) || matches!(k, Key::Wrote(..)) {
            return;
        }
        self.r.dirty.remove(&k);
        // The scroll bench replaces the ledger with HK_BENCH_ROWS synthetic rows.
        if let (Key::Ledger(slug), "scroll") = (&k, crate::bench::mode()) {
            let n = std::env::var("HK_BENCH_ROWS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(10_000);
            let slug = slug.clone();
            self.r
                .got
                .insert(k, Got::Ledger(Arc::new(Table::new(ledger::synthetic(n)))));
            // Every row in view, whatever filter was saved.
            self.r.views.insert(
                slug.clone(),
                View::with_columns("exp,ts,status,holdout,delta,lb,family,idea,runtime_s,cost_usd"),
            );
            self.r.refilter(&slug);
            return;
        }
        let (method, mut params) = method_of(&k);
        // Occupancy: only what changed since the last answer comes back.
        if k == Key::Occupancy && !self.r.occ.rev.is_empty() {
            params["since_rev"] = json!(self.r.occ.rev);
        }
        self.r.loading.insert(k.clone());
        self.call(method, params, method.to_string(), OnOk::Data(k));
    }

    /// Fetch `k` if it was never fetched (screens call this from `r_show`).
    pub fn want_once(&mut self, k: Key) {
        if (!self.r.got.contains_key(&k) && !self.r.err.contains_key(&k)) || self.r.dirty.contains(&k) {
            self.want(k);
        }
    }

    /// The app (re)connected (G40, G43). Replies of the old connection never come, and reads
    /// that failed while the service was away are tried again when shown. A new service
    /// process (another `hello.pid`) may hold other data: every cache is read again when next
    /// shown, the old data staying on screen until then.
    pub fn r_reconnected(&mut self) {
        self.r.loading.clear();
        self.r.err.clear();
        self.r.pending_more.clear();
        let pid = self.vm.service.pid;
        if pid != self.r.pid {
            self.r.pid = pid;
            self.r.dirty = self.r.got.keys().cloned().collect();
            self.r.sigs.clear();
        }
    }

    /// Data on screen whose last refresh failed (stale): (key, error).
    pub fn r_stale(&self, slug: Option<&str>) -> Vec<(Key, String)> {
        self.r.err.iter().filter(|(k, _)| self.r.got.contains_key(*k) && (k.slug().is_none() || k.slug() == slug)).map(|(k, e)| (k.clone(), e.clone())).collect()
    }

    /// A reply for a data key.
    pub fn r_reply(&mut self, k: Key, v: Value) -> Task<Msg> {
        self.r.loading.remove(&k);
        if let Key::Wrote(label, then) = k {
            self.toast(label, Tone::Ok);
            if let Some(t) = then {
                // A saved settings form starts over from what the service now has.
                if let Key::CompSettings(s) = &*t {
                    self.r.cs_edit.remove(s);
                }
                if let Key::Notes(s) = &*t {
                    self.r.notes_edit.remove(s);
                }
                if let Key::Roles = &*t {
                    self.r.roles_edit.clear();
                }
                if let Key::Usage(saved) = &*t {
                    // The reply is the new usage view: the model reads it again.
                    if *saved {
                        self.r.usage_edit.clear();
                    } else {
                        self.r.usage_busy = false;
                    }
                    self.send(crate::backend::Cmd::Refresh(crate::model::Fetch::Usage));
                    return Task::none();
                }
                self.want(*t);
            }
            return Task::none();
        }
        match decode(&k, v) {
            Ok(g) => {
                self.r.err.remove(&k);
                if let (Key::Events(slug), Got::Events(pg)) = (&k, &g) {
                    if self.r.pending_more.remove(slug) {
                        self.r
                            .events
                            .entry(slug.clone())
                            .or_default()
                            .extend(pg.events.iter().cloned());
                    } else {
                        self.r.events.insert(slug.clone(), pg.events.clone());
                    }
                }
                if let Got::Occupancy(o) = &g {
                    self.r.occ.apply(o, self.now.timestamp() as f64);
                }
                self.r.got.insert(k.clone(), g);
                if k == Key::LimitsStatus {
                    self.r_status_reading();
                }
                if let Key::Ledger(slug) = &k {
                    self.r_load_view(slug);
                    self.r.refilter(slug);
                }
                if let (Key::Notes(slug), Some(Got::Notes(n))) = (&k, self.r.got.get(&k)) {
                    if !self.r.notes_edit.contains_key(slug) {
                        let c = iced::widget::text_editor::Content::with_text(&n.notes);
                        self.r.notes_edit.insert(slug.clone(), c);
                    }
                }
            }
            Err(e) => {
                self.r.err.insert(k, e);
            }
        }
        Task::none()
    }

    pub fn r_fail(&mut self, k: Key, call_label: &str, msg: String) {
        self.r.loading.remove(&k);
        if let Key::Wrote(label, then) = &k {
            if then.as_deref() == Some(&Key::Usage(false)) {
                self.r.usage_busy = false;
            }
            // The call's own label when it has one ("Settings of titanic"), else the success
            // text up to its colon ("Digest sent to Slack").
            let what = if call_label != label { call_label } else { label.split(':').next().unwrap_or(label) };
            self.toast(format!("{what}: {msg}"), Tone::Err);
            return;
        }
        self.r.err.insert(k, msg);
    }

    fn r_load_view(&mut self, slug: &str) {
        if self.r.views.contains_key(slug) {
            return;
        }
        let fallback = View::with_columns(&self.settings.data.ledger_columns);
        let v = self
            .layout
            .comps
            .get(slug)
            .map(|c| View::from_json(&c.ledger, &fallback))
            .unwrap_or(fallback);
        self.r.views.insert(slug.to_string(), v);
    }

    fn r_save_view(&mut self, slug: &str) {
        let v = self.r.view(slug);
        self.layout
            .comps
            .entry(slug.to_string())
            .or_default()
            .ledger = v.to_json();
        self.save_layout();
        self.r.refilter(slug);
    }

    fn r_edit_view(&mut self, slug: &str, f: impl FnOnce(&mut View)) {
        self.r_load_view(slug);
        if let Some(v) = self.r.views.get_mut(slug) {
            f(v);
        }
        self.r_save_view(slug);
    }

    /// The data a screen needs, fetched when it is first shown (call after a route or pane
    /// change). Cheap when everything is there.
    pub fn r_show(&mut self) {
        if self.vm.conn != crate::model::Conn::Connected {
            return;
        }
        let panes = self.shown_panes();
        let slug = pane_slug(self);
        if self.route == Route::Overview {
            for c in self
                .vm
                .sorted(false)
                .iter()
                .map(|c| c.slug.clone())
                .collect::<Vec<_>>()
            {
                self.want_once(Key::Series(c));
            }
            self.want_once(Key::Glance);
        }
        if self.route == Route::Settings {
            self.want_once(Key::Notify);
            self.want_once(Key::Roles);
            if self.sui.page == "Compute" {
                self.want_once(Key::Colab);
                self.want_once(Key::Concurrency);
            }
        }
        if self.activity_open() {
            self.want_once(Key::LimitsStatus);
            self.want_once(Key::Occupancy);
            self.want_once(Key::Quota);
            if let Some(s) = tokens_slug(self) {
                self.want_once(Key::Tokens(s));
            }
        }
        // The experiment drawer, over any screen.
        if let Some((s, e)) = self.r.detail.clone() {
            self.want_once(Key::Exp(s.clone(), e.clone()));
            self.want_once(Key::Diff(s.clone(), e));
            self.want_once(Key::Ledger(s));
        }
        let Some(slug) = slug else { return };
        for pane in panes {
            self.r_show_pane(pane, &slug);
        }
        if let Some((s, role)) = self.r.drawer.clone() {
            self.want_once(Key::Debug(s, role));
        }
    }

    fn r_show_pane(&mut self, pane: Pane, slug: &str) {
        let slug = slug.to_string();
        match Some(pane) {
            Some(Pane::Map) => self.want_once(Key::Tree(slug.clone())),
            Some(Pane::Ledger) => {
                self.want_once(Key::Funnel(slug.clone()));
                self.want_once(Key::Ledger(slug.clone()));
                self.want_once(Key::Series(slug.clone()));
            }
            Some(Pane::Jobs) => {
                self.want_once(Key::Jobs(slug.clone()));
                // Reads: answered while held (cached) and by the mock (its fixture).
                self.want_once(Key::Quota);
                self.want_once(Key::Gpu);
            }
            Some(Pane::Objective) => {
                self.want_once(Key::ObjStatus(slug.clone()));
                self.want_once(Key::ObjBank(slug.clone()));
            }
            Some(Pane::Records) => self.r_show_tab(&slug),
            _ => {}
        }
    }

    fn r_show_tab(&mut self, slug: &str) {
        let s = slug.to_string();
        match self.r.tab {
            Tab::Digest => self.want_once(Key::Digest(s)),
            Tab::Events => {
                if !self.r.events.contains_key(slug) {
                    self.r_events_search(slug, None);
                }
            }
            Tab::Facts => self.want_once(Key::Facts(s)),
            Tab::Audits => self.want_once(Key::Audits(s)),
            Tab::Git => {
                if !self.vm.git.contains_key(slug) {
                    self.send(crate::backend::Cmd::Refresh(crate::model::Fetch::Git(s)));
                }
            }
            Tab::Sources => self.want_once(Key::CompSettings(s)),
            Tab::Cv => {
                self.want_once(Key::Cv(s.clone()));
                self.want_once(Key::Package(s));
            }
            Tab::Settings => {
                self.want_once(Key::CompSettings(s.clone()));
                self.want_once(Key::Notes(s));
            }
        }
    }

    fn r_events_search(&mut self, slug: &str, cursor: Option<String>) {
        let k = Key::Events(slug.to_string());
        let q = self.r.events_q.trim().to_string();
        let mut params = json!({"slug": slug, "limit": 200});
        if !q.is_empty() {
            params["text"] = json!(q);
        }
        if let Some(c) = &cursor {
            params["cursor"] = json!(c);
        } else {
            self.r.events.remove(slug);
        }
        self.r.loading.insert(k.clone());
        self.call(m::EVENTS_QUERY, params, "events.query", OnOk::Data(k));
    }

    /// The view model changed: refetch what this competition's screens hold when its ledger,
    /// champion or activity moved. Called for every delivered view model (≤ 10/s), so cheap.
    pub fn r_on_vm(&mut self) {
        let comps: Vec<(String, Sig)> = self
            .vm
            .comps
            .iter()
            .map(|c| {
                let sig = Sig {
                    experiments: c.experiments,
                    champion: c.champion.as_ref().map(|x| x.exp.clone()),
                    rev: c.rev.clone(),
                    exps: self.vm.exps.get(&c.slug).map_or(0, |l| l.len()),
                    activity: self
                        .vm
                        .activity
                        .get(&c.slug)
                        .map(|a| a.ts.clone())
                        .unwrap_or_default(),
                };
                (c.slug.clone(), sig)
            })
            .collect();
        for (slug, sig) in comps {
            let old = self.r.sigs.insert(slug.clone(), sig.clone());
            let Some(old) = old else { continue };
            if old == sig {
                continue;
            }
            let ledger_moved = old.experiments != sig.experiments
                || old.champion != sig.champion
                || old.exps != sig.exps
                || old.rev != sig.rev;
            for k in [Key::Ledger(slug.clone()), Key::Series(slug.clone()), Key::Glance, Key::Tree(slug.clone()), Key::Funnel(slug.clone())] {
                if ledger_moved && self.r.got.contains_key(&k) {
                    self.want(k);
                }
            }
            if old.activity != sig.activity || old.rev != sig.rev {
                for k in [Key::Jobs(slug.clone()), Key::ObjStatus(slug.clone()), Key::Gpu, Key::Package(slug.clone()), Key::Cv(slug.clone()), Key::Funnel(slug.clone())] {
                    if self.r.got.contains_key(&k) {
                        self.want(k);
                    }
                }
            }
        }
        if self.vm.conn == crate::model::Conn::Connected {
            if crate::bench::mode() == "scroll" && !self.shown_panes().contains(&Pane::Ledger) {
                self.show_in_tab(Pane::Ledger);
            }
            self.r_show();
        }
    }

    /// Open an experiment's detail in the drawer, over whatever is on screen (palette, links,
    /// the chart, ledger rows, Live's rail, Needs you's "Detail ›"): it never navigates.
    pub fn open_exp(&mut self, slug: &str, exp: &str) {
        self.focus_exp = Some(exp.to_string());
        self.r.detail = Some((slug.to_string(), exp.to_string()));
        self.r.selected.insert(slug.to_string(), exp.to_string());
        self.menu = None;
        self.want(Key::Exp(slug.into(), exp.into()));
        self.want(Key::Diff(slug.into(), exp.into()));
        self.want_once(Key::Ledger(slug.into()));
    }


    fn write(&mut self, method: &str, params: Value, label: impl Into<String>, then: Option<Key>) {
        let label = label.into();
        self.call(
            method,
            params,
            label.clone(),
            OnOk::Data(Key::Wrote(label, then.map(Box::new))),
        );
    }

    fn limits_rev(&self) -> Option<String> {
        self.vm.limits.as_ref().map(|l| l.rev.clone())
    }

    fn patch_from(
        edits: &BTreeMap<&'static str, String>,
    ) -> Result<serde_json::Map<String, Value>, String> {
        let mut patch = serde_json::Map::new();
        for (k, v) in edits {
            patch.insert(k.to_string(), compute::parse_field(k, v)?);
        }
        Ok(patch)
    }

    pub fn r_update(&mut self, msg: RMsg) -> Task<Msg> {
        let slug = pane_slug(self);
        match msg {
            RMsg::Refresh(k) => match &k {
                Key::Events(s) => {
                    let s = s.clone();
                    self.r_events_search(&s, None)
                }
                _ => self.want(k),
            },
            RMsg::Sort(c) => {
                if let Some(s) = slug {
                    self.r_edit_view(&s, |v| v.click_sort(&c));
                }
            }
            RMsg::Filter(q) => {
                if let Some(s) = slug {
                    self.r_edit_view(&s, |v| v.filter = q);
                }
            }
            RMsg::Preset(pr) => {
                if let Some(s) = slug {
                    self.r_edit_view(&s, |v| {
                        v.preset = if v.preset == pr { Preset::All } else { pr }
                    });
                }
            }
            RMsg::ColumnsMenu(b) => self.r.columns_menu = b,
            RMsg::Menu(m) => self.r.menu = if self.r.menu == m { None } else { m },
            RMsg::ColToggle(c) => {
                if let Some(s) = slug {
                    self.r_edit_view(&s, |v| v.toggle(&c));
                }
            }
            RMsg::ColMove(c, d) => {
                if let Some(s) = slug {
                    self.r_edit_view(&s, |v| v.move_col(&c, d));
                }
            }
            RMsg::ColResize(c, w) => {
                if let Some(s) = slug {
                    self.r_edit_view(&s, |v| v.resize(&c, w));
                }
            }
            RMsg::ResetView => {
                if let Some(s) = slug {
                    let d = View::with_columns(&self.settings.data.ledger_columns);
                    self.r_edit_view(&s, |v| *v = d);
                }
            }
            RMsg::Select(e) => {
                if let Some(s) = slug {
                    let again = self.r.selected.get(&s) == Some(&e);
                    self.r.selected.insert(s.clone(), e.clone());
                    // A second click on the selected row opens it.
                    if again {
                        self.open_exp(&s, &e);
                    }
                }
            }
            RMsg::OpenExp(s, e) => self.open_exp(&s, &e),
            RMsg::CloseDetail => {
                self.r.detail = None;
                self.focus_exp = None;
            }
            RMsg::DetailTab(t) => self.r.detail_tab = t,
            RMsg::CopyRow(e) => {
                if let Some(t) = slug.as_ref().and_then(|s| self.r.table(s)).cloned() {
                    if let Some(i) = t.find(&e) {
                        let v = self.r.view(slug.as_deref().unwrap_or_default());
                        let text = format!("{}\n{}", v.columns.join("\t"), t.tsv_row(i, &v));
                        self.toast(format!("{e} copied as TSV"), Tone::Ok);
                        return iced::clipboard::write(text);
                    }
                }
            }
            RMsg::CopyVisible => {
                if let Some(s) = slug {
                    if let Some(t) = self.r.table(&s).cloned() {
                        let (v, idx) = (self.r.view(&s), self.r.visible(&s));
                        self.toast(format!("{} rows copied as TSV", idx.len()), Tone::Ok);
                        return iced::clipboard::write(t.tsv(&idx, &v));
                    }
                }
            }
            RMsg::ExportCsv => {
                if let Some(s) = slug {
                    if let Some(t) = self.r.table(&s).cloned() {
                        let (v, idx) = (self.r.view(&s), self.r.visible(&s));
                        let dir = ledger::expand_home(&self.settings.data.export_dir);
                        let path = dir.join(ledger::export_name(&s, chrono::Utc::now()));
                        let res = std::fs::create_dir_all(&dir).and_then(|_| {
                            crate::paths::write_atomic(&path, t.csv(&idx, &v).as_bytes())
                        });
                        match res {
                            Ok(()) => self.toast(
                                format!("Exported {} rows to {}", idx.len(), path.display()),
                                Tone::Ok,
                            ),
                            Err(e) => self.toast(format!("Export failed: {e}"), Tone::Err),
                        }
                    }
                }
            }
            RMsg::Range(r) => {
                let mut o = self.r.opts(&self.settings);
                o.range = r;
                self.r.chart = Some(o);
            }
            RMsg::ToggleLog | RMsg::ToggleLb | RMsg::ToggleGap => {
                let mut o = self.r.opts(&self.settings);
                match msg {
                    RMsg::ToggleLog => o.log = !o.log,
                    RMsg::ToggleLb => o.lb = !o.lb,
                    _ => o.gap = !o.gap,
                }
                self.r.chart = Some(o);
            }
            RMsg::QuotaRead => {
                // Both copies read again, so this pane, the alerts and the Activity sheet agree.
                self.want(Key::Quota);
                self.send(crate::backend::Cmd::Refresh(crate::model::Fetch::Quota));
            }
            RMsg::GpuRead => self.want(Key::Gpu),
            RMsg::NotifyDesktop(v) => {
                let mut p = json!({"desktop": v});
                if let Some(Got::Notify(n)) = self.r.got.get(&Key::Notify) {
                    p["expect_rev"] = json!(n.rev);
                }
                self.write(m::NOTIFY_SETTINGS_SET, p, format!("Desktop notifications: {v}"), Some(Key::Notify));
            }
            RMsg::NotifySound(v) => {
                let mut p = json!({"sound": v});
                if let Some(Got::Notify(n)) = self.r.got.get(&Key::Notify) {
                    p["expect_rev"] = json!(n.rev);
                }
                self.write(m::NOTIFY_SETTINGS_SET, p, format!("Notification sound: {v}"), Some(Key::Notify));
            }
            RMsg::NotifyAway(on) => {
                let mut p = json!({"away_only": on});
                if let Some(Got::Notify(n)) = self.r.got.get(&Key::Notify) {
                    p["expect_rev"] = json!(n.rev);
                }
                self.write(m::NOTIFY_SETTINGS_SET, p, if on { "Slack only when you are away".to_string() } else { "Slack always".to_string() }, Some(Key::Notify));
            }
            RMsg::Tab(t) => {
                self.r.tab = t;
                if let Some(s) = slug {
                    self.r_show_tab(&s);
                }
            }
            RMsg::EventsQuery(q) => {
                // Filter as you type.
                self.r.events_q = q;
                if let Some(s) = slug {
                    self.r_events_search(&s, None);
                }
            }
            RMsg::EventsSearch => {
                if let Some(s) = slug {
                    self.r_events_search(&s, None);
                }
            }
            RMsg::EventsMore => {
                if let Some(s) = slug {
                    let cur = match self.r.got.get(&Key::Events(s.clone())) {
                        Some(Got::Events(pg)) => pg.next_cursor.clone(),
                        _ => None,
                    };
                    if let Some(c) = cur {
                        // Keep what is shown; the reply appends.
                        self.r.pending_more.insert(s.clone());
                        self.r_events_search(&s, Some(c));
                    }
                }
            }
            RMsg::CopyDigest => {
                if let Some(Got::Digest(d)) = slug.and_then(|s| self.r.got.get(&Key::Digest(s))) {
                    let md = d.markdown.clone();
                    self.toast("Digest copied as markdown", Tone::Ok);
                    return iced::clipboard::write(md);
                }
            }
            RMsg::SendDigest => {
                if let Some(s) = slug {
                    self.write(
                        m::DIGEST_SEND,
                        json!({"slug": s}),
                        format!("Digest sent to Slack: {s}"),
                        None,
                    );
                }
            }
            RMsg::GitPush => {
                if let Some(s) = slug {
                    self.call(
                        m::GIT_PUSH,
                        json!({"slug": s}),
                        format!("Push {s}"),
                        OnOk::Git(s.clone()),
                    );
                }
            }
            RMsg::GitRemote(r) => self.r.git_remote = r,
            RMsg::GitLink => {
                if let Some(s) = slug {
                    let r = self.r.git_remote.trim().to_string();
                    if !r.is_empty() {
                        self.call(
                            m::GIT_LINK,
                            json!({"slug": s, "remote": r}),
                            format!("Link {s} to GitHub"),
                            OnOk::Git(s.clone()),
                        );
                    }
                }
            }
            RMsg::SrcEdit(i, v) => {
                if let Some(x) = self.r.src.get_mut(i) {
                    *x = v;
                }
            }
            RMsg::SrcAdd => {
                if let Some(s) = slug {
                    let [r, kind, lic, note] = self.r.src.clone();
                    if r.trim().is_empty() {
                        self.toast("A source needs a ref (owner/name)", Tone::Err);
                    } else {
                        let rev = match self.r.got.get(&Key::CompSettings(s.clone())) {
                            Some(Got::CompSettings(v)) => Some(v.rev.clone()),
                            _ => None,
                        };
                        let kind = if kind.trim().is_empty() {
                            "dataset".to_string()
                        } else {
                            kind.trim().to_string()
                        };
                        let lic = if lic.trim().is_empty() {
                            "unknown".to_string()
                        } else {
                            lic.trim().to_string()
                        };
                        let mut params = json!({"slug": s, "ref": r.trim(), "kind": kind, "licence": lic, "note": note.trim()});
                        if let Some(rv) = rev {
                            params["expect_rev"] = json!(rv);
                        }
                        self.write(
                            m::COMP_ALLOW,
                            params,
                            format!("Allowed {}", r.trim()),
                            Some(Key::CompSettings(s)),
                        );
                        self.r.src = Default::default();
                    }
                }
            }
            RMsg::SrcRemove(src) => {
                if let Some(s) = slug {
                    let undo = Undo::Call {
                        method: m::COMP_ALLOW.into(),
                        params: json!({"slug": s, "ref": src.reference, "kind": src.kind, "licence": src.licence, "note": src.note}),
                        label: "allow source".into(),
                    };
                    let params = json!({"slug": s, "ref": src.reference, "kind": src.kind, "licence": src.licence, "remove": true});
                    // Removing a source lowers what workers may use: one click, with undo.
                    self.call(
                        m::COMP_ALLOW,
                        params,
                        format!("Remove {}", src.reference),
                        OnOk::Undoable(
                            format!("{} removed from the allowlist", src.reference),
                            undo,
                        ),
                    );
                    self.r.got.remove(&Key::CompSettings(s.clone()));
                    self.want(Key::CompSettings(s));
                }
            }
            RMsg::Drawer(d) => {
                self.r.drawer = d.clone();
                if let Some((s, role)) = d {
                    self.want(Key::Debug(s, role));
                }
            }
            RMsg::CopyPrompt => {
                if let Some((s, role)) = self.r.drawer.clone() {
                    if let Some(Got::Debug(d)) = self.r.got.get(&Key::Debug(s, role)) {
                        let t = format!(
                            "# system prompt\n\n{}\n\n# brief\n\n{}\n\n# command\n\n{}\n",
                            d.system_prompt, d.brief, d.command
                        );
                        self.toast("Prompt copied", Tone::Ok);
                        return iced::clipboard::write(t);
                    }
                }
            }
            // ---- compute ----
            RMsg::LimitEdit(k, v) => {
                self.r.limits_edit.insert(k, v);
            }
            RMsg::LimitsReset => self.r.limits_edit.clear(),
            RMsg::LimitsSave => match Self::patch_from(&self.r.limits_edit) {
                Err(e) => self.toast(e, Tone::Err),
                Ok(patch) if patch.is_empty() => {}
                Ok(patch) => {
                    let mut params = json!({"limits": patch});
                    if let Some(rv) = self.limits_rev() {
                        params["expect_rev"] = json!(rv);
                    }
                    self.r.limits_edit.clear();
                    self.write(
                        m::LIMITS_SET,
                        params,
                        "Default limits saved".to_string(),
                        None,
                    );
                }
            },
            RMsg::WindowSel(w) => {
                self.r.window_sel = w;
                self.r.window_edit.clear();
                self.r.brush = None;
            }
            RMsg::WindowEdit(k, v) => {
                self.r.window_edit.insert(k, v);
            }
            RMsg::WindowSave => {
                let Some(name) = self.r.window_sel.clone() else {
                    return Task::none();
                };
                let Some(w) = self
                    .vm
                    .limits
                    .as_ref()
                    .and_then(|l| l.windows.iter().find(|w| w.name == name))
                    .cloned()
                else {
                    return Task::none();
                };
                let mut edits = self.r.window_edit.clone();
                let days = edits
                    .remove("days")
                    .map(|d| {
                        d.split(',')
                            .map(|x| x.trim().to_string())
                            .filter(|x| !x.is_empty())
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or(w.days.clone());
                let start = edits.remove("start").unwrap_or(w.start.clone());
                let end = edits.remove("end").unwrap_or(w.end.clone());
                let mut full: BTreeMap<&'static str, String> = compute::LIMIT_FIELDS
                    .iter()
                    .map(|(k, _, _)| (*k, compute::field_text(&w.limits, k)))
                    .collect();
                full.extend(edits);
                match Self::patch_from(&full) {
                    Err(e) => self.toast(e, Tone::Err),
                    Ok(patch) => {
                        let mut params = json!({"name": name, "days": days, "start": start, "end": end, "limits": patch});
                        if let Some(rv) = self.limits_rev() {
                            params["expect_rev"] = json!(rv);
                        }
                        self.r.window_edit.clear();
                        self.write(
                            m::LIMITS_WINDOW_UPSERT,
                            params,
                            format!("Window {name} saved"),
                            None,
                        );
                    }
                }
            }
            RMsg::WindowRm(name) => {
                let w = self
                    .vm
                    .limits
                    .as_ref()
                    .and_then(|l| l.windows.iter().find(|w| w.name == name))
                    .cloned();
                let mut params = json!({"name": name});
                if let Some(rv) = self.limits_rev() {
                    params["expect_rev"] = json!(rv);
                }
                let on_ok = match w {
                    Some(w) => OnOk::Undoable(
                        format!("Window {name} removed"),
                        Undo::Call {
                            method: m::LIMITS_WINDOW_UPSERT.into(),
                            params: json!({"name": w.name, "days": w.days, "start": w.start, "end": w.end, "limits": w.limits}),
                            label: "window".into(),
                        },
                    ),
                    None => OnOk::Toast(format!("Window {name} removed")),
                };
                self.call(
                    m::LIMITS_WINDOW_RM,
                    params,
                    format!("Remove window {name}"),
                    on_ok,
                );
                if self.r.window_sel.as_deref() == Some(name.as_str()) {
                    self.r.window_sel = None;
                }
            }
            RMsg::GridPress(d, h) => {
                self.r.brush = Some(Brush {
                    a: (d, h),
                    b: (d, h),
                });
                self.r.brushing = true;
                self.r.window_sel = None;
            }
            RMsg::GridEnter(d, h) => {
                if self.r.brushing {
                    if let Some(b) = &mut self.r.brush {
                        b.b = (d, h);
                    }
                }
            }
            RMsg::GridRelease => {
                if self.r.brushing {
                    self.r.brushing = false;
                    if let Some(b) = self.r.brush {
                        // A click on a window's cell selects that window.
                        if b.a == b.b {
                            let g = compute::grid(
                                self.vm
                                    .limits
                                    .as_ref()
                                    .map(|l| l.windows.as_slice())
                                    .unwrap_or_default(),
                            );
                            if let Some(i) = g[b.a.0][b.a.1 as usize] {
                                self.r.window_sel = self
                                    .vm
                                    .limits
                                    .as_ref()
                                    .and_then(|l| l.windows.get(i))
                                    .map(|w| w.name.clone());
                                self.r.brush = None;
                                return Task::none();
                            }
                        }
                        let taken: Vec<String> = self
                            .vm
                            .limits
                            .as_ref()
                            .map(|l| l.windows.iter().map(|w| w.name.clone()).collect())
                            .unwrap_or_default();
                        self.r.window_name = compute::suggest_name(&b, &taken);
                    }
                }
            }
            RMsg::WindowName(n) => self.r.window_name = n,
            RMsg::BrushClear => self.r.brush = None,
            RMsg::WindowAdd => {
                let Some(b) = self.r.brush else {
                    return Task::none();
                };
                let name = self.r.window_name.trim().to_string();
                if name.is_empty() {
                    self.toast("Name the window first", Tone::Err);
                    return Task::none();
                }
                let (days, start, end) = b.to_window();
                // A new window starts from the default profile with the edits typed in.
                let mut full: BTreeMap<&'static str, String> = match &self.vm.limits {
                    Some(l) => compute::LIMIT_FIELDS
                        .iter()
                        .map(|(k, _, _)| (*k, compute::field_text(&l.default, k)))
                        .collect(),
                    None => BTreeMap::new(),
                };
                full.extend(
                    self.r
                        .window_edit
                        .clone()
                        .into_iter()
                        .filter(|(k, _)| compute::LIMIT_FIELDS.iter().any(|f| f.0 == *k)),
                );
                match Self::patch_from(&full) {
                    Err(e) => self.toast(e, Tone::Err),
                    Ok(patch) => {
                        let mut params = json!({"name": name, "days": days, "start": start, "end": end, "limits": patch});
                        if let Some(rv) = self.limits_rev() {
                            params["expect_rev"] = json!(rv);
                        }
                        self.r.brush = None;
                        self.r.window_edit.clear();
                        self.r.window_sel = Some(name.clone());
                        self.write(
                            m::LIMITS_WINDOW_UPSERT,
                            params,
                            format!("Window {name} added"),
                            None,
                        );
                    }
                }
            }
            RMsg::OverrideFor(secs) => {
                let mut params = json!({"for_s": secs, "profile": "default"});
                if let Some(rv) = self.limits_rev() {
                    params["expect_rev"] = json!(rv);
                }
                self.write(
                    m::LIMITS_OVERRIDE,
                    params,
                    format!("Override for {}", crate::fmt::span(secs as i64)),
                    None,
                );
            }
            RMsg::UntilEdit(t) => self.r.until = t,
            RMsg::OverrideUntil => {
                let at = if self.r.until.trim().is_empty() {
                    "18:00".to_string()
                } else {
                    self.r.until.trim().to_string()
                };
                match compute::next_local(&at, chrono::Utc::now()) {
                    None => self.toast(format!("'{at}' is not a time (HH:MM)"), Tone::Err),
                    Some(exp) => {
                        let mut params = json!({"expires_at": exp, "profile": "default"});
                        if let Some(rv) = self.limits_rev() {
                            params["expect_rev"] = json!(rv);
                        }
                        self.write(
                            m::LIMITS_OVERRIDE,
                            params,
                            format!("Override until {at}"),
                            None,
                        );
                    }
                }
            }
            RMsg::OverrideProfile(pr) => {
                let mut params = json!({"for_s": 7200, "profile": pr});
                if let Some(rv) = self.limits_rev() {
                    params["expect_rev"] = json!(rv);
                }
                self.write(
                    m::LIMITS_OVERRIDE,
                    params,
                    format!("Override: {pr} for 2 h"),
                    None,
                );
            }
            RMsg::OverrideClear => {
                let mut params = json!({"clear": true});
                if let Some(rv) = self.limits_rev() {
                    params["expect_rev"] = json!(rv);
                }
                self.write(
                    m::LIMITS_OVERRIDE,
                    params,
                    "Override ended".to_string(),
                    None,
                );
            }
            RMsg::BatteryOff | RMsg::BatteryDerived => {
                let off = matches!(msg, RMsg::BatteryOff);
                let mut params = if off {
                    json!({"off": true})
                } else {
                    json!({"derived": true})
                };
                if let Some(rv) = self.limits_rev() {
                    params["expect_rev"] = json!(rv);
                }
                self.write(
                    m::LIMITS_BATTERY,
                    params,
                    if off {
                        "Battery profile off"
                    } else {
                        "Battery profile derived from the default"
                    }
                    .to_string(),
                    None,
                );
            }
            RMsg::BatteryEdit(k, v) => {
                self.r.battery_edit.insert(k, v);
            }
            RMsg::BatterySave => match Self::patch_from(&self.r.battery_edit) {
                Err(e) => self.toast(e, Tone::Err),
                Ok(patch) if patch.is_empty() => {}
                Ok(patch) => {
                    let mut params = json!({"limits": patch});
                    if let Some(rv) = self.limits_rev() {
                        params["expect_rev"] = json!(rv);
                    }
                    self.r.battery_edit.clear();
                    self.write(
                        m::LIMITS_BATTERY,
                        params,
                        "Battery profile saved".to_string(),
                        None,
                    );
                }
            },
            RMsg::LimitsTest => {
                self.wizard.limits = Some("running…".into());
                self.call(
                    m::LIMITS_TEST,
                    json!({}),
                    "Limits test",
                    OnOk::Toast("Limits test passed".into()),
                );
            }
            RMsg::Poll => {
                self.want(Key::LimitsStatus);
                self.want(Key::Occupancy);
            }
            RMsg::OccHover(h) => self.r.occ_hover = h,
            RMsg::UsageEdit(k, v) => {
                self.r.usage_edit.insert(k, v);
            }
            RMsg::UsageSave => {
                let mut params = serde_json::Map::new();
                for (k, v) in self.r.usage_edit.clone() {
                    let x = match parse_percent(usage_field_label(k), &v) {
                        Ok(x) => x,
                        Err(e) => {
                            self.toast(e, Tone::Err);
                            return Task::none();
                        }
                    };
                    params.insert(k.to_string(), json!(x));
                }
                if params.is_empty() {
                    return Task::none();
                }
                if let Some(u) = &self.vm.usage {
                    params.insert("expect_rev".into(), json!(u.rev));
                }
                // The edits stay until the save succeeds (a refused save keeps what was typed).
                self.write(
                    m::USAGE_SET,
                    Value::Object(params),
                    "Usage pacing saved".to_string(),
                    Some(Key::Usage(true)),
                );
            }
            RMsg::UsageReload => {
                if self.r.usage_busy {
                    return Task::none();
                }
                self.r.usage_busy = true;
                self.write(m::USAGE_REFRESH, json!({}), "Claude usage reloaded".to_string(), Some(Key::Usage(false)));
            }
            RMsg::TokensSlug(s) => {
                self.r.tokens_slug = Some(s.clone());
                self.want_once(Key::Tokens(s));
            }
            RMsg::ColabEnable(on) => {
                let mut p = json!({"enabled": on});
                if let Some(Got::Colab(c)) = self.r.got.get(&Key::Colab) {
                    p["expect_rev"] = json!(c.rev);
                }
                let label = if on { "Colab lane on" } else { "Colab lane off" };
                self.write(m::COLAB_SET_ENABLED, p, label, Some(Key::Colab));
            }
            RMsg::CsOpen(s) => {
                self.menu = None;
                if self.current_slug().as_deref() != Some(s.as_str()) {
                    self.go(Route::Comp(s.clone()), true);
                }
                self.r.tab = Tab::Settings;
                self.show_in_tab(Pane::Records);
                self.r_show_tab(&s);
            }
            RMsg::CsEdit(k, v) => {
                if let Some(s) = slug {
                    self.r.cs_edit.entry(s).or_default().insert(k, v);
                }
            }
            RMsg::CsReset => {
                if let Some(s) = slug {
                    self.r.cs_edit.remove(&s);
                }
            }
            RMsg::CsSave => {
                if let Some(s) = slug {
                    return self.cs_save(&s);
                }
            }
            RMsg::RolePick(v) => {
                if v != self.r.role_pick {
                    self.r.role_pick_more = false;
                    self.r.role_pick_effort = false;
                }
                self.r.role_pick = v;
            }
            RMsg::RolePickMore(b) => self.r.role_pick_more = b,
            RMsg::RolePickEffort(b) => self.r.role_pick_effort = b,
            RMsg::RoleChoose(scope, role, model, effort) => {
                let shown = self.role_shown(&scope, &format!("{role}.effort"));
                for (k, v) in crate::compset::pick_edits(&role, &shown, model.as_deref(), effort.as_deref()) {
                    self.role_edit(&scope, k, v);
                }
                self.r.role_pick = None;
            }
            RMsg::RoleEdit(scope, k, v) => self.role_edit(&scope, k, v),
            RMsg::RolesReset => self.r.roles_edit.clear(),
            RMsg::RolesSave => return self.roles_save(),
            RMsg::TreeToggle(s, fam, now_collapsed) => {
                // Flip what is shown: a collapsed family opens, an open one collapses.
                self.r.tree_ui.entry(s).or_default().user.insert(fam, now_collapsed);
            }
            RMsg::TreeTable(s, b) => self.r.tree_ui.entry(s).or_default().table = b,
            RMsg::TreeZoom(s, z) => self.r.tree_ui.entry(s).or_default().zoom = z.clamp(0.6, 2.0),
            RMsg::TreeHover(s, h) => self.r.tree_ui.entry(s).or_default().hover = h,
            RMsg::GlanceHover(s, i) => {
                self.r.glance_hover = i.map(|i| (s, i));
            }
            RMsg::ConcEdit(k, v) => {
                self.r.conc_edit.insert(k, v);
            }
            RMsg::ConcSave => {
                let Some(Got::Concurrency(c)) = self.r.got.get(&Key::Concurrency).cloned() else { return Task::none() };
                let mut params = serde_json::Map::new();
                for (i, k) in ["claude_slots", "kaggle_cpu_sessions", "kaggle_gpu_sessions"].into_iter().enumerate() {
                    let Some(v) = self.r.conc_edit.get(k) else { continue };
                    let (lo, hi) = c.ranges[i];
                    match v.trim().parse::<u32>() {
                        Ok(n) if (lo..=hi).contains(&n) => {
                            params.insert(k.to_string(), json!(n));
                        }
                        _ => {
                            self.toast(format!("{}: {lo}–{hi}", crate::ui::compute_view::conc_label(k)), Tone::Err);
                            return Task::none();
                        }
                    }
                }
                if params.is_empty() {
                    return Task::none();
                }
                params.insert("expect_rev".into(), json!(c.rev));
                self.r.conc_edit.clear();
                self.write(m::CONCURRENCY_SET, Value::Object(params), "Concurrency saved (applies at the next service start)", Some(Key::Concurrency));
            }
            RMsg::NotesEdit(a) => {
                if let Some(c) = slug.and_then(|s| self.r.notes_edit.get_mut(&s)) {
                    c.perform(a);
                }
            }
            RMsg::NotesSave => {
                if let Some(s) = slug {
                    let Some(text) = self.r.notes_edit.get(&s).map(|c| c.text().trim_end().to_string()) else { return Task::none() };
                    let mut params = json!({"slug": s, "text": text});
                    if let Some(Got::Notes(n)) = self.r.got.get(&Key::Notes(s.clone())) {
                        if !n.rev.is_empty() {
                            params["expect_rev"] = json!(n.rev);
                        }
                    }
                    self.write(m::COMP_NOTES_SET, params, format!("{s}: notes saved"), Some(Key::Notes(s)));
                }
            }
            RMsg::ObjRefs(t) => self.r.obj_refs = t,
            RMsg::ObjOp(method, task) => {
                if let Some(s) = slug {
                    let mut params = json!({"slug": s});
                    if let Some(t) = &task {
                        params["task"] = json!(t);
                    }
                    if method == m::OBJECTIVE_INGEST {
                        let refs: Vec<String> = self
                            .r
                            .obj_refs
                            .split([',', ' ', '\n'])
                            .map(|x| x.trim().to_string())
                            .filter(|x| !x.is_empty())
                            .collect();
                        if !refs.is_empty() {
                            params["refs"] = json!(refs);
                        }
                    }
                    let what = method.trim_start_matches("objective.").replace('_', " ");
                    let label = match &task {
                        Some(t) => format!("{what} {t}"),
                        None => format!("{what} {s}"),
                    };
                    self.call(
                        method,
                        params,
                        label.clone(),
                        OnOk::Data(Key::Wrote(
                            format!("{label}: done"),
                            Some(Box::new(Key::ObjBank(s))),
                        )),
                    );
                }
            }
        }
        Task::none()
    }

    /// One role field edit: a competition's settings form, or the global defaults ("").
    fn role_edit(&mut self, scope: &str, k: String, v: String) {
        if scope.is_empty() {
            self.r.roles_edit.insert(k, v);
        } else {
            self.r.cs_edit.entry(scope.to_string()).or_default().insert(k, v);
        }
    }

    /// What a role field shows now in a scope (the edit, else the value in force).
    pub fn role_shown(&self, scope: &str, key: &str) -> String {
        let empty = BTreeMap::new();
        if scope.is_empty() {
            match self.r.got.get(&Key::Roles) {
                Some(Got::Roles(v)) => crate::compset::shown(&crate::compset::settings_of_roles(&v.roles), &self.r.roles_edit, key),
                _ => String::new(),
            }
        } else {
            match self.r.got.get(&Key::CompSettings(scope.into())) {
                Some(Got::CompSettings(v)) => crate::compset::shown(&v.settings, self.r.cs_edit.get(scope).unwrap_or(&empty), key),
                _ => String::new(),
            }
        }
    }

    /// Save the global role defaults (`roles.set` without a slug): only the changed fields,
    /// against the revision they were read at. A raise gets the service's confirmation.
    pub fn roles_save(&mut self) -> Task<Msg> {
        let Some(Got::Roles(v)) = self.r.got.get(&Key::Roles).cloned() else {
            self.toast("The role defaults are not loaded yet", Tone::Info);
            return Task::none();
        };
        let pt = match crate::compset::patch(&crate::compset::settings_of_roles(&v.roles), &self.r.roles_edit) {
            Err(e) => {
                self.toast(e, Tone::Err);
                return Task::none();
            }
            Ok(pt) => pt,
        };
        if pt.roles.is_empty() {
            self.r.roles_edit.clear();
            self.toast("Nothing changed", Tone::Info);
            return Task::none();
        }
        let params = json!({"roles": pt.roles, "expect_rev": v.rev});
        self.call(m::ROLES_SET, params, "Global role defaults", OnOk::Data(Key::Wrote("Global role defaults saved".into(), Some(Box::new(Key::Roles)))));
        Task::none()
    }

    /// Save the settings editor of `slug` (G15): only the changed fields, against the revision
    /// it was read at. Turning automatic LB probes on asks first in the app's own words (how
    /// many submissions that allows); any other raise gets the service's confirmation.
    pub fn cs_save(&mut self, slug: &str) -> Task<Msg> {
        let Some(Got::CompSettings(sv)) = self.r.got.get(&Key::CompSettings(slug.into())).cloned() else {
            self.toast("The settings are not loaded yet", Tone::Info);
            return Task::none();
        };
        let edits = self.r.cs_edit.get(slug).cloned().unwrap_or_default();
        let pt = match crate::compset::patch(&sv.settings, &edits) {
            Err(e) => {
                self.toast(e, Tone::Err);
                return Task::none();
            }
            Ok(pt) => pt,
        };
        if crate::compset::is_empty(&pt) {
            self.r.cs_edit.remove(slug);
            self.toast("Nothing changed", Tone::Info);
            return Task::none();
        }
        let params = json!({"slug": slug, "settings": pt, "expect_rev": sv.rev});
        let label = format!("Settings of {slug}");
        let on_ok = OnOk::Data(Key::Wrote(format!("{slug}: settings saved"), Some(Box::new(Key::CompSettings(slug.into())))));
        match crate::compset::probes_turned_on(&sv.settings, &pt) {
            Some(n) => {
                let (b, a) = crate::compset::before_after(&sv.settings, &pt);
                self.confirm = Some(crate::app::Confirm {
                    summary: format!("Turn on automatic LB probes for {slug}? The harness may submit up to {n} probe{} a day without asking (the daily cap minus the reserve).", if n == 1 { "" } else { "s" }),
                    rows: crate::app::diff_rows(&b, &a),
                    method: m::COMP_SETTINGS_SET.into(),
                    params,
                    pending: crate::app::Pending { label, on_ok },
                });
            }
            None => self.call(m::COMP_SETTINGS_SET, params, label, on_ok),
        }
        Task::none()
    }

    /// The poll for live meters: every 2 s while a compute view is on screen and focused.
    pub fn r_subscription(&self) -> Option<iced::Subscription<Msg>> {
        let on = self.activity_open();
        (on && self.focused && !self.minimized && self.vm.conn == crate::model::Conn::Connected)
            .then(|| {
                iced::time::every(std::time::Duration::from_secs(2)).map(|_| Msg::R(RMsg::Poll))
            })
    }

    /// `limits.status` arrived: keep two readings for the CPU meters.
    pub fn r_status_reading(&mut self) {
        if let Some(Got::LimitsStatus(st)) = self.r.got.get(&Key::LimitsStatus) {
            let t = Instant::now()
                .duration_since(*START.get_or_init(Instant::now))
                .as_secs_f64();
            let cur = (st.scopes.clone(), t);
            if self
                .r
                .status_cur
                .as_ref()
                .map(|c| c.0 != cur.0)
                .unwrap_or(true)
            {
                self.r.status_prev = self.r.status_cur.take();
                self.r.status_cur = Some(cur);
            }
        }
    }

    /// Keyboard and palette actions owned by these screens.
    pub fn r_action(&mut self, a: &str) -> bool {
        match a {
            "ledger.export" => {
                self.show_in_tab(Pane::Ledger);
                let _ = self.r_update(RMsg::ExportCsv);
            }
            "records.open" => {
                self.sx.comp.more_jobs = false;
                self.show_in_tab(Pane::Records);
            }
            "inspect.prompt" => {
                if let Some(s) = pane_slug(self) {
                    let _ = self.r_update(RMsg::Drawer(Some((s, "experimenter".into()))));
                }
            }
            _ => return false,
        }
        true
    }

    pub fn ro_reason(&self) -> &'static str {
        ro_reason(self)
    }
}

static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

/// The label a usage pacing field shows ("7-day share"), for its errors.
pub fn usage_field_label(k: &str) -> &'static str {
    match k {
        "seven_day_share" => "7-day share",
        "five_hour_cap" => "5-hour cap",
        "floor" => "Floor",
        _ => "This field",
    }
}

/// A percent typed in a pacing field ("80", "80%", "0.5") as a fraction: always read as a
/// percent ("1" is 1 %, never 100 %), between 0 % and 100 %.
pub fn parse_percent(label: &str, v: &str) -> Result<f64, String> {
    let t = v.trim().trim_end_matches('%').trim();
    let x: f64 = t.parse().map_err(|_| format!("{label}: type a percent, like 80"))?;
    if !(0.0..=100.0).contains(&x) {
        return Err(format!("{label}: between 0% and 100%"));
    }
    Ok(x / 100.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_map_to_methods_and_decode() {
        assert_eq!(method_of(&Key::Ledger("t".into())).0, m::LEDGER_QUERY);
        assert_eq!(method_of(&Key::Series("t".into())).1["range"], "all");
        let g = decode(&Key::Ledger("t".into()), json!({"rows": [{"exp": "e0001", "holdout": 0.8, "status": "scored"}], "total": 1, "columns": [], "direction": "max", "rev": "r"})).unwrap();
        assert!(matches!(g, Got::Ledger(t) if t.len() == 1));
        assert!(decode(&Key::Digest("t".into()), json!({"nope": 1})).is_err());
        assert_eq!(Key::Exp("t".into(), "e1".into()).slug(), Some("t"));
        assert_eq!(Key::Quota.slug(), None);
        assert!(decode(&Key::Usage(true), json!({})).is_err(), "a usage write is not cached data");
    }

    #[test]
    fn percents_are_always_percents() {
        assert_eq!(parse_percent("7-day share", "80").unwrap(), 0.8);
        assert_eq!(parse_percent("7-day share", " 80 % ").unwrap(), 0.8);
        assert_eq!(parse_percent("5-hour cap", "1").unwrap(), 0.01);
        assert_eq!(parse_percent("5-hour cap", "0.5").unwrap(), 0.005);
        assert_eq!(parse_percent("5-hour cap", "100").unwrap(), 1.0);
        assert_eq!(parse_percent("5-hour cap", "120").unwrap_err(), "5-hour cap: between 0% and 100%");
        assert_eq!(parse_percent("7-day share", "lots").unwrap_err(), "7-day share: type a percent, like 80");
        assert_eq!(usage_field_label("seven_day_share"), "7-day share");
    }
}
