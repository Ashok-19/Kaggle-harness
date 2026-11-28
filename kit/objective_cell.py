"""hk objective score cell (exact_objective scorer). Runs inside the kernel.

The kernel script execs this source first and calls `main(kit_src, solution_src, evaluator_src)`.
Agent code never runs in this process: `build(out_dir, tasks)` runs in a child Python process
(own session, killed with its process group afterwards), from private copies of the kit and the
solution. This process then stages the artifacts, verifies them with the harness evaluator (its
own snapshot, exec'd here before anything else), writes the outputs and prints one HK_RESULT line.

Outputs in the working directory:
    hk_eval.json               the evaluator's full result
    hk_artifacts/<task>.zip    full mode: each built task's files (for chaining as a fallback)
    hk_artifacts/manifest.json full mode: exp, evaluator sha, per task: sha256, cost, files
    submission.zip             full mode: every task, in the competition's submission layout
                               (built tasks from this run, the others from their fallback)
"""
import copy
import hashlib
import json
import os
import shutil
import signal
import stat
import subprocess
import sys
import tempfile
import time
import traceback
import zipfile

_T0 = time.time()
_CFG = copy.deepcopy(HK_CONFIG)  # noqa: F821 (set by the kernel script)
_PY = sys.executable
_ENV = dict(os.environ)

_BUILD_RUNNER = r'''
import importlib.util, inspect, json, sys, traceback
kitdir, solpath, out_dir, errpath, tasks = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4], json.loads(sys.argv[5])
sys.path.insert(0, kitdir)
try:
    import hk
    spec = importlib.util.spec_from_file_location("solution", solpath)
    sol = importlib.util.module_from_spec(spec)
    sys.modules["solution"] = sol
    spec.loader.exec_module(sol)
    build = getattr(sol, "build", None)
    if not callable(build):
        raise TypeError("solution.py defines no build(out_dir, tasks=None)")
    ps = list(inspect.signature(build).parameters.values())
    takes_tasks = any(p.name == "tasks" for p in ps) or len(ps) >= 2 or any(p.kind == p.VAR_POSITIONAL for p in ps)
    if takes_tasks:
        build(out_dir, list(tasks))
    else:
        build(out_dir)
except BaseException:
    with open(errpath, "w") as f:
        f.write(traceback.format_exc())
    sys.exit(3)
'''


def _sha_files(root, rels):
    h = hashlib.sha256()
    for r in sorted(rels):
        h.update(r.encode() + b"\0")
        with open(os.path.join(root, r), "rb") as f:
            for block in iter(lambda: f.read(1 << 20), b""):
                h.update(block)
        h.update(b"\0")
    return h.hexdigest()


def _copy_regular(src_root, rel, dst_root):
    src = os.path.join(src_root, rel)
    st = os.lstat(src)
    if not stat.S_ISREG(st.st_mode) or st.st_nlink > 1:
        raise ValueError("%s must be a regular file, not a link or a special file" % rel)
    dst = os.path.join(dst_root, rel)
    os.makedirs(os.path.dirname(dst), exist_ok=True)
    shutil.copyfile(src, dst)


def _zip(path, root, rels):
    tmp = path + ".part"
    with zipfile.ZipFile(tmp, "w", zipfile.ZIP_DEFLATED, compresslevel=1, allowZip64=True) as z:
        for r in sorted(rels):
            z.write(os.path.join(root, r), r)
    os.replace(tmp, path)


def _kill_group(pid):
    try:
        os.killpg(pid, signal.SIGKILL)
    except (ProcessLookupError, PermissionError, OSError):
        pass


def _run_build(kit_src, solution_src, priv, out_dir, tasks, budget_s, comp_dir):
    kitdir, soldir, cwd = (os.path.join(priv, d) for d in ("kit", "sol", "cwd"))
    for d in (kitdir, soldir, cwd, out_dir):
        os.makedirs(d, exist_ok=True)
    child_keys = ("competition", "slug", "scorer", "metric", "direction", "exp", "mode", "seed", "kit_sha",
                  "id_col", "target_cols", "task", "tasks", "target_tasks")
    ccfg = {k: _CFG.get(k) for k in child_keys}
    ccfg.update(time_budget_s=budget_s, comp_dir=comp_dir)
    with open(os.path.join(kitdir, "hk.py"), "w") as f:
        f.write(kit_src)
    with open(os.path.join(kitdir, "hk_config.json"), "w") as f:
        json.dump(ccfg, f)
    sol = os.path.join(soldir, "solution.py")
    with open(sol, "w") as f:
        f.write(solution_src)
    errpath = os.path.join(priv, "build_error.txt")
    env = {k: v for k, v in _ENV.items() if not k.startswith("HK_")}
    p = subprocess.Popen([_PY, "-B", "-c", _BUILD_RUNNER, kitdir, sol, out_dir, errpath, json.dumps(tasks)],
                         cwd=cwd, env=env, start_new_session=True)
    try:
        code = p.wait(timeout=max(60.0, budget_s + 120.0))
    except subprocess.TimeoutExpired:
        _kill_group(p.pid)
        p.wait()
        raise RuntimeError("build() exceeded its time budget of %.0f s (hk.time_left() counts it down)" % budget_s)
    finally:
        _kill_group(p.pid)
    if code != 0:
        err = ""
        if os.path.exists(errpath):
            with open(errpath) as f:
                err = f.read()
        raise RuntimeError("build() failed (exit %s):\n%s" % (code, err[-2500:] or "no traceback (killed or os._exit?)"))


def _find_artifact_zip(task, fb):
    """A fallback task's zip from an attached source holding hk_artifacts/manifest.json (exp + sha match)."""
    root = _ENV.get("HK_INPUT_DIR", "/kaggle/input")
    want_exp, want_sha = fb.get("source"), fb.get("sha256")
    for d, dirs, files in os.walk(root):
        if os.path.basename(d) == "hk_artifacts" and "manifest.json" in files:
            try:
                with open(os.path.join(d, "manifest.json")) as f:
                    man = json.load(f)
            except (OSError, ValueError):
                continue
            t = (man.get("tasks") or {}).get(task) or {}
            if man.get("exp") == want_exp and (not want_sha or t.get("sha256") == want_sha):
                z = os.path.join(d, task + ".zip")
                if os.path.exists(z):
                    return z
        depth = 0 if d == root else len(os.path.relpath(d, root).split(os.sep))
        dirs[:] = [] if depth >= 6 else [x for x in dirs if x not in ("verifiers", "kickmix", "sample_submission")]
    return None


def _assemble_submission(ev, comp_dir, stage, built, fallback, full_dir):
    """Lay out every task under full_dir; return (rels, sources) or raise with the missing tasks."""
    rels, sources, missing = [], {}, []
    for t in ev.TASKS:
        if t in built:
            files = ev.task_artifacts(stage, t)
            for r in files:
                _copy_regular(stage, r, full_dir)
            sources[t] = "built"
        else:
            fb = fallback.get(t)
            if fb and fb.get("source") not in (None, "reference"):
                z = _find_artifact_zip(t, fb)
                if z is None:
                    missing.append("%s (fallback %s not attached)" % (t, fb.get("source")))
                    continue
                with zipfile.ZipFile(z) as zz:
                    names = [n for n in zz.namelist() if not n.endswith("/")]
                    for n in names:
                        if n.startswith("/") or ".." in n.split("/"):
                            raise ValueError("unsafe path %r in %s" % (n, z))
                    zz.extractall(full_dir, names)
                files = ev.task_artifacts(full_dir, t)
                if fb.get("sha256") and _sha_files(full_dir, files) != fb["sha256"]:
                    raise ValueError("fallback artifact for %s does not match its sha256" % t)
                sources[t] = "fallback:%s" % fb.get("source")
            else:
                base, files = ev.reference_artifacts(comp_dir, t)
                if not files:
                    missing.append("%s (no reference artifact)" % t)
                    continue
                for r in files:
                    dst = os.path.join(full_dir, r)
                    os.makedirs(os.path.dirname(dst), exist_ok=True)
                    shutil.copyfile(os.path.join(base, r), dst)
                sources[t] = "reference"
        rels += ev.task_artifacts(full_dir, t)
    if missing:
        raise FileNotFoundError("cannot assemble a complete submission: " + "; ".join(missing))
    return rels, sources


def _run(kit_src, solution_src, ev, res):
    cfg = _CFG
    mode = cfg["mode"]
    work = _ENV.get("HK_WORK_DIR", "/kaggle/working")
    os.makedirs(work, exist_ok=True)
    comp_dir = ev.find_comp_dir(_ENV.get("HK_COMP_DIR") or _ENV.get("HK_INPUT_DIR") or None)
    tasks_all = list(ev.TASKS)
    target = [t for t in (cfg.get("target_tasks") or tasks_all)]
    bad = [t for t in target if t not in tasks_all]
    if bad:
        raise ValueError("unknown target tasks %s (known: %s)" % (bad, tasks_all))
    cfg["tasks"], cfg["target_tasks"] = tasks_all, target
    fallback = cfg.get("fallback") or {}

    reserve = 300.0 if mode == "smoke" else 600.0 + sum(float(ev.EVAL_SECONDS.get(t, 600)) for t in target)
    budget = float(cfg.get("time_budget_s", 30000)) - (time.time() - _T0) - reserve
    if budget < 60:
        raise RuntimeError("no time left for build() (budget %.0f s after reserving %.0f s to evaluate)" % (budget, reserve))

    # Import the evaluator's dependencies (kickmix, verifiers, numpy, scipy) now, before agent code
    # runs, so modules the build process might plant on disk are never imported by this process.
    if ev.prepare is not None:
        ev.prepare(comp_dir)

    priv = tempfile.mkdtemp(prefix="hk_obj_")
    out_dir = os.path.join(priv, "out")
    t_build = time.time()
    _run_build(kit_src, solution_src, priv, out_dir, target, budget, comp_dir)
    res["build_s"] = round(time.time() - t_build, 1)

    stage = tempfile.mkdtemp(prefix="hk_stage_")
    built, shas = [], {}
    for t in tasks_all:
        files = ev.task_artifacts(out_dir, t)
        if not files:
            continue
        for r in files:
            _copy_regular(out_dir, r, stage)
        built.append(t)
        shas[t] = _sha_files(stage, files)
    shutil.rmtree(priv, ignore_errors=True)
    res["built_tasks"] = built
    if not built:
        raise ValueError("build() wrote no artifacts for any task (asked for %s); write each task's files into "
                         "out_dir in the competition's submission layout" % (target,))

    t_eval = time.time()
    r = ev.evaluate(stage, built, mode=mode, salts=cfg.get("salts") or None, fallback=fallback,
                    reference_costs=cfg.get("reference_costs") or None, comp_dir=comp_dir)
    res["eval_s"] = round(time.time() - t_eval, 1)
    for t in built:
        r["components"].setdefault(t, {})["sha256"] = shas[t]
    with open(os.path.join(work, "hk_eval.json"), "w") as f:
        json.dump(r, f, indent=1, default=str)
    res["components"] = r["components"]
    res["data_sha"] = r.get("data_sha")
    ids = {t: shas.get(t) or "%s:%s" % ((fallback.get(t) or {}).get("source", "reference"),
                                         (fallback.get(t) or {}).get("sha256", "")) for t in tasks_all}
    res["pred_hash"] = hashlib.sha256(json.dumps(ids, sort_keys=True).encode()).hexdigest()
    if not r.get("valid"):
        raise ValueError("evaluation failed:\n" + "\n".join(r.get("errors") or ["evaluator returned valid=false"]))
    res["holdout_score"] = float(r["score"])

    if mode == "full":
        art = os.path.join(work, "hk_artifacts")
        os.makedirs(art, exist_ok=True)
        man = {"exp": cfg["exp"], "evaluator_sha": cfg.get("evaluator_sha"), "data_sha": r.get("data_sha"),
               "score": r["score"], "tasks": {}}
        for t in built:
            files = ev.task_artifacts(stage, t)
            _zip(os.path.join(art, t + ".zip"), stage, files)
            man["tasks"][t] = {"sha256": shas[t], "cost": r["components"][t]["cost"], "files": files,
                               "bytes": sum(os.path.getsize(os.path.join(stage, x)) for x in files)}
        with open(os.path.join(art, "manifest.json"), "w") as f:
            json.dump(man, f, indent=1)
        full_dir = tempfile.mkdtemp(prefix="hk_full_")
        try:
            rels, sources = _assemble_submission(ev, comp_dir, stage, built, fallback, full_dir)
            _zip(os.path.join(work, "submission.zip"), full_dir, rels)
            res["submission"] = {"complete": True, "sources": sources,
                                 "bytes": os.path.getsize(os.path.join(work, "submission.zip"))}
        except (FileNotFoundError, ValueError, OSError) as e:
            res["submission"] = {"complete": False, "error": str(e)[:500]}
        finally:
            shutil.rmtree(full_dir, ignore_errors=True)
    shutil.rmtree(stage, ignore_errors=True)


def main(kit_src, solution_src, evaluator_src):
    res = {"exp": _CFG["exp"], "mode": _CFG["mode"], "ok": False, "error": None,
           "holdout_score": None, "pred_hash": None, "n_holdout": None, "n_test": None,
           "runtime_s": None, "kit_sha": _CFG.get("kit_sha"), "evaluator_sha": _CFG.get("evaluator_sha"),
           "components": None}
    try:
        ns = {"__name__": "hk_evaluator"}
        exec(compile(evaluator_src, "hk_evaluator.py", "exec"), ns)
        ev = type("Evaluator", (), {})()
        for k in ("TASKS", "EVAL_SECONDS", "find_comp_dir", "task_artifacts", "reference_artifacts", "evaluate"):
            setattr(ev, k, ns[k])
        ev.prepare = ns.get("prepare")
        _run(kit_src, solution_src, ev, res)
        res["ok"] = True
    except BaseException:
        res["error"] = traceback.format_exc()[-3000:]
        res["holdout_score"] = None
    res["runtime_s"] = round(time.time() - _T0, 2)
    print("\nHK_RESULT " + json.dumps(res, default=str), flush=True)
