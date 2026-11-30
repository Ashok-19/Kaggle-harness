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

Champion (docs/champion-access.md): HK_CONFIG["champion"] = {task, sha256, owner, slug, file, info,
dataset} names the task champion's bytes: in the workspace's champion carrier dataset (dataset:
true; manifest.json kind "carrier", entry by task + sha256, zip_sha256 checked, else found by sha
if Kaggle unpacked the zip on upload), in our own build kernel's hk_artifacts/<zip> (manifest and
zip sha checked), or "@extract" from a public notebook's output (found by the bank sha among its
loose files, zips and flat dfthcsos files; no evaluator needed).
They are copied, sha-checked, into a private read-only dir outside the working directory before
build() runs; the child config gets only champions = {task: {dir, info}} (or {dir: null, why}),
which hk.champion_path(task) reads. A failed resolution never fails the build.

Outputs in the working directory (no submission.zip unless HK_CONFIG["submission"] is set):
    hk_artifacts/<task>-<cand>.zip    each candidate's files
    hk_artifacts/manifest.json        {exp, kind: "build", candidates: [{cand, task, sha256, zip,
                                       zip_sha256, files, bytes, proxy_cost}], champion_used}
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
import importlib.util, inspect, json, os, sys, traceback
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
    # Anytime builds: hk.anytime's default out_dir and where its stats go (next to errpath,
    # outside out_dir); SEARCH = False marks a pure construction.
    hk.OUT_DIR = out_dir
    hk.ANYTIME_STATS = os.path.join(os.path.dirname(errpath), "anytime.json")
    search = getattr(sol, "SEARCH", None)
    with open(os.path.join(os.path.dirname(errpath), "build_info.json"), "w") as f:
        json.dump({"search": search if isinstance(search, bool) else None}, f)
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


def _input_root():
    return _ENV.get("HK_INPUT_DIR") or "/kaggle/input"


def _source_dirs(base):
    """Mount points of attached kernel outputs and datasets (config source_slugs) under an input root."""
    out = [os.path.join(base, "notebooks")]
    for ref in _CFG.get("source_slugs") or []:
        owner, _, slug = str(ref).rpartition("/")
        out.append(os.path.join(base, slug))
        if owner:
            out.append(os.path.join(base, "notebooks", owner, slug))
            out.append(os.path.join(base, "datasets", owner, slug))
    return [os.path.realpath(p) for p in out]


def _inside(path, dirs):
    p = os.path.realpath(path)
    return any(p == d or p.startswith(d + os.sep) for d in dirs)


def find_comp_dir():
    """The competition data root: the directory holding every name in comp_markers. The
    competition mount (<input>/<comp> or <input>/competitions/<comp>) comes first; attached kernel
    outputs (source_slugs) are never chosen (an author-controlled output may hold look-alikes)."""
    markers = _CFG.get("comp_markers") or ["sample_submission"]

    def walk(base, skip, depth_max):
        for d, dirs, _ in os.walk(base):
            dirs[:] = sorted(x for x in dirs if x != "__MACOSX" and not _inside(os.path.join(d, x), skip))
            if all(m in dirs for m in markers):
                return d
            if len(os.path.relpath(d, base).split(os.sep)) >= depth_max:
                dirs[:] = []
        return None

    if _ENV.get("HK_COMP_DIR") and os.path.isdir(_ENV["HK_COMP_DIR"]):
        hit = walk(_ENV["HK_COMP_DIR"], [], 4)
        if hit:
            return hit
    base = _input_root()
    if not os.path.isdir(base):
        return None
    comp = _CFG.get("competition")
    skip = _source_dirs(base)
    if comp:
        for m in (os.path.join(base, comp), os.path.join(base, "competitions", comp)):
            if os.path.isdir(m) and not _inside(m, skip):
                hit = walk(m, skip, 3)
                if hit:
                    return hit
    return walk(base, skip, 4)


def task_files(root, task):
    """Files of `task` under root, by the layout globs (relative paths, sorted)."""
    out = []
    for pat in (_CFG.get("layout") or {}).get(task, []):
        out += [os.path.relpath(p, root) for p in glob.glob(os.path.join(root, pat))]
    return sorted(set(out))


# ---------------------------------------------------------------- champion bytes (by sha)

_MAX_ZIP = 2 << 30
_MAX_DEPTH = 6


def _safe_unzip(zpath, dest):
    """Regular files only; no absolute, parent or backslash paths."""
    with zipfile.ZipFile(zpath) as z:
        for info in z.infolist():
            n = info.filename
            if n.startswith("/") or ".." in n.split("/") or "\\" in n:
                raise ValueError("unsafe path %r in %s" % (n, os.path.basename(zpath)))
            mode = (info.external_attr >> 16) & 0o170000
            if mode and not info.is_dir() and mode != stat.S_IFREG:
                raise ValueError("%s is a link or a special file" % n)
        z.extractall(dest)


def _regular(root, rels):
    for r in rels:
        try:
            if not stat.S_ISREG(os.lstat(os.path.join(root, r)).st_mode):
                return False
        except OSError:
            return False
    return True


def _walk(base, depth_max=_MAX_DEPTH):
    for d, dirs, files in os.walk(base):
        dirs[:] = sorted(x for x in dirs if x != "__MACOSX")
        if len(os.path.relpath(d, base).split(os.sep)) >= depth_max:
            dirs[:] = []
        yield d, dirs, files


def _flat_stage(d, task, tmp):
    """Files of a task whose layout puts them in a subdir (dfthcsos/...), written flat into d:
    staged into that subdir in a temp dir. None if d holds no such files."""
    pats = (_CFG.get("layout") or {}).get(task, [])
    subs = {p.split("/", 1)[0] for p in pats if "/" in p}
    if len(subs) != 1:
        return None
    sub = subs.pop()
    if os.path.isdir(os.path.join(d, sub)):
        return None
    try:
        names = sorted(os.listdir(d))
    except OSError:
        return None
    hits = [n for n in names if any(fnmatch.fnmatch(n, p.split("/", 1)[1]) for p in pats if "/" in p)]
    hits = [n for n in hits if stat.S_ISREG(os.lstat(os.path.join(d, n)).st_mode)]
    if not hits:
        return None
    dest = tempfile.mkdtemp(prefix="hk_flat_", dir=tmp)
    os.makedirs(os.path.join(dest, sub))
    for n in hits:
        shutil.copyfile(os.path.join(d, n), os.path.join(dest, sub, n))
    return dest


def _match(root, task, want):
    rels = task_files(root, task)
    if rels and _regular(root, rels) and _sha_files(root, rels) == want:
        return rels
    return None


def _search_by_sha(src, task, want, tmp):
    """(root, rels) of the staging under src whose task sha is `want`: loose layout at any depth,
    inside any zip, or flat dfthcsos-style files. Other artifacts are ignored, never ambiguous."""
    for d, _, _ in _walk(src):
        rels = _match(d, task, want)
        if rels:
            return d, rels
        f = _flat_stage(d, task, tmp)
        if f:
            rels = _match(f, task, want)
            if rels:
                return f, rels
    for d, _, files in _walk(src):
        for n in sorted(files):
            p = os.path.join(d, n)
            if not n.endswith((".zip", ".hkz")) or not stat.S_ISREG(os.lstat(p).st_mode) or os.path.getsize(p) > _MAX_ZIP:
                continue
            z = tempfile.mkdtemp(prefix="hk_czip_", dir=tmp)
            try:
                _safe_unzip(p, z)
            except Exception:
                continue
            for zd, _, _ in _walk(z):
                rels = _match(zd, task, want)
                if rels:
                    return zd, rels
                f = _flat_stage(zd, task, tmp)
                if f:
                    rels = _match(f, task, want)
                    if rels:
                        return f, rels
    return None, None


def _source_dir(owner, slug):
    base = _input_root()
    for c in (os.path.join(base, slug), os.path.join(base, "notebooks", owner, slug)):
        if os.path.isdir(c):
            return c
    for d, dirs, _ in os.walk(base):
        if os.path.basename(d) == slug and d != base:
            return d
        if len(os.path.relpath(d, base).split(os.sep)) >= 3:
            dirs[:] = []
    return None


def _carrier_dir(owner, slug):
    """Mount of the champion carrier dataset: <input>/<slug> or <input>/datasets/<owner>/<slug>,
    else the first dir of that name in a bounded walk (depth <= 3)."""
    base = _input_root()
    for c in (os.path.join(base, slug), os.path.join(base, "datasets", owner, slug)):
        if os.path.isdir(c):
            return c
    for d, dirs, _ in os.walk(base):
        dirs[:] = sorted(x for x in dirs if x != "__MACOSX")
        if os.path.basename(d) == slug and d != base:
            return d
        if len(os.path.relpath(d, base).split(os.sep)) >= 3:
            dirs[:] = []
    return None


def _from_carrier(src, task, want, tmp):
    """(root, rels) of the champion in a carrier mount: the manifest entry (kind "carrier",
    task + sha256) whose zip matches zip_sha256, unpacked; else, if Kaggle unpacked archives on
    upload, the same files found by sha. Every hit is task-sha checked."""
    for d, _, files in _walk(src, 3):
        if "manifest.json" not in files:
            continue
        try:
            with open(os.path.join(d, "manifest.json")) as f:
                m = json.load(f)
        except (OSError, ValueError):
            continue
        if not isinstance(m, dict) or m.get("kind") != "carrier":
            continue
        for e in m.get("entries") or []:
            if e.get("task") != task or e.get("sha256") != want:
                continue
            zp = os.path.join(d, os.path.basename(str(e.get("zip") or "")))
            if not os.path.isfile(zp) or not stat.S_ISREG(os.lstat(zp).st_mode) or _sha_file(zp) != e.get("zip_sha256"):
                continue
            z = tempfile.mkdtemp(prefix="hk_czip_", dir=tmp)
            _safe_unzip(zp, z)
            for zd, _, _ in _walk(z):
                rels = _match(zd, task, want)
                if rels:
                    return zd, rels
    return _search_by_sha(src, task, want, tmp)


def _find_champion(spec, dest):
    """Copy the champion's task files into dest, sha-checked. Returns (dir or None, why)."""
    task, want = spec.get("task"), spec.get("sha256")
    if spec.get("dataset"):
        src = _carrier_dir(spec.get("owner", ""), spec.get("slug", ""))
        if src is None:
            return None, "champion carrier %s/%s is not attached" % (spec.get("owner"), spec.get("slug"))
    else:
        src = _source_dir(spec.get("owner", ""), spec.get("slug", ""))
        if src is None:
            return None, "champion source %s/%s is not attached" % (spec.get("owner"), spec.get("slug"))
    tmp = tempfile.mkdtemp(prefix="hk_champ_")
    try:
        root, rels = None, None
        if spec.get("dataset"):
            root, rels = _from_carrier(src, task, want, tmp)
            if root is None:
                return None, "the champion carrier %s has no %s artifact with sha %s" % (spec.get("slug"), task, str(want)[:12])
        elif spec.get("file") == "@extract":
            root, rels = _search_by_sha(src, task, want, tmp)
            if root is None:
                return None, "public output changed: no %s artifact with sha %s in %s" % (task, str(want)[:12], spec.get("slug"))
        else:
            zp = None
            for d, _, files in _walk(src):
                if os.path.basename(d) == "hk_artifacts" and "manifest.json" in files:
                    with open(os.path.join(d, "manifest.json")) as f:
                        m = json.load(f)
                    if spec.get("exp") and m.get("exp") != spec.get("exp"):
                        continue
                    for c in m.get("candidates") or []:
                        if c.get("task") == task and c.get("sha256") == want and c.get("zip") == os.path.basename(spec["file"]):
                            zp = (os.path.join(d, c["zip"]), c.get("zip_sha256"))
                    if zp:
                        break
            if zp is None:
                return None, "no %s candidate with sha %s in %s's manifest" % (task, str(want)[:12], spec.get("slug"))
            if not os.path.isfile(zp[0]) or _sha_file(zp[0]) != zp[1]:
                return None, "%s does not match its manifest zip_sha256" % os.path.basename(zp[0])
            z = tempfile.mkdtemp(prefix="hk_czip_", dir=tmp)
            _safe_unzip(zp[0], z)
            rels = _match(z, task, want)
            if not rels:
                return None, "the unpacked zip's %s sha is not %s" % (task, str(want)[:12])
            root = z
        for r in rels:
            d = os.path.join(dest, r)
            os.makedirs(os.path.dirname(d), exist_ok=True)
            shutil.copyfile(os.path.join(root, r), d)
        if _sha_files(dest, rels) != want:
            return None, "the copied files do not match sha %s" % str(want)[:12]
        for d, dirs, files in os.walk(dest, topdown=False):
            for n in files:
                os.chmod(os.path.join(d, n), 0o444)
            os.chmod(d, 0o555)
        return dest, None
    except Exception as e:
        return None, "champion resolution failed: %s" % str(e)[:300]
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def _resolve_champions(priv):
    """{task: {dir, info} | {dir: None, why}} for the child config, and the champion_used record."""
    spec = _CFG.get("champion")
    if not spec:
        return {}, None
    task = spec.get("task")
    dest = os.path.join(priv, "champion", task)
    d, why = _find_champion(spec, dest)
    if d is None:
        shutil.rmtree(dest, ignore_errors=True)
    entry = {"dir": d, "info": spec.get("info") or {}} if d else {"dir": None, "why": why, "info": spec.get("info") or {}}
    return {task: entry}, {"task": task, "sha256": spec.get("sha256"), "ok": d is not None, "why": why}


def _run_build(kit_src, solution_src, priv, out_dir, tasks, budget_s, comp_dir, champions=None):
    kitdir, soldir, cwd = (os.path.join(priv, d) for d in ("kit", "sol", "cwd"))
    for d in (kitdir, soldir, cwd, out_dir):
        os.makedirs(d, exist_ok=True)
    child_keys = ("competition", "slug", "scorer", "metric", "direction", "exp", "mode", "seed", "kit_sha",
                  "tasks", "target_tasks", "score_salt", "max_candidates")
    ccfg = {k: _CFG.get(k) for k in child_keys}
    ccfg.update(time_budget_s=budget_s, comp_dir=comp_dir, mode="build", champions=champions or {})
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
    priv = tempfile.mkdtemp(prefix="hk_build_")
    t_champ = time.time()
    champions, used = _resolve_champions(priv)
    if used is not None:
        used["seconds"] = round(time.time() - t_champ, 1)
        res["champion_used"] = used
    budget = float(cfg.get("time_budget_s", 30000)) - (time.time() - _T0) - 300.0
    if budget < 60:
        raise RuntimeError("no time left for build() (budget %.0f s)" % budget)
    out_dir = os.path.join(priv, "out")
    t_build = time.time()
    res["build_budget_s"] = round(budget, 1)
    try:
        _run_build(kit_src, solution_src, priv, out_dir, targets, budget, comp_dir, champions)
    finally:
        res["build_s"] = round(time.time() - t_build, 1)
        res["build_share"] = round(res["build_s"] / budget, 4) if budget > 0 else None
        _read_build_notes(priv, res)
    max_c = int(cfg.get("max_candidates") or 3)
    found = _stage(out_dir, targets, max_c)
    if not found:
        raise ValueError("build() wrote no artifacts for %s; write the task's files into out_dir (or out_dir/c0.."
                         "c%d) in the competition's submission layout" % (targets, max_c - 1))
    art = os.path.join(work, "hk_artifacts")
    os.makedirs(art, exist_ok=True)
    stage = tempfile.mkdtemp(prefix="hk_bstage_")
    man = {"exp": cfg["exp"], "kind": "build", "kit_sha": cfg.get("kit_sha"), "candidates": [], "champion_used": used}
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
    _rmtree_ro(priv)
    shutil.rmtree(stage, ignore_errors=True)
    with open(os.path.join(art, "manifest.json"), "w") as f:
        json.dump(man, f, indent=1)
    res["built_tasks"] = sorted({c["task"] for c in man["candidates"]})
    res["components"] = {"candidates": man["candidates"]}
    ids = sorted("%s:%s:%s" % (c["cand"], c["task"], c["sha256"]) for c in man["candidates"])
    res["pred_hash"] = hashlib.sha256("\n".join(ids).encode()).hexdigest()


_ANYTIME_KEYS = ("task", "budget_s", "steps", "improvements", "first_cost", "best_cost", "seeded", "stopped", "used_s", "best_at_s")


def _read_build_notes(priv, res):
    """What the build child reported about itself (bounded; informational, child-written): the
    solution's SEARCH flag and hk.anytime's stats per candidate."""
    def load(name):
        p = os.path.join(priv, name)
        try:
            if os.path.isfile(p) and not os.path.islink(p) and os.path.getsize(p) <= 65536:
                with open(p) as f:
                    return json.load(f)
        except (OSError, ValueError):
            pass
        return None
    info = load("build_info.json")
    if isinstance(info, dict) and isinstance(info.get("search"), bool):
        res["search"] = info["search"]
    st = load("anytime.json")
    if isinstance(st, dict):
        res["anytime"] = {str(c)[:8]: {k: (v.get(k)[:80] if isinstance(v.get(k), str) else v.get(k)) for k in _ANYTIME_KEYS if not isinstance(v.get(k), (dict, list))}
                          for c, v in list(st.items())[:6] if isinstance(v, dict)}


def _rmtree_ro(p):
    """rmtree that first makes read-only dirs (the champion copy) writable again."""
    for d, dirs, files in os.walk(p):
        try:
            os.chmod(d, 0o755)
        except OSError:
            pass
    shutil.rmtree(p, ignore_errors=True)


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
