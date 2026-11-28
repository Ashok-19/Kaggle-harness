"""hk kit: contract values, folds, seeding, metrics and reporting for agent solutions.

In a Kaggle kernel the harness execs this source into a module registered as `hk`
and sets `_HK_CONFIG` first. Locally it reads `hk_config.json` next to this file.
"""
import copy as _copy
import json as _json
import os as _os
import random as _random
import time as _time

import numpy as np

_T0 = _time.time()


def _load_config():
    cfg = globals().get("_HK_CONFIG")
    if cfg is None:
        here = _os.path.dirname(_os.path.abspath(__file__))
        with open(_os.path.join(here, "hk_config.json")) as f:
            cfg = _json.load(f)
    return _copy.deepcopy(cfg)


def _load_split(cfg):
    if cfg.get("split_b64"):
        import base64, gzip
        return _json.loads(gzip.decompress(base64.b64decode(cfg["split_b64"])))
    return cfg.get("split") or {"holdout_ids": [], "folds": {}, "seed": cfg.get("seed", 0)}


_CFG = _load_config()
_SPLIT = _load_split(_CFG)
_FOLDS = {str(k): int(v) for k, v in _SPLIT.get("folds", {}).items()}

ID_COL = _CFG.get("id_col")
TARGET_COLS = list(_CFG.get("target_cols") or [])
TASK = _CFG.get("task")
METRIC = _CFG.get("metric")
DIRECTION = _CFG["direction"]
SEED = int(_CFG["seed"])
MODE = _CFG["mode"]
_BUDGET_S = float(_CFG.get("time_budget_s", 30000))

# exact_objective competitions: the solution's build(out_dir, tasks) writes artifacts.
SCORER = _CFG.get("scorer", "holdout")
TASKS = list(_CFG.get("tasks") or [])              # every task of the competition
TARGET_TASKS = list(_CFG.get("target_tasks") or TASKS)  # tasks this experiment is asked to build


def _comp_dir():
    d = _CFG.get("comp_dir")
    if d and not _os.path.isabs(d) and "__file__" in globals():
        d = _os.path.join(_os.path.dirname(_os.path.abspath(__file__)), d)
    return d


COMP_DIR = _comp_dir()  # competition data root (read-only), or None


def comp_path(*parts):
    """Path inside the competition data, e.g. hk.comp_path("kickmix") or hk.comp_path("sample_submission", "dqi.kmb")."""
    if not COMP_DIR:
        raise RuntimeError("no competition data directory in this run")
    return _os.path.join(COMP_DIR, *parts)


def folds(df):
    """Fold index per row of `df` (numpy int array), looked up by id; -1 if the id has no fold."""
    ids = df[ID_COL].astype(str).to_numpy()
    return np.array([_FOLDS.get(i, -1) for i in ids], dtype=int)


def seed_everything(seed=SEED):
    _random.seed(seed)
    _os.environ["PYTHONHASHSEED"] = str(seed)
    np.random.seed(seed % (2**32))
    try:
        import importlib.util
        if importlib.util.find_spec("torch") is not None:
            import torch
            torch.manual_seed(seed)
            if torch.cuda.is_available():
                torch.cuda.manual_seed_all(seed)
    except Exception:
        pass


def report(**kv):
    """Record small facts (CV mean/std, n_features...). Printed as one HK_REPORT line."""
    print("HK_REPORT " + _json.dumps(kv, default=str), flush=True)


def time_left():
    """Approximate seconds left in the run budget."""
    return _BUDGET_S - (_time.time() - _T0)


# ---------------------------------------------------------------- metrics

def _same(a, b):
    a, b = np.asarray(a), np.asarray(b)
    if a.dtype.kind in "biuf" and b.dtype.kind in "biuf":
        return a == b
    return a.astype(str) == b.astype(str)


def _pos_mask(y):
    u = np.unique(y)
    if len(u) != 2:
        raise ValueError("binary metric needs exactly 2 classes in y_true, got %d" % len(u))
    return np.asarray(y) == u[-1], u[-1]


def _auc(y, p):
    t, _ = _pos_mask(y)
    p = np.asarray(p, dtype=float).ravel()
    _, inv, cnt = np.unique(p, return_inverse=True, return_counts=True)
    avg_rank = np.cumsum(cnt) - (cnt - 1) / 2.0
    r = avg_rank[inv.ravel()]
    n1 = int(t.sum())
    n0 = len(t) - n1
    return float((r[t].sum() - n1 * (n1 + 1) / 2.0) / (n1 * n0))


def _logloss(y, p, classes):
    p = np.asarray(p, dtype=float)
    if p.ndim == 1:
        t, _ = _pos_mask(y)
        q = np.clip(p, 1e-15, 1 - 1e-15)
        return float(-np.mean(np.where(t, np.log(q), np.log(1 - q))))
    classes = np.unique(y) if classes is None else np.asarray(classes)
    if p.shape[1] != len(classes):
        raise ValueError("logloss: %d prob columns but %d classes" % (p.shape[1], len(classes)))
    idx = {str(c): i for i, c in enumerate(classes)}
    yi = np.array([idx[str(v)] for v in np.asarray(y)])
    q = np.clip(p, 1e-15, 1 - 1e-15)
    q = q / q.sum(axis=1, keepdims=True)
    return float(-np.mean(np.log(q[np.arange(len(yi)), yi])))


def _f1(y, p):
    t, pos = _pos_mask(y)
    q = _same(p, pos)
    tp = float(np.sum(t & q))
    denom = 2 * tp + float(np.sum(~t & q)) + float(np.sum(t & ~q))
    return 0.0 if denom == 0 else 2 * tp / denom


def score(y_true, y_pred, classes=None):
    """The competition metric (same semantics as the harness score cell)."""
    m = METRIC
    y = np.asarray(y_true)
    if m == "accuracy":
        return float(np.mean(_same(y, y_pred)))
    if m == "auc":
        return _auc(y, y_pred)
    if m == "logloss":
        return _logloss(y, y_pred, classes)
    if m == "f1":
        return _f1(y, y_pred)
    yf, pf = y.astype(float), np.asarray(y_pred, dtype=float)
    if m == "rmse":
        return float(np.sqrt(np.mean((yf - pf) ** 2)))
    if m == "mcrmse":
        return float(np.mean(np.sqrt(np.mean((yf - pf) ** 2, axis=0))))
    if m == "mae":
        return float(np.mean(np.abs(yf - pf)))
    if m == "rmsle":
        return float(np.sqrt(np.mean((np.log1p(np.clip(pf, 0, None)) - np.log1p(yf)) ** 2)))
    raise ValueError("unknown metric: %s" % m)
