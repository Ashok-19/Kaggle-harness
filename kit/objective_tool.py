"""hk objective tool: harness-side verification, extraction and assembly of exact-objective artifacts.

Harness code only: agent code never runs here. Artifacts (circuit files) are untrusted data; they are
only unpacked (safely) and read by the pinned evaluator. Runs on the desktop (inside a local
compute-limits scope, with the workspace's Python 3.13) and inside Kaggle verify kernels.

Commands (python objective_tool.py <cmd> ...):
    verify PLAN.json OUT.json      verify candidates per the plan (smoke -> full -> audit salts)
    extract SRC_DIR OUT_DIR        find one artifact per task in a (public) kernel output, loose
                                   files or zips; write OUT_DIR/<task>.zip and manifest.json
    assemble OUT.zip T=ZIP...      build a submission zip from per-task zips, then validate it
    validate ZIP                   the metric's file-level rules on the exact zip bytes
    sha ZIP TASK                   the task sha256 of a per-task zip
    unpack ZIP TASK DEST [--max-bytes=N]
                                   a per-task zip's TASK files into DEST (safe unzip, size cap checked
                                   before writing); prints {sha256, files, bytes}
    datasha [COMP_DIR]             the evaluator's data_sha of the competition data

The plan of `verify`:
    {"evaluator": path, "comp_dir": dir|null, "workers": int|null, "score_salt": str,
     "audit_salts": [{"id": str, "salt": str}], "smoke_gate": 1.02, "min_rel_gain": 1e-9,
     "candidates": [{"id", "task", "zip", "sha256" (expected, optional),
                     "champion": {"cost_score", "cost_smoke", "source"} | null}],
     "reference_smoke": {task: cost}}
Results never contain a salt, only its id. OUT.json is rewritten after every candidate.
"""
import hashlib
import importlib.util
import json
import os
import pathlib
import shutil
import stat
import sys
import tempfile
import time
import traceback
import zipfile

EV = None  # the evaluator module (set by load_evaluator or by the verify kernel)


def load_evaluator(path=None, src=None):
    global EV
    if src is not None:
        import types
        mod = types.ModuleType("hk_evaluator")
        mod.__file__ = "hk_evaluator.py"
        exec(compile(src, "hk_evaluator.py", "exec"), mod.__dict__)
    else:
        spec = importlib.util.spec_from_file_location("hk_evaluator", path)
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)
    EV = mod
    return mod


def sha_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for block in iter(lambda: f.read(1 << 20), b""):
            h.update(block)
    return h.hexdigest()


def safe_unzip(zpath, dest):
    """Extract a per-task zip of regular files only (no links, no absolute or parent paths)."""
    with zipfile.ZipFile(zpath) as z:
        for info in z.infolist():
            n = info.filename
            if n.startswith("/") or ".." in pathlib.PurePosixPath(n).parts or "\\" in n:
                raise ValueError("unsafe path %r in %s" % (n, os.path.basename(zpath)))
            mode = (info.external_attr >> 16) & 0o170000
            if mode and not info.is_dir() and mode != stat.S_IFREG:
                raise ValueError("%s is a link or a special file" % n)
        z.extractall(dest)


def write_zip(path, root, rels):
    tmp = path + ".part"
    with zipfile.ZipFile(tmp, "w", zipfile.ZIP_DEFLATED, compresslevel=6, allowZip64=True) as z:
        for r in sorted(rels):
            zi = zipfile.ZipInfo(r, date_time=(2020, 1, 1, 0, 0, 0))
            zi.compress_type = zipfile.ZIP_DEFLATED
            zi.external_attr = (stat.S_IFREG | 0o644) << 16
            with open(os.path.join(root, r), "rb") as f, z.open(zi, "w", force_zip64=True) as out:
                shutil.copyfileobj(f, out, 1 << 20)
    os.replace(tmp, path)


def task_sha_of_zip(zpath, task):
    d = tempfile.mkdtemp(prefix="hk_sha_")
    try:
        safe_unzip(zpath, d)
        return task_sha(d, task)[0]
    finally:
        shutil.rmtree(d, ignore_errors=True)


def task_sha(root, task):
    rels = EV.task_artifacts(root, task)
    return EV.sha_files(root, rels), rels


def unpack(zpath, task, dest, max_bytes=None):
    """`task`'s files of a per-task zip into dest (docs/champion-access.md): safe unzip into a
    temp dir, task sha by the evaluator, only that task's regular files kept, then renamed into
    place. The uncompressed size is checked against max_bytes before anything is written."""
    with zipfile.ZipFile(zpath) as z:
        total = sum(i.file_size for i in z.infolist() if not i.is_dir())
    if max_bytes is not None and total > max_bytes:
        raise ValueError("%s holds %d bytes, over the cap of %d" % (os.path.basename(zpath), total, max_bytes))
    part = dest.rstrip("/") + ".part"
    shutil.rmtree(part, ignore_errors=True)
    tmp = tempfile.mkdtemp(prefix="hk_unpack_")
    try:
        safe_unzip(zpath, tmp)
        sha, rels = task_sha(tmp, task)
        if not rels:
            raise ValueError("no %s files in %s" % (task, os.path.basename(zpath)))
        n = 0
        for r in rels:
            src = os.path.join(tmp, r)
            st = os.lstat(src)
            if not stat.S_ISREG(st.st_mode):
                raise ValueError("%s is not a regular file" % r)
            d = os.path.join(part, r)
            os.makedirs(os.path.dirname(d), exist_ok=True)
            shutil.copyfile(src, d)
            n += st.st_size
        if os.path.isdir(dest):
            shutil.rmtree(dest)
        os.replace(part, dest)
        return {"sha256": sha, "files": rels, "bytes": n}
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
        shutil.rmtree(part, ignore_errors=True)


# ---------------------------------------------------------------- competition data in kernels

def _source_dirs(root, refs):
    """Where attached kernel outputs and datasets are mounted: <root>/<slug>,
    <root>/notebooks/<owner>/<slug> and <root>/datasets/<owner>/<slug>."""
    out = [os.path.join(root, "notebooks")]
    for ref in refs or []:
        owner, _, slug = str(ref).rpartition("/")
        out.append(os.path.join(root, slug))
        if owner:
            out.append(os.path.join(root, "notebooks", owner, slug))
            out.append(os.path.join(root, "datasets", owner, slug))
    return [os.path.realpath(p) for p in out]


def _inside(path, dirs):
    p = os.path.realpath(path)
    return any(p == d or p.startswith(d + os.sep) for d in dirs)


def find_comp_mount(root, competition, markers, refs):
    """The competition data root in a kernel: the competition mount (<root>/<comp> or
    <root>/competitions/<comp>) first; else a dir holding every marker outside attached kernel
    outputs (an author- or agent-controlled output could hold look-alike verifiers/)."""
    markers = list(markers or [])
    skip = _source_dirs(root, refs)

    def walk(base, depth_max):
        for d, dirs, _ in os.walk(base):
            dirs[:] = sorted(x for x in dirs if x != "__MACOSX" and not _inside(os.path.join(d, x), skip))
            if markers and all(m in dirs for m in markers):
                return d
            if len(os.path.relpath(d, base).split(os.sep)) >= depth_max:
                dirs[:] = []
        return None

    if competition:
        for m in (os.path.join(root, competition), os.path.join(root, "competitions", competition)):
            if os.path.isdir(m) and not markers:
                return m
            if os.path.isdir(m):
                hit = walk(m, 3)
                if hit:
                    return hit
    return walk(root, 4) if markers and os.path.isdir(root) else None


def guard_comp_dir(cfg, root):
    """Pin the evaluator's competition data lookup (verify, ingest and re-verify kernels): the
    competition mount is passed explicitly, and a lookup that lands inside an attached kernel
    output is refused (it would import that output's verifiers with audit salts in memory).
    The pinned evaluator itself is unchanged; this wraps its `find_comp_dir`."""
    refs = cfg.get("source_refs") or []
    pinned = find_comp_mount(root, cfg.get("competition"), cfg.get("comp_markers"), refs)
    skip = _source_dirs(root, refs)
    orig = EV.find_comp_dir

    def find_comp_dir(r=None):
        d = orig(r or pinned)
        if d and os.path.isdir(d) and _inside(d, skip):
            raise FileNotFoundError("competition data resolved inside an attached kernel output (%s): refused" % d)
        return d

    EV.find_comp_dir = find_comp_dir
    return pinned


# ---------------------------------------------------------------- verify

def _cost(r):
    try:
        c = float(r.get("score"))
    except (TypeError, ValueError):
        return None
    return c if c > 0 and c == c and c != float("inf") else None


def _one_run(task, root, salt, smoke, workers, comp_dir):
    """(cost, error, details) of one verification of `task` under one salt."""
    m = EV._modules(EV.find_comp_dir(comp_dir))
    try:
        r = EV._VERIFY[task](m, root, salt, smoke, workers)
        c = _cost(r)
        if c is None:
            return None, "non-positive or non-finite cost %r" % r.get("score"), None
        return c, None, EV._summary(task, r)
    except EV._ERRORS as e:
        return None, "failed verification: %s" % str(e)[:1500], None
    except Exception:
        return None, "verifier crashed: %s" % traceback.format_exc()[-1500:], None


def _reference_smoke(task, plan, cache):
    if task in cache:
        return cache[task]
    comp_dir = EV.find_comp_dir(plan.get("comp_dir"))
    base, files = EV.reference_artifacts(comp_dir, task)
    if not files:
        cache[task] = None
        return None
    c, err, _ = _one_run(task, base, plan["score_salt"], True, plan.get("workers"), plan.get("comp_dir"))
    cache[task] = c
    return c


def verify_candidate(c, plan, ref_smoke_cache, audit=True):
    """Verify one candidate: smoke, gate, full, and (with `audit`) audit salts if it improves."""
    t0 = time.time()
    task = c["task"]
    res = {"id": c["id"], "task": task, "ok": False, "error": None, "level": None, "sha256": None,
           "cost_smoke": None, "cost_score": None, "audit": [], "salts_passed": 0, "salts_total": 0,
           "cost_audit_worst": None, "spread": None, "gate": None, "details": None, "seconds": None}
    work = tempfile.mkdtemp(prefix="hk_verify_")
    try:
        root = os.path.join(work, "a")
        os.makedirs(root)
        if c.get("zip"):
            safe_unzip(c["zip"], root)
        elif c.get("dir"):
            shutil.copytree(c["dir"], root, dirs_exist_ok=True)
        sha, rels = task_sha(root, task)
        res["sha256"] = sha
        if not rels:
            res["error"] = "no %s files in the artifact" % task
            return res
        if c.get("sha256") and c["sha256"] != sha:
            res["error"] = "sha256 mismatch: manifest %s, artifact %s" % (c["sha256"][:12], sha[:12])
            return res
        # Only this task's files are verified; anything else in the artifact is ignored.
        errs = EV.check_files(root, [task], plan.get("comp_dir"))
        if errs:
            res["error"] = "; ".join(errs)[:2000]
            return res
        salt, workers, comp_dir = plan["score_salt"], plan.get("workers"), plan.get("comp_dir")
        # 1. smoke under the score salt
        cost, err, det = _one_run(task, root, salt, True, workers, comp_dir)
        res["level"] = "smoke"
        if err:
            res["error"] = "smoke: " + err
            return res
        res["cost_smoke"], res["details"] = cost, det
        champ = c.get("champion") or {}
        champ_smoke = champ.get("cost_smoke")
        if champ_smoke is None and champ.get("source") in (None, "reference") and champ:
            champ_smoke = (plan.get("reference_smoke") or {}).get(task)
            if champ_smoke is None:
                champ_smoke = _reference_smoke(task, plan, ref_smoke_cache)
        gate = float(plan.get("smoke_gate", 1.02))
        if champ_smoke is not None and not cost < gate * champ_smoke:
            res["gate"] = "smoke cost %.6g is not below %.2f x the champion's smoke cost %.6g: no full run" % (cost, gate, champ_smoke)
            res["ok"] = True
            res["champion_smoke"] = champ_smoke
            return res
        res["champion_smoke"] = champ_smoke
        # 2. full under the score salt
        cost, err, det = _one_run(task, root, salt, False, workers, comp_dir)
        res["level"] = "full"
        if err:
            res["error"] = "full: " + err
            return res
        res["cost_score"], res["details"] = cost, det
        res["ok"] = True
        champ_cost = champ.get("cost_score")
        need = 1.0 - float(plan.get("min_rel_gain", 0.0))
        if champ_cost is not None and not cost < champ_cost * need:
            res["gate"] = ("full cost %.10g does not improve on the champion's %.10g by more than %g relative: no audit salts"
                           % (cost, champ_cost, float(plan.get("min_rel_gain", 0.0))))
            return res
        if not audit:
            res["pending_audit"] = True
            return res
        # 3. audit salts at full shots (hidden from workers; only ids are reported)
        salts = c.get("audit_salts") or plan.get("audit_salts") or []
        res["salts_total"] = len(salts)
        res["level"] = "audit"
        costs = [cost]
        for s in salts:
            ac, aerr, _ = _one_run(task, root, s["salt"], False, workers, comp_dir)
            res["audit"].append({"id": s["id"], "cost": ac, "error": aerr})
            if aerr is None:
                res["salts_passed"] += 1
                costs.append(ac)
            if _STATE.get("doc") is not None:
                _STATE["doc"]["current"] = res  # progress of the candidate being audited
            _flush(plan)
        if res["salts_passed"] == len(salts):
            res["cost_audit_worst"] = max(costs)
        res["spread"] = (max(costs) - min(costs)) / min(costs) if costs else None
        return res
    except Exception:
        res["error"] = "verify tool error: %s" % traceback.format_exc()[-1500:]
        return res
    finally:
        res["seconds"] = round(time.time() - t0, 1)
        shutil.rmtree(work, ignore_errors=True)


_STATE = {}


def audit_shard(c, plan):
    """One audit shard (docs/speed-2.md): only the given salts at full shots, after the same
    file and sha checks as verify_candidate. Returns {id, task, sha256, audit: [{id, cost,
    error}], salts_passed, salts_total}."""
    t0 = time.time()
    task = c["task"]
    res = {"id": c["id"], "task": task, "ok": False, "error": None, "level": "audit_shard", "sha256": None,
           "audit": [], "salts_passed": 0, "salts_total": 0, "seconds": None}
    work = tempfile.mkdtemp(prefix="hk_shard_")
    try:
        root = os.path.join(work, "a")
        os.makedirs(root)
        if c.get("zip"):
            safe_unzip(c["zip"], root)
        elif c.get("dir"):
            shutil.copytree(c["dir"], root, dirs_exist_ok=True)
        sha, rels = task_sha(root, task)
        res["sha256"] = sha
        if not rels:
            res["error"] = "no %s files in the artifact" % task
            return res
        if c.get("sha256") and c["sha256"] != sha:
            res["error"] = "sha256 mismatch: manifest %s, artifact %s" % (c["sha256"][:12], sha[:12])
            return res
        errs = EV.check_files(root, [task], plan.get("comp_dir"))
        if errs:
            res["error"] = "; ".join(errs)[:2000]
            return res
        salts = c.get("audit_salts") or []
        res["salts_total"] = len(salts)
        for s in salts:
            ac, aerr, _ = _one_run(task, root, s["salt"], False, plan.get("workers"), plan.get("comp_dir"))
            res["audit"].append({"id": s["id"], "cost": ac, "error": aerr})
            if aerr is None:
                res["salts_passed"] += 1
            if _STATE.get("doc") is not None:
                _STATE["doc"]["current"] = res
            _flush(plan)
        res["ok"] = True
        return res
    except Exception:
        res["error"] = "verify tool error: %s" % traceback.format_exc()[-1500:]
        return res
    finally:
        res["seconds"] = round(time.time() - t0, 1)
        shutil.rmtree(work, ignore_errors=True)


def verify_staged(cands, plan, cache):
    """Verify many candidates fast, with the same acceptance as one by one:

    1. identical artifacts (same task and sha256 in the manifest) are verified once; the
       others get a copy of that result under their own id;
    2. every unique candidate gets smoke (+gate) and, if it passes, the full run, cheapest
       smoke first;
    3. per task, only the best full cost that beats the champion is audited (8 salts at full
       shots); the next one only if that audit fails. Only an audited candidate can be promoted
       and only the best per task is, so the others' audits would change nothing.
    Yields results as they settle (each also flushed as progress)."""
    groups, order = {}, []
    for c in cands:
        k = (c.get("task"), c.get("sha256")) if c.get("sha256") else (c.get("task"), "id:" + c["id"])
        if k not in groups:
            groups[k] = []
            order.append(k)
        groups[k].append(c)
    first = {k: groups[k][0] for k in order}
    staged = {}
    for k in order:
        r = verify_candidate(first[k], plan, cache, audit=False)
        staged[k] = r
        if _STATE.get("doc") is not None:
            _STATE["doc"]["current"] = r
        _flush(plan)
    by_task = {}
    for k in order:
        r = staged[k]
        if r.get("pending_audit"):
            by_task.setdefault(r["task"], []).append(k)
    final = dict(staged)
    if plan.get("defer_audit"):
        # Phase 1 of an audit split across kernels (docs/speed-2.md): the harness audits the
        # best per task in shard kernels; results keep `pending_audit`.
        by_task = {}
    for task, keys in by_task.items():
        keys.sort(key=lambda k: staged[k]["cost_score"])
        won = None
        for k in keys:
            if won is not None:
                r = dict(staged[k])
                r.pop("pending_audit", None)
                r["gate"] = "not audited: %s is cheaper for %s and passed every audit salt" % (won, task)
                final[k] = r
                continue
            r = verify_candidate(first[k], plan, cache, audit=True)
            final[k] = r
            _flush(plan)
            if r.get("ok") and r.get("salts_total") and r.get("salts_passed") == r.get("salts_total"):
                won = r["id"]
    for k in order:
        base = final[k]
        if not plan.get("defer_audit"):
            base.pop("pending_audit", None)
        for i, c in enumerate(groups[k]):
            if i == 0:
                yield base
            else:
                r = dict(base)
                r["id"] = c["id"]
                r["same_as"] = base["id"]
                yield r


def _flush(plan):
    out = _STATE.get("out")
    if out:
        with open(out + ".part", "w") as f:
            json.dump(_STATE["doc"], f, indent=1, default=str)
        os.replace(out + ".part", out)


def verify(plan, out=None):
    t0 = time.time()
    doc = {"ok": False, "results": [], "data_sha": None, "evaluator_sha": plan.get("evaluator_sha"),
           "python": sys.version.split()[0], "cpus": os.cpu_count(), "error": None, "seconds": None, "done": False}
    _STATE.update(out=out, doc=doc)
    try:
        comp_dir = EV.prepare(plan.get("comp_dir"))
        plan["comp_dir"] = comp_dir
        doc["data_sha"] = EV.data_sha(comp_dir)
        cache = dict(plan.get("reference_smoke") or {})
        if plan.get("audit_only"):
            for c in plan.get("candidates") or []:
                doc["results"].append(audit_shard(c, plan))
                _flush(plan)
        else:
            for r in verify_staged(plan.get("candidates") or [], plan, cache):
                doc["results"].append(r)
        doc["reference_smoke"] = {k: v for k, v in cache.items() if v is not None}
        doc["ok"] = True
    except Exception:
        doc["error"] = traceback.format_exc()[-2000:]
    doc["seconds"] = round(time.time() - t0, 1)
    doc["done"] = True
    _flush(plan)
    return doc


# ---------------------------------------------------------------- extract (public outputs)

def extract(src, out_dir, tasks=None):
    """One artifact per task from a kernel output: loose files in the submission layout anywhere
    under src, or inside zips under src. Writes <task>.zip and manifest.json into out_dir."""
    tasks = list(tasks or EV.TASKS)
    os.makedirs(out_dir, exist_ok=True)
    man = {"tasks": {}, "errors": {}, "zips": []}
    stages = []
    # loose layout: any dir that holds a task's files directly
    for d, dirs, files in os.walk(src):
        dirs[:] = [x for x in dirs if x != "__MACOSX"]
        stages.append(("loose:" + os.path.relpath(d, src), d))
    tmp = tempfile.mkdtemp(prefix="hk_extract_")
    try:
        for d, dirs, files in os.walk(src):
            for f in files:
                if f.endswith(".zip"):
                    zp = os.path.join(d, f)
                    dest = os.path.join(tmp, str(len(man["zips"])))
                    os.makedirs(dest)
                    errs, found = EV.unpack_submission(zp, dest) if f == "submission.zip" else ([], {})
                    if f != "submission.zip":
                        try:
                            safe_unzip(zp, dest)
                        except Exception as e:
                            errs = [str(e)]
                    man["zips"].append({"zip": os.path.relpath(zp, src), "errors": errs[:5]})
                    stages.append(("zip:" + os.path.relpath(zp, src), dest))
        # dfthcsos files written flat (angle_k_*.km[bx] + submission.npz without the dfthcsos/
        # directory): stage them in the layout.
        import fnmatch
        for origin, d in list(stages):
            try:
                names = os.listdir(d)
            except OSError:
                continue
            angles = [n for n in names if fnmatch.fnmatch(n, "angle_k_*.km[xb]")]
            if angles and "submission.npz" in names and "dfthcsos" not in names:
                dest = os.path.join(tmp, "flat%d" % len(stages))
                os.makedirs(os.path.join(dest, "dfthcsos"))
                for n in angles + ["submission.npz"]:
                    st = os.lstat(os.path.join(d, n))
                    if stat.S_ISREG(st.st_mode) and st.st_nlink == 1:
                        shutil.copyfile(os.path.join(d, n), os.path.join(dest, "dfthcsos", n))
                stages.append((origin + "(flat dfthcsos)", dest))
        for t in tasks:
            hits = {}
            for origin, d in stages:
                rels = EV.task_artifacts(d, t)
                if rels:
                    sha = EV.sha_files(d, rels)
                    hits.setdefault(sha, (origin, d, rels))
            if not hits:
                man["errors"][t] = "no %s artifact found" % t
                continue
            if len(hits) > 1:
                man["errors"][t] = "%d different %s artifacts found (%s): ambiguous" % (
                    len(hits), t, ", ".join(sorted(h[0] for h in hits.values()))[:300])
                continue
            sha, (origin, d, rels) = next(iter(hits.items()))
            bad = []
            for r in rels:
                st = os.lstat(os.path.join(d, r))
                if not stat.S_ISREG(st.st_mode) or st.st_nlink > 1:
                    bad.append(r)
            if bad:
                man["errors"][t] = "not regular files: %s" % bad[:5]
                continue
            zp = os.path.join(out_dir, t + ".zip")
            write_zip(zp, d, rels)
            man["tasks"][t] = {"sha256": sha, "files": rels, "origin": origin,
                               "bytes": sum(os.path.getsize(os.path.join(d, r)) for r in rels),
                               "zip": t + ".zip", "zip_sha256": sha_file(zp), "zip_bytes": os.path.getsize(zp)}
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
    with open(os.path.join(out_dir, "manifest.json"), "w") as f:
        json.dump(man, f, indent=1)
    return man


# ---------------------------------------------------------------- assemble / validate

def assemble(out_zip, parts, comp_dir=None, expect=None):
    """parts: {task: per-task zip}. expect: {task: sha256}. Writes out_zip and validates it."""
    stage = tempfile.mkdtemp(prefix="hk_assemble_")
    res = {"valid": False, "errors": [], "tasks": {}}
    try:
        rels_all = []
        for t in EV.TASKS:
            if t not in parts:
                res["errors"].append("no artifact for %s" % t)
                continue
            d = os.path.join(stage, "parts", t)
            os.makedirs(d)
            safe_unzip(parts[t], d)
            sha, rels = task_sha(d, t)
            if not rels:
                res["errors"].append("%s: the zip holds no %s files" % (parts[t], t))
                continue
            if expect and expect.get(t) and expect[t] != sha:
                res["errors"].append("%s: sha256 %s does not match the champion's %s" % (t, sha[:12], expect[t][:12]))
                continue
            for r in rels:
                dst = os.path.join(stage, "sub", r)
                os.makedirs(os.path.dirname(dst), exist_ok=True)
                shutil.copyfile(os.path.join(d, r), dst)
            rels_all += rels
            res["tasks"][t] = sha
        if res["errors"]:
            return res
        write_zip(out_zip, os.path.join(stage, "sub"), rels_all)
        v = EV.validate_zip(out_zip, comp_dir)
        res.update(valid=v["valid"], errors=v["errors"], zip_sha256=v["zip_sha256"], bytes=v["bytes"])
        if v["valid"] and v["tasks"] != res["tasks"]:
            res["valid"] = False
            res["errors"].append("the zip's task hashes %s differ from the parts' %s" % (v["tasks"], res["tasks"]))
        return res
    finally:
        shutil.rmtree(stage, ignore_errors=True)


def main(argv=None):
    argv = list(sys.argv[1:] if argv is None else argv)
    ev_path = os.environ.get("HK_EVALUATOR")
    if "--evaluator" in argv:
        i = argv.index("--evaluator")
        ev_path = argv[i + 1]
        del argv[i:i + 2]
    cmd = argv[0] if argv else ""
    if cmd == "verify":
        plan = json.load(open(argv[1]))
        load_evaluator(ev_path or plan["evaluator"])
        doc = verify(plan, argv[2])
        print("HK_VERIFY " + json.dumps({"ok": doc["ok"], "n": len(doc["results"]), "seconds": doc["seconds"]}))
        return 0 if doc["ok"] else 1
    load_evaluator(ev_path)
    if cmd == "extract":
        tasks = argv[3].split(",") if len(argv) > 3 else None
        print(json.dumps(extract(argv[1], argv[2], tasks)))
        return 0
    if cmd == "assemble":
        parts = dict(a.split("=", 1) for a in argv[2:] if "=" in a and not a.startswith("--"))
        expect = {}
        comp_dir = None
        for a in argv[2:]:
            if a.startswith("--expect="):
                expect = json.loads(a[len("--expect="):])
            if a.startswith("--comp-dir="):
                comp_dir = a[len("--comp-dir="):]
        r = assemble(argv[1], parts, comp_dir, expect)
        print(json.dumps(r))
        return 0 if r["valid"] else 1
    if cmd == "validate":
        comp_dir = argv[2] if len(argv) > 2 else None
        r = EV.validate_zip(argv[1], comp_dir)
        print(json.dumps(r))
        return 0 if r["valid"] else 1
    if cmd == "datasha":
        d = EV.find_comp_dir(argv[1] if len(argv) > 1 else None)
        print(json.dumps({"comp_dir": d, "data_sha": EV.data_sha(d)}))
        return 0
    if cmd == "unpack":
        mb = [int(a.split("=", 1)[1]) for a in argv[4:] if a.startswith("--max-bytes=")]
        print(json.dumps(unpack(argv[1], argv[2], argv[3], mb[0] if mb else None)))
        return 0
    if cmd == "sha":
        d = tempfile.mkdtemp(prefix="hk_sha_")
        try:
            safe_unzip(argv[1], d)
            print(task_sha(d, argv[2])[0])
        finally:
            shutil.rmtree(d, ignore_errors=True)
        return 0
    print(__doc__)
    return 2


# ---------------------------------------------------------------- the champion carrier

def _carrier_mount(root, owner, slug):
    """<root>/<slug> or <root>/datasets/<owner>/<slug>, else a dir of that name (depth <= 3)."""
    for c in (os.path.join(root, slug), os.path.join(root, "datasets", owner, slug)):
        if os.path.isdir(c):
            return c
    for d, dirs, _ in os.walk(root):
        dirs.sort()
        if os.path.basename(d) == slug and d != root:
            return d
        if d.count(os.sep) - root.count(os.sep) >= 3:
            dirs[:] = []
    return None


def carrier_artifact(root, a):
    """A carried artifact's zip (re-verify kernels; docs/champion-access.md): the entry of the
    attached carrier's manifest.json (kind "carrier", task + sha256) whose file matches its
    zip_sha256 (and the harness's, when given); if Kaggle unpacked it on upload, the task's files
    found by sha and re-zipped into a temp dir (never the working dir). Returns (zip, None) or
    (None, why)."""
    task, want = a["task"], a["sha256"]
    src = _carrier_mount(root, a.get("owner", ""), a["slug"])
    if src is None:
        return None, "champion carrier %s is not attached" % a["slug"]
    for d, dirs, files in os.walk(src):
        dirs[:] = sorted(x for x in dirs if x != "__MACOSX")
        if d.count(os.sep) - src.count(os.sep) >= 3:
            dirs[:] = []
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
            if not os.path.isfile(zp) or os.path.islink(zp):
                continue
            zs = sha_file(zp)
            if zs == e.get("zip_sha256") and (not a.get("zip_sha256") or zs == a["zip_sha256"]):
                return zp, None
    for d, dirs, _ in os.walk(src):
        dirs[:] = sorted(x for x in dirs if x != "__MACOSX")
        rels = EV.task_artifacts(d, task)
        if rels and all(stat.S_ISREG(os.lstat(os.path.join(d, r)).st_mode) for r in rels) and EV.sha_files(d, rels) == want:
            out = os.path.join(tempfile.mkdtemp(prefix="hk_carrier_"), task + ".zip")
            write_zip(out, d, rels)
            return out, None
    return None, "the champion carrier %s has no %s artifact with sha %s" % (a["slug"], task, want[:12])


# ---------------------------------------------------------------- Kaggle verify kernel

def kernel_main(cfg, evaluator_src):
    """Entry point of a Kaggle verify kernel (harness code only).

    cfg: {"exp", "plan": verify plan without zip paths, "build_ref": "<user>/<slug>" | null,
          "public": [{"ref", "label"}], "tasks": [...]}. Finds the build kernel's hk_artifacts
    (manifest.json with exp match) or extracts public outputs, verifies, writes hk_verify.json,
    and (public) hk_artifacts/<label>/<task>.zip + manifest.json for the harness to fetch.
    """
    t0 = time.time()
    res = {"exp": cfg.get("exp"), "mode": "verify", "ok": False, "error": None, "holdout_score": None,
           "pred_hash": None, "n_holdout": None, "n_test": None, "runtime_s": None, "kit_sha": cfg.get("kit_sha"),
           "evaluator_sha": cfg.get("evaluator_sha"), "components": None}
    try:
        load_evaluator(src=evaluator_src)
        root = os.environ.get("HK_INPUT_DIR", "/kaggle/input")
        work = os.environ.get("HK_WORK_DIR", "/kaggle/working")
        plan = dict(cfg["plan"])
        plan["comp_dir"] = guard_comp_dir(cfg, root)
        res["comp_dir"] = plan["comp_dir"]
        cands = []
        if cfg.get("build_exp"):
            man_dir = None
            for d, dirs, files in os.walk(root):
                if os.path.basename(d) == "hk_artifacts" and "manifest.json" in files:
                    with open(os.path.join(d, "manifest.json")) as f:
                        m = json.load(f)
                    if m.get("exp") == cfg["build_exp"] and m.get("kind") == "build":
                        man_dir, man = d, m
                        break
            if man_dir is None:
                raise FileNotFoundError("build output of %s (hk_artifacts/manifest.json) is not attached" % cfg["build_exp"])
            want = {c["id"]: c for c in plan.get("candidates") or []}
            for c in man.get("candidates") or []:
                cid = "%s:%s" % (c["cand"], c["task"])
                if cid not in want:
                    continue
                zp = os.path.join(man_dir, c["zip"])
                if sha_file(zp) != c.get("zip_sha256"):
                    raise ValueError("%s does not match its manifest zip_sha256" % c["zip"])
                cc = dict(want[cid])
                cc["zip"] = zp
                cc["sha256"] = c["sha256"]
                cands.append(cc)
        # Re-verification of banked artifacts held in attached kernel outputs (data drift). A
        # file that is missing, or whose bytes no longer match the bank (a public author replaced
        # the output), is reported in "skipped" and not verified; the harness marks the row
        # local-only. "@extract" re-extracts the task from a public kernel's loose output files.
        skipped = []
        for a in cfg.get("artifacts") or []:
            hit = None
            if a.get("dataset"):
                hit, why = carrier_artifact(root, a)
                if hit is None:
                    skipped.append({"id": a["id"], "sha256": a["sha256"], "why": why})
                    continue
            elif a["file"] == "@extract":
                src = None
                for cand in (os.path.join(root, a["slug"]), os.path.join(root, "notebooks", a.get("owner", ""), a["slug"])):
                    if os.path.isdir(cand):
                        src = cand
                        break
                if src is not None:
                    dest = os.path.join(work, "hk_reextract", a["id"].replace(":", "_"))
                    m = extract(src, dest, [a["task"]])
                    t = m["tasks"].get(a["task"])
                    if t:
                        hit = os.path.join(dest, t["zip"])
                        if t.get("sha256") != a["sha256"]:
                            skipped.append({"id": a["id"], "sha256": a["sha256"], "why": "the public output changed (sha %s)" % str(t.get("sha256"))[:12]})
                            continue
            else:
                for cand in (os.path.join(root, a["slug"], a["file"]), os.path.join(root, "notebooks", a.get("owner", ""), a["slug"], a["file"])):
                    if os.path.isfile(cand):
                        hit = cand
                        break
                if hit is None:
                    for d, dirs, files in os.walk(root):
                        p = os.path.join(d, os.path.basename(a["file"]))
                        if os.path.isfile(p) and p.endswith(a["file"]) and a["slug"] in p:
                            hit = p
                            break
            if hit is None:
                skipped.append({"id": a["id"], "sha256": a["sha256"], "why": "%s (%s) is not attached" % (a["file"], a["slug"])})
                continue
            cands.append({"id": a["id"], "task": a["task"], "zip": hit, "sha256": a["sha256"],
                          "champion": a.get("champion"), "audit_salts": a.get("audit_salts")})
        if cfg.get("assemble"):
            # Submission assembly on Kaggle (local is light: dqi alone is ~590 MB unpacked):
            # the per-task champions found above, packed and validated by the evaluator's file
            # rules into /kaggle/working/submission.zip for the harness to fetch and upload.
            parts = {c["task"]: c["zip"] for c in cands}
            expect = {c["task"]: c["sha256"] for c in cands}
            r = assemble(os.path.join(work, "submission.zip"), parts, plan.get("comp_dir"), expect)
            r["skipped"] = skipped
            res["components"] = {"assemble": r}
            res["ok"] = bool(r.get("valid"))
            if not res["ok"]:
                res["error"] = ("; ".join(r.get("errors") or []) or "assembly failed")[:2000]
            res["runtime_s"] = round(time.time() - t0, 2)
            print("\nHK_RESULT " + json.dumps(res, default=str), flush=True)
            return
        pub_out = os.path.join(work, "hk_artifacts")
        pubman = {"kind": "public", "sources": {}}
        for p in cfg.get("public") or []:
            src = None
            owner, slug = p["ref"].split("/", 1)
            for cand in (os.path.join(root, slug), os.path.join(root, "notebooks", owner, slug)):
                if os.path.isdir(cand):
                    src = cand
                    break
            if src is None:
                for d, dirs, files in os.walk(root):
                    if os.path.basename(d) == slug:
                        src = d
                        break
                    if d.count(os.sep) - root.count(os.sep) >= 3:
                        dirs[:] = []
            if src is None:
                pubman["sources"][p["label"]] = {"ref": p["ref"], "error": "output not attached"}
                continue
            # One malformed public output must not fail the other sources of the batch.
            try:
                m = extract(src, os.path.join(pub_out, p["label"]), cfg.get("tasks"))
            except Exception as e:
                pubman["sources"][p["label"]] = {"ref": p["ref"], "error": "extract failed: %s" % str(e)[:300]}
                continue
            pubman["sources"][p["label"]] = {"ref": p["ref"], "manifest": m}
            for t, a in m["tasks"].items():
                if t in (cfg.get("verify_tasks") or []):
                    cc = {"id": "%s:%s" % (p["label"], t), "task": t, "zip": os.path.join(pub_out, p["label"], a["zip"]),
                          "sha256": a["sha256"], "champion": (cfg.get("champions") or {}).get(t),
                          "audit_salts": (cfg.get("public_salts") or {}).get(p["label"])}
                    if a["sha256"] in (cfg.get("known_shas") or []):
                        continue
                    cands.append(cc)
        if cfg.get("public"):
            os.makedirs(pub_out, exist_ok=True)
            with open(os.path.join(pub_out, "manifest.json"), "w") as f:
                json.dump(pubman, f, indent=1)
        plan["candidates"] = cands
        doc = verify(plan, os.path.join(work, "hk_verify.json"))
        res["components"] = {"results": doc["results"], "public": pubman if cfg.get("public") else None,
                             "reference_smoke": doc.get("reference_smoke"), "skipped": skipped}
        res["data_sha"] = doc.get("data_sha")
        if not doc["ok"]:
            raise RuntimeError(doc.get("error") or "verify failed")
        res["ok"] = True
    except BaseException:
        res["error"] = traceback.format_exc()[-3000:]
    res["runtime_s"] = round(time.time() - t0, 2)
    print("\nHK_RESULT " + json.dumps(res, default=str), flush=True)


if __name__ == "__main__" and not globals().get("HK_KERNEL"):
    sys.exit(main())
