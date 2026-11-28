"""hk build cell (exact_objective build kernels). Runs inside the kernel; agent code only, no evaluator.

The kernel script execs this source and calls `main(kit_src, solution_src)`. Agent code never runs in
this process: `build(out_dir, tasks)` runs in a child Python process (own session, killed with its
process group afterwards), from private copies of the kit and the solution. This process stages
the candidates it wrote (regular files only), hashes them and zips each one; nothing is verified
here (the harness verifies the downloaded artifacts with its own pinned evaluator).

Candidates: build() writes the experiment's task either directly into out_dir (one candidate, c0)
or into out_dir/c0, out_dir/c1, out_dir/c2 (at most HK_CONFIG["max_candidates"]), each in the
submission layout. An optional out_dir/proxy_costs.json maps a candidate ("c0") to its
self-reported proxy cost (a number) or {task: number}.

Outputs in the working directory (no submission.zip unless HK_CONFIG["submission"] is set):
    hk_artifacts/<task>-<cand>.zip    each candidate's files
    hk_artifacts/manifest.json        {exp, kind: "build", candidates: [{cand, task, sha256, zip,
                                       zip_sha256, files, bytes, proxy_cost}]}
"""
import copy
import fnmatch
import glob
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


def _sha_file(p):
    h = hashlib.sha256()
    with open(p, "rb") as f:
        for block in iter(lambda: f.read(1 << 20), b""):
            h.update(block)
    return h.hexdigest()


def _kill_group(pid):
    try:
        os.killpg(pid, signal.SIGKILL)
    except (ProcessLookupError, PermissionError, OSError):
        pass


def find_comp_dir():
    """The competition data root: the directory holding every name in comp_markers."""
    markers = _CFG.get("comp_markers") or ["sample_submission"]
    roots = [r for r in (_ENV.get("HK_COMP_DIR"), _ENV.get("HK_INPUT_DIR"), "/kaggle/input") if r]
    for base in roots:
        if not os.path.isdir(base):
            continue
        for d, dirs, _ in os.walk(base):
            if all(m in dirs for m in markers):
                return d
            if len(os.path.relpath(d, base).split(os.sep)) >= 4:
                dirs[:] = []
    return None


def task_files(root, task):
    """Files of `task` under root, by the layout globs (relative paths, sorted)."""
    out = []
    for pat in (_CFG.get("layout") or {}).get(task, []):
        out += [os.path.relpath(p, root) for p in glob.glob(os.path.join(root, pat))]
    return sorted(set(out))


def _run_build(kit_src, solution_src, priv, out_dir, tasks, budget_s, comp_dir):
    kitdir, soldir, cwd = (os.path.join(priv, d) for d in ("kit", "sol", "cwd"))
    for d in (kitdir, soldir, cwd, out_dir):
        os.makedirs(d, exist_ok=True)
    child_keys = ("competition", "slug", "scorer", "metric", "direction", "exp", "mode", "seed", "kit_sha",
                  "tasks", "target_tasks", "score_salt", "max_candidates")
    ccfg = {k: _CFG.get(k) for k in child_keys}
    ccfg.update(time_budget_s=budget_s, comp_dir=comp_dir, mode="build")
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


def _write_zip(path, root, rels):
    tmp = path + ".part"
    with zipfile.ZipFile(tmp, "w", zipfile.ZIP_DEFLATED, compresslevel=6, allowZip64=True) as z:
        for r in sorted(rels):
            zi = zipfile.ZipInfo(r, date_time=(2020, 1, 1, 0, 0, 0))
            zi.compress_type = zipfile.ZIP_DEFLATED
            zi.external_attr = (stat.S_IFREG | 0o644) << 16
            with open(os.path.join(root, r), "rb") as f, z.open(zi, "w", force_zip64=True) as out:
                shutil.copyfileobj(f, out, 1 << 20)
    os.replace(tmp, path)


def _stage(out_dir, targets, max_c):
    """[(cand, task, root, rels)] for every candidate and target task."""
    roots = []
    if any(task_files(out_dir, t) for t in targets):
        roots.append(("c0", out_dir))
    for k in range(max(max_c, 1) + 2):
        d = os.path.join(out_dir, "c%d" % k)
        if os.path.isdir(d) and not any(r[0] == "c%d" % k for r in roots):
            roots.append(("c%d" % k, d))
    found = []
    for cand, root in roots:
        for t in targets:
            rels = task_files(root, t)
            if rels:
                found.append((cand, t, root, rels))
    per_task = {}
    for cand, t, _, _ in found:
        per_task.setdefault(t, []).append(cand)
    over = {t: cs for t, cs in per_task.items() if len(cs) > max_c}
    if over:
        raise ValueError("at most %d candidates per task, got %s" % (max_c, over))
    return found


def _proxy(out_dir, cand, task):
    p = os.path.join(out_dir, "proxy_costs.json")
    try:
        with open(p) as f:
            v = json.load(f).get(cand)
    except (OSError, ValueError, AttributeError):
        return None
    if isinstance(v, dict):
        v = v.get(task)
    try:
        return float(v)
    except (TypeError, ValueError):
        return None


def _run(kit_src, solution_src, res):
    cfg = _CFG
    work = _ENV.get("HK_WORK_DIR", "/kaggle/working")
    os.makedirs(work, exist_ok=True)
    comp_dir = find_comp_dir()
    targets = list(cfg.get("target_tasks") or cfg.get("tasks") or [])
    bad = [t for t in targets if t not in (cfg.get("tasks") or [])]
    if bad or not targets:
        raise ValueError("unknown or empty target tasks %s (known: %s)" % (bad or targets, cfg.get("tasks")))
    budget = float(cfg.get("time_budget_s", 30000)) - (time.time() - _T0) - 300.0
    if budget < 60:
        raise RuntimeError("no time left for build() (budget %.0f s)" % budget)
    priv = tempfile.mkdtemp(prefix="hk_build_")
    out_dir = os.path.join(priv, "out")
    t_build = time.time()
    _run_build(kit_src, solution_src, priv, out_dir, targets, budget, comp_dir)
    res["build_s"] = round(time.time() - t_build, 1)
    max_c = int(cfg.get("max_candidates") or 3)
    found = _stage(out_dir, targets, max_c)
    if not found:
        raise ValueError("build() wrote no artifacts for %s; write the task's files into out_dir (or out_dir/c0.."
                         "c%d) in the competition's submission layout" % (targets, max_c - 1))
    art = os.path.join(work, "hk_artifacts")
    os.makedirs(art, exist_ok=True)
    stage = tempfile.mkdtemp(prefix="hk_bstage_")
    man = {"exp": cfg["exp"], "kind": "build", "kit_sha": cfg.get("kit_sha"), "candidates": []}
    seen = {}
    for cand, t, root, rels in found:
        sd = os.path.join(stage, cand)
        for r in rels:
            src = os.path.join(root, r)
            st = os.lstat(src)
            if not stat.S_ISREG(st.st_mode) or st.st_nlink > 1:
                raise ValueError("%s/%s must be a regular file, not a link or a special file" % (cand, r))
            dst = os.path.join(sd, r)
            os.makedirs(os.path.dirname(dst), exist_ok=True)
            shutil.copyfile(src, dst)
        sha = _sha_files(sd, rels)
        if (t, sha) in seen:
            continue  # identical candidates are verified once
        seen[(t, sha)] = cand
        zname = "%s-%s.zip" % (t, cand)
        _write_zip(os.path.join(art, zname), sd, rels)
        man["candidates"].append({"cand": cand, "task": t, "sha256": sha, "zip": zname,
                                  "zip_sha256": _sha_file(os.path.join(art, zname)),
                                  "zip_bytes": os.path.getsize(os.path.join(art, zname)), "files": rels,
                                  "bytes": sum(os.path.getsize(os.path.join(sd, r)) for r in rels),
                                  "proxy_cost": _proxy(out_dir, cand, t)})
    shutil.rmtree(priv, ignore_errors=True)
    shutil.rmtree(stage, ignore_errors=True)
    with open(os.path.join(art, "manifest.json"), "w") as f:
        json.dump(man, f, indent=1)
    res["built_tasks"] = sorted({c["task"] for c in man["candidates"]})
    res["components"] = {"candidates": man["candidates"]}
    ids = sorted("%s:%s:%s" % (c["cand"], c["task"], c["sha256"]) for c in man["candidates"])
    res["pred_hash"] = hashlib.sha256("\n".join(ids).encode()).hexdigest()


def main(kit_src, solution_src):
    res = {"exp": _CFG["exp"], "mode": "build", "ok": False, "error": None,
           "holdout_score": None, "pred_hash": None, "n_holdout": None, "n_test": None,
           "runtime_s": None, "kit_sha": _CFG.get("kit_sha"), "components": None}
    try:
        _run(kit_src, solution_src, res)
        res["ok"] = True
    except BaseException:
        res["error"] = traceback.format_exc()[-3000:]
    res["runtime_s"] = round(time.time() - _T0, 2)
    print("\nHK_RESULT " + json.dumps(res, default=str), flush=True)
