//! API tests on a synthetic temp HK_HOME: no claude, no Kaggle, no Slack calls.

use super::*;
use crate::model::*;
use crate::serve::tests::{comp_ws, idle_runner, test_cfg, FakeClock};
use hk_proto as p;
use serde_json::json;
use std::sync::atomic::AtomicU32;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

struct T {
    _d: tempfile::TempDir,
    home: PathBuf,
    api: Arc<Api>,
}

fn cfg(home: &Path) -> ApiCfg {
    ApiCfg { undo_window: Duration::from_millis(300), kaggle_dir: home.join("kaggle"), ring: 64, queue: 8, tail: false, tail_every: Duration::from_millis(20), signal: Arc::new(|_: &str| Err("no worker scopes in tests".to_string())) }
}

fn setup(slugs: &[&str]) -> T {
    let d = tempfile::tempdir().unwrap();
    let home = d.path().to_path_buf();
    for s in slugs {
        comp_ws(&home, s, true, false);
    }
    let sup = Supervisor::new(test_cfg(&home), idle_runner(Default::default()), Arc::new(|_: &str, _: &str| {}), FakeClock::new());
    let api = Api::new(sup, Mode::Live, cfg(&home));
    T { _d: d, home, api }
}

fn ws(t: &T, slug: &str) -> Ws {
    Ws { slug: slug.into(), root: t.home.join("comps").join(slug) }
}

async fn call(t: &T, m: &str, p: Value) -> R<Value> {
    t.api.dispatch(m, p).await
}

async fn ok(t: &T, m: &str, p: Value) -> Value {
    call(t, m, p.clone()).await.unwrap_or_else(|e| panic!("{m} {p}: {} {}", e.code, e.msg))
}

async fn code(t: &T, m: &str, p: Value) -> i64 {
    match call(t, m, p).await {
        Ok(v) => panic!("{m}: expected an error, got {v}"),
        Err(e) => e.code,
    }
}

fn row(exp: &str, mins_ago: i64, status: &str, holdout: Option<f64>, champion: bool, parent: Option<&str>) -> Value {
    let ts = chrono::Utc::now() - chrono::Duration::minutes(mins_ago);
    json!({"exp": exp, "ts": ts, "idea": format!("idea for {exp}, with a comma"), "parent": parent, "status": status, "holdout": holdout, "pred_hash": null, "runtime_s": 9.5,
        "kernel_ref": "u/k", "failure": if status == "scored" { Value::Null } else { json!("boom") }, "notes": "n", "usage": {"input_tokens": 1, "output_tokens": 100, "cache_read_tokens": 0, "cache_creation_tokens": 0, "cost_usd": 0.05, "turns": 3},
        "debug_rounds": 0, "spot_check": true, "banked": true, "champion": champion, "kit_sha": "abc"})
}

fn seed_ledger(t: &T, slug: &str) {
    let w = ws(t, slug);
    for r in [row("e0001", 300, "scored", Some(0.79), true, None), row("e0002", 200, "lint_failed", None, false, Some("e0001")), row("e0003", 100, "scored", Some(0.83), true, Some("e0001")), row("e0004", 10, "scored", Some(0.81), false, Some("e0003"))] {
        crate::store::append_jsonl(&w.ledger(), &r).unwrap();
    }
    for (e, src) in [("e0001", "import a\nprint(1)\n"), ("e0003", "import a\nprint(2)\nx = 3\n")] {
        std::fs::create_dir_all(w.exp_dir(e)).unwrap();
        std::fs::write(w.exp_dir(e).join("solution.py"), src).unwrap();
    }
    crate::store::append_jsonl(&w.root.join("audits.jsonl"), &json!({"ts": chrono::Utc::now(), "verdict": {"exp": "e0003", "verdict": "suspect", "leakage": "possible", "claims_ok": true, "notes": "x"}})).unwrap();
    let mut st = crate::context::load_state(&w).unwrap();
    st.champion = Some(Champion { exp: "e0003".into(), holdout: 0.83, lb: Some(0.8) });
    st.transfer.push(TransferPoint { exp: "e0003".into(), holdout: 0.83, lb: 0.8, ts: chrono::Utc::now() });
    crate::store::save_json(&w.state_json(), &st).unwrap();
}

// ---------- the method table ----------

#[tokio::test]
async fn every_method_is_routed() {
    let t = setup(&["routed"]);
    // In mock mode nothing can reach outside; every method must at least be known.
    let mock = Api::new(t.api.sup.clone(), Mode::Mock, cfg(&t.home));
    for (m, class) in p::METHODS {
        if *m == p::methods::EVENTS_SUBSCRIBE {
            continue;
        }
        match mock.dispatch(m, json!({"slug": "routed"})).await {
            Ok(_) => {}
            Err(e) => {
                assert_ne!(e.code, p::codes::METHOD_NOT_FOUND, "{m}: {}", e.msg);
                if matches!(class, MethodClass::Dispatch) {
                    assert_eq!(e.code, p::codes::NOT_ALLOWED, "{m} must be refused by the mock: {}", e.msg);
                }
            }
        }
    }
    assert_eq!(code(&t, "nope.nope", json!({})).await, p::codes::METHOD_NOT_FOUND);
    // Aliases still answer.
    assert_eq!(code(&t, "kickoff.state", json!({"slug": "routed"})).await, p::codes::NOT_FOUND);
    // Bad params are INVALID_PARAMS, not a crash.
    assert_eq!(code(&t, "ledger.query", json!({"slug": 5})).await, p::codes::INVALID_PARAMS);
    assert_eq!(code(&t, "comp.get", json!({"slug": "../etc"})).await, p::codes::INVALID_PARAMS);
}

#[tokio::test]
async fn hello_status_and_proto_mismatch() {
    let t = setup(&["hs"]);
    let h: p::Hello = serde_json::from_value(ok(&t, "hello", json!({"proto": p::PROTO, "version": env!("CARGO_PKG_VERSION")})).await).unwrap();
    assert!(h.same_build && !h.held && h.mode == p::ServiceMode::Live);
    assert!(h.capabilities.iter().any(|c| c == "ledger.query"));
    assert_eq!(code(&t, "hello", json!({"proto": 1})).await, p::codes::PROTO_MISMATCH);
    let st: p::ServiceStatus = serde_json::from_value(ok(&t, "status", json!({})).await).unwrap();
    assert_eq!(st.pid, std::process::id());
    assert!(!st.held);
}

// ---------- harness records parse as proto views ----------

#[tokio::test]
async fn harness_records_match_proto_views() {
    let t = setup(&["views"]);
    seed_ledger(&t, "views");
    let w = ws(&t, "views");
    let gid = crate::ops::open_gate(&w, "ping", "test", json!({"x": 1})).unwrap();
    let i = crate::ideas::add(&w, IdeaDraft { text: "target encode the cabin deck letter".into(), ..Default::default() }, IdeaSource::User).unwrap().unwrap();
    crate::directions::add(&w, "never use external data", DirClass::Preference, Value::Null, "test").unwrap();
    crate::ideas::add_tombstone(&w, "deep nets on 891 rows", "overfits", vec!["e0002".into()], "auditor").unwrap();
    let ideas: p::IdeasList = serde_json::from_value(ok(&t, "ideas.list", json!({"slug": "views"})).await).unwrap();
    assert_eq!(ideas.ideas[0].id, i.id);
    assert_eq!(ideas.ideas[0].source, "user");
    assert!(!ideas.ideas[0].rev.is_empty());
    let g: p::GateList = serde_json::from_value(ok(&t, "gate.list", json!({})).await).unwrap();
    assert_eq!(g.gates[0].id, gid);
    assert!(!g.gates[0].irreversible);
    let d: p::DirectionsList = serde_json::from_value(ok(&t, "directions.list", json!({"slug": "views"})).await).unwrap();
    assert_eq!(d.directions[0].class, "preference");
    let tb: p::TombstoneList = serde_json::from_value(ok(&t, "tombstones.list", json!({"slug": "views"})).await).unwrap();
    assert_eq!(tb.tombstones.len(), 1);
    let l: p::LimitsView = serde_json::from_value(ok(&t, "limits.get", json!({})).await).unwrap();
    assert_eq!(l.default.cpus, crate::limits::Limits::default().cpus);
    let u: p::UsageView = serde_json::from_value(ok(&t, "usage.get", json!({})).await).unwrap();
    assert!((u.cfg.seven_day_share - 0.65).abs() < 1e-9);
    let c: p::CompDetail = serde_json::from_value(ok(&t, "comp.get", json!({"slug": "views"})).await).unwrap();
    assert_eq!(c.summary.experiments, 4);
    assert_eq!(c.summary.champion.as_ref().unwrap().exp, "e0003");
    assert_eq!(c.summary.open_gates, 1);
    let _: p::PlanView = serde_json::from_value(ok(&t, "plan.get", json!({"slug": "views"})).await).unwrap();
    let _: p::SettingsView = serde_json::from_value(ok(&t, "comp.settings.get", json!({"slug": "views"})).await).unwrap();
    let _: p::SecretsStatus = serde_json::from_value(ok(&t, "secrets.status", json!({})).await).unwrap();
    let _: p::JobsList = serde_json::from_value(ok(&t, "jobs.list", json!({"slug": "views"})).await).unwrap();
    let _: p::GitStatus = serde_json::from_value(ok(&t, "git.status", json!({"slug": "views"})).await).unwrap();
    let _: p::FactsList = serde_json::from_value(ok(&t, "facts.list", json!({"slug": "views"})).await).unwrap();
    let a: p::AuditsList = serde_json::from_value(ok(&t, "audits.list", json!({"slug": "views", "exp": "e0003"})).await).unwrap();
    assert_eq!(a.audits.len(), 1);
    let dg: p::Digest = serde_json::from_value(ok(&t, "digest.get", json!({"slug": "views"})).await).unwrap();
    assert!(!dg.markdown.is_empty());
    let _: p::TokensReport = serde_json::from_value(ok(&t, "tokens.report", json!({"slug": "views"})).await).unwrap();
    let _: p::Manifest = serde_json::from_value(ok(&t, "slack.manifest", json!({})).await).unwrap();
    let _: p::OpList = serde_json::from_value(ok(&t, "op.list", json!({})).await).unwrap();
}

// ---------- competitions and app metadata ----------

#[tokio::test]
async fn comp_list_meta_and_since_seen() {
    let t = setup(&["mb", "ma"]);
    seed_ledger(&t, "ma");
    let l: p::CompList = serde_json::from_value(ok(&t, "comp.list", json!({})).await).unwrap();
    assert_eq!(l.comps.iter().map(|c| c.slug.as_str()).collect::<Vec<_>>(), ["ma", "mb"]);
    // Pin mb, rename it, order.
    ok(&t, "comp.pin", json!({"slug": "mb", "on": true})).await;
    let r: p::MetaView = serde_json::from_value(ok(&t, "comp.rename", json!({"slug": "mb", "text": "Bee comp"})).await).unwrap();
    assert_eq!(r.meta.display_name.as_deref(), Some("Bee comp"));
    let l: p::CompList = serde_json::from_value(ok(&t, "comp.list", json!({})).await).unwrap();
    assert_eq!(l.comps[0].slug, "mb");
    assert_eq!(l.comps[0].name, "Bee comp");
    // A stale meta rev is refused.
    assert_eq!(code(&t, "comp.notes.set", json!({"slug": "mb", "text": "x", "expect_rev": "nope"})).await, p::codes::STALE_REV);
    ok(&t, "comp.notes.set", json!({"slug": "mb", "text": "remember the cabin", "expect_rev": r.rev})).await;
    assert_eq!(ok(&t, "comp.notes.get", json!({"slug": "mb"})).await["notes"], "remember the cabin");
    // Mute and snooze drive desktop notification suppression.
    ok(&t, "comp.mute", json!({"slug": "mb", "on": true})).await;
    assert!(desktop_suppressed("hk mb: something"));
    ok(&t, "comp.mute", json!({"slug": "mb", "on": false})).await;
    assert!(!desktop_suppressed("hk mb: something"));
    ok(&t, "comp.snooze", json!({"slug": "mb", "for_s": 3600})).await;
    assert!(desktop_suppressed("hk mb: something"));
    ok(&t, "comp.snooze", json!({"slug": "mb"})).await;
    assert!(!desktop_suppressed("hk mb: something"));
    // The metadata persists.
    let again = meta::MetaStore::open(&t.home, true);
    assert_eq!(again.get("mb").notes, "remember the cabin");
    // Last seen, then new rows and a gate: the "since you last looked" line.
    ok(&t, "comp.seen", json!({"slug": "ma"})).await;
    std::thread::sleep(Duration::from_millis(5));
    let w = ws(&t, "ma");
    crate::store::append_jsonl(&w.ledger(), &row("e0005", 0, "scored", Some(0.8341), false, None)).unwrap();
    crate::ops::open_gate(&w, "ping", "x", json!({})).unwrap();
    let c: p::CompDetail = serde_json::from_value(ok(&t, "comp.get", json!({"slug": "ma"})).await).unwrap();
    assert_eq!(c.summary.since.runs, 1);
    assert!((c.summary.since.cv_delta.unwrap() - 0.0041).abs() < 1e-9, "{:?}", c.summary.since);
    assert_eq!(c.summary.since.line, "1 run · +0.0041 CV · 1 gate waiting");
    // Archive: read-only, paused, hidden from the list.
    ok(&t, "comp.archive", json!({"slug": "ma", "on": true})).await;
    assert!(crate::context::load_state(&w).unwrap().paused);
    assert_eq!(code(&t, "idea.add", json!({"slug": "ma", "text": "something long enough"})).await, p::codes::NOT_ALLOWED);
    assert_eq!(code(&t, "comp.resume", json!({"slug": "ma"})).await, p::codes::NOT_ALLOWED);
    let l: p::CompList = serde_json::from_value(ok(&t, "comp.list", json!({})).await).unwrap();
    assert!(l.comps.iter().all(|c| c.slug != "ma"));
    let l: p::CompList = serde_json::from_value(ok(&t, "comp.list", json!({"include_archived": true})).await).unwrap();
    assert!(l.comps.iter().any(|c| c.slug == "ma" && c.meta.archived));
}

// ---------- gates: undo window, attribution ----------

#[tokio::test]
async fn reversible_gate_applies_now_and_undo_reopens() {
    let t = setup(&["gr"]);
    let w = ws(&t, "gr");
    let gid = crate::ops::open_gate(&w, "ping", "test", json!({})).unwrap();
    let g: p::GateList = serde_json::from_value(ok(&t, "gate.list", json!({"slug": "gr"})).await).unwrap();
    // Stale rev.
    assert_eq!(code(&t, "gate.approve", json!({"slug": "gr", "id": gid, "expect_rev": "x"})).await, p::codes::STALE_REV);
    let d: p::GateDecided = serde_json::from_value(ok(&t, "gate.approve", json!({"slug": "gr", "id": gid, "expect_rev": g.gates[0].rev})).await).unwrap();
    assert!(!d.deferred);
    assert_eq!(d.gate.status, "approved");
    assert_eq!(d.gate.decided_via.as_deref(), Some("via app"));
    assert_eq!(crate::ops::gates(&w).unwrap()[&gid].status, GateStatus::Approved);
    // Deciding again fails.
    assert_eq!(code(&t, "gate.reject", json!({"slug": "gr", "id": gid})).await, p::codes::FAILED);
    let u: p::Undone = serde_json::from_value(ok(&t, "gate.undo", json!({"token": d.undo_token.unwrap()})).await).unwrap();
    assert_eq!(u.how, "reopened");
    assert_eq!(crate::ops::gates(&w).unwrap()[&gid].status, GateStatus::Open);
    // Reject, then the window passes: undo is refused.
    let d: p::GateDecided = serde_json::from_value(ok(&t, "gate.reject", json!({"slug": "gr", "id": gid})).await).unwrap();
    tokio::time::sleep(Duration::from_millis(350)).await;
    assert_eq!(code(&t, "gate.undo", json!({"token": d.undo_token.unwrap()})).await, p::codes::NOT_FOUND);
    assert_eq!(crate::ops::gates(&w).unwrap()[&gid].status, GateStatus::Rejected);
}

#[tokio::test]
async fn irreversible_gate_waits_out_the_undo_window() {
    let t = setup(&["gi"]);
    let w = ws(&t, "gi");
    let mut c = crate::ops::load_comp(&w).unwrap();
    c.approved = false;
    crate::store::save_json(&w.comp_json(), &c).unwrap();
    let gid = crate::ops::open_gate(&w, "mission", "Approve the contract", json!({})).unwrap();
    // Approve, then undo inside the window: nothing happened.
    let d: p::GateDecided = serde_json::from_value(ok(&t, "gate.approve", json!({"slug": "gi", "id": gid})).await).unwrap();
    assert!(d.deferred && d.gate.irreversible);
    assert_eq!(d.gate.pending.as_ref().unwrap().decision, "approve");
    assert_eq!(crate::ops::gates(&w).unwrap()[&gid].status, GateStatus::Open);
    assert_eq!(code(&t, "gate.approve", json!({"slug": "gi", "id": gid})).await, p::codes::BUSY);
    let u: p::Undone = serde_json::from_value(ok(&t, "gate.undo", json!({"token": d.undo_token.unwrap()})).await).unwrap();
    assert_eq!(u.how, "cancelled");
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(crate::ops::gates(&w).unwrap()[&gid].status, GateStatus::Open);
    assert!(!crate::ops::load_comp(&w).unwrap().approved);
    // Approve and let the window pass: applied, attributed.
    ok(&t, "gate.approve", json!({"slug": "gi", "id": gid})).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(crate::ops::gates(&w).unwrap()[&gid].status, GateStatus::Approved);
    assert!(crate::ops::load_comp(&w).unwrap().approved);
    let g: p::GateList = serde_json::from_value(ok(&t, "gate.list", json!({"slug": "gi", "all": true})).await).unwrap();
    assert_eq!(g.gates[0].decided_via.as_deref(), Some("via app"));
}

#[tokio::test]
async fn plan_apply_and_undo_restores_the_plan() {
    let t = setup(&["pl"]);
    let w = ws(&t, "pl");
    let old = Plan { bet: "gbdt baseline".into(), champion_family: "gbdt".into(), kill_criterion: "k".into(), review_at: None };
    crate::store::save_json(&w.plan_json(), &old).unwrap();
    let diff = PlanDiff { proposed: Plan { bet: "wcg rules".into(), ..old.clone() }, rationale: "r".into(), expected_gain: "+0.01".into(), evidence: vec!["e1".into()] };
    let gid = crate::ops::open_gate(&w, "plan_diff", "Plan change", json!({"diff": diff, "due": chrono::Utc::now() + chrono::Duration::hours(6)})).unwrap();
    let pv: p::PlanView = serde_json::from_value(ok(&t, "plan.get", json!({"slug": "pl"})).await).unwrap();
    assert_eq!(pv.pending[0].gate, gid);
    assert_eq!(pv.pending[0].proposed.bet, "wcg rules");
    assert!(pv.pending[0].due.is_some());
    let d: p::GateDecided = serde_json::from_value(ok(&t, "plan.apply", json!({"slug": "pl"})).await).unwrap();
    assert_eq!(crate::store::load_json::<Plan>(&w.plan_json()).unwrap().bet, "wcg rules");
    ok(&t, "gate.undo", json!({"token": d.undo_token.unwrap()})).await;
    assert_eq!(crate::store::load_json::<Plan>(&w.plan_json()).unwrap().bet, "gbdt baseline");
    assert_eq!(crate::ops::gates(&w).unwrap()[&gid].status, GateStatus::Open);
    ok(&t, "plan.veto", json!({"slug": "pl"})).await;
    assert_eq!(crate::ops::gates(&w).unwrap()[&gid].status, GateStatus::Rejected);
    assert_eq!(code(&t, "plan.veto", json!({"slug": "pl"})).await, p::codes::NOT_FOUND);
}

// ---------- roles: model, effort, turns (docs/app-visual.md §4) ----------

#[tokio::test]
async fn roles_are_checked_against_the_catalogue() {
    use hk_proto::models::RolesView;
    let t = setup(&["ro"]);
    let s: p::SettingsView = serde_json::from_value(ok(&t, "comp.settings.get", json!({"slug": "ro"})).await).unwrap();
    // Every per-competition role is shown, resolved, with where each value comes from.
    for r in ["experimenter", "experimenter_escalation", "strategist", "strategist_fresh", "auditor", "adapter_author", "researcher", "researcher_light", "digester"] {
        assert!(s.settings.roles.contains_key(r), "{r} missing");
        assert!(s.role_rows.iter().any(|x| x.role == r), "{r} row missing");
    }
    assert!(!s.settings.roles.contains_key("interviewer"), "global-only roles are not per competition");
    let set = |roles: Value| json!({"slug": "ro", "settings": {"roles": roles}, "confirm": true});
    let bad = |e: (i64, String)| e;
    let err = |v: Value| {
        let t = &t;
        async move {
            let e = call(t, "comp.settings.set", v).await.unwrap_err();
            bad((e.code, e.msg))
        }
    };
    // Unknown models (no substring matches), unsupported efforts, out-of-range turns, fast mode.
    assert!(err(set(json!({"experimenter": {"model": "opus-ish"}}))).await.1.contains("unknown model"));
    assert!(err(set(json!({"experimenter": {"model": "claude-opus-4-6", "effort": "xhigh"}}))).await.1.contains("doesn't take effort xhigh"));
    assert!(err(set(json!({"auditor": {"max_turns": 0}}))).await.1.contains("1–10000"));
    assert!(err(set(json!({"auditor": {"max_turns": 10_001}}))).await.1.contains("1–10000"), "refused, not clamped");
    assert!(err(set(json!({"digester": {"max_turns": 9}}))).await.1.contains("fixed"));
    assert!(err(set(json!({"strategist": {"fast": true}}))).await.1.contains("zero extra spend"));
    assert!(err(set(json!({"interviewer": {"model": "haiku"}}))).await.1.contains("global"));
    // A good change is stored as an override and shown as such.
    let v: p::SettingsView = serde_json::from_value(ok(&t, "comp.settings.set", set(json!({"auditor": {"model": "claude-haiku-4-5", "effort": "low"}}))).await).unwrap();
    let a = v.role_rows.iter().find(|x| x.role == "auditor").unwrap();
    assert_eq!((a.model.as_str(), a.source["model"].as_str()), ("claude-haiku-4-5", "comp"));
    assert!(v.role_rows.iter().all(|x| !x.fast), "fast mode is locked");
    // Raising a tier asks; the tier comes from the catalogue, exactly.
    assert_eq!(code(&t, "comp.settings.set", json!({"slug": "ro", "settings": {"roles": {"auditor": {"model": "claude-fable-5-2"}}}})).await, p::codes::NEEDS_CONFIRMATION);
    // inherit drops the override.
    let v: RolesView = serde_json::from_value(ok(&t, "roles.set", json!({"slug": "ro", "roles": {"auditor": {"inherit": true}}, "confirm": true})).await).unwrap();
    assert_eq!(v.roles.iter().find(|x| x.role == "auditor").unwrap().source["model"], "builtin");
    // Global defaults: every role, global-only ones included, kept in the service's home.
    let g: RolesView = serde_json::from_value(ok(&t, "roles.get", json!({})).await).unwrap();
    assert!(g.roles.iter().any(|x| x.role == "interviewer" && x.global_only));
    assert_eq!(g.fast_locked, hk_proto::models::FAST_LOCKED);
    assert_eq!(code(&t, "roles.set", json!({"roles": {"interviewer": {"model": "claude-fable-5-2"}}, "expect_rev": g.rev})).await, p::codes::NEEDS_CONFIRMATION);
    ok(&t, "roles.set", json!({"roles": {"strategist": {"model": "sonnet"}}, "expect_rev": g.rev})).await;
    assert!(t.home.join("roles.json").exists());
    // A competition without its own strategist override follows the global default.
    let s: p::SettingsView = serde_json::from_value(ok(&t, "comp.settings.get", json!({"slug": "ro"})).await).unwrap();
    let st = s.role_rows.iter().find(|x| x.role == "strategist").unwrap();
    let fresh = s.role_rows.iter().find(|x| x.role == "strategist_fresh").unwrap();
    if !crate::ops::load_comp(&ws(&t, "ro")).unwrap().roles.0.contains_key("strategist") {
        assert_eq!((st.model.as_str(), st.source["model"].as_str()), ("sonnet", "global"));
        assert_eq!(fresh.source["model"], "inherited:strategist:global");
    }
    assert_eq!(code(&t, "roles.set", json!({"roles": {"strategist": {"model": "sonnet"}}, "expect_rev": "stale"})).await, p::codes::STALE_REV);
}

/// exp.tree: canonical families, parents, waypoints from pivot events and debug rounds, polish
/// and running outcomes, the champion's ancestry; cached on its files.
#[tokio::test]
async fn exp_tree_families_waypoints_and_cache() {
    let t = setup(&["tr"]);
    seed_ledger(&t, "tr");
    let w = ws(&t, "tr");
    let mut r5 = row("e0005", 5, "worker_failed", None, false, Some("e0003"));
    r5["failure"] = json!("refuted: target encoding leaks");
    r5["debug_rounds"] = json!(2);
    crate::store::append_jsonl(&w.ledger(), &r5).unwrap();
    let mut r6 = row("e0006", 4, "scored", Some(0.80), false, None);
    r6["idea"] = json!("polish:e0003:1");
    crate::store::append_jsonl(&w.ledger(), &r6).unwrap();
    crate::store::append_jsonl(&w.events(), &json!({"ts": chrono::Utc::now(), "kind": "worker_refuted", "data": {"exp": "e0005", "claim": "TE on Name leaks", "tombstone": "t1"}})).unwrap();
    crate::store::append_jsonl(&w.events(), &json!({"ts": chrono::Utc::now(), "kind": "worker_blocked", "data": {"exp": "e0005", "evidence": "no GPU quota"}})).unwrap();
    let tr: p::ExpTree = serde_json::from_value(ok(&t, "exp.tree", json!({"slug": "tr"})).await).unwrap();
    assert_eq!(tr.nodes.iter().map(|n| n.exp.as_str()).collect::<Vec<_>>(), ["e0001", "e0002", "e0003", "e0004", "e0005", "e0006"], "oldest first");
    let n5 = tr.nodes.iter().find(|n| n.exp == "e0005").unwrap();
    assert_eq!(n5.outcome, "refuted");
    assert_eq!(n5.waypoints.iter().map(|w| w.kind.as_str()).collect::<Vec<_>>(), ["refuted", "blocked", "debug", "debug"]);
    assert_eq!(n5.waypoints[0].text, "TE on Name leaks");
    assert_eq!(tr.nodes.iter().find(|n| n.exp == "e0006").unwrap().outcome, "polish");
    assert_eq!(tr.nodes.iter().find(|n| n.exp == "e0006").unwrap().family, "polish");
    assert_eq!(tr.champion_path, ["e0001", "e0003"], "e0003's ancestry, root first");
    assert!(tr.families.iter().any(|f| f.key == "polish"));
    let fam = &tr.nodes[0].family;
    assert!(!fam.is_empty() && tr.families[0].key == *fam, "families in order of first experiment");
    // Cached until a file changes.
    let b = crate::api::tree::builds(&w);
    ok(&t, "exp.tree", json!({"slug": "tr"})).await;
    assert_eq!(crate::api::tree::builds(&w), b);
    crate::store::append_jsonl(&w.ledger(), &row("e0007", 1, "lint_failed", None, false, Some("e0006"))).unwrap();
    let tr: p::ExpTree = serde_json::from_value(ok(&t, "exp.tree", json!({"slug": "tr"})).await).unwrap();
    assert_eq!(crate::api::tree::builds(&w), b + 1);
    assert_eq!(tr.nodes.last().unwrap().outcome, "failed");
}

/// The score views read the events log once per change of its files, and the Overview's glance
/// rows come from a cache keyed on every file they read.
#[tokio::test]
async fn series_frontier_and_cached_glance() {
    let t = setup(&["gl"]);
    seed_ledger(&t, "gl");
    let w = ws(&t, "gl");
    let ev = |kind: &str, mins: i64, data: Value| json!({"ts": chrono::Utc::now() - chrono::Duration::minutes(mins), "kind": kind, "data": data});
    for e in [ev("frontier", 250, json!({"top": [0.9, 0.88, 0.85]})), ev("frontier", 50, json!({"top": [0.91, 0.89, 0.87]})), ev("frontier", 40, json!({"top": [0.91, 0.89, 0.87]}))] {
        crate::store::append_jsonl(&w.events(), &e).unwrap();
    }
    let mut c = crate::ops::load_comp(&w).unwrap();
    c.target_score = Some(0.86);
    crate::store::save_json(&w.comp_json(), &c).unwrap();
    let s: p::Series = serde_json::from_value(ok(&t, "ledger.series", json!({"slug": "gl"})).await).unwrap();
    assert_eq!(s.frontier.iter().map(|x| x.value).collect::<Vec<_>>(), [0.85, 0.87], "one point per change");
    assert_eq!(s.target, Some(0.86));
    let scans = crate::api::glance::events_digest(&w).scans;
    ok(&t, "ledger.series", json!({"slug": "gl", "range": "24h"})).await;
    assert_eq!(crate::api::glance::events_digest(&w).scans, scans, "no rescan while the events files are unchanged");
    // A 24 h window starts with the value in force.
    let s: p::Series = serde_json::from_value(ok(&t, "ledger.series", json!({"slug": "gl", "range": "24h"})).await).unwrap();
    assert_eq!(s.frontier.first().map(|x| x.value), Some(0.85));
    // overview.glance: outcomes of the last experiments, best-so-far, champion, frontier.
    let g: p::OverviewGlance = serde_json::from_value(ok(&t, "overview.glance", json!({})).await).unwrap();
    let row = g.comps.iter().find(|r| r.slug == "gl").unwrap();
    assert_eq!(row.last.iter().map(|x| x.outcome.as_str()).collect::<Vec<_>>(), ["promoted", "failed", "promoted", "no_gain"]);
    assert_eq!(row.best.iter().map(|x| x.exp.as_str()).collect::<Vec<_>>(), ["e0001", "e0003"]);
    assert_eq!((row.frontier, row.target, row.experiments), (Some(0.87), Some(0.86), 4));
    assert_eq!(row.champion.as_ref().unwrap().exp, "e0003");
    let builds = crate::api::glance::glance_builds(&w);
    ok(&t, "overview.glance", json!({})).await;
    assert_eq!(crate::api::glance::glance_builds(&w), builds, "cached while nothing changed");
    crate::store::append_jsonl(&w.ledger(), &row_for_glance("e0005")).unwrap();
    let g: p::OverviewGlance = serde_json::from_value(ok(&t, "overview.glance", json!({})).await).unwrap();
    assert_eq!(crate::api::glance::glance_builds(&w), builds + 1, "rebuilt once after the ledger grew");
    assert_eq!(g.comps.iter().find(|r| r.slug == "gl").unwrap().last.last().unwrap().outcome, "refuted");
    let scans = crate::api::glance::events_digest(&w).scans;
    crate::store::append_jsonl(&w.events(), &ev("frontier", 1, json!({"top": [0.95, 0.93, 0.9]}))).unwrap();
    assert_eq!(crate::api::glance::events_digest(&w).scans, scans + 1, "an events append rescans once");
}

fn row_for_glance(exp: &str) -> Value {
    let mut r = row(exp, 1, "worker_failed", None, false, None);
    r["failure"] = json!("refuted: target encoding leaks");
    r
}

/// exp.get carries the experiment's checks: where it stopped, in order, by band.
#[tokio::test]
async fn exp_get_carries_its_checks() {
    let t = setup(&["ck"]);
    seed_ledger(&t, "ck");
    let d: p::ExpDetail = serde_json::from_value(ok(&t, "exp.get", json!({"slug": "ck", "exp": "e0002"})).await).unwrap();
    let first = d.checks.iter().find(|c| c.state == "fail").unwrap();
    assert_eq!((first.stage.as_str(), first.detail.as_str()), ("lint", "boom"));
    assert!(d.checks.iter().skip_while(|c| c.stage != "lint").skip(1).all(|c| c.state == "skip"));
    // e0003: audited "suspect" → stops at the audit.
    let d: p::ExpDetail = serde_json::from_value(ok(&t, "exp.get", json!({"slug": "ck", "exp": "e0003"})).await).unwrap();
    assert!(d.checks.iter().any(|c| c.stage == "audit" && c.state == "fail"), "{:?}", d.checks.iter().map(|c| (&c.stage, &c.state)).collect::<Vec<_>>());
    assert_eq!(d.checks.first().unwrap().band, "local");
}

// ---------- configuration guard rails (docs/app-visual.md "Configuration guard rails") ----------

/// An exact-objective + code competition, with a score salt that must never reach the app.
fn contract_comp(t: &T, slug: &str) {
    let w = ws(t, slug);
    let mut c = crate::ops::load_comp(&w).unwrap();
    c.objective = Some(crate::model::ObjectiveCfg { evaluator: "qc".into(), evaluator_sha: "abcdef0123456789abcdef".into(), tasks: vec!["a".into(), "b".into()], score_salt: "SALT-NEVER-SHOWN-7f3a".into(), verify_lanes: 2, build_lanes: 2, max_candidates: 3, audit_salts: 8, min_rel_gain: 1e-9, audit_shards: 2, smoke_gate: 1.02, build_budget_s: 11 * 3600, desktop_artifact_cap_mb: 50, ..Default::default() });
    c.code = Some(crate::package::CodeCfg::default());
    crate::store::save_json(&w.comp_json(), &c).unwrap();
}

#[tokio::test]
async fn contract_settings_have_guard_rails() {
    let t = setup(&["gr"]);
    contract_comp(&t, "gr");
    // The view is built field by field: the score salt never reaches the app (snapshot of the
    // whole reply, every method that shows comp settings).
    for (m, params) in [("comp.settings.get", json!({"slug": "gr"})), ("roles.get", json!({"slug": "gr"})), ("comp.get", json!({"slug": "gr"}))] {
        let s = ok(&t, m, params).await.to_string();
        assert!(!s.contains("SALT-NEVER-SHOWN") && !s.contains("score_salt"), "{m} leaks the score salt: {s}");
    }
    let s: p::SettingsView = serde_json::from_value(ok(&t, "comp.settings.get", json!({"slug": "gr"})).await).unwrap();
    let o = s.settings.objective.clone().unwrap();
    assert_eq!((o.audit_salts, o.evaluator_sha.as_deref(), o.tasks.len()), (Some(8), Some("abcdef012345"), 2));
    assert_eq!(s.settings.code.as_ref().unwrap().internet, Some(false));
    let set = |settings: Value| json!({"slug": "gr", "settings": settings, "confirm": true});
    let msg = |v: Value| {
        let t = &t;
        async move { call(t, "comp.settings.set", v).await.unwrap_err().msg }
    };
    // Ranges, refused (never clamped).
    for (bad, want) in [
        (json!({"lanes": 0}), "lanes"),
        (json!({"lanes": 5}), "lanes"),
        (json!({"smoke_rows": 50}), "smoke_rows"),
        (json!({"objective": {"audit_salts": 7}}), "8–32"),
        (json!({"objective": {"audit_salts": 40}}), "8–32"),
        (json!({"objective": {"audit_shards": 9}}), "audit_shards"),
        (json!({"objective": {"min_rel_gain": 0.0}}), "more than 0"),
        (json!({"objective": {"min_rel_gain": -1e-6}}), "more than 0"),
        (json!({"objective": {"smoke_gate": 2.0}}), "1.0–1.5"),
        (json!({"objective": {"build_budget_s": 60}}), "600–43200"),
        (json!({"objective": {"verify_lanes": 4, "build_lanes": 4}}), "fit the"),
        (json!({"objective": {"targets": {"zz": 1.0}}}), "not a task"),
        (json!({"objective": {"targets": {"a": -2.0}}}), "positive"),
        (json!({"objective": {"evaluator": "other"}}), "pinned"),
        (json!({"code": {"internet": true}}), "not editable"),
        (json!({"code": {"hidden_rows": 0}}), "hidden_rows"),
        (json!({"code": {"package_reserve_h": 20.0}}), "0–9"),
        (json!({"target_score": 0.9}), "display-only"),
    ] {
        let m = msg(set(bad.clone())).await;
        assert!(m.contains(want), "{bad}: {m}");
    }
    // Loosening acceptance asks like a raise; tightening is one call.
    let e =call(&t, "comp.settings.set", json!({"slug": "gr", "settings": {"objective": {"min_rel_gain": 1e-12}}})).await.unwrap_err();
    assert_eq!(e.code, p::codes::NEEDS_CONFIRMATION);
    assert!(e.msg.contains("loosens acceptance"), "{}", e.msg);
    assert_eq!(code(&t, "comp.settings.set", json!({"slug": "gr", "settings": {"objective": {"smoke_gate": 1.2}}})).await, p::codes::NEEDS_CONFIRMATION);
    ok(&t, "comp.settings.set", json!({"slug": "gr", "settings": {"objective": {"min_rel_gain": 1e-6, "smoke_gate": 1.01}}})).await;
    // More salts spend Kaggle time (asks); fewer loosen the audit (asks too).
    assert_eq!(code(&t, "comp.settings.set", json!({"slug": "gr", "settings": {"objective": {"audit_salts": 16}}})).await, p::codes::NEEDS_CONFIRMATION);
    ok(&t, "comp.settings.set", set(json!({"objective": {"audit_salts": 16, "audit_shards": 4}}))).await;
    assert_eq!(code(&t, "comp.settings.set", json!({"slug": "gr", "settings": {"objective": {"audit_salts": 8}}})).await, p::codes::NEEDS_CONFIRMATION);
    // Lanes: raising asks; lowering doesn't.
    ok(&t, "comp.settings.set", json!({"slug": "gr", "settings": {"lanes": 1}})).await;
    assert_eq!(code(&t, "comp.settings.set", json!({"slug": "gr", "settings": {"lanes": 3}})).await, p::codes::NEEDS_CONFIRMATION);
    // Settings of a plain competition refuse objective and code fields.
    let t2 = setup(&["plain"]);
    let m = call(&t2, "comp.settings.set", json!({"slug": "plain", "settings": {"objective": {"smoke_gate": 1.1}}, "confirm": true})).await.unwrap_err().msg;
    assert!(m.contains("not an exact-objective"), "{m}");
}

/// compute.occupancy: four resources; the same revision passed back answers "unchanged" with
/// nothing else, and a new slot file changes it.
#[tokio::test]
async fn occupancy_since_rev() {
    let t = setup(&["oc"]);
    let o: p::Occupancy = serde_json::from_value(ok(&t, "compute.occupancy", json!({})).await).unwrap();
    assert_eq!(o.resources.iter().map(|r| r.kind.as_str()).collect::<Vec<_>>(), ["claude", "kaggle_cpu", "kaggle_gpu", "colab"]);
    assert!(!o.unchanged);
    let again: p::Occupancy = serde_json::from_value(ok(&t, "compute.occupancy", json!({"since_rev": o.rev})).await).unwrap();
    assert!(again.unchanged && again.resources.is_empty(), "an unchanged view is just its revision");
    std::fs::create_dir_all(t.home.join("locks")).unwrap();
    std::fs::write(t.home.join("locks").join("claude-slot-2.lock"), format!("{} {} oc 1764500000", std::process::id(), crate::paths::my_start())).unwrap();
    let changed: p::Occupancy = serde_json::from_value(ok(&t, "compute.occupancy", json!({"since_rev": o.rev})).await).unwrap();
    assert!(!changed.unchanged);
    assert_eq!(changed.resources[0].holds[0].slug, "oc");
}

#[tokio::test]
async fn concurrency_floors_and_confirmation() {
    let t = setup(&[]);
    let v: p::ConcurrencyView = serde_json::from_value(ok(&t, "concurrency.get", json!({})).await).unwrap();
    assert_eq!((v.claude_slots, v.kaggle_cpu_sessions, v.kaggle_gpu_sessions), (3, 5, 2));
    assert_eq!(v.ranges, [(2, 4), (2, 5), (1, 2)]);
    for (bad, want) in [(json!({"claude_slots": 1}), "2–4"), (json!({"kaggle_cpu_sessions": 1}), "2–5"), (json!({"kaggle_cpu_sessions": 6}), "2–5"), (json!({"kaggle_gpu_sessions": 0}), "1–2")] {
        let mut p = bad.clone();
        p["confirm"] = json!(true);
        let m = call(&t, "concurrency.set", p).await.unwrap_err().msg;
        assert!(m.contains(want), "{bad}: {m}");
    }
    let v: p::ConcurrencyView = serde_json::from_value(ok(&t, "concurrency.set", json!({"claude_slots": 2, "kaggle_cpu_sessions": 3})).await).unwrap();
    assert_eq!((v.claude_slots, v.kaggle_cpu_sessions), (2, 3), "lowering is one call");
    assert_eq!(code(&t, "concurrency.set", json!({"claude_slots": 4})).await, p::codes::NEEDS_CONFIRMATION);
    // Lanes must leave a CPU session for harness jobs (3 sessions: at most 2 lanes).
    let t2 = setup(&["ln"]);
    ok(&t2, "concurrency.set", json!({"kaggle_cpu_sessions": 3})).await;
    assert!(call(&t2, "comp.settings.set", json!({"slug": "ln", "settings": {"lanes": 3}, "confirm": true})).await.unwrap_err().msg.contains("lanes"));
    ok(&t2, "comp.settings.set", json!({"slug": "ln", "settings": {"lanes": 2}})).await;
}

// ---------- expect_rev and confirmation tiers ----------

#[tokio::test]
async fn expect_rev_conflict() {
    let t = setup(&["rv"]);
    let s: p::SettingsView = serde_json::from_value(ok(&t, "comp.settings.get", json!({"slug": "rv"})).await).unwrap();
    // Someone else (the CLI, a loop) changes comp.json.
    let w = ws(&t, "rv");
    let mut c = crate::ops::load_comp(&w).unwrap();
    c.target = "top 10%".into();
    crate::store::save_json(&w.comp_json(), &c).unwrap();
    let e = call(&t, "comp.settings.set", json!({"slug": "rv", "settings": {"target": "gold"}, "expect_rev": s.rev})).await.unwrap_err();
    assert_eq!(e.code, p::codes::STALE_REV);
    let cur: p::StaleRev = serde_json::from_value(e.data.unwrap()).unwrap();
    assert_eq!(crate::ops::load_comp(&w).unwrap().target, "top 10%");
    let v: p::SettingsView = serde_json::from_value(ok(&t, "comp.settings.set", json!({"slug": "rv", "settings": {"target": "gold"}, "expect_rev": cur.current_rev})).await).unwrap();
    assert_eq!(v.settings.target.as_deref(), Some("gold"));
    assert_ne!(v.rev, cur.current_rev);
}

#[tokio::test]
async fn confirmation_tiers() {
    let t = setup(&["cf"]);
    // Usage share: raising asks, lowering does not.
    let e = call(&t, "usage.set", json!({"seven_day_share": 0.9})).await.unwrap_err();
    assert_eq!(e.code, p::codes::NEEDS_CONFIRMATION);
    let c: p::Confirmation = serde_json::from_value(e.data.unwrap()).unwrap();
    assert_eq!(c.before["seven_day_share"], 0.65);
    assert_eq!(c.after["seven_day_share"], 0.9);
    assert!(!usage_written(&t));
    ok(&t, "usage.set", json!({"seven_day_share": 0.5})).await;
    ok(&t, "usage.set", json!({"seven_day_share": 0.9, "confirm": true})).await;
    // Limits: lowering is one call, raising needs confirm.
    let lim: p::LimitsView = serde_json::from_value(ok(&t, "limits.get", json!({})).await).unwrap();
    ok(&t, "limits.set", json!({"limits": {"cpus": 1.0}})).await;
    assert_eq!(code(&t, "limits.set", json!({"limits": {"cpus": 2.0}})).await, p::codes::NEEDS_CONFIRMATION);
    ok(&t, "limits.set", json!({"limits": {"cpus": 2.0}, "confirm": true})).await;
    // A raising override and a raising window ask too.
    assert_eq!(code(&t, "limits.override", json!({"limits": {"memory_gb": lim.default.memory_gb + 1.0}, "for_s": 600})).await, p::codes::NEEDS_CONFIRMATION);
    ok(&t, "limits.override", json!({"limits": {"memory_gb": 1.0}, "for_s": 600})).await;
    let l: p::LimitsView = serde_json::from_value(ok(&t, "limits.get", json!({})).await).unwrap();
    assert_eq!(l.override_.as_ref().unwrap().set_via, "app");
    assert_eq!(l.active.memory_gb, 1.0);
    // Clearing a lowering override raises the limits again.
    assert_eq!(code(&t, "limits.override", json!({"clear": true})).await, p::codes::NEEDS_CONFIRMATION);
    ok(&t, "limits.override", json!({"clear": true, "confirm": true})).await;
    assert_eq!(code(&t, "limits.window.upsert", json!({"name": "night", "start": "22:00", "end": "07:00", "limits": {"tasks": 4096}})).await, p::codes::NEEDS_CONFIRMATION);
    ok(&t, "limits.window.upsert", json!({"name": "night", "start": "22:00", "end": "07:00", "days": ["mon-fri"], "limits": {"cpus": 1.0}})).await;
    // Inside the window (22:00-07:00 on a weekday) removing it raises the limits in force and
    // asks to confirm; outside it doesn't. Confirming works at any hour.
    ok(&t, "limits.window.rm", json!({"name": "night", "confirm": true})).await;
    assert_eq!(code(&t, "limits.window.rm", json!({"name": "night", "confirm": true})).await, p::codes::NOT_FOUND);
    // Autonomy: automatic LB probes off is one call, back on asks.
    ok(&t, "comp.settings.set", json!({"slug": "cf", "settings": {"auto_lb_probe": false}})).await;
    let e = call(&t, "comp.settings.set", json!({"slug": "cf", "settings": {"auto_lb_probe": true, "daily_submission_cap": 9}})).await.unwrap_err();
    assert_eq!(e.code, p::codes::NEEDS_CONFIRMATION);
    assert!(e.msg.contains("automatic LB probes") && e.msg.contains("cap 5 → 9"), "{}", e.msg);
    ok(&t, "comp.settings.set", json!({"slug": "cf", "settings": {"auto_lb_probe": true}, "confirm": true})).await;
    assert_eq!(code(&t, "comp.settings.set", json!({"slug": "cf", "settings": {"roles": {"experimenter": {"model": "opus"}}}})).await, p::codes::NEEDS_CONFIRMATION);
    // Pause all is one call; resume all asks.
    ok(&t, "comp.pause", json!({"all": true})).await;
    assert_eq!(code(&t, "comp.resume", json!({"all": true})).await, p::codes::NEEDS_CONFIRMATION);
    ok(&t, "comp.resume", json!({"slug": "cf"})).await;
    // Retiring an enforced direction asks.
    let w = ws(&t, "cf");
    let d = crate::directions::add(&w, "never ensemble public notebooks", DirClass::Avoid, json!({"terms": ["public notebooks"]}), "test").unwrap();
    assert_eq!(code(&t, "directions.retire", json!({"slug": "cf", "id": d.id})).await, p::codes::NEEDS_CONFIRMATION);
    ok(&t, "directions.retire", json!({"slug": "cf", "id": d.id, "confirm": true})).await;
    // Actions that spend ask first.
    assert_eq!(code(&t, "act.step", json!({"slug": "cf", "idea": "baseline"})).await, p::codes::NEEDS_CONFIRMATION);
    assert_eq!(code(&t, "act.strategist", json!({"slug": "cf"})).await, p::codes::NEEDS_CONFIRMATION);
    // Allowing a new external source asks.
    assert_eq!(code(&t, "comp.allow", json!({"slug": "cf", "ref": "u/ds", "kind": "dataset", "licence": "CC0"})).await, p::codes::NEEDS_CONFIRMATION);
    ok(&t, "comp.allow", json!({"slug": "cf", "ref": "u/ds", "kind": "dataset", "licence": "CC0", "confirm": true})).await;
    ok(&t, "comp.allow", json!({"slug": "cf", "ref": "u/ds", "kind": "dataset", "licence": "", "remove": true})).await;
}

fn usage_written(t: &T) -> bool {
    t.home.join("usage.json").exists()
}

// ---------- hold ----------

#[tokio::test]
async fn hold_refuses_dispatch_and_release_confirms() {
    let d = tempfile::tempdir().unwrap();
    comp_ws(d.path(), "hd", true, false);
    let started = Arc::new(AtomicU32::new(0));
    let sup = Supervisor::new(test_cfg(d.path()), idle_runner(started.clone()), Arc::new(|_: &str, _: &str| {}), FakeClock::new());
    sup.set_hold(true);
    let api = Api::new(sup.clone(), Mode::Live, cfg(d.path()));
    let run = tokio::spawn({
        let s = sup.clone();
        let (_tx, rx) = tokio::sync::watch::channel(false);
        async move {
            let _keep = _tx;
            s.run(rx).await
        }
    });
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(started.load(std::sync::atomic::Ordering::SeqCst), 0, "a held service starts no loops");
    let h: p::Hello = serde_json::from_value(api.dispatch("hello", json!({"proto": p::PROTO})).await.unwrap()).unwrap();
    assert!(h.held);
    // Reads work, dispatch is refused, writes work.
    api.dispatch("comp.list", json!({})).await.unwrap();
    assert_eq!(api.dispatch("act.step", json!({"slug": "hd", "idea": "x", "confirm": true})).await.unwrap_err().code, p::codes::NOT_ALLOWED);
    assert_eq!(api.dispatch("doctor.run", json!({})).await.unwrap_err().code, p::codes::NOT_ALLOWED);
    api.dispatch("comp.pin", json!({"slug": "hd", "on": true})).await.unwrap();
    // Release asks first (loops would start), then starts them.
    assert_eq!(api.dispatch("service.release", json!({})).await.unwrap_err().code, p::codes::NEEDS_CONFIRMATION);
    api.dispatch("service.release", json!({"confirm": true})).await.unwrap();
    for _ in 0..100 {
        if started.load(std::sync::atomic::Ordering::SeqCst) > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(started.load(std::sync::atomic::Ordering::SeqCst), 1);
    api.dispatch("service.hold", json!({})).await.unwrap();
    assert!(sup.held());
    run.abort();
}

// ---------- secrets ----------

#[tokio::test]
async fn secrets_are_never_echoed() {
    let t = setup(&["sc"]);
    let bot = "xoxb-1111-2222-SECRETBOTTOKENxyz9";
    let app = "xapp-1-A0-3333-SECRETAPPTOKENabc7";
    let key = "kagglekeySECRET0123456789abcd";
    let s2 = "s2keySECRETS2abcdefghijklmnop0123";
    let mut all = String::new();
    for (name, v) in [("slack_bot", bot.to_string()), ("slack_app", app.to_string()), ("kaggle_json", json!({"username": "someone", "key": key}).to_string()), ("semantic_scholar", s2.to_string())] {
        let r = ok(&t, "secrets.set", json!({"name": name, "value": v})).await;
        all.push_str(&r.to_string());
    }
    // Invalid values: the error never contains them.
    for (name, v) in [("slack_bot", "nope-SECRETBAD1"), ("slack_app", "xoxb-SECRETBAD2xxxxxxx"), ("kaggle_json", "{\"username\": \"x\", \"key\": 12, \"SECRETBAD3\": 1}"), ("kaggle_json", "SECRETBAD4 not json"), ("semantic_scholar", "SECRETBAD5 has spaces")] {
        let e = call(&t, "secrets.set", json!({"name": name, "value": v})).await.unwrap_err();
        assert_eq!(e.code, p::codes::INVALID_PARAMS);
        all.push_str(&e.msg);
        all.push_str(&e.data.map(|d| d.to_string()).unwrap_or_default());
    }
    let st = ok(&t, "secrets.status", json!({})).await;
    all.push_str(&st.to_string());
    ok(&t, "slack.config.set", json!({"channel": "C0123ABCD", "user": "U0123ABCD", "quiet": "22:00-07:00"})).await;
    all.push_str(&ok(&t, "secrets.status", json!({})).await.to_string());
    all.push_str(&ok(&t, "status", json!({})).await.to_string());
    for s in [bot, app, key, s2, "SECRETBAD", "SECRETBOT", "SECRETAPP", "SECRETS2"] {
        assert!(!all.contains(s), "{s} leaked: {all}");
    }
    let st: p::SecretsStatus = serde_json::from_value(ok(&t, "secrets.status", json!({})).await).unwrap();
    assert!(st.slack_bot.set && st.slack_app.set && st.kaggle.set && st.semantic_scholar.set);
    assert_eq!(st.slack_bot.last4.as_deref(), Some("…xyz9"));
    assert_eq!(st.kaggle.detail.as_deref(), Some("someone"));
    assert_eq!(st.slack_bot.fingerprint.as_ref().unwrap().len(), 8);
    assert!(st.slack.configured && st.slack.socket_ready == false);
    // Stored by the service, private.
    use std::os::unix::fs::PermissionsExt;
    for f in [t.home.join("slack.json"), t.home.join("kaggle/kaggle.json"), t.home.join("secrets/semantic_scholar.key")] {
        assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o600, "{}", f.display());
    }
    assert_eq!(crate::notify::load_cfg_in(&t.home).unwrap().token, bot);
    // Clearing the app token.
    ok(&t, "secrets.set", json!({"name": "slack_app", "value": ""})).await;
    assert!(crate::notify::load_cfg_in(&t.home).unwrap().app_token.is_none());
}

// ---------- events ----------

#[tokio::test]
async fn bus_replay_overflow_and_too_old() {
    let bus = bus::Bus::new(4, 3);
    for i in 0..3 {
        bus.publish("gate", "k", Some("s"), json!({"i": i}));
    }
    // since_seq replay with a topic filter.
    let s = bus.subscribe(&p::SubscribeParams { topics: vec!["gate".into()], slugs: vec![], since_seq: Some(1) });
    assert_eq!(s.replay.iter().map(|e| e.seq).collect::<Vec<_>>(), [2, 3]);
    assert!(!s.too_old);
    // Slug filter: other competitions are dropped, slug-less events pass.
    let mut f = bus.subscribe(&p::SubscribeParams { topics: vec![], slugs: vec!["mine".into()], since_seq: None });
    bus.publish("comp", "x", Some("other"), json!({}));
    bus.publish("service", "y", None, json!({}));
    assert_eq!(f.rx.try_recv().unwrap().kind, "y");
    // Overflow: a subscriber that does not read is dropped and flagged.
    let mut slow = bus.subscribe(&p::SubscribeParams::default());
    for _ in 0..5 {
        bus.publish("gate", "k", None, json!({}));
    }
    let mut n = 0;
    while slow.rx.recv().await.is_some() {
        n += 1;
    }
    assert_eq!(n, 3);
    assert!(slow.overflow.load(std::sync::atomic::Ordering::SeqCst));
    // The ring keeps 4: since_seq 1 is now too old.
    assert!(bus.subscribe(&p::SubscribeParams { since_seq: Some(1), ..Default::default() }).too_old);
    assert!(!bus.subscribe(&p::SubscribeParams { since_seq: Some(bus.seq() - 1), ..Default::default() }).too_old);
    drop(s);
}

async fn read_json(lines: &mut tokio::io::Lines<BufReader<tokio::net::unix::OwnedReadHalf>>) -> Value {
    serde_json::from_str(&tokio::time::timeout(Duration::from_secs(3), lines.next_line()).await.expect("timeout").unwrap().expect("eof")).unwrap()
}

#[tokio::test]
async fn subscribe_over_the_socket_with_overflow_and_resync() {
    let t = setup(&["ev"]);
    t.api.start();
    let path = t.home.join("rt/ctl.sock");
    let h = crate::ctl::serve_api(&path, t.api.clone(), Arc::new(|_| Some("0::/user.slice/x.scope\n".into()))).await.unwrap();
    // A gate opened in the workspace reaches a gate subscriber (via the ops hook).
    let st = tokio::net::UnixStream::connect(&path).await.unwrap();
    let (r, mut w) = st.into_split();
    w.write_all(format!("{}\n", json!({"jsonrpc": "2.0", "id": 1, "method": "events.subscribe", "params": {"topics": ["gate"], "slugs": ["ev"]}})).as_bytes()).await.unwrap();
    let mut lines = BufReader::new(r).lines();
    let first = read_json(&mut lines).await;
    let sub: p::Subscribed = serde_json::from_value(first["result"].clone()).unwrap();
    assert!(sub.subscribed);
    assert_eq!(sub.queue, 8);
    let gid = crate::ops::open_gate(&ws(&t, "ev"), "ping", "hello", json!({})).unwrap();
    let ev: p::Notification = serde_json::from_value(read_json(&mut lines).await).unwrap();
    assert_eq!(ev.params.topic, "gate");
    assert_eq!(ev.params.kind, "gate.opened");
    assert_eq!(ev.params.data["id"], gid);
    let seen = ev.params.seq;
    drop(lines);
    drop(w);
    // Reconnect with since_seq: what was missed is replayed in order.
    for i in 0..3 {
        t.api.publish("gate", "test", Some("ev"), json!({"i": i}));
    }
    let st = tokio::net::UnixStream::connect(&path).await.unwrap();
    let (r, mut w) = st.into_split();
    w.write_all(format!("{}\n", json!({"id": 2, "method": "events.subscribe", "params": {"topics": ["gate"], "slugs": ["ev"], "since_seq": seen}})).as_bytes()).await.unwrap();
    let mut lines = BufReader::new(r).lines();
    let sub: p::Subscribed = serde_json::from_value(read_json(&mut lines).await["result"].clone()).unwrap();
    assert_eq!(sub.replayed, 3);
    for i in 0..3 {
        let e: p::Notification = serde_json::from_value(read_json(&mut lines).await).unwrap();
        assert_eq!(e.params.data["i"], i);
        assert!(e.params.seq > seen);
    }
    // A client that stops reading: its queue (8) overflows, the stream ends with resync_required.
    // Hold the read side unread while far more than the socket buffer is published.
    let big = "x".repeat(64 * 1024);
    for _ in 0..200 {
        t.api.publish("gate", "flood", None, json!({"pad": big}));
    }
    let mut last_kind = String::new();
    let mut n = 0;
    loop {
        match tokio::time::timeout(Duration::from_secs(5), lines.next_line()).await.unwrap().unwrap() {
            Some(l) => {
                let v: Value = serde_json::from_str(&l).unwrap();
                last_kind = v["params"]["kind"].as_str().unwrap_or("").to_string();
                n += 1;
            }
            None => break,
        }
    }
    assert_eq!(last_kind, "resync_required", "after {n} lines");
    assert!(n < 200);
    // since_seq older than the ring (64): resync_required at once.
    let st = tokio::net::UnixStream::connect(&path).await.unwrap();
    let (r, mut w) = st.into_split();
    w.write_all(format!("{}\n", json!({"id": 3, "method": "events.subscribe", "params": {"since_seq": 1}})).as_bytes()).await.unwrap();
    let mut lines = BufReader::new(r).lines();
    let _ = read_json(&mut lines).await;
    let e: p::Notification = serde_json::from_value(read_json(&mut lines).await).unwrap();
    assert_eq!(e.params.kind, "resync_required");
    assert_eq!(e.params.topic, "stream");
    h.abort();
    t.api.stop();
}

#[tokio::test]
async fn worker_cgroup_is_refused_by_the_app_socket() {
    let t = setup(&["au"]);
    let path = t.home.join("rt/ctl.sock");
    let h = crate::ctl::serve_api(&path, t.api.clone(), Arc::new(|_| Some("0::/user.slice/app.slice/hk-experimenter-0123.scope\n".into()))).await.unwrap();
    for m in ["status", "secrets.status", "events.subscribe", "gate.approve"] {
        let e = crate::ctl::call_at(&path, m, json!({})).await.unwrap_err();
        assert!(format!("{e:#}").contains("refused"), "{m}: {e:#}");
    }
    h.abort();
    let h = crate::ctl::serve_api(&path, t.api.clone(), Arc::new(|_| Some("0::/user.slice/app.slice/app-hk.scope\n".into()))).await.unwrap();
    crate::ctl::call_at(&path, "status", json!({})).await.unwrap();
    h.abort();
}

// ---------- transcripts ----------

fn tline(v: Value) -> String {
    v.to_string() + "\n"
}

#[tokio::test]
async fn transcript_line_returns_the_full_call_and_result() {
    let t = setup(&["tl"]);
    let w = ws(&t, "tl");
    let dir = w.runs_dir().join("strategist-20261206-090000");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("transcript.jsonl");
    let script: String = (1..=80).map(|i| format!("print({i})\n")).collect();
    let out: String = (1..=500).map(|i| format!("{i}\n")).collect();
    let l1 = tline(json!({"type": "assistant", "message": {"id": "m1", "role": "assistant", "content": [{"type": "tool_use", "id": "tu1", "name": "mcp__hk__hk_script", "input": {"code": script}}], "usage": {"input_tokens": 5}}}));
    let l2 = tline(json!({"type": "user", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "tu1", "content": out}]}}));
    std::fs::write(&path, format!("{l1}{l2}")).unwrap();
    let pg: p::TranscriptPage = serde_json::from_value(ok(&t, "transcript.read", json!({"slug": "tl", "run": "strategist-20261206-090000"})).await).unwrap();
    let p::ItemBody::ToolCall { input, input_more: true, name, .. } = &pg.items[0].body else { panic!("{:?}", pg.items[0]) };
    assert_eq!((name.as_str(), input.lines().count()), ("hk_script", 30));
    let st = pg.stats.expect("a read carries the run's stats");
    assert_eq!((st.tool_calls, st.input_tokens, st.role.as_str()), (1, 5, "strategist"));
    let full: p::TranscriptLine = serde_json::from_value(ok(&t, "transcript.line", json!({"slug": "tl", "run": "strategist-20261206-090000", "offset": 0, "tool_use_id": "tu1"})).await).unwrap();
    assert_eq!((full.text.lines().count(), full.truncated), (80, false));
    let res: p::TranscriptLine = serde_json::from_value(ok(&t, "transcript.line", json!({"slug": "tl", "run": "strategist-20261206-090000", "offset": l1.len(), "tool_use_id": "tu1"})).await).unwrap();
    assert_eq!(res.text.lines().count(), 500);
    // Not a line start, or another id: refused.
    assert!(call(&t, "transcript.line", json!({"slug": "tl", "run": "strategist-20261206-090000", "offset": 3, "tool_use_id": "tu1"})).await.is_err());
    assert!(call(&t, "transcript.line", json!({"slug": "tl", "run": "strategist-20261206-090000", "offset": 0, "tool_use_id": "zz"})).await.is_err());
}

#[tokio::test]
async fn transcript_read_offsets_and_live_tail() {
    let t = setup(&["tr"]);
    let w = ws(&t, "tr");
    let dir = w.runs_dir().join("e0001").join("r0");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("transcript.jsonl");
    let l1 = tline(json!({"type": "system", "subtype": "init", "model": "claude-sonnet", "tools": ["Bash", "Read"]}));
    let l2 = tline(json!({"type": "assistant", "timestamp": "2026-11-28T05:47:00Z", "message": {"role": "assistant", "content": [{"type": "text", "text": "Let me look."}, {"type": "tool_use", "id": "tu1", "name": "Bash", "input": {"command": "python3 x.py\necho done"}}]}}));
    let l3 = tline(json!({"type": "user", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "tu1", "content": "line1\nline2\nline3\nline4\nline5", "is_error": false}]}}));
    let noise = tline(json!({"type": "system", "subtype": "thinking_tokens", "estimated_tokens": 5}));
    std::fs::write(&path, format!("{l1}{l2}{noise}{l3}")).unwrap();
    let pg: p::TranscriptPage = serde_json::from_value(ok(&t, "transcript.read", json!({"slug": "tr", "run": "e0001/r0"})).await).unwrap();
    assert_eq!(pg.items.len(), 4);
    assert!(pg.eof);
    assert!(matches!(&pg.items[0].body, p::ItemBody::Init { tools: 2, .. }));
    assert!(matches!(&pg.items[1].body, p::ItemBody::Text { text, .. } if text == "Let me look."));
    match &pg.items[2].body {
        p::ItemBody::ToolCall { name, summary, tool_use_id, input, input_more } => {
            assert_eq!(name, "Bash");
            assert_eq!(tool_use_id, "tu1");
            assert!(summary.contains("python3 x.py ⏎ echo done"), "{summary}");
            assert_eq!((input.as_str(), *input_more), ("python3 x.py\necho done", false));
        }
        b => panic!("{b:?}"),
    }
    match &pg.items[3].body {
        p::ItemBody::ToolResult { summary, bytes, text, more, .. } => {
            assert_eq!(summary, "line1\nline2\nline3\nline4");
            assert_eq!(*bytes, 29);
            assert_eq!((text.as_str(), *more), ("line1\nline2\nline3\nline4\nline5", false));
        }
        b => panic!("{b:?}"),
    }
    assert_eq!(pg.items[1].offset, l1.len() as u64);
    assert_eq!(pg.items[2].id, format!("{}:1", l1.len()));
    assert_eq!(pg.next_offset, (l1.len() + l2.len() + noise.len() + l3.len()) as u64);
    // Paging forward with a limit, then resuming from next_offset.
    let a: p::TranscriptPage = serde_json::from_value(ok(&t, "transcript.read", json!({"slug": "tr", "run": "e0001/r0", "limit": 1})).await).unwrap();
    assert_eq!(a.items.len(), 1);
    assert_eq!(a.next_offset, l1.len() as u64);
    let b: p::TranscriptPage = serde_json::from_value(ok(&t, "transcript.read", json!({"slug": "tr", "run": "e0001/r0", "offset": a.next_offset, "limit": 1})).await).unwrap();
    // A line's items are never split: both blocks of l2 come together.
    assert_eq!(b.items.len(), 2);
    // Backward: the last item before the end, then older.
    let back: p::TranscriptPage = serde_json::from_value(ok(&t, "transcript.read", json!({"slug": "tr", "run": "e0001/r0", "before": pg.next_offset, "limit": 1})).await).unwrap();
    assert!(matches!(back.items[0].body, p::ItemBody::ToolResult { .. }));
    let older: p::TranscriptPage = serde_json::from_value(ok(&t, "transcript.read", json!({"slug": "tr", "run": "e0001/r0", "before": back.prev_offset.unwrap(), "limit": 10})).await).unwrap();
    assert_eq!(older.items.len(), 3);
    // A half-written line is not returned until it is complete.
    let l4 = tline(json!({"type": "result", "subtype": "success", "is_error": false, "num_turns": 3, "total_cost_usd": 0.08, "duration_ms": 1000, "result": "done"}));
    let (h1, h2) = l4.split_at(20);
    std::fs::OpenOptions::new().append(true).open(&path).unwrap().write_all_sync(h1.as_bytes());
    let c: p::TranscriptPage = serde_json::from_value(ok(&t, "transcript.read", json!({"slug": "tr", "run": "e0001/r0", "offset": pg.next_offset})).await).unwrap();
    assert!(c.items.is_empty());
    assert_eq!(c.next_offset, pg.next_offset);
    // Runs list.
    let runs: p::RunsList = serde_json::from_value(ok(&t, "runs.list", json!({"slug": "tr"})).await).unwrap();
    assert_eq!(runs.runs[0].run, "e0001/r0");
    assert_eq!(runs.runs[0].role, "experimenter");
    assert!(runs.runs[0].live);
    // Path traversal is refused.
    assert_eq!(code(&t, "transcript.read", json!({"slug": "tr", "run": "../../x"})).await, p::codes::INVALID_PARAMS);
    // The live tail: a subscriber gets the completed line with its next_offset.
    let mut sub = t.api.bus.subscribe(&p::SubscribeParams { topics: vec!["transcript".into(), "log".into()], slugs: vec!["tr".into()], ..Default::default() });
    let mut tail = transcript::TestTail::new(&t.api);
    std::fs::OpenOptions::new().append(true).open(&path).unwrap().write_all_sync(h2.as_bytes());
    crate::ops::event(&w, "step_done", json!({"exp": "e0001"})).unwrap();
    tail.tick(&t.api);
    let mut got_t = None;
    let mut got_l = None;
    while let Ok(e) = sub.rx.try_recv() {
        match e.topic.as_str() {
            "transcript" => got_t = Some(e),
            "log" => got_l = Some(e),
            _ => {}
        }
    }
    let e = got_t.expect("transcript.item");
    let te: p::TranscriptEvent = serde_json::from_value(e.data).unwrap();
    assert_eq!(te.run, "e0001/r0");
    assert!(matches!(te.items[0].body, p::ItemBody::Result { turns: Some(3), .. }));
    assert_eq!(te.next_offset, std::fs::metadata(&path).unwrap().len());
    assert_eq!(te.items[0].offset, pg.next_offset);
    assert_eq!(got_l.expect("log event").kind, "step_done");
    // A run that appears later is tailed from its start.
    let d2 = w.runs_dir().join("strategist-20261129-000000");
    std::fs::create_dir_all(&d2).unwrap();
    std::fs::write(d2.join("transcript.jsonl"), &l2).unwrap();
    tail.tick(&t.api);
    let e = sub.rx.try_recv().expect("new run");
    let te: p::TranscriptEvent = serde_json::from_value(e.data).unwrap();
    assert_eq!(te.run, "strategist-20261129-000000");
    assert_eq!(te.items[0].offset, 0);
}

trait WriteSync {
    fn write_all_sync(&mut self, b: &[u8]);
}
impl WriteSync for std::fs::File {
    fn write_all_sync(&mut self, b: &[u8]) {
        use std::io::Write;
        self.write_all(b).unwrap();
        self.flush().unwrap();
    }
}

// ---------- ledger, chart, experiments, event log ----------

#[tokio::test]
async fn ledger_query_series_export_and_diff() {
    let t = setup(&["lg"]);
    seed_ledger(&t, "lg");
    // Default: newest first, every column.
    let pg: p::LedgerPage = serde_json::from_value(ok(&t, "ledger.query", json!({"slug": "lg"})).await).unwrap();
    assert_eq!(pg.rows.iter().map(|r| r.exp.as_str()).collect::<Vec<_>>(), ["e0004", "e0003", "e0002", "e0001"]);
    assert_eq!(pg.total, 4);
    assert_eq!(pg.direction, "max");
    let e3 = &pg.rows[1];
    assert_eq!(e3.lb, Some(0.8));
    assert_eq!(e3.audit.as_deref(), Some("suspect"));
    assert_eq!(e3.cost_usd, Some(0.05));
    // Filters, sort, column selection, cursor.
    let pg: p::LedgerPage = serde_json::from_value(ok(&t, "ledger.query", json!({"slug": "lg", "filter": {"status": ["scored"]}, "sort": {"column": "holdout", "desc": true}, "columns": ["holdout"], "limit": 2})).await).unwrap();
    assert_eq!(pg.rows.iter().map(|r| r.exp.as_str()).collect::<Vec<_>>(), ["e0003", "e0004"]);
    assert_eq!(pg.columns, ["exp", "holdout"]);
    assert!(pg.rows[0].idea.is_none());
    assert_eq!(pg.total, 3);
    let next: p::LedgerPage = serde_json::from_value(ok(&t, "ledger.query", json!({"slug": "lg", "filter": {"status": ["scored"]}, "sort": {"column": "holdout", "desc": true}, "cursor": pg.next_cursor})).await).unwrap();
    assert_eq!(next.rows.len(), 1);
    assert_eq!(next.rows[0].exp, "e0001");
    assert!(next.next_cursor.is_none());
    for (f, want) in [(json!({"champions": true}), 2), (json!({"failed": true}), 1), (json!({"audit_flagged": true}), 1), (json!({"hours": 1.0}), 1), (json!({"text": "E0002"}), 1)] {
        let pg: p::LedgerPage = serde_json::from_value(ok(&t, "ledger.query", json!({"slug": "lg", "filter": f.clone()})).await).unwrap();
        assert_eq!(pg.total, want, "{f}");
    }
    assert_eq!(code(&t, "ledger.query", json!({"slug": "lg", "columns": ["nope"]})).await, p::codes::INVALID_PARAMS);
    // CSV export: quoting of the comma in the idea text.
    let ex: p::LedgerExport = serde_json::from_value(ok(&t, "ledger.export", json!({"slug": "lg", "columns": ["idea", "holdout"], "sort": {"column": "exp"}})).await).unwrap();
    let lines: Vec<&str> = ex.text.lines().collect();
    assert_eq!(lines[0], "exp,idea,holdout");
    assert_eq!(lines[1], "e0001,\"idea for e0001, with a comma\",0.79");
    assert_eq!(ex.rows, 4);
    assert_eq!(ex.filename, "lg-ledger.csv");
    let tsv: p::LedgerExport = serde_json::from_value(ok(&t, "ledger.export", json!({"slug": "lg", "format": "tsv", "columns": ["holdout"]})).await).unwrap();
    assert!(tsv.text.starts_with("exp\tholdout\n"));
    // Chart series: best-so-far steps only where it improves.
    let s: p::Series = serde_json::from_value(ok(&t, "ledger.series", json!({"slug": "lg"})).await).unwrap();
    assert_eq!(s.points.len(), 4);
    assert_eq!(s.best.iter().map(|b| b.exp.as_str()).collect::<Vec<_>>(), ["e0001", "e0003"]);
    assert_eq!(s.lb[0].lb, 0.8);
    let s24: p::Series = serde_json::from_value(ok(&t, "ledger.series", json!({"slug": "lg", "range": "24h"})).await).unwrap();
    assert_eq!(s24.points.len(), 4);
    // Paused spans from events.
    let w = ws(&t, "lg");
    crate::ops::set_paused(&w, true).unwrap();
    crate::ops::set_paused(&w, false).unwrap();
    crate::ops::set_paused(&w, true).unwrap();
    let s: p::Series = serde_json::from_value(ok(&t, "ledger.series", json!({"slug": "lg"})).await).unwrap();
    assert_eq!(s.paused.len(), 2);
    assert!(s.paused[0].end.is_some() && s.paused[1].end.is_none());
    // Experiment detail and the diff against the parent.
    let d: p::ExpDetail = serde_json::from_value(ok(&t, "exp.get", json!({"slug": "lg", "exp": "e0003"})).await).unwrap();
    assert_eq!(d.row.holdout, Some(0.83));
    assert_eq!(d.audits.len(), 1);
    assert!(d.solution.unwrap().contains("x = 3"));
    let df: p::ExpDiff = serde_json::from_value(ok(&t, "exp.diff", json!({"slug": "lg", "exp": "e0003"})).await).unwrap();
    assert_eq!(df.against.as_deref(), Some("e0001"));
    assert_eq!((df.added, df.removed), (2, 1));
    assert!(df.diff.contains("-print(1)\n+print(2)\n+x = 3\n"), "{}", df.diff);
    assert!(df.diff.starts_with("--- e0001/solution.py\n+++ e0003/solution.py\n@@ -1,2 +1,3 @@\n"), "{}", df.diff);
    assert_eq!(code(&t, "exp.get", json!({"slug": "lg", "exp": "e0099"})).await, p::codes::NOT_FOUND);
    // The event log: search and filter, newest first.
    let ev: p::EventsPage = serde_json::from_value(ok(&t, "events.query", json!({"slug": "lg", "kinds": ["paused"]})).await).unwrap();
    assert_eq!(ev.total, 2);
    let ev: p::EventsPage = serde_json::from_value(ok(&t, "events.query", json!({"text": "resum", "limit": 1})).await).unwrap();
    assert_eq!(ev.events[0].kind, "resumed");
    assert!(ev.next_cursor.is_none());
}

#[test]
fn unified_diff_hunks() {
    let a: String = (1..=20).map(|i| format!("l{i}\n")).collect();
    let b = a.replace("l3\n", "L3\n").replace("l18\n", "");
    let (d, add, rm) = views::unified_diff(&a, &b, "a", "b");
    assert_eq!((add, rm), (1, 2));
    assert_eq!(d.matches("@@ ").count(), 2, "{d}");
    assert_eq!(views::unified_diff("x\n", "x\n", "a", "b").0, "");
}

// ---------- ideas ----------

#[tokio::test]
async fn ideas_add_edit_withdraw() {
    let t = setup(&["id"]);
    let a: p::IdeaAdded = serde_json::from_value(ok(&t, "idea.add", json!({"slug": "id", "text": "target encoding of the cabin deck letter"})).await).unwrap();
    let i = a.added.unwrap();
    assert_eq!(i.status, "queued");
    let e: p::IdeaResult = serde_json::from_value(ok(&t, "idea.edit", json!({"slug": "id", "id": i.id, "text": "target encoding of the deck letter, smoothed", "priority": 1, "expect_rev": i.rev})).await).unwrap();
    assert_eq!(e.idea.draft.priority, Some(1));
    assert_ne!(e.idea.rev, i.rev);
    assert_eq!(code(&t, "idea.withdraw", json!({"slug": "id", "id": i.id, "expect_rev": i.rev})).await, p::codes::STALE_REV);
    let w: p::IdeaResult = serde_json::from_value(ok(&t, "idea.withdraw", json!({"slug": "id", "id": i.id, "expect_rev": e.idea.rev})).await).unwrap();
    assert_eq!(w.idea.status, "rejected");
    assert!(w.idea.reason.unwrap().contains("withdrawn"));
    assert_eq!(code(&t, "idea.edit", json!({"slug": "id", "id": i.id, "text": "too late to edit this one"})).await, p::codes::INVALID_PARAMS);
    let l: p::IdeasList = serde_json::from_value(ok(&t, "ideas.list", json!({"slug": "id"})).await).unwrap();
    assert!(l.ideas.is_empty());
    let l: p::IdeasList = serde_json::from_value(ok(&t, "ideas.list", json!({"slug": "id", "all": true})).await).unwrap();
    assert_eq!(l.ideas.len(), 1);
    // Directions with a class need no model call.
    let d: p::DirectionResult = serde_json::from_value(ok(&t, "directions.add", json!({"slug": "id", "text": "prefer simple models", "class": "preference"})).await).unwrap();
    assert_eq!(d.direction.source, "app");
    let d2: p::DirectionResult = serde_json::from_value(ok(&t, "directions.edit", json!({"slug": "id", "id": d.direction.id, "text": "prefer simple, robust models"})).await).unwrap();
    assert_eq!(d2.direction.text, "prefer simple, robust models");
    ok(&t, "directions.retire", json!({"slug": "id", "id": d.direction.id})).await;
}

// ---------- long ops ----------

#[tokio::test]
async fn long_ops_progress_wait_and_cancel() {
    let t = setup(&["op"]);
    let mut sub = t.api.bus.subscribe(&p::SubscribeParams { topics: vec!["op".into()], slugs: vec!["op".into()], ..Default::default() });
    let v = t
        .api
        .ops
        .start(&t.api, "test.op", Some("op"), true, Box::pin(async {
            longop::progress("half way");
            Ok(json!({"answer": 42}))
        }))
        .await
        .unwrap();
    assert_eq!(v["answer"], 42);
    let kinds: Vec<String> = std::iter::from_fn(|| sub.rx.try_recv().ok()).map(|e| e.kind).collect();
    assert_eq!(kinds, ["op.started", "op.progress", "op.done"]);
    // A long one: started, busy for the same target, cancelled.
    let v = t.api.ops.start(&t.api, "test.slow", Some("op"), false, Box::pin(async {
        tokio::time::sleep(Duration::from_secs(30)).await;
        Ok(json!(null))
    })).await.unwrap();
    let id: p::OpStarted = serde_json::from_value(v).unwrap();
    let again = t.api.ops.start(&t.api, "test.slow", Some("op"), false, Box::pin(async { Ok(json!(null)) })).await.unwrap_err();
    assert_eq!(again.code, p::codes::BUSY);
    let info: p::OpInfo = serde_json::from_value(ok(&t, "op.get", json!({"op_id": id.op_id})).await).unwrap();
    assert_eq!(info.state, p::OpState::Running);
    let info: p::OpInfo = serde_json::from_value(ok(&t, "op.cancel", json!({"op_id": id.op_id})).await).unwrap();
    assert_eq!(info.state, p::OpState::Cancelled);
    let l: p::OpList = serde_json::from_value(ok(&t, "op.list", json!({})).await).unwrap();
    assert_eq!(l.ops.len(), 2);
    // A failing op answers its error when waited on.
    let e = t.api.ops.start(&t.api, "test.fail", None, true, Box::pin(async { anyhow::bail!("it broke") })).await.unwrap_err();
    assert!(e.msg.contains("it broke"));
    assert_eq!(code(&t, "op.get", json!({"op_id": "op-nope"})).await, p::codes::NOT_FOUND);
}

// ---------- the mock server ----------

#[tokio::test]
async fn mock_server_serves_a_recorded_fixture_read_only() {
    let t = setup(&["mk"]);
    seed_ledger(&t, "mk");
    let w = ws(&t, "mk");
    crate::ops::open_gate(&w, "ping", "a gate", json!({})).unwrap();
    let dir = w.runs_dir().join("e0003").join("r0");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("transcript.jsonl"), tline(json!({"type": "assistant", "message": {"role": "assistant", "content": [{"type": "text", "text": "hi from the fixture"}]}}))).unwrap();
    std::fs::write(w.root.join("slack.json"), "{\"token\": \"xoxb-never-copied\"}").unwrap();
    let fx = t.home.join("fixture");
    let msg = mock::record(&t.home, "mk", &fx).unwrap();
    assert!(msg.contains("recorded mk"), "{msg}");
    assert!(!fx.join("comps/mk/slack.json").exists());
    assert!(fx.join("comps/mk/runs/e0003/r0/transcript.jsonl").exists());
    let replay = mock::load_replay(&fx);
    assert!(replay.iter().any(|l| l.kind == "transcript.item"));
    assert!(replay.windows(2).all(|w| w[0].at_ms <= w[1].at_ms));
    // Serve it.
    let api = mock::mock_api(&fx);
    let h: p::Hello = serde_json::from_value(api.dispatch("hello", json!({"proto": p::PROTO})).await.unwrap()).unwrap();
    assert_eq!(h.mode, p::ServiceMode::Mock);
    let pg: p::LedgerPage = serde_json::from_value(api.dispatch("ledger.query", json!({"slug": "mk"})).await.unwrap()).unwrap();
    assert_eq!(pg.total, 4);
    let tp: p::TranscriptPage = serde_json::from_value(api.dispatch("transcript.read", json!({"slug": "mk", "run": "e0003/r0"})).await.unwrap()).unwrap();
    assert_eq!(tp.items.len(), 1);
    let g: p::GateList = serde_json::from_value(api.dispatch("gate.list", json!({})).await.unwrap()).unwrap();
    assert_eq!(g.gates.len(), 1);
    // Writes are refused, app metadata works (in memory only).
    assert_eq!(api.dispatch("gate.approve", json!({"slug": "mk", "id": g.gates[0].id})).await.unwrap_err().code, p::codes::NOT_ALLOWED);
    assert_eq!(api.dispatch("comp.pause", json!({"slug": "mk"})).await.unwrap_err().code, p::codes::NOT_ALLOWED);
    assert_eq!(api.dispatch("secrets.set", json!({"name": "slack_bot", "value": "xoxb-123456789012"})).await.unwrap_err().code, p::codes::NOT_ALLOWED);
    api.dispatch("comp.rename", json!({"slug": "mk", "text": "Mock"})).await.unwrap();
    assert!(!fx.join("app/meta.json").exists());
    // The replay reaches subscribers.
    let mut sub = api.bus.subscribe(&p::SubscribeParams { slugs: vec!["mk".into()], ..Default::default() });
    mock::replay(api.clone(), replay.clone(), 1000.0, false).await;
    let mut n = 0;
    while let Ok(e) = sub.rx.try_recv() {
        n += 1;
        if e.kind == "replay_done" {
            break;
        }
    }
    assert_eq!(n, replay.len() + 1);
}

// ---------- the mock never reads real credentials ----------

/// Child half of `mock_never_reads_real_credentials`: runs in a fresh process whose HOME and
/// Kaggle env point at canaries, asks the mock every method, writes the answers to a file.
#[tokio::test]
async fn mock_canary_child() {
    let Ok(out) = std::env::var("HK_CANARY_OUT") else { return };
    let fx = PathBuf::from(std::env::var("HK_CANARY_FIXTURE").unwrap());
    let api = mock::mock_api(&fx);
    let mut all = String::new();
    for (m, _) in p::METHODS {
        if *m == p::methods::EVENTS_SUBSCRIBE {
            continue;
        }
        let r = match api.dispatch(m, json!({"slug": "mk", "proto": p::PROTO, "role": "experimenter", "exp": "e0001"})).await {
            Ok(v) => v.to_string(),
            Err(e) => format!("{} {} {:?}", e.code, e.msg, e.data),
        };
        all.push_str(&format!("{m} => {r}\n"));
    }
    std::fs::write(out, all).unwrap();
}

#[tokio::test]
async fn mock_never_reads_real_credentials() {
    let t = setup(&["mk"]);
    seed_ledger(&t, "mk");
    let fx = t.home.join("fixture");
    mock::record(&t.home, "mk", &fx).unwrap();
    let fake_home = t.home.join("fakehome");
    std::fs::create_dir_all(fake_home.join(".kaggle")).unwrap();
    std::fs::create_dir_all(fake_home.join(".config/kaggle")).unwrap();
    std::fs::create_dir_all(fake_home.join(".local/share/kaggle-harness")).unwrap();
    let canary = r#"{"username": "canary-username-zq", "key": "canary-key-0123456789abcdef"}"#;
    std::fs::write(fake_home.join(".kaggle/kaggle.json"), canary).unwrap();
    std::fs::write(fake_home.join(".config/kaggle/kaggle.json"), canary).unwrap();
    std::fs::write(fake_home.join(".local/share/kaggle-harness/slack.json"), r#"{"token": "xoxb-canary-token-zq", "channel": "CCANARYZQ", "user": "UCANARYZQ", "app_token": "xapp-canary-zq-0123456789"}"#).unwrap();
    let out = t.home.join("canary.out");
    let exe = std::env::current_exe().unwrap();
    let st = std::process::Command::new(exe)
        .args(["--exact", "api::tests::mock_canary_child", "--test-threads=1"])
        .env("HOME", &fake_home)
        .env("HK_HOME", fake_home.join(".local/share/kaggle-harness"))
        .env("KAGGLE_CONFIG_DIR", fake_home.join(".kaggle"))
        .env("KAGGLE_USERNAME", "canary-env-username-zq")
        .env("KAGGLE_KEY", "canary-env-key-zq")
        .env("HK_CANARY_OUT", &out)
        .env("HK_CANARY_FIXTURE", &fx)
        .status()
        .unwrap();
    assert!(st.success());
    let all = std::fs::read_to_string(&out).unwrap();
    assert!(all.lines().count() >= p::METHODS.len() - 1, "every method answered");
    let low = all.to_lowercase();
    for needle in ["canary", "zq", fake_home.to_str().unwrap()] {
        assert!(!low.contains(&needle.to_lowercase()), "the mock leaked '{needle}'");
    }
    let sec = all.lines().find(|l| l.starts_with("secrets.status =>")).unwrap();
    assert!(sec.contains("\"mock\"") && sec.contains("\"user\""), "{sec}");
}

// ---------- notify.settings ----------

#[tokio::test]
async fn notify_settings_round_trip_and_levels() {
    let t = setup(&[]);
    let g: p::NotifySettings = serde_json::from_value(ok(&t, "notify.settings.get", json!({})).await).unwrap();
    assert_eq!((g.desktop, g.sound, g.quiet.clone()), (p::DesktopNotify::PingsPosts, p::NotifySound::Soft, None));
    let s: p::NotifySettings = serde_json::from_value(ok(&t, "notify.settings.set", json!({"desktop": "pings", "sound": "off", "quiet": "22:00-07:00", "expect_rev": g.rev})).await).unwrap();
    assert_eq!((s.desktop, s.sound, s.quiet.as_deref()), (p::DesktopNotify::Pings, p::NotifySound::Off, Some("22:00-07:00")));
    assert_ne!(s.rev, g.rev);
    // Quiet hours are Slack's: the same value shows in secrets.status.
    let st: p::SecretsStatus = serde_json::from_value(ok(&t, "secrets.status", json!({})).await).unwrap();
    assert_eq!(st.slack.quiet.as_deref(), Some("22:00-07:00"));
    // Stale and invalid writes are refused.
    assert_eq!(code(&t, "notify.settings.set", json!({"sound": "soft", "expect_rev": g.rev})).await, p::codes::STALE_REV);
    assert_eq!(code(&t, "notify.settings.set", json!({"quiet": "late"})).await, p::codes::INVALID_PARAMS);
    assert_eq!(code(&t, "notify.settings.set", json!({"desktop": "loud"})).await, p::codes::INVALID_PARAMS);
    // Partial set keeps the rest; "none" clears quiet hours.
    let s2: p::NotifySettings = serde_json::from_value(ok(&t, "notify.settings.set", json!({"quiet": "none"})).await).unwrap();
    assert_eq!((s2.desktop, s2.sound, s2.quiet), (p::DesktopNotify::Pings, p::NotifySound::Off, None));
    // The notification path honours it.
    use crate::slackfmt::Level;
    assert!(notifyset::desktop_plan(Level::Ping, "hk x: gate").is_some());
    assert!(notifyset::desktop_plan(Level::Post, "hk x: champion").is_none());
    ok(&t, "notify.settings.set", json!({"desktop": "off"})).await;
    assert!(notifyset::desktop_plan(Level::Ping, "hk x: gate").is_none());
    ok(&t, "notify.settings.set", json!({"desktop": "pings+posts", "sound": "soft"})).await;
    assert_eq!(notifyset::desktop_plan(Level::Ping, "hk x: gate"), Some(p::NotifySound::Soft));
    assert!(t.home.join("app/notify.json").exists());
    // The mock keeps it in memory only.
    let mock = Api::new(t.api.sup.clone(), Mode::Mock, cfg(&t.home.join("nowhere")));
    mock.dispatch("notify.settings.set", json!({"desktop": "off"})).await.unwrap();
    let g: p::NotifySettings = serde_json::from_value(mock.dispatch("notify.settings.get", json!({})).await.unwrap()).unwrap();
    assert_eq!(g.desktop, p::DesktopNotify::Off);
    assert!(!t.home.join("nowhere").exists());
}

// ---------- quota in hold and mock modes ----------

#[tokio::test]
async fn quota_answers_when_held_and_in_the_mock() {
    let t = setup(&["q"]);
    t.api.sup.set_hold(true);
    *t.api.quota_cache.lock().unwrap() = Some((std::time::Instant::now(), json!([{"resource": "GPU", "remaining": "12h"}])));
    let q: p::Quota = serde_json::from_value(ok(&t, "quota.get", json!({})).await).unwrap();
    assert_eq!(q.quota[0]["remaining"], "12h");
    // Dispatch methods are still refused while held.
    assert_eq!(code(&t, "act.step", json!({"slug": "q"})).await, p::codes::NOT_ALLOWED);
    // The mock answers its fixture without calling Kaggle.
    let mock = Api::new(t.api.sup.clone(), Mode::Mock, cfg(&t.home));
    let q: p::Quota = serde_json::from_value(mock.dispatch("quota.get", json!({})).await.unwrap()).unwrap();
    assert!(crate::gpu::parse_quota(&q.quota).is_some());
    std::fs::write(t.home.join("quota.json"), r#"[{"resource": "GPU", "total": "10h", "used": "1h", "remaining": "9h", "refreshAt": "2099-01-01T00:00:00Z"}]"#).unwrap();
    let q: p::Quota = serde_json::from_value(mock.dispatch("quota.get", json!({})).await.unwrap()).unwrap();
    assert_eq!(crate::gpu::parse_quota(&q.quota).unwrap().remaining_h, 9.0);
}

// ---------- bulk order ----------

#[tokio::test]
async fn comp_order_set_is_atomic_and_checked() {
    let t = setup(&["a", "b", "c"]);
    let names = |v: &Value| -> Vec<String> { serde_json::from_value::<p::CompList>(v.clone()).unwrap().comps.iter().map(|c| c.slug.clone()).collect() };
    let l = ok(&t, "comp.list", json!({})).await;
    assert_eq!(names(&l), ["a", "b", "c"]);
    let rev = l["order_rev"].as_str().unwrap().to_string();
    let o: p::CompOrder = serde_json::from_value(ok(&t, "comp.order.set", json!({"slugs": ["c", "a"], "expect_rev": rev})).await).unwrap();
    assert_eq!(o.slugs, ["c", "a", "b"]);
    assert_ne!(o.rev, rev);
    assert_eq!(names(&ok(&t, "comp.list", json!({})).await), ["c", "a", "b"]);
    assert_eq!(ok(&t, "comp.list", json!({})).await["order_rev"], o.rev);
    // Stale revision, unknown and repeated slugs change nothing.
    assert_eq!(code(&t, "comp.order.set", json!({"slugs": ["a"], "expect_rev": rev})).await, p::codes::STALE_REV);
    assert_eq!(code(&t, "comp.order.set", json!({"slugs": ["a", "zzz"]})).await, p::codes::NOT_FOUND);
    assert_eq!(code(&t, "comp.order.set", json!({"slugs": ["a", "a"]})).await, p::codes::INVALID_PARAMS);
    assert_eq!(names(&ok(&t, "comp.list", json!({})).await), ["c", "a", "b"]);
    // It reaches disk in one file and survives a restart.
    let meta = meta::MetaStore::open(&t.home, true);
    assert_eq!(meta.get("c").order, Some(0));
    assert_eq!(meta.get("b").order, Some(2));
    // Single moves still work.
    let m = ok(&t, "comp.order", json!({"slug": "b", "order": -1})).await;
    assert_eq!(m["meta"]["order"], -1);
    assert_eq!(names(&ok(&t, "comp.list", json!({})).await), ["b", "c", "a"]);
}

// ---------- methods added for the app screens ----------

fn setup_signal(slugs: &[&str], signal: more::Signaller) -> T {
    let d = tempfile::tempdir().unwrap();
    let home = d.path().to_path_buf();
    for s in slugs {
        comp_ws(&home, s, true, false);
    }
    let sup = Supervisor::new(test_cfg(&home), idle_runner(Default::default()), Arc::new(|_: &str, _: &str| {}), FakeClock::new());
    let api = Api::new(sup, Mode::Live, ApiCfg { signal, ..cfg(&home) });
    T { _d: d, home, api }
}

fn kstate_json(slug: &str, stage: &str, questions: Value) -> Value {
    json!({"slug": slug, "competition": slug, "user_text": "Aim high. No external data.", "stage": stage, "round": 1, "max_rounds": 5, "questions": questions,
           "answers": [], "candidates": [], "coverage": {}, "converged": false, "go": false, "stop_reason": null, "gate": null, "usage": {}, "notes": [], "error": null, "updated": chrono::Utc::now()})
}

#[tokio::test]
async fn kickoff_list_and_stored_progress() {
    let t = setup(&["done"]);
    let q = json!([{"id": "q1", "coverage": "gpu_budget", "text": "GPU hours?", "options": [{"key": "a", "label": "none", "selects": "param:gpu_hours_week=0"}], "recommended": "a"}]);
    for (slug, stage, qs) in [("ko-a", "interview", q.clone()), ("ko-b", "approved", json!([])), ("ko-c", "needs_entry", json!([]))] {
        let dir = t.home.join("comps").join(slug).join("kickoff");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("state.json"), kstate_json(slug, stage, qs).to_string()).unwrap();
    }
    // Progress lines are stored (they survive a restart) and parsed into value/tag/evidence.
    let w = Ws { slug: "ko-a".into(), root: t.home.join("comps").join("ko-a") };
    crate::store::append_jsonl(&crate::kickoff::progress_path(&w), &crate::kickoff::progress_record("metric", "metric: accuracy [fact; evaluation: \"accuracy\"]")).unwrap();
    crate::store::append_jsonl(&crate::kickoff::progress_path(&w), &json!({"ts": "2026-11-29T00:00:00Z", "key": "pages", "line": "pages: overview, data (12 KB of text)"})).unwrap();
    let l: p::KickoffList = serde_json::from_value(ok(&t, "kickoff.list", json!({})).await).unwrap();
    assert_eq!(l.kickoffs.iter().map(|k| k.slug.as_str()).collect::<Vec<_>>().len(), 2, "approved ones are left out");
    let a = l.kickoffs.iter().find(|k| k.slug == "ko-a").unwrap();
    assert!(a.waiting_on_user && a.waiting_for.as_deref() == Some("answers") && a.open_questions == 1 && !a.has_contract && !a.rev.is_empty());
    assert_eq!(l.kickoffs.iter().find(|k| k.slug == "ko-c").unwrap().waiting_for.as_deref(), Some("entry"));
    let all: p::KickoffList = serde_json::from_value(ok(&t, "kickoff.list", json!({"all": true})).await).unwrap();
    assert_eq!(all.kickoffs.len(), 3);
    let g: p::KickoffView = serde_json::from_value(ok(&t, "kickoff.get", json!({"slug": "ko-a"})).await).unwrap();
    assert_eq!(g.progress.len(), 2);
    assert_eq!((g.progress[0].value.as_deref(), g.progress[0].tag.as_deref(), g.progress[0].evidence.as_deref()), (Some("accuracy"), Some("fact"), Some("evaluation: \"accuracy\"")));
    assert_eq!(g.progress[1].tag, None);
    assert!(g.waiting_on_user && g.draft.is_none());
    // The mock serves it too.
    let mock = Api::new(t.api.sup.clone(), Mode::Mock, cfg(&t.home));
    let l2: p::KickoffList = serde_json::from_value(mock.dispatch("kickoff.list", json!({})).await.unwrap()).unwrap();
    assert_eq!(l2.kickoffs.len(), 2);
}

#[tokio::test]
async fn exp_stages_timeline_and_events() {
    let t = setup(&["stg"]);
    let w = ws(&t, "stg");
    let mut sub = t.api.bus.subscribe(&p::SubscribeParams { topics: vec!["exp".into()], slugs: vec!["stg".into()], ..Default::default() });
    let mut l = crate::lanes::Lane { exp: "e0001".into(), ..Default::default() };
    crate::lanes::save(&w, &l).unwrap();
    l.stage = crate::lanes::Stage::Smoke;
    crate::lanes::save(&w, &l).unwrap();
    crate::lanes::save(&w, &l).unwrap(); // unchanged: no event
    let st: p::ExpStages = serde_json::from_value(ok(&t, "exp.stages", json!({"slug": "stg", "exp": "e0001"})).await).unwrap();
    assert_eq!(st.stages.iter().map(|s| format!("{}:{}", s.stage, s.status)).collect::<Vec<_>>(), ["worker:started", "worker:done", "smoke:started"]);
    assert_eq!(st.current.as_deref(), Some("smoke"));
    let mut n = 0;
    while let Ok(e) = sub.rx.try_recv() {
        assert_eq!(e.kind, p::kinds::EXP_STAGE);
        let r: p::ExpStage = serde_json::from_value(e.data).unwrap();
        assert_eq!(r.exp, "e0001");
        n += 1;
    }
    assert_eq!(n, 3);
    assert_eq!(code(&t, "exp.stages", json!({"slug": "stg", "exp": "e0099"})).await, p::codes::NOT_FOUND);
}

#[tokio::test]
async fn worker_stop_signals_a_fake_scope_and_requeues() {
    // The "scope": a sleeping process; the signaller SIGINTs it.
    let mut child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
    let pid = child.id();
    let seen: Arc<Mutex<Vec<String>>> = Default::default();
    let s2 = seen.clone();
    let sig: more::Signaller = Arc::new(move |unit: &str| {
        s2.lock().unwrap().push(unit.to_string());
        std::process::Command::new("kill").args(["-INT", &pid.to_string()]).status().map(|_| ()).map_err(|e| e.to_string())
    });
    let t = setup_signal(&["ws1"], sig);
    let w = ws(&t, "ws1");
    let idea = crate::ideas::add(&w, IdeaDraft { text: "target encode the cabin deck letter".into(), ..Default::default() }, IdeaSource::User).unwrap().unwrap();
    crate::ideas::set_status(&w, &idea.id, IdeaStatus::Running, Some("e0001"), None).unwrap();
    crate::store::save_json(&w.jobs_dir().join("e0001").join("meta.json").tap_dir(), &ExpMeta { exp: "e0001".into(), idea_id: Some(idea.id.clone()), ..Default::default() }).unwrap();
    crate::lanes::save(&w, &crate::lanes::Lane { exp: "e0001".into(), idea_id: Some(idea.id.clone()), ..Default::default() }).unwrap();
    let run = w.runs_dir().join("e0001").join("r0");
    std::fs::create_dir_all(&run).unwrap();
    std::fs::write(run.join("limits.txt"), "unit hk-experimenter-0123456789ab.scope\nprofile default: x\n").unwrap();
    std::fs::write(run.join("transcript.jsonl"), tline(json!({"type": "assistant", "timestamp": "2026-11-29T01:00:00Z", "message": {"role": "assistant", "content": [{"type": "text", "text": "working"}]}}))).unwrap();
    // Needs confirmation first; nothing is signalled.
    assert_eq!(code(&t, "worker.stop", json!({"slug": "ws1", "exp": "e0001", "requeue": true})).await, p::codes::NEEDS_CONFIRMATION);
    assert!(seen.lock().unwrap().is_empty());
    let r: p::WorkerStopped = serde_json::from_value(ok(&t, "worker.stop", json!({"slug": "ws1", "exp": "e0001", "requeue": true, "confirm": true})).await).unwrap();
    assert_eq!((r.run.as_str(), r.unit.as_str(), r.idea.as_deref(), r.requeue), ("e0001/r0", "hk-experimenter-0123456789ab.scope", Some(idea.id.as_str()), true));
    assert_eq!(seen.lock().unwrap().as_slice(), ["hk-experimenter-0123456789ab.scope"]);
    let st = child.wait().unwrap();
    use std::os::unix::process::ExitStatusExt;
    assert_eq!(st.signal(), Some(2), "the scope got SIGINT");
    // The worker loop sees the request; committing the stopped row requeues the idea.
    let req = crate::stages::stop_requested(&w, "e0001").expect("stop recorded");
    assert!(crate::stages::stopped_failure(&req).starts_with(crate::stages::STOPPED));
    assert!(crate::stages::settle_stopped(&w, Some(&idea.id), "e0001").unwrap());
    assert_eq!(crate::ideas::get(&w, &idea.id).unwrap().unwrap().status, IdeaStatus::Queued);
    // Dropped instead when requeue is false.
    crate::stages::request_stop(&w, "e0001", &crate::stages::StopReq { requeue: false, ..req }).unwrap();
    crate::stages::settle_stopped(&w, Some(&idea.id), "e0001").unwrap();
    assert_eq!(crate::ideas::get(&w, &idea.id).unwrap().unwrap().status, IdeaStatus::Rejected);
    // Not in a worker phase / no live run / the mock: refused.
    crate::lanes::save(&w, &crate::lanes::Lane { exp: "e0001".into(), stage: crate::lanes::Stage::Full, ..Default::default() }).unwrap();
    assert_eq!(code(&t, "worker.stop", json!({"slug": "ws1", "exp": "e0001", "confirm": true})).await, p::codes::INVALID_PARAMS);
    assert_eq!(code(&t, "worker.stop", json!({"slug": "ws1", "role": "strategist", "confirm": true})).await, p::codes::NOT_FOUND);
    let mock = Api::new(t.api.sup.clone(), Mode::Mock, cfg(&t.home));
    assert_eq!(mock.dispatch("worker.stop", json!({"slug": "ws1", "exp": "e0001", "confirm": true})).await.unwrap_err().code, p::codes::NOT_ALLOWED);
}

#[tokio::test]
async fn exp_stop_confirms_frees_the_lane_and_is_a_no_op_when_finished() {
    let seen: Arc<Mutex<Vec<String>>> = Default::default();
    let s2 = seen.clone();
    let sig: more::Signaller = Arc::new(move |unit: &str| {
        s2.lock().unwrap().push(unit.to_string());
        Ok(())
    });
    let t = setup_signal(&["xs1"], sig);
    let w = ws(&t, "xs1");
    let idea = crate::ideas::add(&w, IdeaDraft { text: "a wider learning rate sweep for the booster".into(), ..Default::default() }, IdeaSource::User).unwrap().unwrap();
    crate::ideas::set_status(&w, &idea.id, IdeaStatus::Running, Some("e0001"), None).unwrap();
    crate::store::save_json(&w.jobs_dir().join("e0001").join("meta.json").tap_dir(), &ExpMeta { exp: "e0001".into(), idea_id: Some(idea.id.clone()), ..Default::default() }).unwrap();
    crate::lanes::save(&w, &crate::lanes::Lane { exp: "e0001".into(), idea_id: Some(idea.id.clone()), stage: crate::lanes::Stage::Smoke, kind: "worker".into(), ..Default::default() }).unwrap();
    // Needs confirmation first; nothing changes.
    assert_eq!(code(&t, "exp.stop", json!({"slug": "xs1", "exp": "e0001"})).await, p::codes::NEEDS_CONFIRMATION);
    assert!(crate::expstop::stopped(&w, "e0001").is_none());
    assert_eq!(crate::lanes::in_flight(&w).unwrap().len(), 1);
    let r: p::ExpStopped = serde_json::from_value(ok(&t, "exp.stop", json!({"slug": "xs1", "exp": "e0001", "confirm": true})).await).unwrap();
    assert!(r.stopped && r.requeued, "{r:?}");
    assert_eq!((r.stage.as_deref(), r.idea.as_deref()), (Some("smoke"), Some(idea.id.as_str())));
    assert!(crate::lanes::in_flight(&w).unwrap().is_empty());
    assert_eq!(crate::ideas::get(&w, &idea.id).unwrap().unwrap().status, IdeaStatus::Queued);
    assert!(crate::store::read_jsonl::<LedgerRow>(&w.ledger()).unwrap_or_default().is_empty());
    assert!(seen.lock().unwrap().is_empty(), "no live worker run: nothing to signal");
    // Again, or an unknown experiment: a harmless no-op with a reason (no confirmation asked).
    let again: p::ExpStopped = serde_json::from_value(ok(&t, "exp.stop", json!({"slug": "xs1", "exp": "e0001"})).await).unwrap();
    assert!(!again.stopped && again.message.contains("already stopped"), "{again:?}");
    let none: p::ExpStopped = serde_json::from_value(ok(&t, "exp.stop", json!({"slug": "xs1", "exp": "e0042", "confirm": true})).await).unwrap();
    assert!(!none.stopped && !none.message.is_empty());
    assert_eq!(code(&t, "exp.stop", json!({"slug": "xs1", "exp": "../x", "confirm": true})).await, p::codes::INVALID_PARAMS);
    let mock = Api::new(t.api.sup.clone(), Mode::Mock, cfg(&t.home));
    assert_eq!(mock.dispatch("exp.stop", json!({"slug": "xs1", "exp": "e0001", "confirm": true})).await.unwrap_err().code, p::codes::NOT_ALLOWED);
}

trait TapDir {
    fn tap_dir(self) -> Self;
}
impl TapDir for PathBuf {
    fn tap_dir(self) -> Self {
        std::fs::create_dir_all(self.parent().unwrap()).unwrap();
        self
    }
}

#[tokio::test]
async fn directions_carry_revisions_and_refuse_stale_ones() {
    let t = setup(&["dr"]);
    let l: p::DirectionsList = serde_json::from_value(ok(&t, "directions.list", json!({"slug": "dr"})).await).unwrap();
    let r: p::DirectionResult = serde_json::from_value(ok(&t, "directions.add", json!({"slug": "dr", "text": "prefer simple models", "class": "preference", "expect_rev": l.rev})).await).unwrap();
    assert!(!r.rev.is_empty() && !r.direction.rev.is_empty() && r.rev != l.rev);
    // The old file revision is stale now.
    let e = call(&t, "directions.add", json!({"slug": "dr", "text": "another one here", "class": "preference", "expect_rev": l.rev})).await.unwrap_err();
    assert_eq!(e.code, p::codes::STALE_REV);
    let cur: p::StaleRev = serde_json::from_value(e.data.unwrap()).unwrap();
    assert_eq!(cur.current_rev, r.rev);
    // Per-direction revisions: edit with the listed one, then the old one is stale.
    let l2: p::DirectionsList = serde_json::from_value(ok(&t, "directions.list", json!({"slug": "dr"})).await).unwrap();
    assert_eq!(l2.directions[0].rev, r.direction.rev);
    let ed: p::DirectionResult = serde_json::from_value(ok(&t, "directions.edit", json!({"slug": "dr", "id": r.direction.id, "text": "prefer simple, explainable models", "expect_rev": r.direction.rev})).await).unwrap();
    assert_ne!(ed.direction.rev, r.direction.rev);
    assert_eq!(code(&t, "directions.retire", json!({"slug": "dr", "id": r.direction.id, "expect_rev": r.direction.rev})).await, p::codes::STALE_REV);
    let rt: p::DirectionResult = serde_json::from_value(ok(&t, "directions.retire", json!({"slug": "dr", "id": r.direction.id, "expect_rev": ed.direction.rev})).await).unwrap();
    assert_eq!(rt.direction.status, "retired");
}

#[tokio::test]
async fn plan_history_versions_who_why_and_diff() {
    let t = setup(&["ph"]);
    let w = ws(&t, "ph");
    let p1 = json!({"bet": "GBDT baseline", "champion_family": "gbdt", "kill_criterion": "holdout accuracy below 0.8 by 2026-12-01", "review_at": "2026-12-01"});
    crate::ops::event(&w, "plan_applied", json!({"diff": {"proposed": p1, "rationale": "first look"}, "via": "first plan"})).unwrap();
    let p2 = json!({"bet": "WCG rules", "champion_family": "rules", "kill_criterion": "holdout accuracy below 0.82 by 2026-12-05", "review_at": "2026-12-05"});
    let gid = crate::ops::open_gate(&w, "plan_diff", "Plan change", json!({"diff": {"proposed": p2, "rationale": "the champion overfits", "expected_gain": "+0.02", "evidence": ["e0003 LB 0.758"]}})).unwrap();
    super::gates::record_via(&w, &gid, "via Slack", "approved");
    crate::ops::event(&w, "plan_applied", json!({"gate": gid, "via": "approved by user"})).unwrap();
    crate::store::save_json(&w.plan_json(), &p2).unwrap();
    let h: p::PlanHistory = serde_json::from_value(ok(&t, "plan.history", json!({"slug": "ph"})).await).unwrap();
    assert_eq!(h.versions.len(), 2, "{:?}", h.versions);
    assert_eq!((h.versions[0].version, h.versions[0].how.as_str()), (1, "strategist"));
    assert!(h.versions[0].who.starts_with("harness"));
    let v2 = &h.versions[1];
    assert_eq!((v2.how.as_str(), v2.who.as_str(), v2.why.as_str(), v2.gate.as_deref()), ("plan_diff", "you (Slack)", "the champion overfits", Some(gid.as_str())));
    assert_eq!(v2.evidence, vec!["e0003 LB 0.758".to_string()]);
    let fields: Vec<&str> = v2.changes.iter().map(|c| c.field.as_str()).collect();
    assert_eq!(fields, ["bet", "champion_family", "kill_criterion", "review_at"]);
    assert_eq!(v2.changes[0].before, json!("GBDT baseline"));
    assert_eq!(h.rev, super::rev_file(&w.plan_json()));
    // An edit outside the loop shows up as its own version.
    crate::store::save_json(&w.plan_json(), &json!({"bet": "hand edited", "champion_family": "rules", "kill_criterion": "x", "review_at": null})).unwrap();
    let h: p::PlanHistory = serde_json::from_value(ok(&t, "plan.history", json!({"slug": "ph"})).await).unwrap();
    assert_eq!(h.versions.last().unwrap().how, "outside the loop");
}

#[tokio::test]
async fn research_methods_caps_toggle_and_rev() {
    let t = setup(&["rs"]);
    let w = ws(&t, "rs");
    crate::research::memory::new_question(&w, "Onboarding priors for this tabular competition, which apply?", "plan", None, "onboarding").unwrap();
    let qs: p::ResearchQuestions = serde_json::from_value(ok(&t, "research.questions", json!({"slug": "rs"})).await).unwrap();
    assert_eq!((qs.open, qs.max_open, qs.enabled), (1, crate::research::lane::MAX_OPEN as u32, true));
    assert_eq!(qs.questions[0].asked_by, "harness");
    // research.ask: needs a hook, respects the caps and duplicates.
    assert_eq!(code(&t, "research.ask", json!({"slug": "rs", "question": "Which released code beats the GBDT on small tabular data?", "decision_hook": ""})).await, p::codes::INVALID_PARAMS);
    assert_eq!(code(&t, "research.ask", json!({"slug": "rs", "question": "Which released code beats the GBDT on small tabular data?", "decision_hook": "i0404"})).await, p::codes::INVALID_PARAMS);
    let a: p::ResearchAsked = serde_json::from_value(ok(&t, "research.ask", json!({"slug": "rs", "question": "Which released code beats the GBDT on small tabular data?", "decision_hook": "plan", "kill_by": (chrono::Utc::now() + chrono::Duration::days(2)).format("%Y-%m-%d").to_string()})).await).unwrap();
    assert_eq!((a.question.asked_by.as_str(), a.question.trigger.as_str(), a.question.status.as_str()), ("user", "ask", "open"));
    assert_eq!(code(&t, "research.ask", json!({"slug": "rs", "question": "Which released code beats the GBDT on small tabular data?", "decision_hook": "plan"})).await, p::codes::INVALID_PARAMS, "duplicate");
    ok(&t, "research.ask", json!({"slug": "rs", "question": "Does pseudo-labelling the test set help a rule-based champion here?", "decision_hook": "plan"})).await;
    for q in [
        "Would a stacked logistic layer over three model families transfer to the LB?",
        "Which target encodings survive a group shift between folds and test?",
        "Do monotone constraints help boosting on ordinal targets in practice?",
        "Which calibration methods keep ranking metrics intact for boosted trees?",
        "How should missing value indicators interact with tree split finding?",
        "Which augmentation schemes are proven for small tabular regression?",
        "What learning rate schedules suit tabular transformers on few rows?",
    ] {
        ok(&t, "research.ask", json!({"slug": "rs", "question": q, "decision_hook": "plan"})).await;
    }
    let e = call(&t, "research.ask", json!({"slug": "rs", "question": "Is there a paper on calibrating tiny tabular classifiers well?", "decision_hook": "plan"})).await.unwrap_err();
    assert!(e.msg.contains("already open"), "{}", e.msg);
    assert_eq!(code(&t, "research.ask", json!({"slug": "rs", "question": "Would a stacked logistic layer over three model families transfer?", "decision_hook": "plan", "kill_by": "2020-01-01"})).await, p::codes::INVALID_PARAMS);
    // Toggle: off is one click, on needs confirmation; expect_rev is checked.
    let off: p::ResearchToggled = serde_json::from_value(ok(&t, "research.toggle", json!({"slug": "rs", "on": false})).await).unwrap();
    assert!(!off.enabled);
    assert_eq!(code(&t, "research.toggle", json!({"slug": "rs", "on": true, "expect_rev": "stale"})).await, p::codes::STALE_REV);
    assert_eq!(code(&t, "research.toggle", json!({"slug": "rs", "on": true, "expect_rev": off.rev})).await, p::codes::NEEDS_CONFIRMATION);
    let on: p::ResearchToggled = serde_json::from_value(ok(&t, "research.toggle", json!({"slug": "rs", "on": true, "expect_rev": off.rev, "confirm": true})).await).unwrap();
    assert!(on.enabled);
    let rep: p::ResearchReport = serde_json::from_value(ok(&t, "research.report", json!({"slug": "rs"})).await).unwrap();
    assert!(rep.enabled && rep.questions_open == crate::research::lane::MAX_OPEN as u32 && rep.toggles.len() == 2 && rep.text.contains("research lane: rs"));
    assert!(rep.by_source.iter().any(|s| s.source == "research"));
    let pp: p::ResearchPapers = serde_json::from_value(ok(&t, "research.papers", json!({"slug": "rs"})).await).unwrap();
    assert!(pp.papers.is_empty());
    let cc: p::ResearchClaims = serde_json::from_value(ok(&t, "research.claims", json!({"slug": "rs"})).await).unwrap();
    assert!(cc.claims.is_empty());
}

#[tokio::test]
async fn runs_carry_times_and_transcript_selects_by_exp() {
    let t = setup(&["rt"]);
    let w = ws(&t, "rt");
    for (run, end) in [("e0001/r0", true), ("e0001/r1", false)] {
        let dir = w.runs_dir().join(run);
        std::fs::create_dir_all(&dir).unwrap();
        let mut s = tline(json!({"type": "system", "subtype": "init", "model": "m", "tools": []}));
        s += &tline(json!({"type": "assistant", "timestamp": if end { "2026-11-29T01:00:00Z" } else { "2026-11-29T02:00:00Z" }, "message": {"role": "assistant", "content": [{"type": "text", "text": "hi"}]}}));
        if end {
            s += &tline(json!({"type": "result", "subtype": "success", "is_error": false, "result": "done"}));
        }
        std::fs::write(dir.join("transcript.jsonl"), s).unwrap();
    }
    let runs: p::RunsList = serde_json::from_value(ok(&t, "runs.list", json!({"slug": "rt"})).await).unwrap();
    let r0 = runs.runs.iter().find(|r| r.run == "e0001/r0").unwrap();
    assert_eq!(r0.started.as_deref(), Some("2026-11-29T01:00:00Z"));
    assert!(r0.ended.is_some() && r0.role == "experimenter" && r0.exp.as_deref() == Some("e0001"));
    assert!(runs.runs.iter().find(|r| r.run == "e0001/r1").unwrap().ended.is_none());
    // The selector: the newest run of the experiment; every item has a time.
    let pg: p::TranscriptPage = serde_json::from_value(ok(&t, "transcript.read", json!({"slug": "rt", "exp": "e0001"})).await).unwrap();
    assert_eq!(pg.run, "e0001/r1");
    let pg: p::TranscriptPage = serde_json::from_value(ok(&t, "transcript.read", json!({"slug": "rt", "run": "e0001/r0"})).await).unwrap();
    assert_eq!(pg.items.len(), 3);
    assert!(pg.items.iter().all(|i| i.ts.as_deref() == Some("2026-11-29T01:00:00Z")), "{:?}", pg.items);
    assert_eq!(code(&t, "transcript.read", json!({"slug": "rt", "role": "auditor"})).await, p::codes::NOT_FOUND);
    assert_eq!(code(&t, "transcript.read", json!({"slug": "rt"})).await, p::codes::INVALID_PARAMS);
}

#[tokio::test]
async fn gpu_package_and_cv_status() {
    let t = setup(&["gp", "cpu"]);
    let w = ws(&t, "gp");
    let mut c: Comp = crate::store::load_json(&w.comp_json()).unwrap();
    c.gpu_hours_week = 10.0;
    c.code = Some(crate::package::CodeCfg { quotes: [("cpu_limit_h".to_string(), "9 hours".to_string())].into_iter().collect(), hidden_rows: Some(1000), ..Default::default() });
    c.cv = Some(crate::cv::CvSpec { scheme: crate::cv::Scheme::Group, group_col: Some("g".into()), ..Default::default() });
    crate::store::save_json(&w.comp_json(), &c).unwrap();
    let refresh = chrono::Utc::now() + chrono::Duration::days(3);
    crate::store::save_json(&t.home.join("gpu_state.json"), &json!({"multipliers": {"T4x2": 1.2}, "samples": {"T4x2": 3}, "last_quota": {"total_h": 30.0, "used_h": 5.0, "remaining_h": 25.0, "refresh_at": refresh}, "last_quota_at": chrono::Utc::now()})).unwrap();
    let rec = |kind: &str, h: f64, used: Option<f64>| json!({"ts": chrono::Utc::now(), "kind": kind, "comp": "gp", "exp": "e0002", "kref": "u/k", "accel": "T4x2", "reserved_h": h, "used_h": used, "purpose": "train"});
    crate::store::append_jsonl(&t.home.join("gpu_ledger.jsonl"), &rec("reserve", 2.6, None)).unwrap();
    crate::store::append_jsonl(&t.home.join("gpu_ledger.jsonl"), &rec("settle", 2.6, Some(1.5))).unwrap();
    let g: p::GpuLedger = serde_json::from_value(ok(&t, "gpu.ledger", json!({})).await).unwrap();
    assert_eq!(g.quota.as_ref().unwrap().remaining_h, 25.0);
    assert_eq!(g.pool_h, Some(30.0));
    let gp = g.comps.iter().find(|x| x.slug == "gp").unwrap();
    assert_eq!((gp.cap_h, gp.used_h, gp.open_h, gp.remaining_h), (10.0, 1.5, 0.0, 8.5));
    assert!(gp.pace_allowed_h.unwrap() > 0.0 && gp.package_reserve_h.is_some());
    assert_eq!(g.multipliers[0].accel, "T4x2");
    assert_eq!(g.multipliers[0].samples, 3);
    assert_eq!(g.rows.len(), 2);
    let one: p::GpuLedger = serde_json::from_value(ok(&t, "gpu.ledger", json!({"slug": "cpu"})).await).unwrap();
    assert!(one.rows.is_empty() && one.comps.iter().all(|x| x.slug == "cpu"));
    // package.status
    crate::store::save_json(&w.jobs_dir().join("e0003").join("package.json").tap_dir(), &json!({"exp": "e0003", "members": [{"exp": "e0003", "weight": 1.0}], "stage": "failed", "package_sha": "abc", "rehearsal": {"projected_s": 1200.0, "peak_ram_mb": 900.0, "messy": {"nan_rows": "ok", "empty": "crashed"}}, "gate": ["messy input `empty`: crashed"], "failure": "Submission threw exception", "started": chrono::Utc::now()})).unwrap();
    let mut cs = crate::package::CodeState::default();
    crate::package::on_failure(&mut cs, "abc", "e0003", crate::package::FailClass::ThrewException, Some(1200.0));
    crate::package::save_state(&w, &cs).unwrap();
    let ps: p::PackageStatus = serde_json::from_value(ok(&t, "package.status", json!({"slug": "gp"})).await).unwrap();
    assert!(ps.code.is_some() && ps.problems.iter().any(|x| x.contains("gpu_limit_h")));
    let j = &ps.jobs[0];
    assert_eq!((j.failure_class.as_deref(), j.limit_s, j.messy.get("empty").map(String::as_str)), (Some("threw_exception"), Some(9.0 * 3600.0), Some("crashed")));
    assert_eq!(ps.submissions[0].classes, vec!["threw_exception".to_string()]);
    assert_eq!(ps.governor.failed, 1);
    let none: p::PackageStatus = serde_json::from_value(ok(&t, "package.status", json!({"slug": "cpu"})).await).unwrap();
    assert!(none.code.is_none() && none.jobs.is_empty());
    // cv.status
    crate::ops::event(&w, "split_done", json!({"sha": "s0", "holdout": 179, "scheme": "random", "epoch": 0})).unwrap();
    crate::cv::save_epoch(&w, &crate::cv::Epoch { epoch: 1, split_sha: Some("s1".into()), started: Some(chrono::Utc::now()), ..Default::default() }).unwrap();
    crate::ops::event(&w, "split_done", json!({"sha": "s1", "holdout": 170, "scheme": "group", "epoch": 1})).unwrap();
    let gate = crate::cv::propose_change(&w, crate::cv::CvSpec { scheme: crate::cv::Scheme::Random, ..Default::default() }, "transfer break", "auditor").unwrap();
    let cv: p::CvStatus = serde_json::from_value(ok(&t, "cv.status", json!({"slug": "gp"})).await).unwrap();
    assert!(cv.explicit && cv.scheme["scheme"] == "group" && cv.epoch == 1 && !cv.draining);
    assert_eq!(cv.epochs.iter().map(|e| (e.epoch, e.split_sha.clone().unwrap(), e.current)).collect::<Vec<_>>(), vec![(0, "s0".to_string(), false), (1, "s1".to_string(), true)]);
    assert_eq!(cv.proposed.unwrap()["id"], json!(gate));
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().flatten() {
        let t = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_tree(&e.path(), &t);
        } else {
            std::fs::copy(e.path(), &t).unwrap();
        }
    }
}

/// Every new read method answers from the recorded Titanic fixture in the mock.
#[tokio::test]
async fn mock_serves_the_new_reads_from_the_fixture() {
    // A copy: the mock writes its `hold` file into the home it serves, and the committed
    // fixture must stay unchanged.
    let src = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/titanic"));
    let d = tempfile::tempdir().unwrap();
    let fx = d.path().join("titanic");
    copy_tree(&src, &fx);
    let api = mock::mock_api(&fx);
    let l: p::KickoffList = serde_json::from_value(api.dispatch("kickoff.list", json!({})).await.unwrap()).unwrap();
    assert!(l.kickoffs.iter().any(|k| k.slug == "spaceship-titanic" && k.waiting_for.as_deref() == Some("answers")));
    let k: p::KickoffView = serde_json::from_value(api.dispatch("kickoff.get", json!({"slug": "spaceship-titanic"})).await.unwrap()).unwrap();
    assert!(k.progress.iter().any(|x| x.tag.as_deref() == Some("fact")));
    let st: p::ExpStages = serde_json::from_value(api.dispatch("exp.stages", json!({"slug": "titanic", "exp": "e0006"})).await.unwrap()).unwrap();
    assert!(st.stages.iter().any(|s| s.stage == "full" && s.status == "done"));
    let h: p::PlanHistory = serde_json::from_value(api.dispatch("plan.history", json!({"slug": "titanic"})).await.unwrap()).unwrap();
    assert!(!h.versions.is_empty());
    let q: p::ResearchQuestions = serde_json::from_value(api.dispatch("research.questions", json!({"slug": "titanic", "all": true})).await.unwrap()).unwrap();
    assert!(!q.questions.is_empty());
    for (m, params) in [
        ("research.papers", json!({"slug": "titanic"})),
        ("research.claims", json!({"slug": "titanic"})),
        ("research.report", json!({"slug": "titanic"})),
        ("gpu.ledger", json!({})),
        ("package.status", json!({"slug": "titanic"})),
        ("cv.status", json!({"slug": "titanic"})),
        ("runs.list", json!({"slug": "titanic"})),
        ("transcript.read", json!({"slug": "titanic", "role": "strategist"})),
        ("directions.list", json!({"slug": "titanic"})),
    ] {
        api.dispatch(m, params.clone()).await.unwrap_or_else(|e| panic!("{m} {params}: {}", e.msg));
    }
    let g: p::GpuLedger = serde_json::from_value(api.dispatch("gpu.ledger", json!({})).await.unwrap()).unwrap();
    assert!(g.quota.is_some());
    // Writes stay refused.
    for m in ["research.ask", "research.toggle", "worker.stop"] {
        assert_eq!(api.dispatch(m, json!({"slug": "titanic", "question": "x", "decision_hook": "plan", "on": true, "exp": "e0001"})).await.unwrap_err().code, p::codes::NOT_ALLOWED, "{m}");
    }
    // The replay carries stage events.
    assert!(mock::load_replay(&fx).iter().any(|l| l.kind == p::kinds::EXP_STAGE));
}

// ---------- objective status, colab ----------

#[tokio::test]
async fn objective_status_lists_shared_tools_and_worker_dead_ends() {
    let t = setup(&["plain"]);
    let (w, _) = crate::objective::tests::ws_with(&t.home.join("comps").join("gq"));
    let lib = json!({"kmb": {"name": "kmb", "about": "parse .kmb circuits", "exp": "e0003", "sha256": "ab", "ts": chrono::Utc::now()}});
    crate::store::save_json(&w.root.join("lib.json"), &lib).unwrap();
    crate::ideas::add_tombstone(&w, "phase folding never cuts T-count", "measured +0%", vec!["e0004".into()], "worker").unwrap();
    crate::ideas::add_tombstone(&w, "the user said no", "avoid", vec![], "user").unwrap();
    let st: p::ObjectiveStatus = serde_json::from_value(ok(&t, "objective.status", json!({"slug": "gq"})).await).unwrap();
    assert!(st.goal_block.starts_with("GOAL BLOCK"), "{}", st.goal_block);
    assert_eq!(st.lib, vec![p::LibTool { name: "kmb".into(), about: "parse .kmb circuits".into(), exp: "e0003".into() }]);
    assert_eq!(st.dead_ends.len(), 1, "only worker tombstones: {:?}", st.dead_ends);
    assert_eq!((st.dead_ends[0].claim.as_str(), st.dead_ends[0].exp.as_str()), ("phase folding never cuts T-count", "e0004"));
    // A holdout competition has no objective status.
    assert_eq!(code(&t, "objective.status", json!({"slug": "plain"})).await, p::codes::INVALID_PARAMS);
}

fn colab_job_file(home: &Path, session: &str, phase: &str, accel: &str) {
    let j = json!({"session": session, "slug": "gq", "exp": "e0007", "mode": "full", "machine": {"accel": accel, "high_mem": false}, "phase": phase, "reserve_cu": 4.5, "rate": 1.96, "timeout_s": 3600, "created": chrono::Utc::now()});
    let d = home.join("colab").join("jobs");
    std::fs::create_dir_all(&d).unwrap();
    crate::store::save_json(&d.join(format!("{session}.json")), &j).unwrap();
}

#[tokio::test]
async fn colab_status_reads_files_only() {
    let t = setup(&[]);
    // Nothing set up: the defaults, off, nothing used.
    let s: p::ColabStatus = serde_json::from_value(ok(&t, "colab.status", json!({})).await).unwrap();
    assert!(!s.enabled && s.jobs.is_empty() && s.blocked.is_none());
    assert_eq!((s.monthly_cap_cu, s.user_reserve_cu, s.month_used_cu), (180.0, 20.0, 0.0));
    // Config, a month's ledger, one live and one stopped job, and a block.
    crate::store::save_json(&t.home.join("colab.json"), &json!({"enabled": true, "monthly_cap_cu": 100.0, "rates": {"T4": 2.0}})).unwrap();
    let now = chrono::Utc::now();
    for (kind, cu, session) in [("settle", 3.0, "a"), ("reserve", 4.5, "b")] {
        crate::store::append_jsonl(&t.home.join("colab_ledger.jsonl"), &json!({"ts": now, "kind": kind, "comp": "gq", "exp": "e1", "session": session, "machine": "T4", "cu": cu})).unwrap();
    }
    colab_job_file(&t.home, "hk-gq-e0007", "launched", "T4");
    colab_job_file(&t.home, "hk-gq-e0006", "stopped", "NONE");
    crate::store::save_json(&t.home.join("colab").join("blocked.json"), &json!({"why": "an unnamed VM appeared", "ts": now})).unwrap();
    let s: p::ColabStatus = serde_json::from_value(ok(&t, "colab.status", json!({})).await).unwrap();
    assert!(s.enabled);
    assert_eq!((s.monthly_cap_cu, s.month_used_cu), (100.0, 7.5));
    assert_eq!(s.rates.get("T4"), Some(&2.0));
    assert_eq!(s.blocked.as_deref(), Some("an unnamed VM appeared"));
    assert_eq!(s.jobs.len(), 1, "only active jobs: {:?}", s.jobs);
    assert_eq!((s.jobs[0].machine.as_str(), s.jobs[0].phase.as_str(), s.jobs[0].exp.as_str()), ("T4", "launched", "e0007"));
}

#[tokio::test]
async fn colab_set_enabled_confirms_on_and_keeps_other_fields() {
    let t = setup(&[]);
    let path = t.home.join("colab.json");
    crate::store::save_json(&path, &json!({"monthly_cap_cu": 90.0, "auto": ["T4"], "future_field": 1})).unwrap();
    // Turning it on asks first and writes nothing until confirmed.
    let e = call(&t, "colab.set_enabled", json!({"enabled": true})).await.unwrap_err();
    assert_eq!(e.code, p::codes::NEEDS_CONFIRMATION);
    assert!(e.msg.contains("90 compute units"), "{}", e.msg);
    assert!(crate::store::load_json::<Value>(&path).unwrap().get("enabled").is_none());
    let s: p::ColabStatus = serde_json::from_value(ok(&t, "colab.set_enabled", json!({"enabled": true, "confirm": true})).await).unwrap();
    assert!(s.enabled);
    let raw: Value = crate::store::load_json(&path).unwrap();
    assert_eq!((raw["enabled"].clone(), raw["monthly_cap_cu"].clone(), raw["auto"].clone(), raw["future_field"].clone()), (json!(true), json!(90.0), json!(["T4"]), json!(1)));
    // A stale revision is refused; off is one call.
    assert_eq!(code(&t, "colab.set_enabled", json!({"enabled": false, "expect_rev": "old"})).await, p::codes::STALE_REV);
    let s: p::ColabStatus = serde_json::from_value(ok(&t, "colab.set_enabled", json!({"enabled": false, "expect_rev": s.rev})).await).unwrap();
    assert!(!s.enabled);
}
