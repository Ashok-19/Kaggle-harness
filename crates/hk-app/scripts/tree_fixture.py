#!/usr/bin/env python3
"""Add a synthetic competition "forest" with 150 experiments to a mock-serve fixture dir, for the
trajectory-tree screenshots and bench (docs/app-visual.md (a), M6).

    python3 tree_fixture.py FIXTURE_DIR

Nine idea families, parent chains within each family, debug rounds, refuted and blocked pivots
(worker_refuted / worker_blocked events), a few promotions along one chain (the champion path),
two polish runs and one experiment in flight. Deterministic.
"""
import json
import os
import random
import sys
from datetime import datetime, timedelta, timezone

fx = sys.argv[1]
root = os.path.join(fx, "comps", "forest")
os.makedirs(root, exist_ok=True)
rnd = random.Random(7)
t0 = datetime(2026, 11, 24, 8, 0, tzinfo=timezone.utc)
FAMILIES = [
    "gbdt target encoding", "wcg rules", "knn residual", "stacking blend", "feature crosses",
    "catboost depth", "pseudo labels", "neural tabular", "age imputation",
]


def ts(t):
    return t.isoformat().replace("+00:00", "Z")


rows, events, ideas = [], [], []
last_in = {}
best = 0.78
champion = None
for i in range(150):
    exp = f"e{i + 1:04d}"
    t = t0 + timedelta(minutes=37 * i)
    fam = FAMILIES[min(int(rnd.expovariate(0.45)), len(FAMILIES) - 1)]
    parent = last_in.get(fam) if rnd.random() < 0.8 else None
    status, failure, holdout, champ = "scored", None, None, False
    r = rnd.random()
    debug = 1 if rnd.random() < 0.15 else 0
    if r < 0.12:
        status, failure = "worker_failed", "refuted: " + rnd.choice(["no gain on the holdout", "leaks the target", "CV and LB disagree"])
        events.append({"ts": ts(t + timedelta(minutes=5)), "kind": "worker_refuted", "data": {"exp": exp, "claim": failure[9:], "tombstone": f"t{i}"}})
    elif r < 0.17:
        status, failure = "worker_failed", "blocked: needs a GPU this week"
        events.append({"ts": ts(t + timedelta(minutes=5)), "kind": "worker_blocked", "data": {"exp": exp, "evidence": "GPU quota used up"}})
    elif r < 0.25:
        status, failure = rnd.choice(["lint_failed", "smoke_failed", "run_failed"]), "kernel error"
    else:
        holdout = round(0.78 + rnd.random() * 0.05 + i * 0.0003, 4)
        if holdout > best and fam == "wcg rules":
            best, champ, champion = holdout, True, exp
    if 0 < r < 0.12 and rnd.random() < 0.5:
        # A pivot before the final refutation: a second refuted event earlier.
        events.append({"ts": ts(t + timedelta(minutes=2)), "kind": "worker_refuted", "data": {"exp": exp, "claim": "first variant: no gain", "tombstone": f"p{i}"}})
    idea = f"{fam}: variant {i}"
    if i in (120, 141):
        idea, fam = f"polish:{champion or 'e0001'}:{i}", "polish"
    rows.append({"exp": exp, "ts": ts(t), "idea": idea, "parent": parent, "status": status, "holdout": holdout, "pred_hash": None, "runtime_s": 60.0 + i,
                 "kernel_ref": f"u/hk-forest-{exp}-f", "failure": failure, "notes": "", "usage": {"input_tokens": 1, "output_tokens": 500, "cache_read_tokens": 0, "cache_creation_tokens": 0, "cost_usd": 0.05, "turns": 4},
                 "debug_rounds": debug, "spot_check": True, "banked": holdout is not None, "champion": champ, "kit_sha": "k", "family": fam if fam != "polish" else None})
    if fam != "polish":
        last_in[fam] = exp
events.sort(key=lambda e: e["ts"])
events.insert(0, {"ts": ts(t0 - timedelta(hours=1)), "kind": "frontier", "data": {"top": [0.86, 0.85, 0.845]}})
# One experiment in flight (an idea running with no ledger row yet).
ideas.append({"id": "i0151", "ts": ts(t0 + timedelta(minutes=37 * 150)), "source": "strategist", "draft": {"text": "wcg rules: variant 150 with the fare bins", "mechanism": "m", "test": "t", "family": "wcg rules", "parent": champion},
              "status": "running", "deadline": None, "exp": "e0151", "reason": None})

# stages.jsonl (the funnel): each experiment's path up to where it stopped.
ORDER = ["worker", "lint", "smoke", "full", "score", "audit", "applied"]
STOP = {"lint_failed": "lint", "smoke_failed": "smoke", "run_failed": "full"}
stages = []
for r in rows:
    t = datetime.fromisoformat(r["ts"].replace("Z", "+00:00"))
    if r["status"] == "worker_failed":
        last, detail = "worker", r["failure"]
    elif r["status"] in STOP:
        last, detail = STOP[r["status"]], rnd.choice(["lint: hard-coded .cuda()", "kernel error: out of memory", "timeout after 3 h"]) if r["status"] != "lint_failed" else "lint: hard-coded .cuda()"
    else:
        last, detail = "applied", ""
    for k, s in enumerate(ORDER[: ORDER.index(last) + 1]):
        st = t + timedelta(minutes=3 * k)
        stages.append({"slug": "forest", "exp": r["exp"], "stage": s, "status": "started", "ts": ts(st), "detail": "", "lane": "holdout"})
        failed = s == last and last != "applied"
        stages.append({"slug": "forest", "exp": r["exp"], "stage": s, "status": "failed" if failed else "done", "ts": ts(st + timedelta(minutes=2)), "detail": detail if failed else "", "lane": "holdout"})
stages.append({"slug": "forest", "exp": "e0151", "stage": "worker", "status": "started", "ts": ts(t0 + timedelta(minutes=37 * 150)), "detail": "idea i0151", "lane": "holdout"})
with open(os.path.join(root, "stages.jsonl"), "w") as f:
    f.writelines(json.dumps(s) + "\n" for s in stages)

with open(os.path.join(root, "ledger.jsonl"), "w") as f:
    f.writelines(json.dumps(r) + "\n" for r in rows)
with open(os.path.join(root, "events.jsonl"), "w") as f:
    f.writelines(json.dumps(e) + "\n" for e in events)
with open(os.path.join(root, "ideas.jsonl"), "w") as f:
    f.writelines(json.dumps(i) + "\n" for i in ideas)
src = os.path.join(fx, "comps", "titanic")
comp = json.load(open(os.path.join(src, "comp.json")))
comp.update({"slug": "forest", "competition": "forest", "target": "top 3% on the private leaderboard", "target_score": 0.85, "roles": {}})
json.dump(comp, open(os.path.join(root, "comp.json"), "w"))
state = json.load(open(os.path.join(src, "state.json")))
state.update({"champion": {"exp": champion, "holdout": best, "lb": None}, "next_exp_seq": 151, "transfer": []})
json.dump(state, open(os.path.join(root, "state.json"), "w"))
for name in ("plan.json", "mission.md"):
    p = os.path.join(src, name)
    if os.path.exists(p):
        with open(p) as a, open(os.path.join(root, name), "w") as b:
            b.write(a.read())
# Live occupancy (M8): two Claude slots and four Kaggle sessions held by forest and titanic,
# one competition waiting for a GPU. Slot files name pid 1 (always alive) with no start time.
now = datetime.now(timezone.utc)
locks = os.path.join(fx, "locks")
os.makedirs(os.path.join(locks, "sessions"), exist_ok=True)
for i, (slug, mins) in enumerate([("forest", 50), ("titanic", 12)]):
    with open(os.path.join(locks, f"claude-slot-{i}.lock"), "w") as f:
        f.write(f"1 - {slug} {int((now - timedelta(minutes=mins)).timestamp())}")
for n, (kind, comp, exp, mins) in enumerate([("cpu", "forest", "e0149", 95), ("cpu", "forest", "e0150", 40), ("cpu", "titanic", "e0007", 25), ("gpu", "forest", "e0151", 70)]):
    rec = {"id": f"x{n}", "kind": kind, "comp": comp, "kref": f"user/hk-{comp}-{exp}-f", "pid": 1, "taken": ts(now - timedelta(minutes=mins)), "expires": ts(now + timedelta(hours=2))}
    with open(os.path.join(locks, "sessions", f"k-x{n}.json"), "w") as f:
        json.dump(rec, f)
with open(os.path.join(locks, "sessions", "w-gpu-titanic-1.json"), "w") as f:
    json.dump({"comp": "titanic", "kind": "gpu", "pid": 1, "ts": ts(now)}, f)
print(f"forest: {len(rows)} experiments, champion {champion} at {best}")
