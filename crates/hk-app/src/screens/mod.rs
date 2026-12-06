//! The kickoff, competition, inbox, ideas & directions and plan screens (docs/app-plan.md
//! milestones 5–7), plus the composer, its drafts and the Actions menu.
//!
//! Wiring into the shell (small hooks in `app.rs`, `ui/screens.rs`, `ui/overlays.rs`,
//! `ui/shell.rs`):
//! - state: [`Sx`] in `App::sx`; messages: [`SMsg`] in `Msg::S`, handled by [`update`];
//! - socket replies of these screens come back through `OnOk::Screen` to [`got`]
//!   (confirmation and stale revisions handled there, like the shell's own calls);
//! - [`on_vm`] after each view model: re-reads what is on screen when an event of its topics
//!   arrived (the model's per-topic stamps), never on a timer;
//! - [`key`] before the keymap (screen keys: Enter / G in the interview, A / R / Enter in the
//!   inbox, Ctrl+Enter to approve a kickoff, Esc closes find), [`action`] for `transcript.*`;
//! - [`on_transcript`], [`on_leave`]: the "since you last looked" divider, result cards in
//!   the transcript, scroll restore per competition;
//! - [`tick_every`]: countdown rings and undo windows tick once a second, only while shown.

pub mod comp;
pub mod comp_model;
pub mod data;
pub mod gates_model;
pub mod ideas;
pub mod ideas_model;
pub mod inbox;
pub mod kickoff;
pub mod kickoff_model;
pub mod needs;
pub mod plan;
pub mod strip;
pub mod widgets;

#[cfg(test)]
mod tests;

use crate::app::{App, Confirm, Msg, OnOk, Pending, Route, Tone, Undo};
use crate::client::RpcError;
use crate::keymap::Combo;
use data::{DKey, DVal};
use hk_proto::methods as m;
use iced::Task;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

pub fn clip(s: &str, n: usize) -> String {
    let flat = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= n {
        flat
    } else {
        format!("{}…", flat.chars().take(n.saturating_sub(1)).collect::<String>())
    }
}

// ---------- state ----------

/// The kickoff screen's state.
pub struct KickUi {
    pub url: String,
    pub slug: String,
    pub goals: iced::widget::text_editor::Content,
    /// The kickoff on screen (None: the new-competition composer).
    pub sel: Option<String>,
    pub answers: BTreeMap<String, kickoff_model::Answers>,
    pub approval: BTreeMap<String, kickoff_model::Approval>,
    /// What is being sent (one at a time): disables the buttons.
    pub busy: Option<String>,
    pub show_screen: bool,
}

impl Default for KickUi {
    fn default() -> Self {
        KickUi { url: String::new(), slug: String::new(), goals: iced::widget::text_editor::Content::new(), sel: None, answers: BTreeMap::new(), approval: BTreeMap::new(), busy: None, show_screen: false }
    }
}

#[derive(Debug)]
pub struct CompUi {
    /// Role filter (hk_ui::Role bits); 0 = everything.
    pub hide: u32,
    pub tools_open: bool,
    pub find_open: bool,
    pub find_q: String,
    pub find: Option<(usize, usize)>,
    pub mode: comp_model::Mode,
    /// The transcript's run (from the backend).
    pub run: Option<String>,
    pub slug: Option<String>,
    /// The result card already appended for this run.
    pub carded: Option<String>,
    /// Hide the cards: the transcript takes the whole column.
    pub focus: bool,
    /// The composer's last error or /help text.
    pub note: Option<String>,
    /// The scroll restore for this slug happened.
    pub restored: Option<String>,
    /// The view menu (Normal / Verbose, show, recent results) is open.
    pub view_menu: bool,
    /// The transcript's run: live, or a past run pinned from the run picker (read-only).
    pub pick: crate::backend::RunPick,
    /// The tab on screen (restored per competition from the layout when it opens).
    pub tab: crate::app::CompTab,
    /// What the Progress tab shows.
    pub progress: crate::app::ProgressMode,
    /// The More tab shows Jobs & quota (else the records section `RState::tab`).
    pub more_jobs: bool,
    /// Live's "Recent results" rail is open.
    pub rail: bool,
    /// The decision strip is expanded off Live.
    pub strip_open: bool,
}

impl Default for CompUi {
    fn default() -> Self {
        CompUi {
            hide: 0,
            tools_open: false,
            find_open: false,
            find_q: String::new(),
            find: None,
            mode: comp_model::Mode::Idea,
            run: None,
            slug: None,
            carded: None,
            focus: false,
            note: None,
            restored: None,
            view_menu: false,
            pick: Default::default(),
            tab: Default::default(),
            progress: Default::default(),
            more_jobs: false,
            rail: false,
            strip_open: false,
        }
    }
}

/// The research tab's views.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum RTab {
    #[default]
    Questions,
    Papers,
    Claims,
    Ideas,
    Payoff,
}

#[derive(Debug, Default)]
pub struct IdeasUi {
    pub r_tab: RTab,
    /// The Ask form: question, decision hook ("plan" or a queued idea id), kill-by date.
    pub ask_q: String,
    pub ask_hook: String,
    pub ask_kill: String,
    /// The list's status filter (remembered per competition in the layout).
    pub filter: ideas_model::IdeaFilter,
    /// The Research sub-view is open (in place of the list).
    pub research: bool,
    /// The directions section is unfolded.
    pub directions_open: bool,
    /// An idea to point at (a palette pick): its row is highlighted.
    pub focus: Option<String>,
    pub source: Option<String>,
    pub new_text: String,
    pub new_pri: u8,
    /// (idea id, text, priority) being edited.
    pub edit: Option<(String, String, u8)>,
    pub dir_text: String,
    pub dir_class: Option<String>,
    /// (direction id, text, class) being edited.
    pub dir_edit: Option<(String, String, String)>,
}

/// A question before an Actions-menu call that needs input (Step: which idea).
#[derive(Clone, Debug, PartialEq)]
pub struct Ask {
    pub slug: String,
    pub action: String,
    pub title: String,
    pub body: String,
    pub input: String,
}

#[derive(Default)]
pub struct Sx {
    pub store: data::Store,
    pub kick: KickUi,
    pub comp: CompUi,
    pub ideas: IdeasUi,
    pub ask: Option<Ask>,
    /// The service process the store was filled from (a new one restarts its seq).
    pid: Option<u32>,
    resyncs: u32,
    /// Gate decisions sent and not answered yet: (slug, id).
    pub deciding: BTreeSet<(String, String)>,
    /// Needs you shows one competition (None: all).
    pub needs_filter: Option<String>,
    /// Overview cards opened by hand (healthy ones are one line otherwise).
    pub overview_open: BTreeSet<String>,
    /// A gate that changed under you (a stale-revision refusal): (slug, gate, note). Shown on
    /// its card until the next decision; the gates are read again.
    pub gate_note: Option<(String, String, String)>,
}

impl IdeasUi {
    /// A name from `--tab` or the e2e hook's `tab`: a filter ("queued", "dead ends", the old
    /// "board" and "tombstones"), "directions" or "research". False when it names none.
    pub fn apply_name(&mut self, name: &str) -> bool {
        let n = name.trim().to_lowercase();
        if let Some(f) = ideas_model::IdeaFilter::parse(&n) {
            self.filter = f;
            self.research = false;
            return true;
        }
        match n.as_str() {
            "directions" => {
                self.directions_open = true;
                self.research = false;
                true
            }
            "research" => {
                self.research = true;
                true
            }
            _ => false,
        }
    }
}

impl Sx {
    pub fn load(layout: &crate::layout::Layout) -> Sx {
        let mut s = Sx::default();
        s.kick.url = layout.drafts.get("kickoff.url").cloned().unwrap_or_default();
        s.kick.slug = layout.drafts.get("kickoff.slug").cloned().unwrap_or_default();
        s.kick.goals = iced::widget::text_editor::Content::with_text(layout.drafts.get("kickoff.goals").map(String::as_str).unwrap_or(""));
        s.kick.sel = layout.drafts.get("kickoff.sel").cloned().filter(|x| !x.is_empty());
        s.ideas.new_pri = 2;
        s
    }
}

// ---------- messages ----------

#[derive(Clone, Debug)]
pub enum KMsg {
    Url(String),
    Slug(String),
    Goals(iced::widget::text_editor::Action),
    Start,
    Select(Option<String>),
    OpenRules(String),
    Recheck(String),
    Pick(String, String, String),
    Own(String, String, String),
    Note(String, String, String),
    ToggleNote(String, String),
    /// Send the round: (slug, accept_all, go).
    Send(String, bool, bool),
    Field(String, String, String),
    Tick(String, String),
    TickAll(String),
    Plan(String, &'static str, String),
    DirText(String, usize, String),
    DirClass(String, usize, &'static str),
    DirAdd(String),
    DirRm(String, usize),
    Seed(String, usize, &'static str, String),
    SeedAdd(String),
    SeedRm(String, usize),
    Save(String),
    Reset(String),
    Approve(String),
    Reject(String),
    ToggleScreen,
    Forget(String),
}

#[derive(Clone, Debug)]
pub enum CMsg {
    Hide(u32),
    /// The Normal / Verbose view menu open or closed.
    ViewMenu(bool),
    ToolsOpen(bool),
    FindOpen,
    FindClose,
    FindInput(String),
    FindNext,
    FindPrev,
    NextStop,
    Focus,
    Compose(String),
    Mode(comp_model::Mode),
    Send,
    Act(String, String),
    AskInput(String),
    AskSend,
    AskCancel,
    StopOp(String),
    /// `worker.stop` for a live run: (slug, run).
    StopWorker(String, String),
    /// `exp.stop` for a running experiment at any stage: (slug, exp).
    StopExp(String, String),
    CopyLast,
    OpenExp(String, String),
    Bottom,
    /// The run picker: an option label from `comp_model::run_options`.
    PickRun(String),
    /// Open a right pane from the view menu (it stays open if it already is).
    OpenPane(crate::app::Pane),
    /// Live's "Recent results" rail on or off.
    Rail,
    /// Show an experiment's run in Live (from the experiment drawer): (slug, exp).
    ShowRun(String, String),
    /// The decision strip expanded or collapsed (off Live).
    Strip,
    /// The Progress tab's mode.
    Progress(crate::app::ProgressMode),
    /// The More tab: Jobs & quota (None) or a records section.
    More(Option<crate::data::Tab>),
}

#[derive(Clone, Debug)]
pub enum GMsg {
    Decide(String, String, bool),
    Cursor(usize),
    Plan(String, String, bool),
    /// Open Needs you on this gate (slug, id): the whole case before deciding.
    Review(String, String),
    /// Open a competition on a tab (the plan behind a plan change, …).
    Open(String, crate::app::CompTab),
    /// Needs you: one competition or all.
    Filter(Option<String>),
    /// An Overview card opened or closed by hand.
    Card(String),
    /// A final pick submitted as is or as its refit: (slug, gate, exp, "asis" | "refit").
    Choose(String, String, String, String),
}

#[derive(Clone, Debug)]
pub enum IMsg {
    /// The list's status filter.
    Filter(ideas_model::IdeaFilter),
    /// The Research sub-view open or closed.
    Research(bool),
    /// The directions section folded or unfolded.
    Directions(bool),
    /// A new priority for one of your ideas (the ↑ / ↓ buttons): (id, priority).
    Priority(String, u8),
    /// Run this queued idea now: the Run-one-experiment question, prefilled with it.
    RunNow(String),
    Source(Option<String>),
    NewText(String),
    NewPri(u8),
    Add,
    Edit(Option<(String, String, u8)>),
    EditText(String),
    EditPri(u8),
    EditSave,
    Withdraw(String, String),
    DirText(String),
    DirClass(Option<String>),
    DirAdd,
    DirEdit(Option<(String, String, String)>),
    DirEditText(String),
    DirEditClass(String),
    DirSave,
    DirRetire(String),
    RTab(RTab),
    AskQ(String),
    AskHook(String),
    AskKill(String),
    Ask,
    /// Turn the research lane on (the service confirms: it spends) or off (one click).
    RToggle(bool),
}

#[derive(Clone, Debug)]
pub enum SMsg {
    K(KMsg),
    C(CMsg),
    G(GMsg),
    I(IMsg),
    /// Read a key again after its read failed (the Retry of an error line, G40).
    Retry(DKey),
}

/// "Could not read the …: error" with Retry when `k` failed, else `pending` (loading, or an
/// empty state), muted.
pub fn read_line<'a>(app: &App, k: &DKey, what: &str, pending: &str) -> crate::ui::El<'a> {
    match app.sx.store.error(k) {
        Some(e) => crate::ui::ledger_view::error_line(&app.tk, format!("Could not read {what}: {e}"), Some(Msg::S(SMsg::Retry(k.clone())))),
        None => crate::ui::small(&app.tk, pending.to_string()).into(),
    }
}

pub fn k(m: KMsg) -> Msg {
    Msg::S(SMsg::K(m))
}
pub fn c(m: CMsg) -> Msg {
    Msg::S(SMsg::C(m))
}
pub fn g(m: GMsg) -> Msg {
    Msg::S(SMsg::G(m))
}
pub fn i(m: IMsg) -> Msg {
    Msg::S(SMsg::I(m))
}

/// What a reply of these screens is for.
#[derive(Clone, Debug)]
pub enum Got {
    Data(DKey),
    /// A kickoff call whose answer is the new kickoff state.
    KickState(String),
    KickStarted,
    /// kickoff.approve (with the draft and the ticked keys).
    KickApproved(String),
    KickEdited(String),
    IdeaAdded(String),
    /// A write that changed these reads: toast, re-read.
    Wrote(String, Vec<DKey>),
    /// `exp.stop`: the service's own line (stopped, or why there was nothing to stop): (slug, exp).
    ExpStopped(String, String),
    /// A gate decision from these screens (undo toast).
    Decided(String, String, String),
    /// `gate.choose` on a final-pick gate: (slug, gate, toast text).
    Chose(String, String, String),
    /// `transcript.line` for a "Show more" link: (slug, run, tool_use_id, the result or the input).
    ToolFull { slug: String, run: String, id: String, out: bool },
}

// ---------- data ----------

/// The keys the screen on view needs.
pub fn wanted(app: &App) -> Vec<DKey> {
    let mut v = vec![];
    let panes = app.shown_panes();
    let pane_slug = app.current_slug().or_else(|| app.tslug.clone());
    match &app.route {
        Route::Kickoff => {
            for (s, _) in kickoff::kickoffs(app) {
                v.push(DKey::Kickoff(s));
            }
        }
        Route::Comp(s) => {
            let c = app.vm.comp(s);
            if c.is_some_and(|c| c.kickoff_stage.as_deref().is_some_and(|k| k != "approved")) {
                v.push(DKey::Kickoff(s.clone()));
            } else if app.live_shown() {
                // Only Live reads the log, the runs and the stage (Progress, Ideas and More
                // have their own reads).
                v.push(DKey::Log(s.clone()));
                v.push(DKey::Runs(s.clone()));
                if let Some(e) = app.sx.comp.run.as_deref().and_then(run_exp) {
                    v.push(DKey::Exp(s.clone(), e));
                }
                if let Some(e) = comp::stage_exp(app, s) {
                    v.push(DKey::Stages(s.clone(), e));
                }
            }
        }
        Route::NeedsYou => {
            for gt in app.vm.gates.iter().filter(|g| g.status == "open") {
                if gt.kind == "final_pick" {
                    for e in gates_model::gate_vm(gt).picks {
                        v.push(DKey::Exp(gt.slug.clone(), e.exp));
                    }
                }
            }
        }
        _ => {}
    }
    if let Some(s) = pane_slug {
        for pane in panes {
            match pane {
                crate::app::Pane::Ideas => v.extend(ideas_keys(app, &s)),
                crate::app::Pane::Plan => v.extend([DKey::Plan(s.clone()), DKey::PlanHistory(s.clone())]),
                _ => {}
            }
        }
    }
    v.sort();
    v.dedup();
    v
}

/// The ideas screen's reads: the board, tombstones and directions, and the research lane's
/// memory when its tab is open.
fn ideas_keys(app: &App, s: &str) -> Vec<DKey> {
    let s = s.to_string();
    let mut v = vec![DKey::Ideas(s.clone()), DKey::Tombstones(s.clone()), DKey::Directions(s.clone())];
    if app.sx.ideas.research {
        v.extend([DKey::RQuestions(s.clone()), DKey::RPapers(s.clone()), DKey::RClaims(s.clone()), DKey::RReport(s)]);
    }
    v
}

/// `e0004/r0` → `e0004`.
pub fn run_exp(run: &str) -> Option<String> {
    let e = run.split('/').next()?;
    crate::palette::exp_id(e).filter(|x| x == e)
}


fn stamp(app: &App, k: &DKey) -> u64 {
    k.topics().iter().map(|t| app.vm.stamp(t, k.slug())).max().unwrap_or(0)
}

/// Read `k` now (or after the one in flight).
pub fn want(app: &mut App, k: DKey) {
    if app.vm.conn != crate::model::Conn::Connected {
        return;
    }
    if app.sx.store.begin(&k, app.vm.seq) {
        let (method, params) = k.method();
        app.call(method, params, k.label(), OnOk::Screen(Got::Data(k)));
    }
}

/// Read whatever is on screen and stale.
pub fn refresh(app: &mut App) {
    for k in wanted(app) {
        if !app.sx.store.inflight.contains_key(&k) && app.sx.store.stale(&k, stamp(app, &k)) {
            want(app, k);
        }
    }
}

/// The app (re)connected (G40): reads that failed while the service was away are read again,
/// and replies of the old connection never come.
pub fn reconnected(app: &mut App) {
    app.sx.store.retry_errors();
}

/// After every view model.
pub fn on_vm(app: &mut App) {
    let pid = app.vm.service.pid;
    if pid != app.sx.pid || app.vm.resyncs != app.sx.resyncs {
        app.sx.store.invalidate();
        app.sx.pid = pid;
        app.sx.resyncs = app.vm.resyncs;
    }
    refresh(app);
}

// ---------- replies ----------

pub fn got(app: &mut App, g: Got, label: String, method: String, params: Value, result: Result<Value, RpcError>) -> Task<Msg> {
    if let Got::Data(k) = &g {
        let val = match result {
            Ok(v) => k.parse(v),
            Err(e) => DVal::Err(crate::fmt::service_error(e.code, &e.message)),
        };
        let again = app.sx.store.land(k, val);
        after_data(app, k);
        if again {
            want(app, k.clone());
        }
        return Task::none();
    }
    let v = match result {
        Ok(v) => v,
        Err(e) => {
            app.sx.kick.busy = None;
            if let Got::Decided(s, id, _) | Got::Chose(s, id, _) = &g {
                app.sx.deciding.remove(&(s.clone(), id.clone()));
                if e.is_stale() {
                    // The gate moved on (a refit finished, a choice made elsewhere): what you
                    // saw is no longer what would be submitted. Read it again and say so.
                    app.sx.gate_note = Some((s.clone(), id.clone(), "This changed since you looked (a refit finished or a choice was made elsewhere): it has been reloaded, check it again.".into()));
                }
            }
            if let Some(cf) = e.needs_confirmation() {
                app.confirm = Some(Confirm { rows: crate::app::diff_rows(&cf.before, &cf.after), summary: cf.summary, method, params, pending: Pending { label, on_ok: OnOk::Screen(g) } });
            } else if e.is_stale() {
                app.toast(format!("{label}: changed elsewhere, reloaded"), Tone::Info);
                reread_for(app, &g);
            } else {
                app.toast(format!("{label}: {}", crate::fmt::service_error(e.code, &e.message)), Tone::Err);
            }
            return Task::none();
        }
    };
    if let Some(op) = v.get("op_id").and_then(|o| o.as_str()) {
        app.sx.kick.busy = None;
        app.my_ops.insert(op.into(), label.clone());
        app.toast(format!("{label} started"), Tone::Info);
        return Task::none();
    }
    match g {
        Got::Data(_) => {}
        Got::ToolFull { slug, run, id, out } => {
            if let Ok(l) = serde_json::from_value::<hk_proto::TranscriptLine>(v) {
                let mut text = l.text;
                if l.truncated {
                    text.push_str("\n… (cut at 1 MB: the rest is in the run's transcript.jsonl)");
                }
                app.tool_full(&slug, &run, id, out, text);
            }
        }
        Got::KickStarted => {
            app.sx.kick.busy = None;
            if let Some(slug) = v.get("slug").and_then(|s| s.as_str()).map(String::from) {
                land_kickoff(app, &slug, v.clone());
                app.send(crate::backend::Cmd::Refresh(crate::model::Fetch::Kickoffs));
                app.sx.kick.sel = Some(slug.clone());
                app.sx.kick.url.clear();
                app.sx.kick.slug.clear();
                app.sx.kick.goals = iced::widget::text_editor::Content::new();
                for d in ["kickoff.url", "kickoff.slug", "kickoff.goals"] {
                    app.layout.drafts.remove(d);
                }
                app.layout.drafts.insert("kickoff.sel".into(), slug.clone());
                app.save_layout();
                app.toast(format!("Kickoff of {slug} started: onboarding takes 3–6 minutes"), Tone::Ok);
            }
        }
        Got::KickState(slug) => {
            app.sx.kick.busy = None;
            land_kickoff(app, &slug, v);
        }
        Got::KickEdited(slug) => {
            app.sx.kick.busy = None;
            let changed = v.get("changed").and_then(|c| c.as_array()).map(|a| a.len()).unwrap_or(0);
            land_kickoff(app, &slug, v);
            if let Some(a) = app.sx.kick.approval.get_mut(&slug) {
                a.reset();
            }
            app.toast(format!("{slug}: draft saved ({} changed)", crate::ui::plural(changed, "contract field", "contract fields")), Tone::Ok);
        }
        Got::KickApproved(slug) => {
            app.sx.kick.busy = None;
            let token = v.get("undo_token").and_then(|t| t.as_str()).map(String::from);
            let until = v.get("undo_until").and_then(|t| t.as_str()).map(String::from);
            let deferred = v.get("deferred").and_then(|d| d.as_bool()).unwrap_or(false);
            land_kickoff(app, &slug, v);
            if deferred {
                // Held like any irreversible gate: nothing happens until the window runs out.
                app.toast_undo(format!("{slug}: kickoff approved, applies in 60 s unless you undo (Ctrl+Z)"), Tone::Ok, token.map(|token| Undo::Gate { token }));
                if let (Some(t), Some(u)) = (app.toasts.last_mut(), until.and_then(|u| crate::fmt::secs_until(&u, chrono::Utc::now()))) {
                    t.until = std::time::Instant::now() + Duration::from_secs(u.clamp(1, 120) as u64);
                }
            } else {
                app.toast(format!("{slug}: kickoff approved, the loop starts"), Tone::Ok);
            }
            app.send(crate::backend::Cmd::Refresh(crate::model::Fetch::Kickoffs));
            app.send(crate::backend::Cmd::Refresh(crate::model::Fetch::CompList));
            app.send(crate::backend::Cmd::Refresh(crate::model::Fetch::Gates));
        }
        Got::IdeaAdded(slug) => {
            match serde_json::from_value::<hk_proto::IdeaAdded>(v) {
                Ok(hk_proto::IdeaAdded { added: Some(i), .. }) => {
                    let undo = Undo::Call { method: m::IDEA_WITHDRAW.into(), params: json!({"slug": slug, "id": i.id, "reason": "undone in the app"}), label: format!("withdraw {}", i.id) };
                    app.toast_undo(format!("{slug}: idea {} queued", i.id), Tone::Ok, Some(undo));
                }
                Ok(hk_proto::IdeaAdded { refused: Some(r), .. }) => {
                    let ev = if r.evidence.is_empty() { String::new() } else { format!(" ({})", r.evidence.join(", ")) };
                    app.toast(format!("The idea gate refused it: {}{ev}", r.reason), Tone::Err);
                }
                _ => app.toast(format!("{slug}: idea sent"), Tone::Ok),
            }
            for k in [DKey::Ideas(slug.clone()), DKey::Tombstones(slug.clone())] {
                want(app, k);
            }
            app.send(crate::backend::Cmd::Refresh(crate::model::Fetch::Ideas(slug)));
        }
        Got::Wrote(text, keys) => {
            app.toast(text, Tone::Ok);
            for k in keys {
                want(app, k);
            }
        }
        Got::ExpStopped(slug, exp) => {
            match serde_json::from_value::<hk_proto::ExpStopped>(v) {
                Ok(r) if r.stopped => app.toast(if r.message.is_empty() { format!("Stopped {exp}") } else { r.message }, Tone::Ok),
                Ok(r) => app.toast(if r.message.is_empty() { format!("{exp} is not running: nothing to stop") } else { r.message }, Tone::Info),
                Err(_) => app.toast(format!("Stop {exp} sent"), Tone::Ok),
            }
            for k in [DKey::Runs(slug.clone()), DKey::Stages(slug.clone(), exp.clone()), DKey::Exp(slug.clone(), exp.clone()), DKey::Ideas(slug.clone())] {
                if app.sx.store.vals.contains_key(&k) || matches!(k, DKey::Runs(_)) {
                    want(app, k);
                }
            }
            // The experiment drawer, if it shows this one, reads it again (no longer running).
            if app.r.detail.as_ref().is_some_and(|(s, e)| s == &slug && e == &exp) {
                app.want(crate::data::Key::Exp(slug.clone(), exp));
            }
            app.send(crate::backend::Cmd::Refresh(crate::model::Fetch::Ideas(slug)));
        }
        Got::Chose(slug, id, text) => {
            app.sx.deciding.remove(&(slug.clone(), id.clone()));
            app.sx.gate_note = None;
            app.toast(text, Tone::Ok);
            app.send(crate::backend::Cmd::Refresh(crate::model::Fetch::Gates));
        }
        Got::Decided(slug, id, text) => {
            app.sx.deciding.remove(&(slug.clone(), id.clone()));
            app.sx.gate_note = None;
            let token = v.get("undo_token").and_then(|t| t.as_str()).map(String::from);
            let until = v.get("undo_until").and_then(|t| t.as_str()).map(String::from);
            app.toast_undo(text, Tone::Ok, token.map(|token| Undo::Gate { token }));
            // The undo window is the service's (60 s for irreversible kinds).
            if let (Some(t), Some(u)) = (app.toasts.last_mut(), until.and_then(|u| crate::fmt::secs_until(&u, chrono::Utc::now()))) {
                t.until = std::time::Instant::now() + Duration::from_secs(u.clamp(1, 120) as u64);
            }
            app.send(crate::backend::Cmd::Refresh(crate::model::Fetch::Gates));
            for k in [DKey::Plan(slug.clone()), DKey::PlanHistory(slug.clone()), DKey::Kickoff(slug)] {
                if app.sx.store.vals.contains_key(&k) {
                    want(app, k);
                }
            }
        }
    }
    Task::none()
}

fn reread_for(app: &mut App, g: &Got) {
    match g {
        Got::KickState(s) | Got::KickEdited(s) | Got::KickApproved(s) => want(app, DKey::Kickoff(s.clone())),
        Got::Wrote(_, keys) => {
            for k in keys.clone() {
                want(app, k);
            }
        }
        Got::IdeaAdded(s) => want(app, DKey::Ideas(s.clone())),
        Got::ExpStopped(s, e) => {
            want(app, DKey::Runs(s.clone()));
            want(app, DKey::Stages(s.clone(), e.clone()));
        }
        _ => {}
    }
    app.send(crate::backend::Cmd::Refresh(crate::model::Fetch::Gates));
}

fn land_kickoff(app: &mut App, slug: &str, v: Value) {
    let k = DKey::Kickoff(slug.to_string());
    let val = k.parse(v);
    if matches!(val, DVal::Kickoff(_)) {
        app.sx.store.vals.insert(k.clone(), data::Entry { val, at: app.vm.seq });
        after_data(app, &k);
    } else {
        want(app, k);
    }
}

/// Derived state after a read lands.
fn after_data(app: &mut App, k: &DKey) {
    match k {
        DKey::Kickoff(slug) => {
            if let Some(view) = app.sx.store.kickoff(slug).cloned() {
                let kv = kickoff_model::KVm::from_view(&view);
                app.sx.kick.answers.entry(slug.clone()).or_default().sync(kv.round, &kv.questions);
                if let Some(d) = &view.draft {
                    app.sx.kick.approval.entry(slug.clone()).or_default().sync(d, &view.must_confirm);
                }
            }
        }
        DKey::Exp(slug, exp) => comp::card_into_transcript(app, slug, exp),
        _ => {}
    }
}

/// Approve a gate from these screens (the service holds irreversible kinds for 60 s).
pub fn approve_gate(app: &mut App, slug: &str, id: &str) {
    decide(app, slug, id, true);
}

pub fn decide(app: &mut App, slug: &str, id: &str, approve: bool) {
    let key = (slug.to_string(), id.to_string());
    if app.sx.deciding.contains(&key) {
        return;
    }
    if !app.vm.can_write() {
        app.toast(if app.vm.service.mock { "Read-only: the mock server does not decide gates" } else { "Not connected to the service" }, Tone::Info);
        return;
    }
    let gv = app.vm.gates.iter().find(|g| g.slug == slug && g.id == id).cloned();
    // A kickoff gate is approved only through the approval form (it carries the ticked
    // must-confirm fields; a bare gate.approve is refused): open the form instead.
    if approve && gv.as_ref().is_some_and(|g| g.kind == "kickoff") {
        app.sx.kick.sel = Some(slug.to_string());
        app.go(Route::Kickoff, true);
        app.toast("Approve the kickoff here: tick the fields that need you, then Approve", Tone::Info);
        return;
    }
    // An acknowledgement has no reject: R acknowledges too (gates_model::acknowledgement).
    let approve = approve || gv.as_ref().is_some_and(|g| gates_model::acknowledgement(&g.kind));
    if let Some(why) = gv.as_ref().filter(|_| approve).and_then(|g| gates_model::approve_blocked(&gates_model::gate_vm(g), app.now)) {
        app.toast(why, Tone::Info);
        return;
    }
    app.sx.deciding.insert(key);
    let (method, verb) = if approve { (m::GATE_APPROVE, "Approved") } else { (m::GATE_REJECT, "Rejected") };
    let mut params = json!({"slug": slug, "id": id, "via": "app"});
    if let Some(r) = gv.as_ref().map(|g| g.rev.clone()).filter(|r| !r.is_empty()) {
        params["expect_rev"] = json!(r);
    }
    let held = approve && gv.as_ref().is_some_and(|g| g.irreversible);
    let text = if held { format!("{verb} {slug} {id}: applies in 60 s unless you undo (Ctrl+Z)") } else { format!("{verb} {slug} {id}") };
    app.call(method, params, format!("{verb} {id}"), OnOk::Screen(Got::Decided(slug.into(), id.into(), text)));
}

// ---------- update ----------

pub fn update(app: &mut App, msg: SMsg) -> Task<Msg> {
    let t = match msg {
        SMsg::K(m) => kickoff::update(app, m),
        SMsg::C(m) => comp::update(app, m),
        SMsg::G(m) => inbox::update(app, m),
        SMsg::I(m) => ideas::update(app, m),
        SMsg::Retry(k) => {
            app.sx.store.dirty.insert(k.clone());
            want(app, k);
            Task::none()
        }
    };
    refresh(app);
    t
}

/// Screen keys, before the keymap. None: not handled here.
pub fn key(app: &mut App, cands: &[Combo], named: Option<&'static str>, typing: bool) -> Option<Task<Msg>> {
    if app.palette.is_some() || app.confirm.is_some() || app.logs.is_some() || app.cheatsheet {
        return None;
    }
    let plain = |k: &str| cands.iter().any(|c| !c.mods.ctrl && !c.mods.alt && !c.mods.logo && !c.mods.shift && c.key == k);
    let ctrl = |k: &str| cands.iter().any(|c| c.mods.ctrl && !c.mods.alt && c.key == k);
    if app.sx.ask.is_some() {
        if named == Some("escape") {
            app.sx.ask = None;
            return Some(Task::none());
        }
        if named == Some("enter") {
            return Some(comp::update(app, CMsg::AskSend));
        }
        return None;
    }
    // Kickoff: the interview and the approval form.
    if let Some(slug) = kickoff::on_screen(app) {
        let kv = app.sx.store.kickoff(&slug).map(kickoff_model::KVm::from_view);
        if let Some(kv) = kv {
            if kv.stage == kickoff_model::Stage::Interview && !kv.questions.is_empty() && !kv.running && app.sx.kick.busy.is_none() {
                if ctrl("enter") || (!typing && plain("enter")) {
                    return Some(kickoff::update(app, KMsg::Send(slug, false, false)));
                }
                if !typing && plain("g") {
                    return Some(kickoff::update(app, KMsg::Send(slug, false, true)));
                }
            }
            if kv.stage == kickoff_model::Stage::Draft && ctrl("enter") {
                return Some(kickoff::update(app, KMsg::Approve(slug)));
            }
        }
    }
    match &app.route {
        Route::NeedsYou if !typing => {
            let order: Vec<(String, String)> = needs::gates(app, app.sx.needs_filter.as_deref()).iter().map(|g| (g.slug.clone(), g.id.clone())).collect();
            let cur = app.cursor.and_then(|c| order.get(c.min(order.len().saturating_sub(1)))).cloned();
            if let Some((s, id)) = cur {
                if plain("a") || plain("enter") {
                    decide(app, &s, &id, true);
                    return Some(Task::none());
                }
                if plain("r") {
                    decide(app, &s, &id, false);
                    return Some(Task::none());
                }
            }
        }
        Route::Comp(_) if named == Some("escape") && app.sx.comp.view_menu => {
            app.sx.comp.view_menu = false;
            return Some(Task::none());
        }
        Route::Comp(_) if named == Some("escape") && app.sx.comp.find_open => {
            return Some(comp::update(app, CMsg::FindClose));
        }
        _ => {}
    }
    None
}

/// Keymap actions these screens own.
pub fn action(app: &mut App, a: &str) -> Option<Task<Msg>> {
    match (a, &app.route) {
        ("transcript.find", Route::Comp(_)) => Some(comp::update(app, CMsg::FindOpen)),
        ("transcript.next", Route::Comp(_)) => Some(comp::update(app, CMsg::NextStop)),
        ("transcript.find" | "transcript.next", _) => {
            app.toast("Open a competition: find and F8 work in its transcript", Tone::Info);
            Some(Task::none())
        }
        _ => None,
    }
}

/// How often the clock must tick for these screens (None: never).
pub fn tick_every(app: &App) -> Option<Duration> {
    let now = chrono::Utc::now();
    let soon = |d: &str| crate::fmt::secs_until(d, now).is_some_and(|s| s > 0 && s < 3 * 3600);
    // Seconds only where a countdown in seconds is on screen: Needs you, and any decision
    // waiting out its undo window (strips show it everywhere). Elsewhere due times tick per
    // minute (the app's clock already does for a veto under an hour), so idle draws nothing.
    let pending = app.vm.gates.iter().any(|g| g.pending.is_some());
    let gates_shown = matches!(app.route, Route::NeedsYou | Route::Overview | Route::Comp(_));
    if gates_shown && pending {
        return Some(Duration::from_secs(1));
    }
    if matches!(app.route, Route::NeedsYou) && app.vm.gates.iter().any(|g| g.due.as_deref().is_some_and(|d| crate::fmt::secs_until(d, now).is_some_and(|s| s > 0 && s < 3600))) {
        return Some(Duration::from_secs(1));
    }
    if gates_shown && app.vm.gates.iter().any(|g| g.due.as_deref().is_some_and(soon)) {
        return Some(Duration::from_secs(60));
    }
    if let (Route::Comp(s), true) = (&app.route, app.live_shown()) {
        if let Some(st) = comp::stage_vm(app, s) {
            if st.live() && crate::fmt::secs_until(&st.started, now).is_some_and(|x| x > -7200) {
                return Some(Duration::from_secs(1));
            }
        }
    }
    None
}

/// The transcript changed (the backend's run on screen).
pub fn on_transcript(app: &mut App, run: &str, reset: bool) {
    let slug = app.tslug.clone();
    if reset || app.sx.comp.run.as_deref() != Some(run) || app.sx.comp.slug != slug {
        app.sx.comp.run = Some(run.to_string());
        app.sx.comp.slug = slug.clone();
        app.sx.comp.carded = None;
        // The role filter and tool state survive a reload.
        if app.sx.comp.hide != 0 {
            app.transcript.set_role_filter(!app.sx.comp.hide & 31);
        }
        if app.sx.comp.tools_open {
            app.transcript.set_all_tools_expanded(true);
        }
        if let Some(s) = &slug {
            comp::divider_and_scroll(app, s, run);
            if let Some(e) = run_exp(run) {
                if app.sx.store.exp(s, &e).is_some() {
                    comp::card_into_transcript(app, s, &e);
                } else {
                    want(app, DKey::Exp(s.clone(), e));
                }
            }
        }
        if app.sx.comp.find_open && !app.sx.comp.find_q.is_empty() {
            let q = app.sx.comp.find_q.clone();
            app.transcript.find(&q);
            app.sx.comp.find = app.transcript.find_status();
        }
    }
}

