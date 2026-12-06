#!/usr/bin/env python3
"""Two runs for Live-tab screenshots, added to a mock-serve fixture (shots-noinput.sh, LIVE_FX=1):

- titanic/runs/adapter_author-20261128-100000: Claude Code engine, Opus with hidden thinking,
  a long tool output, a failed call, and thinking still going at the end (the pulse);
- titanic/runs/strategist-20261128-110000: the own engine (plain built-in names, hk tools,
  exact output tokens from system/usage lines, cleared tool results), finished.

Usage: live_fixture.py FIXTURE_DIR
"""
import json
import os
import sys

root = sys.argv[1]
runs = os.path.join(root, "comps", "titanic", "runs")


def write(run, lines, meta, limits):
    d = os.path.join(runs, run)
    os.makedirs(d, exist_ok=True)
    with open(os.path.join(d, "transcript.jsonl"), "w") as f:
        for l in lines:
            f.write(json.dumps(l) + "\n")
    with open(os.path.join(d, "run.json"), "w") as f:
        json.dump(meta, f)
    with open(os.path.join(d, "limits.txt"), "w") as f:
        f.write(limits)


def asst(mid, ts, blocks, usage, **extra):
    return dict({"type": "assistant", "timestamp": ts, "message": {"id": mid, "role": "assistant", "model": "claude-opus-5-5", "content": blocks, "usage": usage}}, **extra)


def res(ts, tid, text, err=False):
    return {"type": "user", "timestamp": ts, "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": tid, "is_error": err, "content": text}]}}


u = lambda i, r, w, o: {"input_tokens": i, "cache_read_input_tokens": r, "cache_creation_input_tokens": w, "output_tokens": o}
think = lambda n: [{"type": "system", "subtype": "thinking_tokens", "estimated_tokens": e} for e in range(100, n + 1, 100)]
describe = "\n".join(f"{c:<12} {t:<8} nulls={n}" for c, t, n in [("PassengerId", "int64", 0), ("Survived", "int64", 0), ("Pclass", "int64", 0), ("Name", "object", 0), ("Sex", "object", 0), ("Age", "float64", 177), ("SibSp", "int64", 0), ("Parch", "int64", 0), ("Ticket", "object", 0), ("Fare", "float64", 0), ("Cabin", "object", 687), ("Embarked", "object", 2)])
long_out = describe + "\n" + "\n".join(f"row {i}: {i * 7 % 891} {('male', 'female')[i % 2]} {20 + i % 40}.0" for i in range(1, 60))
trace = "Traceback (most recent call last):\n  File \"work/adapter_test.py\", line 41, in test_metric\n    assert abs(score(y, p) - 0.7871) < 1e-9\nAssertionError: 0.7868 != 0.7871 (the metric rounds before averaging?)"
a = [
    {"type": "system", "subtype": "init", "model": "claude-opus-5-5", "tools": ["Bash", "Read", "Edit", "Write", "Glob", "Grep"]},
    {"type": "user", "timestamp": "2026-11-28T10:00:01Z", "message": {"role": "user", "content": "Write the titanic adapter: data loading, the unit of generalisation and the metric exactly as Kaggle scores it."}},
    *think(2400),
    asst("m1", "2026-11-28T10:00:40Z", [{"type": "thinking", "thinking": "", "signature": "s"}], u(2, 0, 7314, 8), thinking_duration_ms=38_600),
    asst("m1", "2026-11-28T10:00:41Z", [{"type": "text", "text": "I'll start by looking at the data and the sample submission, then write the metric and test it against Kaggle's scoring."}], u(2, 0, 7314, 8)),
    asst("m1", "2026-11-28T10:00:42Z", [{"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "python3 -c \"import pandas as pd; d = pd.read_csv('/kaggle/input/titanic/train.csv'); print(d.dtypes); print(d.isna().sum())\"", "description": "Columns, types and nulls"}}], u(2, 0, 7314, 8)),
    {"type": "tool_progress", "tool_use_id": "t1", "tool_name": "Bash", "elapsed_time_seconds": 3.1},
    res("2026-11-28T10:00:46Z", "t1", long_out),
    asst("m2", "2026-11-28T10:01:10Z", [{"type": "tool_use", "id": "t2", "name": "Edit", "input": {"file_path": "work/adapter.py", "old_string": "def score(y, p):\n    return (y == p).mean()", "new_string": "def score(y, p):\n    # Kaggle: accuracy over all rows, no rounding\n    return float((np.asarray(y) == np.asarray(p)).mean())"}}], u(3, 7314, 5513, 2)),
    res("2026-11-28T10:01:11Z", "t2", "The file work/adapter.py has been updated."),
    asst("m3", "2026-11-28T10:01:30Z", [{"type": "tool_use", "id": "t3", "name": "Bash", "input": {"command": "python3 -m pytest work/adapter_test.py -x -q"}}], u(2, 12827, 4852, 8)),
    res("2026-11-28T10:01:39Z", "t3", trace, err=True),
    *think(9300),
]
write("adapter_author-20261128-100000", a, {"role": "adapter_author", "model": "claude-opus-5-5", "effort": "high", "engine": "claude"},
      "unit hk-adapter_author-d94c7a5b4b40.scope (slice hk.slice)\nprofile default: 4 cores, 4 GB RAM, GPU on (≤ 3072 MiB VRAM), 512 tasks, work/ ≤ 2 GB, /tmp 1024 MiB\n")

s = [
    {"type": "system", "subtype": "init", "model": "claude-sonnet-5-5", "tools": ["mcp__hk__Read", "mcp__hk__goal_show", "mcp__hk__ledger_query"]},
    asst("s1", "2026-11-28T11:00:05Z", [{"type": "thinking", "thinking": "The ledger shows the WCG rules on the residual males are the strongest lever; check the plan before queueing.", "signature": "s"}], u(3, 0, 9000, 40)),
    asst("s1", "2026-11-28T11:00:06Z", [{"type": "tool_use", "id": "g1", "name": "mcp__hk__goal_show", "input": {}}, {"type": "tool_use", "id": "g2", "name": "mcp__hk__ledger_query", "input": {"top": 5, "sort": "holdout"}}], u(3, 0, 9000, 40)),
    {"type": "system", "subtype": "usage", "message_id": "s1", "output_tokens": 412},
    res("2026-11-28T11:00:07Z", "g1", "Objective: accuracy on the holdout, higher is better. Target: top 10%."),
    res("2026-11-28T11:00:07Z", "g2", "e0004 0.8436 champion\ne0006 0.8402\ne0005 0.8317"),
    {"type": "system", "subtype": "clear", "from": 141000, "to": 38000},
    asst("s2", "2026-11-28T11:00:30Z", [{"type": "text", "text": "Next: **WCG rules on the residual males** (e0007), then a CatBoost blend if it holds."}], u(5, 9000, 1200, 60)),
    {"type": "system", "subtype": "usage", "message_id": "s2", "output_tokens": 188},
    {"type": "result", "subtype": "success", "is_error": False, "num_turns": 2, "total_cost_usd": 0.06, "duration_ms": 31000, "result": "queued e0007",
     "usage": {"input_tokens": 8, "output_tokens": 600, "cache_read_input_tokens": 9000, "cache_creation_input_tokens": 10200}, "modelUsage": {"claude-sonnet-5-5": {"contextWindow": 1000000}}},
]
write("strategist-20261128-110000", s, {"role": "strategist", "model": "claude-sonnet-5-5", "effort": "medium", "engine": "own"}, "profile default: 2 cores, 2 GB RAM\nown engine: 2 tool calls, outcome success\n")
print("live fixture: 2 runs")
