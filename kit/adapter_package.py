"""hk adapter package: the code-competition submission notebook of an ADAPTER competition
(docs/adaptive-validation.md, "Code competitions").

Adapter experiment kernels never save a model, so nothing is attached here: the notebook
retrains the champion inside the time limit, with the competition attached (Kaggle swaps in the
hidden test on its rerun). The script defines HK_CONFIG, ADAPTER_SRC and MEMBER_SRCS
({exp: solution source}) before this file. In order:

1. `ad.prepare(comp_root, <tmp>/data, fit_uids, [])`: the fit units the champion's full run
   trained on (the split's fit side, as the tabular package uses the full run's model; every
   train unit when the config carries none), no holdout;
2. `train = ad.load_fit`, `ids, x = ad.load_test`;
3. per member (seeded like the experiment kernels): `model = fit(train, x)`, `predict(model, x)`,
   `ad.check_preds`; a blend combines the members with the adapter's `combine` and its weights;
4. `ad.check_preds`, `ad.to_submission` into the working directory.

On Kaggle's hidden rerun (KAGGLE_IS_COMPETITION_RERUN set) that is all, and any error raises.
Otherwise this is the completed run Kaggle requires before submitting, doubling as the
rehearsal: it times each step, projects the runtime on the hidden test size (test-side steps
scale with hidden/visible test units), checks the output file and prints one `HK_PACKAGE {json}`.
"""
import base64
import gzip
import json
import os
import random
import subprocess
import sys
import tempfile
import time
import traceback
import types

CFG = HK_CONFIG  # noqa: F821
ROOT = os.environ.get("HK_INPUT_DIR", "/kaggle/input")
WORK = os.environ.get("HK_WORK_DIR", "/kaggle/working")
RERUN = bool(os.environ.get("KAGGLE_IS_COMPETITION_RERUN"))


def _peak_ram_mb():
    try:
        import resource
        return round(resource.getrusage(resource.RUSAGE_SELF).ru_maxrss / 1024.0, 1)
    except Exception:
        return None


def _install_wheels():
    pk = CFG.get("wheels") or []
    if not pk:
        return
    d = None
    for root, _ds, _fs in os.walk(ROOT):
        if os.path.basename(root) == "wheels" and any(f.endswith((".whl", ".tar.gz")) for f in os.listdir(root)):
            d = root
            break
    if d is None:
        raise RuntimeError("wheels kernel output not attached (need %s)" % pk)
    subprocess.run([sys.executable, "-m", "pip", "install", "--no-index", "--find-links", d] + pk, check=True)


def load_adapter():
    ad = types.ModuleType("adapter")
    exec(compile(ADAPTER_SRC, "adapter.py", "exec"), ad.__dict__)  # noqa: F821
    if not callable(getattr(ad, "check_preds", None)):
        ad.check_preds = lambda preds, uids: None
    return ad


def comp_root():
    """The competition's directory: the one named after it, else the first with files (never
    the wheels kernel's output)."""
    first = None
    for d, _dirs, files in sorted(os.walk(ROOT)):
        if "wheels" in d.split(os.sep):
            continue
        if os.path.basename(d).lower() == str(CFG.get("competition")).lower():
            return d
        if files and d != ROOT and first is None:
            first = d
    return first or ROOT


def seed_all(seed):
    """The experiment kernels' seed, for every RNG the solution may use."""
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


def _ids(key):
    b = CFG.get(key)
    if not b:
        return None
    return [str(x) for x in json.loads(gzip.decompress(base64.b64decode(b)))]


def _as_list(p):
    if isinstance(p, list):
        return p
    if hasattr(p, "tolist"):
        return p.tolist()
    return list(p)


def _member(exp, src):
    mod = types.ModuleType("solution")
    mod.__file__ = "solution_%s.py" % exp
    sys.modules["solution"] = mod
    exec(compile(src, mod.__file__, "exec"), mod.__dict__)
    for f in ("fit", "predict"):
        if not callable(getattr(mod, f, None)):
            raise ValueError("%s defines no %s()" % (exp, f))
    return mod


def run(rep):
    t_all = time.time()
    _install_wheels()
    ad = load_adapter()
    members = []
    for m in CFG["members"]:
        try:
            members.append((m["exp"], float(m.get("weight", 1.0)), _member(m["exp"], MEMBER_SRCS[m["exp"]])))  # noqa: F821
        except ModuleNotFoundError as e:
            rep["missing_imports"].append(e.name)
            raise
    if len(members) > 1 and not callable(getattr(ad, "combine", None)):
        raise ValueError("a blend of %d members needs the adapter's combine(preds_list, weights)" % len(members))
    root = comp_root()
    fit_uids = _ids("fit_b64")
    if fit_uids is None:
        fit_uids = [str(u) for u in ad.units(root)["uid"]]
    data = tempfile.mkdtemp(prefix="hk_data_")
    t = time.time()
    ad.prepare(root, data, fit_uids, [])
    rep["prepare_s"] = round(time.time() - t, 2)
    t = time.time()
    train = ad.load_fit(data)
    rep["load_fit_s"] = round(time.time() - t, 2)
    t = time.time()
    tids, tx = ad.load_test(data)
    tuids = [str(u) for u in tids]
    rep["load_test_s"] = round(time.time() - t, 2)
    rep["n_fit"], rep["n_test"] = len(fit_uids), len(tuids)
    preds_list, timing = [], []
    for exp, _w, sol in members:
        sys.modules["solution"] = sol
        seed_all(int(CFG.get("seed", 0)))
        t = time.time()
        model = sol.fit(train, tx)
        fit_s = time.time() - t
        t = time.time()
        p = _as_list(sol.predict(model, tx))
        pred_s = time.time() - t
        ad.check_preds(p, tuids)
        preds_list.append(p)
        timing.append({"exp": exp, "fit_s": round(fit_s, 2), "predict_s": round(pred_s, 2)})
        del model
    t = time.time()
    if len(preds_list) == 1:
        preds = preds_list[0]
    else:
        w = [m[1] for m in members]
        s = sum(w) or 1.0
        preds = _as_list(ad.combine(preds_list, [x / s for x in w]))
    ad.check_preds(preds, tuids)
    ad.to_submission(preds, tids, data, WORK)
    rep["submit_s"] = round(time.time() - t, 2)
    rep["members"] = timing
    out = os.path.join(WORK, CFG["output_file"])
    if not os.path.exists(out):
        rep["output_valid"], rep["output_note"] = False, "to_submission wrote no %s" % CFG["output_file"]
    elif os.path.getsize(out) == 0:
        rep["output_valid"], rep["output_note"] = False, "%s is empty" % CFG["output_file"]
    else:
        rep["output_valid"], rep["output_note"] = True, "ok (%d test units, check_preds passed)" % len(tuids)
    # Projection: the train side runs as here; the test side scales with the hidden test size.
    hidden = int(CFG.get("hidden_rows") or 0) or len(tuids)
    ratio = max(1.0, hidden / float(max(len(tuids), 1)))
    train_side = rep["prepare_s"] + rep["load_fit_s"] + sum(m["fit_s"] for m in timing)
    test_side = rep["load_test_s"] + sum(m["predict_s"] for m in timing) + rep["submit_s"]
    rep["hidden_rows"], rep["test_scale"] = hidden, round(ratio, 2)
    rep["projected_s"] = round(train_side + test_side * ratio, 2)
    rep["elapsed_s"] = round(time.time() - t_all, 2)
    rep["messy"] = {}


def main():
    rep = {"exp": CFG.get("exp"), "mode": "adapter_package", "rerun": RERUN, "ok": False, "errors": [], "missing_imports": []}
    t0 = time.time()
    try:
        run(rep)
        rep["ok"] = not rep["errors"] and rep.get("output_valid", False)
    except BaseException:
        rep["errors"].append(traceback.format_exc()[-2500:])
        if RERUN:
            raise
    rep["peak_ram_mb"] = _peak_ram_mb()
    rep["runtime_s"] = round(time.time() - t0, 2)
    print("\nHK_PACKAGE " + json.dumps(rep, default=str), flush=True)


main()
