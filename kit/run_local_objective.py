"""Local check of an exact_objective solution: build() then a smoke evaluation of what it built.

Usage, from work/:
    <python3.13> _sample/run_local.py <exp>/solution.py [--tasks invsqrt,dfthcsos] [--full] [--keep DIR]

Expects next to this file: hk.py (the kit), hk_config.json, evaluator.py (the harness evaluator) and
comp/ (or hk_config.json's comp_dir) holding the competition data the evaluator needs. Tasks the
solution does not build are scored from the reference costs (or the champion's, when the harness
put them in hk_config.json's "fallback"). Smoke shots by default; --full runs the full shot counts
(invsqrt takes minutes on 16 cores; dqi needs several GB of RAM per worker).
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


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("solution")
    ap.add_argument("--tasks", default=None, help="comma-separated tasks to ask build() for (default: hk.TARGET_TASKS)")
    ap.add_argument("--full", action="store_true", help="full shot counts instead of smoke")
    ap.add_argument("--keep", default=None, help="copy the built artifacts to this directory")
    a = ap.parse_args()

    import hk  # noqa: E402
    spec = importlib.util.spec_from_file_location("hk_evaluator", os.path.join(HERE, "evaluator.py"))
    ev = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(ev)
    tasks = a.tasks.split(",") if a.tasks else list(hk.TARGET_TASKS or ev.TASKS)
    bad = [t for t in tasks if t not in ev.TASKS]
    if bad:
        fail("unknown tasks %s (known: %s)" % (bad, list(ev.TASKS)))

    path = os.path.abspath(a.solution)
    spec = importlib.util.spec_from_file_location("solution", path)
    sol = importlib.util.module_from_spec(spec)
    sys.modules["solution"] = sol
    spec.loader.exec_module(sol)
    build = getattr(sol, "build", None)
    if not callable(build):
        fail("solution has no build(out_dir, tasks=None)")
    out = tempfile.mkdtemp(prefix="hk_local_build_")
    t0 = time.time()
    ps = list(inspect.signature(build).parameters.values())
    if any(p.name == "tasks" for p in ps) or len(ps) >= 2:
        build(out, list(tasks))
    else:
        build(out)
    t_build = time.time() - t0
    built = [t for t in ev.TASKS if ev.task_artifacts(out, t)]
    if not built:
        fail("build() wrote no artifacts for %s" % tasks)
    cfg_fb = {}
    try:
        with open(os.path.join(HERE, "hk_config.json")) as f:
            cfg_fb = json.load(f).get("fallback") or {}
    except (OSError, ValueError):
        pass
    t1 = time.time()
    r = ev.evaluate(out, built, mode="full" if a.full else "smoke", fallback=cfg_fb, comp_dir=hk.COMP_DIR)
    if a.keep:
        shutil.copytree(out, a.keep, dirs_exist_ok=True)
    shutil.rmtree(out, ignore_errors=True)
    comps = {t: {k: c.get(k) for k in ("source", "cost", "ratio", "seconds")} for t, c in r["components"].items()}
    print(json.dumps({"components": comps, "errors": r["errors"]}, indent=1, default=str))
    if not r["valid"]:
        fail("; ".join(r["errors"])[:3000])
    print("LOCAL_CHECK ok: score=%.5f (%s mode, higher is better), built %s; build %.1fs, evaluate %.1fs"
          % (r["score"], r["mode"], built, t_build, time.time() - t1))
    print("Note: smoke costs are approximate (fewer shots, harness salt); the kernel's full run is the score.")


main()
