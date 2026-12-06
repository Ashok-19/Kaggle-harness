//! Serde round trips for every request, response and event type.

use super::*;
use serde::de::DeserializeOwned;
use serde_json::json;

fn rt<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(v: T) {
    let s = serde_json::to_string(&v).unwrap();
    let back: T = serde_json::from_str(&s).unwrap_or_else(|e| panic!("{}: {e}\n{s}", std::any::type_name::<T>()));
    assert_eq!(back, v, "{}", std::any::type_name::<T>());
}

/// A value parsed from JSON survives a round trip (and keeps unknown fields).
fn rt_json<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(v: Value) -> T {
    let t: T = serde_json::from_value(v.clone()).unwrap_or_else(|e| panic!("{}: {e}\n{v}", std::any::type_name::<T>()));
    rt(t.clone_via_json());
    t
}

trait CloneViaJson: Sized {
    fn clone_via_json(&self) -> Self;
}
impl<T: Serialize + DeserializeOwned> CloneViaJson for T {
    fn clone_via_json(&self) -> Self {
        serde_json::from_value(serde_json::to_value(self).unwrap()).unwrap()
    }
}

fn m() -> Mutation {
    Mutation { expect_rev: Some("ab12".into()), confirm: true }
}

fn limits() -> Limits {
    Limits { cpus: 4.0, memory_gb: 4.0, gpu: true, gpu_mem_mb: Some(3072), tasks: 512, work_disk_gb: 2.0, tmp_mb: 1024 }
}

#[test]
fn method_table_is_consistent() {
    let mut names: Vec<&str> = METHODS.iter().map(|(m, _)| *m).collect();
    let n = names.len();
    names.sort();
    names.dedup();
    assert_eq!(names.len(), n, "duplicate method names");
    assert_eq!(class_of(methods::EVENTS_SUBSCRIBE), Some(MethodClass::Stream));
    assert_eq!(class_of(methods::ACT_STEP), Some(MethodClass::Dispatch));
    assert_eq!(class_of(methods::LEDGER_QUERY), Some(MethodClass::Read));
    assert_eq!(class_of("nope"), None);
    assert_eq!(methods::canonical("kickoff.state"), methods::KICKOFF_GET);
    for (a, c) in methods::ALIASES {
        assert!(class_of(c).is_some(), "{a} → {c}");
    }
}

#[test]
fn envelope_round_trips() {
    rt(Request::new(7, methods::STATUS, json!({})));
    rt(Response::ok(json!(1), json!({"ok": true})));
    rt(Response::err(json!(2), codes::NEEDS_CONFIRMATION, "raise?", Some(serde_json::to_value(Confirmation { summary: "Raise share".into(), before: json!(0.5), after: json!(0.8) }).unwrap())));
    rt(Notification { jsonrpc: "2.0".into(), method: "event".into(), params: Event { seq: 3, ts: "2026-11-29T00:00:00Z".into(), topic: topics::GATE.into(), kind: kinds::GATE_OPENED.into(), slug: Some("titanic".into()), data: json!({"id": "g001"}) } });
    rt(Confirmation { summary: "x".into(), before: json!({"a": 1}), after: json!({"a": 2}) });
    rt(StaleRev { current_rev: "ff".into() });
    rt(m());
    rt(Ok_ { ok: true, rev: Some("1".into()) });
    rt(Slug { slug: "t".into() });
    rt(SlugOpt { slug: None });
    // A request without jsonrpc/id/params still parses.
    let r: Request = serde_json::from_str(r#"{"method":"status"}"#).unwrap();
    assert_eq!(r.method, "status");
    // Codes are distinct.
    let cs = [codes::PARSE_ERROR, codes::INVALID_REQUEST, codes::METHOD_NOT_FOUND, codes::INVALID_PARAMS, codes::FAILED, codes::REFUSED, codes::STALE_REV, codes::NEEDS_CONFIRMATION, codes::NOT_ALLOWED, codes::NOT_FOUND, codes::PROTO_MISMATCH, codes::BUSY];
    let mut v = cs.to_vec();
    v.sort();
    v.dedup();
    assert_eq!(v.len(), cs.len());
}

#[test]
fn events_and_stream_round_trip() {
    rt(SubscribeParams { topics: vec!["gate".into(), "transcript".into()], slugs: vec!["titanic".into()], since_seq: Some(41) });
    rt(SubscribeParams::default());
    rt(Subscribed { subscribed: true, seq: 9, replayed: 2, queue: 512 });
    rt(Resync { reason: "queue overflow".into(), last_seq: 77 });
    rt(TranscriptEvent { run: "e0002/r0".into(), next_offset: 900, items: vec![TranscriptItem { id: "0:0".into(), offset: 0, ts: None, body: ItemBody::Text { role: "assistant".into(), text: "hi".into() } }], stats: None });
    rt(TranscriptEvent { run: "r".into(), next_offset: 9, items: vec![], stats: Some(RunStats { model: "claude-opus-5-5".into(), pulse: Some(Pulse { kind: "thinking".into(), tokens: Some(21000), ..Default::default() }), ..Default::default() }) });
    assert!(topics::ALL.contains(&topics::STREAM));
}

#[test]
fn service_types_round_trip() {
    rt(HelloParams { proto: PROTO, version: "0.1.0".into(), exe: Some("/x/hk".into()), client: Some("app".into()) });
    rt(Hello { proto: PROTO, version: "0.1.0".into(), exe: None, pid: 1, same_build: true, mode: ServiceMode::Mock, held: true, capabilities: vec!["status".into()], build: Some("abc123 2026-11-29T00:00:00Z".into()), instance: Some("e2e".into()), home: None });
    rt(PresenceParams { focused: true });
    rt(Presence { holding: true, held: 2, last_focused: Some("2026-11-29T00:00:00Z".into()), away_only: true });
    rt(LogsTailParams { lines: Some(10), grep: None });
    rt(LogsTail { path: "/h/logs/hk.log".into(), lines: vec!["x".into()] });
    rt(ServiceStatus { version: "0.1.0".into(), pid: 4, loops: vec![LoopStatus { slug: "t".into(), state: "running".into(), ..Default::default() }], doctor: vec![DoctorCheck { name: "bwrap".into(), level: "warn".into(), detail: "x".into() }], ..Default::default() });
    rt(DrainParams { grace_s: Some(5), cancel: false });
    rt(DoctorParams { repin: true, long: LongOpts { wait: true } });
    rt(DoctorResult { checks: vec![], ok: true, text: "ok".into() });
    rt(FocusParams { focused: true });
    rt(OpStarted { op_id: "op-1".into() });
    rt(OpId { op_id: "op-1".into() });
    rt(OpInfo { op_id: "op-1".into(), method: methods::ACT_STEP.into(), slug: Some("t".into()), state: OpState::Failed, started: "t0".into(), finished: Some("t1".into()), progress: vec!["started".into()], result: None, error: Some("boom".into()) });
    rt(OpList { ops: vec![] });
}

#[test]
fn comp_types_round_trip() {
    let meta = CompMeta { display_name: Some("Titanic".into()), pinned: true, order: Some(2), archived: false, muted: true, snooze_until: Some("2026-11-29T12:00:00Z".into()), notes: "n".into(), last_seen: Some(LastSeen { ts: "t".into(), seq: 4, ledger_len: 6, best: Some(0.8) }) };
    rt(meta.clone());
    rt(CompMeta::default());
    let s = CompSummary {
        slug: "titanic".into(),
        name: "Titanic".into(),
        competition: "titanic".into(),
        activity: "paused".into(),
        broken: None,
        running: false,
        approved: true,
        phase: "explore".into(),
        metric: "accuracy".into(),
        direction: "max".into(),
        scorer: "holdout".into(),
        deadline: None,
        champion: Some(ChampionView { exp: "e0004".into(), holdout: 0.83, lb: Some(0.78) }),
        top3_lb: Some(1.0),
        experiments: 6,
        open_gates: 1,
        errors_24h: 0,
        veto_due: Some("t".into()),
        kickoff_stage: None,
        meta: meta.clone(),
        since: SinceSeen { seen_at: None, runs: 3, cv_delta: Some(0.0041), gates_waiting: 1, errors: 0, line: "3 runs · +0.0041 CV · 1 gate waiting".into() },
        rev: "r".into(),
        oldest_gate: Some("2026-11-28T00:00:00Z".into()),
        pause_reason: Some("user".into()),
        auth_which: None,
    };
    rt(s.clone());
    rt(CompListParams { include_archived: true });
    rt(CompList { comps: vec![s.clone()], activity: [("titanic".to_string(), json!("paused"))].into(), running: vec![], order_rev: "ab".into() });
    rt(CompDetail { summary: s, comp: json!({"slug": "titanic"}), state: json!({}), plan: Plan::default(), mission_md: "#".into(), goal_block: "G".into(), revs: Revs::default() });
    rt(PauseParams { slug: None, all: true, m: m() });
    rt(PauseResult { ok: true, paused: true, slugs: vec!["a".into()] });
    let settings = CompSettings { target: Some("top-3".into()), daily_submission_cap: Some(5), submission_reserve: Some(1), auto_lb_probe: Some(false), public_code_policy: Some("ideas_only".into()), roles: [("strategist".to_string(), RolePatch { model: Some("opus".into()), effort: None, max_turns: Some(30), ..Default::default() })].into(), ..Default::default() };
    rt(SettingsSetParams { slug: "t".into(), settings: settings.clone(), m: m() });
    let src = AllowedSource { reference: "user/ds".into(), kind: "dataset".into(), licence: "CC0".into(), note: String::new() };
    rt(SettingsView { slug: "t".into(), settings, allowed_sources: vec![src.clone()], rev: "1".into(), role_rows: vec![] });
    rt(AllowParams { slug: "t".into(), source: src, remove: false, m: m() });
    rt(MetaParams { slug: "t".into(), text: Some("Titanic".into()), on: Some(true), order: Some(-1), until: None, for_s: Some(3600), seq: Some(5), m: m() });
    rt(MetaView { slug: "t".into(), meta, rev: "x".into() });
    let c: CompCreateParams = rt_json(json!({"slug": "t", "competition": "titanic", "metric": "accuracy", "direction": "max", "task": "binary", "id_col": "PassengerId", "target_cols": ["Survived"], "holdout_frac": 0.25, "wait": true}));
    assert_eq!(c.scorer, "holdout");
    assert_eq!(c.extra["holdout_frac"], 0.25);
    assert!(c.wait);
}

#[test]
fn gate_and_plan_types_round_trip() {
    let g = GateView { slug: "t".into(), id: "g001".into(), kind: "submit".into(), status: "open".into(), ts: "t".into(), summary: "LB probe".into(), data: json!({"exp": "e1"}), irreversible: true, due: None, decided_via: Some("via app".into()), pending: Some(PendingUndo { token: "u1".into(), until: "t".into(), decision: "approve".into(), deferred: true }), rev: "r".into() };
    rt(g.clone());
    rt(GateListParams { slug: None, all: true });
    rt(GateList { gates: vec![g.clone()] });
    rt(GateDecideParams { slug: "t".into(), id: "g001".into(), via: None, m: m() });
    rt(GateDecided { ok: true, gate: g, undo_token: Some("u1".into()), undo_until: Some("t".into()), deferred: true });
    rt(UndoParams { token: "u1".into() });
    rt(Undone { ok: true, slug: "t".into(), gate: "g001".into(), how: "cancelled".into() });
    let p: Plan = rt_json(json!({"bet": "b", "champion_family": "gbdt", "kill_criterion": "k", "review_at": "2026-12-01", "phase": "explore"}));
    assert_eq!(p.extra["phase"], "explore");
    rt(PlanView { slug: "t".into(), plan: p.clone(), pending: vec![PlanDiffView { gate: "g2".into(), due: Some("t".into()), proposed: p, rationale: "r".into(), expected_gain: "+0.01".into(), evidence: vec!["e1".into()] }], rev: "r".into() });
    rt(PlanDecideParams { slug: "t".into(), gate: Some("g2".into()), m: m() });
}

#[test]
fn kickoff_types_round_trip() {
    rt(KickoffStartParams { comp: "https://www.kaggle.com/competitions/titanic".into(), slug: None, text: "aim high".into(), max_rounds: Some(3), wait: false });
    rt(KickoffAnswerParams { slug: "t".into(), answers: [("1".to_string(), "b".to_string())].into(), notes: Default::default(), go: true, wait: false, m: m() });
    rt(KickoffEditParams { slug: "t".into(), toml: "x = 1".into(), draft: None, m: m() });
    rt(KickoffApproveParams { slug: "t".into(), toml: None, draft: None, confirmed: None, m: m() });
    let k: KickoffView = rt_json(json!({"slug": "t", "stage": "interview", "round": 1, "running": false, "questions": [{"text": "?"}], "coverage": {}, "updated": "t"}));
    assert!(k.extra.contains_key("coverage"));
}

#[test]
fn idea_and_direction_types_round_trip() {
    let i = Idea { id: "i0001".into(), ts: "t".into(), source: "user".into(), draft: IdeaDraft { text: "try x".into(), priority: Some(2), ..Default::default() }, status: "queued".into(), deadline: Some("t".into()), exp: None, reason: None, rev: "r".into() };
    rt(i.clone());
    rt(IdeasListParams { slug: "t".into(), all: true });
    rt(IdeasList { ideas: vec![i.clone()] });
    rt(IdeaAddParams { slug: "t".into(), text: "x".into(), parent: Some("e1".into()), priority: Some(1) });
    rt(IdeaAdded { added: Some(i.clone()), refused: None });
    rt(IdeaAdded { added: None, refused: Some(Refusal { reason: "dup".into(), evidence: vec!["i1".into()] }) });
    rt(IdeaEditParams { slug: "t".into(), id: "i1".into(), text: Some("y".into()), priority: None, parent: Some(String::new()), m: m() });
    rt(IdeaWithdrawParams { slug: "t".into(), id: "i1".into(), reason: None, m: m() });
    rt(IdeaResult { idea: i });
    let t = Tombstone { id: "t1".into(), ts: "t".into(), claim: "c".into(), reason: "r".into(), evidence: vec![], source: "user".into(), retired: false };
    rt(TombstonesParams { slug: "t".into(), all: false });
    rt(TombstoneList { tombstones: vec![t] });
    let d = Direction { id: "D1".into(), ts: "t".into(), text: "no external data".into(), class: "constraint".into(), status: "active".into(), enforcement: "allowed_sources = []".into(), compiled: json!({}), link: None, source: "app".into(), escalated: false, rev: "r1".into() };
    rt(DirectionsList { directions: vec![d.clone()], rev: "r".into() });
    rt(DirectionAddParams { slug: "t".into(), text: "x".into(), class: Some("avoid".into()), compiled: Some(json!({"terms": ["a"]})), m: m() });
    rt(DirectionEditParams { slug: "t".into(), id: "D1".into(), text: "y".into(), class: None, compiled: None, m: m() });
    rt(DirectionRetireParams { slug: "t".into(), id: "D1".into(), m: m() });
    rt(DirectionResult { direction: d, rev: "r".into() });
}

#[test]
fn results_types_round_trip() {
    let row: LedgerRow = rt_json(json!({"exp": "e0001", "ts": "t", "status": "scored", "holdout": 0.79, "champion": true, "lb": 0.77, "kit_sha": "abc"}));
    assert_eq!(row.extra["kit_sha"], "abc");
    rt(LedgerQueryParams { slug: "t".into(), filter: LedgerFilter { status: vec!["scored".into()], champions: true, failed: false, audit_flagged: true, hours: Some(24.0), family: Some("gbdt".into()), text: Some("wcg".into()) }, sort: Some(LedgerSort { column: "holdout".into(), desc: true }), columns: vec!["exp".into(), "holdout".into()], cursor: Some("o:50".into()), limit: Some(50) });
    rt(LedgerPage { rows: vec![row.clone()], total: 1, next_cursor: None, columns: LEDGER_COLUMNS.iter().map(|s| s.to_string()).collect(), direction: "max".into(), champion: None, rev: "r".into() });
    rt(LedgerExportParams { slug: "t".into(), filter: LedgerFilter::default(), sort: None, columns: vec![], format: Some("tsv".into()) });
    rt(LedgerExport { text: "exp\n".into(), rows: 0, filename: "t-ledger.csv".into() });
    rt(SeriesParams { slug: "t".into(), range: Some("7d".into()) });
    rt(Series {
        slug: "t".into(),
        direction: "max".into(),
        metric: "accuracy".into(),
        points: vec![SeriesPoint { exp: "e1".into(), ts: "t".into(), holdout: Some(0.7), status: "scored".into(), champion: true, family: None }],
        best: vec![StepPoint { ts: "t".into(), value: 0.7, exp: "e1".into() }],
        lb: vec![LbPoint { exp: "e1".into(), ts: "t".into(), lb: 0.69, holdout: Some(0.7) }],
        paused: vec![Span { start: "a".into(), end: None }],
        suspended: vec![],
        markers: vec![Marker { ts: "t".into(), kind: "plan".into(), label: "plan v2".into() }],
        top3_lb: None,
        frontier: vec![StepPoint { ts: "t".into(), value: 0.8, exp: String::new() }],
        public_claims: vec![],
        target: Some(0.85),
        tasks: Default::default(),
    });
    rt(ExpParams { slug: "t".into(), exp: "e1".into() });
    rt(ExpTree { slug: "t".into(), goal: "top 10%".into(), target: Some(0.9), direction: "max".into(), champion: Some("e2".into()), champion_path: vec!["e1".into(), "e2".into()], families: vec![TreeFamily { key: ": wcg".into(), informative: 2, promotions: 1, ..Default::default() }], nodes: vec![TreeNode { exp: "e2".into(), ts: "t".into(), family: ": wcg".into(), parent: Some("e1".into()), outcome: "promoted".into(), waypoints: vec![Waypoint { kind: "refuted".into(), text: "x".into() }], ..Default::default() }], ..Default::default() });
    rt(ExpDetail { row, card: Some(json!({})), idea: None, audits: vec![], analysis: None, jobs: vec![], runs: vec![], commit: Some("abc".into()), solution: Some("print(1)".into()), checks: vec![Check { stage: "lint".into(), label: "Lint".into(), band: "local".into(), state: "fail".into(), items: vec![CheckItem { index: 0, ok: false }], ..Default::default() }] });
    rt(ExpDiffParams { slug: "t".into(), exp: "e2".into(), against: None });
    rt(ExpDiff { exp: "e2".into(), against: Some("e1".into()), diff: "@@".into(), added: 1, removed: 2, commit: None, against_commit: None });
    rt(FactsParams { slug: "t".into(), all: true });
    rt(FactsList { facts: vec![json!({"id": "f1"})] });
    rt(AuditsParams { slug: "t".into(), exp: Some("e1".into()) });
    rt(AuditsList { audits: vec![] });
    rt(Digest { slug: "t".into(), markdown: "# d".into() });
}

#[test]
fn transcript_and_log_types_round_trip() {
    let run = RunInfo { started: Some("t".into()), ended: None, run: "e0002/r0".into(), role: "experimenter".into(), exp: Some("e0002".into()), bytes: 10, modified: "t".into(), live: false };
    rt(RunsList { runs: vec![run] });
    rt(TranscriptParams { slug: "t".into(), run: "e0002/r0".into(), exp: None, role: None, offset: Some(0), before: None, limit: Some(200) });
    let bodies = vec![
        ItemBody::Init { model: "sonnet".into(), tools: 12 },
        ItemBody::Text { role: "assistant".into(), text: "**hi**".into() },
        ItemBody::Thinking { text: "hmm".into(), ms: None },
        ItemBody::ToolCall { tool_use_id: "tu1".into(), name: "Bash".into(), summary: "python3 x.py".into(), input: String::new(), input_more: false },
        ItemBody::ToolResult { tool_use_id: "tu1".into(), is_error: false, summary: "ok".into(), bytes: 2, text: String::new(), more: false },
        ItemBody::Thinking { text: String::new(), ms: Some(41_000) },
        ItemBody::ToolCall { tool_use_id: "tu2".into(), name: "Edit".into(), summary: "a.py".into(), input: "a.py\n- x\n+ y".into(), input_more: true },
        ItemBody::ToolResult { tool_use_id: "tu2".into(), is_error: true, summary: "no".into(), bytes: 9000, text: "no match".into(), more: true },
        ItemBody::Result { subtype: "success".into(), is_error: false, turns: Some(5), cost_usd: Some(0.08), duration_ms: Some(30000), text: "done".into() },
        ItemBody::Note { text: "compacted".into() },
    ];
    let items: Vec<TranscriptItem> = bodies.into_iter().enumerate().map(|(i, body)| TranscriptItem { id: format!("{i}:0"), offset: i as u64, ts: Some("t".into()), body }).collect();
    for it in &items {
        rt(it.clone());
    }
    let v = serde_json::to_value(&items[3]).unwrap();
    assert_eq!(v["type"], "tool_call", "flattened tag: {v}");
    rt(TranscriptPage { slug: "t".into(), run: "r".into(), items, next_offset: 100, prev_offset: Some(0), size: 100, eof: true, stats: Some(RunStats { tool_calls: 3, final_totals: true, ..Default::default() }) });
    rt(TranscriptLineParams { slug: "t".into(), run: "r".into(), offset: 7, tool_use_id: "tu1".into() });
    rt(TranscriptLine { tool_use_id: "tu1".into(), text: "x".into(), truncated: false });
    // Older services: no new fields. Newer services: an unknown kind is skipped, not an error.
    let old: TranscriptItem = serde_json::from_value(json!({"id": "1:0", "offset": 1, "type": "tool_call", "tool_use_id": "a", "name": "Bash", "summary": "ls"})).unwrap();
    assert!(matches!(old.body, ItemBody::ToolCall { ref input, input_more: false, .. } if input.is_empty()));
    let old: TranscriptPage = serde_json::from_value(json!({"slug": "t", "run": "r", "items": [], "next_offset": 0, "size": 0, "eof": true})).unwrap();
    assert!(old.stats.is_none());
    let new: TranscriptEvent = serde_json::from_value(json!({"run": "r", "next_offset": 5, "items": [{"id": "1:0", "offset": 1, "type": "some_future_kind", "x": 1}, {"id": "2:0", "offset": 2, "type": "note", "text": "hi"}]})).unwrap();
    assert_eq!(new.items[0].body, ItemBody::Unknown);
    assert!(matches!(new.items[1].body, ItemBody::Note { .. }));
    rt(EventsQueryParams { slug: Some("t".into()), kinds: vec!["paused".into()], text: Some("x".into()), since: None, until: None, cursor: None, limit: Some(100) });
    rt(EventsPage { events: vec![LogEvent { slug: "t".into(), ts: "t".into(), kind: "paused".into(), data: json!({}) }], total: 1, next_cursor: Some("o:1".into()) });
}

#[test]
fn action_kaggle_git_types_round_trip() {
    rt(ActParams { slug: "t".into(), idea: Some("baseline".into()), exp: None, parent: Some("e1".into()), task: None, reason: None, diverge: true, force: false, m: m(), long: LongOpts { wait: true } });
    rt(JobsParams { slug: "t".into(), exp: None, limit: Some(20) });
    rt(JobsList { jobs: vec![json!({"kind": "full"})], pending: vec![] });
    rt(CompOrderSetParams { slugs: vec!["a".into(), "b".into()], m: m() });
    rt(CompOrder { slugs: vec!["a".into()], rev: "r".into() });
    rt(NotifySettings { desktop: DesktopNotify::PingsPosts, sound: NotifySound::Soft, quiet: Some("22:00-07:00".into()), rev: "r".into(), away_only: true });
    assert_eq!(serde_json::to_value(DesktopNotify::PingsPosts).unwrap(), json!("pings+posts"));
    assert_eq!(serde_json::from_value::<NotifySound>(json!("off")).unwrap(), NotifySound::Off);
    rt(NotifySettingsSetParams { desktop: Some(DesktopNotify::Off), sound: None, quiet: Some("none".into()), away_only: Some(false), m: m() });
    // Old peers: fields added later default (G13, G47).
    let h: Hello = serde_json::from_str(r#"{"proto":1,"version":"0.1.0","pid":1,"same_build":true}"#).unwrap();
    assert!(h.build.is_none() && h.instance.is_none());
    let n: NotifySettings = serde_json::from_str(r#"{"desktop":"pings","sound":"soft","rev":"r"}"#).unwrap();
    assert!(n.away_only);
    assert_eq!(class_of(methods::QUOTA_GET), Some(MethodClass::Read));
    assert_eq!(class_of(methods::COMP_ORDER_SET), Some(MethodClass::Write));
    rt(Quota { quota: json!({"gpu": 30}), sessions: json!(null) });
    rt(ObjectiveParams { slug: "gq".into(), task: Some("t1".into()), refs: vec!["a/b".into()], top: Some(5), kaggle: true, m: m(), long: LongOpts { wait: false }, ..Default::default() });
    rt(ObjectiveStatus { goal_block: "g".into(), in_flight: vec![], lib: vec![LibTool { name: "kmb".into(), about: "parse .kmb circuits".into(), exp: "e0003".into() }], dead_ends: vec![DeadEnd { claim: "c".into(), exp: "e0004".into(), ts: "t".into() }], spend: Some("2 Claude runs, $0.10".into()) });
    // An older service's reply (no lib, no dead ends) still parses.
    let old: ObjectiveStatus = serde_json::from_str(r#"{"goal_block":"g","in_flight":[]}"#).unwrap();
    assert!(old.lib.is_empty() && old.dead_ends.is_empty());
    rt(Bank { rows: vec![BankRow { task: "t1".into(), sha256: "ab".into(), cost_score: 1.5, ratio: Some(2.0), cost_audit_worst: None, salts_passed: 8, salts_total: 8, status: "verified".into(), source: "own e1".into(), licence: "own".into(), champion: true }], overall: 1.2 });
    rt(GitStatus { linked: true, remote: Some("o/n".into()), branch: Some("harness".into()), prefix: Some("hk".into()), push_every_min: Some(60), last_push: None, commits: vec![json!({"sha": "abc"})] });
    rt(GitLinkParams { slug: "t".into(), remote: "o/n".into(), m: m(), long: LongOpts::default() });
}

#[test]
fn limits_usage_types_round_trip() {
    rt(limits());
    let patch = LimitsPatch { cpus: Some(2.0), gpu_mem_mb: Some(None), ..Default::default() };
    rt(patch.clone());
    let w = LimitsWindow { name: "night".into(), days: vec!["mon".into()], start: "22:00".into(), end: "07:00".into(), limits: limits() };
    rt(LimitsView { default: limits(), windows: vec![w], override_: Some(LimitsOverride { profile: Some("night".into()), limits: limits(), expires_at: "t".into(), set_via: "app".into() }), battery: Some(limits()), battery_derived: true, battery_off: false, on_battery: false, active_name: "default".into(), active: limits(), active_text: "4 cpus".into(), rev: "r".into(), adaptive: None });
    rt(LimitsSetParams { limits: patch.clone(), m: m() });
    rt(WindowUpsertParams { name: "night".into(), days: vec!["mon-fri".into()], start: "22:00".into(), end: "07:00".into(), limits: patch.clone(), m: m() });
    rt(WindowRmParams { name: "night".into(), m: m() });
    rt(OverrideParams { profile: None, limits: Some(patch.clone()), expires_at: None, for_s: Some(7200), clear: false, m: m() });
    rt(BatteryParams { limits: Some(patch), off: false, derived: false, m: m() });
    rt(LimitsStatus { scopes: vec![ScopeUsage { unit: "hk-x.scope".into(), cpu_s: 1.0, memory_gb: 0.5, procs: 3 }], ..Default::default() });
    rt(LimitsStatus {
        adaptive: Some(AdaptiveStatus { enabled: true, active: true, cpu_level: "C1 busy".into(), mem_level: "M0 normal".into(), line: "Throttled: you're busy.".into(), effective: Limits { cpus: 2.0, memory_gb: 4.0, ..Default::default() }, ..Default::default() }),
        home_bytes: 5,
        disk_free_bytes: 7,
        ..Default::default()
    });
    // An older service's reply (no adaptive block) still parses.
    let old: LimitsStatus = serde_json::from_str(r#"{"scopes":[]}"#).unwrap();
    assert!(old.adaptive.is_none());
    rt(UsageView { cfg: UsageCfg { seven_day_share: 0.65, five_hour_cap: 0.8, floor: 0.03, windows: vec![] }, reading: Some(UsageReading { status: "allowed".into(), five_hour: Some(0.2), seven_day: Some(0.4), resets_at: Some(1), seven_day_resets_at: None }), decision: Some("go".into()), rev: "r".into(), reading_ts: Some("2026-11-29T00:00:00Z".into()), overage_stop: None, stale: true, source: Some("get_usage".into()), refresh_error: Some("x".into()) });
    rt(UsageSetParams { seven_day_share: Some(0.7), five_hour_cap: None, clear_overage: true, m: m() });
    rt(TokensParams { slug: "t".into(), save_baseline: true, check: true });
    rt(TokensReport { report: json!({}), text: "t".into(), baseline_saved: false, regressions: Some(vec![]) });
    rt(ColabStatus { enabled: true, monthly_cap_cu: 180.0, user_reserve_cu: 20.0, month_used_cu: 12.5, max_vms: 3, max_accel_vms: 1, rates: [("T4".to_string(), 1.96)].into_iter().collect(), blocked: Some("why".into()), jobs: vec![ColabJob { session: "hk-t-e1".into(), slug: "t".into(), exp: "e1".into(), machine: "T4".into(), phase: "launched".into(), reserve_cu: 4.0 }], rev: "r".into() });
    rt(ColabSetParams { enabled: true, m: m() });
    assert_eq!(class_of(methods::COLAB_SET_ENABLED), Some(MethodClass::Write));
}

#[test]
fn slack_secret_misc_types_round_trip() {
    let si = SecretInfo { set: true, fingerprint: Some("deadbeef".into()), last4: Some("…abcd".into()), detail: None };
    rt(SecretsStatus { slack_bot: si.clone(), slack_app: SecretInfo::default(), kaggle: si, slack: SlackSettings { channel: "C1".into(), user: "U1".into(), team_id: None, app_id: None, quiet: Some("22:00-07:00".into()), digest_time: "08:30".into(), socket_ready: false, configured: true }, semantic_scholar: SecretInfo::default() });
    rt(SecretSetParams { name: secret_names::SLACK_BOT.into(), value: "xoxb-1".into() });
    rt(SlackConfigParams { channel: Some("C1".into()), quiet: Some("none".into()), ..Default::default() });
    rt(Manifest { manifest: "display_information: {}".into() });
    rt(DebugContextParams { slug: "t".into(), role: "experimenter".into(), idea: None, parent: None });
    let d: DebugContextParams = serde_json::from_value(json!({"slug": "t"})).unwrap();
    assert_eq!(d.role, "experimenter");
    rt(DebugContext { system_prompt: "s".into(), brief: "b".into(), command: "c".into(), approx_tokens: 3 });
    rt(PyInfo { python: Some("/py".into()), binds: vec![("/a".into(), "/b".into())] });
    rt(PySetupParams { from: None, long: LongOpts { wait: true } });
}

#[test]
fn app_screen_additions_round_trip() {
    for mth in [methods::KICKOFF_LIST, methods::PLAN_HISTORY, methods::EXP_STAGES, methods::RESEARCH_QUESTIONS, methods::RESEARCH_PAPERS, methods::RESEARCH_CLAIMS, methods::RESEARCH_REPORT, methods::GPU_LEDGER, methods::PACKAGE_STATUS, methods::CV_STATUS] {
        assert_eq!(class_of(mth), Some(MethodClass::Read), "{mth}");
    }
    for mth in [methods::WORKER_STOP, methods::EXP_STOP, methods::RESEARCH_ASK, methods::RESEARCH_TOGGLE] {
        assert_eq!(class_of(mth), Some(MethodClass::Write), "{mth}");
    }
    assert!(topics::ALL.contains(&topics::EXP) && topics::ALL.contains(&topics::RESEARCH));
    // Kickoff.
    rt(KickoffListParams { all: true });
    rt(KickoffList { kickoffs: vec![KickoffSummary { slug: "s".into(), competition: "c".into(), stage: "interview".into(), round: 1, max_rounds: 5, running: false, waiting_on_user: true, waiting_for: Some("answers".into()), open_questions: 2, has_contract: false, error: None, updated: "2026-11-29T00:00:00Z".into(), rev: "r".into() }] });
    let prog = KickoffProgress { ts: "t".into(), key: "metric".into(), line: "metric: accuracy [fact; x]".into(), value: Some("accuracy".into()), tag: Some("fact".into()), evidence: Some("x".into()) };
    rt(prog.clone());
    let draft = KickoffDraft {
        fields: vec![DraftField { key: "metric".into(), value: json!("accuracy"), tag: "fact".into(), evidence: "page".into(), must_confirm: true }],
        plan: DraftPlan { bet: "b".into(), champion_family: "gbdt".into(), kill_criterion: "k".into(), review_at: Some("2026-12-01".into()), phase: "baseline".into() },
        plan_errors: vec![],
        directions: vec![DraftDirection { text: "No NNs.".into(), class: "avoid".into(), enforcement: "tombstone".into(), compiled: json!({"terms": ["nn"]}) }],
        seed_ideas: vec![IdeaDraft { text: "t".into(), ..Default::default() }],
        warnings: vec!["w".into()],
        blockers: vec![],
    };
    rt(draft.clone());
    rt(KickoffEditParams { slug: "s".into(), toml: String::new(), draft: Some(draft.clone()), m: m() });
    rt(KickoffApproveParams { slug: "s".into(), toml: None, draft: None, confirmed: Some(vec!["metric".into()]), m: m() });
    rt(KickoffAnswerParams { slug: "s".into(), answers: [("q1".to_string(), "a".to_string())].into_iter().collect(), notes: [("q1".to_string(), "my note".to_string())].into_iter().collect(), go: false, wait: false, m: m() });
    // An old client's toml-only edit still parses.
    let e: KickoffEditParams = serde_json::from_value(json!({"slug": "s", "toml": "[plan]"})).unwrap();
    assert!(e.draft.is_none() && e.toml == "[plan]");
    let kv: KickoffView = rt_json(json!({"slug": "s", "stage": "draft", "progress": [prog], "draft": draft, "must_confirm": ["metric"], "waiting_on_user": true, "competition": "c"}));
    assert!(kv.draft.is_some() && kv.extra.contains_key("competition"));
    // Stages, worker stop.
    let stg = ExpStage { slug: "s".into(), exp: "e0001".into(), stage: stages::SMOKE.into(), status: stages::STARTED.into(), ts: "t".into(), detail: "".into(), lane: "holdout".into(), derived: false };
    rt(stg.clone());
    rt(ExpStages { slug: "s".into(), exp: "e0001".into(), stages: vec![stg], current: Some("smoke".into()) });
    rt(WorkerStopParams { slug: "s".into(), exp: Some("e0001".into()), role: None, requeue: true, m: m() });
    rt(WorkerStopped { ok: true, slug: "s".into(), run: "e0001/r0".into(), unit: "hk-x.scope".into(), role: "experimenter".into(), exp: Some("e0001".into()), idea: Some("i0001".into()), requeue: true });
    rt(ExpStopParams { slug: "s".into(), exp: "e0001".into(), m: m() });
    rt(ExpStopped { ok: true, slug: "s".into(), exp: "e0001".into(), stopped: true, stage: Some("full".into()), idea: Some("i0001".into()), requeued: true, message: "Stopped e0001.".into() });
    // Plan history.
    rt(PlanHistory { slug: "s".into(), versions: vec![PlanVersion { version: 1, ts: "t".into(), how: "plan_diff".into(), who: "you (app)".into(), why: "w".into(), gate: Some("g1".into()), expected_gain: "+0.01".into(), evidence: vec!["e1".into()], plan: Plan { bet: "b".into(), ..Default::default() }, changes: vec![PlanChange { field: "bet".into(), before: json!(""), after: json!("b") }] }], rev: "r".into() });
    // Research.
    let q = ResearchQuestion { id: "q0001".into(), ts: "t".into(), question: "q?".into(), hook: "plan".into(), kill_by: None, trigger: "ask".into(), status: "open".into(), asked_by: "user".into(), empties: 0, runs: 0, outcome: vec![] };
    rt(ResearchQuestions { questions: vec![q.clone()], open: 1, max_open: 3, enabled: true });
    rt(ResearchAsked { question: q });
    rt(ResearchParams { slug: "s".into(), all: true });
    rt(ResearchAskParams { slug: "s".into(), question: "q".into(), decision_hook: "plan".into(), kill_by: Some("2026-12-01".into()), m: m() });
    rt(ResearchToggleParams { slug: "s".into(), on: true, m: m() });
    rt(ResearchToggled { slug: "s".into(), enabled: true, rev: "r".into() });
    rt(ResearchPapers { papers: vec![ResearchPaper { id: "arXiv:1".into(), version: Some(2), title: "t".into(), method: "m".into(), claim: json!({"gain": "+1"}), strength: "B".into(), applicability: json!({}), status: "candidate".into(), effective_status: "adopted".into(), reason: "".into(), question: Some("q0001".into()), code: None, measured: Some("e1 Δ +0.01".into()), ts: "t".into() }] });
    rt(ResearchClaims { claims: vec![ResearchClaim { id: "c1".into(), kind: "observation".into(), text: "x".into(), paper: None, section: None, quote: Some("q".into()), topic: Some(5), exp: None, derives_from: vec![], question: None, ts: "t".into() }] });
    let ss = ResearchSourceStats { source: "research".into(), ideas: 2, experiments: 1, scored: 1, promoted: 1, hit_rate: Some(1.0), accepted_delta: 0.01 };
    rt(ResearchReport { slug: "s".into(), enabled: true, runs: 1, runs_by_outcome: [("idea".to_string(), 1)].into_iter().collect(), tokens_in: 1, tokens_out: 2, cost_usd: 0.1, five_hour_used: 0.02, questions_open: 1, questions_closed: 0, papers: 0, claims: 0, by_source: vec![ss.clone()], ab: vec![ss], attribution: vec!["a".into()], toggles: vec![("t".into(), false)], text: "x".into() });
    // GPU, package, CV.
    rt(GpuLedgerParams { slug: Some("s".into()) });
    rt(GpuLedger { quota: Some(GpuQuotaView { total_h: 30.0, used_h: 5.0, remaining_h: 25.0, refresh_at: "t".into() }), quota_at: Some("t".into()), week_start: Some("t".into()), resets_at: Some("t".into()), share_elapsed: Some(0.5), user_reserve_h: 0.0, pool_h: Some(30.0), pool_remaining_h: Some(22.0), comps: vec![GpuCompUse { slug: "s".into(), cap_h: 10.0, effective_cap_h: 10.0, used_h: 1.5, open_h: 0.0, package_h: 0.0, package_reserve_h: Some(1.5), pace_allowed_h: Some(7.5), remaining_h: 8.5 }], multipliers: vec![GpuMultiplier { accel: "T4x2".into(), multiplier: 1.2, samples: 3 }], rows: vec![GpuLedgerRow { ts: "t".into(), kind: "settle".into(), comp: "s".into(), exp: "e1".into(), kref: None, accel: "T4x2".into(), reserved_h: 2.6, used_h: Some(1.5), elapsed_h: None, purpose: "train".into(), note: None }] });
    rt(PackageStatus { slug: "s".into(), code: Some(json!({"cpu_limit_h": 9.0})), problems: vec!["p".into()], jobs: vec![PackageJob { exp: "e1".into(), stage: "failed".into(), members: vec![PackageMember { exp: "e1".into(), weight: 1.0 }], messy: [("empty".to_string(), "crashed".to_string())].into_iter().collect(), failure_class: Some("threw_exception".into()), ..Default::default() }], submissions: vec![PackageSubmission { sha: "abc".into(), exp: "e1".into(), submitted: 1, failures: 1, classes: vec!["timeout".into()], ..Default::default() }], governor: PackageGovernor { runtime_scale: 1.25, pending: None, submitted: 1, failed: 1, scored: 0, harsh: Default::default() } });
    rt(CvStatus { slug: "s".into(), scheme: json!({"scheme": "group"}), explicit: true, epoch: 1, epochs: vec![CvEpoch { epoch: 1, split_sha: Some("x".into()), scheme: Some("group".into()), ts: None, holdout_rows: Some(170), experiments: 2, current: true }], adversarial_auc: Some(0.55), mimic: [("random".to_string(), 0.6)].into_iter().collect(), pending: None, pending_gate: None, proposed: Some(json!({"id": "g1"})), draining: false });
    // Additions to existing types stay optional on the wire.
    let ri: RunInfo = serde_json::from_value(json!({"run": "e1/r0", "role": "experimenter", "bytes": 1, "modified": "t", "live": false})).unwrap();
    assert!(ri.started.is_none() && ri.ended.is_none());
    let tp: TranscriptParams = serde_json::from_value(json!({"slug": "s", "exp": "e0001"})).unwrap();
    assert!(tp.run.is_empty());
    rt(TranscriptParams { slug: "s".into(), run: "latest".into(), exp: Some("e1".into()), role: Some("experimenter".into()), offset: None, before: None, limit: None });
    let dres: DirectionResult = serde_json::from_value(json!({"direction": {"id": "D1", "ts": "t", "text": "x", "class": "avoid", "status": "active"}})).unwrap();
    assert!(dres.rev.is_empty() && dres.direction.rev.is_empty());
}
