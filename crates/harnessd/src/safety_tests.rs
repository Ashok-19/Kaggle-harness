//! Tests for the readiness-audit safety fixes (docs/readiness-audit.md G02–G12, G07, G22, G23,
//! G29–G37, G50). Each workspace lives in its own temp dir; nothing reads the real harness home.

use crate::model::*;
use crate::paths::Ws;
use crate::{context, ops, store};
use serde_json::json;

fn ws_in(home: &std::path::Path, slug: &str) -> Ws {
    let ws = Ws { slug: slug.into(), root: home.join("comps").join(slug) };
    for d in [ws.split_dir(), ws.work_dir(), ws.raw_dir(), ws.jobs_dir(), ws.cards_dir(), ws.runs_dir()] {
        std::fs::create_dir_all(d).unwrap();
    }
    let comp = Comp { slug: slug.into(), competition: "comp-x".into(), metric: "accuracy".into(), id_col: "id".into(), target_cols: vec!["y".into()], approved: true, ..Default::default() };
    store::save_json(&ws.comp_json(), &comp).unwrap();
    store::save_json(&ws.state_json(), &State { phase: "explore".into(), ..Default::default() }).unwrap();
    ws
}

fn events(ws: &Ws) -> Vec<Event> {
    crate::events::read_all(ws)
}

// ---------- G06: no lost update of `paused` ----------

#[test]
fn g06_a_stale_writer_never_unpauses() {
    let d = tempfile::tempdir().unwrap();
    let ws = ws_in(d.path(), "g06");
    // A loop task loads the state, the user pauses meanwhile, the task saves its copy.
    let mut stale = context::load_state(&ws).unwrap();
    ops::set_paused(&ws, true).unwrap();
    stale.stall = 7;
    context::update_state(&ws, |s| *s = stale.clone()).unwrap();
    let st = context::load_state(&ws).unwrap();
    assert!(st.paused, "the pause survives a stale read-modify-write");
    assert_eq!(st.stall, 7, "the writer's own fields are saved");
    assert_eq!(st.pause_reason.as_deref(), Some("user"));
    // update_state is a locked read-modify-write; many concurrent ones lose nothing.
    let hs: Vec<_> = (0..8)
        .map(|_| {
            let ws = ws.clone();
            std::thread::spawn(move || {
                for _ in 0..20 {
                    context::update_state(&ws, |s| s.strategist_runs += 1).unwrap();
                }
            })
        })
        .collect();
    for h in hs {
        h.join().unwrap();
    }
    let st = context::load_state(&ws).unwrap();
    assert_eq!(st.strategist_runs, 160);
    assert!(st.paused);
}

// ---------- G04: a user pause is never undone by the login watcher ----------

#[test]
fn g04_user_pause_survives_the_auth_watcher() {
    let d = tempfile::tempdir().unwrap();
    let ws = ws_in(d.path(), "g04");
    let ap = d.path().join("auth_paused.json");
    // Auth-paused first...
    crate::serve::auth_pause(&ws, "kaggle", "401 Client Error").unwrap();
    assert_eq!(context::load_state(&ws).unwrap().pause_reason.as_deref(), Some("auth"));
    assert!(std::fs::read_to_string(&ap).unwrap().contains("g04"));
    // ... then the user pauses it: the slug leaves auth_paused.json.
    ops::set_paused(&ws, true).unwrap();
    let m: std::collections::BTreeMap<String, String> = store::load_json(&ap).unwrap();
    assert!(!m.contains_key("g04"), "{m:?}");
    // Even with a stale auth record, the watcher resumes only "auth" pauses.
    let stale: std::collections::BTreeMap<String, String> = [("g04".to_string(), "kaggle".to_string())].into_iter().collect();
    let reason = |_: &str| context::load_state(&ws).ok().filter(|s| s.paused).map(|s| s.pause_reason.unwrap_or_else(|| "user".into()));
    assert!(crate::serve::auth_resumable(&stale, true, true, reason).is_empty());
    assert!(ops::set_paused_for(&ws, false, "auth").is_err(), "an auth resume can't lift a user pause");
    assert!(context::load_state(&ws).unwrap().paused);
    // An old manual pause (no reason recorded) is a user pause too.
    let ws2 = ws_in(d.path(), "g04b");
    std::fs::write(ws2.state_json(), json!({"phase": "explore", "next_exp_seq": 1, "paused": true}).to_string()).unwrap();
    crate::serve::auth_pause(&ws2, "claude", "not logged in").unwrap();
    assert_eq!(context::load_state(&ws2).unwrap().pause_reason, None, "auth_pause leaves a user pause alone");
    let m: std::collections::BTreeMap<String, String> = store::load_json(&ap).unwrap_or_default();
    assert!(!m.contains_key("g04b"));
}

// ---------- G05: a paused competition does nothing ----------

#[tokio::test]
async fn g05_paused_tick_does_nothing_and_manual_runs_refuse() {
    let d = tempfile::tempdir().unwrap();
    let ws = ws_in(d.path(), "g05");
    ops::set_paused(&ws, true).unwrap();
    // A plan diff past its veto window and no entry check yet: nothing may run.
    ops::open_gate(&ws, "plan_diff", "p", json!({"due": now() - chrono::Duration::hours(1), "diff": {"proposed": {}}})).unwrap();
    let n_before = events(&ws).len();
    let secs = crate::daemon::tick(&ws).await.unwrap();
    assert_eq!(secs, 300);
    assert_eq!(events(&ws).len(), n_before, "no entry check, reconcile, plan apply or probe while paused");
    assert!(ops::gates(&ws).unwrap().values().all(|g| g.status == GateStatus::Open));
    assert!(context::load_state(&ws).unwrap().entry_ok.is_none());
    let e = ops::refuse_if_paused(&ws, false).unwrap_err();
    assert!(e.to_string().contains("paused"));
    assert!(ops::refuse_if_paused(&ws, true).is_ok(), "--force");
}

// ---------- G08: the hold survives a crash restart ----------

#[test]
fn g08_hold_is_persisted() {
    let d = tempfile::tempdir().unwrap();
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        use crate::serve::tests::{idle_runner, test_cfg, FakeClock};
        let sup = crate::serve::Supervisor::new(test_cfg(d.path()), idle_runner(Default::default()), std::sync::Arc::new(|_: &str, _: &str| {}), FakeClock::new());
        sup.set_hold(true);
        assert!(crate::serve::hold_path(d.path()).exists(), "a restarted service reads this and starts held");
        sup.set_hold(false);
        assert!(!crate::serve::hold_path(d.path()).exists(), "service.release removes it");
    });
}

// ---------- G10: the kill switch on every submit path ----------

#[tokio::test]
async fn g10_kill_switch_refuses_and_records() {
    let d = tempfile::tempdir().unwrap();
    assert!(ops::submit_disabled_in(d.path(), Some("1")).is_some());
    assert!(ops::submit_disabled_in(d.path(), Some("0")).is_none());
    assert!(ops::submit_disabled_in(d.path(), None).is_none());
    std::fs::write(d.path().join("no_submit"), "").unwrap();
    assert!(ops::submit_disabled_in(d.path(), None).is_some(), "$HK_HOME/no_submit");

    let ws = ws_in(d.path(), "g10");
    let mut row = crate::step::base_row_pub(&ExpMeta { exp: "e0001".into(), ..Default::default() }, ExpStatus::Scored, None);
    row.holdout = Some(0.8);
    store::append_jsonl(&ws.ledger(), &row).unwrap();
    let f = ws.jobs_dir().join("e0001/full/out/submission.csv");
    std::fs::create_dir_all(f.parent().unwrap()).unwrap();
    std::fs::write(&f, "id,y\n1,0\n").unwrap();
    ops::NO_SUBMIT_TEST.with(|c| c.set(true));
    // A user-approved file submission.
    let g = ops::submit_request(&ws, "e0001").unwrap();
    let e = ops::gate_decide(&ws, &g, true).await.unwrap_err();
    assert!(ops::is_refused(&e), "{e:#}");
    assert_eq!(ops::gates(&ws).unwrap()[&g].status, GateStatus::Open, "a refused submit leaves the gate open");
    // Finals.
    let fg = ops::open_gate(&ws, "final_pick", "finals", json!({"picks": ["e0001"]})).unwrap();
    let e = ops::gate_decide(&ws, &fg, true).await.unwrap_err();
    assert!(ops::is_refused(&e), "{e:#}");
    ops::NO_SUBMIT_TEST.with(|c| c.set(false));
    let ev = events(&ws);
    assert_eq!(ev.iter().filter(|e| e.kind == "submit_refused").count(), 2, "recorded");
    assert!(!ev.iter().any(|e| e.kind == "submit_failed"), "not counted as a failure");
    assert!(!ws.root.join("submissions.jsonl").exists(), "nothing reached Kaggle");
}

// ---------- G02: finals are always gated ----------

#[tokio::test]
async fn g02_finals_ping_and_escalate_but_never_submit() {
    use chrono::Duration as D;
    let fd = now() + D::hours(30);
    // The schedule: from T-24h every 6 h, hourly in the last 6 h, never after the deadline.
    assert!(!crate::daemon::final_ping_due(fd, &[], fd - D::hours(25)));
    assert!(crate::daemon::final_ping_due(fd, &[], fd - D::hours(24)));
    let p1 = fd - D::hours(24);
    assert!(!crate::daemon::final_ping_due(fd, &[p1], fd - D::hours(20)));
    assert!(crate::daemon::final_ping_due(fd, &[p1], fd - D::hours(18)));
    let p6 = fd - D::hours(6);
    assert!(!crate::daemon::final_ping_due(fd, &[p6], fd - D::minutes(330)));
    assert!(crate::daemon::final_ping_due(fd, &[p6], fd - D::hours(5)), "hourly in the last 6 h");
    assert!(!crate::daemon::final_ping_due(fd, &[], fd + D::minutes(1)));

    let d = tempfile::tempdir().unwrap();
    let ws = ws_in(d.path(), "g02");
    let mut comp = ops::load_comp(&ws).unwrap();
    let fd = now() + D::hours(10);
    comp.final_deadline = Some(fd.to_rfc3339());
    store::save_json(&ws.comp_json(), &comp).unwrap();
    let g = ops::open_gate(&ws, "final_pick", "finals", json!({"picks": ["e0001", "e0002"], "due": fd})).unwrap();
    context::update_state(&ws, |s| s.final_gate = Some(g.clone())).unwrap();
    // Inside T-24h with the gate open: a reminder, no submission.
    crate::daemon::final_pick(&ws, &comp, fd).await.unwrap();
    crate::daemon::final_pick(&ws, &comp, fd).await.unwrap();
    assert_eq!(context::load_state(&ws).unwrap().final_pings.len(), 1, "one ping per interval");
    assert_eq!(events(&ws).iter().filter(|e| e.kind == "final_pick_reminder").count(), 1);
    assert_eq!(ops::gates(&ws).unwrap()[&g].status, GateStatus::Open);
    assert!(!ws.root.join("submissions.jsonl").exists());
    // The deadline passes unanswered: closed, recorded, nothing submitted.
    crate::daemon::finals_expired(&ws).unwrap();
    assert_eq!(ops::gates(&ws).unwrap()[&g].status, GateStatus::Rejected);
    assert!(events(&ws).iter().any(|e| e.kind == "finals_unanswered"));
    assert!(!ws.root.join("submissions.jsonl").exists());
    crate::daemon::finals_expired(&ws).unwrap();
    assert_eq!(events(&ws).iter().filter(|e| e.kind == "finals_unanswered").count(), 1, "once");
}

// ---------- G03: code-competition packages follow the file policy ----------

#[test]
fn g03_package_submit_policy() {
    use crate::package::{submit_auth, PkgJob, SubmitAuth};
    let mut comp = Comp { daily_submission_cap: 5, ..Default::default() };
    let auto = PkgJob { exp: "e1".into(), via: "auto".into(), ..Default::default() };
    assert_eq!(submit_auth(&auto, &comp, 0, 1, 0), SubmitAuth::Auto, "an LB probe within the auto budget self-approves");
    assert!(matches!(submit_auth(&auto, &comp, 4, 1, 0), SubmitAuth::NeedsGate(_)), "over cap minus reserve: a gate");
    // A per-day probe limit caps automatic probes below cap minus reserve.
    comp.autonomy.max_probes_per_day = Some(1);
    assert!(matches!(submit_auth(&auto, &comp, 1, 1, 1), SubmitAuth::NeedsGate(ref w) if w.contains("probe limit")), "probe limit reached: a gate");
    assert_eq!(submit_auth(&auto, &comp, 1, 1, 0), SubmitAuth::Auto, "under the probe limit and the budget");
    comp.autonomy.max_probes_per_day = None;
    comp.autonomy.auto_lb_probe = false;
    assert!(matches!(submit_auth(&auto, &comp, 0, 1, 0), SubmitAuth::NeedsGate(_)), "probes off: a gate");
    let user = PkgJob { exp: "e1".into(), via: "user".into(), ..Default::default() };
    assert!(matches!(submit_auth(&user, &comp, 0, 1, 0), SubmitAuth::NeedsGate(_)), "anything else: a gate");
    let approved = PkgJob { approved: true, ..user };
    assert_eq!(submit_auth(&approved, &comp, 0, 1, 0), SubmitAuth::User);
}

// ---------- G12: gate ids never collide ----------

#[test]
fn g12_concurrent_gates_get_distinct_ids() {
    let d = tempfile::tempdir().unwrap();
    let ws = ws_in(d.path(), "g12");
    let hs: Vec<_> = (0..6)
        .map(|i| {
            let ws = ws.clone();
            std::thread::spawn(move || (0..5).map(|j| ops::open_gate(&ws, "ping", &format!("{i}-{j}"), json!({})).unwrap()).collect::<Vec<_>>())
        })
        .collect();
    let mut ids: Vec<String> = hs.into_iter().flat_map(|h| h.join().unwrap()).collect();
    ids.sort();
    let n = ids.len();
    ids.dedup();
    assert_eq!(ids.len(), n, "no duplicate gate ids");
    assert_eq!(ops::gates(&ws).unwrap().len(), 30);
    assert_eq!(ops::next_gate_id(&ops::gates(&ws).unwrap()), "g031");
}

// ---------- G07: zero extra spend ----------

#[test]
fn g07_overage_stops_all_dispatch() {
    let ev = |using: bool, status: &str, over: &str| json!({"type": "rate_limit_event", "rate_limit_info": {"status": status, "overageStatus": over, "isUsingOverage": using}});
    assert!(!crate::usage::overage_billing(&ev(false, "allowed", "rejected")), "the spike's normal reading");
    assert!(crate::usage::overage_billing(&ev(true, "allowed", "allowed")));
    assert!(crate::usage::overage_billing(&ev(false, "rejected", "allowed")), "plan limit hit, overage lets it through: billed");
    assert!(!crate::usage::overage_billing(&ev(false, "rejected", "rejected")), "limit hit, no overage: not billed (G23 instead)");
    let d = tempfile::tempdir().unwrap();
    assert!(crate::usage::governor_wait_in(d.path(), None, now()).is_none());
    assert!(crate::usage::overage_stop_in(d.path(), "experimenter", &ev(true, "allowed", "allowed")));
    assert!(!crate::usage::overage_stop_in(d.path(), "experimenter", &ev(true, "allowed", "allowed")), "recorded once");
    let (_, why) = crate::usage::governor_wait_in(d.path(), None, now()).expect("dispatch stopped");
    assert!(why.contains("overage"), "{why}");
    let log: Vec<serde_json::Value> = store::read_jsonl(&d.path().join("usage_events.jsonl")).unwrap();
    assert_eq!(log.len(), 1);
    assert_eq!(log[0]["kind"], "overage_stop");
}

// ---------- G22/G23: account-wide readings; the usage limit requeues ----------

#[test]
fn g22_newest_reading_wins_account_wide() {
    let d = tempfile::tempdir().unwrap();
    let t = now();
    let rl = |u: f64| RateLimit { status: "allowed".into(), five_hour: Some(u), seven_day: Some(u), resets_at: None, seven_day_resets_at: None };
    crate::usage::save_reading_in(d.path(), &rl(0.5), "lane", t).unwrap();
    crate::usage::save_reading_in(d.path(), &rl(0.2), "kickoff", t - chrono::Duration::minutes(5)).unwrap();
    let r = crate::usage::load_reading_in(d.path()).unwrap();
    assert_eq!((r.rate.five_hour, r.source.as_str()), (Some(0.5), "lane"), "an older reading never overwrites a newer one");
    // A reading over the share makes every caller wait, whichever workspace it came from.
    store::save_json(&d.path().join("usage.json"), &crate::usage::UsageCfg { seven_day_share: 0.3, ..Default::default() }).unwrap();
    crate::usage::save_reading_in(d.path(), &rl(0.9), "experimenter", t + chrono::Duration::seconds(1)).unwrap();
    assert!(crate::usage::governor_wait_in(d.path(), None, now()).is_some());
}

#[test]
fn g23_usage_limit_is_detected_and_requeues_without_a_row() {
    let rl = RateLimit { status: "rejected".into(), five_hour: Some(1.0), seven_day: Some(0.6), resets_at: Some(now().timestamp() + 3600), seven_day_resets_at: None };
    assert!(crate::usage::limit_reached(&rl));
    assert!(crate::usage::limit_text("Claude AI usage limit reached|1764000000"));
    assert!(crate::usage::limit_text("5-hour limit reached ∙ resets 3am"));
    assert!(!crate::usage::limit_text("SyntaxError: invalid syntax"));
    let d = tempfile::tempdir().unwrap();
    store::save_json(&d.path().join("usage_reading.json"), &crate::usage::Reading { ts: now(), rate: rl, source: "experimenter".into() }).unwrap();
    let (secs, why) = crate::usage::governor_wait_in(d.path(), None, now()).unwrap();
    assert!(why.contains("limit") && secs >= 30, "{why}");

    let ws = ws_in(d.path(), "g23");
    let idea = crate::ideas::add(&ws, IdeaDraft { text: "add the cabin deck letter as a feature".into(), mechanism: "deck correlates with class and survival".into(), test: "holdout accuracy gain > 0.005".into(), ..Default::default() }, IdeaSource::User).unwrap().unwrap();
    crate::ideas::set_status(&ws, &idea.id, IdeaStatus::Running, Some("e0001"), None).unwrap();
    let mut lane = crate::lanes::Lane { exp: "e0001".into(), idea_id: Some(idea.id.clone()), ..Default::default() };
    crate::lanes::requeue_interrupted(&ws, &mut lane, "stopped by the Claude usage limit (usage_stop)").unwrap();
    assert!(!lane.in_flight());
    assert_eq!(crate::ideas::get(&ws, &idea.id).unwrap().unwrap().status, IdeaStatus::Queued, "not burned");
    assert!(store::read_jsonl::<LedgerRow>(&ws.ledger()).unwrap().is_empty(), "no WorkerFailed row");
    assert!(events(&ws).iter().any(|e| e.kind == "exp_interrupted"));
}

// ---------- G37: schema version ----------

#[test]
fn g37_a_newer_schema_is_refused() {
    let d = tempfile::tempdir().unwrap();
    let ws = ws_in(d.path(), "g37");
    context::update_state(&ws, |_| ()).unwrap();
    assert_eq!(context::load_state(&ws).unwrap().schema, STATE_SCHEMA, "saved with this build's schema");
    std::fs::write(ws.state_json(), json!({"phase": "explore", "next_exp_seq": 1, "split_sha": null, "champion": null, "schema": STATE_SCHEMA + 1}).to_string()).unwrap();
    assert!(context::load_state(&ws).unwrap_err().to_string().contains("newer hk"));
    assert_eq!(crate::serve::newer_schema(d.path()).len(), 1, "hk serve refuses to start (exit 78)");
}

// ---------- G29/G30/G36: smaller long-run fixes ----------

#[test]
fn g29_memory_is_lowered_only_to_current_use_plus_margin() {
    let gb = 1024.0 * 1024.0 * 1024.0;
    use crate::limits::soft_mem_gb;
    assert_eq!(soft_mem_gb(2.0, 4.0, Some((1.0 * gb) as u64)), 2.0, "use well under the new cap: lowered fully");
    let held = soft_mem_gb(2.0, 4.0, Some((3.0 * gb) as u64));
    assert!(held > 3.2 && held < 3.3, "held at use + 256 MB: {held}");
    assert_eq!(soft_mem_gb(2.0, 4.0, Some((5.0 * gb) as u64)), 4.0, "never above the old cap");
    assert_eq!(soft_mem_gb(6.0, 4.0, Some((3.0 * gb) as u64)), 6.0, "raising is immediate");
}

#[test]
fn g30_a_reused_pid_is_not_the_owner() {
    let me = std::process::id();
    let start = crate::paths::proc_start(me).unwrap();
    assert!(crate::paths::pid_alive_since(me, Some(start)));
    assert!(!crate::paths::pid_alive_since(me, Some(start + 1)), "same pid, other start time: another process");
    assert!(crate::paths::pid_alive_since(me, None), "old records without a start time");
    assert!(!crate::paths::pid_alive_since(0, None));
}

#[test]
fn g36_outbox_is_capped_and_dead_sockets_are_noticed() {
    use crate::slackfmt::{Level, Msg};
    let mut o = crate::slackout::Outbox::default();
    let t = now();
    for i in 0..(crate::slackout::OUTBOX_CAP + 50) {
        o.push(Msg::new(Some(if i % 2 == 0 { "a" } else { "b" }), Level::Post, format!("post {i}")), t);
    }
    o.push(Msg::new(Some("a"), Level::Ping, "a ping".to_string()), t);
    assert!(o.len() <= crate::slackout::OUTBOX_CAP, "{}", o.len());
    let out = o.take_due(t + chrono::Duration::minutes(5), false, true);
    assert!(out.iter().any(|m| m.level == Level::Ping), "pings are never folded away");
    let d = std::time::Duration::from_secs(30);
    assert!(!crate::socket::read_timed_out(std::time::Duration::from_secs(59), d));
    assert!(crate::socket::read_timed_out(std::time::Duration::from_secs(61), d));
}

// ---------- G26/G33/G34: crash recovery ----------

#[test]
fn g26_kickoffs_left_working_are_resumable() {
    use crate::kickoff::{resume_kind, Stage};
    let mut st: crate::kickoff::KState = serde_json::from_value(json!({"slug": "k", "competition": "c", "user_text": "", "stage": "interview", "round": 1, "max_rounds": 5, "questions": [], "answers": [], "candidates": [], "coverage": {}, "converged": false, "go": false, "updated": now()})).unwrap();
    assert_eq!(resume_kind(&st), Some("interview round"), "a round with no questions: it was being generated");
    st.stage = Stage::Drafting;
    assert_eq!(resume_kind(&st), Some("draft"));
    st.stage = Stage::Draft;
    assert_eq!(resume_kind(&st), None, "waiting on the user, not on the service");
}

#[test]
fn g34_lost_undo_windows_are_reported_once() {
    let d = tempfile::tempdir().unwrap();
    let ws = ws_in(d.path(), "g34");
    let g = ops::open_gate(&ws, "submit", "probe", json!({})).unwrap();
    let g2 = ops::open_gate(&ws, "submit", "probe 2", json!({})).unwrap();
    ops::event(&ws, "decision_pending", json!({"gate": g, "via": "via app"})).unwrap();
    ops::event(&ws, "decision_pending", json!({"gate": g2, "via": "via app"})).unwrap();
    ops::event(&ws, "decision_via", json!({"gate": g2, "via": "via app (undone)", "status": "approval undone"})).unwrap();
    let lost = crate::serve::lost_undo_windows(d.path());
    assert_eq!(lost, vec![("g34".to_string(), g.clone())], "only the window that never settled");
    assert!(crate::serve::lost_undo_windows(d.path()).is_empty(), "told once");
}

// ---------- G50: an isolated second service ----------

#[test]
fn g50_instance_units_are_isolated() {
    assert!(crate::paths::valid_instance("e2e"));
    assert!(!crate::paths::valid_instance("E2E") && !crate::paths::valid_instance("a/b") && !crate::paths::valid_instance(""));
    let h = std::path::Path::new("/home/u");
    assert_eq!(crate::paths::instance_home(h, Some("e2e")), h.join(".local/share/kaggle-harness-e2e"));
    assert_eq!(crate::paths::instance_home(h, None), h.join(".local/share/kaggle-harness"));
    let p = crate::service::unit_params(Some("e2e".into()), None, None, None);
    let u = crate::service::hk_unit(&p);
    assert!(!u.contains("[Install]") && !u.contains("WantedBy"), "never enabled: {u}");
    assert!(u.contains("OnFailure=hk-e2e-alert.service"), "{u}");
    assert!(u.contains("Environment=HK_INSTANCE=e2e"), "{u}");
    assert!(u.contains("Environment=HK_NO_SUBMIT=1"), "an instance never submits unless asked: {u}");
    assert!(u.contains("HK_HOME=") && u.contains("kaggle-harness-e2e"), "its own home: {u}");
    assert!(u.contains("ExecStart=") && u.contains(".local/bin/hk-e2e serve"), "its own binary link, never the real ~/.local/bin/hk: {u}");
    // Even when the installing shell points HK_HOME at the real home.
    let real = crate::paths::instance_home(&crate::paths::home_dir(), None).to_string_lossy().to_string();
    let p2 = crate::service::unit_params(Some("e2e".into()), Some(real), None, None);
    assert!(p2.hk_home.as_deref().unwrap().ends_with("kaggle-harness-e2e"));
    assert!(crate::service::unit_params(Some("e2e".into()), None, Some("0".into()), None).extra_env.is_empty(), "HK_NO_SUBMIT=0 opts out");
    assert!(u.contains("stop 'hkx-e2e-*.scope'") && !u.contains("'hk-*.scope'"), "never stops the real service's workers: {u}");
    let a = crate::service::alert_unit(&p);
    assert!(a.contains("hk-e2e.service") && a.contains("HK_INSTANCE=e2e"), "{a}");
    // The default instance is unchanged.
    let d = crate::service::hk_unit(&crate::service::unit_params(None, None, None, None));
    assert!(d.contains("OnFailure=hk-alert.service") && d.contains("stop 'hk-*.scope'") && !d.contains("HK_INSTANCE"));
    // Worker scopes of the two never match each other's patterns.
    assert!(crate::paths::is_any_worker_scope("hkx-e2e-experimenter-abc.scope") && crate::paths::is_any_worker_scope("hk-experimenter-abc.scope"));
}

/// An automatic probe that could not submit is handed to the user: no "[auto]", no `via:
/// auto`, so approving it later is a user submission and not one of the day's auto probes.
#[test]
fn auto_probe_fallback_is_a_user_gate() {
    let d = tempfile::tempdir().unwrap();
    let ws = ws_in(d.path(), "fallback");
    let id = ops::open_gate(&ws, "submit", "LB probe e0008 (holdout 0.79) [auto]", json!({"exp": "e0008", "via": "auto"})).unwrap();
    ops::hand_to_user(&ws, &id, "HK_NO_SUBMIT is set").unwrap();
    let g = ops::gates(&ws).unwrap()[&id].clone();
    assert_eq!(g.status, GateStatus::Open);
    assert_eq!(g.summary, "LB probe e0008 (holdout 0.79)");
    assert!(g.data.get("via").is_none() && g.data["auto_fallback"] == "HK_NO_SUBMIT is set");
    ops::decide(&ws, &g, GateStatus::Approved, g.data.clone()).unwrap();
    assert_eq!(ops::auto_probes_today(&ws).unwrap(), 0, "a user-approved fallback is not an auto probe");
}

/// The late window: the reserve opens to automatic probes from `reserve_opens_utc_hour` until
/// the daily reset, so held-back slots are not lost; the last two days keep 2 for the finals.
#[test]
fn reserve_opens_in_the_late_window() {
    use chrono::TimeZone;
    let at = |h: u32| chrono::Utc.with_ymd_and_hms(2026, 12, 1, h, 0, 0).unwrap();
    let mut comp = Comp { daily_submission_cap: 5, ..Default::default() };
    comp.autonomy.submission_reserve = 2;
    assert_eq!(ops::auto_reserve(&comp, at(21)), 2, "no window: the reserve is the user's all day");
    comp.autonomy.reserve_opens_utc_hour = Some(20);
    assert_eq!(ops::auto_reserve(&comp, at(10)), 2);
    assert!(ops::budget_allows(5, ops::auto_reserve(&comp, at(10)), 3, 1, true) == false, "3 used in the day: the 4th waits");
    assert_eq!(ops::auto_reserve(&comp, at(20)), 0);
    assert!(ops::budget_allows(5, ops::auto_reserve(&comp, at(21)), 3, 1, true), "late: the reserve opens");
    assert!(!ops::budget_allows(5, ops::auto_reserve(&comp, at(23)), 5, 1, true), "never over the cap");
    comp.final_deadline = Some("2026-12-02".into());
    assert_eq!(ops::auto_reserve(&comp, at(21)), 2, "the last two days keep 2 for the finals");
}

// ---------- local is light and the adaptive layer (docs/adaptive-compute.md) ----------

/// The harnessd sources (non-test parts), for grep-style invariants.
fn sources() -> Vec<(String, String)> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut out = vec![];
    let mut stack = vec![root.clone()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().map(|x| x == "rs").unwrap_or(false) {
                let name = p.strip_prefix(&root).unwrap().to_string_lossy().to_string();
                let text = std::fs::read_to_string(&p).unwrap();
                // Everything from the first test module on is test code.
                let body = text.split("#[cfg(test)]").next().unwrap_or("").to_string();
                out.push((name, body));
            }
        }
    }
    out
}

#[test]
fn f1_scopes_continue_after_a_child_oom_and_live_in_the_slice() {
    let l = crate::limits::Limits::default();
    assert!(crate::limits::scope_props(&l).contains(&"OOMPolicy=continue".to_string()), "F1");
    let (_, a) = crate::limits::wrap("hk-x.scope", &l, "bwrap", &[]);
    let j = a.join(" ");
    assert!(j.contains("--slice=") && j.contains("choom -n 1000"), "{j}");
    let (_, a) = crate::limits::wrap_job_scoped(crate::limits::JobClass::Assemble, &crate::limits::LocalBudget::default(), "python3", &[], true).unwrap();
    let j = a.join(" ");
    assert!(j.contains("--slice=") && j.contains("choom -n 1000") && j.contains("OOMPolicy=continue") && j.contains("RuntimeMaxSec="), "{j}");
}

#[test]
fn every_python_spawn_goes_through_the_limits() {
    // A python3 process outside tests is started by limits::job_command / wrap only.
    for (name, body) in sources() {
        // py.rs: the one-time Python 3.13 setup (`hk py setup`, user-initiated) is exempt.
        if name == "py.rs" {
            continue;
        }
        for (i, line) in body.lines().enumerate() {
            let l = line.trim_start();
            if l.starts_with("//") {
                continue;
            }
            for bad in ["Command::new(\"python3\")", "Command::new(\"python\")", "Command::new(\"bwrap\")", "Command::new(&py)", "Command::new(py)"] {
                assert!(!l.contains(bad), "{name}:{}: `{bad}` outside limits (use limits::job_command): {line}", i + 1);
            }
        }
    }
}

#[test]
fn no_local_verification_remains() {
    // The desktop verify path is gone; `run_tool` refuses verify/extract before spawning.
    for (name, body) in sources() {
        assert!(!body.contains("fn verify_desktop") && !body.contains("verify_desktop("), "{name} still verifies on the desktop");
        assert!(!body.contains("HK_OBJ_NO_SCOPE"), "{name}: no unscoped local verify switch");
        assert!(!body.contains("fn desktop_workers"), "{name}");
    }
    assert!(crate::limits::JobClass::of_tool("verify").unwrap().never_local());
    assert!(crate::limits::JobClass::of_tool("extract").unwrap().never_local());
}

#[test]
fn the_kaggle_cli_always_runs_under_rlimit_fsize() {
    let kj = sources().into_iter().find(|(n, _)| n == "kjobs.rs").unwrap().1;
    let once = kj.split("async fn exec_once").nth(1).unwrap();
    let once = &once[..once.find("\n    }\n").unwrap()];
    assert!(once.contains("Command::new(\"prlimit\")") && once.contains("--fsize="), "exec_once must wrap the CLI in prlimit --fsize");
}

// ---------- autonomy: "leave it stopped" answers pause with a reason; help gates act ----------

#[tokio::test]
async fn rejecting_a_help_gate_pauses_with_its_reason() {
    let d = tempfile::tempdir().unwrap();
    for (kind, reason) in [("adapter_help", "adapter_rejected"), ("loop_error", "loop_error"), ("data_kernel_help", "data_kernel_rejected"), ("kernel_private", "kernel_private")] {
        let ws = ws_in(d.path(), &kind.replace('_', "-"));
        let id = ops::open_gate(&ws, kind, "s", json!({"round": "r"})).unwrap();
        ops::gate_decide(&ws, &id, false).await.unwrap();
        let st = context::load_state(&ws).unwrap();
        assert!(st.paused, "{kind}");
        assert_eq!(st.pause_reason.as_deref(), Some(reason));
    }
    assert_eq!(ops::reject_pause_reason("submit"), None, "an ordinary rejection pauses nothing");
}

#[tokio::test]
async fn approving_help_gates_does_what_they_say() {
    let d = tempfile::tempdir().unwrap();
    let ws = ws_in(d.path(), "help");
    // The data kernel: a new round of tries.
    let rec = crate::isolate::DataKernel { status: "failed".into(), failures: 2, rounds: 2, failed_at: Some(now()), ..Default::default() };
    store::save_json(&ws.split_dir().join("data_kernel.json"), &rec).unwrap();
    let id = ops::open_gate(&ws, "data_kernel_help", "s", json!({})).unwrap();
    ops::gate_decide(&ws, &id, true).await.unwrap();
    let rec = crate::isolate::load(&ws).unwrap();
    assert_eq!((rec.rounds, rec.failures, rec.status.as_str()), (0, 0, ""));
    // A colab_run gate is approvable (it used to be an unknown kind).
    let id = ops::open_gate(&ws, "colab_run", "s", json!({"exp": "e0001"})).unwrap();
    ops::gate_decide(&ws, &id, true).await.unwrap();
    assert_eq!(ops::gates(&ws).unwrap()[&id].status, GateStatus::Approved);
    assert!(!context::load_state(&ws).unwrap().paused);
}
