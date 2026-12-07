"""hk adapter jobs (docs/adaptive-validation.md, steps 2-3): the split, data and experiment
kernels of an adapter competition. The kernel script defines HK_CONFIG, ADAPTER_SRC and
HK_MODE ("split" | "data" | "experiment") before this file; experiment kernels also define
SOLUTION_SRC.

- split (competition attached, harness only): units and keys -> holdout and folds. Groups stay
  together, a time key holds out the latest units, and no `dedup` value crosses the holdout line
  (fit units sharing one with the holdout are dropped, as a time split drops gap rows). Writes
  hk_split.json and hk_holdout_labels.json. Its output is downloaded by the harness and never
  attached to a kernel.
- data (competition attached, harness only): adapter.prepare() writes label-free inputs.
  Experiment kernels attach this output instead of the competition.
- experiment (data kernel output only): the worker's fit/predict through the adapter's loaders.
  Holdout predictions go to hk_holdout_preds.csv (the harness scores them), and test
  predictions to the submission. No label is on this machine.
"""
import hashlib
import json
import os
import random
import sys
import time
import traceback
import types

CFG = HK_CONFIG  # noqa: F821
ROOT = os.environ.get("HK_INPUT_DIR", "/kaggle/input")
WORK = os.environ.get("HK_WORK_DIR", "/kaggle/working")
DATA_MARKER = "hk_adapter_data.json"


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
    """The competition's directory: the one named after it (Kaggle mounts it at
    /kaggle/input/competitions/<slug>, older images at /kaggle/input/<slug>), else the first
    directory with files. Attached public inputs (datasets/, notebooks/) never pass for it."""
    want = str(CFG.get("competition") or "").lower()
    first = None
    for d, _dirs, files in sorted(os.walk(ROOT)):
        if want and os.path.basename(d).lower() == want:
            return d
        if files and d != ROOT and first is None and not any(p in d.split(os.sep) for p in ("datasets", "notebooks", "models")):
            first = d
    return first or ROOT


def data_root():
    for d, _dirs, files in os.walk(ROOT):
        if DATA_MARKER in files:
            return d
    raise FileNotFoundError("the adapter data kernel's output is not attached")


def assign(units, frac, n_folds, seed):
    """Holdout and folds from the adapter's keys. Pure (pandas in, dicts out)."""
    rng = random.Random(seed)
    u = units.copy()
    u["uid"] = u["uid"].astype(str)
    if "group" in u.columns:
        u["_g"] = u["group"].astype(str).where(u["group"].notna(), u["uid"])
    else:
        u["_g"] = u["uid"]
    if "time" in u.columns and u["time"].notna().all():
        # The latest groups (by their earliest unit) are held out, as test lies in the future.
        first = u.groupby("_g")["time"].min().sort_values()
        groups = list(first.index)
        k = max(1, int(round(len(groups) * frac)))
        hold_groups = set(groups[-k:])
    else:
        groups = sorted(u["_g"].unique())
        rng.shuffle(groups)
        k = max(1, int(round(len(groups) * frac)))
        hold_groups = set(groups[:k])
    hold = u[u["_g"].isin(hold_groups)]
    fit = u[~u["_g"].isin(hold_groups)]
    dropped = []
    if "dedup" in u.columns:
        hd = set(hold["dedup"].dropna().astype(str))
        clash = fit["dedup"].astype(str).isin(hd) & fit["dedup"].notna()
        dropped = list(fit.loc[clash, "uid"])
        fit = fit[~clash]
    fgroups = sorted(fit["_g"].unique())
    rng.shuffle(fgroups)
    fold_of = {g: i % max(1, n_folds) for i, g in enumerate(fgroups)}
    folds = {uid: fold_of[g] for uid, g in zip(fit["uid"], fit["_g"])}
    for uid in dropped:
        folds[uid] = -2
    return sorted(hold["uid"]), folds, {"n_groups": int(u["_g"].nunique()), "n_holdout_groups": len(hold_groups), "n_dropped_dedup": len(dropped)}


def run_split(ad):
    root = comp_root()
    u = ad.units(root)
    hold, folds, stats = assign(u, float(CFG.get("holdout_frac", 0.2)), int(CFG.get("n_folds", 5)), int(CFG.get("seed", 42)))
    lab = ad.labels(root, hold)
    ad.save_labels(lab, os.path.join(WORK, "hk_holdout_labels.json"))
    with open(os.path.join(WORK, "hk_split.json"), "w") as f:
        hg = {}
        if "group" in u.columns:
            g = u.assign(uid=u["uid"].astype(str)).set_index("uid")["group"]
            hg = {h: str(g.get(h)) for h in hold if g.get(h) is not None}
        json.dump({"holdout_ids": hold, "folds": {k: int(v) for k, v in folds.items()}, "seed": int(CFG.get("seed", 42)), "adapter": True, "holdout_groups": hg}, f)
    tu = ad.test_units(root)
    stats.update({"n_units": int(len(u)), "n_holdout": len(hold), "n_test": None if tu is None else int(len(tu))})
    return dict(ok=True, mode="adapter_split", **stats)


SAMPLE_FIT = 300
SAMPLE_HOLD = 60
SAMPLE_MAX_BYTES = 40 * 1024 * 1024


def _describe(x, depth=0):
    """What a loader returns, for the workers' data card: type, shape, columns, a few rows."""
    d = {"type": type(x).__name__}
    try:
        if hasattr(x, "columns") and hasattr(x, "dtypes"):
            d["shape"] = [int(v) for v in x.shape]
            d["columns"] = [{"name": str(c), "dtype": str(t)} for c, t in list(x.dtypes.items())[:200]]
            d["head"] = [{str(k): str(v)[:120] for k, v in r.items()} for r in x.head(3).to_dict("records")]
        elif isinstance(x, dict):
            d["keys"] = {str(k): _describe(v, depth + 1) for k, v in list(x.items())[:30]} if depth < 2 else [str(k) for k in list(x)[:30]]
        elif isinstance(x, (list, tuple)):
            d["len"] = len(x)
            if x and depth < 2:
                d["first"] = _describe(x[0], depth + 1)
        elif hasattr(x, "shape"):
            d["shape"] = [int(v) for v in x.shape]
            d["dtype"] = str(getattr(x, "dtype", ""))
        elif isinstance(x, str) and os.path.isfile(x) and x.endswith((".parquet", ".csv", ".feather")):
            import pandas as pd
            df = pd.read_parquet(x) if x.endswith(".parquet") else (pd.read_feather(x) if x.endswith(".feather") else pd.read_csv(x, nrows=2000))
            d["path"] = os.path.basename(x)
            d["file"] = _describe(df.head(2000) if len(df) > 2000 else df, depth + 1)
            d["file"]["rows"] = int(len(df))
        elif isinstance(x, str) and os.path.isdir(x):
            d["dir"] = sorted(os.listdir(x))[:40]
        else:
            d["repr"] = repr(x)[:200]
    except Exception as e:  # noqa: BLE001
        d["error"] = "%s: %s" % (type(e).__name__, e)
    return d


def _card_and_sample(ad, fit):
    """A data card of what the loaders return, and a small local sample (fit units only: the
    sample's "holdout" is more fit units, so no real holdout input ever leaves Kaggle)."""
    import shutil
    import tarfile
    card = {}
    for key, fn in (("fit", lambda: ad.load_fit(WORK)), ("holdout", lambda: ad.load_holdout(WORK)), ("test", lambda: ad.load_test(WORK))):
        try:
            v = fn()
            if key == "fit":
                card["fit"] = _describe(v)
            else:
                ids, inputs = v
                card[key] = {"n": len(ids), "inputs": _describe(inputs)}
        except Exception as e:  # noqa: BLE001
            card[key] = {"error": "%s: %s" % (type(e).__name__, str(e)[:300])}
    rnd = random.Random(7)
    fs = sorted(fit)
    rnd.shuffle(fs)
    sfit, shold = fs[:SAMPLE_FIT], fs[SAMPLE_FIT:SAMPLE_FIT + SAMPLE_HOLD]
    sd = os.path.join(WORK, "hk_sample_data")
    try:
        os.makedirs(sd, exist_ok=True)
        ad.prepare(comp_root(), sd, sfit, shold)
        with open(os.path.join(sd, DATA_MARKER), "w") as f:
            json.dump({"n_fit": len(sfit), "n_holdout": len(shold), "sample": True}, f)
        tgz = os.path.join(WORK, "hk_sample.tgz")
        with tarfile.open(tgz, "w:gz") as t:
            t.add(sd, arcname="data")
        n = os.path.getsize(tgz)
        if n > SAMPLE_MAX_BYTES:
            os.remove(tgz)
            card["sample"] = "not made: %.0f MB is over the cap (prepare() writes all of test)" % (n / 1e6)
        else:
            card["sample"] = {"n_fit": len(sfit), "n_holdout": len(shold), "bytes": n}
    except Exception as e:  # noqa: BLE001
        card["sample"] = "not made: %s: %s" % (type(e).__name__, str(e)[:300])
    shutil.rmtree(sd, ignore_errors=True)
    with open(os.path.join(WORK, "hk_adapter_card.json"), "w") as f:
        json.dump(card, f, default=str)


def run_data(ad):
    import base64
    import gzip
    split = json.loads(gzip.decompress(base64.b64decode(CFG["split_b64"])))
    hold = [str(x) for x in split["holdout_ids"]]
    fit = [k for k, v in split["folds"].items() if int(v) >= 0]
    ad.prepare(comp_root(), WORK, fit, hold)
    with open(os.path.join(WORK, DATA_MARKER), "w") as f:
        json.dump({"n_fit": len(fit), "n_holdout": len(hold), "split_sha": hashlib.sha256(CFG["split_b64"].encode()).hexdigest()}, f)
    _card_and_sample(ad, fit)
    return {"ok": True, "mode": "adapter_data", "n_fit": len(fit), "n_holdout": len(hold)}


def seed_all(seed):
    """The run's seed for every RNG the solution may use (the package notebook seeds the same)."""
    os.environ["HK_SEED"] = str(seed)
    random.seed(seed)
    os.environ["PYTHONHASHSEED"] = str(seed)
    try:
        import numpy as np
        np.random.seed(seed % (2 ** 32))
    except ImportError:
        pass
    if "torch" in sys.modules:
        try:
            sys.modules["torch"].manual_seed(seed)
        except Exception:
            pass


def run_experiment(ad):
    sol = types.ModuleType("solution")
    exec(compile(SOLUTION_SRC, "solution.py", "exec"), sol.__dict__)  # noqa: F821
    d = data_root()
    res = {"exp": CFG.get("exp"), "mode": CFG.get("mode"), "kit_sha": CFG.get("kit_sha")}
    train = ad.load_fit(d)
    huids, hx = ad.load_holdout(d)
    tids, tx = ad.load_test(d)
    smoke = CFG.get("mode") == "smoke"
    if smoke and len(huids) > 300:
        # Smoke runs predict a sample of the holdout; the harness scores that subset. Inputs are
        # cut by unit: the adapter's `subset_holdout(inputs, uids)` when it has one, else by
        # position only when there is exactly one input row per unit (several rows per unit, e.g.
        # spectra per molecule, would otherwise mix units up: then the whole holdout runs).
        keep = sorted(random.Random(1).sample(range(len(huids)), 300))
        sub = [huids[i] for i in keep]
        if hasattr(ad, "subset_holdout"):
            hx = ad.subset_holdout(hx, sub)
            huids = sub
        elif hasattr(hx, "__len__") and len(hx) == len(huids):
            hx = hx.iloc[keep].reset_index(drop=True) if hasattr(hx, "iloc") else [hx[i] for i in keep]
            huids = sub
    seed_all(int(CFG.get("seed", 0)) + int(CFG.get("seed_offset", 0) or 0))
    t0 = time.time()
    model = sol.fit(train, hx)
    res["fit_s"] = round(time.time() - t0, 2)
    # The test pass runs first: a solution that runs out of time (or warms up a cache) then
    # starves the holdout, which is scored and fails honestly, instead of submitting a cheap
    # fallback under the holdout score of its full pipeline. Both passes are timed; the harness
    # flags a test pass far faster per unit than the holdout pass.
    if not smoke:
        t1 = time.time()
        p_test = sol.predict(model, tx)
        res["predict_test_s"] = round(time.time() - t1, 2)
        p_test = list(p_test) if not isinstance(p_test, list) else p_test
        ad.check_preds(p_test, list(map(str, tids)))
        # The raw test predictions too: adapter blends (kit/adapter_blend.py) combine them.
        ad.save_preds(p_test, list(map(str, tids)), os.path.join(WORK, "hk_test_preds.csv"))
        ad.to_submission(p_test, tids, d, WORK)
        res["n_test"] = len(tids)
    t2 = time.time()
    p_hold = sol.predict(model, hx)
    res["predict_holdout_s"] = round(time.time() - t2, 2)
    p_hold = list(p_hold) if not isinstance(p_hold, list) else p_hold
    ad.check_preds(p_hold, huids)
    out = os.path.join(WORK, "hk_holdout_preds.csv")
    ad.save_preds(p_hold, huids, out)
    with open(out, "rb") as f:
        res["pred_hash"] = hashlib.sha256(f.read()).hexdigest()
    res["n_holdout"] = len(huids)
    res["ok"] = True
    res["holdout_score"] = None
    res["error"] = None
    return res


def main():
    ad = load_adapter()
    mode = HK_MODE  # noqa: F821
    try:
        r = {"split": run_split, "data": run_data, "experiment": run_experiment}[mode](ad)
    except Exception as e:  # noqa: BLE001
        r = {"ok": False, "mode": CFG.get("mode", mode), "exp": CFG.get("exp"), "error": "%s: %s" % (type(e).__name__, traceback.format_exc()[-2500:]), "holdout_score": None, "pred_hash": None}
    print("HK_RESULT " + json.dumps(r, default=str))


main()
