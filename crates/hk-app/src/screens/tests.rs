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
        vm.gates = vec![gate("titanic", "g002", "submit", "2026-11-29T01:00:00Z"), gate("s5", "g001", "direction_drift", "2026-11-29T02:00:00Z")];
    });
    t.app.go(Route::Inbox, true);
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
    t.app.go(Route::Ideas, true);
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

#[test]
fn transcript_divider_scroll_and_cards() {
    let mut t = T::new();
    t.set_vm(|vm| {
        let mut c = comp("titanic");
        c.since.line = "2 runs · 1 gate waiting".into();
        vm.comps = vec![c];
    });
    t.app.go(Route::Comp("titanic".into()), true);
    t.calls();
    t.app.layout.comps.entry("titanic".into()).or_default().seen_at = Some("2026-11-28T10:00:00Z".into());
    use crate::tmap::TOp;
    let md = |s: &str| TOp::Push(hk_ui::ItemContent::Markdown(s.into()));
    let ops = vec![TOp::Push(hk_ui::ItemContent::Divider("run e0006/r0".into())), TOp::Ts("2026-11-28T09:00:00Z".into()), md("a"), md("a2"), TOp::Ts("2026-11-28T11:00:00Z".into()), md("b"), md("c")];
    let _ = t.app.update(Msg::Backend(Update::Transcript(crate::backend::TUpdate { slug: "titanic".into(), run: "e0006/r0".into(), reset: true, ops })));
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
    // Leaving remembers when you looked.
    t.app.go(Route::Overview, true);
    let at = crate::fmt::parse_ts(t.app.layout.comps["titanic"].seen_at.as_deref().unwrap()).unwrap();
    assert!((chrono::Utc::now() - at).num_seconds().abs() < 5);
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
    // The research tab reads the lane's memory; Ask sends the user's question with its hook.
    t.app.go(Route::Ideas, true);
    t.s(SMsg::I(IMsg::Comp("titanic".into())));
    t.s(SMsg::I(IMsg::Tab(ITab::Research)));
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
