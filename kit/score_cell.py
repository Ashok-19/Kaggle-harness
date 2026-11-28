"""hk score cell. Runs inside the kernel, after the agent solution has been loaded.

The kernel script execs this source BEFORE the agent code (so config and library
references are captured first) and calls `main(solution, load_error)` afterwards.
It reloads the data from disk, implements its own metrics, and prints one HK_RESULT line.
"""
import copy
import hashlib
import json
import os
import time
import traceback

import numpy as np
import pandas as pd

_T0 = time.time()
_CFG = copy.deepcopy(HK_CONFIG)  # noqa: F821 (set by the kernel script)
_LABEL_METRICS = ("accuracy", "f1")


def _split():
    import base64, gzip
    return json.loads(gzip.decompress(base64.b64decode(_CFG["split_b64"])))


_HOLDOUT = set(str(i) for i in _split()["holdout_ids"])


# ---------------------------------------------------------------- metrics (plain numpy)

def _eq(a, b):
    a, b = np.asarray(a), np.asarray(b)
    if a.dtype.kind in "biuf" and b.dtype.kind in "biuf":
        return a == b
    return a.astype(str) == b.astype(str)


def _binary_pos(y):
    u = np.unique(y)
    if len(u) != 2:
        raise ValueError("binary metric needs 2 classes in holdout labels, got %d" % len(u))
    return np.asarray(y) == u[-1], u[-1]


def _m_auc(y, p):
    pos, _ = _binary_pos(y)
    p = np.asarray(p, dtype=float).ravel()
    _, inv, cnt = np.unique(p, return_inverse=True, return_counts=True)
    ranks = (np.cumsum(cnt) - (cnt - 1) / 2.0)[inv.ravel()]
    n1 = int(pos.sum())
    n0 = len(pos) - n1
    return float((ranks[pos].sum() - n1 * (n1 + 1) / 2.0) / (n1 * n0))


def _m_logloss(y, p, classes):
    p = np.asarray(p, dtype=float)
    eps = 1e-15
    if p.ndim == 1:
        pos, _ = _binary_pos(y)
        q = np.clip(p, eps, 1 - eps)
        return float(-np.mean(np.where(pos, np.log(q), np.log(1 - q))))
    pos_of = {str(c): i for i, c in enumerate(classes)}
    yi = np.array([pos_of[str(v)] for v in np.asarray(y)])
    q = np.clip(p, eps, 1 - eps)
    q = q / q.sum(axis=1, keepdims=True)
    return float(-np.mean(np.log(q[np.arange(len(yi)), yi])))


def _m_f1(y, p):
    t, pos = _binary_pos(y)
    q = _eq(p, pos)
    tp = float(np.sum(t & q))
    d = 2 * tp + float(np.sum((~t) & q)) + float(np.sum(t & (~q)))
    return 0.0 if d == 0 else 2 * tp / d


def _metric(name, y, p, classes):
    y = np.asarray(y)
    if name == "accuracy":
        return float(np.mean(_eq(y, p)))
    if name == "auc":
        return _m_auc(y, p)
    if name == "logloss":
        return _m_logloss(y, p, classes)
    if name == "f1":
        return _m_f1(y, p)
    a, b = y.astype(float), np.asarray(p, dtype=float)
    if name == "rmse":
        return float(np.sqrt(np.mean((a - b) ** 2)))
    if name == "mcrmse":
        return float(np.mean(np.sqrt(np.mean((a - b) ** 2, axis=0))))
    if name == "mae":
        return float(np.mean(np.abs(a - b)))
    if name == "rmsle":
        return float(np.sqrt(np.mean((np.log1p(np.clip(b, 0, None)) - np.log1p(a)) ** 2)))
    raise ValueError("unknown metric: %s" % name)


# ---------------------------------------------------------------- data

def _find_dir(root, train_file, test_file):
    best = None
    for d, _dirs, files in os.walk(root):
        if train_file in files:
            if test_file in files:
                return d
            best = best or d
    if best is None:
        raise FileNotFoundError("%s not found under %s" % (train_file, root))
    return best


def _validate(pred, n, name, classes, multi_proba):
    """Return a numpy array: 1-D (n,), or 2-D (n, k)."""
    if isinstance(pred, (pd.DataFrame, pd.Series)):
        pred = pred.to_numpy()
    pred = np.asarray(pred)
    T = len(_CFG["target_cols"])
    if multi_proba:
        want = (n, len(classes))
    elif T == 1:
        want = (n,)
        if pred.ndim == 2 and pred.shape[1] == 1:
            pred = pred[:, 0]
    else:
        want = (n, T)
    if pred.shape != want:
        raise ValueError("%s predictions have shape %s, expected %s" % (name, pred.shape, want))
    if pred.dtype.kind in "biuf":
        pred = pred.astype(float) if pred.dtype.kind != "b" else pred.astype(int)
        if pred.dtype.kind == "f" and not np.all(np.isfinite(pred)):
            raise ValueError("%s predictions contain NaN or inf" % name)
    elif _CFG["metric"] in _LABEL_METRICS:
        if bool(np.any(pd.isna(pred))):
            raise ValueError("%s predictions contain missing values" % name)
    else:
        raise ValueError("%s predictions are not numeric (dtype %s)" % (name, pred.dtype))
    if _CFG["metric"] == "logloss" and pred.dtype.kind == "f":
        if pred.min() < 0 or pred.max() > 1:
            raise ValueError("%s probabilities outside [0, 1]" % name)
    return pred


def _pred_frame(ids, pred, cols):
    df = pd.DataFrame({_CFG["id_col"]: ids})
    pred = np.asarray(pred)
    if pred.ndim == 1:
        df[cols[0]] = pred
    else:
        for j, c in enumerate(cols):
            df[c] = pred[:, j]
    return df


def _run(sol, res):
    cfg = _CFG
    root = os.environ.get("HK_INPUT_DIR", "/kaggle/input")
    work = os.environ.get("HK_WORK_DIR", "/kaggle/working")
    os.makedirs(work, exist_ok=True)
    smoke = cfg["mode"] == "smoke"
    idc, targets, seed = cfg["id_col"], cfg["target_cols"], int(cfg["seed"])

    d = _find_dir(root, cfg["train_file"], cfg["test_file"])
    train = pd.read_csv(os.path.join(d, cfg["train_file"]))
    test = pd.read_csv(os.path.join(d, cfg["test_file"]))

    hmask = train[idc].astype(str).isin(_HOLDOUT).to_numpy()
    fit_df = train[~hmask].reset_index(drop=True)
    hold = train[hmask].reset_index(drop=True)
    if len(hold) == 0:
        raise ValueError("no holdout rows found in train; split does not match data")
    classes = sorted(np.unique(train[targets[0]].to_numpy()).tolist()) if cfg["task"] != "regression" else None
    if smoke:
        fit_df = fit_df.sample(n=min(int(cfg["smoke_rows"]), len(fit_df)), random_state=seed).reset_index(drop=True)
        hold = hold.sample(n=min(300, len(hold)), random_state=seed).reset_index(drop=True)
        test = test.sample(n=min(200, len(test)), random_state=seed).reset_index(drop=True)

    x_hold = hold.drop(columns=targets)
    x_test = test.drop(columns=[c for c in targets if c in test.columns])
    unlabeled = pd.concat([x_hold, x_test], ignore_index=True)

    model = sol.fit(fit_df.copy(), unlabeled.copy())
    multi_proba = cfg["task"] == "multiclass" and cfg["metric"] == "logloss"
    p_hold = _validate(sol.predict(model, x_hold.copy()), len(x_hold), "holdout", classes, multi_proba)
    p_test = _validate(sol.predict(model, x_test.copy()), len(x_test), "test", classes, multi_proba)

    y = hold[targets[0]].to_numpy() if len(targets) == 1 else hold[targets].to_numpy()
    s = _metric(cfg["metric"], y, p_hold, classes)
    if not np.isfinite(s):
        raise ValueError("holdout score is not finite")

    cols = [str(c) for c in classes] if multi_proba else list(targets)
    out = os.path.join(work, "hk_holdout_preds.csv")
    _pred_frame(hold[idc].to_numpy(), p_hold, cols).to_csv(out, index=False)
    with open(out, "rb") as f:
        res["pred_hash"] = hashlib.sha256(f.read()).hexdigest()
    res["holdout_score"] = s
    res["n_holdout"] = int(len(hold))
    res["n_test"] = int(len(test))

    if not smoke:
        sample = pd.read_csv(os.path.join(d, cfg["sample_submission"]))
        sid = idc if idc in sample.columns else sample.columns[0]
        pcols = [c for c in sample.columns if c != sid]
        if len(pcols) != (1 if np.ndim(p_test) == 1 else p_test.shape[1]):
            raise ValueError("sample submission has %d prediction columns, predictions have shape %s"
                             % (len(pcols), p_test.shape))
        frame = _pred_frame(test[idc].astype(str).to_numpy(), p_test, pcols).set_index(idc)
        if frame.index.has_duplicates:
            raise ValueError("duplicate ids in test")
        want = sample[sid].astype(str).to_numpy()
        missing = sorted(set(want) - set(frame.index))
        if missing:
            raise ValueError("sample submission ids missing from test: %s" % missing[:5])
        sub = frame.loc[want].reset_index()
        sub[idc] = sample[sid].to_numpy()
        sub.columns = [sid] + pcols
        sub = _conform(sub, sample, pcols)
        sub.to_csv(os.path.join(work, "submission.csv"), index=False)


def _conform(sub, sample, pcols):
    """Match the sample submission's column dtypes. An integer column in the sample (e.g. class
    labels 0/1) must get integer values: float labels like 0.0 score as wrong on Kaggle."""
    for c in pcols:
        kind = sample[c].dtype.kind
        if kind in "iu":
            v = pd.to_numeric(sub[c], errors="coerce").to_numpy(dtype=float)
            if not np.all(np.isfinite(v)) or not np.all(v == np.round(v)):
                raise ValueError("sample submission column %r is integer, but predictions are not "
                                 "integral (e.g. %r); return class labels, not probabilities"
                                 % (c, sub[c].iloc[0]))
            sub[c] = v.astype(np.int64)
        elif kind == "b":
            sub[c] = sub[c].astype(bool)
    return sub


def main(sol, load_error=None):
    res = {"exp": _CFG["exp"], "mode": _CFG["mode"], "ok": False, "error": None,
           "holdout_score": None, "pred_hash": None, "n_holdout": None, "n_test": None,
           "runtime_s": None, "kit_sha": _CFG.get("kit_sha")}
    try:
        if load_error:
            res["error"] = ("solution failed to load:\n" + load_error)[-3000:]
        else:
            _run(sol, res)
            res["ok"] = True
    except BaseException:
        res["error"] = traceback.format_exc()[-3000:]
        res["holdout_score"] = res["pred_hash"] = None
    res["runtime_s"] = round(time.time() - _T0, 2)
    print("\nHK_RESULT " + json.dumps(res), flush=True)
