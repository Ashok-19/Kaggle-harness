#!/usr/bin/env python3
"""Build a demo fixture for `hk mock-serve` that shows the milestone 5-7 screens.

    python3 crates/hk-app/scripts/demo_fixture.py OUT_DIR

It copies the recorded Titanic workspace (fixtures/titanic) and adds, with timestamps
relative to now so countdowns and timers read naturally:
  - open gates of every kind the inbox shows (final picks, plan diff with a veto window,
    CV change, direction drift, research licence, an LB probe);
  - ideas from every source (research ideas with refs), directions and tombstones;
  - a live experiment in the log (the task-stage card);
  - three kickoffs: a draft waiting for approval (s5e3, has comp.json), an interview round
    (spaceship-titanic) and a not-entered one (house-prices); the last two have no comp.json
    yet, as in a real kickoff, and announce themselves through replayed kickoff events.
Nothing here is real data: it is for screenshots and manual checks against the read-only mock.
"""
import json
import shutil
import sys
from datetime import datetime, timedelta, timezone
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
SRC = ROOT / "fixtures" / "titanic"
NOW = datetime.now(timezone.utc)


def ts(**kw):
    return (NOW + timedelta(**kw)).strftime("%Y-%m-%dT%H:%M:%S.000Z")


def jl(path, rows, mode="a"):
    with open(path, mode) as f:
        for r in rows:
            f.write(json.dumps(r) + "\n")


def main(out):
    out = Path(out)
    if out.exists():
        shutil.rmtree(out)
    shutil.copytree(SRC, out)
    t = out / "comps" / "titanic"
    (out / "replay.jsonl").write_text("")
    with open(out / "fixture.json", "w") as f:
        json.dump({"note": "hk-app demo fixture (crates/hk-app/scripts/demo_fixture.py): made-up gates, ideas and kickoffs on the recorded titanic run", "made": ts()}, f)

    # ---- gates: one of each kind the inbox shows ----
    gates = [
        {"id": "g101", "kind": "final_pick", "status": "open", "ts": ts(hours=-20), "summary": "Final picks e0004 + e0006 (by holdout; applies 12-01 18:00 UTC if you don't decide)",
         "data": {"picks": ["e0004", "e0006"], "info": [{"exp": "e0004", "holdout": 0.8435754, "lb_sanity": 0.80143}, {"exp": "e0006", "holdout": 0.8379888, "lb_sanity": None}],
                  "due": ts(days=2, hours=20), "rule": "best holdout + least-correlated strong candidate; public LB is only a sanity check",
                  "refits": {"e0004": {"status": "done", "asis_vault": 0.8212, "refit_vault": 0.8268, "recommend": "refit", "why": "refit wins on the vault in 71% of resamples", "p_refit_loses": 0.29},
                             "e0006": {"status": "running", "why": "refit kernel on Kaggle"}},
                  "choices": {"e0004": "refit"}}},
        {"id": "g102", "kind": "plan_diff", "status": "open", "ts": ts(hours=-3), "summary": "Plan change: stack WCG with a residual-male GBM",
         "data": {"due": ts(hours=3, minutes=12), "diff": {"proposed": {"bet": "Keep WCG as the base and fit a small GBM only on adult males and solo females, where the rules say nothing; blend by holdout-fitted weights.", "champion_family": "rules + gbdt residual", "kill_criterion": "Drop the residual model if accuracy on the holdout is < 0.845 by 2026-12-05", "review_at": "2026-12-05"},
                  "rationale": "WCG fixed women and boys; 81% of the remaining holdout errors are adult males, where a GBM on fare, deck and title still separates survivors.", "expected_gain": "+0.004 to +0.011 holdout (1–2 rows)", "evidence": ["e0004 holdout 0.8436 (champion)", "e0006 residual analysis: 29 of 36 errors are adult males", "kaggle notebook mviola/titanic-wcg-knns-ensemble-0-82775-top-1"]}}},
        {"id": "g103", "kind": "cv_change", "status": "open", "ts": ts(hours=-6), "summary": "CV change stratified → group (auditor): families straddle the holdout",
         "data": {"from": {"scheme": "stratified"}, "to": {"scheme": "group", "group_col": "Surname+Ticket"}, "why": "29 families have members on both sides of the holdout; WCG reads their fate from the train side", "by": "auditor", "never_auto_applies": True}},
        {"id": "g104", "kind": "direction_drift", "status": "open", "ts": ts(hours=-2), "summary": "e0006 violates your direction D2",
         "data": {"exp": "e0006", "direction": "D2", "text": "No hand-labelled passenger lists from outside Kaggle.", "evidence": "solution.py line 41 reads a CSV of crew names fetched by the worker"}},
        {"id": "g105", "kind": "research_licence", "status": "open", "ts": ts(hours=-1), "summary": "Licence CC-BY-NC-4.0 for automl/TabPFN (idea i0012): allow its use?",
         "data": {"idea": "i0012", "repo": "automl/TabPFN", "licence": "CC-BY-NC-4.0"}},
        {"id": "g106", "kind": "submit", "status": "open", "ts": ts(minutes=-25), "summary": "LB probe e0006 (holdout 0.83799)",
         "data": {"exp": "e0006", "holdout": 0.8379888, "sha256": "5e1b0c9f4d1a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4d5e6f708192a3b4"}},
    ]
    jl(t / "gates.jsonl", gates)
    plan = json.loads((t / "plan.json").read_text())
    (t / "plan.json").write_text(json.dumps(plan, indent=2))

    # ---- ideas from every source ----
    def idea(i, src, text, status, mins, mech="", test="", fam=None, pr=2, refs=None, exp=None, reason=None):
        return {"id": i, "ts": ts(minutes=-mins), "source": src, "draft": {"text": text, "mechanism": mech, "test": test, "family": fam, "parent": None, "priority": pr, "refs": refs or []},
                "status": status, "deadline": None, "exp": exp, "reason": reason}
    jl(t / "ideas.jsonl", [
        idea("i0010", "strategist", "Residual GBM on adult males and solo females only, blended with WCG by holdout weights", "queued", 50, "WCG says nothing about adult males; their survival still depends on fare, deck and title", "holdout ≥ 0.846 and LB ≥ 0.80", "rules+gbdt", 1),
        idea("i0011", "user", "Try a k-NN on the WCG residual set (k from 5 to 25, scaled fare and age)", "queued", 40, pr=2),
        idea("i0012", "research", "TabPFN v2 on the residual set as a drop-in for the GBM", "queued", 30, "a pretrained prior-fitted transformer: strong on < 1k rows without tuning",
             "seed σ test: 5 seeds, mean holdout gain > 2σ over the GBM residual model", "tabpfn", 2, ["arxiv:2207.01848", "github:automl/TabPFN"]),
        idea("i0013", "research", "Pseudo-label the test women and boys from WCG before fitting the residual model", "rejected", 300, "self-training on high-confidence groups",
             "holdout gain > 0.005", "rules", 3, ["kaggle:231460"], reason="matches tombstone t0002 (pseudo-labelling)"),
        idea("i0014", "auditor", "Rerun e0004 under a group split to measure how much WCG leans on straddling families", "running", 12, pr=1, exp="e0007"),
    ])
    jl(t / "directions.jsonl", [
        {"id": "D1", "ts": ts(days=-1), "text": "Aim for the top 10% of the public LB, without public-notebook copying.", "class": "preference", "status": "active", "enforcement": "advisory text in the strategist's and auditor's prompts", "compiled": None, "link": None, "source": "kickoff", "escalated": False},
        {"id": "D2", "ts": ts(days=-1), "text": "No hand-labelled passenger lists from outside Kaggle.", "class": "constraint", "status": "active", "enforcement": "allowed_sources: the competition only; external_data = false", "compiled": {"external_data": False}, "link": None, "source": "kickoff", "escalated": False},
        {"id": "D3", "ts": ts(days=-1), "text": "Don't pseudo-label.", "class": "avoid", "status": "active", "enforcement": "user tombstone t0002: ideas matching \"pseudo-label\" are refused at the idea gate", "compiled": {"terms": ["pseudo-label", "pseudo label", "self-training"]}, "link": "t0002", "source": "kickoff", "escalated": False},
        {"id": "D4", "ts": ts(days=-1), "text": "Try a family-group feature early.", "class": "idea", "status": "active", "enforcement": "user idea i0003 in the reserved share", "compiled": None, "link": "i0003", "source": "kickoff", "escalated": False},
        {"id": "D5", "ts": ts(hours=-30), "text": "Prefer models I can explain in a sentence.", "class": "preference", "status": "active", "enforcement": "advisory text in the strategist's and auditor's prompts", "compiled": None, "link": None, "source": "app", "escalated": True},
    ], mode="w")
    jl(t / "tombstones.jsonl", [
        {"id": "t0001", "ts": ts(hours=-40), "claim": "Generic surname target encoding over all rows adds signal to the GBM", "reason": "e0002: no gain (Δ 0.0000, 90% CI −0.017..+0.017)", "evidence": ["e0002"], "source": "harness"},
        {"id": "t0002", "ts": ts(days=-1), "claim": "pseudo-label", "reason": "your direction D3: \"Don't pseudo-label.\"", "evidence": [], "source": "user"},
        {"id": "t0003", "ts": ts(hours=-20), "claim": "P3-female residual rules on top of WCG", "reason": "e0005: −5 rows on the holdout; refuted by its pre-registered test", "evidence": ["e0005"], "source": "strategist"},
    ], mode="w")

    # ---- a live experiment (the task-stage card) ----
    jl(t / "events.jsonl", [
        {"ts": ts(minutes=-9), "kind": "step_start", "data": {"exp": "e0007", "idea": "Rerun e0004 under a group split to measure how much WCG leans on straddling families", "parent": "e0004"}},
        {"ts": ts(minutes=-4), "kind": "kernel_push", "data": {"exp": "e0007", "mode": "smoke"}},
    ])

    # ---- kickoffs ----
    tags = {"fact": "fact", "inferred": "inferred", "answer": "answer", "default": "default", "ask": "ask"}

    def field(v, tag, ev):
        return {"value": v, "tag": tags[tag], "evidence": ev}

    def comp_json(slug, compname, metric):
        c = json.loads((t / "comp.json").read_text())
        c.update({"slug": slug, "competition": compname, "metric": metric, "approved": False, "target": "kickoff demo", "deadline": None})
        return c

    def prog(key, line, when):
        # As the service stores and pushes them (kickoff::progress_record): contract items carry
        # value, tag and evidence.
        r = {"ts": when, "key": key, "line": line}
        body = line[len(key) + 2:] if line.startswith(key + ": ") else None
        if body and line.endswith("]"):
            for word, tag in [("fact", "fact"), ("inferred", "inferred"), ("your answer", "answer"), ("default", "default"), ("ASK", "ask")]:
                pat = f" [{word}; "
                i = body.rfind(pat)
                if i >= 0:
                    r.update({"value": body[:i], "tag": tag, "evidence": body[i + len(pat):-1]})
                    break
        return r

    def kstate(slug, compname, stage, rnd, text, **kw):
        st = {"slug": slug, "competition": compname, "user_text": text, "stage": stage, "round": rnd, "max_rounds": 5, "questions": [], "answers": [], "candidates": [],
              "coverage": {}, "converged": False, "go": False, "stop_reason": None, "gate": None, "usage": {}, "notes": [], "error": None, "updated": ts(minutes=-2)}
        st.update(kw)
        return st

    # s5e3: the draft, waiting for approval (comp.json exists: it appears in comp.list).
    s5 = out / "comps" / "s5e3"
    (s5 / "kickoff").mkdir(parents=True, exist_ok=True)
    (s5 / "comp.json").write_text(json.dumps(comp_json("s5e3", "playground-series-s5e3", "auc"), indent=2))
    goals = "Aim for the top 10%.\nNo external data.\nTry TabPFN early.\nGPU: at most 6 hours a week."
    contract = {
        "metric": field("auc", "fact", "Evaluation page: \"Submissions are evaluated on area under the ROC curve\""),
        "direction": field("max", "inferred", "metric registry: auc is maximised"),
        "target": field("rainfall", "fact", "sample_submission.csv header: id,rainfall"),
        "id_col": field("id", "fact", "sample_submission.csv header: id,rainfall"),
        "task": field("binary", "inferred", "probe kernel: target dtype int64 with 2 values"),
        "cv": field("stratified", "inferred", "probe: no time or group column flagged; adversarial AUC 0.51"),
        "holdout_frac": field(0.2, "default", "harness default"),
        "n_folds": field(5, "default", "harness default"),
        "external_data": field(False, "answer", "your direction: \"No external data.\""),
        "public_code": field("ideas_only", "answer", "answer 2 (round 1)"),
        "auto_lb_probe": field(True, "default", "harness default: 1 probe per accepted champion"),
        "submission_reserve": field(2, "default", "harness default: 2 slots kept for the last two days"),
        "gpu_hours_week": field(6, "answer", "your direction: \"GPU: at most 6 hours a week.\""),
        "daily_submission_cap": field(5, "fact", "kaggle competitions list: maxDailySubmissions=5"),
        "deadline": field("2026-03-31T23:59:00Z", "fact", "kaggle competitions list: deadline"),
        "hidden_rows": field(None, "ask", "not a code competition page quote; the test file has 730 rows"),
    }
    draft = {"slug": "s5e3", "competition": "playground-series-s5e3", "contract": contract,
             "plan": {"bet": "Baseline: LightGBM on the raw columns with day-of-year sin/cos features, validated on a stratified 20% holdout; get the first holdout AUC and one CV/LB transfer point, then try TabPFN on the same features.",
                      "champion_family": "gbdt", "kill_criterion": "Drop the GBM family if its auc is below 0.86 on the holdout by 2026-12-05", "review_at": "2026-12-05"},
             "phase": "baseline",
             "directions": [
                 {"text": "Aim for the top 10%.", "class": "preference", "compiled": None, "enforcement": "advisory text in the strategist's and auditor's prompts"},
                 {"text": "No external data.", "class": "constraint", "compiled": {"external_data": False}, "enforcement": "allowed_sources: the competition only; external_data = false"},
                 {"text": "Try TabPFN early.", "class": "idea", "compiled": None, "enforcement": "a user idea in the reserved share"},
                 {"text": "GPU: at most 6 hours a week.", "class": "constraint", "compiled": {"gpu_hours_week": 6}, "enforcement": "gpu_hours_week = 6 (the GPU ledger's cap)"},
             ],
             "seed_ideas": [
                 {"text": "LightGBM baseline with day-of-year sin/cos and lagged humidity", "mechanism": "rainfall is seasonal and persistent", "test": "holdout auc > 0.86", "family": "gbdt", "parent": None, "priority": 1, "refs": ["kickoff"]},
                 {"text": "TabPFN v2 on the same features (2190 rows fit its prior)", "mechanism": "strong small-data prior", "test": "auc gain > 2σ over 5 seeds", "family": "tabpfn", "parent": None, "priority": 2, "refs": ["kickoff"]},
             ],
             "plan_errors": [], "warnings": ["hidden_rows is unknown: say it, or the package rehearsal assumes 2× the visible test"], "blockers": []}
    (s5 / "kickoff" / "draft.json").write_text(json.dumps(draft, indent=2))
    (s5 / "kickoff" / "state.json").write_text(json.dumps(kstate("s5e3", "playground-series-s5e3", "draft", 2, goals, gate="g001", stop_reason="you said go",
        answers=[{"qid": "1", "coverage": "ambition", "value": "a", "selects": "plan:top10", "label": "top 10%", "recommended": True}]), indent=2))
    jl(s5 / "gates.jsonl", [{"id": "g001", "kind": "kickoff", "status": "open", "ts": ts(minutes=-6), "summary": "Approve the kickoff draft of s5e3 (metric auc, stratified CV, 4 directions, 2 seed ideas)", "data": {}}], mode="w")
    s5_lines = list(enumerate([
        ("entered", "entered: true [fact; kaggle competitions list: userHasEntered=true]"),
        ("deadline", "deadline: 2026-03-31T23:59:00Z [fact; kaggle competitions list: deadline]"),
        ("daily_submission_cap", "daily_submission_cap: 5 [fact; kaggle competitions list: maxDailySubmissions=5]"),
        ("target", "target: rainfall [fact; sample_submission.csv header: id,rainfall]"),
        ("metric", "metric: auc [fact; Evaluation page: \"area under the ROC curve\"]"),
        ("probe", "probe kernel: 2190 rows × 12 columns, no time order between train and test → stratified CV"),
        ("feasibility", "feasibility: CPU fits (2190 rows); GPU 6 h/week of 30 h quota"),
        ("scorer", "scorer: holdout [inferred; tabular binary target, file submission]"),
        ("public_code", "public_code: ideas_only [default; playground: public notebooks are ideas, not code]"),
    ]))
    jl(s5 / "kickoff" / "progress.jsonl", [prog(k, l, ts(minutes=-30 + i)) for i, (k, l) in s5_lines], mode="w")

    # spaceship-titanic: an interview round (no comp.json yet).
    sp = out / "comps" / "spaceship-titanic" / "kickoff"
    sp.mkdir(parents=True, exist_ok=True)   # the recorded fixture may carry this kickoff already
    (sp / "progress.jsonl").write_text("")
    qs = [
        {"id": "1", "coverage": "ambition", "text": "What is the goal for this competition?", "options": [{"key": "a", "label": "Top 10% of the public LB", "selects": "plan:top10"}, {"key": "b", "label": "A medal-level score (top 3%)", "selects": "plan:medal"}, {"key": "c", "label": "A clean, explainable baseline", "selects": "plan:baseline"}], "recommended": "a"},
        {"id": "2", "coverage": "gpu", "text": "How many Kaggle GPU hours a week may it use?", "options": [{"key": "a", "label": "0: CPU only", "selects": "gpu:0"}, {"key": "b", "label": "Up to 6 h", "selects": "gpu:6"}, {"key": "c", "label": "Up to 20 h", "selects": "gpu:20"}], "recommended": "b"},
        {"id": "3", "coverage": "public_code", "text": "Public notebooks: how may it use them?", "options": [{"key": "a", "label": "Ideas only (never copy code)", "selects": "pc:ideas_only"}, {"key": "b", "label": "Copy with attribution", "selects": "pc:allowed"}], "recommended": "a"},
        {"id": "4", "coverage": "hypotheses", "text": "Which first bet should the plan start from?", "options": [{"key": "a", "label": "CatBoost on cabin deck/side/number plus spend totals", "selects": "cand:c1"}, {"key": "b", "label": "LightGBM on raw columns, then group features", "selects": "cand:c2"}], "recommended": "a"},
    ]
    (sp / "state.json").write_text(json.dumps(kstate("spaceship-titanic", "spaceship-titanic", "interview", 2, "Beat 0.81 on the LB.\nNo external data.", questions=qs,
        coverage={"ambition": {"status": "open", "by": ""}, "gpu": {"status": "open", "by": ""}, "public_code": {"status": "open", "by": ""}, "hypotheses": {"status": "open", "by": ""}, "external_data": {"status": "resolved", "by": "your text"}, "no_gos": {"status": "resolved", "by": "answer 1"}},
        answers=[{"qid": "1", "coverage": "no_gos", "value": "a", "selects": "x", "label": "none", "recommended": True}]), indent=2))

    # house-prices: not entered (no comp.json yet).
    hp = out / "comps" / "house-prices" / "kickoff"
    hp.mkdir(parents=True, exist_ok=True)
    (hp / "progress.jsonl").write_text("")
    (hp / "state.json").write_text(json.dumps(kstate("house-prices", "house-prices-advanced-regression-techniques", "needs_entry", 0, "RMSLE under 0.12."), indent=2))

    # The replay announces the two workspaces without comp.json (as the live service would).
    rep = []
    at = 200
    for k, l in [("entered", "entered: false [fact; kaggle competitions list: userHasEntered=false]"), ("deadline", "deadline: none (a getting-started competition) [fact; kaggle competitions list]")]:
        rep.append({"at_ms": at, "topic": "kickoff", "kind": "kickoff.progress", "slug": "house-prices", "data": prog(k, l, ts())})
        jl(hp / "progress.jsonl", [prog(k, l, ts(minutes=-3))])
        at += 100
    for k, l in [("entered", "entered: true [fact; kaggle competitions list: userHasEntered=true]"), ("deadline", "deadline: none [fact; kaggle competitions list]"), ("target", "target: Transported [fact; sample_submission.csv header: PassengerId,Transported]"),
                 ("metric", "metric: accuracy [fact; Evaluation page: \"classification accuracy\"]"), ("probe", "probe kernel: 8693 rows, PassengerId encodes groups (gggg_pp) → group flag"),
                 ("cv", "cv: stratified_group [inferred; probe: group gggg in PassengerId]"), ("feasibility", "feasibility: CPU fits; GPU optional"), ("scorer", "scorer: holdout [inferred; file submission]")]:
        rep.append({"at_ms": at, "topic": "kickoff", "kind": "kickoff.progress", "slug": "spaceship-titanic", "data": prog(k, l, ts())})
        jl(sp / "progress.jsonl", [prog(k, l, ts(minutes=-3))])
        at += 100
    rep.append({"at_ms": at, "topic": "kickoff", "kind": "kickoff.questions", "slug": "spaceship-titanic", "data": {"round": 2, "questions": qs}})
    jl(out / "replay.jsonl", rep, mode="w")
    print(out)


if __name__ == "__main__":
    main(sys.argv[1] if len(sys.argv) > 1 else "/tmp/hk-app-demo")
