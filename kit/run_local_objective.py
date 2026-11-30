"""Local check of an exact_objective solution: build() then an evaluation of what it built.

Usage, from work/ (with the harness's Python 3.13, which the jail exposes as $HK_PY):
    $HK_PY _sample/run_local.py <exp>/solution.py [--task dfthcsos] [--mode smoke] [--workers 1] [--keep DIR]

Expects next to this file: hk.py (the kit), hk_config.json, evaluator.py (the harness evaluator), and
the competition data at hk_config.json's comp_dir (read-only; sample_submission/dqi.kmb is not in
the local mirror, so dqi's reference artifact is unavailable locally). Every candidate build()
wrote (out_dir itself, or out_dir/c0..c2) is checked; tasks it did not build are scored from the
reference costs (or the champion's, when the harness put them in hk_config.json's "fallback").
A candidate byte-identical to the task champion (hk.champion_info) gets a warning: it is recorded
as no change, not verified.
Costs are under the competition's score salt only (the harness's audit salts are never available
here). Local is light: the check is smoke-only with 1 verifier worker. Full shots (many minutes
per task) run in the harness's Kaggle verify kernel after `experiment_submit`.
"""
import argparse
import importlib.util
import inspect
import json
import os
import shutil
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)


def fail(msg):
    print("LOCAL_CHECK FAILED: " + msg)
    sys.exit(1)


def candidate_roots(out, ev, tasks):
    roots = []
    if any(ev.task_artifacts(out, t) for t in tasks):
        roots.append(("c0", out))
    for k in range(6):
        d = os.path.join(out, "c%d" % k)
        if os.path.isdir(d) and not any(r[0] == "c%d" % k for r in roots):
            roots.append(("c%d" % k, d))
    return roots


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("solution")
    ap.add_argument("--task", "--tasks", dest="tasks", default=None,
                    help="task(s) to ask build() for, comma-separated (default: hk.TARGET_TASKS)")
    ap.add_argument("--mode", default="smoke", help="smoke only (local is light)")
    ap.add_argument("--full", action="store_true", help=argparse.SUPPRESS)
    ap.add_argument("--workers", type=int, default=1, help="must be 1 (local is light)")
    ap.add_argument("--keep", default=None, help="copy the built artifacts to this directory")
    a = ap.parse_args()
    if a.full or a.mode != "smoke" or a.workers != 1:
        fail("local checks are smoke-only and use 1 worker (local is light); full verification runs on Kaggle after experiment_submit")
    mode = "smoke"

    import hk  # noqa: E402
    spec = importlib.util.spec_from_file_location("hk_evaluator", os.path.join(HERE, "evaluator.py"))
    ev = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(ev)
    tasks = a.tasks.split(",") if a.tasks else list(hk.TARGET_TASKS or ev.TASKS)
    bad = [t for t in tasks if t not in ev.TASKS]
    if bad:
        fail("unknown tasks %s (known: %s)" % (bad, list(ev.TASKS)))
    cfg = {}
    try:
        with open(os.path.join(HERE, "hk_config.json")) as f:
            cfg = json.load(f)
    except (OSError, ValueError):
        pass
    salt = cfg.get("score_salt") or None

    path = os.path.abspath(a.solution)
    spec = importlib.util.spec_from_file_location("solution", path)
    sol = importlib.util.module_from_spec(spec)
    sys.modules["solution"] = sol
    spec.loader.exec_module(sol)
    build = getattr(sol, "build", None)
    if not callable(build):
        fail("solution has no build(out_dir, tasks=None)")
    out = tempfile.mkdtemp(prefix="hk_local_build_")
    hk.OUT_DIR = out  # hk.anytime's default out_dir (its local search stops after hk.LOCAL_ANYTIME_S)
    t0 = time.time()
    ps = list(inspect.signature(build).parameters.values())
    if any(p.name == "tasks" for p in ps) or len(ps) >= 2:
        build(out, list(tasks))
    else:
        build(out)
    t_build = time.time() - t0
    roots = candidate_roots(out, ev, tasks)
    if not roots:
        fail("build() wrote no artifacts for %s (write them into out_dir or out_dir/c0..c2)" % tasks)
    fb = cfg.get("fallback") or {}
    best, failed = None, []
    for cand, root in roots:
        built = [t for t in ev.TASKS if ev.task_artifacts(root, t) and t in tasks]
        if not built:
            continue
        for t in built:
            want = (hk.champion_info(t) or {}).get("sha256")
            if want and ev.sha_files(root, ev.task_artifacts(root, t)) == want:
                print("WARNING: candidate %s's %s files are byte-identical to the champion (%s): the harness records"
                      " this as no change and verifies nothing. Change the circuit before submitting." % (cand, t, want[:12]))
        t1 = time.time()
        r = ev.evaluate(root, built, mode=mode, fallback=fb, comp_dir=hk.COMP_DIR,
                        salts=[salt] if salt else None, workers=a.workers)
        comps = {t: {k: c.get(k) for k in ("source", "cost", "ratio", "seconds")} for t, c in r["components"].items()}
        print(json.dumps({"candidate": cand, "components": comps, "errors": r["errors"]}, indent=1, default=str))
        if not r["valid"]:
            failed.append("%s: %s" % (cand, "; ".join(r["errors"])[:1500]))
            continue
        print("candidate %s: score=%.5f (%s mode), built %s, evaluate %.1fs" % (cand, r["score"], r["mode"], built, time.time() - t1))
        if best is None or r["score"] > best[1]:
            best = (cand, r["score"])
    if a.keep:
        shutil.copytree(out, a.keep, dirs_exist_ok=True)
    shutil.rmtree(out, ignore_errors=True)
    if failed:
        fail(" | ".join(failed)[:3000])
    if best is None:
        fail("no candidate built any of %s" % tasks)
    print("LOCAL_CHECK ok: best %s score=%.5f (%s mode, higher is better), built %s; build %.1fs"
          % (best[0], best[1], mode, tasks, t_build))
    print("Note: smoke costs are approximate (fewer shots); the harness verifies the kernel's artifacts at full shots"
          " and under extra hidden salts before anything is promoted.")


main()
