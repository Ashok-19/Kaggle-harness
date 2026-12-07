//! Research lane tests across modules: existence with recorded fixtures, paper records with quote
//! and number checks, the Research idea gate, scoped tombstones, the dispatch share, briefs and
//! cards, research_ask and the researcher's tool surface.

use super::guards::Pid;
use super::search::Hit;
use super::store::{self as gstore, PaperDoc};
use super::*;
use crate::model::*;
use serde_json::json;
use std::sync::OnceLock;

/// One fixture directory per test binary (the env var is process-global).
fn fixtures() -> &'static std::path::Path {
    static D: OnceLock<tempfile::TempDir> = OnceLock::new();
    let d = D.get_or_init(|| tempfile::tempdir().unwrap());
    std::env::set_var("HK_RESEARCH_FIXTURES", d.path());
    d.path()
}

fn ws() -> (tempfile::TempDir, crate::paths::Ws) {
    let (d, ws) = crate::facts::tests::tmp_ws();
    crate::store::save_json(&ws.comp_json(), &test_comp()).unwrap();
    (d, ws)
}

const SECTION: &str = "Table 3 shows that curriculum pseudo-labeling improves the AUC from 0.871 to 0.883 on the Adult dataset, a gain of 1.2%, with 5 seeds.";

/// A verified, cached paper (as paper_search + paper_read would leave it).
fn cached_paper(ws: &crate::paths::Ws, key: &str, code: Option<&str>) {
    let g = gstore::global_root(ws);
    gstore::index_put(&g, &Hit { key: key.into(), version: Some(3), title: "Revisiting Self-Training".into(), code: code.map(String::from), ..Default::default() }, "test").unwrap();
    gstore::doc_put(&g, &PaperDoc { key: key.into(), version: Some(3), title: "Revisiting Self-Training".into(), source: "arxiv_html".into(), abstract_text: "We revisit self-training.".into(), sections: vec![("4 Results and Discussion".into(), SECTION.into())], ..Default::default() }).unwrap();
}

fn record(ws: &crate::paths::Ws, key: &str) -> Result<String, String> {
    let g = gstore::global_root(ws);
    let hit = gstore::index_get(&g, key);
    memory::record_paper(
        ws,
        &json!({"id": key, "method": "curriculum pseudo-labeling with a likelihood-regularised confidence", "strength": "A",
                "claim": {"gain": "+1.2% AUC", "metric": "AUC", "setting": "Adult, GBDT", "quote": "improves the AUC from 0.871 to 0.883 on the Adult dataset, a gain of 1.2%", "section": "4"}}),
        hit.as_ref(),
        Some("q0001"),
        Some("gbdt".into()),
        Some("explore".into()),
    )
}

#[tokio::test]
async fn existence_by_batch_resolve_with_recorded_fixtures() {
    let fx = fixtures();
    let (_d, ws) = ws();
    let g = gstore::global_root(&ws);
    let pids = vec![super::guards::parse_pid("arXiv:2306.05685").unwrap(), super::guards::parse_pid("9999.99999").unwrap()];
    // Semantic Scholar's shared pool answers 429 (as recorded live); arXiv's id_list answers
    // with only the paper that exists (the recorded response).
    let body = json!({"ids": ["ARXIV:2306.05685", "ARXIV:9999.99999"]}).to_string();
    let s2 = net::Req::get(format!("https://api.semanticscholar.org/graph/v1/paper/batch?fields={}", search::S2_FIELDS)).post(body);
    net::write_fixture(fx, &s2, 429, br#"{"message": "Too Many Requests.", "code": "429"}"#);
    let ax = net::Req::get("https://export.arxiv.org/api/query?id_list=2306.05685,9999.99999&max_results=2");
    net::write_fixture(fx, &ax, 200, include_bytes!("fixtures/arxiv_idlist.xml"));
    let (found, notes) = search::resolve(&g, &pids).await;
    let h = found.get("arXiv:2306.05685").expect("the real paper resolves");
    assert_eq!(h.version, Some(4));
    assert!(h.title.contains("LLM-as-a-Judge"), "{}", h.title);
    assert!(!found.contains_key("arXiv:9999.99999"), "an id that does not exist never resolves");
    assert!(notes.iter().any(|n| n.contains("busy")), "{notes:?}");
    // Now cached: no request needed (a missing fixture would be a 404).
    let (again, n2) = search::resolve(&g, &pids[..1]).await;
    assert!(again.contains_key("arXiv:2306.05685") && n2.is_empty());
    // An unresolved id is refused at record time.
    let e = memory::record_paper(&ws, &json!({"id": "9999.99999", "method": "x".repeat(20)}), None, None, None, None).unwrap_err();
    assert!(e.contains("could not be resolved"), "{e}");
}

#[test]
fn paper_records_check_quote_numbers_and_strength() {
    let (_d, ws) = ws();
    cached_paper(&ws, "arXiv:2302.14013", None);
    let ok = record(&ws, "arXiv:2302.14013").unwrap();
    assert!(ok.contains("arXiv:2302.14013v3") && ok.contains("strength C"), "A without podium or code is capped to C: {ok}");
    let p = &memory::papers(&ws)[0];
    assert_eq!(p.applicability.rules, "ok (method only: we implement it ourselves)");
    assert_eq!(p.applicability.data, "unverified");
    assert_eq!(p.question.as_deref(), Some("q0001"));
    let g = gstore::global_root(&ws);
    let hit = gstore::index_get(&g, "arXiv:2302.14013");
    let bad_quote = memory::record_paper(&ws, &json!({"id": "arXiv:2302.14013", "method": "curriculum pseudo labels for tables", "claim": {"gain": "+1.2%", "quote": "improves the AUC from 0.871 to 0.899 on the Adult dataset", "section": "4"}}), hit.as_ref(), None, None, None).unwrap_err();
    assert!(bad_quote.contains("not a verbatim substring"), "{bad_quote}");
    let bad_num = memory::record_paper(&ws, &json!({"id": "arXiv:2302.14013", "method": "curriculum pseudo labels for tables", "claim": {"gain": "+2.5 AUC points", "quote": "improves the AUC from 0.871 to 0.883 on the Adult dataset", "section": "4"}}), hit.as_ref(), None, None, None).unwrap_err();
    assert!(bad_num.contains("2.5"), "{bad_num}");
    let no_sec = memory::record_paper(&ws, &json!({"id": "arXiv:2302.14013", "method": "curriculum pseudo labels for tables", "claim": {"gain": "1.2%", "quote": "improves the AUC from 0.871 to 0.883 on the Adult dataset", "section": "Methods"}}), hit.as_ref(), None, None, None).unwrap_err();
    assert!(no_sec.contains("not in the cached text"), "{no_sec}");
    // Linked code allows B.
    cached_paper(&ws, "arXiv:2303.00918", Some("gh:jaehyun513/stunt"));
    let b = record(&ws, "arXiv:2303.00918").unwrap();
    assert!(b.contains("strength B"), "{b}");
    // Claims: observation with quote; inference derives from observations.
    let c1 = memory::record_claim(&ws, &json!({"claim_kind": "observation", "text": "Pseudo labels gave 1.2% AUC on Adult", "paper": "arXiv:2302.14013", "section": "4", "quote": "a gain of 1.2%, with 5 seeds"}), None).unwrap();
    assert!(c1.starts_with("claim c0001"));
    assert!(memory::record_claim(&ws, &json!({"claim_kind": "observation", "text": "nothing cited here at all"}), None).is_err());
    assert!(memory::record_claim(&ws, &json!({"claim_kind": "inference", "text": "it should transfer to our data", "derives_from": []}), None).is_err());
    assert!(memory::record_claim(&ws, &json!({"claim_kind": "inference", "text": "it should transfer to our data", "derives_from": ["c0001"]}), None).is_ok());
    assert!(memory::record_claim(&ws, &json!({"claim_kind": "inference", "text": "it should transfer to our data", "derives_from": ["c0002"]}), None).unwrap_err().contains("not an observation"));
    // no_fit: two candidates, each ruled out by a known id.
    assert!(memory::record_nofit(&ws, &json!({"candidates": [{"id": "arXiv:2302.14013", "ruled_out_by": "c0001", "reason": "needs unlabeled rows we lack"}]}), None).is_err());
    assert!(memory::record_nofit(&ws, &json!({"candidates": [{"id": "arXiv:2302.14013", "ruled_out_by": "c0001", "reason": "needs unlabeled rows"}, {"id": "gh:a/b", "ruled_out_by": "f0099", "reason": "GPU only, too big"}]}), None).unwrap_err().contains("ruled_out_by"));
    let n = memory::record_nofit(&ws, &json!({"candidates": [{"id": "arXiv:2302.14013", "ruled_out_by": "c0001", "reason": "needs unlabeled rows"}, {"id": "arXiv:2303.00918", "ruled_out_by": "arXiv:2303.00918", "reason": "few-shot only, we have labels"}]}), None).unwrap();
    assert!(n.starts_with("no_fit n0001"), "{n}");
}

fn research_draft(text: &str, paper: Option<&str>, refs: &[&str]) -> IdeaDraft {
    IdeaDraft {
        text: text.into(),
        mechanism: "unlabeled test rows carry the covariate shift; confident pseudo labels adapt the trees to it".into(),
        test: "holdout gain >= 2σ of the seed-to-seed spread over 3 seeds".into(),
        family: Some("gbdt".into()),
        refs: refs.iter().map(|s| s.to_string()).collect(),
        research: Some(IdeaMeta { paper: paper.map(String::from), lever: "PL".into(), gpu_hours: 0.0, ablation: "single change on the parent: add one pseudo-label round, nothing else".into(), changes: "lever".into(), ..Default::default() }),
        ..Default::default()
    }
}

#[test]
fn research_gate_and_scoped_tombstones() {
    let (_d, ws) = ws();
    cached_paper(&ws, "arXiv:2302.14013", None);
    // Paper not recorded yet: no verified ref.
    let r = crate::ideas::add(&ws, research_draft("curriculum pseudo-labeling on the test rows", Some("arXiv:2302.14013"), &["arXiv:2302.14013"]), IdeaSource::Research).unwrap().unwrap_err();
    assert!(r.reason.contains("verified ref") && r.reason.contains("recorded first"), "{}", r.reason);
    record(&ws, "arXiv:2302.14013").unwrap();
    // Missing research fields.
    let mut bare = research_draft("curriculum pseudo-labeling on the test rows", None, &["arXiv:2302.14013"]);
    bare.research = None;
    assert!(crate::ideas::add(&ws, bare, IdeaSource::Research).unwrap().unwrap_err().reason.contains("research fields"));
    let mut d = research_draft("curriculum pseudo-labeling on the test rows", Some("arXiv:2302.14013"), &["arXiv:2302.14013"]);
    d.test = "holdout gain above noise".into();
    let m = d.research.as_mut().unwrap();
    m.lever = "MAGIC".into();
    m.gpu_hours = 40.0;
    m.ablation = "short".into();
    let r = crate::ideas::add(&ws, d, IdeaSource::Research).unwrap().unwrap_err();
    for want in ["lever", "gpu_hours", "ablation", "seed σ"] {
        assert!(r.reason.contains(want), "{want}: {}", r.reason);
    }
    // External sources must be allowed.
    let mut ext = research_draft("curriculum pseudo-labeling on the test rows", Some("arXiv:2302.14013"), &["arXiv:2302.14013"]);
    ext.research.as_mut().unwrap().external = vec!["someone/big-weights".into()];
    assert!(crate::ideas::add(&ws, ext, IdeaSource::Research).unwrap().unwrap_err().reason.contains("allowed sources"));
    // A complete one passes.
    let ok = crate::ideas::add(&ws, research_draft("curriculum pseudo-labeling on the test rows", Some("arXiv:2302.14013"), &["arXiv:2302.14013"]), IdeaSource::Research).unwrap().unwrap();
    assert_eq!(ok.source, IdeaSource::Research);
    assert_eq!(memory::effective_status(&ws, &memory::papers(&ws)[0]), "adopted");
    // Its experiment ran and failed: the auditor's tombstone is scoped to the paper with Δ and CI.
    crate::store::append_jsonl(&ws.ledger(), &LedgerRow { exp: "e0003".into(), ts: chrono::Utc::now(), idea: ok.draft.text.clone(), parent: Some("e0001".into()), status: ExpStatus::Scored, holdout: Some(0.8), pred_hash: None, runtime_s: None, kernel_ref: None, failure: None, notes: String::new(), usage: Usage::default(), debug_rounds: 0, spot_check: None, banked: false, champion: false, kit_sha: None, family: Some("gbdt/abc".into()), public_inputs: vec![] }).unwrap();
    std::fs::write(ws.cards_dir().join("e0003.json"), json!({"idea_id": ok.id, "acceptance": {"gain": -0.0021, "ci": [-0.01, 0.006]}}).to_string()).unwrap();
    crate::ideas::set_status(&ws, &ok.id, IdeaStatus::Done, Some("e0003"), None).unwrap();
    let t = crate::ideas::add_tombstone(&ws, "pseudo labels from curriculum self-training help here", "no gain: -0.0021 within noise", vec!["e0003".into()], "auditor").unwrap();
    let sc = t.scope.clone().expect("scoped");
    assert_eq!(sc.paper.as_deref(), Some("arXiv:2302.14013"));
    assert_eq!(sc.delta, Some(-0.0021));
    assert_eq!(sc.ci, Some((-0.01, 0.006)));
    assert_eq!(sc.family.as_deref(), Some("gbdt/abc"));
    assert_eq!(sc.setting.as_deref(), Some("single change on e0001"));
    assert_eq!(memory::effective_status(&ws, &memory::papers(&ws)[0]), "tombstoned");
    // Re-proposing the method: refused without a changed condition, even reworded.
    let again = research_draft("self-training with regularised pseudo labels, second attempt", Some("arXiv:2302.14013"), &["arXiv:2302.14013"]);
    let r = crate::ideas::add(&ws, again.clone(), IdeaSource::Research).unwrap().unwrap_err();
    assert!(r.reason.contains("tombstoned") && r.reason.contains("changed_condition") && r.reason.contains("-0.00210"), "{}", r.reason);
    let mut changed = research_draft("curriculum pseudo-labeling on the test rows", Some("arXiv:2302.14013"), &["arXiv:2302.14013"]);
    changed.research.as_mut().unwrap().changed_condition = Some("the test set is now 10x larger after the data update".into());
    let back = crate::ideas::add(&ws, changed, IdeaSource::Research).unwrap();
    assert!(back.is_ok(), "{:?}", back.err().map(|r| r.reason));
    // Strategist ideas are unaffected by the research gate.
    let s = crate::ideas::add(&ws, IdeaDraft { text: "blend a linear model with the trees".into(), mechanism: "errors are weakly correlated across families".into(), test: "blend beats the best single model".into(), ..Default::default() }, IdeaSource::Strategist).unwrap();
    assert!(s.is_ok());
}

#[test]
fn pick_next_honours_the_research_share() {
    let (_d, ws) = ws();
    cached_paper(&ws, "arXiv:2302.14013", None);
    record(&ws, "arXiv:2302.14013").unwrap();
    let mut st = State { deadline_phase: Some("explore".into()), champion: Some(Champion { exp: "e0001".into(), holdout: 0.8, lb: None }), ..Default::default() };
    crate::store::save_json(&ws.state_json(), &st).unwrap();
    let words = ["alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf", "hotel", "india", "juliet", "kilo", "lima", "mike", "november", "oscar", "papa", "quebec", "romeo", "sierra", "tango", "uniform", "victor", "whiskey", "xray"];
    for (i, w) in words.iter().enumerate() {
        crate::ideas::add(&ws, IdeaDraft { text: format!("strategist idea {w} {w}x"), mechanism: format!("mechanism number {w}y {w}z for the data"), test: "holdout gain above noise".into(), priority: Some(3), ..Default::default() }, IdeaSource::Strategist).unwrap().unwrap();
        if i < 8 {
            let mut d = research_draft(&format!("research idea {w} {w} {w} from the paper"), None, &["arXiv:2302.14013"]);
            d.mechanism = format!("research mechanism {w}2 {w}3 transfers here");
            crate::ideas::add(&ws, d, IdeaSource::Research).unwrap().unwrap();
        }
    }
    let mut picks = vec![];
    for n in 0..20 {
        let i = crate::ideas::pick_next(&ws, 0, chrono::Utc::now()).unwrap().unwrap();
        picks.push(i.source == IdeaSource::Research);
        crate::ideas::set_status(&ws, &i.id, IdeaStatus::Done, Some(&format!("e{:04}", n + 2)), None).unwrap();
    }
    // Explore, early (< 10 dispatched): 25%; then 15%. Over 20 dispatches: about 4 research.
    let r = picks.iter().filter(|x| **x).count();
    assert!((3..=5).contains(&r), "{r} research picks: {picks:?}");
    assert!(picks[0], "a research idea is due first");
    // From T-7d: no reserved slots; at equal priority the other ideas go first.
    st.deadline_phase = Some("converge".into());
    crate::store::save_json(&ws.state_json(), &st).unwrap();
    for _ in 0..4 {
        let i = crate::ideas::pick_next(&ws, 0, chrono::Utc::now()).unwrap().unwrap();
        assert_ne!(i.source, IdeaSource::Research, "no reserved research share from T-7d");
        crate::ideas::set_status(&ws, &i.id, IdeaStatus::Done, None, None).unwrap();
    }
    // The share is a floor, not a cap: a higher-priority research idea still goes first.
    let mut d = research_draft("research idea zulu zulu zulu from the paper", None, &["arXiv:2302.14013"]);
    d.mechanism = "research mechanism zulu2 zulu3 transfers here".into();
    d.priority = Some(1);
    let top = crate::ideas::add(&ws, d, IdeaSource::Research).unwrap().unwrap();
    assert_eq!(crate::ideas::pick_next(&ws, 0, chrono::Utc::now()).unwrap().unwrap().id, top.id);
}

#[test]
fn briefs_carry_research_and_paper_cards() {
    let (_d, ws) = ws();
    cached_paper(&ws, "arXiv:2302.14013", None);
    record(&ws, "arXiv:2302.14013").unwrap();
    memory::new_question(&ws, "Which semi-supervised method fits our small tabular data?", "plan", Some(chrono::Utc::now() + chrono::Duration::days(2)), "ask").unwrap();
    let i = crate::ideas::add(&ws, research_draft("curriculum pseudo-labeling on the test rows", Some("arXiv:2302.14013"), &["arXiv:2302.14013"]), IdeaSource::Research).unwrap().unwrap();
    let s = memory::brief_section(&ws, Some("gbdt"), Some("explore"));
    assert!(s.len() <= memory::MAX_SECTION, "{}", s.len());
    assert!(s.contains("q0001") && s.contains("C arXiv:2302.14013v3 [adopted]") && s.contains("Hit rate"), "{s}");
    let stale = memory::brief_section(&ws, Some("nn"), Some("explore"));
    assert!(stale.contains("applicability stale: family changed"), "{stale}");
    // arXiv now has v4: the v3 record is marked superseded.
    gstore::index_put(&gstore::global_root(&ws), &Hit { key: "arXiv:2302.14013".into(), version: Some(4), ..Default::default() }, "test").unwrap();
    assert!(memory::brief_section(&ws, Some("gbdt"), Some("explore")).contains("superseded by v4"));
    let card = memory::paper_card(&ws, &i).unwrap();
    assert!(card.contains("never the paper") && card.contains("improves the AUC from 0.871") && card.contains("Minimal-test target: single change"), "{card}");
    assert_eq!(memory::card_for_idea_text(&ws, &format!("{}\nMechanism (why it should work): x", i.draft.text)).as_deref(), Some(card.as_str()));
    // Many papers: the section stays bounded.
    for n in 0..40 {
        let k = format!("arXiv:2401.{:05}", n);
        cached_paper(&ws, &k, None);
        record(&ws, &k).unwrap();
    }
    assert!(memory::brief_section(&ws, None, None).len() <= memory::MAX_SECTION);
}

#[test]
fn research_ask_and_researcher_tools() {
    let (_d, ws) = ws();
    let comp = test_comp();
    let ctx = crate::server::ServerCtx::new(ws.clone(), comp.clone(), "strategist", "");
    let ask = |c: &crate::server::ServerCtx, a: serde_json::Value| crate::server::dispatch(c, "research_ask", &a);
    let (ok, m) = ask(&ctx, json!({"question": "Which semi-supervised methods fit tiny tabular data?", "decision_hook": "", "kill_by": "2d"}));
    assert!(!ok && m.contains("decision_hook"), "{m}");
    let (ok, m) = ask(&ctx, json!({"question": "Which semi-supervised methods fit tiny tabular data?", "decision_hook": "i0042", "kill_by": "2d"}));
    assert!(!ok && m.contains("neither a queued idea"), "{m}");
    let (ok, m) = ask(&ctx, json!({"question": "Which semi-supervised methods fit tiny tabular data?", "decision_hook": "plan", "kill_by": "yesterday"}));
    assert!(!ok && m.contains("kill_by"), "{m}");
    let (ok, m) = ask(&ctx, json!({"question": "Which semi-supervised methods fit tiny tabular data?", "decision_hook": "plan", "kill_by": "48h"}));
    assert!(ok && m.contains("q0001"), "{m}");
    // Several asks per run (up to lane::ASKS_PER_RUN), and up to lane::MAX_OPEN open.
    let (ok, m) = ask(&ctx, json!({"question": "Do stacked ensembles of boosted trees beat single models on ranking metrics?", "decision_hook": "plan", "kill_by": "48h"}));
    assert!(ok, "a second ask in the same run: {m}");
    let qs = [
        "Do stacking schemes with hill climbing win on small binary problems?",
        "What target encodings survive group shift in practice?",
        "Which feature selection methods hold up under heavy class imbalance?",
        "Does monotone constraint tuning help gradient boosting on ordinal targets?",
        "Which calibration methods keep ranking metrics intact for gradient boosting?",
        "How should missing value indicators interact with tree split finding here?",
        "Which augmentation schemes are proven for small tabular regression tasks?",
        "What learning rate schedules suit tabular transformers on few rows?",
    ];
    for (n, q) in qs.iter().enumerate() {
        let c = crate::server::ServerCtx::new(ws.clone(), comp.clone(), "strategist", "");
        let (ok, m) = ask(&c, json!({"question": q, "decision_hook": "plan", "kill_by": "3d"}));
        assert!(ok, "{n}: {m}");
    }
    let c = crate::server::ServerCtx::new(ws.clone(), comp.clone(), "strategist", "");
    let (ok, m) = ask(&c, json!({"question": "Is there a paper on calibrating tiny tabular classifiers?", "decision_hook": "plan", "kill_by": "3d"}));
    assert!(!ok && m.contains("already open"), "{} open at most: {m}", crate::research::lane::MAX_OPEN);
    // The researcher's surface: ids only, no Bash/Write, its own idea schema, WebFetch limited.
    let names: Vec<String> = crate::server::tool_defs("researcher").iter().map(|d| d["name"].as_str().unwrap().to_string()).collect();
    assert_eq!(names, ["data_propose", "idea_propose", "kaggle_read", "read_note", "paper_search", "paper_read", "code_search", "analysis_run", "research_record"]);
    let ip = crate::server::tool_defs("researcher").into_iter().find(|d| d["name"] == "idea_propose").unwrap();
    let req = ip["inputSchema"]["properties"]["ideas"]["items"]["required"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect::<Vec<_>>();
    for f in ["lever", "gpu_hours", "ablation", "changes", "refs"] {
        assert!(req.contains(&f.to_string()), "{f}");
    }
    assert!(crate::server::tool_defs("strategist").iter().any(|d| d["name"] == "research_ask"));
    assert!(crate::server::tool_defs("strategist").iter().any(|d| d["name"] == "paper_read"), "reading papers is never withheld");
    let r = crate::server::ServerCtx::new(ws.clone(), comp.clone(), "researcher", "");
    let any = crate::server::hook_pretool(&r, &json!({"session_id": "s", "tool_name": "WebFetch", "tool_input": {"url": "https://blog.example/x"}}));
    assert_eq!(any["decision"], "allow", "any https page");
    let plain = crate::server::hook_pretool(&r, &json!({"session_id": "s", "tool_name": "WebFetch", "tool_input": {"url": "http://blog.example/x"}}));
    assert_eq!(plain["decision"], "deny", "https only");
    let allow = crate::server::hook_pretool(&r, &json!({"session_id": "s", "tool_name": "WebFetch", "tool_input": {"url": "https://arxiv.org/abs/2306.05685"}}));
    assert_eq!(allow["decision"], "allow");
    let (ok, m) = crate::server::dispatch(&r, "paper_read", &json!({"id": "arXiv:1"}));
    assert!(!ok && m.contains("async"), "{m}");
    assert!(crate::server::parse_kill_by("2d", chrono::Utc::now()).is_ok() && crate::server::parse_kill_by("30d", chrono::Utc::now()).is_err());
}

#[tokio::test]
async fn researcher_records_through_the_server() {
    let _fx = fixtures();
    let (_d, ws) = ws();
    cached_paper(&ws, "arXiv:2302.14013", None);
    let r = std::sync::Arc::new(crate::server::ServerCtx::new(ws.clone(), test_comp(), "researcher", ""));
    *r.question.lock().unwrap() = Some("q0001".into());
    let (ok, m) = crate::server::dispatch_async(
        r.clone(),
        "research_record".into(),
        json!({"kind": "paper", "id": "arXiv:2302.14013v3", "method": "curriculum pseudo-labeling with regularised confidence", "strength": "B",
               "claim": {"gain": "1.2%", "metric": "AUC", "setting": "Adult", "quote": "a gain of 1.2%, with 5 seeds", "section": "4 Results and Discussion"}}),
    )
    .await;
    assert!(ok, "{m}");
    let (ok, m) = crate::server::dispatch_async(r.clone(), "research_record".into(), json!({"kind": "missed", "text": "the podium used pseudo labels"})).await;
    assert!(!ok && m.contains("sweep only"), "{m}");
    let (ok, m) = crate::server::dispatch_async(r.clone(), "research_record".into(), json!({"kind": "tombstone", "text": "deep tabular nets beat trees here", "reason": "the data has only 891 rows; trees win", "evidence": ["arXiv:2302.14013"], "paper": "arXiv:2302.14013"})).await;
    assert!(ok, "{m}");
    let recs = r.research.lock().unwrap().clone();
    assert_eq!(recs.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(), vec!["paper", "tombstone"]);
    let p = lane::Produced { ideas: vec![], records: recs };
    assert_eq!(lane::contract(&p, "ask"), "tombstone");
    // Paper search/read through the cache only (fixtures: no network).
    let (ok, m) = crate::server::dispatch_async(r.clone(), "paper_read".into(), json!({"id": "arXiv:2302.14013v3"})).await;
    assert!(ok && m.contains("SECTIONS") && m.contains("4 Results and Discussion"), "{m}");
    let (ok, m) = crate::server::dispatch_async(r.clone(), "paper_read".into(), json!({"id": "arXiv:2302.14013v3", "section": "4"})).await;
    assert!(ok && m.contains("0.883"), "{m}");
    let (ok, m) = crate::server::dispatch_async(r.clone(), "paper_read".into(), json!({"id": "https://arxiv.org/abs/2302.14013"})).await;
    assert!(!ok && m.contains("URL"), "{m}");
    let _ = Pid::S2(String::new());
}

#[test]
fn report_attributes_by_source() {
    let (_d, ws) = ws();
    cached_paper(&ws, "arXiv:2302.14013", None);
    record(&ws, "arXiv:2302.14013").unwrap();
    let q = memory::new_question(&ws, "Which semi-supervised method fits our small tabular data?", "plan", None, "ask").unwrap();
    let mut d = research_draft("curriculum pseudo-labeling on the test rows", Some("arXiv:2302.14013"), &["arXiv:2302.14013"]);
    d.research.as_mut().unwrap().question = Some(q.id.clone());
    let i = crate::ideas::add(&ws, d, IdeaSource::Research).unwrap().unwrap();
    crate::store::append_jsonl(&ws.ledger(), &LedgerRow { exp: "e0002".into(), ts: chrono::Utc::now(), idea: i.draft.text.clone(), parent: None, status: ExpStatus::Scored, holdout: Some(0.82), pred_hash: None, runtime_s: None, kernel_ref: None, failure: None, notes: String::new(), usage: Usage::default(), debug_rounds: 0, spot_check: None, banked: true, champion: true, kit_sha: None, family: None, public_inputs: vec![] }).unwrap();
    std::fs::write(ws.cards_dir().join("e0002.json"), json!({"idea_id": i.id, "acceptance": {"gain": 0.011, "ci": [0.002, 0.02]}}).to_string()).unwrap();
    crate::ideas::set_status(&ws, &i.id, IdeaStatus::Done, Some("e0002"), None).unwrap();
    let r = report(&ws);
    let res = r.by_source.iter().find(|s| s.source == "research").unwrap();
    assert_eq!((res.ideas, res.experiments, res.scored, res.promoted), (1, 1, 1, 1));
    assert!((res.accepted_delta - 0.011).abs() < 1e-9);
    assert!(r.attribution[0].contains("e0002 Δ +0.01100 promoted"), "{:?}", r.attribution);
    let txt = render_report("t", &r);
    assert!(txt.contains("research") && txt.contains("100%") && txt.contains("lane on"), "{txt}");
    // Our measured Δ supersedes the paper's claim in the brief.
    assert!(memory::brief_section(&ws, None, None).contains("measured Δ +0.01100 (e0002)"));
}

/// Live (polite, small): one search, one paper read, one repo card. `cargo test -- --ignored real_research`.
#[tokio::test]
#[ignore]
async fn real_research_tools() {
    let d = tempfile::tempdir().unwrap();
    let g = d.path();
    let (hits, notes) = search::search(g, "pseudo labeling tabular data", 6).await.unwrap();
    println!("{}", search::render(&hits, &notes));
    assert!(!hits.is_empty());
    let pid = super::guards::parse_pid("arXiv:2302.14013").unwrap();
    let doc = read::load(g, &pid).await.unwrap();
    println!("{}", read::render_toc(&doc));
    assert!(doc.version.is_some() && !doc.sections.is_empty());
    println!("{}", read::render_section(&doc, "4", 1).unwrap().chars().take(1500).collect::<String>());
    let c = code::card(g, "amzn", "confident-sinkhorn-allocation").await.unwrap();
    println!("{}", code::render_card(&c).chars().take(1200).collect::<String>());
    assert_eq!(c.sha.len(), 40);
}
