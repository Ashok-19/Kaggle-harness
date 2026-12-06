//! The iced application: state, messages and `update`. Views live in [`crate::ui`].
//!
//! A new screen is a [`Route`] arm in `ui::screens::main_view`, a competition view a
//! [`CompTab`] arm in `screens::comp::view`; socket calls go through [`App::call`] (confirmation,
//! stale-revision, undo toast and op tracking are handled for every call).

use crate::backend::{self, Cmd, TUpdate, Update};
use crate::checks::{Check, CheckResult, Level};
use crate::client::RpcError;
use crate::keymap::{self, Chord, Combo, Feed, Keymap, Mods};
use crate::layout::Layout;
use crate::model::{Conn, Fetch, Notice, ServiceState, Vm};
use crate::palette;
use crate::service::Action;
use crate::settings::{self, Settings};
use crate::theme::Tokens;
use crate::tmap::Applier;
use hk_proto::methods as m;
use iced::keyboard::{self, key::Named, Key};
use iced::{event, window, Point, Size, Subscription, Task};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedSender;

// ---------- routes and panes ----------

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    Overview,
    /// Everything waiting on you: decisions (gates), alerts, kickoffs (was the Inbox).
    NeedsYou,
    Settings,
    Comp(String),
    Kickoff,
    Setup,
}

impl Route {
    pub fn key(&self) -> String {
        match self {
            Route::Overview => "overview".into(),
            Route::NeedsYou => "needs".into(),
            Route::Settings => "settings".into(),
            Route::Comp(s) => format!("comp:{s}"),
            Route::Kickoff => "kickoff".into(),
            Route::Setup => "setup".into(),
        }
    }

    pub fn parse(s: &str) -> Route {
        match s {
            // "inbox": the old name, kept for saved layouts and scripts.
            "needs" | "inbox" => Route::NeedsYou,
            // The cross-competition Ideas screen of older versions: ideas are a competition
            // tab now.
            // The Compute screen of older versions: its settings are Settings › Compute now.
            "compute" => Route::Settings,
            "settings" => Route::Settings,
            "kickoff" => Route::Kickoff,
            "setup" => Route::Setup,
            s if s.starts_with("comp:") => Route::Comp(s[5..].split('/').next().unwrap_or("").to_string()),
            _ => Route::Overview,
        }
    }

    /// The tab in a route key such as `comp:titanic/live` (--open, the e2e hook).
    pub fn parse_tab(s: &str) -> Option<CompTab> {
        s.strip_prefix("comp:").and_then(|r| r.split_once('/')).and_then(|(_, t)| CompTab::parse(t))
    }

    pub fn title(&self) -> &'static str {
        match self {
            Route::Overview => "Overview",
            Route::NeedsYou => "Needs you",
            Route::Settings => "Settings",
            Route::Comp(_) => "Competition",
            Route::Kickoff => "New competition",
            Route::Setup => "Setup",
        }
    }
}

/// The side panes of older versions, kept as names only: `--pane`, the e2e hook's `pane`,
/// saved layouts and the keymap's actions map each to the competition tab that hosts its
/// content now ([`Pane::tab`], [`App::show_in_tab`]). Nothing draws a side pane any more.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pane {
    Ledger,
    /// The trajectory tree (docs/app-visual.md (a), `crate::ui::tree_view`).
    Map,
    Ideas,
    Plan,
    Jobs,
    /// Exact-objective competitions: the per-task bank (M10, `crate::ui::objective_view`).
    Objective,
    /// Git, facts, audits, digest, event log, sources (M10, `crate::ui::records`).
    Records,
}

impl Pane {
    pub const ALL: [Pane; 7] = [Pane::Ledger, Pane::Map, Pane::Ideas, Pane::Plan, Pane::Jobs, Pane::Objective, Pane::Records];

    pub fn key(self) -> &'static str {
        match self {
            Pane::Ledger => "ledger",
            Pane::Map => "map",
            Pane::Ideas => "ideas",
            Pane::Plan => "plan",
            Pane::Jobs => "jobs",
            Pane::Objective => "objective",
            Pane::Records => "records",
        }
    }

    pub fn parse(s: &str) -> Option<Pane> {
        Pane::ALL.into_iter().find(|p| p.key() == s)
    }

    pub fn label(self) -> &'static str {
        match self {
            Pane::Ledger => "Ledger & chart",
            Pane::Map => "Trajectories",
            Pane::Ideas => "Ideas & tombstones",
            Pane::Plan => "Plan",
            Pane::Jobs => "Jobs & quota",
            Pane::Objective => "Objective",
            Pane::Records => "Records & digest",
        }
    }

    /// The competition tab that hosts this pane's content now (None: still a side pane).
    pub fn tab(self) -> Option<CompTab> {
        match self {
            Pane::Ledger | Pane::Map | Pane::Objective => Some(CompTab::Progress),
            Pane::Ideas | Pane::Plan => Some(CompTab::Ideas),
            Pane::Jobs | Pane::Records => Some(CompTab::More),
        }
    }

    /// The Lucide icon of the title-bar toggle.
    pub fn icon(self) -> crate::icons::Icon {
        use crate::icons::Icon;
        match self {
            Pane::Ledger => Icon::Table,
            Pane::Map => Icon::GitBranch,
            Pane::Ideas => Icon::Lightbulb,
            Pane::Plan => Icon::Map,
            Pane::Jobs => Icon::CloudCog,
            Pane::Objective => Icon::Target,
            Pane::Records => Icon::ScrollText,
        }
    }
}

/// A competition's tabs (docs/ui-ia-plan.md §R): results, ideas and plan, the live run, the rest.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CompTab {
    #[default]
    Progress,
    Ideas,
    Live,
    More,
}

impl CompTab {
    pub const ALL: [CompTab; 4] = [CompTab::Progress, CompTab::Ideas, CompTab::Live, CompTab::More];

    pub fn key(self) -> &'static str {
        match self {
            CompTab::Progress => "progress",
            CompTab::Ideas => "ideas",
            CompTab::Live => "live",
            CompTab::More => "more",
        }
    }

    /// Lenient: an unknown value is None (a stored layout never fails to load over it).
    pub fn parse(s: &str) -> Option<CompTab> {
        CompTab::ALL.into_iter().find(|t| t.key() == s.trim().to_lowercase())
    }

    pub fn label(self) -> &'static str {
        match self {
            CompTab::Progress => "Progress",
            CompTab::Ideas => "Ideas & Plan",
            CompTab::Live => "Live",
            CompTab::More => "More",
        }
    }
}

/// What the Progress tab shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProgressMode {
    #[default]
    Ledger,
    Tree,
    /// Exact-objective competitions only.
    Objective,
}

impl ProgressMode {
    pub fn key(self) -> &'static str {
        match self {
            ProgressMode::Ledger => "ledger",
            ProgressMode::Tree => "tree",
            ProgressMode::Objective => "objective",
        }
    }

    pub fn parse(s: &str) -> Option<ProgressMode> {
        [ProgressMode::Ledger, ProgressMode::Tree, ProgressMode::Objective].into_iter().find(|m| m.key() == s)
    }
}

// ---------- overlays ----------

#[derive(Clone, Debug, PartialEq)]
pub enum Menu {
    /// The title's dropdown (competition actions).
    Actions,
    /// The same actions from the composer's `+` (opens above the composer).
    Slash,
    /// A sidebar row's ⋯ menu.
    Comp(String),
    Snooze(String),
    Service,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Info,
    Ok,
    Err,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Undo {
    Call { method: String, params: Value, label: String },
    Gate { token: String },
    /// Several calls (Pause all undone: resume exactly the competitions it paused).
    Many { calls: Vec<(String, Value)>, label: String },
}

#[derive(Clone, Debug)]
pub struct Toast {
    pub id: u64,
    pub text: String,
    pub tone: Tone,
    pub undo: Option<Undo>,
    pub until: Instant,
    /// The pointer is over it: the timer waits.
    pub hover: bool,
}

impl Toast {
    /// Errors stay until dismissed (an undo window still runs out).
    pub fn sticky(&self) -> bool {
        self.tone == Tone::Err && self.undo.is_none()
    }
}

/// What to do when a call succeeds.
#[derive(Clone, Debug)]
pub enum OnOk {
    Toast(String),
    Undoable(String, Undo),
    /// Nothing on success, nor on failure (background bookkeeping like "mark seen").
    Silent,
    /// Nothing on success; a failure is a toast (a quiet write the user still relies on).
    ErrorsOnly,
    CopyManifest,
    Git(String),
    Gate(String),
    /// Pause all (true) / Resume all (false): the undo reverses only the competitions the
    /// service reports it changed (`PauseResult::slugs`).
    PauseAll(bool),
    /// Results/compute/records data (crate::data): stored in `App::r`.
    Data(crate::data::Key),
    /// Kickoff, competition, inbox, ideas and plan screens (crate::screens::got).
    Screen(crate::screens::Got),
}

#[derive(Clone, Debug)]
pub struct Pending {
    pub label: String,
    pub on_ok: OnOk,
}

#[derive(Clone, Debug)]
pub struct Confirm {
    pub summary: String,
    /// (key, before, after, changed)
    pub rows: Vec<(String, String, String, bool)>,
    pub method: String,
    pub params: Value,
    pub pending: Pending,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaletteMode {
    All,
    Experiments,
}

#[derive(Clone, Debug)]
pub struct Palette {
    pub mode: PaletteMode,
    pub query: String,
    pub items: Vec<palette::Item>,
    pub cursor: usize,
}

#[derive(Clone, Debug, Default)]
pub struct Wizard {
    pub checks: BTreeMap<Check, CheckResult>,
    pub slack_bot: String,
    pub slack_app: String,
    pub slack_channel: String,
    pub slack_user: String,
    pub slack_team: String,
    pub slack_app_id: String,
    pub slack_digest: String,
    pub git_remote: BTreeMap<String, String>,
    pub limits: Option<String>,
}

#[derive(Clone, Debug)]
pub struct SettingsUi {
    pub page: &'static str,
    pub search: String,
    pub highlight: Option<(&'static str, Instant)>,
    /// Text being typed into text/number/colour rows (committed on Enter or blur).
    pub edits: BTreeMap<&'static str, String>,
    pub quiet: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Drag {
    Sidebar,
}

/// A pane-edge drag: which edge, and (cursor x, width) when it started.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Dragging {
    pub kind: Drag,
    pub start: Option<(f32, f32)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Snooze {
    Hour,
    Morning,
    Off,
}

// ---------- messages ----------

#[derive(Clone, Debug)]
pub enum Msg {
    Backend(Update),
    Key { cands: Vec<Combo>, named: Option<&'static str>, typing: bool },
    WinId(Option<window::Id>),
    Focus(bool),
    Minimized(Option<bool>),
    Resized(Size),
    Moved(Point),
    CloseRequested,
    Maximize,
    Minimize,
    DragWindow,
    ResizeWindow(window::Direction),
    SystemDark(bool),
    Tick,
    /// Re-read the Claude usage every 2 min while the window shows, so the daemon keeps it live.
    UsagePoll,
    Nav(Route),
    Back,
    Forward,
    Act(String),
    TogglePane(Pane),
    /// Switch the competition on screen to a tab.
    Tab(CompTab),
    /// The Activity sheet open or closed.
    Activity(bool),
    PaneExpand,
    PaneClose,
    DragStart(Drag),
    DragMove(Point),
    DragEnd,
    Menu(Option<Menu>),
    ToggleGroup(String),
    // competitions
    Pause(String, bool),
    PauseAll,
    /// The title bar's Pause all: the first click arms it (true), leaving it disarms (false).
    PauseAllArm(bool),
    ResumeAll,
    Pin(String, bool),
    Archive(String, bool),
    Mute(String, bool),
    Snooze(String, Snooze),
    MoveComp(String, i32),
    RenameStart(String),
    RenameInput(String),
    RenameCommit,
    RenameCancel,
    // service
    Service(Action),
    Release,
    /// `service.hold`: stop dispatching new work on a running service (G45).
    Hold,
    /// `comp.rescan`: the service looks for new or changed workspaces now.
    Rescan,
    /// `doctor.run` (a long op): the result opens in a report dialog.
    Doctor,
    /// `op.cancel` for a running long op (G27).
    OpCancel(String),
    /// Read a failed background read again (G40).
    RetryFetch(Fetch),
    /// Close the drain panel (after a failure or once stopped).
    DrainDismiss,
    /// `usage.set {clear_overage}` after a confirmation (G07).
    ClearOverage,
    CloseReport,
    ShowLogs,
    CloseLogs,
    CopyDiagnostics,
    Reconnect,
    // palette and help
    PaletteOpen(PaletteMode),
    PaletteInput(String),
    PalettePick(usize),
    PaletteSubmit,
    PaletteClose,
    Cheatsheet(bool),
    // toasts and dialogs
    ToastUndo(u64),
    /// Undo one gate's held decision (slug, id, its undo token): the card's own Undo.
    GateUndo(String, String, String),
    ToastClose(u64),
    /// The pointer entered (true) or left a toast.
    ToastHover(u64, bool),
    /// An animation frame (only subscribed while something animates).
    Frame,
    /// The pointer entered a tooltip's target: wake once after the hover delay.
    TipArm,
    /// The hover delay passed (the redraw it causes opens the tooltip).
    TipWake,
    Confirm(bool),
    // settings
    SettingsPage(&'static str),
    SettingsSearch(String),
    Set(&'static str, String),
    Edit(&'static str, String),
    Commit(&'static str),
    QuietEdit(String),
    QuietCommit,
    OpenPath(PathBuf),
    ReloadKeymap,
    // setup wizard
    Recheck(Check),
    RecheckAll,
    ClaudeLogin,
    ImportKaggle,
    PySetup,
    LimitsTest,
    CopyManifest,
    SlackEdit(&'static str, String),
    SlackSave(&'static str),
    SlackTest,
    SlackPing,
    GitEdit(String, String),
    GitLink(String),
    SetupDone,
    // inbox
    Gate(String, String, bool),
    Link(hk_ui::Link),
    Copy(String),
    Noop,
    /// `--bench type`: the next keystroke into the composer.
    BenchKey,
    /// Results, Kaggle, compute, objective and records screens (crate::data).
    R(crate::data::RMsg),
    /// Kickoff, competition, inbox, ideas and plan screens (crate::screens).
    S(crate::screens::SMsg),
    /// The test-only automation hook (cargo feature `e2e`, crate::e2e).
    #[cfg(any(test, feature = "e2e"))]
    E2e(crate::e2e::EMsg),
}

/// "Drain and stop" in progress or failed (G42).
#[derive(Clone, Debug, PartialEq)]
pub struct DrainUi {
    pub started: Instant,
    /// The drain call failed: the unit still runs ("Stop anyway").
    pub error: Option<String>,
    /// Drained: the unit is being stopped (`aborted` workers hit the grace limit).
    pub stopping: Option<u64>,
}

// ---------- the app ----------

pub struct Args {
    pub socket: Option<PathBuf>,
    pub bench: Option<String>,
    pub open: Option<String>,
    /// `--pane`: open this right pane at launch.
    pub pane: Option<String>,
    /// `--tab`: the ideas screen's or the records pane's tab at launch.
    pub tab: Option<String>,
    /// `--show`: an overlay or state to open once the first data arrives (screenshots).
    pub show: Option<String>,
}

pub struct App {
    pub tx: UnboundedSender<Cmd>,
    pub vm: Arc<Vm>,
    pub settings: Settings,
    pub layout: Layout,
    pub keymap: Keymap,
    pub chord: Chord,
    pub tk: Tokens,
    pub system_dark: bool,
    pub route: Route,
    pub back: Vec<Route>,
    pub fwd: Vec<Route>,
    pub menu: Option<Menu>,
    pub palette: Option<Palette>,
    pub cheatsheet: bool,
    pub confirm: Option<Confirm>,
    pub logs: Option<String>,
    /// A text report dialog: (title, body) — the `doctor.run` result.
    pub report: Option<(String, String)>,
    pub drain: Option<DrainUi>,
    pub toasts: Vec<Toast>,
    next_toast: u64,
    pub pending: HashMap<u64, Pending>,
    next_req: u64,
    /// Long ops this app started: op_id → label.
    pub my_ops: HashMap<String, String>,
    pub rename: Option<(String, String)>,
    /// The keyboard cursor in the current list (J/K).
    pub cursor: Option<usize>,
    /// `--show`, applied once the service's first view model with competitions arrives.
    pub pending_show: Option<String>,
    /// The F6 region: 0 sidebar, 1 main, 2 right pane, 3 composer.
    pub region: u8,
    pub transcript: hk_ui::Transcript,
    tapply: Applier,
    pub tslug: Option<String>,
    /// The run the transcript shows, and its usage (the Live tab's run panel).
    pub trun: String,
    pub tstats: Option<hk_proto::RunStats>,
    /// The competition whose transcript the backend streams (only while Live is shown).
    pub watching: Option<String>,
    /// The experiment drawer fills the main area (Ctrl+Shift+E).
    pub detail_wide: bool,
    /// The Activity sheet is open (live workers, occupancy, usage, tokens).
    pub activity: bool,
    pub focus_exp: Option<String>,
    pub wizard: Wizard,
    pub sui: SettingsUi,
    pub focused: bool,
    pub minimized: bool,
    /// The user opened Setup themselves (the launch-time Setup may be left for the Overview).
    pub setup_opened_by_user: bool,
    pub win: Option<window::Id>,
    pub drag: Option<Dragging>,
    pub now: chrono::DateTime<chrono::Utc>,
    /// The title bar's Pause all was clicked once at this time: a second click within
    /// [`crate::ui::shell::PAUSE_ARM_S`] pauses every competition.
    pub pause_armed: Option<Instant>,
    /// Gates the user just undid (slug, id) → when: their reopening is not a new-gate ping.
    pub undone_gates: HashMap<(String, String), Instant>,
    pub size: Size,
    pub first_run: bool,
    pub custom_socket: bool,
    /// State of the results, compute, objective and records screens (crate::data).
    pub r: crate::data::RState,
    /// State of the kickoff, competition, inbox, ideas and plan screens (crate::screens).
    pub sx: crate::screens::Sx,
    /// Pane and chevron animations (frames are subscribed only while one is in flight).
    pub motion: crate::motion::Motion,
    /// The last view drew a running spinner (set by `ui::spinner`, cleared at each view).
    pub spin_seen: std::cell::Cell<bool>,
    /// The `--script` runner (cargo feature `e2e`).
    #[cfg(any(test, feature = "e2e"))]
    pub e2e: Option<crate::e2e::Runner>,
}

pub const SEARCH_ID: &str = "settings-search";
pub const PALETTE_ID: &str = "palette-input";
pub const SETTINGS_SCROLL: &str = "settings-scroll";
pub const RENAME_ID: &str = "rename-input";

impl App {
    pub fn new(args: &Args, tx: UnboundedSender<Cmd>) -> (App, Task<Msg>) {
        let (settings, first_run, err) = Settings::load(&crate::paths::settings_file());
        let layout = Layout::load(&crate::paths::layout_file());
        let km_text = std::fs::read_to_string(crate::paths::keymap_file()).ok();
        if km_text.is_none() && first_run {
            let _ = crate::paths::write_atomic(&crate::paths::keymap_file(), Keymap::template().as_bytes());
            let _ = std::fs::create_dir_all(crate::paths::themes_dir());
        }
        if first_run {
            let _ = settings.save(&crate::paths::settings_file());
        }
        let keymap = Keymap::load(&settings.keyboard.preset, km_text.as_deref());
        let tk = Tokens::from_settings(&settings, true);
        let mut transcript = hk_ui::Transcript::with_cache(tk.transcript_style(&settings), hk_ui::DEFAULT_CACHE_ITEMS);
        transcript.set_power(power(&settings));
        let route = match (&args.open, first_run || !layout.setup_done, settings.general.on_launch.as_str()) {
            (Some(r), _, _) => Route::parse(r),
            (None, true, _) => Route::Setup,
            (None, false, "overview") => Route::Overview,
            _ => Route::parse(&layout.route),
        };
        let sx = crate::screens::Sx::load(&layout);
        let mut app = App {
            sx,
            tx,
            vm: Arc::new(Vm::default()),
            settings,
            layout,
            keymap,
            chord: Chord::default(),
            tk,
            system_dark: true,
            route: Route::Overview,
            back: vec![],
            fwd: vec![],
            menu: None,
            palette: None,
            cheatsheet: false,
            confirm: None,
            logs: None,
            report: None,
            drain: None,
            toasts: vec![],
            next_toast: 1,
            pending: HashMap::new(),
            next_req: 1,
            my_ops: HashMap::new(),
            rename: None,
            cursor: None,
            pending_show: args.show.clone(),
            region: 1,
            transcript,
            tapply: Applier::default(),
            tslug: None,
            trun: String::new(),
            tstats: None,
            watching: None,
            detail_wide: false,
            activity: false,
            focus_exp: None,
            wizard: Wizard::default(),
            sui: SettingsUi { page: "General", search: String::new(), highlight: None, edits: BTreeMap::new(), quiet: None },
            focused: true,
            minimized: false,
            setup_opened_by_user: false,
            win: None,
            drag: None,
            now: chrono::Utc::now(),
            pause_armed: None,
            undone_gates: HashMap::new(),
            size: Size::new(1600.0, 960.0),
            first_run,
            custom_socket: args.socket.is_some(),
            r: Default::default(),
            motion: Default::default(),
            spin_seen: Default::default(),
            #[cfg(any(test, feature = "e2e"))]
            e2e: crate::e2e::take_configured(),
        };
        // The layout keeps the window in screen pixels; the view works in zoomed (logical) units.
        let z = app.settings.zoom();
        app.size = Size::new(app.layout.window.width / z, app.layout.window.height / z);
        if let Some(e) = err {
            app.toast(format!("settings file has errors, using defaults: {e}"), Tone::Err);
        }
        for p in app.keymap.problems.clone() {
            app.toast(format!("keymap.toml: {p}"), Tone::Err);
        }
        app.go(route, false);
        if let Some(t) = args.open.as_deref().and_then(Route::parse_tab) {
            app.set_tab(t);
        }
        if args.open.as_deref() == Some("compute") {
            app.sui.page = "Compute";
        }
        // `--pane` (older screenshot lists): the tab that hosts that content.
        if let Some(p) = args.pane.as_deref().and_then(Pane::parse) {
            app.show_in_tab(p);
        }
        match args.tab.as_deref() {
            Some(t) if app.comp_tab() == Some(CompTab::Ideas) && app.sx.ideas.apply_name(t) => {}
            Some(t) if crate::settings::PAGES.iter().any(|p| p.eq_ignore_ascii_case(t)) => {
                app.sui.page = crate::settings::PAGES.iter().find(|p| p.eq_ignore_ascii_case(t)).copied().unwrap_or("General");
            }
            Some(t) => {
                if let Some(x) = crate::data::Tab::ALL.into_iter().find(|x| x.label().to_lowercase().starts_with(&t.to_lowercase()[..t.len().min(5)])) {
                    app.r.tab = x;
                }
            }
            None => {}
        }
        if crate::bench::mode() == "tscroll" {
            let n = std::env::var("HK_BENCH_ITEMS").ok().and_then(|v| v.parse().ok()).unwrap_or(3000);
            for it in crate::bench::synthetic_transcript(n) {
                app.transcript.push(it);
            }
            app.tslug = app.current_slug();
            // The transcript is the Live tab.
            app.sx.comp.tab = CompTab::Live;
        }
        let mut tasks = vec![window::oldest().map(Msg::WinId), iced::system::theme().map(|m| Msg::SystemDark(m != iced::theme::Mode::Light))];
        if app.route == Route::Setup {
            tasks.push(Task::done(Msg::RecheckAll));
        }
        (app, Task::batch(tasks))
    }

    pub fn send(&self, c: Cmd) {
        let _ = self.tx.send(c);
    }

    /// A socket call with the shared handling (confirmation, stale revision, undo, ops).
    pub fn call(&mut self, method: &str, params: Value, label: impl Into<String>, on_ok: OnOk) {
        let req = self.next_req;
        self.next_req += 1;
        self.pending.insert(req, Pending { label: label.into(), on_ok });
        self.send(Cmd::Call { req, method: method.into(), params });
    }

    /// F6: sidebar → main → right pane → composer. The sidebar takes the keyboard cursor;
    /// the pane and the composer take text focus; main drops it (the transcript's keys work).
    fn next_region(&mut self) -> Task<Msg> {
        use iced::widget::operation;
        let has_pane = self.r.detail.is_some() || self.activity;
        let has_composer = self.live_shown();
        for _ in 0..4 {
            self.region = (self.region + 1) % 4;
            match self.region {
                0 if self.layout.sidebar_visible => {
                    self.cursor = Some(self.cursor.unwrap_or(0));
                    return operation::focus("__none__");
                }
                1 => {
                    self.cursor = None;
                    return operation::focus("__none__");
                }
                2 if has_pane => {
                    self.cursor = None;
                    return operation::focus("__none__");
                }
                3 if has_composer => {
                    self.cursor = None;
                    return operation::focus(crate::screens::comp::COMPOSER_ID);
                }
                _ => {}
            }
        }
        Task::none()
    }

    /// `--show X`: open an overlay or a state without input (the screenshot scripts).
    fn apply_show(&mut self, sh: &str) -> Task<Msg> {
        let (what, arg) = sh.split_once(':').unwrap_or((sh, ""));
        match what {
            "palette" => return self.update(Msg::PaletteOpen(PaletteMode::All)),
            "cheatsheet" => self.cheatsheet = true,
            "actions" => self.menu = Some(Menu::Actions),
            "slash" => self.menu = Some(Menu::Slash),
            "service" => self.menu = Some(Menu::Service),
            "comp-menu" => self.menu = self.current_slug().map(Menu::Comp),
            "view" => self.sx.comp.view_menu = true,
            // `run:<name>`: the Live tab's transcript on that run (screenshots).
            "run" => {
                let pick = crate::backend::RunPick::Run(arg.to_string());
                self.sx.comp.pick = pick.clone();
                self.send(Cmd::WatchRun(pick));
            }
            "find" => {
                self.sx.comp.find_open = true;
                self.sx.comp.find_q = arg.to_string();
                if !arg.is_empty() && !self.transcript.is_empty() {
                    self.transcript.find(arg);
                    self.sx.comp.find = self.transcript.find_next();
                }
            }
            "search" => return self.update(Msg::SettingsSearch(arg.to_string())),
            "cursor" => self.cursor = arg.parse().ok(),
            "exp" | "diff" => {
                if let Some(s) = self.current_slug() {
                    self.open_exp(&s, arg);
                    if what == "diff" {
                        self.r.detail_tab = crate::data::DetailTab::Diff;
                    }
                }
            }
            "prompt" => {
                let _ = self.r_action("inspect.prompt");
            }
            "columns" => self.r.columns_menu = true,
            "tree-table" => {
                if let Some(s) = self.current_slug() {
                    self.r.tree_ui.entry(s).or_default().table = true;
                }
            }
            // `role:<scope>/<role>[/more|/effort]`: the model picker open ("" scope: the global page).
            "role" => {
                let mut parts = arg.split('/');
                let (scope, role) = (parts.next().unwrap_or("").to_string(), parts.next().unwrap_or("experimenter").to_string());
                let rest: Vec<&str> = parts.collect();
                self.r.role_pick = Some((scope, role));
                self.r.role_pick_more = rest.contains(&"more");
                self.r.role_pick_effort = rest.contains(&"effort");
            }
            "ledger-menu" => {
                self.r.menu = match arg {
                    "filter" => Some("filter"),
                    "more" => Some("more"),
                    _ => Some("display"),
                }
            }
            _ => {}
        }
        Task::none()
    }

    pub fn toast(&mut self, text: impl Into<String>, tone: Tone) {
        self.toast_undo(text, tone, None);
    }

    pub fn toast_undo(&mut self, text: impl Into<String>, tone: Tone, undo: Option<Undo>) {
        let id = self.next_toast;
        self.next_toast += 1;
        let secs = match (&undo, tone) {
            (Some(_), _) => 8,
            (_, Tone::Err) => 365 * 86400,
            _ => 5,
        };
        self.toasts.push(Toast { id, text: text.into(), tone, undo, until: Instant::now() + Duration::from_secs(secs), hover: false });
        if self.toasts.len() > crate::ui::overlays::MAX_TOASTS {
            self.toasts.remove(0);
        }
    }

    pub fn current_slug(&self) -> Option<String> {
        match &self.route {
            Route::Comp(s) => Some(s.clone()),
            _ => None,
        }
    }

    pub fn save_layout(&mut self) {
        self.layout.route = self.route.key();
        self.send(Cmd::Save { path: crate::paths::layout_file(), contents: self.layout.to_json() });
    }

    fn save_settings(&mut self) {
        self.send(Cmd::Save { path: crate::paths::settings_file(), contents: self.settings.to_toml() });
    }

    /// Re-derive everything that depends on the settings (applied live).
    fn apply_settings(&mut self) {
        self.tk = Tokens::from_settings(&self.settings, self.system_dark);
        // A zoom change keeps the window's screen size: its logical size follows the zoom.
        let z = self.settings.zoom();
        if self.layout.window.width > 0.0 && !self.minimized {
            self.size = Size::new(self.layout.window.width / z, self.layout.window.height / z);
        }
        self.transcript.set_style(self.tk.transcript_style(&self.settings));
        self.transcript.set_power(power(&self.settings));
        if !self.motion_on() {
            self.motion.stop_all();
        }
        let km_text = std::fs::read_to_string(crate::paths::keymap_file()).ok();
        self.keymap = Keymap::load(&self.settings.keyboard.preset, km_text.as_deref());
        self.send(Cmd::Pace(self.pace()));
        self.send(Cmd::Focus(self.focus_report()));
    }

    fn pace(&self) -> Option<Duration> {
        if self.minimized {
            None
        } else if self.focused {
            Some(Duration::from_millis(100))
        } else {
            Some(Duration::from_millis(1000 / self.settings.unfocused_hz.max(1) as u64))
        }
    }

    /// `app.focus`: report focus only when notifications should be skipped while focused.
    /// Undo a gate's decision by its own token (a card's Undo, or the toast that carries it).
    /// The toast with the same token goes, and the gate's reopening does not ping.
    pub fn undo_gate(&mut self, token: String, key: Option<(String, String)>) -> Task<Msg> {
        self.toasts.retain(|t| t.undo.as_ref() != Some(&Undo::Gate { token: token.clone() }));
        let key = key.or_else(|| self.vm.gates.iter().find(|g| g.pending.as_ref().is_some_and(|p| p.token == token)).map(|g| (g.slug.clone(), g.id.clone())));
        if let Some(k) = key {
            self.undone_gates.insert(k, Instant::now());
        }
        self.call(m::GATE_UNDO, json!({"token": token}), "Undo", OnOk::Toast("Decision undone".into()));
        Task::none()
    }

    fn focus_report(&self) -> bool {
        self.focused && !self.minimized && self.settings.notifications.only_unfocused
    }

    pub fn go(&mut self, r: Route, record: bool) {
        if r == self.route {
            return;
        }
        // "Since you last looked" follows the live run: only leaving Live marks it seen.
        self.leave_live();
        // The Overview's gap arrow compares against the gap when you last left it.
        if let Some(c) = self.current_slug().and_then(|s| self.vm.comp(&s).cloned()) {
            if let Some((g, _)) = crate::ui::overview::gap(self, &c) {
                self.layout.comps.entry(c.slug.clone()).or_default().gap_seen = Some(g);
            }
        }
        if record {
            self.back.push(self.route.clone());
            if self.back.len() > 100 {
                self.back.remove(0);
            }
            self.fwd.clear();
        }
        self.route = r;
        self.cursor = None;
        self.menu = None;
        if let Route::Comp(s) = &self.route {
            let s = s.clone();
            if self.tslug.as_deref() != Some(&s) {
                // A new competition follows its live run.
                self.sx.comp.pick = Default::default();
            }
            // The first visit lands on Progress; after that, the tab you left it on.
            let v = self.layout.comps.get(&s).cloned().unwrap_or_default();
            self.sx.comp.tab = v.tab.as_deref().and_then(CompTab::parse).or_else(|| CompTab::parse(&self.settings.general.default_view)).unwrap_or_default();
            self.sx.comp.progress = v.progress.as_deref().and_then(ProgressMode::parse).unwrap_or_default();
            self.sx.comp.rail = !v.panel_closed;
            // The ideas filter: lenient, an unknown value is Queued.
            self.sx.ideas.filter = v.ideas_filter.as_deref().and_then(crate::screens::ideas_model::IdeaFilter::parse).unwrap_or_default();
            self.sx.ideas.research = false;
            self.sx.ideas.focus = None;
        }
        self.sync_watch();
        self.save_layout();
        self.r_show();
        crate::screens::refresh(self);
    }


    /// The comps in sidebar order (not archived), for Ctrl+1..9, J/K and Alt+↑/↓.
    pub fn sidebar_slugs(&self) -> Vec<String> {
        self.vm.sorted(false).iter().map(|c| c.slug.clone()).collect()
    }

    fn list_len(&self) -> usize {
        match self.route {
            Route::NeedsYou => crate::screens::needs::gates(self, self.sx.needs_filter.as_deref()).len(),
            Route::Settings => crate::ui::settings_view::visible_rows(self).len(),
            _ => self.sidebar_slugs().len(),
        }
    }

    fn list_open(&mut self, i: usize) -> Task<Msg> {
        match self.route {
            Route::NeedsYou => {
                // The same order J/K walk (and the filter): open its competition with the
                // decision strip expanded.
                let slug = crate::screens::needs::gates(self, self.sx.needs_filter.as_deref()).get(i).map(|g| g.slug.clone());
                if let Some(s) = slug {
                    self.go(Route::Comp(s), true);
                    self.sx.comp.strip_open = true;
                }
                Task::none()
            }
            Route::Settings => {
                let rows = crate::ui::settings_view::visible_rows(self);
                if let Some(r) = rows.get(i) {
                    self.sui.page = r.page;
                    self.sui.highlight = Some((r.key, Instant::now()));
                }
                Task::none()
            }
            _ => {
                if let Some(s) = self.sidebar_slugs().get(i).cloned() {
                    self.go(Route::Comp(s), true);
                }
                Task::none()
            }
        }
    }

    /// Animations allowed (the reduce-motion setting is off, or auto on mains power).
    pub fn motion_on(&self) -> bool {
        !self.transcript.reduce_motion()
    }

    /// Open the tab that hosts `p` (the old side panes are tabs now).
    pub(crate) fn set_pane(&mut self, p: Option<Pane>) {
        if let Some(p) = p {
            self.show_in_tab(p);
        }
    }

    // ---------- competition tabs ----------

    /// The tab on screen: a competition (not in kickoff) is open.
    pub fn comp_tab(&self) -> Option<CompTab> {
        let Route::Comp(s) = &self.route else { return None };
        if crate::screens::kickoff::in_kickoff(self, s) {
            return None;
        }
        Some(self.sx.comp.tab)
    }

    /// The Activity sheet is on screen.
    pub fn activity_open(&self) -> bool {
        self.activity
    }

    /// The live transcript is on screen.
    pub fn live_shown(&self) -> bool {
        self.comp_tab() == Some(CompTab::Live)
    }

    /// The content the current competition tab shows, by its old pane names. Every read keyed
    /// on "what is shown" asks this (with `live_shown`, `activity_open` and the drawer).
    pub fn shown_panes(&self) -> Vec<Pane> {
        let mut v: Vec<Pane> = vec![];
        match self.comp_tab() {
            Some(CompTab::Progress) => v.push(match self.sx.comp.progress {
                ProgressMode::Ledger => Pane::Ledger,
                ProgressMode::Tree => Pane::Map,
                ProgressMode::Objective => Pane::Objective,
            }),
            Some(CompTab::Ideas) => v.extend([Pane::Plan, Pane::Ideas]),
            Some(CompTab::More) => v.push(if self.sx.comp.more_jobs { Pane::Jobs } else { Pane::Records }),
            _ => {}
        }
        v
    }

    /// Switch the competition on screen to `t` (remembered per competition).
    pub fn set_tab(&mut self, t: CompTab) {
        let Some(s) = self.current_slug() else { return };
        if self.sx.comp.tab != t {
            if t != CompTab::Live {
                self.leave_live();
            }
            self.sx.comp.tab = t;
            self.sx.comp.view_menu = false;
        }
        self.layout.comps.entry(s).or_default().tab = Some(t.key().to_string());
        self.sync_watch();
        self.save_layout();
        self.r_show();
        crate::screens::refresh(self);
    }

    /// The ideas list's filter, remembered per competition.
    pub fn set_ideas_filter(&mut self, f: crate::screens::ideas_model::IdeaFilter) {
        self.sx.ideas.filter = f;
        self.sx.ideas.research = false;
        if let Some(s) = self.current_slug() {
            self.layout.comps.entry(s).or_default().ideas_filter = Some(f.key().to_string());
            self.save_layout();
        }
        crate::screens::refresh(self);
    }

    pub fn set_progress(&mut self, m: ProgressMode) {
        self.sx.comp.progress = m;
        if let Some(s) = self.current_slug() {
            self.layout.comps.entry(s).or_default().progress = Some(m.key().to_string());
        }
        self.set_tab(CompTab::Progress);
    }

    /// Open the tab (and mode or section) that hosts `p`'s content, in the competition on
    /// screen or the last one opened.
    pub fn show_in_tab(&mut self, p: Pane) {
        let Some(t) = p.tab() else { return };
        let slug = self.current_slug().or_else(|| self.tslug.clone()).or_else(|| self.sidebar_slugs().first().cloned());
        let Some(slug) = slug else {
            self.toast("Open a competition first", Tone::Info);
            return;
        };
        if self.current_slug().as_deref() != Some(&slug) {
            self.go(Route::Comp(slug), true);
        }
        match p {
            Pane::Ledger => self.set_progress(ProgressMode::Ledger),
            Pane::Map => self.set_progress(ProgressMode::Tree),
            Pane::Objective => self.set_progress(ProgressMode::Objective),
            Pane::Jobs | Pane::Records => {
                self.sx.comp.more_jobs = p == Pane::Jobs;
                self.set_tab(t);
            }
            _ => self.set_tab(t),
        }
    }

    /// Leaving the live transcript: remember its scroll and mark the competition seen.
    fn leave_live(&mut self) {
        if !self.live_shown() {
            return;
        }
        let Some(old) = self.current_slug() else { return };
        crate::screens::comp::remember(self, &old);
        let seq = self.vm.seq;
        if self.vm.can_write() || self.vm.service.mock {
            self.call(m::COMP_SEEN, json!({"slug": old, "seq": seq}), "mark seen", OnOk::Silent);
        }
    }

    /// Stream the transcript only while Live is on screen; Progress, Ideas and More never
    /// read the log or the runs.
    pub fn sync_watch(&mut self) {
        let want = if self.live_shown() || crate::bench::mode() == "tscroll" { self.current_slug() } else { None };
        if want != self.watching {
            if want.is_some() {
                // A fresh watch follows the live run.
                self.sx.comp.pick = Default::default();
            }
            self.watching = want.clone();
            self.send(Cmd::Watch(want));
        }
    }

    // ---------- palette ----------

    pub fn palette_items(&self, mode: PaletteMode) -> Vec<palette::Item> {
        use palette::{Item, Kind};
        let mut v = vec![];
        let km = &self.keymap;
        if mode == PaletteMode::All {
            for (r, label, act) in [(Route::Overview, "Overview", "nav.overview"), (Route::NeedsYou, "Needs you", "nav.inbox"), (Route::Settings, "Settings", "nav.settings"), (Route::Setup, "Setup wizard", ""), (Route::Kickoff, "New competition (kickoff)", "")] {
                v.push(Item::new(format!("screen:{}", r.key()), Kind::Screen, label, "screen").hint(km.hint(act)));
            }
            for (i, c) in self.vm.sorted(false).iter().enumerate() {
                let hint = (i < 9).then(|| km.hint(&format!("comp.{}", i + 1))).flatten();
                v.push(Item::new(format!("comp:{}", c.slug), Kind::Competition, c.name.clone(), format!("{} · {} · {}", c.competition, c.phase, c.activity)).hint(hint));
            }
            for c in self.vm.sorted(true) {
                v.push(Item::new(format!("comp:{}", c.slug), Kind::Competition, c.name.clone(), "archived"));
            }
            for (id, label, _) in keymap::ACTIONS {
                if id.starts_with("comp.") && id.len() == 6 || id.starts_with("list.") || *id == "palette.open" {
                    continue;
                }
                v.push(Item::new(format!("action:{id}"), Kind::Action, *label, "action").hint(km.hint(id)));
            }
            for a in [Action::Start, Action::StartPaused, Action::Stop, Action::DrainStop, Action::Restart, Action::Install, Action::Upgrade] {
                v.push(Item::new(format!("service:{}", a.label()), Kind::Action, format!("Service: {}", a.label()), crate::service::unit()));
            }
            v.push(Item::new("action:service.logs", Kind::Action, "Service: logs", "journalctl"));
            v.push(Item::new("action:service.hold", Kind::Action, "Service: hold dispatch", "service.hold"));
            v.push(Item::new("action:service.checks", Kind::Action, "Service: run checks", "doctor.run"));
            v.push(Item::new("action:service.rescan", Kind::Action, "Service: rescan competitions", "comp.rescan"));
            for r in settings::SCHEMA {
                v.push(Item::new(format!("setting:{}", r.key), Kind::Setting, r.label, format!("Settings › {} · {}", r.page, r.help)));
            }
        }
        for (slug, list) in &self.vm.exps {
            for e in list {
                let d = format!("{slug} · {}{}", e.holdout.map(|h| format!("{h:.5} · ")).unwrap_or_default(), if e.idea.is_empty() { e.status.clone() } else { e.idea.chars().take(80).collect() });
                v.push(Item::new(format!("exp:{slug}:{}", e.exp), Kind::Experiment, e.exp.clone(), d));
            }
        }
        if mode == PaletteMode::All {
            for (slug, list) in &self.vm.ideas {
                for i in list.iter().filter(|i| i.status != "withdrawn") {
                    v.push(Item::new(format!("idea:{slug}:{}", i.id), Kind::Idea, i.text.chars().take(90).collect::<String>(), format!("{slug} · {} · {}", i.id, i.status)));
                }
            }
        }
        v
    }

    pub fn palette_results(&self) -> Vec<&palette::Item> {
        match &self.palette {
            None => vec![],
            Some(p) => palette::rank(&p.items, &p.query, &self.layout.recent, 50),
        }
    }

    fn palette_pick(&mut self, id: String) -> Task<Msg> {
        self.palette = None;
        self.layout.touch_recent(&id);
        self.save_layout();
        let (kind, rest) = id.split_once(':').unwrap_or((&id, ""));
        match kind {
            "screen" => self.go(Route::parse(rest), true),
            "comp" => self.go(Route::Comp(rest.into()), true),
            "action" if rest == "service.logs" => return self.update(Msg::ShowLogs),
            "action" if rest == "service.hold" => return self.update(Msg::Hold),
            "action" if rest == "service.checks" => return self.update(Msg::Doctor),
            "action" if rest == "service.rescan" => return self.update(Msg::Rescan),
            "action" => return self.action(rest),
            "service" => {
                if let Some(a) = [Action::Start, Action::StartPaused, Action::Stop, Action::DrainStop, Action::Restart, Action::Install, Action::Upgrade].into_iter().find(|a| a.label() == rest) {
                    return self.update(Msg::Service(a));
                }
            }
            "setting" => {
                if let Some(r) = settings::row(rest) {
                    self.go(Route::Settings, true);
                    self.sui.search.clear();
                    self.sui.page = r.page;
                    self.sui.highlight = Some((r.key, Instant::now()));
                    return crate::ui::settings_view::scroll_to(self, r.key);
                }
            }
            "exp" => {
                if let Some((slug, exp)) = rest.split_once(':') {
                    self.go(Route::Comp(slug.into()), true);
                    self.focus_exp = Some(exp.into());
                    self.open_exp(slug, exp);
                }
            }
            "idea" => {
                if let Some((slug, id)) = rest.split_once(':') {
                    self.go(Route::Comp(slug.into()), true);
                    // Under the filter its status shows in, highlighted.
                    let status = self.vm.ideas.get(slug).and_then(|l| l.iter().find(|i| i.id == id).map(|i| i.status.clone()));
                    if let Some(st) = status {
                        self.set_ideas_filter(crate::screens::ideas_model::IdeaFilter::of_status(&st));
                    }
                    self.sx.ideas.research = false;
                    self.sx.ideas.focus = Some(id.to_string());
                    self.set_pane(Some(Pane::Ideas));
                }
            }
            _ => {}
        }
        Task::none()
    }

    // ---------- actions (keymap, palette, buttons) ----------

    pub fn action(&mut self, a: &str) -> Task<Msg> {
        match a {
            "palette.open" => return self.update(Msg::PaletteOpen(PaletteMode::All)),
            "goto.experiment" => return self.update(Msg::PaletteOpen(PaletteMode::Experiments)),
            "nav.back" => return self.update(Msg::Back),
            "nav.forward" => return self.update(Msg::Forward),
            "nav.overview" => self.go(Route::Overview, true),
            "nav.inbox" => self.go(Route::NeedsYou, true),
            "nav.ideas" => self.show_in_tab(Pane::Ideas),
            "comp.tab.live" | "comp.tab.more" | "comp.tab.next" | "comp.tab.prev" | "progress.tree" => {
                let slug = self.current_slug().or_else(|| self.tslug.clone()).or_else(|| self.sidebar_slugs().first().cloned());
                let Some(slug) = slug else {
                    self.toast("Open a competition first", Tone::Info);
                    return Task::none();
                };
                if self.current_slug().as_deref() != Some(slug.as_str()) {
                    self.go(Route::Comp(slug), true);
                }
                let i = CompTab::ALL.iter().position(|t| *t == self.sx.comp.tab).unwrap_or(0);
                match a {
                    "comp.tab.live" => self.set_tab(CompTab::Live),
                    "comp.tab.more" => self.set_tab(CompTab::More),
                    "comp.tab.next" => self.set_tab(CompTab::ALL[(i + 1) % 4]),
                    "comp.tab.prev" => self.set_tab(CompTab::ALL[(i + 3) % 4]),
                    _ => self.set_progress(ProgressMode::Tree),
                }
            }
            "nav.compute" => {
                self.activity = !self.activity;
                self.r_show();
            }
            "settings.compute" => {
                self.activity = false;
                self.go(Route::Settings, true);
                self.sui.search.clear();
                self.sui.page = "Compute";
                self.r_show();
            }
            "nav.settings" => self.go(Route::Settings, true),
            "nav.ledger" => {
                if self.current_slug().is_none() {
                    if let Some(s) = self.sidebar_slugs().first().cloned() {
                        self.go(Route::Comp(s), true);
                    }
                }
                self.set_pane(Some(Pane::Ledger));
            }
            a if a.starts_with("comp.") && a.len() == 6 => {
                let n: usize = a[5..].parse().unwrap_or(0);
                if let Some(s) = self.sidebar_slugs().get(n.saturating_sub(1)).cloned() {
                    self.go(Route::Comp(s), true);
                }
            }
            "comp.pause" => {
                if let Some(c) = self.current_slug().and_then(|s| self.vm.comp(&s).cloned()) {
                    return self.update(Msg::Pause(c.slug.clone(), c.activity != "paused"));
                }
                self.toast("Open a competition first", Tone::Info);
            }
            "pause.all" => return self.update(Msg::PauseAll),
            "comp.move_up" | "comp.move_down" => {
                if let Some(s) = self.current_slug() {
                    return self.update(Msg::MoveComp(s, if a == "comp.move_up" { -1 } else { 1 }));
                }
            }
            "comp.rename" => {
                if let Some(s) = self.current_slug() {
                    return self.update(Msg::RenameStart(s));
                }
            }
            "list.next" | "list.prev" | "list.first" | "list.last" | "list.page_down" | "list.page_up" => {
                let n = self.list_len();
                if n > 0 {
                    let c = self.cursor.map(|c| c.min(n - 1));
                    self.cursor = Some(match a {
                        "list.next" => c.map_or(0, |c| (c + 1).min(n - 1)),
                        "list.prev" => c.map_or(n - 1, |c| c.saturating_sub(1)),
                        "list.first" => 0,
                        "list.last" => n - 1,
                        "list.page_down" => c.map_or(0, |c| (c + 10).min(n - 1)),
                        _ => c.map_or(0, |c| c.saturating_sub(10)),
                    });
                }
            }
            "list.open" => {
                if let Some(i) = self.cursor {
                    return self.list_open(i);
                }
            }
            "sidebar.toggle" => {
                self.layout.sidebar_visible = !self.layout.sidebar_visible;
                let (on, now) = (self.motion_on(), Instant::now());
                if self.layout.sidebar_visible {
                    self.motion.closing_sidebar = false;
                    self.motion.start(crate::motion::Key::Sidebar, 0.0, 1.0, on, now);
                } else {
                    self.motion.closing_sidebar = on;
                    self.motion.start(crate::motion::Key::Sidebar, 1.0, 0.0, on, now);
                }
                self.save_layout();
            }
            "focus.region" => return self.next_region(),
            "pane.expand" => return self.update(Msg::PaneExpand),
            "pane.close" => return self.update(Msg::PaneClose),
            "zoom.in" | "zoom.out" | "zoom.reset" => {
                self.settings.zoom_step(match a {
                    "zoom.in" => 1,
                    "zoom.out" => -1,
                    _ => 0,
                });
                self.save_settings();
                // Hairlines, icon sizes and the logical window size follow the zoom.
                self.apply_settings();
                self.toast(format!("Zoom {}%", self.settings.appearance.zoom), Tone::Info);
            }
            "undo" => {
                if let Some(t) = self.toasts.iter().rev().find(|t| t.undo.is_some()) {
                    let id = t.id;
                    return self.update(Msg::ToastUndo(id));
                }
            }
            "help.keys" => self.cheatsheet = !self.cheatsheet,
            "transcript.find" | "transcript.next" => {
                if let Some(t) = crate::screens::action(self, a) {
                    return t;
                }
            }
            a if self.r_action(a) => {}
            _ => {}
        }
        Task::none()
    }

    // ---------- replies ----------

    fn reply(&mut self, req: u64, method: String, params: Value, result: Result<Value, RpcError>) -> Task<Msg> {
        let Some(p) = self.pending.remove(&req) else { return Task::none() };
        if let OnOk::Screen(g) = p.on_ok {
            return crate::screens::got(self, g, p.label, method, params, result);
        }
        match result {
            Err(e) => {
                if let Some(c) = e.needs_confirmation() {
                    self.confirm = Some(Confirm { rows: diff_rows(&c.before, &c.after), summary: c.summary, method, params, pending: p });
                } else if e.is_stale() {
                    self.toast(format!("{}: changed elsewhere, reloaded", p.label), Tone::Info);
                    self.send(Cmd::Refresh(Fetch::CompList));
                    self.send(Cmd::Refresh(Fetch::Gates));
                    // A form saved against an old revision: read it again (the edits stay).
                    if let OnOk::Data(crate::data::Key::Wrote(_, Some(t))) = p.on_ok {
                        self.want(*t);
                    }
                } else if let OnOk::Data(k) = p.on_ok {
                    self.r_fail(k, &p.label, crate::fmt::service_error(e.code, &e.message));
                } else if !matches!(p.on_ok, OnOk::Silent) {
                    self.toast(format!("{}: {}", p.label, crate::fmt::service_error(e.code, &e.message)), Tone::Err);
                }
            }
            Ok(v) => {
                if let Some(op) = v.get("op_id").and_then(|o| o.as_str()) {
                    self.my_ops.insert(op.into(), p.label.clone());
                    self.toast(format!("{} started", p.label), Tone::Info);
                    return Task::none();
                }
                match p.on_ok {
                    OnOk::Data(k) => return self.r_reply(k, v),
                    // Routed to crate::screens::got at the top of `reply`.
                    OnOk::Screen(_) => {}
                    OnOk::Silent | OnOk::ErrorsOnly => {}
                    OnOk::Toast(t) => self.toast(t, Tone::Ok),
                    OnOk::Undoable(t, u) => self.toast_undo(t, Tone::Ok, Some(u)),
                    OnOk::PauseAll(paused) => {
                        let slugs: Vec<String> = serde_json::from_value::<hk_proto::PauseResult>(v).map(|r| r.slugs).unwrap_or_default();
                        let (text, undo) = pause_all_undo(paused, &slugs);
                        self.toast_undo(text, Tone::Ok, undo);
                    }
                    OnOk::CopyManifest => {
                        let text = v.get("manifest").and_then(|m| m.as_str()).unwrap_or_default().to_string();
                        self.toast("Slack manifest copied: paste it at api.slack.com/apps → Create New App → From a manifest", Tone::Ok);
                        return iced::clipboard::write(text);
                    }
                    OnOk::Git(slug) => {
                        self.toast(format!("{slug}: git linked"), Tone::Ok);
                        self.send(Cmd::Refresh(Fetch::Git(slug)));
                    }
                    OnOk::Gate(text) => {
                        let token = v.get("undo_token").and_then(|t| t.as_str()).map(String::from);
                        let until = v.get("undo_until").and_then(|t| t.as_str()).map(String::from);
                        let undo = token.map(|token| Undo::Gate { token });
                        let id = self.next_toast;
                        self.toast_undo(text, Tone::Ok, undo);
                        // The undo window is the service's (60 s for irreversible gates).
                        if let (Some(t), Some(u)) = (self.toasts.iter_mut().find(|t| t.id == id), until.and_then(|u| crate::fmt::secs_until(&u, chrono::Utc::now()))) {
                            t.until = Instant::now() + Duration::from_secs(u.clamp(1, 120) as u64);
                        }
                    }
                }
            }
        }
        Task::none()
    }

    fn notices(&mut self, ns: Vec<Notice>) -> Task<Msg> {
        let mut tasks = vec![];
        for n in ns {
            match n {
                Notice::Ping { slug, gate, summary } => {
                    // A gate the user just undid reopens: that is not news.
                    self.undone_gates.retain(|_, t| t.elapsed() < Duration::from_secs(UNDONE_QUIET_S));
                    if self.undone_gates.remove(&(slug.clone(), gate)).is_some() {
                        continue;
                    }
                    let snoozed = self.vm.comp(&slug).and_then(|c| c.meta.snooze_until.clone()).and_then(|u| crate::fmt::secs_until(&u, chrono::Utc::now())).map(|s| s > 0).unwrap_or(false);
                    if !self.focused && !snoozed {
                        if let Some(id) = self.win {
                            tasks.push(window::request_user_attention(id, Some(window::UserAttention::Informational)));
                        }
                    }
                    if self.focused && !snoozed {
                        self.toast(format!("{slug}: {summary}"), Tone::Info);
                    }
                }
                Notice::OpDone { op_id, method, ok, text, result } => {
                    let label = self.my_ops.remove(&op_id);
                    if method == m::LIMITS_TEST {
                        self.wizard.limits = Some(if ok { format!("passed: {text}") } else { format!("failed: {text}") });
                    }
                    if method == m::DOCTOR_RUN && label.is_some() {
                        let body = result.as_ref().and_then(|r| r.get("text")).and_then(|t| t.as_str()).map(String::from).unwrap_or_else(|| text.clone());
                        self.report = Some(("Service checks".into(), body));
                    }
                    if let Some(l) = label {
                        self.toast(format!("{l}: {text}"), if ok { Tone::Ok } else { Tone::Err });
                    }
                }
                Notice::NewChampion { slug, exp } => {
                    if self.focused {
                        self.toast(format!("{slug}: new champion {exp}"), Tone::Ok);
                    }
                }
                Notice::GateFailed { slug, gate, error } => {
                    self.toast(gate_failed_text(&slug, &gate, &error), Tone::Err);
                }
                Notice::Resynced => {}
            }
        }
        Task::batch(tasks)
    }

    /// The first transcript item written after `t` (by the items' timestamps).
    pub fn tapply_first_after(&self, t: chrono::DateTime<chrono::Utc>) -> Option<usize> {
        self.tapply.first_after(t)
    }

    fn transcript_update(&mut self, u: TUpdate) {
        if crate::bench::mode() == "tscroll" {
            return; // the bench's synthetic transcript stays
        }
        if u.reset || self.tslug.as_deref() != Some(&u.slug) {
            self.transcript = hk_ui::Transcript::with_cache(self.tk.transcript_style(&self.settings), self.settings.transcript_mem_items.clamp(500, 20000));
            self.transcript.set_power(power(&self.settings));
            if !self.settings.general.collapse_tools {
                self.transcript.set_all_tools_expanded(true);
            }
            self.tapply.reset();
            self.tslug = Some(u.slug.clone());
            self.tstats = None;
        }
        self.trun = u.run.clone();
        if let Some(st) = u.stats {
            self.tstats = Some(st);
        }
        self.tapply.apply(&mut self.transcript, u.ops);
        if !self.settings.general.follow_tail && u.reset {
            self.transcript.scroll_to_item(0);
        }
        crate::screens::on_transcript(self, &u.run, u.reset);
    }

    /// "Show more" answered: the full input or result of a call, if its run is still shown.
    pub fn tool_full(&mut self, slug: &str, run: &str, id: String, out: bool, text: String) {
        if self.tslug.as_deref() == Some(slug) && self.trun == run {
            self.tapply.apply(&mut self.transcript, vec![crate::tmap::TOp::Full { id, out, text }]);
        }
    }

    // ---------- update ----------

    pub fn update(&mut self, msg: Msg) -> Task<Msg> {
        match msg {
            Msg::Backend(u) => match u {
                Update::Vm(vm) => {
                    let first = self.vm.conn != Conn::Connected && vm.conn == Conn::Connected;
                    self.vm = vm;
                    self.r.offline = self.vm.conn != Conn::Connected;
                    if first {
                        // Retry what failed while away; a new service process re-reads all.
                        self.r_reconnected();
                        crate::screens::reconnected(self);
                        self.watching = None;
                        self.sync_watch();
                    }
                    self.r_on_vm();
                    crate::screens::on_vm(self);
                    // A service with competitions is set up, whether or not the wizard's Done was
                    // pressed: stop opening on Setup at every launch (6 Dec 2026).
                    if setup_settled(self.layout.setup_done, self.vm.conn == Conn::Connected, self.vm.comps.len()) {
                        self.layout.setup_done = true;
                        if self.route == Route::Setup && !self.setup_opened_by_user {
                            self.go(Route::Overview, false);
                        }
                        self.save_layout();
                    }
                    if self.vm.conn == Conn::Connected && !self.vm.comps.is_empty() {
                        if let Some(sh) = self.pending_show.take() {
                            return self.apply_show(&sh);
                        }
                    }
                }
                Update::Notices(ns) => return self.notices(ns),
                Update::Reply { req, method, params, result } => return self.reply(req, method, params, result),
                Update::Transcript(t) => self.transcript_update(t),
                Update::ServiceDone { action, result } => {
                    if action == Action::DrainStop || action == Action::Stop {
                        // The unit stopped (or did not): the drain panel has done its job.
                        if result.is_ok() || self.drain.as_ref().is_some_and(|d| d.error.is_none()) {
                            self.drain = None;
                        }
                    }
                    match result {
                        Ok(t) => self.toast(format!("{}: {t}", action.label()), Tone::Ok),
                        Err(t) => self.toast(t, Tone::Err),
                    }
                }
                Update::Drain(d) => match d {
                    backend::DrainUpdate::Started => self.drain = Some(DrainUi { started: Instant::now(), error: None, stopping: None }),
                    backend::DrainUpdate::Drained { aborted } => {
                        if let Some(dr) = &mut self.drain {
                            dr.stopping = Some(aborted);
                        }
                    }
                    backend::DrainUpdate::Failed(e) => {
                        let started = self.drain.as_ref().map(|d| d.started).unwrap_or_else(Instant::now);
                        self.drain = Some(DrainUi { started, error: Some(e), stopping: None });
                    }
                    backend::DrainUpdate::Ended => self.drain = None,
                },
                Update::Logs(t) => self.logs = Some(t),
                Update::Check(c) => {
                    self.wizard.checks.insert(c.check, c);
                }
                Update::Info(r) => match r {
                    Ok(t) => self.toast(t, Tone::Ok),
                    Err(t) => self.toast(t, Tone::Err),
                },
                Update::FocusWindow => {
                    if let Some(id) = self.win {
                        return Task::batch([window::minimize(id, false), window::gain_focus(id)]);
                    }
                }
            },
            Msg::Key { cands, named, typing } => {
                if let Some(t) = crate::screens::key(self, &cands, named, typing) {
                    return t;
                }
                if named == Some("escape") {
                    return self.escape();
                }
                if let Some(p) = &mut self.palette {
                    match named {
                        Some("down") => {
                            p.cursor += 1;
                            return Task::none();
                        }
                        Some("up") => {
                            p.cursor = p.cursor.saturating_sub(1);
                            return Task::none();
                        }
                        _ => {}
                    }
                }
                if self.confirm.is_some() && named == Some("enter") && !typing {
                    return self.update(Msg::Confirm(true));
                }
                let overlay = self.palette.is_some() || self.confirm.is_some() || self.logs.is_some();
                match self.keymap.feed(&mut self.chord, &cands, Instant::now(), typing || overlay) {
                    Feed::Action(a) => {
                        if overlay && !matches!(a.as_str(), "palette.open" | "goto.experiment" | "zoom.in" | "zoom.out" | "zoom.reset") {
                            return Task::none();
                        }
                        return self.action(&a);
                    }
                    Feed::Pending | Feed::None => {}
                }
            }
            Msg::WinId(id) => {
                self.win = id;
                if self.layout.window.maximized {
                    if let Some(id) = id {
                        return window::maximize(id, true);
                    }
                }
            }
            Msg::Focus(f) => {
                self.send(Cmd::Presence(f));
                self.focused = f;
                if f {
                    self.minimized = false;
                }
                self.send(Cmd::Pace(self.pace()));
                self.send(Cmd::Focus(self.focus_report()));
                if !f {
                    if let Some(id) = self.win {
                        return window::is_minimized(id).map(Msg::Minimized);
                    }
                }
            }
            Msg::Minimized(mz) => {
                self.minimized = mz.unwrap_or(false);
                self.send(Cmd::Pace(self.pace()));
            }
            Msg::Resized(s) => {
                self.size = s;
                if s.width > 0.0 && s.height > 0.0 {
                    self.minimized = false;
                    // iced reports the size in zoomed units: store it unzoomed (main divides
                    // by the zoom again when it opens the window).
                    let z = self.settings.zoom();
                    self.layout.window.width = s.width * z;
                    self.layout.window.height = s.height * z;
                    self.save_layout();
                }
                if let Some(id) = self.win {
                    return window::is_maximized(id).map(|mx| Msg::Set("__maximized", mx.to_string()));
                }
            }
            Msg::Moved(p) => {
                let z = self.settings.zoom();
                self.layout.window.x = Some(p.x * z);
                self.layout.window.y = Some(p.y * z);
                self.save_layout();
            }
            Msg::CloseRequested => {
                // Write what must survive synchronously, then stop the backend and exit.
                self.layout.route = self.route.key();
                let _ = crate::paths::write_atomic(&crate::paths::layout_file(), self.layout.to_json().as_bytes());
                self.send(Cmd::Quit);
                return iced::exit();
            }
            Msg::Maximize => {
                if let Some(id) = self.win {
                    return window::toggle_maximize(id);
                }
            }
            Msg::Minimize => {
                if let Some(id) = self.win {
                    self.minimized = true;
                    self.send(Cmd::Pace(None));
                    return window::minimize(id, true);
                }
            }
            Msg::DragWindow => {
                if let Some(id) = self.win {
                    return window::drag(id);
                }
            }
            Msg::ResizeWindow(d) => {
                if let Some(id) = self.win {
                    return window::drag_resize(id, d);
                }
            }
            Msg::SystemDark(d) => {
                self.system_dark = d;
                if self.settings.appearance.theme == "system" {
                    self.apply_settings();
                }
            }
            Msg::UsagePoll => self.send(Cmd::Refresh(Fetch::Usage)),
            Msg::Tick => {
                self.now = chrono::Utc::now();
                let now = Instant::now();
                // A hovered toast waits; the others run out.
                for t in self.toasts.iter_mut().filter(|t| t.hover) {
                    t.until = t.until.max(now + Duration::from_secs(2));
                }
                self.toasts.retain(|t| t.until > now);
                if self.pause_armed.is_some_and(|t| now.duration_since(t) >= Duration::from_secs(crate::ui::shell::PAUSE_ARM_S)) {
                    self.pause_armed = None;
                }
                if self.sui.highlight.is_some_and(|(_, t)| now.duration_since(t) > crate::ui::settings_view::HIT_FADE_END) {
                    self.sui.highlight = None;
                }
            }
            Msg::Nav(r) => {
                if r == Route::Setup {
                    self.setup_opened_by_user = true;
                }
                self.go(r, true);
                if self.route == Route::Setup {
                    return Task::done(Msg::RecheckAll);
                }
            }
            Msg::Back => {
                if let Some(r) = self.back.pop() {
                    let cur = self.route.clone();
                    self.go(r, false);
                    self.fwd.push(cur);
                }
            }
            Msg::Forward => {
                if let Some(r) = self.fwd.pop() {
                    let cur = self.route.clone();
                    self.go(r, false);
                    self.back.push(cur);
                }
            }
            Msg::Act(a) => return self.action(&a),
            Msg::Tab(t) => self.set_tab(t),
            Msg::Activity(on) => {
                self.activity = on;
                self.r_show();
            }
            Msg::TogglePane(p) => self.show_in_tab(p),
            // The experiment drawer, when open, is what these keys act on.
            Msg::PaneExpand if self.r.detail.is_some() => self.detail_wide = !self.detail_wide,
            Msg::PaneClose if self.r.detail.is_some() => {
                self.r.detail = None;
                self.focus_exp = None;
            }
            Msg::PaneClose if self.activity => self.activity = false,
            Msg::PaneExpand | Msg::PaneClose => {}
            Msg::DragStart(d) => self.drag = Some(Dragging { kind: d, start: None }),
            Msg::DragMove(p) => {
                if let Some(dr) = &mut self.drag {
                    let w0 = match dr.kind {
                        Drag::Sidebar => self.layout.sidebar_width,
                    };
                    let (x0, w0) = *dr.start.get_or_insert((p.x, w0));
                    match dr.kind {
                        Drag::Sidebar => self.layout.sidebar_width = (w0 + p.x - x0).clamp(220.0, 520.0),
                    }
                }
            }
            Msg::DragEnd => {
                if self.drag.take().is_some() {
                    self.save_layout();
                }
            }
            Msg::Menu(mm) => {
                self.menu = if self.menu == mm { None } else { mm };
            }
            Msg::ToggleGroup(g) => {
                let (on, now) = (self.motion_on(), Instant::now());
                if let Some(i) = self.layout.collapsed.iter().position(|x| *x == g) {
                    self.layout.collapsed.remove(i);
                    self.motion.start(crate::motion::Key::Group(g), 0.0, 1.0, on, now);
                } else {
                    self.layout.collapsed.push(g.clone());
                    self.motion.start(crate::motion::Key::Group(g), 1.0, 0.0, on, now);
                }
                self.save_layout();
            }
            Msg::Pause(slug, pause) => {
                self.menu = None;
                let (method, label) = if pause { (m::COMP_PAUSE, "Pause") } else { (m::COMP_RESUME, "Resume") };
                // Pausing lowers autonomy: one click, with undo. Resuming may ask to confirm.
                let undo = pause.then(|| Undo::Call { method: m::COMP_RESUME.into(), params: json!({"slug": slug}), label: format!("Resume {slug}") });
                let text = format!("{slug} {}", if pause { "paused" } else { "resumed" });
                let on_ok = match undo {
                    Some(u) => OnOk::Undoable(text, u),
                    None => OnOk::Toast(text),
                };
                self.call(method, json!({"slug": slug}), format!("{label} {slug}"), on_ok);
            }
            Msg::PauseAllArm(on) => {
                self.pause_armed = on.then(Instant::now);
            }
            Msg::ResumeAll => {
                self.menu = None;
                self.pause_armed = None;
                self.call(m::COMP_RESUME, json!({"all": true}), "Resume all", OnOk::PauseAll(false));
            }
            Msg::PauseAll => {
                self.menu = None;
                self.pause_armed = None;
                self.call(m::COMP_PAUSE, json!({"all": true}), "Pause all", OnOk::PauseAll(true));
            }
            Msg::Pin(slug, on) => {
                self.menu = None;
                let undo = Undo::Call { method: m::COMP_PIN.into(), params: json!({"slug": slug, "on": !on}), label: "pin".into() };
                self.call(m::COMP_PIN, json!({"slug": slug, "on": on}), format!("Pin {slug}"), OnOk::Undoable(format!("{slug} {}", if on { "pinned" } else { "unpinned" }), undo));
            }
            Msg::Archive(slug, on) => {
                self.menu = None;
                // Archiving pauses a running competition: undoing it resumes only that one.
                let was_running = self.vm.comp(&slug).is_some_and(|c| c.activity != "paused");
                let undo = archive_undo(&slug, on, was_running);
                self.call(m::COMP_ARCHIVE, json!({"slug": slug, "on": on}), format!("Archive {slug}"), OnOk::Undoable(format!("{slug} {}", if on { "archived (read-only)" } else { "unarchived" }), undo));
                if on && self.current_slug().as_deref() == Some(&slug) {
                    self.go(Route::Overview, true);
                }
            }
            Msg::Mute(slug, on) => {
                self.menu = None;
                let undo = Undo::Call { method: m::COMP_MUTE.into(), params: json!({"slug": slug, "on": !on}), label: "mute".into() };
                self.call(m::COMP_MUTE, json!({"slug": slug, "on": on}), format!("Mute {slug}"), OnOk::Undoable(format!("{slug} {}", if on { "muted" } else { "unmuted" }), undo));
            }
            Msg::Snooze(slug, s) => {
                self.menu = None;
                let params = match s {
                    Snooze::Hour => json!({"slug": slug, "for_s": 3600}),
                    Snooze::Morning => json!({"slug": slug, "until": crate::fmt::next_morning(chrono::Utc::now())}),
                    Snooze::Off => json!({"slug": slug}),
                };
                let text = match s {
                    Snooze::Hour => format!("{slug} snoozed for 1 h"),
                    Snooze::Morning => format!("{slug} snoozed until 08:00"),
                    Snooze::Off => format!("{slug}: snooze ended"),
                };
                let undo = (s != Snooze::Off).then(|| Undo::Call { method: m::COMP_SNOOZE.into(), params: json!({"slug": slug}), label: "snooze".into() });
                let on_ok = match undo {
                    Some(u) => OnOk::Undoable(text, u),
                    None => OnOk::Toast(text),
                };
                self.call(m::COMP_SNOOZE, params, format!("Snooze {slug}"), on_ok);
            }
            Msg::MoveComp(slug, dir) => {
                let order = self.sidebar_slugs();
                let Some(i) = order.iter().position(|s| *s == slug) else { return Task::none() };
                let j = i as i64 + dir as i64;
                if j < 0 || j as usize >= order.len() {
                    return Task::none();
                }
                let mut v = order.clone();
                v.swap(i, j as usize);
                // The whole order in one write, against the order's revision (pinned rows stay
                // first anyway); a stale order is reloaded by the shared handling.
                let mut p = json!({"slugs": v});
                if !self.vm.order_rev.is_empty() {
                    p["expect_rev"] = json!(self.vm.order_rev);
                }
                self.call(m::COMP_ORDER_SET, p, format!("Could not save the sidebar order ({slug})"), OnOk::ErrorsOnly);
                if let Some(c) = self.cursor {
                    self.cursor = Some(((c as i64) + dir as i64).clamp(0, v.len() as i64 - 1) as usize);
                }
            }
            Msg::RenameStart(slug) => {
                self.menu = None;
                let name = self.vm.comp(&slug).map(|c| c.name.clone()).unwrap_or_else(|| slug.clone());
                self.rename = Some((slug, name));
                return Task::batch([iced::widget::operation::focus(RENAME_ID), iced::widget::operation::select_all(RENAME_ID)]);
            }
            Msg::RenameInput(t) => {
                if let Some(r) = &mut self.rename {
                    r.1 = t;
                }
            }
            Msg::RenameCommit => {
                if let Some((slug, name)) = self.rename.take() {
                    let old = self.vm.comp(&slug).and_then(|c| c.meta.display_name.clone()).unwrap_or_default();
                    let text = if name.trim() == slug { String::new() } else { name.trim().to_string() };
                    if text != old {
                        let undo = Undo::Call { method: m::COMP_RENAME.into(), params: json!({"slug": slug, "text": old}), label: "rename".into() };
                        self.call(m::COMP_RENAME, json!({"slug": slug, "text": text}), format!("Rename {slug}"), OnOk::Undoable(format!("{slug} renamed to “{}” (the slug stays {slug})", if text.is_empty() { &slug } else { &text }), undo));
                    }
                }
            }
            Msg::RenameCancel => self.rename = None,
            Msg::Service(a) => {
                self.menu = None;
                // The drain has its own panel (progress, Stop now); the rest toast.
                if a != Action::DrainStop {
                    self.toast(format!("{}…", a.label()), Tone::Info);
                }
                self.send(Cmd::Service(a));
            }
            Msg::Release => {
                self.menu = None;
                self.call(m::SERVICE_RELEASE, json!({}), "Start dispatching", OnOk::Toast("The service is dispatching".into()));
            }
            Msg::Hold => {
                self.menu = None;
                // Holding lowers autonomy: one click, with undo (release asks to confirm).
                let undo = Undo::Call { method: m::SERVICE_RELEASE.into(), params: json!({}), label: "hold".into() };
                self.call(m::SERVICE_HOLD, json!({}), "Hold dispatch", OnOk::Undoable("Dispatch held: running work finishes, nothing new starts".into(), undo));
            }
            Msg::Rescan => {
                self.menu = None;
                self.call(m::COMP_RESCAN, json!({}), "Rescan", OnOk::Toast("Rescanning the competition workspaces".into()));
            }
            Msg::Doctor => {
                self.menu = None;
                self.call(m::DOCTOR_RUN, json!({}), "Service checks", OnOk::Toast("Checks done".into()));
            }
            Msg::OpCancel(id) => {
                self.call(m::OP_CANCEL, json!({"op_id": id}), "Cancel", OnOk::Toast("Cancel requested".into()));
            }
            Msg::RetryFetch(f) => self.send(Cmd::Refresh(f)),
            Msg::DrainDismiss => self.drain = None,
            Msg::ClearOverage => {
                let mut params = json!({"clear_overage": true});
                if let Some(u) = &self.vm.usage {
                    params["expect_rev"] = json!(u.rev);
                }
                // Resuming dispatch after extra usage was billed: always asked first.
                self.confirm = Some(Confirm {
                    summary: "Clear the overage stop? Dispatch starts again; turn extra usage off in your Claude account first, or the next run may be billed.".into(),
                    rows: diff_rows(&json!({"overage_stop": self.vm.usage.as_ref().and_then(|u| u.overage_stop.clone())}), &json!({"overage_stop": null})),
                    method: m::USAGE_SET.into(),
                    params,
                    pending: Pending { label: "Clear overage stop".into(), on_ok: OnOk::Toast("Overage stop cleared".into()) },
                });
            }
            Msg::CloseReport => self.report = None,
            Msg::ShowLogs => {
                self.menu = None;
                self.logs = Some("loading…".into());
                self.send(Cmd::Logs);
            }
            Msg::CloseLogs => self.logs = None,
            Msg::CopyDiagnostics => {
                self.menu = None;
                let text = crate::ui::shell::diagnostics(self);
                self.toast("Diagnostics copied", Tone::Ok);
                return iced::clipboard::write(text);
            }
            Msg::Reconnect => self.send(Cmd::Reconnect),
            Msg::PaletteOpen(mode) => {
                if self.palette.as_ref().map(|p| p.mode) == Some(mode) {
                    self.palette = None;
                    return Task::none();
                }
                self.menu = None;
                self.palette = Some(Palette { mode, query: String::new(), items: self.palette_items(mode), cursor: 0 });
                return iced::widget::operation::focus(PALETTE_ID);
            }
            Msg::PaletteInput(q) => {
                if let Some(p) = &mut self.palette {
                    p.query = q;
                    p.cursor = 0;
                }
            }
            Msg::PalettePick(i) => {
                if let Some(it) = self.palette_results().get(i) {
                    let id = it.id.clone();
                    return self.palette_pick(id);
                }
            }
            Msg::PaletteSubmit => {
                let n = self.palette_results().len();
                let c = self.palette.as_ref().map(|p| p.cursor).unwrap_or(0);
                if n > 0 {
                    return self.update(Msg::PalettePick(c.min(n - 1)));
                }
                // Ctrl+G with an id that is not in the cached list: still jump.
                if let (Some(p), Some(slug)) = (&self.palette, self.current_slug().or_else(|| self.sidebar_slugs().first().cloned())) {
                    if let Some(e) = palette::exp_id(&p.query) {
                        return self.palette_pick(format!("exp:{slug}:{e}"));
                    }
                }
            }
            Msg::PaletteClose => self.palette = None,
            Msg::Cheatsheet(b) => self.cheatsheet = b,
            Msg::ToastUndo(id) => {
                if let Some(i) = self.toasts.iter().position(|t| t.id == id) {
                    let t = self.toasts.remove(i);
                    match t.undo {
                        Some(Undo::Call { method, params, label }) => self.call(&method, params, format!("Undo {label}"), OnOk::Toast("Undone".into())),
                        Some(Undo::Gate { token }) => return self.undo_gate(token, None),
                        Some(Undo::Many { calls, label }) => {
                            let n = calls.len();
                            for (i, (method, params)) in calls.into_iter().enumerate() {
                                let on_ok = if i + 1 == n { OnOk::Toast("Undone".into()) } else { OnOk::ErrorsOnly };
                                self.call(&method, params, format!("Undo {label}"), on_ok);
                            }
                        }
                        None => {}
                    }
                }
            }
            Msg::GateUndo(slug, id, token) => return self.undo_gate(token, Some((slug, id))),
            Msg::ToastClose(id) => self.toasts.retain(|t| t.id != id),
            Msg::ToastHover(id, on) => {
                if let Some(t) = self.toasts.iter_mut().find(|t| t.id == id) {
                    t.hover = on;
                }
            }
            Msg::TipArm => return Task::perform(tokio::time::sleep(hk_ui::tip::DELAY), |_| Msg::TipWake),
            Msg::TipWake => {}
            Msg::Frame => {
                let now = Instant::now();
                self.motion.frame(now);
                if self.sui.highlight.is_some_and(|(_, t)| now.duration_since(t) > crate::ui::settings_view::HIT_FADE_END) {
                    self.sui.highlight = None;
                }
            }
            Msg::Confirm(yes) => {
                if let Some(c) = self.confirm.take() {
                    if yes {
                        let mut params = c.params;
                        if let Some(o) = params.as_object_mut() {
                            o.insert("confirm".into(), Value::Bool(true));
                        }
                        self.call(&c.method, params, c.pending.label, c.pending.on_ok);
                    }
                }
            }
            Msg::SettingsPage(p) => {
                self.sui.page = p;
                self.sui.search.clear();
                self.cursor = None;
            }
            Msg::SettingsSearch(q) => {
                self.sui.search = q;
                self.cursor = None;
            }
            Msg::Set(key, value) => {
                if key == "__maximized" {
                    let mx = value == "true";
                    if self.layout.window.maximized != mx {
                        self.layout.window.maximized = mx;
                        self.save_layout();
                    }
                    return Task::none();
                }
                match self.settings.set(key, &value) {
                    Ok(()) => {
                        self.sui.edits.remove(key);
                        self.apply_settings();
                        self.save_settings();
                    }
                    Err(e) => self.toast(e, Tone::Err),
                }
            }
            Msg::Edit(key, v) => {
                self.sui.edits.insert(key, v);
            }
            Msg::Commit(key) => {
                if let Some(v) = self.sui.edits.get(key).cloned() {
                    return self.update(Msg::Set(key, v));
                }
            }
            Msg::QuietEdit(v) => self.sui.quiet = Some(v),
            Msg::QuietCommit => {
                if let Some(q) = self.sui.quiet.take() {
                    let q = if q.trim().is_empty() { "none".to_string() } else { q.trim().to_string() };
                    let mut p = json!({"quiet": q});
                    if let Some(crate::data::Got::Notify(n)) = self.r.got.get(&crate::data::Key::Notify) {
                        p["expect_rev"] = json!(n.rev);
                    }
                    self.call(m::NOTIFY_SETTINGS_SET, p, "Quiet hours", OnOk::Data(crate::data::Key::Wrote("Quiet hours saved (shared with Slack)".into(), Some(Box::new(crate::data::Key::Notify)))));
                }
            }
            Msg::OpenPath(p) => {
                if !p.exists() && p.extension().is_some_and(|e| e == "toml") && p.ends_with("keymap.toml") {
                    let _ = crate::paths::write_atomic(&p, Keymap::template().as_bytes());
                }
                if p.extension().is_none() {
                    let _ = std::fs::create_dir_all(&p);
                }
                crate::service::xdg_open(&p.display().to_string());
            }
            Msg::ReloadKeymap => {
                self.apply_settings();
                if self.keymap.problems.is_empty() {
                    self.toast("keymap.toml reloaded", Tone::Ok);
                } else {
                    self.toast(format!("keymap.toml: {}", self.keymap.problems.join("; ")), Tone::Err);
                }
            }
            Msg::Recheck(c) => {
                self.wizard.checks.insert(c, CheckResult { check: c, level: Level::Running, detail: "checking…".into() });
                self.send(Cmd::Check(c));
            }
            Msg::RecheckAll => {
                for c in Check::ALL {
                    self.wizard.checks.insert(c, CheckResult { check: c, level: Level::Running, detail: "checking…".into() });
                    self.send(Cmd::Check(c));
                }
                self.send(Cmd::Refresh(Fetch::Secrets));
                for s in self.sidebar_slugs() {
                    self.send(Cmd::Refresh(Fetch::Git(s)));
                }
            }
            Msg::ClaudeLogin => match crate::service::open_terminal("claude") {
                Ok(()) => self.toast("A terminal is running `claude`: log in there, then press Recheck", Tone::Info),
                Err(e) => self.toast(e, Tone::Err),
            },
            Msg::ImportKaggle => self.send(Cmd::ImportKaggle),
            Msg::PySetup => self.call(m::PY_SETUP, json!({}), "Python 3.13 setup", OnOk::Toast("Python 3.13 set up".into())),
            Msg::LimitsTest => {
                self.wizard.limits = Some("running…".into());
                self.call(m::LIMITS_TEST, json!({}), "Limits test", OnOk::Toast("Limits test passed".into()));
            }
            Msg::CopyManifest => self.call(m::SLACK_MANIFEST, json!({}), "Slack manifest", OnOk::CopyManifest),
            Msg::SlackEdit(f, v) => match f {
                "bot" => self.wizard.slack_bot = v,
                "app" => self.wizard.slack_app = v,
                "channel" => self.wizard.slack_channel = v,
                "team" => self.wizard.slack_team = v,
                "app_id" => self.wizard.slack_app_id = v,
                "digest" => self.wizard.slack_digest = v,
                _ => self.wizard.slack_user = v,
            },
            Msg::SlackSave(f) => match f {
                "bot" | "app" => {
                    let v = std::mem::take(if f == "bot" { &mut self.wizard.slack_bot } else { &mut self.wizard.slack_app });
                    if !v.trim().is_empty() {
                        let name = if f == "bot" { hk_proto::secret_names::SLACK_BOT } else { hk_proto::secret_names::SLACK_APP };
                        self.call(m::SECRETS_SET, json!({"name": name, "value": v.trim()}), "Save token", OnOk::Toast("Token saved by the service".into()));
                    }
                }
                f => {
                    // Only the fields typed in (G17): an empty one is never sent, so saving the
                    // channel alone keeps the user, and the other way round.
                    let (params, saved) = slack_params(&self.wizard, f);
                    if saved.is_empty() {
                        return Task::none();
                    }
                    for k in &saved {
                        match *k {
                            "channel" => self.wizard.slack_channel.clear(),
                            "user" => self.wizard.slack_user.clear(),
                            "team_id" => self.wizard.slack_team.clear(),
                            "app_id" => self.wizard.slack_app_id.clear(),
                            _ => self.wizard.slack_digest.clear(),
                        }
                    }
                    let what = saved.iter().map(|k| k.replace('_', " ")).collect::<Vec<_>>().join(" and ");
                    self.call(m::SLACK_CONFIG_SET, params, "Slack settings", OnOk::Toast(format!("Slack {what} saved")));
                }
            },
            Msg::SlackTest => self.call(m::SLACK_TEST, json!({}), "Slack test", OnOk::Toast("Slack test sent".into())),
            Msg::SlackPing => {
                let slug = self.current_slug().or_else(|| self.sidebar_slugs().first().cloned());
                match slug {
                    Some(s) => self.call(m::SLACK_PING_GATE, json!({"slug": s}), "Ping gate", OnOk::Toast(format!("Pinged the open gate of {s}"))),
                    None => self.toast("No competition to ping a gate for", Tone::Info),
                }
            }
            Msg::GitEdit(slug, v) => {
                self.wizard.git_remote.insert(slug, v);
            }
            Msg::GitLink(slug) => {
                if let Some(r) = self.wizard.git_remote.get(&slug).cloned().filter(|r| !r.trim().is_empty()) {
                    self.call(m::GIT_LINK, json!({"slug": slug, "remote": r.trim()}), format!("Link {slug} to GitHub"), OnOk::Git(slug.clone()));
                }
            }
            Msg::SetupDone => {
                self.layout.setup_done = true;
                self.go(Route::Overview, true);
            }
            Msg::Gate(slug, id, approve) => {
                let (method, verb) = if approve { (m::GATE_APPROVE, "Approved") } else { (m::GATE_REJECT, "Rejected") };
                self.call(method, json!({"slug": slug, "id": id, "via": "app"}), format!("{verb} {id}"), OnOk::Gate(format!("{verb} {slug} {id}")));
            }
            Msg::Link(l) => match l {
                hk_ui::Link::Url(u) => crate::service::xdg_open(&u),
                hk_ui::Link::Id(id) => {
                    if let (Some(e), Some(slug)) = (palette::exp_id(&id), self.current_slug()) {
                        self.focus_exp = Some(e.clone());
                        self.open_exp(&slug, &e);
                    }
                }
                hk_ui::Link::Action(key) => {
                    if let (Some((out, offset, id)), Some(slug)) = (crate::tmap::parse_more(&key), self.tslug.clone()) {
                        let run = self.trun.clone();
                        let g = crate::screens::Got::ToolFull { slug: slug.clone(), run: run.clone(), id: id.clone(), out };
                        self.call(m::TRANSCRIPT_LINE, json!({"slug": slug, "run": run, "offset": offset, "tool_use_id": id}), "Show more", OnOk::Screen(g));
                    }
                }
            },
            Msg::Copy(t) => {
                self.toast("Copied", Tone::Ok);
                return iced::clipboard::write(t);
            }
            Msg::Noop => {}
            Msg::BenchKey => {
                if let Some(s) = self.current_slug() {
                    const TEXT: &str = "the strategist should try target encoding with five folds ";
                    let cur = crate::screens::comp::draft(self, &s);
                    let next = if cur.chars().count() >= 120 { String::new() } else { let n = cur.chars().count(); format!("{cur}{}", TEXT.chars().cycle().nth(n).unwrap_or(' ')) };
                    crate::bench::key_sent();
                    return self.update(Msg::S(crate::screens::SMsg::C(crate::screens::CMsg::Compose(next))));
                }
            }
            Msg::R(m) => return self.r_update(m),
            Msg::S(m) => return crate::screens::update(self, m),
            #[cfg(any(test, feature = "e2e"))]
            Msg::E2e(m) => return crate::e2e::update(self, m),
        }
        Task::none()
    }

    fn escape(&mut self) -> Task<Msg> {
        if self.palette.take().is_some() || self.confirm.take().is_some() || self.logs.take().is_some() || self.report.take().is_some() {
            return Task::none();
        }
        if self.r.drawer.take().is_some() || std::mem::take(&mut self.r.columns_menu) {
            return Task::none();
        }
        if self.r.detail.take().is_some() {
            self.focus_exp = None;
            return Task::none();
        }
        if std::mem::take(&mut self.activity) {
            return Task::none();
        }
        if self.cheatsheet {
            self.cheatsheet = false;
        } else if self.menu.take().is_some() || self.rename.take().is_some() {
        } else {
            self.cursor = None;
            self.chord = Chord::default();
        }
        Task::none()
    }

    // ---------- iced plumbing ----------

    pub fn title(&self) -> String {
        let gates = self.vm.total_open_gates();
        let comp = self.current_slug().and_then(|s| self.vm.comp(&s).cloned());
        let paused = self.vm.service.held || comp.as_ref().map(|c| c.activity == "paused").unwrap_or(false);
        let name = comp.map(|c| c.name).unwrap_or_else(|| self.route.title().to_string());
        let mut t = String::new();
        if paused {
            t.push_str("Paused · ");
        }
        t.push_str(&name);
        if gates > 0 {
            t.push_str(&format!(" · {gates} gate{}", if gates == 1 { "" } else { "s" }));
        }
        if self.vm.service.state == ServiceState::Failed {
            t.push_str(" · service failed");
        }
        t.push_str(" — hk");
        t
    }

    pub fn theme(&self) -> iced::Theme {
        self.tk.iced_theme()
    }

    pub fn scale_factor(&self) -> f32 {
        self.settings.zoom()
    }

    /// How often the clock must tick for what is on screen (None: never; zero idle CPU).
    pub fn tick_every(&self) -> Option<Duration> {
        if self.minimized {
            return None;
        }
        if self.toasts.iter().any(|t| !t.sticky()) || self.pause_armed.is_some() {
            return Some(Duration::from_secs(1));
        }
        // The drain panel's elapsed time (only while a drain runs).
        if self.drain.as_ref().is_some_and(|d| d.error.is_none()) {
            return Some(Duration::from_secs(1));
        }
        let now = chrono::Utc::now();
        let mut need: Option<u64> = None;
        // Deadlines show days or hours ("Xh Ym left" only inside the last day): a day or more
        // away, an hourly tick is enough, so a minute of idle draws no frame.
        for c in self.vm.comps.iter().filter(|c| !c.meta.archived) {
            if let Some(d) = c.deadline.as_deref().and_then(|d| crate::fmt::secs_until(d, now)).filter(|s| *s > 0) {
                let every = if d < 86400 { 60 } else { 3600 };
                need = Some(need.map_or(every, |n| n.min(every)));
            }
        }
        let mut want = |s: Option<i64>| {
            if let Some(s) = s.filter(|s| *s > 0) {
                let every = if s < 3600 { 1 } else { 60 };
                need = Some(need.map_or(every, |n| n.min(every)));
            }
        };
        for c in self.vm.comps.iter().filter(|c| !c.meta.archived) {
            want(c.veto_due.as_deref().and_then(|d| crate::fmt::secs_until(d, now)));
        }
        for a in self.vm.activity.values().filter(|a| a.live) {
            if let Some(age) = crate::fmt::secs_until(&a.ts, now).map(|s| -s) {
                if (0..7200).contains(&age) {
                    want(Some(3600 - age.min(3599)));
                }
            }
        }
        if let Some(d) = crate::screens::tick_every(self) {
            need = Some(need.map_or(d.as_secs(), |n| n.min(d.as_secs())));
        }
        need.map(Duration::from_secs)
    }

    pub fn subscription(&self) -> Subscription<Msg> {
        let mut subs = vec![
            Subscription::run(backend_stream).map(Msg::Backend),
            event::listen_with(|e, status, _| match e {
                iced::Event::Keyboard(keyboard::Event::KeyPressed { key, modified_key, physical_key, modifiers, .. }) => key_msg(&key, &modified_key, physical_key, modifiers, status == event::Status::Captured),
                iced::Event::Window(window::Event::Focused) => Some(Msg::Focus(true)),
                iced::Event::Window(window::Event::Unfocused) => Some(Msg::Focus(false)),
                iced::Event::Window(window::Event::Resized(s)) => Some(Msg::Resized(s)),
                iced::Event::Window(window::Event::Moved(p)) => Some(Msg::Moved(p)),
                iced::Event::Window(window::Event::CloseRequested) => Some(Msg::CloseRequested),
                _ => None,
            }),
            iced::system::theme_changes().map(|m| Msg::SystemDark(m != iced::theme::Mode::Light)),
        ];
        if self.drag.is_some() {
            subs.push(event::listen_with(|e, _, _| match e {
                iced::Event::Mouse(iced::mouse::Event::CursorMoved { position }) => Some(Msg::DragMove(position)),
                iced::Event::Mouse(iced::mouse::Event::ButtonReleased(_)) => Some(Msg::DragEnd),
                _ => None,
            }));
        }
        if !self.minimized {
            subs.push(iced::time::every(USAGE_POLL).map(|_| Msg::UsagePoll));
        }
        if let Some(d) = self.tick_every() {
            subs.push(iced::time::every(d).map(|_| Msg::Tick));
        }
        // Frames only while something animates (pane, sidebar, chevrons; see crate::motion).
        let mut frames = self.motion.active();
        if self.spinning() {
            // The running spinner: a capped 20 fps clock, only while something runs.
            subs.push(spin_sub());
        }
        // The settings-hit fade: wait out the hold, then frames for the 150 ms fade only.
        if let Some((_, t0)) = self.sui.highlight {
            let age = t0.elapsed();
            let motion = !self.transcript.reduce_motion();
            if age < crate::ui::settings_view::HIT_HOLD || !motion {
                let left = crate::ui::settings_view::HIT_HOLD.saturating_sub(age).max(Duration::from_millis(16));
                let left = if motion { left } else { left + crate::ui::settings_view::HIT_FADE_END - crate::ui::settings_view::HIT_HOLD };
                subs.push(iced::time::every(left).map(|_| Msg::Frame));
            } else {
                frames = true;
            }
        }
        if frames {
            subs.push(frames_sub());
        }
        if let Some(s) = self.r_subscription() {
            subs.push(s);
        }
        if crate::bench::mode() == "type" {
            subs.push(iced::time::every(Duration::from_millis(90)).map(|_| Msg::BenchKey));
        }
        #[cfg(feature = "e2e")]
        if self.e2e.as_ref().is_some_and(|r| r.active() || r.shots_pending > 0) {
            subs.push(iced::time::every(crate::e2e::POLL).map(|_| Msg::E2e(crate::e2e::EMsg::Poll)));
        }
        Subscription::batch(subs)
    }
}

/// The animation clock: `window::frames()` (one function so a test can identify the recipe).
/// How long a gate the user undid stays quiet when it reopens (no new-gate ping).
pub const UNDONE_QUIET_S: u64 = 120;

/// The toast after Pause all / Resume all, and its undo: only the competitions that changed.
pub fn pause_all_undo(paused: bool, slugs: &[String]) -> (String, Option<Undo>) {
    let verb = if paused { "paused" } else { "resumed" };
    if slugs.is_empty() {
        return (format!("Nothing to do: every competition was already {verb}"), None);
    }
    let back = if paused { m::COMP_RESUME } else { m::COMP_PAUSE };
    let calls = slugs.iter().map(|s| (back.to_string(), json!({"slug": s}))).collect();
    let label = if paused { "Pause all" } else { "Resume all" };
    (format!("{} {verb}: {}", crate::ui::plural(slugs.len(), "competition", "competitions"), slugs.join(", ")), Some(Undo::Many { calls, label: label.into() }))
}

/// Undo of Archive / Unarchive: unarchive, and resume it too when archiving paused it.
pub fn archive_undo(slug: &str, on: bool, was_running: bool) -> Undo {
    let un = (m::COMP_ARCHIVE.to_string(), json!({"slug": slug, "on": !on}));
    if on && was_running {
        Undo::Many { calls: vec![un, (m::COMP_RESUME.to_string(), json!({"slug": slug}))], label: "archive".into() }
    } else {
        Undo::Call { method: un.0, params: un.1, label: "archive".into() }
    }
}

/// `gate.failed`: a held approval was applied and failed; the gate is open again.
pub fn gate_failed_text(slug: &str, gate: &str, error: &str) -> String {
    let e = crate::fmt::first_line(error);
    format!("{slug} {gate}: approved, but it failed: {}; the gate is open again", if e.is_empty() { "no error text" } else { e.as_str() })
}

pub fn frames_sub() -> Subscription<Msg> {
    window::frames().map(|_| Msg::Frame)
}

/// Setup counts as done once a connected service has competitions. Pure.
pub fn setup_settled(done: bool, connected: bool, comps: usize) -> bool {
    !done && connected && comps > 0
}

/// How often the app re-reads the Claude usage (the daemon checks it live while it is read).
const USAGE_POLL: Duration = Duration::from_secs(120);

/// The running spinner's clock.
pub fn spin_sub() -> Subscription<Msg> {
    iced::time::every(SPIN_STEP).map(|_| Msg::Frame)
}

/// The running spinner's step (20 fps): it turns only while something runs, never with
/// reduce-motion.
pub const SPIN_STEP: Duration = Duration::from_millis(50);

impl App {
    /// The spinner turns: motion allowed, the window visible and focused, and the last view
    /// showed a running spinner (something is running on screen).
    pub fn spinning(&self) -> bool {
        self.motion_on() && self.focused && !self.minimized && self.spin_seen.get()
    }

    /// The spinner's angle in degrees (one turn a second), from the last frame's clock.
    pub fn spin_angle(&self) -> f32 {
        let ms = self.motion.now.duration_since(*SPIN_EPOCH.get_or_init(Instant::now)).as_millis() % 1000;
        ms as f32 * 0.36
    }
}

static SPIN_EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

fn power(s: &Settings) -> hk_ui::PowerSettings {
    let mut p = hk_ui::PowerSettings::default();
    p.reduce_motion = match s.appearance.reduce_motion.as_str() {
        "on" => hk_ui::ReduceMotion::On,
        "off" => hk_ui::ReduceMotion::Off,
        _ => hk_ui::ReduceMotion::Auto,
    };
    p.battery_fps_cap = s.battery_fps_cap;
    p
}

/// `slack.config.set` params for a Save in the wizard: `which` is "cfg" (channel and user
/// row), "ids" (team and app id) or "digest"; only non-empty typed fields go out (G17).
pub fn slack_params(w: &Wizard, which: &str) -> (Value, Vec<&'static str>) {
    let fields: Vec<(&'static str, &str)> = match which {
        "ids" => vec![("team_id", w.slack_team.as_str()), ("app_id", w.slack_app_id.as_str())],
        "digest" => vec![("digest_time", w.slack_digest.as_str())],
        _ => vec![("channel", w.slack_channel.as_str()), ("user", w.slack_user.as_str())],
    };
    let mut p = serde_json::Map::new();
    let mut saved = vec![];
    for (k, v) in fields {
        if !v.trim().is_empty() {
            p.insert(k.into(), json!(v.trim()));
            saved.push(k);
        }
    }
    (Value::Object(p), saved)
}

/// Flatten before/after JSON into rows for the confirmation dialog.
pub fn diff_rows(before: &Value, after: &Value) -> Vec<(String, String, String, bool)> {
    fn flat(v: &Value, prefix: &str, out: &mut BTreeMap<String, String>) {
        match v {
            Value::Object(o) => {
                for (k, x) in o {
                    flat(x, &if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") }, out);
                }
            }
            Value::Null if prefix.is_empty() => {}
            other => {
                let s = match other {
                    Value::String(s) => s.clone(),
                    o => o.to_string(),
                };
                out.insert(if prefix.is_empty() { "value".into() } else { prefix.into() }, s);
            }
        }
    }
    let (mut b, mut a) = (BTreeMap::new(), BTreeMap::new());
    flat(before, "", &mut b);
    flat(after, "", &mut a);
    let keys: std::collections::BTreeSet<&String> = b.keys().chain(a.keys()).collect();
    keys.into_iter()
        .map(|k| {
            let bv = b.get(k).cloned().unwrap_or_else(|| "—".into());
            let av = a.get(k).cloned().unwrap_or_else(|| "—".into());
            let changed = bv != av;
            (k.clone(), bv, av, changed)
        })
        .collect()
}

fn key_name(key: &Key) -> Option<String> {
    Some(match key.as_ref() {
        Key::Named(n) => match n {
            Named::ArrowLeft => "left",
            Named::ArrowRight => "right",
            Named::ArrowUp => "up",
            Named::ArrowDown => "down",
            Named::Enter => "enter",
            Named::Escape => "escape",
            Named::Tab => "tab",
            Named::Space => "space",
            Named::Backspace => "backspace",
            Named::Delete => "delete",
            Named::Home => "home",
            Named::End => "end",
            Named::PageUp => "pageup",
            Named::PageDown => "pagedown",
            Named::Insert => "insert",
            Named::F1 => "f1",
            Named::F2 => "f2",
            Named::F3 => "f3",
            Named::F4 => "f4",
            Named::F5 => "f5",
            Named::F6 => "f6",
            Named::F7 => "f7",
            Named::F8 => "f8",
            Named::F9 => "f9",
            Named::F10 => "f10",
            Named::F11 => "f11",
            Named::F12 => "f12",
            _ => return None,
        }
        .to_string(),
        Key::Character(c) => c.to_lowercase(),
        Key::Unidentified => return None,
    })
}

/// The unshifted character of a physical key (so `ctrl+shift+.` matches on any layout).
fn physical_char(p: keyboard::key::Physical) -> Option<&'static str> {
    use keyboard::key::Code as C;
    let keyboard::key::Physical::Code(c) = p else { return None };
    Some(match c {
        C::Period => ".",
        C::Comma => ",",
        C::Minus => "-",
        C::Equal => "=",
        C::Slash => "/",
        C::Backslash => "\\",
        C::Semicolon => ";",
        C::Quote => "'",
        C::BracketLeft => "[",
        C::BracketRight => "]",
        C::Backquote => "`",
        C::Digit0 => "0",
        C::Digit1 => "1",
        C::Digit2 => "2",
        C::Digit3 => "3",
        C::Digit4 => "4",
        C::Digit5 => "5",
        C::Digit6 => "6",
        C::Digit7 => "7",
        C::Digit8 => "8",
        C::Digit9 => "9",
        _ => return None,
    })
}

fn key_msg(key: &Key, modified: &Key, physical: keyboard::key::Physical, mods: keyboard::Modifiers, captured: bool) -> Option<Msg> {
    let logical = key_name(key)?;
    let named: Option<&'static str> = match logical.as_str() {
        "escape" => Some("escape"),
        "up" => Some("up"),
        "down" => Some("down"),
        "enter" => Some("enter"),
        _ => None,
    };
    let base = physical_char(physical).map(String::from).unwrap_or_else(|| logical.clone());
    let shifted = key_name(modified).unwrap_or_else(|| logical.clone());
    let m = Mods { ctrl: mods.control(), alt: mods.alt(), shift: mods.shift(), logo: mods.logo() };
    let mut cands = Combo::candidates(m, &base, Some(&shifted));
    if base != logical && !m.shift {
        cands.push(Combo::new(m, &logical));
    }
    Some(Msg::Key { cands, named, typing: captured })
}

// ---------- the backend → iced bridge ----------

static UI_RX: std::sync::Mutex<Option<tokio::sync::mpsc::UnboundedReceiver<Update>>> = std::sync::Mutex::new(None);

/// Hand the UI end of the backend channel to the subscription (called once in main).
pub fn install_ui_receiver(rx: tokio::sync::mpsc::UnboundedReceiver<Update>) {
    *UI_RX.lock().unwrap() = Some(rx);
}

fn backend_stream() -> impl iced::futures::Stream<Item = Update> {
    let rx = UI_RX.lock().unwrap().take();
    iced::futures::stream::unfold(rx, |rx| async move {
        let mut rx = rx?;
        let u = rx.recv().await?;
        Some((u, Some(rx)))
    })
}

/// Start the backend and the instance listener; returns the command sender.
pub fn start_backend(cfg: backend::Config, instance: Option<std::os::unix::net::UnixListener>) -> UnboundedSender<Cmd> {
    let (ui_tx, ui_rx) = tokio::sync::mpsc::unbounded_channel();
    install_ui_receiver(ui_rx);
    if let Some(l) = instance {
        let t = ui_tx.clone();
        crate::instance::serve(l, move || {
            let _ = t.send(Update::FocusWindow);
        });
    }
    backend::spawn(cfg, ui_tx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bulk_undo_reverses_only_what_changed() {
        let (text, undo) = pause_all_undo(true, &["a".into(), "c".into()]);
        assert_eq!(text, "2 competitions paused: a, c");
        let Some(Undo::Many { calls, .. }) = undo else { panic!("{undo:?}") };
        assert_eq!(calls, vec![(m::COMP_RESUME.to_string(), json!({"slug": "a"})), (m::COMP_RESUME.to_string(), json!({"slug": "c"}))]);
        let (_, undo) = pause_all_undo(false, &["b".into()]);
        assert!(matches!(undo, Some(Undo::Many { calls, .. }) if calls == vec![(m::COMP_PAUSE.to_string(), json!({"slug": "b"}))]));
        let (text, undo) = pause_all_undo(true, &[]);
        assert!(undo.is_none() && text.contains("already paused"));
        // Archive: resume on undo only when archiving paused it.
        assert!(matches!(archive_undo("t", true, true), Undo::Many { calls, .. } if calls.len() == 2 && calls[1].0 == m::COMP_RESUME));
        assert!(matches!(archive_undo("t", true, false), Undo::Call { params, .. } if params == json!({"slug": "t", "on": false})));
        assert!(matches!(archive_undo("t", false, false), Undo::Call { params, .. } if params == json!({"slug": "t", "on": true})));
    }

    #[test]
    fn failed_gate_says_it_reopened() {
        assert_eq!(gate_failed_text("t", "g3", "kaggle submit: 400 bad csv"), "t g3: approved, but it failed: kaggle submit: 400 bad csv; the gate is open again");
    }

    #[test]
    fn setup_is_done_once_the_service_has_competitions() {
        assert!(setup_settled(false, true, 2));
        assert!(!setup_settled(false, true, 0), "a fresh install stays on Setup");
        assert!(!setup_settled(false, false, 2), "offline: nothing known");
        assert!(!setup_settled(true, true, 2), "already done");
    }

    #[test]
    fn routes_round_trip() {
        assert_eq!(Route::parse("compute"), Route::Settings, "the old Compute screen");
        assert_eq!(Route::parse("inbox"), Route::NeedsYou, "the old Inbox");
        assert_eq!(Route::parse_tab("comp:titanic/live"), Some(CompTab::Live));
        assert_eq!(Route::parse("comp:titanic/live"), Route::Comp("titanic".into()));
        assert_eq!(Route::parse("ideas"), Route::Overview, "the old Ideas screen");
        for r in [Route::Overview, Route::NeedsYou, Route::Settings, Route::Comp("titanic".into()), Route::Kickoff, Route::Setup] {
            assert_eq!(Route::parse(&r.key()), r);
        }
        assert_eq!(Route::parse("garbage"), Route::Overview);
        for p in Pane::ALL {
            assert_eq!(Pane::parse(p.key()), Some(p));
        }
    }

    #[test]
    fn slack_saves_only_typed_fields() {
        let mut w = Wizard { slack_channel: " C0123ABCD ".into(), ..Default::default() };
        let (p, saved) = slack_params(&w, "cfg");
        assert_eq!(p, json!({"channel": "C0123ABCD"}), "the user is not sent (and so not cleared)");
        assert_eq!(saved, vec!["channel"]);
        w.slack_channel.clear();
        w.slack_user = "U0456".into();
        assert_eq!(slack_params(&w, "cfg").0, json!({"user": "U0456"}));
        w.slack_team = "T01".into();
        assert_eq!(slack_params(&w, "ids").0, json!({"team_id": "T01"}));
        w.slack_digest = "08:30".into();
        assert_eq!(slack_params(&w, "digest").0, json!({"digest_time": "08:30"}));
        assert!(slack_params(&Wizard::default(), "cfg").1.is_empty());
    }

    #[test]
    fn confirmation_rows() {
        let rows = diff_rows(&json!({"held": true}), &json!({"held": false, "loops": ["titanic"]}));
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().any(|r| r.0 == "held" && r.1 == "true" && r.2 == "false" && r.3));
        assert!(rows.iter().any(|r| r.0 == "loops" && r.1 == "—" && r.3));
        let same = diff_rows(&json!({"cpus": 4}), &json!({"cpus": 4}));
        assert!(!same[0].3);
    }
}
