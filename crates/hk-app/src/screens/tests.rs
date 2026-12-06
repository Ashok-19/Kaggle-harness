//! App-level tests of these screens: keyboard flows, the kickoff state machine through the
//! real `App::update`, undo, confirmations, data refresh. The socket is a channel: every call
//! the app makes is read back as a `Cmd::Call` and answered by hand (write paths are not
//! testable against the read-only mock server).

use super::*;
use crate::app::{Args, Msg, Route};
use crate::backend::{Cmd, Update};
use crate::client::RpcError;
use crate::keymap::{Combo, Mods};
use crate::model::{Conn, ServiceState, Vm};
use hk_proto::{self as p, codes, methods as m};
use serde_json::{json, Value};
use std::sync::{Arc, Once};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver};

fn env() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let d = std::env::temp_dir().join(format!("hk-app-screens-{}", std::process::id()));
        std::env::set_var("XDG_CONFIG_HOME", d.join("cfg"));
        std::env::set_var("XDG_STATE_HOME", d.join("state"));
    });
}

struct T {
    app: App,
    rx: UnboundedReceiver<Cmd>,
}

fn live_vm() -> Vm {
    let mut vm = Vm::default();
    vm.conn = Conn::Connected;
    vm.service.state = ServiceState::Running;
    vm.service.pid = Some(7);
    vm.seq = 10;
    vm
}

fn comp(slug: &str) -> p::CompSummary {
    p::CompSummary { slug: slug.into(), name: slug.into(), competition: slug.into(), activity: "active".into(), approved: true, phase: "explore".into(), metric: "auc".into(), direction: "max".into(), ..Default::default() }
}

impl T {
    fn new() -> T {
        env();
        let (tx, rx) = unbounded_channel();
        let (app, _) = App::new(&Args { socket: Some("/nonexistent/hk.sock".into()), bench: None, open: Some("overview".into()), pane: None, tab: None, show: None }, tx);
        let mut t = T { app, rx };
        t.set_vm(|_| {});
        t.calls();
        t
    }

    fn set_vm(&mut self, f: impl FnOnce(&mut Vm)) {
        let mut vm = (*self.app.vm).clone();
        if vm.conn != Conn::Connected {
            vm = live_vm();
        }
        f(&mut vm);
        let _ = self.app.update(Msg::Backend(Update::Vm(Arc::new(vm))));
    }

    /// Every call sent since the last look: (req, method, params).
    fn calls(&mut self) -> Vec<(u64, String, Value)> {
        let mut v = vec![];
        while let Ok(c) = self.rx.try_recv() {
            if let Cmd::Call { req, method, params } = c {
                v.push((req, method, params));
            }
        }
        v
    }

    fn only(&mut self, method: &str) -> (u64, Value) {
        let cs: Vec<_> = self.calls().into_iter().filter(|c| c.1 != m::COMP_SEEN).collect();
        let hits: Vec<_> = cs.iter().filter(|c| c.1 == method).collect();
        assert_eq!(hits.len(), 1, "one {method} call expected, got {:?}", cs.iter().map(|c| c.1.clone()).collect::<Vec<_>>());
        (hits[0].0, hits[0].2.clone())
    }

    fn answer(&mut self, req: u64, method: &str, result: Result<Value, RpcError>) {
        let _ = self.app.update(Msg::Backend(Update::Reply { req, method: method.into(), params: json!({}), result }));
    }

    fn s(&mut self, m: SMsg) {
        let _ = self.app.update(Msg::S(m));
    }

    fn key(&mut self, k: &str, ctrl: bool, typing: bool) {
        let named = match k {
            "enter" => Some("enter"),
            "escape" => Some("escape"),
            _ => None,
        };
        let c = Combo::new(Mods { ctrl, ..Default::default() }, k);
        let _ = self.app.update(Msg::Key { cands: vec![c], named, typing });
    }

    fn toast_has(&self, s: &str) -> bool {
        self.app.toasts.iter().any(|t| t.text.contains(s))
    }
}

fn interview_state(round: u32) -> Value {
    json!({"slug": "s5", "competition": "playground-series-s5e3", "stage": "interview", "round": round, "max_rounds": 5, "running": false, "user_text": "top 10%",
        "questions": [
            {"id": "1", "coverage": "gpu", "text": "GPU hours a week?", "options": [{"key": "a", "label": "0", "selects": "gpu:0"}, {"key": "b", "label": "6", "selects": "gpu:6"}], "recommended": "b"},
            {"id": "2", "coverage": "public_code", "text": "Public notebooks?", "options": [{"key": "a", "label": "ideas only", "selects": "pc:ideas"}, {"key": "b", "label": "allowed", "selects": "pc:ok"}], "recommended": "a"}
        ],
        "coverage": {"gpu": {"status": "open"}, "public_code": {"status": "open"}}, "rev": format!("r{round}")})
}

fn draft_state() -> Value {
    let (d, must) = super::kickoff_model::tests_draft();
    json!({"slug": "s5", "competition": "playground-series-s5e3", "stage": "draft", "round": 2, "running": false, "gate": "g001", "rev": "rd", "waiting_on_user": true,
        "draft": d, "must_confirm": must, "screen": "KICKOFF DRAFT\n", "blockers": [],
        "progress": [{"ts": "2026-11-29T00:00:00Z", "key": "metric", "line": "metric: auc [fact; Evaluation page]", "value": "auc", "tag": "fact", "evidence": "Evaluation page"}]})
}

#[test]
fn kickoff_start_interview_and_approve() {
    let mut t = T::new();
    t.app.go(Route::Kickoff, true);
    t.calls();
    // The composer: URL and goals, drafts kept in layout.json.
    t.s(SMsg::K(KMsg::Url("playground-series-s5e3".into())));
    t.s(SMsg::K(KMsg::Goals(iced::widget::text_editor::Action::Edit(iced::widget::text_editor::Edit::Paste(Arc::new("Aim for the top 10%.\nNo external data.".into()))))));
    assert_eq!(t.app.layout.drafts.get("kickoff.url").map(String::as_str), Some("playground-series-s5e3"));
    assert!(t.app.layout.drafts.get("kickoff.goals").is_some_and(|g| g.contains("No external data")));
    t.s(SMsg::K(KMsg::Start));
    let (req, p) = t.only(m::KICKOFF_START);
    assert_eq!(p["comp"], "playground-series-s5e3");
    assert!(p["text"].as_str().unwrap().contains("top 10%"));
    t.answer(req, m::KICKOFF_START, Ok(json!({"slug": "s5", "competition": "playground-series-s5e3", "stage": "onboarding", "round": 0, "running": true, "rev": "r0"})));
    assert_eq!(t.app.sx.kick.sel.as_deref(), Some("s5"));
    assert!(t.app.layout.drafts.get("kickoff.url").is_none(), "the composer draft is cleared once started");
    // Onboarding finishes: the interview arrives (a kickoff event, then the re-read).
    t.set_vm(|vm| {
        vm.stamps.insert("kickoff|s5".into(), 20);
        vm.seq = 20;
    });
    let cs = t.calls();
    let kg = cs.iter().find(|c| c.1 == m::KICKOFF_GET).expect("the kickoff is re-read after its event (it carries its progress lines)").clone();
    assert!(cs.iter().all(|c| c.1 != m::EVENTS_QUERY), "progress comes with kickoff.get, not from the event log");
    t.answer(kg.0, m::KICKOFF_GET, Ok(interview_state(1)));
    let a = &t.app.sx.kick.answers["s5"];
    assert_eq!(a.pick("1"), Some(&kickoff_model::Pick::Key("b".into())), "recommended preselected");
    // Typing in a field: Enter does not send.
    t.key("enter", false, true);
    assert!(t.calls().is_empty());
    // Enter accepts all (the preselected recommendations).
    t.key("enter", false, false);
    let (req, p) = t.only(m::KICKOFF_ANSWER);
    assert_eq!(p["answers"], json!({"1": "b", "2": "a"}));
    assert_eq!(p["expect_rev"], "r1");
    assert!(p.get("go").is_none());
    // A second Enter while the first is in flight sends nothing.
    t.key("enter", false, false);
    assert!(t.calls().is_empty(), "one answer at a time");
    t.answer(req, m::KICKOFF_ANSWER, Ok(interview_state(2)));
    // Round 2: change an answer, add a note, then G = enough, go.
    t.s(SMsg::K(KMsg::Pick("s5".into(), "2".into(), "b".into())));
    t.s(SMsg::K(KMsg::Note("s5".into(), "1".into(), "nights only".into())));
    t.key("g", false, false);
    let (req, p) = t.only(m::KICKOFF_ANSWER);
    assert_eq!(p["answers"], json!({"1": "b", "2": "b"}));
    assert_eq!(p["go"], true);
    assert_eq!(p["notes"]["1"], "nights only");
    t.answer(req, m::KICKOFF_ANSWER, Ok(draft_state()));
    // The approval form comes from the structured draft; the ticks are the service's list.
    let ap = &t.app.sx.kick.approval["s5"];
    assert_eq!(ap.form.directions.len(), 2);
    assert_eq!(ap.form.must_keys(), vec!["cv", "direction", "gpu_hours_week", "hidden_rows", "metric"]);
    assert_eq!(ap.form.directions[0].enforcement, "allowed_sources: competition only");
    t.key("enter", true, false);
    assert!(t.calls().is_empty(), "blocked: ticks missing");
    assert!(t.toast_has("tick"));
    // Save edits: kickoff.edit with the structured draft.
    t.s(SMsg::K(KMsg::Field("s5".into(), "hidden_rows".into(), "200000".into())));
    t.s(SMsg::K(KMsg::DirClass("s5".into(), 1, "avoid")));
    t.s(SMsg::K(KMsg::Save("s5".into())));
    let (req, p) = t.only(m::KICKOFF_EDIT);
    assert!(p.get("toml").is_none(), "never kickoff.toml");
    let f = p["draft"]["fields"].as_array().unwrap().iter().find(|f| f["key"] == "hidden_rows").unwrap().clone();
    assert_eq!(f["value"], 200000);
    assert_eq!(p["draft"]["directions"][1]["class"], "avoid");
    assert_eq!(p["expect_rev"], "rd");
    t.answer(req, m::KICKOFF_EDIT, Err(RpcError { code: codes::FAILED, message: "nope".into(), data: None }));
    // Approve: one kickoff.approve with the edited draft and the ticked keys.
    t.s(SMsg::K(KMsg::TickAll("s5".into())));
    t.key("enter", true, false);
    let (req, p) = t.only(m::KICKOFF_APPROVE);
    assert_eq!(p["confirmed"], json!(["cv", "direction", "gpu_hours_week", "hidden_rows", "metric"]));
    assert_eq!(p["draft"]["directions"][1]["class"], "avoid");
    assert_eq!(p["expect_rev"], "rd");
    let mut approved = draft_state();
    approved["stage"] = json!("approved");
    approved["waiting_on_user"] = json!(false);
    t.answer(req, m::KICKOFF_APPROVE, Ok(approved));
    assert!(t.toast_has("kickoff approved"));
    assert_eq!(kickoff_model::KVm::from_view(t.app.sx.store.kickoff("s5").unwrap()).stage, kickoff_model::Stage::Approved);
}

#[test]
fn kickoff_approval_is_held_with_undo() {
    let mut t = T::new();
    t.app.sx.kick.sel = Some("s5".into());
    t.app.go(Route::Kickoff, true);
    let (req, _) = t.only(m::KICKOFF_GET);
    t.answer(req, m::KICKOFF_GET, Ok(draft_state()));
    t.s(SMsg::K(KMsg::Field("s5".into(), "hidden_rows".into(), "200000".into())));
    t.s(SMsg::K(KMsg::TickAll("s5".into())));
    t.key("enter", true, false);
    let (req, _) = t.only(m::KICKOFF_APPROVE);
    let mut held = draft_state();
    held["undo_token"] = json!("ku");
    held["undo_until"] = json!("2099-01-01T00:00:00Z");
    held["deferred"] = json!(true);
    t.answer(req, m::KICKOFF_APPROVE, Ok(held));
    assert!(t.toast_has("applies in 60 s"), "held: the approval waits out the undo window");
    t.key("z", true, false);
    let (_, p) = t.only(m::GATE_UNDO);
    assert_eq!(p["token"], "ku");
}

#[test]
fn not_entered_recheck_and_rules() {
    let mut t = T::new();
    t.app.sx.kick.sel = Some("hp".into());
    t.app.go(Route::Kickoff, true);
    let (req, _) = t.only(m::KICKOFF_GET);
    t.answer(req, m::KICKOFF_GET, Ok(json!({"slug": "hp", "competition": "house-prices", "stage": "needs_entry", "round": 0, "running": false, "user_text": "beat 0.12", "rev": "r", "waiting_on_user": true})));
    let kv = kickoff_model::KVm::from_view(t.app.sx.store.kickoff("hp").unwrap());
    assert!(kv.waits_on_user());
    assert_eq!(kv.rules_url(), "https://www.kaggle.com/competitions/house-prices/rules");
    t.s(SMsg::K(KMsg::Recheck("hp".into())));
    let (_, p) = t.only(m::KICKOFF_START);
    assert_eq!((p["comp"].as_str(), p["slug"].as_str(), p["text"].as_str()), (Some("house-prices"), Some("hp"), Some("beat 0.12")));
    t.app.sx.kick.busy = None;
    // Reject ends the kickoff through kickoff.cancel (it records "via app").
    t.s(SMsg::K(KMsg::Reject("hp".into())));
    let (req, p) = t.only(m::KICKOFF_CANCEL);
    assert_eq!(p["expect_rev"], "r");
    t.answer(req, m::KICKOFF_CANCEL, Ok(json!({"slug": "hp", "competition": "house-prices", "stage": "rejected", "round": 0, "running": false, "rev": "r2"})));
    assert_eq!(kickoff_model::KVm::from_view(t.app.sx.store.kickoff("hp").unwrap()).stage, kickoff_model::Stage::Rejected);
}

fn gate(slug: &str, id: &str, kind: &str, ts: &str) -> p::GateView {
    p::GateView { slug: slug.into(), id: id.into(), kind: kind.into(), status: "open".into(), ts: ts.into(), summary: format!("{kind} {id}"), data: json!({}), irreversible: kind == "submit", due: None, decided_via: None, pending: None, rev: format!("rev-{id}") }
}

#[test]
fn inbox_keys_undo_and_read_only() {
    let mut t = T::new();
    t.set_vm(|vm| {
        vm.comps = vec![comp("titanic"), comp("s5")];
        vm.gates = vec![gate("titanic", "g002", "submit", "2026-11-29T01:00:00Z"), gate("s5", "g001", "cv_change", "2026-11-29T02:00:00Z")];
    });
    t.app.go(Route::NeedsYou, true);
    t.calls();
    // J moves the cursor (the shell's list.next), A approves the gate under it.
    let order: Vec<String> = gates_model::inbox_order(&t.app.vm.gates).iter().map(|g| g.id.clone()).collect();
    assert_eq!(order, vec!["g001", "g002"], "newest first");
    t.key("j", false, false);
    assert_eq!(t.app.cursor, Some(0));
    t.key("j", false, false);
    t.key("a", false, false);
    let (req, p) = t.only(m::GATE_APPROVE);
    assert_eq!((p["id"].as_str(), p["expect_rev"].as_str(), p["via"].as_str()), (Some("g002"), Some("rev-g002"), Some("app")));
    // While the decision is in flight, A again sends nothing.
    t.key("a", false, false);
    assert!(t.calls().is_empty());
    t.answer(req, m::GATE_APPROVE, Ok(json!({"ok": true, "gate": {}, "undo_token": "tok", "undo_until": "2099-01-01T00:00:00Z", "deferred": true})));
    assert!(t.toast_has("applies in 60 s"), "irreversible: held, with undo");
    t.key("z", true, false);
    let (_, p) = t.only(m::GATE_UNDO);
    assert_eq!(p["token"], "tok");
    // R rejects; a stale revision says so and re-reads the gates.
    t.key("k", false, false);
    t.key("r", false, false);
    let (req, p) = t.only(m::GATE_REJECT);
    assert_eq!(p["id"], "g001");
    t.answer(req, m::GATE_REJECT, Err(RpcError { code: codes::STALE_REV, message: "changed".into(), data: None }));
    assert!(t.toast_has("changed elsewhere"));
    // Typing does not decide.
    t.key("a", false, true);
    assert!(t.calls().iter().all(|c| c.1 != m::GATE_APPROVE));
    // The mock is read-only: keys say so and send nothing.
    t.set_vm(|vm| vm.service.mock = true);
    t.calls();
    t.key("a", false, false);
    assert!(t.calls().is_empty());
    assert!(t.toast_has("Read-only"));
}

#[test]
fn plan_veto_with_undo() {
    let mut t = T::new();
    t.set_vm(|vm| vm.comps = vec![comp("titanic")]);
    t.s(SMsg::G(GMsg::Plan("titanic".into(), "g007".into(), false)));
    let (req, p) = t.only(m::PLAN_VETO);
    assert_eq!(p["gate"], "g007");
    t.answer(req, m::PLAN_VETO, Ok(json!({"ok": true, "gate": {}, "undo_token": "pv", "undo_until": "2099-01-01T00:00:00Z"})));
    let id = t.app.toasts.iter().find(|x| x.undo.is_some()).unwrap().id;
    let _ = t.app.update(Msg::ToastUndo(id));
    let (_, p) = t.only(m::GATE_UNDO);
    assert_eq!(p["token"], "pv");
}

#[test]
fn composer_slash_commands_and_drafts() {
    let mut t = T::new();
    t.set_vm(|vm| vm.comps = vec![comp("titanic")]);
    t.app.go(Route::Comp("titanic".into()), true);
    t.calls();
    t.s(SMsg::C(CMsg::Compose("/submit e4".into())));
    assert_eq!(t.app.layout.drafts.get("compose:titanic").map(String::as_str), Some("/submit e4"), "the draft is kept");
    t.s(SMsg::C(CMsg::Send));
    let (_, p) = t.only(m::ACT_SUBMIT);
    assert_eq!(p["exp"], "e0004");
    assert!(!t.app.layout.drafts.contains_key("compose:titanic"), "sent: the draft is cleared");
    t.s(SMsg::C(CMsg::Compose("/bogus".into())));
    t.s(SMsg::C(CMsg::Send));
    assert!(t.calls().is_empty());
    assert!(t.app.sx.comp.note.as_deref().unwrap().contains("unknown command"));
    assert_eq!(t.app.layout.drafts.get("compose:titanic").map(String::as_str), Some("/bogus"), "an error keeps the draft");
    // An idea: refused by the gate → its reason; accepted → undo = withdraw.
    t.s(SMsg::C(CMsg::Compose("Target-encode the ticket prefix inside the folds".into())));
    t.s(SMsg::C(CMsg::Send));
    let (req, p) = t.only(m::IDEA_ADD);
    assert_eq!(p["text"], "Target-encode the ticket prefix inside the folds");
    t.answer(req, m::IDEA_ADD, Ok(json!({"refused": {"reason": "matches tombstone t0003", "evidence": ["e0002"]}})));
    assert!(t.toast_has("refused it: matches tombstone t0003 (e0002)"));
    t.s(SMsg::C(CMsg::Mode(comp_model::Mode::Strategist)));
    t.s(SMsg::C(CMsg::Compose("the LB gap is too large".into())));
    t.s(SMsg::C(CMsg::Send));
    let (req, p) = t.only(m::ACT_STRATEGIST);
    assert_eq!(p["reason"], "the LB gap is too large");
    // The service asks to confirm (it spends quota): the shared dialog, then confirm: true.
    t.answer(req, m::ACT_STRATEGIST, Err(RpcError { code: codes::NEEDS_CONFIRMATION, message: "Run the strategist now?".into(), data: Some(json!({"summary": "Run the strategist now?", "before": null, "after": {"action": "act.strategist"}})) }));
    assert!(t.app.confirm.is_some());
    let _ = t.app.update(Msg::Confirm(true));
    let (_, p) = t.only(m::ACT_STRATEGIST);
    assert_eq!(p["confirm"], true);
}

#[test]
fn actions_menu_step_asks_for_the_idea() {
    let mut t = T::new();
    t.set_vm(|vm| {
        vm.comps = vec![comp("titanic")];
        vm.ideas.insert("titanic".into(), vec![crate::model::IdeaRef { id: "i0004".into(), text: "WCG rules on the residual males".into(), status: "queued".into() }]);
    });
    t.app.go(Route::Comp("titanic".into()), true);
    t.calls();
    t.s(SMsg::C(CMsg::Act("step".into(), String::new())));
    assert_eq!(t.app.sx.ask.as_ref().unwrap().input, "WCG rules on the residual males", "prefilled with the top queued idea");
    // Esc cancels; Enter continues.
    t.key("escape", false, false);
    assert!(t.app.sx.ask.is_none());
    t.s(SMsg::C(CMsg::Act("step".into(), String::new())));
    t.key("enter", false, false);
    let (_, p) = t.only(m::ACT_STEP);
    assert_eq!(p["idea"], "WCG rules on the residual males");
    // Exp-taking actions use the experiment in focus.
    t.app.focus_exp = Some("e0003".into());
    let _ = t.app.update(Msg::S(SMsg::C(CMsg::Act("rerun".into(), comp::default_exp(&t.app, "titanic").unwrap()))));
    let (_, p) = t.only(m::ACT_RERUN);
    assert_eq!(p["exp"], "e0003");
}

#[test]
fn reads_follow_topic_stamps() {
    let mut t = T::new();
    t.set_vm(|vm| vm.comps = vec![comp("titanic")]);
    t.app.go(Route::Comp("titanic".into()), true);
    // A first visit lands on Progress, which never reads the log or the runs.
    assert_eq!(t.app.comp_tab(), Some(crate::app::CompTab::Progress));
    let cs = t.calls();
    assert!(cs.iter().all(|c| c.1 != m::EVENTS_QUERY && c.1 != m::RUNS_LIST), "Progress reads no log");
    assert!(cs.iter().any(|c| c.1 == m::LEDGER_QUERY), "Progress reads the ledger");
    t.app.set_tab(crate::app::CompTab::Live);
    let cs = t.calls();
    let log = cs.iter().find(|c| c.1 == m::EVENTS_QUERY).expect("the log is read").clone();
    assert!(cs.iter().any(|c| c.1 == m::RUNS_LIST));
    // Nothing new: no re-read, however many view models arrive.
    t.set_vm(|_| {});
    t.set_vm(|_| {});
    assert!(t.calls().iter().all(|c| c.1 != m::EVENTS_QUERY), "in flight: not sent twice");
    t.answer(log.0, m::EVENTS_QUERY, Ok(json!({"events": [{"slug": "titanic", "ts": "2026-11-29T00:00:00Z", "kind": "step_start", "data": {"exp": "e0007", "idea": "x"}}], "total": 1})));
    t.set_vm(|_| {});
    let cs = t.calls();
    assert!(cs.iter().all(|c| c.1 != m::EVENTS_QUERY));
    // The stage card reads the service's stage timeline of the latest experiment.
    let st = cs.iter().find(|c| c.1 == m::EXP_STAGES).expect("exp.stages of the latest experiment").clone();
    assert_eq!(st.2["exp"], "e0007");
    t.answer(st.0, m::EXP_STAGES, Ok(json!({"slug": "titanic", "exp": "e0007", "stages": [{"exp": "e0007", "stage": "worker", "status": "done", "ts": "2026-11-29T00:00:00Z"}, {"exp": "e0007", "stage": "smoke", "status": "started", "ts": "2026-11-29T00:01:00Z"}], "current": "smoke"})));
    let sv = comp::stage_vm(&t.app, "titanic").unwrap();
    assert_eq!((sv.exp.as_str(), sv.idea.as_str(), sv.current()), ("e0007", "x", Some(2)));
    // A live exp.stage event about another experiment moves the card to it.
    t.set_vm(|vm| {
        vm.exp_stage.insert("titanic".into(), p::ExpStage { exp: "e0008".into(), stage: "worker".into(), status: "started".into(), ts: "t".into(), ..Default::default() });
        vm.stamps.insert("exp|titanic".into(), 40);
    });
    assert!(t.calls().iter().any(|c| c.1 == m::EXP_STAGES && c.2["exp"] == "e0008"));
    // Another competition's log line does not re-read this one; its own does.
    t.set_vm(|vm| {
        vm.stamps.insert("log|other".into(), 50);
    });
    assert!(t.calls().iter().all(|c| c.1 != m::EVENTS_QUERY));
    t.set_vm(|vm| {
        vm.stamps.insert("log|titanic".into(), 60);
    });
    assert!(t.calls().iter().any(|c| c.1 == m::EVENTS_QUERY));
    // The plan pane wants the plan and its version history (never rebuilt from gates).
    let _ = t.app.update(Msg::TogglePane(crate::app::Pane::Plan));
    let cs = t.calls();
    assert!(cs.iter().any(|c| c.1 == m::PLAN_GET) && cs.iter().any(|c| c.1 == m::PLAN_HISTORY));
    assert!(cs.iter().all(|c| c.1 != m::GATE_LIST));
}

#[test]
fn ideas_and_directions_writes() {
    let mut t = T::new();
    t.set_vm(|vm| vm.comps = vec![comp("titanic")]);
    // Ideas are a competition tab (g d / nav.ideas opens it).
    t.app.go(Route::Comp("titanic".into()), true);
    let _ = t.app.update(Msg::Act("nav.ideas".into()));
    assert_eq!(t.app.comp_tab(), Some(crate::app::CompTab::Ideas));
    let cs = t.calls();
    for mm in [m::IDEAS_LIST, m::TOMBSTONES_LIST, m::DIRECTIONS_LIST] {
        assert!(cs.iter().any(|c| c.1 == mm), "{mm}");
    }
    t.s(SMsg::I(IMsg::NewText("Blend the WCG model with a small GBM".into())));
    t.s(SMsg::I(IMsg::NewPri(1)));
    t.s(SMsg::I(IMsg::Add));
    let (req, p) = t.only(m::IDEA_ADD);
    assert_eq!(p["priority"], 1);
    t.answer(req, m::IDEA_ADD, Ok(json!({"added": {"id": "i0011", "ts": "t", "source": "user", "draft": {"text": "x"}, "status": "queued"}})));
    let u = t.app.toasts.iter().find(|x| x.undo.is_some()).expect("undo = withdraw");
    assert!(matches!(&u.undo, Some(crate::app::Undo::Call { method, .. }) if method == m::IDEA_WITHDRAW));
    t.calls();
    // Retiring an enforced direction: the service asks, the app shows before/after once.
    t.s(SMsg::I(IMsg::DirRetire("D1".into())));
    let (req, _) = t.only(m::DIRECTIONS_RETIRE);
    t.answer(req, m::DIRECTIONS_RETIRE, Err(RpcError { code: codes::NEEDS_CONFIRMATION, message: "Retire D1?".into(), data: Some(json!({"summary": "Retire D1?", "before": {"status": "active"}, "after": {"status": "retired"}})) }));
    let cf = t.app.confirm.as_ref().expect("confirmation");
    assert!(cf.rows.iter().any(|r| r.0 == "status" && r.3));
    let _ = t.app.update(Msg::Confirm(true));
    let (req, p) = t.only(m::DIRECTIONS_RETIRE);
    assert_eq!(p["confirm"], true);
    t.answer(req, m::DIRECTIONS_RETIRE, Ok(json!({"direction": {}})));
    assert!(t.toast_has("D1 retired"));
}

/// The Live tab's run panel and chat: stats from the backend land in the panel (and the pulse
/// under the chat), a failed call opens, and "Show more" fetches the full result.
#[test]
fn live_chat_panel_and_show_more() {
    let mut t = T::new();
    t.set_vm(|vm| vm.comps = vec![comp("titanic")]);
    t.app.go(Route::Comp("titanic".into()), true);
    t.app.set_tab(crate::app::CompTab::Live);
    t.calls();
    use crate::tmap::TOp;
    let st = p::RunStats { model: "claude-opus-5-5".into(), role: "adapter_author".into(), engine: Some("claude".into()), context_tokens: 27_000, context_ceiling: 150_000, context_window: 1_000_000, tool_calls: 2, tool_errors: 1, pulse: Some(p::Pulse { kind: "thinking".into(), tokens: Some(9000), ..Default::default() }), ..Default::default() };
    let ops = vec![
        TOp::Call { id: "t1".into(), name: "Bash".into(), summary: "pytest -x".into(), input: "pytest -x".into(), input_more: false, offset: 400 },
        TOp::CallResult { id: "t1".into(), text: "E assert".into(), more: true, bytes: 9000, is_error: true, offset: 800 },
    ];
    let _ = t.app.update(Msg::Backend(Update::Transcript(crate::backend::TUpdate { slug: "titanic".into(), run: "adapter_author-20261206-090715".into(), reset: true, ops, stats: Some(st) })));
    assert_eq!(t.app.tstats.as_ref().map(|s| s.tool_errors), Some(1));
    assert_eq!(super::comp_model::pulse_line(t.app.tstats.as_ref().unwrap()).as_deref(), Some("Thinking · ~9k tokens"));
    assert!(t.app.sx.comp.rail, "the run panel is open by default");
    let _ = t.app.view();
    // A later update without stats keeps them; one with stats replaces them.
    let _ = t.app.update(Msg::Backend(Update::Transcript(crate::backend::TUpdate { slug: "titanic".into(), run: "adapter_author-20261206-090715".into(), reset: false, ops: vec![], stats: None })));
    assert!(t.app.tstats.is_some());
    // "Show more" on the failed result: transcript.line for that line and call.
    let n = t.app.transcript.len();
    let idx = (0..n).find(|i| matches!(t.app.transcript.content(*i).as_deref(), Some(hk_ui::ItemContent::Call(_)))).expect("the call");
    t.calls();
    let _ = t.app.update(Msg::Link(hk_ui::Link::Action(crate::tmap::more_key(true, 800, "t1"))));
    let (req, prm) = t.only(m::TRANSCRIPT_LINE);
    assert_eq!((prm["run"].as_str(), prm["offset"].as_u64(), prm["tool_use_id"].as_str()), (Some("adapter_author-20261206-090715"), Some(800), Some("t1")));
    t.answer(req, m::TRANSCRIPT_LINE, Ok(json!({"tool_use_id": "t1", "text": "E assert\nfull trace", "truncated": false})));
    let Some(hk_ui::ItemContent::Call(c)) = t.app.transcript.content(idx).as_deref().cloned() else { panic!() };
    assert_eq!(c.sections[1].text, "E assert\nfull trace");
    assert!(c.sections[1].more.is_none());
    // Closing the panel is remembered per competition.
    t.s(SMsg::C(CMsg::Rail));
    assert!(t.app.layout.comps["titanic"].panel_closed);
}

#[test]
fn transcript_divider_scroll_and_cards() {
    let mut t = T::new();
    t.set_vm(|vm| {
        let mut c = comp("titanic");
        c.since.line = "2 runs · 1 gate waiting".into();
        vm.comps = vec![c];
    });
    t.app.go(Route::Comp("titanic".into()), true);
    t.app.set_tab(crate::app::CompTab::Live);
    t.calls();
    t.app.layout.comps.entry("titanic".into()).or_default().seen_at = Some("2026-11-28T10:00:00Z".into());
    use crate::tmap::TOp;
    let md = |s: &str| TOp::Push(hk_ui::ItemContent::Markdown(s.into()));
    let ops = vec![TOp::Push(hk_ui::ItemContent::Divider("run e0006/r0".into())), TOp::Ts("2026-11-28T09:00:00Z".into()), md("a"), md("a2"), TOp::Ts("2026-11-28T11:00:00Z".into()), md("b"), md("c")];
    let _ = t.app.update(Msg::Backend(Update::Transcript(crate::backend::TUpdate { slug: "titanic".into(), run: "e0006/r0".into(), reset: true, ops, stats: None })));
    assert_eq!(t.app.sx.comp.run.as_deref(), Some("e0006/r0"));
    // The divider sits before the first item written after you last looked (by time).
    assert!(matches!(t.app.transcript.content(3).as_deref(), Some(hk_ui::ItemContent::Divider(d)) if d.contains("since you last looked")), "{:?}", (0..t.app.transcript.len()).map(|i| t.app.transcript.content(i)).collect::<Vec<_>>());
    // The run's experiment is read for its result card, which lands at the end.
    let (req, p) = t.only(m::EXP_GET);
    assert_eq!(p["exp"], "e0006");
    let n = t.app.transcript.len();
    t.answer(req, m::EXP_GET, Ok(json!({"row": {"exp": "e0006", "holdout": 0.8, "status": "scored"}, "card": {"holdout": 0.8, "gain_vs_champion": -0.01, "acceptance": {"accept": false, "ci": [-0.03, 0.01], "p_better": 0.2}}})));
    assert_eq!(t.app.transcript.len(), n + 1);
    assert!(matches!(t.app.transcript.content(n).as_deref(), Some(hk_ui::ItemContent::Card(_))));
    // Only once per run.
    super::comp::card_into_transcript(&mut t.app, "titanic", "e0006");
    assert_eq!(t.app.transcript.len(), n + 1);
    // F8 goes to the next stop (the card).
    t.s(SMsg::C(CMsg::NextStop));
    // Leaving Live remembers when you looked; the competition reopens on Live.
    t.app.go(Route::Overview, true);
    let at = crate::fmt::parse_ts(t.app.layout.comps["titanic"].seen_at.as_deref().unwrap()).unwrap();
    assert!((chrono::Utc::now() - at).num_seconds().abs() < 5);
    assert!(t.calls().iter().any(|c| c.1 == m::COMP_SEEN), "leaving Live marks it seen");
    assert_eq!(t.app.layout.comps["titanic"].tab.as_deref(), Some("live"));
    // Find: a whole-transcript count.
    t.app.go(Route::Comp("titanic".into()), true);
    t.key("f", true, false);
    assert!(t.app.sx.comp.find_open);
    t.s(SMsg::C(CMsg::FindInput("b".into())));
    assert!(t.app.sx.comp.find.is_some());
    t.key("escape", false, false);
    assert!(!t.app.sx.comp.find_open);
}

#[test]
fn sidebar_waiting_and_kickoff_list() {
    let mut t = T::new();
    t.set_vm(|vm| {
        let mut c = comp("s5");
        c.approved = false;
        c.kickoff_stage = Some("draft".into());
        vm.comps = vec![c, comp("titanic")];
        // kickoff.list: also the kickoff that has no comp.json yet.
        vm.kickoffs = vec![
            p::KickoffSummary { slug: "s5".into(), stage: "draft".into(), waiting_on_user: true, waiting_for: Some("approval".into()), ..Default::default() },
            p::KickoffSummary { slug: "newcomp".into(), stage: "onboarding".into(), running: true, ..Default::default() },
        ];
    });
    let ks: Vec<String> = kickoff::kickoffs(&t.app).into_iter().map(|k| k.0).collect();
    assert!(ks.contains(&"s5".into()) && ks.contains(&"newcomp".into()) && !ks.contains(&"titanic".into()));
    assert!(kickoff_model::waits(&t.app.vm.kickoffs, "s5") && !kickoff_model::waits(&t.app.vm.kickoffs, "newcomp"));
    assert!(kickoff::in_kickoff(&t.app, "s5") && !kickoff::in_kickoff(&t.app, "titanic"));
    // A competition still in kickoff shows the kickoff flow in its own view.
    t.app.go(Route::Comp("s5".into()), true);
    assert!(t.calls().iter().any(|c| c.1 == m::KICKOFF_GET));
}

#[test]
fn worker_stop_research_and_order() {
    let mut t = T::new();
    t.set_vm(|vm| vm.comps = vec![comp("titanic"), comp("s5")]);
    t.app.go(Route::Comp("titanic".into()), true);
    t.app.set_tab(crate::app::CompTab::Live);
    let cs = t.calls();
    let runs = cs.iter().find(|c| c.1 == m::RUNS_LIST).unwrap().clone();
    t.answer(runs.0, m::RUNS_LIST, Ok(json!({"runs": [{"run": "e0007/r0", "role": "experimenter", "exp": "e0007", "bytes": 10, "modified": "2026-11-29T00:00:00Z", "live": true, "started": "2026-11-28T23:50:00Z"}]})));
    // Stop: worker.stop for the experiment (requeue); the service's confirmation, then confirm: true.
    t.s(SMsg::C(CMsg::StopWorker("titanic".into(), "e0007/r0".into())));
    let (req, p) = t.only(m::WORKER_STOP);
    assert_eq!((p["exp"].as_str(), p["requeue"].as_bool()), (Some("e0007"), Some(true)));
    t.answer(req, m::WORKER_STOP, Err(RpcError { code: codes::NEEDS_CONFIRMATION, message: "Stop the worker of e0007?".into(), data: Some(json!({"summary": "Stop the worker of e0007?", "before": {"state": "running"}, "after": {"state": "stopped"}})) }));
    assert!(t.app.confirm.is_some());
    let _ = t.app.update(Msg::Confirm(true));
    let (req, p) = t.only(m::WORKER_STOP);
    assert_eq!(p["confirm"], true);
    t.answer(req, m::WORKER_STOP, Ok(json!({"ok": true, "slug": "titanic", "run": "e0007/r0", "unit": "hk-x.scope", "role": "experimenter", "exp": "e0007", "requeue": true})));
    assert!(t.toast_has("stop sent"));
    // Stop experiment (any stage): exp.stop, confirmed through the shared dialog; the service's
    // line is the toast. A finished one answers stopped: false with why, no dialog.
    t.s(SMsg::C(CMsg::StopExp("titanic".into(), "e0007".into())));
    let (req, p) = t.only(m::EXP_STOP);
    assert_eq!((p["slug"].as_str(), p["exp"].as_str()), (Some("titanic"), Some("e0007")));
    t.answer(req, m::EXP_STOP, Err(RpcError { code: codes::NEEDS_CONFIRMATION, message: "Stop e0007?".into(), data: Some(json!({"summary": "Stop e0007?", "before": {"state": "running"}, "after": {"state": "stopped"}})) }));
    assert!(t.app.confirm.is_some());
    let _ = t.app.update(Msg::Confirm(true));
    let (req, p) = t.only(m::EXP_STOP);
    assert_eq!(p["confirm"], true);
    t.answer(req, m::EXP_STOP, Ok(json!({"ok": true, "slug": "titanic", "exp": "e0007", "stopped": true, "stage": "full", "idea": "i0003", "requeued": true, "message": "Stopped e0007. Its idea is back in the queue."})));
    assert!(t.toast_has("Its idea is back in the queue"));
    t.s(SMsg::C(CMsg::StopExp("titanic".into(), "e0006".into())));
    let (req, _) = t.only(m::EXP_STOP);
    t.answer(req, m::EXP_STOP, Ok(json!({"ok": true, "slug": "titanic", "exp": "e0006", "stopped": false, "message": "e0006 already finished, so there is nothing to stop."})));
    assert!(t.toast_has("nothing to stop") && t.app.confirm.is_none());
    // The research tab reads the lane's memory; Ask sends the user's question with its hook.
    t.app.set_tab(crate::app::CompTab::Ideas);
    t.s(SMsg::I(IMsg::Research(true)));
    let cs = t.calls();
    for mm in [m::RESEARCH_QUESTIONS, m::RESEARCH_PAPERS, m::RESEARCH_CLAIMS, m::RESEARCH_REPORT] {
        assert!(cs.iter().any(|c| c.1 == mm), "{mm}");
    }
    t.s(SMsg::I(IMsg::AskQ("Does pseudo-labelling help on 891 rows?".into())));
    t.s(SMsg::I(IMsg::Ask));
    let (_, p) = t.only(m::RESEARCH_ASK);
    assert_eq!((p["decision_hook"].as_str(), p["question"].as_str()), (Some("plan"), Some("Does pseudo-labelling help on 891 rows?")));
    t.s(SMsg::I(IMsg::RToggle(true)));
    let (_, p) = t.only(m::RESEARCH_TOGGLE);
    assert_eq!(p["on"], true);
    // Reordering the sidebar is one comp.order.set against the order's revision.
    t.set_vm(|vm| vm.order_rev = "or1".into());
    t.calls();
    let first = t.app.sidebar_slugs()[0].clone();
    let _ = t.app.update(Msg::MoveComp(first, 1));
    let (_, p) = t.only(m::COMP_ORDER_SET);
    assert_eq!(p["expect_rev"], "or1");
    assert_eq!(p["slugs"].as_array().unwrap().len(), 2);
}

/// The recipe hashes of a subscription (how iced identifies a running subscription).
fn recipe_hashes(s: iced::Subscription<Msg>) -> Vec<u64> {
    use iced::advanced::subscription::{into_recipes, Hasher};
    use std::hash::Hasher as _;
    into_recipes(s)
        .iter()
        .map(|r| {
            let mut h = Hasher::default();
            r.hash(&mut h);
            h.finish()
        })
        .collect()
}

/// Motion: `window::frames()` is subscribed only while a pane or chevron animates, never at
/// rest and never with reduce-motion on. The spinner clock runs only while a spinner is drawn.
#[test]
fn frames_subscription_only_while_animating() {
    let mut t = T::new();
    let frames = recipe_hashes(crate::app::frames_sub())[0];
    let spin = recipe_hashes(crate::app::spin_sub())[0];
    let subscribed = |t: &T| recipe_hashes(t.app.subscription()).contains(&frames);
    let _ = t.app.update(Msg::Set("appearance.reduce_motion", "off".into()));
    assert!(t.app.motion_on());
    assert!(!t.app.motion.active());
    assert!(!subscribed(&t), "nothing animates: no frames");
    assert!(!recipe_hashes(t.app.subscription()).contains(&spin), "no spinner drawn: no spin clock");

    // A sidebar group's chevron turns: frames until 150 ms have passed, then none.
    let _ = t.app.update(Msg::ToggleGroup("Competitions".into()));
    assert!(t.app.motion.active());
    assert!(subscribed(&t), "frames while the chevron turns");
    t.app.motion.frame(std::time::Instant::now() + std::time::Duration::from_millis(200));
    assert!(!subscribed(&t), "done: the subscription ends");

    // Reduce-motion: the same changes are instant, with no frames at all.
    let _ = t.app.update(Msg::Set("appearance.reduce_motion", "on".into()));
    assert!(!t.app.motion_on());
    let _ = t.app.update(Msg::ToggleGroup("Competitions".into()));
    let _ = t.app.update(Msg::Act("sidebar.toggle".into()));
    assert!(!t.app.motion.active() && !subscribed(&t));

    // The spinner clock: only while the last view drew a spinner, and motion is allowed.
    t.app.spin_seen.set(true);
    assert!(!recipe_hashes(t.app.subscription()).contains(&spin), "reduce-motion: a static icon");
    let _ = t.app.update(Msg::Set("appearance.reduce_motion", "off".into()));
    t.app.spin_seen.set(true);
    assert!(recipe_hashes(t.app.subscription()).contains(&spin));
    assert!(!subscribed(&t), "the spinner never uses window::frames()");
}

/// The run picker: built from runs.list, a pick sends the backend a `WatchRun` with the
/// selector; a new competition goes back to Live.
#[test]
fn transcript_run_picker() {
    use crate::backend::RunPick;
    let mut t = T::new();
    t.set_vm(|vm| vm.comps = vec![comp("titanic"), comp("quantum")]);
    t.app.go(Route::Comp("titanic".into()), true);
    t.app.set_tab(crate::app::CompTab::Live);
    let mut watch_runs = vec![];
    let mut runs_req = None;
    while let Ok(c) = t.rx.try_recv() {
        match c {
            Cmd::Call { req, method, .. } if method == m::RUNS_LIST => runs_req = Some(req),
            Cmd::WatchRun(p) => watch_runs.push(p),
            _ => {}
        }
    }
    assert!(watch_runs.is_empty());
    let runs = json!({"runs": [
        {"run": "e0004/r0", "role": "experimenter", "exp": "e0004", "bytes": 100, "modified": "2026-11-28T06:30:00Z", "live": false, "started": "2026-11-28T06:00:00Z"},
        {"run": "strategist-20261128-090000", "role": "strategist", "bytes": 100, "modified": "2026-11-28T09:10:00Z", "live": false, "started": "2026-11-28T09:00:00Z"}
    ]});
    t.answer(runs_req.expect("runs.list for the worker strip"), m::RUNS_LIST, Ok(runs));
    let at = crate::fmt::parse_ts("2026-11-28T09:00:00Z").unwrap().with_timezone(&chrono::Local).format("%-d %b %H:%M").to_string();
    t.s(SMsg::C(CMsg::PickRun(format!("Strategist · {at}"))));
    assert_eq!(t.app.sx.comp.pick, RunPick::Run("strategist-20261128-090000".into()));
    t.s(SMsg::C(CMsg::PickRun("e0004 · worker".into())));
    t.s(SMsg::C(CMsg::PickRun("not an option".into())));
    let picks: Vec<RunPick> = std::iter::from_fn(|| t.rx.try_recv().ok()).filter_map(|c| if let Cmd::WatchRun(p) = c { Some(p) } else { None }).collect();
    assert_eq!(picks, [RunPick::Run("strategist-20261128-090000".into()), RunPick::Exp("e0004".into())]);
    t.app.go(Route::Comp("quantum".into()), true);
    assert_eq!(t.app.sx.comp.pick, RunPick::Live);
}

/// A deadline days away needs no minute clock (an idle minute draws no frame); inside the
/// last day it ticks each minute.
#[test]
fn deadline_clock_is_hourly_until_the_last_day() {
    let mut t = T::new();
    let at = |secs: i64| (chrono::Utc::now() + chrono::Duration::seconds(secs)).to_rfc3339();
    t.set_vm(|vm| vm.comps = vec![p::CompSummary { deadline: Some(at(30 * 86400)), ..comp("q") }]);
    assert_eq!(t.app.tick_every(), Some(std::time::Duration::from_secs(3600)));
    t.set_vm(|vm| vm.comps = vec![p::CompSummary { deadline: Some(at(5 * 3600)), ..comp("q") }]);
    assert_eq!(t.app.tick_every(), Some(std::time::Duration::from_secs(60)));
    t.set_vm(|vm| vm.comps = vec![comp("q")]);
    assert_eq!(t.app.tick_every(), None);
}

// ---------- readiness gaps (G15, G27, G40–G45, G51) ----------

fn settings_view_json() -> Value {
    json!({"slug": "titanic", "rev": "c1", "allowed_sources": [],
        "settings": {"target": "top 10%", "daily_submission_cap": 10, "submission_reserve": 1, "auto_lb_probe": false, "public_code_policy": "ideas_only", "workspace_cap_gb": 20.0,
            "roles": {"experimenter": {"model": "sonnet", "effort": "high", "max_turns": 60}, "strategist": {"model": "opus", "effort": "high", "max_turns": 30}, "auditor": {"model": "sonnet", "effort": "medium", "max_turns": 20}}}})
}

fn refused(msg: &str) -> Result<Value, RpcError> {
    Err(RpcError { code: codes::NOT_ALLOWED, message: msg.into(), data: None })
}

impl T {
    /// Answer every call so far the way the read-only mock would: reads from fixtures, writes
    /// refused (meta writes, such as notes, accepted).
    fn mock_answers(&mut self) -> Vec<String> {
        let mut seen = vec![];
        for (req, method, _) in self.calls() {
            let r = match method.as_str() {
                m::COMP_SETTINGS_GET => Ok(settings_view_json()),
                m::COMP_NOTES_GET => Ok(json!({"slug": "titanic", "notes": "first note", "rev": "m1"})),
                m::COMP_NOTES_SET | m::COMP_SEEN => Ok(json!({"slug": "titanic", "meta": {}, "rev": "m2"})),
                x if hk_proto::methods::class_of(x).is_some_and(|c| c != hk_proto::methods::MethodClass::Read) => refused("the mock server is read-only"),
                _ => Ok(json!({})),
            };
            self.answer(req, &method, r);
            seen.push(method);
        }
        seen
    }

    /// Run a script to its end, answering like the mock between polls (60 ms apart).
    fn run_script(&mut self, text: &str) -> (Result<(), String>, Vec<String>) {
        let steps = crate::e2e::parse_script(text).unwrap();
        let mut r = crate::e2e::Runner::new(steps, None, std::env::temp_dir());
        let t0 = std::time::Instant::now();
        let mut seen = vec![];
        for i in 0..400u64 {
            let _ = r.poll(&mut self.app, t0 + std::time::Duration::from_millis(60 * i));
            seen.extend(self.mock_answers());
            if let Some(res) = &r.result {
                return (res.clone(), seen);
            }
        }
        (Err("did not finish".into()), seen)
    }
}

#[test]
fn e2e_script_drives_the_settings_editor_and_sees_writes_refused() {
    let mut t = T::new();
    t.set_vm(|vm| {
        vm.service.mock = true;
        vm.comps = vec![comp("titanic")];
    });
    t.calls();
    let script = r#"
wait connection == connected
select titanic
press settings.open
wait data.CompSettings:titanic == ready
assert pane == records
assert tab == Settings
type settings:auto_lb_probe true
press settings.save
# the app's own confirmation, in numbers
wait confirm ~= "up to 9 probes a day without asking"
confirm
wait errors ~= "read-only"
type notes "remember: no external data"
press notes.save
wait toasts ~= "notes saved"
press pause titanic
wait last_error ~= "Pause titanic"
"#;
    let (res, seen) = t.run_script(script);
    assert_eq!(res, Ok(()), "calls: {seen:?}");
    assert!(seen.contains(&m::COMP_SETTINGS_SET.to_string()));
    assert!(seen.contains(&m::COMP_NOTES_SET.to_string()));
    assert!(seen.contains(&m::COMP_PAUSE.to_string()));
}

#[test]
fn e2e_failed_wait_stops_the_run() {
    let mut t = T::new();
    let (res, _) = t.run_script("nav inbox\nwait route == overview timeout=1\nnav compute\n");
    let e = res.unwrap_err();
    assert!(e.starts_with("line 2:") && e.contains("timed out") && e.contains("it is needs"), "{e}");
    assert_eq!(t.app.route, Route::NeedsYou, "nothing after the failed step ran");
    // An action that cannot run (no such competition) fails too.
    let (res, _) = t.run_script("select nowhere\n");
    assert!(res.unwrap_err().contains("no competition 'nowhere'"));
}

#[test]
fn e2e_state_snapshot() {
    let mut t = T::new();
    t.set_vm(|vm| {
        vm.comps = vec![comp("titanic")];
        vm.gates = vec![p::GateView { slug: "titanic".into(), id: "g001".into(), kind: "submit".into(), status: "open".into(), ..Default::default() }];
    });
    t.app.toast("Pause titanic: the mock server is read-only", crate::app::Tone::Err);
    let st = crate::e2e::state(&t.app);
    assert_eq!(st["connection"], "connected");
    assert_eq!(st["service"]["state"], "running");
    assert_eq!(st["gates_open"], 1);
    assert_eq!(st["gates"][0]["kind"], "submit");
    assert_eq!(st["comps"]["titanic"]["activity"], "active");
    assert_eq!(st["last_error"], "Pause titanic: the mock server is read-only");
    assert_eq!(st["unit"], "hk.service");
    assert!(st["confirm"].is_null());
}

#[test]
fn settings_save_sends_changed_fields_with_the_revision() {
    let mut t = T::new();
    t.set_vm(|vm| vm.comps = vec![comp("titanic")]);
    t.app.go(Route::Comp("titanic".into()), true);
    t.calls();
    let _ = t.app.update(Msg::R(crate::data::RMsg::CsOpen("titanic".into())));
    let (req, _) = t.only(m::COMP_SETTINGS_GET);
    t.answer(req, m::COMP_SETTINGS_GET, Ok(settings_view_json()));
    t.calls();
    let ed = |t: &mut T, k: &str, v: &str| {
        let _ = t.app.update(Msg::R(crate::data::RMsg::CsEdit(k.into(), v.into())));
    };
    ed(&mut t, "daily_submission_cap", "5");
    ed(&mut t, "experimenter.effort", "high");
    let _ = t.app.update(Msg::R(crate::data::RMsg::CsSave));
    let (req, params) = t.only(m::COMP_SETTINGS_SET);
    assert_eq!(params["settings"], json!({"daily_submission_cap": 5}), "unchanged fields are not sent");
    assert_eq!(params["expect_rev"], "c1");
    assert!(params.get("confirm").is_none(), "lowering a cap asks nothing");
    t.answer(req, m::COMP_SETTINGS_SET, Ok(settings_view_json()));
    assert!(t.toast_has("settings saved"));
    assert!(t.app.r.cs_edit.get("titanic").is_none(), "the form starts over from the saved values");
    // A raise the service wants confirmed: the shared confirmation dialog, then confirm: true.
    t.calls();
    ed(&mut t, "strategist.effort", "max");
    let _ = t.app.update(Msg::R(crate::data::RMsg::CsSave));
    let (req, _) = t.only(m::COMP_SETTINGS_SET);
    t.answer(req, m::COMP_SETTINGS_SET, Err(RpcError { code: codes::NEEDS_CONFIRMATION, message: "Raise titanic".into(), data: Some(json!({"summary": "Raise titanic: strategist opus/high/30 → opus/max/30?", "before": {}, "after": {}})) }));
    assert!(t.app.confirm.as_ref().is_some_and(|c| c.summary.contains("strategist")));
    let _ = t.app.update(Msg::Confirm(true));
    let (_, params) = t.only(m::COMP_SETTINGS_SET);
    assert_eq!(params["confirm"], true);
    // Probes on: the app asks first, in numbers, before anything is sent.
    t.calls();
    ed(&mut t, "auto_lb_probe", "true");
    ed(&mut t, "submission_reserve", "3");
    let _ = t.app.update(Msg::R(crate::data::RMsg::CsSave));
    assert!(t.calls().iter().all(|c| c.1 != m::COMP_SETTINGS_SET), "nothing sent before the confirmation");
    let c = t.app.confirm.clone().expect("a confirmation");
    assert!(c.summary.contains("up to 7 probes a day without asking"), "{}", c.summary);
    assert!(c.rows.iter().any(|r| r.0 == "auto_lb_probe" && r.1 == "false" && r.2 == "true"));
    let _ = t.app.update(Msg::Confirm(false));
    assert!(t.calls().is_empty(), "cancel sends nothing");
    // A bad value never leaves the app.
    ed(&mut t, "daily_submission_cap", "0");
    let _ = t.app.update(Msg::R(crate::data::RMsg::CsSave));
    assert!(t.calls().is_empty());
    assert!(t.toast_has("1–100"));
}

/// The model picker: a choice becomes edits of the right scope (with the effort moved to one the
/// model takes), the picker closes, and Settings › Models saves through `roles.set`. Fast mode
/// has no message at all: nothing can send it.
#[test]
fn role_picker_edits_both_scopes() {
    use crate::data::RMsg;
    let mut t = T::new();
    t.set_vm(|vm| vm.comps = vec![comp("titanic")]);
    t.app.go(Route::Comp("titanic".into()), true);
    t.calls();
    let _ = t.app.update(Msg::R(RMsg::CsOpen("titanic".into())));
    let (req, _) = t.only(m::COMP_SETTINGS_GET);
    let mut v = settings_view_json();
    v["settings"]["roles"]["experimenter"]["effort"] = json!("xhigh");
    t.answer(req, m::COMP_SETTINGS_GET, Ok(v));
    t.calls();
    let _ = t.app.update(Msg::R(RMsg::RolePick(Some(("titanic".into(), "experimenter".into())))));
    assert!(t.app.r.role_pick.is_some());
    let _ = t.app.update(Msg::R(RMsg::RoleChoose("titanic".into(), "experimenter".into(), Some("claude-sonnet-4-6".into()), None)));
    assert!(t.app.r.role_pick.is_none(), "a choice closes the picker");
    let e = &t.app.r.cs_edit["titanic"];
    assert_eq!((e["experimenter.model"].as_str(), e["experimenter.effort"].as_str()), ("claude-sonnet-4-6", "high"));
    let _ = t.app.update(Msg::R(RMsg::CsSave));
    let (_, params) = t.only(m::COMP_SETTINGS_SET);
    assert_eq!(params["settings"]["roles"]["experimenter"], json!({"model": "claude-sonnet-4-6", "effort": "high"}));
    // The global defaults (Settings › Models).
    t.calls();
    t.app.go(Route::Settings, true);
    let rows = json!({"roles": [{"role": "strategist", "label": "Strategist", "model": "opus", "effort": "high", "max_turns": 40, "source": {"model": "builtin"}}], "rev": "g1", "fast_locked": "not allowed: zero extra spend"});
    if let Some((req, _)) = t.calls().into_iter().find(|c| c.1 == m::ROLES_GET).map(|c| (c.0, ())) {
        t.answer(req, m::ROLES_GET, Ok(rows.clone()));
    } else {
        let _ = t.app.r_reply(crate::data::Key::Roles, rows.clone());
    }
    let _ = t.app.update(Msg::R(RMsg::RoleChoose(String::new(), "strategist".into(), None, Some("max".into()))));
    assert_eq!(t.app.r.roles_edit["strategist.effort"], "max");
    let _ = t.app.update(Msg::R(RMsg::RolesSave));
    let (_, params) = t.only(m::ROLES_SET);
    assert_eq!(params, json!({"roles": {"strategist": {"effort": "max"}}, "expect_rev": "g1"}));
}

#[test]
fn reconnect_retries_failed_reads_and_a_new_service_rereads_caches() {
    use crate::data::Key;
    let mut t = T::new();
    t.set_vm(|vm| vm.comps = vec![comp("titanic")]);
    t.app.go(Route::Comp("titanic".into()), true);
    let _ = t.app.update(Msg::TogglePane(crate::app::Pane::Records));
    let _ = t.app.update(Msg::R(crate::data::RMsg::Tab(crate::data::Tab::Digest)));
    let cs = t.calls();
    let (req, _, _) = cs.iter().find(|c| c.1 == m::DIGEST_GET).cloned().expect("the digest is read");
    t.answer(req, m::DIGEST_GET, Err(RpcError::local("not connected to the service")));
    assert!(matches!(t.app.r.status(&Key::Digest("titanic".into())), crate::data::Status::Failed(..)));
    // Shown again while still down: not retried (want_once).
    t.app.r_show();
    assert!(t.calls().iter().all(|c| c.1 != m::DIGEST_GET));
    // The connection comes back (same service process): the failed read is tried again.
    t.set_vm(|vm| vm.conn = Conn::Down);
    t.set_vm(|vm| vm.conn = Conn::Connected);
    let cs = t.calls();
    let (req, _, _) = cs.iter().find(|c| c.1 == m::DIGEST_GET).cloned().expect("retried after the reconnect");
    t.answer(req, m::DIGEST_GET, Ok(json!({"slug": "titanic", "markdown": "*digest*"})));
    assert!(matches!(t.app.r.status(&Key::Digest("titanic".into())), crate::data::Status::Ready(_)));
    // Same pid: cached data is not read again.
    t.set_vm(|vm| vm.conn = Conn::Down);
    t.set_vm(|vm| vm.conn = Conn::Connected);
    assert!(t.calls().iter().all(|c| c.1 != m::DIGEST_GET));
    // A new service process (another hello.pid): the caches on screen are read again.
    t.set_vm(|vm| vm.conn = Conn::Down);
    t.set_vm(|vm| {
        vm.conn = Conn::Connected;
        vm.service.pid = Some(99);
    });
    assert!(t.calls().iter().any(|c| c.1 == m::DIGEST_GET), "a new service re-reads what is shown");
    assert!(matches!(t.app.r.status(&Key::Digest("titanic".into())), crate::data::Status::Ready(_)), "the old data stays until then");
}

#[test]
fn service_menu_hold_doctor_rescan_ops_and_drain() {
    let mut t = T::new();
    t.calls();
    let _ = t.app.update(Msg::Hold);
    let (req, _) = t.only(m::SERVICE_HOLD);
    t.answer(req, m::SERVICE_HOLD, Ok(json!({"held": true})));
    assert!(t.app.toasts.last().is_some_and(|x| x.undo.is_some() && x.text.contains("Dispatch held")), "hold lowers autonomy: undo, no confirm");
    let _ = t.app.update(Msg::Rescan);
    t.only(m::COMP_RESCAN);
    // doctor.run is a long op: its result opens in the report dialog.
    let _ = t.app.update(Msg::Doctor);
    let (req, _) = t.only(m::DOCTOR_RUN);
    t.answer(req, m::DOCTOR_RUN, Ok(json!({"op_id": "op-7"})));
    let _ = t.app.update(Msg::Backend(Update::Notices(vec![crate::model::Notice::OpDone { op_id: "op-7".into(), method: m::DOCTOR_RUN.into(), ok: true, text: "done".into(), result: Some(json!({"text": "ok  bwrap\nwarn gh: not logged in", "ok": true, "checks": []})) }])));
    assert_eq!(t.app.report.as_ref().map(|r| r.1.as_str()), Some("ok  bwrap\nwarn gh: not logged in"));
    // A running op from op.list can be cancelled.
    let _ = t.app.update(Msg::OpCancel("op-1".into()));
    let (_, params) = t.only(m::OP_CANCEL);
    assert_eq!(params["op_id"], "op-1");
    // Drain and stop: a panel with progress; a failure keeps the unit running.
    use crate::backend::DrainUpdate;
    let _ = t.app.update(Msg::Backend(Update::Drain(DrainUpdate::Started)));
    assert!(t.app.drain.as_ref().is_some_and(|d| d.error.is_none()));
    assert!(t.app.tick_every().is_some(), "the elapsed time ticks while draining");
    let _ = t.app.update(Msg::Backend(Update::Drain(DrainUpdate::Failed("timed out".into()))));
    assert_eq!(t.app.drain.as_ref().and_then(|d| d.error.clone()).as_deref(), Some("timed out"));
    let _ = t.app.update(Msg::Backend(Update::ServiceDone { action: crate::service::Action::Stop, result: Ok("stopped".into()) }));
    assert!(t.app.drain.is_none(), "stopped anyway: the panel closes");
}

#[test]
fn kickoff_gate_opens_the_form_and_paused_runs_ask_to_force() {
    let mut t = T::new();
    t.set_vm(|vm| {
        let mut c = comp("titanic");
        c.activity = "paused".into();
        vm.comps = vec![c, comp("s5")];
        vm.gates = vec![p::GateView { slug: "s5".into(), id: "g001".into(), kind: "kickoff".into(), status: "open".into(), ..Default::default() }];
    });
    t.calls();
    // Approving a kickoff gate from the inbox goes to the approval form, never gate.approve.
    t.s(SMsg::G(GMsg::Decide("s5".into(), "g001".into(), true)));
    assert!(t.calls().iter().all(|c| c.1 != m::GATE_APPROVE));
    assert_eq!(t.app.route, Route::Kickoff);
    assert_eq!(t.app.sx.kick.sel.as_deref(), Some("s5"));
    // A manual run on a paused competition: a confirmation, then force: true.
    t.app.go(Route::Comp("titanic".into()), true);
    t.calls();
    t.s(SMsg::C(CMsg::Act("reconcile".into(), String::new())));
    assert!(t.calls().iter().all(|c| c.1 != m::ACT_RECONCILE), "asked first");
    assert!(t.app.confirm.as_ref().is_some_and(|c| c.summary.contains("titanic is paused")));
    let _ = t.app.update(Msg::Confirm(true));
    let (_, params) = t.only(m::ACT_RECONCILE);
    assert_eq!(params["force"], true);
    assert_eq!(params["confirm"], true);
}

#[test]
fn stale_build_presence_and_overage() {
    let mut s = crate::model::ServiceVm::default();
    assert!(!s.stale_build());
    s.build = Some("abc123 2026-11-29T00:00:00Z".into());
    s.installed_build = Some("abc123 2026-11-29T00:00:00Z\n".into());
    assert!(!s.stale_build());
    s.installed_build = Some("def456 2026-11-30T00:00:00Z".into());
    assert!(s.stale_build());
    let mut t = T::new();
    t.set_vm(|vm| vm.usage = Some(p::UsageView { overage_stop: Some("2026-11-29T00:00:00Z".into()), rev: "u1".into(), ..Default::default() }));
    t.calls();
    let _ = t.app.update(Msg::ClearOverage);
    assert!(t.calls().is_empty(), "asked first");
    let _ = t.app.update(Msg::Confirm(true));
    let (_, params) = t.only(m::USAGE_SET);
    assert_eq!(params["clear_overage"], true);
    assert_eq!(params["expect_rev"], "u1");
    // Focus changes report presence (the backend repeats it every 60 s while focused).
    let _ = t.app.update(Msg::Focus(false));
    let mut saw = false;
    while let Ok(c) = t.rx.try_recv() {
        saw |= matches!(c, Cmd::Presence(false));
    }
    assert!(saw);
}

#[test]
fn objective_view_from_the_view_menu() {
    use crate::app::Pane;
    use crate::ui::objective_view as ov;
    let mut t = T::new();
    t.set_vm(|vm| vm.comps = vec![p::CompSummary { scorer: "exact_objective".into(), ..comp("gq") }]);
    t.app.go(Route::Comp("gq".into()), true);
    t.calls();
    t.s(SMsg::C(CMsg::ViewMenu(true)));
    t.s(SMsg::C(CMsg::OpenPane(Pane::Objective)));
    // The objective is a Progress mode now, never a side pane.
    assert_eq!(t.app.comp_tab(), Some(crate::app::CompTab::Progress));
    assert_eq!(t.app.sx.comp.progress, crate::app::ProgressMode::Objective);
    assert!(!t.app.sx.comp.view_menu, "the menu closes");
    let cs = t.calls();
    let sreq = cs.iter().find(|c| c.1 == m::OBJECTIVE_STATUS).expect("the status is read").0;
    let breq = cs.iter().find(|c| c.1 == m::OBJECTIVE_BANK).expect("the bank is read").0;
    t.answer(sreq, m::OBJECTIVE_STATUS, Ok(json!({"goal_block": "GOAL BLOCK (exact objective)\n- Overall now: 1.2", "in_flight": [{"exp": "e0009", "task": "a", "stage": "build"}, {"exp": "e0010"}],
        "lib": [{"name": "kmb", "about": "parse .kmb circuits", "exp": "e0003"}], "dead_ends": [{"claim": "phase folding never cuts T-count", "exp": "e0004", "ts": "2026-11-29T00:00:00Z"}]})));
    let row = |task: &str, cost: f64, champion: bool| json!({"task": task, "sha256": "ab", "cost_score": cost, "ratio": 2.0, "salts_passed": 8, "salts_total": 8, "status": "verified", "source": "own e0001", "licence": "own", "champion": champion});
    t.answer(breq, m::OBJECTIVE_BANK, Ok(json!({"rows": [row("b", 5.0, true), row("a", 9.0, false), row("a", 7.0, true)], "overall": 1.2})));
    let (st, bank) = match (t.app.r.got.get(&crate::data::Key::ObjStatus("gq".into())), t.app.r.got.get(&crate::data::Key::ObjBank("gq".into()))) {
        (Some(crate::data::Got::ObjStatus(s)), Some(crate::data::Got::ObjBank(b))) => (s.clone(), b.clone()),
        x => panic!("both reads land: {x:?}"),
    };
    assert_eq!(st.lib[0].name, "kmb");
    assert_eq!(st.dead_ends[0].exp, "e0004");
    assert_eq!(ov::in_flight(&st), vec![("e0009".into(), "a".into(), "build".into()), ("e0010".into(), "—".into(), "—".into())]);
    let ch: Vec<(&str, f64)> = ov::champions(&bank).iter().map(|r| (r.task.as_str(), r.cost_score)).collect();
    assert_eq!(ch, vec![("a", 7.0), ("b", 5.0)]);
    // The pane builds with everything in it.
    let _ = ov::pane(&t.app);
    // A holdout competition has no objective entry (the menu checks the scorer).
    t.set_vm(|vm| vm.comps = vec![comp("titanic")]);
    assert!(t.app.vm.comp("titanic").is_some_and(|c| c.scorer != "exact_objective"));
}

#[test]
fn colab_card_reads_status_and_toggles() {
    use crate::data::{Got, Key, RMsg};
    let mut t = T::new();
    let _ = t.app.update(Msg::Act("settings.compute".into()));
    assert_eq!((t.app.route.clone(), t.app.sui.page), (Route::Settings, "Compute"));
    let (req, _) = t.only(m::COLAB_STATUS);
    t.answer(req, m::COLAB_STATUS, Ok(json!({"enabled": false, "monthly_cap_cu": 180.0, "user_reserve_cu": 20.0, "month_used_cu": 12.5, "max_vms": 3, "max_accel_vms": 1, "rates": {},
        "blocked": "an unnamed VM appeared", "jobs": [{"session": "hk-gq-e7", "slug": "gq", "exp": "e0007", "machine": "T4", "phase": "launched", "reserve_cu": 4.5}], "rev": "r1"})));
    assert!(matches!(t.app.r.got.get(&Key::Colab), Some(Got::Colab(s)) if s.jobs.len() == 1 && s.blocked.is_some()));
    let _ = crate::ui::compute_view::config(&t.app);
    // On: one write with the revision; the shared handling asks to confirm, then it re-reads.
    let _ = t.app.update(Msg::R(RMsg::ColabEnable(true)));
    let (req, params) = t.only(m::COLAB_SET_ENABLED);
    assert_eq!((params["enabled"].clone(), params["expect_rev"].clone()), (json!(true), json!("r1")));
    t.answer(req, m::COLAB_SET_ENABLED, Ok(json!({"enabled": true, "monthly_cap_cu": 180.0, "user_reserve_cu": 20.0, "month_used_cu": 12.5, "max_vms": 3, "max_accel_vms": 1, "rev": "r2"})));
    assert!(t.toast_has("Colab lane on"));
    t.only(m::COLAB_STATUS);
}

#[test]
fn coverage_labels_are_words() {
    use super::kickoff::coverage_label;
    assert_eq!(coverage_label("cv"), "CV");
    assert_eq!(coverage_label("gpu_budget"), "GPU budget");
    assert_eq!(coverage_label("no_gos"), "No-gos");
    assert_eq!(coverage_label("hidden_test"), "Hidden test");
    assert_eq!(coverage_label("public_code"), "Public code");
}

/// Tabs: the first visit lands on Progress, the tab is remembered, only Live streams the
/// transcript, and a side pane whose content is a tab opens the tab instead.
#[test]
fn competition_tabs_and_the_watch() {
    use crate::app::{CompTab, Pane};
    let mut t = T::new();
    t.set_vm(|vm| vm.comps = vec![comp("titanic"), comp("s5")]);
    t.app.go(Route::Comp("titanic".into()), true);
    let watches = |t: &mut T| -> Vec<Option<String>> { std::iter::from_fn(|| t.rx.try_recv().ok()).filter_map(|c| if let Cmd::Watch(w) = c { Some(w) } else { None }).collect() };
    assert_eq!(t.app.comp_tab(), Some(CompTab::Progress));
    assert!(watches(&mut t).iter().all(|w| w.is_none()), "Progress does not stream the transcript");
    t.app.set_tab(CompTab::Live);
    assert_eq!(watches(&mut t), vec![Some("titanic".to_string())]);
    t.app.set_tab(CompTab::More);
    assert_eq!(watches(&mut t), vec![None], "leaving Live stops the stream");
    t.app.go(Route::Comp("s5".into()), true);
    assert_eq!(t.app.comp_tab(), Some(CompTab::Progress), "a first visit lands on Progress");
    t.app.go(Route::Comp("titanic".into()), true);
    assert_eq!(t.app.comp_tab(), Some(CompTab::More), "reopens on the last tab");
    // The ledger and the records are tabs: their old pane toggles open the tab.
    let _ = t.app.update(Msg::TogglePane(Pane::Ledger));
    assert_eq!(t.app.comp_tab(), Some(CompTab::Progress));
    let _ = t.app.update(Msg::TogglePane(Pane::Plan));
    assert_eq!(t.app.comp_tab(), Some(CompTab::Ideas));
    let cs = t.calls();
    assert!(cs.iter().any(|c| c.1 == m::PLAN_GET) && cs.iter().any(|c| c.1 == m::IDEAS_LIST));
    let _ = t.app.update(Msg::Act("records.open".into()));
    assert_eq!(t.app.comp_tab(), Some(CompTab::More));
    assert!(t.app.shown_panes().contains(&Pane::Records));
}

/// The experiment drawer opens over any screen (here the inbox's "Detail ›"), never navigates,
/// reads the experiment, and Esc closes it.
#[test]
fn experiment_drawer_opens_anywhere() {
    let mut t = T::new();
    t.set_vm(|vm| vm.comps = vec![comp("titanic")]);
    t.app.go(Route::NeedsYou, true);
    t.calls();
    t.s(SMsg::C(CMsg::OpenExp("titanic".into(), "e0004".into())));
    assert_eq!(t.app.route, Route::NeedsYou, "the drawer does not navigate");
    assert_eq!(t.app.r.detail, Some(("titanic".into(), "e0004".into())));
    let cs = t.calls();
    assert!(cs.iter().any(|c| c.1 == m::EXP_GET && c.2["exp"] == "e0004"), "the experiment is read");
    let _ = t.app.update(Msg::PaneExpand);
    assert!(t.app.detail_wide);
    t.key("escape", false, false);
    assert!(t.app.r.detail.is_none());
    // "Transcript ›" shows the experiment's run in Live.
    t.s(SMsg::C(CMsg::OpenExp("titanic".into(), "e0004".into())));
    t.s(SMsg::C(CMsg::ShowRun("titanic".into(), "e0004".into())));
    assert_eq!(t.app.comp_tab(), Some(crate::app::CompTab::Live));
    assert_eq!(t.app.sx.comp.pick, crate::backend::RunPick::Exp("e0004".into()));
    assert!(t.app.r.detail.is_none());
}

fn gate_due(slug: &str, id: &str, kind: &str, due: Option<String>) -> p::GateView {
    p::GateView { slug: slug.into(), id: id.into(), kind: kind.into(), status: "open".into(), ts: "2026-11-29T00:00:00Z".into(), summary: "s".into(), data: json!({}), irreversible: kind == "final_pick" || kind == "submit", due, decided_via: None, pending: None, rev: "r".into() }
}

/// Needs you counts alerts as well as gates: the service down, an idle or failing competition,
/// the GPU quota used up, a kickoff waiting.
#[test]
fn needs_you_counts_alerts() {
    use crate::screens::needs;
    let mut t = T::new();
    let old = (chrono::Utc::now() - chrono::Duration::hours(9)).to_rfc3339();
    t.set_vm(|vm| {
        let mut failing = comp("failing");
        failing.errors_24h = 4;
        vm.comps = vec![comp("idle"), failing, p::CompSummary { running: true, ..comp("busy") }];
        vm.activity.insert("idle".into(), crate::model::Activity { text: "step done".into(), ts: old.clone(), live: false });
        vm.activity.insert("busy".into(), crate::model::Activity { text: "smoke".into(), ts: old.clone(), live: true });
        vm.quota = Some(p::Quota { quota: json!({"gpu_used_hours": 30.0, "gpu_quota_hours": 30.0}), sessions: Value::Null });
        vm.gates = vec![gate_due("idle", "g1", "plan_diff", None)];
    });
    let a = needs::alerts(&t.app);
    let texts: Vec<&str> = a.iter().map(|x| x.text.as_str()).collect();
    assert!(texts.iter().any(|x| x.starts_with("idle: idle")), "{texts:?}");
    assert!(texts.iter().any(|x| x.contains("4 errors in 24 h")), "{texts:?}");
    assert!(texts.iter().any(|x| x.contains("GPU quota used up")), "{texts:?}");
    assert!(!texts.iter().any(|x| x.starts_with("busy")), "a running competition is not idle");
    assert_eq!(needs::count(&t.app), 1 + a.len());
    t.set_vm(|vm| vm.service.state = ServiceState::Failed);
    assert!(needs::alerts(&t.app).iter().any(|x| x.text == "The service failed" && x.severe));
}

/// "Review ›" opens Needs you on that decision; the Overview strip ticks per minute for a due
/// time, per second only while a decision waits out its undo window.
#[test]
fn strip_review_and_clock() {
    use std::time::Duration;
    let mut t = T::new();
    let due = (chrono::Utc::now() + chrono::Duration::hours(2)).to_rfc3339();
    t.set_vm(|vm| {
        vm.comps = vec![comp("titanic"), comp("s5")];
        vm.gates = vec![gate_due("s5", "g7", "final_pick", Some((chrono::Utc::now() + chrono::Duration::days(3)).to_rfc3339())), gate_due("titanic", "g2", "plan_diff", Some(due.clone()))];
    });
    t.app.go(Route::Overview, true);
    assert_eq!(crate::screens::tick_every(&t.app), Some(Duration::from_secs(60)), "minutes on the Overview");
    t.s(SMsg::G(GMsg::Review("s5".into(), "g7".into())));
    assert_eq!(t.app.route, Route::NeedsYou);
    let order: Vec<String> = crate::screens::needs::gates(&t.app, None).iter().map(|g| g.id.clone()).collect();
    assert_eq!(t.app.cursor, order.iter().position(|i| i == "g7"));
    // The filter narrows what J/K walk.
    t.s(SMsg::G(GMsg::Filter(Some("titanic".into()))));
    assert_eq!(crate::screens::needs::gates(&t.app, t.app.sx.needs_filter.as_deref()).len(), 1);
    t.app.go(Route::Overview, true);
    t.set_vm(|vm| vm.gates[1].pending = Some(p::PendingUndo { token: "u".into(), until: "x".into(), decision: "approve".into(), deferred: true }));
    assert_eq!(crate::screens::tick_every(&t.app), Some(Duration::from_secs(1)), "an undo window counts seconds");
    // The competition's strip: one line off Live, expanded on click.
    t.app.go(Route::Comp("titanic".into()), true);
    assert!(!t.app.sx.comp.strip_open);
    t.s(SMsg::C(CMsg::Strip));
    assert!(t.app.sx.comp.strip_open);
}

/// The Overview's gap: to the public top 3, or to the target when the top 3 is degenerate.
#[test]
fn overview_gap_falls_back_to_the_target() {
    let mut t = T::new();
    let mut c = comp("titanic");
    c.champion = Some(p::ChampionView { exp: "e4".into(), holdout: 0.84, lb: Some(0.80) });
    c.top3_lb = Some(0.82);
    t.set_vm(|vm| vm.comps = vec![c.clone()]);
    let (g, what) = crate::ui::overview::gap(&t.app, &c).unwrap();
    assert!((g - 0.02).abs() < 1e-9 && what == "to top 3");
    c.top3_lb = Some(1.0);
    assert_eq!(crate::ui::overview::gap(&t.app, &c), None, "degenerate top 3 and no target: no gap");
}

/// The Activity sheet: opened from the meters (or g c), it polls only while open; Esc closes.
#[test]
fn activity_sheet_polls_only_while_open() {
    let mut t = T::new();
    t.set_vm(|vm| vm.comps = vec![comp("titanic")]);
    t.app.go(Route::Overview, true);
    t.calls();
    assert!(t.app.r_subscription().is_none(), "closed: no poll");
    let _ = t.app.update(Msg::Act("nav.compute".into()));
    assert!(t.app.activity_open());
    let cs = t.calls();
    assert!(cs.iter().any(|c| c.1 == m::LIMITS_STATUS) && cs.iter().any(|c| c.1 == m::COMPUTE_OCCUPANCY), "the sheet reads the live status");
    assert!(t.app.r_subscription().is_some(), "open and focused: the 2 s poll");
    let _ = crate::ui::compute_view::activity(&t.app);
    t.key("escape", false, false);
    assert!(!t.app.activity_open() && t.app.r_subscription().is_none());
}

/// Ideas & Plan's list: the filter (Queued by default) is remembered per competition and parsed
/// leniently; every action still dispatches (add, priority, edit, run now, withdraw).
#[test]
fn ideas_list_filters_and_actions() {
    use crate::screens::ideas_model::{self as im, IdeaFilter};
    let mut t = T::new();
    t.set_vm(|vm| vm.comps = vec![comp("titanic"), comp("s5")]);
    t.app.go(Route::Comp("titanic".into()), true);
    let _ = t.app.update(Msg::Act("nav.ideas".into()));
    assert_eq!(t.app.sx.ideas.filter, IdeaFilter::Queued, "Queued by default");
    let cs = t.calls();
    let req = cs.iter().find(|c| c.1 == m::IDEAS_LIST).expect("the ideas are read").0;
    let idea = |id: &str, status: &str, source: &str, pr: u8, text: &str| json!({"id": id, "ts": format!("2026-11-29T00:0{pr}:00Z"), "source": source, "status": status, "rev": format!("r-{id}"), "draft": {"text": text, "priority": pr, "mechanism": "because"}});
    let long = "Fit a depth-2 tree only on third-class females that the WCG rule leaves at live, with family size, port and fare per person as the only features, and keep everything else as it is.";
    t.answer(req, m::IDEAS_LIST, Ok(json!({"ideas": [idea("i1", "queued", "user", 2, long), idea("i2", "queued", "strategist", 1, "Residual GBM on adult males"), idea("i3", "running", "auditor", 2, "Rerun e0004 under a group split"), idea("i4", "done", "research", 3, "Target encoding of the ticket prefix"), idea("i5", "withdrawn", "user", 3, "Pseudo-label the test set")]})));
    let ideas = t.app.sx.store.ideas("titanic").expect("stored").to_vec();
    let ids = |f: IdeaFilter| im::list(&ideas, f, None).iter().map(|x| x.id.clone()).collect::<Vec<_>>();
    assert_eq!(ids(IdeaFilter::Queued), vec!["i2", "i1"], "P1 first");
    assert_eq!(ids(IdeaFilter::Rejected), vec!["i5"]);
    // The full text is in the model the row draws (no clipping anywhere on the way).
    assert_eq!(im::list(&ideas, IdeaFilter::Queued, Some("user"))[0].draft.text, long);
    let _ = crate::screens::ideas::pane(&t.app, "titanic");

    // The filter: switching is remembered for this competition and comes back on return.
    t.s(SMsg::I(IMsg::Filter(IdeaFilter::Running)));
    assert_eq!(t.app.sx.ideas.filter, IdeaFilter::Running);
    assert_eq!(t.app.layout.comps["titanic"].ideas_filter.as_deref(), Some("running"));
    t.app.go(Route::Comp("s5".into()), true);
    assert_eq!(t.app.sx.ideas.filter, IdeaFilter::Queued, "another competition has its own");
    t.app.go(Route::Comp("titanic".into()), true);
    assert_eq!(t.app.sx.ideas.filter, IdeaFilter::Running, "restored");
    // An unknown stored value falls back to Queued.
    t.app.layout.comps.get_mut("titanic").unwrap().ideas_filter = Some("upside-down".into());
    t.app.go(Route::Overview, true);
    t.app.go(Route::Comp("titanic".into()), true);
    assert_eq!(t.app.sx.ideas.filter, IdeaFilter::Queued);
    // Dead ends are the tombstones; the old board names still select.
    assert!(t.app.sx.ideas.apply_name("tombstones") && t.app.sx.ideas.filter == IdeaFilter::DeadEnds);
    assert!(t.app.sx.ideas.apply_name("research") && t.app.sx.ideas.research);
    assert!(!t.app.sx.ideas.apply_name("kanban"));
    t.s(SMsg::I(IMsg::Research(false)));
    t.calls();

    // Priority (your own queued idea): idea.edit with the revision.
    t.s(SMsg::I(IMsg::Priority("i1".into(), 1)));
    let (_, p) = t.only(m::IDEA_EDIT);
    assert_eq!((p["id"].as_str(), p["priority"].as_u64(), p["expect_rev"].as_str()), (Some("i1"), Some(1), Some("r-i1")));
    // Edit the text.
    t.s(SMsg::I(IMsg::Edit(Some(("i1".into(), long.into(), 2)))));
    t.s(SMsg::I(IMsg::EditText("A shorter version of the same idea".into())));
    t.s(SMsg::I(IMsg::EditSave));
    let (_, p) = t.only(m::IDEA_EDIT);
    assert_eq!(p["text"], "A shorter version of the same idea");
    // Withdraw (the veto): idea.withdraw.
    t.s(SMsg::I(IMsg::Withdraw("titanic".into(), "i2".into())));
    let (_, p) = t.only(m::IDEA_WITHDRAW);
    assert_eq!(p["id"], "i2");
    // Run now: the step question, prefilled with this idea; Enter sends act.step.
    t.s(SMsg::I(IMsg::RunNow("Residual GBM on adult males".into())));
    let a = t.app.sx.ask.as_ref().expect("asks first");
    assert_eq!((a.action.as_str(), a.input.as_str()), ("step", "Residual GBM on adult males"));
    t.key("enter", false, false);
    let (_, p) = t.only(m::ACT_STEP);
    assert_eq!(p["slug"], "titanic");
    // Add, from the one bar.
    t.s(SMsg::I(IMsg::NewText("Blend the WCG model with a small GBM".into())));
    t.s(SMsg::I(IMsg::Add));
    t.only(m::IDEA_ADD);
}

fn final_gate(rev: &str) -> p::GateView {
    let mut g = gate_due("titanic", "g9", "final_pick", Some((chrono::Utc::now() + chrono::Duration::days(2)).to_rfc3339()));
    g.rev = rev.into();
    g.data = json!({"picks": ["e1", "e2"], "choices": {"e1": "asis", "e2": "asis"},
        "refits": {"e1": {"status": "done", "asis_vault": 0.81, "refit_vault": 0.83, "recommend": "refit", "why": "refit wins on the vault"},
                   "e2": {"status": "running", "members": {"e2": "running"}}}});
    g
}

/// Final picks with refits: choosing dispatches gate.choose for that pick with the gate's
/// revision; the refit cannot be chosen while it runs; a stale refusal reloads the gates and
/// says so on the card; no strip approves final picks in one click.
#[test]
fn final_pick_refit_choice() {
    use crate::screens::gates_model as gm;
    let mut t = T::new();
    t.set_vm(|vm| {
        vm.comps = vec![comp("titanic")];
        vm.gates = vec![final_gate("r1")];
    });
    t.app.go(Route::NeedsYou, true);
    t.calls();
    let _ = crate::screens::inbox::view(&t.app);
    // Original → Refit for the finished one.
    t.s(SMsg::G(GMsg::Choose("titanic".into(), "g9".into(), "e1".into(), "refit".into())));
    let (req, p) = t.only(m::GATE_CHOOSE);
    assert_eq!((p["exp"].as_str(), p["choice"].as_str(), p["expect_rev"].as_str(), p["id"].as_str()), (Some("e1"), Some("refit"), Some("r1"), Some("g9")));
    // While it is in flight, nothing else is sent for this gate.
    t.s(SMsg::G(GMsg::Choose("titanic".into(), "g9".into(), "e1".into(), "asis".into())));
    assert!(t.calls().is_empty());
    // The gate moved on meanwhile: stale. The gates are read again and the card says why.
    t.answer(req, m::GATE_CHOOSE, Err(RpcError { code: codes::STALE_REV, message: "stale".into(), data: None }));
    let refreshed = std::iter::from_fn(|| t.rx.try_recv().ok()).any(|c| matches!(c, Cmd::Refresh(crate::model::Fetch::Gates)));
    assert!(refreshed, "the gates are read again");
    assert!(t.app.sx.gate_note.as_ref().is_some_and(|(s, id, n)| s == "titanic" && id == "g9" && n.contains("changed since you looked")));
    assert!(t.app.sx.deciding.is_empty());
    // Refit is not offered while the refit runs: no call, a short note.
    let v = gm::gate_vm(&t.app.vm.gates[0]);
    assert!(!v.picks.iter().find(|p| p.exp == "e2").unwrap().can_refit());
    t.s(SMsg::G(GMsg::Choose("titanic".into(), "g9".into(), "e2".into(), "refit".into())));
    assert!(t.calls().iter().all(|c| c.1 != m::GATE_CHOOSE), "a running refit cannot be chosen");
    assert!(t.toast_has("not finished"));
    // Choosing what is already chosen sends nothing.
    t.s(SMsg::G(GMsg::Choose("titanic".into(), "g9".into(), "e2".into(), "asis".into())));
    assert!(t.calls().is_empty());
    // A successful choice clears the note and reloads.
    t.set_vm(|vm| vm.gates = vec![final_gate("r2")]);
    t.s(SMsg::G(GMsg::Choose("titanic".into(), "g9".into(), "e1".into(), "refit".into())));
    let (req, p) = t.only(m::GATE_CHOOSE);
    assert_eq!(p["expect_rev"], "r2");
    t.answer(req, m::GATE_CHOOSE, Ok(json!({})));
    assert!(t.app.sx.gate_note.is_none() && t.toast_has("will be submitted as its refit"));
    // Final picks are never approved from a strip: Review only.
    let _ = crate::screens::strip::overview(&t.app);
    assert!(gm::gate_vm(&t.app.vm.gates[0]).irreversible);
}

#[test]
fn card_undo_uses_its_own_token_and_reopen_is_quiet() {
    let mut t = T::new();
    let mut held = gate("titanic", "g004", "submit", "2026-11-29T01:00:00Z");
    held.pending = Some(p::PendingUndo { token: "tok-g004".into(), until: "2099-01-01T00:00:00Z".into(), decision: "approve".into(), deferred: true });
    let h2 = held.clone();
    t.set_vm(|vm| {
        vm.comps = vec![comp("titanic")];
        vm.gates = vec![h2];
    });
    // A newer, unrelated undo toast must not be the one undone.
    t.app.toast_undo("other", crate::app::Tone::Ok, Some(crate::app::Undo::Gate { token: "tok-other".into() }));
    t.calls();
    let v = gates_model::gate_vm(&held);
    let _ = t.app.update(inbox::undo_msg(&v));
    let (_, p) = t.only(m::GATE_UNDO);
    assert_eq!(p["token"], "tok-g004");
    assert!(t.toast_has("other"), "the other toast stays");
    // The gate reopens: no new-gate toast for it.
    t.app.focused = true;
    let _ = t.app.update(Msg::Backend(Update::Notices(vec![crate::model::Notice::Ping { slug: "titanic".into(), gate: "g004".into(), summary: "LB probe".into() }])));
    assert!(!t.toast_has("titanic: LB probe"));
    // gate.failed: an error toast that says the gate is open again.
    let _ = t.app.update(Msg::Backend(Update::Notices(vec![crate::model::Notice::GateFailed { slug: "titanic".into(), gate: "g004".into(), error: "kaggle: 400".into() }])));
    assert!(t.toast_has("approved, but it failed: kaggle: 400; the gate is open again"));
}

#[test]
fn acknowledgements_never_reject_and_late_picks_never_approve() {
    let mut t = T::new();
    let mut late = gate("titanic", "g009", "final_pick", "2026-11-29T01:00:00Z");
    late.due = Some("2000-01-01T00:00:00Z".into());
    t.set_vm(|vm| {
        vm.comps = vec![comp("titanic")];
        vm.gates = vec![gate("titanic", "g008", "audit_review", "2026-11-29T01:00:00Z"), late];
    });
    t.calls();
    t.s(SMsg::G(GMsg::Decide("titanic".into(), "g008".into(), false)));
    let (_, p) = t.only(m::GATE_APPROVE);
    assert_eq!(p["id"], "g008");
    t.s(SMsg::G(GMsg::Decide("titanic".into(), "g009".into(), true)));
    assert!(t.calls().iter().all(|c| c.1 != m::GATE_APPROVE));
    assert!(t.toast_has("deadline has passed"));
}

#[test]
fn pause_all_undo_resumes_only_what_it_paused() {
    let mut t = T::new();
    t.set_vm(|vm| vm.comps = vec![comp("a"), comp("b")]);
    t.calls();
    let _ = t.app.update(Msg::PauseAll);
    let (req, _) = t.only(m::COMP_PAUSE);
    t.answer(req, m::COMP_PAUSE, Ok(json!({"ok": true, "paused": true, "slugs": ["b"]})));
    let id = t.app.toasts.iter().find(|x| x.undo.is_some()).unwrap().id;
    let _ = t.app.update(Msg::ToastUndo(id));
    let (_, p) = t.only(m::COMP_RESUME);
    assert_eq!(p, json!({"slug": "b"}));
}

#[test]
fn all_clear_only_when_nothing_needs_you() {
    let mut t = T::new();
    t.set_vm(|vm| vm.comps = vec![comp("a")]);
    assert_eq!(needs::count(&t.app), 0);
    assert!(strip::overview(&t.app).is_none());
    t.set_vm(|vm| vm.comps[0].broken = Some("comp.json: bad".into()));
    assert!(needs::count(&t.app) > 0);
    assert!(strip::overview(&t.app).is_some(), "an alert is listed, not All clear");
}
