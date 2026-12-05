"""hk package cell: the code-competition submission kernel (docs/mechanics.md §2).

Assembled deterministically by the harness (`kernel::assemble_package`): config, the kit, this
cell, and each member solution's source (only its `load`/`predict` are used). It runs offline,
attaches the training kernels' `hk_model/` outputs (and a wheels kernel if needed), and:

- on Kaggle's hidden rerun (KAGGLE_IS_COMPETITION_RERUN set): predicts the hidden test and writes
  the output file (file mode), or serves predictions through the competition's inference server
  (gateway mode);
- otherwise (the completed run Kaggle requires before submitting, which doubles as the
  rehearsal): writes the output for the visible test, times `predict` on holdout features
  resampled to 5% and 20% of the hidden row count and projects the runtime, feeds messy input
  (shuffled rows, unseen categories, NaNs, changed dtypes; harsher after an exception on Kaggle),
  records peak RAM and checks the output file. One `HK_PACKAGE {json}` line reports it all.
"""
import base64
import gzip
import hashlib
import importlib
import json
import os
import subprocess
import sys
import time
import traceback
import types

import numpy as np
import pandas as pd

_CFG = HK_CONFIG  # noqa: F821 (set by the kernel script)
ROOT = os.environ.get("HK_INPUT_DIR", "/kaggle/input")
WORK = os.environ.get("HK_WORK_DIR", "/kaggle/working")
RERUN = bool(os.environ.get("KAGGLE_IS_COMPETITION_RERUN"))


def _peak_ram_mb():
    try:
        import resource
        return round(resource.getrusage(resource.RUSAGE_SELF).ru_maxrss / 1024.0, 1)
    except Exception:
        return None


def _find(name):
    for d, _ds, fs in os.walk(ROOT):
        if name in fs:
            return os.path.join(d, name)
    return None


def _read(p):
    if p.endswith(".parquet"):
        return pd.read_parquet(p)
    return pd.read_csv(p, low_memory=False)


def _install_wheels():
    pk = _CFG.get("wheels") or []
    if not pk:
        return
    d = None
    for root, ds, _fs in os.walk(ROOT):
        if os.path.basename(root) == "wheels" and any(f.endswith((".whl", ".tar.gz")) for f in os.listdir(root)):
            d = root
            break
    if d is None:
        raise RuntimeError("wheels kernel output not attached (need %s)" % pk)
    subprocess.run([sys.executable, "-m", "pip", "install", "--no-index", "--find-links", d] + pk, check=True)


def _model_dir(exp):
    for d, ds, fs in os.walk(ROOT):
        if os.path.basename(d) == "hk_model" and "manifest.json" in fs:
            with open(os.path.join(d, "manifest.json")) as f:
                man = json.load(f)
            if man.get("exp") == exp:
                return d, man
    raise FileNotFoundError("no hk_model/ of %s under %s (attach its training kernel)" % (exp, ROOT))


def _verify(d, man):
    for rel, info in man.get("files", {}).items():
        h = hashlib.sha256()
        with open(os.path.join(d, rel), "rb") as fh:
            for chunk in iter(lambda: fh.read(1 << 20), b""):
                h.update(chunk)
        if h.hexdigest() != info["sha256"]:
            raise ValueError("model file %s of %s does not match its manifest" % (rel, man.get("exp")))


class _Member:
    def __init__(self, exp, src, weight):
        self.exp, self.weight = exp, float(weight)
        # Named `solution` as in the training kernel, so pickled objects of classes the solution
        # defines resolve (each member is registered while its model loads).
        mod = types.ModuleType("solution")
        mod.__file__ = "solution_%s.py" % exp
        sys.modules["solution"] = mod
        exec(compile(src, mod.__file__, "exec"), mod.__dict__)
        self.sol = mod
        t0 = time.time()
        d, man = _model_dir(exp)
        _verify(d, man)
        if callable(getattr(mod, "load", None)):
            self.model = mod.load(d)
        else:
            import joblib
            self.model = joblib.load(os.path.join(d, "model.joblib"))
        self.load_s = time.time() - t0
        self.predict_s = 0.0

    def predict(self, x):
        t0 = time.time()
        p = self.sol.predict(self.model, x.copy())
        self.predict_s += time.time() - t0
        if isinstance(p, (pd.DataFrame, pd.Series)):
            p = p.to_numpy()
        return np.asarray(p)

    def predict_proba(self, x):
        if not callable(getattr(self.sol, "predict_proba", None)):
            raise ValueError("%s has no predict_proba(), which the %s blend needs" % (self.exp, _CFG.get("blend")))
        t0 = time.time()
        p = self.sol.predict_proba(self.model, x.copy())
        self.predict_s += time.time() - t0
        if isinstance(p, (pd.DataFrame, pd.Series)):
            p = p.to_numpy()
        p = np.asarray(p, dtype=float)
        if not np.isfinite(p).all():
            raise ValueError("%s predict_proba returned NaN or inf" % self.exp)
        return p


def _rank(p):
    return pd.Series(p).rank(pct=True).to_numpy() if p.ndim == 1 else np.column_stack([_rank(p[:, j]) for j in range(p.shape[1])])


def _logit(p):
    q = np.clip(np.asarray(p, dtype=float), 1e-6, 1 - 1e-6)
    return np.log(q / (1 - q))


def _pos_proba(p):
    """P(positive) from a binary predict_proba: shape (n,) or (n, 2) (column 1)."""
    p = np.asarray(p, dtype=float)
    if p.ndim == 2 and p.shape[1] in (1, 2):
        return p[:, -1]
    if p.ndim != 1:
        raise ValueError("binary predict_proba has shape %s, expected (n,) or (n, 2)" % (p.shape,))
    return p


def _cls(v):
    """A class label from the blend spec (strings) as the value the submission wants."""
    s = str(v)
    if s in ("True", "False"):
        return s == "True"
    for t in (int, float):
        try:
            return t(s)
        except ValueError:
            pass
    return s


def _blend(members, x):
    # Every prediction path (gateway batches, rehearsals, the plain test) comes through here:
    # excluded columns never reach a solution (docs/ontology.md).
    if hasattr(x, "columns"):
        x = x.drop(columns=[c for c in _excluded() if c in x.columns])
    rule = _CFG.get("blend") or "mean"
    w = np.array([m.weight for m in members], dtype=float)
    w = w / w.sum()
    # Label kinds (wave-2 E1): the members' probabilities, blended in logit space with a harness
    # threshold (binary), or averaged and argmaxed (multiclass). One member is allowed (a
    # thresholded single model).
    if rule == "threshold":
        cls = [_cls(c) for c in (_CFG.get("classes") or ["0", "1"])]
        z = sum(wi * _logit(_pos_proba(m.predict_proba(x))) for wi, m in zip(w, members))
        q = 1.0 / (1.0 + np.exp(-z))
        t = float(_CFG.get("threshold") if _CFG.get("threshold") is not None else 0.5)
        return np.array([cls[1] if v >= t else cls[0] for v in q], dtype=object)
    if rule == "argmax":
        cls = [_cls(c) for c in _CFG.get("classes") or []]
        p = sum(wi * m.predict_proba(x) for wi, m in zip(w, members))
        if p.ndim != 2 or p.shape[1] != len(cls):
            raise ValueError("predict_proba has shape %s, expected (n, %d)" % (p.shape, len(cls)))
        return np.array(cls, dtype=object)[np.argmax(p, axis=1)]
    preds = [m.predict(x) for m in members]
    if len(preds) == 1:
        return preds[0]
    if all(p.dtype.kind in "biuf" for p in preds) and _CFG.get("metric") not in ("accuracy", "f1"):
        if rule == "rank":
            preds = [_rank(p.astype(float)) for p in preds]
        if rule == "logit":
            z = sum(wi * _logit(p) for wi, p in zip(w, preds))
            return 1.0 / (1.0 + np.exp(-z))
        out = sum(wi * p.astype(float) for wi, p in zip(w, preds))
        if rule == "prob" and out.ndim == 2:
            out = np.clip(out, 1e-15, None)
            out = out / out.sum(axis=1, keepdims=True)
        return out
    # Labels: weighted vote.
    votes = {}
    for m, p in zip(members, preds):
        for i, v in enumerate(p.tolist()):
            votes.setdefault(i, {}).setdefault(v, 0.0)
            votes[i][v] += m.weight
    return np.array([max(votes[i].items(), key=lambda kv: kv[1])[0] for i in range(len(preds[0]))])


def _check_pred(p, n):
    p = np.asarray(p)
    if p.shape[0] != n:
        raise ValueError("predict returned %d rows for %d inputs" % (p.shape[0], n))
    if p.dtype.kind == "f" and not np.isfinite(p).all():
        raise ValueError("predict returned NaN or inf")
    if p.dtype.kind not in "biuf" and pd.isna(p).any():
        raise ValueError("predict returned missing values")
    return p


def _frame(ids, p, sample):
    sid = sample.columns[0]
    cols = list(sample.columns[1:])
    df = pd.DataFrame({sid: ids})
    p = np.asarray(p)
    if p.ndim == 1:
        df[cols[0]] = p
    else:
        for j, c in enumerate(cols):
            df[c] = p[:, j]
    for c in cols:
        if sample[c].dtype.kind in "iu":
            df[c] = np.round(pd.to_numeric(df[c])).astype(np.int64)
    return df


def _write(df, path):
    if path.endswith(".parquet"):
        df.to_parquet(path, index=False)
    else:
        df.to_csv(path, index=False)


def _valid_output(path, sample, n):
    if not os.path.exists(path):
        return False, "no output file %s" % os.path.basename(path)
    out = _read(path)
    if list(out.columns) != list(sample.columns):
        return False, "columns %s, expected %s" % (list(out.columns)[:5], list(sample.columns)[:5])
    if len(out) != n:
        return False, "%d rows, expected %d" % (len(out), n)
    if out.isna().any().any():
        return False, "missing values in the output"
    return True, "ok"


def _messy(x, harsh, rng):
    """Messy variants of the holdout features; harsher after an exception on Kaggle."""
    frac = (0.05, 0.15, 0.3)[min(int(harsh), 2)]
    out = {}
    perm = rng.permutation(len(x))
    out["shuffled"] = (x.iloc[perm].reset_index(drop=True), perm)
    u = x.copy()
    for c in u.columns:
        if u[c].dtype.kind == "O" or str(u[c].dtype) == "category":
            u[c] = u[c].astype(object)
            m = rng.rand(len(u)) < frac
            u.loc[m, c] = "__hk_unseen__"
    out["unseen_categories"] = (u, None)
    nn = x.copy()
    for c in nn.columns:
        if c == _CFG["id_col"]:
            continue
        m = rng.rand(len(nn)) < frac
        if nn[c].dtype.kind in "iub":
            nn[c] = nn[c].astype(float)
        nn.loc[m, c] = np.nan
    out["nans"] = (nn, None)
    dt = x.copy()
    for c in dt.columns:
        if c == _CFG["id_col"]:
            continue
        if dt[c].dtype.kind in "iu":
            dt[c] = dt[c].astype(float)
        elif dt[c].dtype.kind == "f":
            dt[c] = dt[c].astype(np.float32)
        elif dt[c].dtype.kind == "O":
            dt[c] = dt[c].astype("category")
    out["dtypes"] = (dt, None)
    if harsh >= 1:
        out["one_row"] = (x.head(1).reset_index(drop=True), None)
        allnan = x.copy()
        for c in [c for c in allnan.columns if c != _CFG["id_col"]][:3]:
            allnan[c] = np.nan
        out["all_nan_columns"] = (allnan, None)
    if harsh >= 2:
        ex = x.copy()
        ex["__hk_extra__"] = 1
        out["extra_column"] = (ex, None)
    return out


def _holdout_features():
    ids = set(json.loads(gzip.decompress(base64.b64decode(_CFG["holdout_b64"]))))
    p = _find(_CFG["train_file"])
    if p is None:
        return None
    tr = _read(p)
    h = tr[tr[_CFG["id_col"]].astype(str).isin(ids)]
    h = h.drop(columns=[c for c in _CFG["target_cols"] + _excluded() if c in h.columns])
    tp = _find(_CFG["test_file"])
    if tp is not None:
        # The holdout stands in for test: exactly test's feature columns.
        tcols = set(_columns(tp))
        h = h[[c for c in h.columns if c in tcols or c == _CFG["id_col"]]]
    return h.reset_index(drop=True)


def _columns(p):
    if p.endswith(".parquet"):
        import pyarrow.parquet as pq
        return list(pq.read_schema(p).names)
    return list(pd.read_csv(p, nrows=0).columns)


def _excluded():
    return [c for c in _CFG.get("exclude_features") or [] if c != _CFG["id_col"] and c not in _CFG["target_cols"]]


def _rehearse(members, rep):
    rng = np.random.RandomState(int(_CFG.get("seed", 0)))
    x = _holdout_features()
    if x is None or len(x) == 0:
        rep["errors"].append("no holdout features for the rehearsal")
        return
    hidden = int(_CFG.get("hidden_rows") or 0) or len(x)
    times = {}
    for share in (0.05, 0.20):
        n = max(int(round(share * hidden)), 1)
        xs = x.iloc[rng.randint(0, len(x), n)].reset_index(drop=True)
        for m in members:
            m.predict_s = 0.0
        t0 = time.time()
        _check_pred(_blend(members, xs), n)
        times[share] = (n, time.time() - t0, [m.predict_s for m in members])
    (n1, t1, m1), (n2, t2, m2) = times[0.05], times[0.20]
    slope = max((t2 - t1) / max(n2 - n1, 1), 0.0)
    proj = t2 + slope * max(hidden - n2, 0)
    per_member = []
    for i, m in enumerate(members):
        s = max((m2[i] - m1[i]) / max(n2 - n1, 1), 0.0)
        per_member.append({"exp": m.exp, "load_s": round(m.load_s, 2), "projected_predict_s": round(m2[i] + s * max(hidden - n2, 0), 2)})
    rep["hidden_rows"] = hidden
    rep["timings"] = {"n_5": n1, "s_5": round(t1, 3), "n_20": n2, "s_20": round(t2, 3)}
    rep["members"] = per_member
    rep["load_s"] = round(sum(m.load_s for m in members), 2)
    rep["projected_predict_s"] = round(proj, 2)
    rep["projected_s"] = round(proj + rep["load_s"] + rep.get("read_s", 0.0), 2)
    messy = {}
    base = _check_pred(_blend(members, x), len(x))
    for name, (xm, perm) in _messy(x, int(_CFG.get("harsh", 0)), rng).items():
        try:
            p = _check_pred(_blend(members, xm), len(xm))
            if perm is not None and p.dtype.kind in "biuf":
                ref = base[perm]
                if p.shape == ref.shape and not np.allclose(p.astype(float), ref.astype(float), rtol=1e-4, atol=1e-6):
                    raise ValueError("predictions depend on row order")
            messy[name] = "ok"
        except BaseException as e:
            messy[name] = ("%s: %s" % (type(e).__name__, e))[:300]
    rep["messy"] = messy


def _gateway(members, sample_cols):
    mod = importlib.import_module(_CFG["gateway_module"])
    Server = getattr(mod, _CFG["gateway_class"])
    targets = list(_CFG["target_cols"])

    def predict_fn(*args, **kwargs):
        batch = args[0] if args else next(iter(kwargs.values()))
        is_pl = False
        try:
            import polars as pl
            is_pl = isinstance(batch, pl.DataFrame)
        except Exception:
            pl = None
        df = batch.to_pandas() if is_pl else batch
        p = np.asarray(_blend(members, df))
        out = pd.DataFrame({targets[0]: p}) if p.ndim == 1 else pd.DataFrame(p, columns=targets)
        if _CFG["id_col"] in df.columns:
            out.insert(0, _CFG["id_col"], df[_CFG["id_col"]].to_numpy())
        return pl.from_pandas(out) if is_pl else out

    return Server(predict_fn)


def main(member_sources):
    rep = {"exp": _CFG["exp"], "package_sha": _CFG.get("package_sha"), "rerun": RERUN, "ok": False,
           "errors": [], "missing_imports": [], "mode": _CFG.get("code_mode", "file")}
    t_start = time.time()
    try:
        _install_wheels()
        members = []
        for m in _CFG["members"]:
            try:
                members.append(_Member(m["exp"], member_sources[m["exp"]], m.get("weight", 1.0)))
            except ModuleNotFoundError as e:
                rep["missing_imports"].append(e.name)
                raise
        out_path = os.path.join(WORK, _CFG["output_file"])
        sp = _find(_CFG["sample_submission"]) if _CFG.get("sample_submission") else None
        sample = _read(sp) if sp else None
        if _CFG.get("code_mode") == "gateway":
            server = _gateway(members, list(sample.columns) if sample is not None else None)
            if RERUN:
                server.serve()
                return
            if not RERUN:
                _rehearse(members, rep)
            try:
                server.run_local_gateway(tuple(_CFG.get("gateway_paths") or ()))
            except Exception as e:
                rep["errors"].append("local gateway: %s" % e)
            ok, why = (True, "gateway output") if os.path.exists(out_path) else (False, "the local gateway wrote no %s" % _CFG["output_file"])
            rep["output_valid"], rep["output_note"] = ok, why
        else:
            t0 = time.time()
            tp = _find(_CFG["test_file"])
            test = _read(tp)
            rep["read_s"] = round(time.time() - t0, 2)
            x = test.drop(columns=[c for c in _CFG["target_cols"] + _excluded() if c in test.columns])
            p = _check_pred(_blend(members, x), len(x))
            ids = test[_CFG["id_col"]].to_numpy()
            if sample is not None:
                df = _frame(ids, p, sample)
            else:
                df = pd.DataFrame({_CFG["id_col"]: ids, _CFG["target_cols"][0]: p})
            _write(df, out_path)
            if RERUN:
                return
            _rehearse(members, rep)
            ok, why = _valid_output(out_path, sample if sample is not None else df, len(x))
            rep["output_valid"], rep["output_note"] = ok, why
        rep["ok"] = not rep["errors"] and rep.get("output_valid", False) and all(v == "ok" for v in rep.get("messy", {}).values())
    except BaseException:
        rep["errors"].append(traceback.format_exc()[-2500:])
        if RERUN:
            raise
    rep["peak_ram_mb"] = _peak_ram_mb()
    rep["runtime_s"] = round(time.time() - t_start, 2)
    print("\nHK_PACKAGE " + json.dumps(rep, default=str), flush=True)
