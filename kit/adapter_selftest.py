"""hk adapter self-test: a harness kernel with the competition attached. It checks an adapter
before it can be approved (docs/adaptive-validation.md, step 1) and prints one HK_RESULT line
with every check. Nothing here is a score: a failed check blocks the adapter gate.

The kernel script defines HK_CONFIG and ADAPTER_SRC before this file.
"""
import json
import os
import random
import shutil
import tempfile
import traceback
import types

import numpy as np

CFG = HK_CONFIG  # noqa: F821
ROOT = os.environ.get("HK_INPUT_DIR", "/kaggle/input")
WORK = os.environ.get("HK_WORK_DIR", "/kaggle/working")
CHECKS = []


def check(name, ok, detail=""):
    CHECKS.append({"name": name, "ok": bool(ok), "detail": str(detail)[:400]})
    return ok


def better(a, b, direction):
    return a > b if direction == "max" else a < b


_HK_DEFAULTS = r'''
import json as _j
def save_labels(lab, path):
    with open(path, "w") as f:
        _j.dump(lab, f)
def load_labels(path):
    with open(path) as f:
        return _j.load(f)
def save_preds(preds, uids, path):
    import csv
    with open(path, "w", newline="") as f:
        w = csv.writer(f)
        w.writerow(["uid", "pred"])
        for u, p in zip(uids, preds):
            w.writerow([str(u), _j.dumps(p, default=str)])
def load_preds(path):
    import csv
    with open(path, newline="") as f:
        rows = list(csv.reader(f))[1:]
    return [r[0] for r in rows], [_j.loads(r[1]) for r in rows]
def aggregate(scores):
    return float(sum(scores) / max(1, len(scores)))
'''


def _with_defaults(ad):
    import types as _t
    base = _t.ModuleType("_hk_defaults")
    exec(_HK_DEFAULTS, base.__dict__)
    for name in ("save_labels", "load_labels", "save_preds", "load_preds", "aggregate"):
        if not hasattr(ad, name):
            setattr(ad, name, getattr(base, name))
    return ad


def load_adapter():
    ad = types.ModuleType("adapter")
    exec(compile(ADAPTER_SRC, "adapter.py", "exec"), ad.__dict__)  # noqa: F821
    return _with_defaults(ad)


def comp_root():
    """The competition mount (adapters receive it as `root`): the first directory under the
    input root that holds files (Kaggle mounts /kaggle/input/<slug> or .../competitions/<slug>)."""
    for d, _dirs, files in sorted(os.walk(ROOT)):
        if files and d != ROOT:
            return d
    return ROOT


def main():
    ad = load_adapter()
    root = comp_root()
    direction = getattr(ad, "DIRECTION", None)
    check("declarations", direction in ("max", "min") and isinstance(getattr(ad, "NAME", None), str), "DIRECTION=%r NAME=%r" % (direction, getattr(ad, "NAME", None)))
    has_labels = bool(getattr(ad, "HAS_LABELS", True))
    u = ad.units(root)
    n = len(u)
    uid_ok = "uid" in u.columns and u["uid"].notna().all() and u["uid"].astype(str).is_unique
    check("units: unique uids", uid_ok and n > 0, "%d units" % n)
    keys = [k for k in ("group", "time", "strata", "dedup", "novelty") if k in u.columns]
    for k in keys:
        cov = float(u[k].notna().mean()) if n else 0.0
        check("units: %s coverage" % k, cov >= 0.95, "%.1f%%" % (100 * cov))
    if "group" in u.columns:
        g = u["group"].nunique()
        check("units: groups for a grouped bootstrap", g >= 30, "%d groups (fewer than 30 weakens acceptance statistics)" % g)
    tu = ad.test_units(root)
    n_test = None if tu is None else len(tu)
    if tu is not None:
        check("test_units: uids", "uid" in tu.columns and tu["uid"].astype(str).is_unique, "%d test units" % n_test)
        if "dedup" in u.columns and "dedup" in tu.columns:
            ov = len(set(u["dedup"].dropna()) & set(tu["dedup"].dropna()))
            check("dedup: train/test overlap (report)", True, "%d dedup keys appear in both train and test" % ov)
    out = {"n_units": n, "n_test": n_test, "keys": keys, "has_labels": has_labels, "direction": direction}
    if not has_labels or n == 0:
        return out
    rng = random.Random(1)
    uids = list(u["uid"].astype(str))
    rng.shuffle(uids)
    hold = uids[: min(200, max(1, n // 5))]
    fit = uids[len(hold): len(hold) + min(2000, n - len(hold))]
    lab = ad.labels(root, hold)
    tmp = tempfile.mkdtemp(prefix="hk_ad_")
    lp = os.path.join(tmp, "labels.json")
    ad.save_labels(lab, lp)
    lab2 = ad.load_labels(lp)
    # The metric's invariants.
    perfect = ad.perfect_preds(lab2, hold)
    base = ad.baseline_preds(lab2, hold)
    s_perf = float(ad.score(lab2, hold, perfect))
    s_base = float(ad.score(lab2, hold, base))
    check("metric: perfect beats baseline", np.isfinite(s_perf) and np.isfinite(s_base) and better(s_perf, s_base, direction), "perfect %.6g, baseline %.6g" % (s_perf, s_base))
    perm = list(range(len(hold)))
    rng.shuffle(perm)
    s_perm = float(ad.score(lab2, [hold[i] for i in perm], [perfect[i] for i in perm]))
    check("metric: unit order does not matter", abs(s_perm - s_perf) <= 1e-9 * max(1.0, abs(s_perf)), "%.9g vs %.9g" % (s_perm, s_perf))
    if len(hold) > 1:
        rot = perfect[1:] + perfect[:1]
        s_rot = float(ad.score(lab2, hold, rot))
        check("metric: misaligned predictions score worse", better(s_perf, s_rot, direction), "perfect %.6g, misaligned %.6g" % (s_perf, s_rot))
    if getattr(ad, "DECOMPOSABLE", True):
        us = ad.unit_scores(lab2, hold, base)
        agg = float(ad.aggregate(us))
        check("metric: unit scores aggregate to the score", len(us) == len(hold) and abs(agg - s_base) <= 1e-9 * max(1.0, abs(s_base)), "aggregate %.9g vs score %.9g (%d units)" % (agg, s_base, len(us)))
    try:
        ad.check_preds(perfect, hold)
        check("check_preds accepts perfect predictions", True)
    except Exception as e:  # noqa: BLE001
        check("check_preds accepts perfect predictions", False, e)
    # prepare -> load round trip, and a leak probe of the holdout inputs.
    data = os.path.join(tmp, "data")
    os.makedirs(data)
    ad.prepare(root, data, fit, hold)
    fit_obj = ad.load_fit(data)
    huids, hx = ad.load_holdout(data)
    check("prepare/load_holdout: same units", sorted(map(str, huids)) == sorted(hold), "%d of %d" % (len(set(map(str, huids)) & set(hold)), len(hold)))
    lab_strings = set()

    def walk(x):
        if isinstance(x, str):
            if len(x) >= 6:
                lab_strings.add(x)
        elif isinstance(x, dict):
            for v in x.values():
                walk(v)
        elif isinstance(x, (list, tuple)):
            for v in x:
                walk(v)
    walk(lab2)
    blob = ""
    for d, _, files in os.walk(data):
        for f in files:
            try:
                with open(os.path.join(d, f), "rb") as fh:
                    blob += fh.read(5_000_000).decode("utf-8", "ignore")
            except OSError:
                pass
    fit_blob = repr(fit_obj)[:2_000_000]
    leaked = [s for s in list(lab_strings)[:500] if s in blob and s not in fit_blob]
    check("leak probe: holdout label strings absent from prepared inputs", not leaked, "%d label strings found, e.g. %r" % (len(leaked), leaked[:2]))
    tids, tx = ad.load_test(data)
    sub = os.path.join(tmp, "sub")
    os.makedirs(sub)
    tbase = ad.baseline_preds(None, list(map(str, tids))) if tids is not None else []
    try:
        ad.to_submission(tbase, tids, data, sub)
        files = os.listdir(sub)
        check("to_submission writes a file", bool(files), ", ".join(files[:5]))
    except Exception as e:  # noqa: BLE001
        check("to_submission writes a file", False, e)
    shutil.rmtree(tmp, ignore_errors=True)
    out.update({"metric_perfect": s_perf, "metric_baseline": s_base})
    return out


try:
    info = main()
    ok = all(c["ok"] for c in CHECKS)
    print("HK_RESULT " + json.dumps({"ok": ok, "mode": "adapter_selftest", "checks": CHECKS, "info": info}))
except Exception as e:  # noqa: BLE001
    CHECKS.append({"name": "exception", "ok": False, "detail": traceback.format_exc()[-1500:]})
    print("HK_RESULT " + json.dumps({"ok": False, "mode": "adapter_selftest", "checks": CHECKS, "error": "%s: %s" % (type(e).__name__, e)}))
